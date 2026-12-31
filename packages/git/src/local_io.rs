//! Crate-local config, path, atomic-write, plugin-discovery, and PGID subprocess
//! I/O helpers for `impromptu_git` (keeping `impromptu_core` usage strictly pure).

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
};
use impromptu_core::plugin::{
    PluginManifest, PluginPolicyConfig, PluginsConfig, PLUGIN_BIN_DIR_ENV,
};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde_json::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    xdg_path("XDG_STATE_HOME", fb, "/tmp", "impromptu")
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
    let tmp = path.with_file_name(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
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

fn is_sensitive_env_var(name: &str) -> bool {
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
        if k.to_str().is_some_and(is_sensitive_env_var) {
            cmd.env_remove(&k);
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
    pub(crate) fn spawn(cmd: Command, kill_on_drop: bool) -> io::Result<Self> {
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
        Ok(Self { child: Some(child), pid, kill_on_drop })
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
        #[cfg(not(unix))]
        let _ = self.pid;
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

pub(crate) enum CommandRunOutcome {
    Exited { code: i32, stdout: Vec<u8>, stderr: Vec<u8> },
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

pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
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
    group.kill_group();
    group.disarm();
    let (stdout, stderr) = match tokio::time::timeout(Duration::from_millis(500), async {
        tokio::join!(out_task, err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => (Vec::new(), Vec::new()),
    };
    Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
}
