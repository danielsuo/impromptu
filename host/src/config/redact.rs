//! Zero-dependency pure-Rust secret redaction for strings and `serde_json::Value`.

use serde_json::{Map, Value};

pub(crate) const REDACTED: &str = "[REDACTED]";
pub(crate) const REDACTED_PEM: &str = "[REDACTED_PRIVATE_KEY]";
const PEM_BEGIN: &str = "-----BEGIN ";
const PEM_END: &str = "-----END ";
const PEM_PRIV_TAIL: &str = "PRIVATE KEY-----";

const SENSITIVE_QUERY_KEYS: &[&str] = &[
    "key",
    "api_key",
    "apikey",
    "api-key",
    "token",
    "access_token",
    "refresh_token",
    "auth_token",
    "secret",
    "password",
    "passwd",
    "auth",
    "x-api-key",
    "x-goog-api-key",
];

const SENSITIVE_KV_EXACT: &[&str] = &[
    "api_key",
    "apikey",
    "access_token",
    "accesstoken",
    "refresh_token",
    "refreshtoken",
    "client_secret",
    "clientsecret",
    "private_key",
    "privatekey",
    "secret_key",
    "secretkey",
    "auth_token",
    "authtoken",
    "bearer_token",
    "bearertoken",
    "session_token",
    "sessiontoken",
    "id_token",
    "idtoken",
    "secret",
    "password",
    "passwd",
    "x_api_key",
    "x_goog_api_key",
    "authorization",
];

const SENSITIVE_KV_SUFFIXES: &[&str] = &[
    "_api_key",
    "_apikey",
    "_access_token",
    "_refresh_token",
    "_auth_token",
    "_bearer_token",
    "_secret",
    "_password",
    "_passwd",
];

pub fn redact_secrets(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii() {
            if let Some(next) = try_redact_at(input, bytes, i, &mut out) {
                i = next;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn redact_json(val: &Value) -> Value {
    redact_json_with_extra_keys(val, &[])
}

/// Like [`redact_json`], additionally redacting object entries whose key matches any entry in
/// `extra_sensitive_keys` ignoring ASCII case and non-alphanumeric separators (e.g. `"Set-Cookie"`,
/// `"set_cookie"`, and `"setcookie"` all match). Matched non-empty scalar values (including numbers
/// and booleans) are replaced with `[REDACTED]`; empty/whitespace strings and `null` are preserved,
/// and nested objects/arrays are scrubbed recursively.
pub fn redact_json_with_extra_keys(val: &Value, extra_sensitive_keys: &[&str]) -> Value {
    match val {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|v| redact_json_with_extra_keys(v, extra_sensitive_keys))
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let extra_hit = extra_sensitive_keys.iter().any(|ek| key_ident_eq(k, ek));
                let rv = if extra_hit || is_sensitive_key_name(k) {
                    match v {
                        Value::String(s) if s.trim().is_empty() => v.clone(),
                        Value::String(_) => Value::String(REDACTED.into()),
                        Value::Object(_) | Value::Array(_) => {
                            redact_json_with_extra_keys(v, extra_sensitive_keys)
                        }
                        Value::Null => Value::Null,
                        _ if extra_hit => Value::String(REDACTED.into()),
                        _ => v.clone(),
                    }
                } else {
                    redact_json_with_extra_keys(v, extra_sensitive_keys)
                };
                out.insert(k.clone(), rv);
            }
            Value::Object(out)
        }
        _ => val.clone(),
    }
}

fn key_ident_eq(a: &str, b: &str) -> bool {
    fn norm(s: &str) -> impl Iterator<Item = u8> + '_ {
        s.bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_lowercase())
    }
    let mut na = norm(a).peekable();
    na.peek().is_some() && na.eq(norm(b))
}

