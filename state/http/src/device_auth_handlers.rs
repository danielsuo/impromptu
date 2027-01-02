//! Axum HTTP handlers for `/api/auth/{pair/*,token,session,devices*,logout}`
//! backed by [`DeviceAuthStore`].

use crate::auth::{
    append_strict_web_cookies, check_ambient_csrf, check_cookie_csrf, client_ip_from_request,
    device_cookie_header, extract_bearer_token, has_any_cookie, has_named_cookie,
    is_allowed_origin_host, is_https_request, lookup_store_member_row,
    PRINCIPAL_NOT_PERMITTED_REASON,
    parse_single_origin, principal_node_revoked_reason, resolve_request_origin_with,
    session_cookie_header,
    require_principal_or_rostered_default, should_set_device_cookie_secure,
    should_set_session_cookie_secure, strict_device_cookie_header,
    strict_session_cookie_header, AmbientAuthResponse, AuthContext, AuthTransport, Principal,
    TrustedProxy, DEVICE_COOKIE_NAME, HOST_DEVICE_COOKIE_NAME, HOST_SESSION_COOKIE_NAME,
    SESSION_COOKIE_NAME,
};
use crate::config::{authority_host, validate_cors_origin, ApiError};
use crate::device_auth::{
    is_valid_opaque_token, DeviceAuthStore, DeviceScope, PairExchangeInput, PairStartInput,
    DEFAULT_PAIR_TTL_SECS,
};
use crate::handlers::{extract_json, json_no_store};
use crate::scoped_tokens::{
    full_store_members_table_spec, parse_member_role, parse_member_status, read_live_node,
    resolve_checked_store_uid, validate_human_member_principal, SCOPED_REFRESH_PREFIX,
};
use crate::server::{run_blocking, AppState};
use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{ConnectInfo, Extension, Path as AxumPath, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD as B64_STANDARD;
use base64::Engine as _;
use impromptu_core::state::{
    Caller, CommitError, CommitOp, Node, Precondition, SqlVal, StoreBackend,
};
use impromptu_store::backend::store_members_is_populated;
use impromptu_store::policy::{
    normalize_human_profile_fields, owned_agent_namespace_owner, preserve_human_profile_fields,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub(crate) const MAX_AUTH_BODY_BYTES: usize = 16 * 1024;
const HUMAN_ACTOR_REQUIRED_TAGS: &[&str] = &["actor", "human"];
const MAX_PROFILE_CAS_ATTEMPTS: usize = 3;

/// Validates and trims an optional `profile` JSON object supplied during pairing or invite
/// redemption, returning `400` via [`ApiError::from_commit_error`] before any one-time code
/// or invite use is consumed.
pub(crate) fn parse_optional_signup_profile(
    raw: Option<&serde_json::Value>,
) -> Result<BTreeMap<String, String>, ApiError> {
    match raw {
        None | Some(serde_json::Value::Null) => Ok(BTreeMap::new()),
        Some(val) => normalize_human_profile_fields(val).map_err(ApiError::from_commit_error),
    }
}

fn require_device_store(state: &AppState) -> Result<DeviceAuthStore, ApiError> {
    state
        .device_auth
        .clone()
        .ok_or_else(|| ApiError::not_found("device auth is disabled"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PairStartReq {
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    ttl_secs: Option<u64>,
    #[serde(default)]
    scope: Option<DeviceScope>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PairExchangeMode {
    Standard,
    CloudBootstrap,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PairExchangeReq {
    code: String,
    #[serde(default)]
    mode: Option<PairExchangeMode>,
    #[serde(default)]
    device_label: Option<String>,
    #[serde(default)]
    platform: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
    #[serde(default)]
    profile: Option<serde_json::Value>,
}

fn targets_cloud_bootstrap(store: &DeviceAuthStore, req: &PairExchangeReq) -> bool {
    match req.mode {
        Some(PairExchangeMode::CloudBootstrap) => true,
        Some(PairExchangeMode::Standard) => false,
        None => store.should_route_cloud_bootstrap(&req.code),
    }
}

/// Reads a human actor node before checking canonical revocation tags so a
/// concurrent revocation either fails closed here or breaks the subsequent
/// `NodeVersion` CAS precondition.
fn read_unrevoked_human_node(
    backend: &dyn StoreBackend,
    principal: &Principal,
) -> Result<Option<Node>, ApiError> {
    let existing = read_live_node(backend, principal.as_str())?;
    if let Some(reason) = principal_node_revoked_reason(backend, principal)? {
        return Err(ApiError::forbidden_reason(reason));
    }
    Ok(existing)
}

/// Applies validated sign-up/pairing profile fields strictly onto `principal`'s own
/// canonical `human:<id>` actor node as `Caller::new(principal)` (never `Caller::store()`),
/// preserving existing tags and unspecified profile/non-profile body fields via CAS.
fn apply_self_human_profile(
    state: &AppState,
    principal: &Principal,
    profile: &BTreeMap<String, String>,
) -> Result<(), ApiError> {
    if profile.is_empty() {
        return Ok(());
    }
    if state.config.read_only {
        return Err(ApiError::forbidden_reason("store is read-only"));
    }
    if !principal.is_human() {
        return Err(ApiError::forbidden_reason(
            "only a human principal can set a user profile",
        ));
    }
    let id = principal.as_str();
    let backend = state.store.backend().as_ref();
    let caller = Caller::new(id);
    let mut last_conflict = None;
    for _ in 0..MAX_PROFILE_CAS_ATTEMPTS {
        let existing = read_unrevoked_human_node(backend, principal)?;
        let (expected_ver, ops) = match existing {
            None => {
                let mut body = serde_json::Map::with_capacity(profile.len());
                for (k, v) in profile {
                    body.insert(k.clone(), serde_json::Value::String(v.clone()));
                }
                (
                    0,
                    vec![CommitOp::PutNode {
                        id: Some(id.to_string()),
                        tags: HUMAN_ACTOR_REQUIRED_TAGS
                            .iter()
                            .map(|t| (*t).to_string())
                            .collect(),
                        owner: id.to_string(),
                        body: serde_json::Value::Object(body),
                    }],
                )
            }
            Some(node) => {
                let mut patch = serde_json::Map::new();
                for (k, v) in profile {
                    if node.body.get(k).and_then(serde_json::Value::as_str) != Some(v.as_str()) {
                        patch.insert(k.clone(), serde_json::Value::String(v.clone()));
                    }
                }
                let missing: Vec<String> = HUMAN_ACTOR_REQUIRED_TAGS
                    .iter()
                    .filter(|want| !node.tags.iter().any(|t| t.eq_ignore_ascii_case(want)))
                    .map(|t| (*t).to_string())
                    .collect();
                let mut ops = Vec::with_capacity(2);
                if !patch.is_empty() {
                    ops.push(CommitOp::PatchNode {
                        id: id.to_string(),
                        patch: serde_json::Value::Object(patch),
                        actor: id.to_string(),
                    });
                }
                if !missing.is_empty() {
                    ops.push(CommitOp::AddTags {
                        id: id.to_string(),
                        tags: missing,
                        actor: id.to_string(),
                    });
                }
                if ops.is_empty() {
                    return Ok(());
                }
                (node.version, ops)
            }
        };
        let pre = [Precondition::NodeVersion {
            id: id.to_string(),
            expected: expected_ver,
        }];
        match state.store.commit_as(&caller, &pre, &ops) {
            Ok(_) => return Ok(()),
            Err(err @ CommitError::PreconditionFailed(_)) => last_conflict = Some(err),
            Err(err) => return Err(ApiError::from_commit_error(err)),
        }
    }
    Err(last_conflict.map_or_else(ApiError::internal, ApiError::from_commit_error))
}

fn accept_existing_bootstrap_owner(
    _state: &AppState,
    backend: &dyn StoreBackend,
    principal: &Principal,
    recheck_node: bool,
) -> Result<bool, ApiError> {
    let Some((role, status)) =
        lookup_store_member_row(backend, principal.as_str()).map_err(|_| ApiError::internal())?
    else {
        return Ok(false);
    };
    let parsed_role = parse_member_role(&role).ok_or_else(ApiError::internal)?;
    let parsed_status = parse_member_status(&status).ok_or_else(ApiError::internal)?;
    if parsed_status != "active" {
        return Err(ApiError::forbidden_reason("member_revoked"));
    }
    if parsed_role != "owner" {
        return Err(ApiError::forbidden_reason(
            "cloud bootstrap requires an active store owner",
        ));
    }
    if recheck_node {
        if let Some(reason) = principal_node_revoked_reason(backend, principal)? {
            return Err(ApiError::forbidden_reason(reason));
        }
    }
    Ok(true)
}

fn check_populated_bootstrap_roster(
    state: &AppState,
    backend: &dyn StoreBackend,
    principal: &Principal,
) -> Result<bool, ApiError> {
    if !store_members_is_populated(backend).map_err(|_| ApiError::internal())? {
        return Ok(false);
    }
    // Re-read the target row so a concurrent claim for the same principal
    // resolves idempotently instead of failing as a second owner.
    if accept_existing_bootstrap_owner(state, backend, principal, true)? {
        return Ok(true);
    }
    Err(ApiError::forbidden_reason(
        "store member roster is already established",
    ))
}

/// Validates and records the Mode B cloud bootstrap owner in `store_members`
/// before burning the offer (including exact `human:owner` so it receives
/// immediate `Owner` cookie access through the unified roster, ADR 0001 §4.1).
#[cfg(test)]
pub(crate) fn record_cloud_bootstrap_owner(state: &AppState, principal: &str) -> Result<(), ApiError> {
    record_cloud_bootstrap_owner_with_profile(state, principal, &BTreeMap::new())
}

fn record_cloud_bootstrap_owner_with_profile(
    state: &AppState,
    principal: &str,
    profile: &BTreeMap<String, String>,
) -> Result<(), ApiError> {
    let parsed = Principal::parse(principal)
        .ok()
        .filter(Principal::is_human)
        .ok_or_else(|| ApiError::forbidden_reason("cloud bootstrap requires a human principal"))?;
    let backend = state.store.backend().as_ref();
    let now_ms = backend.now_ms();
    let canon = if parsed.as_str() == impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL {
        Ok(impromptu_core::state::DEFAULT_HUMAN_PRINCIPAL.to_string())
    } else {
        validate_human_member_principal("principal", parsed.as_str(), ApiError::forbidden)
    };
    if let Ok(canon) = canon {
        let bare = canon.strip_prefix("human:").ok_or_else(ApiError::forbidden)?;
        let canon_principal = Principal::Human(canon.clone());
        let existing_node = read_unrevoked_human_node(backend, &canon_principal)?;
        let existing_ver = existing_node.as_ref().map_or(0, |n| n.version);
        if accept_existing_bootstrap_owner(state, backend, &canon_principal, false)?
            || check_populated_bootstrap_roster(state, backend, &canon_principal)?
        {
            return apply_self_human_profile(state, &canon_principal, profile);
        }
        if state.config.read_only {
            return Err(ApiError::forbidden_reason("store is read-only"));
        }
        state
            .store
            .ensure_table_spec(&full_store_members_table_spec())
            .map_err(|_| ApiError::internal())?;
        if check_populated_bootstrap_roster(state, backend, &canon_principal)? {
            return apply_self_human_profile(state, &canon_principal, profile);
        }
        let mut values = BTreeMap::new();
        values.insert("principal".into(), SqlVal::Text(canon.clone()));
        values.insert("external_iss".into(), SqlVal::Null);
        values.insert("external_sub".into(), SqlVal::Null);
        values.insert("role".into(), SqlVal::Text("owner".into()));
        values.insert("status".into(), SqlVal::Text("active".into()));
        values.insert("invited_by".into(), SqlVal::Text(canon.clone()));
        values.insert("joined_at_ms".into(), SqlVal::Int(now_ms));
        values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));
        let pre = vec![
            Precondition::TableVersion {
                table: "store_members".into(),
                pk: SqlVal::Text(canon.clone()),
                expected: 0,
            },
            Precondition::NodeVersion {
                id: format!("agent:{bare}"),
                expected: 0,
            },
            Precondition::NodeVersion {
                id: canon.clone(),
                expected: existing_ver,
            },
        ];
        let mut node_body = serde_json::Map::with_capacity(3 + profile.len());
        node_body.insert("principal".into(), serde_json::Value::String(canon.clone()));
        node_body.insert("role".into(), serde_json::Value::String("owner".into()));
        node_body.insert(
            "claimed_via".into(),
            serde_json::Value::String("cloud_bootstrap".into()),
        );
        for (k, v) in profile {
            node_body.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        preserve_human_profile_fields(existing_node.as_ref().map(|n| &n.body), &mut node_body);
        let ops = vec![
            CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(canon.clone()),
                values,
                actor: canon.clone(),
                silent: false,
            },
            CommitOp::PutNode {
                id: Some(canon.clone()),
                tags: vec!["actor".into(), "human".into(), "role:owner".into()],
                owner: canon.clone(),
                body: serde_json::Value::Object(node_body),
            },
        ];
        return match state.store.commit_as(&Caller::store(), &pre, &ops) {
            Ok(_) => {
                state.invalidate_and_bump_acl();
                Ok(())
            }
            Err(err @ CommitError::PreconditionFailed(_)) => {
                if let Some(reason) = principal_node_revoked_reason(backend, &canon_principal)? {
                    return Err(ApiError::forbidden_reason(reason));
                }
                if accept_existing_bootstrap_owner(state, backend, &canon_principal, false)?
                    || check_populated_bootstrap_roster(state, backend, &canon_principal)?
                {
                    return apply_self_human_profile(state, &canon_principal, profile);
                }
                Err(ApiError::from_commit_error(err))
            }
            Err(err) => Err(ApiError::from_commit_error(err)),
        };
    }

    Err(ApiError::forbidden_reason(PRINCIPAL_NOT_PERMITTED_REASON))
}

fn is_prefetch_or_preview_request(headers: &HeaderMap) -> bool {
    for name in ["sec-purpose", "purpose", "x-purpose", "x-moz"] {
        for val in headers.get_all(name) {
            if let Ok(raw) = val.to_str() {
                let lc = raw.to_ascii_lowercase();
                if lc.contains("prefetch") || lc.contains("preview") || lc.contains("prerender") {
                    return true;
                }
            }
        }
    }
    false
}

fn insert_cloud_pair_security_headers(headers: &mut HeaderMap, is_https: bool) {
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    if is_https {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
}

fn is_top_level_cross_site_navigation(headers: &HeaderMap) -> bool {
    if headers.contains_key(header::ORIGIN) {
        return false;
    }
    let site_ok = single_header_str(headers, "sec-fetch-site").is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("cross-site") || v.eq_ignore_ascii_case("same-site")
    });
    let mode_ok = single_header_str(headers, "sec-fetch-mode")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("navigate"));
    let dest_ok = single_header_str(headers, "sec-fetch-dest")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("document"));
    site_ok && mode_ok && dest_ok
}

fn finish_landing_response(mut resp: Response, is_ambient: bool) -> Response {
    if is_ambient {
        resp.extensions_mut().insert(AmbientAuthResponse);
    }
    resp
}

/// `GET`/`HEAD` `/` and `/pair` — non-burning Mode B cloud bootstrap landing
/// page (`INV-CLOUD-05`). Never reads, logs, validates, reflects, or burns
/// `?pair=` server-side; the first synchronous inline statement strips `?pair=` /
/// `#pair=` via `history.replaceState` before posting to `/api/auth/pair/web`
/// (skipping auto-submit for prefetch/prerender requests).
pub(crate) async fn handle_get_cloud_pair_landing(
    State(state): State<AppState>,
    method: axum::http::Method,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    ts_peer: Option<Extension<ConnectInfo<crate::tailscale::TailscaleUnixPeerCred>>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let is_https = is_https_request(&headers, is_trusted);

    // Mode A first visit (`GET https://<host>.<tailnet>.ts.net/` without `?pair=`):
    // authenticate via `SO_PEERCRED` + live `tailscaled` whois, atomically claim
    // first-owner on an unclaimed Store, and attach strict `__Host-` owner cookies.
    let has_pair_query = uri.query().is_some_and(|q| {
        q.split('&')
            .any(|kv| kv.split('=').next() == Some("pair"))
    });
    let is_prefetch = is_prefetch_or_preview_request(&headers);
    let ambient_ts_peer = if method == axum::http::Method::GET
        && !has_pair_query
        && state.config.auth.tailscale.identity_auth
    {
        ts_peer.map(|Extension(ConnectInfo(peer_cred))| peer_cred)
    } else {
        None
    };
    let is_ambient = ambient_ts_peer.is_some();
    let mut claimed_ts_cookies: Option<crate::device_auth::WebCookieBundle> = None;
    if let Some(peer_cred) = ambient_ts_peer {
        if headers.contains_key(crate::tailscale::TAILSCALE_FUNNEL_HEADER) {
            return Ok(finish_landing_response(
                ApiError::forbidden_reason("Tailscale Funnel requests are not accepted")
                    .into_response(),
                true,
            ));
        }
        if !is_top_level_cross_site_navigation(&headers) {
            if let Err(err) = check_ambient_csrf(
                &method,
                &headers,
                state.config.allow_remote,
                is_trusted,
                true,
            ) {
                return Ok(finish_landing_response(err.into_response(), true));
            }
        }
        if !is_prefetch {
            match crate::tailscale::authenticate_and_claim_tailscale_unix_request(
                &state, peer_cred, &headers,
            )
            .await
            {
                Ok(outcome) => claimed_ts_cookies = outcome.claimed_cookies,
                Err(err) => return Ok(finish_landing_response(err.into_response(), true)),
            }
        }
    }

    if state.device_auth.is_none() && claimed_ts_cookies.is_none() {
        if is_ambient {
            let mut resp = json_no_store(StatusCode::OK, serde_json::json!({ "ok": true }));
            insert_cloud_pair_security_headers(resp.headers_mut(), true);
            return Ok(finish_landing_response(resp, true));
        }
        let mut resp = ApiError::not_found("device auth is disabled").into_response();
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store, private"),
        );
        insert_cloud_pair_security_headers(resp.headers_mut(), is_https);
        return Ok(resp);
    }

    let clean_root = if state.config.base_path.is_empty() {
        "/".to_string()
    } else {
        format!("{}/", state.config.base_path)
    };
    let endpoint = format!("{}/api/auth/pair/web", state.config.base_path);
    let (Ok(root_json), Ok(endpoint_json)) = (
        serde_json::to_string(&clean_root),
        serde_json::to_string(&endpoint),
    ) else {
        return Ok(finish_landing_response(
            ApiError::internal().into_response(),
            is_ambient,
        ));
    };
    let prefetch_attr = if is_prefetch { "1" } else { "0" };

    // First synchronous statement extracts `?pair=` / `#pair=` into a closure-local
    // variable and immediately strips the URL via `history.replaceState`. Zero query
    // bytes from the incoming HTTP request are ever interpolated into this document.
    let inline_script = format!(
        "(function(){{\"use strict\";var sp=new URLSearchParams(location.search);var hp=new URLSearchParams(location.hash.replace(/^#/,\"\"));var code=sp.get(\"pair\")||hp.get(\"pair\")||\"\";if(location.search||location.hash){{history.replaceState(null,\"\",{root_json});}}var st=document.getElementById(\"st\");var btn=document.getElementById(\"go\");if(!code){{st.textContent=\"Ready to pair.\";return;}}function redeem(){{var tok=code;code=\"\";if(!tok){{return;}}btn.hidden=true;st.textContent=\"Completing secure pairing...\";fetch({endpoint_json},{{method:\"POST\",credentials:\"same-origin\",headers:{{\"Content-Type\":\"application/json\"}},body:JSON.stringify({{code:tok,mode:\"cloud_bootstrap\",device_label:(navigator.userAgent||\"Browser\").slice(0,96),platform:\"web\"}})}}).then(function(r){{tok=\"\";if(r.ok){{st.textContent=\"Paired as owner.\";location.replace({root_json});}}else{{st.textContent=\"Pairing rejected (\"+r.status+\").\";}}}}).catch(function(){{tok=\"\";st.textContent=\"Pairing request failed.\";}});}}if(document.body.dataset.prefetch===\"1\"){{st.textContent=\"Confirm to complete pairing.\";btn.hidden=false;btn.addEventListener(\"click\",redeem,{{once:true}});return;}}if(document.prerendering){{document.addEventListener(\"prerenderingchange\",redeem,{{once:true}});return;}}redeem();}})();"
    );
    let script_sha256 = B64_STANDARD.encode(Sha256::digest(inline_script.as_bytes()));
    let csp = format!(
        "default-src 'none'; script-src 'sha256-{script_sha256}'; style-src 'unsafe-inline'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    );
    let html = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"referrer\" content=\"no-referrer\"><title>Impromptu Pairing</title><style>body{{font-family:system-ui,sans-serif;margin:3rem auto;max-width:28rem;padding:0 1rem}}</style></head><body data-prefetch=\"{prefetch_attr}\"><main><h1>Impromptu</h1><p id=\"st\">Preparing secure pairing...</p><button id=\"go\" type=\"button\" hidden>Complete Pairing</button></main><script>{inline_script}</script></body></html>"
    );

    let mut resp = (StatusCode::OK, html).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, private"),
    );
    insert_cloud_pair_security_headers(h, is_https || claimed_ts_cookies.is_some());
    if let Ok(hv) = HeaderValue::from_str(&csp) {
        h.insert(header::CONTENT_SECURITY_POLICY, hv);
    }
    if let Some(ref bundle) = claimed_ts_cookies {
        append_strict_web_cookies(h, bundle, &state.config.base_path);
    }
    Ok(finish_landing_response(resp, is_ambient))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TokenRefreshReq {
    grant_type: String,
    #[serde(default)]
    refresh_token: String,
}

/// `POST /api/auth/pair/start` — owner-only mint of a single-use pairing code.
pub(crate) async fn handle_post_pair_start(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    let store = require_device_store(&state)?;
    let req: PairStartReq = if body.iter().all(|b| b.is_ascii_whitespace()) {
        PairStartReq {
            label: None,
            ttl_secs: None,
            scope: None,
            url: None,
        }
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request(format!("invalid JSON body: {e}")))?
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let base_url = req
        .url
        .or_else(|| state.config.public_url_opt().map(str::to_string))
        .or_else(|| {
            resolve_request_origin_with(&headers, is_trusted)
                .ok()
                .map(|origin| format!("{origin}{}", state.config.base_path))
        });
    let input = PairStartInput {
        principal: auth.identity.principal.as_str().to_string(),
        scope: req.scope.unwrap_or(DeviceScope::Owner),
        label: req.label,
        ttl_secs: req.ttl_secs.unwrap_or(DEFAULT_PAIR_TTL_SECS),
        base_url,
        instance_id: state.auth_backend.instance_id().to_string(),
    };
    match run_blocking(move || Ok(store.start_pairing(input))).await? {
        Ok(out) => Ok(json_no_store(StatusCode::OK, out)),
        Err(e) => Ok(e.into_http_response()),
    }
}

/// `POST /api/auth/pair/exchange` — public single-use pairing code exchange for
/// rotating Bearer `access_token` + `refresh_token`.
pub(crate) async fn handle_post_pair_exchange(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    payload: Result<Json<PairExchangeReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    let store = require_device_store(&state)?;
    let req = payload
        .map(|Json(v)| v)
        .map_err(|_| ApiError::bad_request("invalid pairing request JSON body"))?;
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let is_cloud = {
        let store_check = store.clone();
        let req_code = req.code.clone();
        let req_mode = req.mode;
        run_blocking(move || {
            Ok(match req_mode {
                Some(PairExchangeMode::CloudBootstrap) => true,
                Some(PairExchangeMode::Standard) => false,
                None => store_check.should_route_cloud_bootstrap(&req_code),
            })
        })
        .await?
    };
    if is_cloud && !is_https_request(&headers, is_trusted) {
        return Err(ApiError::tls_required(
            "HTTPS is required for cloud bootstrap pairing",
        ));
    }
    let profile = parse_optional_signup_profile(req.profile.as_ref())?;
    if !profile.is_empty() && state.config.read_only {
        return Err(ApiError::forbidden_reason("store is read-only"));
    }
    let client_ip = client_ip_from_request(
        connect_info.map(|Extension(ci)| ci.0.ip()),
        &headers,
        is_trusted,
        &state.config.trusted_proxies,
    )
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let ts_login = crate::tailscale::extract_trusted_tailscale_login(&headers, is_trusted);
    let instance_id = state.auth_backend.instance_id().to_string();
    let input = PairExchangeInput {
        code: req.code,
        device_label: req.device_label,
        platform: req.platform,
        app_version: req.app_version,
    };
    if is_cloud {
        let state_clone = state.clone();
        return match run_blocking(move || {
            store.exchange_cloud_bootstrap_bearer(
                input,
                client_ip,
                &instance_id,
                ts_login,
                |principal| {
                    record_cloud_bootstrap_owner_with_profile(&state_clone, principal, &profile)
                },
            )
        })
        .await?
        {
            Ok(out) => {
                let mut resp = json_no_store(StatusCode::OK, out);
                insert_cloud_pair_security_headers(resp.headers_mut(), true);
                Ok(resp)
            }
            Err(e) => Ok(e.into_http_response()),
        };
    }
    let state_clone = state.clone();
    match run_blocking(move || {
        let outcome = store.exchange_pairing_checked(
            input,
            client_ip,
            &instance_id,
            ts_login,
            |principal, scopes| {
                check_pairing_principal_and_apply_profile(
                    &state_clone,
                    principal,
                    scopes,
                    &profile,
                )
            },
        );
        finish_checked_device_auth(&state_clone, &store, outcome)
    })
    .await?
    {
        Ok(out) => Ok(json_no_store(StatusCode::OK, out)),
        Err(e) => Ok(e.into_http_response()),
    }
}

fn single_header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut vals = headers.get_all(name).iter();
    let first = vals.next()?;
    if vals.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

fn verify_pair_web_csrf_and_media(
    headers: &HeaderMap,
    allow_remote: bool,
    trusted_proxy: bool,
) -> Result<(), ApiError> {
    for raw in headers.get_all("sec-fetch-site") {
        let Ok(val) = raw.to_str() else {
            return Err(ApiError::forbidden_reason(
                "forbidden cross-site pairing request",
            ));
        };
        if val.trim().eq_ignore_ascii_case("cross-site") {
            return Err(ApiError::forbidden_reason(
                "forbidden cross-site pairing request",
            ));
        }
    }
    let Some(raw_origin) = parse_single_origin(headers).ok().flatten() else {
        return Err(ApiError::forbidden_reason(
            "same-origin Origin header is required for web pairing",
        ));
    };
    let norm_origin = validate_cors_origin(raw_origin)
        .ok()
        .filter(|o| o.starts_with("http://") || o.starts_with("https://"))
        .ok_or_else(|| ApiError::forbidden_reason("forbidden cross-origin request"))?;
    let origin_host = norm_origin
        .parse::<Uri>()
        .ok()
        .and_then(|u| u.authority().and_then(|a| authority_host(a.as_str())))
        .ok_or_else(|| ApiError::forbidden_reason("forbidden cross-origin request"))?;
    let expected_origin = resolve_request_origin_with(headers, trusted_proxy)?;
    if !is_allowed_origin_host(&origin_host, headers, allow_remote, trusted_proxy)
        || norm_origin != expected_origin
    {
        return Err(ApiError::forbidden_reason("forbidden cross-origin request"));
    }
    let is_json = single_header_str(headers, header::CONTENT_TYPE.as_str()).is_some_and(|ct| {
        ct.split(';')
            .next()
            .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
    });
    if !is_json {
        return Err(ApiError::unsupported_media_type(
            "Content-Type must be application/json",
        ));
    }
    Ok(())
}

/// `POST /api/auth/pair/web` — same-origin single-use pairing code exchange.
///
/// For Mode B cloud bootstrap offers (`INV-CLOUD-05`), enforces HTTPS
/// (`400 E_TLS_REQUIRED`), `subtle::ConstantTimeEq` single-use burn, `15-min` TTL,
/// `3/min` per-IP throttling, global `5`-attempt irreversible lockout
/// (`423 E_PAIR_LOCKED_OUT`), and issues `HttpOnly; Secure; SameSite=Strict`
/// `__Host-imp_ui_device` + `__Host-imp_ui_session` cookies (falling back to
/// `imp_ui_{device,session}` with `Path=<base_path>` on non-root mounts).
pub(crate) async fn handle_post_pair_web(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let store = require_device_store(&state)?;
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let is_https = is_https_request(&headers, is_trusted);

    // Reject non-TLS cloud bootstrap attempts with `400 E_TLS_REQUIRED` before
    // burning or touching the offer (while preserving exact CSRF/media-type
    // responses for local loopback standard pairing).
    if !is_https {
        let is_json_ct = single_header_str(&headers, header::CONTENT_TYPE.as_str()).is_some_and(
            |ct| {
                ct.split(';')
                    .next()
                    .is_some_and(|m| m.trim().eq_ignore_ascii_case("application/json"))
            },
        );
        if is_json_ct {
            if let Ok(peek) = serde_json::from_slice::<PairExchangeReq>(&body) {
                let store_check = store.clone();
                let is_cloud =
                    run_blocking(move || Ok(targets_cloud_bootstrap(&store_check, &peek))).await?;
                if is_cloud {
                    return Err(ApiError::tls_required(
                        "HTTPS is required for cloud bootstrap pairing",
                    ));
                }
            }
        }
    }

    verify_pair_web_csrf_and_media(&headers, state.config.allow_remote, is_trusted)?;
    let req: PairExchangeReq = serde_json::from_slice(&body)
        .map_err(|_| ApiError::bad_request("invalid pairing request JSON body"))?;
    let is_cloud = {
        let store_check = store.clone();
        let req_code = req.code.clone();
        let req_mode = req.mode;
        run_blocking(move || {
            Ok(match req_mode {
                Some(PairExchangeMode::CloudBootstrap) => true,
                Some(PairExchangeMode::Standard) => false,
                None => store_check.should_route_cloud_bootstrap(&req_code),
            })
        })
        .await?
    };

    if is_cloud && !is_https {
        return Err(ApiError::tls_required(
            "HTTPS is required for cloud bootstrap pairing",
        ));
    }
    let profile = parse_optional_signup_profile(req.profile.as_ref())?;
    if !profile.is_empty() && state.config.read_only {
        return Err(ApiError::forbidden_reason("store is read-only"));
    }

    let peer_ip = connect_info.map(|Extension(ci)| ci.0.ip());
    let client_ip = client_ip_from_request(
        peer_ip,
        &headers,
        is_trusted,
        &state.config.trusted_proxies,
    )
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let tailscale_login = crate::tailscale::extract_trusted_tailscale_login(&headers, is_trusted);
    let input = PairExchangeInput {
        code: req.code,
        device_label: req.device_label,
        platform: req.platform.or_else(|| Some("web".into())),
        app_version: req.app_version,
    };

    if is_cloud {
        let state_clone = state.clone();
        let bundle = match run_blocking(move || {
            store.exchange_cloud_bootstrap_web(
                input,
                client_ip,
                tailscale_login,
                |principal| {
                    record_cloud_bootstrap_owner_with_profile(&state_clone, principal, &profile)
                },
            )
        })
        .await?
        {
            Ok(b) => b,
            Err(e) => {
                let mut resp = e.into_http_response();
                insert_cloud_pair_security_headers(resp.headers_mut(), true);
                return Ok(resp);
            }
        };
        let mut resp = json_no_store(
            StatusCode::OK,
            serde_json::json!({
                "ok": true,
                "mode": "cloud_bootstrap",
                "device_id": bundle.device_id,
                "principal": bundle.principal,
                "scopes": bundle.scopes,
                "expires_in": bundle.session_expires_in,
                "device_expires_in": bundle.device_expires_in,
                "expires_at_ms": bundle.session_expires_at_ms,
            }),
        );
        insert_cloud_pair_security_headers(resp.headers_mut(), true);
        append_strict_web_cookies(resp.headers_mut(), &bundle, &state.config.base_path);
        return Ok(resp);
    }

    let state_clone = state.clone();
    let out = match run_blocking(move || {
        let outcome = store.exchange_web_pairing_checked(
            input,
            client_ip,
            tailscale_login,
            |principal, scopes| {
                check_pairing_principal_and_apply_profile(
                    &state_clone,
                    principal,
                    scopes,
                    &profile,
                )
            },
        );
        finish_checked_device_auth(&state_clone, &store, outcome)
    })
    .await?
    {
        Ok(o) => o,
        Err(e) => return Ok(e.into_http_response()),
    };
    let secure = should_set_device_cookie_secure(&headers, is_trusted, peer_ip);
    let cookie = device_cookie_header(
        &out.session_token,
        out.expires_in,
        secure,
        false,
        &state.config.base_path,
    );
    let mut resp = json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "device_id": out.device_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
        }),
    );
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, hv);
    }
    if has_named_cookie(&headers, SESSION_COOKIE_NAME) {
        let sess_sec = should_set_session_cookie_secure(&headers, is_trusted);
        let clear = session_cookie_header("", 0, sess_sec, true, &state.config.base_path);
        if let Ok(hv) = HeaderValue::from_str(&clear) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
    }
    if state.config.base_path.is_empty() {
        if has_named_cookie(&headers, HOST_SESSION_COOKIE_NAME) {
            let clear = strict_session_cookie_header("", 0, true, "");
            if let Ok(hv) = HeaderValue::from_str(&clear) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
        }
        if has_named_cookie(&headers, HOST_DEVICE_COOKIE_NAME) {
            let clear = strict_device_cookie_header("", 0, true, "");
            if let Ok(hv) = HeaderValue::from_str(&clear) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
        }
    }
    Ok(resp)
}

