//! Decoupled [`SafeShell`] (`"safe_shell"`) agent-scope shell policy `core::Plugin`
//! and [`ShellSandbox`] spawn-wrapping hook.
//!
//! `Shell` (`"shell"`) is a pure capability that executes `run_shell_command` unwrapped.
//! [`SafeShell`] enforces kill-guard, credential denylist, optional lexical workspace jail,
//! `allow_prefixes` / `deny_prefixes`, and supplies [`SandboxConfig`] via [`ShellSandbox`]
//! on `tool.call` (and at `Command::spawn` inside `impromptu-shell` iff `safe_shell.enabled`).

use crate::contract::{EVENT_TOOL_CALL, TOOL_RUN_SHELL_COMMAND};
use crate::dry_run::{check_workspace_jail, DryRunRefusal};
use crate::guard::check_shell_credential_paths;
use crate::sandbox::{cached_sandbox_capabilities, wrap_command_in_sandbox, SandboxConfig};
use crate::shell_guard::{guard_kill_command, protected_process_pids};
use crate::Shell;
use impromptu_core::{Context, Func, Output, Plugin};
use impromptu_core::annotate_contract;
use impromptu_core::tool::DoorClass;
use impromptu_core::agent::ToolCall;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Cow;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

pub const SAFE_SHELL_NAME: &str = "safe_shell";

fn default_true() -> bool {
    true
}

/// Optional spawn-time sandbox wrapper supplied by [`SafeShell`] (or a custom caller).
pub trait ShellSandbox: Send + Sync {
    fn wrap(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>, Vec<String>), String>;

    fn sandbox_config(&self) -> Option<SandboxConfig> {
        None
    }

    fn network_namespace_active(&self) -> bool {
        self.sandbox_config().is_some_and(|sb| {
            crate::sandbox::network_namespace_active(&sb, cached_sandbox_capabilities())
        })
    }
}

impl ShellSandbox for SandboxConfig {
    fn wrap(
        &self,
        program: &str,
        args: &[&str],
    ) -> Result<(String, Vec<String>, Vec<String>), String> {
        wrap_command_in_sandbox(program, args, self, cached_sandbox_capabilities())
    }

    fn sandbox_config(&self) -> Option<SandboxConfig> {
        (!self.is_empty()).then(|| self.clone())
    }
}

/// Decoupled agent-scope shell safety policy `core::Plugin` (`"safe_shell"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct SafeShell {
    /// Workspace root for credential-path resolution and optional lexical `workspace_jail`.
    pub root_dir: Option<PathBuf>,
    /// Extra process IDs protected by the kill-guard in addition to current process ancestry.
    pub protected_pids: Vec<u32>,
    /// Trusted spillover directory exempted from lexical workspace jail reads.
    pub spill_dir: Option<PathBuf>,
    /// When `true`, blocks commands referencing paths escaping `root_dir` and sets `cwd = root_dir`.
    pub workspace_jail: bool,
    /// When `true` (default), blocks self/ancestor/broadcast kill/pkill/killall commands.
    #[serde(default = "default_true")]
    pub kill_guard: bool,
    /// When `true` (default), blocks commands referencing credential files (`.env`, `.ssh`, etc.).
    #[serde(default = "default_true")]
    pub deny_credentials: bool,
    /// When non-empty, every shell segment must match at least one prefix in `allow_prefixes`.
    #[serde(default)]
    pub allow_prefixes: Vec<String>,
    /// Any shell segment matching a prefix in `deny_prefixes` is refused.
    #[serde(default)]
    pub deny_prefixes: Vec<String>,
    /// Optional OS namespace / rlimit sandbox applied at `Command::spawn` while `SafeShell` is active.
    #[serde(default)]
    pub sandbox: SandboxConfig,
}

impl Default for SafeShell {
    fn default() -> Self {
        Self {
            root_dir: None,
            protected_pids: Vec::new(),
            spill_dir: None,
            workspace_jail: false,
            kill_guard: true,
            deny_credentials: true,
            allow_prefixes: Vec::new(),
            deny_prefixes: Vec::new(),
            sandbox: SandboxConfig::default(),
        }
    }
}

impl SafeShell {
    pub fn in_dir(root: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: Some(root.into()),
            ..Default::default()
        }
    }

    pub fn from_shell(shell: &Shell) -> Self {
        let sandbox = if shell.sandbox.is_empty() {
            SandboxConfig::default()
        } else {
            shell.sandbox.clone()
        };
        Self {
            root_dir: shell.root_dir.clone(),
            protected_pids: shell.protected_pids.clone(),
            spill_dir: shell.spill_dir.clone(),
            workspace_jail: shell.workspace_jail,
            kill_guard: true,
            deny_credentials: true,
            allow_prefixes: Vec::new(),
            deny_prefixes: Vec::new(),
            sandbox,
        }
    }

    pub fn from_shell_and_config(shell: &Shell, cfg: Option<&Value>) -> Result<Self, String> {
        let mut out = Self::from_shell(shell);
        if let Some(v) = cfg {
            out.apply_config_value(v)?;
        }
        Ok(out)
    }

    pub fn apply_config_value(&mut self, cfg: &Value) -> Result<(), String> {
        let Some(obj) = cfg.as_object() else {
            return Ok(());
        };
        const KNOWN: &[&str] = &[
            "enabled",
            "root_dir",
            "protected_pids",
            "spill_dir",
            "workspace_jail",
            "kill_guard",
            "deny_credentials",
            "allow_prefixes",
            "deny_prefixes",
            "sandbox",
        ];
        for key in obj.keys() {
            if !KNOWN.contains(&key.as_str()) {
                return Err(format!("unknown safe_shell config key '{key}'"));
            }
        }
        if let Some(v) = obj.get("root_dir") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.root_dir: {e}"))?;
            self.root_dir = s
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .map(PathBuf::from);
        }
        if let Some(v) = obj.get("protected_pids") {
            self.protected_pids = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.protected_pids: {e}"))?;
        }
        if let Some(v) = obj.get("spill_dir") {
            let s: Option<String> = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.spill_dir: {e}"))?;
            self.spill_dir = s
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .map(PathBuf::from);
        }
        if let Some(v) = obj.get("workspace_jail") {
            self.workspace_jail = v
                .as_bool()
                .ok_or_else(|| "safe_shell.workspace_jail must be a boolean".to_string())?;
        }
        if let Some(v) = obj.get("kill_guard") {
            self.kill_guard = v
                .as_bool()
                .ok_or_else(|| "safe_shell.kill_guard must be a boolean".to_string())?;
        }
        if let Some(v) = obj.get("deny_credentials") {
            self.deny_credentials = v
                .as_bool()
                .ok_or_else(|| "safe_shell.deny_credentials must be a boolean".to_string())?;
        }
        if let Some(v) = obj.get("allow_prefixes") {
            self.allow_prefixes = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.allow_prefixes: {e}"))?;
        }
        if let Some(v) = obj.get("deny_prefixes") {
            self.deny_prefixes = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.deny_prefixes: {e}"))?;
        }
        if let Some(v) = obj.get("sandbox") {
            self.sandbox = serde_json::from_value(v.clone())
                .map_err(|e| format!("invalid safe_shell.sandbox: {e}"))?;
        }
        Ok(())
    }

    pub fn with_spill_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.spill_dir = Some(dir.into());
        self
    }

    pub fn with_workspace_jail(mut self, jail: bool) -> Self {
        self.workspace_jail = jail;
        self
    }

    pub fn with_kill_guard(mut self, enabled: bool) -> Self {
        self.kill_guard = enabled;
        self
    }

    pub fn with_deny_credentials(mut self, enabled: bool) -> Self {
        self.deny_credentials = enabled;
        self
    }

    pub fn with_protected_pids<I: IntoIterator<Item = u32>>(mut self, pids: I) -> Self {
        self.protected_pids.extend(pids);
        self
    }

    pub fn with_allow_prefixes<I: IntoIterator<Item = S>, S: Into<String>>(
        mut self,
        prefixes: I,
    ) -> Self {
        self.allow_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_deny_prefixes<I: IntoIterator<Item = S>, S: Into<String>>(
        mut self,
        prefixes: I,
    ) -> Self {
        self.deny_prefixes = prefixes.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_sandbox(mut self, sandbox: SandboxConfig) -> Self {
        self.sandbox = sandbox;
        self
    }

    pub fn shell_sandbox(&self) -> Option<Arc<dyn ShellSandbox>> {
        (!self.sandbox.is_empty()).then(|| Arc::new(self.sandbox.clone()) as Arc<dyn ShellSandbox>)
    }

    pub fn would_refuse(&self, command: &str) -> DryRunRefusal {
        let mut checks = Vec::new();
        let mut reasons = Vec::new();

        if self.kill_guard || self.deny_credentials {
            checks.push("shell_guard".into());
            let mut guard_err: Option<String> = None;
            if self.kill_guard {
                let pids = protected_process_pids(&self.protected_pids);
                if let Err(err) = guard_kill_command(command, &pids) {
                    guard_err = Some(err);
                }
            }
            if guard_err.is_none() && self.deny_credentials {
                if let Err(err) = check_shell_credential_paths(command, self.root_dir.as_deref()) {
                    guard_err = Some(err);
                }
            }
            if let Some(err) = guard_err {
                reasons.push(err);
            }
        }

        if !self.deny_prefixes.is_empty() || !self.allow_prefixes.is_empty() {
            checks.push("command_prefixes".into());
            if let Err(err) =
                check_command_prefixes(command, &self.allow_prefixes, &self.deny_prefixes)
            {
                reasons.push(err);
            }
        }

        if self.workspace_jail {
            checks.push("workspace_jail".into());
            match self.root_dir.as_deref() {
                Some(r) => {
                    if let Err(err) = check_workspace_jail(command, r, self.spill_dir.as_deref()) {
                        reasons.push(err);
                    }
                }
                None => reasons.push(
                    "workspace jail enabled but no workspace `root_dir` is configured".into(),
                ),
            }
        }

        if (self.sandbox.strict || self.sandbox.require_network_namespace) && !self.sandbox.is_empty()
        {
            checks.push("sandbox".into());
            let caps = cached_sandbox_capabilities();
            if let Err(err) =
                wrap_command_in_sandbox("bash", &["-c", command], &self.sandbox, caps)
            {
                reasons.push(err);
            }
        }

        DryRunRefusal {
            refused: !reasons.is_empty(),
            checks,
            reasons,
            door: Some(DoorClass::OneWay),
        }
    }

    pub fn check_command(&self, command: &str) -> Result<(), String> {
        self.would_refuse(command).into_result()
    }

    pub fn check_tool_call(&self, call: &ToolCall) -> Result<(), String> {
        if call.name != TOOL_RUN_SHELL_COMMAND {
            return Ok(());
        }
        if let Some(cmd) = call.args.get("command").and_then(Value::as_str) {
            if !cmd.trim().is_empty() {
                self.check_command(cmd)?;
            }
        }
        Ok(())
    }

    pub fn check_root_cwd(&self) -> Option<&Path> {
        self.workspace_jail.then_some(self.root_dir.as_deref()).flatten()
    }

    pub fn register(&self, ctx: &mut Context) -> Result<(), String> {
        use impromptu_core::tool::ContextToolExt as _;
        ctx.extensions.insert(self.clone());
        if let Some(root) = self.check_root_cwd() {
            let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
            ctx.set_trusted("shell_jail_root", serde_json::json!(canon.to_string_lossy()));
        }
        if let Some(sb) = self.shell_sandbox() {
            ctx.extensions.insert(sb);
        }
        let policy = self.clone();
        let func = Func::on(
            "safe_shell.tool_call",
            [EVENT_TOOL_CALL],
            move |inp, _state| {
                let mut policy = policy.clone();
                // Rebind `root_dir` ONLY for a `Spawn`-provisioned `workspace_cwd` (never for an
                // arbitrary caller `spawn_cwd`, which must stay contained in the parent jail).
                if let Some(wd) = inp.ctx.as_ref().and_then(|c| {
                    c.trusted()
                        .get("workspace_cwd")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from)
                }) {
                    policy.root_dir = Some(wd);
                }
                async move {
                    let payload = inp.event.payload.get("call").unwrap_or(&inp.event.payload);
                    if let Ok(tc) = serde_json::from_value::<ToolCall>(payload.clone()) {
                        policy.check_tool_call(&tc)?;
                    }
                    Ok(Output::default())
                }
            },
        )
        .with_priority(-50);
        let func = annotate_contract(
            func,
            "SafeShell command allow/deny, jail, credential, and sandbox policy",
            &[],
            &[],
            &[],
            &["shell"],
        )
        .with_meta_field("scope", serde_json::json!("agent"));
        ctx.func(func);
        Ok(())
    }
}

