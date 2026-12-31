//! Crate-private config, state-dir, sibling-DB path, env, plugin-binary lookup, sensitive-env
//! scrubbing, and zero-`unsafe` process-group helpers for `impromptu_insights`, built atop pure
//! [`impromptu_core::pkg::runtime`].

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, ConfigFormat, RuntimePaths,
};
#[cfg(unix)]
use process_wrap::std::ProcessGroup;
use process_wrap::std::{ChildWrapper, CommandWrap};
#[cfg(windows)]
use process_wrap::std::{CreationFlags, JobObject};
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use tokio::process::{
    ChildStderr as TokioChildStderr, ChildStdin as TokioChildStdin, ChildStdout as TokioChildStdout,
};

/// Buffer size in bytes for each direction of an in-process plugin [`tokio::io::duplex`] stream.
pub(crate) const INPROC_DUPLEX_BUFFER_BYTES: usize = 256 * 1024;

const PLUGIN_BIN_DIR_ENV: &str = "IMP_PLUGIN_BIN_DIR";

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

fn state_dir_from(xdg_state_home: Option<OsString>, fallback: Option<PathBuf>) -> PathBuf {
    xdg_state_home
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or(fallback)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join("impromptu")
}

/// Resolves the default Impromptu state directory (`XDG_STATE_HOME` -> OS state dir ->
/// `$HOME/.local/state` -> `/tmp`, joined with `impromptu`).
pub(crate) fn state_dir() -> PathBuf {
    let fb = dirs::state_dir().or_else(|| dirs::home_dir().map(|h| h.join(".local/state")));
    state_dir_from(std::env::var_os("XDG_STATE_HOME"), fb)
}

/// Resolves a sibling database path adjacent to `store_path`, lazily falling back to
/// [`state_dir`] when `store_path` is empty.
pub(crate) fn sibling_db_path_for_store(store_path: &Path, filename: &str) -> PathBuf {
    let base = if store_path.as_os_str().is_empty() { state_dir() } else { PathBuf::new() };
    RuntimePaths::from_roots(PathBuf::new(), base).sibling_db_path_for_store(store_path, filename)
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

/// Deserializes top-level or dotted section `key` from `path`, returning `T::default()` when
/// `path` does not exist or omits `key`, and propagating all read, parse, and schema errors.
pub(crate) fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let fmt = ConfigFormat::from_path(path);
    let root =
        parse_config_str(Some(fmt.as_str()), &raw).map_err(|e| format_config_parse_err(path, e))?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

fn check_exe_in_dir(dir: &Path, prog: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    if Path::new(prog).extension().is_none() {
        let exe = dir.join(format!("{prog}.exe"));
        if exe.is_file() {
            return Some(exe);
        }
    }
    let p = dir.join(prog);
    p.is_file().then_some(p)
}

fn resolve_bare_plugin_exe_with<F>(
    prog: &str,
    current_exe: Option<&Path>,
    env_os: F,
) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<OsString>,
{
    if prog.is_empty() || prog.contains('/') || prog.contains('\\') {
        return None;
    }
    if let Some(dir) = env_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_exe_in_dir(Path::new(&dir), prog) {
            return Some(p);
        }
    }
    let exe_dir = current_exe.and_then(Path::parent);
    let deps_parent =
        exe_dir.filter(|d| d.file_name().is_some_and(|n| n == "deps")).and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_exe_in_dir(dir, prog) {
            return Some(p);
        }
    }
    if let Some(tdir) = env_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_exe_in_dir(&Path::new(&tdir).join(profile), prog) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = env_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_exe_in_dir(&dir.join(profile), prog) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = env_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match env_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Some(exe) = current_exe {
            seeds.push(exe.to_path_buf());
        }
        if let Some(tb) = env_os("TEST_BINARY").filter(|v| !v.is_empty()) {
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
            if let Some(p) = check_exe_in_dir(&root, prog) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_exe_in_dir(&ent.path(), prog) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Resolves a bare plugin executable name (no path separator) via:
/// `IMP_PLUGIN_BIN_DIR` -> directory of `current_exe()` (and `deps` parent) -> workspace target
/// -> `TEST_SRCDIR` runfiles.
pub(crate) fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    let cur = std::env::current_exe().ok();
    resolve_bare_plugin_exe_with(prog, cur.as_deref(), |k| std::env::var_os(k))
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

fn scrub_std_child_env_from<I>(cmd: &mut Command, keys: I)
where
    I: IntoIterator<Item = OsString>,
{
    for k in keys {
        if k.to_str().is_some_and(should_scrub_env_var) {
            cmd.env_remove(&k);
        }
    }
}

/// Removes sensitive inherited parent environment variables (including host Store tokens) from
/// `cmd`.
pub(crate) fn scrub_std_child_env(cmd: &mut Command) {
    scrub_std_child_env_from(cmd, std::env::vars_os().map(|(k, _)| k));
}

#[cfg(unix)]
fn valid_unix_pgid(pid: u32) -> Option<nix::unistd::Pid> {
    i32::try_from(pid).ok().filter(|&raw| raw > 1).map(nix::unistd::Pid::from_raw)
}

#[cfg(unix)]
fn kill_unix_pgid(pid: u32) {
    if let Some(pgid) = valid_unix_pgid(pid) {
        let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGKILL);
    }
}

