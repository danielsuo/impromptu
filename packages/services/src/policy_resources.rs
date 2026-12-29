//! Resource `(action, target)` scoping, lexical path/shell/domain matching, and target
//! extraction for [`super::ToolPolicy`].

use impromptu_core::pkg::runtime::fold_lexical_path;
use impromptu_core::agent::ToolCall;
use impromptu_core::tool::{extract_shell_clauses, glob_match, tokenize_clause, unquote_word};
use reqwest::Url;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResourceAction {
    Read,
    Write,
    Exec,
    Net,
}

impl ResourceAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Exec => "exec",
            Self::Net => "net",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceTarget {
    Path { pattern: String },
    CommandPrefix { prefix: String },
    Domain { pattern: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ResourceScopeRule {
    pub action: ResourceAction,
    pub target: ResourceTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredResourceScopeRule {
    action: ResourceAction,
    target: ResourceTarget,
    #[serde(default)]
    tool: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResourceScopeRuleWire {
    Shorthand(String),
    Structured(StructuredResourceScopeRule),
}

impl<'de> Deserialize<'de> for ResourceScopeRule {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match ResourceScopeRuleWire::deserialize(deserializer)? {
            ResourceScopeRuleWire::Shorthand(s) => {
                Self::parse(&s).map_err(serde::de::Error::custom)
            }
            ResourceScopeRuleWire::Structured(st) => {
                let rule = Self { action: st.action, target: st.target, tool: st.tool };
                rule.validate().map_err(serde::de::Error::custom)?;
                Ok(rule)
            }
        }
    }
}

impl ResourceScopeRule {
    /// Parses shorthand forms:
    /// - `read_file:<path_pattern>`
    /// - `write_file:<path_pattern>`
    /// - `command:<prefix>`
    /// - `net:<domain_pattern>`
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (kind, rest) = trimmed.split_once(':').ok_or_else(|| {
            format!(
                "invalid resource scope '{trimmed}': expected '<read_file|write_file|command|net>:<target>'"
            )
        })?;
        let val = rest.trim();
        if val.is_empty() {
            return Err(format!("invalid resource scope '{trimmed}': target cannot be empty"));
        }
        let (action, target) = match kind.trim().to_ascii_lowercase().as_str() {
            "read_file" | "read" => (ResourceAction::Read, ResourceTarget::Path { pattern: val.into() }),
            "write_file" | "write" => {
                (ResourceAction::Write, ResourceTarget::Path { pattern: val.into() })
            }
            "command" | "exec" => {
                (ResourceAction::Exec, ResourceTarget::CommandPrefix { prefix: val.into() })
            }
            "net" | "domain" => (ResourceAction::Net, ResourceTarget::Domain { pattern: val.into() }),
            other => {
                return Err(format!(
                    "unknown resource scope action '{other}' (expected read_file|write_file|command|net)"
                ));
            }
        };
        let rule = Self { action, target, tool: None };
        rule.validate()?;
        Ok(rule)
    }

    pub fn validate(&self) -> Result<(), String> {
        match (&self.action, &self.target) {
            (ResourceAction::Read | ResourceAction::Write, ResourceTarget::Path { pattern }) => {
                if pattern.trim().is_empty() {
                    return Err("path resource target pattern cannot be empty".into());
                }
            }
            (ResourceAction::Exec, ResourceTarget::CommandPrefix { prefix }) => {
                if prefix.trim().is_empty() {
                    return Err("command prefix resource target cannot be empty".into());
                }
            }
            (ResourceAction::Net, ResourceTarget::Domain { pattern }) => {
                if pattern.trim().is_empty() {
                    return Err("domain resource target pattern cannot be empty".into());
                }
            }
            (act, tgt) => {
                return Err(format!(
                    "mismatched resource action '{}' and target {:?}",
                    act.as_str(),
                    tgt
                ));
            }
        }
        Ok(())
    }

    pub fn matches(&self, tool_name: &str, access: &ToolResourceAccess, allow_mode: bool) -> bool {
        if self.action != access.action {
            return false;
        }
        if let Some(t) = self.tool.as_deref() {
            if !glob_match(t, tool_name) {
                return false;
            }
        }
        match &self.target {
            ResourceTarget::Path { pattern } => {
                path_matches_pattern(pattern, &access.raw_target, allow_mode)
            }
            ResourceTarget::CommandPrefix { prefix } => {
                if allow_mode {
                    check_cmd_clauses_against(&access.raw_target, &[prefix.as_str()], 8)
                } else {
                    command_any_clause_matches_prefix(&access.raw_target, prefix)
                }
            }
            ResourceTarget::Domain { pattern } => {
                domain_matches(pattern, &access.raw_target, allow_mode)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResourceAccess {
    pub action: ResourceAction,
    pub raw_target: String,
}

/// Extracts `(action, raw_target)` from standard fs/shell/net [`ToolCall`] arguments.
pub fn extract_tool_resource_access(tc: &ToolCall) -> Option<ToolResourceAccess> {
    extract_tool_resource_accesses(tc).into_iter().next()
}

/// Extracts all `(action, raw_target)` targets from a [`ToolCall`] so multi-target
/// calls (such as `computer_session` with both `url` and `cdp_url`) cannot shadow a
/// secondary endpoint behind an empty, `about:blank`, or allowed primary URL.
pub(crate) fn extract_tool_resource_accesses(tc: &ToolCall) -> Vec<ToolResourceAccess> {
    let args = &tc.args;
    let str_arg = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let single = match tc.name.as_str() {
        "read_file" => str_arg(&["file_path", "path"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Read, raw_target }),
        "glob" | "grep" => Some(ToolResourceAccess {
            action: ResourceAction::Read,
            raw_target: str_arg(&["path", "file_path"]).unwrap_or_else(|| ".".into()),
        }),
        "edit_file" | "write_file" => str_arg(&["file_path", "path"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Write, raw_target }),
        "run_shell_command" | "shell" | "bash" => str_arg(&["command", "cmd"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Exec, raw_target }),
        "fetch" | "http_get" | "http_request" | "web_fetch" => {
            str_arg(&["url", "host", "domain"])
                .map(|raw_target| ToolResourceAccess { action: ResourceAction::Net, raw_target })
        }
        "computer_navigate" => str_arg(&["url"])
            .filter(|u| !u.eq_ignore_ascii_case("about:blank"))
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Net, raw_target }),
        "computer_session" => {
            let mut out = Vec::new();
            if let Some(url) =
                str_arg(&["url"]).filter(|u| !u.eq_ignore_ascii_case("about:blank"))
            {
                out.push(ToolResourceAccess { action: ResourceAction::Net, raw_target: url });
            }
            if let Some(cdp_url) = str_arg(&["cdp_url"]) {
                let acc = ToolResourceAccess { action: ResourceAction::Net, raw_target: cdp_url };
                if !out.contains(&acc) {
                    out.push(acc);
                }
            }
            return out;
        }
        _ => None,
    };
    single.into_iter().collect()
}

fn normalize_scope_path(raw: &str) -> Option<String> {
    let norm_slashes = raw.trim().replace('\\', "/");
    if norm_slashes.is_empty() {
        return None;
    }
    if norm_slashes.starts_with('/') {
        let folded = fold_lexical_path(Path::new(&norm_slashes));
        return Some(folded.to_string_lossy().replace('\\', "/"));
    }
    let sentinel = Path::new("/__scope_root__");
    let joined = sentinel.join(&norm_slashes);
    let folded = fold_lexical_path(&joined);
    if let Ok(rel) = folded.strip_prefix(sentinel) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if s.is_empty() {
            Some(".".into())
        } else {
            Some(s)
        }
    } else {
        // Escaped relative root via `..` — fail closed.
        None
    }
}

fn path_matches_pattern(pattern: &str, raw_target: &str, allow_mode: bool) -> bool {
    let Some(target) = normalize_scope_path(raw_target) else {
        // Root-escaping / un-normalizable paths fail closed in both modes:
        // denied in deny_resources (!allow_mode), rejected in allow_resources (allow_mode).
        return !allow_mode;
    };
    let Some(pat) = normalize_scope_path(pattern) else {
        return false;
    };
    if let Some(base) = pat.strip_suffix("/**") {
        if base == "." || base.is_empty() {
            return !target.starts_with('/');
        }
        return target == base || target.starts_with(&format!("{base}/"));
    }
    if pat == "**" {
        return !target.starts_with('/');
    }
    glob_match(&pat, &target)
}

fn is_env_assign_tok(tok: &str) -> bool {
    tok.split_once('=')
        .is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

fn normalize_shell_tokens(raw: &str, strip_env_and_basename: bool) -> Vec<String> {
    let mut toks: Vec<String> = tokenize_clause(raw)
        .into_iter()
        .map(|t| unquote_word(&t))
        .filter(|t| !t.is_empty())
        .collect();
    if strip_env_and_basename && !toks.is_empty() {
        let mut idx = 0usize;
        while idx < toks.len() {
            if toks[idx] == "env" && idx + 1 < toks.len() {
                idx += 1;
                continue;
            }
            if is_env_assign_tok(&toks[idx]) {
                idx += 1;
                continue;
            }
            break;
        }
        if idx > 0 {
            toks.drain(..idx);
        }
        if let Some(first) = toks.first_mut() {
            if let Some(base) = first.rsplit('/').next().filter(|s| !s.is_empty()) {
                *first = base.to_string();
            }
        }
    }
    toks
}

fn clause_matches_prefix(clause: &str, prefix: &str, allow_mode: bool) -> bool {
    let strip = !allow_mode;
    let c_toks = normalize_shell_tokens(clause, strip);
    let p_toks = normalize_shell_tokens(prefix, strip);
    !c_toks.is_empty()
        && !p_toks.is_empty()
        && c_toks.len() >= p_toks.len()
        && c_toks[..p_toks.len()] == p_toks[..]
}

pub fn has_unquoted_redirection_or_unclosed_quote(cmd: &str) -> bool {
    let b = cmd.as_bytes();
    let (mut q, mut i) = (0u8, 0usize);
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' {
            if i + 1 >= b.len() {
                return true;
            }
            i += 2;
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            i += 1;
            continue;
        }
        if q == 0 && matches!(c, b'>' | b'<') {
            return true;
        }
        i += 1;
    }
    q != 0
}

fn check_cmd_clauses_against(cmd: &str, prefixes: &[&str], depth: usize) -> bool {
    if depth == 0 || prefixes.is_empty() || has_unquoted_redirection_or_unclosed_quote(cmd) {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    if clauses.is_empty() {
        return false;
    }
    for sub in nested {
        if !check_cmd_clauses_against(sub, prefixes, depth - 1) {
            return false;
        }
    }
    clauses
        .into_iter()
        .all(|c| prefixes.iter().any(|p| clause_matches_prefix(c, p, true)))
}

pub fn any_rule_denies_access(
    rules: &[ResourceScopeRule],
    tool_name: &str,
    access: &ToolResourceAccess,
) -> bool {
    rules.iter().any(|r| r.matches(tool_name, access, false))
}

pub fn rules_allow_access(
    rules: &[ResourceScopeRule],
    tool_name: &str,
    access: &ToolResourceAccess,
) -> bool {
    let for_action: Vec<&ResourceScopeRule> =
        rules.iter().filter(|r| r.action == access.action).collect();
    if for_action.is_empty() {
        return true;
    }
    if access.action == ResourceAction::Exec {
        let prefixes: Vec<&str> = for_action
            .iter()
            .filter(|r| r.tool.as_deref().is_none_or(|t| glob_match(t, tool_name)))
            .filter_map(|r| match &r.target {
                ResourceTarget::CommandPrefix { prefix } => Some(prefix.as_str()),
                _ => None,
            })
            .collect();
        return check_cmd_clauses_against(&access.raw_target, &prefixes, 8);
    }
    for_action.iter().any(|r| r.matches(tool_name, access, true))
}

fn check_cmd_any_clause(cmd: &str, prefix: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    clauses.into_iter().any(|c| clause_matches_prefix(c, prefix, false))
        || nested.into_iter().any(|sub| check_cmd_any_clause(sub, prefix, depth - 1))
}

fn command_any_clause_matches_prefix(raw_cmd: &str, prefix: &str) -> bool {
    check_cmd_any_clause(raw_cmd, prefix, 8)
}

const MAX_DNS_HOST_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const MAX_SHELL_HOST_DEPTH: usize = 8;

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

fn normalize_http_url_host(trimmed: &str, original: &str) -> Result<String, String> {
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| format!("invalid net target '{original}': malformed URL"))?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(format!(
            "invalid net target '{original}': only http:// and https:// URLs are accepted"
        ));
    }
    if let Some(bs_idx) = rest.find('\\') {
        let first_delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        if bs_idx < first_delim {
            return Err(format!(
                "invalid net target '{original}': backslash is not allowed in URL authority"
            ));
        }
    }
    let raw_auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    if raw_auth.is_empty() {
        return Err(format!("invalid net target '{original}': missing URL host"));
    }
    if raw_auth.contains('@') {
        return Err(format!(
            "invalid net target '{}': URL userinfo is not allowed",
            scrub_url_userinfo(original)
        ));
    }
    if raw_auth.contains(['*', '?', '%']) {
        return Err(format!(
            "invalid net target '{original}': wildcards and percent-encoding are not allowed in URL host"
        ));
    }
    let url = Url::parse(trimmed)
        .map_err(|_| format!("invalid net target '{original}': malformed URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!(
            "invalid net target '{original}': only http:// and https:// URLs are accepted"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "invalid net target '{}': URL userinfo is not allowed",
            scrub_url_userinfo(original)
        ));
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| format!("invalid net target '{original}': missing URL host"))?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let ip = inner
            .parse::<Ipv6Addr>()
            .map_err(|_| format!("invalid net target '{original}': malformed IPv6 host"))?;
        return Ok(ip.to_string());
    }
    if let Ok(ip) = host_str.parse::<Ipv4Addr>() {
        let raw_host = raw_auth.split(':').next().unwrap_or("");
        if raw_host.parse::<Ipv4Addr>().is_err() {
            return Err(format!(
                "invalid net target '{original}': non-canonical IPv4 literal"
            ));
        }
        return Ok(ip.to_string());
    }
    validate_ascii_dns_host(host_str, false, original)
}

