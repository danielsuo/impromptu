use agent_test_common as common;
use clap::Parser;
use impromptu::{AgentCli, EngineCommand, PluginCommand};
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

fn imp_bin_cmd(home: &Path, xdg_data: &Path, xdg_cfg: &Path) -> Command {
    let mut cmd = Command::new(common::find_imp_binary());
    cmd.env("HOME", home)
        .env("XDG_DATA_HOME", xdg_data)
        .env("XDG_CONFIG_HOME", xdg_cfg)
        .env("XDG_STATE_HOME", home.join("state"));
    cmd
}

fn run_imp(
    home: &Path,
    xdg_data: &Path,
    xdg_cfg: &Path,
    args: &[&str],
    stdin_data: Option<&str>,
) -> std::process::Output {
    let mut cmd = imp_bin_cmd(home, xdg_data, xdg_cfg);
    cmd.args(args);
    if let Some(input) = stdin_data {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = cmd.spawn().expect("spawn imp");
        child
            .stdin
            .as_mut()
            .expect("stdin")
            .write_all(input.as_bytes())
            .expect("write stdin");
        child.wait_with_output().expect("wait imp")
    } else {
        cmd.output().expect("run imp")
    }
}

fn git_cmd(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn cli_parses_all_plugin_subcommands_cleanly() {
    let cases: &[&[&str]] = &[
        &["imp", "plugin", "add", "owner/repo", "--yes", "--name", "custom"],
        &["imp", "plugin", "remove", "custom"],
        &["imp", "plugin", "update"],
        &["imp", "plugin", "update", "custom"],
        &["imp", "plugin", "list", "--json"],
        &["imp", "plugin", "sync", "--yes"],
        &["imp", "plugin", "init", "demo", "--dir", "/tmp/demo"],
        &["imp", "plugin", "test", "demo", "hello", "{\"name\":\"world\"}"],
        &["imp", "plugin", "schema"],
        &["imp", "plugin", "check", "--all", "--live"],
        &["imp", "plugin", "sync-manifest", "demo"],
        &["imp", "plugin", "share", "demo", "--out", "demo.tar.gz", "--config-snippet", "--json"],
        &["imp", "plugin", "share", "--session", "sess-1", "--store", "store.db"],
        &[
            "imp",
            "plugin",
            "registry",
            "add",
            "--name",
            "demo",
            "--source",
            "owner/repo",
            "--contract",
            "tools=1",
        ],
        &["imp", "plugin", "registry", "list", "--json"],
        &["imp", "plugin", "registry", "validate", "--json"],
        &["imp", "plugin", "registry", "remove", "demo"],
        &["imp", "plugin", "compat", "--all", "--json"],
        &[
            "imp",
            "plugin",
            "compat",
            "--registry",
            "/tmp/reg.toml",
            "--emit-patch",
            "/tmp/p",
            "--emit-issues",
            "/tmp/i",
        ],
    ];
    for argv in cases {
        let parsed = AgentCli::try_parse_from(*argv).unwrap_or_else(|e| panic!("{argv:?}: {e}"));
        assert!(matches!(parsed.command, Some(EngineCommand::Plugin { .. })));
    }
    let add = AgentCli::try_parse_from(["imp", "plugin", "add", "./local", "-y"]).unwrap();
    assert_eq!(
        add.command,
        Some(EngineCommand::Plugin {
            command: PluginCommand::Add { source: "./local".into(), name: None, yes: true }
        })
    );

    let tmp = tempfile::tempdir().unwrap();
    let help = run_imp(tmp.path(), tmp.path(), tmp.path(), &["plugin", "--help"], None);
    assert!(help.status.success());
    let help_text = String::from_utf8_lossy(&help.stdout);
    for sub in [
        "add",
        "remove",
        "update",
        "list",
        "sync",
        "init",
        "test",
        "schema",
        "check",
        "sync-manifest",
        "share",
        "registry",
        "compat",
    ] {
        assert!(help_text.contains(sub), "missing `{sub}` in `imp plugin --help`:\n{help_text}");
    }
}

#[test]
fn plugin_cli_boundary_has_no_agent_runtime_imports() {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.join("src/cli/plugin.rs").is_file())
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    for rel in [
        "src/cli/plugin.rs",
        "src/cli/plugin/lifecycle.rs",
        "src/cli/plugin/scaffold.rs",
        "src/cli/plugin_archive.rs",
        "src/cli/plugin_check.rs",
        "src/cli/plugin_check/toggle.rs",
        "src/cli/plugin_git.rs",
        "src/cli/plugin_share.rs",
        "src/cli/plugin_share/export.rs",
        "src/cli/plugin_share/install.rs",
        "src/cli/plugin_toml.rs",
    ] {
        let src = std::fs::read_to_string(manifest_dir.join(rel)).expect("read cli source");
        for forbidden in ["AgentSupervisor", "AgentServices", "impromptu_ui", "crate::lifecycle"] {
            assert!(
                !src.contains(forbidden),
                "{rel} must stay isolated from agent runtime symbol {forbidden}"
            );
        }
    }
}

#[test]
fn plugin_init_and_test_execute_tool_against_temp_store() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let plugin_dir = tmp.path().join("greeter");

    let init_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "init", "greeter", "--dir", plugin_dir.to_str().unwrap()],
        None,
    );
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );
    assert!(plugin_dir.join("plugin.toml").is_file());
    assert!(plugin_dir.join("run.sh").is_file());
    assert!(plugin_dir.join("skills/greeter/SKILL.md").is_file());

    let test_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "test", plugin_dir.to_str().unwrap(), "hello", r#"{"name":"impromptu"}"#],
        None,
    );
    assert!(
        test_out.status.success(),
        "plugin test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&test_out.stdout),
        String::from_utf8_lossy(&test_out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&test_out.stdout).trim(), "Hello, impromptu!");

    let bad_tool = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "test", plugin_dir.to_str().unwrap(), "missing_tool", "{}"],
        None,
    );
    assert!(!bad_tool.status.success());
    assert!(String::from_utf8_lossy(&bad_tool.stderr).contains("available: hello"));
}

#[test]
fn plugin_add_local_prompt_preserves_toml_comments_list_test_and_remove() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let plugin_dir = tmp.path().join("local-greeter");
    std::fs::create_dir_all(&xdg_cfg).unwrap();

    let init_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "init", "local-greeter", "--dir", plugin_dir.to_str().unwrap()],
        None,
    );
    assert!(init_out.status.success());

    let cfg_path = tmp.path().join("config.toml");
    let original_cfg = "# Top comment preserved\n[models]\ndefault = \"echo\"\n\n# Plugins follow\n";
    std::fs::write(&cfg_path, original_cfg).unwrap();

    // Declining confirmation leaves config.toml and plugin data dir untouched.
    let denied = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "add", plugin_dir.to_str().unwrap()],
        Some("n\n"),
    );
    assert!(!denied.status.success());
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap(), original_cfg);
    assert!(!xdg_data.join("impromptu/plugins/local-greeter").exists());

    // Confirming with "y" prints capabilities, creates symlink, and updates config.toml cleanly.
    let added = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "add", plugin_dir.to_str().unwrap()],
        Some("y\n"),
    );
    assert!(
        added.status.success(),
        "add failed: stdout={} stderr={}",
        String::from_utf8_lossy(&added.stdout),
        String::from_utf8_lossy(&added.stderr)
    );
    let add_stdout = String::from_utf8_lossy(&added.stdout);
    assert!(add_stdout.contains("Requested capabilities:"));
    assert!(add_stdout.contains("tools"));

    let updated_cfg = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(updated_cfg.contains("# Top comment preserved"));
    assert!(updated_cfg.contains("# Plugins follow"));
    assert!(updated_cfg.contains("default = \"echo\""));
    assert!(updated_cfg.contains("[plugins.local-greeter]"));

    let link_meta = std::fs::symlink_metadata(xdg_data.join("impromptu/plugins/local-greeter")).unwrap();
    assert!(link_meta.file_type().is_symlink());

    // List reports the installed local plugin as JSON.
    let list_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "list", "--json"],
        None,
    );
    assert!(list_out.status.success());
    let rows: Vec<Value> = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["name"], "local-greeter");
    assert_eq!(rows[0]["kind"], "local");
    assert_eq!(rows[0]["tools"], 1);

    // Testing by installed plugin name works without passing directory path.
    let by_name = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            cfg_path.to_str().unwrap(),
            "plugin",
            "test",
            "local-greeter",
            "hello",
            r#"{"name":"by-name"}"#,
        ],
        None,
    );
    assert!(by_name.status.success());
    assert_eq!(String::from_utf8_lossy(&by_name.stdout).trim(), "Hello, by-name!");

    // Removing cleans up symlink + config entry while preserving comments & [models].
    let rm_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "remove", "local-greeter"],
        None,
    );
    assert!(rm_out.status.success());
    assert!(!xdg_data.join("impromptu/plugins/local-greeter").exists());
    let after_rm = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(after_rm.contains("# Top comment preserved"));
    assert!(after_rm.contains("default = \"echo\""));
    assert!(!after_rm.contains("local-greeter"));
}

