//! Pure zero-I/O `PathGuard` and `SpillSink` contracts, lexical credential checks, and UTF-8
//! spill-boundary helpers.

use crate::RefFut;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};

const SAFE_ENV_NAMES: &[&str] = &[
    ".env.example",
    ".env.template",
    ".env.sample",
    ".env.dist",
    ".env.schema",
];
const SENSITIVE_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg"];
const SENSITIVE_FILES: &[&str] = &[
    ".netrc",
    "_netrc",
    ".git-credentials",
    ".git_credentials",
    ".npmrc",
    ".pypirc",
    ".dockercfg",
    "tokens.json",
    "auth.json",
    "credentials.json",
    "secrets.json",
    "service_account.json",
    "service-account.json",
    "application_default_credentials.json",
    "client_secret.json",
    "credentials.toml",
    "secrets.toml",
    "credentials.yml",
    "credentials.yaml",
    "secrets.yml",
    "secrets.yaml",
];
const SENSITIVE_EXTS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "keystore", "kdbx", "ppk"];
const SSH_KEY_PREFIXES: &[&str] = &["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa", "id_xmss"];

/// Pure lexical `.` / `..` path folding (no filesystem I/O).
pub fn fold_lex_path_pure(path: &Path) -> PathBuf {
    let mut cur = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if cur
                    .components()
                    .next_back()
                    .is_some_and(|x| matches!(x, Component::Normal(_)))
                {
                    cur.pop();
                } else {
                    cur.push(c);
                }
            }
            _ => cur.push(c),
        }
    }
    cur
}

pub fn is_sensitive_filename(lc: &str) -> Option<String> {
    if lc == ".env" || (lc.starts_with(".env.") && !SAFE_ENV_NAMES.contains(&lc)) {
        return Some(format!("sensitive env file '{lc}'"));
    }
    if SENSITIVE_FILES.contains(&lc) || (lc.starts_with("client_secret_") && lc.ends_with(".json"))
    {
        return Some(format!("sensitive credential file '{lc}'"));
    }
    if SSH_KEY_PREFIXES.iter().any(|p| {
        lc == *p
            || (lc.starts_with(p)
                && lc.as_bytes().get(p.len()) == Some(&b'.')
                && !lc.ends_with(".pub"))
    }) {
        return Some(format!("sensitive SSH private key '{lc}'"));
    }
    if Path::new(lc)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| SENSITIVE_EXTS.contains(&e))
    {
        return Some(format!("sensitive key/certificate file '{lc}'"));
    }
    None
}

pub fn sensitive_reason(path: &Path) -> Option<String> {
    let folded = fold_lex_path_pure(path);
    for candidate in [path, folded.as_path()] {
        let comps: Vec<String> = candidate
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
                _ => None,
            })
            .collect();
        for c in &comps {
            if SENSITIVE_DIRS.contains(&c.as_str()) {
                return Some(format!("sensitive directory '{c}'"));
            }
            if let Some(reason) = is_sensitive_filename(c) {
                return Some(reason);
            }
        }
        if comps.windows(2).any(|w| w[0] == ".config" && w[1] == "gcloud") {
            return Some("sensitive gcloud config directory".into());
        }
        if comps.windows(2).any(|w| w[0] == ".docker" && w[1] == "config.json") {
            return Some("sensitive docker config".into());
        }
        if comps.windows(2).any(|w| w[0] == ".kube" && w[1] == "config") {
            return Some("sensitive kube config".into());
        }
    }
    None
}

pub fn strip_home_prefix_pure(raw: &str) -> &str {
    let t = raw.trim();
    for pfx in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = t.strip_prefix(pfx) {
            return rest;
        }
    }
    if matches!(t, "~" | "$HOME" | "${HOME}") {
        return "";
    }
    t
}

