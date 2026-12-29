//! Path-jailed filesystem tools (`read_file`, `edit_file`, `glob`, `grep`) and general
//! `notify`-backed file watching & hot-reload (`fs_watch`, `fs_unwatch`, `fs_list_watches`).

#![forbid(unsafe_code)]

pub mod attachments;
pub mod backend;
pub mod contract;
pub mod dry_run;
mod fs;
mod host_io;
pub mod policy;
pub mod remote;
mod runtime;
pub mod watcher;

use impromptu_core::agent::ToolCall;
pub(crate) use impromptu_core::lock_or_recover;
use impromptu_core::pkg::runtime::{timeout_secs, DEFAULT_TIMEOUT_SECS};
use impromptu_core::tool::ContextToolExt;
use impromptu_core::{Func, Input};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use backend::{
    EditFileRequest, GlobRequest, GrepRequest, LocalFsBackend, ReadFileRequest, ReadOperations,
};
pub use contract::{
    fs_host_methods, fs_plugin_methods, methods, EditArgs, GlobArgs, GrepArgs, ListWatchesArgs,
    ListWatchesResult, ReadArgs, UnwatchArgs, UnwatchResult, WatchArgs, WatchResult,
    EVENT_FS_CHANGED, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION, TABLE_WATCHED_PATHS,
    TOOL_EDIT_FILE, TOOL_FS_LIST_WATCHES, TOOL_FS_UNWATCH, TOOL_FS_WATCH, TOOL_GLOB, TOOL_GREP,
    TOOL_READ_FILE,
};
pub use policy::{FsPathGuard, SafeFs, SAFE_FS_NAME, STATE_FS_READ_SET};
pub use remote::{
    posix_shell_quote, resolve_remote_rel_path, validate_posix_root, ContainerBackend,
    ContainerTarget, RemoteSshBackend,
};
pub use dry_run::{
    fs_tool_door, would_refuse_fs_tool, would_refuse_fs_tool_call, FsDryRunRefusal,
};
pub use fs::{
    default_spill_dir, edit_file_tool_in, inline_data_from_bytes, read_file_tool_in,
    read_file_tool_with_spill, register_spill_path, sniff_media_mime, EditMode, FsSpillSink,
    SearchScopePolicy, MAX_TOOL_OUTPUT_BYTES,
};
pub use runtime::{
    attach_watcher_peer, builtin_plugin_spec, find_fs_bin, plugin_builder, run_plugin_io_with_env,
    run_stdio_plugin, run_stdio_plugin_with_io,
};
pub use watcher::{FsChangeBatch, FsWatchConfig, FsWatcherManager, WatchEntry};

pub(crate) fn ctx_timeout(inp: &Input) -> u64 {
    inp.ctx
        .as_ref()
        .map(|c| timeout_secs(&c.trusted()))
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

#[derive(Clone, Default)]
pub struct Fs {
    pub root_dir: Option<PathBuf>,
    pub search_scope: SearchScopePolicy,
    pub spill_dir: Option<PathBuf>,
    pub backend: Option<Arc<dyn ReadOperations>>,
    pub include_watcher: bool,
}

impl std::fmt::Debug for Fs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fs")
            .field("root_dir", &self.root_dir)
            .field("search_scope", &self.search_scope)
            .field("spill_dir", &self.spill_dir)
            .field("custom_backend", &self.backend.is_some())
            .finish()
    }
}

impl Fs {
    pub fn in_dir(root: impl Into<PathBuf>) -> Self {
        Self { root_dir: Some(root.into()), ..Self::default() }
    }

    pub fn with_blocked_search_roots(mut self, roots: Vec<String>) -> Self {
        self.search_scope.blocked_roots = roots;
        self
    }

    pub fn with_blocked_search_markers(mut self, markers: Vec<String>) -> Self {
        self.search_scope.blocked_markers = markers;
        self
    }

    pub fn with_max_top_level_subdirs(mut self, max: usize) -> Self {
        self.search_scope.max_top_level_subdirs = max;
        self
    }

