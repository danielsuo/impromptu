//! Guardrail 3 minimal-boot & uninstallable-workbench tests (`specs/packages.md`, `T-PKG-02`).
//!
//! Compiles and runs without `required-features` across:
//! - `--no-default-features` (zero plugin/package crates and no `ui` crate linked),
//! - `--no-default-features --features ui` (empty `StaticUiHost`, zero embedded plugin packs), and
//! - default features (all builtin packages linked, proving `workbench`/`swarm`/`flywheel`/`tasks`
//!   can be disabled cleanly at runtime with zero panics or hardwired `workbench` assumptions).

use agent_test_common::agent_cmd_for;
use impromptu::{oss_builtin_entries, OSS_BUILTIN_PLUGIN_NAMES};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const IMP_CARGO_TOML: &str = include_str!("../Cargo.toml");

fn imp_bin() -> PathBuf {
    option_env!("CARGO_BIN_EXE_imp")
        .map(PathBuf::from)
        .unwrap_or_else(agent_test_common::find_imp_binary)
}

fn isolated_dirs() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).expect("mkdir home");
    fs::create_dir_all(&state).expect("mkdir state");
    (tmp, home, state)
}

fn imp_cmd(home: &Path, state: &Path) -> Command {
    agent_cmd_for(&imp_bin(), home, state)
}

fn assert_no_panic(out: &Output, label: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(101), "{label} exited 101 (panic): {stderr}");
    assert!(
        !stderr.contains("panicked at"),
        "{label} panicked on stderr: {stderr}"
    );
}

fn run_ok(home: &Path, state: &Path, args: &[&str]) -> Output {
    let out = imp_cmd(home, state).args(args).output().expect("spawn imp");
    let label = format!("imp {}", args.join(" "));
    assert_no_panic(&out, &label);
    assert!(
        out.status.success(),
        "{label} failed (status={:?})\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    out
}

fn write_skill_only_pkg(dir: &Path, name: &str) {
    let skill_dir = dir.join("skill").join(name);
    fs::create_dir_all(&skill_dir).expect("mkdir skill");
    fs::write(
        dir.join("package.toml"),
        format!(
            r#"schema_version = 2
name = "{name}"
version = "0.1.0"
kind = "package"
namespace = "{name}"
description = "Minimal skill-only package for Guardrail 3 boot tests."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[[slots.skill]]
id = "{name}"
path = "skill/{name}/SKILL.md"
"#
        ),
    )
    .expect("write package.toml");
    fs::write(
        skill_dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: Minimal skill fixture.\n---\n\n# {name}\n"),
    )
    .expect("write SKILL.md");
}

fn default_reachable_deps(features: &toml::map::Map<String, toml::Value>) -> BTreeSet<String> {
    let mut visited = BTreeSet::new();
    let mut deps = BTreeSet::new();
    let mut stack = vec!["default"];
    while let Some(feat) = stack.pop() {
        if !visited.insert(feat) {
            continue;
        }
        let Some(entries) = features.get(feat).and_then(toml::Value::as_array) else {
            continue;
        };
        for entry in entries.iter().filter_map(toml::Value::as_str) {
            if let Some(dep) = entry.strip_prefix("dep:") {
                deps.insert(dep.to_string());
            } else if features.contains_key(entry) {
                stack.push(entry);
            }
        }
    }
    deps
}

#[test]
fn cargo_toml_marks_every_plugin_and_package_dep_optional_and_default_enabled() {
    let parsed: toml::Value = toml::from_str(IMP_CARGO_TOML).expect("parse imp/Cargo.toml");
    let deps = parsed["dependencies"].as_table().expect("[dependencies] table");
    let features = parsed["features"].as_table().expect("[features] table");
    let default_deps = default_reachable_deps(features);

    let mut optional_count = 0usize;
    for (key, val) in deps {
        let pkg = val
            .as_table()
            .and_then(|t| t.get("package"))
            .and_then(toml::Value::as_str)
            .unwrap_or(key.as_str());
        if !pkg.starts_with("impromptu_") || pkg == "impromptu_core" {
            continue;
        }
        let is_optional = val
            .as_table()
            .and_then(|t| t.get("optional"))
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        assert!(
            is_optional,
            "imp/Cargo.toml dependency `{key}` ({pkg}) must be `optional = true`"
        );
        assert!(
            default_deps.contains(key),
            "imp/Cargo.toml optional dependency `{key}` must be enabled via `[features].default`"
        );
        optional_count += 1;
    }
    assert!(optional_count >= 34, "expected all plugin/package/ui deps, got {optional_count}");

    let declared: BTreeSet<&str> = OSS_BUILTIN_PLUGIN_NAMES.iter().copied().collect();
    let entries = oss_builtin_entries();
    let registered: BTreeSet<&str> = entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        declared, registered,
        "OSS_BUILTIN_PLUGIN_NAMES must match oss_builtin_entries() under active features"
    );
}

