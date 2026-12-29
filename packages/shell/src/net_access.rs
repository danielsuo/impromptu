//! Outbound `net:<domain>` authorization via [`impromptu_core::tool::ToolAuthorizer`],
//! strict domain normalization/matching, and structured `[safe_shell:network_blocked]`
//! escalation diagnostics.
//!
//! This module stays completely Store-free: concrete grant lookup, multi-store scoping, and
//! per-alias single-use `allow_once` consumption are supplied by an injected (or
//! [`Context::extensions`]-installed) [`ToolAuthorizer`].

pub use crate::net_hosts::{
    extract_command_net_targets, scrub_command_preview, CommandNetTargets,
};
use crate::contract::TOOL_RUN_SHELL_COMMAND;
use crate::net_hosts::{detect_network_isolation_failure, is_loopback_host};
use crate::POLICY_CHECK_TIMEOUT;
use impromptu_core::pkg::runtime::opt_trimmed;
pub use impromptu_core::tool::NetGrantDecision;
use impromptu_core::tool::{NetAccessRequest, ToolAuthorizer};
use impromptu_core::Context;
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub use crate::loop_breaker::SAFE_SHELL_NETWORK_BLOCKED_PREFIX;
use crate::loop_breaker::{
    NET_BLOCKED_DENY_MARKER, NET_BLOCKED_MANDATORY_MARKER, NET_BLOCKED_NO_HOST_MARKER,
    TOOL_REQUEST_TOOL_ACCESS,
};

const MAX_DNS_HOST_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const MAX_HINT_HOSTS: usize = 8;
const MAX_HINT_HOST_LIST_CHARS: usize = 384;

fn is_strict_subdomain(host: &str, suffix: &str) -> bool {
    !suffix.is_empty()
        && host.len() > suffix.len() + 1
        && host.ends_with(suffix)
        && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
}

fn validate_ascii_dns_host(raw: &str, is_wildcard: bool, original: &str) -> Result<String, String> {
    let host = raw.strip_suffix('.').unwrap_or(raw);
    let max_len = if is_wildcard {
        MAX_DNS_HOST_LEN - 2
    } else {
        MAX_DNS_HOST_LEN
    };
    if host.is_empty() {
        return Err(format!("invalid net target '{original}': host cannot be empty"));
    }
    if host.len() > max_len {
        return Err(format!(
            "invalid net target '{original}': host exceeds {MAX_DNS_HOST_LEN} bytes"
        ));
    }
    let mut label_count = 0usize;
    let mut last_label = "";
    for label in host.split('.') {
        if label.is_empty() {
            return Err(format!(
                "invalid net target '{original}': host contains an empty label"
            ));
        }
        if label.len() > MAX_DNS_LABEL_LEN {
            return Err(format!(
                "invalid net target '{original}': label exceeds {MAX_DNS_LABEL_LEN} bytes"
            ));
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err(format!(
                "invalid net target '{original}': label cannot start or end with '-'"
            ));
        }
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return Err(format!(
                "invalid net target '{original}': host contains invalid characters"
            ));
        }
        label_count += 1;
        last_label = label;
    }
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid net target '{original}': top-level label cannot be all-numeric"
        ));
    }
    if is_wildcard && label_count < 2 {
        return Err(format!(
            "invalid net target '{original}': wildcard suffix must have at least two labels"
        ));
    }
    Ok(host.to_ascii_lowercase())
}

fn normalize_dns_host_via_url(
    raw_host: &str,
    is_wildcard: bool,
    original: &str,
) -> Result<String, String> {
    let stripped = raw_host.strip_suffix('.').unwrap_or(raw_host);
    if stripped.is_empty() || stripped.starts_with('.') || stripped.ends_with('.') {
        return Err(format!(
            "invalid net target '{original}': malformed or empty host label"
        ));
    }
    let url = Url::parse(&format!("http://{stripped}"))
        .map_err(|_| format!("invalid net target '{original}': malformed host"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!("invalid net target '{original}': malformed host"));
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| format!("invalid net target '{original}': missing host"))?;
    if host_str.starts_with('[') || host_str.parse::<IpAddr>().is_ok() {
        return Err(format!(
            "invalid net target '{original}': malformed host or non-canonical IP literal"
        ));
    }
    validate_ascii_dns_host(host_str, is_wildcard, original)
}

