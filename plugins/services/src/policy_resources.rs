//! Resource `(action, target)` scoping, lexical path/shell/domain matching, and target
//! extraction for [`super::ToolPolicy`].

use impromptu_host::config::fold_lex_path;
use impromptu_host::config::guard::{extract_shell_clauses, tokenize_clause, unquote_word};
use impromptu_host::ToolCall;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResourceAction {
    Read,
    Write,
    Exec,
    Net,
}

impl ResourceAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Exec => "exec",
            Self::Net => "net",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResourceTarget {
    Path { pattern: String },
    CommandPrefix { prefix: String },
    Domain { pattern: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct ResourceScopeRule {
    pub action: ResourceAction,
    pub target: ResourceTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StructuredResourceScopeRule {
    action: ResourceAction,
    target: ResourceTarget,
    #[serde(default)]
    tool: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ResourceScopeRuleWire {
    Shorthand(String),
    Structured(StructuredResourceScopeRule),
}

impl<'de> Deserialize<'de> for ResourceScopeRule {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match ResourceScopeRuleWire::deserialize(deserializer)? {
            ResourceScopeRuleWire::Shorthand(s) => {
                Self::parse(&s).map_err(serde::de::Error::custom)
            }
            ResourceScopeRuleWire::Structured(st) => {
                let rule = Self { action: st.action, target: st.target, tool: st.tool };
                rule.validate().map_err(serde::de::Error::custom)?;
                Ok(rule)
            }
        }
    }
}

impl ResourceScopeRule {
    /// Parses shorthand forms:
    /// - `read_file:<path_pattern>`
    /// - `write_file:<path_pattern>`
    /// - `command:<prefix>`
    /// - `net:<domain_pattern>`
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (kind, rest) = trimmed.split_once(':').ok_or_else(|| {
            format!(
                "invalid resource scope '{trimmed}': expected '<read_file|write_file|command|net>:<target>'"
            )
        })?;
        let val = rest.trim();
        if val.is_empty() {
            return Err(format!("invalid resource scope '{trimmed}': target cannot be empty"));
        }
        let (action, target) = match kind.trim().to_ascii_lowercase().as_str() {
            "read_file" | "read" => (ResourceAction::Read, ResourceTarget::Path { pattern: val.into() }),
            "write_file" | "write" => {
                (ResourceAction::Write, ResourceTarget::Path { pattern: val.into() })
            }
            "command" | "exec" => {
                (ResourceAction::Exec, ResourceTarget::CommandPrefix { prefix: val.into() })
            }
            "net" | "domain" => (ResourceAction::Net, ResourceTarget::Domain { pattern: val.into() }),
            other => {
                return Err(format!(
                    "unknown resource scope action '{other}' (expected read_file|write_file|command|net)"
                ));
            }
        };
        let rule = Self { action, target, tool: None };
        rule.validate()?;
        Ok(rule)
    }

    pub fn validate(&self) -> Result<(), String> {
        match (&self.action, &self.target) {
            (ResourceAction::Read | ResourceAction::Write, ResourceTarget::Path { pattern }) => {
                if pattern.trim().is_empty() {
                    return Err("path resource target pattern cannot be empty".into());
                }
            }
            (ResourceAction::Exec, ResourceTarget::CommandPrefix { prefix }) => {
                if prefix.trim().is_empty() {
                    return Err("command prefix resource target cannot be empty".into());
                }
            }
            (ResourceAction::Net, ResourceTarget::Domain { pattern }) => {
                if pattern.trim().is_empty() {
                    return Err("domain resource target pattern cannot be empty".into());
                }
            }
            (act, tgt) => {
                return Err(format!(
                    "mismatched resource action '{}' and target {:?}",
                    act.as_str(),
                    tgt
                ));
            }
        }
        Ok(())
    }

    pub fn matches(&self, tool_name: &str, access: &ToolResourceAccess, allow_mode: bool) -> bool {
        if self.action != access.action {
            return false;
        }
        if let Some(t) = self.tool.as_deref() {
            if !impromptu_host::glob_match(t, tool_name) {
                return false;
            }
        }
        match &self.target {
            ResourceTarget::Path { pattern } => {
                path_matches_pattern(pattern, &access.raw_target, allow_mode)
            }
            ResourceTarget::CommandPrefix { prefix } => {
                if allow_mode {
                    check_cmd_clauses_against(&access.raw_target, &[prefix.as_str()], 8)
                } else {
                    command_any_clause_matches_prefix(&access.raw_target, prefix)
                }
            }
            ResourceTarget::Domain { pattern } => domain_matches(pattern, &access.raw_target),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResourceAccess {
    pub action: ResourceAction,
    pub raw_target: String,
}

/// Extracts `(action, raw_target)` from standard fs/shell/net [`ToolCall`] arguments.
pub fn extract_tool_resource_access(tc: &ToolCall) -> Option<ToolResourceAccess> {
    let args = &tc.args;
    let str_arg = |keys: &[&str]| -> Option<String> {
        keys.iter()
            .find_map(|k| args.get(*k).and_then(|v| v.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    match tc.name.as_str() {
        "read_file" => str_arg(&["file_path", "path"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Read, raw_target }),
        "glob" | "grep" => Some(ToolResourceAccess {
            action: ResourceAction::Read,
            raw_target: str_arg(&["path", "file_path"]).unwrap_or_else(|| ".".into()),
        }),
        "edit_file" | "write_file" => str_arg(&["file_path", "path"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Write, raw_target }),
        "run_shell_command" | "shell" | "bash" => str_arg(&["command", "cmd"])
            .map(|raw_target| ToolResourceAccess { action: ResourceAction::Exec, raw_target }),
        "fetch" | "http_get" | "http_request" | "web_fetch" => {
            str_arg(&["url", "host", "domain"])
                .map(|raw_target| ToolResourceAccess { action: ResourceAction::Net, raw_target })
        }
        _ => None,
    }
}

fn normalize_scope_path(raw: &str) -> Option<String> {
    let norm_slashes = raw.trim().replace('\\', "/");
    if norm_slashes.is_empty() {
        return None;
    }
    if norm_slashes.starts_with('/') {
        let folded = fold_lex_path(Path::new(&norm_slashes), None).ok()?;
        return Some(folded.to_string_lossy().replace('\\', "/"));
    }
    let sentinel = Path::new("/__scope_root__");
    let joined = sentinel.join(&norm_slashes);
    let folded = fold_lex_path(&joined, None).ok()?;
    if let Ok(rel) = folded.strip_prefix(sentinel) {
        let s = rel.to_string_lossy().replace('\\', "/");
        if s.is_empty() {
            Some(".".into())
        } else {
            Some(s)
        }
    } else {
        // Escaped relative root via `..` — fail closed.
        None
    }
}

fn path_matches_pattern(pattern: &str, raw_target: &str, allow_mode: bool) -> bool {
    let Some(target) = normalize_scope_path(raw_target) else {
        // Root-escaping / un-normalizable paths fail closed in both modes:
        // denied in deny_resources (!allow_mode), rejected in allow_resources (allow_mode).
        return !allow_mode;
    };
    let Some(pat) = normalize_scope_path(pattern) else {
        return false;
    };
    if let Some(base) = pat.strip_suffix("/**") {
        if base == "." || base.is_empty() {
            return !target.starts_with('/');
        }
        return target == base || target.starts_with(&format!("{base}/"));
    }
    if pat == "**" {
        return !target.starts_with('/');
    }
    impromptu_host::glob_match(&pat, &target)
}

fn is_env_assign_tok(tok: &str) -> bool {
    tok.split_once('=')
        .is_some_and(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

fn normalize_shell_tokens(raw: &str, strip_env_and_basename: bool) -> Vec<String> {
    let mut toks: Vec<String> = tokenize_clause(raw)
        .into_iter()
        .map(|t| unquote_word(&t))
        .filter(|t| !t.is_empty())
        .collect();
    if strip_env_and_basename && !toks.is_empty() {
        let mut idx = 0usize;
        while idx < toks.len() {
            if toks[idx] == "env" && idx + 1 < toks.len() {
                idx += 1;
                continue;
            }
            if is_env_assign_tok(&toks[idx]) {
                idx += 1;
                continue;
            }
            break;
        }
        if idx > 0 {
            toks.drain(..idx);
        }
        if let Some(first) = toks.first_mut() {
            if let Some(base) = first.rsplit('/').next().filter(|s| !s.is_empty()) {
                *first = base.to_string();
            }
        }
    }
    toks
}

fn clause_matches_prefix(clause: &str, prefix: &str, allow_mode: bool) -> bool {
    let strip = !allow_mode;
    let c_toks = normalize_shell_tokens(clause, strip);
    let p_toks = normalize_shell_tokens(prefix, strip);
    !c_toks.is_empty()
        && !p_toks.is_empty()
        && c_toks.len() >= p_toks.len()
        && c_toks[..p_toks.len()] == p_toks[..]
}

pub fn has_unquoted_redirection_or_unclosed_quote(cmd: &str) -> bool {
    let b = cmd.as_bytes();
    let (mut q, mut i) = (0u8, 0usize);
    while i < b.len() {
        let c = b[i];
        if q != b'\'' && c == b'\\' {
            if i + 1 >= b.len() {
                return true;
            }
            i += 2;
            continue;
        }
        if matches!(c, b'\'' | b'"') && (q == 0 || q == c) {
            q ^= c;
            i += 1;
            continue;
        }
        if q == 0 && matches!(c, b'>' | b'<') {
            return true;
        }
        i += 1;
    }
    q != 0
}

fn check_cmd_clauses_against(cmd: &str, prefixes: &[&str], depth: usize) -> bool {
    if depth == 0 || prefixes.is_empty() || has_unquoted_redirection_or_unclosed_quote(cmd) {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    if clauses.is_empty() {
        return false;
    }
    for sub in nested {
        if !check_cmd_clauses_against(sub, prefixes, depth - 1) {
            return false;
        }
    }
    clauses
        .into_iter()
        .all(|c| prefixes.iter().any(|p| clause_matches_prefix(c, p, true)))
}

pub fn any_rule_denies_access(
    rules: &[ResourceScopeRule],
    tool_name: &str,
    access: &ToolResourceAccess,
) -> bool {
    rules.iter().any(|r| r.matches(tool_name, access, false))
}

pub fn rules_allow_access(
    rules: &[ResourceScopeRule],
    tool_name: &str,
    access: &ToolResourceAccess,
) -> bool {
    let for_action: Vec<&ResourceScopeRule> =
        rules.iter().filter(|r| r.action == access.action).collect();
    if for_action.is_empty() {
        return true;
    }
    if access.action == ResourceAction::Exec {
        let prefixes: Vec<&str> = for_action
            .iter()
            .filter(|r| r.tool.as_deref().is_none_or(|t| impromptu_host::glob_match(t, tool_name)))
            .filter_map(|r| match &r.target {
                ResourceTarget::CommandPrefix { prefix } => Some(prefix.as_str()),
                _ => None,
            })
            .collect();
        return check_cmd_clauses_against(&access.raw_target, &prefixes, 8);
    }
    for_action.iter().any(|r| r.matches(tool_name, access, true))
}

fn check_cmd_any_clause(cmd: &str, prefix: &str, depth: usize) -> bool {
    if depth == 0 {
        return false;
    }
    let (clauses, nested) = extract_shell_clauses(cmd);
    clauses.into_iter().any(|c| clause_matches_prefix(c, prefix, false))
        || nested.into_iter().any(|sub| check_cmd_any_clause(sub, prefix, depth - 1))
}

fn command_any_clause_matches_prefix(raw_cmd: &str, prefix: &str) -> bool {
    check_cmd_any_clause(raw_cmd, prefix, 8)
}

fn extract_host(raw: &str) -> Option<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return None;
    }
    let after_scheme = s.split_once("://").map_or(s.as_str(), |(_, r)| r);
    let authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().unwrap_or("").trim_start_matches('[')
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let clean = host.trim_end_matches('.');
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_string())
    }
}

fn domain_matches(pattern: &str, raw_target: &str) -> bool {
    let Some(host) = extract_host(raw_target) else {
        return false;
    };
    let pat = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if pat.is_empty() {
        return false;
    }
    if let Some(suffix) = pat.strip_prefix("*.") {
        return host.ends_with(&format!(".{suffix}"));
    }
    impromptu_host::glob_match(&pat, &host)
}
