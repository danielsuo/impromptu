use impromptu_host::process::{
    reap_stale_pgids, resolve_pgid_manifest_dir, systemd_user_scope_available,
    wrap_command_in_systemd_scope, ChildProcessGroup, ChildStdio, PgidManifest,
    ProcessSpawnOptions, SystemdScopeConfig, IMP_PGID_DIR_ENV,
};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tempfile::TempDir;

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
}

#[cfg(unix)]
fn is_pgid_alive(pgid: u32) -> bool {
    nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pgid as i32), None).is_ok()
}

#[test]
fn pgid_manifest_persisted_on_spawn_and_removed_on_drop() {
    let dir = TempDir::new().unwrap();
    let mut cmd = Command::new("sleep");
    cmd.arg("30");

    let group = ChildProcessGroup::spawn_with_options(
        cmd,
        ProcessSpawnOptions {
            kill_on_drop: true,
            manifest_dir: Some(dir.path().to_path_buf()),
            systemd_scope: SystemdScopeConfig::default(),
            ..Default::default()
        },
    )
    .unwrap();
    let pgid = group.id();
    let mpath = group.manifest_path().expect("manifest path").to_path_buf();
    let fname = mpath.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        fname.starts_with(&format!("pgid-{}-{pgid}-", std::process::id())),
        "manifest filename should include parent_pid and pgid: {fname}"
    );
    assert!(mpath.is_file(), "expected manifest file {}", mpath.display());

    let raw = fs::read_to_string(&mpath).unwrap();
    let manifest: PgidManifest = serde_json::from_str(&raw).unwrap();
    assert_eq!(manifest.pid, pgid);
    assert_eq!(manifest.pgid, pgid);
    assert_eq!(manifest.command, "sleep");
    assert_eq!(manifest.parent_pid, std::process::id());
    assert!(manifest.created_ms > 0);
    #[cfg(target_os = "linux")]
    {
        assert!(manifest.start_ticks.is_some());
        assert!(manifest.parent_start_ticks.is_some());
    }

    drop(group);
    assert!(!mpath.exists(), "manifest should be removed on drop");
    #[cfg(unix)]
    {
        std::thread::sleep(Duration::from_millis(50));
        assert!(!is_pgid_alive(pgid), "process group {pgid} should be dead after drop");
    }
}

#[test]
fn pgid_manifest_removed_on_wait_and_disarm() {
    let dir = TempDir::new().unwrap();
    let cmd = Command::new("true");
    let mut group = ChildProcessGroup::spawn_with_options(
        cmd,
        ProcessSpawnOptions {
            kill_on_drop: true,
            manifest_dir: Some(dir.path().to_path_buf()),
            systemd_scope: SystemdScopeConfig::default(),
            ..Default::default()
        },
    )
    .unwrap();
    let mpath = group.manifest_path().unwrap().to_path_buf();
    assert!(mpath.is_file());
    let st = group.wait().unwrap();
    assert!(st.success());
    group.disarm();
    assert!(!mpath.exists(), "manifest should be removed after wait/disarm");
    assert!(resolve_pgid_manifest_dir(Some(dir.path())) == Some(dir.path().to_path_buf()));
    let _ = IMP_PGID_DIR_ENV;
}

