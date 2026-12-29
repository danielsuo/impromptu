//! Standalone, non-prescriptive workspace lifecycle plugin (`Workspace`) exposing
//! `workspace_{create,list,diff,sync,merge,gc}` over pluggable [`WorkspaceBackend`] implementations
//! ([`GitWorktree`], [`TempDir`], plus external backends via [`Workspace::with_backend`]).

pub mod backend;
pub mod git_worktree;
pub mod isolation;
mod local_io;
pub mod registry;
pub mod tempdir;

pub use backend::{
    allocate_workspace_id, now_epoch_ms, resolve_input_cwd, truncate_utf8, validate_branch_name,
    validate_rel_path, validate_rev_spec, validate_workspace_id, MergeStrategy, RuntimeCwd,
    WorkspaceBackend, WorkspaceConfig, WorkspaceCreateReq, WorkspaceDiff, WorkspaceDiffReq,
    WorkspaceError, WorkspaceGcReq, WorkspaceGcResult, WorkspaceInfo, WorkspaceIntegrateResult,
    WorkspaceListReq, WorkspaceMergeReq, WorkspaceSyncReq, DEFAULT_COMMAND_TIMEOUT_MS,
    DEFAULT_DIFF_MAX_BYTES, DEFAULT_MAX_COPY_BYTES, MAX_WORKSPACE_ID_LEN,
};
pub use git_worktree::{GitWorktree, BACKEND_GIT_WORKTREE};
pub use isolation::{
    LocalOwnerReceiptStore, OwnerExecutionReceipt, WorkspaceIsolationScope, META_WORKSPACE_SCOPE,
};
pub use registry::WorkspaceRegistry;
pub use tempdir::{TempDir, BACKEND_TEMPDIR};

use git_worktree::integrated_head_meta_key;
use impromptu_core::{
    annotate_contract, lock_or_recover, CancellationToken, Context, Event, Func, Input, Output,
    Plugin, StateFn,
};
use crate::local_io::{
    find_builtin_plugin_bin, find_builtin_plugin_dir, policy_for_plugin, try_load_config_section,
};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    plugin_spec_from_manifest,
    ConfigReloadResult,
    GroupConfigEntry,
    PluginBuilder,
    PluginManifest,
    PluginPeerSlot,
    PluginSpec,
    ToolCallEnvelope,
    ToolCallResult,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "workspace";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const GROUP_WORKSPACE: &str = "workspace";

pub const TOOL_WORKSPACE_CREATE: &str = "workspace_create";
pub const TOOL_WORKSPACE_LIST: &str = "workspace_list";
pub const TOOL_WORKSPACE_DIFF: &str = "workspace_diff";
pub const TOOL_WORKSPACE_SYNC: &str = "workspace_sync";
pub const TOOL_WORKSPACE_MERGE: &str = "workspace_merge";
pub const TOOL_WORKSPACE_GC: &str = "workspace_gc";

pub const ALL_WORKSPACE_TOOLS: &[&str; 6] = &[
    TOOL_WORKSPACE_CREATE,
    TOOL_WORKSPACE_LIST,
    TOOL_WORKSPACE_DIFF,
    TOOL_WORKSPACE_SYNC,
    TOOL_WORKSPACE_MERGE,
    TOOL_WORKSPACE_GC,
];

const PLUGIN_TOML_STR: &str = include_str!("../plugin.toml");

/// Standalone, non-prescriptive workspace plugin (`impl core::Plugin`).
///
/// Registers only the six `workspace_*` tools — zero `EmitRouter` schemes and zero automatic
/// `spawn.*` / `turn.*` isolation or merge hooks — so agents decide explicitly when to inherit a
/// working directory, create or fork a workspace, sync/merge, or garbage-collect.
#[derive(Clone)]
pub struct Workspace {
    pub cfg: WorkspaceConfig,
    backends: Vec<Arc<dyn WorkspaceBackend>>,
    registry: Arc<WorkspaceRegistry>,
    default_cwd: Arc<Mutex<Option<PathBuf>>>,
}

