//! Pluggable async [`BashOperations`] backend interface and local default implementation.

use crate::dry_run::DryRunRefusal;
use crate::sandbox::SandboxConfig;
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
}

/// Default local `bash -c` backend backed by `core::process::run_command_pgid` and
/// [`crate::sandbox::wrap_command_in_sandbox_auto`].
#[derive(Debug, Clone, Default)]
pub struct LocalShellBackend;

#[async_trait]
impl BashOperations for LocalShellBackend {
    async fn exec(&self, req: BashExecRequest) -> Result<BashExecOutput, String> {
        let (exit_code, stdout, stderr) = crate::run_exec_request(&req, None).await?;
        Ok(BashExecOutput {
            exit_code,
            stdout,
            stderr,
        })
    }
}
