//! Integration tests for per-viewer SSE ACL filtering, `acl_changed` resync,
//! fail-closed stream termination on `ReadAuthorizer` error, and live token
//! revocation (both immediate `CancellationToken` and periodic poll).

use async_trait::async_trait;
use impromptu_store::{
    CommitOp, MemoryBackend, Node, ReadAuthContext, ReadAuthorizer, StoreBackend, StoreEvent,
    StoreReadFn, OMITTED_ACTOR,
};
use impromptu_store_http::{
    AuthBackend, AuthCredential, AuthError, AuthScope, AuthTransport, AuthenticatedIdentity,
    CommitRequest, DigestTokenAuthBackend, Principal, StoreHttpHandle, StoreHttpServer, TokenGrant,
};
use reqwest::{Client, Response, StatusCode};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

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

    async fn next_frame(&mut self) -> Option<SseFrame> {
        tokio::time::timeout(Duration::from_secs(5), async {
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
                let chunk = self.resp.chunk().await.expect("chunk")?;
                let text = String::from_utf8(chunk.to_vec()).expect("utf8");
                self.buf.push_str(&text.replace("\r\n", "\n"));
            }
        })
        .await
        .expect("sse timeout")
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

async fn put_node(http: &Client, base: &str, token: &str, id: &str, tags: &[&str]) -> u64 {
    let resp = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(token)
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some(id.into()),
                tags: tags.iter().map(|s| (*s).to_string()).collect(),
                owner: OMITTED_ACTOR.into(),
                body: json!({ "id": id }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value = resp.json().await.unwrap();
    v["head_seq"].as_u64().unwrap()
}

struct ScopeAuthorizer {
    fail_events: AtomicBool,
}

impl ReadAuthorizer for ScopeAuthorizer {
    fn name(&self) -> &str {
        "scope_authz"
    }

    fn can_read_node(
        &self,
        ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(!node.has_tag("restricted") || ctx.is_human)
    }

    fn can_read_event(
        &self,
        _ctx: &ReadAuthContext,
        _event: &StoreEvent,
        _read: &StoreReadFn<'_>,
    ) -> Result<bool, String> {
        if self.fail_events.load(Ordering::Acquire) {
            return Err("authorizer unavailable".into());
        }
        Ok(true)
    }

    fn on_event(&self, event: &StoreEvent) -> bool {
        event.target == "acl:policy" || event.target == "node:acl:policy"
    }
}

#[tokio::test]
async fn sse_filters_per_viewer_emits_acl_resync_and_fails_closed_on_error() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_acl"));
    auth.insert(
        "owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    let agent_sid = auth
        .insert(
            "agent",
            TokenGrant::bearer(Principal::parse("agent:peer").unwrap(), AuthScope::Peer),
        )
        .unwrap();
    let authz = Arc::new(ScopeAuthorizer {
        fail_events: AtomicBool::new(false),
    });

    let server = StoreHttpServer::builder(backend)
        .auth_backend(Arc::clone(&auth) as Arc<dyn AuthBackend>)
        .read_authorizer(Arc::clone(&authz) as Arc<dyn ReadAuthorizer>)
        .sse_heartbeat_interval(Duration::from_secs(30))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let mut owner_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap(),
    );
    let mut agent_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events"))
            .bearer_auth("agent")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(owner_sse.next_frame().await.unwrap().event, "hello");
    assert_eq!(agent_sse.next_frame().await.unwrap().event, "hello");

    let s1 = put_node(&http, &base, "owner", "n:pub1", &["note"]).await;
    let s2 = put_node(
        &http,
        &base,
        "owner",
        "n:own",
        &["note", "visibility:owner_only"],
    )
    .await;
    let s3 = put_node(&http, &base, "owner", "n:res", &["note", "restricted"]).await;
    let s4 = put_node(&http, &base, "owner", "n:pub2", &["note"]).await;

    // Owner sees all 4 events in order.
    let mut owner_seqs = Vec::new();
    for _ in 0..4 {
        let f = owner_sse.next_frame().await.unwrap();
        assert_eq!(f.event, "store_event");
        owner_seqs.push(f.data["seq"].as_u64().unwrap());
    }
    assert_eq!(owner_seqs, vec![s1, s2, s3, s4]);

    // Restricted agent sees ONLY s1 and s4 (zero frames/ticks for s2 or s3).
    let a1 = agent_sse.next_frame().await.unwrap();
    let a2 = agent_sse.next_frame().await.unwrap();
    assert_eq!(a1.event, "store_event");
    assert_eq!(a2.event, "store_event");
    assert_eq!(a1.data["seq"], s1);
    assert_eq!(a2.data["seq"], s4);

    // ACL-invalidating event triggers deterministic resync(acl_changed).
    let s5 = put_node(&http, &base, "owner", "acl:policy", &["policy"]).await;
    let ar = agent_sse.next_frame().await.unwrap();
    assert_eq!(ar.event, "resync");
    assert_eq!(ar.data["reason"], "acl_changed");
    assert_eq!(ar.data["head_seq"], s5);
    let or = owner_sse.next_frame().await.unwrap();
    assert_eq!(or.event, "resync");
    assert_eq!(or.data["reason"], "acl_changed");

    // Instant token revocation closes agent's open SSE stream immediately.
    assert!(auth.revoke_session(&agent_sid));
    assert!(
        agent_sse.next_frame().await.is_none(),
        "revoked stream closes"
    );

    // ReadAuthorizer error terminates owner's stream without framing the event.
    authz.fail_events.store(true, Ordering::Release);
    put_node(&http, &base, "owner", "n:after-err", &["note"]).await;
    assert!(
        owner_sse.next_frame().await.is_none(),
        "authorizer error must close stream fail-closed"
    );

    handle.shutdown().await.unwrap();
}