enum DevicePrincipalStatus {
    Active,
    ActiveNonSsoOnly,
    Revoked,
}

enum RefreshPrincipalReject {
    Revoked(String),
    RevokedDevice(String),
    Error(ApiError),
}

fn evaluate_device_principal_status(
    backend: &dyn StoreBackend,
    raw_principal: &str,
) -> Result<DevicePrincipalStatus, ApiError> {
    let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
    let canon = require_principal_or_rostered_default(
        backend,
        has_members,
        "device principal",
        raw_principal,
    )?;
    let principal = Principal::parse(&canon)
        .map_err(|_| ApiError::forbidden_reason(PRINCIPAL_NOT_PERMITTED_REASON))?;
    let lookup_human = match &principal {
        Principal::Human(h) => Some(h.clone()),
        Principal::Agent(a) => owned_agent_namespace_owner(a),
    };
    let member_status = match lookup_human.as_deref() {
        Some(human) if has_members => {
            match lookup_store_member_row(backend, human).map_err(|_| ApiError::internal())? {
                Some((role, status)) => {
                    parse_member_role(&role).ok_or_else(ApiError::internal)?;
                    if parse_member_status(&status).ok_or_else(ApiError::internal)? == "active" {
                        DevicePrincipalStatus::Active
                    } else {
                        DevicePrincipalStatus::Revoked
                    }
                }
                None => DevicePrincipalStatus::Revoked,
            }
        }
        _ => DevicePrincipalStatus::ActiveNonSsoOnly,
    };
    if principal_node_revoked_reason(backend, &principal)?.is_some() {
        return Ok(DevicePrincipalStatus::Revoked);
    }
    Ok(member_status)
}

