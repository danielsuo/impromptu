//! Integration tests for M3.1 MultiUser HTTP auth (`specs/multi-user.md`):
//! - OIDC Authorization Code + PKCE (`S256`), `state`/`nonce` CSRF, ES256 JWKS,
//!   strict redirect URI allowlist, and `impromptu://auth/callback` exchange
//! - `store_members` role clamping, revocation, ETag invalidation, and live SSE
//!   termination on revocation/demotion
//! - Trusted reverse-proxy `[auth.proxy]` and `x-impromptu-principal` MultiUser lockdown
//! - Tailscale Unix-socket `SO_PEERCRED` + `tailscaled` `/localapi/v0/whois` identity auth

use axum::extract::{Form, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
use impromptu_store::{
    epoch_now_ms, CommitOp, MemoryBackend, Store, StoreBackend, StoreRead, StoreServerAuth,
};
use impromptu_store_http::{
    AuthConfig, AuthScope, DeviceAuthStore, DeviceScope, DigestTokenAuthBackend, OidcAuthConfig,
    Principal, ProxyAuthConfig, ReadProjectionOpts, ReadRequest, StoreHttpConfig, StoreHttpServer,
    TailscaleIdentityConfig, TailscaleServeUnixListener, TokenGrant,
    DEFAULT_MOBILE_OIDC_REDIRECT_URI, PRINCIPAL_HEADER,
};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use p256::SecretKey;
use reqwest::redirect::Policy;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UnixListener, UnixStream};

fn no_redirect_client() -> Client {
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .expect("http client")
}

fn store_members_table() -> TableSpec {
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn ensure_and_upsert_member(backend: &MemoryBackend, principal: &str, role: &str, status: &str) {
    let spec = store_members_table();
    let store = Store::from_backend(Arc::new(backend.clone()));
    let _ = store.ensure_table_spec(&spec);
    let mut values = std::collections::BTreeMap::new();
    values.insert("principal".into(), SqlVal::Text(principal.into()));
    values.insert("role".into(), SqlVal::Text(role.into()));
    values.insert("status".into(), SqlVal::Text(status.into()));
    backend
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values,
                actor: "store".into(),
                silent: false,
            }],
        )
        .expect("upsert store_members");
}

fn sign_es256_jwt(signing_key: &SigningKey, kid: &str, claims: &Value) -> String {
    let hdr_b64 = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({ "alg": "ES256", "typ": "JWT", "kid": kid })).unwrap(),
    );
    let claims_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let input = format!("{hdr_b64}.{claims_b64}");
    let sig: Signature = signing_key.sign(input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    format!("{input}.{sig_b64}")
}

#[derive(Clone)]
struct MockIdpState {
    issuer: String,
    signing_key: SigningKey,
    kid: String,
    codes: Arc<Mutex<HashMap<String, MockAuthCode>>>,
    next_id_token_override: Arc<Mutex<Option<String>>>,
}

#[derive(Clone)]
struct MockAuthCode {
    redirect_uri: String,
    code_challenge: String,
    nonce: Option<String>,
    email: String,
    preferred_username: String,
    groups: Vec<String>,
}

#[derive(Deserialize)]
struct MockAuthzQuery {
    client_id: String,
    redirect_uri: String,
    state: String,
    #[serde(default)]
    nonce: Option<String>,
    code_challenge: String,
    code_challenge_method: String,
}

async fn mock_idp_discovery(State(st): State<MockIdpState>) -> impl IntoResponse {
    Json(json!({
        "issuer": st.issuer,
        "authorization_endpoint": format!("{}/authorize", st.issuer),
        "token_endpoint": format!("{}/token", st.issuer),
        "jwks_uri": format!("{}/jwks", st.issuer),
    }))
}

async fn mock_idp_jwks(State(st): State<MockIdpState>) -> impl IntoResponse {
    let pt = st.signing_key.verifying_key().to_encoded_point(false);
    let x = URL_SAFE_NO_PAD.encode(pt.x().expect("x"));
    let y = URL_SAFE_NO_PAD.encode(pt.y().expect("y"));
    Json(json!({
        "keys": [{
            "kty": "EC",
            "crv": "P-256",
            "use": "sig",
            "alg": "ES256",
            "kid": st.kid,
            "x": x,
            "y": y,
        }]
    }))
}

async fn mock_idp_authorize(
    State(st): State<MockIdpState>,
    Query(q): Query<MockAuthzQuery>,
) -> impl IntoResponse {
    assert_eq!(q.client_id, "impromptu-client");
    assert_eq!(q.code_challenge_method, "S256");
    let code = format!("code_{}", st.codes.lock().unwrap().len() + 1);
    st.codes.lock().unwrap().insert(
        code.clone(),
        MockAuthCode {
            redirect_uri: q.redirect_uri.clone(),
            code_challenge: q.code_challenge,
            nonce: q.nonce,
            email: "alice@example.com".to_string(),
            preferred_username: "alice".to_string(),
            groups: vec!["eng".to_string()],
        },
    );
    let loc = format!("{}?code={}&state={}", q.redirect_uri, code, q.state);
    (StatusCode::FOUND, [(axum::http::header::LOCATION, loc)])
}

async fn mock_idp_token(
    State(st): State<MockIdpState>,
    Form(form): Form<HashMap<String, String>>,
) -> impl IntoResponse {
    let Some(code) = form.get("code") else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "missing_code" }))).into_response();
    };
    let Some(rec) = st.codes.lock().unwrap().remove(code) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "invalid_code" }))).into_response();
    };
    if form.get("redirect_uri").map(String::as_str) != Some(rec.redirect_uri.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "redirect_uri_mismatch" })),
        )
            .into_response();
    }
    let verifier = form.get("code_verifier").map(String::as_str).unwrap_or("");
    let digest = Sha256::digest(verifier.as_bytes());
    let computed_challenge = URL_SAFE_NO_PAD.encode(digest);
    if computed_challenge != rec.code_challenge {
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "pkce_failed" }))).into_response();
    }
    if let Some(over) = st.next_id_token_override.lock().unwrap().take() {
        return (
            StatusCode::OK,
            Json(json!({ "token_type": "Bearer", "access_token": "idp_at", "id_token": over })),
        )
            .into_response();
    }
    let now_secs = epoch_now_ms() / 1000;
    let mut claims = json!({
        "iss": st.issuer,
        "sub": "sub-alice-1",
        "aud": "impromptu-client",
        "exp": now_secs + 300,
        "iat": now_secs,
        "email": rec.email,
        "email_verified": true,
        "preferred_username": rec.preferred_username,
        "groups": rec.groups,
    });
    if let Some(nonce) = rec.nonce {
        claims["nonce"] = Value::String(nonce);
    }
    let id_token = sign_es256_jwt(&st.signing_key, &st.kid, &claims);
    (
        StatusCode::OK,
        Json(json!({
            "token_type": "Bearer",
            "access_token": "idp_at",
            "id_token": id_token,
        })),
    )
        .into_response()
}

