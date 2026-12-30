//! OIDC Authorization Code + PKCE (`S256`) authentication, discovery/JWKS
//! verification, `state` + `nonce` CSRF binding, and strict web/mobile
//! redirect URI allowlisting (`specs/multi-user.md` §5.1 / `M3.1`).

use crate::auth::{
    ct_eq, evaluate_store_member_access, extract_named_cookie_value,
    map_external_login_to_human_principal, principal_matches_revocation_target,
    resolve_request_origin_with, should_set_session_cookie_secure, AuthTransport,
    AuthenticatedIdentity, DigestTokenAuthBackend, Principal, TokenGrant, TrustedProxy,
};
use crate::config::{
    validate_oidc_http_url, validate_oidc_redirect_uri, ApiError, OidcAuthConfig,
    DEFAULT_MOBILE_OIDC_REDIRECT_URI,
};
use crate::device_auth::DeviceScope;
use crate::handlers::{extract_json, json_no_store};
use crate::server::{run_blocking, AppState};
use axum::extract::rejection::JsonRejection;
use axum::extract::{Extension, Query, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_core::lock_or_recover;
use impromptu_core::state::epoch_now_ms;
use impromptu_store::{generate_store_secret, hmac_sha256};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use p256::EncodedPoint;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const OIDC_STATE_COOKIE_NAME: &str = "imp_oidc_state";
const OIDC_FLOW_TTL_MS: i64 = 300_000;
const OIDC_DISCOVERY_TTL_MS: i64 = 300_000;
const OIDC_SESSION_TTL_MS: i64 = 900_000;
const MAX_PENDING_OIDC_FLOWS: usize = 1_024;
const MAX_OIDC_RESPONSE_BYTES: usize = 512 * 1024;
const CLOCK_SKEW_SECS: i64 = 30;
const OIDC_HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct OidcDiscoveryDoc {
    pub(crate) issuer: String,
    pub(crate) authorization_endpoint: String,
    pub(crate) token_endpoint: String,
    #[serde(default)]
    pub(crate) jwks_uri: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwksDoc {
    keys: Vec<JwkKey>,
}

#[derive(Debug, Clone, Deserialize)]
struct JwkKey {
    kty: String,
    #[serde(default)]
    kid: Option<String>,
    #[serde(default, rename = "use")]
    key_use: Option<String>,
    #[serde(default)]
    alg: Option<String>,
    #[serde(default)]
    crv: Option<String>,
    #[serde(default)]
    x: Option<String>,
    #[serde(default)]
    y: Option<String>,
}

#[derive(Clone)]
struct CachedDiscovery {
    doc: OidcDiscoveryDoc,
    fetched_at_ms: i64,
}

#[derive(Clone)]
struct CachedJwks {
    keys: Vec<JwkKey>,
    jwks_uri: String,
    fetched_at_ms: i64,
}

#[derive(Clone)]
struct OidcPendingFlow {
    csrf_cookie_token: String,
    nonce: String,
    code_verifier: String,
    idp_redirect_uri: String,
    post_auth_redirect: Option<String>,
    client_code_challenge: Option<String>,
    expires_at_ms: i64,
}

#[derive(Clone)]
struct PendingMobileCode {
    principal: Principal,
    device_scope: DeviceScope,
    code_challenge: String,
    expires_at_ms: i64,
}

/// Stateful OIDC discovery, JWKS, PKCE flow state, and session registry.
pub(crate) struct OidcRuntime {
    config: OidcAuthConfig,
    base_path: String,
    public_url: String,
    http: reqwest::Client,
    discovery: Mutex<Option<CachedDiscovery>>,
    jwks: Mutex<Option<CachedJwks>>,
    flows: Mutex<HashMap<String, OidcPendingFlow>>,
    mobile_codes: Mutex<HashMap<String, PendingMobileCode>>,
    sessions: Arc<DigestTokenAuthBackend>,
}

impl OidcRuntime {
    pub(crate) fn new(
        config: OidcAuthConfig,
        base_path: String,
        public_url: String,
        sessions: Arc<DigestTokenAuthBackend>,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(OIDC_HTTP_TIMEOUT)
            .build()
            .map_err(|e| format!("failed to construct OIDC HTTP client: {e}"))?;
        Ok(Self {
            config,
            base_path,
            public_url,
            http,
            discovery: Mutex::new(None),
            jwks: Mutex::new(None),
            flows: Mutex::new(HashMap::new()),
            mobile_codes: Mutex::new(HashMap::new()),
            sessions,
        })
    }

    /// Revokes an OIDC-issued session cookie token and cancels its open streams.
    pub(crate) fn revoke_session_cookie(&self, raw_token: &str) -> bool {
        self.sessions.revoke_token(AuthTransport::Cookie, raw_token)
    }

    /// Revokes an OIDC-issued fallback Bearer token and cancels its open streams.
    pub(crate) fn revoke_bearer_token(&self, raw_token: &str) -> bool {
        self.sessions.revoke_token(AuthTransport::Bearer, raw_token)
    }

    /// Revokes all OIDC sessions and burns pending mobile handoff codes for
    /// `principal` (trimmed) and any owned `agent:<owner>--*` handle.
    ///
    /// Locks `sessions` and `mobile_codes` sequentially (never nested).
    pub(crate) fn revoke_for_principal(&self, principal: &str) -> usize {
        let target = principal.trim();
        if target.is_empty() {
            return 0;
        }
        let revoked_sessions = self.sessions.revoke_for_principal(target);
        let now_ms = epoch_now_ms();
        let mut burned_codes = 0usize;
        {
            let mut mcodes = lock_or_recover(&self.mobile_codes);
            mcodes.retain(|_, code| {
                if now_ms >= code.expires_at_ms {
                    return false;
                }
                if principal_matches_revocation_target(&code.principal, target) {
                    burned_codes += 1;
                    return false;
                }
                true
            });
        }
        revoked_sessions.saturating_add(burned_codes)
    }

    /// Returns distinct principals holding an unrevoked, unexpired OIDC session
    /// or an unexpired pending mobile handoff code.
    ///
    /// Locks `sessions` and `mobile_codes` sequentially (never nested).
    pub(crate) fn active_principals(&self) -> HashSet<String> {
        let mut principals = self.sessions.active_principals();
        let now_ms = epoch_now_ms();
        let mcodes = lock_or_recover(&self.mobile_codes);
        for code in mcodes.values() {
            if now_ms < code.expires_at_ms {
                principals.insert(code.principal.as_str().to_string());
            }
        }
        principals
    }

    pub(crate) fn hello_metadata(&self) -> Value {
        let cached_authz = lock_or_recover(&self.discovery)
            .as_ref()
            .map(|c| c.doc.authorization_endpoint.clone());
        let authz_ep = if !self.config.authorization_endpoint.is_empty() {
            self.config.authorization_endpoint.clone()
        } else if let Some(ep) = cached_authz {
            ep
        } else {
            format!("{}/authorize", self.config.issuer_url.trim_end_matches('/'))
        };
        json!({
            "issuer_url": self.config.issuer_url,
            "client_id": self.config.client_id,
            "authorization_endpoint": authz_ep,
            "start_endpoint": format!("{}/api/auth/oidc/start", self.base_path),
            "callback_endpoint": format!("{}/api/auth/oidc/callback", self.base_path),
            "exchange_endpoint": format!("{}/api/auth/oidc/exchange", self.base_path),
            "mobile_redirect_uri": if self.config.allow_mobile_redirect {
                Value::String(DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string())
            } else {
                Value::Null
            },
        })
    }

    async fn get_discovery(&self) -> Result<OidcDiscoveryDoc, ApiError> {
        let now_ms = epoch_now_ms();
        {
            let guard = lock_or_recover(&self.discovery);
            if let Some(c) = guard.as_ref() {
                if now_ms.saturating_sub(c.fetched_at_ms) < OIDC_DISCOVERY_TTL_MS {
                    return Ok(c.doc.clone());
                }
            }
        }
        let well_known = format!(
            "{}/.well-known/openid-configuration",
            self.config.issuer_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .get(&well_known)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| ApiError::unavailable("OIDC discovery endpoint unreachable"))?;
        if !resp.status().is_success() {
            return Err(ApiError::unavailable("OIDC discovery returned error status"));
        }
        let bytes = read_bounded_bytes(resp).await?;
        let doc: OidcDiscoveryDoc = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError::unauthorized("invalid OIDC discovery document"))?;
        if !issuers_match(&doc.issuer, &self.config.issuer_url) {
            return Err(ApiError::unauthorized("OIDC discovery issuer mismatch"));
        }
        validate_oidc_http_url(&doc.authorization_endpoint, self.config.allow_insecure_http)
            .map_err(|_| ApiError::unauthorized("invalid OIDC authorization_endpoint"))?;
        validate_oidc_http_url(&doc.token_endpoint, self.config.allow_insecure_http)
            .map_err(|_| ApiError::unauthorized("invalid OIDC token_endpoint"))?;
        if let Some(ref jwks) = doc.jwks_uri {
            validate_oidc_http_url(jwks, self.config.allow_insecure_http)
                .map_err(|_| ApiError::unauthorized("invalid OIDC jwks_uri"))?;
        }
        *lock_or_recover(&self.discovery) = Some(CachedDiscovery {
            doc: doc.clone(),
            fetched_at_ms: now_ms,
        });
        Ok(doc)
    }

    async fn get_jwks(&self, jwks_uri: &str, force_refresh: bool) -> Result<Vec<JwkKey>, ApiError> {
        let now_ms = epoch_now_ms();
        if !force_refresh {
            let guard = lock_or_recover(&self.jwks);
            if let Some(c) = guard.as_ref() {
                if c.jwks_uri == jwks_uri
                    && now_ms.saturating_sub(c.fetched_at_ms) < OIDC_DISCOVERY_TTL_MS
                {
                    return Ok(c.keys.clone());
                }
            }
        }
        let resp = self
            .http
            .get(jwks_uri)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|_| ApiError::unavailable("OIDC JWKS endpoint unreachable"))?;
        if !resp.status().is_success() {
            return Err(ApiError::unavailable("OIDC JWKS endpoint returned error"));
        }
        let bytes = read_bounded_bytes(resp).await?;
        let doc: JwksDoc = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError::unauthorized("invalid OIDC JWKS document"))?;
        *lock_or_recover(&self.jwks) = Some(CachedJwks {
            keys: doc.keys.clone(),
            jwks_uri: jwks_uri.to_string(),
            fetched_at_ms: now_ms,
        });
        Ok(doc.keys)
    }

    fn canonical_callback_url(
        &self,
        headers: &HeaderMap,
        trusted_proxy: bool,
    ) -> Result<String, ApiError> {
        let base = if !self.public_url.is_empty() {
            self.public_url.trim_end_matches('/').to_string()
        } else {
            let origin = resolve_request_origin_with(headers, trusted_proxy)?;
            format!("{origin}{}", self.base_path)
        };
        Ok(format!("{base}/api/auth/oidc/callback"))
    }

    fn validate_redirect_uri_allowlist(
        &self,
        raw: &str,
        canonical_callback: &str,
    ) -> Result<String, ApiError> {
        let norm = validate_oidc_redirect_uri(raw, self.config.allow_insecure_http)
            .map_err(|_| ApiError::bad_request("disallowed redirect_uri"))?;
        if norm == canonical_callback {
            return Ok(norm);
        }
        if self.config.allow_mobile_redirect && norm == DEFAULT_MOBILE_OIDC_REDIRECT_URI {
            return Ok(norm);
        }
        if self
            .config
            .allowed_redirect_uris
            .iter()
            .any(|allowed| allowed == &norm)
        {
            return Ok(norm);
        }
        Err(ApiError::bad_request("disallowed redirect_uri"))
    }

    async fn exchange_code_and_verify_id_token(
        &self,
        doc: &OidcDiscoveryDoc,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
        expected_nonce: Option<&str>,
    ) -> Result<Principal, ApiError> {
        let mut form: Vec<(&str, &str)> = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", &self.config.client_id),
            ("code_verifier", code_verifier),
        ];
        if !self.config.client_secret.trim().is_empty() {
            form.push(("client_secret", self.config.client_secret.trim()));
        }
        let form_body = form
            .iter()
            .map(|(k, v)| format!("{}={}", percent_encode_param(k), percent_encode_param(v)))
            .collect::<Vec<_>>()
            .join("&");
        let resp = self
            .http
            .post(&doc.token_endpoint)
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(form_body)
            .send()
            .await
            .map_err(|_| ApiError::unavailable("OIDC token endpoint unreachable"))?;
        if !resp.status().is_success() {
            return Err(ApiError::unauthorized("OIDC token exchange rejected"));
        }
        let bytes = read_bounded_bytes(resp).await?;
        let tok_json: Value = serde_json::from_slice(&bytes)
            .map_err(|_| ApiError::unauthorized("invalid OIDC token response"))?;
        let id_token = tok_json
            .get("id_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::unauthorized("OIDC token response missing id_token"))?;
        self.verify_id_token(doc, id_token, expected_nonce).await
    }

    async fn verify_id_token(
        &self,
        doc: &OidcDiscoveryDoc,
        id_token: &str,
        expected_nonce: Option<&str>,
    ) -> Result<Principal, ApiError> {
        let mut parts = id_token.split('.');
        let Some(hdr_b64) = parts.next() else {
            return Err(ApiError::unauthorized("malformed id_token"));
        };
        let Some(claims_b64) = parts.next() else {
            return Err(ApiError::unauthorized("malformed id_token"));
        };
        let Some(sig_b64) = parts.next() else {
            return Err(ApiError::unauthorized("malformed id_token"));
        };
        if parts.next().is_some()
            || hdr_b64.is_empty()
            || claims_b64.is_empty()
            || sig_b64.is_empty()
        {
            return Err(ApiError::unauthorized("malformed id_token"));
        }
        let hdr_bytes = URL_SAFE_NO_PAD
            .decode(hdr_b64)
            .map_err(|_| ApiError::unauthorized("malformed id_token header"))?;
        let claims_bytes = URL_SAFE_NO_PAD
            .decode(claims_b64)
            .map_err(|_| ApiError::unauthorized("malformed id_token claims"))?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| ApiError::unauthorized("malformed id_token signature"))?;

        let hdr_val: Value = serde_json::from_slice(&hdr_bytes)
            .map_err(|_| ApiError::unauthorized("invalid id_token header JSON"))?;
        let claims: Value = serde_json::from_slice(&claims_bytes)
            .map_err(|_| ApiError::unauthorized("invalid id_token claims JSON"))?;

        let alg = hdr_val
            .get("alg")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if alg.is_empty() || alg.eq_ignore_ascii_case("none") {
            return Err(ApiError::unauthorized("unsigned id_token rejected"));
        }
        let kid = hdr_val.get("kid").and_then(Value::as_str);
        let signing_input = format!("{hdr_b64}.{claims_b64}");

        match alg {
            "ES256" => {
                let jwks_uri = doc.jwks_uri.as_deref().ok_or_else(|| {
                    ApiError::unauthorized("OIDC discovery missing jwks_uri for ES256")
                })?;
                let mut keys = self.get_jwks(jwks_uri, false).await?;
                if !verify_es256_against_jwks(&keys, kid, signing_input.as_bytes(), &sig_bytes) {
                    keys = self.get_jwks(jwks_uri, true).await?;
                    if !verify_es256_against_jwks(&keys, kid, signing_input.as_bytes(), &sig_bytes) {
                        return Err(ApiError::unauthorized("invalid ES256 id_token signature"));
                    }
                }
            }
            "HS256" => {
                let secret = self.config.client_secret.trim();
                if secret.is_empty() {
                    return Err(ApiError::unauthorized(
                        "HS256 id_token requires configured client_secret",
                    ));
                }
                let expected_mac = hmac_sha256(secret.as_bytes(), &[signing_input.as_bytes()]);
                if !ct_eq(&expected_mac, &sig_bytes) {
                    return Err(ApiError::unauthorized("invalid HS256 id_token signature"));
                }
            }
            _ => {
                return Err(ApiError::unauthorized(
                    "unsupported id_token signing algorithm",
                ));
            }
        }

        let iss = claims
            .get("iss")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::unauthorized("id_token missing iss"))?;
        if !issuers_match(iss, &doc.issuer) {
            return Err(ApiError::unauthorized("id_token issuer mismatch"));
        }

        if !verify_audience(&claims, &self.config.client_id) {
            return Err(ApiError::unauthorized("id_token audience mismatch"));
        }

        let now_secs = epoch_now_ms() / 1000;
        let exp = claims
            .get("exp")
            .and_then(Value::as_i64)
            .ok_or_else(|| ApiError::unauthorized("id_token missing exp"))?;
        if now_secs >= exp.saturating_add(CLOCK_SKEW_SECS) {
            return Err(ApiError::unauthorized("id_token expired"));
        }
        if let Some(nbf) = claims.get("nbf").and_then(Value::as_i64) {
            if now_secs.saturating_add(CLOCK_SKEW_SECS) < nbf {
                return Err(ApiError::unauthorized("id_token not yet valid"));
            }
        }

        if let Some(want_nonce) = expected_nonce {
            let got_nonce = claims
                .get("nonce")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::unauthorized("id_token missing nonce"))?;
            if !ct_eq(got_nonce.as_bytes(), want_nonce.as_bytes()) {
                return Err(ApiError::unauthorized("id_token nonce mismatch"));
            }
        }

        let email_verified_claim = match claims.get("email_verified") {
            None => None,
            Some(Value::Bool(b)) => Some(*b),
            Some(_) => {
                return Err(ApiError::forbidden_reason(
                    "OIDC email_verified claim must be a boolean",
                ));
            }
        };
        if email_verified_claim == Some(false) {
            return Err(ApiError::forbidden_reason("OIDC email is not verified"));
        }
        if !self.config.allowed_domains.is_empty() {
            if email_verified_claim != Some(true) {
                return Err(ApiError::forbidden_reason("OIDC email is not verified"));
            }
            let email = claims
                .get("email")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::forbidden_reason("OIDC id_token missing email claim"))?;
            let Some((_, domain)) = email.trim().split_once('@') else {
                return Err(ApiError::forbidden_reason("OIDC email missing domain"));
            };
            let dom_lc = domain.to_ascii_lowercase();
            if !self.config.allowed_domains.iter().any(|d| d == &dom_lc) {
                return Err(ApiError::forbidden_reason("OIDC email domain is not allowed"));
            }
        }
        if !self.config.allowed_groups.is_empty() {
            let groups = claims
                .get("groups")
                .and_then(Value::as_array)
                .ok_or_else(|| ApiError::forbidden_reason("OIDC id_token missing groups claim"))?;
            let has_group = groups.iter().filter_map(Value::as_str).any(|g| {
                self.config
                    .allowed_groups
                    .iter()
                    .any(|allowed| allowed == g.trim())
            });
            if !has_group {
                return Err(ApiError::forbidden_reason(
                    "OIDC user is not in allowed_groups",
                ));
            }
        }

        let explicit_claim = claims.get(&self.config.claim_handle).and_then(Value::as_str);
        let (raw_handle, used_email_claim) = if let Some(v) = explicit_claim {
            (v, self.config.claim_handle == "email")
        } else if let Some(v) = claims.get("preferred_username").and_then(Value::as_str) {
            (v, false)
        } else if let Some(v) = claims.get("email").and_then(Value::as_str) {
            (v, true)
        } else if let Some(v) = claims.get("sub").and_then(Value::as_str) {
            (v, false)
        } else {
            return Err(ApiError::unauthorized("OIDC id_token missing identity claim"));
        };
        if used_email_claim && email_verified_claim != Some(true) {
            return Err(ApiError::forbidden_reason("OIDC email is not verified"));
        }

        map_external_login_to_human_principal(raw_handle, &[], true)
            .map_err(|_| ApiError::forbidden_reason("OIDC identity cannot map to valid human principal"))
    }
}

