//! Crate-private filesystem, XDG/config, env-scrub, and zero-`unsafe` process-group helpers
//! layered over pure [`impromptu_core::pkg::runtime`] and [`impromptu_core::tool`] contracts.

#[cfg(feature = "store")]
use impromptu_core::pkg::runtime::{fold_lexical_path, prepare_merged_config_for_save};
use impromptu_core::pkg::runtime::{parse_config_str, ConfigFormat};
#[cfg(feature = "store")]
use impromptu_core::plugin::{
    lifecycle::RESERVED_PLUGINS_TABLE_KEYS, manifest::is_plugin_name_enabled_in_config,
};
#[cfg(feature = "store")]
use impromptu_core::tool::ChildOutput;
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(feature = "store")]
use serde_json::Map;
use serde_json::Value;
#[cfg(feature = "store")]
use std::collections::BTreeSet;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus};
#[cfg(feature = "store")]
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "store")]
use std::time::Duration;
#[cfg(feature = "store")]
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin,
    ChildStdout as TokioChildStdout,
};
#[cfg(feature = "store")]
use tokio::task::JoinHandle;
#[cfg(feature = "store")]
use tokio_util::sync::CancellationToken;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "store")]
const MAX_SYMLINK_HOPS: usize = 16;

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
const SENSITIVE_ENV_PREFIXES: &[&str] = &[
    "OPENAI_",
    "ANTHROPIC_",
    "GEMINI_",
    "AWS_",
    "CREDENTIAL",
];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

// ── XDG paths, shell expansion, symlink & bundle-default checks ───────────────────────────────

fn xdg_path(env_key: &str, fallback: Option<PathBuf>, default_base: &str, sub: &str) -> PathBuf {
    std::env::var_os(env_key)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from(default_base))
        .join(sub)
}

pub(crate) fn default_config_path() -> PathBuf {
    xdg_path("XDG_CONFIG_HOME", dirs::config_dir(), ".config", "impromptu/config.toml")
}

#[cfg(feature = "store")]
pub(crate) fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit
        .map(Path::to_path_buf)
        .or_else(|| Some(default_config_path()).filter(|p| p.exists()))
}

pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg_path("XDG_STATE_HOME", fb, "/tmp", "impromptu")
}

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let expanded = shellexpand::full_with_context_no_errors(
        raw,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(repo_root), Some(tail)) =
        (std::env::var("IMP_REPO_ROOT"), expanded.strip_prefix("//"))
    {
        return Some(Path::new(&repo_root).join(tail));
    }
    Some(PathBuf::from(expanded.as_ref()))
}

#[cfg(feature = "store")]
fn normalize_physical_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    let abs = fold_lexical_path(path);
    if let Ok(canon) = std::fs::canonicalize(&abs) {
        return canon;
    }
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = abs.as_path();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            let mut rebuilt = canon_parent;
            for seg in tail.into_iter().rev() {
                rebuilt.push(seg);
            }
            return fold_lexical_path(&rebuilt);
        }
        cur = parent;
    }
    abs
}

/// Follows symlinks on `path` (even when the final target does not exist yet).
#[cfg(feature = "store")]
pub(crate) fn resolve_symlink_target(path: &Path) -> Result<PathBuf, String> {
    let mut cur = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        match std::fs::symlink_metadata(&cur) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let link = std::fs::read_link(&cur)
                    .map_err(|e| format!("failed to read symlink {}: {e}", cur.display()))?;
                cur = if link.is_absolute() {
                    link
                } else {
                    cur.parent().unwrap_or_else(|| Path::new(".")).join(link)
                };
            }
            Ok(_) => return Ok(cur),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cur),
            Err(e) => return Err(format!("failed to stat config path {}: {e}", cur.display())),
        }
    }
    Err(format!("too many symlink levels resolving {}", path.display()))
}

