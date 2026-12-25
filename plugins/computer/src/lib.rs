//! Standalone, opt-in out-of-process computer-use plugin (`impromptu_computer` /
//! `impromptu-computer`, `distribution = "external-only"`, `default_enabled = false`).
//!
//! Exposes:
//! - [`Computer`] (`group = "computer"`, `kind = "capability"`): backend-agnostic
//!   [`DisplayBackend`] + optional [`AccessibilityBackend`] / [`NavigationBackend`],
//!   [`SessionManager`], Phase 1 direct CDP [`BrowserBackend`], and the six
//!   canonical tools (`computer_session`, `computer_snapshot`,
//!   `computer_screenshot`, `computer_zoom`, `computer_act`, `computer_navigate`).
//! - [`ComputerPolicy`] (`group = "computer_policy"`, `kind = "policy"`):
//!   decoupled `Func`-only guard enforcing URL scheme, two-phase DNS/IP SSRF,
//!   domain allow/deny + read-only `net:<domain>` grants, sensitive-action gates,
//!   monotonic turn `tainted = true`, and rolling `keep_last_screenshots`
//!   pruning on `step.start` (via `state = "meta"` -> `compact: true` ->
//!   `context/compact` over OOP `core::rpc`).

pub mod backend;
pub mod browser;
pub mod config;
pub mod contract;
pub mod coords;
pub mod framing;
pub mod imaging;
pub mod net_grants;
pub mod policy;
pub mod pruning;
pub mod session;

pub use backend::{
    A11yNodeSummary, A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendKind,
    DisplayBackend, HeldInputTracker, KeyModifier, MouseButton, NavigationBackend,
    NavigationOutcome, RawCapture, ResolvedRef, SnapshotOptions, TabInfo, TargetInfo,
    TargetSensitivity,
};
pub use browser::launch::{find_chromium_bin, LaunchOptions, ManagedChromium};
pub use browser::{BrowserBackend, BrowserOpenOptions};
pub use config::{
    resolve_config, resolve_confined_profile_dir, validate_profile_name, ComputerConfig,
    ComputerPolicyConfig, ConfigResolveInput, ResolvedConfig, DEFAULT_KEEP_LAST_SCREENSHOTS,
    GROUP_COMPUTER, GROUP_COMPUTER_POLICY, PLUGIN_NAME, PLUGIN_VERSION,
};
pub use contract::{
    find_forbidden_schema_keywords, policy_callbacks, sanitize_gemini_schema, ActArgs, ActKind,
    CompactParams, CompactResult, ControlAction, NavigateAction, NavigateArgs, ScreenshotArgs,
    SessionAction, SessionArgs, SessionControlParams, SessionMode, SessionState,
    SessionsListParams, SnapshotArgs, ZoomArgs, ALL_TOOL_NAMES, COMPUTER_BIN_NAME,
    EVENT_STEP_START, EVENT_TOOL_CALL, EVENT_TOOL_DONE, METHOD_COMPUTER_CONTROL,
    METHOD_COMPUTER_SESSIONS, METHOD_CONTEXT_COMPACT, NETWORK_BLOCKED_PREFIX,
    POLICY_BLOCKED_PREFIX, RPC_VERSION, STATE_KEY_TAINT_PENDING, TOOL_COMPUTER_ACT,
    TOOL_COMPUTER_NAVIGATE,
    TOOL_COMPUTER_SCREENSHOT, TOOL_COMPUTER_SESSION, TOOL_COMPUTER_SNAPSHOT, TOOL_COMPUTER_ZOOM,
};
pub use coords::{
    CoordSpace, DisplayGeometry, LogicalPoint, NormPoint, NormRect, PixelPoint, PixelRect,
    ZoomRegion, NORM_MAX,
};
pub use framing::{
    generate_nonce, sanitize_untrusted_text, scrub_url_for_display, wrap_untrusted_content,
    wrap_untrusted_with_nonce, FramedContent, UNTRUSTED_TAG,
};
pub use imaging::{
    crop_rgba, decode_png_base64, decode_png_bytes, draw_cursor_overlay, encode_png_bytes,
    fit_dimensions, render_frame, EncodedFrame, ImageEncoding, RenderOptions,
};
pub use net_grants::{
    evaluate_grant_rows, net_deny_matches_target, net_grant_covers_target,
    normalize_net_grant_target, NetGrantEffect, NetGrantResolver, NetGrantRow, NetGrantVerdict,
};
pub use policy::{
    canonical_ip_addr, check_resolved_ip, is_metadata_host, is_metadata_ip,
    is_private_or_loopback_host, is_private_or_loopback_ip, is_untrusted_url,
    tool_done_observed_untrusted, CheckedUrl, ComputerPolicy, DnsResolver, PolicyHandle,
    SystemDnsResolver, UrlCheckContext,
};
pub use pruning::{
    count_computer_inline_frames, count_inline_parts_in_tool_done, is_computer_screenshot_tool,
    prune_computer_screenshots, PruneOutcome, SCREENSHOT_TOOL_NAMES,
};
pub use session::{
    BackendFactory, BackendOpenRequest, CallContext, DefaultBackendFactory, SessionManager,
    SessionSummary, SessionsListResult, ToolOutcome,
};

