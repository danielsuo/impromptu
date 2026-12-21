//! Concrete container (`docker` / `podman` / OCI runtime) and remote SSH [`ReadOperations`]
//! backends built atop `impromptu_core::child::run_command_pgid`.
//!
//! Security invariants:
//! - Workspace-root containment: relative paths resolve strictly inside `workdir` / `remote_root`;
//!   `..` traversal, NUL/control bytes, and external absolute paths are rejected before spawning.
//! - Pure POSIX `sh` execution (zero `python3` requirement) with deterministic single-quote
//!   escaping (`posix_shell_quote`) for paths/patterns and raw `stdin` streaming for `edit_file`
//!   so arbitrary multiline/adversarial file contents never touch shell interpolation.
//! - Read-only containers/remotes refuse `edit_file` both in `would_refuse` and at runtime.
//! - Zero secrets in `argv`: `-e KEY` name-only passthrough for containers; `-T -o BatchMode=yes`
//!   + `--` for SSH with command-execution/forwarding/config-include SSH options blocked.

use crate::backend::{
    EditFileRequest, GlobRequest, GrepRequest, ReadFileRequest, ReadOperations,
};
use crate::dry_run::FsDryRunRefusal;
use crate::fs::{format_text_content, EditMode};
use async_trait::async_trait;
use globset::Glob;
use impromptu_core::Output;
use impromptu_core::child::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
pub use impromptu_shell::remote_spec::{
    posix_shell_quote, validate_posix_root, ContainerBackend, ContainerTarget, RemoteSshSpec,
};
use impromptu_shell::remote_spec::{has_ctl_bytes, join_remote_subpath};
use impromptu_turn::ToolCall;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const DEFAULT_FS_OP_TIMEOUT_SECS: u64 = 30;

/// Resolves a user-supplied `file_path` / `path` into a clean relative path strictly contained
/// within `remote_root` (accepting relative paths, `remote_root`-prefixed absolute paths, or
/// `local_root`-prefixed absolute paths; rejecting `..`, NUL/control bytes, and external paths).
pub fn resolve_remote_rel_path(
    remote_root: &str,
    local_root: Option<&Path>,
    raw_path: &str,
) -> Result<String, String> {
    let norm_root = validate_posix_root("remote root", remote_root)?;
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || has_ctl_bytes(trimmed) {
        return Err("path must be non-empty without control characters".into());
    }
    let p = Path::new(trimmed);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("path '{trimmed}' must not contain '..' traversal"));
    }
    let rel_path: PathBuf = if !p.is_absolute() {
        p.to_path_buf()
    } else if let Ok(r) = p.strip_prefix(&norm_root) {
        r.to_path_buf()
    } else if let Some(lr) = local_root {
        if let Ok(r) = p.strip_prefix(lr) {
            r.to_path_buf()
        } else {
            return Err(format!(
                "absolute path '{trimmed}' escapes remote workspace root '{norm_root}'"
            ));
        }
    } else {
        return Err(format!(
            "absolute path '{trimmed}' escapes remote workspace root '{norm_root}'"
        ));
    };

    let joined = join_remote_subpath("/", &rel_path)?;
    match joined.strip_prefix('/') {
        None | Some("") => Ok(".".into()),
        Some(rel) => Ok(rel.to_string()),
    }
}

fn extract_call_target_path(call: &ToolCall) -> Option<String> {
    match call.name.as_str() {
        "read_file" | "edit_file" => call.args.get("file_path").and_then(Value::as_str).map(str::to_owned),
        "glob" | "grep" => call.args.get("path").and_then(Value::as_str).map(str::to_owned),
        _ => None,
    }
}

async fn run_remote_fs_cmd(
    bin: String,
    args: Vec<String>,
    env_passthrough: &[String],
    stdin_bytes: Option<&[u8]>,
    timeout_secs: u64,
    label: &str,
) -> Result<String, String> {
    let mut cmd = Command::new(&bin);
    cmd.args(&args);
    scrub_std_child_env(&mut cmd, env_passthrough);
    let outcome = run_command_pgid(
        cmd,
        stdin_bytes,
        Duration::from_secs(timeout_secs.max(1)),
        None,
    )
    .await
    .map_err(|e| format!("failed to spawn {label} '{bin}': {e}"))?;
    parse_fs_rpc_outcome(outcome, timeout_secs.max(1))
}