#[test]
fn plugin_add_git_pins_rev_update_advances_and_sync_restores() {
    if Command::new("git").arg("--version").output().is_err() {
        eprintln!("skipping git integration test: git not available in PATH");
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let repo_dir = tmp.path().join("remote-plugin-repo");
    let cfg_path = tmp.path().join("config.toml");

    let init_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "init", "git-greeter", "--dir", repo_dir.to_str().unwrap()],
        None,
    );
    assert!(init_out.status.success());

    git_cmd(&repo_dir, &["init"]);
    git_cmd(&repo_dir, &["config", "user.email", "test@example.com"]);
    git_cmd(&repo_dir, &["config", "user.name", "Test User"]);
    git_cmd(&repo_dir, &["add", "."]);
    git_cmd(&repo_dir, &["commit", "-m", "v1"]);
    let rev1 = git_cmd(&repo_dir, &["rev-parse", "HEAD"]);
    let url = format!("file://{}", repo_dir.display());

    let add_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "add", &url, "--yes"],
        None,
    );
    assert!(
        add_out.status.success(),
        "git add failed: stdout={} stderr={}",
        String::from_utf8_lossy(&add_out.stdout),
        String::from_utf8_lossy(&add_out.stderr)
    );
    let cfg_v1 = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(cfg_v1.contains(&rev1), "expected pinned rev {rev1} in:\n{cfg_v1}");

    // Advance upstream repo with a second commit and run `imp plugin update`.
    let manifest_v2 = std::fs::read_to_string(repo_dir.join("plugin.toml"))
        .unwrap()
        .replace("0.1.0", "0.2.0");
    std::fs::write(repo_dir.join("plugin.toml"), manifest_v2).unwrap();
    git_cmd(&repo_dir, &["add", "plugin.toml"]);
    git_cmd(&repo_dir, &["commit", "-m", "v2"]);
    let rev2 = git_cmd(&repo_dir, &["rev-parse", "HEAD"]);
    assert_ne!(rev1, rev2);

    let upd_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "update", "git-greeter"],
        None,
    );
    assert!(
        upd_out.status.success(),
        "update failed: {}",
        String::from_utf8_lossy(&upd_out.stderr)
    );
    let cfg_v2 = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(cfg_v2.contains(&rev2), "expected updated rev {rev2} in:\n{cfg_v2}");

    // Delete local plugin checkout and restore via `imp plugin sync --yes`.
    let installed_dir = xdg_data.join("impromptu/plugins/git-greeter");
    std::fs::remove_dir_all(&installed_dir).unwrap();
    assert!(!installed_dir.exists());

    let sync_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "sync", "--yes"],
        None,
    );
    assert!(
        sync_out.status.success(),
        "sync failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sync_out.stdout),
        String::from_utf8_lossy(&sync_out.stderr)
    );
    assert!(installed_dir.join("plugin.toml").is_file());
    assert_eq!(git_cmd(&installed_dir, &["rev-parse", "HEAD"]), rev2);
}

#[test]
fn plugin_check_validates_workspace_and_rejects_policy_violations() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let fs_manifest = common::find_plugin_manifest("fs");
    let fs_bin = common::find_runfile("impromptu-fs");

    let valid_dir = tmp.path().join("fs-valid");
    std::fs::create_dir_all(&valid_dir).unwrap();
    std::fs::copy(&fs_manifest, valid_dir.join("plugin.toml")).unwrap();

    // Valid manifest passes static `imp plugin check --json`.
    let out = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .args(["plugin", "check", valid_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "fs plugin check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["ok"], serde_json::json!(true));

    // A plugin with wildcard emit_allow = ["*"] fails `imp plugin check`.
    let bad_dir = tmp.path().join("bad-plugin");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::write(
        bad_dir.join("plugin.toml"),
        "name = \"bad\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"sh\", \"-c\", \"exit 0\"]\n[capabilities]\nemit_allow = [\"*\"]\n",
    )
    .unwrap();
    let bad_out = run_imp(&home, &xdg_data, &xdg_cfg, &["plugin", "check", bad_dir.to_str().unwrap()], None);
    assert!(!bad_out.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&bad_out.stdout),
        String::from_utf8_lossy(&bad_out.stderr)
    );
    assert!(combined.contains("emit_allow"), "expected emit_allow violation, got:\n{combined}");

    // Live check & sync-manifest round-trip: drifted tool schema fails `--live`, `sync-manifest` repairs it.
    let drift_dir = tmp.path().join("fs-drift");
    std::fs::create_dir_all(&drift_dir).unwrap();
    let drifted = std::fs::read_to_string(&fs_manifest)
        .unwrap()
        .replacen("Read a workspace file (text or inline media).", "Drifted description.", 1);
    std::fs::write(drift_dir.join("plugin.toml"), drifted).unwrap();
    let bin_dir = fs_bin.parent().unwrap();

    let live_fail = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .env("IMP_PLUGIN_BIN_DIR", bin_dir)
        .args(["plugin", "check", drift_dir.to_str().unwrap(), "--live"])
        .output()
        .unwrap();
    assert!(!live_fail.status.success(), "expected drifted schema to fail --live");

    let sync_out = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .env("IMP_PLUGIN_BIN_DIR", bin_dir)
        .args(["plugin", "sync-manifest", drift_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        sync_out.status.success(),
        "sync-manifest failed: stdout={} stderr={}",
        String::from_utf8_lossy(&sync_out.stdout),
        String::from_utf8_lossy(&sync_out.stderr)
    );

    let live_ok = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .env("IMP_PLUGIN_BIN_DIR", bin_dir)
        .args(["plugin", "check", drift_dir.to_str().unwrap(), "--live"])
        .output()
        .unwrap();
    assert!(
        live_ok.status.success(),
        "check --live after sync-manifest failed: stdout={} stderr={}",
        String::from_utf8_lossy(&live_ok.stdout),
        String::from_utf8_lossy(&live_ok.stderr)
    );
}

fn write_raw_tar_gz(path: &std::path::Path, entries: &[(&str, u8, &[u8])]) {
    use std::io::Write;
    let f = std::fs::File::create(path).unwrap();
    let mut enc = flate2::write::GzEncoder::new(f, flate2::Compression::default());
    for (name, typeflag, data) in entries {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len()].copy_from_slice(nb);
        hdr[100..108].copy_from_slice(b"0000644\0");
        hdr[108..116].copy_from_slice(b"0000000\0");
        hdr[116..124].copy_from_slice(b"0000000\0");
        let sz = format!("{:011o}\0", data.len());
        hdr[124..136].copy_from_slice(sz.as_bytes());
        hdr[136..148].copy_from_slice(b"00000000000\0");
        hdr[148..156].fill(b' ');
        hdr[156] = *typeflag;
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let chk = format!("{sum:06o}\0 ");
        hdr[148..156].copy_from_slice(chk.as_bytes());
        enc.write_all(&hdr).unwrap();
        enc.write_all(data).unwrap();
        let rem = data.len() % 512;
        if rem != 0 {
            enc.write_all(&[0u8; 512][..512 - rem]).unwrap();
        }
    }
    enc.write_all(&[0u8; 1024]).unwrap();
    enc.finish().unwrap();
}