struct PollOnlyAuth {
    active: AtomicBool,
}

#[async_trait]
impl AuthBackend for PollOnlyAuth {
    fn instance_id(&self) -> &str {
        "inst_poll"
    }

    async fn authenticate(
        &self,
        cred: &AuthCredential,
    ) -> Result<AuthenticatedIdentity, AuthError> {
        if cred.secret() == "poll-tok" && self.active.load(Ordering::Acquire) {
            Ok(AuthenticatedIdentity::new(
                Principal::parse("agent:polled").unwrap(),
                AuthScope::ReadOnly,
                AuthTransport::Bearer,
            ))
        } else {
            Err(AuthError::Revoked)
        }
    }

    async fn is_active(&self, _identity: &AuthenticatedIdentity) -> Result<bool, AuthError> {
        Ok(self.active.load(Ordering::Acquire))
    }
}

#[tokio::test]
async fn sse_closes_on_periodic_revocation_poll_without_cancel_token() {
    let auth = Arc::new(PollOnlyAuth {
        active: AtomicBool::new(true),
    });
    let server = StoreHttpServer::builder(Arc::new(MemoryBackend::new()))
        .auth_backend(Arc::clone(&auth) as Arc<dyn AuthBackend>)
        .sse_revocation_poll_interval(Duration::from_millis(60))
        .sse_heartbeat_interval(Duration::from_secs(30))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let http = client();

    let mut sse = SseReader::new(
        http.get(format!("{}/api/v1/events", handle.base_url()))
            .bearer_auth("poll-tok")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(sse.next_frame().await.unwrap().event, "hello");
    auth.active.store(false, Ordering::Release);
    assert!(sse.next_frame().await.is_none(), "poll must close stream");
    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn sse_topic_since_alias_inbox_isolation_ring_emit_and_fanout_cap() {
    use impromptu_store::{ColSpec, ColType, SqlVal, TableSpec};

    let backend = Arc::new(MemoryBackend::new());
    backend
        .ensure_table_spec(&TableSpec::new(
            "plugins",
            "name",
            vec![
                ColSpec::new("name", ColType::Text),
                ColSpec::new("trust_ring", ColType::Text),
                ColSpec::new("namespace", ColType::Text),
                ColSpec::new("emit_allow", ColType::Json),
            ],
        ))
        .unwrap();
    backend
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "plugins".into(),
                pk: SqlVal::Text("race_coord".into()),
                values: [
                    ("name".into(), SqlVal::Text("race_coord".into())),
                    ("trust_ring".into(), SqlVal::Text("ring2".into())),
                    ("namespace".into(), SqlVal::Text("race".into())),
                    ("emit_allow".into(), SqlVal::Json(json!(["race.*", "inbox:race:*"]))),
                ]
                .into_iter()
                .collect(),
                actor: "store".into(),
                silent: false,
            }],
        )
        .unwrap();

    let auth = Arc::new(DigestTokenAuthBackend::new("inst_topic_acl"));
    auth.insert(
        "owner_tok",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "w1_tok",
        TokenGrant::bearer(Principal::parse("agent:worker1").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "w2_tok",
        TokenGrant::bearer(Principal::parse("agent:worker2").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "w10_tok",
        TokenGrant::bearer(Principal::parse("agent:worker10").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    auth.insert(
        "ring2_tok",
        TokenGrant::bearer(Principal::parse("agent:race_coord").unwrap(), AuthScope::Peer),
    )
    .unwrap();

    let server = StoreHttpServer::builder(backend)
        .auth_backend(Arc::clone(&auth) as Arc<dyn AuthBackend>)
        .sse_heartbeat_interval(Duration::from_secs(30))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // 1. Fail-closed 400 on malformed/unbounded topics and conflicting since aliases.
    for bad_q in [
        "topic=",
        "topic=*",
        "topic=inbox:*",
        "topic=inbox:race:*",
        "topic=inbox:race",
        "topic=channel:*",
        "topic=race*",
        "topic=bare",
        "since=1&since_seq=2",
    ] {
        let r = http
            .get(format!("{base}/api/v1/events?{bad_q}"))
            .bearer_auth("w10_tok")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "query {bad_q}");
    }

    // 2. Ring2 cross-namespace emit rejected with 403; own-namespace emit succeeds.
    let bad_emit = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("ring2_tok")
        .json(&CommitRequest {
            ops: vec![CommitOp::EmitEvent {
                kind: "other.turn".into(),
                actor: OMITTED_ACTOR.into(),
                target: "inbox:other:worker10".into(),
                payload: json!({ "n": 1 }),
            }],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(bad_emit.status(), StatusCode::FORBIDDEN);

    // 3. > 32 direct-inbox fan-out in one commit rejected with 400.
    let ops_33: Vec<CommitOp> = (0..33)
        .map(|i| CommitOp::EmitEvent {
            kind: "inbox.wake".into(),
            actor: OMITTED_ACTOR.into(),
            target: format!("inbox:race:w{i}"),
            payload: json!({ "i": i }),
        })
        .collect();
    let over_cap = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner_tok")
        .json(&CommitRequest { ops: ops_33, ..Default::default() })
        .send()
        .await
        .unwrap();
    assert_eq!(over_cap.status(), StatusCode::BAD_REQUEST);

    // 4. Open live SSE streams for worker1, worker2, and worker10 on ?topic=inbox:race:worker10.
    let mut w1_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?topic=inbox:race:worker10"))
            .bearer_auth("w1_tok")
            .send()
            .await
            .unwrap(),
    );
    let mut w2_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?topic=inbox:race:worker10"))
            .bearer_auth("w2_tok")
            .send()
            .await
            .unwrap(),
    );
    let mut w10_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?topic=inbox:race:worker10"))
            .bearer_auth("w10_tok")
            .send()
            .await
            .unwrap(),
    );
    let mut ns_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?topic=race.*"))
            .bearer_auth("w1_tok")
            .send()
            .await
            .unwrap(),
    );
    let hello10 = w10_sse.next_frame().await.unwrap();
    assert_eq!(hello10.event, "hello");
    let start_seq = hello10.data["head_seq"].as_u64().unwrap();
    assert_eq!(w1_sse.next_frame().await.unwrap().event, "hello");
    assert_eq!(w2_sse.next_frame().await.unwrap().event, "hello");
    assert_eq!(ns_sse.next_frame().await.unwrap().event, "hello");

    // Ring2 emits to worker1, worker10, race.turn, and race_other.turn.
    let commit_resp = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("ring2_tok")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::EmitEvent {
                    kind: "inbox.wake".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "inbox:race:worker1".into(),
                    payload: json!({ "for": "worker1" }),
                },
                CommitOp::EmitEvent {
                    kind: "inbox.wake".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "inbox:race:worker10".into(),
                    payload: json!({ "for": "worker10", "round": 1 }),
                },
                CommitOp::EmitEvent {
                    kind: "race.turn".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "race.turn".into(),
                    payload: json!({ "round": 1 }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(commit_resp.status(), StatusCode::OK);
    let commit_v: Value = commit_resp.json().await.unwrap();
    let after_first = commit_v["head_seq"].as_u64().unwrap();

    // Owner also emits race_other.turn + inbox:race:worker10 round 2 + channel:race.
    let commit2 = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner_tok")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::EmitEvent {
                    kind: "race_other.turn".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "race_other.turn".into(),
                    payload: json!({ "skip": true }),
                },
                CommitOp::EmitEvent {
                    kind: "channel.msg".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "channel:race".into(),
                    payload: json!({ "ok": true }),
                },
                CommitOp::EmitEvent {
                    kind: "inbox.wake".into(),
                    actor: OMITTED_ACTOR.into(),
                    target: "inbox:race:worker10".into(),
                    payload: json!({ "for": "worker10", "round": 2 }),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(commit2.status(), StatusCode::OK);

    // worker10 receives ONLY its two inbox:race:worker10 events.
    let f1 = w10_sse.next_frame().await.unwrap();
    let f2 = w10_sse.next_frame().await.unwrap();
    assert_eq!(f1.data["target"], "inbox:race:worker10");
    assert_eq!(f1.data["payload"]["round"], 1);
    assert_eq!(f2.data["target"], "inbox:race:worker10");
    assert_eq!(f2.data["payload"]["round"], 2);

    // Bounded `race.*` stream receives ONLY `race.turn` (NOT `race_other.turn` or `inbox:*`).
    let nf = ns_sse.next_frame().await.unwrap();
    assert_eq!(nf.data["target"], "race.turn");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), ns_sse.next_frame())
            .await
            .is_err(),
        "race.* must not match race_other.turn"
    );

    // worker1 and foreign worker2 receive 0 bytes/frames on worker10's inbox!
    assert!(
        tokio::time::timeout(Duration::from_millis(150), w1_sse.next_frame())
            .await
            .is_err(),
        "worker1 must receive 0 events on worker10 inbox"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(150), w2_sse.next_frame())
            .await
            .is_err(),
        "worker2 must receive 0 events on worker10 inbox"
    );

    // 5. `since=` query alias replays missed `inbox:race:worker10` events cleanly.
    let mut replay_sse = SseReader::new(
        http.get(format!(
            "{base}/api/v1/events?topic=inbox:race:worker10&since={after_first}"
        ))
        .bearer_auth("w10_tok")
        .send()
        .await
        .unwrap(),
    );
    assert_eq!(replay_sse.next_frame().await.unwrap().event, "hello");
    let rf = replay_sse.next_frame().await.unwrap();
    assert_eq!(rf.data["target"], "inbox:race:worker10");
    assert_eq!(rf.data["payload"]["round"], 2);

    // worker1 replaying from start_seq with topic=inbox:race:worker10 still gets 0 events!
    let mut w1_replay = SseReader::new(
        http.get(format!(
            "{base}/api/v1/events?topic=inbox:race:worker10&since={start_seq}"
        ))
        .bearer_auth("w1_tok")
        .send()
        .await
        .unwrap(),
    );
    assert_eq!(w1_replay.next_frame().await.unwrap().event, "hello");
    assert!(
        tokio::time::timeout(Duration::from_millis(150), w1_replay.next_frame())
            .await
            .is_err(),
        "worker1 replay on worker10 inbox must yield 0 events"
    );

    // `channel:race` exact topic receives only `channel:race`.
    let mut ch_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?topic=channel:race&since={start_seq}"))
            .bearer_auth("w1_tok")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(ch_sse.next_frame().await.unwrap().event, "hello");
    let cf = ch_sse.next_frame().await.unwrap();
    assert_eq!(cf.data["target"], "channel:race");

    // `after_seq=` alias works identically to `since=` / `since_seq=` (and client `HttpWatchOptions`
    // rejects malformed topics locally fail-closed while forwarding valid topics).
    let mut after_sse = SseReader::new(
        http.get(format!(
            "{base}/api/v1/events?topic=inbox:race:worker10&after_seq={after_first}"
        ))
        .bearer_auth("w10_tok")
        .send()
        .await
        .unwrap(),
    );
    assert_eq!(after_sse.next_frame().await.unwrap().event, "hello");
    let af = after_sse.next_frame().await.unwrap();
    assert_eq!(af.data["target"], "inbox:race:worker10");
    assert_eq!(af.data["payload"]["round"], 2);

    {
        use impromptu_store_http::{
            BearerToken, HttpStoreBackend, HttpStoreClientConfig, HttpWatchOptions, SseMessage,
        };
        let mut cfg = HttpStoreClientConfig::new(
            base.clone(),
            BearerToken::new("w10_tok").unwrap(),
        );
        cfg.connect_timeout = Duration::from_secs(2);
        cfg.request_timeout = Duration::from_secs(5);
        let (client_w10, mut client_stream) = tokio::task::spawn_blocking(move || {
            let c = HttpStoreBackend::connect(cfg).unwrap();
            assert!(c
                .watch_events(HttpWatchOptions {
                    topics: vec!["inbox:race:*".into()],
                    ..Default::default()
                })
                .is_err());
            let s = c
                .watch_events(HttpWatchOptions {
                    since_seq: Some(after_first),
                    topics: vec!["inbox:race:worker10".into()],
                    ..Default::default()
                })
                .unwrap();
            (c, s)
        })
        .await
        .unwrap();
        let mut seen_round_2 = false;
        for _ in 0..4 {
            match tokio::time::timeout(Duration::from_secs(2), client_stream.recv()).await {
                Ok(Some(SseMessage::Event(ev))) => {
                    assert_eq!(ev.target, "inbox:race:worker10");
                    if ev.payload["round"] == 2 {
                        seen_round_2 = true;
                        break;
                    }
                }
                Ok(Some(_)) => continue,
                _ => break,
            }
        }
        assert!(seen_round_2, "HttpWatchOptions.topics must replay inbox:race:worker10");
        drop(client_stream);
        tokio::task::spawn_blocking(move || drop(client_w10))
            .await
            .unwrap();
    }

    drop(w1_sse);
    drop(w2_sse);
    drop(w10_sse);
    drop(ns_sse);
    drop(replay_sse);
    drop(w1_replay);
    drop(ch_sse);
    drop(after_sse);
    handle.shutdown().await.unwrap();
}

