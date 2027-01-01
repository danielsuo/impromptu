//! Concrete container (`docker` / `podman` / OCI runtime) and remote SSH [`BashOperations`]
//! backends built atop crate-local `run_command_pgid`.
//!
//! Security invariants:
//! - Deterministic POSIX single-quote escaping (`posix_shell_quote`) immune to `$()`, backticks,
//!   semicolons, pipes, globs, quotes, and newlines (rejects NUL bytes).
//! - Strict leading-`-`, control-character, and `..` path-traversal rejection on runtime binary,
//!   container ID / image, SSH destination, and remote workspace roots.
//! - Zero secrets in `argv`: container env passthrough passes `-e KEY` (name only, reading from
//!   parent env); SSH enforces `-T -o BatchMode=yes --` and rejects credential/password options.

use crate::backend::{BashExecOutput, BashExecRequest, BashOperations};
use crate::dry_run::DryRunRefusal;
use async_trait::async_trait;
use crate::local_io::{run_command_pgid, scrub_std_child_env, CommandRunOutcome};
pub use impromptu_core::tool::{
    posix_shell_quote, validate_posix_root, ContainerBackend, ContainerTarget, RemoteSshSpec,
};
use impromptu_core::tool::{has_ctl_bytes, join_remote_subpath};
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::Duration;

fn resolve_remote_cwd(
    remote_root: &str,
    local_mount_root: Option<&Path>,
    req_cwd: Option<&Path>,
) -> Result<String, String> {
    let root = validate_posix_root("workspace root", remote_root)?;
    let Some(cwd) = req_cwd else {
        return Ok(root);
    };
    let raw = cwd.to_string_lossy();
    if has_ctl_bytes(&raw) {
        return Err("cwd must not contain control characters".into());
    }
    if cwd.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("cwd '{}' must not contain '..' traversal", cwd.display()));
    }
    if let Some(host_root) = local_mount_root {
        if let Ok(rel) = cwd.strip_prefix(host_root) {
            return join_remote_subpath(&root, rel);
        }
    }
    if raw == root || raw.starts_with(&format!("{root}/")) {
        return validate_posix_root("cwd", &raw);
    }
    // When Shell has a local host `root_dir` distinct from `remote_root` (e.g. a remote
    // workspace path that does not exist on the local host), anchor safely at `remote_root`.
    if cwd.is_absolute() {
        Ok(root)
    } else {
        join_remote_subpath(&root, cwd)
    }
}

fn outcome_to_exec_output(outcome: CommandRunOutcome, timeout_secs: u64) -> Result<BashExecOutput, String> {
    match outcome {
        CommandRunOutcome::Exited { code, stdout, stderr } => Ok(BashExecOutput {
            exit_code: code,
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
        }),
        CommandRunOutcome::TimedOut => {
            Err(format!("remote command timed out after {timeout_secs}s"))
        }
        CommandRunOutcome::Cancelled => Err("remote command cancelled".into()),
    }
}

async fn run_remote_shell_cmd(
    bin: String,
    args: Vec<String>,
    env_passthrough: &[String],
    req: &BashExecRequest,
    label: &str,
) -> Result<BashExecOutput, String> {
    let mut cmd = Command::new(&bin);
    cmd.args(&args);
    scrub_std_child_env(&mut cmd, env_passthrough);
    let timeout = req.timeout_secs.max(1);
    let outcome = run_command_pgid(
        cmd,
        None,
        Duration::from_secs(timeout),
        req.cancel.as_ref(),
    )
    .await
    .map_err(|e| format!("failed to spawn {label} '{bin}': {e}"))?;
    outcome_to_exec_output(outcome, timeout)
}

fn remote_would_refuse(
    check_name: &str,
    validation: Result<(), String>,
    command: &str,
) -> DryRunRefusal {
    let mut refusal = DryRunRefusal {
        refused: false,
        checks: vec![check_name.into()],
        reasons: Vec::new(),
        door: None,
    };
    if let Err(e) = validation {
        refusal.refused = true;
        refusal.reasons.push(e);
    }
    if command.as_bytes().contains(&0) {
        refusal.refused = true;
        refusal.reasons.push("shell command must not contain NUL bytes".into());
    }
    refusal
}