fn check_pairing_principal_and_apply_profile(
    state: &AppState,
    principal: &str,
    scopes: &[DeviceScope],
    profile: &BTreeMap<String, String>,
) -> Result<(), RefreshPrincipalReject> {
    let backend = state.store.backend().as_ref();
    check_device_refresh_subject(backend, "", principal, false)?;
    if profile.is_empty() {
        return Ok(());
    }
    let apply = || -> Result<(), ApiError> {
        if !scopes.iter().any(|s| *s != DeviceScope::ReadOnly) {
            return Err(ApiError::forbidden_reason(
                "read-only pairing code cannot update a user profile",
            ));
        }
        let has_members = store_members_is_populated(backend).map_err(|_| ApiError::internal())?;
        let canon = require_principal_or_rostered_default(
            backend,
            has_members,
            "device principal",
            principal,
        )?;
        let parsed = Principal::parse(&canon)
            .map_err(|_| ApiError::forbidden_reason(PRINCIPAL_NOT_PERMITTED_REASON))?;
        let Principal::Human(ref human) = parsed else {
            return Err(ApiError::forbidden_reason(
                "only a human principal can set a user profile",
            ));
        };
        if has_members {
            if let Some((role, _)) =
                lookup_store_member_row(backend, human).map_err(|_| ApiError::internal())?
            {
                if parse_member_role(&role).ok_or_else(ApiError::internal)? == "guest" {
                    return Err(ApiError::forbidden_reason(
                        "guest callers cannot modify user profiles",
                    ));
                }
            }
        }
        apply_self_human_profile(state, &parsed, profile)
    };
    apply().map_err(RefreshPrincipalReject::Error)
}

