//! Store-free validation for standing (`lifecycle = "standing"`) peer-runtime `[deploy.<name>]`
//! entries targeting composed `[agents.<id>]` profiles on `[contracts] agent_runtime = 1` plugins,
//! plus explicit-deployment cross-checks extracted from [`super::AgentCatalog`].

use super::{
    AgentCatalog, AgentRuntimeKind, AgentTypeId, DeployConfig, PoolBinding, PoolScope,
    RestartPolicy, RoleLifecycle, WorkspaceMode, TAG_PREFIX_ROLE, TAG_PREFIX_TYPE,
};
use crate::spawn::{INPROC_SCHEME, PROC_SCHEME};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Native/unmanaged `[agents.<id>].runtime` discriminators handled by `packages/swarm`.
pub const NATIVE_AGENT_RUNTIMES: &[&str] = &["imp", "exec", "endpoint"];

/// Identifiers reserved by Store principals, routing, or HTTP endpoints (`/api/agents/bulk`).
pub const RESERVED_AGENT_IDS: &[&str] = &[
    "admin",
    "agent",
    "all",
    "any",
    "auto",
    "bulk",
    "default",
    "editor",
    "human",
    "me",
    "new",
    "none",
    "null",
    "owner",
    "role",
    "root",
    "self",
    "store",
    "supervisor",
    "system",
    "unknown",
    "user",
];

const MAX_PEER_PRINCIPAL_LEN: usize = 64;
const MAX_CHANNEL_SCOPE_LEN: usize = 64;
const CHANNEL_PREFIX: &str = "channel:";
const PLUGIN_CHANNEL_PREFIX: &str = "imp::";

/// Validated metadata for a standing peer-runtime `[deploy.<name>]` entry supervised by
/// `packages/agents` (kept alongside [`DeployConfig`] so native struct literals remain unchanged).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerDeploySpec {
    pub name: String,
    pub agent_type: String,
    pub runtime: String,
    /// Bare canonical agent principal (Store actor ID is `agent:<principal>`).
    pub principal: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handles: Vec<String>,
    /// Normalized `channel:<slug>` scopes bound via `leads` edges.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leads: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub restart: RestartPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_grace_secs: Option<u64>,
}

/// Returns the trimmed peer `runtime` discriminator when `raw_cfg` is an `[agents.<id>]` table
/// whose `runtime` is a non-empty string outside [`NATIVE_AGENT_RUNTIMES`].
pub fn peer_runtime_of_agent_value(raw_cfg: &Value) -> Option<&str> {
    let rt = raw_cfg.as_object()?.get("runtime")?.as_str()?.trim();
    (!rt.is_empty() && !NATIVE_AGENT_RUNTIMES.contains(&rt)).then_some(rt)
}

/// Normalizes and validates a peer-runtime deployment principal (`"<id>"` or `"agent:<id>"`) to
/// its bare lowercase canonical identifier.
pub fn normalize_peer_principal(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("principal must be non-empty".into());
    }
    let bare = if let Some((prefix, rest)) = trimmed.split_once(':') {
        if prefix != "agent" {
            return Err(format!(
                "invalid principal '{raw}': expected bare '<id>' or 'agent:<id>' (got '{prefix}:')"
            ));
        }
        rest
    } else {
        trimmed
    };
    if bare.is_empty() || bare.len() > MAX_PEER_PRINCIPAL_LEN {
        return Err(format!(
            "invalid principal '{raw}': identifier must be 1..={MAX_PEER_PRINCIPAL_LEN} bytes"
        ));
    }
    let bytes = bare.as_bytes();
    let is_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if !is_alnum(bytes[0]) || !is_alnum(bytes[bytes.len() - 1]) {
        return Err(format!(
            "invalid principal '{raw}': must start and end with lowercase ASCII [a-z0-9]"
        ));
    }
    if !bytes.iter().all(|&b| is_alnum(b) || matches!(b, b'-' | b'_')) {
        return Err(format!(
            "invalid principal '{raw}': only lowercase ASCII [a-z0-9_-] are allowed"
        ));
    }
    if RESERVED_AGENT_IDS.contains(&bare)
        || matches!(bare, "agents" | "revoked" | "anonymous" | "external")
    {
        return Err(format!("principal '{bare}' is reserved"));
    }
    Ok(bare.to_string())
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    (s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &s[prefix.len()..])
}

