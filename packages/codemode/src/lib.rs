//! Opt-in OSS Code Mode plugin (`packages/codemode/`) providing `tool_search` (`read`) and
//! `tool_execute` (`two_way`) for progressive tool discovery and single-turn multi-tool
//! composition inside a bounded `boa_engine` JavaScript sandbox.
//!
//! Runs over `core::rpc` (`impromptu-codemode` and [`run_stdio_plugin_with_io`] via
//! [`plugin_builder`]), delegating sub-tool discovery and invocation to the host tool bus under
//! `Capability::ToolsInvoke`.

#![forbid(unsafe_code)]

pub mod bridge;
pub mod callable;
pub mod contract;
pub mod sandbox;
pub mod search;

pub use bridge::{BoxFuture, HostToolClient, PeerAgentInvoker, PeerToolClient};
pub use callable::{
    attach_trusted_call_context, extract_trusted_call_envelope, narrow_allowed_tools,
    settle_child_budget, validate_output_schema, validate_output_value, when_verdict_schema,
    AgentInvokeOutput, AgentInvokeRequest, AgentInvokeSpec, AgentInvoker, BudgetReservation,
    BudgetUsage, CallContext, CallError, CallErrorCode, CallResult, CallStatus, CallTraceEntry,
    Callable, CallableExecutor, CallableKind, ProgramSpec, RunBudgetLedger, TrustedCallEnvelope,
    WhenDecision, WhenDoOptions, WhenDoRequest, WhenDoResult, WhenVerdict, DEFAULT_CALL_DEPTH,
    DEFAULT_CALL_TIMEOUT_S, DEFAULT_MAX_LEDGER_RUNS, DEFAULT_PROGRAM_TOOL_NAME, MAX_CALL_DEPTH,
    MAX_CALL_ID_LEN, MAX_CALL_TIMEOUT_S, MAX_NEXT_CHECK_AFTER_S, MAX_OUTPUT_SCHEMA_BYTES,
    MAX_OUTPUT_SCHEMA_DEPTH, MAX_TOOL_NAME_LEN, MIN_CALL_TIMEOUT_S, TRUSTED_CALL_CONTEXT_KEY,
};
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
    MIN_MAX_STACK_SIZE, MIN_TIMEOUT_MS, PLUGIN_NAME, PLUGIN_VERSION, RPC_VERSION,
    TOOL_AGENT_INVOKE, TOOL_EXECUTE, TOOL_EXECUTE_DESCRIPTION, TOOL_SEARCH,
    TOOL_SEARCH_DESCRIPTION,
};
pub use sandbox::{
    evaluate_predicate_sync, run_tool_execute, run_tool_execute_with_callable, run_tool_search,
};
pub use search::{
    descriptor_from_decl, descriptor_from_func, filter_tools_structured, paginate_tools,
};

