//! Workspace isolation, host-global config path filtering, and verifier path sanitization.

use crate::{canon_or_self, env_on};
use impromptu_core::pkg::{NO_USER_SKILLS_ENV, SKILLS_ISOLATED_ENV};
use std::path::{Component, Path, PathBuf};

/// Returns `true` when host-global user config/skill directories must not leak into this run.
pub fn is_skills_isolated(no_global_skills: bool) -> bool {
    no_global_skills || env_on(SKILLS_ISOLATED_ENV) || env_on(NO_USER_SKILLS_ENV)
}

fn host_global_config_roots_from(home: Option<&Path>, xdg: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(h) = home.filter(|p| !p.as_os_str().is_empty()) {
        roots.push(h.join(".config/impromptu"));
        roots.push(h.join(".config/swarm"));
        roots.push(h.join(".gemini"));
    }
    if let Some(x) = xdg.filter(|p| !p.as_os_str().is_empty()) {
        roots.push(x.join("impromptu"));
        roots.push(x.join("swarm"));
    }
    roots
}

fn env_home_and_xdg() -> (Option<PathBuf>, Option<PathBuf>) {
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    (home, xdg)
}

fn has_tilde_host_prefix(trimmed: &str) -> bool {
    const PREFIXES: [&str; 3] = ["~/.config/impromptu", "~/.config/swarm", "~/.gemini"];
    PREFIXES
        .iter()
        .any(|pfx| trimmed == *pfx || trimmed.starts_with(&format!("{pfx}/")))
}

/// Component-aware check against explicit host-global config roots (`roots`) and `~/` prefixes.
pub fn is_host_global_config_path_with_roots(path: &Path, roots: &[PathBuf]) -> bool {
    let s = path.to_string_lossy();
    let trimmed = s.trim();
    if has_tilde_host_prefix(trimmed) {
        return true;
    }
    let canon = canon_or_self(path);
    roots.iter().any(|root| {
        let root_canon = canon_or_self(root);
        path.starts_with(root) || canon.starts_with(&root_canon)
    })
}

/// Returns `true` if `path` (raw or resolved) resides under a host-global user config directory
/// (`~/.config/impromptu`, `~/.config/swarm`, `~/.gemini`, or `$XDG_CONFIG_HOME/{impromptu,swarm}`).
pub fn is_host_global_config_path(path: &Path) -> bool {
    let (home, xdg) = env_home_and_xdg();
    let roots = host_global_config_roots_from(home.as_deref(), xdg.as_deref());
    is_host_global_config_path_with_roots(path, &roots)
}

fn cargo_toml_is_workspace_root(path: &Path) -> bool {
    path.is_file()
        && std::fs::read_to_string(path)
            .map(|s| s.lines().any(|l| l.trim() == "[workspace]"))
            .unwrap_or(false)
}

fn is_skill_root_dir(dir: &Path) -> bool {
    if !dir.is_dir() || dir.join("Cargo.toml").is_file() {
        return false;
    }
    if dir.join("SKILL.md").is_file() {
        return true;
    }
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| e.path().join("SKILL.md").is_file()))
        .unwrap_or(false)
}

/// Walks `cwd` ancestors bounded by repository markers (`.git`, `.hg`, workspace `Cargo.toml`,
/// and `home`) to locate the active project workspace containing `.agents/skills`, `skills/`, or
/// `tools/verify/` without ever climbing into or returning `home`.
pub fn detect_workspace_root_with_home(cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let start = cwd?;
    let base = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    let home_canon = home.map(canon_or_self);
    for anc in base.ancestors() {
        if let (Some(h), Some(hc)) = (home, home_canon.as_ref()) {
            if anc == h || canon_or_self(anc) == *hc {
                break;
            }
        }
        if is_skill_root_dir(&anc.join(".agents/skills"))
            || is_skill_root_dir(&anc.join("skills"))
            || anc.join("tools/verify").is_dir()
        {
            return Some(anc.to_path_buf());
        }
        if anc.join(".git").exists()
            || anc.join(".hg").exists()
            || cargo_toml_is_workspace_root(&anc.join("Cargo.toml"))
        {
            break;
        }
    }
    None
}

/// Convenience wrapper for [`detect_workspace_root_with_home`] reading `HOME` from the environment.
pub fn detect_workspace_root(cwd: Option<&Path>) -> Option<PathBuf> {
    let (home, _) = env_home_and_xdg();
    detect_workspace_root_with_home(cwd, home.as_deref())
}

fn split_cmd_exe_and_args(raw: &str) -> (&str, Option<&str>) {
    let t = raw.trim();
    match t.split_once(char::is_whitespace) {
        Some((exe, args)) => {
            let args = args.trim_start();
            (exe, (!args.is_empty()).then_some(args))
        }
        None => (t, None),
    }
}

fn extract_verifier_subpath(exe: &str, roots: &[PathBuf]) -> Option<PathBuf> {
    if exe.is_empty() || !is_host_global_config_path_with_roots(Path::new(exe), roots) {
        return None;
    }
    let comps: Vec<_> = Path::new(exe).components().collect();
    let idx = comps
        .iter()
        .position(|c| matches!(c, Component::Normal(s) if *s == "verifiers"))?;
    let rest: PathBuf = comps[idx + 1..].iter().collect();
    (!rest.as_os_str().is_empty()).then_some(rest)
}

/// Rewrites host-global `~/.config/{impromptu,swarm}/verifiers/...` entries (preserving trailing CLI
/// args) to `<ws>/tools/verify/...` when the active workspace owns a matching verifier, or drops them
/// when `isolated` is `true`.
pub fn sanitize_verifiers_for_workspace_with_roots(
    verifiers: &mut Vec<String>,
    ws: Option<&Path>,
    isolated: bool,
    roots: &[PathBuf],
) {
    let local_dir = ws.map(|w| w.join("tools/verify")).filter(|d| d.is_dir());
    let mut out = Vec::with_capacity(verifiers.len());
    for raw in verifiers.drain(..) {
        let (exe, args) = split_cmd_exe_and_args(&raw);
        if let Some(sub) = extract_verifier_subpath(exe, roots) {
            if let Some(ref ldir) = local_dir {
                let cand = ldir.join(&sub);
                if cand.exists() {
                    let rewritten = match args {
                        Some(a) => format!("{} {a}", cand.display()),
                        None => cand.display().to_string(),
                    };
                    out.push(rewritten);
                    continue;
                }
            }
            if isolated {
                continue;
            }
        } else if isolated
            && !exe.is_empty()
            && is_host_global_config_path_with_roots(Path::new(exe), roots)
        {
            continue;
        }
        out.push(raw);
    }
    *verifiers = out;
}

/// Convenience wrapper for [`sanitize_verifiers_for_workspace_with_roots`] reading `HOME`/`XDG_CONFIG_HOME`.
pub fn sanitize_verifiers_for_workspace(
    verifiers: &mut Vec<String>,
    ws: Option<&Path>,
    isolated: bool,
) {
    let (home, xdg) = env_home_and_xdg();
    let roots = host_global_config_roots_from(home.as_deref(), xdg.as_deref());
    sanitize_verifiers_for_workspace_with_roots(verifiers, ws, isolated, &roots);
}