/// Normalizes `"topic"`, `"#topic"`, `"channel:topic"`, or `"node:channel:topic"` to
/// `"channel:<slug>"` without collapsing non-`main` channels into `channel:main`.
pub fn normalize_peer_channel_scope(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    let s = s.strip_prefix("node:").unwrap_or(s).trim();
    let slug = match strip_prefix_ci(s, CHANNEL_PREFIX) {
        Some(rest) => rest,
        None => s.strip_prefix('#').unwrap_or(s),
    }
    .to_ascii_lowercase();
    let ident = slug.strip_prefix(PLUGIN_CHANNEL_PREFIX).unwrap_or(&slug);
    let valid = !slug.is_empty()
        && slug.len() <= MAX_CHANNEL_SCOPE_LEN
        && !ident.is_empty()
        && !ident.starts_with('-')
        && !ident.ends_with('-')
        && ident
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'));
    if !valid {
        return Err(format!(
            "invalid channel '{raw}': expected 1..={MAX_CHANNEL_SCOPE_LEN} byte [a-z0-9_-] or imp::<name> slug"
        ));
    }
    Ok(format!("{CHANNEL_PREFIX}{slug}"))
}

/// Validates one `[deploy.<name>].handles` entry for a standing peer-runtime deployment.
pub fn normalize_peer_handle(raw: &str, principal: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("invalid handle '{raw}': must be non-empty without whitespace"));
    }
    if let Some((prefix, rest)) = t.split_once(':') {
        match prefix {
            "role" => {
                AgentTypeId::parse(rest).map_err(|e| format!("invalid handle '{raw}': {e}"))?;
                if rest.ends_with('-')
                    || matches!(
                        rest,
                        "human"
                            | "store"
                            | "agent"
                            | "role"
                            | "external"
                            | "ephemeral"
                            | "retired"
                            | "offline"
                            | "paged_out"
                    )
                {
                    return Err(format!("invalid handle '{raw}': role '{rest}' is not allowed"));
                }
                Ok(format!("{TAG_PREFIX_ROLE}{rest}"))
            }
            "type" => {
                AgentTypeId::parse(rest).map_err(|e| format!("invalid handle '{raw}': {e}"))?;
                if rest.ends_with('-')
                    || matches!(rest, "ephemeral" | "retired" | "offline" | "paged_out")
                {
                    return Err(format!("invalid handle '{raw}': type '{rest}' is not allowed"));
                }
                Ok(format!("{TAG_PREFIX_TYPE}{rest}"))
            }
            "agent" => {
                if rest != principal {
                    return Err(format!(
                        "invalid handle '{raw}': must match deployment principal 'agent:{principal}'"
                    ));
                }
                Ok(format!("agent:{principal}"))
            }
            "leads" => Err(format!(
                "invalid handle '{raw}': declare channel bindings in 'leads = [...]' instead"
            )),
            _ => Err(format!(
                "invalid handle '{raw}': expected 'role:<id>', 'type:<id>', 'agent:{principal}', or bare alias"
            )),
        }
    } else {
        if t.contains('/') || t.ends_with('-') {
            return Err(format!("invalid handle '{raw}': bare alias must match [a-z][a-z0-9_-]*"));
        }
        AgentTypeId::parse(t).map_err(|e| format!("invalid handle '{raw}': {e}"))?;
        if matches!(
            t,
            "ephemeral"
                | "retired"
                | "offline"
                | "paged_out"
                | "human"
                | "actor"
                | "agent"
                | "agents"
                | "store"
        ) {
            return Err(format!("invalid handle '{raw}': reserved or non-standing handle"));
        }
        Ok(t.to_string())
    }
}

/// Parses and validates a standing peer-runtime `[deploy.<name>]` table (including peer-only
/// `leads` and `cwd` fields) while keeping [`DeployConfig`]'s field set unchanged.
pub fn parse_peer_deploy(
    name: &str,
    runtime: &str,
    raw_cfg: &Value,
) -> Result<(DeployConfig, PeerDeploySpec), String> {
    let label = format!("deploy.{name}");
    let mut map = raw_cfg
        .as_object()
        .cloned()
        .ok_or_else(|| format!("{label}: expected table"))?;

    let mut leads = Vec::new();
    if let Some(raw_leads) = map.remove("leads").filter(|v| !v.is_null()) {
        let arr = raw_leads
            .as_array()
            .ok_or_else(|| format!("{label}.leads: expected array of channel strings"))?;
        let mut seen = BTreeSet::new();
        for (i, item) in arr.iter().enumerate() {
            let s = item
                .as_str()
                .ok_or_else(|| format!("{label}.leads[{i}]: expected string"))?;
            let scope = normalize_peer_channel_scope(s)
                .map_err(|e| format!("{label}.leads[{i}]: {e}"))?;
            if seen.insert(scope.clone()) {
                leads.push(scope);
            }
        }
    }

    let explicit_cwd = match map.remove("cwd").filter(|v| !v.is_null()) {
        Some(v) => {
            let s = v.as_str().ok_or_else(|| format!("{label}.cwd: expected string"))?.trim();
            if s.is_empty() || s.contains('\0') {
                return Err(format!("{label}.cwd must be a non-empty path without NUL bytes"));
            }
            Some(PathBuf::from(s))
        }
        None => None,
    };

    let dep: DeployConfig = serde_json::from_value(Value::Object(map)).map_err(|e| e.to_string())?;
    dep.validate(name)?;
    let spec = validate_peer_deploy(name, runtime, &dep, leads, explicit_cwd)?;
    Ok((dep, spec))
}