struct CachingTestAuthz {
    hidden: std::sync::Mutex<std::collections::BTreeSet<String>>,
    cache: std::sync::Mutex<std::collections::HashMap<String, bool>>,
    match_substrings: Vec<String>,
    invalidate_count: std::sync::atomic::AtomicUsize,
    on_event_count: std::sync::atomic::AtomicUsize,
    clear_on_event: bool,
    shared_log: Option<(&'static str, Arc<std::sync::Mutex<Vec<String>>>)>,
}

impl CachingTestAuthz {
    fn new(match_substrings: &[&str], clear_on_event: bool) -> Self {
        Self {
            hidden: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            cache: std::sync::Mutex::new(std::collections::HashMap::new()),
            match_substrings: match_substrings.iter().map(|s| (*s).to_string()).collect(),
            invalidate_count: std::sync::atomic::AtomicUsize::new(0),
            on_event_count: std::sync::atomic::AtomicUsize::new(0),
            clear_on_event,
            shared_log: None,
        }
    }

    fn set_hidden(&self, ids: &[&str]) {
        *self.hidden.lock().unwrap() = ids.iter().map(|s| (*s).to_string()).collect();
    }

    fn prime(&self, id: &str, allowed: bool) {
        self.cache.lock().unwrap().insert(id.to_string(), allowed);
    }

