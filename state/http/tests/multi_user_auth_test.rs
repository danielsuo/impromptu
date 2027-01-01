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
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
use impromptu_store::{
    epoch_now_ms, CommitAuthResolver, CommitCallerAuth, CommitOp, CommitPrivilege,
    CommitProvenance, MemoryBackend, Node, ReadAuthContext, ReadAuthorizer, Store, StoreBackend,
    StoreFileAction, StoreFileResult, StoreRead, StoreReadFn, StoreServerAuth, POLICY_RBAC,
};
use impromptu_store_http::{
    parse_weak_etag, AuthConfig, AuthScope, CloudBootstrapInput, DeviceAuthStore, DeviceScope,
    DigestTokenAuthBackend, LeaseAcquireRequest, OidcAuthConfig, PairStartInput, Principal,
    ProxyAuthConfig, PushConfig, ReadProjectionOpts, ReadRequest, ScopeTokenResponse,
    StoreHttpConfig, StoreHttpHandle, StoreHttpServer, TailscaleIdentityConfig,
    TailscaleServeUnixListener, TokenGrant, TokenPairOutput, DEFAULT_MOBILE_OIDC_REDIRECT_URI,
    DEVICES_DB_FILENAME, HOST_DEVICE_COOKIE_NAME, HOST_SESSION_COOKIE_NAME, PRINCIPAL_HEADER,
    PUSH_DB_FILENAME, SCOPE_TOKEN_HEADER,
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

fn full_store_members_table() -> TableSpec {
    let nullable_text = |name: &str| ColSpec {
        name: name.into(),
        ty: ColType::Text,
        nullable: true,
    };
    TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            nullable_text("external_iss"),
            nullable_text("external_sub"),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            nullable_text("invited_by"),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn ensure_full_members_table(backend: &MemoryBackend) {
    backend.ensure_table_spec(&full_store_members_table()).unwrap();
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
    sub: Option<String>,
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
            sub: None,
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
    let sub = rec
        .sub
        .unwrap_or_else(|| format!("sub-{}-1", rec.preferred_username));
    let mut claims = json!({
        "iss": st.issuer,
        "sub": sub,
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
            sub: None,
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
            sub: None,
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
            sub: None,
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
    // First-login OIDC binding additively upgraded `store_members` to the full schema.
    upsert_full_member(&backend_ref, "human:carol", "owner", "active");
    upsert_full_member(&backend_ref, "human:alice", "owner", "active");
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

async fn send_raw_unix_http_full(
    sock: &std::path::Path,
    req_str: &str,
) -> (u16, String, String) {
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
    let (headers, body) = txt
        .split_once("\r\n\r\n")
        .map(|(h, b)| (h.to_string(), b.to_string()))
        .unwrap_or_else(|| (txt, String::new()));
    (status, headers, body)
}

async fn send_raw_unix_http(sock: &std::path::Path, req_str: &str) -> (u16, String) {
    let (status, _, body) = send_raw_unix_http_full(sock, req_str).await;
    (status, body)
}

fn spawn_mock_tailscaled(tailscaled_sock: &std::path::Path) {
    let ts_listener = UnixListener::bind(tailscaled_sock).unwrap();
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
}

#[tokio::test]
async fn tailscale_unix_socket_peercred_and_whois_identity_auth() {
    let dir = tempfile::tempdir().unwrap();
    let uid = std::fs::metadata(dir.path()).unwrap().uid();
    let tailscaled_sock = dir.path().join("tailscaled.sock");
    let serve_sock = dir.path().join("serve.sock");

    // Mock tailscaled LocalAPI Unix socket.
    spawn_mock_tailscaled(&tailscaled_sock);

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

type CommitHook = Box<dyn FnOnce(&MemoryBackend) + Send>;

struct NodeFaultBackend {
    inner: MemoryBackend,
    faults: Mutex<HashMap<String, NodeFault>>,
    file_actions: Mutex<Vec<(String, &'static str)>>,
    on_commit_put_node: Mutex<HashMap<String, CommitHook>>,
    on_read_node: Mutex<HashMap<String, CommitHook>>,
}

impl NodeFaultBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryBackend::new(),
            faults: Mutex::new(HashMap::new()),
            file_actions: Mutex::new(Vec::new()),
            on_commit_put_node: Mutex::new(HashMap::new()),
            on_read_node: Mutex::new(HashMap::new()),
        })
    }

    fn set_fault(&self, id: &str, fault: NodeFault) {
        self.faults.lock().unwrap().insert(id.to_string(), fault);
    }

    fn clear_faults(&self) {
        self.faults.lock().unwrap().clear();
    }

    fn clear_file_actions(&self) {
        self.file_actions.lock().unwrap().clear();
    }

    fn file_actions(&self) -> Vec<(String, &'static str)> {
        self.file_actions.lock().unwrap().clone()
    }

    fn on_next_put_node(&self, id: &str, hook: impl FnOnce(&MemoryBackend) + Send + 'static) {
        self.on_commit_put_node
            .lock()
            .unwrap()
            .insert(id.to_string(), Box::new(hook));
    }

    fn on_next_read_node(&self, id: &str, hook: impl FnOnce(&MemoryBackend) + Send + 'static) {
        self.on_read_node
            .lock()
            .unwrap()
            .insert(id.to_string(), Box::new(hook));
    }

    fn run_commit_hooks(&self, ops: &[CommitOp]) {
        for op in ops {
            if let CommitOp::PutNode { id: Some(id), .. } = op {
                let hook = self.on_commit_put_node.lock().unwrap().remove(id);
                if let Some(f) = hook {
                    f(&self.inner);
                }
            }
        }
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
        self.run_commit_hooks(ops);
        self.inner.commit(preconditions, ops)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[impromptu_store::Precondition],
        ops: &[CommitOp],
        meta: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.run_commit_hooks(ops);
        self.inner.commit_with_meta(caller, preconditions, ops, meta)
    }

    fn read(&self, req: StoreRead) -> Result<impromptu_store::StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            let hook = self.on_read_node.lock().unwrap().remove(id);
            if let Some(f) = hook {
                f(&self.inner);
            }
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

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let kind = match &action {
            StoreFileAction::Read => "read",
            StoreFileAction::Exists => "exists",
            StoreFileAction::Write { .. } => "write",
            StoreFileAction::Delete => "delete",
        };
        self.file_actions
            .lock()
            .unwrap()
            .push((path.to_string(), kind));
        self.inner.file_action(path, action)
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
            for (tok, want_scope) in [("tok-owner", "owner"), ("tok-team", "peer")] {
                let r = status(tok).await.unwrap();
                assert_eq!(r.status(), StatusCode::OK, "SU {label} empty={ensure_empty} {tok}");
                let v: Value = r.json().await.unwrap();
                assert_eq!(v["scope"], want_scope, "SU {label} empty={ensure_empty} {tok}");
            }
            // Principal-node revocation (`rbac:denied`) is enforced uniformly for all N.
            assert_eq!(
                status("tok-alice").await.unwrap().status(),
                StatusCode::FORBIDDEN,
                "SU {label} empty={ensure_empty} tok-alice revoked"
            );
        }
        fb.clear_faults();
        delete_node(&fb.inner, "human:alice");

        // MultiUser store:meta shapes activate MultiUser with server_multi_user = false.
        let mu_cases: [(&str, &[&str], Value); 6] = [
            ("tenancy-str", &[], json!({ "tenancy": "multi_user" })),
            ("tenancy-mode", &[], json!({ "tenancy": { "mode": "multi_user" } })),
            ("profile-upper", &[], json!({ "profile": "SHARED" })),
            ("mode-tag", &["mode:multi-user"], json!({})),
            ("mode-tag-upper", &["MODE:MULTI-USER"], json!({})),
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
            sub: None,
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

    upsert_full_member(&backend, "human:alice", "owner", "active");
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

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

fn seed_blob_file(backend: &MemoryBackend, data: &[u8]) -> String {
    let digest = sha256_hex(data);
    backend
        .file_action(
            &format!("blobs/{digest}"),
            StoreFileAction::Write {
                data: data.to_vec(),
                overwrite: false,
            },
        )
        .expect("seed blob file");
    digest
}

fn seed_blob_node(
    backend: &MemoryBackend,
    data: &[u8],
    mime: &str,
    tags: &[&str],
    write_file: bool,
) -> String {
    let digest = if write_file {
        seed_blob_file(backend, data)
    } else {
        sha256_hex(data)
    };
    put_node(
        backend,
        &format!("blob:{digest}"),
        tags,
        json!({
            "id": digest,
            "path": format!("blobs/{digest}"),
            "mime_type": mime,
            "filename": digest,
            "size_bytes": data.len(),
            "created_ms": 1_700_000_000_000_i64,
        }),
    );
    digest
}

fn blob_file_exists(backend: &MemoryBackend, digest: &str) -> bool {
    match backend
        .file_action(&format!("blobs/{digest}"), StoreFileAction::Exists)
        .expect("exists check")
    {
        StoreFileResult::Exists { exists } => exists,
        other => panic!("unexpected file_action result: {other:?}"),
    }
}

async fn assert_opaque_403(resp: reqwest::Response, head_only: bool, forbidden: &[&str], ctx: &str) {
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}");
    assert!(
        resp.headers().get(axum::http::header::ETAG).is_none(),
        "{ctx}: unexpected ETag header"
    );
    let text = resp.text().await.unwrap();
    if head_only {
        assert!(text.is_empty(), "{ctx}: HEAD body must be empty: {text}");
        return;
    }
    for needle in forbidden {
        assert!(!text.contains(needle), "{ctx}: leaked '{needle}' in {text}");
    }
    let body: Value = serde_json::from_str(&text).expect("403 json");
    assert_eq!(
        body,
        json!({
            "ok": false,
            "code": "E_PERMISSION_DENIED",
            "error": "permission denied",
        }),
        "{ctx}"
    );
}

fn make_bearer_auth(
    instance_id: &str,
    grants: &[(&str, &str, AuthScope)],
) -> Arc<DigestTokenAuthBackend> {
    let auth = Arc::new(DigestTokenAuthBackend::new(instance_id));
    for &(tok, principal, scope) in grants {
        auth.insert(
            tok,
            TokenGrant::bearer(Principal::parse(principal).unwrap(), scope),
        )
        .unwrap();
    }
    auth
}

async fn spawn_blob_server(
    store: Store,
    server_auth: StoreServerAuth,
    auth: Arc<DigestTokenAuthBackend>,
) -> impromptu_store_http::StoreHttpHandle {
    let srv = StoreHttpServer::from_store(store)
        .server_auth(server_auth)
        .auth_backend(auth)
        .build()
        .unwrap();
    srv.spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap()
}

fn static_mu_resolver(
    provenance: CommitProvenance,
    privilege: CommitPrivilege,
) -> CommitAuthResolver {
    CommitAuthResolver::new(move |_backend, _principal| {
        Ok(Some(CommitCallerAuth {
            multi_user: true,
            privilege,
            provenance: Some(provenance),
            initiating_principal: None,
        }))
    })
}

fn attach_hook_resolver(store: &Store, resolver: CommitAuthResolver) {
    store
        .mutate_hook_context(|ctx| {
            ctx.extensions.insert(resolver);
            Ok(())
        })
        .expect("attach hook resolver");
}

async fn assert_blob_writes_denied_without_io(
    http: &Client,
    base: &str,
    fb: &NodeFaultBackend,
    tok: &str,
    principal: &str,
    label: &str,
) {
    let new_bytes = format!("new-{label}-{tok}").into_bytes();
    let new_sha = sha256_hex(&new_bytes);
    let absent_bytes = format!("absent-{label}-{tok}").into_bytes();
    let absent_sha = seed_blob_node(&fb.inner, &absent_bytes, "text/plain", &["blob_ref"], false);
    let non_ref_bytes = format!("nonref-{label}-{tok}").into_bytes();
    let non_ref_sha = seed_blob_node(&fb.inner, &non_ref_bytes, "text/plain", &["note"], false);

    for (case, data, sha) in [
        ("new", &new_bytes, &new_sha),
        ("existing-absent-file", &absent_bytes, &absent_sha),
        ("existing-non-blob-ref", &non_ref_bytes, &non_ref_sha),
    ] {
        for (method, url) in [
            (reqwest::Method::POST, format!("{base}/api/v1/blobs")),
            (reqwest::Method::PUT, format!("{base}/api/v1/blobs/{sha}")),
        ] {
            fb.clear_file_actions();
            let resp = http
                .request(method.clone(), url)
                .bearer_auth(tok)
                .header(axum::http::header::CONTENT_TYPE, "text/plain")
                .body(data.clone())
                .send()
                .await
                .unwrap();
            let ctx = format!("{label} {principal} {method} {case}");
            assert_opaque_403(resp, false, &[principal, sha.as_str(), "blobs/"], &ctx).await;
            assert!(
                fb.file_actions().is_empty(),
                "{ctx}: unexpected file_action calls: {:?}",
                fb.file_actions()
            );
            assert!(
                !blob_file_exists(&fb.inner, sha),
                "{ctx}: blob file must not exist"
            );
        }
    }
}

#[tokio::test]
async fn multi_user_populated_roster_blob_reads_deny_restricted_without_oracle() {
    let http = no_redirect_client();
    for mode in ["none", "declarative-unseeded", "declarative-disabled"] {
        let fb = NodeFaultBackend::new();
        ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");
        ensure_and_upsert_member(&fb.inner, "human:bob", "member", "active");
        ensure_and_upsert_member(&fb.inner, "human:guest", "guest", "active");
        if mode == "declarative-disabled" {
            put_node(&fb.inner, POLICY_RBAC, &["policy"], json!({ "enabled": false }));
        }

        let pub_sha = seed_blob_node(&fb.inner, b"public text", "text/plain", &["blob_ref"], true);
        let pub_etag = format!("\"{pub_sha}\"");
        let oo_sha = seed_blob_node(
            &fb.inner,
            b"owner secret",
            "text/plain",
            &["blob_ref", "visibility:owner_only"],
            true,
        );
        let non_ref_sha = seed_blob_node(&fb.inner, b"not a ref", "text/plain", &["note"], true);
        let deleted_sha =
            seed_blob_node(&fb.inner, b"deleted text", "text/plain", &["blob_ref"], true);
        delete_node(&fb.inner, &format!("blob:{deleted_sha}"));
        let orphan_sha = seed_blob_file(&fb.inner, b"orphan bytes");
        let missing_sha = sha256_hex(b"missing bytes");

        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let mut server_auth = StoreServerAuth::with_secret([0x51u8; 32], None);
        if mode != "none" {
            let authz = store
                .declarative_policy_read_authorizer()
                .expect("declarative authorizer");
            server_auth = server_auth.with_read_authorizer(authz);
        }
        let auth = make_bearer_auth(
            "inst-blob-ec1",
            &[
                ("tok-alice", "human:alice", AuthScope::Owner),
                ("tok-bob", "human:bob", AuthScope::Peer),
                ("tok-alice-bot", "agent:alice--bot", AuthScope::Peer),
                ("tok-bob-bot", "agent:bob--bot", AuthScope::Peer),
                ("tok-team-bot", "agent:team-bot", AuthScope::Peer),
                ("tok-guest", "human:guest", AuthScope::Peer),
                ("tok-unlisted", "human:mallory", AuthScope::Peer),
                ("tok-guest-bot", "agent:guest--bot", AuthScope::Peer),
            ],
        );
        let handle = spawn_blob_server(store, server_auth, auth).await;
        let base = handle.base_url();

        let probes: [(&str, &str, &str, Option<&str>); 8] = [
            ("public", &pub_sha, "", None),
            ("public-thumb", &pub_sha, "?w=320", None),
            ("public-inm", &pub_sha, "", Some(pub_etag.as_str())),
            ("owner-only", &oo_sha, "", None),
            ("non-blob-ref", &non_ref_sha, "", None),
            ("deleted", &deleted_sha, "", None),
            ("orphan", &orphan_sha, "", None),
            ("missing", &missing_sha, "", None),
        ];

        for (tok, principal) in [
            ("tok-guest", "human:guest"),
            ("tok-unlisted", "human:mallory"),
            ("tok-guest-bot", "agent:guest--bot"),
        ] {
            for (case, sha, query, inm) in probes {
                for head_only in [false, true] {
                    let method = if head_only {
                        reqwest::Method::HEAD
                    } else {
                        reqwest::Method::GET
                    };
                    fb.clear_file_actions();
                    let mut req = http
                        .request(method.clone(), format!("{base}/api/v1/blobs/{sha}{query}"))
                        .bearer_auth(tok);
                    if let Some(tag) = inm {
                        req = req.header(axum::http::header::IF_NONE_MATCH, tag);
                    }
                    let resp = req.send().await.unwrap();
                    let ctx = format!("{mode} {principal} {method} {case}");
                    assert_opaque_403(resp, head_only, &[principal, sha, "blobs/"], &ctx).await;
                    assert!(
                        fb.file_actions().is_empty(),
                        "{ctx}: unexpected file_action calls: {:?}",
                        fb.file_actions()
                    );
                }
            }
        }

        for tok in [
            "tok-alice",
            "tok-bob",
            "tok-alice-bot",
            "tok-bob-bot",
            "tok-team-bot",
        ] {
            let get = http
                .get(format!("{base}/api/v1/blobs/{pub_sha}"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            assert_eq!(get.status(), StatusCode::OK, "{mode} {tok} GET public");
            assert_eq!(get.bytes().await.unwrap().as_ref(), b"public text");

            let head = http
                .head(format!("{base}/api/v1/blobs/{pub_sha}"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            assert_eq!(head.status(), StatusCode::OK, "{mode} {tok} HEAD public");

            let inm = http
                .get(format!("{base}/api/v1/blobs/{pub_sha}"))
                .bearer_auth(tok)
                .header(axum::http::header::IF_NONE_MATCH, &pub_etag)
                .send()
                .await
                .unwrap();
            assert_eq!(
                inm.status(),
                StatusCode::NOT_MODIFIED,
                "{mode} {tok} 304 public"
            );

            for (case, sha) in [
                ("missing", &missing_sha),
                ("orphan", &orphan_sha),
                ("non-blob-ref", &non_ref_sha),
                ("deleted", &deleted_sha),
            ] {
                let resp = http
                    .get(format!("{base}/api/v1/blobs/{sha}"))
                    .bearer_auth(tok)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "{mode} {tok} GET {case}"
                );
            }
        }

        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn multi_user_empty_roster_and_resolver_blob_writes_fail_closed() {
    let http = no_redirect_client();
    let grants = [
        ("tok-guest", "human:guest", AuthScope::Peer),
        ("tok-untagged", "human:untagged", AuthScope::Peer),
        ("tok-guest-bot", "agent:guest--bot", AuthScope::Peer),
        ("tok-member", "human:member", AuthScope::Peer),
    ];

    for (label, via_meta, via_flag) in [
        ("store-meta", true, false),
        ("with-multi-user", false, true),
    ] {
        let fb = NodeFaultBackend::new();
        if via_meta {
            put_node(&fb.inner, "store:meta", &[], json!({ "multi_user": true }));
        }
        put_node(&fb.inner, "human:guest", &["actor", "human", "role:guest"], json!({}));
        put_node(&fb.inner, "human:untagged", &["actor", "human"], json!({}));
        put_node(&fb.inner, "human:member", &["actor", "human", "role:member"], json!({}));

        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        let server_auth = StoreServerAuth::with_secret([0x52u8; 32], None).with_multi_user(via_flag);
        let handle = spawn_blob_server(store, server_auth, make_bearer_auth("inst-ec2", &grants)).await;
        let base = handle.base_url();

        for (tok, principal) in [
            ("tok-guest", "human:guest"),
            ("tok-untagged", "human:untagged"),
            ("tok-guest-bot", "agent:guest--bot"),
        ] {
            assert_blob_writes_denied_without_io(&http, &base, &fb, tok, principal, label).await;
        }

        let ok_bytes = b"member payload";
        let ok_sha = sha256_hex(ok_bytes);
        let post = http
            .post(format!("{base}/api/v1/blobs"))
            .bearer_auth("tok-member")
            .header(axum::http::header::CONTENT_TYPE, "text/plain")
            .body(ok_bytes.as_slice())
            .send()
            .await
            .unwrap();
        assert_eq!(post.status(), StatusCode::CREATED, "{label} member POST");
        assert!(blob_file_exists(&fb.inner, &ok_sha));
        let put = http
            .put(format!("{base}/api/v1/blobs/{ok_sha}"))
            .bearer_auth("tok-member")
            .header(axum::http::header::CONTENT_TYPE, "text/plain")
            .body(ok_bytes.as_slice())
            .send()
            .await
            .unwrap();
        assert_eq!(put.status(), StatusCode::OK, "{label} member idempotent PUT");

        handle.shutdown().await.unwrap();
    }

    // CommitAuthResolver UntrustedData via server_auth, hooks fallback, and precedence.
    type ResolverAuth = Option<(CommitProvenance, CommitPrivilege)>;
    let resolver_cases: [(&str, ResolverAuth, ResolverAuth, bool); 5] = [
        (
            "server-untrusted",
            Some((CommitProvenance::UntrustedData, CommitPrivilege::None)),
            None,
            false,
        ),
        (
            "hook-untrusted",
            None,
            Some((CommitProvenance::UntrustedData, CommitPrivilege::None)),
            false,
        ),
        (
            "server-untrusted-overrides-hook-member",
            Some((CommitProvenance::UntrustedData, CommitPrivilege::None)),
            Some((CommitProvenance::Request, CommitPrivilege::None)),
            false,
        ),
        (
            "server-member-overrides-hook-untrusted",
            Some((CommitProvenance::Request, CommitPrivilege::None)),
            Some((CommitProvenance::UntrustedData, CommitPrivilege::None)),
            true,
        ),
        (
            "hook-owner-allowed",
            None,
            Some((CommitProvenance::Directive, CommitPrivilege::Owner)),
            true,
        ),
    ];
    for (label, server_res, hook_res, expect_allow) in resolver_cases {
        let fb = NodeFaultBackend::new();
        put_node(&fb.inner, "human:member", &["actor", "human", "role:member"], json!({}));
        let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
        if let Some((prov, priv_)) = hook_res {
            attach_hook_resolver(&store, static_mu_resolver(prov, priv_));
        }
        let mut server_auth = StoreServerAuth::with_secret([0x53u8; 32], None);
        if let Some((prov, priv_)) = server_res {
            server_auth = server_auth.with_auth_resolver(static_mu_resolver(prov, priv_));
        }
        let handle =
            spawn_blob_server(store, server_auth, make_bearer_auth("inst-ec2-res", &grants)).await;
        let base = handle.base_url();

        if expect_allow {
            let data = format!("allowed-{label}").into_bytes();
            let sha = sha256_hex(&data);
            let resp = http
                .put(format!("{base}/api/v1/blobs/{sha}"))
                .bearer_auth("tok-untagged")
                .header(axum::http::header::CONTENT_TYPE, "text/plain")
                .body(data)
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::CREATED, "{label} PUT allowed");
            assert!(blob_file_exists(&fb.inner, &sha), "{label} file written");
        } else {
            assert_blob_writes_denied_without_io(
                &http,
                &base,
                &fb,
                "tok-member",
                "human:member",
                label,
            )
            .await;
        }

        handle.shutdown().await.unwrap();
    }
}

struct SelectiveBlobAuthorizer {
    allowed_ids: Vec<String>,
    fail_with: Mutex<Option<&'static str>>,
}

impl ReadAuthorizer for SelectiveBlobAuthorizer {
    fn name(&self) -> &str {
        "selective-blob-test"
    }

    fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        if let Some(msg) = *self.fail_with.lock().unwrap() {
            return Err(msg.to_string());
        }
        Ok(true)
    }

    fn can_read_table(
        &self,
        ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if let Some(msg) = *self.fail_with.lock().unwrap() {
            return Err(msg.to_string());
        }
        Ok(!(table == "store_members" && ctx.principal == "human:guest"))
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if let Some(msg) = *self.fail_with.lock().unwrap() {
            return Err(msg.to_string());
        }
        if ctx.principal == "human:guest" {
            return Ok(self.allowed_ids.iter().any(|id| id == &node.id));
        }
        Ok(true)
    }
}

#[tokio::test]
async fn multi_user_active_rbac_blob_allow_deny_and_conflict_race() {
    let http = no_redirect_client();
    let fb = NodeFaultBackend::new();
    put_node(&fb.inner, "store:meta", &[], json!({ "multi_user": true }));
    put_node(&fb.inner, "human:guest", &["actor", "human", "role:guest"], json!({}));
    put_node(&fb.inner, "human:bob", &["actor", "human", "role:member"], json!({}));

    let allow_sha = seed_blob_node(&fb.inner, b"guest allowed", "text/plain", &["blob_ref"], true);
    let allow_etag = format!("\"{allow_sha}\"");
    let deny_sha = seed_blob_node(&fb.inner, b"guest denied", "text/plain", &["blob_ref"], true);
    let non_ref_sha = seed_blob_node(&fb.inner, b"allowed note", "text/plain", &["note"], true);
    let missing_sha = sha256_hex(b"rbac missing");

    let authz = Arc::new(SelectiveBlobAuthorizer {
        allowed_ids: vec![format!("blob:{allow_sha}"), format!("blob:{non_ref_sha}")],
        fail_with: Mutex::new(None),
    });
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let server_auth = StoreServerAuth::with_secret([0x54u8; 32], None)
        .with_multi_user(true)
        .with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>);
    let auth = make_bearer_auth(
        "inst-ec3",
        &[
            ("tok-guest", "human:guest", AuthScope::Peer),
            ("tok-bob", "human:bob", AuthScope::Peer),
        ],
    );
    let handle = spawn_blob_server(store, server_auth, auth).await;
    let base = handle.base_url();

    let ok = http
        .get(format!("{base}/api/v1/blobs/{allow_sha}"))
        .bearer_auth("tok-guest")
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.bytes().await.unwrap().as_ref(), b"guest allowed");

    let inm = http
        .get(format!("{base}/api/v1/blobs/{allow_sha}"))
        .bearer_auth("tok-guest")
        .header(axum::http::header::IF_NONE_MATCH, &allow_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(inm.status(), StatusCode::NOT_MODIFIED);

    for (case, sha) in [
        ("denied-blob-ref", &deny_sha),
        ("allowed-non-blob-ref", &non_ref_sha),
        ("missing", &missing_sha),
    ] {
        for head_only in [false, true] {
            let method = if head_only {
                reqwest::Method::HEAD
            } else {
                reqwest::Method::GET
            };
            fb.clear_file_actions();
            let resp = http
                .request(method.clone(), format!("{base}/api/v1/blobs/{sha}"))
                .bearer_auth("tok-guest")
                .send()
                .await
                .unwrap();
            let ctx = format!("rbac guest {method} {case}");
            assert_opaque_403(resp, head_only, &["human:guest", sha.as_str(), "blobs/"], &ctx)
                .await;
            assert!(fb.file_actions().is_empty(), "{ctx}: {:?}", fb.file_actions());
        }
    }

    // Even with enforces_rbac == true, Restricted role:guest cannot POST or PUT blobs.
    assert_blob_writes_denied_without_io(&http, &base, &fb, "tok-guest", "human:guest", "rbac")
        .await;
    // Also verify a populated store_members guest under active enforces_rbac == true.
    ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");
    ensure_and_upsert_member(&fb.inner, "human:guest", "guest", "active");
    let pop_ok = http
        .get(format!("{base}/api/v1/blobs/{allow_sha}"))
        .bearer_auth("tok-guest")
        .send()
        .await
        .unwrap();
    assert_eq!(pop_ok.status(), StatusCode::OK);
    let pop_inm = http
        .get(format!("{base}/api/v1/blobs/{allow_sha}"))
        .bearer_auth("tok-guest")
        .header(axum::http::header::IF_NONE_MATCH, &allow_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(pop_inm.status(), StatusCode::NOT_MODIFIED);
    for (case, sha) in [
        ("denied-blob-ref", &deny_sha),
        ("allowed-non-blob-ref", &non_ref_sha),
        ("missing", &missing_sha),
    ] {
        fb.clear_file_actions();
        let resp = http
            .get(format!("{base}/api/v1/blobs/{sha}"))
            .bearer_auth("tok-guest")
            .send()
            .await
            .unwrap();
        let ctx = format!("rbac populated guest GET {case}");
        assert_opaque_403(resp, false, &["human:guest", sha.as_str(), "blobs/"], &ctx).await;
        assert!(fb.file_actions().is_empty(), "{ctx}: {:?}", fb.file_actions());
    }
    handle.shutdown().await.unwrap();

    // CONFLICT branch races: concurrent owner_only blob_ref and concurrent caller demotion.
    let fb = NodeFaultBackend::new();
    ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");
    ensure_and_upsert_member(&fb.inner, "human:bob", "member", "active");
    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let server_auth = StoreServerAuth::with_secret([0x55u8; 32], None);
    let auth = make_bearer_auth(
        "inst-ec3-race",
        &[("tok-bob", "human:bob", AuthScope::Peer)],
    );
    let handle = spawn_blob_server(store, server_auth, auth).await;
    let base = handle.base_url();

    for (case, tags, demote) in [
        ("concurrent-owner-only", vec!["blob_ref", "visibility:owner_only"], false),
        ("demoted-blob-ref", vec!["blob_ref"], true),
        ("demoted-non-blob-ref", vec!["note"], true),
    ] {
        ensure_and_upsert_member(&fb.inner, "human:bob", "member", "active");
        let data = format!("race-{case}").into_bytes();
        let sha = sha256_hex(&data);
        let data_for_hook = data.clone();
        fb.on_next_put_node(&format!("blob:{sha}"), move |inner| {
            seed_blob_node(inner, &data_for_hook, "text/plain", &tags, false);
            if demote {
                ensure_and_upsert_member(inner, "human:bob", "guest", "active");
            }
        });
        let resp = http
            .post(format!("{base}/api/v1/blobs"))
            .bearer_auth("tok-bob")
            .header(axum::http::header::CONTENT_TYPE, "text/plain")
            .body(data)
            .send()
            .await
            .unwrap();
        assert_opaque_403(
            resp,
            false,
            &["human:bob", sha.as_str(), "blobs/"],
            &format!("conflict {case}"),
        )
        .await;
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn blob_single_user_parity_error_fail_closed_and_scope_token_isolation() {
    let http = no_redirect_client();
    let fb = NodeFaultBackend::new();
    let resolver_err: Arc<Mutex<Option<&'static str>>> = Arc::new(Mutex::new(None));
    let resolver_err_clone = Arc::clone(&resolver_err);
    let resolver = CommitAuthResolver::new(move |_backend, _principal| {
        if let Some(msg) = *resolver_err_clone.lock().unwrap() {
            return Err(msg.to_string());
        }
        Ok(None)
    });
    let authz = Arc::new(SelectiveBlobAuthorizer {
        allowed_ids: Vec::new(),
        fail_with: Mutex::new(None),
    });

    let store = Store::from_backend(Arc::clone(&fb) as Arc<dyn StoreBackend>);
    let server_auth = StoreServerAuth::with_secret([0x56u8; 32], None)
        .with_auth_resolver(resolver)
        .with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>);
    let auth = make_bearer_auth(
        "inst-ec4",
        &[
            ("tok-owner", "human:owner", AuthScope::Owner),
            ("tok-agent", "agent:worker", AuthScope::Peer),
        ],
    );
    let handle = spawn_blob_server(store, server_auth, auth).await;
    let base = handle.base_url();

    // SingleUser POST/PUT/GET/HEAD/304/?w= and 404 missing/orphan + owner_only 403 for agent.
    let txt = b"single user blob";
    let txt_sha = sha256_hex(txt);
    let txt_etag = format!("\"{txt_sha}\"");
    let post = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("tok-owner")
        .header(axum::http::header::CONTENT_TYPE, "text/plain")
        .body(txt.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::CREATED);

    let agent_txt = b"agent blob";
    let agent_sha = sha256_hex(agent_txt);
    let put = http
        .put(format!("{base}/api/v1/blobs/{agent_sha}"))
        .bearer_auth("tok-agent")
        .header(axum::http::header::CONTENT_TYPE, "text/plain")
        .body(agent_txt.as_slice())
        .send()
        .await
        .unwrap();
    assert_eq!(put.status(), StatusCode::CREATED);

    // Valid 1x1 RGB PNG for ?w=320 thumbnail parity without extra test crate deps.
    let png_1x1 = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC")
        .unwrap();
    let png_sha = seed_blob_node(&fb.inner, &png_1x1, "image/png", &["blob_ref"], true);
    let oo_sha = seed_blob_node(
        &fb.inner,
        b"owner only",
        "text/plain",
        &["blob_ref", "visibility:owner_only"],
        true,
    );
    let orphan_sha = seed_blob_file(&fb.inner, b"su orphan");
    let missing_sha = sha256_hex(b"su missing");

    for tok in ["tok-owner", "tok-agent"] {
        assert_eq!(
            http.get(format!("{base}/api/v1/blobs/{txt_sha}"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            http.head(format!("{base}/api/v1/blobs/{txt_sha}"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            http.get(format!("{base}/api/v1/blobs/{txt_sha}"))
                .bearer_auth(tok)
                .header(axum::http::header::IF_NONE_MATCH, &txt_etag)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_MODIFIED
        );
        assert_eq!(
            http.get(format!("{base}/api/v1/blobs/{png_sha}?w=320"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            http.get(format!("{base}/api/v1/blobs/{txt_sha}?w=320"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
        for sha in [&orphan_sha, &missing_sha] {
            assert_eq!(
                http.get(format!("{base}/api/v1/blobs/{sha}"))
                    .bearer_auth(tok)
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::NOT_FOUND
            );
        }
    }
    assert_eq!(
        http.get(format!("{base}/api/v1/blobs/{oo_sha}"))
            .bearer_auth("tok-owner")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let agent_oo = http
        .get(format!("{base}/api/v1/blobs/{oo_sha}"))
        .bearer_auth("tok-agent")
        .send()
        .await
        .unwrap();
    assert_opaque_403(agent_oo, false, &["agent:worker", &oo_sha, "blobs/"], "su agent oo").await;

    // Resolver, ReadAuthorizer, and backend errors fail closed with sanitized 500 and 0 file_action.
    let secret = "internal-auth-canary-9917";
    let err_new = b"must-not-write-on-error";
    let err_new_sha = sha256_hex(err_new);
    *resolver_err.lock().unwrap() = Some(secret);
    for (label, req) in [
        ("resolver GET", http.get(format!("{base}/api/v1/blobs/{txt_sha}"))),
        (
            "resolver GET missing",
            http.get(format!("{base}/api/v1/blobs/{missing_sha}")),
        ),
        (
            "resolver POST",
            http.post(format!("{base}/api/v1/blobs")).body(err_new.as_slice()),
        ),
        (
            "resolver PUT",
            http.put(format!("{base}/api/v1/blobs/{err_new_sha}"))
                .body(err_new.as_slice()),
        ),
    ] {
        fb.clear_file_actions();
        let resp = req.bearer_auth("tok-owner").send().await.unwrap();
        assert_sanitized_500(resp, secret, label).await;
        assert!(fb.file_actions().is_empty(), "{label}: {:?}", fb.file_actions());
    }
    assert!(!blob_file_exists(&fb.inner, &err_new_sha));
    *resolver_err.lock().unwrap() = None;

    *authz.fail_with.lock().unwrap() = Some(secret);
    for (label, req) in [
        ("authz GET", http.get(format!("{base}/api/v1/blobs/{txt_sha}"))),
        (
            "authz PUT existing",
            http.put(format!("{base}/api/v1/blobs/{txt_sha}"))
                .body(txt.as_slice()),
        ),
    ] {
        fb.clear_file_actions();
        let resp = req.bearer_auth("tok-owner").send().await.unwrap();
        assert_sanitized_500(resp, secret, label).await;
        assert!(fb.file_actions().is_empty(), "{label}: {:?}", fb.file_actions());
    }
    *authz.fail_with.lock().unwrap() = None;

    fb.set_fault(&format!("blob:{txt_sha}"), NodeFault::Err(secret));
    fb.clear_file_actions();
    let be_resp = http
        .get(format!("{base}/api/v1/blobs/{txt_sha}"))
        .bearer_auth("tok-owner")
        .send()
        .await
        .unwrap();
    assert_sanitized_500(be_resp, secret, "backend GET").await;
    assert!(fb.file_actions().is_empty(), "backend GET: {:?}", fb.file_actions());
    fb.clear_faults();

    // Scope-bound lease routes keep working; scope-bound blob routes stay 403.
    let create_scope = http
        .post(format!("{base}/api/v1/scopes"))
        .bearer_auth("tok-owner")
        .json(&json!({ "scope_id": "proj-blob" }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_scope.status(), StatusCode::CREATED);
    let mint: ScopeTokenResponse = http
        .post(format!("{base}/api/v1/scope-tokens"))
        .bearer_auth("tok-owner")
        .json(&json!({
            "actor": "agent:worker",
            "read_scopes": ["proj-blob"],
            "write_scopes": ["proj-blob"],
            "expires_at_ms": epoch_now_ms() + 60_000,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let lease = http
        .post(format!("{base}/api/v1/leases/acquire"))
        .bearer_auth(&mint.token)
        .json(&LeaseAcquireRequest {
            namespace: "work".into(),
            key: "blob-iso".into(),
            holder_boot_id: "boot_1".into(),
            ttl_ms: Some(30_000),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(lease.status(), StatusCode::OK);

    for (method, url, body) in [
        (reqwest::Method::GET, format!("{base}/api/v1/blobs/{txt_sha}"), None),
        (reqwest::Method::HEAD, format!("{base}/api/v1/blobs/{txt_sha}"), None),
        (
            reqwest::Method::POST,
            format!("{base}/api/v1/blobs"),
            Some(err_new.as_slice()),
        ),
        (
            reqwest::Method::PUT,
            format!("{base}/api/v1/blobs/{err_new_sha}"),
            Some(err_new.as_slice()),
        ),
    ] {
        fb.clear_file_actions();
        let mut req = http
            .request(method.clone(), url)
            .bearer_auth("tok-agent")
            .header(SCOPE_TOKEN_HEADER, &mint.token);
        if let Some(b) = body {
            req = req.body(b);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "scoped {method}");
        assert!(fb.file_actions().is_empty(), "scoped {method}");
    }

    handle.shutdown().await.unwrap();
}

fn delete_member(backend: &MemoryBackend, principal: &str) {
    backend
        .commit(
            &[],
            &[CommitOp::TableDelete {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                actor: "store".into(),
                silent: false,
            }],
        )
        .expect("delete store_members");
}

fn expected_not_active_member_body() -> Value {
    json!({
        "ok": false,
        "code": "E_PERMISSION_DENIED",
        "error": "principal is not an active store member",
    })
}

async fn assert_not_active_member_403(resp: reqwest::Response, ctx: &str) -> Value {
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}: status");
    assert!(
        resp.headers().get_all(reqwest::header::SET_COOKIE).iter().next().is_none(),
        "{ctx}: unexpected Set-Cookie header"
    );
    assert!(
        resp.headers().get(reqwest::header::LOCATION).is_none(),
        "{ctx}: unexpected Location header"
    );
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body, expected_not_active_member_body(), "{ctx}: body");
    assert!(body.get("access_token").is_none(), "{ctx}: unexpected access_token");
    body
}

fn make_test_oidc_config(issuer: &str) -> OidcAuthConfig {
    OidcAuthConfig {
        enabled: true,
        issuer_url: issuer.to_string(),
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
    }
}

async fn run_oidc_callback(http: &Client, start_url: &str) -> reqwest::Response {
    let start = http.get(start_url).send().await.unwrap();
    assert_eq!(start.status(), StatusCode::FOUND, "start {start_url}");
    let state_cookie = start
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
    let authz_url = start
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let cb_url = http
        .get(&authz_url)
        .send()
        .await
        .unwrap()
        .headers()
        .get(reqwest::header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    http.get(&cb_url)
        .header(reqwest::header::COOKIE, &state_cookie)
        .send()
        .await
        .unwrap()
}

fn extract_session_cookie(resp: &reqwest::Response) -> String {
    resp.headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|s| s.starts_with("imp_ui_session=") && !s.contains("Max-Age=0"))
        .expect("imp_ui_session cookie")
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn run_oidc_direct_exchange(
    http: &Client,
    base: &str,
    idp: &MockIdpState,
    code_name: &str,
) -> reqwest::Response {
    let verifier = "e".repeat(48);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    idp.codes.lock().unwrap().insert(
        code_name.to_string(),
        MockAuthCode {
            redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
            code_challenge: challenge,
            nonce: None,
            sub: None,
            email: "alice@example.com".into(),
            preferred_username: "alice".into(),
            groups: vec!["eng".into()],
        },
    );
    http.post(format!("{base}/api/auth/oidc/exchange"))
        .json(&json!({
            "code": code_name,
            "code_verifier": verifier,
            "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
            "device_label": "Phone",
            "platform": "ios",
        }))
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn empty_roster_multi_user_rejects_oidc_and_revokes_on_live_transitions() {
    let (issuer, idp) = spawn_mock_idp().await;
    let http = no_redirect_client();
    let mob_verifier = "m".repeat(48);
    let mob_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(mob_verifier.as_bytes()));
    let mut seq = 0usize;

    for with_device_auth in [false, true] {
        for (server_mu, meta_mu) in [(true, false), (false, true)] {
            for ensure_empty in [false, true] {
                let ctx = format!(
                    "dev={with_device_auth} server_mu={server_mu} meta_mu={meta_mu} empty={ensure_empty}"
                );
                let backend = MemoryBackend::new();
                if ensure_empty {
                    backend.ensure_table_spec(&store_members_table()).unwrap();
                }
                if meta_mu {
                    put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                }
                let cfg = StoreHttpConfig {
                    auth: AuthConfig {
                        oidc: make_test_oidc_config(&issuer),
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut builder = StoreHttpServer::builder(Arc::new(backend.clone()))
                    .config(cfg)
                    .server_auth(
                        StoreServerAuth::with_secret([0x51u8; 32], None)
                            .with_multi_user(server_mu),
                    );
                let dev_dir = with_device_auth.then(|| tempfile::tempdir().unwrap());
                let dev_store = dev_dir
                    .as_ref()
                    .map(|d| DeviceAuthStore::open(d.path()).unwrap());
                if let Some(ref ds) = dev_store {
                    builder = builder.device_auth(ds.clone());
                }
                let handle = builder
                    .build()
                    .unwrap()
                    .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
                    .unwrap();
                let base = handle.base_url();

                // Web callback, mobile handoff callback, and direct exchange all fail closed
                // with zero session cookies, zero handoff redirects, zero tokens, and zero devices.
                let web_cb =
                    run_oidc_callback(&http, &format!("{base}/api/auth/oidc/start")).await;
                let web_body = assert_not_active_member_403(web_cb, &format!("{ctx} web cb")).await;

                let mob_url = format!(
                    "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={mob_challenge}&code_challenge_method=S256"
                );
                let mob_cb = run_oidc_callback(&http, &mob_url).await;
                let mob_body = assert_not_active_member_403(mob_cb, &format!("{ctx} mob cb")).await;

                seq += 1;
                let ex =
                    run_oidc_direct_exchange(&http, &base, &idp, &format!("empty_ex_{seq}")).await;
                let ex_body = assert_not_active_member_403(ex, &format!("{ctx} exchange")).await;

                // Compare against populated-roster unlisted SSO for identical 403 JSON.
                ensure_and_upsert_member(&backend, "human:carol", "owner", "active");
                seq += 1;
                let pop_ex =
                    run_oidc_direct_exchange(&http, &base, &idp, &format!("pop_ex_{seq}")).await;
                let pop_body =
                    assert_not_active_member_403(pop_ex, &format!("{ctx} populated")).await;
                assert_eq!(web_body, pop_body, "{ctx} web vs populated");
                assert_eq!(mob_body, pop_body, "{ctx} mob vs populated");
                assert_eq!(ex_body, pop_body, "{ctx} ex vs populated");

                if let Some(ref ds) = dev_store {
                    assert!(
                        ds.list_devices(None).unwrap().is_empty(),
                        "{ctx}: expected 0 minted devices"
                    );
                }
                handle.shutdown().await.unwrap();
            }
        }
    }

    // Sole-member deletion invalidates OIDC session cookie, fallback bearer, and live SSE.
    for (server_mu, meta_mu) in [(true, false), (false, true)] {
        let ctx = format!("sole-del server_mu={server_mu} meta_mu={meta_mu}");
        let backend = MemoryBackend::new();
        if meta_mu {
            put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
        }
        ensure_and_upsert_member(&backend, "human:alice", "owner", "active");
        let cfg = StoreHttpConfig {
            sse_revocation_poll_ms: 50,
            auth: AuthConfig {
                oidc: make_test_oidc_config(&issuer),
                ..Default::default()
            },
            ..Default::default()
        };
        let handle = StoreHttpServer::builder(Arc::new(backend.clone()))
            .config(cfg)
            .server_auth(
                StoreServerAuth::with_secret([0x52u8; 32], None).with_multi_user(server_mu),
            )
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let base = handle.base_url();

        let cb = run_oidc_callback(&http, &format!("{base}/api/auth/oidc/start")).await;
        assert_eq!(cb.status(), StatusCode::OK, "{ctx} cb");
        let sess_cookie = extract_session_cookie(&cb);

        seq += 1;
        let ex = run_oidc_direct_exchange(&http, &base, &idp, &format!("sole_ex_{seq}")).await;
        assert_eq!(ex.status(), StatusCode::OK, "{ctx} ex");
        let ex_json: Value = ex.json().await.unwrap();
        let bearer = ex_json["access_token"].as_str().unwrap().to_string();

        // Also obtain a mobile handoff code before deletion and ensure /exchange rejects it after.
        let mob_url = format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={mob_challenge}&code_challenge_method=S256"
        );
        let mob_cb = run_oidc_callback(&http, &mob_url).await;
        assert_eq!(mob_cb.status(), StatusCode::FOUND, "{ctx} mob handoff");
        let handoff_code = mob_cb
            .headers()
            .get(reqwest::header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .split("code=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .to_string();

        let sse = open_sse(&http, &base, &bearer).await;
        delete_member(&backend, "human:alice");
        assert_eq!(store_members_is_populated(&backend), Ok(false));

        let cookie_after = http
            .get(format!("{base}/api/auth/status"))
            .header(reqwest::header::COOKIE, &sess_cookie)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(cookie_after, &format!("{ctx} cookie after")).await;

        let bearer_after = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&bearer)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(bearer_after, &format!("{ctx} bearer after")).await;

        let handoff_after = http
            .post(format!("{base}/api/auth/oidc/exchange"))
            .json(&json!({
                "code": handoff_code,
                "code_verifier": mob_verifier,
                "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
            }))
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(handoff_after, &format!("{ctx} handoff after")).await;

        assert_sse_closes(sse, format!("{ctx} sse")).await;
        handle.shutdown().await.unwrap();
    }

    // SingleUser SSO succeeds, then fails closed once store:meta flips to MultiUser while empty.
    for ensure_empty in [false, true] {
        let ctx = format!("su-flip empty={ensure_empty}");
        let backend = MemoryBackend::new();
        if ensure_empty {
            backend.ensure_table_spec(&store_members_table()).unwrap();
        }
        let cfg = StoreHttpConfig {
            sse_revocation_poll_ms: 50,
            auth: AuthConfig {
                oidc: make_test_oidc_config(&issuer),
                ..Default::default()
            },
            ..Default::default()
        };
        let handle = StoreHttpServer::builder(Arc::new(backend.clone()))
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x53u8; 32], None))
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let base = handle.base_url();

        let cb = run_oidc_callback(&http, &format!("{base}/api/auth/oidc/start")).await;
        assert_eq!(cb.status(), StatusCode::OK, "{ctx} su cb");
        let sess_cookie = extract_session_cookie(&cb);
        let su_status: Value = http
            .get(format!("{base}/api/auth/status"))
            .header(reqwest::header::COOKIE, &sess_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(su_status["principal"], "human:alice");
        assert_eq!(su_status["scope"], "owner");

        seq += 1;
        let ex = run_oidc_direct_exchange(&http, &base, &idp, &format!("su_ex_{seq}")).await;
        assert_eq!(ex.status(), StatusCode::OK, "{ctx} su ex");
        let bearer = ex.json::<Value>().await.unwrap()["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        let sse = open_sse(&http, &base, &bearer).await;

        put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
        assert_eq!(store_members_is_populated(&backend), Ok(false));

        let cookie_after = http
            .get(format!("{base}/api/auth/status"))
            .header(reqwest::header::COOKIE, &sess_cookie)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(cookie_after, &format!("{ctx} cookie after")).await;

        let bearer_after = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&bearer)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(bearer_after, &format!("{ctx} bearer after")).await;

        assert_sse_closes(sse, format!("{ctx} sse")).await;
        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn empty_roster_multi_user_rejects_proxy_sso_and_keeps_bootstrap_and_single_user_parity() {
    let http = no_redirect_client();

    // SingleUser trusted proxy SSO keeps working unchanged.
    {
        let backend = MemoryBackend::new();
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
        let handle = StoreHttpServer::builder(Arc::new(backend))
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x54u8; 32], None))
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let resp = http
            .get(format!("{}/api/auth/status", handle.base_url()))
            .header("x-auth-request-email", "alice@example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["principal"], "human:alice");
        assert_eq!(body["scope"], "owner");
        handle.shutdown().await.unwrap();
    }

    for default_scope in [DeviceScope::Full, DeviceScope::ReadOnly] {
        for (server_mu, meta_mu) in [(true, false), (false, true)] {
            for ensure_empty in [false, true] {
                let ctx = format!(
                    "scope={default_scope:?} server_mu={server_mu} meta_mu={meta_mu} empty={ensure_empty}"
                );
                let backend = MemoryBackend::new();
                if ensure_empty {
                    backend.ensure_table_spec(&store_members_table()).unwrap();
                }
                if meta_mu {
                    put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                }
                let auth = make_matrix_auth("inst-proxy-empty");
                let dev_dir = tempfile::tempdir().unwrap();
                let dev_store = DeviceAuthStore::open(dev_dir.path()).unwrap();
                let dev_pair = dev_store
                    .issue_direct_device_tokens(
                        "human:alice",
                        DeviceScope::Full,
                        Some("Bootstrap"),
                        Some("linux"),
                        None,
                        "inst-proxy-empty",
                    )
                    .unwrap();

                let cfg = StoreHttpConfig {
                    trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
                    auth: AuthConfig {
                        proxy: ProxyAuthConfig {
                            enabled: true,
                            header: "x-auth-request-email".into(),
                            allowed_domains: vec!["example.com".into()],
                            default_scope,
                        },
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let handle = StoreHttpServer::builder(Arc::new(backend.clone()))
                    .config(cfg)
                    .server_auth(
                        StoreServerAuth::with_secret([0x55u8; 32], None)
                            .with_multi_user(server_mu),
                    )
                    .auth_backend(auth)
                    .device_auth(dev_store)
                    .build()
                    .unwrap()
                    .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
                    .unwrap();
                let base = handle.base_url();

                let st = http
                    .get(format!("{base}/api/auth/status"))
                    .header("x-auth-request-email", "alice@example.com")
                    .send()
                    .await
                    .unwrap();
                let st_body = assert_not_active_member_403(st, &format!("{ctx} status")).await;

                let export = http
                    .post(format!("{base}/api/v1/admin/export"))
                    .header("x-auth-request-email", "alice@example.com")
                    .header("origin", &base)
                    .json(&json!({}))
                    .send()
                    .await
                    .unwrap();
                assert_not_active_member_403(export, &format!("{ctx} export")).await;

                let invite = http
                    .post(format!("{base}/api/v1/invites"))
                    .header("x-auth-request-email", "alice@example.com")
                    .header("origin", &base)
                    .json(&json!({ "role": "owner" }))
                    .send()
                    .await
                    .unwrap();
                assert_not_active_member_403(invite, &format!("{ctx} invite")).await;

                // Non-SSO bearer and device bootstrap stay intact, and zero invites were created.
                let invites_list: Value = http
                    .get(format!("{base}/api/v1/invites"))
                    .bearer_auth("tok-alice")
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                assert_eq!(invites_list["invites"], json!([]), "{ctx} zero invites");

                let alice_st: Value = http
                    .get(format!("{base}/api/auth/status"))
                    .bearer_auth("tok-alice")
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                assert_eq!(alice_st["scope"], "owner", "{ctx} bearer alice");

                let dev_st: Value = http
                    .get(format!("{base}/api/auth/status"))
                    .bearer_auth(&dev_pair.access_token)
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                assert_eq!(dev_st["scope"], "owner", "{ctx} device alice");

                let team_st: Value = http
                    .get(format!("{base}/api/auth/status"))
                    .bearer_auth("tok-team")
                    .send()
                    .await
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                assert_eq!(team_st["scope"], "peer", "{ctx} bearer team");

                let owner_st = http
                    .get(format!("{base}/api/auth/status"))
                    .bearer_auth("tok-owner")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(owner_st.status(), StatusCode::FORBIDDEN, "{ctx} human:owner");
                assert_eq!(
                    owner_st.json::<Value>().await.unwrap()["error"],
                    "principal is not permitted in MultiUser mode",
                    "{ctx} human:owner reason"
                );

                // Revoked principal node still fails closed before the empty-roster SSO check.
                put_node(&backend, "human:alice", &["rbac:denied"], json!({}));
                let rev = http
                    .get(format!("{base}/api/auth/status"))
                    .header("x-auth-request-email", "alice@example.com")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(rev.status(), StatusCode::FORBIDDEN, "{ctx} revoked");
                assert_eq!(
                    rev.json::<Value>().await.unwrap()["error"],
                    "store member is revoked or suspended",
                    "{ctx} revoked reason"
                );
                delete_node(&backend, "human:alice");

                // Matches populated-roster unlisted SSO 403 payload verbatim.
                ensure_and_upsert_member(&backend, "human:carol", "owner", "active");
                let pop = http
                    .get(format!("{base}/api/auth/status"))
                    .header("x-auth-request-email", "alice@example.com")
                    .send()
                    .await
                    .unwrap();
                let pop_body = assert_not_active_member_403(pop, &format!("{ctx} populated")).await;
                assert_eq!(st_body, pop_body, "{ctx} empty vs populated");

                handle.shutdown().await.unwrap();
            }
        }
    }
}

#[tokio::test]
async fn empty_roster_multi_user_rejects_tailscale_allowlists_but_preserves_mode_a_claim() {
    let dir = tempfile::tempdir().unwrap();
    let uid = std::fs::metadata(dir.path()).unwrap().uid();
    let tailscaled_sock = dir.path().join("ts.sock");
    spawn_mock_tailscaled(&tailscaled_sock);
    let mut idx = 0usize;

    let alice_req = "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n";
    let bob_req = "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.2\r\nTailscale-User-Login: bob@example.com\r\nConnection: close\r\n\r\n";

    // SingleUser non-Mode-A Tailscale allowlist parity.
    {
        idx += 1;
        let serve_sock = dir.path().join(format!("s{idx}.sock"));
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
        let srv = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x56u8; 32], None))
            .build()
            .unwrap();
        let handle = srv
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
            .unwrap();
        let (st, body) = send_raw_unix_http(&serve_sock, alice_req).await;
        assert_eq!(st, 200, "su alice: {body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["scope"], "owner");
        let (st, body) = send_raw_unix_http(&serve_sock, bob_req).await;
        assert_eq!(st, 200, "su bob: {body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["scope"], "read_only");
        handle.shutdown().await.unwrap();
    }

    // Non-Mode-A allow_users and read_only_users fail closed on empty-roster MultiUser.
    for (server_mu, meta_mu) in [(true, false), (false, true)] {
        for ensure_empty in [false, true] {
            idx += 1;
            let ctx = format!("ts-allow server_mu={server_mu} meta_mu={meta_mu} empty={ensure_empty}");
            let serve_sock = dir.path().join(format!("s{idx}.sock"));
            let backend = MemoryBackend::new();
            if ensure_empty {
                backend.ensure_table_spec(&store_members_table()).unwrap();
            }
            if meta_mu {
                put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
            }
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
            let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
                .config(cfg)
                .server_auth(
                    StoreServerAuth::with_secret([0x57u8; 32], None).with_multi_user(server_mu),
                )
                .build()
                .unwrap();
            let handle = srv
                .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
                .unwrap();

            for (who, req) in [("allow_users", alice_req), ("read_only_users", bob_req)] {
                let (st, body) = send_raw_unix_http(&serve_sock, req).await;
                assert_eq!(st, 403, "{ctx} {who}: {body}");
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap(),
                    expected_not_active_member_body(),
                    "{ctx} {who}"
                );
            }
            assert_eq!(store_members_is_populated(&backend), Ok(false), "{ctx}");
            handle.shutdown().await.unwrap();
        }
    }

    // Mode A (auto_claim_owner or owner_login) atomically seeds store_members and still succeeds.
    for (auto_claim_owner, owner_login) in [(true, ""), (false, "alice@example.com")] {
        for (server_mu, meta_mu) in [(true, false), (false, true)] {
            idx += 1;
            let ctx = format!(
                "ts-mode-a auto={auto_claim_owner} pin={owner_login} server_mu={server_mu} meta_mu={meta_mu}"
            );
            let serve_sock = dir.path().join(format!("s{idx}.sock"));
            let backend = MemoryBackend::new();
            if meta_mu {
                put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
            }
            let cfg = StoreHttpConfig {
                auth: AuthConfig {
                    tailscale: TailscaleIdentityConfig {
                        identity_auth: true,
                        serve_socket: serve_sock.display().to_string(),
                        tailscaled_socket: tailscaled_sock.display().to_string(),
                        expected_daemon_uid: Some(uid),
                        auto_claim_owner,
                        owner_login: owner_login.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            };
            let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
                .config(cfg)
                .server_auth(
                    StoreServerAuth::with_secret([0x58u8; 32], None).with_multi_user(server_mu),
                )
                .build()
                .unwrap();
            let handle = srv
                .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
                .unwrap();

            let (st, body) = send_raw_unix_http(&serve_sock, alice_req).await;
            assert_eq!(st, 200, "{ctx} alice: {body}");
            let v: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(v["principal"], "human:alice", "{ctx}");
            assert_eq!(v["scope"], "owner", "{ctx}");
            assert_eq!(store_members_is_populated(&backend), Ok(true), "{ctx}");

            // A second distinct tailnet user remains rejected after the claim.
            let (bob_st, bob_body) = send_raw_unix_http(&serve_sock, bob_req).await;
            assert_eq!(bob_st, 403, "{ctx} bob: {bob_body}");
            handle.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn empty_roster_multi_user_separates_weak_etag_viewer_segment_on_read() {
    let backend = MemoryBackend::new();
    put_node(&backend, "doc:stable", &["note"], json!({ "v": 1 }));

    let auth = Arc::new(DigestTokenAuthBackend::new("inst-etag-mu"));
    for (tok, principal, scope, tag) in [
        ("tok-alice", "human:alice", AuthScope::Owner, None),
        ("tok-alice-tagged", "human:alice", AuthScope::Owner, Some("prev")),
        ("tok-team", "agent:team", AuthScope::Peer, None),
        ("tok-eve", "human:eve", AuthScope::ReadOnly, None),
    ] {
        let mut grant = TokenGrant::bearer(Principal::parse(principal).unwrap(), scope);
        grant.viewer_acl_tag = tag.map(str::to_string);
        auth.insert(tok, grant).unwrap();
    }

    let su_handle = StoreHttpServer::builder(Arc::new(backend.clone()))
        .rev_epoch("etag-mu-epoch")
        .server_auth(StoreServerAuth::with_secret([0x59u8; 32], None))
        .auth_backend(auth.clone())
        .build()
        .unwrap()
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let mu_handle = StoreHttpServer::builder(Arc::new(backend.clone()))
        .rev_epoch("etag-mu-epoch")
        .server_auth(StoreServerAuth::with_secret([0x59u8; 32], None).with_multi_user(true))
        .auth_backend(auth)
        .build()
        .unwrap()
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let su_base = su_handle.base_url();
    let mu_base = mu_handle.base_url();
    let http = no_redirect_client();
    let read_req = ReadRequest::Read {
        read: StoreRead::Node {
            id: "doc:stable".into(),
        },
        opts: ReadProjectionOpts::default(),
    };
    let read_with_inm = |base: String, tok: &'static str, inm: Option<String>| {
        let mut req = http
            .post(format!("{base}/api/v1/read"))
            .bearer_auth(tok)
            .json(&read_req);
        if let Some(etag) = inm {
            req = req.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        req.send()
    };

    let mut su_etags = HashMap::new();
    let mut empty_etags = HashMap::new();
    let tokens = ["tok-alice", "tok-alice-tagged", "tok-team", "tok-eve"];

    for tok in tokens {
        let r_su = read_with_inm(su_base.clone(), tok, None).await.unwrap();
        assert_eq!(r_su.status(), StatusCode::OK, "su {tok}");
        let su_etag = r_su
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            read_with_inm(su_base.clone(), tok, Some(su_etag.clone()))
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_MODIFIED,
            "su repeat {tok}"
        );

        // Presenting the SingleUser ETag to a server with server_multi_user = true over the
        // exact same backend and rev_epoch must return 200 (not 304) with a distinct viewer tag.
        let r_mu = read_with_inm(mu_base.clone(), tok, Some(su_etag.clone()))
            .await
            .unwrap();
        assert_eq!(r_mu.status(), StatusCode::OK, "su -> server_mu {tok}");
        let mu_etag = r_mu
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let p_su = parse_weak_etag(&su_etag).unwrap();
        let p_mu = parse_weak_etag(&mu_etag).unwrap();
        assert_ne!(p_su.viewer, p_mu.viewer, "su vs empty viewer {tok}");
        assert_eq!(
            (p_su.domain, p_su.uid, p_su.domain_rev, p_su.viewer_rev, p_su.qhash),
            (p_mu.domain, p_mu.uid, p_mu.domain_rev, p_mu.viewer_rev, p_mu.qhash),
            "only viewer segment should differ for {tok}"
        );

        su_etags.insert(tok, su_etag);
        empty_etags.insert(tok, mu_etag);
    }

    // Pre-existing viewer_acl_tag stays preserved alongside mu:unseeded:Owner.
    assert_ne!(
        parse_weak_etag(&empty_etags["tok-alice"]).unwrap().viewer,
        parse_weak_etag(&empty_etags["tok-alice-tagged"]).unwrap().viewer,
    );

    // Flipping store:meta to MultiUser on the original server also invalidates the SingleUser ETag.
    put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
    for tok in tokens {
        let r_meta = read_with_inm(su_base.clone(), tok, Some(su_etags[tok].clone()))
            .await
            .unwrap();
        assert_eq!(r_meta.status(), StatusCode::OK, "su -> meta_mu {tok}");
        let meta_etag = r_meta
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            parse_weak_etag(&meta_etag).unwrap().viewer,
            parse_weak_etag(&empty_etags[tok]).unwrap().viewer,
            "meta_mu matches server_mu empty viewer {tok}"
        );
    }

    // Populating store_members moves every caller to a third distinct viewer segment.
    ensure_and_upsert_member(&backend, "human:alice", "owner", "active");
    for tok in tokens {
        let r_pop = read_with_inm(mu_base.clone(), tok, Some(empty_etags[tok].clone()))
            .await
            .unwrap();
        assert_eq!(r_pop.status(), StatusCode::OK, "empty -> populated {tok}");
        let pop_etag = r_pop
            .headers()
            .get(reqwest::header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let viewers = std::collections::BTreeSet::from([
            parse_weak_etag(&su_etags[tok]).unwrap().viewer,
            parse_weak_etag(&empty_etags[tok]).unwrap().viewer,
            parse_weak_etag(&pop_etag).unwrap().viewer,
        ]);
        assert_eq!(viewers.len(), 3, "distinct viewer segments for {tok}");
    }

    su_handle.shutdown().await.unwrap();
    mu_handle.shutdown().await.unwrap();
}

const SSO_TEST_RELAY_URL: &str = "https://relay.example.com/push";

fn upsert_full_member(backend: &MemoryBackend, principal: &str, role: &str, status: &str) {
    let now_ms = epoch_now_ms();
    let values = std::collections::BTreeMap::from([
        ("principal".into(), SqlVal::Text(principal.into())),
        ("external_iss".into(), SqlVal::Null),
        ("external_sub".into(), SqlVal::Null),
        ("role".into(), SqlVal::Text(role.into())),
        ("status".into(), SqlVal::Text(status.into())),
        ("invited_by".into(), SqlVal::Text(principal.into())),
        ("joined_at_ms".into(), SqlVal::Int(now_ms)),
        ("updated_at_ms".into(), SqlVal::Int(now_ms)),
    ]);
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
        .expect("upsert full store_members");
}

fn read_device_json(db_path: &std::path::Path, device_id: &str) -> Value {
    let db: Value = serde_json::from_slice(&std::fs::read(db_path).unwrap()).unwrap();
    db["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["device_id"] == device_id)
        .unwrap_or_else(|| panic!("device {device_id} missing from devices.db"))
        .clone()
}

fn mutate_device_json(
    db_path: &std::path::Path,
    device_id: &str,
    edit: impl FnOnce(&mut Value),
) {
    let mut db: Value = serde_json::from_slice(&std::fs::read(db_path).unwrap()).unwrap();
    let dev = db["devices"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|d| d["device_id"] == device_id)
        .unwrap_or_else(|| panic!("device {device_id} missing from devices.db"));
    edit(dev);
    let mut raw = serde_json::to_vec(&db).unwrap();
    raw.push(b'\n');
    std::fs::write(db_path, raw).unwrap();
}

fn device_is_revoked(dev: &DeviceAuthStore, device_id: &str) -> bool {
    dev.list_devices(None)
        .unwrap()
        .into_iter()
        .find(|d| d.device_id == device_id)
        .unwrap_or_else(|| panic!("device {device_id} missing"))
        .revoked_at_ms
        .is_some()
}

async fn post_token_refresh(http: &Client, base: &str, refresh_token: &str) -> reqwest::Response {
    http.post(format!("{base}/api/auth/token"))
        .json(&json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        }))
        .send()
        .await
        .unwrap()
}

async fn assert_member_revoked_403(resp: reqwest::Response, ctx: &str) -> Value {
    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{ctx}: status");
    let body: Value = resp.json().await.unwrap();
    assert_eq!(
        body,
        json!({
            "ok": false,
            "code": "E_PERMISSION_DENIED",
            "error": "member_revoked",
        }),
        "{ctx}: body"
    );
    assert!(body.get("access_token").is_none(), "{ctx}: unexpected access_token");
    assert!(body.get("refresh_token").is_none(), "{ctx}: unexpected refresh_token");
    body
}

async fn put_test_push_sub(http: &Client, base: &str, tok: &str, sub_id: &str) {
    let resp = http
        .put(format!("{base}/api/push/subscriptions/{sub_id}"))
        .bearer_auth(tok)
        .json(&json!({
            "transport": "relay",
            "relay_url": SSO_TEST_RELAY_URL,
            "relay_token": format!("relay-tok-{sub_id}"),
            "route_id": format!("route-{sub_id}"),
            "mode": "wake",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED, "put push sub {sub_id}");
}

fn read_push_sub_ids(path: &std::path::Path) -> Vec<String> {
    let db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let mut ids: Vec<String> = db["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

fn append_test_push_sub(
    path: &std::path::Path,
    sub_id: &str,
    principal: &str,
    device_id: &str,
) {
    let mut db: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let subs = db["subscriptions"].as_array_mut().unwrap();
    let mut rec = subs[0].clone();
    rec["id"] = json!(sub_id);
    rec["principal"] = json!(principal);
    rec["route_id"] = json!(format!("route-{sub_id}"));
    rec["device_id"] = json!(device_id);
    subs.push(rec);
    std::fs::write(path, serde_json::to_vec(&db).unwrap()).unwrap();
}

async fn open_sse_with_cookie(http: &Client, base: &str, cookie: &str) -> reqwest::Response {
    let mut resp = http
        .get(format!("{base}/api/v1/events"))
        .header(reqwest::header::COOKIE, cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "open SSE with cookie");
    let first = tokio::time::timeout(Duration::from_secs(2), resp.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&first).contains("event: hello"));
    resp
}

fn extract_raw_set_cookie(raw_headers: &str, name: &str) -> String {
    let prefix = format!("{name}=");
    raw_headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(k, _)| k.trim().eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.trim())
        .find(|v| v.starts_with(&prefix) && !v.contains("Max-Age=0"))
        .unwrap_or_else(|| panic!("missing Set-Cookie {name} in:\n{raw_headers}"))
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn bridge_device_session_cookie(http: &Client, base: &str, access_token: &str) -> String {
    let resp = http
        .post(format!("{base}/api/auth/session"))
        .bearer_auth(access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "POST /api/auth/session");
    extract_session_cookie(&resp)
}

async fn mint_oidc_device_pair(
    http: &Client,
    base: &str,
    idp: &MockIdpState,
    code_name: &str,
) -> TokenPairOutput {
    let resp = run_oidc_direct_exchange(http, base, idp, code_name).await;
    assert_eq!(resp.status(), StatusCode::OK, "oidc exchange {code_name}");
    resp.json().await.unwrap()
}

async fn pair_standard_device(
    http: &Client,
    base: &str,
    dev: &DeviceAuthStore,
    principal: &str,
    scope: DeviceScope,
    tailscale_login: Option<&str>,
) -> TokenPairOutput {
    let offer = dev
        .start_pairing(PairStartInput {
            principal: principal.to_string(),
            scope,
            label: Some("Paired Laptop".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev.instance_id().to_string(),
        })
        .unwrap();
    let mut req = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": offer.code, "platform": "linux" }));
    if let Some(login) = tailscale_login {
        req = req.header("tailscale-user-login", login);
    }
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "pair exchange for {principal}");
    resp.json().await.unwrap()
}

async fn spawn_oidc_device_server(
    backend: Arc<dyn StoreBackend>,
    dev: &DeviceAuthStore,
    issuer: &str,
    server_mu: bool,
    with_push: bool,
    grants: &[(&str, &str, AuthScope)],
) -> StoreHttpHandle {
    let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
    for &(tok, principal, scope) in grants {
        auth.insert(tok, TokenGrant::bearer(Principal::parse(principal).unwrap(), scope))
            .unwrap();
    }
    let cfg = StoreHttpConfig {
        sse_revocation_poll_ms: 50,
        trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
        auth: AuthConfig {
            oidc: make_test_oidc_config(issuer),
            ..Default::default()
        },
        ..Default::default()
    };
    let mut builder = StoreHttpServer::builder(backend)
        .config(cfg)
        .server_auth(StoreServerAuth::with_secret([0x61u8; 32], None).with_multi_user(server_mu))
        .auth_backend(auth)
        .device_auth(dev.clone());
    if with_push {
        builder = builder.push_config(PushConfig {
            enabled: true,
            allowed_relays: vec![SSO_TEST_RELAY_URL.into()],
            vapid_subject: None,
        });
    }
    builder
        .build()
        .unwrap()
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap()
}

#[tokio::test]
async fn oidc_and_tailscale_mode_a_device_tokens_revoke_on_roster_and_mode_transitions() {
    let (issuer, idp) = spawn_mock_idp().await;
    let http = no_redirect_client();
    let mut seq = 0usize;

    #[derive(Clone, Copy)]
    enum Transition {
        PopulatedRemoval,
        SoleMemberDeletion { server_mu: bool, meta_mu: bool },
        SingleToMultiFlip { ensure_empty: bool },
    }

    let cases = [
        ("pop-owner", Transition::PopulatedRemoval, "owner", false),
        ("pop-guest-ro", Transition::PopulatedRemoval, "guest", false),
        ("pop-dev-ro", Transition::PopulatedRemoval, "owner", true),
        (
            "sole-srv-owner",
            Transition::SoleMemberDeletion { server_mu: true, meta_mu: false },
            "owner",
            false,
        ),
        (
            "sole-meta-guest-ro",
            Transition::SoleMemberDeletion { server_mu: false, meta_mu: true },
            "guest",
            false,
        ),
        (
            "su-flip-absent-full",
            Transition::SingleToMultiFlip { ensure_empty: false },
            "",
            false,
        ),
        (
            "su-flip-empty-ro",
            Transition::SingleToMultiFlip { ensure_empty: true },
            "",
            true,
        ),
    ];

    for (ctx, transition, alice_role, narrow_device_ro) in cases {
        let backend = MemoryBackend::new();
        let server_mu = match transition {
            Transition::PopulatedRemoval => {
                ensure_and_upsert_member(&backend, "human:carol", "owner", "active");
                ensure_and_upsert_member(&backend, "human:alice", alice_role, "active");
                true
            }
            Transition::SoleMemberDeletion { server_mu, meta_mu } => {
                if meta_mu {
                    put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                }
                ensure_and_upsert_member(&backend, "human:alice", alice_role, "active");
                server_mu
            }
            Transition::SingleToMultiFlip { ensure_empty } => {
                if ensure_empty {
                    backend.ensure_table_spec(&store_members_table()).unwrap();
                }
                false
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_oidc_device_server(
            Arc::new(backend.clone()),
            &dev,
            &issuer,
            server_mu,
            false,
            &[],
        )
        .await;
        let base = handle.base_url();

        seq += 1;
        let pair = mint_oidc_device_pair(&http, &base, &idp, &format!("dev_sso_{seq}")).await;
        if narrow_device_ro {
            mutate_device_json(&db_path, &pair.device_id, |d| {
                d["scopes"] = json!(["read_only"]);
            });
        }
        let bridged_cookie = bridge_device_session_cookie(&http, &base, &pair.access_token).await;

        let want_scope = if narrow_device_ro || alice_role == "guest" {
            "read_only"
        } else {
            "owner"
        };
        let st_bearer: Value = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&pair.access_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_bearer["scope"], want_scope, "{ctx} initial bearer scope");
        let st_cookie: Value = http
            .get(format!("{base}/api/auth/status"))
            .header(reqwest::header::COOKIE, &bridged_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(st_cookie["scope"], want_scope, "{ctx} initial cookie scope");

        let sse_bearer = open_sse(&http, &base, &pair.access_token).await;
        let sse_cookie = open_sse_with_cookie(&http, &base, &bridged_cookie).await;

        match transition {
            Transition::PopulatedRemoval => {
                delete_member(&backend, "human:alice");
                assert_eq!(store_members_is_populated(&backend), Ok(true), "{ctx}");
            }
            Transition::SoleMemberDeletion { .. } => {
                delete_member(&backend, "human:alice");
                assert_eq!(store_members_is_populated(&backend), Ok(false), "{ctx}");
            }
            Transition::SingleToMultiFlip { .. } => {
                put_node(&backend, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                assert_eq!(store_members_is_populated(&backend), Ok(false), "{ctx}");
            }
        }

        let bearer_after = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&pair.access_token)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(bearer_after, &format!("{ctx} bearer after")).await;

        let cookie_after = http
            .get(format!("{base}/api/auth/status"))
            .header(reqwest::header::COOKIE, &bridged_cookie)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(cookie_after, &format!("{ctx} cookie after")).await;

        let bridge_after = http
            .post(format!("{base}/api/auth/session"))
            .bearer_auth(&pair.access_token)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(bridge_after, &format!("{ctx} bridge after")).await;

        assert_sse_closes(sse_bearer, format!("{ctx} bearer sse")).await;
        assert_sse_closes(sse_cookie, format!("{ctx} cookie sse")).await;
        handle.shutdown().await.unwrap();
    }

    // Tailscale Mode A web cookies (session + device) stay active while the claimed owner is
    // in store_members, then return 403 once deleted (both empty and populated rosters).
    let ts_dir = tempfile::tempdir().unwrap();
    let uid = std::fs::metadata(ts_dir.path()).unwrap().uid();
    let tailscaled_sock = ts_dir.path().join("ts.sock");
    spawn_mock_tailscaled(&tailscaled_sock);
    let claim_req = "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n";

    for (idx, keep_other_member) in [false, true].into_iter().enumerate() {
        let ctx = format!("ts-mode-a keep_other={keep_other_member}");
        let serve_sock = ts_dir.path().join(format!("m{idx}.sock"));
        let auth_dir = ts_dir.path().join(format!("auth{idx}"));
        let dev = DeviceAuthStore::open(&auth_dir).unwrap();
        let backend = MemoryBackend::new();
        let cfg = StoreHttpConfig {
            sse_revocation_poll_ms: 50,
            auth: AuthConfig {
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: serve_sock.display().to_string(),
                    tailscaled_socket: tailscaled_sock.display().to_string(),
                    expected_daemon_uid: Some(uid),
                    auto_claim_owner: true,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x62u8; 32], None).with_multi_user(true))
            .device_auth(dev.clone())
            .build()
            .unwrap();
        let unix_h = srv
            .clone()
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
            .unwrap();
        let tcp_h = srv.spawn(TcpListener::bind("127.0.0.1:0").await.unwrap()).unwrap();
        let base = tcp_h.base_url();

        let (st, raw_headers, body) = send_raw_unix_http_full(&serve_sock, claim_req).await;
        assert_eq!(st, 200, "{ctx} claim: {body}");
        let sess_cookie = extract_raw_set_cookie(&raw_headers, HOST_SESSION_COOKIE_NAME);
        let dev_cookie = extract_raw_set_cookie(&raw_headers, HOST_DEVICE_COOKIE_NAME);

        let listed = dev.list_devices(None).unwrap();
        assert_eq!(listed.len(), 1, "{ctx} claimed device count");
        let rec = read_device_json(&auth_dir.join(DEVICES_DB_FILENAME), &listed[0].device_id);
        assert_eq!(rec.get("is_external_sso"), Some(&json!(true)), "{ctx} persisted sso flag");

        for (kind, cookie) in [("session", &sess_cookie), ("device", &dev_cookie)] {
            let ok = http
                .get(format!("{base}/api/auth/status"))
                .header(reqwest::header::COOKIE, cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(ok.status(), StatusCode::OK, "{ctx} active {kind}");
            let v: Value = ok.json().await.unwrap();
            assert_eq!(v["principal"], "human:alice", "{ctx} {kind}");
            assert_eq!(v["scope"], "owner", "{ctx} {kind}");
        }
        let sse = open_sse_with_cookie(&http, &base, &dev_cookie).await;

        if keep_other_member {
            upsert_full_member(&backend, "human:carol", "owner", "active");
        }
        delete_member(&backend, "human:alice");
        assert_eq!(store_members_is_populated(&backend), Ok(keep_other_member), "{ctx}");

        for (kind, cookie) in [("session", &sess_cookie), ("device", &dev_cookie)] {
            let after = http
                .get(format!("{base}/api/auth/status"))
                .header(reqwest::header::COOKIE, cookie)
                .send()
                .await
                .unwrap();
            assert_not_active_member_403(after, &format!("{ctx} {kind} after")).await;
        }
        assert_sse_closes(sse, format!("{ctx} device cookie sse")).await;

        unix_h.shutdown().await.unwrap();
        tcp_h.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn sso_device_refresh_is_scoped_on_empty_roster_and_revokes_principal_when_revoked() {
    let (issuer, idp) = spawn_mock_idp().await;
    let http = no_redirect_client();
    let mut seq = 0usize;

    // 1. Empty-roster MultiUser (active token + grace-window replay): revokes only the SSO
    //    device and its push subscription, leaving sibling non-SSO device + unbound push sub
    //    and pending pairing offer intact.
    for (server_mu, meta_mu) in [(true, false), (false, true)] {
        let ctx = format!("empty-refresh server_mu={server_mu} meta_mu={meta_mu}");
        let fb = NodeFaultBackend::new();
        if meta_mu {
            put_node(&fb.inner, "store:meta", &[], json!({ "tenancy": "multi_user" }));
        }
        ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");

        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let push_path = dir.path().join(PUSH_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_oidc_device_server(
            Arc::clone(&fb) as Arc<dyn StoreBackend>,
            &dev,
            &issuer,
            server_mu,
            true,
            &[("tok-alice", "human:alice", AuthScope::Owner)],
        )
        .await;
        let base = handle.base_url();

        seq += 1;
        let sso_active = mint_oidc_device_pair(&http, &base, &idp, &format!("ref_a_{seq}")).await;
        seq += 1;
        let sso_grace_1 = mint_oidc_device_pair(&http, &base, &idp, &format!("ref_g_{seq}")).await;
        let sibling =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        let pending_offer = dev
            .start_pairing(PairStartInput {
                principal: "human:alice".into(),
                scope: DeviceScope::Owner,
                label: Some("Pending".into()),
                ttl_secs: 300,
                base_url: None,
                instance_id: dev.instance_id().to_string(),
            })
            .unwrap();

        put_test_push_sub(&http, &base, &sso_active.access_token, "sso-active").await;
        put_test_push_sub(&http, &base, &sso_grace_1.access_token, "sso-grace").await;
        put_test_push_sub(&http, &base, &sibling.access_token, "sibling-dev").await;
        put_test_push_sub(&http, &base, "tok-alice", "alice-unbound").await;

        // Rotate sso_grace_1 while alice is still active so its old token sits in the grace cache.
        let rot = post_token_refresh(&http, &base, &sso_grace_1.refresh_token).await;
        assert_eq!(rot.status(), StatusCode::OK, "{ctx} initial grace rotation");
        let sso_grace_2: TokenPairOutput = rot.json().await.unwrap();

        delete_member(&fb.inner, "human:alice");
        assert_eq!(store_members_is_populated(&fb.inner), Ok(false));

        // Principal-node read error fails closed with 500 without rotating or revoking.
        let before_err = read_device_json(&db_path, &sso_active.device_id);
        fb.set_fault("human:alice", NodeFault::Err("SECRET_NODE_READ_ERR"));
        assert_sanitized_500(
            post_token_refresh(&http, &base, &sso_active.refresh_token).await,
            "SECRET_NODE_READ_ERR",
            &format!("{ctx} node read 500"),
        )
        .await;
        fb.clear_faults();
        assert_eq!(
            read_device_json(&db_path, &sso_active.device_id)["refresh_token_hash"],
            before_err["refresh_token_hash"],
            "{ctx} 500 must not rotate"
        );
        assert!(!device_is_revoked(&dev, &sso_active.device_id));

        // Active SSO refresh -> 403 member_revoked, revokes only sso_active.
        let active_body = assert_member_revoked_403(
            post_token_refresh(&http, &base, &sso_active.refresh_token).await,
            &format!("{ctx} active"),
        )
        .await;
        assert!(device_is_revoked(&dev, &sso_active.device_id), "{ctx} sso_active revoked");
        assert!(!device_is_revoked(&dev, &sso_grace_1.device_id), "{ctx} sso_grace untouched");
        assert!(!device_is_revoked(&dev, &sibling.device_id), "{ctx} sibling untouched");
        assert_eq!(
            read_device_json(&db_path, &sso_active.device_id)["refresh_token_hash"],
            json!("")
        );
        assert_eq!(
            read_push_sub_ids(&push_path),
            vec!["alice-unbound", "sibling-dev", "sso-grace"],
            "{ctx} push after active"
        );

        // Grace-window replay of sso_grace_1 -> uniform 403 member_revoked, revokes only sso_grace.
        let grace_body = assert_member_revoked_403(
            post_token_refresh(&http, &base, &sso_grace_1.refresh_token).await,
            &format!("{ctx} grace"),
        )
        .await;
        assert_eq!(grace_body, active_body, "{ctx} uniform 403 body");
        assert!(device_is_revoked(&dev, &sso_grace_1.device_id), "{ctx} sso_grace revoked");
        assert!(!device_is_revoked(&dev, &sibling.device_id), "{ctx} sibling still active");
        assert_eq!(
            read_push_sub_ids(&push_path),
            vec!["alice-unbound", "sibling-dev"],
            "{ctx} push after grace"
        );
        // Rotated sso_grace_2 token is also dead (401), not re-usable.
        assert_eq!(
            post_token_refresh(&http, &base, &sso_grace_2.refresh_token).await.status(),
            StatusCode::UNAUTHORIZED,
            "{ctx} grace rotated token revoked"
        );

        // Sibling non-SSO device stays usable and refreshable, and pending offer was not burned.
        let sib_st = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&sibling.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(sib_st.status(), StatusCode::OK, "{ctx} sibling status");
        assert_eq!(sib_st.json::<Value>().await.unwrap()["scope"], "owner");
        let sib_rot = post_token_refresh(&http, &base, &sibling.refresh_token).await;
        assert_eq!(sib_rot.status(), StatusCode::OK, "{ctx} sibling refresh");
        let offer_ex = http
            .post(format!("{base}/api/auth/pair/exchange"))
            .json(&json!({ "code": pending_offer.code }))
            .send()
            .await
            .unwrap();
        assert_eq!(offer_ex.status(), StatusCode::OK, "{ctx} pending offer intact");

        handle.shutdown().await.unwrap();
    }

    // 2. Concurrent is_external_sso flip (active + grace) and device_id change are re-verified,
    //    and a revoke_device error propagates as sanitized 500 while pruning push and preserving
    //    the sibling device.
    {
        let fb = NodeFaultBackend::new();
        ensure_and_upsert_member(&fb.inner, "human:alice", "owner", "active");
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let push_path = dir.path().join(PUSH_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_oidc_device_server(
            Arc::clone(&fb) as Arc<dyn StoreBackend>,
            &dev,
            &issuer,
            true,
            true,
            &[],
        )
        .await;
        let base = handle.base_url();

        let sibling =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        let flip_active =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        let flip_grace_1 =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        let flip_grace_rot = post_token_refresh(&http, &base, &flip_grace_1.refresh_token).await;
        assert_eq!(flip_grace_rot.status(), StatusCode::OK);
        let rename_dev =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        seq += 1;
        let sso_err = mint_oidc_device_pair(&http, &base, &idp, &format!("ref_err_{seq}")).await;
        put_test_push_sub(&http, &base, &sibling.access_token, "sib").await;
        put_test_push_sub(&http, &base, &sso_err.access_token, "sso-err").await;

        delete_member(&fb.inner, "human:alice");

        // Flip is_external_sso false -> true during active refresh check.
        let (db_c, did_c) = (db_path.clone(), flip_active.device_id.clone());
        fb.on_next_read_node("human:alice", move |_| {
            mutate_device_json(&db_c, &did_c, |d| d["is_external_sso"] = json!(true));
        });
        assert_member_revoked_403(
            post_token_refresh(&http, &base, &flip_active.refresh_token).await,
            "concurrent sso flip active",
        )
        .await;
        assert!(device_is_revoked(&dev, &flip_active.device_id));
        assert!(!device_is_revoked(&dev, &sibling.device_id));

        // Flip is_external_sso false -> true during grace-window replay check.
        let (db_c, did_c) = (db_path.clone(), flip_grace_1.device_id.clone());
        fb.on_next_read_node("human:alice", move |_| {
            mutate_device_json(&db_c, &did_c, |d| d["is_external_sso"] = json!(true));
        });
        assert_member_revoked_403(
            post_token_refresh(&http, &base, &flip_grace_1.refresh_token).await,
            "concurrent sso flip grace",
        )
        .await;
        assert!(device_is_revoked(&dev, &flip_grace_1.device_id));
        assert!(!device_is_revoked(&dev, &sibling.device_id));

        // Rename device_id during check triggers a second check (observed via queued fault).
        let (db_c, did_c, fb_c) = (db_path.clone(), rename_dev.device_id.clone(), Arc::clone(&fb));
        let new_did = "dev_0123456789abcdef0123456789abcdef".to_string();
        let new_did_c = new_did.clone();
        fb.on_next_read_node("human:alice", move |_| {
            mutate_device_json(&db_c, &did_c, |d| d["device_id"] = json!(new_did_c));
            let fb_inner = Arc::clone(&fb_c);
            fb_c.on_next_read_node("human:alice", move |_| {
                fb_inner.set_fault("human:alice", NodeFault::Err("SECRET_RECHECK_ERR"));
            });
        });
        assert_sanitized_500(
            post_token_refresh(&http, &base, &rename_dev.refresh_token).await,
            "SECRET_RECHECK_ERR",
            "concurrent device_id change re-checked",
        )
        .await;
        fb.clear_faults();
        assert!(!device_is_revoked(&dev, &new_did));

        // Remove sso_err from devices.db during check so revoke_device returns NotFound -> 500.
        let (db_c, did_c) = (db_path.clone(), sso_err.device_id.clone());
        fb.on_next_read_node("human:alice", move |_| {
            let mut db: Value = serde_json::from_slice(&std::fs::read(&db_c).unwrap()).unwrap();
            db["devices"]
                .as_array_mut()
                .unwrap()
                .retain(|d| d["device_id"] != did_c);
            std::fs::write(&db_c, serde_json::to_vec(&db).unwrap()).unwrap();
        });
        assert_sanitized_500(
            post_token_refresh(&http, &base, &sso_err.refresh_token).await,
            &sso_err.device_id,
            "revoke_device Err -> 500",
        )
        .await;
        assert_eq!(read_push_sub_ids(&push_path), vec!["sib"]);
        assert!(!device_is_revoked(&dev, &sibling.device_id));

        handle.shutdown().await.unwrap();
    }

    // 3. Revoked principal node (even when !has_members) and populated-roster removal/suspension
    //    still revoke ALL devices and push subscriptions for that principal.
    for mode in ["empty-node-revoked", "pop-removed", "pop-suspended"] {
        let backend = MemoryBackend::new();
        ensure_and_upsert_member(&backend, "human:alice", "owner", "active");
        if mode != "empty-node-revoked" {
            ensure_and_upsert_member(&backend, "human:carol", "owner", "active");
        }
        let dir = tempfile::tempdir().unwrap();
        let push_path = dir.path().join(PUSH_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_oidc_device_server(
            Arc::new(backend.clone()),
            &dev,
            &issuer,
            true,
            true,
            &[("tok-alice", "human:alice", AuthScope::Owner)],
        )
        .await;
        let base = handle.base_url();

        seq += 1;
        let sso = mint_oidc_device_pair(&http, &base, &idp, &format!("ref_all_{seq}")).await;
        let sibling =
            pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None).await;
        put_test_push_sub(&http, &base, &sso.access_token, "sso").await;
        put_test_push_sub(&http, &base, &sibling.access_token, "sib").await;
        put_test_push_sub(&http, &base, "tok-alice", "unbound").await;

        match mode {
            "empty-node-revoked" => {
                delete_member(&backend, "human:alice");
                assert_eq!(store_members_is_populated(&backend), Ok(false));
                put_node(&backend, "human:alice", &["role:revoked"], json!({}));
            }
            "pop-removed" => {
                delete_member(&backend, "human:alice");
                assert_eq!(store_members_is_populated(&backend), Ok(true));
            }
            "pop-suspended" => {
                upsert_full_member(&backend, "human:alice", "owner", "suspended");
            }
            _ => unreachable!(),
        }

        assert_member_revoked_403(
            post_token_refresh(&http, &base, &sso.refresh_token).await,
            mode,
        )
        .await;
        assert!(device_is_revoked(&dev, &sso.device_id), "{mode} sso revoked");
        assert!(device_is_revoked(&dev, &sibling.device_id), "{mode} sibling revoked");
        assert!(read_push_sub_ids(&push_path).is_empty(), "{mode} all push subs pruned");
        assert_eq!(
            post_token_refresh(&http, &base, &sibling.refresh_token).await.status(),
            StatusCode::UNAUTHORIZED,
            "{mode} sibling refresh rejected"
        );
        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn non_sso_device_parity_single_user_oidc_and_unprefixed_sso_agent_guard() {
    let (issuer, idp) = spawn_mock_idp().await;
    let http = no_redirect_client();

    // 1. SingleUser OIDC device auth, session bridge, and refresh stay green.
    {
        let backend = MemoryBackend::new();
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle =
            spawn_oidc_device_server(Arc::new(backend), &dev, &issuer, false, false, &[]).await;
        let base = handle.base_url();

        let p1 = mint_oidc_device_pair(&http, &base, &idp, "su_oidc_1").await;
        assert_eq!(
            read_device_json(&db_path, &p1.device_id).get("is_external_sso"),
            Some(&json!(true))
        );
        let st = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&p1.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(st.status(), StatusCode::OK);
        assert_eq!(st.json::<Value>().await.unwrap()["scope"], "owner");
        let rot = post_token_refresh(&http, &base, &p1.refresh_token).await;
        assert_eq!(rot.status(), StatusCode::OK);
        let p2: TokenPairOutput = rot.json().await.unwrap();
        assert_eq!(
            read_device_json(&db_path, &p2.device_id).get("is_external_sso"),
            Some(&json!(true))
        );
        let cookie = bridge_device_session_cookie(&http, &base, &p2.access_token).await;
        assert_eq!(
            http.get(format!("{base}/api/auth/status"))
                .header(reqwest::header::COOKIE, &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        handle.shutdown().await.unwrap();
    }

    // 2. Non-SSO devices (cloud-bootstrap, operator-paired with tailscale_login, and
    //    pub issue_direct_device_tokens) omit is_external_sso and keep empty-roster MultiUser
    //    bootstrap/refresh behavior, plus populated-roster unprefixed agent guard.
    {
        let backend = MemoryBackend::new();
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join(DEVICES_DB_FILENAME);
        let push_path = dir.path().join(PUSH_DB_FILENAME);
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let cloud_offer = dev
            .start_cloud_bootstrap(CloudBootstrapInput {
                principal: "human:alice".into(),
                ttl_secs: 900,
                label: Some("Cloud Box".into()),
                base_url: Some("https://imp.example.com".into()),
                instance_id: dev.instance_id().to_string(),
                allow_add_device: false,
            })
            .unwrap();
        let handle = spawn_oidc_device_server(
            Arc::new(backend.clone()),
            &dev,
            &issuer,
            true,
            true,
            &[("tok-carol", "human:carol", AuthScope::Owner)],
        )
        .await;
        let base = handle.base_url();

        let cloud_resp = http
            .post(format!("{base}/api/auth/pair/exchange"))
            .header("X-Forwarded-Proto", "https")
            .header("tailscale-user-login", "alice@example.com")
            .json(&json!({ "code": cloud_offer.token, "mode": "cloud_bootstrap" }))
            .send()
            .await
            .unwrap();
        assert_eq!(cloud_resp.status(), StatusCode::OK, "cloud bootstrap exchange");
        let cloud_pair: TokenPairOutput = cloud_resp.json().await.unwrap();

        let paired_ts = pair_standard_device(
            &http,
            &base,
            &dev,
            "human:alice",
            DeviceScope::Owner,
            Some("alice@example.com"),
        )
        .await;
        let direct = dev
            .issue_direct_device_tokens(
                "human:alice",
                DeviceScope::Full,
                None,
                Some("tailscale-web"),
                None,
                dev.instance_id(),
            )
            .unwrap();

        assert_eq!(
            read_device_json(&db_path, &paired_ts.device_id)["tailscale_login"],
            json!("alice@example.com")
        );
        assert_eq!(
            read_device_json(&db_path, &cloud_pair.device_id)["tailscale_login"],
            json!("alice@example.com")
        );

        // Remove the sole member inserted by cloud bootstrap so MultiUser roster is empty.
        delete_member(&backend, "human:alice");
        assert_eq!(store_members_is_populated(&backend), Ok(false));

        for (label, pair) in [
            ("cloud_bootstrap", &cloud_pair),
            ("paired_with_ts_login", &paired_ts),
            ("issue_direct_device_tokens", &direct),
        ] {
            let rec = read_device_json(&db_path, &pair.device_id);
            assert!(
                rec.get("is_external_sso").is_none(),
                "{label} must omit is_external_sso: {rec}"
            );
            let st = http
                .get(format!("{base}/api/auth/status"))
                .bearer_auth(&pair.access_token)
                .send()
                .await
                .unwrap();
            assert_eq!(st.status(), StatusCode::OK, "{label} empty-roster status");
            assert_eq!(st.json::<Value>().await.unwrap()["scope"], "owner", "{label} scope");
            let rot = post_token_refresh(&http, &base, &pair.refresh_token).await;
            assert_eq!(rot.status(), StatusCode::OK, "{label} empty-roster refresh");
            assert!(
                read_device_json(&db_path, &pair.device_id).get("is_external_sso").is_none(),
                "{label} must still omit is_external_sso after refresh"
            );
        }

        // Populated MultiUser: unprefixed Principal::Agent with is_external_sso = true gets 403
        // on auth and device-scoped 403 member_revoked on refresh; non-SSO sibling stays Peer.
        upsert_full_member(&backend, "human:carol", "owner", "active");
        let agent_sso = dev
            .issue_direct_device_tokens(
                "agent:team",
                DeviceScope::Peer,
                Some("Agent SSO"),
                None,
                None,
                dev.instance_id(),
            )
            .unwrap();
        let agent_non_sso = dev
            .issue_direct_device_tokens(
                "agent:team",
                DeviceScope::Peer,
                Some("Agent Local"),
                None,
                None,
                dev.instance_id(),
            )
            .unwrap();
        mutate_device_json(&db_path, &agent_sso.device_id, |d| {
            d["is_external_sso"] = json!(true);
        });
        put_test_push_sub(&http, &base, "tok-carol", "carol-seed").await;
        append_test_push_sub(&push_path, "agent-sso", "agent:team", &agent_sso.device_id);
        append_test_push_sub(&push_path, "agent-local", "agent:team", &agent_non_sso.device_id);

        let sso_st = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&agent_sso.access_token)
            .send()
            .await
            .unwrap();
        assert_not_active_member_403(sso_st, "populated unprefixed sso agent").await;

        assert_member_revoked_403(
            post_token_refresh(&http, &base, &agent_sso.refresh_token).await,
            "populated unprefixed sso agent refresh",
        )
        .await;
        assert!(device_is_revoked(&dev, &agent_sso.device_id));
        assert!(!device_is_revoked(&dev, &agent_non_sso.device_id));
        assert_eq!(read_push_sub_ids(&push_path), vec!["agent-local", "carol-seed"]);

        let local_st = http
            .get(format!("{base}/api/auth/status"))
            .bearer_auth(&agent_non_sso.access_token)
            .send()
            .await
            .unwrap();
        assert_eq!(local_st.status(), StatusCode::OK);
        assert_eq!(local_st.json::<Value>().await.unwrap()["scope"], "peer");
        assert_eq!(
            post_token_refresh(&http, &base, &agent_non_sso.refresh_token).await.status(),
            StatusCode::OK
        );

        handle.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn devices_db_persists_is_external_sso_loads_legacy_false_and_rejects_non_bool() {
    let (issuer, idp) = spawn_mock_idp().await;
    let http = no_redirect_client();
    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:alice", "owner", "active");

    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join(DEVICES_DB_FILENAME);
    let (sso_pair, legacy_pair, non_sso_pair) = {
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_oidc_device_server(
            Arc::new(backend.clone()),
            &dev,
            &issuer,
            true,
            false,
            &[],
        )
        .await;
        let base = handle.base_url();
        let sso = mint_oidc_device_pair(&http, &base, &idp, "persist_sso").await;
        let legacy = mint_oidc_device_pair(&http, &base, &idp, "persist_legacy").await;
        let non_sso = dev
            .issue_direct_device_tokens(
                "human:alice",
                DeviceScope::Owner,
                Some("Local"),
                Some("linux"),
                None,
                dev.instance_id(),
            )
            .unwrap();
        handle.shutdown().await.unwrap();
        (sso, legacy, non_sso)
    };

    assert_eq!(
        read_device_json(&db_path, &sso_pair.device_id).get("is_external_sso"),
        Some(&json!(true))
    );
    assert!(read_device_json(&db_path, &non_sso_pair.device_id)
        .get("is_external_sso")
        .is_none());

    // Simulate a legacy row omitting is_external_sso even with SSO-looking metadata.
    mutate_device_json(&db_path, &legacy_pair.device_id, |d| {
        d.as_object_mut().unwrap().remove("is_external_sso");
        d["label"] = json!("OIDC Device");
        d["platform"] = json!("tailscale-web");
        d["tailscale_login"] = json!("alice@example.com");
    });

    // Reopen from disk after deleting the sole member: sso stays true (403), legacy loads false.
    delete_member(&backend, "human:alice");
    let reopened = DeviceAuthStore::open(dir.path()).expect("reopen devices.db");
    let handle = spawn_oidc_device_server(
        Arc::new(backend.clone()),
        &reopened,
        &issuer,
        true,
        false,
        &[],
    )
    .await;
    let base = handle.base_url();

    assert_not_active_member_403(
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth(&sso_pair.access_token)
            .send()
            .await
            .unwrap(),
        "reopened sso bearer",
    )
    .await;
    assert_member_revoked_403(
        post_token_refresh(&http, &base, &sso_pair.refresh_token).await,
        "reopened sso refresh",
    )
    .await;
    assert_eq!(
        read_device_json(&db_path, &sso_pair.device_id).get("is_external_sso"),
        Some(&json!(true)),
        "persisted true survives rewrite"
    );

    let legacy_st = http
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(&legacy_pair.access_token)
        .send()
        .await
        .unwrap();
    assert_eq!(legacy_st.status(), StatusCode::OK, "legacy row loads as false");
    assert_eq!(legacy_st.json::<Value>().await.unwrap()["scope"], "owner");
    assert_eq!(
        post_token_refresh(&http, &base, &legacy_pair.refresh_token).await.status(),
        StatusCode::OK,
        "legacy row refreshes as non-SSO"
    );
    assert!(
        read_device_json(&db_path, &legacy_pair.device_id)
            .get("is_external_sso")
            .is_none(),
        "legacy false remains omitted on rewrite"
    );

    // Non-boolean is_external_sso fails closed as corrupt devices.db on open and live reload.
    for bad in [json!("yes"), json!(1), json!(null)] {
        mutate_device_json(&db_path, &non_sso_pair.device_id, |d| {
            d["is_external_sso"] = bad.clone();
        });
        let err = DeviceAuthStore::open(dir.path()).expect_err(&format!("bad={bad}"));
        assert!(err.contains("corrupt devices.db"), "bad={bad}: {err}");
        assert_eq!(
            http.get(format!("{base}/api/auth/status"))
                .bearer_auth(&non_sso_pair.access_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED,
            "live auth must fail closed for bad={bad}"
        );
    }

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn pure_store_http_protects_system_maintenance_and_host_seal_key_without_rbac() {
    use impromptu_store::{is_store_maintenance_draining, Precondition, OMITTED_ACTOR};

    const MAINT: &str = "system:maintenance";
    const SEAL: &str = "system:host_seal_key";

    let backend = MemoryBackend::new();
    ensure_and_upsert_member(&backend, "human:alice", "owner", "active");
    ensure_and_upsert_member(&backend, "human:alice2", "owner", "active");
    ensure_and_upsert_member(&backend, "human:bob", "admin", "active");
    ensure_and_upsert_member(&backend, "human:carol", "member", "active");
    ensure_and_upsert_member(&backend, "human:dave", "guest", "active");

    let store = Store::from_backend(Arc::new(backend.clone()));
    store.set_multi_user(true).unwrap();
    let auth = make_bearer_auth(
        "sys-nodes-mu",
        &[
            ("tok-alice", "human:alice", AuthScope::Owner),
            ("tok-alice2", "human:alice2", AuthScope::Owner),
            ("tok-bob", "human:bob", AuthScope::Owner),
            ("tok-carol", "human:carol", AuthScope::Owner),
            ("tok-dave", "human:dave", AuthScope::Owner),
            ("tok-lead", "agent:lead", AuthScope::Peer),
            ("tok-worker", "agent:worker", AuthScope::Peer),
            ("tok-alice-lead", "agent:alice--lead", AuthScope::Peer),
        ],
    );
    let server_auth = StoreServerAuth::with_secret([0x55u8; 32], None);
    let handle = spawn_blob_server(store.clone(), server_auth, auth).await;
    let base = handle.base_url();
    let http = no_redirect_client();

    let post_commit = |tok: &'static str,
                       scope_tok: Option<String>,
                       pre: Vec<Precondition>,
                       ops: Vec<CommitOp>,
                       prov: Option<&'static str>| {
        let mut body = json!({ "preconditions": pre, "ops": ops });
        if let Some(p) = prov {
            body["provenance"] = json!(p);
        }
        let mut req = http
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth(tok)
            .json(&body);
        if let Some(st) = scope_tok {
            req = req.header(SCOPE_TOKEN_HEADER, st);
        }
        req.send()
    };

    let make_ops = |id: &str,
                    tags: &[&str],
                    body: Value,
                    patch: Value,
                    rm_tag: &str| {
        [
            (
                "PutNode",
                CommitOp::PutNode {
                    id: Some(id.to_string()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    owner: OMITTED_ACTOR.to_string(),
                    body,
                },
            ),
            (
                "PatchNode",
                CommitOp::PatchNode {
                    id: id.to_string(),
                    patch,
                    actor: OMITTED_ACTOR.to_string(),
                },
            ),
            (
                "DeleteNode",
                CommitOp::DeleteNode {
                    id: id.to_string(),
                    actor: OMITTED_ACTOR.to_string(),
                },
            ),
            (
                "AddTags",
                CommitOp::AddTags {
                    id: id.to_string(),
                    tags: vec!["extra".to_string()],
                    actor: OMITTED_ACTOR.to_string(),
                },
            ),
            (
                "RemoveTags",
                CommitOp::RemoveTags {
                    id: id.to_string(),
                    tags: vec![rm_tag.to_string()],
                    actor: OMITTED_ACTOR.to_string(),
                },
            ),
        ]
    };

    // 1. system:maintenance over POST /api/v1/commit (no Rbac installed).
    let maint_denied: &[(&str, Option<&str>)] = &[
        ("tok-bob", None),
        ("tok-carol", None),
        ("tok-dave", None),
        ("tok-alice", Some("request")),
        ("tok-lead", None),
        ("tok-worker", None),
        ("tok-alice-lead", None),
    ];
    for &(tok, prov) in maint_denied {
        for target in [MAINT, " system:maintenance "] {
            for (op_name, op) in make_ops(
                target,
                &["message", "channel:intake"],
                json!({ "mode": "draining" }),
                json!({ "mode": "draining" }),
                "maintenance",
            ) {
                let pre = if op_name == "PatchNode" {
                    vec![Precondition::NodeVersion {
                        id: target.into(),
                        expected: 0,
                    }]
                } else {
                    vec![]
                };
                let resp = post_commit(tok, None, pre, vec![op], prov).await.unwrap();
                assert_opaque_403(
                    resp,
                    false,
                    &[MAINT],
                    &format!("maint absent {tok} {op_name} {target:?}"),
                )
                .await;
            }
        }
    }
    assert!(!is_store_maintenance_draining(&store));

    // Active Owner sets draining; denied callers cannot flip draining -> live; Member/lead can read.
    let resp = post_commit(
        "tok-alice",
        None,
        vec![Precondition::NodeVersion {
            id: MAINT.into(),
            expected: 0,
        }],
        vec![CommitOp::PutNode {
            id: Some(MAINT.into()),
            tags: vec!["state".into(), "maintenance".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "mode": "draining", "updated_at_ms": 1 }),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "owner creates system:maintenance");
    assert!(is_store_maintenance_draining(&store));

    for &(tok, prov) in maint_denied {
        for (op_name, op) in make_ops(
            MAINT,
            &["state", "maintenance"],
            json!({ "mode": "live" }),
            json!({ "mode": "live" }),
            "maintenance",
        ) {
            let resp = post_commit(tok, None, vec![], vec![op], prov).await.unwrap();
            assert_opaque_403(resp, false, &[MAINT], &format!("maint present {tok} {op_name}"))
                .await;
        }
    }
    assert!(is_store_maintenance_draining(&store));

    let read_maint = ReadRequest::Read {
        read: StoreRead::Node { id: MAINT.into() },
        opts: ReadProjectionOpts::default(),
    };
    for tok in ["tok-alice", "tok-bob", "tok-carol", "tok-lead", "tok-worker"] {
        let resp = http
            .post(format!("{base}/api/v1/read"))
            .bearer_auth(tok)
            .json(&read_maint)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "read system:maintenance {tok}");
    }

    let resp = post_commit(
        "tok-alice",
        None,
        vec![Precondition::NodeVersion {
            id: MAINT.into(),
            expected: 1,
        }],
        vec![CommitOp::PatchNode {
            id: MAINT.into(),
            patch: json!({ "mode": "live", "updated_at_ms": 2 }),
            actor: OMITTED_ACTOR.into(),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "owner clears system:maintenance");
    assert!(!is_store_maintenance_draining(&store));

    // 2. system:host_seal_key over POST /api/v1/commit: absent vs. present identical opaque 403,
    //    including multi-Owner OMITTED_ACTOR swap and agent:lead carrying a ScopeToken.
    let mint_resp = http
        .post(format!("{base}/api/v1/scope-tokens"))
        .bearer_auth("tok-alice")
        .json(&json!({
            "actor": "agent:lead",
            "read_scopes": ["default"],
            "write_scopes": ["default"],
            "expires_at_ms": epoch_now_ms() + 60_000,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_resp.status(), StatusCode::OK, "mint default scope token for agent:lead");
    let lead_scope: ScopeTokenResponse = mint_resp.json().await.unwrap();

    let seal_denied = [
        "tok-alice",
        "tok-alice2",
        "tok-bob",
        "tok-carol",
        "tok-dave",
        "tok-worker",
        "tok-alice-lead",
    ];
    for tok in seal_denied {
        for target in [SEAL, " system:host_seal_key "] {
            for (op_name, op) in make_ops(
                target,
                &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                json!({ "key_id": "squat" }),
                json!({ "key_id": "squat" }),
                "visibility:owner_only",
            ) {
                for pre in [
                    vec![],
                    vec![Precondition::NodeVersion {
                        id: target.into(),
                        expected: 0,
                    }],
                ] {
                    let resp = post_commit(tok, None, pre, vec![op.clone()], None)
                        .await
                        .unwrap();
                    assert_opaque_403(
                        resp,
                        false,
                        &[SEAL, "agent:lead"],
                        &format!("seal absent {tok} {op_name} {target:?}"),
                    )
                    .await;
                }
            }
        }
    }
    for (op_name, op) in make_ops(
        SEAL,
        &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
        json!({ "key_id": "scoped" }),
        json!({ "key_id": "scoped" }),
        "visibility:owner_only",
    ) {
        let resp = post_commit("tok-lead", Some(lead_scope.token.clone()), vec![], vec![op], None)
            .await
            .unwrap();
        assert_opaque_403(resp, false, &[SEAL], &format!("seal absent scoped lead {op_name}"))
            .await;
    }
    assert!(store.node_get(SEAL).unwrap().is_none());

    // Unscoped agent:lead cannot omit visibility:owner_only, can publish v1.
    let bad_put = post_commit(
        "tok-lead",
        None,
        vec![],
        vec![CommitOp::PutNode {
            id: Some(SEAL.into()),
            tags: vec!["kind:system".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "key_id": "k0", "visibility": "owner_only" }),
        }],
        None,
    )
    .await
    .unwrap();
    assert_opaque_403(bad_put, false, &[SEAL], "lead body-only owner_only").await;

    let pub_v1 = post_commit(
        "tok-lead",
        None,
        vec![Precondition::NodeVersion {
            id: SEAL.into(),
            expected: 0,
        }],
        vec![CommitOp::PutNode {
            id: Some(SEAL.into()),
            tags: vec![
                "kind:system".into(),
                "kind:host_seal_key".into(),
                "visibility:owner_only".into(),
            ],
            owner: "agent:lead".into(),
            body: json!({ "key_id": "k1" }),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(pub_v1.status(), StatusCode::OK, "lead publishes v1");

    for tok in seal_denied {
        for target in [SEAL, " system:host_seal_key "] {
            for (op_name, op) in make_ops(
                target,
                &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                json!({ "key_id": "swap" }),
                json!({ "key_id": "swap" }),
                "visibility:owner_only",
            ) {
                let resp = post_commit(tok, None, vec![], vec![op], None).await.unwrap();
                assert_opaque_403(
                    resp,
                    false,
                    &[SEAL, "agent:lead"],
                    &format!("seal present {tok} {op_name} {target:?}"),
                )
                .await;
            }
        }
    }
    for (op_name, op) in make_ops(
        SEAL,
        &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
        json!({ "key_id": "scoped-swap" }),
        json!({ "key_id": "scoped-swap" }),
        "kind:system",
    ) {
        let resp = post_commit("tok-lead", Some(lead_scope.token.clone()), vec![], vec![op], None)
            .await
            .unwrap();
        assert_opaque_403(resp, false, &[SEAL], &format!("seal present scoped lead {op_name}"))
            .await;
    }

    // Unscoped agent:lead CAS-rotates v2, patches v3, deletes, and writes system:cloud_health.
    let rot_v2 = post_commit(
        "tok-lead",
        None,
        vec![Precondition::NodeVersion {
            id: SEAL.into(),
            expected: 1,
        }],
        vec![CommitOp::PutNode {
            id: Some(SEAL.into()),
            tags: vec!["kind:system".into(), "visibility:owner_only".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "key_id": "k2" }),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(rot_v2.status(), StatusCode::OK, "lead rotates v2");
    let patch_v3 = post_commit(
        "tok-lead",
        None,
        vec![Precondition::NodeVersion {
            id: SEAL.into(),
            expected: 2,
        }],
        vec![CommitOp::PatchNode {
            id: SEAL.into(),
            patch: json!({ "expires_at_ms": 1234 }),
            actor: OMITTED_ACTOR.into(),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(patch_v3.status(), StatusCode::OK, "lead patches v3");
    let del = post_commit(
        "tok-lead",
        None,
        vec![],
        vec![CommitOp::DeleteNode {
            id: SEAL.into(),
            actor: OMITTED_ACTOR.into(),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(del.status(), StatusCode::OK, "lead deletes seal key");

    let health = post_commit(
        "tok-lead",
        None,
        vec![],
        vec![CommitOp::PutNode {
            id: Some("system:cloud_health".into()),
            tags: vec!["kind:system".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "ok": true }),
        }],
        None,
    )
    .await
    .unwrap();
    assert_eq!(health.status(), StatusCode::OK, "lead writes system:cloud_health");

    handle.shutdown().await.unwrap();
}

mod ambient_sso_csrf_and_cors {
    use super::*;
    use impromptu_store::{Caller, StoreReadResult};
    use impromptu_store_http::SESSION_COOKIE_NAME;
    use reqwest::header::{HeaderMap as ReqHeaderMap, HeaderName, HeaderValue};
    use std::collections::BTreeSet;

    const ALLOWED_ORIGINS: [&str; 2] = ["https://app.example.com", "capacitor://localhost"];
    const PROXY_HDR: &str = "x-auth-request-email";
    const PROXY_HOST: &str = "imp.tail.ts.net";
    const PROXY_ORIGIN: &str = "https://imp.tail.ts.net";

    fn member_status(backend: &MemoryBackend, principal: &str) -> Option<String> {
        let res = backend
            .read(StoreRead::TableGet {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
            })
            .unwrap();
        match res {
            StoreReadResult::TableRow(Some(row)) => match row.columns.get("status") {
                Some(SqlVal::Text(s)) => Some(s.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn node_exists(backend: &MemoryBackend, id: &str) -> bool {
        let res = backend.read(StoreRead::Node { id: id.into() }).unwrap();
        matches!(res, StoreReadResult::Node(Some(_)))
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn pairing_count(dev: &DeviceAuthStore) -> usize {
        if !dev.db_path().exists() {
            return 0;
        }
        let db: Value = serde_json::from_slice(&std::fs::read(dev.db_path()).unwrap()).unwrap();
        db["pairings"].as_array().unwrap().len()
    }

    fn assert_no_cors(headers: &ReqHeaderMap, ctx: &str) {
        for name in [
            "access-control-allow-origin",
            "access-control-expose-headers",
            "access-control-allow-credentials",
        ] {
            assert!(
                headers.get(name).is_none(),
                "{ctx}: unexpected {name}={:?}",
                headers.get(name)
            );
        }
    }

    fn assert_bearer_cors(headers: &ReqHeaderMap, origin: &str, ctx: &str) {
        assert_eq!(
            headers
                .get("access-control-allow-origin")
                .and_then(|v| v.to_str().ok()),
            Some(origin),
            "{ctx}: missing ACAO"
        );
        assert!(
            headers.get("access-control-expose-headers").is_some(),
            "{ctx}: missing ACEH"
        );
        assert!(
            headers.get("access-control-allow-credentials").is_none(),
            "{ctx}: unexpected ACAC"
        );
    }

    fn raw_header_val<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
        raw_headers
            .split("\r\n")
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(name))
            .map(|(_, v)| v.trim())
    }

    async fn assert_ambient_csrf_403(resp: reqwest::Response, ctx: &str) {
        let status = resp.status();
        let headers = resp.headers().clone();
        let text = resp.text().await.unwrap();
        assert_eq!(status, StatusCode::FORBIDDEN, "{ctx}: body={text}");
        assert_no_cors(&headers, ctx);
        let body: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{ctx}: invalid json ({e}): {text}"));
        assert_eq!(body["code"], "E_PERMISSION_DENIED", "{ctx}: body={body}");
        let err = body["error"].as_str().unwrap_or_default();
        assert!(
            !err.to_ascii_lowercase().contains("cookie"),
            "{ctx}: must not mention cookie: {err}"
        );
        assert!(
            matches!(
                err,
                "cross-origin ambient auth request rejected"
                    | "missing Origin header for ambient auth request"
                    | "invalid Origin header"
                    | "missing or invalid Host header"
            ),
            "{ctx}: unexpected CSRF error: {err}"
        );
    }

    #[tokio::test]
    async fn proxy_sso_enforces_csrf_withholds_cors_and_preserves_explicit_credentials() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        let serve_sock = dir.path().join("serve.sock");
        spawn_mock_tailscaled(&ts_sock);

        let backend = MemoryBackend::new();
        ensure_full_members_table(&backend);
        upsert_full_member(&backend, "human:alice", "owner", "active");
        upsert_full_member(&backend, "human:bob", "member", "active");

        let dev = DeviceAuthStore::open(&dir.path().join("auth")).unwrap();
        let auth = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
        auth.insert(
            "tok-alice",
            TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
        )
        .unwrap();
        auth.insert(
            "sess-alice",
            TokenGrant::session_cookie(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
        )
        .unwrap();

        let secret = [0x79u8; 32];
        let cfg = StoreHttpConfig {
            allow_remote: false,
            trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
            auth: AuthConfig {
                oidc: make_test_oidc_config(&issuer),
                proxy: ProxyAuthConfig {
                    enabled: true,
                    header: PROXY_HDR.into(),
                    allowed_domains: vec!["example.com".into()],
                    default_scope: DeviceScope::Full,
                },
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: serve_sock.display().to_string(),
                    tailscaled_socket: ts_sock.display().to_string(),
                    expected_daemon_uid: Some(uid),
                    allow_users: vec!["alice@example.com".into()],
                    ..Default::default()
                },
            },
            ..Default::default()
        };
        let srv = StoreHttpServer::builder(Arc::new(backend.clone()))
            .config(cfg)
            .cors_origin("https://app.example.com")
            .push_config(PushConfig {
                enabled: true,
                allowed_relays: vec![SSO_TEST_RELAY_URL.into()],
                vapid_subject: None,
            })
            .auth_backend(auth)
            .device_auth(dev.clone())
            .server_auth(StoreServerAuth::with_secret(secret, None).with_multi_user(true))
            .build()
            .unwrap();
        let tcp_h = srv
            .clone()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let unix_h = srv
            .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
            .unwrap();
        let base = tcp_h.base_url();

        let store = Store::from_backend(Arc::new(backend.clone()));
        let scope_before = store
            .create_scope(&Caller::new("human:alice"), "proj-proxy", "human:alice")
            .unwrap();
        let reg = http
            .post(format!("{base}/api/v1/relay/clients"))
            .bearer_auth("tok-alice")
            .json(&json!({ "tab_id": "tab-proxy", "visible": true, "view": "/inbox" }))
            .send()
            .await
            .unwrap();
        assert_eq!(reg.status(), StatusCode::OK);
        let mut relay_sse = http
            .get(format!("{base}/api/v1/relay/events?tab_id=tab-proxy"))
            .bearer_auth("tok-alice")
            .send()
            .await
            .unwrap();
        assert_eq!(relay_sse.status(), StatusCode::OK);

        let blob_payload = "csrf-proxy-blob-payload";
        let blob_sha = sha256_hex(blob_payload.as_bytes());
        let push_body = json!({
            "id": "sub-csrf-proxy",
            "transport": "relay",
            "relay_url": SSO_TEST_RELAY_URL,
            "relay_token": "csrf-relay-tok",
            "route_id": "csrf-route",
            "mode": "wake",
        })
        .to_string();
        let relay_body = json!({
            "tab_id": "tab-proxy",
            "tool": "ui.click",
            "args": {},
            "timeout_ms": 50,
        })
        .to_string();

        let bad_cases: &[(&str, &[(&str, &str)])] = &[
            ("evil-origin", &[("origin", "https://evil.example")]),
            ("app-origin", &[("origin", "https://app.example.com")]),
            ("capacitor-origin", &[("origin", "capacitor://localhost")]),
            (
                "android-origin",
                &[("origin", "https://appassets.androidplatform.net")],
            ),
            ("null-origin", &[("origin", "null")]),
            (
                "dup-origin",
                &[("origin", PROXY_ORIGIN), ("origin", PROXY_ORIGIN)],
            ),
            (
                "malformed-origin",
                &[("origin", "https://imp.tail.ts.net/path")],
            ),
            ("scheme-downgrade", &[("origin", "http://imp.tail.ts.net")]),
            (
                "sfs-cross-site-matching-origin",
                &[("origin", PROXY_ORIGIN), ("sec-fetch-site", "cross-site")],
            ),
            (
                "sfs-same-site-matching-origin",
                &[("origin", PROXY_ORIGIN), ("sec-fetch-site", "same-site")],
            ),
            (
                "dup-sfs",
                &[
                    ("origin", PROXY_ORIGIN),
                    ("sec-fetch-site", "same-origin"),
                    ("sec-fetch-site", "same-origin"),
                ],
            ),
            (
                "malformed-sfs",
                &[("origin", PROXY_ORIGIN), ("sec-fetch-site", "bogus")],
            ),
            (
                "sfs-same-origin-cross-origin",
                &[
                    ("origin", "https://evil.example"),
                    ("sec-fetch-site", "same-origin"),
                ],
            ),
            ("sfs-none-no-origin", &[("sec-fetch-site", "none")]),
            ("missing-both", &[]),
        ];

        let targets: [(&str, Option<&str>, &str); 7] = [
            ("/api/v1/members/human:bob/revoke", None, ""),
            ("/api/v1/scopes/proj-proxy/epoch", None, ""),
            ("/api/v1/relay/call", Some("text/plain"), &relay_body),
            ("/api/push/subscriptions", Some("text/plain"), &push_body),
            ("/api/v1/blobs", Some("text/plain"), blob_payload),
            ("/api/auth/pair/start", None, ""),
            ("/api/auth/pair/start", Some("text/plain"), "{}"),
        ];

        for (case_name, extra) in bad_cases {
            for (path, ct, body) in targets {
                let mut hdrs = ReqHeaderMap::new();
                hdrs.insert(PROXY_HDR, HeaderValue::from_static("alice@example.com"));
                hdrs.insert("x-forwarded-proto", HeaderValue::from_static("https"));
                hdrs.insert("x-forwarded-host", HeaderValue::from_static(PROXY_HOST));
                for (k, v) in *extra {
                    hdrs.append(
                        HeaderName::from_bytes(k.as_bytes()).unwrap(),
                        HeaderValue::from_str(v).unwrap(),
                    );
                }
                if let Some(ct_val) = ct {
                    hdrs.insert("content-type", HeaderValue::from_str(ct_val).unwrap());
                }
                let resp = http
                    .post(format!("{base}{path}"))
                    .headers(hdrs)
                    .body(body.to_string())
                    .send()
                    .await
                    .unwrap();
                assert_ambient_csrf_403(resp, &format!("proxy {case_name} {path}")).await;
            }
        }

        // Non-UTF-8 Sec-Fetch-Site is rejected 403 with zero CORS headers.
        let mut bad_utf8_hdrs = ReqHeaderMap::new();
        bad_utf8_hdrs.insert(PROXY_HDR, HeaderValue::from_static("alice@example.com"));
        bad_utf8_hdrs.insert(
            "origin",
            HeaderValue::from_static("https://app.example.com"),
        );
        bad_utf8_hdrs.insert("sec-fetch-site", HeaderValue::from_bytes(b"\xff").unwrap());
        let bad_utf8 = http
            .post(format!("{base}/api/v1/members/human:bob/revoke"))
            .headers(bad_utf8_hdrs)
            .send()
            .await
            .unwrap();
        assert_eq!(bad_utf8.status(), StatusCode::FORBIDDEN);
        assert_no_cors(bad_utf8.headers(), "proxy bad-utf8 sfs");

        // Zero side effects across all six endpoints.
        assert_eq!(member_status(&backend, "human:bob").as_deref(), Some("active"));
        assert_eq!(
            store.get_scope("proj-proxy").unwrap().unwrap().epoch,
            scope_before.epoch
        );
        assert!(!node_exists(&backend, &format!("blob:{blob_sha}")));
        assert!(!blob_file_exists(&backend, &blob_sha));
        assert_eq!(pairing_count(&dev), 0);
        let subs: Value = http
            .get(format!("{base}/api/push/subscriptions"))
            .bearer_auth("tok-alice")
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(subs["subscriptions"], json!([]));
        let relay_chunk = tokio::time::timeout(Duration::from_millis(80), relay_sse.chunk()).await;
        if let Ok(Ok(Some(bytes))) = relay_chunk {
            let txt = String::from_utf8_lossy(&bytes);
            assert!(
                !txt.contains("ui.click"),
                "relay call leaked to SSE: {txt}"
            );
        }

        // Same-origin proxy POSTs succeed (local base, default :443, X-Forwarded-Host, Sec-Fetch-Site).
        let read_head = ReadRequest::Read {
            read: StoreRead::HeadSeq,
            opts: ReadProjectionOpts::default(),
        };
        let read_body = serde_json::to_string(&read_head).unwrap();
        for (label, extra) in [
            ("local-base", vec![("origin", base.as_str())]),
            (
                "xfh-exact",
                vec![
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", PROXY_HOST),
                    ("origin", PROXY_ORIGIN),
                ],
            ),
            (
                "xfh-default-443",
                vec![
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", "imp.tail.ts.net:443"),
                    ("origin", "https://imp.tail.ts.net:443"),
                ],
            ),
            (
                "xfh-origin-443",
                vec![
                    ("x-forwarded-proto", "https"),
                    ("x-forwarded-host", PROXY_HOST),
                    ("origin", "https://imp.tail.ts.net:443"),
                ],
            ),
            (
                "sfs-same-origin",
                vec![("sec-fetch-site", "same-origin")],
            ),
        ] {
            let mut req = http
                .post(format!("{base}/api/v1/read"))
                .header(PROXY_HDR, "alice@example.com")
                .json(&read_head);
            for (k, v) in extra {
                req = req.header(k, v);
            }
            let resp = req.send().await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "proxy ok {label}");
            assert_no_cors(resp.headers(), &format!("proxy ok {label}"));
        }

        // Safe GET without Origin and with mismatched/allowlisted Origin returns 200 (colocated
        // parity), keeps transport="bearer", and withholds CORS on 2xx and 4xx when proxy header
        // is present.
        let plain_get = http
            .get(format!("{base}/api/auth/status"))
            .header(PROXY_HDR, "alice@example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(plain_get.status(), StatusCode::OK);
        assert_no_cors(plain_get.headers(), "proxy plain GET");
        let plain_json: Value = plain_get.json().await.unwrap();
        assert_eq!(plain_json["transport"], "bearer");

        let colocated_get = http
            .get(format!("{base}/api/auth/status"))
            .header(PROXY_HDR, "alice@example.com")
            .header("origin", "https://ui.example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(colocated_get.status(), StatusCode::OK);
        assert_no_cors(colocated_get.headers(), "proxy colocated mismatched GET");

        for origin in ALLOWED_ORIGINS {
            let ok_get = http
                .get(format!("{base}/api/auth/status"))
                .header(PROXY_HDR, "alice@example.com")
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(ok_get.status(), StatusCode::OK, "proxy GET {origin}");
            assert_no_cors(ok_get.headers(), &format!("proxy GET 200 {origin}"));

            let ok_head = http
                .head(format!("{base}/api/auth/status"))
                .header(PROXY_HDR, "alice@example.com")
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(ok_head.status(), StatusCode::OK, "proxy HEAD {origin}");
            assert_no_cors(ok_head.headers(), &format!("proxy HEAD 200 {origin}"));

            let bad_id = http
                .get(format!("{base}/api/auth/status"))
                .header(PROXY_HDR, "alice@evil.example")
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(bad_id.status(), StatusCode::FORBIDDEN);
            assert_no_cors(bad_id.headers(), &format!("proxy 403 invalid id {origin}"));
            assert_eq!(
                bad_id.json::<Value>().await.unwrap()["error"],
                "invalid proxy identity principal"
            );

            let unlisted = http
                .get(format!("{base}/api/auth/status"))
                .header(PROXY_HDR, "eve@example.com")
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_no_cors(
                unlisted.headers(),
                &format!("proxy 403 not_active_member {origin}"),
            );
            assert_not_active_member_403(unlisted, &format!("proxy unlisted {origin}")).await;

            let mut dup_proxy = ReqHeaderMap::new();
            dup_proxy.append(PROXY_HDR, HeaderValue::from_static("alice@example.com"));
            dup_proxy.append(PROXY_HDR, HeaderValue::from_static("bob@example.com"));
            let dup_resp = http
                .get(format!("{base}/api/auth/status"))
                .headers(dup_proxy)
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(dup_resp.status(), StatusCode::UNAUTHORIZED);
            assert_no_cors(dup_resp.headers(), &format!("proxy 401 dup hdr {origin}"));

            // Missing proxy header stays 401 (not 403 on POST) and retains ACAO.
            let no_hdr_get = http
                .get(format!("{base}/api/auth/status"))
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(no_hdr_get.status(), StatusCode::UNAUTHORIZED);
            assert_bearer_cors(no_hdr_get.headers(), origin, &format!("no hdr GET {origin}"));

            let no_hdr_post = http
                .post(format!("{base}/api/v1/blobs"))
                .header("origin", origin)
                .header("content-type", "text/plain")
                .body("x")
                .send()
                .await
                .unwrap();
            assert_eq!(no_hdr_post.status(), StatusCode::UNAUTHORIZED);
            assert_bearer_cors(
                no_hdr_post.headers(),
                origin,
                &format!("no hdr POST {origin}"),
            );

            // Public GET /api/hello and OPTIONS preflight keep ACAO.
            let hello = http
                .get(format!("{base}/api/hello"))
                .header(PROXY_HDR, "alice@example.com")
                .header("origin", origin)
                .send()
                .await
                .unwrap();
            assert_eq!(hello.status(), StatusCode::OK);
            assert_bearer_cors(hello.headers(), origin, &format!("proxy hello {origin}"));

            let preflight = http
                .request(reqwest::Method::OPTIONS, format!("{base}/api/v1/read"))
                .header("origin", origin)
                .header("access-control-request-method", "POST")
                .header(
                    "access-control-request-headers",
                    "authorization, content-type",
                )
                .send()
                .await
                .unwrap();
            assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
            assert_eq!(
                preflight
                    .headers()
                    .get("access-control-allow-origin")
                    .and_then(|v| v.to_str().ok()),
                Some(origin)
            );
            assert!(preflight
                .headers()
                .get("access-control-allow-credentials")
                .is_none());
        }

        // POST without proxy header and without Origin stays 401 (not 403).
        let bare_post = http
            .post(format!("{base}/api/v1/members/human:bob/revoke"))
            .send()
            .await
            .unwrap();
        assert_eq!(bare_post.status(), StatusCode::UNAUTHORIZED);

        // Cookie CSRF keeps exact legacy messages.
        let cookie_missing = http
            .post(format!("{base}/api/v1/read"))
            .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-alice"))
            .json(&read_head)
            .send()
            .await
            .unwrap();
        assert_eq!(cookie_missing.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            cookie_missing.json::<Value>().await.unwrap()["error"],
            "missing Origin header for cookie request"
        );
        let cookie_cross = http
            .post(format!("{base}/api/v1/read"))
            .header("cookie", format!("{SESSION_COOKIE_NAME}=sess-alice"))
            .header("origin", "https://app.example.com")
            .json(&read_head)
            .send()
            .await
            .unwrap();
        assert_eq!(cookie_cross.status(), StatusCode::FORBIDDEN);
        assert_no_cors(cookie_cross.headers(), "cookie cross POST");
        assert_eq!(
            cookie_cross.json::<Value>().await.unwrap()["error"],
            "cross-origin cookie request rejected"
        );

        // Explicit Authorization: Bearer (static, is_external_sso=true OIDC device Bearer, and
        // st1.* ScopeToken) alongside a trusted proxy header AND over TailscaleServeUnixListener.
        let sso_pair = mint_oidc_device_pair(&http, &base, &idp, "csrf_sso_1").await;
        let sso_rec = read_device_json(dev.db_path(), &sso_pair.device_id);
        assert_eq!(sso_rec.get("is_external_sso"), Some(&json!(true)));
        let scopes = BTreeSet::from(["proj-proxy".to_string()]);
        let scope_tok = store
            .mint_scope_token(
                &secret,
                "human:alice",
                scopes.clone(),
                scopes,
                store.now_ms() + 60_000,
            )
            .unwrap();

        for (label, tok) in [
            ("static-bearer", "tok-alice"),
            ("oidc-sso-bearer", sso_pair.access_token.as_str()),
            ("scope-token-bearer", scope_tok.as_str()),
        ] {
            let no_origin = http
                .post(format!("{base}/api/v1/read"))
                .bearer_auth(tok)
                .header(PROXY_HDR, "alice@example.com")
                .json(&read_head)
                .send()
                .await
                .unwrap();
            assert_eq!(no_origin.status(), StatusCode::OK, "proxy {label} no-origin");

            let (u_st, _, u_body) = send_raw_unix_http_full(
                &serve_sock,
                &format!(
                    "POST /api/v1/read HTTP/1.1\r\nHost: {PROXY_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.0.1\r\nAuthorization: Bearer {tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                    read_body.len()
                ),
            )
            .await;
            assert_eq!(u_st, 200, "unix {label} no-origin: {u_body}");

            for origin in ALLOWED_ORIGINS {
                let cors_resp = http
                    .post(format!("{base}/api/v1/read"))
                    .bearer_auth(tok)
                    .header(PROXY_HDR, "alice@example.com")
                    .header("origin", origin)
                    .header("sec-fetch-site", "cross-site")
                    .json(&read_head)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(cors_resp.status(), StatusCode::OK, "proxy {label} {origin}");
                assert_bearer_cors(
                    cors_resp.headers(),
                    origin,
                    &format!("proxy {label} {origin}"),
                );

                let (st, raw_hdrs, body) = send_raw_unix_http_full(
                    &serve_sock,
                    &format!(
                        "POST /api/v1/read HTTP/1.1\r\nHost: {PROXY_HOST}\r\nX-Forwarded-Proto: https\r\nX-Forwarded-For: 100.64.0.1\r\nAuthorization: Bearer {tok}\r\nOrigin: {origin}\r\nSec-Fetch-Site: cross-site\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{read_body}",
                        read_body.len()
                    ),
                )
                .await;
                assert_eq!(st, 200, "unix {label} {origin}: {body}");
                assert_eq!(
                    raw_header_val(&raw_hdrs, "access-control-allow-origin"),
                    Some(origin),
                    "unix {label} {origin} ACAO"
                );
                assert!(
                    raw_header_val(&raw_hdrs, "access-control-expose-headers").is_some(),
                    "unix {label} {origin} ACEH"
                );
                assert!(
                    raw_header_val(&raw_hdrs, "access-control-allow-credentials").is_none(),
                    "unix {label} {origin} ACAC"
                );
            }
        }

        // Standalone x-impromptu-scope-token (without Tailscale/proxy) keeps Origin-less POST
        // and ACAO/ACEH for allowed origins.
        let standalone_h = StoreHttpServer::builder(Arc::new(backend.clone()))
            .cors_origin("https://app.example.com")
            .server_auth(StoreServerAuth::with_secret(secret, None).with_multi_user(true))
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let s_base = standalone_h.base_url();
        let st_no_origin = http
            .post(format!("{s_base}/api/v1/read"))
            .header(SCOPE_TOKEN_HEADER, scope_tok.as_str())
            .json(&read_head)
            .send()
            .await
            .unwrap();
        assert_eq!(st_no_origin.status(), StatusCode::OK);
        for origin in ALLOWED_ORIGINS {
            let st_cors = http
                .post(format!("{s_base}/api/v1/read"))
                .header(SCOPE_TOKEN_HEADER, scope_tok.as_str())
                .header("origin", origin)
                .header("sec-fetch-site", "cross-site")
                .json(&read_head)
                .send()
                .await
                .unwrap();
            assert_eq!(st_cors.status(), StatusCode::OK);
            assert_bearer_cors(
                st_cors.headers(),
                origin,
                &format!("standalone scope token {origin}"),
            );
        }

        standalone_h.shutdown().await.unwrap();
        unix_h.shutdown().await.unwrap();
        tcp_h.shutdown().await.unwrap();
    }
}

mod oidc_revocation_and_chain_isolation {
    use super::*;
    use impromptu_store::mint_store_auth_token;
    use impromptu_store_http::{
        AuthBackend, HmacTokenAuthBackend, SCOPED_TOKENS_DB_FILENAME, SESSION_COOKIE_NAME,
    };
    use reqwest::header::{self, HeaderMap as ReqHeaderMap, HeaderValue};
    use std::collections::{BTreeMap, BTreeSet};

    fn full_member_values(principal: &str, role: &str, status: &str) -> BTreeMap<String, SqlVal> {
        let now_ms = epoch_now_ms();
        BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Text(principal.into())),
            ("joined_at_ms".into(), SqlVal::Int(now_ms)),
            ("updated_at_ms".into(), SqlVal::Int(now_ms)),
        ])
    }

    fn query_param(url: &str, key: &str) -> String {
        let query = url.split_once('?').expect("query string").1;
        query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| *k == key)
            .unwrap_or_else(|| panic!("missing query param {key} in {url}"))
            .1
            .to_string()
    }

    async fn run_oidc_callback_as(
        http: &Client,
        idp: &MockIdpState,
        start_url: &str,
        username: &str,
    ) -> reqwest::Response {
        let start = http.get(start_url).send().await.unwrap();
        assert_eq!(start.status(), StatusCode::FOUND, "start {start_url}");
        let state_cookie = start
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|s| s.starts_with("imp_oidc_state="))
            .expect("imp_oidc_state cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let authz_url = start
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cb_url = http
            .get(&authz_url)
            .send()
            .await
            .unwrap()
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let code = query_param(&cb_url, "code");
        {
            let mut codes = idp.codes.lock().unwrap();
            let rec = codes.get_mut(&code).expect("issued mock auth code");
            rec.preferred_username = username.to_string();
            rec.email = format!("{username}@example.com");
        }
        http.get(&cb_url)
            .header(header::COOKIE, &state_cookie)
            .send()
            .await
            .unwrap()
    }

    pub(super) async fn mint_oidc_cookie_as(
        http: &Client,
        base: &str,
        idp: &MockIdpState,
        username: &str,
    ) -> (String, String) {
        let cb = run_oidc_callback_as(
            http,
            idp,
            &format!("{base}/api/auth/oidc/start"),
            username,
        )
        .await;
        assert_eq!(cb.status(), StatusCode::OK, "oidc callback for {username}");
        let cookie = extract_session_cookie(&cb);
        let raw = cookie
            .strip_prefix(&format!("{SESSION_COOKIE_NAME}="))
            .unwrap()
            .to_string();
        let body: Value = cb.json().await.unwrap();
        assert_eq!(body["principal"], format!("human:{username}"));
        (cookie, raw)
    }

    async fn mint_oidc_mobile_code_as(
        http: &Client,
        base: &str,
        idp: &MockIdpState,
        username: &str,
        verifier: &str,
    ) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let start_url = format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256"
        );
        let cb = run_oidc_callback_as(http, idp, &start_url, username).await;
        assert_eq!(cb.status(), StatusCode::FOUND, "mobile handoff for {username}");
        let loc = cb.headers().get(header::LOCATION).unwrap().to_str().unwrap();
        query_param(loc, "code")
    }

    async fn exchange_mobile_code(
        http: &Client,
        base: &str,
        code: &str,
        verifier: &str,
    ) -> reqwest::Response {
        http.post(format!("{base}/api/auth/oidc/exchange"))
            .json(&json!({
                "code": code,
                "code_verifier": verifier,
                "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
                "device_label": "Phone",
                "platform": "ios",
            }))
            .send()
            .await
            .unwrap()
    }

    async fn mint_oidc_bearer_as(
        http: &Client,
        base: &str,
        idp: &MockIdpState,
        username: &str,
        code_name: &str,
    ) -> String {
        let verifier = "b".repeat(48);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        idp.codes.lock().unwrap().insert(
            code_name.to_string(),
            MockAuthCode {
                redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
                code_challenge: challenge,
                nonce: None,
                sub: None,
                email: format!("{username}@example.com"),
                preferred_username: username.to_string(),
                groups: vec!["eng".into()],
            },
        );
        let resp = exchange_mobile_code(http, base, code_name, &verifier).await;
        assert_eq!(resp.status(), StatusCode::OK, "oidc bearer for {username}");
        let body: Value = resp.json().await.unwrap();
        body["access_token"].as_str().unwrap().to_string()
    }

    async fn assert_revoked_401(resp: reqwest::Response, ctx: &str) {
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{ctx}: status");
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["error"], "credential revoked", "{ctx}: body={body}");
    }

    async fn assert_sse_stays_open(resp: &mut reqwest::Response, ctx: &str) {
        let res = tokio::time::timeout(Duration::from_millis(250), async {
            while let Some(chunk) = resp.chunk().await.unwrap() {
                let _ = chunk;
            }
        })
        .await;
        assert!(res.is_err(), "SSE stream unexpectedly closed: {ctx}");
    }

    async fn status_with_cookie(http: &Client, base: &str, cookie: &str) -> reqwest::Response {
        http.get(format!("{base}/api/auth/status"))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .unwrap()
    }

    async fn status_with_bearer(http: &Client, base: &str, token: &str) -> reqwest::Response {
        http.get(format!("{base}/api/auth/status"))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
    }

    pub(super) async fn spawn_slow_poll_server(
        backend: Arc<dyn StoreBackend>,
        auth_backend: Arc<dyn AuthBackend>,
        dev: Option<&DeviceAuthStore>,
        issuer: Option<&str>,
        server_mu: bool,
        auth_dir: Option<&std::path::Path>,
    ) -> StoreHttpHandle {
        let oidc = issuer.map_or_else(OidcAuthConfig::default, make_test_oidc_config);
        let cfg = StoreHttpConfig {
            sse_revocation_poll_ms: 60_000,
            sse_heartbeat_ms: 100,
            auth: AuthConfig {
                oidc,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut builder = StoreHttpServer::builder(backend)
            .config(cfg)
            .server_auth(StoreServerAuth::with_secret([0x71u8; 32], None).with_multi_user(server_mu))
            .auth_backend(auth_backend);
        if let Some(d) = dev {
            builder = builder.device_auth(d.clone());
        }
        if let Some(dir) = auth_dir {
            builder = builder.auth_dir(dir);
        }
        builder
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap()
    }

    #[tokio::test]
    async fn ec1_ec2_oidc_logout_revokes_cookie_and_bearer_with_chain_isolation() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let primary_opaque = URL_SAFE_NO_PAD.encode([0x33u8; 32]);

        for with_device_auth in [false, true] {
            let ctx = format!("dev={with_device_auth}");
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "member", "active");

            let dir = with_device_auth.then(|| tempfile::tempdir().unwrap());
            let dev = dir.as_ref().map(|d| DeviceAuthStore::open(d.path()).unwrap());
            let inst = dev.as_ref().map_or("inst_oidc_logout", DeviceAuthStore::instance_id);
            let primary = Arc::new(DigestTokenAuthBackend::new(inst));
            let pri_sid = primary
                .insert(
                    &primary_opaque,
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            assert_eq!(pri_sid, "sess_1");

            let handle = spawn_slow_poll_server(
                Arc::new(backend),
                primary.clone(),
                dev.as_ref(),
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();

            // First OIDC cookie gets sess_1, colliding with primary sess_1.
            let (bob_cookie, bob_raw) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            let mut pri_sse = open_sse(&http, &base, &primary_opaque).await;
            let bob_sse = open_sse_with_cookie(&http, &base, &bob_cookie).await;

            // Cross-origin logout is rejected 403 and leaves the OIDC cookie active.
            let xorigin = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, "https://evil.example.com")
                .send()
                .await
                .unwrap();
            assert_eq!(xorigin.status(), StatusCode::FORBIDDEN, "{ctx} cross-origin");
            assert_eq!(
                status_with_cookie(&http, &base, &bob_cookie).await.status(),
                StatusCode::OK,
                "{ctx} cookie stays active after 403"
            );

            // Presenting an OIDC cookie value as Bearer does not revoke it.
            let wrong_tx = http
                .post(format!("{base}/api/auth/logout"))
                .bearer_auth(&bob_raw)
                .send()
                .await
                .unwrap();
            assert_eq!(wrong_tx.status(), StatusCode::OK, "{ctx} cookie-as-bearer");
            assert_eq!(
                status_with_cookie(&http, &base, &bob_cookie).await.status(),
                StatusCode::OK,
                "{ctx} cookie-as-bearer must not revoke"
            );

            // Presenting an opaque-shaped primary static Bearer does not revoke it.
            let pri_logout = http
                .post(format!("{base}/api/auth/logout"))
                .bearer_auth(&primary_opaque)
                .send()
                .await
                .unwrap();
            assert_eq!(pri_logout.status(), StatusCode::OK, "{ctx} primary bearer logout");
            assert_eq!(
                status_with_bearer(&http, &base, &primary_opaque).await.status(),
                StatusCode::OK,
                "{ctx} primary static bearer untouched"
            );

            // Same-origin logout revokes OIDC sess_1 cookie and closes only its SSE stream.
            let out = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &bob_cookie)
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap();
            assert_eq!(out.status(), StatusCode::OK, "{ctx} logout");
            assert_revoked_401(
                status_with_cookie(&http, &base, &bob_cookie).await,
                &format!("{ctx} replay cookie"),
            )
            .await;
            assert_sse_closes(bob_sse, format!("{ctx} oidc sse")).await;
            assert_sse_stays_open(&mut pri_sse, &format!("{ctx} primary sse")).await;
            assert_eq!(
                status_with_bearer(&http, &base, &primary_opaque).await.status(),
                StatusCode::OK,
                "{ctx} primary still active"
            );

            // __Host-imp_ui_session cookie logout also revokes the OIDC session.
            let (host_cookie_orig, host_raw) =
                mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let host_cookie = format!("{HOST_SESSION_COOKIE_NAME}={host_raw}");
            assert_eq!(
                status_with_cookie(&http, &base, &host_cookie).await.status(),
                StatusCode::OK,
                "{ctx} host cookie active"
            );
            let host_out = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &host_cookie)
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap();
            assert_eq!(host_out.status(), StatusCode::OK, "{ctx} host logout");
            assert_revoked_401(
                status_with_cookie(&http, &base, &host_cookie_orig).await,
                &format!("{ctx} host replay"),
            )
            .await;

            // Malformed, non-opaque, and duplicate Authorization headers do not block cookie logout.
            for bad_auth in [
                vec!["Basic Zm9vOmJhcg=="],
                vec!["Bearer"],
                vec!["Bearer not-opaque"],
                vec!["Bearer tok-one", "Bearer tok-two"],
            ] {
                let (c, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
                let mut hdrs = ReqHeaderMap::new();
                hdrs.insert(header::COOKIE, HeaderValue::from_str(&c).unwrap());
                hdrs.insert(header::ORIGIN, HeaderValue::from_str(&base).unwrap());
                for v in &bad_auth {
                    hdrs.append(header::AUTHORIZATION, HeaderValue::from_static(v));
                }
                let resp = http
                    .post(format!("{base}/api/auth/logout"))
                    .headers(hdrs)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK, "{ctx} bad_auth={bad_auth:?}");
                assert_revoked_401(
                    status_with_cookie(&http, &base, &c).await,
                    &format!("{ctx} bad_auth={bad_auth:?}"),
                )
                .await;
            }

            if !with_device_auth {
                // OIDC Bearer from /api/auth/oidc/exchange: presenting as cookie does not revoke it;
                // cookieless Bearer logout revokes it without emitting spurious Set-Cookie.
                let oidc_bearer =
                    mint_oidc_bearer_as(&http, &base, &idp, "bob", "logout_bearer_1").await;
                let as_cookie = http
                    .post(format!("{base}/api/auth/logout"))
                    .header(header::COOKIE, format!("{SESSION_COOKIE_NAME}={oidc_bearer}"))
                    .header(header::ORIGIN, &base)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(as_cookie.status(), StatusCode::OK);
                assert_eq!(
                    status_with_bearer(&http, &base, &oidc_bearer).await.status(),
                    StatusCode::OK,
                    "bearer-as-cookie must not revoke"
                );
                // Duplicate Authorization containing the real OIDC Bearer is ignored.
                let mut dup_hdrs = ReqHeaderMap::new();
                dup_hdrs.append(
                    header::AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {oidc_bearer}")).unwrap(),
                );
                dup_hdrs.append(header::AUTHORIZATION, HeaderValue::from_static("Bearer other"));
                let dup = http
                    .post(format!("{base}/api/auth/logout"))
                    .headers(dup_hdrs)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(dup.status(), StatusCode::OK);
                assert_eq!(
                    status_with_bearer(&http, &base, &oidc_bearer).await.status(),
                    StatusCode::OK,
                    "duplicate Authorization must not revoke bearer"
                );
                let bearer_sse = open_sse(&http, &base, &oidc_bearer).await;
                let b_out = http
                    .post(format!("{base}/api/auth/logout"))
                    .bearer_auth(&oidc_bearer)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(b_out.status(), StatusCode::OK);
                assert!(
                    b_out.headers().get_all(header::SET_COOKIE).iter().next().is_none(),
                    "cookieless OIDC bearer logout must not emit Set-Cookie"
                );
                assert_revoked_401(
                    status_with_bearer(&http, &base, &oidc_bearer).await,
                    "replay oidc bearer",
                )
                .await;
                assert_sse_closes(bearer_sse, "oidc bearer sse".into()).await;
            } else {
                // Device Bearer is untouched by logout, and device_auth failure (500) still
                // revokes the OIDC session cookie.
                let ds = dev.as_ref().unwrap();
                let pair =
                    pair_standard_device(&http, &base, ds, "human:alice", DeviceScope::Owner, None)
                        .await;
                let dev_out = http
                    .post(format!("{base}/api/auth/logout"))
                    .bearer_auth(&pair.access_token)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(dev_out.status(), StatusCode::OK);
                assert_eq!(
                    status_with_bearer(&http, &base, &pair.access_token).await.status(),
                    StatusCode::OK,
                    "device_auth bearer untouched by logout"
                );

                let (fail_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
                let fail_sse = open_sse_with_cookie(&http, &base, &fail_cookie).await;
                let db_path = dir.as_ref().unwrap().path().join(DEVICES_DB_FILENAME);
                let saved_db = std::fs::read(&db_path).unwrap();
                std::fs::write(&db_path, b"not-valid-json").unwrap();
                let fail_out = http
                    .post(format!("{base}/api/auth/logout"))
                    .header(header::COOKIE, &fail_cookie)
                    .header(header::ORIGIN, &base)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(fail_out.status(), StatusCode::INTERNAL_SERVER_ERROR);
                std::fs::write(&db_path, saved_db).unwrap();
                assert_revoked_401(
                    status_with_cookie(&http, &base, &fail_cookie).await,
                    "oidc cookie revoked despite device_auth 500",
                )
                .await;
                assert_sse_closes(fail_sse, "oidc sse after device_auth 500".into()).await;
            }

            handle.shutdown().await.unwrap();
        }

        // Reverse collision: revoking primary sess_1 must not close OIDC sess_1 (same principal
        // and same Cookie transport), and HmacTokenAuthBackend primary must not mask OIDC logout.
        {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            let primary = Arc::new(DigestTokenAuthBackend::new("inst_rev_collide"));
            let pri_cookie_raw = URL_SAFE_NO_PAD.encode([0x44u8; 32]);
            let pri_sid = primary
                .insert(
                    &pri_cookie_raw,
                    TokenGrant::session_cookie(
                        Principal::parse("human:alice").unwrap(),
                        AuthScope::Owner,
                    ),
                )
                .unwrap();
            assert_eq!(pri_sid, "sess_1");
            let handle = spawn_slow_poll_server(
                Arc::new(backend),
                primary.clone(),
                None,
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();
            let (oidc_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let pri_sse = open_sse_with_cookie(
                &http,
                &base,
                &format!("{SESSION_COOKIE_NAME}={pri_cookie_raw}"),
            )
            .await;
            let mut oidc_sse = open_sse_with_cookie(&http, &base, &oidc_cookie).await;
            assert!(primary.revoke_session(&pri_sid));
            assert_sse_closes(pri_sse, "primary sess_1 revoked".into()).await;
            assert_sse_stays_open(&mut oidc_sse, "oidc sess_1 survives primary revoke").await;
            assert_eq!(
                status_with_cookie(&http, &base, &oidc_cookie).await.status(),
                StatusCode::OK
            );
            handle.shutdown().await.unwrap();
        }
        {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            let secret = [0x55u8; 32];
            let hmac = Arc::new(
                HmacTokenAuthBackend::new("inst_hmac_oidc", secret, None)
                    .with_default_scope(AuthScope::Owner),
            );
            let hmac_tok = mint_store_auth_token(&secret, None, "human:alice").unwrap();
            let handle = spawn_slow_poll_server(
                Arc::new(backend),
                hmac,
                None,
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();
            let (oidc_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let oidc_sse = open_sse_with_cookie(&http, &base, &oidc_cookie).await;
            let out = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &oidc_cookie)
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap();
            assert_eq!(out.status(), StatusCode::OK);
            assert_revoked_401(
                status_with_cookie(&http, &base, &oidc_cookie).await,
                "hmac primary oidc logout",
            )
            .await;
            assert_sse_closes(oidc_sse, "hmac primary oidc sse".into()).await;
            assert_eq!(
                status_with_bearer(&http, &base, &hmac_tok).await.status(),
                StatusCode::OK
            );
            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec3_member_revoke_cancels_oidc_prevents_resurrection_and_survives_cleanup_errors() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let verifier = "v".repeat(48);

        // 1. device_auth: None (covers OIDC cookie, OIDC Bearer, PendingMobileCode, exact
        //    RevokeMemberOutput shape, and scoped_tokens cleanup error).
        {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "member", "active");
            let auth_dir = tempfile::tempdir().unwrap();
            let primary = Arc::new(DigestTokenAuthBackend::new("inst_ec3_nodev"));
            assert_eq!(
                primary
                    .insert(
                        "tok-alice",
                        TokenGrant::bearer(
                            Principal::parse("human:alice").unwrap(),
                            AuthScope::Owner,
                        ),
                    )
                    .unwrap(),
                "sess_1"
            );
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                None,
                Some(&issuer),
                true,
                Some(auth_dir.path()),
            )
            .await;
            let base = handle.base_url();

            let (bob_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            let bob_bearer = mint_oidc_bearer_as(&http, &base, &idp, "bob", "ec3_bob_b1").await;
            let bob_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;
            let (alice_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let alice_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "alice", &verifier).await;

            // Capture baseline response for an unknown/expired/replayed mobile handoff code.
            let missing_ex =
                exchange_mobile_code(&http, &base, "missing-handoff-code", &verifier).await;
            let missing_status = missing_ex.status();
            assert!(!missing_status.is_success());
            let missing_body: Value = missing_ex.json().await.unwrap();

            let bob_sse = open_sse_with_cookie(&http, &base, &bob_cookie).await;
            let mut alice_pri_sse = open_sse(&http, &base, "tok-alice").await;
            let mut alice_oidc_sse = open_sse_with_cookie(&http, &base, &alice_cookie).await;

            let rev = http
                .post(format!("{base}/api/v1/members/human:bob/revoke"))
                .bearer_auth("tok-alice")
                .send()
                .await
                .unwrap();
            assert_eq!(rev.status(), StatusCode::OK);
            let rev_body: Value = rev.json().await.unwrap();
            let keys: BTreeSet<&str> = rev_body
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(
                keys,
                BTreeSet::from([
                    "ok",
                    "principal",
                    "revoked",
                    "revoked_devices",
                    "revoked_families",
                    "revoked_tokens",
                    "store_uid",
                    "token_epoch",
                ])
            );
            assert_eq!(rev_body["revoked_tokens"], 0, "revoked_tokens stays scoped-only");
            assert_eq!(rev_body["revoked_devices"], 0);

            assert_sse_closes(bob_sse, "ec3 bob oidc sse".into()).await;
            assert_sse_stays_open(&mut alice_pri_sse, "ec3 alice primary sse").await;
            assert_sse_stays_open(&mut alice_oidc_sse, "ec3 alice oidc sse").await;
            assert_eq!(
                status_with_cookie(&http, &base, &alice_cookie).await.status(),
                StatusCode::OK
            );
            assert_eq!(
                status_with_bearer(&http, &base, "tok-alice").await.status(),
                StatusCode::OK
            );
            assert_eq!(
                exchange_mobile_code(&http, &base, &alice_code, &verifier)
                    .await
                    .status(),
                StatusCode::OK,
                "alice pending mobile code stays valid"
            );

            // Re-activate bob: pre-revocation credentials must not resurrect; fresh login works.
            upsert_full_member(&backend, "human:bob", "member", "active");
            assert_revoked_401(
                status_with_cookie(&http, &base, &bob_cookie).await,
                "ec3 reactivated bob cookie",
            )
            .await;
            assert_revoked_401(
                status_with_bearer(&http, &base, &bob_bearer).await,
                "ec3 reactivated bob bearer",
            )
            .await;
            let bob_ex = exchange_mobile_code(&http, &base, &bob_code, &verifier).await;
            assert_eq!(bob_ex.status(), missing_status, "ec3 burned mobile code status");
            assert_eq!(bob_ex.json::<Value>().await.unwrap(), missing_body);

            let (fresh_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            assert_eq!(
                status_with_cookie(&http, &base, &fresh_cookie).await.status(),
                StatusCode::OK,
                "ec3 fresh oidc login succeeds"
            );
            let fresh_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;

            // Corrupt scoped_tokens.db: revoke returns 500, yet OIDC session & code are revoked.
            let scoped_path = auth_dir.path().join(SCOPED_TOKENS_DB_FILENAME);
            let saved_scoped = std::fs::read(&scoped_path).unwrap();
            std::fs::write(&scoped_path, b"not-valid-json").unwrap();
            let err_rev = http
                .post(format!("{base}/api/v1/members/human:bob/revoke"))
                .bearer_auth("tok-alice")
                .send()
                .await
                .unwrap();
            assert_eq!(err_rev.status(), StatusCode::INTERNAL_SERVER_ERROR);
            std::fs::write(&scoped_path, saved_scoped).unwrap();
            upsert_full_member(&backend, "human:bob", "member", "active");
            assert_revoked_401(
                status_with_cookie(&http, &base, &fresh_cookie).await,
                "ec3 cookie revoked despite scoped_tokens 500",
            )
            .await;
            assert_eq!(
                exchange_mobile_code(&http, &base, &fresh_code, &verifier)
                    .await
                    .status(),
                missing_status,
                "ec3 mobile code burned despite scoped_tokens 500"
            );

            handle.shutdown().await.unwrap();
        }

        // 2. device_auth: Some — corrupt devices.db returns 500, yet OIDC cookie & mobile code
        //    are revoked and cannot mint a device token after re-activation.
        {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "member", "active");
            let dir = tempfile::tempdir().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let primary = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
            primary
                .insert(
                    "tok-alice",
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                Some(&dev),
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();

            let (bob_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            let bob_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;
            let bob_sse = open_sse_with_cookie(&http, &base, &bob_cookie).await;

            let db_path = dir.path().join(DEVICES_DB_FILENAME);
            let saved_db = std::fs::read(&db_path).unwrap();
            std::fs::write(&db_path, b"not-valid-json").unwrap();
            let err_rev = http
                .post(format!("{base}/api/v1/members/human:bob/revoke"))
                .bearer_auth("tok-alice")
                .send()
                .await
                .unwrap();
            assert_eq!(err_rev.status(), StatusCode::INTERNAL_SERVER_ERROR);
            std::fs::write(&db_path, saved_db).unwrap();

            assert_sse_closes(bob_sse, "ec3 bob sse despite device_auth 500".into()).await;
            upsert_full_member(&backend, "human:bob", "member", "active");
            assert_revoked_401(
                status_with_cookie(&http, &base, &bob_cookie).await,
                "ec3 cookie revoked despite device_auth 500",
            )
            .await;
            let ex = exchange_mobile_code(&http, &base, &bob_code, &verifier).await;
            assert!(!ex.status().is_success(), "ec3 mobile code must not mint device");
            assert!(dev.list_devices(None).unwrap().is_empty());

            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec4_raw_commit_store_members_sync_revokes_oidc_sessions_and_mobile_codes() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let verifier = "c".repeat(48);

        for mode in ["suspended", "revoked", "deleted"] {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "member", "active");
            let primary = Arc::new(DigestTokenAuthBackend::new("inst_ec4"));
            primary
                .insert(
                    "tok-alice",
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                None,
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();

            let (bob_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            let bob_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;
            let (alice_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let bob_sse = open_sse_with_cookie(&http, &base, &bob_cookie).await;
            let mut alice_sse = open_sse_with_cookie(&http, &base, &alice_cookie).await;

            let op = if mode == "deleted" {
                CommitOp::TableDelete {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    actor: "human:alice".into(),
                    silent: false,
                }
            } else {
                CommitOp::TablePatch {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    fields: BTreeMap::from([("status".into(), SqlVal::Text(mode.into()))]),
                    actor: "human:alice".into(),
                    silent: false,
                }
            };
            let commit = http
                .post(format!("{base}/api/v1/commit"))
                .bearer_auth("tok-alice")
                .json(&json!({ "preconditions": [], "ops": [op] }))
                .send()
                .await
                .unwrap();
            assert_eq!(commit.status(), StatusCode::OK, "ec4 commit {mode}");

            assert_sse_closes(bob_sse, format!("ec4 {mode} bob sse")).await;
            assert_sse_stays_open(&mut alice_sse, &format!("ec4 {mode} alice sse")).await;
            assert_eq!(
                status_with_cookie(&http, &base, &alice_cookie).await.status(),
                StatusCode::OK,
                "ec4 {mode} alice active"
            );

            upsert_full_member(&backend, "human:bob", "member", "active");
            assert_revoked_401(
                status_with_cookie(&http, &base, &bob_cookie).await,
                &format!("ec4 {mode} bob cookie no resurrection"),
            )
            .await;
            let ex = exchange_mobile_code(&http, &base, &bob_code, &verifier).await;
            assert_eq!(
                ex.status(),
                StatusCode::UNAUTHORIZED,
                "ec4 {mode} bob mobile code burned"
            );

            handle.shutdown().await.unwrap();
        }

        // Populating a previously empty store_members with human:alice revokes bob's active OIDC
        // session and/or standalone unexpired PendingMobileCode (even with no OIDC session).
        for hold_session in [true, false] {
            let ctx = format!("ec4 populate hold_session={hold_session}");
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            let primary = Arc::new(DigestTokenAuthBackend::new("inst_ec4_pop"));
            primary
                .insert(
                    "tok-alice",
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                None,
                Some(&issuer),
                false,
                None,
            )
            .await;
            let base = handle.base_url();

            let (bob_cookie, bob_sse) = if hold_session {
                let (c, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
                let sse = open_sse_with_cookie(&http, &base, &c).await;
                (Some(c), Some(sse))
            } else {
                (None, None)
            };
            let bob_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;
            let (alice_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;

            let commit = http
                .post(format!("{base}/api/v1/commit"))
                .bearer_auth("tok-alice")
                .json(&json!({
                    "preconditions": [],
                    "ops": [CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: full_member_values("human:alice", "owner", "active"),
                        actor: "human:alice".into(),
                        silent: false,
                    }],
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(commit.status(), StatusCode::OK, "{ctx} commit");

            if let Some(sse) = bob_sse {
                assert_sse_closes(sse, format!("{ctx} bob sse")).await;
            }
            assert_eq!(
                status_with_cookie(&http, &base, &alice_cookie).await.status(),
                StatusCode::OK,
                "{ctx} alice stays active"
            );

            upsert_full_member(&backend, "human:bob", "member", "active");
            if let Some(c) = bob_cookie {
                assert_revoked_401(
                    status_with_cookie(&http, &base, &c).await,
                    &format!("{ctx} bob cookie no resurrection"),
                )
                .await;
            }
            let ex = exchange_mobile_code(&http, &base, &bob_code, &verifier).await;
            assert_eq!(ex.status(), StatusCode::UNAUTHORIZED, "{ctx} bob mobile code burned");

            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec5_device_refresh_revocation_and_oidc_disabled_parity() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let verifier = "r".repeat(48);

        // 1. Direct Store revocation (node tag, store_members update, and revoke_res error) on
        //    POST /api/auth/token revokes bob's OIDC cookie and PendingMobileCode before
        //    revoke_res?.
        for mode in ["node-revoked", "member-revoked", "revoke-err"] {
            let fb = NodeFaultBackend::new();
            ensure_full_members_table(&fb.inner);
            upsert_full_member(&fb.inner, "human:alice", "owner", "active");
            upsert_full_member(&fb.inner, "human:bob", "member", "active");
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join(DEVICES_DB_FILENAME);
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let primary = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
            primary
                .insert(
                    "tok-alice",
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            let handle = spawn_slow_poll_server(
                Arc::clone(&fb) as Arc<dyn StoreBackend>,
                primary,
                Some(&dev),
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();

            let bob_dev =
                pair_standard_device(&http, &base, &dev, "human:bob", DeviceScope::Full, None)
                    .await;
            let (bob_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "bob").await;
            let bob_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "bob", &verifier).await;
            let (alice_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let bob_sse = open_sse_with_cookie(&http, &base, &bob_cookie).await;

            let saved_db = std::fs::read(&db_path).unwrap();
            match mode {
                "node-revoked" => {
                    put_node(&fb.inner, "human:bob", &["role:revoked"], json!({}));
                }
                "member-revoked" => {
                    upsert_full_member(&fb.inner, "human:bob", "member", "revoked");
                }
                "revoke-err" => {
                    upsert_full_member(&fb.inner, "human:bob", "member", "revoked");
                    let db_c = db_path.clone();
                    fb.on_next_read_node("human:bob", move |_| {
                        std::fs::write(&db_c, b"not-valid-json").unwrap();
                    });
                }
                _ => unreachable!(),
            }

            let refresh = post_token_refresh(&http, &base, &bob_dev.refresh_token).await;
            if mode == "revoke-err" {
                assert_eq!(refresh.status(), StatusCode::INTERNAL_SERVER_ERROR, "ec5 {mode}");
                std::fs::write(&db_path, saved_db).unwrap();
            } else {
                assert_member_revoked_403(refresh, &format!("ec5 {mode}")).await;
            }

            assert_sse_closes(bob_sse, format!("ec5 {mode} bob sse")).await;
            assert_eq!(
                status_with_cookie(&http, &base, &alice_cookie).await.status(),
                StatusCode::OK,
                "ec5 {mode} alice intact"
            );

            // Restore bob to active: OIDC cookie and PendingMobileCode stay revoked.
            if mode == "node-revoked" {
                delete_node(&fb.inner, "human:bob");
            } else {
                upsert_full_member(&fb.inner, "human:bob", "member", "active");
            }
            assert_revoked_401(
                status_with_cookie(&http, &base, &bob_cookie).await,
                &format!("ec5 {mode} bob cookie no resurrection"),
            )
            .await;
            assert_eq!(
                exchange_mobile_code(&http, &base, &bob_code, &verifier)
                    .await
                    .status(),
                StatusCode::UNAUTHORIZED,
                "ec5 {mode} bob mobile code burned"
            );

            handle.shutdown().await.unwrap();
        }

        // 2. RevokedDevice (empty-roster MultiUser SSO device refresh) stays device-scoped and
        //    does not call oidc.revoke_for_principal.
        {
            let backend = MemoryBackend::new();
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            let dir = tempfile::tempdir().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let primary = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                Some(&dev),
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();

            let sso_dev = mint_oidc_device_pair(&http, &base, &idp, "ec5_sso_dev").await;
            let (alice_cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let alice_code =
                mint_oidc_mobile_code_as(&http, &base, &idp, "alice", &verifier).await;

            delete_member(&backend, "human:alice");
            assert_member_revoked_403(
                post_token_refresh(&http, &base, &sso_dev.refresh_token).await,
                "ec5 RevokedDevice",
            )
            .await;
            assert!(device_is_revoked(&dev, &sso_dev.device_id));

            // Still denied 403 while roster is empty, and not server-side revoked as a principal.
            assert_not_active_member_403(
                status_with_cookie(&http, &base, &alice_cookie).await,
                "ec5 empty roster still 403",
            )
            .await;
            // Restore alice with the same (external_iss, external_sub) binding recorded on
            // callback so this check isolates device-scoped revocation from binding drift.
            let mut restored = full_member_values("human:alice", "owner", "active");
            restored.insert("external_iss".into(), SqlVal::Text(issuer.clone()));
            restored.insert("external_sub".into(), SqlVal::Text("sub-alice-1".into()));
            backend
                .commit(
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: restored,
                        actor: "store".into(),
                        silent: false,
                    }],
                )
                .unwrap();
            assert_eq!(
                status_with_cookie(&http, &base, &alice_cookie).await.status(),
                StatusCode::OK,
                "ec5 RevokedDevice stays device-scoped for OIDC cookie"
            );
            assert_eq!(
                exchange_mobile_code(&http, &base, &alice_code, &verifier)
                    .await
                    .status(),
                StatusCode::OK,
                "ec5 RevokedDevice stays device-scoped for mobile code"
            );

            handle.shutdown().await.unwrap();
        }

        // 3. OIDC-disabled parity (state.oidc is None) in SingleUser and MultiUser.
        for server_mu in [false, true] {
            let ctx = format!("ec5 oidc-disabled mu={server_mu}");
            let backend = MemoryBackend::new();
            if server_mu {
                ensure_full_members_table(&backend);
                upsert_full_member(&backend, "human:alice", "owner", "active");
                upsert_full_member(&backend, "human:bob", "member", "active");
            }
            let dir = tempfile::tempdir().unwrap();
            let dev = DeviceAuthStore::open(dir.path()).unwrap();
            let primary = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
            let pri_tok = URL_SAFE_NO_PAD.encode([0x66u8; 32]);
            primary
                .insert(
                    &pri_tok,
                    TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
                )
                .unwrap();
            let handle = spawn_slow_poll_server(
                Arc::new(backend.clone()),
                primary,
                Some(&dev),
                None,
                server_mu,
                None,
            )
            .await;
            let base = handle.base_url();

            let alice_dev =
                pair_standard_device(&http, &base, &dev, "human:alice", DeviceScope::Owner, None)
                    .await;
            let sess_cookie =
                bridge_device_session_cookie(&http, &base, &alice_dev.access_token).await;
            assert_eq!(
                status_with_cookie(&http, &base, &sess_cookie).await.status(),
                StatusCode::OK,
                "{ctx} session active"
            );
            let out = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &sess_cookie)
                .header(header::ORIGIN, &base)
                .bearer_auth(&pri_tok)
                .send()
                .await
                .unwrap();
            assert_eq!(out.status(), StatusCode::OK, "{ctx} logout");
            assert_eq!(
                status_with_cookie(&http, &base, &sess_cookie).await.status(),
                StatusCode::UNAUTHORIZED,
                "{ctx} device session revoked"
            );
            assert_eq!(
                status_with_bearer(&http, &base, &pri_tok).await.status(),
                StatusCode::OK,
                "{ctx} primary bearer untouched"
            );
            if server_mu {
                let bob_dev =
                    pair_standard_device(&http, &base, &dev, "human:bob", DeviceScope::Full, None)
                        .await;
                let rev = http
                    .post(format!("{base}/api/v1/members/human:bob/revoke"))
                    .bearer_auth(&pri_tok)
                    .send()
                    .await
                    .unwrap();
                assert_eq!(rev.status(), StatusCode::OK, "{ctx} revoke");
                assert_eq!(rev.json::<Value>().await.unwrap()["revoked_devices"], 1);
                assert!(device_is_revoked(&dev, &bob_dev.device_id));
            }
            handle.shutdown().await.unwrap();
        }
    }
}

mod oidc_subject_binding {
    use super::*;
    use impromptu_core::state::{
        Caller, CommitError, CommitMeta, CommitResult, Handle, Precondition, RowData,
        StoreReadResult, StoreSubscription, TableSchema,
    };
    use impromptu_store::policy::{PolicyRbacDoc, PolicyRole, RbacTableRule};
    use impromptu_store_http::SESSION_COOKIE_NAME;
    use reqwest::header;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicUsize, Ordering};

    type CommitInterceptor = Box<dyn FnOnce(&MemoryBackend) -> Option<CommitError> + Send>;

    #[derive(Clone)]
    struct RecordedCommit {
        caller: String,
        pre: Vec<Precondition>,
        ops: Vec<CommitOp>,
    }

    struct SpyMemberBackend {
        inner: MemoryBackend,
        ensure_calls: AtomicUsize,
        commit_calls: AtomicUsize,
        recorded: Mutex<Vec<RecordedCommit>>,
        row_overrides: Mutex<BTreeMap<String, RowData>>,
        extra_query_rows: Mutex<Vec<RowData>>,
        interceptors: Mutex<VecDeque<CommitInterceptor>>,
        remote_rpc: bool,
    }

    impl SpyMemberBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                ensure_calls: AtomicUsize::new(0),
                commit_calls: AtomicUsize::new(0),
                recorded: Mutex::new(Vec::new()),
                row_overrides: Mutex::new(BTreeMap::new()),
                extra_query_rows: Mutex::new(Vec::new()),
                interceptors: Mutex::new(VecDeque::new()),
                remote_rpc: false,
            })
        }

        fn new_remote() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                ensure_calls: AtomicUsize::new(0),
                commit_calls: AtomicUsize::new(0),
                recorded: Mutex::new(Vec::new()),
                row_overrides: Mutex::new(BTreeMap::new()),
                extra_query_rows: Mutex::new(Vec::new()),
                interceptors: Mutex::new(VecDeque::new()),
                remote_rpc: true,
            })
        }

        fn reset_counts(&self) {
            self.ensure_calls.store(0, Ordering::SeqCst);
            self.commit_calls.store(0, Ordering::SeqCst);
            self.recorded.lock().unwrap().clear();
        }

        fn ensure_count(&self) -> usize {
            self.ensure_calls.load(Ordering::SeqCst)
        }

        fn commit_count(&self) -> usize {
            self.commit_calls.load(Ordering::SeqCst)
        }

        fn set_row_override(&self, pk: &str, row: RowData) {
            self.row_overrides.lock().unwrap().insert(pk.to_string(), row);
        }

        fn clear_overrides(&self) {
            self.row_overrides.lock().unwrap().clear();
            self.extra_query_rows.lock().unwrap().clear();
        }

        fn push_interceptor(
            &self,
            f: impl FnOnce(&MemoryBackend) -> Option<CommitError> + Send + 'static,
        ) {
            self.interceptors.lock().unwrap().push_back(Box::new(f));
        }

        fn before_commit(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Option<CommitError> {
            self.commit_calls.fetch_add(1, Ordering::SeqCst);
            self.recorded.lock().unwrap().push(RecordedCommit {
                caller: caller.to_string(),
                pre: pre.to_vec(),
                ops: ops.to_vec(),
            });
            let next = self.interceptors.lock().unwrap().pop_front();
            next.and_then(|f| f(&self.inner))
        }
    }

    impl StoreBackend for SpyMemberBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.ensure_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.ensure_table_spec(spec)
        }

        fn commit(
            &self,
            pre: &[Precondition],
            ops: &[CommitOp],
        ) -> Result<CommitResult, CommitError> {
            if let Some(err) = self.before_commit("", pre, ops) {
                return Err(err);
            }
            self.inner.commit(pre, ops)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            if let Some(err) = self.before_commit(caller, pre, ops) {
                return Err(err);
            }
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            if let Some(err) = self.before_commit(caller, pre, ops) {
                return Err(err);
            }
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let mut res = self.inner.try_read_table_spec(spec, req.clone())?;
            if spec.name != "store_members" {
                return Ok(res);
            }
            let overrides = self.row_overrides.lock().unwrap();
            let extras = self.extra_query_rows.lock().unwrap();
            match (&req, &mut res) {
                (StoreRead::TableGet { pk: SqlVal::Text(k), .. }, Some(StoreReadResult::TableRow(slot))) => {
                    if let Some(ov) = overrides.get(k) {
                        *slot = Some(ov.clone());
                    }
                }
                (StoreRead::TableQuery { query, .. }, Some(StoreReadResult::TableRows(rows))) => {
                    for row in rows.iter_mut() {
                        if let Some(SqlVal::Text(k)) = row.columns.get("principal") {
                            if let Some(ov) = overrides.get(k) {
                                *row = ov.clone();
                            }
                        }
                    }
                    if query.filters.is_empty() && !extras.is_empty() {
                        rows.extend(extras.iter().cloned());
                    }
                }
                _ => {}
            }
            Ok(res)
        }

        fn is_remote_rpc(&self) -> bool {
            self.remote_rpc
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    fn upsert_bound_member(
        backend: &MemoryBackend,
        principal: &str,
        role: &str,
        status: &str,
        iss: Option<&str>,
        sub: Option<&str>,
    ) {
        upsert_member_with_meta(
            backend,
            principal,
            (role, status),
            (iss, sub),
            Some("human:founder"),
            1_700_000_000_123,
        );
    }

    fn upsert_member_with_meta(
        backend: &MemoryBackend,
        principal: &str,
        (role, status): (&str, &str),
        (iss, sub): (Option<&str>, Option<&str>),
        invited_by: Option<&str>,
        joined_at_ms: i64,
    ) {
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            (
                "external_iss".into(),
                iss.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
            ),
            (
                "external_sub".into(),
                sub.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
            ),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            (
                "invited_by".into(),
                invited_by.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
            ),
            ("joined_at_ms".into(), SqlVal::Int(joined_at_ms)),
            ("updated_at_ms".into(), SqlVal::Int(joined_at_ms)),
        ]);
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
            .expect("upsert bound store_members");
    }

    fn read_member(backend: &MemoryBackend, principal: &str) -> Option<RowData> {
        match backend
            .try_read_table_spec(
                &full_store_members_table(),
                StoreRead::TableGet {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                },
            )
            .unwrap()
        {
            None | Some(StoreReadResult::TableRow(None)) => None,
            Some(StoreReadResult::TableRow(Some(row))) => Some(row),
            other => panic!("unexpected member read: {other:?}"),
        }
    }

    fn query_param(url: &str, key: &str) -> String {
        url.split_once('?')
            .expect("query string")
            .1
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == key)
            .unwrap_or_else(|| panic!("missing {key} in {url}"))
            .1
            .to_string()
    }

    fn base_claims(issuer: &str, sub: &str, username: &str, email: &str) -> Value {
        let now_secs = epoch_now_ms() / 1000;
        json!({
            "iss": issuer,
            "sub": sub,
            "aud": "impromptu-client",
            "exp": now_secs + 300,
            "iat": now_secs,
            "email": email,
            "email_verified": true,
            "preferred_username": username,
            "groups": ["eng"],
        })
    }

    async fn callback_with_claims(
        http: &Client,
        idp: &MockIdpState,
        start_url: &str,
        mut claims: Value,
    ) -> reqwest::Response {
        let start = http.get(start_url).send().await.unwrap();
        assert_eq!(start.status(), StatusCode::FOUND, "start {start_url}");
        let state_cookie = start
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|s| s.starts_with("imp_oidc_state="))
            .expect("imp_oidc_state cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let authz_url = start
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cb_url = http
            .get(&authz_url)
            .send()
            .await
            .unwrap()
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let code = query_param(&cb_url, "code");
        let nonce = idp
            .codes
            .lock()
            .unwrap()
            .get(&code)
            .and_then(|r| r.nonce.clone());
        if let Some(n) = nonce {
            claims["nonce"] = Value::String(n);
        }
        let jwt = sign_es256_jwt(&idp.signing_key, &idp.kid, &claims);
        *idp.next_id_token_override.lock().unwrap() = Some(jwt);
        http.get(&cb_url)
            .header(header::COOKIE, &state_cookie)
            .send()
            .await
            .unwrap()
    }

    async fn direct_exchange_with_claims(
        http: &Client,
        base: &str,
        idp: &MockIdpState,
        code_name: &str,
        claims: Value,
    ) -> reqwest::Response {
        let verifier = "d".repeat(48);
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        idp.codes.lock().unwrap().insert(
            code_name.to_string(),
            MockAuthCode {
                redirect_uri: DEFAULT_MOBILE_OIDC_REDIRECT_URI.to_string(),
                code_challenge: challenge,
                nonce: None,
                sub: None,
                email: "alice@example.com".into(),
                preferred_username: "alice".into(),
                groups: vec!["eng".into()],
            },
        );
        let jwt = sign_es256_jwt(&idp.signing_key, &idp.kid, &claims);
        *idp.next_id_token_override.lock().unwrap() = Some(jwt);
        exchange_code(http, base, code_name, &verifier).await
    }

    async fn exchange_code(
        http: &Client,
        base: &str,
        code: &str,
        verifier: &str,
    ) -> reqwest::Response {
        http.post(format!("{base}/api/auth/oidc/exchange"))
            .json(&json!({
                "code": code,
                "code_verifier": verifier,
                "redirect_uri": DEFAULT_MOBILE_OIDC_REDIRECT_URI,
                "device_label": "Phone",
                "platform": "ios",
            }))
            .send()
            .await
            .unwrap()
    }

    fn mobile_start_url(base: &str, verifier: &str) -> String {
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        format!(
            "{base}/api/auth/oidc/start?redirect_uri=impromptu%3A%2F%2Fauth%2Fcallback&code_challenge={challenge}&code_challenge_method=S256"
        )
    }

    async fn assert_rejected_no_creds(
        resp: reqwest::Response,
        expected: StatusCode,
        ctx: &str,
    ) -> Value {
        let status = resp.status();
        let has_cookie = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .any(|s| s.starts_with(&format!("{SESSION_COOKIE_NAME}=")));
        let has_loc = resp.headers().get(header::LOCATION).is_some();
        let body: Value = resp.json().await.unwrap();
        assert_eq!(status, expected, "{ctx}: body={body}");
        assert!(!has_cookie, "{ctx}: unexpected session cookie");
        assert!(!has_loc, "{ctx}: unexpected Location header");
        assert!(body.get("access_token").is_none(), "{ctx}: unexpected access_token");
        assert!(body.get("refresh_token").is_none(), "{ctx}: unexpected refresh_token");
        body
    }

    async fn read_acl_epoch(http: &Client, base: &str, tok: &str) -> u64 {
        let resp = http
            .get(format!("{base}/api/push/delta?since=0&limit=1"))
            .bearer_auth(tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let etag = resp.headers().get(header::ETAG).unwrap().to_str().unwrap();
        parse_weak_etag(etag).expect("parse weak etag").viewer_rev
    }

    struct ServerOpts<'a> {
        backend: Arc<dyn StoreBackend>,
        oidc: OidcAuthConfig,
        server_mu: bool,
        read_only: bool,
        dev: Option<&'a DeviceAuthStore>,
        owner_token: Option<(&'a str, &'a str)>,
    }

    async fn spawn_server(opts: ServerOpts<'_>) -> StoreHttpHandle {
        let inst = opts
            .dev
            .map_or("inst_oidc_bind", DeviceAuthStore::instance_id);
        let primary = Arc::new(DigestTokenAuthBackend::new(inst));
        if let Some((tok, principal)) = opts.owner_token {
            primary
                .insert(
                    tok,
                    TokenGrant::bearer(Principal::parse(principal).unwrap(), AuthScope::Owner),
                )
                .unwrap();
        }
        let cfg = StoreHttpConfig {
            read_only: opts.read_only,
            auth: AuthConfig {
                oidc: opts.oidc,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut builder = StoreHttpServer::builder(opts.backend)
            .config(cfg)
            .server_auth(
                StoreServerAuth::with_secret([0x73u8; 32], None).with_multi_user(opts.server_mu),
            )
            .auth_backend(primary);
        if let Some(d) = opts.dev {
            builder = builder.device_auth(d.clone());
        }
        builder
            .build()
            .unwrap()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap()
    }

    #[tokio::test]
    async fn ec1_strict_sub_iss_case_sensitivity_and_unconditional_claim_gates() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let mut seq = 0usize;

        let bad_subs: Vec<(&str, Option<Value>)> = vec![
            ("missing", None),
            ("int", Some(json!(42))),
            ("empty", Some(json!(""))),
            ("whitespace", Some(json!("   "))),
            ("padded", Some(json!(" sub "))),
            ("over-255", Some(json!("a".repeat(256)))),
            ("ctrl-nl", Some(json!("sub\n1"))),
            ("ctrl-nul", Some(json!("sub\x001"))),
        ];

        for populated in [false, true] {
            let spy = SpyMemberBackend::new();
            if populated {
                ensure_full_members_table(&spy.inner);
                upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            }
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: populated,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();
            spy.reset_counts();

            for (label, sub_val) in &bad_subs {
                let mut claims = base_claims(&issuer, "ignored", "alice", "alice@example.com");
                match sub_val {
                    Some(v) => claims["sub"] = v.clone(),
                    None => {
                        claims.as_object_mut().unwrap().remove("sub");
                    }
                }
                let cb = callback_with_claims(
                    &http,
                    &idp,
                    &format!("{base}/api/auth/oidc/start"),
                    claims.clone(),
                )
                .await;
                assert_rejected_no_creds(
                    cb,
                    StatusCode::UNAUTHORIZED,
                    &format!("pop={populated} cb sub={label}"),
                )
                .await;

                seq += 1;
                let ex = direct_exchange_with_claims(
                    &http,
                    &base,
                    &idp,
                    &format!("ec1_bad_{seq}"),
                    claims,
                )
                .await;
                assert_rejected_no_creds(
                    ex,
                    StatusCode::UNAUTHORIZED,
                    &format!("pop={populated} ex sub={label}"),
                )
                .await;
            }

            // Empty canonical iss in id_token fails 401 on both callback and direct exchange.
            for bad_iss in ["", "/"] {
                let mut claims = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
                claims["iss"] = json!(bad_iss);
                let cb = callback_with_claims(
                    &http,
                    &idp,
                    &format!("{base}/api/auth/oidc/start"),
                    claims.clone(),
                )
                .await;
                assert_rejected_no_creds(
                    cb,
                    StatusCode::UNAUTHORIZED,
                    &format!("pop={populated} cb iss={bad_iss:?}"),
                )
                .await;
                seq += 1;
                let ex = direct_exchange_with_claims(
                    &http,
                    &base,
                    &idp,
                    &format!("ec1_iss_{seq}"),
                    claims,
                )
                .await;
                assert_rejected_no_creds(
                    ex,
                    StatusCode::UNAUTHORIZED,
                    &format!("pop={populated} ex iss={bad_iss:?}"),
                )
                .await;
            }
            assert_eq!(spy.commit_count(), 0, "pop={populated} 0 commits");
            assert_eq!(spy.ensure_count(), 0, "pop={populated} 0 ensure");
            handle.shutdown().await.unwrap();
        }

        // Case-sensitive sub, trailing-slash normalized case-sensitive iss, stored "/" malformed,
        // and unconditional email_verified / allowed_domains / allowed_groups on bound row.
        let spy = SpyMemberBackend::new();
        ensure_full_members_table(&spy.inner);
        upsert_bound_member(
            &spy.inner,
            "human:alice",
            "owner",
            "active",
            Some(&format!("{issuer}/")),
            Some("sub-alice-1"),
        );
        let handle = spawn_server(ServerOpts {
            backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
            oidc: make_test_oidc_config(&issuer),
            server_mu: true,
            read_only: false,
            dev: None,
            owner_token: None,
        })
        .await;
        let base = handle.base_url();
        spy.reset_counts();

        // Trailing slash on stored iss matches canonical token iss with 0 writes.
        let ok = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&format!("{issuer}//"), "sub-alice-1", "alice", "alice@example.com"),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);

        // Case-different sub is rejected (403, 0 writes).
        let wrong_case = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "Sub-Alice-1", "alice", "alice@example.com"),
        )
        .await;
        assert_rejected_no_creds(wrong_case, StatusCode::FORBIDDEN, "sub case-sensitive").await;

        // Unconditional claim checks still reject a bound (iss, sub).
        let mut ev_false = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
        ev_false["email_verified"] = json!(false);
        let mut ev_str = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
        ev_str["email_verified"] = json!("true");
        let mut ev_missing = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
        ev_missing.as_object_mut().unwrap().remove("email_verified");
        let bad_dom = base_claims(&issuer, "sub-alice-1", "alice", "alice@other.example");
        let mut bad_grp = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
        bad_grp["groups"] = json!(["sales"]);
        for (label, claims) in [
            ("email_verified=false", ev_false),
            ("email_verified=str", ev_str),
            ("email_verified=missing-with-domains", ev_missing),
            ("bad-domain", bad_dom),
            ("bad-group", bad_grp),
        ] {
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                claims,
            )
            .await;
            assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, label).await;
        }

        // Stored "/" iss is malformed -> 403 even with matching sub, 0 writes.
        upsert_bound_member(
            &spy.inner,
            "human:alice",
            "owner",
            "active",
            Some("/"),
            Some("sub-alice-1"),
        );
        let slash_cb = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
        )
        .await;
        assert_rejected_no_creds(slash_cb, StatusCode::FORBIDDEN, "stored slash iss").await;
        assert_eq!(spy.commit_count(), 0);
        assert_eq!(spy.ensure_count(), 0);
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec2_bound_row_precedence_rename_revocation_ambiguity_and_pagination() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let spy = SpyMemberBackend::new();
        ensure_full_members_table(&spy.inner);
        upsert_bound_member(
            &spy.inner,
            "human:alice",
            "guest",
            "active",
            Some(&issuer),
            Some("sub-alice-1"),
        );
        upsert_bound_member(&spy.inner, "human:bob", "owner", "active", None, None);
        // Unrelated malformed rows (partial, empty, stored "/", non-Text) must not block alice.
        upsert_bound_member(
            &spy.inner,
            "human:aaa-bad1",
            "member",
            "active",
            Some(&issuer),
            None,
        );
        upsert_bound_member(
            &spy.inner,
            "human:aaa-bad2",
            "member",
            "active",
            Some("/"),
            Some("sub-alice-1"),
        );
        upsert_bound_member(
            &spy.inner,
            "human:aaa-bad3",
            "member",
            "active",
            Some(""),
            Some("   "),
        );
        let mut int_row = read_member(&spy.inner, "human:aaa-bad3").unwrap();
        int_row.columns.insert("external_sub".into(), SqlVal::Int(99));
        spy.set_row_override("human:aaa-bad3", int_row);

        let handle = spawn_server(ServerOpts {
            backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
            oidc: make_test_oidc_config(&issuer),
            server_mu: true,
            read_only: false,
            dev: None,
            owner_token: None,
        })
        .await;
        let base = handle.base_url();
        spy.reset_counts();

        // Renamed, unmappable, or colliding handle still resolves to guest human:alice (ReadOnly).
        for (handle_claim, email) in [
            ("alice.smith", "alice.smith@example.com"),
            ("alice+renamed", "alice+renamed@example.com"),
            ("bob", "bob@example.com"),
        ] {
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", handle_claim, email),
            )
            .await;
            assert_eq!(cb.status(), StatusCode::OK, "rename {handle_claim}");
            let body: Value = cb.json().await.unwrap();
            assert_eq!(body["principal"], "human:alice", "rename {handle_claim}");
            assert_eq!(body["scope"], "read_only", "rename {handle_claim}");
        }
        assert_eq!(spy.commit_count(), 0);
        assert_eq!(
            read_member(&spy.inner, "human:bob").unwrap().columns.get("external_sub"),
            Some(&SqlVal::Null)
        );

        // Revoked, suspended, and revoked-node bound alice claiming bob -> 403, bob stays unbound.
        for status in ["revoked", "suspended"] {
            upsert_bound_member(
                &spy.inner,
                "human:alice",
                "guest",
                status,
                Some(&issuer),
                Some("sub-alice-1"),
            );
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "bob", "bob@example.com"),
            )
            .await;
            assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, &format!("bound {status}")).await;
        }
        upsert_bound_member(
            &spy.inner,
            "human:alice",
            "guest",
            "active",
            Some(&issuer),
            Some("sub-alice-1"),
        );
        put_node(&spy.inner, "human:alice", &["role:revoked"], json!({}));
        let cb = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-alice-1", "bob", "bob@example.com"),
        )
        .await;
        assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, "bound revoked-node").await;
        delete_node(&spy.inner, "human:alice");

        // Duplicate (iss, sub) across two rows (even when second is revoked) -> 403.
        upsert_bound_member(
            &spy.inner,
            "human:carol",
            "member",
            "revoked",
            Some(&format!("{issuer}/")),
            Some("sub-alice-1"),
        );
        let dup_cb = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
        )
        .await;
        assert_rejected_no_creds(dup_cb, StatusCode::FORBIDDEN, "duplicate (iss, sub)").await;
        delete_member(&spy.inner, "human:carol");

        // Matching row with missing, non-human, or invalid principal -> 403.
        for (label, bad_pk) in [
            ("non-human", Some(SqlVal::Text("agent:bot".into()))),
            ("bare", Some(SqlVal::Text("alice".into()))),
            ("owner-reserved", Some(SqlVal::Text("human:owner".into()))),
            ("padded", Some(SqlVal::Text(" human:bob ".into()))),
            ("non-text", Some(SqlVal::Int(7))),
            ("missing", None),
        ] {
            let mut row = read_member(&spy.inner, "human:alice").unwrap();
            match bad_pk {
                Some(v) => {
                    row.columns.insert("principal".into(), v);
                }
                None => {
                    row.columns.remove("principal");
                }
            }
            spy.set_row_override("human:alice", row);
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "bob", "bob@example.com"),
            )
            .await;
            assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, &format!("bad pk {label}")).await;
        }
        spy.clear_overrides();
        assert_eq!(spy.commit_count(), 0);
        assert_eq!(spy.ensure_count(), 0);
        assert_eq!(
            read_member(&spy.inner, "human:bob").unwrap().columns.get("external_sub"),
            Some(&SqlVal::Null)
        );

        // Deferred used_email_claim email_verified check when allowed_domains is empty:
        // bound user succeeds without email_verified; unbound candidate fails 403.
        handle.shutdown().await.unwrap();
        let mut email_oidc = make_test_oidc_config(&issuer);
        email_oidc.allowed_domains.clear();
        email_oidc.claim_handle = "email".into();
        let handle2 = spawn_server(ServerOpts {
            backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
            oidc: email_oidc,
            server_mu: true,
            read_only: false,
            dev: None,
            owner_token: None,
        })
        .await;
        let base2 = handle2.base_url();
        spy.reset_counts();
        let mut bound_no_ev = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
        bound_no_ev.as_object_mut().unwrap().remove("email_verified");
        let ok = callback_with_claims(
            &http,
            &idp,
            &format!("{base2}/api/auth/oidc/start"),
            bound_no_ev,
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(ok.json::<Value>().await.unwrap()["principal"], "human:alice");

        let mut unbound_no_ev = base_claims(&issuer, "sub-bob-1", "bob", "bob@example.com");
        unbound_no_ev.as_object_mut().unwrap().remove("email_verified");
        let denied = callback_with_claims(
            &http,
            &idp,
            &format!("{base2}/api/auth/oidc/start"),
            unbound_no_ev,
        )
        .await;
        assert_rejected_no_creds(denied, StatusCode::FORBIDDEN, "unbound email without ev").await;

        // Multi-page lookup (> 500 rows): human:zoe sits past page 1 and still resolves.
        let bulk_ops: Vec<CommitOp> = (0..505)
            .map(|i| {
                let p = format!("human:m{i:04}");
                CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(p.clone()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(p)),
                        ("external_iss".into(), SqlVal::Null),
                        ("external_sub".into(), SqlVal::Null),
                        ("role".into(), SqlVal::Text("member".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("invited_by".into(), SqlVal::Null),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: "store".into(),
                    silent: false,
                }
            })
            .collect();
        spy.inner.commit(&[], &bulk_ops).unwrap();
        upsert_bound_member(
            &spy.inner,
            "human:zoe",
            "member",
            "active",
            Some(&issuer),
            Some("sub-zoe-page2"),
        );
        let zoe_cb = callback_with_claims(
            &http,
            &idp,
            &format!("{base2}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-zoe-page2", "bob", "bob@example.com"),
        )
        .await;
        assert_eq!(zoe_cb.status(), StatusCode::OK);
        assert_eq!(zoe_cb.json::<Value>().await.unwrap()["principal"], "human:zoe");
        assert_eq!(spy.commit_count(), 0);
        assert_eq!(spy.ensure_count(), 0);
        handle2.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec3_mismatched_partial_malformed_and_inactive_candidates_reject_with_zero_writes() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let spy = SpyMemberBackend::new();
        ensure_full_members_table(&spy.inner);
        upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
        let dir = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(dir.path()).unwrap();
        let handle = spawn_server(ServerOpts {
            backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
            oidc: make_test_oidc_config(&issuer),
            server_mu: true,
            read_only: false,
            dev: Some(&dev),
            owner_token: None,
        })
        .await;
        let base = handle.base_url();
        let verifier = "k".repeat(48);
        let mut seq = 0usize;

        let cases: Vec<(&str, SqlVal, SqlVal)> = vec![
            ("diff-sub", SqlVal::Text(issuer.clone()), SqlVal::Text("sub-other".into())),
            (
                "diff-iss",
                SqlVal::Text("https://other.idp".into()),
                SqlVal::Text("sub-alice-1".into()),
            ),
            (
                "tailscale",
                SqlVal::Text("tailscale".into()),
                SqlVal::Text("alice@example.com".into()),
            ),
            ("partial-iss-only", SqlVal::Text(issuer.clone()), SqlVal::Null),
            ("partial-sub-only", SqlVal::Null, SqlVal::Text("sub-alice-1".into())),
            ("empty-iss", SqlVal::Text(String::new()), SqlVal::Text("sub-alice-1".into())),
            ("empty-sub", SqlVal::Text(issuer.clone()), SqlVal::Text(String::new())),
            ("ws-both", SqlVal::Text("   ".into()), SqlVal::Text("   ".into())),
            ("slash-iss", SqlVal::Text("/".into()), SqlVal::Text("sub-alice-1".into())),
            ("int-iss", SqlVal::Int(1), SqlVal::Text("sub-alice-1".into())),
            ("int-sub", SqlVal::Text(issuer.clone()), SqlVal::Int(2)),
            ("int-only", SqlVal::Int(3), SqlVal::Null),
        ];

        let template = read_member(&spy.inner, "human:alice").unwrap();
        spy.reset_counts();
        for (label, iss_val, sub_val) in cases {
            let mut row = template.clone();
            row.columns.insert("external_iss".into(), iss_val);
            row.columns.insert("external_sub".into(), sub_val);
            spy.set_row_override("human:alice", row);

            let claims = base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com");
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                claims.clone(),
            )
            .await;
            assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, &format!("cb {label}")).await;

            let mob = callback_with_claims(
                &http,
                &idp,
                &mobile_start_url(&base, &verifier),
                claims.clone(),
            )
            .await;
            assert_rejected_no_creds(mob, StatusCode::FORBIDDEN, &format!("mob {label}")).await;

            seq += 1;
            let ex = direct_exchange_with_claims(
                &http,
                &base,
                &idp,
                &format!("ec3_{seq}"),
                claims,
            )
            .await;
            assert_rejected_no_creds(ex, StatusCode::FORBIDDEN, &format!("ex {label}")).await;
        }
        spy.clear_overrides();

        // Unlisted, revoked, suspended, and revoked-node unbound candidates -> 403, 0 writes/ensure.
        let unlisted = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-eve-1", "eve", "eve@example.com"),
        )
        .await;
        assert_not_active_member_403(unlisted, "unlisted").await;

        for status in ["revoked", "suspended"] {
            upsert_bound_member(&spy.inner, "human:alice", "owner", status, None, None);
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, &format!("unbound {status}")).await;
        }
        upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
        put_node(&spy.inner, "human:alice", &["status:suspended"], json!({}));
        let cb = callback_with_claims(
            &http,
            &idp,
            &format!("{base}/api/auth/oidc/start"),
            base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
        )
        .await;
        assert_rejected_no_creds(cb, StatusCode::FORBIDDEN, "unbound revoked-node").await;

        assert_eq!(spy.commit_count(), 0);
        assert_eq!(spy.ensure_count(), 0);
        assert!(dev.list_devices(None).unwrap().is_empty());
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec4_first_login_cas_bind_legacy_policy_read_only_and_conflicts() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();

        // 1. Full-schema unbound row + DeclarativePolicyEngine immutable_cols: binds via TablePut,
        //    preserves metadata, bumps acl_epoch, and rejects subsequent sub-mallory.
        {
            let spy = SpyMemberBackend::new();
            ensure_full_members_table(&spy.inner);
            upsert_member_with_meta(
                &spy.inner,
                "human:alice",
                ("owner", "active"),
                (None, None),
                Some("human:inviter"),
                1_650_000_000_777,
            );
            let mut rbac = PolicyRbacDoc {
                enabled: true,
                members_table: Some("store_members".into()),
                ..Default::default()
            };
            rbac.table_rules.insert(
                "store_members".into(),
                RbacTableRule {
                    read_min_role: Some(PolicyRole::Agent),
                    write_min_role: Some(PolicyRole::Admin),
                    admin_max_role_value: Some(PolicyRole::Member),
                    role_col: Some("role".into()),
                    status_col: Some("status".into()),
                    immutable_cols: vec!["external_iss".into(), "external_sub".into()],
                    last_owner_guard: true,
                    silent_forbidden: true,
                    ..Default::default()
                },
            );
            put_node(
                &spy.inner,
                POLICY_RBAC,
                &["policy"],
                serde_json::to_value(&rbac).unwrap(),
            );
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: true,
                read_only: false,
                dev: None,
                owner_token: Some(("tok-alice", "human:alice")),
            })
            .await;
            let base = handle.base_url();
            let epoch0 = read_acl_epoch(&http, &base, "tok-alice").await;
            spy.reset_counts();

            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&format!("{issuer}/"), "Sub-Alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_eq!(cb.status(), StatusCode::OK);
            assert_eq!(spy.ensure_count(), 1);
            assert_eq!(spy.commit_count(), 1);
            let rec = spy.recorded.lock().unwrap()[0].clone();
            assert_eq!(rec.caller, "store");
            assert_eq!(
                rec.pre,
                vec![Precondition::TableVersion {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:alice".into()),
                    expected: 1,
                }]
            );
            assert!(matches!(
                rec.ops.as_slice(),
                [CommitOp::TablePut { table, silent: false, .. }] if table == "store_members"
            ));
            let epoch1 = read_acl_epoch(&http, &base, "tok-alice").await;
            assert!(epoch1 > epoch0, "acl_epoch must bump: {epoch0} -> {epoch1}");

            let row = read_member(&spy.inner, "human:alice").unwrap();
            assert_eq!(row.columns.get("external_iss"), Some(&SqlVal::Text(issuer.clone())));
            assert_eq!(row.columns.get("external_sub"), Some(&SqlVal::Text("Sub-Alice-1".into())));
            assert_eq!(row.columns.get("role"), Some(&SqlVal::Text("owner".into())));
            assert_eq!(row.columns.get("status"), Some(&SqlVal::Text("active".into())));
            assert_eq!(row.columns.get("invited_by"), Some(&SqlVal::Text("human:inviter".into())));
            assert_eq!(row.columns.get("joined_at_ms"), Some(&SqlVal::Int(1_650_000_000_777)));
            assert_eq!(row.version, Some(2));

            // Subsequent login as alice with sub-mallory returns 403 with 0 writes.
            spy.reset_counts();
            let mallory = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-mallory", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(mallory, StatusCode::FORBIDDEN, "sub-mallory").await;
            assert_eq!(spy.commit_count(), 0);
            assert_eq!(spy.ensure_count(), 0);

            // Also verify DeclarativePolicyEngine directly blocks mutating the bound column
            // for a non-store Owner caller while permitting TablePut on a null-bound row.
            let hooked = Store::from_backend(Arc::new(spy.inner.clone()));
            let owner_caller = Caller::raw("human:alice");
            upsert_bound_member(&spy.inner, "human:bob", "member", "active", None, None);
            let mut bob_vals = read_member(&spy.inner, "human:bob").unwrap().columns;
            bob_vals.insert("external_iss".into(), SqlVal::Text(issuer.clone()));
            bob_vals.insert("external_sub".into(), SqlVal::Text("sub-bob-1".into()));
            hooked
                .commit_as(
                    &owner_caller,
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:bob".into()),
                        values: bob_vals,
                        actor: "human:alice".into(),
                        silent: false,
                    }],
                )
                .expect("TablePut null -> non-null allowed by immutable_cols");
            let mut mutate_vals = row.columns.clone();
            mutate_vals.insert("external_sub".into(), SqlVal::Text("sub-other".into()));
            assert!(hooked
                .commit_as(
                    &owner_caller,
                    &[],
                    &[CommitOp::TablePut {
                        table: "store_members".into(),
                        pk: SqlVal::Text("human:alice".into()),
                        values: mutate_vals,
                        actor: "human:alice".into(),
                        silent: false,
                    }],
                )
                .is_err());
            handle.shutdown().await.unwrap();
        }

        //    (also test missing/Null joined_at_ms filled with now_ms)
        // 2. Legacy 3-column store_members table upgrades additively and binds.
        {
            let spy = SpyMemberBackend::new();
            ensure_and_upsert_member(&spy.inner, "human:alice", "admin", "active");
            ensure_and_upsert_member(&spy.inner, "human:carol", "member", "active");
            ensure_and_upsert_member(&spy.inner, "human:dave", "member", "active");
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: true,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();
            spy.reset_counts();
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_eq!(cb.status(), StatusCode::OK);
            assert_eq!(spy.ensure_count(), 1);
            assert_eq!(spy.commit_count(), 1);
            let row = read_member(&spy.inner, "human:alice").unwrap();
            assert_eq!(row.columns.get("external_iss"), Some(&SqlVal::Text(issuer.clone())));
            assert_eq!(row.columns.get("external_sub"), Some(&SqlVal::Text("sub-alice-1".into())));
            assert_eq!(row.columns.get("role"), Some(&SqlVal::Text("admin".into())));
            assert_eq!(row.columns.get("status"), Some(&SqlVal::Text("active".into())));
            assert!(matches!(row.columns.get("joined_at_ms"), Some(SqlVal::Int(_))));

            for (user, joined_override) in [("carol", None), ("dave", Some(SqlVal::Null))] {
                let pk = format!("human:{user}");
                let mut ov = read_member(&spy.inner, &pk).unwrap();
                match joined_override {
                    Some(v) => {
                        ov.columns.insert("joined_at_ms".into(), v);
                    }
                    None => {
                        ov.columns.remove("joined_at_ms");
                    }
                }
                spy.set_row_override(&pk, ov);
                let before = epoch_now_ms();
                let resp = callback_with_claims(
                    &http,
                    &idp,
                    &format!("{base}/api/auth/oidc/start"),
                    base_claims(&issuer, &format!("sub-{user}-1"), user, &format!("{user}@example.com")),
                )
                .await;
                assert_eq!(resp.status(), StatusCode::OK, "joined_at_ms {user}");
                spy.clear_overrides();
                let saved = read_member(&spy.inner, &pk).unwrap();
                let Some(SqlVal::Int(joined)) = saved.columns.get("joined_at_ms") else {
                    panic!("expected Int joined_at_ms for {user}");
                };
                assert!(*joined >= before, "{user}: joined={joined} < before={before}");
            }
            handle.shutdown().await.unwrap();
        }

        // 3. read_only: unbound -> 403 (0 writes/ensure); already-bound -> 200 (0 writes/ensure).
        {
            let spy = SpyMemberBackend::new();
            ensure_full_members_table(&spy.inner);
            upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            upsert_bound_member(
                &spy.inner,
                "human:bob",
                "member",
                "active",
                Some(&issuer),
                Some("sub-bob-1"),
            );
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: true,
                read_only: true,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();
            spy.reset_counts();
            let ro_unbound = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(ro_unbound, StatusCode::FORBIDDEN, "ro unbound").await;
            let ro_bound = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-bob-1", "bob", "bob@example.com"),
            )
            .await;
            assert_eq!(ro_bound.status(), StatusCode::OK);
            assert_eq!(spy.commit_count(), 0);
            assert_eq!(spy.ensure_count(), 0);
            handle.shutdown().await.unwrap();
        }

        // 4. CAS conflicts (same-sub retry -> 200, diff-sub -> 403, revoked -> 403,
        //    exhausted 4x -> 409) and non-conflict CommitError on remote RPC (403 / 500).
        {
            let spy = SpyMemberBackend::new();
            ensure_full_members_table(&spy.inner);
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: true,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();

            // Same (iss, sub) bound concurrently -> retry succeeds (200).
            upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            let iss_c = issuer.clone();
            spy.reset_counts();
            spy.push_interceptor(move |inner| {
                upsert_bound_member(
                    inner,
                    "human:alice",
                    "owner",
                    "active",
                    Some(&iss_c),
                    Some("sub-alice-1"),
                );
                None
            });
            let ok = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_eq!(ok.status(), StatusCode::OK);
            assert_eq!(spy.commit_count(), 1);

            // Different sub bound concurrently -> 403.
            upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            let iss_c = issuer.clone();
            spy.reset_counts();
            spy.push_interceptor(move |inner| {
                upsert_bound_member(
                    inner,
                    "human:alice",
                    "owner",
                    "active",
                    Some(&iss_c),
                    Some("sub-other"),
                );
                None
            });
            let diff = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(diff, StatusCode::FORBIDDEN, "cas diff-sub").await;

            // Concurrent revocation -> 403.
            upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            spy.reset_counts();
            spy.push_interceptor(|inner| {
                upsert_bound_member(inner, "human:alice", "owner", "revoked", None, None);
                None
            });
            let rev = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(rev, StatusCode::FORBIDDEN, "cas revoked").await;

            // Exhausted 4x PreconditionFailed -> 409.
            upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
            spy.reset_counts();
            for _ in 0..4 {
                spy.push_interceptor(|_| {
                    Some(CommitError::PreconditionFailed("version race".into()))
                });
            }
            let exh = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_rejected_no_creds(exh, StatusCode::CONFLICT, "cas exhausted").await;
            assert_eq!(spy.commit_count(), 4);
            handle.shutdown().await.unwrap();

            // Remote RPC rejecting Caller::store() -> PermissionDenied (403), Backend (500).
            let remote = SpyMemberBackend::new_remote();
            ensure_full_members_table(&remote.inner);
            upsert_bound_member(&remote.inner, "human:alice", "owner", "active", None, None);
            let rhandle = spawn_server(ServerOpts {
                backend: Arc::clone(&remote) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: true,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let rbase = rhandle.base_url();
            for (err, want) in [
                (
                    CommitError::PermissionDenied("remote rejects store caller".into()),
                    StatusCode::FORBIDDEN,
                ),
                (CommitError::Backend("rpc down".into()), StatusCode::INTERNAL_SERVER_ERROR),
            ] {
                remote.reset_counts();
                remote.push_interceptor(move |_| Some(err));
                let resp = callback_with_claims(
                    &http,
                    &idp,
                    &format!("{rbase}/api/auth/oidc/start"),
                    base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
                )
                .await;
                assert_rejected_no_creds(resp, want, &format!("remote {want}")).await;
                assert_eq!(remote.commit_count(), 1);
                assert_eq!(remote.recorded.lock().unwrap()[0].caller, "store");
            }
            rhandle.shutdown().await.unwrap();
        }

        // 5. SingleUser and empty-roster MultiUser perform 0 writes and 0 ensure_table_spec calls.
        for (server_mu, want) in [(false, StatusCode::OK), (true, StatusCode::FORBIDDEN)] {
            let spy = SpyMemberBackend::new();
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();
            spy.reset_counts();
            let cb = callback_with_claims(
                &http,
                &idp,
                &format!("{base}/api/auth/oidc/start"),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_eq!(cb.status(), want, "empty server_mu={server_mu}");
            assert_eq!(spy.commit_count(), 0, "empty server_mu={server_mu}");
            assert_eq!(spy.ensure_count(), 0, "empty server_mu={server_mu}");
            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec5_pending_mobile_code_reverifies_binding_and_roster_transitions() {
        let (issuer, idp) = spawn_mock_idp().await;
        let http = no_redirect_client();
        let verifier = "p".repeat(48);

        // 1. bound_on_callback = true: drift between callback and exchange fails 403 (0 writes,
        //    0 device/Bearer tokens), with and without device_auth (even when server_mu = false
        //    and all store_members rows are deleted).
        for with_dev in [false, true] {
            for drift in [
                "deleted-row",
                "deleted-all",
                "replaced-unbound",
                "replaced-diff-sub",
                "replaced-diff-iss",
                "moved-to-bob",
                "duplicated",
            ] {
                let ctx = format!("dev={with_dev} drift={drift}");
                let spy = SpyMemberBackend::new();
                ensure_full_members_table(&spy.inner);
                upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
                upsert_bound_member(&spy.inner, "human:bob", "owner", "active", None, None);
                let dir = tempfile::tempdir().unwrap();
                let dev = with_dev.then(|| DeviceAuthStore::open(dir.path()).unwrap());
                let handle = spawn_server(ServerOpts {
                    backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                    oidc: make_test_oidc_config(&issuer),
                    server_mu: false,
                    read_only: false,
                    dev: dev.as_ref(),
                    owner_token: None,
                })
                .await;
                let base = handle.base_url();

                let mob = callback_with_claims(
                    &http,
                    &idp,
                    &mobile_start_url(&base, &verifier),
                    base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
                )
                .await;
                assert_eq!(mob.status(), StatusCode::FOUND, "{ctx} callback");
                let code = query_param(
                    mob.headers().get(header::LOCATION).unwrap().to_str().unwrap(),
                    "code",
                );

                match drift {
                    "deleted-row" => delete_member(&spy.inner, "human:alice"),
                    "deleted-all" => {
                        delete_member(&spy.inner, "human:alice");
                        delete_member(&spy.inner, "human:bob");
                    }
                    "replaced-unbound" => {
                        upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
                    }
                    "replaced-diff-sub" => {
                        upsert_bound_member(
                            &spy.inner,
                            "human:alice",
                            "owner",
                            "active",
                            Some(&issuer),
                            Some("sub-other"),
                        );
                    }
                    "replaced-diff-iss" => {
                        upsert_bound_member(
                            &spy.inner,
                            "human:alice",
                            "owner",
                            "active",
                            Some("https://other.idp"),
                            Some("sub-alice-1"),
                        );
                    }
                    "moved-to-bob" => {
                        upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
                        upsert_bound_member(
                            &spy.inner,
                            "human:bob",
                            "owner",
                            "active",
                            Some(&issuer),
                            Some("sub-alice-1"),
                        );
                    }
                    "duplicated" => {
                        upsert_bound_member(
                            &spy.inner,
                            "human:bob",
                            "owner",
                            "active",
                            Some(&issuer),
                            Some("sub-alice-1"),
                        );
                    }
                    _ => unreachable!(),
                }

                spy.reset_counts();
                let ex = exchange_code(&http, &base, &code, &verifier).await;
                assert_rejected_no_creds(ex, StatusCode::FORBIDDEN, &ctx).await;
                assert_eq!(spy.commit_count(), 0, "{ctx} 0 commits");
                assert_eq!(spy.ensure_count(), 0, "{ctx} 0 ensure");
                if let Some(ref d) = dev {
                    assert!(d.list_devices(None).unwrap().is_empty(), "{ctx} 0 devices");
                }
                handle.shutdown().await.unwrap();
            }
        }

        // 2. bound_on_callback = false (SingleUser callback), then store_members populated before
        //    exchange: rejects unlisted/mismatched/moved, matches already-bound, binds unbound.
        for case in ["unlisted", "mismatched", "moved-to-bob", "matched", "unbound-bind"] {
            let spy = SpyMemberBackend::new();
            let handle = spawn_server(ServerOpts {
                backend: Arc::clone(&spy) as Arc<dyn StoreBackend>,
                oidc: make_test_oidc_config(&issuer),
                server_mu: false,
                read_only: false,
                dev: None,
                owner_token: None,
            })
            .await;
            let base = handle.base_url();

            spy.reset_counts();
            let mob = callback_with_claims(
                &http,
                &idp,
                &mobile_start_url(&base, &verifier),
                base_claims(&issuer, "sub-alice-1", "alice", "alice@example.com"),
            )
            .await;
            assert_eq!(mob.status(), StatusCode::FOUND, "su {case} cb");
            assert_eq!(spy.commit_count(), 0, "su {case} cb 0 writes");
            let code = query_param(
                mob.headers().get(header::LOCATION).unwrap().to_str().unwrap(),
                "code",
            );

            ensure_full_members_table(&spy.inner);
            match case {
                "unlisted" => {
                    upsert_bound_member(&spy.inner, "human:bob", "owner", "active", None, None);
                }
                "mismatched" => {
                    upsert_bound_member(
                        &spy.inner,
                        "human:alice",
                        "owner",
                        "active",
                        Some(&issuer),
                        Some("sub-other"),
                    );
                }
                "moved-to-bob" => {
                    upsert_bound_member(&spy.inner, "human:alice", "owner", "active", None, None);
                    upsert_bound_member(
                        &spy.inner,
                        "human:bob",
                        "owner",
                        "active",
                        Some(&issuer),
                        Some("sub-alice-1"),
                    );
                }
                "matched" => {
                    upsert_bound_member(
                        &spy.inner,
                        "human:alice",
                        "guest",
                        "active",
                        Some(&issuer),
                        Some("sub-alice-1"),
                    );
                }
                "unbound-bind" => {
                    upsert_bound_member(&spy.inner, "human:alice", "member", "active", None, None);
                }
                _ => unreachable!(),
            }

            spy.reset_counts();
            let ex = exchange_code(&http, &base, &code, &verifier).await;
            match case {
                "matched" => {
                    assert_eq!(ex.status(), StatusCode::OK, "su matched");
                    let body: Value = ex.json().await.unwrap();
                    assert_eq!(body["principal"], "human:alice");
                    assert_eq!(body["scope"], "read_only");
                    assert_eq!(spy.commit_count(), 0);
                }
                "unbound-bind" => {
                    assert_eq!(ex.status(), StatusCode::OK, "su unbound-bind");
                    assert_eq!(spy.commit_count(), 1);
                    let row = read_member(&spy.inner, "human:alice").unwrap();
                    assert_eq!(
                        row.columns.get("external_iss"),
                        Some(&SqlVal::Text(issuer.clone()))
                    );
                    assert_eq!(
                        row.columns.get("external_sub"),
                        Some(&SqlVal::Text("sub-alice-1".into()))
                    );
                }
                _ => {
                    assert_rejected_no_creds(ex, StatusCode::FORBIDDEN, &format!("su {case}")).await;
                    assert_eq!(spy.commit_count(), 0, "su {case} 0 commits");
                    assert_eq!(spy.ensure_count(), 0, "su {case} 0 ensure");
                }
            }
            handle.shutdown().await.unwrap();
        }
    }
}

mod ambient_sso_liveness_and_acl_epoch_sse {
    use super::oidc_revocation_and_chain_isolation::{mint_oidc_cookie_as, spawn_slow_poll_server};
    use super::*;
    use async_trait::async_trait;
    use impromptu_core::state::StoreEvent;
    use impromptu_store::{mint_store_auth_token, Caller, StoreReadResult};
    use impromptu_store_http::{
        AuthBackend, AuthCredential, AuthError, AuthenticatedIdentity, DenyAllAuthBackend,
        HmacTokenAuthBackend, StoreHttpUnixHandle,
    };
    use reqwest::header;
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::thread::ThreadId;
    use tokio_util::sync::CancellationToken;

    const PROXY_HDR: &str = "x-auth-request-email";
    const SECRET: [u8; 32] = [0x61u8; 32];

    struct CountingFailAuth {
        instance_id: String,
        active_calls: AtomicUsize,
        token_calls: AtomicUsize,
        cancelled: CancellationToken,
    }

    impl CountingFailAuth {
        fn new(instance_id: &str) -> Arc<Self> {
            let cancelled = CancellationToken::new();
            cancelled.cancel();
            Arc::new(Self {
                instance_id: instance_id.to_string(),
                active_calls: AtomicUsize::new(0),
                token_calls: AtomicUsize::new(0),
                cancelled,
            })
        }

        fn counts(&self) -> (usize, usize) {
            (
                self.active_calls.load(Ordering::SeqCst),
                self.token_calls.load(Ordering::SeqCst),
            )
        }
    }

    #[async_trait]
    impl AuthBackend for CountingFailAuth {
        fn instance_id(&self) -> &str {
            &self.instance_id
        }

        async fn authenticate(
            &self,
            _credential: &AuthCredential,
        ) -> Result<AuthenticatedIdentity, AuthError> {
            Err(AuthError::InvalidCredential)
        }

        async fn is_active(&self, _identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
            self.active_calls.fetch_add(1, Ordering::SeqCst);
            Err(AuthError::Internal("secret-counting-auth-err".into()))
        }

        fn revocation_token(&self, _identity: &AuthenticatedIdentity) -> Option<CancellationToken> {
            self.token_calls.fetch_add(1, Ordering::SeqCst);
            Some(self.cancelled.clone())
        }
    }

    struct MemberFaultBackend {
        inner: MemoryBackend,
        fail_members_read: AtomicBool,
        record_threads: AtomicBool,
        member_read_threads: Mutex<Vec<ThreadId>>,
    }

    impl MemberFaultBackend {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                fail_members_read: AtomicBool::new(false),
                record_threads: AtomicBool::new(false),
                member_read_threads: Mutex::new(Vec::new()),
            })
        }

        fn start_recording_threads(&self) {
            self.member_read_threads.lock().unwrap().clear();
            self.record_threads.store(true, Ordering::SeqCst);
        }

        fn take_threads(&self) -> Vec<ThreadId> {
            self.record_threads.store(false, Ordering::SeqCst);
            std::mem::take(&mut *self.member_read_threads.lock().unwrap())
        }
    }

    impl StoreBackend for MemberFaultBackend {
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

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            self.inner.read(req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            if spec.name == "store_members" {
                if self.record_threads.load(Ordering::SeqCst) {
                    self.member_read_threads
                        .lock()
                        .unwrap()
                        .push(std::thread::current().id());
                }
                if self.fail_members_read.load(Ordering::SeqCst) {
                    return Err("secret-store-members-io-error".into());
                }
            }
            self.inner.try_read_table_spec(spec, req)
        }

        fn subscribe(
            &self,
            handles: &[impromptu_store::Handle],
        ) -> impromptu_store::StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
            self.inner.subscribe_all()
        }
    }

    struct TargetAclAuthorizer {
        needle: &'static str,
    }

    impl ReadAuthorizer for TargetAclAuthorizer {
        fn name(&self) -> &str {
            "target-acl"
        }

        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            _node: &Node,
            _read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            Ok(true)
        }

        fn on_event(&self, ev: &StoreEvent) -> bool {
            ev.target.contains(self.needle)
        }
    }

    fn full_member_values(principal: &str, role: &str, status: &str) -> BTreeMap<String, SqlVal> {
        let now_ms = epoch_now_ms();
        BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("external_iss".into(), SqlVal::Null),
            ("external_sub".into(), SqlVal::Null),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
            ("invited_by".into(), SqlVal::Text(principal.into())),
            ("joined_at_ms".into(), SqlVal::Int(now_ms)),
            ("updated_at_ms".into(), SqlVal::Int(now_ms)),
        ])
    }

    struct AmbientOpts<'a> {
        backend: Arc<dyn StoreBackend>,
        auth_backend: Arc<dyn AuthBackend>,
        server_mu: bool,
        proxy_scope: DeviceScope,
        poll_ms: u64,
        heartbeat_ms: u64,
        ts_sock: &'a std::path::Path,
        serve_sock: &'a std::path::Path,
        uid: u32,
        read_only_users: Vec<String>,
        authorizer: Option<Arc<dyn ReadAuthorizer>>,
    }

    async fn spawn_ambient_pair(opts: AmbientOpts<'_>) -> (StoreHttpHandle, StoreHttpUnixHandle) {
        let cfg = StoreHttpConfig {
            trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
            sse_revocation_poll_ms: opts.poll_ms,
            sse_heartbeat_ms: opts.heartbeat_ms,
            sse_catchup_poll_ms: 50,
            auth: AuthConfig {
                proxy: ProxyAuthConfig {
                    enabled: true,
                    header: PROXY_HDR.into(),
                    allowed_domains: vec!["example.com".into()],
                    default_scope: opts.proxy_scope,
                },
                tailscale: TailscaleIdentityConfig {
                    identity_auth: true,
                    serve_socket: opts.serve_sock.display().to_string(),
                    tailscaled_socket: opts.ts_sock.display().to_string(),
                    expected_daemon_uid: Some(opts.uid),
                    allow_users: vec![
                        "alice@example.com".into(),
                        "bob@example.com".into(),
                        "stranger@example.com".into(),
                    ],
                    read_only_users: opts.read_only_users,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..Default::default()
        };
        let mut sa = StoreServerAuth::with_secret(SECRET, None).with_multi_user(opts.server_mu);
        if let Some(authz) = opts.authorizer {
            sa = sa.with_read_authorizer(authz);
        }
        let srv = StoreHttpServer::builder(opts.backend)
            .config(cfg)
            .server_auth(sa)
            .auth_backend(opts.auth_backend)
            .build()
            .unwrap();
        let tcp = srv
            .clone()
            .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
            .unwrap();
        let unix = srv
            .spawn_tailscale_unix(
                TailscaleServeUnixListener::bind(opts.serve_sock, opts.uid).unwrap(),
            )
            .unwrap();
        (tcp, unix)
    }

    enum SseConn {
        Http(reqwest::Response),
        Unix { stream: UnixStream, tail: String },
    }

    impl SseConn {
        async fn next_text(&mut self) -> Option<String> {
            match self {
                Self::Http(resp) => match resp.chunk().await {
                    Ok(Some(bytes)) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    Ok(None) | Err(_) => None,
                },
                Self::Unix { stream, tail } => {
                    if tail.ends_with("\r\n0\r\n\r\n") || tail.as_str() == "0\r\n\r\n" {
                        return None;
                    }
                    let mut buf = vec![0u8; 4096];
                    match stream.read(&mut buf).await {
                        Ok(0) | Err(_) => None,
                        Ok(n) => {
                            let s = String::from_utf8_lossy(&buf[..n]).into_owned();
                            tail.push_str(&s);
                            if tail.len() > 32 {
                                let keep = tail.len() - 16;
                                let start = (keep..=tail.len())
                                    .find(|&i| tail.is_char_boundary(i))
                                    .unwrap_or(tail.len());
                                tail.drain(..start);
                            }
                            Some(s)
                        }
                    }
                }
            }
        }

        async fn stay_open_collect(&mut self, dur: Duration, ctx: &str) -> String {
            let mut acc = String::new();
            let deadline = tokio::time::Instant::now() + dur;
            loop {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                if rem.is_zero() {
                    return acc;
                }
                match tokio::time::timeout(rem, self.next_text()).await {
                    Err(_) => return acc,
                    Ok(Some(chunk)) => acc.push_str(&chunk),
                    Ok(None) => panic!("SSE closed early ({ctx}); received: {acc:?}"),
                }
            }
        }

        async fn read_until(&mut self, needle: &str, dur: Duration, ctx: &str) -> String {
            let mut acc = String::new();
            let deadline = tokio::time::Instant::now() + dur;
            while !acc.contains(needle) {
                let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                assert!(!rem.is_zero(), "timed out waiting for {needle:?} ({ctx}); got {acc:?}");
                match tokio::time::timeout(rem, self.next_text()).await {
                    Err(_) => panic!("timed out waiting for {needle:?} ({ctx}); got {acc:?}"),
                    Ok(Some(chunk)) => acc.push_str(&chunk),
                    Ok(None) => panic!("SSE closed before {needle:?} ({ctx}); got {acc:?}"),
                }
            }
            acc
        }

        async fn drain_until_closed(mut self, dur: Duration, ctx: &str) -> String {
            let mut acc = String::new();
            let res = tokio::time::timeout(dur, async {
                while let Some(chunk) = self.next_text().await {
                    acc.push_str(&chunk);
                }
            })
            .await;
            assert!(res.is_ok(), "SSE stayed open past {dur:?} ({ctx}); got {acc:?}");
            acc
        }
    }

    async fn open_http_sse(
        http: &Client,
        base: &str,
        path: &str,
        headers: &[(&str, &str)],
        ctx: &str,
    ) -> SseConn {
        let mut req = http.get(format!("{base}{path}"));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "open {ctx}");
        let mut conn = SseConn::Http(resp);
        let _ = conn.read_until("event: hello", Duration::from_secs(2), ctx).await;
        conn
    }

    async fn open_unix_sse(
        sock: &std::path::Path,
        path: &str,
        ip: &str,
        login: &str,
        extra_headers: &str,
        ctx: &str,
    ) -> SseConn {
        let mut stream = UnixStream::connect(sock).await.unwrap();
        let req = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: {ip}\r\nTailscale-User-Login: {login}\r\n{extra_headers}Connection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut conn = SseConn::Unix {
            stream,
            tail: String::new(),
        };
        let init = conn.read_until("event: hello", Duration::from_secs(2), ctx).await;
        assert!(init.starts_with("HTTP/1.1 200"), "open unix {ctx}: {init:?}");
        conn
    }

    async fn post_proxy_trace(http: &Client, base: &str, email: &str, marker: &str) {
        let resp = http
            .post(format!("{base}/api/v1/traces"))
            .header(PROXY_HDR, email)
            .header(header::ORIGIN, base)
            .json(&json!({
                "entries": [{
                    "agent_id": "w1",
                    "kind": "tool.call",
                    "payload": { "summary": marker }
                }]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED, "post trace {marker}");
    }

    async fn post_proxy_commit(http: &Client, base: &str, email: &str, ops: Vec<CommitOp>) {
        let resp = http
            .post(format!("{base}/api/v1/commit"))
            .header(PROXY_HDR, email)
            .header(header::ORIGIN, base)
            .json(&json!({ "preconditions": [], "ops": ops }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "proxy commit");
    }

    #[tokio::test]
    async fn ec1_ambient_sse_survives_fast_polls_with_zero_auth_backend_calls() {
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        spawn_mock_tailscaled(&ts_sock);
        let http = no_redirect_client();

        let mut idx = 0usize;
        for server_mu in [true, false] {
            for kind in ["deny", "digest", "counting"] {
                idx += 1;
                let ctx = format!("mu={server_mu} auth={kind}");
                let backend = Arc::new(MemoryBackend::new());
                if server_mu {
                    ensure_full_members_table(&backend);
                    upsert_full_member(&backend, "human:alice", "member", "active");
                }
                let counting = (kind == "counting").then(|| CountingFailAuth::new("inst_ec1"));
                let auth_backend: Arc<dyn AuthBackend> = match kind {
                    "deny" => Arc::new(DenyAllAuthBackend::new("inst_ec1")),
                    "digest" => Arc::new(DigestTokenAuthBackend::new("inst_ec1")),
                    "counting" => counting.clone().unwrap(),
                    _ => unreachable!(),
                };
                let serve_sock = dir.path().join(format!("s{idx}.sock"));
                let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                    backend: backend.clone(),
                    auth_backend,
                    server_mu,
                    proxy_scope: DeviceScope::Full,
                    poll_ms: 50,
                    heartbeat_ms: 100,
                    ts_sock: &ts_sock,
                    serve_sock: &serve_sock,
                    uid,
                    read_only_users: Vec::new(),
                    authorizer: None,
                })
                .await;
                let base = tcp.base_url();
                let ph = [(PROXY_HDR, "alice@example.com")];

                let mut p_ev =
                    open_http_sse(&http, &base, "/api/v1/events", &ph, &format!("{ctx} p-ev"))
                        .await;
                let mut p_rel = open_http_sse(
                    &http,
                    &base,
                    "/api/v1/relay/events?tab_id=tab-p",
                    &ph,
                    &format!("{ctx} p-rel"),
                )
                .await;
                let mut p_tr = open_http_sse(
                    &http,
                    &base,
                    "/api/v1/traces/stream",
                    &ph,
                    &format!("{ctx} p-tr"),
                )
                .await;
                let mut u_ev = open_unix_sse(
                    &serve_sock,
                    "/api/v1/events",
                    "100.64.0.1",
                    "alice@example.com",
                    "",
                    &format!("{ctx} u-ev"),
                )
                .await;
                let mut u_rel = open_unix_sse(
                    &serve_sock,
                    "/api/v1/relay/events?tab_id=tab-u",
                    "100.64.0.1",
                    "alice@example.com",
                    "",
                    &format!("{ctx} u-rel"),
                )
                .await;
                let mut u_tr = open_unix_sse(
                    &serve_sock,
                    "/api/v1/traces/stream",
                    "100.64.0.1",
                    "alice@example.com",
                    "",
                    &format!("{ctx} u-tr"),
                )
                .await;

                let wait = Duration::from_millis(260);
                let (c_pe, c_pr, c_pt, c_ue, c_ur, c_ut) = (
                    format!("{ctx} p-ev"),
                    format!("{ctx} p-rel"),
                    format!("{ctx} p-tr"),
                    format!("{ctx} u-ev"),
                    format!("{ctx} u-rel"),
                    format!("{ctx} u-tr"),
                );
                let (pe, pr, pt, ue, ur, ut) = tokio::join!(
                    p_ev.stay_open_collect(wait, &c_pe),
                    p_rel.stay_open_collect(wait, &c_pr),
                    p_tr.stay_open_collect(wait, &c_pt),
                    u_ev.stay_open_collect(wait, &c_ue),
                    u_rel.stay_open_collect(wait, &c_ur),
                    u_tr.stay_open_collect(wait, &c_ut),
                );
                for (name, buf) in [
                    ("p-ev", &pe),
                    ("p-rel", &pr),
                    ("p-tr", &pt),
                    ("u-ev", &ue),
                    ("u-rel", &ur),
                    ("u-tr", &ut),
                ] {
                    assert!(buf.contains("event: heartbeat"), "{ctx} {name} missing hb: {buf:?}");
                }

                // Live event and trace frames arrive after multiple 50ms poll ticks.
                let node_id = format!("n:live-{idx}");
                put_node(&backend, &node_id, &["pub"], json!({ "ok": true }));
                let trace_marker = format!("trace-live-{idx}");
                post_proxy_trace(&http, &base, "alice@example.com", &trace_marker).await;
                let (l_pe, l_ue, l_pt, l_ut) = (
                    format!("{ctx} p-ev live"),
                    format!("{ctx} u-ev live"),
                    format!("{ctx} p-tr live"),
                    format!("{ctx} u-tr live"),
                );
                tokio::join!(
                    p_ev.read_until(&node_id, Duration::from_secs(2), &l_pe),
                    u_ev.read_until(&node_id, Duration::from_secs(2), &l_ue),
                    p_tr.read_until(&trace_marker, Duration::from_secs(2), &l_pt),
                    u_tr.read_until(&trace_marker, Duration::from_secs(2), &l_ut),
                );

                if let Some(c) = counting {
                    assert_eq!(c.counts(), (0, 0), "{ctx} unexpected AuthBackend calls");
                }
                drop((p_ev, p_rel, p_tr, u_ev, u_rel, u_tr));
                tcp.shutdown().await.unwrap();
                unix.shutdown().await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn ec2_ambient_audit_export_owner_allowed_and_restricted_callers_denied() {
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        spawn_mock_tailscaled(&ts_sock);
        let http = no_redirect_client();

        for (idx, kind) in ["deny", "digest", "counting"].into_iter().enumerate() {
            let backend = Arc::new(MemoryBackend::new());
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "admin", "active");
            let counting = (kind == "counting").then(|| CountingFailAuth::new("inst_ec2"));
            let auth_backend: Arc<dyn AuthBackend> = match kind {
                "deny" => Arc::new(DenyAllAuthBackend::new("inst_ec2")),
                "digest" => Arc::new(DigestTokenAuthBackend::new("inst_ec2")),
                "counting" => counting.clone().unwrap(),
                _ => unreachable!(),
            };
            let serve_sock = dir.path().join(format!("ae{idx}.sock"));
            let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                backend: backend.clone(),
                auth_backend,
                server_mu: true,
                proxy_scope: DeviceScope::Owner,
                poll_ms: 2_000,
                heartbeat_ms: 1_000,
                ts_sock: &ts_sock,
                serve_sock: &serve_sock,
                uid,
                read_only_users: Vec::new(),
                authorizer: None,
            })
            .await;
            let base = tcp.base_url();

            let r = http
                .get(format!("{base}/api/v1/audit/export"))
                .header(PROXY_HDR, "alice@example.com")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "proxy owner {kind}");

            let (u_st, u_body) = send_raw_unix_http(
                &serve_sock,
                "GET /api/v1/audit/export HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(u_st, 200, "unix owner {kind}: {u_body}");

            // Non-owner roles (admin, member, guest) -> 403.
            for role in ["admin", "member", "guest"] {
                upsert_full_member(&backend, "human:bob", role, "active");
                let r = http
                    .get(format!("{base}/api/v1/audit/export"))
                    .header(PROXY_HDR, "bob@example.com")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy {role} {kind}");
            }

            // Revoked, suspended, and 4-tag-revoked owner -> 403.
            for status in ["revoked", "suspended"] {
                upsert_full_member(&backend, "human:bob", "owner", status);
                let r = http
                    .get(format!("{base}/api/v1/audit/export"))
                    .header(PROXY_HDR, "bob@example.com")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy {status} {kind}");
            }
            upsert_full_member(&backend, "human:bob", "owner", "active");
            for tag in ["disabled", "status:suspended", "role:revoked", "rbac:denied"] {
                put_node(&backend, "human:bob", &[tag], json!({}));
                let r = http
                    .get(format!("{base}/api/v1/audit/export"))
                    .header(PROXY_HDR, "bob@example.com")
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy tag {tag} {kind}");
                delete_node(&backend, "human:bob");
            }

            // Unlisted MultiUser -> 403.
            let r = http
                .get(format!("{base}/api/v1/audit/export"))
                .header(PROXY_HDR, "stranger@example.com")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy unlisted {kind}");
            let (u_unlisted, _) = send_raw_unix_http(
                &serve_sock,
                "GET /api/v1/audit/export HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.4\r\nTailscale-User-Login: stranger@example.com\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(u_unlisted, 403, "unix unlisted {kind}");

            // Scope-bound ambient owner -> 403.
            let store = Store::from_backend(backend.clone());
            store
                .create_scope(&Caller::new("human:alice"), "proj-ae", "human:alice")
                .unwrap();
            let scopes = BTreeSet::from(["proj-ae".to_string()]);
            let stok = store
                .mint_scope_token(
                    &SECRET,
                    "human:alice",
                    scopes.clone(),
                    scopes,
                    store.now_ms() + 60_000,
                )
                .unwrap();
            let r = http
                .get(format!("{base}/api/v1/audit/export"))
                .header(PROXY_HDR, "alice@example.com")
                .header(SCOPE_TOKEN_HEADER, stok.as_str())
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy scoped {kind}");

            if let Some(c) = counting {
                assert_eq!(c.counts(), (0, 0), "audit export {kind} polled AuthBackend");
            }
            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }

        // DeviceScope::{Peer, ReadOnly} on active owner -> 403 (and Tailscale read_only_users).
        for (idx, ds) in [DeviceScope::Peer, DeviceScope::ReadOnly]
            .into_iter()
            .enumerate()
        {
            let backend = Arc::new(MemoryBackend::new());
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            let serve_sock = dir.path().join(format!("ds{idx}.sock"));
            let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                backend,
                auth_backend: Arc::new(DenyAllAuthBackend::new("inst_ec2_ds")),
                server_mu: true,
                proxy_scope: ds,
                poll_ms: 2_000,
                heartbeat_ms: 1_000,
                ts_sock: &ts_sock,
                serve_sock: &serve_sock,
                uid,
                read_only_users: vec!["alice@example.com".into()],
                authorizer: None,
            })
            .await;
            let r = http
                .get(format!("{}/api/v1/audit/export", tcp.base_url()))
                .header(PROXY_HDR, "alice@example.com")
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "proxy scope {ds:?}");
            let (u_ro, _) = send_raw_unix_http(
                &serve_sock,
                "GET /api/v1/audit/export HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(u_ro, 403, "unix read_only {ds:?}");
            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec3_backend_sso_revocation_and_ambient_plus_scope_token_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        spawn_mock_tailscaled(&ts_sock);
        let http = no_redirect_client();

        // 1. Tailscale first-owner claimed DeviceAuthStore cookies still close immediately on
        //    device revocation under 60s poll while the ambient Tailscale-Unix stream stays open.
        {
            let auth_dir = dir.path().join("ts_auth");
            let dev = DeviceAuthStore::open(&auth_dir).unwrap();
            let backend = Arc::new(MemoryBackend::new());
            let serve_sock = dir.path().join("claim.sock");
            let cfg = StoreHttpConfig {
                sse_revocation_poll_ms: 60_000,
                sse_heartbeat_ms: 100,
                auth: AuthConfig {
                    tailscale: TailscaleIdentityConfig {
                        identity_auth: true,
                        serve_socket: serve_sock.display().to_string(),
                        tailscaled_socket: ts_sock.display().to_string(),
                        expected_daemon_uid: Some(uid),
                        auto_claim_owner: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
                ..Default::default()
            };
            let srv = StoreHttpServer::builder(backend)
                .config(cfg)
                .server_auth(StoreServerAuth::with_secret(SECRET, None).with_multi_user(true))
                .device_auth(dev.clone())
                .build()
                .unwrap();
            let unix = srv
                .clone()
                .spawn_tailscale_unix(TailscaleServeUnixListener::bind(&serve_sock, uid).unwrap())
                .unwrap();
            let tcp = srv
                .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
                .unwrap();
            let base = tcp.base_url();

            let (st, raw_hdrs, body) = send_raw_unix_http_full(
                &serve_sock,
                "GET /api/auth/status HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(st, 200, "claim: {body}");
            let sess_cookie = extract_raw_set_cookie(&raw_hdrs, HOST_SESSION_COOKIE_NAME);
            let dev_cookie = extract_raw_set_cookie(&raw_hdrs, HOST_DEVICE_COOKIE_NAME);
            let device_id = dev.list_devices(None).unwrap()[0].device_id.clone();

            let c_ev = open_http_sse(
                &http,
                &base,
                "/api/v1/events",
                &[("cookie", &dev_cookie)],
                "claimed dev ev",
            )
            .await;
            let c_rel = open_http_sse(
                &http,
                &base,
                "/api/v1/relay/events?tab_id=tab-c",
                &[("cookie", &sess_cookie)],
                "claimed sess rel",
            )
            .await;
            let c_tr = open_http_sse(
                &http,
                &base,
                "/api/v1/traces/stream",
                &[("cookie", &dev_cookie)],
                "claimed dev tr",
            )
            .await;
            let mut amb_rel = open_unix_sse(
                &serve_sock,
                "/api/v1/relay/events?tab_id=tab-amb",
                "100.64.0.1",
                "alice@example.com",
                "",
                "ambient ts rel",
            )
            .await;
            let (ae_st, ae_body) = send_raw_unix_http(
                &serve_sock,
                "GET /api/v1/audit/export HTTP/1.1\r\nHost: localhost\r\nX-Forwarded-For: 100.64.0.1\r\nTailscale-User-Login: alice@example.com\r\nConnection: close\r\n\r\n",
            )
            .await;
            assert_eq!(ae_st, 200, "claimed ambient owner audit export: {ae_body}");

            dev.revoke_device(&device_id).unwrap();
            tokio::join!(
                c_ev.drain_until_closed(Duration::from_secs(2), "claimed dev ev close"),
                c_rel.drain_until_closed(Duration::from_secs(2), "claimed sess rel close"),
                c_tr.drain_until_closed(Duration::from_secs(2), "claimed dev tr close"),
            );
            let _ = amb_rel
                .stay_open_collect(Duration::from_millis(180), "ambient ts rel survives")
                .await;
            drop(amb_rel);
            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }

        // 2. OIDC session (is_external_sso + from_chain_secondary) still closes immediately on
        //    logout across all 3 SSE endpoints under 60s poll.
        {
            let (issuer, idp) = spawn_mock_idp().await;
            let backend = Arc::new(MemoryBackend::new());
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            let handle = spawn_slow_poll_server(
                backend,
                Arc::new(DenyAllAuthBackend::new("inst_ec3_oidc")),
                None,
                Some(&issuer),
                true,
                None,
            )
            .await;
            let base = handle.base_url();
            let (cookie, _) = mint_oidc_cookie_as(&http, &base, &idp, "alice").await;
            let ch = [("cookie", cookie.as_str())];
            let o_ev = open_http_sse(&http, &base, "/api/v1/events", &ch, "oidc ev").await;
            let o_rel =
                open_http_sse(&http, &base, "/api/v1/relay/events?tab_id=t-o", &ch, "oidc rel")
                    .await;
            let o_tr = open_http_sse(&http, &base, "/api/v1/traces/stream", &ch, "oidc tr").await;
            let out = http
                .post(format!("{base}/api/auth/logout"))
                .header(header::COOKIE, &cookie)
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap();
            assert_eq!(out.status(), StatusCode::OK);
            tokio::join!(
                o_ev.drain_until_closed(Duration::from_secs(2), "oidc ev close"),
                o_rel.drain_until_closed(Duration::from_secs(2), "oidc rel close"),
                o_tr.drain_until_closed(Duration::from_secs(2), "oidc tr close"),
            );
            handle.shutdown().await.unwrap();
        }

        // 3. Ambient caller + X-Imp-Scope-Token on DenyAllAuthBackend (SingleUser so
        //    principal_node_revoked_reason is strictly exercised via check_node_rev = true).
        {
            let backend = Arc::new(MemoryBackend::new());
            let store = Store::from_backend(backend.clone());
            store
                .create_scope(&Caller::new("human:alice"), "proj-s", "human:alice")
                .unwrap();
            let scopes = BTreeSet::from(["proj-s".to_string()]);
            let serve_sock = dir.path().join("scope.sock");
            let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                backend: backend.clone(),
                auth_backend: Arc::new(DenyAllAuthBackend::new("inst_ec3_scope")),
                server_mu: false,
                proxy_scope: DeviceScope::Owner,
                poll_ms: 50,
                heartbeat_ms: 100,
                ts_sock: &ts_sock,
                serve_sock: &serve_sock,
                uid,
                read_only_users: Vec::new(),
                authorizer: None,
            })
            .await;
            let base = tcp.base_url();

            let long_tok = store
                .mint_scope_token(
                    &SECRET,
                    "human:alice",
                    scopes.clone(),
                    scopes.clone(),
                    store.now_ms() + 60_000,
                )
                .unwrap();
            for denied_path in [
                "/api/v1/relay/events?tab_id=t-s",
                "/api/v1/traces/stream",
                "/api/v1/audit/export",
            ] {
                let r = http
                    .get(format!("{base}{denied_path}"))
                    .header(PROXY_HDR, "alice@example.com")
                    .header(SCOPE_TOKEN_HEADER, long_tok.as_str())
                    .send()
                    .await
                    .unwrap();
                assert_eq!(r.status(), StatusCode::FORBIDDEN, "scoped {denied_path}");
            }

            // Stays open past multiple 50ms polls, then closes on scope epoch revocation.
            let mut rev_sse = open_http_sse(
                &http,
                &base,
                "/api/v1/events",
                &[
                    (PROXY_HDR, "alice@example.com"),
                    (SCOPE_TOKEN_HEADER, long_tok.as_str()),
                ],
                "amb+scope rev",
            )
            .await;
            let _ = rev_sse
                .stay_open_collect(Duration::from_millis(200), "amb+scope survives poll")
                .await;
            let bump = http
                .post(format!("{base}/api/v1/scopes/proj-s/epoch"))
                .header(PROXY_HDR, "alice@example.com")
                .header(header::ORIGIN, &base)
                .send()
                .await
                .unwrap();
            assert_eq!(bump.status(), StatusCode::OK, "bump scope epoch");
            let _ = rev_sse
                .drain_until_closed(Duration::from_secs(2), "amb+scope epoch close")
                .await;

            // Closes on scope expiry.
            let short_tok = store
                .mint_scope_token(
                    &SECRET,
                    "human:alice",
                    scopes.clone(),
                    scopes.clone(),
                    store.now_ms() + 250,
                )
                .unwrap();
            let exp_sse = open_http_sse(
                &http,
                &base,
                "/api/v1/events",
                &[
                    (PROXY_HDR, "alice@example.com"),
                    (SCOPE_TOKEN_HEADER, short_tok.as_str()),
                ],
                "amb+scope exp",
            )
            .await;
            let _ = exp_sse
                .drain_until_closed(Duration::from_secs(2), "amb+scope expiry close")
                .await;

            // Closes on principal_node_revoked_reason (SingleUser disabled tag).
            let node_tok = store
                .mint_scope_token(
                    &SECRET,
                    "human:alice",
                    scopes.clone(),
                    scopes,
                    store.now_ms() + 60_000,
                )
                .unwrap();
            let mut node_sse = open_http_sse(
                &http,
                &base,
                "/api/v1/events",
                &[
                    (PROXY_HDR, "alice@example.com"),
                    (SCOPE_TOKEN_HEADER, node_tok.as_str()),
                ],
                "amb+scope node",
            )
            .await;
            let _ = node_sse
                .stay_open_collect(Duration::from_millis(120), "amb+scope node alive")
                .await;
            put_node(&backend, "human:alice", &["disabled"], json!({}));
            let _ = node_sse
                .drain_until_closed(Duration::from_secs(2), "amb+scope node revoked close")
                .await;

            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec4_acl_epoch_drops_revoked_and_downgraded_sse_immediately_under_slow_poll() {
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        spawn_mock_tailscaled(&ts_sock);
        let http = no_redirect_client();

        let mutations = [
            ("revoke_endpoint", "member"),
            ("put_revoked", "member"),
            ("patch_suspended", "member"),
            ("delete_member", "member"),
            ("downgrade_owner_to_member", "owner"),
            ("downgrade_member_to_guest", "member"),
        ];

        let mut idx = 0usize;
        for (mut_kind, initial_role) in mutations {
            for auth_kind in ["digest", "hmac"] {
                idx += 1;
                let ctx = format!("{mut_kind}/{auth_kind}");
                let backend = Arc::new(MemoryBackend::new());
                ensure_full_members_table(&backend);
                upsert_full_member(&backend, "human:alice", "owner", "active");
                upsert_full_member(&backend, "human:bob", initial_role, "active");

                let (auth_backend, bob_bearer): (Arc<dyn AuthBackend>, String) =
                    if auth_kind == "digest" {
                        let d = Arc::new(DigestTokenAuthBackend::new("inst_ec4"));
                        d.insert(
                            "tok-bob",
                            TokenGrant::bearer(
                                Principal::parse("human:bob").unwrap(),
                                AuthScope::Owner,
                            ),
                        )
                        .unwrap();
                        (d, "Bearer tok-bob".into())
                    } else {
                        let h = Arc::new(
                            HmacTokenAuthBackend::new("inst_ec4", SECRET, None)
                                .with_default_scope(AuthScope::Owner),
                        );
                        let tok = mint_store_auth_token(&SECRET, None, "human:bob").unwrap();
                        (h, format!("Bearer {tok}"))
                    };

                let serve_sock = dir.path().join(format!("ec4_{idx}.sock"));
                let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                    backend: backend.clone(),
                    auth_backend,
                    server_mu: true,
                    proxy_scope: DeviceScope::Owner,
                    poll_ms: 60_000,
                    heartbeat_ms: 100,
                    ts_sock: &ts_sock,
                    serve_sock: &serve_sock,
                    uid,
                    read_only_users: Vec::new(),
                    authorizer: None,
                })
                .await;
                let base = tcp.base_url();

                let mut bob_streams: Vec<(String, SseConn)> = Vec::new();
                // Always open bearer (primary-Digest or HMAC); also open proxy + Tailscale-Unix
                // on the digest pass so all 4 caller kinds are tested on every mutation.
                let bh = [("authorization", bob_bearer.as_str())];
                for (tag, path) in [
                    ("ev", "/api/v1/events"),
                    ("rel", "/api/v1/relay/events?tab_id=tb-b"),
                    ("tr", "/api/v1/traces/stream"),
                ] {
                    bob_streams.push((
                        format!("{ctx} {auth_kind}-{tag}"),
                        open_http_sse(&http, &base, path, &bh, &format!("{ctx} {auth_kind}-{tag}"))
                            .await,
                    ));
                }
                if auth_kind == "digest" {
                    let ph = [(PROXY_HDR, "bob@example.com")];
                    for (tag, path) in [
                        ("ev", "/api/v1/events"),
                        ("rel", "/api/v1/relay/events?tab_id=tb-p"),
                        ("tr", "/api/v1/traces/stream"),
                    ] {
                        bob_streams.push((
                            format!("{ctx} proxy-{tag}"),
                            open_http_sse(&http, &base, path, &ph, &format!("{ctx} proxy-{tag}"))
                                .await,
                        ));
                    }
                    for (tag, path) in [
                        ("ev", "/api/v1/events"),
                        ("rel", "/api/v1/relay/events?tab_id=tb-u"),
                        ("tr", "/api/v1/traces/stream"),
                    ] {
                        bob_streams.push((
                            format!("{ctx} unix-{tag}"),
                            open_unix_sse(
                                &serve_sock,
                                path,
                                "100.64.0.2",
                                "bob@example.com",
                                "",
                                &format!("{ctx} unix-{tag}"),
                            )
                            .await,
                        ));
                    }
                }

                // Active peer alice stays open and receives resync(acl_changed).
                let ah = [(PROXY_HDR, "alice@example.com")];
                let mut alice_ev =
                    open_http_sse(&http, &base, "/api/v1/events", &ah, &format!("{ctx} a-ev"))
                        .await;
                let mut alice_rel = open_http_sse(
                    &http,
                    &base,
                    "/api/v1/relay/events?tab_id=ta",
                    &ah,
                    &format!("{ctx} a-rel"),
                )
                .await;
                let mut alice_tr = open_http_sse(
                    &http,
                    &base,
                    "/api/v1/traces/stream",
                    &ah,
                    &format!("{ctx} a-tr"),
                )
                .await;

                match mut_kind {
                    "revoke_endpoint" => {
                        let r = http
                            .post(format!("{base}/api/v1/members/human:bob/revoke"))
                            .header(PROXY_HDR, "alice@example.com")
                            .header(header::ORIGIN, &base)
                            .send()
                            .await
                            .unwrap();
                        assert_eq!(r.status(), StatusCode::OK, "{ctx} revoke");
                    }
                    "put_revoked" => {
                        post_proxy_commit(
                            &http,
                            &base,
                            "alice@example.com",
                            vec![CommitOp::TablePut {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:bob".into()),
                                values: full_member_values("human:bob", "member", "revoked"),
                                actor: "human:alice".into(),
                                silent: false,
                            }],
                        )
                        .await;
                    }
                    "patch_suspended" => {
                        post_proxy_commit(
                            &http,
                            &base,
                            "alice@example.com",
                            vec![CommitOp::TablePatch {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:bob".into()),
                                fields: BTreeMap::from([(
                                    "status".into(),
                                    SqlVal::Text("suspended".into()),
                                )]),
                                actor: "human:alice".into(),
                                silent: false,
                            }],
                        )
                        .await;
                    }
                    "delete_member" => {
                        post_proxy_commit(
                            &http,
                            &base,
                            "alice@example.com",
                            vec![CommitOp::TableDelete {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:bob".into()),
                                actor: "human:alice".into(),
                                silent: false,
                            }],
                        )
                        .await;
                    }
                    "downgrade_owner_to_member" => {
                        post_proxy_commit(
                            &http,
                            &base,
                            "alice@example.com",
                            vec![CommitOp::TablePatch {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:bob".into()),
                                fields: BTreeMap::from([(
                                    "role".into(),
                                    SqlVal::Text("member".into()),
                                )]),
                                actor: "human:alice".into(),
                                silent: false,
                            }],
                        )
                        .await;
                    }
                    "downgrade_member_to_guest" => {
                        post_proxy_commit(
                            &http,
                            &base,
                            "alice@example.com",
                            vec![CommitOp::TablePatch {
                                table: "store_members".into(),
                                pk: SqlVal::Text("human:bob".into()),
                                fields: BTreeMap::from([(
                                    "role".into(),
                                    SqlVal::Text("guest".into()),
                                )]),
                                actor: "human:alice".into(),
                                silent: false,
                            }],
                        )
                        .await;
                    }
                    _ => unreachable!(),
                }

                // Emit post-revocation store event, trace, and relay probe right after mutation.
                let post_node = format!("n:post-secret-{idx}");
                let post_trace = format!("trace-post-secret-{idx}");
                put_node(&backend, &post_node, &["secret"], json!({ "v": 1 }));
                post_proxy_trace(&http, &base, "alice@example.com", &post_trace).await;
                let relay_probe = (mut_kind == "downgrade_owner_to_member").then(|| {
                    let http_d = http.clone();
                    let base_d = base.clone();
                    let bearer_d = bob_bearer.clone();
                    tokio::spawn(async move {
                        let _ = http_d
                            .post(format!("{base_d}/api/v1/relay/state"))
                            .header("authorization", bearer_d)
                            .json(&json!({ "tab_id": "tb-b", "timeout_ms": 50 }))
                            .send()
                            .await;
                    })
                });

                for (label, conn) in bob_streams {
                    let body = conn.drain_until_closed(Duration::from_secs(2), &label).await;
                    assert!(!body.contains("acl_changed"), "{label} leaked acl_changed: {body:?}");
                    assert!(!body.contains(&post_node), "{label} leaked post node: {body:?}");
                    assert!(!body.contains(&post_trace), "{label} leaked post trace: {body:?}");
                    assert!(
                        !body.contains("ui_drive_req"),
                        "{label} leaked relay frame: {body:?}"
                    );
                }

                let _ = alice_ev
                    .read_until("acl_changed", Duration::from_secs(2), &format!("{ctx} a-ev"))
                    .await;
                let _ = alice_tr
                    .read_until(&post_trace, Duration::from_secs(2), &format!("{ctx} a-tr"))
                    .await;
                let _ = alice_rel
                    .stay_open_collect(Duration::from_millis(120), &format!("{ctx} a-rel"))
                    .await;

                if let Some(probe) = relay_probe {
                    let _ = probe.await;
                }
                drop((alice_ev, alice_rel, alice_tr));
                tcp.shutdown().await.unwrap();
                unix.shutdown().await.unwrap();
            }
        }

        // FilteredBatch::AclChanged path: per-identity ReadAuthorizer (server ReadAuthorizer is
        // None) observes a direct backend commit after bob is revoked out-of-band without bumping
        // SseHub::acl_epoch; bob's stream must close without emitting resync(acl_changed).
        {
            let backend = Arc::new(MemoryBackend::new());
            ensure_full_members_table(&backend);
            upsert_full_member(&backend, "human:alice", "owner", "active");
            upsert_full_member(&backend, "human:bob", "member", "active");
            let digest = Arc::new(DigestTokenAuthBackend::new("inst_ec4_fb"));
            let mut bob_grant =
                TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Peer);
            bob_grant.read_authorizer = Some(Arc::new(TargetAclAuthorizer {
                needle: "acl-trigger",
            }));
            digest.insert("tok-bob-fb", bob_grant).unwrap();
            let handle =
                spawn_slow_poll_server(backend.clone(), digest, None, None, true, None).await;
            let base = handle.base_url();
            let bob_ev = open_http_sse(
                &http,
                &base,
                "/api/v1/events",
                &[("authorization", "Bearer tok-bob-fb")],
                "fb bob ev",
            )
            .await;
            upsert_full_member(&backend, "human:bob", "member", "revoked");
            put_node(&backend, "n:acl-trigger", &["acl"], json!({}));
            let body = bob_ev
                .drain_until_closed(Duration::from_secs(2), "fb bob close")
                .await;
            assert!(!body.contains("acl_changed"), "fb leaked acl_changed: {body:?}");
            handle.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec5_peer_continuity_single_user_parity_and_fail_closed_member_read_error() {
        let rt_thread = std::thread::current().id();
        let dir = tempfile::tempdir().unwrap();
        let uid = std::fs::metadata(dir.path()).unwrap().uid();
        let ts_sock = dir.path().join("ts.sock");
        spawn_mock_tailscaled(&ts_sock);
        let http = no_redirect_client();

        // 1. admin -> member and channel_acls ACL bump keep active peer open on all 3 SSE
        //    endpoints and emit resync(acl_changed); store_members read error closes fail-closed
        //    and runs off the async runtime thread.
        {
            let fb = MemberFaultBackend::new();
            ensure_full_members_table(&fb.inner);
            upsert_full_member(&fb.inner, "human:alice", "owner", "active");
            upsert_full_member(&fb.inner, "human:bob", "admin", "active");
            let serve_sock = dir.path().join("ec5_mu.sock");
            let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                backend: fb.clone(),
                auth_backend: Arc::new(DenyAllAuthBackend::new("inst_ec5")),
                server_mu: true,
                proxy_scope: DeviceScope::Owner,
                poll_ms: 60_000,
                heartbeat_ms: 100,
                ts_sock: &ts_sock,
                serve_sock: &serve_sock,
                uid,
                read_only_users: Vec::new(),
                authorizer: Some(Arc::new(TargetAclAuthorizer {
                    needle: "channel_acls",
                })),
            })
            .await;
            let base = tcp.base_url();
            let bh = [(PROXY_HDR, "bob@example.com")];
            let mut b_ev = open_http_sse(&http, &base, "/api/v1/events", &bh, "ec5 b-ev").await;
            let mut b_rel =
                open_http_sse(&http, &base, "/api/v1/relay/events?tab_id=tb", &bh, "ec5 b-rel")
                    .await;
            let mut b_tr =
                open_http_sse(&http, &base, "/api/v1/traces/stream", &bh, "ec5 b-tr").await;

            // admin -> member stays Peer (no scope downgrade).
            post_proxy_commit(
                &http,
                &base,
                "alice@example.com",
                vec![CommitOp::TablePatch {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    fields: BTreeMap::from([("role".into(), SqlVal::Text("member".into()))]),
                    actor: "human:alice".into(),
                    silent: false,
                }],
            )
            .await;
            let _ = b_ev
                .read_until("acl_changed", Duration::from_secs(2), "admin->member resync")
                .await;

            // channel_acls event bumps acl_epoch; bob stays open and gets resync(acl_changed).
            fb.start_recording_threads();
            put_node(&fb.inner, "n:channel_acls:1", &["acl"], json!({}));
            let _ = b_ev
                .read_until("acl_changed", Duration::from_secs(2), "channel_acls resync")
                .await;
            tokio::join!(
                b_rel.stay_open_collect(Duration::from_millis(180), "ec5 b-rel alive"),
                b_tr.stay_open_collect(Duration::from_millis(180), "ec5 b-tr alive"),
            );
            let threads = fb.take_threads();
            assert!(!threads.is_empty(), "expected acl_epoch member reads");
            assert!(
                !threads.contains(&rt_thread),
                "acl_epoch member read ran on async runtime thread"
            );

            // Normal non-ACL event triggers 0 extra store_members reads while acl_epoch is steady.
            fb.start_recording_threads();
            put_node(&fb.inner, "n:plain-1", &["pub"], json!({}));
            let _ = b_ev
                .read_until("n:plain-1", Duration::from_secs(2), "plain event")
                .await;
            assert!(fb.take_threads().is_empty(), "unexpected member read on non-ACL event");

            // store_members read error during acl_epoch bump closes all 3 streams fail-closed.
            fb.fail_members_read.store(true, Ordering::SeqCst);
            fb.start_recording_threads();
            tcp.invalidate_acl();
            let (ev_body, _, _) = tokio::join!(
                b_ev.drain_until_closed(Duration::from_secs(2), "ec5 err b-ev"),
                b_rel.drain_until_closed(Duration::from_secs(2), "ec5 err b-rel"),
                b_tr.drain_until_closed(Duration::from_secs(2), "ec5 err b-tr"),
            );
            assert!(!ev_body.contains("acl_changed"), "err leaked acl_changed: {ev_body:?}");
            assert!(!ev_body.contains("secret-store-members-io-error"));
            let err_threads = fb.take_threads();
            assert!(!err_threads.is_empty() && !err_threads.contains(&rt_thread));

            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }

        // 2. SingleUser disabled-tagged human:peer (non-ambient) stays open across
        //    invalidate_acl() and receives resync(acl_changed) on /api/v1/events.
        {
            let backend = Arc::new(MemoryBackend::new());
            let digest = Arc::new(DigestTokenAuthBackend::new("inst_ec5_su"));
            digest
                .insert(
                    "tok-peer",
                    TokenGrant::bearer(Principal::parse("human:peer").unwrap(), AuthScope::Peer),
                )
                .unwrap();
            let serve_sock = dir.path().join("ec5_su.sock");
            let (tcp, unix) = spawn_ambient_pair(AmbientOpts {
                backend: backend.clone(),
                auth_backend: digest,
                server_mu: false,
                proxy_scope: DeviceScope::Peer,
                poll_ms: 50,
                heartbeat_ms: 100,
                ts_sock: &ts_sock,
                serve_sock: &serve_sock,
                uid,
                read_only_users: Vec::new(),
                authorizer: None,
            })
            .await;
            let base = tcp.base_url();
            let ph = [("authorization", "Bearer tok-peer")];
            let p_ev = open_http_sse(&http, &base, "/api/v1/events", &ph, "su p-ev").await;
            let p_rel =
                open_http_sse(&http, &base, "/api/v1/relay/events?tab_id=tp", &ph, "su p-rel")
                    .await;
            let p_tr =
                open_http_sse(&http, &base, "/api/v1/traces/stream", &ph, "su p-tr").await;
            put_node(&backend, "human:peer", &["disabled"], json!({}));
            tcp.invalidate_acl();
            tokio::join!(
                p_ev.drain_until_closed(Duration::from_secs(2), "su p-ev closed"),
                p_rel.drain_until_closed(Duration::from_secs(2), "su p-rel closed"),
                p_tr.drain_until_closed(Duration::from_secs(2), "su p-tr closed"),
            );
            tcp.shutdown().await.unwrap();
            unix.shutdown().await.unwrap();
        }
    }
}

mod peer_scoped_commit_and_ensure_clamp {
    use super::*;
    use impromptu_store::policy::{PolicyRbacDoc, PolicyRole, RbacTableRule};
    use impromptu_store::{
        mint_store_auth_token, mint_wake_token, Caller, CommitError, CommitMeta, CommitResult,
        Handle, Precondition, ProtectedWrites, ProtectedWritesRules, StoreReadResult,
        StoreSubscription, TableQuery, TableSchema, WakeTokenClaims, OMITTED_ACTOR,
    };
    use impromptu_store_http::{
        AuthBackend, CommitRequest, HmacTokenAuthBackend, PairExchangeInput,
        DIRECTIVE_TOKEN_HEADER, EFFECTIVE_PROVENANCE_HEADER,
    };
    use std::collections::BTreeMap;
    use std::net::{IpAddr, Ipv4Addr};

    const SERVER_SECRET: [u8; 32] = [0x63u8; 32];
    const MAINT: &str = "system:maintenance";
    const SECRET_MEMBERS_ERR: &str = "secret-members-ensure-io-fault";
    const SECRET_META_ERR: &str = "secret-meta-ensure-io-fault";
    const SECRET_AUTHZ_ERR: &str = "secret-read-authz-ensure-fault";

    #[derive(Clone, Copy)]
    enum Cred<'a> {
        Bearer(&'a str),
        Proxy(&'a str),
    }

    impl Cred<'_> {
        fn apply(self, req: reqwest::RequestBuilder, base: &str) -> reqwest::RequestBuilder {
            match self {
                Self::Bearer(tok) => req.bearer_auth(tok),
                Self::Proxy(email) => req
                    .header("x-auth-request-email", email)
                    .header("origin", base),
            }
        }
    }

    type AfterHook = Box<dyn FnOnce(&MemoryBackend) + Send>;

    #[derive(Default)]
    struct SpyState {
        store_members_reads: usize,
        store_meta_reads: usize,
        commits: usize,
        ensures: usize,
        metas: Vec<CommitMeta>,
        after_node_read_once: Option<(String, AfterHook)>,
        after_member_get_once: Option<(String, AfterHook)>,
        fail_members_on_or_after: Option<usize>,
        fail_meta_on_or_after: Option<usize>,
    }

    struct CommitEnsureSpyBackend {
        inner: MemoryBackend,
        remote_rpc: bool,
        state: Mutex<SpyState>,
    }

    impl CommitEnsureSpyBackend {
        fn new(remote_rpc: bool) -> Arc<Self> {
            Arc::new(Self {
                inner: MemoryBackend::new(),
                remote_rpc,
                state: Mutex::new(SpyState::default()),
            })
        }

        fn with_state<R>(&self, f: impl FnOnce(&mut SpyState) -> R) -> R {
            f(&mut self.state.lock().unwrap())
        }

        fn reset(&self) {
            self.with_state(|st| *st = SpyState::default());
        }

        fn take_last_meta(&self) -> CommitMeta {
            self.with_state(|st| st.metas.pop().expect("recorded commit_with_meta"))
        }

        fn read_counts(&self) -> (usize, usize) {
            self.with_state(|st| (st.store_members_reads, st.store_meta_reads))
        }
    }

    impl StoreBackend for CommitEnsureSpyBackend {
        fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
            self.with_state(|st| st.ensures += 1);
            self.inner.ensure_table(schema)
        }

        fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
            self.with_state(|st| st.ensures += 1);
            self.inner.ensure_table_spec(spec)
        }

        fn commit(&self, pre: &[Precondition], ops: &[CommitOp]) -> Result<CommitResult, CommitError> {
            self.with_state(|st| st.commits += 1);
            self.inner.commit(pre, ops)
        }

        fn commit_as_caller(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            delegated_tags: &[String],
        ) -> Result<CommitResult, CommitError> {
            self.with_state(|st| st.commits += 1);
            self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
        }

        fn commit_with_meta(
            &self,
            caller: &str,
            pre: &[Precondition],
            ops: &[CommitOp],
            meta: &CommitMeta,
        ) -> Result<CommitResult, CommitError> {
            self.with_state(|st| {
                st.commits += 1;
                st.metas.push(meta.clone());
            });
            self.inner.commit_with_meta(caller, pre, ops, meta)
        }

        fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
            let node_id = match &req {
                StoreRead::Node { id } => Some(id.trim().to_string()),
                _ => None,
            };
            if node_id.as_deref() == Some("store:meta") {
                let fail = self.with_state(|st| {
                    st.store_meta_reads += 1;
                    st.fail_meta_on_or_after
                        .is_some_and(|n| st.store_meta_reads >= n)
                });
                if fail {
                    return Err(SECRET_META_ERR.to_string());
                }
            }
            let res = self.inner.read(req);
            if let Some(ref id) = node_id {
                let hook = self.with_state(|st| {
                    if st
                        .after_node_read_once
                        .as_ref()
                        .is_some_and(|(want, _)| want == id)
                    {
                        st.after_node_read_once.take().map(|(_, f)| f)
                    } else {
                        None
                    }
                });
                if let Some(f) = hook {
                    f(&self.inner);
                }
            }
            res
        }

        fn try_read_table(
            &self,
            schema: &TableSchema,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            self.inner.try_read_table(schema, req)
        }

        fn try_read_table_spec(
            &self,
            spec: &TableSpec,
            req: StoreRead,
        ) -> Result<Option<StoreReadResult>, String> {
            let is_sm = spec.name.trim().eq_ignore_ascii_case("store_members");
            let get_pk = if is_sm {
                let fail = self.with_state(|st| {
                    st.store_members_reads += 1;
                    st.fail_members_on_or_after
                        .is_some_and(|n| st.store_members_reads >= n)
                });
                if fail {
                    return Err(SECRET_MEMBERS_ERR.to_string());
                }
                match &req {
                    StoreRead::TableGet {
                        pk: SqlVal::Text(p),
                        ..
                    } => Some(p.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let res = self.inner.try_read_table_spec(spec, req);
            if let Some(ref pk) = get_pk {
                let hook = self.with_state(|st| {
                    if st
                        .after_member_get_once
                        .as_ref()
                        .is_some_and(|(want, _)| want == pk)
                    {
                        st.after_member_get_once.take().map(|(_, f)| f)
                    } else {
                        None
                    }
                });
                if let Some(f) = hook {
                    f(&self.inner);
                }
            }
            res
        }

        fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
            self.inner.subscribe(handles)
        }

        fn subscribe_all(&self) -> StoreSubscription {
            self.inner.subscribe_all()
        }

        fn now_ms(&self) -> i64 {
            self.inner.now_ms()
        }

        fn is_remote_rpc(&self) -> bool {
            self.remote_rpc
        }

        fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
            self.inner.deleted_node_tags(id)
        }
    }

    fn proxy_config(default_scope: DeviceScope) -> StoreHttpConfig {
        StoreHttpConfig {
            trusted_proxies: vec!["127.0.0.1/32".parse().unwrap()],
            auth: AuthConfig {
                proxy: ProxyAuthConfig {
                    enabled: true,
                    header: "x-auth-request-email".into(),
                    allowed_domains: vec!["example.com".into()],
                    default_scope,
                },
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn pair_device_token(dev: &DeviceAuthStore, principal: &str, scope: DeviceScope) -> String {
        let offer = dev
            .start_pairing(PairStartInput {
                principal: principal.into(),
                scope,
                label: Some(format!("dev-{principal}-{scope}")),
                ttl_secs: 300,
                base_url: None,
                instance_id: dev.instance_id().to_string(),
            })
            .expect("start pairing");
        dev.exchange_pairing(
            PairExchangeInput {
                code: offer.code,
                device_label: Some(format!("dev-{principal}-{scope}")),
                ..Default::default()
            },
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            dev.instance_id(),
        )
        .expect("exchange pairing")
        .access_token
    }

    async fn spawn_server(
        store: Store,
        config: StoreHttpConfig,
        server_auth: StoreServerAuth,
        auth_backend: Arc<dyn AuthBackend>,
        device_auth: Option<DeviceAuthStore>,
    ) -> StoreHttpHandle {
        let mut builder = StoreHttpServer::from_store(store)
            .config(config)
            .server_auth(server_auth)
            .auth_backend(auth_backend);
        if let Some(dev) = device_auth {
            builder = builder.device_auth(dev);
        }
        builder
            .build()
            .expect("build server")
            .spawn(TcpListener::bind("127.0.0.1:0").await.expect("bind"))
            .expect("spawn server")
    }

    async fn mint_imps1(http: &Client, base: &str, owner_tok: &str, principal: &str) -> (String, String) {
        let resp = http
            .post(format!("{base}/api/v1/tokens"))
            .bearer_auth(owner_tok)
            .json(&json!({ "principal": principal, "mode": "rw" }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "mint imps1 for {principal}");
        let body: Value = resp.json().await.unwrap();
        (
            body["token_id"].as_str().unwrap().to_string(),
            body["access_token"].as_str().unwrap().to_string(),
        )
    }

    async fn mint_scope_token(
        http: &Client,
        base: &str,
        owner_tok: &str,
        actor: &str,
        scope: &str,
    ) -> String {
        let resp = http
            .post(format!("{base}/api/v1/scope-tokens"))
            .bearer_auth(owner_tok)
            .json(&json!({
                "actor": actor,
                "read_scopes": [scope],
                "write_scopes": [scope],
                "expires_at_ms": epoch_now_ms() + 60_000,
            }))
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "mint scope token {actor}/{scope}: {text}");
        let parsed: ScopeTokenResponse = serde_json::from_str(&text).unwrap();
        parsed.token
    }

    async fn token_is_active(
        http: &Client,
        base: &str,
        owner_tok: &str,
        token_id: &str,
    ) -> bool {
        let resp = http
            .get(format!("{base}/api/v1/tokens"))
            .bearer_auth(owner_tok)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        let item = body["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["token_id"] == token_id)
            .expect("token listed");
        item["revoked_at_ms"].is_null()
    }

    fn member_put_op(principal: &str, role: &str) -> CommitOp {
        let now = epoch_now_ms();
        CommitOp::TablePut {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            values: BTreeMap::from([
                ("principal".into(), SqlVal::Text(principal.into())),
                ("external_iss".into(), SqlVal::Null),
                ("external_sub".into(), SqlVal::Null),
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text("active".into())),
                ("invited_by".into(), SqlVal::Null),
                ("joined_at_ms".into(), SqlVal::Int(now)),
                ("updated_at_ms".into(), SqlVal::Int(now)),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        }
    }

    fn member_delete_op(principal: &str) -> CommitOp {
        CommitOp::TableDelete {
            table: "store_members".into(),
            pk: SqlVal::Text(principal.into()),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        }
    }

    fn seeded_rbac_doc() -> Value {
        let mut rbac = PolicyRbacDoc {
            enabled: true,
            members_table: Some("store_members".into()),
            ..Default::default()
        };
        rbac.table_rules.insert(
            "store_members".into(),
            RbacTableRule {
                read_min_role: Some(PolicyRole::Agent),
                write_min_role: Some(PolicyRole::Admin),
                admin_max_role_value: Some(PolicyRole::Member),
                role_col: Some("role".into()),
                status_col: Some("status".into()),
                last_owner_guard: true,
                silent_forbidden: true,
                ..Default::default()
            },
        );
        serde_json::to_value(&rbac).unwrap()
    }

    fn simple_table_spec(name: &str) -> TableSpec {
        TableSpec {
            name: name.into(),
            primary_key: "id".into(),
            columns: vec![ColSpec::new("id", ColType::Text)],
            indexes: Vec::new(),
            versioned: true,
        }
    }

    fn named_members_spec(name: &str) -> TableSpec {
        let mut spec = full_store_members_table();
        spec.name = name.into();
        spec
    }

    fn table_exists(backend: &MemoryBackend, spec: &TableSpec) -> bool {
        backend
            .try_read_table_spec(
                spec,
                StoreRead::TableQuery {
                    table: spec.name.clone(),
                    query: TableQuery::new().limit(1),
                },
            )
            .expect("probe table")
            .is_some()
    }

    fn prov_header(resp: &reqwest::Response) -> Option<String> {
        resp.headers()
            .get(EFFECTIVE_PROVENANCE_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    }

    async fn post_commit(
        http: &Client,
        base: &str,
        cred: Cred<'_>,
        req: &CommitRequest,
    ) -> reqwest::Response {
        cred.apply(http.post(format!("{base}/api/v1/commit")), base)
            .json(req)
            .send()
            .await
            .unwrap()
    }

    fn spoofed_req(preconditions: Vec<Precondition>, ops: Vec<CommitOp>) -> CommitRequest {
        CommitRequest {
            preconditions,
            ops,
            provenance: Some(CommitProvenance::Directive),
            caller_privilege: Some(CommitPrivilege::Owner),
            ..Default::default()
        }
    }

    fn note_and_event_ops(node_id: &str) -> Vec<CommitOp> {
        vec![
            CommitOp::PutNode {
                id: Some(node_id.into()),
                tags: vec!["note".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "msg": node_id }),
            },
            CommitOp::EmitEvent {
                kind: "note.posted".into(),
                actor: OMITTED_ACTOR.into(),
                target: node_id.into(),
                payload: json!({}),
            },
        ]
    }

    fn emitted_provenance(body: &Value) -> Option<&str> {
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|ev| ev["kind"] == "note.posted")
            .expect("note.posted event")["payload"]["provenance"]
            .as_str()
    }

    struct DenyCtx<'a> {
        http: &'a Client,
        base: &'a str,
        store: &'a Store,
        spy: &'a CommitEnsureSpyBackend,
        observer_tok: &'a str,
        bob_tok_id: &'a str,
    }

    async fn assert_owner_commits_denied(ctx: &DenyCtx<'_>, cred: Cred<'_>, label: &str) {
        let forbidden_ops = [
            ("promote-owner", member_put_op("human:eve", "owner")),
            ("delete-member", member_delete_op("human:bob")),
            (
                "policy-rbac",
                CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "enabled": false }),
                },
            ),
            (
                "system-maintenance",
                CommitOp::PutNode {
                    id: Some(MAINT.into()),
                    tags: vec!["kind:system".into(), "maintenance".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "mode": "draining", "updated_at_ms": 1 }),
                },
            ),
        ];
        for (op_name, op) in forbidden_ops {
            let head_before = ctx.store.head_seq().unwrap();
            let commits_before = ctx.spy.with_state(|st| st.commits);
            let resp = post_commit(ctx.http, ctx.base, cred, &spoofed_req(vec![], vec![op])).await;
            let status = resp.status();
            let text = resp.text().await.unwrap();
            assert_eq!(status, StatusCode::FORBIDDEN, "{label}/{op_name}: {text}");
            assert_eq!(
                ctx.store.head_seq().unwrap(),
                head_before,
                "{label}/{op_name}: head_seq must not advance"
            );
            assert_eq!(
                ctx.spy.with_state(|st| st.commits),
                commits_before,
                "{label}/{op_name}: expected 0 backend commits"
            );
        }
        assert!(
            token_is_active(ctx.http, ctx.base, ctx.observer_tok, ctx.bob_tok_id).await,
            "{label}: bob token must remain unrevoked"
        );
    }

    async fn assert_note_emits_request(
        http: &Client,
        base: &str,
        cred: Cred<'_>,
        label: &str,
        node_id: &str,
    ) {
        let resp = post_commit(
            http,
            base,
            cred,
            &spoofed_req(vec![], note_and_event_ops(node_id)),
        )
        .await;
        let status = resp.status();
        let hdr = prov_header(&resp);
        let text = resp.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{label}: {text}");
        assert_eq!(hdr.as_deref(), Some("request"), "{label}: header");
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(emitted_provenance(&body), Some("request"), "{label}: payload");
    }

    #[tokio::test]
    async fn ec1_peer_scoped_owner_blocked_from_owner_commits_and_directive_provenance() {
        let http = no_redirect_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let spy = CommitEnsureSpyBackend::new(false);
        ensure_full_members_table(&spy.inner);
        upsert_full_member(&spy.inner, "human:founder", "owner", "active");
        upsert_full_member(&spy.inner, "human:alice", "member", "active");
        upsert_full_member(&spy.inner, "human:bob", "member", "active");
        let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        store.set_multi_user(true).unwrap();

        let auth = make_bearer_auth(
            dev.instance_id(),
            &[
                ("tok-founder", "human:founder", AuthScope::Owner),
                ("tok-alice-owner", "human:alice", AuthScope::Owner),
                ("tok-alice-peer", "human:alice", AuthScope::Peer),
            ],
        );
        let founder_dev = pair_device_token(&dev, "human:founder", DeviceScope::Owner);
        let alice_peer_dev = pair_device_token(&dev, "human:alice", DeviceScope::Peer);

        let handle = spawn_server(
            store.clone(),
            proxy_config(DeviceScope::Peer),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            auth,
            Some(dev.clone()),
        )
        .await;
        let base = handle.base_url();

        let (_, pre_member_imps1) = mint_imps1(&http, &base, "tok-founder", "human:alice").await;
        upsert_full_member(&spy.inner, "human:alice", "admin", "active");
        let (_, pre_admin_imps1) = mint_imps1(&http, &base, "tok-founder", "human:alice").await;
        upsert_full_member(&spy.inner, "human:alice", "owner", "active");
        let (bob_tok_id, _) = mint_imps1(&http, &base, "tok-founder", "human:bob").await;

        let creds = [
            ("device-peer", Cred::Bearer(&alice_peer_dev)),
            ("proxy-peer", Cred::Proxy("alice@example.com")),
            ("bearer-peer", Cred::Bearer("tok-alice-peer")),
            ("pre-promo-member-imps1", Cred::Bearer(&pre_member_imps1)),
            ("pre-promo-admin-imps1", Cred::Bearer(&pre_admin_imps1)),
        ];
        let deny_ctx = DenyCtx {
            http: &http,
            base: &base,
            store: &store,
            spy: &spy,
            observer_tok: "tok-founder",
            bob_tok_id: &bob_tok_id,
        };
        for (label, cred) in creds {
            assert_owner_commits_denied(&deny_ctx, cred, &format!("unseeded/{label}")).await;
            assert_note_emits_request(
                &http,
                &base,
                cred,
                &format!("unseeded/{label}"),
                &format!("note:ec1-u-{label}"),
            )
            .await;
        }

        // Scope-bound st1.* owner token (both standalone bearer and paired with Owner bearer)
        // emits request provenance, never directive.
        let alice_st =
            mint_scope_token(&http, &base, "tok-alice-owner", "human:alice", "default").await;
        assert_note_emits_request(
            &http,
            &base,
            Cred::Bearer(&alice_st),
            "st1-owner-bearer",
            "note:ec1-st1-bearer",
        )
        .await;
        let paired_resp = http
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth("tok-alice-owner")
            .header(SCOPE_TOKEN_HEADER, &alice_st)
            .json(&spoofed_req(vec![], note_and_event_ops("note:ec1-st1-hdr")))
            .send()
            .await
            .unwrap();
        assert_eq!(paired_resp.status(), StatusCode::OK);
        assert_eq!(prov_header(&paired_resp).as_deref(), Some("request"));
        let paired_body: Value = paired_resp.json().await.unwrap();
        assert_eq!(emitted_provenance(&paired_body), Some("request"));

        // Seeded policy:rbac: all peer-scoped owner credentials remain blocked.
        put_node(&spy.inner, POLICY_RBAC, &["policy"], seeded_rbac_doc());
        for (label, cred) in creds {
            assert_owner_commits_denied(&deny_ctx, cred, &format!("seeded/{label}")).await;
        }
        handle.shutdown().await.unwrap();

        // Default-Peer HmacTokenAuthBackend (both unseeded and seeded policy:rbac).
        delete_node(&spy.inner, POLICY_RBAC);
        let hmac_secret = [0x55u8; 32];
        let alice_hmac =
            mint_store_auth_token(&hmac_secret, Some("ec1-hmac"), "human:alice").unwrap();
        let hmac_auth = Arc::new(HmacTokenAuthBackend::new(
            dev.instance_id(),
            hmac_secret,
            Some("ec1-hmac".into()),
        ));
        let hmac_handle = spawn_server(
            store.clone(),
            StoreHttpConfig::default(),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            hmac_auth,
            Some(dev.clone()),
        )
        .await;
        let hmac_base = hmac_handle.base_url();
        let hmac_ctx = DenyCtx {
            http: &http,
            base: &hmac_base,
            store: &store,
            spy: &spy,
            observer_tok: &founder_dev,
            bob_tok_id: &bob_tok_id,
        };
        assert_owner_commits_denied(&hmac_ctx, Cred::Bearer(&alice_hmac), "unseeded/hmac-peer")
            .await;
        assert_note_emits_request(
            &http,
            &hmac_base,
            Cred::Bearer(&alice_hmac),
            "unseeded/hmac-peer",
            "note:ec1-hmac",
        )
        .await;
        put_node(&spy.inner, POLICY_RBAC, &["policy"], seeded_rbac_doc());
        assert_owner_commits_denied(&hmac_ctx, Cred::Bearer(&alice_hmac), "seeded/hmac-peer")
            .await;
        hmac_handle.shutdown().await.unwrap();

        // Concurrent admin -> owner promotion between auth_middleware and commit stays clamped.
        {
            let race_spy = CommitEnsureSpyBackend::new(false);
            ensure_full_members_table(&race_spy.inner);
            upsert_full_member(&race_spy.inner, "human:founder", "owner", "active");
            upsert_full_member(&race_spy.inner, "human:carol", "admin", "active");
            let race_store = Store::from_backend(Arc::clone(&race_spy) as Arc<dyn StoreBackend>);
            race_store.set_multi_user(true).unwrap();
            let race_auth = make_bearer_auth(
                "inst_ec1_race",
                &[("tok-carol-owner", "human:carol", AuthScope::Owner)],
            );
            let rh = spawn_server(
                race_store.clone(),
                StoreHttpConfig::default(),
                StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
                race_auth,
                None,
            )
            .await;
            let rbase = rh.base_url();

            race_spy.reset();
            race_spy.with_state(|st| {
                st.after_member_get_once = Some((
                    "human:carol".into(),
                    Box::new(|inner| upsert_full_member(inner, "human:carol", "owner", "active")),
                ));
            });
            let resp = post_commit(
                &http,
                &rbase,
                Cred::Bearer("tok-carol-owner"),
                &spoofed_req(vec![], vec![member_put_op("human:eve", "owner")]),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "admin->owner race promote");
            assert!(race_spy.with_state(|st| st.after_member_get_once.is_none()));
            assert_eq!(race_spy.with_state(|st| st.commits), 0);

            upsert_full_member(&race_spy.inner, "human:carol", "admin", "active");
            race_spy.reset();
            race_spy.with_state(|st| {
                st.after_member_get_once = Some((
                    "human:carol".into(),
                    Box::new(|inner| upsert_full_member(inner, "human:carol", "owner", "active")),
                ));
            });
            assert_note_emits_request(
                &http,
                &rbase,
                Cred::Bearer("tok-carol-owner"),
                "admin->owner-race-note",
                "note:ec1-race-promo",
            )
            .await;
            assert!(race_spy.with_state(|st| st.after_member_get_once.is_none()));
            rh.shutdown().await.unwrap();
        }

        // Concurrent SingleUser -> MultiUser flip for a peer-scoped human stays clamped.
        {
            let flip_spy = CommitEnsureSpyBackend::new(false);
            let flip_store = Store::from_backend(Arc::clone(&flip_spy) as Arc<dyn StoreBackend>);
            let flip_auth = make_bearer_auth(
                "inst_ec1_flip",
                &[("tok-alice-peer", "human:alice", AuthScope::Peer)],
            );
            let fh = spawn_server(
                flip_store,
                StoreHttpConfig::default(),
                StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(false),
                flip_auth,
                None,
            )
            .await;
            let fbase = fh.base_url();

            flip_spy.reset();
            flip_spy.with_state(|st| {
                st.after_node_read_once = Some((
                    "store:meta".into(),
                    Box::new(|inner| {
                        put_node(inner, "store:meta", &[], json!({ "multi_user": true }));
                        ensure_full_members_table(inner);
                        upsert_full_member(inner, "human:alice", "owner", "active");
                    }),
                ));
            });
            let resp = post_commit(
                &http,
                &fbase,
                Cred::Bearer("tok-alice-peer"),
                &spoofed_req(vec![], vec![member_put_op("human:eve", "owner")]),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "SU->MU flip promote");
            assert!(flip_spy.with_state(|st| st.after_node_read_once.is_none()));
            assert_eq!(flip_spy.with_state(|st| st.commits), 0);
            fh.shutdown().await.unwrap();
        }
    }

    #[tokio::test]
    async fn ec2_device_scope_peer_admin_vs_unrestricted_admin_parity() {
        let http = no_redirect_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let spy = CommitEnsureSpyBackend::new(false);
        ensure_full_members_table(&spy.inner);
        upsert_full_member(&spy.inner, "human:founder", "owner", "active");
        upsert_full_member(&spy.inner, "human:adm", "admin", "active");
        upsert_full_member(&spy.inner, "human:bob", "member", "active");

        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
            ..Default::default()
        });
        let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>)
            .with_protected_writes(pw);
        store.set_multi_user(true).unwrap();
        store
            .ensure_table_spec(&simple_table_spec("reaction_catalog"))
            .unwrap();
        store
            .ensure_table_spec(&TableSpec {
                name: "tool_grants".into(),
                primary_key: "id".into(),
                columns: vec![
                    ColSpec::new("id", ColType::Text),
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("granted_by", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();

        let auth = make_bearer_auth(
            dev.instance_id(),
            &[
                ("tok-founder", "human:founder", AuthScope::Owner),
                ("tok-adm-peer", "human:adm", AuthScope::Peer),
            ],
        );
        let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
        let adm_full_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);
        let adm_owner_dev = pair_device_token(&dev, "human:adm", DeviceScope::Owner);

        let handle = spawn_server(
            store.clone(),
            proxy_config(DeviceScope::Peer),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            auth,
            Some(dev.clone()),
        )
        .await;
        let base = handle.base_url();
        let (_, adm_imps1) = mint_imps1(&http, &base, "tok-founder", "human:adm").await;
        let (bob_tok_id, _) = mint_imps1(&http, &base, "tok-founder", "human:bob").await;

        let tool_grant_req = |id: &str, principal: &str| {
            spoofed_req(
                vec![Precondition::TableVersion {
                    table: "tool_grants".into(),
                    pk: SqlVal::Text(id.into()),
                    expected: 0,
                }],
                vec![CommitOp::TablePut {
                    table: "tool_grants".into(),
                    pk: SqlVal::Text(id.into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text(id.into())),
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("granted_by".into(), SqlVal::Text("human:adm".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
        };
        let reaction_op = |id: &str| CommitOp::TablePut {
            table: "reaction_catalog".into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };

        // DeviceScope::Peer admin (paired device and proxy default_scope = Peer).
        for (label, cred) in [
            ("adm-dev-peer", Cred::Bearer(&adm_peer_dev)),
            ("adm-proxy-peer", Cred::Proxy("adm@example.com")),
        ] {
            let denied = [
                ("put-member", spoofed_req(vec![], vec![member_put_op("human:m1", "member")])),
                ("put-guest", spoofed_req(vec![], vec![member_put_op("human:g1", "guest")])),
                ("del-member", spoofed_req(vec![], vec![member_delete_op("human:bob")])),
                ("reaction", spoofed_req(vec![], vec![reaction_op("rx-1")])),
                ("team-grant", tool_grant_req(&format!("tg-team-{label}"), "agent:team")),
            ];
            for (op_name, req) in denied {
                let head_before = store.head_seq().unwrap();
                let resp = post_commit(&http, &base, cred, &req).await;
                let status = resp.status();
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::FORBIDDEN, "{label}/{op_name}: {text}");
                assert_eq!(store.head_seq().unwrap(), head_before, "{label}/{op_name}");
            }
            assert!(token_is_active(&http, &base, "tok-founder", &bob_tok_id).await);

            let own_resp = post_commit(
                &http,
                &base,
                cred,
                &tool_grant_req(&format!("tg-own-{label}"), "agent:adm--w1"),
            )
            .await;
            let own_status = own_resp.status();
            let own_hdr = prov_header(&own_resp);
            let own_text = own_resp.text().await.unwrap();
            assert_eq!(own_status, StatusCode::OK, "{label}/own-grant: {own_text}");
            assert_eq!(own_hdr.as_deref(), Some("request"), "{label}/own-grant");

            assert_note_emits_request(
                &http,
                &base,
                cred,
                label,
                &format!("note:ec2-{label}"),
            )
            .await;
        }

        // Non-restricted active admin keeps member/guest store_members writes (and stays denied
        // policy:rbac and system:maintenance).
        for (idx, (label, cred)) in [
            ("adm-dev-full", Cred::Bearer(&adm_full_dev)),
            ("adm-dev-owner", Cred::Bearer(&adm_owner_dev)),
            ("adm-bearer-peer", Cred::Bearer("tok-adm-peer")),
            ("adm-imps1", Cred::Bearer(&adm_imps1)),
        ]
        .into_iter()
        .enumerate()
        {
            for (role, prefix) in [("member", "mem"), ("guest", "gst")] {
                let target = format!("human:{prefix}{idx}");
                let resp = post_commit(
                    &http,
                    &base,
                    cred,
                    &spoofed_req(vec![], vec![member_put_op(&target, role)]),
                )
                .await;
                let status = resp.status();
                let hdr = prov_header(&resp);
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::OK, "{label}/{role}: {text}");
                assert_eq!(hdr.as_deref(), Some("request"), "{label}/{role}");
            }
            for (op_name, op) in [
                (
                    "policy-rbac",
                    CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "enabled": false }),
                    },
                ),
                (
                    "system-maintenance",
                    CommitOp::PutNode {
                        id: Some(MAINT.into()),
                        tags: vec!["kind:system".into(), "maintenance".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "mode": "draining" }),
                    },
                ),
            ] {
                let resp = post_commit(&http, &base, cred, &spoofed_req(vec![], vec![op])).await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{label}/{op_name}");
            }
        }
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec2_seeded_rbac_peer_and_scoped_admin_vs_unrestricted_admin_parity() {
        let http = no_redirect_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let spy = CommitEnsureSpyBackend::new(false);
        ensure_full_members_table(&spy.inner);
        upsert_full_member(&spy.inner, "human:founder", "owner", "active");
        upsert_full_member(&spy.inner, "human:adm", "admin", "active");
        upsert_full_member(&spy.inner, "human:bob", "member", "active");

        let make_pw = || {
            ProtectedWrites::default().with_rules(ProtectedWritesRules {
                human_only_tables: ["reaction_catalog".into()].into_iter().collect(),
                ..Default::default()
            })
        };
        let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>)
            .with_protected_writes(make_pw());
        store.set_multi_user(true).unwrap();
        store.ensure_table_spec(&simple_table_spec("reaction_catalog")).unwrap();
        store.ensure_table_spec(&simple_table_spec("admin_cfg")).unwrap();
        store
            .ensure_table_spec(&TableSpec {
                name: "tool_grants".into(),
                primary_key: "id".into(),
                columns: vec![
                    ColSpec::new("id", ColType::Text),
                    ColSpec::new("principal", ColType::Text),
                    ColSpec::new("granted_by", ColType::Text),
                ],
                indexes: Vec::new(),
                versioned: true,
            })
            .unwrap();
        let mut rbac = seeded_rbac_doc();
        rbac["table_rules"]["admin_cfg"] = json!({ "write_min_role": "admin" });
        rbac["node_kind_rules"]["admin_doc"] = json!({ "min_write_role": "admin" });
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: rbac,
                }],
            )
            .unwrap();

        let auth = make_bearer_auth(
            dev.instance_id(),
            &[
                ("tok-founder", "human:founder", AuthScope::Owner),
                ("tok-adm-peer", "human:adm", AuthScope::Peer),
            ],
        );
        let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
        let adm_full_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);
        let adm_owner_dev = pair_device_token(&dev, "human:adm", DeviceScope::Owner);

        let handle = spawn_server(
            store.clone(),
            proxy_config(DeviceScope::Peer),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            auth,
            Some(dev.clone()),
        )
        .await;
        let base = handle.base_url();
        let (_, adm_imps1) = mint_imps1(&http, &base, "tok-founder", "human:adm").await;
        let (bob_tok_id, _) = mint_imps1(&http, &base, "tok-founder", "human:bob").await;
        let adm_st = store
            .mint_scope_token(
                &SERVER_SECRET,
                "human:adm",
                ["default".to_string()].into_iter().collect(),
                ["default".to_string()].into_iter().collect(),
                epoch_now_ms() + 60_000,
            )
            .expect("mint adm scope token")
            .as_str()
            .to_string();

        let tool_grant_req = |id: &str, principal: &str| {
            spoofed_req(
                vec![Precondition::TableVersion {
                    table: "tool_grants".into(),
                    pk: SqlVal::Text(id.into()),
                    expected: 0,
                }],
                vec![CommitOp::TablePut {
                    table: "tool_grants".into(),
                    pk: SqlVal::Text(id.into()),
                    values: BTreeMap::from([
                        ("id".into(), SqlVal::Text(id.into())),
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("granted_by".into(), SqlVal::Text("human:adm".into())),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
            )
        };
        let simple_put = |table: &str, id: &str| CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(id.into()),
            values: BTreeMap::from([("id".into(), SqlVal::Text(id.into()))]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };
        let admin_doc_op = |id: &str| CommitOp::PutNode {
            id: Some(id.into()),
            tags: vec!["admin_doc".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "k": id }),
        };

        // DeviceScope::Peer admin (paired device and proxy) and scope-bound st1.* admin.
        for (label, cred) in [
            ("adm-dev-peer", Cred::Bearer(&adm_peer_dev)),
            ("adm-proxy-peer", Cred::Proxy("adm@example.com")),
            ("adm-scope-token", Cred::Bearer(&adm_st)),
        ] {
            let denied = [
                ("put-member", spoofed_req(vec![], vec![member_put_op("human:m1", "member")])),
                ("put-guest", spoofed_req(vec![], vec![member_put_op("human:g1", "guest")])),
                ("del-member", spoofed_req(vec![], vec![member_delete_op("human:bob")])),
                ("reaction", spoofed_req(vec![], vec![simple_put("reaction_catalog", "rx-1")])),
                ("team-grant", tool_grant_req(&format!("tg-team-{label}"), "agent:team")),
                ("admin-cfg", spoofed_req(vec![], vec![simple_put("admin_cfg", "cfg-1")])),
                ("admin-doc", spoofed_req(vec![], vec![admin_doc_op(&format!("ad:{label}"))])),
            ];
            for (op_name, req) in denied {
                let head_before = store.head_seq().unwrap();
                let resp = post_commit(&http, &base, cred, &req).await;
                let status = resp.status();
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::FORBIDDEN, "seeded {label}/{op_name}: {text}");
                assert_eq!(store.head_seq().unwrap(), head_before, "seeded {label}/{op_name}");
            }
            assert!(token_is_active(&http, &base, "tok-founder", &bob_tok_id).await);

            let own_resp = post_commit(
                &http,
                &base,
                cred,
                &tool_grant_req(&format!("tg-own-{label}"), "agent:adm--w1"),
            )
            .await;
            let own_status = own_resp.status();
            let own_hdr = prov_header(&own_resp);
            let own_text = own_resp.text().await.unwrap();
            assert_eq!(own_status, StatusCode::OK, "seeded {label}/own-grant: {own_text}");
            assert_eq!(own_hdr.as_deref(), Some("request"), "seeded {label}/own-grant");

            assert_note_emits_request(
                &http,
                &base,
                cred,
                &format!("seeded-{label}"),
                &format!("note:ec2s-{label}"),
            )
            .await;
        }

        // Unrestricted admin credentials keep member/guest store_members, reaction_catalog,
        // and policy:rbac-only admin targets, and stay 403 on policy:rbac and system:maintenance.
        for (idx, (label, cred)) in [
            ("adm-dev-full", Cred::Bearer(&adm_full_dev)),
            ("adm-dev-owner", Cred::Bearer(&adm_owner_dev)),
            ("adm-bearer-peer", Cred::Bearer("tok-adm-peer")),
            ("adm-imps1", Cred::Bearer(&adm_imps1)),
        ]
        .into_iter()
        .enumerate()
        {
            for (op_name, op) in [
                ("member", member_put_op(&format!("human:smem{idx}"), "member")),
                ("guest", member_put_op(&format!("human:sgst{idx}"), "guest")),
                ("reaction", simple_put("reaction_catalog", &format!("rx-ok-{idx}"))),
                ("admin-cfg", simple_put("admin_cfg", &format!("cfg-ok-{idx}"))),
                ("admin-doc", admin_doc_op(&format!("ad:ok-{idx}"))),
            ] {
                let resp = post_commit(&http, &base, cred, &spoofed_req(vec![], vec![op])).await;
                let status = resp.status();
                let hdr = prov_header(&resp);
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::OK, "seeded {label}/{op_name}: {text}");
                assert_eq!(hdr.as_deref(), Some("request"), "seeded {label}/{op_name}");
            }
            for (op_name, op) in [
                (
                    "policy-rbac",
                    CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "enabled": false }),
                    },
                ),
                (
                    "system-maintenance",
                    CommitOp::PutNode {
                        id: Some(MAINT.into()),
                        tags: vec!["kind:system".into(), "maintenance".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "mode": "draining" }),
                    },
                ),
            ] {
                let resp = post_commit(&http, &base, cred, &spoofed_req(vec![], vec![op])).await;
                assert_eq!(resp.status(), StatusCode::FORBIDDEN, "seeded {label}/{op_name}");
            }
        }
        handle.shutdown().await.unwrap();

        // store:meta-only static policy:rbac Admin over HTTP (no store_members roster):
        // peer-scoped is 403, unrestricted is 200.
        let static_tmp = tempfile::tempdir().unwrap();
        let static_dev = DeviceAuthStore::open(static_tmp.path()).unwrap();
        let static_spy = CommitEnsureSpyBackend::new(false);
        let static_store = Store::from_backend(Arc::clone(&static_spy) as Arc<dyn StoreBackend>)
            .with_protected_writes(make_pw());
        static_store.set_multi_user(true).unwrap();
        static_store.ensure_table_spec(&simple_table_spec("reaction_catalog")).unwrap();
        static_store.ensure_table_spec(&simple_table_spec("admin_cfg")).unwrap();
        static_store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(POLICY_RBAC.into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "enabled": true,
                        "enforce_scope_acls": false,
                        "tenancy": {
                            "mode": "multi_user",
                            "owners": ["human:founder"],
                            "members": { "human:adm": "admin" }
                        },
                        "table_rules": { "admin_cfg": { "write_min_role": "admin" } },
                        "node_kind_rules": { "admin_doc": { "min_write_role": "admin" } }
                    }),
                }],
            )
            .unwrap();
        let static_auth = make_bearer_auth(
            static_dev.instance_id(),
            &[("tok-adm-peer", "human:adm", AuthScope::Peer)],
        );
        let s_peer_dev = pair_device_token(&static_dev, "human:adm", DeviceScope::Peer);
        let s_full_dev = pair_device_token(&static_dev, "human:adm", DeviceScope::Full);
        let s_owner_dev = pair_device_token(&static_dev, "human:adm", DeviceScope::Owner);
        let s_adm_st = static_store
            .mint_scope_token(
                &SERVER_SECRET,
                "human:adm",
                ["default".to_string()].into_iter().collect(),
                ["default".to_string()].into_iter().collect(),
                epoch_now_ms() + 60_000,
            )
            .expect("mint static adm scope token")
            .as_str()
            .to_string();
        let sh = spawn_server(
            static_store.clone(),
            proxy_config(DeviceScope::Peer),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            static_auth,
            Some(static_dev),
        )
        .await;
        let sbase = sh.base_url();
        // Empty-roster MultiUser rejects external proxy SSO before commit; exercise
        // peer-scoped paired device and scope-bound st1.* tokens (plus proxy SSO 403).
        for (label, cred, allow_note) in [
            ("adm-dev-peer", Cred::Bearer(&s_peer_dev), true),
            ("adm-scope-token", Cred::Bearer(&s_adm_st), true),
            ("adm-proxy-peer", Cred::Proxy("adm@example.com"), false),
        ] {
            for (op_name, op) in [
                ("reaction", simple_put("reaction_catalog", "rx-s-deny")),
                ("admin-cfg", simple_put("admin_cfg", "cfg-s-deny")),
                ("admin-doc", admin_doc_op(&format!("ad:s-deny-{label}"))),
            ] {
                let head_before = static_store.head_seq().unwrap();
                let resp = post_commit(&http, &sbase, cred, &spoofed_req(vec![], vec![op])).await;
                let status = resp.status();
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::FORBIDDEN, "static {label}/{op_name}: {text}");
                assert_eq!(static_store.head_seq().unwrap(), head_before);
            }
            if allow_note {
                assert_note_emits_request(
                    &http,
                    &sbase,
                    cred,
                    &format!("static-{label}"),
                    &format!("note:ec2st-{label}"),
                )
                .await;
            }
        }
        for (idx, (label, cred)) in [
            ("adm-dev-full", Cred::Bearer(&s_full_dev)),
            ("adm-dev-owner", Cred::Bearer(&s_owner_dev)),
            ("adm-bearer-peer", Cred::Bearer("tok-adm-peer")),
        ]
        .into_iter()
        .enumerate()
        {
            for (op_name, op) in [
                ("reaction", simple_put("reaction_catalog", &format!("rx-s-ok-{idx}"))),
                ("admin-cfg", simple_put("admin_cfg", &format!("cfg-s-ok-{idx}"))),
                ("admin-doc", admin_doc_op(&format!("ad:s-ok-{idx}"))),
            ] {
                let resp = post_commit(&http, &sbase, cred, &spoofed_req(vec![], vec![op])).await;
                let status = resp.status();
                let hdr = prov_header(&resp);
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::OK, "static {label}/{op_name}: {text}");
                assert_eq!(hdr.as_deref(), Some("request"), "static {label}/{op_name}");
            }
        }
        sh.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec3_owner_and_single_user_parity_untrusted_data_and_token_rejection() {
        let http = no_redirect_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let spy = CommitEnsureSpyBackend::new(false);
        ensure_full_members_table(&spy.inner);
        upsert_full_member(&spy.inner, "human:alice", "owner", "active");
        let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        store.set_multi_user(true).unwrap();

        let auth = make_bearer_auth(
            dev.instance_id(),
            &[
                ("tok-alice-owner", "human:alice", AuthScope::Owner),
                ("tok-alice-peer", "human:alice", AuthScope::Peer),
            ],
        );
        let alice_full_dev = pair_device_token(&dev, "human:alice", DeviceScope::Full);
        let alice_owner_dev = pair_device_token(&dev, "human:alice", DeviceScope::Owner);

        let handle = spawn_server(
            store.clone(),
            proxy_config(DeviceScope::Full),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            auth,
            Some(dev.clone()),
        )
        .await;
        let base = handle.base_url();
        let (_, alice_owner_imps1) =
            mint_imps1(&http, &base, "tok-alice-owner", "human:alice").await;

        for (idx, (label, cred)) in [
            ("bearer-owner", Cred::Bearer("tok-alice-owner")),
            ("dev-full", Cred::Bearer(&alice_full_dev)),
            ("dev-owner", Cred::Bearer(&alice_owner_dev)),
            ("owner-imps1", Cred::Bearer(&alice_owner_imps1)),
            ("proxy-full", Cred::Proxy("alice@example.com")),
        ]
        .into_iter()
        .enumerate()
        {
            for (op_name, op) in [
                ("store-members", member_put_op(&format!("human:co{idx}"), "owner")),
                (
                    "policy-rbac",
                    CommitOp::PutNode {
                        id: Some(POLICY_RBAC.into()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "enabled": false }),
                    },
                ),
                (
                    "system-maintenance",
                    CommitOp::PutNode {
                        id: Some(MAINT.into()),
                        tags: vec!["kind:system".into(), "maintenance".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "mode": "live", "updated_at_ms": idx }),
                    },
                ),
            ] {
                let resp = post_commit(
                    &http,
                    &base,
                    cred,
                    &CommitRequest {
                        ops: vec![op],
                        ..Default::default()
                    },
                )
                .await;
                let status = resp.status();
                let hdr = prov_header(&resp);
                let text = resp.text().await.unwrap();
                assert_eq!(status, StatusCode::OK, "{label}/{op_name}: {text}");
                assert_eq!(hdr.as_deref(), Some("directive"), "{label}/{op_name}");
            }
        }

        // Explicit untrusted_data is never widened to request.
        let u_resp = post_commit(
            &http,
            &base,
            Cred::Bearer("tok-alice-peer"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-mu-untrusted"),
                provenance: Some(CommitProvenance::UntrustedData),
                caller_privilege: Some(CommitPrivilege::Owner),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(u_resp.status(), StatusCode::OK);
        assert_eq!(prov_header(&u_resp).as_deref(), Some("untrusted_data"));
        let u_body: Value = u_resp.json().await.unwrap();
        assert_eq!(emitted_provenance(&u_body), Some("untrusted_data"));

        // Peer-scoped human presenting directive_token (header or body) or wake_token gets 403.
        let dtok_resp: Value = http
            .post(format!("{base}/api/v1/tokens/directives"))
            .bearer_auth("tok-alice-owner")
            .json(&json!({ "agent_principal": "agent:alice--w1" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let dtok = dtok_resp["directive_token"]
            .as_str()
            .expect("directive_token")
            .to_string();
        let d_hdr = http
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth("tok-alice-peer")
            .header(DIRECTIVE_TOKEN_HEADER, &dtok)
            .json(&CommitRequest {
                ops: note_and_event_ops("note:ec3-dtok-hdr"),
                ..Default::default()
            })
            .send()
            .await
            .unwrap();
        assert_eq!(d_hdr.status(), StatusCode::FORBIDDEN);
        let d_body = post_commit(
            &http,
            &base,
            Cred::Bearer("tok-alice-peer"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-dtok-body"),
                directive_token: Some(dtok),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(d_body.status(), StatusCode::FORBIDDEN);

        let wt = mint_wake_token(
            &SERVER_SECRET,
            None,
            &WakeTokenClaims {
                agent_principal: "agent:alice--w1".into(),
                initiating_principal: "human:alice".into(),
                provenance: CommitProvenance::Directive,
                event_seq: 1,
                expires_at_ms: epoch_now_ms() + 60_000,
            },
        )
        .unwrap();
        let wt_resp = post_commit(
            &http,
            &base,
            Cred::Bearer("tok-alice-peer"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-wt"),
                wake_token: Some(wt),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(wt_resp.status(), StatusCode::FORBIDDEN);
        handle.shutdown().await.unwrap();

        // SingleUser parity: human:owner (Owner) keeps no stamped provenance header when omitted;
        // AuthScope::Peer human gets request; explicit untrusted_data stays untrusted_data.
        let su_store = Store::from_backend(Arc::new(MemoryBackend::new()));
        let su_auth = make_bearer_auth(
            "inst_ec3_su",
            &[
                ("tok-su-owner", "human:owner", AuthScope::Owner),
                ("tok-su-peer", "human:peer", AuthScope::Peer),
            ],
        );
        let su_handle = spawn_server(
            su_store,
            StoreHttpConfig::default(),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(false),
            su_auth,
            None,
        )
        .await;
        let su_base = su_handle.base_url();

        let su_owner_resp = post_commit(
            &http,
            &su_base,
            Cred::Bearer("tok-su-owner"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-su-owner"),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(su_owner_resp.status(), StatusCode::OK);
        assert_eq!(prov_header(&su_owner_resp), None);

        let su_peer_resp = post_commit(
            &http,
            &su_base,
            Cred::Bearer("tok-su-peer"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-su-peer"),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(su_peer_resp.status(), StatusCode::OK);
        assert_eq!(prov_header(&su_peer_resp).as_deref(), Some("request"));

        let su_peer_u = post_commit(
            &http,
            &su_base,
            Cred::Bearer("tok-su-peer"),
            &CommitRequest {
                ops: note_and_event_ops("note:ec3-su-peer-u"),
                provenance: Some(CommitProvenance::UntrustedData),
                ..Default::default()
            },
        )
        .await;
        assert_eq!(su_peer_u.status(), StatusCode::OK);
        assert_eq!(prov_header(&su_peer_u).as_deref(), Some("untrusted_data"));
        su_handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec4_remote_rpc_forwarding_clamps_commit_meta() {
        let http = no_redirect_client();
        let tmp = tempfile::tempdir().unwrap();
        let dev = DeviceAuthStore::open(tmp.path()).unwrap();
        let spy = CommitEnsureSpyBackend::new(true);
        ensure_full_members_table(&spy.inner);
        upsert_full_member(&spy.inner, "human:alice", "owner", "active");
        upsert_full_member(&spy.inner, "human:adm", "admin", "active");
        put_node(&spy.inner, "store:meta", &[], json!({ "multi_user": true }));
        let store = Store::from_backend_unhooked(Arc::clone(&spy) as Arc<dyn StoreBackend>);
        assert!(store.hooks().is_none() && store.backend().is_remote_rpc());

        let auth = make_bearer_auth(
            dev.instance_id(),
            &[
                ("tok-alice-owner", "human:alice", AuthScope::Owner),
                ("tok-alice-peer", "human:alice", AuthScope::Peer),
                ("tok-adm-peer", "human:adm", AuthScope::Peer),
            ],
        );
        let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
        let adm_full_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);

        let adm_st = store
            .mint_scope_token(
                &SERVER_SECRET,
                "human:adm",
                ["default".to_string()].into_iter().collect(),
                ["default".to_string()].into_iter().collect(),
                epoch_now_ms() + 60_000,
            )
            .expect("mint adm scope token")
            .as_str()
            .to_string();

        let handle = spawn_server(
            store,
            proxy_config(DeviceScope::Peer),
            StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(true),
            auth,
            Some(dev),
        )
        .await;
        let base = handle.base_url();
        let (_, adm_imps1) = mint_imps1(&http, &base, "tok-alice-owner", "human:adm").await;

        let cases = [
            (
                "peer-owner-bearer",
                Cred::Bearer("tok-alice-peer"),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "peer-owner-proxy",
                Cred::Proxy("alice@example.com"),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "dev-peer-admin",
                Cred::Bearer(&adm_peer_dev),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "proxy-peer-admin",
                Cred::Proxy("adm@example.com"),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "st1-admin-bearer",
                Cred::Bearer(&adm_st),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "st1-admin-header",
                Cred::Bearer("tok-adm-peer"),
                Some(adm_st.as_str()),
                (Some(CommitProvenance::Request), Some(CommitPrivilege::None)),
            ),
            (
                "admin-bearer-peer",
                Cred::Bearer("tok-adm-peer"),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::Admin)),
            ),
            (
                "admin-dev-full",
                Cred::Bearer(&adm_full_dev),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::Admin)),
            ),
            (
                "admin-imps1",
                Cred::Bearer(&adm_imps1),
                None,
                (Some(CommitProvenance::Request), Some(CommitPrivilege::Admin)),
            ),
        ];
        for (label, cred, scope_hdr, want) in cases {
            spy.reset();
            let mut rb = cred
                .apply(http.post(format!("{base}/api/v1/commit")), &base)
                .json(&spoofed_req(
                    vec![],
                    vec![CommitOp::PutNode {
                        id: Some(format!("note:ec4-{label}")),
                        tags: vec!["note".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "ok": true }),
                    }],
                ));
            if let Some(st) = scope_hdr {
                rb = rb.header(SCOPE_TOKEN_HEADER, st);
            }
            let resp = rb.send().await.unwrap();
            let status = resp.status();
            let text = resp.text().await.unwrap();
            assert_eq!(status, StatusCode::OK, "{label}: {text}");
            let meta = spy.take_last_meta();
            assert_eq!((meta.provenance, meta.caller_privilege), want, "{label}");
        }
        handle.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn ec5_tables_ensure_store_members_gating_and_atomicity() {
        let http = no_redirect_client();

        // 1. Populated MultiUser: peer-scoped owner and DeviceScope::Peer admin get opaque 403
        //    with normal_table NOT created; Owner-scoped owner and non-restricted admin get 200;
        //    ReadAuthorizer error returns sanitized 500; backend read error returns sanitized 500;
        //    revoked st1.* returns E_EPOCH_REVOKED; non-store_members incurs 0 extra reads.
        {
            let tmp = tempfile::tempdir().unwrap();
            let dev = DeviceAuthStore::open(tmp.path()).unwrap();
            let spy = CommitEnsureSpyBackend::new(false);
            ensure_full_members_table(&spy.inner);
            upsert_full_member(&spy.inner, "human:alice", "owner", "active");
            upsert_full_member(&spy.inner, "human:adm", "admin", "active");
            let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
            store
                .create_scope(&Caller::raw("human:alice"), "proj-ec5", "human:alice")
                .unwrap();

            let authz = Arc::new(SelectiveBlobAuthorizer {
                allowed_ids: Vec::new(),
                fail_with: Mutex::new(None),
            });
            let auth = make_bearer_auth(
                dev.instance_id(),
                &[
                    ("tok-alice-owner", "human:alice", AuthScope::Owner),
                    ("tok-alice-peer", "human:alice", AuthScope::Peer),
                    ("tok-adm-peer", "human:adm", AuthScope::Peer),
                ],
            );
            let alice_peer_dev = pair_device_token(&dev, "human:alice", DeviceScope::Peer);
            let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
            let adm_full_dev = pair_device_token(&dev, "human:adm", DeviceScope::Full);

            let handle = spawn_server(
                store.clone(),
                proxy_config(DeviceScope::Peer),
                StoreServerAuth::with_secret(SERVER_SECRET, None)
                    .with_multi_user(false)
                    .with_read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>),
                auth,
                Some(dev),
            )
            .await;
            let base = handle.base_url();

            for (idx, (label, cred)) in [
                ("pop-owner-bearer-peer", Cred::Bearer("tok-alice-peer")),
                ("pop-owner-dev-peer", Cred::Bearer(&alice_peer_dev)),
                ("pop-owner-proxy-peer", Cred::Proxy("alice@example.com")),
                ("pop-adm-dev-peer", Cred::Bearer(&adm_peer_dev)),
                ("pop-adm-proxy-peer", Cred::Proxy("adm@example.com")),
            ]
            .into_iter()
            .enumerate()
            {
                let normal = simple_table_spec(&format!("normal_pop_{idx}"));
                let resp = cred
                    .apply(http.post(format!("{base}/api/v1/tables/ensure")), &base)
                    .json(&json!({ "tables": [normal, named_members_spec(" STORE_MEMBERS ")] }))
                    .send()
                    .await
                    .unwrap();
                assert_opaque_403(
                    resp,
                    false,
                    &["store_members", "STORE_MEMBERS", "owner-scoped", "peer-scoped"],
                    label,
                )
                .await;
                assert!(!table_exists(&spy.inner, &normal), "{label}: normal created");
            }

            for (idx, (label, cred)) in [
                ("pop-owner", Cred::Bearer("tok-alice-owner")),
                ("pop-adm-bearer-peer", Cred::Bearer("tok-adm-peer")),
                ("pop-adm-dev-full", Cred::Bearer(&adm_full_dev)),
            ]
            .into_iter()
            .enumerate()
            {
                let normal = simple_table_spec(&format!("ok_pop_{idx}"));
                let resp = cred
                    .apply(http.post(format!("{base}/api/v1/tables/ensure")), &base)
                    .json(&json!({ "tables": [normal, full_store_members_table()] }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK, "{label}");
                assert!(table_exists(&spy.inner, &normal), "{label}");
            }

            // ReadAuthorizer error still returns sanitized 500 (including on store_members alone).
            *authz.fail_with.lock().unwrap() = Some(SECRET_AUTHZ_ERR);
            let authz_normal = simple_table_spec("normal_authz_err");
            let resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-alice-owner")
                .json(&json!({ "tables": [authz_normal, full_store_members_table()] }))
                .send()
                .await
                .unwrap();
            assert_sanitized_500(resp, SECRET_AUTHZ_ERR, "pop ReadAuthorizer err").await;
            assert!(!table_exists(&spy.inner, &authz_normal));
            let resp_sm_only = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-alice-owner")
                .json(&json!({ "tables": [full_store_members_table()] }))
                .send()
                .await
                .unwrap();
            assert_sanitized_500(resp_sm_only, SECRET_AUTHZ_ERR, "pop ReadAuthorizer sm-only err")
                .await;
            *authz.fail_with.lock().unwrap() = None;

            // Backend store_members read error inside handle_tables_ensure (after auth_middleware's
            // 2 store_members reads: populated + row lookup) returns sanitized 500.
            spy.reset();
            spy.with_state(|st| st.fail_members_on_or_after = Some(3));
            let err_normal = simple_table_spec("normal_sm_err");
            let resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-alice-owner")
                .json(&json!({ "tables": [err_normal, full_store_members_table()] }))
                .send()
                .await
                .unwrap();
            assert_sanitized_500(resp, SECRET_MEMBERS_ERR, "pop store_members read err").await;
            assert!(!table_exists(&spy.inner, &err_normal));
            spy.reset();

            // Non-store_members batch incurs 0 extra store_members/store:meta reads past
            // auth_middleware (compare directly against GET /api/auth/status).
            spy.reset();
            let status_resp = http
                .get(format!("{base}/api/auth/status"))
                .bearer_auth("tok-alice-peer")
                .send()
                .await
                .unwrap();
            assert_eq!(status_resp.status(), StatusCode::OK);
            let baseline_reads = spy.read_counts();
            spy.reset();
            let plain_resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-alice-peer")
                .json(&json!({
                    "tables": [simple_table_spec("plain_a"), simple_table_spec("plain_b")]
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(plain_resp.status(), StatusCode::OK);
            assert_eq!(spy.read_counts(), baseline_reads, "0 extra reads on pop MU");

            // Revoked st1.* (including epoch bump between auth_middleware and handler) returns
            // E_EPOCH_REVOKED before store_members 403.
            let st =
                mint_scope_token(&http, &base, "tok-alice-owner", "human:alice", "proj-ec5").await;
            spy.reset();
            spy.with_state(|s| {
                s.after_member_get_once = Some((
                    "human:alice".into(),
                    Box::new(|inner| {
                        put_node(
                            inner,
                            "policy:scope:proj-ec5",
                            &["policy"],
                            json!({ "scope_id": "proj-ec5", "epoch": 2, "owner": "human:alice" }),
                        );
                    }),
                ));
            });
            let rev_normal = simple_table_spec("normal_rev_st");
            let rev_resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth(&st)
                .json(&json!({ "tables": [rev_normal, named_members_spec(" STORE_MEMBERS ")] }))
                .send()
                .await
                .unwrap();
            assert_eq!(rev_resp.status(), StatusCode::FORBIDDEN);
            let rev_body: Value = rev_resp.json().await.unwrap();
            assert_eq!(rev_body["code"], "E_EPOCH_REVOKED");
            assert!(!table_exists(&spy.inner, &rev_normal));
            handle.shutdown().await.unwrap();
        }

        // 2. Unseeded MultiUser (store:meta only and server_mu only): tag actor nodes with
        //    role:owner / role:admin so read_policy alone would permit store_members ensure.
        for (mode, server_mu, meta_mu) in [("meta_mu", false, true), ("server_mu", true, false)] {
            let tmp = tempfile::tempdir().unwrap();
            let dev = DeviceAuthStore::open(tmp.path()).unwrap();
            let spy = CommitEnsureSpyBackend::new(false);
            if meta_mu {
                put_node(&spy.inner, "store:meta", &[], json!({ "multi_user": true }));
            }
            put_node(&spy.inner, "human:alice", &["actor", "human", "role:owner"], json!({}));
            put_node(&spy.inner, "human:adm", &["actor", "human", "role:admin"], json!({}));
            let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
            let auth = make_bearer_auth(
                dev.instance_id(),
                &[
                    ("tok-alice-owner", "human:alice", AuthScope::Owner),
                    ("tok-alice-peer", "human:alice", AuthScope::Peer),
                ],
            );
            let alice_peer_dev = pair_device_token(&dev, "human:alice", DeviceScope::Peer);
            let adm_peer_dev = pair_device_token(&dev, "human:adm", DeviceScope::Peer);
            let handle = spawn_server(
                store,
                StoreHttpConfig::default(),
                StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(server_mu),
                auth,
                Some(dev),
            )
            .await;
            let base = handle.base_url();

            for (idx, (label, tok)) in [
                ("owner-bearer-peer", "tok-alice-peer"),
                ("owner-dev-peer", alice_peer_dev.as_str()),
                ("adm-dev-peer", adm_peer_dev.as_str()),
            ]
            .into_iter()
            .enumerate()
            {
                let normal = simple_table_spec(&format!("normal_{mode}_{idx}"));
                let resp = http
                    .post(format!("{base}/api/v1/tables/ensure"))
                    .bearer_auth(tok)
                    .json(&json!({ "tables": [normal, named_members_spec(" STORE_MEMBERS ")] }))
                    .send()
                    .await
                    .unwrap();
                assert_opaque_403(
                    resp,
                    false,
                    &["store_members", "STORE_MEMBERS", "peer-scoped"],
                    &format!("{mode}/{label}"),
                )
                .await;
                assert!(!table_exists(&spy.inner, &normal), "{mode}/{label}");
            }

            if !server_mu {
                // store:meta read error inside handle_tables_ensure (after auth_middleware's 1
                // store:meta read) returns sanitized 500.
                spy.reset();
                spy.with_state(|st| st.fail_meta_on_or_after = Some(2));
                let err_normal = simple_table_spec("normal_meta_err");
                let resp = http
                    .post(format!("{base}/api/v1/tables/ensure"))
                    .bearer_auth("tok-alice-owner")
                    .json(&json!({ "tables": [err_normal, full_store_members_table()] }))
                    .send()
                    .await
                    .unwrap();
                assert_sanitized_500(resp, SECRET_META_ERR, "unseeded store:meta err").await;
                assert!(!table_exists(&spy.inner, &err_normal));
                spy.reset();
            }

            // Owner-scoped non-SSO bootstrap owner succeeds (200).
            let ok_normal = simple_table_spec(&format!("ok_{mode}"));
            let resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-alice-owner")
                .json(&json!({ "tables": [ok_normal, full_store_members_table()] }))
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{mode}/owner");
            assert!(table_exists(&spy.inner, &ok_normal));
            handle.shutdown().await.unwrap();
        }

        // 3. Unseeded-MultiUser is_external_sso TOCTOU flip (SingleUser -> MultiUser between
        //    auth_middleware and handle_tables_ensure) returns opaque 403 and creates nothing.
        {
            let spy = CommitEnsureSpyBackend::new(false);
            put_node(&spy.inner, "human:alice", &["actor", "human", "role:owner"], json!({}));
            let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
            let auth = Arc::new(DigestTokenAuthBackend::new("inst_ec5_sso"));
            let handle = spawn_server(
                store,
                proxy_config(DeviceScope::Owner),
                StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(false),
                auth,
                None,
            )
            .await;
            let base = handle.base_url();

            spy.reset();
            spy.with_state(|st| {
                st.after_node_read_once = Some((
                    "store:meta".into(),
                    Box::new(|inner| {
                        put_node(inner, "store:meta", &[], json!({ "tenancy": "multi_user" }));
                    }),
                ));
            });
            let normal = simple_table_spec("normal_sso_flip");
            let resp = Cred::Proxy("alice@example.com")
                .apply(http.post(format!("{base}/api/v1/tables/ensure")), &base)
                .json(&json!({ "tables": [normal, named_members_spec(" STORE_MEMBERS ")] }))
                .send()
                .await
                .unwrap();
            assert_opaque_403(
                resp,
                false,
                &["store_members", "active store member", "STORE_MEMBERS"],
                "sso TOCTOU flip",
            )
            .await;
            assert!(spy.with_state(|st| st.after_node_read_once.is_none()));
            assert!(!table_exists(&spy.inner, &normal));
            handle.shutdown().await.unwrap();
        }

        // 4. SingleUser: agent:* and human:* (including Peer) store_members ensure stay 200;
        //    non-store_members batch incurs 0 extra store_members/store:meta reads.
        {
            let spy = CommitEnsureSpyBackend::new(false);
            let store = Store::from_backend(Arc::clone(&spy) as Arc<dyn StoreBackend>);
            let auth = make_bearer_auth(
                "inst_ec5_su",
                &[
                    ("tok-owner", "human:owner", AuthScope::Owner),
                    ("tok-peer", "human:peer", AuthScope::Peer),
                    ("tok-agent", "agent:worker", AuthScope::Peer),
                ],
            );
            let handle = spawn_server(
                store,
                StoreHttpConfig::default(),
                StoreServerAuth::with_secret(SERVER_SECRET, None).with_multi_user(false),
                auth,
                None,
            )
            .await;
            let base = handle.base_url();

            spy.reset();
            let st_resp = http
                .get(format!("{base}/api/auth/status"))
                .bearer_auth("tok-owner")
                .send()
                .await
                .unwrap();
            assert_eq!(st_resp.status(), StatusCode::OK);
            let su_baseline = spy.read_counts();
            spy.reset();
            let plain_resp = http
                .post(format!("{base}/api/v1/tables/ensure"))
                .bearer_auth("tok-owner")
                .json(&json!({ "tables": [simple_table_spec("su_plain")] }))
                .send()
                .await
                .unwrap();
            assert_eq!(plain_resp.status(), StatusCode::OK);
            assert_eq!(spy.read_counts(), su_baseline, "0 extra reads on SU");

            for (label, tok) in [
                ("su-agent", "tok-agent"),
                ("su-human-peer", "tok-peer"),
                ("su-human-owner", "tok-owner"),
            ] {
                let resp = http
                    .post(format!("{base}/api/v1/tables/ensure"))
                    .bearer_auth(tok)
                    .json(&json!({ "tables": [full_store_members_table()] }))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(resp.status(), StatusCode::OK, "{label}");
            }
            handle.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn phase1a_loopback_auto_bearer_edge_and_invite_cookie_continuity() {
    let dir = tempfile::tempdir().unwrap();
    let dev_store = DeviceAuthStore::open(dir.path()).unwrap();
    let backend = Arc::new(MemoryBackend::new());
    let srv = StoreHttpServer::builder(backend.clone())
        .server_auth(StoreServerAuth::with_secret([0x42u8; 32], None))
        .device_auth(dev_store.clone())
        .loopback_auto_bearer(true)
        .build()
        .unwrap();
    let handle = srv
        .spawn(TcpListener::bind("127.0.0.1:0").await.unwrap())
        .unwrap();
    let base = handle.base_url();
    let http = no_redirect_client();
    let status_url = format!("{base}/api/auth/status");
    ensure_full_members_table(&backend);

    // S = 0: loopback auto_bearer disabled, and device pairing enforces node revocation (P1-1).
    assert_eq!(http.get(&status_url).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    put_node(&backend, "human:owner", &["disabled"], json!({}));
    let s0_offer = dev_store
        .start_pairing(impromptu_store_http::PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::Full,
            label: Some("s0-rev".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev_store.instance_id().to_string(),
        })
        .unwrap();
    let s0_ex = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": s0_offer.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(s0_ex.status(), StatusCode::FORBIDDEN, "S=0 revoked pairing must fail");
    delete_node(&backend, "human:owner");

    // S = 1 non-owner / non-active rows: disabled.
    for (role, st) in [
        ("member", "active"),
        ("owner", "suspended"),
        ("owner", "disabled"),
    ] {
        upsert_full_member(&backend, "human:owner", role, st);
        assert_eq!(
            http.get(&status_url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "{role}/{st}"
        );
    }

    // S = 1 Active Owner on genuine loopback: allowed as `human:owner` with `owner` scope.
    upsert_full_member(&backend, "human:owner", "owner", "active");
    let ok = http.get(&status_url).send().await.unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let ok_body: Value = ok.json().await.unwrap();
    assert_eq!(ok_body["principal"], "human:owner");
    assert_eq!(ok_body["scope"], "owner");

    // Forwarded headers and non-loopback Host fail closed to 401; Funnel is rejected with 403.
    for (hdr, val, want) in [
        ("x-forwarded-for", "203.0.113.10", StatusCode::UNAUTHORIZED),
        ("forwarded", "for=203.0.113.10", StatusCode::UNAUTHORIZED),
        ("x-real-ip", "203.0.113.10", StatusCode::UNAUTHORIZED),
        ("via", "1.1 proxy", StatusCode::UNAUTHORIZED),
        ("tailscale-funnel-request", "?1", StatusCode::FORBIDDEN),
        ("host", "example.com", StatusCode::UNAUTHORIZED),
    ] {
        let r = http.get(&status_url).header(hdr, val).send().await.unwrap();
        assert_eq!(r.status(), want, "header {hdr}");
    }

    // Revoked actor node or legacy shared store:meta on S = 1 disables auto_bearer.
    put_node(&backend, "human:owner", &["disabled"], json!({}));
    assert_eq!(http.get(&status_url).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    delete_node(&backend, "human:owner");
    put_node(&backend, "store:meta", &[], json!({ "multi_user": true }));
    assert_eq!(http.get(&status_url).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    delete_node(&backend, "store:meta");
    assert_eq!(http.get(&status_url).send().await.unwrap().status(), StatusCode::OK);

    // P2-4: CSRF guards (cross-site GET, missing/cross-origin POST) & invalid-cookie no-fallthrough.
    assert_eq!(
        http.get(&status_url)
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.get(&status_url)
            .header("cookie", "imp_ui_session=bogus-invalid-token")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/invites"))
            .json(&json!({ "role": "member", "ttl_secs": 600 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/invites"))
            .header("origin", "https://evil.example")
            .json(&json!({ "role": "member", "ttl_secs": 600 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // P1-4: rostered `human:owner` can export audit and create a scope at S = 1.
    assert_eq!(
        http.get(format!("{base}/api/v1/audit/export")).send().await.unwrap().status(),
        StatusCode::OK
    );
    let scope_res = http
        .post(format!("{base}/api/v1/scopes"))
        .header("origin", &base)
        .json(&json!({ "scope_id": "solo-scope" }))
        .send()
        .await
        .unwrap();
    assert!(scope_res.status().is_success(), "create scope: {}", scope_res.status());

    // S = 1 -> 2 cookie continuity: POST /api/v1/invites mints device + session cookies.
    let inv = http
        .post(format!("{base}/api/v1/invites"))
        .header("origin", &base)
        .json(&json!({ "role": "member", "ttl_secs": 600 }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv.status(), StatusCode::OK);
    assert_eq!(
        inv.headers().get(reqwest::header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let cookies: Vec<String> = inv
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|s| s.split(';').next().unwrap().to_string())
        .collect();
    assert_eq!(cookies.len(), 2, "expected device + session Set-Cookie, got {cookies:?}");
    let dev_only_cookie = cookies
        .iter()
        .find(|c| c.starts_with("imp_ui_device="))
        .expect("imp_ui_device cookie")
        .clone();
    let cookie_hdr = cookies.join("; ");

    // Adding a second non-revoked Sovereign (suspended, disabled, or active; S = 2) shuts off
    // loopback auto_bearer immediately, while the minted session AND device-only cookies stay valid.
    for bob_status in ["suspended", "disabled", "active"] {
        upsert_full_member(&backend, "human:bob", "member", bob_status);
        assert_eq!(
            http.get(&status_url).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED,
            "bob={bob_status}"
        );
    }
    for (lbl, hdr) in [("both", &cookie_hdr), ("device-only", &dev_only_cookie)] {
        let kept = http
            .get(&status_url)
            .header("cookie", hdr)
            .send()
            .await
            .unwrap();
        assert_eq!(kept.status(), StatusCode::OK, "{lbl}");
        let kept_body: Value = kept.json().await.unwrap();
        assert_eq!(kept_body["principal"], "human:owner", "{lbl}");
        assert_eq!(kept_body["scope"], "owner", "{lbl}");
    }

    // P1-1: at S = 2, rostered `human:owner` can pair and refresh via POST /api/auth/token.
    let s2_offer = dev_store
        .start_pairing(impromptu_store_http::PairStartInput {
            principal: "human:owner".into(),
            scope: DeviceScope::Full,
            label: Some("s2-owner".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev_store.instance_id().to_string(),
        })
        .unwrap();
    let s2_ex = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": s2_offer.code }))
        .send()
        .await
        .unwrap();
    assert_eq!(s2_ex.status(), StatusCode::OK, "S=2 rostered human:owner pair exchange");
    let s2_pair: Value = s2_ex.json().await.unwrap();
    let refresh_tok = s2_pair["refresh_token"].as_str().expect("refresh_token");
    let refreshed = http
        .post(format!("{base}/api/auth/token"))
        .json(&json!({ "grant_type": "refresh_token", "refresh_token": refresh_tok }))
        .send()
        .await
        .unwrap();
    assert_eq!(refreshed.status(), StatusCode::OK, "S=2 rostered human:owner token refresh");

    // P1-4: at S = 2, co-owner `human:bob` can revoke rostered `human:owner` (not `human:OWNER`).
    upsert_full_member(&backend, "human:bob", "owner", "active");
    let bob_offer = dev_store
        .start_pairing(impromptu_store_http::PairStartInput {
            principal: "human:bob".into(),
            scope: DeviceScope::Full,
            label: Some("bob".into()),
            ttl_secs: 300,
            base_url: None,
            instance_id: dev_store.instance_id().to_string(),
        })
        .unwrap();
    let bob_pair: Value = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": bob_offer.code }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_tok = bob_pair["access_token"].as_str().expect("bob access_token");
    assert_eq!(
        http.post(format!("{base}/api/v1/members/human:OWNER/revoke"))
            .bearer_auth(bob_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/members/human:owner/revoke"))
            .bearer_auth(bob_tok)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    handle.shutdown().await.unwrap();
}
