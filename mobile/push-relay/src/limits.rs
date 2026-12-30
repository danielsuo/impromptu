//! Bounded TTL/LRU tables, ephemeral revocation tombstones, and zero-PII token buckets.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use ipnet::IpNet;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::server::Clock;

type HmacSha256 = Hmac<Sha256>;

const MINUTE_MS: u64 = 60 * 1000;
const HOUR_MS: u64 = 3600 * 1000;
const DAY_MS: u64 = 86_400 * 1000;

/// Rate-limit and bounded-memory table configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimitsConfig {
    /// Per-route burst ceiling (tokens refilled over 1 minute).
    pub route_burst_per_min: u64,
    /// Per-route daily ceiling (tokens refilled over 24 hours).
    pub route_daily_limit: u64,
    /// Stricter per-route hourly ceiling for `silent` background pushes.
    pub route_silent_per_hour: u64,
    /// Per-IP-prefix (`/32` IPv4, `/64` IPv6) ceiling per minute.
    pub ip_per_min: u64,
    /// Maximum entries in the `sha256(route_id)` revocation tombstone table.
    pub max_tombstones: usize,
    /// Maximum entries in the per-route rate-limit table.
    pub max_route_buckets: usize,
    /// Maximum entries in the per-IP-prefix rate-limit table.
    pub max_ip_buckets: usize,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        Self {
            route_burst_per_min: 30,
            route_daily_limit: 500,
            route_silent_per_hour: 4,
            ip_per_min: 120,
            max_tombstones: 100_000,
            max_route_buckets: 100_000,
            max_ip_buckets: 100_000,
        }
    }
}

impl LimitsConfig {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        if self.route_burst_per_min == 0
            || self.route_daily_limit == 0
            || self.route_silent_per_hour == 0
            || self.ip_per_min == 0
        {
            return Err("all rate-limit capacities must be >= 1");
        }
        if self.max_tombstones == 0 || self.max_route_buckets == 0 || self.max_ip_buckets == 0 {
            return Err("all table capacity caps must be >= 1");
        }
        Ok(())
    }
}

struct CacheEntry<V> {
    value: V,
    expires_at_ms: i64,
    seq: u64,
}

/// Deterministic `O(log N)` bounded map keyed by 32-byte digests with TTL-first, LRU-second eviction.
struct BoundedTtlLru<V> {
    capacity: usize,
    next_seq: u64,
    lru_evictions: u64,
    max_purged_ms: i64,
    entries: HashMap<[u8; 32], CacheEntry<V>>,
    by_expiry: BTreeSet<(i64, [u8; 32])>,
    by_lru: BTreeSet<(u64, [u8; 32])>,
}

