//! Read-only `net:<domain>` grant lookup against the Store `tool_grants` table
//! (written by `plugins/services` via `request_tool_access(action="net")`).
//!
//! `plugins/services` remains the sole owner and writer of `tool_grants`. This
//! module never writes to the Store, never declares a duplicate ORM table
//! schema, and keeps `impromptu_store` on `default = []` (zero SQLite).

use impromptu_core::config::opt_trimmed;
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::env_or_process;
use impromptu_store::{
    is_human_principal, is_memory_target, is_noop_target, is_remote_store_target,
    resolve_shared_store_socket_path, Filter, OrderBy, RowData, RpcStoreBackend, Store,
    StoreOpenParams, TableQuery, STORE_BACKEND_ENV_TARGET, STORE_SOCKET_ENV,
};
use reqwest::Url;
use std::collections::{BTreeMap, BTreeSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TOOL_GRANTS_TABLE: &str = "tool_grants";
const MAX_DNS_HOST_LEN: usize = 253;
const MAX_DNS_LABEL_LEN: usize = 63;
const GRANT_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

/// Effect of a `tool_grants` `net:<domain>` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetGrantEffect {
    Allow,
    Deny,
}

/// Decoded active `net:<domain>` grant row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetGrantRow {
    pub id: String,
    pub pattern: String,
    pub effect: NetGrantEffect,
    pub one_shot: bool,
    pub created_at: i64,
}

/// Verdict of checking active `net:<domain>` grants for a single host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetGrantVerdict {
    /// No matching allow or deny grant (or Store unavailable / fail-closed).
    Unmatched,
    /// Explicitly denied by an active `Deny` grant (always wins over `Allow`).
    Denied { grant_id: String },
    /// Covered by an active human-issued `Allow` grant.
    Allowed { grant_id: String, one_shot: bool },
}

/// Lazy, read-only `tool_grants` resolver with shared `one_shot` consumption
/// tracking across concurrent calls and `config/reload`.
#[derive(Clone, Default)]
pub struct NetGrantResolver {
    injected_store: Option<Store>,
    store_socket: Option<PathBuf>,
    store_target: Option<String>,
    host_principal: Option<String>,
    cached_rpc_store: Arc<Mutex<Option<Store>>>,
    consumed_one_shot: Arc<Mutex<BTreeSet<String>>>,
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
                &lock_or_recover(&self.consumed_one_shot).len(),
            )
            .finish()
    }
}

impl NetGrantResolver {
    /// Creates a resolver backed by an injected in-process [`Store`].
    pub fn with_store(store: Store) -> Self {
        Self {
            injected_store: Some(store),
            ..Self::default()
        }
    }

    /// Sets the fallback host principal when per-call `trusted["principal"]` is absent.
    pub fn with_host_principal(mut self, principal: impl Into<String>) -> Self {
        let p = principal.into();
        self.host_principal = opt_trimmed(Some(&p));
        self
    }

