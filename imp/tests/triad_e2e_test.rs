//! Real 3-process decoupled triad E2E tests:
//! `imp store --http` + `imp ui --listen` (static-only `StaticUiHost`) + `imp agent`.
//!
//! Proves:
//! 1. `imp ui` boots with empty `HOME`/`XDG_*`, zero Store DB, zero `AgentServices`/LLM keys,
//!    and serves static PWA assets (`/`), `/healthz`, `/readyz`, `/api/hello`, `/config.json`,
//!    strict-CSP `/imp-frame.html`, `--ui-dir` overlay, and opt-in `/stores/<id>/*` proxy.
//! 2. `imp agent` connects outbound-only to `imp store --http` and receives SSE wakes from commits
//!    (including commits proxied via `imp ui /stores/<id>/api/v1/commit`).
//! 3. Killing & restarting BOTH `imp ui` AND `imp store --http` causes zero interruption/exit
//!    in `imp agent` (`INV-TOPO-16`) while `imp ui` and `imp store --http` recover `HTTP 200`.

use agent_test_common as common;
use clap::Parser;
use impromptu::{AgentCli, EngineCommand};
use impromptu_store::{CommitOp, StoreBackend};
use impromptu_store_http::{
    digest_bearer_token, BearerToken, HttpStoreBackend, HttpStoreClientConfig, QueryRequest,
    ReadProjectionOpts, ReadRequest, TableRevsRequest,
};
use reqwest::{redirect::Policy, Client, StatusCode};
use serde_json::{json, Value};
use std::fs;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const ALICE: &str = "human:alice";
const WORKER: &str = "agent:worker-1";
const ALICE_TOKEN: &str = "tok-triad-alice-owner-1122";
const WORKER_TOKEN: &str = "tok-triad-worker-3344";

fn isolated_imp_cmd(home: &Path, state_home: &Path) -> Command {
    let mut cmd = common::agent_cmd(home, state_home);
    let data_home = home.join("xdg_data");
    let cfg_home = home.join("xdg_config");
    let _ = fs::create_dir_all(&data_home);
    let _ = fs::create_dir_all(&cfg_home);
    cmd.env("XDG_DATA_HOME", &data_home).env("XDG_CONFIG_HOME", &cfg_home);
    for key in [
        "DATABASE_URL",
        "IMP_POSTGRES_URL",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GEMINI_API_KEY",
        "IMP_STORE_SOCKET",
        "IMP_STORE_PATH",
        "IMP_STORE_TARGET",
        "IMP_CONFIG_PATH",
        "IMP_UI_TOKEN",
        "IMP_UI_AUTH_TOKEN",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn free_loopback_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").to_string()
}

fn http_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .expect("build reqwest client")
}

struct SpawnedProc {
    child: Child,
    lines_rx: mpsc::Receiver<String>,
    buffered_lines: Vec<String>,
    stderr_path: PathBuf,
}

impl SpawnedProc {
    fn spawn(
        home: &Path,
        state_home: &Path,
        stderr_path: PathBuf,
        args: &[&str],
        envs: &[(&str, &str)],
    ) -> Result<Self, String> {
        let stderr_file =
            fs::File::create(&stderr_path).map_err(|e| format!("create stderr log: {e}"))?;
        let mut cmd = isolated_imp_cmd(home, state_home);
        cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::from(stderr_file));
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn imp: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "missing child stdout".to_string())?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self { child, lines_rx: rx, buffered_lines: Vec::new(), stderr_path })
    }

    fn next_json_line(&mut self, timeout: Duration) -> Result<Value, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(format!(
                    "timed out waiting for JSON line; stderr={}",
                    self.stderr_text()
                ));
            }
            let line = self.lines_rx.recv_timeout(rem).map_err(|e| {
                format!(
                    "stdout line recv failed ({e}); status={:?}; stderr={}",
                    self.child.try_wait(),
                    self.stderr_text()
                )
            })?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.buffered_lines.push(trimmed.to_string());
            return serde_json::from_str(trimmed).map_err(|e| {
                format!("invalid JSON line '{trimmed}': {e}; stderr={}", self.stderr_text())
            });
        }
    }

    fn stderr_text(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    fn stdout_text(&self) -> String {
        self.buffered_lines.join("\n")
    }

    fn stop_gracefully(&mut self) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            use nix::sys::signal::{kill, Signal};
            use nix::unistd::Pid;
            let _ = kill(Pid::from_raw(self.child.id() as i32), Signal::SIGTERM);
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait child") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                return self.child.wait().expect("wait killed child");
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    fn kill_and_wait(&mut self) -> std::process::ExitStatus {
        let _ = self.child.kill();
        self.child.wait().expect("wait killed child")
    }
}