/// Remote SSH [`ReadOperations`] backend (`ssh -T -o BatchMode=yes ... -- <dest> <sh_cmd>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSshBackend {
    #[serde(flatten)]
    pub spec: RemoteSshSpec,
    #[serde(default)]
    pub read_only: bool,
}

impl RemoteSshBackend {
    pub fn new(destination: impl Into<String>, remote_root: impl Into<String>) -> Self {
        Self { spec: RemoteSshSpec::new(destination, remote_root), read_only: false }
    }

    pub fn with_ssh_bin(mut self, bin: impl Into<String>) -> Self {
        self.spec = self.spec.with_ssh_bin(bin);
        self
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.spec = self.spec.with_port(port);
        self
    }

    pub fn with_control_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.spec = self.spec.with_control_path(path);
        self
    }

    pub fn with_read_only(mut self, ro: bool) -> Self {
        self.read_only = ro;
        self
    }

    pub fn with_extra_option(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.spec = self.spec.with_extra_option(key, value);
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        self.spec.validate()
    }

    pub fn build_sh_command(&self, script: &str) -> Result<(String, Vec<String>), String> {
        self.spec.build_sh_command(None, script)
    }
}

fn parse_fs_rpc_outcome(outcome: CommandRunOutcome, timeout_secs: u64) -> Result<String, String> {
    match outcome {
        CommandRunOutcome::Exited { code: 0, stdout, .. } => {
            Ok(String::from_utf8_lossy(&stdout).into_owned())
        }
        CommandRunOutcome::Exited { code, stderr, stdout } => {
            let err = String::from_utf8_lossy(&stderr).trim().to_string();
            let detail = if !err.is_empty() {
                err
            } else {
                String::from_utf8_lossy(&stdout).trim().to_string()
            };
            Err(format!("remote fs helper failed (exit {code}): {detail}"))
        }
        CommandRunOutcome::TimedOut => {
            Err(format!("remote fs operation timed out after {timeout_secs}s"))
        }
        CommandRunOutcome::Cancelled => Err("remote fs operation cancelled".into()),
    }
}

fn apply_edit_in_memory(
    rel_path: &str,
    existing: &str,
    old_string: Option<&str>,
    new_string: &str,
    replace_all: bool,
) -> Result<(String, usize), String> {
    let old = old_string
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "replace mode requires non-empty old_string".to_string())?;
    let count = existing.matches(old).count();
    if count == 0 {
        return Err(format!("old_string not found in '{rel_path}'"));
    }
    if count > 1 && !replace_all {
        return Err(format!(
            "old_string matched {count} times in '{rel_path}'; set replace_all=true"
        ));
    }
    let updated = if replace_all {
        existing.replace(old, new_string)
    } else {
        existing.replacen(old, new_string, 1)
    };
    Ok((updated, if replace_all { count } else { 1 }))
}

fn script_cat_file(rel_path: &str) -> Result<String, String> {
    let q = posix_shell_quote(rel_path)?;
    Ok(format!("cat -- {q}"))
}

fn script_write_file(rel_path: &str, create_only: bool) -> Result<String, String> {
    let q = posix_shell_quote(rel_path)?;
    // Check both `-e` and `-L` so create_only refuses to clobber dangling symlinks too.
    let guard = if create_only {
        format!("if [ -e {q} ] || [ -L {q} ]; then echo 'file already exists' >&2; exit 1; fi; ")
    } else {
        String::new()
    };
    // Clean up `$tmp` on any write/rename failure so partial temp files are never leaked.
    Ok(format!(
        "{guard}dir=$(dirname -- {q}); mkdir -p -- \"$dir\" && tmp=\"$dir/.imp_tmp_$$\" && ((cat > \"$tmp\" && mv -- \"$tmp\" {q}) || {{ rm -f -- \"$tmp\"; exit 1; }})"
    ))
}

fn script_list_files(rel_base: &str) -> Result<String, String> {
    let q = posix_shell_quote(rel_base)?;
    Ok(format!("cd -- {q} && find . -type f"))
}

fn filter_glob_lines(raw_files: &str, pattern: &str, limit: usize) -> Result<String, String> {
    let matcher = Glob::new(pattern)
        .map_err(|e| format!("invalid glob '{pattern}': {e}"))?
        .compile_matcher();
    let mut hits: Vec<String> = raw_files
        .lines()
        .map(|l| l.strip_prefix("./").unwrap_or(l).trim())
        .filter(|l| !l.is_empty())
        .filter(|rel| {
            matcher.is_match(rel)
                || Path::new(rel)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| matcher.is_match(n))
        })
        .map(str::to_owned)
        .collect();
    hits.sort();
    hits.truncate(limit);
    Ok(hits.join("\n"))
}

