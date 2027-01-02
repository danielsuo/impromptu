//! Unit and mocked-Slack-API end-to-end integration tests for `packages/slack`
//! against a real Impromptu `Store` wired with `WakeRouter` and `AttentionCap`.

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use impromptu_core::plugin::{
    METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, PluginManifest,
};
use impromptu_core::redact::{REDACTED, ScopedSecretEnv};
use impromptu_core::rpc::{RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    BridgeStoreBackend, Caller, CommitNormalizer, CommitOp, CommitValidator, GraphSchemaRegistry,
    Handle, NodeQuery, PERMISSION_DENIED_PREFIX, StoreBackend,
};
use impromptu_slack::{
    DedupCache, EDGE_REPLIES_TO, ENV_SLACK_APP_TOKEN, ENV_SLACK_BOT_TOKEN, EventCallback,
    EventsWebhookState, HEADER_SLACK_SIGNATURE, HEADER_SLACK_TIMESTAMP, IgnoreReason,
    InboundCallerMode, InboundOutcome, KIND_SLACK_SYNC_STATE, MAX_TIMESTAMP_SKEW_SECS,
    MAX_WEBHOOK_BODY_BYTES, METHOD_SLACK_STATUS, PLUGIN_NAME, RPC_VERSION, SLACK_MANIFEST_YAML,
    SLACK_PLUGIN_TOML, SLACK_STATE_NODE_PREFIX, SLACK_STATE_PRINCIPAL, SignatureError,
    SlackApiError, SlackBridge, SlackClient, SlackConfig, SlackCredentials, SlackThreadKey,
    SlackTransport, TAG_SOURCE_SLACK, chunk_mrkdwn, compute_backoff, compute_slack_signature,
    derive_thread_title, events_router, markdown_to_mrkdwn, normalize_bridge_rpc_error,
    redact_slack_text, register_slack_graph_schemas, run_plugin_io_with_env_secrets_and_host,
    run_socket_mode, strip_bot_mention, validate_api_base, validate_ws_url,
    verify_slack_signature,
};
use impromptu_store::{MemoryBackend, Store, exec_store_bridge_rpc};
use impromptu_swarm::{
    ActorUpsertReq, AttentionCap, EVENT_WAKE_DELIVER, SwarmHookRegistrar, SwarmHookTarget,
    WakeRouter, actor_upsert, configure_swarm_store,
};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_util::sync::CancellationToken;

const TEAM_ID: &str = "T01HOME";
const BOT_USER_ID: &str = "U01BOT";
const BOT_ID: &str = "B01BOT";

fn test_bot_token() -> String {
    ["xoxb", "-1111-2222-testbotsecret"].concat()
}

fn test_app_token() -> String {
    ["xapp", "-1-A01TEST-3333-testappsecret"].concat()
}

fn test_signing_secret() -> String {
    ["0123456789abcdef", "fedcba9876543210"].concat()
}

struct HookedTestStore<'a>(&'a Store);

impl SwarmHookRegistrar for HookedTestStore<'_> {
    fn has_hooks(&self) -> bool {
        self.0.hooks().is_some()
    }
    fn has_schema_registry(&self) -> bool {
        self.0.hooks().is_some()
    }
    fn register_graph_schemas(
        &self,
        f: &mut dyn FnMut(&mut GraphSchemaRegistry) -> Result<(), String>,
    ) -> Result<(), String> {
        self.0.register_graph_schemas(f)
    }
    fn add_mutable_tag_prefixes(
        &self,
        mutable_prefixes: &[&str],
        store_mutable_prefixes: &[&str],
    ) -> Result<bool, String> {
        self.0.update_protected_writes(|pw| {
            for p in mutable_prefixes {
                if !pw.mutable_tag_prefixes.iter().any(|x| x == p) {
                    pw.mutable_tag_prefixes.push((*p).to_string());
                }
            }
            for p in store_mutable_prefixes {
                if !pw.store_mutable_tag_prefixes.iter().any(|x| x == p) {
                    pw.store_mutable_tag_prefixes.push((*p).to_string());
                }
            }
        })
    }
    fn has_commit_normalizer(&self, name: &str) -> bool {
        self.0.has_commit_normalizer(name)
    }
    fn register_commit_normalizer(&self, n: Arc<dyn CommitNormalizer>) -> Result<(), String> {
        self.0.register_commit_normalizer(n)
    }
    fn has_commit_validator(&self, name: &str) -> bool {
        self.0.has_commit_validator(name)
    }
    fn register_commit_validator(&self, v: Arc<dyn CommitValidator>) -> Result<(), String> {
        self.0.register_commit_validator(v)
    }
}

impl SwarmHookTarget for HookedTestStore<'_> {
    fn store_backend(&self) -> &dyn StoreBackend {
        self.0
    }
}

async fn new_swarm_store_with_lead(window_ms: i64) -> Store {
    tokio::task::spawn_blocking(move || {
        let st = Store::from_backend(Arc::new(MemoryBackend::new()));
        configure_swarm_store(&HookedTestStore(&st));
        st.register_graph_schemas(register_slack_graph_schemas)
            .expect("register slack graph schemas");
        st.register_graph_schemas(register_slack_graph_schemas)
            .expect("register slack graph schemas idempotent");
        st.set_enforce_registered_schemas(true)
            .expect("enforce strict graph schemas");
        st.install_hook_plugin(&WakeRouter::default())
            .expect("install WakeRouter");
        st.install_hook_plugin(&AttentionCap {
            enabled: true,
            window_ms,
            deliver_leading_edge: true,
        })
        .expect("install AttentionCap");
        st.seed_owner("human:admin").unwrap();
        actor_upsert(
            &st,
            &Caller::human("admin").unwrap(),
            ActorUpsertReq {
                id: Some("lead".to_string()),
                handles: vec!["agent:lead".to_string(), "role:lead".to_string()],
                ..Default::default()
            },
        )
        .expect("register agent:lead");
        st
    })
    .await
    .unwrap()
}

#[derive(Debug, Clone)]
struct RecordedCall {
    method: String,
    auth: String,
    body: Value,
}

#[derive(Clone)]
struct MockSlack {
    base_url: String,
    expected_bot: String,
    expected_app: String,
    calls: Arc<Mutex<Vec<RecordedCall>>>,
    ws_urls: Arc<Mutex<VecDeque<String>>>,
    auth_fail: Arc<AtomicBool>,
    fail_post_on_call: Arc<AtomicUsize>,
    archived_channels: Arc<Mutex<BTreeSet<String>>>,
    post_attempts: Arc<AtomicUsize>,
    next_ts: Arc<AtomicUsize>,
    rate_limit_once: Arc<AtomicBool>,
    redirect_auth: Arc<AtomicBool>,
}

impl MockSlack {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Self {
            base_url: format!("http://{addr}/api"),
            expected_bot: test_bot_token(),
            expected_app: test_app_token(),
            calls: Arc::new(Mutex::new(Vec::new())),
            ws_urls: Arc::new(Mutex::new(VecDeque::new())),
            auth_fail: Arc::new(AtomicBool::new(false)),
            fail_post_on_call: Arc::new(AtomicUsize::new(0)),
            archived_channels: Arc::new(Mutex::new(BTreeSet::new())),
            post_attempts: Arc::new(AtomicUsize::new(0)),
            next_ts: Arc::new(AtomicUsize::new(100)),
            rate_limit_once: Arc::new(AtomicBool::new(false)),
            redirect_auth: Arc::new(AtomicBool::new(false)),
        };
        let app = Router::new()
            .route("/api/{method}", post(mock_slack_handler))
            .with_state(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        state
    }

    fn push_ws_url(&self, url: String) {
        self.ws_urls.lock().unwrap().push_back(url);
    }

    fn calls_for(&self, method: &str) -> Vec<RecordedCall> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|c| c.method == method)
            .cloned()
            .collect()
    }

    fn credentials(&self) -> SlackCredentials {
        SlackCredentials::new(
            Some(&self.expected_bot),
            Some(&self.expected_app),
            Some(&test_signing_secret()),
        )
    }

    fn client(&self) -> SlackClient {
        SlackClient::new(&self.base_url, self.credentials(), Duration::from_secs(5)).unwrap()
    }

    fn config(&self) -> SlackConfig {
        SlackConfig {
            api_base: self.base_url.clone(),
            reconnect_base_ms: 20,
            reconnect_max_ms: 80,
            store_poll_interval_ms: 50,
            ..SlackConfig::default()
        }
    }
}

