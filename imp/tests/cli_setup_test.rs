//! Hermetic tests for `imp setup {init, service, tailscale}`.
//!
//! All tests isolate `HOME`, `XDG_*`, and `PATH` inside `tempfile::TempDir` with
//! stubbed `systemctl`, `launchctl`, and `tailscale` executables so the host's
//! real service manager and Tailscale configuration are never touched.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::setup::{
    render_launchd_plist, render_systemd_unit, setup_init, setup_service, setup_tailscale,
    InitOpts, ServiceOpts, ServicePlatform, SetupCommand, SetupEnv, TailscaleOpts, LAUNCHD_LABEL,
    SYSTEMD_UNIT_NAME,
};
use impromptu::{AgentCli, EngineCommand};
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

fn write_exec(path: &Path, body: &str) -> PathBuf {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create stub parent");
    }
    fs::write(path, body).expect("write stub");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod stub");
    path.to_path_buf()
}

fn test_env(tmp: &TempDir, platform: ServicePlatform, bin_dir: &Path) -> SetupEnv {
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(bin_dir).expect("create bin_dir");
    // Give stub scripts minimal POSIX utilities (/bin) after `bin_dir` without exposing
    // any real host `systemctl`, `launchctl`, or `tailscale`.
    SetupEnv {
        platform,
        home: Some(home),
        xdg_config_home: None,
        xdg_state_home: None,
        path: Some(OsString::from(bin_dir.as_os_str())),
        cwd: tmp.path().to_path_buf(),
        euid: 501,
        has_env_ui_token: false,
    }
}

fn fake_imp(tmp: &TempDir) -> PathBuf {
    write_exec(&tmp.path().join("opt/bin/imp"), "#!/bin/sh\necho 'imp 0.5.0'\n")
}

#[test]
fn cli_setup_parses_subcommands_and_rejects_port_zero() {
    let init = AgentCli::try_parse_from(["imp", "setup", "init", "--dry-run", "--port", "8123"])
        .expect("parse setup init");
    assert_eq!(
        init.command,
        Some(EngineCommand::Setup {
            command: SetupCommand::Init { port: Some(8123), dry_run: true, json: false },
        })
    );

    let svc = AgentCli::try_parse_from(["imp", "setup", "service", "--json"])
        .expect("parse setup service");
    assert_eq!(
        svc.command,
        Some(EngineCommand::Setup {
            command: SetupCommand::Service {
                port: None,
                imp_bin: None,
                dry_run: false,
                json: true,
            },
        })
    );

    let ts = AgentCli::try_parse_from(["imp", "setup", "tailscale", "--port", "9000", "--dry-run"])
        .expect("parse setup tailscale");
    assert_eq!(
        ts.command,
        Some(EngineCommand::Setup {
            command: SetupCommand::Tailscale { port: Some(9000), dry_run: true, json: false },
        })
    );

    for bad in ["0", "65536", "-1", "abc"] {
        assert!(
            AgentCli::try_parse_from(["imp", "setup", "service", "--port", bad]).is_err(),
            "expected port '{bad}' to be rejected"
        );
    }
}

#[test]
fn setup_init_dry_run_and_idempotent_zero_clobber() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let home = env.home.as_ref().unwrap();

    // 1. Dry-run creates nothing.
    let dry = setup_init(&env, &InitOpts { port: Some(7788), dry_run: true, ..Default::default() })
        .expect("dry run");
    assert!(dry.dry_run);
    assert!(dry.config_created);
    assert!(!dry.config_path.exists());
    assert!(!dry.state_dir.exists());

    // 2. First real run initializes valid TOML config (0600) and state dir.
    let first =
        setup_init(&env, &InitOpts { port: Some(7788), dry_run: false, ..Default::default() })
            .expect("first init");
    assert!(first.config_created);
    assert!(!first.store_existed);
    assert_eq!(first.config_path, home.join(".config/impromptu/config.toml"));
    assert_eq!(first.store_path, home.join(".local/state/impromptu/store.db"));
    assert!(first.state_dir.is_dir());

    let mode = fs::metadata(&first.config_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "starter config.toml must be owner-only 0600");
    let parsed: toml::Value =
        toml::from_str(&fs::read_to_string(&first.config_path).unwrap()).expect("valid TOML");
    assert_eq!(
        parsed["store"]["path"].as_str(),
        Some(first.store_path.to_str().unwrap())
    );
    assert_eq!(parsed["ui"]["bind"].as_str(), Some("127.0.0.1"));
    assert_eq!(parsed["ui"]["port"].as_integer(), Some(7788));

    // 3. Re-run with custom config + existing store.db NEVER clobbers either file.
    let custom_cfg = "# user config\n[models]\ndefault = \"echo\"\n[ui]\nport = 8400\n";
    let custom_db = b"SQLite format 3\0user-precious-data";
    fs::write(&first.config_path, custom_cfg).unwrap();
    fs::write(&first.store_path, custom_db).unwrap();

    let second =
        setup_init(&env, &InitOpts { port: Some(9999), dry_run: false, ..Default::default() })
            .expect("second init");
    assert!(!second.config_created);
    assert!(second.store_existed);
    assert_eq!(fs::read_to_string(&first.config_path).unwrap(), custom_cfg);
    assert_eq!(fs::read(&first.store_path).unwrap(), custom_db);

    // 4. macOS preserves existing ~/Library/Application Support/impromptu/config.toml.
    let mac_tmp = TempDir::new().expect("mac tempdir");
    let mac_env = test_env(&mac_tmp, ServicePlatform::MacOs, &mac_tmp.path().join("bin"));
    let mac_cfg = mac_env
        .home
        .as_ref()
        .unwrap()
        .join("Library/Application Support/impromptu/config.toml");
    fs::create_dir_all(mac_cfg.parent().unwrap()).unwrap();
    fs::write(&mac_cfg, "[ui]\ninstance_name = \"MacMini\"\n").unwrap();
    let mac_init = setup_init(&mac_env, &InitOpts::default()).expect("mac init");
    assert_eq!(mac_init.config_path, mac_cfg);
    assert!(!mac_init.config_created);
    assert!(!mac_env.home.as_ref().unwrap().join(".config/impromptu/config.toml").exists());
}

