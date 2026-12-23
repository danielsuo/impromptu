//! Outbound `public_safe` leak guard and inbound author trust provenance.

use crate::config::EffectiveRepoConfig;
use impromptu_core::redact::redact_secrets;
use serde::{Deserialize, Serialize};

/// Structured violation returned when `public_safe = true` rejects an outbound payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeakViolation {
    pub code: String,
    pub category: String,
    pub detail: String,
}

impl std::fmt::Display for LeakViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}: {}", self.code, self.category, self.detail)
    }
}

/// Inbound trust and self-authorship provenance computed for issues and comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustProvenance {
    pub trusted: bool,
    pub is_self: bool,
}

/// Marker prefix embedded in idempotent bot progress comments.
pub const IMPROMPTU_HTML_MARKER_PREFIX: &str = "<!-- impromptu:";
pub const IMPROMPTU_KEY_MARKER_PREFIX: &str = "<!-- impromptu:key=";

pub fn format_idempotency_marker(key: &str) -> Result<String, String> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        return Err("idempotency_key must not be empty".to_string());
    }
    if trimmed.contains("-->") || trimmed.contains("<!--") || trimmed.chars().any(char::is_control)
    {
        return Err(
            "idempotency_key must not contain HTML comment delimiters or control chars".to_string(),
        );
    }
    Ok(format!("{IMPROMPTU_KEY_MARKER_PREFIX}{trimmed} -->"))
}

pub fn attach_idempotency_marker(body: &str, key: &str) -> Result<String, String> {
    let marker = format_idempotency_marker(key)?;
    if body.contains(&marker) {
        Ok(body.to_string())
    } else if body.trim().is_empty() {
        Ok(marker)
    } else {
        Ok(format!("{}\n\n{}", body.trim_end(), marker))
    }
}

/// Computes `trusted` and `is_self` for an inbound GitHub issue or comment.
pub fn evaluate_author_trust(
    author: &str,
    author_association: &str,
    body: &str,
    cfg: &EffectiveRepoConfig,
) -> TrustProvenance {
    let author_lc = author.trim();
    let assoc_uc = author_association.trim().to_ascii_uppercase();
    let trusted = cfg
        .trusted_authors
        .iter()
        .any(|u| u.eq_ignore_ascii_case(author_lc))
        || (cfg.trust_collaborators
            && matches!(assoc_uc.as_str(), "OWNER" | "MEMBER" | "COLLABORATOR"));
    let is_self = cfg
        .bot_login
        .as_deref()
        .is_some_and(|b| b.eq_ignore_ascii_case(author_lc))
        || body.contains(IMPROMPTU_HTML_MARKER_PREFIX);
    TrustProvenance { trusted, is_self }
}

fn is_ref_boundary_before(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let b = bytes[idx - 1];
    !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'))
}

fn is_internal_tracker_prefix(bytes: &[u8], pos: usize) -> Option<&'static str> {
    let rest = &bytes[pos..];
    for (url_pfx, label) in [
        (&b"http://cl/"[..], "internal change URL"),
        (&b"https://cl/"[..], "internal change URL"),
        (&b"http://b/"[..], "internal issue URL"),
        (&b"https://b/"[..], "internal issue URL"),
    ] {
        if rest.starts_with(url_pfx) && is_ref_boundary_before(bytes, pos) {
            let after = &rest[url_pfx.len()..];
            if !after.is_empty() && after[0].is_ascii_digit() {
                return Some(label);
            }
        }
    }
    for (go_pfx, label) in [
        (&b"http://go/"[..], "internal shortlink"),
        (&b"https://go/"[..], "internal shortlink"),
    ] {
        if rest.starts_with(go_pfx) && is_ref_boundary_before(bytes, pos) {
            let after = &rest[go_pfx.len()..];
            if !after.is_empty()
                && (after[0].is_ascii_alphanumeric() || after[0] == b'_' || after[0] == b'-')
            {
                return Some(label);
            }
        }
    }
    for (short_pfx, label) in [
        (&b"cl/"[..], "internal change ref"),
        (&b"b/"[..], "internal issue ref"),
    ] {
        if rest.starts_with(short_pfx) && is_ref_boundary_before(bytes, pos) {
            let after = &rest[short_pfx.len()..];
            let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
            if digits >= 1 {
                let next_ok = after
                    .get(digits)
                    .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'));
                if next_ok {
                    return Some(label);
                }
            }
        }
    }
    None
}