impl Plugin for SafeShell {
    fn name(&self) -> &str {
        SAFE_SHELL_NAME
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        SafeShell::register(self, ctx)
    }
}

pub(crate) fn prefix_matches(segment: &str, prefix: &str) -> bool {
    let p = prefix.trim();
    if p.is_empty() {
        return false;
    }
    if segment == p {
        return true;
    }
    if let Some(rest) = segment.strip_prefix(p) {
        return p.ends_with(char::is_whitespace)
            || rest.is_empty()
            || rest.starts_with(char::is_whitespace)
            || rest.starts_with(['/', '=', ';', '|', '&', ')', '}']);
    }
    false
}

/// Active bash quoting mode shared across `policy.rs`, `scope_policy.rs`, and `guard.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quote {
    /// POSIX `'...'`: every character (including `\`) is literal until the next `'`.
    Single,
    /// Bash ANSI-C `$'...'`: `\` escapes the next character (including `\'` and `\\`) while
    /// scanning for the closing `'`; parameter and command expansions do not run.
    AnsiSingle,
    /// POSIX `"..."` or bash locale `$"..."`: `\` escapes the next character while scanning;
    /// `$(...)` and `` `...` `` still expand.
    Double,
}

/// Result of advancing one bash quote/escape unit at a UTF-8 boundary via [`step_bash_quote`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuoteStep {
    /// Opened `quote` (1 byte for `'`/`"`, 2 bytes for `$'`/`$"`).
    Opened { quote: Quote, next: usize },
    /// Closed the active quote (1 byte).
    Closed { next: usize },
    /// Consumed `\` and the following UTF-8 char (`None` on a trailing backslash at EOF).
    Escaped { escaped: Option<char>, next: usize },
    /// Consumed an unquoted `$$` PID parameter (2 bytes) so `$$'a\'` stays `$$` + POSIX `'a\'`
    /// while `$$$'a\''` is `$$` + ANSI-C `$'a\''`.
    DollarDollar { next: usize },
    /// Ordinary UTF-8 character in the unchanged `quote` state.
    Char { ch: char, next: usize },
}

impl QuoteStep {
    pub(crate) fn next(self) -> usize {
        match self {
            Self::Opened { next, .. }
            | Self::Closed { next }
            | Self::Escaped { next, .. }
            | Self::DollarDollar { next }
            | Self::Char { next, .. } => next,
        }
    }
}

fn step_backslash(src: &str, idx: usize) -> QuoteStep {
    match src[idx + 1..].chars().next() {
        Some(ch) => QuoteStep::Escaped {
            escaped: Some(ch),
            next: idx + 1 + ch.len_utf8(),
        },
        None => QuoteStep::Escaped {
            escaped: None,
            next: idx + 1,
        },
    }
}

/// Advances one bash quote/escape token at UTF-8 boundary `idx` in `src`, updating `quote`.
/// Returns `None` once `idx >= src.len()`.
pub(crate) fn step_bash_quote(
    src: &str,
    idx: usize,
    quote: &mut Option<Quote>,
) -> Option<QuoteStep> {
    let rest = src.get(idx..)?;
    let ch = rest.chars().next()?;
    let bytes = rest.as_bytes();
    let step = match *quote {
        Some(Quote::Single) => {
            if ch == '\'' {
                *quote = None;
                QuoteStep::Closed { next: idx + 1 }
            } else {
                QuoteStep::Char {
                    ch,
                    next: idx + ch.len_utf8(),
                }
            }
        }
        Some(Quote::AnsiSingle | Quote::Double) => {
            if ch == '\\' {
                step_backslash(src, idx)
            } else if (*quote == Some(Quote::AnsiSingle) && ch == '\'')
                || (*quote == Some(Quote::Double) && ch == '"')
            {
                *quote = None;
                QuoteStep::Closed { next: idx + 1 }
            } else {
                QuoteStep::Char {
                    ch,
                    next: idx + ch.len_utf8(),
                }
            }
        }
        None => match ch {
            '\\' => step_backslash(src, idx),
            '\'' => {
                *quote = Some(Quote::Single);
                QuoteStep::Opened {
                    quote: Quote::Single,
                    next: idx + 1,
                }
            }
            '"' => {
                *quote = Some(Quote::Double);
                QuoteStep::Opened {
                    quote: Quote::Double,
                    next: idx + 1,
                }
            }
            '$' if bytes.get(1) == Some(&b'$') => QuoteStep::DollarDollar { next: idx + 2 },
            '$' if bytes.get(1) == Some(&b'\'') => {
                *quote = Some(Quote::AnsiSingle);
                QuoteStep::Opened {
                    quote: Quote::AnsiSingle,
                    next: idx + 2,
                }
            }
            '$' if bytes.get(1) == Some(&b'"') => {
                *quote = Some(Quote::Double);
                QuoteStep::Opened {
                    quote: Quote::Double,
                    next: idx + 2,
                }
            }
            _ => QuoteStep::Char {
                ch,
                next: idx + ch.len_utf8(),
            },
        },
    };
    Some(step)
}

/// Scans the body of an already-opened bash quote starting at `start` (just past the opener),
/// returning `(raw_body, after_idx, closed)`.
pub(crate) fn scan_quoted_body(src: &str, start: usize, mode: Quote) -> (&str, usize, bool) {
    let mut quote = Some(mode);
    let mut i = start;
    while let Some(step) = step_bash_quote(src, i, &mut quote) {
        if let QuoteStep::Closed { next } = step {
            return (&src[start..i], next, true);
        }
        i = step.next();
    }
    (&src[start..], src.len(), false)
}

fn parse_hex_digits(bytes: &[u8], max: usize) -> Option<(u32, usize)> {
    let mut val = 0u32;
    let mut count = 0usize;
    for &b in bytes.iter().take(max) {
        let Some(digit) = (b as char).to_digit(16) else {
            break;
        };
        val = (val << 4) | digit;
        count += 1;
    }
    (count > 0).then_some((val, count))
}