pub fn check_sensitive_glob_pattern(pattern: &str, tool: &str) -> Result<(), String> {
    let norm = pattern.trim().replace('\\', "/").to_ascii_lowercase();
    if norm.contains(".config/gcloud")
        || norm.contains(".docker/config.json")
        || norm.contains(".kube/config")
    {
        return Err(format!(
            "Security policy blocked {tool} pattern '{pattern}' targeting sensitive config"
        ));
    }
    for seg in norm.split('/') {
        let s = seg.trim_matches(['*', '?']);
        if s.is_empty() {
            continue;
        }
        if SENSITIVE_DIRS.contains(&s)
            || is_sensitive_filename(s).is_some()
            || SENSITIVE_EXTS.iter().any(|ext| s == format!(".{ext}"))
        {
            return Err(format!(
                "Security policy blocked {tool} pattern '{pattern}' targeting sensitive credential '{s}'"
            ));
        }
        if (s == ".env." || s.starts_with(".env"))
            && !SAFE_ENV_NAMES.contains(&s)
            && !s.ends_with(".example")
            && !s.ends_with(".template")
        {
            return Err(format!(
                "Security policy blocked {tool} pattern '{pattern}' targeting sensitive .env files"
            ));
        }
        if SSH_KEY_PREFIXES.iter().any(|k| s.contains(k)) && !s.ends_with(".pub") {
            return Err(format!(
                "Security policy blocked {tool} pattern '{pattern}' targeting sensitive SSH keys"
            ));
        }
    }
    Ok(())
}

/// Pure path-jail & credential-denylist trait injected by `imp/src/runtime/` or package hosts.
pub trait PathGuard: Send + Sync {
    fn check_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String>;

    fn check_jailed_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String>;

    fn is_sensitive_entry(&self, path: &Path) -> bool {
        sensitive_reason(path).is_some()
    }
}

/// Zero-I/O lexical [`PathGuard`] implementation suitable for unit tests and pure validation.
#[derive(Debug, Clone, Copy, Default)]
pub struct LexicalPathGuard;

impl PathGuard for LexicalPathGuard {
    fn check_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        let stripped = strip_home_prefix_pure(raw);
        for cand in [Path::new(raw), Path::new(stripped), resolved] {
            if let Some(reason) = sensitive_reason(cand) {
                return Err(format!("Security policy blocked access to '{raw}': {reason}"));
            }
        }
        if let Some(r) = root {
            let joined = if Path::new(stripped).is_absolute() {
                PathBuf::from(stripped)
            } else {
                r.join(stripped)
            };
            if let Some(reason) = sensitive_reason(&joined) {
                return Err(format!("Security policy blocked access to '{raw}': {reason}"));
            }
        }
        Ok(())
    }

    fn check_jailed_credential_path(
        &self,
        raw: &str,
        resolved: &Path,
        root: Option<&Path>,
    ) -> Result<(), String> {
        self.check_credential_path(raw, resolved, root)?;
        if let Some(r) = root {
            let lex = fold_lex_path_pure(resolved);
            let lr = fold_lex_path_pure(r);
            if !lex.starts_with(&lr) {
                return Err(format!(
                    "Security policy blocked access to '{raw}': path '{}' escapes root '{}'",
                    lex.display(),
                    lr.display()
                ));
            }
        }
        Ok(())
    }
}

/// Pure policy configuration for oversized tool-output spilling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SpillPolicy {
    pub max_inline_bytes: usize,
    pub max_age_secs: u64,
    pub max_files: usize,
    pub file_prefix: String,
}

impl Default for SpillPolicy {
    fn default() -> Self {
        Self {
            max_inline_bytes: 32 * 1024,
            max_age_secs: 24 * 3600,
            max_files: 256,
            file_prefix: "tool-output".to_string(),
        }
    }
}

/// Opaque reference to an offloaded tool output returned by [`SpillSink`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpillRef {
    pub locator: String,
    pub bytes: usize,
}

/// Zero-I/O trait for offloading oversized tool output bytes (`imp/src/runtime/` provides disk impl).
pub trait SpillSink: Send + Sync {
    fn spill<'a>(
        &'a self,
        label: &'a str,
        bytes: &'a [u8],
    ) -> RefFut<'a, Result<SpillRef, String>>;

    fn prune<'a>(&'a self) -> RefFut<'a, Result<usize, String>>;
}

pub fn floor_char_boundary(s: &str, max: usize) -> usize {
    let mut b = max.min(s.len());
    while b > 0 && !s.is_char_boundary(b) {
        b -= 1;
    }
    b
}

pub fn ceil_char_boundary(s: &str, min: usize) -> usize {
    let mut b = min.min(s.len());
    while b < s.len() && !s.is_char_boundary(b) {
        b += 1;
    }
    b
}

pub fn line_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            out.push((start, i + 1));
            start = i + 1;
        }
    }
    if start < text.len() {
        out.push((start, text.len()));
    }
    out
}

