//! Crate-local config-policy, plugin-discovery, env-scrubbing, shutdown-signal,
//! and PGID subprocess I/O helpers for `impromptu_computer` (keeping
//! `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
};
use impromptu_core::plugin::{
    PluginManifest, PluginPolicyConfig, PluginsConfig, PLUGIN_BIN_DIR_ENV,
};
use impromptu_core::tool::ChildStdio;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const SENSITIVE_ENV_EXACT: &[&str] = &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
    "_KEY",
    "_APIKEY",
    "_TOKEN",
    "_TOKENS",
    "_SECRET",
    "_SECRETS",
    "_PASSWORD",
    "_PASS",
    "_PASSWD",
    "_AUTH",
    "_BEARER",
];
const SENSITIVE_ENV_PREFIXES: &[&str] = &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

/// Reads `key` from an explicit per-plugin `env` map, falling back to `std::env::var`.
pub(crate) fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

fn xdg_path(env_key: &str, fallback: Option<PathBuf>, default_base: &str, sub: &str) -> PathBuf {
    std::env::var_os(env_key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from(default_base))
        .join(sub)
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let p = xdg_path("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml");
        p.exists().then_some(p)
    })
}

fn format_config_parse_err(path: &Path, err: String) -> String {
    for prefix in ["invalid TOML: ", "invalid JSON5: "] {
        if let Some(rest) = err.strip_prefix(prefix) {
            let kind = prefix.trim_end_matches(": ");
            return format!("{kind} in {}: {rest}", path.display());
        }
    }
    if err == "config root must be a table/object" {
        return format!("config root in {} must be a table/object", path.display());
    }
    format!("{}: {err}", path.display())
}

fn load_config_json(path: &Path) -> Result<Value, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Value::Object(serde_json::Map::new()));
        }
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))
}

pub(crate) fn policy_for_plugin(
    cfg_path: Option<&Path>,
    name: &str,
) -> Result<PluginPolicyConfig, String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok(PluginPolicyConfig::default());
    };
    let root_val = load_config_json(&cfg)?;
    if let Some(root_obj) = root_val.as_object() {
        reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    let mut policies = section.parse_policies()?;
    Ok(policies.remove(name).unwrap_or_default())
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}

fn is_named_manifest_dir(dir: &Path, plugin_name: &str) -> bool {
    let manifest_path = dir.join("plugin.toml");
    let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
        return false;
    };
    parse_config_str(Some("toml"), &raw)
        .ok()
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).ok())
        .is_some_and(|m| m.name.as_deref() == Some(plugin_name))
}

fn find_in_test_srcdir(file_name: &str, parent_filter: Option<&str>) -> Option<PathBuf> {
    let td = std::env::var_os("TEST_SRCDIR")?;
    let mut stack = vec![PathBuf::from(td)];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) != Some(file_name) {
                continue;
            }
            if let Some(par) = parent_filter {
                if p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()) != Some(par) {
                    continue;
                }
            }
            return Some(absolutize_path(p));
        }
    }
    None
}

pub(crate) fn find_builtin_plugin_dir(plugin_name: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    let sub = format!("packages/{plugin_name}");
    for base in [manifest_dir.as_deref(), cwd.as_deref()].into_iter().flatten() {
        if is_named_manifest_dir(base, plugin_name) {
            return Some(absolutize_path(base.to_path_buf()));
        }
        for anc in base.ancestors().take(3) {
            let cand = anc.join(&sub);
            if is_named_manifest_dir(&cand, plugin_name) {
                return Some(absolutize_path(cand));
            }
        }
    }
    find_in_test_srcdir("plugin.toml", Some(plugin_name))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| is_named_manifest_dir(d, plugin_name))
}

/// Returns `true` when `name` matches a sensitive or non-passthrough environment variable.
pub(crate) fn should_scrub_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

/// Removes all sensitive and non-passthrough inherited environment variables from `cmd`.
pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(should_scrub_env_var) {
            cmd.env_remove(&k);
        }
    }
}

fn to_std_stdio(value: ChildStdio) -> Stdio {
    match value {
        ChildStdio::Inherit => Stdio::inherit(),
        ChildStdio::Null => Stdio::null(),
        ChildStdio::Piped => Stdio::piped(),
    }
}

const ETXTBSY_INITIAL_BACKOFF: Duration = Duration::from_millis(10);
const ETXTBSY_MAX_BACKOFF: Duration = Duration::from_millis(160);