#[test]
fn setup_service_linux_systemd_generation_idempotency_and_port_update() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let log = tmp.path().join("systemctl.log");
    write_exec(
        &bin.join("systemctl"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n",
            log.display()
        ),
    );
    let imp = fake_imp(&tmp);
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let home = env.home.as_ref().unwrap();

    // Dry-run prints unit and commands without touching disk or systemctl.
    let dry = setup_service(
        &env,
        &ServiceOpts { port: Some(7700), imp_bin: Some(imp.clone()), dry_run: true, ..Default::default() },
    )
    .expect("dry-run service");
    assert_eq!(dry.manager, "systemd");
    assert!(!dry.unit_path.exists());
    assert!(!log.exists());
    assert!(dry.unit_content.contains("--bind 127.0.0.1 --port 7700"));

    // First install writes unit and enables --now (no redundant restart).
    let r1 = setup_service(
        &env,
        &ServiceOpts { port: Some(7700), imp_bin: Some(imp.clone()), dry_run: false, ..Default::default() },
    )
    .expect("install linux service");
    assert_eq!(r1.unit_path, home.join(".config/systemd/user").join(SYSTEMD_UNIT_NAME));
    assert!(r1.unit_changed);
    assert!(r1.config_created);
    assert_eq!(r1.listen_url, "http://127.0.0.1:7700");
    let unit = fs::read_to_string(&r1.unit_path).unwrap();
    assert!(unit.contains("[Unit]"));
    assert!(unit.contains("[Service]"));
    assert!(unit.contains("Restart=on-failure"));
    assert!(unit.contains("KillMode=control-group"));
    assert!(unit.contains("WantedBy=default.target"));
    assert!(unit.contains(&format!(
        "ExecStart={} ui --config {} --store {} --bind 127.0.0.1 --port 7700",
        imp.display(),
        r1.config_path.display(),
        r1.store_path.display()
    )));
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(),
        vec!["--user daemon-reload", "--user enable --now impromptu.service"]
    );

    // Re-running with identical options leaves unit unchanged and preserves custom config.
    let user_cfg = "[store]\npath = \"~/.local/state/impromptu/store.db\"\n# keep me\n";
    fs::write(&r1.config_path, user_cfg).unwrap();
    fs::write(&log, "").unwrap();
    let r2 = setup_service(
        &env,
        &ServiceOpts { port: Some(7700), imp_bin: Some(imp.clone()), dry_run: false, ..Default::default() },
    )
    .expect("idempotent re-run");
    assert!(!r2.unit_changed);
    assert!(!r2.config_created);
    assert_eq!(fs::read_to_string(&r1.config_path).unwrap(), user_cfg);
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(),
        vec!["--user daemon-reload", "--user enable --now impromptu.service"]
    );

    // Changing port updates unit and triggers systemctl --user restart to converge immediately.
    fs::write(&log, "").unwrap();
    let r3 = setup_service(
        &env,
        &ServiceOpts { port: Some(8899), imp_bin: Some(imp), dry_run: false, ..Default::default() },
    )
    .expect("port change update");
    assert!(r3.unit_changed);
    assert_eq!(r3.listen_url, "http://127.0.0.1:8899");
    assert!(fs::read_to_string(&r3.unit_path).unwrap().contains("--port 8899"));
    assert_eq!(
        fs::read_to_string(&log).unwrap().lines().collect::<Vec<_>>(),
        vec![
            "--user daemon-reload",
            "--user enable --now impromptu.service",
            "--user restart impromptu.service",
        ]
    );
}

