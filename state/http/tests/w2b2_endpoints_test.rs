//! Integration tests for `store_http` W2b-2 endpoints:
//! 1. `POST /api/v1/auth/exchange` (capability token mint/verify + Store ACL gates)
//! 2. `/api/v1/traces` & `/api/v1/traces/stream` (bounded ring, TTL, ACL isolation)
//! 3. `/api/v1/relay/*` (tab registration, SSE ui_drive_req, reply nonce, tainted TurnToken)
//! 4. `/api/push/*` + VAPID `0600` persistence + SSRF rejection + bounded `GET /api/push/delta`

use axum::http::header;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use impromptu_store::{
    epoch_now_ms, CommitOp, MemoryBackend, ReadAuthContext, ReadAuthorizer, StoreBackend,
    StoreEvent, StoreRead, StoreReadFn, StoreReadResult,
};
use impromptu_store_http::{
    mint_capability_token, validate_relay_url, validate_vapid_subject, validate_webpush_endpoint,
    verify_capability_token, AuthScope, CapabilityTokenClaims, DeviceAuthStore,
    DigestTokenAuthBackend, ExchangeTokenResponse, HelloResponse, Principal, PushConfig,
    RelayCapabilityManifest, RelayDoorClass, ServiceAudience, StoreHttpServer, TokenGrant,
    TraceConfig, VapidKeyPair, MAX_PUSH_DELTA_BYTES, PUSH_DB_FILENAME, TURN_TOKEN_HEADER,
    VAPID_KEY_FILENAME,
};
use p256::elliptic_curve::sec1::ToEncodedPoint as _;
use p256::SecretKey;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> impromptu_store_http::StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

