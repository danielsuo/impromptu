//! Hermetic tests for `imp pair` (`create`, `list`, `revoke`, `--open`, `--qr`, `--native-qr`,
//! `--json`) against `0600` `<auth_dir>/devices.db` and alongside a live `imp ui` server.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::pair::{PairArgs, PairScopeArg, PairSubcommand};
use impromptu::{AgentCli, EngineCommand};
use serde_json::Value;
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

#[test]
fn cli_pair_parses_flags_and_subcommands_and_rejects_invalid_args() {
    let default_pair = AgentCli::try_parse_from(["imp", "pair"]).expect("parse imp pair");
    assert_eq!(
        default_pair.command,
        Some(EngineCommand::Pair(PairArgs {
            command: None,
            scope: PairScopeArg::Owner,
            ttl: 300,
            label: None,
            native_qr: false,
            qr: false,
            open: false,
            json: false,
        }))
    );

    let full_pair = AgentCli::try_parse_from([
        "imp",
        "pair",
        "--scope",
        "read-only",
        "--ttl",
        "120",
        "--label",
        "iPhone",
        "--native-qr",
        "--qr",
        "--open",
        "--json",
    ])
    .expect("parse imp pair full");
    assert_eq!(
        full_pair.command,
        Some(EngineCommand::Pair(PairArgs {
            command: None,
            scope: PairScopeArg::ReadOnly,
            ttl: 120,
            label: Some("iPhone".into()),
            native_qr: true,
            qr: true,
            open: true,
            json: true,
        }))
    );

    // Alias `read_only` also accepted for cross-spec consistency.
    let alias_pair = AgentCli::try_parse_from(["imp", "pair", "--scope", "read_only"])
        .expect("parse read_only alias");
    match alias_pair.command {
        Some(EngineCommand::Pair(a)) => assert_eq!(a.scope, PairScopeArg::ReadOnly),
        other => panic!("unexpected command: {other:?}"),
    }

    let list_cmd =
        AgentCli::try_parse_from(["imp", "pair", "list", "--json"]).expect("parse imp pair list");
    assert_eq!(
        list_cmd.command,
        Some(EngineCommand::Pair(PairArgs {
            command: Some(PairSubcommand::List { json: true }),
            ..PairArgs::default()
        }))
    );

    let revoke_one = AgentCli::try_parse_from(["imp", "pair", "revoke", "dev_0123", "--json"])
        .expect("parse imp pair revoke <id>");
    assert_eq!(
        revoke_one.command,
        Some(EngineCommand::Pair(PairArgs {
            command: Some(PairSubcommand::Revoke {
                device_id: Some("dev_0123".into()),
                all: false,
                json: true,
            }),
            ..PairArgs::default()
        }))
    );

    let revoke_all =
        AgentCli::try_parse_from(["imp", "pair", "revoke", "--all"]).expect("parse revoke --all");
    assert_eq!(
        revoke_all.command,
        Some(EngineCommand::Pair(PairArgs {
            command: Some(PairSubcommand::Revoke {
                device_id: None,
                all: true,
                json: false,
            }),
            ..PairArgs::default()
        }))
    );

    // Invalid TTLs and invalid revoke flag combos rejected fail-closed.
    assert!(AgentCli::try_parse_from(["imp", "pair", "--ttl", "0"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "pair", "--ttl", "3601"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "pair", "revoke"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "pair", "revoke", "dev_abc", "--all"]).is_err());
}