/// Validates and normalizes an `action = "net"` grant target into a canonical lowercase host,
/// bracket-free IP literal, or multi-label `*.<suffix>` wildcard.
///
/// Accepts exact DNS hosts (IDNA-normalized, single trailing dot stripped), multi-label
/// `*.<suffix>` wildcards (`>= 2` labels), exact bracket-free IPv4/IPv6 literals (without
/// wildcards), or `http://`/`https://` URLs with no userinfo (extracting only the host).
/// Rejects empty strings, bare `*`, single-label `*.tld`, mid-label/multi wildcards, `?`/`[`
/// glob characters, userinfo, bare `host/path` without scheme, non-`http(s)` schemes,
/// whitespace/control characters, and malformed or overlong DNS labels/hosts.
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
        return normalize_http_url_host(trimmed, trimmed);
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

fn strip_valid_host_port(raw: &str) -> Option<&str> {
    if let Some(rest) = raw.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        if after.is_empty() {
            return Some(ip);
        }
        let port = after.strip_prefix(':')?;
        return port.parse::<u16>().ok().filter(|&p| p > 0).map(|_| ip);
    }
    let (host, port) = raw.rsplit_once(':')?;
    if host.contains(':') {
        return None;
    }
    port.parse::<u16>().ok().filter(|&p| p > 0).map(|_| host)
}

