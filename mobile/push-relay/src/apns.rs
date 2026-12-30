//! APNs HTTP/2 forwarder with cached `.p8` ES256 provider JWT rotation.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::pkcs8::DecodePrivateKey as _;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use zeroize::Zeroizing;

use crate::config::ConfigError;
use crate::server::Clock;
use crate::token::UnsealedRoute;
use crate::upstream::{
    build_http_client, encode_jwt_signing_input, map_transport_error, parse_retry_after,
    read_bounded_body, scope_collapse_key, validate_upstream_url, UpstreamError,
    DEFAULT_RETRY_AFTER_SECS, MAX_BACKWARD_CLOCK_SKEW_SECS,
};
use crate::wire::{
    is_canonical_uuid, LiveActivityEvent, Priority, PushEnv, SendPayload, ValidatedSend,
    MAX_UPSTREAM_PAYLOAD_BYTES, PROTOCOL_VERSION,
};

/// Default Apple APNs production HTTP/2 endpoint.
pub const DEFAULT_APNS_PROD_URL: &str = "https://api.push.apple.com";
/// Default Apple APNs sandbox HTTP/2 endpoint.
pub const DEFAULT_APNS_SANDBOX_URL: &str = "https://api.sandbox.push.apple.com";

// Apple expires provider JWTs at 60 minutes and throttles refreshes faster than 20 minutes.
const APNS_JWT_REFRESH_SECS: i64 = 45 * 60;
const BFU_ALERT_TITLE: &str = "Impromptu";
const BFU_ALERT_BODY: &str = "New activity";
const MAX_APPLE_ID_LEN: usize = 32;

/// Validated APNs provider configuration with a parsed ES256 `.p8` signing key.
#[derive(Clone)]
pub struct ApnsConfig {
    key_id: String,
    team_id: String,
    signing_key: SigningKey,
    prod_url: String,
    sandbox_url: String,
    allow_loopback_http: bool,
}

impl fmt::Debug for ApnsConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApnsConfig")
            .field("key_id", &self.key_id)
            .field("team_id", &self.team_id)
            .field("signing_key", &"<redacted>")
            .field("prod_url", &self.prod_url)
            .field("sandbox_url", &self.sandbox_url)
            .field("allow_loopback_http", &self.allow_loopback_http)
            .finish()
    }
}

fn is_valid_apple_id(s: &str) -> bool {
    (1..=MAX_APPLE_ID_LEN).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

impl ApnsConfig {
    /// Parses an APNs `.p8` PKCS#8 PEM key and validates production/sandbox URLs.
    ///
    /// Set `allow_loopback_http` to `false` in production; it exists strictly for
    /// local loopback HTTP/2 testing.
    pub fn from_pem(
        key_id: &str,
        team_id: &str,
        p8_pem: &str,
        prod_url: &str,
        sandbox_url: &str,
        allow_loopback_http: bool,
    ) -> Result<Self, ConfigError> {
        let key_id = key_id.trim();
        let team_id = team_id.trim();
        if !is_valid_apple_id(key_id) {
            return Err(ConfigError::new(
                "APNs key_id must be 1..=32 ASCII alphanumeric characters",
            ));
        }
        if !is_valid_apple_id(team_id) {
            return Err(ConfigError::new(
                "APNs team_id must be 1..=32 ASCII alphanumeric characters",
            ));
        }
        let signing_key = SigningKey::from_pkcs8_pem(p8_pem.trim())
            .map_err(|_| ConfigError::new("invalid APNs .p8 PKCS#8 P-256 private key"))?;
        let prod_url = validate_upstream_url(prod_url, allow_loopback_http, false)
            .map_err(|msg| ConfigError::new(format!("APNs prod URL: {msg}")))?;
        let sandbox_url = validate_upstream_url(sandbox_url, allow_loopback_http, false)
            .map_err(|msg| ConfigError::new(format!("APNs sandbox URL: {msg}")))?;
        Ok(Self {
            key_id: key_id.to_string(),
            team_id: team_id.to_string(),
            signing_key,
            prod_url,
            sandbox_url,
            allow_loopback_http,
        })
    }
}

#[derive(Serialize)]
struct JwtHeader<'a> {
    alg: &'static str,
    kid: &'a str,
}

