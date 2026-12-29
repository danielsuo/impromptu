//! Self-contained outbound public-safety leak firewall and GitHub slug/title helpers used by
//! `packages/flywheel/src/source.rs` (`0` `impromptu_media` dependency).

use impromptu_core::redact::redact_secrets;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub(crate) const KIND_GITHUB_ISSUE: &str = "github_issue";
pub(crate) const EDGE_DERIVED_FROM: &str = "derived_from";

/// Validates a `<owner>/<repo>` GitHub repository slug and returns `(owner, repo)`.
pub(crate) fn parse_repo_slug(raw: &str) -> Result<(String, String), String> {
    let trimmed = raw.trim();
    let (owner, repo) = trimmed
        .split_once('/')
        .ok_or_else(|| format!("invalid GitHub repo '{trimmed}': expected <owner>/<repo>"))?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return Err(format!(
            "invalid GitHub repo '{trimmed}': expected <owner>/<repo>"
        ));
    }
    for (label, seg) in [("owner", owner), ("repo", repo)] {
        if seg == "." || seg == ".." {
            return Err(format!("invalid GitHub {label} segment '{seg}'"));
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(format!("invalid character in GitHub {label} '{seg}'"));
        }
    }
    Ok((owner.to_string(), repo.to_string()))
}

/// Normalizes an untrusted inline title by collapsing whitespace and stripping control chars.
pub(crate) fn sanitize_inline_title(raw: &str) -> String {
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

fn is_ref_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0
        || !(bytes[idx - 1].is_ascii_alphanumeric()
            || matches!(bytes[idx - 1], b'_' | b'-' | b'.' | b'/'))
}

fn find_internal_tracker_ref(lower: &str) -> Option<&'static str> {
    let bytes = lower.as_bytes();
    for pos in 0..bytes.len() {
        let rest = &bytes[pos..];
        if !is_ref_boundary_before(bytes, pos) {
            continue;
        }
        for (url_pfx, label) in [
            (&b"http://cl/"[..], "internal change URL"),
            (&b"https://cl/"[..], "internal change URL"),
            (&b"http://b/"[..], "internal issue URL"),
            (&b"https://b/"[..], "internal issue URL"),
        ] {
            if rest.starts_with(url_pfx) && rest.get(url_pfx.len()).is_some_and(u8::is_ascii_digit)
            {
                return Some(label);
            }
        }
        for (go_pfx, label) in [
            (&b"http://go/"[..], "internal shortlink"),
            (&b"https://go/"[..], "internal shortlink"),
        ] {
            if rest.starts_with(go_pfx)
                && rest
                    .get(go_pfx.len())
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
            {
                return Some(label);
            }
        }
        for (short_pfx, label) in
            [(&b"cl/"[..], "internal change ref"), (&b"b/"[..], "internal issue ref")]
        {
            if rest.starts_with(short_pfx) {
                let after = &rest[short_pfx.len()..];
                let digits = after.iter().take_while(|b| b.is_ascii_digit()).count();
                if digits >= 1
                    && after
                        .get(digits)
                        .is_none_or(|b| !(b.is_ascii_alphanumeric() || *b == b'_'))
                {
                    return Some(label);
                }
            }
        }
    }
    None
}

fn host_boundary_before(bytes: &[u8], start: usize, entry: &str) -> bool {
    if entry.starts_with('.') {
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

pub(crate) fn canonical_ip_addr(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return IpAddr::V4(v4);
            }
            let segs = v6.segments();
            if segs[..6] == [0, 0, 0, 0, 0, 0] && (segs[6] != 0 || segs[7] > 1) {
                let hi = segs[6].to_be_bytes();
                let lo = segs[7].to_be_bytes();
                return IpAddr::V4(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
            }
            IpAddr::V6(v6)
        }
        v4 => v4,
    }
}

pub(crate) fn embedded_transition_ipv4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let segs = v6.segments();
    if segs[..6] == [0x0064, 0xff9b, 0, 0, 0, 0] {
        let hi = segs[6].to_be_bytes();
        let lo = segs[7].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    if segs[0] == 0x2002 {
        let hi = segs[1].to_be_bytes();
        let lo = segs[2].to_be_bytes();
        return Some(Ipv4Addr::new(hi[0], hi[1], lo[0], lo[1]));
    }
    None
}