impl Drop for SpawnedProc {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn write_fast_http_config(dir: &Path, name: &str) -> PathBuf {
    let cfg = dir.join(name);
    // Deliberately include invalid [models] to prove `imp store --http`, `imp ui --listen`,
    // and `imp agent` skip `AgentServices` / model config loading.
    fs::write(
        &cfg,
        "[models]\nretry = \"invalid\"\n\n[store.http]\nsse_catchup_poll_ms = 50\nsse_heartbeat_ms = 500\n",
    )
    .expect("write config");
    cfg
}

fn write_store_auth(dir: &Path, file_name: &str, scope: &str) -> PathBuf {
    let path = dir.join(file_name);
    let alice_digest = hex::encode(digest_bearer_token(ALICE_TOKEN).expect("alice digest"));
    let worker_digest = hex::encode(digest_bearer_token(WORKER_TOKEN).expect("worker digest"));
    let body = format!(
        r#"instance_id = "inst-{scope}"

[[tokens]]
principal = "{ALICE}"
scope = "owner"
digest_sha256 = "{alice_digest}"

[[tokens]]
principal = "{WORKER}"
scope = "peer"
digest_sha256 = "{worker_digest}"
"#
    );
    fs::write(&path, body).expect("write auth.toml");
    path
}

fn spawn_store_http(
    home: &Path,
    state_home: &Path,
    stderr_path: PathBuf,
    bind_addr: &str,
    db_path: &Path,
    auth_cfg: &Path,
    extra_cfg: &Path,
) -> SpawnedProc {
    let db_s = db_path.to_string_lossy().into_owned();
    let auth_s = auth_cfg.to_string_lossy().into_owned();
    let cfg_s = extra_cfg.to_string_lossy().into_owned();
    let mut proc = SpawnedProc::spawn(
        home,
        state_home,
        stderr_path,
        &[
            "--config",
            &cfg_s,
            "--state",
            &db_s,
            "serve",
            "state",
            "--http",
            bind_addr,
            "--backend",
            "sqlite",
            "--auth-config",
            &auth_s,
            "--output-format",
            "jsonl",
        ],
        &[],
    )
    .expect("spawn imp store --http");
    let banner = proc.next_json_line(Duration::from_secs(20)).expect("store listening banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    assert_eq!(banner["role"], "store", "{banner}");
    proc
}

fn spawn_imp_ui(
    home: &Path,
    state_home: &Path,
    stderr_path: PathBuf,
    args: &[&str],
) -> (SpawnedProc, Value) {
    let mut proc =
        SpawnedProc::spawn(home, state_home, stderr_path, args, &[]).expect("spawn imp ui");
    let banner = proc.next_json_line(Duration::from_secs(20)).expect("ui listening banner");
    assert_eq!(banner["event"], "listening", "{banner}");
    assert_eq!(banner["role"], "ui", "{banner}");
    assert_eq!(banner["static_only"], true, "{banner}");
    (proc, banner)
}

#[test]
fn cli_static_ui_parses_flags_preserves_global_store_and_rejects_bad_inputs() {
    let parsed = AgentCli::try_parse_from([
        "imp",
        "serve",
        "ui",
        "--listen",
        "127.0.0.1:0",
        "--state",
        "primary=http://127.0.0.1:7710",
        "--state",
        "team=https://team.example.com",
        "--default-state",
        "team",
        "--ui-dir",
        "/tmp/ui",
        "--same-origin-proxy",
        "--cors-origin",
        "https://app.example.com",
        "--ui-config",
        "/tmp/ui.toml",
    ])
    .expect("parse static imp ui flags");
    let ui_args = match parsed.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(ui_args.is_static_mode());
    assert_eq!(ui_args.listen.as_deref(), Some("127.0.0.1:0"));
    assert_eq!(ui_args.store.len(), 2);
    assert_eq!(ui_args.default_store.as_deref(), Some("team"));
    assert!(ui_args.same_origin_proxy);
    assert_eq!(ui_args.cors_origin, vec!["https://app.example.com"]);

    // Default `imp --state /tmp/s.db ui --port 0` routes to colocated StaticUiHost + store_http.
    let colocated = AgentCli::try_parse_from(["imp", "--state", "/tmp/s.db", "serve", "ui", "--port", "0"])
        .expect("parse default colocated imp ui");
    assert_eq!(colocated.opts.store, Some(PathBuf::from("/tmp/s.db")));
    let colocated_ui = match colocated.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(!colocated_ui.is_static_mode());

    // Removed `--legacy-ui` flag is rejected in all positions.
    assert!(AgentCli::try_parse_from(["imp", "--legacy-ui", "--state", "/tmp/s.db", "serve", "ui", "--port", "0"]).is_err());
    assert!(AgentCli::try_parse_from(["imp", "serve", "ui", "--listen", "127.0.0.1:0", "--legacy-ui"]).is_err());

    // Subprocess fail-closed checks: password in URL & non-loopback without --allow-remote.
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();

    let secret = "super_secret_ui_pw_987";
    let pw_out = isolated_imp_cmd(&home, &state)
        .args([
            "serve",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            &format!("primary=http://alice:{secret}@127.0.0.1:7710"),
        ])
        .output()
        .expect("run imp ui pw check");
    assert!(!pw_out.status.success(), "must reject password in --state URL");
    assert!(!String::from_utf8_lossy(&pw_out.stdout).contains(secret));
    assert!(!String::from_utf8_lossy(&pw_out.stderr).contains(secret));

    let remote_out = isolated_imp_cmd(&home, &state)
        .args(["serve", "ui", "--listen", "0.0.0.0:7700"])
        .output()
        .expect("run imp ui remote check");
    assert!(!remote_out.status.success(), "must reject 0.0.0.0 without --allow-remote");
    assert!(
        String::from_utf8_lossy(&remote_out.stderr).contains("--allow-remote"),
        "{}",
        String::from_utf8_lossy(&remote_out.stderr)
    );

    let root_store_conflict = isolated_imp_cmd(&home, &state)
        .args(["--state", "/tmp/local.db", "serve", "ui", "--listen", "127.0.0.1:0"])
        .output()
        .expect("run imp --state local.db ui --listen");
    assert!(!root_store_conflict.status.success(), "must reject root --state with static ui");

    let subcmd_conflict = isolated_imp_cmd(&home, &state)
        .args(["serve", "ui", "--listen", "127.0.0.1:0", "state"])
        .output()
        .expect("run imp ui --listen state");
    assert!(!subcmd_conflict.status.success(), "must reject static flags with ui subcommand");

    let root_static_store_conflict = isolated_imp_cmd(&home, &state)
        .args(["--state", "/tmp/local.db", "serve", "ui", "--state", "main=http://127.0.0.1:7710"])
        .output()
        .expect("run imp --state local.db ui --state main=http://...");
    assert!(
        !root_static_store_conflict.status.success(),
        "must reject root --state with static ui --state <id>=<url>"
    );

    let subcmd_static_store_conflict = isolated_imp_cmd(&home, &state)
        .args(["serve", "ui", "--state", "main=http://127.0.0.1:7710", "state"])
        .output()
        .expect("run imp ui --state main=http://... state");
    assert!(
        !subcmd_static_store_conflict.status.success(),
        "must reject static ui --state <id>=<url> with ui subcommand"
    );
}

#[test]
fn cli_ui_trailing_legacy_store_disambiguates_from_static_endpoints() {
    use clap::CommandFactory;
    use impromptu::{resolve_static_ui_plan, OutputFormat};

    AgentCli::command().debug_assert();

    // 1. Single legacy path / DB URI without other static flags routes to legacy mode.
    for raw in [
        "/tmp/s.db",
        "relative/store.db",
        "store.db",
        "/tmp/a=b/store.db",
        "./a=b.db",
        "../a=b.db",
        "~/a=b.db",
        "sqlite:///tmp/s.db?mode=rw",
        "postgres://host/db?sslmode=require",
        "postgresql://host/db?sslmode=require",
        "customdb://host/db?opt=1",
    ] {
        let parsed = AgentCli::try_parse_from([
            "imp",
            "serve",
            "ui",
            "--bind",
            "127.0.0.1",
            "--port",
            "0",
            "--no-auth",
            "--no-hot-reload",
            "--config",
            "/tmp/c.toml",
            "--state",
            raw,
        ])
        .unwrap_or_else(|e| panic!("failed to parse legacy ui --state {raw}: {e}"));
        assert_eq!(parsed.opts.store, Some(PathBuf::from(raw)), "opts.store for {raw}");
        let ui_args = match parsed.command.as_ref() {
            Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
                impromptu::ServeSubcommand::Ui(u) => &u.ui,
                _ => panic!("expected Ui command for {raw}"),
            },
            _ => panic!("expected Ui command for {raw}"),
        };
        assert!(!ui_args.has_static_flags(), "legacy {raw} must not set has_static_flags");
        assert!(!ui_args.is_static_mode(), "legacy {raw} must not enter static mode");
    }

    // Debug redaction must never leak embedded passwords in DB URIs with query `=` or HTTP URLs.
    for (raw, secret) in [
        ("postgres://alice:pg_secret_42@127.0.0.1:5432/db?sslmode=require", "pg_secret_42"),
        ("http://alice:http_secret_42@127.0.0.1:7710/?k=v", "http_secret_42"),
        ("primary=http://alice:kv_secret_42@127.0.0.1:7710", "kv_secret_42"),
    ] {
        let parsed = AgentCli::try_parse_from(["imp", "serve", "ui", "--state", raw]).unwrap();
        let ui_args = match parsed.command.as_ref() {
            Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
                impromptu::ServeSubcommand::Ui(u) => &u.ui,
                _ => panic!("expected Ui command"),
            },
            _ => panic!("expected Ui command"),
        };
        let dbg = format!("{ui_args:?}");
        assert!(!dbg.contains(secret), "Debug leaked secret for {raw}: {dbg}");
    }

    // 2. Static `<id>=<url>`, malformed `<id>=...`, bare HTTP(S) URLs (case-insensitive),
    // and empty values stay in static mode.
    let valid_static =
        AgentCli::try_parse_from(["imp", "serve", "ui", "--state", "primary=http://127.0.0.1:7710"])
            .expect("parse static ui --state primary=http://...");
    assert_eq!(valid_static.opts.store, None);
    let valid_ui = match valid_static.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(valid_ui.has_static_flags());
    assert!(valid_ui.is_static_mode());
    let plan = resolve_static_ui_plan(valid_ui, OutputFormat::Text, false)
        .expect("resolve static ui plan");
    assert_eq!(plan.stores.len(), 1);
    assert_eq!(plan.stores[0].id, "primary");