#[derive(Serialize)]
struct JwtClaims<'a> {
    iss: &'a str,
    iat: i64,
}

#[derive(Serialize)]
struct AlertText {
    title: &'static str,
    body: &'static str,
}

#[derive(Serialize)]
struct AlertAps<'a> {
    alert: AlertText,
    #[serde(rename = "mutable-content")]
    mutable_content: u8,
    sound: &'static str,
    #[serde(rename = "thread-id")]
    thread_id: &'a str,
}

#[derive(Serialize)]
struct ImpEnvelope<'a> {
    v: u32,
    mode: &'static str,
    rid: &'a str,
    mid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    enc: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ct: Option<&'a str>,
}

#[derive(Serialize)]
struct AlertBody<'a> {
    aps: AlertAps<'a>,
    imp: ImpEnvelope<'a>,
}

#[derive(Serialize)]
struct SilentAps {
    #[serde(rename = "content-available")]
    content_available: u8,
}

#[derive(Serialize)]
struct SilentBody<'a> {
    aps: SilentAps,
    imp: ImpEnvelope<'a>,
}

#[derive(Serialize)]
struct LiveActivityAps<'a> {
    timestamp: i64,
    event: LiveActivityEvent,
    #[serde(rename = "content-state")]
    content_state: &'a Map<String, Value>,
    #[serde(rename = "stale-date", skip_serializing_if = "Option::is_none")]
    stale_date: Option<i64>,
    #[serde(rename = "dismissal-date", skip_serializing_if = "Option::is_none")]
    dismissal_date: Option<i64>,
    #[serde(rename = "relevance-score", skip_serializing_if = "Option::is_none")]
    relevance_score: Option<f64>,
}

#[derive(Serialize)]
struct LiveActivityBody<'a> {
    aps: LiveActivityAps<'a>,
}

#[derive(Deserialize)]
struct ApnsErrorBody {
    #[serde(default)]
    reason: Option<String>,
}

struct CachedJwt {
    token: Zeroizing<String>,
    issued_at_secs: i64,
    generation: u64,
}

#[derive(Default)]
struct JwtCache {
    current: Option<CachedJwt>,
    next_gen: u64,
}

pub(crate) struct ApnsClient {
    cfg: ApnsConfig,
    client: Client,
    clock: Arc<dyn Clock>,
    jwt_cache: Mutex<JwtCache>,
}

struct BuiltApnsRequest {
    push_type: &'static str,
    topic: String,
    priority: &'static str,
    allow_collapse: bool,
    body: Vec<u8>,
}

fn priority_header(p: Priority) -> &'static str {
    match p {
        Priority::High => "10",
        Priority::Normal => "5",
    }
}

