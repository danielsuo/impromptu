//! FCM HTTP v1 data-only forwarder with blinded RS256 OAuth2 JWT token caching.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64URL;
use base64::Engine as _;
use rand_core::OsRng;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use reqwest::{Client, StatusCode};
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey as _;
use rsa::signature::{RandomizedSigner as _, SignatureEncoding as _};
use rsa::traits::PublicKeyParts as _;
use rsa::RsaPrivateKey;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::sync::Mutex as AsyncMutex;
use zeroize::Zeroizing;

use crate::config::ConfigError;
use crate::server::Clock;
use crate::token::UnsealedRoute;
use crate::upstream::{
    build_http_client, encode_jwt_signing_input, map_transport_error, parse_retry_after,
    read_bounded_body, scope_collapse_key, validate_upstream_url, UpstreamError,
    DEFAULT_RETRY_AFTER_SECS, MAX_BACKWARD_CLOCK_SKEW_SECS,
};
use crate::wire::{Priority, SendPayload, ValidatedSend, MAX_UPSTREAM_PAYLOAD_BYTES};

/// Default FCM HTTP v1 API base URL.
pub const DEFAULT_FCM_BASE_URL: &str = "https://fcm.googleapis.com";
/// Default OAuth2 token endpoint for FCM service-account assertions.
pub const DEFAULT_FCM_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";

const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const OAUTH_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const OAUTH_JWT_TTL_SECS: i64 = 3600;
const OAUTH_REFRESH_SKEW_SECS: u64 = 60;
const MIN_RSA_BITS: usize = 2048;

#[derive(Deserialize)]
struct ServiceAccountJson {
    #[serde(rename = "type", default)]
    account_type: Option<String>,
    project_id: String,
    client_email: String,
    private_key: String,
    #[serde(default)]
    private_key_id: Option<String>,
    #[serde(default)]
    token_uri: Option<String>,
}

/// Validated FCM HTTP v1 service-account configuration.
#[derive(Clone)]
pub struct FcmConfig {
    project_id: String,
    client_email: String,
    private_key_id: Option<String>,
    signing_key: SigningKey<Sha256>,
    token_uri: String,
    base_url: String,
    allow_loopback_http: bool,
}

impl fmt::Debug for FcmConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FcmConfig")
            .field("project_id", &self.project_id)
            .field("client_email", &self.client_email)
            .field("private_key_id", &self.private_key_id)
            .field("signing_key", &"<redacted>")
            .field("token_uri", &self.token_uri)
            .field("base_url", &self.base_url)
            .field("allow_loopback_http", &self.allow_loopback_http)
            .finish()
    }
}

fn is_valid_project_id(s: &str) -> bool {
    (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn is_valid_email(s: &str) -> bool {
    (3..=254).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace())
        && s.split_once('@')
            .is_some_and(|(local, domain)| !local.is_empty() && !domain.is_empty())
}

impl FcmConfig {
    /// Parses a Firebase service-account JSON document and validates endpoints.
    ///
    /// Set `allow_loopback_http` to `false` in production; it exists strictly for
    /// local loopback testing.
    pub fn from_service_account_json(
        raw_json: &str,
        base_url: &str,
        allow_loopback_http: bool,
    ) -> Result<Self, ConfigError> {
        let sa: ServiceAccountJson = serde_json::from_str(raw_json)
            .map_err(|_| ConfigError::new("invalid FCM service-account JSON"))?;
        let raw_pem = Zeroizing::new(sa.private_key);
        if let Some(ref t) = sa.account_type {
            if t != "service_account" {
                return Err(ConfigError::new(
                    "FCM credentials type must be service_account",
                ));
            }
        }
        let project_id = sa.project_id.trim();
        if !is_valid_project_id(project_id) {
            return Err(ConfigError::new(
                "FCM project_id must be 1..=64 ASCII [A-Za-z0-9-] characters",
            ));
        }
        let client_email = sa.client_email.trim();
        if !is_valid_email(client_email) {
            return Err(ConfigError::new("invalid FCM client_email"));
        }
        let private_key_id = match sa.private_key_id.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(kid)
                if kid.len() <= 128
                    && kid
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) =>
            {
                Some(kid.to_string())
            }
            Some(_) => return Err(ConfigError::new("invalid FCM private_key_id")),
        };
        let rsa_key = RsaPrivateKey::from_pkcs8_pem(raw_pem.trim())
            .map_err(|_| ConfigError::new("invalid FCM PKCS#8 RSA private key"))?;
        if rsa_key.n().bits() < MIN_RSA_BITS {
            return Err(ConfigError::new("FCM RSA private key must be >= 2048 bits"));
        }
        let raw_token_uri = sa
            .token_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_FCM_TOKEN_URI);
        let token_uri = validate_upstream_url(raw_token_uri, allow_loopback_http, true)
            .map_err(|msg| ConfigError::new(format!("FCM token_uri: {msg}")))?;
        let base_url = validate_upstream_url(base_url, allow_loopback_http, false)
            .map_err(|msg| ConfigError::new(format!("FCM base URL: {msg}")))?;
        Ok(Self {
            project_id: project_id.to_string(),
            client_email: client_email.to_string(),
            private_key_id,
            signing_key: SigningKey::<Sha256>::new(rsa_key),
            token_uri,
            base_url,
            allow_loopback_http,
        })
    }
}