fn try_redact_at(input: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    try_redact_pem(input, i, out)
        .or_else(|| try_redact_url_userinfo(input, bytes, i, out))
        .or_else(|| try_redact_query_param(input, bytes, i, out))
        .or_else(|| try_redact_bearer(input, bytes, i, out))
        .or_else(|| try_redact_prefixed_token(input, bytes, i, out))
        .or_else(|| try_redact_kv_field(input, bytes, i, out))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_horiz_ws(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn skip_horiz_ws(bytes: &[u8], mut j: usize) -> usize {
    while j < bytes.len() && is_horiz_ws(bytes[j]) {
        j += 1;
    }
    j
}

fn eq_ignore_ascii(hay: &str, prefix: &str) -> bool {
    hay.len() >= prefix.len() && hay.is_bytes_eq_ci(prefix)
}

trait StrCiExt {
    fn is_bytes_eq_ci(&self, prefix: &str) -> bool;
}

impl StrCiExt for str {
    fn is_bytes_eq_ci(&self, prefix: &str) -> bool {
        self.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
    }
}

fn try_redact_pem(input: &str, i: usize, out: &mut String) -> Option<usize> {
    let rest = &input[i..];
    if !rest.starts_with(PEM_BEGIN) {
        return None;
    }
    let hdr_rel = rest[PEM_BEGIN.len()..].find("-----")?;
    if hdr_rel > 48 {
        return None;
    }
    let hdr_end = PEM_BEGIN.len() + hdr_rel + 5;
    if !rest[..hdr_end].ends_with(PEM_PRIV_TAIL) {
        return None;
    }
    if let Some(end_rel) = rest[hdr_end..].find(PEM_END) {
        let after_end = hdr_end + end_rel;
        if let Some(tail_rel) = rest[after_end + PEM_END.len()..].find("-----") {
            if tail_rel <= 48 {
                let block_end = after_end + PEM_END.len() + tail_rel + 5;
                if rest[after_end..block_end].ends_with(PEM_PRIV_TAIL) {
                    out.push_str(REDACTED_PEM);
                    return Some(i + block_end);
                }
            }
        }
    }
    let mut j = i + hdr_end;
    let bytes = input.as_bytes();
    while j < bytes.len() {
        let b = bytes[j];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'\\' | b'\r' | b'\n' | b' ')
        {
            j += 1;
        } else {
            break;
        }
    }
    out.push_str(REDACTED_PEM);
    Some(j)
}

fn try_redact_url_userinfo(input: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let mut j = i;
    if j >= bytes.len() || !bytes[j].is_ascii_alphabetic() {
        return None;
    }
    while j < bytes.len() && j - i < 16 {
        let b = bytes[j];
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
            j += 1;
        } else {
            break;
        }
    }
    if j + 3 > bytes.len() || &bytes[j..j + 3] != b"://" {
        return None;
    }
    let auth_start = j + 3;
    let mut k = auth_start;
    let mut at_pos = None;
    while k < bytes.len() {
        let b = bytes[k];
        if matches!(
            b,
            b'/' | b'?' | b'#' | b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b',' | b';'
        ) || b.is_ascii_whitespace()
        {
            break;
        }
        if b == b'@' && at_pos.is_none() {
            at_pos = Some(k);
        }
        k += 1;
    }
    let at = at_pos?;
    let userinfo = &input[auth_start..at];
    if !userinfo.contains(':') {
        return None;
    }
    if userinfo == REDACTED {
        out.push_str(&input[i..=at]);
        return Some(at + 1);
    }
    out.push_str(&input[i..auth_start]);
    out.push_str(REDACTED);
    out.push('@');
    Some(at + 1)
}

fn try_redact_query_param(input: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    let delim = bytes[i];
    if delim != b'?' && delim != b'&' {
        return None;
    }
    let rest = &input[i + 1..];
    let key = SENSITIVE_QUERY_KEYS.iter().find(|&&k| {
        rest.len() > k.len() && eq_ignore_ascii(rest, k) && rest.as_bytes()[k.len()] == b'='
    })?;
    let val_start = i + 1 + key.len() + 1;
    if input[val_start..].starts_with(REDACTED) {
        let end = val_start + REDACTED.len();
        out.push_str(&input[i..end]);
        return Some(end);
    }
    let mut j = val_start;
    while j < bytes.len() {
        let b = bytes[j];
        if matches!(b, b'&' | b'#' | b'"' | b'\'' | b')' | b']' | b'>' | b'}' | b',' | b';' | b'\\')
            || b.is_ascii_whitespace()
            || (b == b':' && (j + 1 >= bytes.len() || bytes[j + 1].is_ascii_whitespace()))
        {
            break;
        }
        j += 1;
    }
    let val = &input[val_start..j];
    if val.is_empty() || val.starts_with('$') || val.starts_with('<') {
        return None;
    }
    out.push_str(&input[i..val_start]);
    out.push_str(REDACTED);
    Some(j)
}

fn is_bearer_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'=' | b'~')
}

fn scan_bearer_tok(input: &str, bytes: &[u8], start: usize) -> Option<(usize, usize, bool)> {
    let ws = skip_horiz_ws(bytes, start);
    if ws == start {
        return None;
    }
    if input[ws..].starts_with(REDACTED) {
        return Some((ws, ws + REDACTED.len(), true));
    }
    let mut j = ws;
    while j < bytes.len() && is_bearer_token_byte(bytes[j]) {
        j += 1;
    }
    let tok = &input[ws..j];
    if tok.is_empty() {
        return None;
    }
    let has_sig = tok.bytes().any(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'='));
    if tok.len() >= 12 || (tok.len() >= 8 && has_sig) {
        Some((ws, j, false))
    } else {
        None
    }
}

