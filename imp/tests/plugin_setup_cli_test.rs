//! End-to-end CLI tests for `imp secret {set,delete,list}`, `imp pkg {status,setup}`, and
//! `imp doctor`:
//! - Rejects any `--value` / `-v` / trailing value positional on `imp secret set` (secrets never
//!   enter `argv`).
//! - Verifies hermetic `0600` AEAD vault roundtrip via `--stdin`, `DoorClass::OneWay` cross-plugin
//!   `--grant`, `imp pkg status --json`, `imp pkg setup <id>` (`--dry-run`, non-TTY one-way
//!   refusal without `--yes`, `--install --yes`, `--uninstall --yes`), and `imp doctor` (including
//!   insecure `0644` vault detection and `--strict`), with zero secret leakage across all outputs
//!   and files on disk.

use clap::Parser;
use impromptu::cli::AgentCli;
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

#[test]
fn imp_secret_set_strictly_rejects_value_in_argv() {
    for forbidden in [
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "--value", "sk-test-secret-99999"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "--value=sk-test-secret-99999"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "-v", "sk-test-secret-99999"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "sk-test-secret-99999"][..],
        &["imp", "pkg", "setup", "claude", "--key", "ANTHROPIC_API_KEY"][..],
        &["imp", "pkg", "setup", "claude", "--verify", "--install", "claude"][..],
        &["imp", "pkg", "setup", "claude", "--verify", "--uninstall", "claude"][..],
        &["imp", "plugin", "status", "--json"][..],
        &["imp", "pkg", "status", "--json"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "--plugin", "claude"][..],
        &["imp", "plugin", "setup", "claude", "--verify", "--json"][..],
    ] {
        assert!(
            AgentCli::try_parse_from(forbidden).is_err(),
            "clap MUST reject invalid/removed argv: {forbidden:?}"
        );
    }

    // Valid forms: interactive TTY default, --stdin, --plugin, --grant --yes, list/delete, pkg
    // status/setup, and doctor.
    for valid in [
        &["imp", "secret", "set", "ANTHROPIC_API_KEY"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "--stdin", "--pkg", "claude"][..],
        &["imp", "secret", "set", "ANTHROPIC_API_KEY", "--pkg", "claude", "--grant", "--yes"][..],
        &["imp", "secret", "delete", "ANTHROPIC_API_KEY", "--pkg", "claude", "--json"][..],
        &["imp", "secret", "list", "--json"][..],
        &["imp", "pkg", "list", "--json"][..],
        &["imp", "status", "--check", "--pkg", "claude", "--json"][..],
        &["imp", "pkg", "setup", "claude", "--install", "claude", "--dry-run", "--json"][..],
        &["imp", "pkg", "setup", "claude", "--uninstall", "claude", "--yes"][..],
        &["imp", "pkg", "setup", "claude", "--verify", "--json"][..],
        &["imp", "pkg", "setup", "claude", "--verify", "--key", "ANTHROPIC_API_KEY"][..],
        &["imp", "status", "--check", "--strict", "--json"][..],
    ] {
        assert!(
            AgentCli::try_parse_from(valid).is_ok(),
            "expected valid CLI syntax: {valid:?}"
        );
    }
}

