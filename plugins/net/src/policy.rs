//! Pure [`Net`] (`"net"`) capability wrapper and decoupled [`SafeNet`] (`"safe_net"`)
//! outbound host / private-CIDR / cloud-metadata SSRF policy `core::Plugin`.

use crate::client::{wire_client, NetEventsConfig};
use impromptu_core::{Context, Func, Output, Plugin};
use impromptu_core::config::is_loopback_host;
use impromptu_core::annotate_contract;
use impromptu_turn::{JsonSchema, ToolCall};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub const NET_NAME: &str = "net";
pub const SAFE_NET_NAME: &str = "safe_net";
pub const EVENT_NET_REQUEST_BEFORE: &str = "net.request.before";

fn default_true() -> bool {
    true
}

/// Pure network capability `core::Plugin` (`"net"`): `http://`, `https://`, `webhook://`, and
/// `unix://` outbound `emit` handlers (pre-flighting `net.request.before`) plus `emit_event`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Net {
    pub config: NetEventsConfig,
    pub emit_tool: bool,
}

impl Net {
    pub fn new(config: NetEventsConfig) -> Self {
        let emit_tool = config.emit_tool;
        Self { config, emit_tool }
    }

    pub fn with_emit_tool(mut self, enabled: bool) -> Self {
        self.emit_tool = enabled;
        self
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        wire_client(ctx, &self.config, self.emit_tool);
        Ok(())
    }
}

impl Plugin for Net {
    fn name(&self) -> &str {
        NET_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_core::{EntityScope, PluginContractMeta};
        use impromptu_core::contracts::ContextContractExt;
        ctx.declare_plugin_contract(
            PluginContractMeta::new(NET_NAME, EntityScope::Agent)
                .kind(impromptu_core::contracts::PluginGroupKind::Capability)
                .binary("impromptu-net")
                .emit_schemes(&["http", "https", "ws", "wss"])
                .lifecycle_emits(&["external", "net.request.before"]),
        );
        Net::register(self, ctx)
    }
}

/// Decoupled agent-scope outbound network safety policy `core::Plugin` (`"safe_net"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SafeNet {
    /// Block loopback, RFC1918, CGNAT, link-local, ULA, and unspecified IP ranges (default `true`).
    #[serde(default = "default_true")]
    pub deny_private_cidrs: bool,
    /// Block cloud instance metadata hosts/IPs such as `169.254.169.254` and
    /// `metadata.google.internal` (default `true`).
    #[serde(default = "default_true")]
    pub deny_metadata: bool,
    /// Optional outbound host allowlist (exact host or `*.example.com`). An explicit entry also
    /// permits a private/loopback host unless matched by `deny_hosts` or `deny_metadata`.
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    /// Outbound host denylist (exact host or `*.example.com`). Always wins over `allow_hosts`.
    #[serde(default)]
    pub deny_hosts: Vec<String>,
}

impl Default for SafeNet {
    fn default() -> Self {
        Self {
            deny_private_cidrs: true,
            deny_metadata: true,
            allow_hosts: Vec::new(),
            deny_hosts: Vec::new(),
        }
    }
}

impl SafeNet {
    pub fn from_config_value(cfg: Option<&Value>) -> Result<Self, String> {
        let mut out = Self::default();
        if let Some(v) = cfg {
            out.apply_config_value(v)?;
        }
        Ok(out)
    }

    pub fn apply_config_value(&mut self, cfg: &Value) -> Result<(), String> {
        let Some(obj) = cfg.as_object() else {
            return Ok(());
        };
        const KNOWN: &[&str] = &[
            "enabled",
            "deny_private_cidrs",
            "deny_metadata",
            "allow_hosts",
            "deny_hosts",
        ];
        for key in obj.keys() {
            if !KNOWN.contains(&key.as_str()) {
                return Err(format!("unknown safe_net config key '{key}'"));
            }
        }
        if let Some(v) = obj.get("deny_private_cidrs") {
            self.deny_private_cidrs = v
                .as_bool()
                .ok_or_else(|| "safe_net.deny_private_cidrs must be a boolean".to_string())?;
        }
        if let Some(v) = obj.get("deny_metadata") {
            self.deny_metadata = v
                .as_bool()
                .ok_or_else(|| "safe_net.deny_metadata must be a boolean".to_string())?;
        }
        if let Some(v) = obj.get("allow_hosts") {
            self.allow_hosts = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_net.allow_hosts: {e}"))?;
        }
        if let Some(v) = obj.get("deny_hosts") {
            self.deny_hosts = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_net.deny_hosts: {e}"))?;
        }
        Ok(())
    }

