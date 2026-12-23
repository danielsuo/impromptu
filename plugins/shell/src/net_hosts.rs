//! Fail-closed outbound network host extraction, URL scrubbing, and network-isolation
//! failure-signature detection for `safe_shell`.

use crate::net_access::normalize_net_grant_target;
use crate::policy::{
    extract_backtick, extract_dollar_paren, extract_paren_group,
    split_prefix_segments_and_substitutions, strip_leading_compound_keyword,
    unwrap_compound_group_with_rest,
};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

const MAX_SHELL_HOST_DEPTH: u8 = 16;
const OUTPUT_SCAN_CHARS: usize = 8_192;
pub(crate) const MAX_COMMAND_PREVIEW_CHARS: usize = 512;

const NON_NETWORK_SCHEMES: &[&str] = &[
    "about", "agent", "aux", "blob", "data", "file", "inproc", "memory", "noop", "proc", "sqlite",
    "stdio", "store", "test", "ui", "unix",
];

const PROXY_ENV_KEYS: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "ftp_proxy",
    "rsync_proxy",
    "grpc_proxy",
];

const STRONG_NET_SIGNATURES: &[&str] = &[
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

const STRONG_NET_TOKENS: &[&str] = &[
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

const CONNECT_NET_SIGNATURES: &[&str] = &[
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

const CONNECT_NET_TOKENS: &[&str] = &["econnrefused", "errno 111", "os error 111"];

const OUTPUT_HOST_PREFIXES: &[&str] = &[
    "could not resolve host:",
    "could not resolve host ",
    "could not resolve hostname ",
    "could not resolve proxy:",
    "unable to resolve host address ",
    "failed to connect to ",
    "error connecting to ",
    "ssh: connect to host ",
    "getaddrinfo enotfound ",
    "getaddrinfo eai_again ",
    "dial tcp: lookup ",
    "host='",
    "host=\"",
    "resolving ",
    "connecting to ",
];

/// Outbound network targets and ambiguity metadata extracted from a shell command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandNetTargets {
    /// Canonical lowercase/IDNA concrete hosts and bracket-free IP literals.
    pub hosts: BTreeSet<String>,
    /// `true` when any clause has an unparseable construct, dynamic/expanded target,
    /// malformed host, or implicit-remote network CLI invocation without a literal host.
    pub ambiguous: bool,
    pub(crate) invokes_curl: bool,
    pub(crate) invokes_wget: bool,
    pub(crate) invokes_net_cli: bool,
}

#[derive(Debug, Clone)]
struct ShellWord {
    unquoted: String,
    has_expansion: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlagKind {
    None,
    SkipValue,
    TargetValue,
    TargetListValue,
    ConnectToValue,
    ResolveValue,
    SshOptionValue,
    AmbiguousValue,
}

/// Returns the first `limit` and last `limit` chars of `raw` (or `raw` verbatim when short).
pub(crate) fn sample_head_tail(raw: &str, limit: usize) -> String {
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

pub(crate) fn is_url_scheme_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')
}

pub(crate) fn has_preceding_scheme(s: &str, sep_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut start = sep_idx;
    while start > 0 && is_url_scheme_char(bytes[start - 1]) {
        start -= 1;
    }
    (start < sep_idx && bytes[start].is_ascii_alphabetic()).then_some(start)
}

fn starts_with_scheme(s: &str) -> bool {
    s.find("://").is_some_and(|idx| has_preceding_scheme(s, idx) == Some(0))
}

fn is_non_network_scheme(scheme: &str) -> bool {
    let low = scheme.to_ascii_lowercase();
    NON_NETWORK_SCHEMES.contains(&low.as_str())
}

pub(crate) fn strip_valid_host_port(raw: &str) -> Option<&str> {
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

pub(crate) fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// Returns `true` when `(cmd, sub)` is a networked CLI invocation (excluding local subcommands
/// such as `cargo test`, `git status`, or `npm test`).
pub(crate) fn is_networked_cli_invocation(cmd: &str, sub: &str) -> bool {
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

/// Scrubs URL userinfo, query strings, and fragments (respecting shell quotes so quoted `&` stays
/// inside the stripped query), collapses control characters, redacts inline secrets via
/// `impromptu_core::redact::redact_secrets`, and caps the preview at 512 chars.
pub fn scrub_command_preview(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_control() {
            if !collapsed.is_empty() && !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = ch.is_whitespace();
        }
    }
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let url_scrubbed = scrub_urls_in_command(trimmed);
    let redacted = impromptu_core::redact::redact_secrets(url_scrubbed.trim());
    let clean = redacted.trim();
    if clean.chars().count() <= MAX_COMMAND_PREVIEW_CHARS {
        return clean.to_string();
    }
    let mut out: String = clean.chars().take(MAX_COMMAND_PREVIEW_CHARS - 1).collect();
    out.push('…');
    out
}

fn scrub_urls_in_command(s: &str) -> String {
    if !s.contains("://") {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut i = 0usize;
    while i < s.len() {
        let b = bytes[i];
        if quote != b'\'' && b == b'\\' && i + 1 < s.len() {
            out.push('\\');
            i += 1;
            if let Some(ch) = s[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }
        if matches!(b, b'\'' | b'"') && (quote == 0 || quote == b) {
            quote ^= b;
            out.push(b as char);
            i += 1;
            continue;
        }
        if s[i..].starts_with("://") && has_preceding_scheme(s, i).is_some() {
            out.push_str("://");
            let auth_start = i + 3;
            let rest = &s[auth_start..];
            let mut url_len = 0usize;
            let mut in_query_or_frag = false;
            while url_len < rest.len() {
                let rb = rest.as_bytes()[url_len];
                if quote != b'\'' && rb == b'\\' && url_len + 1 < rest.len() {
                    url_len += 1;
                    if let Some(ch) = rest[url_len..].chars().next() {
                        url_len += ch.len_utf8();
                    }
                    continue;
                }
                let Some(ch) = rest[url_len..].chars().next() else {
                    break;
                };
                if matches!(ch, '?' | '#') {
                    in_query_or_frag = true;
                }
                if ch.is_whitespace()
                    || matches!(ch, '\'' | '"' | '`' | '|' | ')' | '>' | '<')
                    || (!in_query_or_frag && ch == ',')
                    || (quote == 0 && matches!(ch, '&' | ';'))
                {
                    break;
                }
                url_len += ch.len_utf8();
            }
            let body = &rest[..url_len];
            let auth_len = find_scrub_authority_end(body, quote);
            let auth = &body[..auth_len];
            let host_part = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
            out.push_str(host_part);
            let after_auth = &body[auth_len..];
            let path_len = after_auth.find(['?', '#']).unwrap_or(after_auth.len());
            out.push_str(&after_auth[..path_len]);
            i = auth_start + url_len;
            continue;
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_scrub_authority_end(body: &str, quote: u8) -> usize {
    let bytes = body.as_bytes();
    let mut idx = 0usize;
    while idx < body.len() {
        let b = bytes[idx];
        if matches!(b, b'/' | b'?' | b'#') {
            return idx;
        }
        if b == b'\\' {
            if quote == b'\'' {
                return idx;
            }
            let Some(next) = body[idx + 1..].chars().next() else {
                return idx;
            };
            // `\\` (or unescaped `\x` inside double quotes) is a literal backslash, not a shell
            // escape inside userinfo; stop so authority-confusion hosts stay visible.
            if next == '\\'
                || matches!(next, '/' | '?' | '#')
                || (quote == b'"' && !matches!(next, '$' | '`' | '"'))
            {
                return idx;
            }
            idx += 1 + next.len_utf8();
            continue;
        }
        let Some(ch) = body[idx..].chars().next() else {
            break;
        };
        idx += ch.len_utf8();
    }
    body.len()
}

fn parse_url_candidate_host(candidate: &str) -> Result<Option<String>, ()> {
    let (scheme, rest) = candidate.split_once("://").ok_or(())?;
    if is_non_network_scheme(scheme) {
        return Ok(None);
    }
    let first_delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let raw_auth = &rest[..first_delim];
    if raw_auth.is_empty()
        || raw_auth.contains(['\\', '$', '`', '{', '}', '*', '?'])
        || raw_auth.bytes().filter(|&b| b == b'@').count() > 1
    {
        return Err(());
    }
    let host_port = raw_auth.rsplit_once('@').map_or(raw_auth, |(_, h)| h);
    if host_port.is_empty() || host_port.contains('%') {
        return Err(());
    }
    let raw_host = if host_port.starts_with('[') {
        let inner = strip_valid_host_port(host_port).ok_or(())?;
        let ip = inner.parse::<Ipv6Addr>().map_err(|_| ())?;
        return Ok(Some(ip.to_string()));
    } else if let Some(stripped) = strip_valid_host_port(host_port) {
        stripped
    } else if host_port.contains(':') || host_port.contains(['[', ']']) {
        return Err(());
    } else {
        host_port
    };
    if let Ok(ip) = raw_host.parse::<Ipv4Addr>() {
        return Ok(Some(ip.to_string()));
    }
    // Validate with `http://` via `Url` so IDNA and non-canonical IPv4 checks match `net:` grants.
    let norm = normalize_net_grant_target(raw_host).map_err(|_| ())?;
    if norm.starts_with("*.") {
        return Err(());
    }
    Ok(Some(norm))
}

fn scan_urls_in_text(
    text: &str,
    word_has_expansion: bool,
    hosts: &mut BTreeSet<String>,
    ambiguous: &mut bool,
) -> usize {
    let mut found = 0usize;
    let mut cursor = 0usize;
    while let Some(rel) = text[cursor..].find("://") {
        let sep_idx = cursor + rel;
        let auth_start = sep_idx + 3;
        let Some(scheme_start) = has_preceding_scheme(text, sep_idx) else {
            if word_has_expansion {
                *ambiguous = true;
            }
            cursor = auth_start;
            continue;
        };
        let rest = &text[auth_start..];
        let url_len = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '\'' | '"' | ';' | '|' | '&' | ')' | '>' | '<' | ',')
            })
            .unwrap_or(rest.len());
        let candidate = &text[scheme_start..auth_start + url_len];
        let scheme = &text[scheme_start..sep_idx];
        if !is_non_network_scheme(scheme) {
            if word_has_expansion {
                *ambiguous = true;
            }
            match parse_url_candidate_host(candidate) {
                Ok(Some(host)) => {
                    hosts.insert(host);
                    found += 1;
                }
                Ok(None) => {}
                Err(()) => {
                    *ambiguous = true;
                }
            }
        }
        cursor = auth_start + url_len;
    }
    found
}

fn scan_dev_socket_paths(
    word: &ShellWord,
    hosts: &mut BTreeSet<String>,
    ambiguous: &mut bool,
) -> usize {
    let mut found = 0usize;
    for prefix in ["/dev/tcp/", "/dev/udp/"] {
        let mut cursor = 0usize;
        while let Some(rel) = word.unquoted[cursor..].find(prefix) {
            let start = cursor + rel + prefix.len();
            let rest = &word.unquoted[start..];
            let host_end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '/' | '\'' | '"' | ';' | ')'))
                .unwrap_or(rest.len());
            let raw_host = &rest[..host_end];
            if word.has_expansion || raw_host.is_empty() {
                *ambiguous = true;
            }
            match normalize_concrete_host(raw_host, true) {
                Some(h) => {
                    hosts.insert(h);
                    found += 1;
                }
                None => *ambiguous = true,
            }
            cursor = start + host_end;
        }
    }
    found
}

fn normalize_concrete_host(raw: &str, allow_single_label: bool) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with("*.") {
        return None;
    }
    let norm = normalize_net_grant_target(trimmed).ok()?;
    if norm.starts_with("*.") {
        return None;
    }
    if allow_single_label || norm.parse::<IpAddr>().is_ok() || norm.contains('.') || norm == "localhost"
    {
        Some(norm)
    } else {
        None
    }
}

pub(crate) fn parse_host_target(
    raw: &str,
    allow_scp_path: bool,
    allow_single_label: bool,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(['-', '.', '/'])
        || trimmed.contains(['\\', '$', '`', '{', '}', '*'])
    {
        return None;
    }
    if starts_with_scheme(trimmed) {
        return parse_url_candidate_host(trimmed).ok().flatten();
    }
    let before_path = trimmed.split(['/', '?', '#']).next().unwrap_or("");
    let after_at = if allow_scp_path {
        // In `host:path@name`, `@` after `:` belongs to the remote path, not `user@host`.
        let colon_pos = before_path.find(':').unwrap_or(before_path.len());
        match before_path[..colon_pos].rfind('@') {
            Some(at) => &before_path[at + 1..],
            None => before_path,
        }
    } else {
        before_path.rsplit_once('@').map_or(before_path, |(_, h)| h)
    };
    if after_at.is_empty() || after_at.contains('%') {
        return None;
    }
    let host_part = if let Some(rest) = after_at.strip_prefix('[') {
        let (ip, after) = rest.split_once(']')?;
        if after.is_empty() || (allow_scp_path && after.starts_with(':')) {
            ip
        } else {
            let port = after.strip_prefix(':')?;
            port.parse::<u16>().ok().filter(|&p| p > 0)?;
            ip
        }
    } else if let Some(h) = strip_valid_host_port(after_at) {
        h
    } else if after_at.parse::<IpAddr>().is_ok() {
        after_at
    } else if allow_scp_path {
        after_at.split_once(':').map_or(after_at, |(h, _)| h)
    } else if after_at.contains(':') {
        return None;
    } else {
        after_at
    };
    normalize_concrete_host(host_part, allow_single_label)
}

fn is_scp_like_remote(raw: &str) -> bool {
    if raw.is_empty() || raw.starts_with(['-', '.', '/', '~']) {
        return false;
    }
    let before_slash = raw.split('/').next().unwrap_or("");
    before_slash.contains(':')
}

fn tokenize_shell_words(clause: &str) -> Vec<ShellWord> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut active = false;
    let mut has_expansion = false;
    let mut quote = 0u8;
    let bytes = clause.as_bytes();
    let mut i = 0usize;

    while i < clause.len() {
        let b = bytes[i];
        if quote != b'\'' && b == b'\\' {
            active = true;
            i += 1;
            if let Some(ch) = clause[i..].chars().next() {
                if ch == '\n' {
                    // POSIX line continuation.
                } else if quote == b'"' && !matches!(ch, '$' | '`' | '"' | '\\') {
                    // Inside double quotes, `\` stays literal before other characters (e.g. `\@`).
                    cur.push('\\');
                    cur.push(ch);
                } else {
                    cur.push(ch);
                }
                i += ch.len_utf8();
            }
            continue;
        }
        // Substitution bodies are extracted and inspected separately; collapse them to empty
        // markers so `out=$(curl https://a.example)` stays unambiguous while `curl "$(...)"` and
        // `curl "https://$(...)"` still carry `has_expansion = true`.
        if quote != b'\'' && b == b'`' {
            active = true;
            has_expansion = true;
            if let Some((_, end)) = extract_backtick(clause, i) {
                cur.push_str("``");
                i = end;
            } else {
                cur.push('`');
                i += 1;
            }
            continue;
        }
        if quote != b'\'' && b == b'$' {
            active = true;
            has_expansion = true;
            if bytes.get(i + 1) == Some(&b'(') {
                if let Some((_, end)) = extract_dollar_paren(clause, i) {
                    cur.push_str("$()");
                    i = end;
                    continue;
                }
            }
            cur.push('$');
            i += 1;
            continue;
        }
        if quote == 0 && matches!(b, b'<' | b'>') && bytes.get(i + 1) == Some(&b'(') {
            if let Some((_, end)) = extract_paren_group(clause, i + 1) {
                active = true;
                has_expansion = true;
                cur.push(b as char);
                cur.push_str("()");
                i = end;
                continue;
            }
        }
        if matches!(b, b'\'' | b'"') && (quote == 0 || quote == b) {
            active = true;
            quote ^= b;
            i += 1;
            continue;
        }
        if quote == 0 && b.is_ascii_whitespace() {
            if active {
                words.push(ShellWord {
                    unquoted: std::mem::take(&mut cur),
                    has_expansion,
                });
                active = false;
                has_expansion = false;
            }
            i += 1;
            continue;
        }
        if quote == 0 && matches!(b, b'{' | b'}') {
            has_expansion = true;
        }
        active = true;
        let Some(ch) = clause[i..].chars().next() else {
            break;
        };
        cur.push(ch);
        i += ch.len_utf8();
    }
    if active {
        words.push(ShellWord {
            unquoted: cur,
            has_expansion,
        });
    }
    words
}

fn is_env_key(k: &str) -> bool {
    !k.is_empty()
        && !k.as_bytes()[0].is_ascii_digit()
        && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn is_standalone_redir_op(s: &str) -> bool {
    let tail = s.trim_start_matches(|c: char| c.is_ascii_digit());
    matches!(
        tail,
        ">" | ">>" | "<" | "<<" | "<<-" | "<<<" | ">|" | "<>" | "&>" | "&>>" | ">&" | "<&"
    )
}

fn is_attached_redir(s: &str) -> bool {
    let tail = s.trim_start_matches(|c: char| c.is_ascii_digit());
    if tail.starts_with("<(") || tail.starts_with(">(") {
        return false;
    }
    tail.starts_with('>') || tail.starts_with('<') || tail.starts_with("&>")
}

fn record_target_str(
    val: &str,
    has_expansion: bool,
    allow_scp_path: bool,
    allow_single_label: bool,
    out: &mut CommandNetTargets,
) -> usize {
    if has_expansion {
        out.ambiguous = true;
    }
    let trimmed = val.trim();
    if starts_with_scheme(trimmed) {
        return match parse_url_candidate_host(trimmed) {
            Ok(Some(host)) => {
                out.hosts.insert(host);
                1
            }
            Ok(None) => 0,
            Err(()) => {
                out.ambiguous = true;
                0
            }
        };
    }
    match parse_host_target(trimmed, allow_scp_path, allow_single_label) {
        Some(host) => {
            out.hosts.insert(host);
            1
        }
        None => {
            out.ambiguous = true;
            0
        }
    }
}

fn record_env_assignment(word: &ShellWord, out: &mut CommandNetTargets) {
    let Some((key, val)) = word.unquoted.split_once('=') else {
        return;
    };
    if val.is_empty() {
        return;
    }
    let key_low = key.to_ascii_lowercase();
    if matches!(key_low.as_str(), "git_ssh" | "git_ssh_command" | "git_proxy_command") {
        out.ambiguous = true;
    } else if PROXY_ENV_KEYS.contains(&key_low.as_str()) {
        record_target_str(val, word.has_expansion, false, true, out);
    } else if val.contains("://") {
        scan_urls_in_text(val, word.has_expansion, &mut out.hosts, &mut out.ambiguous);
    }
}

fn strip_wrappers(words: &[ShellWord], out: &mut CommandNetTargets) -> usize {
    let mut i = 0usize;
    while let Some(w) = words.get(i) {
        let s = w.unquoted.as_str();
        if s.split_once('=').is_some_and(|(k, _)| is_env_key(k)) {
            record_env_assignment(w, out);
            i += 1;
            continue;
        }
        let base = s.rsplit('/').next().unwrap_or(s);
        if !matches!(
            base,
            "env"
                | "command"
                | "builtin"
                | "nohup"
                | "nice"
                | "time"
                | "timeout"
                | "sudo"
                | "doas"
                | "exec"
                | "setsid"
        ) {
            break;
        }
        i += 1;
        while let Some(fw) = words.get(i) {
            let f = fw.unquoted.as_str();
            if f == "--" {
                i += 1;
                break;
            }
            if !f.starts_with('-') {
                break;
            }
            if base == "env" && (matches!(f, "-S" | "--split-string") || f.starts_with("-S") || f.starts_with("--split-string=")) {
                out.ambiguous = true;
            }
            let takes_arg = match base {
                "env" => matches!(f, "-u" | "--unset" | "-C" | "--chdir" | "-S" | "--split-string"),
                "timeout" => matches!(f, "-k" | "--kill-after" | "-s" | "--signal"),
                "nice" => matches!(f, "-n" | "--adjustment"),
                "exec" => f == "-a",
                "sudo" => matches!(
                    f,
                    "-u" | "--user"
                        | "-g"
                        | "--group"
                        | "-C"
                        | "-D"
                        | "--chdir"
                        | "-p"
                        | "-r"
                        | "-R"
                        | "-t"
                        | "-T"
                        | "-U"
                ),
                "doas" => matches!(f, "-u" | "-C"),
                _ => false,
            };
            i += 1 + usize::from(takes_arg && i + 1 < words.len());
        }
        if base == "timeout"
            && words
                .get(i)
                .is_some_and(|d| d.unquoted.as_bytes().first().is_some_and(u8::is_ascii_digit))
        {
            i += 1;
        }
    }
    i
}

fn curl_flag_kind(flag: &str) -> FlagKind {
    if flag.starts_with("--expand-") {
        return FlagKind::AmbiguousValue;
    }
    match flag {
        "-x" | "--proxy" | "--preproxy" | "--url" | "--doh-url" | "--socks4" | "--socks4a"
        | "--socks5" | "--socks5-hostname" => FlagKind::TargetValue,
        "--dns-servers" => FlagKind::TargetListValue,
        "--connect-to" => FlagKind::ConnectToValue,
        "--resolve" => FlagKind::ResolveValue,
        "-K" | "--config" => FlagKind::AmbiguousValue,
        "-A" | "--user-agent" | "-b" | "--cookie" | "-c" | "--cookie-jar" | "-C"
        | "--continue-at" | "-d" | "--data" | "--data-ascii" | "--data-binary" | "--data-raw"
        | "--data-urlencode" | "-D" | "--dump-header" | "-e" | "--referer" | "-E" | "--cert"
        | "-F" | "--form" | "--form-string" | "-H" | "--header" | "--json" | "-m"
        | "--max-time" | "--connect-timeout" | "--max-redirs" | "--noproxy" | "-o"
        | "--output" | "--output-dir" | "-r" | "--range" | "--retry" | "--retry-delay"
        | "--retry-max-time" | "-T" | "--upload-file" | "-u" | "--user" | "-U"
        | "--proxy-user" | "-w" | "--write-out" | "-X" | "--request" | "-y" | "--speed-time"
        | "-Y" | "--speed-limit" | "-z" | "--time-cond" | "--cacert" | "--capath" | "--key"
        | "--pass" | "--ciphers" | "--tls-max" | "--proto" | "--proto-redir" | "--interface"
        | "--local-port" | "--limit-rate" | "--trace" | "--trace-ascii" | "--stderr"
        | "--unix-socket" | "--abstract-unix-socket" | "--oauth2-bearer" | "--aws-sigv4"
        | "--url-query" | "--variable" | "--rate" | "--expect100-timeout" => FlagKind::SkipValue,
        _ => FlagKind::None,
    }
}

fn wget_flag_kind(flag: &str) -> FlagKind {
    match flag {
        "-i" | "--input-file" | "-e" | "--execute" | "--config" => FlagKind::AmbiguousValue,
        "-B" | "--base" => FlagKind::TargetValue,
        "-o" | "--output-file" | "-a" | "--append-output" | "-O" | "--output-document" | "-P"
        | "--directory-prefix" | "-t" | "--tries" | "-T" | "--timeout" | "--dns-timeout"
        | "--connect-timeout" | "--read-timeout" | "-w" | "--wait" | "--waitretry" | "-Q"
        | "--quota" | "--limit-rate" | "-U" | "--user-agent" | "--header" | "--referer"
        | "--post-data" | "--post-file" | "--method" | "--body-data" | "--body-file"
        | "--user" | "--password" | "--http-user" | "--http-password" | "--proxy-user"
        | "--proxy-password" | "--load-cookies" | "--save-cookies" | "--ca-certificate"
        | "--ca-directory" | "--certificate" | "--private-key" | "--bind-address" | "-l"
        | "--level" | "-A" | "--accept" | "-R" | "--reject" | "--max-redirect" => {
            FlagKind::SkipValue
        }
        _ => FlagKind::None,
    }
}

fn ssh_flag_kind(flag: &str) -> FlagKind {
    match flag {
        "-J" => FlagKind::TargetListValue,
        "-W" => FlagKind::TargetValue,
        "-o" => FlagKind::SshOptionValue,
        "-F" => FlagKind::AmbiguousValue,
        "-B" | "-b" | "-c" | "-D" | "-E" | "-e" | "-I" | "-i" | "-L" | "-l" | "-m" | "-O"
        | "-p" | "-P" | "-Q" | "-R" | "-S" | "-w" => FlagKind::SkipValue,
        _ => FlagKind::None,
    }
}

fn scp_sftp_flag_kind(flag: &str) -> FlagKind {
    match flag {
        "-S" => FlagKind::AmbiguousValue,
        "-s" => FlagKind::SkipValue,
        _ => ssh_flag_kind(flag),
    }
}

fn short_bundle_kind<'a>(cmd: &str, flag: &'a str) -> Option<(FlagKind, Option<&'a str>)> {
    if !flag.starts_with('-') || flag.starts_with("--") || flag.len() <= 2 {
        return None;
    }
    let bytes = flag.as_bytes();
    for idx in 1..bytes.len() {
        let ch = bytes[idx];
        if !ch.is_ascii_alphanumeric() {
            return None;
        }
        let pair = [b'-', ch];
        let Ok(opt) = std::str::from_utf8(&pair) else {
            return None;
        };
        let kind = match cmd {
            "curl" => curl_flag_kind(opt),
            "wget" => wget_flag_kind(opt),
            "ssh" => ssh_flag_kind(opt),
            "scp" | "sftp" => scp_sftp_flag_kind(opt),
            _ => FlagKind::None,
        };
        if kind != FlagKind::None {
            let inline = (idx + 1 < flag.len()).then_some(&flag[idx + 1..]);
            return Some((kind, inline));
        }
    }
    None
}

fn apply_flag_value(
    kind: FlagKind,
    val: &str,
    has_expansion: bool,
    out: &mut CommandNetTargets,
) -> usize {
    match kind {
        FlagKind::None | FlagKind::SkipValue => 0,
        FlagKind::AmbiguousValue => {
            out.ambiguous = true;
            0
        }
        FlagKind::TargetValue => record_target_str(val, has_expansion, false, true, out),
        FlagKind::TargetListValue => {
            let mut n = 0usize;
            for part in val.split(',') {
                n += record_target_str(part, has_expansion, false, true, out);
            }
            n
        }
        FlagKind::ConnectToValue => {
            if has_expansion {
                out.ambiguous = true;
                return 0;
            }
            let parts: Vec<&str> = val.split(':').collect();
            if parts.len() != 4 {
                out.ambiguous = true;
                return 0;
            }
            let mut n = 0usize;
            for h in [parts[0], parts[2]] {
                if !h.is_empty() {
                    n += record_target_str(h, false, false, true, out);
                }
            }
            n
        }
        FlagKind::ResolveValue => {
            if has_expansion {
                out.ambiguous = true;
                return 0;
            }
            let clean = val.trim_start_matches(['+', '-']);
            let mut parts = clean.splitn(3, ':');
            let (Some(host), Some(_port), Some(addrs)) = (parts.next(), parts.next(), parts.next())
            else {
                out.ambiguous = true;
                return 0;
            };
            let mut n = record_target_str(host, false, false, true, out);
            for addr in addrs.split(',') {
                n += record_target_str(addr, false, false, true, out);
            }
            n
        }
        FlagKind::SshOptionValue => {
            let Some((k, v)) = val.split_once('=').or_else(|| val.split_once(' ')) else {
                return 0;
            };
            match k.trim().to_ascii_lowercase().as_str() {
                "proxycommand" => {
                    out.ambiguous = true;
                    0
                }
                "proxyjump" | "hostname" => {
                    let mut n = 0usize;
                    for part in v.trim().split(',') {
                        n += record_target_str(part, has_expansion, false, true, out);
                    }
                    n
                }
                _ => 0,
            }
        }
    }
}

fn is_info_only_args(args: &[ShellWord]) -> bool {
    !args.is_empty()
        && args.iter().all(|a| {
            matches!(
                a.unquoted.as_str(),
                "-h" | "--help" | "-V" | "--version" | "help" | "version"
            )
        })
}

fn collect_flagged_positionals<'a>(
    cmd: &str,
    args: &'a [ShellWord],
    classify: fn(&str) -> FlagKind,
    out: &mut CommandNetTargets,
) -> (Vec<&'a ShellWord>, usize) {
    let mut pos = Vec::new();
    let mut found = 0usize;
    let mut saw_dd = false;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let s = w.unquoted.as_str();
        if !saw_dd && s == "--" {
            saw_dd = true;
            i += 1;
            continue;
        }
        if !saw_dd && s.starts_with('-') && s.len() > 1 {
            if s.starts_with("--") {
                if let Some((name, val)) = s.split_once('=') {
                    let kind = classify(name);
                    if kind == FlagKind::None && val.contains("://") {
                        found += scan_urls_in_text(
                            val,
                            w.has_expansion,
                            &mut out.hosts,
                            &mut out.ambiguous,
                        );
                    } else {
                        found += apply_flag_value(kind, val, w.has_expansion, out);
                    }
                    i += 1;
                    continue;
                }
            }
            let kind = classify(s);
            if kind != FlagKind::None {
                if let Some(next) = args.get(i + 1) {
                    found += apply_flag_value(kind, &next.unquoted, next.has_expansion, out);
                    i += 2;
                } else {
                    if kind != FlagKind::SkipValue {
                        out.ambiguous = true;
                    }
                    i += 1;
                }
                continue;
            }
            if let Some((bkind, inline)) = short_bundle_kind(cmd, s) {
                if let Some(val) = inline {
                    found += apply_flag_value(bkind, val, w.has_expansion, out);
                    i += 1;
                } else if let Some(next) = args.get(i + 1) {
                    found += apply_flag_value(bkind, &next.unquoted, next.has_expansion, out);
                    i += 2;
                } else {
                    if bkind != FlagKind::SkipValue {
                        out.ambiguous = true;
                    }
                    i += 1;
                }
                continue;
            }
            if w.has_expansion {
                out.ambiguous = true;
            }
            i += 1;
            continue;
        }
        pos.push(w);
        i += 1;
    }
    (pos, found)
}

