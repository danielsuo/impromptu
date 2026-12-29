//! Zero-dependency pure-Rust secret redaction for strings and `serde_json::Value`.

use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::{OnceLock, RwLock};

pub const REDACTED: &str = "[REDACTED]";
pub const REDACTED_PEM: &str = "[REDACTED_PRIVATE_KEY]";
/// Minimum byte length for runtime exact-literal secret scrubbing so short incidental strings
/// cannot corrupt routine log/JSON output.
pub const MIN_LITERAL_SECRET_LEN: usize = 8;

/// Heap-backed UTF-8 secret buffer that overwrites its bytes on drop and never formats plaintext.
pub struct ZeroizingSecret(Box<[u8]>);

impl ZeroizingSecret {
    pub fn new(raw: impl AsRef<str>) -> Self { Self(raw.as_ref().as_bytes().to_vec().into_boxed_slice()) }
    pub fn as_str(&self) -> &str { std::str::from_utf8(&self.0).unwrap_or("") }
    pub fn len(&self) -> usize { self.0.len() }
    pub fn is_empty(&self) -> bool { self.0.is_empty() }
}

impl Clone for ZeroizingSecret {
    fn clone(&self) -> Self { Self::new(self.as_str()) }
}

impl fmt::Debug for ZeroizingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(REDACTED) }
}

impl Drop for ZeroizingSecret {
    fn drop(&mut self) {
        zero_bytes(&mut self.0);
    }
}

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *std::hint::black_box(b) = std::hint::black_box(0);
    }
    compiler_fence(Ordering::SeqCst);
}

fn literal_registry() -> &'static RwLock<BTreeMap<String, ZeroizingSecret>> {
    static REG: OnceLock<RwLock<BTreeMap<String, ZeroizingSecret>>> = OnceLock::new();
    REG.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Registers an active secret (`len >= 8`) under `slot` for exact-literal runtime redaction.
/// Replacing an existing `slot` drops and zeroizes its prior value.
pub fn register_secret_literal(slot: &str, secret: &str) -> bool {
    let key = slot.trim();
    if key.is_empty() || secret.len() < MIN_LITERAL_SECRET_LEN {
        return false;
    }
    literal_registry().write().unwrap_or_else(|e| e.into_inner()).insert(key.to_string(), ZeroizingSecret::new(secret));
    true
}

/// Removes and zeroizes the secret literal under `slot`, returning `true` if present.
pub fn unregister_secret_literal(slot: &str) -> bool {
    literal_registry().write().unwrap_or_else(|e| e.into_inner()).remove(slot.trim()).is_some()
}

/// Removes and zeroizes all secret literals whose slot begins with `prefix`.
pub fn unregister_secret_literals_with_prefix(prefix: &str) -> usize {
    if prefix.is_empty() { return 0; }
    let mut reg = literal_registry().write().unwrap_or_else(|e| e.into_inner());
    let before = reg.len();
    reg.retain(|k, _| !k.starts_with(prefix));
    before.saturating_sub(reg.len())
}

/// Clears and zeroizes every registered runtime secret literal.
pub fn clear_secret_literals() {
    literal_registry().write().unwrap_or_else(|e| e.into_inner()).clear();
}

pub fn registered_secret_literal_count() -> usize {
    literal_registry().read().unwrap_or_else(|e| e.into_inner()).len()
}

fn percent_encode_secret(raw: &str) -> Option<ZeroizingSecret> {
    let unreserved = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
    if raw.bytes().all(unreserved) { return None; }
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut buf = String::with_capacity(raw.len() + 8);
    for b in raw.bytes() {
        if unreserved(b) {
            buf.push(b as char);
        } else {
            buf.extend(['%', HEX[(b >> 4) as usize] as char, HEX[(b & 0x0f) as usize] as char]);
        }
    }
    let out = ZeroizingSecret::new(&buf);
    let mut bytes = buf.into_bytes();
    zero_bytes(&mut bytes);
    Some(out)
}

