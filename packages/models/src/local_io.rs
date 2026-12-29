//! Crate-private config-file reading, sensitive-env scrubbing, and zero-`unsafe` process-group
//! subprocess execution for `impromptu_models`, built atop pure [`impromptu_core::pkg::runtime`].

use impromptu_core::pkg::runtime::{lookup_config_value, parse_config_str, ConfigFormat};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::io;
use std::path::Path;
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

fn parse_config_file_str(path: &Path, raw: &str) -> Result<Value, String> {
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), raw).map_err(|e| format_config_parse_err(path, e))
}

/// Loads `path` as a JSON object `Value`, returning `Ok(None)` when `path` does not exist and
/// failing closed on I/O, parse, or non-object root errors.
pub(crate) fn try_load_optional_config_value(path: &Path) -> Result<Option<Value>, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    parse_config_file_str(path, &raw).map(Some)
}

/// Loads `path` as a top-level config table map, returning `Ok(None)` when `path` does not exist.
pub(crate) fn try_load_optional_config_map(
    path: &Path,
) -> Result<Option<Map<String, Value>>, String> {
    match try_load_optional_config_value(path)? {
        Some(Value::Object(map)) => Ok(Some(map)),
        Some(_) => Err(format!("config root in {} must be a table/object", path.display())),
        None => Ok(None),
    }
}

/// Deserializes top-level or dotted section `key` from `path`, returning `T::default()` when
/// `path` does not exist or omits `key`, and propagating all read, parse, and schema errors.
pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let Some(root) = try_load_optional_config_value(path)? else {
        return Ok(T::default());
    };
    let found = root.get(key).or_else(|| lookup_config_value(&root, key));
    match found {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

pub(crate) fn should_scrub_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

/// Removes sensitive inherited parent environment variables (including host Store tokens) from `cmd`.
pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(should_scrub_env_var) {
            cmd.env_remove(&k);
        }
    }
}

#[cfg(unix)]
fn kill_unix_pgid(pid: u32) {
    if let Ok(raw) = i32::try_from(pid) {
        if raw > 1 {
            let pgid = nix::unistd::Pid::from_raw(raw);
            let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
        }
    }
}

struct ScopedProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ScopedProcessGroup {
    fn spawn(cmd: Command) -> io::Result<Self> {
        let mut wrap = CommandWrap::from(cmd);
        #[cfg(unix)]
        wrap.wrap(ProcessGroup::leader());
        #[cfg(windows)]
        {
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            wrap.wrap(CreationFlags(CREATE_NEW_PROCESS_GROUP));
            wrap.wrap(JobObject);
        }
        let child = wrap.spawn()?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop: true })
    }

    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let Some(child) = self.child.as_mut() else {
            return Ok((None, None, None));
        };
        let inner = child.inner_mut();
        let stdin = inner.stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout = inner.stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr = inner.stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    fn kill_group(&mut self) {
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        #[cfg(unix)]
        kill_unix_pgid(self.pid);
        self.kill_on_drop = false;
    }

    async fn kill_and_reap(mut self) {
        self.kill_group();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
        }
    }

    fn disarm(&mut self) {
        self.kill_on_drop = false;
    }
}

impl Drop for ScopedProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

pub(crate) enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
    TimedOut,
    Cancelled,
}

fn spawn_pipe_reader<R>(pipe: Option<R>) -> JoinHandle<Vec<u8>>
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

async fn drain_pipe_reader(
    mut task: JoinHandle<Vec<u8>>,
    deadline: tokio::time::Instant,
) -> Vec<u8> {
    match tokio::time::timeout_at(deadline, &mut task).await {
        Ok(res) => res.unwrap_or_default(),
        Err(_) => {
            task.abort();
            Vec::new()
        }
    }
}

