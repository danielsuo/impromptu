//! Live read-only `net:<domain>` grant lookup against the Store `tool_grants` table,
//! strict domain normalization/matching, single-use `allow_once` consumption, and structured
//! `[safe_shell:network_blocked]` escalation diagnostics.
//!
//! `plugins/services` remains the sole owner and writer of `tool_grants`. This module never writes
//! to the Store, never declares a duplicate ORM table schema, and never pulls in SQLite
//! (`impromptu_store` stays on `default = []`).

pub use crate::net_hosts::{
    extract_command_net_targets, scrub_command_preview, CommandNetTargets,
};
use crate::contract::TOOL_RUN_SHELL_COMMAND;
use crate::net_hosts::{detect_network_isolation_failure, is_loopback_host};
use crate::{run_shell_policy_check, POLICY_CHECK_TIMEOUT};
use impromptu_core::config::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::env_or_process;
use impromptu_store::{
    is_human_principal, is_memory_target, is_noop_target, is_remote_store_target,
    resolve_shared_store_socket_path, Filter, OrderBy, RowData, RpcStoreBackend, Store,
    StoreOpenParams, TableQuery, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_ENV,
};
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use url::Url;

pub const SAFE_SHELL_NETWORK_BLOCKED_PREFIX: &str = "[safe_shell:network_blocked]";
pub(crate) const TOOL_REQUEST_TOOL_ACCESS: &str = "request_tool_access";
pub(crate) const NET_BLOCKED_MANDATORY_MARKER: &str = "require_network_namespace=true";
pub(crate) const NET_BLOCKED_DENY_MARKER: &str = "explicit deny grant";
pub(crate) const NET_BLOCKED_NO_HOST_MARKER: &str = "no literal target host could be verified";

const TOOL_GRANTS_TABLE: &str = "tool_grants";
const MAX_DNS_HOST_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const MAX_HINT_HOSTS: usize = 8;
const MAX_HINT_HOST_LIST_CHARS: usize = 384;

fn is_strict_subdomain(host: &str, suffix: &str) -> bool {
    !suffix.is_empty()
        && host.len() > suffix.len() + 1
        && host.ends_with(suffix)
        && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
}

fn validate_ascii_dns_host(raw: &str, is_wildcard: bool, original: &str) -> Result<String, String> {
    let host = raw.strip_suffix('.').unwrap_or(raw);
    let max_len = if is_wildcard {
        MAX_DNS_HOST_LEN - 2
    } else {
        MAX_DNS_HOST_LEN
    };
    if host.is_empty() {
        return Err(format!("invalid net target '{original}': host cannot be empty"));
    }
    if host.len() > max_len {
        return Err(format!(
            "invalid net target '{original}': host exceeds {MAX_DNS_HOST_LEN} bytes"
        ));
    }
    let mut label_count = 0usize;
    let mut last_label = "";
    for label in host.split('.') {
        if label.is_empty() {
            return Err(format!(
                "invalid net target '{original}': host contains an empty label"
            ));
        }
        if label.len() > MAX_DNS_LABEL_LEN {
            return Err(format!(
                "invalid net target '{original}': label exceeds {MAX_DNS_LABEL_LEN} bytes"
            ));
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err(format!(
                "invalid net target '{original}': label cannot start or end with '-'"
            ));
        }
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return Err(format!(
                "invalid net target '{original}': host contains invalid characters"
            ));
        }
        label_count += 1;
        last_label = label;
    }
    if last_label.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "invalid net target '{original}': top-level label cannot be all-numeric"
        ));
    }
    if is_wildcard && label_count < 2 {
        return Err(format!(
            "invalid net target '{original}': wildcard suffix must have at least two labels"
        ));
    }
    Ok(host.to_ascii_lowercase())
}

fn normalize_dns_host_via_url(
    raw_host: &str,
    is_wildcard: bool,
    original: &str,
) -> Result<String, String> {
    let stripped = raw_host.strip_suffix('.').unwrap_or(raw_host);
    if stripped.is_empty() || stripped.starts_with('.') || stripped.ends_with('.') {
        return Err(format!(
            "invalid net target '{original}': malformed or empty host label"
        ));
    }
    let url = Url::parse(&format!("http://{stripped}"))
        .map_err(|_| format!("invalid net target '{original}': malformed host"))?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!("invalid net target '{original}': malformed host"));
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| format!("invalid net target '{original}': missing host"))?;
    if host_str.starts_with('[') || host_str.parse::<IpAddr>().is_ok() {
        return Err(format!(
            "invalid net target '{original}': malformed host or non-canonical IP literal"
        ));
    }
    validate_ascii_dns_host(host_str, is_wildcard, original)
}