#[test]
fn setup_service_macos_launchd_plist_generation_and_idempotency() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let log = tmp.path().join("launchctl.log");
    let loaded_marker = tmp.path().join("launchctl.loaded");
    write_exec(
        &bin.join("launchctl"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
               print) [ -f '{marker}' ] && exit 0 || exit 113 ;;\n\
               bootstrap) : > '{marker}'; exit 0 ;;\n\
               bootout) /bin/rm -f '{marker}'; exit 0 ;;\n\
               *) exit 1 ;;\n\
             esac\n",
            log = log.display(),
            marker = loaded_marker.display(),
        ),
    );
    let imp = fake_imp(&tmp);
    let env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    let home = env.home.as_ref().unwrap();

    // First install writes valid plist and runs bootstrap gui/501.
    let r1 = setup_service(
        &env,
        &ServiceOpts { port: Some(7755), imp_bin: Some(imp.clone()), dry_run: false, ..Default::default() },
    )
    .expect("install macos service");
    assert_eq!(r1.manager, "launchd");
    assert_eq!(r1.service_name, LAUNCHD_LABEL);
    assert_eq!(
        r1.unit_path,
        home.join("Library/LaunchAgents/dev.impromptu.server.plist")
    );
    assert!(r1.unit_changed);
    let plist = fs::read_to_string(&r1.unit_path).unwrap();
    assert_eq!(
        r1.config_path,
        home.join("Library/Application Support/impromptu/config.toml")
    );
    assert!(plist.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(plist.contains("<string>dev.impromptu.server</string>"));
    assert!(plist.contains(&format!("<string>{}</string>", r1.config_path.display())));
    assert!(!home.join(".config/impromptu/config.toml").exists());
    assert!(plist.contains("<string>127.0.0.1</string>"));
    assert!(plist.contains("<string>7755</string>"));
    assert!(plist.contains("  <key>RunAtLoad</key>\n  <true/>"));
    assert!(plist.contains("    <key>SuccessfulExit</key>\n    <false/>"));
    assert!(home.join(".local/state/impromptu/logs").is_dir());
    let calls1: Vec<_> = fs::read_to_string(&log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(
        calls1,
        vec![
            "print gui/501/dev.impromptu.server".to_string(),
            format!("bootstrap gui/501 {}", r1.unit_path.display()),
        ]
    );

    // Second run with same port is a clean no-op (no bootout/bootstrap churn).
    fs::write(&log, "").unwrap();
    let r2 = setup_service(
        &env,
        &ServiceOpts { port: Some(7755), imp_bin: Some(imp.clone()), dry_run: false, ..Default::default() },
    )
    .expect("macos idempotent rerun");
    assert!(!r2.unit_changed);
    assert!(r2.commands.is_empty());
    assert_eq!(fs::read_to_string(&log).unwrap().trim(), "print gui/501/dev.impromptu.server");

    // Port update boots out and re-bootstraps cleanly.
    fs::write(&log, "").unwrap();
    let r3 = setup_service(
        &env,
        &ServiceOpts { port: Some(7766), imp_bin: Some(imp), dry_run: false, ..Default::default() },
    )
    .expect("macos port update");
    assert!(r3.unit_changed);
    let calls3: Vec<_> = fs::read_to_string(&log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(
        calls3,
        vec![
            "print gui/501/dev.impromptu.server".to_string(),
            format!("bootout gui/501 {}", r3.unit_path.display()),
            format!("bootstrap gui/501 {}", r3.unit_path.display()),
        ]
    );
}

#[test]
fn service_renderers_escape_special_paths_and_missing_manager_is_actionable() {
    let unit = render_systemd_unit(
        Path::new("/opt/my $app/100%/imp"),
        Path::new("/srv/acct/.config/imp \"a\"/config.toml"),
        Path::new("/srv/acct/.local/state/imp/store.db"),
        Path::new("/srv/acct/.local/state/100%"),
        Path::new("/srv/acct"),
        7700,
    )
    .expect("render systemd unit with special chars");
    assert!(unit.contains("\"/opt/my $$app/100%%/imp\""));
    assert!(unit.contains("\"/srv/acct/.config/imp \\\"a\\\"/config.toml\""));
    assert!(unit.contains("WorkingDirectory=/srv/acct/.local/state/100%%"));

    let plist = render_launchd_plist(
        Path::new("/srv/a&b/bin/imp"),
        Path::new("/srv/a&b/.config/<imp>/config.toml"),
        Path::new("/srv/a&b/.local/state/impromptu/store.db"),
        Path::new("/srv/a&b/.local/state/impromptu"),
        Path::new("/srv/a&b"),
        7700,
    )
    .expect("render launchd plist with xml entities");
    assert!(plist.contains("<string>/srv/a&amp;b/bin/imp</string>"));
    assert!(plist.contains("<string>/srv/a&amp;b/.config/&lt;imp&gt;/config.toml</string>"));

    // Missing systemctl still writes unit file and gives exact manual enable instructions.
    let tmp = TempDir::new().expect("tempdir");
    let imp = fake_imp(&tmp);
    let env = test_env(&tmp, ServicePlatform::Linux, &tmp.path().join("empty_bin"));
    let err = setup_service(
        &env,
        &ServiceOpts { imp_bin: Some(imp), ..Default::default() },
    )
    .expect_err("missing systemctl must error");
    assert!(err.contains("systemctl was not found"), "got: {err}");
    assert!(err.contains("systemctl --user enable --now impromptu.service"), "got: {err}");
    assert!(env.home.unwrap().join(".config/systemd/user/impromptu.service").is_file());
}

#[test]
fn setup_tailscale_handles_missing_logged_out_active_and_dry_run() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");

    // 1. Missing tailscale binary: actionable Linux & macOS guidance, dry-run still succeeds.
    let linux_env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let err_linux = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: Some(7700), dry_run: false, ..Default::default() },
    )
    .expect_err("missing tailscale on linux");
    assert!(err_linux.contains("https://tailscale.com/download/linux"), "got: {err_linux}");
    assert!(err_linux.contains("tailscale up"), "got: {err_linux}");

    let mac_env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    let err_mac = setup_tailscale(
        &mac_env,
        &TailscaleOpts { port: Some(7700), dry_run: false, ..Default::default() },
    )
    .expect_err("missing tailscale on macos");
    assert!(err_mac.contains("https://tailscale.com/download/mac"), "got: {err_mac}");
    assert!(err_mac.contains("tailscale up"), "got: {err_mac}");

    let dry_missing = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: Some(8080), dry_run: true, ..Default::default() },
    )
    .expect("dry-run without tailscale");
    assert!(dry_missing.dry_run);
    assert_eq!(dry_missing.command, "tailscale serve --bg --https=443 http://127.0.0.1:8080");
    assert_eq!(dry_missing.https_url, "https://<host>.<tailnet>.ts.net");
    assert!(dry_missing.config_updated);
    assert!(dry_missing.auth_token_generated);
    // Placeholder DNSName must not be written into `ui.public_url`.
    assert_eq!(
        dry_missing.updated_keys,
        vec!["ui.trusted_proxies", "ui.device_auth", "ui.auth_token"]
    );
    assert!(!dry_missing.config_path.exists(), "dry-run must not write config.toml");

    // 2. Logged-out states (NeedsLogin, Stopped, NeedsMachineAuth) fail cleanly without calling serve
    //    or mutating config.toml.
    let serve_log = tmp.path().join("ts_serve.log");
    let state_file = tmp.path().join("ts_state.json");
    let cfg_path = linux_env.home.as_ref().unwrap().join(".config/impromptu/config.toml");
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ] && [ \"$2\" = \"--json\" ]; then\n\
               /bin/cat '{state}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"serve\" ]; then\n\
               # Hardening must already be persisted to config.toml BEFORE serve opens HTTPS.\n\
               /bin/grep -q 'auth_token = ' '{cfg}' || exit 91\n\
               /bin/grep -q 'trusted_proxies = ' '{cfg}' || exit 92\n\
               printf '%s\\n' \"$*\" >> '{log}'\n\
               exit 0\n\
             fi\n\
             exit 2\n",
            state = state_file.display(),
            cfg = cfg_path.display(),
            log = serve_log.display(),
        ),
    );

    fs::write(&state_file, r#"{"BackendState":"NeedsLogin"}"#).unwrap();
    let err_login = setup_tailscale(&linux_env, &TailscaleOpts::default())
        .expect_err("NeedsLogin must fail");
    assert!(err_login.contains("NeedsLogin") && err_login.contains("sudo tailscale up"), "got: {err_login}");
    assert!(!serve_log.exists(), "must not invoke tailscale serve when logged out");
    assert!(!cfg_path.exists(), "logged-out failure must not create config.toml");

    fs::write(&state_file, r#"{"BackendState":"Stopped"}"#).unwrap();
    let err_stopped =
        setup_tailscale(&mac_env, &TailscaleOpts::default()).expect_err("Stopped must fail");
    assert!(err_stopped.contains("stopped") && err_stopped.contains("tailscale up"), "got: {err_stopped}");
    assert!(!serve_log.exists());

    fs::write(&state_file, r#"{"BackendState":"NeedsMachineAuth"}"#).unwrap();
    let err_auth = setup_tailscale(&linux_env, &TailscaleOpts::default())
        .expect_err("NeedsMachineAuth must fail");
    assert!(err_auth.contains("admin/machines"), "got: {err_auth}");
    assert!(!serve_log.exists());

    // 3. Active Tailscale: dry-run previews live DNSName + hardening keys without writing;
    //    live run hardens `[ui]` (0600, trusted_proxies, public_url, device_auth, 32-byte
    //    CSPRNG auth_token) before calling `tailscale serve`, inherits `[ui].port`, preserves
    //    comments/keys, and is idempotent on re-run without rotating auth_token.
    fs::write(
        &state_file,
        r#"{
          "BackendState": "Running",
          "Self": {"DNSName": "Workstation.Tail99aa.ts.net.", "HostName": "workstation"},
          "CurrentTailnet": {"MagicDNSSuffix": "tail99aa.ts.net", "MagicDNSEnabled": true}
        }"#,
    )
    .unwrap();
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    let orig_cfg = "# user comment\n[ui]\nport = 7910\n";
    fs::write(&cfg_path, orig_cfg).unwrap();
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644)).unwrap();

    let dry_active = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: None, dry_run: true, ..Default::default() },
    )
    .expect("dry-run active");
    assert_eq!(dry_active.https_url, "https://workstation.tail99aa.ts.net");
    assert_eq!(dry_active.target_url, "http://127.0.0.1:7910");
    assert!(dry_active.config_updated);
    assert!(dry_active.auth_token_generated);
    assert_eq!(
        dry_active.updated_keys,
        vec!["ui.trusted_proxies", "ui.public_url", "ui.device_auth", "ui.auth_token"]
    );
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);
    assert!(!serve_log.exists(), "dry-run must never execute tailscale serve");

    let live1 = setup_tailscale(&linux_env, &TailscaleOpts::default()).expect("live tailscale 1");
    assert_eq!(live1.https_url, "https://workstation.tail99aa.ts.net");
    assert_eq!(live1.config_path, cfg_path);
    assert!(live1.config_updated);
    assert!(live1.auth_token_generated);
    assert_eq!(
        live1.updated_keys,
        vec!["ui.trusted_proxies", "ui.public_url", "ui.device_auth", "ui.auth_token"]
    );
    assert_eq!(live1.warning, None);
    let mode = fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "config.toml with auth_token must be tightened to 0600, got {mode:o}");
    let hardened_raw = fs::read_to_string(&cfg_path).unwrap();
    assert!(hardened_raw.contains("# user comment"), "must preserve comments: {hardened_raw}");
    let doc: toml::Value = toml::from_str(&hardened_raw).expect("valid hardened toml");
    let ui = doc.get("ui").and_then(toml::Value::as_table).expect("[ui] table");
    assert_eq!(ui.get("port").and_then(toml::Value::as_integer), Some(7910));
    assert_eq!(
        ui.get("public_url").and_then(toml::Value::as_str),
        Some("https://workstation.tail99aa.ts.net")
    );
    assert_eq!(ui.get("device_auth").and_then(toml::Value::as_bool), Some(true));
    let proxies: Vec<&str> = ui
        .get("trusted_proxies")
        .and_then(toml::Value::as_array)
        .expect("trusted_proxies array")
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(proxies, vec!["127.0.0.1/32", "::1/128"]);
    let token = ui.get("auth_token").and_then(toml::Value::as_str).expect("auth_token string");
    assert_eq!(token.len(), 64, "expected 32-byte hex token, got len {}", token.len());
    assert!(token.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    // Report struct / JSON serialization must never carry the raw secret token.
    let report_json = serde_json::to_string(&live1).unwrap();
    assert!(!report_json.contains(token), "report json leaked auth_token: {report_json}");

    // Second run is a clean config no-op and preserves the exact same auth_token.
    let live2 = setup_tailscale(&linux_env, &TailscaleOpts::default()).expect("live tailscale 2");
    assert!(!live2.config_updated);
    assert!(!live2.auth_token_generated);
    assert!(live2.updated_keys.is_empty());
    assert_eq!(live2.https_url, live1.https_url);
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), hardened_raw);
    assert_eq!(
        fs::read_to_string(&serve_log).unwrap().lines().collect::<Vec<_>>(),
        vec![
            "serve --bg --https=443 http://127.0.0.1:7910",
            "serve --bg --https=443 http://127.0.0.1:7910",
        ]
    );
}

