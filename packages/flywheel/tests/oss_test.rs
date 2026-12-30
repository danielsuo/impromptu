//! Unit and hermetic end-to-end integration tests for `impromptu-flywheel oss`.

use axum::routing::{get, post};
use axum::{Json, Router};
use clap::Parser;
use impromptu_flywheel::cli::{FlywheelCli, FlywheelSubcommand};
use impromptu_flywheel::oss::{
    contains_ansi_escape, detect_cli_capabilities, detect_split_brain, evaluate_browser_probe,
    format_oss_report_text, is_loopback_port_released, is_pid_alive, parse_loopback_port,
    parse_triad_ready_urls, run_oss_loop_with_cancel, select_sandbox_tmp_parent,
    should_strip_oss_env, validate_ephemeral_loopback_port, BrowserProbeMode, BrowserProbeReport,
    CliCapabilities, HttpErrorEntry, OssLoopConfig, OssLoopReport, OssSandboxGuard, OssStageId,
    OssStageReceipt, OssStageStatus, ProviderCardState, ScreenshotArtifact, SplitBrainKind,
    SplitBrainSnapshot, SurfaceCheck, TriadProcObservation, UpgradeGrammar,
    DEFAULT_OSS_SOAK_SECS, DEFAULT_OSS_TIMEOUT_SECS, MAX_UNIX_SOCKET_PATH_LEN,
    OSS_REPORT_SCHEMA_VERSION,
};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

#[test]
fn cli_args_parse_defaults_flags_and_conflicts() {
    let cli = FlywheelCli::try_parse_from(["impromptu-flywheel", "oss"]).expect("parse defaults");
    let FlywheelSubcommand::Oss(args) = cli.command else {
        panic!("expected Oss subcommand");
    };
    assert!(args.imp_bin.is_none());
    assert!(args.upgrade_bin.is_none());
    assert!(!args.headless_chrome);
    assert!(!args.skip_browser);
    assert!(!args.keep_tmp);
    assert!(!args.json);
    assert_eq!(args.timeout_secs, DEFAULT_OSS_TIMEOUT_SECS);
    assert_eq!(args.soak_secs, DEFAULT_OSS_SOAK_SECS);

    let full = FlywheelCli::try_parse_from([
        "impromptu-flywheel",
        "oss",
        "--imp-bin",
        "/opt/imp-a",
        "--upgrade-bin",
        "/opt/imp-b",
        "--headless-chrome",
        "--chrome",
        "/opt/chrome",
        "--out",
        "/opt/shots",
        "--keep-tmp",
        "--timeout-secs",
        "180",
        "--soak-secs",
        "5",
        "--json",
    ])
    .expect("parse full");
    let FlywheelSubcommand::Oss(full_args) = full.command else {
        panic!("expected Oss subcommand");
    };
    assert_eq!(full_args.imp_bin, Some(PathBuf::from("/opt/imp-a")));
    assert_eq!(full_args.upgrade_bin, Some(PathBuf::from("/opt/imp-b")));
    assert!(full_args.headless_chrome);
    assert!(!full_args.skip_browser);
    assert_eq!(full_args.chrome, Some(PathBuf::from("/opt/chrome")));
    assert_eq!(full_args.out, Some(PathBuf::from("/opt/shots")));
    assert!(full_args.keep_tmp);
    assert_eq!(full_args.timeout_secs, 180);
    assert_eq!(full_args.soak_secs, 5);
    assert!(full_args.json);

    let conflict = FlywheelCli::try_parse_from([
        "impromptu-flywheel",
        "oss",
        "--headless-chrome",
        "--skip-browser",
    ]);
    assert!(conflict.is_err(), "--headless-chrome and --skip-browser must conflict");
}

#[test]
fn detect_cli_capabilities_handles_legacy_and_unified_grammars() {
    let legacy_root = "\
Usage: imp [OPTIONS] <COMMAND>

Commands:
  up       Start Impromptu
  status   Show status
  pair     Pair a device
  pkg      Manage packages
  secret   Manage secrets
  upgrade  Upgrade runtime
  help     Print help

Options:
      --config <PATH>  Config path
  -h, --help           Print help
";
    let legacy_pkg = "Commands:\n  list    List\n  status  Status\n";
    let legacy_upg = "Commands:\n  check\n  stage\n  apply\n  rollback\n  status\n";
    let legacy = detect_cli_capabilities(legacy_root, legacy_pkg, legacy_upg);
    assert!(!legacy.has_down);
    assert!(!legacy.has_agent_flag);
    assert!(!legacy.has_global_json);
    assert!(legacy.has_pkg_status);
    assert_eq!(legacy.upgrade_grammar, UpgradeGrammar::Subcommands);
    assert_eq!(legacy.visible_commands, vec!["up", "status", "pair", "pkg", "secret", "upgrade"]);

    let unified_root = "\
Usage: imp <command> [options]

Lifecycle
  up        Start Impromptu
  down      Stop Impromptu
  status    Show health
  upgrade   Update Impromptu

Connect & Extend
  pair      Pair a device
  secret    Manage secrets
  pkg       Manage packages

Options
      --config <PATH>
      --json
      --agent
";
    let unified_pkg = "Commands:\n  install\n  list\n  enable\n";
    let unified_upg = "Options:\n  --check\n  --rollback\n  --status\n";
    let unified = detect_cli_capabilities(unified_root, unified_pkg, unified_upg);
    assert!(unified.has_down);
    assert!(unified.has_agent_flag);
    assert!(unified.has_global_json);
    assert!(!unified.has_pkg_status);
    assert_eq!(unified.upgrade_grammar, UpgradeGrammar::UnifiedFlags);
    assert_eq!(unified.visible_commands.len(), 7);

    let eight_cmd_root = "\
Usage: imp <command> [options]

Workspace:
  up        Start Impromptu
  down      Stop Impromptu
  status    Show health
  upgrade   Update Impromptu

Connect & Extend:
  pair      Pair a device
  secret    Manage secrets
  pkg       Manage packages

Services:
  serve     Run a standalone service (state, ui, agent)

Options:
      --config <PATH>
      --json
      --agent
  -v, --verbose
";
    let eight_cmd = detect_cli_capabilities(eight_cmd_root, unified_pkg, unified_upg);
    assert_eq!(
        eight_cmd.visible_commands,
        vec!["up", "down", "status", "upgrade", "pair", "secret", "pkg", "serve"]
    );

    let ten_cmd_root = "\
Usage: imp <command> [options]

Lifecycle:
  up       (re)start Impromptu (auto-configures on first run)
  down     Stop Impromptu (preserves data)
  status   Show running processes, URLs, version, and health
  upgrade  Update Impromptu and reload if running

Services:
  state    Run the State server, or seed/backup/migrate/mirror/scope state
  ui       Run the web UI server (embedded --state or remote --endpoint)
  agent    Run an outbound-only agent peer against State servers

Configure:
  pair     Pair a phone or browser, or manage paired devices
  secret   Store, list, or delete API keys and secrets
  pkg      Install, remove, and manage packages

Options:
      --config <PATH>
      --json
      --agent
  -v, --verbose
";
    let ten_cmd = detect_cli_capabilities(ten_cmd_root, unified_pkg, unified_upg);
    assert!(ten_cmd.has_down);
    assert!(ten_cmd.has_agent_flag);
    assert!(ten_cmd.has_global_json);
    assert_eq!(
        ten_cmd.visible_commands,
        vec!["up", "down", "status", "upgrade", "state", "ui", "agent", "pair", "secret", "pkg"]
    );

    let unknown = detect_cli_capabilities(unified_root, unified_pkg, "Options:\n  --help\n");
    assert_eq!(unknown.upgrade_grammar, UpgradeGrammar::Unknown);
}