fn normalize_http_url_host(trimmed: &str) -> Result<String, String> {
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "invalid net target: malformed URL".to_string())?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err("invalid net target: only http:// and https:// URLs are accepted".into());
    }
    let first_delim = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let raw_auth = &rest[..first_delim];
    if raw_auth.contains('\\') {
        return Err("invalid net target: backslash is not allowed in URL authority".into());
    }
    if raw_auth.is_empty() {
        return Err("invalid net target: missing URL host".into());
    }
    if raw_auth.contains('@') {
        return Err("invalid net target: URL userinfo is not allowed".into());
    }
    if raw_auth.contains(['*', '?', '%']) {
        return Err(
            "invalid net target: wildcards and percent-encoding are not allowed in URL host".into(),
        );
    }
    let url = Url::parse(trimmed).map_err(|_| "invalid net target: malformed URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("invalid net target: only http:// and https:// URLs are accepted".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("invalid net target: URL userinfo is not allowed".into());
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| "invalid net target: missing URL host".to_string())?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let ip = inner
            .parse::<Ipv6Addr>()
            .map_err(|_| "invalid net target: malformed IPv6 host".to_string())?;
        return Ok(ip.to_string());
    }
    if let Ok(ip) = host_str.parse::<Ipv4Addr>() {
        let raw_host = raw_auth.split(':').next().unwrap_or("");
        if raw_host.parse::<Ipv4Addr>().is_err() {
            return Err("invalid net target: non-canonical IPv4 literal".into());
        }
        return Ok(ip.to_string());
    }
    validate_ascii_dns_host(host_str, false, host_str)
}

/// Validates and normalizes a `net:<domain>` grant target into a canonical lowercase/IDNA DNS host,
/// bracket-free IPv4/IPv6 literal, or multi-label `*.<suffix>` wildcard (`>= 2` labels).
pub fn normalize_net_grant_target(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("invalid net target: whitespace and control characters are not allowed".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("invalid net target: target cannot be empty".into());
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err("invalid net target: whitespace and control characters are not allowed".into());
    }
    if trimmed.contains("://") {
        return normalize_http_url_host(trimmed);
    }
    if trimmed.contains('@') {
        return Err("invalid net target: userinfo is not allowed".into());
    }
    if trimmed.contains(['/', '\\', '#']) {
        return Err(format!(
            "invalid net target '{trimmed}': bare host cannot include a path or fragment"
        ));
    }
    if trimmed.contains(['?', '[', ']', '%']) {
        return Err(format!(
            "invalid net target '{trimmed}': glob characters, brackets, and percent-encoding are not allowed"
        ));
    }
    if trimmed == "*" {
        return Err("invalid net target '*': bare wildcard is not allowed".into());
    }
    if let Some(suffix) = trimmed.strip_prefix("*.") {
        if suffix.contains('*') {
            return Err(format!(
                "invalid net target '{trimmed}': only a single leading '*.' wildcard is allowed"
            ));
        }
        if suffix.contains(':') || suffix.parse::<IpAddr>().is_ok() {
            return Err(format!(
                "invalid net target '{trimmed}': wildcard cannot target an IP literal or port"
            ));
        }
        let norm_suffix = normalize_dns_host_via_url(suffix, true, trimmed)?;
        return Ok(format!("*.{norm_suffix}"));
    }
    if trimmed.contains('*') {
        return Err(format!(
            "invalid net target '{trimmed}': only a leading '*.<suffix>' wildcard is allowed"
        ));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if trimmed.contains(':') {
        return Err(format!(
            "invalid net target '{trimmed}': unexpected ':' (use a bare host, IP literal, or http(s):// URL)"
        ));
    }
    normalize_dns_host_via_url(trimmed, false, trimmed)
}

fn clean_url_host(url: &Url) -> Option<String> {
    let host_str = url.host_str()?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner.parse::<Ipv6Addr>().ok().map(|ip| ip.to_string());
    }
    let clean = host_str.trim_end_matches('.').to_ascii_lowercase();
    (!clean.is_empty()).then_some(clean)
}

fn extract_host_for_deny(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    if !trimmed.contains("://")
        && trimmed.starts_with("*.")
        && !trimmed.contains(['@', '/', '\\', '?', '#'])
    {
        if let Ok(norm) = normalize_net_grant_target(trimmed) {
            return Some(norm);
        }
        let clean = trimmed.trim_end_matches('.').to_ascii_lowercase();
        return (clean.len() > 2).then_some(clean);
    }
    if trimmed.contains("://") {
        let url = Url::parse(trimmed).ok()?;
        return clean_url_host(&url);
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(ip.to_string());
    }
    let url = Url::parse(&format!("http://{trimmed}")).ok()?;
    clean_url_host(&url)
}

