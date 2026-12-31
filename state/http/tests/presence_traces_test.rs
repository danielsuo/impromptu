//! Step 7 (`specs/multiplayer-and-durable-turns.md` §6.2 & §6.4) behavioral tests for
//! short-TTL ephemeral presence over `/api/v1/traces` and `/api/v1/traces/stream`.

use impromptu_store::{
    CommitOp, MemoryBackend, ReadAuthContext, ReadAuthorizer, StoreBackend, StoreEvent, StoreRead,
    StoreReadFn, StoreReadResult, OMITTED_ACTOR,
};
use impromptu_store_http::{
    AuthScope, DeviceAuthStore, DigestTokenAuthBackend, Principal, StoreHttpServer, TokenGrant,
    TraceConfig,
};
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

fn setup_multi_human_auth(dir: &TempDir) -> (Arc<DigestTokenAuthBackend>, DeviceAuthStore) {
    let dev = DeviceAuthStore::open(dir.path()).expect("open device_auth");
    let op = Arc::new(DigestTokenAuthBackend::new(dev.instance_id()));
    op.insert(
        "bob-tok",
        TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    op.insert(
        "alice-tok",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    op.insert(
        "carol-tok",
        TokenGrant::bearer(Principal::parse("human:carol").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    (op, dev)
}

struct PrivateScopeAuthorizer {
    denied_for_bob: Mutex<HashSet<String>>,
}

impl PrivateScopeAuthorizer {
    fn new() -> Self {
        Self {
            denied_for_bob: Mutex::new(HashSet::new()),
        }
    }

    fn deny_for_bob(&self, id: &str) {
        self.denied_for_bob.lock().unwrap().insert(id.to_string());
    }
}

impl ReadAuthorizer for PrivateScopeAuthorizer {
    fn name(&self) -> &str {
        "private_scope_authorizer"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &impromptu_store::Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(!(ctx.principal == "human:bob" && self.denied_for_bob.lock().unwrap().contains(&node.id)))
    }

    fn can_read_event(
        &self,
        ctx: &ReadAuthContext,
        event: &StoreEvent,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        Ok(!(ctx.principal == "human:bob"
            && self.denied_for_bob.lock().unwrap().contains(&event.target)))
    }
}

async fn read_sse_until(resp: &mut reqwest::Response, needle: &str, timeout: Duration) -> String {
    let mut buf = String::new();
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline && !buf.contains(needle) {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(150), resp.chunk()).await
        {
            buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    buf
}

#[tokio::test]
async fn presence_never_increments_events_seq() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_multi_human_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .trace_config(TraceConfig {
            max_entries: 1_000,
            max_bytes: 2 * 1024 * 1024,
            ttl_ms: 30_000,
        })
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("scope:shared-canvas".into()),
                tags: vec!["channel".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "title": "Shared Canvas" }),
            }],
        )
        .unwrap();
    let StoreReadResult::SyncMeta(meta_before) = backend.read(StoreRead::SyncMeta).unwrap() else {
        panic!("expected SyncMeta");
    };
    let seq_before = meta_before.head_seq;

    // Open SSE stream filtered strictly to `kinds=widget.presence`.
    let mut stream_resp = http
        .get(format!(
            "{base}/api/v1/traces/stream?since=0&kinds=widget.presence"
        ))
        .bearer_auth("alice-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(stream_resp.status(), StatusCode::OK);

    // Post a non-presence trace with full 30s TTL first so we also prove mixed-TTL expiry.
    let non_presence = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("bob-tok")
        .json(&json!({
            "entries": [{
                "kind": "tool.call",
                "scope_node_id": "scope:shared-canvas",
                "payload": { "tool": "read_file" }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(non_presence.status(), StatusCode::CREATED);

    // Publish 500 `widget.presence` heartbeats across 3 humans (in batches across all 3 callers).
    // Include ttl_ms clamping checks (200 -> 1_000ms min, 999_999 -> 30_000ms cfg max).
    let tokens = [
        ("alice-tok", "human:alice"),
        ("bob-tok", "human:bob"),
        ("carol-tok", "human:carol"),
    ];
    let mut posted = 0usize;
    let mut batch_idx = 0usize;
    while posted < 500 {
        let count = (500 - posted).min(25);
        let (tok, principal) = tokens[batch_idx % tokens.len()];
        let mut entries = Vec::with_capacity(count);
        for j in 0..count {
            let idx = posted + j;
            entries.push(json!({
                "kind": "widget.presence",
                "agent_id": principal,
                "scope_node_id": "scope:shared-canvas",
                "ttl_ms": if idx < 490 { 300 } else { 999_999 },
                "payload": {
                    "state": "active",
                    "widget_id": "canvas_1",
                    "device_id": format!("dev-{}", batch_idx % 3),
                    "seq_epoch": idx,
                    "cursor": { "x": idx % 800, "y": idx % 600 }
                }
            }));
        }
        let resp = http
            .post(format!("{base}/api/v1/traces"))
            .bearer_auth(tok)
            .json(&json!({ "entries": entries }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        posted += count;
        batch_idx += 1;
    }
    assert_eq!(posted, 500);

    // Store events.seq MUST be unchanged (delta == 0).
    let StoreReadResult::SyncMeta(meta_after) = backend.read(StoreRead::SyncMeta).unwrap() else {
        panic!("expected SyncMeta");
    };
    assert_eq!(
        meta_after.head_seq, seq_before,
        "presence heartbeats must NEVER increment Store events.seq"
    );

    // Filtered SSE stream delivers `widget.presence` without `tool.call` noise.
    let sse_text = read_sse_until(&mut stream_resp, "canvas_1", Duration::from_secs(2)).await;
    assert!(sse_text.contains("widget.presence"), "sse: {sse_text}");
    assert!(
        !sse_text.contains("tool.call"),
        "kinds=widget.presence must filter out non-presence traces: {sse_text}"
    );

    // GET /api/v1/traces?kinds=widget.presence returns presence entries and ttl_ms clamped cleanly.
    let fetched: Value = http
        .get(format!(
            "{base}/api/v1/traces?since=0&kinds=widget.presence&limit=500"
        ))
        .bearer_auth("carol-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = fetched["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 500);
    assert!(entries.iter().all(|e| e["kind"] == "widget.presence"));
    let first_ttl = entries[0]["expires_at_ms"].as_i64().unwrap()
        - entries[0]["created_at_ms"].as_i64().unwrap();
    assert_eq!(first_ttl, 1_000, "ttl_ms=300 must clamp to MIN_TRACE_TTL_MS=1000");
    let last_ttl = entries[499]["expires_at_ms"].as_i64().unwrap()
        - entries[499]["created_at_ms"].as_i64().unwrap();
    assert_eq!(last_ttl, 30_000, "ttl_ms=999_999 must clamp to cfg.ttl_ms=30_000");

    // Wait > 1s: the 490 short-TTL (1_000ms) presence entries auto-expire even though
    // the long-TTL (30_000ms) `tool.call` entry at seq 1 is ahead of them in the ring!
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    let after_ttl: Value = http
        .get(format!(
            "{base}/api/v1/traces?since=0&kinds=widget.presence&limit=500"
        ))
        .bearer_auth("carol-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remaining = after_ttl["entries"].as_array().unwrap();
    assert_eq!(
        remaining.len(),
        10,
        "expired short-TTL presence entries must auto-expire while 10 long-TTL entries remain"
    );

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn presence_respects_scope_acl_and_no_spoof() {
    let dir = TempDir::new().unwrap();
    let (op, dev) = setup_multi_human_auth(&dir);
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let authz = Arc::new(PrivateScopeAuthorizer::new());
    authz.deny_for_bob("scope:alice-private");

    let server = StoreHttpServer::builder(Arc::clone(&backend))
        .auth_backend(op)
        .device_auth(dev)
        .read_authorizer(authz)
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
                    id: Some("scope:alice-private".into()),
                    tags: vec!["channel".into(), "visibility:private".into()],
                    owner: "human:alice".into(),
                    body: json!({ "title": "Alice Private" }),
                },
                CommitOp::PutNode {
                    id: Some("scope:public".into()),
                    tags: vec!["channel".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({ "title": "Public" }),
                },
            ],
        )
        .unwrap();

    // 1. Even an Owner (`human:bob`) CANNOT spoof `agent_id` (neither full nor colon-less).
    for spoof_id in ["human:alice", "alice", "bob", "agent:w1"] {
        for kind in ["widget.presence", "session.here"] {
            let resp = http
                .post(format!("{base}/api/v1/traces"))
                .bearer_auth("bob-tok")
                .json(&json!({
                    "entries": [{
                        "kind": kind,
                        "agent_id": spoof_id,
                        "scope_node_id": "scope:public",
                        "ttl_ms": 30_000,
                        "payload": { "state": "active", "device_id": "d-bob", "seq_epoch": 1 }
                    }]
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::FORBIDDEN,
                "Owner bob spoofing agent_id={spoof_id} on {kind} must fail with 403"
            );
        }
    }

    // 2. Owner bob posting with matching principal or omitted agent_id succeeds on public scope.
    let ok_bob = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("bob-tok")
        .json(&json!({
            "entries": [{
                "kind": "session.here",
                "scope_node_id": "scope:public",
                "ttl_ms": 30_000,
                "payload": { "state": "active", "device_id": "d-bob", "seq_epoch": 2 }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_bob.status(), StatusCode::CREATED);

    // 3. Even Owner bob CANNOT post or read presence scoped to an unreadable private node.
    let bob_post_priv = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("bob-tok")
        .json(&json!({
            "entries": [{
                "kind": "widget.presence",
                "scope_node_id": "scope:alice-private",
                "ttl_ms": 30_000,
                "payload": { "state": "active", "device_id": "d-bob", "seq_epoch": 3 }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_post_priv.status(), StatusCode::FORBIDDEN);

    // Alice can post to her own private scope.
    let alice_post_priv = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("alice-tok")
        .json(&json!({
            "entries": [{
                "kind": "widget.presence",
                "agent_id": "human:alice",
                "scope_node_id": "scope:alice-private",
                "ttl_ms": 30_000,
                "payload": { "state": "typing", "device_id": "d-alice", "seq_epoch": 1 }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_post_priv.status(), StatusCode::CREATED);

    // Bob querying GET or stream scoped to `scope:alice-private` fails closed with 403.
    let bob_get_priv = http
        .get(format!(
            "{base}/api/v1/traces?since=0&kinds=widget.presence&scope_node_id=scope:alice-private"
        ))
        .bearer_auth("bob-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_get_priv.status(), StatusCode::FORBIDDEN);

    let bob_stream_priv = http
        .get(format!(
            "{base}/api/v1/traces/stream?since=0&kinds=widget.presence&scope_node_id=scope:alice-private"
        ))
        .bearer_auth("bob-tok")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_stream_priv.status(), StatusCode::FORBIDDEN);

    // Unfiltered GET as bob omits Alice's private-scope presence.
    let bob_all: Value = http
        .get(format!("{base}/api/v1/traces?since=0&kinds=widget.presence,session.here"))
        .bearer_auth("bob-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_entries = bob_all["entries"].as_array().unwrap();
    assert_eq!(bob_entries.len(), 1);
    assert_eq!(bob_entries[0]["scope_node_id"], "scope:public");
    assert_eq!(bob_entries[0]["agent_id"], "human:bob");

    // Alice reads her own private-scope presence cleanly.
    let alice_priv: Value = http
        .get(format!(
            "{base}/api/v1/traces?since=0&kinds=widget.presence&scope_node_id=scope:alice-private"
        ))
        .bearer_auth("alice-tok")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_priv["entries"].as_array().unwrap().len(), 1);

    // 4. Presence payload > 4 KiB and prototype keys fail closed.
    let oversized = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("alice-tok")
        .json(&json!({
            "entries": [{
                "kind": "widget.presence",
                "scope_node_id": "scope:public",
                "payload": { "state": "active", "device_id": "d-a", "seq_epoch": 1, "blob": "x".repeat(4200) }
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let proto_payload: Value =
        serde_json::from_str(r#"{"entries":[{"kind":"widget.presence","payload":{"__proto__":{"admin":true}}}]}"#)
            .unwrap();
    let proto_resp = http
        .post(format!("{base}/api/v1/traces"))
        .bearer_auth("alice-tok")
        .json(&proto_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(proto_resp.status(), StatusCode::BAD_REQUEST);

    handle.shutdown().await.unwrap();
}
