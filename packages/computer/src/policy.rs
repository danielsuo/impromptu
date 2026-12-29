//! Decoupled `computer_policy` (`kind = "policy"`) safety and context-hygiene
//! `core::Plugin`.
//!
//! Enforces fail-closed defaults across both `tool.call` / `tool.done` /
//! `step.start` hooks and live CDP `Fetch.requestPaused` / redirect / download
//! interception:
//! - URL scheme allowlist (`https://`, plus `http://` when `allow_http = true`;
//!   unconditionally rejects `file://`, `javascript:`, `data:`, `chrome://`,
//!   `devtools://`, `blob:`, `ftp:`, etc.).
//! - Two-phase SSRF protection (phase 1: parsed host/IP literal + allow/deny +
//!   metadata + private CIDR; phase 2: async DNS resolution checking every
//!   resolved IP against metadata, `deny_hosts`, and private/loopback/CGNAT/ULA/
//!   IPv4-mapped-IPv6/NAT64/6to4 CIDRs).
//! - Read-only integration with active human-issued `request_tool_access(action="net")`
//!   grants in `tool_grants` (deny always wins; structured escalation hint on
//!   unapproved public domains).
//! - Sensitive-action gates: attach-to-existing-browser, persistent profiles,
//!   password/credential fields, file uploads, and unattended downloads.
//! - Monotonic turn `tainted = true` on `tool.done` for every external/untrusted
//!   observation (never returns `tainted: Some(false)`).
//! - Rolling `keep_last_screenshots` (default `3`) pruning on `step.start`
//!   (direct `StatePatch::replace_messages` in-process, or `state = "meta"` ->
//!   `compact: true` -> `context/compact` over OOP `core::rpc`).

use crate::backend::{BackendKind, KeyModifier, MouseButton, TargetSensitivity};
use crate::browser::keys::parse_key_chord;
use crate::adapter::is_gemini_native_computer_fn;
use crate::config::{ComputerHostConfig, ComputerPolicyConfig, GROUP_COMPUTER_POLICY};
use crate::contract::{
    ActArgs, ActKind, CompactParams, CompactResult, DesktopDriver, HostOpenArgs, NavigateAction,
    NavigateArgs, SafetyDecision, SessionAction, SessionArgs, SessionMode, ERR_APPROVAL_REQUIRED,
    ERR_BACKEND_UNAVAILABLE, ERR_POLICY_DISABLED, ERR_SUBAGENT_FORBIDDEN, EVENT_STEP_START,
    EVENT_TOOL_CALL, EVENT_TOOL_DONE, NETWORK_BLOCKED_PREFIX, POLICY_BLOCKED_PREFIX,
    TOOL_COMPUTER_ACT, TOOL_COMPUTER_HOST_OPEN, TOOL_COMPUTER_NAVIGATE, TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_SESSION, TOOL_COMPUTER_SNAPSHOT, TOOL_COMPUTER_ZOOM,
};
use crate::desktop::container::{
    parse_container_endpoint, validate_attach_xauthority, validate_confined_attach_path,
    AmbientHostDisplay, CheckedDesktopEndpoint, ContainerEndpoint,
};
use crate::framing::scrub_url_for_display;
use crate::host::approval::{HostApprovalVerifier, SafetyConfirmationReq};
use crate::host::scope::{HostScopePolicy, HostScopeSpec};
use crate::net_grants::{NetGrantResolver, NetGrantVerdict};
use crate::contract::StatePatch;
use crate::pruning::{
    count_inline_parts_in_tool_done, is_computer_screenshot_tool, prune_computer_screenshots,
};
use async_trait::async_trait;
use impromptu_core::agent::{Message, ToolCall};
use impromptu_core::contracts::{ContextContractExt, PluginGroupKind};
use impromptu_core::pkg::runtime::is_loopback_host;
use impromptu_core::plugin::{is_shell_wrapper_cmd, EventHandleResult, EventParams};
use impromptu_core::tool::{ContextToolExt, OutputTurnExt};
use impromptu_core::{
    annotate_contract, lock_or_recover, state_get, Context, EntityScope, Func, Output, Plugin,
    PluginContractMeta,
};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

/// Pluggable async DNS resolver for phase-2 SSRF checks (defaults to
/// `tokio::net::lookup_host`; tests can inject deterministic mappings).
#[async_trait]
pub trait DnsResolver: Send + Sync {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, String>;
}

/// System DNS resolver backed by `tokio::net::lookup_host`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemDnsResolver;

#[async_trait]
impl DnsResolver for SystemDnsResolver {
    async fn resolve(&self, host: &str, port: u16) -> Result<Vec<IpAddr>, String> {
        let addrs = tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("DNS resolution failed for '{host}': {e}"))?;
        Ok(addrs.map(|sa| sa.ip()).collect())
    }
}

/// Context passed when checking a URL against [`ComputerPolicy`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UrlCheckContext<'a> {
    pub principal: Option<&'a str>,
    pub tool_name: &'a str,
    /// When `true`, `about:blank` is permitted (e.g. initial blank page or
    /// internal blank subframe).
    pub allow_about_blank: bool,
    /// When `true`, a matching `one_shot` `net:<domain>` grant is consumed.
    pub consume_one_shot: bool,
}

/// Parsed URL host/port after phase-1 static validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedUrl {
    pub url: Url,
    pub host: String,
    pub port: u16,
    pub explicitly_allowed: bool,
    pub granted_by_net_grant: bool,
    pub resolved_ips: Vec<IpAddr>,
}

/// Shared, hot-reloadable policy handle used by both `computer_policy` hooks
/// and the `browser` backend's CDP interception loop (zero duplicate state).
#[derive(Clone)]
pub struct PolicyHandle {
    inner: Arc<PolicyInner>,
}

struct PolicyInner {
    enabled: AtomicBool,
    config: RwLock<ComputerPolicyConfig>,
    host_enabled: AtomicBool,
    host_config: RwLock<ComputerHostConfig>,
    host_is_subagent: AtomicBool,
    host_approvals: HostApprovalVerifier,
    grants: RwLock<NetGrantResolver>,
    dns: RwLock<Arc<dyn DnsResolver>>,
    /// Monotonic count of inline `computer_*` screenshot parts emitted since
    /// the last `context/compact` pass (or remaining after it), used to decide
    /// whether `step.start` (`state = "meta"`) should escalate via `compact: true`.
    inline_frames_estimate: AtomicUsize,
    /// Tracks whether any `computer_*` observation in this runtime has seen an
    /// untrusted target (used as a fallback when `tool.done` carries no JSON).
    tainted_turns: std::sync::Mutex<BTreeSet<u64>>,
    /// Hosts granted via a consumed `one_shot` grant for the active navigation
    /// so sub-requests/redirects within the same approved host do not fail
    /// immediately after `tool.call` consumes the single-use grant (keyed by
    /// `(principal, host)` with a bounded expiry so another principal can never
    /// piggyback on a spent lease; cleared when a new top-level navigation to
    /// that host starts).
    active_one_shot_hosts: std::sync::Mutex<BTreeMap<(String, String), std::time::Instant>>,
}

impl Default for PolicyHandle {
    fn default() -> Self {
        Self::new(ComputerPolicyConfig::default())
    }
}