/// Decodes the raw interior of a bash ANSI-C `$'...'` string (matching bash `ansicstr`, including
/// octal wrapping mod 256, `\xHH`, `\uHHHH`, `\UHHHHHHHH`, `\cx`, and C-string truncation at the
/// first decoded NUL byte within the `$'...'` span).
pub(crate) fn decode_ansi_c_body(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b != b'\\' {
            out.push(b);
            i += 1;
            continue;
        }
        let Some(&esc) = bytes.get(i + 1) else {
            out.push(b'\\');
            break;
        };
        match esc {
            b'a' => {
                out.push(0x07);
                i += 2;
            }
            b'b' => {
                out.push(0x08);
                i += 2;
            }
            b'e' | b'E' => {
                out.push(0x1b);
                i += 2;
            }
            b'f' => {
                out.push(0x0c);
                i += 2;
            }
            b'n' => {
                out.push(b'\n');
                i += 2;
            }
            b'r' => {
                out.push(b'\r');
                i += 2;
            }
            b't' => {
                out.push(b'\t');
                i += 2;
            }
            b'v' => {
                out.push(0x0b);
                i += 2;
            }
            b'\\' | b'\'' | b'"' | b'?' => {
                out.push(esc);
                i += 2;
            }
            b'0'..=b'7' => {
                let mut val = 0u32;
                let mut j = i + 1;
                while j < bytes.len() && j < i + 4 && matches!(bytes[j], b'0'..=b'7') {
                    val = (val << 3) | u32::from(bytes[j] - b'0');
                    j += 1;
                }
                out.push((val & 0xff) as u8);
                i = j;
            }
            b'x' => {
                if let Some((val, n)) = parse_hex_digits(&bytes[i + 2..], 2) {
                    out.push(val as u8);
                    i += 2 + n;
                } else {
                    out.extend_from_slice(b"\\x");
                    i += 2;
                }
            }
            b'u' | b'U' => {
                let max = if esc == b'u' { 4 } else { 8 };
                if let Some((val, n)) = parse_hex_digits(&bytes[i + 2..], max) {
                    if let Some(ch) = char::from_u32(val) {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    } else {
                        out.extend_from_slice(&bytes[i..i + 2 + n]);
                    }
                    i += 2 + n;
                } else {
                    out.extend_from_slice(&[b'\\', esc]);
                    i += 2;
                }
            }
            b'c' => {
                let Some(&cx) = bytes.get(i + 2) else {
                    out.extend_from_slice(b"\\c");
                    break;
                };
                i += 3;
                if cx == b'\\' && bytes.get(i) == Some(&b'\\') {
                    i += 1;
                }
                let ctrl = if cx == b'?' {
                    0x7f
                } else {
                    cx.to_ascii_uppercase() & 0x1f
                };
                out.push(ctrl);
            }
            _ => {
                out.extend_from_slice(&[b'\\', esc]);
                i += 2;
            }
        }
    }
    if let Some(nul) = out.iter().position(|&b| b == 0) {
        out.truncate(nul);
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn skip_bs_nl(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i) == Some(&b'\\') && bytes.get(i + 1) == Some(&b'\n') {
        i += 2;
    }
    i
}

fn copy_backtick_stripping_continuations(src: &str, start: usize, out: &mut String) -> usize {
    let bytes = src.as_bytes();
    out.push('`');
    let mut i = start + 1;
    while let Some(ch) = src[i..].chars().next() {
        if ch == '\\' {
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                let next = step_backslash(src, i).next();
                out.push_str(&src[i..next]);
                i = next;
            }
        } else if ch == '`' {
            out.push('`');
            return i + 1;
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    i
}

/// Strips bash `\<newline>` line continuations before lexing so continuations cannot split `$'`,
/// `$"`, `$$`, `$(`, `<(`, keywords, or assignment names.
///
/// Preserves `\<newline>` inside POSIX `'...'`, ANSI-C `$'...'` (including inside `$(...)` nested
/// in double quotes), `#` comments, and after an escaped `\\`. Allocates only when `src` contains
/// `"\\\n"`.
pub(crate) fn strip_line_continuations(src: &str) -> Cow<'_, str> {
    if !src.contains("\\\n") {
        return Cow::Borrowed(src);
    }
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut in_double = false;
    let mut dq_subst_depths: Vec<usize> = Vec::new();
    let mut at_word_start = true;
    let mut i = 0usize;
    while let Some(ch) = src[i..].chars().next() {
        if in_double {
            match ch {
                '\\' => {
                    if bytes.get(i + 1) == Some(&b'\n') {
                        i += 2;
                    } else {
                        let next = step_backslash(src, i).next();
                        out.push_str(&src[i..next]);
                        i = next;
                    }
                }
                '"' => {
                    out.push('"');
                    in_double = false;
                    at_word_start = false;
                    i += 1;
                }
                '`' => {
                    i = copy_backtick_stripping_continuations(src, i, &mut out);
                }
                '$' => {
                    let j = skip_bs_nl(bytes, i + 1);
                    if bytes.get(j) == Some(&b'(') {
                        out.push_str("$(");
                        dq_subst_depths.push(1);
                        in_double = false;
                        at_word_start = true;
                        i = j + 1;
                    } else {
                        out.push('$');
                        i = j;
                    }
                }
                _ => {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            continue;
        }
        match ch {
            '\\' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    i += 2;
                } else {
                    let next = step_backslash(src, i).next();
                    out.push_str(&src[i..next]);
                    i = next;
                    at_word_start = false;
                }
            }
            '#' if at_word_start => {
                let end = match src[i..].find('\n') {
                    Some(rel) => i + rel + 1,
                    None => src.len(),
                };
                out.push_str(&src[i..end]);
                i = end;
                at_word_start = true;
            }
            '\'' => {
                out.push('\'');
                let (_, after, _) = scan_quoted_body(src, i + 1, Quote::Single);
                out.push_str(&src[i + 1..after]);
                i = after;
                at_word_start = false;
            }
            '"' => {
                out.push('"');
                in_double = true;
                at_word_start = false;
                i += 1;
            }
            '`' => {
                i = copy_backtick_stripping_continuations(src, i, &mut out);
                at_word_start = false;
            }
            '$' => {
                let j = skip_bs_nl(bytes, i + 1);
                match bytes.get(j) {
                    Some(&b'$') => {
                        out.push_str("$$");
                        i = j + 1;
                    }
                    Some(&b'\'') => {
                        out.push_str("$'");
                        let (_, after, _) = scan_quoted_body(src, j + 1, Quote::AnsiSingle);
                        out.push_str(&src[j + 1..after]);
                        i = after;
                    }
                    Some(&b'"') => {
                        out.push_str("$\"");
                        in_double = true;
                        i = j + 1;
                    }
                    _ => {
                        out.push('$');
                        i = j;
                    }
                }
                at_word_start = false;
            }
            '(' => {
                if let Some(d) = dq_subst_depths.last_mut() {
                    *d += 1;
                }
                out.push('(');
                at_word_start = true;
                i += 1;
            }
            ')' => {
                out.push(')');
                if let Some(d) = dq_subst_depths.last_mut() {
                    *d -= 1;
                    if *d == 0 {
                        dq_subst_depths.pop();
                        in_double = true;
                    }
                }
                at_word_start = true;
                i += 1;
            }
            _ => {
                out.push(ch);
                at_word_start =
                    ch.is_ascii_whitespace() || matches!(ch, ';' | '|' | '&' | '<' | '>');
                i += ch.len_utf8();
            }
        }
    }
    Cow::Owned(out)
}