#[derive(Serialize)]
struct OAuthJwtHeader<'a> {
    alg: &'static str,
    typ: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kid: Option<&'a str>,
}

#[derive(Serialize)]
struct OAuthJwtClaims<'a> {
    iss: &'a str,
    scope: &'static str,
    aud: &'a str,
    iat: i64,
    exp: i64,
}

#[derive(Deserialize)]
struct OAuthTokenResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Serialize)]
struct FcmData<'a> {
    v: &'static str,
    mode: &'static str,
    rid: &'a str,
    mid: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    enc: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ct: Option<&'a str>,
}

#[derive(Serialize)]
struct FcmAndroid<'a> {
    priority: &'static str,
    ttl: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    collapse_key: Option<&'a str>,
}

// Intentionally omits any `notification` field so FCM always invokes onMessageReceived.
#[derive(Serialize)]
struct FcmMessage<'a> {
    token: &'a str,
    data: FcmData<'a>,
    android: FcmAndroid<'a>,
}

#[derive(Serialize)]
struct FcmSendBody<'a> {
    message: FcmMessage<'a>,
}

#[derive(Deserialize)]
struct FcmErrorEnvelope {
    #[serde(default)]
    error: Option<FcmErrorInner>,
}

#[derive(Deserialize)]
struct FcmErrorInner {
    #[serde(default)]
    details: Vec<FcmErrorDetail>,
}

#[derive(Deserialize)]
struct FcmErrorDetail {
    #[serde(rename = "errorCode", default)]
    error_code: Option<String>,
}

struct CachedAccessToken {
    token: Zeroizing<String>,
    issued_at_secs: i64,
    refresh_at_secs: i64,
    generation: u64,
}

#[derive(Default)]
struct TokenCache {
    current: Option<CachedAccessToken>,
    next_gen: u64,
}

pub(crate) struct FcmClient {
    cfg: FcmConfig,
    send_url: String,
    client: Client,
    clock: Arc<dyn Clock>,
    token_cache: AsyncMutex<TokenCache>,
}

fn build_fcm_body(route: &UnsealedRoute, req: &ValidatedSend) -> Result<Vec<u8>, UpstreamError> {
    let (mode, enc, ct, priority) = match &req.payload {
        SendPayload::E2ee { enc, ct } => (
            "e2ee",
            Some(enc.as_str()),
            Some(ct.as_str()),
            match req.priority {
                Priority::High => "HIGH",
                Priority::Normal => "NORMAL",
            },
        ),
        SendPayload::Wake => (
            "wake",
            None,
            None,
            match req.priority {
                Priority::High => "HIGH",
                Priority::Normal => "NORMAL",
            },
        ),
        SendPayload::Silent => ("silent", None, None, "NORMAL"),
        SendPayload::LiveActivity(_) => return Err(UpstreamError::BadGateway),
    };

    let data = FcmData {
        v: "1",
        mode,
        rid: &route.route_id,
        mid: &req.msg_id,
        enc,
        ct,
    };
    let data_len = serde_json::to_vec(&data)
        .map_err(|_| UpstreamError::BadGateway)?
        .len();
    if data_len > MAX_UPSTREAM_PAYLOAD_BYTES {
        return Err(UpstreamError::PayloadTooLarge);
    }

    let collapse_key = req
        .collapse_key
        .as_deref()
        .map(|ck| scope_collapse_key(&route.route_id, ck));

    serde_json::to_vec(&FcmSendBody {
        message: FcmMessage {
            token: route.push_token.as_str(),
            data,
            android: FcmAndroid {
                priority,
                ttl: format!("{}s", req.ttl_secs),
                collapse_key: collapse_key.as_deref(),
            },
        },
    })
    .map_err(|_| UpstreamError::BadGateway)
}

