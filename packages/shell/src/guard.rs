//! Shell command security guards for `Shell`.

use crate::path_guard::{check_credential_path_cached, strip_home_prefix, CanonCache};
use crate::policy::{
    decode_ansi_c_body, scan_quoted_body, step_bash_quote, strip_line_continuations, Quote,
    QuoteStep,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

fn push_quoted_substrings(s: &str, out: &mut Vec<String>) {
    let mut i = 0usize;
    while i < s.len() {
        let mut quote: Option<Quote> = None;
        let Some(step) = step_bash_quote(s, i, &mut quote) else {
            break;
        };
        if let QuoteStep::Opened { quote: mode, next } = step {
            let (body, after, closed) = scan_quoted_body(s, next, mode);
            if closed {
                let inner = if mode == Quote::AnsiSingle {
                    decode_ansi_c_body(body)
                } else {
                    body.to_string()
                };
                if !inner.is_empty() {
                    if let Some(dir) = extract_attached_env_chdir(inner.trim()) {
                        out.push(dir.to_string());
                    }
                    out.push(inner);
                }
                i = after;
                continue;
            }
        }
        i = step.next();
    }
}

/// Extracts an attached `env` `-C<dir>` / `-[i0v]*C<dir>` path argument (e.g. `-C/outside`,
/// `-iC/outside`, `-C..`, `-Cescape`) so path-containment and credential guards inspect the target
/// directory rather than treating `-C/outside` as a relative filename inside `cwd`.
fn extract_attached_env_chdir(token: &str) -> Option<&str> {
    let rest = token.strip_prefix('-')?;
    if rest.starts_with('-') {
        return None;
    }
    let after_flags = rest.trim_start_matches(['i', '0', 'v']);
    let path = after_flags.strip_prefix('C')?.trim_matches(['\'', '"']);
    (!path.is_empty()).then_some(path)
}

pub(crate) fn collect_shell_path_candidates(cmd: &str) -> Vec<String> {
    let normalized = strip_line_continuations(cmd);
    let cmd = normalized.as_ref();
    let mut raw_tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<Quote> = None;
    let mut i = 0usize;
    let bytes = cmd.as_bytes();
    while i < cmd.len() {
        let prev_quote = quote;
        let Some(step) = step_bash_quote(cmd, i, &mut quote) else {
            break;
        };
        match step {
            QuoteStep::Opened {
                quote: Quote::AnsiSingle,
                next,
            } => {
                let (body, after, _) = scan_quoted_body(cmd, next, Quote::AnsiSingle);
                cur.push_str(&decode_ansi_c_body(body));
                quote = None;
                i = after;
            }
            QuoteStep::Opened { next, .. } | QuoteStep::Closed { next } => {
                i = next;
            }
            QuoteStep::Escaped { escaped, next } => {
                if let Some(ch) = escaped {
                    if ch != '\n' {
                        if prev_quote == Some(Quote::Double)
                            && !matches!(ch, '$' | '`' | '"' | '\\')
                        {
                            cur.push('\\');
                        }
                        cur.push(ch);
                    }
                }
                i = next;
            }
            QuoteStep::DollarDollar { next } => {
                cur.push_str("$$");
                i = next;
            }
            QuoteStep::Char { ch, next } => {
                if prev_quote != Some(Quote::Single)
                    && ch == '$'
                    && bytes.get(i + 1) == Some(&b'{')
                {
                    if let Some(rel) = cmd[i + 2..].find('}') {
                        let end = i + 2 + rel + 1;
                        cur.push_str(&cmd[i..end]);
                        i = end;
                    } else {
                        cur.push('$');
                        i = next;
                    }
                    continue;
                }
                if prev_quote.is_none()
                    && (ch.is_ascii_whitespace()
                        || matches!(
                            ch,
                            ';' | '|' | '&' | '<' | '>' | '(' | ')' | '{' | '}' | '`'
                        ))
                {
                    if !cur.is_empty() {
                        raw_tokens.push(std::mem::take(&mut cur));
                    }
                } else {
                    cur.push(ch);
                }
                i = next;
            }
        }
    }
    if !cur.is_empty() {
        raw_tokens.push(cur);
    }

    let mut cands = Vec::new();
    for tok in raw_tokens {
        push_quoted_substrings(&tok, &mut cands);
        if let Some(dir) = extract_attached_env_chdir(tok.trim()) {
            cands.push(dir.to_string());
        }
        for part in tok.split([' ', '\t', '\n', ';', '|', '&', '<', '>', '(', ')', ',', '`']) {
            let trimmed = part.trim().trim_matches(['\'', '"']);
            if trimmed.is_empty() {
                continue;
            }
            let stripped =
                trimmed.trim_start_matches(|c: char| c.is_ascii_digit() || matches!(c, '<' | '>'));
            if !stripped.is_empty() {
                cands.push(stripped.to_string());
                if let Some(dir) = extract_attached_env_chdir(stripped) {
                    cands.push(dir.to_string());
                }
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