fn extract_access_host_strict(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("*.") {
        return None;
    }
    if let Ok(norm) = normalize_net_grant_target(trimmed) {
        return (!norm.starts_with("*.")).then_some(norm);
    }
    if !trimmed.contains("://") && !trimmed.contains(['@', '/', '\\', '?', '#']) {
        if let Some(host_only) = strip_valid_host_port(trimmed) {
            if let Ok(norm) = normalize_net_grant_target(host_only) {
                return (!norm.starts_with("*.")).then_some(norm);
            }
        }
    }
    None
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

/// Returns `true` when an active `net:` allow grant `grant_pattern` strictly covers `target`
/// (either a concrete host/URL or a normalized `*.<suffix>` wildcard target).
///
/// `*.example.com` matches strict subdomains (`a.example.com`, `a.b.example.com`,
/// `*.sub.example.com`, and `*.example.com`), never the apex `example.com`.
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

/// Returns `true` when a `net:` deny pattern (supporting broad operator rules such as `*` and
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
    glob_match(&pat, &host)
}

fn domain_matches(pattern: &str, raw_target: &str, allow_mode: bool) -> bool {
    if !allow_mode {
        return net_deny_matches_target(pattern, raw_target);
    }
    let Some(host) = extract_access_host_strict(raw_target) else {
        return false;
    };
    net_grant_covers_target(pattern, &host)
}

