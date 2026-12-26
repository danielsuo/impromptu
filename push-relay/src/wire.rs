//! Boundary wire types, constants, and strict input validation for `/v1/*`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

/// Wire protocol version accepted by this relay.
pub const PROTOCOL_VERSION: u32 = 1;
/// Hard ceiling on `POST /v1/send` request bodies in bytes.
pub const MAX_SEND_BODY_BYTES: usize = 4096;
/// Hard ceiling on `POST /v1/register` request bodies in bytes (fits attestation assertions).
pub const MAX_REGISTER_BODY_BYTES: usize = 16 * 1024;
/// Hard ceiling on `POST /v1/revoke` request bodies in bytes.
pub const MAX_REVOKE_BODY_BYTES: usize = 4096;
/// Hard ceiling on rendered APNs payloads and FCM `data` blocks in bytes.
pub const MAX_UPSTREAM_PAYLOAD_BYTES: usize = 4096;
/// Default message TTL in seconds when omitted on `POST /v1/send`.
pub const DEFAULT_TTL_SECS: u64 = 3600;
/// Maximum message TTL in seconds (28 days, matching FCM's ceiling).
pub const MAX_TTL_SECS: u64 = 28 * 86_400;

const MAX_ATTESTATION_BYTES: usize = 12 * 1024;
const MAX_APP_ID_LEN: usize = 128;
const MIN_IOS_TOKEN_HEX: usize = 32;
const MAX_IOS_TOKEN_HEX: usize = 256;
const MIN_ANDROID_TOKEN_LEN: usize = 16;
const MAX_ANDROID_TOKEN_LEN: usize = 512;
const MAX_ID_LEN: usize = 64;
const MAX_RELAY_TOKEN_LEN: usize = 2048;
const MAX_REVOKE_SECRET_LEN: usize = 256;
const P256_UNCOMPRESSED_LEN: usize = 65;
const P256_UNCOMPRESSED_TAG: u8 = 0x04;
const MIN_HPKE_CT_BYTES: usize = 16;
const MAX_HPKE_CT_BYTES: usize = 2560;

/// Target native push platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Platform {
    Ios,
    Android,
}

/// Target push environment (`prod` or `sandbox`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PushEnv {
    Prod,
    Sandbox,
}

/// Requested delivery priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    High,
    Normal,
}

/// Push delivery mode on `POST /v1/send`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SendMode {
    E2ee,
    Wake,
    Silent,
    Liveactivity,
}

/// Supported iOS ActivityKit push-to-update lifecycle events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveActivityEvent {
    Update,
    End,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegisterRequest {
    v: u32,
    platform: Platform,
    app_id: String,
    env: PushEnv,
    push_token: String,
    #[serde(default)]
    attestation: Option<String>,
}