#[test]
fn share_bundle_roundtrip_redacts_secrets_and_rejects_tampering_or_traversal() {
    use impromptu_store::{human_caller, open_store_path};
    use impromptu_swarm::{reply_in_store, ReplyReq};

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let plugin_src = tmp.path().join("shareable-plugin");

    // 1. Initialize a plugin with bundled skill + tmux layout + css theme.
    let init_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "init", "shareable", "--dir", plugin_src.to_str().unwrap()],
        None,
    );
    assert!(init_out.status.success());
    std::fs::create_dir_all(plugin_src.join("skills/helper")).unwrap();
    std::fs::write(plugin_src.join("skills/helper/SKILL.md"), "# Helper\n").unwrap();
    std::fs::create_dir_all(plugin_src.join("layouts")).unwrap();
    std::fs::write(plugin_src.join("layouts/dash.tmux"), "split-window -h\n").unwrap();

    // Seed a Store session + config.toml containing secrets that MUST be redacted on share.
    let db_path = tmp.path().join("store.db");
    let store = open_store_path(&db_path).unwrap();
    store
        .node_put(
            &human_caller(),
            impromptu_store::NodePutReq {
                id: Some("sess-42".into()),
                tags: vec!["post".into()],
                body: serde_json::json!({"body": "session start"}),
                expected_version: None,
            },
        )
        .unwrap();
    let fake_sk = format!("{}{}", "sk-", "supersecret1234567890abcdef");
    let fake_aiza = format!("{}{}", "AIza", "SySuperSecretKeyValue12345");
    let fake_ghp = format!("{}_{}", "ghp", "123456789012345678901234567890123456");
    reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            thread_id: Some("sess-42".into()),
            body: format!("debug key {fake_sk}"),
            ..Default::default()
        },
    )
    .unwrap();

    let src_cfg = tmp.path().join("source_config.toml");
    std::fs::write(
        &src_cfg,
        format!(
            "[model]\ndefault = \"gemini\"\napi-key = \"{fake_aiza}\"\ncookie = \"sess=secret\"\nbearer = \"tok123\"\n\n[plugins.demo.env]\nTOKEN = \"{fake_ghp}\"\n"
        ),
    )
    .unwrap();

    // 2. Export verified .tar.gz bundle including session + redacted config snippet.
    let tgz_out = tmp.path().join("shareable.tar.gz");
    let share_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            src_cfg.to_str().unwrap(),
            "plugin",
            "share",
            plugin_src.to_str().unwrap(),
            "--session",
            "sess-42",
            "--store",
            db_path.to_str().unwrap(),
            "--config-snippet",
            "--json",
            "--out",
            tgz_out.to_str().unwrap(),
        ],
        None,
    );
    assert!(
        share_out.status.success(),
        "share failed: stdout={} stderr={}",
        String::from_utf8_lossy(&share_out.stdout),
        String::from_utf8_lossy(&share_out.stderr)
    );
    let share_json: Value = serde_json::from_slice(&share_out.stdout).unwrap();
    assert_eq!(share_json["ok"], serde_json::json!(true));
    assert_eq!(share_json["format"], serde_json::json!("tar.gz"));
    assert!(tgz_out.is_file());

    // Confirmation prompt cancels without --yes.
    let dst_cfg = tmp.path().join("dest_config.toml");
    let cancel_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", dst_cfg.to_str().unwrap(), "plugin", "add", tgz_out.to_str().unwrap()],
        Some("n\n"),
    );
    assert!(!cancel_out.status.success());
    assert!(!xdg_data.join("impromptu/plugins/shareable").exists());

    // 3. Install verified .tar.gz bundle with --yes, verify redacted config/session & installed plugin.
    let add_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            dst_cfg.to_str().unwrap(),
            "plugin",
            "add",
            tgz_out.to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(
        add_out.status.success(),
        "add bundle failed: stdout={} stderr={}",
        String::from_utf8_lossy(&add_out.stdout),
        String::from_utf8_lossy(&add_out.stderr)
    );
    assert!(xdg_data.join("impromptu/plugins/shareable/plugin.toml").is_file());
    let dst_cfg_txt = std::fs::read_to_string(&dst_cfg).unwrap();
    assert!(dst_cfg_txt.contains("shareable"));

    let exported_cfg =
        std::fs::read_to_string(xdg_data.join("impromptu/shared_configs/shareable/snippet.toml"))
            .unwrap();
    assert!(!exported_cfg.contains(&fake_aiza));
    assert!(!exported_cfg.contains(&fake_ghp));
    assert!(!exported_cfg.contains("sess=secret"));
    assert!(!exported_cfg.contains("tok123"));
    assert!(exported_cfg.contains("[REDACTED]"));

    // Verify full plugin bundle installation discloses side-writes (session + config).
    let add_stdout = String::from_utf8_lossy(&add_out.stdout);
    assert!(add_stdout.contains("session:") && add_stdout.contains("config:"), "{add_stdout}");

    let exported_sess =
        std::fs::read_to_string(xdg_data.join("impromptu/shared_sessions/shareable/session.json"))
            .unwrap();
    assert!(!exported_sess.contains(&fake_sk));

    // 4. Standalone skill directory share -> directory bundle -> tamper rejection -> clean install.
    let skill_src = tmp.path().join("my-skill");
    std::fs::create_dir_all(&skill_src).unwrap();
    std::fs::write(skill_src.join("SKILL.md"), "# My Skill\n").unwrap();
    let dir_bundle = tmp.path().join("skill-bundle-dir");
    let share_dir_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "share", skill_src.to_str().unwrap(), "--out", dir_bundle.to_str().unwrap()],
        None,
    );
    assert!(share_dir_out.status.success());
    assert!(dir_bundle.join("imp-bundle.toml").is_file());

    // Tamper with SKILL.md -> SHA-256 verification must reject before installing.
    let tampered_bundle = tmp.path().join("skill-tampered");
    std::fs::create_dir_all(tampered_bundle.join("skills/my-skill")).unwrap();
    std::fs::copy(dir_bundle.join("imp-bundle.toml"), tampered_bundle.join("imp-bundle.toml"))
        .unwrap();
    std::fs::write(tampered_bundle.join("skills/my-skill/SKILL.md"), "# TAMPERED\n").unwrap();
    let tamper_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            dst_cfg.to_str().unwrap(),
            "plugin",
            "add",
            tampered_bundle.to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(!tamper_res.status.success());
    let tamper_err = String::from_utf8_lossy(&tamper_res.stderr);
    assert!(tamper_err.contains("SHA-256") || tamper_err.contains("mismatch"), "{tamper_err}");

    // Unlisted extra file inside bundle must also fail verification.
    let extra_bundle = tmp.path().join("skill-extra");
    std::fs::create_dir_all(extra_bundle.join("skills/my-skill")).unwrap();
    std::fs::copy(dir_bundle.join("imp-bundle.toml"), extra_bundle.join("imp-bundle.toml"))
        .unwrap();
    std::fs::copy(
        dir_bundle.join("skills/my-skill/SKILL.md"),
        extra_bundle.join("skills/my-skill/SKILL.md"),
    )
    .unwrap();
    std::fs::write(extra_bundle.join("skills/my-skill/extra.txt"), "evil").unwrap();
    let extra_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            dst_cfg.to_str().unwrap(),
            "plugin",
            "add",
            extra_bundle.to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(!extra_res.status.success());

    // Valid directory skill bundle installs cleanly into skills/ (even via imp-bundle.toml path).
    let skill_add = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            dst_cfg.to_str().unwrap(),
            "plugin",
            "add",
            dir_bundle.join("imp-bundle.toml").to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(skill_add.status.success());
    assert!(xdg_data.join("impromptu/skills/my-skill/SKILL.md").is_file());

    // P0: Re-installing over an existing destination skill file must fail closed without overwriting!
    let coll_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "--config",
            dst_cfg.to_str().unwrap(),
            "plugin",
            "add",
            dir_bundle.to_str().unwrap(),
            "--yes",
        ],
        None,
    );
    assert!(!coll_res.status.success());
    let coll_err = String::from_utf8_lossy(&coll_res.stderr);
    assert!(coll_err.contains("overwrite"), "{coll_err}");

    // 5. Malicious tar.gz entries (`../escape`, symlink, non-zero dir entry, whitespace) fail BEFORE extraction.
    let trav_tgz = tmp.path().join("trav.tar.gz");
    write_raw_tar_gz(&trav_tgz, &[("../evil.txt", b'0', b"pwned")]);
    let trav_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", dst_cfg.to_str().unwrap(), "plugin", "add", trav_tgz.to_str().unwrap(), "--yes"],
        None,
    );
    assert!(!trav_res.status.success());
    assert!(!tmp.path().join("evil.txt").exists());

    let sym_tgz = tmp.path().join("sym.tar.gz");
    write_raw_tar_gz(&sym_tgz, &[("link", b'2', b"")]);
    let sym_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", dst_cfg.to_str().unwrap(), "plugin", "add", sym_tgz.to_str().unwrap(), "--yes"],
        None,
    );
    assert!(!sym_res.status.success());
    let sym_err = String::from_utf8_lossy(&sym_res.stderr);
    assert!(sym_err.contains("symlink") || sym_err.contains("typeflag"), "{sym_err}");

    let dir_nz_tgz = tmp.path().join("dir_nz.tar.gz");
    write_raw_tar_gz(&dir_nz_tgz, &[("bad_dir/", b'5', b"not-empty")]);
    let dir_nz_res = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", dst_cfg.to_str().unwrap(), "plugin", "add", dir_nz_tgz.to_str().unwrap(), "--yes"],
        None,
    );
    assert!(!dir_nz_res.status.success());

    // P2: Malformed plugin.toml propagates its real parse error on `imp plugin share`.
    let bad_plug = tmp.path().join("bad-plugin");
    std::fs::create_dir_all(&bad_plug).unwrap();
    std::fs::write(bad_plug.join("plugin.toml"), "not = [valid toml").unwrap();
    let bad_share = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "share", bad_plug.to_str().unwrap()],
        None,
    );
    assert!(!bad_share.status.success());
    let bad_share_err = String::from_utf8_lossy(&bad_share.stderr);
    assert!(!bad_share_err.contains("is not a plugin (plugin.toml)"), "{bad_share_err}");
}

