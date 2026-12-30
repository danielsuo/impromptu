//! Hermetic tests for `imp pair` (`create`, `list`, `revoke`, `--open`, `--qr`, `--native-qr`,
//! `--json`) against `0600` `<auth_dir>/devices.db` and alongside a live `imp ui` server.

use agent_test_common as common;
use clap::Parser;
use impromptu::cli::pair::PairArgs;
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
    assert!(!default_pair.opts.json);
    assert_eq!(default_pair.command, Some(EngineCommand::Pair(PairArgs::default())));

    let full_pair = AgentCli::try_parse_from([
        "imp",
        "pair",
        "--read-only",
        "--ttl",
        "120",
        "--label",
        "iPhone",
        "--url",
        "https://studio.tail1234.ts.net",
        "--native-qr",
        "--qr",
        "--no-wait",
        "--open",
        "--json",
    ])
    .expect("parse imp pair full");
    assert!(full_pair.opts.json);
    assert_eq!(
        full_pair.command,
        Some(EngineCommand::Pair(PairArgs {
            read_only: true,
            ttl: Some(120),
            label: Some("iPhone".into()),
            url: Some("https://studio.tail1234.ts.net".into()),
            native_qr: true,
            qr: true,
            no_wait: true,
            open: true,
            ..PairArgs::default()
        }))
    );

    let list_cmd =
        AgentCli::try_parse_from(["imp", "pair", "--list", "--json"]).expect("parse imp pair --list");
    assert!(list_cmd.opts.json);
    assert_eq!(
        list_cmd.command,
        Some(EngineCommand::Pair(PairArgs { list: true, ..PairArgs::default() }))
    );

    let revoke_one = AgentCli::try_parse_from(["imp", "pair", "--revoke", "dev_0123", "--json"])
        .expect("parse imp pair --revoke <id>");
    assert!(revoke_one.opts.json);
    assert_eq!(
        revoke_one.command,
        Some(EngineCommand::Pair(PairArgs {
            revoke: Some("dev_0123".into()),
            ..PairArgs::default()
        }))
    );

    let revoke_all =
        AgentCli::try_parse_from(["imp", "pair", "--revoke-all"]).expect("parse --revoke-all");
    assert!(!revoke_all.opts.json);
    assert_eq!(
        revoke_all.command,
        Some(EngineCommand::Pair(PairArgs { revoke_all: true, ..PairArgs::default() }))
    );

    let no_qr_cmd = AgentCli::try_parse_from(["imp", "pair", "--no-qr"]).expect("parse --no-qr");
    assert_eq!(
        no_qr_cmd.command,
        Some(EngineCommand::Pair(PairArgs { no_qr: true, ..PairArgs::default() }))
    );

    // Invalid TTLs, conflicting flags, and removed legacy subcommands/flags fail closed.
    for bad in [
        &["imp", "pair", "--qr", "--no-qr"][..],
        &["imp", "pair", "--ttl", "0"],
        &["imp", "pair", "--ttl", "3601"],
        &["imp", "pair", "--revoke"],
        &["imp", "pair", "--revoke", "dev_abc", "--revoke-all"],
        &["imp", "pair", "--list", "--revoke-all"],
        &["imp", "pair", "--list", "--read-only"],
        &["imp", "pair", "--regenerate"],
        &["imp", "pair", "--add-device"],
        &["imp", "pair", "--scope", "read-only"],
        &["imp", "pair", "list"],
        &["imp", "pair", "revoke", "dev_abc"],
        &["imp", "pair", "create", "--cloud-bootstrap"],
        &["imp", "pair", "regenerate", "--cloud-bootstrap"],
    ] {
        assert!(AgentCli::try_parse_from(bad).is_err(), "expected rejection: {bad:?}");
    }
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

    // 2. Explicit `--qr` renders compact ANSI-free Unicode half-block QR even on non-TTY.
    let out_qr = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("LC_ALL", "C.UTF-8")
        .env("TERM", "xterm-256color")
        .env_remove("COLUMNS")
        .args(["pair", "--qr"])
        .output()
        .expect("run imp pair --qr");
    assert!(out_qr.status.success(), "stderr: {}", String::from_utf8_lossy(&out_qr.stderr));
    let stdout_qr = String::from_utf8_lossy(&out_qr.stdout);
    assert!(
        stdout_qr.contains('█') && (stdout_qr.contains('▀') || stdout_qr.contains('▄')),
        "expected half-block QR with --qr: {stdout_qr}"
    );
    assert!(!stdout_qr.contains('\x1b'), "non-TTY --qr must stay ANSI-free");
    assert!(!stdout_qr.contains("?code="));

    // 3. `--json` returns unified `#code=` web_pair_url and native `impromptu://pair` qr_uri,
    //    and leaves ZERO cleartext secrets in `0600` devices.db.
    let out_json = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--read-only", "--native-qr", "--json"])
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

    // Start a real in-process `StoreHttpServer` with device_auth enabled on an ephemeral port.
    impromptu::register_oss_builtins();
    fs::create_dir_all(&auth_dir).unwrap();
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
    let addr = server.local_addr();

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
        .args(["pair", "--list", "--json"])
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
        .args(["pair", "--revoke", &dev_ids[0], "--json"])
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
        .args(["pair", "--revoke-all", "--json"])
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

    let _ = server.shutdown().await;
}