impl std::fmt::Debug for Workspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.backends.iter().map(|b| b.name()).collect();
        f.debug_struct("Workspace").field("cfg", &self.cfg).field("backends", &names).finish()
    }
}

impl Default for Workspace {
    fn default() -> Self {
        Self::new(WorkspaceConfig::default())
    }
}

impl Workspace {
    pub fn new(cfg: WorkspaceConfig) -> Self {
        let timeout = cfg.command_timeout();
        let max_copy = cfg.max_copy_bytes;
        let registry = Arc::new(WorkspaceRegistry::new(cfg.root_dir.clone()));
        let backends: Vec<Arc<dyn WorkspaceBackend>> =
            vec![Arc::new(GitWorktree::new(timeout, max_copy)), Arc::new(TempDir::new(max_copy))];
        Self { cfg, backends, registry, default_cwd: Arc::new(Mutex::new(None)) }
    }

    /// Loads `[workspace]` from a TOML/JSON5 config file if provided, failing closed on syntax or
    /// unknown-field errors.
    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let (_, cfg, _) = resolve_group_section::<WorkspaceConfig>(
            GROUP_WORKSPACE,
            cfg_path,
            &BTreeMap::new(),
            true,
        )?;
        Ok(Self::new(cfg))
    }

    /// Prepends an external [`WorkspaceBackend`] ahead of `[GitWorktree, TempDir]` in probe order
    /// (replacing any existing backend with the same [`WorkspaceBackend::name`]).
    pub fn with_backend(mut self, backend: Arc<dyn WorkspaceBackend>) -> Self {
        let name = backend.name().to_string();
        self.backends.retain(|b| b.name() != name);
        self.backends.insert(0, backend);
        self
    }

    /// Sets a fallback working directory used when neither `req.source_cwd` nor per-context
    /// [`RuntimeCwd`] is present (without touching process-global `current_dir`).
    pub fn with_default_cwd(self, cwd: impl Into<PathBuf>) -> Self {
        self.set_default_cwd(Some(cwd.into()));
        self
    }

    pub fn set_default_cwd(&self, cwd: Option<PathBuf>) {
        *lock_or_recover(&self.default_cwd) = cwd;
    }

    pub fn default_cwd(&self) -> Option<PathBuf> {
        lock_or_recover(&self.default_cwd).clone()
    }

    pub fn backend_names(&self) -> Vec<&str> {
        self.backends.iter().map(|b| b.name()).collect()
    }

    pub fn registry(&self) -> &Arc<WorkspaceRegistry> {
        &self.registry
    }

    fn backend_by_name(&self, name: &str) -> Result<Arc<dyn WorkspaceBackend>, WorkspaceError> {
        self.backends
            .iter()
            .find(|b| b.name() == name)
            .cloned()
            .ok_or_else(|| WorkspaceError::UnknownBackend(name.to_string()))
    }

    async fn select_backend(
        &self,
        requested: Option<&str>,
        source_cwd: &Path,
    ) -> Result<Arc<dyn WorkspaceBackend>, WorkspaceError> {
        if let Some(name) = requested {
            return self.backend_by_name(name);
        }
        for backend in &self.backends {
            if backend.probe(source_cwd).await {
                return Ok(backend.clone());
            }
        }
        Err(WorkspaceError::UnknownBackend(format!(
            "no registered backend matched '{}'",
            source_cwd.display()
        )))
    }

    pub async fn create(
        &self,
        mut req: WorkspaceCreateReq,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        let source_cwd = match req.source_cwd.clone() {
            Some(p) => {
                if p.as_os_str().is_empty() || p.to_string_lossy().starts_with('-') {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid source_cwd '{}'",
                        p.display()
                    )));
                }
                p
            }
            None => match self.default_cwd() {
                Some(d) => d,
                None => std::env::current_dir().map_err(|e| {
                    WorkspaceError::InvalidInput(format!(
                        "cannot resolve current working directory: {e}"
                    ))
                })?,
            },
        };
        let id = allocate_workspace_id(req.name.as_deref(), |cand| self.registry.contains(cand))?;
        req.name = Some(id);
        req.source_cwd = Some(source_cwd.clone());
        let backend = self.select_backend(req.backend.as_deref(), &source_cwd).await?;
        self.registry.ensure_private_root()?;
        let info = backend.create(self.registry.root_dir(), &req).await?;
        if let Err(err) = self.registry.save(&info) {
            let _ = backend.remove(&info, true).await;
            return Err(err);
        }
        Ok(info)
    }

    /// Creates a workspace strictly inside `scope`, verifying `source_cwd` containment for shared
    /// runners and [`OwnerExecutionReceipt`] authorization for personal runners on remote tasks.
    pub async fn create_scoped(
        &self,
        mut req: WorkspaceCreateReq,
        scope: &WorkspaceIsolationScope,
        signing_key: Option<&[u8]>,
        now_ms: i64,
    ) -> Result<WorkspaceInfo, WorkspaceError> {
        let source_cwd = match req.source_cwd.clone() {
            Some(p) => {
                if p.as_os_str().is_empty() || p.to_string_lossy().starts_with('-') {
                    return Err(WorkspaceError::InvalidInput(format!(
                        "invalid source_cwd '{}'",
                        p.display()
                    )));
                }
                p
            }
            None => match self.default_cwd() {
                Some(d) => d,
                None => std::env::current_dir().map_err(|e| {
                    WorkspaceError::InvalidInput(format!(
                        "cannot resolve current working directory: {e}"
                    ))
                })?,
            },
        };
        scope.authorize_create(&source_cwd, signing_key, now_ms)?;
        let id = allocate_workspace_id(req.name.as_deref(), |cand| self.registry.contains(cand))?;
        req.name = Some(id);
        req.source_cwd = Some(source_cwd.clone());
        let backend = self.select_backend(req.backend.as_deref(), &source_cwd).await?;
        self.registry.ensure_private_root()?;
        let mut info = backend.create(self.registry.root_dir(), &req).await?;
        scope.stamp_meta(&mut info.meta);
        if let Err(err) = self.registry.save(&info) {
            let _ = backend.remove(&info, true).await;
            return Err(err);
        }
        Ok(info)
    }

    pub async fn diff_scoped(
        &self,
        req: WorkspaceDiffReq,
        scope: &WorkspaceIsolationScope,
    ) -> Result<WorkspaceDiff, WorkspaceError> {
        let ws = self.registry.get(&req.id)?;
        scope.authorize_access(&ws)?;
        let backend = self.backend_by_name(&ws.backend)?;
        backend.diff(&ws, &req).await
    }

    pub async fn sync_scoped(
        &self,
        req: WorkspaceSyncReq,
        scope: &WorkspaceIsolationScope,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let ws = self.registry.get(&req.id)?;
        scope.authorize_access(&ws)?;
        self.sync(req).await
    }

    pub async fn merge_scoped(
        &self,
        req: WorkspaceMergeReq,
        scope: &WorkspaceIsolationScope,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let ws = self.registry.get(&req.id)?;
        scope.authorize_access(&ws)?;
        self.merge(req).await
    }

    pub async fn gc_scoped(
        &self,
        req: WorkspaceGcReq,
        scope: &WorkspaceIsolationScope,
    ) -> Result<WorkspaceGcResult, WorkspaceError> {
        let Some(ref id) = req.id else {
            return Err(WorkspaceError::InvalidInput(
                "gc_scoped requires an explicit workspace id".into(),
            ));
        };
        let ws = self.registry.get(id)?;
        scope.authorize_access(&ws)?;
        self.gc(req).await
    }

    pub async fn list(&self, req: WorkspaceListReq) -> Result<Vec<WorkspaceInfo>, WorkspaceError> {
        if let Some(ref name) = req.backend {
            let backend = self.backend_by_name(name)?;
            return backend.list(self.registry.root_dir(), &req).await;
        }
        let mut by_id: BTreeMap<String, WorkspaceInfo> = BTreeMap::new();
        for backend in &self.backends {
            for ws in backend.list(self.registry.root_dir(), &req).await? {
                by_id.entry(ws.id.clone()).or_insert(ws);
            }
        }
        let mut out: Vec<WorkspaceInfo> = by_id.into_values().collect();
        out.sort_by(|a, b| a.created_at_ms.cmp(&b.created_at_ms).then_with(|| a.id.cmp(&b.id)));
        Ok(out)
    }

    pub async fn diff(&self, req: WorkspaceDiffReq) -> Result<WorkspaceDiff, WorkspaceError> {
        let ws = self.registry.get(&req.id)?;
        let backend = self.backend_by_name(&ws.backend)?;
        backend.diff(&ws, &req).await
    }

    pub async fn sync(
        &self,
        req: WorkspaceSyncReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let mut ws = self.registry.get(&req.id)?;
        let backend = self.backend_by_name(&ws.backend)?;
        let result = backend.sync(&ws, &req).await?;
        if result.ok {
            if let Some(ref head) = result.head_rev {
                ws.head_rev = Some(head.clone());
            }
            if let Some(new_base) = backend.synced_base_rev(&ws, &req).await {
                ws.base_rev = Some(new_base);
            }
            if let Ok((dirty, _, _)) = backend.status(&ws).await {
                ws.dirty = dirty;
            }
            let _ = self.registry.save(&ws);
        }
        Ok(result)
    }

    pub async fn merge(
        &self,
        req: WorkspaceMergeReq,
    ) -> Result<WorkspaceIntegrateResult, WorkspaceError> {
        let mut ws = self.registry.get(&req.id)?;
        let backend = self.backend_by_name(&ws.backend)?;
        let result = backend.merge(&ws, &req).await?;
        if result.ok {
            // Refresh live workspace head/dirty state and mark the current head integrated so
            // subsequent `workspace_gc(force: false)` permits deleting a merged workspace (while
            // still refusing if new commits or edits land afterward).
            let refreshed = backend
                .list(
                    self.registry.root_dir(),
                    &WorkspaceListReq { backend: Some(ws.backend.clone()), source_cwd: None },
                )
                .await
                .ok()
                .and_then(|all| all.into_iter().find(|item| item.id == ws.id));
            if let Some(live) = refreshed {
                ws.head_rev = live.head_rev.or(ws.head_rev);
                ws.dirty = live.dirty;
            }
            if let Some(head) = ws.head_rev.clone() {
                if !ws.meta.is_object() {
                    ws.meta = json!({});
                }
                if let Some(obj) = ws.meta.as_object_mut() {
                    obj.insert(integrated_head_meta_key().to_string(), Value::String(head));
                }
            }
            let _ = self.registry.save(&ws);
        }
        Ok(result)
    }

    pub async fn gc(&self, req: WorkspaceGcReq) -> Result<WorkspaceGcResult, WorkspaceError> {
        if let Some(ref id) = req.id {
            let ws = self.registry.get(id)?;
            let backend = self.backend_by_name(&ws.backend)?;
            backend.remove(&ws, req.force).await?;
            let _ = self.registry.remove(&ws.id)?;
            return Ok(WorkspaceGcResult { removed: vec![ws.id], skipped_dirty: Vec::new() });
        }
        if !req.prune_clean {
            return Err(WorkspaceError::InvalidInput(
                "workspace_gc requires either `id` or `prune_clean: true`".into(),
            ));
        }
        let mut removed = Vec::new();
        let mut skipped_dirty = Vec::new();
        for ws in self.registry.list()? {
            let backend = self.backend_by_name(&ws.backend)?;
            match backend.remove(&ws, req.force).await {
                Ok(()) => {
                    let _ = self.registry.remove(&ws.id)?;
                    removed.push(ws.id);
                }
                Err(WorkspaceError::Dirty { id, .. }) => skipped_dirty.push(id),
                Err(err) => return Err(err),
            }
        }
        Ok(WorkspaceGcResult { removed, skipped_dirty })
    }

    /// Builds the six typed `workspace_*` tool [`Func`]s with explicit door classes and group tags.
    pub fn tools(&self) -> Vec<Func> {
        let ws_create = self.clone();
        let create_desc =
            "Create or fork an isolated workspace directory using the requested or auto-detected backend.";
        let create = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_CREATE,
                create_desc,
                move |mut req: WorkspaceCreateReq, inp: Input| {
                    let ws = ws_create.clone();
                    async move {
                        if req.source_cwd.is_none() {
                            let fallback = ws.default_cwd();
                            req.source_cwd = Some(
                                resolve_input_cwd(None, &inp, fallback.as_deref())
                                    .map_err(|e| e.to_string())?,
                            );
                        }
                        let info = ws.create(req).await.map_err(|e| e.to_string())?;
                        json_output(&info)
                    }
                },
            )
            .with_door(DoorClass::TwoWay),
            create_desc,
        );

        let ws_list = self.clone();
        let list_desc = "List managed workspaces and their live dirty/revision status.";
        let list = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_LIST,
                list_desc,
                move |req: WorkspaceListReq, _inp: Input| {
                    let ws = ws_list.clone();
                    async move {
                        let items = ws.list(req).await.map_err(|e| e.to_string())?;
                        json_output(&json!({ "workspaces": items }))
                    }
                },
            )
            .with_door(DoorClass::Read),
            list_desc,
        );

        let ws_diff = self.clone();
        let diff_desc = "Inspect changed files and bounded unified diff for a managed workspace.";
        let diff = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_DIFF,
                diff_desc,
                move |req: WorkspaceDiffReq, _inp: Input| {
                    let ws = ws_diff.clone();
                    async move {
                        let out = ws.diff(req).await.map_err(|e| e.to_string())?;
                        json_output(&out)
                    }
                },
            )
            .with_door(DoorClass::Read),
            diff_desc,
        );

        let ws_sync = self.clone();
        let sync_desc =
            "Sync or rebase a workspace onto a target or upstream revision (aborting cleanly on conflict).";
        let sync = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_SYNC,
                sync_desc,
                move |req: WorkspaceSyncReq, _inp: Input| {
                    let ws = ws_sync.clone();
                    async move {
                        let out = ws.sync(req).await.map_err(|e| e.to_string())?;
                        json_output(&out)
                    }
                },
            )
            .with_door(DoorClass::TwoWay),
            sync_desc,
        );

        let ws_merge = self.clone();
        let merge_desc =
            "Integrate changes from a workspace into a target branch or directory without deleting the workspace.";
        let merge = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_MERGE,
                merge_desc,
                move |req: WorkspaceMergeReq, _inp: Input| {
                    let ws = ws_merge.clone();
                    async move {
                        let out = ws.merge(req).await.map_err(|e| e.to_string())?;
                        json_output(&out)
                    }
                },
            )
            .with_door(DoorClass::TwoWay),
            merge_desc,
        );

        let ws_gc = self.clone();
        let gc_desc =
            "Delete a managed workspace or prune clean workspaces; refuses dirty or unmerged workspaces unless force is true.";
        let gc = workspace_tool_contract(
            Func::tool_typed(
                TOOL_WORKSPACE_GC,
                gc_desc,
                move |req: WorkspaceGcReq, _inp: Input| {
                    let ws = ws_gc.clone();
                    async move {
                        let out = ws.gc(req).await.map_err(|e| e.to_string())?;
                        json_output(&out)
                    }
                },
            )
            .with_door(DoorClass::OneWay),
            gc_desc,
        );

        vec![create, list, diff, sync, merge, gc]
    }

    /// Registers the six `workspace_*` tool handlers onto an existing [`PluginBuilder`] so
    /// standalone `impromptu-workspace` and downstream composite OOP binaries share a single
    /// registration implementation.
    pub fn serve_on_builder(self, builder: &mut PluginBuilder) {
        let funcs = self.tools();
        let placeholder = PluginBuilder::new(PLUGIN_NAME);
        let taken = std::mem::replace(builder, placeholder);
        let decls: Vec<_> = funcs.iter().map(|f| tool_decl_from_func(f, None)).collect();
        let map: Arc<BTreeMap<String, Func>> =
            Arc::new(funcs.into_iter().map(|f| (f.name.clone(), f)).collect());
        let slot = taken.slot().clone();
        *builder = taken.tool_decls_extend(decls).on_tool_call(move |env, cancel| {
            let map = Arc::clone(&map);
            let slot = slot.clone();
            async move {
                let func = map.get(&env.name).cloned();
                invoke_workspace_tool(func, env, slot, cancel).await
            }
        });
    }
}