/// Scrubs exact occurrences (and URL percent-encoded occurrences) of `literals` (`len >= 8`),
/// ordered longest-first so overlapping secrets never leave a trailing suffix exposed.
pub fn redact_exact_literals(input: &str, literals: &[&str]) -> String {
    if input.is_empty() || literals.is_empty() {
        return input.to_string();
    }
    let mut order: Vec<&str> =
        literals.iter().copied().filter(|s| s.len() >= MIN_LITERAL_SECRET_LEN).collect();
    if order.is_empty() {
        return input.to_string();
    }
    order.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    order.dedup();
    let mut cur = input.to_string();
    for lit in order {
        if cur.contains(lit) {
            cur = cur.replace(lit, REDACTED);
        }
        if let Some(enc) = percent_encode_secret(lit) {
            let es = enc.as_str();
            if cur.contains(es) {
                cur = cur.replace(es, REDACTED);
            }
        }
    }
    cur
}

fn scrub_registered_literals(input: &str) -> Option<String> {
    let reg = literal_registry().read().unwrap_or_else(|e| e.into_inner());
    if reg.is_empty() {
        return None;
    }
    let refs: Vec<&str> = reg.values().map(ZeroizingSecret::as_str).collect();
    if !refs.iter().any(|lit| {
        input.contains(lit)
            || (input.contains('%')
                && percent_encode_secret(lit).is_some_and(|e| input.contains(e.as_str())))
    }) {
        return None;
    }
    Some(redact_exact_literals(input, &refs))
}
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
    let literal_scrubbed = scrub_registered_literals(input);
    let src = literal_scrubbed.as_deref().unwrap_or(input);
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii() {
            if let Some(next) = try_redact_at(src, bytes, i, &mut out) {
                i = next;
                continue;
            }
        }
        let ch = src[i..].chars().next().expect("valid utf8 boundary");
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

