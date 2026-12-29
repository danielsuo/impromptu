//! Pure `contract:agent_runtime@1` credential, quota-bucket, local usage-ledger, event-sink,
//! hook-event, and loopback MCP/hook bridge helpers for `packages/claude` (zero sibling deps).

use hmac::{Hmac, Mac};
use impromptu_core::agent::wire::{
    agent_origin, canonical_quota_bucket_key, parse_agent_origin, validate_identifier_slug,
    AgentEvent, AgentUsageEvent, AgentUsageReport, CredentialBinding, DisjointTokenUsage,
    McpMountSpec, McpMountTransport, QuotaProfile, QuotaSnapshot, RuntimeUsageSnapshot,
    SessionBridgeRefs, TokenJob, TurnCompletionStatus, TurnFailure, TurnFailureCode,
    UsageCostSource, UsageProvenance, UsageSourceKind, UsageTarget, NATIVE_IMP_ORIGIN,
};
use impromptu_core::redact::{redact_json, ZeroizingSecret};
use impromptu_core::{lock_or_recover, BoxFut};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

type HmacSha256 = Hmac<Sha256>;

const SURFACE_API_KEY: &str = "api_key";
const SURFACE_SUBSCRIPTION: &str = "sub";
const DEFAULT_API_KEY_SCOPE: &str = "default";
const DEFAULT_SUBSCRIPTION_WINDOW: &str = "rolling";
const KEY_FP8_HEX_LEN: usize = 8;
const AMBIENT_ENV_SECRET_SLOT_PREFIX: &str = "env:";
const IMPROMPTU_MCP_MOUNT_NAME: &str = "impromptu";
const MAX_MCP_BEARER_TOKEN_BYTES: usize = 256;
const DISCONNECT_EVENT_TURN_ID: &str = "disconnect";
const DISCONNECT_EVENT_STOP_REASON: &str = "disconnected";

type EventCb = Arc<dyn Fn(Option<String>, AgentEvent) -> BoxFut<Result<(), String>> + Send + Sync>;
type DisconnectCb = Arc<dyn Fn(String) -> BoxFut<()> + Send + Sync>;

/// Live asynchronous `agent.event` callback sink for an open [`crate::ClaudeRuntime`] session.
#[derive(Clone)]
pub struct AgentEventSink {
    on_event: EventCb,
    on_disconnect: DisconnectCb,
}

impl AgentEventSink {
    pub fn new(on_event: EventCb, on_disconnect: DisconnectCb) -> Self {
        Self {
            on_event,
            on_disconnect,
        }
    }

    pub async fn emit(&self, turn_id: Option<&str>, event: AgentEvent) -> Result<(), String> {
        (self.on_event)(turn_id.map(Into::into), event).await
    }

    pub async fn notify_disconnected(&self, reason: impl Into<String>) {
        (self.on_disconnect)(reason.into()).await;
    }
}

/// Canonical `agent.event` disconnect sentinel payload forwarded with `envelope.turn_id = None`.
pub(crate) fn disconnect_sentinel_event(reason: impl Into<String>) -> AgentEvent {
    AgentEvent::TurnCompleted {
        turn_id: DISCONNECT_EVENT_TURN_ID.into(),
        status: TurnCompletionStatus::Failed,
        message: None,
        stop_reason: Some(DISCONNECT_EVENT_STOP_REASON.into()),
        error: Some(TurnFailure::new(TurnFailureCode::Disconnected, reason)),
        usage: None,
        checkpoint: None,
    }
}

/// Provenance of a resolved API key (never exposes the secret literal or storage path).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeySource {
    /// Explicitly stored in `SecretStore` (for example `plugin:<id>/<KEY>` or `global/<KEY>`).
    Stored,
    /// Inherited from ambient process environment (`env:<id>/<KEY>` slot or standalone env).
    Environment,
}

impl ApiKeySource {
    pub fn from_scoped_slot(slot: &str) -> Self {
        if slot.trim().starts_with(AMBIENT_ENV_SECRET_SLOT_PREFIX) {
            Self::Environment
        } else {
            Self::Stored
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Environment => "environment",
        }
    }
}

/// Hot-reloadable runtime credential selection policy isolating CLI logins from API keys.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeCredentialMode {
    /// Stored `SecretStore` key > active CLI login > ambient `env:` API key.
    #[default]
    Auto,
    /// Require active CLI login and strictly scrub API-key env vars (never bill API).
    CliLogin,
    /// Require and inject declared API key (never fall back to personal CLI login).
    ApiKey,
}