#[test]
fn env_port_ansi_banner_and_tmp_parent_guards() {
    assert!(contains_ansi_escape("\x1b[32mok\x1b[0m"));
    assert!(contains_ansi_escape("hi\u{009b}0m"));
    assert!(!contains_ansi_escape("plain text 123"));

    for key in [
        "IMP_STORE",
        "IMP_UI_ASSETS_ROOT",
        "IMPROMPTU_CONFIG",
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "DBUS_SESSION_BUS_ADDRESS",
        "HTTP_PROXY",
        "CLICOLOR_FORCE",
        "FORCE_COLOR",
        "NO_COLOR",
    ] {
        assert!(should_strip_oss_env(key), "expected strip for {key}");
    }
    assert!(!should_strip_oss_env("PATH"));
    assert!(!should_strip_oss_env("LANG"));

    assert!(validate_ephemeral_loopback_port(0).is_err());
    assert!(validate_ephemeral_loopback_port(7700).is_err());
    assert!(validate_ephemeral_loopback_port(7701).is_err());
    assert_eq!(validate_ephemeral_loopback_port(41234).unwrap(), 41234);

    assert_eq!(parse_loopback_port("http://127.0.0.1:41234").unwrap(), 41234);
    assert_eq!(parse_loopback_port("http://localhost:41235/").unwrap(), 41235);
    assert!(parse_loopback_port("http://127.0.0.1:7700").is_err());
    assert!(parse_loopback_port("http://127.0.0.1:7701").is_err());
    assert!(parse_loopback_port("https://127.0.0.1:41234").is_err());
    assert!(parse_loopback_port("http://0.0.0.0:41234").is_err());
    assert!(parse_loopback_port("http://127.0.0.1").is_err());

    let json_log = "noise\n{\"event\":\"triad_ready\",\"ui_url\":\"http://127.0.0.1:40001\",\"store_url\":\"http://127.0.0.1:40002\"}\n";
    assert_eq!(
        parse_triad_ready_urls(json_log),
        Some(("http://127.0.0.1:40001".into(), Some("http://127.0.0.1:40002".into())))
    );
    let text_log = "Impromptu triad ready: ui=http://127.0.0.1:40003 store=http://127.0.0.1:40004 agent=lead (sock=/x)\n";
    assert_eq!(
        parse_triad_ready_urls(text_log),
        Some(("http://127.0.0.1:40003".into(), Some("http://127.0.0.1:40004".into())))
    );

    let td = tempfile::tempdir().expect("tempdir");
    let deep = td.path().join("a".repeat(80));
    fs::create_dir_all(&deep).expect("mkdir deep");
    let chosen = select_sandbox_tmp_parent(std::slice::from_ref(&deep));
    assert_ne!(chosen, deep, "overly long tmp parent must fall back to avoid sun_path overflow");
    assert!(chosen.as_os_str().len() + 52 <= MAX_UNIX_SOCKET_PATH_LEN);

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    assert!(!is_loopback_port_released(port));
    drop(listener);
    assert!(is_loopback_port_released(port));
}