struct ChildGuard(std::process::Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn spawn_imp_ui(
    imp: &Path,
    home: &Path,
    xdg_cfg: &Path,
    xdg_state: &Path,
    cfg_path: &Path,
    store_path: &Path,
) -> (ChildGuard, u16) {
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
            "serve",
            "ui",
            "--port",
            "0",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn imp ui");
    let stdout = child.stdout.take().expect("imp ui stdout");
    let port = tokio::task::spawn_blocking(move || {
        let reader = std::io::BufReader::new(stdout);
        for line in reader.lines() {
            let line = line.expect("read imp ui stdout");
            if let Some(rest) = line.trim().strip_prefix("store-ui listening on http://") {
                let addr: std::net::SocketAddr = rest.parse().expect("parse listen addr");
                return addr.port();
            }
        }
        panic!("imp ui exited before printing listening banner");
    })
    .await
    .expect("join imp ui banner reader");
    (ChildGuard(child), port)
}

#[test]
fn imp_pair_loopback_warning_url_validation_ascii_fallback_and_narrow_terminal() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    write_exec(
        &stub_bin.join("ip"),
        "#!/bin/sh\n\
         printf '2: wlan0 inet 192.168.1.42/24 scope global wlan0\\n'\n\
         printf '3: tailscale0 inet 100.64.1.9/32 scope global tailscale0\\n'\n",
    );
    write_exec(
        &stub_bin.join("ifconfig"),
        "#!/bin/sh\n\
         printf 'en0: flags=8863<UP>\\n\\tinet 192.168.1.42 netmask 0xffffff00\\n'\n\
         printf 'utun4: flags=8051<UP>\\n\\tinet 100.64.1.9 netmask 0xffffffff\\n'\n",
    );

    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let store_path = xdg_state.join("impromptu/store.db");
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\ndevice_auth = true\n",
            store_path.display()
        ),
    )
    .unwrap();

    let imp = common::find_imp_binary();

    // 1. Loopback-only config withholds QR and prints Tailscale + LAN guidance.
    let lo = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("PATH", &stub_bin)
        .args(["pair"])
        .output()
        .expect("run imp pair loopback");
    assert!(lo.status.success(), "stderr: {}", String::from_utf8_lossy(&lo.stderr));
    let lo_out = String::from_utf8_lossy(&lo.stdout);
    assert!(lo_out.contains("loopback-only") && lo_out.contains("Phone QR withheld"), "{lo_out}");
    assert!(lo_out.contains("100.64.1.9") && lo_out.contains("HTTPS required"), "{lo_out}");
    assert!(lo_out.contains("http://192.168.1.42:7742"), "{lo_out}");
    assert!(!lo_out.contains("http://100.64.1.9"), "must never suggest cleartext Tailscale");
    assert!(!lo_out.contains('█') && !lo_out.contains("########"));

    // 2. Cleartext Tailscale & public --url rejected fail-closed.
    for bad in ["http://100.64.0.5:7742", "http://box.tail1.ts.net", "http://imp.example.com"] {
        let rej = Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .args(["pair", "--url", bad])
            .output()
            .expect("run imp pair bad url");
        assert!(!rej.status.success(), "expected {bad} to be rejected");
    }

    // 3. Explicit LAN --url emits native impromptu://pair?v=1&... QR payload (web_pair_url null).
    let lan = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--url", "http://192.168.1.42:7742", "--json"])
        .output()
        .expect("run imp pair lan json");
    assert!(lan.status.success(), "stderr: {}", String::from_utf8_lossy(&lan.stderr));
    let lan_val: Value = serde_json::from_slice(&lan.stdout).unwrap();
    assert_eq!(lan_val["loopback_only"], false);
    assert_eq!(lan_val["qr_payload_kind"], "native");
    assert!(lan_val["web_pair_url"].is_null());
    assert!(lan_val["qr_uri"]
        .as_str()
        .unwrap()
        .starts_with("impromptu://pair?v=1&url=http%3A%2F%2F192.168.1.42%3A7742&code="));

    // 4. TERM=dumb and LC_ALL=C render pure ASCII QR with symmetric 4-module (8-char) quiet zone.
    for (term, locale) in [("dumb", "C.UTF-8"), ("xterm-256color", "C")] {
        let ascii = Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("TERM", term)
            .env("LC_ALL", locale)
            .env("COLUMNS", "200")
            .args(["pair", "--url", "https://imp.example.com", "--qr"])
            .output()
            .expect("run imp pair ascii");
        assert!(ascii.status.success(), "stderr: {}", String::from_utf8_lossy(&ascii.stderr));
        let text = String::from_utf8_lossy(&ascii.stdout);
        assert!(text.is_ascii() && !text.contains('\x1b'), "term={term} locale={locale}: {text}");
        let qr_lines: Vec<&str> = text
            .lines()
            .filter(|l| l.len() >= 16 && l.bytes().all(|b| b == b'#' || b == b' '))
            .collect();
        assert!(qr_lines.len() >= 29, "expected ASCII QR rows, got {}", qr_lines.len());
        let width = qr_lines[0].len();
        assert_eq!(width, 2 * qr_lines.len(), "expected 2-char-per-module aspect");
        for row in &qr_lines[..4] {
            assert!(row.bytes().all(|b| b == b'#'));
        }
        for row in &qr_lines[qr_lines.len() - 4..] {
            assert!(row.bytes().all(|b| b == b'#'));
        }
        for row in &qr_lines {
            assert!(row.starts_with("########") && row.ends_with("########"));
        }
    }

    // 5. Narrow terminal suppresses both UTF-8 (COLUMNS=30) and ASCII (COLUMNS=70) cleanly.
    let narrow_utf8 = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("TERM", "xterm-256color")
        .env("LC_ALL", "C.UTF-8")
        .env("COLUMNS", "30")
        .args(["pair", "--url", "https://imp.example.com", "--qr"])
        .output()
        .expect("narrow utf8");
    let nu = String::from_utf8_lossy(&narrow_utf8.stdout);
    assert!(nu.contains("30 cols wide") && nu.contains("UTF-8 QR needs") && !nu.contains('█'), "{nu}");
    assert!(nu.contains("Pair page:  https://imp.example.com/pair") && nu.contains("Short code: "));

    let narrow_ascii = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .env("TERM", "dumb")
        .env("LC_ALL", "C")
        .env("COLUMNS", "70")
        .args(["pair", "--url", "https://imp.example.com", "--qr"])
        .output()
        .expect("narrow ascii");
    let na = String::from_utf8_lossy(&narrow_ascii.stdout);
    assert!(na.contains("70 cols wide") && na.contains("ASCII QR needs") && !na.contains("########"), "{na}");
}

