//! Opt-in OSS Code Mode plugin (`plugins/codemode/`) providing `tool_search` (`read`) and
//! `tool_execute` (`two_way`) for progressive tool discovery and single-turn multi-tool
//! composition inside a bounded `boa_engine` JavaScript sandbox.
//!
//! Supports both in-process installation ([`CodeMode`] implementing [`impromptu_core::Plugin`])
//! and standalone out-of-process execution (`impromptu-codemode` via [`plugin_builder`]) backed by
//! `Capability::ToolsInvoke`.

#![forbid(unsafe_code)]

pub mod bridge;
pub mod contract;
pub mod sandbox;
pub mod search;

pub use bridge::{BoxFuture, HostToolClient, InprocToolClient, PeerToolClient};
pub use contract::{
    codemode_host_methods, codemode_plugin_methods, format_bounded_execute_result,
    format_bounded_search_result, is_reserved_tool, methods, CodeModeConfig, CodeModeError,
    ErrorCode, ExecutionOutcome, ToolDescriptor, ToolExecuteArgs, ToolExecuteResult,
    ToolSearchArgs, ToolSearchEntry, ToolSearchResult, TruncationMeta, CODEMODE_TOOL_NAMES,
    DEFAULT_MAX_CALLS, DEFAULT_MAX_CODE_BYTES, DEFAULT_MAX_LOOP_ITERATIONS,
    DEFAULT_MAX_MEMORY_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_RECURSION_DEPTH,
    DEFAULT_MAX_SEARCHES, DEFAULT_MAX_STACK_SIZE, DEFAULT_SEARCH_LIMIT, DEFAULT_TIMEOUT_MS,
    MAX_MAX_CALLS, MAX_MAX_CODE_BYTES, MAX_MAX_LOOP_ITERATIONS, MAX_MAX_MEMORY_BYTES,
    MAX_MAX_OUTPUT_BYTES, MAX_MAX_RECURSION_DEPTH, MAX_MAX_SEARCHES, MAX_MAX_STACK_SIZE,
    MAX_SEARCH_LIMIT, MAX_TIMEOUT_MS, MIN_MAX_CALLS, MIN_MAX_CODE_BYTES, MIN_MAX_LOOP_ITERATIONS,
    MIN_MAX_MEMORY_BYTES, MIN_MAX_OUTPUT_BYTES, MIN_MAX_RECURSION_DEPTH, MIN_MAX_SEARCHES,
    MIN_MAX_STACK_SIZE, MIN_TIMEOUT_MS, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION, TOOL_EXECUTE,
    TOOL_EXECUTE_DESCRIPTION, TOOL_SEARCH, TOOL_SEARCH_DESCRIPTION,
};
pub use sandbox::{evaluate_predicate_sync, run_tool_execute, run_tool_search};
pub use search::{
    descriptor_from_decl, descriptor_from_func, filter_tools_structured, paginate_tools,
};

use impromptu_core::{lock_or_recover, Context, Func, Input, Output, Plugin};
use impromptu_core::config::{parse_toml_str, try_load_config_section};
use impromptu_core::plugin::{
    find_builtin_plugin_bin,
    find_builtin_plugin_dir,
    plugin_spec_from_manifest,
    policy_for_plugin,
    ConfigReloadResult,
    GroupConfigEntry,
    PluginManifest,
    PluginPeerSlot,
    PluginSpec,
    ToolDecl,
};
use impromptu_turn::plugin::{tool_decl_from_func, PluginBuilder};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::annotate_contract;
use impromptu_turn::{ContextToolExt, DoorClass, FuncToolExt, InputTurnExt};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncRead, AsyncWrite};

pub const CODEMODE_PLUGIN_TOML: &str = include_str!("../plugin.toml");

fn annotate_tool(func: Func, description: &str) -> Func {
    annotate_contract(func, description, &[], &[], &[], &[])
        .with_meta_field("group", json!(PLUGIN_NAME))
}

fn require_inproc_client(inp: &Input) -> Result<Arc<InprocToolClient>, String> {
    let Some(parent) = inp.ctx() else {
        return Err(CodeModeError::new(
            ErrorCode::InternalError,
            "codemode in-process tool requires an active Context snapshot",
        )
        .to_json_string());
    };
    Ok(Arc::new(InprocToolClient::from_parent(parent, inp.turn())))
}

/// In-process Code Mode capability plugin registering `tool_search` and `tool_execute`.
#[derive(Debug, Clone)]
pub struct CodeMode {
    config: CodeModeConfig,
    enabled: bool,
}

impl Default for CodeMode {
    fn default() -> Self {
        Self {
            config: CodeModeConfig::default(),
            enabled: true,
        }
    }
}

