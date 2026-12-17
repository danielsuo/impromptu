//! Git CLI helpers, source classification, and symlink management for `imp plugin`.

use impromptu_host::config::resolve_path;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSourceKind {
    Local(PathBuf),
    BundleDir(PathBuf),
    BundleArchive(PathBuf),
    Git { url: String, display: String },
}

pub struct TempStageGuard {
    pub path: PathBuf,
    armed: bool,
}

impl TempStageGuard {
    pub fn new(parent: &Path, prefix: &str) -> Result<Self, String> {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".{prefix}-{}-{seq}", std::process::id()));
        Ok(Self { path, armed: true })
    }

    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempStageGuard {
    fn drop(&mut self) {
        if self.armed && self.path.exists() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn is_valid_slug_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && !s.starts_with('.')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_owner_repo(raw: &str) -> Option<(String, String)> {
    let stripped = raw.strip_suffix(".git").unwrap_or(raw);
    let (owner, repo) = stripped.split_once('/')?;
    if repo.contains('/') || !is_valid_slug_segment(owner) || !is_valid_slug_segment(repo) {
        return None;
    }
    Some((owner.to_string(), repo.to_string()))
}

fn looks_like_local_path(raw: &str) -> bool {
    raw == "."
        || raw == ".."
        || raw.starts_with("./")
        || raw.starts_with("../")
        || raw.starts_with('/')
        || raw.starts_with("~/")
        || raw.ends_with("plugin.toml")
        || raw.ends_with("imp-bundle.toml")
        || raw.ends_with(".tar.gz")
        || raw.ends_with(".tgz")
}

pub fn classify_plugin_source(raw: &str) -> Result<PluginSourceKind, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("plugin source must be a non-empty path or Git repository".into());
    }
    let has_git_scheme = trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || trimmed.starts_with("ssh://")
        || trimmed.starts_with("git://")
        || trimmed.starts_with("file://")
        || trimmed.starts_with("git@");
    if !has_git_scheme {
        if let Some(resolved) = resolve_path(trimmed) {
            if resolved.exists() {
                let s = resolved.to_string_lossy();
                if resolved.is_file() && (s.ends_with(".tar.gz") || s.ends_with(".tgz")) {
                    return Ok(PluginSourceKind::BundleArchive(resolved));
                }
                if resolved.is_dir() && resolved.join("imp-bundle.toml").is_file() {
                    return Ok(PluginSourceKind::BundleDir(resolved));
                }
                if resolved.is_file()
                    && resolved.file_name().and_then(|s| s.to_str()) == Some("imp-bundle.toml")
                {
                    let parent = resolved
                        .parent()
                        .filter(|p| !p.as_os_str().is_empty())
                        .unwrap_or_else(|| Path::new("."))
                        .to_path_buf();
                    return Ok(PluginSourceKind::BundleDir(parent));
                }
                return Ok(PluginSourceKind::Local(resolved));
            }
        }
        if looks_like_local_path(trimmed) {
            return Err(format!("local plugin path '{trimmed}' does not exist"));
        }
    }
    if has_git_scheme {
        return Ok(PluginSourceKind::Git {
            url: trimmed.to_string(),
            display: trimmed.to_string(),
        });
    }
    if let Some(rest) = trimmed.strip_prefix("github:") {
        let (owner, repo) = parse_owner_repo(rest).ok_or_else(|| {
            format!("invalid github: plugin spec '{trimmed}'; expected github:owner/repo")
        })?;
        return Ok(PluginSourceKind::Git {
            url: format!("https://github.com/{owner}/{repo}.git"),
            display: format!("github:{owner}/{repo}"),
        });
    }
    if let Some((owner, repo)) = parse_owner_repo(trimmed) {
        return Ok(PluginSourceKind::Git {
            url: format!("https://github.com/{owner}/{repo}.git"),
            display: format!("{owner}/{repo}"),
        });
    }
    Err(format!(
        "unrecognized plugin source '{trimmed}': pass a local directory, Git URL, github:owner/repo, or owner/repo"
    ))
}

