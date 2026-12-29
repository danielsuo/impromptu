//! Store-free, standalone OSS Git `DiffProvider` plugin (`Git`) implementing
//! `specs/diff-mode.md` §§4.2–4.4 and §5 over PGID-isolated, env-scrubbed `git`.

pub mod config;
pub mod contract;
mod diff;
mod exec;
mod interdiff;
mod local_io;
mod patch_bundle;
mod provider;
mod read_ops;
mod snapshot;
mod validate;

pub use config::{
    resolve_git_config, ConfigResolveInput, GitConfig, SnapshotConfig, DEFAULT_COMMAND_TIMEOUT_MS,
    DEFAULT_MAX_SNAPSHOTS_PER_CHANGE, DEFAULT_SNAPSHOT_RETENTION_DAYS, MIN_COMMAND_TIMEOUT_MS,
    MIN_PATCH_BYTES,
};
pub use contract::*;
pub use diff::{
    classify_file, detect_language, detect_mime, is_generated_frontend_output,
    is_safe_inline_image, parse_blame_porcelain,
};
pub use validate::{
    parse_change_ref, validate_label, validate_rel_path, validate_rev_spec, validate_worktree_id,
    GitTarget, ParsedChangeRef,
};

use crate::local_io::{find_builtin_plugin_bin, find_builtin_plugin_dir, policy_for_plugin};
use impromptu_core::pkg::runtime::parse_toml_str;
use impromptu_core::plugin::{
    core_contract_methods, plugin_spec_from_manifest, ConfigReloadParams, ConfigReloadResult,
    GroupConfigEntry, PluginBuilder, PluginManifest, PluginSpec, CORE_PLUGIN_RPC_VERSION,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    find_contract_method, MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::tool::{ContextToolExt, DoorClass, FuncToolExt};
use impromptu_core::{annotate_contract, lock_or_recover, Context, Func, Input, Output, Plugin};
use provider::GitEngine;
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const PLUGIN_NAME: &str = "git";
pub const PLUGIN_VERSION: &str = "0.1.0";
pub const GROUP_GIT: &str = "git";
pub const GIT_BIN_NAME: &str = "impromptu-git";
pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;
pub const GIT_PLUGIN_TOML: &str = include_str!("../plugin.toml");

/// Store-free local Git `DiffProvider` plugin (`impl impromptu_core::Plugin`).
#[derive(Debug, Clone)]
pub struct Git {
    engine: GitEngine,
}

impl Default for Git {
    fn default() -> Self {
        Self::new(GitConfig::default())
    }
}

impl Git {
    pub fn new(cfg: GitConfig) -> Self {
        Self::with_env(cfg, &BTreeMap::new())
    }

    pub fn with_env(cfg: GitConfig, env: &BTreeMap<String, String>) -> Self {
        Self {
            engine: GitEngine::new(cfg, env),
        }
    }

    pub fn try_new(cfg: GitConfig) -> Result<Self, String> {
        cfg.validate()?;
        Ok(Self::new(cfg))
    }

    pub fn from_config_path(cfg_path: Option<&Path>) -> Result<Self, String> {
        let (_, cfg) = resolve_git_config(ConfigResolveInput {
            cfg_path,
            host_state_dir: None,
            plugin_config: &Value::Null,
            group_configs: &BTreeMap::new(),
        })?;
        Ok(Self::new(cfg))
    }

    pub fn config(&self) -> &GitConfig {
        self.engine.config()
    }

    pub fn with_default_cwd(self, cwd: impl Into<PathBuf>) -> Self {
        self.set_default_cwd(Some(cwd.into()));
        self
    }

    pub fn set_default_cwd(&self, cwd: Option<PathBuf>) {
        self.engine.set_default_cwd(cwd);
    }

    pub fn default_cwd(&self) -> Option<PathBuf> {
        self.engine.default_cwd()
    }

    pub fn describe(&self) -> DiffProviderDescriptor {
        self.engine.describe()
    }

    pub async fn resolve(&self, req: ResolveReq) -> Result<ChangeSnapshot, GitError> {
        self.engine.resolve(req, None).await
    }

    pub async fn interdiff(&self, req: InterdiffReq) -> Result<ChangeSnapshot, GitError> {
        self.engine.interdiff(req, None).await
    }

    pub async fn file_diff(&self, req: FileDiffReq) -> Result<FileDiff, GitError> {
        self.engine.file_diff(req, None).await
    }

    pub async fn context(&self, req: ContextReq) -> Result<ContextLines, GitError> {
        self.engine.context(req, None).await
    }

    pub async fn blame(&self, req: BlameReq) -> Result<Vec<BlameSpan>, GitError> {
        self.engine.blame(req, None).await
    }

    pub async fn blob(&self, req: BlobReq) -> Result<BlobRef, GitError> {
        self.engine.blob(req, None).await
    }

    pub async fn snapshot_capture(
        &self,
        req: SnapshotCaptureReq,
    ) -> Result<RevisionMeta, GitError> {
        self.engine.snapshot_capture(req, None).await
    }

    pub async fn format_patch_export(
        &self,
        req: FormatPatchExportReq,
    ) -> Result<FormatPatchExportResp, GitError> {
        self.engine.format_patch_export(req, None).await
    }

    pub async fn format_patch_parse(
        &self,
        req: FormatPatchParseReq,
    ) -> Result<FormatPatchParseResp, GitError> {
        self.engine.format_patch_parse(req, None).await
    }

    /// Builds the typed in-process `diff_provider/*` and `git/*` [`Func`]s
    /// matching the JSON-RPC method names and [`DoorClass`] gates.
    pub fn funcs(&self) -> Vec<Func> {
        let g = self.clone();
        vec![
            make_provider_func(
                METHOD_DIFF_PROVIDER_DESCRIBE,
                "Describe the local Git DiffProvider and its capabilities.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |_req: DescribeReq, _cwd| {
                        let g = g.clone();
                        async move { Ok(g.describe()) }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_RESOLVE,
                "Resolve a git: ChangeRef into a normalized ChangeSnapshot manifest.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: ResolveReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.resolve(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_INTERDIFF,
                "Compute an interdiff between two Git snapshots or revisions.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: InterdiffReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.interdiff(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_FILE_DIFF,
                "Fetch paginated DiffHunks for one file inside a resolved snapshot.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: FileDiffReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.file_diff(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_CONTEXT,
                "Read bounded context lines for one file side in a resolved snapshot.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: ContextReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.context(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_BLAME,
                "Read porcelain blame spans (up to 500 lines) for one file side.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: BlameReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.blame(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_BLOB,
                "Read safe blob metadata and bounded inline payload for one file side.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: BlobReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.blob(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
                "Capture an idempotent, isolated local Git snapshot.",
                DoorClass::TwoWay,
                {
                    let g = g.clone();
                    move |req: SnapshotCaptureReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.snapshot_capture(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_GIT_FORMAT_PATCH_EXPORT,
                "Export a Git commit or range as a format-patch mbox series.",
                DoorClass::Read,
                {
                    let g = g.clone();
                    move |req: FormatPatchExportReq, cwd| {
                        let g = g.clone();
                        async move { g.engine.format_patch_export(req, cwd.as_deref()).await }
                    }
                },
            ),
            make_provider_func(
                METHOD_GIT_FORMAT_PATCH_PARSE,
                "Parse a format-patch mbox series into an immutable ChangeSnapshot.",
                DoorClass::Read,
                move |req: FormatPatchParseReq, cwd| {
                    let g = g.clone();
                    async move { g.engine.format_patch_parse(req, cwd.as_deref()).await }
                },
            ),
        ]
    }
}

impl Plugin for Git {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.engine.config().validate()?;
        ctx.extensions.insert(self.clone());
        ctx.funcs.extend(self.funcs());
        Ok(())
    }
}

fn input_trusted_cwd(inp: &Input) -> Option<PathBuf> {
    let ctx = inp.ctx.as_ref()?;
    let trusted = ctx.trusted();
    for key in ["spawn_cwd", "workspace_cwd", "cwd"] {
        if let Some(raw) = trusted.get(key).and_then(Value::as_str) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !trimmed.starts_with('-') {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn make_provider_func<P, R, F, Fut>(
    name: &'static str,
    description: &'static str,
    door: DoorClass,
    handler: F,
) -> Func
where
    P: DeserializeOwned + Send + 'static,
    R: Serialize + Send + 'static,
    F: Fn(P, Option<PathBuf>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<R, GitError>> + Send + 'static,
{
    let h = Arc::new(handler);
    let func = Func::new(
        name,
        std::iter::empty::<&str>(),
        json!({ "contract_kind": "diff_provider", "group": GROUP_GIT }),
        Arc::new(move |inp: Input, _state| {
            let h = Arc::clone(&h);
            Box::pin(async move {
                let payload = if inp.event.payload.is_null() {
                    json!({})
                } else {
                    inp.event.payload.clone()
                };
                let req: P = serde_json::from_value(payload)
                    .map_err(|e| format!("invalid {name} params: {e}"))?;
                let cwd = input_trusted_cwd(&inp);
                let resp = h(req, cwd).await.map_err(|e| e.to_string())?;
                let value = serde_json::to_value(resp).map_err(|e| e.to_string())?;
                Ok(Output {
                    value,
                    ..Output::default()
                })
            })
        }),
    )
    .with_door(door);
    annotate_contract(func, description, &[], &[], &[], &[])
}

struct OopState {
    enabled: bool,
    cfg_path: Option<PathBuf>,
    host_cwd: Option<PathBuf>,
    host_state_dir: Option<PathBuf>,
    git: Git,
}

#[derive(Clone)]
struct GitSlot {
    env: BTreeMap<String, String>,
    explicit_cfg_path: Option<PathBuf>,
    state: Arc<Mutex<Option<OopState>>>,
}

impl GitSlot {
    fn new(explicit_cfg_path: Option<PathBuf>, env: BTreeMap<String, String>) -> Self {
        Self {
            env,
            explicit_cfg_path,
            state: Arc::new(Mutex::new(None)),
        }
    }

    fn env_path(&self, key: &str) -> Option<PathBuf> {
        self.env
            .get(key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
    }

    fn build_state(
        &self,
        cfg_path: Option<PathBuf>,
        host_cwd: Option<PathBuf>,
        host_state_dir: Option<PathBuf>,
        plugin_config: &Value,
        group_configs: &BTreeMap<String, GroupConfigEntry>,
    ) -> Result<OopState, String> {
        let (enabled, cfg) = resolve_git_config(ConfigResolveInput {
            cfg_path: cfg_path.as_deref(),
            host_state_dir: host_state_dir.as_deref(),
            plugin_config,
            group_configs,
        })?;
        let git = Git::with_env(cfg, &self.env);
        git.set_default_cwd(host_cwd.clone());
        Ok(OopState {
            enabled,
            cfg_path,
            host_cwd,
            host_state_dir,
            git,
        })
    }

    fn active_git(&self) -> Result<Git, RpcError> {
        let mut guard = lock_or_recover(&self.state);
        if guard.is_none() {
            let init = self
                .build_state(
                    self.explicit_cfg_path
                        .clone()
                        .or_else(|| self.env_path("IMP_CONFIG_PATH")),
                    self.env_path("IMP_REPO_ROOT"),
                    self.env_path("IMP_STATE_DIR"),
                    &Value::Null,
                    &BTreeMap::new(),
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            *guard = Some(init);
        }
        let st = guard.as_ref().expect("initialized above");
        if !st.enabled {
            return Err(GitError::Disabled("git plugin group is disabled".into()).to_rpc_error());
        }
        Ok(st.git.clone())
    }
}

fn build_plugin(slot: GitSlot) -> PluginBuilder {
    let s_hello = slot.clone();
    let s_reload = slot.clone();
    let s_desc = slot.clone();
    let s_res = slot.clone();
    let s_inter = slot.clone();
    let s_file = slot.clone();
    let s_ctx = slot.clone();
    let s_blame = slot.clone();
    let s_blob = slot.clone();
    let s_cap = slot.clone();
    let s_exp = slot.clone();
    let s_parse = slot;

    PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .config::<GitConfig>()
        .has_background_source(false)
        .on_hello(move |hello, _reply, _peer| {
            let cfg_path = s_hello
                .explicit_cfg_path
                .clone()
                .or(hello.host.config_path)
                .or_else(|| s_hello.env_path("IMP_CONFIG_PATH"));
            let host_cwd = hello.host.cwd.or_else(|| s_hello.env_path("IMP_REPO_ROOT"));
            let host_state_dir = hello
                .host
                .state_dir
                .or_else(|| s_hello.env_path("IMP_STATE_DIR"));
            let built = s_hello
                .build_state(
                    cfg_path,
                    host_cwd,
                    host_state_dir,
                    &hello.config,
                    &hello.group_configs,
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            *lock_or_recover(&s_hello.state) = Some(built);
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let s_reload = s_reload.clone();
            async move {
                let (cfg_path, host_cwd, host_state_dir) = {
                    let g = lock_or_recover(&s_reload.state);
                    match g.as_ref() {
                        Some(prev) => (
                            prev.cfg_path.clone(),
                            prev.host_cwd.clone(),
                            prev.host_state_dir.clone(),
                        ),
                        None => (
                            s_reload
                                .explicit_cfg_path
                                .clone()
                                .or_else(|| s_reload.env_path("IMP_CONFIG_PATH")),
                            s_reload.env_path("IMP_REPO_ROOT"),
                            s_reload.env_path("IMP_STATE_DIR"),
                        ),
                    }
                };
                let rebuilt = s_reload
                    .build_state(
                        cfg_path,
                        host_cwd,
                        host_state_dir,
                        &params.config,
                        &params.group_configs,
                    )
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let active_groups = if rebuilt.enabled {
                    vec![GROUP_GIT.to_string()]
                } else {
                    Vec::new()
                };
                *lock_or_recover(&s_reload.state) = Some(rebuilt);
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: Vec::new(),
                    events: Vec::new(),
                })
            }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_DESCRIBE, move |_req: DescribeReq| {
            let s = s_desc.clone();
            async move { Ok(s.active_git()?.describe()) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_RESOLVE, move |req: ResolveReq| {
            let s = s_res.clone();
            async move { s.active_git()?.resolve(req).await.map_err(Into::into) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_INTERDIFF, move |req: InterdiffReq| {
            let s = s_inter.clone();
            async move { s.active_git()?.interdiff(req).await.map_err(Into::into) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_FILE_DIFF, move |req: FileDiffReq| {
            let s = s_file.clone();
            async move { s.active_git()?.file_diff(req).await.map_err(Into::into) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_CONTEXT, move |req: ContextReq| {
            let s = s_ctx.clone();
            async move { s.active_git()?.context(req).await.map_err(Into::into) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_BLAME, move |req: BlameReq| {
            let s = s_blame.clone();
            async move { s.active_git()?.blame(req).await.map_err(Into::into) }
        })
        .rpc_method(METHOD_DIFF_PROVIDER_BLOB, move |req: BlobReq| {
            let s = s_blob.clone();
            async move { s.active_git()?.blob(req).await.map_err(Into::into) }
        })
        .rpc_method(
            METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE,
            move |req: SnapshotCaptureReq| {
                let s = s_cap.clone();
                async move {
                    s.active_git()?
                        .snapshot_capture(req)
                        .await
                        .map_err(Into::into)
                }
            },
        )
        .rpc_method(
            METHOD_GIT_FORMAT_PATCH_EXPORT,
            move |req: FormatPatchExportReq| {
                let s = s_exp.clone();
                async move {
                    s.active_git()?
                        .format_patch_export(req)
                        .await
                        .map_err(Into::into)
                }
            },
        )
        .rpc_method(
            METHOD_GIT_FORMAT_PATCH_PARSE,
            move |req: FormatPatchParseReq| {
                let s = s_parse.clone();
                async move {
                    s.active_git()?
                        .format_patch_parse(req)
                        .await
                        .map_err(Into::into)
                }
            },
        )
}

/// Builds the [`PluginBuilder`] for `impromptu-git`.
pub fn plugin_builder() -> PluginBuilder {
    build_plugin(GitSlot::new(None, BTreeMap::new()))
}

/// Builds the [`PluginBuilder`] with an explicit config path and per-plugin env map.
pub fn plugin_builder_with_env(
    cfg_path: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> PluginBuilder {
    build_plugin(GitSlot::new(cfg_path.map(Path::to_path_buf), env.clone()))
}

/// Returns all typed JSON-RPC [`MethodSpec`]s served by `impromptu-git`.
pub fn git_plugin_methods() -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        find_contract_method(&contracts, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<DescribeReq, DiffProviderDescriptor>(METHOD_DIFF_PROVIDER_DESCRIBE),
        MethodSpec::rpc::<ResolveReq, ChangeSnapshot>(METHOD_DIFF_PROVIDER_RESOLVE),
        MethodSpec::rpc::<InterdiffReq, ChangeSnapshot>(METHOD_DIFF_PROVIDER_INTERDIFF),
        MethodSpec::rpc::<FileDiffReq, FileDiff>(METHOD_DIFF_PROVIDER_FILE_DIFF),
        MethodSpec::rpc::<ContextReq, ContextLines>(METHOD_DIFF_PROVIDER_CONTEXT),
        MethodSpec::rpc::<BlameReq, Vec<BlameSpan>>(METHOD_DIFF_PROVIDER_BLAME),
        MethodSpec::rpc::<BlobReq, BlobRef>(METHOD_DIFF_PROVIDER_BLOB),
        MethodSpec::rpc::<SnapshotCaptureReq, RevisionMeta>(METHOD_DIFF_PROVIDER_SNAPSHOT_CAPTURE),
        MethodSpec::rpc::<FormatPatchExportReq, FormatPatchExportResp>(
            METHOD_GIT_FORMAT_PATCH_EXPORT,
        ),
        MethodSpec::rpc::<FormatPatchParseReq, FormatPatchParseResp>(METHOD_GIT_FORMAT_PATCH_PARSE),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn git_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

pub fn methods() -> Vec<MethodSpec> {
    git_plugin_methods()
}

pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder().serve_io(reader, writer).await
}

pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    plugin_builder_with_env(None, env)
        .serve_io(reader, writer)
        .await
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    plugin_builder_with_env(cfg_path, &env).serve_stdio().await
}

pub fn find_git_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_GIT_BIN",
        Some("CARGO_BIN_EXE_impromptu-git"),
        GIT_BIN_NAME,
    )
}

pub fn find_git_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir(PLUGIN_NAME)
}

pub fn builtin_plugin_spec(cfg_path: Option<&Path>) -> Option<PluginSpec> {
    let mut policy = policy_for_plugin(cfg_path, PLUGIN_NAME).ok()?;
    if policy.enabled == Some(false) {
        return None;
    }
    let has_env_bin = std::env::var_os("IMP_GIT_BIN").is_some_and(|v| !v.is_empty());
    let use_inproc = policy.cmd.is_none()
        && !has_env_bin
        && impromptu_core::plugin::has_builtin_plugin(PLUGIN_NAME);
    let bin = if policy.cmd.is_some() || use_inproc {
        None
    } else {
        Some(find_git_bin()?)
    };
    policy.grant_manifest = true;
    let manifest: PluginManifest = parse_toml_str(GIT_PLUGIN_TOML).ok()?;
    let root_dir = find_git_plugin_dir()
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
