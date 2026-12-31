//! Short-TTL, audience-bound capability token exchange (`POST /api/v1/auth/exchange`,
//! `specs/service-topology.md` §6.3 / `OD-6` / `INV-TOPO-08`).
//!
//! Mints domain-separated HMAC-SHA256 capability tokens (`impx1.<claims>.<mac>`)
//! signed with an isolated `exchange_secret` distinct from any primary Store
//! secret so compromised Capability Servers can never replay tokens against
//! `imp store` or any other `service:<slug>` audience.

use crate::auth::{AuthContext, AuthScope, Principal};
use crate::config::ApiError;
use crate::handlers::{extract_json, json_no_store};
use crate::scoped_tokens::{node_has_revocation_tag, read_live_node};
use crate::server::{run_blocking, AppState};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_core::state::{epoch_now_ms, StoreEvent, StoreRead, StoreReadResult};
use impromptu_store::{generate_store_secret, hmac_sha256};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use subtle::ConstantTimeEq;

/// Default exchanged capability token TTL in seconds (`60 s`).
pub const DEFAULT_EXCHANGE_TTL_SECS: u64 = 60;
/// Hard ceiling on exchanged capability token TTL in seconds (`300 s`).
pub const MAX_EXCHANGE_TTL_SECS: u64 = 300;
/// Maximum number of scope strings permitted in a single exchange request.
pub const MAX_EXCHANGE_SCOPES: usize = 16;

const CAP_TOKEN_PREFIX: &str = "impx1.";
const CAP_TOKEN_TYPE: &str = "imp_cap_v1";
const CAP_TOKEN_DOMAIN: &[u8] = b"imp-cap-exchange-v1\0";
const MAX_SLUG_LEN: usize = 64;
const MAX_SCOPE_LEN: usize = 64;

/// Validated `service:<slug>` capability server audience identifier.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServiceAudience(String);

impl ServiceAudience {
    /// Parses and validates `service:<slug>` (`^[a-z][a-z0-9_-]{0,63}$`),
    /// rejecting reserved internal names (`store`, `impromptu`, `imp_store`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let Some(slug) = trimmed.strip_prefix("service:") else {
            return Err("audience must use 'service:<slug>' syntax".into());
        };
        if slug.is_empty() || slug.len() > MAX_SLUG_LEN {
            return Err(format!(
                "service slug length must be 1..={MAX_SLUG_LEN} bytes"
            ));
        }
        let mut bytes = slug.bytes();
        let Some(first) = bytes.next() else {
            return Err("service slug must not be empty".into());
        };
        if !first.is_ascii_lowercase()
            || !bytes
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
        {
            return Err(format!(
                "invalid service audience '{trimmed}': expected service:[a-z][a-z0-9_-]{{0,63}}"
            ));
        }
        if matches!(slug, "store" | "impromptu" | "imp_store" | "imp-store") {
            return Err(format!("reserved service audience '{trimmed}' is not allowed"));
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ServiceAudience {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<ServiceAudience> for String {
    fn from(value: ServiceAudience) -> Self {
        value.0
    }
}

/// Request body for `POST /api/v1/auth/exchange`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExchangeTokenRequest {
    #[serde(alias = "service_id")]
    pub audience: String,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub ttl_secs: Option<u64>,
}

/// Signed claims inside an `impx1.*` capability token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityTokenClaims {
    pub v: u32,
    pub typ: String,
    pub iss: String,
    pub store_uid: String,
    pub sub: String,
    pub aud: String,
    pub scopes: Vec<String>,
    pub iat: i64,
    pub exp: i64,
    pub jti: String,
}

/// Response body returned by `POST /api/v1/auth/exchange`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeTokenResponse {
    pub ok: bool,
    pub token: String,
    pub token_type: String,
    pub audience: String,
    pub subject: String,
    pub store_uid: String,
    pub scopes: Vec<String>,
    pub expires_in: u64,
    pub expires_at: i64,
    pub expires_at_ms: i64,
}

fn validate_scopes(raw_scopes: &[String]) -> Result<Vec<String>, ApiError> {
    if raw_scopes.len() > MAX_EXCHANGE_SCOPES {
        return Err(ApiError::bad_request(format!(
            "scopes exceeds maximum of {MAX_EXCHANGE_SCOPES} entries"
        )));
    }
    let mut out = Vec::with_capacity(raw_scopes.len());
    for raw in raw_scopes {
        let s = raw.trim();
        if s.is_empty() || s.len() > MAX_SCOPE_LEN {
            return Err(ApiError::bad_request(format!(
                "scope length must be 1..={MAX_SCOPE_LEN} bytes"
            )));
        }
        let mut bytes = s.bytes();
        let first = bytes.next().ok_or_else(|| ApiError::bad_request("empty scope"))?;
        if !first.is_ascii_lowercase()
            || !bytes.all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b':' | b'_' | b'-' | b'.')
            })
        {
            return Err(ApiError::bad_request(format!("invalid scope '{s}'")));
        }
        if !out.iter().any(|existing| existing == s) {
            out.push(s.to_string());
        }
    }
    Ok(out)
}