async fn mock_slack_handler(
    State(state): State<MockSlack>,
    axum::extract::Path(method): axum::extract::Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    state.calls.lock().unwrap().push(RecordedCall {
        method: method.clone(),
        auth: auth.clone(),
        body: body.clone(),
    });

    if method == "auth.test" && state.redirect_auth.swap(false, Ordering::SeqCst) {
        return (
            StatusCode::FOUND,
            [("location", "https://example.invalid/steal")],
            "",
        )
            .into_response();
    }

    if state.rate_limit_once.swap(false, Ordering::SeqCst) {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "0")],
            Json(json!({ "ok": false, "error": "ratelimited" })),
        )
            .into_response();
    }

    let expected_token = if method == "apps.connections.open" {
        &state.expected_app
    } else {
        &state.expected_bot
    };
    if auth != format!("Bearer {expected_token}") {
        // Slack returns HTTP 200 with `ok: false` on invalid/wrong-type tokens.
        return Json(json!({ "ok": false, "error": "invalid_auth" })).into_response();
    }

    match method.as_str() {
        "auth.test" => {
            if state.auth_fail.load(Ordering::SeqCst) {
                Json(json!({ "ok": false, "error": "invalid_auth" })).into_response()
            } else {
                Json(json!({
                    "ok": true,
                    "team_id": TEAM_ID,
                    "team": "Impromptu Lab",
                    "user_id": BOT_USER_ID,
                    "user": "impromptu",
                    "bot_id": BOT_ID,
                }))
                .into_response()
            }
        }
        "apps.connections.open" => match state.ws_urls.lock().unwrap().pop_front() {
            Some(url) => Json(json!({ "ok": true, "url": url })).into_response(),
            None => Json(json!({ "ok": false, "error": "internal_error" })).into_response(),
        },
        "chat.postMessage" => {
            if let Some(ch) = body["channel"].as_str() {
                if state.archived_channels.lock().unwrap().contains(ch) {
                    return Json(json!({ "ok": false, "error": "is_archived" })).into_response();
                }
            }
            let attempt = state.post_attempts.fetch_add(1, Ordering::SeqCst) + 1;
            let fail_at = state.fail_post_on_call.load(Ordering::SeqCst);
            if fail_at != 0 && attempt == fail_at {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("transient error echoing {}", state.expected_bot),
                )
                    .into_response();
            }
            let seq = state.next_ts.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "ok": true,
                "channel": body["channel"],
                "ts": format!("1735000000.{seq:06}"),
            }))
            .into_response()
        }
        "assistant.threads.setStatus"
        | "assistant.threads.setSuggestedPrompts"
        | "assistant.threads.setTitle"
        | "reactions.add"
        | "reactions.remove" => Json(json!({ "ok": true })).into_response(),
        _ => Json(json!({ "ok": false, "error": "unknown_method" })).into_response(),
    }
}

fn parse_cb(val: Value) -> EventCallback {
    serde_json::from_value(val).expect("valid EventCallback")
}

async fn post_agent_reply(store: &Store, id: &str, thread_id: &str, text: &str, extra_tags: &[&str]) {
    let st = store.clone();
    let id = id.to_string();
    let thread_id = thread_id.to_string();
    let text = text.to_string();
    let mut tags = vec![
        "message".to_string(),
        "channel:main".to_string(),
        format!("thread:{thread_id}"),
    ];
    tags.extend(extra_tags.iter().map(|t| (*t).to_string()));
    tokio::task::spawn_blocking(move || {
        let caller = Caller::agent("lead").unwrap();
        let ops = [
            CommitOp::PutNode {
                id: Some(id.clone()),
                tags,
                owner: caller.principal.clone(),
                body: json!({
                    "text": text,
                    "body": text,
                    "author": "agent:lead",
                    "channel": "main",
                    "thread_id": thread_id,
                }),
            },
            CommitOp::PutEdge {
                actor: caller.principal.clone(),
                src: id,
                dst: Handle::Node(thread_id),
                kind: Some(EDGE_REPLIES_TO.to_string()),
            },
        ];
        st.commit_as(&caller, &[], &ops).expect("commit agent reply");
    })
    .await
    .unwrap();
}