fn check_device_refresh_subject(
    backend: &dyn StoreBackend,
    device_id: &str,
    principal: &str,
    is_external_sso: bool,
) -> Result<(), RefreshPrincipalReject> {
    match evaluate_device_principal_status(backend, principal) {
        Ok(DevicePrincipalStatus::Active) => Ok(()),
        Ok(DevicePrincipalStatus::ActiveNonSsoOnly) if is_external_sso => {
            Err(RefreshPrincipalReject::RevokedDevice(device_id.to_string()))
        }
        Ok(DevicePrincipalStatus::ActiveNonSsoOnly) => Ok(()),
        Ok(DevicePrincipalStatus::Revoked) => {
            Err(RefreshPrincipalReject::Revoked(principal.to_string()))
        }
        Err(err) => Err(RefreshPrincipalReject::Error(err)),
    }
}

fn finish_checked_device_auth<T>(
    state: &AppState,
    store: &DeviceAuthStore,
    outcome: Result<T, RefreshPrincipalReject>,
) -> Result<T, ApiError> {
    match outcome {
        Ok(res) => Ok(res),
        Err(RefreshPrincipalReject::Error(err)) => Err(err),
        Err(RefreshPrincipalReject::Revoked(principal)) => {
            let revoke_res = store
                .revoke_devices_for_principal(&principal)
                .map_err(|_| ApiError::internal());
            if let Some(ref oidc) = state.oidc {
                oidc.revoke_for_principal(&principal);
            }
            crate::push::prune_push_on_member_revoked(state, &principal);
            revoke_res?;
            Err(ApiError::forbidden_reason("member_revoked"))
        }
        Err(RefreshPrincipalReject::RevokedDevice(device_id)) => {
            let revoke_res = store
                .revoke_device(&device_id)
                .map_err(|_| ApiError::internal());
            crate::push::prune_push_on_device_revoked(state, &device_id);
            revoke_res?;
            Err(ApiError::forbidden_reason("member_revoked"))
        }
    }
}