/// Splits a shell command into top-level command segments on unquoted `;`, `\n`, `|`, `||`, `|&`,
/// `&&`, and single background `&` (preserving fd redirections `>&`, `<&`, `&>`, `&>>`), while also
/// extracting embedded command/process substitutions (`$(...)`, `` `...` ``, `<(...)`, `>(...)`)
/// — including `$(...)` and `` `...` `` inside double quotes — and marking any unclosed
/// substitution or quote (including bash ANSI-C `$'...'`) so prefix checks fail closed.
pub(crate) fn split_prefix_segments_and_substitutions(
    src: &str,
) -> (Vec<String>, Vec<String>, Option<&'static str>) {
    let normalized = strip_line_continuations(src);
    let src = normalized.as_ref();
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut segs: Vec<String> = Vec::new();
    let mut subs: Vec<String> = Vec::new();
    let mut unparsed: Option<&'static str> = None;
    let mut cur_start = 0usize;
    let mut quote: Option<Quote> = None;
    let mut paren_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut i = 0usize;

    while let Some(step) = step_bash_quote(src, i, &mut quote) {
        let QuoteStep::Char { ch, next } = step else {
            i = step.next();
            continue;
        };
        match quote {
            Some(Quote::Single | Quote::AnsiSingle) => {
                i = next;
                continue;
            }
            Some(Quote::Double) => {
                if ch == '$' && bytes.get(i + 1) == Some(&b'(') {
                    // Skip `$(( ... ))` arithmetic only when it contains no inner `$(` / `` ` ``;
                    // still collect any nested substitutions below.
                    if let Some((body, end)) = extract_dollar_paren(src, i) {
                        if !is_pure_arith_body(&body) {
                            subs.push(body);
                        } else {
                            collect_arith_substitutions(&body, &mut subs, &mut unparsed);
                        }
                        i = end;
                        continue;
                    } else {
                        unparsed = Some("unclosed $(...) command substitution");
                        break;
                    }
                }
                if ch == '`' {
                    if let Some((body, end)) = extract_backtick(src, i) {
                        subs.push(body);
                        i = end;
                        continue;
                    } else {
                        unparsed = Some("unclosed backtick command substitution");
                        break;
                    }
                }
                i = next;
                continue;
            }
            None => {}
        }

        // Unquoted state:
        match ch {
            '#' if i == cur_start || bytes[i - 1].is_ascii_whitespace() => {
                // Unquoted comment through end-of-line.
                let seg = src[cur_start..i].trim();
                if !seg.is_empty() {
                    segs.push(seg.to_string());
                }
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                cur_start = i;
            }
            '$' if bytes.get(i + 1) == Some(&b'(') => {
                if let Some((body, end)) = extract_dollar_paren(src, i) {
                    if !is_pure_arith_body(&body) {
                        subs.push(body);
                    } else {
                        collect_arith_substitutions(&body, &mut subs, &mut unparsed);
                    }
                    i = end;
                } else {
                    unparsed = Some("unclosed $(...) command substitution");
                    break;
                }
            }
            '`' => {
                if let Some((body, end)) = extract_backtick(src, i) {
                    subs.push(body);
                    i = end;
                } else {
                    unparsed = Some("unclosed backtick command substitution");
                    break;
                }
            }
            '<' | '>' if bytes.get(i + 1) == Some(&b'(') => {
                if let Some((body, end)) = extract_paren_group(src, i + 1) {
                    subs.push(body);
                    i = end;
                } else {
                    unparsed = Some("unclosed process substitution");
                    break;
                }
            }
            '(' => {
                paren_depth += 1;
                i = next;
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i = next;
            }
            '{' if (i == cur_start
                || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'('))
                && i + 1 < len
                && bytes[i + 1].is_ascii_whitespace() =>
            {
                brace_depth += 1;
                i = next;
            }
            '}' if brace_depth > 0
                && (i == cur_start
                    || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b';')) =>
            {
                brace_depth -= 1;
                i = next;
            }
            ';' | '\n' if paren_depth == 0 && brace_depth == 0 => {
                let seg = src[cur_start..i].trim();
                if !seg.is_empty() {
                    segs.push(seg.to_string());
                }
                i = next;
                cur_start = i;
            }
            '|' if paren_depth == 0 && brace_depth == 0 => {
                let seg = src[cur_start..i].trim();
                if !seg.is_empty() {
                    segs.push(seg.to_string());
                }
                i += if i + 1 < len && matches!(bytes[i + 1], b'|' | b'&') { 2 } else { 1 };
                cur_start = i;
            }
            '&' if paren_depth == 0 && brace_depth == 0 => {
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                let next_byte = bytes.get(i + 1).copied();
                // Exclude fd redirections: `2>&1`, `>&2`, `<&0`, `&>file`, `&>>file`.
                let is_redir =
                    matches!(prev, Some(b'>' | b'<')) || matches!(next_byte, Some(b'>'));
                if is_redir {
                    i = next;
                } else {
                    let seg = src[cur_start..i].trim();
                    if !seg.is_empty() {
                        segs.push(seg.to_string());
                    }
                    i += if next_byte == Some(b'&') { 2 } else { 1 };
                    cur_start = i;
                }
            }
            _ => {
                i = next;
            }
        }
    }

    if unparsed.is_none() {
        if quote.is_some() {
            unparsed = Some("unclosed quote");
        } else if paren_depth > 0 || brace_depth > 0 {
            unparsed = Some("unclosed subshell or brace group");
        }
    }
    let tail = src[cur_start..].trim();
    if !tail.is_empty() {
        segs.push(tail.to_string());
    }
    (segs, subs, unparsed)
}

/// Extracts the inner body and end offset (past matching `)`) of a `$(...)` starting at `start`.
pub(crate) fn extract_dollar_paren(src: &str, start: usize) -> Option<(String, usize)> {
    debug_assert_eq!(&src.as_bytes()[start..start + 2], b"$(");
    extract_paren_group(src, start + 1)
}

/// Extracts the inner body and end offset (past matching `)`) of a `(...)` starting at `open_idx`.
pub(crate) fn extract_paren_group(src: &str, open_idx: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if open_idx >= bytes.len() || bytes[open_idx] != b'(' {
        return None;
    }
    let mut depth = 1usize;
    let mut quote: Option<Quote> = None;
    let mut i = open_idx + 1;
    while let Some(step) = step_bash_quote(src, i, &mut quote) {
        let QuoteStep::Char { ch, next } = step else {
            i = step.next();
            continue;
        };
        match quote {
            Some(Quote::Single | Quote::AnsiSingle) => i = next,
            Some(Quote::Double) => {
                if ch == '$' && bytes.get(i + 1) == Some(&b'(') {
                    let (_, end) = extract_dollar_paren(src, i)?;
                    i = end;
                } else if ch == '`' {
                    let (_, end) = extract_backtick(src, i)?;
                    i = end;
                } else {
                    i = next;
                }
            }
            None => match ch {
                '`' => {
                    let (_, end) = extract_backtick(src, i)?;
                    i = end;
                }
                '(' => {
                    depth += 1;
                    i = next;
                }
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((src[open_idx + 1..i].to_string(), next));
                    }
                    i = next;
                }
                _ => i = next,
            },
        }
    }
    None
}

/// Extracts the inner body (with `\` escapes unescaped for nested `` \` ``) and end offset of a
/// backtick substitution starting at `open_idx`.
pub(crate) fn extract_backtick(src: &str, open_idx: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    if open_idx >= len || bytes[open_idx] != b'`' {
        return None;
    }
    let mut body = String::new();
    let mut i = open_idx + 1;
    while i < len {
        let b = bytes[i];
        if b == b'\\' && i + 1 < len && matches!(bytes[i + 1], b'`' | b'\\' | b'$') {
            body.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        if b == b'`' {
            return Some((body, i + 1));
        }
        let ch = src[i..].chars().next()?;
        body.push(ch);
        i += ch.len_utf8();
    }
    None
}

/// Returns `true` iff `body` is a single `$(( ... ))` arithmetic group (whose outer `(` closes at
/// `body.len()`) rather than a subshell command substitution like `$((rm -rf /); echo ok)`.
fn is_pure_arith_body(body: &str) -> bool {
    body.starts_with('(')
        && body.ends_with(')')
        && extract_paren_group(body, 0).is_some_and(|(_, end)| end == body.len())
}

/// Scans an arithmetic expansion body `(( ... ))` for any nested `$(...)` or `` `...` `` commands.
fn collect_arith_substitutions(
    body: &str,
    subs: &mut Vec<String>,
    unparsed: &mut Option<&'static str>,
) {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            if let Some((inner, end)) = extract_dollar_paren(body, i) {
                if !inner.starts_with('(') || !inner.ends_with(')') {
                    subs.push(inner);
                } else {
                    collect_arith_substitutions(&inner, subs, unparsed);
                }
                i = end;
                continue;
            } else {
                *unparsed = Some("unclosed $(...) in arithmetic expansion");
                return;
            }
        }
        if bytes[i] == b'`' {
            if let Some((inner, end)) = extract_backtick(body, i) {
                subs.push(inner);
                i = end;
                continue;
            } else {
                *unparsed = Some("unclosed backtick in arithmetic expansion");
                return;
            }
        }
        i += 1;
    }
}

/// Strips a surrounding subshell `(...)` or brace group `{ ... }` and returns
/// `(inner_command_list, trailing_redirections)` if `seg` is a grouped command.
pub(crate) fn unwrap_compound_group_with_rest(seg: &str) -> Option<(&str, &str)> {
    let s = seg.trim();
    if s.starts_with('(') {
        if let Some((_, end)) = extract_paren_group(s, 0) {
            return Some((s[1..end - 1].trim(), s[end..].trim()));
        }
    }
    if let Some(after_open) = s.strip_prefix('{') {
        if after_open.starts_with(char::is_whitespace) {
            // Find matching closing `}` (optionally followed by redirections like `2>&1`).
            if let Some(close_pos) = s.rfind('}') {
                if close_pos > 1 {
                    let inner = s[1..close_pos].trim().trim_end_matches(';').trim();
                    return Some((inner, s[close_pos + 1..].trim()));
                }
            }
        }
    }
    None
}

fn unwrap_compound_group(seg: &str) -> Option<&str> {
    unwrap_compound_group_with_rest(seg).map(|(inner, _)| inner)
}

/// Recursively visits every shell command segment and embedded command/process substitution,
/// failing closed on excessive nesting depth or unparseable quotes/substitutions.
///
/// Calls `visitor(raw_trimmed)` with leading/trailing grouping delimiters and compound keywords
/// stripped while keeping leading env assignments, redirections, and wrappers intact for
/// [`parse_command_segment`].
pub(crate) fn visit_command_segments<F>(command: &str, visitor: &mut F) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    visit_command_segments_depth(command, 0, visitor)
}