impl Plugin for Workspace {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        for tool in self.tools() {
            ctx.tool(tool);
        }
        Ok(())
    }
}

fn workspace_tool_contract(func: Func, description: &str) -> Func {
    annotate_contract(func, description, &[], &[], &[], &[])
        .with_meta_field("group", json!(GROUP_WORKSPACE))
}

fn json_output<T: Serialize>(value: &T) -> Result<Output, String> {
    let text = serde_json::to_string(value).map_err(|e| e.to_string())?;
    Ok(Output::text(text))
}

/// Strips a top-level boolean `"enabled"` key from a JSON/TOML section object so strict
/// `#[serde(deny_unknown_fields)]` group configs deserialize identically across host `groups`
/// overrides and `[<group>]` config-file sections.
fn take_enabled_key(raw: &Value, context: &str) -> Result<(Option<bool>, Value), String> {
    let mut cleaned = raw.clone();
    let enabled = match cleaned.as_object_mut().and_then(|obj| obj.remove("enabled")) {
        None => None,
        Some(Value::Bool(b)) => Some(b),
        Some(other) => {
            return Err(format!("invalid {context}: `enabled` must be a boolean, got {other}"));
        }
    };
    Ok((enabled, cleaned))
}

/// Resolves a strict group config `T` from host `groups[group_name]` or `[<group_name>]` in
/// `cfg_path`, returning `(enabled, parsed_cfg, cleaned_source_value)`.
///
/// When `parse_when_disabled` is `false` and the group is disabled, returns `(false, T::default(),
/// Value::Null)` without failing on unused config files.
pub fn resolve_group_section<T: DeserializeOwned + Default>(
    group_name: &str,
    cfg_path: Option<&Path>,
    groups: &BTreeMap<String, GroupConfigEntry>,
    parse_when_disabled: bool,
) -> Result<(bool, T, Value), String> {
    let explicit_entry = groups.get(group_name);
    if let Some(entry) = explicit_entry {
        if !entry.enabled && !parse_when_disabled {
            return Ok((false, T::default(), Value::Null));
        }
        if !entry.config.is_null() {
            let ctx = format!("[{group_name}] group config");
            let (_, cleaned) = take_enabled_key(&entry.config, &ctx)?;
            let is_empty_obj = cleaned.as_object().is_some_and(serde_json::Map::is_empty);
            if !is_empty_obj {
                let cfg: T = serde_json::from_value(cleaned.clone())
                    .map_err(|e| format!("invalid {ctx}: {e}"))?;
                return Ok((entry.enabled, cfg, cleaned));
            }
        }
    }
    let Some(path) = cfg_path else {
        let enabled = explicit_entry.is_none_or(|e| e.enabled);
        return Ok((enabled, T::default(), Value::Null));
    };
    let raw_section = try_load_config_section::<Value>(path, group_name)?;
    if raw_section.is_null() {
        let enabled = explicit_entry.is_none_or(|e| e.enabled);
        return Ok((enabled, T::default(), Value::Null));
    }
    let ctx = format!("[{group_name}] in {}", path.display());
    let (file_enabled, cleaned) = take_enabled_key(&raw_section, &ctx)?;
    let enabled = match explicit_entry {
        Some(entry) => entry.enabled,
        None => file_enabled.unwrap_or(true),
    };
    if !enabled && !parse_when_disabled {
        return Ok((false, T::default(), Value::Null));
    }
    let cfg: T =
        serde_json::from_value(cleaned.clone()).map_err(|e| format!("invalid {ctx}: {e}"))?;
    Ok((enabled, cfg, cleaned))
}