fn validate_peer_deploy(
    name: &str,
    runtime: &str,
    dep: &DeployConfig,
    leads: Vec<String>,
    explicit_cwd: Option<PathBuf>,
) -> Result<PeerDeploySpec, String> {
    let label = format!("deploy.{name}");
    let rt = runtime.trim();
    if rt.is_empty() || NATIVE_AGENT_RUNTIMES.contains(&rt) {
        return Err(format!("{label}: '{runtime}' is not a peer agent_runtime id"));
    }
    if dep.lifecycle != RoleLifecycle::Standing {
        return Err(format!(
            "{label}: peer-runtime agent '{}' (runtime = '{rt}') requires lifecycle = 'standing' (got '{}')",
            dep.agent_type,
            dep.lifecycle.as_str()
        ));
    }
    if dep.binding != PoolBinding::Role {
        return Err(format!(
            "{label}: standing peer-runtime agent '{}' only supports binding = 'role' (got '{}')",
            dep.agent_type,
            dep.binding.as_str()
        ));
    }
    if dep.scope != PoolScope::Task {
        return Err(format!(
            "{label}: standing peer-runtime deployments cannot set scope = '{}'",
            dep.scope.as_str()
        ));
    }
    if dep.on_status.is_some() {
        return Err(format!(
            "{label}.on_status is not supported on standing peer-runtime deployments"
        ));
    }
    if let Some(scheme) = dep.target_scheme()? {
        if scheme == INPROC_SCHEME {
            return Err(format!(
                "{label}: peer-runtime agent '{}' (runtime = '{rt}') cannot use target = 'inproc://'",
                dep.agent_type
            ));
        }
        if scheme != PROC_SCHEME {
            return Err(format!(
                "{label}: peer-runtime agent '{}' only supports omitted target or target = 'proc://' (got '{scheme}://')",
                dep.agent_type
            ));
        }
    }
    if dep.max_forks > 0 {
        return Err(format!(
            "{label}: peer-runtime deployments do not support max_forks > 0 (got {})",
            dep.max_forks
        ));
    }
    if dep.supports_fork {
        return Err(format!(
            "{label}: peer-runtime deployments do not support supports_fork = true"
        ));
    }
    if let Some(mc) = dep.max_concurrent {
        if mc != 1 {
            return Err(format!(
                "{label}: standing peer-runtime deployments require max_concurrent = 1 (got {mc})"
            ));
        }
    }
    if !dep.config.is_empty() {
        return Err(format!(
            "{label}.config: inline imp config overrides are only supported for runtime = 'imp'"
        ));
    }
    if !dep.stores.is_empty() {
        return Err(format!(
            "{label}.stores is not supported on standing peer-runtime deployments"
        ));
    }
    if !dep.model_by_tag.is_empty() {
        return Err(format!(
            "{label}.model_by_tag is not supported on standing peer-runtime deployments"
        ));
    }
    if dep.id_prefix.is_some() {
        return Err(format!(
            "{label}.id_prefix is not supported on standing peer-runtime deployments"
        ));
    }
    if dep.sandbox.is_some() || dep.read_only {
        return Err(format!(
            "{label}: configure isolation and tool_policy on [agents.{}] instead of sandbox/read_only",
            dep.agent_type
        ));
    }

    let (ws_mode, ws_spec) = dep.resolved_workspace().map_err(|e| format!("{label}: {e}"))?;
    if ws_mode == Some(WorkspaceMode::Isolated) {
        return Err(format!(
            "{label}: standing peer-runtime deployments do not support workspace = 'isolated'; set cwd, workspace.source_cwd, or [agents.{}].isolation",
            dep.agent_type
        ));
    }
    let ws_cwd = match ws_spec {
        Some(spec) => {
            if spec.backend.is_some()
                || spec.name.is_some()
                || spec.base_rev.is_some()
                || spec.branch.is_some()
                || spec.fork
            {
                return Err(format!(
                    "{label}.workspace: standing peer-runtime deployments only support 'source_cwd' (no isolated provisioning fields)"
                ));
            }
            match spec.source_cwd {
                Some(p) => {
                    let s = p.to_string_lossy();
                    let t = s.trim();
                    if t.is_empty() || t.contains('\0') {
                        return Err(format!(
                            "{label}.workspace.source_cwd must be a non-empty path without NUL bytes"
                        ));
                    }
                    Some(PathBuf::from(t))
                }
                None => None,
            }
        }
        None => None,
    };
    let cwd = match (explicit_cwd, ws_cwd) {
        (Some(a), Some(b)) if a != b => {
            return Err(format!(
                "{label}: conflicting cwd ('{}') and workspace.source_cwd ('{}')",
                a.display(),
                b.display()
            ));
        }
        (Some(a), _) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };

    let principal = normalize_peer_principal(dep.principal.as_deref().unwrap_or(name))
        .map_err(|e| format!("{label}.principal: {e}"))?;
    let mut handles = Vec::with_capacity(dep.handles.len());
    let mut seen_handles = BTreeSet::new();
    for (i, raw_h) in dep.handles.iter().enumerate() {
        let h = normalize_peer_handle(raw_h, &principal)
            .map_err(|e| format!("{label}.handles[{i}]: {e}"))?;
        if seen_handles.insert(h.clone()) {
            handles.push(h);
        }
    }

    Ok(PeerDeploySpec {
        name: name.to_string(),
        agent_type: dep.agent_type.as_str().to_string(),
        runtime: rt.to_string(),
        principal,
        handles,
        leads,
        cwd,
        restart: dep.restart.clone().unwrap_or_default(),
        stop_grace_secs: dep.stop_grace_secs,
    })
}

