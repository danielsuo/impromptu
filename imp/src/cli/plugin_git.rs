//! Git CLI helpers and source classification for `imp pkg {registry, compat}`.

use crate::runtime::resolve_path;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSourceKind {
    Local(PathBuf),
    Git { url: String },
}

pub struct TempStageGuard {
    pub path: PathBuf,
}

impl TempStageGuard {
    pub fn new(parent: &Path, prefix: &str) -> Result<Self, String> {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
        let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".{prefix}-{}-{seq}", std::process::id()));
        Ok(Self { path })
    }
}

impl Drop for TempStageGuard {
    fn drop(&mut self) {
        if self.path.exists() {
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
                    return Err(format!(
                        "plugin source must be a plugin directory or Git repo, not archive {} (use `imp pkg install` for package archives)",
                        resolved.display()
                    ));
                }
                if resolved.is_file()
                    && resolved.file_name().and_then(|s| s.to_str()) == Some("imp-bundle.toml")
                {
                    return Err(format!(
                        "plugin source must be a plugin directory or Git repo, not bundle manifest {} (use `imp pkg install` for packages)",
                        resolved.display()
                    ));
                }
                return Ok(PluginSourceKind::Local(resolved));
            }
        }
        if looks_like_local_path(trimmed) {
            return Err(format!("local plugin path '{trimmed}' does not exist"));
        }
    }
    if has_git_scheme {
        return Ok(PluginSourceKind::Git { url: trimmed.to_string() });
    }
    if let Some(rest) = trimmed.strip_prefix("github:") {
        let (owner, repo) = parse_owner_repo(rest).ok_or_else(|| {
            format!("invalid github: plugin spec '{trimmed}'; expected github:owner/repo")
        })?;
        return Ok(PluginSourceKind::Git { url: format!("https://github.com/{owner}/{repo}.git") });
    }
    if let Some((owner, repo)) = parse_owner_repo(trimmed) {
        return Ok(PluginSourceKind::Git { url: format!("https://github.com/{owner}/{repo}.git") });
    }
    Err(format!(
        "unrecognized plugin source '{trimmed}': pass a local directory, Git URL, github:owner/repo, or owner/repo"
    ))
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

#[cfg(test)]
mod tests {
    use super::{classify_plugin_source, PluginSourceKind};

    #[test]
    fn classify_plugin_source_handles_shorthands_urls_and_rejects_bad_specs() {
        assert_eq!(
            classify_plugin_source("owner/repo").unwrap(),
            PluginSourceKind::Git { url: "https://github.com/owner/repo.git".into() }
        );
        assert_eq!(
            classify_plugin_source("github:acme/my-plugin").unwrap(),
            PluginSourceKind::Git { url: "https://github.com/acme/my-plugin.git".into() }
        );
        assert_eq!(
            classify_plugin_source("file:///tmp/some-repo").unwrap(),
            PluginSourceKind::Git { url: "file:///tmp/some-repo".into() }
        );
        assert!(classify_plugin_source("").is_err());
        assert!(classify_plugin_source("./definitely-does-not-exist-plugin").is_err());
        assert!(classify_plugin_source("not-a-valid-spec").is_err());
        assert!(classify_plugin_source("foo/bar.tar.gz").is_err());

        let tmp = tempfile::tempdir().unwrap();
        let tgz = tmp.path().join("legacy.tar.gz");
        std::fs::write(&tgz, b"").unwrap();
        assert!(classify_plugin_source(tgz.to_str().unwrap()).is_err());
        let bundle = tmp.path().join("imp-bundle.toml");
        std::fs::write(&bundle, b"schema_version = 1\n").unwrap();
        assert!(classify_plugin_source(bundle.to_str().unwrap()).is_err());
    }
}