impl std::fmt::Debug for PolicyHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicyHandle")
            .field("enabled", &self.is_enabled())
            .field("config", &self.config())
            .field(
                "inline_frames_estimate",
                &self.inner.inline_frames_estimate.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl PolicyHandle {
    pub fn new(config: ComputerPolicyConfig) -> Self {
        Self {
            inner: Arc::new(PolicyInner {
                enabled: AtomicBool::new(true),
                config: RwLock::new(config),
                host_enabled: AtomicBool::new(false),
                host_config: RwLock::new(ComputerHostConfig::default()),
                host_is_subagent: AtomicBool::new(false),
                host_approvals: HostApprovalVerifier::default(),
                grants: RwLock::new(NetGrantResolver::default()),
                dns: RwLock::new(Arc::new(SystemDnsResolver)),
                inline_frames_estimate: AtomicUsize::new(0),
                tainted_turns: std::sync::Mutex::new(BTreeSet::new()),
                active_one_shot_hosts: std::sync::Mutex::new(BTreeMap::new()),
            }),
        }
    }

    pub fn with_grants(self, grants: NetGrantResolver) -> Self {
        self.set_grants(grants);
        self
    }

    pub fn with_dns(self, dns: Arc<dyn DnsResolver>) -> Self {
        *self.inner.dns.write().unwrap_or_else(|e| e.into_inner()) = dns;
        self
    }

    pub fn set_grants(&self, grants: NetGrantResolver) {
        *self.inner.grants.write().unwrap_or_else(|e| e.into_inner()) = grants;
    }

    pub fn grants(&self) -> NetGrantResolver {
        self.inner
            .grants
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn update(&self, enabled: bool, config: ComputerPolicyConfig) {
        *self.inner.config.write().unwrap_or_else(|e| e.into_inner()) = config;
        self.inner.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.inner.host_approvals.clear_pending();
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.enabled.load(Ordering::Acquire)
    }

    pub fn config(&self) -> ComputerPolicyConfig {
        self.inner
            .config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Updates `computer_host` enablement and config, clearing pending
    /// `host_session_open` approval challenges whenever `computer_host` is disabled.
    pub fn update_host(&self, enabled: bool, config: ComputerHostConfig) {
        *self
            .inner
            .host_config
            .write()
            .unwrap_or_else(|e| e.into_inner()) = config;
        self.inner.host_enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.inner.host_approvals.clear_pending_host_open();
        }
    }

    pub fn is_host_enabled(&self) -> bool {
        self.inner.host_enabled.load(Ordering::Acquire)
    }

    pub fn host_config(&self) -> ComputerHostConfig {
        self.inner
            .host_config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Records `proc://` subagent provenance from `HelloParams.host`
    /// (`is_subagent || spawn_depth > 0`).
    pub fn set_host_subagent(&self, is_subagent: bool) {
        self.inner
            .host_is_subagent
            .store(is_subagent, Ordering::Release);
    }

    pub fn is_host_subagent(&self) -> bool {
        self.inner.host_is_subagent.load(Ordering::Acquire)
    }

    pub fn set_approval_state_dir(&self, state_dir: Option<PathBuf>) {
        self.inner.host_approvals.set_state_dir(state_dir);
    }

    pub fn host_approvals(&self) -> &HostApprovalVerifier {
        &self.inner.host_approvals
    }

    /// Rejects `proc://` and `inproc://` subagents from any `computer_host`
    /// operation, even if an operator sets `allow_in_subagent = true`.
    pub fn check_host_not_subagent(&self, call_is_subagent: bool, op: &str) -> Result<(), String> {
        if self.is_host_subagent() || call_is_subagent {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_SUBAGENT_FORBIDDEN}: '{op}' is forbidden in \
                 subagents (computer_host is restricted to top-level sessions)"
            ));
        }
        Ok(())
    }

    /// Verifies that the caller is not a subagent, `computer_host` is
    /// explicitly enabled, and `computer_policy` is enabled (never bypassed by
    /// `allow_without_policy`).
    pub fn check_host_caller(&self, call_is_subagent: bool, op: &str) -> Result<(), String> {
        self.check_host_not_subagent(call_is_subagent, op)?;
        if !self.is_host_enabled() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_BACKEND_UNAVAILABLE}: '{op}' refused because the \
                 default-off computer_host plugin group is disabled \
                 (set plugins.computer_host.enabled = true)"
            ));
        }
        if !self.is_enabled() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_POLICY_DISABLED}: '{op}' refused because \
                 computer_host requires plugins.computer_policy.enabled = true \
                 (allow_without_policy does not apply to host sessions)"
            ));
        }
        Ok(())
    }

    /// Always rejects opening `backend="host"` through the `two_way`
    /// `computer_session` tool, directing enabled callers to the `one_way`
    /// `computer_host_open` tool.
    pub fn reject_host_via_session(&self, call_is_subagent: bool) -> String {
        if let Err(err) = self.check_host_caller(call_is_subagent, "computer_session(backend=host)")
        {
            return format!(
                "{err}; open host sessions only via the one_way {TOOL_COMPUTER_HOST_OPEN} tool"
            );
        }
        format!(
            "{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: backend=\"host\" cannot be opened \
             through two_way {TOOL_COMPUTER_SESSION}; call the one_way {TOOL_COMPUTER_HOST_OPEN} \
             tool with explicit human approval"
        )
    }

    /// Validates `computer_host_open` enablement, subagent isolation, app/window
    /// scope against `plugins.computer_host`, and single-use human approval.
    pub async fn check_host_open(
        &self,
        args: &HostOpenArgs,
        principal: Option<&str>,
        call_is_subagent: bool,
        consume_approval: bool,
    ) -> Result<HostScopePolicy, String> {
        self.check_host_caller(call_is_subagent, TOOL_COMPUTER_HOST_OPEN)?;
        let hcfg = self.host_config();
        let scope = args.scope.unwrap_or(hcfg.default_scope);
        let scope_policy = HostScopePolicy::from_spec(HostScopeSpec {
            scope,
            config_allow_apps: hcfg.allow_apps,
            config_deny_apps: hcfg.deny_apps,
            config_allow_window_titles: hcfg.allow_window_titles,
            config_deny_window_titles: hcfg.deny_window_titles,
            requested_allowed_apps: args.allowed_apps.clone(),
            pinned_window_id: args.window_id.clone(),
            pinned_display_id: args.display_id.clone(),
        })?;
        let mut effective_args = args.clone();
        effective_args.scope = Some(scope);
        effective_args.driver = args.driver.or(hcfg.driver);
        let grants = self.grants();
        let caller = impromptu_core::pkg::runtime::opt_trimmed(principal)
            .or_else(|| grants.host_principal().map(str::to_string));
        self.inner
            .host_approvals
            .require_host_open_approval(
                &effective_args,
                scope_policy.allowed_apps(),
                caller.as_deref(),
                &grants,
                consume_approval,
            )
            .await?;
        Ok(scope_policy)
    }

    /// Records that a `computer_*` tool emitted `count` inline screenshot frames.
    pub fn record_inline_frames(&self, count: usize) {
        if count > 0 {
            self.inner
                .inline_frames_estimate
                .fetch_add(count, Ordering::AcqRel);
        }
    }

    pub fn inline_frames_estimate(&self) -> usize {
        self.inner.inline_frames_estimate.load(Ordering::Acquire)
    }

    /// Marks `turn` as having observed untrusted external content (monotonic).
    pub fn mark_turn_tainted(&self, turn: u64) {
        let mut set = lock_or_recover(&self.inner.tainted_turns);
        if set.len() >= 1024 {
            if let Some(&oldest) = set.iter().next() {
                set.remove(&oldest);
            }
        }
        set.insert(turn);
    }

    pub fn is_turn_tainted(&self, turn: u64) -> bool {
        lock_or_recover(&self.inner.tainted_turns).contains(&turn)
    }

    /// Expires stale single-use navigation host leases (called before a new
    /// top-level navigation; `check_url` also clears the target host's prior
    /// lease whenever `consume_one_shot` is `true`).
    pub fn begin_navigation_epoch(&self) {
        let now = std::time::Instant::now();
        let mut map = lock_or_recover(&self.inner.active_one_shot_hosts);
        map.retain(|_, &mut expires_at| expires_at > now);
    }

    /// Returns `true` when unattended downloads are permitted under current policy.
    pub fn downloads_allowed(&self) -> bool {
        !self.is_enabled() || self.config().allow_downloads
    }

    /// Returns `true` when file-chooser uploads are permitted under current policy.
    pub fn file_uploads_allowed(&self) -> bool {
        !self.is_enabled() || self.config().allow_file_uploads
    }

    /// Checks whether attaching to an external CDP endpoint is permitted.
    pub async fn check_attach_endpoint(&self, endpoint: &str) -> Result<Url, String> {
        let parsed = parse_cdp_endpoint(endpoint)?;
        if !self.is_enabled() {
            return Ok(parsed);
        }
        let cfg = self.config();
        if !cfg.allow_attach {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} attaching to an existing CDP browser is disabled by default \
                 (requires explicit operator approval: set plugins.computer_policy.allow_attach = true)"
            ));
        }
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| format!("{POLICY_BLOCKED_PREFIX} CDP endpoint is missing a host"))?;
        let host = normalize_host(raw_host);
        let port = parsed.port_or_known_default().unwrap_or(80);
        let _ = self
            .check_attach_host_port(&cfg, &host, port, "CDP attach")
            .await?;
        Ok(parsed)
    }

    async fn check_attach_host_port(
        &self,
        cfg: &ComputerPolicyConfig,
        host: &str,
        port: u16,
        label: &str,
    ) -> Result<Vec<SocketAddr>, String> {
        if cfg.deny_metadata && is_metadata_host(host) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} blocked for cloud metadata host '{host}'"
            ));
        }
        if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, host, port) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} blocked for '{host}' (matched deny_hosts '{pat}')"
            ));
        }
        if find_matching_pattern(&cfg.allow_attach_hosts, host, port).is_none() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} host '{host}:{port}' is not in \
                 plugins.computer_policy.allow_attach_hosts"
            ));
        }
        if let Some(ip) = canonical_ip(host) {
            if cfg.deny_metadata && is_metadata_ip(ip) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {label} blocked for cloud metadata IP '{ip}'"
                ));
            }
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        // Phase-2 DNS check for non-IP attach hosts so `allow_attach_hosts`
        // cannot be spoofed to a metadata, denied, or non-loopback IP.
        let ips = self.resolve_dns(host, port, cfg.dns_timeout_ms).await?;
        if ips.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {label} host '{host}' resolved to zero addresses"
            ));
        }
        let mut addrs = Vec::with_capacity(ips.len());
        for ip in ips {
            let canon = canonical_ip_addr(ip);
            let canon_str = canon.to_string();
            if cfg.deny_metadata && is_metadata_ip(canon) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {label} host '{host}' resolved to metadata IP '{canon}'"
                ));
            }
            if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, &canon_str, port) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {label} host '{host}' resolved to denied IP '{canon}' (matched '{pat}')"
                ));
            }
            if is_loopback_host(host) && !canon.is_loopback() {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} {label} loopback host '{host}' resolved to non-loopback IP '{canon}'"
                ));
            }
            addrs.push(SocketAddr::new(canon, port));
        }
        Ok(addrs)
    }

    /// Checks whether attaching `backend = "desktop"` to a pre-isolated
    /// container/VM display endpoint (and optional explicit `Xauthority` file)
    /// is permitted. Always rejects the operator's ambient host display and
    /// `~/.Xauthority` / `XAUTHORITY`, even when `computer_policy` is disabled.
    pub async fn check_desktop_attach_endpoint(
        &self,
        endpoint: &str,
        xauthority_path: Option<&str>,
    ) -> Result<CheckedDesktopEndpoint, String> {
        let ambient = AmbientHostDisplay::from_env();
        self.check_desktop_attach_endpoint_with_ambient(endpoint, xauthority_path, &ambient)
            .await
    }

    /// Deterministic counterpart to [`Self::check_desktop_attach_endpoint`]
    /// accepting an explicit [`AmbientHostDisplay`] denylist snapshot.
    pub async fn check_desktop_attach_endpoint_with_ambient(
        &self,
        endpoint: &str,
        xauthority_path: Option<&str>,
        ambient: &AmbientHostDisplay,
    ) -> Result<CheckedDesktopEndpoint, String> {
        let parsed = parse_container_endpoint(endpoint)?;
        ambient.reject_if_host_endpoint(&parsed)?;
        if parsed.is_wayland() && xauthority_path.is_some() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} xauthority_path is only valid for X11 desktop endpoints"
            ));
        }
        let enabled = self.is_enabled();
        let cfg = self.config();
        if enabled && !cfg.allow_attach {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} attaching to an external desktop display is disabled by default \
                 (requires explicit operator approval: set plugins.computer_policy.allow_attach = true)"
            ));
        }
        let allowed_dirs = enabled.then_some(cfg.allow_attach_socket_dirs.as_slice());

        let (checked_ep, pinned_addrs) = match parsed {
            ContainerEndpoint::X11Unix { socket_path } => {
                let canon =
                    validate_confined_attach_path(&socket_path, allowed_dirs, "container_endpoint")?;
                let ep = ContainerEndpoint::X11Unix { socket_path: canon };
                ambient.reject_if_host_endpoint(&ep)?;
                (ep, Vec::new())
            }
            ContainerEndpoint::WaylandUnix { socket_path } => {
                let canon =
                    validate_confined_attach_path(&socket_path, allowed_dirs, "container_endpoint")?;
                let ep = ContainerEndpoint::WaylandUnix { socket_path: canon };
                ambient.reject_if_host_endpoint(&ep)?;
                (ep, Vec::new())
            }
            ContainerEndpoint::X11Tcp { host, port } => {
                let norm = normalize_host(&host);
                let addrs = if enabled {
                    self.check_attach_host_port(&cfg, &norm, port, "desktop attach")
                        .await?
                } else if let Some(ip) = canonical_ip(&norm) {
                    vec![SocketAddr::new(ip, port)]
                } else {
                    let ips = self.resolve_dns(&norm, port, cfg.dns_timeout_ms).await?;
                    if ips.is_empty() {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} desktop attach host '{norm}' resolved to zero addresses"
                        ));
                    }
                    ips.into_iter()
                        .map(|ip| SocketAddr::new(canonical_ip_addr(ip), port))
                        .collect()
                };
                for addr in &addrs {
                    ambient.reject_if_host_endpoint(&ContainerEndpoint::X11Tcp {
                        host: addr.ip().to_string(),
                        port,
                    })?;
                }
                (ContainerEndpoint::X11Tcp { host: norm, port }, addrs)
            }
        };

        let checked_xauth = match xauthority_path {
            Some(raw) => Some(validate_attach_xauthority(raw, allowed_dirs, ambient)?),
            None => None,
        };

        Ok(CheckedDesktopEndpoint {
            endpoint: checked_ep,
            pinned_addrs,
            xauthority_path: checked_xauth,
        })
    }

    /// Checks whether a keyboard chord accesses the clipboard (denied by
    /// default unless `plugins.computer_policy.allow_clipboard = true`).
    pub fn check_clipboard_chord(
        &self,
        modifiers: &[KeyModifier],
        key: &str,
    ) -> Result<(), String> {
        if self.is_enabled() && !self.config().allow_clipboard && is_clipboard_chord(modifiers, key)
        {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} E_APPROVAL_REQUIRED: clipboard copy/cut/paste shortcut \
                 is disabled by default; ask for human approval or set \
                 plugins.computer_policy.allow_clipboard = true"
            ));
        }
        Ok(())
    }

    /// Checks whether a pointer click triggers X11/desktop middle-click
    /// primary-selection paste (denied by default unless `allow_clipboard`).
    pub fn check_clipboard_button(
        &self,
        backend: BackendKind,
        action: ActKind,
        button: MouseButton,
    ) -> Result<(), String> {
        if self.is_enabled()
            && !self.config().allow_clipboard
            && matches!(backend, BackendKind::Desktop | BackendKind::Host)
            && button == MouseButton::Middle
            && matches!(
                action,
                ActKind::Click | ActKind::DoubleClick | ActKind::TripleClick | ActKind::Drag
            )
        {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} E_APPROVAL_REQUIRED: middle-click primary-selection \
                 paste is disabled by default on '{}' sessions; ask for human approval or set \
                 plugins.computer_policy.allow_clipboard = true",
                backend.as_str()
            ));
        }
        Ok(())
    }

    /// Validates an application argv launched inside a managed isolated
    /// `desktop` session (rejects shell wrappers and requires an exact match in
    /// `plugins.computer_policy.allow_desktop_apps` when policy is enabled).
    pub fn check_desktop_app(&self, argv: &[String]) -> Result<(), String> {
        const MAX_APP_ARGS: usize = 64;
        const MAX_APP_ARG_BYTES: usize = 4096;
        let Some(prog) = argv.first() else {
            return Err(format!("{POLICY_BLOCKED_PREFIX} app_cmd must not be empty"));
        };
        if argv.len() > MAX_APP_ARGS {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} app_cmd exceeds max {MAX_APP_ARGS} arguments"
            ));
        }
        if prog.is_empty()
            || prog.trim() != prog
            || prog.starts_with('-')
            || prog.chars().any(char::is_control)
        {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} invalid app_cmd executable name"
            ));
        }
        let path = Path::new(prog);
        if crate::config::has_dot_segment(prog)
            || ((path.components().count() > 1 || prog.contains(['/', '\\']))
                && !path.is_absolute())
        {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} app_cmd executable must be a bare name or clean absolute path"
            ));
        }
        for arg in argv {
            if arg.len() > MAX_APP_ARG_BYTES || arg.contains('\0') {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} app_cmd argument contains NUL or exceeds {MAX_APP_ARG_BYTES} bytes"
                ));
            }
        }
        if is_shell_wrapper_cmd(argv) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} app_cmd may not invoke a shell wrapper; pass a direct GUI executable"
            ));
        }
        if self.is_enabled() && !self.config().allow_desktop_apps.iter().any(|a| a == prog) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} desktop app '{prog}' is not in \
                 plugins.computer_policy.allow_desktop_apps"
            ));
        }
        Ok(())
    }

    /// Checks whether named persistent browser profiles are permitted.
    pub fn check_persistent_profile(&self) -> Result<(), String> {
        if self.is_enabled() && !self.config().allow_persistent_profiles {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} persistent browser profiles are disabled by \
                 plugins.computer_policy.allow_persistent_profiles"
            ));
        }
        Ok(())
    }

    /// Checks whether `action` may interact with an element of `sensitivity`.
    pub fn check_target_sensitivity(
        &self,
        action: ActKind,
        sensitivity: TargetSensitivity,
    ) -> Result<(), String> {
        if !self.is_enabled() || sensitivity == TargetSensitivity::Normal {
            return Ok(());
        }
        // Passive moves/waits/scrolls do not inject credentials or trigger pickers.
        if matches!(action, ActKind::Move | ActKind::Wait | ActKind::Scroll) {
            return Ok(());
        }
        let cfg = self.config();
        match sensitivity {
            TargetSensitivity::Normal => Ok(()),
            TargetSensitivity::Credential => {
                if cfg.allow_credential_fields {
                    Ok(())
                } else {
                    Err(format!(
                        "{POLICY_BLOCKED_PREFIX} action '{}' on a password/credential field is blocked \
                         by default; ask the human to take over the session \
                         (computer_session action=\"takeover\") or enable \
                         plugins.computer_policy.allow_credential_fields",
                        action.as_str()
                    ))
                }
            }
            TargetSensitivity::FileUpload => {
                if cfg.allow_file_uploads {
                    Ok(())
                } else {
                    Err(format!(
                        "{POLICY_BLOCKED_PREFIX} action '{}' on a file-upload input is blocked \
                         by default; ask the human to take over or enable \
                         plugins.computer_policy.allow_file_uploads",
                        action.as_str()
                    ))
                }
            }
            TargetSensitivity::Download => {
                if cfg.allow_downloads {
                    Ok(())
                } else {
                    Err(format!(
                        "{POLICY_BLOCKED_PREFIX} action '{}' on a download link is blocked \
                         by default; enable plugins.computer_policy.allow_downloads or ask for human approval",
                        action.as_str()
                    ))
                }
            }
        }
    }

    /// Performs phase-1 (synchronous, zero-I/O) URL scheme, host, metadata,
    /// allow/deny, and private-CIDR validation (without consulting Store grants
    /// or DNS).
    pub fn check_url_static(
        &self,
        raw_url: &str,
        allow_about_blank: bool,
        tool_name: &str,
    ) -> Result<Option<(Url, String, u16, bool)>, String> {
        let cfg = self.config();
        check_url_phase1(&cfg, raw_url, allow_about_blank, tool_name, false)
    }

    /// Performs full two-phase URL validation (scheme + host + allow/deny +
    /// optional read-only `net:<domain>` grant + DNS resolution + per-IP SSRF).
    ///
    /// Returns `Ok(None)` solely for permitted `about:blank`.
    pub async fn check_url(
        &self,
        raw_url: &str,
        ctx: UrlCheckContext<'_>,
    ) -> Result<Option<CheckedUrl>, String> {
        let trimmed = raw_url.trim();
        if ctx.allow_about_blank && trimmed.eq_ignore_ascii_case("about:blank") {
            return Ok(None);
        }
        if !self.is_enabled() {
            // Even when `computer_policy` is toggled off, reject malformed URLs
            // and dangerous non-HTTP schemes like `javascript:` / `file:`.
            let (url, host, port) = parse_http_url(trimmed, true)?;
            return Ok(Some(CheckedUrl {
                url,
                host,
                port,
                explicitly_allowed: true,
                granted_by_net_grant: false,
                resolved_ips: Vec::new(),
            }));
        }

        let cfg = self.config();
        let (url, host, port) = parse_http_url(trimmed, cfg.allow_http)?;
        let tool = if ctx.tool_name.is_empty() {
            TOOL_COMPUTER_NAVIGATE
        } else {
            ctx.tool_name
        };

        // 1. Unconditional deny_hosts and cloud metadata checks.
        if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, &host, port) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} blocked host '{host}' (matched deny_hosts '{pat}')"
            ));
        }
        if cfg.deny_metadata && is_metadata_host(&host) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} blocked cloud metadata endpoint '{host}' (SSRF protection)"
            ));
        }

        // 2. Check explicit config allowlist (host, host:port, IP, or *.suffix).
        let explicitly_allowed = find_matching_pattern(&cfg.allow_hosts, &host, port).is_some();

        // 3. Reject private/loopback/link-local hosts early unless explicitly
        //    allowlisted in config (runtime net grants never bypass SSRF).
        if cfg.deny_private_cidrs && !explicitly_allowed && is_private_or_loopback_host(&host) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} blocked private/loopback host '{host}' (SSRF protection; \
                 add an explicit entry to plugins.computer_policy.allow_hosts for local dev/testing)"
            ));
        }

        // 4. Consult active read-only `net:<domain>` grants (deny always wins,
        //    even over `allow_hosts`).
        let mut granted_by_net_grant = false;
        if cfg.allow_net_grants {
            let resolver = self.grants();
            if resolver.has_store_source() {
                let lease_key = impromptu_core::pkg::runtime::opt_trimmed(ctx.principal)
                    .or_else(|| resolver.host_principal().map(str::to_string))
                    .map(|p| (p, host.clone()));
                if ctx.consume_one_shot {
                    if let Some(ref key) = lease_key {
                        lock_or_recover(&self.inner.active_one_shot_hosts).remove(key);
                    }
                }
                let verdict = resolver
                    .evaluate_host(&host, ctx.principal, !explicitly_allowed && ctx.consume_one_shot)
                    .await;
                match verdict {
                    NetGrantVerdict::Denied { grant_id } => {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} host '{host}' is denied by active net grant '{grant_id}'"
                        ));
                    }
                    NetGrantVerdict::Allowed { one_shot, .. } => {
                        granted_by_net_grant = true;
                        if one_shot && ctx.consume_one_shot {
                            if let Some(key) = lease_key {
                                let expires_at =
                                    std::time::Instant::now() + Duration::from_secs(60);
                                lock_or_recover(&self.inner.active_one_shot_hosts)
                                    .insert(key, expires_at);
                            }
                        }
                    }
                    NetGrantVerdict::Unmatched => {
                        if !ctx.consume_one_shot {
                            if let Some(ref key) = lease_key {
                                let now = std::time::Instant::now();
                                let mut map = lock_or_recover(&self.inner.active_one_shot_hosts);
                                if map.get(key).is_some_and(|&exp| exp > now) {
                                    granted_by_net_grant = true;
                                } else {
                                    map.remove(key);
                                }
                            }
                        }
                    }
                }
            }
        }

        if !explicitly_allowed && !granted_by_net_grant {
            let display = scrub_url_for_display(trimmed);
            return Err(format!(
                "{NETWORK_BLOCKED_PREFIX} host '{host}' is not in plugins.computer_policy.allow_hosts \
                 and has no active net grant (url={display}). Request approval via \
                 request_tool_access(tool=\"{tool}\", action=\"net\", target=\"{host}\", reason=\"...\")."
            ));
        }

        // 5. Phase-2 IP/DNS SSRF check (defeats DNS rebinding to metadata or
        //    private/loopback/IPv4-mapped-IPv6 addresses).
        let resolved_ips = if let Some(ip) = canonical_ip(&host) {
            vec![ip]
        } else {
            self.resolve_dns(&host, port, cfg.dns_timeout_ms).await?
        };
        if resolved_ips.is_empty() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} DNS resolution returned zero addresses for '{host}'"
            ));
        }
        let allow_loopback_for_localhost = explicitly_allowed && is_loopback_host(&host);
        for &ip in &resolved_ips {
            check_resolved_ip(&cfg, ip, port, allow_loopback_for_localhost)?;
        }

        Ok(Some(CheckedUrl {
            url,
            host,
            port,
            explicitly_allowed,
            granted_by_net_grant,
            resolved_ips,
        }))
    }

    async fn resolve_dns(
        &self,
        host: &str,
        port: u16,
        timeout_ms: u64,
    ) -> Result<Vec<IpAddr>, String> {
        let dns = self
            .inner
            .dns
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        tokio::time::timeout(Duration::from_millis(timeout_ms), dns.resolve(host, port))
            .await
            .map_err(|_| {
                format!("{POLICY_BLOCKED_PREFIX} DNS resolution timed out for '{host}'")
            })?
            .map_err(|e| format!("{POLICY_BLOCKED_PREFIX} {e}"))
    }

    /// Handles a blocking `tool.call`, `tool.done`, or `step.start` event over
    /// OOP `core::rpc` (`event/handle`).
    pub async fn handle_rpc_event(
        &self,
        ev: EventParams,
        trusted: &BTreeMap<String, Value>,
    ) -> Result<EventHandleResult, String> {
        if !self.is_enabled() {
            return Ok(EventHandleResult::default());
        }
        let principal = trusted.get("principal").and_then(Value::as_str);
        let call_is_subagent = trusted.contains_key("spawn_id");
        match ev.kind.as_str() {
            EVENT_TOOL_CALL => {
                self.check_tool_call_payload_with_subagent(&ev.payload, principal, call_is_subagent)
                    .await?;
                Ok(EventHandleResult::default())
            }
            EVENT_TOOL_DONE => Ok(self.handle_tool_done(ev.turn, &ev.payload)),
            EVENT_STEP_START => {
                let keep = self.config().keep_last_screenshots;
                let tainted = (self.is_turn_tainted(ev.turn)
                    || state_has_taint_pending(ev.state.as_ref()))
                .then_some(true);
                // Only prune inline when `ev.state` actually carries `messages`
                // (`StateView::Meta` emits `{turns, shutting_down, plugin_state}`
                // without `messages`, which would otherwise deserialize as `[]`).
                if let Some(raw_msgs) = ev
                    .state
                    .and_then(|mut s| s.as_object_mut().and_then(|o| o.remove("messages")))
                    .filter(Value::is_array)
                {
                    if let Ok(messages) = serde_json::from_value::<Vec<Message>>(raw_msgs) {
                        let outcome = prune_computer_screenshots(&messages, keep);
                        self.inner
                            .inline_frames_estimate
                            .store(outcome.remaining_count, Ordering::Release);
                        let patch = (outcome.messages.is_some() || tainted.is_some())
                            .then(|| StatePatch {
                                replace_messages: outcome.messages,
                                tainted,
                                ..StatePatch::default()
                            })
                            .map(|p| {
                                serde_json::to_value(p)
                                    .map_err(|e| format!("encode state patch: {e}"))
                            })
                            .transpose()?;
                        return Ok(EventHandleResult {
                            patch,
                            ..EventHandleResult::default()
                        });
                    }
                }
                // Under `state = "meta"`, escalate via `compact: true` ->
                // `context/compact` only when estimated inline frames exceed `keep`.
                let est = self.inner.inline_frames_estimate.load(Ordering::Acquire);
                let has_messages = ev
                    .state_meta
                    .as_ref()
                    .is_none_or(|m| m.message_count > 0);
                let compact = has_messages && est > keep;
                let patch = tainted.map(|t| json!({ "tainted": t }));
                Ok(EventHandleResult {
                    patch,
                    compact,
                    ..EventHandleResult::default()
                })
            }
            _ => Ok(EventHandleResult::default()),
        }
    }

    /// Executes `context/compact` to prune older inline `computer_*` screenshots
    /// past `keep_last_screenshots`.
    pub fn handle_compact(&self, params: CompactParams) -> CompactResult {
        if !self.is_enabled() {
            return CompactResult {
                messages: params.messages,
                patch: Some(StatePatch::default()),
                retry: false,
            };
        }
        let keep = self.config().keep_last_screenshots;
        let outcome = prune_computer_screenshots(&params.messages, keep);
        self.inner
            .inline_frames_estimate
            .store(outcome.remaining_count, Ordering::Release);
        let turn_tainted = state_has_taint_pending(params.state.as_ref())
            || params
                .state
                .as_ref()
                .and_then(|s| s.get("turns"))
                .and_then(Value::as_u64)
                .is_some_and(|t| self.is_turn_tainted(t));
        let tainted = turn_tainted.then_some(true);
        match outcome.messages {
            Some(pruned) => CompactResult {
                messages: pruned.clone(),
                patch: Some(StatePatch {
                    replace_messages: Some(pruned),
                    tainted,
                    ..StatePatch::default()
                }),
                retry: false,
            },
            None => CompactResult {
                messages: params.messages,
                patch: Some(StatePatch {
                    tainted,
                    ..StatePatch::default()
                }),
                retry: false,
            },
        }
    }

    /// Validates an inbound `tool.call` payload for `computer_*` tools before
    /// the tool executes (never mutates unrelated tools).
    pub async fn check_tool_call_payload(
        &self,
        payload: &Value,
        principal: Option<&str>,
    ) -> Result<(), String> {
        self.check_tool_call_payload_with_subagent(payload, principal, false)
            .await
    }

    /// Fail-closed gate for model-native `safety_decision = require_confirmation`
    /// (`specs/computer-use.md` §§5.2, 6.2).
    ///
    /// Returns `Ok(true)` iff `safety_decision` requested confirmation AND a
    /// verified single-use human `approval_id` satisfied it (authorizing
    /// `"safety_acknowledgement": "true"` on the tool response). Returns
    /// `Ok(false)` when no confirmation was requested, and `Err(...)` with
    /// `E_APPROVAL_REQUIRED` whenever confirmation is missing, denied, expired,
    /// headless (no Store), or replayed.
    pub async fn check_safety_decision(
        &self,
        tool_name: &str,
        raw_args: &Value,
        principal: Option<&str>,
        consume: bool,
    ) -> Result<bool, String> {
        if let Some(nf) = raw_args
            .get("_native_fn")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !is_gemini_native_computer_fn(nf) {
                return Err(format!(
                    "{POLICY_BLOCKED_PREFIX} unsupported _native_fn '{nf}'"
                ));
            }
        }
        let Some(sd_val) = raw_args.get("safety_decision").filter(|v| !v.is_null()) else {
            return Ok(false);
        };
        let sd: SafetyDecision = serde_json::from_value(sd_val.clone()).map_err(|e| {
            format!("{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: invalid safety_decision: {e}")
        })?;
        if sd.is_regular() {
            return Ok(false);
        }
        if !sd.requires_confirmation() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: unsupported safety_decision '{}' (failing closed)",
                sd.decision.trim()
            ));
        }
        // Normalize through the typed contract struct so `tool.call` (sparse JSON)
        // and `handle_{session,act,navigate}` (typed struct) always compute the
        // exact same `action_digest_sha256`, then drop `null` / `approval_id`.
        let normalized = match tool_name {
            TOOL_COMPUTER_SESSION => serde_json::from_value::<SessionArgs>(raw_args.clone())
                .and_then(serde_json::to_value),
            TOOL_COMPUTER_ACT => {
                serde_json::from_value::<ActArgs>(raw_args.clone()).and_then(serde_json::to_value)
            }
            TOOL_COMPUTER_NAVIGATE => serde_json::from_value::<NavigateArgs>(raw_args.clone())
                .and_then(serde_json::to_value),
            _ => Ok(raw_args.clone()),
        }
        .map_err(|e| {
            format!("{POLICY_BLOCKED_PREFIX} {ERR_APPROVAL_REQUIRED}: invalid {tool_name} args: {e}")
        })?;
        let session_id = normalized
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let approval_id = normalized
            .get("approval_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut stripped = normalized.clone();
        if let Some(map) = stripped.as_object_mut() {
            map.retain(|k, v| k != "approval_id" && !v.is_null());
            // Never embed raw typed text in approval prompts or digests if it
            // could carry sensitive content; keep deterministic length + hash.
            if let Some(Value::String(txt)) = map.get("text").cloned() {
                use sha2::{Digest, Sha256};
                let digest = hex::encode(Sha256::digest(txt.as_bytes()));
                map.insert(
                    "text".to_string(),
                    json!({ "len": txt.len(), "sha256": digest }),
                );
            }
        }
        let grants = self.grants();
        let caller = impromptu_core::pkg::runtime::opt_trimmed(principal)
            .or_else(|| grants.host_principal().map(str::to_string));
        self.inner
            .host_approvals
            .require_safety_confirmation(
                SafetyConfirmationReq {
                    tool_name,
                    session_id,
                    args_without_approval_id: &stripped,
                    explanation: sd.explanation.as_deref(),
                    approval_id,
                    principal: caller.as_deref(),
                    consume,
                },
                &grants,
            )
            .await?;
        Ok(true)
    }

    /// Validates an inbound `tool.call` payload with explicit `inproc://`
    /// subagent provenance (`trusted.contains_key("spawn_id")`).
    pub async fn check_tool_call_payload_with_subagent(
        &self,
        payload: &Value,
        principal: Option<&str>,
        call_is_subagent: bool,
    ) -> Result<(), String> {
        let Ok(tc) = serde_json::from_value::<ToolCall>(payload.clone()) else {
            return Ok(());
        };
        if matches!(
            tc.name.as_str(),
            TOOL_COMPUTER_SESSION | TOOL_COMPUTER_ACT | TOOL_COMPUTER_NAVIGATE
        ) {
            let _ = self
                .check_safety_decision(&tc.name, &tc.args, principal, false)
                .await?;
        }
        match tc.name.as_str() {
            TOOL_COMPUTER_HOST_OPEN => {
                let args: HostOpenArgs = serde_json::from_value(tc.args).map_err(|e| {
                    format!("{POLICY_BLOCKED_PREFIX} invalid {TOOL_COMPUTER_HOST_OPEN} args: {e}")
                })?;
                let _ = self
                    .check_host_open(&args, principal, call_is_subagent, false)
                    .await?;
                Ok(())
            }
            TOOL_COMPUTER_SESSION => {
                let action = tc
                    .args
                    .get("action")
                    .and_then(|v| serde_json::from_value::<SessionAction>(v.clone()).ok());
                if action != Some(SessionAction::Open) {
                    return Ok(());
                }
                let backend = match tc.args.get("backend").filter(|v| !v.is_null()) {
                    Some(v) => serde_json::from_value::<BackendKind>(v.clone()).map_err(|e| {
                        format!("{POLICY_BLOCKED_PREFIX} invalid computer_session backend: {e}")
                    })?,
                    None => BackendKind::Browser,
                };
                if backend == BackendKind::Host {
                    return Err(self.reject_host_via_session(call_is_subagent));
                }
                let mode = match tc.args.get("mode").filter(|v| !v.is_null()) {
                    Some(v) => serde_json::from_value::<SessionMode>(v.clone()).map_err(|e| {
                        format!("{POLICY_BLOCKED_PREFIX} invalid computer_session mode: {e}")
                    })?,
                    None => SessionMode::Isolated,
                };
                let driver = match tc.args.get("driver").filter(|v| !v.is_null()) {
                    Some(v) => Some(serde_json::from_value::<DesktopDriver>(v.clone()).map_err(
                        |e| format!("{POLICY_BLOCKED_PREFIX} invalid computer_session driver: {e}"),
                    )?),
                    None => None,
                };
                let cdp_url = opt_strict_str(&tc.args, "cdp_url")?;
                let container_ep = opt_strict_str(&tc.args, "container_endpoint")?;
                let xauth_path = opt_strict_str(&tc.args, "xauthority_path")?;
                let app_cmd: Vec<String> = match tc.args.get("app_cmd").filter(|v| !v.is_null()) {
                    Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                        format!("{POLICY_BLOCKED_PREFIX} invalid computer_session app_cmd: {e}")
                    })?,
                    None => Vec::new(),
                };
                if backend == BackendKind::Desktop {
                    if cdp_url.is_some() {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} cdp_url is only valid for backend=\"browser\""
                        ));
                    }
                    if mode == SessionMode::Persistent
                        || tc.args.get("profile").and_then(Value::as_str).is_some()
                    {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} backend=\"desktop\" does not support persistent profiles"
                        ));
                    }
                    if tc.args.get("url").and_then(Value::as_str).is_some() {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} url is only valid for backend=\"browser\""
                        ));
                    }
                    if mode == SessionMode::Attach
                        || driver == Some(DesktopDriver::Container)
                        || container_ep.is_some()
                        || xauth_path.is_some()
                    {
                        let ep = container_ep.ok_or_else(|| {
                            format!(
                                "{POLICY_BLOCKED_PREFIX} desktop mode=\"attach\" requires a container_endpoint"
                            )
                        })?;
                        self.check_desktop_attach_endpoint(ep, xauth_path).await?;
                    }
                    if !app_cmd.is_empty() {
                        self.check_desktop_app(&app_cmd)?;
                    }
                } else {
                    if container_ep.is_some() || xauth_path.is_some() || !app_cmd.is_empty() {
                        return Err(format!(
                            "{POLICY_BLOCKED_PREFIX} container_endpoint, xauthority_path, and app_cmd \
                             are only valid for backend=\"desktop\""
                        ));
                    }
                    if mode == SessionMode::Attach || cdp_url.is_some() {
                        let ep = cdp_url.ok_or_else(|| {
                            format!(
                                "{POLICY_BLOCKED_PREFIX} mode=\"attach\" requires a cdp_url endpoint"
                            )
                        })?;
                        self.check_attach_endpoint(ep).await?;
                    }
                }
                if mode == SessionMode::Persistent
                    || tc.args.get("profile").and_then(Value::as_str).is_some()
                {
                    self.check_persistent_profile()?;
                }
                if let Some(url) = tc.args.get("url").and_then(Value::as_str) {
                    self.begin_navigation_epoch();
                    self.check_url(
                        url,
                        UrlCheckContext {
                            principal,
                            tool_name: TOOL_COMPUTER_SESSION,
                            allow_about_blank: true,
                            consume_one_shot: true,
                        },
                    )
                    .await?;
                }
                Ok(())
            }
            TOOL_COMPUTER_ACT => {
                let action = tc
                    .args
                    .get("action")
                    .and_then(|v| serde_json::from_value::<ActKind>(v.clone()).ok());
                if action == Some(ActKind::Key) {
                    if let Some(raw_key) = opt_strict_str(&tc.args, "key")? {
                        let mods: Vec<KeyModifier> =
                            match tc.args.get("modifiers").filter(|v| !v.is_null()) {
                                Some(v) => serde_json::from_value(v.clone()).map_err(|e| {
                                    format!(
                                        "{POLICY_BLOCKED_PREFIX} invalid computer_act modifiers: {e}"
                                    )
                                })?,
                                None => Vec::new(),
                            };
                        if let Ok(chord) = parse_key_chord(raw_key, &mods) {
                            self.check_clipboard_chord(&chord.modifiers, &chord.key)?;
                        }
                    }
                }
                Ok(())
            }
            TOOL_COMPUTER_NAVIGATE => {
                let action = tc
                    .args
                    .get("action")
                    .and_then(|v| serde_json::from_value::<NavigateAction>(v.clone()).ok());
                if matches!(
                    action,
                    Some(NavigateAction::Goto | NavigateAction::NewTab)
                ) {
                    if let Some(url) = tc.args.get("url").and_then(Value::as_str) {
                        self.begin_navigation_epoch();
                        self.check_url(
                            url,
                            UrlCheckContext {
                                principal,
                                tool_name: TOOL_COMPUTER_NAVIGATE,
                                allow_about_blank: action == Some(NavigateAction::NewTab),
                                consume_one_shot: true,
                            },
                        )
                        .await?;
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Processes `tool.done` for `computer_*` tools:
    /// - never fails (so `impromptu_turn` always commits the `StatePatch`),
    /// - tracks inline screenshot part counts for `step.start` pruning,
    /// - stamps monotonic `StatePatch { tainted: Some(true) }` whenever an
    ///   external/untrusted target was observed.
    pub fn handle_tool_done(&self, turn: u64, payload: &Value) -> EventHandleResult {
        let tool_name = payload
            .get("call")
            .and_then(|c| c.get("name"))
            .or_else(|| payload.get("result").and_then(|r| r.get("name")))
            .and_then(Value::as_str)
            .unwrap_or("");
        if !is_computer_screenshot_tool(tool_name) {
            return EventHandleResult::default();
        }

        let inline_count = count_inline_parts_in_tool_done(payload);
        if inline_count > 0 {
            self.record_inline_frames(inline_count);
        }

        let observed_untrusted = tool_done_observed_untrusted(tool_name, payload)
            || self.is_turn_tainted(turn);
        if observed_untrusted {
            self.mark_turn_tainted(turn);
            EventHandleResult {
                patch: Some(json!({ "tainted": true })),
                ..EventHandleResult::default()
            }
        } else {
            EventHandleResult::default()
        }
    }
}

/// Decoupled `Func`-only `core::Plugin` implementing the `computer_policy` group.
#[derive(Debug, Clone, Default)]
pub struct ComputerPolicy {
    handle: PolicyHandle,
}

impl ComputerPolicy {
    pub fn new(config: ComputerPolicyConfig) -> Self {
        Self {
            handle: PolicyHandle::new(config),
        }
    }

    pub fn from_handle(handle: PolicyHandle) -> Self {
        Self { handle }
    }

    pub fn handle(&self) -> &PolicyHandle {
        &self.handle
    }
}

impl Plugin for ComputerPolicy {
    fn name(&self) -> &str {
        GROUP_COMPUTER_POLICY
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.declare_plugin_contract(
            PluginContractMeta::new(GROUP_COMPUTER_POLICY, EntityScope::Agent)
                .kind(PluginGroupKind::Policy)
                .binary(crate::contract::COMPUTER_BIN_NAME),
        );
        ctx.extensions.insert(self.handle.clone());

        let handle = self.handle.clone();
        let func = annotate_contract(
            Func::on(
                "computer_policy.guard",
                [EVENT_TOOL_CALL, EVENT_TOOL_DONE, EVENT_STEP_START],
                move |inp, state| {
                    let handle = handle.clone();
                    async move {
                        if !handle.is_enabled() {
                            return Ok(Output::default());
                        }
                        let principal = inp.ctx().and_then(|c| {
                            c.trusted()
                                .get("principal")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        });
                        let call_is_subagent = inp
                            .ctx()
                            .is_some_and(|c| c.trusted().contains_key("spawn_id"));
                        match inp.event.kind.as_str() {
                            EVENT_TOOL_CALL => {
                                handle
                                    .check_tool_call_payload_with_subagent(
                                        &inp.event.payload,
                                        principal.as_deref(),
                                        call_is_subagent,
                                    )
                                    .await?;
                                Ok(Output::default())
                            }
                            EVENT_TOOL_DONE => {
                                let res = handle.handle_tool_done(inp.seq, &inp.event.payload);
                                let mut out = Output::default();
                                if res
                                    .patch
                                    .as_ref()
                                    .and_then(|p| p.get("tainted"))
                                    .and_then(Value::as_bool)
                                    == Some(true)
                                {
                                    out = out.with_tainted(true);
                                }
                                Ok(out)
                            }
                            EVENT_STEP_START => {
                                // `impromptu_core` does not carry conversation messages or
                                // `replace_messages` directives; mirror OOP `StateView::Meta` by
                                // propagating monotonic taint and escalating via `compact = true`
                                // (full pruning runs through `handle_rpc_event` / `context/compact`).
                                let pending_taint = match state_get(
                                    &state,
                                    crate::contract::STATE_KEY_TAINT_PENDING,
                                )
                                .await
                                {
                                    Ok(Some(v)) => v.as_bool() == Some(true),
                                    _ => inp.ctx().is_some_and(|c| {
                                        c.has_state()
                                            && !c.has_external_state()
                                            && c.memory_kv()
                                                .get(crate::contract::STATE_KEY_TAINT_PENDING)
                                                .and_then(Value::as_bool)
                                                == Some(true)
                                    }),
                                };
                                let mut out = Output::default();
                                if handle.is_turn_tainted(inp.seq) || pending_taint {
                                    out = out.with_tainted(true);
                                }
                                let keep = handle.config().keep_last_screenshots;
                                let est = handle.inner.inline_frames_estimate.load(Ordering::Acquire);
                                if est > keep {
                                    out = out.with_compact(true);
                                }
                                Ok(out)
                            }
                            _ => Ok(Output::default()),
                        }
                    }
                },
            )
            .with_priority(-50),
            "Computer-use SSRF/allowlist/grant guard, sensitive-action gate, monotonic taint, and rolling screenshot pruning",
            &[],
            &[],
            &[],
            &[],
        )
        .with_meta_field("scope", json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

/// Returns `true` when `(modifiers, key)` is a standard clipboard copy, cut,
/// or paste shortcut (`Ctrl/Meta+{C,X,V}` with or without `Shift`/`Alt`,
/// `Ctrl+Insert`, or `Shift+Insert`).
pub fn is_clipboard_chord(modifiers: &[KeyModifier], key: &str) -> bool {
    let has_ctrl = modifiers.contains(&KeyModifier::Control);
    let has_meta = modifiers.contains(&KeyModifier::Meta);
    let has_shift = modifiers.contains(&KeyModifier::Shift);
    let lower = key.trim().to_ascii_lowercase();
    ((has_ctrl || has_meta) && matches!(lower.as_str(), "c" | "x" | "v"))
        || ((has_ctrl || has_shift) && lower == "insert")
}

fn opt_strict_str<'a>(args: &'a Value, field: &str) -> Result<Option<&'a str>, String> {
    match args.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!(
            "{POLICY_BLOCKED_PREFIX} argument '{field}' must be a string"
        )),
    }
}

fn state_has_taint_pending(state: Option<&Value>) -> bool {
    state
        .and_then(|s| s.get("plugin_state"))
        .and_then(|ps| ps.get(crate::contract::STATE_KEY_TAINT_PENDING))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Determines whether a `tool.done` event for `tool_name` exposed untrusted
/// external content. Fails closed (`true`) on successful observation tools
/// unless the structured JSON receipt explicitly reports `untrusted: false`
/// (which only happens for an untouched `about:blank` isolated browser page).
pub fn tool_done_observed_untrusted(tool_name: &str, payload: &Value) -> bool {
    let ok = payload
        .get("ok")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            payload
                .get("result")
                .and_then(|r| r.get("output"))
                .and_then(|o| o.get("Ok"))
                .is_some()
        });
    if !ok {
        return false;
    }
    if tool_name == TOOL_COMPUTER_HOST_OPEN {
        return true;
    }
    let output_text = payload
        .get("result")
        .and_then(|r| r.get("output"))
        .and_then(|o| o.get("Ok").or(Some(o)))
        .and_then(Value::as_str);

    if let Some(text) = output_text {
        if let Some(flag) = parse_untrusted_flag(text) {
            return flag;
        }
    }

    // Fail closed for observation/navigation/action tools when output lacks an
    // explicit `untrusted: false` marker.
    matches!(
        tool_name,
        TOOL_COMPUTER_SNAPSHOT
            | TOOL_COMPUTER_SCREENSHOT
            | TOOL_COMPUTER_ZOOM
            | TOOL_COMPUTER_ACT
            | TOOL_COMPUTER_NAVIGATE
            | TOOL_COMPUTER_HOST_OPEN
    )
}