async fn lead_wake_node_ids(store: &Store) -> Vec<String> {
    let st = store.clone();
    tokio::task::spawn_blocking(move || {
        st.events_since(0, None)
            .unwrap()
            .into_iter()
            .filter(|ev| ev.kind == EVENT_WAKE_DELIVER && ev.target == "agent:lead")
            .filter_map(|ev| {
                ev.payload
                    .get("node_id")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect()
    })
    .await
    .unwrap()
}

async fn slack_messages_in_store(store: &Store) -> Vec<impromptu_core::state::Node> {
    let st = store.clone();
    tokio::task::spawn_blocking(move || {
        st.node_query(NodeQuery {
            tags: vec![TAG_SOURCE_SLACK.to_string()],
            ..Default::default()
        })
        .unwrap()
    })
    .await
    .unwrap()
}

async fn wait_until<F, Fut>(timeout: Duration, mut pred: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("condition not met within {timeout:?}");
}

#[tokio::test]
async fn webhook_signature_replay_and_url_verification_security() {
    let secret = test_signing_secret();
    let now: i64 = 1_735_000_000;
    let body = br#"{"type":"url_verification","challenge":"chal_abc_123"}"#;
    let ts = now.to_string();

    // Cross-check compute_slack_signature against an independent HMAC-SHA256.
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(format!("v0:{ts}:").as_bytes());
    mac.update(body);
    let expected_sig = format!("v0={}", hex::encode(mac.finalize().into_bytes()));
    assert_eq!(
        compute_slack_signature(&secret, &ts, body).unwrap(),
        expected_sig
    );

    // Exact boundary +/- 300s passes; 301s fails in both directions.
    assert_eq!(
        verify_slack_signature(
            &secret,
            Some(&ts),
            Some(&expected_sig),
            body,
            now + MAX_TIMESTAMP_SKEW_SECS as i64
        ),
        Ok(())
    );
    assert_eq!(
        verify_slack_signature(
            &secret,
            Some(&ts),
            Some(&expected_sig),
            body,
            now - MAX_TIMESTAMP_SKEW_SECS as i64
        ),
        Ok(())
    );
    assert_eq!(
        verify_slack_signature(&secret, Some(&ts), Some(&expected_sig), body, now + 301),
        Err(SignatureError::StaleTimestamp)
    );
    assert_eq!(
        verify_slack_signature(&secret, Some(&ts), Some(&expected_sig), body, now - 301),
        Err(SignatureError::StaleTimestamp)
    );
    assert_eq!(
        verify_slack_signature(&secret, Some("not-a-num"), Some(&expected_sig), body, now),
        Err(SignatureError::InvalidTimestamp)
    );
    assert_eq!(
        verify_slack_signature(&secret, Some("-100"), Some(&expected_sig), body, now),
        Err(SignatureError::InvalidTimestamp)
    );
    assert_eq!(
        verify_slack_signature(
            &secret,
            Some("99999999999999999999999"),
            Some(&expected_sig),
            body,
            now
        ),
        Err(SignatureError::InvalidTimestamp)
    );
    assert_eq!(
        verify_slack_signature(&secret, Some(&ts), Some("v1=deadbeef"), body, now),
        Err(SignatureError::InvalidSignatureFormat)
    );
    assert_eq!(
        verify_slack_signature(&secret, Some(&ts), Some(&expected_sig), body, i64::MIN),
        Err(SignatureError::StaleTimestamp)
    );

    // Live axum Events API webhook wired to a real SlackBridge + Store.
    let mock = MockSlack::start().await;
    let store = new_swarm_store_with_lead(0).await;
    let bridge = Arc::new(
        SlackBridge::connect(
            mock.client(),
            store.as_hooked_backend(),
            mock.config(),
            InboundCallerMode::HumanPerUser,
        )
        .await
        .unwrap(),
    );
    let wh_state =
        EventsWebhookState::for_bridge(&secret, Arc::clone(&bridge)).with_clock(Arc::new(move || now));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/slack/events", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, events_router("/slack/events", wh_state)).await;
    });
    let http = reqwest::Client::new();

    // Unsigned url_verification -> 401 (no challenge echoed).
    let resp = http.post(&url).body(body.to_vec()).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert!(!resp.text().await.unwrap().contains("chal_abc_123"));

    // Tampered body -> 401.
    let resp = http
        .post(&url)
        .header(HEADER_SLACK_TIMESTAMP, &ts)
        .header(HEADER_SLACK_SIGNATURE, &expected_sig)
        .body(br#"{"type":"url_verification","challenge":"evil"}"#.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Tampered signature -> 401.
    let mut bad_sig = expected_sig.clone();
    let last = if bad_sig.ends_with('0') { '1' } else { '0' };
    bad_sig.pop();
    bad_sig.push(last);
    let resp = http
        .post(&url)
        .header(HEADER_SLACK_TIMESTAMP, &ts)
        .header(HEADER_SLACK_SIGNATURE, &bad_sig)
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Stale timestamp (> 300s) even with valid HMAC -> 401.
    let stale_ts = (now - 301).to_string();
    let stale_sig = compute_slack_signature(&secret, &stale_ts, body).unwrap();
    let resp = http
        .post(&url)
        .header(HEADER_SLACK_TIMESTAMP, &stale_ts)
        .header(HEADER_SLACK_SIGNATURE, &stale_sig)
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // Valid signature on url_verification -> 200 with exact challenge.
    let resp = http
        .post(&url)
        .header(HEADER_SLACK_TIMESTAMP, &ts)
        .header(HEADER_SLACK_SIGNATURE, &expected_sig)
        .body(body.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let val: Value = resp.json().await.unwrap();
    assert_eq!(val, json!({ "challenge": "chal_abc_123" }));

    // Oversized body (> 1 MiB) -> 413.
    let huge = vec![b'a'; MAX_WEBHOOK_BODY_BYTES + 1];
    let resp = http.post(&url).body(huge).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::PAYLOAD_TOO_LARGE);

    // Valid signed event_callback -> 200 and ingested into Store.
    let ev_body = serde_json::to_vec(&json!({
        "type": "event_callback",
        "team_id": TEAM_ID,
        "event_id": "Ev_WH_1",
        "event": {
            "type": "message",
            "channel": "D01WH",
            "channel_type": "im",
            "user": "U01ALICE",
            "text": "hello via webhook",
            "ts": "1735000001.000100"
        }
    }))
    .unwrap();
    let ev_sig = compute_slack_signature(&secret, &ts, &ev_body).unwrap();
    let resp = http
        .post(&url)
        .header(HEADER_SLACK_TIMESTAMP, &ts)
        .header(HEADER_SLACK_SIGNATURE, &ev_sig)
        .body(ev_body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    wait_until(Duration::from_secs(3), || async {
        slack_messages_in_store(&store).await.len() == 1
    })
    .await;
}

mod handle_events_post {
    use super::*;

    #[tokio::test]
    async fn custom_path_validates_signature_payloads_and_inflight_backpressure() {
        let secret = "test-signing-secret-custom-path";
        let now = 1_735_000_500_i64;
        let ts = now.to_string();
        let custom_path = "/hooks/custom-slack/events";

        let release = tokio_util::sync::CancellationToken::new();
        let started = Arc::new(AtomicUsize::new(0));
        let finished = Arc::new(AtomicUsize::new(0));
        let seen_ids = Arc::new(Mutex::new(Vec::<String>::new()));

        let wh_state = EventsWebhookState::new(secret, {
            let release = release.clone();
            let started = Arc::clone(&started);
            let finished = Arc::clone(&finished);
            let seen_ids = Arc::clone(&seen_ids);
            Arc::new(move |cb: EventCallback| {
                let release = release.clone();
                let started = Arc::clone(&started);
                let finished = Arc::clone(&finished);
                let seen_ids = Arc::clone(&seen_ids);
                Box::pin(async move {
                    started.fetch_add(1, Ordering::SeqCst);
                    if let Some(id) = cb.event_id {
                        seen_ids.lock().unwrap().push(id);
                    }
                    release.cancelled().await;
                    finished.fetch_add(1, Ordering::SeqCst);
                })
            })
        })
        .with_clock(Arc::new(move || now));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}{custom_path}");
        let stop = tokio_util::sync::CancellationToken::new();
        let stop_srv = stop.clone();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, events_router(custom_path, wh_state))
                .with_graceful_shutdown(stop_srv.cancelled_owned())
                .await;
        });
        let http = reqwest::Client::new();

        let post_signed = |body: Vec<u8>| {
            let sig = compute_slack_signature(secret, &ts, &body).unwrap();
            http.post(&url)
                .header(HEADER_SLACK_TIMESTAMP, &ts)
                .header(HEADER_SLACK_SIGNATURE, sig)
                .body(body)
                .send()
        };

        // Unmounted default path returns 404 when mounted at a custom dynamic path.
        let wrong_path = http
            .post(format!("http://{addr}/slack/events"))
            .body(b"{}".to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_path.status(), reqwest::StatusCode::NOT_FOUND);

        // Missing or wrong signature on malformed JSON still fails closed with 401 before parsing.
        let unsigned_bad = http.post(&url).body(b"{not-json".to_vec()).send().await.unwrap();
        assert_eq!(unsigned_bad.status(), reqwest::StatusCode::UNAUTHORIZED);
        let bad_sig = http
            .post(&url)
            .header(HEADER_SLACK_TIMESTAMP, &ts)
            .header(HEADER_SLACK_SIGNATURE, "v0=deadbeef")
            .body(b"{not-json".to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(bad_sig.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Signed malformed JSON -> 400 with ok=false and invalid JSON error.
        let malformed = post_signed(b"{not-json".to_vec()).await.unwrap();
        assert_eq!(malformed.status(), reqwest::StatusCode::BAD_REQUEST);
        let malformed_json: Value = malformed.json().await.unwrap();
        assert_eq!(malformed_json["ok"], false);
        assert!(
            malformed_json["error"]
                .as_str()
                .unwrap_or("")
                .contains("invalid JSON payload")
        );

        // Signed url_verification and unknown payload type (Other) -> 200 without invoking handler.
        let challenge = post_signed(
            br#"{"type":"url_verification","challenge":"custom_chal_9"}"#.to_vec(),
        )
        .await
        .unwrap();
        assert_eq!(challenge.status(), reqwest::StatusCode::OK);
        assert_eq!(
            challenge.json::<Value>().await.unwrap(),
            json!({ "challenge": "custom_chal_9" })
        );
        let other = post_signed(br#"{"type":"app_rate_limited","minute_rate_limited":1}"#.to_vec())
            .await
            .unwrap();
        assert_eq!(other.status(), reqwest::StatusCode::OK);
        assert_eq!(other.json::<Value>().await.unwrap(), json!({ "ok": true }));
        assert_eq!(started.load(Ordering::SeqCst), 0);

        // Saturate all 64 in-flight permits -> 65th event_callback returns 503 event queue busy.
        let mk_event = |id: &str| {
            serde_json::to_vec(&json!({
                "type": "event_callback",
                "team_id": TEAM_ID,
                "event_id": id,
                "event": {
                    "type": "message",
                    "channel": "D01WH",
                    "channel_type": "im",
                    "user": "U01ALICE",
                    "text": "ping",
                    "ts": "1735000500.000100"
                }
            }))
            .unwrap()
        };
        for i in 0..64 {
            let resp = post_signed(mk_event(&format!("Ev_BP_{i}"))).await.unwrap();
            assert_eq!(resp.status(), reqwest::StatusCode::OK, "event {i} should enqueue");
        }
        let busy = post_signed(mk_event("Ev_BP_OVERFLOW")).await.unwrap();
        assert_eq!(busy.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            busy.json::<Value>().await.unwrap(),
            json!({ "ok": false, "error": "event queue busy" })
        );

        // Releasing held callbacks drains all 64 (never the overflow) and restores 200 admission.
        release.cancel();
        wait_until(Duration::from_secs(3), || async {
            finished.load(Ordering::SeqCst) == 64
        })
        .await;
        assert!(!seen_ids.lock().unwrap().iter().any(|id| id == "Ev_BP_OVERFLOW"));

        let after = post_signed(mk_event("Ev_BP_AFTER")).await.unwrap();
        assert_eq!(after.status(), reqwest::StatusCode::OK);
        wait_until(Duration::from_secs(3), || async {
            finished.load(Ordering::SeqCst) == 65
        })
        .await;

        stop.cancel();
        let _ = srv.await;
    }
}

#[tokio::test]
async fn socket_mode_ack_ping_dedup_loop_guard_and_reconnect() {
    assert_eq!(compute_backoff(0, 100, 1000), Duration::from_millis(100));
    assert_eq!(compute_backoff(1, 100, 1000), Duration::from_millis(200));
    assert_eq!(compute_backoff(3, 100, 1000), Duration::from_millis(800));
    assert_eq!(compute_backoff(10, 100, 1000), Duration::from_millis(1000));
    assert_eq!(compute_backoff(64, 100, 1000), Duration::from_millis(1000));

    let mock = MockSlack::start().await;
    let store = new_swarm_store_with_lead(0).await;
    let bridge = Arc::new(
        SlackBridge::connect(
            mock.client(),
            store.as_hooked_backend(),
            mock.config(),
            InboundCallerMode::HumanPerUser,
        )
        .await
        .unwrap(),
    );

    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    mock.push_ws_url(format!("ws://{ws_addr}/link?ticket=secret-ticket-1"));
    mock.push_ws_url(format!("ws://{ws_addr}/link?ticket=secret-ticket-2"));

    let stop = CancellationToken::new();
    let runner = tokio::spawn(run_socket_mode(Arc::clone(&bridge), stop.clone()));

    // Session 1: hello, ping/pong, real msg, duplicate event_id, bot/self/subtype noise, disconnect.
    let (tcp1, _) = tokio::time::timeout(Duration::from_secs(3), ws_listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut ws1 = tokio_tungstenite::accept_async(tcp1).await.unwrap();
    ws1.send(WsMessage::Text(json!({ "type": "hello" }).to_string().into()))
        .await
        .unwrap();
    ws1.send(WsMessage::Ping(b"hb".to_vec().into()))
        .await
        .unwrap();

    let frames = vec![
        ("env-1", "Ev_DUP", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": "U01ALICE", "text": "first real message", "ts": "1735000010.000100" })),
        ("env-2", "Ev_DUP", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": "U01ALICE", "text": "first real message", "ts": "1735000010.000100" })),
        ("env-3", "Ev_BOT", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": "U09OTHER", "bot_id": "B99", "text": "bot chatter", "ts": "1735000010.000200" })),
        ("env-4", "Ev_SELF", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": BOT_USER_ID, "text": "my own echo", "ts": "1735000010.000300" })),
        ("env-5", "Ev_SUB_BOT", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": "U01ALICE", "subtype": "bot_message", "text": "subtype bot", "ts": "1735000010.000400" })),
        ("env-6", "Ev_EDIT", json!({ "type": "message", "channel": "D01SM", "channel_type": "im", "user": "U01ALICE", "subtype": "message_changed", "text": "edited", "ts": "1735000010.000500" })),
    ];
    for (env_id, ev_id, event) in &frames {
        let env = json!({
            "envelope_id": env_id,
            "type": "events_api",
            "payload": {
                "type": "event_callback",
                "team_id": TEAM_ID,
                "event_id": ev_id,
                "event": event,
            }
        });
        ws1.send(WsMessage::Text(env.to_string().into()))
            .await
            .unwrap();
    }

    let mut acked = BTreeSet::new();
    let mut saw_pong = false;
    let ack_deadline = Instant::now() + Duration::from_secs(3);
    while (acked.len() < frames.len() || !saw_pong) && Instant::now() < ack_deadline {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws1.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match msg {
            WsMessage::Pong(p) if p.as_ref() == b"hb" => saw_pong = true,
            WsMessage::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                acked.insert(v["envelope_id"].as_str().unwrap().to_string());
            }
            _ => {}
        }
    }
    assert!(saw_pong, "expected Pong response to Ping");
    assert_eq!(acked.len(), 6, "all envelopes must be acked immediately");

    // Request reconnect via Slack `disconnect`.
    ws1.send(WsMessage::Text(
        json!({ "type": "disconnect", "reason": "refresh_requested" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    // Session 2: accepts fresh connection, receives a second message, then exits on link_disabled.
    let (tcp2, _) = tokio::time::timeout(Duration::from_secs(3), ws_listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut ws2 = tokio_tungstenite::accept_async(tcp2).await.unwrap();
    ws2.send(WsMessage::Text(json!({ "type": "hello" }).to_string().into()))
        .await
        .unwrap();
    ws2.send(WsMessage::Text(
        json!({
            "envelope_id": "env-7",
            "type": "events_api",
            "payload": {
                "type": "event_callback",
                "team_id": TEAM_ID,
                "event_id": "Ev_AFTER_RECONNECT",
                "event": {
                    "type": "message",
                    "channel": "D01SM",
                    "channel_type": "im",
                    "user": "U01ALICE",
                    "text": "after reconnect",
                    "ts": "1735000011.000100"
                }
            }
        })
        .to_string()
        .into(),
    ))
    .await
    .unwrap();
    let ack7 = tokio::time::timeout(Duration::from_secs(2), ws2.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(ack7.to_text().unwrap()).unwrap(),
        json!({ "envelope_id": "env-7" })
    );

    wait_until(Duration::from_secs(3), || async {
        slack_messages_in_store(&store).await.len() == 2
    })
    .await;

    ws2.send(WsMessage::Text(
        json!({ "type": "disconnect", "reason": "link_disabled" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(3), runner)
        .await
        .unwrap()
        .unwrap();
    assert!(exit.unwrap_err().contains("link_disabled"));

    // Verify apps.connections.open used the xapp- token twice and only the 2 real messages landed.
    let open_calls = mock.calls_for("apps.connections.open");
    assert_eq!(open_calls.len(), 2);
    for c in &open_calls {
        assert_eq!(c.auth, format!("Bearer {}", test_app_token()));
    }
    let msgs = slack_messages_in_store(&store).await;
    let texts: BTreeSet<String> = msgs
        .iter()
        .map(|n| n.body["text"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        texts,
        BTreeSet::from(["first real message".to_string(), "after reconnect".to_string()])
    );
}

#[tokio::test]
async fn assistant_panel_and_dm_round_trip_against_real_store() {
    let mock = MockSlack::start().await;
    // Use a 30s AttentionCap window to prove human Slack messages bypass burst coalescing.
    let store = new_swarm_store_with_lead(30_000).await;
    let bridge = SlackBridge::connect(
        mock.client(),
        store.as_hooked_backend(),
        mock.config(),
        InboundCallerMode::HumanPerUser,
    )
    .await
    .unwrap();
    bridge.ensure_cursor_initialized().await.unwrap();

    // 1. assistant_thread_started -> setSuggestedPrompts + context saved.
    let started = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID,
            "event_id": "Ev_AS_1",
            "event": {
                "type": "assistant_thread_started",
                "assistant_thread": {
                    "user_id": "U01ALICE",
                    "channel_id": "D01AI",
                    "thread_ts": "1735000100.000001",
                    "context": { "channel_id": "C01ENG", "team_id": TEAM_ID }
                }
            }
        })))
        .await
        .unwrap();
    assert_eq!(
        started,
        InboundOutcome::AssistantThreadStarted {
            channel_id: "D01AI".into(),
            thread_ts: "1735000100.000001".into(),
            prompts_sent: 3,
        }
    );
    let prompt_calls = mock.calls_for("assistant.threads.setSuggestedPrompts");
    assert_eq!(prompt_calls.len(), 1);
    assert_eq!(prompt_calls[0].body["channel_id"], "D01AI");
    assert_eq!(prompt_calls[0].body["prompts"].as_array().unwrap().len(), 3);

    // 2. assistant_thread_context_changed updates the viewed channel.
    let ctx_out = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID,
            "event_id": "Ev_AS_2",
            "event": {
                "type": "assistant_thread_context_changed",
                "assistant_thread": {
                    "user_id": "U01ALICE",
                    "channel_id": "D01AI",
                    "thread_ts": "1735000100.000001",
                    "context": { "channel_id": "C02OPS", "team_id": TEAM_ID }
                }
            }
        })))
        .await
        .unwrap();
    assert!(matches!(ctx_out, InboundOutcome::AssistantContextUpdated { .. }));

    // 3. message.im -> commits to Store waking agent:lead, calls setStatus("Thinking...") + setTitle.
    let ingested = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID,
            "event_id": "Ev_AS_3",
            "event": {
                "type": "message",
                "channel": "D01AI",
                "channel_type": "im",
                "user": "U01ALICE",
                "text": "Why did the nightly deploy stall?",
                "ts": "1735000100.000010",
                "thread_ts": "1735000100.000001"
            }
        })))
        .await
        .unwrap();
    let (node_id, root_id) = match ingested {
        InboundOutcome::Ingested {
            node_id,
            store_thread_id,
            created_thread,
        } => {
            assert!(created_thread);
            (node_id, store_thread_id)
        }
        other => panic!("expected Ingested, got {other:?}"),
    };

    let status_calls = mock.calls_for("assistant.threads.setStatus");
    assert_eq!(status_calls.len(), 1);
    assert_eq!(status_calls[0].body["status"], "Thinking...");
    assert_eq!(status_calls[0].body["thread_ts"], "1735000100.000001");

    let title_calls = mock.calls_for("assistant.threads.setTitle");
    assert_eq!(title_calls.len(), 1);
    assert_eq!(title_calls[0].body["title"], "Why did the nightly deploy stall?");

    // Store node preserves updated context + notify, and WakeRouter delivered a real wake to agent:lead.
    let st_c = store.clone();
    let nid_c = node_id.clone();
    let node = tokio::task::spawn_blocking(move || st_c.node_get(&nid_c).unwrap().unwrap())
        .await
        .unwrap();
    assert_eq!(node.body["slack_context_channel_id"], "C02OPS");
    assert_eq!(node.body["notify"], json!(["agent:lead"]));
    assert_eq!(node.owner, "human:slack-t01home-u01alice");
    assert!(lead_wake_node_ids(&store).await.contains(&node_id));

    // Polling before agent replies must NOT echo the inbound Slack message back.
    assert!(bridge.poll_store_once().await.unwrap().is_empty());
    assert!(mock.calls_for("chat.postMessage").is_empty());

    // Private, self, and owner-only notes (tag or body.visibility) must NOT leak to Slack.
    post_agent_reply(
        &store,
        "reply-private",
        &root_id,
        "internal scratchpad",
        &["visibility:private"],
    )
    .await;
    {
        let st = store.clone();
        let tid = root_id.clone();
        tokio::task::spawn_blocking(move || {
            let caller = Caller::agent("lead").unwrap();
            let ops = [
                CommitOp::PutNode {
                    id: Some("reply-owner-only-body".to_string()),
                    tags: vec!["message".into(), "channel:main".into(), format!("thread:{tid}")],
                    owner: caller.principal.clone(),
                    body: json!({
                        "text": "owner-only secret note",
                        "body": "owner-only secret note",
                        "author": "agent:lead",
                        "channel": "main",
                        "thread_id": tid,
                        "visibility": "owner-only",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("reply-private-body".to_string()),
                    tags: vec!["message".into(), "channel:main".into(), format!("thread:{tid}")],
                    owner: caller.principal.clone(),
                    body: json!({
                        "text": "private body note",
                        "body": "private body note",
                        "author": "agent:lead",
                        "channel": "main",
                        "thread_id": tid,
                        "visibility": "private",
                    }),
                },
            ];
            st.commit_as(&caller, &[], &ops).unwrap();
        })
        .await
        .unwrap();
    }

    // 4. agent:lead replies with Markdown + an accidental token -> redacted, converted, posted, status cleared.
    let reply_md = format!(
        "**Root cause:** queue lock. See [runbook](https://example.com/rb). Token {}",
        test_app_token()
    );
    post_agent_reply(&store, "reply-1", &root_id, &reply_md, &[]).await;

    let delivered = bridge.poll_store_once().await.unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].store_node_id, "reply-1");
    assert_eq!(delivered[0].thread_ts, "1735000100.000001");

    let posts = mock.calls_for("chat.postMessage");
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].body["channel"], "D01AI");
    assert_eq!(posts[0].body["thread_ts"], "1735000100.000001");
    let posted_text = posts[0].body["text"].as_str().unwrap();
    assert!(posted_text.contains("*Root cause:*"));
    assert!(posted_text.contains("<https://example.com/rb|runbook>"));
    assert!(!posted_text.contains(&test_app_token()));
    assert!(posted_text.contains(REDACTED));

    let status_calls = mock.calls_for("assistant.threads.setStatus");
    assert_eq!(status_calls.len(), 2);
    assert_eq!(status_calls[1].body["status"], "");

    // 5. Re-polling & patching reply-1 never double-posts; idle polls never churn head_seq.
    let st_p = store.clone();
    tokio::task::spawn_blocking(move || {
        let caller = Caller::agent("lead").unwrap();
        st_p.node_patch(&caller, "reply-1", json!({ "note": "patched" }), None)
            .unwrap();
    })
    .await
    .unwrap();
    assert!(bridge.poll_store_once().await.unwrap().is_empty());
    assert_eq!(mock.calls_for("chat.postMessage").len(), 1);

    let head_before = {
        let st_h = store.clone();
        tokio::task::spawn_blocking(move || st_h.head_seq().unwrap())
            .await
            .unwrap()
    };
    assert!(bridge.poll_store_once().await.unwrap().is_empty());
    assert!(bridge.poll_store_once().await.unwrap().is_empty());
    let head_after = {
        let st_h = store.clone();
        tokio::task::spawn_blocking(move || st_h.head_seq().unwrap())
            .await
            .unwrap()
    };
    assert_eq!(head_before, head_after, "idle polls must not write cursor events");

    // 6. Second DM message in same thread does not overwrite the thread title.
    let second = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID,
            "event_id": "Ev_AS_4",
            "event": {
                "type": "message",
                "channel": "D01AI",
                "channel_type": "im",
                "user": "U01ALICE",
                "text": "Can you restart it?",
                "ts": "1735000100.000020",
                "thread_ts": "1735000100.000001"
            }
        })))
        .await
        .unwrap();
    assert!(matches!(
        second,
        InboundOutcome::Ingested { store_thread_id, created_thread: false, .. }
            if store_thread_id == root_id
    ));
    assert_eq!(mock.calls_for("assistant.threads.setTitle").len(), 1);
}