#[cfg(unix)]
#[test]
fn reap_stale_pgids_reaps_orphaned_group_and_guards_live_parent_and_pid_reuse() {
    let dir = TempDir::new().unwrap();

    // 1) Active child owned by THIS live parent: reap_stale_pgids must skip it.
    let mut live_cmd = Command::new("sleep");
    live_cmd.arg("30");
    let mut live_group = ChildProcessGroup::spawn_with_options(
        live_cmd,
        ProcessSpawnOptions {
            kill_on_drop: true,
            manifest_dir: Some(dir.path().to_path_buf()),
            systemd_scope: SystemdScopeConfig::default(),
            ..Default::default()
        },
    )
    .unwrap();
    let live_pgid = live_group.id();
    let live_mpath = live_group.manifest_path().unwrap().to_path_buf();

    // 2) Simulated crashed parent: spawn a short-lived `sh` leader that leaves a detached `sleep 30`
    //    grandchild in its PGID and exits (reaped cleanly), then write a stale manifest for that PGID.
    let mut orphan_cmd = Command::new("sh");
    orphan_cmd
        .args(["-c", "sleep 30 >/dev/null 2>&1 & echo $!"])
        .stdout(std::process::Stdio::piped());
    let mut orphan_track = ChildProcessGroup::spawn_with_options(
        orphan_cmd,
        ProcessSpawnOptions {
            kill_on_drop: false,
            manifest_dir: Some(dir.path().to_path_buf()),
            systemd_scope: SystemdScopeConfig::default(),
            ..Default::default()
        },
    )
    .unwrap();
    let orphan_pgid = orphan_track.id();
    let orphan_orig_path = orphan_track.manifest_path().unwrap().to_path_buf();
    let mut orphan_manifest: PgidManifest =
        serde_json::from_str(&fs::read_to_string(&orphan_orig_path).unwrap()).unwrap();
    let (_, stdout, _) = orphan_track.take_std_pipes();
    let mut sleep_pid_str = String::new();
    std::io::Read::read_to_string(&mut stdout.unwrap(), &mut sleep_pid_str).unwrap();
    let sleep_pid: u32 = sleep_pid_str.trim().parse().expect("detached sleep pid");
    let _ = orphan_track.wait();
    orphan_track.disarm();
    orphan_manifest.parent_pid = 999_999_999;
    orphan_manifest.parent_start_ticks = Some(1);
    fs::write(&orphan_orig_path, serde_json::to_vec(&orphan_manifest).unwrap()).unwrap();

    // 3) PID-reuse hazard: spawn a separate unrelated `sleep 30`, write a stale manifest pointing
    //    at its PID/PGID but with mismatched start_ticks + command. Must NOT be killed!
    let mut innocent_cmd = Command::new("sleep");
    innocent_cmd.arg("30");
    let mut innocent_group = ChildProcessGroup::spawn(innocent_cmd, true).unwrap();
    let innocent_pgid = innocent_group.id();
    let reused_manifest = PgidManifest {
        pid: innocent_pgid,
        pgid: innocent_pgid,
        command: "definitely-not-sleep".into(),
        start_ticks: Some(1),
        parent_pid: 999_999_999,
        parent_start_ticks: Some(1),
        created_ms: 1,
    };
    let reused_path = dir.path().join("pgid-reused.json");
    fs::write(&reused_path, serde_json::to_vec(&reused_manifest).unwrap()).unwrap();

    // 4) Fail-closed PGID member fallback: when leader PID is dead and `start_ticks` is None,
    //    reap_stale_pgids must NOT kill a live process in that PGID.
    let fail_closed_manifest = PgidManifest {
        pid: 999_999_998,
        pgid: innocent_pgid,
        command: "unknown".into(),
        start_ticks: None,
        parent_pid: 999_999_999,
        parent_start_ticks: Some(1),
        created_ms: 1,
    };
    let fail_closed_path = dir.path().join("pgid-fail-closed.json");
    fs::write(&fail_closed_path, serde_json::to_vec(&fail_closed_manifest).unwrap()).unwrap();

    // 5) Self-PGID guard: stale manifest pointing to our own PGID must never signal self.
    let self_pgid = nix::unistd::getpgrp().as_raw() as u32;
    let self_manifest = PgidManifest {
        pid: self_pgid,
        pgid: self_pgid,
        command: "self".into(),
        start_ticks: Some(1),
        parent_pid: 999_999_999,
        parent_start_ticks: Some(1),
        created_ms: 1,
    };
    let self_path = dir.path().join("pgid-self.json");
    fs::write(&self_path, serde_json::to_vec(&self_manifest).unwrap()).unwrap();

    // 6) Corrupt manifest file.
    let corrupt_path = dir.path().join("pgid-corrupt.json");
    fs::write(&corrupt_path, b"{not valid json").unwrap();

    let summary = reap_stale_pgids(dir.path()).unwrap();
    assert_eq!(summary.reaped, 1, "summary={summary:?}");
    assert_eq!(summary.skipped_live_parent, 1, "summary={summary:?}");
    assert_eq!(summary.skipped_pid_reuse, 3, "summary={summary:?}");
    assert_eq!(summary.removed_corrupt, 1, "summary={summary:?}");

    assert!(!orphan_orig_path.exists());
    assert!(!reused_path.exists());
    assert!(!fail_closed_path.exists());
    assert!(!self_path.exists());
    assert!(!corrupt_path.exists());
    assert!(live_mpath.is_file(), "live parent's manifest must stay intact");

    let mut reaped_dead = false;
    for _ in 0..40 {
        let sleep_alive = std::fs::read_to_string(format!("/proc/{sleep_pid}/stat"))
            .ok()
            .and_then(|s| s.rsplit_once(')').map(|(_, r)| r.trim_start().chars().next()))
            .flatten()
            .is_some_and(|st| st != 'Z' && st != 'X');
        if !is_pgid_alive(orphan_pgid) || !sleep_alive {
            reaped_dead = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(reaped_dead, "orphan PGID {orphan_pgid} / sleep {sleep_pid} should be reaped");
    assert!(is_pgid_alive(live_pgid), "live parent's PGID must remain alive");
    assert!(is_pgid_alive(innocent_pgid), "reused PID PGID must remain alive");

    live_group.kill_group();
    let _ = live_group.wait();
    innocent_group.kill_group();
    let _ = innocent_group.wait();
}

#[cfg(unix)]
#[test]
fn systemd_scope_wraps_with_stub_and_falls_back_cleanly_when_unavailable() {
    let dir = TempDir::new().unwrap();

    // 1) Missing binary -> clean fallback (cmd preserved, scoped = false).
    let missing_bin = dir.path().join("no-such-systemd-run");
    assert!(!systemd_user_scope_available(Some(&missing_bin)));
    let mut cmd_missing = Command::new("echo");
    cmd_missing.arg("hello").env("IMP_TEST_KEEP", "1");
    let (res_cmd, scoped) = wrap_command_in_systemd_scope(
        cmd_missing,
        &SystemdScopeConfig {
            enabled: true,
            memory_max: Some("512M".into()),
            systemd_run_bin: Some(missing_bin),
            ..Default::default()
        },
    );
    assert!(!scoped);
    assert_eq!(res_cmd.get_program(), "echo");

    // 2) Failing stub systemd-run -> probe returns false, fallback preserves command.
    let failing_stub = dir.path().join("systemd-run-fail");
    write_exec_script(&failing_stub, "#!/bin/sh\nexit 1\n");
    assert!(!systemd_user_scope_available(Some(&failing_stub)));
    let mut cmd_fail = Command::new("echo");
    cmd_fail.arg("fallback");
    let (res_fail, scoped_fail) = wrap_command_in_systemd_scope(
        cmd_fail,
        &SystemdScopeConfig {
            enabled: true,
            systemd_run_bin: Some(failing_stub),
            ..Default::default()
        },
    );
    assert!(!scoped_fail);
    assert_eq!(res_fail.get_program(), "echo");

    // 3) Working stub systemd-run -> wraps args, preserves env/cwd, and executes cleanly.
    let args_log = dir.path().join("scope_args.log");
    let ok_stub = dir.path().join("systemd-run-ok");
    write_exec_script(
        &ok_stub,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"{}\"\nwhile [ \"$#\" -gt 0 ]; do\n  if [ \"$1\" = \"--\" ]; then shift; break; fi\n  shift\ndone\nexec \"$@\"\n",
            args_log.display()
        ),
    );
    assert!(systemd_user_scope_available(Some(&ok_stub)));
    let mut cmd_ok = Command::new("true");
    cmd_ok.current_dir(dir.path()).env("IMP_SCOPE_ENV", "yes");
    let cfg_ok = SystemdScopeConfig {
        enabled: true,
        memory_max: Some("512M".into()),
        memory_high: Some("256M".into()),
        oom_policy: Some("kill".into()),
        unit_prefix: Some("imp-test".into()),
        systemd_run_bin: Some(ok_stub.clone()),
    };
    let (wrapped, scoped_ok) = wrap_command_in_systemd_scope(cmd_ok, &cfg_ok);
    assert!(scoped_ok);
    assert_eq!(wrapped.get_program(), ok_stub.as_os_str());
    let argv: Vec<String> = wrapped.get_args().map(|s| s.to_string_lossy().into_owned()).collect();
    assert!(argv.contains(&"--user".to_string()));
    assert!(argv.contains(&"--scope".to_string()));
    assert!(argv.contains(&"MemoryMax=512M".to_string()));
    assert!(argv.contains(&"MemoryHigh=256M".to_string()));
    assert!(argv.contains(&"OOMPolicy=kill".to_string()));
    assert!(argv.iter().any(|a| a.starts_with("--unit=imp-test-")));

    // End-to-end ChildProcessGroup::spawn_with_options with both manifest + scope stub + piped stdout.
    let manifest_dir = dir.path().join("pgids");
    let mut scoped_echo = Command::new("sh");
    scoped_echo.args(["-c", "printf 'scoped-stdout-ok\\n'"]);
    let mut group = ChildProcessGroup::spawn_with_options(
        scoped_echo,
        ProcessSpawnOptions {
            kill_on_drop: true,
            manifest_dir: Some(manifest_dir),
            systemd_scope: cfg_ok,
            stdout: Some(ChildStdio::Piped),
            ..Default::default()
        },
    )
    .unwrap();
    let mpath = group.manifest_path().unwrap().to_path_buf();
    let (_, stdout, _) = group.take_std_pipes();
    let mut captured = String::new();
    std::io::Read::read_to_string(&mut stdout.unwrap(), &mut captured).unwrap();
    let st = group.wait().unwrap();
    assert!(st.success());
    assert_eq!(captured, "scoped-stdout-ok\n");
    assert!(!mpath.exists());
    let logged = fs::read_to_string(&args_log).unwrap();
    assert!(logged.contains("MemoryMax=512M"), "logged={logged}");
}

#[cfg(unix)]
#[test]
fn spawn_with_options_kills_child_when_manifest_persist_fails() {
    let dir = TempDir::new().unwrap();
    let blocking_file = dir.path().join("not_a_dir");
    fs::write(&blocking_file, b"occupied").unwrap();
    let marker = dir.path().join("child_pid");

    let mut cmd = Command::new("sh");
    cmd.args(["-c", &format!("echo $$ > \"{}\"; sleep 30", marker.display())]);
    let res = ChildProcessGroup::spawn_with_options(
        cmd,
        ProcessSpawnOptions {
            kill_on_drop: false,
            manifest_dir: Some(blocking_file),
            systemd_scope: SystemdScopeConfig::default(),
            ..Default::default()
        },
    );
    assert!(res.is_err(), "manifest write under a regular file must fail");
    if let Ok(raw) = fs::read_to_string(&marker) {
        if let Ok(pid) = raw.trim().parse::<u32>() {
            std::thread::sleep(Duration::from_millis(50));
            assert!(!is_pgid_alive(pid), "leaked child PGID {pid} after manifest error");
        }
    }
}

#[cfg(unix)]
#[test]
fn host_spill_dir_enforces_private_mode_rejects_symlinks_and_prunes_by_filter() {
    use impromptu_host::spill::{
        ensure_private_spill_dir, prune_spill_dir_matching, write_private_spill_file,
    };
    use std::sync::atomic::AtomicU64;

    let tmp = TempDir::new().unwrap();
    let priv_dir = tmp.path().join("nested").join("spill");
    ensure_private_spill_dir(&priv_dir).unwrap();
    assert_eq!(fs::metadata(&priv_dir).unwrap().permissions().mode() & 0o777, 0o700);

    // Symlinks and overly permissive directories must be rejected.
    let link_dir = tmp.path().join("link_spill");
    std::os::unix::fs::symlink(&priv_dir, &link_dir).unwrap();
    assert!(ensure_private_spill_dir(&link_dir).is_err());

    let shared_dir = tmp.path().join("shared_spill");
    fs::create_dir(&shared_dir).unwrap();
    fs::set_permissions(&shared_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(ensure_private_spill_dir(&shared_dir).is_err());

    // Prefix/suffix-filtered pruning leaves unrelated files untouched.
    let seq = AtomicU64::new(0);
    let f1 = write_private_spill_file(&priv_dir, "keep-me", &seq, b"keep").unwrap();
    assert_eq!(fs::metadata(&f1).unwrap().permissions().mode() & 0o777, 0o600);
    let old = priv_dir.join("wait_race-old.txt");
    let new = priv_dir.join("wait_race-new.txt");
    fs::File::create(&old)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(120))
        .unwrap();
    fs::write(&new, b"new").unwrap();
    prune_spill_dir_matching(&priv_dir, Duration::from_secs(60), 10, Some("wait_race-"), Some(".txt"));
    assert!(!old.exists());
    assert!(new.exists());
    assert!(f1.exists());
}

#[test]
fn host_remote_target_validation_blocks_injection_and_builds_safe_argv() {
    use impromptu_host::remote::{
        posix_shell_quote, validate_posix_root, validate_safe_target_token, ContainerBackend,
        RemoteSshSpec,
    };

    assert_eq!(posix_shell_quote("a'b").unwrap(), "'a'\\''b'");
    assert!(posix_shell_quote("bad\0").is_err());
    assert!(validate_safe_target_token("token", "-oProxyCommand=id").is_err());
    assert!(validate_safe_target_token("token", "bad;id").is_err());
    assert_eq!(validate_posix_root("root", "/a/./b/").unwrap(), "/a/b");
    assert!(validate_posix_root("root", "/a/../b").is_err());

    let ctr = ContainerBackend::run("alpine:3.20", "/work")
        .with_read_only(true)
        .with_env_passthrough(vec!["RUST_LOG".into()]);
    let (bin, argv, keys) = ctr.build_sh_command("echo ok").unwrap();
    assert_eq!(bin, "docker");
    assert_eq!(keys, vec!["RUST_LOG"]);
    assert!(argv.contains(&"--read-only".to_string()));
    assert!(argv.contains(&"--network=none".to_string()));

    let ssh = RemoteSshSpec::new("user@host", "/remote/ws").with_port(2222);
    let (sbin, sargv) = ssh.build_sh_command(Some("/remote/ws/sub"), "ls").unwrap();
    assert_eq!(sbin, "ssh");
    assert!(sargv.windows(2).any(|w| w == ["-p", "2222"]));
    assert_eq!(sargv.last().map(String::as_str), Some("cd '/remote/ws/sub' && ls"));
}

#[cfg(target_os = "linux")]
fn is_pid_running(pid: u32) -> bool {
    let Ok(raw) = i32::try_from(pid) else {
        return false;
    };
    if nix::sys::signal::kill(nix::unistd::Pid::from_raw(raw), None).is_err() {
        return false;
    }
    if let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) {
        if let Some((_, rest)) = stat.rsplit_once(')') {
            if rest.trim_start().starts_with('Z') {
                return false;
            }
        }
    }
    true
}