#[test]
fn plugin_registry_add_validate_list_and_remove_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let reg_path = tmp.path().join("registry.toml");
    let local_plugin = tmp.path().join("my-local-plugin");
    std::fs::create_dir_all(&local_plugin).unwrap();
    std::fs::write(
        local_plugin.join("plugin.toml"),
        "name = \"local-demo\"\nversion = \"0.1.0\"\nrpc_version = 1\n",
    )
    .unwrap();

    // Seed comment-preserving registry.
    std::fs::write(&reg_path, "# Header comment\nschema_version = 1\nplugins = []\n").unwrap();

    // Register remote + local entries.
    let add_remote = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "registry",
            "add",
            "--registry",
            reg_path.to_str().unwrap(),
            "--name",
            "ext-demo",
            "--source",
            "github:acme/ext-demo",
            "--subdir",
            "plugin",
            "--ref",
            "main",
            "--contract",
            "tools=1",
            "--maintainer",
            "alice",
            "--issue-target",
            "github:acme/ext-demo",
            "--description",
            "External demo plugin",
        ],
        None,
    );
    assert!(
        add_remote.status.success(),
        "registry add failed: {}",
        String::from_utf8_lossy(&add_remote.stderr)
    );

    let add_local = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "registry",
            "add",
            "--registry",
            reg_path.to_str().unwrap(),
            "--name",
            "local-demo",
            "--source",
            local_plugin.to_str().unwrap(),
        ],
        None,
    );
    assert!(add_local.status.success());

    let raw_reg = std::fs::read_to_string(&reg_path).unwrap();
    assert!(raw_reg.contains("# Header comment"), "comment must be preserved:\n{raw_reg}");

    // Validate & list JSON.
    let val_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "registry", "validate", "--registry", reg_path.to_str().unwrap(), "--json"],
        None,
    );
    assert!(val_out.status.success());
    let val_json: Value = serde_json::from_slice(&val_out.stdout).unwrap();
    assert_eq!(val_json["ok"], true);
    assert_eq!(val_json["plugins"], 2);

    let list_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "registry", "list", "--registry", reg_path.to_str().unwrap(), "--json"],
        None,
    );
    assert!(list_out.status.success());
    let list_json: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_json["plugins"].as_array().unwrap().len(), 2);

    // Reject path-traversal subdir, invalid issue_target, and mismatched contract version.
    for bad_args in [
        vec!["--name", "bad1", "--source", "acme/p", "--subdir", "../escape"],
        vec!["--name", "bad2", "--source", "acme/p", "--issue-target", "ftp://bad"],
        vec!["--name", "bad3", "--source", "acme/p", "--contract", "tools=99"],
    ] {
        let mut args = vec!["plugin", "registry", "add", "--registry", reg_path.to_str().unwrap()];
        args.extend(bad_args);
        let res = run_imp(&home, &xdg_data, &xdg_cfg, &args, None);
        assert!(!res.status.success(), "expected failure for {:?}", args);
    }

    // Remove one entry and verify count drops to 1.
    let rem_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "registry", "remove", "ext-demo", "--registry", reg_path.to_str().unwrap()],
        None,
    );
    assert!(rem_out.status.success());
    let list_after = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "registry", "list", "--registry", reg_path.to_str().unwrap(), "--json"],
        None,
    );
    let list_after_json: Value = serde_json::from_slice(&list_after.stdout).unwrap();
    assert_eq!(list_after_json["plugins"].as_array().unwrap().len(), 1);
}