#[test]
fn setup_tailscale_preserves_custom_ui_auth_env_token_and_allow_unauthenticated() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"box.tail42.ts.net.\"}}'\n\
           exit 0\n\
         fi\n\
         [ \"$1\" = \"serve\" ] && exit 0\n\
         exit 2\n",
    );

    // Case A: Explicit user settings (custom token, custom proxy CIDR, custom public_url,
    // explicit device_auth = false, and other sections/comments) are untouched.
    let env_a = test_env(&tmp, ServicePlatform::Linux, &bin);
    let cfg_a = tmp.path().join("custom.toml");
    let custom_raw = "# keep top comment\n\
        [models]\n\
        default = \"custom-model\"\n\n\
        [ui]\n\
        bind = \"127.0.0.1\"\n\
        port = 7700\n\
        auth_token = \"user-managed-secret\"\n\
        device_auth = false\n\
        public_url = \"https://custom.tail42.ts.net\"\n\
        trusted_proxies = [\"127.0.0.1/32\"]\n";
    fs::write(&cfg_a, custom_raw).unwrap();
    let rep_a = setup_tailscale(
        &env_a,
        &TailscaleOpts { config: Some(cfg_a.clone()), ..Default::default() },
    )
    .expect("custom ui config");
    assert!(!rep_a.config_updated);
    assert!(!rep_a.auth_token_generated);
    assert!(rep_a.updated_keys.is_empty());
    assert_eq!(fs::read_to_string(&cfg_a).unwrap(), custom_raw);
    assert_eq!(fs::metadata(&cfg_a).unwrap().permissions().mode() & 0o777, 0o600);

    // Case B: IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN set in env -> populate trusted_proxies,
    // public_url, and device_auth, but do NOT write a duplicate auth_token to disk.
    let mut env_b = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_b.has_env_ui_token = true;
    let cfg_b = tmp.path().join("env_token.toml");
    let rep_b = setup_tailscale(
        &env_b,
        &TailscaleOpts { config: Some(cfg_b.clone()), ..Default::default() },
    )
    .expect("env token tailscale");
    assert!(rep_b.config_updated);
    assert!(!rep_b.auth_token_generated);
    assert_eq!(
        rep_b.updated_keys,
        vec!["ui.trusted_proxies", "ui.public_url", "ui.device_auth"]
    );
    let doc_b: toml::Value = toml::from_str(&fs::read_to_string(&cfg_b).unwrap()).unwrap();
    assert!(doc_b["ui"].get("auth_token").is_none());
    assert_eq!(doc_b["ui"]["device_auth"].as_bool(), Some(true));
    assert_eq!(doc_b["ui"]["public_url"].as_str(), Some("https://box.tail42.ts.net"));
    assert_eq!(fs::metadata(&cfg_b).unwrap().permissions().mode() & 0o777, 0o600);

    // Case C: Explicit `allow_unauthenticated = true` -> set trusted_proxies + public_url,
    // leave auth_token and device_auth unset (no invalid config mix), and emit warning.
    let env_c = test_env(&tmp, ServicePlatform::Linux, &bin);
    let cfg_c = tmp.path().join("allow_unauth.toml");
    fs::write(&cfg_c, "[ui]\nallow_unauthenticated = true\n").unwrap();
    let rep_c = setup_tailscale(
        &env_c,
        &TailscaleOpts { config: Some(cfg_c.clone()), ..Default::default() },
    )
    .expect("allow_unauthenticated tailscale");
    assert!(rep_c.config_updated);
    assert!(!rep_c.auth_token_generated);
    assert_eq!(rep_c.updated_keys, vec!["ui.trusted_proxies", "ui.public_url"]);
    assert!(
        rep_c.warning.as_deref().is_some_and(|w| w.contains("allow_unauthenticated")),
        "expected unauthenticated warning, got: {:?}",
        rep_c.warning
    );
    let doc_c: toml::Value = toml::from_str(&fs::read_to_string(&cfg_c).unwrap()).unwrap();
    assert!(doc_c["ui"].get("auth_token").is_none());
    assert!(doc_c["ui"].get("device_auth").is_none());
    assert_eq!(doc_c["ui"]["public_url"].as_str(), Some("https://box.tail42.ts.net"));
}