    pub fn with_deny_private_cidrs(mut self, deny: bool) -> Self {
        self.deny_private_cidrs = deny;
        self
    }

    pub fn with_deny_metadata(mut self, deny: bool) -> Self {
        self.deny_metadata = deny;
        self
    }

    pub fn with_allow_hosts<I: IntoIterator<Item = S>, S: Into<String>>(mut self, hosts: I) -> Self {
        self.allow_hosts = hosts.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_deny_hosts<I: IntoIterator<Item = S>, S: Into<String>>(mut self, hosts: I) -> Self {
        self.deny_hosts = hosts.into_iter().map(Into::into).collect();
        self
    }

    /// Validates an outbound `http://`, `https://`, `webhook://`, `ws://`, or `wss://` target URL
    /// (matching RFC 3986 schemes ASCII-case-insensitively). Non-HTTP target schemes (e.g.
    /// `agent://`, `unix://`, `store://`) are ignored.
    pub fn check_target(&self, raw_target: &str) -> Result<(), String> {
        let trimmed = raw_target.trim();
        let Some(colon) = trimmed.find(':') else {
            return Ok(());
        };
        let scheme = &trimmed[..colon];
        let after_colon = &trimmed[colon + 1..];
        let normalized = if scheme.eq_ignore_ascii_case("webhook") {
            let Some(rest) = after_colon.strip_prefix("//") else {
                return Err(format!("SafeNet policy rejected invalid URL '{trimmed}'"));
            };
            format!("https://{rest}")
        } else if scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("ws")
            || scheme.eq_ignore_ascii_case("wss")
        {
            trimmed.to_string()
        } else {
            return Ok(());
        };
        let parsed = Url::parse(&normalized)
            .map_err(|e| format!("SafeNet policy rejected invalid URL '{trimmed}': {e}"))?;
        let raw_host = parsed
            .host_str()
            .ok_or_else(|| format!("SafeNet policy rejected hostless URL '{trimmed}'"))?;
        let host = normalize_host(raw_host);

        for pat in &self.deny_hosts {
            if host_matches(&host, pat) {
                return Err(format!(
                    "SafeNet policy blocked outbound host '{host}' (matched deny_hosts '{pat}')"
                ));
            }
        }

        if self.deny_metadata && is_metadata_host(&host) {
            return Err(format!(
                "SafeNet policy blocked cloud metadata endpoint '{host}' (SSRF protection)"
            ));
        }

        let active_allows: Vec<&str> = self
            .allow_hosts
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        let explicitly_allowed = active_allows.iter().any(|pat| host_matches(&host, pat));
        if !active_allows.is_empty() && !explicitly_allowed {
            return Err(format!(
                "SafeNet policy blocked outbound host '{host}': not in allow_hosts"
            ));
        }

        if self.deny_private_cidrs && !explicitly_allowed && is_private_or_loopback_host(&host) {
            return Err(format!(
                "SafeNet policy blocked private/loopback host '{host}' (SSRF protection)"
            ));
        }

        Ok(())
    }

    pub fn check_event(&self, kind: &str, payload: &Value) -> Result<(), String> {
        match kind {
            EVENT_NET_REQUEST_BEFORE => {
                if let Some(url) = payload
                    .get("url")
                    .or_else(|| payload.get("target"))
                    .and_then(Value::as_str)
                {
                    self.check_target(url)?;
                }
                Ok(())
            }
            "tool.call" => {
                let tc_val = payload.get("call").unwrap_or(payload);
                let Ok(tc) = serde_json::from_value::<ToolCall>(tc_val.clone()) else {
                    return Ok(());
                };
                if tc.name == "emit_event" {
                    if let Some(t) = tc.args.get("target").and_then(Value::as_str) {
                        self.check_target(t)?;
                    }
                    if let Some(arr) = tc.args.get("targets").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(t) = item.as_str() {
                                self.check_target(t)?;
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        ctx.extensions.insert(self.clone());
        let policy = self.clone();
        let func = annotate_contract(
            Func::on(
                "safe_net.policy",
                ["tool.call", EVENT_NET_REQUEST_BEFORE],
                move |inp, _state| {
                    let policy = policy.clone();
                    async move {
                        policy.check_event(&inp.event.kind, &inp.event.payload)?;
                        Ok(Output::default())
                    }
                },
            )
            .with_priority(-50),
            "SafeNet SSRF private-CIDR/metadata guard and allow_hosts/deny_hosts policy",
            &[],
            &[],
            &[],
            &[NET_NAME],
        )
        .with_meta_field("scope", serde_json::json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

impl Plugin for SafeNet {
    fn name(&self) -> &str {
        SAFE_NET_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        SafeNet::register(self, ctx)
    }
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn host_matches(host: &str, pattern: &str) -> bool {
    let pat = normalize_host(pattern);
    if pat.is_empty() {
        return false;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        !suffix.is_empty()
            && host.len() > suffix.len()
            && host.ends_with(suffix)
            && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
    } else {
        host == pat
    }
}

fn canonical_ip(host: &str) -> Option<IpAddr> {
    let ip: IpAddr = host.parse().ok()?;
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => Some(IpAddr::V4(v4)),
            None => Some(IpAddr::V6(v6)),
        },
        v4 => Some(v4),
    }
}

fn is_metadata_host(host: &str) -> bool {
    if matches!(
        host,
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
    ) {
        return true;
    }
    match canonical_ip(host) {
        Some(IpAddr::V4(v4)) => {
            v4 == Ipv4Addr::new(169, 254, 169, 254)
                || v4 == Ipv4Addr::new(169, 254, 170, 2)
                || v4 == Ipv4Addr::new(100, 100, 100, 200)
        }
        Some(IpAddr::V6(v6)) => v6 == "fd00:ec2::254".parse::<Ipv6Addr>().expect("valid ipv6"),
        None => false,
    }
}

fn is_private_or_loopback_host(host: &str) -> bool {
    if is_loopback_host(host) || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    match canonical_ip(host) {
        Some(IpAddr::V4(v4)) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (64..=127).contains(&b)) // RFC 6598 CGNAT
        }
        Some(IpAddr::V6(v6)) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00 // fc00::/7 ULA
                || (seg0 & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn r1_p1_safe_net_blocks_mixed_case_url_schemes() {
        let policy = SafeNet::default();
        for url in [
            "HTTP://169.254.169.254/computeMetadata/v1/",
            "HTTPS://127.0.0.1:7700/",
            "hTtP://[::1]:8080/admin",
            "HttpS://localhost/secret",
            "WEBHOOK://169.254.169.254/hook",
            "WeBhOoK://10.0.0.1/internal",
            "WS://127.0.0.1:9222/devtools",
            "WSS://169.254.169.254/ws",
        ] {
            let err = policy
                .check_event(EVENT_NET_REQUEST_BEFORE, &json!({ "url": url }))
                .expect_err(&format!("SafeNet must block mixed-case URL on net.request.before: {url}"));
            assert!(
                err.contains("SafeNet"),
                "unexpected SafeNet error for {url}: {err}"
            );
            let err2 = policy
                .check_event(
                    "tool.call",
                    &json!({ "id": "c1", "name": "emit_event", "args": { "target": url } }),
                )
                .expect_err(&format!("SafeNet must block mixed-case URL on emit_event: {url}"));
            assert!(err2.contains("SafeNet"), "unexpected emit_event err for {url}: {err2}");
        }

        let restricted = SafeNet {
            allow_hosts: vec!["api.example.com".into()],
            ..SafeNet::default()
        };
        assert!(restricted
            .check_event(EVENT_NET_REQUEST_BEFORE, &json!({ "target": "HTTPS://evil.example.org/x" }))
            .is_err());
        restricted
            .check_event(EVENT_NET_REQUEST_BEFORE, &json!({ "target": "HTTPS://api.example.com/v1" }))
            .expect("allowed public domain with uppercase scheme passes");
    }
}