impl CodeMode {
    pub fn new(config: CodeModeConfig) -> Self {
        Self {
            config,
            enabled: true,
        }
    }

    pub fn disabled() -> Self {
        Self {
            config: CodeModeConfig::default(),
            enabled: false,
        }
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn config(&self) -> &CodeModeConfig {
        &self.config
    }

    /// Returns the in-process `tool_search` and `tool_execute` [`Func`]s.
    pub fn tools(&self) -> Vec<Func> {
        let cfg_search = self.config.clone();
        let search = Func::tool_typed_null_safe_with_door(
            TOOL_SEARCH,
            TOOL_SEARCH_DESCRIPTION,
            DoorClass::Read,
            move |args: ToolSearchArgs, inp: Input| {
                let cfg = cfg_search.clone();
                async move {
                    let client = require_inproc_client(&inp)?;
                    let cancel = client.stop_token();
                    let res = run_tool_search(&args, &cfg, client, cancel)
                        .await
                        .map_err(|e| e.to_json_string())?;
                    let text = format_bounded_search_result(res, cfg.max_output_bytes)?;
                    Ok(Output::text(text))
                }
            },
        );

        let cfg_exec = self.config.clone();
        let execute = Func::tool_typed_with_door(
            TOOL_EXECUTE,
            TOOL_EXECUTE_DESCRIPTION,
            DoorClass::TwoWay,
            move |args: ToolExecuteArgs, inp: Input| {
                let cfg = cfg_exec.clone();
                async move {
                    let client = require_inproc_client(&inp)?;
                    let cancel = client.stop_token();
                    let dyn_client: Arc<dyn HostToolClient> = client.clone();
                    let raw = async {
                        let cap = cfg
                            .effective_max_output_bytes(args.max_output_bytes)
                            .map_err(|e| e.to_json_string())?;
                        let outcome = run_tool_execute(&args, &cfg, dyn_client, cancel)
                            .await
                            .map_err(|e| e.to_json_string())?;
                        let text = format_bounded_execute_result(outcome, cap)?;
                        Ok(Output::text(text))
                    }
                    .await;
                    client.finish(raw).await
                }
            },
        );

        vec![
            annotate_tool(search, TOOL_SEARCH_DESCRIPTION),
            annotate_tool(execute, TOOL_EXECUTE_DESCRIPTION),
        ]
    }
}

impl Plugin for CodeMode {
    fn name(&self) -> &str {
        PLUGIN_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }
        self.config.validate()?;
        for tool in self.tools() {
            ctx.tool(tool);
        }
        Ok(())
    }
}

fn oop_tools(cfg: CodeModeConfig, slot: PluginPeerSlot) -> BTreeMap<String, Func> {
    let client: Arc<dyn HostToolClient> = Arc::new(PeerToolClient::new(slot.clone()));
    let stop = slot.stop.clone();

    let (cfg_s, client_s, stop_s) = (cfg.clone(), client.clone(), stop.clone());
    let search = Func::tool_typed_null_safe_with_door(
        TOOL_SEARCH,
        TOOL_SEARCH_DESCRIPTION,
        DoorClass::Read,
        move |args: ToolSearchArgs, inp: Input| {
            let (cfg, client, stop) = (cfg_s.clone(), client_s.clone(), stop_s.clone());
            async move {
                let cancel = inp
                    .ctx()
                    .map(|c| c.cancel.child_token())
                    .unwrap_or_else(|| stop.child_token());
                let res = run_tool_search(&args, &cfg, client, cancel)
                    .await
                    .map_err(|e| e.to_json_string())?;
                let text = format_bounded_search_result(res, cfg.max_output_bytes)?;
                Ok(Output::text(text))
            }
        },
    );

    let execute = Func::tool_typed_with_door(
        TOOL_EXECUTE,
        TOOL_EXECUTE_DESCRIPTION,
        DoorClass::TwoWay,
        move |args: ToolExecuteArgs, inp: Input| {
            let (cfg, client, stop) = (cfg.clone(), client.clone(), stop.clone());
            async move {
                let cancel = inp
                    .ctx()
                    .map(|c| c.cancel.child_token())
                    .unwrap_or_else(|| stop.child_token());
                let cap = cfg
                    .effective_max_output_bytes(args.max_output_bytes)
                    .map_err(|e| e.to_json_string())?;
                let outcome = run_tool_execute(&args, &cfg, client, cancel)
                    .await
                    .map_err(|e| e.to_json_string())?;
                let text = format_bounded_execute_result(outcome, cap)?;
                Ok(Output::text(text))
            }
        },
    );

    [
        annotate_tool(search, TOOL_SEARCH_DESCRIPTION),
        annotate_tool(execute, TOOL_EXECUTE_DESCRIPTION),
    ]
    .into_iter()
    .map(|f| (f.name.clone(), f))
    .collect()
}