fn normalize_http_url_host(trimmed: &str) -> Result<String, String> {
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "invalid net target: malformed URL".to_string())?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err("invalid net target: only http:// and https:// URLs are accepted".into());
    }
    let first_delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let raw_auth = &rest[..first_delim];
    if raw_auth.contains('\\') {
        return Err("invalid net target: backslash is not allowed in URL authority".into());
    }
    if raw_auth.is_empty() {
        return Err("invalid net target: missing URL host".into());
    }
    if raw_auth.contains('@') {
        return Err("invalid net target: URL userinfo is not allowed".into());
    }
    if raw_auth.contains(['*', '?', '%']) {
        return Err(
            "invalid net target: wildcards and percent-encoding are not allowed in URL host".into(),
        );
    }
    let url = Url::parse(trimmed).map_err(|_| "invalid net target: malformed URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("invalid net target: only http:// and https:// URLs are accepted".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("invalid net target: URL userinfo is not allowed".into());
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| "invalid net target: missing URL host".to_string())?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let ip = inner
            .parse::<Ipv6Addr>()
            .map_err(|_| "invalid net target: malformed IPv6 host".to_string())?;
        return Ok(ip.to_string());
    }
    if let Ok(ip) = host_str.parse::<Ipv4Addr>() {
        let raw_host = raw_auth.split(':').next().unwrap_or("");
        if raw_host.parse::<Ipv4Addr>().is_err() {
            return Err("invalid net target: non-canonical IPv4 literal".into());
        }
        return Ok(ip.to_string());
    }
    validate_ascii_dns_host(host_str, false, host_str)
}