#[test]
fn plugin_compat_sweeps_registry_detects_breakages_and_emits_patches_and_issues() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let patch_dir = tmp.path().join("patches");
    let issue_dir = tmp.path().join("issues");

    // 1. Plugin with mechanical auto-fixable issues (missing rpc_version, missing [capabilities],
    //    deprecated include_state = true & non_lossy = true).
    let fixable_dir = tmp.path().join("fixable-plug");
    std::fs::create_dir_all(&fixable_dir).unwrap();
    let fixable_toml_orig = concat!(
        "name = \"fixable-plug\"\n",
        "version = \"0.1.0\"\n",
        "cmd = [\"sh\", \"-c\", \"exit 0\"]\n\n",
        "[[tools]]\n",
        "name = \"ping\"\n",
        "description = \"Ping.\"\n",
        "door = \"read\"\n\n",
        "[[callbacks]]\n",
        "pattern = \"turn.start\"\n",
        "mode = \"blocking\"\n",
        "include_state = true\n",
        "non_lossy = true\n",
    );
    std::fs::write(fixable_dir.join("plugin.toml"), fixable_toml_orig).unwrap();

    // 2. Plugin with non-auto-fixable MethodSpec breaking schema (adds new required input field).
    let broken_dir = tmp.path().join("broken-rpc-plug");
    std::fs::create_dir_all(&broken_dir).unwrap();
    std::fs::write(
        broken_dir.join("plugin.toml"),
        "name = \"broken-rpc-plug\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"sh\", \"-c\", \"exit 0\"]\n\n[capabilities]\nallow = [\"tools\"]\n",
    )
    .unwrap();
    std::fs::write(
        broken_dir.join("rpc_methods.json"),
        serde_json::json!([
            {
                "method": "tools/call",
                "input_schema": {
                    "type": "object",
                    "required": ["name", "brand_new_required_arg"],
                    "properties": {
                        "name": {"type": "string"},
                        "brand_new_required_arg": {"type": "string"}
                    }
                },
                "output_schema": {
                    "type": "object",
                    "properties": {}
                }
            }
        ])
        .to_string(),
    )
    .unwrap();

    // 3. Register both local plugins plus one unfetched Git plugin in registry.toml.
    let reg_path = tmp.path().join("registry.toml");
    std::fs::write(
        &reg_path,
        format!(
            "schema_version = 1\n\n\
             [[plugins]]\n\
             name = \"fixable-plug\"\n\
             source = \"{}\"\n\
             issue_target = \"github:acme/fixable-plug\"\n\n\
             [[plugins]]\n\
             name = \"broken-rpc-plug\"\n\
             source = \"{}\"\n\
             issue_target = \"github:acme/broken-rpc-plug\"\n\n\
             [[plugins]]\n\
             name = \"unfetched-remote\"\n\
             source = \"github:acme/unfetched-remote\"\n",
            fixable_dir.display(),
            broken_dir.display()
        ),
    )
    .unwrap();

    // Dry-run compat sweep: detects errors, emits patches & issues, leaves plugin.toml untouched.
    let dry_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "compat",
            "--registry",
            reg_path.to_str().unwrap(),
            "--emit-patch",
            patch_dir.to_str().unwrap(),
            "--emit-issues",
            issue_dir.to_str().unwrap(),
            "--json",
        ],
        None,
    );
    assert!(!dry_out.status.success(), "expected compat sweep to fail on incompatible plugins");
    let sweep: Value = serde_json::from_slice(&dry_out.stdout).unwrap();
    assert_eq!(sweep["ok"], false);
    assert_eq!(sweep["plugins_checked"], 3);
    assert!(sweep["errors_count"].as_u64().unwrap() >= 3);
    assert!(sweep["warnings_count"].as_u64().unwrap() >= 3);

    // Dry-run must NOT modify fixable_dir/plugin.toml.
    assert_eq!(
        std::fs::read_to_string(fixable_dir.join("plugin.toml")).unwrap(),
        fixable_toml_orig
    );

    // Verify patch & structured issue artifacts were emitted.
    let patch_file = patch_dir.join("fixable-plug.patch");
    assert!(patch_file.is_file(), "expected patch file at {}", patch_file.display());
    let patch_txt = std::fs::read_to_string(&patch_file).unwrap();
    assert!(patch_txt.contains("+rpc_version = 1"), "patch:\n{patch_txt}");
    assert!(patch_txt.contains("+[capabilities]"), "patch:\n{patch_txt}");
    assert!(patch_txt.contains("+state = \"full\""), "patch:\n{patch_txt}");
    assert!(patch_txt.contains("+delivery = \"reliable\""), "patch:\n{patch_txt}");

    let broken_issue_json = issue_dir.join("broken-rpc-plug.issue.json");
    let broken_issue_md = issue_dir.join("broken-rpc-plug.issue.md");
    assert!(broken_issue_json.is_file() && broken_issue_md.is_file());
    let issue_val: Value =
        serde_json::from_str(&std::fs::read_to_string(&broken_issue_json).unwrap()).unwrap();
    assert_eq!(issue_val["issue_target"], "github:acme/broken-rpc-plug");
    assert_eq!(issue_val["severity"], "error");
    assert!(
        issue_val["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["message"].as_str().is_some_and(|m| m.contains("brand_new_required_arg"))),
        "expected brand_new_required_arg in findings: {issue_val}"
    );

    // One-way door guard: --apply + --fetch must be rejected.
    let guard_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "compat", "--registry", reg_path.to_str().unwrap(), "--apply", "--fetch"],
        None,
    );
    assert!(!guard_out.status.success());
    let guard_err = String::from_utf8_lossy(&guard_out.stderr);
    assert!(guard_err.contains("--apply") && guard_err.contains("--fetch"), "stderr:\n{guard_err}");

    // Explicit --apply on fixable-plug fixes its manifest so re-checking fixable-plug passes cleanly!
    let apply_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "compat", fixable_dir.to_str().unwrap(), "--apply", "--json"],
        None,
    );
    assert!(!apply_out.status.success(), "initial run still reported the pre-fix errors");
    let after_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["plugin", "compat", fixable_dir.to_str().unwrap(), "--json"],
        None,
    );
    assert!(
        after_out.status.success(),
        "expected fixed manifest to pass compat after --apply: stdout={} stderr={}",
        String::from_utf8_lossy(&after_out.stdout),
        String::from_utf8_lossy(&after_out.stderr)
    );
    let after_json: Value = serde_json::from_slice(&after_out.stdout).unwrap();
    assert_eq!(after_json["ok"], true);
    assert_eq!(after_json["errors_count"], 0);
    assert_eq!(after_json["warnings_count"], 0);
}

