//! Stateless, zero-database E2EE push relay for APNs HTTP/2 and FCM HTTP v1.
//!
//! This crate lives in its own standalone Cargo workspace outside the root
//! Impromptu workspace so `core/`, `imp/`, `plugins/`, and `clients/web/` never depend
//! on it.

#![forbid(unsafe_code)]

mod apns;
mod attestation;
mod config;
mod fcm;
mod limits;
mod metrics;
mod server;
mod token;
mod upstream;
mod wire;

pub use apns::{ApnsConfig, DEFAULT_APNS_PROD_URL, DEFAULT_APNS_SANDBOX_URL};
pub use attestation::{AttestationContext, AttestationError, AttestationMode, AttestationVerifier};
pub use config::{CliArgs, ConfigError, RelayConfig};
pub use fcm::{FcmConfig, DEFAULT_FCM_BASE_URL, DEFAULT_FCM_TOKEN_URI};
pub use limits::LimitsConfig;
pub use metrics::{
    AggregateLogRecord, CounterRow, Endpoint, LatencyBucket, LogSink, MetricsSnapshot,
    PlatformLabel, PushKindLabel, StderrLogSink,
};
pub use server::{Clock, RelayState, SystemClock};
pub use token::{KeyRing, KeyRingError, MAX_TOKEN_TTL_SECS};
pub use wire::{
    LiveActivityEvent, Platform, Priority, PushEnv, SendMode, DEFAULT_TTL_SECS,
    MAX_REGISTER_BODY_BYTES, MAX_REVOKE_BODY_BYTES, MAX_SEND_BODY_BYTES, MAX_TTL_SECS,
    MAX_UPSTREAM_PAYLOAD_BYTES, PROTOCOL_VERSION,
};