async fn read_bounded_bytes(mut resp: reqwest::Response) -> Result<Vec<u8>, ApiError> {
    if let Some(len) = resp.content_length() {
        if len > MAX_OIDC_RESPONSE_BYTES as u64 {
            return Err(ApiError::bad_request("OIDC provider response exceeds limit"));
        }
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|_| ApiError::unavailable("failed reading OIDC provider response"))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_OIDC_RESPONSE_BYTES {
            return Err(ApiError::bad_request("OIDC provider response exceeds limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn issuers_match(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

fn verify_audience(claims: &Value, client_id: &str) -> bool {
    match claims.get("aud") {
        Some(Value::String(s)) => s.trim() == client_id,
        Some(Value::Array(arr)) => {
            let contains = arr.iter().any(|v| v.as_str() == Some(client_id));
            if !contains {
                return false;
            }
            if arr.len() > 1 {
                return claims.get("azp").and_then(Value::as_str) == Some(client_id);
            }
            true
        }
        _ => false,
    }
}

fn verify_es256_against_jwks(
    keys: &[JwkKey],
    kid: Option<&str>,
    signing_input: &[u8],
    sig_bytes: &[u8],
) -> bool {
    let Ok(sig) = Signature::from_slice(sig_bytes) else {
        return false;
    };
    for key in keys {
        if key.kty != "EC" {
            continue;
        }
        if key.crv.as_deref() != Some("P-256") {
            continue;
        }
        if let Some(use_str) = key.key_use.as_deref() {
            if use_str != "sig" {
                continue;
            }
        }
        if let Some(alg_str) = key.alg.as_deref() {
            if alg_str != "ES256" {
                continue;
            }
        }
        if let Some(want_kid) = kid {
            if key.kid.as_deref() != Some(want_kid) {
                continue;
            }
        }
        let (Some(x_b64), Some(y_b64)) = (key.x.as_deref(), key.y.as_deref()) else {
            continue;
        };
        let (Ok(x_raw), Ok(y_raw)) = (URL_SAFE_NO_PAD.decode(x_b64), URL_SAFE_NO_PAD.decode(y_b64))
        else {
            continue;
        };
        if x_raw.len() != 32 || y_raw.len() != 32 {
            continue;
        }
        let point = EncodedPoint::from_affine_coordinates(
            x_raw.as_slice().into(),
            y_raw.as_slice().into(),
            false,
        );
        let Ok(vk) = VerifyingKey::from_encoded_point(&point) else {
            continue;
        };
        if vk.verify(signing_input, &sig).is_ok() {
            return true;
        }
    }
    false
}

fn random_b64url_32() -> Result<String, ApiError> {
    let bytes = generate_store_secret().map_err(|_| ApiError::internal())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn pkce_s256_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

fn is_valid_pkce_verifier(raw: &str) -> bool {
    (43..=128).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

fn percent_encode_param(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(
                char::from_digit((b >> 4) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit((b & 0x0f) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

fn oidc_state_cookie_header(
    token: &str,
    max_age_secs: u64,
    secure: bool,
    clear: bool,
    base_path: &str,
) -> String {
    let sec = if secure { "; Secure" } else { "" };
    let path = if base_path.is_empty() { "/" } else { base_path };
    if clear {
        format!("{OIDC_STATE_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path={path}; Max-Age=0{sec}")
    } else {
        format!("{OIDC_STATE_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path={path}; Max-Age={max_age_secs}{sec}")
    }
}

fn is_valid_pkce_challenge(raw: &str) -> bool {
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && URL_SAFE_NO_PAD.decode(raw).is_ok_and(|d| d.len() == 32)
}

fn is_custom_scheme_redirect(uri: &str) -> bool {
    !uri.starts_with("http://") && !uri.starts_with("https://")
}

#[derive(Debug, Deserialize)]
pub(crate) struct OidcStartQuery {
    #[serde(default)]
    redirect_uri: Option<String>,
    #[serde(default)]
    code_challenge: Option<String>,
    #[serde(default)]
    code_challenge_method: Option<String>,
}

/// `GET /api/auth/oidc/start` — initiates OIDC Authorization Code + PKCE (`S256`)
/// with `state` + `nonce` CSRF binding and strict redirect URI allowlisting.
pub(crate) async fn handle_oidc_start(
    State(state): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    Query(query): Query<OidcStartQuery>,
) -> Result<Response, ApiError> {
    let Some(oidc) = state.oidc.as_ref() else {
        return Err(ApiError::not_found("OIDC authentication is disabled"));
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let canonical_cb = oidc.canonical_callback_url(&headers, is_trusted)?;
    let post_auth_redirect = match query.redirect_uri.as_deref() {
        Some(raw) => Some(oidc.validate_redirect_uri_allowlist(raw, &canonical_cb)?),
        None => None,
    };
    let needs_client_pkce = post_auth_redirect
        .as_deref()
        .is_some_and(is_custom_scheme_redirect);
    let client_code_challenge = if needs_client_pkce
        || query.code_challenge.is_some()
        || query.code_challenge_method.is_some()
    {
        if query.code_challenge_method.as_deref().map(str::trim) != Some("S256") {
            return Err(ApiError::bad_request(
                "custom-scheme OIDC redirect requires code_challenge_method=S256",
            ));
        }
        let ch = query
            .code_challenge
            .as_deref()
            .map(str::trim)
            .filter(|c| is_valid_pkce_challenge(c))
            .ok_or_else(|| {
                ApiError::bad_request("custom-scheme OIDC redirect requires valid S256 code_challenge")
            })?;
        Some(ch.to_string())
    } else {
        None
    };
    let doc = oidc.get_discovery().await?;

    let flow_state = random_b64url_32()?;
    let csrf_cookie_token = random_b64url_32()?;
    let nonce = random_b64url_32()?;
    let code_verifier = random_b64url_32()?;
    let code_challenge = pkce_s256_challenge(&code_verifier);
    let now_ms = epoch_now_ms();

    {
        let mut flows = lock_or_recover(&oidc.flows);
        flows.retain(|_, f| now_ms < f.expires_at_ms);
        if flows.len() >= MAX_PENDING_OIDC_FLOWS {
            if let Some(oldest) = flows
                .iter()
                .min_by_key(|(_, f)| f.expires_at_ms)
                .map(|(k, _)| k.clone())
            {
                flows.remove(&oldest);
            }
        }
        flows.insert(
            flow_state.clone(),
            OidcPendingFlow {
                csrf_cookie_token: csrf_cookie_token.clone(),
                nonce: nonce.clone(),
                code_verifier,
                idp_redirect_uri: canonical_cb.clone(),
                post_auth_redirect,
                client_code_challenge,
                expires_at_ms: now_ms.saturating_add(OIDC_FLOW_TTL_MS),
            },
        );
    }

    let scope_str = oidc.config.scopes.join(" ");
    let sep = if doc.authorization_endpoint.contains('?') {
        '&'
    } else {
        '?'
    };
    let location = format!(
        "{}{}response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&nonce={}&code_challenge={}&code_challenge_method=S256",
        doc.authorization_endpoint,
        sep,
        percent_encode_param(&oidc.config.client_id),
        percent_encode_param(&canonical_cb),
        percent_encode_param(&scope_str),
        percent_encode_param(&flow_state),
        percent_encode_param(&nonce),
        percent_encode_param(&code_challenge),
    );
    let secure = should_set_session_cookie_secure(&headers, is_trusted);
    let cookie = oidc_state_cookie_header(
        &csrf_cookie_token,
        (OIDC_FLOW_TTL_MS / 1000) as u64,
        secure,
        false,
        &state.config.base_path,
    );

    let mut resp = StatusCode::FOUND.into_response();
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(hv) = HeaderValue::from_str(&location) {
        h.insert(header::LOCATION, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        h.append(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

#[derive(Debug, Deserialize)]
pub(crate) struct OidcCallbackQuery {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// `GET /api/auth/oidc/callback` — validates `state` + `imp_oidc_state` CSRF cookie,
/// redeems authorization code with `code_verifier`, verifies `id_token` + `nonce`,
/// enforces `store_members` role clamping, and issues a session or mobile handoff code.
pub(crate) async fn handle_oidc_callback(
    State(state): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    Query(query): Query<OidcCallbackQuery>,
) -> Result<Response, ApiError> {
    let Some(oidc) = state.oidc.as_ref() else {
        return Err(ApiError::not_found("OIDC authentication is disabled"));
    };
    if let Some(err_str) = query.error.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = err_str;
        return Err(ApiError::unauthorized("OIDC provider rejected authentication"));
    }
    let code = query
        .code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing OIDC authorization code"))?;
    let state_param = query
        .state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("missing OIDC state"))?;

    let cookie_tok = extract_named_cookie_value(&headers, OIDC_STATE_COOKIE_NAME)?
        .ok_or_else(|| ApiError::forbidden_reason("missing OIDC CSRF state cookie"))?;

    let now_ms = epoch_now_ms();
    let flow = {
        let mut flows = lock_or_recover(&oidc.flows);
        flows.retain(|_, f| now_ms < f.expires_at_ms);
        flows
            .remove(state_param)
            .ok_or_else(|| ApiError::unauthorized("invalid or expired OIDC state"))?
    };
    if !ct_eq(cookie_tok.as_bytes(), flow.csrf_cookie_token.as_bytes()) {
        return Err(ApiError::forbidden_reason("OIDC CSRF state cookie mismatch"));
    }

    let doc = oidc.get_discovery().await?;
    let principal = oidc
        .exchange_code_and_verify_id_token(
            &doc,
            code,
            &flow.code_verifier,
            &flow.idp_redirect_uri,
            Some(&flow.nonce),
        )
        .await?;

    let mut identity = AuthenticatedIdentity::new(
        principal.clone(),
        DeviceScope::Full.into_auth_scope(&principal),
        AuthTransport::Cookie,
    );
    identity.device_scope = Some(DeviceScope::Full);
    identity.is_external_sso = true;
    let store_clone = state.store.clone();
    let server_mu = state.server_auth.is_multi_user();
    let mut id_check = identity.clone();
    identity = run_blocking(move || {
        evaluate_store_member_access(store_clone.backend().as_ref(), server_mu, &mut id_check)?;
        Ok(id_check)
    })
    .await?;

    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let secure = should_set_session_cookie_secure(&headers, is_trusted);
    let clear_state_cookie =
        oidc_state_cookie_header("", 0, secure, true, &state.config.base_path);

    if flow.post_auth_redirect.as_deref() == Some(DEFAULT_MOBILE_OIDC_REDIRECT_URI) {
        let client_challenge = flow.client_code_challenge.ok_or_else(|| {
            ApiError::bad_request("missing PKCE code_challenge for mobile redirect")
        })?;
        let one_time = random_b64url_32()?;
        {
            let mut mcodes = lock_or_recover(&oidc.mobile_codes);
            mcodes.retain(|_, c| now_ms < c.expires_at_ms);
            if mcodes.len() >= MAX_PENDING_OIDC_FLOWS {
                if let Some(oldest) = mcodes
                    .iter()
                    .min_by_key(|(_, c)| c.expires_at_ms)
                    .map(|(k, _)| k.clone())
                {
                    mcodes.remove(&oldest);
                }
            }
            mcodes.insert(
                one_time.clone(),
                PendingMobileCode {
                    principal: identity.principal.clone(),
                    device_scope: DeviceScope::Full,
                    code_challenge: client_challenge,
                    expires_at_ms: now_ms.saturating_add(OIDC_FLOW_TTL_MS),
                },
            );
        }
        let target = format!(
            "{DEFAULT_MOBILE_OIDC_REDIRECT_URI}?code={}&state={}",
            percent_encode_param(&one_time),
            percent_encode_param(state_param),
        );
        let mut resp = StatusCode::FOUND.into_response();
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Ok(hv) = HeaderValue::from_str(&target) {
            h.insert(header::LOCATION, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&clear_state_cookie) {
            h.append(header::SET_COOKIE, hv);
        }
        return Ok(resp);
    }

    let sess_token = random_b64url_32()?;
    let expires_at_ms = now_ms.saturating_add(OIDC_SESSION_TTL_MS);
    let mut grant = TokenGrant::session_cookie(
        identity.principal.clone(),
        DeviceScope::Full.into_auth_scope(&identity.principal),
    );
    grant.expires_at_ms = Some(expires_at_ms);
    grant.device_scope = Some(DeviceScope::Full);
    grant.is_external_sso = true;
    oidc.sessions
        .insert(&sess_token, grant)
        .map_err(|_| ApiError::internal())?;
    let sess_cookie = crate::auth::session_cookie_header(
        &sess_token,
        (OIDC_SESSION_TTL_MS / 1000) as u64,
        secure,
        false,
        &state.config.base_path,
    );

    if let Some(redirect_target) = flow
        .post_auth_redirect
        .as_ref()
        .filter(|u| u.as_str() != flow.idp_redirect_uri)
    {
        let mut resp = StatusCode::FOUND.into_response();
        let h = resp.headers_mut();
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        if let Ok(hv) = HeaderValue::from_str(redirect_target) {
            h.insert(header::LOCATION, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&clear_state_cookie) {
            h.append(header::SET_COOKIE, hv);
        }
        if let Ok(hv) = HeaderValue::from_str(&sess_cookie) {
            h.append(header::SET_COOKIE, hv);
        }
        return Ok(resp);
    }

    let mut resp = json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "principal": identity.principal,
            "scope": identity.scope,
            "expires_in": OIDC_SESSION_TTL_MS / 1000,
            "expires_at_ms": expires_at_ms,
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&clear_state_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    if let Ok(hv) = HeaderValue::from_str(&sess_cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OidcExchangeReq {
    code: String,
    #[serde(default)]
    code_verifier: String,
    redirect_uri: String,
    #[serde(default)]
    device_label: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
}

/// `POST /api/auth/oidc/exchange` — exchanges an authorization code + PKCE
/// `code_verifier` (or a server-issued mobile handoff code) for a revocable
/// device Bearer token pair (`TokenPairOutput`).
pub(crate) async fn handle_oidc_exchange(
    State(state): State<AppState>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    payload: Result<Json<OidcExchangeReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Some(oidc) = state.oidc.as_ref() else {
        return Err(ApiError::not_found("OIDC authentication is disabled"));
    };
    let req = extract_json(payload)?;
    let code = req.code.trim();
    if code.is_empty() {
        return Err(ApiError::bad_request("missing OIDC authorization code"));
    }
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let canonical_cb = oidc.canonical_callback_url(&headers, is_trusted)?;
    let redirect_uri = oidc.validate_redirect_uri_allowlist(&req.redirect_uri, &canonical_cb)?;

    let now_ms = epoch_now_ms();
    let mobile_handoff = {
        let mut mcodes = lock_or_recover(&oidc.mobile_codes);
        mcodes.retain(|_, c| now_ms < c.expires_at_ms);
        mcodes.remove(code)
    };

    let (principal, device_scope) = if let Some(handoff) = mobile_handoff {
        if redirect_uri != DEFAULT_MOBILE_OIDC_REDIRECT_URI {
            return Err(ApiError::bad_request(
                "disallowed redirect_uri for mobile handoff",
            ));
        }
        let verifier = req.code_verifier.trim();
        if !is_valid_pkce_verifier(verifier)
            || !ct_eq(
                pkce_s256_challenge(verifier).as_bytes(),
                handoff.code_challenge.as_bytes(),
            )
        {
            return Err(ApiError::unauthorized(
                "invalid or missing PKCE code_verifier for mobile handoff",
            ));
        }
        (handoff.principal, handoff.device_scope)
    } else {
        if !is_valid_pkce_verifier(req.code_verifier.trim()) {
            return Err(ApiError::bad_request("invalid PKCE code_verifier"));
        }
        let doc = oidc.get_discovery().await?;
        let p = oidc
            .exchange_code_and_verify_id_token(
                &doc,
                code,
                req.code_verifier.trim(),
                &redirect_uri,
                None,
            )
            .await?;
        (p, DeviceScope::Full)
    };

    let mut id_check = AuthenticatedIdentity::new(
        principal.clone(),
        device_scope.into_auth_scope(&principal),
        AuthTransport::Bearer,
    );
    id_check.device_scope = Some(device_scope);
    id_check.is_external_sso = true;
    let store_clone = state.store.clone();
    let server_mu = state.server_auth.is_multi_user();
    let checked = run_blocking(move || {
        evaluate_store_member_access(store_clone.backend().as_ref(), server_mu, &mut id_check)?;
        Ok(id_check)
    })
    .await?;

    if let Some(dev_store) = state.device_auth.clone() {
        let instance_id = state.auth_backend.instance_id().to_string();
        let p_str = checked.principal.as_str().to_string();
        let label = req.device_label;
        let platform = req.platform;
        let app_version = req.app_version;
        let pair = run_blocking(move || {
            dev_store
                .issue_direct_sso_device_tokens(
                    &p_str,
                    device_scope,
                    label.as_deref(),
                    platform.as_deref(),
                    app_version.as_deref(),
                    &instance_id,
                )
                .map_err(|e| match e {
                    crate::device_auth::DeviceAuthError::BadRequest(m) => ApiError::bad_request(m),
                    crate::device_auth::DeviceAuthError::Unauthorized(m) => {
                        ApiError::unauthorized(m)
                    }
                    crate::device_auth::DeviceAuthError::Conflict(m) => ApiError::conflict(m),
                    _ => ApiError::internal(),
                })
        })
        .await?;
        return Ok(json_no_store(StatusCode::OK, pair));
    }

    let access_token = random_b64url_32()?;
    let expires_at_ms = now_ms.saturating_add(OIDC_SESSION_TTL_MS);
    let mut grant = TokenGrant::bearer(
        checked.principal.clone(),
        device_scope.into_auth_scope(&checked.principal),
    );
    grant.expires_at_ms = Some(expires_at_ms);
    grant.device_scope = Some(device_scope);
    grant.is_external_sso = true;
    oidc.sessions
        .insert(&access_token, grant)
        .map_err(|_| ApiError::internal())?;
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "token_type": "Bearer",
            "access_token": access_token,
            "expires_in": OIDC_SESSION_TTL_MS / 1000,
            "expires_at_ms": expires_at_ms,
            "instance_id": state.auth_backend.instance_id(),
            "principal": checked.principal,
            "scope": checked.scope,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthScope;

    #[test]
    fn runtime_active_principals_and_revoke_cover_mobile_codes_and_omit_expired() {
        let sessions = Arc::new(DigestTokenAuthBackend::new("inst_oidc_unit"));
        let rt = OidcRuntime::new(
            OidcAuthConfig::default(),
            String::new(),
            String::new(),
            sessions.clone(),
        )
        .unwrap();
        let now_ms = epoch_now_ms();
        let mut alice_grant =
            TokenGrant::session_cookie(Principal::parse("human:alice").unwrap(), AuthScope::Owner);
        alice_grant.expires_at_ms = Some(now_ms + 60_000);
        sessions.insert("alice-cookie", alice_grant).unwrap();

        let mut bob_grant =
            TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Peer);
        bob_grant.expires_at_ms = Some(now_ms + 60_000);
        sessions.insert("bob-bearer", bob_grant).unwrap();

        {
            let mut mcodes = lock_or_recover(&rt.mobile_codes);
            mcodes.insert(
                "bob-live".into(),
                PendingMobileCode {
                    principal: Principal::parse("human:bob").unwrap(),
                    device_scope: DeviceScope::Full,
                    code_challenge: "ch1".into(),
                    expires_at_ms: now_ms + 60_000,
                },
            );
            mcodes.insert(
                "carol-live".into(),
                PendingMobileCode {
                    principal: Principal::parse("human:carol").unwrap(),
                    device_scope: DeviceScope::Full,
                    code_challenge: "ch2".into(),
                    expires_at_ms: now_ms + 60_000,
                },
            );
            mcodes.insert(
                "dave-expired".into(),
                PendingMobileCode {
                    principal: Principal::parse("human:dave").unwrap(),
                    device_scope: DeviceScope::Full,
                    code_challenge: "ch3".into(),
                    expires_at_ms: now_ms - 1,
                },
            );
        }

        assert_eq!(
            rt.active_principals(),
            HashSet::from([
                "human:alice".to_string(),
                "human:bob".to_string(),
                "human:carol".to_string(),
            ])
        );
        assert!(!rt.revoke_bearer_token("alice-cookie"));
        assert!(!rt.revoke_session_cookie("bob-bearer"));
        assert_eq!(rt.revoke_for_principal("  human:bob "), 2);
        assert_eq!(rt.revoke_for_principal("human:bob"), 0);
        assert!(rt.revoke_session_cookie("alice-cookie"));
        assert_eq!(
            rt.active_principals(),
            HashSet::from(["human:carol".to_string()])
        );
        let remaining: Vec<String> = lock_or_recover(&rt.mobile_codes).keys().cloned().collect();
        assert_eq!(remaining, vec!["carol-live".to_string()]);
    }
}
