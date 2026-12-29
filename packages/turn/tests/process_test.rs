#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;
#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(target_os = "linux")]
use std::process::Command;
#[cfg(target_os = "linux")]
use std::time::Duration;
#[cfg(target_os = "linux")]
use tempfile::TempDir;

#[cfg(target_os = "linux")]
fn write_exec_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    let mut perms = fs::metadata(path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).unwrap();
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
    const HELPER_CFG_ENV: &str = "IMP_TEST_PDEATHSIG_HELPER_CFG";
    const HELPER_DONE_ENV: &str = "IMP_TEST_PDEATHSIG_HELPER_DONE";
    if let (Ok(cfg_path), Ok(done_path)) =
        (std::env::var(HELPER_CFG_ENV), std::env::var(HELPER_DONE_ENV))
    {
        // Prepare the OOP plugin from a short-lived thread that exits immediately before we signal
        // readiness. Without a process-lifetime spawner thread, Linux delivers PR_SET_PDEATHSIG on
        // thread exit. Return both runtime and handle so neither is dropped while the parent lives.
        let (rt, oop) = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let oop = rt.block_on(async {
                let mut oop = impromptu_turn::plugin::ExecPlugins::load_from_config(Some(
                    Path::new(&cfg_path),
                ))
                .expect("load oop plugin config");
                oop.prepare().await.expect("prepare oop plugin");
                oop
            });
            (rt, oop)
        })
        .join()
        .expect("join spawning thread");
        fs::write(&done_path, "joined\n").expect("write thread-joined marker");
        std::thread::sleep(Duration::from_secs(60));
        drop(oop);
        drop(rt);
        return;
    }

    let dir = TempDir::new().unwrap();
    let pdir = dir.path().join("plugs/sleeper");
    fs::create_dir_all(&pdir).unwrap();
    let pidfile = dir.path().join("child.pid");
    let donefile = dir.path().join("joined.txt");
    write_exec_script(
        &pdir.join("sleep.sh"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$$\" > '{}'\nexec sleep 60 </dev/null >/dev/null 2>&1\n",
            pidfile.display()
        ),
    );
    fs::write(
        pdir.join("plugin.toml"),
        "name = \"sleeper\"\ncmd = [\"/bin/sh\", \"sleep.sh\"]\nhandshake = false\n\n[[tools]]\nname = \"s_tool\"\ndescription = \"s\"\n",
    )
    .unwrap();
    let cfg = dir.path().join("config.toml");
    fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.sleeper]\nallow = [\"tools\"]\n",
            pdir.display()
        ),
    )
    .unwrap();
    let exe = std::env::current_exe().unwrap();
    let mut parent = Command::new(exe)
        .args([
            "--exact",
            "child_process_group_survives_spawning_thread_exit_and_dies_on_parent_sigkill",
            "--nocapture",
        ])
        .env(HELPER_CFG_ENV, &cfg)
        .env(HELPER_DONE_ENV, &donefile)
        .spawn()
        .expect("spawn helper parent");
    let _parent_guard = PidKillGuard(parent.id());

    let _ = wait_for_file(&donefile, Duration::from_secs(5));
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
                impromptu_turn::plugin::ExecPlugins::load_from_config(Some(Path::new(&cfg_path)))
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
    // 3P script that does not link impromptu_core and ignores stdin EOF via </dev/null.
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
