//! Pluggable async [`BashOperations`] backend interface and local default implementation.

use crate::dry_run::DryRunRefusal;
use crate::sandbox::{SandboxBackend, SandboxConfig, SandboxProfile};
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio_util::sync::CancellationToken;

/// Normalized execution request passed from [`crate::Shell`] to [`BashOperations`].
#[derive(Debug, Clone)]
pub struct BashExecRequest {
    pub command: String,
    pub timeout_secs: u64,
    pub cwd: Option<PathBuf>,
    pub env_passthrough: Vec<String>,
    pub sandbox: SandboxConfig,
    /// Optional kernel-enforced OS sandbox profile (`ReadOnly` / `WriteScoped` /
    /// `Unsandboxed`) applied via `impromptu_permissions::sandbox`.
    pub sandbox_profile: Option<SandboxProfile>,
    pub cancel: Option<CancellationToken>,
}

impl Default for BashExecRequest {
    fn default() -> Self {
        Self {
            command: String::new(),
            timeout_secs: 0,
            cwd: None,
            env_passthrough: Vec::new(),
            sandbox: SandboxConfig::unconfined(),
            sandbox_profile: None,
            cancel: None,
        }
    }
}

/// Raw subprocess/remote execution outcome before bounded head+tail formatting & spillover.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct BashExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Pluggable async shell execution backend for [`crate::Shell`] (`local`, container, or SSH).
#[async_trait]
pub trait BashOperations: Send + Sync {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String>;

    /// Side-effect-free backend capability/policy pre-check invoked during `would_refuse`.
    async fn would_refuse(&self, _command: &str) -> DryRunRefusal {
        DryRunRefusal::default()
    }

    /// Returns `true` when this backend actually enforces `sandbox.network_namespace` isolation
    /// for an invocation (used to avoid false `[safe_shell:network_blocked]` hints on fallback).
    fn applies_network_namespace(&self, sandbox: &SandboxConfig) -> bool {
        crate::sandbox::network_namespace_active(
            sandbox,
            crate::sandbox::cached_sandbox_capabilities(),
        )
    }

    /// Returns `true` when this backend enforces restricted kernel OS
    /// [`SandboxProfile`] values (`ReadOnly` / `WriteScoped`). Defaults to
    /// `false` so custom/remote backends fail closed instead of running
    /// unsandboxed.
    fn supports_os_sandbox_profile(&self) -> bool {
        false
    }
}

/// Default local `bash -c` backend backed by `core::process::run_command_pgid`,
/// [`crate::sandbox::wrap_command_in_sandbox_auto`], and
/// `impromptu_permissions::sandbox::wrap_shell_command`.
#[derive(Debug, Clone, Default)]
pub struct LocalShellBackend {
    sandbox_backend: Option<SandboxBackend>,
}

impl LocalShellBackend {
    /// Pins a specific [`SandboxBackend`] (without fallback) for restricted
    /// [`SandboxProfile`] executions (for example a pre-probed backend or
    /// [`SandboxBackend::Unavailable`] in fail-closed tests).
    pub fn with_sandbox_backend(backend: SandboxBackend) -> Self {
        Self {
            sandbox_backend: Some(backend),
        }
    }
}

#[async_trait]
impl BashOperations for LocalShellBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        let (exit_code, stdout, stderr) =
            crate::run_exec_request(&req, None, self.sandbox_backend.as_ref()).await?;
        Ok(BashExecOutput {
            exit_code,
            stdout,
            stderr,
        })
    }

    fn supports_os_sandbox_profile(&self) -> bool {
        true
    }
}