fn visit_command_segments_depth<F>(
    command: &str,
    depth: u8,
    visitor: &mut F,
) -> Result<(), String>
where
    F: FnMut(&str) -> Result<(), String>,
{
    if depth > 16 {
        return Err(
            "SafeShell policy blocked command: excessive command/subshell nesting depth".into(),
        );
    }
    let (segs, subs, unparsed) = split_prefix_segments_and_substitutions(command);
    if let Some(reason) = unparsed {
        return Err(format!(
            "SafeShell policy blocked command with unparseable shell syntax ({reason})"
        ));
    }

    // Recursively validate every `$(...)`, `` `...` ``, `<(...)`, and `>(...)` substitution body.
    for sub in &subs {
        if sub.trim().is_empty() {
            continue;
        }
        visit_command_segments_depth(sub, depth + 1, visitor)?;
    }

    for seg in &segs {
        let mut s = seg.trim();
        // Strip leading pipeline negation `!` before checking for grouped subshell/brace commands.
        while let Some(rest) = s.strip_prefix('!') {
            if rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('(') {
                s = rest.trim_start();
            } else {
                break;
            }
        }
        if let Some(inner) = unwrap_compound_group(s) {
            if !inner.is_empty() {
                visit_command_segments_depth(inner, depth + 1, visitor)?;
            }
            continue;
        }
        // Strip any remaining leading subshell/group/negation delimiters and shell compound
        // keywords (`if`/`then`/`elif`/`else`/`while`/`until`/`do`) before wrapper parsing
        // (covers `(rm -rf /) > out`, `(sudo rm -rf /)`, `{ rm -rf /; } > out`,
        // `(((rm -rf /)))`, `! (rm -rf /)`, and `if true; then rm -rf /; fi`).
        let mut ungrouped = s;
        let mut stripped_parens = 0usize;
        let mut stripped_braces = 0usize;
        loop {
            let before_len = ungrouped.len();
            while let Some(ch) = ungrouped.chars().next() {
                match ch {
                    '(' => stripped_parens += 1,
                    '{' => stripped_braces += 1,
                    '!' | ' ' | '\t' => {}
                    _ => break,
                }
                ungrouped = &ungrouped[1..];
            }
            ungrouped = strip_leading_compound_keyword(ungrouped);
            if ungrouped.len() == before_len {
                break;
            }
        }
        // Only trim trailing `)` / `}` that match stripped leading delimiters so balanced
        // trailing `$(...)` and `FOO=(...)` spans keep their closing delimiter.
        let mut raw_trimmed = ungrouped.trim();
        while let Some(ch) = raw_trimmed.chars().next_back() {
            match ch {
                ')' if stripped_parens > 0 => stripped_parens -= 1,
                '}' if stripped_braces > 0 => stripped_braces -= 1,
                ';' => {}
                c if c.is_whitespace() => {}
                _ => break,
            }
            raw_trimmed = &raw_trimmed[..raw_trimmed.len() - ch.len_utf8()];
        }
        if matches!(raw_trimmed, "" | "fi" | "done" | "esac") {
            continue;
        }
        visitor(raw_trimmed)?;
    }
    Ok(())
}

pub(crate) fn strip_leading_compound_keyword(s: &str) -> &str {
    for kw in ["then", "elif", "else", "while", "until", "if", "do"] {
        if let Some(rest) = s.strip_prefix(kw) {
            if rest.starts_with(char::is_whitespace) || rest.starts_with(['(', '{', '!']) {
                return rest.trim_start();
            }
        }
    }
    s
}

fn is_hijack_env_key(raw_key: &str) -> bool {
    let key = raw_key.strip_suffix('+').unwrap_or(raw_key);
    matches!(key, "PATH" | "BASH_ENV" | "ENV" | "IFS")
        || key.starts_with("LD_")
        || key.starts_with("DYLD_")
        || key.starts_with("BASH_FUNC_")
}

pub(crate) struct ParsedCommandSegment<'a> {
    /// Non-empty word slice checked against allowlists, or `None` solely when every token in the
    /// segment was a pure `NAME=VALUE` assignment.
    pub(crate) allow_words: Option<Vec<&'a str>>,
    /// Every word slice checked against denylists (raw segment, each wrapper invocation, the
    /// unwrapped command, and any `sudo`/`doas`/`exec` inner command).
    pub(crate) deny_views: Vec<Vec<&'a str>>,
}

/// If `src[idx..]` (already known to be an unescaped [`QuoteStep::Char`]) starts a balanced
/// command substitution (`$(...)` or `` `...` `` when unquoted or double-quoted) or process
/// substitution (`<(...)` or `>(...)` when unquoted), returns the byte offset past its closer.
fn skip_command_subst(src: &str, idx: usize, quote: Option<Quote>) -> Option<usize> {
    let bytes = src.as_bytes();
    let b = *bytes.get(idx)?;
    match quote {
        None | Some(Quote::Double) if b == b'$' && bytes.get(idx + 1) == Some(&b'(') => {
            extract_dollar_paren(src, idx).map(|(_, end)| end)
        }
        None | Some(Quote::Double) if b == b'`' => {
            extract_backtick(src, idx).map(|(_, end)| end)
        }
        None if matches!(b, b'<' | b'>') && bytes.get(idx + 1) == Some(&b'(') => {
            extract_paren_group(src, idx + 1).map(|(_, end)| end)
        }
        _ => None,
    }
}

fn is_array_assignment_prefix(prefix: &str) -> bool {
    prefix.split_once('=').is_some_and(|(_, rhs)| rhs.is_empty())
        && parse_shell_assignment_key(prefix).is_some()
}

/// Splits a shell segment into `&str` slices on unquoted ASCII whitespace, honoring POSIX quotes,
/// bash ANSI-C `$'...'`, `$"..."`, `$$` parity, balanced command/process substitutions, and
/// compound array assignments (`FOO=(...)`) while preserving UTF-8 codepoints and failing closed
/// on unclosed quotes, unclosed array assignments, or a trailing backslash.
fn split_shell_words(segment: &str) -> Result<Vec<&str>, String> {
    let mut words = Vec::new();
    let mut start: Option<usize> = None;
    let mut quote: Option<Quote> = None;
    let mut i = 0usize;
    while i < segment.len() {
        let prev_quote = quote;
        let Some(step) = step_bash_quote(segment, i, &mut quote) else {
            break;
        };
        match step {
            QuoteStep::Escaped { escaped: None, .. } => {
                return Err(if prev_quote.is_some() {
                    "unclosed escape inside quotes".into()
                } else {
                    "trailing backslash escape in command segment".into()
                });
            }
            QuoteStep::Char { ch, next } if prev_quote.is_none() && ch.is_ascii_whitespace() => {
                if let Some(s) = start.take() {
                    words.push(&segment[s..i]);
                }
                i = next;
            }
            QuoteStep::Char { ch, next } if matches!(prev_quote, None | Some(Quote::Double)) => {
                let s = *start.get_or_insert(i);
                if let Some(end) = skip_command_subst(segment, i, prev_quote) {
                    i = end;
                    continue;
                }
                if prev_quote.is_none()
                    && ch == '('
                    && is_array_assignment_prefix(&segment[s..i])
                {
                    let Some((_, end)) = extract_paren_group(segment, i) else {
                        return Err("unclosed array assignment in command segment".into());
                    };
                    i = end;
                    continue;
                }
                i = next;
            }
            _ => {
                start.get_or_insert(i);
                i = step.next();
            }
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in command segment".into());
    }
    if let Some(s) = start {
        words.push(&segment[s..]);
    }
    Ok(words)
}

fn redir_op_len(s: &str) -> Option<usize> {
    const OPS: &[&str] = &[
        "<<<", "<<-", "&>>", ">>", "<>", ">|", ">&", "<&", "<<", "&>", ">", "<",
    ];
    OPS.iter().find(|op| s.starts_with(**op)).map(|op| op.len())
}

/// Returns the prefix of `word` before its first unquoted `<`, `>`, or `&>` redirection operator,
/// skipping balanced command/process substitutions so inner quotes cannot mask a trailing operator.
fn split_before_unquoted_redir(word: &str) -> &str {
    let mut quote: Option<Quote> = None;
    let mut i = 0usize;
    while let Some(step) = step_bash_quote(word, i, &mut quote) {
        if let QuoteStep::Char { ch, .. } = step {
            if let Some(end) = skip_command_subst(word, i, quote) {
                i = end;
                continue;
            }
            if quote.is_none()
                && matches!(ch, '<' | '>' | '&')
                && redir_op_len(&word[i..]).is_some()
            {
                return &word[..i];
            }
        }
        i = step.next();
    }
    word
}

/// Returns `true` when `word` ends with an unquoted redirection operator that consumes the next
/// whitespace-delimited word as its target (including chained forms like `>a>` or `5s&>`).
fn word_needs_redir_target(word: &str) -> bool {
    let mut quote: Option<Quote> = None;
    let mut i = 0usize;
    while let Some(step) = step_bash_quote(word, i, &mut quote) {
        if let QuoteStep::Char { ch, .. } = step {
            if let Some(end) = skip_command_subst(word, i, quote) {
                i = end;
                continue;
            }
            if quote.is_none() && matches!(ch, '<' | '>' | '&') {
                if let Some(op_len) = redir_op_len(&word[i..]) {
                    if i + op_len == word.len() {
                        return true;
                    }
                    i += op_len;
                    continue;
                }
            }
        }
        i = step.next();
    }
    false
}

/// Returns `true` when `before` + `after` is a standalone redirection (no preceding argument word).
/// Note that bash `&>` / `&>>` cannot take an fd-number prefix, so `5&>out` is word `5` plus `&>out`.
fn is_standalone_redir(before: &str, after: &str) -> bool {
    before.is_empty() || (!after.starts_with('&') && before.bytes().all(|b| b.is_ascii_digit()))
}

/// Advances `i` past `words[*i]` and any chained redirection target words (e.g. `5s> out`,
/// `> out> out2`), locking `allow_locked` if `words[*i]` carries an unquoted redirection.
fn consume_word_and_redir(words: &[&str], i: &mut usize, allow_locked: &mut Option<usize>) -> bool {
    let Some(&w) = words.get(*i) else {
        return false;
    };
    let has_redir = split_before_unquoted_redir(w).len() < w.len();
    if has_redir {
        allow_locked.get_or_insert(*i);
    }
    let mut needs_target = has_redir && word_needs_redir_target(w);
    *i += 1;
    while needs_target {
        let Some(&target) = words.get(*i) else {
            break;
        };
        needs_target = word_needs_redir_target(target);
        *i += 1;
    }
    has_redir
}

/// Skips zero or more standalone redirections starting at `*i`, locking `allow_locked` and
/// returning whether any redirection was skipped.
fn skip_standalone_redirs(words: &[&str], i: &mut usize, allow_locked: &mut Option<usize>) -> bool {
    let mut skipped = false;
    while let Some(&w) = words.get(*i) {
        let before = split_before_unquoted_redir(w);
        if before.len() == w.len() || !is_standalone_redir(before, &w[before.len()..]) {
            break;
        }
        consume_word_and_redir(words, i, allow_locked);
        skipped = true;
    }
    skipped
}

/// Removes bash single/double/`$"..."` quotes and backslash escapes and decodes ANSI-C `$'...'`
/// spans while preserving UTF-8.
fn unquote_shell_word(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut quote: Option<Quote> = None;
    let mut i = 0usize;
    while i < word.len() {
        let prev_quote = quote;
        let Some(step) = step_bash_quote(word, i, &mut quote) else {
            break;
        };
        match step {
            QuoteStep::Opened {
                quote: Quote::AnsiSingle,
                next,
            } => {
                let (body, after, _) = scan_quoted_body(word, next, Quote::AnsiSingle);
                out.push_str(&decode_ansi_c_body(body));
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
                            out.push('\\');
                        }
                        out.push(ch);
                    }
                }
                i = next;
            }
            QuoteStep::DollarDollar { next } => {
                out.push_str("$$");
                i = next;
            }
            QuoteStep::Char { ch, next } => {
                if let Some(end) = skip_command_subst(word, i, prev_quote) {
                    out.push_str(&word[i..end]);
                    i = end;
                } else {
                    out.push(ch);
                    i = next;
                }
            }
        }
    }
    out
}