/// Zero-`unsafe` process-group wrapper isolating a spawned child and killing its group on drop.
///
/// Omits Linux `pre_exec(PR_SET_PDEATHSIG)` to keep the crate `#![forbid(unsafe_code)]`; callers
/// pass `IMP_DIE_WITH_PARENT=1` explicitly until host `ChildSpawner` injection lands.
pub(crate) struct ScopedProcessGroup {
    child: Option<Box<dyn ChildWrapper>>,
    pid: u32,
    kill_on_drop: bool,
}

impl ScopedProcessGroup {
    pub(crate) fn spawn(cmd: Command) -> io::Result<Self> {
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

    pub(crate) fn take_tokio_pipes(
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

    pub(crate) fn signal_term(&self) {
        let Some(child) = self.child.as_ref() else {
            return;
        };
        #[cfg(unix)]
        if valid_unix_pgid(self.pid).is_some() {
            let _ = child.signal(15);
        }
        #[cfg(not(unix))]
        let _ = child;
    }

    pub(crate) fn kill_group(&mut self) {
        if !self.kill_on_drop {
            return;
        }
        // Signal the process group before `try_wait` can reap the leader and release its PID.
        #[cfg(unix)]
        kill_unix_pgid(self.pid);
        #[cfg(not(unix))]
        let _ = self.pid;
        if let Some(child) = self.child.as_mut() {
            if child.kill().is_err() {
                let _ = child.try_wait();
            }
        }
        self.kill_on_drop = false;
    }

    pub(crate) async fn kill_and_reap(mut self) {
        self.kill_group();
        if let Some(mut child) = self.child.take() {
            let _ = tokio::task::spawn_blocking(move || child.wait()).await;
        }
    }
}

impl Drop for ScopedProcessGroup {
    fn drop(&mut self) {
        if self.kill_on_drop {
            self.kill_group();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use tempfile::TempDir;

    #[derive(Debug, Default, PartialEq, Eq, Deserialize)]
    #[serde(default, deny_unknown_fields)]
    struct SampleSection {
        enabled: bool,
        min_sessions: u64,
    }

    #[test]
    fn state_dir_from_sibling_db_and_env_or_process() {
        assert_eq!(
            state_dir_from(Some(OsString::from("/xdg")), Some(PathBuf::from("/fb"))),
            PathBuf::from("/xdg/impromptu")
        );
        assert_eq!(
            state_dir_from(Some(OsString::new()), Some(PathBuf::from("/fb"))),
            PathBuf::from("/fb/impromptu")
        );
        assert_eq!(state_dir_from(None, None), PathBuf::from("/tmp/impromptu"));

        assert_eq!(
            sibling_db_path_for_store(Path::new(""), "traces.db"),
            state_dir().join("traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("store.db"), "traces.db"),
            PathBuf::from("traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("/a/b/store.db"), "traces.db"),
            PathBuf::from("/a/b/traces.db")
        );
        assert_eq!(
            sibling_db_path_for_store(Path::new("/"), "traces.db"),
            PathBuf::from("traces.db")
        );

        let mut env = BTreeMap::new();
        env.insert("PATH".into(), String::new());
        assert_eq!(env_or_process(&env, "PATH"), Some(String::new()));
        assert_eq!(
            env_or_process(&BTreeMap::new(), "IMP_INSIGHTS_LOCAL_IO_DEFINITELY_UNSET"),
            None
        );
    }

    #[test]
    fn insights_try_load_config_section_formats_and_fail_closed_errors() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(
                &tmp.path().join("missing.toml"),
                "plugins.lightbulb"
            )
            .unwrap(),
            SampleSection::default()
        );

        let dir_err =
            try_load_config_section::<SampleSection>(tmp.path(), "plugins.lightbulb").unwrap_err();
        assert!(dir_err.contains("failed to read"), "{dir_err}");

        let toml_cfg = tmp.path().join("config.toml");
        std::fs::write(&toml_cfg, "[plugins.lightbulb]\nenabled = true\nmin_sessions = 5\n")
            .unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(&toml_cfg, "plugins.lightbulb").unwrap(),
            SampleSection { enabled: true, min_sessions: 5 }
        );
        assert_eq!(
            try_load_config_section::<SampleSection>(&toml_cfg, "plugins.missing").unwrap(),
            SampleSection::default()
        );

        let nad_err = try_load_config_section::<SampleSection>(
            &toml_cfg.join("nested.toml"),
            "plugins.lightbulb",
        )
        .unwrap_err();
        assert!(nad_err.contains("failed to read"), "{nad_err}");

        let jsonc_cfg = tmp.path().join("config.JSONC");
        std::fs::write(
            &jsonc_cfg,
            "// note\n{ \"plugins.lightbulb\": { \"min_sessions\": 3 }, \"plugins\": { \"lightbulb\": { \"min_sessions\": 9 }, \"skill_prune_audit\": { \"enabled\": true } }, }\n",
        )
        .unwrap();
        assert_eq!(
            try_load_config_section::<SampleSection>(&jsonc_cfg, "plugins.lightbulb").unwrap(),
            SampleSection { enabled: false, min_sessions: 3 }
        );
        assert_eq!(
            try_load_config_section::<SampleSection>(&jsonc_cfg, "plugins.skill_prune_audit")
                .unwrap(),
            SampleSection { enabled: true, min_sessions: 0 }
        );

        let bad_root = tmp.path().join("array.JSON");
        std::fs::write(&bad_root, "[]").unwrap();
        let root_err =
            try_load_config_section::<SampleSection>(&bad_root, "plugins.lightbulb").unwrap_err();
        assert!(root_err.contains("must be a table/object"), "{root_err}");

        let bad_toml = tmp.path().join("bad.toml");
        std::fs::write(&bad_toml, "[plugins\n").unwrap();
        let toml_err =
            try_load_config_section::<SampleSection>(&bad_toml, "plugins.lightbulb").unwrap_err();
        assert!(toml_err.contains("invalid TOML in"), "{toml_err}");

        let bad_json = tmp.path().join("bad.json");
        std::fs::write(&bad_json, "").unwrap();
        let json_err =
            try_load_config_section::<SampleSection>(&bad_json, "plugins.lightbulb").unwrap_err();
        assert!(json_err.contains("invalid JSON5 in"), "{json_err}");

        let bad_schema = tmp.path().join("schema.toml");
        std::fs::write(&bad_schema, "[plugins.lightbulb]\nextra = 1\n").unwrap();
        let schema_err =
            try_load_config_section::<SampleSection>(&bad_schema, "plugins.lightbulb").unwrap_err();
        assert!(schema_err.contains("invalid [plugins.lightbulb] in"), "{schema_err}");
    }

    #[test]
    fn resolve_bare_plugin_exe_precedence_and_separator_rejection() {
        let tmp = TempDir::new().unwrap();
        assert_eq!(resolve_bare_plugin_exe_with("", None, |_| None), None);
        assert_eq!(resolve_bare_plugin_exe_with("a/b", None, |_| None), None);
        assert_eq!(resolve_bare_plugin_exe_with("a\\b", None, |_| None), None);

        let bin_dir = tmp.path().join("bin");
        let target_debug = tmp.path().join("target/debug");
        let deps_dir = target_debug.join("deps");
        let runfiles_tape = tmp.path().join("runfiles/ws/repo/plugins/tape");
        for d in [&bin_dir, &deps_dir, &runfiles_tape] {
            std::fs::create_dir_all(d).unwrap();
        }
        let rf_bin = runfiles_tape.join("impromptu-tape");
        std::fs::write(&rf_bin, "").unwrap();

        let mut env: BTreeMap<&str, OsString> = BTreeMap::new();
        env.insert("TEST_SRCDIR", tmp.path().join("runfiles").into_os_string());
        env.insert("TEST_WORKSPACE", OsString::from("ws"));
        env.insert("TEST_BINARY", OsString::from("repo/packages/insights/insights_test"));
        assert_eq!(
            resolve_bare_plugin_exe_with("impromptu-tape", None, |k| env.get(k).cloned()),
            Some(rf_bin)
        );

        let deps_parent_bin = target_debug.join("impromptu-tape");
        std::fs::write(&deps_parent_bin, "").unwrap();
        let cur_exe = deps_dir.join("insights_test");
        assert_eq!(
            resolve_bare_plugin_exe_with("impromptu-tape", Some(&cur_exe), |k| env.get(k).cloned()),
            Some(deps_parent_bin)
        );

        let override_bin = bin_dir.join("impromptu-tape");
        std::fs::write(&override_bin, "").unwrap();
        env.insert(PLUGIN_BIN_DIR_ENV, bin_dir.into_os_string());
        assert_eq!(
            resolve_bare_plugin_exe_with("impromptu-tape", Some(&cur_exe), |k| env.get(k).cloned()),
            Some(override_bin)
        );
    }

    #[test]
    fn scrub_std_child_env_removes_sensitive_and_store_tokens() {
        let mut cmd = Command::new("impromptu-tape");
        let keys = [
            "PATH",
            "IMP_STATE_DIR",
            "IMP_STORE_ADMIN_TOKEN",
            "IMP_STORE_AUTH_TOKEN",
            "OPENAI_API_KEY",
            "ANTHROPIC_BASE_URL",
            "GEMINI_API_KEY",
            "AWS_SESSION_TOKEN",
            "MY_DB_PASSWORD",
            "CLOUD_CREDENTIALS_FILE",
            "AUTHORIZATION",
        ];
        scrub_std_child_env_from(&mut cmd, keys.into_iter().map(OsString::from));
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert!(!removed.iter().any(|k| k == "PATH" || k == "IMP_STATE_DIR"));
        for sensitive in &keys[2..] {
            assert!(removed.iter().any(|k| k == sensitive), "missing scrub for {sensitive}");
        }
        #[cfg(unix)]
        {
            assert!(valid_unix_pgid(0).is_none());
            assert!(valid_unix_pgid(1).is_none());
            assert!(valid_unix_pgid(u32::MAX).is_none());
            assert_eq!(valid_unix_pgid(42).map(nix::unistd::Pid::as_raw), Some(42));
        }
    }
}