/// Returns the static [`ToolDecl`] descriptors for `tool_search` and `tool_execute`.
pub fn codemode_tool_decls() -> Vec<ToolDecl> {
    CodeMode::default()
        .tools()
        .iter()
        .map(|f| tool_decl_from_func(f, None))
        .collect()
}

fn take_enabled_key(raw: &Value, context: &str) -> Result<(Option<bool>, Value), String> {
    let mut cleaned = raw.clone();
    let enabled = match cleaned
        .as_object_mut()
        .and_then(|obj| obj.remove("enabled"))
    {
        None => None,
        Some(Value::Bool(b)) => Some(b),
        Some(other) => {
            return Err(format!(
                "invalid {context}: `enabled` must be a boolean, got {other}"
            ));
        }
    };
    Ok((enabled, cleaned))
}

fn parse_validated_config(raw: &Value, context: &str) -> Result<CodeModeConfig, String> {
    let cfg: CodeModeConfig =
        serde_json::from_value(raw.clone()).map_err(|e| format!("invalid {context}: {e}"))?;
    cfg.validate()
        .map_err(|e| format!("invalid {context}: {e}"))?;
    Ok(cfg)
}

fn is_non_empty_object(val: &Value) -> bool {
    !val.is_null() && !val.as_object().is_some_and(serde_json::Map::is_empty)
}

fn merge_config_layer(
    merged: &mut serde_json::Map<String, Value>,
    layer: &Value,
    context: &str,
) -> Result<(), String> {
    let Some(obj) = layer.as_object() else {
        return Err(format!(
            "invalid {context}: expected a table/object, got {layer}"
        ));
    };
    for (k, v) in obj {
        merged.insert(k.clone(), v.clone());
    }
    Ok(())
}

/// Resolves `(enabled, CodeModeConfig)` by layering `[codemode]` in `cfg_path`, `hello_config`,
/// and `group_configs["codemode"]`. Fails loudly on invalid TOML, unknown fields, or out-of-range
/// limits when enabled.
pub fn resolve_codemode_config(
    cfg_path: Option<&Path>,
    hello_config: &Value,
    groups: &BTreeMap<String, GroupConfigEntry>,
) -> Result<(bool, CodeModeConfig), String> {
    let explicit_group = groups.get(PLUGIN_NAME);
    if let Some(entry) = explicit_group {
        if !entry.enabled {
            return Ok((false, CodeModeConfig::default()));
        }
    }

    let mut file_enabled = None;
    let mut merged = serde_json::Map::new();
    let mut last_ctx = format!("[{PLUGIN_NAME}] config");
    if let Some(path) = cfg_path {
        let raw_section = try_load_config_section::<Value>(path, PLUGIN_NAME)?;
        if !raw_section.is_null() {
            let ctx = format!("[{PLUGIN_NAME}] in {}", path.display());
            let (en, cleaned) = take_enabled_key(&raw_section, &ctx)?;
            file_enabled = en;
            let eff_enabled =
                explicit_group.map_or_else(|| file_enabled.unwrap_or(true), |e| e.enabled);
            if !eff_enabled {
                return Ok((false, CodeModeConfig::default()));
            }
            if is_non_empty_object(&cleaned) {
                merge_config_layer(&mut merged, &cleaned, &ctx)?;
                last_ctx = ctx;
            }
        }
    }

    let enabled = explicit_group.map_or_else(|| file_enabled.unwrap_or(true), |e| e.enabled);
    if !enabled {
        return Ok((false, CodeModeConfig::default()));
    }

    if is_non_empty_object(hello_config) {
        let ctx = format!("[{PLUGIN_NAME}] plugin config");
        let (en, cleaned) = take_enabled_key(hello_config, &ctx)?;
        if explicit_group.is_none() && en == Some(false) {
            return Ok((false, CodeModeConfig::default()));
        }
        if is_non_empty_object(&cleaned) {
            merge_config_layer(&mut merged, &cleaned, &ctx)?;
            last_ctx = ctx;
        }
    }

    if let Some(entry) = explicit_group {
        if is_non_empty_object(&entry.config) {
            let ctx = format!("[{PLUGIN_NAME}] group config");
            let (_, cleaned) = take_enabled_key(&entry.config, &ctx)?;
            if is_non_empty_object(&cleaned) {
                merge_config_layer(&mut merged, &cleaned, &ctx)?;
                last_ctx = ctx;
            }
        }
    }

    let cfg = if merged.is_empty() {
        CodeModeConfig::default()
    } else {
        parse_validated_config(&Value::Object(merged), &last_ctx)?
    };
    Ok((true, cfg))
}