fn script_grep(rel_base: &str, req: &GrepRequest) -> Result<String, String> {
    let q_base = posix_shell_quote(rel_base)?;
    let q_pat = posix_shell_quote(&req.pattern)?;
    let ci = if req.case_insensitive { " -i" } else { "" };
    // Fail immediately if `cd` fails (exit 2) so missing directories are never masked as 0 hits.
    Ok(format!(
        "cd -- {q_base} || exit 2; grep -rnE{ci} -- {q_pat} . ; st=$?; [ \"$st\" -eq 0 ] || [ \"$st\" -eq 1 ]"
    ))
}

fn filter_grep_lines(raw_hits: &str, glob_opt: Option<&str>, limit: usize) -> Result<String, String> {
    let matcher = match glob_opt {
        Some(g) => Some(
            Glob::new(g)
                .map_err(|e| format!("invalid glob '{g}': {e}"))?
                .compile_matcher(),
        ),
        None => None,
    };
    let mut hits: Vec<String> = raw_hits
        .lines()
        .map(|l| l.strip_prefix("./").unwrap_or(l))
        .filter(|l| !l.is_empty())
        .filter(|line| {
            let Some(m) = &matcher else { return true };
            let file = line.split(':').next().unwrap_or("");
            m.is_match(file)
                || Path::new(file)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| m.is_match(n))
        })
        .map(str::to_owned)
        .collect();
    hits.truncate(limit);
    Ok(hits.join("\n"))
}