pub(crate) fn is_private_or_loopback_ip(ip: IpAddr) -> bool {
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
            if let Ok(v4) = cand.parse::<Ipv4Addr>() {
                let [a, b, _, _] = v4.octets();
                if a == 10
                    || a == 127
                    || (a == 169 && b == 254)
                    || (a == 172 && (16..=31).contains(&b))
                    || (a == 192 && b == 168)
                    || (a == 100 && (64..=127).contains(&b))
                {
                    return Some(cand.to_string());
                }
            }
        }
        i = j + 1;
    }
    None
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
        let before_ok = i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b':');
        let mut j = i;
        while j < bytes.len()
            && (bytes[j].is_ascii_hexdigit() || bytes[j] == b':' || bytes[j] == b'.')
        {
            j += 1;
        }
        let orig_after_ok =
            j == bytes.len() || (!bytes[j].is_ascii_alphanumeric() && bytes[j] != b':');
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
                if let Ok(v6) = cand.parse::<Ipv6Addr>() {
                    let bracketed =
                        i > 0 && bytes[i - 1] == b'[' && end < bytes.len() && bytes[end] == b']';
                    if (!v6.is_unspecified() || bracketed)
                        && is_private_or_loopback_ip(IpAddr::V6(v6))
                    {
                        return Some(cand.to_string());
                    }
                }
            }
        }
        i = j + 1;
    }
    None
}

/// Scans outbound public text using [`redact_secrets`], internal tracker/path patterns,
/// private/loopback IPv4 & IPv6 literals, and caller-supplied `blocked_hosts`.
pub(crate) fn scan_for_leaks(text: &str, blocked_hosts: &[String]) -> Option<String> {
    if text.is_empty() {
        return None;
    }
    if redact_secrets(text) != text {
        return Some(
            "outbound payload contains a credential, private key, or token pattern".to_string(),
        );
    }
    let lower = text.to_ascii_lowercase();
    if let Some(label) = find_internal_tracker_ref(&lower) {
        return Some(format!("outbound payload contains {label} reference"));
    }
    let bytes = lower.as_bytes();
    for suffix in [".corp.example.com", ".corp", ".internal", ".local"]
        .into_iter()
        .chain(blocked_hosts.iter().map(String::as_str))
    {
        let pat = suffix.trim().to_ascii_lowercase();
        if pat.is_empty() {
            continue;
        }
        let mut search_from = 0;
        while let Some(rel) = lower[search_from..].find(&pat) {
            let start = search_from + rel;
            let end = start + pat.len();
            if host_boundary_before(bytes, start, &pat) && host_boundary_after(bytes, end) {
                return Some(format!("restricted host '{pat}'"));
            }
            search_from = end;
        }
    }
    let depot_slash = ["//", "depot/"].concat();
    let exp_slash = ["//", "experimental/"].concat();
    let tp_slash = ["//", "third_party/"].concat();
    let proto_slash = ["//", "prototypes/"].concat();
    for path_marker in [
        "/users/",
        "/home/",
        "c:\\users\\",
        "/src/cloud/",
        "/src/files/",
        "/src/head/",
        "/depot/",
        "/usr/local/corp/",
        depot_slash.as_str(),
        exp_slash.as_str(),
        tp_slash.as_str(),
        proto_slash.as_str(),
    ] {
        if lower.contains(path_marker) {
            return Some(format!("private local path '{path_marker}'"));
        }
    }
    for host in ["169.254.169.254", "localhost", "127.0.0.1"] {
        if lower.contains(host) {
            return Some(format!("internal host pattern '{host}'"));
        }
    }
    for sh in blocked_hosts {
        let trimmed = sh.trim().to_ascii_lowercase();
        if !trimmed.is_empty() && lower.contains(&trimmed) {
            return Some(format!("configured self_host '{trimmed}'"));
        }
    }
    if let Some(ip) = find_private_ipv4_literal(text) {
        return Some(format!("private/loopback IPv4 '{ip}'"));
    }
    if let Some(ip) = find_private_ipv6_literal(text) {
        return Some(format!("private/loopback IPv6 '{ip}'"));
    }
    None
}