impl<V> BoundedTtlLru<V> {
    fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            next_seq: 0,
            lru_evictions: 0,
            max_purged_ms: i64::MIN,
            entries: HashMap::new(),
            by_expiry: BTreeSet::new(),
            by_lru: BTreeSet::new(),
        }
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    fn purge_expired(&mut self, now_ms: i64) {
        self.max_purged_ms = self.max_purged_ms.max(now_ms);
        while let Some(&(exp, key)) = self.by_expiry.first() {
            if exp > now_ms {
                break;
            }
            self.by_expiry.pop_first();
            if let Some(entry) = self.entries.remove(&key) {
                self.by_lru.remove(&(entry.seq, key));
            }
        }
    }

    fn remove_key(&mut self, key: &[u8; 32]) {
        if let Some(entry) = self.entries.remove(key) {
            self.by_expiry.remove(&(entry.expires_at_ms, *key));
            self.by_lru.remove(&(entry.seq, *key));
        }
    }

    fn evict_lru_to_fit(&mut self) {
        while self.entries.len() >= self.capacity {
            let Some((_, victim)) = self.by_lru.pop_first() else {
                break;
            };
            if let Some(entry) = self.entries.remove(&victim) {
                self.by_expiry.remove(&(entry.expires_at_ms, victim));
                self.lru_evictions = self.lru_evictions.saturating_add(1);
            }
        }
    }

    fn touch(&mut self, key: &[u8; 32]) -> bool {
        let Some(old_seq) = self.entries.get(key).map(|e| e.seq) else {
            return false;
        };
        let new_seq = self.alloc_seq();
        self.by_lru.remove(&(old_seq, *key));
        self.by_lru.insert((new_seq, *key));
        if let Some(entry) = self.entries.get_mut(key) {
            entry.seq = new_seq;
        }
        true
    }

    fn insert_or_extend(
        &mut self,
        key: [u8; 32],
        value: V,
        expires_at_ms: i64,
        now_ms: i64,
    ) -> bool {
        self.purge_expired(now_ms);
        if expires_at_ms <= self.max_purged_ms {
            return false;
        }
        if let Some((old_exp, old_seq)) = self.entries.get(&key).map(|e| (e.expires_at_ms, e.seq)) {
            let new_exp = old_exp.max(expires_at_ms);
            let new_seq = self.alloc_seq();
            self.by_expiry.remove(&(old_exp, key));
            self.by_lru.remove(&(old_seq, key));
            self.by_expiry.insert((new_exp, key));
            self.by_lru.insert((new_seq, key));
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.value = value;
                entry.expires_at_ms = new_exp;
                entry.seq = new_seq;
            }
            return true;
        }
        self.evict_lru_to_fit();
        let seq = self.alloc_seq();
        self.by_expiry.insert((expires_at_ms, key));
        self.by_lru.insert((seq, key));
        self.entries.insert(
            key,
            CacheEntry {
                value,
                expires_at_ms,
                seq,
            },
        );
        true
    }

    fn update_or_insert<R>(
        &mut self,
        key: [u8; 32],
        now_ms: i64,
        init: impl FnOnce() -> V,
        apply: impl FnOnce(&mut V) -> (R, i64),
    ) -> R {
        self.purge_expired(now_ms);
        if let Some(entry) = self.entries.get_mut(&key) {
            let old_exp = entry.expires_at_ms;
            let old_seq = entry.seq;
            let (out, new_exp) = apply(&mut entry.value);
            if new_exp <= now_ms {
                self.remove_key(&key);
                return out;
            }
            let new_seq = self.alloc_seq();
            self.by_expiry.remove(&(old_exp, key));
            self.by_lru.remove(&(old_seq, key));
            self.by_expiry.insert((new_exp, key));
            self.by_lru.insert((new_seq, key));
            if let Some(entry) = self.entries.get_mut(&key) {
                entry.expires_at_ms = new_exp;
                entry.seq = new_seq;
            }
            return out;
        }
        let mut value = init();
        let (out, new_exp) = apply(&mut value);
        if new_exp > now_ms {
            self.evict_lru_to_fit();
            let seq = self.alloc_seq();
            self.by_expiry.insert((new_exp, key));
            self.by_lru.insert((seq, key));
            self.entries.insert(
                key,
                CacheEntry {
                    value,
                    expires_at_ms: new_exp,
                    seq,
                },
            );
        }
        out
    }

    fn stats(&mut self, now_ms: i64) -> (usize, u64) {
        self.purge_expired(now_ms);
        (self.entries.len(), self.lru_evictions)
    }
}

/// Exact-integer token bucket: 1 token equals `window_ms` units and refills at `capacity` units/ms.
struct TokenBucket {
    capacity: u128,
    one_token: u128,
    max_units: u128,
    units: u128,
    last_ms: i64,
}

impl TokenBucket {
    fn new(capacity: u64, window_ms: u64, now_ms: i64) -> Self {
        let cap = u128::from(capacity.max(1));
        let one_token = u128::from(window_ms.max(1));
        let max_units = cap.saturating_mul(one_token);
        Self {
            capacity: cap,
            one_token,
            max_units,
            units: max_units,
            last_ms: now_ms,
        }
    }

    fn refill(&mut self, now_ms: i64) {
        if now_ms <= self.last_ms {
            return;
        }
        let elapsed = u128::from(now_ms.abs_diff(self.last_ms));
        let gained = elapsed.saturating_mul(self.capacity);
        self.units = self.units.saturating_add(gained).min(self.max_units);
        self.last_ms = now_ms;
    }

    fn retry_after_secs(&self) -> Option<u64> {
        if self.units >= self.one_token {
            return None;
        }
        let deficit = self.one_token - self.units;
        let wait_ms = deficit.div_ceil(self.capacity);
        let wait_secs = wait_ms.div_ceil(1000).max(1);
        Some(u64::try_from(wait_secs).unwrap_or(u64::MAX))
    }

    fn consume_one(&mut self) {
        self.units = self.units.saturating_sub(self.one_token);
    }

    fn full_at_ms(&self, now_ms: i64) -> i64 {
        let missing = self.max_units.saturating_sub(self.units);
        if missing == 0 {
            return now_ms;
        }
        let rem_ms = missing.div_ceil(self.capacity);
        let rem_i64 = i64::try_from(rem_ms).unwrap_or(i64::MAX);
        self.last_ms.max(now_ms).saturating_add(rem_i64)
    }
}