/// Returns `true` when `path` is an auto-generated `*.default.toml` bundle default under
/// `state_dir()` (or matches an explicitly protected bundle-default path).
#[cfg(feature = "store")]
pub(crate) fn is_bundle_default_config_path(path: &Path, extra_protected: &[PathBuf]) -> bool {
    let sd_norm = normalize_physical_path(&state_dir());
    let protected_norm: Vec<PathBuf> =
        extra_protected.iter().map(|p| normalize_physical_path(p)).collect();
    for candidate in
        [Some(path.to_path_buf()), resolve_symlink_target(path).ok()].into_iter().flatten()
    {
        let cand_norm = normalize_physical_path(&candidate);
        let is_default = cand_norm
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".default.toml"));
        if is_default && cand_norm.starts_with(&sd_norm) {
            return true;
        }
        if protected_norm.iter().any(|p| p == &cand_norm) {
            return true;
        }
    }
    false
}

// ── Config loading, saving & atomic file writes ───────────────────────────────────────────────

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

pub(crate) fn load_config_json(path: &Path) -> Result<Value, String> {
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

pub(crate) fn try_load_config(path: &Path) -> Result<Value, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))
}

#[cfg(feature = "store")]
pub(crate) fn save_config_json(
    path: &Path,
    next: &Value,
    existing: &Value,
) -> Result<Value, String> {
    let (merged, rendered) =
        prepare_merged_config_for_save(next, existing, ConfigFormat::from_path(path))?;
    write_file_atomic(path, rendered.as_bytes())?;
    Ok(merged)
}

#[cfg(feature = "store")]
pub(crate) fn write_file_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    write_file_atomic_mode(path, content, false)
}

pub(crate) fn write_file_atomic_mode(
    path: &Path,
    content: &[u8],
    force_0600: bool,
) -> Result<(), String> {
    use std::io::Write as _;
    #[cfg(not(unix))]
    let _ = force_0600;
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("file");
    let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_file_name(format!(".{file_name}.tmp.swarm.{}.{seq}", std::process::id()));
    #[cfg(unix)]
    let target_mode: u32 = {
        use std::os::unix::fs::PermissionsExt;
        if force_0600 {
            0o600
        } else {
            std::fs::metadata(path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777)
                .unwrap_or(0o600)
        }
    };
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
    if let Err(e) = (|| -> io::Result<()> {
        file.write_all(content)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(target_mode))?;
        }
        file.sync_all()?;
        Ok(())
    })() {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to write {}: {e}", tmp.display()));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("failed to replace {}: {e}", path.display()));
    }
    Ok(())
}

/// Collects group/plugin names disabled in `root` for `scope` (`"agent"` or `"store"`), honoring
/// `[<name>].enabled` (Agent scope only), `[plugins].disabled`, and `[plugins.<name>]`.
#[cfg(feature = "store")]
pub(crate) fn collect_disabled_group_names(
    root: Option<&Map<String, Value>>,
    scope: &str,
) -> BTreeSet<String> {
    let mut candidates = BTreeSet::new();
    let Some(root) = root else {
        return candidates;
    };
    if let Some(t) = root.get("plugins").and_then(Value::as_object) {
        if let Some(arr) = t.get("disabled").and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    candidates.insert(s.to_string());
                }
            }
        }
        for k in t.keys() {
            if !RESERVED_PLUGINS_TABLE_KEYS.contains(&k.as_str()) {
                candidates.insert(k.clone());
            }
        }
    }
    if !scope.eq_ignore_ascii_case("store") {
        for (k, v) in root {
            if !matches!(k.as_str(), "plugins" | "store" | "stores" | "roles")
                && v.get("enabled").and_then(Value::as_bool) == Some(false)
            {
                candidates.insert(k.clone());
            }
        }
    }
    candidates
        .into_iter()
        .filter(|name| {
            !is_plugin_name_enabled_in_config(Some(root), scope, name, true, None, None)
        })
        .collect()
}

// ── Sensitive env scrubbing, zero-`unsafe` PGID child supervision & shutdown signals ──────────