/// `POST /api/auth/token` — rotates a paired device's `refresh_token` (or a
/// `store_uid`-pinned `impr1.` scoped refresh token) for a fresh
/// `(access_token, refresh_token)` pair.
pub(crate) async fn handle_post_token(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    payload: Result<Json<TokenRefreshReq>, JsonRejection>,
) -> Result<Response, ApiError> {
    let req = extract_json(payload)?;
    if req.grant_type != "refresh_token" {
        return Err(ApiError::bad_request("unsupported grant_type"));
    }

    let refresh_tok = req.refresh_token;
    if refresh_tok.trim().starts_with(SCOPED_REFRESH_PREFIX) {
        let scoped = state.scoped_tokens.clone();
        let store_clone = state.store.clone();
        let out = run_blocking(move || {
            let live_uid = resolve_checked_store_uid(&store_clone, &headers, None)?;
            scoped.refresh_member_tokens(
                store_clone.backend().as_ref(),
                &live_uid,
                &refresh_tok,
                None,
                None,
            )
        })
        .await?;
        return Ok(json_no_store(StatusCode::OK, out));
    }

    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let client_ip = client_ip_from_request(
        connect_info.map(|Extension(ci)| ci.0.ip()),
        &headers,
        is_trusted,
        &state.config.trusted_proxies,
    )
    .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let instance_id = state.auth_backend.instance_id().to_string();
    let state_clone = state.clone();
    match run_blocking(move || {
        resolve_checked_store_uid(&state_clone.store, &headers, None)?;
        let store = require_device_store(&state_clone)?;
        let backend = state_clone.store.backend().as_ref();
        let outcome = store.refresh_token_checked(
            &refresh_tok,
            client_ip,
            &instance_id,
            |device_id, principal, is_external_sso| {
                check_device_refresh_subject(backend, device_id, principal, is_external_sso)
            },
        );
        finish_checked_device_auth(&state_clone, &store, outcome)
    })
    .await?
    {
        Ok(out) => Ok(json_no_store(StatusCode::OK, out)),
        Err(e) => Ok(e.into_http_response()),
    }
}