struct OopState {
    enabled: bool,
    cfg_path: Option<PathBuf>,
    tools: BTreeMap<String, Func>,
}

impl OopState {
    fn build(
        cfg_path: Option<PathBuf>,
        hello_config: &Value,
        groups: &BTreeMap<String, GroupConfigEntry>,
        slot: &PluginPeerSlot,
    ) -> Result<Self, String> {
        let (enabled, cfg) = resolve_codemode_config(cfg_path.as_deref(), hello_config, groups)?;
        let tools = if enabled {
            oop_tools(cfg, slot.clone())
        } else {
            BTreeMap::new()
        };
        Ok(Self {
            enabled,
            cfg_path,
            tools,
        })
    }
}

/// Builds the `PluginBuilder` NDJSON server for the standalone `impromptu-codemode` binary.
pub fn plugin_builder(cfg_path: Option<&Path>) -> Result<PluginBuilder, String> {
    let slot = PluginPeerSlot::new();
    let initial = OopState::build(
        cfg_path.map(Path::to_path_buf),
        &Value::Null,
        &BTreeMap::new(),
        &slot,
    )?;
    let all_decls = codemode_tool_decls();
    let reload_decls = all_decls.clone();

    let cfg_owned = cfg_path.map(Path::to_path_buf);
    let state = Arc::new(Mutex::new(initial));
    let state_hello = state.clone();
    let state_reload = state.clone();
    let slot_hello = slot.clone();
    let slot_reload = slot.clone();

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .config::<CodeModeConfig>();
    for decl in all_decls {
        builder = builder.tool_decl(decl);
    }

    Ok(builder
        .on_hello(move |hello, reply, _slot| {
            let eff_cfg = cfg_owned.clone().or_else(|| hello.host.config_path.clone());
            let built = OopState::build(eff_cfg, &hello.config, &hello.group_configs, &slot_hello)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if !built.enabled {
                reply.tools.clear();
            }
            *lock_or_recover(&state_hello) = built;
            Ok(())
        })
        .on_config_reload(move |params| {
            let state_reload = state_reload.clone();
            let reload_decls = reload_decls.clone();
            let slot_reload = slot_reload.clone();
            async move {
                let mut g = lock_or_recover(&state_reload);
                let rebuilt = OopState::build(
                    g.cfg_path.clone(),
                    &params.config,
                    &params.group_configs,
                    &slot_reload,
                )
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                let active_groups = if rebuilt.enabled {
                    vec![PLUGIN_NAME.to_string()]
                } else {
                    Vec::new()
                };
                let tools = if rebuilt.enabled {
                    reload_decls
                } else {
                    Vec::new()
                };
                *g = rebuilt;
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools,
                    events: Vec::new(),
                })
            }
        })
        .dynamic_tool_resolver(move |name| {
            let g = lock_or_recover(&state);
            if !g.enabled {
                return None;
            }
            g.tools.get(name).cloned()
        }))
}

pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    plugin_builder(cfg_path)?.serve_stdio().await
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
    plugin_builder(cfg_path)?.serve_io(reader, writer).await
}

pub fn find_codemode_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_CODEMODE_BIN",
        Some("CARGO_BIN_EXE_impromptu-codemode"),
        "impromptu-codemode",
    )
}

pub fn find_codemode_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir(PLUGIN_NAME)
}

/// Builds a [`PluginSpec`] for the standalone `impromptu-codemode` binary.
///
/// Enabled by default (`default_enabled = true` in `plugin.toml`); returns `None` when explicitly
/// disabled via `[plugins.codemode] enabled = false`.
pub fn builtin_plugin_spec(cfg_path: Option<&Path>) -> Option<PluginSpec> {
    let bin = find_codemode_bin()?;
    let mut policy = policy_for_plugin(cfg_path, PLUGIN_NAME).ok()?;
    if policy.enabled == Some(false) {
        return None;
    }
    policy.grant_manifest = true;
    let manifest: PluginManifest = parse_toml_str(CODEMODE_PLUGIN_TOML).ok()?;
    let root_dir = find_codemode_plugin_dir()
        .or_else(|| bin.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let mut spec = plugin_spec_from_manifest(PLUGIN_NAME, manifest, root_dir, &policy).ok()?;
    spec.default_enabled = Some(true);
    spec.cmd = vec![bin.to_string_lossy().into_owned()];
    if let Some(p) = cfg_path {
        spec.cmd.push("--config".into());
        spec.cmd.push(p.to_string_lossy().into_owned());
    }
    Some(spec)
}