pub(crate) fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (NON_PASSTHROUGH_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

/// Removes all sensitive and non-passthrough inherited environment variables from `cmd`.
#[cfg(feature = "store")]
pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    for (k, _) in std::env::vars_os() {
        if k.to_str().is_some_and(is_sensitive_env_var) {
            cmd.env_remove(&k);
        }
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

/// Delegates Linux child spawning to a process-lifetime thread so `IMP_DIE_WITH_PARENT=1`
/// children that self-arm `PR_SET_PDEATHSIG(SIGTERM)` are tied to process exit rather than a
/// short-lived caller thread or a Tokio worker thread retiring after `block_in_place`.
#[cfg(target_os = "linux")]
fn spawn_on_lifetime_thread(cmd: Command) -> io::Result<Box<dyn ChildWrapper>> {
    use std::sync::mpsc::{self, Sender, SyncSender};
    use std::sync::Mutex;

    type SpawnReq = (Command, SyncSender<io::Result<Box<dyn ChildWrapper>>>);
    static SPAWNER: Mutex<Option<Sender<SpawnReq>>> = Mutex::new(None);

    let tx = {
        let mut guard = impromptu_core::lock_or_recover(&SPAWNER);
        if let Some(ref existing) = *guard {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnReq>();
            std::thread::Builder::new()
                .name("imp-swarm-spawner".into())
                .spawn(move || {
                    while let Ok((req_cmd, reply)) = rx.recv() {
                        let _ = reply.send(spawn_command_wrap(req_cmd));
                    }
                })?;
            *guard = Some(tx.clone());
            tx
        }
    };

    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send((cmd, reply_tx))
        .map_err(|_| io::Error::other("imp-swarm-spawner thread is unavailable"))?;
    reply_rx
        .recv()
        .map_err(|_| io::Error::other("imp-swarm-spawner thread exited before replying"))?
}

/// Owns a child spawned into its own process group (`ProcessGroup::leader` on Unix,
/// `JobObject` on Windows) and kills the full group on drop when `kill_on_drop` is set.
pub(crate) struct ChildProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        let child = if kill_on_drop {
            spawn_on_lifetime_thread(cmd)?
        } else {
            spawn_command_wrap(cmd)?
        };
        #[cfg(not(target_os = "linux"))]
        let child = spawn_command_wrap(cmd)?;
        let pid = child.id();
        Ok(Self { child: Some(child), pid, kill_on_drop })
    }

    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    pub(crate) fn take_std_pipes(
        &mut self,
    ) -> (Option<ChildStdin>, Option<ChildStdout>, Option<ChildStderr>) {
        let Some(child) = self.child.as_mut() else {
            return (None, None, None);
        };
        (
            child.inner_mut().stdin().take(),
            child.inner_mut().stdout().take(),
            child.inner_mut().stderr().take(),
        )
    }

    #[cfg(feature = "store")]
    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let (stdin, stdout, stderr) = self.take_std_pipes();
        let stdin = stdin.map(TokioChildStdin::from_std).transpose()?;
        let stdout = stdout.map(TokioChildStdout::from_std).transpose()?;
        let stderr = stderr.map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        if i32::try_from(self.pid).is_ok_and(|raw| raw > 1) {
            let _ = child.signal(nix::sys::signal::Signal::SIGTERM as i32);
        }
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
        {
            let _ = signal_process_group_kill(self.pid);
        }
        self.kill_on_drop = false;
    }

    pub(crate) fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self.child.as_mut() {
            Some(child) => child.try_wait(),
            None => Ok(None),
        }
    }

    #[cfg(feature = "store")]
    async fn kill_and_reap(mut self) {
        self.kill_group();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
        }
    }
}

impl Drop for ChildProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

