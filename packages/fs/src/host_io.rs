//! Thin crate-local filesystem, configuration, plugin-binary discovery, and process-group
//! helpers built on pure `impromptu_core::pkg::runtime` and `impromptu_core::plugin` contracts.

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, reject_legacy_plugin_config_keys, ConfigFormat,
};
use impromptu_core::plugin::{
    merge_scoped_plugin_config_stripping_enabled, resolve_spec_group_configs, HostContext,
    PluginManifest, PluginPolicyConfig, PluginSpec, PluginsConfig, PLUGIN_BIN_DIR_ENV,
};
use impromptu_core::CancellationToken;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin,
    ChildStdout as TokioChildStdout,
};
use tokio::task::JoinHandle;

// ── Env, path expansion & fail-closed jailed path folding ─────────────────────────────────────

pub(crate) fn env_or_process(env: &BTreeMap<String, String>, key: &str) -> Option<String> {
    env.get(key).cloned().or_else(|| std::env::var(key).ok())
}

pub(crate) fn resolve_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let expanded = shellexpand::full_with_context_no_errors(
        trimmed,
        || std::env::var("HOME").ok(),
        |k| std::env::var(k).ok(),
    );
    if let (Ok(repo), Some(tail)) = (std::env::var("IMP_REPO_ROOT"), expanded.strip_prefix("//")) {
        return Some(Path::new(&repo).join(tail));
    }
    Some(PathBuf::from(expanded.as_ref()))
}

/// Lexically folds `.` and `..` components on `path` strictly confined inside canonical
/// `jail_root`, canonicalizing existing prefixes and rejecting `..` past `jail_root`, `..` after a
/// missing segment, external absolute paths, and escaping symlinks.
pub(crate) fn fold_jailed_path(path: &Path, jail_root: &Path) -> Result<PathBuf, String> {
    let canon_root = std::fs::canonicalize(jail_root).map_err(|e| format!("root: {e}"))?;
    let raw = path.to_string_lossy();
    let esc = || format!("Path '{raw}' escapes root");
    if path.is_absolute() && !path.starts_with(jail_root) && !path.starts_with(&canon_root) {
        return Err(esc());
    }
    let rel = path
        .strip_prefix(jail_root)
        .or_else(|_| path.strip_prefix(&canon_root))
        .unwrap_or(path);
    let mut cur = canon_root.clone();
    let mut missing = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if missing || cur == canon_root {
                    return Err(esc());
                }
                cur.pop();
            }
            Component::Normal(seg) => {
                cur.push(seg);
                if !missing {
                    match std::fs::symlink_metadata(&cur) {
                        Ok(_) => {
                            cur = std::fs::canonicalize(&cur).map_err(|e| format!("{raw}: {e}"))?;
                            if !cur.starts_with(&canon_root) {
                                return Err(esc());
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => missing = true,
                        Err(e) => return Err(format!("{raw}: {e}")),
                    }
                }
            }
            _ => {}
        }
    }
    if !cur.starts_with(&canon_root) {
        return Err(esc());
    }
    Ok(cur)
}

// ── Config, plugin policy & multi-group config resolution ─────────────────────────────────────

fn parse_config_file(path: &Path, raw: &str) -> Result<Value, String> {
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), raw).map_err(|e| {
        if let Some(rest) = e.strip_prefix("invalid JSON5: ") {
            format!("invalid JSON5 in {}: {rest}", path.display())
        } else if let Some(rest) = e.strip_prefix("invalid TOML: ") {
            format!("invalid TOML in {}: {rest}", path.display())
        } else {
            format!("invalid config in {}: {e}", path.display())
        }
    })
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
    parse_config_file(path, &raw)
}

pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let root = parse_config_file(path, &raw)?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"));
        let candidate = base.join("impromptu/config.toml");
        candidate.exists().then_some(candidate)
    })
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
    Ok(section.parse_policies()?.remove(name).unwrap_or_default())
}