/// Validates and normalizes a `net:<domain>` grant target into a canonical lowercase/IDNA DNS host,
/// bracket-free IPv4/IPv6 literal, or multi-label `*.<suffix>` wildcard (`>= 2` labels).
pub fn normalize_net_grant_target(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("invalid net target: whitespace and control characters are not allowed".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid net target: target cannot be empty".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("invalid net target: whitespace and control characters are not allowed".into());
    }
    if trimmed.contains("://") {
        return normalize_http_url_host(trimmed);
    }
    if trimmed.contains('@') {
        return Err("invalid net target: userinfo is not allowed".into());
    }
    if trimmed.contains(['/', '\\', '#']) {
        return Err(format!(
            "invalid net target '{trimmed}': bare host cannot include a path or fragment"
        ));
    }
    if trimmed.contains(['?', '[', ']', '%']) {
        return Err(format!(
            "invalid net target '{trimmed}': glob characters, brackets, and percent-encoding are not allowed"
        ));
    }
    if trimmed == "*" {
        return Err("invalid net target '*': bare wildcard is not allowed".into());
    }
    if let Some(suffix) = trimmed.strip_prefix("*.") {
        if suffix.contains('*') {
            return Err(format!(
                "invalid net target '{trimmed}': only a single leading '*.' wildcard is allowed"
            ));
        }
        if suffix.contains(':') || suffix.parse::<IpAddr>().is_ok() {
            return Err(format!(
                "invalid net target '{trimmed}': wildcard cannot target an IP literal or port"
            ));
        }
        let norm_suffix = normalize_dns_host_via_url(suffix, true, trimmed)?;
        return Ok(format!("*.{norm_suffix}"));
    }
    if trimmed.contains('*') {
        return Err(format!(
            "invalid net target '{trimmed}': only a leading '*.<suffix>' wildcard is allowed"
        ));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if trimmed.contains(':') {
        return Err(format!(
            "invalid net target '{trimmed}': unexpected ':' (use a bare host, IP literal, or http(s):// URL)"
        ));
    }
    normalize_dns_host_via_url(trimmed, false, trimmed)
}

fn clean_url_host(url: &Url) -> Option<String> {
    let host_str = url.host_str()?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().ok().map(|ip| ip.to_string());
    }
    let clean = host_str.trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

fn extract_host_for_deny(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if !trimmed.contains("://")
        && trimmed.starts_with("*.")
        && !trimmed.contains(['@', '/', '\\', '?', '#'])
    {
        if let Ok(norm) = normalize_net_grant_target(trimmed) {
            return Some(norm);
        }
        let clean = trimmed.trim_end_matches('.').to_ascii_lowercase();
        return (clean.len() > 2).then_some(clean);
    }
    if trimmed.contains("://") {
        let url = Url::parse(trimmed).ok()?;
        return clean_url_host(&url);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let url = Url::parse(&format!("http://{trimmed}")).ok()?;
    clean_url_host(&url)
}

/// Returns `true` when an active `net:` allow grant pattern strictly covers `target`.
/// `*.example.com` matches strict subdomains only, never the apex `example.com`.
pub fn net_grant_covers_target(grant_pattern: &str, target: &str) -> bool {
    let Ok(pat) = normalize_net_grant_target(grant_pattern) else {
        return false;
    };
    let Ok(tgt) = normalize_net_grant_target(target) else {
        return false;
    };
    if pat == tgt {
        return true;
    }
    let Some(pat_suffix) = pat.strip_prefix("*.") else {
        return false;
    };
    if let Some(tgt_suffix) = tgt.strip_prefix("*.") {
        return tgt_suffix == pat_suffix || is_strict_subdomain(tgt_suffix, pat_suffix);
    }
    tgt.parse::<IpAddr>().is_err() && is_strict_subdomain(&tgt, pat_suffix)
}

/// Returns `true` when a `net:` deny pattern (including broad operator rules such as `*` and
/// `*.tld`) matches or overlaps `raw_target`. Fails closed (`true`) on unparseable targets.
pub fn net_deny_matches_target(pattern: &str, raw_target: &str) -> bool {
    let pat = match normalize_net_grant_target(pattern) {
        Ok(norm) => norm,
        Err(_) => pattern.trim().trim_end_matches('.').to_ascii_lowercase(),
    };
    if pat.is_empty() {
        return false;
    }
    let Some(host) = extract_host_for_deny(raw_target) else {
        return true;
    };
    if let Some(pat_suffix) = pat
        .strip_prefix("*.")
        .filter(|s| !s.contains(['*', '?', '[']))
    {
        if let Some(tgt_suffix) = host.strip_prefix("*.") {
            return tgt_suffix == pat_suffix
                || is_strict_subdomain(tgt_suffix, pat_suffix)
                || is_strict_subdomain(pat_suffix, tgt_suffix);
        }
        return is_strict_subdomain(&host, pat_suffix);
    }
    if let Some(tgt_suffix) = host.strip_prefix("*.") {
        if is_strict_subdomain(&pat, tgt_suffix) {
            return true;
        }
    }
    impromptu_core::tool::glob_match(&pat, &host)
}

/// Thin, Store-free `net:<domain>` authorization handle delegating to a [`ToolAuthorizer`].
///
/// Cloning shares the underlying `Arc<dyn ToolAuthorizer>` so single-use `allow_once` grant
/// consumption and any cached connection state survive across concurrent calls and
/// `config/reload`. When no authorizer is explicitly injected, evaluation falls back to
/// `Arc<dyn ToolAuthorizer>` in [`Context::extensions`] and otherwise fails closed.
#[derive(Clone, Default)]
pub struct NetGrantResolver {
    authorizer: Option<Arc<dyn ToolAuthorizer>>,
    host_principal: Option<String>,
}

impl std::fmt::Debug for NetGrantResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetGrantResolver")
            .field("has_authorizer", &self.authorizer.is_some())
            .field("host_principal", &self.host_principal)
            .finish()
    }
}

