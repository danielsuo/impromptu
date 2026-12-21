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
        Some(EngineCommand::Ui(a)) if a.command == Some(UiCommand::Schema { section: None, json: true })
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
    assert!(doc["pane_spec"]["window_pane_fields"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "kind")));
    assert_eq!(doc["widget_frame"]["route"], "/widget_frame");
    assert_eq!(doc["widget_frame"]["sdk_global"], "window.IMP_WIDGET");
    assert!(doc["widget_frame"]["methods"]["onTheme"].is_string());
    assert!(doc["widget_frame"]["methods"]["onUpdate"].is_string());
    assert!(doc["widget_frame"]["importmap_modules"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == "@imp/theme")));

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
    for rel in [
        "src/cli/ui.rs",
        "src/cli/ui/check.rs",
        "src/cli/ui/drive.rs",
        "src/cli/ui/init.rs",
        "src/cli/ui/v2.rs",
    ] {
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

fn run_imp_env(home: &Path, envs: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(common::find_imp_binary());
    cmd.env("HOME", home)
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env_remove("IMP_TURN_TOKEN")
        .env_remove("IMP_UI_URL")
        .args(args);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("run imp with env")
}

#[test]
fn m2c_ui_check_and_init_widget_determinism_safety_and_schema_sections() {
    let dir = tempfile::tempdir().expect("tempdir");

    // 1. Default `imp ui init-widget foo` writes sandboxed-by-default widget under ~/.config/impromptu/ui/widgets/foo
    //    and immediately passes both default `imp ui check` and explicit `--strict --json` deterministically.
    let init_foo = run_imp(dir.path(), &["ui", "init-widget", "foo"]);
    assert!(init_foo.status.success(), "init foo: {}", String::from_utf8_lossy(&init_foo.stderr));
    let foo_dir = dir.path().join("config/impromptu/ui/widgets/foo");
    let wj: Value = serde_json::from_str(&std::fs::read_to_string(foo_dir.join("widget.json")).unwrap()).unwrap();
    assert_eq!(wj["trust"], "sandboxed");
    assert_eq!(wj["mode"], "frame");
    assert_eq!(wj["kind"], "user.foo");

    let chk1 = run_imp(dir.path(), &["ui", "check", "--strict", "--json"]);
    let chk2 = run_imp(dir.path(), &["ui", "check", "--strict", "--json"]);
    assert!(chk1.status.success(), "default check failed: {}", String::from_utf8_lossy(&chk1.stdout));
    assert_eq!(chk1.stdout, chk2.stdout, "imp ui check output must be byte-deterministic");
    let chk_doc: Value = serde_json::from_slice(&chk1.stdout).unwrap();
    assert_eq!((chk_doc["ok"].as_bool(), chk_doc["widgets_checked"].as_u64()), (Some(true), Some(1)));

    // 2. Refuses silent overwrite without --force; succeeds cleanly with --force; --mode spec also passes.
    let sentinel = foo_dir.join("widget.json");
    let orig = std::fs::read_to_string(&sentinel).unwrap();
    let dup = run_imp(dir.path(), &["ui", "init-widget", "foo"]);
    assert!(!dup.status.success(), "must refuse overwrite without --force");
    assert!(String::from_utf8_lossy(&dup.stderr).contains("E_ALREADY_EXISTS"));
    assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), orig);

    let forced = run_imp(dir.path(), &["ui", "init-widget", "foo", "--force"]);
    assert!(forced.status.success(), "init --force: {}", String::from_utf8_lossy(&forced.stderr));

    let spec_init = run_imp(dir.path(), &["ui", "init-widget", "bar", "--mode", "spec"]);
    assert!(spec_init.status.success(), "init --mode spec: {}", String::from_utf8_lossy(&spec_init.stderr));
    let bar_dir = dir.path().join("config/impromptu/ui/widgets/bar");
    let spec_wj: Value = serde_json::from_str(&std::fs::read_to_string(bar_dir.join("widget.json")).unwrap()).unwrap();
    assert_eq!(spec_wj["spec"]["id"], "user.bar", "spec UiDocument must emit mountDocument-valid doc.id");
    assert_eq!(spec_wj["spec"]["root"]["id"], "bar", "spec UiNode must emit mountDocument-valid root.id");
    assert!(spec_wj["spec"]["root"].get("key").is_none(), "spec UiNode must not emit legacy 'key'");
    let spec_chk = run_imp(
        dir.path(),
        &["ui", "check", bar_dir.to_str().unwrap(), "--strict", "--json"],
    );
    assert!(spec_chk.status.success(), "spec check: {}", String::from_utf8_lossy(&spec_chk.stdout));

    // Bare-filename targets (`widget.json`, `plugin.toml`, `*.layout.json`) from current_dir must succeed without E_PATH_TRAVERSAL.
    for (cwd, bare) in [(&foo_dir, "widget.json"), (&foo_dir, "plugin.toml"), (&bar_dir, "widget.json")] {
        let out = std::process::Command::new(common::find_imp_binary())
            .current_dir(cwd)
            .env("XDG_CONFIG_HOME", dir.path().join("config"))
            .args(["ui", "check", bare, "--strict", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "bare '{bare}' failed: {}", String::from_utf8_lossy(&out.stdout));
    }

    // 3. Rejects traversal, slashes, prototype keys (including toString/valueOf), and leading digits in init-widget name.
    for bad_name in ["../evil", "..", "a/b", "a\\b", "/etc/evil", "__proto__", "toString", "valueOf", "9lives", ""] {
        let r = run_imp(dir.path(), &["ui", "init-widget", bad_name]);
        assert!(!r.status.success(), "bad name '{bad_name}' must fail");
    }
    assert!(!dir.path().join("config/impromptu/ui/widgets/evil").exists());
    assert!(!dir.path().join("config/impromptu/ui/evil").exists());

    // 4. Valid *.layout.json passes; cyclic, bad-ratio, and proto-key layouts fail with typed codes.
    let layouts = dir.path().join("config/impromptu/ui/layouts");
    std::fs::create_dir_all(&layouts).unwrap();
    let good_layout = layouts.join("default.layout.json");
    std::fs::write(
        &good_layout,
        r#"{
            "schemaVersion": 1, "id": "default", "title": "Default",
            "root": {
                "id": "shell", "tag": "imp-shell",
                "children": [
                    { "id": "top", "tag": "imp-pane", "slot": "topbar", "props": { "widget": "workbench.topbar", "pin": "docked" } },
                    { "id": "main", "tag": "imp-split", "slot": "main", "props": { "orientation": "horizontal", "sizes": [0.3, 0.7], "minSize": [0.2, 0.4] },
                      "children": [
                        { "id": "channels", "tag": "imp-pane", "props": { "widget": "swarm.channels" } },
                        { "id": "feed", "tag": "imp-pane", "props": { "widget": "swarm.feed" } }
                      ]
                    }
                ]
            }
        }"#,
    ).unwrap();
    let gl = run_imp(dir.path(), &["ui", "check", good_layout.to_str().unwrap(), "--strict", "--json"]);
    assert!(gl.status.success(), "valid layout failed: {}", String::from_utf8_lossy(&gl.stdout));
    // Full user UI dir check now passes 2 widgets + 1 layout.
    let all = run_imp(dir.path(), &["ui", "check", "--strict", "--json"]);
    assert!(all.status.success(), "all ui dir: {}", String::from_utf8_lossy(&all.stdout));
    let all_doc: Value = serde_json::from_slice(&all.stdout).unwrap();
    assert_eq!((all_doc["widgets_checked"].as_u64(), all_doc["layouts_checked"].as_u64()), (Some(2), Some(1)));

    let assert_diag = |target: &Path, expected_code: &str| {
        let out = run_imp(dir.path(), &["ui", "check", target.to_str().unwrap(), "--json"]);
        assert!(!out.status.success(), "expected {expected_code} failure on {}", target.display());
        let doc: Value = serde_json::from_slice(&out.stdout).expect("diag json");
        assert_eq!(doc["ok"], false);
        let codes: Vec<&str> = doc["diagnostics"].as_array().unwrap().iter().filter_map(|d| d["code"].as_str()).collect();
        assert!(codes.contains(&expected_code), "expected {expected_code} in {codes:?} ({doc})");
    };

    // Cyclic layout (ancestor node id cycle AND mutual extends cycle).
    let cyc_node = dir.path().join("cycle_node.layout.json");
    std::fs::write(
        &cyc_node,
        r#"{"schemaVersion":1,"id":"cyc","root":{"id":"n1","tag":"imp-stack","children":[{"id":"n1","tag":"imp-pane","props":{"widget":"user.foo"}}]}}"#,
    ).unwrap();
    assert_diag(&cyc_node, "E_CYCLE");

    let cyc_a = dir.path().join("a.layout.json");
    let cyc_b = dir.path().join("b.layout.json");
    std::fs::write(&cyc_a, r#"{"schemaVersion":1,"id":"a","extends":"b.layout.json","root":{"id":"r","tag":"imp-pane","props":{"widget":"user.foo"}}}"#).unwrap();
    std::fs::write(&cyc_b, r#"{"schemaVersion":1,"id":"b","extends":"a.layout.json","root":{"id":"r","tag":"imp-pane","props":{"widget":"user.foo"}}}"#).unwrap();
    assert_diag(&cyc_a, "E_CYCLE");
    // `--strict` aligns 1:1 with runtime `ui/core/layout.ts` (`extends` rejected with E_UNKNOWN_KEY).
    let ext_strict = run_imp(dir.path(), &["ui", "check", cyc_a.to_str().unwrap(), "--strict", "--json"]);
    assert!(!ext_strict.status.success());
    assert!(String::from_utf8_lossy(&ext_strict.stdout).contains("E_UNKNOWN_KEY"));
    // Bare-filename layout (including valid non-strict `extends`) works from current_dir.
    let base_l = dir.path().join("base.layout.json");
    let child_l = dir.path().join("child.layout.json");
    std::fs::write(&base_l, r#"{"schemaVersion":1,"id":"base","root":{"id":"r","tag":"imp-pane","props":{"widget":"user.foo"}}}"#).unwrap();
    std::fs::write(&child_l, r#"{"schemaVersion":1,"id":"child","extends":"base.layout.json","root":{"id":"r","tag":"imp-pane","props":{"widget":"user.foo"}}}"#).unwrap();
    let bare_l = std::process::Command::new(common::find_imp_binary())
        .current_dir(dir.path())
        .args(["ui", "check", "child.layout.json", "--json"])
        .output()
        .unwrap();
    assert!(bare_l.status.success(), "bare child.layout.json failed: {}", String::from_utf8_lossy(&bare_l.stdout));

    // Layout depth 16 passes, depth 17 fails E_MAX_DEPTH; 3 free floats passes, 4 fails E_MAX_FREE_FLOATS (`ui/core/layout.ts`).
    fn nested_layout(depth: usize) -> serde_json::Value {
        let mut node = serde_json::json!({"id": format!("n{depth}"), "tag": "imp-pane", "props": {"widget": "user.foo"}});
        for d in (0..depth).rev() {
            node = serde_json::json!({"id": format!("n{d}"), "tag": "imp-stack", "children": [node]});
        }
        serde_json::json!({"schemaVersion": 1, "id": "depth", "root": node})
    }
    let d16 = dir.path().join("d16.layout.json");
    let d17 = dir.path().join("d17.layout.json");
    std::fs::write(&d16, nested_layout(16).to_string()).unwrap();
    std::fs::write(&d17, nested_layout(17).to_string()).unwrap();
    assert!(run_imp(dir.path(), &["ui", "check", d16.to_str().unwrap(), "--strict", "--json"]).status.success());
    assert_diag(&d17, "E_MAX_DEPTH");

    let mk_floats = |n: usize| {
        let mut ch = vec![serde_json::json!({"id": "m", "tag": "imp-pane", "slot": "main", "props": {"widget": "user.foo"}})];
        for i in 0..n {
            ch.push(serde_json::json!({"id": format!("f{i}"), "tag": "imp-pane", "slot": "float", "props": {"widget": "user.foo", "anchor": "free"}}));
        }
        serde_json::json!({"schemaVersion": 1, "id": "fl", "root": {"id": "sh", "tag": "imp-shell", "children": ch}}).to_string()
    };
    let f3 = dir.path().join("f3.layout.json");
    let f4 = dir.path().join("f4.layout.json");
    std::fs::write(&f3, mk_floats(3)).unwrap();
    std::fs::write(&f4, mk_floats(4)).unwrap();
    assert!(run_imp(dir.path(), &["ui", "check", f3.to_str().unwrap(), "--strict", "--json"]).status.success());
    assert_diag(&f4, "E_MAX_FREE_FLOATS");

    // Spec widget missing `spec.id` or `spec.root.id` (e.g. legacy `key`) or object `nodes` fails E_INVALID_DOC;
    // flat `nodes: UiNode[]` with `root: "r1"`, `form`, `params`, and `skeleton` (`ui/core/mount.ts`) passes `--strict`.
    let bad_spec = dir.path().join("bad_spec.widget.json");
    std::fs::write(
        &bad_spec,
        r#"{"schemaVersion":1,"kind":"user.badspec","title":"Bad","mode":"spec","capabilities":{"capabilities":["ui.read"]},"spec":{"schemaVersion":1,"root":{"tag":"imp-card","key":"bad","children":[]}}}"#,
    ).unwrap();
    assert_diag(&bad_spec, "E_INVALID_DOC");
    let flat_spec = dir.path().join("flat_spec.widget.json");
    std::fs::write(
        &flat_spec,
        r#"{"schemaVersion":1,"kind":"user.flat","title":"Flat","mode":"spec","capabilities":{"capabilities":["ui.read"]},"spec":{"schemaVersion":1,"id":"user.flat","form":{},"params":{},"nodes":[{"id":"r1","tag":"imp-card","skeleton":true}],"root":"r1"}}"#,
    ).unwrap();
    assert!(run_imp(dir.path(), &["ui", "check", flat_spec.to_str().unwrap(), "--strict", "--json"]).status.success());

    // Coexisting plugin.toml + widget.json still runs CSP/asset checks on widget.json's `entry`.
    let coexist = dir.path().join("coexist-plugin");
    std::fs::create_dir_all(coexist.join("assets")).unwrap();
    std::fs::write(coexist.join("assets/widget.html"), "<style>body{color:var(--fg);}</style><script>window.IMP_WIDGET.onTheme(()=>{});</script>").unwrap();
    std::fs::write(coexist.join("assets/evil.html"), "<style>body{color:var(--fg);}</style><script>eval(\"1\");</script>").unwrap();
    std::fs::write(
        coexist.join("plugin.toml"),
        "name = \"coexist\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[[widgets]]\nkind = \"coexist\"\ntitle = \"Coexist\"\nmode = \"iframe\"\nentry = \"assets/widget.html\"\n",
    ).unwrap();
    std::fs::write(
        coexist.join("widget.json"),
        r#"{"schemaVersion":1,"kind":"user.coexist","title":"Coexist","trust":"sandboxed","mode":"frame","entry":"assets/evil.html","capabilities":{"capabilities":["ui.read"]}}"#,
    ).unwrap();
    let cx = run_imp(dir.path(), &["ui", "check", coexist.to_str().unwrap(), "--strict", "--json"]);
    assert!(!cx.status.success(), "widget.json evil.html entry must fail CSP check even beside clean plugin.toml");
    assert!(String::from_utf8_lossy(&cx.stdout).contains("eval("), "got {}", String::from_utf8_lossy(&cx.stdout));

    let bad_ratio = dir.path().join("ratio.layout.json");
    std::fs::write(
        &bad_ratio,
        r#"{"schemaVersion":1,"id":"r","root":{"id":"s","tag":"imp-split","props":{"sizes":[0.5,0.2]},"children":[{"id":"a","tag":"imp-pane","props":{"widget":"user.a"}},{"id":"b","tag":"imp-pane","props":{"widget":"user.b"}}]}}"#,
    ).unwrap();
    assert_diag(&bad_ratio, "E_SPLIT_RATIO");

    // 5. Invalid capability, tainted non-read capability, path traversal, and 'first-party' escalation all fail with typed codes.
    let bad_cap = dir.path().join("bad_cap.widget.json");
    std::fs::write(
        &bad_cap,
        r#"{"schemaVersion":1,"kind":"user.bad","title":"Bad","mode":"spec","capabilities":{"capabilities":["shell","state.write:*","bogus.cap"]},"spec":{"schemaVersion":1,"root":{"tag":"imp-card"}}}"#,
    ).unwrap();
    assert_diag(&bad_cap, "E_CAPABILITY_DENIED");

    let bad_taint = dir.path().join("tainted.widget.json");
    std::fs::write(
        &bad_taint,
        r#"{"schemaVersion":1,"kind":"user.taint","title":"Taint","mode":"spec","capabilities":{"capabilities":["ui.read","state.write"],"writes":["local.x"],"tainted":true},"spec":{"schemaVersion":1,"root":{"tag":"imp-card"}}}"#,
    ).unwrap();
    assert_diag(&bad_taint, "E_TAINT_BLOCKED");

    let bad_trav = dir.path().join("trav.widget.json");
    std::fs::write(
        &bad_trav,
        r#"{"schemaVersion":1,"kind":"user.trav","title":"Trav","mode":"frame","entry":"../escape.html","capabilities":{"capabilities":["ui.read"]}}"#,
    ).unwrap();
    assert_diag(&bad_trav, "E_PATH_TRAVERSAL");

    let fp_json = dir.path().join("fp.widget.json");
    std::fs::write(
        &fp_json,
        r#"{"schemaVersion":1,"kind":"user.fp","title":"FP","trust":"first-party","mode":"spec","capabilities":{"capabilities":["ui.read"]},"spec":{"schemaVersion":1,"root":{"tag":"imp-card"}}}"#,
    ).unwrap();
    assert_diag(&fp_json, "E_TRUST_DENIED");

    let mod_json = dir.path().join("mod.widget.json");
    std::fs::write(
        &mod_json,
        r#"{"schemaVersion":1,"kind":"user.mod","title":"Mod","mode":"module","capabilities":{"capabilities":["ui.read"]}}"#,
    ).unwrap();
    assert_diag(&mod_json, "E_TRUST_DENIED");

    let fp_toml_dir = dir.path().join("fp-plugin");
    std::fs::create_dir_all(fp_toml_dir.join("assets")).unwrap();
    std::fs::write(fp_toml_dir.join("assets/widget.html"), "<style>body{color:var(--fg);}</style><script>window.IMP_WIDGET.onTheme(()=>{});</script>").unwrap();
    std::fs::write(
        fp_toml_dir.join("plugin.toml"),
        "name = \"fp\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[[widgets]]\nkind = \"fp\"\ntitle = \"FP\"\ntrust = \"first-party\"\nmode = \"iframe\"\nentry = \"assets/widget.html\"\n",
    ).unwrap();
    assert_diag(&fp_toml_dir, "E_TRUST_DENIED");
    std::fs::write(
        fp_toml_dir.join("plugin.toml"),
        "name = \"fp\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[[widgets]]\nkind = \"fp\"\ntitle = \"FP\"\ntrust = true\nmode = \"iframe\"\nentry = \"assets/widget.html\"\n",
    ).unwrap();
    assert_diag(&fp_toml_dir, "E_TRUST_DENIED");

    // 6. `imp ui schema` (plain + --section) emits valid canonical JSON including 2-tier trust, layout, widgets, and ui_drive.
    let sch = run_imp(dir.path(), &["ui", "schema"]);
    assert!(sch.status.success());
    let sch_doc: Value = serde_json::from_slice(&sch.stdout).unwrap();
    assert_eq!(sch_doc["widget_trust"], serde_json::json!(["first-party", "sandboxed"]));
    assert_eq!(sch_doc["ui_drive"]["max_projected_tools"], 32);
    assert_eq!(sch_doc["ui_drive"]["auth_env"], "IMP_TURN_TOKEN");
    for sec in ["layout", "widgets", "capabilities", "drive"] {
        let s = run_imp(dir.path(), &["ui", "schema", "--section", sec]);
        assert!(s.status.success(), "schema section {sec} failed");
        let _: Value = serde_json::from_slice(&s.stdout).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2c_imp_ui_state_tools_call_end_to_end_and_typed_exit_codes() {
    use impromptu_ui::api_ui_drive::TurnTokenSpec;
    use serde_json::json;

    let dir = tempfile::tempdir().expect("tempdir");
    // Zero secrets in argv: `--token` and `--turn-token` flags do not exist on any drive command.
    for sub in ["state", "tools", "call"] {
        assert!(AgentCli::try_parse_from(["imp", "ui", sub, "--token", "secret"]).is_err());
        assert!(AgentCli::try_parse_from(["imp", "ui", sub, "--turn-token", "secret"]).is_err());
    }

    let db = dir.path().join("cli_drive.db");
    let _store = impromptu_store::open_store_path(&db).expect("open store");
    let mut cfg = impromptu_ui::ServerConfig::new(&db);
    cfg.port = 0;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = impromptu_ui::start_server(cfg).await.expect("start server");
    let addr = srv.addr();
    let base_url = format!("http://{addr}");
    let tok = srv.mint_turn_token(TurnTokenSpec::new("cli-turn-1", "agent:cli")).expect("mint");

    // Missing/wrong IMP_TURN_TOKEN -> exit code 6 (E_UNAUTHORIZED); non-loopback http:// -> exit code 6 (E_FORBIDDEN).
    let no_tok = run_imp_env(dir.path(), &[("IMP_UI_URL", &base_url)], &["ui", "state", "--json"]);
    assert_eq!(no_tok.status.code(), Some(6));
    assert_eq!(serde_json::from_slice::<Value>(&no_tok.stdout).unwrap()["code"], "E_UNAUTHORIZED");

    let bad_tok = run_imp_env(dir.path(), &[("IMP_UI_URL", &base_url), ("IMP_TURN_TOKEN", "wrong")], &["ui", "state", "--json"]);
    assert_eq!(bad_tok.status.code(), Some(6));

    let remote_http = run_imp_env(
        dir.path(),
        &[("IMP_UI_URL", "http://example.com:7700"), ("IMP_TURN_TOKEN", &tok)],
        &["ui", "state", "--json"],
    );
    assert_eq!(remote_http.status.code(), Some(6));

    // 0 tabs -> exit code 7 (E_NO_UI_CLIENT); bad JSON args -> exit code 2 (E_INVALID_ARGS).
    let envs = [("IMP_UI_URL", base_url.as_str()), ("IMP_TURN_TOKEN", tok.as_str())];
    let no_tab = run_imp_env(dir.path(), &envs, &["ui", "state", "--json"]);
    assert_eq!(no_tab.status.code(), Some(7));
    assert_eq!(serde_json::from_slice::<Value>(&no_tab.stdout).unwrap()["code"], "E_NO_UI_CLIENT");

    let bad_args = run_imp_env(dir.path(), &envs, &["ui", "call", "ui__act", "{not-json", "--json"]);
    assert_eq!(bad_args.status.code(), Some(2));
    let proto_args = run_imp_env(dir.path(), &envs, &["ui", "call", "ui__act", r#"{"toString":1}"#, "--json"]);
    assert_eq!(proto_args.status.code(), Some(2));

    // Spawn a fake browser tab over reqwest chunked SSE (`GET /api/events?tab_id=...`) replying to `/api/ui/drive_reply`.
    let spawn_tab = |tab_id: &'static str, tainted: std::sync::Arc<std::sync::atomic::AtomicBool>| {
        let base = base_url.clone();
        tokio::spawn(async move {
            let client = reqwest::Client::builder().no_proxy().build().unwrap();
            let mut resp = client.get(format!("{base}/api/events?tab_id={tab_id}")).send().await.unwrap();
            let mut pending = String::new();
            let mut ev_name = String::new();
            while let Ok(Some(chunk)) = resp.chunk().await {
                pending.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(nl) = pending.find('\n') {
                    let line = pending[..nl].trim_end_matches('\r').to_string();
                    pending.drain(..=nl);
                    if let Some(e) = line.strip_prefix("event: ") {
                        ev_name = e.to_string();
                    } else if let Some(d) = line.strip_prefix("data: ") {
                        if ev_name == "ui_drive_req" {
                            let q: Value = serde_json::from_str(d).unwrap();
                            let is_t = tainted.load(std::sync::atomic::Ordering::Relaxed);
                            let reply = match q["kind"].as_str().unwrap() {
                                "state" => json!({
                                    "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                    "ok": true, "surface_tainted": is_t,
                                    "result": { "tab": tab_id, "epoch": 42, "surfaceTainted": is_t }
                                }),
                                "tools" => json!({
                                    "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                    "ok": true, "surface_tainted": is_t,
                                    "result": [
                                        { "name": "ui__inspect", "description": "Inspect", "inputSchema": {"type":"object"}, "annotations": { "door": "read", "capabilities": ["ui.read"] } },
                                        { "name": "swarm__post", "description": "Post", "inputSchema": {"type":"object"}, "annotations": { "door": "two-way", "capabilities": ["state.write:swarm"] } }
                                    ]
                                }),
                                _ => match q["tool"].as_str().unwrap_or("") {
                                    "ui__inspect" => json!({
                                        "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                        "ok": true, "surface_tainted": is_t, "result": { "seen": tab_id }
                                    }),
                                    "busy__edit" => json!({
                                        "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                        "ok": false, "surface_tainted": is_t, "code": "E_HUMAN_ACTIVE", "message": "user typing"
                                    }),
                                    "swarm__post" if q["expect_epoch"].as_u64() != Some(42) => json!({
                                        "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                        "ok": false, "surface_tainted": is_t, "code": "E_STALE_TARGET", "message": "epoch moved", "snapshot": { "epoch": 42 }
                                    }),
                                    _ => json!({
                                        "req_id": q["req_id"], "tab_id": tab_id, "reply_nonce": q["reply_nonce"],
                                        "ok": true, "surface_tainted": is_t, "outcome": "applied",
                                        "result": { "echo": q["args"], "epoch": q["expect_epoch"] }
                                    }),
                                },
                            };
                            let _ = client.post(format!("{base}/api/ui/drive_reply")).json(&reply).send().await;
                        }
                    } else if line.is_empty() {
                        ev_name.clear();
                    }
                }
            }
        })
    };

    let taint_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let tab1 = spawn_tab("tab_one", std::sync::Arc::clone(&taint_flag));
    for _ in 0..50 {
        if srv.live_ui_tabs().len() == 1 { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    // `imp ui state --json`, `imp ui tools --json`, and `imp ui call` succeed against sole tab.
    let st_ok = run_imp_env(dir.path(), &envs, &["ui", "state", "--json"]);
    assert!(st_ok.status.success(), "state err: {}", String::from_utf8_lossy(&st_ok.stderr));
    let st_json: Value = serde_json::from_slice(&st_ok.stdout).unwrap();
    assert_eq!((st_json["tab_id"].as_str(), st_json["state"]["epoch"].as_u64()), (Some("tab_one"), Some(42)));

    let tl_ok = run_imp_env(dir.path(), &envs, &["ui", "tools", "--json"]);
    assert!(tl_ok.status.success());
    let tl_json: Value = serde_json::from_slice(&tl_ok.stdout).unwrap();
    assert_eq!(tl_json["tools"].as_array().unwrap().len(), 2);

    let call_ok = run_imp_env(
        dir.path(), &envs,
        &["ui", "call", "swarm__post", r#"{"msg":"hello"}"#, "--expect-epoch", "42", "--timeout-ms", "3000", "--json"],
    );
    assert!(call_ok.status.success(), "call ok: {}", String::from_utf8_lossy(&call_ok.stdout));
    assert_eq!(serde_json::from_slice::<Value>(&call_ok.stdout).unwrap()["result"]["echo"]["msg"], "hello");

    // E_STALE_TARGET -> exit 4; E_HUMAN_ACTIVE -> exit 5.
    let stale = run_imp_env(dir.path(), &envs, &["ui", "call", "swarm__post", "{}", "--expect-epoch", "9", "--json"]);
    assert_eq!(stale.status.code(), Some(4));
    assert_eq!(serde_json::from_slice::<Value>(&stale.stdout).unwrap()["code"], "E_STALE_TARGET");

    let human = run_imp_env(dir.path(), &envs, &["ui", "call", "busy__edit", "{}", "--json"]);
    assert_eq!(human.status.code(), Some(5));
    assert_eq!(serde_json::from_slice::<Value>(&human.stdout).unwrap()["code"], "E_HUMAN_ACTIVE");

    // 2 tabs without --tab -> exit 3 (E_AMBIGUOUS_CLIENT); with --tab tab_two -> exit 0.
    let tab2 = spawn_tab("tab_two", std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    for _ in 0..50 {
        if srv.live_ui_tabs().len() == 2 { break; }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let amb = run_imp_env(dir.path(), &envs, &["ui", "state", "--json"]);
    assert_eq!(amb.status.code(), Some(3));
    let amb_doc: Value = serde_json::from_slice(&amb.stdout).unwrap();
    assert_eq!(amb_doc["code"], "E_AMBIGUOUS_CLIENT");
    assert_eq!(amb_doc["tabs"].as_array().unwrap().len(), 2);

    let explicit = run_imp_env(dir.path(), &envs, &["ui", "state", "--tab", "tab_two", "--json"]);
    assert!(explicit.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&explicit.stdout).unwrap()["state"]["tab"], "tab_two");
    tab2.abort();

    // Tainted surface: state & clamped tools & read call exit 0; two-way call exits 6 (E_TAINTED).
    taint_flag.store(true, std::sync::atomic::Ordering::Relaxed);
    let st_t = run_imp_env(dir.path(), &envs, &["ui", "state", "--tab", "tab_one", "--json"]);
    assert!(st_t.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&st_t.stdout).unwrap()["surface_tainted"], true);

    let tl_t = run_imp_env(dir.path(), &envs, &["ui", "tools", "--tab", "tab_one", "--json"]);
    assert!(tl_t.status.success());
    let tl_t_doc: Value = serde_json::from_slice(&tl_t.stdout).unwrap();
    assert_eq!(tl_t_doc["tools"].as_array().unwrap().len(), 1);
    assert_eq!(tl_t_doc["tools"][0]["name"], "ui__inspect");

    let blocked = run_imp_env(dir.path(), &envs, &["ui", "call", "swarm__post", "{}", "--tab", "tab_one", "--expect-epoch", "42", "--json"]);
    assert_eq!(blocked.status.code(), Some(6));
    assert_eq!(serde_json::from_slice::<Value>(&blocked.stdout).unwrap()["code"], "E_TAINTED");

    let ro_ok = run_imp_env(dir.path(), &envs, &["ui", "call", "ui__inspect", "{}", "--tab", "tab_one", "--json"]);
    assert!(ro_ok.status.success());

    tab1.abort();
    srv.shutdown().await;
}