fn parse_untrusted_flag(text: &str) -> Option<bool> {
    // Snapshot responses start with a single JSON header line followed by the
    // nonced `<untrusted_computer>` block; all other tools emit pure JSON.
    let parsed = serde_json::from_str::<Value>(text).ok().or_else(|| {
        let first = text.lines().next()?;
        serde_json::from_str::<Value>(first).ok()
    })?;
    parsed
        .get("untrusted")
        .and_then(Value::as_bool)
        .or_else(|| {
            parsed
                .get("target")
                .and_then(|t| t.get("untrusted"))
                .and_then(Value::as_bool)
        })
}

fn parse_http_url(raw: &str, allow_http: bool) -> Result<(Url, String, u16), String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} URL must be non-empty without control characters"
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        format!(
            "{POLICY_BLOCKED_PREFIX} invalid URL '{}': {e}",
            scrub_url_for_display(trimmed)
        )
    })?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        "http" => {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} plaintext http:// is disabled (set plugins.computer_policy.allow_http = true)"
            ));
        }
        other => {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} blocked URL scheme '{other}://' (only http:// and https:// are permitted)"
            ));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} URLs with embedded userinfo credentials are not permitted"
        ));
    }
    let raw_host = parsed.host_str().ok_or_else(|| {
        format!(
            "{POLICY_BLOCKED_PREFIX} URL '{}' is missing a host",
            scrub_url_for_display(trimmed)
        )
    })?;
    let host = normalize_host(raw_host);
    if host.is_empty() {
        return Err(format!("{POLICY_BLOCKED_PREFIX} URL host is empty"));
    }
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if parsed.scheme() == "https" { 443 } else { 80 });
    Ok((parsed, host, port))
}

