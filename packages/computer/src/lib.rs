//! Standalone, opt-in out-of-process computer-use plugin (`impromptu_computer` /
//! `impromptu-computer`, `distribution = "external-only"`, `default_enabled = false`).
//!
//! Exposes:
//! - [`Computer`] (`group = "computer"`, `kind = "capability"`): backend-agnostic
//!   [`DisplayBackend`] + optional [`AccessibilityBackend`] / [`NavigationBackend`]
//!   / [`WindowBackend`], [`SessionManager`], direct CDP [`BrowserBackend`],
//!   isolated Linux virtual [`DesktopBackend`], and the six canonical tools
//!   (`computer_session`, `computer_snapshot`, `computer_screenshot`,
//!   `computer_zoom`, `computer_act`, `computer_navigate`).
//! - [`ComputerPolicy`] (`group = "computer_policy"`, `kind = "policy"`):
//!   decoupled `Func`-only guard enforcing URL scheme, two-phase DNS/IP SSRF,
//!   domain allow/deny + read-only `net:<domain>` grants, sensitive-action gates,
//!   monotonic turn `tainted = true`, and rolling `keep_last_screenshots`
//!   pruning on `step.start` (via `state = "meta"` -> `compact: true` ->
//!   `context/compact` over OOP `core::rpc`).
//! - [`ComputerHost`] (`group = "computer_host"`, `kind = "capability"`,
//!   `default_enabled = false`, `requires = ["computer", "computer_policy"]`):
//!   separately gated native macOS and Linux host-desktop driver exposing the
//!   `DoorClass::OneWay` `computer_host_open` tool with app/window scoping,
//!   single-use human approval verification, physical-input contention yield,
//!   emergency stop/revoke (`computer/host_stop`), and idle auto-pause/close.

pub mod adapter;
pub mod backend;
pub mod browser;
mod command_handlers;
pub mod config;
pub mod contract;
pub mod coords;
pub mod desktop;
pub mod framing;
pub mod host;
pub mod imaging;
mod local_io;
pub mod net_grants;
pub mod policy;
pub mod pruning;
pub mod rendezvous;
pub mod session;