#[test]
fn setup_macos_config_path_matches_core_default_and_respects_xdg_override() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"mac.tail1.ts.net.\"}}'\n\
           exit 0\n\
         fi\n\
         exit 0\n",
    );
    let mut env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    let home = env.home.as_ref().unwrap().clone();
    let app_support_cfg = home.join("Library/Application Support/impromptu/config.toml");

    // Without XDG_CONFIG_HOME, macOS uses ~/Library/Application Support/impromptu/config.toml.
    let init_rep = setup_init(
        &env,
        &InitOpts { port: Some(7844), ..Default::default() },
    )
    .expect("macos init");
    assert_eq!(init_rep.config_path, app_support_cfg);
    assert!(app_support_cfg.is_file());
    assert!(!home.join(".config/impromptu/config.toml").exists());

    // `setup_tailscale` reads port 7844 from and hardens that exact same path.
    let ts_rep = setup_tailscale(&env, &TailscaleOpts::default()).expect("macos tailscale");
    assert_eq!(ts_rep.config_path, app_support_cfg);
    assert_eq!(ts_rep.target_url, "http://127.0.0.1:7844");
    assert!(ts_rep.auth_token_generated);
    assert!(!home.join(".config/impromptu/config.toml").exists());

    // With XDG_CONFIG_HOME set, macOS respects XDG_CONFIG_HOME/impromptu/config.toml.
    let xdg = tmp.path().join("mac_xdg");
    env.xdg_config_home = Some(xdg.clone());
    let xdg_rep = setup_init(&env, &InitOpts::default()).expect("macos xdg init");
    assert_eq!(xdg_rep.config_path, xdg.join("impromptu/config.toml"));
    assert!(xdg_rep.config_path.is_file());
}

