//! Shell command security guards for `Shell`.

use crate::path_guard::{check_credential_path_cached, strip_home_prefix, CanonCache};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn push_quoted_substrings(s: &str, out: &mut Vec<String>) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if matches!(bytes[i], b'\'' | b'"') {
            let q = bytes[i];
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j] != q {
                if bytes[j] == b'\\' && q == b'"' && j + 1 < bytes.len() {
                    j += 2;
                } else {
                    j += 1;
                }
            }
            if j < bytes.len() {
                let inner = &s[start..j];
                if !inner.is_empty() {
                    out.push(inner.to_string());
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
}

pub(crate) fn collect_shell_path_candidates(cmd: &str) -> Vec<String> {
    let mut raw_tokens = Vec::new();
    let (mut cur, mut q, mut i, b) = (String::new(), 0u8, 0usize, cmd.as_bytes());
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' && i + 1 < b.len() {
            cur.push(b[i + 1] as char);
            i += 2;
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            i += 1;
            continue;
        }
        if q != b'\'' && c == b'$' && b.get(i + 1) == Some(&b'{') {
            let mut j = i + 2;
            while j < b.len() && b[j] != b'}' {
                cur.push(b[j] as char);
                j += 1;
            }
            if j < b.len() {
                cur.insert_str(cur.len() - (j - (i + 2)), "${");
                cur.push('}');
                i = j + 1;
            } else {
                cur.push('$');
                i += 1;
            }
            continue;
        }
        if q == 0
            && (c.is_ascii_whitespace()
                || matches!(
                    c,
                    b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')' | b'{' | b'}' | b'`'
                ))
        {
            if !cur.is_empty() {
                raw_tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c as char);
        }
        i += 1;
    }
    if !cur.is_empty() {
        raw_tokens.push(cur);
    }

    let mut cands = Vec::new();
    for tok in raw_tokens {
        push_quoted_substrings(&tok, &mut cands);
        for part in tok.split([' ', '\t', '\n', ';', '|', '&', '<', '>', '(', ')', ',', '`']) {
            let trimmed = part.trim().trim_matches(['\'', '"']);
            if trimmed.is_empty() {
                continue;
            }
            let stripped =
                trimmed.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '<' | '>'));
            if !stripped.is_empty() {
                cands.push(stripped.to_string());
                if let Some((_, rhs)) = stripped.split_once('=') {
                    let r = rhs.trim_matches(['\'', '"']);
                    if !r.is_empty() {
                        cands.push(r.to_string());
                    }
                }
            }
        }
    }
    cands
}

/// Checks sensitive credential-path candidates referenced in a shell command.
pub(crate) fn check_shell_credential_paths(cmd: &str, root: Option<&Path>) -> Result<(), String> {
    let mut seen = HashSet::new();
    let mut cache = CanonCache::default();
    for cand in collect_shell_path_candidates(cmd) {
        if cand == "-" || cand == "--" || !seen.insert(cand.clone()) {
            continue;
        }
        let (_, expanded) = strip_home_prefix(&cand);
        let base = expanded.unwrap_or_else(|| PathBuf::from(&cand));
        let resolved = match root {
            Some(r) if !base.is_absolute() => r.join(&base),
            _ => base,
        };
        check_credential_path_cached(&cand, &resolved, root, &mut cache)?;
    }
    Ok(())
}