pub use adapter::{
    build_gemini_computer_use_decl, is_gemini_native_computer_fn, translate_gemini_computer_call,
    TranslatedNativeCall, DEFAULT_NATIVE_SCROLL_PX, GEMINI_NATIVE_COMPUTER_FNS,
};
pub use backend::{
    A11yNodeSummary, A11ySnapshot, AccessibilityBackend, BackendCapabilities, BackendKind,
    DisplayBackend, HeldInputTracker, HostControl, KeyModifier, MouseButton, NavigationBackend,
    NavigationOutcome, RawCapture, ResolvedRef, SnapshotOptions, TabInfo, TargetInfo,
    TargetSensitivity, WindowBackend, WindowInfo,
};
pub use browser::launch::{find_chromium_bin, LaunchOptions, ManagedChromium};
pub use browser::{BrowserBackend, BrowserOpenOptions};
pub use command_handlers::{
    register_computer_command_handlers, ComputerApprovalDecideHandler,
    ComputerCommandRuntime, ComputerSessionA11yHandler, ComputerSessionActionHandler,
    ComputerSessionRefreshFrameHandler, ComputerSessionStopHandler, ComputerSessionsListHandler,
    OP_COMPUTER_APPROVAL_DECIDE, OP_COMPUTER_SESSIONS_LIST, OP_COMPUTER_SESSION_A11Y,
    OP_COMPUTER_SESSION_ACTION, OP_COMPUTER_SESSION_REFRESH_FRAME, OP_COMPUTER_SESSION_STOP,
};
pub use config::{
    resolve_config, resolve_confined_profile_dir, validate_profile_name, ComputerConfig,
    ComputerHostConfig, ComputerPolicyConfig, ConfigResolveInput, ResolvedConfig,
    DEFAULT_HOST_IDLE_CLOSE_SECS, DEFAULT_HOST_IDLE_PAUSE_SECS, DEFAULT_KEEP_LAST_SCREENSHOTS,
    GROUP_COMPUTER, GROUP_COMPUTER_HOST, GROUP_COMPUTER_POLICY, PLUGIN_NAME, PLUGIN_VERSION,
};
pub use contract::{
    find_forbidden_schema_keywords, policy_callbacks, sanitize_gemini_schema, ActArgs, ActKind,
    ActionLogEntry, BrowserProbeStatus, CompactParams, CompactResult, ControlAction, DesktopDriver,
    StatePatch,
    DesktopProbeStatus, HostDriver, HostOpenArgs, HostProbeStatus, HostScope, HostStopParams,
    HostStopResult, LiveA11yParams, LiveA11yResult, LiveFrameParams, LiveFrameResult,
    NavigateAction, NavigateArgs, SafetyDecision, ScreenshotArgs,
    SessionAction, SessionArgs, SessionControlParams, SessionMode, SessionState,
    SessionsListParams, SetupProbeParams, SetupProbeResult, SnapshotArgs, TakeoverInputKind,
    TakeoverInputParams, TakeoverInputResult, ZoomArgs, ALL_TOOL_NAMES, COMPUTER_BIN_NAME,
    COMPUTER_TOOL_NAMES, ERR_APPROVAL_REQUIRED, ERR_BACKEND_UNAVAILABLE, ERR_HUMAN_ONLY,
    ERR_HUMAN_TAKEOVER, ERR_OS_PERMISSION_DENIED, ERR_PAUSED_TAKEOVER, ERR_POLICY_DISABLED,
    ERR_SCOPE_MISMATCH, ERR_STALE_FRAME, ERR_SUBAGENT_FORBIDDEN, EVENT_STEP_START, EVENT_TOOL_CALL,
    EVENT_TOOL_DONE, METHOD_COMPUTER_A11Y, METHOD_COMPUTER_CONTROL, METHOD_COMPUTER_FRAME,
    METHOD_COMPUTER_HOST_STOP, METHOD_COMPUTER_SESSIONS, METHOD_COMPUTER_SETUP_PROBE,
    METHOD_COMPUTER_TAKEOVER_INPUT, METHOD_CONTEXT_COMPACT, NETWORK_BLOCKED_PREFIX,
    POLICY_BLOCKED_PREFIX, RPC_VERSION, STATE_KEY_TAINT_PENDING, TOOL_COMPUTER_ACT,
    TOOL_COMPUTER_HOST_OPEN, TOOL_COMPUTER_NAVIGATE, TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_SESSION, TOOL_COMPUTER_SNAPSHOT, TOOL_COMPUTER_ZOOM,
};
pub use coords::{
    CoordSpace, DisplayGeometry, LogicalPoint, NormPoint, NormRect, PixelPoint, PixelRect,
    ZoomRegion, NORM_MAX,
};
pub use desktop::{
    enforce_namespace_mode, find_grim_bin, find_wayland_compositor_bin, find_wtype_bin,
    find_xvfb_bin, probe_desktop, DesktopBackend, DesktopOpenOptions, DesktopTransport,
};
pub use framing::{
    generate_nonce, sanitize_untrusted_text, scrub_url_for_display, wrap_untrusted_content,
    wrap_untrusted_with_nonce, FramedContent, UNTRUSTED_TAG,
};
pub use host::{
    probe_host, HostBackend, HostCaptureFrame, HostCaptureTarget, HostOpenOptions,
    HostPlatformDriver,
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
    canonical_ip_addr, check_resolved_ip, is_clipboard_chord, is_metadata_host, is_metadata_ip,
    is_private_or_loopback_host, is_private_or_loopback_ip, is_untrusted_url,
    tool_done_observed_untrusted, CheckedUrl, ComputerPolicy, DnsResolver, PolicyHandle,
    SystemDnsResolver, UrlCheckContext,
};
pub use pruning::{
    count_computer_inline_frames, count_inline_parts_in_tool_done, is_computer_screenshot_tool,
    prune_computer_screenshots, PruneOutcome, SCREENSHOT_TOOL_NAMES,
};
pub use rendezvous::{
    canonical_store_target, discover_confined_leases, fnv1a_64_hex, is_valid_session_id,
    mint_session_id, resolve_rendezvous_root, SessionLease, SessionRendezvousHandle,
    MAX_RENDEZVOUS_SUN_PATH, RENDEZVOUS_SUFFIX_LEN,
};
pub use session::{
    BackendFactory, BackendOpenRequest, CallContext, DefaultBackendFactory, SessionManager,
    SessionSummary, SessionsListResult, ToolOutcome,
};