pub(super) fn validate_explicit_deploys(
    catalog: &AgentCatalog,
    explicit_deploys: &BTreeSet<String>,
    path: &Path,
) -> Result<(), String> {
    let mut native_standing: BTreeMap<String, String> = BTreeMap::new();
    let mut peer_principals: BTreeMap<String, String> = BTreeMap::new();
    for name in explicit_deploys {
        let dep = &catalog.deployments[name];
        if let Some(spec) = catalog.peer_deployments.get(name) {
            if let Some(prev) = peer_principals.insert(spec.principal.clone(), name.clone()) {
                return Err(format!(
                    "invalid [deploy.{name}] in {}: duplicate standing principal 'agent:{}' (already claimed by [deploy.{prev}])",
                    path.display(),
                    spec.principal
                ));
            }
            continue;
        }
        if dep.lifecycle == RoleLifecycle::Standing {
            let raw_p = dep.principal.as_deref().unwrap_or(name).trim();
            let bare = raw_p.strip_prefix("agent:").unwrap_or(raw_p).to_ascii_lowercase();
            native_standing.entry(bare).or_insert_with(|| name.clone());
        }
        match catalog.agents.get(&dep.agent_type) {
            Some(entry) => {
                if !entry.is_root_visible() {
                    return Err(format!(
                        "invalid [deploy.{name}] in {}: agent type '{}' is private to '{}'",
                        path.display(),
                        dep.agent_type,
                        entry.lexical_parent.as_ref().map(AgentTypeId::as_str).unwrap_or("parent")
                    ));
                }
                let scheme = dep.target_scheme()?;
                if entry.config.runtime.kind() == AgentRuntimeKind::Exec
                    && scheme.as_deref() == Some(INPROC_SCHEME)
                {
                    return Err(format!(
                        "invalid [deploy.{name}] in {}: runtime = 'exec' agent '{}' cannot use target = 'inproc://'",
                        path.display(),
                        dep.agent_type
                    ));
                }
                if entry.config.runtime.kind() == AgentRuntimeKind::Endpoint
                    && matches!(
                        dep.binding,
                        PoolBinding::TaskClaim | PoolBinding::TaskReview | PoolBinding::GoalShepherd
                    )
                {
                    return Err(format!(
                        "invalid [deploy.{name}] in {}: runtime = 'endpoint' agent '{}' cannot use binding = '{}'",
                        path.display(),
                        dep.agent_type,
                        dep.binding.as_str()
                    ));
                }
            }
            None if dep.agent_type.is_builtin() => {}
            None => {
                return Err(format!(
                    "invalid [deploy.{name}] in {}: unknown agent type '{}'",
                    path.display(),
                    dep.agent_type
                ));
            }
        }
    }
    for (principal, peer_name) in &peer_principals {
        if let Some(native_name) = native_standing.get(principal) {
            return Err(format!(
                "invalid [deploy.{peer_name}] in {}: duplicate standing principal 'agent:{principal}' (already claimed by [deploy.{native_name}])",
                path.display()
            ));
        }
    }
    Ok(())
}
