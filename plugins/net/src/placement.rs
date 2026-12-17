//! Multi-host placement router, host-tag affinity, and workspace guard locks for `impromptu_net`.

use crate::client::send_ev_with_targets;
use crate::watchdog::now_epoch_ms;
pub use crate::workspace_lock::{
    normalize_workspace_path, WorkspaceLeaseLock, WorkspaceLockTable, DEFAULT_LEASE_TTL_MS,
    MAX_LEASE_TTL_MS,
};
use impromptu_host::config::redact_secrets;
use impromptu_core::emit::{EmitReceipt, EmitRouter, EmitStatus};
use impromptu_core::{Context, Event};
use impromptu_host::{JsonSchema, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const DEFAULT_STALE_WINDOW_SECS: u64 = 120;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnavailablePreferredPolicy {
    Refuse,
    #[default]
    LeastLoaded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlacementReason {
    ExplicitHost,
    PreferredTagHost,
    LabelMatchLeastLoaded,
    LeastLoadedFallback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HostEndpoint {
    pub host_id: String,
    pub target: String,
    pub labels: Vec<String>,
    pub active_workers: u32,
    pub max_workers: u32,
    pub healthy: bool,
    pub last_heartbeat_ms: u64,
}

impl Default for HostEndpoint {
    fn default() -> Self {
        Self {
            host_id: String::new(),
            target: String::new(),
            labels: Vec::new(),
            active_workers: 0,
            max_workers: 0,
            healthy: true,
            last_heartbeat_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HostRoutingPolicy {
    pub tag_preferred_hosts: BTreeMap<String, Vec<String>>,
    pub when_preferred_unavailable: UnavailablePreferredPolicy,
    pub stale_window_secs: u64,
}

impl Default for HostRoutingPolicy {
    fn default() -> Self {
        Self {
            tag_preferred_hosts: BTreeMap::new(),
            when_preferred_unavailable: UnavailablePreferredPolicy::LeastLoaded,
            stale_window_secs: DEFAULT_STALE_WINDOW_SECS,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct HostPool {
    pub hosts: BTreeMap<String, HostEndpoint>,
}

/// Validated placement endpoint target URI (`local`/`self`, `http(s)://`, `unix://`, or custom
/// `scheme://`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlacementTarget {
    Local,
    Http { url: String, bearer_token: Option<String> },
    Unix { path: PathBuf, bearer_token: Option<String> },
    Uri(String),
}

impl PlacementTarget {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("target must not be empty".into());
        }
        if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err(format!("target '{s}' must not contain control bytes"));
        }
        if s.eq_ignore_ascii_case("local")
            || s.eq_ignore_ascii_case("self")
            || s.eq_ignore_ascii_case("in-process")
        {
            return Ok(Self::Local);
        }
        if let Some(rest) = s.strip_prefix("stdio://") {
            if rest.trim().is_empty() {
                return Err("stdio:// target command must not be empty".into());
            }
            return Ok(Self::Uri(s.to_string()));
        }
        if s.chars().any(char::is_whitespace) {
            return Err(format!("target '{s}' must not contain whitespace"));
        }
        if let Some(rest) = s.strip_prefix("http://").or_else(|| s.strip_prefix("https://")) {
            let host = rest.split(['/', '?', '#']).next().unwrap_or("");
            if host.trim().is_empty() {
                return Err(format!("invalid http(s):// target '{s}': missing host"));
            }
            return Ok(Self::Http { url: s.to_string(), bearer_token: None });
        }
        if let Some(rest) = s.strip_prefix("unix://").or_else(|| s.strip_prefix("unix:")) {
            let p = rest.trim();
            if p.is_empty() {
                return Err("unix:// target path must not be empty".into());
            }
            return Ok(Self::Unix { path: PathBuf::from(p), bearer_token: None });
        }
        if let Some((scheme, rest)) = s.split_once("://") {
            let valid_scheme = !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
            if valid_scheme && !rest.trim().is_empty() {
                return Ok(Self::Uri(s.to_string()));
            }
        }
        Err(format!("unsupported target '{s}'"))
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn to_uri(&self) -> String {
        match self {
            Self::Local => "self".into(),
            Self::Http { url, .. } => url.clone(),
            Self::Unix { path, .. } => format!("unix://{}", path.display()),
            Self::Uri(u) => u.clone(),
        }
    }
}

impl HostPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert(&mut self, mut ep: HostEndpoint) -> Result<(), String> {
        let id = ep.host_id.trim().to_string();
        if id.is_empty() {
            return Err("host_id must not be empty".into());
        }
        let target_trimmed = ep.target.trim().to_string();
        PlacementTarget::parse(&target_trimmed).map_err(|e| redact_target_string(&e))?;
        ep.host_id = id.clone();
        ep.target = target_trimmed;
        let mut norm_labels = BTreeSet::new();
        for l in ep.labels.drain(..) {
            let t = l.trim();
            if !t.is_empty() {
                norm_labels.insert(t.to_string());
            }
        }
        ep.labels = norm_labels.into_iter().collect();
        self.hosts.insert(id, ep);
        Ok(())
    }

    pub fn remove(&mut self, host_id: &str) -> bool {
        self.hosts.remove(host_id.trim()).is_some()
    }

    pub fn get(&self, host_id: &str) -> Option<&HostEndpoint> {
        self.hosts.get(host_id.trim())
    }

    pub fn redacted_hosts(&self) -> Vec<HostEndpoint> {
        self.hosts
            .values()
            .map(|ep| {
                let mut cloned = ep.clone();
                cloned.target = redact_target_string(&cloned.target);
                cloned
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedHostTarget {
    pub host_id: String,
    pub target: PlacementTarget,
    pub target_redacted: String,
    pub reason: PlacementReason,
    pub matched_tag: Option<String>,
    pub active_workers: u32,
    pub max_workers: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacementSummary {
    pub host_id: String,
    pub target: String,
    pub reason: PlacementReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_tag: Option<String>,
    pub active_workers: u32,
    pub max_workers: u32,
}

impl From<&SelectedHostTarget> for PlacementSummary {
    fn from(s: &SelectedHostTarget) -> Self {
        Self {
            host_id: s.host_id.clone(),
            target: s.target_redacted.clone(),
            reason: s.reason,
            matched_tag: s.matched_tag.clone(),
            active_workers: s.active_workers,
            max_workers: s.max_workers,
        }
    }
}

/// Redacts embedded userinfo (`scheme://user:pass@host`), secret query parameters, and
/// credentials without crossing URL authority/query delimiters into surrounding prose.
pub fn redact_target_string(raw: &str) -> String {
    const AUTH_DELIMS: &[char] = &['/', '?', '#', ' ', '\t', '\n', '\r', '"', '\'', ')', ',', ';'];
    const QUERY_DELIMS: &[char] = &['#', ' ', '\t', '\n', '\r', '"', '\'', ')', ',', ';'];

    let mut out = redact_secrets(raw);
    let mut scan = 0usize;
    while let Some(rel) = out[scan..].find("://") {
        let auth_start = scan + rel + 3;
        let auth_end = out[auth_start..]
            .find(AUTH_DELIMS)
            .map_or(out.len(), |i| auth_start + i);
        if let Some(at_rel) = out[auth_start..auth_end].rfind('@') {
            let at_abs = auth_start + at_rel;
            out.replace_range(auth_start..at_abs, "[REDACTED]");
            scan = auth_start + "[REDACTED]".len() + 1;
        } else {
            scan = auth_end;
        }
    }

    let mut q_scan = 0usize;
    while let Some(q_rel) = out[q_scan..].find('?') {
        let q_start = q_scan + q_rel + 1;
        let q_end = out[q_start..]
            .find(QUERY_DELIMS)
            .map_or(out.len(), |i| q_start + i);
        let query = &out[q_start..q_end];
        let masked: Vec<String> = query
            .split('&')
            .map(|pair| match pair.split_once('=') {
                Some((k, _))
                    if matches!(
                        k.to_ascii_lowercase().as_str(),
                        "token" | "auth" | "bearer" | "secret" | "key" | "api_key" | "password"
                    ) =>
                {
                    format!("{k}=[REDACTED]")
                }
                _ => pair.to_string(),
            })
            .collect();
        let replacement = masked.join("&");
        let rep_len = replacement.len();
        out.replace_range(q_start..q_end, &replacement);
        q_scan = q_start + rep_len;
    }
    out
}

fn check_host_eligible(
    ep: &HostEndpoint,
    policy: &HostRoutingPolicy,
    now_ms: u64,
) -> Result<PlacementTarget, String> {
    if !ep.healthy {
        return Err(format!("host '{}' is unhealthy", ep.host_id));
    }
    if policy.stale_window_secs > 0 {
        let stale_ms = policy.stale_window_secs.saturating_mul(1000);
        if now_ms.saturating_sub(ep.last_heartbeat_ms) > stale_ms {
            return Err(format!(
                "host '{}' heartbeat is stale (age={}ms > {}ms)",
                ep.host_id,
                now_ms.saturating_sub(ep.last_heartbeat_ms),
                stale_ms
            ));
        }
    }
    if ep.max_workers > 0 && ep.active_workers >= ep.max_workers {
        return Err(format!(
            "host '{}' is at capacity ({}/{})",
            ep.host_id, ep.active_workers, ep.max_workers
        ));
    }
    PlacementTarget::parse(&ep.target).map_err(|e| redact_target_string(&e))
}

fn normalized_tags(tags: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for t in tags {
        let tr = t.trim();
        if !tr.is_empty() && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(tr)) {
            out.push(tr.to_string());
        }
    }
    out
}

fn find_preferred_hosts<'a>(
    policy: &'a HostRoutingPolicy,
    tag: &str,
) -> Option<&'a Vec<String>> {
    policy
        .tag_preferred_hosts
        .get(tag)
        .or_else(|| {
            policy
                .tag_preferred_hosts
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(tag))
                .map(|(_, v)| v)
        })
        .filter(|v| !v.is_empty())
}

fn build_selected(
    ep: &HostEndpoint,
    target: PlacementTarget,
    reason: PlacementReason,
    matched_tag: Option<String>,
) -> SelectedHostTarget {
    SelectedHostTarget {
        host_id: ep.host_id.clone(),
        target,
        target_redacted: redact_target_string(&ep.target),
        reason,
        matched_tag,
        active_workers: ep.active_workers,
        max_workers: ep.max_workers,
    }
}

/// Deterministically selects a target host from `pool` according to `explicit_host`, `tags`, and
/// `policy` (`preferred healthy host -> label match / least-loaded active host -> fail-closed Refuse`).
pub fn select_host_target(
    pool: &HostPool,
    policy: &HostRoutingPolicy,
    tags: &[String],
    explicit_host: Option<&str>,
    now_ms: u64,
) -> Result<SelectedHostTarget, String> {
    if let Some(host_id) = explicit_host.map(str::trim).filter(|s| !s.is_empty()) {
        let ep = pool
            .get(host_id)
            .ok_or_else(|| format!("explicit host '{host_id}' not found in host pool"))?;
        let target = check_host_eligible(ep, policy, now_ms)?;
        return Ok(build_selected(ep, target, PlacementReason::ExplicitHost, None));
    }

    let req_tags = normalized_tags(tags);
    let mut had_preferred_mapping = false;
    for tag in &req_tags {
        if let Some(pref_ids) = find_preferred_hosts(policy, tag) {
            had_preferred_mapping = true;
            for pid in pref_ids {
                if let Some(ep) = pool.get(pid) {
                    if let Ok(target) = check_host_eligible(ep, policy, now_ms) {
                        return Ok(build_selected(
                            ep,
                            target,
                            PlacementReason::PreferredTagHost,
                            Some(tag.clone()),
                        ));
                    }
                }
            }
        }
    }

    if had_preferred_mapping && policy.when_preferred_unavailable == UnavailablePreferredPolicy::Refuse
    {
        return Err(format!(
            "no eligible preferred host available for tags {:?} (policy=refuse)",
            req_tags
        ));
    }

    let mut eligible: Vec<(&HostEndpoint, PlacementTarget)> = pool
        .hosts
        .values()
        .filter_map(|ep| check_host_eligible(ep, policy, now_ms).ok().map(|t| (ep, t)))
        .collect();
    eligible.sort_by(|(a, _), (b, _)| {
        a.active_workers.cmp(&b.active_workers).then_with(|| a.host_id.cmp(&b.host_id))
    });

    if eligible.is_empty() {
        return Err("no healthy host with available capacity in host pool".into());
    }

    if !req_tags.is_empty() {
        let mut best: Option<(usize, &HostEndpoint, PlacementTarget, String)> = None;
        for (ep, target) in &eligible {
            let mut matched = 0usize;
            let mut first_tag = None;
            for t in &req_tags {
                if ep.labels.iter().any(|l| l.eq_ignore_ascii_case(t)) {
                    matched += 1;
                    if first_tag.is_none() {
                        first_tag = Some(t.clone());
                    }
                }
            }
            if matched > 0 {
                let replace = match &best {
                    None => true,
                    Some((best_m, best_ep, _, _)) => {
                        matched > *best_m
                            || (matched == *best_m
                                && (ep.active_workers, &ep.host_id)
                                    < (best_ep.active_workers, &best_ep.host_id))
                    }
                };
                if replace {
                    best = Some((matched, ep, target.clone(), first_tag.unwrap_or_default()));
                }
            }
        }
        if let Some((_, ep, target, tag)) = best {
            return Ok(build_selected(
                ep,
                target,
                PlacementReason::LabelMatchLeastLoaded,
                Some(tag),
            ));
        }
        if policy.when_preferred_unavailable == UnavailablePreferredPolicy::Refuse {
            return Err(format!(
                "no eligible host matching tags {:?} in host pool (policy=refuse)",
                req_tags
            ));
        }
    }

    let (ep, target) = eligible.into_iter().next().expect("checked non-empty");
    Ok(build_selected(ep, target, PlacementReason::LeastLoadedFallback, None))
}

#[derive(Debug, Default)]
struct PlacementState {
    pool: HostPool,
    policy: HostRoutingPolicy,
    locks: WorkspaceLockTable,
    next_holder_seq: u64,
}

/// Thread-safe registry combining [`HostPool`], [`HostRoutingPolicy`], and [`WorkspaceLockTable`]
/// with RAII reservation guards.
#[derive(Debug, Clone, Default)]
pub struct PlacementRegistry {
    inner: Arc<Mutex<PlacementState>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PlacementSnapshot {
    pub hosts: Vec<HostEndpoint>,
    pub policy: HostRoutingPolicy,
    pub locks: Vec<WorkspaceLeaseLock>,
}

/// RAII guard that releases in-flight `active_workers` reservation and any workspace lease
/// newly acquired by this reservation (never dropping pre-existing caller-owned leases).
pub struct PlacementReservationGuard {
    registry: PlacementRegistry,
    host_id: String,
    lease: Option<WorkspaceLeaseLock>,
    owns_lease: bool,
    released: bool,
}

impl PlacementReservationGuard {
    pub fn lease(&self) -> Option<&WorkspaceLeaseLock> {
        self.lease.as_ref()
    }

    pub fn owns_lease(&self) -> bool {
        self.owns_lease
    }

    pub fn release_now(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        let mut guard = self.registry.inner.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(ep) = guard.pool.hosts.get_mut(&self.host_id) {
            ep.active_workers = ep.active_workers.saturating_sub(1);
        }
        if self.owns_lease {
            if let Some(lease) = self.lease.take() {
                guard.locks.release_token_exact(
                    &lease.host_id,
                    &lease.workspace_path,
                    &lease.lease_token,
                );
            }
        }
    }
}

impl Drop for PlacementReservationGuard {
    fn drop(&mut self) {
        self.release_now();
    }
}

impl PlacementRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_policy(policy: HostRoutingPolicy) -> Self {
        Self {
            inner: Arc::new(Mutex::new(PlacementState { policy, ..Default::default() })),
        }
    }

    pub fn upsert_host(&self, mut ep: HostEndpoint, now_ms: u64) -> Result<HostEndpoint, String> {
        if ep.last_heartbeat_ms == 0 {
            ep.last_heartbeat_ms = now_ms;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.pool.upsert(ep.clone())?;
        let mut saved = guard.pool.get(&ep.host_id).expect("just inserted").clone();
        saved.target = redact_target_string(&saved.target);
        Ok(saved)
    }

    pub fn set_policy(&self, policy: HostRoutingPolicy) {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.policy = policy;
    }

    pub fn select(
        &self,
        tags: &[String],
        explicit_host: Option<&str>,
        now_ms: u64,
    ) -> Result<SelectedHostTarget, String> {
        let guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        select_host_target(&guard.pool, &guard.policy, tags, explicit_host, now_ms)
    }

    pub fn acquire_workspace_lock(
        &self,
        host_id: &str,
        workspace_path: &str,
        holder_id: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<WorkspaceLeaseLock, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.locks.acquire(host_id, workspace_path, holder_id, ttl_ms, now_ms)
    }

    pub fn release_workspace_lock(
        &self,
        host_id: &str,
        workspace_path: &str,
        holder_id: &str,
        lease_token: Option<&str>,
        now_ms: u64,
    ) -> Result<bool, String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        guard.locks.release(host_id, workspace_path, holder_id, lease_token, now_ms)
    }

    pub fn reserve_placement(
        &self,
        tags: &[String],
        explicit_host: Option<&str>,
        workspace_path: Option<&str>,
        holder_id: &str,
        lease_ttl_ms: u64,
        now_ms: u64,
    ) -> Result<(SelectedHostTarget, PlacementReservationGuard), String> {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let selected =
            select_host_target(&guard.pool, &guard.policy, tags, explicit_host, now_ms)?;
        let (lease, owns_lease) =
            if let Some(ws) = workspace_path.map(str::trim).filter(|s| !s.is_empty()) {
                let eff_holder = if holder_id.trim().is_empty() {
                    guard.next_holder_seq = guard.next_holder_seq.saturating_add(1);
                    format!("spawn-{}", guard.next_holder_seq)
                } else {
                    holder_id.trim().to_string()
                };
                let (l, newly_created) = guard.locks.acquire_with_status(
                    &selected.host_id,
                    ws,
                    &eff_holder,
                    lease_ttl_ms,
                    now_ms,
                )?;
                (Some(l), newly_created)
            } else {
                (None, false)
            };
        if let Some(ep) = guard.pool.hosts.get_mut(&selected.host_id) {
            ep.active_workers = ep.active_workers.saturating_add(1);
        }
        let reservation = PlacementReservationGuard {
            registry: self.clone(),
            host_id: selected.host_id.clone(),
            lease,
            owns_lease,
            released: false,
        };
        Ok((selected, reservation))
    }

    pub fn snapshot(&self, now_ms: u64) -> PlacementSnapshot {
        let mut guard = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        PlacementSnapshot {
            hosts: guard.pool.redacted_hosts(),
            policy: guard.policy.clone(),
            locks: guard.locks.snapshot(now_ms),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct NetPlaceEmitParams {
    pub tags: Vec<String>,
    pub explicit_host: Option<String>,
    pub workspace_path: Option<String>,
    pub holder_id: Option<String>,
    pub lease_ttl_ms: Option<u64>,
    pub kind: String,
    pub payload: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub parts: Vec<Part>,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<String>,
    pub bearer_token: Option<String>,
    pub timeout_secs: Option<u64>,
    pub dry_run: bool,
    pub now_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct NetPlaceEmitResult {
    pub placement: PlacementSummary,
    pub lease_acquired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease: Option<WorkspaceLeaseLock>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<Value>")]
    pub receipts: Vec<EmitReceipt>,
}

pub(crate) fn apply_bearer_token(mut target: PlacementTarget, token: Option<&str>) -> PlacementTarget {
    if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        match &mut target {
            PlacementTarget::Unix { bearer_token, .. }
            | PlacementTarget::Http { bearer_token, .. }
                if bearer_token.is_none() =>
            {
                *bearer_token = Some(tok.to_string());
            }
            _ => {}
        }
    }
    target
}

/// Shared placement + workspace guard + dispatch pipeline used by both `place_and_emit` and
/// the `net/place_emit` OOP RPC handler.
pub async fn place_and_emit_with<F, Fut>(
    registry: &PlacementRegistry,
    params: &NetPlaceEmitParams,
    dispatch: F,
) -> Result<NetPlaceEmitResult, String>
where
    F: FnOnce(PlacementTarget, Event, Duration) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<EmitReceipt>, String>>,
{
    let now_ms = params.now_ms.unwrap_or_else(now_epoch_ms);
    if params.dry_run {
        let sel = registry.select(&params.tags, params.explicit_host.as_deref(), now_ms)?;
        return Ok(NetPlaceEmitResult {
            placement: PlacementSummary::from(&sel),
            lease_acquired: false,
            lease: None,
            receipts: Vec::new(),
        });
    }
    if params.kind.trim().is_empty() {
        return Err("emit event 'kind' must not be empty".into());
    }
    let holder = params.holder_id.as_deref().unwrap_or("");
    let ttl_ms = params.lease_ttl_ms.unwrap_or(0);
    let (sel, mut reservation) = registry.reserve_placement(
        &params.tags,
        params.explicit_host.as_deref(),
        params.workspace_path.as_deref(),
        holder,
        ttl_ms,
        now_ms,
    )?;
    let lease = reservation.lease().cloned();
    let owns_lease = reservation.owns_lease();
    let target = apply_bearer_token(sel.target.clone(), params.bearer_token.as_deref());
    let to = Duration::from_secs(params.timeout_secs.unwrap_or(60).max(1));
    let ev = impromptu_host::EventPartsExt::with_parts(
        Event::new(params.kind.clone(), params.payload.clone()).with_priority(params.priority),
        params.parts.clone(),
    );
    let resp = dispatch(target, ev, to).await;
    reservation.release_now();
    let receipts = resp.map_err(|e| redact_target_string(&e))?;
    Ok(NetPlaceEmitResult {
        placement: PlacementSummary::from(&sel),
        lease_acquired: owns_lease,
        lease,
        receipts,
    })
}

/// Selects a host from `registry`, acquires any requested workspace guard lock, reserves worker
/// capacity, and dispatches the event through `emit_router` (falling back to `send_ev_with_targets`
/// for remote `http`/`https`/`unix` targets if no custom scheme route is registered on
/// `emit_router`).
pub async fn place_and_emit(
    emit_router: &EmitRouter,
    registry: &PlacementRegistry,
    params: &NetPlaceEmitParams,
    turn: u64,
    state: Option<impromptu_core::StateFn>,
    ctx: Option<Arc<Context>>,
) -> Result<NetPlaceEmitResult, String> {
    let bearer = params.bearer_token.as_deref();
    let local_targets = params.targets.clone();
    place_and_emit_with(registry, params, |target, ev, to| async move {
        let (target_uri, explicit_tok) = match &target {
            PlacementTarget::Local => {
                let refs: Vec<&str> = local_targets
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .collect();
                let tgt = (!refs.is_empty()).then_some(refs.as_slice());
                return emit_router.emit(ev, tgt, turn, state, ctx).await;
            }
            PlacementTarget::Http { url, bearer_token } => {
                (url.clone(), bearer_token.as_deref().or(bearer))
            }
            PlacementTarget::Unix { path, bearer_token } => (
                format!("unix://{}", path.display()),
                bearer_token.as_deref().or(bearer),
            ),
            PlacementTarget::Uri(u) => (u.clone(), bearer),
        };
        let targets = [target_uri.as_str()];
        match emit_router
            .emit(ev.clone(), Some(&targets), turn, state, ctx)
            .await
        {
            Ok(receipts) => Ok(receipts),
            Err(err)
                if err.starts_with("no emit handler registered for target")
                    && matches!(
                        target,
                        PlacementTarget::Http { .. } | PlacementTarget::Unix { .. }
                    ) =>
            {
                send_ev_with_targets(&target_uri, &ev, &local_targets, explicit_tok, to).await?;
                Ok(vec![EmitReceipt {
                    status: EmitStatus::Sent,
                    target: redact_target_string(&target_uri),
                }])
            }
            Err(err) => Err(err),
        }
    })
    .await
}