async fn spawn_mock_idp() -> (String, MockIdpState) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let issuer = format!("http://{addr}");
    let sk = SecretKey::from_slice(&[0x42u8; 32]).unwrap();
    let st = MockIdpState {
        issuer: issuer.clone(),
        signing_key: SigningKey::from(sk),
        kid: "k1".to_string(),
        codes: Arc::new(Mutex::new(HashMap::new())),
        next_id_token_override: Arc::new(Mutex::new(None)),
    };
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(mock_idp_discovery))
        .route("/jwks", get(mock_idp_jwks))
        .route("/authorize", get(mock_idp_authorize))
        .route("/token", post(mock_idp_token))
        .with_state(st.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (issuer, st)
}

#[tokio::test]
async fn oidc_pkce_flow_rejects_csrf_bad_redirect_and_unsigned_tokens_and_supports_mobile_exchange() {
    let (issuer, idp) = spawn_mock_idp().await;
    let dir = tempfile::tempdir().unwrap();
    let dev_store = DeviceAuthStore::open(dir.path()).unwrap();
    let backend = MemoryBackend::new();
    let backend_ref = backend.clone();
    ensure_and_upsert_member(&backend, "human:alice", "admin", "active");

    let cfg = StoreHttpConfig {
        auth: AuthConfig {
            oidc: OidcAuthConfig {
                enabled: true,
                issuer_url: issuer.clone(),
                authorization_endpoint: String::new(),
                client_id: "impromptu-client".into(),
                client_secret: "secret-should-not-leak".into(),
                scopes: vec!["openid".into(), "email".into(), "profile".into()],
                allowed_domains: vec!["example.com".into()],
                allowed_groups: vec!["eng".into()],
                claim_handle: "preferred_username".into(),
                allowed_redirect_uris: vec![],
                allow_mobile_redirect: true,
                allow_insecure_http: true,
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let srv = StoreHttpServer::builder(Arc::new(backend))
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([7u8; 32], None))
        .device_auth(dev_store)
        .build()
        .expect("build server");
    let handle = srv.spawn(TcpListener::bind("127.0.0.1:0").await.unwrap()).unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();

    // 1. Hello exposes OIDC metadata & never leaks client_secret.
    let hello: Value = http
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let modes = hello["auth_modes"].as_array().unwrap();
    assert!(modes.iter().any(|v| v == "oidc"));
    assert_eq!(hello["oidc"]["issuer_url"], issuer);
    assert_eq!(hello["oidc"]["client_id"], "impromptu-client");
    assert_eq!(
        hello["oidc"]["mobile_redirect_uri"],
        DEFAULT_MOBILE_OIDC_REDIRECT_URI
    );
    assert!(!hello.to_string().contains("secret-should-not-leak"));

    // 2. Disallowed redirect_uri rejected with 400.
    let bad_redir = http
        .get(format!(
            "{base}/api/auth/oidc/start?redirect_uri=https://evil.example.com/cb"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_redir.status(), StatusCode::BAD_REQUEST);

    // 3. Web /start sets HttpOnly CSRF state cookie & redirects with PKCE S256 + nonce.
    let start_resp = http
        .get(format!("{base}/api/auth/oidc/start"))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::FOUND);
    let state_cookie = start_resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_oidc_state="))
        .expect("imp_oidc_state cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let authz_loc = start_resp
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(authz_loc.contains("code_challenge_method=S256"));
    assert!(authz_loc.contains("nonce="));

    // Call mock IdP /authorize to get code + state.
    let idp_resp = http.get(&authz_loc).send().await.unwrap();
    assert_eq!(idp_resp.status(), StatusCode::FOUND);
    let cb_loc = idp_resp
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 4. Login CSRF: missing state cookie -> 403 Forbidden.
    let csrf_miss = http.get(&cb_loc).send().await.unwrap();
    assert_eq!(csrf_miss.status(), StatusCode::FORBIDDEN);

    // Mismatched state cookie -> 403 Forbidden.
    let csrf_wrong = http
        .get(&cb_loc)
        .header(reqwest::header::COOKIE, "imp_oidc_state=wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(csrf_wrong.status(), StatusCode::FORBIDDEN);

    // Replay start/authorize with valid cookie -> 200 + Set-Cookie: imp_ui_session.
    let start2 = http
        .get(format!("{base}/api/auth/oidc/start"))
        .send()
        .await
        .unwrap();
    let state_cookie2 = start2
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_oidc_state="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let authz2 = start2
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cb2 = http
        .get(&authz2)
        .send()
        .await
        .unwrap()
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cb_ok = http
        .get(&cb2)
        .header(reqwest::header::COOKIE, &state_cookie2)
        .send()
        .await
        .unwrap();
    assert_eq!(cb_ok.status(), StatusCode::OK);
    let sess_cookie = cb_ok
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_ui_session=") && !s.contains("Max-Age=0"))
        .expect("imp_ui_session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let cb_body: Value = cb_ok.json().await.unwrap();
    assert_eq!(cb_body["principal"], "human:alice");
    assert_eq!(cb_body["scope"], "peer"); // admin clamped from owner -> peer!

    let status_resp = http
        .get(format!("{base}/api/auth/status"))
        .header(reqwest::header::COOKIE, &sess_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_json: Value = status_resp.json().await.unwrap();
    assert_eq!(status_json["principal"], "human:alice");
    assert_eq!(status_json["scope"], "peer");

    // 5. Reject unsigned `alg: none` id_token on /exchange.
    let verifier = "v".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let none_code = "code_alg_none".to_string();
    idp.codes.lock().unwrap().insert(
        none_code.clone(),
        MockAuthCode {
            redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
            code_challenge: challenge.clone(),
            nonce: None,
            email: "alice@example.com".into(),
            preferred_username: "alice".into(),
            groups: vec!["eng".into()],
        },
    );
    let hdr_none = URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\",\"typ\":\"JWT\"}");
    let cl_none = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "iss": issuer,
            "aud": "impromptu-client",
            "exp": (epoch_now_ms() / 1000) + 300,
            "email": "alice@example.com",
            "preferred_username": "alice",
            "groups": ["eng"],
        }))
        .unwrap(),
    );
    *idp.next_id_token_override.lock().unwrap() = Some(format!("{hdr_none}.{cl_none}.sig"));
    let bad_alg_resp = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": none_code,
            "code_verifier": verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_alg_resp.status(), StatusCode::UNAUTHORIZED);

    // 5b. Reject id_token omitting email_verified when allowed_domains is non-empty (fail-closed).
    let unverified_code = "code_unverified_email".to_string();
    idp.codes.lock().unwrap().insert(
        unverified_code.clone(),
        MockAuthCode {
            redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
            code_challenge: challenge.clone(),
            nonce: None,
            email: "alice@example.com".into(),
            preferred_username: "alice".into(),
            groups: vec!["eng".into()],
        },
    );
    let unverified_jwt = sign_es256_jwt(
        &idp.signing_key,
        &idp.kid,
        &json!({
            "iss": issuer,
            "sub": "sub-alice-1",
            "aud": "impromptu-client",
            "exp": (epoch_now_ms() / 1000) + 300,
            "email": "alice@example.com",
            "preferred_username": "alice",
            "groups": ["eng"],
        }),
    );
    *idp.next_id_token_override.lock().unwrap() = Some(unverified_jwt);
    let unverified_resp = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": unverified_code,
            "code_verifier": verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unverified_resp.status(), StatusCode::FORBIDDEN);

    // 6. Valid mobile PKCE /exchange -> DeviceAuthStore TokenPairOutput.
    let mob_code = "code_mobile_ok".to_string();
    idp.codes.lock().unwrap().insert(
        mob_code.clone(),
        MockAuthCode {
            redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
            code_challenge: challenge.clone(),
            nonce: None,
            email: "alice@example.com".into(),
            preferred_username: "alice".into(),
            groups: vec!["eng".into()],
        },
    );
    let ex_ok = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": mob_code,
            "code_verifier": verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
            "device_label": "iPhone",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex_ok.status(), StatusCode::OK);
    let pair: Value = ex_ok.json().await.unwrap();
    let access_tok = pair["access_token"].as_str().unwrap();
    assert_eq!(pair["principal"], "human:alice");

    let mob_status = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(access_tok)
        .send()
        .await
        .unwrap();
    assert_eq!(mob_status.status(), StatusCode::OK);
    let mob_json: Value = mob_status.json().await.unwrap();
    assert_eq!(mob_json["principal"], "human:alice");
    assert_eq!(mob_json["scope"], "peer");

    // 7. Server-driven mobile flow (RFC 8252 custom-scheme PKCE): /start?redirect_uri=impromptu://auth/callback
    //    must require client S256 PKCE code_challenge and bind the handoff code to code_verifier.
    let missing_pkce = http
        .get(format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_pkce.status(), StatusCode::BAD_REQUEST);

    let mob_verifier = "m".repeat(48);
    let mob_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(mob_verifier.as_bytes()));

    let start_mob_bad = http
        .get(format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={mob_challenge}&code_challenge_method=S256"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(start_mob_bad.status(), StatusCode::FOUND);
    let mob_cookie_bad = start_mob_bad
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_oidc_state="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let mob_authz_bad = start_mob_bad
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mob_cb_bad = http
        .get(&mob_authz_bad)
        .send()
        .await
        .unwrap()
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mob_handoff_bad = http
        .get(&mob_cb_bad)
        .header(reqwest::header::COOKIE, &mob_cookie_bad)
        .send()
        .await
        .unwrap();
    assert_eq!(mob_handoff_bad.status(), StatusCode::FOUND);
    let deep_link_bad = mob_handoff_bad
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let handoff_code_bad = deep_link_bad
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    // Tampered code_verifier rejected (401) and burns single-use handoff code.
    let ex_tampered = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": handoff_code_bad,
            "code_verifier": "x".repeat(48),
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex_tampered.status(), StatusCode::UNAUTHORIZED);

    // Fresh flow with matching code_verifier succeeds.
    let start_mob = http
        .get(format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={mob_challenge}&code_challenge_method=S256"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(start_mob.status(), StatusCode::FOUND);
    let mob_cookie = start_mob
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_oidc_state="))
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let mob_authz = start_mob
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mob_cb = http
        .get(&mob_authz)
        .send()
        .await
        .unwrap()
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let mob_handoff = http
        .get(&mob_cb)
        .header(reqwest::header::COOKIE, &mob_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(mob_handoff.status(), StatusCode::FOUND);
    let deep_link = mob_handoff
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(deep_link.starts_with("impromptu://auth/callback?code="));
    let handoff_code = deep_link
        .split("code=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();
    let ex2 = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": handoff_code,
            "code_verifier": mob_verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
            "device_label": "iPad",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex2.status(), StatusCode::OK);

    // 8. OIDC session preserves is_external_sso + DeviceScope::Full across store_members promotion/removal.
    ensure_and_upsert_member(&backend_ref, "human:carol", "owner", "active");
    ensure_and_upsert_member(&backend_ref, "human:alice", "owner", "active");
    let promoted: Value = http
        .get(format!("{base}/api/auth/status"))
        .header(reqwest::header::COOKIE, &sess_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(promoted["scope"], "owner");

    backend_ref
        .commit(
            &[],
            &[CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text("human:alice".into()),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();
    let removed_resp = http
        .get(format!("{base}/api/auth/status"))
        .header(reqwest::header::COOKIE, &sess_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(removed_resp.status(), StatusCode::FORBIDDEN);

    let _ = state_cookie;
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn store_members_clamps_roles_invalidates_etags_and_closes_revoked_sse_streams() {
    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:carol", "owner", "active");
    ensure_and_upsert_member(&backend, "human:alice", "admin", "active");
    ensure_and_upsert_member(&backend, "human:bob", "guest", "active");
    ensure_and_upsert_member(&backend, "human:mallory", "member", "revoked");

    let auth = Arc::new(DigestTokenAuthBackend::new("inst-members"));
    auth.insert(
        "tok-carol",
        TokenGrant::bearer(Principal::parse("human:carol").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-alice",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-bob",
        TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-mallory",
        TokenGrant::bearer(Principal::parse("human:mallory").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-eve",
        TokenGrant::bearer(Principal::parse("human:eve").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-owner-legacy",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "tok-alice-agent",
        TokenGrant::bearer(
            Principal::parse("agent:alice--coder").unwrap(),
            AuthScope::Owner,
        ),
    )
    .unwrap();

    let cfg = StoreHttpConfig {
        sse_revocation_poll_ms: 50,
        ..Default::default()
    };

    let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([9u8; 32], None))
        .auth_backend(auth)
        .build()
        .unwrap();
    let handle = srv
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();

    // Carol (owner) -> Owner; Alice (admin) -> Peer (clamped!); Bob (guest) -> ReadOnly (clamped!).
    let s_carol: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-carol")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s_carol["scope"], "owner");
    assert_eq!(s_carol["read_only"], false);

    let s_alice: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s_alice["scope"], "peer");
    assert_eq!(s_alice["read_only"], false);

    let s_bob: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s_bob["scope"], "read_only");
    assert_eq!(s_bob["read_only"], true);

    // Bob (guest -> ReadOnly) cannot commit; Carol (owner) can export; Alice (admin -> Peer) cannot export.
    let bob_commit = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("tok-bob")
        .json(&json!({
            "preconditions": [],
            "ops": [CommitOp::PutNode {
                id: Some("n1".into()),
                tags: vec!["t".into()],
                owner: "human:bob".into(),
                body: json!({}),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_commit.status(), StatusCode::FORBIDDEN);

    let alice_export = http
        .post(format!("{base}/api/v1/admin/export"))
        .bearer_auth("tok-alice")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_export.status(), StatusCode::FORBIDDEN);

    // Revoked and legacy human:owner are rejected with 403; unlisted static Bearer (tok-eve) is clamped to ReadOnly (Guest).
    for tok in ["tok-mallory", "tok-owner-legacy"] {
        let r = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN, "expected 403 for {tok}");
    }
    let s_eve: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-eve")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s_eve["scope"], "read_only");
    assert_eq!(s_eve["read_only"], true);

    // Owned agent inherits owner membership (`agent:alice--coder` -> Peer).
    let s_agent: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-alice-agent")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s_agent["scope"], "peer");

    // ETag invalidation on role change (admin -> guest): If-None-Match with old ETag returns 200!
    let read_req = ReadRequest::Read {
        read: StoreRead::Node {
            id: "store:meta".into(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let r1 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("tok-alice")
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let etag1 = r1
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Open SSE stream for Alice while she is active.
    let mut sse_resp = http
        .get(format!("{base}/api/v1/events"))
        .bearer_auth("tok-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let first_chunk = tokio::time::timeout(Duration::from_secs(2), sse_resp.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&first_chunk).contains("event: hello"));

    // Demote Alice admin -> guest: ETag invalidates immediately & SSE closes within revocation poll!
    ensure_and_upsert_member(&backend, "human:alice", "guest", "active");

    let r2 = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth("tok-alice")
        .header(reqwest::header::IF_NONE_MATCH, &etag1)
        .json(&read_req)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_ne!(
        r2.headers().get(reqwest::header::ETAG).unwrap().to_str().unwrap(),
        etag1
    );

    let sse_end = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = sse_resp.chunk().await {}
    })
    .await;
    assert!(sse_end.is_ok(), "SSE stream did not close after role downgrade");

    // Also verify agent:alice--coder is rejected when Alice is revoked.
    ensure_and_upsert_member(&backend, "human:alice", "guest", "revoked");
    let agent_revoked = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-alice-agent")
        .send()
        .await
        .unwrap();
    assert_eq!(agent_revoked.status(), StatusCode::FORBIDDEN);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn proxy_auth_and_x_impromptu_principal_lockdown_in_multi_user() {
    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:alice", "member", "active");
    ensure_and_upsert_member(&backend, "human:carol", "owner", "active");

    let auth = Arc::new(DigestTokenAuthBackend::new("inst-proxy"));
    auth.insert(
        "tok-alice",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
    )
    .unwrap();

    // 1. Trusted proxy configured with x-auth-request-email + allowed_domains.
    let cfg = StoreHttpConfig {
        trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
        auth: AuthConfig {
            proxy: ProxyAuthConfig {
                enabled: true,
                header: "x-auth-request-email".into(),
                allowed_domains: vec!["example.com".into()],
                default_scope: DeviceScope::Full,
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([3u8; 32], None))
        .auth_backend(auth.clone())
        .build()
        .unwrap();
    let handle = srv
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();

    let ok_proxy: Value = http
        .get(format!("{base}/api/auth/status"))
        .header("x-auth-request-email", "alice@example.com")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ok_proxy["principal"], "human:alice");
    assert_eq!(ok_proxy["scope"], "peer");

    // Wrong email domain rejected (403).
    let bad_dom = http
        .get(format!("{base}/api/auth/status"))
        .header("x-auth-request-email", "alice@evil.com")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_dom.status(), StatusCode::FORBIDDEN);

    // Valid domain but NOT in store_members -> external SSO rejected with 403.
    let unlisted_sso = http
        .get(format!("{base}/api/auth/status"))
        .header("x-auth-request-email", "eve@example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(unlisted_sso.status(), StatusCode::FORBIDDEN);

    // Raw x-impromptu-principal WITHOUT Bearer/Cookie is NEVER trusted when proxy.header != x-impromptu-principal.
    let raw_hdr = http
        .get(format!("{base}/api/auth/status"))
        .header(PRINCIPAL_HEADER, "human:carol")
        .send()
        .await
        .unwrap();
    assert_eq!(raw_hdr.status(), StatusCode::UNAUTHORIZED);

    // Spoofed x-impromptu-principal alongside Bearer token is rejected (403).
    let spoof_hdr = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth("tok-alice")
        .header(PRINCIPAL_HEADER, "human:carol")
        .send()
        .await
        .unwrap();
    assert_eq!(spoof_hdr.status(), StatusCode::FORBIDDEN);
    handle.shutdown().await.unwrap();

    // 2. Even if proxy.header = x-impromptu-principal, untrusted peer CIDR (127.0.0.1 not in 10.0.0.0/8) -> 401.
    let cfg_untrusted = StoreHttpConfig {
        trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()],
        auth: AuthConfig {
            proxy: ProxyAuthConfig {
                enabled: true,
                header: PRINCIPAL_HEADER.into(),
                allowed_domains: vec![],
                default_scope: DeviceScope::Full,
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let srv2 = StoreHttpServer::builder(Arc::new(backend))
        .config(cfg_untrusted)
        .server_auth(StoreServerAuth::with_secret([4u8; 32], None))
        .build()
        .unwrap();
    let h2 = srv2
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let untrusted_resp = no_redirect_client()
        .get(format!("{}/api/auth/status", h2.base_url()))
        .header(PRINCIPAL_HEADER, "human:carol")
        .send()
        .await
        .unwrap();
    assert_eq!(untrusted_resp.status(), StatusCode::UNAUTHORIZED);
    h2.shutdown().await.unwrap();
}

async fn send_raw_unix_http(sock: &std::path::Path, req_str: &str) -> (u16, String) {
    let mut stream = UnixStream::connect(sock).await.unwrap();
    stream.write_all(req_str.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let txt = String::from_utf8_lossy(&buf).to_string();
    let status = txt
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = txt.split_once("\r\n\r\n").map(|(_, b)| b.to_string()).unwrap_or_default();
    (status, body)
}

#[tokio::test]
async fn tailscale_unix_socket_peercred_and_whois_identity_auth() {
    let dir = tempfile::tempdir().unwrap();
    let uid = std::fs::metadata(dir.path()).unwrap().uid();
    let tailscaled_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("serve.sock");

    // Mock tailscaled LocalAPI Unix socket.
    let ts_listener = UnixListener::bind(&tailscaled_sock).unwrap();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = ts_listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let payload = if req.contains("100.64.0.1") {
                    json!({ "Node": { "ID": 1, "Tags": [] }, "UserProfile": { "ID": 10, "LoginName": "alice@example.com" } })
                } else if req.contains("100.64.0.2") {
                    json!({ "Node": { "ID": 2, "Tags": [] }, "UserProfile": { "ID": 20, "LoginName": "bob@example.com" } })
                } else if req.contains("100.64.0.3") {
                    json!({ "Node": { "ID": 3, "Tags": ["tag:server"] }, "UserProfile": { "ID": 30, "LoginName": "tagged@example.com" } })
                } else {
                    json!({ "Node": { "ID": 4, "Tags": [] }, "UserProfile": { "ID": 40, "LoginName": "stranger@example.com" } })
                };
                let body = payload.to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = s.write_all(resp.as_bytes()).await;
            });
        }
    });

    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:alice", "member", "active");
    ensure_and_upsert_member(&backend, "human:bob", "member", "active");

    let cfg = StoreHttpConfig {
        auth: AuthConfig {
            tailscale: TailscaleIdentityConfig {
                identity_auth: true,
                serve_socket: serve_sock.display().to_string(),
                tailscaled_socket: tailscaled_sock.display().to_string(),
                expected_daemon_uid: Some(uid),
                allow_users: vec!["alice@example.com".into()],
                read_only_users: vec!["bob@example.com".into()],
                ..Default::default()
            },
            ..Default::default()
        },
        ..Default::default()
    };

    let srv = StoreHttpServer::builder(Arc::new(backend))
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([5u8; 32], None))
        .build()
        .unwrap();
    let listener = TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap();
    let handle = srv.spawn_tailscale_unix(listener).unwrap();

    // 1. Valid whois + matching Tailscale-User-Login -> Peer.
    let (st, body) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 200, "body={body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["principal"], "human:alice");
    assert_eq!(v["scope"], "peer");

    // 2. read_only_users -> ReadOnly.
    let (st, body) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.2\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 200, "body={body}");
    let v: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["principal"], "human:bob");
    assert_eq!(v["scope"], "read_only");
    assert_eq!(v["read_only"], true);

    // 3. Spoofed Tailscale-User-Login mismatch -> 403.
    let (st, _) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: carol@example.com\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 403);

    // 4. Tagged node -> 403.
    let (st, _) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.3\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 403);

    // 5. Unlisted user -> 403.
    let (st, _) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.4\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 403);

    // 6. Tailscale Funnel request -> 403.
    let (st, _) = send_raw_unix_http(
        &serve_sock,
        "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-Funnel-Request: true\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(st, 403);

    handle.shutdown().await.unwrap();
}

const REVOCATION_TAGS: [&str; 4] = ["disabled", "status:suspended", "role:revoked", "rbac:denied"];

#[derive(Clone)]
enum NodeFault {
    Err(&'static str),
    Unexpected,
    Tombstone(impromptu_store::Node),
}

struct NodeFaultBackend {
    inner: MemoryBackend,
    faults: Mutex<HashMap<String, NodeFault>>,
}

impl NodeFaultBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryBackend::new(),
            faults: Mutex::new(HashMap::new()),
        })
    }

    fn set_fault(&self, id: &str, fault: NodeFault) {
        self.faults.lock().unwrap().insert(id.to_string(), fault);
    }

    fn clear_faults(&self) {
        self.faults.lock().unwrap().clear();
    }
}

impl StoreBackend for NodeFaultBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[impromptu_store::Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit(preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[impromptu_store::Precondition],
        ops: &[CommitOp],
        meta: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit_with_meta(caller, preconditions, ops, meta)
    }

    fn read(&self, req: StoreRead) -> Result<impromptu_store::StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            if let Some(fault) = self.faults.lock().unwrap().get(id).cloned() {
                return match fault {
                    NodeFault::Err(msg) => Err(msg.to_string()),
                    NodeFault::Unexpected => Ok(impromptu_store::StoreReadResult::Nodes(Vec::new())),
                    NodeFault::Tombstone(node) => {
                        Ok(impromptu_store::StoreReadResult::Node(Some(node)))
                    }
                };
            }
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<impromptu_store::StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
}

fn put_node(backend: &MemoryBackend, id: &str, tags: &[&str], body: Value) {
    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: "store".into(),
                body,
            }],
        )
        .expect("put node");
}

