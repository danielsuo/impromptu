//! URI parsing, validation, and `inproc://` query-parameter decoding for `Spawn`.

use super::{AGENT_SCHEME, INPROC_SCHEME, PROC_SCHEME, STDIO_SCHEME, UNIX_SCHEME};
use crate::process::validate_child_id;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

/// Lifetime scope of an `inproc://` forked actor relative to its parent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InprocLifetime {
    /// Cancelled automatically when the parent shuts down (default).
    #[default]
    ParentScoped,
    /// Independent cancellation token; outlives parent turn and parent shutdown until completion or
    /// explicit `agent_stop`.
    Detached,
}

/// Context inheritance mode for an `inproc://` forked actor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InprocForkMode {
    /// Copy-on-write fork inheriting the parent's warm model/provider connections, prompt-cache
    /// prefix, conversation history, tape branch, and plugin state (default).
    #[default]
    Warm,
    /// Fresh conversation history and prompt-cache prefix while still reusing warm model/provider
    /// connections, registered tools, and plugins.
    Cold,
}

/// State/Store attachment mode for an `inproc://` forked actor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InprocStateMode {
    /// Direct in-process `Store` handle re-scoped to the child principal (`agent:<child>`) with
    /// zero socket/serialization overhead (default).
    #[default]
    SharedInproc,
    /// Authenticated `core::rpc` `Store` client bound to the child's minted HMAC token.
    Rpc,
}

/// Filesystem workspace isolation mode for an `inproc://` forked actor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InprocWorkspaceMode {
    /// Share the parent's working directory without mutating process cwd (default).
    #[default]
    Inherit,
    /// Provision an isolated Git worktree via `workspace_create(backend="git_worktree")` and bind
    /// the child's per-`Context` `workspace_cwd`.
    Worktree,
    /// Provision an isolated directory clone via `workspace_create(backend="tempdir", fork=true)`
    /// and bind the child's per-`Context` `workspace_cwd`.
    Clone,
}

/// Configurable orthogonal dimensions for `inproc://<name>` actors.
///
/// Defaults match fast, safe in-process subagents:
/// `{ lifetime: ParentScoped, fork_mode: Warm, state_mode: SharedInproc, workspace: Inherit, strip_role_tools: true }`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct InprocOptions {
    #[serde(default)]
    pub lifetime: InprocLifetime,
    #[serde(default)]
    pub fork_mode: InprocForkMode,
    #[serde(default)]
    pub state_mode: InprocStateMode,
    #[serde(default)]
    pub workspace: InprocWorkspaceMode,
    #[serde(default = "default_true")]
    pub strip_role_tools: bool,
}

