//! Unified `effective_bucket_key` usage & quota bridge: shared `key_fp8` API-key buckets vs
//! isolated `<runtime>:sub:<account>:<window>` subscription buckets, strict source-of-truth
//! precedence deduplication, and `origin = "agent:<runtime>"` single-ingest enforcement.

use crate::wire::{
    agent_origin, canonical_quota_bucket_key, is_agent_runtime_origin, parse_agent_origin,
    validate_identifier_slug, AgentUsageEvent, AgentUsageReport, CredentialBinding,
    DisjointTokenUsage, QuotaProfile, QuotaSnapshot, RuntimeUsageSnapshot, TokenJob,
    UsageCostSource, UsageProvenance, UsageSourceKind, UsageTarget, NATIVE_IMP_ORIGIN,
};
use impromptu_core::lock_or_recover;
use impromptu_core::redact::redact_json;
use impromptu_store::hmac_sha256;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

pub const SURFACE_API_KEY: &str = "api_key";
pub const SURFACE_SUBSCRIPTION: &str = "sub";
pub const DEFAULT_API_KEY_SCOPE: &str = "default";
pub const DEFAULT_SUBSCRIPTION_WINDOW: &str = "rolling";
pub const KEY_FP8_HEX_LEN: usize = 8;
pub const AMBIENT_ENV_SECRET_SLOT_PREFIX: &str = "env:";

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
    /// Classifies a `ScopedSecretEnv::slot()` string as ambient `env:` vs explicitly stored.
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

/// Concrete credential track bound to a single runtime session or pooled child process.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveCredentialMode {
    CliLogin,
    ApiKey,
}

impl EffectiveCredentialMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliLogin => "cli_login",
            Self::ApiKey => "api_key",
        }
    }
}