/// Resolves a [`WorkspaceConfig`] from a group-config override or `[workspace]` in `cfg_path`,
/// defaulting `root_dir` to `<host_state_dir>/workspaces` whenever `root_dir` was not explicitly
/// configured (and short-circuiting cleanly when disabled).
pub fn resolve_workspace_config(
    cfg_path: Option<&Path>,
    host_state_dir: Option<&Path>,
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<(bool, WorkspaceConfig), String> {
    let (enabled, mut cfg, source) =
        resolve_group_section::<WorkspaceConfig>(GROUP_WORKSPACE, cfg_path, groups, false)?;
    if enabled && source.get("root_dir").is_none_or(Value::is_null) {
        if let Some(sd) = host_state_dir {
            cfg.root_dir = sd.join("workspaces");
        }
    }
    Ok((enabled, cfg))
}

struct OopState {
    enabled: bool,
    host_cwd: Option<PathBuf>,
    host_state_dir: Option<PathBuf>,
    cfg_path: Option<PathBuf>,
    tools: BTreeMap<String, Func>,
}

impl OopState {
    fn build(
        cfg_path: Option<PathBuf>,
        host_cwd: Option<PathBuf>,
        host_state_dir: Option<PathBuf>,
        groups: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<Self, String> {
        let (enabled, cfg) =
            resolve_workspace_config(cfg_path.as_deref(), host_state_dir.as_deref(), groups)?;
        let ws = Workspace::new(cfg);
        ws.set_default_cwd(host_cwd.clone());
        let tools = ws.tools().into_iter().map(|f| (f.name.clone(), f)).collect();
        Ok(Self { enabled, host_cwd, host_state_dir, cfg_path, tools })
    }
}

async fn invoke_workspace_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    slot: PluginPeerSlot,
    cancel: CancellationToken,
) -> Result<ToolCallResult, RpcError> {
    let Some(func) = func else {
        return Err(RpcError::new(
            RpcErrorCode::MethodNotFound,
            format!("{PLUGIN_NAME}: unknown tool '{}'", env.name),
        ));
    };
    let mut ctx = Context::default();
    ctx.cancel = cancel;
    if !env.trusted.is_empty() {
        ctx.set_trusted_map(Arc::new(env.trusted));
    }
    let inp = Input::new(env.name, Event::new("tool.call", env.args), env.turn)
        .with_ctx(Arc::new(ctx));
    let state_fn: StateFn = Arc::new(move |key: String| {
        let slot = slot.clone();
        Box::pin(async move { slot.state_get(key).await.map_err(|e| e.message) })
    });
    let out = func
        .invoke(inp, Some(state_fn))
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
    let parts = out.parts();
    let text = match &out.value {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    };
    Ok(ToolCallResult { text, parts, state_patch: out.state_patch })
}

/// Builds the dual-transport [`PluginBuilder`] for the standalone `impromptu-workspace` OOP binary.
pub fn plugin_builder(cfg_path: Option<&Path>) -> PluginBuilder {
    let all_decls: Vec<_> = workspace_tool_decls(&Workspace::default());
    let reload_decls = all_decls.clone();

    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let cfg_fb = cfg_owned.clone();
    let state: Arc<Mutex<Option<OopState>>> = Arc::new(Mutex::new(None));
    let state_hello = state.clone();
    let state_reload = state.clone();

    let mut builder =
        PluginBuilder::new(PLUGIN_NAME).version(PLUGIN_VERSION).config::<WorkspaceConfig>();
    for decl in all_decls {
        builder = builder.tool_decl(decl);
    }
    let slot = builder.slot().clone();
    builder
        .on_hello(move |hello, reply, _slot| {
            let eff_cfg = cfg_owned.clone().or_else(|| hello.host.config_path.clone());
            let built = OopState::build(
                eff_cfg,
                hello.host.cwd.clone(),
                hello.host.state_dir.clone(),
                &hello.group_configs,
            )
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if !built.enabled {
                reply.tools.clear();
            }
            *lock_or_recover(&state_hello) = Some(built);
            Ok(())
        })
        .on_config_reload(move |params| {
            let state_reload = state_reload.clone();
            let reload_decls = reload_decls.clone();
            async move {
                let mut g = lock_or_recover(&state_reload);
                let (cfg_p, cwd, sd) = match g.as_ref() {
                    Some(prev) => {
                        (prev.cfg_path.clone(), prev.host_cwd.clone(), prev.host_state_dir.clone())
                    }
                    None => (None, None, None),
                };
                let rebuilt = OopState::build(cfg_p, cwd, sd, &params.group_configs)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let active_groups =
                    if rebuilt.enabled { vec![GROUP_WORKSPACE.to_string()] } else { Vec::new() };
                let tools = if rebuilt.enabled { reload_decls } else { Vec::new() };
                *g = Some(rebuilt);
                Ok(ConfigReloadResult { ok: true, active_groups, tools, events: Vec::new() })
            }
        })
        .on_tool_call(move |env, cancel| {
            let state = state.clone();
            let cfg_fb = cfg_fb.clone();
            let slot = slot.clone();
            async move {
                let func = {
                    let mut g = lock_or_recover(&state);
                    if g.is_none() {
                        if let Ok(init) =
                            OopState::build(cfg_fb.clone(), None, None, &BTreeMap::new())
                        {
                            *g = Some(init);
                        }
                    }
                    g.as_ref()
                        .filter(|st| st.enabled)
                        .and_then(|st| st.tools.get(&env.name).cloned())
                };
                invoke_workspace_tool(func, env, slot, cancel).await
            }
        })
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    plugin_builder(cfg_path).serve_stdio().await
}

pub async fn run_stdio_plugin_with_io<R, W>(
    cfg_path: Option<&Path>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder(cfg_path).serve_io(reader, writer).await
}

pub fn find_workspace_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_WORKSPACE_BIN",
        Some("CARGO_BIN_EXE_impromptu-workspace"),
        "impromptu-workspace",
    )
}