#[test]
fn detect_split_brain_covers_aligned_and_all_three_defect_kinds() {
    let aligned = SplitBrainSnapshot {
        phase: "post_upgrade".into(),
        expected_slot: Some("slot-oss-vb".into()),
        current_slot: Some("slot-oss-vb".into()),
        active_slot: Some("slot-oss-vb".into()),
        cli_bin_sha256: Some("bbbbbbbbbbbb1111".into()),
        cli_version: Some("imp 0.2.0".into()),
        cli_is_symlink_to_slot: true,
        slot_bin_sha256: Some("bbbbbbbbbbbb1111".into()),
        slot_version: Some("imp 0.2.0".into()),
        supervisor_restart_required: false,
        expected_triad_marker: Some("vb".into()),
        expected_triad_exe: Some(PathBuf::from("/s/slots/slot-oss-vb/bin/imp")),
        running_triad: vec![TriadProcObservation {
            name: "ui".into(),
            pid: 123,
            exe: Some(PathBuf::from("/s/slots/slot-oss-vb/bin/imp")),
            marker: Some("vb".into()),
        }],
    };
    assert!(detect_split_brain(&aligned).is_empty());

    let mut cli_drift = aligned.clone();
    cli_drift.cli_bin_sha256 = Some("aaaaaaaaaaaa0000".into());
    cli_drift.cli_version = Some("imp 0.1.0".into());
    cli_drift.cli_is_symlink_to_slot = false;
    let f = detect_split_brain(&cli_drift);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].kind, SplitBrainKind::CliSlotMismatch);

    let mut stale_init = aligned.clone();
    stale_init.current_slot = Some("slot-initial".into());
    stale_init.active_slot = Some("slot-initial".into());
    stale_init.slot_bin_sha256 = Some("aaaaaaaaaaaa0000".into());
    stale_init.slot_version = Some("imp 0.1.0".into());
    let f = detect_split_brain(&stale_init);
    assert!(f.iter().all(|x| x.kind == SplitBrainKind::StaleSlotInitial));
    assert_eq!(f.len(), 2);

    let mut triad_drift = aligned.clone();
    triad_drift.phase = "post_rollback".into();
    triad_drift.expected_slot = Some("slot-initial".into());
    triad_drift.current_slot = Some("slot-initial".into());
    triad_drift.active_slot = Some("slot-oss-vb".into());
    triad_drift.supervisor_restart_required = true;
    triad_drift.expected_triad_marker = None;
    let f = detect_split_brain(&triad_drift);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].kind, SplitBrainKind::TriadSlotMismatch);
    assert!(f[0].message.contains("supervisor_restart_required=true"));
    assert!(f[0].message.contains("active_slot='slot-oss-vb'"));
    assert!(f[0].message.contains("marker=Some(\"vb\")"));

    let mut exe_drift = aligned.clone();
    exe_drift.running_triad[0].exe = Some(PathBuf::from("/s/slots/slot-initial/bin/imp"));
    let f = detect_split_brain(&exe_drift);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].kind, SplitBrainKind::TriadSlotMismatch);
    assert!(f[0].message.contains("exe="));

    // Fail closed when active_slot, running_triad, or binary digests are missing.
    let mut missing = aligned.clone();
    missing.active_slot = None;
    missing.running_triad.clear();
    missing.cli_bin_sha256 = None;
    missing.slot_bin_sha256 = None;
    let f = detect_split_brain(&missing);
    assert_eq!(f.len(), 2);
    assert!(f.iter().any(|x| {
        x.kind == SplitBrainKind::CliSlotMismatch
            && x.message.contains("installed CLI binary sha256 unavailable")
            && x.message.contains("slots/current/bin/imp sha256 unavailable")
    }));
    assert!(f.iter().any(|x| {
        x.kind == SplitBrainKind::TriadSlotMismatch
            && x.message.contains("active_slot unavailable")
            && x.message.contains("no running triad processes")
    }));

    // On rollback to slot-initial, a CLI still stuck at vB is CliSlotMismatch.
    let mut rb_cli_stuck = aligned;
    rb_cli_stuck.phase = "post_rollback".into();
    rb_cli_stuck.expected_slot = Some("slot-initial".into());
    rb_cli_stuck.current_slot = Some("slot-initial".into());
    rb_cli_stuck.active_slot = Some("slot-initial".into());
    rb_cli_stuck.slot_bin_sha256 = Some("aaaaaaaaaaaa0000".into());
    rb_cli_stuck.slot_version = Some("imp 0.1.0".into());
    let f = detect_split_brain(&rb_cli_stuck);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].kind, SplitBrainKind::CliSlotMismatch);
}

#[test]
fn evaluate_browser_probe_enforces_all_invariants() {
    let clean = BrowserProbeReport {
        mode: BrowserProbeMode::Fresh,
        phase_label: "stage2".into(),
        passed: false,
        reused_existing_tab: false,
        cookie_count: 1,
        http_error_count: 0,
        http_401_count: 0,
        http_errors: Vec::new(),
        console_error_count: 0,
        console_errors: Vec::new(),
        page_error_count: 0,
        page_errors: Vec::new(),
        sw_error_count: 0,
        sw_errors: Vec::new(),
        reconnecting_hits: Vec::new(),
        auth_gate_hits: Vec::new(),
        surfaces: vec![SurfaceCheck {
            id: "home".into(),
            path: "/".into(),
            ok: true,
            text_len: 120,
            reconnecting: false,
            auth_gate: false,
            elapsed_ms: 50,
            error: None,
        }],
        providers_seen: vec![ProviderCardState { id: "gemini".into(), enabled: false }],
        toggled_provider: Some("gemini".into()),
        initial_enabled: Some(false),
        expected_enabled: Some(true),
        observed_enabled: Some(true),
        provider_persisted_after_reload: Some(true),
        screenshots: vec![ScreenshotArtifact {
            name: "stage2_home.png".into(),
            path: PathBuf::from("stage2_home.png"),
            bytes: 1024,
        }],
        probe_errors: Vec::new(),
        notes: Vec::new(),
        failures: Vec::new(),
    };
    assert!(evaluate_browser_probe(&clean, None).is_empty());

    let mut bad = clean.clone();
    bad.http_errors.push(HttpErrorEntry {
        status: 401,
        url: "http://127.0.0.1:41234/stores/primary/api/v1/read".into(),
        resource_type: "Fetch".into(),
    });
    bad.sw_errors.push("FetchEvent rejected @ sw.js:42".into());
    bad.console_errors.push("boom".into());
    bad.page_errors.push("TypeError".into());
    bad.reconnecting_hits.push("home (/)".into());
    bad.auth_gate_hits.push("home (/)".into());
    bad.screenshots[0].bytes = 0;
    bad.provider_persisted_after_reload = Some(false);
    let fails = evaluate_browser_probe(&bad, None);
    assert!(fails.iter().any(|f| f.contains("HTTP 401")));
    assert!(fails.iter().any(|f| f.contains("HTTP >= 400")));
    assert!(fails.iter().any(|f| f.contains("service worker")));
    assert!(fails.iter().any(|f| f.contains("console error")));
    assert!(fails.iter().any(|f| f.contains("uncaught page error")));
    assert!(fails.iter().any(|f| f.contains("Reconnecting")));
    assert!(fails.iter().any(|f| f.contains("auth gate")));
    assert!(fails.iter().any(|f| f.contains("screenshot")));
    assert!(fails.iter().any(|f| f.contains("did not persist")));

    let mut reload = clean;
    reload.mode = BrowserProbeMode::VerifyReload;
    reload.phase_label = "stage3_post_restart".into();
    assert!(evaluate_browser_probe(&reload, Some(("gemini", true))).is_empty());
    reload.observed_enabled = Some(false);
    reload.provider_persisted_after_reload = Some(false);
    let rf = evaluate_browser_probe(&reload, Some(("gemini", true)));
    assert_eq!(rf.len(), 1);
    assert!(rf[0].contains("did not survive"));
}