fn parse_shell_assignment_key(word_without_redir: &str) -> Option<&str> {
    let (raw_key, _) = word_without_redir.split_once('=')?;
    let key = raw_key.strip_suffix('+').unwrap_or(raw_key);
    let ident = match key.split_once('[') {
        Some((name, rest)) if rest.ends_with(']') => name,
        _ => key,
    };
    let mut bytes = ident.bytes();
    let first = bytes.next()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    bytes
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        .then_some(ident)
}

fn parse_env_arg_key(word_without_redir: &str) -> Option<String> {
    let unquoted = unquote_shell_word(word_without_redir);
    let (key, _) = unquoted.split_once('=')?;
    (!key.is_empty() && !key.contains('\0')).then(|| key.to_string())
}

fn reject_if_hijack_env(key: &str, has_allowlist: bool) -> Result<(), String> {
    if has_allowlist && is_hijack_env_key(key) {
        let clean = key.strip_suffix('+').unwrap_or(key);
        return Err(format!(
            "command overrides restricted environment variable '{clean}' under a command allowlist"
        ));
    }
    Ok(())
}

fn strict_short_cluster_takes_arg(
    wrapper: &str,
    flag: &str,
    no_arg_flags: &[char],
    arg_flags: &[char],
) -> Result<bool, String> {
    let short = flag.strip_prefix('-').unwrap_or(flag);
    let mut chars = short.chars().peekable();
    while let Some(ch) = chars.next() {
        if no_arg_flags.contains(&ch) {
            continue;
        }
        if arg_flags.contains(&ch) {
            return Ok(chars.peek().is_none());
        }
        return Err(format!(
            "{wrapper} option '{flag}' is not permitted under command policy"
        ));
    }
    Ok(false)
}

fn short_cluster_takes_arg(flag: &str, arg_flags: &[char]) -> bool {
    let Some(short) = flag.strip_prefix('-') else {
        return false;
    };
    if short.starts_with('-') {
        return false;
    }
    let mut chars = short.chars().peekable();
    while let Some(ch) = chars.next() {
        if arg_flags.contains(&ch) {
            return chars.peek().is_none();
        }
    }
    false
}

/// Validates an `env` flag against an exact allowlist (defeating `-S`/`--split-string`,
/// `-a`/`--argv0`, combined short flags such as `-iS`, and abbreviated GNU long options such as
/// `--split=cmd`) and returns whether it consumes the following word as its argument.
fn env_flag_takes_arg(flag: &str) -> Result<bool, String> {
    if let Some(long) = flag.strip_prefix("--") {
        let (name, has_val) = match long.split_once('=') {
            Some((n, _)) => (n, true),
            None => (long, false),
        };
        return match name {
            "ignore-environment" | "null" | "debug" | "list-signal-handling" | "help"
            | "version"
                if !has_val =>
            {
                Ok(false)
            }
            "unset" | "chdir" => Ok(!has_val),
            "block-signal" | "default-signal" | "ignore-signal" => Ok(false),
            _ => Err(format!(
                "env option '{flag}' is not permitted under command policy"
            )),
        };
    }
    strict_short_cluster_takes_arg("env", flag, &['i', '0', 'v'], &['u', 'C'])
}

/// Validates a `timeout` flag against an exact allowlist (handling combined short flags such as
/// `-vk`, `-vs`, `-fk`, `-vpk`, and `-vk1` and rejecting abbreviated GNU long options such as
/// `--kill` or `--sig`) and returns whether it consumes the following word as its argument.
fn timeout_flag_takes_arg(flag: &str) -> Result<bool, String> {
    if let Some(long) = flag.strip_prefix("--") {
        let (name, has_val) = match long.split_once('=') {
            Some((n, _)) => (n, true),
            None => (long, false),
        };
        return match name {
            "foreground" | "preserve-status" | "verbose" | "help" | "version" if !has_val => {
                Ok(false)
            }
            "kill-after" | "signal" => Ok(!has_val),
            _ => Err(format!(
                "timeout option '{flag}' is not permitted under command policy"
            )),
        };
    }
    strict_short_cluster_takes_arg("timeout", flag, &['f', 'p', 'v'], &['k', 's'])
}

fn priv_wrapper_flag_takes_arg(base: &str, tok: &str) -> bool {
    match base {
        "sudo" => {
            matches!(
                tok,
                "--user"
                    | "--group"
                    | "--close-from"
                    | "--chdir"
                    | "--host"
                    | "--prompt"
                    | "--role"
                    | "--chroot"
                    | "--type"
                    | "--command-timeout"
                    | "--other-user"
            ) || short_cluster_takes_arg(
                tok,
                &['u', 'g', 'C', 'D', 'h', 'p', 'r', 'R', 't', 'T', 'U'],
            )
        }
        "doas" => short_cluster_takes_arg(tok, &['u', 'C']),
        "exec" => short_cluster_takes_arg(tok, &['a']),
        _ => false,
    }
}

/// Validates a `nice` flag against an exact allowlist (preserving legacy numeric adjustments such
/// as `-10`, `-+5`, and `--5` while rejecting abbreviated GNU long options such as `--adj`) and
/// returns whether it consumes the following word as its argument.
fn nice_flag_takes_arg(flag: &str) -> Result<bool, String> {
    if let Some(rest) = flag.strip_prefix('-') {
        let digits = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(false);
        }
    }
    if let Some(long) = flag.strip_prefix("--") {
        let (name, has_val) = match long.split_once('=') {
            Some((n, _)) => (n, true),
            None => (long, false),
        };
        return match name {
            "help" | "version" if !has_val => Ok(false),
            "adjustment" => Ok(!has_val),
            _ => Err(format!(
                "nice option '{flag}' is not permitted under command policy"
            )),
        };
    }
    strict_short_cluster_takes_arg("nice", flag, &[], &['n'])
}

fn wrapper_flag_takes_arg(base: &str, flag: &str) -> Result<bool, String> {
    match base {
        "env" => env_flag_takes_arg(flag),
        "timeout" => timeout_flag_takes_arg(flag),
        "nice" => nice_flag_takes_arg(flag),
        "time" => {
            Ok(matches!(flag, "--format" | "--output") || short_cluster_takes_arg(flag, &['f', 'o']))
        }
        "sudo" | "doas" | "exec" => Ok(priv_wrapper_flag_takes_arg(base, flag)),
        _ => Ok(false),
    }
}

fn looks_like_timeout_duration(word: &str) -> bool {
    let u = unquote_shell_word(split_before_unquoted_redir(word));
    let rest = u.strip_prefix('+').unwrap_or(&u);
    let b = rest.as_bytes();
    if b.first().is_some_and(u8::is_ascii_digit)
        || (b.first() == Some(&b'.') && b.get(1).is_some_and(u8::is_ascii_digit))
    {
        return true;
    }
    let lower = rest.to_ascii_lowercase();
    let stem = lower.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(&lower);
    matches!(stem, "inf" | "infinity")
}

fn push_deny_view<'a>(deny_views: &mut Vec<Vec<&'a str>>, slice: &[&'a str]) {
    if slice.is_empty() {
        return;
    }
    let mut view = slice.to_vec();
    let mut stripped_parens = 0usize;
    let mut stripped_braces = 0usize;
    while let Some(mut first) = view.first().copied() {
        while let Some(ch) = first.chars().next() {
            match ch {
                '(' => stripped_parens += 1,
                '{' => stripped_braces += 1,
                '!' => {}
                _ => break,
            }
            first = &first[1..];
        }
        if first.is_empty() {
            view.remove(0);
        } else {
            view[0] = first;
            break;
        }
    }
    if stripped_parens > 0 || stripped_braces > 0 {
        while let Some(mut last) = view.last().copied() {
            while let Some(ch) = last.chars().next_back() {
                match ch {
                    ')' if stripped_parens > 0 => stripped_parens -= 1,
                    '}' if stripped_braces > 0 => stripped_braces -= 1,
                    ';' => {}
                    _ => break,
                }
                last = &last[..last.len() - 1];
            }
            if last.is_empty() {
                view.pop();
            } else {
                if let Some(slot) = view.last_mut() {
                    *slot = last;
                }
                break;
            }
        }
    }
    if !view.is_empty() && !deny_views.contains(&view) {
        deny_views.push(view);
    }
}