fn delete_node(backend: &MemoryBackend, id: &str) {
    backend
        .commit(
            &[],
            &[CommitOp::DeleteNode {
                id: id.into(),
                actor: "store".into(),
            }],
        )
        .expect("delete node");
}

fn tombstone_node(id: &str, tags: &[&str], body: Value) -> impromptu_store::Node {
    impromptu_store::Node {
        id: id.into(),
        tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: "store".into(),
        body,
        version: 2,
        updated_at: 1_700_000_000_000,
        deleted: true,
    }
}

async fn assert_sanitized_500(resp: reqwest::Response, secret: &str, ctx: &str) {
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR, "{ctx}");
    let text = resp.text().await.unwrap();
    assert!(!text.contains(secret), "{ctx}: leaked error: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(body["error"], "internal server error", "{ctx}");
}

async fn open_sse(http: &Client, base: &str, tok: &str) -> reqwest::Response {
    let mut resp = http
        .get(format!("{base}/api/v1/events"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "open SSE for {tok}");
    let first = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&first).contains("event: hello"));
    resp
}

async fn assert_sse_closes(mut resp: reqwest::Response, ctx: String) {
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = resp.chunk().await {}
    })
    .await;
    assert!(closed.is_ok(), "SSE stream stayed open: {ctx}");
}