impl RuntimeCredentialMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::CliLogin => "cli_login",
            Self::ApiKey => "api_key",
        }
    }
}

/// Concrete credential track bound to a single runtime session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EffectiveCredentialMode {
    CliLogin,
    ApiKey,
}

impl EffectiveCredentialMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::CliLogin => "cli_login",
            Self::ApiKey => "api_key",
        }
    }
}

/// Ambient-safe credential-track selector: under `Auto`, stored key > CLI login > ambient `env:`.
pub(crate) const fn select_effective_credential(
    mode: RuntimeCredentialMode,
    api_key_source: Option<ApiKeySource>,
    cli_authenticated: bool,
) -> Option<EffectiveCredentialMode> {
    match mode {
        RuntimeCredentialMode::ApiKey => match api_key_source {
            Some(_) => Some(EffectiveCredentialMode::ApiKey),
            None => None,
        },
        RuntimeCredentialMode::CliLogin => {
            if cli_authenticated {
                Some(EffectiveCredentialMode::CliLogin)
            } else {
                None
            }
        }
        RuntimeCredentialMode::Auto => match api_key_source {
            Some(ApiKeySource::Stored) => Some(EffectiveCredentialMode::ApiKey),
            Some(ApiKeySource::Environment) => {
                if cli_authenticated {
                    Some(EffectiveCredentialMode::CliLogin)
                } else {
                    Some(EffectiveCredentialMode::ApiKey)
                }
            }
            None => {
                if cli_authenticated {
                    Some(EffectiveCredentialMode::CliLogin)
                } else {
                    None
                }
            }
        },
    }
}

/// Shared deterministic per-host fallback salt for [`compute_key_fp8`].
pub(crate) fn default_key_fp8_host_salt() -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"impromptu:key_fp8_host_salt:v1");
    for var in ["HOSTNAME", "USER", "HOME"] {
        h.update(b"\0");
        if let Ok(val) = std::env::var(var) {
            h.update(val.as_bytes());
        }
    }
    h.finalize().to_vec()
}

/// Computes an irreversible 8-lowercase-hex HMAC-SHA256 `key_fp8`; raw secret is never stored.
pub(crate) fn compute_key_fp8(host_salt: &[u8], api_key_secret: &str) -> Result<String, String> {
    let sec = api_key_secret.trim().as_bytes();
    if host_salt.is_empty() || sec.is_empty() {
        return Err("host_salt and api_key_secret must not be empty".into());
    }
    let mut mac = <HmacSha256 as Mac>::new_from_slice(host_salt)
        .map_err(|_| "invalid host_salt".to_string())?;
    mac.update(sec);
    let bytes = mac.finalize().into_bytes();
    Ok(hex::encode(&bytes[..4]))
}

pub(crate) fn validate_key_fp8(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    (s.len() == KEY_FP8_HEX_LEN
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| s.into())
    .ok_or_else(|| "key_fp8 must be 8 lowercase hex chars (never pass raw API keys)".into())
}

fn validate_bucket_key_str(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    (!s.is_empty()
        && s.contains(':')
        && s.split(':').all(|p| !p.is_empty())
        && !s
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control()))
    .then(|| s.into())
    .ok_or_else(|| format!("invalid effective_bucket_key '{raw}'"))
}

