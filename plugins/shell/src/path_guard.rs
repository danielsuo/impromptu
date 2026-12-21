//! Credential path denylist and path-jail security guards shared across filesystem and shell tools.

use impromptu_core::config::fold_lex_path;
use std::collections::HashMap;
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

#[cfg(unix)]
pub fn current_uid() -> u32 {
    std::fs::metadata("/proc/self")
        .map(|m| {
            use std::os::unix::fs::MetadataExt;
            m.uid()
        })
        .unwrap_or(0)
}

#[cfg(not(unix))]
pub fn current_uid() -> u32 {
    0
}

fn is_sensitive_filename(lc: &str) -> Option<String> {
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

fn sensitive_reason(path: &Path) -> Option<String> {
    let folded = fold_lex_path(path, None).unwrap_or_else(|_| path.to_path_buf());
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

pub fn strip_home_prefix(raw: &str) -> (&str, Option<PathBuf>) {
    let t = raw.trim();
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from);
    for pfx in ["~/", "$HOME/", "${HOME}/"] {
        if let Some(rest) = t.strip_prefix(pfx) {
            return (rest, home.map(|h| h.join(rest)));
        }
    }
    if matches!(t, "~" | "$HOME" | "${HOME}") {
        return ("", home);
    }
    (t, None)
}

/// Per-check memoization of `std::fs::canonicalize` and `current_dir` so multi-token commands do
/// not repeatedly canonicalize the same missing paths or workspace root ancestors over FUSE.
#[derive(Default)]
pub(crate) struct CanonCache {
    cwd: Option<Option<PathBuf>>,
    entries: HashMap<PathBuf, Option<PathBuf>>,
}

impl CanonCache {
    fn canonicalize(&mut self, path: &Path) -> Option<PathBuf> {
        if let Some(hit) = self.entries.get(path) {
            return hit.clone();
        }
        let res = std::fs::canonicalize(path).ok();
        self.entries.insert(path.to_path_buf(), res.clone());
        res
    }

    fn best_effort(&mut self, path: &Path) -> PathBuf {
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else if let Some(cwd) = self
            .cwd
            .get_or_insert_with(|| std::env::current_dir().ok())
            .as_deref()
        {
            cwd.join(path)
        } else {
            path.to_path_buf()
        };
        let lex = fold_lex_path(&abs, None).unwrap_or(abs);
        if let Some(canon) = self.canonicalize(&lex) {
            return canon;
        }
        lex.ancestors()
            .skip(1)
            .find_map(|anc| {
                let base = self.canonicalize(anc)?;
                let tail = lex.strip_prefix(anc).ok()?;
                Some(base.join(tail))
            })
            .unwrap_or(lex)
    }
}

fn deny_path(raw: &str, reason: &str) -> String {
    format!("Security policy blocked access to '{raw}': {reason}")
}

pub(crate) fn check_credential_path_cached(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
    cache: &mut CanonCache,
) -> Result<(), String> {
    let (stripped, expanded) = strip_home_prefix(raw);
    for cand in [Some(Path::new(raw)), Some(Path::new(stripped)), expanded.as_deref(), Some(resolved)]
        .into_iter()
        .flatten()
    {
        if let Some(reason) = sensitive_reason(cand) {
            return Err(deny_path(raw, &reason));
        }
    }
    let canon_resolved = cache.best_effort(resolved);
    if let Some(reason) = sensitive_reason(&canon_resolved) {
        return Err(deny_path(raw, &reason));
    }
    if let Some(ref exp) = expanded {
        if exp.as_path() != resolved {
            if let Some(reason) = sensitive_reason(&cache.best_effort(exp)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    if let Some(r) = root {
        let joined = if Path::new(stripped).is_absolute() {
            PathBuf::from(stripped)
        } else {
            r.join(stripped)
        };
        if joined.as_path() != resolved && expanded.as_deref() != Some(joined.as_path()) {
            if let Some(reason) = sensitive_reason(&cache.best_effort(&joined)) {
                return Err(deny_path(raw, &reason));
            }
        }
    }
    Ok(())
}

pub fn check_credential_path(raw: &str, resolved: &Path, root: Option<&Path>) -> Result<(), String> {
    check_credential_path_cached(raw, resolved, root, &mut CanonCache::default())
}

pub fn check_jailed_credential_path(
    raw: &str,
    resolved: &Path,
    root: Option<&Path>,
) -> Result<(), String> {
    let mut cache = CanonCache::default();
    check_credential_path_cached(raw, resolved, root, &mut cache)?;
    if let Some(r) = root {
        let canon = cache.best_effort(resolved);
        let cr = cache.best_effort(r);
        if !canon.starts_with(&cr) {
            return Err(deny_path(
                raw,
                &format!("symlink target '{}' escapes root '{}'", canon.display(), cr.display()),
            ));
        }
    }
    Ok(())
}

pub fn is_sensitive_entry(path: &Path) -> bool {
    sensitive_reason(path).is_some()
        || std::fs::symlink_metadata(path).is_ok_and(|m| {
            m.file_type().is_symlink()
                && std::fs::canonicalize(path).is_ok_and(|c| sensitive_reason(&c).is_some())
        })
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