#[test]
fn imp_cli_boots_cleanly_with_empty_config_and_pkg_lifecycle() {
    let (tmp, home, state) = isolated_dirs();

    let help = run_ok(&home, &state, &["--help"]);
    let help_text = String::from_utf8_lossy(&help.stdout);
    for sub in [
        "up", "down", "status", "upgrade", "version", "state", "ui", "agent", "pair", "secret",
        "pkg",
    ] {
        assert!(
            help_text.lines().any(|l| l.trim_start().starts_with(sub)),
            "imp --help missing subcommand `{sub}`:\n{help_text}"
        );
    }
    assert!(
        !help_text.lines().any(|l| l.strip_prefix("  ").and_then(|s| s.split_whitespace().next()) == Some("serve")),
        "imp --help must hide `serve`:\n{help_text}"
    );
    run_ok(&home, &state, &["--version"]);
    let ver_out = run_ok(&home, &state, &["version", "--json"]);
    let ver: Value = serde_json::from_slice(&ver_out.stdout).expect("version json");
    assert_eq!(ver["package"], "impromptu", "{ver}");
    assert!(ver["version"].as_str().is_some_and(|s| !s.is_empty()), "{ver}");
    assert!(ver.get("commit").is_some() && ver.get("commit_url").is_some(), "{ver}");

    let status_out = run_ok(&home, &state, &["status", "--json"]);
    let status: Value = serde_json::from_slice(&status_out.stdout).expect("status json");
    assert_eq!(status["installed_count"], 0, "{status}");
    assert_eq!(status["packages"], serde_json::json!([]), "{status}");

    let list_out = run_ok(&home, &state, &["pkg", "list", "--json"]);
    let list: Value = serde_json::from_slice(&list_out.stdout).expect("pkg list json");
    let pkgs = list["packages"].as_array().expect("packages array");
    let listed: BTreeSet<&str> = pkgs.iter().filter_map(|p| p["name"].as_str()).collect();
    let expected: BTreeSet<&str> = OSS_BUILTIN_PLUGIN_NAMES
        .iter()
        .chain(impromptu::builtins::OPT_IN_UI_PACKS)
        .copied()
        .collect();
    assert_eq!(listed, expected, "{list}");
    assert_eq!(pkgs.len(), expected.len(), "no package may be listed twice: {list}");
    for &name in impromptu::builtins::OPT_IN_UI_PACKS {
        let page = pkgs.iter().find(|p| p["name"] == name).unwrap();
        assert_eq!(page["enabled"], false, "{name} must be off by default: {page}");
    }
    assert!(pkgs.iter().all(|p| p["builtin"] == true), "{list}");

    let inspect_out = run_ok(&home, &state, &["inspect", "--json"]);
    let inspect: Value = serde_json::from_slice(&inspect_out.stdout).expect("inspect json");
    assert!(inspect.is_object(), "{inspect}");

    for name in ["workbench", "swarm", "flywheel", "tasks"] {
        let out = run_ok(&home, &state, &["pkg", "uninstall", name, "--if-present", "--json"]);
        let body: Value = serde_json::from_slice(&out.stdout).expect("uninstall json");
        assert_eq!(body["already_absent"], true, "{name}: {body}");
    }

    // 0 -> 1 -> 0 lifecycle via `imp pkg {install,uninstall}`.
    let fixture = tmp.path().join("hello_skill");
    write_skill_only_pkg(&fixture, "helloskill");
    let fixture_s = fixture.to_string_lossy().into_owned();

    run_ok(&home, &state, &["pkg", "install", &fixture_s, "--local", "-y", "--json"]);
    let mid2: Value =
        serde_json::from_slice(&run_ok(&home, &state, &["status", "--json"]).stdout).unwrap();
    assert_eq!(mid2["installed_count"], 1, "{mid2}");
    run_ok(&home, &state, &["pkg", "uninstall", "helloskill", "-y", "--json"]);
    let after2: Value =
        serde_json::from_slice(&run_ok(&home, &state, &["status", "--json"]).stdout).unwrap();
    assert_eq!(after2["installed_count"], 0, "{after2}");
}