pub(crate) fn effective_bucket_keys(
    provider_family: &str,
    runtime_id: &str,
    cred: &CredentialBinding,
) -> Result<(String, Vec<String>), String> {
    let (pf, rt) = (
        validate_identifier_slug("provider_family", provider_family)?,
        validate_identifier_slug("runtime_id", runtime_id)?,
    );
    match cred {
        CredentialBinding::ApiKey { key_fp8, scope } => {
            let fp = validate_key_fp8(key_fp8)?;
            let sc = match scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(v) => validate_identifier_slug("api_key.scope", v)?,
                None => DEFAULT_API_KEY_SCOPE.into(),
            };
            Ok((
                canonical_quota_bucket_key(&pf, SURFACE_API_KEY, &format!("{fp}:{sc}")),
                vec![],
            ))
        }
        CredentialBinding::Subscription {
            account_id,
            windows,
            ..
        } => {
            let acct = validate_identifier_slug("subscription.account_id", account_id)?;
            let mut seen = BTreeSet::new();
            let mut keys = Vec::new();
            let iter: Vec<&str> = if windows.is_empty() {
                vec![DEFAULT_SUBSCRIPTION_WINDOW]
            } else {
                windows.iter().map(String::as_str).collect()
            };
            for w in iter {
                let ws = validate_identifier_slug("subscription.window", w)?;
                if seen.insert(ws.clone()) {
                    keys.push(canonical_quota_bucket_key(
                        &rt,
                        SURFACE_SUBSCRIPTION,
                        &format!("{acct}:{ws}"),
                    ));
                }
            }
            Ok((keys.remove(0), keys))
        }
        CredentialBinding::Enterprise { pool_key, .. } => {
            let pk = pool_key.trim();
            let pf_prefix = format!("{pf}:");
            let rest = pk
                .strip_prefix(&pf_prefix)
                .filter(|r| !r.is_empty())
                .unwrap_or(pk);
            let (surf, bid) = rest.split_once(':').unwrap_or(("enterprise", rest));
            let surf_norm = surf.trim().to_ascii_lowercase();
            if surf_norm.is_empty()
                || matches!(surf_norm.as_str(), SURFACE_SUBSCRIPTION | SURFACE_API_KEY)
            {
                return Err(format!(
                    "enterprise pool_key '{pool_key}' cannot use reserved surface '{surf_norm}'"
                ));
            }
            let key = validate_bucket_key_str(&canonical_quota_bucket_key(&pf, &surf_norm, bid))?;
            Ok((key, vec![]))
        }
    }
}

fn is_subscription_bucket_key(key: &str) -> bool {
    let p: Vec<&str> = key.split(':').collect();
    p.len() >= 4 && p[1] == SURFACE_SUBSCRIPTION && p.iter().all(|s| !s.is_empty())
}

fn canonical_turn_dedup_key(rt: &str, sid: &str, tid: &str) -> String {
    format!("{rt}:{sid}:{tid}")
}

pub struct ReportContext<'a> {
    pub runtime_id: &'a str,
    pub agent_id: &'a str,
    pub session_id: &'a str,
    pub turn_id: &'a str,
    pub turn_seq: u64,
    pub task_id: Option<&'a str>,
    pub host: &'a str,
    pub ts_ms: i64,
}