    for (raw, expected_err) in [
        ("BadId=http://127.0.0.1:7710", "invalid store id"),
        ("alpha=", "non-empty http(s) URL"),
        ("primary=http://alice:pw@127.0.0.1:7710", "password"),
        ("http://127.0.0.1:7710", "missing '='"),
        ("https://store.example", "missing '='"),
        ("HTTPS://store.example", "missing '='"),
        ("HTTP://127.0.0.1:7710", "missing '='"),
        ("", "missing '='"),
        ("   ", "missing '='"),
    ] {
        let parsed = AgentCli::try_parse_from(["imp", "serve", "ui", "--state", raw])
            .unwrap_or_else(|e| panic!("failed to parse static ui --state {raw:?}: {e}"));
        assert_eq!(parsed.opts.store, None, "static {raw:?} must not populate opts.store");
        let ui_args = match parsed.command.as_ref() {
            Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
                impromptu::ServeSubcommand::Ui(u) => &u.ui,
                _ => panic!("expected Ui command for {raw:?}"),
            },
            _ => panic!("expected Ui command for {raw:?}"),
        };
        assert!(ui_args.has_static_flags(), "static {raw:?} must set has_static_flags");
        assert!(ui_args.is_static_mode(), "static {raw:?} must stay in static mode");
        let err = resolve_static_ui_plan(ui_args, OutputFormat::Text, false)
            .expect_err(&format!("expected static validation error for {raw:?}"));
        assert!(
            err.to_ascii_lowercase().contains(&expected_err.to_ascii_lowercase()),
            "unexpected error for {raw:?}: {err}"
        );
    }

    // 3. Any other static-only flag OR >=2 `--state` values keeps `/tmp/s.db` in static mode.
    let cfg_tmp = tempfile::tempdir().expect("tempdir");
    let empty_ui_cfg = cfg_tmp.path().join("empty_ui.json");
    fs::write(&empty_ui_cfg, "{}").expect("write empty ui config");
    let empty_ui_cfg_s = empty_ui_cfg.to_string_lossy().into_owned();
    let other_static_flag_cases: &[&[&str]] = &[
        &["imp", "serve", "ui", "--listen", "127.0.0.1:0", "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--default-state", "main", "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--ui-dir", "/tmp", "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--same-origin-proxy", "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--cors-origin", "https://app.example.com", "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--ui-config", &empty_ui_cfg_s, "--state", "/tmp/s.db"],
        &["imp", "serve", "ui", "--state", "/tmp/a.db", "--state", "/tmp/b.db"],
    ];
    for argv in other_static_flag_cases {
        let parsed = AgentCli::try_parse_from(*argv)
            .unwrap_or_else(|e| panic!("failed to parse {argv:?}: {e}"));
        assert_eq!(parsed.opts.store, None, "{argv:?} must not populate opts.store");
        let ui_args = match parsed.command.as_ref() {
            Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
                impromptu::ServeSubcommand::Ui(u) => &u.ui,
                _ => panic!("expected Ui command for {argv:?}"),
            },
            _ => panic!("expected Ui command for {argv:?}"),
        };
        assert!(ui_args.is_static_mode(), "{argv:?} must remain static mode");
        let err = resolve_static_ui_plan(ui_args, OutputFormat::Text, false)
            .expect_err(&format!("expected missing '=' error for {argv:?}"));
        assert!(err.contains("missing '='"), "unexpected error for {argv:?}: {err}");
    }

    // 4. Root `--state` precedence and nested `ui <subcmd>` routing.
    let root_and_sub =
        AgentCli::try_parse_from(["imp", "--state", "/tmp/a.db", "serve", "ui", "--state", "/tmp/b.db"])
            .expect("parse root + trailing legacy ui --state");
    assert_eq!(root_and_sub.opts.store, Some(PathBuf::from("/tmp/a.db")));
    let root_and_sub_ui = match root_and_sub.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(!root_and_sub_ui.is_static_mode());

    let root_and_static = AgentCli::try_parse_from([
        "imp",
        "--state",
        "/tmp/local.db",
        "serve",
        "ui",
        "--state",
        "main=http://127.0.0.1:7710",
    ])
    .expect("parse root + static ui --state");
    assert_eq!(root_and_static.opts.store, Some(PathBuf::from("/tmp/local.db")));
    let root_and_static_ui = match root_and_static.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(root_and_static_ui.is_static_mode());

    for argv in [
        &["imp", "serve", "ui", "--state", "/tmp/s.db", "state"][..],
        &["imp", "serve", "ui", "state", "--state", "/tmp/s.db"][..],
    ] {
        let parsed = AgentCli::try_parse_from(argv)
            .unwrap_or_else(|e| panic!("failed to parse {argv:?}: {e}"));
        assert_eq!(parsed.opts.store, Some(PathBuf::from("/tmp/s.db")), "{argv:?}");
        let ui_args = match parsed.command.as_ref() {
            Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
                impromptu::ServeSubcommand::Ui(u) => &u.ui,
                _ => panic!("expected Ui command for {argv:?}"),
            },
            _ => panic!("expected Ui command for {argv:?}"),
        };
        assert!(!ui_args.has_static_flags(), "{argv:?} must not set has_static_flags");
        assert!(!ui_args.is_static_mode(), "{argv:?} must not enter static mode");
    }

    let static_subcmd = AgentCli::try_parse_from([
        "imp",
        "serve",
        "ui",
        "--state",
        "main=http://127.0.0.1:7710",
        "state",
    ])
    .expect("parse static ui --state before subcommand");
    assert_eq!(static_subcmd.opts.store, None);
    let static_subcmd_ui = match static_subcmd.command.as_ref() {
        Some(EngineCommand::Serve { command: Some(sub), .. }) => match sub.as_ref() {
            impromptu::ServeSubcommand::Ui(u) => &u.ui,
            _ => panic!("expected Ui command"),
        },
        _ => panic!("expected Ui command"),
    };
    assert!(static_subcmd_ui.has_static_flags());
}

#[tokio::test]
async fn legacy_imp_ui_with_trailing_config_and_store_uses_explicit_store_path() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let cfg = write_fast_http_config(tmp.path(), "legacy_ui.toml");
    let explicit_db = tmp.path().join("explicit_trailing.db");

    let mut cmd = isolated_imp_cmd(&home, &state);
    cmd.args([
        "serve",
        "ui",
        "--bind",
        "127.0.0.1",
        "--port",
        "0",
        "--no-auth",
        "--no-hot-reload",
        "--config",
    ])
    .arg(&cfg)
    .arg("--state")
    .arg(&explicit_db)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn legacy imp ui");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = tx.send(rest.trim().to_string());
                break;
            }
        }
    });
    let bound = match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(b) => b,
        Err(_) => {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "legacy imp ui with trailing --state did not boot; stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    };

    let client = http_client();
    let plugins = client
        .get(format!("http://{bound}/api/mvp/plugins"))
        .send()
        .await
        .expect("GET /api/mvp/plugins");
    assert_eq!(plugins.status(), StatusCode::OK, "colocated ui must serve /api/mvp/plugins");

    let _ = child.kill();
    let _ = child.wait();

    assert!(
        explicit_db.exists(),
        "legacy `imp ui --config <cfg> --state <path>` must open explicit store {}",
        explicit_db.display()
    );
    assert!(
        !state.join("impromptu/store.db").exists(),
        "must not fall back to default state-dir store"
    );
}