fn parse_cdp_endpoint(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} CDP endpoint must be non-empty without control characters"
        ));
    }
    let parsed = Url::parse(trimmed).map_err(|e| {
        format!(
            "{POLICY_BLOCKED_PREFIX} invalid CDP endpoint '{}': {e}",
            scrub_url_for_display(trimmed)
        )
    })?;
    if !matches!(parsed.scheme(), "ws" | "http") {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} unsupported CDP endpoint scheme '{}://' (expected ws:// or http://)",
            parsed.scheme()
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} CDP endpoint must not contain embedded userinfo credentials"
        ));
    }
    if parsed.host_str().is_none() {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} CDP endpoint is missing a host"
        ));
    }
    Ok(parsed)
}

fn check_url_phase1(
    cfg: &ComputerPolicyConfig,
    raw_url: &str,
    allow_about_blank: bool,
    tool_name: &str,
    granted: bool,
) -> Result<Option<(Url, String, u16, bool)>, String> {
    let trimmed = raw_url.trim();
    if allow_about_blank && trimmed.eq_ignore_ascii_case("about:blank") {
        return Ok(None);
    }
    let (url, host, port) = parse_http_url(trimmed, cfg.allow_http)?;
    if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, &host, port) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked host '{host}' (matched deny_hosts '{pat}')"
        ));
    }
    if cfg.deny_metadata && is_metadata_host(&host) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked cloud metadata endpoint '{host}' (SSRF protection)"
        ));
    }
    let explicitly_allowed = find_matching_pattern(&cfg.allow_hosts, &host, port).is_some();
    if cfg.deny_private_cidrs && !explicitly_allowed && is_private_or_loopback_host(&host) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked private/loopback host '{host}' (SSRF protection)"
        ));
    }
    if !explicitly_allowed && !granted {
        let display = scrub_url_for_display(trimmed);
        return Err(format!(
            "{NETWORK_BLOCKED_PREFIX} host '{host}' is not in plugins.computer_policy.allow_hosts \
             (url={display}). Request approval via \
             request_tool_access(tool=\"{tool_name}\", action=\"net\", target=\"{host}\", reason=\"...\")."
        ));
    }
    Ok(Some((url, host, port, explicitly_allowed)))
}