fn usage_event_from_report(
    ctx: &ReportContext<'_>,
    r: &AgentUsageReport,
) -> Result<AgentUsageEvent, String> {
    let (primary, secondary) =
        effective_bucket_keys(&r.provider_family, ctx.runtime_id, &r.credential)?;
    let dedup_key = r
        .dedup_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Into::into)
        .unwrap_or_else(|| canonical_turn_dedup_key(ctx.runtime_id, ctx.session_id, ctx.turn_id));
    let mut cost = r.cost.clone();
    if matches!(r.credential, CredentialBinding::Subscription { .. }) {
        if cost.billed_usd.is_some_and(|v| v > 0.0) && cost.shadow_usd.is_none() {
            cost.shadow_usd = cost.billed_usd.take();
        } else {
            cost.billed_usd = None;
        }
        if cost.shadow_usd.is_some() && cost.cost_source == UsageCostSource::Unknown {
            cost.cost_source = UsageCostSource::SubscriptionShadow;
        }
    }
    Ok(AgentUsageEvent {
        id: AgentUsageEvent::compute_id(&dedup_key),
        ts_ms: ctx.ts_ms,
        dedup_key,
        provenance: UsageProvenance {
            agent_id: ctx.agent_id.into(),
            session_id: Some(ctx.session_id.into()),
            turn_id: Some(ctx.turn_id.into()),
            turn_seq: Some(ctx.turn_seq),
            task_id: ctx.task_id.map(Into::into),
            job: TokenJob::Interactive,
            host: ctx.host.into(),
            source_kind: r.source_kind,
            request_id: r.request_id.clone(),
        },
        target: UsageTarget {
            runtime_id: ctx.runtime_id.into(),
            provider_family: r.provider_family.trim().into(),
            model: r.model.trim().into(),
            credential: r.credential.clone(),
            effective_bucket_key: primary,
            secondary_bucket_keys: secondary,
            context_tier: r.context_tier,
            fast_mode: r.fast_mode,
        },
        tokens: r.tokens,
        cost,
        call: r.call.clone(),
        extra: redact_json(&r.extra),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum IngestOutcome {
    Inserted {
        event_id: String,
        effective_bucket_key: String,
    },
    Upgraded {
        event_id: String,
        effective_bucket_key: String,
        from: UsageSourceKind,
        to: UsageSourceKind,
    },
    Deduplicated {
        event_id: String,
        existing_source: UsageSourceKind,
        ignored_source: UsageSourceKind,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OriginUsageSlice {
    pub event_count: u64,
    pub totals: DisjointTokenUsage,
    pub billed_usd: f64,
    pub shadow_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct BucketUsageSummary {
    pub effective_bucket_key: String,
    pub is_subscription: bool,
    pub event_count: u64,
    pub totals: DisjointTokenUsage,
    pub billed_usd: f64,
    pub shadow_usd: f64,
    pub by_runtime: BTreeMap<String, OriginUsageSlice>,
    pub by_origin: BTreeMap<String, OriginUsageSlice>,
    pub by_agent: BTreeMap<String, OriginUsageSlice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_quota: Option<QuotaSnapshot>,
}

struct StoredEvent {
    seq: u64,
    origin: String,
    event: AgentUsageEvent,
}

#[derive(Default)]
struct BridgeState {
    next_seq: u64,
    by_dedup: BTreeMap<String, StoredEvent>,
    profiles: BTreeMap<String, QuotaProfile>,
    snapshots: BTreeMap<(String, String), QuotaSnapshot>,
}

/// Local in-memory session & bucket usage ledger with `LiveTurn > HarnessTranscript` precedence.
#[derive(Clone, Default)]
pub struct UsageBridge {
    state: Arc<Mutex<BridgeState>>,
}

impl UsageBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn quota_profiles(&self) -> Vec<QuotaProfile> {
        lock_or_recover(&self.state)
            .profiles
            .values()
            .cloned()
            .collect()
    }

    pub fn quota_snapshots(&self) -> Vec<QuotaSnapshot> {
        lock_or_recover(&self.state)
            .snapshots
            .values()
            .cloned()
            .collect()
    }

    pub fn bucket_summary(&self, key: &str) -> Option<BucketUsageSummary> {
        summarize(&lock_or_recover(&self.state), key)
    }

    pub fn ingest_event(
        &self,
        origin: &str,
        event: AgentUsageEvent,
    ) -> Result<IngestOutcome, String> {
        let (expected_rt, canon) = parse_origin(origin)?;
        let norm = normalize_usage_event(&expected_rt, &canon, event)?;
        let mut g = lock_or_recover(&self.state);
        if let Some(ex) = g.by_dedup.get_mut(&norm.dedup_key) {
            let (old, new) = (ex.event.provenance.source_kind, norm.provenance.source_kind);
            if new.precedence() <= old.precedence() {
                return Ok(IngestOutcome::Deduplicated {
                    event_id: ex.event.id.clone(),
                    existing_source: old,
                    ignored_source: new,
                });
            }
            let out = IngestOutcome::Upgraded {
                event_id: norm.id.clone(),
                effective_bucket_key: norm.target.effective_bucket_key.clone(),
                from: old,
                to: new,
            };
            ex.origin = canon;
            ex.event = norm;
            Ok(out)
        } else {
            g.next_seq += 1;
            let seq = g.next_seq;
            let out = IngestOutcome::Inserted {
                event_id: norm.id.clone(),
                effective_bucket_key: norm.target.effective_bucket_key.clone(),
            };
            g.by_dedup.insert(
                norm.dedup_key.clone(),
                StoredEvent {
                    seq,
                    origin: canon,
                    event: norm,
                },
            );
            Ok(out)
        }
    }

    pub fn ingest_report(
        &self,
        ctx: &ReportContext<'_>,
        r: &AgentUsageReport,
    ) -> Result<IngestOutcome, String> {
        let out = self.ingest_event(
            &agent_origin(ctx.runtime_id),
            usage_event_from_report(ctx, r)?,
        )?;
        for p in &r.quota_profiles {
            self.ingest_quota_profile(p.clone())?;
        }
        for s in &r.quota_snapshots {
            self.ingest_quota_snapshot(s.clone())?;
        }
        Ok(out)
    }

    pub fn ingest_quota_profile(&self, p: QuotaProfile) -> Result<(), String> {
        let mut p = p.normalized()?;
        p.bucket_key = validate_bucket_key_str(&p.bucket_key)?;
        lock_or_recover(&self.state)
            .profiles
            .insert(p.bucket_key.clone(), p);
        Ok(())
    }

    pub fn ingest_quota_snapshot(&self, s: QuotaSnapshot) -> Result<(), String> {
        let mut s = s.normalized()?;
        s.bucket_key = validate_bucket_key_str(&s.bucket_key)?;
        if s.remaining_fraction
            .is_some_and(|f| !f.is_finite() || !(0.0..=1.0).contains(&f))
        {
            return Err(format!("invalid remaining_fraction for '{}'", s.bucket_key));
        }
        let k = (s.bucket_key.clone(), s.constraint_id.clone());
        let mut g = lock_or_recover(&self.state);
        if g.snapshots.get(&k).is_none_or(|prev| s.ts_ms >= prev.ts_ms) {
            g.snapshots.insert(k, s);
        }
        Ok(())
    }

    pub fn session_snapshot(&self, sid: &str) -> RuntimeUsageSnapshot {
        let g = lock_or_recover(&self.state);
        let mut rows: Vec<&StoredEvent> = g
            .by_dedup
            .values()
            .filter(|s| s.event.provenance.session_id.as_deref() == Some(sid))
            .collect();
        rows.sort_by_key(|s| s.seq);
        let mut snap = RuntimeUsageSnapshot {
            session_id: Some(sid.into()),
            ..Default::default()
        };
        let mut bkeys = BTreeSet::new();
        for r in rows {
            snap.totals.accumulate(&r.event.tokens);
            snap.billed_usd += r.event.cost.billed_usd.unwrap_or(0.0);
            snap.shadow_usd += r.event.cost.shadow_usd.unwrap_or(0.0);
            bkeys.insert(r.event.target.effective_bucket_key.clone());
            bkeys.extend(r.event.target.secondary_bucket_keys.iter().cloned());
            snap.events.push(r.event.clone());
        }
        for k in &bkeys {
            if let Some(p) = g.profiles.get(k) {
                snap.quota_profiles.push(p.clone());
            }
            for ((bk, _), q) in &g.snapshots {
                if bk == k {
                    snap.quota_snapshots.push(q.clone());
                }
            }
        }
        snap
    }
}

fn parse_origin(raw: &str) -> Result<(String, String), String> {
    let t = raw.trim();
    if t == NATIVE_IMP_ORIGIN {
        return Ok((NATIVE_IMP_ORIGIN.into(), NATIVE_IMP_ORIGIN.into()));
    }
    let Some(rt) = parse_agent_origin(t) else {
        return Err(format!(
            "invalid usage origin '{raw}' (expected 'imp' or 'agent:<runtime>')"
        ));
    };
    let rt = validate_identifier_slug("origin.runtime_id", rt)?;
    let canon = agent_origin(&rt);
    Ok((rt, canon))
}

fn add_slice(map: &mut BTreeMap<String, OriginUsageSlice>, key: &str, ev: &AgentUsageEvent) {
    let s = map.entry(key.into()).or_default();
    s.event_count += 1;
    s.totals.accumulate(&ev.tokens);
    s.billed_usd += ev.cost.billed_usd.unwrap_or(0.0);
    s.shadow_usd += ev.cost.shadow_usd.unwrap_or(0.0);
}

fn tightest_snapshot(
    snaps: &BTreeMap<(String, String), QuotaSnapshot>,
    bucket_key: &str,
) -> Option<QuotaSnapshot> {
    snaps
        .iter()
        .filter(|((bk, _), _)| bk == bucket_key)
        .map(|(_, q)| q)
        .min_by(|a, b| {
            let fa = a.effective_remaining_fraction().unwrap_or(f64::INFINITY);
            let fb = b.effective_remaining_fraction().unwrap_or(f64::INFINITY);
            fa.total_cmp(&fb).then_with(|| b.ts_ms.cmp(&a.ts_ms))
        })
        .cloned()
}

fn summarize(g: &BridgeState, key: &str) -> Option<BucketUsageSummary> {
    let mut sum = BucketUsageSummary {
        effective_bucket_key: key.into(),
        is_subscription: is_subscription_bucket_key(key),
        event_count: 0,
        totals: DisjointTokenUsage::default(),
        billed_usd: 0.0,
        shadow_usd: 0.0,
        by_runtime: BTreeMap::new(),
        by_origin: BTreeMap::new(),
        by_agent: BTreeMap::new(),
        latest_quota: tightest_snapshot(&g.snapshots, key),
    };
    for s in g.by_dedup.values() {
        let ev = &s.event;
        if ev.target.effective_bucket_key == key
            || ev.target.secondary_bucket_keys.iter().any(|k| k == key)
        {
            sum.event_count += 1;
            sum.totals.accumulate(&ev.tokens);
            sum.billed_usd += ev.cost.billed_usd.unwrap_or(0.0);
            sum.shadow_usd += ev.cost.shadow_usd.unwrap_or(0.0);
            add_slice(&mut sum.by_runtime, &ev.target.runtime_id, ev);
            add_slice(&mut sum.by_origin, &s.origin, ev);
            add_slice(&mut sum.by_agent, &ev.provenance.agent_id, ev);
        }
    }
    (sum.event_count > 0 || sum.latest_quota.is_some()).then_some(sum)
}

fn normalize_usage_event(
    expected_rt: &str,
    canon_origin: &str,
    mut ev: AgentUsageEvent,
) -> Result<AgentUsageEvent, String> {
    if ev.target.runtime_id.trim() != expected_rt {
        return Err(format!(
            "origin '{canon_origin}' mismatches runtime_id='{}'",
            ev.target.runtime_id
        ));
    }
    if ev.target.model.trim().is_empty() || ev.provenance.agent_id.trim().is_empty() {
        return Err("target.model and provenance.agent_id must not be empty".into());
    }
    if [ev.cost.billed_usd, ev.cost.shadow_usd]
        .into_iter()
        .flatten()
        .any(|x| !x.is_finite() || x < 0.0)
    {
        return Err("cost USD values must be finite and >= 0".into());
    }
    let (primary, secondary) = effective_bucket_keys(
        &ev.target.provider_family,
        &ev.target.runtime_id,
        &ev.target.credential,
    )?;
    if !ev.target.effective_bucket_key.trim().is_empty()
        && ev.target.effective_bucket_key.trim() != primary
    {
        return Err(format!(
            "effective_bucket_key '{}' != canonical '{primary}'",
            ev.target.effective_bucket_key
        ));
    }
    ev.target.effective_bucket_key = primary.clone();
    if ev.target.secondary_bucket_keys.is_empty() {
        ev.target.secondary_bucket_keys = secondary;
    } else {
        let mut seen = BTreeSet::from([primary]);
        let mut deduped = Vec::with_capacity(ev.target.secondary_bucket_keys.len());
        for raw in &ev.target.secondary_bucket_keys {
            let k = validate_secondary_bucket_key(
                raw,
                &ev.target.provider_family,
                &ev.target.runtime_id,
                &ev.target.credential,
            )?;
            if seen.insert(k.clone()) {
                deduped.push(k);
            }
        }
        ev.target.secondary_bucket_keys = deduped;
    }
    if matches!(ev.target.credential, CredentialBinding::Subscription { .. })
        && ev.cost.billed_usd.is_some_and(|v| v > 0.0)
    {
        return Err("subscription usage must record shadow_usd, not positive billed_usd".into());
    }
    if ev
        .tokens
        .total_tokens
        .is_some_and(|t| t < ev.tokens.computed_total_tokens())
    {
        return Err("total_tokens cannot be smaller than disjoint token sum".into());
    }
    if ev.dedup_key.trim().is_empty() {
        let (Some(sid), Some(tid)) = (&ev.provenance.session_id, &ev.provenance.turn_id) else {
            return Err("usage event requires dedup_key or (session_id, turn_id)".into());
        };
        ev.dedup_key = canonical_turn_dedup_key(&ev.target.runtime_id, sid, tid);
    } else {
        ev.dedup_key = ev.dedup_key.trim().into();
    }
    if ev.id.trim().is_empty() {
        ev.id = AgentUsageEvent::compute_id(&ev.dedup_key);
    }
    ev.extra = redact_json(&ev.extra);
    Ok(ev)
}

fn validate_secondary_bucket_key(
    raw: &str,
    pf: &str,
    rt: &str,
    cred: &CredentialBinding,
) -> Result<String, String> {
    let k = validate_bucket_key_str(raw)?;
    match cred {
        CredentialBinding::ApiKey { key_fp8, .. } => {
            let fp = validate_key_fp8(key_fp8)?;
            let prefix = format!("{pf}:{SURFACE_API_KEY}:{fp}:");
            let Some(sc) = k.strip_prefix(&prefix) else {
                return Err(format!(
                    "secondary_bucket_key '{k}' must match canonical api_key prefix '{prefix}<scope>'"
                ));
            };
            let sc = validate_identifier_slug("api_key.scope", sc)?;
            Ok(canonical_quota_bucket_key(
                pf,
                SURFACE_API_KEY,
                &format!("{fp}:{sc}"),
            ))
        }
        CredentialBinding::Subscription { account_id, .. } => {
            let acct = validate_identifier_slug("subscription.account_id", account_id)?;
            let prefix = format!("{rt}:{SURFACE_SUBSCRIPTION}:{acct}:");
            let Some(win) = k.strip_prefix(&prefix) else {
                return Err(format!(
                    "secondary_bucket_key '{k}' must match canonical subscription prefix '{prefix}<window>'"
                ));
            };
            let win = validate_identifier_slug("subscription.window", win)?;
            Ok(canonical_quota_bucket_key(
                rt,
                SURFACE_SUBSCRIPTION,
                &format!("{acct}:{win}"),
            ))
        }
        CredentialBinding::Enterprise { .. } => {
            let prefix = format!("{pf}:");
            let Some(rest) = k.strip_prefix(&prefix) else {
                return Err(format!(
                    "secondary_bucket_key '{k}' must match provider_family prefix '{prefix}<surface>:<id>'"
                ));
            };
            let Some((surf, bid)) = rest.split_once(':') else {
                return Err(format!(
                    "secondary_bucket_key '{k}' must include '<surface>:<id>' after '{prefix}'"
                ));
            };
            let surf_norm = surf.to_ascii_lowercase();
            if matches!(surf_norm.as_str(), SURFACE_SUBSCRIPTION | SURFACE_API_KEY) {
                return Err(format!(
                    "enterprise secondary_bucket_key '{k}' cannot use reserved surface '{surf_norm}'"
                ));
            }
            validate_bucket_key_str(&canonical_quota_bucket_key(pf, &surf_norm, bid))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HookEventKind {
    PreToolUse,
    PostToolUse,
    Stop,
    Notification,
    SubagentStop,
}

impl HookEventKind {
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "PreToolUse" | "pre_tool_use" => Ok(Self::PreToolUse),
            "PostToolUse" | "post_tool_use" => Ok(Self::PostToolUse),
            "Stop" | "stop" => Ok(Self::Stop),
            "Notification" | "notification" => Ok(Self::Notification),
            "SubagentStop" | "subagent_stop" => Ok(Self::SubagentStop),
            other => Err(format!(
                "unsupported hook event '{other}' (expected PreToolUse, PostToolUse, Stop, Notification, or SubagentStop)"
            )),
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::PreToolUse => "PreToolUse",
            Self::PostToolUse => "PostToolUse",
            Self::Stop => "Stop",
            Self::Notification => "Notification",
            Self::SubagentStop => "SubagentStop",
        }
    }
}

/// Quotes `raw` as a single POSIX shell literal token (safe for `/bin/sh -c`).
pub(crate) fn shell_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', "'\\''"))
}

fn parse_http_host_port(rest: &str) -> Option<(&str, Option<u16>)> {
    let host_port = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host_port.is_empty() || host_port.contains('@') {
        return None;
    }
    let (host, port_opt) = if let Some(bracketed) = host_port.strip_prefix('[') {
        let (h, tail) = bracketed.split_once(']')?;
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':')?)
        };
        (h, port)
    } else if let Some((h, p)) = host_port.split_once(':') {
        (h, Some(p))
    } else {
        (host_port, None)
    };
    let port = match port_opt {
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok()?)
        }
        Some(_) => return None,
        None => None,
    };
    Some((host, port))
}

