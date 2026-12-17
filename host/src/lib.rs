//! `impromptu_host`: agent turn/model/tool contracts, out-of-process plugin supervision,
//! JSON-RPC transport, configuration, subprocess isolation, and untrusted-input guards.

use std::sync::Arc;

pub mod config;
pub mod plugin;
pub mod process;
pub mod remote;
pub mod rpc;
pub mod spill;
pub mod tools;
pub mod turn;

pub use tools::*;
pub use turn::*;

/// Returns `Err(msg.into())` when `cond` is `true`, otherwise `Ok(())`.
#[inline]
pub fn err_if(cond: bool, msg: impl Into<String>) -> Result<(), String> {
    if cond { Err(msg.into()) } else { Ok(()) }
}

/// Parses a colon-separated (or JSON array) string into trimmed non-empty strings.
pub fn parse_env_string_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.starts_with('[') {
        if let Ok(vec) = serde_json::from_str::<Vec<String>>(trimmed) {
            return vec;
        }
    }
    trimmed
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Parses a colon-separated (or JSON array) environment variable into trimmed non-empty strings.
pub fn env_string_list(key: &str) -> Option<Vec<String>> {
    std::env::var(key).ok().map(|raw| parse_env_string_list(&raw))
}

pub(crate) use impromptu_core::{
    emit, lock_or_recover, matches_event, matches_event_pattern, Context, Event, EventQueue, Func,
    Input, Output, Plugin, StateFn,
};

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}

pub(crate) fn inp(
    name: &str,
    kind: &str,
    turn: u64,
    payload: serde_json::Value,
    ctx: Arc<Context>,
) -> Input {
    Input::new(name, Event::new(kind, payload), turn).with_ctx(ctx)
}

pub use plugin::contracts::{
    detect_undeclared_emits_in_callback, detect_undeclared_emits_in_callback_scoped,
    event_pattern_matches, ContextContractExt, DisabledPluginGroups, EntityScope, FuncContract,
    FuncContractExt, PluginContractMeta, KERNEL_EVENT_TOPICS, TRACE_CONTRACT_UNDECLARED_EMIT,
};

/// Stamps canonical contract metadata (`description`, `emits`, `state_keys`, `requires`) onto a
/// [`Func`] (`Func.ext` typed [`FuncContract`] + JSON `meta` fields).
pub fn annotate_contract(
    func: Func,
    description: &str,
    emits: &[&str],
    state_reads: &[&str],
    state_writes: &[&str],
    requires: &[&str],
) -> Func {
    annotate_contract_with_lifecycle(
        func,
        description,
        emits,
        &[],
        state_reads,
        state_writes,
        requires,
    )
}

/// Stamps canonical contract metadata including `lifecycle_emits` (observability / hook-point
/// broadcasts that do not require an enabled subscriber) onto a [`Func`].
pub fn annotate_contract_with_lifecycle(
    func: Func,
    description: &str,
    emits: &[&str],
    lifecycle_emits: &[&str],
    state_reads: &[&str],
    state_writes: &[&str],
    requires: &[&str],
) -> Func {
    func.with_contract(description, emits, state_reads, state_writes, requires)
        .with_lifecycle_emits(lifecycle_emits)
}

struct TurnForkInstalled;

struct HostUiRendererHook;

impl UiRendererHook for HostUiRendererHook {
    fn resolve<'a>(
        &self,
        name: &str,
        declared: Option<&str>,
        lookup: &mut dyn FnMut(&str) -> Option<&'a str>,
    ) -> Option<String> {
        plugin::resolve_tool_ui_renderer(name, declared, lookup)
    }
}

/// Idempotently install `impromptu_host` hooks (`TurnDirective::merge`, [`TurnForkHook`],
/// tool `ui_renderer` resolution, and baseline [`DefaultTaintAuthorizer`]) onto `ctx`.
pub fn install_host_hooks(ctx: &mut Context) {
    if !ctx.extensions.contains::<TurnForkInstalled>() {
        ctx.extensions.insert(TurnForkInstalled);
        ctx.register_ext_merger::<TurnDirective>(TurnDirective::merge);
        ctx.on_fork(Arc::new(TurnForkHook));
        let fmt: impromptu_core::TraceFormatter = Arc::new(|inp, res, ms| {
            serde_json::json!({
                "input": turn::turn_input_to_json(inp),
                "output": turn::turn_output_result_to_json(res),
                "ms": ms,
            })
        });
        ctx.extensions.insert(fmt);
        ctx.declare_plugin_contract(
            PluginContractMeta::new("host_tools", EntityScope::Agent)
                .kind(plugin::PluginGroupKind::Capability)
                .pinned(true)
                .binary("host")
                .description("Host tool execution & authorization lifecycle dispatch")
                .lifecycle_emits(&["tool.call", "tool.done"]),
        );
    }
    if !ctx.extensions.contains::<Arc<dyn UiRendererHook>>() {
        let hook: Arc<dyn UiRendererHook> = Arc::new(HostUiRendererHook);
        ctx.extensions.insert(hook);
    }
    if !ctx.extensions.contains::<Arc<dyn ToolAuthorizer>>() {
        let auth: Arc<dyn ToolAuthorizer> = Arc::new(DefaultTaintAuthorizer);
        ctx.extensions.insert(auth);
    }
}