fn make_matrix_auth(instance_id: &str) -> Arc<DigestTokenAuthBackend> {
    let auth = Arc::new(DigestTokenAuthBackend::new(instance_id));
    for (tok, principal, scope) in [
        ("tok-owner", "human:owner", AuthScope::Owner),
        ("tok-alice", "human:alice", AuthScope::Owner),
        ("tok-eve", "human:eve", AuthScope::Owner),
        ("tok-team", "agent:team", AuthScope::Owner),
        ("tok-alice-w1", "agent:alice--w1", AuthScope::Owner),
        ("tok-eve-w1", "agent:eve--w1", AuthScope::Owner),
    ] {
        auth.insert(tok, TokenGrant::bearer(Principal::parse(principal).unwrap(), scope))
            .unwrap();
    }
    auth
}

#[tokio::test]
async fn store_meta_tenancy_shapes_and_single_user_parity() {
    let fb = NodeFaultBackend::new();
    let srv = StoreHttpServer::builder(Arc::clone(&fb) as Arc<dyn StoreBackend>)
        .server_auth(StoreServerAuth::with_secret([0x11u8; 32], None))
        .auth_backend(make_matrix_auth("inst-tenancy"))
        .build()
        .unwrap();
    let handle = srv
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();
    let status = |tok: &str| http.get(format!("{base}/api/auth/status")).bearer_auth(tok).send();

    // Check both absent store_members and an ensured-empty store_members table.
    for ensure_empty in [false, true] {
        if ensure_empty {
            fb.inner.ensure_table_spec(&store_members_table()).unwrap();
        }

        // SingleUser shapes (absent, personal, single_user, deleted store:meta tombstone).
        put_node(&fb.inner, "human:alice", &["actor", "human", "rbac:denied"], json!({}));
        let su_cases: [(&str, Option<Value>, bool); 6] = [
            ("absent", None, false),
            ("personal", Some(json!({ "profile": "personal" })), false),
            ("tenancy-single", Some(json!({ "tenancy": "single_user" })), false),
            ("tenancy-mode-single", Some(json!({ "tenancy": { "mode": "single_user" } })), false),
            ("multi-user-false", Some(json!({ "multi_user": false })), false),
            ("deleted-tombstone", None, true),
        ];
        for (label, body, as_tombstone) in su_cases {
            fb.clear_faults();
            delete_node(&fb.inner, "store:meta");
            if let Some(b) = body {
                put_node(&fb.inner, "store:meta", &[], b);
            }
            if as_tombstone {
                fb.set_fault(
                    "store:meta",
                    NodeFault::Tombstone(tombstone_node(
                        "store:meta",
                        &["mode:multi-user"],
                        json!({
                            "tenancy": "multi_user",
                            "profile": "SHARED",
                            "multi_user": true,
                        }),
                    )),
                );
            }
            for tok in ["tok-owner", "tok-team", "tok-alice"] {
                let r = status(tok).await.unwrap();
                assert_eq!(r.status(), StatusCode::OK, "SU {label} empty={ensure_empty} {tok}");
                let v: Value = r.json().await.unwrap();
                assert_eq!(v["scope"], "owner", "SU {label} empty={ensure_empty} {tok}");
            }
        }
        fb.clear_faults();
        delete_node(&fb.inner, "human:alice");

        // MultiUser store:meta shapes activate MultiUser with server_multi_user = false.
        let mu_cases: [(&str, &[&str], Value); 5] = [
            ("tenancy-str", &[], json!({ "tenancy": "multi_user" })),
            ("tenancy-mode", &[], json!({ "tenancy": { "mode": "multi_user" } })),
            ("profile-upper", &[], json!({ "profile": "SHARED" })),
            ("mode-tag", &["mode:multi-user"], json!({})),
            ("multi-user-bool", &[], json!({ "multi_user": true })),
        ];
        for (label, tags, body) in mu_cases {
            put_node(&fb.inner, "store:meta", tags, body);
            assert_eq!(
                status("tok-owner").await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "MU {label} empty={ensure_empty} human:owner"
            );
            for agent_tok in ["tok-team", "tok-alice-w1"] {
                let r = status(agent_tok).await.unwrap();
                assert_eq!(r.status(), StatusCode::OK, "MU {label} {agent_tok}");
                let v: Value = r.json().await.unwrap();
                assert_eq!(v["scope"], "peer", "MU {label} {agent_tok}");
            }
            let alice_ok: Value = status("tok-alice").await.unwrap().json().await.unwrap();
            assert_eq!(alice_ok["scope"], "owner", "MU {label} alice");

            put_node(&fb.inner, "human:alice", &["rbac:denied"], json!({}));
            put_node(&fb.inner, "agent:team", &["disabled"], json!({}));
            for tok in ["tok-alice", "tok-alice-w1", "tok-team"] {
                assert_eq!(
                    status(tok).await.unwrap().status(),
                    StatusCode::FORBIDDEN,
                    "MU {label} empty={ensure_empty} revoked {tok}"
                );
            }
            delete_node(&fb.inner, "human:alice");
            delete_node(&fb.inner, "agent:team");
        }
    }

    // Scoped ro token stays read_only on an unseeded MultiUser store.
    put_node(&fb.inner, "store:meta", &[], json!({ "tenancy": "multi_user" }));
    let minted = http
        .post(format!("{base}/api/v1/tokens"))
        .bearer_auth("tok-alice")
        .json(&json!({ "principal": "human:alice", "mode": "ro" }))
        .send()
        .await
        .unwrap();
    assert_eq!(minted.status(), StatusCode::OK);
    let minted_json: Value = minted.json().await.unwrap();
    let ro_tok = minted_json["access_token"].as_str().unwrap();
    let ro_status: Value = status(ro_tok).await.unwrap().json().await.unwrap();
    assert_eq!(ro_status["scope"], "read_only");
    assert_eq!(ro_status["read_only"], true);
    let ro_commit = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(ro_tok)
        .json(&json!({ "preconditions": [], "ops": [] }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_commit.status(), StatusCode::FORBIDDEN);

    // store:meta read errors and unexpected variants return sanitized 500.
    for (label, fault) in [
        ("err", NodeFault::Err("SECRET_META_ERR")),
        ("unexpected", NodeFault::Unexpected),
    ] {
        fb.set_fault("store:meta", fault);
        assert_sanitized_500(
            status("tok-alice").await.unwrap(),
            "SECRET_META_ERR",
            &format!("store:meta {label}"),
        )
        .await;
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn multi_user_four_tag_node_revocation_tombstones_and_fail_closed_500() {
    for populated in [false, true] {
        let fb = NodeFaultBackend::new();
        if populated {
            ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");
        } else {
            put_node(&fb.inner, "store:meta", &[], json!({ "tenancy": "multi_user" }));
        }
        let cfg = StoreHttpConfig {
            sse_revocation_poll_ms: 50,
            ..Default::default()
        };
        let srv = StoreHttpServer::builder(Arc::clone(&fb) as Arc<dyn StoreBackend>)
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x22u8; 32], None))
            .auth_backend(make_matrix_auth("inst-rev"))
            .build()
            .unwrap();
        let handle = srv
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let base = handle.base_url();
        let http = no_redirect_client();
        let status = |tok: &str| http.get(format!("{base}/api/auth/status")).bearer_auth(tok).send();

        if populated {
            let eve: Value = status("tok-eve").await.unwrap().json().await.unwrap();
            assert_eq!(eve["scope"], "read_only");
        }

        // All 4 revocation tags across human, owned-agent controller, owned agent,
        // unprefixed team agent, and unlisted static Bearer (HTTP + live SSE).
        for tag in REVOCATION_TAGS {
            let sse_alice = open_sse(&http, &base, "tok-alice").await;
            let sse_w1_ctrl = open_sse(&http, &base, "tok-alice-w1").await;
            let sse_team = open_sse(&http, &base, "tok-team").await;
            let sse_eve = open_sse(&http, &base, "tok-eve").await;

            put_node(&fb.inner, "human:alice", &[tag], json!({}));
            assert_eq!(status("tok-alice").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} alice {tag}");
            assert_eq!(status("tok-alice-w1").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} ctrl {tag}");
            assert_eq!(status("tok-team").await.unwrap().status(), StatusCode::OK, "pop={populated} team unaffected {tag}");

            put_node(&fb.inner, "agent:team", &[tag], json!({}));
            assert_eq!(status("tok-team").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} team {tag}");

            put_node(&fb.inner, "human:eve", &[tag], json!({}));
            assert_eq!(status("tok-eve").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} eve {tag}");
            assert_eq!(status("tok-eve-w1").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} eve-w1 {tag}");

            tokio::join!(
                assert_sse_closes(sse_alice, format!("pop={populated} alice {tag}")),
                assert_sse_closes(sse_w1_ctrl, format!("pop={populated} ctrl {tag}")),
                assert_sse_closes(sse_team, format!("pop={populated} team {tag}")),
                assert_sse_closes(sse_eve, format!("pop={populated} eve {tag}")),
            );

            delete_node(&fb.inner, "human:alice");
            delete_node(&fb.inner, "agent:team");
            delete_node(&fb.inner, "human:eve");

            let sse_w1 = open_sse(&http, &base, "tok-alice-w1").await;
            put_node(&fb.inner, "agent:alice--w1", &[tag], json!({}));
            assert_eq!(status("tok-alice-w1").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} w1 {tag}");
            assert_eq!(status("tok-alice").await.unwrap().status(), StatusCode::OK, "pop={populated} alice unaffected {tag}");
            assert_sse_closes(sse_w1, format!("pop={populated} w1 {tag}")).await;
            delete_node(&fb.inner, "agent:alice--w1");
        }

        // Deleted agent:* tombstones fail 403; deleted human:* tombstones are treated as absent.
        let sse_team = open_sse(&http, &base, "tok-team").await;
        let sse_w1 = open_sse(&http, &base, "tok-alice-w1").await;
        fb.set_fault("agent:team", NodeFault::Tombstone(tombstone_node("agent:team", &[], json!({}))));
        fb.set_fault(
            "agent:alice--w1",
            NodeFault::Tombstone(tombstone_node("agent:alice--w1", &[], json!({}))),
        );
        assert_eq!(status("tok-team").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} team tomb");
        assert_eq!(status("tok-alice-w1").await.unwrap().status(), StatusCode::FORBIDDEN, "pop={populated} w1 tomb");
        tokio::join!(
            assert_sse_closes(sse_team, format!("pop={populated} team tomb")),
            assert_sse_closes(sse_w1, format!("pop={populated} w1 tomb")),
        );
        fb.clear_faults();

        let mut sse_alice_live = open_sse(&http, &base, "tok-alice").await;
        fb.set_fault(
            "human:alice",
            NodeFault::Tombstone(tombstone_node("human:alice", &REVOCATION_TAGS, json!({}))),
        );
        fb.set_fault(
            "human:eve",
            NodeFault::Tombstone(tombstone_node("human:eve", &["role:revoked"], json!({}))),
        );
        assert_eq!(status("tok-alice").await.unwrap().status(), StatusCode::OK, "pop={populated} alice tomb");
        assert_eq!(status("tok-alice-w1").await.unwrap().status(), StatusCode::OK, "pop={populated} w1 with alice tomb");
        let eve_resp = status("tok-eve").await.unwrap();
        assert_eq!(eve_resp.status(), StatusCode::OK, "pop={populated} eve tomb");
        if populated {
            let eve_v: Value = eve_resp.json().await.unwrap();
            assert_eq!(eve_v["scope"], "read_only");
        }
        let still_open =
            tokio::time::timeout(Duration::from_millis(180), sse_alice_live.chunk()).await;
        assert!(
            matches!(still_open, Err(_) | Ok(Ok(Some(_)))),
            "pop={populated}: deleted human tombstone unexpectedly closed or errored SSE: {still_open:?}"
        );
        drop(sse_alice_live);
        fb.clear_faults();

        // Backend Err and unexpected StoreReadResult return sanitized 500 and close live SSE.
        for (label, fault) in [
            ("err", NodeFault::Err("SECRET_BACKEND_DETAIL")),
            ("unexpected", NodeFault::Unexpected),
        ] {
            let sse_alice = open_sse(&http, &base, "tok-alice").await;
            let sse_w1_ctrl = open_sse(&http, &base, "tok-alice-w1").await;
            let sse_team = open_sse(&http, &base, "tok-team").await;
            let sse_eve = open_sse(&http, &base, "tok-eve").await;

            for target in ["human:alice", "agent:team", "human:eve"] {
                fb.set_fault(target, fault.clone());
            }
            for tok in ["tok-alice", "tok-alice-w1", "tok-team", "tok-eve"] {
                assert_sanitized_500(
                    status(tok).await.unwrap(),
                    "SECRET_BACKEND_DETAIL",
                    &format!("pop={populated} {label} {tok}"),
                )
                .await;
            }
            tokio::join!(
                assert_sse_closes(sse_alice, format!("pop={populated} {label} alice")),
                assert_sse_closes(sse_w1_ctrl, format!("pop={populated} {label} ctrl")),
                assert_sse_closes(sse_team, format!("pop={populated} {label} team")),
                assert_sse_closes(sse_eve, format!("pop={populated} {label} eve")),
            );
            fb.clear_faults();

            let sse_w1 = open_sse(&http, &base, "tok-alice-w1").await;
            fb.set_fault("agent:alice--w1", fault);
            assert_sanitized_500(
                status("tok-alice-w1").await.unwrap(),
                "SECRET_BACKEND_DETAIL",
                &format!("pop={populated} {label} w1"),
            )
            .await;
            assert_sse_closes(sse_w1, format!("pop={populated} {label} w1")).await;
            fb.clear_faults();
        }

        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn oidc_fallback_bearer_keeps_clamped_response_and_tracks_live_promotion_and_revocation() {
    let (issuer, idp) = spawn_mock_idp().await;
    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:alice", "admin", "active");
    let cfg = StoreHttpConfig {
        auth: AuthConfig {
            oidc: OidcAuthConfig {
                enabled: true,
                issuer_url: issuer,
                authorization_endpoint: String::new(),
                client_id: "impromptu-client".into(),
                client_secret: "secret-should-not-leak".into(),
                scopes: vec!["openid".into(), "email".into(), "profile".into()],
                allowed_domains: vec!["example.com".into()],
                allowed_groups: vec!["eng".into()],
                claim_handle: "preferred_username".into(),
                allowed_redirect_uris: vec![],
                allow_mobile_redirect: true,
                allow_insecure_http: true,
            },
            ..Default::default()
        },
        ..Default::default()
    };
    // No device_auth attached: exercises the OIDC fallback bearer grant path.
    let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([0x44u8; 32], None))
        .build()
        .unwrap();
    let handle = srv
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();

    let verifier = "w".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    idp.codes.lock().unwrap().insert(
        "fallback_code".into(),
        MockAuthCode {
            redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
            code_challenge: challenge,
            nonce: None,
            email: "alice@example.com".into(),
            preferred_username: "alice".into(),
            groups: vec!["eng".into()],
        },
    );
    let ex = http
        .post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": "fallback_code",
            "code_verifier": verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ex.status(), StatusCode::OK);
    let ex_body: Value = ex.json().await.unwrap();
    assert_eq!(ex_body["scope"], "peer");
    let tok = ex_body["access_token"].as_str().unwrap();

    let initial: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["scope"], "peer");

    ensure_and_upsert_member(&backend, "human:alice", "owner", "active");
    let promoted: Value = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(promoted["scope"], "owner");

    put_node(&backend, "human:alice", &["rbac:denied"], json!({}));
    let revoked = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::FORBIDDEN);

    handle.shutdown().await.unwrap();
}
