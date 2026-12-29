//! Bounded per-client-IP and global token-bucket rate limiter for `StaticUiHost` `POST /api/frame`
//! (`INV-TOPO-05`, `specs/service-topology.md` §3.3).

use crate::auth::{client_ip_from_request, is_trusted_proxy_peer, TrustedProxy};
use crate::settings::IpCidr;
use axum::body::Bytes;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use impromptu_core::lock_or_recover;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Default per-client burst/window allowance for `POST /api/frame`.
pub const DEFAULT_FRAME_PER_CLIENT_LIMIT: u32 = 60;
/// Default global burst/window allowance across all clients for `POST /api/frame`.
pub const DEFAULT_FRAME_GLOBAL_LIMIT: u32 = 300;
/// Default refill window for `POST /api/frame` token buckets.
pub const DEFAULT_FRAME_RATE_WINDOW: Duration = Duration::from_secs(60);
/// Default maximum tracked client IP entries before LRU/idle eviction.
pub const DEFAULT_FRAME_MAX_TRACKED_IPS: usize = 4096;

/// Rate-limit configuration for [`super::StaticUiHost`] `POST /api/frame`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameRateLimitConfig {
    pub per_client_capacity: u32,
    pub global_capacity: u32,
    pub window: Duration,
    pub max_tracked_ips: usize,
}

impl Default for FrameRateLimitConfig {
    fn default() -> Self {
        Self {
            per_client_capacity: DEFAULT_FRAME_PER_CLIENT_LIMIT,
            global_capacity: DEFAULT_FRAME_GLOBAL_LIMIT,
            window: DEFAULT_FRAME_RATE_WINDOW,
            max_tracked_ips: DEFAULT_FRAME_MAX_TRACKED_IPS,
        }
    }
}

impl FrameRateLimitConfig {
    pub(super) fn validate(&self) -> Result<(), String> {
        if self.per_client_capacity == 0
            || self.global_capacity == 0
            || self.window.is_zero()
            || self.max_tracked_ips == 0
        {
            return Err("frame rate limit parameters must be > 0".into());
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    fn new(capacity: u32, now: Instant) -> Self {
        Self { tokens: capacity as f64, last_refill: now }
    }

    fn refill(&mut self, capacity: u32, window_secs: f64, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last_refill).as_secs_f64();
        let rate = capacity as f64 / window_secs;
        self.tokens = (self.tokens + elapsed * rate).min(capacity as f64);
        self.last_refill = now;
    }

    fn retry_after_secs(&self, capacity: u32, window_secs: f64) -> u64 {
        let rate = capacity as f64 / window_secs;
        let needed = (1.0 - self.tokens).max(0.0);
        let secs = (needed / rate).ceil();
        if secs >= 1.0 && secs.is_finite() {
            secs as u64
        } else {
            1
        }
    }
}

/// Bounded per-client-IP + global token-bucket limiter for `POST /api/frame`.
pub(super) struct FrameRateLimiter {
    cfg: FrameRateLimitConfig,
    global: TokenBucket,
    clients: HashMap<IpAddr, TokenBucket>,
}

impl FrameRateLimiter {
    pub(super) fn new(cfg: FrameRateLimitConfig) -> Self {
        let now = Instant::now();
        let global = TokenBucket::new(cfg.global_capacity, now);
        Self { cfg, global, clients: HashMap::new() }
    }

    pub(super) fn check(&mut self, raw_ip: IpAddr, now: Instant) -> Result<(), u64> {
        let window_secs = self.cfg.window.as_secs_f64();
        self.global.refill(self.cfg.global_capacity, window_secs, now);
        if self.global.tokens < 1.0 {
            return Err(self.global.retry_after_secs(self.cfg.global_capacity, window_secs));
        }

        let ip = normalize_ip(raw_ip);
        if !self.clients.contains_key(&ip) && self.clients.len() >= self.cfg.max_tracked_ips {
            self.evict_one(now);
        }
        let cap = self.cfg.per_client_capacity;
        let client = self.clients.entry(ip).or_insert_with(|| TokenBucket::new(cap, now));
        client.refill(cap, window_secs, now);
        if client.tokens < 1.0 {
            return Err(client.retry_after_secs(cap, window_secs));
        }

        self.global.tokens -= 1.0;
        client.tokens -= 1.0;
        Ok(())
    }

    #[cfg(test)]
    fn tracked_ips(&self) -> usize {
        self.clients.len()
    }

    fn evict_one(&mut self, now: Instant) {
        let window = self.cfg.window;
        self.clients.retain(|_, b| now.saturating_duration_since(b.last_refill) < window);
        if self.clients.len() >= self.cfg.max_tracked_ips {
            if let Some(oldest) = self
                .clients
                .iter()
                .min_by_key(|(_, b)| b.last_refill)
                .map(|(ip, _)| *ip)
            {
                self.clients.remove(&oldest);
            }
        }
    }
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

pub(super) fn check_request(
    limiter: &Mutex<FrameRateLimiter>,
    peer_ip: Option<IpAddr>,
    tp: Option<TrustedProxy>,
    trusted_proxies: &[IpCidr],
    headers: &HeaderMap,
) -> Result<bool, u64> {
    let trusted = tp.map_or_else(|| is_trusted_proxy_peer(peer_ip, trusted_proxies), |t| t.0);
    let ip = client_ip_from_request(peer_ip, headers, trusted, trusted_proxies)
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    lock_or_recover(limiter).check(ip, Instant::now()).map(|()| trusted)
}

pub(super) fn rate_limited_response(retry_after_secs: u64) -> Response {
    let body = Bytes::from(
        serde_json::json!({
            "error": "frame mint rate limit exceeded",
            "code": "E_RATE_LIMITED",
            "retry_after_secs": retry_after_secs,
        })
        .to_string(),
    );
    let mut resp = super::json_resp(StatusCode::TOO_MANY_REQUESTS, body);
    if let Ok(hv) = HeaderValue::from_str(&retry_after_secs.to_string()) {
        resp.headers_mut().insert(header::RETRY_AFTER, hv);
    }
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn ip_map_evicts_and_stays_bounded_under_ip_spray() {
        let cfg = FrameRateLimitConfig {
            per_client_capacity: 2,
            global_capacity: 100,
            window: Duration::from_secs(60),
            max_tracked_ips: 4,
        };
        let mut limiter = FrameRateLimiter::new(cfg);
        let t0 = Instant::now();
        for i in 0..32u8 {
            let ip = IpAddr::V4(Ipv4Addr::new(198, 51, 100, i));
            assert!(limiter.check(ip, t0 + Duration::from_millis(i as u64)).is_ok());
            assert!(limiter.tracked_ips() <= 4);
        }
        assert_eq!(limiter.tracked_ips(), 4);

        // Once window elapses, idle entries are pruned before inserting a new IP.
        let t1 = t0 + Duration::from_secs(61);
        assert!(limiter.check(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1)), t1).is_ok());
        assert_eq!(limiter.tracked_ips(), 1);
    }
}