/// Extension trait adapting [`ContainerBackend`] to [`BashExecRequest`].
pub trait ContainerBashExt {
    fn build_command(&self, req: &BashExecRequest) -> Result<(String, Vec<String>, Vec<String>), String>;
}

impl ContainerBashExt for ContainerBackend {
    fn build_command(&self, req: &BashExecRequest) -> Result<(String, Vec<String>, Vec<String>), String> {
        let host_mount = match &self.target {
            ContainerTarget::Run { mount_host_dir, .. } => mount_host_dir.as_deref(),
            ContainerTarget::Exec { .. } => None,
        };
        let eff_cwd = resolve_remote_cwd(&self.workdir, host_mount, req.cwd.as_deref())?;
        self.build_sh_command_with_overrides(
            Some(&eff_cwd),
            &req.env_passthrough,
            req.sandbox.network_namespace,
            req.sandbox.max_memory_bytes,
            &req.command,
        )
    }
}

#[async_trait]
impl BashOperations for ContainerBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        crate::sandbox::reject_unsupported_os_sandbox(
            req.sandbox_profile.as_ref(),
            "container_backend",
        )?;
        let (bin, args, env_keys) = self.build_command(&req)?;
        run_remote_shell_cmd(bin, args, &env_keys, &req, "container runtime").await
    }

    async fn would_refuse(&self, command: &str) -> DryRunRefusal {
        remote_would_refuse("container_backend", self.validate(), command)
    }

    fn applies_network_namespace(&self, sandbox: &crate::sandbox::SandboxConfig) -> bool {
        matches!(self.target, ContainerTarget::Run { .. }) && sandbox.network_namespace
    }
}

/// Remote SSH [`BashOperations`] backend (`ssh -T -o BatchMode=yes ... -- <dest> <cmd>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteSshBackend {
    #[serde(flatten)]
    pub spec: RemoteSshSpec,
}

impl RemoteSshBackend {
    pub fn new(destination: impl Into<String>, remote_root: impl Into<String>) -> Self {
        Self { spec: RemoteSshSpec::new(destination, remote_root) }
    }

    pub fn with_ssh_bin(mut self, bin: impl Into<String>) -> Self {
        self.spec.ssh_bin = bin.into();
        self
    }

    pub fn with_port(mut self, port: u16) -> Self {
        self.spec.port = Some(port);
        self
    }

    pub fn with_control_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.spec.control_path = Some(path.into());
        self
    }

    pub fn with_extra_option(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.spec.extra_options.push((key.into(), value.into()));
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        self.spec.validate()
    }

    /// Builds exact `(program, argv)` enforcing `-T -o BatchMode=yes ... -- <dest> <remote_cmd>`.
    pub fn build_command(&self, req: &BashExecRequest) -> Result<(String, Vec<String>), String> {
        let eff_cwd = resolve_remote_cwd(&self.spec.remote_root, None, req.cwd.as_deref())?;
        self.spec.build_sh_command(Some(&eff_cwd), &req.command)
    }
}

#[async_trait]
impl BashOperations for RemoteSshBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        crate::sandbox::reject_unsupported_os_sandbox(
            req.sandbox_profile.as_ref(),
            "remote_ssh_backend",
        )?;
        let (bin, args) = self.build_command(&req)?;
        let auth = ["SSH_AUTH_SOCK".to_string()];
        run_remote_shell_cmd(bin, args, &auth, &req, "ssh binary").await
    }

    async fn would_refuse(&self, command: &str) -> DryRunRefusal {
        remote_would_refuse("remote_ssh_backend", self.validate(), command)
    }

    fn applies_network_namespace(&self, _sandbox: &crate::sandbox::SandboxConfig) -> bool {
        false
    }
}