fn run_imp(
    home: &Path,
    bin_dir: &Path,
    cfg_path: &Path,
    args: &[&str],
    stdin_data: Option<&[u8]>,
) -> Output {
    let imp = agent_test_common::find_runfile_any(&["imp"]);
    let base_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
    let path_env = format!("{}:{base_path}", bin_dir.display());
    let mut cmd = Command::new(imp);
    cmd.arg("--config")
        .arg(cfg_path)
        .args(args)
        .env("PATH", path_env)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("IMP_SECRET_BACKEND", "vault")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("CLI_TEST_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env_remove("META_API_KEY")
        .env_remove("XAI_API_KEY")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_data.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    let mut child = cmd.spawn().expect("spawn imp");
    if let Some(bytes) = stdin_data {
        child.stdin.take().unwrap().write_all(bytes).expect("write stdin");
    }
    child.wait_with_output().expect("wait imp")
}

#[test]
fn imp_secret_plugin_status_setup_and_doctor_e2e_hermetic() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).unwrap();

    let bin_dir = tmp.path().join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    let fake_cli = bin_dir.join("sample-agent-cli");
    let installer = tmp.path().join("pkg.sh");
    fs::write(
        &installer,
        format!(
            "#!/bin/sh\nset -eu\nif [ \"$1\" = install ]; then\n  printf '#!/bin/sh\\necho \"SampleAgent 3.2.1\"\\n' > \"{b}\"\n  chmod 755 \"{b}\"\nelse\n  rm -f \"{b}\"\nfi\n",
            b = fake_cli.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&installer, fs::Permissions::from_mode(0o755)).unwrap();

    let plugin_dir = tmp.path().join("plugins/sample");
    fs::create_dir_all(&plugin_dir).unwrap();
    let os = impromptu_core::plugin::manifest::SetupOsRecipes::current_os();
    fs::write(
        plugin_dir.join("plugin.toml"),
        format!(
            r#"
name = "sample"
description = "Sample plugin with declarative [setup]"

[setup]
[[setup.requires_binaries]]
name = "SampleAgent CLI"
binary = "sample-agent-cli"
min_version = "3.0.0"
version_args = ["--version"]
identity_match = "SampleAgent"

[[setup.requires_binaries.install.{os}]]
id = "pkg"
label = "Install SampleAgent"
cmd = ["{inst}", "install"]

[[setup.requires_binaries.uninstall.{os}]]
id = "pkg"
label = "Uninstall SampleAgent"
cmd = ["{inst}", "uninstall"]

[[setup.secrets]]
key = "CLI_TEST_KEY"
description = "Sample API key"
"#,
            inst = installer.display(),
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, format!("[plugins]\npaths = [\"{}\"]\n", plugin_dir.display())).unwrap();

    let secret = "sk-test-secret-99999";

    // 1. `imp pkg status sample --json` -> `needs_binary` (never runs installer); removed
    //    `imp plugin status` alias exits non-zero as an unknown subcommand.
    let removed = run_imp(&home, &bin_dir, &cfg_path, &["plugin", "status", "sample", "--json"], None);
    assert!(!removed.status.success(), "removed `imp plugin status` must fail cleanly");
    let out = run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--pkg", "sample", "--json"], None);
    assert!(out.status.success(), "pkg status failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(
        String::from_utf8_lossy(&out.stderr).trim().is_empty(),
        "unexpected stderr on `imp pkg status`: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let st_json: Value = serde_json::from_slice::<Value>(&out.stdout).unwrap()["doctor"].clone();
    assert!(st_json.get("secret_store").is_some(), "missing secret_store: {st_json}");
    let sample_st = st_json
        .get("plugins")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .or_else(|| st_json.as_array().and_then(|a| a.first()))
        .unwrap_or(&st_json);
    assert_eq!(sample_st["state"], "needs_binary", "unexpected status json: {st_json}");
    assert!(!fake_cli.exists());

    // 2. `imp doctor --plugin sample --strict --json` exits non-zero while `sample` is not Ready.
    let doc_pre =
        run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--strict", "--pkg", "sample", "--json"], None);
    assert!(!doc_pre.status.success(), "doctor --strict must fail when setup incomplete");
    let status_check_strict = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["status", "--check", "--strict", "--pkg", "sample", "--json"],
        None,
    );
    assert!(
        !status_check_strict.status.success(),
        "status --check --strict must fail when setup incomplete: stdout={}",
        String::from_utf8_lossy(&status_check_strict.stdout)
    );

    // 3. `imp pkg setup sample --install --dry-run --json` previews without executing;
    //    `--install` without `--yes` on non-TTY refuses DoorClass::OneWay; `--install --yes` installs!
    let dry = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["pkg", "setup", "sample", "--install", "sample-agent-cli", "--dry-run", "--json"],
        None,
    );
    assert!(dry.status.success(), "dry-run failed: {}", String::from_utf8_lossy(&dry.stderr));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["plugin"], "sample", "{dry_json}");
    assert!(!fake_cli.exists());

    let no_yes = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["pkg", "setup", "sample", "--install", "sample-agent-cli"],
        None,
    );
    assert!(!no_yes.status.success(), "non-TTY install without --yes must fail closed");
    assert!(!fake_cli.exists());

    let inst = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["pkg", "setup", "sample", "--install", "sample-agent-cli", "--yes", "--json"],
        None,
    );
    assert!(inst.status.success(), "install --yes failed: {}", String::from_utf8_lossy(&inst.stderr));
    assert!(fake_cli.exists());

    // 4. `imp secret set CLI_TEST_KEY --plugin sample --stdin --json` stores into 0600 vault with
    //    zero plaintext in stdout/stderr/disk and flips `sample` to `ready`!
    let set_out = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "CLI_TEST_KEY", "--pkg", "sample", "--stdin", "--json"],
        Some(format!("{secret}\n").as_bytes()),
    );
    assert!(
        set_out.status.success(),
        "secret set failed: {}",
        String::from_utf8_lossy(&set_out.stderr)
    );
    let set_stdout = String::from_utf8_lossy(&set_out.stdout);
    let set_stderr = String::from_utf8_lossy(&set_out.stderr);
    assert!(!set_stdout.contains(secret) && !set_stderr.contains(secret));

    let list_out = run_imp(&home, &bin_dir, &cfg_path, &["secret", "list", "--json"], None);
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(!list_stdout.contains(secret));
    let listed: Value = serde_json::from_str(&list_stdout).unwrap();
    let arr = listed.as_array().or_else(|| listed["secrets"].as_array()).expect("secrets array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["key"], "CLI_TEST_KEY");
    assert_eq!(arr[0]["backend"], "vault");

    // 5. Global secret + `DoorClass::OneWay` cross-plugin `--grant` requires `--yes` on non-TTY.
    let g_set = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "SHARED_PROVIDER_KEY", "--stdin", "--json"],
        Some(b"sk-shared-provider-44444\n"),
    );
    assert!(g_set.status.success());
    let g_deny = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "SHARED_PROVIDER_KEY", "--pkg", "sample", "--grant"],
        None,
    );
    assert!(!g_deny.status.success(), "non-TTY --grant without --yes must fail closed");
    let g_ok = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "SHARED_PROVIDER_KEY", "--pkg", "sample", "--grant", "--yes", "--json"],
        None,
    );
    assert!(g_ok.status.success(), "grant --yes failed: {}", String::from_utf8_lossy(&g_ok.stderr));

    // 6. `imp pkg status sample --json` -> `ready` & `imp doctor --plugin sample --strict --json`
    //    exits 0 with 0600 vault!
    let ready = run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--pkg", "sample", "--json"], None);
    assert!(ready.status.success());
    let ready_str = String::from_utf8_lossy(&ready.stdout);
    assert!(!ready_str.contains(secret));
    let ready_json: Value = serde_json::from_str::<Value>(&ready_str).unwrap()["doctor"].clone();
    let sample_ready = ready_json
        .get("plugins")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .or_else(|| ready_json.as_array().and_then(|a| a.first()))
        .unwrap_or(&ready_json);
    assert_eq!(sample_ready["state"], "ready", "unexpected ready json: {ready_json}");

    let doc_ok =
        run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--strict", "--pkg", "sample", "--json"], None);
    assert!(
        doc_ok.status.success(),
        "doctor --strict failed on Ready plugin: out={} err={}",
        String::from_utf8_lossy(&doc_ok.stdout),
        String::from_utf8_lossy(&doc_ok.stderr)
    );
    let doc_json: Value = serde_json::from_slice::<Value>(&doc_ok.stdout).unwrap()["doctor"].clone();
    let vault_path = doc_json["secret_store"]["vault_path"].as_str().expect("vault_path");
    assert_eq!(fs::metadata(vault_path).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(!String::from_utf8_lossy(&fs::read(vault_path).unwrap()).contains(secret));

    // Loosening vault mode to 0644 makes `imp doctor` exit non-zero immediately; restoring heals.
    fs::set_permissions(vault_path, fs::Permissions::from_mode(0o644)).unwrap();
    let doc_bad = run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--pkg", "sample", "--json"], None);
    assert!(!doc_bad.status.success(), "doctor must fail when vault permissions are 0644");
    fs::set_permissions(vault_path, fs::Permissions::from_mode(0o600)).unwrap();

    // 7. 1-step `imp secret delete` + 1-step `imp pkg setup sample --uninstall <bin> --yes`.
    let del = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "delete", "CLI_TEST_KEY", "--pkg", "sample", "--json"],
        None,
    );
    assert!(del.status.success());
    let uninst = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &[
            "pkg",
            "setup",
            "sample",
            "--uninstall",
            "sample-agent-cli",
            "--yes",
            "--json",
        ],
        None,
    );
    assert!(
        uninst.status.success(),
        "uninstall failed: {}",
        String::from_utf8_lossy(&uninst.stderr)
    );
    assert!(!fake_cli.exists());
}