#[cfg(not(any(
    feature = "pkg-store",
    feature = "pkg-services",
    feature = "pkg-swarm",
    feature = "pkg-turn",
    feature = "pkg-models",
    feature = "pkg-agents",
    feature = "pkg-workbench",
    feature = "pkg-flywheel",
    feature = "pkg-tasks",
    feature = "pkg-automations",
)))]
#[test]
fn zero_package_mode_has_empty_builtins_and_fail_closed_diagnostics() {
    use impromptu::builtins::{oss_builtin_contract_methods, oss_embedded_plugin_ui_assets};
    use impromptu::default_config::{default_oss_plugin_roots, resolve_default_oss_config};
    use impromptu::pkg::{validate_policy_overlay_json, PkgPaths};
    use impromptu_core::pkg::PkgErrorCode;

    assert!(OSS_BUILTIN_PLUGIN_NAMES.is_empty(), "{OSS_BUILTIN_PLUGIN_NAMES:?}");
    assert!(oss_builtin_entries().is_empty());
    assert!(oss_embedded_plugin_ui_assets().is_empty());
    assert!(oss_builtin_contract_methods().is_empty());
    assert_eq!(resolve_default_oss_config().expect("default config"), None);
    assert!(default_oss_plugin_roots().is_empty());

    let (tmp, home, state) = isolated_dirs();

    let help = run_ok(&home, &state, &["--help"]);
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        !help_text.lines().any(|l| l.trim_start().starts_with("flywheel")),
        "flywheel subcommand must be gated behind pkg-flywheel:\n{help_text}"
    );

    let inspect_out = run_ok(&home, &state, &["inspect", "--json"]);
    let inspect_raw = String::from_utf8_lossy(&inspect_out.stdout);
    assert!(!inspect_raw.contains("workbench"), "unexpected workbench ref: {inspect_raw}");
    let inspect: Value = serde_json::from_str(&inspect_raw).expect("inspect json");
    assert_eq!(inspect["ok"], true, "{inspect}");
    assert_eq!(inspect["minimal"], true, "{inspect}");
    assert_eq!(inspect["builtins"], serde_json::json!([]), "{inspect}");
    assert_eq!(inspect["plugins"], serde_json::json!([]), "{inspect}");

    for (args, expected_contract) in [
        (&["--output-format", "json", "state", "--http", "127.0.0.1:0"][..], "contract:store@1"),
        (&["--output-format", "json", "state"][..], "contract:store@1"),
        (&["--output-format", "json", "serve", "state"][..], "contract:store@1"),
        (&["--output-format", "json", "agent"][..], "contract:agent_runtime@1"),
        (&["--output-format", "json", "serve", "agent"][..], "contract:agent_runtime@1"),
        (&["--output-format", "json", "run", "-p", "hi"][..], "contract:agent_runtime@1"),
        (&["--output-format", "json", "automation", "list"][..], "protocol:automations@1"),
    ] {
        let out = imp_cmd(&home, &state).args(args).output().expect("spawn imp");
        let label = format!("imp {}", args.join(" "));
        assert_no_panic(&out, &label);
        assert_eq!(out.status.code(), Some(1), "{label}: expected exit 1, got {:?}", out.status);
        let body: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!("{label}: invalid JSON ({e}): {}", String::from_utf8_lossy(&out.stdout))
        });
        assert_eq!(body["ok"], false, "{label}: {body}");
        assert_eq!(body["code"], "E_MISSING_PROVIDER", "{label}: {body}");
        assert_eq!(body["contract"], expected_contract, "{label}: {body}");
    }

    // Fail-closed package hooks (specs/packages.md, Guardrail 3 / T-PKG-02).
    let ov_err = validate_policy_overlay_json("demo", &serde_json::json!({}), true)
        .expect_err("policy overlay validation must fail closed without pkg-store");
    assert_eq!(ov_err.code, PkgErrorCode::OverlayDenied, "{ov_err}");

    let ui_pkg = tmp.path().join("uipkg");
    fs::create_dir_all(ui_pkg.join("ui")).expect("mkdir ui");
    fs::write(
        ui_pkg.join("package.toml"),
        r#"schema_version = 2
name = "uipkg"
version = "0.1.0"
kind = "package"
namespace = "uipkg"
description = "UI-slot fixture that must fail closed without UiManifestValidator."
license = "Apache-2.0"
min_imp_version = "0.0.1"

[slots.ui]
manifest = "ui/plugin.toml"
"#,
    )
    .expect("write ui package.toml");
    fs::write(
        ui_pkg.join("ui/plugin.toml"),
        "name = \"uipkg\"\nversion = \"0.1.0\"\nrpc_version = 1\n",
    )
    .expect("write ui/plugin.toml");
    let ui_out = imp_cmd(&home, &state)
        .args(["pkg", "install", &ui_pkg.to_string_lossy(), "--local", "-y"])
        .output()
        .expect("spawn imp");
    assert_no_panic(&ui_out, "ui pkg install");
    assert!(!ui_out.status.success(), "UI-slot install must fail closed without pkg-services");
    let ui_err = String::from_utf8_lossy(&ui_out.stderr);
    assert!(
        ui_err.contains("UiManifestValidator") || ui_err.contains("E_PKG_SLOT_VIOLATION"),
        "expected missing UiManifestValidator error, got: {ui_err}"
    );

    let skill_pkg = tmp.path().join("skillpkg");
    write_skill_only_pkg(&skill_pkg, "skillpkg");
    let skill_s = skill_pkg.to_string_lossy().into_owned();
    run_ok(&home, &state, &["pkg", "install", &skill_s, "--local", "-y"]);
    let keep_out = imp_cmd(&home, &state)
        .args(["pkg", "uninstall", "skillpkg", "-y", "--keep-policy-readonly"])
        .output()
        .expect("spawn imp");
    assert_no_panic(&keep_out, "uninstall --keep-policy-readonly");
    assert!(!keep_out.status.success(), "--keep-policy-readonly must fail closed without pkg-store");
    assert!(
        String::from_utf8_lossy(&keep_out.stderr).contains("contract:store@1"),
        "stderr: {}",
        String::from_utf8_lossy(&keep_out.stderr)
    );
    run_ok(&home, &state, &["pkg", "uninstall", "skillpkg", "-y"]);

    let cfg_path = home.join(".config/impromptu/config.toml");
    let paths = PkgPaths::resolve(Some(&cfg_path));
    fs::create_dir_all(&paths.generated_dir).expect("mkdir generated");
    fs::write(&paths.deprecated_schemas_path, r#"{"schema_version":1,"namespaces":{}}"#)
        .expect("write deprecated_schemas.json");
    let dep_out = imp_cmd(&home, &state)
        .args(["pkg", "install", &skill_s, "--local", "-y"])
        .output()
        .expect("spawn imp");
    assert_no_panic(&dep_out, "install with existing deprecated_schemas.json");
    assert!(
        !dep_out.status.success(),
        "existing deprecated_schemas.json must fail closed without pkg-store"
    );
    assert!(
        String::from_utf8_lossy(&dep_out.stderr).contains("contract:store@1"),
        "stderr: {}",
        String::from_utf8_lossy(&dep_out.stderr)
    );
}