#[tokio::test]
async fn imp_pair_colocated_imp_ui_preserves_instance_id_and_rejects_replay_and_expiry() {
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
    // Both auth_token AND device_auth enabled (exact configuration written by `imp setup tailscale`).
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\ndevice_auth = true\nauth_token = \"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\"\nauth_dir = \"{}\"\npublic_url = \"https://studio.tail1234.ts.net\"\n",
            store_path.display(),
            auth_dir.display(),
        ),
    )
    .unwrap();

    let imp = common::find_imp_binary();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let (ui1, port1) = spawn_imp_ui(&imp, &home, &xdg_cfg, &xdg_state, &cfg_path, &store_path).await;
    let base1 = format!("http://127.0.0.1:{port1}");

    // Root StaticUiHost discovery + /pair landing + ?code= 400 rejection.
    let root_hello: Value = client
        .get(format!("{base1}/.well-known/impromptu"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(root_hello["role"], "ui");
    let store_mount = root_hello["stores"][0]["url"].as_str().unwrap().to_string();
    assert_eq!(store_mount, "/stores/default");

    let pair_resp = client.get(format!("{base1}/pair")).send().await.unwrap();
    assert_eq!(pair_resp.status(), reqwest::StatusCode::OK);
    let pair_html = pair_resp.text().await.unwrap();
    assert!(pair_html.contains(r#"data-default-store="default""#));
    assert!(pair_html.contains("Pairing code loaded from link."));
    let bad_pair = client.get(format!("{base1}/pair?code=LEAK-1234")).send().await.unwrap();
    assert_eq!(bad_pair.status(), reqwest::StatusCode::BAD_REQUEST);
    assert!(!bad_pair.text().await.unwrap().contains("LEAK-1234"));

    // Unauthenticated /api/auth/status must return 401 (no auto_bearer).
    let auth_st = client
        .get(format!("{base1}{store_mount}/api/auth/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(auth_st.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Mint pairing offer and verify persistent instance_id matches live colocated store_http.
    let mint = |ttl: &str| -> Value {
        let out = Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .args(["pair", "--ttl", ttl, "--json"])
            .output()
            .expect("imp pair");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let offer = mint("120");
    let offer_iid = offer["instance_id"].as_str().unwrap().to_string();
    assert!(offer["qr_uri"].as_str().unwrap().contains(&format!("&iid={offer_iid}")));

    let store_hello: Value = client
        .get(format!("{base1}{store_mount}/.well-known/impromptu"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(store_hello["instance_id"], offer_iid, "colocated instance_id must match imp pair &iid=");
    assert!(store_hello["auth_modes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m == "device_pair"));

    // Single-use exchange succeeds with matching instance_id; replay returns 401.
    let exchange_url = format!("{base1}{store_mount}/api/auth/pair/exchange");
    let ex_ok = client
        .post(&exchange_url)
        .json(&serde_json::json!({
            "code": offer["qr_code"],
            "device_label": "iPhone",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex_ok.status(), reqwest::StatusCode::OK);
    let ex_body: Value = ex_ok.json().await.unwrap();
    assert_eq!(ex_body["instance_id"], offer_iid);
    assert!(ex_body["access_token"].as_str().is_some_and(|s| !s.is_empty()));

    let replay = client
        .post(&exchange_url)
        .json(&serde_json::json!({ "code": offer["qr_code"], "platform": "ios" }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), reqwest::StatusCode::UNAUTHORIZED);
    let replay_txt = replay.text().await.unwrap();
    assert!(replay_txt.contains("already used"), "got: {replay_txt}");

    // Expired offer returns 401 and creates no device.
    let short_offer = mint("1");
    tokio::time::sleep(std::time::Duration::from_millis(1_150)).await;
    let expired = client
        .post(&exchange_url)
        .json(&serde_json::json!({ "code": short_offer["qr_code"], "platform": "ios" }))
        .send()
        .await
        .unwrap();
    assert_eq!(expired.status(), reqwest::StatusCode::UNAUTHORIZED);
    let expired_txt = expired.text().await.unwrap();
    assert!(expired_txt.contains("expired"), "got: {expired_txt}");

    let list_out = Command::new(&imp)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &xdg_cfg)
        .env("XDG_STATE_HOME", &xdg_state)
        .args(["pair", "--list", "--json"])
        .output()
        .unwrap();
    let list_val: Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(list_val["devices"].as_array().unwrap().len(), 1);

    // Restarting `imp ui` keeps the exact same persistent instance_id.
    drop(ui1);
    let (_ui2, port2) = spawn_imp_ui(&imp, &home, &xdg_cfg, &xdg_state, &cfg_path, &store_path).await;
    let store_hello2: Value = client
        .get(format!("http://127.0.0.1:{port2}{store_mount}/.well-known/impromptu"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(store_hello2["instance_id"], offer_iid, "instance_id must survive imp ui restart");
}

#[test]
fn imp_pair_auto_detects_tailscale_serve_and_store_http_config() {
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("xdg_cfg");
    let xdg_state = tmp.path().join("xdg_state");
    let stub_bin = tmp.path().join("bin");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(xdg_cfg.join("impromptu")).unwrap();
    fs::create_dir_all(&xdg_state).unwrap();
    fs::create_dir_all(&stub_bin).unwrap();

    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let store_path = xdg_state.join("impromptu/store.db");
    let marker = tmp.path().join("ts_called");
    let status_file = tmp.path().join("ts_status.json");
    let serve_file = tmp.path().join("ts_serve.json");
    let secret_tok = "SUPER_SECRET_AUTH_TOKEN_9f8e7d6c5b4a3210";

    write_exec(
        &stub_bin.join("tailscale"),
        &format!(
            "#!/bin/sh\n\
             printf '1\\n' >> '{marker}'\n\
             if [ \"$1\" = \"status\" ]; then\n\
               /bin/cat '{status}'\n\
             elif [ \"$1\" = \"serve\" ] && [ \"$2\" = \"status\" ]; then\n\
               /bin/cat '{serve}'\n\
             else\n\
               exit 1\n\
             fi\n",
            marker = marker.display(),
            status = status_file.display(),
            serve = serve_file.display(),
        ),
    );

    let imp = common::find_imp_binary();
    let run_pair = |args: &[&str]| {
        Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("PATH", &stub_bin)
            .env("LC_ALL", "C.UTF-8")
            .env("TERM", "xterm-256color")
            .env_remove("COLUMNS")
            .args(args)
            .output()
            .expect("run imp pair")
    };

    let active_status = r#"{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."},"CurrentTailnet":{"Name":"tail99.ts.net","MagicDNSEnabled":true},"CertDomains":["box.tail99.ts.net"]}"#;
    let serve_7742 = r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7742"}}}}}"#;

    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\ndevice_auth = true\nauth_token = \"{secret_tok}\"\n",
            store_path.display()
        ),
    )
    .unwrap();
    fs::write(&status_file, active_status).unwrap();
    fs::write(&serve_file, serve_7742).unwrap();

    // 1. Auto-detects active Tailscale Serve HTTPS URL + tailnet name when public_url is unset.
    let out_qr = run_pair(&["pair", "--qr"]);
    assert!(out_qr.status.success(), "stderr: {}", String::from_utf8_lossy(&out_qr.stderr));
    let txt = String::from_utf8_lossy(&out_qr.stdout);
    let err_txt = String::from_utf8_lossy(&out_qr.stderr);
    assert!(txt.contains("tail99.ts.net"), "expected tailnet name: {txt}");
    assert!(txt.contains("Server URL: https://box.tail99.ts.net"), "{txt}");
    assert!(txt.contains("Pair page:  https://box.tail99.ts.net/pair"), "{txt}");
    assert!(!txt.contains("loopback-only"), "{txt}");
    assert!(txt.contains('█') && (txt.contains('▀') || txt.contains('▄')), "{txt}");
    assert!(!txt.contains(secret_tok) && !err_txt.contains(secret_tok));

    let out_json = run_pair(&["pair", "--json"]);
    assert!(out_json.status.success(), "stderr: {}", String::from_utf8_lossy(&out_json.stderr));
    let val: Value = serde_json::from_slice(&out_json.stdout).unwrap();
    assert_eq!(val["base_url"], "https://box.tail99.ts.net");
    assert_eq!(val["loopback_only"], false);
    assert!(val["web_pair_url"].as_str().unwrap().starts_with("https://box.tail99.ts.net/pair#code="));
    assert!(val["qr_uri"]
        .as_str()
        .unwrap()
        .starts_with("impromptu://pair?v=1&url=https%3A%2F%2Fbox.tail99.ts.net&code="));

    // --no-qr omits QR blocks and the non-TTY suppression hint while printing URL + short code.
    let out_no_qr = run_pair(&["pair", "--no-qr"]);
    assert!(out_no_qr.status.success());
    let no_qr_txt = String::from_utf8_lossy(&out_no_qr.stdout);
    assert!(!no_qr_txt.contains('█') && !no_qr_txt.contains('▀') && !no_qr_txt.contains('▄'));
    assert!(!no_qr_txt.contains("pass --qr to render"), "{no_qr_txt}");
    assert!(no_qr_txt.contains("Server URL: https://box.tail99.ts.net"));
    assert!(no_qr_txt.contains("Short code: "));

    // 2. Fail closed on cert_pending, funnel_warning, and foreign-port Serve mappings.
    fs::write(
        &status_file,
        r#"{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."},"CurrentTailnet":{"Name":"tail99.ts.net","MagicDNSEnabled":true},"CertDomains":[]}"#,
    )
    .unwrap();
    let v_cert: Value = serde_json::from_slice(&run_pair(&["pair", "--json"]).stdout).unwrap();
    assert_eq!(v_cert["loopback_only"], true, "cert_pending must not auto-select: {v_cert}");
    assert_eq!(v_cert["base_url"], "http://127.0.0.1:7742");

    fs::write(&status_file, active_status).unwrap();
    fs::write(
        &serve_file,
        r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7742"}}}},"AllowFunnel":{"box.tail99.ts.net:443":true}}"#,
    )
    .unwrap();
    let v_funnel: Value = serde_json::from_slice(&run_pair(&["pair", "--json"]).stdout).unwrap();
    assert_eq!(v_funnel["loopback_only"], true, "funnel_warning must not auto-select: {v_funnel}");

    fs::write(
        &serve_file,
        r#"{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}"#,
    )
    .unwrap();
    let v_foreign: Value = serde_json::from_slice(&run_pair(&["pair", "--json"]).stdout).unwrap();
    assert_eq!(v_foreign["loopback_only"], true, "foreign port must not auto-select: {v_foreign}");

    // 3. Auto-detects [store.http].bind port when [ui].port is not served, and honors [store.http].auth_dir.
    let store_auth = tmp.path().join("custom_store_auth");
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[store.http]\nbind = \"127.0.0.1:7799\"\nauth_dir = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\ndevice_auth = true\n",
            store_path.display(),
            store_auth.display(),
        ),
    )
    .unwrap();
    fs::write(
        &serve_file,
        r#"{"TCP":{"8443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:8443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:7799"}}}}}"#,
    )
    .unwrap();
    let v_store_port: Value = serde_json::from_slice(&run_pair(&["pair", "--json"]).stdout).unwrap();
    assert_eq!(v_store_port["base_url"], "https://box.tail99.ts.net:8443");
    assert_eq!(v_store_port["loopback_only"], false);
    assert!(store_auth.join("devices.db").is_file(), "expected devices.db in [store.http].auth_dir");

    // 4. Precedence: --url > non-loopback [store.http].public_url > [ui].public_url (no tailscale probe).
    let _ = fs::remove_file(&marker);
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[store.http]\npublic_url = \"https://store.example.com\"\n\n[ui]\npublic_url = \"https://ui.example.com\"\nport = 7742\ndevice_auth = true\n",
            store_path.display(),
        ),
    )
    .unwrap();
    let v_sh: Value = serde_json::from_slice(&run_pair(&["pair", "--json"]).stdout).unwrap();
    assert_eq!(v_sh["base_url"], "https://store.example.com");
    assert!(!marker.exists(), "configured non-loopback public_url must skip tailscale probe");

    let v_override: Value = serde_json::from_slice(
        &run_pair(&["pair", "--url", "https://override.example.com", "--json"]).stdout,
    )
    .unwrap();
    assert_eq!(v_override["base_url"], "https://override.example.com");
    assert!(!marker.exists(), "explicit --url must skip tailscale probe");

    // 5. Secret-bearing invalid [store.http].public_url and malformed TOML never leak secrets.
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[store.http]\npublic_url = \"https://user:SUPER_SECRET_PW@bad.example.com\"\n",
            store_path.display(),
        ),
    )
    .unwrap();
    let bad_url = run_pair(&["pair", "--json"]);
    assert!(!bad_url.status.success());
    let bad_url_all = format!(
        "{}{}",
        String::from_utf8_lossy(&bad_url.stdout),
        String::from_utf8_lossy(&bad_url.stderr)
    );
    assert!(!bad_url_all.contains("SUPER_SECRET_PW"), "leaked URL credential: {bad_url_all}");

    fs::write(
        &cfg_path,
        format!("[ui]\nauth_token = \"{secret_tok}\n"),
    )
    .unwrap();
    let bad_toml = run_pair(&["pair", "--json"]);
    assert!(!bad_toml.status.success());
    let bad_toml_all = format!(
        "{}{}",
        String::from_utf8_lossy(&bad_toml.stdout),
        String::from_utf8_lossy(&bad_toml.stderr)
    );
    assert!(!bad_toml_all.contains(secret_tok), "leaked TOML secret: {bad_toml_all}");
}

#[test]
fn cli_pair_defaults_device_auth_true_and_uses_updated_disabled_copy() {
    let imp = common::find_imp_binary();
    let tmp = TempDir::new().expect("tempdir");
    let home = tmp.path().join("home");
    let xdg_cfg = tmp.path().join("cfg");
    let xdg_state = tmp.path().join("state");
    let empty_bin = tmp.path().join("bin");
    let cfg_path = xdg_cfg.join("impromptu/config.toml");
    let store_path = xdg_state.join("impromptu/store.db");
    for d in [&home, cfg_path.parent().unwrap(), store_path.parent().unwrap(), &empty_bin] {
        fs::create_dir_all(d).unwrap();
    }
    let run = |args: &[&str]| {
        Command::new(&imp)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", &xdg_cfg)
            .env("XDG_STATE_HOME", &xdg_state)
            .env("PATH", &empty_bin)
            .args(args)
            .output()
            .expect("run imp pair")
    };

    // 1. Omitted [ui].device_auth defaults to true with zero warning.
    fs::write(
        &cfg_path,
        format!("[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\n", store_path.display()),
    )
    .unwrap();
    let json_out = run(&["pair", "--no-wait", "--json"]);
    assert!(json_out.status.success(), "{}", String::from_utf8_lossy(&json_out.stderr));
    let val: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(val["device_auth_enabled"], true);

    let text_out = run(&["pair", "--no-wait"]);
    assert!(text_out.status.success(), "{}", String::from_utf8_lossy(&text_out.stderr));
    let stderr = String::from_utf8_lossy(&text_out.stderr);
    assert!(!stderr.contains("device_auth is not enabled"), "unexpected warning: {stderr}");

    // 2. Explicit device_auth = false warns with updated `so imp accepts paired devices` copy.
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\ndevice_auth = false\n",
            store_path.display()
        ),
    )
    .unwrap();
    let off_out = run(&["pair", "--no-wait"]);
    assert!(off_out.status.success(), "{}", String::from_utf8_lossy(&off_out.stderr));
    let off_stderr = String::from_utf8_lossy(&off_out.stderr);
    assert!(off_stderr.contains("so imp accepts paired devices"), "stderr: {off_stderr}");
    assert!(!off_stderr.contains("so imp ui accepts paired devices"), "stale copy: {off_stderr}");

    // 3. allow_unauthenticated = true with omitted device_auth resolves to false.
    fs::write(
        &cfg_path,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nbind = \"127.0.0.1\"\nport = 7742\nallow_unauthenticated = true\n",
            store_path.display()
        ),
    )
    .unwrap();
    let unauth_out = run(&["pair", "--no-wait", "--json"]);
    assert!(unauth_out.status.success(), "{}", String::from_utf8_lossy(&unauth_out.stderr));
    let unauth_val: Value = serde_json::from_slice(&unauth_out.stdout).unwrap();
    assert_eq!(unauth_val["device_auth_enabled"], false);
}