#[cfg(target_os = "linux")]
struct PidKillGuard(u32);

#[cfg(target_os = "linux")]
impl Drop for PidKillGuard {
    fn drop(&mut self) {
        if let Ok(raw) = i32::try_from(self.0) {
            let _ = nix::sys::signal::kill(
                nix::unistd::Pid::from_raw(raw),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn wait_for_file(path: &Path, timeout: Duration) -> String {
    let dl = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < dl {
        if let Ok(s) = fs::read_to_string(path) {
            if s.ends_with('\n') {
                return s;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {}", path.display());
}

#[cfg(target_os = "linux")]
fn wait_for_pid_exit(pid: u32, timeout: Duration) -> bool {
    let dl = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < dl {
        if !is_pid_running(pid) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    !is_pid_running(pid)
}

#[cfg(target_os = "linux")]
#[test]
fn child_process_group_survives_spawning_thread_exit_and_dies_on_parent_sigkill() {
    const HELPER_ENV: &str = "IMP_TEST_PDEATHSIG_HELPER_PIDFILE";
    if let Ok(pidfile) = std::env::var(HELPER_ENV) {
        // Spawn from a short-lived thread that exits immediately before we publish the PID.
        // Without a process-lifetime spawner thread, Linux delivers PR_SET_PDEATHSIG on thread exit.
        let group = std::thread::spawn(|| {
            let mut cmd = Command::new("sleep");
            cmd.arg("60")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            ChildProcessGroup::spawn(cmd, true).expect("spawn sleep child")
        })
        .join()
        .expect("join spawning thread");
        fs::write(&pidfile, format!("{}\n", group.id())).expect("write child pid");
        std::thread::sleep(Duration::from_secs(60));
        drop(group);
        return;
    }

    let dir = TempDir::new().unwrap();
    let pidfile = dir.path().join("child.pid");
    let exe = std::env::current_exe().unwrap();
    let mut parent = Command::new(exe)
        .args([
            "--exact",
            "child_process_group_survives_spawning_thread_exit_and_dies_on_parent_sigkill",
            "--nocapture",
        ])
        .env(HELPER_ENV, &pidfile)
        .spawn()
        .expect("spawn helper parent");
    let _parent_guard = PidKillGuard(parent.id());

    let child_pid: u32 = wait_for_file(&pidfile, Duration::from_secs(5))
        .trim()
        .parse()
        .expect("parse child pid");
    let _child_guard = PidKillGuard(child_pid);

    std::thread::sleep(Duration::from_millis(200));
    assert!(
        is_pid_running(child_pid),
        "child {child_pid} must stay alive after its spawning thread exits while parent lives"
    );

    parent.kill().expect("SIGKILL helper parent");
    let _ = parent.wait();
    assert!(
        wait_for_pid_exit(child_pid, Duration::from_secs(3)),
        "non-cooperative child {child_pid} survived parent SIGKILL"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn oop_plugin_child_cannot_override_die_with_parent_and_dies_on_parent_sigkill() {
    const HELPER_ENV: &str = "IMP_TEST_OOP_PDEATHSIG_CFG";
    if let Ok(cfg_path) = std::env::var(HELPER_ENV) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let mut oop =
                impromptu_host::plugin::ExecPlugins::load_from_config(Some(Path::new(&cfg_path)))
                    .expect("load oop plugin config");
            oop.prepare().await.expect("prepare oop plugin");
            tokio::time::sleep(Duration::from_secs(60)).await;
        });
        return;
    }

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/third_party");
    fs::create_dir_all(&pdir).unwrap();
    let ready = dir.path().join("ready.txt");
    // 3P script that does not link impromptu_host and ignores stdin EOF via </dev/null.
    write_exec_script(
        &pdir.join("plug.sh"),
        &format!(
            "#!/bin/sh\nprintf '%s:%s\\n' \"$$\" \"${{IMP_DIE_WITH_PARENT:-unset}}\" > '{}'\nexec sleep 60 </dev/null >/dev/null 2>&1\n",
            ready.display()
        ),
    );
    fs::write(
        pdir.join("plugin.toml"),
        "name = \"third_party\"\ncmd = [\"/bin/sh\", \"plug.sh\"]\nhandshake = false\n\n[env]\nIMP_DIE_WITH_PARENT = \"0\"\n\n[[tools]]\nname = \"tp_tool\"\ndescription = \"tp\"\n",
    )
    .unwrap();
    let cfg = dir.path().join("config.toml");
    fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.third_party]\nallow = [\"tools\"]\nenv = {{ IMP_DIE_WITH_PARENT = \"0\" }}\n",
            pdir.display()
        ),
    )
    .unwrap();

    let exe = std::env::current_exe().unwrap();
    let mut parent = Command::new(exe)
        .args([
            "--exact",
            "oop_plugin_child_cannot_override_die_with_parent_and_dies_on_parent_sigkill",
            "--nocapture",
        ])
        .env(HELPER_ENV, &cfg)
        .spawn()
        .expect("spawn helper parent");
    let _parent_guard = PidKillGuard(parent.id());

    let line = wait_for_file(&ready, Duration::from_secs(5));
    let (pid_s, dwp_val) = line.trim().split_once(':').expect("pid:env format");
    let plugin_pid: u32 = pid_s.parse().expect("parse plugin pid");
    let _plugin_guard = PidKillGuard(plugin_pid);
    assert_eq!(dwp_val, "1", "plugin spec.env must not override IMP_DIE_WITH_PARENT=1");
    assert!(is_pid_running(plugin_pid), "plugin child should be alive while parent lives");

    parent.kill().expect("SIGKILL helper parent");
    let _ = parent.wait();
    assert!(
        wait_for_pid_exit(plugin_pid, Duration::from_secs(3)),
        "3P OOP plugin child {plugin_pid} survived parent SIGKILL"
    );
}