#[test]
fn plugin_compat_live_drift_autofix_git_fetch_and_baseline_schema_check() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    let fs_manifest = common::find_plugin_manifest("fs");
    let fs_bin = common::find_runfile("impromptu-fs");
    let bin_dir = fs_bin.parent().unwrap();

    // 1. Live schema drift auto-fix via `imp plugin compat --live --apply`.
    let drift_dir = tmp.path().join("fs-compat-drift");
    std::fs::create_dir_all(&drift_dir).unwrap();
    let drifted = std::fs::read_to_string(&fs_manifest)
        .unwrap()
        .replacen("Read a workspace file (text or inline media).", "Stale description.", 1);
    std::fs::write(drift_dir.join("plugin.toml"), drifted).unwrap();

    let live_patch_dir = tmp.path().join("live-patches");
    let live_fix = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .env("IMP_PLUGIN_BIN_DIR", bin_dir)
        .args([
            "plugin",
            "compat",
            drift_dir.to_str().unwrap(),
            "--live",
            "--emit-patch",
            live_patch_dir.to_str().unwrap(),
            "--apply",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(!live_fix.status.success(), "initial run reports live drift before fix");
    assert!(live_patch_dir.join("fs.patch").is_file());

    let live_clean = imp_bin_cmd(&home, &xdg_data, &xdg_cfg)
        .env("IMP_PLUGIN_BIN_DIR", bin_dir)
        .args(["plugin", "compat", drift_dir.to_str().unwrap(), "--live", "--json"])
        .output()
        .unwrap();
    assert!(
        live_clean.status.success(),
        "compat --live after --apply failed: {}",
        String::from_utf8_lossy(&live_clean.stderr)
    );

    // 2. Local `file://` Git repo in registry.toml swept via `--fetch` (with `subdir` + `ref`).
    if Command::new("git").arg("--version").output().is_ok() {
        let git_repo = tmp.path().join("ext-git-repo");
        std::fs::create_dir_all(git_repo.join("sub")).unwrap();
        std::fs::write(
            git_repo.join("sub/plugin.toml"),
            "name = \"git-sub-plug\"\nversion = \"0.1.0\"\nrpc_version = 1\n",
        )
        .unwrap();
        git_cmd(&git_repo, &["init"]);
        git_cmd(&git_repo, &["config", "user.email", "test@example.com"]);
        git_cmd(&git_repo, &["config", "user.name", "Test"]);
        git_cmd(&git_repo, &["add", "."]);
        git_cmd(&git_repo, &["commit", "-m", "init"]);
        let rev = git_cmd(&git_repo, &["rev-parse", "HEAD"]);

        let git_reg = tmp.path().join("git-registry.toml");
        std::fs::write(
            &git_reg,
            format!(
                "schema_version = 1\n\n[[plugins]]\nname = \"git-sub-plug\"\nsource = \"file://{}\"\nsubdir = \"sub\"\nref = \"{rev}\"\n",
                git_repo.display()
            ),
        )
        .unwrap();
        let fetch_out = run_imp(
            &home,
            &xdg_data,
            &xdg_cfg,
            &["plugin", "compat", "--registry", git_reg.to_str().unwrap(), "--fetch", "--json"],
            None,
        );
        assert!(
            fetch_out.status.success(),
            "compat --fetch failed: stdout={} stderr={}",
            String::from_utf8_lossy(&fetch_out.stdout),
            String::from_utf8_lossy(&fetch_out.stderr)
        );
        let fetch_json: Value = serde_json::from_slice(&fetch_out.stdout).unwrap();
        assert_eq!(fetch_json["ok"], true);
        assert_eq!(fetch_json["plugins_checked"], 1);
    } else {
        eprintln!("skipping git --fetch subtest: git not available in PATH");
    }

    // 3. `--baseline-schema` accepts the frozen v1 contract (including domain RPCs owned by
    //    built-in plugins and the UI backend) and detects breaking protocol regressions.
    let v1_baseline = fs_manifest
        .ancestors()
        .nth(3)
        .expect("workspace root above plugins/fs/plugin.toml")
        .join("core/tests/rpc_schema_v1.json");
    assert!(v1_baseline.is_file(), "missing {}", v1_baseline.display());
    let v1_ok = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "compat",
            drift_dir.to_str().unwrap(),
            "--baseline-schema",
            v1_baseline.to_str().unwrap(),
            "--json",
        ],
        None,
    );
    assert!(
        v1_ok.status.success(),
        "compat against core/tests/rpc_schema_v1.json failed: stdout={} stderr={}",
        String::from_utf8_lossy(&v1_ok.stdout),
        String::from_utf8_lossy(&v1_ok.stderr)
    );
    let v1_json: Value = serde_json::from_slice(&v1_ok.stdout).unwrap();
    assert_eq!(v1_json["schema_compatible"], true);
    assert_eq!(v1_json["schema_errors"], serde_json::json!([]));

    let bad_baseline = tmp.path().join("bad-baseline.json");
    std::fs::write(
        &bad_baseline,
        serde_json::json!({
            "rpc_version": 99,
            "rpc_methods": [],
            "manifest": {"type": "object"},
            "capability": {"type": "string"}
        })
        .to_string(),
    )
    .unwrap();
    let base_fail = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "compat",
            drift_dir.to_str().unwrap(),
            "--baseline-schema",
            bad_baseline.to_str().unwrap(),
            "--json",
        ],
        None,
    );
    assert!(!base_fail.status.success());
    let base_json: Value = serde_json::from_slice(&base_fail.stdout).unwrap();
    assert_eq!(base_json["schema_compatible"], false);
    assert!(!base_json["schema_errors"].as_array().unwrap().is_empty());
}

#[test]
fn plugin_compat_hardens_paths_preserves_full_capabilities_and_dedups() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");

    // 1. Hostile plugin name `../../escape` must NOT traverse outside emit dirs.
    let hostile_dir = tmp.path().join("hostile");
    std::fs::create_dir_all(&hostile_dir).unwrap();
    std::fs::write(
        hostile_dir.join("plugin.toml"),
        "name = \"../../escape\"\nversion = \"0.1.0\"\n\n[[callbacks]]\npattern = \"turn.start\"\nmode = \"blocking\"\ninclude_state = true\n",
    )
    .unwrap();
    let emit_base = tmp.path().join("emit_sandbox");
    let pdir = emit_base.join("patches");
    let idir = emit_base.join("issues");
    let _ = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &[
            "plugin",
            "compat",
            hostile_dir.to_str().unwrap(),
            "--emit-patch",
            pdir.to_str().unwrap(),
            "--emit-issues",
            idir.to_str().unwrap(),
            "--json",
        ],
        None,
    );
    assert!(!tmp.path().join("escape.patch").exists());
    assert!(!tmp.path().join("escape.issue.json").exists());
    assert!(!emit_base.join("escape.patch").exists());
    assert!(pdir.join("escape.patch").is_file() && idir.join("escape.issue.json").is_file());

    // 2. Auto-fix [capabilities] preserves emit_allow, tables_allow, and models.
    let caps_dir = tmp.path().join("rich-caps");
    std::fs::create_dir_all(&caps_dir).unwrap();
    std::fs::write(
        caps_dir.join("plugin.toml"),
        "name = \"rich-caps\"\nversion = \"0.1.0\"\ncmd = [\"sh\", \"-c\", \"exit 0\"]\nemits = [\"status.tick\"]\n\n[[tables]]\nname = \"kv_state\"\ncolumns = [{ name = \"k\", type = \"TEXT\", primary_key = true }]\n\n[[models]]\nname = \"demo-model\"\nprovider = \"echo\"\n",
    )
    .unwrap();
    let _ = run_imp(&home, &xdg_data, &xdg_cfg, &["plugin", "compat", caps_dir.to_str().unwrap(), "--apply"], None);
    let fixed_caps = std::fs::read_to_string(caps_dir.join("plugin.toml")).unwrap();
    for needle in ["\"events.emit\"", "\"tables\"", "\"models\"", "emit_allow = [\"status.tick\"]", "tables_allow = [\"kv_state\"]"] {
        assert!(fixed_caps.contains(needle), "missing {needle} in:\n{fixed_caps}");
    }
    assert!(run_imp(&home, &xdg_data, &xdg_cfg, &["plugin", "compat", caps_dir.to_str().unwrap(), "--json"], None).status.success());

    // 3. Cached git plugin honors `subdir` & local+registry dedup & symlink escape fails closed.
    let cached_sub = xdg_data.join("impromptu/plugins/cached-sub/sub");
    std::fs::create_dir_all(&cached_sub).unwrap();
    std::fs::write(cached_sub.join("plugin.toml"), "name = \"cached-sub\"\nversion = \"0.1.0\"\nrpc_version = 1\n").unwrap();
    let outside = tmp.path().join("outside");
    let root_with_sym = tmp.path().join("sym-root");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(&root_with_sym).unwrap();
    std::fs::write(outside.join("plugin.toml"), "name = \"escaped\"\nversion = \"0.1.0\"\nrpc_version = 1\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, root_with_sym.join("sub")).unwrap();

    let cfg_path = tmp.path().join("cfg.toml");
    std::fs::write(&cfg_path, format!("[plugins]\npaths = [\"{}\"]\n", caps_dir.display())).unwrap();
    let reg_path = tmp.path().join("reg.toml");
    std::fs::write(
        &reg_path,
        format!(
            "schema_version = 1\n\n[[plugins]]\nname = \"cached-sub\"\nsource = \"github:acme/cached-sub\"\nsubdir = \"sub\"\n\n[[plugins]]\nname = \"rich-caps\"\nsource = \"{}\"\n",
            caps_dir.display()
        ),
    )
    .unwrap();
    let dedup_out = run_imp(
        &home,
        &xdg_data,
        &xdg_cfg,
        &["--config", cfg_path.to_str().unwrap(), "plugin", "compat", "--all", "--registry", reg_path.to_str().unwrap(), "--json"],
        None,
    );
    assert!(dedup_out.status.success(), "{}", String::from_utf8_lossy(&dedup_out.stderr));
    let dedup_json: Value = serde_json::from_slice(&dedup_out.stdout).unwrap();
    let names: Vec<&str> = dedup_json["plugins"].as_array().unwrap().iter().filter_map(|p| p["plugin"].as_str()).collect();
    assert_eq!(names.iter().filter(|&&n| n == "rich-caps").count(), 1, "rich-caps swept twice: {names:?}");
    assert!(names.contains(&"cached-sub"), "cached-sub missing: {names:?}");
    assert_eq!(dedup_json["warnings_count"], 0, "cached subdir should not warn unfetched: {dedup_json}");

    #[cfg(unix)]
    {
        let sym_reg = tmp.path().join("sym-reg.toml");
        std::fs::write(&sym_reg, format!("schema_version = 1\n\n[[plugins]]\nname = \"sym\"\nsource = \"{}\"\nsubdir = \"sub\"\n", root_with_sym.display())).unwrap();
        let sym_out = run_imp(&home, &xdg_data, &xdg_cfg, &["plugin", "compat", "--registry", sym_reg.to_str().unwrap(), "--json"], None);
        assert!(!sym_out.status.success());
        let sym_json: Value = serde_json::from_slice(&sym_out.stdout).unwrap();
        assert_eq!(sym_json["plugins"][0]["findings"][0]["code"], "registry_source_invalid");
    }
}