pub(crate) fn apply_host_config_to_spec(spec: &mut PluginSpec, host: &HostContext) {
    let (file_root, file_err) = match host.config_path.as_deref().filter(|p| p.exists()) {
        None => (None, None),
        Some(path) => match load_config_json(path) {
            Ok(Value::Object(map)) => (Some(map), None),
            Ok(_) => (
                None,
                Some(format!(
                    "config file {} must contain a top-level table",
                    path.display()
                )),
            ),
            Err(e) => (None, Some(e)),
        },
    };
    let store_alias = host
        .store_target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains(':'));
    spec.host = host.clone();
    let scope = spec.effective_scope();
    let mut merged = if scope.eq_ignore_ascii_case("store") {
        Value::Null
    } else {
        file_root
            .as_ref()
            .and_then(|root| root.get(&spec.name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    merge_scoped_plugin_config_stripping_enabled(
        &mut merged,
        file_root.as_ref(),
        scope,
        &spec.name,
        host.role.as_deref(),
        store_alias,
    );
    spec.config = merged;
    if let Some(e) = file_err {
        if !spec.groups.is_empty() {
            spec.group_config_error = Some(e);
            return;
        }
    }
    match resolve_spec_group_configs(
        spec,
        file_root.as_ref(),
        host.role.as_deref(),
        store_alias,
        &BTreeMap::new(),
    ) {
        Ok(gc) => {
            spec.group_configs = gc;
            spec.group_config_error = None;
        }
        Err(e) => {
            spec.group_configs.clear();
            spec.group_config_error = Some(e);
        }
    }
}

// ── Built-in OOP plugin binary & manifest directory discovery ─────────────────────────────────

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
    let Ok(raw) = std::fs::read_to_string(dir.join("plugin.toml")) else {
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

// ── Zero-unsafe PGID child execution & sensitive environment scrubbing ────────────────────────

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

fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

fn env_wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn should_scrub_env_var(name: &str, passthrough: &[String]) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    let allowed = passthrough
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .any(|p| env_wildcard_match(p, name));
    is_sensitive_env_var(name) && !allowed
}

/// Removes sensitive inherited parent environment variables from `cmd`, keeping entries matching
/// `passthrough` (exact names or `*`/`?` wildcards) while unconditionally scrubbing host Store
/// auth/admin tokens.
pub(crate) fn scrub_std_child_env(cmd: &mut Command, passthrough: &[String]) {
    for (k, _) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if should_scrub_env_var(name, passthrough) {
                cmd.env_remove(&k);
            }
        }
    }
}

/// Zero-`unsafe` process-group wrapper around `process_wrap::std::CommandWrap`. Reaps the entire
/// group on timeout, cancellation, normal exit, or `Drop` (`pre_exec(PR_SET_PDEATHSIG)` is omitted
/// here to stay free of `unsafe`; host-supervised parent-death semantics live behind
/// `impromptu_core::tool::ChildSpawner`).
struct ChildProcessGroup {
    child: Box<dyn ChildWrapper>,
    pid: u32,
    kill_on_drop: bool,
}