impl NetGrantResolver {
    /// Builds a resolver backed by an injected [`ToolAuthorizer`].
    pub fn with_authorizer(authorizer: Arc<dyn ToolAuthorizer>) -> Self {
        Self {
            authorizer: Some(authorizer),
            host_principal: None,
        }
    }

    /// Sets the fallback trusted host principal (used when `ctx.trusted()["principal"]` is absent).
    pub fn with_host_principal(mut self, principal: impl Into<String>) -> Self {
        let p = principal.into();
        self.host_principal = opt_trimmed(Some(&p));
        self
    }

    pub fn host_principal(&self) -> Option<&str> {
        self.host_principal.as_deref()
    }

    /// Evaluates active `net:<domain>` grants for `hosts` via the configured [`ToolAuthorizer`]
    /// bounded by [`POLICY_CHECK_TIMEOUT`].
    ///
    /// Fails closed (`lifted = false`) on missing authorizer, missing principal, timeout,
    /// ambiguity, partial coverage, or any matching `Deny` grant.
    pub async fn evaluate_hosts(
        &self,
        hosts: &BTreeSet<String>,
        principal: Option<&str>,
        ctx: Option<&Context>,
        can_lift: bool,
        ambiguous: bool,
    ) -> NetGrantDecision {
        self.evaluate_hosts_with_timeout(
            hosts,
            principal,
            ctx,
            can_lift,
            ambiguous,
            POLICY_CHECK_TIMEOUT,
        )
        .await
    }

    async fn evaluate_hosts_with_timeout(
        &self,
        hosts: &BTreeSet<String>,
        principal: Option<&str>,
        ctx: Option<&Context>,
        can_lift: bool,
        ambiguous: bool,
        timeout: Duration,
    ) -> NetGrantDecision {
        if hosts.is_empty() {
            return NetGrantDecision {
                ambiguous,
                ..NetGrantDecision::default()
            };
        }
        let Some(authorizer) = self.authorizer.clone().or_else(|| {
            ctx.and_then(|c| c.extensions.get::<Arc<dyn ToolAuthorizer>>().map(|a| (*a).clone()))
        }) else {
            return NetGrantDecision::fail_closed(hosts, ambiguous);
        };
        let req = NetAccessRequest {
            hosts: hosts.clone(),
            principal: opt_trimmed(principal),
            can_lift,
            ambiguous,
        };
        match tokio::time::timeout(timeout, authorizer.check_net_access(ctx, &req)).await {
            Ok(mut decision) => {
                decision.ambiguous |= ambiguous;
                if !can_lift
                    || decision.ambiguous
                    || decision.mandatory
                    || !decision.denied_hosts.is_empty()
                    || !decision.unapproved_hosts.is_empty()
                {
                    decision.lifted = false;
                }
                decision
            }
            Err(_) => NetGrantDecision::fail_closed(hosts, ambiguous),
        }
    }

    pub(crate) async fn evaluate_targets(
        &self,
        targets: &CommandNetTargets,
        principal: Option<&str>,
        ctx: Option<&Context>,
        can_lift: bool,
    ) -> NetGrantDecision {
        self.evaluate_hosts(&targets.hosts, principal, ctx, can_lift, targets.ambiguous)
            .await
    }
}

fn format_host_list(hosts: &BTreeSet<String>) -> String {
    let mut out = String::new();
    let mut shown = 0usize;
    for host in hosts {
        if shown >= MAX_HINT_HOSTS {
            break;
        }
        let sep_len = if shown == 0 { 0 } else { 2 };
        if shown > 0 && out.len() + sep_len + host.len() > MAX_HINT_HOST_LIST_CHARS {
            break;
        }
        if shown > 0 {
            out.push_str(", ");
        }
        out.push_str(host);
        shown += 1;
    }
    let remaining = hosts.len().saturating_sub(shown);
    if remaining > 0 {
        out.push_str(&format!(" (+{remaining} more)"));
    }
    out
}