#[cfg(not(feature = "ui"))]
#[test]
fn headless_minimal_ui_subcommand_fails_cleanly_without_ui_feature() {
    let (_tmp, home, state) = isolated_dirs();
    let out = imp_cmd(&home, &state)
        .args(["ui", "--listen", "127.0.0.1:0"])
        .output()
        .expect("spawn imp ui");
    assert_no_panic(&out, "imp ui without ui feature");
    assert_eq!(out.status.code(), Some(1), "status={:?}", out.status);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("UI backend is not attached"), "stderr: {stderr}");
}

#[cfg(feature = "ui")]
fn spawn_static_ui(
    home: &Path,
    state: &Path,
    stderr_path: &Path,
    extra_args: &[&str],
) -> (agent_test_common::ChildProcessGroup, String) {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    let stderr_file = fs::File::create(stderr_path).expect("create stderr log");
    let mut cmd = imp_cmd(home, state);
    cmd.args(extra_args)
        .args(["ui", "--listen", "127.0.0.1:0", "--output-format", "jsonl"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::from(stderr_file));
    let mut child = agent_test_common::ChildProcessGroup::spawn(cmd, true).expect("spawn imp ui");
    let (_, stdout, _) = child.take_std_pipes();
    let stdout = stdout.expect("piped stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        if BufReader::new(stdout).read_line(&mut line).is_ok() {
            let _ = tx.send(line);
        }
    });
    let line = rx.recv_timeout(Duration::from_secs(20)).unwrap_or_else(|e| {
        let err = fs::read_to_string(stderr_path).unwrap_or_default();
        panic!("timed out waiting for imp ui listening banner ({e}); stderr: {err}");
    });
    let banner: Value = serde_json::from_str(line.trim()).unwrap_or_else(|e| {
        let err = fs::read_to_string(stderr_path).unwrap_or_default();
        panic!("invalid imp ui banner ({e}): {line:?}; stderr: {err}");
    });
    assert_eq!(banner["event"], "listening", "{banner}");
    assert_eq!(banner["role"], "ui", "{banner}");
    assert_eq!(banner["static_only"], true, "{banner}");
    let url = banner["url"].as_str().expect("banner url").to_string();
    (child, url)
}