fn is_url_scheme_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
}

fn is_url_authority_delim(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '/' | '?' | '#' | '\\' | '\'' | '"' | '`' | ';' | '|' | '&' | ')' | '>' | '<' | ','
        )
}

fn has_preceding_scheme(s: &str, sep_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut start = sep_idx;
    while start > 0 && is_url_scheme_char(bytes[start - 1]) {
        start -= 1;
    }
    (start < sep_idx && bytes[start].is_ascii_alphabetic()).then_some(start)
}

/// Strips `userinfo@` prefixes from any `scheme://userinfo@host` URL authority in `raw`.
pub fn scrub_url_userinfo(raw: &str) -> String {
    if !raw.contains("://") {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep_idx = cursor + rel;
        let auth_start = sep_idx + 3;
        out.push_str(&raw[cursor..auth_start]);
        if has_preceding_scheme(raw, sep_idx).is_none() {
            cursor = auth_start;
            continue;
        }
        let rest = &raw[auth_start..];
        let auth_len = rest.find(is_url_authority_delim).unwrap_or(rest.len());
        let auth = &rest[..auth_len];
        if let Some(at_idx) = auth.rfind('@') {
            out.push_str(&auth[at_idx + 1..]);
        } else {
            out.push_str(auth);
        }
        cursor = auth_start + auth_len;
    }
    out.push_str(&raw[cursor..]);
    out
}