pub(crate) fn merge_extra_output_decision(
    decision: &mut NetGrantDecision,
    extra: NetGrantDecision,
) {
    decision.denied_hosts.extend(extra.denied_hosts);
    let has_non_loopback = decision
        .unapproved_hosts
        .iter()
        .chain(extra.unapproved_hosts.iter())
        .any(|h| !is_loopback_host(h));
    for host in extra.unapproved_hosts {
        if has_non_loopback && is_loopback_host(&host) {
            continue;
        }
        decision.unapproved_hosts.insert(host);
    }
}

pub(crate) fn render_network_blocked_hint(command: &str, decision: &NetGrantDecision) -> String {
    if decision.mandatory {
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network isolation is mandatory ({NET_BLOCKED_MANDATORY_MARKER}) and cannot be escalated. Do not call {TOOL_REQUEST_TOOL_ACCESS} or attempt to bypass the sandbox; adapt or report the blocker."
        );
    }
    if !decision.denied_hosts.is_empty() {
        let hosts = format_host_list(&decision.denied_hosts);
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is blocked by an {NET_BLOCKED_DENY_MARKER} for host(s): {hosts}. Do not retry, re-request, or bypass the sandbox; adapt or report the blocker."
        );
    }
    if let Some(first) = decision.unapproved_hosts.iter().next() {
        let hosts = format_host_list(&decision.unapproved_hosts);
        let preview = scrub_command_preview(command);
        let cmd_json = serde_json::to_string(&preview).unwrap_or_else(|_| format!("{preview:?}"));
        let target_json = serde_json::to_string(first).unwrap_or_else(|_| format!("{first:?}"));
        let repeat_note = if decision.unapproved_hosts.len() > 1 {
            " (repeat for each unapproved host)"
        } else {
            ""
        };
        let retry_clause = if decision.ambiguous {
            "then retry with an explicit literal target host/URL once granted"
        } else {
            "then retry once granted"
        };
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is isolated by safe_shell. Unapproved host(s): {hosts}. Request approval with {TOOL_REQUEST_TOOL_ACCESS}(tool=\"{TOOL_RUN_SHELL_COMMAND}\", action=\"net\", target={target_json}, command={cmd_json}, reason=\"<why>\"){repeat_note}, {retry_clause}. Do not loop or bypass the sandbox."
        );
    }
    format!(
        "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is isolated by safe_shell and {NET_BLOCKED_NO_HOST_MARKER} from the command. Re-run with an explicit literal target host/URL (or report the blocker); do not bypass the sandbox."
    )
}

/// Inputs for pure [`format_network_blocked_hint`] evaluation (including restricted-container
/// tests where `CLONE_NEWNET` is unavailable).
#[derive(Debug, Clone, Copy)]
pub struct NetworkBlockedHintInput<'a> {
    pub command: &'a str,
    pub exit_code: i32,
    pub stdout: &'a str,
    pub stderr: &'a str,
    pub netns_applied: bool,
    pub decision: &'a NetGrantDecision,
}