    fn check(&self, id: &str) -> bool {
        let mut cache = self.cache.lock().unwrap();
        if let Some(&v) = cache.get(id) {
            return v;
        }
        let allowed = !self.hidden.lock().unwrap().contains(id);
        cache.insert(id.to_string(), allowed);
        allowed
    }
}

impl ReadAuthorizer for CachingTestAuthz {
    fn name(&self) -> &str {
        "caching_test_authz"
    }

    fn can_read_node(
        &self,
        _ctx: &ReadAuthContext,
        node: &Node,
        _read: Option<&StoreReadFn<'_>>,
    ) -> Result<bool, String> {
        Ok(self.check(&node.id))
    }

    fn on_event(&self, ev: &StoreEvent) -> bool {
        self.on_event_count.fetch_add(1, Ordering::AcqRel);
        let matched = self.match_substrings.iter().any(|s| ev.target.contains(s));
        if matched && self.clear_on_event {
            self.cache.lock().unwrap().clear();
        }
        if let Some((label, ref log)) = self.shared_log {
            log.lock()
                .unwrap()
                .push(format!("{label}:ev:{}", ev.seq));
        }
        matched
    }

    fn invalidate_all(&self) {
        self.cache.lock().unwrap().clear();
        self.invalidate_count.fetch_add(1, Ordering::AcqRel);
        if let Some((label, ref log)) = self.shared_log {
            log.lock().unwrap().push(format!("{label}:inv"));
        }
    }
}

async fn spawn_router_only(
    server: &StoreHttpServer,
) -> (
    String,
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let shutdown = server.shutdown_token();
    let sd = shutdown.clone();
    let router = server.router();
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(sd.cancelled_owned())
        .await;
    });
    (format!("http://{addr}"), shutdown, task)
}