impl FcmClient {
    pub(crate) fn new(
        cfg: FcmConfig,
        timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, ConfigError> {
        let client =
            build_http_client(timeout, false, cfg.allow_loopback_http).map_err(ConfigError::new)?;
        let send_url = format!(
            "{}/v1/projects/{}/messages:send",
            cfg.base_url, cfg.project_id
        );
        Ok(Self {
            cfg,
            send_url,
            client,
            clock,
            token_cache: AsyncMutex::new(TokenCache::default()),
        })
    }

    async fn access_token(
        &self,
        invalidate_gen: Option<u64>,
    ) -> Result<(Zeroizing<String>, u64), UpstreamError> {
        let mut cache = self.token_cache.lock().await;
        let now_secs = self.clock.now_ms().div_euclid(1000);
        if let Some(ref cur) = cache.current {
            let fresh = invalidate_gen != Some(cur.generation)
                && cur.issued_at_secs.saturating_sub(now_secs) <= MAX_BACKWARD_CLOCK_SKEW_SECS
                && now_secs < cur.refresh_at_secs;
            if fresh {
                return Ok((cur.token.clone(), cur.generation));
            }
        }

        let signing_input = encode_jwt_signing_input(
            &OAuthJwtHeader {
                alg: "RS256",
                typ: "JWT",
                kid: self.cfg.private_key_id.as_deref(),
            },
            &OAuthJwtClaims {
                iss: &self.cfg.client_email,
                scope: FCM_SCOPE,
                aud: &self.cfg.token_uri,
                iat: now_secs,
                exp: now_secs.saturating_add(OAUTH_JWT_TTL_SECS),
            },
        )?;
        let sig = self
            .cfg
            .signing_key
            .try_sign_with_rng(&mut OsRng, signing_input.as_bytes())
            .map_err(|_| UpstreamError::BadGateway)?;
        let assertion =
            Zeroizing::new(format!("{signing_input}.{}", B64URL.encode(sig.to_bytes())));

        let resp = self
            .client
            .post(&self.cfg.token_uri)
            .form(&[
                ("grant_type", OAUTH_GRANT_TYPE),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(map_transport_error)?;
        let status = resp.status();
        let retry_after = parse_retry_after(resp.headers());
        match status {
            StatusCode::OK => {}
            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE => {
                return Err(UpstreamError::Unavailable {
                    retry_after_secs: retry_after,
                });
            }
            _ => return Err(UpstreamError::BadGateway),
        }

        let raw = Zeroizing::new(read_bounded_body(resp).await?);
        let parsed: OAuthTokenResponse =
            serde_json::from_slice(raw.as_slice()).map_err(|_| UpstreamError::BadGateway)?;
        let token = Zeroizing::new(parsed.access_token);
        if token.is_empty()
            || parsed.expires_in == 0
            || !token.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(UpstreamError::BadGateway);
        }
        let usable_secs = parsed
            .expires_in
            .min(OAUTH_JWT_TTL_SECS as u64)
            .saturating_sub(OAUTH_REFRESH_SKEW_SECS)
            .max(1);
        let refresh_at_secs = now_secs.saturating_add(usable_secs as i64);
        cache.next_gen = cache.next_gen.wrapping_add(1);
        let generation = cache.next_gen;
        cache.current = Some(CachedAccessToken {
            token: token.clone(),
            issued_at_secs: now_secs,
            refresh_at_secs,
            generation,
        });
        Ok((token, generation))
    }

    pub(crate) async fn send(
        &self,
        route: &UnsealedRoute,
        req: &ValidatedSend,
    ) -> Result<(), UpstreamError> {
        let body = build_fcm_body(route, req)?;
        let mut invalidate_gen = None;
        for attempt in 0..2 {
            let (token, generation) = self.access_token(invalidate_gen).await?;
            let auth = Zeroizing::new(format!("Bearer {}", token.as_str()));
            let resp = self
                .client
                .post(&self.send_url)
                .header(AUTHORIZATION, auth.as_str())
                .header(CONTENT_TYPE, "application/json")
                .body(body.clone())
                .send()
                .await
                .map_err(map_transport_error)?;
            let status = resp.status();
            let retry_after = parse_retry_after(resp.headers());

            match status {
                StatusCode::OK => return Ok(()),
                StatusCode::UNAUTHORIZED if attempt == 0 => {
                    invalidate_gen = Some(generation);
                    continue;
                }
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
                    let code = serde_json::from_slice::<FcmErrorEnvelope>(&raw)
                        .ok()
                        .and_then(|e| e.error)
                        .and_then(|inner| {
                            inner
                                .details
                                .into_iter()
                                .filter_map(|d| d.error_code)
                                .find(|c| {
                                    matches!(
                                        c.as_str(),
                                        "UNREGISTERED" | "QUOTA_EXCEEDED" | "UNAVAILABLE"
                                    )
                                })
                        });
                    return match code.as_deref() {
                        Some("UNREGISTERED") => Err(UpstreamError::Unregistered),
                        Some("QUOTA_EXCEEDED") => Err(UpstreamError::RateLimited {
                            retry_after_secs: retry_after.unwrap_or(DEFAULT_RETRY_AFTER_SECS),
                        }),
                        Some("UNAVAILABLE") => Err(UpstreamError::Unavailable {
                            retry_after_secs: retry_after,
                        }),
                        _ => Err(UpstreamError::BadGateway),
                    };
                }
            }
        }
        Err(UpstreamError::BadGateway)
    }
}