/// Returns a structured `[safe_shell:network_blocked]` diagnostic line when `netns_applied` is
/// `true`, `exit_code != 0`, and the execution matches a network-isolation failure signature.
pub fn format_network_blocked_hint(input: NetworkBlockedHintInput<'_>) -> Option<String> {
    if !input.netns_applied || input.exit_code == 0 || input.decision.lifted {
        return None;
    }
    let targets = extract_command_net_targets(input.command);
    let (is_net_fail, output_hosts) = detect_network_isolation_failure(
        input.command,
        &targets,
        input.exit_code,
        input.stdout,
        input.stderr,
    );
    if !is_net_fail {
        return None;
    }
    let mut merged = input.decision.clone();
    if !merged.mandatory {
        let extra: BTreeSet<String> = output_hosts.difference(&targets.hosts).cloned().collect();
        if !extra.is_empty() {
            let extra_dec = NetGrantDecision::fail_closed(&extra, merged.ambiguous);
            merge_extra_output_decision(&mut merged, extra_dec);
        }
    }
    Some(render_network_blocked_hint(input.command, &merged))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loop_breaker::{classify_network_blocked_line, NetworkBlockedKind};
    use impromptu_core::tool::{
        evaluate_net_grants, DefaultTaintAuthorizer, DoorClass, NetGrant, NetGrantEffect,
        ToolAuthState, ToolInvocation,
    };
    use impromptu_core::RefFut;
    use std::collections::BTreeMap;

    fn eval_req(
        hosts: &BTreeSet<String>,
        grants: &[NetGrant],
        alias: &str,
        consumed: &mut BTreeMap<String, BTreeSet<String>>,
    ) -> NetGrantDecision {
        let req = NetAccessRequest {
            hosts: hosts.clone(),
            principal: Some("agent:w1".into()),
            can_lift: true,
            ambiguous: false,
        };
        evaluate_net_grants(
            &req,
            grants,
            alias,
            consumed,
            net_grant_covers_target,
            net_deny_matches_target,
        )
    }

    #[test]
    fn shell_net_evaluate_prefers_session_and_preserves_one_shot_on_partial_coverage() {
        let mut consumed = BTreeMap::new();
        let grants = vec![
            NetGrant {
                id: "g_once".into(),
                pattern: "a.example".into(),
                effect: NetGrantEffect::Allow,
                one_shot: true,
                created_at: 10,
            },
            NetGrant {
                id: "g_sess".into(),
                pattern: "a.example".into(),
                effect: NetGrantEffect::Allow,
                one_shot: false,
                created_at: 20,
            },
        ];
        let only_a = BTreeSet::from(["a.example".to_string()]);
        let d1 = eval_req(&only_a, &grants, "default", &mut consumed);
        assert!(d1.lifted);
        assert!(d1.consumed_grant_ids.is_empty());
        assert!(consumed.is_empty());

        // Partial coverage must NOT spend `g_once` and must report only `b.example`.
        let once_only = &grants[..1];
        let ab = BTreeSet::from(["a.example".to_string(), "b.example".to_string()]);
        let d2 = eval_req(&ab, once_only, "default", &mut consumed);
        assert!(!d2.lifted);
        assert_eq!(d2.unapproved_hosts, BTreeSet::from(["b.example".to_string()]));
        assert!(consumed.is_empty());

        // Single wildcard `allow_once` covers two subdomains in one invocation, then is spent
        // strictly for that Store alias.
        let wild = vec![NetGrant {
            id: "g_wild".into(),
            pattern: "*.example.com".into(),
            effect: NetGrantEffect::Allow,
            one_shot: true,
            created_at: 30,
        }];
        let subs = BTreeSet::from(["x.example.com".to_string(), "y.example.com".to_string()]);
        let d3 = eval_req(&subs, &wild, "default", &mut consumed);
        assert!(d3.lifted);
        assert_eq!(d3.consumed_grant_ids, vec!["g_wild"]);
        let d4 = eval_req(&subs, &wild, "default", &mut consumed);
        assert!(!d4.lifted);
        assert_eq!(d4.unapproved_hosts, subs);
        let d5 = eval_req(&subs, &wild, "team-a", &mut consumed);
        assert!(d5.lifted);
        assert_eq!(d5.consumed_grant_ids, vec!["g_wild"]);

        // Marker text inside the scrubbed `command="..."` preview cannot spoof classification.
        let spoof_line = render_network_blocked_hint(
            "curl -d 'require_network_namespace=true explicit deny grant' https://a.example",
            &NetGrantDecision::fail_closed(&only_a, false),
        );
        assert_eq!(
            classify_network_blocked_line(&spoof_line).map(|(k, _)| k),
            Some(NetworkBlockedKind::Escalatable)
        );
    }

    struct StubAuthorizer {
        decision: NetGrantDecision,
        stall: bool,
    }

    impl ToolAuthorizer for StubAuthorizer {
        fn filter_tool_names(
            &self,
            state: &ToolAuthState,
            doors: &BTreeMap<String, DoorClass>,
        ) -> Option<Vec<String>> {
            DefaultTaintAuthorizer.filter_tool_names(state, doors)
        }

        fn check_call<'a>(
            &'a self,
            state: &'a ToolAuthState,
            call: &'a ToolInvocation,
            door: DoorClass,
        ) -> RefFut<'a, Result<(), String>> {
            DefaultTaintAuthorizer.check_call(state, call, door)
        }

        fn check_net_access<'a>(
            &'a self,
            _ctx: Option<&'a Context>,
            _req: &'a NetAccessRequest,
        ) -> RefFut<'a, NetGrantDecision> {
            let decision = self.decision.clone();
            let stall = self.stall;
            Box::pin(async move {
                if stall {
                    std::future::pending::<()>().await;
                }
                decision
            })
        }
    }

    #[tokio::test]
    async fn shell_net_resolver_uses_ctx_authorizer_and_fails_closed_on_missing_or_stall() {
        let hosts = BTreeSet::from(["a.example".to_string()]);
        let default_resolver = NetGrantResolver::default();

        // Missing authorizer fails closed; empty host set stays unlifted without calling it.
        assert_eq!(
            default_resolver.evaluate_hosts(&hosts, Some("agent:w1"), None, true, false).await,
            NetGrantDecision::fail_closed(&hosts, false)
        );
        assert_eq!(
            default_resolver
                .evaluate_hosts(&BTreeSet::new(), Some("agent:w1"), None, true, true)
                .await,
            NetGrantDecision { ambiguous: true, ..Default::default() }
        );

        // Falls back to `Arc<dyn ToolAuthorizer>` installed on `Context::extensions`.
        let mut ctx = Context::new();
        let allow: Arc<dyn ToolAuthorizer> = Arc::new(StubAuthorizer {
            decision: NetGrantDecision { lifted: true, ..Default::default() },
            stall: false,
        });
        ctx.extensions.insert(allow);
        assert!(
            default_resolver
                .evaluate_hosts(&hosts, Some("agent:w1"), Some(&ctx), true, false)
                .await
                .lifted
        );

        // Clamps `lifted` to `false` when `can_lift = false`, `ambiguous = true`, or denied.
        assert!(
            !default_resolver
                .evaluate_hosts(&hosts, Some("agent:w1"), Some(&ctx), false, false)
                .await
                .lifted
        );
        assert!(
            !default_resolver
                .evaluate_hosts(&hosts, Some("agent:w1"), Some(&ctx), true, true)
                .await
                .lifted
        );
        let inconsistent = NetGrantResolver::with_authorizer(Arc::new(StubAuthorizer {
            decision: NetGrantDecision {
                lifted: true,
                denied_hosts: hosts.clone(),
                ..Default::default()
            },
            stall: false,
        }));
        assert!(
            !inconsistent.evaluate_hosts(&hosts, Some("agent:w1"), None, true, false).await.lifted
        );

        // Stalled authorizer fails closed once the timeout elapses.
        let stalled = NetGrantResolver::with_authorizer(Arc::new(StubAuthorizer {
            decision: NetGrantDecision { lifted: true, ..Default::default() },
            stall: true,
        }));
        let timed_out = stalled
            .evaluate_hosts_with_timeout(
                &hosts,
                Some("agent:w1"),
                None,
                true,
                false,
                Duration::from_millis(20),
            )
            .await;
        assert_eq!(timed_out, NetGrantDecision::fail_closed(&hosts, false));
    }
}