fn inspect_git_config_kv(raw: &str, has_expansion: bool, out: &mut CommandNetTargets) {
    if let Some((k, v)) = raw.split_once('=') {
        let kl = k.trim().to_ascii_lowercase();
        if matches!(kl.as_str(), "core.sshcommand" | "core.gitproxy") {
            out.ambiguous = true;
            return;
        }
        if kl.starts_with("url.") && (kl.ends_with(".insteadof") || kl.ends_with(".pushinsteadof"))
        {
            out.ambiguous = true;
            if raw.contains("://") {
                scan_urls_in_text(raw, has_expansion, &mut out.hosts, &mut out.ambiguous);
            }
            return;
        }
        if kl.ends_with(".proxy") && !v.is_empty() {
            record_target_str(v, has_expansion, false, true, out);
            return;
        }
    }
    if raw.contains("://") {
        scan_urls_in_text(raw, has_expansion, &mut out.hosts, &mut out.ambiguous);
    }
}

fn inspect_git_args(args: &[ShellWord], out: &mut CommandNetTargets) {
    let mut i = 0usize;
    let mut found = 0usize;
    while let Some(w) = args.get(i) {
        let s = w.unquoted.as_str();
        if !s.starts_with('-') {
            break;
        }
        if matches!(s, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            if let Some(next) = args.get(i + 1) {
                if s == "-c" {
                    inspect_git_config_kv(&next.unquoted, next.has_expansion, out);
                } else if next.unquoted.contains("://") {
                    scan_urls_in_text(
                        &next.unquoted,
                        next.has_expansion,
                        &mut out.hosts,
                        &mut out.ambiguous,
                    );
                }
                i += 2;
                continue;
            }
        } else if let Some(kv) = s.strip_prefix("-c").filter(|r| !r.is_empty()) {
            inspect_git_config_kv(kv, w.has_expansion, out);
        } else if s.contains("://") {
            scan_urls_in_text(s, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
        }
        i += 1;
    }
    let Some(sub) = args.get(i).map(|w| w.unquoted.to_ascii_lowercase()) else {
        return;
    };
    let rest = &args[i + 1..];
    if !is_networked_cli_invocation("git", &sub) {
        for w in rest {
            if w.unquoted.contains("://") {
                scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
            }
        }
        return;
    }
    if is_info_only_args(rest) {
        return;
    }
    out.invokes_net_cli = true;
    let mut j = 0usize;
    let mut saw_remote = false;
    while let Some(w) = rest.get(j) {
        let s = w.unquoted.as_str();
        if matches!(
            s,
            "-b" | "--branch"
                | "--depth"
                | "-o"
                | "--origin"
                | "--filter"
                | "-c"
                | "--config"
                | "--reference"
                | "--separate-git-dir"
                | "-j"
                | "--jobs"
                | "--upload-pack"
                | "--receive-pack"
                | "--shallow-since"
                | "--shallow-exclude"
        ) {
            if matches!(s, "-c" | "--config") {
                if let Some(next) = rest.get(j + 1) {
                    inspect_git_config_kv(&next.unquoted, next.has_expansion, out);
                }
            }
            j += 2;
            continue;
        }
        if matches!(s, "--all" | "--multiple") {
            out.ambiguous = true;
            j += 1;
            continue;
        }
        if let Some(kv) = s
            .strip_prefix("--config=")
            .or_else(|| s.strip_prefix("-c").filter(|r| !r.is_empty()))
        {
            inspect_git_config_kv(kv, w.has_expansion, out);
            j += 1;
            continue;
        }
        if s.starts_with('-') {
            if s.contains("://") {
                found += scan_urls_in_text(s, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
            }
            j += 1;
            continue;
        }
        if starts_with_scheme(s) {
            found += record_target_str(s, w.has_expansion, false, true, out);
            saw_remote = true;
        } else if !saw_remote && (is_scp_like_remote(s) || w.has_expansion) {
            found += record_target_str(s, w.has_expansion, true, true, out);
            saw_remote = true;
        } else if !saw_remote {
            // Named git remote (e.g. `origin`) or local path: cannot verify outbound host.
            out.ambiguous = true;
            saw_remote = true;
        }
        j += 1;
    }
    if found == 0 {
        out.ambiguous = true;
    }
}

fn inspect_simple_host_cli(cmd: &str, args: &[ShellWord], out: &mut CommandNetTargets) {
    if is_info_only_args(args) {
        return;
    }
    if matches!(cmd, "nc" | "ncat" | "netcat")
        && args.iter().any(|a| {
            let s = a.unquoted.as_str();
            s == "-l" || s == "--listen" || (s.starts_with('-') && !s.starts_with("--") && s.contains('l'))
        })
    {
        return;
    }
    out.invokes_net_cli = true;
    let mut found = 0usize;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let s = w.unquoted.as_str();
        if matches!(
            s,
            "-w" | "-i" | "-c" | "-W" | "-s" | "-p" | "-q" | "-t" | "-I" | "-X" | "-x" | "-m"
                | "--proxy"
                | "--wait"
        ) {
            if matches!(s, "-x" | "--proxy") {
                if let Some(next) = args.get(i + 1) {
                    found += record_target_str(&next.unquoted, next.has_expansion, false, true, out);
                } else {
                    out.ambiguous = true;
                }
            }
            i += 2;
            continue;
        }
        if s.starts_with('-') || (cmd == "dig" && s.starts_with('+')) {
            i += 1;
            continue;
        }
        if cmd == "dig" {
            if let Some(server) = s.strip_prefix('@') {
                found += record_target_str(server, w.has_expansion, false, true, out);
                i += 1;
                continue;
            }
        }
        found += record_target_str(s, w.has_expansion, false, true, out);
        break;
    }
    if found == 0 {
        out.ambiguous = true;
    }
}

fn inspect_pkg_or_gh_cli(cmd: &str, args: &[ShellWord], out: &mut CommandNetTargets) {
    let sub = args
        .iter()
        .map(|w| w.unquoted.as_str())
        .find(|t| !t.starts_with('-') && !t.starts_with('+'))
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_net = is_networked_cli_invocation(cmd, &sub) && !is_info_only_args(args);
    if is_net {
        out.invokes_net_cli = true;
    }
    let mut found = 0usize;
    let mut i = 0usize;
    while let Some(w) = args.get(i) {
        let s = w.unquoted.as_str();
        let is_host_flag = matches!(
            s,
            "--hostname" | "--index" | "--index-url" | "--extra-index-url" | "--find-links"
        ) || (cmd == "npm" && s == "--registry")
            || (matches!(cmd, "pip" | "pip3") && matches!(s, "-i" | "-f"));
        if is_host_flag {
            if let Some(next) = args.get(i + 1) {
                found += record_target_str(&next.unquoted, next.has_expansion, false, true, out);
                i += 2;
            } else {
                out.ambiguous = true;
                i += 1;
            }
            continue;
        }
        if let Some((k, v)) = s.split_once('=') {
            if matches!(
                k,
                "--hostname"
                    | "--index"
                    | "--index-url"
                    | "--extra-index-url"
                    | "--find-links"
            ) || (cmd == "npm" && k == "--registry")
            {
                found += record_target_str(v, w.has_expansion, false, true, out);
                i += 1;
                continue;
            }
        }
        if s.contains("://") {
            found += scan_urls_in_text(s, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
        }
        i += 1;
    }
    if is_net && found == 0 {
        out.ambiguous = true;
    }
}

fn inspect_clause_words(words: &[ShellWord], depth: u8, out: &mut CommandNetTargets) {
    if depth > MAX_SHELL_HOST_DEPTH {
        out.ambiguous = true;
        return;
    }
    if words.is_empty() {
        return;
    }
    let start = strip_wrappers(words, out);
    let Some(cmd_word) = words.get(start) else {
        return;
    };
    if cmd_word.has_expansion {
        out.ambiguous = true;
    }
    let base = cmd_word
        .unquoted
        .rsplit('/')
        .next()
        .unwrap_or(&cmd_word.unquoted)
        .to_ascii_lowercase();
    let args = &words[start + 1..];

    match base.as_str() {
        "export" => {
            for w in args {
                if w.unquoted.split_once('=').is_some_and(|(k, _)| is_env_key(k)) {
                    record_env_assignment(w, out);
                } else if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
            }
        }
        "bash" | "sh" | "dash" | "zsh" | "ksh" => {
            for (idx, w) in args.iter().enumerate() {
                let s = w.unquoted.as_str();
                if s == "-c" || (s.starts_with('-') && !s.starts_with("--") && s.contains('c')) {
                    if let Some(script) = args.get(idx + 1) {
                        if script.has_expansion {
                            out.ambiguous = true;
                        }
                        extract_inner(&script.unquoted, depth + 1, out);
                    }
                    return;
                }
            }
            for w in args {
                if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
            }
        }
        "eval" => {
            if args.iter().any(|a| a.has_expansion) {
                out.ambiguous = true;
            }
            let joined = args.iter().map(|a| a.unquoted.as_str()).collect::<Vec<_>>().join(" ");
            extract_inner(&joined, depth + 1, out);
        }
        "xargs" => {
            let mut j = 0usize;
            while let Some(w) = args.get(j) {
                let s = w.unquoted.as_str();
                if !s.starts_with('-') {
                    break;
                }
                j += 1
                    + usize::from(
                        matches!(s, "-n" | "-P" | "-I" | "-d" | "-L" | "-s" | "-E" | "-a")
                            && j + 1 < args.len(),
                    );
            }
            if let Some(sub_cmd) = args.get(j) {
                let sb = sub_cmd.unquoted.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
                let sub2 = args
                    .get(j + 1)
                    .map_or_else(String::new, |w| w.unquoted.to_ascii_lowercase());
                if is_networked_cli_invocation(&sb, &sub2) {
                    out.ambiguous = true;
                }
                inspect_clause_words(&args[j..], depth + 1, out);
            }
        }
        "curl" | "wget" => {
            if is_info_only_args(args) {
                return;
            }
            out.invokes_net_cli = true;
            if base == "curl" {
                out.invokes_curl = true;
            } else {
                out.invokes_wget = true;
            }
            let classify = if base == "curl" { curl_flag_kind } else { wget_flag_kind };
            let (pos, mut found) = collect_flagged_positionals(&base, args, classify, out);
            for p in pos {
                found += record_target_str(&p.unquoted, p.has_expansion, false, false, out);
            }
            if found == 0 {
                out.ambiguous = true;
            }
        }
        "ssh" | "sftp" => {
            if is_info_only_args(args) {
                return;
            }
            out.invokes_net_cli = true;
            let classify = if base == "sftp" { scp_sftp_flag_kind } else { ssh_flag_kind };
            let (pos, mut found) = collect_flagged_positionals(&base, args, classify, out);
            if let Some(dest) = pos.first() {
                found += record_target_str(&dest.unquoted, dest.has_expansion, base == "sftp", true, out);
            }
            for extra in pos.iter().skip(1) {
                if extra.unquoted.contains("://") {
                    scan_urls_in_text(&extra.unquoted, extra.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
            }
            if found == 0 {
                out.ambiguous = true;
            }
        }
        "scp" => {
            if is_info_only_args(args) {
                return;
            }
            out.invokes_net_cli = true;
            let (pos, mut found) = collect_flagged_positionals(&base, args, scp_sftp_flag_kind, out);
            for p in pos {
                if starts_with_scheme(&p.unquoted) || is_scp_like_remote(&p.unquoted) {
                    found += record_target_str(&p.unquoted, p.has_expansion, true, true, out);
                } else if p.has_expansion {
                    out.ambiguous = true;
                }
            }
            if found == 0 {
                out.ambiguous = true;
            }
        }
        "rsync" => {
            let mut i = 0usize;
            while let Some(w) = args.get(i) {
                let s = w.unquoted.as_str();
                if matches!(s, "-e" | "--rsh") {
                    out.ambiguous = true;
                    i += 2;
                    continue;
                }
                if s.starts_with("--rsh=") || (s.starts_with("-e") && s.len() > 2) {
                    out.ambiguous = true;
                    i += 1;
                    continue;
                }
                if matches!(s, "--exclude" | "--include" | "--filter" | "--port") {
                    i += 2;
                    continue;
                }
                if s.starts_with('-') {
                    i += 1;
                    continue;
                }
                if starts_with_scheme(s) || is_scp_like_remote(s) {
                    out.invokes_net_cli = true;
                    record_target_str(s, w.has_expansion, true, true, out);
                } else if w.has_expansion {
                    out.ambiguous = true;
                }
                i += 1;
            }
        }
        "socat" => {
            if is_info_only_args(args) {
                return;
            }
            out.invokes_net_cli = true;
            out.ambiguous = true;
            for w in args {
                if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
            }
        }
        "nc" | "ncat" | "netcat" | "telnet" | "ftp" | "ping" | "dig" | "host" | "nslookup" => {
            inspect_simple_host_cli(&base, args, out);
        }
        "git" => inspect_git_args(args, out),
        "gh" | "cargo" | "npm" | "pip" | "pip3" => inspect_pkg_or_gh_cli(&base, args, out),
        "openssl" => {
            let is_client = args.first().is_some_and(|w| w.unquoted == "s_client");
            let mut found = 0usize;
            let mut i = 0usize;
            while let Some(w) = args.get(i) {
                if matches!(w.unquoted.as_str(), "-connect" | "-proxy") {
                    out.invokes_net_cli = true;
                    if let Some(next) = args.get(i + 1) {
                        found += record_target_str(&next.unquoted, next.has_expansion, false, true, out);
                        i += 2;
                    } else {
                        out.ambiguous = true;
                        i += 1;
                    }
                    continue;
                }
                if w.unquoted.contains("://") {
                    found += scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
                i += 1;
            }
            if is_client && found == 0 {
                out.ambiguous = true;
            }
        }
        _ => {
            for w in args {
                if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                } else if w.unquoted.contains('@') && is_scp_like_remote(&w.unquoted) {
                    record_target_str(&w.unquoted, w.has_expansion, true, false, out);
                }
            }
        }
    }
}

fn extract_inner(command: &str, depth: u8, out: &mut CommandNetTargets) {
    if depth > MAX_SHELL_HOST_DEPTH {
        out.ambiguous = true;
        return;
    }
    let (segs, subs, unparsed) = split_prefix_segments_and_substitutions(command);
    if unparsed.is_some() {
        out.ambiguous = true;
    }
    for sub in &subs {
        if !sub.trim().is_empty() {
            extract_inner(sub, depth + 1, out);
        }
    }
    for seg in &segs {
        let mut s = seg.trim();
        loop {
            let prev = s.len();
            if let Some(rest) = s.strip_prefix('!') {
                if rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('(')
                {
                    s = rest.trim_start();
                }
            }
            s = strip_leading_compound_keyword(s);
            if s.len() == prev {
                break;
            }
        }
        if let Some((inner, rest)) = unwrap_compound_group_with_rest(s) {
            if !inner.is_empty() {
                extract_inner(inner, depth + 1, out);
            }
            for rw in tokenize_shell_words(rest) {
                scan_dev_socket_paths(&rw, &mut out.hosts, &mut out.ambiguous);
            }
            continue;
        }
        if matches!(s, "" | "fi" | "done" | "esac") {
            continue;
        }
        let raw_words = tokenize_shell_words(s);
        let mut clean_words = Vec::with_capacity(raw_words.len());
        let mut skip_next = false;
        for w in raw_words {
            scan_dev_socket_paths(&w, &mut out.hosts, &mut out.ambiguous);
            if skip_next {
                if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
                skip_next = false;
                continue;
            }
            if is_standalone_redir_op(&w.unquoted) {
                skip_next = true;
                continue;
            }
            if is_attached_redir(&w.unquoted) {
                if w.unquoted.contains("://") {
                    scan_urls_in_text(&w.unquoted, w.has_expansion, &mut out.hosts, &mut out.ambiguous);
                }
                continue;
            }
            clean_words.push(w);
        }
        inspect_clause_words(&clean_words, depth, out);
    }
}

/// Extracts all outbound network target hosts from `command` across compound clauses, pipes,
/// subshells, process/command substitutions, and nested `sh -c` invocations.
pub fn extract_command_net_targets(command: &str) -> CommandNetTargets {
    let mut out = CommandNetTargets::default();
    extract_inner(command, 0, &mut out);
    out
}

/// Extracts normalized concrete hosts referenced in diagnostic command output (URLs and common
/// CLI DNS/connect error messages), scrubbing userinfo, ports, queries, and fragments.
pub(crate) fn extract_output_hosts(text: &str) -> BTreeSet<String> {
    let sample = sample_head_tail(text, OUTPUT_SCAN_CHARS);
    let mut hosts = BTreeSet::new();
    let mut ignored_amb = false;
    scan_urls_in_text(&sample, false, &mut hosts, &mut ignored_amb);

    let low = sample.to_ascii_lowercase();
    for prefix in OUTPUT_HOST_PREFIXES {
        let mut cursor = 0usize;
        while let Some(rel) = low[cursor..].find(prefix) {
            let start = cursor + rel + prefix.len();
            if !sample.is_char_boundary(start) {
                break;
            }
            let rest = sample[start..].trim_start_matches([' ', '\t', '\'', '"', '`', '‘', '“']);
            let tok_end = rest
                .find(|c: char| {
                    c.is_whitespace()
                        || matches!(
                            c,
                            '\'' | '"' | '`' | '’' | '”' | ',' | ';' | ')' | '(' | '|' | '/' | '?'
                                | '#'
                        )
                })
                .unwrap_or(rest.len());
            let mut cand = rest[..tok_end].trim_end_matches([':', '.']);
            if let Some(after_at) = cand.rsplit_once('@').map(|(_, h)| h) {
                cand = after_at;
            }
            if let Some(h) = parse_host_target(cand, false, false) {
                hosts.insert(h);
            }
            cursor = start;
        }
    }
    hosts
}

fn contains_ident_token(hay: &str, token: &str) -> bool {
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

pub(crate) fn has_network_error_signature(low: &str) -> bool {
    STRONG_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || STRONG_NET_TOKENS.iter().any(|tok| contains_ident_token(low, tok))
        || CONNECT_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || CONNECT_NET_TOKENS.iter().any(|tok| contains_ident_token(low, tok))
}

fn mentions_loopback_literal(low: &str) -> bool {
    low.contains("127.0.0.1") || low.contains("localhost") || low.contains("::1")
}

/// Returns `(is_network_failure, output_hosts)` for a failed shell execution under active network
/// namespace isolation. Suppresses ordinary non-network failures and loopback-only
/// `connection refused` errors.
pub(crate) fn detect_network_isolation_failure(
    command: &str,
    targets: &CommandNetTargets,
    exit_code: i32,
    stdout: &str,
    stderr: &str,
) -> (bool, BTreeSet<String>) {
    if exit_code == 0 {
        return (false, BTreeSet::new());
    }
    let scan_stdout = stderr.trim().is_empty()
        || targets.invokes_net_cli
        || command.contains("2>&1")
        || command.contains("&>")
        || command.contains("|&");
    let mut combined = sample_head_tail(stderr, OUTPUT_SCAN_CHARS);
    if scan_stdout && !stdout.is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&sample_head_tail(stdout, OUTPUT_SCAN_CHARS));
    }
    let low = combined.to_ascii_lowercase();

    let strong_hit = STRONG_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || STRONG_NET_TOKENS.iter().any(|tok| contains_ident_token(&low, tok))
        || (targets.invokes_curl && exit_code == 6);
    let connect_hit = CONNECT_NET_SIGNATURES.iter().any(|sig| low.contains(sig))
        || CONNECT_NET_TOKENS.iter().any(|tok| contains_ident_token(&low, tok))
        || (targets.invokes_curl && exit_code == 7)
        || (targets.invokes_wget && exit_code == 4);

    if !strong_hit && !connect_hit {
        return (false, BTreeSet::new());
    }

    let output_hosts = extract_output_hosts(&combined);
    if strong_hit {
        return (true, output_hosts);
    }

    // Suppress loopback-only connection-refused/connect failures and local Unix-socket refusals.
    let has_any_host = !targets.hosts.is_empty() || !output_hosts.is_empty();
    let all_loopback = has_any_host
        && targets.hosts.iter().chain(output_hosts.iter()).all(|h| is_loopback_host(h));
    if all_loopback {
        return (false, BTreeSet::new());
    }
    if !has_any_host
        && (mentions_loopback_literal(&low) || low.contains(".sock") || low.contains("unix socket"))
    {
        return (false, BTreeSet::new());
    }
    (true, output_hosts)
}