    pub fn with_spill_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.spill_dir = Some(dir.into());
        self
    }

    pub fn with_backend(mut self, backend: Arc<dyn ReadOperations>) -> Self {
        self.backend = Some(backend);
        self
    }

    pub fn with_watcher(mut self, include: bool) -> Self {
        self.include_watcher = include;
        self
    }

    pub fn would_refuse(&self, call: &ToolCall) -> FsDryRunRefusal {
        would_refuse_fs_tool(self, call)
    }

    pub async fn would_refuse_async(&self, call: &ToolCall) -> FsDryRunRefusal {
        let mut refusal = self.would_refuse(call);
        if let Some(backend) = &self.backend {
            refusal.merge_from(backend.would_refuse(call).await);
        }
        refusal
    }

    pub fn to_env(&self) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        if let Some(root) = &self.root_dir {
            env.insert("IMP_FS_ROOT".into(), root.to_string_lossy().into_owned());
        }
        if let Some(spill) = &self.spill_dir {
            env.insert("IMP_FS_SPILL_DIR".into(), spill.to_string_lossy().into_owned());
        }
        if !self.search_scope.blocked_roots.is_empty() {
            env.insert(
                "IMP_FS_BLOCKED_ROOTS".into(),
                serde_json::to_string(&self.search_scope.blocked_roots).unwrap_or_default(),
            );
        }
        if !self.search_scope.blocked_markers.is_empty() {
            env.insert(
                "IMP_FS_BLOCKED_MARKERS".into(),
                serde_json::to_string(&self.search_scope.blocked_markers).unwrap_or_default(),
            );
        }
        env.insert(
            "IMP_FS_MAX_TOP_LEVEL_SUBDIRS".into(),
            self.search_scope.max_top_level_subdirs.to_string(),
        );
        env
    }

    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        use crate::host_io::env_or_process;
        let mut cfg = Self::default();
        if let Some(r) = env_or_process(env, "IMP_FS_ROOT") {
            let t = r.trim();
            if !t.is_empty() {
                cfg.root_dir = Some(PathBuf::from(t));
            }
        }
        if let Some(d) = env_or_process(env, "IMP_FS_SPILL_DIR") {
            let t = d.trim();
            if !t.is_empty() {
                cfg.spill_dir = Some(PathBuf::from(t));
            }
        }
        if let Some(raw) = env_or_process(env, "IMP_FS_BLOCKED_ROOTS") {
            if let Ok(v) = serde_json::from_str::<Vec<String>>(&raw) {
                cfg.search_scope.blocked_roots = v;
            }
        }
        if let Some(raw) = env_or_process(env, "IMP_FS_BLOCKED_MARKERS") {
            if let Ok(v) = serde_json::from_str::<Vec<String>>(&raw) {
                cfg.search_scope.blocked_markers = v;
            }
        }
        if let Some(raw) = env_or_process(env, "IMP_FS_MAX_TOP_LEVEL_SUBDIRS") {
            if let Ok(v) = raw.trim().parse::<usize>() {
                cfg.search_scope.max_top_level_subdirs = v;
            }
        }
        cfg
    }

    pub fn tools(&self) -> Vec<Func> {
        self.tools_with_walk_policy(None)
    }

    pub(crate) fn tools_with_walk_policy(&self, walk_policy: Option<SafeFs>) -> Vec<Func> {
        let [g, gr] = fs::search_tools(self.clone(), walk_policy);
        let mut out = vec![
            fs::read_file_tool_with_backend(
                self.root_dir.clone(),
                self.spill_dir.clone(),
                self.backend.clone(),
            ),
            fs::edit_file_tool_with_backend(self.root_dir.clone(), self.backend.clone()),
            g,
            gr,
        ];
        if self.include_watcher {
            out.extend(watcher::watcher_tools(self.watcher()));
        }
        out
    }

    pub fn register(&self, ctx: &mut impromptu_core::Context) {
        use impromptu_core::tool::FuncToolExt as _;
        for f in self.tools() {
            ctx.funcs
                .retain(|existing| !existing.is_tool() || existing.name != f.name);
            ctx.tool(f);
        }
    }

    pub fn watcher(&self) -> FsWatcherManager {
        self.watcher_with_debounce(Duration::from_millis(120))
    }

    pub fn watcher_with_debounce(&self, debounce: Duration) -> FsWatcherManager {
        FsWatcherManager::new(self.root_dir.clone(), debounce)
            .expect("notify RecommendedWatcher initialization should succeed")
    }
}

impl impromptu_core::Plugin for Fs {
    fn name(&self) -> &str {
        contract::PLUGIN_NAME
    }

    fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
        use impromptu_core::{EntityScope, PluginContractMeta};
        use impromptu_core::contracts::ContextContractExt;
        ctx.declare_plugin_contract(
            PluginContractMeta::new(contract::PLUGIN_NAME, EntityScope::Agent)
                .kind(impromptu_core::contracts::PluginGroupKind::Capability)
                .binary("impromptu-fs")
                .lifecycle_emits(&["fs.changed"]),
        );
        Fs::register(self, ctx);
        Ok(())
    }
}