impl ChildProcessGroup {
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
        Ok(Self { child, pid, kill_on_drop: true })
    }

    fn take_tokio_pipes(
        &mut self,
    ) -> io::Result<(Option<TokioChildStdin>, Option<TokioChildStdout>, Option<TokioChildStderr>)>
    {
        let inner = self.child.inner_mut();
        let stdin = inner.stdin().take().map(TokioChildStdin::from_std).transpose()?;
        let stdout = inner.stdout().take().map(TokioChildStdout::from_std).transpose()?;
        let stderr = inner.stderr().take().map(TokioChildStderr::from_std).transpose()?;
        Ok((stdin, stdout, stderr))
    }

    fn kill_group(&mut self) {
        if self.child.kill().is_err() {
            let _ = self.child.try_wait();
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

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.child.try_wait()
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        self.child.wait()
    }

    fn disarm(&mut self) {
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

/// Runs `cmd` inside its own `process_wrap` process group, streaming optional `stdin_bytes`,
/// enforcing `timeout` and `cancel`, and killing the full process group on timeout, cancellation,
/// drop, and post-exit to reap detached grandchildren.
pub(crate) async fn run_command_pgid(
    mut cmd: Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> io::Result<CommandRunOutcome> {
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut group = ChildProcessGroup::spawn(cmd)?;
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
    let out_task = spawn_pipe_reader(stdout);
    let err_task = spawn_pipe_reader(stderr);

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
        tokio::join!(out_task, err_task)
    })
    .await
    {
        Ok((o, e)) => (o.unwrap_or_default(), e.unwrap_or_default()),
        Err(_) => (Vec::new(), Vec::new()),
    };
    Ok(CommandRunOutcome::Exited { code: exit_code.unwrap_or(1), stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_jailed_path_rejects_traversal_missing_parent_and_escaping_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let jail = tmp.path().join("jail");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(jail.join("sub")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "nope").unwrap();
        let canon_jail = std::fs::canonicalize(&jail).unwrap();

        assert!(fold_jailed_path(Path::new("../outside/secret.txt"), &jail).is_err());
        assert!(fold_jailed_path(Path::new("sub/../../outside/secret.txt"), &jail).is_err());
        assert!(fold_jailed_path(Path::new("missing/../ok.txt"), &jail).is_err());
        assert!(fold_jailed_path(&outside.join("secret.txt"), &jail).is_err());

        assert_eq!(
            fold_jailed_path(Path::new("sub/../new_dir/file.txt"), &jail).unwrap(),
            canon_jail.join("new_dir/file.txt")
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, jail.join("esc_link")).unwrap();
            assert!(fold_jailed_path(Path::new("esc_link/secret.txt"), &jail).is_err());
            assert!(fold_jailed_path(Path::new("esc_link/new.txt"), &jail).is_err());

            let jail_alias = tmp.path().join("jail_alias");
            std::os::unix::fs::symlink(&jail, &jail_alias).unwrap();
            assert_eq!(
                fold_jailed_path(&jail_alias.join("sub/created.txt"), &jail_alias).unwrap(),
                canon_jail.join("sub/created.txt")
            );
            assert!(fold_jailed_path(&jail_alias.join("../outside/secret.txt"), &jail_alias).is_err());
        }
    }

    #[test]
    fn should_scrub_env_var_enforces_patterns_wildcards_and_non_passthrough_tokens() {
        let none: Vec<String> = Vec::new();
        assert!(should_scrub_env_var("OPENAI_API_KEY", &none));
        assert!(should_scrub_env_var("GITHUB_TOKEN", &none));
        assert!(should_scrub_env_var("MY_CREDENTIAL_FILE", &none));
        assert!(should_scrub_env_var("password", &none));
        assert!(!should_scrub_env_var("PATH", &none));
        assert!(!should_scrub_env_var("SSH_AUTH_SOCK", &none));

        let allow_gh = vec!["GITHUB_*".to_string(), "CUSTOM_?EY".to_string()];
        assert!(!should_scrub_env_var("GITHUB_TOKEN", &allow_gh));
        assert!(!should_scrub_env_var("CUSTOM_KEY", &allow_gh));
        assert!(should_scrub_env_var("OPENAI_API_KEY", &allow_gh));

        let star = vec!["*".to_string()];
        assert!(should_scrub_env_var("IMP_STORE_ADMIN_TOKEN", &star));
        assert!(should_scrub_env_var("IMP_STORE_AUTH_TOKEN", &star));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_command_pgid_handles_stdin_cancel_and_timeout_grandchild_reap() {
        let mut echo = Command::new("sh");
        echo.args(["-c", "cat"]);
        match run_command_pgid(echo, Some(b"hello pgid"), Duration::from_secs(5), None)
            .await
            .unwrap()
        {
            CommandRunOutcome::Exited { code, stdout, .. } => {
                assert_eq!(code, 0);
                assert_eq!(stdout, b"hello pgid");
            }
            _ => panic!("expected clean exit"),
        }

        let tmp = tempfile::tempdir().unwrap();
        let pid_file = tmp.path().join("grandchild.pid");
        let mut sleeper = Command::new("sh");
        sleeper.args([
            "-c",
            &format!("sleep 30 & echo $! > '{}' && wait", pid_file.display()),
        ]);
        let out = run_command_pgid(sleeper, None, Duration::from_millis(200), None)
            .await
            .unwrap();
        assert!(matches!(out, CommandRunOutcome::TimedOut));
        if let Ok(raw) = std::fs::read_to_string(&pid_file) {
            if let Ok(gpid) = raw.trim().parse::<i32>() {
                let is_running = || {
                    if nix::sys::signal::kill(nix::unistd::Pid::from_raw(gpid), None).is_err() {
                        return false;
                    }
                    std::fs::read_to_string(format!("/proc/{gpid}/stat"))
                        .map(|s| !s.rsplit(") ").next().is_some_and(|rest| rest.starts_with('Z')))
                        .unwrap_or(true)
                };
                for _ in 0..25 {
                    if !is_running() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                assert!(!is_running(), "timed-out PGID grandchild {gpid} must be reaped");
            }
        }

        let cancel = CancellationToken::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel_trigger.cancel();
        });
        let mut cancelled_cmd = Command::new("sh");
        cancelled_cmd.args(["-c", "sleep 30"]);
        let out =
            run_command_pgid(cancelled_cmd, None, Duration::from_secs(10), Some(&cancel))
                .await
                .unwrap();
        assert!(matches!(out, CommandRunOutcome::Cancelled));
    }

    #[test]
    fn config_and_policy_helpers_fail_closed_on_malformed_json5_and_legacy_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_json = tmp.path().join("config.json");
        std::fs::write(&bad_json, "[1, 2, 3]").unwrap();
        assert!(try_load_config_section::<Value>(&bad_json, "fs").is_err());
        assert!(policy_for_plugin(Some(&bad_json), "fs").is_err());

        let legacy_toml = tmp.path().join("legacy.toml");
        std::fs::write(&legacy_toml, "[plugins.oop.fs]\nenabled = true\n").unwrap();
        assert!(policy_for_plugin(Some(&legacy_toml), "fs").is_err());

        let jsonc = tmp.path().join("ok.jsonc");
        std::fs::write(&jsonc, "{ // comment\n  \"plugins\": { \"fs\": { \"enabled\": false } } }")
            .unwrap();
        let pol = policy_for_plugin(Some(&jsonc), "fs").unwrap();
        assert_eq!(pol.enabled, Some(false));
    }
}