#[cfg(feature = "ui")]
fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("reqwest client")
}

#[cfg(all(
    feature = "ui",
    not(any(
        feature = "pkg-workbench",
        feature = "pkg-speech2text",
        feature = "pkg-models",
        feature = "pkg-flywheel",
        feature = "pkg-tasks",
        feature = "pkg-swarm",
        feature = "pkg-agents",
        feature = "pkg-permissions",
    ))
))]
#[tokio::test]
async fn static_ui_boots_zero_package_with_empty_plugins_and_no_workbench() {
    let (tmp, home, state) = isolated_dirs();
    let stderr_path = tmp.path().join("ui.stderr");
    let (mut child, url) = spawn_static_ui(&home, &state, &stderr_path, &[]);
    let client = loopback_client();

    for path in ["/healthz", "/readyz", "/"] {
        let resp = client.get(format!("{url}{path}")).send().await.expect(path);
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "GET {path}");
    }
    let resp = client.get(format!("{url}/api/mvp/plugins")).send().await.expect("mvp/plugins");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let raw = resp.text().await.expect("mvp/plugins body");
    assert!(!raw.contains("workbench"), "zero-package /api/mvp/plugins leaked workbench: {raw}");
    let body: Value = serde_json::from_str(&raw).expect("mvp/plugins json");
    assert_eq!(body["enabled"], serde_json::json!([]), "{body}");
    assert_eq!(body["disabled"], serde_json::json!([]), "{body}");

    child.kill_group();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    assert!(!stderr.contains("panicked at"), "imp ui panicked: {stderr}");
}

