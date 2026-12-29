//! Crate-local, zero-`unsafe` process-group child supervision and sensitive-env scrubbing
//! backed by `process_wrap` and `nix` (`specs/packages.md` §7.3 `W4.1a`).

use impromptu_core::tool::ChildStdio;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use std::io;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

fn child_stdio_to_std(value: ChildStdio) -> Stdio {
    match value {
        ChildStdio::Inherit => Stdio::inherit(),
        ChildStdio::Null => Stdio::null(),
        ChildStdio::Piped => Stdio::piped(),
    }
}

fn spawn_command_wrap(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    let mut wrap = CommandWrap::from(cmd);
    #[cfg(unix)]
    wrap.wrap(ProcessGroup::leader());
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
        wrap.wrap(JobObject);
    }
    wrap.spawn()
}

/// Process-group-isolated child wrapper reaping the full group on drop unless [`Self::disarm`]ed.
pub(crate) struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        Self::spawn_with_stdio(cmd, kill_on_drop, None, None, None)
    }

    pub(crate) fn spawn_with_stdio(
        mut cmd: Command,
        kill_on_drop: bool,
        stdin: Option<ChildStdio>,
        stdout: Option<ChildStdio>,
        stderr: Option<ChildStdio>,
    ) -> io::Result<Self> {
        if let Some(s) = stdin {
            cmd.stdin(child_stdio_to_std(s));
        }
        if let Some(s) = stdout {
            cmd.stdout(child_stdio_to_std(s));
        }
        if let Some(s) = stderr {
            cmd.stderr(child_stdio_to_std(s));
        }
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self {
            child: Some(child),
            pid,
            kill_on_drop,
        })
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(
        Option<TokioChildStdin>,
        Option<TokioChildStdout>,
        Option<TokioChildStderr>,
    )> {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let stdin = child
            .inner_mut()
            .stdin()
            .take()
            .map(TokioChildStdin::from_std)
            .transpose()?;
        let stdout = child
            .inner_mut()
            .stdout()
            .take()
            .map(TokioChildStdout::from_std)
            .transpose()?;
        let stderr = child
            .inner_mut()
            .stderr()
            .take()
            .map(TokioChildStderr::from_std)
            .transpose()?;
        Ok((stdin, stdout, stderr))
    }

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        let _ = child.signal(nix::sys::signal::Signal::SIGTERM as i32);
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
        if self.pid > 1 {
            if let Ok(raw) = i32::try_from(self.pid) {
                let _ = nix::sys::signal::killpg(
                    nix::unistd::Pid::from_raw(raw),
                    nix::sys::signal::Signal::SIGKILL,
                );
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
            None => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "child already reaped",
            )),
        }
    }

    pub(crate) fn is_group_alive(&mut self) -> bool {
        if self
            .child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_none())
        {
            return true;
        }
        #[cfg(unix)]
        if self.pid > 1 {
            if let Ok(raw) = i32::try_from(self.pid) {
                return nix::sys::signal::killpg(nix::unistd::Pid::from_raw(raw), None).is_ok();
            }
        }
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

/// Captures output or timeout/cancellation from [`run_command_pgid`].
pub(crate) enum CommandRunOutcome {
    Exited {
        code: i32,
        stdout: Vec<u8>,
        stderr: Vec<u8>,
    },
    TimedOut,
    Cancelled,
}

fn read_pipe_to_end<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let Some(mut r) = pipe else {
            return Vec::new();
        };
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut r, &mut buf).await;
        buf
    })
}

