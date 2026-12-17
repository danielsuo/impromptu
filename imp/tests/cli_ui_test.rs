use agent_test_common as common;
use clap::Parser;
use impromptu::{AgentCli, EngineCommand, UiCommand};
use serde_json::Value;
use std::path::Path;
use std::process::Command;

fn run_imp(home: &Path, args: &[&str]) -> std::process::Output {
    Command::new(common::find_imp_binary())
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .args(args)
        .output()
        .expect("run imp")
}

#[test]
fn cli_ui_preserves_server_launch_and_parses_subcommands() {
    let server_default = AgentCli::try_parse_from(["imp", "ui"]).expect("parse imp ui");
    match server_default.command {
        Some(EngineCommand::Ui(args)) => {
            assert_eq!(args.command, None);
            assert_eq!(args.bind, "127.0.0.1");
            assert_eq!(args.port, 7700);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let server_flags =
        AgentCli::try_parse_from(["imp", "ui", "--port", "8088", "--no-auth", "--no-hot-reload"])
            .expect("parse imp ui flags");
    match server_flags.command {
        Some(EngineCommand::Ui(args)) => {
            assert_eq!(args.command, None);
            assert_eq!(args.port, 8088);
            assert!(args.no_auth);
            assert!(args.no_hot_reload);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let schema = AgentCli::try_parse_from(["imp", "ui", "schema", "--json"]).expect("schema");
    assert!(matches!(
        schema.command,
        Some(EngineCommand::Ui(a)) if a.command == Some(UiCommand::Schema { json: true })
    ));

    let check = AgentCli::try_parse_from(["imp", "ui", "check", "./w", "--json"]).expect("check");
    assert!(matches!(
        check.command,
        Some(EngineCommand::Ui(a)) if matches!(a.command, Some(UiCommand::Check { json: true, .. }))
    ));

    let init = AgentCli::try_parse_from([
        "imp",
        "ui",
        "init-widget",
        "pulse",
        "--dir",
        "/tmp/pulse",
        "--table",
        "metrics",
    ])
    .expect("init-widget");
    assert!(matches!(
        init.command,
        Some(EngineCommand::Ui(a))
            if matches!(a.command, Some(UiCommand::InitWidget { ref name, table: Some(_), .. }) if name == "pulse")
    ));
}

#[test]
fn ui_schema_json_outputs_declarative_and_widget_frame_contract() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = run_imp(dir.path(), &["ui", "schema", "--json"]);
    assert!(
        out.status.success(),
        "imp ui schema --json failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).expect("parse schema json");
    assert_eq!(doc["schema_version"], 1);
    assert!(doc["widget_decl"]["properties"]["kind"].is_object());
    assert!(doc["widget_decl"]["properties"]["mode"].is_object());
    assert!(doc["layout_decl"]["properties"]["name"].is_object());
    assert!(doc["layout_decl"]["properties"]["path"].is_object());
    assert!(doc["command_decl"]["properties"]["id"].is_object());
    assert!(doc["command_decl"]["properties"]["title"].is_object());
    assert!(doc["pane_spec"]["tmux_layout_commands"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "set-pane-spec")));
    assert_eq!(doc["widget_frame"]["route"], "/widget_frame");
    assert_eq!(doc["widget_frame"]["sdk_global"], "window.IMP_WIDGET");
    assert!(doc["widget_frame"]["methods"]["onTheme"].is_string());
    assert!(doc["widget_frame"]["methods"]["onUpdate"].is_string());
    assert!(doc["widget_frame"]["importmap_modules"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "@imp/tokens.css")));

    // Global --output-format json also yields JSON.
    let out2 = run_imp(dir.path(), &["--output-format", "json", "ui", "schema"]);
    assert!(out2.status.success());
    let doc2: Value = serde_json::from_slice(&out2.stdout).expect("parse global json");
    assert_eq!(doc2["schema_version"], 1);
}

#[test]
fn ui_init_widget_roundtrip_passes_ui_check_and_plugin_check() {
    let dir = tempfile::tempdir().expect("tempdir");
    let basic_dir = dir.path().join("pulse-basic");
    let init_basic = run_imp(
        dir.path(),
        &[
            "ui",
            "init-widget",
            "pulse-basic",
            "--dir",
            basic_dir.to_str().unwrap(),
        ],
    );
    assert!(
        init_basic.status.success(),
        "init-widget basic failed: {}",
        String::from_utf8_lossy(&init_basic.stderr)
    );
    assert!(basic_dir.join("plugin.toml").is_file());
    assert!(basic_dir.join("assets/widget.html").is_file());

    let ui_chk = run_imp(
        dir.path(),
        &["ui", "check", basic_dir.to_str().unwrap(), "--json"],
    );
    assert!(
        ui_chk.status.success(),
        "imp ui check failed: {}\n{}",
        String::from_utf8_lossy(&ui_chk.stdout),
        String::from_utf8_lossy(&ui_chk.stderr)
    );
    let rep: Value = serde_json::from_slice(&ui_chk.stdout).expect("parse check json");
    assert_eq!(rep["ok"], true);
    assert_eq!(rep["uses_theme_vars"], true);
    assert_eq!(rep["uses_imp_widget"], true);
    assert_eq!(rep["widgets_checked"], 1);

    // Standalone HTML check also succeeds.
    let html_path = basic_dir.join("assets/widget.html");
    let html_chk = run_imp(dir.path(), &["ui", "check", html_path.to_str().unwrap()]);
    assert!(
        html_chk.status.success(),
        "standalone html check failed: {}",
        String::from_utf8_lossy(&html_chk.stderr)
    );

    // `imp plugin check` passes too!
    let plug_chk = run_imp(
        dir.path(),
        &["plugin", "check", basic_dir.to_str().unwrap(), "--json"],
    );
    assert!(
        plug_chk.status.success(),
        "imp plugin check failed: {}\n{}",
        String::from_utf8_lossy(&plug_chk.stdout),
        String::from_utf8_lossy(&plug_chk.stderr)
    );

    // With --table option:
    let tbl_dir = dir.path().join("pulse-table");
    let init_tbl = run_imp(
        dir.path(),
        &[
            "ui",
            "init-widget",
            "pulse-table",
            "--dir",
            tbl_dir.to_str().unwrap(),
            "--table",
            "metrics",
        ],
    );
    assert!(
        init_tbl.status.success(),
        "init-widget --table failed: {}",
        String::from_utf8_lossy(&init_tbl.stderr)
    );
    let tbl_ui_chk = run_imp(
        dir.path(),
        &["ui", "check", tbl_dir.to_str().unwrap(), "--json"],
    );
    assert!(
        tbl_ui_chk.status.success(),
        "table widget ui check failed: {}",
        String::from_utf8_lossy(&tbl_ui_chk.stdout)
    );
    let tbl_plug_chk = run_imp(
        dir.path(),
        &["plugin", "check", tbl_dir.to_str().unwrap(), "--json"],
    );
    assert!(
        tbl_plug_chk.status.success(),
        "table widget plugin check failed: {}",
        String::from_utf8_lossy(&tbl_plug_chk.stdout)
    );

    // Reserved core table is rejected.
    let bad_tbl = run_imp(
        dir.path(),
        &[
            "ui",
            "init-widget",
            "bad-tbl",
            "--dir",
            dir.path().join("bad-tbl").to_str().unwrap(),
            "--table",
            "nodes",
        ],
    );
    assert!(!bad_tbl.status.success());
}

#[test]
fn ui_check_rejects_csp_violations_confinement_escapes_and_bad_manifests() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Missing path
    let missing = run_imp(
        dir.path(),
        &["ui", "check", dir.path().join("nope").to_str().unwrap()],
    );
    assert!(!missing.status.success());

    // 2. External CDN script + fetch + inline onclick + missing theme/bridge
    let bad_html = dir.path().join("bad.html");
    std::fs::write(
        &bad_html,
        r#"<!doctype html>
<html>
<head><link rel="stylesheet" href="https://cdn.example.com/app.css"></head>
<body>
  <button onclick="go()">Go</button>
  <script src="https://cdn.example.com/lib.js"></script>
  <script>
    fetch('https://evil.example/api');
    eval('1+1');
  </script>
</body>
</html>"#,
    )
    .expect("write bad html");
    let bad_html_res = run_imp(
        dir.path(),
        &["ui", "check", bad_html.to_str().unwrap(), "--json"],
    );
    assert!(!bad_html_res.status.success());
    let rep: Value = serde_json::from_slice(&bad_html_res.stdout).expect("parse bad report");
    assert_eq!(rep["ok"], false);
    let errs = rep["errors"].as_array().expect("errors");
    assert!(errs.len() >= 5, "expected multiple CSP/SDK errors, got: {errs:?}");

    // 3. Path traversal escaping plugin root
    let trav_dir = dir.path().join("trav-plugin");
    std::fs::create_dir_all(&trav_dir).expect("mkdir");
    std::fs::write(dir.path().join("outside.html"), "<p>outside</p>").expect("outside");
    std::fs::write(
        trav_dir.join("plugin.toml"),
        "name = \"trav\"\nversion = \"0.1.0\"\n\n[capabilities]\nallow = [\"widgets\"]\n\n[[widgets]]\nkind = \"trav\"\ntitle = \"Trav\"\nmode = \"iframe\"\nentry = \"../outside.html\"\n",
    )
    .expect("manifest");
    let trav_res = run_imp(dir.path(), &["ui", "check", trav_dir.to_str().unwrap()]);
    assert!(!trav_res.status.success());

    // 4. Missing widgets capability + undeclared table
    let cap_dir = dir.path().join("bad-caps");
    std::fs::create_dir_all(cap_dir.join("assets")).expect("mkdir");
    std::fs::write(
        cap_dir.join("assets/widget.html"),
        "<style>body{color:var(--fg);}</style><script>window.IMP_WIDGET.onTheme(()=>{});</script>",
    )
    .expect("html");
    std::fs::write(
        cap_dir.join("plugin.toml"),
        "name = \"badcaps\"\nversion = \"0.1.0\"\n\n[capabilities]\nallow = []\n\n[[widgets]]\nkind = \"badcaps\"\ntitle = \"Bad Caps\"\nmode = \"iframe\"\nentry = \"assets/widget.html\"\ntables = [\"undeclared_tbl\"]\n",
    )
    .expect("manifest");
    let cap_res = run_imp(
        dir.path(),
        &["ui", "check", cap_dir.to_str().unwrap(), "--json"],
    );
    assert!(!cap_res.status.success());
    let cap_rep: Value = serde_json::from_slice(&cap_res.stdout).expect("parse cap report");
    let cap_errs = cap_rep["errors"].as_array().expect("cap errors");
    assert!(cap_errs.iter().any(|e| e.as_str().unwrap_or("").contains("widgets")));
    assert!(cap_errs
        .iter()
        .any(|e| e.as_str().unwrap_or("").contains("undeclared_tbl")));
}

#[test]
fn ui_check_handles_js_strings_comments_ident_boundaries_script_src_and_size_limit() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Standalone "https://..." URL string and same-line trailing eval/fetch are both caught;
    //    real JS comments are ignored; benign identifiers (refetch/myFunction) and data-src pass.
    let bypass_html = dir.path().join("bypass.html");
    std::fs::write(
        &bypass_html,
        r#"<!doctype html>
<style>body { color: var(--fg); }</style>
<script>
  const url = "https://evil.example";
  const sameLine = 'https://a'; eval(x); fetch(sameLine);
  window.IMP_WIDGET.onTheme(() => {});
</script>"#,
    )
    .expect("write bypass html");
    let bypass_res = run_imp(
        dir.path(),
        &["ui", "check", bypass_html.to_str().unwrap(), "--json"],
    );
    assert!(!bypass_res.status.success());
    let bypass_rep: Value = serde_json::from_slice(&bypass_res.stdout).expect("bypass json");
    let bypass_errs = bypass_rep["errors"].as_array().expect("errors");
    assert!(
        bypass_errs.iter().any(|e| e.as_str().unwrap_or("").contains("https://")),
        "expected https:// error, got {bypass_errs:?}"
    );
    assert!(
        bypass_errs.iter().any(|e| e.as_str().unwrap_or("").contains("eval()")),
        "expected eval() error after URL string on same line, got {bypass_errs:?}"
    );
    assert!(
        bypass_errs.iter().any(|e| e.as_str().unwrap_or("").contains("fetch()")),
        "expected fetch() error after URL string on same line, got {bypass_errs:?}"
    );

    // Benign identifiers, real comments, and `<script data-src="...">` pass.
    let benign_html = dir.path().join("benign.html");
    std::fs::write(
        &benign_html,
        r#"<!doctype html>
<style>body { color: var(--fg); }</style>
<script data-src="meta-only">
  // https://comment-only.example eval(ignored)
  /* fetch('ignored') */
  function refetch() { return 1; }
  function prefetch() { return 2; }
  function reval() { return 3; }
  function myFunction() { return 4; }
  const myLocalStorage = {};
  window.IMP_WIDGET.onTheme(() => { refetch(); prefetch(); reval(); myFunction(); });
</script>"#,
    )
    .expect("write benign html");
    let benign_res = run_imp(
        dir.path(),
        &["ui", "check", benign_html.to_str().unwrap(), "--json"],
    );
    assert!(
        benign_res.status.success(),
        "expected benign identifiers & data-src to pass: {}",
        String::from_utf8_lossy(&benign_res.stdout)
    );

    // `<script src = "...">` with whitespace around `=` is rejected.
    let spaced_src_html = dir.path().join("spaced_src.html");
    std::fs::write(
        &spaced_src_html,
        r#"<!doctype html>
<style>body { color: var(--fg); }</style>
<script src = "local.js"></script>
<script>window.IMP_WIDGET.onTheme(() => {});</script>"#,
    )
    .expect("write spaced src html");
    let spaced_res = run_imp(
        dir.path(),
        &["ui", "check", spaced_src_html.to_str().unwrap(), "--json"],
    );
    assert!(!spaced_res.status.success());
    let spaced_rep: Value = serde_json::from_slice(&spaced_res.stdout).expect("spaced json");
    assert!(spaced_rep["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .any(|e| e.as_str().unwrap_or("").contains("<script src=...>")));

    // 2. Standalone .js/.mjs enforces MAX_WIDGET_ASSET_BYTES (2 MiB).
    let huge_js = dir.path().join("huge.mjs");
    let oversized = vec![b' '; 2 * 1024 * 1024 + 1];
    std::fs::write(&huge_js, oversized).expect("write huge js");
    let huge_res = run_imp(
        dir.path(),
        &["ui", "check", huge_js.to_str().unwrap(), "--json"],
    );
    assert!(!huge_res.status.success());
    let huge_rep: Value = serde_json::from_slice(&huge_res.stdout).expect("huge json");
    assert!(huge_rep["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .any(|e| e.as_str().unwrap_or("").contains("size limit")));
}

#[test]
fn ui_cli_boundary_has_no_agent_runtime_or_ui_crate_imports() {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.join("src/cli/ui.rs").is_file())
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let ui_rs = manifest_dir.join("src/cli/ui.rs");
    for rel in ["src/cli/ui.rs", "src/cli/ui/check.rs", "src/cli/ui/init.rs"] {
        let path = if rel == "src/cli/ui.rs" { ui_rs.clone() } else { manifest_dir.join(rel) };
        let src = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {rel}"));
        for forbidden in ["AgentSupervisor", "AgentServices", "impromptu_ui", "crate::lifecycle"] {
            assert!(
                !src.contains(forbidden),
                "{rel} must stay decoupled from `{forbidden}`"
            );
        }
    }
}