fn try_redact_bearer(input: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let rest = &input[i..];
    if eq_ignore_ascii(rest, "authorization:") {
        let after_hdr = skip_horiz_ws(bytes, i + "authorization:".len());
        let after_rest = &input[after_hdr..];
        for scheme in ["bearer", "basic", "token"] {
            if eq_ignore_ascii(after_rest, scheme) {
                if let Some((tok_start, tok_end, already)) =
                    scan_bearer_tok(input, bytes, after_hdr + scheme.len())
                {
                    if already {
                        out.push_str(&input[i..tok_end]);
                    } else {
                        out.push_str(&input[i..tok_start]);
                        out.push_str(REDACTED);
                    }
                    return Some(tok_end);
                }
            }
        }
        if after_rest.starts_with(REDACTED) {
            let end = after_hdr + REDACTED.len();
            out.push_str(&input[i..end]);
            return Some(end);
        }
        let mut j = after_hdr;
        while j < bytes.len() && is_bearer_token_byte(bytes[j]) {
            j += 1;
        }
        let raw = &input[after_hdr..j];
        let has_sig = raw.bytes().any(|b| b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-' | b'+' | b'/' | b'='));
        if !raw.is_empty() && (raw.len() >= 12 || (raw.len() >= 8 && has_sig)) {
            out.push_str(&input[i..after_hdr]);
            out.push_str(REDACTED);
            return Some(j);
        }
        return None;
    }
    if eq_ignore_ascii(rest, "bearer") {
        if let Some((tok_start, tok_end, already)) =
            scan_bearer_tok(input, bytes, i + "bearer".len())
        {
            if already {
                out.push_str(&input[i..tok_end]);
            } else {
                out.push_str(&input[i..tok_start]);
                out.push_str(REDACTED);
            }
            return Some(tok_end);
        }
    }
    None
}

fn is_token_char_std(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_token_char_gh(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_token_char_slack(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

fn is_token_char_aws(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}

type TokenRule = (&'static str, usize, fn(u8) -> bool);

fn try_redact_prefixed_token(
    input: &str,
    bytes: &[u8],
    i: usize,
    out: &mut String,
) -> Option<usize> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let rest = &input[i..];
    let rules: &[TokenRule] = &[
        ("github_pat_", 16, is_token_char_gh),
        ("ghp_", 16, is_token_char_gh),
        ("gho_", 16, is_token_char_gh),
        ("ghu_", 16, is_token_char_gh),
        ("ghs_", 16, is_token_char_gh),
        ("ghr_", 16, is_token_char_gh),
        ("sk-ant-", 6, is_token_char_std),
        ("sk-proj-", 8, is_token_char_std),
        ("sk-svcacct-", 8, is_token_char_std),
        ("sk-", 12, is_token_char_std),
        ("AIza", 16, is_token_char_std),
        ("xoxb-", 12, is_token_char_slack),
        ("xoxp-", 12, is_token_char_slack),
        ("xoxa-", 12, is_token_char_slack),
        ("xoxr-", 12, is_token_char_slack),
        ("xoxs-", 12, is_token_char_slack),
        ("AKIA", 16, is_token_char_aws),
    ];
    for &(pfx, min_body, pred) in rules {
        if rest.starts_with(pfx) {
            let body_start = i + pfx.len();
            let mut j = body_start;
            while j < bytes.len() && pred(bytes[j]) {
                j += 1;
            }
            if j - body_start >= min_body {
                if pfx == "AKIA" && j < bytes.len() && bytes[j].is_ascii_lowercase() {
                    return None;
                }
                out.push_str(REDACTED);
                return Some(j);
            }
        }
    }
    None
}

pub(crate) fn normalize_sensitive_key_name(key: &str) -> String {
    let mut norm = String::with_capacity(key.len() + 4);
    let mut prev_lower = false;
    for b in key.trim().bytes() {
        if b == b'-' {
            norm.push('_');
            prev_lower = false;
        } else {
            if prev_lower && b.is_ascii_uppercase() && !norm.ends_with('_') {
                norm.push('_');
            }
            norm.push(b.to_ascii_lowercase() as char);
            prev_lower = b.is_ascii_lowercase();
        }
    }
    norm
}

pub fn is_sensitive_key_name(key: &str) -> bool {
    let norm = normalize_sensitive_key_name(key);
    if SENSITIVE_KV_EXACT.contains(&norm.as_str()) {
        return true;
    }
    SENSITIVE_KV_SUFFIXES.iter().any(|sfx| norm.ends_with(sfx) && norm.len() > sfx.len())
}

fn is_benign_kv_value(val: &str, quoted: bool) -> bool {
    let t = val.trim();
    if t.is_empty()
        || t == REDACTED
        || t == REDACTED_PEM
        || t.starts_with('$')
        || (t.starts_with('<') && t.ends_with('>'))
    {
        return true;
    }
    if matches!(
        t.to_ascii_lowercase().as_str(),
        "null" | "true" | "false" | "none" | "undefined" | "redacted"
    ) {
        return true;
    }
    if quoted {
        t.len() < 3
    } else {
        t.len() < 4
            || t.contains('(')
            || t.contains('<')
            || t.contains('>')
            || matches!(t, "String" | "Option" | "bool" | "str" | "Value")
            || t.starts_with("self.")
            || t.starts_with("cfg.")
    }
}

fn try_redact_kv_field(input: &str, bytes: &[u8], i: usize, out: &mut String) -> Option<usize> {
    if i > 0 && is_ident_byte(bytes[i - 1]) {
        return None;
    }
    let quote = match bytes[i] {
        b'"' | b'\'' => Some(bytes[i]),
        _ => None,
    };
    let key_start = i + usize::from(quote.is_some());
    let mut j = key_start;
    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-')) {
        j += 1;
    }
    if j == key_start {
        return None;
    }
    let key = &input[key_start..j];
    if !is_sensitive_key_name(key) {
        return None;
    }
    if let Some(q) = quote {
        if j >= bytes.len() || bytes[j] != q {
            return None;
        }
        j += 1;
    }
    let sep_pos = skip_horiz_ws(bytes, j);
    if sep_pos >= bytes.len() || !matches!(bytes[sep_pos], b'=' | b':') {
        return None;
    }
    let sep = bytes[sep_pos];
    if sep_pos + 1 < bytes.len() {
        let nxt = bytes[sep_pos + 1];
        if (sep == b'=' && matches!(nxt, b'=' | b'>')) || (sep == b':' && matches!(nxt, b':' | b'='))
        {
            return None;
        }
    }
    let val_pos = skip_horiz_ws(bytes, sep_pos + 1);
    if val_pos >= bytes.len() {
        return None;
    }
    if matches!(bytes[val_pos], b'"' | b'\'') {
        let vq = bytes[val_pos];
        let mut k = val_pos + 1;
        let mut escaped = false;
        while k < bytes.len() {
            let b = bytes[k];
            if matches!(b, b'\n' | b'\r') {
                return None;
            }
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == vq {
                break;
            }
            k += 1;
        }
        if k >= bytes.len() || bytes[k] != vq {
            return None;
        }
        let inner = &input[val_pos + 1..k];
        if is_benign_kv_value(inner, true) {
            return None;
        }
        out.push_str(&input[i..=val_pos]);
        out.push_str(REDACTED);
        out.push(vq as char);
        return Some(k + 1);
    }
    if input[val_pos..].starts_with(REDACTED) || input[val_pos..].starts_with(REDACTED_PEM) {
        let len = if input[val_pos..].starts_with(REDACTED_PEM) {
            REDACTED_PEM.len()
        } else {
            REDACTED.len()
        };
        let end = val_pos + len;
        out.push_str(&input[i..end]);
        return Some(end);
    }
    let mut k = val_pos;
    while k < bytes.len() {
        let b = bytes[k];
        if b.is_ascii_whitespace() || matches!(b, b',' | b';' | b')' | b']' | b'}' | b'"' | b'\'')
        {
            break;
        }
        k += 1;
    }
    let val = &input[val_pos..k];
    if is_benign_kv_value(val, false) {
        return None;
    }
    out.push_str(&input[i..val_pos]);
    out.push_str(REDACTED);
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::{redact_json_with_extra_keys, REDACTED};
    use serde_json::json;

    #[test]
    fn redact_json_with_extra_keys_normalizes_both_sides_and_preserves_empty_and_null() {
        let input = json!({
            "set_cookie": "sid=abc",
            "SETCOOKIE": 42,
            "x-csrf-token": true,
            "SessionId": "   ",
            "session-id": null,
            "empty_str": "",
            "nested": {
                "Set-Cookie": ["keep-plain", { "X_CSRF_TOKEN": "tok-123" }]
            },
            "---": "not-matched-by-empty-norm",
            "public": "visible",
        });
        let out = redact_json_with_extra_keys(
            &input,
            &["Set-Cookie", "X-CSRF-Token", "session_id", "empty_str", "___"],
        );
        assert_eq!(
            out,
            json!({
                "set_cookie": REDACTED,
                "SETCOOKIE": REDACTED,
                "x-csrf-token": REDACTED,
                "SessionId": "   ",
                "session-id": null,
                "empty_str": "",
                "nested": {
                    "Set-Cookie": ["keep-plain", { "X_CSRF_TOKEN": REDACTED }]
                },
                "---": "not-matched-by-empty-norm",
                "public": "visible",
            })
        );
    }
}
