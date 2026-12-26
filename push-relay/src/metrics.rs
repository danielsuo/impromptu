//! Closed-enum, zero-PII aggregate metrics and structured log sink.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;

use crate::limits::TableStats;
use crate::wire::{Platform, SendPayload};

/// Relay HTTP endpoint label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Endpoint {
    Healthz,
    Register,
    Send,
    Revoke,
}

impl Endpoint {
    fn as_str(self) -> &'static str {
        match self {
            Self::Healthz => "healthz",
            Self::Register => "register",
            Self::Send => "send",
            Self::Revoke => "revoke",
        }
    }
}

/// Platform metric label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlatformLabel {
    Ios,
    Android,
    Unknown,
}

impl PlatformLabel {
    pub(crate) fn from_platform(p: Platform) -> Self {
        match p {
            Platform::Ios => Self::Ios,
            Platform::Android => Self::Android,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Unknown => "unknown",
        }
    }
}

/// Push kind metric label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushKindLabel {
    E2ee,
    Wake,
    Silent,
    Liveactivity,
    None,
}

impl PushKindLabel {
    pub(crate) fn from_payload(payload: &SendPayload) -> Self {
        match payload {
            SendPayload::E2ee { .. } => Self::E2ee,
            SendPayload::Wake => Self::Wake,
            SendPayload::Silent => Self::Silent,
            SendPayload::LiveActivity(_) => Self::Liveactivity,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::E2ee => "e2ee",
            Self::Wake => "wake",
            Self::Silent => "silent",
            Self::Liveactivity => "liveactivity",
            Self::None => "none",
        }
    }
}

/// Coarse request latency bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LatencyBucket {
    Le10ms,
    Le50ms,
    Le250ms,
    Le1000ms,
    Gt1000ms,
}

impl LatencyBucket {
    pub(crate) fn from_duration(d: Duration) -> Self {
        let ms = d.as_millis();
        if ms <= 10 {
            Self::Le10ms
        } else if ms <= 50 {
            Self::Le50ms
        } else if ms <= 250 {
            Self::Le250ms
        } else if ms <= 1000 {
            Self::Le1000ms
        } else {
            Self::Gt1000ms
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Le10ms => "le_10ms",
            Self::Le50ms => "le_50ms",
            Self::Le250ms => "le_250ms",
            Self::Le1000ms => "le_1000ms",
            Self::Gt1000ms => "gt_1000ms",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MetricKey {
    endpoint: Endpoint,
    platform: PlatformLabel,
    kind: PushKindLabel,
    status: u16,
    latency: LatencyBucket,
}

/// Single aggregate counter row with strictly closed-enum dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CounterRow {
    pub endpoint: Endpoint,
    pub platform: PlatformLabel,
    pub kind: PushKindLabel,
    pub status: u16,
    pub latency_bucket: LatencyBucket,
    pub count: u64,
}

/// Point-in-time aggregate-only snapshot (contains zero user or request strings).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MetricsSnapshot {
    pub requests: Vec<CounterRow>,
    pub active_tombstones: usize,
    pub tombstone_lru_evictions: u64,
    pub active_route_buckets: usize,
    pub route_bucket_lru_evictions: u64,
    pub active_ip_buckets: usize,
    pub ip_bucket_lru_evictions: u64,
}

impl MetricsSnapshot {
    /// Formats the snapshot in Prometheus text exposition format (0.0.4).
    pub fn to_prometheus(&self) -> String {
        let mut out = String::new();
        out.push_str("# HELP imp_push_relay_requests_total Aggregate relay HTTP requests.\n");
        out.push_str("# TYPE imp_push_relay_requests_total counter\n");
        for row in &self.requests {
            let _ = writeln!(
                out,
                "imp_push_relay_requests_total{{endpoint=\"{}\",platform=\"{}\",kind=\"{}\",status=\"{}\",latency_bucket=\"{}\"}} {}",
                row.endpoint.as_str(),
                row.platform.as_str(),
                row.kind.as_str(),
                row.status,
                row.latency_bucket.as_str(),
                row.count
            );
        }
        for (name, mtype, val) in [
            (
                "imp_push_relay_active_tombstones",
                "gauge",
                self.active_tombstones as u64,
            ),
            (
                "imp_push_relay_tombstone_lru_evictions_total",
                "counter",
                self.tombstone_lru_evictions,
            ),
            (
                "imp_push_relay_active_route_buckets",
                "gauge",
                self.active_route_buckets as u64,
            ),
            (
                "imp_push_relay_route_bucket_lru_evictions_total",
                "counter",
                self.route_bucket_lru_evictions,
            ),
            (
                "imp_push_relay_active_ip_buckets",
                "gauge",
                self.active_ip_buckets as u64,
            ),
            (
                "imp_push_relay_ip_bucket_lru_evictions_total",
                "counter",
                self.ip_bucket_lru_evictions,
            ),
        ] {
            let _ = writeln!(out, "# TYPE {name} {mtype}\n{name} {val}");
        }
        out
    }
}

/// Structured aggregate log record emitted to a [`LogSink`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AggregateLogRecord {
    pub event: &'static str,
    pub ts_secs: i64,
    #[serde(flatten)]
    pub snapshot: MetricsSnapshot,
}

impl AggregateLogRecord {
    /// Serializes the record as a single JSON line.
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            "{\"event\":\"relay_metrics\",\"error\":\"serialize_failed\"}".to_string()
        })
    }
}

/// Destination for periodic aggregate-only log records.
pub trait LogSink: Send + Sync {
    fn emit(&self, record: &AggregateLogRecord);
}

/// Default [`LogSink`] writing one JSON line per summary to stderr.
#[derive(Debug, Default, Clone, Copy)]
pub struct StderrLogSink;

impl LogSink for StderrLogSink {
    fn emit(&self, record: &AggregateLogRecord) {
        eprintln!("{}", record.to_json_line());
    }
}

#[derive(Default)]
pub(crate) struct Metrics {
    counts: Mutex<BTreeMap<MetricKey, u64>>,
}

impl Metrics {
    pub(crate) fn record(
        &self,
        endpoint: Endpoint,
        platform: PlatformLabel,
        kind: PushKindLabel,
        status: u16,
        elapsed: Duration,
    ) {
        let key = MetricKey {
            endpoint,
            platform,
            kind,
            status,
            latency: LatencyBucket::from_duration(elapsed),
        };
        let mut guard = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let slot = guard.entry(key).or_insert(0);
        *slot = slot.saturating_add(1);
    }

    pub(crate) fn snapshot(&self, stats: TableStats) -> MetricsSnapshot {
        let requests = {
            let guard = self.counts.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .iter()
                .map(|(k, &count)| CounterRow {
                    endpoint: k.endpoint,
                    platform: k.platform,
                    kind: k.kind,
                    status: k.status,
                    latency_bucket: k.latency,
                    count,
                })
                .collect()
        };
        MetricsSnapshot {
            requests,
            active_tombstones: stats.active_tombstones,
            tombstone_lru_evictions: stats.tombstone_lru_evictions,
            active_route_buckets: stats.active_route_buckets,
            route_bucket_lru_evictions: stats.route_bucket_lru_evictions,
            active_ip_buckets: stats.active_ip_buckets,
            ip_bucket_lru_evictions: stats.ip_bucket_lru_evictions,
        }
    }
}