fn is_strict_loopback_http_url(url: &str) -> bool {
    let s = url.trim().to_ascii_lowercase();
    let Some(rest) = s.strip_prefix("http://") else {
        return false;
    };
    parse_http_host_port(rest).is_some_and(|(host, port)| {
        matches!(host, "127.0.0.1" | "::1") && port.is_some_and(|p| p > 0)
    })
}

/// Validates that a coordinator-minted ephemeral bridge file path is absolute, a non-symlink
/// regular file, and owner-only (`mode & 0o077 == 0` on Unix).
pub(crate) fn validate_private_bridge_file(
    path: &Path,
    label: &str,
) -> Result<std::fs::Metadata, String> {
    if !path.is_absolute() {
        return Err(format!("{label} must be an absolute path"));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("{label} '{}' is unreadable: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "{label} '{}' must be a regular non-symlink file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{label} '{}' must not be group- or world-accessible (mode {mode:04o})",
                path.display()
            ));
        }
    }
    Ok(meta)
}

fn zero_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *std::hint::black_box(b) = std::hint::black_box(0);
    }
    std::sync::atomic::compiler_fence(Ordering::SeqCst);
}

fn read_loopback_mcp_bearer_token(
    mount: &McpMountSpec,
    bridges: Option<&SessionBridgeRefs>,
) -> Result<Option<ZeroizingSecret>, String> {
    let Some(refs) = bridges else {
        return Ok(None);
    };
    let Some(raw_path) = refs
        .mcp_token_file
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    let expected_name = refs
        .mcp_mount_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(IMPROMPTU_MCP_MOUNT_NAME);
    if mount.name.trim() != expected_name || !mount.has_bearer_auth {
        return Ok(None);
    }
    let McpMountTransport::StreamableHttp { url } = &mount.transport else {
        return Err(format!(
            "MCP mount '{expected_name}' has mcp_token_file but is not Streamable HTTP"
        ));
    };
    if !is_strict_loopback_http_url(url) {
        return Err(format!(
            "refusing to attach mcp_token_file to non-loopback MCP mount '{expected_name}'"
        ));
    }

    let path = Path::new(raw_path);
    let meta = validate_private_bridge_file(path, "mcp_token_file")?;
    if meta.len() > MAX_MCP_BEARER_TOKEN_BYTES as u64 {
        return Err(format!(
            "mcp_token_file '{}' exceeds {MAX_MCP_BEARER_TOKEN_BYTES} bytes",
            path.display()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("open mcp_token_file '{}': {e}", path.display()))?;
    let fmeta = file
        .metadata()
        .map_err(|e| format!("stat mcp_token_file '{}': {e}", path.display()))?;
    if !fmeta.file_type().is_file() {
        return Err(format!(
            "mcp_token_file '{}' is no longer a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if fmeta.dev() != meta.dev()
            || fmeta.ino() != meta.ino()
            || (fmeta.permissions().mode() & 0o077) != 0
        {
            return Err(format!(
                "mcp_token_file '{}' changed identity or permissions while opening",
                path.display()
            ));
        }
    }
    let mut buf = Vec::with_capacity(MAX_MCP_BEARER_TOKEN_BYTES + 1);
    if let Err(e) = file
        .take((MAX_MCP_BEARER_TOKEN_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        zero_bytes(&mut buf);
        return Err(format!("read mcp_token_file '{}': {e}", path.display()));
    }
    if buf.len() > MAX_MCP_BEARER_TOKEN_BYTES {
        zero_bytes(&mut buf);
        return Err(format!(
            "mcp_token_file '{}' exceeds {MAX_MCP_BEARER_TOKEN_BYTES} bytes",
            path.display()
        ));
    }
    let res = match std::str::from_utf8(&buf) {
        Ok(text) => {
            let trimmed = text.trim_end_matches(['\r', '\n']);
            let valid = !trimmed.is_empty()
                && trimmed.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
                });
            if valid {
                Ok(Some(ZeroizingSecret::new(trimmed)))
            } else {
                Err(format!(
                    "mcp_token_file '{}' must contain a non-empty ASCII bearer token",
                    path.display()
                ))
            }
        }
        Err(_) => Err(format!(
            "mcp_token_file '{}' is not valid UTF-8",
            path.display()
        )),
    };
    zero_bytes(&mut buf);
    res
}

/// Resolves the unique MCP mount bound to `bridges.mcp_token_file`, failing closed on duplicate
/// matches or case-insensitive mount-name collisions.
pub(crate) fn resolve_loopback_mcp_bearer_mount(
    mounts: &[McpMountSpec],
    bridges: Option<&SessionBridgeRefs>,
) -> Result<Option<(usize, String, ZeroizingSecret)>, String> {
    let mut found: Option<(usize, String, ZeroizingSecret)> = None;
    for (idx, mount) in mounts.iter().enumerate() {
        if let Some(token) = read_loopback_mcp_bearer_token(mount, bridges)? {
            let name = mount.name.trim().to_string();
            if found.is_some() {
                return Err(format!(
                    "duplicate MCP mount '{name}' matches loopback mcp_token_file"
                ));
            }
            found = Some((idx, name, token));
        }
    }
    if let Some((bound_idx, ref bound_name, _)) = found {
        for (idx, mount) in mounts.iter().enumerate() {
            if idx != bound_idx && mount.name.trim().eq_ignore_ascii_case(bound_name) {
                return Err(format!(
                    "MCP mount '{}' collides with bearer-bound loopback mount '{bound_name}'",
                    mount.name.trim()
                ));
            }
        }
    }
    Ok(found)
}