fn caller_matches_allowed_roles(auth: &AuthContext, allowed: &[Value]) -> bool {
    let roles: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
    if roles.is_empty() {
        return false;
    }
    if auth.identity.principal.is_agent() {
        return roles.iter().any(|r| r.eq_ignore_ascii_case("agent"));
    }
    match auth.identity.scope {
        AuthScope::Owner => roles.iter().any(|r| {
            r.eq_ignore_ascii_case("owner")
                || r.eq_ignore_ascii_case("admin")
                || r.eq_ignore_ascii_case("member")
                || r.eq_ignore_ascii_case("human")
        }),
        AuthScope::Peer => roles.iter().any(|r| {
            r.eq_ignore_ascii_case("member")
                || r.eq_ignore_ascii_case("peer")
                || r.eq_ignore_ascii_case("human")
        }),
        AuthScope::ReadOnly => false,
    }
}

/// Mints a short-TTL, audience-bound `impx1.*` HMAC-SHA256 capability token.
pub fn mint_capability_token(
    secret: &[u8; 32],
    claims: &CapabilityTokenClaims,
) -> Result<String, String> {
    if claims.v != 1 || claims.typ != CAP_TOKEN_TYPE {
        return Err("invalid capability token version or type".into());
    }
    ServiceAudience::parse(&claims.aud)?;
    Principal::parse(&claims.sub)?;
    if claims.exp <= claims.iat || claims.exp - claims.iat > MAX_EXCHANGE_TTL_SECS as i64 {
        return Err("capability token TTL out of bounds".into());
    }
    let json_bytes = serde_json::to_vec(claims).map_err(|e| format!("encode claims: {e}"))?;
    let claims_b64 = URL_SAFE_NO_PAD.encode(json_bytes);
    let mac = hmac_sha256(secret, &[CAP_TOKEN_DOMAIN, claims_b64.as_bytes()]);
    Ok(format!("{CAP_TOKEN_PREFIX}{claims_b64}.{}", hex::encode(mac)))
}

/// Verifies an `impx1.*` capability token in constant time against `secret`,
/// `expected_audience`, optional `expected_store_uid`, and `now_secs`.
pub fn verify_capability_token(
    secret: &[u8; 32],
    token: &str,
    expected_audience: &str,
    expected_store_uid: Option<&str>,
    now_secs: i64,
) -> Result<CapabilityTokenClaims, String> {
    let trimmed = token.trim();
    let rest = trimmed
        .strip_prefix(CAP_TOKEN_PREFIX)
        .ok_or_else(|| "invalid capability token prefix".to_string())?;
    let (claims_b64, hex_mac) = rest
        .split_once('.')
        .ok_or_else(|| "malformed capability token".to_string())?;
    if claims_b64.is_empty() || hex_mac.len() != 64 {
        return Err("malformed capability token".into());
    }
    let mut got_mac = [0u8; 32];
    hex::decode_to_slice(hex_mac, &mut got_mac)
        .map_err(|_| "malformed capability token signature".to_string())?;
    let expected_mac = hmac_sha256(secret, &[CAP_TOKEN_DOMAIN, claims_b64.as_bytes()]);
    if !bool::from(got_mac.ct_eq(&expected_mac)) {
        return Err("invalid capability token signature".into());
    }
    let raw_claims = URL_SAFE_NO_PAD
        .decode(claims_b64.as_bytes())
        .map_err(|_| "malformed capability token claims".to_string())?;
    let claims: CapabilityTokenClaims = serde_json::from_slice(&raw_claims)
        .map_err(|_| "invalid capability token claims JSON".to_string())?;
    if claims.v != 1 || claims.typ != CAP_TOKEN_TYPE {
        return Err("unsupported capability token version or type".into());
    }
    ServiceAudience::parse(&claims.aud)?;
    Principal::parse(&claims.sub)?;
    if claims.aud != expected_audience {
        return Err("capability token audience mismatch".into());
    }
    if let Some(uid) = expected_store_uid {
        if claims.store_uid != uid {
            return Err("capability token store_uid mismatch".into());
        }
    }
    if claims.exp <= claims.iat || claims.exp - claims.iat > MAX_EXCHANGE_TTL_SECS as i64 {
        return Err("capability token TTL out of bounds".into());
    }
    if now_secs >= claims.exp {
        return Err("capability token expired".into());
    }
    Ok(claims)
}