#[test]
fn setup_tailscale_operator_permission_error_gives_actionable_hint() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"box.tail1.ts.net.\"}}'\n\
           exit 0\n\
         fi\n\
         echo 'Access denied: serve config denied' >&2\n\
         exit 1\n",
    );
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let err = setup_tailscale(&env, &TailscaleOpts::default()).expect_err("denied serve");
    assert!(err.contains("--operator="), "expected operator hint, got: {err}");
}

#[test]
fn setup_service_and_tailscale_inherit_configured_port_and_reject_bad_toml() {
    let tmp = TempDir::new().expect("tempdir");
    let imp = fake_imp(&tmp);
    let bin = tmp.path().join("bin");
    let ts_log = tmp.path().join("ts.log");
    write_exec(&bin.join("systemctl"), "#!/bin/sh\nexit 0\n");
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{}'\n\
             if [ \"$1\" = \"status\" ]; then\n\
               printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"box.tail01.ts.net.\"}}}}'\n\
             fi\n\
             exit 0\n",
            ts_log.display()
        ),
    );
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let cfg = env.home.as_ref().unwrap().join(".config/impromptu/config.toml");
    fs::create_dir_all(cfg.parent().unwrap()).unwrap();

    // Malformed config.toml fails fast instead of silently falling back to 7700.
    fs::write(&cfg, "[ui\nport = broken\n").unwrap();
    let bad = setup_service(
        &env,
        &ServiceOpts { imp_bin: Some(imp.clone()), dry_run: true, ..Default::default() },
    )
    .expect_err("malformed config.toml must fail explicitly");
    assert!(bad.contains("TOML") || bad.contains("parse") || bad.contains("config"), "got: {bad}");

    // Valid [ui] port = 8123 is inherited by both setup_service and setup_tailscale.
    fs::write(&cfg, "[ui]\nport = 8123\n").unwrap();
    let svc = setup_service(
        &env,
        &ServiceOpts { imp_bin: Some(imp), ..Default::default() },
    )
    .expect("service inherits port 8123");
    assert_eq!(svc.listen_url, "http://127.0.0.1:8123");
    assert_eq!(fs::read_to_string(&cfg).unwrap(), "[ui]\nport = 8123\n");

    let ts = setup_tailscale(&env, &TailscaleOpts::default())
        .expect("tailscale inherits port 8123");
    assert_eq!(ts.target_url, "http://127.0.0.1:8123");
    assert_eq!(ts.https_url, "https://box.tail01.ts.net");
    let calls = fs::read_to_string(&ts_log).unwrap();
    assert!(calls.contains("serve --bg --https=443 http://127.0.0.1:8123"), "{calls}");
}