async fn read_node_status(http: &Client, base: &str, token: &str, id: &str) -> (StatusCode, u64) {
    use impromptu_store::StoreRead;
    use impromptu_store_http::{parse_weak_etag, ReadProjectionOpts, ReadRequest};
    let resp = http
        .post(format!("{base}/api/v1/read"))
        .bearer_auth(token)
        .json(&ReadRequest::Read {
            read: StoreRead::Node { id: id.into() },
            opts: ReadProjectionOpts::default(),
        })
        .send()
        .await
        .unwrap();
    let status = resp.status();
    let epoch = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_weak_etag)
        .map_or(0, |e| e.viewer_rev);
    (status, epoch)
}

#[tokio::test]
async fn http_ring_gap_invalidates_cached_authorizer_and_commit_batches_acl_events() {
    let backend = Arc::new(MemoryBackend::new());
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_gap"));
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut id_raw = CachingTestAuthz::new(&["acl:"], false);
    id_raw.shared_log = Some(("id", Arc::clone(&log)));
    let id_authz = Arc::new(id_raw);
    let mut owner_grant =
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner);
    owner_grant.read_authorizer = Some(id_authz.clone());
    auth.insert("owner", owner_grant).unwrap();
    auth.insert(
        "peer",
        TokenGrant::bearer(Principal::parse("agent:peer").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let mut srv_raw = CachingTestAuthz::new(&["acl:"], false);
    srv_raw.shared_log = Some(("srv", Arc::clone(&log)));
    let srv_authz = Arc::new(srv_raw);

    let server = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .auth_backend(auth)
        .read_authorizer(srv_authz.clone())
        .sse_ring_capacity(2)
        .sse_heartbeat_interval(Duration::from_secs(30))
        .sse_catchup_poll_interval(Duration::from_secs(60))
        .build()
        .unwrap();
    let (base, shutdown, task) = spawn_router_only(&server).await;
    let http = client();

    // Seed secret + public node and warm the server authorizer cache via HTTP read.
    put_node(&http, &base, "owner", "n:sec", &["doc"]).await;
    put_node(&http, &base, "owner", "n:pub", &["doc"]).await;
    let (st, ep0) = read_node_status(&http, &base, "peer", "n:sec").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(srv_authz.invalidate_count.load(Ordering::Acquire), 0);

    // Multi-op commit with two ACL events bumps acl_epoch exactly once (ep0 -> ep0 + 1).
    let resp = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth("owner")
        .json(&CommitRequest {
            ops: vec![
                CommitOp::PutNode {
                    id: Some("acl:a".into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("acl:b".into()),
                    tags: vec!["policy".into()],
                    owner: OMITTED_ACTOR.into(),
                    body: json!({}),
                },
            ],
            ..Default::default()
        })
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let (st, ep1) = read_node_status(&http, &base, "peer", "n:pub").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ep1, ep0 + 1);

    // Overflow ring (capacity 2) with an evicted ACL event followed by 2 non-ACL events.
    srv_authz.set_hidden(&["n:sec"]);
    assert!(srv_authz.check("n:sec"), "cache stays stale before catchup");
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("acl:evicted".into()),
                    tags: vec!["policy".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("n:pad1".into()),
                    tags: vec!["doc".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("n:pad2".into()),
                    tags: vec!["doc".into()],
                    owner: "human:owner".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
    let (st, _) = read_node_status(&http, &base, "peer", "n:sec").await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(srv_authz.invalidate_count.load(Ordering::Acquire), 1);

    // Per-identity SSE authorizer is invalidated before resync(acl_changed) is emitted.
    let mut sse = SseReader::new(
        http.get(format!("{base}/api/v1/events"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(sse.next_frame().await.unwrap().event, "hello");
    id_authz.prime("n:pub", true);
    id_authz.set_hidden(&["n:pub"]);
    server.invalidate_acl();
    let resync = sse.next_frame().await.unwrap();
    assert_eq!(resync.event, "resync");
    assert_eq!(resync.data["reason"], "acl_changed");
    assert_eq!(id_authz.invalidate_count.load(Ordering::Acquire), 1);
    assert!(!id_authz.check("n:pub"));

    drop(sse);
    shutdown.cancel();
    let _ = task.await;
}

#[tokio::test]
async fn http_invite_revoke_and_router_only_traces_stream_invalidate_immediately() {
    use impromptu_core::state::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::StoreServerAuth;
    use std::collections::BTreeMap;

    let backend = Arc::new(MemoryBackend::new());
    let nullable_text = |name: &str| ColSpec {
        name: name.into(),
        ty: ColType::Text,
        nullable: true,
    };
    backend
        .ensure_table_spec(&TableSpec {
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
        })
        .unwrap();
    let put_member = |principal: &str, role: &str, status: &str, silent: bool| {
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("external_iss".into(), SqlVal::Null),
                        ("external_sub".into(), SqlVal::Null),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text(status.into())),
                        ("invited_by".into(), SqlVal::Null),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(2)),
                    ]),
                    actor: "store".into(),
                    silent,
                }],
            )
            .unwrap();
    };
    put_member("human:alice", "owner", "active", true);
    put_member("human:carol", "member", "active", true);

    let auth = Arc::new(DigestTokenAuthBackend::new("inst_router_trace"));
    auth.insert(
        "alice",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    let carol_acl = Arc::new(CachingTestAuthz::new(&[], false));
    let mut carol_grant =
        TokenGrant::bearer(Principal::parse("human:carol").unwrap(), AuthScope::Peer);
    carol_grant.read_authorizer = Some(carol_acl.clone());
    auth.insert("carol", carol_grant).unwrap();
    let srv_authz = Arc::new(CachingTestAuthz::new(&["store_members", "acl:"], true));

    let server = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .server_auth(StoreServerAuth::default().with_multi_user(true))
        .auth_backend(auth)
        .read_authorizer(srv_authz.clone())
        .sse_heartbeat_interval(Duration::from_secs(30))
        .sse_revocation_poll_interval(Duration::from_secs(60))
        .sse_catchup_poll_interval(Duration::from_millis(50))
        .build()
        .unwrap();
    let (base, shutdown, task) = spawn_router_only(&server).await;
    let http = client();

    // Without calling serve() or /api/v1/events (no tailer yet), invite redeem and member revoke
    // invalidate the cached server authorizer immediately on 200 OK.
    let inv_resp = http
        .post(format!("{base}/api/v1/invites"))
        .bearer_auth("alice")
        .json(&json!({ "role": "member", "ttl_secs": 300, "max_uses": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv_resp.status(), StatusCode::OK);
    let inv_json: Value = inv_resp.json().await.unwrap();
    let inv_tok = inv_json["invite_token"].as_str().unwrap();

    srv_authz.prime("n:after-invite", true);
    srv_authz.set_hidden(&["n:after-invite"]);
    let redeem = http
        .post(format!("{base}/api/v1/invites/redeem"))
        .json(&json!({ "invite_token": inv_tok, "principal": "human:bob" }))
        .send()
        .await
        .unwrap();
    assert_eq!(redeem.status(), StatusCode::OK);
    assert_eq!(srv_authz.on_event_count.load(Ordering::Acquire), 0);
    assert!(!srv_authz.check("n:after-invite"));

    srv_authz.prime("n:after-revoke", true);
    srv_authz.set_hidden(&["n:after-revoke"]);
    let revoke = http
        .post(format!("{base}/api/v1/members/human:bob/revoke"))
        .bearer_auth("alice")
        .send()
        .await
        .unwrap();
    assert_eq!(revoke.status(), StatusCode::OK);
    assert_eq!(srv_authz.on_event_count.load(Ordering::Acquire), 0);
    assert!(!srv_authz.check("n:after-revoke"));

    // router()-only GET /api/v1/traces/stream (no serve(), no /api/v1/events) starts the tailer
    // and closes promptly on a direct backend revocation (revocation poll is 60s).
    let mut trace_sse = SseReader::new(
        http.get(format!("{base}/api/v1/traces/stream"))
            .bearer_auth("carol")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(trace_sse.next_frame().await.unwrap().event, "hello");
    assert_eq!(trace_sse.next_frame().await.unwrap().event, "heartbeat");

    // Direct backend ACL event wakes the tailer and invalidates carol's per-identity authorizer.
    let before_inv = carol_acl.invalidate_count.load(Ordering::Acquire);
    carol_acl.prime("n:carol", true);
    carol_acl.set_hidden(&["n:carol"]);
    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("acl:direct".into()),
                tags: vec!["policy".into()],
                owner: "human:alice".into(),
                body: json!({}),
            }],
        )
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        while carol_acl.invalidate_count.load(Ordering::Acquire) == before_inv {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("router()-only traces/stream tailer must observe direct ACL event");
    assert!(!carol_acl.check("n:carol"));

    // Direct backend revocation of carol closes the stream via tailer -> acl_epoch.
    put_member("human:carol", "member", "revoked", false);
    assert!(
        trace_sse.next_frame().await.is_none(),
        "router()-only traces/stream must close on direct backend revocation"
    );

    shutdown.cancel();
    let _ = task.await;
}

#[tokio::test]
async fn sse_filtered_stream_evicts_cached_visibility_on_unmatched_node_mutations() {
    use impromptu_core::state::{ColSpec, ColType, SqlVal, TableSpec};
    use impromptu_store::{DeclarativePolicyEngine, StoreServerAuth};
    use std::collections::BTreeMap;

    let backend = Arc::new(MemoryBackend::new());
    let nullable_text = |name: &str| ColSpec {
        name: name.into(),
        ty: ColType::Text,
        nullable: true,
    };
    backend
        .ensure_table_spec(&TableSpec {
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
        })
        .unwrap();
    for (principal, role) in [("human:alice", "owner"), ("human:bob", "member")] {
        backend
            .commit(
                &[],
                &[CommitOp::TablePut {
                    table: "store_members".into(),
                    pk: SqlVal::Text(principal.into()),
                    values: BTreeMap::from([
                        ("principal".into(), SqlVal::Text(principal.into())),
                        ("external_iss".into(), SqlVal::Null),
                        ("external_sub".into(), SqlVal::Null),
                        ("role".into(), SqlVal::Text(role.into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("invited_by".into(), SqlVal::Null),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: "store".into(),
                    silent: true,
                }],
            )
            .unwrap();
    }

    backend
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("policy:rbac".into()),
                tags: vec!["policy".into()],
                owner: "store".into(),
                body: json!({
                    "enabled": true,
                    "members_table": "store_members",
                    "tenancy": { "mode": "multi_user", "owners": ["human:alice"] }
                }),
            }],
        )
        .unwrap();

    let auth = Arc::new(DigestTokenAuthBackend::new("inst_sse_evict"));
    auth.insert(
        "alice",
        TokenGrant::bearer(Principal::parse("human:alice").unwrap(), AuthScope::Owner),
    )
    .unwrap();
    auth.insert(
        "bob",
        TokenGrant::bearer(Principal::parse("human:bob").unwrap(), AuthScope::Peer),
    )
    .unwrap();
    let engine = Arc::new(DeclarativePolicyEngine::new());
    let server = StoreHttpServer::builder(Arc::clone(&backend) as Arc<dyn StoreBackend>)
        .server_auth(StoreServerAuth::default().with_multi_user(true))
        .auth_backend(auth)
        .read_authorizer(engine.read_authorizer())
        .sse_heartbeat_interval(Duration::from_millis(100))
        .sse_catchup_poll_interval(Duration::from_millis(50))
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    let commit_ops = |ops: Vec<CommitOp>| {
        let http = &http;
        let base = &base;
        async move {
            let resp = http
                .post(format!("{base}/api/v1/commit"))
                .bearer_auth("alice")
                .json(&CommitRequest {
                    ops,
                    ..Default::default()
                })
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let v: Value = resp.json().await.unwrap();
            assert_eq!(status, StatusCode::OK, "commit failed: {v}");
            v["head_seq"].as_u64().unwrap()
        }
    };
    let put_op = |id: &str, tags: &[&str], body: Value| CommitOp::PutNode {
        id: Some(id.into()),
        tags: tags.iter().map(|s| (*s).to_string()).collect(),
        owner: OMITTED_ACTOR.into(),
        body,
    };
    // WatchFilter::include_prefixes matches target/payload.id/payload.node_id (not kind),
    // so attaching public payload.id="note.pub" matches `include_prefix=note.` while keeping
    // `node.*` mutations on `doc-1` and `thr-*` unmatched (and still enforcing target ACLs).
    let ping_op = |target: &str, mut payload: Value| {
        payload
            .as_object_mut()
            .unwrap()
            .insert("id".into(), json!("note.pub"));
        CommitOp::EmitEvent {
            kind: "note.ping".into(),
            actor: OMITTED_ACTOR.into(),
            target: target.into(),
            payload,
        }
    };
    async fn next_event(sse: &mut SseReader) -> SseFrame {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let f = sse.next_frame().await.expect("stream stays open");
                if f.event != "heartbeat" {
                    return f;
                }
            }
        })
        .await
        .expect("timed out waiting for non-heartbeat SSE frame")
    }
    async fn wait_unmatched_drained(sse: &mut SseReader, target_seq: u64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let f = sse.next_frame().await.expect("stream stays open");
                assert_eq!(f.event, "heartbeat", "unexpected frame: {f:?}");
                if f.data["head_seq"].as_u64().unwrap() >= target_seq {
                    return;
                }
            }
        })
        .await
        .expect("subscriber cursor must advance past unmatched batch");
    }

    put_node(&http, &base, "alice", "doc-1", &["doc"]).await;
    put_node(&http, &base, "alice", "doc-pub", &["doc"]).await;
    put_node(&http, &base, "alice", "note.pub", &["doc"]).await;

    let mut bob_sse = SseReader::new(
        http.get(format!("{base}/api/v1/events?include_prefix=note."))
            .bearer_auth("bob")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(bob_sse.next_frame().await.unwrap().event, "hello");

    // 1. Prime bob's cache with doc-1=true, doc-pub=true, and absent markers for two threads.
    let s1 = commit_ops(vec![ping_op(
        "doc-1",
        json!({ "tag": "prime-1", "thread_id": "thr-cross" }),
    )])
    .await;
    let s2 = commit_ops(vec![ping_op(
        "doc-pub",
        json!({ "tag": "prime-2", "thread_id": "thr-same" }),
    )])
    .await;
    let f1 = next_event(&mut bob_sse).await;
    let f2 = next_event(&mut bob_sse).await;
    assert_eq!((f1.event.as_str(), f1.data["seq"].as_u64()), ("store_event", Some(s1)));
    assert_eq!((f2.event.as_str(), f2.data["seq"].as_u64()), ("store_event", Some(s2)));

    // 2. Cross-batch all-unmatched: flip doc-1 to body visibility: private and create thr-cross
    // as private; wait for heartbeat at that seq so bob drains the unmatched batch alone.
    let s_priv = commit_ops(vec![
        put_op("doc-1", &["doc"], json!({ "visibility": "private" })),
        put_op("thr-cross", &["doc", "visibility:private"], json!({})),
    ])
    .await;
    wait_unmatched_drained(&mut bob_sse, s_priv).await;
    let s_sib1 = commit_ops(vec![
        ping_op("doc-1", json!({ "tag": "leak-priv-cross" })),
        ping_op("doc-pub", json!({ "tag": "leak-thr-doc1", "thread_id": "doc-1" })),
        ping_op("doc-pub", json!({ "tag": "leak-thr-cross", "thread_id": "thr-cross" })),
        ping_op("doc-pub", json!({ "tag": "sib-1" })),
    ])
    .await;
    let f = next_event(&mut bob_sse).await;
    assert_eq!((f.event.as_str(), f.data["seq"].as_u64()), ("store_event", Some(s_sib1)), "{f:?}");

    // 3. Cross-batch private -> public evicts stale false so the next note.ping arrives.
    let s_pub = commit_ops(vec![put_op("doc-1", &["doc"], json!({}))]).await;
    wait_unmatched_drained(&mut bob_sse, s_pub).await;
    let s_reopen = commit_ops(vec![ping_op("doc-1", json!({ "tag": "reopen-1" }))]).await;
    let f = next_event(&mut bob_sse).await;
    assert_eq!((f.event.as_str(), f.data["seq"].as_u64()), ("store_event", Some(s_reopen)), "{f:?}");

    // 4. Same-batch: flip doc-1 to private and create thr-same as private ahead of note.ping.
    let s_sib2 = commit_ops(vec![
        put_op("doc-1", &["doc", "visibility:private"], json!({})),
        put_op("thr-same", &["doc"], json!({ "visibility": "private" })),
        ping_op("doc-1", json!({ "tag": "leak-priv-same" })),
        ping_op("doc-pub", json!({ "tag": "leak-thr-doc1-same", "thread_id": "doc-1" })),
        ping_op("doc-pub", json!({ "tag": "leak-thr-same", "thread_id": "thr-same" })),
        ping_op("doc-pub", json!({ "tag": "sib-2" })),
    ])
    .await;
    let f = next_event(&mut bob_sse).await;
    assert_eq!((f.event.as_str(), f.data["seq"].as_u64()), ("store_event", Some(s_sib2)), "{f:?}");

    // 5. Same-batch private -> public, then cross-batch & same-batch owner_only and DeleteNode.
    for same_batch in [false, true] {
        for mode in ["owner_only", "delete"] {
            let s_ok = commit_ops(vec![
                put_op("doc-1", &["doc"], json!({})),
                ping_op("doc-1", json!({ "tag": "reprime" })),
            ])
            .await;
            let f = next_event(&mut bob_sse).await;
            assert_eq!(
                (f.event.as_str(), f.data["seq"].as_u64()),
                ("store_event", Some(s_ok)),
                "reprime mode={mode} same_batch={same_batch}: {f:?}"
            );
            let mutate = if mode == "owner_only" {
                put_op("doc-1", &["doc", "visibility:owner_only"], json!({}))
            } else {
                CommitOp::DeleteNode {
                    id: "doc-1".into(),
                    actor: OMITTED_ACTOR.into(),
                }
            };
            let s_sib = if same_batch {
                commit_ops(vec![
                    mutate,
                    ping_op("doc-1", json!({ "tag": format!("leak-{mode}-same") })),
                    ping_op("doc-pub", json!({ "tag": format!("sib-{mode}-same") })),
                ])
                .await
            } else {
                let s_mut = commit_ops(vec![mutate]).await;
                wait_unmatched_drained(&mut bob_sse, s_mut).await;
                commit_ops(vec![
                    ping_op("doc-1", json!({ "tag": format!("leak-{mode}-cross") })),
                    ping_op("doc-pub", json!({ "tag": format!("sib-{mode}-cross") })),
                ])
                .await
            };
            let f = next_event(&mut bob_sse).await;
            assert_eq!(
                (f.event.as_str(), f.data["seq"].as_u64()),
                ("store_event", Some(s_sib)),
                "mode={mode} same_batch={same_batch}: {f:?}"
            );
        }
    }

    drop(bob_sse);
    handle.shutdown().await.unwrap();
}