impl Default for InprocOptions {
    fn default() -> Self {
        Self {
            lifetime: InprocLifetime::ParentScoped,
            fork_mode: InprocForkMode::Warm,
            state_mode: InprocStateMode::SharedInproc,
            workspace: InprocWorkspaceMode::Inherit,
            strip_role_tools: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PartialInprocOptions {
    lifetime: Option<InprocLifetime>,
    fork_mode: Option<InprocForkMode>,
    state_mode: Option<InprocStateMode>,
    workspace: Option<InprocWorkspaceMode>,
    strip_role_tools: Option<bool>,
}

impl PartialInprocOptions {
    pub(super) fn parse(query: &str) -> Result<Self, String> {
        if query.is_empty() {
            return Err("invalid inproc:// query string: empty query after '?'".into());
        }
        let mut out = Self::default();
        for pair in query.split('&') {
            if pair.is_empty() {
                return Err(format!("invalid inproc:// query string '?{query}': empty parameter"));
            }
            let Some((k, v)) = pair.split_once('=') else {
                return Err(format!(
                    "invalid inproc:// query parameter '{pair}': expected 'key=value'"
                ));
            };
            match k {
                "lifetime" => {
                    if out.lifetime.is_some() {
                        return Err("duplicate inproc:// query parameter 'lifetime'".into());
                    }
                    out.lifetime = Some(match v {
                        "parent_scoped" => InprocLifetime::ParentScoped,
                        "detached" => InprocLifetime::Detached,
                        _ => {
                            return Err(format!(
                                "invalid inproc:// lifetime '{v}': expected 'parent_scoped' or 'detached'"
                            ));
                        }
                    });
                }
                "fork_mode" => {
                    if out.fork_mode.is_some() {
                        return Err("duplicate inproc:// query parameter 'fork_mode'".into());
                    }
                    out.fork_mode = Some(match v {
                        "warm" => InprocForkMode::Warm,
                        "cold" => InprocForkMode::Cold,
                        _ => {
                            return Err(format!(
                                "invalid inproc:// fork_mode '{v}': expected 'warm' or 'cold'"
                            ));
                        }
                    });
                }
                "state_mode" => {
                    if out.state_mode.is_some() {
                        return Err("duplicate inproc:// query parameter 'state_mode'".into());
                    }
                    out.state_mode = Some(match v {
                        "shared_inproc" => InprocStateMode::SharedInproc,
                        "rpc" => InprocStateMode::Rpc,
                        _ => {
                            return Err(format!(
                                "invalid inproc:// state_mode '{v}': expected 'shared_inproc' or 'rpc'"
                            ));
                        }
                    });
                }
                "workspace" => {
                    if out.workspace.is_some() {
                        return Err("duplicate inproc:// query parameter 'workspace'".into());
                    }
                    out.workspace = Some(match v {
                        "inherit" => InprocWorkspaceMode::Inherit,
                        "worktree" => InprocWorkspaceMode::Worktree,
                        "clone" => InprocWorkspaceMode::Clone,
                        _ => {
                            return Err(format!(
                                "invalid inproc:// workspace '{v}': expected 'inherit', 'worktree', or 'clone'"
                            ));
                        }
                    });
                }
                "strip_role_tools" => {
                    if out.strip_role_tools.is_some() {
                        return Err(
                            "duplicate inproc:// query parameter 'strip_role_tools'".into(),
                        );
                    }
                    out.strip_role_tools = Some(match v {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => {
                            return Err(format!(
                                "invalid inproc:// strip_role_tools '{v}': expected 'true' or 'false'"
                            ));
                        }
                    });
                }
                _ => {
                    return Err(format!(
                        "unknown inproc:// query parameter '{k}' (expected lifetime, fork_mode, state_mode, workspace, or strip_role_tools)"
                    ));
                }
            }
        }
        Ok(out)
    }

    pub(super) fn apply_with_override(
        self,
        default_base: InprocOptions,
        explicit: Option<InprocOptions>,
    ) -> Result<InprocOptions, String> {
        let base = explicit.unwrap_or(default_base);
        if let Some(exp) = explicit {
            if let Some(v) = self.lifetime {
                if v != exp.lifetime {
                    return Err("conflicting inproc 'lifetime' between URI query and options".into());
                }
            }
            if let Some(v) = self.fork_mode {
                if v != exp.fork_mode {
                    return Err(
                        "conflicting inproc 'fork_mode' between URI query and options".into(),
                    );
                }
            }
            if let Some(v) = self.state_mode {
                if v != exp.state_mode {
                    return Err(
                        "conflicting inproc 'state_mode' between URI query and options".into(),
                    );
                }
            }
            if let Some(v) = self.workspace {
                if v != exp.workspace {
                    return Err(
                        "conflicting inproc 'workspace' between URI query and options".into(),
                    );
                }
            }
            if let Some(v) = self.strip_role_tools {
                if v != exp.strip_role_tools {
                    return Err(
                        "conflicting inproc 'strip_role_tools' between URI query and options"
                            .into(),
                    );
                }
            }
        }
        Ok(InprocOptions {
            lifetime: self.lifetime.unwrap_or(base.lifetime),
            fork_mode: self.fork_mode.unwrap_or(base.fork_mode),
            state_mode: self.state_mode.unwrap_or(base.state_mode),
            workspace: self.workspace.unwrap_or(base.workspace),
            strip_role_tools: self.strip_role_tools.unwrap_or(base.strip_role_tools),
        })
    }
}

impl InprocOptions {
    /// Parses an `inproc://<name>?<query>` query string strictly (failing closed on unknown keys).
    pub fn parse_query(query: &str) -> Result<Self, String> {
        PartialInprocOptions::parse(query)?.apply_with_override(Self::default(), None)
    }
}

/// Parsed, validated actor endpoint / spawn target URI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParsedTargetUri {
    /// `inproc://<principal>[?lifetime=...&fork_mode=...&state_mode=...&workspace=...&strip_role_tools=...]`
    Inproc {
        principal: String,
        options: InprocOptions,
        uri: String,
    },
    /// `proc://<principal>` or `proc://localhost/<principal>`
    Proc {
        principal: String,
        uri: String,
    },
    /// `stdio://<cmd>[?arg=...&name=<principal>]` or `stdio:///abs/path/to/cmd`
    Stdio {
        program: String,
        args: Vec<String>,
        principal: Option<String>,
        uri: String,
    },
    /// `unix:///abs/path/to.sock`
    Unix {
        path: PathBuf,
        uri: String,
    },
    /// `agent://<principal>`
    Agent {
        principal: String,
        uri: String,
    },
    /// Any other validated RFC 3986 `<scheme>://<authority>[/<path>][?<query>]` URI
    /// (e.g. `http(s)://...`, `ui://<id>`, `human://<id>`, `ssh://[user@]<host>/<name>`).
    Other {
        scheme: String,
        authority: String,
        path: String,
        query: Option<String>,
        uri: String,
    },
}

impl ParsedTargetUri {
    pub fn scheme(&self) -> &str {
        match self {
            Self::Inproc { .. } => INPROC_SCHEME,
            Self::Proc { .. } => PROC_SCHEME,
            Self::Stdio { .. } => STDIO_SCHEME,
            Self::Unix { .. } => UNIX_SCHEME,
            Self::Agent { .. } => AGENT_SCHEME,
            Self::Other { scheme, .. } => scheme.as_str(),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Inproc { uri, .. }
            | Self::Proc { uri, .. }
            | Self::Stdio { uri, .. }
            | Self::Unix { uri, .. }
            | Self::Agent { uri, .. }
            | Self::Other { uri, .. } => uri.as_str(),
        }
    }

    /// Canonical actor endpoint URI (strips transient spawn query args on `inproc://`).
    pub fn canonical_endpoint(&self) -> String {
        match self {
            Self::Inproc { principal, .. } => format!("{INPROC_SCHEME}://{principal}"),
            Self::Proc { principal, .. } => format!("{PROC_SCHEME}://{principal}"),
            Self::Agent { principal, .. } => format!("{AGENT_SCHEME}://{principal}"),
            Self::Stdio { uri, .. } | Self::Unix { uri, .. } | Self::Other { uri, .. } => {
                uri.clone()
            }
        }
    }

    /// Best-effort principal inferred from the URI when not explicitly supplied.
    pub fn inferred_principal(&self) -> Option<String> {
        match self {
            Self::Inproc { principal, .. }
            | Self::Proc { principal, .. }
            | Self::Agent { principal, .. } => Some(principal.clone()),
            Self::Stdio { principal, .. } => principal.clone(),
            Self::Unix { path, .. } => path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|s| validate_child_id(s).ok()),
            Self::Other { authority, path, .. } => {
                if let Some(seg) = path.rsplit('/').find(|s| !s.is_empty()) {
                    if let Ok(id) = validate_child_id(seg) {
                        return Some(id);
                    }
                }
                if path.trim_matches('/').is_empty() {
                    let host_part = authority.rsplit('@').next().unwrap_or(authority);
                    let bare = strip_host_port(host_part).ok().map(|(h, _)| h)?;
                    return validate_child_id(bare).ok();
                }
                None
            }
        }
    }
}

fn percent_decode_str(raw: &str, label: &str) -> Result<String, String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(format!("invalid percent-encoding in {label} '{raw}'"));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3])
                .map_err(|_| format!("invalid percent-encoding in {label} '{raw}'"))?;
            let val = u8::from_str_radix(hex, 16)
                .map_err(|_| format!("invalid percent-encoding '%{hex}' in {label} '{raw}'"))?;
            if val == 0 {
                return Err(format!("forbidden NUL byte in {label} '{raw}'"));
            }
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| format!("non-UTF-8 percent-encoding in {label} '{raw}'"))
}