fn internal_host_suffixes() -> Vec<String> {
    vec![
        ".corp.example.com".to_string(),
        ".corp".to_string(),
        ".internal".to_string(),
        ".local".to_string(),
    ]
}

fn internal_path_markers() -> Vec<String> {
    vec![
        "/src/cloud/".to_string(),
        "/src/files/".to_string(),
        "/src/head/".to_string(),
        "/depot/".to_string(),
        ["//", "depot/"].concat(),
        ["//", "experimental/"].concat(),
        ["//", "third_party/"].concat(),
        ["//", "prototypes/"].concat(),
        "/usr/local/corp/".to_string(),
    ]
}

fn host_boundary_before(bytes: &[u8], start: usize, entry: &str) -> bool {
    if entry.starts_with('.') {
        // Suffix match (e.g. `.corp`, `.internal`): allow hostname characters or start/sep before `.`.
        return true;
    }
    match start.checked_sub(1).and_then(|i| bytes.get(i)) {
        None => true,
        Some(b) => *b == b'.' || (!b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_'),
    }
}

fn host_boundary_after(bytes: &[u8], end: usize) -> bool {
    match bytes.get(end) {
        None => true,
        Some(b) => !b.is_ascii_alphanumeric() && *b != b'-' && *b != b'_',
    }
}

fn is_private_ipv4_addr(v4: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = v4.octets();
    a == 10
        || a == 127
        || (a == 169 && b == 254)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..=127).contains(&b))
}

fn find_private_ipv4_literal(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let before_ok = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.');
        let mut j = i;
        while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
            j += 1;
        }
        let after_ok = j == bytes.len() || !bytes[j].is_ascii_alphanumeric();
        if before_ok && after_ok {
            let cand = &text[i..j];
            let parts: Vec<&str> = cand.split('.').collect();
            if parts.len() == 4
                && parts
                    .iter()
                    .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
            {
                if let (Ok(a), Ok(b), Ok(c), Ok(d)) = (
                    parts[0].parse::<u8>(),
                    parts[1].parse::<u8>(),
                    parts[2].parse::<u8>(),
                    parts[3].parse::<u8>(),
                ) {
                    if is_private_ipv4_addr(std::net::Ipv4Addr::new(a, b, c, d)) {
                        return Some(cand.to_string());
                    }
                }
            }
        }
        i = j + 1;
    }
    None
}

fn is_private_ipv6_addr(v6: std::net::Ipv6Addr, raw: &str, bracketed: bool) -> bool {
    let segs = v6.segments();
    if v6.is_loopback()
        || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA (incl. fd00:ec2::254)
        || (v6.is_unspecified() && (raw != "::" || bracketed))
    {
        return true;
    }
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_private_ipv4_addr(v4) || v4.is_unspecified();
    }
    if segs[..6] == [0, 0, 0, 0, 0, 0] && !matches!((segs[6], segs[7]), (0, 0) | (0, 1)) {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        let v4 = std::net::Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]);
        return is_private_ipv4_addr(v4);
    }
    // NAT64 well-known 64:ff9b::/96 (RFC 6052) and 6to4 2002::/16 (RFC 3056).
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return is_private_ipv4_addr(std::net::Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return is_private_ipv4_addr(std::net::Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if (segs[0] & 0xffc0) == 0xfec0
        || segs[..4] == [0x0100, 0, 0, 0]
        || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 1)
    {
        return true;
    }
    false
}