fn collect_url_hosts_in_text(text: &str, out: &mut BTreeSet<String>) {
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("://") {
        let sep_idx = cursor + rel;
        let auth_start = sep_idx + 3;
        let Some(scheme_start) = has_preceding_scheme(text, sep_idx) else {
            cursor = auth_start;
            continue;
        };
        let rest = &text[auth_start..];
        let url_len = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '\'' | '"' | '`' | ';' | '|' | '&' | ')' | '>' | '<' | ',')
            })
            .unwrap_or(rest.len());
        let candidate = &text[scheme_start..auth_start + url_len];
        if let Ok(url) = Url::parse(candidate) {
            if let Some(host) = clean_url_host(&url) {
                if let Ok(norm) = normalize_net_grant_target(&host) {
                    if !norm.starts_with("*.") {
                        out.insert(norm);
                    }
                }
            }
        }
        cursor = auth_start + url_len;
    }
}

fn try_insert_bare_host_candidate(raw: &str, out: &mut BTreeSet<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.starts_with('.') {
        return;
    }
    let before_path = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    let after_at = before_path.rsplit('@').next().unwrap_or(before_path);
    let host_part = strip_valid_host_port(after_at)
        .or_else(|| {
            // Handle `git@host:org/repo` / `scp host:path` when not an IPv6 literal.
            if after_at.parse::<IpAddr>().is_ok() {
                None
            } else {
                after_at.split_once(':').map(|(h, _)| h)
            }
        })
        .unwrap_or(after_at);
    let Ok(norm) = normalize_net_grant_target(host_part) else {
        return;
    };
    if norm.starts_with("*.") {
        return;
    }
    if norm.parse::<IpAddr>().is_ok() || norm.contains('.') || norm == "localhost" {
        out.insert(norm);
    }
}

fn is_network_cli_name(name: &str) -> bool {
    matches!(
        name,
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
            | "git"
            | "gh"
            | "ping"
            | "dig"
            | "host"
            | "nslookup"
            | "openssl"
            | "cargo"
            | "npm"
            | "pip"
            | "pip3"
    )
}