#[tokio::test]
async fn channel_mention_followup_allowlists_and_partial_chunk_retry() {
    let mock = MockSlack::start().await;
    let store = new_swarm_store_with_lead(0).await;
    let mut cfg = mock.config();
    cfg.allowed_channels = vec!["C01ALLOW".to_string()];
    cfg.allowed_users = vec!["U01ALICE".to_string(), "U02BOB".to_string()];
    cfg.max_message_chars = 220;
    let bridge = SlackBridge::connect(
        mock.client(),
        store.as_hooked_backend(),
        cfg,
        InboundCallerMode::HumanPerUser,
    )
    .await
    .unwrap();

    // Disallowed channel, disallowed user, external workspace (Slack Connect), and empty mention.
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_BAD_CH",
                "event": { "type": "app_mention", "channel": "C99DENY", "user": "U01ALICE", "text": "<@U01BOT> hi", "ts": "1.1" }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::DisallowedChannel)
    );
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_BAD_U",
                "event": { "type": "app_mention", "channel": "C01ALLOW", "user": "U99EVE", "text": "<@U01BOT> hi", "ts": "1.2" }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::DisallowedUser)
    );
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_EXT",
                "event": { "type": "app_mention", "channel": "C01ALLOW", "user": "U01ALICE", "user_team": "T99GUEST", "text": "<@U01BOT> hi", "ts": "1.3" }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace)
    );
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_EMPTY",
                "event": { "type": "app_mention", "channel": "C01ALLOW", "user": "U01ALICE", "text": "  <@U01BOT>  ", "ts": "1.4" }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::EmptyText)
    );

    // Unlinked message.channels arriving BEFORE app_mention (same ts, mid-thread) must NOT poison dedup.
    let pre = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_PRE_MSG",
            "event": {
                "type": "message", "channel": "C01ALLOW", "channel_type": "channel",
                "user": "U01ALICE", "text": "<@U01BOT> check latency",
                "ts": "1735000200.000005", "thread_ts": "1735000200.000001"
            }
        })))
        .await
        .unwrap();
    assert_eq!(pre, InboundOutcome::Ignored(IgnoreReason::UnlinkedChannelMessage));

    // Paired app_mention creates the linked Store thread, strips <@U01BOT>, and adds :eyes:.
    let mention = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_MENTION",
            "event": {
                "type": "app_mention", "channel": "C01ALLOW",
                "user": "U01ALICE", "text": "<@U01BOT> check latency",
                "ts": "1735000200.000005", "thread_ts": "1735000200.000001"
            }
        })))
        .await
        .unwrap();
    let root_id = match mention {
        InboundOutcome::Ingested {
            node_id,
            store_thread_id,
            created_thread: true,
        } => {
            assert_eq!(node_id, store_thread_id);
            store_thread_id
        }
        other => panic!("expected new linked thread, got {other:?}"),
    };
    assert_eq!(mock.calls_for("reactions.add").len(), 1);
    assert_eq!(mock.calls_for("reactions.add")[0].body["name"], "eyes");
    assert!(lead_wake_node_ids(&store).await.contains(&root_id));

    // Duplicate message.channels arriving AFTER app_mention (different event_id, same ts) is dropped.
    let dup = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_POST_MSG",
            "event": {
                "type": "message", "channel": "C01ALLOW", "channel_type": "channel",
                "user": "U01ALICE", "text": "<@U01BOT> check latency",
                "ts": "1735000200.000005", "thread_ts": "1735000200.000001"
            }
        })))
        .await
        .unwrap();
    assert_eq!(dup, InboundOutcome::Ignored(IgnoreReason::DuplicateMessage));

    // Long agent reply splits into 2 chunks; fail chunk 2 once and verify retry resumes at chunk 2
    // with redacted error and removes :eyes: once complete.
    let long_reply = format!("{}\n\n{}", "alpha ".repeat(28).trim(), "beta ".repeat(28).trim());
    post_agent_reply(&store, "reply-long", &root_id, &long_reply, &[]).await;
    mock.fail_post_on_call.store(2, Ordering::SeqCst);

    let err = bridge.poll_store_once().await.unwrap_err();
    assert!(!err.contains(&test_bot_token()), "error leaked bot token: {err}");
    assert!(err.contains(REDACTED));
    assert!(mock.calls_for("reactions.remove").is_empty());

    let delivered = bridge.poll_store_once().await.unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].slack_ts.len(), 2);
    // 3 HTTP attempts total: chunk 1 (ok), chunk 2 (500), chunk 2 (ok) — chunk 1 NOT resent!
    let posts = mock.calls_for("chat.postMessage");
    assert_eq!(posts.len(), 3);
    assert!(posts[0].body["text"].as_str().unwrap().starts_with("alpha"));
    assert!(posts[1].body["text"].as_str().unwrap().starts_with("beta"));
    assert!(posts[2].body["text"].as_str().unwrap().starts_with("beta"));
    assert_eq!(posts[2].body["thread_ts"], "1735000200.000001");
    assert_eq!(mock.calls_for("reactions.remove").len(), 1);

    // Follow-up human reply in the linked thread (no @mention) routes to the same Store thread.
    let followup = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_FOLLOW",
            "event": {
                "type": "message", "channel": "C01ALLOW", "channel_type": "channel",
                "user": "U02BOB", "text": "thanks, what about p99?",
                "ts": "1735000200.000020", "thread_ts": "1735000200.000001"
            }
        })))
        .await
        .unwrap();
    let follow_id = match followup {
        InboundOutcome::Ingested {
            node_id,
            store_thread_id,
            created_thread: false,
        } => {
            assert_eq!(store_thread_id, root_id);
            node_id
        }
        other => panic!("expected follow-up in same thread, got {other:?}"),
    };
    let st_e = store.clone();
    let fid_c = follow_id.clone();
    let edges = tokio::task::spawn_blocking(move || {
        st_e.edge_list_kind(Some(&fid_c), None, Some(EDGE_REPLIES_TO))
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].dst, format!("node:{root_id}"));

    let link = bridge
        .get_thread_link(&SlackThreadKey::new(TEAM_ID, "C01ALLOW", "1735000200.000001"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.store_thread_id.as_deref(), Some(root_id.as_str()));
}