fn strip_host_port(host_port: &str) -> Result<(&str, Option<u16>), String> {
    if host_port.is_empty() {
        return Err("missing host".into());
    }
    if let Some(rest) = host_port.strip_prefix('[') {
        let Some((ipv6, tail)) = rest.split_once(']') else {
            return Err(format!("unclosed IPv6 literal in '{host_port}'"));
        };
        if ipv6.is_empty() {
            return Err("empty IPv6 literal".into());
        }
        if tail.is_empty() {
            return Ok((ipv6, None));
        }
        let Some(port_str) = tail.strip_prefix(':') else {
            return Err(format!("invalid authority suffix '{tail}' in '{host_port}'"));
        };
        let port = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("invalid port '{port_str}' in '{host_port}'"))?;
        return Ok((ipv6, Some(port)));
    }
    if let Some((host, port_str)) = host_port.rsplit_once(':') {
        if host.contains(':') {
            return Err(format!("unbracketed IPv6 literal in '{host_port}'"));
        }
        if host.is_empty() {
            return Err(format!("missing host before ':{port_str}'"));
        }
        let port = port_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| format!("invalid port '{port_str}' in '{host_port}'"))?;
        return Ok((host, Some(port)));
    }
    Ok((host_port, None))
}

fn validate_authority(authority: &str, uri: &str) -> Result<(), String> {
    if authority.is_empty() {
        return Err(format!("invalid endpoint URI '{uri}': missing authority/host"));
    }
    let host_port = match authority.split_once('@') {
        Some((user, rest)) => {
            if user.is_empty() || user.starts_with('-') || rest.contains('@') {
                return Err(format!("invalid endpoint URI '{uri}': malformed userinfo"));
            }
            rest
        }
        None => authority,
    };
    let (host, _) = strip_host_port(host_port)
        .map_err(|e| format!("invalid endpoint URI '{uri}': {e}"))?;
    if host.starts_with('-') {
        return Err(format!("invalid endpoint URI '{uri}': host must not start with '-'"));
    }
    Ok(())
}