/// Pure, ambient-safe credential-track selector shared across peer agent runtimes.
///
/// Under [`RuntimeCredentialMode::Auto`], an explicitly stored `SecretStore` key wins, an active
/// CLI subscription login beats an unrequested ambient `env:` API key, and an ambient `env:` key
/// is used only when the CLI is not signed in.
pub const fn select_effective_credential(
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

/// Shared deterministic per-host fallback salt for [`compute_key_fp8`] when a runtime plugin is
/// not given an explicit `host_salt`, so peer runtimes (in-process and OOP stdio) derive identical
/// `key_fp8` quota buckets for the same shared API key.
pub fn default_key_fp8_host_salt() -> Vec<u8> {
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
pub fn compute_key_fp8(host_salt: &[u8], api_key_secret: &str) -> Result<String, String> {
    let sec = api_key_secret.trim().as_bytes();
    if host_salt.is_empty() || sec.is_empty() {
        return Err("host_salt and api_key_secret must not be empty".into());
    }
    Ok(hex::encode(&hmac_sha256(host_salt, &[sec])[..4]))
}

pub fn validate_key_fp8(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    (s.len() == KEY_FP8_HEX_LEN
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| s.into())
    .ok_or_else(|| "key_fp8 must be 8 lowercase hex chars (never pass raw API keys)".into())
}

/// Computes `(primary, secondary)` `effective_bucket_key`s:
/// - `ApiKey` -> `<provider_family>:api_key:<key_fp8>:<scope>` (merges `imp` + peer agents)
/// - `Subscription` -> `<runtime_id>:sub:<account_id>:<window>` (isolated per runtime + window)
/// - `Enterprise` -> `<provider_family>:<surface>:<pool_id>`
pub fn effective_bucket_keys(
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

pub fn effective_bucket_key(
    pf: &str,
    rt: &str,
    cred: &CredentialBinding,
) -> Result<String, String> {
    effective_bucket_keys(pf, rt, cred).map(|(p, _)| p)
}

pub fn is_subscription_bucket_key(key: &str) -> bool {
    let p: Vec<&str> = key.split(':').collect();
    p.len() >= 4 && p[1] == SURFACE_SUBSCRIPTION && p.iter().all(|s| !s.is_empty())
}

pub fn validate_bucket_key_str(raw: &str) -> Result<String, String> {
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

pub fn should_skip_legacy_trace_ingest(origin: Option<&str>) -> bool {
    origin.is_some_and(is_agent_runtime_origin)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValidatedOrigin {
    NativeImp,
    AgentRuntime(String),
}

impl ValidatedOrigin {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s == NATIVE_IMP_ORIGIN {
            return Ok(Self::NativeImp);
        }
        let rt = parse_agent_origin(s)
            .ok_or_else(|| format!("origin '{raw}' must be 'imp' or 'agent:<rt>'"))?;
        Ok(Self::AgentRuntime(validate_identifier_slug(
            "runtime_id",
            rt,
        )?))
    }
    pub fn canonical(&self) -> String {
        match self {
            Self::NativeImp => NATIVE_IMP_ORIGIN.into(),
            Self::AgentRuntime(r) => agent_origin(r),
        }
    }
}

pub fn canonical_turn_dedup_key(rt: &str, sid: &str, tid: &str) -> String {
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

pub fn usage_event_from_report(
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

pub type UsageForwarder = Arc<dyn Fn(&str, &AgentUsageEvent) + Send + Sync>;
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
    forwarder: Option<UsageForwarder>,
}

#[derive(Clone, Default)]
pub struct UsageBridge {
    state: Arc<Mutex<BridgeState>>,
}

impl UsageBridge {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_forwarder(f: UsageForwarder) -> Self {
        Self {
            state: Arc::new(Mutex::new(BridgeState {
                forwarder: Some(f),
                ..Default::default()
            })),
        }
    }
    pub fn event_count(&self) -> usize {
        lock_or_recover(&self.state).by_dedup.len()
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

    pub fn events(&self) -> Vec<AgentUsageEvent> {
        let g = lock_or_recover(&self.state);
        let mut v: Vec<&StoredEvent> = g.by_dedup.values().collect();
        v.sort_by_key(|s| s.seq);
        v.into_iter().map(|s| s.event.clone()).collect()
    }

    pub fn ingest_event(
        &self,
        origin: &str,
        event: AgentUsageEvent,
    ) -> Result<IngestOutcome, String> {
        let vo = ValidatedOrigin::parse(origin)?;
        let norm = normalize(&vo, event)?;
        let canon = vo.canonical();
        let (out, fwd) = {
            let mut g = lock_or_recover(&self.state);
            let fwd = g.forwarder.clone();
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
                ex.origin = canon.clone();
                ex.event = norm.clone();
                (out, fwd)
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
                        origin: canon.clone(),
                        event: norm.clone(),
                    },
                );
                (out, fwd)
            }
        };
        if let Some(cb) = fwd {
            cb(&canon, &norm);
        }
        Ok(out)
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

    pub fn all_bucket_summaries(&self) -> Vec<BucketUsageSummary> {
        let g = lock_or_recover(&self.state);
        let mut keys: BTreeSet<String> = g.snapshots.keys().map(|(b, _)| b.clone()).collect();
        for s in g.by_dedup.values() {
            keys.insert(s.event.target.effective_bucket_key.clone());
            keys.extend(s.event.target.secondary_bucket_keys.iter().cloned());
        }
        keys.into_iter().filter_map(|k| summarize(&g, &k)).collect()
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

fn normalize(origin: &ValidatedOrigin, mut ev: AgentUsageEvent) -> Result<AgentUsageEvent, String> {
    let expected = match origin {
        ValidatedOrigin::NativeImp => NATIVE_IMP_ORIGIN,
        ValidatedOrigin::AgentRuntime(r) => r,
    };
    if ev.target.runtime_id.trim() != expected {
        return Err(format!(
            "origin '{}' mismatches runtime_id='{}'",
            origin.canonical(),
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
        let mut seen = BTreeSet::from([primary.clone()]);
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