/// Runs `cmd` in its own process group (zero `unsafe`), streaming optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on timeout, cancellation,
/// drop, or leader exit so detached grandchildren cannot outlive the call.
pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Ok(CommandRunOutcome::Cancelled);
    }
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ScopedProcessGroup::spawn(cmd)?;
    let (stdin, stdout, stderr) = group.take_tokio_pipes()?;
    let in_task = match (stdin_bytes, stdin) {
        (Some(bytes), Some(mut w)) => {
            let owned = bytes.to_vec();
            Some(tokio::spawn(async move {
                use tokio::io::AsyncWriteExt;
                let _ = w.write_all(&owned).await;
                let _ = w.shutdown().await;
                drop(w);
            }))
        }
        _ => None,
    };
    let out_task = spawn_pipe_reader(stdout);
    let err_task = spawn_pipe_reader(stderr);

    let abort_io = |in_task: Option<JoinHandle<()>>,
                    out_task: JoinHandle<Vec<u8>>,
                    err_task: JoinHandle<Vec<u8>>| {
        if let Some(t) = in_task {
            t.abort();
        }
        out_task.abort();
        err_task.abort();
    };

    let deadline = tokio::time::Instant::now().checked_add(timeout);
    let exit_code = loop {
        match group.try_wait() {
            Ok(Some(st)) => break st.code().unwrap_or(1),
            Ok(None) => {}
            Err(e) => {
                abort_io(in_task, out_task, err_task);
                group.kill_and_reap().await;
                return Err(e);
            }
        }
        let cancelled = async {
            match cancel {
                Some(tok) => tok.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        let timed_out = async {
            match deadline {
                Some(dl) => tokio::time::sleep_until(dl).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            biased;
            _ = cancelled => {
                abort_io(in_task, out_task, err_task);
                group.kill_and_reap().await;
                return Ok(CommandRunOutcome::Cancelled);
            }
            _ = timed_out => {
                abort_io(in_task, out_task, err_task);
                group.kill_and_reap().await;
                return Ok(CommandRunOutcome::TimedOut);
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    };

    if let Some(t) = in_task {
        t.abort();
    }
    group.kill_group();
    group.disarm();
    let drain_deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    let (stdout, stderr) = tokio::join!(
        drain_pipe_reader(out_task, drain_deadline),
        drain_pipe_reader(err_task, drain_deadline),
    );
    Ok(CommandRunOutcome::Exited { code: exit_code, stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Default, Deserialize, PartialEq, Eq)]
    #[serde(default)]
    struct SampleModels {
        default: String,
    }

    #[test]
    fn config_loaders_handle_missing_toml_jsonc_and_fail_closed_on_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.toml");
        assert!(try_load_optional_config_value(&missing).unwrap().is_none());
        assert!(try_load_optional_config_map(&missing).unwrap().is_none());
        assert_eq!(
            try_load_config_section::<SampleModels>(&missing, "models").unwrap(),
            SampleModels::default()
        );

        let empty_toml = dir.path().join("empty.toml");
        std::fs::write(&empty_toml, "  \n").unwrap();
        assert!(try_load_optional_config_map(&empty_toml).unwrap().unwrap().is_empty());

        let jsonc = dir.path().join("config.JSONC");
        std::fs::write(
            &jsonc,
            "// comment\n{\n  \"models\": { \"default\": \"echo\", },\n}\n",
        )
        .unwrap();
        assert_eq!(
            try_load_config_section::<SampleModels>(&jsonc, "models").unwrap(),
            SampleModels { default: "echo".into() }
        );

        let bad_toml = dir.path().join("bad.toml");
        std::fs::write(&bad_toml, "[models\ndefault = 1").unwrap();
        let err = try_load_optional_config_value(&bad_toml).unwrap_err();
        assert!(err.contains("invalid TOML in") && err.contains("bad.toml"), "{err}");

        let non_obj = dir.path().join("array.jsonc");
        std::fs::write(&non_obj, "[1, 2, 3]").unwrap();
        let err = try_load_config_section::<SampleModels>(&non_obj, "models").unwrap_err();
        assert!(err.contains("must be a table/object"), "{err}");
    }

    #[test]
    fn scrub_env_predicate_catches_credentials_and_store_tokens_without_touching_path() {
        for secret in [
            "API_KEY",
            "token",
            "SECRET",
            "PASSWORD",
            "AUTHORIZATION",
            "OPENAI_ORG",
            "ANTHROPIC_BASE_URL",
            "GEMINI_MODEL",
            "AWS_SESSION_TOKEN",
            "CREDENTIAL_HELPER",
            "GOOGLE_APPLICATION_CREDENTIALS",
            "MY_SERVICE_APIKEY",
            "GH_BEARER",
            "DB_PASSWD",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
        ] {
            assert!(should_scrub_env_var(secret), "expected {secret} to be scrubbed");
        }
        for benign in ["PATH", "HOME", "LANG", "TMPDIR", "IMP_CONFIG_PATH"] {
            assert!(!should_scrub_env_var(benign), "expected {benign} to be preserved");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_pgid_streams_stdin_and_reaps_process_group_on_timeout_and_cancel() {
        let mut echo_cmd = Command::new("/bin/sh");
        echo_cmd.args(["-c", "cat; printf 'err' >&2"]);
        match run_command_pgid(echo_cmd, Some(b"hello"), Duration::from_secs(5), None)
            .await
            .unwrap()
        {
            CommandRunOutcome::Exited { code, stdout, stderr } => {
                assert_eq!(code, 0);
                assert_eq!(stdout, b"hello");
                assert_eq!(stderr, b"err");
            }
            _ => panic!("expected clean exit"),
        }

        let mut timeout_cmd = Command::new("/bin/sh");
        timeout_cmd.args(["-c", "sleep 60"]);
        let out = run_command_pgid(timeout_cmd, None, Duration::from_millis(80), None)
            .await
            .unwrap();
        assert!(matches!(out, CommandRunOutcome::TimedOut));

        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("grandchild.pid");
        let cancel = CancellationToken::new();
        let cancel_clone = cancel.clone();
        let pid_file_poll = pid_file.clone();
        let waiter = tokio::spawn(async move {
            let poll_deadline = std::time::Instant::now() + Duration::from_secs(5);
            let pid = loop {
                if let Ok(raw) = std::fs::read_to_string(&pid_file_poll) {
                    if let Ok(pid) = raw.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(
                    std::time::Instant::now() < poll_deadline,
                    "timed out waiting for grandchild pid file"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            cancel_clone.cancel();
            pid
        });
        let mut cancel_cmd = Command::new("/bin/sh");
        cancel_cmd.args([
            "-c",
            &format!("sleep 60 & printf '%s\\n' \"$!\" > '{}'; wait", pid_file.display()),
        ]);
        let out = run_command_pgid(cancel_cmd, None, Duration::from_secs(10), Some(&cancel))
            .await
            .unwrap();
        assert!(matches!(out, CommandRunOutcome::Cancelled));
        let grandchild_pid = waiter.await.unwrap();
        assert!(grandchild_pid > 1, "unexpected grandchild pid {grandchild_pid}");
        let reap_deadline = std::time::Instant::now() + Duration::from_secs(2);
        while std::time::Instant::now() < reap_deadline {
            if nix::sys::signal::kill(nix::unistd::Pid::from_raw(grandchild_pid), None).is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(grandchild_pid), None).is_err(),
            "grandchild {grandchild_pid} must be reaped with PGID on cancel"
        );
    }
}