/// Splits a shell command line into top-level command clauses (`;`, `|`, `&`, `\n`, parens/braces)
/// and nested command-substitution payloads (`$(...)` and backticks), respecting single/double
/// quotes and backslash escapes.
pub fn extract_shell_clauses(cmd: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut clauses, mut nested, b) = (Vec::new(), Vec::new(), cmd.as_bytes());
    let (mut q, mut start, mut i) = (0u8, 0usize, 0usize);
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' {
            i = (i + 2).min(b.len());
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            i += 1;
            continue;
        }
        if q != b'\'' && c == b'$' && b.get(i + 1) == Some(&b'(') {
            let sub_start = i + 2;
            let (mut depth, mut sq, mut j) = (1usize, 0u8, sub_start);
            while j < b.len() && depth > 0 {
                if sq != b'\'' && b[j] == b'\\' {
                    j = (j + 2).min(b.len());
                    continue;
                }
                if matches!(b[j], b'\'' | b'"') && (sq == 0 || sq == b[j]) {
                    sq ^= b[j];
                } else if sq == 0 {
                    if b[j] == b'(' {
                        depth += 1;
                    } else if b[j] == b')' {
                        depth -= 1;
                        if depth == 0 {
                            nested.push(cmd[sub_start..j].trim());
                            break;
                        }
                    }
                }
                j += 1;
            }
            i = if depth == 0 { j + 1 } else { sub_start };
            continue;
        }
        if q != b'\'' && c == b'`' {
            let sub_start = i + 1;
            let mut j = sub_start;
            while j < b.len() {
                if b[j] == b'\\' {
                    j = (j + 2).min(b.len());
                    continue;
                }
                if b[j] == b'`' {
                    nested.push(cmd[sub_start..j].trim());
                    break;
                }
                j += 1;
            }
            i = if j < b.len() { j + 1 } else { sub_start };
            continue;
        }
        if q != b'\'' && c == b'$' && b.get(i + 1) == Some(&b'{') {
            let mut j = i + 2;
            while j < b.len() && b[j] != b'}' {
                j += 1;
            }
            i = if j < b.len() { j + 1 } else { i + 2 };
            continue;
        }
        if q == 0 && matches!(c, b';' | b'|' | b'&' | b'\n' | b'(' | b')' | b'{' | b'}') {
            let s = cmd[start..i].trim();
            if !s.is_empty() {
                clauses.push(s);
            }
            if matches!(c, b'|' | b'&') && b.get(i + 1) == Some(&c) {
                i += 1;
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        clauses.push(tail);
    }
    (clauses, nested)
}

/// Strips shell single/double quotes and backslash escapes outside single quotes from `w`.
pub fn unquote_word(w: &str) -> String {
    let mut out = String::with_capacity(w.len());
    let (b, mut q, mut i) = (w.as_bytes(), 0u8, 0usize);
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' && i + 1 < b.len() {
            out.push(b[i + 1] as char);
            i += 2;
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            i += 1;
            continue;
        }
        out.push(c as char);
        i += 1;
    }
    out
}

/// Splits a single shell command clause on unquoted ASCII whitespace, preserving quotes and
/// backslash escapes for downstream [`unquote_word`].
pub fn tokenize_clause(clause: &str) -> Vec<String> {
    let (mut toks, mut cur, mut q, mut i, b) =
        (Vec::new(), String::new(), 0u8, 0usize, clause.as_bytes());
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' && i + 1 < b.len() {
            cur.push(c as char);
            cur.push(b[i + 1] as char);
            i += 2;
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            cur.push(c as char);
            i += 1;
            continue;
        }
        if q == 0 && c.is_ascii_whitespace() {
            if !cur.is_empty() {
                toks.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c as char);
        }
        i += 1;
    }
    if !cur.is_empty() {
        toks.push(cur);
    }
    toks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexical_path_guard_blocks_credentials_and_jail_escapes() {
        let g = LexicalPathGuard;
        assert!(g.check_credential_path(".env", Path::new("/ws/.env"), Some(Path::new("/ws"))).is_err());
        assert!(g
            .check_credential_path(".env.example", Path::new("/ws/.env.example"), Some(Path::new("/ws")))
            .is_ok());
        assert!(g
            .check_jailed_credential_path("../etc/passwd", Path::new("/ws/../etc/passwd"), Some(Path::new("/ws")))
            .is_err());
        assert!(check_sensitive_glob_pattern("**/.ssh/*", "glob").is_err());
    }

    #[test]
    fn utf8_char_boundaries_and_line_spans_preserve_multibyte_chars() {
        let s = "a🦀\nb";
        assert_eq!(floor_char_boundary(s, 2), 1);
        assert_eq!(ceil_char_boundary(s, 2), 5);
        assert_eq!(line_spans(s), vec![(0, 6), (6, 7)]);
    }
}