use crate::local_io::{
    arm_parent_death_signal, env_or_process, find_builtin_plugin_bin, find_builtin_plugin_dir,
    policy_for_plugin, spawn_signal_shutdown,
};
use impromptu_core::contracts::{ContextContractExt, PluginGroupKind};
use impromptu_core::pkg::runtime::{opt_trimmed, parse_toml_str};
use impromptu_core::plugin::{
    core_contract_methods, plugin_spec_from_manifest, Capability, ConfigReloadParams,
    ConfigReloadResult, EventParams, PluginBuilder, PluginManifest, PluginPeerSlot, PluginSpec,
    ToolCallEnvelope, ToolCallResult, METHOD_CONFIG_RELOAD, METHOD_EVENT_HANDLE,
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    find_contract_method, MethodSpec, RpcError, RpcErrorCode, RPC_CANCEL_METHOD,
    RPC_METHODS_METHOD,
};
use impromptu_core::tool::{
    tool_decl_from_func, ContextToolExt, DoorClass, FuncToolExt, OutputTurnExt,
};
use impromptu_core::{
    lock_or_recover, Context, EntityScope, Event, Func, Input, Output, Plugin, PluginContractMeta,
    StateFn,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

/// Embedded `packages/computer/plugin.toml` manifest.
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
        let is_subagent = inp
            .ctx()
            .is_some_and(|c| c.trusted().contains_key("spawn_id"))
            || self.policy().is_host_subagent();
        CallContext {
            principal,
            turn: inp.seq,
            cancel,
            is_subagent,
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
                "Open, inspect, pause, take over, resume, list, close, or list/focus windows on a computer-use session (isolated browser by default; isolated Linux desktop via Xvfb/Wayland and opt-in CDP or container/VM display attach supported).",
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

/// Separately gated, default-off capability `core::Plugin` (`"computer_host"`)
/// exposing the `DoorClass::OneWay` `computer_host_open` tool for native local
/// macOS and Linux host-desktop sessions.
#[derive(Clone)]
pub struct ComputerHost {
    computer: Computer,
}

impl ComputerHost {
    pub fn new(computer: Computer) -> Self {
        Self { computer }
    }

    pub fn computer(&self) -> &Computer {
        &self.computer
    }

    /// Returns the `DoorClass::OneWay` `computer_host_open` tool [`Func`].
    pub fn funcs(&self) -> Vec<Func> {
        let c = self.computer.clone();
        vec![Func::tool_typed_with_door(
            "computer_host_open",
            "Open a scoped native local macOS or Linux host-desktop session (requires default-off computer_host + computer_policy enabled, top-level non-subagent caller, explicit allow_apps scope, and one-way human approval; yields immediately on physical human input or Mod+Period).",
            DoorClass::OneWay,
            move |args: HostOpenArgs, inp: Input| {
                let c = c.clone();
                async move {
                    let ctx = c.call_ctx(&inp);
                    c.policy()
                        .check_host_not_subagent(ctx.is_subagent, TOOL_COMPUTER_HOST_OPEN)?;
                    c.require_enabled()?;
                    c.policy()
                        .check_host_caller(ctx.is_subagent, TOOL_COMPUTER_HOST_OPEN)?;
                    let out = c.manager.handle_host_open(args, &ctx).await?;
                    Ok(outcome_to_output(out, c.policy().is_enabled()))
                }
            },
        )]
    }
}

impl Plugin for ComputerHost {
    fn name(&self) -> &str {
        GROUP_COMPUTER_HOST
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.declare_plugin_contract(
            PluginContractMeta::new(GROUP_COMPUTER_HOST, EntityScope::Agent)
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
        let parts = outcome
            .parts
            .iter()
            .filter_map(|p| serde_json::to_value(p).ok())
            .collect();
        out = out.with_parts(parts);
    }
    // In-process callers get immediate monotonic taint on the tool Output; OOP
    // callers also persist `computer.taint_pending` in `ToolCallResult.state_patch`
    // and receive `StatePatch { tainted: Some(true) }` on `tool.done` / `step.start`.
    if policy_enabled && outcome.untrusted {
        out = out.with_tainted(true);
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
        if !env.is_empty() {
            manager.set_host_env(env.clone());
        }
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

fn build_tool_decls(funcs: &[Func]) -> Vec<impromptu_core::plugin::ToolDecl> {
    funcs
        .iter()
        .map(|f| {
            let mut d = tool_decl_from_func(f, None);
            sanitize_gemini_schema(&mut d.parameters);
            d
        })
        .collect()
}

fn active_tool_decls(
    computer_decls: &[impromptu_core::plugin::ToolDecl],
    host_decls: &[impromptu_core::plugin::ToolDecl],
    computer_enabled: bool,
    host_active: bool,
) -> Vec<impromptu_core::plugin::ToolDecl> {
    let mut out = Vec::new();
    if computer_enabled {
        out.extend_from_slice(computer_decls);
    }
    if host_active {
        out.extend_from_slice(host_decls);
    }
    out
}

async fn invoke_computer_tool(
    func: Option<Func>,
    env: ToolCallEnvelope,
    peer_slot: PluginPeerSlot,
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
        let peer_slot = peer_slot.clone();
        Box::pin(async move { peer_slot.state_get(key).await.map_err(|e| e.message) })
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

fn build_plugin(rt: OopRuntime, slot: PluginPeerSlot) -> PluginBuilder {
    let tool_funcs = rt.computer.funcs();
    let host_funcs = ComputerHost::new(rt.computer.clone()).funcs();
    let computer_decls = build_tool_decls(&tool_funcs);
    let host_decls = build_tool_decls(&host_funcs);
    let all_callbacks = policy_callbacks();

    let rt_hello = rt.clone();
    let decls_hello = computer_decls.clone();
    let host_decls_hello = host_decls.clone();
    let cbs_hello = all_callbacks.clone();

    let rt_reload = rt.clone();
    let decls_reload = computer_decls;
    let host_decls_reload = host_decls;
    let cbs_reload = all_callbacks.clone();

    let rt_ev = rt.clone();
    let rt_compact = rt.clone();
    let rt_list = rt.clone();
    let rt_ctrl = rt.clone();
    let rt_stop = rt.clone();
    let rt_probe = rt;

    let peer_tool = slot.clone();
    let all_funcs: Vec<Func> = tool_funcs.into_iter().chain(host_funcs).collect();
    let raw_decls: Vec<impromptu_core::plugin::ToolDecl> = all_funcs
        .iter()
        .map(|f| tool_decl_from_func(f, None))
        .collect();
    let tool_map: Arc<BTreeMap<String, Func>> =
        Arc::new(all_funcs.into_iter().map(|f| (f.name.clone(), f)).collect());

    let builder = PluginBuilder::new(PLUGIN_NAME)
        .version(PLUGIN_VERSION)
        .with_slot(slot)
        .config::<ComputerConfig>()
        .has_background_source(false)
        .callbacks(all_callbacks)
        .tool_decls_extend(raw_decls)
        .on_tool_call(move |env, cancel| {
            let func = tool_map.get(&env.name).cloned();
            invoke_computer_tool(func, env, peer_tool.clone(), cancel)
        });

    builder
        .on_hello(move |hello, reply, peer| {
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
                let mut resolver = NetGrantResolver::from_host_and_env(
                    hello.host.principal.as_deref(),
                    hello.host.store_target.as_deref(),
                    &rt_hello.env,
                );
                let bridge_granted = hello.granted.iter().any(|cap| {
                    cap == Capability::Tables.as_str() || cap == Capability::GraphRead.as_str()
                });
                if bridge_granted {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        resolver = resolver.with_peer_bridge(peer.clone(), handle);
                    }
                }
                rt_hello.computer.policy().set_grants(resolver);
            } else if let Some(p) = opt_trimmed(hello.host.principal.as_deref()) {
                let cur = rt_hello.computer.policy().grants();
                if cur.host_principal().is_none() {
                    rt_hello
                        .computer
                        .policy()
                        .set_grants(cur.with_host_principal(p));
                }
            }

            let is_subagent = hello.host.is_subagent || hello.host.spawn_depth > 0;
            rt_hello.computer.policy().set_host_subagent(is_subagent);
            rt_hello.computer.set_enabled(resolved.computer_enabled);
            rt_hello
                .computer
                .policy()
                .update(resolved.policy_enabled, resolved.policy);
            rt_hello
                .computer
                .policy()
                .update_host(resolved.host_enabled, resolved.host);
            rt_hello
                .computer
                .manager()
                .set_config_sync(resolved.computer, resolved.state_dir);
            rt_hello.computer.manager().configure_rendezvous(
                hello.host.store_target.as_deref(),
                rt_hello.env.get("IMP_AGENT_ID").map(String::as_str),
                hello.host.principal.as_deref(),
                &rt_hello.env,
            );

            let host_active = resolved.computer_enabled
                && resolved.policy_enabled
                && resolved.host_enabled
                && !is_subagent;
            reply.tools = active_tool_decls(
                &decls_hello,
                &host_decls_hello,
                resolved.computer_enabled,
                host_active,
            );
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
            let hdecls = host_decls_reload.clone();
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
                rt.computer
                    .manager()
                    .apply_host_config(resolved.host_enabled, resolved.host)
                    .await;
                if !resolved.computer_enabled {
                    rt.computer.manager().shutdown_all().await;
                }

                let host_active = resolved.computer_enabled
                    && resolved.policy_enabled
                    && resolved.host_enabled
                    && !rt.computer.policy().is_host_subagent();
                let mut active_groups = Vec::new();
                if resolved.computer_enabled {
                    active_groups.push(GROUP_COMPUTER.to_string());
                }
                if resolved.policy_enabled {
                    active_groups.push(GROUP_COMPUTER_POLICY.to_string());
                }
                if host_active {
                    active_groups.push(GROUP_COMPUTER_HOST.to_string());
                }
                Ok(ConfigReloadResult {
                    ok: true,
                    active_groups,
                    tools: active_tool_decls(
                        &decls,
                        &hdecls,
                        resolved.computer_enabled,
                        host_active,
                    ),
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
        .rpc_method(
            METHOD_COMPUTER_HOST_STOP,
            move |params: HostStopParams| {
                let mgr = rt_stop.computer.manager().clone();
                async move {
                    mgr.host_stop(params)
                        .await
                        .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))
                }
            },
        )
        .rpc_method(
            METHOD_COMPUTER_FRAME,
            {
                let mgr = rt_probe.computer.manager().clone();
                move |params: LiveFrameParams| {
                    let mgr = mgr.clone();
                    async move {
                        mgr.handle_live_frame(params)
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))
                    }
                }
            },
        )
        .rpc_method(
            METHOD_COMPUTER_A11Y,
            {
                let mgr = rt_probe.computer.manager().clone();
                move |params: LiveA11yParams| {
                    let mgr = mgr.clone();
                    async move {
                        mgr.handle_live_a11y(params)
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))
                    }
                }
            },
        )
        .rpc_method(
            METHOD_COMPUTER_TAKEOVER_INPUT,
            {
                let mgr = rt_probe.computer.manager().clone();
                move |params: TakeoverInputParams| {
                    let mgr = mgr.clone();
                    async move {
                        mgr.handle_takeover_input(params)
                            .await
                            .map_err(|e| RpcError::new(RpcErrorCode::Forbidden, e))
                    }
                }
            },
        )
        .rpc_method(
            METHOD_COMPUTER_SETUP_PROBE,
            move |_params: SetupProbeParams| {
                let cfg = rt_probe.computer.manager().config();
                let pol = rt_probe.computer.policy().config();
                let host_enabled = rt_probe.computer.policy().is_host_enabled();
                let host_cfg = rt_probe.computer.policy().host_config();
                let host_env =
                    (!rt_probe.env.is_empty()).then(|| host::filter_host_env(&rt_probe.env));
                async move {
                    Ok(probe_setup_with_host_env(
                        &cfg,
                        &pol,
                        host_enabled,
                        &host_cfg,
                        host_env.as_ref(),
                    )
                    .await)
                }
            },
        )
}

/// Runs the non-interactive readiness probe with `computer_host` disabled
/// (never touching the host display).
pub async fn probe_setup(
    cfg: &ComputerConfig,
    policy: &ComputerPolicyConfig,
) -> SetupProbeResult {
    probe_setup_with_host(cfg, policy, false, &ComputerHostConfig::default()).await
}

/// Runs the non-interactive readiness probe served by `computer/setup_probe`.
///
/// When `host_enabled` is `false`, the host display is not probed and missing
/// host OS grants never block `browser`- or `desktop`-only users. When
/// `host_enabled` is `true`, `ready` reflects `host.available` (including
/// host-only setups without Chromium or `Xvfb`).
pub async fn probe_setup_with_host(
    cfg: &ComputerConfig,
    policy: &ComputerPolicyConfig,
    host_enabled: bool,
    host_cfg: &ComputerHostConfig,
) -> SetupProbeResult {
    probe_setup_with_host_env(cfg, policy, host_enabled, host_cfg, None).await
}

async fn probe_setup_with_host_env(
    cfg: &ComputerConfig,
    policy: &ComputerPolicyConfig,
    host_enabled: bool,
    host_cfg: &ComputerHostConfig,
    host_env: Option<&BTreeMap<String, String>>,
) -> SetupProbeResult {
    let browser_bin = find_chromium_bin(cfg.browser_bin.as_deref())
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
    let browser = BrowserProbeStatus {
        available: browser_bin.is_some(),
        binary: browser_bin,
    };
    let desktop = probe_desktop(cfg).await;
    let attach_enabled = policy.allow_attach;
    let host = if host_enabled {
        host::probe_host_with_env(true, cfg, host_cfg, host_env).await
    } else {
        HostProbeStatus {
            enabled: false,
            supported: cfg!(any(target_os = "linux", target_os = "macos")),
            available: false,
            ..HostProbeStatus::default()
        }
    };
    let ready = if host_enabled {
        host.available
    } else {
        browser.available || desktop.available || attach_enabled
    };
    let remediation = if host_enabled && !host.available {
        host.remediation.clone()
    } else if !ready {
        desktop.remediation.clone()
    } else {
        None
    };
    SetupProbeResult {
        ready,
        attach_enabled,
        browser,
        desktop,
        host,
        remediation,
    }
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
    let catalog = core_contract_methods();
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
        find_contract_method(&catalog, m)
            .cloned()
            .unwrap_or_else(|| panic!("missing contract method spec: {m}"))
    })
    .collect();
    specs.extend([
        MethodSpec::rpc::<CompactParams, CompactResult>(METHOD_CONTEXT_COMPACT),
        MethodSpec::rpc::<SessionsListParams, SessionsListResult>(METHOD_COMPUTER_SESSIONS),
        MethodSpec::rpc::<SessionControlParams, SessionSummary>(METHOD_COMPUTER_CONTROL),
        MethodSpec::rpc::<LiveFrameParams, LiveFrameResult>(METHOD_COMPUTER_FRAME),
        MethodSpec::rpc::<LiveA11yParams, LiveA11yResult>(METHOD_COMPUTER_A11Y),
        MethodSpec::rpc::<TakeoverInputParams, TakeoverInputResult>(METHOD_COMPUTER_TAKEOVER_INPUT),
        MethodSpec::rpc::<HostStopParams, HostStopResult>(METHOD_COMPUTER_HOST_STOP),
        MethodSpec::rpc::<SetupProbeParams, SetupProbeResult>(METHOD_COMPUTER_SETUP_PROBE),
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
            let mut ttl_secs = manager.config().idle_ttl_secs;
            if manager.policy().is_host_enabled() {
                let hcfg = manager.policy().host_config();
                ttl_secs = ttl_secs
                    .min(hcfg.idle_pause_secs)
                    .min(hcfg.idle_close_secs);
            }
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
    arm_parent_death_signal(&stop);
    let _sig = spawn_signal_shutdown(&stop);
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
