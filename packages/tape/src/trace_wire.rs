//! Pure, zero-SQLite, zero-Store trace/skill-usage wire DTOs and URI-safe sidecar path helpers.

use crate::non_empty;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(feature = "sqlite")]
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const MAX_TRACES_PER_AGENT: usize = 2000;
pub const MAX_SUMMARY_TRACES_PER_AGENT: usize = 20_000;
pub const MAX_TRACE_PREVIEW_BYTES: usize = 2048;

const REDACTED_URI_PASSWORD: &str = "<redacted>";

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn is_uri_scheme_str(scheme: &str) -> bool {
    let bytes = scheme.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_'))
}

pub(crate) fn is_remote_store_target(raw: &str) -> bool {
    let trimmed = raw.trim();
    let Some(idx) = trimmed.find("://") else {
        return false;
    };
    let scheme = &trimmed[..idx];
    !scheme.is_empty()
        && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        && !scheme.eq_ignore_ascii_case("file")
        && !scheme.eq_ignore_ascii_case("memory")
}

fn percent_decode_lossy(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn redact_uri_query(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for (idx, pair) in query.split('&').enumerate() {
        if idx > 0 {
            out.push('&');
        }
        let Some((k, v)) = pair.split_once('=') else {
            out.push_str(pair);
            continue;
        };
        let key_low = percent_decode_lossy(k).trim().to_ascii_lowercase();
        out.push_str(k);
        out.push('=');
        if matches!(key_low.as_str(), "password" | "passwd") {
            if !v.is_empty() {
                out.push_str(REDACTED_URI_PASSWORD);
            }
        } else if key_low == "direct_url" {
            let decoded = percent_decode_lossy(v);
            let dec_red = redact_store_uri(&decoded);
            if dec_red != decoded {
                if v.contains("://") && !v.contains('%') {
                    out.push_str(&dec_red);
                } else {
                    out.push_str(REDACTED_URI_PASSWORD);
                }
            } else {
                out.push_str(v);
            }
        } else {
            out.push_str(v);
        }
    }
    out
}

/// Replaces embedded URI passwords (`scheme://user:pw@host`, `?password=pw`, and credentialed
/// `?direct_url=...`) with `<redacted>` while leaving local paths and passwordless URIs intact.
pub(crate) fn redact_store_uri(raw: &str) -> String {
    let trimmed_start = raw.len() - raw.trim_start().len();
    let trimmed_end = raw.trim_end().len();
    if trimmed_start >= trimmed_end {
        return raw.to_string();
    }
    let trimmed = &raw[trimmed_start..trimmed_end];
    let Some(idx) = trimmed.find("://") else {
        return raw.to_string();
    };
    let scheme = &trimmed[..idx];
    if !is_uri_scheme_str(scheme) {
        return raw.to_string();
    }
    let rest = &trimmed[idx + 3..];
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    let (auth_and_path, query) = match before_frag.split_once('?') {
        Some((ap, q)) => (ap, Some(q)),
        None => (before_frag, None),
    };
    let (authority, path) = match auth_and_path.split_once('/') {
        Some((a, p)) => (a, Some(p)),
        None => (auth_and_path, None),
    };
    let mut out = String::with_capacity(raw.len());
    out.push_str(&raw[..trimmed_start]);
    out.push_str(scheme);
    out.push_str("://");
    if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
        if let Some((user, _pw)) = userinfo.split_once(':') {
            out.push_str(user);
            out.push(':');
            out.push_str(REDACTED_URI_PASSWORD);
            out.push('@');
            out.push_str(hostport);
        } else {
            out.push_str(authority);
        }
    } else {
        out.push_str(authority);
    }
    if let Some(p) = path {
        out.push('/');
        out.push_str(p);
    }
    if let Some(q) = query {
        out.push('?');
        out.push_str(&redact_uri_query(q));
    }
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out.push_str(&raw[trimmed_end..]);
    out
}

#[cfg(feature = "sqlite")]
pub(crate) fn redact_store_path(path: &Path) -> String {
    redact_store_uri(&path.to_string_lossy())
}