    /// Builds a resolver from OOP `plugin/hello` host metadata and env map,
    /// preserving any previously consumed `one_shot` grant IDs when supplied.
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
            .or_else(|| env_or_process(env, "IMP_STORE_PATH").and_then(|s| opt_trimmed(Some(&s))));
        Self {
            injected_store: None,
            store_socket,
            store_target,
            host_principal: opt_trimmed(host_principal),
            cached_rpc_store: Arc::default(),
            consumed_one_shot: Arc::default(),
        }
    }

    pub fn host_principal(&self) -> Option<&str> {
        self.host_principal.as_deref()
    }

    pub fn has_store_source(&self) -> bool {
        self.injected_store.is_some() || self.store_target.is_some()
    }

    /// Evaluates active `net:<domain>` grants for `host` and `principal`.
    ///
    /// When `consume_one_shot` is `true`, a matching single-use `allow_once`
    /// grant is marked spent in memory. Missing principal, missing Store,
    /// errors, and timeouts return [`NetGrantVerdict::Unmatched`] (fail-closed
    /// for un-allowlisted hosts).
    pub async fn evaluate_host(
        &self,
        host: &str,
        principal: Option<&str>,
        consume_one_shot: bool,
    ) -> NetGrantVerdict {
        let Some(principal) = opt_trimmed(principal).or_else(|| self.host_principal.clone()) else {
            return NetGrantVerdict::Unmatched;
        };
        if !self.has_store_source() {
            return NetGrantVerdict::Unmatched;
        }
        let resolver = self.clone();
        let fut = tokio::task::spawn_blocking(move || resolver.load_grants_blocking(&principal));
        let Ok(Ok(Ok(Some(rows)))) = tokio::time::timeout(GRANT_LOOKUP_TIMEOUT, fut).await else {
            return NetGrantVerdict::Unmatched;
        };
        evaluate_grant_rows(host, &rows, &self.consumed_one_shot, consume_one_shot)
    }

    fn resolve_store_blocking(&self) -> Result<Option<(Store, bool)>, String> {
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

    /// Runs a read-only closure against the injected or cached `RpcStoreBackend`
    /// [`Store`], returning `Ok(None)` when no Store source is reachable.
    pub(crate) fn with_store_blocking<T>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let Some((store, from_cache)) = self.resolve_store_blocking()? else {
            return Ok(None);
        };
        match f(&store) {
            Ok(val) => Ok(Some(val)),
            Err(err) => {
                if from_cache {
                    *lock_or_recover(&self.cached_rpc_store) = None;
                }
                Err(err)
            }
        }
    }

    fn load_grants_blocking(&self, principal: &str) -> Result<Option<Vec<NetGrantRow>>, String> {
        self.with_store_blocking(|store| query_active_net_grants(store, principal))
    }
}

/// Evaluates decoded grant rows for `host` (deny always wins over allow;
/// session grants are preferred before consuming a `one_shot` grant).
pub fn evaluate_grant_rows(
    host: &str,
    grants: &[NetGrantRow],
    consumed: &Mutex<BTreeSet<String>>,
    consume_one_shot: bool,
) -> NetGrantVerdict {
    if let Some(deny) = grants
        .iter()
        .find(|g| g.effect == NetGrantEffect::Deny && net_deny_matches_target(&g.pattern, host))
    {
        return NetGrantVerdict::Denied {
            grant_id: deny.id.clone(),
        };
    }
    if let Some(sess) = grants.iter().find(|g| {
        g.effect == NetGrantEffect::Allow
            && !g.one_shot
            && net_grant_covers_target(&g.pattern, host)
    }) {
        return NetGrantVerdict::Allowed {
            grant_id: sess.id.clone(),
            one_shot: false,
        };
    }
    let mut guard = lock_or_recover(consumed);
    if let Some(once) = grants.iter().find(|g| {
        g.effect == NetGrantEffect::Allow
            && g.one_shot
            && !guard.contains(&g.id)
            && net_grant_covers_target(&g.pattern, host)
    }) {
        if consume_one_shot {
            guard.insert(once.id.clone());
        }
        return NetGrantVerdict::Allowed {
            grant_id: once.id.clone(),
            one_shot: true,
        };
    }
    NetGrantVerdict::Unmatched
}

/// Validates and normalizes a `net:<domain>` grant target into a canonical
/// lowercase DNS host, bracket-free IP literal, or `*.<suffix>` (`>= 2` labels).
pub fn normalize_net_grant_target(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("invalid net target: control characters are not allowed".into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err("invalid net target: empty or contains whitespace".into());
    }
    if trimmed.contains("://") {
        return normalize_http_url_host(trimmed);
    }
    if trimmed.contains(['@', '/', '\\', '#', '?', '[', ']', '%']) || trimmed == "*" {
        return Err(format!("invalid net target '{trimmed}'"));
    }
    if let Some(suffix) = trimmed.strip_prefix("*.") {
        if suffix.contains(['*', ':']) || suffix.parse::<IpAddr>().is_ok() {
            return Err(format!("invalid wildcard net target '{trimmed}'"));
        }
        let norm = normalize_dns_host_via_url(suffix, true, trimmed)?;
        return Ok(format!("*.{norm}"));
    }
    if trimmed.contains('*') {
        return Err(format!(
            "invalid net target '{trimmed}': only leading '*.<suffix>' wildcard is allowed"
        ));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok(ip.to_string());
    }
    if trimmed.contains(':') {
        return Err(format!("invalid net target '{trimmed}': unexpected ':'"));
    }
    normalize_dns_host_via_url(trimmed, false, trimmed)
}