use impromptu_core::pkg::runtime::{
    lookup_config_value, parse_config_str, parse_toml_str, reject_legacy_plugin_config_keys,
    ConfigFormat,
};
use impromptu_core::plugin::{
    plugin_spec_from_manifest, ConfigReloadResult, GroupConfigEntry, PluginBuilder, PluginManifest,
    PluginPeerSlot, PluginPolicyConfig, PluginSpec, PluginsConfig, ToolCallEnvelope,
    ToolCallResult, ToolDecl, PLUGIN_BIN_DIR_ENV,
};
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use impromptu_core::{
    annotate_contract, lock_or_recover, CancellationToken, Context, Event, Func, Input, Output,
    StateFn,
};
use serde::de::DeserializeOwned;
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

    let invoker: Arc<dyn AgentInvoker> = Arc::new(PeerAgentInvoker::new(slot.clone()));
    let execute = Func::tool_typed_with_door(
        TOOL_EXECUTE,
        TOOL_EXECUTE_DESCRIPTION,
        DoorClass::TwoWay,
        move |args: ToolExecuteArgs, inp: Input| {
            let (cfg, client, invoker, stop) =
                (cfg.clone(), client.clone(), invoker.clone(), stop.clone());
            async move {
                let cancel = inp
                    .ctx()
                    .map(|c| c.cancel.child_token())
                    .unwrap_or_else(|| stop.child_token());
                let cap = cfg
                    .effective_max_output_bytes(args.max_output_bytes)
                    .map_err(|e| e.to_json_string())?;
                let call_env = extract_trusted_call_envelope(inp.ctx())
                    .map_err(|e| CodeModeError::from(e).to_json_string())?;
                let outcome = match call_env {
                    Some(env) => {
                        run_tool_execute_with_callable(&args, &cfg, client, invoker, env, cancel)
                            .await
                    }
                    None => run_tool_execute(&args, &cfg, client, cancel).await,
                }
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
    let tools = oop_tools(CodeModeConfig::default(), PluginPeerSlot::new());
    [TOOL_SEARCH, TOOL_EXECUTE]
        .into_iter()
        .filter_map(|name| tools.get(name).map(|f| tool_decl_from_func(f, None)))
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
    let slot_call = slot.clone();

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
        .on_tool_call(move |env, cancel| {
            let func = {
                let g = lock_or_recover(&state);
                if g.enabled {
                    g.tools.get(&env.name).cloned()
                } else {
                    None
                }
            };
            let slot_call = slot_call.clone();
            async move { invoke_oop_tool(func, env, cancel, slot_call).await }
        }))
}

async fn invoke_oop_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    cancel: CancellationToken,
    slot: PluginPeerSlot,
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
    Ok(ToolCallResult {
        text,
        parts,
        state_patch: out.state_patch,
    })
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

fn parse_config_file(path: &Path, raw: &str) -> Result<Value, String> {
    let fmt = ConfigFormat::from_path(path);
    parse_config_str(Some(fmt.as_str()), raw).map_err(|e| {
        if let Some(rest) = e.strip_prefix("invalid JSON5: ") {
            format!("invalid JSON5 in {}: {rest}", path.display())
        } else if let Some(rest) = e.strip_prefix("invalid TOML: ") {
            format!("invalid TOML in {}: {rest}", path.display())
        } else {
            format!("invalid config in {}: {e}", path.display())
        }
    })
}

fn try_load_config_section<T: DeserializeOwned + Default>(
    path: &Path,
    key: &str,
) -> Result<T, String> {
    let raw = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let root = parse_config_file(path, &raw)?;
    match lookup_config_value(&root, key) {
        None => Ok(T::default()),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [{key}] in {}: {e}", path.display())),
    }
}

fn resolve_config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    explicit.map(Path::to_path_buf).or_else(|| {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(dirs::config_dir)
            .unwrap_or_else(|| PathBuf::from(".config"));
        let candidate = base.join("impromptu/config.toml");
        candidate.exists().then_some(candidate)
    })
}

fn policy_for_plugin(cfg_path: Option<&Path>, name: &str) -> Result<PluginPolicyConfig, String> {
    let Some(cfg) = resolve_config_path(cfg_path).filter(|p| p.exists()) else {
        return Ok(PluginPolicyConfig::default());
    };
    let raw = match std::fs::read_to_string(&cfg) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PluginPolicyConfig::default());
        }
        Err(e) => return Err(format!("failed to read {}: {e}", cfg.display())),
    };
    if raw.trim().is_empty() {
        return Ok(PluginPolicyConfig::default());
    }
    let root_val = parse_config_file(&cfg, &raw)?;
    if let Some(root_obj) = root_val.as_object() {
        reject_legacy_plugin_config_keys(root_obj, Some(&cfg))?;
    }
    let section: PluginsConfig = match lookup_config_value(&root_val, "plugins") {
        None => PluginsConfig::default(),
        Some(v) => serde_json::from_value(v.clone())
            .map_err(|e| format!("invalid [plugins] in {}: {e}", cfg.display()))?,
    };
    Ok(section.parse_policies()?.remove(name).unwrap_or_default())
}

fn absolutize_path(p: PathBuf) -> PathBuf {
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p)
    }
}