#[cfg(feature = "store")]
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
/// enforcing `timeout` and `cancel`, and killing the full process group on timeout, cancellation,
/// exit, and drop. Returns canonical [`impromptu_core::tool::ChildOutput`].
#[cfg(feature = "store")]
pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<ChildOutput> {
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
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
    let out_task = read_pipe_to_end(stdout);
    let err_task = read_pipe_to_end(stderr);

    let deadline = tokio::time::Instant::now() + timeout;
    let exit_code = loop {
        if let Some(st) = group.try_wait()? {
            break st.code().unwrap_or(1);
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
                if let Some(t) = in_task {
                    t.abort();
                }
                out_task.abort();
                err_task.abort();
                group.kill_and_reap().await;
                return Ok(ChildOutput::cancelled());
            }
            _ = tokio::time::sleep_until(deadline) => {
                if let Some(t) = in_task {
                    t.abort();
                }
                out_task.abort();
                err_task.abort();
                group.kill_and_reap().await;
                return Ok(ChildOutput::timed_out());
            }
            _ = tokio::time::sleep(Duration::from_millis(5)) => {}
        }
    };

    if let Some(t) = in_task {
        t.abort();
    }
    // Terminate any detached grandchildren still in this PGID after the leader exits.
    group.kill_group();
    let out_abort = out_task.abort_handle();
    let err_abort = err_task.abort_handle();
    let (stdout, stderr) = match tokio::time::timeout(Duration::from_millis(500), async {
        tokio::join!(out_task, err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => {
            out_abort.abort();
            err_abort.abort();
            (Vec::new(), Vec::new())
        }
    };
    Ok(ChildOutput::exited(exit_code, stdout, stderr))
}

/// Waits for `SIGINT` (`Ctrl-C`) or (on Unix) `SIGTERM`.
pub(crate) fn wait_shutdown_signal() -> impl Future<Output = ()> {
    #[cfg(unix)]
    let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    async move {
        #[cfg(unix)]
        if let Some(mut s) = sig {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = s.recv() => {}
            }
            return;
        }
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Returns `true` when process `pid` exists (signal `0` probe).
#[cfg(all(feature = "store", unix))]
pub(crate) fn is_pid_alive(pid: i32) -> bool {
    use nix::sys::signal::kill;
    use nix::unistd::Pid;
    pid > 0 && kill(Pid::from_raw(pid), None).is_ok()
}

/// Sends `SIGKILL` to process group `pgid` (guarded to `pgid > 1`), returning whether delivered.
#[cfg(unix)]
pub(crate) fn signal_process_group_kill(pgid: u32) -> bool {
    use nix::sys::signal::{killpg, Signal};
    use nix::unistd::Pid;
    i32::try_from(pgid)
        .is_ok_and(|raw| raw > 1 && killpg(Pid::from_raw(raw), Signal::SIGKILL).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn config_loading_enforces_missing_file_case_insensitive_jsonc_and_object_root() {
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("missing.toml");
        assert_eq!(load_config_json(&missing).unwrap(), json!({}));
        assert!(try_load_config(&missing).is_err());

        let blank = dir.path().join("blank.JSON");
        std::fs::write(&blank, "  \n\t ").unwrap();
        assert_eq!(load_config_json(&blank).unwrap(), json!({}));
        assert!(try_load_config(&blank).is_err());

        let jsonc = dir.path().join("cfg.JSONC");
        std::fs::write(&jsonc, "// comment\n{ \"swarm\": { \"model\": \"fast\" } }\n").unwrap();
        assert_eq!(load_config_json(&jsonc).unwrap()["swarm"]["model"], "fast");
        assert_eq!(try_load_config(&jsonc).unwrap()["swarm"]["model"], "fast");

        let arr = dir.path().join("array.json");
        std::fs::write(&arr, "[1, 2, 3]").unwrap();
        let err = load_config_json(&arr).unwrap_err();
        assert!(err.contains("must be a table/object"), "unexpected err: {err}");
        let err2 = try_load_config(&arr).unwrap_err();
        assert!(err2.contains("must be a table/object"), "unexpected err: {err2}");
    }

    #[cfg(feature = "store")]
    #[test]
    fn save_config_atomic_modes_redaction_and_disabled_groups() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config.json");
        let existing = json!({ "api_key": "real-secret", "keep": 1 });
        let saved = save_config_json(
            &cfg,
            &json!({ "api_key": "[REDACTED]", "drop_null": null, "keep": 2 }),
            &existing,
        )
        .unwrap();
        assert_eq!(saved, json!({ "api_key": "real-secret", "keep": 2 }));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cfg).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(save_config_json(&cfg, &json!({ "fresh": "[REDACTED]" }), &existing).is_err());
        assert!(save_config_json(&cfg, &json!({ "packages": "bad" }), &existing).is_err());

        let root = json!({
            "plugins": {
                "disabled": ["quota_a"],
                "quota_b": { "enabled": false },
                "quota_c": { "enabled": true }
            },
            "agent_only": { "enabled": false }
        });
        let store_disabled = collect_disabled_group_names(root.as_object(), "store");
        assert!(store_disabled.contains("quota_a"));
        assert!(store_disabled.contains("quota_b"));
        assert!(!store_disabled.contains("quota_c"));
        assert!(!store_disabled.contains("agent_only"));
        let agent_disabled = collect_disabled_group_names(root.as_object(), "agent");
        assert!(agent_disabled.contains("agent_only"));
    }

    #[cfg(all(feature = "store", unix))]
    #[test]
    fn symlink_resolution_and_bundle_default_protection() {
        use std::os::unix::fs::symlink;
        let dir = TempDir::new().unwrap();
        let real = dir.path().join("swarm.default.toml");
        std::fs::write(&real, "[swarm]\n").unwrap();
        let link = dir.path().join("active.toml");
        symlink(&real, &link).unwrap();
        assert_eq!(resolve_symlink_target(&link).unwrap(), real);
        assert!(is_bundle_default_config_path(&link, std::slice::from_ref(&real)));
        assert!(!is_bundle_default_config_path(&dir.path().join("user.toml"), &[real]));

        let a = dir.path().join("loop_a.toml");
        let b = dir.path().join("loop_b.toml");
        symlink(&b, &a).unwrap();
        symlink(&a, &b).unwrap();
        assert!(resolve_symlink_target(&a).unwrap_err().contains("too many symlink levels"));
    }

    #[test]
    fn sensitive_env_classification_and_pgid_guard() {
        for secret in [
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "OPENAI_BASE_URL",
            "MY_API_KEY",
            "FOO_CREDENTIAL_FILE",
            "password",
        ] {
            assert!(is_sensitive_env_var(secret), "{secret} must be sensitive");
        }
        for benign in ["PATH", "HOME", "IMP_AGENT_ID", "IMP_SPAWN_DEPTH", "RUST_LOG"] {
            assert!(!is_sensitive_env_var(benign), "{benign} must not be sensitive");
        }
        #[cfg(unix)]
        for bad_pgid in [0u32, 1, u32::MAX, (i32::MAX as u32) + 1] {
            assert!(!signal_process_group_kill(bad_pgid), "pgid {bad_pgid} must be rejected");
        }
    }

    #[cfg(all(feature = "store", unix))]
    #[tokio::test]
    async fn run_command_pgid_reaps_detached_grandchildren_on_timeout_and_cancel() {
        use impromptu_core::tool::ChildExit;

        let mut ok_cmd = Command::new("/bin/sh");
        ok_cmd.args(["-c", "cat"]);
        let out = run_command_pgid(ok_cmd, Some(b"ping"), Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(out.exit, ChildExit::Exited { code: 0 });
        assert_eq!(out.stdout, b"ping");

        let dir = TempDir::new().unwrap();
        let pid_file = dir.path().join("grand.pid");
        let mut to_cmd = Command::new("/bin/sh");
        to_cmd.args(["-c", "sleep 60 & echo $! > \"$1\"; wait", "sh", pid_file.to_str().unwrap()]);
        let to_out = run_command_pgid(to_cmd, None, Duration::from_millis(1200), None)
            .await
            .unwrap();
        assert_eq!(to_out.exit, ChildExit::TimedOut);
        let gpid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while is_pid_alive(gpid) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(!is_pid_alive(gpid), "grandchild {gpid} leaked after timeout");

        let pid_file2 = dir.path().join("cancel.pid");
        let tok = CancellationToken::new();
        let mut c_cmd = Command::new("/bin/sh");
        c_cmd.args(["-c", "sleep 60 & echo $! > \"$1\"; wait", "sh", pid_file2.to_str().unwrap()]);
        let tok_fire = tok.clone();
        let pf2_poll = pid_file2.clone();
        tokio::spawn(async move {
            let poll_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
            while std::fs::read_to_string(&pf2_poll)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
                .is_none()
                && tokio::time::Instant::now() < poll_deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tok_fire.cancel();
        });
        let c_out = run_command_pgid(c_cmd, None, Duration::from_secs(10), Some(&tok))
            .await
            .unwrap();
        assert_eq!(c_out.exit, ChildExit::Cancelled);
        let gpid2: i32 = std::fs::read_to_string(&pid_file2).unwrap().trim().parse().unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while is_pid_alive(gpid2) && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(!is_pid_alive(gpid2), "grandchild {gpid2} leaked after cancel");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_lifetime_spawner_keeps_pdeathsig_child_alive_after_caller_thread_exits() {
        const READY_ENV: &str = "SWARM_LOCAL_IO_PDEATHSIG_READY";
        if let Ok(ready_path) = std::env::var(READY_ENV) {
            nix::sys::prctl::set_pdeathsig(Some(nix::sys::signal::Signal::SIGTERM))
                .expect("arm PR_SET_PDEATHSIG(SIGTERM)");
            assert!(nix::unistd::getppid().as_raw() > 1, "parent exited before pdeathsig");
            let ready = PathBuf::from(ready_path);
            let tmp = ready.with_extension("tmp");
            std::fs::write(&tmp, std::process::id().to_string()).expect("write ready tmp");
            std::fs::rename(&tmp, &ready).expect("publish ready marker");
            std::thread::sleep(std::time::Duration::from_secs(30));
            return;
        }

        let dir = TempDir::new().unwrap();
        let exe = std::env::current_exe().expect("current test binary");
        let spawn_from_short_lived_thread = |ready: PathBuf, kill_on_drop: bool| {
            let exe = exe.clone();
            std::thread::spawn(move || {
                let mut cmd = Command::new(exe);
                cmd.args([
                    "--exact",
                    "local_io::tests::linux_lifetime_spawner_keeps_pdeathsig_child_alive_after_caller_thread_exits",
                    "--nocapture",
                ])
                .env_remove("TESTBRIDGE_TEST_ONLY")
                .env(READY_ENV, &ready)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
                let mut child =
                    ChildProcessGroup::spawn(cmd, kill_on_drop).expect("spawn pdeathsig child");
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !ready.is_file() {
                    if let Some(st) = child.try_wait().expect("try_wait while arming") {
                        panic!("pdeathsig child exited prematurely before ready: {st}");
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for pdeathsig child ready marker"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                child
            })
            .join()
            .expect("join short-lived spawner thread")
        };

        // Positive: `kill_on_drop = true` delegates to `imp-swarm-spawner`, so the child survives
        // exit of the short-lived caller thread while the parent process remains alive.
        let mut group = spawn_from_short_lived_thread(dir.path().join("lifetime.ready"), true);
        let child_pid = i32::try_from(group.id()).expect("valid child pid");
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            group.try_wait().expect("try_wait after caller thread exit").is_none(),
            "pdeathsig child must survive caller thread exit while parent process is alive"
        );
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None).is_ok(),
            "child pid {child_pid} must remain alive after caller thread exit"
        );

        group.kill_group();
        if let Some(mut c) = group.child.take() {
            let _ = c.wait();
        }
        assert!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(child_pid), None).is_err(),
            "child pid {child_pid} must be reaped after kill_group"
        );

        // Negative control: `kill_on_drop = false` spawns directly on the caller thread (used only
        // for `IMP_DIE_WITH_PARENT=0` detached children), confirming a `pdeathsig`-armed child
        // terminates with SIGTERM as soon as that thread exits.
        let mut direct = spawn_from_short_lived_thread(dir.path().join("direct.ready"), false);
        let exit_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let status = loop {
            if let Some(st) = direct.try_wait().expect("try_wait direct control") {
                break st;
            }
            if std::time::Instant::now() >= exit_deadline {
                direct.kill_group();
                panic!("direct caller-thread control child did not exit on thread termination");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(status.signal(), Some(nix::sys::signal::Signal::SIGTERM as i32));
    }
}