/// Retries `op` with bounded exponential backoff (`10, 20, 40, 80, 160 ms`
/// sleeps -> 6 total attempts, `310 ms` max sleep) strictly on transient
/// [`io::ErrorKind::ExecutableFileBusy`] (`ETXTBSY`, errno 26) caused on Linux
/// when a sibling thread's concurrent `fork()`/`posix_spawn()` briefly
/// duplicates an `O_WRONLY | O_CLOEXEC` fd on a freshly staged executable until
/// `execve()`. All other error kinds return immediately on the first attempt.
fn retry_on_etxtbsy<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut backoff = ETXTBSY_INITIAL_BACKOFF;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(e)
                if e.kind() == io::ErrorKind::ExecutableFileBusy
                    && backoff <= ETXTBSY_MAX_BACKOFF =>
            {
                std::thread::sleep(backoff);
                backoff *= 2;
            }
            Err(e) => return Err(e),
        }
    }
}

/// Owns a child spawned into its own process group (`ProcessGroup::leader` on Unix,
/// `JobObject` on Windows) and kills the full group on drop unless disarmed.
pub(crate) struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn_with_stdio(
        mut cmd: Command,
        kill_on_drop: bool,
        stdin: Option<ChildStdio>,
        stdout: Option<ChildStdio>,
        stderr: Option<ChildStdio>,
    ) -> io::Result<Self> {
        if let Some(s) = stdin {
            cmd.stdin(to_std_stdio(s));
        }
        if let Some(s) = stdout {
            cmd.stdout(to_std_stdio(s));
        }
        if let Some(s) = stderr {
            cmd.stderr(to_std_stdio(s));
        }
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        // `process_wrap` v9 restores `self.command` and `self.wrappers` after a failed
        // `spawn()` without consuming `Stdio::from(File)` handles, and the
        // `ProcessGroup`/`CreationFlags`/`JobObject` `pre_spawn` hooks are idempotent.
        let child = retry_on_etxtbsy(|| wrap.spawn())?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let stdin = child.inner_mut().stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout =
            child.inner_mut().stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr =
            child.inner_mut().stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        let _ = child.signal(15);
        #[cfg(not(unix))]
        let _ = child;
    }

    pub(crate) fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        if let Ok(raw) = i32::try_from(self.pid) {
            if raw > 1 {
                let pgid = nix::unistd::Pid::from_raw(raw);
                let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
            }
        }
        self.kill_on_drop = false;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        match self.child.as_mut() {
            Some(child) => child.wait(),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "child already reaped")),
        }
    }

    pub(crate) fn is_group_alive(&mut self) -> bool {
        if self.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none()) {
            return true;
        }
        #[cfg(unix)]
        {
            i32::try_from(self.pid).is_ok_and(|raw| {
                raw > 1 && nix::sys::signal::killpg(nix::unistd::Pid::from_raw(raw), None).is_ok()
            })
        }
        #[cfg(not(unix))]
        false
    }

    pub(crate) fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

fn wait_shutdown_signal() -> impl std::future::Future<Output = ()> {
    #[cfg(unix)]
    let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    async move {
        #[cfg(unix)]
        if let Some(mut s) = sig {
            tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = s.recv() => {} }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Arms Linux `PR_SET_PDEATHSIG(SIGTERM)` when `IMP_DIE_WITH_PARENT=1` (or `true`), and
/// immediately cancels `shutdown` if the parent already died (`getppid() <= 1`) before `prctl`.
pub(crate) fn arm_parent_death_signal(shutdown: &CancellationToken) {
    #[cfg(unix)]
    {
        let enabled = std::env::var("IMP_DIE_WITH_PARENT")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        if !enabled {
            return;
        }
        #[cfg(target_os = "linux")]
        {
            let _ = nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM));
        }
        if nix::unistd::getppid().as_raw() <= 1 {
            shutdown.cancel();
        }
    }
    #[cfg(not(unix))]
    let _ = shutdown;
}