use impromptu_core::config::{opt_trimmed, parse_toml_str};
use impromptu_core::contracts::{ContextContractExt, PluginGroupKind};
use impromptu_core::plugin::{
    env_or_process, find_builtin_plugin_bin, find_builtin_plugin_dir, plugin_spec_from_manifest,
    policy_for_plugin, ConfigReloadParams, ConfigReloadResult, EventParams, PluginManifest,
    PluginPeerSlot, PluginSpec, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD, RPC_METHODS_METHOD,
};
use impromptu_core::{
    lock_or_recover, Context, EntityScope, Func, Input, Output, Plugin, PluginContractMeta,
};
use impromptu_turn::plugin::{contract_method_spec, tool_decl_from_func, PluginBuilder};
use impromptu_turn::{
    ContextTurnExt, DoorClass, FuncToolExt, InputTurnExt, OutputTurnExt, StatePatch,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

/// Embedded `plugins/computer/plugin.toml` manifest.
pub const COMPUTER_PLUGIN_TOML: &str = include_str!("../plugin.toml");

const IDLE_REAP_INTERVAL: Duration = Duration::from_secs(15);

/// Capability `core::Plugin` (`"computer"`) exposing the six canonical
/// computer-use tools backed by [`SessionManager`].
#[derive(Clone)]
pub struct Computer {
    manager: SessionManager,
    enabled: Arc<AtomicBool>,
    stop: CancellationToken,
    host_principal: Arc<Mutex<Option<String>>>,
}

impl Default for Computer {
    fn default() -> Self {
        Self::new(
            ComputerConfig::default(),
            None,
            PolicyHandle::default(),
        )
    }
}

impl Computer {
    pub fn new(
        config: ComputerConfig,
        state_dir: Option<PathBuf>,
        policy: PolicyHandle,
    ) -> Self {
        Self::from_manager(SessionManager::new(config, state_dir, policy))
    }

    pub fn from_manager(manager: SessionManager) -> Self {
        Self {
            manager,
            enabled: Arc::new(AtomicBool::new(true)),
            stop: CancellationToken::new(),
            host_principal: Arc::new(Mutex::new(None)),
        }
    }

    pub fn manager(&self) -> &SessionManager {
        &self.manager
    }

    pub fn policy(&self) -> &PolicyHandle {
        self.manager.policy()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    fn require_enabled(&self) -> Result<(), String> {
        if self.is_enabled() {
            Ok(())
        } else {
            Err("computer plugin group is disabled (set plugins.computer.enabled = true)".into())
        }
    }

    fn require_policy_for(&self, op: &str) -> Result<(), String> {
        if self.policy().is_enabled() || self.manager.config().allow_without_policy {
            Ok(())
        } else {
            Err(format!(
                "{POLICY_BLOCKED_PREFIX} E_POLICY_DISABLED: '{op}' refused because \
                 plugins.computer_policy is disabled (set plugins.computer_policy.enabled = true, \
                 or explicitly set plugins.computer.allow_without_policy = true)"
            ))
        }
    }

    fn call_ctx(&self, inp: &Input) -> CallContext {
        let trusted_principal = inp.ctx().and_then(|c| {
            c.trusted()
                .get("principal")
                .and_then(Value::as_str)
                .and_then(|s| opt_trimmed(Some(s)))
        });
        let principal = trusted_principal
            .or_else(|| lock_or_recover(&self.host_principal).clone());
        let cancel = match inp.ctx() {
            Some(c) => c.cancel.child_token(),
            None => self.stop.child_token(),
        };
        CallContext {
            principal,
            turn: inp.turn(),
            cancel,
        }
    }

    /// Returns the six canonical `computer_*` tool [`Func`]s.
    pub fn funcs(&self) -> Vec<Func> {
        let c_sess = self.clone();
        let c_snap = self.clone();
        let c_shot = self.clone();
        let c_zoom = self.clone();
        let c_act = self.clone();
        let c_nav = self.clone();

        vec![
            Func::tool_typed_with_door(
                "computer_session",
                "Open, inspect, pause, take over, resume, list, or close a computer-use session (isolated ephemeral browser by default; persistent profile and opt-in CDP attach supported).",
                DoorClass::TwoWay,
                move |args: SessionArgs, inp: Input| {
                    let c = c_sess.clone();
                    async move {
                        c.require_enabled()?;
                        if !matches!(
                            args.action,
                            SessionAction::List | SessionAction::Status | SessionAction::Close
                        ) {
                            c.require_policy_for(TOOL_COMPUTER_SESSION)?;
                        }
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_session(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
            Func::tool_typed_with_door(
                "computer_snapshot",
                "Capture a compact, bounded @eN accessibility tree snapshot of the active session wrapped in nonced untrusted-content delimiters.",
                DoorClass::Read,
                move |args: SnapshotArgs, inp: Input| {
                    let c = c_snap.clone();
                    async move {
                        c.require_enabled()?;
                        c.require_policy_for(TOOL_COMPUTER_SNAPSHOT)?;
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_snapshot(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
            Func::tool_typed_with_door(
                "computer_screenshot",
                "Capture a downscaled inline screenshot (with optional cursor overlay) mapped to the normalized 0..1000 coordinate grid.",
                DoorClass::Read,
                move |args: ScreenshotArgs, inp: Input| {
                    let c = c_shot.clone();
                    async move {
                        c.require_enabled()?;
                        c.require_policy_for(TOOL_COMPUTER_SCREENSHOT)?;
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_screenshot(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
            Func::tool_typed_with_door(
                "computer_zoom",
                "Crop a full-resolution inline screenshot region from normalized 0..1000 coordinates and return a zoom_id for follow-up crop-relative actions.",
                DoorClass::Read,
                move |args: ZoomArgs, inp: Input| {
                    let c = c_zoom.clone();
                    async move {
                        c.require_enabled()?;
                        c.require_policy_for(TOOL_COMPUTER_ZOOM)?;
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_zoom(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
            Func::tool_typed_with_door(
                "computer_act",
                "Perform a pointer, keyboard, scroll, or wait action by @eN ref or normalized 0..1000 (x, y) coordinates (screen or zoom space) with post-action settle and held-input cleanup.",
                DoorClass::TwoWay,
                move |args: ActArgs, inp: Input| {
                    let c = c_act.clone();
                    async move {
                        c.require_enabled()?;
                        c.require_policy_for(TOOL_COMPUTER_ACT)?;
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_act(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
            Func::tool_typed_with_door(
                "computer_navigate",
                "Navigate the active browser session (goto, back, forward, reload) or manage tabs (list_tabs, new_tab, switch_tab, close_tab).",
                DoorClass::TwoWay,
                move |args: NavigateArgs, inp: Input| {
                    let c = c_nav.clone();
                    async move {
                        c.require_enabled()?;
                        c.require_policy_for(TOOL_COMPUTER_NAVIGATE)?;
                        let ctx = c.call_ctx(&inp);
                        let out = c.manager.handle_navigate(args, &ctx).await?;
                        Ok(outcome_to_output(out, c.policy().is_enabled()))
                    }
                },
            ),
        ]
    }
}

impl Plugin for Computer {
    fn name(&self) -> &str {
        GROUP_COMPUTER
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.declare_plugin_contract(
            PluginContractMeta::new(GROUP_COMPUTER, EntityScope::Agent)
                .kind(PluginGroupKind::Capability)
                .binary(COMPUTER_BIN_NAME),
        );
        for func in self.funcs() {
            ctx.func(func);
        }
        Ok(())
    }
}

fn outcome_to_output(outcome: ToolOutcome, policy_enabled: bool) -> Output {
    let mut out = Output::text(outcome.text);
    if !outcome.parts.is_empty() {
        out = out.with_parts(outcome.parts);
    }
    // In-process callers get immediate monotonic taint on the tool Output; OOP
    // callers also persist `computer.taint_pending` in `ToolCallResult.state_patch`
    // and receive `StatePatch { tainted: Some(true) }` on `tool.done` / `step.start`.
    if policy_enabled && outcome.untrusted {
        out = out.with_patch(StatePatch {
            tainted: Some(true),
            ..StatePatch::default()
        });
        out.state_patch
            .insert(STATE_KEY_TAINT_PENDING.to_string(), Some(Value::Bool(true)));
    }
    out
}

#[derive(Clone)]
struct OopRuntime {
    computer: Computer,
    explicit_cfg_path: Option<PathBuf>,
    env: BTreeMap<String, String>,
    host_paths: Arc<Mutex<(Option<PathBuf>, Option<PathBuf>)>>,
    injected_grants: bool,
}

impl OopRuntime {
    fn new(
        explicit_cfg_path: Option<PathBuf>,
        env: BTreeMap<String, String>,
        factory: Arc<dyn BackendFactory>,
        grants: Option<NetGrantResolver>,
        stop: CancellationToken,
    ) -> Self {
        let injected_grants = grants.is_some();
        let policy = match grants {
            Some(g) => PolicyHandle::default().with_grants(g),
            None => PolicyHandle::default(),
        };
        let manager = SessionManager::with_factory(
            ComputerConfig::default(),
            None,
            policy,
            factory,
        );
        let computer = Computer {
            manager,
            enabled: Arc::new(AtomicBool::new(true)),
            stop,
            host_principal: Arc::new(Mutex::new(None)),
        };
        Self {
            computer,
            explicit_cfg_path,
            env,
            host_paths: Arc::new(Mutex::new((None, None))),
            injected_grants,
        }
    }

    fn env_path(&self, key: &str) -> Option<PathBuf> {
        env_or_process(&self.env, key)
            .and_then(|s| opt_trimmed(Some(&s)))
            .map(PathBuf::from)
    }
}

fn build_plugin(rt: OopRuntime, slot: PluginPeerSlot) -> PluginBuilder {
    let tool_funcs = rt.computer.funcs();
    let all_tool_decls: Vec<_> = tool_funcs
        .iter()
        .map(|f| {
            let mut d = tool_decl_from_func(f, None);
            sanitize_gemini_schema(&mut d.parameters);
            d
        })
        .collect();
    let all_callbacks = policy_callbacks();

    let rt_hello = rt.clone();
    let decls_hello = all_tool_decls.clone();
    let cbs_hello = all_callbacks.clone();

    let rt_reload = rt.clone();
    let decls_reload = all_tool_decls.clone();
    let cbs_reload = all_callbacks.clone();

    let rt_ev = rt.clone();
    let rt_compact = rt.clone();
    let rt_list = rt.clone();
    let rt_ctrl = rt;

    let mut builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .config::<ComputerConfig>()
        .has_background_source(false)
        .callbacks(all_callbacks);

    for func in tool_funcs {
        builder = builder.tool_func(func);
    }

    builder
        .on_hello(move |hello, reply, _peer| {
            let cfg_path = rt_hello
                .explicit_cfg_path
                .clone()
                .or(hello.host.config_path.clone())
                .or_else(|| rt_hello.env_path("IMP_CONFIG_PATH"));
            let host_state_dir = hello
                .host
                .state_dir
                .clone()
                .or_else(|| rt_hello.env_path("IMP_STATE_DIR"));
            let resolved = resolve_config(ConfigResolveInput {
                cfg_path: cfg_path.as_deref(),
                host_state_dir: host_state_dir.as_deref(),
                plugin_config: &hello.config,
                group_configs: &hello.group_configs,
            })
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;

            *lock_or_recover(&rt_hello.host_paths) = (cfg_path, host_state_dir);
            *lock_or_recover(&rt_hello.computer.host_principal) =
                opt_trimmed(hello.host.principal.as_deref());
            if !rt_hello.injected_grants {
                let resolver = NetGrantResolver::from_host_and_env(
                    hello.host.principal.as_deref(),
                    hello.host.store_target.as_deref(),
                    &rt_hello.env,
                );
                rt_hello.computer.policy().set_grants(resolver);
            }

            rt_hello.computer.set_enabled(resolved.computer_enabled);
            rt_hello
                .computer
                .policy()
                .update(resolved.policy_enabled, resolved.policy);
            rt_hello
                .computer
                .manager()
                .set_config_sync(resolved.computer, resolved.state_dir);

            reply.tools = if resolved.computer_enabled {
                decls_hello.clone()
            } else {
                Vec::new()
            };
            reply.events = if resolved.policy_enabled {
                cbs_hello.clone()
            } else {
                Vec::new()
            };
            Ok(())
        })
        .on_config_reload(move |params: ConfigReloadParams| {
            let rt = rt_reload.clone();
            let decls = decls_reload.clone();
            let cbs = cbs_reload.clone();
            async move {
                let (cfg_path, host_state_dir) = {
                    let g = lock_or_recover(&rt.host_paths);
                    (
                        g.0.clone()
                            .or_else(|| rt.explicit_cfg_path.clone())
                            .or_else(|| rt.env_path("IMP_CONFIG_PATH")),
                        g.1.clone().or_else(|| rt.env_path("IMP_STATE_DIR")),
                    )
                };
                let resolved = resolve_config(ConfigResolveInput {
                    cfg_path: cfg_path.as_deref(),
                    host_state_dir: host_state_dir.as_deref(),
                    plugin_config: &params.config,
                    group_configs: &params.group_configs,
                })
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;

                rt.computer.set_enabled(resolved.computer_enabled);
                rt.computer
                    .policy()
                    .update(resolved.policy_enabled, resolved.policy);
                rt.computer
                    .manager()
                    .apply_config(resolved.computer, resolved.state_dir)
                    .await;
                if !resolved.computer_enabled {
                    rt.computer.manager().shutdown_all().await;
                }

                let mut active_groups = Vec::new();
                if resolved.computer_enabled {
                    active_groups.push(GROUP_COMPUTER.to_string());
                }
                if resolved.policy_enabled {
                    active_groups.push(GROUP_COMPUTER_POLICY.to_string());
                }
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: if resolved.computer_enabled {
                        decls
                    } else {
                        Vec::new()
                    },
                    events: if resolved.policy_enabled {
                        cbs
                    } else {
                        Vec::new()
                    },
                })
            }
        })
        .on_event_handle_with_trusted(
            move |ev: EventParams, trusted: BTreeMap<String, Value>| {
                let policy = rt_ev.computer.policy().clone();
                async move {
                    policy
                        .handle_rpc_event(ev, &trusted)
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))
                }
            },
        )
        .rpc_method(METHOD_CONTEXT_COMPACT, move |params: CompactParams| {
            let policy = rt_compact.computer.policy().clone();
            async move { Ok(policy.handle_compact(params)) }
        })
        .rpc_method(
            METHOD_COMPUTER_SESSIONS,
            move |_params: SessionsListParams| {
                let mgr = rt_list.computer.manager().clone();
                async move {
                    mgr.reap_idle(None).await;
                    Ok(SessionsListResult {
                        sessions: mgr.list_summaries(),
                    })
                }
            },
        )
        .rpc_method(
            METHOD_COMPUTER_CONTROL,
            move |params: SessionControlParams| {
                let mgr = rt_ctrl.computer.manager().clone();
                async move {
                    mgr.control(
                        Some(&params.session_id),
                        params.action,
                        params.reason.as_deref(),
                        params.actor.as_deref(),
                    )
                    .await
                    .map_err(|e| {
                        let code = if e.starts_with(POLICY_BLOCKED_PREFIX) {
                            RpcErrorCode::Forbidden
                        } else {
                            RpcErrorCode::InvalidParams
                        };
                        RpcError::new(code, e)
                    })
                }
            },
        )
}

/// Builds the default [`PluginBuilder`] for `impromptu-computer`.
pub fn plugin_builder() -> PluginBuilder {
    let slot = PluginPeerSlot::new();
    let rt = OopRuntime::new(
        None,
        BTreeMap::new(),
        Arc::new(DefaultBackendFactory),
        None,
        slot.stop.clone(),
    );
    build_plugin(rt, slot)
}

/// Builds a [`PluginBuilder`] with an explicit config path and per-plugin env map.
pub fn plugin_builder_with_env(
    cfg_path: Option<&Path>,
    env: &BTreeMap<String, String>,
) -> PluginBuilder {
    let slot = PluginPeerSlot::new();
    let rt = OopRuntime::new(
        cfg_path.map(Path::to_path_buf),
        env.clone(),
        Arc::new(DefaultBackendFactory),
        None,
        slot.stop.clone(),
    );
    build_plugin(rt, slot)
}

/// Returns all typed JSON-RPC [`MethodSpec`]s served by `impromptu-computer`.
pub fn computer_plugin_methods() -> Vec<MethodSpec> {
    let mut specs: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        METHOD_EVENT_HANDLE,
        RPC_METHODS_METHOD,
        RPC_CANCEL_METHOD,
    ]
    .into_iter()
    .map(|m| {
        contract_method_spec(m).unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<CompactParams, CompactResult>(METHOD_CONTEXT_COMPACT),
        MethodSpec::rpc::<SessionsListParams, SessionsListResult>(METHOD_COMPUTER_SESSIONS),
        MethodSpec::rpc::<SessionControlParams, SessionSummary>(METHOD_COMPUTER_CONTROL),
    ]);
    specs.sort_by(|a, b| a.method.cmp(&b.method));
    specs
}

pub fn computer_host_methods() -> Vec<MethodSpec> {
    Vec::new()
}

pub fn methods() -> Vec<MethodSpec> {
    computer_plugin_methods()
}

fn spawn_idle_reaper(
    manager: SessionManager,
    stop: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let ttl_secs = manager.config().idle_ttl_secs;
            let interval = Duration::from_secs(ttl_secs.max(1)).min(IDLE_REAP_INTERVAL);
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = tokio::time::sleep(interval) => {
                    let _ = manager.reap_idle(None).await;
                }
            }
        }
    })
}

async fn serve_runtime_io<R, W>(
    rt: OopRuntime,
    slot: PluginPeerSlot,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let manager = rt.computer.manager().clone();
    let stop = slot.stop.clone();
    let reaper = spawn_idle_reaper(manager.clone(), stop.clone());
    let res = build_plugin(rt, slot).serve_io(reader, writer).await;
    stop.cancel();
    let _ = reaper.await;
    manager.shutdown_all().await;
    res
}

/// Runs the `impromptu-computer` NDJSON RPC server over arbitrary async I/O,
/// guaranteeing full session/PGID teardown on `plugin/shutdown` or EOF.
pub async fn run_plugin_io<R, W>(reader: R, writer: W) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    run_plugin_io_with_env(reader, writer, &BTreeMap::new()).await
}

/// Runs the `impromptu-computer` NDJSON RPC server with a caller-supplied env map.
pub async fn run_plugin_io_with_env<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = PluginPeerSlot::new();
    let rt = OopRuntime::new(
        None,
        env.clone(),
        Arc::new(DefaultBackendFactory),
        None,
        slot.stop.clone(),
    );
    serve_runtime_io(rt, slot, reader, writer).await
}

/// Runs the `impromptu-computer` NDJSON RPC server with an injected
/// [`BackendFactory`] and optional [`NetGrantResolver`] (for hermetic tests
/// and custom backend composition).
pub async fn run_plugin_io_with_factory<R, W>(
    reader: R,
    writer: W,
    env: &BTreeMap<String, String>,
    factory: Arc<dyn BackendFactory>,
    grants: Option<NetGrantResolver>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let slot = PluginPeerSlot::new();
    let rt = OopRuntime::new(None, env.clone(), factory, grants, slot.stop.clone());
    serve_runtime_io(rt, slot, reader, writer).await
}

/// Runs the standalone `impromptu-computer` stdio NDJSON RPC server, reaping
/// all managed Chromium process groups and ephemeral profiles on shutdown.
pub async fn run_stdio_plugin(cfg_path: Option<&Path>) -> Result<(), String> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let slot = PluginPeerSlot::new();
    let stop = slot.stop.clone();
    impromptu_core::child::arm_parent_death_signal(&stop);
    let _sig = impromptu_core::child::spawn_signal_shutdown(&stop);
    let rt = OopRuntime::new(
        cfg_path.map(Path::to_path_buf),
        env,
        Arc::new(DefaultBackendFactory),
        None,
        stop.clone(),
    );
    let manager = rt.computer.manager().clone();
    let reaper = spawn_idle_reaper(manager.clone(), stop.clone());
    let res = build_plugin(rt, slot).serve_stdio().await;
    stop.cancel();
    let _ = reaper.await;
    manager.shutdown_all().await;
    res
}

pub fn find_computer_bin() -> Option<PathBuf> {
    find_builtin_plugin_bin(
        "IMP_COMPUTER_BIN",
        Some("CARGO_BIN_EXE_impromptu-computer"),
        COMPUTER_BIN_NAME,
    )
}

pub fn find_computer_plugin_dir() -> Option<PathBuf> {
    find_builtin_plugin_dir(PLUGIN_NAME)
}

/// Builds a [`PluginSpec`] when `plugins.computer` is explicitly enabled
/// (`default_enabled = false`).
pub fn builtin_plugin_spec(cfg_path: Option<&Path>) -> Option<PluginSpec> {
    let mut policy = policy_for_plugin(cfg_path, PLUGIN_NAME).ok()?;
    if policy.enabled != Some(true) {
        return None;
    }
    let has_env_bin = std::env::var_os("IMP_COMPUTER_BIN").is_some_and(|v| !v.is_empty());
    let use_inproc = policy.cmd.is_none()
        && !has_env_bin
        && impromptu_core::plugin::has_builtin_plugin(PLUGIN_NAME);
    let bin = if policy.cmd.is_some() || use_inproc {
        None
    } else {
        Some(find_computer_bin()?)
    };
    policy.grant_manifest = true;
    let manifest: PluginManifest = parse_toml_str(COMPUTER_PLUGIN_TOML).ok()?;
    let root_dir = find_computer_plugin_dir()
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