pub fn normalize_sensitive_key_name(key: &str) -> String {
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

// ── Sensitive env classification & scoped zeroizing secret bindings ──────────────────────────────

const SENSITIVE_ENV_EXACT: &[&str] = &["API_KEY", "TOKEN", "SECRET", "PASSWORD", "AUTHORIZATION"];
const SENSITIVE_ENV_SUFFIXES: &[&str] = &[
    "_KEY",
    "_APIKEY",
    "_TOKEN",
    "_TOKENS",
    "_SECRET",
    "_SECRETS",
    "_PASSWORD",
    "_PASS",
    "_PASSWD",
    "_AUTH",
    "_BEARER",
];
const SENSITIVE_ENV_PREFIXES: &[&str] = &["OPENAI_", "ANTHROPIC_", "GEMINI_", "AWS_", "CREDENTIAL"];
const NON_PASSTHROUGH_ENV_EXACT: &[&str] = &["IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN"];

const FORBIDDEN_SECRET_INJECT_EXACT: &[&str] = &[
    "PATH", "HOME", "USER", "SHELL", "IFS", "ENV", "BASH_ENV", "ZDOTDIR", "CDPATH",
    "PYTHONPATH", "PYTHONSTARTUP", "NODE_OPTIONS", "PERL5OPT", "RUBYOPT", "RUSTFLAGS",
    "RUSTC_WRAPPER", "IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN", "IMP_DIE_WITH_PARENT",
    "IMP_PLUGIN_NAME", "IMP_PLUGIN_ROOT", "IMP_AGENT_ID",
];

/// Returns `true` when `name` matches canonical secret/env syntax `^[A-Z][A-Z0-9_]{1,63}$`.
pub fn is_valid_secret_env_name(name: &str) -> bool {
    let b = name.as_bytes();
    (2..=64).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b[1..].iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

/// Returns `true` when injecting a plugin secret into `name` could hijack process loading or host
/// auth/identity.
pub fn is_forbidden_secret_env_name(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    FORBIDDEN_SECRET_INJECT_EXACT.contains(&u.as_str())
        || u.starts_with("LD_")
        || u.starts_with("DYLD_")
        || u.starts_with("BASH_FUNC_")
        || u.starts_with("IMP_SECRET_")
        || u.starts_with("IMP_VAULT_")
}

/// Scoped, zeroize-on-drop secret environment binding applied to a child process strictly after
/// scrubbing sensitive inherited environment variables. Never formats its plaintext value in
/// `Debug`.
#[derive(Clone)]
pub struct ScopedSecretEnv {
    slot: String,
    env_var: String,
    value: ZeroizingSecret,
}

impl ScopedSecretEnv {
    pub fn new(
        slot: impl Into<String>,
        env_var: impl Into<String>,
        value: impl AsRef<str>,
    ) -> Result<Self, String> {
        let (slot, env_var, val) = (slot.into(), env_var.into(), value.as_ref());
        if slot.trim().is_empty() {
            return Err("scoped secret slot must not be empty".into());
        }
        if !is_valid_secret_env_name(&env_var) || is_forbidden_secret_env_name(&env_var) {
            return Err(format!("invalid or forbidden secret env var name '{env_var}'"));
        }
        if val.is_empty() || val.contains('\0') {
            return Err(format!("invalid secret value for '{env_var}'"));
        }
        Ok(Self { slot, env_var, value: ZeroizingSecret::new(val) })
    }

    pub fn slot(&self) -> &str { &self.slot }
    pub fn env_var(&self) -> &str { &self.env_var }
    /// Exposes the secret for in-process auth/key-fp8 or child env (auto-registered in `redact`).
    pub fn expose_secret(&self) -> &str {
        register_secret_literal(&self.slot, self.value.as_str().trim());
        self.value.as_str()
    }
}

impl fmt::Debug for ScopedSecretEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScopedSecretEnv")
            .field("slot", &self.slot)
            .field("env_var", &self.env_var)
            .field("value", &REDACTED)
            .finish()
    }
}

pub(crate) fn apply_scoped_secrets(
    declared_env_vars: &[&str],
    secrets: &[ScopedSecretEnv],
    mut set_env: impl FnMut(&str, &str),
) -> Result<usize, String> {
    for e in secrets {
        if !is_valid_secret_env_name(&e.env_var) || is_forbidden_secret_env_name(&e.env_var) {
            return Err(format!("forbidden secret env var '{}'", e.env_var));
        }
        if !declared_env_vars.contains(&e.env_var.as_str()) {
            return Err(format!("refusing to inject undeclared secret env var '{}'", e.env_var));
        }
    }
    for e in secrets {
        set_env(&e.env_var, e.expose_secret());
    }
    Ok(secrets.len())
}

/// Returns `true` when an environment variable name matches sensitive credential/provider patterns.
pub fn is_sensitive_env_var(name: &str) -> bool {
    let u = name.trim().to_ascii_uppercase();
    !u.is_empty()
        && (SENSITIVE_ENV_EXACT.contains(&u.as_str())
            || SENSITIVE_ENV_SUFFIXES.iter().any(|s| u.ends_with(s))
            || SENSITIVE_ENV_PREFIXES.iter().any(|p| u.starts_with(p))
            || u.contains("_CREDENTIAL"))
}

fn env_wildcard_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_pi, mut star_ti) = (None::<usize>, 0usize);
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Returns `true` when `name` should be scrubbed from a spawned child's inherited environment,
/// honoring exact or `*`/`?` wildcard `passthrough` patterns except for non-passthrough host store
/// tokens.
pub fn should_scrub_env_var(name: &str, passthrough: &[String]) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if NON_PASSTHROUGH_ENV_EXACT.contains(&upper.as_str()) {
        return true;
    }
    let allowed = passthrough
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .any(|p| env_wildcard_match(p, name));
    is_sensitive_env_var(name) && !allowed
}