pub fn find_workspace_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir(PLUGIN_NAME)
}

pub fn builtin_plugin_spec(cfg_path: Option<&Path>) -> Option<PluginSpec> {
    let mut policy = policy_for_plugin(cfg_path, PLUGIN_NAME).ok()?;
    if policy.enabled == Some(false) {
        return None;
    }
    let has_env_bin = std::env::var_os("IMP_WORKSPACE_BIN").is_some_and(|v| !v.is_empty());
    let use_inproc = policy.cmd.is_none()
        && !has_env_bin
        && impromptu_core::plugin::has_builtin_plugin(PLUGIN_NAME);
    let bin = if policy.cmd.is_some() || use_inproc {
        None
    } else {
        Some(find_workspace_bin()?)
    };
    policy.grant_manifest = true;
    let manifest: PluginManifest = parse_toml_str(PLUGIN_TOML_STR).ok()?;
    let root_dir = find_workspace_plugin_dir()
        .or_else(|| bin.as_deref().and_then(Path::parent).map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut spec = plugin_spec_from_manifest(PLUGIN_NAME, manifest, root_dir, &policy).ok()?;
    if let Some(bin) = bin {
        spec.cmd = vec![bin.to_string_lossy().into_owned()];
    }
    if !spec.cmd_overridden {
        if let Some(p) = cfg_path {
            spec.cmd.push("--config".into());
            spec.cmd.push(p.to_string_lossy().into_owned());
        }
    }
    Some(spec)
}

/// Returns the static `tool_decl_from_func` descriptors for the six `workspace_*` tools.
pub fn workspace_tool_decls(ws: &Workspace) -> Vec<impromptu_core::plugin::ToolDecl> {
    ws.tools().iter().map(|f| tool_decl_from_func(f, None)).collect()
}