fn setup_auth(
    dir: &TempDir,
) -> (
    Arc<DigestTokenAuthBackend>,
    DeviceAuthStore,
) {
    let dev = DeviceAuthStore::open(dir.path()).expect("open device_auth");
    let op = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
    op.insert(
        "owner-tok",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    op.insert(
        "peer-tok",
        TokenGrant::bearer(Principal::parse("human:peer").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    op.insert(
        "agent-tok",
        TokenGrant::bearer(Principal::parse("agent:w1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    (op, dev)
}

fn gen_p256_pubkey_b64url() -> String {
    let mut scalar = [0u8; 32];
    scalar[31] = 7;
    let sk = SecretKey::from_slice(&scalar).expect("valid p256 scalar");
    let pt = sk.public_key().to_encoded_point(false);
    URL_SAFE_NO_PAD.encode(pt.as_bytes())
}

struct TagDenyAuthorizer {
    denied_targets: Mutex<HashSet<String>>,
}

impl TagDenyAuthorizer {
    fn new() -> Self {
        Self {
            denied_targets: Mutex::new(HashSet::new()),
        }
    }

    fn deny_target(&self, id: &str) {
        self.denied_targets.lock().unwrap().insert(id.to_string());
    }
}

impl ReadAuthorizer for TagDenyAuthorizer {
    fn name(&self) -> &str {
        "tag_deny_authorizer"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &impromptu_store::Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if ctx.principal == "human:owner" {
            return Ok(true);
        }
        Ok(!self.denied_targets.lock().unwrap().contains(&node.id))
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if ctx.principal == "human:owner" {
            return Ok(true);
        }
        Ok(!self.denied_targets.lock().unwrap().contains(&event.target))
    }
}

async fn read_sse_until(resp: &mut reqwest::Response, needle: &str, timeout: Duration) -> String {
    let mut buf = String::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline && !buf.contains(needle) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(250), resp.chunk()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    buf
}

#[tokio::test]
async fn auth_exchange_mints_verifies_and_enforces_store_acl() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let authz = Arc::new(TagDenyAuthorizer::new());
    authz.deny_target("service:secret");
    let secret = [0x42u8; 32];

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .read_authorizer(authz)
        .exchange_secret(secret)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Service descriptor node restricting allowed_scopes & allowed_roles.
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("service:relay".into()),
                    tags: vec!["service".into()],
                    owner: "store".into(),
                    body: json!({
                        "allowed_scopes": ["push.write", "push.read"],
                        "allowed_roles": ["owner", "peer"],
                    }),
                },
                CommitOp::PutNode {
                    id: Some("service:disabled".into()),
                    tags: vec!["service".into()],
                    owner: "store".into(),
                    body: json!({ "disabled": true }),
                },
                CommitOp::PutNode {
                    id: Some("human:peer".into()),
                    tags: vec!["principal".into(), "role:revoked".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();

    // 1. Happy path mint + verify.
    let resp = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "audience": "service:relay",
            "scopes": ["push.write"],
            "ttl_secs": 45
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let exchanged: ExchangeTokenResponse = resp.json().await.unwrap();
    assert_eq!(exchanged.audience, "service:relay");
    assert_eq!(exchanged.scopes, vec!["push.write".to_string()]);

    let now_secs = epoch_now_ms() / 1000;
    let claims =
        verify_capability_token(&secret, &exchanged.token, "service:relay", None, now_secs).unwrap();
    assert_eq!(claims.sub, "human:owner");
    assert_eq!(claims.aud, "service:relay");
    assert!(
        verify_capability_token(&secret, &exchanged.token, "service:other", None, now_secs)
            .is_err()
    );
    assert!(verify_capability_token(
        &[0x99u8; 32],
        &exchanged.token,
        "service:relay",
        None,
        now_secs
    )
    .is_err());

    // Direct mint_capability_token with past exp must fail verification.
    let expired = mint_capability_token(
        &secret,
        &CapabilityTokenClaims {
            v: 1,
            typ: "imp_cap_v1".into(),
            iss: claims.iss.clone(),
            store_uid: claims.store_uid.clone(),
            sub: "human:owner".into(),
            aud: "service:relay".into(),
            scopes: vec!["push.write".into()],
            iat: 100,
            exp: 101,
            jti: "expired".into(),
        },
    )
    .unwrap();
    assert!(verify_capability_token(&secret, &expired, "service:relay", None, now_secs).is_err());

    // 2. Scope outside service allowed_scopes -> 403.
    let bad_scope = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "audience": "service:relay",
            "scopes": ["admin.all"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_scope.status(), StatusCode::FORBIDDEN);

    // 3. Disabled service -> 403.
    let disabled = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "audience": "service:disabled",
            "scopes": ["read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), StatusCode::FORBIDDEN);

    // 4. Revoked principal tag -> 403.
    let revoked_caller = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("peer-tok")
        .json(&json!({
            "audience": "service:relay",
            "scopes": ["push.read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_caller.status(), StatusCode::FORBIDDEN);

    // 5. ReadAuthorizer denied target for non-owner -> 403.
    let denied_aud = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("agent-tok")
        .json(&json!({
            "audience": "service:secret",
            "scopes": ["read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_aud.status(), StatusCode::FORBIDDEN);

    // 6. Invalid audience / ttl -> 400.
    assert!(ServiceAudience::parse("not-service").is_err());
    let bad_aud = http
        .post(format!("{base}/api/v1/auth/exchange"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "audience": "bad_audience",
            "scopes": ["read"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_aud.status(), StatusCode::BAD_REQUEST);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn traces_ring_acl_isolation_eviction_and_sse_stream() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let authz = Arc::new(TagDenyAuthorizer::new());
    authz.deny_target("secret-scope");

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .read_authorizer(authz)
        .trace_config(TraceConfig {
            max_entries: 3,
            max_bytes: 64 * 1024,
            ttl_ms: 60_000,
        })
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("public-scope".into()),
                    tags: vec!["channel".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("secret-scope".into()),
                    tags: vec!["channel".into()],
                    owner: "store".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let StoreReadResult::SyncMeta(meta_before) = backend.read(StoreRead::SyncMeta).unwrap() else {
        panic!("expected SyncMeta");
    };
    let seq_before = meta_before.head_seq;

    // Open SSE stream for peer before posting traces.
    let mut stream_resp = http
        .get(format!("{base}/api/v1/traces/stream?since=0"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::OK);

    // Append 3 traces: 1 public, 1 owner_only, 1 denied scope.
    let post_resp = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "entries": [
                {
                    "agent_id": "w1",
                    "kind": "tool.call",
                    "scope_node_id": "public-scope",
                    "payload": { "ok": true, "summary": "visible\u{0007}summary" }
                },
                {
                    "agent_id": "w1",
                    "kind": "secret.step",
                    "owner_only": true,
                    "payload": { "summary": "owner secret" }
                },
                {
                    "agent_id": "w1",
                    "kind": "channel.msg",
                    "scope_node_id": "secret-scope",
                    "payload": { "summary": "denied scope" }
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(post_resp.status(), StatusCode::CREATED);
    // Ephemeral traces must NOT advance Store.head_seq.
    let StoreReadResult::SyncMeta(meta_after) = backend.read(StoreRead::SyncMeta).unwrap() else {
        panic!("expected SyncMeta");
    };
    assert_eq!(meta_after.head_seq, seq_before);

    // Owner sees all 3; peer sees only the 1 public trace (sanitized control char stripped).
    let owner_get: Value = http
        .get(format!("{base}/api/v1/traces?since=0"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(owner_get["entries"].as_array().unwrap().len(), 3);

    let peer_get: Value = http
        .get(format!("{base}/api/v1/traces?since=0"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let peer_entries = peer_get["entries"].as_array().unwrap();
    assert_eq!(peer_entries.len(), 1);
    assert_eq!(peer_entries[0]["kind"], "tool.call");
    assert_eq!(peer_entries[0]["payload"]["summary"], "visiblesummary");

    // Peer's SSE stream receives only the visible trace (never owner_only or secret-scope).
    let collected = read_sse_until(&mut stream_resp, "event: trace", Duration::from_secs(2)).await;
    assert!(collected.contains("event: trace"), "sse got: {collected}");
    assert!(collected.contains("tool.call"));
    assert!(!collected.contains("owner secret"));
    assert!(!collected.contains("denied scope"));

    // Capacity=3 eviction: posting 2 more traces evicts seq 1..=2, triggering resync_required on since=0.
    let _ = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "entries": [
                { "agent_id": "w1", "kind": "step.4", "payload": { "summary": "four" } },
                { "agent_id": "w1", "kind": "step.5", "payload": { "summary": "five" } }
            ]
        }))
        .send()
        .await
        .unwrap();
    let resync_get: Value = http
        .get(format!("{base}/api/v1/traces?since=0"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resync_get["resync_required"], true);
    assert_eq!(resync_get["oldest_seq"], 2);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_end_to_end_and_tainted_turn_token_clamping() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // 1. Register UI tab as owner & open relay SSE stream.
    let reg: Value = http
        .post(format!("{base}/api/v1/relay/clients"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "tab_id": "tab-alpha",
            "visible": true,
            "view": "/inbox",
            "title": "Main Window"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reg["ok"], true);

    // Peer cannot see or delete owner's tab.
    let peer_tabs: Value = http
        .get(format!("{base}/api/v1/relay/clients"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(peer_tabs["tabs"].as_array().unwrap().len(), 0);
    let peer_del = http
        .delete(format!("{base}/api/v1/relay/clients/tab-alpha"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(peer_del.status(), StatusCode::FORBIDDEN);

    // 2. Mint a tainted TurnToken for agent:w1 delegating to human:owner with write capabilities.
    let turn_resp: Value = http
        .post(format!("{base}/api/v1/relay/turn-tokens"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "turn_id": "turn-1",
            "allowed_caller": "agent:w1",
            "actor_label": "Agent W1",
            "tainted": true,
            "ttl_secs": 30,
            "manifest": {
                "capabilities": ["state.read", "call", "tools"],
                "reads": ["*"],
                "writes": ["*"],
                "tainted": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let turn_token = turn_resp["token"].as_str().unwrap().to_string();

    // Wrong caller using owner's turn_token is rejected with 403.
    let wrong_caller = http
        .post(format!("{base}/api/v1/relay/state"))
        .bearer_auth("peer-tok")
        .header(TURN_TOKEN_HEADER, &turn_token)
        .json(&json!({ "tab_id": "tab-alpha" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_caller.status(), StatusCode::FORBIDDEN);

    // 3. Connect SSE for tab-alpha, drive state via agent-tok + turn_token, and verify clamped manifest + proto-key strip.
    let mut sse_resp = http
        .get(format!("{base}/api/v1/relay/events?tab_id=tab-alpha"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    let http_drive = http.clone();
    let base_drive = base.clone();
    let tt_drive = turn_token.clone();
    let drive_task = tokio::spawn(async move {
        http_drive
            .post(format!("{base_drive}/api/v1/relay/state"))
            .bearer_auth("agent-tok")
            .header(TURN_TOKEN_HEADER, &tt_drive)
            .json(&json!({
                "tab_id": "tab-alpha",
                "filters": {
                    "route": "/inbox",
                    "__proto__": { "polluted": true }
                },
                "timeout_ms": 5000
            }))
            .send()
            .await
            .unwrap()
    });

    // Read SSE until ui_drive_req arrives.
    let sse_buf = read_sse_until(&mut sse_resp, "event: ui_drive_req", Duration::from_secs(3)).await;
    let data_line = sse_buf
        .lines()
        .find(|l| l.starts_with("data:") && l.contains("req_id"))
        .expect("expected ui_drive_req frame");
    let frame: Value = serde_json::from_str(data_line.trim_start_matches("data:").trim()).unwrap();
    assert_eq!(frame["tainted"], true);
    assert_eq!(frame["manifest"]["tainted"], true);
    assert!(frame["manifest"].get("writes").is_none());
    assert_eq!(frame["manifest"]["capabilities"], json!(["state.read"]));
    assert!(frame.get("__proto__").is_none());

    // Wrong reply_nonce must be rejected with 403.
    let bad_reply = http
        .post(format!("{base}/api/v1/relay/reply"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "req_id": frame["req_id"],
            "tab_id": "tab-alpha",
            "reply_nonce": "0000",
            "ok": true,
            "result": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_reply.status(), StatusCode::FORBIDDEN);

    // Valid reply completes the agent's relay call.
    let good_reply = http
        .post(format!("{base}/api/v1/relay/reply"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "req_id": frame["req_id"],
            "tab_id": "tab-alpha",
            "reply_nonce": frame["reply_nonce"],
            "ok": true,
            "result": { "route": "/inbox", "epoch": 3 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(good_reply.status(), StatusCode::OK);

    let drive_resp = drive_task.await.unwrap();
    assert_eq!(drive_resp.status(), StatusCode::OK);
    let drive_json: Value = drive_resp.json().await.unwrap();
    assert_eq!(drive_json["state"]["epoch"], 3);
    assert_eq!(drive_json["surface_tainted"], true);

    // Tainted turn_token must reject write/call drive requests with 403 Forbidden.
    let tainted_call = http
        .post(format!("{base}/api/v1/relay/call"))
        .bearer_auth("agent-tok")
        .header(TURN_TOKEN_HEADER, &turn_token)
        .json(&json!({
            "tab_id": "tab-alpha",
            "tool": "ui.click",
            "args": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(tainted_call.status(), StatusCode::FORBIDDEN);

    // Pure manifest sanity check.
    let m = RelayCapabilityManifest {
        capabilities: vec!["state.read".into()],
        reads: Some(vec!["*".into()]),
        writes: Some(vec![]),
        tainted: Some(true),
    };
    let _ = (m, RelayDoorClass::OneWay);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn relay_tools_and_request_endpoints_roundtrip_and_fail_closed() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let reg = http
        .post(format!("{base}/api/v1/relay/clients"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "tab_id": "tab-beta",
            "visible": true,
            "view": "/tasks",
            "title": "Tasks Window"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::OK);

    let turn_resp: Value = http
        .post(format!("{base}/api/v1/relay/turn-tokens"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "turn_id": "turn-tools",
            "allowed_caller": "agent:w1",
            "actor_label": "Agent W1",
            "tainted": true,
            "ttl_secs": 30,
            "manifest": {
                "capabilities": ["state.read", "tools", "call"],
                "reads": ["*"],
                "writes": ["*"],
                "tainted": false
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let turn_token = turn_resp["token"].as_str().unwrap().to_string();

    // Unauthenticated callers fail closed with 401 on both endpoints.
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/tools"))
            .json(&json!({ "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .json(&json!({ "kind": "state", "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Wrong caller presenting the delegated TurnToken fails closed with 403.
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/tools"))
            .bearer_auth("peer-tok")
            .header(TURN_TOKEN_HEADER, &turn_token)
            .json(&json!({ "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .bearer_auth("peer-tok")
            .header(TURN_TOKEN_HEADER, &turn_token)
            .json(&json!({ "kind": "state", "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Conflicting kind on /tools, missing/invalid kind & unsafe call args on /request -> 400.
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/tools"))
            .bearer_auth("owner-tok")
            .json(&json!({ "kind": "state", "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .bearer_auth("owner-tok")
            .json(&json!({ "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .bearer_auth("owner-tok")
            .json(&json!({ "kind": "bogus", "tab_id": "tab-beta" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .bearer_auth("owner-tok")
            .json(&json!({
                "kind": "call",
                "tab_id": "tab-beta",
                "tool": "ui.click",
                "args": { "__proto__": { "x": 1 } }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    let mut sse_resp = http
        .get(format!("{base}/api/v1/relay/events?tab_id=tab-beta"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);

    async fn next_drive_frame(resp: &mut reqwest::Response) -> Value {
        let mut buf = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            if let Some(pos) = buf.find("event: ui_drive_req") {
                let tail = &buf[pos..];
                if let Some(end) = tail.find("\n\n") {
                    let data_line = tail[..end]
                        .lines()
                        .find(|l| l.starts_with("data:") && l.contains("req_id"))
                        .expect("expected ui_drive_req data line");
                    return serde_json::from_str::<Value>(
                        data_line.trim_start_matches("data:").trim(),
                    )
                    .unwrap();
                }
            }
            if let Ok(Ok(Some(chunk))) =
                tokio::time::timeout(Duration::from_millis(250), resp.chunk()).await
            {
                buf.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        panic!("timed out waiting for ui_drive_req frame; got: {buf}");
    }

    let sample_tools = json!([
        { "name": "ui.inspect", "door": "read", "read_only": true, "taint_safe": true },
        { "name": "ui.read_secret", "door": "read", "read_only": true, "taint_safe": false },
        { "name": "ui.toggle", "door": "two_way" },
        { "name": "ui.delete", "door": "one_way" }
    ]);

    // 1. Untainted owner POST /api/v1/relay/tools returns all projected tools.
    let owner_tools_task = {
        let (h, b) = (http.clone(), base.clone());
        tokio::spawn(async move {
            h.post(format!("{b}/api/v1/relay/tools"))
                .bearer_auth("owner-tok")
                .json(&json!({ "tab_id": "tab-beta", "timeout_ms": 5000 }))
                .send()
                .await
                .unwrap()
        })
    };
    let frame1 = next_drive_frame(&mut sse_resp).await;
    assert_eq!(frame1["kind"], "tools");
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/reply"))
            .bearer_auth("owner-tok")
            .json(&json!({
                "req_id": frame1["req_id"],
                "tab_id": "tab-beta",
                "reply_nonce": frame1["reply_nonce"],
                "ok": true,
                "result": { "tools": sample_tools }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let owner_tools_resp = owner_tools_task.await.unwrap();
    assert_eq!(owner_tools_resp.status(), StatusCode::OK);
    let owner_tools_json: Value = owner_tools_resp.json().await.unwrap();
    assert_eq!(owner_tools_json["ok"], true);
    assert_eq!(owner_tools_json["surface_tainted"], false);
    assert_eq!(owner_tools_json["tools"].as_array().unwrap().len(), 4);

    // 2. Tainted delegated POST /api/v1/relay/tools clamps to read + taint_safe tools only.
    let tainted_tools_task = {
        let (h, b, tt) = (http.clone(), base.clone(), turn_token.clone());
        tokio::spawn(async move {
            h.post(format!("{b}/api/v1/relay/tools"))
                .bearer_auth("agent-tok")
                .header(TURN_TOKEN_HEADER, &tt)
                .json(&json!({ "tab_id": "tab-beta", "timeout_ms": 5000 }))
                .send()
                .await
                .unwrap()
        })
    };
    let frame2 = next_drive_frame(&mut sse_resp).await;
    assert_eq!(frame2["kind"], "tools");
    assert_eq!(frame2["tainted"], true);
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/reply"))
            .bearer_auth("owner-tok")
            .json(&json!({
                "req_id": frame2["req_id"],
                "tab_id": "tab-beta",
                "reply_nonce": frame2["reply_nonce"],
                "ok": true,
                "result": { "tools": sample_tools }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let tainted_tools_resp = tainted_tools_task.await.unwrap();
    assert_eq!(tainted_tools_resp.status(), StatusCode::OK);
    let tainted_tools_json: Value = tainted_tools_resp.json().await.unwrap();
    assert_eq!(tainted_tools_json["surface_tainted"], true);
    let kept: Vec<&str> = tainted_tools_json["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(kept, vec!["ui.inspect"]);

    // 3. POST /api/v1/relay/request rejects tainted kind=call (403) and round-trips kind=state & owner kind=call.
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/request"))
            .bearer_auth("agent-tok")
            .header(TURN_TOKEN_HEADER, &turn_token)
            .json(&json!({
                "kind": "call",
                "tab_id": "tab-beta",
                "tool": "ui.toggle",
                "args": {}
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let req_state_task = {
        let (h, b, tt) = (http.clone(), base.clone(), turn_token.clone());
        tokio::spawn(async move {
            h.post(format!("{b}/api/v1/relay/request"))
                .bearer_auth("agent-tok")
                .header(TURN_TOKEN_HEADER, &tt)
                .json(&json!({ "kind": "state", "tab_id": "tab-beta", "timeout_ms": 5000 }))
                .send()
                .await
                .unwrap()
        })
    };
    let frame3 = next_drive_frame(&mut sse_resp).await;
    assert_eq!(frame3["kind"], "state");
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/reply"))
            .bearer_auth("owner-tok")
            .json(&json!({
                "req_id": frame3["req_id"],
                "tab_id": "tab-beta",
                "reply_nonce": frame3["reply_nonce"],
                "ok": true,
                "result": { "route": "/tasks", "epoch": 7 }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let req_state_resp = req_state_task.await.unwrap();
    assert_eq!(req_state_resp.status(), StatusCode::OK);
    let req_state_json: Value = req_state_resp.json().await.unwrap();
    assert_eq!(req_state_json["ok"], true);
    assert_eq!(req_state_json["state"]["epoch"], 7);

    let req_call_task = {
        let (h, b) = (http.clone(), base.clone());
        tokio::spawn(async move {
            h.post(format!("{b}/api/v1/relay/request"))
                .bearer_auth("owner-tok")
                .json(&json!({
                    "kind": "call",
                    "tab_id": "tab-beta",
                    "tool": "ui.toggle",
                    "args": { "id": "t-1" },
                    "timeout_ms": 5000
                }))
                .send()
                .await
                .unwrap()
        })
    };
    let frame4 = next_drive_frame(&mut sse_resp).await;
    assert_eq!(frame4["kind"], "call");
    assert_eq!(frame4["tool"], "ui.toggle");
    assert_eq!(
        http.post(format!("{base}/api/v1/relay/reply"))
            .bearer_auth("owner-tok")
            .json(&json!({
                "req_id": frame4["req_id"],
                "tab_id": "tab-beta",
                "reply_nonce": frame4["reply_nonce"],
                "ok": true,
                "client_op_id": "op-42",
                "result": { "toggled": true }
            }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let req_call_resp = req_call_task.await.unwrap();
    assert_eq!(req_call_resp.status(), StatusCode::OK);
    let req_call_json: Value = req_call_resp.json().await.unwrap();
    assert_eq!(req_call_json["ok"], true);
    assert_eq!(req_call_json["client_op_id"], "op-42");
    assert_eq!(req_call_json["result"]["toggled"], true);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn push_ssrf_vapid_subscriptions_device_revocation_and_bounded_delta() {
    // 1. SSRF URL validation unit gates.
    assert!(validate_webpush_endpoint("http://push.example.com/v1").is_err());
    assert!(validate_webpush_endpoint("https://127.0.0.1/push").is_err());
    assert!(validate_webpush_endpoint("https://169.254.169.254/latest/meta-data").is_err());
    assert!(validate_webpush_endpoint("https://[::1]/push").is_err());
    assert!(validate_webpush_endpoint("https://metadata.google.internal/v1").is_err());
    assert!(validate_webpush_endpoint("https://user:pass@fcm.googleapis.com/fcm/send/x").is_err());
    assert!(validate_webpush_endpoint("https://fcm.googleapis.com/fcm/send/abc123").is_ok());
    assert!(validate_relay_url("https://relay.example.com:8443/push/?q=1").is_err());
    assert!(validate_relay_url("https://relay.example.com/push/").is_ok());
    assert!(validate_vapid_subject("mailto:ops@localhost").is_err());
    assert!(validate_vapid_subject("mailto:ops@example.com").is_ok());

    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let authz = Arc::new(TagDenyAuthorizer::new());
    authz.deny_target("secret-node");

    let push_cfg = PushConfig {
        enabled: true,
        allowed_relays: vec!["https://relay.example.com/push".into()],
        vapid_subject: Some("mailto:push@example.com".into()),
    };

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(Arc::clone(&op) as _)
        .device_auth(dev.clone())
        .read_authorizer(authz)
        .push_config(push_cfg.clone())
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // 2. /api/hello & /.well-known/impromptu advertise VAPID pubkey + push modes, persisted 0600.
    let hello: HelloResponse = http
        .get(format!("{base}/api/hello"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(hello.push.enabled);
    assert_eq!(hello.push.modes, vec!["e2ee", "wake"]);
    let pubkey1 = hello.push.webpush_vapid_pubkey.clone().expect("vapid pubkey");
    assert!(hello.capabilities.contains(&"push.webpush_v1".to_string()));
    assert!(hello.capabilities.contains(&"push.relay_e2ee_v1".to_string()));

    let vapid_path = dir.path().join(VAPID_KEY_FILENAME);
    assert!(vapid_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(vapid_path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }

    // Reopening VapidKeyPair loads the exact same public key.
    let reloaded = VapidKeyPair::load_or_create(dir.path()).unwrap();
    assert_eq!(reloaded.public_key_b64url(), pubkey1);

    // 3. Pair a device via HTTP so we can test device-bound push subscription & revocation pruning.
    let pair: Value = http
        .post(format!("{base}/api/auth/pair/start"))
        .bearer_auth("owner-tok")
        .json(&json!({ "scope": "owner", "label": "Pixel" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_tokens: Value = http
        .post(format!("{base}/api/auth/pair/exchange"))
        .json(&json!({ "code": pair["code"], "device_label": "Pixel" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let dev_access_token = dev_tokens["access_token"].as_str().unwrap().to_string();
    let dev_id = dev_tokens["device_id"].as_str().unwrap().to_string();

    // Agent principals cannot access /api/push/*.
    let agent_sub = http
        .get(format!("{base}/api/push/subscriptions"))
        .bearer_auth("agent-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(agent_sub.status(), StatusCode::FORBIDDEN);

    // 4. Create webpush + relay subscriptions via device token; secrets must be scrubbed.
    let p256dh = gen_p256_pubkey_b64url();
    let auth_secret = URL_SAFE_NO_PAD.encode([0x11u8; 16]);
    let sub_web: Value = http
        .put(format!("{base}/api/push/subscriptions/sub-web"))
        .bearer_auth(&dev_access_token)
        .json(&json!({
            "transport": "webpush",
            "endpoint": "https://fcm.googleapis.com/fcm/send/secret-token-xyz",
            "p256dh": p256dh,
            "auth": auth_secret,
            "muted_channels": ["#Muted-Chan"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sub_web["transport"], "webpush");
    assert_eq!(sub_web["endpoint_origin"], "https://fcm.googleapis.com");
    assert!(sub_web["endpoint_sha256"].as_str().is_some());
    assert!(sub_web.get("endpoint").is_none());
    assert!(sub_web.get("auth").is_none());
    assert_eq!(sub_web["muted_channels"], json!(["muted-chan"]));

    let sub_relay: Value = http
        .post(format!("{base}/api/push/subscriptions"))
        .bearer_auth("owner-tok")
        .json(&json!({
            "id": "sub-relay",
            "transport": "relay",
            "relay_url": "https://relay.example.com/push/",
            "relay_token": "super-secret-relay-token",
            "route_id": "route-1",
            "mode": "e2ee",
            "enc_alg": "hpke-p256-hkdf-sha256-aes256gcm",
            "enc_pubkey": p256dh,
            "sender_tag": URL_SAFE_NO_PAD.encode([0x22u8; 16]),
            "live_activity_token": "apns-secret-token"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sub_relay["transport"], "relay");
    assert_eq!(sub_relay["has_live_activity_token"], true);
    assert!(sub_relay.get("relay_token").is_none());
    assert!(sub_relay.get("live_activity_token").is_none());
    assert!(sub_relay.get("sender_tag").is_none());

    // Push DB file must be 0600 and never expose secrets to peer.
    let push_db_path = dir.path().join(PUSH_DB_FILENAME);
    assert!(push_db_path.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(push_db_path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    let peer_get_sub = http
        .get(format!("{base}/api/push/subscriptions/sub-relay"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(peer_get_sub.status(), StatusCode::NOT_FOUND);
    let peer_put_sub = http
        .put(format!("{base}/api/push/subscriptions/sub-relay"))
        .bearer_auth("peer-tok")
        .json(&json!({
            "transport": "relay",
            "relay_url": "https://relay.example.com/push",
            "relay_token": "other-tok",
            "route_id": "route-2",
            "mode": "wake"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(peer_put_sub.status(), StatusCode::FORBIDDEN);

    // 5. Commit public, muted, secret, and large nodes to test /api/push/delta ACL, muted filter, <= 64 KiB cap, and ETag.
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("msg-public".into()),
                    tags: vec!["post".into(), "channel:general".into()],
                    owner: "human:owner".into(),
                    body: json!({ "channel": "general", "text": "hello" }),
                },
                CommitOp::PutNode {
                    id: Some("msg-muted".into()),
                    tags: vec!["post".into(), "channel:muted-chan".into()],
                    owner: "human:owner".into(),
                    body: json!({ "channel": "muted-chan", "text": "noisy" }),
                },
                CommitOp::PutNode {
                    id: Some("secret-node".into()),
                    tags: vec!["post".into()],
                    owner: "human:owner".into(),
                    body: json!({ "channel": "general", "text": "classified" }),
                },
            ],
        )
        .unwrap();

    // Peer delta omits secret-node and omits muted channel when ?muted=muted-chan.
    let delta_peer_resp = http
        .get(format!("{base}/api/push/delta?since=0&muted=muted-chan"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(delta_peer_resp.status(), StatusCode::OK);
    let etag_muted = delta_peer_resp
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let delta_peer: Value = delta_peer_resp.json().await.unwrap();
    let targets: Vec<&str> = delta_peer["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["target"].as_str())
        .collect();
    assert!(targets.contains(&"msg-public"));
    assert!(!targets.contains(&"msg-muted"));
    assert!(!targets.contains(&"secret-node"));

    // 304 Not Modified on matching If-None-Match; different ?muted= gives distinct ETag (200 OK).
    let not_mod = http
        .get(format!("{base}/api/push/delta?since=0&muted=muted-chan"))
        .bearer_auth("peer-tok")
        .header(header::IF_NONE_MATCH, &etag_muted)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    let diff_muted = http
        .get(format!("{base}/api/push/delta?since=0&muted=other"))
        .bearer_auth("peer-tok")
        .header(header::IF_NONE_MATCH, &etag_muted)
        .send()
        .await
        .unwrap();
    assert_eq!(diff_muted.status(), StatusCode::OK);

    // Bounded <= 64 KiB check with 30 medium (3 KiB) node commits whose inline
    // event payloads total > 90 KiB without triggering MemoryBackend's body_omitted threshold.
    for i in 0..30 {
        let med = "x".repeat(3000);
        backend
            .commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some(format!("med-{i}")),
                    tags: vec!["post".into()],
                    owner: "human:owner".into(),
                    body: json!({ "text": med }),
                }],
            )
            .unwrap();
    }
    let bounded_bytes = http
        .get(format!("{base}/api/push/delta?since=0&limit=100"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(
        bounded_bytes.len() <= MAX_PUSH_DELTA_BYTES,
        "push delta {} bytes exceeded {}",
        bounded_bytes.len(),
        MAX_PUSH_DELTA_BYTES
    );
    let bounded_json: Value = serde_json::from_slice(&bounded_bytes).unwrap();
    assert_eq!(
        bounded_json["has_more"], true,
        "unexpected bounded_json (len={}): {bounded_json}",
        bounded_bytes.len()
    );
    assert_eq!(bounded_json["truncated"], true);

    // 6. Revoking device immediately prunes its device-bound push subscription `sub-web`.
    let del_dev = http
        .delete(format!("{base}/api/auth/devices/{dev_id}"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(del_dev.status(), StatusCode::OK);

    let owner_subs: Value = http
        .get(format!("{base}/api/push/subscriptions"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = owner_subs["subscriptions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert!(!ids.contains(&"sub-web"));
    assert!(ids.contains(&"sub-relay"));

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn blob_thumbnails_resize_bounds_and_read_authorizer() {
    use image::codecs::jpeg::JpegEncoder;
    use image::codecs::png::PngEncoder;
    use image::{ExtendedColorType, ImageEncoder as _, RgbImage};
    use std::io::Cursor;

    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    impromptu_store::seed_store_owner(backend.as_ref(), "human:peer").unwrap();
    let authz = Arc::new(TagDenyAuthorizer::new());

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .read_authorizer(Arc::clone(&authz) as _)
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // 1. Create and upload a 1000x500 PNG and a 1200x600 JPEG.
    let img_png = RgbImage::from_pixel(1000, 500, image::Rgb([10, 120, 230]));
    let mut png_bytes = Vec::new();
    PngEncoder::new(&mut png_bytes)
        .write_image(img_png.as_raw(), 1000, 500, ExtendedColorType::Rgb8)
        .unwrap();
    let up_png: Value = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("owner-tok")
        .header(header::CONTENT_TYPE, "image/png")
        .body(png_bytes)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let png_sha = up_png["sha256"].as_str().unwrap().to_string();

    let img_jpg = RgbImage::from_pixel(1200, 600, image::Rgb([200, 80, 40]));
    let mut jpg_bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut jpg_bytes, 85)
        .encode(img_jpg.as_raw(), 1200, 600, ExtendedColorType::Rgb8)
        .unwrap();
    let up_jpg: Value = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("owner-tok")
        .header(header::CONTENT_TYPE, "image/jpeg")
        .body(jpg_bytes)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let jpg_sha = up_jpg["sha256"].as_str().unwrap().to_string();

    // 2. ?w=320 and ?w=640 resize PNG and JPEG preserving aspect ratio & security headers.
    let png_320 = http
        .get(format!("{base}/api/v1/blobs/{png_sha}?w=320"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(png_320.status(), StatusCode::OK);
    assert_eq!(png_320.headers().get(header::CONTENT_TYPE).unwrap(), "image/png");
    assert_eq!(
        png_320.headers().get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment"
    );
    assert_eq!(
        png_320.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );
    let etag_320 = png_320
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let png_320_bytes = png_320.bytes().await.unwrap();
    let dec_png_320 = image::load_from_memory(&png_320_bytes).unwrap();
    assert_eq!((dec_png_320.width(), dec_png_320.height()), (320, 160));

    // If-None-Match on ?w=320 yields 304 Not Modified.
    let not_mod = http
        .get(format!("{base}/api/v1/blobs/{png_sha}?w=320"))
        .bearer_auth("peer-tok")
        .header(header::IF_NONE_MATCH, &etag_320)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    let jpg_640 = http
        .get(format!("{base}/api/v1/blobs/{jpg_sha}?w=640"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(jpg_640.status(), StatusCode::OK);
    assert_eq!(jpg_640.headers().get(header::CONTENT_TYPE).unwrap(), "image/jpeg");
    let jpg_640_bytes = jpg_640.bytes().await.unwrap();
    let dec_jpg_640 = image::load_from_memory(&jpg_640_bytes).unwrap();
    assert_eq!((dec_jpg_640.width(), dec_jpg_640.height()), (640, 320));

    // 3. Invalid w values must fail closed with 400 Bad Request.
    for bad_q in ["?w=999", "?w=0", "?w=abc", "?w=320&w=640"] {
        let resp = http
            .get(format!("{base}/api/v1/blobs/{png_sha}{bad_q}"))
            .bearer_auth("owner-tok")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "query {bad_q}");
    }

    // 4. ReadAuthorizer denial blocks thumbnail access with 403 Forbidden.
    authz.deny_target(&format!("blob:{png_sha}"));
    let denied = http
        .get(format!("{base}/api/v1/blobs/{png_sha}?w=320"))
        .bearer_auth("peer-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    // 5. Image bomb (10000x10000 PNG IHDR) and non-raster MIME fail closed (413 / 422).
    let mut bomb = Vec::new();
    bomb.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bomb.extend_from_slice(&13u32.to_be_bytes());
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr.extend_from_slice(&10_000u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    bomb.extend_from_slice(&ihdr);
    bomb.extend_from_slice(&[0, 0, 0, 0]);
    let up_bomb: Value = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("owner-tok")
        .header(header::CONTENT_TYPE, "image/png")
        .body(bomb)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bomb_sha = up_bomb["sha256"].as_str().unwrap().to_string();
    let bomb_resp = http
        .get(format!("{base}/api/v1/blobs/{bomb_sha}?w=320"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            bomb_resp.status(),
            StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY
        ),
        "expected 413/422 for image bomb, got {}",
        bomb_resp.status()
    );

    let up_html: Value = http
        .post(format!("{base}/api/v1/blobs"))
        .bearer_auth("owner-tok")
        .header(header::CONTENT_TYPE, "text/html")
        .body(b"<svg onload=alert(1)>".to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let html_sha = up_html["sha256"].as_str().unwrap().to_string();
    let html_thumb = http
        .get(format!("{base}/api/v1/blobs/{html_sha}?w=320"))
        .bearer_auth("owner-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(html_thumb.status(), StatusCode::UNPROCESSABLE_ENTITY);

    let _ = Cursor::new(Vec::<u8>::new());
    handle.shutdown().await.unwrap();
}

#[derive(Clone)]
enum ExchangeNodeFault {
    Err(&'static str),
    Unexpected,
    Tombstone(impromptu_store::Node),
}

struct ExchangeFaultBackend {
    inner: MemoryBackend,
    faults: Mutex<std::collections::HashMap<String, ExchangeNodeFault>>,
    fail_member_get: Mutex<Option<(String, &'static str)>>,
    watched_node_threads: Mutex<Option<(String, Vec<std::thread::ThreadId>)>>,
}

impl ExchangeFaultBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryBackend::new(),
            faults: Mutex::new(std::collections::HashMap::new()),
            fail_member_get: Mutex::new(None),
            watched_node_threads: Mutex::new(None),
        })
    }

    fn set_fault(&self, id: &str, fault: ExchangeNodeFault) {
        self.faults.lock().unwrap().insert(id.to_string(), fault);
    }

    fn set_fail_member_get(&self, principal: &str, msg: &'static str) {
        *self.fail_member_get.lock().unwrap() = Some((principal.to_string(), msg));
    }

    fn watch_node_threads(&self, id: &str) {
        *self.watched_node_threads.lock().unwrap() = Some((id.to_string(), Vec::new()));
    }

    fn take_watched_node_threads(&self) -> Vec<std::thread::ThreadId> {
        self.watched_node_threads
            .lock()
            .unwrap()
            .take()
            .map_or_else(Vec::new, |(_, ids)| ids)
    }

    fn clear_faults(&self) {
        self.faults.lock().unwrap().clear();
        *self.fail_member_get.lock().unwrap() = None;
    }
}

impl StoreBackend for ExchangeFaultBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &impromptu_store::orm::TableSpec) -> Result<(), String> {
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        preconditions: &[impromptu_store::Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.inner.commit(preconditions, ops)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        if let StoreRead::Node { ref id } = req {
            if let Some((ref target, ref mut ids)) = *self.watched_node_threads.lock().unwrap() {
                if target == id {
                    ids.push(std::thread::current().id());
                }
            }
            if let Some(fault) = self.faults.lock().unwrap().get(id).cloned() {
                return match fault {
                    ExchangeNodeFault::Err(msg) => Err(msg.to_string()),
                    ExchangeNodeFault::Unexpected => Ok(StoreReadResult::Nodes(Vec::new())),
                    ExchangeNodeFault::Tombstone(node) => Ok(StoreReadResult::Node(Some(node))),
                };
            }
        }
        self.inner.read(req)
    }

    fn try_read_table_spec(
        &self,
        spec: &impromptu_store::orm::TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        if spec.name == "store_members" {
            if let StoreRead::TableGet {
                pk: impromptu_store::orm::SqlVal::Text(ref pk),
                ..
            } = req
            {
                if let Some((target, msg)) = self.fail_member_get.lock().unwrap().clone() {
                    if &target == pk {
                        return Err(msg.to_string());
                    }
                }
            }
        }
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[impromptu_store::Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }
}

#[tokio::test]
async fn auth_exchange_rejects_all_revocation_and_guest_tags_and_unexpected_reads() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_auth(&dir);
    let fb = ExchangeFaultBackend::new();
    let server = StoreHttpServer::builder(Arc::clone(&fb) as Arc<dyn StoreBackend>)
        .auth_backend(op)
        .device_auth(dev)
        .exchange_secret([0x55u8; 32])
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    fb.inner
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("service:relay".into()),
                tags: vec!["service".into()],
                owner: "store".into(),
                body: json!({
                    "allowed_scopes": ["push.read"],
                    "allowed_roles": ["owner", "peer", "agent"],
                }),
            }],
        )
        .unwrap();

    let exchange = |tok: &str, aud: &str| {
        http.post(format!("{base}/api/v1/auth/exchange"))
            .bearer_auth(tok)
            .json(&json!({ "audience": aud, "scopes": ["push.read"] }))
            .send()
    };

    // SingleUser baseline: both human:peer and agent:w1 exchange cleanly.
    for (caller, tok) in [("human:peer", "peer-tok"), ("agent:w1", "agent-tok")] {
        assert_eq!(exchange(tok, "service:relay").await.unwrap().status(), StatusCode::OK);
        for tag in [
            "disabled",
            "status:suspended",
            "role:revoked",
            "rbac:denied",
            "role:guest",
        ] {
            fb.inner
                .commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(caller.into()),
                        tags: vec!["principal".into(), tag.into()],
                        owner: "store".into(),
                        body: json!({}),
                    }],
                )
                .unwrap();
            let resp = exchange(tok, "service:relay").await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "expected 403 for {caller} tagged {tag} on SingleUser"
            );
            // auth_middleware enforces revocation tags uniformly for all N;
            // `role:guest` is not a revocation tag so `/api/auth/status` stays 200.
            let status = http
                .get(format!("{base}/api/auth/status"))
                .bearer_auth(tok)
                .send()
                .await
                .unwrap();
            let want = if tag == "role:guest" { StatusCode::OK } else { StatusCode::FORBIDDEN };
            assert_eq!(status.status(), want, "SingleUser status {caller} {tag}");
        }
        fb.inner
            .commit(
                &[],
                &[CommitOp::DeleteNode {
                    id: caller.into(),
                    actor: "store".into(),
                }],
            )
            .unwrap();
    }

    // Deleted caller and service tombstones are treated as absent via read_live_node.
    fb.set_fault(
        "human:peer",
        ExchangeNodeFault::Tombstone(impromptu_store::Node {
            id: "human:peer".into(),
            tags: vec!["disabled".into(), "role:guest".into()],
            owner: "human:peer".into(),
            body: json!({}),
            version: 2,
            updated_at: 1,
            deleted: true,
        }),
    );
    fb.set_fault(
        "service:retired",
        ExchangeNodeFault::Tombstone(impromptu_store::Node {
            id: "service:retired".into(),
            tags: vec!["service".into()],
            owner: "store".into(),
            body: json!({ "disabled": true }),
            version: 2,
            updated_at: 1,
            deleted: true,
        }),
    );
    assert_eq!(
        exchange("peer-tok", "service:retired").await.unwrap().status(),
        StatusCode::OK
    );

    // Unexpected StoreReadResult variants and backend errors on caller or service return sanitized 500.
    for target in ["human:peer", "service:relay"] {
        for (label, fault) in [
            ("unexpected", ExchangeNodeFault::Unexpected),
            ("err", ExchangeNodeFault::Err("SECRET_EXCHANGE_ERR")),
        ] {
            fb.clear_faults();
            fb.set_fault(target, fault);
            let resp = exchange("peer-tok", "service:relay").await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::INTERNAL_SERVER_ERROR,
                "expected 500 for {target} ({label})"
            );
            let text = resp.text().await.unwrap();
            assert!(!text.contains("SECRET_EXCHANGE_ERR"), "leaked error: {text}");
            let body: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(body["error"], "internal server error");
        }
    }

    fb.clear_faults();
    assert_eq!(
        exchange("peer-tok", "service:relay").await.unwrap().status(),
        StatusCode::OK
    );
    handle.shutdown().await.unwrap();
}

async fn open_sse_hello(
    http: &Client,
    base: &str,
    path: &str,
    tok: &str,
) -> reqwest::Response {
    let mut resp = http
        .get(format!("{base}{path}"))
        .bearer_auth(tok)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "open SSE {path} for {tok}");
    let first = read_sse_until(&mut resp, "event: hello", Duration::from_secs(2)).await;
    assert!(
        first.contains("event: hello"),
        "missing hello on {path} for {tok}: {first:?}"
    );
    resp
}

async fn assert_sse_closes_promptly(mut resp: reqwest::Response, ctx: String) {
    let closed = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(_)) = resp.chunk().await {}
    })
    .await;
    assert!(closed.is_ok(), "SSE stream stayed open: {ctx}");
}

async fn assert_sse_stays_open(resp: &mut reqwest::Response, dur: Duration, ctx: &str) {
    let deadline = tokio::time::Instant::now() + dur;
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, resp.chunk()).await {
            Err(_) => return,
            Ok(Ok(Some(_))) => {}
            other => panic!("SSE stream unexpectedly closed or errored ({ctx}): {other:?}"),
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn relay_and_traces_sse_enforce_live_member_revocation_and_downgrade() {
    use impromptu_store::orm::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::StoreServerAuth;
    use std::collections::BTreeMap;

    let rt_thread = std::thread::current().id();
    let members_spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: true,
    };
    let upsert_member = |b: &MemoryBackend, principal: &str, role: &str, status: &str| {
        b.ensure_table_spec(&members_spec).unwrap();
        let values = BTreeMap::from([
            ("principal".into(), SqlVal::Text(principal.into())),
            ("role".into(), SqlVal::Text(role.into())),
            ("status".into(), SqlVal::Text(status.into())),
        ]);
        b.commit(
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values,
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();
    };
    let put_node = |b: &MemoryBackend, id: &str, tags: &[&str]| {
        b.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: "store".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    };
    let delete_node = |b: &MemoryBackend, id: &str| {
        b.commit(
            &[],
            &[CommitOp::DeleteNode {
                id: id.into(),
                actor: "store".into(),
            }],
        )
        .unwrap();
    };

    let http = client();
    let fb = ExchangeFaultBackend::new();
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_sse_mu"));
    for (tok, principal, scope) in [
        ("tok-founder", "human:founder", AuthScope::Owner),
        ("tok-alice", "human:alice", AuthScope::Owner),
        ("tok-w1", "agent:alice--w1", AuthScope::Peer),
    ] {
        auth.insert(
            tok,
            TokenGrant::bearer(Principal::parse(principal).unwrap(), scope),
        )
        .unwrap();
    }
    let server = StoreHttpServer::builder(Arc::clone(&fb) as Arc<dyn StoreBackend>)
        .server_auth(StoreServerAuth::with_secret([0x66u8; 32], None))
        .auth_backend(auth)
        .sse_revocation_poll_interval(Duration::from_millis(50))
        .sse_heartbeat_interval(Duration::from_millis(100))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();

    // Unseeded MultiUser (server_multi_user = true, no store_members, no store:meta):
    // verifies both streams forward server_mu and run polling off the async runtime thread.
    let mut unseeded_failures = Vec::new();
    for path in ["/api/v1/relay/events?tab_id=tab-unseeded", "/api/v1/traces/stream"] {
        let mut sse = open_sse_hello(&http, &base, path, "tok-alice").await;
        fb.watch_node_threads("human:alice");
        assert_sse_stays_open(&mut sse, Duration::from_millis(200), path).await;
        let threads = fb.take_watched_node_threads();
        if threads.is_empty() {
            unseeded_failures.push(format!("{path}: no member poll reads"));
        } else if threads.contains(&rt_thread) {
            unseeded_failures.push(format!("{path}: member poll ran on runtime thread"));
        }
        put_node(&fb.inner, "human:alice", &["disabled"]);
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while let Ok(Some(_)) = sse.chunk().await {}
        })
        .await;
        if closed.is_err() {
            unseeded_failures.push(format!("{path}: stayed open after disabled tag"));
        }
        drop(sse);
        delete_node(&fb.inner, "human:alice");
    }
    assert!(
        unseeded_failures.is_empty(),
        "unseeded SSE revocation failures: {unseeded_failures:?}"
    );

    // Populated MultiUser: active founder streams remain open across all alice/w1 transitions.
    upsert_member(&fb.inner, "human:founder", "owner", "active");
    upsert_member(&fb.inner, "human:alice", "member", "active");
    let mut founder_relay =
        open_sse_hello(&http, &base, "/api/v1/relay/events?tab_id=tab-founder", "tok-founder")
            .await;
    let mut founder_traces =
        open_sse_hello(&http, &base, "/api/v1/traces/stream", "tok-founder").await;

    let open_pair = |tok: &'static str, tab: &'static str| {
        let http = &http;
        let base = &base;
        async move {
            let relay_path = format!("/api/v1/relay/events?tab_id={tab}");
            let r = open_sse_hello(http, base, &relay_path, tok).await;
            let t = open_sse_hello(http, base, "/api/v1/traces/stream", tok).await;
            (r, t)
        }
    };

    for (label, initial_role) in [
        ("suspended", "member"),
        ("revoked", "member"),
        ("removed", "member"),
        ("downgrade-member-to-guest", "member"),
        ("downgrade-owner-to-member", "owner"),
        ("tag-disabled", "member"),
        ("tag-status-suspended", "member"),
        ("tag-role-revoked", "member"),
        ("tag-rbac-denied", "member"),
        ("tag-raw-disabled", "member"),
        ("node-err", "member"),
        ("node-unexpected", "member"),
        ("member-get-err", "member"),
    ] {
        fb.clear_faults();
        delete_node(&fb.inner, "human:alice");
        upsert_member(&fb.inner, "human:alice", initial_role, "active");

        let (relay_sse, traces_sse) = open_pair("tok-alice", "tab-alice").await;
        match label {
            "suspended" => upsert_member(&fb.inner, "human:alice", "member", "suspended"),
            "revoked" => upsert_member(&fb.inner, "human:alice", "member", "revoked"),
            "removed" => {
                fb.inner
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
            }
            "downgrade-member-to-guest" => {
                upsert_member(&fb.inner, "human:alice", "guest", "active");
            }
            "downgrade-owner-to-member" => {
                upsert_member(&fb.inner, "human:alice", "member", "active");
            }
            "tag-disabled" => put_node(&fb.inner, "human:alice", &["disabled"]),
            "tag-status-suspended" => put_node(&fb.inner, "human:alice", &["status:suspended"]),
            "tag-role-revoked" => put_node(&fb.inner, "human:alice", &["role:revoked"]),
            "tag-rbac-denied" => put_node(&fb.inner, "human:alice", &["rbac:denied"]),
            "tag-raw-disabled" => fb.set_fault(
                "human:alice",
                ExchangeNodeFault::Tombstone(impromptu_store::Node {
                    id: "human:alice".into(),
                    tags: vec![" DISABLED ".into()],
                    owner: "store".into(),
                    body: json!({}),
                    version: 1,
                    updated_at: 1,
                    deleted: false,
                }),
            ),
            "node-err" => fb.set_fault("human:alice", ExchangeNodeFault::Err("SECRET_SSE_ERR")),
            "node-unexpected" => fb.set_fault("human:alice", ExchangeNodeFault::Unexpected),
            "member-get-err" => fb.set_fail_member_get("human:alice", "SECRET_MEMBER_ERR"),
            _ => unreachable!(),
        }
        tokio::join!(
            assert_sse_closes_promptly(relay_sse, format!("relay {label}")),
            assert_sse_closes_promptly(traces_sse, format!("traces {label}")),
        );
    }

    // Owned-agent streams close on deleted agent tombstone while active human streams persist.
    fb.clear_faults();
    delete_node(&fb.inner, "human:alice");
    upsert_member(&fb.inner, "human:alice", "member", "active");
    let (w1_relay, w1_traces) = open_pair("tok-w1", "tab-w1").await;
    fb.set_fault(
        "agent:alice--w1",
        ExchangeNodeFault::Tombstone(impromptu_store::Node {
            id: "agent:alice--w1".into(),
            tags: Vec::new(),
            owner: "store".into(),
            body: json!({}),
            version: 2,
            updated_at: 1,
            deleted: true,
        }),
    );
    tokio::join!(
        assert_sse_closes_promptly(w1_relay, "relay w1 tombstone".into()),
        assert_sse_closes_promptly(w1_traces, "traces w1 tombstone".into()),
    );

    tokio::join!(
        assert_sse_stays_open(&mut founder_relay, Duration::from_millis(200), "founder relay"),
        assert_sse_stays_open(&mut founder_traces, Duration::from_millis(200), "founder traces"),
    );
    drop((founder_relay, founder_traces));
    handle.shutdown().await.unwrap();

    // SingleUser streams stay open (including human:owner and disabled-tagged human:peer).
    let su_fb = ExchangeFaultBackend::new();
    let su_auth = Arc::new(DigestTokenAuthBackend::new("inst_sse_su"));
    su_auth
        .insert(
            "tok-owner",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
    su_auth
        .insert(
            "tok-peer",
            TokenGrant::bearer(Principal::parse("human:peer").unwrap(), AuthScope::Peer),
        )
        .unwrap();
    impromptu_store::seed_store_owner(&su_fb.inner, "human:owner").unwrap();
    impromptu_store::seed_store_owner(&su_fb.inner, "human:peer").unwrap();
    let su_server = StoreHttpServer::builder(Arc::clone(&su_fb) as Arc<dyn StoreBackend>)
        .auth_backend(su_auth)
        .sse_revocation_poll_interval(Duration::from_millis(50))
        .sse_heartbeat_interval(Duration::from_millis(100))
        .build()
        .unwrap();
    let su_handle = spawn(su_server).await;
    let su_base = su_handle.base_url();
    let mut su_owner_relay =
        open_sse_hello(&http, &su_base, "/api/v1/relay/events?tab_id=tab-su-o", "tok-owner").await;
    let mut su_owner_traces =
        open_sse_hello(&http, &su_base, "/api/v1/traces/stream", "tok-owner").await;
    let su_peer_relay =
        open_sse_hello(&http, &su_base, "/api/v1/relay/events?tab_id=tab-su-p", "tok-peer").await;
    let su_peer_traces =
        open_sse_hello(&http, &su_base, "/api/v1/traces/stream", "tok-peer").await;
    put_node(&su_fb.inner, "human:peer", &["disabled"]);
    tokio::join!(
        assert_sse_stays_open(&mut su_owner_relay, Duration::from_millis(200), "su owner relay"),
        assert_sse_stays_open(&mut su_owner_traces, Duration::from_millis(200), "su owner traces"),
        assert_sse_closes_promptly(su_peer_relay, "su peer relay".into()),
        assert_sse_closes_promptly(su_peer_traces, "su peer traces".into()),
    );
    drop((su_owner_relay, su_owner_traces));
    su_handle.shutdown().await.unwrap();
}