#[tokio::test]
async fn fixed_bridge_caller_mode_round_trips_over_real_store_bridge() {
    let mock = MockSlack::start().await;
    let store = new_swarm_store_with_lead(0).await;
    let bridge_calls = Arc::new(AtomicUsize::new(0));
    let st_b = store.clone();
    let calls_b = Arc::clone(&bridge_calls);
    let backend: Arc<dyn StoreBackend> = Arc::new(BridgeStoreBackend::new(Arc::new(
        move |method: &str, params: Value| {
            calls_b.fetch_add(1, Ordering::SeqCst);
            exec_store_bridge_rpc(&st_b, PLUGIN_NAME, None, method, params)
                .map_err(normalize_bridge_rpc_error)
        },
    )));
    let fixed = Caller::from_external(SLACK_STATE_PRINCIPAL).unwrap();
    let bridge = SlackBridge::connect(
        mock.client(),
        backend,
        mock.config(),
        InboundCallerMode::Fixed(fixed),
    )
    .await
    .unwrap();

    // P1.1: ensure_cursor_initialized succeeds through real parse_and_validate_bridge_request.
    let init_seq = bridge.ensure_cursor_initialized().await.unwrap();
    assert_eq!(bridge.ensure_cursor_initialized().await.unwrap(), init_seq);
    assert!(bridge_calls.load(Ordering::SeqCst) >= 3);

    // Inbound DM + follow-up commit under agent:plugin.slack without EmitEvent("message").
    let out = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_FIXED_1",
            "event": {
                "type": "message", "channel": "D01FX", "channel_type": "im",
                "user": "U01ALICE", "text": "ping from oop bridge", "ts": "1735000300.000001"
            }
        })))
        .await
        .unwrap();
    let InboundOutcome::Ingested {
        node_id,
        store_thread_id: root_id,
        created_thread: true,
    } = out
    else {
        panic!("expected Ingested root, got {out:?}");
    };
    let follow = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_FIXED_2",
            "event": {
                "type": "message", "channel": "D01FX", "channel_type": "im",
                "user": "U01ALICE", "text": "follow-up over bridge",
                "ts": "1735000300.000002", "thread_ts": "1735000300.000001"
            }
        })))
        .await
        .unwrap();
    assert!(matches!(
        follow,
        InboundOutcome::Ingested { store_thread_id, created_thread: false, .. }
            if store_thread_id == root_id
    ));
    assert!(lead_wake_node_ids(&store).await.contains(&node_id));

    // P2.1: messages with parent_id pointing at state:* or policy:* must NOT wedge poll_store_once.
    {
        let st = store.clone();
        tokio::task::spawn_blocking(move || {
            let caller = Caller::agent("lead").unwrap();
            let ops = [
                CommitOp::PutNode {
                    id: Some("msg-bad-state-parent".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "text": "points at state node",
                        "author": "agent:lead",
                        "parent_id": "state:agent:other:secret",
                    }),
                },
                CommitOp::PutNode {
                    id: Some("msg-bad-policy-parent".into()),
                    tags: vec!["message".into(), "channel:main".into()],
                    owner: caller.principal.clone(),
                    body: json!({
                        "text": "points at policy node",
                        "author": "agent:lead",
                        "parent_id": "node:policy:rbac",
                    }),
                },
            ];
            st.commit_as(&caller, &[], &ops).unwrap();
        })
        .await
        .unwrap();
    }

    // Outbound reply from agent:lead relays cleanly through BridgeStoreBackend.
    post_agent_reply(&store, "reply-fx-1", &root_id, "pong from lead", &[]).await;
    let delivered = bridge.poll_store_once().await.unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].store_node_id, "reply-fx-1");
    assert_eq!(delivered[0].channel_id, "D01FX");
    assert_eq!(delivered[0].thread_ts, "1735000300.000001");
    assert!(bridge.poll_store_once().await.unwrap().is_empty());

    let st_c = store.clone();
    let (owner, has_msg_ev, sync_ids) = tokio::task::spawn_blocking(move || {
        let n = st_c.node_get(&node_id).unwrap().unwrap();
        let has = st_c
            .events_since(0, None)
            .unwrap()
            .iter()
            .any(|e| e.kind == "message");
        let sync_nodes = st_c
            .node_query(NodeQuery {
                tags: vec![KIND_SLACK_SYNC_STATE.to_string()],
                ..Default::default()
            })
            .unwrap();
        let ids: Vec<String> = sync_nodes.into_iter().map(|n| n.id).collect();
        (n.owner, has, ids)
    })
    .await
    .unwrap();
    assert_eq!(owner, SLACK_STATE_PRINCIPAL);
    assert!(!has_msg_ev);
    assert!(sync_ids.iter().any(|id| id == "slack:cursor"), "{sync_ids:?}");
    assert!(sync_ids.iter().any(|id| id.starts_with("slack:thread:")), "{sync_ids:?}");
    assert!(sync_ids.iter().any(|id| id.starts_with("slack:rev:")), "{sync_ids:?}");
    assert!(sync_ids.iter().any(|id| id.starts_with("slack:sent:")), "{sync_ids:?}");
    assert!(sync_ids.iter().all(|id| id.starts_with(SLACK_STATE_NODE_PREFIX)));

    // P2.1: normalize_bridge_rpc_error prefixes Forbidden once and leaves other codes intact.
    let norm = normalize_bridge_rpc_error(RpcError::new(RpcErrorCode::Forbidden, "blocked"));
    assert_eq!(norm.message, format!("{PERMISSION_DENIED_PREFIX}blocked"));
    assert_eq!(normalize_bridge_rpc_error(norm.clone()).message, norm.message);
    let other = normalize_bridge_rpc_error(RpcError::new(RpcErrorCode::InternalError, "boom"));
    assert_eq!(other.message, "boom");
}