/// `POST /api/v1/auth/exchange` — exchanges an authenticated Peer/Owner Store
/// credential for a short-TTL (`<= 300 s`), audience-scoped capability token.
pub(crate) async fn handle_auth_exchange(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    payload: Result<Json<ExchangeTokenRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    if !auth.identity.scope.can_write() {
        return Err(ApiError::forbidden());
    }
    let req = extract_json(payload)?;
    let audience = ServiceAudience::parse(&req.audience).map_err(ApiError::bad_request)?;
    let scopes = validate_scopes(&req.scopes)?;
    let ttl_secs = match req.ttl_secs {
        Some(0) => return Err(ApiError::bad_request("ttl_secs must be >= 1")),
        Some(raw) => raw.min(MAX_EXCHANGE_TTL_SECS),
        None => DEFAULT_EXCHANGE_TTL_SECS,
    };

    let policy = auth.session.read_policy();
    let backend = Arc::clone(state.store.backend());
    let caller_str = auth.identity.principal.as_str().to_string();
    let aud_str = audience.as_str().to_string();
    let req_scopes = scopes.clone();
    let auth_check = auth.clone();
    let now_ms = epoch_now_ms();

    let store_uid: String = run_blocking(move || {
        // 1. Fail closed if the caller's Store principal node carries a revoked/guest tag.
        if let Some(caller_node) = read_live_node(backend.as_ref(), &caller_str)? {
            if node_has_revocation_tag(&caller_node) || caller_node.has_tag("role:guest") {
                return Err(ApiError::forbidden());
            }
        }

        // 2. If a `service:<slug>` descriptor node exists in Store, enforce visibility,
        //    enabled flag, `allowed_roles`, and `allowed_scopes`.
        if let Some(svc_node) = read_live_node(backend.as_ref(), &aud_str)? {
            let visible = policy
                .is_node_visible_for_backend(backend.as_ref(), &svc_node)
                .map_err(|_| ApiError::forbidden())?;
            if !visible {
                return Err(ApiError::forbidden());
            }
            if svc_node
                .body
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                return Err(ApiError::forbidden());
            }
            if let Some(roles) = svc_node.body.get("allowed_roles").and_then(Value::as_array) {
                if !caller_matches_allowed_roles(&auth_check, roles) {
                    return Err(ApiError::forbidden());
                }
            }
            if let Some(allowed) = svc_node.body.get("allowed_scopes").and_then(Value::as_array) {
                let allowed_set: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
                if req_scopes.iter().any(|s| !allowed_set.contains(&s.as_str())) {
                    return Err(ApiError::forbidden());
                }
            }
        }

        // 3. Enforce ReadAuthorizer event check (fail closed on deny or error).
        let synth_event = StoreEvent {
            seq: 0,
            kind: "auth.exchange".to_string(),
            target: aud_str,
            actor: caller_str,
            payload: Value::Null,
            created_at: now_ms,
            client_op_id: None,
        };
        let mut cache = HashMap::new();
        let allowed = policy
            .is_event_visible(backend.as_ref(), &synth_event, &mut cache)
            .map_err(|_| ApiError::forbidden())?;
        if !allowed {
            return Err(ApiError::forbidden());
        }

        let meta = match backend
            .read(StoreRead::SyncMeta)
            .map_err(|_| ApiError::internal())?
        {
            StoreReadResult::SyncMeta(m) => m,
            _ => return Err(ApiError::internal()),
        };
        Ok(meta.store_uid)
    })
    .await?;

    let mut jti_bytes = [0u8; 16];
    let secret_rand = generate_store_secret().map_err(|_| ApiError::internal())?;
    jti_bytes.copy_from_slice(&secret_rand[..16]);

    let iat = (now_ms / 1000).max(0);
    let exp = iat.saturating_add(ttl_secs as i64);
    let expires_at_ms = exp.saturating_mul(1000);
    let claims = CapabilityTokenClaims {
        v: 1,
        typ: CAP_TOKEN_TYPE.to_string(),
        iss: state.auth_backend.instance_id().to_string(),
        store_uid: store_uid.clone(),
        sub: auth.identity.principal.as_str().to_string(),
        aud: audience.as_str().to_string(),
        scopes: scopes.clone(),
        iat,
        exp,
        jti: hex::encode(jti_bytes),
    };
    let token =
        mint_capability_token(&state.exchange_secret, &claims).map_err(|_| ApiError::internal())?;

    Ok(json_no_store(
        StatusCode::OK,
        ExchangeTokenResponse {
            ok: true,
            token,
            token_type: "Bearer".to_string(),
            audience: claims.aud,
            subject: claims.sub,
            store_uid,
            scopes,
            expires_in: ttl_secs,
            expires_at: exp,
            expires_at_ms,
        },
    ))
}
