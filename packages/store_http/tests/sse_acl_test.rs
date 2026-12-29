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