struct RouteBuckets {
    burst: TokenBucket,
    daily: TokenBucket,
    silent: TokenBucket,
}

impl RouteBuckets {
    fn new(cfg: &LimitsConfig, now_ms: i64) -> Self {
        Self {
            burst: TokenBucket::new(cfg.route_burst_per_min, MINUTE_MS, now_ms),
            daily: TokenBucket::new(cfg.route_daily_limit, DAY_MS, now_ms),
            silent: TokenBucket::new(cfg.route_silent_per_hour, HOUR_MS, now_ms),
        }
    }

    fn try_consume(&mut self, is_silent: bool, now_ms: i64) -> (Result<(), u64>, i64) {
        self.burst.refill(now_ms);
        self.daily.refill(now_ms);
        self.silent.refill(now_ms);

        let mut wait: Option<u64> = None;
        for candidate in [
            self.burst.retry_after_secs(),
            self.daily.retry_after_secs(),
            if is_silent {
                self.silent.retry_after_secs()
            } else {
                None
            },
        ]
        .into_iter()
        .flatten()
        {
            wait = Some(wait.map_or(candidate, |cur| cur.max(candidate)));
        }

        let outcome = match wait {
            Some(retry_after) => Err(retry_after),
            None => {
                self.burst.consume_one();
                self.daily.consume_one();
                if is_silent {
                    self.silent.consume_one();
                }
                Ok(())
            }
        };
        let exp = self
            .burst
            .full_at_ms(now_ms)
            .max(self.daily.full_at_ms(now_ms))
            .max(self.silent.full_at_ms(now_ms));
        (outcome, exp)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TableStats {
    pub active_tombstones: usize,
    pub tombstone_lru_evictions: u64,
    pub active_route_buckets: usize,
    pub route_bucket_lru_evictions: u64,
    pub active_ip_buckets: usize,
    pub ip_bucket_lru_evictions: u64,
}

/// Outcome of checking route expiry and revocation under the tombstone lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RouteStatus {
    Active,
    Revoked,
    Expired,
}

/// Separate-lock ephemeral abuse-control state (zero raw IPs, tokens, or `route_id`s).
pub(crate) struct AbuseGuard {
    cfg: LimitsConfig,
    clock: Arc<dyn Clock>,
    boot_salt: Zeroizing<[u8; 32]>,
    trusted_proxies: Vec<IpNet>,
    tombstones: Mutex<BoundedTtlLru<()>>,
    routes: Mutex<BoundedTtlLru<RouteBuckets>>,
    ips: Mutex<BoundedTtlLru<TokenBucket>>,
}

impl AbuseGuard {
    pub(crate) fn new(
        cfg: LimitsConfig,
        trusted_proxies: Vec<IpNet>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, &'static str> {
        cfg.validate()?;
        let mut salt = Zeroizing::new([0u8; 32]);
        OsRng
            .try_fill_bytes(salt.as_mut())
            .map_err(|_| "failed to draw ephemeral boot salt from OS RNG")?;
        Ok(Self {
            cfg,
            clock,
            boot_salt: salt,
            trusted_proxies,
            tombstones: Mutex::new(BoundedTtlLru::new(cfg.max_tombstones)),
            routes: Mutex::new(BoundedTtlLru::new(cfg.max_route_buckets)),
            ips: Mutex::new(BoundedTtlLru::new(cfg.max_ip_buckets)),
        })
    }

    /// Linearizes `exp_ms` against the monotonic tombstone purge watermark so
    /// neither a concurrent purge nor a backward clock step revives a purged route.
    pub(crate) fn check_route_status(&self, route_hash: &[u8; 32], exp_ms: i64) -> RouteStatus {
        let mut guard = self.tombstones.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = self.clock.now_ms();
        guard.purge_expired(now_ms);
        if exp_ms <= guard.max_purged_ms {
            return RouteStatus::Expired;
        }
        if guard.touch(route_hash) {
            RouteStatus::Revoked
        } else {
            RouteStatus::Active
        }
    }

    /// Records a revocation tombstone unless `exp_ms` is already at or behind
    /// the current clock or monotonic purge watermark.
    pub(crate) fn revoke(&self, route_hash: [u8; 32], exp_ms: i64) -> bool {
        let mut guard = self.tombstones.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = self.clock.now_ms();
        guard.insert_or_extend(route_hash, (), exp_ms, now_ms)
    }