/// Validates a single resolved IP address against `deny_hosts`, metadata, and
/// private/loopback/CGNAT/ULA/transition CIDRs.
pub fn check_resolved_ip(
    cfg: &ComputerPolicyConfig,
    ip: IpAddr,
    port: u16,
    allow_loopback_for_localhost: bool,
) -> Result<(), String> {
    let canonical = canonical_ip_addr(ip);
    let canonical_str = canonical.to_string();
    let raw_str = ip.to_string();
    let embedded_str = match canonical {
        IpAddr::V6(v6) => embedded_transition_ipv4(v6).map(|v4| v4.to_string()),
        IpAddr::V4(_) => None,
    };

    if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, &canonical_str, port)
        .or_else(|| find_matching_pattern(&cfg.deny_hosts, &raw_str, port))
        .or_else(|| {
            embedded_str
                .as_deref()
                .and_then(|emb| find_matching_pattern(&cfg.deny_hosts, emb, port))
        })
    {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked resolved IP '{canonical_str}' (matched deny_hosts '{pat}')"
        ));
    }

    if cfg.deny_metadata && is_metadata_ip(canonical) {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked cloud metadata IP '{canonical_str}' (SSRF protection)"
        ));
    }

    let ip_explicitly_allowed = cfg.allow_hosts.iter().any(|pat| {
        let (phost, pport) = split_pattern_host_port(pat);
        if pport.is_some_and(|p| p != port) {
            return false;
        }
        !phost.is_empty() && canonical_ip(&phost) == Some(canonical)
    });
    let localhost_waived = allow_loopback_for_localhost && canonical.is_loopback();

    if cfg.deny_private_cidrs
        && !ip_explicitly_allowed
        && !localhost_waived
        && is_private_or_loopback_ip(canonical)
    {
        return Err(format!(
            "{POLICY_BLOCKED_PREFIX} blocked private/loopback resolved IP '{canonical_str}' (SSRF protection)"
        ));
    }
    Ok(())
}