fn parse_stdio_parts(
    body: &str,
    query: Option<&str>,
    uri: &str,
) -> Result<(String, Vec<String>, Option<String>), String> {
    let program = percent_decode_str(body, "stdio:// command")?;
    let trimmed = program.trim();
    if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'/') {
        return Err(format!("invalid stdio:// URI '{uri}': missing command"));
    }
    if trimmed.starts_with('-') {
        return Err(format!("invalid stdio:// URI '{uri}': leading '-' forbidden"));
    }
    if trimmed.contains('/') && !trimmed.starts_with('/') {
        return Err(format!(
            "invalid stdio:// URI '{uri}': relative command path '{trimmed}' forbidden (use stdio://<command> or stdio:///abs/path)"
        ));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
    {
        return Err(format!("invalid stdio:// URI '{uri}': '.' and '..' path segments forbidden"));
    }
    if let Some(fname) = Path::new(trimmed).file_name().and_then(|s| s.to_str()) {
        if fname.starts_with('-') {
            return Err(format!("invalid stdio:// URI '{uri}': command name must not start with '-'"));
        }
    } else {
        return Err(format!("invalid stdio:// URI '{uri}': invalid command path"));
    }
    let mut args = Vec::new();
    let mut principal = None;
    if let Some(q) = query {
        if q.is_empty() {
            return Err(format!("invalid stdio:// URI '{uri}': empty query after '?'"));
        }
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                return Err(format!(
                    "invalid stdio:// query parameter '{pair}' in '{uri}': expected 'key=value'"
                ));
            };
            match k {
                "arg" => args.push(percent_decode_str(v, "stdio:// arg")?),
                "name" => {
                    if principal.is_some() {
                        return Err(format!("invalid stdio:// URI '{uri}': duplicate 'name'"));
                    }
                    principal = Some(validate_child_id(&percent_decode_str(v, "stdio:// name")?)?);
                }
                _ => {
                    return Err(format!(
                        "invalid stdio:// URI '{uri}': unknown query parameter '{k}' (expected 'arg' or 'name')"
                    ));
                }
            }
        }
    }
    Ok((trimmed.to_string(), args, principal))
}