/// Validated `POST /v1/register` payload with normalized `push_token`.
pub(crate) struct ValidatedRegister {
    pub platform: Platform,
    pub app_id: String,
    pub env: PushEnv,
    pub push_token: Zeroizing<String>,
    pub attestation: Option<Zeroizing<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLiveActivity {
    event: LiveActivityEvent,
    #[serde(default)]
    timestamp: Option<i64>,
    content_state: Map<String, Value>,
    #[serde(default)]
    stale_date: Option<i64>,
    #[serde(default)]
    dismissal_date: Option<i64>,
    #[serde(default)]
    relevance_score: Option<f64>,
}

/// Validated iOS Live Activity update/end payload.
pub(crate) struct LiveActivityPayload {
    pub event: LiveActivityEvent,
    pub timestamp: i64,
    pub content_state: Map<String, Value>,
    pub stale_date: Option<i64>,
    pub dismissal_date: Option<i64>,
    pub relevance_score: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSendRequest {
    v: u32,
    relay_token: String,
    msg_id: String,
    mode: SendMode,
    #[serde(default)]
    priority: Option<Priority>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    collapse_key: Option<String>,
    #[serde(default)]
    enc: Option<String>,
    #[serde(default)]
    ct: Option<String>,
    #[serde(default)]
    live_activity: Option<RawLiveActivity>,
}

/// Mode-specific validated push body (makes invalid field combinations unrepresentable).
pub(crate) enum SendPayload {
    E2ee { enc: String, ct: String },
    Wake,
    Silent,
    LiveActivity(LiveActivityPayload),
}

impl SendPayload {
    pub(crate) fn is_silent(&self) -> bool {
        matches!(self, Self::Silent)
    }
}

/// Validated `POST /v1/send` request.
pub(crate) struct ValidatedSend {
    pub relay_token: Zeroizing<String>,
    pub msg_id: String,
    pub priority: Priority,
    pub ttl_secs: u64,
    pub collapse_key: Option<String>,
    pub payload: SendPayload,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRevokeRequest {
    relay_token: String,
    revoke_secret: String,
}

/// Validated `POST /v1/revoke` request.
pub(crate) struct ValidatedRevoke {
    pub relay_token: Zeroizing<String>,
    pub revoke_secret: Zeroizing<String>,
}

/// Static error reason for rejected wire inputs (never contains caller data).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WireError(pub &'static str);

pub(crate) fn is_valid_app_id(app_id: &str) -> bool {
    if !(3..=MAX_APP_ID_LEN).contains(&app_id.len()) {
        return false;
    }
    let mut segments = 0usize;
    for seg in app_id.split('.') {
        if seg.is_empty()
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return false;
        }
        segments += 1;
    }
    segments >= 2
}

pub(crate) fn normalize_push_token(
    platform: Platform,
    raw: &str,
) -> Result<Zeroizing<String>, WireError> {
    match platform {
        Platform::Ios => {
            if !(MIN_IOS_TOKEN_HEX..=MAX_IOS_TOKEN_HEX).contains(&raw.len())
                || !raw.len().is_multiple_of(2)
                || !raw.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(WireError("invalid_push_token"));
            }
            Ok(Zeroizing::new(raw.to_ascii_lowercase()))
        }
        Platform::Android => {
            if !(MIN_ANDROID_TOKEN_LEN..=MAX_ANDROID_TOKEN_LEN).contains(&raw.len())
                || !raw
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-'))
            {
                return Err(WireError("invalid_push_token"));
            }
            Ok(Zeroizing::new(raw.to_string()))
        }
    }
}

pub(crate) fn is_valid_route_id(s: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_opaque_id(s: &str) -> bool {
    (1..=MAX_ID_LEN).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Returns `true` when `s` is a canonical 8-4-4-4-12 hex UUID suitable for `apns-id`.
pub(crate) fn is_canonical_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

pub(crate) fn parse_register(bytes: &[u8]) -> Result<ValidatedRegister, WireError> {
    let raw: RawRegisterRequest =
        serde_json::from_slice(bytes).map_err(|_| WireError("invalid_request"))?;
    let raw_push_token = Zeroizing::new(raw.push_token);
    let raw_attestation = raw.attestation.map(Zeroizing::new);
    if raw.v != PROTOCOL_VERSION {
        return Err(WireError("unsupported_version"));
    }
    if !is_valid_app_id(&raw.app_id) {
        return Err(WireError("invalid_app_id"));
    }
    let push_token = normalize_push_token(raw.platform, raw_push_token.as_str())?;
    let attestation = match raw_attestation {
        None => None,
        Some(a) if (1..=MAX_ATTESTATION_BYTES).contains(&a.len()) => Some(a),
        Some(_) => return Err(WireError("invalid_attestation")),
    };
    Ok(ValidatedRegister {
        platform: raw.platform,
        app_id: raw.app_id,
        env: raw.env,
        push_token,
        attestation,
    })
}

pub(crate) fn parse_send(bytes: &[u8], now_secs: i64) -> Result<ValidatedSend, WireError> {
    let raw: RawSendRequest =
        serde_json::from_slice(bytes).map_err(|_| WireError("invalid_request"))?;
    let relay_token = Zeroizing::new(raw.relay_token);
    if raw.v != PROTOCOL_VERSION {
        return Err(WireError("unsupported_version"));
    }
    if relay_token.is_empty() || relay_token.len() > MAX_RELAY_TOKEN_LEN {
        return Err(WireError("invalid_request"));
    }
    if !is_valid_opaque_id(&raw.msg_id) {
        return Err(WireError("invalid_msg_id"));
    }
    let ttl_secs = raw.ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
    if ttl_secs > MAX_TTL_SECS {
        return Err(WireError("invalid_ttl"));
    }
    if let Some(ref ck) = raw.collapse_key {
        if !is_valid_opaque_id(ck) {
            return Err(WireError("invalid_collapse_key"));
        }
    }

    let (payload, priority) = match raw.mode {
        SendMode::E2ee => {
            if raw.live_activity.is_some() {
                return Err(WireError("invalid_payload"));
            }
            let (Some(enc), Some(ct)) = (raw.enc, raw.ct) else {
                return Err(WireError("invalid_payload"));
            };
            let enc_bytes = B64URL
                .decode(enc.as_bytes())
                .map_err(|_| WireError("invalid_payload"))?;
            if enc_bytes.len() != P256_UNCOMPRESSED_LEN || enc_bytes[0] != P256_UNCOMPRESSED_TAG {
                return Err(WireError("invalid_payload"));
            }
            let ct_bytes = B64URL
                .decode(ct.as_bytes())
                .map_err(|_| WireError("invalid_payload"))?;
            if !(MIN_HPKE_CT_BYTES..=MAX_HPKE_CT_BYTES).contains(&ct_bytes.len()) {
                return Err(WireError("invalid_payload"));
            }
            (
                SendPayload::E2ee { enc, ct },
                raw.priority.unwrap_or(Priority::High),
            )
        }
        SendMode::Wake => {
            if raw.enc.is_some() || raw.ct.is_some() || raw.live_activity.is_some() {
                return Err(WireError("invalid_payload"));
            }
            (SendPayload::Wake, raw.priority.unwrap_or(Priority::High))
        }
        SendMode::Silent => {
            if raw.enc.is_some() || raw.ct.is_some() || raw.live_activity.is_some() {
                return Err(WireError("invalid_payload"));
            }
            // Silent background pushes always run at low/normal priority on APNs and FCM.
            (SendPayload::Silent, Priority::Normal)
        }
        SendMode::Liveactivity => {
            if raw.enc.is_some() || raw.ct.is_some() {
                return Err(WireError("invalid_payload"));
            }
            let Some(la) = raw.live_activity else {
                return Err(WireError("invalid_payload"));
            };
            let validated = validate_live_activity(la, now_secs)?;
            (
                SendPayload::LiveActivity(validated),
                raw.priority.unwrap_or(Priority::High),
            )
        }
    };

    Ok(ValidatedSend {
        relay_token,
        msg_id: raw.msg_id,
        priority,
        ttl_secs,
        collapse_key: raw.collapse_key,
        payload,
    })
}

fn validate_live_activity(
    la: RawLiveActivity,
    now_secs: i64,
) -> Result<LiveActivityPayload, WireError> {
    if la.content_state.is_empty() {
        return Err(WireError("invalid_payload"));
    }
    let timestamp = la.timestamp.unwrap_or(now_secs);
    if timestamp < 0 {
        return Err(WireError("invalid_payload"));
    }
    if la.stale_date.is_some_and(|d| d < 0) {
        return Err(WireError("invalid_payload"));
    }
    if let Some(d) = la.dismissal_date {
        if d < 0 || la.event != LiveActivityEvent::End {
            return Err(WireError("invalid_payload"));
        }
    }
    if let Some(score) = la.relevance_score {
        if !score.is_finite() || !(0.0..=100.0).contains(&score) {
            return Err(WireError("invalid_payload"));
        }
    }
    Ok(LiveActivityPayload {
        event: la.event,
        timestamp,
        content_state: la.content_state,
        stale_date: la.stale_date,
        dismissal_date: la.dismissal_date,
        relevance_score: la.relevance_score,
    })
}

pub(crate) fn parse_revoke(bytes: &[u8]) -> Result<ValidatedRevoke, WireError> {
    let raw: RawRevokeRequest =
        serde_json::from_slice(bytes).map_err(|_| WireError("invalid_request"))?;
    let relay_token = Zeroizing::new(raw.relay_token);
    let revoke_secret = Zeroizing::new(raw.revoke_secret);
    if relay_token.is_empty()
        || relay_token.len() > MAX_RELAY_TOKEN_LEN
        || revoke_secret.is_empty()
        || revoke_secret.len() > MAX_REVOKE_SECRET_LEN
    {
        return Err(WireError("invalid_request"));
    }
    Ok(ValidatedRevoke {
        relay_token,
        revoke_secret,
    })
}