#[test]
fn imp_binary_setup_e2e_preserves_builtin_plugin_discovery() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let stub_bin = tmp.path().join("stub_bin");
    fs::create_dir_all(&home).unwrap();
    write_exec(
        &stub_bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"mini.example.ts.net.\"}}'\n\
           exit 0\n\
         fi\n\
         [ \"$1\" = \"serve\" ] && [ \"$2\" = \"--bg\" ] && [ \"$3\" = \"--https=443\" ] && [ \"$4\" = \"http://127.0.0.1:7820\" ]\n",
    );
    let imp = common::find_imp_binary();

    let out_init = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .args(["setup", "init", "--port", "7820", "--json"])
        .output()
        .expect("run imp setup init");
    assert!(out_init.status.success(), "stderr: {}", String::from_utf8_lossy(&out_init.stderr));
    let init_json: Value = serde_json::from_slice(&out_init.stdout).expect("init json");
    assert_eq!(init_json["config_created"], true);
    assert_eq!(init_json["port"], 7820);

    // Starter config.toml must not break `imp inspect plugins --json`.
    let out_plugins = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["inspect", "plugins", "--json"])
        .output()
        .expect("run imp inspect plugins");
    assert!(
        out_plugins.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_plugins.stderr)
    );
    let plugins: Value = serde_json::from_slice(&out_plugins.stdout).expect("plugins json");
    assert!(!plugins.as_array().expect("plugins array").is_empty());

    // `imp setup tailscale` inherits port 7820, hardens `[ui]` in config.toml (0600) with
    // auth_token + device_auth + public_url + trusted_proxies, and never prints the secret.
    let out_ts = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["setup", "tailscale"])
        .output()
        .expect("run imp setup tailscale");
    assert!(out_ts.status.success(), "stderr: {}", String::from_utf8_lossy(&out_ts.stderr));
    let ts_stdout = String::from_utf8_lossy(&out_ts.stdout);
    let ts_stderr = String::from_utf8_lossy(&out_ts.stderr);
    assert!(ts_stdout.contains("https://mini.example.ts.net"), "stdout: {ts_stdout}");
    assert!(ts_stdout.contains("http://127.0.0.1:7820"), "stdout: {ts_stdout}");
    assert!(ts_stdout.contains("auth_token"), "stdout: {ts_stdout}");

    let cfg_file = xdg_cfg.join("impromptu/config.toml");
    assert_eq!(fs::metadata(&cfg_file).unwrap().permissions().mode() & 0o777, 0o600);
    let cfg_doc: toml::Value = toml::from_str(&fs::read_to_string(&cfg_file).unwrap()).unwrap();
    let token = cfg_doc["ui"]["auth_token"].as_str().expect("persisted auth_token");
    assert_eq!(token.len(), 64);
    assert_eq!(cfg_doc["ui"]["device_auth"].as_bool(), Some(true));
    assert_eq!(cfg_doc["ui"]["public_url"].as_str(), Some("https://mini.example.ts.net"));
    assert!(!ts_stdout.contains(token), "human stdout leaked auth_token");
    assert!(!ts_stderr.contains(token), "human stderr leaked auth_token");

    // Re-running with `--json` is idempotent and also never leaks auth_token.
    let out_ts_json = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["setup", "tailscale", "--json"])
        .output()
        .expect("run imp setup tailscale --json");
    assert!(out_ts_json.status.success());
    let json_stdout = String::from_utf8_lossy(&out_ts_json.stdout);
    let json_stderr = String::from_utf8_lossy(&out_ts_json.stderr);
    assert!(!json_stdout.contains(token), "--json stdout leaked auth_token");
    assert!(!json_stderr.contains(token), "--json stderr leaked auth_token");
    let ts_val: Value = serde_json::from_slice(&out_ts_json.stdout).expect("tailscale json");
    assert_eq!(ts_val["config_updated"], false);
    assert_eq!(ts_val["auth_token_generated"], false);
    assert_eq!(ts_val["https_url"], "https://mini.example.ts.net");

    // When IMP_UI_TOKEN is supplied in the environment, `imp setup tailscale` honors it without
    // generating a duplicate on-disk auth_token or echoing the env token.
    let env_tok = "env-ui-secret-token-xyz-987654";
    let env_cfg = tmp.path().join("env_tok_cfg.toml");
    let out_env_tok = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .env("IMP_UI_TOKEN", env_tok)
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args([
            "setup",
            "tailscale",
            "--config",
            env_cfg.to_str().unwrap(),
            "--port",
            "7820",
            "--json",
        ])
        .output()
        .expect("run imp setup tailscale with IMP_UI_TOKEN");
    assert!(out_env_tok.status.success());
    let env_stdout = String::from_utf8_lossy(&out_env_tok.stdout);
    let env_stderr = String::from_utf8_lossy(&out_env_tok.stderr);
    assert!(!env_stdout.contains(env_tok) && !env_stderr.contains(env_tok));
    let env_val: Value = serde_json::from_slice(&out_env_tok.stdout).expect("env tok json");
    assert_eq!(env_val["auth_token_generated"], false);
    let env_cfg_raw = fs::read_to_string(&env_cfg).unwrap();
    assert!(!env_cfg_raw.contains(env_tok));
    let env_doc: toml::Value = toml::from_str(&env_cfg_raw).unwrap();
    assert!(env_doc["ui"].get("auth_token").is_none());
    assert_eq!(env_doc["ui"]["device_auth"].as_bool(), Some(true));
}
