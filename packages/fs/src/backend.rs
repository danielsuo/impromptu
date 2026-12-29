//! Pluggable async [`ReadOperations`] backend interface and local default implementation.

use crate::dry_run::FsDryRunRefusal;
use crate::fs::{edit_file_sync, read_file_sync, walk_sync, EditArgs, EditMode, GlobArgs, GrepArgs, ReadArgs, SearchScopePolicy};
use async_trait::async_trait;
use impromptu_core::agent::ToolCall;
use impromptu_core::Output;
use std::path::PathBuf;

/// Normalized `read_file` request passed to [`ReadOperations`] after boundary validation.
#[derive(Debug, Clone)]
pub struct ReadFileRequest {
    pub file_path: String,
    pub resolved_path: PathBuf,
    pub offset: Option<u64>,
    pub limit: Option<u64>,
    pub root_dir: Option<PathBuf>,
    pub spill_dir: Option<PathBuf>,
}

/// Normalized `edit_file` request passed to [`ReadOperations`] after boundary validation.
#[derive(Debug, Clone)]
pub struct EditFileRequest {
    pub file_path: String,
    pub resolved_path: PathBuf,
    pub mode: Option<EditMode>,
    pub old_string: Option<String>,
    pub new_string: String,
    pub replace_all: bool,
    pub root_dir: Option<PathBuf>,
}

/// Normalized `glob` request passed to [`ReadOperations`] after boundary validation.
#[derive(Debug, Clone)]
pub struct GlobRequest {
    pub pattern: String,
    pub path: Option<String>,
    pub resolved_base: PathBuf,
    pub limit: usize,
    pub timeout_secs: u64,
    pub root_dir: Option<PathBuf>,
    pub search_scope: SearchScopePolicy,
    pub walk_policy: Option<crate::policy::SafeFs>,
}

/// Normalized `grep` request passed to [`ReadOperations`] after boundary validation.
#[derive(Debug, Clone)]
pub struct GrepRequest {
    pub pattern: String,
    pub path: Option<String>,
    pub resolved_base: PathBuf,
    pub glob: Option<String>,
    pub case_insensitive: bool,
    pub limit: usize,
    pub timeout_secs: u64,
    pub root_dir: Option<PathBuf>,
    pub search_scope: SearchScopePolicy,
    pub walk_policy: Option<crate::policy::SafeFs>,
}

/// Pluggable async filesystem operations backend for [`crate::Fs`] (`local`, container, or remote).
#[async_trait]
pub trait ReadOperations: Send + Sync {
    async fn read_file(&self, req: ReadFileRequest) -> Result<Output, String>;
    async fn edit_file(&self, req: EditFileRequest) -> Result<String, String>;
    async fn glob(&self, req: GlobRequest) -> Result<String, String>;
    async fn grep(&self, req: GrepRequest) -> Result<String, String>;

    /// Side-effect-free backend capability/policy pre-check invoked during `would_refuse`.
    async fn would_refuse(&self, _call: &ToolCall) -> FsDryRunRefusal {
        FsDryRunRefusal::default()
    }
}

/// Default local filesystem backend using `std::fs`, `ignore::WalkBuilder`, and `grep_searcher`.
#[derive(Debug, Clone, Default)]
pub struct LocalFsBackend;

#[async_trait]
impl ReadOperations for LocalFsBackend {
    async fn read_file(&self, req: ReadFileRequest) -> Result<Output, String> {
        crate::fs::run_blocking(move || {
            read_file_sync(
                req.root_dir.as_deref(),
                req.spill_dir.as_deref(),
                ReadArgs {
                    file_path: req.file_path,
                    offset: req.offset,
                    limit: req.limit,
                },
            )
        })
        .await
    }

    async fn edit_file(&self, req: EditFileRequest) -> Result<String, String> {
        crate::fs::run_blocking(move || {
            edit_file_sync(
                req.root_dir.as_deref(),
                EditArgs {
                    file_path: req.file_path,
                    mode: req.mode,
                    old_string: req.old_string,
                    new_string: req.new_string,
                    replace_all: req.replace_all,
                },
            )
        })
        .await
    }

    async fn glob(&self, req: GlobRequest) -> Result<String, String> {
        crate::fs::run_blocking(move || {
            walk_sync(
                req.root_dir.as_deref(),
                req.walk_policy.as_ref(),
                req.path,
                req.limit,
                req.timeout_secs,
                crate::fs::WalkMode::Glob(GlobArgs {
                    pattern: req.pattern,
                    path: None,
                    limit: Some(req.limit),
                }),
            )
        })
        .await
    }

    async fn grep(&self, req: GrepRequest) -> Result<String, String> {
        crate::fs::run_blocking(move || {
            walk_sync(
                req.root_dir.as_deref(),
                req.walk_policy.as_ref(),
                req.path,
                req.limit,
                req.timeout_secs,
                crate::fs::WalkMode::Grep(GrepArgs {
                    pattern: req.pattern,
                    path: None,
                    glob: req.glob,
                    case_insensitive: req.case_insensitive,
                    limit: Some(req.limit),
                }),
            )
        })
        .await
    }
}