#[cfg(feature = "ui")]
#[tokio::test]
async fn static_ui_and_cli_boot_cleanly_with_workbench_swarm_flywheel_tasks_disabled() {
    let (tmp, home, state) = isolated_dirs();
    let cfg_dir = home.join(".config/impromptu");
    fs::create_dir_all(&cfg_dir).expect("mkdir cfg_dir");
    let cfg_path = cfg_dir.join("config.toml");
    let store_path = state.join("store.db");
    fs::write(
        &cfg_path,
        format!(
            r#"[store]
path = "{}"

[plugins.workbench]
enabled = false

[plugins.swarm]
enabled = false

[plugins.flywheel]
enabled = false

[plugins.tasks]
enabled = false
"#,
            store_path.display()
        ),
    )
    .expect("write config.toml");
    let cfg_s = cfg_path.to_string_lossy().into_owned();

    let (enabled_packs, disabled_packs) =
        impromptu::builtins::resolve_oss_static_plugin_packs(Some(&cfg_path))
            .expect("resolve static plugin packs");
    let disabled_targets = ["workbench", "swarm", "flywheel", "tasks"];
    for target in disabled_targets {
        assert!(
            enabled_packs.iter().all(|(name, _)| *name != target),
            "disabled plugin `{target}` leaked into enabled static packs"
        );
    }
    #[cfg(all(
        feature = "pkg-workbench",
        feature = "pkg-swarm",
        feature = "pkg-flywheel",
        feature = "pkg-tasks",
    ))]
    for target in disabled_targets {
        assert!(
            disabled_packs.iter().any(|name| name == target),
            "expected `{target}` in disabled static packs: {disabled_packs:?}"
        );
    }
    #[cfg(not(all(
        feature = "pkg-workbench",
        feature = "pkg-swarm",
        feature = "pkg-flywheel",
        feature = "pkg-tasks",
    )))]
    let _ = &disabled_packs;

    run_ok(&home, &state, &["--config", &cfg_s, "status", "--json"]);
    run_ok(&home, &state, &["--config", &cfg_s, "pkg", "list", "--json"]);
    run_ok(&home, &state, &["--config", &cfg_s, "inspect", "--json"]);

    let stderr_path = tmp.path().join("ui_disabled.stderr");
    let (mut child, url) = spawn_static_ui(&home, &state, &stderr_path, &["--config", &cfg_s]);
    let client = loopback_client();

    for path in ["/healthz", "/readyz", "/"] {
        let resp = client.get(format!("{url}{path}")).send().await.expect(path);
        assert_eq!(resp.status(), reqwest::StatusCode::OK, "GET {path}");
    }
    let resp = client.get(format!("{url}/api/mvp/plugins")).send().await.expect("mvp/plugins");
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.expect("mvp/plugins json");
    let enabled = body["enabled"].as_array().expect("enabled array");
    for entry in enabled {
        let name = entry["name"].as_str().unwrap_or("");
        assert!(
            !disabled_targets.contains(&name),
            "disabled plugin `{name}` appeared in /api/mvp/plugins enabled[]: {body}"
        );
    }
    let enabled_raw = serde_json::to_string(enabled).expect("serialize enabled");
    assert!(
        !enabled_raw.contains("workbench"),
        "enabled[] must not reference disabled workbench: {enabled_raw}"
    );
    child.kill_group();
    let stderr = fs::read_to_string(&stderr_path).unwrap_or_default();
    assert!(!stderr.contains("panicked at"), "imp ui panicked: {stderr}");

    #[cfg(all(
        feature = "pkg-store",
        feature = "pkg-services",
        feature = "pkg-swarm",
        feature = "pkg-turn",
        feature = "pkg-models",
    ))]
    {
        let services = impromptu::AgentServices::init(impromptu::AgentServicesInitOpts {
            cfg_path: Some(cfg_path.clone()),
            store_override: Some(store_path),
            open_store: false,
            builtin_plugin_roots: impromptu::default_config::default_oss_plugin_roots(),
            ..Default::default()
        })
        .expect("AgentServices::init with workbench/swarm/flywheel/tasks disabled");
        let effective = impromptu::resolve_effective_oop_specs(&services, Vec::new(), false, true);
        let names: BTreeSet<&str> = effective.iter().map(|s| s.name.as_str()).collect();
        for target in disabled_targets {
            assert!(
                !names.contains(target),
                "disabled plugin `{target}` must not be active in effective OOP specs: {names:?}"
            );
        }
    }

    #[cfg(feature = "pkg-workbench")]
    {
        run_ok(&home, &state, &["--config", &cfg_s, "pkg", "disable", "workbench", "-y", "--json"]);
        let paths = impromptu::pkg::PkgPaths::resolve(Some(&cfg_path));
        let mvp = impromptu::pkg::emit_mvp_plugins_json(&paths).expect("emit mvp_plugins.json");
        assert_eq!(mvp["enabled"], serde_json::json!([]), "{mvp}");
        let dis = mvp["disabled"].as_array().expect("disabled array");
        assert!(
            dis.iter().any(|v| v.as_str() == Some("workbench")),
            "expected workbench in mvp_plugins.json disabled[]: {mvp}"
        );
    }
}

