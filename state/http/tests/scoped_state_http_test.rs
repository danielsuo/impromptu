//! End-to-end HTTP/SSE and `HttpStoreBackend` integration tests for Scoped
//! State (`ScopeToken` `st1.*` transport, owner-only control-plane endpoints,
//! instant SSE teardown on epoch bump/expiry, anti-forgery/anti-escalation,
//! token redaction, and owner-protected `policy:scope:<scope_id>:<pkg>` nodes).

use impromptu_core::state::{sha256_hex_json, StoreSyncMeta};
use impromptu_store::{
    compute_commit_request_hash, epoch_now_ms, mint_scope_token, stamp_ops_for_caller, Caller,
    ClockFn, ColSpec, ColType, CommitOp, EventQuery, Filter, Handle, IncomingTreeQuery,
    MemoryBackend, Node, OrderBy, Precondition, ReadAuthContext, ReadAuthorizer, ScopeTokenClaims,
    SqlVal, Store, StoreBackend, StoreRead, StoreReadFn, StoreReadResult, StoreServerAuth,
    TableQuery, TableSpec, TaggedPageQuery, OMITTED_ACTOR,
};
use impromptu_store_http::{
    format_weak_etag, parse_weak_etag, AuthScope, BearerToken, CommitRequest,
    DigestTokenAuthBackend, EventsPageQuery, HelloResponse, HttpStoreBackend,
    HttpStoreClientConfig, HttpStoreError, HttpWatchOptions, IncomingTreesQuery,
    LeaseAcquireRequest, Principal, QueryRequest, ReadProjectionOpts, ReadRequest,
    ReconnectBackoff, ScopeDescriptorResponse, ScopeTokenResponse, SseMessage, StoreHttpHandle,
    StoreHttpServer, TokenGrant, SCOPED_STATE_CAPABILITY, SCOPE_TOKEN_HEADER,
};
use reqwest::{header, Client, Response, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

const BASE_NOW_MS: i64 = 1_700_000_000_000;
const TTL_MS: i64 = 60_000;
const SECRET_A: [u8; 32] = [0x5a; 32];
const SECRET_B: [u8; 32] = [0x9c; 32];

const ALICE_TOKEN: &str = "tok-alice-owner";
const BOB_TOKEN: &str = "tok-bob-owner";
const PEER_HUMAN_TOKEN: &str = "tok-carol-peer";
const RO_HUMAN_TOKEN: &str = "tok-dave-ro";
const AGENT_W1_TOKEN: &str = "tok-agent-w1";
const AGENT_W1_RO_TOKEN: &str = "tok-agent-w1-ro";
const AGENT_W2_TOKEN: &str = "tok-agent-w2";

#[derive(Debug)]
struct SseFrame {
    event: String,
    data: Value,
}

struct SseReader {
    resp: Response,
    buf: String,
}

impl SseReader {
    fn new(resp: Response) -> Self {
        Self {
            resp,
            buf: String::new(),
        }
    }

    async fn next_frame_within(&mut self, timeout: Duration) -> Option<SseFrame> {
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(pos) = self.buf.find("\n\n") {
                    let raw = self.buf[..pos].to_string();
                    self.buf.drain(..pos + 2);
                    let mut event = String::from("message");
                    let mut data = String::new();
                    for line in raw.lines() {
                        if let Some(v) = line.strip_prefix("event:") {
                            event = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("data:") {
                            data.push_str(v.trim());
                        }
                    }
                    if data.is_empty() {
                        continue;
                    }
                    return Some(SseFrame {
                        event,
                        data: serde_json::from_str(&data).expect("sse json"),
                    });
                }
                let chunk = self.resp.chunk().await.expect("sse chunk")?;
                let text = String::from_utf8(chunk.to_vec()).expect("sse utf8");
                self.buf.push_str(&text.replace("\r\n", "\n"));
            }
        })
        .await
        .expect("sse timeout")
    }

    async fn next_frame(&mut self) -> Option<SseFrame> {
        self.next_frame_within(Duration::from_secs(5)).await
    }
}

fn http_client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

fn make_auth(clock: Option<ClockFn>) -> Arc<DigestTokenAuthBackend> {
    let mut auth = DigestTokenAuthBackend::new("inst_scoped_state_test");
    if let Some(clk) = clock {
        auth = auth.with_clock(clk);
    }
    for (tok, who, scope) in [
        (ALICE_TOKEN, "human:alice", AuthScope::Owner),
        (BOB_TOKEN, "human:bob", AuthScope::Owner),
        (PEER_HUMAN_TOKEN, "human:carol", AuthScope::Peer),
        (RO_HUMAN_TOKEN, "human:dave", AuthScope::ReadOnly),
        (AGENT_W1_TOKEN, "agent:w1", AuthScope::Peer),
        (AGENT_W1_RO_TOKEN, "agent:w1", AuthScope::ReadOnly),
        (AGENT_W2_TOKEN, "agent:w2", AuthScope::Peer),
    ] {
        auth.insert(
            tok,
            TokenGrant::bearer(Principal::parse(who).expect("principal"), scope),
        )
        .expect("insert grant");
    }
    Arc::new(auth)
}

struct Fixture {
    handle: StoreHttpHandle,
    store: Store,
    store_uid: String,
    now: Arc<AtomicI64>,
    client: Client,
}

impl Fixture {
    async fn start() -> Self {
        Self::start_with_opts("", None).await
    }

    async fn start_with_opts(base_path: &str, authorizer: Option<Arc<dyn ReadAuthorizer>>) -> Self {
        let now = Arc::new(AtomicI64::new(BASE_NOW_MS));
        let now_ref = Arc::clone(&now);
        let clock: ClockFn = Arc::new(move || now_ref.load(Ordering::SeqCst));
        let backend = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock)));
    impromptu_store::seed_store_owner(backend.as_ref(), "human:alice").unwrap();
        let store = Store::from_backend(backend);
        store.seed_owner("human:alice").expect("seed alice");
        store.seed_owner("human:bob").expect("seed bob");
        store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text("human:carol".into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text("human:carol".into())),
                        ("external_iss".into(), SqlVal::Null),
                        ("external_sub".into(), SqlVal::Null),
                        ("role".into(), SqlVal::Text("member".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("invited_by".into(), SqlVal::Text("store".into())),
                        ("joined_at_ms".into(), SqlVal::Int(BASE_NOW_MS)),
                        ("updated_at_ms".into(), SqlVal::Int(BASE_NOW_MS)),
                    ]),
                    actor: "store".into(),
                    silent: false,
                }],
            )
            .expect("seed carol");
        let store_uid = store.sync_meta().expect("sync_meta").store_uid;
        let mut builder = StoreHttpServer::from_store(store.clone())
            .auth_backend(make_auth(Some(Arc::clone(&clock))))
            .auth_clock(clock)
            .scope_token_secret(SECRET_A)
            .cors_origin("https://app.example.test")
            .sse_heartbeat_interval(Duration::from_secs(60))
            .sse_revocation_poll_interval(Duration::from_secs(60));
        if !base_path.is_empty() {
            builder = builder.base_path(base_path);
        }
        if let Some(authz) = authorizer {
            builder = builder.read_authorizer(authz);
        }
        let server = builder.build().expect("build server");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let handle = server.spawn(listener).expect("spawn");
        Self {
            handle,
            store,
            store_uid,
            now,
            client: http_client(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.handle.base_url())
    }

    async fn create_scope(&self, bearer: &str, scope_id: &str) -> ScopeDescriptorResponse {
        let resp = self
            .client
            .post(self.url("/api/v1/scopes"))
            .bearer_auth(bearer)
            .json(&json!({ "scope_id": scope_id }))
            .send()
            .await
            .expect("create scope");
        assert_eq!(resp.status(), StatusCode::CREATED, "create {scope_id}");
        resp.json().await.expect("descriptor json")
    }

    async fn mint_token(
        &self,
        bearer: &str,
        actor: &str,
        read: &[&str],
        write: &[&str],
        expires_at_ms: i64,
    ) -> ScopeTokenResponse {
        let resp = self
            .client
            .post(self.url("/api/v1/scope-tokens"))
            .bearer_auth(bearer)
            .json(&json!({
                "actor": actor,
                "read_scopes": read,
                "write_scopes": write,
                "expires_at_ms": expires_at_ms,
            }))
            .send()
            .await
            .expect("mint token");
        assert_eq!(resp.status(), StatusCode::OK, "mint token for {actor}");
        resp.json().await.expect("token json")
    }

    async fn commit_bearer(&self, bearer: &str, req: &CommitRequest) -> Response {
        self.client
            .post(self.url("/api/v1/commit"))
            .bearer_auth(bearer)
            .json(req)
            .send()
            .await
            .expect("commit")
    }

    async fn read_node_bearer(
        &self,
        bearer: &str,
        id: &str,
    ) -> (StatusCode, Option<String>, Value) {
        let req = ReadRequest::Read {
            read: StoreRead::Node { id: id.to_string() },
            opts: ReadProjectionOpts::default(),
        };
        let resp = self
            .client
            .post(self.url("/api/v1/read"))
            .bearer_auth(bearer)
            .json(&req)
            .send()
            .await
            .expect("read node");
        let status = resp.status();
        let etag = resp
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let body: Value = resp.json().await.expect("read json");
        (status, etag, body)
    }
}

fn put_node_req(id: &str, tags: &[&str], body: Value) -> CommitRequest {
    CommitRequest {
        ops: vec![CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: OMITTED_ACTOR.to_string(),
            body,
        }],
        ..Default::default()
    }
}

fn items_table_spec() -> TableSpec {
    TableSpec::new(
        "scoped_items",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
            ColSpec::new("label", ColType::Text),
        ],
    )
    .with_versioned(true)
}

fn decode_read_result(body: &Value) -> StoreReadResult {
    serde_json::from_value(body["result"].clone()).expect("decode StoreReadResult")
}