#[test]
fn imp_pair_offline_qr_suppression_json_no_cleartext_and_open_safety() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();

    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let store_path = xdg_state.join("impromptu/store.db");
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\nbase_path = \"/imp\"\ndevice_auth = true\npublic_url = \"https://studio.tail1234.ts.net/imp\"\n",
            store_path.display()
        ),
    )
    .unwrap();

    let imp = common::find_imp_binary();

    // 1. Non-TTY default suppresses UTF-8 half-block QR while printing Tailscale hint, URL, 8-char code & expiry.
    let out_text = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--ttl", "180", "--label", "Phone"])
        .output()
        .expect("run imp pair");
    assert!(
        out_text.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_text.stderr)
    );
    let stdout_text = String::from_utf8_lossy(&out_text.stdout);
    assert!(
        !stdout_text.contains('█') && !stdout_text.contains('▀') && !stdout_text.contains('▄'),
        "non-TTY output must suppress QR blocks unless --qr: {stdout_text}"
    );
    assert!(stdout_text.contains("Tailscale"), "expected Tailscale hint: {stdout_text}");
    assert!(
        stdout_text.contains("https://studio.tail1234.ts.net/imp"),
        "expected public URL: {stdout_text}"
    );
    assert!(!stdout_text.contains("?code="), "must never emit ?code=: {stdout_text}");
    assert!(stdout_text.contains("180s") || stdout_text.contains("3m"), "expected expiry: {stdout_text}");

    // 2. Explicit `--qr` renders compact Unicode half-block QR even on non-TTY.
    let out_qr = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--qr"])
        .output()
        .expect("run imp pair --qr");
    assert!(out_qr.status.success(), "stderr: {}", String::from_utf8_lossy(&out_qr.stderr));
    let stdout_qr = String::from_utf8_lossy(&out_qr.stdout);
    assert!(
        stdout_qr.contains('█') && (stdout_qr.contains('▀') || stdout_qr.contains('▄')),
        "expected half-block QR with --qr: {stdout_qr}"
    );
    assert!(!stdout_qr.contains("?code="));

    // 3. `--json` returns unified `#code=` web_pair_url and native `impromptu://pair` qr_uri,
    //    and leaves ZERO cleartext secrets in `0600` devices.db.
    let out_json = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--scope", "read-only", "--native-qr", "--json"])
        .output()
        .expect("run imp pair --json");
    assert!(
        out_json.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_json.stderr)
    );
    let val: Value = serde_json::from_slice(&out_json.stdout).expect("pair json");
    let code = val["code"].as_str().expect("8-char code");
    let qr_code = val["qr_code"].as_str().expect("qr_code");
    let web_url = val["web_pair_url"].as_str().expect("web_pair_url");
    let qr_uri = val["qr_uri"].as_str().expect("qr_uri");
    assert_eq!(code.len(), 9, "expected XXXX-XXXX short code, got {code}");
    assert_eq!(&code[4..5], "-");
    assert_eq!(
        web_url,
        format!("https://studio.tail1234.ts.net/imp/pair#code={qr_code}")
    );
    assert!(!web_url.contains("?code="));
    assert!(qr_uri.starts_with("impromptu://pair?v=1&"));
    assert_eq!(val["qr_payload_kind"], "native");
    assert_eq!(val["scopes"], serde_json::json!(["read_only"]));

    let auth_dir = xdg_cfg.join("impromptu/auth");
    let db_path = auth_dir.join("devices.db");
    assert_eq!(fs::metadata(&auth_dir).unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&db_path).unwrap().permissions().mode() & 0o777, 0o600);
    let db_raw = fs::read_to_string(&db_path).expect("read devices.db");
    assert!(!db_raw.contains(qr_code), "devices.db leaked cleartext qr_code");
    assert!(!db_raw.contains(code), "devices.db leaked cleartext short code");
    let compact_code = code.replace('-', "");
    assert!(!db_raw.contains(&compact_code), "devices.db leaked compact short code");

    // 4. `--open` without any browser opener / headless env fails cleanly with instructions and zero secret leak.
    let empty_bin = tmp.path().join("empty_bin");
    fs::create_dir_all(&empty_bin).unwrap();
    let out_open_fail = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &empty_bin)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        .args(["pair", "--open"])
        .output()
        .expect("run imp pair --open without opener");
    assert!(!out_open_fail.status.success(), "expected --open without opener to fail cleanly");
    let open_fail_out = String::from_utf8_lossy(&out_open_fail.stdout);
    let open_fail_err = String::from_utf8_lossy(&out_open_fail.stderr);
    assert!(
        open_fail_out.contains("http://127.0.0.1:7742/imp/pair")
            || open_fail_err.contains("http://127.0.0.1:7742/imp/pair"),
        "expected manual URL instructions; stdout={open_fail_out} stderr={open_fail_err}"
    );
    assert!(!open_fail_err.contains("#code="), "stderr must not leak secret fragment");
    assert!(!open_fail_err.contains("?code="), "stderr must not leak secret query");

    // 5. `--open` with stubbed browser opener passes ONLY the secret-free `/pair` URL in argv.
    let stub_bin = tmp.path().join("opener_bin");
    let open_log = tmp.path().join("opener.log");
    let opener_name = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    write_exec(
        &stub_bin.join(opener_name),
        &format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexit 0\n", open_log.display()),
    );
    let out_open_ok = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .env("DISPLAY", ":99")
        .args(["pair", "--open", "--json"])
        .output()
        .expect("run imp pair --open with stub");
    assert!(
        out_open_ok.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_open_ok.stderr)
    );
    let open_val: Value = serde_json::from_slice(&out_open_ok.stdout).expect("open json");
    let open_qr_code = open_val["qr_code"].as_str().unwrap();
    let open_short = open_val["code"].as_str().unwrap();
    let opener_argv = fs::read_to_string(&open_log).expect("opener log");
    assert_eq!(opener_argv.trim(), "http://127.0.0.1:7742/imp/pair");
    assert!(!opener_argv.contains(open_qr_code), "opener argv leaked qr_code");
    assert!(!opener_argv.contains(open_short), "opener argv leaked short code");
    assert!(!opener_argv.contains("#code="), "opener argv must not carry #code=");
    assert!(!opener_argv.contains("?code="), "opener argv must not carry ?code=");
}