/// Returns `true` when an active `net:` allow grant pattern strictly covers `target`.
/// `*.example.com` matches strict subdomains only, never the apex `example.com`.
pub fn net_grant_covers_target(grant_pattern: &str, target: &str) -> bool {
    let Ok(pat) = normalize_net_grant_target(grant_pattern) else {
        return false;
    };
    let Ok(tgt) = normalize_net_grant_target(target) else {
        return false;
    };
    if pat == tgt {
        return true;
    }
    let Some(pat_suffix) = pat.strip_prefix("*.") else {
        return false;
    };
    if let Some(tgt_suffix) = tgt.strip_prefix("*.") {
        return tgt_suffix == pat_suffix || is_strict_subdomain(tgt_suffix, pat_suffix);
    }
    tgt.parse::<IpAddr>().is_err() && is_strict_subdomain(&tgt, pat_suffix)
}

/// Returns `true` when a `net:` deny pattern (including broad operator rules such as `*` and
/// `*.tld`) matches or overlaps `raw_target`. Fails closed (`true`) on unparseable targets.
pub fn net_deny_matches_target(pattern: &str, raw_target: &str) -> bool {
    let pat = match normalize_net_grant_target(pattern) {
        Ok(norm) => norm,
        Err(_) => pattern.trim().trim_end_matches('.').to_ascii_lowercase(),
    };
    if pat.is_empty() {
        return false;
    }
    let Some(host) = extract_host_for_deny(raw_target) else {
        return true;
    };
    if let Some(pat_suffix) = pat
        .strip_prefix("*.")
        .filter(|s| !s.contains(['*', '?', '[']))
    {
        if let Some(tgt_suffix) = host.strip_prefix("*.") {
            return tgt_suffix == pat_suffix
                || is_strict_subdomain(tgt_suffix, pat_suffix)
                || is_strict_subdomain(pat_suffix, tgt_suffix);
        }
        return is_strict_subdomain(&host, pat_suffix);
    }
    if let Some(tgt_suffix) = host.strip_prefix("*.") {
        if is_strict_subdomain(&pat, tgt_suffix) {
            return true;
        }
    }
    impromptu_turn::glob_match(&pat, &host)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NetGrantEffect {
    Allow,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NetGrantRow {
    pub(crate) id: String,
    pub(crate) pattern: String,
    pub(crate) effect: NetGrantEffect,
    pub(crate) one_shot: bool,
    pub(crate) created_at: i64,
}

fn parse_net_scope_pattern(scope: &str) -> Option<&str> {
    let (kind, rest) = scope.trim().split_once(':')?;
    let val = rest.trim();
    if val.is_empty() {
        return None;
    }
    matches!(kind.trim().to_ascii_lowercase().as_str(), "net" | "domain").then_some(val)
}

pub(crate) fn decode_net_grant_row(
    row: &RowData,
    now_ms: i64,
) -> Result<Option<NetGrantRow>, String> {
    if row.get_bool_lenient("revoked")? {
        return Ok(None);
    }
    let expires_at = if row.columns.contains_key("expires_at") {
        row.get::<Option<i64>>("expires_at")?
    } else {
        None
    };
    if expires_at.is_some_and(|exp| exp <= now_ms) {
        return Ok(None);
    }
    let scope: String = row.get("scope")?;
    let Some(pattern) = parse_net_scope_pattern(&scope) else {
        return Ok(None);
    };
    let id: String = row.get("id")?;
    if id.trim().is_empty() {
        return Err("tool_grants row has empty id".into());
    }
    let effect_raw: String = row.get("effect")?;
    let effect = match effect_raw.trim().to_ascii_lowercase().as_str() {
        "allow" => NetGrantEffect::Allow,
        "deny" => NetGrantEffect::Deny,
        other => return Err(format!("invalid tool_grants effect '{other}'")),
    };
    if effect == NetGrantEffect::Allow {
        let granted_by: String = row.get("granted_by")?;
        if !is_human_principal(&granted_by) {
            return Ok(None);
        }
    }
    let one_shot = if row.columns.contains_key("one_shot") {
        row.get_bool_lenient("one_shot")?
    } else {
        false
    };
    let created_at: i64 = row.get("created_at")?;
    Ok(Some(NetGrantRow {
        id,
        pattern: pattern.to_string(),
        effect,
        one_shot,
        created_at,
    }))
}

fn principal_query_keys(principal: &str) -> Vec<String> {
    let p = principal.trim();
    if p.is_empty() {
        return Vec::new();
    }
    let mut keys = vec![p.to_string()];
    if let Some(bare) = p.strip_prefix("agent:") {
        if !bare.is_empty() {
            keys.push(bare.to_string());
        }
    } else if !p.contains(':') {
        keys.push(format!("agent:{p}"));
    }
    keys
}

fn query_active_net_grants(store: &Store, principal: &str) -> Result<Vec<NetGrantRow>, String> {
    let keys = principal_query_keys(principal);
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let now_ms = store.now_ms();
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for key in keys {
        let query = TableQuery::new()
            .filter(Filter::eq("revoked", false))
            .filter(Filter::eq("principal", key))
            .order_by(OrderBy::asc("created_at"));
        let rows = store.raw_table_query(TOOL_GRANTS_TABLE, query)?;
        for row in &rows {
            if let Some(grant) = decode_net_grant_row(row, now_ms)? {
                if seen.insert(grant.id.clone()) {
                    out.push(grant);
                }
            }
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

/// Outcome of checking active `net:<domain>` grants for a single shell invocation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetGrantDecision {
    pub lifted: bool,
    pub consumed_grant_ids: Vec<String>,
    pub denied_hosts: BTreeSet<String>,
    pub unapproved_hosts: BTreeSet<String>,
    pub ambiguous: bool,
    pub mandatory: bool,
}

impl NetGrantDecision {
    pub(crate) fn mandatory(ambiguous: bool) -> Self {
        Self {
            ambiguous,
            mandatory: true,
            ..Self::default()
        }
    }

    fn fail_closed(hosts: &BTreeSet<String>, ambiguous: bool) -> Self {
        Self {
            unapproved_hosts: hosts.clone(),
            ambiguous,
            ..Self::default()
        }
    }
}

fn evaluate_grant_rows(
    hosts: &BTreeSet<String>,
    grants: &[NetGrantRow],
    consumed: &Mutex<BTreeSet<String>>,
    can_lift: bool,
    ambiguous: bool,
) -> NetGrantDecision {
    if hosts.is_empty() {
        return NetGrantDecision {
            ambiguous,
            ..NetGrantDecision::default()
        };
    }
    let mut denied_hosts = BTreeSet::new();
    for host in hosts {
        if grants
            .iter()
            .any(|g| g.effect == NetGrantEffect::Deny && net_deny_matches_target(&g.pattern, host))
        {
            denied_hosts.insert(host.clone());
        }
    }

    let mut unapproved_hosts = BTreeSet::new();
    let mut chosen_one_shot = BTreeSet::new();
    let mut guard = lock_or_recover(consumed);
    for host in hosts {
        if denied_hosts.contains(host) {
            continue;
        }
        let has_session = grants.iter().any(|g| {
            g.effect == NetGrantEffect::Allow
                && !g.one_shot
                && net_grant_covers_target(&g.pattern, host)
        });
        if has_session {
            continue;
        }
        let already_chosen = grants.iter().any(|g| {
            g.effect == NetGrantEffect::Allow
                && g.one_shot
                && chosen_one_shot.contains(&g.id)
                && net_grant_covers_target(&g.pattern, host)
        });
        if already_chosen {
            continue;
        }
        if let Some(pick) = grants.iter().find(|g| {
            g.effect == NetGrantEffect::Allow
                && g.one_shot
                && !guard.contains(&g.id)
                && net_grant_covers_target(&g.pattern, host)
        }) {
            chosen_one_shot.insert(pick.id.clone());
        } else {
            unapproved_hosts.insert(host.clone());
        }
    }

    if can_lift && !ambiguous && denied_hosts.is_empty() && unapproved_hosts.is_empty() {
        for id in &chosen_one_shot {
            guard.insert(id.clone());
        }
        return NetGrantDecision {
            lifted: true,
            consumed_grant_ids: chosen_one_shot.into_iter().collect(),
            denied_hosts,
            unapproved_hosts,
            ambiguous: false,
            mandatory: false,
        };
    }

    NetGrantDecision {
        lifted: false,
        consumed_grant_ids: Vec::new(),
        denied_hosts,
        unapproved_hosts,
        ambiguous,
        mandatory: false,
    }
}

fn discover_socket_for_target(target: &str) -> Option<PathBuf> {
    if is_memory_target(target) || is_noop_target(target) || is_remote_store_target(target) {
        return None;
    }
    let path_str = target.strip_prefix("sqlite://").unwrap_or(target);
    if path_str.is_empty() || path_str.contains("://") {
        return None;
    }
    let sock = resolve_shared_store_socket_path(Path::new(path_str));
    sock.exists().then_some(sock)
}

/// Lazy, read-only `tool_grants` client and in-process `allow_once` consumption tracker.
///
/// Cloning shares the cached RPC connection and consumed `one_shot` grant ID set so single-use
/// grants remain spent across concurrent calls and `config/reload`.
#[derive(Clone, Default)]
pub struct NetGrantResolver {
    injected_store: Option<Store>,
    store_socket: Option<PathBuf>,
    store_target: Option<String>,
    host_principal: Option<String>,
    cached_rpc_store: Arc<Mutex<Option<Store>>>,
    consumed_one_shot_grants: Arc<Mutex<BTreeSet<String>>>,
}

impl std::fmt::Debug for NetGrantResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetGrantResolver")
            .field("has_injected_store", &self.injected_store.is_some())
            .field("store_socket", &self.store_socket)
            .field("store_target", &self.store_target)
            .field("host_principal", &self.host_principal)
            .field(
                "consumed_one_shot_count",
                &lock_or_recover(&self.consumed_one_shot_grants).len(),
            )
            .finish()
    }
}

impl NetGrantResolver {
    /// Builds a resolver backed by an injected in-process [`Store`].
    pub fn with_store(store: Store) -> Self {
        Self {
            injected_store: Some(store),
            ..Self::default()
        }
    }

    /// Sets the fallback trusted host principal (used when `ctx.trusted()["principal"]` is absent).
    pub fn with_host_principal(mut self, principal: impl Into<String>) -> Self {
        let p = principal.into();
        self.host_principal = opt_trimmed(Some(&p));
        self
    }

    /// Builds a resolver from OOP `hello.host` metadata and the plugin bootstrap environment.
    pub fn from_host_and_env(
        host_principal: Option<&str>,
        host_store_target: Option<&str>,
        env: &BTreeMap<String, String>,
    ) -> Self {
        let store_socket = env_or_process(env, STORE_SOCKET_ENV)
            .and_then(|s| opt_trimmed(Some(&s)))
            .map(PathBuf::from);
        let store_target = opt_trimmed(host_store_target)
            .or_else(|| {
                env_or_process(env, STORE_BACKEND_ENV_TARGET)
                    .and_then(|s| opt_trimmed(Some(&s)))
            })
            .or_else(|| {
                env_or_process(env, "IMP_STORE_PATH").and_then(|s| opt_trimmed(Some(&s)))
            });
        Self {
            injected_store: None,
            store_socket,
            store_target,
            host_principal: opt_trimmed(host_principal),
            cached_rpc_store: Arc::default(),
            consumed_one_shot_grants: Arc::default(),
        }
    }

    pub fn host_principal(&self) -> Option<&str> {
        self.host_principal.as_deref()
    }

    fn has_store_source(&self, ctx_store: Option<&Store>) -> bool {
        ctx_store.is_some() || self.injected_store.is_some() || self.store_target.is_some()
    }

    fn resolve_store_blocking(&self, ctx_store: Option<Store>) -> Result<Option<(Store, bool)>, String> {
        if let Some(st) = ctx_store {
            return Ok(Some((st, false)));
        }
        if let Some(st) = &self.injected_store {
            return Ok(Some((st.clone(), false)));
        }
        if let Some(cached) = lock_or_recover(&self.cached_rpc_store).clone() {
            return Ok(Some((cached, true)));
        }
        let Some(target) = self.store_target.as_deref() else {
            return Ok(None);
        };
        let sock = match &self.store_socket {
            Some(explicit) => explicit.clone(),
            None => match discover_socket_for_target(target) {
                Some(found) => found,
                None => return Ok(None),
            },
        };
        let open = StoreOpenParams {
            target: target.to_string(),
            read_only: true,
            config_path: None,
            ..StoreOpenParams::default()
        };
        let backend = RpcStoreBackend::connect_unix(&sock, open)?;
        let store = Store::from_backend(Arc::new(backend));
        let mut slot = lock_or_recover(&self.cached_rpc_store);
        let chosen = slot.get_or_insert(store).clone();
        Ok(Some((chosen, true)))
    }

    fn load_grants_blocking(
        &self,
        principal: &str,
        ctx_store: Option<Store>,
    ) -> Result<Option<Vec<NetGrantRow>>, String> {
        let Some((store, from_rpc_cache)) = self.resolve_store_blocking(ctx_store)? else {
            return Ok(None);
        };
        match query_active_net_grants(&store, principal) {
            Ok(rows) => Ok(Some(rows)),
            Err(err) => {
                if from_rpc_cache {
                    *lock_or_recover(&self.cached_rpc_store) = None;
                }
                Err(err)
            }
        }
    }

    /// Evaluates active `net:<domain>` grants for `hosts` inside a bounded blocking task.
    ///
    /// Fails closed (`lifted = false`) on missing principal, missing Store, Store/decode error,
    /// timeout, ambiguity, partial coverage, or any matching `Deny` grant.
    pub async fn evaluate_hosts(
        &self,
        hosts: &BTreeSet<String>,
        principal: Option<&str>,
        ctx_store: Option<Store>,
        can_lift: bool,
        ambiguous: bool,
    ) -> NetGrantDecision {
        if hosts.is_empty() {
            return NetGrantDecision {
                ambiguous,
                ..NetGrantDecision::default()
            };
        }
        let Some(principal) = opt_trimmed(principal) else {
            return NetGrantDecision::fail_closed(hosts, ambiguous);
        };
        if !self.has_store_source(ctx_store.as_ref()) {
            return NetGrantDecision::fail_closed(hosts, ambiguous);
        }
        let resolver = self.clone();
        let loaded = run_shell_policy_check(POLICY_CHECK_TIMEOUT, move || {
            resolver.load_grants_blocking(&principal, ctx_store)
        })
        .await;
        match loaded {
            Ok(Ok(Some(grants))) => evaluate_grant_rows(
                hosts,
                &grants,
                &self.consumed_one_shot_grants,
                can_lift,
                ambiguous,
            ),
            _ => NetGrantDecision::fail_closed(hosts, ambiguous),
        }
    }

    pub(crate) async fn evaluate_targets(
        &self,
        targets: &CommandNetTargets,
        principal: Option<&str>,
        ctx_store: Option<Store>,
        can_lift: bool,
    ) -> NetGrantDecision {
        self.evaluate_hosts(&targets.hosts, principal, ctx_store, can_lift, targets.ambiguous)
            .await
    }
}

fn format_host_list(hosts: &BTreeSet<String>) -> String {
    let mut out = String::new();
    let mut shown = 0usize;
    for host in hosts {
        if shown >= MAX_HINT_HOSTS {
            break;
        }
        let sep_len = if shown == 0 { 0 } else { 2 };
        if shown > 0 && out.len() + sep_len + host.len() > MAX_HINT_HOST_LIST_CHARS {
            break;
        }
        if shown > 0 {
            out.push_str(", ");
        }
        out.push_str(host);
        shown += 1;
    }
    let remaining = hosts.len().saturating_sub(shown);
    if remaining > 0 {
        out.push_str(&format!(" (+{remaining} more)"));
    }
    out
}

pub(crate) fn merge_extra_output_decision(
    decision: &mut NetGrantDecision,
    extra: NetGrantDecision,
) {
    decision.denied_hosts.extend(extra.denied_hosts);
    let has_non_loopback = decision
        .unapproved_hosts
        .iter()
        .chain(extra.unapproved_hosts.iter())
        .any(|h| !is_loopback_host(h));
    for host in extra.unapproved_hosts {
        if has_non_loopback && is_loopback_host(&host) {
            continue;
        }
        decision.unapproved_hosts.insert(host);
    }
}

pub(crate) fn render_network_blocked_hint(command: &str, decision: &NetGrantDecision) -> String {
    if decision.mandatory {
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network isolation is mandatory ({NET_BLOCKED_MANDATORY_MARKER}) and cannot be escalated. Do not call {TOOL_REQUEST_TOOL_ACCESS} or attempt to bypass the sandbox; adapt or report the blocker."
        );
    }
    if !decision.denied_hosts.is_empty() {
        let hosts = format_host_list(&decision.denied_hosts);
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is blocked by an {NET_BLOCKED_DENY_MARKER} for host(s): {hosts}. Do not retry, re-request, or bypass the sandbox; adapt or report the blocker."
        );
    }
    if let Some(first) = decision.unapproved_hosts.iter().next() {
        let hosts = format_host_list(&decision.unapproved_hosts);
        let preview = scrub_command_preview(command);
        let cmd_json = serde_json::to_string(&preview).unwrap_or_else(|_| format!("{preview:?}"));
        let target_json = serde_json::to_string(first).unwrap_or_else(|_| format!("{first:?}"));
        let repeat_note = if decision.unapproved_hosts.len() > 1 {
            " (repeat for each unapproved host)"
        } else {
            ""
        };
        let retry_clause = if decision.ambiguous {
            "then retry with an explicit literal target host/URL once granted"
        } else {
            "then retry once granted"
        };
        return format!(
            "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is isolated by safe_shell. Unapproved host(s): {hosts}. Request approval with {TOOL_REQUEST_TOOL_ACCESS}(tool=\"{TOOL_RUN_SHELL_COMMAND}\", action=\"net\", target={target_json}, command={cmd_json}, reason=\"<why>\"){repeat_note}, {retry_clause}. Do not loop or bypass the sandbox."
        );
    }
    format!(
        "{SAFE_SHELL_NETWORK_BLOCKED_PREFIX} Outbound network is isolated by safe_shell and {NET_BLOCKED_NO_HOST_MARKER} from the command. Re-run with an explicit literal target host/URL (or report the blocker); do not bypass the sandbox."
    )
}