/// Parses a single shell segment with quote-aware, UTF-8-safe word splitting so command policy
/// rules cannot be bypassed via quoted/ANSI-C env assignments, `env -S`/`--split-string`/`--argv0`,
/// path-qualified wrappers, bare wrappers, `time` keyword prefixes, combined wrapper short flags,
/// or standalone/attached redirections.
pub(crate) fn parse_command_segment(
    raw_trimmed: &str,
    has_allowlist: bool,
) -> Result<ParsedCommandSegment<'_>, String> {
    let words = split_shell_words(raw_trimmed)?;
    if words.is_empty() {
        return Ok(ParsedCommandSegment {
            allow_words: None,
            deny_views: Vec::new(),
        });
    }
    let mut deny_views = Vec::new();
    push_deny_view(&mut deny_views, &words);

    let mut i = 0usize;
    let mut at_pipeline_start = true;
    let mut allow_shell_assigns = true;
    let mut in_env_args = false;
    let mut first_wrapper_idx: Option<usize> = None;
    let mut allow_locked: Option<usize> = None;

    while let Some(&w) = words.get(i) {
        // Skip standalone redirections (`>out rm`, `env >out FOO=1 rm`) only for deny inspection,
        // preserving `allow_shell_assigns` and `in_env_args` across redirections.
        if skip_standalone_redirs(&words, &mut i, &mut allow_locked) {
            at_pipeline_start = false;
            continue;
        }

        let before_redir = split_before_unquoted_redir(w);
        let has_redir = before_redir.len() < w.len();

        // After the bash `time` keyword, `!` may negate the timed pipeline (`time ! FOO=1 rm`,
        // `time !>out FOO=1 rm`). An attached redirection ends keyword position for subsequent `!`.
        if at_pipeline_start && before_redir == "!" {
            allow_locked.get_or_insert(i);
            if consume_word_and_redir(&words, &mut i, &mut allow_locked) {
                at_pipeline_start = false;
            }
            continue;
        }

        // Check `NAME=VALUE` assignments at shell command prefix (including after the bash `time`
        // keyword) or immediately after `env`/`sudo`.
        if in_env_args || allow_shell_assigns {
            let assign_key = if in_env_args {
                parse_env_arg_key(before_redir)
            } else {
                parse_shell_assignment_key(before_redir).map(str::to_string)
            };
            if let Some(key) = assign_key {
                reject_if_hijack_env(&key, has_allowlist)?;
                if !in_env_args
                    && before_redir
                        .split_once('=')
                        .is_some_and(|(raw_k, _)| raw_k.contains('['))
                {
                    // Lock allow-checking on subscripted assignments (`FOO[0]=a`) while still
                    // advancing past them for deny checks (bash warns and still runs the command).
                    allow_locked.get_or_insert(i);
                }
                at_pipeline_start = false;
                // `FOO=1>./out` is not a pure assignment: `consume_word_and_redir` locks
                // allow-checking here while advancing past the redirection for deny checks.
                consume_word_and_redir(&words, &mut i, &mut allow_locked);
                continue;
            }
            if !in_env_args {
                if let Some((raw_k, _)) = before_redir.split_once('=') {
                    if raw_k.starts_with("BASH_FUNC_") {
                        reject_if_hijack_env(raw_k, has_allowlist)?;
                    }
                }
            }
        }

        let unquoted = unquote_shell_word(before_redir);
        let base = unquoted.rsplit('/').next().unwrap_or(&unquoted);
        let is_cmd_wrapper = matches!(
            base,
            "env" | "command" | "builtin" | "nohup" | "nice" | "time" | "timeout"
        );
        let is_priv_wrapper = matches!(base, "sudo" | "doas" | "exec");
        if !is_cmd_wrapper && !is_priv_wrapper {
            push_deny_view(&mut deny_views, &words[i..]);
            break;
        }

        push_deny_view(&mut deny_views, &words[i..]);
        if is_cmd_wrapper && unquoted.contains('/') && has_allowlist {
            return Err(format!(
                "path-qualified wrapper '{unquoted}' is not permitted under a command allowlist"
            ));
        }
        if is_priv_wrapper || has_redir || w != unquoted {
            allow_locked.get_or_insert(i);
        }
        let is_time_keyword = at_pipeline_start && before_redir == "time";
        first_wrapper_idx.get_or_insert(i);
        let mut saw_flag_redir = consume_word_and_redir(&words, &mut i, &mut allow_locked);
        while i < words.len() {
            if skip_standalone_redirs(&words, &mut i, &mut allow_locked) {
                saw_flag_redir = true;
                continue;
            }
            let raw_flag = words[i];
            let flag_before = split_before_unquoted_redir(raw_flag);
            let flag = unquote_shell_word(flag_before);
            if flag == "--" {
                saw_flag_redir |= consume_word_and_redir(&words, &mut i, &mut allow_locked);
                break;
            }
            if base == "env" && flag == "-" {
                saw_flag_redir |= consume_word_and_redir(&words, &mut i, &mut allow_locked);
                continue;
            }
            if !flag.starts_with('-') || flag == "-" {
                break;
            }
            if base == "time" && flag != "-p" {
                allow_locked.get_or_insert(i);
            }
            let takes_arg = wrapper_flag_takes_arg(base, &flag)?;
            saw_flag_redir |= consume_word_and_redir(&words, &mut i, &mut allow_locked);
            if takes_arg {
                // Skip standalone redirections between a flag and its value (`env -u >out FOO rm`),
                // then consume the value and any attached redirection target (`env -u FOO> out rm`).
                saw_flag_redir |= skip_standalone_redirs(&words, &mut i, &mut allow_locked);
                if i < words.len() {
                    saw_flag_redir |= consume_word_and_redir(&words, &mut i, &mut allow_locked);
                }
            }
        }
        if base == "timeout" {
            // Skip standalone redirections after `--` (e.g. `timeout -- 5> out 1 rm`), then
            // consume the duration and any attached redirection target (`timeout 5s> out rm`).
            skip_standalone_redirs(&words, &mut i, &mut allow_locked);
            if words.get(i).is_some_and(|d| looks_like_timeout_duration(d)) {
                consume_word_and_redir(&words, &mut i, &mut allow_locked);
            }
        }
        if is_time_keyword {
            // Bash's `time` reserved word precedes a full pipeline/simple command, so shell
            // assignments (e.g. `time FOO=1 rm`, `time >out FOO=1 rm`) remain valid.
            allow_shell_assigns = true;
            at_pipeline_start = !saw_flag_redir;
            in_env_args = false;
        } else {
            allow_shell_assigns = false;
            at_pipeline_start = false;
            in_env_args = matches!(base, "env" | "sudo");
        }
    }

    let allow_idx = allow_locked
        .or_else(|| (i < words.len()).then_some(i))
        .or(first_wrapper_idx);
    let allow_words = allow_idx.map(|idx| words[idx..].to_vec());
    Ok(ParsedCommandSegment {
        allow_words,
        deny_views,
    })
}

/// Lexically normalizes an absolute path, clamping `..` at `/` (so `/../usr/bin/dd` becomes
/// `/usr/bin/dd`).
fn normalize_abs_lexical(path: &str) -> PathBuf {
    let mut out = PathBuf::from("/");
    for comp in Path::new(path).components() {
        match comp {
            Component::RootDir | Component::Prefix(_) | Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
        }
    }
    out
}

fn first_deny_command_word(words: &[&str]) -> Option<String> {
    let raw = words.first()?;
    let before_redir = split_before_unquoted_redir(raw);
    if before_redir.is_empty() {
        return None;
    }
    let unquoted = unquote_shell_word(before_redir);
    (!unquoted.is_empty()).then_some(unquoted)
}

pub(crate) fn command_matches_deny(words: &[&str], rule: &str) -> bool {
    let Some(word) = first_deny_command_word(words) else {
        return false;
    };
    if rule.starts_with('/') {
        word.starts_with('/') && normalize_abs_lexical(&word) == Path::new(rule)
    } else {
        word == rule || word.rsplit('/').next() == Some(rule)
    }
}

pub(crate) fn prefix_matches_deny(words: &[&str], rule: &str) -> bool {
    let rule = rule.trim();
    if words.is_empty() || rule.is_empty() {
        return false;
    }
    if prefix_matches(&words.join(" "), rule) {
        return true;
    }
    let Some(unquoted) = first_deny_command_word(words) else {
        return false;
    };
    let mut normalized = if rule.starts_with('/') && unquoted.starts_with('/') {
        normalize_abs_lexical(&unquoted)
            .to_string_lossy()
            .into_owned()
    } else if !rule.starts_with('/') {
        unquoted
            .rsplit('/')
            .next()
            .unwrap_or(&unquoted)
            .to_string()
    } else {
        unquoted
    };
    let mut skip_next = word_needs_redir_target(words[0]);
    for &part in &words[1..] {
        if skip_next {
            skip_next = word_needs_redir_target(part);
            continue;
        }
        let before = split_before_unquoted_redir(part);
        let has_redir = before.len() < part.len();
        if has_redir && word_needs_redir_target(part) {
            skip_next = true;
        }
        if has_redir && is_standalone_redir(before, &part[before.len()..]) {
            continue;
        }
        normalized.push(' ');
        normalized.push_str(&unquote_shell_word(before));
    }
    prefix_matches(&normalized, rule)
}

pub(crate) fn allow_prefix_matches(segment: &str, prefix: &str) -> bool {
    let p = prefix.trim();
    if p.is_empty() {
        return false;
    }
    if segment == p {
        return true;
    }
    let Some(rest) = segment.strip_prefix(p) else {
        return false;
    };
    rest.starts_with(char::is_whitespace)
        || rest.starts_with([';', '|', '&', ')', '}'])
        || (p.contains(' ') && rest.starts_with(['/', '=']))
}