fn collect_shell_command_hosts_inner(cmd: &str, depth: usize, out: &mut BTreeSet<String>) {
    if depth == 0 {
        return;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    for clause in clauses {
        let toks = normalize_shell_tokens(clause, true);
        let is_net_cli = toks
            .first()
            .is_some_and(|first| is_network_cli_name(&first.to_ascii_lowercase()));
        for tok in toks.iter().skip(1) {
            if tok.contains("://") {
                collect_url_hosts_in_text(tok, out);
                continue;
            }
            let val = if tok.starts_with("--") {
                match tok.split_once('=') {
                    Some((_, v)) => v,
                    None => continue,
                }
            } else if tok.starts_with('-') {
                continue;
            } else {
                tok.as_str()
            };
            if val.contains('@') || is_net_cli {
                try_insert_bare_host_candidate(val, out);
            }
        }
    }
    for sub in nested {
        collect_shell_command_hosts_inner(sub, depth - 1, out);
    }
}

/// Best-effort extraction of normalized concrete hostnames/IPs referenced by a shell command.
/// Used by the `request_tool_access` preflight observer to treat executed `one_shot` `net:` grants
/// as spent-for-preflight (never to grant access).
pub(crate) fn extract_shell_command_hosts(cmd: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    collect_shell_command_hosts_inner(cmd, MAX_SHELL_HOST_DEPTH, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::ToolPolicy;
    use impromptu_core::agent::TurnState;
    use impromptu_core::tool::DoorClass;
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn call(name: &str, args: Value) -> ToolCall {
        ToolCall { id: "c1".into(), name: name.into(), args, signature: None }
    }

    fn net(target: &str) -> ToolResourceAccess {
        ToolResourceAccess { action: ResourceAction::Net, raw_target: target.into() }
    }

    #[test]
    fn computer_resource_extraction_does_not_let_blank_url_shadow_cdp_url() {
        assert_eq!(
            extract_tool_resource_access(&call("computer_navigate", json!({ "action": "goto", "url": "about:blank" }))),
            None
        );
        assert_eq!(
            extract_tool_resource_access(&call("computer_navigate", json!({ "action": "goto", "url": "https://ok.example/p" }))),
            Some(net("https://ok.example/p"))
        );
        assert_eq!(
            extract_tool_resource_access(&call("computer_session", json!({ "action": "open", "url": "about:blank" }))),
            None
        );
        for blank in ["about:blank", "ABOUT:BLANK", "", "   "] {
            assert_eq!(
                extract_tool_resource_access(&call(
                    "computer_session",
                    json!({ "action": "open", "mode": "attach", "url": blank, "cdp_url": "http://denied.example:9222" }),
                )),
                Some(net("http://denied.example:9222")),
                "url={blank:?}"
            );
        }
        assert_eq!(
            extract_tool_resource_access(&call(
                "computer_session",
                json!({ "action": "open", "mode": "attach", "cdp_url": "about:blank" }),
            )),
            Some(net("about:blank"))
        );
        assert_eq!(
            extract_tool_resource_access(&call(
                "computer_session",
                json!({ "action": "open", "mode": "attach", "url": "https://allowed.example", "cdp_url": "http://denied.example:9222" }),
            )),
            Some(net("https://allowed.example"))
        );
    }

    #[tokio::test]
    async fn tool_policy_checks_both_url_and_cdp_url_for_computer_session() {
        let state = TurnState::default();
        let deny_pol = ToolPolicy::default()
            .with_deny_resources([ResourceScopeRule::parse("net:denied.example").unwrap()]);

        assert!(deny_pol.check_call_with_door(&state, &call("computer_navigate", json!({ "url": "about:blank" })), DoorClass::TwoWay).await.is_ok());
        assert!(deny_pol.check_call_with_door(&state, &call("computer_navigate", json!({ "url": "https://allowed.example" })), DoorClass::TwoWay).await.is_ok());
        assert!(deny_pol.check_call_with_door(&state, &call("computer_navigate", json!({ "url": "https://denied.example" })), DoorClass::TwoWay).await.is_err());
        assert!(deny_pol.check_call_with_door(&state, &call("computer_session", json!({ "action": "open", "url": "about:blank" })), DoorClass::TwoWay).await.is_ok());

        for (url, cdp) in [
            ("about:blank", "http://denied.example:9222"),
            ("", "http://denied.example:9222"),
            ("https://allowed.example", "http://denied.example:9222"),
            ("https://allowed.example", "ws://denied.example:9222/devtools/browser/1"),
        ] {
            let err = deny_pol
                .check_call_with_door(
                    &state,
                    &call("computer_session", json!({ "action": "open", "mode": "attach", "url": url, "cdp_url": cdp })),
                    DoorClass::TwoWay,
                )
                .await
                .expect_err("denied cdp_url must be blocked");
            assert!(err.contains("denied.example"), "url={url} cdp={cdp}: {err}");
        }
        assert!(deny_pol
            .check_call_with_door(
                &state,
                &call("computer_session", json!({ "action": "open", "mode": "attach", "url": "https://allowed.example", "cdp_url": "http://127.0.0.1:9222" })),
                DoorClass::TwoWay,
            )
            .await
            .is_ok());

        // allow_resources and allow_resource_ceilings must inspect both targets.
        let allow_pol = ToolPolicy::default()
            .with_allow_resources([ResourceScopeRule::parse("net:allowed.example").unwrap()]);
        let dual = call(
            "computer_session",
            json!({ "action": "open", "mode": "attach", "url": "https://allowed.example", "cdp_url": "http://cdp.example:9222" }),
        );
        assert!(allow_pol.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_err());
        assert!(allow_pol
            .check_call_with_door(
                &state,
                &call("computer_session", json!({ "action": "open", "mode": "attach", "url": "https://allowed.example", "cdp_url": "http://allowed.example:9222" })),
                DoorClass::TwoWay,
            )
            .await
            .is_ok());

        let clamped = ToolPolicy::default()
            .with_allow_resources([
                ResourceScopeRule::parse("net:allowed.example").unwrap(),
                ResourceScopeRule::parse("net:cdp.example").unwrap(),
            ])
            .clamp_with(&allow_pol);
        let ceil_err = clamped.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.unwrap_err();
        assert!(ceil_err.contains("cdp.example") && ceil_err.contains("ceiling"), "{ceil_err}");

        // RuntimeGrantQuery receives the failing target; a grant for url cannot authorize cdp_url.
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_url = Arc::clone(&seen);
        let grant_url_only = allow_pol.clone().with_runtime_allow(Arc::new(move |q| {
            let tgt = q.resource.map(|r| r.raw_target.clone());
            seen_url.lock().unwrap().push(tgt.clone());
            tgt.as_deref() == Some("https://allowed.example")
        }));
        assert!(grant_url_only.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_err());
        assert_eq!(*seen.lock().unwrap(), vec![Some("http://cdp.example:9222".to_string())]);

        // Both targets outside allow_resources: granting only url still rejects cdp_url.
        let both_outside = ToolPolicy::default()
            .with_allow_resources([ResourceScopeRule::parse("net:other.example").unwrap()])
            .with_runtime_allow(Arc::new(|q| {
                q.resource.map(|r| r.raw_target.as_str()) == Some("https://allowed.example")
            }));
        assert!(both_outside.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_err());

        // Tool-level allow failure + cdp_url outside allow_resources: granting only url still rejects.
        let tool_blocked = allow_pol
            .clone()
            .allow(["read_file"])
            .with_runtime_allow(Arc::new(|q| {
                q.resource.map(|r| r.raw_target.as_str()) == Some("https://allowed.example")
            }));
        assert!(tool_blocked.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_err());

        // Tool-level allow failure with no allow_resources: granting only url still rejects cdp_url;
        // granting both succeeds.
        let tool_only_url = ToolPolicy::default()
            .allow(["read_file"])
            .with_runtime_allow(Arc::new(|q| {
                q.resource.map(|r| r.raw_target.as_str()) == Some("https://allowed.example")
            }));
        assert!(tool_only_url.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_err());
        let tool_both = ToolPolicy::default()
            .allow(["read_file"])
            .with_runtime_allow(Arc::new(|q| {
                matches!(
                    q.resource.map(|r| r.raw_target.as_str()),
                    Some("https://allowed.example" | "http://cdp.example:9222")
                )
            }));
        assert!(tool_both.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_ok());

        // Granting the failing cdp_url authorizes the call with a single runtime_allow query.
        let seen_cdp = Arc::new(Mutex::new(Vec::new()));
        let seen_cdp_c = Arc::clone(&seen_cdp);
        let grant_cdp = allow_pol.clone().with_runtime_allow(Arc::new(move |q| {
            let tgt = q.resource.map(|r| r.raw_target.clone());
            seen_cdp_c.lock().unwrap().push(tgt.clone());
            tgt.as_deref() == Some("http://cdp.example:9222")
        }));
        assert!(grant_cdp.check_call_with_door(&state, &dual, DoorClass::TwoWay).await.is_ok());
        assert_eq!(*seen_cdp.lock().unwrap(), vec![Some("http://cdp.example:9222".to_string())]);

        // Single-target OneWay call still queries runtime_allow at most once (one-shot safe).
        let calls = Arc::new(Mutex::new(0usize));
        let calls_c = Arc::clone(&calls);
        let single_pol = allow_pol
            .allow(["read_file"])
            .with_one_way_confirmation(true)
            .with_runtime_allow(Arc::new(move |_| {
                *calls_c.lock().unwrap() += 1;
                true
            }));
        assert!(single_pol
            .check_call_with_door(&state, &call("computer_navigate", json!({ "url": "https://cdp.example" })), DoorClass::OneWay)
            .await
            .is_ok());
        assert_eq!(*calls.lock().unwrap(), 1);
    }
}