/// Runs `cmd` inside its own `process_wrap` process group, writing optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on exit/timeout/cancel.
pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(if stdin_bytes.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd, true)?;
    let (stdin, stdout, stderr) = group.take_tokio_pipes()?;
    let in_task = match (stdin_bytes, stdin) {
        (Some(bytes), Some(mut w)) => {
            let owned = bytes.to_vec();
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = w.write_all(&owned).await;
                let _ = w.shutdown().await;
            }))
        }
        _ => None,
    };
    let mut out_task = read_pipe_to_end(stdout);
    let mut err_task = read_pipe_to_end(stderr);

    let deadline = tokio::time::Instant::now() + timeout;
    let mut exit_code: Option<i32> = None;
    let mut outcome_kind: Option<CommandRunOutcome> = None;

    loop {
        if let Some(st) = group.try_wait()? {
            exit_code = Some(st.code().unwrap_or(1));
            break;
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                outcome_kind = Some(CommandRunOutcome::Cancelled);
                break;
            }
            _ = tokio::time::sleep_until(deadline) => {
                group.kill_group();
                let _ = group.wait();
                group.disarm();
                outcome_kind = Some(CommandRunOutcome::TimedOut);
                break;
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    }

    if let Some(t) = in_task {
        t.abort();
    }
    if let Some(kind) = outcome_kind {
        out_task.abort();
        err_task.abort();
        return Ok(kind);
    }
    // Reap any detached grandchildren remaining in this PGID after the leader exits.
    group.kill_group();
    group.disarm();
    let (stdout, stderr) = match tokio::time::timeout(Duration::from_millis(500), async {
        tokio::join!(&mut out_task, &mut err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => {
            out_task.abort();
            err_task.abort();
            (Vec::new(), Vec::new())
        }
    };
    Ok(CommandRunOutcome::Exited {
        code: exit_code.unwrap_or(1),
        stdout,
        stderr,
    })
}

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
const SENSITIVE_ENV_PREFIXES: &[&str] =
    &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

pub(crate) fn should_scrub_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Returns `true` when process `pid` exists (signal `0` probe).
#[cfg(unix)]
pub(crate) fn is_pid_alive(pid: i32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    pid > 0 && kill(Pid::from_raw(pid), None).is_ok()
}

/// Lifecycle guard for a one-shot in-process or PGID-isolated sibling plugin RPC session.
pub(crate) enum SiblingPluginGuard {
    Inproc(tokio::task::JoinHandle<Result<(), String>>),
    Child(ChildProcessGroup),
}

/// Maps a Cargo test executable directory back to its `<profile>` artifact directory for both
/// the legacy `<profile>/deps` layout and the `<profile>/build/<pkg>/<hash>/out` layout.
fn cargo_profile_dir(exe_dir: &std::path::Path) -> Option<&std::path::Path> {
    if exe_dir.file_name().is_some_and(|n| n == "deps") {
        return exe_dir.parent();
    }
    if exe_dir.file_name().is_some_and(|n| n == "out") {
        return exe_dir
            .parent()
            .and_then(std::path::Path::parent)
            .and_then(std::path::Path::parent)
            .filter(|d| d.file_name().is_some_and(|n| n == "build"))
            .and_then(std::path::Path::parent);
    }
    None
}

fn resolve_sibling_plugin_bin_near_exe(
    exe_dir: &std::path::Path,
    plugin_name: &str,
    bin_name: &str,
) -> Option<std::path::PathBuf> {
    let profile_dir = cargo_profile_dir(exe_dir);
    let plugins_sub = exe_dir.join("plugins");
    let sibling_dir = exe_dir.parent().map(|p| p.join(plugin_name));
    let pkg_root = exe_dir.parent().and_then(std::path::Path::parent);
    let pkg_dir = pkg_root.map(|r| r.join("packages").join(plugin_name));
    for dir in [
        Some(exe_dir),
        profile_dir,
        Some(plugins_sub.as_path()),
        sibling_dir.as_deref(),
        pkg_dir.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let cand = dir.join(bin_name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

/// Resolves a sibling OOP plugin binary (`impromptu-tape`, `impromptu-github`) from the running
/// executable's directory, `plugins/` subdirectory, runfiles/Cargo sibling layout, or `PATH`.
pub(crate) fn resolve_sibling_plugin_bin(
    plugin_name: &str,
    bin_name: &str,
) -> Option<std::path::PathBuf> {
    use std::path::{Path, PathBuf};
    let check = |dir: &Path| -> Option<PathBuf> {
        let cand = dir.join(bin_name);
        cand.is_file().then_some(cand)
    };
    if let Some(p) = std::env::current_exe()
        .ok()
        .as_deref()
        .and_then(Path::parent)
        .and_then(|exe_dir| resolve_sibling_plugin_bin_near_exe(exe_dir, plugin_name, bin_name))
    {
        return Some(p);
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(ws) => Path::new(&srcdir).join(ws),
            None => PathBuf::from(&srcdir),
        };
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let tb_path = Path::new(&tb);
            let full = if tb_path.is_absolute() {
                tb_path.to_path_buf()
            } else {
                base.join(tb_path)
            };
            if let Some(plugins_parent) = full.parent().and_then(Path::parent) {
                if let Some(p) = check(&plugins_parent.join(plugin_name)) {
                    return Some(p);
                }
                if let Some(repo_parent) = plugins_parent.parent() {
                    if let Some(p) = check(&repo_parent.join("packages").join(plugin_name)) {
                        return Some(p);
                    }
                }
            }
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            if let Some(p) = check(&dir) {
                return Some(p);
            }
        }
    }
    None
}

/// Opens a one-shot `core::rpc` client to `plugin_name` (`bin_name`), preferring a registered
/// in-process builtin factory and otherwise spawning a scrubbed, PGID-isolated OOP process.
pub(crate) async fn connect_sibling_plugin_rpc(
    plugin_name: &str,
    bin_name: &str,
    agent_id: &str,
    extra_env: &[(String, String)],
) -> Result<(impromptu_core::rpc::RpcPeer, SiblingPluginGuard), String> {
    connect_sibling_plugin_rpc_with_registry(
        plugin_name,
        bin_name,
        agent_id,
        extra_env,
        impromptu_core::rpc::RpcRegistry::new(),
    )
    .await
}

/// Variant of [`connect_sibling_plugin_rpc`] registering host callback handlers (`registry`) on
/// the returned [`impromptu_core::rpc::RpcPeer`] (for example forwarding `model/complete` and
/// `tools/call` from a child `impromptu-media` session back to the host peer).
pub(crate) async fn connect_sibling_plugin_rpc_with_registry(
    plugin_name: &str,
    bin_name: &str,
    agent_id: &str,
    extra_env: &[(String, String)],
    registry: impromptu_core::rpc::RpcRegistry,
) -> Result<(impromptu_core::rpc::RpcPeer, SiblingPluginGuard), String> {
    use impromptu_core::plugin::{lookup_builtin_plugin, InprocLaunch, PluginSpec};
    use impromptu_core::rpc::RpcPeer;
    use tokio::io::BufReader;

    if let Some(entry) = lookup_builtin_plugin(plugin_name) {
        let (client_stream, server_stream) = tokio::io::duplex(256 * 1024);
        let (cr, cw) = tokio::io::split(client_stream);
        let (sr, sw) = tokio::io::split(server_stream);
        let spec = PluginSpec {
            name: plugin_name.to_string(),
            cmd: vec![bin_name.to_string()],
            env: extra_env.iter().cloned().collect(),
            ..PluginSpec::default()
        };
        let launch = InprocLaunch {
            spec,
            agent_id: agent_id.to_string(),
        };
        let task = tokio::spawn((entry.factory)(launch, sr, sw));
        let peer = RpcPeer::spawn(BufReader::new(cr), cw, registry);
        return Ok((peer, SiblingPluginGuard::Inproc(task)));
    }

    let bin = resolve_sibling_plugin_bin(plugin_name, bin_name)
        .ok_or_else(|| format!("{bin_name} binary not found for {plugin_name}/* RPC"))?;
    let mut cmd = Command::new(&bin);
    crate::scrub_flywheel_child_env(&mut cmd);
    cmd.env_remove(impromptu_core::state::STORE_SOCKET_ENV)
        .env_remove(impromptu_core::state::STORE_SOCKET_BACKEND_ENV)
        .env_remove(impromptu_core::state::STORE_BACKEND_ENV_TARGET)
        .env_remove("IMP_STORE_PATH");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = ChildProcessGroup::spawn_with_stdio(
        cmd,
        true,
        Some(ChildStdio::Piped),
        Some(ChildStdio::Piped),
        Some(ChildStdio::Null),
    )
    .map_err(|e| format!("spawn '{}': {e}", bin.display()))?;
    let (Some(stdin), Some(stdout), _) = child
        .take_tokio_pipes()
        .map_err(|e| format!("capture '{}' stdio: {e}", bin.display()))?
    else {
        return Err(format!("missing '{}' stdio pipes", bin.display()));
    };
    let peer = RpcPeer::spawn(BufReader::new(stdout), stdin, registry);
    Ok((peer, SiblingPluginGuard::Child(child)))
}

/// Gracefully sends `plugin/shutdown` and tears down a [`SiblingPluginGuard`] without leaking
/// tasks or zombie child process groups.
pub(crate) async fn shutdown_sibling_plugin_rpc(
    peer: impromptu_core::rpc::RpcPeer,
    guard: SiblingPluginGuard,
    timeout: Duration,
) {
    let _ = peer
        .call(
            impromptu_core::plugin::METHOD_PLUGIN_SHUTDOWN,
            serde_json::json!({}),
            Some(timeout),
            None,
        )
        .await;
    peer.close();
    match guard {
        SiblingPluginGuard::Inproc(mut handle) => {
            if tokio::time::timeout(timeout, &mut handle).await.is_err() {
                handle.abort();
            }
        }
        SiblingPluginGuard::Child(mut child) => {
            child.kill_group();
            let _ = tokio::time::timeout(
                timeout,
                tokio::task::spawn_blocking(move || {
                    let _ = child.wait();
                }),
            )
            .await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_sibling_plugin_bin_handles_legacy_and_v2_cargo_test_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("target").join("debug");
        let deps_dir = profile.join("deps");
        let v2_out = profile.join("build").join("impromptu_flywheel").join("0123abcd").join("out");
        let unrelated_out = profile.join("other").join("pkg").join("0123abcd").join("out");
        let shallow_out = profile.join("build").join("out");
        for dir in [&deps_dir, &v2_out, &unrelated_out, &shallow_out] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let bin = profile.join("impromptu-tape");
        std::fs::write(&bin, b"").unwrap();

        assert_eq!(
            resolve_sibling_plugin_bin_near_exe(&deps_dir, "tape", "impromptu-tape"),
            Some(bin.clone())
        );
        assert_eq!(
            resolve_sibling_plugin_bin_near_exe(&v2_out, "tape", "impromptu-tape"),
            Some(bin)
        );
        assert_eq!(
            resolve_sibling_plugin_bin_near_exe(&unrelated_out, "tape", "impromptu-tape"),
            None
        );
        assert_eq!(
            resolve_sibling_plugin_bin_near_exe(&shallow_out, "tape", "impromptu-tape"),
            None
        );
        assert_eq!(
            resolve_sibling_plugin_bin_near_exe(&v2_out, "media", "impromptu-media"),
            None
        );
    }

    #[test]
    fn should_scrub_env_var_matches_sensitive_denylist() {
        for sensitive in [
            "API_KEY",
            "token",
            "SECRET",
            "PASSWORD",
            "AUTHORIZATION",
            "GITHUB_TOKEN",
            "MY_APIKEY",
            "SESSION_TOKENS",
            "APP_SECRET",
            "APP_SECRETS",
            "DB_PASSWORD",
            "SMTP_PASS",
            "LDAP_PASSWD",
            "BASIC_AUTH",
            "HTTP_BEARER",
            "OPENAI_ORG_ID",
            "ANTHROPIC_BASE_URL",
            "GEMINI_MODEL",
            "AWS_REGION",
            "CREDENTIALS_DIR",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
        ] {
            assert!(should_scrub_env_var(sensitive), "{sensitive} must be scrubbed");
        }
        for benign in ["", "   ", "PATH", "HOME", "RUST_LOG", "IMP_CONFIG_PATH", "IMP_REPO_ROOT"] {
            assert!(!should_scrub_env_var(benign), "{benign} must not be scrubbed");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_pgid_streams_stdin_and_reaps_grandchild_on_timeout_and_cancel() {
        let mut echo = Command::new("/bin/sh");
        echo.args(["-c", "cat; printf 'err' >&2"]);
        match run_command_pgid(echo, Some(b"hello-pgid"), Duration::from_secs(5), None)
            .await
            .unwrap()
        {
            CommandRunOutcome::Exited {
                code,
                stdout,
                stderr,
            } => {
                assert_eq!(code, 0);
                assert_eq!(stdout, b"hello-pgid");
                assert_eq!(stderr, b"err");
            }
            _ => panic!("expected Exited"),
        }

        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let mut slow = Command::new("/bin/sh");
        slow.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; wait", pid_file.display()),
        ]);
        let res = run_command_pgid(slow, None, Duration::from_millis(500), None)
            .await
            .unwrap();
        assert!(matches!(res, CommandRunOutcome::TimedOut));
        let gc_pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && is_pid_alive(gc_pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!is_pid_alive(gc_pid), "grandchild pid {gc_pid} leaked after timeout");

        let cancel = CancellationToken::new();
        let pid_file2 = tmp.path().join("grandchild_cancel.pid");
        let mut cancellable = Command::new("/bin/sh");
        cancellable.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}'; wait", pid_file2.display()),
        ]);
        let tok = cancel.clone();
        let canceller = tokio::spawn(async move {
            let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while tokio::time::Instant::now() < wait_deadline
                && std::fs::read_to_string(&pid_file2)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    .is_none()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tok.cancel();
        });
        let res2 = run_command_pgid(cancellable, None, Duration::from_secs(10), Some(&cancel))
            .await
            .unwrap();
        canceller.await.unwrap();
        assert!(matches!(res2, CommandRunOutcome::Cancelled));
        let gc_pid2: i32 = std::fs::read_to_string(tmp.path().join("grandchild_cancel.pid"))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline && is_pid_alive(gc_pid2) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!is_pid_alive(gc_pid2), "grandchild pid {gc_pid2} leaked after cancel");
    }
}