#[tokio::test]
async fn slack_connect_ack_reaction_permanent_error_and_capability_guards() {
    let mock = MockSlack::start().await;
    let store = new_swarm_store_with_lead(0).await;
    let mut cfg = mock.config();
    cfg.ack_reaction = String::new(); // P2.2: empty disables :eyes: reactions
    let bridge = SlackBridge::connect(
        mock.client(),
        store.as_hooked_backend(),
        cfg.clone(),
        InboundCallerMode::HumanPerUser,
    )
    .await
    .unwrap();
    bridge.ensure_cursor_initialized().await.unwrap();

    // P1.2: Slack Connect (is_ext_shared_channel = true) fails closed without sender-team fields,
    // on mixed sender-team fields, and on assistant_thread events.
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_SC_NO_TEAM",
                "is_ext_shared_channel": true,
                "event": {
                    "type": "app_mention", "channel": "C01SHARED",
                    "user": "U01GUEST", "text": "<@U01BOT> hi", "ts": "1735000400.000001"
                }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace)
    );
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_SC_MIXED",
                "is_ext_shared_channel": true,
                "event": {
                    "type": "app_mention", "channel": "C01SHARED",
                    "user": "U01GUEST", "user_team": TEAM_ID, "source_team": "T99EXT",
                    "text": "<@U01BOT> hi", "ts": "1735000400.000002"
                }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace)
    );
    assert_eq!(
        bridge
            .handle_event_callback(parse_cb(json!({
                "team_id": TEAM_ID, "event_id": "Ev_SC_ASST",
                "is_ext_shared_channel": true,
                "event": {
                    "type": "assistant_thread_started",
                    "assistant_thread": {
                        "user_id": "U01GUEST", "channel_id": "D01SC",
                        "thread_ts": "1735000400.000003"
                    }
                }
            })))
            .await
            .unwrap(),
        InboundOutcome::Ignored(IgnoreReason::ExternalWorkspace)
    );

    // Verified same-workspace sender in a Slack Connect channel IS accepted.
    let InboundOutcome::Ingested {
        store_thread_id: archived_root,
        ..
    } = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_SC_OK",
            "is_ext_shared_channel": true,
            "event": {
                "type": "app_mention", "channel": "C01ARCH",
                "user": "U01ALICE", "user_team": TEAM_ID,
                "text": "<@U01BOT> verified", "ts": "1735000400.000004"
            }
        })))
        .await
        .unwrap()
    else {
        panic!("expected verified Slack Connect sender to ingest");
    };

    // When block_external_users = false, unverified Slack Connect sender is allowed.
    cfg.block_external_users = false;
    bridge.update_config(cfg).unwrap();
    let InboundOutcome::Ingested {
        store_thread_id: live_root,
        ..
    } = bridge
        .handle_event_callback(parse_cb(json!({
            "team_id": TEAM_ID, "event_id": "Ev_SC_OPEN",
            "is_ext_shared_channel": true,
            "event": {
                "type": "app_mention", "channel": "C02LIVE",
                "user": "U02GUEST", "text": "<@U01BOT> open", "ts": "1735000400.000005"
            }
        })))
        .await
        .unwrap()
    else {
        panic!("expected ingest when block_external_users = false");
    };

    // P2.5(a): permanent is_archived error on C01ARCH must NOT block C02LIVE or retry later.
    mock.archived_channels
        .lock()
        .unwrap()
        .insert("C01ARCH".to_string());
    post_agent_reply(&store, "reply-arch", &archived_root, "dropped reply", &[]).await;
    post_agent_reply(&store, "reply-live", &live_root, "delivered reply", &[]).await;
    let delivered = bridge.poll_store_once().await.unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].store_node_id, "reply-live");
    assert_eq!(delivered[0].channel_id, "C02LIVE");
    assert!(
        bridge
            .last_error()
            .as_deref()
            .is_some_and(|e| e.contains("is_archived")),
        "expected is_archived recorded, got {:?}",
        bridge.last_error()
    );
    let posts_before = mock.calls_for("chat.postMessage").len();
    assert!(bridge.poll_store_once().await.unwrap().is_empty());
    assert_eq!(mock.calls_for("chat.postMessage").len(), posts_before);

    // P2.2: empty ack_reaction emitted zero reactions.add / reactions.remove calls.
    assert!(mock.calls_for("reactions.add").is_empty());
    assert!(mock.calls_for("reactions.remove").is_empty());

    // P2.5(b): in-proc PluginStoreHost refuses to open Store without granted graph.read/write.
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(s_io);
    let (cr, cw) = tokio::io::split(c_io);
    let secrets = vec![
        ScopedSecretEnv::new("slack:bot", ENV_SLACK_BOT_TOKEN, test_bot_token()).unwrap(),
        ScopedSecretEnv::new("slack:app", ENV_SLACK_APP_TOKEN, test_app_token()).unwrap(),
    ];
    let srv = tokio::spawn(async move {
        run_plugin_io_with_env_secrets_and_host(
            sr,
            sw,
            &BTreeMap::new(),
            secrets,
            Arc::new(impromptu_store::tools::DefaultPluginStoreHost),
        )
        .await
    });
    let peer = RpcPeer::spawn(tokio::io::BufReader::new(cr), cw, RpcRegistry::new());
    let _: Value = peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:lead",
                "granted": [],
                "host": { "store_target": "memory" },
                "config": { "api_base": mock.base_url }
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let last_err = loop {
        let st: Value = peer
            .call(METHOD_SLACK_STATUS, json!({}), None, None)
            .await
            .unwrap();
        if let Some(err) = st["last_error"].as_str() {
            break err.to_string();
        }
        assert!(Instant::now() < deadline, "timed out waiting for last_error: {st}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert!(
        last_err.starts_with(PERMISSION_DENIED_PREFIX) && last_err.contains("graph.read"),
        "unexpected last_error: {last_err}"
    );
    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    peer.close();
    srv.await.unwrap().unwrap();
}