#[test]
fn report_text_and_json_roundtrip() {
    let report = OssLoopReport {
        schema_version: OSS_REPORT_SCHEMA_VERSION,
        passed: false,
        cancelled: false,
        timed_out: false,
        imp_bin: PathBuf::from("/opt/imp"),
        imp_version: Some("imp 0.1.0".into()),
        upgrade_bin: None,
        browser_enabled: false,
        ui_port: Some(41234),
        total_elapsed_ms: 1250,
        capabilities: CliCapabilities::default(),
        stages: vec![OssStageReceipt {
            id: OssStageId::CliSurface,
            status: OssStageStatus::Failed,
            elapsed_ms: 100,
            summary: "1/2 CLI checks passed".into(),
            failures: vec!["imp status: exit 1".into()],
            notes: Vec::new(),
            details: None,
        }],
        split_brain_findings: Vec::new(),
        screenshots: Vec::new(),
        kept_tmp_dir: None,
        sandbox_removed: true,
        failures: vec!["1. CLI & Help Surface: imp status: exit 1".into()],
    };
    let text = format_oss_report_text(&report);
    assert!(text.contains("flywheel oss: FAIL"));
    assert!(text.contains("[FAIL] 1. CLI & Help Surface"));
    assert!(report.failure_summary().contains("1. CLI & Help Surface"));
    let encoded = serde_json::to_string(&report).expect("serialize");
    let decoded: OssLoopReport = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded, report);

    let mut cancelled_no_cleanup = report.clone();
    cancelled_no_cleanup.cancelled = true;
    assert!(cancelled_no_cleanup.failure_summary().contains("cleanup failed or incomplete"));
    cancelled_no_cleanup.stages.push(OssStageReceipt {
        id: OssStageId::Cleanup,
        status: OssStageStatus::Passed,
        elapsed_ms: 10,
        summary: "ok".into(),
        failures: Vec::new(),
        notes: Vec::new(),
        details: None,
    });
    assert!(cancelled_no_cleanup.failure_summary().contains("cleanup passed"));

    let mut timed_out = report;
    timed_out.timed_out = true;
    assert!(timed_out.failure_summary().contains("timed out"));
    assert!(format_oss_report_text(&timed_out).contains("flywheel oss: TIMEOUT"));
}

