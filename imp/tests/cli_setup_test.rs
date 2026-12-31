//! Hermetic tests for `imp setup {init, service, tailscale}`.
//!
//! All tests isolate `HOME`, `XDG_*`, and `PATH` inside `tempfile::TempDir` with
//! stubbed `systemctl`, `launchctl`, and `tailscale` executables so the host's
//! real service manager and Tailscale configuration are never touched.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::setup::{
    render_launchd_plist, render_systemd_unit, setup_init, setup_service, setup_service_status,
    setup_service_uninstall, setup_tailscale, setup_tailscale_async, setup_tailscale_off,
    setup_tailscale_status, InitOpts, ServiceOpts, ServicePlatform,
    SetupEnv, TailscaleOpts, LAUNCHD_LABEL, SYSTEMD_UNIT_NAME,
};
use impromptu::{AgentCli, EngineCommand};
use serde_json::Value;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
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
        user: Some("alice".into()),
        has_env_ui_token: false,
        macos_tailscale_app: tmp.path().join("Applications/Tailscale.app"),
        tailscale_fallback_bin_dirs: Vec::new(),
        tailscale_install_url_override: None,
        tailscale_known_sockets: Vec::new(),
        tailscale_proc_dir: None,
        tailscale_start_timeout: Duration::from_millis(500),
        tailscale_start_retry_delay: Duration::from_millis(20),
        stdin_is_tty: false,
        https_probe_url_override: None,
        https_probe_timeout: Duration::from_millis(250),
        https_probe_retry_delay: Duration::from_millis(25),
    }
}

fn fake_imp(tmp: &TempDir) -> PathBuf {
    write_exec(&tmp.path().join("opt/bin/imp"), "#!/bin/sh\necho 'imp 0.5.0'\n")
}

/// Reserves and releases an unused ephemeral loopback port so hermetic tests never collide
/// with a real `imp ui`/`gimp` (or any other service) bound on `127.0.0.1:7700`.
fn unused_loopback_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("ephemeral local_addr").port()
}