fn check_command_prefixes(
    command: &str,
    allow_prefixes: &[String],
    deny_prefixes: &[String],
) -> Result<(), String> {
    let active_allows: Vec<&str> = allow_prefixes
        .iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect();
    let active_denies: Vec<&str> = deny_prefixes
        .iter()
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
        .collect();
    if active_allows.is_empty() && active_denies.is_empty() {
        return Ok(());
    }
    let has_allowlist = !active_allows.is_empty();
    visit_command_segments(command, &mut |raw_trimmed| {
        let parsed = parse_command_segment(raw_trimmed, has_allowlist)
            .map_err(|e| format!("SafeShell policy blocked command: {e}"))?;
        // For `deny_prefixes`, check every view (raw segment, each wrapper invocation, the
        // unwrapped command, and any command behind `sudo`/`doas`/`exec`), normalized for quotes,
        // basenames, and redirections. `allow_prefixes` intentionally checks ONLY `allow_words`
        // so `sudo git status` is never permitted by `allow_prefixes = ["git status"]`.
        for deny in &active_denies {
            if parsed
                .deny_views
                .iter()
                .any(|view| prefix_matches_deny(view, deny))
            {
                return Err(format!(
                    "SafeShell policy blocked command matching deny_prefixes entry '{deny}'"
                ));
            }
        }
        // `allow_words` is `None` only when every token in the segment was a pure `NAME=VALUE`
        // assignment (no wrappers, no redirections, and no restricted env override).
        let Some(allow_words) = parsed.allow_words.as_deref() else {
            return Ok(());
        };
        if has_allowlist {
            let joined = allow_words.join(" ");
            if !active_allows
                .iter()
                .any(|a| allow_prefix_matches(&joined, a))
            {
                return Err(format!(
                    "SafeShell policy blocked command '{joined}': does not match any allow_prefixes entry"
                ));
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn r1_p0_safe_shell_blocks_background_subst_and_subshell_prefix_bypasses() {
        let allows = vec!["git status".to_string()];
        let denies = vec!["rm".to_string()];

        for evil in [
            "git status & rm -rf /",
            "git status $(rm -rf /)",
            "git status \"$(rm -rf /)\"",
            "git status `rm -rf /`",
            "git status <(rm -rf /)",
            "git status >(rm -rf /)",
            "(rm -rf /)",
            "(((rm -rf /)))",
            "{ rm -rf /; }",
            "(sudo rm -rf /)",
            "git status && (rm -rf /)",
            "git status $(echo $(rm -rf /))",
        ] {
            assert!(
                check_command_prefixes(evil, &allows, &[]).is_err(),
                "allow_prefixes must reject: {evil}"
            );
            assert!(
                check_command_prefixes(evil, &[], &denies).is_err(),
                "deny_prefixes must reject: {evil}"
            );
        }

        // Unclosed / unparsed substitutions fail closed when `allow_prefixes` is non-empty.
        for malformed in ["git status $(rm -rf /", "git status `rm -rf /", "git status <(rm"] {
            assert!(
                check_command_prefixes(malformed, &allows, &[]).is_err(),
                "allow_prefixes must fail closed on unparsed substitution: {malformed}"
            );
        }

        // Legitimate commands (including fd redirections `2>&1` and allowed subshells) still pass.
        for good in [
            "git status",
            "git status --short 2>&1",
            "(git status)",
            "git status $(git status --short)",
        ] {
            check_command_prefixes(good, &allows, &denies)
                .unwrap_or_else(|e| panic!("expected '{good}' allowed, got: {e}"));
        }
    }

    #[test]
    fn ansi_c_lexer_segments_and_decodes_like_bash() {
        let (segs, subs, err) =
            split_prefix_segments_and_substitutions(r"true $'a\''; echo pwned; true \'");
        assert_eq!(err, None);
        assert!(subs.is_empty());
        assert_eq!(segs, [r"true $'a\''", "echo pwned", r"true \'"]);

        let (segs, _, err) = split_prefix_segments_and_substitutions(r"true $'a\\'; echo pwned");
        assert_eq!(err, None);
        assert_eq!(segs, [r"true $'a\\'", "echo pwned"]);

        // `$$` is the PID parameter, so `$$'a\'` stays POSIX single-quoted while `$$$'a\''` is ANSI-C.
        let (segs, _, err) =
            split_prefix_segments_and_substitutions(r"true $$'a\'; echo pwned; true # '");
        assert_eq!(err, None);
        assert_eq!(segs, [r"true $$'a\'", "echo pwned", "true"]);

        let (segs, _, err) =
            split_prefix_segments_and_substitutions(r"true $$$'a\''; echo pwned; true \'");
        assert_eq!(err, None);
        assert_eq!(segs, [r"true $$$'a\''", "echo pwned", r"true \'"]);

        // Inside `$(...)`, `$'a\')'` does not close the substitution early.
        let (segs, subs, err) =
            split_prefix_segments_and_substitutions(r"true $(true $'a\')'); echo pwned");
        assert_eq!(err, None);
        assert_eq!(subs, [r"true $'a\')'"]);
        assert_eq!(segs, [r"true $(true $'a\')')", "echo pwned"]);

        // Inside double quotes, `$'` is literal so `$(...)` still expands; inside `$'...'` it does not.
        let (_, subs, err) = split_prefix_segments_and_substitutions(r#"true "$'$(rm -rf /)'""#);
        assert_eq!(err, None);
        assert_eq!(subs, ["rm -rf /"]);
        let (_, subs, err) = split_prefix_segments_and_substitutions(r"true $'$(rm -rf /)'");
        assert_eq!(err, None);
        assert!(subs.is_empty());

        for unclosed in [
            r"echo $'abc",
            r"echo $'abc\",
            r"echo $'a\'",
            r"echo $'a\\\'",
            r"echo $'\c\'",
            r"echo 'a\''",
        ]
        {
            let (_, _, err) = split_prefix_segments_and_substitutions(unclosed);
            assert_eq!(err, Some("unclosed quote"), "expected unclosed for {unclosed}");
        }

        // ANSI-C decoding matches bash `ansicstr` (including octal mod 256, `\cx`, UTF-8, and NUL).
        assert_eq!(decode_ansi_c_body(r"a\'b\\c\n\t\e\E\?"), "a'b\\c\n\t\x1b\x1b?");
        assert_eq!(decode_ansi_c_body(r"\x72\x6d"), "rm");
        assert_eq!(decode_ansi_c_body(r"\162\155"), "rm");
        assert_eq!(decode_ansi_c_body(r"\562\555"), "rm");
        assert_eq!(decode_ansi_c_body(r"\0162"), "\x0e2");
        assert_eq!(decode_ansi_c_body(r"\u0072\U0000006d"), "rm");
        assert_eq!(decode_ansi_c_body(r"\xc3\xa9"), "é");
        assert_eq!(decode_ansi_c_body(r"\x41\x\z"), "A\\x\\z");
        assert_eq!(decode_ansi_c_body(r"\c"), "\\c");
        assert_eq!(decode_ansi_c_body(r"\ca\c?\c\\\c\'"), "\x01\x7f\x1c\x1c'");
        assert_eq!(unquote_shell_word(r"$'a\0b'c"), "ac");
        assert_eq!(unquote_shell_word(r#"$"rm""#), "rm");
        assert_eq!(
            split_shell_words(r"FOO=$'a\' cargo ' BAR=a\' echo pwned").unwrap(),
            [r"FOO=$'a\' cargo '", r"BAR=a\'", "echo", "pwned"]
        );

        // Substitution skipping stays aligned across word splitting, redirection scans, and unquoting.
        assert_eq!(
            split_before_unquoted_redir(r#"FOO="$(true '"')">"#),
            r#"FOO="$(true '"')""#
        );
        assert!(word_needs_redir_target(r#"FOO="$(true '"')">"#));
        assert!(word_needs_redir_target(r#"FOO="`true '"'`">"#));
        assert_eq!(
            unquote_shell_word(r#""FOO=$(true '"')""#),
            r#"FOO=$(true '"')"#
        );
        assert_eq!(
            split_shell_words("FOO=(a cargo b) echo pwned").unwrap(),
            ["FOO=(a cargo b)", "echo", "pwned"]
        );
        assert!(split_shell_words("FOO=(a").is_err());

        // Line-continuation stripping borrows on the fast path, joins split `$'`/`$$`/`$(`, and
        // preserves `\<newline>` inside `'...'`, `$'...'`, `#` comments, and after `\\`.
        assert!(matches!(strip_line_continuations("echo ok"), Cow::Borrowed(_)));
        assert_eq!(
            strip_line_continuations("true $\\\n\\\n'a\\''; echo pwned"),
            "true $'a\\''; echo pwned"
        );
        assert_eq!(strip_line_continuations("echo $\\\n$'a\\'"), "echo $$'a\\'");
        assert_eq!(strip_line_continuations("echo $'a\\\nb' 'c\\\nd'"), "echo $'a\\\nb' 'c\\\nd'");
        assert_eq!(strip_line_continuations("echo \"a\\\nb\""), "echo \"ab\"");
        assert_eq!(
            strip_line_continuations("echo \"$(echo $'a\\\nb')\""),
            "echo \"$(echo $'a\\\nb')\""
        );
        assert_eq!(strip_line_continuations("echo `echo 'a\\\nb'`"), "echo `echo 'ab'`");
        assert_eq!(strip_line_continuations("echo a\\\\\necho b"), "echo a\\\\\necho b");
        assert_eq!(strip_line_continuations("true # foo\\\necho b"), "true # foo\\\necho b");
    }
}