/// Returns `true` when `url` represents an external/untrusted target (only
/// `about:blank` in an isolated/non-attached browser is treated as untainted).
pub fn is_untrusted_url(url: &str, attached: bool) -> bool {
    if attached {
        return true;
    }
    let trimmed = url.trim();
    !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("about:blank")
}

fn find_matching_pattern<'a>(patterns: &'a [String], host: &str, port: u16) -> Option<&'a str> {
    patterns
        .iter()
        .map(String::as_str)
        .find(|pat| pattern_matches(host, port, pat))
}

fn split_pattern_host_port(raw: &str) -> (String, Option<u16>) {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some((inside, after)) = rest.split_once(']') {
            let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
            if after.is_empty() || port.is_some() {
                return (normalize_host(inside), port);
            }
            return (String::new(), None);
        }
        return (String::new(), None);
    }
    // Bare IPv6 literal has >= 2 colons and no port.
    if trimmed.matches(':').count() == 1 {
        if let Some((h, p)) = trimmed.rsplit_once(':') {
            if let Ok(port) = p.parse::<u16>() {
                return (normalize_host(h), Some(port));
            }
            return (String::new(), None);
        }
    }
    (normalize_host(trimmed), None)
}

fn pattern_matches(host: &str, port: u16, pattern: &str) -> bool {
    let (pat, pat_port) = split_pattern_host_port(pattern);
    if pat.is_empty() {
        return false;
    }
    if pat_port.is_some_and(|p| p != port) {
        return false;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        return !suffix.is_empty()
            && canonical_ip(host).is_none()
            && host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.';
    }
    if let (Some(hip), Some(pip)) = (canonical_ip(host), canonical_ip(&pat)) {
        return hip == pip;
    }
    host == pat
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub fn canonical_ip_addr(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let segs = v6.segments();
                if segs[..6] == [0, 0, 0, 0, 0, 0]
                    && !matches!((segs[6], segs[7]), (0, 0) | (0, 1))
                {
                    let hi = segs[6].to_be_bytes();
                    let lo = segs[7].to_be_bytes();
                    IpAddr::V4(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]))
                } else {
                    IpAddr::V6(v6)
                }
            }
        },
        v4 => v4,
    }
}