#[test]
fn cli_setup_parses_subcommands_and_rejects_port_zero() {
    assert!(AgentCli::try_parse_from(["imp", "setup"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "setup", "init"]).is_err());

    let bare = AgentCli::try_parse_from([
        "imp",
        "up",
        "--setup",
        "--port",
        "8123",
        "--url",
        "https://imp.example.com",
        "--non-interactive",
        "--dry-run",
        "--json",
    ])
    .expect("parse imp up --setup");
    assert!(bare.opts.json);
    assert_eq!(
        bare.command,
        Some(EngineCommand::Up(impromptu::UpArgs {
            setup: true,
            port: Some(8123),
            url: Some("https://imp.example.com".into()),
            non_interactive: true,
            dry_run: true,
            ..Default::default()
        }))
    );
    assert!(AgentCli::try_parse_from(["imp", "up", "--url", "https://imp.example.com"]).is_err());

    let init = AgentCli::try_parse_from(["imp", "up", "--init-only", "--dry-run", "--port", "8123"])
        .expect("parse up --init-only");
    assert!(!init.opts.json);
    assert_eq!(
        init.command,
        Some(EngineCommand::Up(impromptu::UpArgs {
            init_only: true,
            port: Some(8123),
            dry_run: true,
            ..Default::default()
        }))
    );

    let svc = AgentCli::try_parse_from(["imp", "up", "--service", "--json"])
        .expect("parse up --service");
    assert!(svc.opts.json);
    assert_eq!(
        svc.command,
        Some(EngineCommand::Up(impromptu::UpArgs { service: true, ..Default::default() }))
    );

    let ts = AgentCli::try_parse_from([
        "imp",
        "up",
        "--tailscale",
        "--init-only",
        "--port",
        "9000",
        "--https-port",
        "8443",
        "--pair",
        "--force",
        "--dry-run",
    ])
    .expect("parse up --tailscale");
    assert_eq!(
        ts.command,
        Some(EngineCommand::Up(impromptu::UpArgs {
            tailscale: true,
            init_only: true,
            port: Some(9000),
            https_port: Some(8443),
            pair: true,
            force: true,
            dry_run: true,
            ..Default::default()
        }))
    );

    for argv in [
        vec!["imp", "up", "tailscale", "--init-only", "--port", "9000", "--force", "--dry-run"],
        vec!["imp", "up", "--port", "9000", "--init-only", "--force", "--dry-run", "tailscale"],
    ] {
        let shorthand = AgentCli::try_parse_from(&argv).expect("parse up tailscale shorthand");
        assert_eq!(
            shorthand.command,
            Some(EngineCommand::Up(impromptu::UpArgs {
                target: Some(impromptu::UpTarget::Tailscale),
                init_only: true,
                port: Some(9000),
                force: true,
                dry_run: true,
                ..Default::default()
            }))
        );
    }
    assert!(AgentCli::try_parse_from(["imp", "up", "tailscale", "--no-tailscale"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "up", "unknown-target"]).is_err());

    let up_help = Command::new(common::find_imp_binary())
        .args(["up", "--help"])
        .output()
        .expect("run imp up --help");
    assert!(up_help.status.success());
    let up_help_text = String::from_utf8_lossy(&up_help.stdout);
    assert!(up_help_text.contains("--tailscale"), "missing --tailscale in:\n{up_help_text}");
    assert!(!up_help_text.contains("Commands:"), "unexpected Commands: in:\n{up_help_text}");
    assert!(!up_help_text.contains("[TARGET]"), "hidden [TARGET] leaked in:\n{up_help_text}");

    assert!(AgentCli::try_parse_from(["imp", "up", "--force"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "up", "--init-only", "--service"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "up", "--init-only", "--setup"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "up", "--tailscale", "--https-port", "0"]).is_err());

    for bad in ["65536", "-1", "abc"] {
        assert!(
            AgentCli::try_parse_from(["imp", "up", "--service", "--port", bad]).is_err(),
            "expected port '{bad}' to be rejected"
        );
    }
    let zero_out = Command::new(common::find_imp_binary())
        .args(["up", "--service", "--port", "0", "--dry-run"])
        .output()
        .expect("run imp up --service --port 0");
    assert!(!zero_out.status.success(), "expected --service --port 0 to be rejected");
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
    assert!(
        parsed["ui"].get("bind").is_none(),
        "starter config omits [ui].bind so imp up defaults to device-auth-gated LAN/Tailscale"
    );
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
    assert!(dry.unit_content.contains("up --supervised"));
    assert!(dry.unit_content.contains("--port 7700"));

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
        "ExecStart={} up --supervised --config {} --state {} --data-dir {} --port 7700",
        imp.display(),
        r1.config_path.display(),
        r1.store_path.display(),
        r1.store_path.parent().unwrap().display()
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
    assert!(plist.contains("<string>up</string>"));
    assert!(plist.contains("<string>--supervised</string>"));
    assert!(plist.contains("<string>--data-dir</string>"));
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
    let free_port = unused_loopback_port();
    let cfg_port = unused_loopback_port();

    // 1. Missing tailscale binary: actionable Linux & macOS guidance, dry-run still succeeds.
    let linux_env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let err_linux = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: Some(free_port), dry_run: false, ..Default::default() },
    )
    .expect_err("missing tailscale on linux");
    assert!(err_linux.contains("https://tailscale.com/download/linux"), "got: {err_linux}");
    assert!(err_linux.contains("tailscale up"), "got: {err_linux}");

    let mac_env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    let err_mac = setup_tailscale(
        &mac_env,
        &TailscaleOpts { port: Some(free_port), dry_run: false, ..Default::default() },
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
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               printf '{{}}\\n'\n\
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
    let err_login = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .expect_err("NeedsLogin must fail");
    assert!(err_login.contains("NeedsLogin") && err_login.contains("sudo tailscale up"), "got: {err_login}");
    assert!(!serve_log.exists(), "must not invoke tailscale serve when logged out");
    assert!(!cfg_path.exists(), "logged-out failure must not create config.toml");

    fs::write(&state_file, r#"{"BackendState":"Stopped"}"#).unwrap();
    let err_stopped = setup_tailscale(
        &mac_env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .expect_err("Stopped must fail");
    assert!(err_stopped.contains("stopped") && err_stopped.contains("tailscale up"), "got: {err_stopped}");
    assert!(!serve_log.exists());

    fs::write(&state_file, r#"{"BackendState":"NeedsMachineAuth"}"#).unwrap();
    let err_auth = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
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
    let orig_cfg = format!("# user comment\n[ui]\nport = {cfg_port}\n");
    fs::write(&cfg_path, &orig_cfg).unwrap();
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o644)).unwrap();

    let dry_active = setup_tailscale(
        &linux_env,
        &TailscaleOpts { port: None, dry_run: true, ..Default::default() },
    )
    .expect("dry-run active");
    assert_eq!(dry_active.https_url, "https://workstation.tail99aa.ts.net");
    assert_eq!(dry_active.target_url, format!("http://127.0.0.1:{cfg_port}"));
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
    assert_eq!(ui.get("port").and_then(toml::Value::as_integer), Some(i64::from(cfg_port)));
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
    let expected_call = format!("serve --bg --https=443 http://127.0.0.1:{cfg_port}");
    assert_eq!(
        fs::read_to_string(&serve_log).unwrap().lines().collect::<Vec<_>>(),
        vec![expected_call.as_str(), expected_call.as_str()]
    );
}

#[test]
fn setup_tailscale_preserves_custom_ui_auth_env_token_and_allow_unauthenticated() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let free_port = unused_loopback_port();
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

    // Case A: Explicit user settings (custom token, custom proxy CIDR, explicit device_auth = false,
    // and other sections/comments) are preserved, while missing loopback proxy CIDR and MagicDNS
    // public_url rename are converged cleanly, and a follow-up run is a zero-diff no-op.
    let env_a = test_env(&tmp, ServicePlatform::Linux, &bin);
    let cfg_a = tmp.path().join("custom.toml");
    let custom_raw = format!(
        "# keep top comment\n\
        [models]\n\
        default = \"custom-model\"\n\n\
        [ui]\n\
        bind = \"127.0.0.1\"\n\
        port = {free_port}\n\
        auth_token = \"user-managed-secret\"\n\
        device_auth = false\n\
        public_url = \"https://old-box.tail42.ts.net\"\n\
        trusted_proxies = [\"10.0.0.0/8\", \"127.0.0.1/32\"]\n"
    );
    fs::write(&cfg_a, custom_raw).unwrap();
    let rep_a = setup_tailscale(
        &env_a,
        &TailscaleOpts { config: Some(cfg_a.clone()), ..Default::default() },
    )
    .expect("custom ui config");
    assert!(rep_a.config_updated);
    assert!(!rep_a.auth_token_generated);
    assert_eq!(rep_a.updated_keys, vec!["ui.trusted_proxies", "ui.public_url"]);
    let converged_raw = fs::read_to_string(&cfg_a).unwrap();
    assert!(converged_raw.contains("# keep top comment"));
    assert!(converged_raw.contains("default = \"custom-model\""));
    let doc_a: toml::Value = toml::from_str(&converged_raw).unwrap();
    assert_eq!(doc_a["ui"]["auth_token"].as_str(), Some("user-managed-secret"));
    assert_eq!(doc_a["ui"]["device_auth"].as_bool(), Some(false));
    assert_eq!(doc_a["ui"]["public_url"].as_str(), Some("https://box.tail42.ts.net"));
    let proxies_a: Vec<&str> = doc_a["ui"]["trusted_proxies"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert_eq!(proxies_a, vec!["10.0.0.0/8", "127.0.0.1/32", "::1/128"]);
    assert_eq!(fs::metadata(&cfg_a).unwrap().permissions().mode() & 0o777, 0o600);

    let rep_a2 = setup_tailscale(
        &env_a,
        &TailscaleOpts { config: Some(cfg_a.clone()), ..Default::default() },
    )
    .expect("converged custom ui config re-run");
    assert!(!rep_a2.config_updated);
    assert!(rep_a2.updated_keys.is_empty());
    assert_eq!(fs::read_to_string(&cfg_a).unwrap(), converged_raw);

    // Case B: IMP_UI_TOKEN / IMP_UI_AUTH_TOKEN set in env -> populate trusted_proxies,
    // public_url, and device_auth, but do NOT write a duplicate auth_token to disk.
    let mut env_b = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_b.has_env_ui_token = true;
    let cfg_b = tmp.path().join("env_token.toml");
    let rep_b = setup_tailscale(
        &env_b,
        &TailscaleOpts { config: Some(cfg_b.clone()), port: Some(free_port), ..Default::default() },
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
    fs::write(&cfg_c, format!("[ui]\nport = {free_port}\nallow_unauthenticated = true\n")).unwrap();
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
    let mac_port = unused_loopback_port();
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
        &InitOpts { port: Some(mac_port), ..Default::default() },
    )
    .expect("macos init");
    assert_eq!(init_rep.config_path, app_support_cfg);
    assert!(app_support_cfg.is_file());
    assert!(!home.join(".config/impromptu/config.toml").exists());

    // `setup_tailscale` reads `mac_port` from and hardens that exact same path.
    let ts_rep = setup_tailscale(&env, &TailscaleOpts::default()).expect("macos tailscale");
    assert_eq!(ts_rep.config_path, app_support_cfg);
    assert_eq!(ts_rep.target_url, format!("http://127.0.0.1:{mac_port}"));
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
    let free_port = unused_loopback_port();
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"box.tail1.ts.net.\"}}'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
           printf '{}\\n'\n\
           exit 0\n\
         fi\n\
         echo 'Access denied: serve config denied' >&2\n\
         exit 1\n",
    );
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let err = setup_tailscale(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .expect_err("denied serve");
    assert!(err.contains("--operator="), "expected operator hint, got: {err}");
}

#[test]
fn setup_service_and_tailscale_inherit_configured_port_and_reject_bad_toml() {
    let tmp = TempDir::new().expect("tempdir");
    let imp = fake_imp(&tmp);
    let bin = tmp.path().join("bin");
    let ts_log = tmp.path().join("ts.log");
    let free_port = unused_loopback_port();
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

    // Valid `[ui] port` is inherited by both setup_service and setup_tailscale.
    let cfg_body = format!("[ui]\nport = {free_port}\n");
    fs::write(&cfg, &cfg_body).unwrap();
    let svc = setup_service(
        &env,
        &ServiceOpts { imp_bin: Some(imp), ..Default::default() },
    )
    .expect("service inherits configured port");
    assert_eq!(svc.listen_url, format!("http://127.0.0.1:{free_port}"));
    assert_eq!(fs::read_to_string(&cfg).unwrap(), cfg_body);

    let ts = setup_tailscale(&env, &TailscaleOpts::default())
        .expect("tailscale inherits configured port");
    assert_eq!(ts.target_url, format!("http://127.0.0.1:{free_port}"));
    assert_eq!(ts.https_url, "https://box.tail01.ts.net");
    let calls = fs::read_to_string(&ts_log).unwrap();
    assert!(
        calls.contains(&format!("serve --bg --https=443 http://127.0.0.1:{free_port}")),
        "{calls}"
    );
}

#[test]
fn imp_binary_setup_e2e_preserves_builtin_plugin_discovery() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let stub_bin = tmp.path().join("stub_bin");
    let e2e_port = unused_loopback_port();
    let e2e_port_s = e2e_port.to_string();
    fs::create_dir_all(&home).unwrap();
    write_exec(
        &stub_bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ]; then\n\
               printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"mini.example.ts.net.\"}}}}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               printf '{{}}\\n'\n\
               exit 0\n\
             fi\n\
             [ \"$1\" = \"serve\" ] && [ \"$2\" = \"--bg\" ] && [ \"$3\" = \"--https=443\" ] && [ \"$4\" = \"http://127.0.0.1:{e2e_port}\" ]\n"
        ),
    );
    let imp = common::find_imp_binary();

    let out_init = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .args(["up", "--init-only", "--port", &e2e_port_s, "--json"])
        .output()
        .expect("run imp setup init");
    assert!(out_init.status.success(), "stderr: {}", String::from_utf8_lossy(&out_init.stderr));
    let init_json: Value = serde_json::from_slice(&out_init.stdout).expect("init json");
    assert_eq!(init_json["config_created"], true);
    assert_eq!(init_json["port"], e2e_port);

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

    // `imp setup tailscale` inherits `e2e_port`, hardens `[ui]` in config.toml (0600) with
    // auth_token + device_auth + public_url + trusted_proxies, and never prints the secret.
    let out_ts = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .env("IMP_TAILSCALE_APP", tmp.path().join("no-tailscale.app"))
        .env("IMP_TAILSCALE_BIN_DIRS", "")
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["up", "--tailscale", "--init-only"])
        .output()
        .expect("run imp setup tailscale");
    assert!(out_ts.status.success(), "stderr: {}", String::from_utf8_lossy(&out_ts.stderr));
    let ts_stdout = String::from_utf8_lossy(&out_ts.stdout);
    let ts_stderr = String::from_utf8_lossy(&out_ts.stderr);
    assert!(ts_stdout.contains("https://mini.example.ts.net"), "stdout: {ts_stdout}");
    assert!(ts_stdout.contains(&format!("http://127.0.0.1:{e2e_port}")), "stdout: {ts_stdout}");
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
        .env("IMP_TAILSCALE_APP", tmp.path().join("no-tailscale.app"))
        .env("IMP_TAILSCALE_BIN_DIRS", "")
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["up", "--tailscale", "--init-only", "--json"])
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
        .env("IMP_TAILSCALE_APP", tmp.path().join("no-tailscale.app"))
        .env("IMP_TAILSCALE_BIN_DIRS", "")
        .env("IMP_UI_TOKEN", env_tok)
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args([
            "up",
            "--tailscale",
            "--init-only",
            "--config",
            env_cfg.to_str().unwrap(),
            "--port",
            &e2e_port_s,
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

#[test]
fn setup_tailscale_preflight_diagnostics_and_loopback_bind_guard() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let free_port = unused_loopback_port();
    fs::create_dir_all(&bin).unwrap();

    // 1. macOS Tailscale.app detected when `tailscale` is absent from PATH.
    let mac_env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    fs::create_dir_all(&mac_env.macos_tailscale_app).unwrap();
    let err_app = setup_tailscale(
        &mac_env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .expect_err("missing cli");
    assert!(err_app.contains("Tailscale.app"), "got: {err_app}");
    assert!(err_app.contains("Enable CLI integration"), "got: {err_app}");

    // 2. Non-loopback `[ui].bind` rejected fail-closed before touching tailscale.
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let bad_bind_cfg = tmp.path().join("bad_bind.toml");
    fs::write(&bad_bind_cfg, format!("[ui]\nbind = \"0.0.0.0\"\nport = {free_port}\n")).unwrap();
    let err_bind = setup_tailscale(
        &env,
        &TailscaleOpts { config: Some(bad_bind_cfg), ..Default::default() },
    )
    .expect_err("non-loopback bind must fail");
    assert!(err_bind.contains("non-loopback"), "got: {err_bind}");
    // Wildcard `[ui].bind = "0.0.0.0"` with explicit `device_auth = true` is allowed
    // (targets loopback for Tailscale Serve), while specific LAN IP is still rejected.
    let ok_wild_cfg = tmp.path().join("ok_wild.toml");
    fs::write(
        &ok_wild_cfg,
        format!("[ui]\nbind = \"0.0.0.0\"\nport = {free_port}\ndevice_auth = true\n"),
    )
    .unwrap();
    let dry_wild = setup_tailscale(
        &env,
        &TailscaleOpts { config: Some(ok_wild_cfg), dry_run: true, ..Default::default() },
    )
    .expect("device-auth-gated wildcard bind allowed for tailscale serve");
    assert_eq!(dry_wild.target_url, format!("http://127.0.0.1:{free_port}"));
    let lan_bind_cfg = tmp.path().join("lan_bind.toml");
    fs::write(
        &lan_bind_cfg,
        format!("[ui]\nbind = \"192.168.1.42\"\nport = {free_port}\ndevice_auth = true\n"),
    )
    .unwrap();
    let err_lan = setup_tailscale(
        &env,
        &TailscaleOpts { config: Some(lan_bind_cfg), ..Default::default() },
    )
    .expect_err("specific non-loopback LAN bind must fail");
    assert!(err_lan.contains("non-loopback"), "got: {err_lan}");

    // 3. Detailed §5 states via stubbed `tailscale` (daemon stopped, AuthURL, expired key,
    //    Tailnet Lock unsigned, MagicDNS disabled, CertDomains disabled).
    let state_file = tmp.path().join("ts_diag.json");
    let lock_file = tmp.path().join("ts_lock.json");
    let status_rc = tmp.path().join("ts_status.rc");
    fs::write(&status_rc, "0").unwrap();
    fs::write(&lock_file, "{}").unwrap();
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ]; then\n\
               rc=\"$(/bin/cat '{rc}')\"\n\
               if [ \"$rc\" != \"0\" ]; then\n\
                 echo 'failed to connect to local tailscaled' >&2\n\
                 exit \"$rc\"\n\
               fi\n\
               /bin/cat '{state}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"lock\" ] && [ \"$2\" = \"status\" ]; then\n\
               /bin/cat '{lock}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               printf '{{}}\\n'\n\
               exit 0\n\
             fi\n\
             exit 0\n",
            rc = status_rc.display(),
            state = state_file.display(),
            lock = lock_file.display(),
        ),
    );
    let opts = TailscaleOpts { port: Some(free_port), ..Default::default() };

    // Daemon stopped.
    fs::write(&status_rc, "1").unwrap();
    let err_daemon = setup_tailscale(&env, &opts).expect_err("daemon stopped");
    assert!(err_daemon.contains("systemctl status tailscaled"), "got: {err_daemon}");
    fs::write(&status_rc, "0").unwrap();

    // Logged out with AuthURL surfaced.
    fs::write(
        &state_file,
        r#"{"BackendState":"NeedsLogin","AuthURL":"https://login.tailscale.com/a/abc123"}"#,
    )
    .unwrap();
    let err_auth_url = setup_tailscale(&env, &opts).expect_err("needs login");
    assert!(
        err_auth_url.contains("https://login.tailscale.com/a/abc123"),
        "expected AuthURL, got: {err_auth_url}"
    );

    // Expired node key.
    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","KeyExpiry":"2020-01-01T00:00:00Z"}}"#,
    )
    .unwrap();
    let err_exp = setup_tailscale(&env, &opts).expect_err("expired key");
    assert!(err_exp.contains("expired"), "got: {err_exp}");

    // Non-ASCII UTF-8 and malformed offset KeyExpiry must never panic or falsely mark expired.
    fs::write(
        &state_file,
        "{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"box.tail.ts.net.\",\"KeyExpiry\":\"2020-01-01T00:00:0éZ\"}}",
    )
    .unwrap();
    setup_tailscale(&env, &opts).expect("non-ASCII KeyExpiry must not panic or misclassify");

    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","KeyExpiry":"2020-01-01T00:00:00+-5:00"}}"#,
    )
    .unwrap();
    setup_tailscale(&env, &opts).expect("malformed signed-offset KeyExpiry must not misclassify");

    // Tailnet Lock unsigned key (via `tailscale lock status --json`).
    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net.","PublicKey":"nodekey:deadbeef"}}"#,
    )
    .unwrap();
    fs::write(
        &lock_file,
        r#"{"Enabled":true,"NodeKey":"nodekey:deadbeef","NodeKeySigned":false}"#,
    )
    .unwrap();
    let err_lock = setup_tailscale(&env, &opts).expect_err("unsigned lock");
    assert!(
        err_lock.contains("tailscale lock sign nodekey:deadbeef"),
        "got: {err_lock}"
    );
    fs::write(&lock_file, r#"{"Enabled":false}"#).unwrap();

    // MagicDNS disabled.
    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net."},"CurrentTailnet":{"MagicDNSEnabled":false}}"#,
    )
    .unwrap();
    let err_dns = setup_tailscale(&env, &opts).expect_err("magicdns off");
    assert!(err_dns.contains("admin/dns"), "got: {err_dns}");

    // HTTPS Certificates disabled (empty CertDomains AND explicit JSON null CertDomains).
    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net."},"CurrentTailnet":{"MagicDNSEnabled":true},"CertDomains":[]}"#,
    )
    .unwrap();
    let err_cert = setup_tailscale(&env, &opts).expect_err("certs disabled");
    assert!(err_cert.contains("HTTPS Certificates") && err_cert.contains("admin/dns"), "got: {err_cert}");

    fs::write(
        &state_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail.ts.net."},"CurrentTailnet":{"MagicDNSEnabled":true},"CertDomains":null}"#,
    )
    .unwrap();
    let err_cert_null = setup_tailscale(&env, &opts).expect_err("CertDomains: null must fail closed");
    assert!(
        err_cert_null.contains("HTTPS Certificates") && err_cert_null.contains("admin/dns"),
        "got: {err_cert_null}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_tailscale_refuses_foreign_port_funnel_and_serve_conflict_and_preserves_base_path() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let serve_state = tmp.path().join("serve.json");
    let serve_calls = tmp.path().join("serve_calls.log");
    let free_port = unused_loopback_port();
    fs::write(&serve_state, "{}").unwrap();
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ]; then\n\
               printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"studio.tail1.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"example.com\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"studio.tail1.ts.net\"]}}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               /bin/cat '{serve}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"lock\" ]; then\n\
               printf '{{\"Enabled\":false}}\\n'\n\
               exit 0\n\
             fi\n\
             printf '%s\\n' \"$*\" >> '{calls}'\n\
             exit 0\n",
            serve = serve_state.display(),
            calls = serve_calls.display(),
        ),
    );
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);

    // 1. Foreign service bound on 127.0.0.1:<port> aborts BEFORE running `tailscale serve`.
    let foreign_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let foreign_port = foreign_listener.local_addr().unwrap().port();
    let foreign_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = foreign_listener.accept().await {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 20\r\n\r\n{\"service\":\"other!!\"}")
                .await;
        }
    });
    let err_foreign = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(foreign_port), ..Default::default() },
    )
    .await
    .expect_err("foreign local service must abort");
    foreign_task.await.unwrap();
    assert!(err_foreign.contains("non-Impromptu"), "got: {err_foreign}");
    assert!(!serve_calls.exists(), "must not run tailscale serve on foreign port");

    // 2. Active AllowFunnel on :443 fails closed.
    fs::write(
        &serve_state,
        r#"{"AllowFunnel":{"studio.tail1.ts.net:443":true}}"#,
    )
    .unwrap();
    let err_funnel = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .await
    .expect_err("AllowFunnel must fail closed");
    assert!(
        err_funnel.contains("tailscale funnel --https=443 off"),
        "got: {err_funnel}"
    );
    assert!(!serve_calls.exists());

    // 3. Different upstream on :443 refuses without `--force`, succeeds on `--https-port 8443`,
    //    and succeeds on `:443` with `--force`.
    fs::write(
        &serve_state,
        r#"{
          "TCP": {"443": {"HTTPS": true}},
          "Web": {"studio.tail1.ts.net:443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:9999"}}}}
        }"#,
    )
    .unwrap();
    let err_conflict = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .await
    .expect_err("serve conflict must fail without --force");
    assert!(
        err_conflict.contains("http://127.0.0.1:9999") && err_conflict.contains("--https-port 8443"),
        "got: {err_conflict}"
    );
    assert!(!serve_calls.exists());

    let alt = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), https_port: 8443, ..Default::default() },
    )
    .await
    .expect("alternate https port 8443");
    assert_eq!(alt.https_url, "https://studio.tail1.ts.net:8443");
    assert_eq!(alt.command, format!("tailscale serve --bg --https=8443 http://127.0.0.1:{free_port}"));

    let forced = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), force: true, ..Default::default() },
    )
    .await
    .expect("forced override");
    assert_eq!(forced.command, format!("tailscale serve --bg --https=443 http://127.0.0.1:{free_port}"));

    // 4. Same target already mapped on current host in background: succeeds idempotently.
    fs::write(&serve_calls, "").unwrap();
    fs::write(
        &serve_state,
        format!(
            r#"{{
              "TCP": {{"443": {{"HTTPS": true}}}},
              "Web": {{"studio.tail1.ts.net:443": {{"Handlers": {{"/": {{"Proxy": "http://127.0.0.1:{free_port}"}}}}}}}}
            }}"#
        ),
    )
    .unwrap();
    let idem = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .await
    .expect("idempotent serve");
    assert!(idem.already_configured);
    assert!(fs::read_to_string(&serve_calls).unwrap().trim().is_empty());

    // 4b. MagicDNS rename (stale host in Web) must NOT short-circuit as already_configured.
    fs::write(&serve_calls, "").unwrap();
    fs::write(
        &serve_state,
        format!(
            r#"{{
              "TCP": {{"443": {{"HTTPS": true}}}},
              "Web": {{"old-studio.tail1.ts.net:443": {{"Handlers": {{"/": {{"Proxy": "http://127.0.0.1:{free_port}"}}}}}}}}
            }}"#
        ),
    )
    .unwrap();
    let renamed = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .await
    .expect("renamed host re-applies serve");
    assert!(!renamed.already_configured, "stale host must re-run tailscale serve");
    assert!(
        fs::read_to_string(&serve_calls)
            .unwrap()
            .contains(&format!("serve --bg --https=443 http://127.0.0.1:{free_port}")),
        "expected tailscale serve --bg after MagicDNS rename"
    );

    // 4c. Foreground-only Serve entry must NOT skip installing a persistent `--bg` mapping.
    fs::write(&serve_calls, "").unwrap();
    fs::write(
        &serve_state,
        format!(
            r#"{{
              "Foreground": {{
                "fg1": {{
                  "TCP": {{"443": {{"HTTPS": true}}}},
                  "Web": {{"studio.tail1.ts.net:443": {{"Handlers": {{"/": {{"Proxy": "http://127.0.0.1:{free_port}"}}}}}}}}
                }}
              }}
            }}"#
        ),
    )
    .unwrap();
    let fg_only = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(free_port), ..Default::default() },
    )
    .await
    .expect("foreground-only entry installs persistent bg serve");
    assert!(!fg_only.already_configured, "foreground entry must not count as bg configured");
    assert!(
        fs::read_to_string(&serve_calls)
            .unwrap()
            .contains(&format!("serve --bg --https=443 http://127.0.0.1:{free_port}")),
        "expected tailscale serve --bg when only Foreground matched"
    );

    // 5. `[ui].base_path = "/imp"` uses `--set-path=/imp` on enable AND `--set-path=/imp off` on --off,
    //    preserving sibling handlers on `:443`.
    let bp_cfg = tmp.path().join("subpath.toml");
    fs::write(&bp_cfg, format!("[ui]\nport = {free_port}\nbase_path = \"/imp\"\n")).unwrap();
    fs::write(
        &serve_state,
        r#"{
          "TCP": {"443": {"HTTPS": true}},
          "Web": {"studio.tail1.ts.net:443": {"Handlers": {"/other": {"Proxy": "http://127.0.0.1:5000"}}}}
        }"#,
    )
    .unwrap();
    fs::write(&serve_calls, "").unwrap();
    let sub = setup_tailscale_async(
        &env,
        &TailscaleOpts { config: Some(bp_cfg.clone()), ..Default::default() },
    )
    .await
    .expect("subpath serve");
    assert_eq!(sub.https_url, "https://studio.tail1.ts.net/imp");
    assert_eq!(
        sub.command,
        format!("tailscale serve --bg --https=443 --set-path=/imp http://127.0.0.1:{free_port}/imp")
    );

    fs::write(
        &serve_state,
        format!(
            r#"{{
              "TCP": {{"443": {{"HTTPS": true}}}},
              "Web": {{"studio.tail1.ts.net:443": {{"Handlers": {{
                "/other": {{"Proxy": "http://127.0.0.1:5000"}},
                "/imp": {{"Proxy": "http://127.0.0.1:{free_port}/imp"}}
              }}}}}}
            }}"#
        ),
    )
    .unwrap();
    fs::write(&serve_calls, "").unwrap();
    let st = setup_tailscale_status(
        &env,
        &TailscaleOpts { config: Some(bp_cfg.clone()), status: true, ..Default::default() },
    )
    .await
    .expect("status subpath");
    assert_eq!(st.state, "active");
    assert_eq!(st.https_url.as_deref(), Some("https://studio.tail1.ts.net/imp"));
    assert!(!st.public_url_drift);

    let off = setup_tailscale_off(
        &env,
        &TailscaleOpts { config: Some(bp_cfg.clone()), off: true, ..Default::default() },
    )
    .expect("off subpath");
    assert!(off.removed);
    assert!(!off.already_off);
    assert_eq!(off.command, "tailscale serve --https=443 --set-path=/imp off");
    assert_eq!(
        fs::read_to_string(&serve_calls).unwrap().trim(),
        "serve --https=443 --set-path=/imp off"
    );

    // Second `--off` when already unmapped is a clean idempotent no-op.
    fs::write(
        &serve_state,
        r#"{
          "TCP": {"443": {"HTTPS": true}},
          "Web": {"studio.tail1.ts.net:443": {"Handlers": {"/other": {"Proxy": "http://127.0.0.1:5000"}}}}
        }"#,
    )
    .unwrap();
    fs::write(&serve_calls, "").unwrap();
    let off2 = setup_tailscale_off(
        &env,
        &TailscaleOpts { config: Some(bp_cfg), off: true, ..Default::default() },
    )
    .expect("idempotent off");
    assert!(!off2.removed);
    assert!(off2.already_off);
    assert!(fs::read_to_string(&serve_calls).unwrap().trim().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_tailscale_pair_cert_readiness_gate_withholds_until_verified() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\n\
         if [ \"$1\" = \"status\" ]; then\n\
           printf '%s\\n' '{\"BackendState\":\"Running\",\"Self\":{\"DNSName\":\"studio.tail1.ts.net.\"},\"CurrentTailnet\":{\"Name\":\"example.com\",\"MagicDNSEnabled\":true},\"CertDomains\":[\"studio.tail1.ts.net\"]}'\n\
           exit 0\n\
         fi\n\
         if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
           printf '{}\\n'\n\
           exit 0\n\
         fi\n\
         exit 0\n",
    );

    // 1. When `imp ui` is NOT running, `--pair` configures Serve and withholds QR with start-service hint.
    let env_down = test_env(&tmp, ServicePlatform::Linux, &bin);
    let unused_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unused_port = unused_listener.local_addr().unwrap().port();
    drop(unused_listener);
    let rep_down = setup_tailscale_async(
        &env_down,
        &TailscaleOpts { port: Some(unused_port), pair: true, ..Default::default() },
    )
    .await
    .expect("tailscale --pair when ui down");
    assert!(!rep_down.local_ui_running);
    assert!(
        rep_down
            .pair_withheld_reason
            .as_deref()
            .is_some_and(|r| r.contains("imp up --service") && r.contains("imp pair")),
        "expected start-service hint, got: {:?}",
        rep_down.pair_withheld_reason
    );

    // 2. Start a real in-process `StoreHttpServer` with device_auth enabled.
    let auth_dir = tmp.path().join("live_auth");
    let store_path = tmp.path().join("live_state/store.db");
    fs::create_dir_all(store_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&auth_dir).unwrap();
    impromptu::register_oss_builtins();
    let store = impromptu_store::open_store_path(&store_path).expect("open store");
    let dev_store =
        impromptu_store_http::DeviceAuthStore::open(&auth_dir).expect("open device auth");
    let sh = impromptu_store_http::StoreHttpServer::from_store(store)
        .device_auth(dev_store)
        .auth_dir(&auth_dir)
        .build()
        .expect("build store_http");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let server = sh.spawn(listener).expect("spawn store_http");
    let ui_port = server.local_addr().port();

    let live_cfg = tmp.path().join("live_cfg.toml");
    fs::write(
        &live_cfg,
        format!(
            "[store]\npath = \"{}\"\n[ui]\nbind = \"127.0.0.1\"\nport = {ui_port}\ndevice_auth = true\nauth_dir = \"{}\"\n",
            store_path.display(),
            auth_dir.display()
        ),
    )
    .unwrap();

    // 2a. Broken HTTPS probe times out cleanly within bounded timeout and withholds QR.
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_listener.local_addr().unwrap().port();
    drop(dead_listener);
    let mut env_timeout = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_timeout.https_probe_url_override =
        Some(format!("http://127.0.0.1:{dead_port}/.well-known/impromptu"));
    env_timeout.https_probe_timeout = Duration::from_millis(120);
    env_timeout.https_probe_retry_delay = Duration::from_millis(20);
    let err_timeout = setup_tailscale_async(
        &env_timeout,
        &TailscaleOpts {
            config: Some(live_cfg.clone()),
            port: Some(ui_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("pending HTTPS cert must withhold QR on timeout");
    assert!(
        err_timeout.contains("Pairing QR withheld") && err_timeout.contains("tailscale cert"),
        "got: {err_timeout}"
    );

    // 2b. Healthy probe passes cert-readiness gate and unlocks `--pair` via `imp` binary E2E.
    let imp = common::find_imp_binary();
    let home = tmp.path().join("e2e_home");
    fs::create_dir_all(&home).unwrap();
    let out_pair = Command::new(&imp)
        .env("HOME", &home)
        .env("PATH", &bin)
        .env(
            "IMP_TAILSCALE_HTTPS_PROBE_URL",
            format!("http://127.0.0.1:{ui_port}/.well-known/impromptu"),
        )
        .env("IMP_TAILSCALE_APP", tmp.path().join("no-tailscale.app"))
        .env("IMP_TAILSCALE_BIN_DIRS", "")
        .env("IMP_TAILSCALE_CERT_TIMEOUT_MS", "1000")
        .args([
            "up",
            "--tailscale",
            "--init-only",
            "--config",
            live_cfg.to_str().unwrap(),
            "--port",
            &ui_port.to_string(),
            "--pair",
            "--json",
        ])
        .output()
        .expect("run imp setup tailscale --pair --json");
    assert!(
        out_pair.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_pair.stderr)
    );
    let val: Value = serde_json::from_slice(&out_pair.stdout).expect("pair json");
    assert_eq!(val["cert_ready"], true);
    assert_eq!(val["local_ui_running"], true);
    let web_url = val["pairing"]["web_pair_url"].as_str().expect("pairing web_pair_url");
    assert!(web_url.starts_with("https://studio.tail1.ts.net/pair#code="));
    assert!(!web_url.contains("?code="));

    let _ = server.shutdown().await;
}

#[test]
fn setup_service_status_and_uninstall_preserve_data_and_report_linger() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let sys_log = tmp.path().join("sys_life.log");
    let active_marker = tmp.path().join("sys.active");
    write_exec(
        &bin.join("systemctl"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$2\" in\n\
               is-active) [ -f '{act}' ] && {{ echo active; exit 0; }} || {{ echo inactive; exit 3; }} ;;\n\
               is-enabled) [ -f '{act}' ] && {{ echo enabled; exit 0; }} || {{ echo disabled; exit 1; }} ;;\n\
               enable) : > '{act}'; exit 0 ;;\n\
               disable) /bin/rm -f '{act}'; exit 0 ;;\n\
               daemon-reload|restart) exit 0 ;;\n\
               *) exit 1 ;;\n\
             esac\n",
            log = sys_log.display(),
            act = active_marker.display(),
        ),
    );
    write_exec(&bin.join("loginctl"), "#!/bin/sh\necho 'Linger=no'\nexit 0\n");

    let imp = fake_imp(&tmp);
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let svc_opts = ServiceOpts {
        port: Some(7733),
        imp_bin: Some(imp.clone()),
        ..Default::default()
    };

    // 1. Status before install: read-only, no files created, reports Linger=no hint.
    let st_before = setup_service_status(&env, &svc_opts).expect("status before install");
    assert!(!st_before.installed);
    assert!(!st_before.active);
    assert_eq!(st_before.linger_enabled, Some(false));
    assert!(st_before.hints.iter().any(|h| h.contains("enable-linger")));
    assert!(!st_before.unit_path.exists());

    // 2. Install service and populate user data (config.toml, store.db, devices.db).
    let installed = setup_service(&env, &svc_opts).expect("install service");
    let devices_db = installed.config_path.parent().unwrap().join("auth/devices.db");
    fs::create_dir_all(devices_db.parent().unwrap()).unwrap();
    fs::write(&installed.store_path, b"precious-store").unwrap();
    fs::write(&devices_db, b"precious-devices").unwrap();
    let cfg_before = fs::read_to_string(&installed.config_path).unwrap();

    let st_active = setup_service_status(&env, &svc_opts).expect("status active");
    assert!(st_active.installed);
    assert!(st_active.active);
    assert_eq!(st_active.active_state, "active");
    assert_eq!(st_active.enabled, Some(true));
    assert_eq!(st_active.configured_port, Some(7733));
    assert_eq!(st_active.configured_bin.as_deref(), Some(imp.as_path()));
    assert_eq!(st_active.linger_enabled, Some(false));

    // 3. Dry-run uninstall leaves unit intact.
    let uninst_dry = setup_service_uninstall(
        &env,
        &ServiceOpts { dry_run: true, ..svc_opts.clone() },
    )
    .expect("dry-run uninstall");
    assert!(uninst_dry.dry_run);
    assert!(uninst_dry.unit_existed);
    assert!(!uninst_dry.removed);
    assert!(installed.unit_path.is_file());

    // 4. Live uninstall stops/disables and deletes ONLY unit file; preserves config, store.db, devices.db.
    let uninst = setup_service_uninstall(&env, &svc_opts).expect("uninstall");
    assert!(uninst.removed);
    assert!(!uninst.already_uninstalled);
    assert!(!installed.unit_path.exists());
    assert_eq!(fs::read_to_string(&installed.config_path).unwrap(), cfg_before);
    assert_eq!(fs::read(&installed.store_path).unwrap(), b"precious-store");
    assert_eq!(fs::read(&devices_db).unwrap(), b"precious-devices");

    // 5. Re-running uninstall when already removed is idempotent.
    let uninst2 = setup_service_uninstall(&env, &svc_opts).expect("idempotent uninstall");
    assert!(!uninst2.removed);
    assert!(uninst2.already_uninstalled);
}

async fn spawn_one_shot_http_json_server(body: String, max_reqs: usize) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for _ in 0..max_reqs {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (port, handle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_tailscale_refuses_live_unauth_ui_and_validates_https_probe_and_null_json() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let serve_calls = tmp.path().join("serve_calls.log");
    let status_file = tmp.path().join("status.json");
    let serve_file = tmp.path().join("serve.json");
    fs::write(
        &status_file,
        r#"{
          "BackendState": "Running",
          "AuthURL": null,
          "Health": null,
          "Self": {"DNSName": "studio.tail1.ts.net.", "KeyExpiry": null, "HostName": null, "PublicKey": null},
          "CurrentTailnet": {"Name": "example.com", "MagicDNSSuffix": null, "MagicDNSEnabled": true},
          "CertDomains": ["studio.tail1.ts.net"]
        }"#,
    )
    .unwrap();
    fs::write(
        &serve_file,
        r#"{"TCP":null,"Web":null,"AllowFunnel":null,"Foreground":null}"#,
    )
    .unwrap();
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ]; then\n\
               /bin/cat '{status}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               /bin/cat '{serve}'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"lock\" ]; then\n\
               printf '{{\"Enabled\":null,\"NodeKey\":null}}\\n'\n\
               exit 0\n\
             fi\n\
             printf '%s\\n' \"$*\" >> '{calls}'\n\
             exit 0\n",
            status = status_file.display(),
            serve = serve_file.display(),
            calls = serve_calls.display(),
        ),
    );
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);

    // 1. Go `encoding/json` explicit `null` values in `tailscale status --json` and
    //    `tailscale serve status --json` parse cleanly on both `--status` and live setup.
    let free_port = unused_loopback_port();
    let st_null = setup_tailscale_status(
        &env,
        &TailscaleOpts { port: Some(free_port), status: true, ..Default::default() },
    )
    .await
    .expect("status with explicit null fields");
    assert_eq!(st_null.state, "off", "must not misclassify null Health as daemon_stopped");
    assert_eq!(st_null.dns_name.as_deref(), Some("studio.tail1.ts.net"));

    // 2. Live unauthenticated `imp ui` (`auth_modes: []`) is REFUSED BEFORE calling
    //    `tailscale serve`, both with and without `--pair`, while still hardening `config.toml` (0600).
    let unauth_body = r#"{"service":"impromptu","instance_id":"iid-unauth","base_path":"","auth_modes":[]}"#;
    let (unauth_port, unauth_srv) = spawn_one_shot_http_json_server(unauth_body.into(), 2).await;
    let unauth_cfg = tmp.path().join("unauth_live.toml");

    let err_no_pair = setup_tailscale_async(
        &env,
        &TailscaleOpts {
            config: Some(unauth_cfg.clone()),
            port: Some(unauth_port),
            pair: false,
            ..Default::default()
        },
    )
    .await
    .expect_err("unauthenticated live imp ui must refuse tailscale serve");
    assert!(
        err_no_pair.contains("without device or token authentication")
            && err_no_pair.contains("Restart imp ui"),
        "got: {err_no_pair}"
    );
    assert!(!serve_calls.exists(), "must NEVER call tailscale serve against unauth imp ui");
    assert_eq!(fs::metadata(&unauth_cfg).unwrap().permissions().mode() & 0o777, 0o600);
    let hardened = fs::read_to_string(&unauth_cfg).unwrap();
    let doc: toml::Value = toml::from_str(&hardened).unwrap();
    let tok = doc["ui"]["auth_token"].as_str().expect("hardened auth_token");
    assert!(!err_no_pair.contains(tok), "error message must never leak auth_token");

    let err_with_pair = setup_tailscale_async(
        &env,
        &TailscaleOpts {
            config: Some(unauth_cfg),
            port: Some(unauth_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("unauthenticated live imp ui with --pair must refuse before serve");
    assert!(err_with_pair.contains("without device or token authentication"), "got: {err_with_pair}");
    assert!(!serve_calls.exists(), "must NEVER call tailscale serve with --pair on unauth imp ui");
    unauth_srv.abort();

    // 3. Step-6 HTTPS cert-readiness probe rejects BOTH `instance_id` mismatch AND missing `auth_modes`.
    let local_auth_body =
        r#"{"service":"impromptu","instance_id":"iid-expected","base_path":"","auth_modes":["device_pair"]}"#;
    let (local_port, local_srv) = spawn_one_shot_http_json_server(local_auth_body.into(), 2).await;

    let (wrong_id_port, wrong_id_srv) = spawn_one_shot_http_json_server(
        r#"{"service":"impromptu","instance_id":"iid-other","base_path":"","auth_modes":["device_pair"]}"#.into(),
        8,
    )
    .await;
    let mut env_wrong_id = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_wrong_id.https_probe_url_override =
        Some(format!("http://127.0.0.1:{wrong_id_port}/.well-known/impromptu"));
    env_wrong_id.https_probe_timeout = Duration::from_millis(200);
    env_wrong_id.https_probe_retry_delay = Duration::from_millis(30);
    let err_id = setup_tailscale_async(
        &env_wrong_id,
        &TailscaleOpts {
            config: Some(tmp.path().join("id_cfg.toml")),
            port: Some(local_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("HTTPS probe instance_id mismatch must fail");
    assert!(err_id.contains("instance_id") && err_id.contains("iid-expected"), "got: {err_id}");
    wrong_id_srv.abort();

    let (no_modes_port, no_modes_srv) = spawn_one_shot_http_json_server(
        r#"{"service":"impromptu","instance_id":"iid-expected","base_path":"","auth_modes":[]}"#.into(),
        8,
    )
    .await;
    let mut env_no_modes = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_no_modes.https_probe_url_override =
        Some(format!("http://127.0.0.1:{no_modes_port}/.well-known/impromptu"));
    env_no_modes.https_probe_timeout = Duration::from_millis(200);
    env_no_modes.https_probe_retry_delay = Duration::from_millis(30);
    let err_modes = setup_tailscale_async(
        &env_no_modes,
        &TailscaleOpts {
            config: Some(tmp.path().join("modes_cfg.toml")),
            port: Some(local_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("HTTPS probe missing auth_modes must fail");
    assert!(err_modes.contains("no device/token auth enabled"), "got: {err_modes}");
    no_modes_srv.abort();
    local_srv.abort();
}

#[test]
fn setup_service_macos_status_and_uninstall_parse_plist_and_preserve_custom_auth_dir() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let launch_log = tmp.path().join("launchctl.log");
    let loaded_marker = tmp.path().join("launchd.loaded");
    write_exec(
        &bin.join("launchctl"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
               print) [ -f '{loaded}' ] && exit 0 || exit 113 ;;\n\
               bootstrap) : > '{loaded}'; exit 0 ;;\n\
               kickstart) exit 0 ;;\n\
               bootout) /bin/rm -f '{loaded}'; exit 0 ;;\n\
               *) exit 1 ;;\n\
             esac\n",
            log = launch_log.display(),
            loaded = loaded_marker.display(),
        ),
    );

    let imp = fake_imp(&tmp);
    let env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    let custom_auth_dir = tmp.path().join("custom_auth");
    let cfg_path = env
        .home
        .as_ref()
        .unwrap()
        .join("Library/Application Support/impromptu/config.toml");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        format!(
            "[ui]\nport = 7744\nauth_dir = \"{}\"\n",
            custom_auth_dir.display()
        ),
    )
    .unwrap();

    let svc_opts = ServiceOpts {
        port: Some(7744),
        imp_bin: Some(imp.clone()),
        ..Default::default()
    };
    let installed = setup_service(&env, &svc_opts).expect("install macos service");
    let st = setup_service_status(&env, &svc_opts).expect("macos status");
    assert!(st.installed);
    assert!(st.active);
    assert_eq!(st.active_state, "loaded");
    assert_eq!(st.configured_port, Some(7744));
    assert_eq!(st.configured_bin.as_deref(), Some(imp.as_path()));
    assert_eq!(st.linger_enabled, None);

    // Uninstall preserves custom `[ui].auth_dir/devices.db`.
    let uninst = setup_service_uninstall(&env, &svc_opts).expect("macos uninstall");
    assert!(uninst.removed);
    assert!(!installed.unit_path.exists());
    assert!(
        uninst.preserved_paths.contains(&custom_auth_dir.join("devices.db")),
        "expected custom auth_dir/devices.db in {:?}",
        uninst.preserved_paths
    );

    // Orphaned loaded service (`loaded && !unit_existed`) uses `launchctl bootout gui/<euid>/<label>`.
    fs::write(&loaded_marker, "").unwrap();
    fs::write(&launch_log, "").unwrap();
    let orphan = setup_service_uninstall(&env, &svc_opts).expect("orphan macos bootout");
    assert!(!orphan.unit_existed);
    assert!(!orphan.already_uninstalled);
    let expected_bootout = format!("bootout gui/{}/{LAUNCHD_LABEL}", env.euid);
    assert!(
        fs::read_to_string(&launch_log).unwrap().contains(&expected_bootout),
        "expected {expected_bootout} in {}",
        fs::read_to_string(&launch_log).unwrap()
    );
}

struct UiChildGuard(std::process::Child);

impl Drop for UiChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn spawn_live_imp_ui(
    imp: &Path,
    home: &Path,
    xdg_cfg: &Path,
    xdg_state: &Path,
    cfg_path: &Path,
    store_path: &Path,
) -> (UiChildGuard, u16) {
    use std::io::BufRead;
    let mut child = Command::new(imp)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", xdg_cfg)
        .env("XDG_STATE_HOME", xdg_state)
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--state",
            store_path.to_str().unwrap(),
            "ui",
            "--port",
            "0",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn imp ui");
    let stdout = child.stdout.take().expect("stdout");
    let port = tokio::task::spawn_blocking(move || {
        for line in std::io::BufReader::new(stdout).lines() {
            let line = line.expect("read line");
            if let Some(rest) = line.trim().strip_prefix("store-ui listening on http://") {
                let addr: std::net::SocketAddr = rest.parse().expect("addr");
                return addr.port();
            }
        }
        panic!("imp ui exited before printing listening banner");
    })
    .await
    .expect("banner join");
    (UiChildGuard(child), port)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_tailscale_handles_static_ui_host_hop_auto_bearer_and_confinement() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&xdg_cfg).unwrap();
    fs::create_dir_all(xdg_state.join("impromptu")).unwrap();

    let status_file = tmp.path().join("ts_status.json");
    let serve_file = tmp.path().join("ts_serve.json");
    let serve_calls = tmp.path().join("serve_calls.log");
    fs::write(
        &status_file,
        r#"{
          "BackendState": "Running",
          "Self": {"DNSName": "studio.tail1.ts.net."},
          "CurrentTailnet": {"Name": "example.com", "MagicDNSEnabled": true},
          "CertDomains": ["studio.tail1.ts.net"]
        }"#,
    )
    .unwrap();
    fs::write(&serve_file, r#"{}"#).unwrap();
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"status\" ]; then /bin/cat '{status}'; exit 0; fi\n\
             if [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then /bin/cat '{serve}'; exit 0; fi\n\
             if [ \"$1\" = \"lock\" ]; then printf '{{\"Enabled\":false}}\\n'; exit 0; fi\n\
             printf '%s\\n' \"$*\" >> '{calls}'\n\
             exit 0\n",
            status = status_file.display(),
            serve = serve_file.display(),
            calls = serve_calls.display(),
        ),
    );

    let imp = common::find_imp_binary();
    let store_path = xdg_state.join("impromptu/store.db");

    // 1. Unconfined / external / protocol-relative proxied store URLs are refused fail-closed.
    for bad_url in [
        "https://evil.example/stores/default",
        "//evil.example/stores/default",
        "/other/stores/default",
        "/stores/default?x=1",
    ] {
        let body = format!(
            r#"{{"service":"impromptu","role":"ui","base_path":"","stores":[{{"id":"default","url":"{bad_url}","proxied":true}}]}}"#
        );
        let (port, srv) = spawn_one_shot_http_json_server(body, 2).await;
        let env = test_env(&tmp, ServicePlatform::Linux, &bin);
        let cfg = tmp.path().join("bad_hop.toml");
        let err = setup_tailscale_async(
            &env,
            &TailscaleOpts {
                config: Some(cfg),
                port: Some(port),
                ..Default::default()
            },
        )
        .await
        .expect_err("unconfined proxied store URL must fail closed");
        assert!(err.contains("without device or token authentication"), "{bad_url}: {err}");
        assert!(!serve_calls.exists(), "must not call tailscale serve for {bad_url}");
        srv.abort();
    }

    // 2. Live unauthenticated colocated `imp ui` (auto_bearer advertises bearer_token, returns 200
    //    on /api/auth/status) MUST be refused before running `tailscale serve`.
    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let auth_dir = xdg_cfg.join("impromptu/auth");
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nauth_dir = \"{}\"\n",
            store_path.display(),
            auth_dir.display(),
        ),
    )
    .unwrap();
    let (unauth_ui, unauth_port) =
        spawn_live_imp_ui(&imp, &home, &xdg_cfg, &xdg_state, &cfg_path, &store_path).await;
    let env = test_env(&tmp, ServicePlatform::Linux, &bin);
    let err = setup_tailscale_async(
        &env,
        &TailscaleOpts {
            config: Some(cfg_path.clone()),
            port: Some(unauth_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect_err("unauthenticated auto_bearer colocated imp ui must be refused");
    assert!(err.contains("without device or token authentication"), "got: {err}");
    assert!(!serve_calls.exists(), "must never expose auto_bearer imp ui");
    drop(unauth_ui);

    // 3. Restart `imp ui` with the hardened config (device_auth + auth_token): single-hop
    //    `role: "ui"` discovery + 401 `/api/auth/status` succeeds and passes cert-readiness!
    let (_auth_ui, auth_port) =
        spawn_live_imp_ui(&imp, &home, &xdg_cfg, &xdg_state, &cfg_path, &store_path).await;
    let mut env_ok = test_env(&tmp, ServicePlatform::Linux, &bin);
    env_ok.https_probe_url_override =
        Some(format!("http://127.0.0.1:{auth_port}/.well-known/impromptu"));
    env_ok.https_probe_timeout = Duration::from_secs(5);
    let rep = setup_tailscale_async(
        &env_ok,
        &TailscaleOpts {
            config: Some(cfg_path.clone()),
            port: Some(auth_port),
            pair: true,
            ..Default::default()
        },
    )
    .await
    .expect("hardened colocated imp ui must pass setup_tailscale_async");
    assert!(rep.local_ui_running);
    assert_eq!(rep.cert_ready, Some(true));
    assert!(serve_calls.exists());

    // 4. Bare `imp setup --non-interactive --json` against the hardened live `imp ui` mints a
    //    unified `/pair#code=` pairing offer with zero restart required.
    let setup_out = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--port", &auth_port.to_string(), "--non-interactive", "--json"])
        .output()
        .expect("run bare imp setup --json");
    assert!(
        setup_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&setup_out.stderr)
    );
    let val: Value = serde_json::from_slice(&setup_out.stdout).expect("wizard json");
    assert_eq!(val["loopback_only"], false);
    assert_eq!(val["selected_mode"], "configured");
    assert_eq!(val["server_running"], true);
    assert_eq!(val["restart_required"], false);
    let web_url = val["pairing"]["web_pair_url"].as_str().expect("web_pair_url");
    assert!(web_url.starts_with("https://studio.tail1.ts.net/pair#code="));
    assert!(!web_url.contains("?code="));
}

#[test]
fn bare_imp_setup_non_interactive_guards_loopback_dry_run_and_lan_opt_in() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let bin = tmp.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&xdg_cfg).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    write_exec(
        &bin.join("ip"),
        "#!/bin/sh\n\
         printf '2: wlan0 inet 192.168.1.42/24 scope global wlan0\\n'\n\
         printf '3: tailscale0 inet 100.64.1.9/32 scope global tailscale0\\n'\n",
    );
    write_exec(
        &bin.join("ifconfig"),
        "#!/bin/sh\n\
         printf 'en0: flags=8863<UP>\\n\\tinet 192.168.1.42 netmask 0xffffff00\\n'\n\
         printf 'utun4: flags=8051<UP>\\n\\tinet 100.64.1.9 netmask 0xffffffff\\n'\n",
    );

    let imp = common::find_imp_binary();
    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let port = unused_loopback_port().to_string();

    // 1. Invalid cleartext Tailscale --url fails before creating config.toml.
    let bad = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--port", &port, "--url", "http://100.64.1.9:7700", "--non-interactive"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(!cfg_path.exists(), "invalid --url must not create config.toml");

    // 2. --dry-run reports planned LAN convergence without creating config.toml, adopting the
    //    explicit LAN HTTP port when --port is omitted (while keeping https:// on default 7700).
    let lan_url = format!("http://192.168.1.42:{port}");
    let dry = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--url", &lan_url, "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(dry.status.success(), "stderr: {}", String::from_utf8_lossy(&dry.stderr));
    assert!(!cfg_path.exists(), "--dry-run must not create config.toml");
    let dry_val: Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_val["dry_run"], true);
    assert_eq!(dry_val["selected_mode"], "lan_http");
    assert_eq!(dry_val["port"].as_u64(), Some(port.parse::<u64>().unwrap()));
    assert!(dry_val["pairing"].is_null());

    let dry_https = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--url", "https://imp.example.com:8443", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(dry_https.status.success(), "stderr: {}", String::from_utf8_lossy(&dry_https.stderr));
    let dry_https_val: Value = serde_json::from_slice(&dry_https.stdout).unwrap();
    assert_eq!(dry_https_val["port"].as_u64(), Some(7700));

    // 3. Fresh non-interactive run without --url stays loopback-only and never exposes LAN.
    let fresh = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--port", &port, "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert!(fresh.status.success(), "stderr: {}", String::from_utf8_lossy(&fresh.stderr));
    let fresh_val: Value = serde_json::from_slice(&fresh.stdout).unwrap();
    assert_eq!(fresh_val["loopback_only"], true);
    assert!(fresh_val["pairing"].is_null());
    assert!(fresh_val["pair_withheld_reason"].as_str().unwrap().contains("loopback-only"));
    assert_eq!(fresh_val["candidates"].as_array().unwrap().len(), 2);
    let fresh_cfg = fs::read_to_string(&cfg_path).unwrap();
    assert!(fresh_cfg.contains("bind = \"127.0.0.1\""));
    assert!(!fresh_cfg.contains("allow_remote"));

    // 4. Explicit --url http://192.168.1.42:<lan_port> (without --port) converges 0600 config
    //    including [ui].port while preserving comments/keys (empty PATH avoids dialing stubbed IP).
    let lan_port = unused_loopback_port();
    let lan_url2 = format!("http://192.168.1.42:{lan_port}");
    let empty_bin = tmp.path().join("empty_bin");
    fs::create_dir_all(&empty_bin).unwrap();
    fs::write(&cfg_path, format!("{fresh_cfg}\n# keep-my-comment\n[custom]\nflag = true\n")).unwrap();
    let lan = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &empty_bin)
        .env("IMP_SECRET_BACKEND", "vault")
        .args(["up", "--setup", "--url", &lan_url2, "--non-interactive", "--json"])
        .output()
        .unwrap();
    assert!(lan.status.success(), "stderr: {}", String::from_utf8_lossy(&lan.stderr));
    let lan_val: Value = serde_json::from_slice(&lan.stdout).unwrap();
    assert_eq!(lan_val["selected_mode"], "lan_http");
    assert_eq!(lan_val["port"].as_u64(), Some(u64::from(lan_port)));
    assert_eq!(lan_val["device_auth_enabled"], true);
    assert_eq!(lan_val["auth_token_generated"], true);
    assert_eq!(lan_val["server_running"], false);
    assert!(lan_val["pairing"].is_null());
    assert_eq!(fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777, 0o600);
    let updated = fs::read_to_string(&cfg_path).unwrap();
    assert!(updated.contains("# keep-my-comment"));
    let doc: toml::Value = toml::from_str(&updated).unwrap();
    assert_eq!(doc["custom"]["flag"].as_bool(), Some(true));
    assert_eq!(doc["ui"]["bind"].as_str(), Some("192.168.1.42"));
    assert_eq!(doc["ui"]["port"].as_integer(), Some(i64::from(lan_port)));
    assert_eq!(doc["ui"]["allow_remote"].as_bool(), Some(true));
    assert_eq!(doc["ui"]["device_auth"].as_bool(), Some(true));
    assert_eq!(doc["ui"]["public_url"].as_str(), Some(lan_url2.as_str()));
    let tok = doc["ui"]["auth_token"].as_str().expect("generated auth_token");
    assert!(!String::from_utf8_lossy(&lan.stdout).contains(tok), "stdout must not leak auth_token");
}