    pub(crate) fn check_ip(&self, peer_ip: Option<IpAddr>, headers: &HeaderMap) -> Result<(), u64> {
        let client_ip = resolve_client_ip(peer_ip, headers, &self.trusted_proxies);
        let key = hash_ip_prefix(self.boot_salt.as_slice(), client_ip);
        let cap = self.cfg.ip_per_min;
        let mut guard = self.ips.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = self.clock.now_ms();
        guard.update_or_insert(
            key,
            now_ms,
            || TokenBucket::new(cap, MINUTE_MS, now_ms),
            |bucket| {
                bucket.refill(now_ms);
                let res = match bucket.retry_after_secs() {
                    Some(secs) => Err(secs),
                    None => {
                        bucket.consume_one();
                        Ok(())
                    }
                };
                (res, bucket.full_at_ms(now_ms))
            },
        )
    }

    pub(crate) fn check_route(&self, route_hash: [u8; 32], is_silent: bool) -> Result<(), u64> {
        let cfg = self.cfg;
        let mut guard = self.routes.lock().unwrap_or_else(|e| e.into_inner());
        let now_ms = self.clock.now_ms();
        guard.update_or_insert(
            route_hash,
            now_ms,
            || RouteBuckets::new(&cfg, now_ms),
            |buckets| buckets.try_consume(is_silent, now_ms),
        )
    }

    pub(crate) fn stats(&self) -> TableStats {
        let (active_tombstones, tombstone_lru_evictions) = {
            let mut guard = self.tombstones.lock().unwrap_or_else(|e| e.into_inner());
            guard.stats(self.clock.now_ms())
        };
        let (active_route_buckets, route_bucket_lru_evictions) = {
            let mut guard = self.routes.lock().unwrap_or_else(|e| e.into_inner());
            guard.stats(self.clock.now_ms())
        };
        let (active_ip_buckets, ip_bucket_lru_evictions) = {
            let mut guard = self.ips.lock().unwrap_or_else(|e| e.into_inner());
            guard.stats(self.clock.now_ms())
        };
        TableStats {
            active_tombstones,
            tombstone_lru_evictions,
            active_route_buckets,
            route_bucket_lru_evictions,
            active_ip_buckets,
            ip_bucket_lru_evictions,
        }
    }
}

fn is_trusted_ip(ip: IpAddr, trusted_proxies: &[IpNet]) -> bool {
    let canon = ip.to_canonical();
    trusted_proxies
        .iter()
        .any(|net| net.contains(&ip) || net.contains(&canon))
}

/// Resolves the effective client IP, walking `X-Forwarded-For` right-to-left only
/// when the immediate peer matches `trusted_proxies`.
fn resolve_client_ip(
    peer_ip: Option<IpAddr>,
    headers: &HeaderMap,
    trusted_proxies: &[IpNet],
) -> Option<IpAddr> {
    let peer = peer_ip?;
    let canon_peer = peer.to_canonical();
    if !is_trusted_ip(peer, trusted_proxies) {
        return Some(canon_peer);
    }

    let values: Vec<_> = headers.get_all("x-forwarded-for").iter().collect();
    let mut leftmost_trusted = None;
    for val in values.into_iter().rev() {
        for part in val.as_bytes().split(|&b| b == b',').rev() {
            let Some(hop) = std::str::from_utf8(part)
                .ok()
                .and_then(|s| s.trim().parse::<IpAddr>().ok())
            else {
                return Some(canon_peer);
            };
            let canon_hop = hop.to_canonical();
            if !is_trusted_ip(hop, trusted_proxies) {
                return Some(canon_hop);
            }
            leftmost_trusted = Some(canon_hop);
        }
    }
    Some(leftmost_trusted.unwrap_or(canon_peer))
}

/// Computes `HMAC-SHA256(boot_salt, ip_prefix)` over `/32` IPv4 or `/64` IPv6.
fn hash_ip_prefix(boot_salt: &[u8], ip: Option<IpAddr>) -> [u8; 32] {
    let mut mac =
        HmacSha256::new_from_slice(boot_salt).expect("HMAC-SHA256 accepts arbitrary key length");
    match ip.as_ref().map(IpAddr::to_canonical) {
        None => mac.update(&[0u8]),
        Some(IpAddr::V4(v4)) => {
            mac.update(&[4u8]);
            mac.update(&v4.octets());
        }
        Some(IpAddr::V6(v6)) => {
            mac.update(&[6u8]);
            mac.update(&v6.octets()[..8]);
        }
    }
    mac.finalize().into_bytes().into()
}