#[cfg(all(feature = "ui", feature = "pkg-flywheel", feature = "pkg-services"))]
#[tokio::test]
async fn fresh_default_config_disables_flywheel_until_opted_in() {
    let (tmp, home, state) = isolated_dirs();
    let cfg_path = tmp.path().join("probe.toml");

    for (label, raw) in [
        ("empty config", ""),
        ("grant_manifest only", "[plugins.flywheel]\ngrant_manifest = true\n"),
    ] {
        fs::write(&cfg_path, raw).expect("write probe config");
        let (enabled, disabled) =
            impromptu::builtins::resolve_oss_static_plugin_packs(Some(&cfg_path))
                .expect("resolve static plugin packs");
        assert!(
            enabled.iter().all(|(name, _)| *name != "flywheel"),
            "{label}: flywheel must not be enabled by default"
        );
        assert!(
            disabled.iter().any(|name| name == "flywheel"),
            "{label}: flywheel must be listed in disabled packs: {disabled:?}"
        );
    }

    fs::write(&cfg_path, "[plugins.flywheel]\nenabled = true\n").expect("write opt-in config");
    let (enabled, disabled) =
        impromptu::builtins::resolve_oss_static_plugin_packs(Some(&cfg_path))
            .expect("resolve opted-in static plugin packs");
    assert!(enabled.iter().any(|(name, _)| *name == "flywheel"));
    assert!(disabled.iter().all(|name| name != "flywheel"));

    // Zero-config `imp ui` reports `flywheel` in `disabled[]` and omits it from `enabled[]`.
    let stderr_path = tmp.path().join("ui_fresh.stderr");
    let (mut child, url) = spawn_static_ui(&home, &state, &stderr_path, &[]);
    let client = loopback_client();
    let body: Value = client
        .get(format!("{url}/api/mvp/plugins"))
        .send()
        .await
        .expect("GET /api/mvp/plugins")
        .json()
        .await
        .expect("parse mvp/plugins");
    child.kill_group();
    let en = body["enabled"].as_array().expect("enabled array");
    let dis = body["disabled"].as_array().expect("disabled array");
    assert!(en.iter().all(|e| e["name"].as_str() != Some("flywheel")), "{body}");
    assert!(dis.iter().any(|v| v.as_str() == Some("flywheel")), "{body}");

    // Zero-config materialized `imp.default.toml` explicitly records `enabled = false`.
    let default_cfg_path = agent_test_common::with_env(
        "XDG_STATE_HOME",
        Some(state.to_str().expect("utf-8 state dir")),
        || {
            impromptu::default_config::resolve_default_oss_config()
                .expect("resolve default OSS config")
                .expect("default OSS config path")
        },
    );
    let default_cfg_raw = fs::read_to_string(&default_cfg_path).expect("read imp.default.toml");
    let parsed: toml::Value = toml::from_str(&default_cfg_raw).expect("parse imp.default.toml");
    assert_eq!(
        parsed["plugins"]["flywheel"]["enabled"].as_bool(),
        Some(false),
        "imp.default.toml must set [plugins.flywheel] enabled = false:\n{default_cfg_raw}"
    );
}