fn find_private_ipv6_literal(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !(b.is_ascii_hexdigit() || b == b':') {
            i += 1;
            continue;
        }
        let before_ok = i == 0
            || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b':' && bytes[i - 1] != b'.');
        let mut j = i;
        while j < bytes.len()
            && (bytes[j].is_ascii_hexdigit() || bytes[j] == b':' || bytes[j] == b'.')
        {
            j += 1;
        }
        let orig_after_ok = j == bytes.len()
            || (!bytes[j].is_ascii_alphanumeric() && bytes[j] != b':');
        // Strip trailing sentence '.' and a single trailing prose ':' (e.g. "host fe80::1: down")
        // without stripping "::".
        let mut after_end = j;
        while after_end > i && bytes[after_end - 1] == b'.' {
            after_end -= 1;
        }
        let end = if orig_after_ok
            && after_end >= i + 2
            && bytes[after_end - 1] == b':'
            && bytes[after_end - 2] != b':'
        {
            after_end - 1
        } else {
            after_end
        };
        if before_ok && orig_after_ok && end > i {
            let cand = &text[i..end];
            if cand.contains(':') {
                if let Ok(v6) = cand.parse::<std::net::Ipv6Addr>() {
                    let bracketed = i > 0
                        && bytes[i - 1] == b'['
                        && end < bytes.len()
                        && bytes[end] == b']';
                    if is_private_ipv6_addr(v6, cand, bracketed) {
                        return Some(cand.to_string());
                    }
                }
            }
        }
        i = j + 1;
    }
    None
}

pub fn sanitize_inline_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if mapped.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim().to_string()
}

/// Validates that `text` is safe for public GitHub egress when `cfg.public_safe` is `true`.
pub fn check_public_safe(text: &str, cfg: &EffectiveRepoConfig) -> Result<(), LeakViolation> {
    if !cfg.public_safe || text.is_empty() {
        return Ok(());
    }

    if redact_secrets(text) != text {
        return Err(LeakViolation {
            code: "E_PUBLIC_SAFE_SECRET".to_string(),
            category: "secret".to_string(),
            detail: "outbound payload contains a credential, private key, or token pattern"
                .to_string(),
        });
    }

    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();

    for idx in 0..bytes.len() {
        if let Some(label) = is_internal_tracker_prefix(bytes, idx) {
            return Err(LeakViolation {
                code: "E_PUBLIC_SAFE_INTERNAL_REF".to_string(),
                category: label.to_string(),
                detail: format!("outbound payload contains {label} reference"),
            });
        }
    }

    for suffix in internal_host_suffixes()
        .into_iter()
        .chain(cfg.blocked_hosts.iter().map(|s| s.to_ascii_lowercase()))
    {
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(&suffix) {
            let start = search_from + rel;
            let end = start + suffix.len();
            if host_boundary_before(bytes, start, &suffix) && host_boundary_after(bytes, end) {
                return Err(LeakViolation {
                    code: "E_PUBLIC_SAFE_INTERNAL_HOST".to_string(),
                    category: "internal host".to_string(),
                    detail: format!(
                        "outbound payload references restricted host suffix '{suffix}'"
                    ),
                });
            }
            search_from = end;
        }
    }

    for marker in internal_path_markers()
        .into_iter()
        .chain(cfg.blocked_patterns.iter().map(|s| s.to_ascii_lowercase()))
    {
        if lower.contains(&marker) {
            return Err(LeakViolation {
                code: "E_PUBLIC_SAFE_INTERNAL_PATH".to_string(),
                category: "internal path".to_string(),
                detail: format!("outbound payload contains restricted path or pattern '{marker}'"),
            });
        }
    }

    if let Some(ip) = find_private_ipv4_literal(text) {
        return Err(LeakViolation {
            code: "E_PUBLIC_SAFE_PRIVATE_IP".to_string(),
            category: "private IP".to_string(),
            detail: format!("outbound payload contains private/loopback IPv4 '{ip}'"),
        });
    }

    if let Some(ip) = find_private_ipv6_literal(text) {
        return Err(LeakViolation {
            code: "E_PUBLIC_SAFE_PRIVATE_IP".to_string(),
            category: "private IP".to_string(),
            detail: format!("outbound payload contains private/loopback IPv6 '{ip}'"),
        });
    }

    Ok(())
}