#[test]
fn serve_roles_service_dry_run_up_flags_and_down_stop_uninstall_preserve_data() {
    use clap::CommandFactory;
    use impromptu::cli::setup::{
        setup_service_for_role, setup_service_stop_for_role, ServiceRole,
    };
    use impromptu::{is_headless, DownArgs, OutputFormat};

    // Full clap graph sanity check (no `--version` or `ui --state` collisions).
    AgentCli::command().debug_assert();
    assert!(is_headless(&EngineCommand::Down(DownArgs::default()), OutputFormat::Text));
    assert!(is_headless(&EngineCommand::Upgrade(Box::default()), OutputFormat::Text));

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("cfg");
    let xdg_state = tmp.path().join("state");
    let stub_bin = tmp.path().join("stubs");
    let sys_log = tmp.path().join("systemctl.log");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&xdg_cfg).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    fs::create_dir_all(&stub_bin).unwrap();

    write_exec(
        &stub_bin.join("systemctl"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$2\" = \"is-active\" ]; then echo active; exit 0; fi\nexit 0\n",
            sys_log.display()
        ),
    );
    write_exec(
        &stub_bin.join("launchctl"),
        &format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n",
            sys_log.display()
        ),
    );

    let imp_bin = common::find_imp_binary();
    let mk = || {
        let mut cmd = Command::new(&imp_bin);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("PATH", &stub_bin)
            .env("NO_COLOR", "1")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_AGENT")
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        cmd
    };

    // `imp state {seed,mirror,migrate,backup,scope}` all resolve, and `scope create` runs.
    for sub in ["seed", "mirror", "migrate", "backup", "scope"] {
        let out = mk().args(["state", sub, "--help"]).output().unwrap();
        assert!(out.status.success(), "state {sub} --help failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let scope_db = tmp.path().join("scope.db");
    let sc = mk()
        .args(["--agent", "--state", scope_db.to_str().unwrap(), "state", "scope", "create", "demo"])
        .output()
        .unwrap();
    assert!(sc.status.success(), "state scope create failed: {}", String::from_utf8_lossy(&sc.stderr));

    // `imp {state,ui,agent} --service --dry-run --json`
    let st_dry = mk()
        .args(["state", "--http", "127.0.0.1:7710", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(st_dry.status.success(), "{}", String::from_utf8_lossy(&st_dry.stderr));
    let st_v: Value = serde_json::from_slice(&st_dry.stdout).unwrap();
    assert_eq!(st_v["dry_run"], true);
    assert!(st_v["service_name"].as_str().unwrap().contains("state"));
    let assert_top_level_unit = |v: &Value, role: &str| {
        let unit = v["unit_content"].as_str().unwrap();
        if v["manager"] == "launchd" {
            assert!(unit.contains(&format!("<string>{role}</string>")), "{unit}");
            assert!(!unit.contains("<string>serve</string>"), "{unit}");
        } else {
            assert!(unit.contains(&format!(" {role} --config ")), "{unit}");
            assert!(!unit.contains(&format!("serve {role}")), "{unit}");
            assert!(unit.contains(&format!("Managed by `imp {role} --service`")), "{unit}");
        }
    };
    let st_unit = st_v["unit_content"].as_str().unwrap();
    assert!(st_unit.contains("127.0.0.1:7710"));
    assert_top_level_unit(&st_v, "state");
    assert!(!Path::new(st_v["unit_path"].as_str().unwrap()).exists());

    let ui_emb = mk()
        .args(["ui", "--state", scope_db.to_str().unwrap(), "--port", "7711", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(ui_emb.status.success(), "{}", String::from_utf8_lossy(&ui_emb.stderr));
    let ui_emb_v: Value = serde_json::from_slice(&ui_emb.stdout).unwrap();
    assert!(ui_emb_v["service_name"].as_str().unwrap().contains("ui"));
    let ui_emb_unit = ui_emb_v["unit_content"].as_str().unwrap();
    assert!(ui_emb_unit.contains("7711"));
    assert_top_level_unit(&ui_emb_v, "ui");

    let ui_static = mk()
        .args([
            "ui",
            "--listen",
            "127.0.0.1:7712",
            "--endpoint",
            "primary=http://127.0.0.1:7710",
            "--service",
            "--dry-run",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(ui_static.status.success(), "{}", String::from_utf8_lossy(&ui_static.stderr));
    let ui_static_v: Value = serde_json::from_slice(&ui_static.stdout).unwrap();
    assert!(ui_static_v["unit_content"].as_str().unwrap().contains("--endpoint"));
    assert!(ui_static_v["unit_content"].as_str().unwrap().contains("primary=http://127.0.0.1:7710"));

    // Reject mixing `--state <PATH>` + `--endpoint <ID=URL>` and raw `--auth-token` in service unit.
    let ui_mix = mk()
        .args(["ui", "--state", scope_db.to_str().unwrap(), "--endpoint", "p=http://127.0.0.1:7710", "--service", "--dry-run"])
        .output()
        .unwrap();
    assert!(!ui_mix.status.success());
    let ui_tok = mk()
        .args(["ui", "--port", "7711", "--auth-token", "raw-secret", "--service", "--dry-run"])
        .output()
        .unwrap();
    assert!(!ui_tok.status.success());

    let ag_dry = mk()
        .args(["agent", "--state-url", "http://127.0.0.1:7710", "--name", "lead", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(ag_dry.status.success(), "{}", String::from_utf8_lossy(&ag_dry.stderr));
    let ag_v: Value = serde_json::from_slice(&ag_dry.stdout).unwrap();
    assert!(ag_v["service_name"].as_str().unwrap().contains("agent"));
    let ag_unit = ag_v["unit_content"].as_str().unwrap();
    assert!(ag_unit.contains("http://127.0.0.1:7710"));
    assert_top_level_unit(&ag_v, "agent");
    assert!(!mk().args(["agent", "--state-url", "http://127.0.0.1:7710", "--once", "--service", "--dry-run"]).output().unwrap().status.success());

    // Hidden 1-release `imp serve {state,ui,agent}` compat shim delegates to identical handlers.
    for (shim_args, expected_unit) in [
        (&["serve", "state", "--http", "127.0.0.1:7710", "--service", "--dry-run", "--json"][..], st_unit),
        (&["serve", "ui", "--state", scope_db.to_str().unwrap(), "--port", "7711", "--service", "--dry-run", "--json"][..], ui_emb_unit),
        (&["serve", "agent", "--state-url", "http://127.0.0.1:7710", "--name", "lead", "--service", "--dry-run", "--json"][..], ag_unit),
    ] {
        let out = mk().args(shim_args).output().unwrap();
        assert!(out.status.success(), "{shim_args:?}: {}", String::from_utf8_lossy(&out.stderr));
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(v["unit_content"].as_str().unwrap(), expected_unit, "{shim_args:?}");
    }

    // `imp up` flags: `--service`, `--setup --non-interactive`, `--pair`, `--tailscale` parse, `--port 0` rejected.
    let up_svc_dry = mk()
        .args(["up", "--service", "--port", "7713", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(up_svc_dry.status.success(), "{}", String::from_utf8_lossy(&up_svc_dry.stderr));
    let up_pair_dry = mk().args(["up", "--pair", "--dry-run", "--json"]).output().unwrap();
    assert!(up_pair_dry.status.success(), "{}", String::from_utf8_lossy(&up_pair_dry.stderr));
    let up_setup_dry = mk()
        .args(["up", "--setup", "--non-interactive", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(up_setup_dry.status.success(), "{}", String::from_utf8_lossy(&up_setup_dry.stderr));
    assert!(!mk().args(["up", "--service", "--port", "0", "--dry-run"]).output().unwrap().status.success());
    assert!(AgentCli::try_parse_from(["imp", "up", "--service", "--tailscale", "--https-port", "8443", "--pair", "--non-interactive"]).is_ok());

    // Install triad + standalone state service via stubbed service manager, plus user data files.
    let up_inst = mk().args(["up", "--service", "--port", "7713", "--json"]).output().unwrap();
    assert!(up_inst.status.success(), "{}", String::from_utf8_lossy(&up_inst.stderr));
    let triad_unit = PathBuf::from(serde_json::from_slice::<Value>(&up_inst.stdout).unwrap()["unit_path"].as_str().unwrap());
    let st_inst = mk()
        .args(["state", "--http", "127.0.0.1:7710", "--service", "--json"])
        .output()
        .unwrap();
    assert!(st_inst.status.success(), "{}", String::from_utf8_lossy(&st_inst.stderr));
    let state_unit = PathBuf::from(serde_json::from_slice::<Value>(&st_inst.stdout).unwrap()["unit_path"].as_str().unwrap());
    let store_db = xdg_state.join("impromptu/store.db");
    let cfg_toml = xdg_cfg.join("impromptu/config.toml");
    let dev_db = xdg_cfg.join("impromptu/auth/devices.db");
    fs::create_dir_all(dev_db.parent().unwrap()).unwrap();
    fs::write(&store_db, b"keep-store").unwrap();
    fs::write(&dev_db, b"keep-devices").unwrap();

    // `imp down --data-dir <unrelated>` must NOT stop units belonging to another WorkingDirectory.
    let other_dir = tmp.path().join("other-state");
    let down_other = mk()
        .args(["down", "--data-dir", other_dir.to_str().unwrap(), "--json"])
        .output()
        .unwrap();
    assert!(down_other.status.success());
    assert_eq!(serde_json::from_slice::<Value>(&down_other.stdout).unwrap()["already_stopped"], true);

    // `imp down` stops both installed active services WITHOUT uninstalling them.
    let _ = fs::remove_file(&sys_log);
    let down_stop = mk().args(["down", "--json"]).output().unwrap();
    assert!(down_stop.status.success(), "{}", String::from_utf8_lossy(&down_stop.stderr));
    let down_stop_v: Value = serde_json::from_slice(&down_stop.stdout).unwrap();
    assert_eq!(down_stop_v["status"], "stopped");
    assert_eq!(down_stop_v["method"], "service");
    assert_eq!(down_stop_v["services_stopped"].as_array().unwrap().len(), 2);
    assert!(triad_unit.is_file() && state_unit.is_file(), "units must remain installed without --uninstall-service");
    let log_s = fs::read_to_string(&sys_log).unwrap();
    assert!(log_s.contains("stop impromptu.service") || log_s.contains("bootout"), "log={log_s}");

    // `imp down --uninstall-service` removes both units and preserves all user data.
    let down_un = mk().args(["down", "--uninstall-service", "--json"]).output().unwrap();
    assert!(down_un.status.success(), "{}", String::from_utf8_lossy(&down_un.stderr));
    assert!(!triad_unit.exists() && !state_unit.exists());
    assert_eq!(fs::read(&store_db).unwrap(), b"keep-store");
    assert_eq!(fs::read(&dev_db).unwrap(), b"keep-devices");
    assert!(cfg_toml.is_file());

    // macOS `launchctl bootout` parity via `SetupEnv`.
    let mac_tmp = TempDir::new().unwrap();
    let mac_bin = mac_tmp.path().join("bin");
    let mac_log = mac_tmp.path().join("launchctl.log");
    let mac_env = test_env(&mac_tmp, ServicePlatform::MacOs, &mac_bin);
    write_exec(
        &mac_bin.join("launchctl"),
        &format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n", mac_log.display()),
    );
    let mac_imp = fake_imp(&mac_tmp);
    let mac_rep = setup_service_for_role(
        &mac_env,
        ServiceRole::Agent,
        &ServiceOpts { imp_bin: Some(mac_imp), ..Default::default() },
        &["agent".into(), "--state-url".into(), "http://127.0.0.1:7710".into()],
        "http://127.0.0.1:7710".into(),
    )
    .unwrap();
    assert_eq!(mac_rep.service_name, "dev.impromptu.agent");
    assert!(mac_rep.unit_content.contains("<string>agent</string>"), "{}", mac_rep.unit_content);
    assert!(!mac_rep.unit_content.contains("<string>serve</string>"), "{}", mac_rep.unit_content);
    let stop_rep = setup_service_stop_for_role(&mac_env, ServiceRole::Agent, false).unwrap();
    assert!(stop_rep.stopped);
    assert!(mac_rep.unit_path.is_file());
    assert!(stop_rep.commands[0].starts_with("launchctl bootout gui/501 "));
}

#[test]
fn serve_service_rejects_argv_secrets_preserves_backend_and_absolutizes_paths() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("cfg");
    let xdg_state = tmp.path().join("state");
    let stub_bin = tmp.path().join("stubs");
    let rel_cwd = tmp.path().join("my-cfg");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    fs::create_dir_all(&stub_bin).unwrap();
    fs::create_dir_all(rel_cwd.join("ui-dist")).unwrap();
    fs::write(rel_cwd.join("db.url"), "postgres://localhost/app\n").unwrap();
    fs::write(rel_cwd.join("auth.toml"), "").unwrap();
    fs::write(rel_cwd.join("ui.toml"), "listen = \"127.0.0.1:7712\"\n").unwrap();
    fs::write(rel_cwd.join("store.url"), "http://127.0.0.1:7710\n").unwrap();
    fs::write(rel_cwd.join("store.pw"), "pw\n").unwrap();
    fs::write(rel_cwd.join("stores.toml"), "").unwrap();

    let imp_bin = common::find_imp_binary();
    let mk = || {
        let mut cmd = Command::new(&imp_bin);
        cmd.current_dir(&rel_cwd)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("PATH", &stub_bin)
            .env("NO_COLOR", "1")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_AGENT");
        cmd
    };

    // P1.1: reject raw secrets in argv across state/ui/agent --service without echoing them.
    let secret_cases: &[(&[&str], &[&str])] = &[
        (
            &[
                "state", "--http", "127.0.0.1:7710",
                "--database-url", "postgres://u:s3cr3t@db/app",
                "--auth-token-env", "sk-raw-secret",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t", "sk-raw-secret"],
        ),
        (
            &[
                "state", "--http", "127.0.0.1:7710",
                "--auth-token-env", "sk-raw-secret",
                "--service", "--dry-run", "--json",
            ],
            &["sk-raw-secret"],
        ),
        (
            &[
                "state", "--http", "127.0.0.1:7710",
                "--state", "postgres://u:s3cr3t@db/app",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t"],
        ),
        (
            &[
                "ui", "--port", "7711",
                "--state", "postgres://u:s3cr3t@db/app",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t"],
        ),
        (
            &[
                "ui", "--listen", "127.0.0.1:7712",
                "--endpoint", "p=https://u:s3cr3t@h",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t"],
        ),
        (
            &[
                "ui", "--listen", "127.0.0.1:7712",
                "--endpoint", "https://u:s3cr3t@h",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t"],
        ),
        (
            &[
                "agent",
                "--state-url", "postgres://u:s3cr3t@db/app",
                "--state-token-env", "sk-raw-secret",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t", "sk-raw-secret"],
        ),
        (
            &[
                "agent",
                "--state-url", "http://127.0.0.1:7710",
                "--state-token-env", "sk-raw-secret",
                "--service", "--dry-run", "--json",
            ],
            &["sk-raw-secret"],
        ),
        (
            &[
                "agent",
                "--state-url", "http://127.0.0.1:7710",
                "--secondary-state", "s=https://u:s3cr3t@h",
                "--service", "--dry-run", "--json",
            ],
            &["s3cr3t"],
        ),
        (
            &[
                "agent",
                "--state-url", "http://127.0.0.1:7710",
                "--secondary-state", "s=http://127.0.0.1:7711",
                "--secondary-token-env", "s=sk-raw-secret",
                "--service", "--dry-run", "--json",
            ],
            &["sk-raw-secret"],
        ),
    ];
    for (args, needles) in secret_cases {
        let out = mk().args(*args).output().unwrap();
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!out.status.success(), "expected failure for {args:?}; got: {combined}");
        for needle in *needles {
            assert!(!combined.contains(needle), "leaked {needle} for {args:?}: {combined}");
        }
    }

    // P1.1 + P2.5: reject conflicting / invalid flag combos before rendering units.
    let invalid_cases: &[&[&str]] = &[
        &["state", "--http", "127.0.0.1:7710", "--listen", "./s.sock", "--service", "--dry-run"],
        &["state", "--http", "127.0.0.1:7710", "--database-url", "postgres://localhost/app", "--database-url-file", "./db.url", "--service", "--dry-run"],
        &["state", "--http", "127.0.0.1:7710", "--auth-token-env", "IMP_TOK", "--auth-config", "./auth.toml", "--service", "--dry-run"],
        &["state", "--listen", "./s.sock", "--auth-token-env", "IMP_TOK", "--service", "--dry-run"],
        &["--state", "/tmp/a.db", "ui", "--endpoint", "p=http://127.0.0.1:7710", "--service", "--dry-run"],
        &["agent", "--state-url", "http://127.0.0.1:7710", "--secondary-token-env", "missing=IMP_TOK", "--service", "--dry-run"],
        &["up", "--service", "--data-dir", "/tmp/other-state", "--dry-run"],
    ];
    for args in invalid_cases {
        let out = mk().args(*args).output().unwrap();
        assert!(!out.status.success(), "expected failure for {args:?}");
    }

    // P1.3: `imp state --service` omits `--state` when not explicitly passed (preserving
    // `[store] backend = "postgres"` and `--database-url*`), and includes it when explicitly set.
    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();
    let st_pg = mk()
        .args(["state", "--http", "127.0.0.1:7710", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(st_pg.status.success(), "{}", String::from_utf8_lossy(&st_pg.stderr));
    let st_pg_unit = serde_json::from_slice::<Value>(&st_pg.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!st_pg_unit.contains("--state") && !st_pg_unit.contains("--store"), "unexpected --state override:\n{st_pg_unit}");

    let st_explicit = mk()
        .args(["state", "--http", "127.0.0.1:7710", "--state", "./custom.db", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(st_explicit.status.success(), "{}", String::from_utf8_lossy(&st_explicit.stderr));
    let st_exp_unit = serde_json::from_slice::<Value>(&st_explicit.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    let canon_cwd = fs::canonicalize(&rel_cwd).unwrap();
    assert!(st_exp_unit.contains(&canon_cwd.join("custom.db").display().to_string()), "{st_exp_unit}");

    // P1.4: relative paths across all 3 `imp <role> --service` commands are absolutized.
    let st_rel = mk()
        .args([
            "state", "--http", "127.0.0.1:7710",
            "--database-url-file", "./db.url",
            "--auth-config", "./auth.toml",
            "--service", "--dry-run", "--json",
        ])
        .output()
        .unwrap();
    assert!(st_rel.status.success(), "{}", String::from_utf8_lossy(&st_rel.stderr));
    let st_rel_unit = serde_json::from_slice::<Value>(&st_rel.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!st_rel_unit.contains("--state") && !st_rel_unit.contains("--store"), "{st_rel_unit}");
    assert!(st_rel_unit.contains(&canon_cwd.join("db.url").display().to_string()), "{st_rel_unit}");
    assert!(st_rel_unit.contains(&canon_cwd.join("auth.toml").display().to_string()), "{st_rel_unit}");
    assert!(!st_rel_unit.contains("./db.url") && !st_rel_unit.contains("./auth.toml"));

    let st_sock = mk()
        .args(["state", "--listen", "./state.sock", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(st_sock.status.success(), "{}", String::from_utf8_lossy(&st_sock.stderr));
    let st_sock_unit = serde_json::from_slice::<Value>(&st_sock.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(st_sock_unit.contains(&canon_cwd.join("state.sock").display().to_string()), "{st_sock_unit}");

    let ui_rel = mk()
        .args([
            "ui", "--listen", "127.0.0.1:7712",
            "--endpoint", "p=http://127.0.0.1:7710",
            "--ui-dir", "./ui-dist",
            "--ui-config", "./ui.toml",
            "--service", "--dry-run", "--json",
        ])
        .output()
        .unwrap();
    assert!(ui_rel.status.success(), "{}", String::from_utf8_lossy(&ui_rel.stderr));
    let ui_rel_unit = serde_json::from_slice::<Value>(&ui_rel.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ui_rel_unit.contains(&canon_cwd.join("ui-dist").display().to_string()), "{ui_rel_unit}");
    assert!(ui_rel_unit.contains(&canon_cwd.join("ui.toml").display().to_string()), "{ui_rel_unit}");

    let ag_rel = mk()
        .args([
            "agent",
            "--state-url-file", "./store.url",
            "--state-password-file", "./store.pw",
            "--state-token-env", "IMP_AGENT_TOKEN",
            "--service", "--dry-run", "--json",
        ])
        .output()
        .unwrap();
    assert!(ag_rel.status.success(), "{}", String::from_utf8_lossy(&ag_rel.stderr));
    let ag_rel_unit = serde_json::from_slice::<Value>(&ag_rel.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ag_rel_unit.contains(&canon_cwd.join("store.url").display().to_string()), "{ag_rel_unit}");
    assert!(ag_rel_unit.contains(&canon_cwd.join("store.pw").display().to_string()), "{ag_rel_unit}");

    let ag_cfg = mk()
        .args(["agent", "--states-config", "./stores.toml", "--service", "--dry-run", "--json"])
        .output()
        .unwrap();
    assert!(ag_cfg.status.success(), "{}", String::from_utf8_lossy(&ag_cfg.stderr));
    let ag_cfg_unit = serde_json::from_slice::<Value>(&ag_cfg.stdout).unwrap()["unit_content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(ag_cfg_unit.contains(&canon_cwd.join("stores.toml").display().to_string()), "{ag_cfg_unit}");
}

#[tokio::test]
async fn macos_tailscale_app_fallback_handles_stopped_homebrew_cli() {
    let tmp = TempDir::new().expect("tempdir");
    let brew_bin = tmp.path().join("brew_bin");
    let brew_log = tmp.path().join("brew.log");
    let app_log = tmp.path().join("app.log");
    let serving = tmp.path().join("serving");
    let port = unused_loopback_port();

    write_exec(
        &brew_bin.join("tailscale"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nprintf '%s\\n' 'failed to connect to local Tailscale service; is Tailscale running?' >&2\nexit 1\n",
            brew_log.display()
        ),
    );

    let env = test_env(&tmp, ServicePlatform::MacOs, &brew_bin);
    let app_cli = env.macos_tailscale_app.join("Contents/MacOS/Tailscale");
    write_exec(
        &app_cli,
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
               status) printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"macbook.tail1234.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1234.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"macbook.tail1234.ts.net\"]}}' ;;\n\
               lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then\n\
                   if [ -f '{serving}' ]; then\n\
                     printf '%s\\n' '{{\"TCP\":{{\"443\":{{\"HTTPS\":true}}}},\"Web\":{{\"macbook.tail1234.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:{port}\"}}}}}}}}}}'\n\
                   else\n\
                     printf '%s\\n' '{{}}'\n\
                   fi\n\
                 else\n\
                   case \"$*\" in\n\
                     *\" off\") /bin/rm -f '{serving}' ;;\n\
                     *) : > '{serving}' ;;\n\
                   esac\n\
                 fi\n\
                 ;;\n\
             esac\n",
            log = app_log.display(),
            serving = serving.display(),
        ),
    );

    // 1. Dry-run and live setup resolve the running Tailscale.app CLI for status & serve.
    let dry = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), dry_run: true, ..Default::default() },
    )
    .await
    .expect("dry-run fallback");
    assert_eq!(dry.https_url, "https://macbook.tail1234.ts.net");
    assert!(!serving.exists());

    let live = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect("live fallback");
    assert_eq!(live.https_url, "https://macbook.tail1234.ts.net");
    assert!(serving.exists(), "Tailscale.app CLI must execute serve --bg");
    let cfg_doc: toml::Value = toml::from_str(&fs::read_to_string(&live.config_path).unwrap()).unwrap();
    assert_eq!(cfg_doc["ui"]["device_auth"].as_bool(), Some(true));
    assert_eq!(cfg_doc["ui"]["public_url"].as_str(), Some("https://macbook.tail1234.ts.net"));

    // 2. Status and off also route through the running Tailscale.app CLI.
    let st = setup_tailscale_status(
        &env,
        &TailscaleOpts { port: Some(port), status: true, ..Default::default() },
    )
    .await
    .expect("status fallback");
    assert!(st.tailscale_installed);
    assert!(st.serve_active);
    assert_eq!(st.https_url.as_deref(), Some("https://macbook.tail1234.ts.net"));

    let off = impromptu::cli::setup::setup_tailscale_off_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect("off fallback");
    assert!(off.removed);
    assert!(!serving.exists());

    let brew_calls = fs::read_to_string(&brew_log).unwrap();
    assert!(
        brew_calls.lines().all(|l| l == "status --json"),
        "stopped Homebrew CLI must never receive serve/lock calls:\n{brew_calls}"
    );
    let app_calls = fs::read_to_string(&app_log).unwrap();
    assert!(
        app_calls.contains(&format!("serve --bg --https=443 http://127.0.0.1:{port}")),
        "app calls:\n{app_calls}"
    );

    // 3. Missing PATH tailscale + executable Tailscale.app works directly.
    let empty_bin = tmp.path().join("empty_bin");
    let mut no_path_env = test_env(&tmp, ServicePlatform::MacOs, &empty_bin);
    no_path_env.macos_tailscale_app = env.macos_tailscale_app.clone();
    let st_no_path = setup_tailscale_status(
        &no_path_env,
        &TailscaleOpts { port: Some(port), status: true, ..Default::default() },
    )
    .await
    .expect("status without PATH tailscale");
    assert!(st_no_path.tailscale_installed);
    assert_eq!(st_no_path.backend_state.as_deref(), Some("Running"));

    // 4. Symlinked PATH tailscale -> Tailscale.app is deduplicated (probed once when stopped).
    let sym_tmp = TempDir::new().expect("sym tempdir");
    let sym_bin = sym_tmp.path().join("bin");
    let sym_log = sym_tmp.path().join("sym.log");
    let sym_env = test_env(&sym_tmp, ServicePlatform::MacOs, &sym_bin);
    let sym_app = sym_env.macos_tailscale_app.join("Contents/MacOS/Tailscale");
    write_exec(
        &sym_app,
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 1\n", sym_log.display()),
    );
    std::os::unix::fs::symlink(&sym_app, sym_bin.join("tailscale")).unwrap();
    let sym_st = setup_tailscale_status(
        &sym_env,
        &TailscaleOpts { port: Some(port), status: true, ..Default::default() },
    )
    .await
    .unwrap();
    assert_eq!(sym_st.state, "daemon_stopped");
    assert_eq!(fs::read_to_string(&sym_log).unwrap(), "status --json\n");
}

#[test]
fn imp_up_onboarding_flags_bootstrap_and_auto_tailscale_e2e() {
    // 1. CLI flag parsing & mutual exclusion.
    let parsed = AgentCli::try_parse_from(["imp", "up", "--no-tailscale", "--no-setup"])
        .expect("parse --no-tailscale --no-setup");
    match parsed.command {
        Some(EngineCommand::Up(up)) => {
            assert!(up.no_tailscale);
            assert!(up.no_setup);
        }
        other => panic!("unexpected command: {other:?}"),
    }
    assert!(AgentCli::try_parse_from(["imp", "up", "--tailscale", "--no-tailscale"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "up", "--setup", "--no-setup"]).is_err());

    // 2. Starter config from setup_init defaults to device_auth = true.
    let init_tmp = TempDir::new().expect("init tempdir");
    let init_env = test_env(&init_tmp, ServicePlatform::Linux, &init_tmp.path().join("bin"));
    let init_rep = setup_init(&init_env, &InitOpts::default()).expect("setup_init");
    let init_doc: toml::Value =
        toml::from_str(&fs::read_to_string(&init_rep.config_path).unwrap()).unwrap();
    assert_eq!(init_doc["ui"]["device_auth"].as_bool(), Some(true));

    // 3. Hermetic `imp up --detach` with stubbed tailscale on PATH (never touches host Tailscale).
    let imp = common::find_imp_binary();
    struct DownGuard {
        imp: PathBuf,
        home: PathBuf,
        cfg: PathBuf,
        state: PathBuf,
        bin: PathBuf,
    }
    impl Drop for DownGuard {
        fn drop(&mut self) {
            let _ = Command::new(&self.imp)
                .env("HOME", &self.home)
                .env("XDG_CONFIG_HOME", &self.cfg)
                .env("XDG_STATE_HOME", &self.state)
                .env("PATH", &self.bin)
                .args(["down"])
                .output();
        }
    }

    let run_case = |backend_state: &str,
                    serve_fail: Option<&str>,
                    extra_args: &[&str],
                    extra_env: &[(&str, &str)]| {
        let tmp = TempDir::new().expect("case tempdir");
        let home = tmp.path().join("home");
        let cfg = tmp.path().join("cfg");
        let state = tmp.path().join("state");
        let bin = tmp.path().join("bin");
        let ts_log = tmp.path().join("ts.log");
        let no_ts_app = tmp.path().join("no-tailscale.app");
        for d in [&home, &cfg, &state, &bin] {
            fs::create_dir_all(d).unwrap();
        }
        let serve_else = match serve_fail {
            Some(msg) => format!("else printf '%s\\n' '{msg}' >&2; exit 1; "),
            None => String::new(),
        };
        write_exec(
            &bin.join("tailscale"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 case \"$1\" in\n\
                   status) printf '%s\\n' '{{\"BackendState\":\"{backend_state}\",\"Self\":{{\"DNSName\":\"auto.tail1234.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1234.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"auto.tail1234.ts.net\"]}}' ;;\n\
                   lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
                   serve)\n\
                     if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; {serve_else}fi\n\
                     ;;\n\
                 esac\n",
                log = ts_log.display(),
            ),
        );
        let port = unused_loopback_port();
        let _guard = DownGuard {
            imp: imp.clone(),
            home: home.clone(),
            cfg: cfg.clone(),
            state: state.clone(),
            bin: bin.clone(),
        };
        let mut cmd = Command::new(&imp);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", &state)
            .env("PATH", &bin)
            .env("IMP_TAILSCALE_APP", &no_ts_app)
            .env("IMP_TAILSCALE_BIN_DIRS", "")
            .stdin(std::process::Stdio::null());
        for k in [
            "CI",
            "TEST_TMPDIR",
            "CARGO_MANIFEST_DIR",
            "NEXTEST",
            "IMP_DIE_WITH_PARENT",
            "IMP_NO_TAILSCALE",
            "IMP_NO_SETUP",
            "IMP_CONFIG_PATH",
            "IMP_STORE_PATH",
            "IMP_STORE_TARGET",
            "IMP_STORE_SOCKET",
            "IMP_UI_TOKEN",
            "IMP_UI_AUTH_TOKEN",
        ] {
            cmd.env_remove(k);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        cmd.args(["up", "--detach", "--port", &port.to_string()]);
        cmd.args(extra_args);
        let out = cmd.output().expect("run imp up --detach");
        assert!(
            out.status.success(),
            "imp up failed: stdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let cfg_path = cfg.join("impromptu/config.toml");
        assert!(cfg_path.is_file(), "first-run imp up must bootstrap config.toml");
        let doc: toml::Value = toml::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(doc["ui"]["device_auth"].as_bool(), Some(true));
        let calls = fs::read_to_string(&ts_log).unwrap_or_default();

        let pair_out = Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", &state)
            .env("PATH", &bin)
            .env("IMP_TAILSCALE_APP", &no_ts_app)
            .env("IMP_TAILSCALE_BIN_DIRS", "")
            .args(["pair", "--no-wait", "--json"])
            .output()
            .expect("run imp pair");
        assert!(pair_out.status.success(), "{}", String::from_utf8_lossy(&pair_out.stderr));
        let pair_json: Value = serde_json::from_slice(&pair_out.stdout).unwrap();
        (port, doc, calls, pair_json)
    };

    // 3a. --no-tailscale, IMP_NO_TAILSCALE=1, and IMP_DIE_WITH_PARENT=1 (ephemeral/flywheel)
    //     never touch tailscale.
    for (args, envs) in [
        (&["--no-tailscale"][..], &[][..]),
        (&[][..], &[("IMP_NO_TAILSCALE", "1")][..]),
        (&[][..], &[("IMP_DIE_WITH_PARENT", "1")][..]),
    ] {
        let (_port, doc, calls, pair_json) = run_case("Running", None, args, envs);
        assert!(calls.is_empty(), "expected zero tailscale calls for {args:?}/{envs:?}, got: {calls}");
        assert!(doc["ui"].get("public_url").is_none());
        assert_eq!(pair_json["device_auth_enabled"], true);
    }

    // 3b. Logged-out Tailscale boots cleanly on localhost without calling serve.
    let (_port, doc_lo, calls_lo, _pair_lo) = run_case("NeedsLogin", None, &[], &[]);
    assert!(!calls_lo.contains("serve"), "logged-out must not call serve: {calls_lo}");
    assert!(doc_lo["ui"].get("public_url").is_none());

    // 3c. Running Tailscale auto-enables private HTTPS serve and gives `imp pair` a real URL.
    let (port_ok, doc_ok, calls_ok, pair_ok) = run_case("Running", None, &[], &[]);
    assert!(
        calls_ok.contains(&format!("serve --bg --https=443 http://127.0.0.1:{port_ok}")),
        "expected serve --bg call, got:\n{calls_ok}"
    );
    assert!(!calls_ok.contains("funnel"), "must never enable funnel: {calls_ok}");
    assert_eq!(doc_ok["ui"]["public_url"].as_str(), Some("https://auto.tail1234.ts.net"));
    assert!(doc_ok["ui"]["auth_token"].as_str().is_some_and(|t| t.len() == 64));
    assert_eq!(pair_ok["device_auth_enabled"], true);
    assert_eq!(pair_ok["loopback_only"], false);
    assert_eq!(pair_ok["base_url"], "https://auto.tail1234.ts.net");

    // 3d. Failed `tailscale serve --bg` (exit 1) rolls back auto-Tailscale config hardening
    //     so localhost stays seamless and `imp pair` does not emit a dead tailnet URL.
    for reason in ["Serve is not enabled on your tailnet", "access denied"] {
        let (port_fail, doc_fail, calls_fail, pair_fail) =
            run_case("Running", Some(reason), &[], &[]);
        assert!(
            calls_fail.contains(&format!("serve --bg --https=443 http://127.0.0.1:{port_fail}")),
            "expected serve --bg attempt for '{reason}', got:\n{calls_fail}"
        );
        assert!(doc_fail["ui"].get("public_url").is_none(), "{reason}: {doc_fail}");
        assert!(doc_fail["ui"].get("auth_token").is_none(), "{reason}: {doc_fail}");
        assert!(doc_fail["ui"].get("trusted_proxies").is_none(), "{reason}: {doc_fail}");
        assert_eq!(doc_fail["ui"]["device_auth"].as_bool(), Some(true));
        assert_eq!(pair_fail["device_auth_enabled"], true);
        assert_eq!(pair_fail["loopback_only"], true, "{reason}: {pair_fail}");
    }
}

#[test]
fn imp_up_service_restarts_active_unit_and_stops_conflicting_detached_supervisor() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    let state = tmp.path().join("state");
    let alt_state = tmp.path().join("alt_state");
    let bin = tmp.path().join("bin");
    let empty_bin = tmp.path().join("empty_bin");
    for d in [&home, &cfg, &state, &alt_state, &bin, &empty_bin] {
        fs::create_dir_all(d).unwrap();
    }
    let sys_log = tmp.path().join("svc.log");
    let active_marker = tmp.path().join("svc.active");
    write_exec(
        &bin.join("systemctl"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$2\" in\n\
               is-active) [ -f '{m}' ] && {{ echo active; exit 0; }} || {{ echo inactive; exit 3; }} ;;\n\
               enable|restart) : > '{m}'; exit 0 ;;\n\
               stop) /bin/rm -f '{m}'; exit 0 ;;\n\
               *) exit 0 ;;\n\
             esac\n",
            log = sys_log.display(),
            m = active_marker.display(),
        ),
    );
    write_exec(
        &bin.join("launchctl"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
               print) [ -f '{m}' ] && exit 0 || exit 113 ;;\n\
               bootstrap) : > '{m}'; exit 0 ;;\n\
               bootout) /bin/rm -f '{m}'; exit 0 ;;\n\
               *) exit 1 ;;\n\
             esac\n",
            log = sys_log.display(),
            m = active_marker.display(),
        ),
    );

    let imp = common::find_imp_binary();
    struct Guard {
        imp: PathBuf,
        home: PathBuf,
        cfg: PathBuf,
        states: Vec<PathBuf>,
        bin: PathBuf,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            for st in &self.states {
                let _ = Command::new(&self.imp)
                    .env("HOME", &self.home)
                    .env("XDG_CONFIG_HOME", &self.cfg)
                    .env("XDG_STATE_HOME", st)
                    .env("PATH", &self.bin)
                    .args(["down", "--data-dir", st.join("impromptu").to_str().unwrap()])
                    .output();
            }
        }
    }
    let _guard = Guard {
        imp: imp.clone(),
        home: home.clone(),
        cfg: cfg.clone(),
        states: vec![state.clone(), alt_state.clone()],
        bin: bin.clone(),
    };
    let mk = |st_dir: &Path, path_dir: &Path| {
        let mut cmd = Command::new(&imp);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", st_dir)
            .env("PATH", path_dir)
            .env("NO_COLOR", "1")
            .env("IMP_NO_TAILSCALE", "1")
            .stdin(std::process::Stdio::null());
        for k in [
            "IMP_CONFIG_PATH",
            "IMP_STORE_PATH",
            "IMP_STORE_TARGET",
            "IMP_STORE_SOCKET",
            "IMP_UI_TOKEN",
            "IMP_UI_AUTH_TOKEN",
            "IMP_SUPERVISE_DETACHED",
            "IMP_AGENT",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
        ] {
            cmd.env_remove(k);
        }
        cmd
    };

    let port1 = unused_loopback_port();
    let port2 = unused_loopback_port();
    let port3 = unused_loopback_port();

    // 1. Start a detached supervisor on port1.
    let up1 = mk(&state, &bin)
        .args(["up", "--detach", "--port", &port1.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(up1.status.success(), "{}", String::from_utf8_lossy(&up1.stderr));
    let sup_pid1 = serde_json::from_slice::<Value>(&up1.stdout).unwrap()["supervisor_pid"]
        .as_u64()
        .unwrap() as i32;
    assert!(common::is_pid_alive(sup_pid1));

    // 2. `--service --dry-run` and missing service manager must not stop the live supervisor.
    let dry = mk(&state, &bin)
        .args(["up", "--service", "--port", &port1.to_string(), "--dry-run"])
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    assert!(common::is_pid_alive(sup_pid1));
    assert!(!sys_log.exists());

    let no_mgr = mk(&state, &empty_bin)
        .args(["up", "--service", "--port", &port1.to_string()])
        .output()
        .unwrap();
    assert!(!no_mgr.status.success());
    assert!(common::is_pid_alive(sup_pid1), "missing manager must not kill live supervisor");

    // 3. `imp up --service` stops the conflicting detached supervisor and starts the service.
    let svc1 = mk(&state, &bin)
        .args(["up", "--service", "--port", &port1.to_string()])
        .output()
        .unwrap();
    assert!(svc1.status.success(), "{}", String::from_utf8_lossy(&svc1.stderr));
    let svc1_out = String::from_utf8_lossy(&svc1.stdout);
    assert!(
        svc1_out.contains(&format!("Restarting running Impromptu supervisor (pid={sup_pid1})...")),
        "stdout:\n{svc1_out}"
    );
    assert!(!common::is_pid_alive(sup_pid1), "detached supervisor must be stopped");
    assert!(active_marker.exists(), "service must be started");

    // 4. Re-running `imp up --service` with an unchanged unit stops and starts it cleanly
    //    (no redundant double-restart).
    fs::write(&sys_log, "").unwrap();
    let svc2 = mk(&state, &bin)
        .args(["up", "--service", "--port", &port1.to_string()])
        .output()
        .unwrap();
    assert!(svc2.status.success(), "{}", String::from_utf8_lossy(&svc2.stderr));
    let svc2_out = String::from_utf8_lossy(&svc2.stdout);
    assert!(svc2_out.contains("Restarting running Impromptu service"), "stdout:\n{svc2_out}");
    assert!(svc2_out.contains("restarted"), "stdout:\n{svc2_out}");
    let log2 = fs::read_to_string(&sys_log).unwrap();
    assert!(log2.contains("stop impromptu.service") || log2.contains("bootout"), "log2={log2}");
    assert!(log2.contains("enable --now impromptu.service") || log2.contains("bootstrap"), "log2={log2}");
    assert!(!log2.contains("restart impromptu.service"), "unexpected double restart: {log2}");
    assert!(active_marker.exists());

    // 5. Re-running `imp up --service` with a new port updates the unit and starts once.
    fs::write(&sys_log, "").unwrap();
    let svc3 = mk(&state, &bin)
        .args(["up", "--service", "--port", &port2.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(svc3.status.success(), "{}", String::from_utf8_lossy(&svc3.stderr));
    let svc3_v: Value = serde_json::from_slice(&svc3.stdout).expect("pure JSON stdout");
    assert_eq!(svc3_v["unit_changed"], true);
    assert!(svc3_v["unit_content"].as_str().unwrap().contains(&port2.to_string()));
    let log3 = fs::read_to_string(&sys_log).unwrap();
    assert!(log3.contains("stop impromptu.service") || log3.contains("bootout"), "log3={log3}");
    assert!(!log3.contains("restart impromptu.service"), "unexpected double restart: {log3}");

    // 6. `imp up --detach` in an alternate XDG_STATE_HOME must NOT stop the unrelated unit.
    fs::write(&sys_log, "").unwrap();
    let alt_up = mk(&alt_state, &bin)
        .args(["up", "--detach", "--port", &port3.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(alt_up.status.success(), "{}", String::from_utf8_lossy(&alt_up.stderr));
    assert!(active_marker.exists(), "unrelated triad unit must stay active");
    assert!(fs::read_to_string(&sys_log).unwrap().is_empty());
    let alt_down = mk(&alt_state, &bin)
        .args(["down", "--data-dir", alt_state.join("impromptu").to_str().unwrap()])
        .output()
        .unwrap();
    assert!(alt_down.status.success());

    // 7. `imp up --detach` in the matching XDG_STATE_HOME stops the active triad unit first.
    fs::write(&sys_log, "").unwrap();
    let up2 = mk(&state, &bin)
        .args(["up", "--detach", "--port", &port2.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(up2.status.success(), "{}", String::from_utf8_lossy(&up2.stderr));
    let sup_pid2 = serde_json::from_slice::<Value>(&up2.stdout).unwrap()["supervisor_pid"]
        .as_u64()
        .unwrap() as i32;
    assert!(!active_marker.exists(), "matching triad unit must be stopped");
    let log4 = fs::read_to_string(&sys_log).unwrap();
    assert!(log4.contains("stop impromptu.service") || log4.contains("bootout"), "log4={log4}");
    assert!(common::is_pid_alive(sup_pid2));

    // 8. `imp up --service` with a missing explicit `--config` still stops the live supervisor
    //    and creates the config cleanly.
    let new_cfg = tmp.path().join("fresh-cfg/config.toml");
    let svc4 = mk(&state, &bin)
        .args([
            "up",
            "--service",
            "--config",
            new_cfg.to_str().unwrap(),
            "--port",
            &port2.to_string(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(svc4.status.success(), "{}", String::from_utf8_lossy(&svc4.stderr));
    assert!(new_cfg.is_file());
    assert!(!common::is_pid_alive(sup_pid2));
}

#[test]
fn imp_up_tailscale_and_no_tailscale_restart_running_supervisor() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    let state = tmp.path().join("state");
    let bin = tmp.path().join("bin");
    for d in [&home, &cfg, &state, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    let ts_log = tmp.path().join("ts.log");
    let ts_state = tmp.path().join("ts.state");
    let no_ts_app = tmp.path().join("no-tailscale.app");
    fs::write(&ts_state, "NeedsLogin\n").unwrap();
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             read -r st < '{state}'\n\
             case \"$1\" in\n\
               status) printf '%s\\n' '{{\"BackendState\":\"'\"$st\"'\",\"Self\":{{\"DNSName\":\"auto.tail1234.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1234.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"auto.tail1234.ts.net\"]}}' ;;\n\
               lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; fi\n\
                 ;;\n\
             esac\n",
            log = ts_log.display(),
            state = ts_state.display(),
        ),
    );

    let imp = common::find_imp_binary();
    struct Guard(PathBuf, PathBuf, PathBuf, PathBuf, PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = Command::new(&self.0)
                .env("HOME", &self.1)
                .env("XDG_CONFIG_HOME", &self.2)
                .env("XDG_STATE_HOME", &self.3)
                .env("PATH", &self.4)
                .args(["down"])
                .output();
        }
    }
    let _guard = Guard(imp.clone(), home.clone(), cfg.clone(), state.clone(), bin.clone());
    let mk = || {
        let mut cmd = Command::new(&imp);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", &state)
            .env("PATH", &bin)
            .env("NO_COLOR", "1")
            .env("IMP_TAILSCALE_APP", &no_ts_app)
            .env("IMP_TAILSCALE_BIN_DIRS", "")
            .stdin(std::process::Stdio::null());
        for k in [
            "CI",
            "TEST_TMPDIR",
            "CARGO_MANIFEST_DIR",
            "NEXTEST",
            "IMP_DIE_WITH_PARENT",
            "IMP_NO_TAILSCALE",
            "IMP_NO_SETUP",
            "IMP_CONFIG_PATH",
            "IMP_STORE_PATH",
            "IMP_STORE_TARGET",
            "IMP_STORE_SOCKET",
            "IMP_UI_TOKEN",
            "IMP_UI_AUTH_TOKEN",
            "IMP_SUPERVISE_DETACHED",
        ] {
            cmd.env_remove(k);
        }
        cmd
    };

    let port = unused_loopback_port();
    let up1 = mk()
        .args(["up", "--detach", "--no-tailscale", "--port", &port.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(up1.status.success(), "{}", String::from_utf8_lossy(&up1.stderr));
    let pid1 = serde_json::from_slice::<Value>(&up1.stdout).unwrap()["supervisor_pid"]
        .as_u64()
        .unwrap() as i32;
    assert!(!ts_log.exists());

    // Logged-out `--tailscale` fails before stopping the live supervisor.
    let ts_fail = mk()
        .args(["up", "--tailscale", "--port", &port.to_string()])
        .output()
        .unwrap();
    assert!(!ts_fail.status.success());
    assert!(common::is_pid_alive(pid1), "failed --tailscale must keep live supervisor running");

    // Once Tailscale is running, `imp up --tailscale` restarts onto hardened config.
    fs::write(&ts_state, "Running\n").unwrap();
    fs::write(&ts_log, "").unwrap();
    let ts_ok = mk()
        .args(["up", "--tailscale", "--port", &port.to_string()])
        .output()
        .unwrap();
    assert!(ts_ok.status.success(), "{}", String::from_utf8_lossy(&ts_ok.stderr));
    assert!(!common::is_pid_alive(pid1), "old supervisor must be stopped on --tailscale restart");
    assert!(
        fs::read_to_string(&ts_log)
            .unwrap()
            .contains(&format!("serve --bg --https=443 http://127.0.0.1:{port}"))
    );
    let st2 = mk().args(["status", "--json"]).output().unwrap();
    assert!(st2.status.success(), "{}", String::from_utf8_lossy(&st2.stderr));
    let pid2 = serde_json::from_slice::<Value>(&st2.stdout).unwrap()["triad"]["supervisor_pid"]
        .as_u64()
        .unwrap() as i32;
    assert_ne!(pid2, pid1);
    assert!(common::is_pid_alive(pid2));

    // Re-running with `--no-tailscale` restarts cleanly and skips Tailscale discovery.
    fs::write(&ts_log, "").unwrap();
    let up3 = mk()
        .args(["up", "--detach", "--no-tailscale", "--port", &port.to_string(), "--json"])
        .output()
        .unwrap();
    assert!(up3.status.success(), "{}", String::from_utf8_lossy(&up3.stderr));
    let pid3 = serde_json::from_slice::<Value>(&up3.stdout).unwrap()["supervisor_pid"]
        .as_u64()
        .unwrap() as i32;
    assert_ne!(pid3, pid2);
    assert!(!common::is_pid_alive(pid2));
    assert!(fs::read_to_string(&ts_log).unwrap().is_empty());
}

#[tokio::test]
async fn setup_tailscale_discovers_custom_socket_and_reports_permission_denied() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;

    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let sock_dir = tmp.path().join("custom");
    fs::create_dir_all(&sock_dir).unwrap();
    let sock = sock_dir.join("ts.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let real_uid = fs::metadata(&sock).unwrap().uid();
    assert_eq!(SetupEnv::from_process().unwrap().euid, real_uid);

    let ts_log = tmp.path().join("ts.log");
    let serving = tmp.path().join("serving");
    let open_log = tmp.path().join("open.log");
    let port = unused_loopback_port();

    write_exec(
        &bin.join("ps"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' '/opt/homebrew/bin/tailscaled --tun=userspace-networking --socket {} --state=/tmp/ts.state'\n",
            sock.display()
        ),
    );
    write_exec(
        &bin.join("open"),
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n", open_log.display()),
    );
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             if [ \"$1\" != \"--socket\" ] || [ \"$2\" != '{sock}' ]; then\n\
               printf '%s\\n' 'failed to connect to local Tailscale service; is Tailscale running?' >&2\n\
               exit 1\n\
             fi\n\
             shift 2\n\
             case \"$1\" in\n\
               status) printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"custom.tail42.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail42.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"custom.tail42.ts.net\"]}}' ;;\n\
               lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then\n\
                   if [ -f '{serving}' ]; then\n\
                     printf '%s\\n' '{{\"TCP\":{{\"443\":{{\"HTTPS\":true}}}},\"Web\":{{\"custom.tail42.ts.net:443\":{{\"Handlers\":{{\"/\":{{\"Proxy\":\"http://127.0.0.1:{port}\"}}}}}}}}}}'\n\
                   else\n\
                     printf '%s\\n' '{{}}'\n\
                   fi\n\
                 else\n\
                   case \"$*\" in\n\
                     *\" off\") /bin/rm -f '{serving}' ;;\n\
                     *) : > '{serving}' ;;\n\
                   esac\n\
                 fi\n\
                 ;;\n\
             esac\n",
            log = ts_log.display(),
            sock = sock.display(),
            serving = serving.display(),
        ),
    );

    let mut env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    env.euid = real_uid;
    fs::create_dir_all(&env.macos_tailscale_app).unwrap();

    let rep = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect("custom socket setup");
    assert_eq!(rep.https_url, "https://custom.tail42.ts.net");
    assert_eq!(
        rep.command,
        format!("tailscale --socket {} serve --bg --https=443 http://127.0.0.1:{port}", sock.display())
    );
    assert!(serving.exists());
    assert!(!open_log.exists(), "must not start Tailscale.app when custom socket is running");

    let st = setup_tailscale_status(
        &env,
        &TailscaleOpts { port: Some(port), status: true, ..Default::default() },
    )
    .await
    .expect("custom socket status");
    assert_eq!(st.state, "active");
    assert_eq!(st.https_url.as_deref(), Some("https://custom.tail42.ts.net"));

    let off = impromptu::cli::setup::setup_tailscale_off_async(
        &env,
        &TailscaleOpts { port: Some(port), off: true, ..Default::default() },
    )
    .await
    .expect("custom socket off");
    assert!(off.removed);
    assert!(!serving.exists());
    let calls = fs::read_to_string(&ts_log).unwrap();
    for expected in [
        format!("--socket {} status --json", sock.display()),
        format!("--socket {} serve status --json", sock.display()),
        format!("--socket {} lock status --json", sock.display()),
        format!("--socket {} serve --bg --https=443 http://127.0.0.1:{port}", sock.display()),
        format!("--socket {} serve --https=443 off", sock.display()),
    ] {
        assert!(calls.lines().any(|l| l == expected), "missing '{expected}' in:\n{calls}");
    }

    // Known-socket fallback works without `ps`.
    fs::remove_file(bin.join("ps")).unwrap();
    env.tailscale_known_sockets = vec![sock.clone()];
    let st_known = setup_tailscale_status(
        &env,
        &TailscaleOpts { port: Some(port), status: true, ..Default::default() },
    )
    .await
    .expect("known socket status");
    assert_eq!(st_known.backend_state.as_deref(), Some("Running"));

    // Permission-denied socket on macOS surfaces exact operator remediation without launching daemon.
    write_exec(
        &bin.join("tailscale"),
        "#!/bin/sh\nprintf '%s\\n' 'dial unix /var/run/tailscaled.socket: connect: permission denied' >&2\nexit 1\n",
    );
    env.tailscale_known_sockets.clear();
    let err_perm = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect_err("permission denied must fail");
    assert!(
        err_perm.contains("sudo tailscale set --operator=$USER"),
        "expected operator hint, got: {err_perm}"
    );
    assert!(!open_log.exists(), "must not start daemon on permission-denied socket");

    // Inaccessible directory containing a known socket also reports permission denied.
    if real_uid != 0 {
        let locked = tmp.path().join("locked");
        fs::create_dir_all(&locked).unwrap();
        let locked_sock = locked.join("tailscaled.sock");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        write_exec(
            &bin.join("tailscale"),
            "#!/bin/sh\nprintf '%s\\n' 'failed to connect to local Tailscale service; is Tailscale running?' >&2\nexit 1\n",
        );
        env.tailscale_known_sockets = vec![locked_sock];
        let err_locked = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect_err("locked socket dir must fail");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            err_locked.contains("sudo tailscale set --operator=$USER"),
            "expected operator hint for locked socket, got: {err_locked}"
        );
        assert!(!open_log.exists());
    }
}

#[tokio::test]
async fn setup_tailscale_autostarts_daemon_on_macos_and_linux_and_respects_dry_run() {
    let write_polling_ts = |bin: &Path, started: &Path, count: &Path, serve_log: &Path, host: &str| {
        write_exec(
            &bin.join("tailscale"),
            &format!(
                "#!/bin/sh\n\
                 case \"$1\" in\n\
                   status)\n\
                     if [ ! -f '{started}' ]; then\n\
                       printf '%s\\n' 'failed to connect to local Tailscale service; is Tailscale running?' >&2\n\
                       exit 1\n\
                     fi\n\
                     n=0\n\
                     if [ -f '{count}' ]; then read -r n < '{count}'; fi\n\
                     n=$((n + 1))\n\
                     printf '%s\\n' \"$n\" > '{count}'\n\
                     if [ \"$n\" -eq 1 ]; then\n\
                       printf '%s\\n' 'failed to connect to local Tailscale service; is Tailscale running?' >&2\n\
                       exit 1\n\
                     fi\n\
                     if [ \"$n\" -eq 2 ]; then\n\
                       printf '%s\\n' '{{\"BackendState\":\"Starting\"}}'\n\
                       exit 0\n\
                     fi\n\
                     printf '%s\\n' '{{\"BackendState\":\"Running\",\"Self\":{{\"DNSName\":\"{host}.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"{host}\"]}}'\n\
                     ;;\n\
                   lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
                   serve)\n\
                     if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; else printf '%s\\n' \"$*\" >> '{serve}'; fi\n\
                     ;;\n\
                 esac\n",
                started = started.display(),
                count = count.display(),
                serve = serve_log.display(),
            ),
        );
    };

    // 1. macOS Tailscale.app: dry-run never spawns; live runs `open -ga <app>` and polls to Running.
    {
        let tmp = TempDir::new().expect("tempdir");
        let bin = tmp.path().join("bin");
        let started = tmp.path().join("started");
        let count = tmp.path().join("count");
        let serve_log = tmp.path().join("serve.log");
        let open_log = tmp.path().join("open.log");
        let port = unused_loopback_port();
        let mut env = test_env(&tmp, ServicePlatform::MacOs, &bin);
        env.tailscale_start_timeout = Duration::from_secs(2);
        fs::create_dir_all(&env.macos_tailscale_app).unwrap();
        write_polling_ts(&bin, &started, &count, &serve_log, "mac-app.tail1.ts.net");
        write_exec(
            &bin.join("open"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n: > '{}'\nexit 0\n",
                open_log.display(),
                started.display()
            ),
        );

        let dry = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), dry_run: true, ..Default::default() },
        )
        .await
        .expect("dry-run");
        assert!(!open_log.exists(), "dry-run must never launch Tailscale.app");
        assert!(!serve_log.exists());
        assert!(!dry.config_path.exists());

        let rep = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("macOS app autostart");
        assert_eq!(rep.https_url, "https://mac-app.tail1.ts.net");
        assert_eq!(
            fs::read_to_string(&open_log).unwrap().trim(),
            format!("-ga {}", env.macos_tailscale_app.display())
        );
        assert!(
            fs::read_to_string(&serve_log)
                .unwrap()
                .contains(&format!("serve --bg --https=443 http://127.0.0.1:{port}"))
        );
    }

    // 2. macOS Homebrew `brew services start tailscale` + root-required sudo fallbacks.
    {
        let tmp = TempDir::new().expect("tempdir");
        let bin = tmp.path().join("bin");
        let started = tmp.path().join("started");
        let count = tmp.path().join("count");
        let serve_log = tmp.path().join("serve.log");
        let brew_log = tmp.path().join("brew.log");
        let sudo_log = tmp.path().join("sudo.log");
        let brew_mode = tmp.path().join("brew.mode");
        let sudo_mode = tmp.path().join("sudo.mode");
        let port = unused_loopback_port();
        let mut env = test_env(&tmp, ServicePlatform::MacOs, &bin);
        env.tailscale_start_timeout = Duration::from_secs(2);
        write_polling_ts(&bin, &started, &count, &serve_log, "mac-brew.tail1.ts.net");
        write_exec(&bin.join("tailscaled"), "#!/bin/sh\nexit 0\n");
        let brew_bin = write_exec(
            &bin.join("brew"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 read -r m < '{mode}'\n\
                 if [ \"$m\" = \"ok\" ]; then : > '{started}'; exit 0; fi\n\
                 printf 'Error: Formula tailscale requires root privileges to start\\n' >&2\n\
                 exit 1\n",
                log = brew_log.display(),
                mode = brew_mode.display(),
                started = started.display(),
            ),
        );
        write_exec(
            &bin.join("sudo"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 read -r m < '{mode}'\n\
                 if [ \"$1\" = \"-n\" ]; then\n\
                   if [ \"$m\" = \"nopasswd\" ]; then : > '{started}'; exit 0; fi\n\
                   printf 'sudo: a password is required\\n' >&2\n\
                   exit 1\n\
                 fi\n\
                 if [ \"$m\" = \"tty\" ]; then : > '{started}'; exit 0; fi\n\
                 exit 1\n",
                log = sudo_log.display(),
                mode = sudo_mode.display(),
                started = started.display(),
            ),
        );

        // 2a. Direct `brew services start tailscale` succeeds.
        fs::write(&brew_mode, "ok\n").unwrap();
        fs::write(&sudo_mode, "deny\n").unwrap();
        let rep = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("brew start");
        assert_eq!(rep.https_url, "https://mac-brew.tail1.ts.net");
        assert_eq!(fs::read_to_string(&brew_log).unwrap().trim(), "services start tailscale");
        assert!(!sudo_log.exists());

        // 2b. Root required + non-interactive + no passwordless sudo -> exact 1-line command.
        let _ = fs::remove_file(&started);
        let _ = fs::remove_file(&count);
        fs::write(&brew_mode, "need_root\n").unwrap();
        let err = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect_err("non-interactive root required must fail");
        assert!(err.contains("sudo brew services start tailscale"), "got: {err}");
        assert_eq!(
            fs::read_to_string(&sudo_log).unwrap().trim(),
            format!("-n {} services start tailscale", brew_bin.display())
        );

        // 2c. Root required + passwordless `sudo -n` succeeds.
        fs::write(&sudo_log, "").unwrap();
        fs::write(&sudo_mode, "nopasswd\n").unwrap();
        let rep_np = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("sudo -n brew start");
        assert_eq!(rep_np.https_url, "https://mac-brew.tail1.ts.net");

        // 2d. Root required + interactive TTY falls back to interactive `sudo`.
        let _ = fs::remove_file(&started);
        let _ = fs::remove_file(&count);
        fs::write(&sudo_log, "").unwrap();
        fs::write(&sudo_mode, "tty\n").unwrap();
        env.stdin_is_tty = true;
        let rep_tty = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("interactive sudo brew start");
        assert_eq!(rep_tty.https_url, "https://mac-brew.tail1.ts.net");
        assert_eq!(
            fs::read_to_string(&sudo_log).unwrap(),
            format!(
                "-n {b} services start tailscale\n{b} services start tailscale\n",
                b = brew_bin.display()
            )
        );
    }

    // 3. Linux `systemctl start tailscaled` and `sudo -n systemctl start tailscaled` fallback.
    {
        let tmp = TempDir::new().expect("tempdir");
        let bin = tmp.path().join("bin");
        let started = tmp.path().join("started");
        let count = tmp.path().join("count");
        let serve_log = tmp.path().join("serve.log");
        let sys_log = tmp.path().join("sys.log");
        let sudo_log = tmp.path().join("sudo.log");
        let sys_mode = tmp.path().join("sys.mode");
        let port = unused_loopback_port();
        let mut env = test_env(&tmp, ServicePlatform::Linux, &bin);
        env.euid = 1000;
        env.tailscale_start_timeout = Duration::from_secs(2);
        write_polling_ts(&bin, &started, &count, &serve_log, "lin.tail1.ts.net");
        write_exec(
            &bin.join("systemctl"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 read -r m < '{mode}'\n\
                 if [ \"$m\" = \"ok\" ]; then : > '{started}'; exit 0; fi\n\
                 printf 'Interactive authentication required.\\n' >&2\n\
                 exit 1\n",
                log = sys_log.display(),
                mode = sys_mode.display(),
                started = started.display(),
            ),
        );
        write_exec(
            &bin.join("sudo"),
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n: > '{}'\nexit 0\n",
                sudo_log.display(),
                started.display()
            ),
        );

        fs::write(&sys_mode, "ok\n").unwrap();
        let rep = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("systemctl start");
        assert_eq!(rep.https_url, "https://lin.tail1.ts.net");
        assert_eq!(fs::read_to_string(&sys_log).unwrap().trim(), "start tailscaled");
        assert!(!sudo_log.exists());

        let _ = fs::remove_file(&started);
        let _ = fs::remove_file(&count);
        fs::write(&sys_mode, "need_sudo\n").unwrap();
        let rep_sudo = setup_tailscale_async(
            &env,
            &TailscaleOpts { port: Some(port), ..Default::default() },
        )
        .await
        .expect("sudo -n systemctl start");
        assert_eq!(rep_sudo.https_url, "https://lin.tail1.ts.net");
        assert_eq!(
            fs::read_to_string(&sudo_log).unwrap().trim(),
            "-n systemctl start tailscaled"
        );
    }
}

#[tokio::test]
async fn setup_tailscale_runs_tailscale_up_for_stopped_and_needs_login() {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::net::UnixListener;

    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let state = tmp.path().join("state");
    let ts_log = tmp.path().join("ts.log");
    let open_log = tmp.path().join("open.log");
    let sock = tmp.path().join("up.sock");
    let _listener = UnixListener::bind(&sock).unwrap();
    let real_uid = fs::metadata(&sock).unwrap().uid();
    let port = unused_loopback_port();

    write_exec(
        &bin.join("open"),
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n", open_log.display()),
    );
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             if [ \"$1\" != \"--socket\" ] || [ \"$2\" != '{sock}' ]; then\n\
               printf 'failed to connect to local Tailscale service; is Tailscale running?\\n' >&2\n\
               exit 1\n\
             fi\n\
             shift 2\n\
             case \"$1\" in\n\
               status)\n\
                 read -r st < '{state}'\n\
                 printf '%s\\n' '{{\"BackendState\":\"'\"$st\"'\",\"Self\":{{\"DNSName\":\"up.tail1.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"up.tail1.ts.net\"]}}'\n\
                 ;;\n\
               up)\n\
                 printf 'To authenticate, visit: https://login.tailscale.com/a/stream99\\n' >&2\n\
                 printf 'Running\\n' > '{state}'\n\
                 ;;\n\
               lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; fi\n\
                 ;;\n\
             esac\n",
            log = ts_log.display(),
            sock = sock.display(),
            state = state.display(),
        ),
    );

    let mut env = test_env(&tmp, ServicePlatform::MacOs, &bin);
    env.euid = real_uid;
    env.tailscale_known_sockets = vec![sock.clone()];
    env.tailscale_start_timeout = Duration::from_secs(2);

    // Dry-run in Stopped state never invokes `tailscale up`.
    fs::write(&state, "Stopped\n").unwrap();
    setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), dry_run: true, ..Default::default() },
    )
    .await
    .expect("dry-run stopped");
    assert!(!fs::read_to_string(&ts_log).unwrap().contains(" up"));

    // Live run in Stopped state (non-interactive) invokes `--socket <sock> up` without browser.
    fs::write(&ts_log, "").unwrap();
    let rep_stopped = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect("stopped -> up -> running");
    assert_eq!(rep_stopped.https_url, "https://up.tail1.ts.net");
    assert!(fs::read_to_string(&ts_log)
        .unwrap()
        .lines()
        .any(|l| l == format!("--socket {} up", sock.display())));
    assert!(!open_log.exists(), "non-interactive run must not open browser");

    // Live run in NeedsLogin state (interactive TTY) streams login URL, opens browser, and serves.
    fs::write(&state, "NeedsLogin\n").unwrap();
    fs::write(&ts_log, "").unwrap();
    env.stdin_is_tty = true;
    let rep_login = setup_tailscale_async(
        &env,
        &TailscaleOpts { port: Some(port), ..Default::default() },
    )
    .await
    .expect("needs login -> up -> running");
    assert_eq!(rep_login.https_url, "https://up.tail1.ts.net");
    assert_eq!(
        fs::read_to_string(&open_log).unwrap().trim(),
        "https://login.tailscale.com/a/stream99"
    );
    let calls = fs::read_to_string(&ts_log).unwrap();
    assert!(calls.lines().any(|l| l == format!("--socket {} up", sock.display())));
    assert!(calls.lines().any(|l| {
        l == format!("--socket {} serve --bg --https=443 http://127.0.0.1:{port}", sock.display())
    }));
}

#[test]
fn imp_up_tailscale_cli_autostart_json_and_dry_run_e2e() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    let state_dir = tmp.path().join("state");
    let bin = tmp.path().join("bin");
    let fake_app = tmp.path().join("Tailscale.app");
    for d in [&home, &cfg, &state_dir, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    if cfg!(target_os = "macos") {
        fs::create_dir_all(&fake_app).unwrap();
    }
    let started = tmp.path().join("started");
    let ts_state = tmp.path().join("ts.state");
    let start_log = tmp.path().join("start.log");
    let ts_log = tmp.path().join("ts.log");
    fs::write(&ts_state, "Stopped\n").unwrap();

    let starter_name = if cfg!(target_os = "macos") { "open" } else { "systemctl" };
    write_exec(
        &bin.join(starter_name),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n: > '{}'\nexit 0\n",
            start_log.display(),
            started.display()
        ),
    );
    write_exec(
        &bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             case \"$1\" in\n\
               status)\n\
                 if [ ! -f '{started}' ]; then\n\
                   printf 'failed to connect to local Tailscale service; is Tailscale running?\\n' >&2\n\
                   exit 1\n\
                 fi\n\
                 read -r st < '{state}'\n\
                 printf '%s\\n' '{{\"BackendState\":\"'\"$st\"'\",\"Self\":{{\"DNSName\":\"cli.tail1.ts.net.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"cli.tail1.ts.net\"]}}'\n\
                 ;;\n\
               up) printf 'Running\\n' > '{state}' ;;\n\
               lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
               serve)\n\
                 if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; fi\n\
                 ;;\n\
             esac\n",
            log = ts_log.display(),
            started = started.display(),
            state = ts_state.display(),
        ),
    );

    let imp = common::find_imp_binary();
    let port = unused_loopback_port();
    let mk = || {
        let mut cmd = Command::new(&imp);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", &state_dir)
            .env("PATH", &bin)
            .env("NO_COLOR", "1")
            .env("IMP_TAILSCALE_APP", &fake_app)
            .env("IMP_TAILSCALE_BIN_DIRS", "")
            .env("IMP_TAILSCALE_SOCKETS", "")
            .env("IMP_TAILSCALE_PROC_DIR", "")
            .env("IMP_TAILSCALE_START_TIMEOUT_MS", "2000")
            .env("IMP_TAILSCALE_START_RETRY_MS", "20")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_UI_TOKEN")
            .env_remove("IMP_UI_AUTH_TOKEN")
            .stdin(std::process::Stdio::null());
        cmd
    };

    // 1. `--dry-run --json` emits valid JSON and never starts the daemon.
    let dry = mk()
        .args(["up", "--tailscale", "--init-only", "--dry-run", "--json", "--port", &port.to_string()])
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    let dry_json: Value = serde_json::from_slice(&dry.stdout).expect("valid dry-run JSON");
    assert_eq!(dry_json["dry_run"], true);
    assert!(!start_log.exists(), "--dry-run must never start daemon");

    // 2. `--json` auto-starts daemon, runs `tailscale up`, and keeps stdout/stderr clean.
    let live_json = mk()
        .args(["up", "--tailscale", "--init-only", "--json", "--port", &port.to_string()])
        .output()
        .unwrap();
    assert!(live_json.status.success(), "{}", String::from_utf8_lossy(&live_json.stderr));
    let parsed: Value = serde_json::from_slice(&live_json.stdout).expect("clean JSON stdout");
    assert_eq!(parsed["https_url"], "https://cli.tail1.ts.net");
    assert!(
        String::from_utf8_lossy(&live_json.stderr).trim().is_empty(),
        "expected clean stderr in --json mode, got: {}",
        String::from_utf8_lossy(&live_json.stderr)
    );
    assert!(start_log.exists());
    assert!(fs::read_to_string(&ts_log).unwrap().lines().any(|l| l == "up"));

    // 3. Text mode prints crisp progress to stderr when starting the daemon.
    fs::remove_file(&started).unwrap();
    fs::write(&ts_state, "Running\n").unwrap();
    let live_text = mk()
        .args(["up", "--tailscale", "--init-only", "--port", &port.to_string()])
        .output()
        .unwrap();
    assert!(live_text.status.success(), "{}", String::from_utf8_lossy(&live_text.stderr));
    let stderr_text = String::from_utf8_lossy(&live_text.stderr);
    assert!(
        stderr_text.contains("Starting Tailscale daemon"),
        "expected progress line on stderr, got: {stderr_text}"
    );
}

fn render_stateful_tailscale_stub(
    started: &Path,
    state_file: &Path,
    log_file: &Path,
    dns_name: &str,
) -> String {
    format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$*\" >> '{log}'\n\
         case \"$1\" in\n\
           status)\n\
             if [ ! -f '{started}' ]; then\n\
               printf 'failed to connect to local Tailscale service; is Tailscale running?\\n' >&2\n\
               exit 1\n\
             fi\n\
             read -r st < '{state}'\n\
             if [ \"$st\" = \"NoState\" ]; then\n\
               printf 'Running\\n' > '{state}'\n\
             fi\n\
             printf '%s\\n' '{{\"BackendState\":\"'\"$st\"'\",\"Self\":{{\"DNSName\":\"{dns}.\"}},\"CurrentTailnet\":{{\"Name\":\"tail1.ts.net\",\"MagicDNSEnabled\":true}},\"CertDomains\":[\"{dns}\"]}}'\n\
             ;;\n\
           up) printf 'Running\\n' > '{state}' ;;\n\
           lock) printf '%s\\n' '{{\"Enabled\":false}}' ;;\n\
           serve)\n\
             if [ \"$2\" = \"status\" ]; then printf '%s\\n' '{{}}'; fi\n\
             ;;\n\
         esac\n",
        log = log_file.display(),
        started = started.display(),
        state = state_file.display(),
        dns = dns_name,
    )
}

struct StubInstallServer {
    addr: std::net::SocketAddr,
    response: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StubInstallServer {
    fn start(status: &str, extra_headers: &str, body: &[u8]) -> Self {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind stub installer");
        let addr = listener.local_addr().expect("stub installer addr");
        let response = Arc::new(Mutex::new(Self::encode(status, extra_headers, body)));
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (resp_t, hits_t, stop_t) = (response.clone(), hits.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            for incoming in listener.incoming() {
                if stop_t.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = incoming else {
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                let mut req = [0u8; 4096];
                let mut total = 0;
                while total < req.len() {
                    match stream.read(&mut req[total..]) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            total += n;
                            if req[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                if total == 0 && stop_t.load(Ordering::SeqCst) {
                    break;
                }
                hits_t.fetch_add(1, Ordering::SeqCst);
                let payload = resp_t.lock().unwrap().clone();
                let _ = stream.write_all(&payload);
                let _ = stream.flush();
            }
        });
        Self { addr, response, hits, stop, handle: Some(handle) }
    }

    fn encode(status: &str, extra_headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn set_response(&self, status: &str, extra_headers: &str, body: &[u8]) {
        *self.response.lock().unwrap() = Self::encode(status, extra_headers, body);
    }

    fn url(&self) -> String {
        format!("http://{}/install.sh", self.addr)
    }

    fn hits(&self) -> usize {
        self.hits.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for StubInstallServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[tokio::test]
async fn setup_tailscale_autoinstalls_macos_homebrew_and_respects_guards() {
    // 1. Missing tailscale on PATH; brew lives in a non-PATH fallback dir and drops tailscale +
    //    tailscaled there (unreachable -> brew services start -> NeedsLogin -> tailscale up -> serve).
    let tmp = TempDir::new().expect("tempdir");
    let empty_bin = tmp.path().join("empty_bin");
    let brew_prefix = tmp.path().join("opt/homebrew/bin");
    fs::create_dir_all(&brew_prefix).unwrap();
    let staged_ts = tmp.path().join("staged_tailscale");
    let started = tmp.path().join("started");
    let ts_state = tmp.path().join("ts.state");
    let ts_log = tmp.path().join("ts.log");
    let brew_log = tmp.path().join("brew.log");
    fs::write(&ts_state, "NeedsLogin\n").unwrap();
    write_exec(
        &staged_ts,
        &render_stateful_tailscale_stub(&started, &ts_state, &ts_log, "mac-new.tail1.ts.net"),
    );
    write_exec(
        &brew_prefix.join("brew"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             if [ \"$1\" = \"install\" ] && [ \"$2\" = \"tailscale\" ]; then\n\
               /bin/cp '{staged}' '{prefix}/tailscale'\n\
               /bin/chmod 755 '{prefix}/tailscale'\n\
               printf '#!/bin/sh\\nexit 0\\n' > '{prefix}/tailscaled'\n\
               /bin/chmod 755 '{prefix}/tailscaled'\n\
               exit 0\n\
             fi\n\
             if [ \"$1\" = \"services\" ] && [ \"$2\" = \"start\" ] && [ \"$3\" = \"tailscale\" ]; then\n\
               : > '{started}'\n\
               exit 0\n\
             fi\n\
             exit 2\n",
            log = brew_log.display(),
            staged = staged_ts.display(),
            prefix = brew_prefix.display(),
            started = started.display(),
        ),
    );

    let port = unused_loopback_port();
    let mut env = test_env(&tmp, ServicePlatform::MacOs, &empty_bin);
    env.tailscale_fallback_bin_dirs = vec![brew_prefix.clone()];
    env.tailscale_start_timeout = Duration::from_secs(2);

    // 1a. Existing Tailscale.app without executable CLI must never trigger brew install.
    fs::create_dir_all(&env.macos_tailscale_app).unwrap();
    let err_app = setup_tailscale_async(&env, &TailscaleOpts { port: Some(port), ..Default::default() })
        .await
        .expect_err("existing Tailscale.app must not auto-install brew formula");
    assert!(err_app.contains("Enable CLI integration"), "got: {err_app}");
    assert!(!brew_log.exists(), "brew must not run over existing Tailscale.app");
    fs::remove_dir_all(&env.macos_tailscale_app).unwrap();

    // 1b. Running as root on macOS must fail closed without calling brew.
    env.euid = 0;
    let err_root = setup_tailscale_async(&env, &TailscaleOpts { port: Some(port), ..Default::default() })
        .await
        .expect_err("root macOS must not run brew");
    assert!(err_root.contains("root") && err_root.contains("brew install tailscale"), "{err_root}");
    assert!(!brew_log.exists(), "brew must not run as root");
    env.euid = 501;

    // 1c. Auto-install -> re-discover in fallback dir -> autostart -> tailscale up -> serve.
    let rep = setup_tailscale_async(&env, &TailscaleOpts { port: Some(port), ..Default::default() })
        .await
        .expect("macos brew auto-install and setup");
    assert_eq!(rep.https_url, "https://mac-new.tail1.ts.net");
    assert_eq!(
        fs::read_to_string(&brew_log).unwrap(),
        "install tailscale\nservices start tailscale\n"
    );
    let ts_calls = fs::read_to_string(&ts_log).unwrap();
    assert!(ts_calls.lines().any(|l| l == "up"), "expected tailscale up in:\n{ts_calls}");
    assert!(
        ts_calls.lines().any(|l| l.starts_with("serve --bg --https=443 ")),
        "expected tailscale serve in:\n{ts_calls}"
    );

    // 2. Already installed: brew is NEVER called again.
    fs::remove_file(&brew_log).unwrap();
    let rep2 = setup_tailscale_async(&env, &TailscaleOpts { port: Some(port), ..Default::default() })
        .await
        .expect("already installed rerun");
    assert_eq!(rep2.https_url, "https://mac-new.tail1.ts.net");
    assert!(!brew_log.exists(), "installer must never run when tailscale is already present");

    // 3. Installer succeeds without dropping a binary, and installer fails non-zero.
    for (script, expected_substr) in [
        ("#!/bin/sh\nexit 0\n", "no executable 'tailscale' binary was found"),
        ("#!/bin/sh\nprintf 'bottle fetch failed\\n' >&2\nexit 7\n", "exit 7: bottle fetch failed"),
    ] {
        let case_tmp = TempDir::new().expect("tempdir");
        let bin = case_tmp.path().join("bin");
        let case_env = test_env(&case_tmp, ServicePlatform::MacOs, &bin);
        write_exec(&bin.join("brew"), script);
        let err = setup_tailscale_async(
            &case_env,
            &TailscaleOpts { port: Some(unused_loopback_port()), ..Default::default() },
        )
        .await
        .expect_err("broken brew install must fail closed");
        assert!(err.contains(expected_substr), "expected {expected_substr:?} in: {err}");
        let cfg = case_env
            .home
            .as_ref()
            .unwrap()
            .join("Library/Application Support/impromptu/config.toml");
        assert!(!cfg.exists(), "failed install must not write config.toml");
    }
}

#[tokio::test]
async fn setup_tailscale_autoinstalls_linux_script_and_fails_closed() {
    let tmp = TempDir::new().expect("tempdir");
    let bin = tmp.path().join("bin");
    let staged_ts = tmp.path().join("staged_tailscale");
    let started = tmp.path().join("started");
    let ts_state = tmp.path().join("ts.state");
    let ts_log = tmp.path().join("ts.log");
    let sudo_log = tmp.path().join("sudo.log");
    let sudo_mode = tmp.path().join("sudo.mode");
    let sh_log = tmp.path().join("sh.log");
    let script_path_log = tmp.path().join("script.path");
    let script_mode_log = tmp.path().join("script.mode");
    let systemctl_log = tmp.path().join("systemctl.log");

    let mut env = test_env(&tmp, ServicePlatform::Linux, &bin);
    env.tailscale_start_timeout = Duration::from_secs(2);
    let cfg_path = env.home.as_ref().unwrap().join(".config/impromptu/config.toml");
    fs::write(&ts_state, "NeedsLogin\n").unwrap();
    write_exec(
        &staged_ts,
        &render_stateful_tailscale_stub(&started, &ts_state, &ts_log, "lin-new.tail1.ts.net"),
    );
    write_exec(
        &bin.join("sh"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$1\" >> '{sh_log}'\n\
             printf '%s' \"$1\" > '{path_log}'\n\
             /bin/ls -l \"$1\" > '{mode_log}'\n\
             exec /bin/sh \"$@\"\n",
            sh_log = sh_log.display(),
            path_log = script_path_log.display(),
            mode_log = script_mode_log.display(),
        ),
    );
    write_exec(
        &bin.join("systemctl"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n: > '{}'\nexit 0\n",
            systemctl_log.display(),
            started.display(),
        ),
    );

    let install_script = format!(
        "#!/bin/sh\nset -eu\n/bin/cp '{staged}' '{dest}'\n/bin/chmod 755 '{dest}'\n",
        staged = staged_ts.display(),
        dest = bin.join("tailscale").display(),
    );
    let server = StubInstallServer::start("200 OK", "", install_script.as_bytes());
    env.tailscale_install_url_override = Some(server.url());
    let port = unused_loopback_port();
    let opts = TailscaleOpts { port: Some(port), ..Default::default() };

    // 1. Non-root, non-TTY, missing sudo -> fail closed immediately with 0 HTTP hits.
    let err_no_sudo = setup_tailscale_async(&env, &opts).await.expect_err("missing sudo");
    assert!(err_no_sudo.contains("'sudo' in PATH"), "got: {err_no_sudo}");
    assert!(
        err_no_sudo.contains("curl -fsSL https://tailscale.com/install.sh | sh"),
        "got: {err_no_sudo}"
    );
    assert_eq!(server.hits(), 0);
    assert!(!cfg_path.exists());

    // 2. Non-root, non-TTY, sudo requires password (would sleep 60s without -n) -> fail fast.
    write_exec(
        &bin.join("sudo"),
        &format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{log}'\n\
             read -r m < '{mode}'\n\
             if [ \"$1\" = \"-n\" ]; then\n\
               shift\n\
               if [ \"$m\" = \"nopasswd\" ]; then\n\
                 if [ \"$1\" = \"true\" ]; then exit 0; fi\n\
                 exec \"$@\"\n\
               fi\n\
               printf 'sudo: a password is required\\n' >&2\n\
               exit 1\n\
             fi\n\
             if [ \"$m\" = \"tty_ok\" ]; then\n\
               exec \"$@\"\n\
             fi\n\
             /bin/sleep 60\n\
             exit 1\n",
            log = sudo_log.display(),
            mode = sudo_mode.display(),
        ),
    );
    fs::write(&sudo_mode, "need_pw\n").unwrap();
    let t0 = std::time::Instant::now();
    let err_pw = tokio::time::timeout(Duration::from_secs(5), setup_tailscale_async(&env, &opts))
        .await
        .expect("must not hang on sudo password prompt")
        .expect_err("password-required sudo must fail closed non-interactively");
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(err_pw.contains("passwordless sudo"), "got: {err_pw}");
    assert!(err_pw.contains("curl -fsSL https://tailscale.com/install.sh | sh"), "got: {err_pw}");
    assert_eq!(fs::read_to_string(&sudo_log).unwrap(), "-n true\n");
    assert_eq!(server.hits(), 0);
    assert!(!sh_log.exists());
    assert!(!cfg_path.exists());

    // 3. Bad downloads (HTML without #!, HTTP 500, oversized > 1 MiB, disallowed redirect)
    //    never execute sh or write config.toml.
    fs::write(&sudo_mode, "nopasswd\n").unwrap();
    let mut oversized = b"#!/bin/sh\n".to_vec();
    oversized.resize(1024 * 1024 + 16, b'#');
    let bad_cases: [(&str, &str, &[u8], &str); 4] = [
        ("200 OK", "", b"<html>not a script</html>", "#!"),
        ("500 Internal Server Error", "", b"boom", "HTTP 500"),
        ("200 OK", "", &oversized, "1 MiB"),
        (
            "302 Found",
            "Location: http://example.invalid/evil.sh\r\n",
            b"",
            "disallowed installer URL",
        ),
    ];
    for (status, hdrs, body, expected) in bad_cases {
        server.set_response(status, hdrs, body);
        let err = setup_tailscale_async(&env, &opts).await.expect_err("bad download must fail");
        assert!(err.contains(expected), "expected {expected:?} in: {err}");
        assert!(!sh_log.exists(), "sh must never execute invalid payload ({expected})");
        assert!(!cfg_path.exists());
    }

    // 4. Passwordless sudo -n: fetches once, writes 0600 temp script, installs, cleans temp file,
    //    starts tailscaled, runs tailscale up, and configures serve.
    server.set_response("200 OK", "", install_script.as_bytes());
    let hits_before = server.hits();
    fs::remove_file(&sudo_log).unwrap();
    let rep = setup_tailscale_async(&env, &opts).await.expect("linux sudo -n auto-install");
    assert_eq!(rep.https_url, "https://lin-new.tail1.ts.net");
    assert_eq!(server.hits(), hits_before + 1);
    assert_eq!(fs::read_to_string(&sh_log).unwrap().lines().count(), 1);
    let mode_line = fs::read_to_string(&script_mode_log).unwrap();
    assert!(mode_line.starts_with("-rw-------"), "expected 0600 temp script, got: {mode_line}");
    let executed_script = PathBuf::from(fs::read_to_string(&script_path_log).unwrap());
    assert!(!executed_script.exists(), "temp installer script must be removed after execution");
    let sudo_lines: Vec<String> =
        fs::read_to_string(&sudo_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(sudo_lines.len(), 2, "got: {sudo_lines:?}");
    assert_eq!(sudo_lines[0], "-n true");
    assert!(sudo_lines[1].starts_with(&format!("-n {} ", bin.join("sh").display())));
    assert_eq!(fs::read_to_string(&systemctl_log).unwrap(), "start tailscaled\n");
    assert!(fs::read_to_string(&ts_log).unwrap().lines().any(|l| l == "up"));

    // 5. Already installed: zero new HTTP hits, zero sudo/sh calls.
    fs::remove_file(&sudo_log).unwrap();
    fs::remove_file(&sh_log).unwrap();
    let hits_installed = server.hits();
    let rep2 = setup_tailscale_async(&env, &opts).await.expect("already installed rerun");
    assert_eq!(rep2.https_url, "https://lin-new.tail1.ts.net");
    assert_eq!(server.hits(), hits_installed);
    assert!(!sudo_log.exists());
    assert!(!sh_log.exists());

    // 6. Root (euid == 0): skips sudo completely and drains fresh post-install NoState -> Running.
    fs::remove_file(bin.join("tailscale")).unwrap();
    fs::write(&ts_state, "NoState\n").unwrap();
    env.euid = 0;
    let rep_root = setup_tailscale_async(&env, &opts).await.expect("linux root auto-install");
    assert_eq!(rep_root.https_url, "https://lin-new.tail1.ts.net");
    assert!(!sudo_log.exists(), "root must never invoke sudo");
    assert_eq!(fs::read_to_string(&sh_log).unwrap().lines().count(), 1);

    // 7. Interactive TTY with password-required sudo: invokes `sudo <sh> <script>` after `-n true`.
    fs::remove_file(bin.join("tailscale")).unwrap();
    fs::remove_file(&sh_log).unwrap();
    fs::write(&sudo_mode, "tty_ok\n").unwrap();
    env.euid = 501;
    env.stdin_is_tty = true;
    let rep_tty = setup_tailscale_async(&env, &opts).await.expect("linux tty sudo auto-install");
    assert_eq!(rep_tty.https_url, "https://lin-new.tail1.ts.net");
    let tty_lines: Vec<String> =
        fs::read_to_string(&sudo_log).unwrap().lines().map(str::to_string).collect();
    assert_eq!(tty_lines.len(), 2, "got: {tty_lines:?}");
    assert_eq!(tty_lines[0], "-n true");
    assert!(tty_lines[1].starts_with(&format!("{} ", bin.join("sh").display())));
}

#[test]
fn imp_up_tailscale_cli_autoinstall_and_shorthand_e2e() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let cfg = tmp.path().join("cfg");
    let state_dir = tmp.path().join("state");
    let bin = tmp.path().join("bin");
    let no_app = tmp.path().join("no-tailscale.app");
    for d in [&home, &cfg, &state_dir, &bin] {
        fs::create_dir_all(d).unwrap();
    }
    let staged_ts = tmp.path().join("staged_tailscale");
    let started = tmp.path().join("started");
    let ts_state = tmp.path().join("ts.state");
    let ts_log = tmp.path().join("ts.log");
    let install_log = tmp.path().join("install.log");
    fs::write(&ts_state, "NeedsLogin\n").unwrap();
    write_exec(
        &staged_ts,
        &render_stateful_tailscale_stub(&started, &ts_state, &ts_log, "cli-inst.tail1.ts.net"),
    );

    let install_script = format!(
        "#!/bin/sh\nset -eu\nprintf 'installed\\n' >> '{log}'\n/bin/cp '{staged}' '{dest}'\n/bin/chmod 755 '{dest}'\n",
        log = install_log.display(),
        staged = staged_ts.display(),
        dest = bin.join("tailscale").display(),
    );
    let server = StubInstallServer::start("200 OK", "", install_script.as_bytes());
    let imp = common::find_imp_binary();
    let port = unused_loopback_port();
    let port_s = port.to_string();
    let mk = || {
        let mut cmd = Command::new(&imp);
        cmd.env("HOME", &home)
            .env("XDG_CONFIG_HOME", &cfg)
            .env("XDG_STATE_HOME", &state_dir)
            .env("PATH", &bin)
            .env("NO_COLOR", "1")
            .env("IMP_TAILSCALE_APP", &no_app)
            .env("IMP_TAILSCALE_BIN_DIRS", "")
            .env("IMP_TAILSCALE_INSTALL_URL", server.url())
            .env("IMP_TAILSCALE_SOCKETS", "")
            .env("IMP_TAILSCALE_PROC_DIR", "")
            .env("IMP_TAILSCALE_START_TIMEOUT_MS", "2000")
            .env("IMP_TAILSCALE_START_RETRY_MS", "20")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_UI_TOKEN")
            .env_remove("IMP_UI_AUTH_TOKEN")
            .stdin(std::process::Stdio::null());
        cmd
    };

    if cfg!(target_os = "macos") {
        let missing_brew = mk()
            .args(["up", "--tailscale", "--init-only", "--port", &port_s])
            .output()
            .unwrap();
        assert!(!missing_brew.status.success());
        let err = String::from_utf8_lossy(&missing_brew.stderr);
        assert!(err.contains("brew install tailscale"), "got: {err}");
        assert!(err.contains("https://tailscale.com/download/mac"), "got: {err}");

        write_exec(
            &bin.join("brew"),
            &format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"install\" ] && [ \"$2\" = \"tailscale\" ]; then\n\
                   printf 'installed\\n' >> '{log}'\n\
                   /bin/cp '{staged}' '{bin}/tailscale'\n\
                   /bin/chmod 755 '{bin}/tailscale'\n\
                   printf '#!/bin/sh\\nexit 0\\n' > '{bin}/tailscaled'\n\
                   /bin/chmod 755 '{bin}/tailscaled'\n\
                   exit 0\n\
                 fi\n\
                 if [ \"$1\" = \"services\" ] && [ \"$2\" = \"start\" ] && [ \"$3\" = \"tailscale\" ]; then\n\
                   : > '{started}'\n\
                   exit 0\n\
                 fi\n\
                 exit 2\n",
                log = install_log.display(),
                staged = staged_ts.display(),
                bin = bin.display(),
                started = started.display(),
            ),
        );
    } else {
        write_exec(&bin.join("sh"), "#!/bin/sh\nexec /bin/sh \"$@\"\n");
        write_exec(
            &bin.join("systemctl"),
            &format!("#!/bin/sh\n: > '{}'\nexit 0\n", started.display()),
        );
        let sudo_log = tmp.path().join("sudo.log");
        let sudo_mode = tmp.path().join("sudo.mode");
        if impromptu_store_http::current_euid() != 0 {
            let t0 = std::time::Instant::now();
            let no_sudo = mk()
                .args(["up", "--tailscale", "--init-only", "--port", &port_s])
                .output()
                .unwrap();
            assert!(!no_sudo.status.success());
            assert!(t0.elapsed() < Duration::from_secs(10));
            let err = String::from_utf8_lossy(&no_sudo.stderr);
            assert!(err.contains("curl -fsSL https://tailscale.com/install.sh | sh"), "{err}");
            assert_eq!(server.hits(), 0);
        }

        write_exec(
            &bin.join("sudo"),
            &format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{log}'\n\
                 read -r m < '{mode}'\n\
                 if [ \"$1\" = \"-n\" ]; then\n\
                   shift\n\
                   if [ \"$m\" = \"nopasswd\" ]; then\n\
                     if [ \"$1\" = \"true\" ]; then exit 0; fi\n\
                     exec \"$@\"\n\
                   fi\n\
                   exit 1\n\
                 fi\n\
                 /bin/sleep 60\n\
                 exit 1\n",
                log = sudo_log.display(),
                mode = sudo_mode.display(),
            ),
        );
        if impromptu_store_http::current_euid() != 0 {
            fs::write(&sudo_mode, "need_pw\n").unwrap();
            let t0 = std::time::Instant::now();
            let need_pw = mk()
                .args(["up", "--tailscale", "--init-only", "--port", &port_s])
                .output()
                .unwrap();
            assert!(!need_pw.status.success());
            assert!(t0.elapsed() < Duration::from_secs(10));
            let err = String::from_utf8_lossy(&need_pw.stderr);
            assert!(err.contains("passwordless sudo"), "got: {err}");
            assert_eq!(fs::read_to_string(&sudo_log).unwrap(), "-n true\n");
            assert_eq!(server.hits(), 0);
        }
        fs::write(&sudo_mode, "nopasswd\n").unwrap();
    }

    // 1. `--dry-run --json` never installs Tailscale.
    let dry = mk()
        .args(["up", "--tailscale", "--init-only", "--dry-run", "--json", "--port", &port_s])
        .output()
        .unwrap();
    assert!(dry.status.success(), "{}", String::from_utf8_lossy(&dry.stderr));
    assert!(!install_log.exists(), "--dry-run must never install tailscale");
    assert_eq!(server.hits(), 0);

    // 2. Text mode `imp up --tailscale` installs once, prints progress, starts daemon, logs in, serves.
    let first = mk()
        .args(["up", "--tailscale", "--init-only", "--port", &port_s])
        .output()
        .unwrap();
    assert!(first.status.success(), "{}", String::from_utf8_lossy(&first.stderr));
    let first_err = String::from_utf8_lossy(&first.stderr);
    assert!(
        first_err.contains("tailscale not found — installing Tailscale"),
        "expected install progress on stderr, got: {first_err}"
    );
    assert_eq!(fs::read_to_string(&install_log).unwrap(), "installed\n");
    assert!(started.exists(), "expected tailscaled autostart after install");
    let ts_calls = fs::read_to_string(&ts_log).unwrap();
    assert!(ts_calls.lines().any(|l| l == "up"), "expected tailscale up in:\n{ts_calls}");
    assert!(ts_calls.lines().any(|l| l.starts_with("serve --bg --https=443 ")));

    // 3. Already installed via `imp up tailscale` shorthand: never re-invokes installer.
    let second = mk()
        .args(["up", "tailscale", "--init-only", "--json", "--port", &port_s])
        .output()
        .unwrap();
    assert!(second.status.success(), "{}", String::from_utf8_lossy(&second.stderr));
    let second_json: Value = serde_json::from_slice(&second.stdout).expect("valid JSON");
    assert_eq!(second_json["https_url"], "https://cli-inst.tail1.ts.net");
    assert!(String::from_utf8_lossy(&second.stderr).trim().is_empty());
    assert_eq!(fs::read_to_string(&install_log).unwrap(), "installed\n");

    // 4. Fresh missing binary via `imp up tailscale --json`: installs silently with clean JSON.
    fs::remove_file(bin.join("tailscale")).unwrap();
    let third = mk()
        .args(["up", "tailscale", "--init-only", "--json", "--port", &port_s])
        .output()
        .unwrap();
    assert!(third.status.success(), "{}", String::from_utf8_lossy(&third.stderr));
    let third_json: Value = serde_json::from_slice(&third.stdout).expect("valid JSON");
    assert_eq!(third_json["https_url"], "https://cli-inst.tail1.ts.net");
    assert!(
        String::from_utf8_lossy(&third.stderr).trim().is_empty(),
        "expected clean stderr in --json mode, got: {}",
        String::from_utf8_lossy(&third.stderr)
    );
    assert_eq!(fs::read_to_string(&install_log).unwrap(), "installed\ninstalled\n");
}