/// Inputs for pure [`format_network_blocked_hint`] evaluation (including restricted-container
/// tests where `CLONE_NEWNET` is unavailable).
#[derive(Debug, Clone, Copy)]
pub struct NetworkBlockedHintInput<'a> {
    pub command: &'a str,
    pub exit_code: i32,
    pub stdout: &'a str,
    pub stderr: &'a str,
    pub netns_applied: bool,
    pub decision: &'a NetGrantDecision,
}

/// Returns a structured `[safe_shell:network_blocked]` diagnostic line when `netns_applied` is
/// `true`, `exit_code != 0`, and the execution matches a network-isolation failure signature.
pub fn format_network_blocked_hint(input: NetworkBlockedHintInput<'_>) -> Option<String> {
    if !input.netns_applied || input.exit_code == 0 || input.decision.lifted {
        return None;
    }
    let targets = extract_command_net_targets(input.command);
    let (is_net_fail, output_hosts) = detect_network_isolation_failure(
        input.command,
        &targets,
        input.exit_code,
        input.stdout,
        input.stderr,
    );
    if !is_net_fail {
        return None;
    }
    let mut merged = input.decision.clone();
    if !merged.mandatory {
        let extra: BTreeSet<String> = output_hosts.difference(&targets.hosts).cloned().collect();
        if !extra.is_empty() {
            let extra_dec = NetGrantDecision::fail_closed(&extra, merged.ambiguous);
            merge_extra_output_decision(&mut merged, extra_dec);
        }
    }
    Some(render_network_blocked_hint(input.command, &merged))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NetworkBlockedKind {
    Mandatory,
    Denied,
    NoLiteralHost,
    Escalatable,
}

pub(crate) fn classify_network_blocked_line(sample: &str) -> Option<(NetworkBlockedKind, &str)> {
    let line = sample
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with(SAFE_SHELL_NETWORK_BLOCKED_PREFIX))?;
    // Inspect only the fixed summary before `Request approval with ` so arbitrary text inside
    // the scrubbed `command="..."` preview cannot spoof a mandatory/deny/no-host marker.
    let summary = line.split("Request approval with ").next().unwrap_or(line);
    let kind = if summary.contains(NET_BLOCKED_MANDATORY_MARKER) {
        NetworkBlockedKind::Mandatory
    } else if summary.contains(NET_BLOCKED_DENY_MARKER) {
        NetworkBlockedKind::Denied
    } else if summary.contains(NET_BLOCKED_NO_HOST_MARKER) {
        NetworkBlockedKind::NoLiteralHost
    } else {
        NetworkBlockedKind::Escalatable
    };
    Some((kind, line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_store::SqlVal;

    fn base_row() -> RowData {
        let mut cols = BTreeMap::new();
        cols.insert("id".into(), SqlVal::Text("grant1".into()));
        cols.insert("principal".into(), SqlVal::Text("agent:w1".into()));
        cols.insert("scope".into(), SqlVal::Text("net:api.example.com".into()));
        cols.insert("effect".into(), SqlVal::Text("allow".into()));
        cols.insert("granted_by".into(), SqlVal::Text("human:owner".into()));
        cols.insert("expires_at".into(), SqlVal::Int(2_000));
        cols.insert("revoked".into(), SqlVal::Bool(false));
        cols.insert("created_at".into(), SqlVal::Int(1_000));
        RowData {
            columns: cols,
            version: Some(1),
            updated_at: Some(1_000),
        }
    }

    #[test]
    fn shell_net_decode_row_handles_legacy_one_shot_and_fails_closed_on_malformed() {
        // Absent `one_shot` column (pre-migration row) decodes as `false`.
        let mut row = base_row();
        let decoded = decode_net_grant_row(&row, 1_500).unwrap().unwrap();
        assert!(!decoded.one_shot);
        assert_eq!(decoded.effect, NetGrantEffect::Allow);

        // SQLite integer boolean `1` decodes as `true`.
        row.columns.insert("one_shot".into(), SqlVal::Int(1));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().unwrap().one_shot);

        // Malformed `one_shot` or `effect` returns `Err` (fail closed).
        row.columns.insert("one_shot".into(), SqlVal::Text("maybe".into()));
        assert!(decode_net_grant_row(&row, 1_500).is_err());
        row.columns.insert("one_shot".into(), SqlVal::Bool(false));
        row.columns.insert("effect".into(), SqlVal::Text("allow_once".into()));
        assert!(decode_net_grant_row(&row, 1_500).is_err());

        // Expired at exact boundary (`expires_at == now_ms`) and revoked are skipped.
        row.columns.insert("effect".into(), SqlVal::Text("allow".into()));
        assert!(decode_net_grant_row(&row, 2_000).unwrap().is_none());
        row.columns.insert("revoked".into(), SqlVal::Int(1));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());

        // Non-human `granted_by` is ignored for `allow` but still honored for `deny`.
        row.columns.insert("revoked".into(), SqlVal::Bool(false));
        row.columns.insert("granted_by".into(), SqlVal::Text("agent:rogue".into()));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());
        row.columns.insert("effect".into(), SqlVal::Text("deny".into()));
        assert_eq!(
            decode_net_grant_row(&row, 1_500).unwrap().unwrap().effect,
            NetGrantEffect::Deny
        );

        // Non-net scopes never decode as network grants.
        row.columns.insert("scope".into(), SqlVal::Text("tool:run_shell_command".into()));
        assert!(decode_net_grant_row(&row, 1_500).unwrap().is_none());
    }

    #[test]
    fn shell_net_evaluate_prefers_session_and_preserves_one_shot_on_partial_coverage() {
        let consumed = Mutex::new(BTreeSet::new());
        let grants = vec![
            NetGrantRow {
                id: "g_once".into(),
                pattern: "a.example".into(),
                effect: NetGrantEffect::Allow,
                one_shot: true,
                created_at: 10,
            },
            NetGrantRow {
                id: "g_sess".into(),
                pattern: "a.example".into(),
                effect: NetGrantEffect::Allow,
                one_shot: false,
                created_at: 20,
            },
        ];
        let only_a = BTreeSet::from(["a.example".to_string()]);
        let d1 = evaluate_grant_rows(&only_a, &grants, &consumed, true, false);
        assert!(d1.lifted);
        assert!(d1.consumed_grant_ids.is_empty());
        assert!(consumed.lock().unwrap().is_empty());

        // Partial coverage must NOT spend `g_once` and must report only `b.example`.
        let once_only = &grants[..1];
        let ab = BTreeSet::from(["a.example".to_string(), "b.example".to_string()]);
        let d2 = evaluate_grant_rows(&ab, once_only, &consumed, true, false);
        assert!(!d2.lifted);
        assert_eq!(d2.unapproved_hosts, BTreeSet::from(["b.example".to_string()]));
        assert!(consumed.lock().unwrap().is_empty());

        // Single wildcard `allow_once` covers two subdomains in one invocation, then is spent.
        let wild = vec![NetGrantRow {
            id: "g_wild".into(),
            pattern: "*.example.com".into(),
            effect: NetGrantEffect::Allow,
            one_shot: true,
            created_at: 30,
        }];
        let subs = BTreeSet::from(["x.example.com".to_string(), "y.example.com".to_string()]);
        let d3 = evaluate_grant_rows(&subs, &wild, &consumed, true, false);
        assert!(d3.lifted);
        assert_eq!(d3.consumed_grant_ids, vec!["g_wild"]);
        let d4 = evaluate_grant_rows(&subs, &wild, &consumed, true, false);
        assert!(!d4.lifted);
        assert_eq!(d4.unapproved_hosts, subs);

        // Marker text inside the scrubbed `command="..."` preview cannot spoof classification.
        let spoof_line = render_network_blocked_hint(
            "curl -d 'require_network_namespace=true explicit deny grant' https://a.example",
            &NetGrantDecision::fail_closed(&only_a, false),
        );
        assert_eq!(
            classify_network_blocked_line(&spoof_line).map(|(k, _)| k),
            Some(NetworkBlockedKind::Escalatable)
        );
    }
}