/// `POST /api/auth/session` — exchanges a paired device Bearer access token for
/// a 15-minute `HttpOnly; SameSite=Lax` (`; Secure` on HTTPS/non-local)
/// `imp_ui_session` cookie.
pub(crate) async fn handle_post_session(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let store = require_device_store(&state)?;
    if auth.identity.transport != AuthTransport::Bearer {
        return Err(ApiError::forbidden_reason(
            "POST /api/auth/session requires a device Bearer access token",
        ));
    }
    let Some(device_id) = auth
        .identity
        .device_id
        .clone()
        .filter(|_| auth.identity.from_device_auth)
    else {
        return Err(ApiError::forbidden_reason(
            "POST /api/auth/session requires a paired device Bearer token",
        ));
    };
    let out = match run_blocking(move || Ok(store.create_session(&device_id))).await? {
        Ok(o) => o,
        Err(e) => return Ok(e.into_http_response()),
    };
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    let secure = should_set_session_cookie_secure(&headers, is_trusted);
    let cookie = session_cookie_header(
        &out.session_token,
        out.expires_in,
        secure,
        false,
        &state.config.base_path,
    );
    let mut resp = json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "device_id": out.device_id,
            "principal": out.principal,
            "scopes": out.scopes,
            "expires_in": out.expires_in,
            "expires_at_ms": out.expires_at_ms,
        }),
    );
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