#[test]
fn imp_plugin_setup_surfaces_onboarding_and_zero_echo_format_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("bin");
    let pdir = tmp.path().join("plugins/demo");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&pdir).unwrap();
    fs::write(
        pdir.join("plugin.toml"),
        r#"
name = "demo"
version = "0.1.0"
default_enabled = false
[contracts]
model_provider = 1
[setup]
docs_url = "https://example.com/docs"
last_verified = "2026-12-24"
update_instructions = "Rotate DEMO_KEY in the console and re-run imp secret set."
[[setup.steps]]
id = "detect"
kind = "detect"
title = "Check existing key"
body = "Checks DEMO_KEY in keychain, vault, or environment."
[[setup.steps]]
id = "secret"
kind = "secret"
secret_key = "DEMO_KEY"
title = "Save DEMO_KEY"
body = "Create a key and save it."
url = "https://example.com/keys"
url_label = "Open Demo Console"
[[setup.steps]]
id = "verify"
kind = "verify"
title = "Verify and enable"
body = "Confirm Ready."
[[setup.secrets]]
key = "DEMO_KEY"
optional = false
key_prefix = "dm-"
format_hint = "Starts with dm- with no spaces."
help_url = "https://example.com/keys"
find_instructions = "Click Create Key in Demo Console."
update_instructions = "Overwrite DEMO_KEY via imp secret set DEMO_KEY --pkg demo."
validate = { kind = "http_get", url = "https://api.example.com/v1/models", header = "x-api-key" }
"#,
    )
    .unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, format!("[plugins]\npaths = [{:?}]\n", pdir.display().to_string())).unwrap();

    // Default-OFF provider passes `imp doctor --strict` with zero issues.
    let doc = run_imp(&home, &bin_dir, &cfg_path, &["status", "--check", "--strict", "--json"], None);
    assert!(doc.status.success(), "stderr={}", String::from_utf8_lossy(&doc.stderr));

    // Text output shows declarative steps, console URL, format hint, and find/update copy.
    let txt = run_imp(&home, &bin_dir, &cfg_path, &["pkg", "setup", "demo"], None);
    assert!(txt.status.success(), "stderr={}", String::from_utf8_lossy(&txt.stderr));
    let out_txt = String::from_utf8_lossy(&txt.stdout);
    for needle in [
        "https://example.com/docs",
        "2026-12-24",
        "Open Demo Console: https://example.com/keys",
        "Starts with dm- with no spaces.",
        "Click Create Key in Demo Console.",
        "Overwrite DEMO_KEY via imp secret set DEMO_KEY --pkg demo.",
    ] {
        assert!(out_txt.contains(needle), "missing {needle:?} in:\n{out_txt}");
    }

    // Ambient env var auto-detect reports already_authenticated via environment + can_override_key.
    let env_secret = "dm-ambient-env-secret-77319";
    let env_out = Command::new(agent_test_common::find_runfile_any(&["imp"]))
        .arg("--config")
        .arg(&cfg_path)
        .args(["pkg", "setup", "demo", "--json"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("IMP_SECRET_BACKEND", "vault")
        .env("DEMO_KEY", env_secret)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .output()
        .expect("run imp with DEMO_KEY");
    assert!(env_out.status.success());
    let env_s = String::from_utf8_lossy(&env_out.stdout);
    assert!(!env_s.contains(env_secret));
    let env_v: Value = serde_json::from_str(&env_s).unwrap();
    assert_eq!(env_v["onboarding"]["auto_detected"]["already_authenticated"], true);
    assert_eq!(env_v["onboarding"]["auto_detected"]["sources"], serde_json::json!(["environment"]));
    assert_eq!(env_v["onboarding"]["auto_detected"]["can_override_key"], true);
    assert_eq!(env_v["onboarding"]["steps"][1]["status"], "complete");
    assert_eq!(env_v["onboarding"]["steps"][1]["can_override"], true);

    // Mismatched prefix produces advisory format_warning without echoing the secret.
    let raw = "wrong-prefix-secret-token-44821";
    let set = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "DEMO_KEY", "--pkg", "demo", "--stdin", "--json"],
        Some(raw.as_bytes()),
    );
    assert!(set.status.success(), "stderr={}", String::from_utf8_lossy(&set.stderr));
    let set_s = String::from_utf8_lossy(&set.stdout);
    assert!(!set_s.contains(raw) && !set_s.contains("wrong-prefix"));
    let set_v: Value = serde_json::from_str(&set_s).unwrap();
    assert!(set_v["format_warning"].as_str().is_some_and(|w| w.contains("dm-")));

    // JSON setup report reflects auto_detected + can_override_key + default_enabled = false.
    let js = run_imp(&home, &bin_dir, &cfg_path, &["pkg", "setup", "demo", "--json"], None);
    assert!(js.status.success());
    let js_s = String::from_utf8_lossy(&js.stdout);
    assert!(!js_s.contains(raw));
    let v: Value = serde_json::from_str(&js_s).unwrap();
    assert_eq!(v["default_enabled"], false);
    assert_eq!(v["is_harness_provider"], true);
    assert_eq!(v["onboarding"]["auto_detected"]["already_authenticated"], true);
    assert_eq!(v["onboarding"]["auto_detected"]["can_override_key"], true);
    assert_eq!(v["onboarding"]["steps"][1]["status"], "complete");
    assert_eq!(v["onboarding"]["steps"][1]["can_override"], true);
}