fn build_apns_request(
    route: &UnsealedRoute,
    req: &ValidatedSend,
) -> Result<BuiltApnsRequest, UpstreamError> {
    let built = match &req.payload {
        SendPayload::E2ee { enc, ct } => BuiltApnsRequest {
            push_type: "alert",
            topic: route.app_id.clone(),
            priority: priority_header(req.priority),
            allow_collapse: true,
            body: serde_json::to_vec(&AlertBody {
                aps: AlertAps {
                    alert: AlertText {
                        title: BFU_ALERT_TITLE,
                        body: BFU_ALERT_BODY,
                    },
                    mutable_content: 1,
                    sound: "default",
                    thread_id: &route.route_id,
                },
                imp: ImpEnvelope {
                    v: PROTOCOL_VERSION,
                    mode: "e2ee",
                    rid: &route.route_id,
                    mid: &req.msg_id,
                    enc: Some(enc.as_str()),
                    ct: Some(ct.as_str()),
                },
            })
            .map_err(|_| UpstreamError::BadGateway)?,
        },
        SendPayload::Wake => BuiltApnsRequest {
            push_type: "alert",
            topic: route.app_id.clone(),
            priority: priority_header(req.priority),
            allow_collapse: true,
            body: serde_json::to_vec(&AlertBody {
                aps: AlertAps {
                    alert: AlertText {
                        title: BFU_ALERT_TITLE,
                        body: BFU_ALERT_BODY,
                    },
                    mutable_content: 1,
                    sound: "default",
                    thread_id: &route.route_id,
                },
                imp: ImpEnvelope {
                    v: PROTOCOL_VERSION,
                    mode: "wake",
                    rid: &route.route_id,
                    mid: &req.msg_id,
                    enc: None,
                    ct: None,
                },
            })
            .map_err(|_| UpstreamError::BadGateway)?,
        },
        SendPayload::Silent => BuiltApnsRequest {
            push_type: "background",
            topic: route.app_id.clone(),
            priority: "5",
            allow_collapse: true,
            body: serde_json::to_vec(&SilentBody {
                aps: SilentAps {
                    content_available: 1,
                },
                imp: ImpEnvelope {
                    v: PROTOCOL_VERSION,
                    mode: "silent",
                    rid: &route.route_id,
                    mid: &req.msg_id,
                    enc: None,
                    ct: None,
                },
            })
            .map_err(|_| UpstreamError::BadGateway)?,
        },
        SendPayload::LiveActivity(la) => BuiltApnsRequest {
            push_type: "liveactivity",
            topic: format!("{}.push-type.liveactivity", route.app_id),
            priority: priority_header(req.priority),
            allow_collapse: false,
            body: serde_json::to_vec(&LiveActivityBody {
                aps: LiveActivityAps {
                    timestamp: la.timestamp,
                    event: la.event,
                    content_state: &la.content_state,
                    stale_date: la.stale_date,
                    dismissal_date: la.dismissal_date,
                    relevance_score: la.relevance_score,
                },
            })
            .map_err(|_| UpstreamError::BadGateway)?,
        },
    };
    if built.body.len() > MAX_UPSTREAM_PAYLOAD_BYTES {
        return Err(UpstreamError::PayloadTooLarge);
    }
    Ok(built)
}

