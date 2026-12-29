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
use crate::shell_guard::{guard_kill_command, protected_process_pids, strip_cmd_wrappers};
use crate::Shell;
use impromptu_core::{Context, Func, Output, Plugin};
use impromptu_core::annotate_contract;
use impromptu_core::tool::DoorClass;
use impromptu_core::agent::ToolCall;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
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

fn prefix_matches(segment: &str, prefix: &str) -> bool {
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

/// Splits a shell command into top-level command segments on unquoted `;`, `\n`, `|`, `||`, `|&`,
/// `&&`, and single background `&` (preserving fd redirections `>&`, `<&`, `&>`, `&>>`), while also
/// extracting embedded command/process substitutions (`$(...)`, `` `...` ``, `<(...)`, `>(...)`)
/// — including `$(...)` and `` `...` `` inside double quotes — and marking any unclosed
/// substitution or quote so prefix checks fail closed.
pub(crate) fn split_prefix_segments_and_substitutions(
    src: &str,
) -> (Vec<String>, Vec<String>, Option<&'static str>) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut segs: Vec<String> = Vec::new();
    let mut subs: Vec<String> = Vec::new();
    let mut unparsed: Option<&'static str> = None;
    let mut cur_start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut paren_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i = (i + 2).min(len);
            continue;
        }
        if in_double {
            if b == b'"' {
                in_double = false;
                i += 1;
                continue;
            }
            if b == b'$' && i + 1 < len && bytes[i + 1] == b'(' {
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
            if b == b'`' {
                if let Some((body, end)) = extract_backtick(src, i) {
                    subs.push(body);
                    i = end;
                    continue;
                } else {
                    unparsed = Some("unclosed backtick command substitution");
                    break;
                }
            }
            i += 1;
            continue;
        }

        // Unquoted state:
        match b {
            b'\'' => {
                in_single = true;
                i += 1;
            }
            b'"' => {
                in_double = true;
                i += 1;
            }
            b'#' if i == cur_start || bytes[i - 1].is_ascii_whitespace() => {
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
            b'$' if i + 1 < len && bytes[i + 1] == b'(' => {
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
            b'`' => {
                if let Some((body, end)) = extract_backtick(src, i) {
                    subs.push(body);
                    i = end;
                } else {
                    unparsed = Some("unclosed backtick command substitution");
                    break;
                }
            }
            b'<' | b'>' if i + 1 < len && bytes[i + 1] == b'(' => {
                if let Some((body, end)) = extract_paren_group(src, i + 1) {
                    subs.push(body);
                    i = end;
                } else {
                    unparsed = Some("unclosed process substitution");
                    break;
                }
            }
            b'(' => {
                paren_depth += 1;
                i += 1;
            }
            b')' => {
                paren_depth = paren_depth.saturating_sub(1);
                i += 1;
            }
            b'{' if (i == cur_start
                || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b';' | b'|' | b'&' | b'('))
                && i + 1 < len
                && bytes[i + 1].is_ascii_whitespace() =>
            {
                brace_depth += 1;
                i += 1;
            }
            b'}' if brace_depth > 0
                && (i == cur_start
                    || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b';')) =>
            {
                brace_depth -= 1;
                i += 1;
            }
            b';' | b'\n' if paren_depth == 0 && brace_depth == 0 => {
                let seg = src[cur_start..i].trim();
                if !seg.is_empty() {
                    segs.push(seg.to_string());
                }
                i += 1;
                cur_start = i;
            }
            b'|' if paren_depth == 0 && brace_depth == 0 => {
                let seg = src[cur_start..i].trim();
                if !seg.is_empty() {
                    segs.push(seg.to_string());
                }
                i += if i + 1 < len && matches!(bytes[i + 1], b'|' | b'&') { 2 } else { 1 };
                cur_start = i;
            }
            b'&' if paren_depth == 0 && brace_depth == 0 => {
                let prev = if i > 0 { Some(bytes[i - 1]) } else { None };
                let next = if i + 1 < len { Some(bytes[i + 1]) } else { None };
                // Exclude fd redirections: `2>&1`, `>&2`, `<&0`, `&>file`, `&>>file`.
                let is_redir = matches!(prev, Some(b'>' | b'<')) || matches!(next, Some(b'>'));
                if is_redir {
                    i += 1;
                } else {
                    let seg = src[cur_start..i].trim();
                    if !seg.is_empty() {
                        segs.push(seg.to_string());
                    }
                    i += if next == Some(b'&') { 2 } else { 1 };
                    cur_start = i;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    if unparsed.is_none() {
        if in_single || in_double {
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
    let len = bytes.len();
    if open_idx >= len || bytes[open_idx] != b'(' {
        return None;
    }
    let mut depth = 1usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut i = open_idx + 1;
    while i < len {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                in_single = false;
            }
            i += 1;
            continue;
        }
        if b == b'\\' {
            i = (i + 2).min(len);
            continue;
        }
        if in_double {
            if b == b'"' {
                in_double = false;
            } else if b == b'$' && i + 1 < len && bytes[i + 1] == b'(' {
                let (_, end) = extract_dollar_paren(src, i)?;
                i = end;
                continue;
            } else if b == b'`' {
                let (_, end) = extract_backtick(src, i)?;
                i = end;
                continue;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => in_single = true,
            b'"' => in_double = true,
            b'`' => {
                let (_, end) = extract_backtick(src, i)?;
                i = end;
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((src[open_idx + 1..i].to_string(), i + 1));
                }
            }
            _ => {}
        }
        i += 1;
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

fn check_command_prefixes_depth(
    command: &str,
    active_allows: &[&str],
    active_denies: &[&str],
    depth: u8,
) -> Result<(), String> {
    if depth > 16 {
        return Err(
            "SafeShell policy blocked command: excessive command/subshell nesting depth".into(),
        );
    }
    let (segs, subs, unparsed) = split_prefix_segments_and_substitutions(command);
    if let Some(reason) = unparsed {
        if !active_allows.is_empty() || !active_denies.is_empty() {
            return Err(format!(
                "SafeShell policy blocked command with unparseable shell syntax ({reason})"
            ));
        }
    }

    // Recursively validate every `$(...)`, `` `...` ``, `<(...)`, and `>(...)` substitution body.
    for sub in &subs {
        if sub.trim().is_empty() {
            continue;
        }
        check_command_prefixes_depth(sub, active_allows, active_denies, depth + 1)?;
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
                check_command_prefixes_depth(inner, active_allows, active_denies, depth + 1)?;
            }
            continue;
        }
        // Strip any remaining leading subshell/group/negation delimiters and shell compound
        // keywords (`if`/`then`/`elif`/`else`/`while`/`until`/`do`) before and after wrapper
        // stripping (covers `(rm -rf /) > out`, `(sudo rm -rf /)`, `{ rm -rf /; } > out`,
        // `(((rm -rf /)))`, `! (rm -rf /)`, and `if true; then rm -rf /; fi`).
        let mut ungrouped = s.trim_start_matches(['(', '{', '!', ' ', '\t']);
        loop {
            let next = strip_leading_compound_keyword(ungrouped);
            let next = next.trim_start_matches(['(', '{', '!', ' ', '\t']);
            if next.len() == ungrouped.len() {
                break;
            }
            ungrouped = next;
        }
        let raw_trimmed = ungrouped.trim().trim_end_matches([')', '}', ';']).trim();
        if matches!(raw_trimmed, "" | "fi" | "done" | "esac") {
            continue;
        }
        let mut stripped = strip_cmd_wrappers(ungrouped);
        while let Some(first) = stripped.first().copied() {
            if matches!(first, "(" | "{" | "!") {
                stripped.remove(0);
            } else if let Some(rest) = first
                .strip_prefix('(')
                .or_else(|| first.strip_prefix('{'))
            {
                if rest.is_empty() {
                    stripped.remove(0);
                } else {
                    stripped[0] = rest;
                }
            } else {
                break;
            }
        }
        let joined = stripped.join(" ");
        let trimmed = joined.trim().trim_end_matches([')', '}', ';']).trim();
        if trimmed.is_empty() {
            continue;
        }
        // For `deny_prefixes`, check the raw segment (e.g. `deny = ["sudo"]` or `deny = ["env"]`),
        // the wrapper-stripped command, AND any command behind `sudo`/`doas`/`exec` privilege/exec
        // wrappers (e.g. `(sudo rm -rf /)` or `sudo -u root rm -rf /` with `deny = ["rm"]`).
        // `allow_prefixes` intentionally checks ONLY `trimmed` so `sudo git status` is never
        // permitted by `allow_prefixes = ["git status"]`.
        let priv_stripped = strip_priv_and_cmd_wrappers(trimmed);
        for deny in active_denies {
            if prefix_matches(raw_trimmed, deny)
                || prefix_matches(trimmed, deny)
                || (!priv_stripped.is_empty() && prefix_matches(&priv_stripped, deny))
            {
                return Err(format!(
                    "SafeShell policy blocked command matching deny_prefixes entry '{deny}'"
                ));
            }
        }
        if !active_allows.is_empty() && !active_allows.iter().any(|a| prefix_matches(trimmed, a)) {
            return Err(format!(
                "SafeShell policy blocked command '{trimmed}': does not match any allow_prefixes entry"
            ));
        }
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

/// Unwraps `sudo`, `doas`, `exec`, and nested `env`/`command`/`timeout`/... wrappers so
/// `deny_prefixes` cannot be bypassed by `(sudo rm -rf /)`, `sudo -u root rm -rf /`, or `exec rm`.
fn strip_priv_and_cmd_wrappers(seg: &str) -> String {
    let mut cur = seg.trim().to_string();
    for _ in 0..8 {
        let stripped = strip_cmd_wrappers(&cur);
        let Some(&first) = stripped.first() else {
            return String::new();
        };
        let base = first.rsplit('/').next().unwrap_or(first);
        if !matches!(base, "sudo" | "doas" | "exec") {
            return stripped.join(" ");
        }
        let mut i = 1usize;
        while let Some(&tok) = stripped.get(i) {
            if tok == "--" {
                i += 1;
                break;
            }
            if !tok.starts_with('-') {
                break;
            }
            let takes_arg = match base {
                "sudo" => matches!(
                    tok,
                    "-u" | "--user"
                        | "-g"
                        | "--group"
                        | "-C"
                        | "--close-from"
                        | "-D"
                        | "--chdir"
                        | "-h"
                        | "--host"
                        | "-p"
                        | "--prompt"
                        | "-r"
                        | "--role"
                        | "-R"
                        | "--chroot"
                        | "-t"
                        | "--type"
                        | "-T"
                        | "--command-timeout"
                        | "-U"
                        | "--other-user"
                ),
                "doas" => matches!(tok, "-u" | "-C"),
                "exec" => matches!(tok, "-a"),
                _ => false,
            };
            i += 1 + usize::from(takes_arg && i + 1 < stripped.len());
        }
        let next = stripped[i..]
            .join(" ")
            .trim()
            .trim_start_matches(['(', '{', '!', ' ', '\t'])
            .trim_end_matches([')', '}', ';'])
            .trim()
            .to_string();
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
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
    check_command_prefixes_depth(command, &active_allows, &active_denies, 0)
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
}