#[test]
fn markdown_to_mrkdwn_and_utf8_fence_safe_chunking() {
    let md = "# Release **Notes**\n\n\
        Hello **bold**, *italic*, ~~old~~, `inline **code**`, and <!channel> & <@U1>.\n\n\
        Links: [Docs | Guide](https://example.com/a?x=1&y=2), [bad](javascript:alert(1)), [data](data:text/html,hi).\n\n\
        > quoted line\n\n\
        - one\n\
        - two\n\n\
        1. first\n\
        2. second\n\n\
        ```rust\n\
        let x = \"**not bold** [no](https://x.test)\";\n\
        if a < b && c > d {}\n\
        ```\n";
    let out = markdown_to_mrkdwn(md);
    assert!(out.contains("*Release Notes*"), "{out}");
    assert!(out.contains("*bold*, _italic_, ~old~, `inline **code**`"), "{out}");
    assert!(out.contains("&lt;!channel&gt; &amp; &lt;@U1&gt;"), "{out}");
    assert!(!out.contains("<!channel>"), "{out}");
    assert!(out.contains("<https://example.com/a?x=1&amp;y=2|Docs ¦ Guide>"), "{out}");
    assert!(!out.contains("javascript:"), "{out}");
    assert!(!out.contains("data:text/html"), "{out}");
    assert!(out.contains("> quoted line"), "{out}");
    assert!(out.contains("• one\n• two"), "{out}");
    assert!(out.contains("1. first\n2. second"), "{out}");
    // P3.1: nested image inside link does not emit nested `<...>` Slack markup.
    assert_eq!(
        markdown_to_mrkdwn("[![alt](https://a.test/img.png)](https://b.test)"),
        "<https://b.test|alt>"
    );
    assert!(
        out.contains("```\nlet x = \"**not bold** [no](https://x.test)\";\nif a &lt; b &amp;&amp; c &gt; d {}\n```"),
        "{out}"
    );

    // UTF-8 multi-byte / emoji chunking never panics and stays strictly <= max_chars.
    let emoji = "🚀日本語テスト".repeat(60);
    let chunks = chunk_mrkdwn(&emoji, 50);
    assert!(chunks.len() > 1);
    for c in &chunks {
        assert!(c.chars().count() <= 50);
    }
    assert_eq!(chunks.concat(), emoji);

    // Fenced code block split closes and reopens ``` cleanly in every chunk.
    let mut code = String::from("```\n");
    for i in 0..25 {
        code.push_str(&format!("line_{i:02} = compute_value({i});\n"));
    }
    code.push_str("```");
    let code_chunks = chunk_mrkdwn(&code, 120);
    assert!(code_chunks.len() >= 5);
    for c in &code_chunks {
        assert!(c.chars().count() <= 120, "chunk too long: {}", c.chars().count());
        assert!(c.starts_with("```\n"), "missing opening fence: {c:?}");
        assert!(c.ends_with("```"), "missing closing fence: {c:?}");
        assert_ne!(c, "```\n```", "empty fence chunk emitted");
    }
}