pub fn resolve_local_plugin_root(path: &Path) -> Result<PathBuf, String> {
    let dir = if path.is_file()
        && path.file_name().and_then(|s| s.to_str()) == Some("plugin.toml")
    {
        path.parent().unwrap_or_else(|| Path::new("."))
    } else {
        path
    };
    let canon = std::fs::canonicalize(dir)
        .map_err(|e| format!("plugin path '{}' is not accessible: {e}", dir.display()))?;
    if !canon.is_dir() || !canon.join("plugin.toml").is_file() {
        return Err(format!("missing plugin.toml in '{}'", canon.display()));
    }
    Ok(canon)
}

fn run_git(args: &[&str], dir: Option<&Path>) -> Result<String, String> {
    let mut cmd = Command::new("git");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    cmd.args(args).env("GIT_TERMINAL_PROMPT", "0");
    let out = cmd.output().map_err(|e| format!("failed to run git: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit code {:?}", out.status.code())
        } else {
            stderr
        };
        return Err(format!("git {} failed: {detail}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub fn git_rev_parse_head(repo_dir: &Path) -> Result<String, String> {
    run_git(&["rev-parse", "HEAD"], Some(repo_dir))
}

pub fn git_clone(url: &str, dest: &Path) -> Result<String, String> {
    let dest_s = dest.to_string_lossy();
    run_git(&["clone", "--quiet", url, dest_s.as_ref()], None)?;
    git_rev_parse_head(dest)
}

pub fn git_checkout_rev(repo_dir: &Path, rev: &str) -> Result<(), String> {
    run_git(&["checkout", "--quiet", rev], Some(repo_dir))?;
    Ok(())
}

pub fn git_pull_ff(repo_dir: &Path) -> Result<(String, String), String> {
    let old = git_rev_parse_head(repo_dir)?;
    let on_branch = Command::new("git")
        .arg("-C")
        .arg(repo_dir)
        .args(["symbolic-ref", "-q", "HEAD"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .is_ok_and(|o| o.status.success());
    if on_branch {
        run_git(&["pull", "--ff-only", "--quiet"], Some(repo_dir))?;
    } else {
        run_git(&["fetch", "--quiet", "origin"], Some(repo_dir))?;
        let target = run_git(&["rev-parse", "FETCH_HEAD"], Some(repo_dir))?;
        git_checkout_rev(repo_dir, &target)?;
    }
    let new = git_rev_parse_head(repo_dir)?;
    Ok((old, new))
}

pub fn replace_symlink(target: &Path, link_path: &Path) -> Result<(), String> {
    if let Some(parent) = link_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(link_path) {
        if meta.file_type().is_symlink() {
            std::fs::remove_file(link_path)
                .map_err(|e| format!("failed to replace symlink {}: {e}", link_path.display()))?;
        } else {
            return Err(format!(
                "plugin install path '{}' already exists as a directory; remove it first with `imp plugin remove`",
                link_path.display()
            ));
        }
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path).map_err(|e| {
            format!("failed to symlink {} -> {}: {e}", link_path.display(), target.display())
        })?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = target;
        Err("symlinking local plugins requires a Unix host".into())
    }
}

#[cfg(test)]
mod tests {
    use super::{classify_plugin_source, PluginSourceKind};

    #[test]
    fn classify_plugin_source_handles_shorthands_urls_and_rejects_bad_specs() {
        assert_eq!(
            classify_plugin_source("owner/repo").unwrap(),
            PluginSourceKind::Git {
                url: "https://github.com/owner/repo.git".into(),
                display: "owner/repo".into(),
            }
        );
        assert_eq!(
            classify_plugin_source("github:acme/my-plugin").unwrap(),
            PluginSourceKind::Git {
                url: "https://github.com/acme/my-plugin.git".into(),
                display: "github:acme/my-plugin".into(),
            }
        );
        assert_eq!(
            classify_plugin_source("file:///tmp/some-repo").unwrap(),
            PluginSourceKind::Git {
                url: "file:///tmp/some-repo".into(),
                display: "file:///tmp/some-repo".into(),
            }
        );
        assert!(classify_plugin_source("").is_err());
        assert!(classify_plugin_source("./definitely-does-not-exist-plugin").is_err());
        assert!(classify_plugin_source("not-a-valid-spec").is_err());
    }
}