/// Returns `true` when an allow grant pattern strictly covers `target`
/// (`*.example.com` covers strict subdomains only, never apex `example.com`).
pub fn net_grant_covers_target(grant_pattern: &str, target: &str) -> bool {
    let (Ok(pat), Ok(tgt)) = (
        normalize_net_grant_target(grant_pattern),
        normalize_net_grant_target(target),
    ) else {
        return false;
    };
    if pat == tgt {
        return true;
    }
    let Some(suffix) = pat.strip_prefix("*.") else {
        return false;
    };
    tgt.parse::<IpAddr>().is_err() && is_strict_subdomain(&tgt, suffix)
}

/// Returns `true` when a deny pattern (including `*` and `*.tld`) matches
/// `raw_target`. Fails closed (`true`) on unparseable targets.
pub fn net_deny_matches_target(pattern: &str, raw_target: &str) -> bool {
    let pat = normalize_net_grant_target(pattern)
        .unwrap_or_else(|_| pattern.trim().trim_end_matches('.').to_ascii_lowercase());
    if pat.is_empty() {
        return false;
    }
    let Ok(host) = normalize_net_grant_target(raw_target) else {
        return true;
    };
    if let Some(suffix) = pat
        .strip_prefix("*.")
        .filter(|s| !s.contains(['*', '?', '[']))
    {
        return is_strict_subdomain(&host, suffix);
    }
    impromptu_turn::glob_match(&pat, &host)
}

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
    if host.is_empty() || host.len() > max_len {
        return Err(format!("invalid net target '{original}': bad host length"));
    }
    let mut labels = 0usize;
    let mut last = "";
    for label in host.split('.') {
        let b = label.as_bytes();
        if b.is_empty()
            || b.len() > MAX_DNS_LABEL_LEN
            || b[0] == b'-'
            || b[b.len() - 1] == b'-'
            || !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        {
            return Err(format!("invalid net target '{original}': bad DNS label"));
        }
        labels += 1;
        last = label;
    }
    if last.bytes().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "invalid net target '{original}': numeric top-level label"
        ));
    }
    if is_wildcard && labels < 2 {
        return Err(format!(
            "invalid net target '{original}': wildcard requires at least two labels"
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
        return Err(format!("invalid net target '{original}': malformed host"));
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
            "invalid net target '{original}': non-canonical IP literal"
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
    if raw_auth.is_empty() || raw_auth.contains(['\\', '@', '*', '?', '%']) {
        return Err("invalid net target: invalid URL authority".into());
    }
    let url = Url::parse(trimmed).map_err(|_| "invalid net target: malformed URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("invalid net target: invalid scheme or userinfo".into());
    }
    let host_str = url
        .host_str()
        .ok_or_else(|| "invalid net target: missing URL host".to_string())?;
    if let Some(inner) = host_str.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return inner
            .parse::<Ipv6Addr>()
            .map(|ip| ip.to_string())
            .map_err(|_| "invalid net target: malformed IPv6 host".into());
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

fn parse_net_scope_pattern(scope: &str) -> Option<&str> {
    let (kind, rest) = scope.trim().split_once(':')?;
    let val = rest.trim();
    if val.is_empty() {
        return None;
    }
    matches!(kind.trim().to_ascii_lowercase().as_str(), "net" | "domain").then_some(val)
}

fn decode_net_grant_row(row: &RowData, now_ms: i64) -> Result<Option<NetGrantRow>, String> {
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
