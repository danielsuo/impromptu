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

use crate::backend::TargetSensitivity;
use crate::config::{ComputerPolicyConfig, GROUP_COMPUTER_POLICY};
use crate::contract::{
    ActKind, CompactParams, CompactResult, NavigateAction, SessionAction, SessionMode,
    EVENT_STEP_START, EVENT_TOOL_CALL, EVENT_TOOL_DONE, NETWORK_BLOCKED_PREFIX,
    POLICY_BLOCKED_PREFIX, TOOL_COMPUTER_ACT, TOOL_COMPUTER_NAVIGATE, TOOL_COMPUTER_SCREENSHOT,
    TOOL_COMPUTER_SESSION, TOOL_COMPUTER_SNAPSHOT, TOOL_COMPUTER_ZOOM,
};
use crate::framing::scrub_url_for_display;
use crate::net_grants::{NetGrantResolver, NetGrantVerdict};
use crate::pruning::{
    count_inline_parts_in_tool_done, is_computer_screenshot_tool, prune_computer_screenshots,
};
use async_trait::async_trait;
use impromptu_core::config::is_loopback_host;
use impromptu_core::contracts::{ContextContractExt, PluginGroupKind};
use impromptu_core::{
    annotate_contract, lock_or_recover, Context, EntityScope, Func, Output, Plugin,
    PluginContractMeta,
};
use impromptu_turn::plugin::{EventHandleResult, EventParams};
use impromptu_turn::{
    ContextTurnExt, InputTurnExt, OutputTurnExt, StatePatch, ToolCall, TurnState,
};
use reqwest::Url;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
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

        if cfg.deny_metadata && is_metadata_host(&host) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} CDP attach blocked for cloud metadata host '{host}'"
            ));
        }
        if let Some(pat) = find_matching_pattern(&cfg.deny_hosts, &host, port) {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} CDP attach blocked for '{host}' (matched deny_hosts '{pat}')"
            ));
        }
        if find_matching_pattern(&cfg.allow_attach_hosts, &host, port).is_none() {
            return Err(format!(
                "{POLICY_BLOCKED_PREFIX} CDP attach host '{host}:{port}' is not in \
                 plugins.computer_policy.allow_attach_hosts"
            ));
        }
        // Phase-2 DNS check for non-IP attach hosts so `allow_attach_hosts`
        // cannot be spoofed to a metadata IP.
        if canonical_ip(&host).is_none() {
            let ips = self.resolve_dns(&host, port, cfg.dns_timeout_ms).await?;
            for ip in ips {
                let canon = canonical_ip_addr(ip);
                if cfg.deny_metadata && is_metadata_ip(canon) {
                    return Err(format!(
                        "{POLICY_BLOCKED_PREFIX} CDP attach host '{host}' resolved to metadata IP '{canon}'"
                    ));
                }
                if is_loopback_host(&host) && !canon.is_loopback() {
                    return Err(format!(
                        "{POLICY_BLOCKED_PREFIX} CDP attach loopback host '{host}' resolved to non-loopback IP '{canon}'"
                    ));
                }
            }
        }
        Ok(parsed)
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
                let lease_key = impromptu_core::config::opt_trimmed(ctx.principal)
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
        match ev.kind.as_str() {
            EVENT_TOOL_CALL => {
                self.check_tool_call_payload(&ev.payload, principal).await?;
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
                if let Some(raw_state) = ev
                    .state
                    .filter(|s| s.get("messages").is_some_and(Value::is_array))
                {
                    if let Ok(st) = serde_json::from_value::<TurnState>(raw_state) {
                        let outcome = prune_computer_screenshots(&st.messages, keep);
                        self.inner
                            .inline_frames_estimate
                            .store(outcome.remaining_count, Ordering::Release);
                        let patch = (outcome.messages.is_some() || tainted.is_some()).then(|| {
                            StatePatch {
                                replace_messages: outcome.messages,
                                tainted,
                                ..StatePatch::default()
                            }
                        });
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
                let patch = tainted.map(|t| StatePatch {
                    tainted: Some(t),
                    ..StatePatch::default()
                });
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
        let Ok(tc) = serde_json::from_value::<ToolCall>(payload.clone()) else {
            return Ok(());
        };
        match tc.name.as_str() {
            TOOL_COMPUTER_SESSION => {
                let action = tc
                    .args
                    .get("action")
                    .and_then(|v| serde_json::from_value::<SessionAction>(v.clone()).ok());
                if action != Some(SessionAction::Open) {
                    return Ok(());
                }
                let mode = match tc.args.get("mode").filter(|v| !v.is_null()) {
                    Some(v) => serde_json::from_value::<SessionMode>(v.clone()).map_err(|e| {
                        format!("{POLICY_BLOCKED_PREFIX} invalid computer_session mode: {e}")
                    })?,
                    None => SessionMode::Isolated,
                };
                let cdp_url = tc.args.get("cdp_url").and_then(Value::as_str);
                if mode == SessionMode::Attach || cdp_url.is_some() {
                    let ep = cdp_url.ok_or_else(|| {
                        format!(
                            "{POLICY_BLOCKED_PREFIX} mode=\"attach\" requires a cdp_url endpoint"
                        )
                    })?;
                    self.check_attach_endpoint(ep).await?;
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
                patch: Some(StatePatch {
                    tainted: Some(true),
                    ..StatePatch::default()
                }),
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
                move |inp, _state| {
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
                        match inp.event.kind.as_str() {
                            EVENT_TOOL_CALL => {
                                handle
                                    .check_tool_call_payload(
                                        &inp.event.payload,
                                        principal.as_deref(),
                                    )
                                    .await?;
                                Ok(Output::default())
                            }
                            EVENT_TOOL_DONE => {
                                let res = handle.handle_tool_done(inp.turn(), &inp.event.payload);
                                let mut out = Output::default();
                                if let Some(patch) = res.patch {
                                    out = out.with_patch(patch);
                                }
                                Ok(out)
                            }
                            EVENT_STEP_START => {
                                let st = inp.turn_state();
                                let keep = handle.config().keep_last_screenshots;
                                let outcome = prune_computer_screenshots(&st.messages, keep);
                                handle
                                    .inner
                                    .inline_frames_estimate
                                    .store(outcome.remaining_count, Ordering::Release);
                                let mut out = Output::default();
                                if let Some(msgs) = outcome.messages {
                                    out = out.with_patch(StatePatch {
                                        replace_messages: Some(msgs),
                                        ..StatePatch::default()
                                    });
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