#[test]
fn cli_plugin_check_strict_group_enable_disable_cascade_and_inspect_graph() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let xdg_data = tmp.path().join("data");
    let xdg_cfg = tmp.path().join("cfg");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&xdg_data).unwrap();
    std::fs::create_dir_all(&xdg_cfg).unwrap();
    let repo_root = agent_test_common::find_plugin_manifest("swarm")
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .expect("canonical workspace root");
    let probe = imp_bin_cmd(&home, &xdg_data, &xdg_cfg);
    let imp_abs = std::fs::canonicalize(probe.get_program()).expect("canonical imp bin");
    let run_in_ws = |args: &[&str]| -> std::process::Output {
        let mut cmd = Command::new(&imp_abs);
        cmd.env("HOME", &home)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("IMP_HEADLESS", "1")
            .current_dir(&repo_root)
            .args(args)
            .output()
            .expect("run imp in workspace")
    };

    let cfg = tmp.path().join("config.toml");
    std::fs::write(&cfg, "model = \"gemini:test\"\n").unwrap();
    let cfg_s = cfg.to_str().unwrap();

    // 1. Clean default workspace passes `imp plugin check --strict` across all/agent/store scopes.
    for sc in ["all", "agent", "store"] {
        let out = run_in_ws(&["--config", cfg_s, "plugin", "check", "--strict", "--scope", sc, "--json"]);
        assert!(
            out.status.success(),
            "plugin check --strict --scope {sc} failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["contracts"]["errors"].as_array().unwrap().len(), 0, "{v}");
        assert_eq!(v["contracts"]["warnings"].as_array().unwrap().len(), 0, "{v}");
        assert_eq!(v["contracts"]["checks"].as_array().unwrap().len(), 6, "{v}");
    }

    // 2. Broken external plugin triggers dangling_on, orphan_emit, and dangling_state_key:
    //    succeeds with warnings when non-strict, fails closed with `--strict`, and missing
    //    `requires` fails even without `--strict`.
    let bad_dir = tmp.path().join("bad_rules");
    std::fs::create_dir_all(&bad_dir).unwrap();
    std::fs::write(
        bad_dir.join("plugin.toml"),
        r#"
name = "bad_rules"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]

[capabilities]
allow = ["tools"]

[[groups]]
name = "bad_rules"
scope = "agent"
kind = "policy"
on = ["no_such.producer"]
emits = ["no_such.consumer"]
state_reads = ["custom.unwritten_key"]
"#,
    )
    .unwrap();
    let bad_cfg = tmp.path().join("bad.toml");
    std::fs::write(
        &bad_cfg,
        format!("[plugins]\npaths = [\"{}\"]\n", bad_dir.display()),
    )
    .unwrap();
    let bad_s = bad_cfg.to_str().unwrap();

    let warn_out = run_in_ws(&["--config", bad_s, "plugin", "check", "--json"]);
    assert!(
        warn_out.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&warn_out.stdout),
        String::from_utf8_lossy(&warn_out.stderr)
    );
    let warn_v: Value = serde_json::from_slice(&warn_out.stdout).unwrap();
    let warns = warn_v["contracts"]["warnings"].as_array().unwrap();
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("no_such.producer")), "{warns:?}");
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("no_such.consumer")), "{warns:?}");
    assert!(warns.iter().any(|w| w.as_str().unwrap_or("").contains("custom.unwritten_key")), "{warns:?}");

    let strict_out = run_in_ws(&["--config", bad_s, "plugin", "check", "--strict", "--json"]);
    assert!(!strict_out.status.success(), "expected --strict to fail on dangling/orphan findings");

    let req_dir = tmp.path().join("missing_req");
    std::fs::create_dir_all(&req_dir).unwrap();
    std::fs::write(
        req_dir.join("plugin.toml"),
        "name = \"missing_req\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"true\"]\nrequires = [\"nonexistent_dep\"]\n\n[capabilities]\nallow = [\"tools\"]\n",
    )
    .unwrap();
    let req_cfg = tmp.path().join("req.toml");
    std::fs::write(&req_cfg, format!("[plugins]\npaths = [\"{}\"]\n", req_dir.display())).unwrap();
    let req_out = run_in_ws(&["--config", req_cfg.to_str().unwrap(), "plugin", "check", "--json"]);
    assert!(!req_out.status.success(), "missing requires must fail even without --strict");

    // 3. Pinned groups (`turn`, `store`) refuse `imp plugin disable`.
    for pinned in ["turn", "store"] {
        let p_out = run_in_ws(&["--config", cfg_s, "plugin", "disable", pinned]);
        assert!(!p_out.status.success(), "expected pinned {pinned} disable to fail");
        let stderr = String::from_utf8_lossy(&p_out.stderr);
        assert!(stderr.contains("pinned"), "expected 'pinned' in stderr for {pinned}, got: {stderr}");
    }

    // 4. `imp plugin disable wake_router`:
    //    - `--dry-run --json` returns exact 4-group closure without touching disk;
    //    - unforced disable exits non-zero without mutating config;
    //    - `--cascade` atomically disables all 4 Store groups and stays `--strict` clean;
    //    - `imp plugin enable wake_router --cascade` restores all 4 and stays `--strict` clean.
    let initial_cfg = std::fs::read_to_string(&cfg).unwrap();
    let dry = run_in_ws(&["--config", cfg_s, "plugin", "disable", "wake_router", "--dry-run", "--json"]);
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_v: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_v["dry_run"], true);
    assert_eq!(dry_v["impact"]["scope"], "store");
    assert_eq!(
        dry_v["impact"]["connected_group"],
        json!(["wake_router", "attention_cap", "review_gate", "task_dag"])
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), initial_cfg);

    let refused = run_in_ws(&["--config", cfg_s, "plugin", "disable", "wake_router"]);
    assert!(!refused.status.success(), "unforced coupled disable must exit non-zero");
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), initial_cfg);

    let casc_off = run_in_ws(&["--config", cfg_s, "plugin", "disable", "wake_router", "--cascade", "--json"]);
    assert!(casc_off.status.success(), "{}", String::from_utf8_lossy(&casc_off.stderr));
    let raw_after_off = std::fs::read_to_string(&cfg).unwrap();
    for g in ["wake_router", "attention_cap", "review_gate", "task_dag"] {
        assert!(raw_after_off.contains(&format!("[plugins.{g}]")), "{raw_after_off}");
    }
    let chk_after_off = run_in_ws(&["--config", cfg_s, "plugin", "check", "--strict"]);
    assert!(
        chk_after_off.status.success(),
        "post-cascade strict check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&chk_after_off.stdout),
        String::from_utf8_lossy(&chk_after_off.stderr)
    );

    let casc_on = run_in_ws(&["--config", cfg_s, "plugin", "enable", "wake_router", "--cascade", "--json"]);
    assert!(casc_on.status.success(), "{}", String::from_utf8_lossy(&casc_on.stderr));

    // Leaf Agent policy (`safe_shell`) disables directly without `--cascade` or `--force`.
    let leaf_off = run_in_ws(&["--config", cfg_s, "plugin", "disable", "safe_shell", "--json"]);
    assert!(leaf_off.status.success(), "{}", String::from_utf8_lossy(&leaf_off.stderr));
    assert!(run_in_ws(&["--config", cfg_s, "plugin", "check", "--strict"]).status.success());

    // 5. `imp inspect graph` renders table, json, dot, and mermaid + enforces `--check` with `--toggle`.
    for (fmt, marker) in [
        ("table", "contract graph (scope=store"),
        ("json", "\"checks\""),
        ("dot", "digraph plugin_contracts"),
        ("mermaid", "flowchart"),
    ] {
        let g_out = run_in_ws(&[
            "--config", cfg_s, "inspect", "graph", "--scope", "store", "--format", fmt, "--check",
        ]);
        assert!(
            g_out.status.success(),
            "inspect graph --format {fmt} failed: {}",
            String::from_utf8_lossy(&g_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&g_out.stdout);
        assert!(stdout.contains(marker), "missing '{marker}' in {fmt} output:\n{stdout}");
    }
    let sim_fail = run_in_ws(&[
        "--config", cfg_s, "inspect", "graph", "--toggle", "wake_router=off", "--check",
    ]);
    assert!(!sim_fail.status.success(), "inspect graph --toggle wake_router=off --check must fail");

    // 6. Unsplit Agent plugin disable (`imp plugin disable cron`) refuses an unforced disable
    //    because `elevations` consumes `cron.tick` in `agent` scope, succeeds with
    //    `--with-connected` while staying `--strict` clean (leaving store-scope `rbac` untouched),
    //    and is enforced by runtime discovery + `resolve_effective_oop_specs`.
    let cfg_before_cron = std::fs::read_to_string(&cfg).unwrap();
    let cron_refused = run_in_ws(&["--config", cfg_s, "plugin", "disable", "cron", "--json"]);
    assert!(!cron_refused.status.success(), "unforced cron disable must require confirmation");
    let cron_refused_v: Value = serde_json::from_slice(&cron_refused.stdout).unwrap();
    assert_eq!(cron_refused_v["confirmation_required"], true, "{cron_refused_v}");
    assert_eq!(
        cron_refused_v["impact"]["connected_group"],
        json!(["cron", "elevations"]),
        "{cron_refused_v}"
    );
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), cfg_before_cron);

    let cron_off =
        run_in_ws(&["--config", cfg_s, "plugin", "disable", "cron", "--with-connected", "--json"]);
    assert!(cron_off.status.success(), "{}", String::from_utf8_lossy(&cron_off.stderr));
    let cron_off_v: Value = serde_json::from_slice(&cron_off.stdout).unwrap();
    assert_eq!(cron_off_v["target_groups"], json!(["cron", "elevations"]), "{cron_off_v}");
    let raw_after_cron = std::fs::read_to_string(&cfg).unwrap();
    assert!(raw_after_cron.contains("[plugins.cron]"), "{raw_after_cron}");
    assert!(raw_after_cron.contains("[plugins.elevations]"), "{raw_after_cron}");
    assert!(!raw_after_cron.contains("[plugins.rbac]"), "{raw_after_cron}");
    let chk_after_cron = run_in_ws(&["--config", cfg_s, "plugin", "check", "--strict"]);
    assert!(
        chk_after_cron.status.success(),
        "post-cron-disable strict check failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&chk_after_cron.stdout),
        String::from_utf8_lossy(&chk_after_cron.stderr)
    );
    let disc_after = impromptu_core::plugin::discover_config_root_and_builtin_plugins_tolerant(
        Some(&cfg),
        &[],
        &[repo_root.join("plugins/cron")],
    );
    let (cron_spec, cron_en, _) = disc_after
        .plugins
        .iter()
        .find(|(s, _, _)| s.name == "cron")
        .expect("cron discovered");
    assert!(!cron_en, "imp plugin disable cron must disable unsplit cron at runtime");
    let svcs = impromptu::AgentServices::init(impromptu::AgentServicesInitOpts {
        cfg_path: Some(cfg.clone()),
        ..Default::default()
    })
    .unwrap();
    let eff = impromptu::resolve_effective_oop_specs(&svcs, vec![cron_spec.clone()], true, false);
    assert!(
        !eff.iter().any(|s| s.name == "cron"),
        "resolve_effective_oop_specs must exclude unsplit Agent plugin disabled via [plugins.cron]"
    );

    // Custom Store OOP plugin in `[plugins].paths` shows up in `imp inspect graph --scope store`.
    let custom_store_plug = tmp.path().join("custom_store_audit");
    std::fs::create_dir_all(&custom_store_plug).unwrap();
    std::fs::write(
        custom_store_plug.join("plugin.toml"),
        "name = \"custom_store_audit\"\nversion = \"0.1.0\"\nrpc_version = 1\nscope = \"store\"\ncmd = [\"/bin/true\"]\nconsumes = [\"store.commit.after\"]\n[capabilities]\nallow = [\"events.async\"]\n[[callbacks]]\npattern = \"store.commit.after\"\nmode = \"async\"\n",
    )
    .unwrap();
    let store_cfg = tmp.path().join("store_inspect.toml");
    std::fs::write(
        &store_cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n[plugins.custom_store_audit]\ngrant_manifest = true\n",
            custom_store_plug.to_string_lossy().replace('\\', "/")
        ),
    )
    .unwrap();
    let store_graph_out = run_in_ws(&[
        "--config",
        store_cfg.to_str().unwrap(),
        "inspect",
        "graph",
        "--scope",
        "store",
        "--format",
        "json",
    ]);
    assert!(
        store_graph_out.status.success(),
        "{}",
        String::from_utf8_lossy(&store_graph_out.stderr)
    );
    let sg_json: Value = serde_json::from_slice(&store_graph_out.stdout).unwrap();
    assert!(
        sg_json["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["name"] == "custom_store_audit" && g["scope"] == "store"),
        "inspect graph --scope store must include [plugins].paths store plugins: {sg_json}"
    );
}