#[tokio::test]
async fn imp_pair_list_and_revoke_work_live_with_running_ui_server() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(xdg_state.join("impromptu")).unwrap();

    let auth_dir = xdg_cfg.join("impromptu/auth");
    let store_path = xdg_state.join("impromptu/store.db");
    let cfg_path = xdg_cfg.join("impromptu/config.toml");

    // Start a real in-process `impromptu_ui` server with device_auth enabled on an ephemeral port.
    impromptu::register_oss_builtins();
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let mut ui_cfg = impromptu_ui::ServerConfig::new(&store_path);
    ui_cfg.bind = "127.0.0.1".into();
    ui_cfg.port = 0;
    ui_cfg.device_auth = true;
    ui_cfg.auth_dir = Some(auth_dir.clone());
    let server = impromptu_ui::start_server(ui_cfg).await.expect("start ui server");
    let addr = server.addr();

    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = {}\ndevice_auth = true\nauth_dir = \"{}\"\n",
            store_path.display(),
            addr.port(),
            auth_dir.display(),
        ),
    )
    .unwrap();

    let imp = common::find_imp_binary();

    // 1. Mint two pairing offers via `imp pair --json` while `imp ui` is running.
    let mint = |label: &str| -> Value {
        let out = Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .args(["pair", "--label", label, "--json"])
            .output()
            .expect("run imp pair --json");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).expect("parse pair json")
    };
    let offer1 = mint("Desktop");
    let offer2 = mint("Phone");

    // 2. Redeem both via live `POST /api/auth/pair/web` on the running server.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let mut cookies = Vec::new();
    let mut dev_ids = Vec::new();
    for (offer, lbl) in [(&offer1, "Desktop"), (&offer2, "Phone")] {
        let resp = client
            .post(format!("{origin}/api/auth/pair/web"))
            .header("Origin", &origin)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "code": offer["code"],
                "device_label": lbl,
                "platform": "linux_web",
            }))
            .send()
            .await
            .expect("pair/web post");
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        let set_cookie = resp
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .expect("Set-Cookie header")
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body: Value = resp.json().await.expect("pair/web json");
        dev_ids.push(body["device_id"].as_str().unwrap().to_string());
        cookies.push(set_cookie);
    }

    // Confirm device 1 cookie authenticates against the live server.
    let ok_resp = client
        .get(format!("{origin}/api/auth/devices"))
        .header(reqwest::header::COOKIE, &cookies[0])
        .send()
        .await
        .expect("authed devices");
    assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);

    // 3. `imp pair list --json` reports both devices.
    let list_out = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "list", "--json"])
        .output()
        .expect("run imp pair list");
    assert!(list_out.status.success(), "stderr: {}", String::from_utf8_lossy(&list_out.stderr));
    let list_val: Value = serde_json::from_slice(&list_out.stdout).expect("list json");
    let devices = list_val["devices"].as_array().expect("devices array");
    assert_eq!(devices.len(), 2);

    // 4. `imp pair revoke <dev1> --json` immediately revokes device 1 on the live server.
    let rev1_out = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "revoke", &dev_ids[0], "--json"])
        .output()
        .expect("run imp pair revoke <id>");
    assert!(rev1_out.status.success(), "stderr: {}", String::from_utf8_lossy(&rev1_out.stderr));
    let rev1_val: Value = serde_json::from_slice(&rev1_out.stdout).expect("revoke json");
    assert_eq!(rev1_val["ok"], true);
    assert_eq!(rev1_val["revoked_count"], 1);

    let denied1 = client
        .get(format!("{origin}/api/auth/devices"))
        .header(reqwest::header::COOKIE, &cookies[0])
        .send()
        .await
        .expect("revoked device 1 request");
    assert_eq!(denied1.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Device 2 is still active until `--all`.
    let still_ok2 = client
        .get(format!("{origin}/api/auth/devices"))
        .header(reqwest::header::COOKIE, &cookies[1])
        .send()
        .await
        .expect("active device 2 request");
    assert_eq!(still_ok2.status(), reqwest::StatusCode::OK);

    // 5. `imp pair revoke --all --json` revokes remaining active devices.
    let rev_all_out = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "revoke", "--all", "--json"])
        .output()
        .expect("run imp pair revoke --all");
    assert!(
        rev_all_out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rev_all_out.stderr)
    );
    let rev_all_val: Value = serde_json::from_slice(&rev_all_out.stdout).expect("revoke all json");
    assert_eq!(rev_all_val["revoked_count"], 1);

    let denied2 = client
        .get(format!("{origin}/api/auth/devices"))
        .header(reqwest::header::COOKIE, &cookies[1])
        .send()
        .await
        .expect("revoked device 2 request");
    assert_eq!(denied2.status(), reqwest::StatusCode::UNAUTHORIZED);

    server.shutdown().await;
}