/// `GET /api/auth/devices` — owner-only listing of paired devices (secret-free).
pub(crate) async fn handle_get_devices(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    let store = require_device_store(&state)?;
    let current_id = auth.identity.device_id.clone();
    let devices =
        match run_blocking(move || Ok(store.list_devices(current_id.as_deref()))).await? {
            Ok(list) => list,
            Err(e) => return Ok(e.into_http_response()),
        };
    Ok(json_no_store(
        StatusCode::OK,
        serde_json::json!({ "ok": true, "devices": devices }),
    ))
}

/// `DELETE /api/auth/devices/{device_id}` — owner-only immediate device
/// revocation (invalidates Bearer access tokens, refresh tokens, and cookies).
pub(crate) async fn handle_delete_device(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
    AxumPath(device_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    auth.require_owner()?;
    let store = require_device_store(&state)?;
    let is_self_cookie = auth.identity.transport == AuthTransport::Cookie
        && auth.identity.device_id.as_deref() == Some(device_id.as_str());
    let target = device_id.clone();
    let outcome = match run_blocking(move || Ok(store.revoke_device(&target))).await? {
        Ok(o) => o,
        Err(e) => return Ok(e.into_http_response()),
    };
    crate::push::prune_push_on_device_revoked(&state, &device_id);
    let mut resp = json_no_store(
        StatusCode::OK,
        serde_json::json!({
            "ok": true,
            "device_id": device_id,
            "revoked": true,
            "already_revoked": outcome.already_revoked,
        }),
    );
    if is_self_cookie {
        let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
        let peer_ip = connect_info.map(|Extension(ci)| ci.0.ip());
        let sess_sec = should_set_session_cookie_secure(&headers, is_trusted);
        let dev_sec = should_set_device_cookie_secure(&headers, is_trusted, peer_ip);
        for clear in [
            session_cookie_header("", 0, sess_sec, true, &state.config.base_path),
            device_cookie_header("", 0, dev_sec, true, &state.config.base_path),
        ] {
            if let Ok(hv) = HeaderValue::from_str(&clear) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
        }
        if state.config.base_path.is_empty() {
            if has_named_cookie(&headers, HOST_SESSION_COOKIE_NAME) {
                let clear = strict_session_cookie_header("", 0, true, "");
                if let Ok(hv) = HeaderValue::from_str(&clear) {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
            }
            if has_named_cookie(&headers, HOST_DEVICE_COOKIE_NAME) {
                let clear = strict_device_cookie_header("", 0, true, "");
                if let Ok(hv) = HeaderValue::from_str(&clear) {
                    resp.headers_mut().append(header::SET_COOKIE, hv);
                }
            }
        }
    }
    Ok(resp)
}

/// `POST /api/auth/logout` — revokes any presented `imp_ui_session` /
/// `imp_ui_device` cookies (after strict CSRF validation when cookies are
/// sent) plus any presented OIDC session cookie or single opaque OIDC Bearer
/// token, and clears auth cookies (`Max-Age=0`).
pub(crate) async fn handle_post_auth_logout(
    State(state): State<AppState>,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    trusted_proxy: Option<Extension<TrustedProxy>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let is_trusted = trusted_proxy.is_some_and(|Extension(tp)| tp.0);
    if has_any_cookie(&headers) {
        check_cookie_csrf(
            &Method::POST,
            &headers,
            state.config.allow_remote,
            is_trusted,
        )?;
    }

    let mut session_tokens = Vec::new();
    let mut device_tokens = Vec::new();
    let mut had_session_cookie = false;
    let mut had_device_cookie = false;
    let mut had_host_session_cookie = false;
    let mut had_host_device_cookie = false;
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for part in raw.split(';') {
            if let Some((k, v)) = part.trim().split_once('=') {
                let tok = v.trim();
                match k.trim() {
                    SESSION_COOKIE_NAME => {
                        had_session_cookie = true;
                        if is_valid_opaque_token(tok) {
                            session_tokens.push(tok.to_string());
                        }
                    }
                    HOST_SESSION_COOKIE_NAME => {
                        had_host_session_cookie = true;
                        if is_valid_opaque_token(tok) {
                            session_tokens.push(tok.to_string());
                        }
                    }
                    DEVICE_COOKIE_NAME => {
                        had_device_cookie = true;
                        if is_valid_opaque_token(tok) {
                            device_tokens.push(tok.to_string());
                        }
                    }
                    HOST_DEVICE_COOKIE_NAME => {
                        had_host_device_cookie = true;
                        if is_valid_opaque_token(tok) {
                            device_tokens.push(tok.to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(ref oidc) = state.oidc {
        for tok in &session_tokens {
            oidc.revoke_session_cookie(tok);
        }
        // Ignore malformed, duplicate, or non-opaque Authorization headers so cookie logout runs.
        if let Ok(Some(bearer)) = extract_bearer_token(&headers) {
            if is_valid_opaque_token(bearer.as_str()) {
                oidc.revoke_bearer_token(bearer.as_str());
            }
        }
    }

    if let Some(store) = state
        .device_auth
        .as_ref()
        .filter(|_| !session_tokens.is_empty() || !device_tokens.is_empty())
    {
        let store = store.clone();
        let had_dev = !device_tokens.is_empty();
        run_blocking(move || {
            for tok in session_tokens {
                if store.revoke_session_token(&tok).is_err() {
                    return Err(ApiError::internal());
                }
            }
            for tok in device_tokens {
                if store.revoke_web_device_token(&tok).is_err() {
                    return Err(ApiError::internal());
                }
            }
            Ok(())
        })
        .await?;
        if had_dev {
            crate::push::prune_push_inactive_devices(&state);
        }
    }

    let mut resp = json_no_store(StatusCode::OK, serde_json::json!({ "ok": true }));
    if state.device_auth.is_some() || had_session_cookie {
        let secure = should_set_session_cookie_secure(&headers, is_trusted);
        let clear_sess = session_cookie_header("", 0, secure, true, &state.config.base_path);
        if let Ok(hv) = HeaderValue::from_str(&clear_sess) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
    }
    if state.device_auth.is_some() || had_device_cookie {
        let peer_ip = connect_info.map(|Extension(ci)| ci.0.ip());
        let secure = should_set_device_cookie_secure(&headers, is_trusted, peer_ip);
        let clear_dev = device_cookie_header("", 0, secure, true, &state.config.base_path);
        if let Ok(hv) = HeaderValue::from_str(&clear_dev) {
            resp.headers_mut().append(header::SET_COOKIE, hv);
        }
    }
    if state.config.base_path.is_empty() {
        if had_host_session_cookie {
            let clear = strict_session_cookie_header("", 0, true, "");
            if let Ok(hv) = HeaderValue::from_str(&clear) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
        }
        if had_host_device_cookie {
            let clear = strict_device_cookie_header("", 0, true, "");
            if let Ok(hv) = HeaderValue::from_str(&clear) {
                resp.headers_mut().append(header::SET_COOKIE, hv);
            }
        }
    }
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use impromptu_store::MemoryBackend;

    #[test]
    fn evaluate_device_principal_status_rejects_unparseable_principal_with_403_at_s0() {
        for create_empty_table in [false, true] {
            let be = MemoryBackend::new();
            if create_empty_table {
                be.ensure_table_spec(&impromptu_core::state::canonical_store_members_table_spec())
                    .unwrap();
            }
            // "store" passes validate_caller_principal / require_principal_or_rostered_default
            // yet fails Principal::parse; must return 403 (not 500 or Active) at S = 0.
            assert!(Principal::parse("store").is_err());
            for bad in ["store", "human:owner", "human:OWNER", "human", ""] {
                let err = evaluate_device_principal_status(&be, bad)
                    .err().unwrap_or_else(|| panic!("empty={create_empty_table} bad={bad:?}"));
                assert_eq!(
                    err.status,
                    StatusCode::FORBIDDEN,
                    "empty={create_empty_table} bad={bad:?}: {err:?}"
                );
                assert_eq!(err.message, PRINCIPAL_NOT_PERMITTED_REASON);
            }
            // External SSO refresh at S = 0 is revoked (never Active).
            assert!(matches!(
                check_device_refresh_subject(&be, "dev-1", "human:alice", true),
                Err(RefreshPrincipalReject::RevokedDevice(ref d)) if d == "dev-1"
            ));
        }
    }
}