#[test]
fn sandbox_guard_drop_reaps_separate_pgid_child_and_honors_keep_tmp() {
    for keep_tmp in [false, true] {
        let mut guard = OssSandboxGuard::create(keep_tmp, None).expect("create sandbox");
        let root = guard.env.root_dir.clone();
        assert!(guard.env.supervise_sock.as_os_str().len() <= MAX_UNIX_SOCKET_PATH_LEN);

        let mut cmd = guard.env.build_imp_command(Path::new("/bin/sh"));
        cmd.args(["-c", "sleep 60"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = cmd.spawn().expect("spawn sleeper");
        let pid = child.id();
        guard.track_imp_pid(pid);
        assert!(is_pid_alive(pid));
        assert!(guard.find_imp_orphans().contains(&pid));

        drop(guard);
        let _ = child.wait();
        let deadline = Instant::now() + Duration::from_secs(2);
        while is_pid_alive(pid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!is_pid_alive(pid), "dropped guard must reap child pid {pid}");
        assert_eq!(root.exists(), keep_tmp);
        if keep_tmp {
            let _ = fs::remove_dir_all(&root);
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn sandbox_guard_ignores_tracked_pid_with_foreign_home() {
    let foreign_home = tempfile::tempdir().expect("foreign home");
    let mut foreign = Command::new("/bin/sh")
        .args(["-c", "exec sleep 60"])
        .env("HOME", foreign_home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn foreign sleeper");
    let fpid = foreign.id();

    let mut guard = OssSandboxGuard::create(false, None).expect("create sandbox");
    guard.track_imp_pid(fpid);
    assert!(
        !guard.find_imp_orphans().contains(&fpid),
        "foreign-HOME PID must not be treated as a sandbox orphan"
    );
    drop(guard);
    assert!(is_pid_alive(fpid), "dropped guard must not kill a foreign-HOME PID");
    let _ = foreign.kill();
    let _ = foreign.wait();
}

// ---------------------------------------------------------------------------
// Hermetic fake `imp` (Rust axum + UnixListener, invoked via thin /bin/sh shim)
// ---------------------------------------------------------------------------

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn write_fake_imp(dir: &Path, name: &str, mode: &str, version: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current_exe");
    let path = dir.join(name);
    let script = format!(
        "#!/bin/sh\n\
         set -eu\n\
         if [ \"$#\" -eq 1 ] && [ \"$1\" = \"--version\" ]; then\n\
           printf 'imp %s\\n' {ver}\n\
           exit 0\n\
         fi\n\
         if [ \"$#\" -eq 1 ] && [ \"$1\" = \"--build-info\" ]; then\n\
           printf '{{\"name\":\"imp\",\"version\":\"%s\",\"build_rev\":\"%s\"}}\\n' {ver} {ver}\n\
           exit 0\n\
         fi\n\
         if [ \"$#\" -eq 1 ] && [ \"$1\" = \"__worker\" ]; then\n\
           exec sleep 60\n\
         fi\n\
         argf=$(mktemp \"${{XDG_RUNTIME_DIR:-${{TMPDIR:-.}}}}/fimp-a.XXXXXX\")\n\
         outf=$(mktemp \"${{XDG_RUNTIME_DIR:-${{TMPDIR:-.}}}}/fimp-o.XXXXXX\")\n\
         trap 'rm -f \"$argf\" \"$outf\"' EXIT\n\
         for a in \"$@\"; do printf '%s\\n' \"$a\" >> \"$argf\"; done\n\
         if [ \"${{1:-}}\" = \"up\" ]; then\n\
           FAKE_IMP_MODE={mode} FAKE_IMP_SELF=\"$0\" FAKE_IMP_ARGS=\"$argf\" \\\n\
             exec {exe} --ignored --exact --nocapture fake_imp_entrypoint\n\
         fi\n\
         FAKE_IMP_MODE={mode} FAKE_IMP_SELF=\"$0\" FAKE_IMP_ARGS=\"$argf\" FAKE_IMP_OUT=\"$outf\" \\\n\
           {exe} --ignored --exact --nocapture fake_imp_entrypoint >/dev/null 2>&1\n\
         cat \"$outf\"\n",
        ver = sh_quote(version),
        mode = sh_quote(mode),
        exe = sh_quote(&exe.to_string_lossy()),
    );
    fs::write(&path, script).expect("write fake imp");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod fake imp");
    path
}

fn flag_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn replace_symlink(target: &Path, link: &Path) {
    let _ = fs::remove_file(link);
    symlink(target, link).expect("symlink");
}

fn spawn_slot_worker(slot_bin: &Path) -> Child {
    let child = Command::new(slot_bin)
        .arg("__worker")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("spawn slot worker");
    // Wait briefly until the shim finishes `exec sleep 60` so `/proc/<pid>/environ` reflects
    // any exported marker (matching real `imp` waiting for its child's listening banner).
    #[cfg(target_os = "linux")]
    {
        let comm_path = format!("/proc/{}/comm", child.id());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if fs::read_to_string(&comm_path).is_ok_and(|c| c.trim() == "sleep") {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    child
}

async fn send_fake_ipc(sock: &Path, req: Value) -> Value {
    let mut s = UnixStream::connect(sock).await.expect("connect fake sock");
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    s.write_all(&line).await.unwrap();
    let mut r = BufReader::new(s);
    let mut buf = String::new();
    r.read_line(&mut buf).await.unwrap();
    serde_json::from_str(buf.trim()).unwrap_or_else(|_| json!({"ok": false}))
}

#[test]
#[ignore]
fn fake_imp_entrypoint() {
    let mode = std::env::var("FAKE_IMP_MODE").expect("FAKE_IMP_MODE");
    let self_bin = PathBuf::from(std::env::var("FAKE_IMP_SELF").expect("FAKE_IMP_SELF"));
    let args_path = PathBuf::from(std::env::var("FAKE_IMP_ARGS").expect("FAKE_IMP_ARGS"));
    let raw_args = fs::read_to_string(&args_path).unwrap_or_default();
    let _ = fs::remove_file(&args_path);
    let mut args: Vec<String> = raw_args.lines().map(str::to_string).collect();
    args.retain(|a| a != "--agent");

    let out_path = std::env::var("FAKE_IMP_OUT").ok().map(PathBuf::from);
    let write_out = |text: &str| {
        if let Some(ref p) = out_path {
            fs::write(p, text).expect("write out");
        } else {
            print!("{text}");
        }
    };

    let unified = mode.starts_with("unified");
    let state_dir = flag_val(&args, "--data-dir").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var("XDG_STATE_HOME").expect("XDG_STATE_HOME")).join("impromptu")
    });
    let slots_dir = state_dir.join("slots");
    let run_dir = state_dir.join("run");
    let sock_path = run_dir.join("supervise.sock");

    let first = args.first().map(String::as_str).unwrap_or("");
    let second = args.get(1).map(String::as_str).unwrap_or("");
    match (first, second) {
        ("--help", _) => {
            if unified {
                write_out("Usage: imp <command>\n\nLifecycle\n  up  Start\n  down  Stop\n  status  Status\n  upgrade  Upgrade\n\nConnect & Extend\n  pair  Pair\n  secret  Secret\n  pkg  Pkg\n\nOptions\n  --json\n  --agent\n");
            } else {
                write_out("Usage: imp <COMMAND>\n\nCommands:\n  up  Start\n  status  Status\n  pair  Pair\n  pkg  Pkg\n  secret  Secret\n  upgrade  Upgrade\n");
            }
        }
        ("up", "--help") | ("down", "--help") | ("pair", "--help") => {
            write_out(&format!("Usage: imp {first}\n"));
        }
        ("pkg", "--help") => {
            if unified {
                write_out("Commands:\n  list  List\n");
            } else {
                write_out("Commands:\n  list  List\n  status  Status\n");
            }
        }
        ("upgrade", "--help") => {
            if unified {
                write_out("Options:\n  --check\n  --rollback\n  --status\n");
            } else {
                write_out("Commands:\n  stage\n  apply\n  rollback\n  status\n");
            }
        }
        ("status", _) if args.iter().any(|a| a == "--json") => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let resp = rt.block_on(send_fake_ipc(&sock_path, json!({"op": "status"})));
            write_out(&format!("{}\n", json!({"triad": resp})));
        }
        ("status", _) => {
            if mode == "ansi_orphan" {
                write_out("\x1b[31mstatus: ok\x1b[0m\n");
            } else {
                write_out("status: ok\n");
            }
        }
        ("pkg", "list" | "status") | ("secret", "list") => write_out("ok\n"),
        ("down", _) => {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let _ = rt.block_on(send_fake_ipc(&sock_path, json!({"op": "shutdown"})));
            write_out("stopped\n");
        }
        ("upgrade", "stage") => {
            let slot = flag_val(&args, "--slot").expect("slot");
            let bin = PathBuf::from(flag_val(&args, "--bin").expect("bin"));
            let staging = slots_dir.join(format!("staging-{slot}"));
            fs::create_dir_all(staging.join("bin")).unwrap();
            fs::copy(&bin, staging.join("bin/imp")).unwrap();
            fs::set_permissions(staging.join("bin/imp"), fs::Permissions::from_mode(0o755)).unwrap();
            write_out(&json!({
                "slot_id": slot,
                "staging_dir": staging,
                "canary_passed": mode != "legacy_canary_false",
            }).to_string());
        }
        ("upgrade", "apply") => {
            let slot = flag_val(&args, "--slot").expect("slot");
            let staging = PathBuf::from(flag_val(&args, "--staging-dir").expect("staging-dir"));
            let dst = slots_dir.join(&slot);
            let _ = fs::remove_dir_all(&dst);
            fs::rename(&staging, &dst).unwrap();
            let prev = fs::read_link(slots_dir.join("current")).unwrap();
            replace_symlink(&prev, &slots_dir.join("lkg"));
            replace_symlink(Path::new(&slot), &slots_dir.join("current"));
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let _ = rt.block_on(send_fake_ipc(&sock_path, json!({"op": "fake_reload", "slot": slot})));
            // Legacy mode intentionally leaves `<home>/.local/bin/imp` un-updated (split-brain).
            write_out(&json!({"ok": true, "active_slot": slot}).to_string());
        }
        ("upgrade", "rollback") => {
            let lkg = fs::read_link(slots_dir.join("lkg")).unwrap();
            replace_symlink(&lkg, &slots_dir.join("current"));
            // Legacy mode intentionally does NOT reload the live supervisor.
            write_out(&json!({
                "restored_slot": lkg,
                "supervisor_live": true,
                "supervisor_restart_required": true,
            }).to_string());
        }
        ("upgrade", _) if unified && args.iter().any(|a| a == "--rollback") => {
            let lkg = fs::read_link(slots_dir.join("lkg")).unwrap();
            replace_symlink(&lkg, &slots_dir.join("current"));
            let cli_link = PathBuf::from(std::env::var("HOME").unwrap()).join(".local/bin/imp");
            replace_symlink(&slots_dir.join("current/bin/imp"), &cli_link);
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let _ = rt.block_on(send_fake_ipc(
                &sock_path,
                json!({"op": "fake_reload", "slot": lkg.to_string_lossy()}),
            ));
            if mode == "unified_missing_active_slot" {
                let _ = fs::remove_file(&sock_path);
            }
            if mode == "unified_bad_rollback_json" {
                write_out("not-json\n");
            } else {
                write_out(&json!({
                    "restored_slot": lkg,
                    "supervisor_restart_required": false,
                }).to_string());
            }
        }
        ("upgrade", _) if unified => {
            let slot = flag_val(&args, "--slot").expect("slot");
            let bin = PathBuf::from(flag_val(&args, "--bin").expect("bin"));
            let dst = slots_dir.join(&slot);
            fs::create_dir_all(dst.join("bin")).unwrap();
            fs::copy(&bin, dst.join("bin/imp")).unwrap();
            fs::set_permissions(dst.join("bin/imp"), fs::Permissions::from_mode(0o755)).unwrap();
            let prev = fs::read_link(slots_dir.join("current")).unwrap();
            replace_symlink(&prev, &slots_dir.join("lkg"));
            replace_symlink(Path::new(&slot), &slots_dir.join("current"));
            let cli_link = PathBuf::from(std::env::var("HOME").unwrap()).join(".local/bin/imp");
            replace_symlink(&slots_dir.join("current/bin/imp"), &cli_link);
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let _ = rt.block_on(send_fake_ipc(&sock_path, json!({"op": "fake_reload", "slot": slot})));
            match mode.as_str() {
                "unified_canary_false" => {
                    write_out(&json!({"ok": true, "canary_passed": false, "active_slot": slot}).to_string());
                }
                "unified_canary_missing" => write_out("{}"),
                "unified_bad_json" => write_out("not-json\n"),
                _ => {
                    write_out(&json!({"ok": true, "canary_passed": true, "active_slot": slot}).to_string());
                }
            }
        }
        ("up", _) => {
            let port: u16 = flag_val(&args, "--port").and_then(|s| s.parse().ok()).unwrap_or(0);
            fs::create_dir_all(&run_dir).unwrap();
            let init_slot = slots_dir.join("slot-initial");
            if !slots_dir.join("current").exists() {
                fs::create_dir_all(init_slot.join("bin")).unwrap();
                fs::copy(&self_bin, init_slot.join("bin/imp")).unwrap();
                fs::set_permissions(init_slot.join("bin/imp"), fs::Permissions::from_mode(0o755)).unwrap();
                replace_symlink(Path::new("slot-initial"), &slots_dir.join("current"));
                replace_symlink(Path::new("slot-initial"), &slots_dir.join("lkg"));
            }
            let auth_path = run_dir.join("store_auth.toml");
            let store_path = state_dir.join("store.db");
            if mode == "unified_drop_auth" && store_path.exists() {
                let _ = fs::remove_file(&auth_path);
            } else if !auth_path.exists() {
                fs::write(&auth_path, "instance_id = \"stable-1\"\n").unwrap();
            }
            if !store_path.exists() {
                fs::write(&store_path, "fake-sqlite").unwrap();
            }
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            rt.block_on(run_fake_supervisor(mode, port, slots_dir, sock_path));
        }
        _ => std::process::exit(2),
    }
}

async fn run_fake_supervisor(mode: String, port: u16, slots_dir: PathBuf, sock_path: PathBuf) {
    let boot_id = format!("boot-{}", std::process::id());
    let bid = boot_id.clone();
    let cfg_path = PathBuf::from(std::env::var("XDG_CONFIG_HOME").expect("XDG_CONFIG_HOME"))
        .join("impromptu/config.toml");
    let cfg_for_http = cfg_path.clone();
    let no_lead = mode == "unified_no_lead";
    let app = Router::new()
        .route("/readyz", get(move || {
            let b = bid.clone();
            async move { Json(json!({"ok": true, "boot_id": b})) }
        }))
        .route("/stores/primary/api/v1/query", post(move || {
            let p = cfg_for_http.clone();
            async move {
                let has_model = !no_lead
                    && fs::read_to_string(&p)
                        .ok()
                        .is_some_and(|s| s.contains("default = \"echo:flywheel\""));
                let items = if has_model {
                    json!([{
                        "node": {
                            "id": "agent:lead",
                            "tags": ["actor", "agent", "role:lead"],
                            "deleted": false,
                        }
                    }])
                } else {
                    json!([])
                };
                Json(json!({"result": {"items": items}}))
            }
        }))
        .route("/", get(|| async { "<!doctype html><html><body>ok</body></html>" }));
    let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("bind fake ui");
    let bound_port = listener.local_addr().unwrap().port();
    let ui_url = format!("http://127.0.0.1:{bound_port}");

    let cur_slot = fs::read_link(slots_dir.join("current"))
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let worker = spawn_slot_worker(&slots_dir.join("current/bin/imp"));
    let state = Arc::new(Mutex::new((cur_slot, worker)));

    let _ = fs::remove_file(&sock_path);
    let unix = UnixListener::bind(&sock_path).expect("bind fake sock");
    let stop = Arc::new(Notify::new());

    let stop_http = Arc::clone(&stop);
    let http_task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async move { stop_http.notified().await })
            .await;
    });

    println!(
        "{}",
        json!({"event": "triad_ready", "ui_url": ui_url, "supervisor_pid": std::process::id()})
    );

    loop {
        tokio::select! {
            _ = stop.notified() => break,
            accepted = unix.accept() => {
                let Ok((stream, _)) = accepted else { break; };
                let (r, mut w) = stream.into_split();
                let mut line = String::new();
                if BufReader::new(r).read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap_or_default();
                let op = req.get("op").and_then(Value::as_str).unwrap_or("");
                let resp = match op {
                    "status" | "ps" => {
                        let g = state.lock().unwrap();
                        let has_model = fs::read_to_string(&cfg_path)
                            .ok()
                            .is_some_and(|s| s.contains("default = \"echo:flywheel\""));
                        let lead = if no_lead {
                            Value::Null
                        } else if has_model {
                            json!({
                                "state": "ready",
                                "pid": g.1.id(),
                                "provider": "echo",
                                "model": "echo:flywheel",
                                "restarts": 0,
                            })
                        } else {
                            json!({
                                "state": "waiting_for_provider",
                                "reason": "no model provider enabled",
                                "restarts": 0,
                            })
                        };
                        json!({
                            "ok": true,
                            "ready": true,
                            "supervisor_pid": std::process::id(),
                            "ui_url": ui_url,
                            "active_slot": g.0,
                            "processes": [{"name": "ui", "pid": g.1.id(), "running": true}],
                            "lead": lead,
                        })
                    }
                    "fake_reload" => {
                        let slot = req.get("slot").and_then(Value::as_str).unwrap_or("").to_string();
                        let mut g = state.lock().unwrap();
                        let _ = g.1.kill();
                        let _ = g.1.wait();
                        g.1 = spawn_slot_worker(&slots_dir.join("current/bin/imp"));
                        g.0 = slot.clone();
                        json!({"ok": true, "active_slot": slot})
                    }
                    "shutdown" => {
                        stop.notify_waiters();
                        json!({"ok": true, "shutting_down": true})
                    }
                    _ => json!({"ok": false, "error": "unknown op"}),
                };
                let mut out = serde_json::to_vec(&resp).unwrap();
                out.push(b'\n');
                let _ = w.write_all(&out).await;
                if op == "shutdown" {
                    break;
                }
            }
        }
    }

    stop.notify_waiters();
    let _ = http_task.await;
    if mode != "ansi_orphan" {
        let mut g = state.lock().unwrap();
        let _ = g.1.kill();
        let _ = g.1.wait();
    }
    let _ = fs::remove_file(&sock_path);
}

#[tokio::test]
async fn hermetic_oss_loop_unified_grammar_passes_all_five_stages() {
    let td = tempfile::tempdir().expect("tempdir");
    let fake_imp = write_fake_imp(td.path(), "imp", "unified", "0.1.0");
    let orig_bytes = fs::read(&fake_imp).unwrap();

    let cfg = OssLoopConfig {
        imp_bin: Some(fake_imp.clone()),
        skip_browser: true,
        timeout: Duration::from_secs(60),
        soak_secs: 0,
        teardown_grace: Duration::from_secs(5),
        ..OssLoopConfig::default()
    };
    let report = run_oss_loop_with_cancel(cfg, CancellationToken::new())
        .await
        .expect("run oss loop");
    assert!(report.passed, "expected pass:\n{}", format_oss_report_text(&report));
    assert_eq!(report.stages.len(), 5);
    assert!(report.stages.iter().all(|s| s.status == OssStageStatus::Passed));
    assert!(report.capabilities.has_down);
    assert!(report.capabilities.has_agent_flag);
    assert_eq!(report.capabilities.upgrade_grammar, UpgradeGrammar::UnifiedFlags);
    assert!(report.split_brain_findings.is_empty());
    assert!(report.sandbox_removed);
    assert!(report.kept_tmp_dir.is_none());
    assert_eq!(fs::read(&fake_imp).unwrap(), orig_bytes, "caller --imp-bin must never be mutated");
}

#[tokio::test]
async fn oss_loop_fails_when_supervisor_omits_lead_agent() {
    let td = tempfile::tempdir().expect("tempdir");
    let fake_imp = write_fake_imp(td.path(), "imp", "unified_no_lead", "0.1.0");
    let cfg = OssLoopConfig {
        imp_bin: Some(fake_imp),
        skip_browser: true,
        timeout: Duration::from_secs(60),
        soak_secs: 0,
        teardown_grace: Duration::from_secs(5),
        ..OssLoopConfig::default()
    };
    let report = run_oss_loop_with_cancel(cfg, CancellationToken::new())
        .await
        .expect("run oss loop");
    assert!(!report.passed, "expected failure when triad.lead is missing");
    let stage = |id: OssStageId| report.stages.iter().find(|s| s.id == id).unwrap();
    assert_eq!(stage(OssStageId::FreshBringUp).status, OssStageStatus::Failed);
    assert!(stage(OssStageId::FreshBringUp)
        .failures
        .iter()
        .any(|f| f.contains("triad.lead")));
    assert_eq!(stage(OssStageId::TeardownRestart).status, OssStageStatus::Failed);
    assert!(stage(OssStageId::TeardownRestart)
        .failures
        .iter()
        .any(|f| f.contains("triad.lead")));
    assert_eq!(stage(OssStageId::Cleanup).status, OssStageStatus::Passed);
}

#[tokio::test]
async fn hermetic_oss_loop_legacy_grammar_detects_split_brain() {
    let td = tempfile::tempdir().expect("tempdir");
    let fake_imp = write_fake_imp(td.path(), "imp", "legacy", "0.1.0");

    let cfg = OssLoopConfig {
        imp_bin: Some(fake_imp),
        skip_browser: true,
        timeout: Duration::from_secs(60),
        soak_secs: 0,
        teardown_grace: Duration::from_secs(5),
        ..OssLoopConfig::default()
    };
    let report = run_oss_loop_with_cancel(cfg, CancellationToken::new())
        .await
        .expect("run oss loop");
    assert!(!report.passed, "legacy split-brain must fail Stage 4");
    let status_of = |id: OssStageId| report.stages.iter().find(|s| s.id == id).unwrap().status;
    assert_eq!(status_of(OssStageId::CliSurface), OssStageStatus::Passed);
    assert_eq!(status_of(OssStageId::FreshBringUp), OssStageStatus::Passed);
    assert_eq!(status_of(OssStageId::TeardownRestart), OssStageStatus::Passed);
    assert_eq!(status_of(OssStageId::UpgradeRollback), OssStageStatus::Failed);
    assert_eq!(status_of(OssStageId::Cleanup), OssStageStatus::Passed);
    assert!(report.split_brain_findings.iter().any(|f| f.kind == SplitBrainKind::CliSlotMismatch));
    assert!(report.split_brain_findings.iter().any(|f| f.kind == SplitBrainKind::TriadSlotMismatch));
    assert!(report.sandbox_removed);
}

#[tokio::test]
async fn hermetic_oss_loop_detects_ansi_leak_and_reaps_orphan_with_keep_tmp() {
    let td = tempfile::tempdir().expect("tempdir");
    let fake_imp = write_fake_imp(td.path(), "imp", "ansi_orphan", "0.1.0");

    let cfg = OssLoopConfig {
        imp_bin: Some(fake_imp),
        skip_browser: true,
        keep_tmp: true,
        timeout: Duration::from_secs(60),
        soak_secs: 0,
        teardown_grace: Duration::from_millis(600),
        ..OssLoopConfig::default()
    };
    let report = run_oss_loop_with_cancel(cfg, CancellationToken::new())
        .await
        .expect("run oss loop");
    assert!(!report.passed);
    let stage = |id: OssStageId| report.stages.iter().find(|s| s.id == id).unwrap();
    assert_eq!(stage(OssStageId::CliSurface).status, OssStageStatus::Failed);
    assert!(stage(OssStageId::CliSurface).summary.contains("ANSI leak(s)"));
    assert!(stage(OssStageId::CliSurface).failures.iter().any(|f| f.contains("ANSI")));
    assert_eq!(stage(OssStageId::TeardownRestart).status, OssStageStatus::Failed);
    assert!(stage(OssStageId::TeardownRestart).failures.iter().any(|f| f.contains("orphan")));
    assert_eq!(stage(OssStageId::Cleanup).status, OssStageStatus::Passed);
    let kept = report.kept_tmp_dir.expect("kept_tmp_dir");
    assert!(kept.is_dir());
    let _ = fs::remove_dir_all(&kept);
}

#[tokio::test]
async fn hermetic_oss_loop_fails_closed_on_missing_chrome_and_handles_cancel() {
    let td = tempfile::tempdir().expect("tempdir");
    let fake_imp = write_fake_imp(td.path(), "imp", "unified", "0.1.0");

    let bad_chrome = OssLoopConfig {
        imp_bin: Some(fake_imp.clone()),
        skip_browser: false,
        chrome_bin: Some(td.path().join("does-not-exist-chrome")),
        ..OssLoopConfig::default()
    };
    let err = run_oss_loop_with_cancel(bad_chrome, CancellationToken::new())
        .await
        .expect_err("missing --chrome must fail closed");
    assert!(err.contains("missing or not executable"), "got: {err}");

    let cancel = CancellationToken::new();
    cancel.cancel();
    let cfg = OssLoopConfig {
        imp_bin: Some(fake_imp),
        skip_browser: true,
        ..OssLoopConfig::default()
    };
    let report = run_oss_loop_with_cancel(cfg, cancel).await.expect("cancelled report");
    assert!(report.cancelled);
    assert!(!report.passed);
    assert!(report.sandbox_removed);
    assert_eq!(
        report.stages.last().map(|s| (s.id, s.status)),
        Some((OssStageId::Cleanup, OssStageStatus::Passed))
    );
}

#[tokio::test]
async fn hermetic_oss_loop_fails_closed_on_canary_json_ipc_and_deleted_auth() {
    let cases = [
        ("unified_canary_false", OssStageId::UpgradeRollback, "canary_passed=Some(false)"),
        ("unified_canary_missing", OssStageId::UpgradeRollback, "canary_passed=None"),
        ("unified_bad_json", OssStageId::UpgradeRollback, "invalid `imp upgrade --json`"),
        ("unified_bad_rollback_json", OssStageId::UpgradeRollback, "invalid upgrade rollback `--json`"),
        ("unified_missing_active_slot", OssStageId::UpgradeRollback, "active_slot unavailable"),
        ("legacy_canary_false", OssStageId::UpgradeRollback, "canary_passed=Some(false)"),
        ("unified_drop_auth", OssStageId::TeardownRestart, "store_auth.toml changed or disappeared"),
    ];
    for (mode, expected_stage, needle) in cases {
        let td = tempfile::tempdir().expect("tempdir");
        let fake_imp = write_fake_imp(td.path(), "imp", mode, "0.1.0");
        let cfg = OssLoopConfig {
            imp_bin: Some(fake_imp),
            skip_browser: true,
            timeout: Duration::from_secs(60),
            soak_secs: 0,
            teardown_grace: Duration::from_secs(2),
            ..OssLoopConfig::default()
        };
        let report = run_oss_loop_with_cancel(cfg, CancellationToken::new())
            .await
            .expect("run oss loop");
        assert!(!report.passed, "mode {mode} must fail");
        let st = report.stages.iter().find(|s| s.id == expected_stage).unwrap();
        assert_eq!(
            st.status,
            OssStageStatus::Failed,
            "mode {mode}:\n{}",
            format_oss_report_text(&report)
        );
        assert!(
            st.failures.iter().any(|f| f.contains(needle)),
            "mode {mode} missing '{needle}' in {:?}",
            st.failures
        );
        if mode == "legacy_canary_false" {
            let applied = st.details.as_ref().and_then(|d| d.get("applied")).and_then(Value::as_bool);
            assert_eq!(applied, Some(false), "failed canary must skip `imp upgrade apply`");
        }
        if mode == "unified_canary_missing" {
            let cp = st.details.as_ref().and_then(|d| d.get("canary_passed"));
            assert_eq!(cp, Some(&Value::Null), "missing canary_passed must not fabricate true");
        }
        assert!(report.sandbox_removed, "mode {mode} must remove sandbox");
    }
}
