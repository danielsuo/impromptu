//! Shared hermetic Git test fixture locating `git` on `PATH` (failing closed
//! whenever `IMP_REQUIRE_GIT=1` or running under Cargo, matching
//! `packages/workspace/tests/workspace_test.rs`).

use impromptu_git::{Git, GitConfig};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub struct TestGit {
    pub bin: PathBuf,
    pub env: BTreeMap<String, String>,
}

static TEST_GIT: OnceLock<Option<TestGit>> = OnceLock::new();

/// Returns a verified real `git` executable and optional runtime locator env
/// (`GIT_EXEC_PATH`, `GIT_TEMPLATE_DIR`). Fails closed when `IMP_REQUIRE_GIT=1`
/// or `CARGO` is set; returns `None` only in minimal sandboxes without `git`.
pub fn test_git() -> Option<&'static TestGit> {
    let found = TEST_GIT.get_or_init(|| {
        let mut env = BTreeMap::new();
        for key in ["GIT_EXEC_PATH", "GIT_TEMPLATE_DIR"] {
            if let Ok(val) = std::env::var(key) {
                if !val.trim().is_empty() {
                    env.insert(key.to_string(), val);
                }
            }
        }
        let bin = PathBuf::from("git");
        let ok = Command::new(&bin)
            .arg("--version")
            .envs(&env)
            .output()
            .is_ok_and(|o| o.status.success());
        ok.then_some(TestGit { bin, env })
    });
    if found.is_none() {
        let require = std::env::var("IMP_REQUIRE_GIT").ok().as_deref() == Some("1")
            || std::env::var_os("CARGO").is_some();
        assert!(
            !require,
            "`git` binary is required in PATH for packages/git tests"
        );
        eprintln!("skipping: `git` binary not found in PATH (set IMP_REQUIRE_GIT=1 to require)");
    }
    found.as_ref()
}

impl TestGit {
    pub fn bin_str(&self) -> String {
        self.bin.to_string_lossy().into_owned()
    }

    pub fn run_raw(&self, cwd: &Path, args: &[&str]) -> std::process::Output {
        Command::new(&self.bin)
            .args(args)
            .current_dir(cwd)
            .envs(&self.env)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap_or_else(|e| panic!("spawn git {args:?}: {e}"))
    }

    pub fn run(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.run_raw(cwd, args);
        assert!(
            out.status.success(),
            "git {args:?} in {} failed ({}): stdout={} stderr={}",
            cwd.display(),
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    pub fn init_empty(&self, dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        self.run(dir, &["init", "-b", "main"]);
        self.run(dir, &["config", "user.name", "Alice Example"]);
        self.run(dir, &["config", "user.email", "alice@example.invalid"]);
        self.run(dir, &["config", "commit.gpgsign", "false"]);
    }

    pub fn commit_file(&self, dir: &Path, rel: &str, contents: &[u8], msg: &str) -> String {
        write_file(dir, rel, contents);
        self.run(dir, &["add", "--", rel]);
        self.run(dir, &["commit", "-m", msg]);
        self.run(dir, &["rev-parse", "HEAD"])
    }

    pub fn config(&self, allowed_root: &Path, state_dir: &Path) -> GitConfig {
        GitConfig {
            git_bin: self.bin_str(),
            allowed_roots: vec![allowed_root.to_path_buf()],
            state_dir: Some(state_dir.to_path_buf()),
            command_timeout_ms: 15_000,
            ..GitConfig::default()
        }
    }

    pub fn provider(&self, repo: &Path, allowed_root: &Path, state_dir: &Path) -> Git {
        Git::with_env(self.config(allowed_root, state_dir), &self.env).with_default_cwd(repo)
    }
}

pub fn write_file(root: &Path, rel: &str, contents: &[u8]) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, contents).unwrap();
}