#[cfg(feature = "sqlite")]
pub(crate) fn redact_uri_passwords_in_text(raw: &str) -> String {
    if !raw.contains("://") {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let mut s_start = sep;
        while s_start > cursor {
            let b = bytes[s_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.' | b'_') {
                s_start -= 1;
            } else {
                break;
            }
        }
        if !is_uri_scheme_str(&raw[s_start..sep]) {
            out.push_str(&raw[cursor..sep + 3]);
            cursor = sep + 3;
            continue;
        }
        out.push_str(&raw[cursor..s_start]);
        let mut end = sep + 3;
        let mut bracket_depth = 0usize;
        while end < bytes.len() {
            if bytes[end..].starts_with(REDACTED_URI_PASSWORD.as_bytes()) {
                end += REDACTED_URI_PASSWORD.len();
                continue;
            }
            let b = bytes[end];
            if b == b'[' {
                bracket_depth += 1;
                end += 1;
                continue;
            }
            if b == b']' && bracket_depth > 0 {
                bracket_depth -= 1;
                end += 1;
                continue;
            }
            if b.is_ascii_whitespace()
                || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b',' | b';' | b'\\')
            {
                break;
            }
            end += 1;
        }
        out.push_str(&redact_store_uri(&raw[s_start..end]));
        cursor = end;
    }
    out.push_str(&raw[cursor..]);
    out
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// Resolves the sibling `traces.db` path adjacent to a local Store file path,
/// or a credential-free hashed sidecar path under the state directory for remote
/// store URIs (never treating `scheme://user:pw@...` as a relative directory).
pub fn traces_db_path_for_store(store_path: &Path) -> PathBuf {
    let raw = store_path.to_string_lossy();
    let trimmed = raw.trim();
    if is_remote_store_target(trimmed) {
        let redacted = redact_store_uri(trimmed);
        let hash = fnv1a_64(redacted.as_bytes());
        let base = std::env::var("IMP_STATE_DIR")
            .ok()
            .and_then(|v| non_empty(&v).map(PathBuf::from))
            .unwrap_or_else(crate::local_io::state_dir);
        return base.join("remote-stores").join(format!("{hash:016x}")).join("traces.db");
    }
    crate::local_io::sibling_db_path_for_store(store_path, "traces.db")
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct TraceEntry {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub step: u32,
    pub kind: String,
    pub payload: Value,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillUsageItem {
    pub skill_name: String,
    pub origin: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageRecord {
    pub seq: i64,
    pub agent_id: String,
    pub turn: u64,
    pub skill_name: String,
    pub origin: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub mode: String,
    pub trigger: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SkillUsageSummary {
    pub skill_name: String,
    pub uses: u64,
    pub agents: Vec<String>,
    pub origins: Vec<String>,
    pub triggers: Vec<String>,
    pub last_turn: u64,
    pub last_used_at: i64,
}

#[cfg(feature = "sqlite")]
#[derive(Debug, Clone, Default)]
pub(crate) struct ExtractedSkillsState {
    pub items: Vec<SkillUsageItem>,
    pub loaded_count: usize,
    pub advertised_count: usize,
    pub origin_counts: BTreeMap<String, usize>,
}

#[cfg(feature = "sqlite")]
pub(crate) fn extract_skills_usage_from_state(val: &Value) -> ExtractedSkillsState {
    let loaded_count = val["loaded_count"].as_u64().unwrap_or(0) as usize;
    let advertised_count = val["invocable"].as_array().map_or(0, Vec::len);
    let mut origin_counts = BTreeMap::new();
    if let Some(obj) = val["origin_counts"].as_object() {
        for (k, v) in obj {
            if let Some(n) = v.as_u64() {
                origin_counts.insert(k.clone(), n as usize);
            }
        }
    }
    ExtractedSkillsState {
        items: extract_skill_usage_items_from_state(val),
        loaded_count,
        advertised_count,
        origin_counts,
    }
}

pub(crate) fn extract_skill_usage_items_from_state(val: &Value) -> Vec<SkillUsageItem> {
    let mut items = Vec::new();
    if let Some(arr) = val["turn_usage"].as_array() {
        for u in arr {
            let Some(name) = u["name"].as_str().and_then(non_empty) else { continue };
            items.push(SkillUsageItem {
                skill_name: name.into(),
                origin: u["origin"].as_str().unwrap_or("").into(),
                source: u["source"].as_str().unwrap_or("").into(),
                path: u["path"].as_str().and_then(non_empty).map(Into::into),
                via: u["via"].as_str().and_then(non_empty).map(Into::into),
                mode: u["mode"].as_str().and_then(non_empty).unwrap_or("injected").into(),
                trigger: u["trigger"].as_str().unwrap_or("").into(),
                matched: u["matched"].as_str().and_then(non_empty).map(Into::into),
            });
        }
    } else if let Some(arr) = val["injected_skills"].as_array() {
        let avail = val["available"].as_array();
        for n in arr.iter().filter_map(Value::as_str).filter_map(non_empty) {
            let meta = avail.and_then(|v| v.iter().find(|e| e["name"].as_str() == Some(n)));
            items.push(SkillUsageItem {
                skill_name: n.into(),
                origin: String::new(),
                source: meta.and_then(|m| m["source"].as_str()).unwrap_or("").into(),
                path: meta.and_then(|m| m["path"].as_str()).and_then(non_empty).map(Into::into),
                via: None,
                mode: "injected".into(),
                trigger: "turn_match".into(),
                matched: None,
            });
        }
    }
    items
}

pub fn truncate_utf8_bytes(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.into(), false);
    }
    let end = (0..=max).rev().find(|&i| s.is_char_boundary(i)).unwrap_or(0);
    (s[..end].into(), true)
}

pub fn format_skill_usage(records: &[SkillUsageRecord], summary: &[SkillUsageSummary]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "skills used: {} unique, {} events", summary.len(), records.len());
    for s in summary {
        let orig = if s.origins.is_empty() { "-".into() } else { s.origins.join(",") };
        let trig = if s.triggers.is_empty() { "-".into() } else { s.triggers.join(",") };
        let _ = writeln!(
            out,
            "  {:<24} uses={:<4} origins=[{}] triggers=[{}] agents={:?} last_turn={}",
            s.skill_name, s.uses, orig, trig, s.agents, s.last_turn
        );
    }
    if !records.is_empty() {
        let _ = writeln!(out, "recent events:");
        for r in records {
            let orig = if r.origin.is_empty() { "-" } else { r.origin.as_str() };
            let trig = if r.trigger.is_empty() { "-" } else { r.trigger.as_str() };
            let via = r.via.as_deref().or(r.path.as_deref()).unwrap_or(&r.source);
            let _ = writeln!(
                out,
                "  #{:<4} agent={} turn={} skill={} mode={} origin={} trigger={} via={}",
                r.seq, r.agent_id, r.turn, r.skill_name, r.mode, orig, trig, via
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_store_uri_sidecar_redacts_credentials_and_hashes_deterministically() {
        let uri_a = Path::new("postgres://alice:super_secret_pw@db.example.com:5432/app?password=qp1");
        let uri_b = Path::new("postgres://alice:rotated_pw_999@db.example.com:5432/app?password=qp2");
        let path_a = traces_db_path_for_store(uri_a);
        let path_b = traces_db_path_for_store(uri_b);
        assert_eq!(path_a, path_b, "password rotation must preserve hashed remote traces.db path");
        let rendered = path_a.to_string_lossy();
        assert!(!rendered.contains("super_secret_pw") && !rendered.contains("qp1"));
        assert!(rendered.contains("remote-stores/") && rendered.ends_with("/traces.db"));

        let local = traces_db_path_for_store(Path::new("/tmp/imp-local/store.db"));
        assert_eq!(local, PathBuf::from("/tmp/imp-local/traces.db"));
    }
}