#[test]
fn imp_builtin_provider_setup_secret_and_doctor_work_on_fresh_config() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("empty_bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, "").unwrap();

    // Hermetic empty PATH so host-installed CLIs (claude/codex/etc.) are never probed.
    let run_hermetic = |args: &[&str], stdin_data: Option<&[u8]>| -> Output {
        let mut cmd = Command::new(agent_test_common::find_runfile_any(&["imp"]));
        cmd.arg("--config")
            .arg(&cfg_path)
            .args(args)
            .env("PATH", &bin_dir)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("IMP_SECRET_BACKEND", "vault")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("GEMINI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("OPENAI_API_KEY")
            .env_remove("META_API_KEY")
            .env_remove("XAI_API_KEY")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(if stdin_data.is_some() { Stdio::piped() } else { Stdio::null() });
        let mut child = cmd.spawn().expect("spawn imp");
        if let Some(bytes) = stdin_data {
            child.stdin.take().unwrap().write_all(bytes).expect("write stdin");
        }
        child.wait_with_output().expect("wait imp")
    };

    for id in ["gemini", "grok", "claude", "codex", "agy", "opencode", "muse", "acp"] {
        let out = run_hermetic(&["pkg", "setup", id, "--json"], None);
        assert!(
            out.status.success(),
            "imp pkg setup {id} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["plugin"], id);
        assert_eq!(v["enabled"], false);
        assert_eq!(v["default_enabled"], false);
        assert_eq!(v["is_harness_provider"], true);
        assert_eq!(v["onboarding"]["auto_detected"]["already_authenticated"], false);
        assert!(
            !v["onboarding"]["auto_detected"]["can_override_key"].as_bool().unwrap_or(false),
            "fresh unconfigured {id} must not report can_override_key=true"
        );
        assert!(!v["onboarding"]["steps"].as_array().unwrap().is_empty());
    }

    // Default-OFF builtins pass `imp doctor --strict --json` with zero issues.
    let doc_off = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(doc_off.status.success(), "stderr={}", String::from_utf8_lossy(&doc_off.stderr));
    let doc_off_v: Value = serde_json::from_slice::<Value>(&doc_off.stdout).unwrap()["doctor"].clone();
    assert_eq!(doc_off_v["ok"], true);
    assert_eq!(doc_off_v["unready_enabled"], serde_json::json!([]));
    let names: Vec<&str> = doc_off_v["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["plugin"].as_str())
        .collect();
    for id in ["gemini", "grok", "claude", "codex", "agy", "opencode", "muse", "acp"] {
        assert!(names.contains(&id), "doctor missing builtin {id}: {names:?}");
    }

    // Enabling builtin `gemini` without a key fails `imp doctor --strict --json`.
    fs::write(&cfg_path, "[plugins.gemini]\nenabled = true\n").unwrap();
    let doc_missing = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(!doc_missing.status.success(), "expected strict doctor failure for unready gemini");
    let doc_missing_v: Value = serde_json::from_slice::<Value>(&doc_missing.stdout).unwrap()["doctor"].clone();
    assert_eq!(doc_missing_v["ok"], false);
    assert_eq!(doc_missing_v["unready_enabled"], serde_json::json!(["gemini"]));

    // Setting a non-`AIza` key for builtin `gemini` emits zero-echo advisory `format_warning`.
    let raw = "not-a-gemini-key-secret-99173";
    let set = run_hermetic(
        &["secret", "set", "GEMINI_API_KEY", "--pkg", "gemini", "--stdin", "--json"],
        Some(raw.as_bytes()),
    );
    assert!(set.status.success(), "stderr={}", String::from_utf8_lossy(&set.stderr));
    let set_s = String::from_utf8_lossy(&set.stdout);
    let set_err = String::from_utf8_lossy(&set.stderr);
    assert!(!set_s.contains(raw) && !set_s.contains("not-a-gemini-key"));
    assert!(!set_err.contains(raw) && !set_err.contains("not-a-gemini-key"));
    let set_v: Value = serde_json::from_str(&set_s).unwrap();
    assert!(
        set_v["format_warning"].as_str().is_some_and(|w| w.contains("AIza")),
        "expected AIza format_warning, got: {set_v}"
    );

    // With `GEMINI_API_KEY` stored, `imp doctor --strict --json` succeeds again.
    let doc_ready = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(doc_ready.status.success(), "stderr={}", String::from_utf8_lossy(&doc_ready.stderr));

    // Builtin `grok` is API-key-only, fails strict doctor & `--verify` when missing `XAI_API_KEY`,
    // emits a zero-echo `xai-` format warning on a mismatched key, and flips ready once stored.
    let grok_setup = run_hermetic(&["pkg", "setup", "grok", "--json"], None);
    assert!(grok_setup.status.success(), "stderr={}", String::from_utf8_lossy(&grok_setup.stderr));
    let grok_v: Value = serde_json::from_slice(&grok_setup.stdout).unwrap();
    assert_eq!(grok_v["display_name"], "Grok (xAI)");
    assert_eq!(grok_v["sort_order"], 35);
    assert_eq!(grok_v["cli_access"]["declared"], false);
    assert_eq!(grok_v["api_access"]["declared"], true);
    assert_eq!(grok_v["models"][0]["id"], "grok/grok-4.7");

    let grok_verify_missing = run_hermetic(&["pkg", "setup", "grok", "--verify", "--json"], None);
    let grok_vm_s = String::from_utf8_lossy(&grok_verify_missing.stdout);
    let grok_vm: Value = serde_json::from_str(&grok_vm_s)
        .unwrap_or_else(|e| panic!("verify json ({e}): stdout={grok_vm_s}"));
    assert_eq!(grok_vm["status"], "missing_secret", "{grok_vm}");

    fs::write(&cfg_path, "[plugins.grok]\nenabled = true\n").unwrap();
    let doc_grok_missing = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(!doc_grok_missing.status.success(), "expected strict doctor failure for unready grok");
    let doc_grok_missing_v: Value =
        serde_json::from_slice::<Value>(&doc_grok_missing.stdout).unwrap()["doctor"].clone();
    assert_eq!(doc_grok_missing_v["unready_enabled"], serde_json::json!(["grok"]));

    let grok_bad = "not-a-grok-key-secret-7701";
    let grok_set_bad = run_hermetic(
        &["secret", "set", "XAI_API_KEY", "--pkg", "grok", "--stdin", "--json"],
        Some(grok_bad.as_bytes()),
    );
    assert!(grok_set_bad.status.success(), "stderr={}", String::from_utf8_lossy(&grok_set_bad.stderr));
    let grok_bad_s = String::from_utf8_lossy(&grok_set_bad.stdout);
    let grok_bad_err = String::from_utf8_lossy(&grok_set_bad.stderr);
    assert!(!grok_bad_s.contains(grok_bad) && !grok_bad_err.contains(grok_bad));
    let grok_bad_v: Value = serde_json::from_str(&grok_bad_s).unwrap();
    assert!(
        grok_bad_v["format_warning"].as_str().is_some_and(|w| w.contains("xai-")),
        "expected xai- format_warning for grok, got: {grok_bad_v}"
    );

    let grok_good = format!("{}{}", "xai-", "test-only-key-7701-abcdef");
    let grok_set_good = run_hermetic(
        &["secret", "set", "XAI_API_KEY", "--pkg", "grok", "--stdin", "--json"],
        Some(grok_good.as_bytes()),
    );
    assert!(grok_set_good.status.success(), "stderr={}", String::from_utf8_lossy(&grok_set_good.stderr));
    let grok_good_s = String::from_utf8_lossy(&grok_set_good.stdout);
    assert!(!grok_good_s.contains(&grok_good));
    let grok_good_v: Value = serde_json::from_str(&grok_good_s).unwrap();
    assert!(grok_good_v.get("format_warning").is_none_or(Value::is_null), "{grok_good_v}");

    let doc_grok_ready = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(doc_grok_ready.status.success(), "stderr={}", String::from_utf8_lossy(&doc_grok_ready.stderr));

    // Enabling derived ACP provider `agy` without its CLI fails strict doctor, and `muse`
    // inherits its `LLM_` advisory format hint on `imp secret set --pkg muse`.
    fs::write(&cfg_path, "[plugins.agy]\nenabled = true\n").unwrap();
    let doc_agy = run_hermetic(&["status", "--check", "--strict", "--json"], None);
    assert!(!doc_agy.status.success(), "expected strict doctor failure for unready agy");
    let doc_agy_v: Value = serde_json::from_slice::<Value>(&doc_agy.stdout).unwrap()["doctor"].clone();
    assert_eq!(doc_agy_v["unready_enabled"], serde_json::json!(["agy"]));

    let muse_raw = "not-a-muse-key-secret-7688";
    let muse_set = run_hermetic(
        &["secret", "set", "META_API_KEY", "--pkg", "muse", "--stdin", "--json"],
        Some(muse_raw.as_bytes()),
    );
    assert!(muse_set.status.success(), "stderr={}", String::from_utf8_lossy(&muse_set.stderr));
    let muse_s = String::from_utf8_lossy(&muse_set.stdout);
    assert!(!muse_s.contains(muse_raw));
    let muse_v: Value = serde_json::from_str(&muse_s).unwrap();
    assert!(
        muse_v["format_warning"].as_str().is_some_and(|w| w.contains("LLM_")),
        "expected LLM_ format_warning for muse, got: {muse_v}"
    );
}

#[test]
fn imp_plugin_setup_verify_cli_parity_and_zero_secret_echo() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let bin_dir = tmp.path().join("bin");
    let prov_dir = tmp.path().join("cliverify");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();
    fs::create_dir_all(&prov_dir).unwrap();

    let auth_script = bin_dir.join("cliverify-auth");
    fs::write(&auth_script, "#!/bin/sh\necho '{\"loggedIn\":true}'\n").unwrap();
    fs::set_permissions(&auth_script, fs::Permissions::from_mode(0o755)).unwrap();

    fs::write(
        prov_dir.join("plugin.toml"),
        format!(
            r#"
name = "cliverify"
version = "0.1.0"
default_enabled = false

[setup]
docs_url = "https://docs.example.com/cliverify"
update_instructions = "Rotate key in console."
last_verified = "2026-12-24"

[setup.auth]
label = "CLI Verify"
probe_cmd = ["{script}"]
probe_format = "json"
ok_json_path = "loggedIn"
login_cmd = ["cliverify", "login"]
satisfies_secrets = ["CLI_VERIFY_KEY"]

[[setup.secrets]]
key = "CLI_VERIFY_KEY"
optional = true
help_url = "https://console.example.com/keys"
[setup.secrets.validate]
kind = "http_get"
url = "https://127.0.0.1/v1/models"
header = "x-api-key"

[[setup.secrets]]
key = "CLI_MISSING_KEY"
optional = true
help_url = "https://console.example.com/keys"
[setup.secrets.validate]
kind = "http_get"
url = "https://api.example.com/v1/models"
header = "x-api-key"
"#,
            script = auth_script.display()
        ),
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    fs::write(&cfg_path, format!("[plugins]\npaths = [\"{}\"]\n", prov_dir.display())).unwrap();

    // 1. Default --verify falls back to [setup.auth] and exits 0.
    let ok = run_imp(&home, &bin_dir, &cfg_path, &["pkg", "setup", "cliverify", "--verify", "--json"], None);
    assert!(ok.status.success(), "stderr={}", String::from_utf8_lossy(&ok.stderr));
    let ok_v: Value = serde_json::from_slice(&ok.stdout).unwrap();
    assert_eq!(ok_v["ok"], true);
    assert_eq!(ok_v["status"], "verified");

    // 2. --verify --key on unsaved public-URL secret exits non-zero with missing_secret (no network).
    let miss = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["pkg", "setup", "cliverify", "--verify", "--key", "CLI_MISSING_KEY", "--json"],
        None,
    );
    assert!(!miss.status.success());
    let miss_v: Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert_eq!(miss_v["status"], "missing_secret");

    // 3. Save secret via --stdin; --verify --key blocks loopback SSRF and never echoes secret.
    let secret = "cli-verify-secret-sentinel-55102";
    let set = run_imp(
        &home,
        &bin_dir,
        &cfg_path,
        &["secret", "set", "CLI_VERIFY_KEY", "--pkg", "cliverify", "--stdin", "--json"],
        Some(secret.as_bytes()),
    );
    assert!(set.status.success(), "stderr={}", String::from_utf8_lossy(&set.stderr));

    for extra in [&["--json"][..], &[][..]] {
        let mut args = vec!["pkg", "setup", "cliverify", "--verify", "--key", "CLI_VERIFY_KEY"];
        args.extend_from_slice(extra);
        let blk = run_imp(&home, &bin_dir, &cfg_path, &args, None);
        assert!(!blk.status.success());
        let stdout = String::from_utf8_lossy(&blk.stdout);
        let stderr = String::from_utf8_lossy(&blk.stderr);
        assert!(!stdout.contains(secret), "secret leaked in stdout: {stdout}");
        assert!(!stderr.contains(secret), "secret leaked in stderr: {stderr}");
        if !extra.is_empty() {
            let v: Value = serde_json::from_str(&stdout).unwrap();
            assert_eq!(v["ok"], false);
            assert_eq!(v["status"], "blocked");
        } else {
            assert!(stdout.contains("FAIL [blocked]"), "stdout={stdout}");
        }
    }
}
