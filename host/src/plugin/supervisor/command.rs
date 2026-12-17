use super::super::PluginSpec;
use crate::process::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

pub(crate) const ONESHOT_OBS_SEMAPHORE: usize = 8;
/// Env var checked before `current_exe()` when resolving bare plugin binaries.
pub const PLUGIN_BIN_DIR_ENV: &str = "IMP_PLUGIN_BIN_DIR";

/// Resolves a bare plugin executable name (`cmd = ["foo"]`, no path separator) via:
/// `IMP_PLUGIN_BIN_DIR` -> directory of `current_exe()` (and `deps` parent) -> workspace target.
pub fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let cand_names = |name: &str| -> Vec<String> {
        #[cfg(windows)]
        if !has_ext {
            return vec![format!("{name}.exe"), name.to_string()];
        }
        let _ = has_ext;
        vec![name.to_string()]
    };
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        for n in cand_names(prog) {
            let p = dir.join(&n);
            if p.is_file() {
                return Some(p);
            }
        }
        None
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
                if let Some(dir) = cur.parent() {
                    if let Some(p) = check_dir(&dir.join("target/debug")) {
                        return Some(p);
                    }
                    if let Some(p) = check_dir(&dir.join("target/release")) {
                        return Some(p);
                    }
                    cur = dir;
                } else {
                    break;
                }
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
            seeds.push(if p.is_absolute() {
                p.to_path_buf()
            } else {
                base.join(p)
            });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["plugins", "ui"] {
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

fn check_confined_exe(candidate: &Path, spec: &PluginSpec, prog: &str) -> Result<PathBuf, String> {
    let folded = crate::config::fold_lex_path(candidate, Some(&spec.root_dir))?;
    if !spec.root_dir.as_os_str().is_empty() && folded.exists() {
        if let (Ok(root_c), Ok(exe_c)) = (
            std::fs::canonicalize(&spec.root_dir),
            std::fs::canonicalize(&folded),
        ) {
            if !exe_c.starts_with(&root_c) {
                return Err(format!(
                    "plugin '{}': command '{}' escapes root '{}'",
                    spec.name,
                    prog,
                    spec.root_dir.display()
                ));
            }
        }
    }
    Ok(folded)
}

pub(crate) fn resolve_command_program(prog: &str, spec: &PluginSpec) -> Result<PathBuf, String> {
    let raw = Path::new(prog);
    if raw.is_absolute() {
        return Ok(raw.to_path_buf());
    }
    if prog.contains('/') || prog.contains('\\') {
        let from_cwd = check_confined_exe(&spec.cwd.join(raw), spec, prog)?;
        if from_cwd.exists() {
            return Ok(from_cwd);
        }
        return check_confined_exe(&spec.root_dir.join(raw), spec, prog);
    }
    let local_cwd = spec.cwd.join(prog);
    if local_cwd.is_file() {
        return Ok(local_cwd);
    }
    let local = spec.root_dir.join(prog);
    if local.is_file() {
        return Ok(local);
    }
    Ok(resolve_bare_plugin_exe(prog).unwrap_or_else(|| PathBuf::from(prog)))
}

pub(crate) fn build_plugin_command(
    cmd: &[String],
    spec: &PluginSpec,
    agent_id: &str,
) -> Result<StdCommand, String> {
    let prog = resolve_command_program(&cmd[0], spec)?;
    let mut c = StdCommand::new(&prog);
    c.args(&cmd[1..]);
    if !spec.cwd.as_os_str().is_empty() {
        c.current_dir(&spec.cwd);
    }
    scrub_std_child_env(&mut c, &[]);
    c.envs(&spec.env);
    c.env("IMP_DIE_WITH_PARENT", "1");
    c.env("IMP_PLUGIN_NAME", &spec.name);
    if !spec.root_dir.as_os_str().is_empty() {
        c.env("IMP_PLUGIN_ROOT", &spec.root_dir);
    }
    c.env("IMP_AGENT_ID", agent_id);
    Ok(c)
}

pub(crate) static ONESHOT_SEM: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
pub(crate) fn oneshot_sem() -> Arc<Semaphore> {
    ONESHOT_SEM
        .get_or_init(|| Arc::new(Semaphore::new(ONESHOT_OBS_SEMAPHORE)))
        .clone()
}

pub(crate) async fn run_oneshot_command(
    cmd_parts: &[String],
    cwd: &Path,
    env: &std::collections::BTreeMap<String, String>,
    stdin_bytes: &[u8],
    timeout: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<Result<(i32, String, String), &'static str>, String> {
    let Some((prog, args)) = cmd_parts.split_first() else {
        return Err("oneshot plugin callback command is empty".into());
    };
    let mut c = StdCommand::new(prog);
    c.args(args);
    if !cwd.as_os_str().is_empty() {
        c.current_dir(cwd);
    }
    scrub_std_child_env(&mut c, &[]);
    c.envs(env);
    c.env("IMP_DIE_WITH_PARENT", "1");
    match run_command_pgid(c, Some(stdin_bytes), timeout, cancel).await {
        Ok(CommandRunOutcome::Exited {
            code,
            stdout,
            stderr,
        }) => Ok(Ok((
            code,
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))),
        Ok(CommandRunOutcome::TimedOut) => Ok(Err("timed out")),
        Ok(CommandRunOutcome::Cancelled) => Err("cancelled".into()),
        Err(e) => Err(format!("spawn oneshot '{prog}': {e}")),
    }
}