/// Shared POSIX-`sh` remote FS runner avoiding duplicate `ReadOperations` implementations.
#[async_trait]
trait RemoteShFsRunner: Send + Sync {
    fn check_name(&self) -> &'static str;
    fn remote_root(&self) -> &str;
    fn is_read_only(&self) -> bool;
    fn validate_backend(&self) -> Result<(), String>;
    async fn exec_sh(
        &self,
        script: &str,
        stdin_bytes: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<String, String>;
}

async fn remote_read_file<R: RemoteShFsRunner>(r: &R, req: ReadFileRequest) -> Result<Output, String> {
    let rel = resolve_remote_rel_path(r.remote_root(), req.root_dir.as_deref(), &req.file_path)?;
    let script = script_cat_file(&rel)?;
    let raw = r.exec_sh(&script, None, DEFAULT_FS_OP_TIMEOUT_SECS).await?;
    Ok(format_text_content(&raw, req.offset, req.limit))
}

async fn remote_edit_file<R: RemoteShFsRunner>(r: &R, req: EditFileRequest) -> Result<String, String> {
    if r.is_read_only() {
        return Err(format!("{} is read_only; edit_file refused", r.check_name()));
    }
    let rel = resolve_remote_rel_path(r.remote_root(), req.root_dir.as_deref(), &req.file_path)?;
    let is_create = matches!(req.mode, Some(EditMode::Create))
        || (req.mode.is_none() && req.old_string.is_none());
    if is_create {
        let script = script_write_file(&rel, true)?;
        let _ = r
            .exec_sh(&script, Some(req.new_string.as_bytes()), DEFAULT_FS_OP_TIMEOUT_SECS)
            .await?;
        Ok(format!("Created {rel}"))
    } else {
        let read_script = script_cat_file(&rel)?;
        let existing = r.exec_sh(&read_script, None, DEFAULT_FS_OP_TIMEOUT_SECS).await?;
        let (updated, count) = apply_edit_in_memory(
            &rel,
            &existing,
            req.old_string.as_deref(),
            &req.new_string,
            req.replace_all,
        )?;
        let write_script = script_write_file(&rel, false)?;
        let _ = r
            .exec_sh(&write_script, Some(updated.as_bytes()), DEFAULT_FS_OP_TIMEOUT_SECS)
            .await?;
        Ok(format!("Updated {rel} ({count} replacement(s))"))
    }
}

async fn remote_glob<R: RemoteShFsRunner>(r: &R, req: GlobRequest) -> Result<String, String> {
    let raw_base = req.path.as_deref().unwrap_or(".");
    let rel_base = resolve_remote_rel_path(r.remote_root(), req.root_dir.as_deref(), raw_base)?;
    let script = script_list_files(&rel_base)?;
    let listing = r.exec_sh(&script, None, req.timeout_secs.max(1)).await?;
    filter_glob_lines(&listing, &req.pattern, req.limit)
}

async fn remote_grep<R: RemoteShFsRunner>(r: &R, req: GrepRequest) -> Result<String, String> {
    let raw_base = req.path.as_deref().unwrap_or(".");
    let rel_base = resolve_remote_rel_path(r.remote_root(), req.root_dir.as_deref(), raw_base)?;
    let script = script_grep(&rel_base, &req)?;
    let raw = r.exec_sh(&script, None, req.timeout_secs.max(1)).await?;
    filter_grep_lines(&raw, req.glob.as_deref(), req.limit)
}

fn remote_would_refuse<R: RemoteShFsRunner>(r: &R, call: &ToolCall) -> FsDryRunRefusal {
    let mut refusal = FsDryRunRefusal {
        refused: false,
        checks: vec![r.check_name().into()],
        reasons: Vec::new(),
        door: None,
    };
    if let Err(e) = r.validate_backend() {
        refusal.refused = true;
        refusal.reasons.push(e);
    }
    if r.is_read_only() && call.name == "edit_file" {
        refusal.refused = true;
        refusal
            .reasons
            .push(format!("{} is read_only; edit_file refused", r.check_name()));
    }
    if let Some(raw) = extract_call_target_path(call) {
        if let Err(e) = resolve_remote_rel_path(r.remote_root(), None, &raw) {
            refusal.refused = true;
            refusal.reasons.push(e);
        }
    }
    refusal
}

#[async_trait]
impl RemoteShFsRunner for ContainerBackend {
    fn check_name(&self) -> &'static str {
        "container_fs_backend"
    }
    fn remote_root(&self) -> &str {
        &self.workdir
    }
    fn is_read_only(&self) -> bool {
        self.read_only
    }
    fn validate_backend(&self) -> Result<(), String> {
        self.validate()
    }
    async fn exec_sh(
        &self,
        script: &str,
        stdin_bytes: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<String, String> {
        let (bin, args, env_keys) = self.build_sh_command(script)?;
        run_remote_fs_cmd(bin, args, &env_keys, stdin_bytes, timeout_secs, "container runtime").await
    }
}

#[async_trait]
impl RemoteShFsRunner for RemoteSshBackend {
    fn check_name(&self) -> &'static str {
        "remote_ssh_fs_backend"
    }
    fn remote_root(&self) -> &str {
        &self.spec.remote_root
    }
    fn is_read_only(&self) -> bool {
        self.read_only
    }
    fn validate_backend(&self) -> Result<(), String> {
        self.validate()
    }
    async fn exec_sh(
        &self,
        script: &str,
        stdin_bytes: Option<&[u8]>,
        timeout_secs: u64,
    ) -> Result<String, String> {
        let (bin, args) = self.build_sh_command(script)?;
        let auth = ["SSH_AUTH_SOCK".to_string()];
        run_remote_fs_cmd(bin, args, &auth, stdin_bytes, timeout_secs, "ssh binary").await
    }
}

#[async_trait]
impl ReadOperations for ContainerBackend {
    async fn read_file(&self, req: ReadFileRequest) -> Result<Output, String> {
        remote_read_file(self, req).await
    }
    async fn edit_file(&self, req: EditFileRequest) -> Result<String, String> {
        remote_edit_file(self, req).await
    }
    async fn glob(&self, req: GlobRequest) -> Result<String, String> {
        remote_glob(self, req).await
    }
    async fn grep(&self, req: GrepRequest) -> Result<String, String> {
        remote_grep(self, req).await
    }
    async fn would_refuse(&self, call: &ToolCall) -> FsDryRunRefusal {
        remote_would_refuse(self, call)
    }
}

#[async_trait]
impl ReadOperations for RemoteSshBackend {
    async fn read_file(&self, req: ReadFileRequest) -> Result<Output, String> {
        remote_read_file(self, req).await
    }
    async fn edit_file(&self, req: EditFileRequest) -> Result<String, String> {
        remote_edit_file(self, req).await
    }
    async fn glob(&self, req: GlobRequest) -> Result<String, String> {
        remote_glob(self, req).await
    }
    async fn grep(&self, req: GrepRequest) -> Result<String, String> {
        remote_grep(self, req).await
    }
    async fn would_refuse(&self, call: &ToolCall) -> FsDryRunRefusal {
        remote_would_refuse(self, call)
    }
}