fn resolve_bare_plugin_exe(prog: &str) -> Option<PathBuf> {
    if prog.contains('/') || prog.contains('\\') {
        return None;
    }
    let has_ext = Path::new(prog).extension().is_some();
    let check_dir = |dir: &Path| -> Option<PathBuf> {
        #[cfg(windows)]
        if !has_ext {
            let exe = dir.join(format!("{prog}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
        let _ = has_ext;
        let p = dir.join(prog);
        p.is_file().then_some(p)
    };
    if let Some(dir) = std::env::var_os(PLUGIN_BIN_DIR_ENV).filter(|v| !v.is_empty()) {
        if let Some(p) = check_dir(Path::new(&dir)) {
            return Some(p);
        }
    }
    let cur = std::env::current_exe().ok();
    let exe_dir = cur.as_deref().and_then(Path::parent);
    let deps_parent = exe_dir
        .filter(|d| d.file_name().is_some_and(|n| n == "deps"))
        .and_then(Path::parent);
    for dir in [exe_dir, deps_parent].into_iter().flatten() {
        if let Some(p) = check_dir(dir) {
            return Some(p);
        }
    }
    if let Some(tdir) = std::env::var_os("CARGO_TARGET_DIR").filter(|v| !v.is_empty()) {
        for profile in ["debug", "release"] {
            if let Some(p) = check_dir(&Path::new(&tdir).join(profile)) {
                return Some(p);
            }
        }
    }
    for key in ["TEST_BINARY", "CARGO_MANIFEST_DIR"] {
        if let Some(val) = std::env::var_os(key).filter(|v| !v.is_empty()) {
            let mut cur = Path::new(&val);
            for _ in 0..5 {
                let Some(dir) = cur.parent() else { break };
                for profile in ["target/debug", "target/release"] {
                    if let Some(p) = check_dir(&dir.join(profile)) {
                        return Some(p);
                    }
                }
                cur = dir;
            }
        }
    }
    if let Some(srcdir) = std::env::var_os("TEST_SRCDIR").filter(|v| !v.is_empty()) {
        let base = match std::env::var_os("TEST_WORKSPACE").filter(|v| !v.is_empty()) {
            Some(w) => Path::new(&srcdir).join(w),
            None => PathBuf::from(&srcdir),
        };
        let mut seeds = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            seeds.push(exe);
        }
        if let Some(tb) = std::env::var_os("TEST_BINARY").filter(|v| !v.is_empty()) {
            let p = Path::new(&tb);
            seeds.push(if p.is_absolute() { p.to_path_buf() } else { base.join(p) });
        }
        let mut roots = Vec::new();
        for seed in seeds {
            for anc in seed.ancestors() {
                if !anc.starts_with(&base) || anc == base {
                    continue;
                }
                for rel in ["state", "agent", "packages", "plugins", "ui"] {
                    let direct = anc.join(rel);
                    if direct.is_dir() && !roots.contains(&direct) {
                        roots.push(direct);
                    }
                    if let Ok(subs) = std::fs::read_dir(anc) {
                        for sub in subs.flatten() {
                            let nested = sub.path().join(rel);
                            if nested.is_dir() && !roots.contains(&nested) {
                                roots.push(nested);
                            }
                        }
                    }
                }
            }
        }
        for root in roots {
            if let Some(p) = check_dir(&root) {
                return Some(p);
            }
            if let Ok(rd) = std::fs::read_dir(root) {
                for ent in rd.flatten() {
                    if ent.path().is_dir() {
                        if let Some(p) = check_dir(&ent.path()) {
                            return Some(p);
                        }
                    }
                }
            }
        }
    }
    None
}

fn find_builtin_plugin_bin(
    env_var: &str,
    cargo_bin_env: Option<&str>,
    bin_name: &str,
) -> Option<PathBuf> {
    if let Ok(raw) = std::env::var(env_var) {
        let p = PathBuf::from(raw.trim());
        if p.is_file() {
            return Some(absolutize_path(p));
        }
    }
    if let Some(k) = cargo_bin_env {
        if let Some(p) = std::env::var_os(k) {
            let pb = PathBuf::from(p);
            if pb.is_file() {
                return Some(absolutize_path(pb));
            }
        }
    }
    resolve_bare_plugin_exe(bin_name)
}

fn is_named_manifest_dir(dir: &Path, plugin_name: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(dir.join("plugin.toml")) else {
        return false;
    };
    parse_config_str(Some("toml"), &raw)
        .ok()
        .and_then(|v| serde_json::from_value::<PluginManifest>(v).ok())
        .is_some_and(|m| m.name.as_deref() == Some(plugin_name))
}

fn find_in_test_srcdir(file_name: &str, parent_filter: Option<&str>) -> Option<PathBuf> {
    let td = std::env::var_os("TEST_SRCDIR")?;
    let mut stack = vec![PathBuf::from(td)];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if p.file_name().and_then(|s| s.to_str()) != Some(file_name) {
                continue;
            }
            if let Some(par) = parent_filter {
                if p.parent().and_then(|d| d.file_name()).and_then(|s| s.to_str()) != Some(par) {
                    continue;
                }
            }
            return Some(absolutize_path(p));
        }
    }
    None
}

fn find_builtin_plugin_dir(plugin_name: &str) -> Option<PathBuf> {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let cwd = std::env::current_dir().ok();
    let sub = format!("packages/{plugin_name}");
    for base in [manifest_dir.as_deref(), cwd.as_deref()].into_iter().flatten() {
        if is_named_manifest_dir(base, plugin_name) {
            return Some(absolutize_path(base.to_path_buf()));
        }
        for anc in base.ancestors().take(3) {
            let cand = anc.join(&sub);
            if is_named_manifest_dir(&cand, plugin_name) {
                return Some(absolutize_path(cand));
            }
        }
    }
    find_in_test_srcdir("plugin.toml", Some(plugin_name))
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .filter(|d| is_named_manifest_dir(d, plugin_name))
}