/// Spawns a background task cancelling `shutdown` on `SIGINT` or (on Unix) `SIGTERM`.
pub(crate) fn spawn_signal_shutdown(shutdown: &CancellationToken) -> JoinHandle<()> {
    let tok = shutdown.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = tok.cancelled() => {}
            _ = wait_shutdown_signal() => { tok.cancel(); }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    use std::sync::atomic::{AtomicBool, Ordering};
    #[cfg(target_os = "linux")]
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn retry_on_etxtbsy_bounds_attempts_and_does_not_retry_other_errors() {
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
            let mut attempts = 0;
            let err = retry_on_etxtbsy::<()>(|| {
                attempts += 1;
                Err(io::Error::new(kind, "fail"))
            })
            .expect_err("non-ETXTBSY must fail immediately");
            assert_eq!(err.kind(), kind);
            assert_eq!(attempts, 1);
        }

        let mut attempts = 0;
        let ok = retry_on_etxtbsy(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::new(io::ErrorKind::ExecutableFileBusy, "busy"))
            } else {
                Ok(42)
            }
        })
        .expect("transient ETXTBSY must succeed within budget");
        assert_eq!((ok, attempts), (42, 3));

        let mut attempts = 0;
        let t0 = Instant::now();
        let err = retry_on_etxtbsy::<()>(|| {
            attempts += 1;
            Err(io::Error::new(io::ErrorKind::ExecutableFileBusy, "still busy"))
        })
        .expect_err("persistent ETXTBSY must fail closed");
        assert_eq!(err.kind(), io::ErrorKind::ExecutableFileBusy);
        assert_eq!(attempts, 6);
        assert!(t0.elapsed() >= Duration::from_millis(280), "elapsed={:?}", t0.elapsed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn child_process_group_retries_transient_etxtbsy_and_preserves_stdio() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let script = tmp.path().join("emit_io.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf 'out:%s:%s' \"$1\" \"$IMP_ETXTBSY_ENV\"\nprintf 'err:%s' \"$(pwd)\" >&2\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let workdir = tmp.path().join("wd");
        std::fs::create_dir_all(&workdir).unwrap();
        let stdout_path = tmp.path().join("stdout.log");
        let stderr_path = tmp.path().join("stderr.log");
        let stdout_file = std::fs::File::create(&stdout_path).unwrap();
        let stderr_file = std::fs::File::create(&stderr_path).unwrap();

        let held_fd = std::fs::OpenOptions::new().write(true).open(&script).unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let released_t = Arc::clone(&released);
        let t0 = Instant::now();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            released_t.store(true, Ordering::Release);
            drop(held_fd);
        });

        let mut cmd = Command::new(&script);
        cmd.arg("arg1")
            .current_dir(&workdir)
            .env("IMP_ETXTBSY_ENV", "ok")
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));

        let spawn_res =
            ChildProcessGroup::spawn_with_stdio(cmd, true, Some(ChildStdio::Null), None, None);
        let released_before_return = released.load(Ordering::Acquire);
        let elapsed = t0.elapsed();
        releaser.join().expect("join releaser");
        let mut group =
            spawn_res.expect("ChildProcessGroup::spawn_with_stdio should retry transient ETXTBSY");
        assert!(released_before_return, "expected spawn retry to wait for fd release");
        assert!(elapsed >= Duration::from_millis(25), "elapsed={elapsed:?}");

        let status = group.wait().unwrap();
        group.disarm();
        assert!(status.success(), "expected exit 0, got {status:?}");
        assert_eq!(std::fs::read_to_string(&stdout_path).unwrap(), "out:arg1:ok");
        let expected_wd = std::fs::canonicalize(&workdir).unwrap();
        let got_stderr = std::fs::read_to_string(&stderr_path).unwrap();
        let got_wd = std::fs::canonicalize(got_stderr.strip_prefix("err:").unwrap()).unwrap();
        assert_eq!(got_wd, expected_wd);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn child_process_group_fails_closed_on_persistent_etxtbsy_and_not_found() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does_not_exist");
        let err = ChildProcessGroup::spawn_with_stdio(
            Command::new(&missing),
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
        )
        .err()
        .expect("missing binary must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let script = tmp.path().join("forever_busy.sh");
        std::fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _held_fd = std::fs::OpenOptions::new().write(true).open(&script).unwrap();

        let t_busy = Instant::now();
        let err = ChildProcessGroup::spawn_with_stdio(
            Command::new(&script),
            true,
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
            Some(ChildStdio::Null),
        )
        .err()
        .expect("persistent ETXTBSY must fail after bounded retries");
        assert_eq!(err.kind(), io::ErrorKind::ExecutableFileBusy);
        assert!(
            t_busy.elapsed() >= Duration::from_millis(280),
            "expected bounded backoff before failing, got {:?}",
            t_busy.elapsed()
        );
    }
}