impl ApnsClient {
    pub(crate) fn new(
        cfg: ApnsConfig,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ConfigError> {
        let client =
            build_http_client(timeout, true, cfg.allow_loopback_http).map_err(ConfigError::new)?;
        Ok(Self {
            cfg,
            client,
            clock,
            jwt_cache: Mutex::new(JwtCache::default()),
        })
    }

    fn provider_jwt(
        &self,
        invalidate_gen: Option<u64>,
    ) -> Result<(Zeroizing<String>, u64), UpstreamError> {
        let mut cache = self.jwt_cache.lock().unwrap_or_else(|e| e.into_inner());
        let now_secs = self.clock.now_ms().div_euclid(1000);
        if let Some(ref cur) = cache.current {
            let fresh = invalidate_gen != Some(cur.generation)
                && cur.issued_at_secs.saturating_sub(now_secs) <= MAX_BACKWARD_CLOCK_SKEW_SECS
                && now_secs.saturating_sub(cur.issued_at_secs) < APNS_JWT_REFRESH_SECS;
            if fresh {
                return Ok((cur.token.clone(), cur.generation));
            }
        }
        let signing_input = encode_jwt_signing_input(
            &JwtHeader {
                alg: "ES256",
                kid: &self.cfg.key_id,
            },
            &JwtClaims {
                iss: &self.cfg.team_id,
                iat: now_secs,
            },
        )?;
        let sig: Signature = self
            .cfg
            .signing_key
            .try_sign(signing_input.as_bytes())
            .map_err(|_| UpstreamError::BadGateway)?;
        let token = Zeroizing::new(format!("{signing_input}.{}", B64URL.encode(sig.to_bytes())));
        cache.next_gen = cache.next_gen.wrapping_add(1);
        let generation = cache.next_gen;
        cache.current = Some(CachedJwt {
            token: token.clone(),
            issued_at_secs: now_secs,
            generation,
        });
        Ok((token, generation))
    }

    pub(crate) async fn send(
        &self,
        route: &UnsealedRoute,
        req: &ValidatedSend,
    ) -> Result<(), UpstreamError> {
        let built = build_apns_request(route, req)?;
        let base = match route.env {
            PushEnv::Prod => &self.cfg.prod_url,
            PushEnv::Sandbox => &self.cfg.sandbox_url,
        };
        let url = format!("{base}/3/device/{}", route.push_token.as_str());
        let expiration = if req.ttl_secs == 0 {
            "0".to_string()
        } else {
            self.clock
                .now_ms()
                .div_euclid(1000)
                .saturating_add(i64::try_from(req.ttl_secs).unwrap_or(i64::MAX))
                .to_string()
        };
        let collapse_id = if built.allow_collapse {
            req.collapse_key
                .as_deref()
                .map(|ck| scope_collapse_key(&route.route_id, ck))
        } else {
            None
        };
        let apns_id = is_canonical_uuid(&req.msg_id).then(|| req.msg_id.to_ascii_lowercase());

        let mut invalidate_gen = None;
        for attempt in 0..2 {
            let (jwt, generation) = self.provider_jwt(invalidate_gen)?;
            let auth = Zeroizing::new(format!("bearer {}", jwt.as_str()));
            let mut builder = self
                .client
                .post(&url)
                .header(AUTHORIZATION, auth.as_str())
                .header(CONTENT_TYPE, "application/json")
                .header("apns-topic", &built.topic)
                .header("apns-push-type", built.push_type)
                .header("apns-priority", built.priority)
                .header("apns-expiration", &expiration);
            if let Some(ref ck) = collapse_id {
                builder = builder.header("apns-collapse-id", ck);
            }
            if let Some(ref id) = apns_id {
                builder = builder.header("apns-id", id);
            }

            let resp = builder
                .body(built.body.clone())
                .send()
                .await
                .map_err(map_transport_error)?;
            let status = resp.status();
            let retry_after = parse_retry_after(resp.headers());

            match status {
                StatusCode::OK => return Ok(()),
                StatusCode::GONE => return Err(UpstreamError::Unregistered),
                StatusCode::PAYLOAD_TOO_LARGE => return Err(UpstreamError::PayloadTooLarge),
                StatusCode::TOO_MANY_REQUESTS => {
                    return Err(UpstreamError::RateLimited {
                        retry_after_secs: retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS),
                    });
                }
                StatusCode::SERVICE_UNAVAILABLE => {
                    return Err(UpstreamError::Unavailable {
                        retry_after_secs: retry_after,
                    });
                }
                _ => {
                    let raw = read_bounded_body(resp).await?;
                    let reason = serde_json::from_slice::<ApnsErrorBody>(&raw)
                        .ok()
                        .and_then(|b| b.reason);
                    match reason.as_deref() {
                        Some("ExpiredProviderToken")
                            if status == StatusCode::FORBIDDEN && attempt == 0 =>
                        {
                            invalidate_gen = Some(generation);
                            continue;
                        }
                        Some("BadDeviceToken" | "Unregistered" | "DeviceTokenNotForTopic") => {
                            return Err(UpstreamError::Unregistered);
                        }
                        Some("PayloadTooLarge") => return Err(UpstreamError::PayloadTooLarge),
                        Some("TooManyRequests") => {
                            return Err(UpstreamError::RateLimited {
                                retry_after_secs: retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS),
                            });
                        }
                        Some("ServiceUnavailable" | "Shutdown") => {
                            return Err(UpstreamError::Unavailable {
                                retry_after_secs: retry_after,
                            });
                        }
                        _ => return Err(UpstreamError::BadGateway),
                    }
                }
            }
        }
        Err(UpstreamError::BadGateway)
    }
}