#[tokio::test]
async fn default_imp_ui_serves_colocated_static_host_and_enforces_proxy_guards() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = tmp.path().join("home");
    let state = tmp.path().join("state");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&state).unwrap();
    let primary_db = tmp.path().join("stores/primary.db");
    let archive_db = tmp.path().join("stores/archive.db");
    fs::create_dir_all(primary_db.parent().unwrap()).unwrap();
    // Pre-create the read-only secondary store with `store_http` schema so read-only open succeeds.
    impromptu::start_store_http_server(impromptu::StoreServerCliOpts {
        http: Some("127.0.0.1:0"),
        store_path: Some(&archive_db),
        ..Default::default()
    })
    .await
    .expect("init archive db")
    .shutdown()
    .await
    .expect("shutdown archive init");

    let cfg = tmp.path().join("colocated.toml");
    fs::write(
        &cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[stores.archive]\npath = \"{}\"\nmode = \"ro\"\n",
            primary_db.display(),
            archive_db.display(),
        ),
    )
    .unwrap();

    let mut cmd = isolated_imp_cmd(&home, &state);
    cmd.args(["--config"])
        .arg(&cfg)
        .args(["serve", "ui", "--bind", "127.0.0.1", "--port", "0"])
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .env_remove("IMP_MULTI_USER")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn default colocated imp ui");
    let stdout = child.stdout.take().expect("stdout");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = tx.send(rest.trim().to_string());
                break;
            }
        }
    });
    let bound = match rx.recv_timeout(Duration::from_secs(25)) {
        Ok(b) => b,
        Err(_) => {
            let _ = child.kill();
            let out = child.wait_with_output().unwrap();
            panic!(
                "default colocated imp ui did not boot; stderr={}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    };
    let base = format!("http://{bound}");
    let client = http_client();

    // 1. StaticUiHost shell + populated /config.json + legacy /api/* 404.
    let cfg_json: Value = client
        .get(format!("{base}/config.json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg_json["default_store"], "default", "{cfg_json}");
    let stores = cfg_json["stores"].as_array().expect("stores array");
    assert_eq!(stores.len(), 2, "{cfg_json}");
    assert!(
        stores.contains(&json!({"id": "default", "url": "/stores/default", "proxied": true})),
        "{cfg_json}"
    );
    assert!(
        stores.contains(&json!({"id": "archive", "url": "/stores/archive", "proxied": true})),
        "{cfg_json}"
    );
    for legacy_path in ["/api/state", "/api/plugins", "/api/models/catalog"] {
        let r = client.get(format!("{base}{legacy_path}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{legacy_path}");
    }

    // 2. Same-origin loopback GET auto-injects ephemeral single-user token; DNS rebinding blocked.
    let auth_ok = client.get(format!("{base}/stores/default/api/auth/status")).send().await.unwrap();
    assert_eq!(auth_ok.status(), StatusCode::OK, "{}", auth_ok.text().await.unwrap());
    let rebind_get = client
        .get(format!("{base}/stores/default/api/auth/status"))
        .header("host", "evil.com:7700")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind_get.status(), StatusCode::FORBIDDEN);

    // 3. Explicit Authorization and all 4 auth cookies bypass auto-injection (fail 401 on bad cred).
    let bad_bearer = client
        .get(format!("{base}/stores/default/api/auth/status"))
        .header("authorization", "Bearer not-a-valid-token")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_bearer.status(), StatusCode::UNAUTHORIZED);
    for cookie_name in [
        "imp_ui_session",
        "__Host-imp_ui_session",
        "imp_ui_device",
        "__Host-imp_ui_device",
    ] {
        let r = client
            .get(format!("{base}/stores/default/api/auth/status"))
            .header("cookie", format!("{cookie_name}=bogus"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "cookie {cookie_name}");
    }

    // 4. CSRF, Connection smuggling, same-origin commit, and secondary `mode = "ro"` enforcement.
    let commit_body = |op_id: &str| {
        json!({
            "client_op_id": op_id,
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some(format!("note-{op_id}")),
                tags: vec!["note".into()],
                owner: impromptu_store::DEFAULT_HUMAN_PRINCIPAL.into(),
                body: json!({"text": "hello"}),
            }]
        })
    };
    let no_origin = client
        .post(format!("{base}/stores/default/api/v1/commit"))
        .json(&commit_body("c-no-origin"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_origin.status(), StatusCode::FORBIDDEN);
    for bad_origin in ["null", "http://127.0.0.1:1", &format!("https://{bound}")] {
        let r = client
            .post(format!("{base}/stores/default/api/v1/commit"))
            .header("origin", bad_origin)
            .json(&commit_body("c-bad-origin"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "origin {bad_origin}");
    }
    let cross_sfs = client
        .post(format!("{base}/stores/default/api/v1/commit"))
        .header("origin", &base)
        .header("sec-fetch-site", "cross-site")
        .json(&commit_body("c-sfs"))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_sfs.status(), StatusCode::FORBIDDEN);
    let smuggle = client
        .post(format!("{base}/stores/default/api/v1/commit"))
        .header("origin", &base)
        .header("connection", "close, origin")
        .json(&commit_body("c-smuggle"))
        .send()
        .await
        .unwrap();
    assert_eq!(smuggle.status(), StatusCode::BAD_REQUEST);
    let ok_commit = client
        .post(format!("{base}/stores/default/api/v1/commit"))
        .header("origin", &base)
        .json(&commit_body("c-ok"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_commit.status(), StatusCode::OK, "{}", ok_commit.text().await.unwrap());
    let ro_commit = client
        .post(format!("{base}/stores/archive/api/v1/commit"))
        .header("origin", &base)
        .json(&commit_body("c-ro"))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_commit.status(), StatusCode::FORBIDDEN, "ro store must reject writes");

    // P0: `Connection: tailscale-funnel-request` rejected (400); Funnel header denied (403).
    let funnel_smuggle = client
        .get(format!("{base}/stores/default/api/auth/status"))
        .header("tailscale-funnel-request", "1")
        .header("connection", "close, tailscale-funnel-request")
        .send()
        .await
        .unwrap();
    assert_eq!(funnel_smuggle.status(), StatusCode::BAD_REQUEST);
    let funnel_req = client
        .get(format!("{base}/stores/default/api/auth/status"))
        .header("tailscale-funnel-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(funnel_req.status(), StatusCode::FORBIDDEN);

    // P1.2: Graceful SIGTERM shutdown with an open proxied SSE stream does not deadlock
    // and removes the `UiDiscoveryGuard` descriptor cleanly.
    let disc_path = impromptu_store::resolve_ui_discovery_path(&primary_db);
    assert!(disc_path.is_file(), "expected discovery file at {}", disc_path.display());
    let sse_resp = client
        .get(format!("{base}/stores/default/api/v1/events"))
        .send()
        .await
        .expect("open proxied SSE");
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let exit_deadline = std::time::Instant::now() + Duration::from_secs(8);
    let mut exited = false;
    while std::time::Instant::now() < exit_deadline {
        if child.try_wait().unwrap().is_some() {
            exited = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    drop(sse_resp);
    if !exited {
        let _ = child.kill();
        let _ = child.wait();
        panic!("imp ui deadlocked on SIGTERM with open proxied SSE stream");
    }
    assert!(!disc_path.exists(), "UiDiscoveryGuard must remove descriptor on graceful exit");

    // 5. Multi-user without auth fails closed; `device_auth` + `--no-auth` fails closed.
    let mu_out = isolated_imp_cmd(&home, &state)
        .env("IMP_MULTI_USER", "1")
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .args(["--config"])
        .arg(&cfg)
        .args(["serve", "ui", "--port", "0"])
        .output()
        .unwrap();
    assert!(!mu_out.status.success());
    assert!(
        String::from_utf8_lossy(&mu_out.stderr).contains("multi-user"),
        "stderr={}",
        String::from_utf8_lossy(&mu_out.stderr)
    );

    let auth_dir = tmp.path().join("auth_state");
    let dev_cfg = tmp.path().join("device_auth.toml");
    fs::write(
        &dev_cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\ndevice_auth = true\nauth_dir = \"{}\"\ntrusted_proxies = [\"127.0.0.1/32\"]\n",
            primary_db.display(),
            auth_dir.display(),
        ),
    )
    .unwrap();
    let dev_conflict = isolated_imp_cmd(&home, &state)
        .args(["--config"])
        .arg(&dev_cfg)
        .args(["serve", "ui", "--port", "0", "--no-auth"])
        .output()
        .unwrap();
    assert!(!dev_conflict.status.success());
    assert!(
        String::from_utf8_lossy(&dev_conflict.stderr).contains("device_auth"),
        "stderr={}",
        String::from_utf8_lossy(&dev_conflict.stderr)
    );

    // 6. `device_auth` behind trusted HTTPS proxy sets `Secure` and `Path=/stores/default/`.
    let mut dev_cmd = isolated_imp_cmd(&home, &state);
    dev_cmd
        .args(["--config"])
        .arg(&dev_cfg)
        .args(["serve", "ui", "--bind", "127.0.0.1", "--port", "0"])
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut dev_child = dev_cmd.spawn().expect("spawn device_auth imp ui");
    let dev_stdout = dev_child.stdout.take().expect("stdout");
    let (dtx, drx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(dev_stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = dtx.send(rest.trim().to_string());
                break;
            }
        }
    });
    let dev_bound = drx.recv_timeout(Duration::from_secs(25)).expect("device_auth ui URL");
    let logout = client
        .post(format!("http://{dev_bound}/stores/default/api/auth/logout"))
        .header("x-forwarded-proto", "https")
        .header("x-forwarded-host", "ui.example.test")
        .header("origin", "https://ui.example.test")
        .header("cookie", "imp_ui_device=expired")
        .send()
        .await
        .unwrap();
    assert!(
        logout.status().is_success(),
        "logout status={}: {}",
        logout.status(),
        logout.text().await.unwrap()
    );
    let set_cookies: Vec<String> = logout
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|v| v.to_str().unwrap().to_string())
        .collect();
    assert!(!set_cookies.is_empty(), "expected Set-Cookie on logout");
    for sc in &set_cookies {
        let lower = sc.to_ascii_lowercase();
        assert!(lower.contains("secure"), "missing Secure in {sc}");
        assert!(sc.contains("Path=/stores/default/"), "bad Path in {sc}");
    }
    let _ = dev_child.kill();
    let _ = dev_child.wait();

    // 7. P0 + P2.6: untrusted peer cannot launder `X-Auth-Request-Email` (or custom proxy
    //    identity header) into `[store.http.auth.proxy]` over the 127.0.0.1 hop, and
    //    `--auth-token` enforces 401 without token / 200 with valid Bearer token.
    let px_cfg = tmp.path().join("proxy_auth.toml");
    fs::write(
        &px_cfg,
        format!(
            "[store]\npath = \"{}\"\n\n[ui]\nauth_dir = \"{}\"\ntrusted_proxies = [\"10.0.0.1/32\"]\n\n[store.http]\ntrusted_proxies = [\"127.0.0.1/32\"]\n\n[store.http.auth.proxy]\nenabled = true\n",
            primary_db.display(),
            auth_dir.display(),
        ),
    )
    .unwrap();
    let ui_secret = "colocated-test-secret-token-987654";
    let mut px_cmd = isolated_imp_cmd(&home, &state);
    px_cmd
        .args(["--config"])
        .arg(&px_cfg)
        .args(["serve", "ui", "--bind", "127.0.0.1", "--port", "0", "--auth-token-env", "IMP_TEST_UI_AUTH_TOK"])
        .env("IMP_TEST_UI_AUTH_TOK", ui_secret)
        .env_remove("IMP_UI_TOKEN")
        .env_remove("IMP_UI_AUTH_TOKEN")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut px_child = px_cmd.spawn().expect("spawn proxy_auth imp ui");
    let px_stdout = px_child.stdout.take().expect("stdout");
    let (ptx, prx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(px_stdout).lines().map_while(Result::ok) {
            if let Some(rest) = line.strip_prefix("store-ui listening on http://") {
                let _ = ptx.send(rest.trim().to_string());
                break;
            }
        }
    });
    let px_bound = prx.recv_timeout(Duration::from_secs(25)).expect("proxy_auth ui URL");
    let no_tok = client
        .get(format!("http://{px_bound}/stores/default/api/auth/status"))
        .send()
        .await
        .unwrap();
    assert_eq!(no_tok.status(), StatusCode::UNAUTHORIZED);
    let spoof_sso = client
        .get(format!("http://{px_bound}/stores/default/api/auth/status"))
        .header("x-auth-request-email", "victim@example.com")
        .header("x-auth-request-user", "victim")
        .header("x-remote-user", "victim")
        .header("remote-user", "victim")
        .header("x-real-ip", "10.0.0.1")
        .header("tailscale-user-login", "victim@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(
        spoof_sso.status(),
        StatusCode::UNAUTHORIZED,
        "untrusted peer must not launder proxy identity headers: {}",
        spoof_sso.text().await.unwrap()
    );
    let good_tok = client
        .get(format!("http://{px_bound}/stores/default/api/auth/status"))
        .header("authorization", format!("Bearer {ui_secret}"))
        .send()
        .await
        .unwrap();
    assert_eq!(good_tok.status(), StatusCode::OK, "{}", good_tok.text().await.unwrap());
    let _ = px_child.kill();
    let _ = px_child.wait();
}

#[tokio::test]
async fn triad_e2e_static_ui_proxy_agent_sse_and_inv_topo_16_restarts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_home = tmp.path().join("store_home");
    let store_state = tmp.path().join("store_state");
    let ui_home = tmp.path().join("ui_home");
    let ui_state = tmp.path().join("ui_state");
    let agent_home = tmp.path().join("agent_home");
    let agent_state = tmp.path().join("agent_state");
    for d in [&store_home, &store_state, &ui_home, &ui_state, &agent_home, &agent_state] {
        fs::create_dir_all(d).unwrap();
    }

    // Plant broken [models] in ui_home's XDG_CONFIG_HOME to prove `imp ui --listen`
    // skips AgentServices / LLM config completely.
    let ui_cfg_dir = ui_home.join("xdg_config/impromptu");
    fs::create_dir_all(&ui_cfg_dir).unwrap();
    fs::write(ui_cfg_dir.join("config.toml"), "[models]\nretry = \"invalid\"\n").unwrap();

    let fast_cfg = write_fast_http_config(tmp.path(), "store.toml");
    let auth_cfg = write_store_auth(tmp.path(), "auth.toml", "triad");
    let db_path = tmp.path().join("triad_store.db");
    let store_addr = free_loopback_addr();

    // 1. Boot `imp store --http`
    let mut store_proc = spawn_store_http(
        &store_home,
        &store_state,
        tmp.path().join("store.stderr.log"),
        &store_addr,
        &db_path,
        &auth_cfg,
        &fast_cfg,
    );
    let store_url = format!("http://{store_addr}");

    // 2. Boot `imp ui --listen` via --ui-config + --same-origin-proxy + --state
    let ui_cfg_path = tmp.path().join("ui_static.json");
    let ui_overlay_dir = tmp.path().join("ui_overlay");
    fs::create_dir_all(&ui_overlay_dir).unwrap();
    fs::write(
        ui_overlay_dir.join("index.html"),
        "<!doctype html><html><body><h1>Triad Static Shell</h1></body></html>",
    )
    .unwrap();
    fs::write(
        &ui_cfg_path,
        serde_json::to_vec_pretty(&json!({
            "listen": "127.0.0.1:0",
            "default_store": "primary",
            "same_origin_proxy": true,
            "stores": [
                { "id": "primary", "url": store_url, "label": "Primary Triad Store" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let ui_cfg_s = ui_cfg_path.to_string_lossy().into_owned();
    let ui_dir_s = ui_overlay_dir.to_string_lossy().into_owned();
    let (mut ui_proc, ui_banner) = spawn_imp_ui(
        &ui_home,
        &ui_state,
        tmp.path().join("ui.stderr.log"),
        &["--output-format", "jsonl", "serve", "ui", "--ui-config", &ui_cfg_s, "--ui-dir", &ui_dir_s],
    );
    let ui_url = ui_banner["url"].as_str().expect("ui url").to_string();
    assert_eq!(ui_banner["proxy_enabled"], true, "{ui_banner}");

    // Verify `imp ui` created ZERO Store DB anywhere in ui_home or ui_state.
    assert!(!ui_home.join("xdg_data/impromptu/store.db").exists());
    assert!(!ui_state.join("impromptu/store.db").exists());
    assert!(!ui_state.join("store.db").exists());

    let client = http_client();

    // Prove `/` (overlay), `/healthz`, `/readyz`, `/api/hello`, `/config.json`,
    // strict-CSP `/imp-frame.html`, and legacy 404 boundaries.
    let idx = client.get(format!("{ui_url}/")).send().await.unwrap();
    assert_eq!(idx.status(), StatusCode::OK);
    assert!(idx.headers().contains_key("content-security-policy"));
    assert_eq!(idx.headers()["x-frame-options"], "DENY");
    assert!(idx.text().await.unwrap().contains("Triad Static Shell"));

    // Embedded sw.js and manifest.webmanifest still fall back cleanly even with --ui-dir overlay.
    let sw = client.get(format!("{ui_url}/sw.js")).send().await.unwrap();
    assert_eq!(sw.status(), StatusCode::OK);
    let mf = client.get(format!("{ui_url}/manifest.webmanifest")).send().await.unwrap();
    assert_eq!(mf.status(), StatusCode::OK);

    let mut probe_boot_id: Option<String> = None;
    for probe in ["/healthz", "/readyz"] {
        let r = client.get(format!("{ui_url}{probe}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let j: Value = r.json().await.unwrap();
        assert_eq!(j["ok"], true, "{probe}: {j}");
        assert_eq!(j["role"], "ui", "{probe}: {j}");
        let bid = j["boot_id"].as_str().filter(|s| !s.is_empty()).expect("boot_id");
        if let Some(prev) = probe_boot_id.as_deref() {
            assert_eq!(bid, prev, "/healthz and /readyz boot_id must match");
        } else {
            probe_boot_id = Some(bid.to_string());
        }
        assert!(j["ui_version"].as_str().is_some_and(|s| !s.is_empty()), "{probe}: {j}");
    }

    let cfg_resp = client.get(format!("{ui_url}/config.json")).send().await.unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    assert_eq!(cfg_resp.headers()["cache-control"], "no-store");
    assert_eq!(cfg_resp.headers()["x-content-type-options"], "nosniff");
    assert_eq!(ui_banner["default_store"], "primary");
    let cfg_json: Value = cfg_resp.json().await.unwrap();
    assert_eq!(cfg_json["service"], "impromptu");
    assert_eq!(cfg_json["role"], "ui");
    assert!(cfg_json["protocol_version"].as_u64().is_some(), "{cfg_json}");
    assert!(cfg_json["min_protocol_version"].as_u64().is_some(), "{cfg_json}");
    assert!(cfg_json["ui_version"].as_str().is_some_and(|s| !s.is_empty()), "{cfg_json}");
    assert!(cfg_json["asset_manifest_hash"].as_str().is_some_and(|s| !s.is_empty()), "{cfg_json}");
    assert_eq!(
        cfg_json["stores"],
        json!([{ "id": "primary", "url": "/stores/primary", "proxied": true }])
    );

    let frame = client
        .get(format!("{ui_url}/imp-frame.html"))
        .header("sec-fetch-site", "same-origin")
        .send()
        .await
        .unwrap();
    assert_eq!(frame.status(), StatusCode::OK);
    let fcsp = frame.headers()["content-security-policy"].to_str().unwrap().to_string();
    assert!(fcsp.contains("default-src 'none'"), "{fcsp}");
    assert!(fcsp.contains("connect-src 'none'"), "{fcsp}");
    assert!(fcsp.contains("sandbox allow-scripts"), "{fcsp}");

    // Legacy domain routes MUST NOT exist on static `imp ui`.
    for legacy_path in ["/api/state", "/api/models/catalog", "/api/plugins"] {
        let r = client.get(format!("{ui_url}{legacy_path}")).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{legacy_path}");
    }

    // Proxied `/stores/primary/api/hello` forwards cleanly to `imp store --http`
    // and never leaks raw upstream `store_addr`.
    let proxied_hello =
        client.get(format!("{ui_url}/stores/primary/api/hello")).send().await.unwrap();
    assert_eq!(proxied_hello.status(), StatusCode::OK);
    let hello_body: Value = proxied_hello.json().await.unwrap();
    assert_eq!(hello_body["role"], "store", "{hello_body}");
    assert_eq!(hello_body["service"], "impromptu", "{hello_body}");

    // 3. Boot `imp agent` connected outbound-only to `imp store --http`.
    let fast_cfg_s = fast_cfg.to_string_lossy().into_owned();
    let mut agent_proc = SpawnedProc::spawn(
        &agent_home,
        &agent_state,
        tmp.path().join("agent.stderr.log"),
        &[
            "--config",
            &fast_cfg_s,
            "--output-format",
            "jsonl",
            "serve",
            "agent",
            "--state-url",
            &store_url,
            "--state-token-env",
            "IMP_TRIAD_AGENT_TOK",
            "--name",
            "worker-1",
            "--role",
            "worker",
        ],
        &[("IMP_TRIAD_AGENT_TOK", WORKER_TOKEN)],
    )
    .expect("spawn imp agent");

    let mut saw_ready = false;
    for _ in 0..8 {
        let line = agent_proc.next_json_line(Duration::from_secs(15)).expect("agent startup jsonl");
        if line["event"] == "ready" {
            assert_eq!(line["principal"], WORKER);
            assert_eq!(line["listening"], false);
            saw_ready = true;
            break;
        }
    }
    assert!(saw_ready, "agent stdout={}", agent_proc.stdout_text());

    // Commit via `imp ui`'s `/stores/primary/api/v1/commit` proxy as `human:alice`
    // and prove `imp agent` receives the SSE wake (`store_event` targeting WORKER).
    let op_1 = CommitOp::PutNode {
        id: Some("msg-triad-1".into()),
        tags: vec!["message".into()],
        owner: ALICE.into(),
        body: json!({ "text": "before_restart", "target": WORKER }),
    };
    let commit_1 = client
        .post(format!("{ui_url}/stores/primary/api/v1/commit"))
        .header("authorization", format!("Bearer {ALICE_TOKEN}"))
        .json(&json!({
            "client_op_id": "triad-op-1",
            "preconditions": [],
            "ops": [op_1]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        commit_1.status(),
        StatusCode::OK,
        "proxied commit failed: {}",
        commit_1.text().await.unwrap()
    );

    let mut seq_1 = None;
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let ev = agent_proc.next_json_line(Duration::from_secs(10)).expect("wait store_event 1");
        if ev["event"] == "store_event" && ev["target"] == "msg-triad-1" {
            seq_1 = ev["seq"].as_i64();
            break;
        }
    }
    assert!(seq_1.is_some(), "agent missed store_event 1: {}", agent_proc.stdout_text());

    // Verify zero credential persistence across proxy calls: unauthenticated request to
    // protected Store query endpoint returns 401/403 (never reuses ALICE_TOKEN).
    let unauth_read = client
        .post(format!("{ui_url}/stores/primary/api/v1/query"))
        .json(&json!({ "op": "active_nodes_page", "limit": 10 }))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(unauth_read.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
        "expected 401/403 on unauth proxied query, got {}",
        unauth_read.status()
    );

    // Also prove agent can commit outbound via HttpStoreBackend and `imp ui` proxy reads it.
    let agent_client = HttpStoreBackend::connect(HttpStoreClientConfig::new(
        store_url.clone(),
        BearerToken::new(WORKER_TOKEN).unwrap(),
    ))
    .expect("connect HttpStoreBackend");
    let c2 = agent_client
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("note-triad-1".into()),
                tags: vec!["message".into()],
                owner: WORKER.into(),
                body: json!({ "msg": "from-agent" }),
            }],
        )
        .expect("agent commit note");
    assert_eq!(c2.nodes.len(), 1);
    let proxied_query = client
        .post(format!("{ui_url}/stores/primary/api/v1/query"))
        .header("authorization", format!("Bearer {ALICE_TOKEN}"))
        .json(&json!({ "op": "active_nodes_page", "limit": 20 }))
        .send()
        .await
        .unwrap();
    assert_eq!(proxied_query.status(), StatusCode::OK);
    assert!(proxied_query.text().await.unwrap().contains("note-triad-1"));

    // 4. Kill & restart `imp ui` -> `imp agent` and `imp store` keep running uninterrupted!
    let _ = ui_proc.kill_and_wait();
    assert!(agent_proc.child.try_wait().unwrap().is_none(), "agent exited on imp ui kill");
    assert!(store_proc.child.try_wait().unwrap().is_none(), "store exited on imp ui kill");

    let (mut ui_proc_2, ui_banner_2) = spawn_imp_ui(
        &ui_home,
        &ui_state,
        tmp.path().join("ui2.stderr.log"),
        &[
            "--output-format",
            "jsonl",
            "serve",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            &format!("primary={store_url}"),
            "--same-origin-proxy",
        ],
    );
    let ui_url_2 = ui_banner_2["url"].as_str().unwrap().to_string();
    assert_eq!(
        client.get(format!("{ui_url_2}/healthz")).send().await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        client.get(format!("{ui_url_2}/stores/primary/api/hello")).send().await.unwrap().status(),
        StatusCode::OK
    );

    // 5. Kill & restart `imp store --http` -> `imp agent` survives outage (INV-TOPO-16) and
    //    resumes SSE via Last-Event-ID!
    let _ = store_proc.kill_and_wait();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        agent_proc.child.try_wait().unwrap().is_none(),
        "INV-TOPO-16 violated: imp agent exited during imp store restart: stderr={}",
        agent_proc.stderr_text()
    );

    let mut store_proc_2 = spawn_store_http(
        &store_home,
        &store_state,
        tmp.path().join("store2.stderr.log"),
        &store_addr,
        &db_path,
        &auth_cfg,
        &fast_cfg,
    );

    // Commit post-restart event through restarted `imp ui` -> restarted `imp store --http`.
    let op_2 = CommitOp::PutNode {
        id: Some("msg-triad-2".into()),
        tags: vec!["message".into()],
        owner: ALICE.into(),
        body: json!({ "text": "after_restart", "target": WORKER }),
    };
    let mut commit_2_ok = false;
    for _ in 0..20 {
        let resp = client
            .post(format!("{ui_url_2}/stores/primary/api/v1/commit"))
            .header("authorization", format!("Bearer {ALICE_TOKEN}"))
            .json(&json!({
                "client_op_id": "triad-op-2",
                "preconditions": [],
                "ops": [op_2]
            }))
            .send()
            .await
            .unwrap();
        if resp.status() == StatusCode::OK {
            commit_2_ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(commit_2_ok, "post-restart proxied commit failed");

    let mut saw_after_restart = false;
    let deadline2 = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline2 {
        let ev = agent_proc.next_json_line(Duration::from_secs(10)).expect("wait store_event 2");
        if ev["event"] == "store_event"
            && ev["target"] == "msg-triad-2"
            && ev["seq"].as_i64().unwrap_or(0) > seq_1.unwrap_or(0)
        {
            saw_after_restart = true;
            break;
        }
    }
    assert!(
        saw_after_restart,
        "agent did not resume SSE after store restart; stdout={}\nstderr={}",
        agent_proc.stdout_text(),
        agent_proc.stderr_text()
    );
    assert!(agent_proc.child.try_wait().unwrap().is_none(), "agent exited unexpectedly");

    // Verify zero proxy when `--same-origin-proxy` is omitted.
    let (mut ui_no_proxy, np_banner) = spawn_imp_ui(
        &ui_home,
        &ui_state,
        tmp.path().join("ui_noproxy.stderr.log"),
        &[
            "--output-format",
            "jsonl",
            "serve",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            &format!("primary={store_url}"),
        ],
    );
    let np_url = np_banner["url"].as_str().unwrap();
    assert_eq!(np_banner["proxy_enabled"], false);
    let emb_idx = client.get(format!("{np_url}/")).send().await.unwrap();
    assert_eq!(emb_idx.status(), StatusCode::OK);
    assert!(emb_idx.text().await.unwrap().contains("data-imp-static-ui=\"1\""));
    let emb_css = client.get(format!("{np_url}/assets/ui/theme.css")).send().await.unwrap();
    assert_eq!(emb_css.status(), StatusCode::OK);
    assert_eq!(
        client.get(format!("{np_url}/stores/primary/api/hello")).send().await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let _ = ui_no_proxy.stop_gracefully();

    let agent_status = agent_proc.stop_gracefully();
    assert!(agent_status.success(), "imp agent clean exit failed: {agent_status:?}");
    let ui_status = ui_proc_2.stop_gracefully();
    assert!(ui_status.success(), "imp ui clean exit failed: {ui_status:?}");
    let store_status = store_proc_2.stop_gracefully();
    assert!(store_status.success(), "imp store clean exit failed: {store_status:?}");

    // Confirm `ui_home` and `ui_state` STILL contain zero Store DB after all requests.
    assert!(!ui_home.join("xdg_data/impromptu/store.db").exists());
    assert!(!ui_state.join("impromptu/store.db").exists());
    assert!(!ui_state.join("store.db").exists());
}

async fn get_proj_raw(
    client: &Client,
    base: &str,
    path_and_query: &str,
    token: Option<&str>,
    if_none_match: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let mut req = client.get(format!("{base}/api/v1/projections/{path_and_query}"));
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }
    if let Some(inm) = if_none_match {
        req = req.header("if-none-match", inm);
    }
    let resp = req.send().await.expect("get projection");
    let status = resp.status();
    let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_string);
    let body = if status == StatusCode::NOT_MODIFIED {
        Value::Null
    } else {
        resp.json().await.unwrap_or(Value::Null)
    };
    (status, etag, body)
}

#[tokio::test]
async fn triad_e2e_static_ui_config_json_native_and_pure_store_proxy_primitives() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_home = tmp.path().join("store_home");
    let store_state = tmp.path().join("store_state");
    let ui_home = tmp.path().join("ui_home");
    let ui_state = tmp.path().join("ui_state");
    let agent_home = tmp.path().join("agent_home");
    let agent_state = tmp.path().join("agent_state");
    for d in [&store_home, &store_state, &ui_home, &ui_state, &agent_home, &agent_state] {
        fs::create_dir_all(d).unwrap();
    }

    let fast_cfg = write_fast_http_config(tmp.path(), "store.toml");
    let auth_cfg = write_store_auth(tmp.path(), "auth.toml", "proj");
    let db_path = tmp.path().join("proj_triad.db");
    let store_addr = free_loopback_addr();
    let mut store_proc = spawn_store_http(
        &store_home,
        &store_state,
        tmp.path().join("store_pure.stderr.log"),
        &store_addr,
        &db_path,
        &auth_cfg,
        &fast_cfg,
    );
    let store_url = format!("http://{store_addr}");

    // Boot `imp ui --listen` with `--state main=... --same-origin-proxy` so neutral
    // 6-primitive Store endpoints work via `/stores/main/api/v1/*` and native `/config.json`.
    let (mut ui_proc, ui_banner) = spawn_imp_ui(
        &ui_home,
        &ui_state,
        tmp.path().join("ui_proj.stderr.log"),
        &[
            "--output-format",
            "jsonl",
            "serve",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            &format!("main={store_url}"),
            "--default-state",
            "main",
            "--same-origin-proxy",
        ],
    );
    let ui_url = ui_banner["url"].as_str().unwrap().to_string();
    assert_eq!(ui_banner["default_store"], "main");
    let client = http_client();

    // Native StaticUiHost `/config.json` parity check.
    let cfg_resp = client.get(format!("{ui_url}/config.json")).send().await.unwrap();
    assert_eq!(cfg_resp.status(), StatusCode::OK);
    assert_eq!(cfg_resp.headers()["cache-control"], "no-store");
    assert_eq!(cfg_resp.headers()["x-content-type-options"], "nosniff");
    let cfg_json: Value = cfg_resp.json().await.unwrap();
    assert_eq!(
        cfg_json["stores"],
        json!([{ "id": "main", "url": "/stores/main", "proxied": true }])
    );

    // Direct-store `--default-state` ordering parity check.
    let (mut ui_order_proc, order_banner) = spawn_imp_ui(
        &ui_home,
        &ui_state,
        tmp.path().join("ui_order.stderr.log"),
        &[
            "--output-format",
            "jsonl",
            "serve",
            "ui",
            "--listen",
            "127.0.0.1:0",
            "--state",
            "alpha=http://127.0.0.1:7710",
            "--state",
            "beta=http://127.0.0.1:7711",
            "--default-state",
            "beta",
        ],
    );
    assert_eq!(order_banner["default_store"], "beta");
    let order_url = order_banner["url"].as_str().unwrap();
    let order_cfg: Value =
        client.get(format!("{order_url}/config.json")).send().await.unwrap().json().await.unwrap();
    assert_eq!(order_cfg["stores"][0]["id"], "beta");
    assert_eq!(order_cfg["stores"][1]["id"], "alpha");
    let _ = ui_order_proc.stop_gracefully();

    // Boot `imp agent` connected outbound-only to `imp store --http`.
    let fast_cfg_s = fast_cfg.to_string_lossy().into_owned();
    let mut agent_proc = SpawnedProc::spawn(
        &agent_home,
        &agent_state,
        tmp.path().join("agent_proj.stderr.log"),
        &[
            "--config",
            &fast_cfg_s,
            "--output-format",
            "jsonl",
            "serve",
            "agent",
            "--state-url",
            &store_url,
            "--state-token-env",
            "IMP_TRIAD_PROJ_TOK",
            "--name",
            "worker-1",
            "--role",
            "worker",
        ],
        &[("IMP_TRIAD_PROJ_TOK", WORKER_TOKEN)],
    )
    .expect("spawn imp agent");
    let mut saw_ready = false;
    for _ in 0..8 {
        let line = agent_proc.next_json_line(Duration::from_secs(15)).expect("agent startup jsonl");
        if line["event"] == "ready" {
            assert_eq!(line["principal"], WORKER);
            saw_ready = true;
            break;
        }
    }
    assert!(saw_ready, "agent stdout={}", agent_proc.stdout_text());

    // `imp agent` commits neutral graph + arbitrary-kind nodes via `HttpStoreBackend`;
    // `imp ui` reads & caches them over `/stores/main/api/v1/{read,query,table_revs}` with 304 ETag!
    let agent_backend = HttpStoreBackend::connect(HttpStoreClientConfig::new(
        store_url.clone(),
        BearerToken::new(WORKER_TOKEN).unwrap(),
    ))
    .expect("connect worker backend");
    agent_backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("pure-node-1".into()),
                tags: vec!["message".into(), "arbitrary_tag".into()],
                owner: WORKER.into(),
                body: json!({ "text": "Pure 6-primitive payload" }),
            }],
        )
        .expect("agent commit pure node");

    let proxy_base = format!("{ui_url}/stores/main");
    let read_body = ReadRequest::Read {
        read: impromptu_store::StoreRead::Node { id: "pure-node-1".to_string() },
        opts: ReadProjectionOpts::default(),
    };
    let query_body = QueryRequest::TaggedPage {
        query: impromptu_store::TaggedPageQuery {
            tag: "arbitrary_tag".to_string(),
            ..Default::default()
        },
        opts: ReadProjectionOpts::default(),
    };
    let revs_body = TableRevsRequest { tables: Vec::new() };
    for (path, payload) in [
        ("/api/v1/read", serde_json::to_value(&read_body).unwrap()),
        ("/api/v1/query", serde_json::to_value(&query_body).unwrap()),
        ("/api/v1/table_revs", serde_json::to_value(&revs_body).unwrap()),
    ] {
        let first = client
            .post(format!("{proxy_base}{path}"))
            .bearer_auth(ALICE_TOKEN)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK, "proxied {path}");
        let etag = first
            .headers()
            .get("etag")
            .unwrap_or_else(|| panic!("missing ETag on proxied {path}"))
            .to_str()
            .unwrap()
            .to_string();
        let second = client
            .post(format!("{proxy_base}{path}"))
            .bearer_auth(ALICE_TOKEN)
            .header("if-none-match", &etag)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED, "proxied {path} 304");
    }

    // Option B: pure domain-free `imp store --http` MUST return 404 on `/api/v1/projections/*`
    // both directly and proxied through `/stores/main/api/v1/projections/*`.
    for ep in ["channels", "feed?channel=main", "thread?thread_id=pure-node-1", "tasks", "agents"] {
        let (st_dir, _, _) = get_proj_raw(&client, &store_url, ep, Some(ALICE_TOKEN), None).await;
        assert_eq!(st_dir, StatusCode::NOT_FOUND, "direct 404 for {ep}");
        let (st_px, _, _) = get_proj_raw(&client, &proxy_base, ep, Some(ALICE_TOKEN), None).await;
        assert_eq!(st_px, StatusCode::NOT_FOUND, "proxied 404 for {ep}");
    }

    assert!(agent_proc.stop_gracefully().success());
    assert!(ui_proc.stop_gracefully().success());
    assert!(store_proc.stop_gracefully().success());
}