#[tokio::test]
async fn config_redaction_client_guards_and_manifests() {
    // Plaintext secrets in config are rejected fail-closed.
    for key in ["bot_token", "app_token", "signing_secret"] {
        let err = SlackConfig::from_value(&json!({ key: "nope" })).unwrap_err();
        assert!(err.contains("forbidden"), "{key}: {err}");
    }
    // P2.2 & P2.3: ack_reaction accepts "" (TOML-friendly disable) and rejects bad names;
    // events_path rejects axum route-template characters.
    assert_eq!(
        SlackConfig::from_value(&json!({ "ack_reaction": "" }))
            .unwrap()
            .ack_reaction,
        ""
    );
    for bad_rx in [":eyes:", "   ", "eyes "] {
        assert!(SlackConfig::from_value(&json!({ "ack_reaction": bad_rx })).is_err(), "{bad_rx}");
    }
    for bad_path in ["/slack/{bad", "/slack/a}", "/slack/:id", "/slack/*"] {
        assert!(
            SlackConfig::from_value(&json!({ "events_path": bad_path })).is_err(),
            "{bad_path}"
        );
    }

    let tmp = tempfile::tempdir().unwrap();
    let cfg_file = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_file,
        "[plugins.slack]\nenabled = true\ngrant_manifest = true\ntarget_agent = \"agent:triage\"\n\
         allowed_channels = [\"C01ONLY\"]\nallowed_users = [\"U01ONLY\"]\nack_reaction = \"\"\n",
    )
    .unwrap();
    let loaded = SlackConfig::load_merged(Some(&cfg_file), None).unwrap();
    assert_eq!(loaded.target_agent, "agent:triage");
    assert_eq!(loaded.ack_reaction, "");
    // P2.4: policy-only hello_cfg must NOT reset config.toml allowlists/settings to defaults.
    let preserved = SlackConfig::load_merged(
        Some(&cfg_file),
        Some(&json!({ "enabled": true, "grant_manifest": true })),
    )
    .unwrap();
    assert_eq!(preserved.target_agent, "agent:triage");
    assert_eq!(preserved.allowed_channels, vec!["C01ONLY"]);
    assert_eq!(preserved.allowed_users, vec!["U01ONLY"]);
    assert!(preserved.block_external_users);
    assert_eq!(preserved.ack_reaction, "");
    assert!(SlackConfig::load_merged(Some(&cfg_file), Some(&json!("not-an-object"))).is_err());

    // URL scheme guards.
    assert!(validate_api_base("https://slack.com/api/").is_ok());
    assert!(validate_api_base("http://127.0.0.1:9999/api").is_ok());
    assert!(validate_api_base("http://slack.com/api").is_err());
    assert!(validate_api_base("https://user:pass@slack.com/api").is_err());
    assert!(validate_ws_url("wss://wss-primary.slack.com/link/?ticket=abc").is_ok());
    assert!(validate_ws_url("ws://127.0.0.1:9999/link").is_ok());
    assert!(validate_ws_url("ws://wss-primary.slack.com/link").is_err());

    // Redaction covers xoxb-, xapp-, xoxe*, and ticket= query params while leaving xapp-... intact.
    let rot_bot = ["xoxe.xoxb", "-1-rotbotsecret"].concat();
    let rot_user = ["xoxe.xoxp", "-1-rotusersecret"].concat();
    let rot_ref = ["xoxe", "-1-rotrefreshsecret"].concat();
    let raw = format!(
        "bot={} app={} rb={rot_bot} ru={rot_user} rr={rot_ref} url=wss://slack.com/link?ticket=TOPSECRET&app_id=A1 hint=xapp-...",
        test_bot_token(),
        test_app_token()
    );
    let scrubbed = redact_slack_text(&raw);
    assert!(!scrubbed.contains(&test_bot_token()));
    assert!(!scrubbed.contains(&test_app_token()));
    assert!(!scrubbed.contains("xoxe"), "{scrubbed}");
    assert!(!scrubbed.contains("rotbotsecret") && !scrubbed.contains("rotusersecret") && !scrubbed.contains("rotrefreshsecret"));
    assert!(!scrubbed.contains("TOPSECRET"));
    assert!(scrubbed.contains("app_id=A1"));
    assert!(scrubbed.contains("hint=xapp-..."));

    // Credentials transport validation.
    let bot_only = SlackCredentials::new(Some(&test_bot_token()), None, None);
    assert!(bot_only.validate_for_transport(SlackTransport::SocketMode).is_err());
    assert!(bot_only.validate_for_transport(SlackTransport::EventsApi).is_err());
    assert!(!format!("{bot_only:?}").contains(&test_bot_token()));

    // Client guards: HTTP 200 ok=false fails, redirect blocked, 429 retried.
    let mock = MockSlack::start().await;
    let client = mock.client();
    mock.auth_fail.store(true, Ordering::SeqCst);
    let err = client.auth_test().await.unwrap_err();
    assert!(err.is_auth_error());
    assert_eq!(err.api_code(), Some("invalid_auth"));
    mock.auth_fail.store(false, Ordering::SeqCst);

    mock.redirect_auth.store(true, Ordering::SeqCst);
    assert!(matches!(
        client.auth_test().await.unwrap_err(),
        SlackApiError::Http { status: 302, .. }
    ));

    mock.rate_limit_once.store(true, Ordering::SeqCst);
    let ident = client.auth_test().await.unwrap();
    assert_eq!(ident.user_id, BOT_USER_ID);

    // Pure helpers: DedupCache eviction, strip_bot_mention, derive_thread_title.
    let mut cache = DedupCache::new(2);
    assert!(cache.insert("a".into()));
    assert!(cache.insert("b".into()));
    assert!(!cache.insert("a".into()));
    assert!(cache.insert("c".into()));
    assert!(cache.insert("a".into()));
    assert_eq!(strip_bot_mention("hey <@U01BOT|imp> run it", "U01BOT"), "hey run it");
    assert_eq!(derive_thread_title("   \n  "), None);
    let long_title = derive_thread_title(&"word ".repeat(40)).unwrap();
    assert!(long_title.chars().count() <= 80 && long_title.ends_with('…'));

    // manifest.yaml matches Slack's agent_view schema and exact required scopes/events.
    let manifest: serde_yaml::Value = serde_yaml::from_str(SLACK_MANIFEST_YAML).unwrap();
    assert_eq!(manifest["settings"]["socket_mode_enabled"].as_bool(), Some(true));
    assert!(manifest["features"].get("assistant_view").is_none());
    let agent_desc = manifest["features"]["agent_view"]["agent_description"]
        .as_str()
        .unwrap();
    assert!(!agent_desc.is_empty() && agent_desc.chars().count() <= 300);
    let scopes: BTreeSet<&str> = manifest["oauth_config"]["scopes"]["bot"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        scopes,
        BTreeSet::from([
            "assistant:write",
            "app_mentions:read",
            "chat:write",
            "im:history",
            "im:read",
            "im:write",
            "channels:history",
            "groups:history",
            "reactions:write",
        ])
    );
    let bot_events: BTreeSet<&str> = manifest["settings"]["event_subscriptions"]["bot_events"]
        .as_sequence()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        bot_events,
        BTreeSet::from([
            "assistant_thread_started",
            "assistant_thread_context_changed",
            "app_mention",
            "message.im",
            "message.channels",
            "message.groups",
        ])
    );

    // plugin.toml parses cleanly with declarative [setup] secrets and zero plaintext token keys.
    let pm: PluginManifest = toml::from_str(SLACK_PLUGIN_TOML).unwrap();
    assert_eq!(pm.name.as_deref(), Some("slack"));
    assert_eq!(pm.default_enabled, Some(false));
    let setup = pm.setup.expect("[setup] declared");
    let keys: Vec<&str> = setup.secrets.iter().map(|s| s.key.as_str()).collect();
    assert_eq!(
        keys,
        vec!["SLACK_BOT_TOKEN", "SLACK_APP_TOKEN", "SLACK_SIGNING_SECRET"]
    );
}