#[tokio::test]
async fn unscoped_compat_discovery_cors_and_query_token_rejection() {
    let fx = Fixture::start().await;

    let hello: HelloResponse = fx
        .client
        .get(fx.url("/api/hello"))
        .send()
        .await
        .expect("hello")
        .json()
        .await
        .expect("hello json");
    assert!(hello
        .capabilities
        .contains(&SCOPED_STATE_CAPABILITY.to_string()));

    // CORS preflight permits x-impromptu-scope-token.
    let preflight = fx
        .client
        .request(reqwest::Method::OPTIONS, fx.url("/api/v1/read"))
        .header(header::ORIGIN, "https://app.example.test")
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(
            header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization, content-type, x-impromptu-scope-token",
        )
        .send()
        .await
        .expect("preflight");
    assert_eq!(preflight.status(), StatusCode::NO_CONTENT);
    let allow_hdrs = preflight
        .headers()
        .get(header::ACCESS_CONTROL_ALLOW_HEADERS)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(allow_hdrs.contains(SCOPE_TOKEN_HEADER));

    // Unscoped commit keeps existing behavior: no scope_id tag or body field added.
    let resp = fx
        .commit_bearer(
            AGENT_W1_TOKEN,
            &put_node_req("note:plain", &["note"], json!({ "msg": "hi" })),
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let read_resp = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(AGENT_W1_TOKEN)
        .json(&ReadRequest::Read {
            read: StoreRead::Node {
                id: "note:plain".into(),
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("read");
    assert_eq!(read_resp.status(), StatusCode::OK);
    let vary = read_resp
        .headers()
        .get(header::VARY)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(vary.contains(SCOPE_TOKEN_HEADER));
    let body: Value = read_resp.json().await.expect("json");
    let StoreReadResult::Node(Some(node)) = decode_read_result(&body) else {
        panic!("expected note:plain, got {body}");
    };
    assert_eq!(node.tags, vec!["note".to_string()]);
    assert_eq!(node.body, json!({ "msg": "hi" }));

    // Query-string scope_token is always rejected with 401.
    let q_resp = fx
        .client
        .get(fx.url("/api/auth/status?scope_token=st1.abc.def"))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .expect("query token");
    assert_eq!(q_resp.status(), StatusCode::UNAUTHORIZED);

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scope_token_transport_modes_and_isolation_across_http_routes() {
    /// Server-wide authorizer that consults a default-scope flag node to ensure
    /// RBAC checks still see default-scope metadata when a ScopeToken excludes
    /// `"default"`.
    struct DefaultFlagAuthorizer;
    impl ReadAuthorizer for DefaultFlagAuthorizer {
        fn name(&self) -> &str {
            "default-flag"
        }
        fn can_read_node(
            &self,
            _ctx: &ReadAuthContext,
            node: &Node,
            read: Option<&StoreReadFn<'_>>,
        ) -> Result<bool, String> {
            if !node.has_tag("guarded") {
                return Ok(true);
            }
            let Some(read_fn) = read else {
                return Ok(false);
            };
            match read_fn(StoreRead::Node {
                id: "cfg:allow_guarded".into(),
            })? {
                StoreReadResult::Node(Some(cfg)) => {
                    Ok(cfg.body.get("allow").and_then(Value::as_bool) == Some(true))
                }
                _ => Ok(false),
            }
        }
    }

    let fx = Fixture::start_with_opts("/sub", Some(Arc::new(DefaultFlagAuthorizer))).await;
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;

    // Seed default-scope config flag + scoped nodes, edges, and table rows.
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("cfg:allow_guarded", &["cfg"], json!({ "allow": true })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &CommitRequest {
                ops: vec![
                    CommitOp::PutNode {
                        id: Some("n:a-root".into()),
                        tags: vec!["item".into(), "guarded".into(), "scope_id:proj-a".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": "a" }),
                    },
                    CommitOp::PutNode {
                        id: Some("n:a-child".into()),
                        tags: vec!["item".into(), "scope_id:proj-a".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": "ac" }),
                    },
                    CommitOp::PutNode {
                        id: Some("n:b-root".into()),
                        tags: vec!["item".into(), "secret-b".into(), "scope_id:proj-b".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": "b" }),
                    },
                    CommitOp::PutNode {
                        id: Some("n:b-child".into()),
                        tags: vec!["item".into(), "scope_id:proj-b".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": "bc" }),
                    },
                    CommitOp::PutEdge {
                        src: "n:a-child".into(),
                        dst: Handle::Node("n:a-root".into()),
                        kind: Some("reply".into()),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::PutEdge {
                        src: "n:b-child".into(),
                        dst: Handle::Node("n:a-root".into()),
                        kind: Some("reply".into()),
                        actor: OMITTED_ACTOR.into(),
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::OK
    );

    let spec = items_table_spec();
    fx.store.ensure_table_spec(&spec).expect("ensure table");
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &CommitRequest {
                ops: vec![
                    CommitOp::TablePut {
                        table: "scoped_items".into(),
                        pk: SqlVal::Text("r-a".into()),
                        values: BTreeMap::from([
                            ("id".into(), SqlVal::Text("r-a".into())),
                            ("scope_id".into(), SqlVal::Text("proj-a".into())),
                            ("label".into(), SqlVal::Text("alpha".into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                    CommitOp::TablePut {
                        table: "scoped_items".into(),
                        pk: SqlVal::Text("r-b".into()),
                        values: BTreeMap::from([
                            ("id".into(), SqlVal::Text("r-b".into())),
                            ("scope_id".into(), SqlVal::Text("proj-b".into())),
                            ("label".into(), SqlVal::Text("beta".into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::OK
    );

    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_a_ro = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &[],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_b = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-b"],
            &["proj-b"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_alice = fx
        .mint_token(
            ALICE_TOKEN,
            "human:alice",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    // 1. All 3 transport modes succeed: standalone Bearer, standalone header, paired.
    for req in [
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(&tok_a.token),
        fx.client
            .get(fx.url("/api/auth/status"))
            .header(SCOPE_TOKEN_HEADER, &tok_a.token),
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(AGENT_W1_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token),
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(&tok_a.token)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token),
    ] {
        let resp = req.send().await.expect("auth status");
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("json");
        assert_eq!(body["principal"], "agent:w1");
        assert_eq!(body["scope"], "peer");
        assert_eq!(body["read_only"], false);
    }

    // Mismatched actor, conflicting headers, duplicate/empty/non-st1 headers.
    assert_eq!(
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(AGENT_W2_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token)
            .send()
            .await
            .expect("mismatch")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(&tok_a.token)
            .header(SCOPE_TOKEN_HEADER, &tok_b.token)
            .send()
            .await
            .expect("conflict")
            .status(),
        StatusCode::FORBIDDEN
    );
    for bad_hdr in ["", "   ", "not-a-scope-token", "imps1.foo.bar"] {
        assert_eq!(
            fx.client
                .get(fx.url("/api/auth/status"))
                .bearer_auth(AGENT_W1_TOKEN)
                .header(SCOPE_TOKEN_HEADER, bad_hdr)
                .send()
                .await
                .expect("bad hdr")
                .status(),
            StatusCode::UNAUTHORIZED,
            "header {bad_hdr:?}"
        );
    }
    assert_eq!(
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(AGENT_W1_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token)
            .send()
            .await
            .expect("dup hdr")
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // ReadOnly primary + rw ScopeToken stays clamped to ReadOnly (and cannot
    // attenuate a writable child token).
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/commit"))
            .bearer_auth(AGENT_W1_RO_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token)
            .json(&put_node_req("n:a-blocked", &["item"], json!({})))
            .send()
            .await
            .expect("ro commit")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scope-tokens/attenuate"))
            .bearer_auth(AGENT_W1_RO_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_a.token)
            .json(&json!({
                "actor": "agent:w1",
                "read_scopes": ["proj-a"],
                "write_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }))
            .send()
            .await
            .expect("ro attenuate")
            .status(),
        StatusCode::FORBIDDEN
    );

    // Read-only ScopeToken cannot commit.
    assert_eq!(
        fx.commit_bearer(
            &tok_a_ro.token,
            &put_node_req("n:a-ro", &["item"], json!({}))
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // Owner primary + ScopeToken is clamped to Peer and blocked from owner/admin routes.
    let alice_status: Value = fx
        .client
        .get(fx.url("/api/auth/status"))
        .bearer_auth(ALICE_TOKEN)
        .header(SCOPE_TOKEN_HEADER, &tok_alice.token)
        .send()
        .await
        .expect("alice status")
        .json()
        .await
        .expect("json");
    assert_eq!(alice_status["scope"], "peer");

    // 2. Read isolation: guarded in-scope node visible (authorizer saw default-scope
    // cfg:allow_guarded), while out-of-scope and absent nodes both return None
    // with matching head_seq ETag domain_rev (no existence/revision oracle).
    let (st, etag_a, body_a) = fx.read_node_bearer(&tok_a.token, "n:a-root").await;
    assert_eq!(st, StatusCode::OK);
    assert!(matches!(
        decode_read_result(&body_a),
        StoreReadResult::Node(Some(_))
    ));

    let (st_b, etag_b, body_b) = fx.read_node_bearer(&tok_a.token, "n:b-root").await;
    let (st_m, etag_m, body_m) = fx.read_node_bearer(&tok_a.token, "n:missing").await;
    assert_eq!(st_b, StatusCode::OK);
    assert_eq!(st_m, StatusCode::OK);
    assert!(matches!(
        decode_read_result(&body_b),
        StoreReadResult::Node(None)
    ));
    assert!(matches!(
        decode_read_result(&body_m),
        StoreReadResult::Node(None)
    ));
    let parsed_b = parse_weak_etag(&etag_b.expect("etag b")).expect("parse b");
    let parsed_m = parse_weak_etag(&etag_m.expect("etag m")).expect("parse m");
    assert_eq!(parsed_b.domain_rev, parsed_m.domain_rev);

    // ETag 304 works for same ScopeToken and does NOT match a different ScopeToken.
    let inm_same = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .header(header::IF_NONE_MATCH, etag_a.as_deref().expect("etag a"))
        .json(&ReadRequest::Read {
            read: StoreRead::Node {
                id: "n:a-root".into(),
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("inm same");
    assert_eq!(inm_same.status(), StatusCode::NOT_MODIFIED);
    let inm_other = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_b.token)
        .header(header::IF_NONE_MATCH, etag_a.as_deref().expect("etag a"))
        .json(&ReadRequest::Read {
            read: StoreRead::Node {
                id: "n:a-root".into(),
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("inm other");
    assert_eq!(inm_other.status(), StatusCode::OK);

    // Default-scope node itself is hidden from proj-a token.
    let (_, _, body_cfg) = fx.read_node_bearer(&tok_a.token, "cfg:allow_guarded").await;
    assert!(matches!(
        decode_read_result(&body_cfg),
        StoreReadResult::Node(None)
    ));

    // Nodes, TagCounts, TableQuery, TryReadTable, and TryReadTable smuggling guard.
    let nodes_body: Value = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::Read {
            read: StoreRead::Nodes {
                owner: None,
                tags: vec!["item".into()],
                any_tags: Vec::new(),
                exclude_tags: Vec::new(),
                order_by: None,
                limit: None,
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("nodes")
        .json()
        .await
        .expect("json");
    let StoreReadResult::Nodes(nodes) = decode_read_result(&nodes_body) else {
        panic!("expected Nodes");
    };
    let ids: BTreeSet<String> = nodes.into_iter().map(|n| n.id).collect();
    assert_eq!(ids, BTreeSet::from(["n:a-child".into(), "n:a-root".into()]));

    let tags_body: Value = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::Read {
            read: StoreRead::TagCounts { prefix: None },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("tags")
        .json()
        .await
        .expect("json");
    let StoreReadResult::TagCounts(counts) = decode_read_result(&tags_body) else {
        panic!("expected TagCounts");
    };
    assert!(!counts
        .iter()
        .any(|c| c.tag == "secret-b" || c.tag == "scope_id:proj-b"));

    let tq_body: Value = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::Read {
            read: StoreRead::TableQuery {
                table: "scoped_items".into(),
                query: TableQuery::default(),
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("table query")
        .json()
        .await
        .expect("json");
    let StoreReadResult::TableRows(rows) = decode_read_result(&tq_body) else {
        panic!("expected TableRows");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].columns.get("id"), Some(&SqlVal::Text("r-a".into())));

    let try_body: Value = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::TryReadTable {
            spec: spec.clone(),
            read: StoreRead::TableQuery {
                table: "scoped_items".into(),
                query: TableQuery::default(),
            },
        })
        .send()
        .await
        .expect("try_read_table")
        .json()
        .await
        .expect("json");
    let StoreReadResult::TableRows(try_rows) = decode_read_result(&try_body) else {
        panic!("expected TableRows");
    };
    assert_eq!(try_rows.len(), 1);
    assert_eq!(
        try_rows[0].columns.get("id"),
        Some(&SqlVal::Text("r-a".into()))
    );

    let smuggle = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::TryReadTable {
            spec,
            read: StoreRead::Node {
                id: "n:b-root".into(),
            },
        })
        .send()
        .await
        .expect("smuggle");
    assert_eq!(smuggle.status(), StatusCode::BAD_REQUEST);

    // 3. POST /api/v1/query variants: TaggedPage, IncomingTree, ActiveNodesPage,
    // EventsPage, IncomingTrees.
    let tp: Value = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(&tok_a.token)
        .json(&QueryRequest::TaggedPage {
            query: TaggedPageQuery {
                tag: "item".into(),
                ..Default::default()
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("tagged page")
        .json()
        .await
        .expect("json");
    let tp_str = tp.to_string();
    assert!(tp_str.contains("n:a-root") && !tp_str.contains("n:b-root"));

    let it: Value = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(&tok_a.token)
        .json(&QueryRequest::IncomingTree {
            query: IncomingTreeQuery {
                root_id: "n:a-root".into(),
                edge_kinds: vec!["reply".into()],
                ..Default::default()
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("incoming tree")
        .json()
        .await
        .expect("json");
    let it_str = it.to_string();
    assert!(it_str.contains("n:a-child") && !it_str.contains("n:b-child"));

    let its: Value = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(&tok_a.token)
        .json(&QueryRequest::IncomingTrees {
            query: IncomingTreesQuery {
                root_ids: vec!["n:a-root".into(), "n:b-root".into()],
                edge_kinds: vec!["reply".into()],
                ..Default::default()
            },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("incoming trees")
        .json()
        .await
        .expect("json");
    assert_eq!(its["result"]["missing"], json!(["n:b-root"]));
    assert!(!its["result"]["trees"].to_string().contains("n:b-child"));

    let anp: Value = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(&tok_a.token)
        .json(&QueryRequest::ActiveNodesPage {
            after_id: None,
            limit: Some(100),
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .expect("active nodes")
        .json()
        .await
        .expect("json");
    let anp_str = anp.to_string();
    assert!(anp_str.contains("n:a-root"));
    assert!(!anp_str.contains("n:b-root") && !anp_str.contains("cfg:allow_guarded"));

    let ep: Value = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(&tok_a.token)
        .json(&QueryRequest::EventsPage {
            query: EventsPageQuery {
                since_seq: 0,
                ..Default::default()
            },
        })
        .send()
        .await
        .expect("events page")
        .json()
        .await
        .expect("json");
    let ep_str = ep["result"]["events"].to_string();
    assert!(ep_str.contains("n:a-root") && !ep_str.contains("n:b-root"));
    assert!(!ep_str.contains("r-b"));

    // 4. Scoped commit stamps scope_id:proj-a; out-of-scope write returns 403.
    let a_ops = vec![CommitOp::PutNode {
        id: Some("n:a-new".into()),
        tags: vec!["item".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "ok": true }),
    }];
    let a_commit = fx
        .commit_bearer(
            &tok_a.token,
            &CommitRequest {
                ops: a_ops.clone(),
                client_op_id: Some("op-a-1".into()),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(a_commit.status(), StatusCode::OK);
    let (_, _, new_body) = fx.read_node_bearer(&tok_a.token, "n:a-new").await;
    let StoreReadResult::Node(Some(new_node)) = decode_read_result(&new_body) else {
        panic!("expected n:a-new");
    };
    assert!(new_node.has_tag("scope_id:proj-a"));

    assert_eq!(
        fx.commit_bearer(
            &tok_a.token,
            &put_node_req("n:b-escape", &["item", "scope_id:proj-b"], json!({})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.commit_bearer(
            &tok_a.token,
            &CommitRequest {
                ops: vec![CommitOp::DeleteNode {
                    id: "n:b-root".into(),
                    actor: OMITTED_ACTOR.into(),
                }],
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // 5. op_dedupe lookup: out-of-scope commit by same actor is denied; bare
    // op_status is denied.
    let b_ops = vec![CommitOp::PutNode {
        id: Some("n:b-op".into()),
        tags: vec!["item".into(), "scope_id:proj-b".into()],
        owner: OMITTED_ACTOR.into(),
        body: json!({ "secret": 1 }),
    }];
    let b_stamped = stamp_ops_for_caller("agent:w1", &b_ops);
    let b_hash = compute_commit_request_hash(&[], &b_stamped, None);
    assert_eq!(
        fx.commit_bearer(
            AGENT_W1_TOKEN,
            &CommitRequest {
                ops: b_ops,
                client_op_id: Some("op-b-1".into()),
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.client
            .get(fx.url(&format!(
                "/api/v1/ops/op-b-1?expected_request_hash={b_hash}"
            )))
            .bearer_auth(&tok_a.token)
            .send()
            .await
            .expect("dedupe cross-scope")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .get(fx.url("/api/v1/ops/op-a-1"))
            .bearer_auth(&tok_a.token)
            .send()
            .await
            .expect("bare op_status")
            .status(),
        StatusCode::FORBIDDEN
    );

    // 6. Scoped lease acquire stamps into proj-a and is invisible to proj-b.
    let lease_resp = fx
        .client
        .post(fx.url("/api/v1/leases/acquire"))
        .bearer_auth(&tok_a.token)
        .json(&LeaseAcquireRequest {
            namespace: "work".into(),
            key: "k1".into(),
            holder_boot_id: "boot_1".into(),
            ttl_ms: Some(30_000),
        })
        .send()
        .await
        .expect("lease");
    assert_eq!(lease_resp.status(), StatusCode::OK);
    let lease_json: Value = lease_resp.json().await.expect("lease json");
    let lease_id = lease_json["id"].as_str().expect("lease id");
    let (_, _, lease_b) = fx.read_node_bearer(&tok_b.token, lease_id).await;
    assert!(matches!(
        decode_read_result(&lease_b),
        StoreReadResult::Node(None)
    ));

    // 7. Fail-closed route allowlist blocks escalation/admin/unscoped routes
    // even for an owner carrying a ScopeToken (under nested base_path `/sub`).
    for (method, path) in [
        (reqwest::Method::POST, "/api/v1/scopes"),
        (reqwest::Method::GET, "/api/v1/scopes/proj-a"),
        (reqwest::Method::POST, "/api/v1/scopes/proj-a/epoch"),
        (reqwest::Method::POST, "/api/v1/scope-tokens"),
        (reqwest::Method::POST, "/api/v1/tokens"),
        (reqwest::Method::POST, "/api/v1/auth/exchange"),
        (reqwest::Method::POST, "/api/auth/session"),
        (reqwest::Method::POST, "/api/v1/admin/export"),
        (reqwest::Method::GET, "/api/v1/audit/export"),
        (reqwest::Method::POST, "/api/v1/admin/prune-events"),
        (reqwest::Method::POST, "/api/v1/scratch"),
        (reqwest::Method::POST, "/api/v1/blobs"),
        (reqwest::Method::POST, "/api/v1/ops/reserve"),
        (reqwest::Method::GET, "/api/v1/traces"),
        (reqwest::Method::GET, "/api/v1/relay/clients"),
        (reqwest::Method::GET, "/api/push/delta"),
    ] {
        let resp = fx
            .client
            .request(method.clone(), fx.url(path))
            .bearer_auth(ALICE_TOKEN)
            .header(SCOPE_TOKEN_HEADER, &tok_alice.token)
            .send()
            .await
            .expect("blocked route");
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "expected 403 for {method} {path}"
        );
    }

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sse_filters_out_of_scope_and_tears_down_instantly_on_epoch_bump() {
    let fx = Fixture::start().await;
    let desc_a = fx.create_scope(ALICE_TOKEN, "proj-a").await;
    assert_eq!(desc_a.scope.epoch, 1);
    fx.create_scope(ALICE_TOKEN, "proj-b").await;

    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_b = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w2",
            &["proj-b"],
            &["proj-b"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    let resp_a = fx
        .client
        .get(fx.url("/api/v1/events"))
        .bearer_auth(&tok_a.token)
        .send()
        .await
        .expect("sse a");
    assert_eq!(resp_a.status(), StatusCode::OK);
    let mut sse_a = SseReader::new(resp_a);
    assert_eq!(sse_a.next_frame().await.expect("hello a").event, "hello");

    let resp_a_hdr = fx
        .client
        .get(fx.url("/api/v1/events"))
        .bearer_auth(AGENT_W1_TOKEN)
        .header(SCOPE_TOKEN_HEADER, &tok_a.token)
        .send()
        .await
        .expect("sse a hdr");
    assert_eq!(resp_a_hdr.status(), StatusCode::OK);
    let mut sse_a_hdr = SseReader::new(resp_a_hdr);
    assert_eq!(
        sse_a_hdr.next_frame().await.expect("hello a hdr").event,
        "hello"
    );

    let resp_b = fx
        .client
        .get(fx.url("/api/v1/events"))
        .bearer_auth(&tok_b.token)
        .send()
        .await
        .expect("sse b");
    assert_eq!(resp_b.status(), StatusCode::OK);
    let mut sse_b = SseReader::new(resp_b);
    assert_eq!(sse_b.next_frame().await.expect("hello b").event, "hello");

    // Out-of-scope node + out-of-scope package policy must NOT leak or trigger
    // spurious resync on proj-a.
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:b1", &["note", "scope_id:proj-b"], json!({ "s": "b1" })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req(
                "policy:scope:proj-b:github",
                &["policy", "scope_id:proj-b"],
                json!({ "allow": false }),
            ),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:a1", &["note", "scope_id:proj-a"], json!({ "s": "a1" })),
        )
        .await
        .status(),
        StatusCode::OK
    );

    let fa = sse_a.next_frame().await.expect("a1 frame");
    assert_eq!(fa.event, "store_event");
    assert_eq!(fa.data["target"], "n:a1");
    let fa_hdr = sse_a_hdr.next_frame().await.expect("a1 hdr frame");
    assert_eq!(fa_hdr.event, "store_event");
    assert_eq!(fa_hdr.data["target"], "n:a1");

    let fb1 = sse_b.next_frame().await.expect("b1 frame");
    assert_eq!(fb1.data["target"], "n:b1");
    let fb2 = sse_b.next_frame().await.expect("b policy frame");
    assert_eq!(fb2.data["target"], "policy:scope:proj-b:github");

    // Bump proj-a epoch to 2 via HTTP control endpoint, then immediately commit
    // a post-bump proj-a event.
    let started = Instant::now();
    let bump_resp = fx
        .client
        .post(fx.url("/api/v1/scopes/proj-a/epoch"))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .expect("bump epoch");
    assert_eq!(bump_resp.status(), StatusCode::OK);
    let bumped: ScopeDescriptorResponse = bump_resp.json().await.expect("bump json");
    assert_eq!(bumped.scope.epoch, 2);

    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req(
                "n:a-post-bump",
                &["note", "scope_id:proj-a"],
                json!({ "s": "must-not-arrive" }),
            ),
        )
        .await
        .status(),
        StatusCode::OK
    );

    // Both proj-a streams close cleanly well before the 60s revocation poll,
    // without delivering the bump event, resync, or n:a-post-bump.
    assert!(
        sse_a
            .next_frame_within(Duration::from_secs(2))
            .await
            .is_none(),
        "expected instant EOF on proj-a SSE stream"
    );
    assert!(
        sse_a_hdr
            .next_frame_within(Duration::from_secs(2))
            .await
            .is_none(),
        "expected instant EOF on paired proj-a SSE stream"
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    // Subsequent HTTP calls with the old epoch=1 token return 403 E_EPOCH_REVOKED.
    let (st, _, body) = fx.read_node_bearer(&tok_a.token, "n:a1").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_EPOCH_REVOKED");

    let c_resp = fx
        .commit_bearer(&tok_a.token, &put_node_req("n:a2", &["note"], json!({})))
        .await;
    assert_eq!(c_resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        c_resp.json::<Value>().await.expect("json")["code"],
        "E_EPOCH_REVOKED"
    );

    let sse_retry = fx
        .client
        .get(fx.url("/api/v1/events"))
        .bearer_auth(&tok_a.token)
        .send()
        .await
        .expect("sse retry");
    assert_eq!(sse_retry.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        sse_retry.json::<Value>().await.expect("json")["code"],
        "E_EPOCH_REVOKED"
    );

    // Unrelated proj-b stream remains alive and receives new proj-b events.
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:b2", &["note", "scope_id:proj-b"], json!({ "s": "b2" })),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let fb3 = sse_b.next_frame().await.expect("b2 frame");
    assert_eq!(fb3.data["target"], "n:b2");

    // Direct owner commit bumping policy:scope:proj-b also tears down proj-b SSE.
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &CommitRequest {
                preconditions: vec![Precondition::NodeVersion {
                    id: "policy:scope:proj-b".into(),
                    expected: 1,
                }],
                ops: vec![CommitOp::PutNode {
                    id: Some("policy:scope:proj-b".into()),
                    tags: vec!["policy".into(), "scope_id:proj-b".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({
                        "scope_id": "proj-b",
                        "epoch": 2,
                        "owner": "human:alice",
                    }),
                }],
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert!(sse_b
        .next_frame_within(Duration::from_secs(2))
        .await
        .is_none());

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn sse_tears_down_instantly_on_token_expiry() {
    let backend = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:alice").unwrap();
    let server = StoreHttpServer::builder(backend)
        .auth_backend(make_auth(None))
        .server_auth(StoreServerAuth::with_secret(SECRET_A, None))
        .sse_heartbeat_interval(Duration::from_secs(60))
        .sse_revocation_poll_interval(Duration::from_secs(60))
        .build()
        .expect("build");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    let client = http_client();
    let base = handle.base_url();

    assert_eq!(
        client
            .post(format!("{base}/api/v1/scopes"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({ "scope_id": "short" }))
            .send()
            .await
            .expect("create")
            .status(),
        StatusCode::CREATED
    );
    let expires_at_ms = epoch_now_ms() + 300;
    let tok: ScopeTokenResponse = client
        .post(format!("{base}/api/v1/scope-tokens"))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({
            "actor": "agent:w1",
            "read_scopes": ["short"],
            "write_scopes": [],
            "expires_at_ms": expires_at_ms,
        }))
        .send()
        .await
        .expect("mint")
        .json()
        .await
        .expect("json");

    let resp = client
        .get(format!("{base}/api/v1/events"))
        .bearer_auth(&tok.token)
        .send()
        .await
        .expect("sse");
    assert_eq!(resp.status(), StatusCode::OK);
    let mut sse = SseReader::new(resp);
    assert_eq!(sse.next_frame().await.expect("hello").event, "hello");
    assert!(
        sse.next_frame_within(Duration::from_secs(3))
            .await
            .is_none(),
        "expected SSE stream to close promptly on token expiry"
    );

    let after = client
        .get(format!("{base}/api/auth/status"))
        .bearer_auth(&tok.token)
        .send()
        .await
        .expect("after expiry");
    assert_eq!(after.status(), StatusCode::UNAUTHORIZED);

    handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn control_plane_auth_anti_forgery_attenuation_and_redaction() {
    let fx = Fixture::start().await;
    let secret_hex = hex::encode(SECRET_A);

    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-a/sub").await;
    // Scope literally named "tokens" does not collide with /api/v1/scope-tokens.
    fx.create_scope(ALICE_TOKEN, "tokens").await;
    assert_eq!(
        fx.client
            .get(fx.url("/api/v1/scopes/tokens"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("get tokens scope")
            .status(),
        StatusCode::OK
    );

    // Duplicate -> 409, missing -> 404, invalid -> 400.
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({ "scope_id": "proj-a" }))
            .send()
            .await
            .expect("dup")
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        fx.client
            .get(fx.url("/api/v1/scopes/nope"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("missing get")
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes/nope/epoch"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("missing bump")
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({ "scope_id": "bad:colon" }))
            .send()
            .await
            .expect("bad scope")
            .status(),
        StatusCode::BAD_REQUEST
    );

    // Bump proj-a -> 2 and proj-a/sub -> 3 (percent-encoded %2F).
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes/proj-a/epoch"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("bump a")
            .status(),
        StatusCode::OK
    );
    for _ in 0..2 {
        assert_eq!(
            fx.client
                .post(fx.url("/api/v1/scopes/proj-a%2Fsub/epoch"))
                .bearer_auth(ALICE_TOKEN)
                .send()
                .await
                .expect("bump sub")
                .status(),
            StatusCode::OK
        );
    }
    let sub_desc: ScopeDescriptorResponse = fx
        .client
        .get(fx.url("/api/v1/scopes/proj-a%2Fsub"))
        .bearer_auth(ALICE_TOKEN)
        .send()
        .await
        .expect("get sub")
        .json()
        .await
        .expect("json");
    assert_eq!(sub_desc.scope.scope_id, "proj-a/sub");
    assert_eq!(sub_desc.scope.epoch, 3);

    // Non-owners rejected 403 on all control-plane endpoints.
    for non_owner in [AGENT_W1_TOKEN, PEER_HUMAN_TOKEN, RO_HUMAN_TOKEN] {
        assert_eq!(
            fx.client
                .post(fx.url("/api/v1/scopes"))
                .bearer_auth(non_owner)
                .json(&json!({ "scope_id": "proj-x" }))
                .send()
                .await
                .expect("create")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.client
                .get(fx.url("/api/v1/scopes/proj-a"))
                .bearer_auth(non_owner)
                .send()
                .await
                .expect("get")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.client
                .post(fx.url("/api/v1/scopes/proj-a/epoch"))
                .bearer_auth(non_owner)
                .send()
                .await
                .expect("bump")
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            fx.client
                .post(fx.url("/api/v1/scope-tokens"))
                .bearer_auth(non_owner)
                .json(&json!({
                    "actor": "agent:w1",
                    "read_scopes": ["proj-a"],
                    "expires_at_ms": BASE_NOW_MS + TTL_MS,
                }))
                .send()
                .await
                .expect("mint")
                .status(),
            StatusCode::FORBIDDEN
        );
    }

    // Another human owner (bob) cannot read/bump/mint for alice's scope, and
    // alice cannot mint a root token impersonating human:bob.
    assert_eq!(
        fx.client
            .get(fx.url("/api/v1/scopes/proj-a"))
            .bearer_auth(BOB_TOKEN)
            .send()
            .await
            .expect("bob get")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes/proj-a/epoch"))
            .bearer_auth(BOB_TOKEN)
            .send()
            .await
            .expect("bob bump")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scope-tokens"))
            .bearer_auth(BOB_TOKEN)
            .json(&json!({
                "actor": "agent:w2",
                "read_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + TTL_MS,
            }))
            .send()
            .await
            .expect("bob mint")
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scope-tokens"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({
                "actor": "human:bob",
                "read_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + TTL_MS,
            }))
            .send()
            .await
            .expect("impersonate bob")
            .status(),
        StatusCode::FORBIDDEN
    );

    // Forged (wrong secret), malformed, expired, and cross-store_uid tokens.
    let valid_claims = ScopeTokenClaims {
        store_uid: fx.store_uid.clone(),
        token_id: "tid-1".into(),
        actor: "agent:w1".into(),
        read_scopes: BTreeSet::from(["proj-a".into()]),
        write_scopes: BTreeSet::new(),
        epochs: BTreeMap::from([("proj-a".into(), 2)]),
        expires_at_ms: BASE_NOW_MS + TTL_MS,
    };
    let forged = mint_scope_token(&SECRET_B, &valid_claims).expect("forged");
    let expired = mint_scope_token(
        &SECRET_A,
        &ScopeTokenClaims {
            expires_at_ms: BASE_NOW_MS - 1,
            ..valid_claims.clone()
        },
    )
    .expect("expired");
    let other_store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let other_uid = other_store.sync_meta().expect("other uid").store_uid;
    let cross_uid = mint_scope_token(
        &SECRET_A,
        &ScopeTokenClaims {
            store_uid: other_uid,
            ..valid_claims
        },
    )
    .expect("cross uid");

    for (raw, expected) in [
        (forged.as_str(), StatusCode::UNAUTHORIZED),
        ("st1.notvalid.deadbeef", StatusCode::UNAUTHORIZED),
        (expired.as_str(), StatusCode::UNAUTHORIZED),
        // `store_uid` is domain-bound into the HMAC input, so cross-store
        // tokens fail MAC verification before decoding (401).
        (cross_uid.as_str(), StatusCode::UNAUTHORIZED),
    ] {
        let resp = fx
            .client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(raw)
            .send()
            .await
            .expect("bad token");
        assert_eq!(resp.status(), expected);
        let text = resp.text().await.expect("body");
        assert!(!text.contains(raw), "leaked raw token in {text}");
        assert!(!text.contains(&secret_hex), "leaked secret in {text}");
    }

    // Mint parent token (no secret leaked in response).
    let parent = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    assert_eq!(parent.epochs, BTreeMap::from([("proj-a".into(), 2)]));
    assert!(!serde_json::to_string(&parent)
        .expect("ser")
        .contains(&secret_hex));

    // Unscoped non-owner cannot call attenuate with parent_token.
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scope-tokens/attenuate"))
            .bearer_auth(AGENT_W1_TOKEN)
            .json(&json!({
                "parent_token": parent.token,
                "actor": "agent:w1-sub",
                "read_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }))
            .send()
            .await
            .expect("unscoped non-owner attenuate")
            .status(),
        StatusCode::FORBIDDEN
    );

    // Caller-supplied future epochs are rejected (deny_unknown_fields).
    let future_ep = fx
        .client
        .post(fx.url("/api/v1/scope-tokens/attenuate"))
        .bearer_auth(&parent.token)
        .json(&json!({
            "actor": "agent:w1",
            "read_scopes": ["proj-a"],
            "write_scopes": ["proj-a/sub"],
            "epochs": { "proj-a": 99, "proj-a/sub": 99 },
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }))
        .send()
        .await
        .expect("future epochs");
    assert!(
        matches!(
            future_ep.status(),
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
        ),
        "got {}",
        future_ep.status()
    );

    // Widening read_scopes, write_scopes, expires_at_ms, changing actor, or
    // passing a conflicting parent_token -> 403 (each case keeps actor ==
    // parent.actor except the explicit actor-change cases to isolate guards).
    for bad_body in [
        json!({
            "actor": "agent:w1",
            "read_scopes": ["proj-a", "proj-b"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
        json!({
            "actor": "agent:w1",
            "write_scopes": ["proj-b"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
        json!({
            "actor": "agent:w1",
            "read_scopes": ["proj-a"],
            "expires_at_ms": BASE_NOW_MS + TTL_MS + 1,
        }),
        json!({
            "actor": "human:alice",
            "read_scopes": ["proj-a"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
        json!({
            "actor": "agent:lead",
            "read_scopes": ["proj-a"],
            "write_scopes": ["proj-a"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
        json!({
            "actor": "agent:w1-sub",
            "read_scopes": ["proj-a"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
        json!({
            "parent_token": forged.as_str(),
            "actor": "agent:w1",
            "read_scopes": ["proj-a"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }),
    ] {
        let resp = fx
            .client
            .post(fx.url("/api/v1/scope-tokens/attenuate"))
            .bearer_auth(&parent.token)
            .json(&bad_body)
            .send()
            .await
            .expect("bad attenuate");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "body={bad_body}");
    }

    // Valid self-attenuation by scope-bound caller AND cross-actor attenuation
    // by unscoped owner: caps child.epochs to live epochs (proj-a: 2, proj-a/sub: 3).
    let child_resp = fx
        .client
        .post(fx.url("/api/v1/scope-tokens/attenuate"))
        .bearer_auth(&parent.token)
        .json(&json!({
            "actor": "agent:w1",
            "read_scopes": ["proj-a"],
            "write_scopes": ["proj-a/sub"],
            "expires_at_ms": BASE_NOW_MS + 10_000,
        }))
        .send()
        .await
        .expect("child");
    assert_eq!(child_resp.status(), StatusCode::OK);
    let child: ScopeTokenResponse = child_resp.json().await.expect("child json");
    assert_eq!(child.actor, "agent:w1");
    assert_eq!(
        child.epochs,
        BTreeMap::from([("proj-a".into(), 2), ("proj-a/sub".into(), 3)])
    );
    assert_ne!(child.token_id, parent.token_id);

    let owner_child_resp = fx
        .client
        .post(fx.url("/api/v1/scope-tokens/attenuate"))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({
            "parent_token": parent.token,
            "actor": "agent:w1-sub2",
            "read_scopes": ["proj-a"],
            "write_scopes": ["proj-a/sub"],
            "expires_at_ms": BASE_NOW_MS + 5_000,
        }))
        .send()
        .await
        .expect("owner child");
    assert_eq!(owner_child_resp.status(), StatusCode::OK);
    let owner_child: ScopeTokenResponse = owner_child_resp.json().await.expect("owner child json");
    assert_eq!(owner_child.actor, "agent:w1-sub2");
    assert_eq!(
        owner_child.epochs,
        BTreeMap::from([("proj-a".into(), 2), ("proj-a/sub".into(), 3)])
    );

    // Child can write into proj-a/sub, cannot write into proj-a.
    assert_eq!(
        fx.commit_bearer(&child.token, &put_node_req("n:sub1", &["note"], json!({})))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            &child.token,
            &put_node_req("n:parent-deny", &["note", "scope_id:proj-a"], json!({})),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    // Bumping ancestor proj-a revokes child token immediately.
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes/proj-a/epoch"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("bump ancestor")
            .status(),
        StatusCode::OK
    );
    let (st, _, body) = fx.read_node_bearer(&child.token, "n:sub1").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "E_EPOCH_REVOKED");

    // Error messages redact any echoed st1.* token (e.g. inside invalid scope_id).
    let leak_probe = "st1.SECRET_PAYLOAD_999.deadbeef";
    let err_resp = fx
        .client
        .post(fx.url("/api/v1/scopes"))
        .bearer_auth(ALICE_TOKEN)
        .json(&json!({ "scope_id": leak_probe }))
        .send()
        .await
        .expect("leak probe");
    assert_eq!(err_resp.status(), StatusCode::BAD_REQUEST);
    let err_text = err_resp.text().await.expect("err text");
    assert!(!err_text.contains("SECRET_PAYLOAD_999"), "got {err_text}");
    assert!(err_text.contains("st1.[REDACTED]"), "got {err_text}");

    // Advancing clock past expiry returns 401 even for a fresh epoch=3 token.
    let fresh = fx
        .mint_token(ALICE_TOKEN, "agent:w1", &["proj-a"], &[], BASE_NOW_MS + 100)
        .await;
    fx.now.store(BASE_NOW_MS + 100, Ordering::SeqCst);
    assert_eq!(
        fx.client
            .get(fx.url("/api/auth/status"))
            .bearer_auth(&fresh.token)
            .send()
            .await
            .expect("expired fresh")
            .status(),
        StatusCode::UNAUTHORIZED
    );

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scoped_package_policy_node_end_to_end_over_http() {
    let fx = Fixture::start().await;
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;

    // Owner writes opaque policy:scope:proj-a:github.
    let policy_id = "policy:scope:proj-a:github";
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req(
                policy_id,
                &["policy", "scope_id:proj-a"],
                json!({ "allow_push": false, "max_prs": 2 }),
            ),
        )
        .await
        .status(),
        StatusCode::OK
    );

    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_b = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w2",
            &["proj-b"],
            &["proj-b"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    // Scoped agent with read+write on proj-a CAN read policy:scope:proj-a:github.
    let (st, _, body) = fx.read_node_bearer(&tok_a.token, policy_id).await;
    assert_eq!(st, StatusCode::OK);
    let StoreReadResult::Node(Some(pol)) = decode_read_result(&body) else {
        panic!("expected policy node, got {body}");
    };
    assert_eq!(pol.body, json!({ "allow_push": false, "max_prs": 2 }));

    // Scoped agent for proj-b gets None.
    let (st_b, _, body_b) = fx.read_node_bearer(&tok_b.token, policy_id).await;
    assert_eq!(st_b, StatusCode::OK);
    assert!(matches!(
        decode_read_result(&body_b),
        StoreReadResult::Node(None)
    ));

    // Scoped agent CANNOT PutNode, PatchNode, AddTags, or DeleteNode the policy
    // node or the scope descriptor via POST /api/v1/commit.
    for op in [
        CommitOp::PutNode {
            id: Some(policy_id.into()),
            tags: vec!["policy".into(), "scope_id:proj-a".into()],
            owner: OMITTED_ACTOR.into(),
            body: json!({ "allow_push": true }),
        },
        CommitOp::PatchNode {
            id: policy_id.into(),
            patch: json!({ "allow_push": true }),
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::AddTags {
            id: policy_id.into(),
            tags: vec!["tampered".into()],
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::DeleteNode {
            id: policy_id.into(),
            actor: OMITTED_ACTOR.into(),
        },
        CommitOp::DeleteNode {
            id: "policy:scope:proj-a".into(),
            actor: OMITTED_ACTOR.into(),
        },
    ] {
        let resp = fx
            .commit_bearer(
                &tok_a.token,
                &CommitRequest {
                    ops: vec![op.clone()],
                    ..Default::default()
                },
            )
            .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "op={op:?}");
    }

    // Owner CAN update policy:scope:proj-a:github; non-owner bob CANNOT.
    assert_eq!(
        fx.commit_bearer(
            BOB_TOKEN,
            &put_node_req(
                policy_id,
                &["policy", "scope_id:proj-a"],
                json!({ "allow_push": true }),
            ),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req(
                policy_id,
                &["policy", "scope_id:proj-a"],
                json!({ "allow_push": false, "max_prs": 5 }),
            ),
        )
        .await
        .status(),
        StatusCode::OK
    );

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_store_backend_client_carries_scope_token_transparently() {
    let fx = Fixture::start().await;
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;

    let spec = items_table_spec();
    fx.store.ensure_table_spec(&spec).expect("ensure");
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &CommitRequest {
                ops: vec![
                    CommitOp::PutNode {
                        id: Some("n:b-hidden".into()),
                        tags: vec!["note".into(), "scope_id:proj-b".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "v": "secret" }),
                    },
                    CommitOp::TablePut {
                        table: "scoped_items".into(),
                        pk: SqlVal::Text("rb".into()),
                        values: BTreeMap::from([
                            ("id".into(), SqlVal::Text("rb".into())),
                            ("scope_id".into(), SqlVal::Text("proj-b".into())),
                            ("label".into(), SqlVal::Text("hidden".into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ],
                ..Default::default()
            },
        )
        .await
        .status(),
        StatusCode::OK
    );

    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let tok_b = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-b"],
            &["proj-b"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    let base = fx.handle.base_url();
    let st_a = BearerToken::new(tok_a.token.clone()).expect("st_a");
    let st_b = BearerToken::new(tok_b.token.clone()).expect("st_b");
    let primary = BearerToken::new(AGENT_W1_TOKEN).expect("primary");

    // Config validation rejects non-st1. scope_token and conflicting st1. pair.
    assert!(HttpStoreClientConfig::new(&base, primary.clone())
        .with_scope_token(BearerToken::new("not-st1").expect("tok"))
        .validated()
        .is_err());
    assert!(HttpStoreClientConfig::new(&base, st_a.clone())
        .with_scope_token(st_b)
        .validated()
        .is_err());

    let mut paired_cfg = HttpStoreClientConfig::new(&base, primary).with_scope_token(st_a.clone());
    paired_cfg.backoff = ReconnectBackoff {
        initial_ms: 25,
        max_ms: 100,
        jitter_ratio: 0.0,
    };
    assert!(!format!("{paired_cfg:?}").contains(&tok_a.token));

    let standalone_cfg = HttpStoreClientConfig::new(&base, st_a);

    let spec_clone = spec.clone();
    let (paired_backend, standalone_backend) = tokio::task::spawn_blocking(move || {
        let paired = HttpStoreBackend::connect(paired_cfg).expect("connect paired");
        let standalone = HttpStoreBackend::connect(standalone_cfg).expect("connect standalone");

        paired.ensure_table_spec(&spec_clone).expect("ensure table");
        paired
            .commit(
                &[],
                &[
                    CommitOp::PutNode {
                        id: Some("n:a-client".into()),
                        tags: vec!["note".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "from": "paired" }),
                    },
                    CommitOp::TablePut {
                        table: "scoped_items".into(),
                        pk: SqlVal::Text("ra".into()),
                        values: BTreeMap::from([
                            ("id".into(), SqlVal::Text("ra".into())),
                            ("scope_id".into(), SqlVal::Text("proj-a".into())),
                            ("label".into(), SqlVal::Text("visible".into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ],
            )
            .expect("paired commit");

        for be in [&paired, &standalone] {
            let got_a = be
                .read(StoreRead::Node {
                    id: "n:a-client".into(),
                })
                .expect("read a");
            assert!(matches!(got_a, StoreReadResult::Node(Some(_))));
            let got_b = be
                .read(StoreRead::Node {
                    id: "n:b-hidden".into(),
                })
                .expect("read b");
            assert!(matches!(got_b, StoreReadResult::Node(None)));
            let rows = be
                .try_read_table_spec(
                    &spec_clone,
                    StoreRead::TableQuery {
                        table: "scoped_items".into(),
                        query: TableQuery::default(),
                    },
                )
                .expect("try_read_table")
                .expect("table exists");
            let StoreReadResult::TableRows(rows) = rows else {
                panic!("expected TableRows");
            };
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].columns.get("id"), Some(&SqlVal::Text("ra".into())));
        }
        (paired, standalone)
    })
    .await
    .expect("join");

    // SSE via HttpStoreBackend::watch_events carries X-Impromptu-Scope-Token.
    let mut stream = paired_backend
        .watch_events(HttpWatchOptions::default())
        .expect("watch_events");
    let first = tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("hello timeout")
        .expect("hello msg");
    assert!(matches!(first, SseMessage::Hello(_)), "got {first:?}");

    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:b-sse", &["note", "scope_id:proj-b"], json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:a-sse", &["note", "scope_id:proj-a"], json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let ev_msg = tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("ev timeout")
        .expect("ev msg");
    match ev_msg {
        SseMessage::Event(ev) => assert_eq!(ev.target, "n:a-sse"),
        other => panic!("expected n:a-sse event, got {other:?}"),
    }

    // Bump epoch -> stream closes terminally with Forbidden (zero post-bump events)
    // and subsequent client reads fail.
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes/proj-a/epoch"))
            .bearer_auth(ALICE_TOKEN)
            .send()
            .await
            .expect("bump")
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:a-after-bump", &["note", "scope_id:proj-a"], json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let closed = tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("closed timeout")
        .expect("closed msg");
    assert!(
        matches!(closed, SseMessage::Closed(HttpStoreError::Forbidden(_))),
        "expected terminal Forbidden, got {closed:?}"
    );

    tokio::task::spawn_blocking(move || {
        for be in [&paired_backend, &standalone_backend] {
            let err = be
                .read(StoreRead::Node {
                    id: "n:a-client".into(),
                })
                .expect_err("revoked read must fail");
            assert!(!err.contains(&tok_a.token), "leaked token in {err}");
        }
    })
    .await
    .expect("join");

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scope_bound_attenuate_blocks_cross_actor_and_foreign_child_scopes() {
    // Multi-user server (no store_members rows yet; enforces multi-user
    // principal validation and owned agent namespace checks).
    let now = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let now_ref = Arc::clone(&now);
    let clock: ClockFn = Arc::new(move || now_ref.load(Ordering::SeqCst));
    let backend = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock)));
    impromptu_store::seed_store_owner(backend.as_ref(), "human:alice").unwrap();
    impromptu_store::seed_store_owner(backend.as_ref(), "human:bob").unwrap();
    impromptu_store::seed_store_owner(backend.as_ref(), "human:carol").unwrap();
    let store = Store::from_backend(backend);
    let store_uid = store.sync_meta().expect("sync_meta").store_uid;
    let server = StoreHttpServer::from_store(store.clone())
        .server_auth(StoreServerAuth::default())
        .auth_backend(make_auth(Some(Arc::clone(&clock))))
        .auth_clock(clock)
        .scope_token_secret(SECRET_A)
        .build()
        .expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    let fx = Fixture {
        handle,
        store,
        store_uid,
        now,
        client: http_client(),
    };

    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    let attenuate = |bearer: String, body: Value| {
        let client = fx.client.clone();
        let url = fx.url("/api/v1/scope-tokens/attenuate");
        async move {
            client
                .post(url)
                .bearer_auth(bearer)
                .json(&body)
                .send()
                .await
                .expect("attenuate")
                .status()
        }
    };

    // P1-1: Scope-bound callers may only self-attenuate (actor == parent.actor),
    // blocking same-namespace agent impersonation and human -> agent minting.
    let w1_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let alice_w1_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:alice--w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let alice_scoped_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "human:alice",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    for (tok, target_actor) in [
        (&w1_tok.token, "agent:lead"),
        (&alice_w1_tok.token, "agent:alice--lead"),
        (&alice_w1_tok.token, "agent:bob--lead"),
        (&alice_scoped_tok.token, "agent:team-bot"),
        (&alice_scoped_tok.token, "agent:alice--w1"),
    ] {
        assert_eq!(
            attenuate(
                tok.clone(),
                json!({
                    "actor": target_actor,
                    "read_scopes": ["proj-a"],
                    "write_scopes": ["proj-a"],
                    "expires_at_ms": BASE_NOW_MS + 10_000,
                }),
            )
            .await,
            StatusCode::FORBIDDEN,
            "target={target_actor}"
        );
    }

    // Self-attenuation succeeds for both unprefixed and owned-namespace agents,
    // and for a scope-bound human keeping their own actor.
    for (tok, same_actor) in [
        (&w1_tok.token, "agent:w1"),
        (&alice_w1_tok.token, "agent:alice--w1"),
        (&alice_scoped_tok.token, "human:alice"),
    ] {
        assert_eq!(
            attenuate(
                tok.clone(),
                json!({
                    "actor": same_actor,
                    "read_scopes": ["proj-a"],
                    "write_scopes": ["proj-a"],
                    "expires_at_ms": BASE_NOW_MS + 10_000,
                }),
            )
            .await,
            StatusCode::OK,
            "actor={same_actor}"
        );
    }

    // Unscoped owner (via_owner) may attenuate across permitted agent actors,
    // but not into another owner's agent namespace in multi-user mode.
    assert_eq!(
        attenuate(
            ALICE_TOKEN.to_string(),
            json!({
                "parent_token": alice_w1_tok.token,
                "actor": "agent:alice--sub",
                "read_scopes": ["proj-a"],
                "write_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }),
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        attenuate(
            ALICE_TOKEN.to_string(),
            json!({
                "parent_token": alice_w1_tok.token,
                "actor": "agent:bob--sub",
                "read_scopes": ["proj-a"],
                "write_scopes": ["proj-a"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }),
        )
        .await,
        StatusCode::FORBIDDEN
    );

    // P1-2 (a): alice owns proj-a and creates proj-a/bob-sub with owner human:bob.
    assert_eq!(
        fx.client
            .post(fx.url("/api/v1/scopes"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({ "scope_id": "proj-a/bob-sub", "owner": "human:bob" }))
            .send()
            .await
            .expect("create bob-owned child")
            .status(),
        StatusCode::CREATED
    );
    for child_scope in ["proj-a/bob-sub", "proj-a/bob-sub/deep"] {
        assert_eq!(
            fx.client
                .post(fx.url("/api/v1/scope-tokens"))
                .bearer_auth(ALICE_TOKEN)
                .json(&json!({
                    "actor": "agent:w1",
                    "write_scopes": [child_scope],
                    "expires_at_ms": BASE_NOW_MS + 10_000,
                }))
                .send()
                .await
                .expect("direct mint")
                .status(),
            StatusCode::FORBIDDEN,
            "direct mint {child_scope}"
        );
        assert_eq!(
            attenuate(
                ALICE_TOKEN.to_string(),
                json!({
                    "parent_token": w1_tok.token,
                    "actor": "agent:w1",
                    "write_scopes": [child_scope],
                    "expires_at_ms": BASE_NOW_MS + 10_000,
                }),
            )
            .await,
            StatusCode::FORBIDDEN,
            "via_owner {child_scope}"
        );
        for (tok, actor) in [
            (&w1_tok.token, "agent:w1"),
            (&alice_scoped_tok.token, "human:alice"),
        ] {
            assert_eq!(
                attenuate(
                    tok.clone(),
                    json!({
                        "actor": actor,
                        "write_scopes": [child_scope],
                        "expires_at_ms": BASE_NOW_MS + 10_000,
                    }),
                )
                .await,
                StatusCode::FORBIDDEN,
                "self-attenuate {actor} -> {child_scope}"
            );
        }
    }

    // Same-owner existing child and uncreated child remain allowed.
    fx.create_scope(ALICE_TOKEN, "proj-a/alice-sub").await;
    for ok_child in ["proj-a/alice-sub", "proj-a/fresh"] {
        assert_eq!(
            attenuate(
                w1_tok.token.clone(),
                json!({
                    "actor": "agent:w1",
                    "write_scopes": [ok_child],
                    "expires_at_ms": BASE_NOW_MS + 10_000,
                }),
            )
            .await,
            StatusCode::OK,
            "ok_child={ok_child}"
        );
    }

    // P1-2 (b): bob creates proj-c/sub first, then alice creates proj-c.
    fx.create_scope(BOB_TOKEN, "proj-c/sub").await;
    fx.create_scope(ALICE_TOKEN, "proj-c").await;
    let proj_c_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-c"],
            &["proj-c"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    assert_eq!(
        attenuate(
            proj_c_tok.token.clone(),
            json!({
                "actor": "agent:w1",
                "write_scopes": ["proj-c/sub"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }),
        )
        .await,
        StatusCode::FORBIDDEN
    );

    // P1-2 (c): unowned covering parent proj-u (no descriptor) cannot narrow
    // into an existing owned child proj-u/sub.
    fx.create_scope(BOB_TOKEN, "proj-u/sub").await;
    let proj_u_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-u"],
            &["proj-u"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    assert_eq!(
        attenuate(
            proj_u_tok.token.clone(),
            json!({
                "actor": "agent:w1",
                "write_scopes": ["proj-u/sub"],
                "expires_at_ms": BASE_NOW_MS + 10_000,
            }),
        )
        .await,
        StatusCode::FORBIDDEN
    );

    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scoped_reads_scan_past_hidden_events_and_avoid_inbox_or_table_etag_oracles() {
    let fx = Fixture::start().await;
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;
    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    // P2-1: Three consecutive in-scope owner-only events followed by a visible
    // in-scope event must not stall a `limit: 2` EventsSince or EventsQuery.
    let base_seq = fx.store.sync_meta().expect("meta").head_seq;
    for i in 0..3 {
        assert_eq!(
            fx.commit_bearer(
                ALICE_TOKEN,
                &put_node_req(
                    &format!("n:hidden-{i}"),
                    &["scope_id:proj-a", "visibility:owner_only"],
                    json!({ "secret": i }),
                ),
            )
            .await
            .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req(
                "n:visible-after",
                &["scope_id:proj-a"],
                json!({ "ok": true })
            ),
        )
        .await
        .status(),
        StatusCode::OK
    );

    for read in [
        StoreRead::EventsSince {
            since_seq: base_seq,
            limit: Some(2),
        },
        StoreRead::EventsQuery {
            query: EventQuery {
                since_seq: base_seq,
                limit: Some(2),
                omit_payload_body: true,
                ..Default::default()
            },
        },
    ] {
        let resp = fx
            .client
            .post(fx.url("/api/v1/read"))
            .bearer_auth(&tok_a.token)
            .json(&ReadRequest::Read {
                read,
                opts: ReadProjectionOpts::default(),
            })
            .send()
            .await
            .expect("events read");
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.expect("json");
        let StoreReadResult::Events(evs) = decode_read_result(&body) else {
            panic!("expected Events");
        };
        assert!(
            evs.iter().any(|e| e.target.contains("n:visible-after")),
            "expected scan past hidden events, got {evs:?}"
        );
        assert!(
            evs.iter().all(|e| !e.target.contains("n:hidden-")),
            "leaked hidden event: {evs:?}"
        );
    }

    // P2-2: Out-of-scope restricted `inbox:foo` (NotInbox) and `inbox:ns1:w1`
    // (self-owned inbox) must return 200 Node(None) like an absent node, while
    // foreign `inbox:ns1:lead` and malformed `inbox:` still return 403.
    for id in ["inbox:foo", "inbox:ns1:w1"] {
        assert_eq!(
            fx.commit_bearer(
                ALICE_TOKEN,
                &put_node_req(
                    id,
                    &["scope_id:proj-b", "visibility:owner_only"],
                    json!({ "secret": true }),
                ),
            )
            .await
            .status(),
            StatusCode::OK
        );
        let (st, _, body) = fx.read_node_bearer(&tok_a.token, id).await;
        assert_eq!(st, StatusCode::OK, "id={id} body={body}");
        assert_eq!(decode_read_result(&body), StoreReadResult::Node(None));
    }
    for denied in ["inbox:ns1:lead", "inbox:"] {
        let (st, _, _) = fx.read_node_bearer(&tok_a.token, denied).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "denied={denied}");
    }

    // P2-3: Scope-bound `try_read_table` uses HeadFallback ETag revisions, so
    // an unrelated node commit advancing head_seq changes its ETag.
    let spec = items_table_spec();
    fx.store.ensure_table_spec(&spec).expect("ensure table");
    let fetch_try_etag = || {
        let client = fx.client.clone();
        let url = fx.url("/api/v1/read");
        let tok = tok_a.token.clone();
        let spec = spec.clone();
        async move {
            let resp = client
                .post(url)
                .bearer_auth(tok)
                .json(&ReadRequest::TryReadTable {
                    spec,
                    read: StoreRead::TableQuery {
                        table: "scoped_items".into(),
                        query: TableQuery::default(),
                    },
                })
                .send()
                .await
                .expect("try_read_table");
            assert_eq!(resp.status(), StatusCode::OK);
            resp.headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .expect("etag")
                .to_string()
        }
    };
    let etag1 = fetch_try_etag().await;
    assert_eq!(
        fx.commit_bearer(
            ALICE_TOKEN,
            &put_node_req("n:bump-head", &["scope_id:proj-a"], json!({})),
        )
        .await
        .status(),
        StatusCode::OK
    );
    let etag2 = fetch_try_etag().await;
    assert_ne!(etag1, etag2, "expected HeadFallback ETag to track head_seq");

    fx.handle.shutdown().await.expect("shutdown");
}

fn seed_store_member(store: &Store, principal: &str, role: &str) {
    let spec = TableSpec {
        name: "store_members".into(),
        primary_key: "principal".into(),
        columns: vec![
            ColSpec::new("principal", ColType::Text),
            ColSpec::nullable("external_iss", ColType::Text),
            ColSpec::nullable("external_sub", ColType::Text),
            ColSpec::new("role", ColType::Text),
            ColSpec::new("status", ColType::Text),
            ColSpec::nullable("invited_by", ColType::Text),
            ColSpec::new("joined_at_ms", ColType::Int),
            ColSpec::new("updated_at_ms", ColType::Int),
        ],
        indexes: vec![],
        versioned: true,
    };
    store.ensure_table_spec(&spec).expect("store_members spec");
    let mut values = BTreeMap::new();
    values.insert("principal".into(), SqlVal::Text(principal.into()));
    values.insert("external_iss".into(), SqlVal::Null);
    values.insert("external_sub".into(), SqlVal::Null);
    values.insert("role".into(), SqlVal::Text(role.into()));
    values.insert("status".into(), SqlVal::Text("active".into()));
    values.insert("invited_by".into(), SqlVal::Null);
    values.insert("joined_at_ms".into(), SqlVal::Int(BASE_NOW_MS));
    values.insert("updated_at_ms".into(), SqlVal::Int(BASE_NOW_MS));
    store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::TablePut {
                table: "store_members".into(),
                pk: SqlVal::Text(principal.into()),
                values,
                actor: principal.into(),
                silent: false,
            }],
        )
        .expect("seed store member");
}

const SM_ALLOW: u8 = 0;
const SM_DENY: u8 = 1;
const SM_ERR: u8 = 2;

struct ScopedParityAuthorizer {
    sm_mode: AtomicU8,
    enforces_rbac: AtomicBool,
    allow_owner_only: AtomicBool,
    saw_synthetic_probe: AtomicBool,
    gate_targets: bool,
}

impl ScopedParityAuthorizer {
    fn new(gate_targets: bool) -> Self {
        Self {
            sm_mode: AtomicU8::new(SM_ALLOW),
            enforces_rbac: AtomicBool::new(false),
            allow_owner_only: AtomicBool::new(false),
            saw_synthetic_probe: AtomicBool::new(false),
            gate_targets,
        }
    }
}

impl ReadAuthorizer for ScopedParityAuthorizer {
    fn name(&self) -> &str {
        "scoped-parity"
    }

    fn enforces_rbac(&self, _read: Option<&StoreReadFn<'_>>) -> Result<bool, String> {
        Ok(self.enforces_rbac.load(Ordering::SeqCst))
    }

    fn allows_owner_only(
        &self,
        _ctx: &ReadAuthContext,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(self.allow_owner_only.load(Ordering::SeqCst))
    }

    fn can_read_table(
        &self,
        _ctx: &ReadAuthContext,
        table: &str,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        if table == "store_members" {
            return match self.sm_mode.load(Ordering::SeqCst) {
                SM_ALLOW => Ok(true),
                SM_DENY => Ok(false),
                _ => Err("store_members authz boom".into()),
            };
        }
        Ok(true)
    }

    fn can_read_target(
        &self,
        _ctx: &ReadAuthContext,
        req: &StoreRead,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if matches!(
            req,
            StoreRead::NodeTagEntries {
                before_ts: Some(i64::MIN),
                ..
            }
        ) {
            self.saw_synthetic_probe.store(true, Ordering::SeqCst);
        }
        if !self.gate_targets {
            return Ok(true);
        }
        match req {
            StoreRead::Edges { src, .. } if src.as_deref() == Some("n:deny-edge") => Ok(false),
            StoreRead::Edges { src, .. } if src.as_deref() == Some("n:err-edge") => {
                Err("edge boom".into())
            }
            StoreRead::Nodes { tags, .. } if tags.iter().any(|t| t == "deny-tag") => Ok(false),
            StoreRead::Nodes { tags, .. } if tags.iter().any(|t| t == "err-tag") => {
                Err("nodes boom".into())
            }
            StoreRead::TableGet {
                pk: SqlVal::Text(pk),
                ..
            } if pk == "deny" => Ok(false),
            StoreRead::TableGet {
                pk: SqlVal::Text(pk),
                ..
            } if pk == "err" => Err("table get boom".into()),
            StoreRead::TableQuery { query, .. } if query.limit == Some(7) => Ok(false),
            StoreRead::TableQuery { query, .. } if query.limit == Some(8) => {
                Err("table query boom".into())
            }
            _ => Ok(true),
        }
    }
}

async fn start_multi_user_fixture(
    authorizer: Arc<dyn ReadAuthorizer>,
    rev_epoch: &str,
) -> Fixture {
    let now = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let now_ref = Arc::clone(&now);
    let clock: ClockFn = Arc::new(move || now_ref.load(Ordering::SeqCst));
    let backend = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock)));
    impromptu_store::seed_store_owner(backend.as_ref(), "human:alice").unwrap();
    impromptu_store::seed_store_owner(backend.as_ref(), "human:bob").unwrap();
    impromptu_store::seed_store_owner(backend.as_ref(), "human:carol").unwrap();
    let store = Store::from_backend(backend);
    let store_uid = store.sync_meta().expect("sync_meta").store_uid;
    let server = StoreHttpServer::from_store(store.clone())
        .server_auth(StoreServerAuth::default())
        .read_authorizer(authorizer)
        .auth_backend(make_auth(Some(Arc::clone(&clock))))
        .auth_clock(clock)
        .scope_token_secret(SECRET_A)
        .rev_epoch(rev_epoch)
        .build()
        .expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    Fixture {
        handle,
        store,
        store_uid,
        now,
        client: http_client(),
    }
}

struct HeadEtagCtx<'a> {
    rev_epoch: &'a str,
    meta: &'a StoreSyncMeta,
    viewer: &'a str,
    acl_epoch: u64,
}

impl HeadEtagCtx<'_> {
    fn forge(&self, op: &str, req_val: &Value, revs: &str, domain_rev: u64) -> String {
        let req_hash = sha256_hex_json(req_val);
        let parts = [
            ("op", op),
            ("src", "head"),
            ("req", req_hash.as_str()),
            ("revs", revs),
        ];
        let mut h = Sha256::new();
        h.update(b"imp-store-http-qhash-v1\0");
        for s in [self.rev_epoch, self.meta.store_uid.as_str()] {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        }
        h.update(self.meta.schema_version.to_le_bytes());
        h.update(self.meta.events_floor_seq.to_le_bytes());
        h.update((parts.len() as u64).to_le_bytes());
        for (k, v) in parts {
            h.update((k.len() as u64).to_le_bytes());
            h.update(k.as_bytes());
            h.update((v.len() as u64).to_le_bytes());
            h.update(v.as_bytes());
        }
        let qhash = hex::encode(&h.finalize()[..8]);
        format_weak_etag(
            "read",
            &self.meta.store_uid,
            self.viewer,
            domain_rev,
            self.acl_epoch,
            &qhash,
        )
    }
}

async fn scoped_post_read(
    fx: &Fixture,
    bearer: &str,
    req: &ReadRequest,
    inm: Option<&str>,
) -> (StatusCode, Option<String>, Vec<u8>) {
    let mut builder = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(bearer)
        .json(req);
    if let Some(tag) = inm {
        builder = builder.header(header::IF_NONE_MATCH, tag);
    }
    let resp = builder.send().await.expect("post read");
    let status = resp.status();
    let etag = resp
        .headers()
        .get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let body = resp.bytes().await.expect("body").to_vec();
    (status, etag, body)
}

async fn probe_inbox_statuses(fx: &Fixture, bearer: &str, target: &str) -> Vec<(&'static str, StatusCode)> {
    let opts = ReadProjectionOpts::default();
    let reads = [
        (
            "Node",
            StoreRead::Node {
                id: target.to_string(),
            },
        ),
        (
            "NodeTagEntries",
            StoreRead::NodeTagEntries {
                id: Some(target.to_string()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
        ),
        (
            "Edges",
            StoreRead::Edges {
                src: Some(target.to_string()),
                dst: None,
                kind: None,
            },
        ),
    ];
    let mut out = Vec::with_capacity(4);
    for (label, read) in reads {
        let (st, _, _) = scoped_post_read(
            fx,
            bearer,
            &ReadRequest::Read {
                read,
                opts: opts.clone(),
            },
            None,
        )
        .await;
        out.push((label, st));
    }
    let tree_st = fx
        .client
        .post(fx.url("/api/v1/query"))
        .bearer_auth(bearer)
        .json(&QueryRequest::IncomingTree {
            query: IncomingTreeQuery {
                root_id: target.to_string(),
                edge_kinds: vec!["relates_to".into()],
                ..Default::default()
            },
            opts,
        })
        .send()
        .await
        .expect("incoming tree")
        .status();
    out.push(("IncomingTree", tree_st));
    out
}

#[tokio::test]
async fn scoped_inbox_target_preserves_authorizer_parity_and_no_synthetic_probe() {
    // (a) Populated MultiUser roster: human Owner and Admin narrowed/errored by
    // can_read_table("store_members") must match unscoped 403/500 across Node,
    // NodeTagEntries, Edges, and IncomingTree (with absent inbox:ns1:lead so
    // only target auth, not node-body filtering, can reject it).
    let authz = Arc::new(ScopedParityAuthorizer::new(false));
    let fx = start_multi_user_fixture(
        Arc::clone(&authz) as Arc<dyn ReadAuthorizer>,
        "epoch-mu-roster",
    )
    .await;
    seed_store_member(&fx.store, "human:alice", "owner");
    seed_store_member(&fx.store, "human:bob", "admin");
    let proj_a = fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;
    let alice_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "human:alice",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    let bob_tok = mint_scope_token(
        &SECRET_A,
        &ScopeTokenClaims {
            store_uid: fx.store_uid.clone(),
            token_id: "tid-bob-admin".into(),
            actor: "human:bob".into(),
            read_scopes: BTreeSet::from(["proj-a".into()]),
            write_scopes: BTreeSet::new(),
            epochs: BTreeMap::from([("proj-a".into(), proj_a.scope.epoch)]),
            expires_at_ms: BASE_NOW_MS + TTL_MS,
        },
    )
    .expect("mint bob admin scope token");
    let w1_tok = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    for (mode, want) in [
        (SM_ALLOW, StatusCode::OK),
        (SM_DENY, StatusCode::FORBIDDEN),
        (SM_ERR, StatusCode::INTERNAL_SERVER_ERROR),
    ] {
        authz.sm_mode.store(mode, Ordering::SeqCst);
        for (who, unscoped, scoped) in [
            ("owner", ALICE_TOKEN, alice_tok.token.as_str()),
            ("admin", BOB_TOKEN, bob_tok.as_str()),
        ] {
            let un = probe_inbox_statuses(&fx, unscoped, "inbox:ns1:lead").await;
            let sc = probe_inbox_statuses(&fx, scoped, "inbox:ns1:lead").await;
            for (kind, st) in &un {
                assert_eq!(*st, want, "unscoped {who} mode={mode} {kind}");
            }
            assert_eq!(sc, un, "scoped parity {who} mode={mode}");
        }
    }

    // (c) Out-of-scope restricted inbox:foo and own inbox:ns1:w1 stay 200
    // Node(None) (no existence oracle), while foreign/malformed return 403,
    // and can_read_target never observes a synthetic i64::MIN probe.
    authz.sm_mode.store(SM_ALLOW, Ordering::SeqCst);
    for id in ["inbox:foo", "inbox:ns1:w1"] {
        fx.store
            .commit_as(
                &Caller::store(),
                &[],
                &[CommitOp::PutNode {
                    id: Some(id.into()),
                    tags: vec!["scope_id:proj-b".into(), "visibility:owner_only".into()],
                    owner: "human:alice".into(),
                    body: json!({ "secret": true }),
                }],
            )
            .expect("seed out-of-scope inbox node");
        let (st, _, body) = fx.read_node_bearer(&w1_tok.token, id).await;
        assert_eq!(st, StatusCode::OK, "id={id} body={body}");
        assert_eq!(decode_read_result(&body), StoreReadResult::Node(None));
    }
    for denied in ["inbox:ns1:lead", "inbox:"] {
        let (st, _, _) = fx.read_node_bearer(&w1_tok.token, denied).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "denied={denied}");
    }
    assert!(
        !authz.saw_synthetic_probe.load(Ordering::SeqCst),
        "can_read_target must never see synthetic before_ts=i64::MIN probe"
    );
    fx.handle.shutdown().await.expect("shutdown");

    // (b) Empty-roster MultiUser with active RBAC: enforces_rbac +
    // can_read_table("store_members") + allows_owner_only promotes human:alice
    // to Owner on both unscoped and ScopeToken-bound inbox:ns1:lead reads.
    let empty_authz = Arc::new(ScopedParityAuthorizer::new(false));
    empty_authz.enforces_rbac.store(true, Ordering::SeqCst);
    empty_authz.allow_owner_only.store(true, Ordering::SeqCst);
    let empty_fx = start_multi_user_fixture(
        Arc::clone(&empty_authz) as Arc<dyn ReadAuthorizer>,
        "epoch-mu-empty",
    )
    .await;
    empty_fx.create_scope(ALICE_TOKEN, "proj-a").await;
    let empty_alice_tok = empty_fx
        .mint_token(
            ALICE_TOKEN,
            "human:alice",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;
    empty_fx
        .store
        .commit_as(
            &Caller::store(),
            &[],
            &[CommitOp::PutNode {
                id: Some("inbox:ns1:lead".into()),
                tags: vec!["scope_id:proj-a".into()],
                owner: "human:alice".into(),
                body: json!({ "ok": true }),
            }],
        )
        .expect("seed inbox node");
    let un = probe_inbox_statuses(&empty_fx, ALICE_TOKEN, "inbox:ns1:lead").await;
    let sc = probe_inbox_statuses(&empty_fx, &empty_alice_tok.token, "inbox:ns1:lead").await;
    for (kind, st) in &un {
        assert_eq!(*st, StatusCode::OK, "empty-roster unscoped {kind}");
    }
    assert_eq!(sc, un, "empty-roster promoted Owner scoped parity");
    assert!(
        !empty_authz.saw_synthetic_probe.load(Ordering::SeqCst),
        "can_read_target must never see synthetic before_ts=i64::MIN probe"
    );
    empty_fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scoped_forged_etag_304_and_try_read_table_enforce_target_auth() {
    let authz = Arc::new(ScopedParityAuthorizer::new(true));
    let fx = Fixture::start_with_opts("", Some(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>)).await;
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    let tok_a = fx
        .mint_token(
            ALICE_TOKEN,
            "agent:w1",
            &["proj-a"],
            &["proj-a"],
            BASE_NOW_MS + TTL_MS,
        )
        .await;

    let spec = items_table_spec();
    fx.store.ensure_table_spec(&spec).expect("ensure table");
    let mut ops = vec![CommitOp::PutNode {
        id: Some("n:pub".into()),
        tags: vec!["scope_id:proj-a".into(), "doc".into()],
        owner: "human:alice".into(),
        body: json!({ "ok": true }),
    }];
    for pk in ["allow", "deny", "err"] {
        let mut values = BTreeMap::new();
        values.insert("id".into(), SqlVal::Text(pk.into()));
        values.insert("scope_id".into(), SqlVal::Text("proj-a".into()));
        values.insert("label".into(), SqlVal::Text(pk.into()));
        ops.push(CommitOp::TablePut {
            table: "scoped_items".into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: "human:alice".into(),
            silent: false,
        });
    }
    fx.store
        .commit_as(&Caller::store(), &[], &ops)
        .expect("seed scoped data");

    // Observe the caller's own viewer tag, acl_epoch, and rev_epoch from one
    // allowed scoped read (all publicly returned to the ScopeToken holder).
    let opts = ReadProjectionOpts::default();
    let probe = fx
        .client
        .post(fx.url("/api/v1/read"))
        .bearer_auth(&tok_a.token)
        .json(&ReadRequest::Read {
            read: StoreRead::Node {
                id: "n:pub".into(),
            },
            opts: opts.clone(),
        })
        .send()
        .await
        .expect("probe");
    assert_eq!(probe.status(), StatusCode::OK);
    let rev_epoch = probe
        .headers()
        .get("x-imp-rev-epoch")
        .and_then(|v| v.to_str().ok())
        .expect("rev_epoch")
        .to_string();
    let parsed = parse_weak_etag(
        probe
            .headers()
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .expect("etag"),
    )
    .expect("parse etag");
    let meta = fx.store.sync_meta().expect("meta");
    let table_rev = fx
        .store
        .table_revs(&["scoped_items".into()])
        .expect("table_revs")
        .expect("some")["scoped_items"];
    let revs_tag = format!("scoped_items={table_rev};");
    let etag_ctx = HeadEtagCtx {
        rev_epoch: &rev_epoch,
        meta: &meta,
        viewer: &parsed.viewer,
        acl_epoch: parsed.viewer_rev,
    };

    // Anti-vacuous oracle: forged scoped ETags hit 304 on allowed
    // NodeTagEntries, Edges, and TryReadTable reads.
    for (label, read) in [
        (
            "NodeTagEntries",
            StoreRead::NodeTagEntries {
                id: Some("n:pub".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
        ),
        (
            "Edges",
            StoreRead::Edges {
                src: Some("n:pub".into()),
                dst: None,
                kind: None,
            },
        ),
    ] {
        let req_val = serde_json::to_value((&read, &opts)).unwrap();
        let forged = etag_ctx.forge("read", &req_val, "", meta.head_seq);
        let (st, _, _) = scoped_post_read(
            &fx,
            &tok_a.token,
            &ReadRequest::Read {
                read,
                opts: opts.clone(),
            },
            Some(&forged),
        )
        .await;
        assert_eq!(st, StatusCode::NOT_MODIFIED, "anti-vacuous scoped {label}");
    }

    let allow_try_read = StoreRead::TableGet {
        table: "scoped_items".into(),
        pk: SqlVal::Text("allow".into()),
    };
    let allow_try_req = ReadRequest::TryReadTable {
        spec: spec.clone(),
        read: allow_try_read.clone(),
    };
    let forged_try = etag_ctx.forge(
        "try_read_table",
        &serde_json::to_value((&spec, &allow_try_read)).unwrap(),
        &revs_tag,
        meta.head_seq,
    );
    let (st, _, _) = scoped_post_read(&fx, &tok_a.token, &allow_try_req, Some(&forged_try)).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED, "anti-vacuous scoped TryReadTable");
    let (st, got_etag, _) = scoped_post_read(&fx, &tok_a.token, &allow_try_req, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(got_etag.as_deref(), Some(forged_try.as_str()));
    let (st, _, _) =
        scoped_post_read(&fx, &tok_a.token, &allow_try_req, got_etag.as_deref()).await;
    assert_eq!(st, StatusCode::NOT_MODIFIED);

    // Scoped forged-ETag 304 must reject foreign/malformed inbox targets and
    // can_read_target denials/errors identically to wrong-rev and no-INM.
    let denied_reads: Vec<(&str, StoreRead, &str, StatusCode)> = vec![
        (
            "nte foreign inbox",
            StoreRead::NodeTagEntries {
                id: Some("inbox:ns1:lead".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "nte malformed inbox",
            StoreRead::NodeTagEntries {
                id: Some("inbox:".into()),
                tag: None,
                before_ts: None,
                before_id: None,
                limit: Some(10),
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "edges src foreign inbox",
            StoreRead::Edges {
                src: Some("inbox:ns1:lead".into()),
                dst: None,
                kind: None,
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "edges dst node:inbox foreign",
            StoreRead::Edges {
                src: None,
                dst: Some("node:inbox:ns1:lead".into()),
                kind: None,
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "edges dst malformed node:inbox",
            StoreRead::Edges {
                src: None,
                dst: Some("node:inbox:".into()),
                kind: None,
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "edges deny",
            StoreRead::Edges {
                src: Some("n:deny-edge".into()),
                dst: None,
                kind: None,
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "edges err",
            StoreRead::Edges {
                src: Some("n:err-edge".into()),
                dst: None,
                kind: None,
            },
            "",
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "nodes deny",
            StoreRead::Nodes {
                owner: None,
                tags: vec!["deny-tag".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                limit: Some(10),
                order_by: None,
            },
            "",
            StatusCode::FORBIDDEN,
        ),
        (
            "nodes err",
            StoreRead::Nodes {
                owner: None,
                tags: vec!["err-tag".into()],
                any_tags: vec![],
                exclude_tags: vec![],
                limit: Some(10),
                order_by: None,
            },
            "",
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "table_get deny",
            StoreRead::TableGet {
                table: "scoped_items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            revs_tag.as_str(),
            StatusCode::FORBIDDEN,
        ),
        (
            "table_get err",
            StoreRead::TableGet {
                table: "scoped_items".into(),
                pk: SqlVal::Text("err".into()),
            },
            revs_tag.as_str(),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (label, read, revs, want) in denied_reads {
        let req_val = serde_json::to_value((&read, &opts)).unwrap();
        let req = ReadRequest::Read {
            read,
            opts: opts.clone(),
        };
        let exact = etag_ctx.forge("read", &req_val, revs, meta.head_seq);
        let wrong = etag_ctx.forge("read", &req_val, revs, meta.head_seq + 9_999);
        let sweep = (0..=meta.head_seq)
            .map(|r| etag_ctx.forge("read", &req_val, revs, r))
            .collect::<Vec<_>>()
            .join(", ");
        let no_inm = scoped_post_read(&fx, &tok_a.token, &req, None).await;
        let with_exact = scoped_post_read(&fx, &tok_a.token, &req, Some(&exact)).await;
        let with_wrong = scoped_post_read(&fx, &tok_a.token, &req, Some(&wrong)).await;
        let with_sweep = scoped_post_read(&fx, &tok_a.token, &req, Some(&sweep)).await;
        assert_eq!(no_inm.0, want, "scoped {label}: no INM");
        assert!(no_inm.1.is_none(), "scoped {label}: unexpected ETag");
        assert_eq!(with_exact, no_inm, "scoped {label}: exact forged ETag");
        assert_eq!(with_wrong, no_inm, "scoped {label}: wrong rev ETag");
        assert_eq!(with_sweep, no_inm, "scoped {label}: sweep forged ETag");
    }

    // Scoped TryReadTable enforces can_read_target (with and without matching
    // If-None-Match) and rejects invalid TableSpec after target auth.
    let invalid_spec = TableSpec::new("scoped_items", "id", vec![]);
    let try_cases: Vec<(&str, TableSpec, StoreRead, StatusCode)> = vec![
        (
            "try get deny",
            spec.clone(),
            StoreRead::TableGet {
                table: "scoped_items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            StatusCode::FORBIDDEN,
        ),
        (
            "try get err",
            spec.clone(),
            StoreRead::TableGet {
                table: "scoped_items".into(),
                pk: SqlVal::Text("err".into()),
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "try query deny",
            spec.clone(),
            StoreRead::TableQuery {
                table: "scoped_items".into(),
                query: TableQuery {
                    limit: Some(7),
                    ..Default::default()
                },
            },
            StatusCode::FORBIDDEN,
        ),
        (
            "try query err",
            spec.clone(),
            StoreRead::TableQuery {
                table: "scoped_items".into(),
                query: TableQuery {
                    limit: Some(8),
                    ..Default::default()
                },
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
        (
            "try invalid spec query",
            invalid_spec.clone(),
            StoreRead::TableQuery {
                table: "scoped_items".into(),
                query: TableQuery {
                    limit: Some(5),
                    ..Default::default()
                },
            },
            StatusCode::BAD_REQUEST,
        ),
        (
            "try denied target before invalid spec",
            invalid_spec,
            StoreRead::TableGet {
                table: "scoped_items".into(),
                pk: SqlVal::Text("deny".into()),
            },
            StatusCode::FORBIDDEN,
        ),
    ];
    for (label, case_spec, read, want) in try_cases {
        let req_val = serde_json::to_value((&case_spec, &read)).unwrap();
        let req = ReadRequest::TryReadTable {
            spec: case_spec,
            read,
        };
        let exact = etag_ctx.forge("try_read_table", &req_val, &revs_tag, meta.head_seq);
        let no_inm = scoped_post_read(&fx, &tok_a.token, &req, None).await;
        let with_exact = scoped_post_read(&fx, &tok_a.token, &req, Some(&exact)).await;
        assert_eq!(no_inm.0, want, "scoped {label}: no INM");
        assert!(no_inm.1.is_none(), "scoped {label}: unexpected ETag");
        assert_eq!(with_exact, no_inm, "scoped {label}: exact forged ETag");
    }

    assert!(!authz.saw_synthetic_probe.load(Ordering::SeqCst));
    fx.handle.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn scoped_try_read_table_http_blocks_omitted_and_retyped_scope_id() {
    let fx = Fixture::start().await;
    let alice = Caller::human("alice").unwrap();
    fx.create_scope(ALICE_TOKEN, "proj-a").await;
    fx.create_scope(ALICE_TOKEN, "proj-b").await;

    let full_spec = TableSpec::new(
        "secrets",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::nullable("scope_id", ColType::Text),
            ColSpec::new("secret", ColType::Text),
        ],
    )
    .with_versioned(true);
    let omit_spec = TableSpec::new(
        "secrets",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("secret", ColType::Text),
        ],
    )
    .with_versioned(true);
    let plain_spec = TableSpec::new(
        "plain",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::nullable("note", ColType::Text),
        ],
    )
    .with_versioned(true);
    let plain_declared_scope = TableSpec::new(
        "plain",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::nullable("note", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
        ],
    )
    .with_versioned(true);
    fx.store.ensure_table_spec(&full_spec).unwrap();
    fx.store.ensure_table_spec(&plain_spec).unwrap();

    let mk_put = |table: &str, id: &str, extra: Vec<(&str, SqlVal)>| {
        let mut values = BTreeMap::from([("id".to_string(), SqlVal::Text(id.to_string()))]);
        for (k, v) in extra {
            values.insert(k.to_string(), v);
        }
        CommitOp::TablePut {
            table: table.to_string(),
            pk: SqlVal::Text(id.to_string()),
            values,
            actor: OMITTED_ACTOR.into(),
            silent: true,
        }
    };

    let mut ops: Vec<CommitOp> = (0..10)
        .map(|i| {
            mk_put(
                "secrets",
                &format!("0-b-{i:02}"),
                vec![
                    ("scope_id", SqlVal::Text("proj-b".into())),
                    ("secret", SqlVal::Text(format!("hidden-{i}"))),
                ],
            )
        })
        .collect();
    for (id, sv, secret) in [
        ("r-a", SqlVal::Text("proj-a".into()), "sec-a"),
        ("r-b", SqlVal::Text("proj-b".into()), "sec-b"),
        ("r-bad", SqlVal::Text("BAD".into()), "sec-bad"),
        ("r-def", SqlVal::Text("default".into()), "sec-def"),
        ("r-empty", SqlVal::Text(String::new()), "sec-empty"),
        ("r-null", SqlVal::Null, "sec-null"),
        ("r-thread", SqlVal::Text("thread:t1".into()), "sec-thread"),
    ] {
        ops.push(mk_put(
            "secrets",
            id,
            vec![("scope_id", sv), ("secret", SqlVal::Text(secret.into()))],
        ));
    }
    ops.push(mk_put("plain", "p1", vec![("note", SqlVal::Null)]));
    ops.push(mk_put("plain", "p2", vec![("note", SqlVal::Text("hi".into()))]));
    fx.store.commit_as(&alice, &[], &ops).unwrap();

    let exp = BASE_NOW_MS + TTL_MS;
    let tok_def = fx.mint_token(ALICE_TOKEN, "agent:w1", &["default"], &[], exp).await;
    let tok_def_a = fx
        .mint_token(ALICE_TOKEN, "agent:w1", &["default", "proj-a"], &[], exp)
        .await;
    let tok_a = fx.mint_token(ALICE_TOKEN, "agent:w1", &["proj-a"], &[], exp).await;
    let tok_empty = fx.mint_token(ALICE_TOKEN, "agent:w1", &[], &["proj-a"], exp).await;

    let post_try = |bearer: &str, spec: &TableSpec, read: StoreRead| {
        let req = ReadRequest::TryReadTable {
            spec: spec.clone(),
            read,
        };
        let bearer = bearer.to_string();
        let fx_ref = &fx;
        async move { scoped_post_read(fx_ref, &bearer, &req, None).await }
    };
    let decode_opt = |bytes: &[u8]| -> Option<StoreReadResult> {
        let v: Value = serde_json::from_slice(bytes).expect("json body");
        serde_json::from_value(v["result"].clone()).expect("decode Option<StoreReadResult>")
    };
    let ids_of = |res: Option<StoreReadResult>| -> Vec<String> {
        let Some(StoreReadResult::TableRows(rows)) = res else {
            panic!("expected TableRows, got {res:?}");
        };
        rows.into_iter()
            .map(|r| {
                assert!(!r.columns.contains_key("scope_id"), "scope_id leaked in projection");
                match r.columns.get("id") {
                    Some(SqlVal::Text(s)) => s.clone(),
                    other => panic!("expected text id, got {other:?}"),
                }
            })
            .collect()
    };

    for (tok, expected) in [
        (&tok_def.token, &["r-def", "r-thread"][..]),
        (&tok_def_a.token, &["r-a", "r-def", "r-thread"][..]),
    ] {
        let (st, _, body) = post_try(
            tok,
            &omit_spec,
            StoreRead::TableQuery {
                table: "secrets".into(),
                query: TableQuery::new().limit(5),
            },
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(ids_of(decode_opt(&body)), expected);

        for id in ["r-a", "r-b", "r-bad", "r-def", "r-empty", "r-null", "r-thread"] {
            let (st, _, body) = post_try(
                tok,
                &omit_spec,
                StoreRead::TableGet {
                    table: "secrets".into(),
                    pk: SqlVal::Text(id.into()),
                },
            )
            .await;
            assert_eq!(st, StatusCode::OK);
            let Some(StoreReadResult::TableRow(row)) = decode_opt(&body) else {
                panic!("expected TableRow for {id}");
            };
            if expected.contains(&id) {
                let row = row.unwrap_or_else(|| panic!("missing {id}"));
                assert!(!row.columns.contains_key("scope_id"));
            } else {
                assert!(row.is_none(), "leaked {id}");
            }
        }

        for bad_q in [
            TableQuery::new().filter(Filter::eq("scope_id", "default")),
            TableQuery::new().order_by(OrderBy::asc("scope_id")),
        ] {
            let (st, _, _) = post_try(
                tok,
                &omit_spec,
                StoreRead::TableQuery {
                    table: "secrets".into(),
                    query: bad_q,
                },
            )
            .await;
            assert_eq!(st, StatusCode::BAD_REQUEST);
        }
    }

    // Unscoped table, caller-declared scope_id on unscoped table, absent table, and invalid pk.
    let (st, _, body) = post_try(
        &tok_def.token,
        &plain_spec,
        StoreRead::TableGet {
            table: "plain".into(),
            pk: SqlVal::Text("p1".into()),
        },
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(matches!(decode_opt(&body), Some(StoreReadResult::TableRow(Some(_)))));

    let (st, _, body) = post_try(
        &tok_def.token,
        &plain_spec,
        StoreRead::TableQuery {
            table: "plain".into(),
            query: TableQuery::new(),
        },
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ids_of(decode_opt(&body)), ["p1", "p2"]);

    for tok in [&tok_a.token, &tok_empty.token] {
        let (st, _, body) = post_try(
            tok,
            &plain_spec,
            StoreRead::TableGet {
                table: "plain".into(),
                pk: SqlVal::Text("p1".into()),
            },
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(decode_opt(&body), Some(StoreReadResult::TableRow(None)));

        let (st, _, body) = post_try(
            tok,
            &plain_spec,
            StoreRead::TableQuery {
                table: "plain".into(),
                query: TableQuery::new(),
            },
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(decode_opt(&body), Some(StoreReadResult::TableRows(Vec::new())));

        let (st, _, _) = post_try(
            tok,
            &plain_spec,
            StoreRead::TableGet {
                table: "plain".into(),
                pk: SqlVal::Int(9),
            },
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);
    }

    for tok in [&tok_def.token, &tok_a.token] {
        let (st, _, body) = post_try(
            tok,
            &plain_declared_scope,
            StoreRead::TableQuery {
                table: "plain".into(),
                query: TableQuery::new(),
            },
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(decode_opt(&body), Some(StoreReadResult::TableRows(Vec::new())));
    }

    let absent_omit = TableSpec::new("missing_tbl", "id", vec![ColSpec::new("id", ColType::Text)]);
    let absent_scoped = TableSpec::new(
        "missing_tbl",
        "id",
        vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("scope_id", ColType::Text),
        ],
    );
    for (tok, spec) in [
        (&tok_def.token, &absent_omit),
        (&tok_a.token, &absent_scoped),
    ] {
        let (st, _, body) = post_try(
            tok,
            spec,
            StoreRead::TableQuery {
                table: "missing_tbl".into(),
                query: TableQuery::new(),
            },
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(decode_opt(&body), None);
    }

    // HttpStoreBackend parity for omitted scope_id, unscoped table, and absent table.
    let base = fx.handle.base_url().to_string();
    let cfg_def = HttpStoreClientConfig::new(&base, BearerToken::new(tok_def.token).unwrap());
    let cfg_def_a = HttpStoreClientConfig::new(&base, BearerToken::new(tok_def_a.token).unwrap());
    let cfg_a = HttpStoreClientConfig::new(&base, BearerToken::new(tok_a.token).unwrap());
    tokio::task::spawn_blocking(move || {
        let be_def = HttpStoreBackend::connect(cfg_def).expect("connect def");
        let be_def_a = HttpStoreBackend::connect(cfg_def_a).expect("connect def+a");
        let be_a = HttpStoreBackend::connect(cfg_a).expect("connect a");

        for (be, expected) in [
            (&be_def, &["r-def", "r-thread"][..]),
            (&be_def_a, &["r-a", "r-def", "r-thread"][..]),
        ] {
            let res = be
                .try_read_table_spec(
                    &omit_spec,
                    StoreRead::TableQuery {
                        table: "secrets".into(),
                        query: TableQuery::new().limit(5),
                    },
                )
                .expect("try_read_table_spec");
            assert_eq!(ids_of(res), expected);
            assert_eq!(
                be.try_read_table_spec(
                    &omit_spec,
                    StoreRead::TableGet {
                        table: "secrets".into(),
                        pk: SqlVal::Text("r-b".into()),
                    },
                )
                .expect("get r-b"),
                Some(StoreReadResult::TableRow(None))
            );
            assert!(be
                .try_read_table_spec(
                    &omit_spec,
                    StoreRead::TableQuery {
                        table: "secrets".into(),
                        query: TableQuery::new().filter(Filter::eq("scope_id", "default")),
                    },
                )
                .is_err());
        }

        assert_eq!(
            ids_of(
                be_def
                    .try_read_table_spec(
                        &plain_spec,
                        StoreRead::TableQuery {
                            table: "plain".into(),
                            query: TableQuery::new(),
                        },
                    )
                    .expect("plain query")
            ),
            ["p1", "p2"]
        );
        assert_eq!(
            be_def
                .try_read_table_spec(
                    &absent_omit,
                    StoreRead::TableQuery {
                        table: "missing_tbl".into(),
                        query: TableQuery::new(),
                    },
                )
                .expect("absent def"),
            None
        );
        assert_eq!(
            be_a.try_read_table_spec(
                &absent_scoped,
                StoreRead::TableQuery {
                    table: "missing_tbl".into(),
                    query: TableQuery::new(),
                },
            )
            .expect("absent a"),
            None
        );
    })
    .await
    .expect("join");

    fx.handle.shutdown().await.expect("shutdown");
}

struct RemoteRpcSpyBackend {
    inner: Arc<dyn StoreBackend>,
    commits: std::sync::atomic::AtomicUsize,
    ensures: std::sync::atomic::AtomicUsize,
}

impl RemoteRpcSpyBackend {
    fn new(inner: Arc<dyn StoreBackend>) -> Self {
        Self {
            inner,
            commits: std::sync::atomic::AtomicUsize::new(0),
            ensures: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl StoreBackend for RemoteRpcSpyBackend {
    fn ensure_table(&self, schema: &impromptu_store::TableSchema) -> Result<(), String> {
        self.ensures.fetch_add(1, Ordering::SeqCst);
        self.inner.ensure_table(schema)
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        self.ensures.fetch_add(1, Ordering::SeqCst);
        self.inner.ensure_table_spec(spec)
    }

    fn commit(
        &self,
        pre: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit(pre, ops)
    }

    fn commit_as_caller(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        delegated_tags: &[String],
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit_as_caller(caller, pre, ops, delegated_tags)
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        pre: &[Precondition],
        ops: &[CommitOp],
        meta: &impromptu_store::CommitMeta,
    ) -> Result<impromptu_store::CommitResult, impromptu_store::CommitError> {
        self.commits.fetch_add(1, Ordering::SeqCst);
        self.inner.commit_with_meta(caller, pre, ops, meta)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.inner.read(req)
    }

    fn try_read_table(
        &self,
        schema: &impromptu_store::TableSchema,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table(schema, req)
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        self.inner.try_read_table_spec(spec, req)
    }

    fn subscribe(&self, handles: &[Handle]) -> impromptu_store::StoreSubscription {
        self.inner.subscribe(handles)
    }

    fn subscribe_all(&self) -> impromptu_store::StoreSubscription {
        self.inner.subscribe_all()
    }

    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn is_remote_rpc(&self) -> bool {
        true
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        self.inner.deleted_node_tags(id)
    }
}

fn http_node_mutation_ops(
    target: &str,
    tags: &[&str],
    body: Value,
    patch: Value,
    remove_tag: &str,
) -> Vec<(&'static str, CommitOp)> {
    vec![
        (
            "PutNode",
            CommitOp::PutNode {
                id: Some(target.to_string()),
                tags: tags.iter().map(|t| (*t).to_string()).collect(),
                owner: OMITTED_ACTOR.into(),
                body,
            },
        ),
        (
            "PatchNode",
            CommitOp::PatchNode {
                id: target.to_string(),
                patch,
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "DeleteNode",
            CommitOp::DeleteNode {
                id: target.to_string(),
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "AddTags",
            CommitOp::AddTags {
                id: target.to_string(),
                tags: vec!["extra".into()],
                actor: OMITTED_ACTOR.into(),
            },
        ),
        (
            "RemoveTags",
            CommitOp::RemoveTags {
                id: target.to_string(),
                tags: vec![remove_tag.to_string()],
                actor: OMITTED_ACTOR.into(),
            },
        ),
    ]
}

async fn start_control_plane_http_fixture(
    mode: &str,
) -> (Fixture, Store, Option<Arc<RemoteRpcSpyBackend>>) {
    let now = Arc::new(AtomicI64::new(BASE_NOW_MS));
    let now_ref = Arc::clone(&now);
    let clock: ClockFn = Arc::new(move || now_ref.load(Ordering::SeqCst));
    let raw = Arc::new(MemoryBackend::new().with_clock(Arc::clone(&clock)));
    let backing = Store::from_backend(raw.clone());
    let (server_store, spy) = match mode {
        "hooked" => (backing.clone(), None),
        "unhooked" => (Store::from_backend_unhooked(raw), None),
        "remote_rpc" => {
            let spy = Arc::new(RemoteRpcSpyBackend::new(backing.as_hooked_backend()));
            let st = Store::from_backend_unhooked(Arc::clone(&spy) as Arc<dyn StoreBackend>);
            assert!(st.hooks().is_none() && st.backend().is_remote_rpc());
            (st, Some(spy))
        }
        other => panic!("unknown mode {other}"),
    };
    let auth = make_auth(Some(Arc::clone(&clock)));
    auth.insert(
        "tok-agent-lead",
        TokenGrant::bearer(Principal::parse("agent:lead").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let store_uid = server_store.sync_meta().expect("sync_meta").store_uid;
    let server = StoreHttpServer::from_store(server_store.clone())
        .auth_backend(auth)
        .auth_clock(clock)
        .scope_token_secret(SECRET_A)
        .sse_heartbeat_interval(Duration::from_secs(60))
        .sse_revocation_poll_interval(Duration::from_secs(60))
        .build()
        .expect("build server");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let handle = server.spawn(listener).expect("spawn");
    (
        Fixture {
            handle,
            store: server_store,
            store_uid,
            now,
            client: http_client(),
        },
        backing,
        spy,
    )
}

#[tokio::test]
async fn scoped_http_blocks_global_control_plane_and_atomic_store_members_ensure() {
    use impromptu_store::policy::{PolicyDocBundle, ALL_POLICY_NODE_IDS, STORE_META_NODE_ID};

    const SEAL: &str = "system:host_seal_key";
    const MAINT: &str = "system:maintenance";
    const LEAD_TOKEN: &str = "tok-agent-lead";
    let default_docs = PolicyDocBundle::default().to_raw_docs().unwrap();
    let mut owner_targets: Vec<&str> = vec![STORE_META_NODE_ID, MAINT, SEAL];
    owner_targets.extend_from_slice(&ALL_POLICY_NODE_IDS);

    let sm_spec = |name: &str| {
        TableSpec::new(
            name,
            "principal",
            vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
                ColSpec::nullable("scope_id", ColType::Text),
            ],
        )
        .with_versioned(true)
    };
    let normal_spec = items_table_spec();

    for mode in ["hooked", "unhooked", "remote_rpc"] {
        let (fx, backing, spy) = start_control_plane_http_fixture(mode).await;
        backing.create_scope(&Caller::store(), "proj-a", "human:alice").expect("create proj-a");
        backing.create_scope(&Caller::store(), "default", "human:alice").expect("create default");

        let mut tokens = Vec::new();
        for scope in ["proj-a", "default"] {
            let lead_tok = fx
                .mint_token(ALICE_TOKEN, "agent:lead", &[scope], &[scope], BASE_NOW_MS + TTL_MS)
                .await
                .token;
            let owner_tok = fx
                .mint_token(ALICE_TOKEN, "human:alice", &[scope], &[scope], BASE_NOW_MS + TTL_MS)
                .await
                .token;
            let w1_tok = fx
                .mint_token(ALICE_TOKEN, "agent:w1", &[scope], &[scope], BASE_NOW_MS + TTL_MS)
                .await
                .token;
            tokens.push((scope, lead_tok, owner_tok, w1_tok));
        }

        // Atomic POST /api/v1/tables/ensure: [normal_table, store_members] (and padded/uppercase)
        // returns 403 and leaves normal_table and store_members uncreated (0 DDL).
        for (scope, _, owner_tok, w1_tok) in &tokens {
            for (who, tok) in [("owner", owner_tok), ("agent", w1_tok)] {
                for bad_name in ["store_members", " STORE_MEMBERS "] {
                    if let Some(ref s) = spy {
                        s.ensures.store(0, Ordering::SeqCst);
                    }
                    let resp = fx
                        .client
                        .post(fx.url("/api/v1/tables/ensure"))
                        .bearer_auth(tok)
                        .json(&json!({ "tables": [normal_spec, sm_spec(bad_name)] }))
                        .send()
                        .await
                        .expect("tables/ensure");
                    assert_eq!(
                        resp.status(),
                        StatusCode::FORBIDDEN,
                        "{mode}/{scope}/{who}/{bad_name:?}"
                    );
                    let body: Value = resp.json().await.expect("json");
                    assert_eq!(body["code"], "E_PERMISSION_DENIED");
                    if let Some(ref s) = spy {
                        assert_eq!(s.ensures.load(Ordering::SeqCst), 0);
                    }
                }
            }
        }
        for spec in [&normal_spec, &sm_spec("store_members")] {
            assert_eq!(
                backing
                    .try_read_table_spec(
                        spec,
                        StoreRead::TableQuery {
                            table: spec.name.clone(),
                            query: TableQuery::new(),
                        },
                    )
                    .unwrap(),
                None,
                "{mode}: {} must remain uncreated after rejected mixed batch",
                spec.name
            );
        }

        // Global control-plane node ops via POST /api/v1/commit: identical 403 absent vs present.
        let mut expected_403: Option<Value> = None;
        for phase in ["absent", "present"] {
            if phase == "present" {
                backing.seed_owner("human:alice").unwrap();
                let r = fx
                    .commit_bearer(
                        LEAD_TOKEN,
                        &put_node_req(
                            SEAL,
                            &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                            json!({ "key_id": "k1" }),
                        ),
                    )
                    .await;
                assert_eq!(r.status(), StatusCode::OK, "{mode}: unscoped lead seal key");
                let mut ops = vec![
                    CommitOp::PutNode {
                        id: Some(STORE_META_NODE_ID.into()),
                        tags: vec!["kind:policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "profile": "personal" }),
                    },
                    CommitOp::PutNode {
                        id: Some(MAINT.into()),
                        tags: vec!["kind:system".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: json!({ "draining": false }),
                    },
                ];
                for pid in ALL_POLICY_NODE_IDS {
                    ops.push(CommitOp::PutNode {
                        id: Some(pid.into()),
                        tags: vec!["policy".into()],
                        owner: OMITTED_ACTOR.into(),
                        body: default_docs[pid].clone(),
                    });
                }
                let r = fx
                    .commit_bearer(
                        ALICE_TOKEN,
                        &CommitRequest {
                            ops,
                            ..Default::default()
                        },
                    )
                    .await;
                assert_eq!(r.status(), StatusCode::OK, "{mode}: unscoped owner seed");
            }

            let head_before = backing.head_seq().unwrap();
            if let Some(ref s) = spy {
                s.commits.store(0, Ordering::SeqCst);
            }

            for (scope, lead_tok, owner_tok, _) in &tokens {
                for target in [SEAL, " system:host_seal_key "] {
                    for pre in [
                        vec![],
                        vec![Precondition::NodeVersion {
                            id: target.into(),
                            expected: 0,
                        }],
                        vec![Precondition::NodeVersion {
                            id: target.into(),
                            expected: 1,
                        }],
                    ] {
                        for (op_name, op) in http_node_mutation_ops(
                            target,
                            &["kind:system", "kind:host_seal_key", "visibility:owner_only"],
                            json!({ "key_id": "scoped" }),
                            json!({ "key_id": "scoped" }),
                            "kind:system",
                        ) {
                            let resp = fx
                                .commit_bearer(
                                    lead_tok,
                                    &CommitRequest {
                                        preconditions: pre.clone(),
                                        ops: vec![op],
                                        ..Default::default()
                                    },
                                )
                                .await;
                            assert_eq!(
                                resp.status(),
                                StatusCode::FORBIDDEN,
                                "{mode}/{phase}/{scope}/lead/{op_name}/{target:?}"
                            );
                            let body: Value = resp.json().await.expect("json");
                            assert_eq!(body["code"], "E_PERMISSION_DENIED");
                            let want = expected_403.get_or_insert_with(|| body.clone());
                            assert_eq!(&body, want, "{mode}/{phase}/{scope}/lead/{op_name}");
                        }
                    }
                }
                for &nid in &owner_targets {
                    let padded = format!(" {nid} ");
                    let (tags, body_val, patch_val, rm): (&[&str], Value, Value, &str) =
                        if nid == SEAL {
                            (
                                &["kind:system", "visibility:owner_only"],
                                json!({ "key_id": "scoped" }),
                                json!({ "key_id": "scoped" }),
                                "kind:system",
                            )
                        } else if nid == STORE_META_NODE_ID {
                            (
                                &["kind:policy"],
                                json!({ "profile": "personal" }),
                                json!({ "profile": "personal" }),
                                "kind:policy",
                            )
                        } else if nid == MAINT {
                            (
                                &["kind:system"],
                                json!({ "draining": true }),
                                json!({ "draining": true }),
                                "kind:system",
                            )
                        } else {
                            (&["policy"], default_docs[nid].clone(), json!({}), "policy")
                        };
                    for target in [nid, padded.as_str()] {
                        for pre in [
                            vec![],
                            vec![Precondition::NodeVersion {
                                id: target.into(),
                                expected: 0,
                            }],
                            vec![Precondition::NodeVersion {
                                id: target.into(),
                                expected: 1,
                            }],
                        ] {
                            for (op_name, op) in http_node_mutation_ops(
                                target,
                                tags,
                                body_val.clone(),
                                patch_val.clone(),
                                rm,
                            ) {
                                let resp = fx
                                    .commit_bearer(
                                        owner_tok,
                                        &CommitRequest {
                                            preconditions: pre.clone(),
                                            ops: vec![op],
                                            ..Default::default()
                                        },
                                    )
                                    .await;
                                assert_eq!(
                                    resp.status(),
                                    StatusCode::FORBIDDEN,
                                    "{mode}/{phase}/{scope}/owner/{op_name}/{target:?}"
                                );
                                let body: Value = resp.json().await.expect("json");
                                assert_eq!(
                                    Some(&body),
                                    expected_403.as_ref(),
                                    "{mode}/{phase}/{scope}/owner/{op_name}/{target:?}"
                                );
                            }
                        }
                    }
                }
            }
            assert_eq!(backing.head_seq().unwrap(), head_before, "{mode}/{phase}: 0 writes");
            if let Some(ref s) = spy {
                assert_eq!(s.commits.load(Ordering::SeqCst), 0, "{mode}/{phase}: 0 forwarded");
            }
        }

        // Scoped store_members Table{Put,Patch,Delete} over HTTP (even with scope_id column).
        let r = fx
            .client
            .post(fx.url("/api/v1/tables/ensure"))
            .bearer_auth(ALICE_TOKEN)
            .json(&json!({ "tables": [sm_spec("store_members")] }))
            .send()
            .await
            .expect("unscoped ensure store_members");
        assert_eq!(r.status(), StatusCode::OK, "{mode}: unscoped ensure store_members");
        let head_before = backing.head_seq().unwrap();
        if let Some(ref s) = spy {
            s.commits.store(0, Ordering::SeqCst);
        }
        for (scope, _, owner_tok, _) in &tokens {
            for tbl in ["store_members", " STORE_MEMBERS "] {
                for op in [
                    CommitOp::TablePut {
                        table: tbl.into(),
                        pk: SqlVal::Text("human:eve".into()),
                        values: BTreeMap::from([
                            ("principal".into(), SqlVal::Text("human:eve".into())),
                            ("role".into(), SqlVal::Text("owner".into())),
                            ("status".into(), SqlVal::Text("active".into())),
                            ("scope_id".into(), SqlVal::Text("proj-a".into())),
                        ]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                    CommitOp::TablePatch {
                        table: tbl.into(),
                        pk: SqlVal::Text("human:eve".into()),
                        fields: BTreeMap::from([("role".into(), SqlVal::Text("owner".into()))]),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                    CommitOp::TableDelete {
                        table: tbl.into(),
                        pk: SqlVal::Text("human:eve".into()),
                        actor: OMITTED_ACTOR.into(),
                        silent: false,
                    },
                ] {
                    let resp = fx
                        .commit_bearer(
                            owner_tok,
                            &CommitRequest {
                                ops: vec![op],
                                ..Default::default()
                            },
                        )
                        .await;
                    assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{mode}/{scope}/{tbl:?}");
                    let body: Value = resp.json().await.expect("json");
                    assert_eq!(Some(&body), expected_403.as_ref());
                }
            }
        }
        assert_eq!(backing.head_seq().unwrap(), head_before, "{mode}: 0 store_members writes");
        if let Some(ref s) = spy {
            assert_eq!(s.commits.load(Ordering::SeqCst), 0);
        }

        // Allowed scoped writes + normal table ensure.
        let proj_owner_tok = &tokens[0].2;
        let proj_lead_tok = &tokens[0].1;
        let r = fx
            .client
            .post(fx.url("/api/v1/tables/ensure"))
            .bearer_auth(proj_owner_tok)
            .json(&json!({ "tables": [normal_spec] }))
            .send()
            .await
            .expect("ensure normal");
        assert_eq!(r.status(), StatusCode::OK, "{mode}: scoped normal table ensure");
        for (tok, id, tags, body) in [
            (proj_owner_tok, "policy:scope:proj-a:pkg", &["policy"][..], json!({ "ok": true })),
            (proj_owner_tok, "policy:app.setting", &["policy"][..], json!({ "v": 1 })),
            (proj_lead_tok, "system:cloud_health", &["kind:system"][..], json!({ "ok": true })),
        ] {
            let r = fx.commit_bearer(tok, &put_node_req(id, tags, body)).await;
            assert_eq!(r.status(), StatusCode::OK, "{mode}: allowed scoped write {id}");
        }

        // Precedence: actor mismatch (403), expired (401), epoch-revoked (403 E_EPOCH_REVOKED).
        let cp_req = put_node_req(MAINT, &["kind:system"], json!({ "draining": true }));
        let mismatch = fx
            .client
            .post(fx.url("/api/v1/commit"))
            .bearer_auth(BOB_TOKEN)
            .header(SCOPE_TOKEN_HEADER, proj_owner_tok)
            .json(&cp_req)
            .send()
            .await
            .expect("mismatch");
        assert_eq!(mismatch.status(), StatusCode::FORBIDDEN);
        let mismatch_body: Value = mismatch.json().await.expect("json");
        assert_eq!(mismatch_body["error"], "scope token actor mismatch");

        fx.now.store(BASE_NOW_MS + TTL_MS + 1, Ordering::SeqCst);
        let exp_commit = fx.commit_bearer(proj_owner_tok, &cp_req).await;
        assert_eq!(exp_commit.status(), StatusCode::UNAUTHORIZED, "{mode}: expired commit");
        let exp_ensure = fx
            .client
            .post(fx.url("/api/v1/tables/ensure"))
            .bearer_auth(proj_owner_tok)
            .json(&json!({ "tables": [normal_spec, sm_spec("store_members")] }))
            .send()
            .await
            .expect("expired ensure");
        assert_eq!(exp_ensure.status(), StatusCode::UNAUTHORIZED, "{mode}: expired ensure");
        fx.now.store(BASE_NOW_MS, Ordering::SeqCst);

        // Scoped owner can still update policy:scope:proj-a (bumping epoch 1 -> 2).
        let bump = fx
            .commit_bearer(
                proj_owner_tok,
                &put_node_req(
                    "policy:scope:proj-a",
                    &["policy"],
                    json!({ "scope_id": "proj-a", "epoch": 2, "owner": "human:alice" }),
                ),
            )
            .await;
        assert_eq!(bump.status(), StatusCode::OK, "{mode}: scoped owner bumps policy:scope:proj-a");

        let rev_commit = fx.commit_bearer(proj_owner_tok, &cp_req).await;
        assert_eq!(rev_commit.status(), StatusCode::FORBIDDEN, "{mode}: revoked commit");
        let rev_commit_body: Value = rev_commit.json().await.expect("json");
        assert_eq!(rev_commit_body["code"], "E_EPOCH_REVOKED");

        let rev_ensure = fx
            .client
            .post(fx.url("/api/v1/tables/ensure"))
            .bearer_auth(proj_owner_tok)
            .json(&json!({ "tables": [normal_spec, sm_spec("store_members")] }))
            .send()
            .await
            .expect("revoked ensure");
        assert_eq!(rev_ensure.status(), StatusCode::FORBIDDEN, "{mode}: revoked ensure");
        let rev_ensure_body: Value = rev_ensure.json().await.expect("json");
        assert_eq!(rev_ensure_body["code"], "E_EPOCH_REVOKED");

        fx.handle.shutdown().await.expect("shutdown");
    }
}