/// Extracts and lowercases the RFC-3986 scheme of `<scheme>://<rest>`
/// (`ALPHA *( ALPHA / DIGIT / "+" / "-" / "." )`), returning `None` if absent or malformed.
pub fn parse_emit_scheme(raw: &str) -> Option<String> {
    let (raw_scheme, _) = raw.split_once("://")?;
    let mut bytes = raw_scheme.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.')) {
        return None;
    }
    Some(raw_scheme.to_ascii_lowercase())
}

fn parse_inproc_uri(
    s: &str,
    body: &str,
    query: Option<&str>,
    frag: Option<&str>,
) -> Result<ParsedTargetUri, String> {
    if frag.is_some() {
        return Err(format!("invalid inproc:// URI '{s}': '#' fragments are forbidden"));
    }
    let name = body.strip_suffix('/').unwrap_or(body);
    let principal =
        validate_child_id(name).map_err(|e| format!("invalid inproc:// URI '{s}': {e}"))?;
    let options = match query {
        Some(q) => {
            InprocOptions::parse_query(q).map_err(|e| format!("invalid inproc:// URI '{s}': {e}"))?
        }
        None => InprocOptions::default(),
    };
    let uri = match query {
        Some(q) => format!("{INPROC_SCHEME}://{principal}?{q}"),
        None => format!("{INPROC_SCHEME}://{principal}"),
    };
    Ok(ParsedTargetUri::Inproc { principal, options, uri })
}

fn parse_proc_uri(
    s: &str,
    body: &str,
    query: Option<&str>,
    frag: Option<&str>,
) -> Result<ParsedTargetUri, String> {
    if frag.is_some() || query.is_some() {
        return Err(format!(
            "invalid proc:// URI '{s}': query strings and fragments are forbidden"
        ));
    }
    let trimmed = body.strip_suffix('/').unwrap_or(body);
    let name = match trimmed.split_once('/') {
        None => trimmed,
        Some((host, sub)) if host.eq_ignore_ascii_case("localhost") => sub,
        Some((host, _)) => {
            return Err(format!(
                "invalid proc:// URI '{s}': unsupported host '{host}' (expected proc://<name> or proc://localhost/<name>)"
            ));
        }
    };
    let principal =
        validate_child_id(name).map_err(|e| format!("invalid proc:// URI '{s}': {e}"))?;
    Ok(ParsedTargetUri::Proc { uri: format!("{PROC_SCHEME}://{principal}"), principal })
}

fn parse_unix_uri(
    s: &str,
    body: &str,
    query: Option<&str>,
    frag: Option<&str>,
    normalized: String,
) -> Result<ParsedTargetUri, String> {
    if frag.is_some() || query.is_some() {
        return Err(format!(
            "invalid unix:// URI '{s}': query strings and fragments are forbidden"
        ));
    }
    if !body.starts_with('/') || body.bytes().all(|b| b == b'/') {
        return Err(format!(
            "invalid unix:// URI '{s}': expected absolute socket path 'unix:///path/to.sock'"
        ));
    }
    let decoded = percent_decode_str(body, "unix:// path")?;
    let path = PathBuf::from(&decoded);
    if path.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err(format!(
            "invalid unix:// URI '{s}': '..' path traversal is forbidden"
        ));
    }
    Ok(ParsedTargetUri::Unix { path, uri: normalized })
}

fn parse_agent_scheme_uri(
    s: &str,
    body: &str,
    query: Option<&str>,
    frag: Option<&str>,
) -> Result<ParsedTargetUri, String> {
    if frag.is_some() || query.is_some() {
        return Err(format!(
            "invalid agent:// URI '{s}': query strings and fragments are forbidden"
        ));
    }
    let name = body.strip_suffix('/').unwrap_or(body);
    let principal =
        validate_child_id(name).map_err(|e| format!("invalid agent:// URI '{s}': {e}"))?;
    Ok(ParsedTargetUri::Agent { uri: format!("{AGENT_SCHEME}://{principal}"), principal })
}