fn embedded_transition_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let segs = v6.segments();
    // NAT64 well-known prefix 64:ff9b::/96 (RFC 6052).
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    // 6to4 prefix 2002::/16 (RFC 3056).
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    None
}

fn canonical_ip(host: &str) -> Option<IpAddr> {
    let ip: IpAddr = host.parse().ok()?;
    Some(canonical_ip_addr(ip))
}

pub fn is_metadata_ip(ip: IpAddr) -> bool {
    const AWS_IMDS_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);
    match canonical_ip_addr(ip) {
        IpAddr::V4(v4) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        IpAddr::V6(v6) => {
            v6 == AWS_IMDS_V6
                || embedded_transition_ipv4(v6).is_some_and(|v4| is_metadata_ip(IpAddr::V4(v4)))
        }
    }
}

pub fn is_metadata_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if matches!(
        norm.as_str(),
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return true;
    }
    canonical_ip(&norm).is_some_and(is_metadata_ip)
}

pub fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
    match canonical_ip_addr(ip) {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                || a >= 240
                || (a == 198 && (b == 18 || b == 19))
                || (a == 100 && (64..=127).contains(&b))
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let seg0 = segs[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
                || (seg0 & 0xffc0) == 0xfec0
                || segs[..4] == [0x0100, 0, 0, 0]
                || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
                || embedded_transition_ipv4(v6)
                    .is_some_and(|v4| is_private_or_loopback_ip(IpAddr::V4(v4)))
        }
    }
}

pub fn is_private_or_loopback_host(host: &str) -> bool {
    let norm = normalize_host(host);
    if is_loopback_host(&norm) || norm.ends_with(".localhost") || norm.ends_with(".local") {
        return true;
    }
    canonical_ip(&norm).is_some_and(is_private_or_loopback_ip)
}