fn parse_human_or_ui_uri(
    s: &str,
    scheme: String,
    body: &str,
    query: Option<&str>,
    frag: Option<&str>,
    normalized: String,
) -> Result<ParsedTargetUri, String> {
    if frag.is_some() {
        return Err(format!("invalid {scheme}:// URI '{s}': '#' fragments are forbidden"));
    }
    let target = body.strip_suffix('/').unwrap_or(body);
    if target.is_empty()
        || target.starts_with('-')
        || target.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!("invalid {scheme}:// URI '{s}': invalid target '{target}'"));
    }
    let (authority, path) = match target.split_once('/') {
        Some((a, p)) => (a.to_string(), format!("/{p}")),
        None => (target.to_string(), String::new()),
    };
    Ok(ParsedTargetUri::Other {
        scheme,
        authority,
        path,
        query: query.map(str::to_string),
        uri: normalized,
    })
}

/// Parses and validates a canonical actor endpoint or spawn target URI, failing closed on empty
/// strings, missing/invalid RFC 3986 schemes, whitespace/control chars, missing hosts/paths, and
/// malformed scheme-specific targets or query parameters.
pub fn parse_target_uri(raw: &str) -> Result<ParsedTargetUri, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("invalid endpoint URI '': must not be empty".into());
    }
    if s.bytes().any(|b| b <= b' ' || b == 0x7f) {
        return Err(format!(
            "invalid endpoint URI '{s}': whitespace and control characters are forbidden"
        ));
    }
    let Some(scheme) = parse_emit_scheme(s) else {
        return Err(format!(
            "invalid endpoint URI '{s}': expected '<scheme>://<target>' with RFC 3986 scheme"
        ));
    };
    let rest = &s[scheme.len() + 3..];
    let normalized = format!("{scheme}://{rest}");
    let (before_frag, frag) = match rest.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (rest, None),
    };
    let (body, query) = match before_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (before_frag, None),
    };
    if body.is_empty() {
        return Err(format!(
            "invalid endpoint URI '{s}': missing target after '{scheme}://'"
        ));
    }

    match scheme.as_str() {
        INPROC_SCHEME => parse_inproc_uri(s, body, query, frag),
        PROC_SCHEME => parse_proc_uri(s, body, query, frag),
        STDIO_SCHEME => {
            if frag.is_some() {
                return Err(format!("invalid stdio:// URI '{s}': '#' fragments are forbidden"));
            }
            let (program, args, principal) = parse_stdio_parts(body, query, s)?;
            Ok(ParsedTargetUri::Stdio { program, args, principal, uri: normalized })
        }
        UNIX_SCHEME => parse_unix_uri(s, body, query, frag, normalized),
        AGENT_SCHEME => parse_agent_scheme_uri(s, body, query, frag),
        "human" | "ui" => parse_human_or_ui_uri(s, scheme, body, query, frag, normalized),
        _ => {
            let (authority, path) = match body.split_once('/') {
                Some((a, p)) => (a, format!("/{p}")),
                None => (body, String::new()),
            };
            validate_authority(authority, s)?;
            Ok(ParsedTargetUri::Other {
                scheme,
                authority: authority.to_string(),
                path,
                query: query.map(str::to_string),
                uri: normalized,
            })
        }
    }
}

/// Validates and canonicalizes an actor endpoint URI string (e.g. `inproc://worker1`,
/// `proc://worker1`, `stdio:///usr/bin/cat`, `unix:///tmp/agent.sock`, `https://host/events`,
/// `ui://dashboard`, `ssh://host/worker1`).
pub fn validate_endpoint_uri(raw: &str) -> Result<String, String> {
    parse_target_uri(raw).map(|p| p.as_str().to_string())
}

/// Validates a bare URI scheme configured as `[spawn].default_scheme` (e.g. `"inproc"`, `"proc"`).
pub fn validate_default_scheme(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let probe = format!("{trimmed}://probe");
    let scheme = parse_emit_scheme(&probe).ok_or_else(|| {
        format!("invalid default_scheme '{raw}': expected valid RFC 3986 scheme (e.g. 'inproc' or 'proc')")
    })?;
    if scheme.len() != trimmed.len() || matches!(scheme.as_str(), AGENT_SCHEME | UNIX_SCHEME) {
        return Err(format!(
            "invalid default_scheme '{raw}': expected spawn scheme such as 'inproc' or 'proc'"
        ));
    }
    Ok(scheme)
}

/// Parses `agent://<principal>` (or bare `<principal>`) into a validated principal.
pub fn parse_agent_uri(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("agent://")
        .unwrap_or(trimmed)
        .trim_end_matches('/');
    validate_child_id(rest)
}
