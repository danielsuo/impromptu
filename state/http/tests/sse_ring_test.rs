//! Integration and unit tests for `SseEventRing`, `Last-Event-ID` resume,
//! overflow/compaction `resync` signaling, `WatchFilter`, live fanout, and
//! fixed-interval `heartbeat`.

use impromptu_store::{
    build_event, CommitOp, MemoryBackend, StoreBackend, StoreSyncMeta, OMITTED_ACTOR,
};
use impromptu_store_http::{
    AuthScope, CommitRequest, DigestTokenAuthBackend, Principal, RingSlice, SseEventRing,
    StoreHttpHandle, StoreHttpServer, TokenGrant,
};
use reqwest::{Client, Response, StatusCode};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

#[derive(Debug)]
struct SseFrame {
    id: Option<String>,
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
                    let mut id = None;
                    let mut event = String::from("message");
                    let mut data = String::new();
                    for line in raw.lines() {
                        if let Some(v) = line.strip_prefix("id:") {
                            id = Some(v.trim().to_string());
                        } else if let Some(v) = line.strip_prefix("event:") {
                            event = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("data:") {
                            data.push_str(v.trim());
                        }
                    }
                    if data.is_empty() {
                        continue;
                    }
                    return Some(SseFrame {
                        id,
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
        .expect("sse frame timeout")
    }
}

fn client() -> Client {
    Client::builder().no_proxy().build().expect("http client")
}

async fn spawn(server: StoreHttpServer) -> StoreHttpHandle {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    server.spawn(listener).expect("spawn")
}

async fn emit_node(http: &Client, base: &str, token: &str, id: &str, tag: &str) -> u64 {
    let resp = http
        .post(format!("{base}/api/v1/commit"))
        .bearer_auth(token)
        .json(&CommitRequest {
            ops: vec![CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec![tag.into()],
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

#[test]
fn ring_eviction_and_gap_boundaries() {
    let mut ring = SseEventRing::new(3);
    assert_eq!(ring.slice_since(0, 10), RingSlice::Uninitialized);

    let meta = |head_seq: u64, floor: u64| StoreSyncMeta {
        store_uid: "uid-1".into(),
        schema_version: 1,
        head_seq,
        events_floor_seq: floor,
    };
    let ev = |seq: u64| {
        build_event((
            seq as i64,
            "node.put".into(),
            "agent:a".into(),
            format!("n:{seq}"),
            "{}".into(),
            1,
        ))
        .unwrap()
    };

    ring.reset_window(0, meta(3, 0), vec![ev(1), ev(2), ev(3)]);
    match ring.slice_since(0, 10) {
        RingSlice::Hit {
            events,
            covered_through,
            ..
        } => {
            assert_eq!(
                events.iter().map(|e| e.seq).collect::<Vec<_>>(),
                vec![1, 2, 3]
            );
            assert_eq!(covered_through, 3);
        }
        other => panic!("expected Hit, got {other:?}"),
    }
    assert!(matches!(ring.slice_since(4, 10), RingSlice::Ahead { .. }));

    // Push seq 4 -> evicts seq 1; oldest_covered_after becomes 1.
    ring.push_contiguous(meta(4, 0), vec![ev(4)]);
    assert_eq!(ring.oldest_covered_after(), 1);
    assert!(matches!(ring.slice_since(0, 10), RingSlice::Behind { .. }));
    match ring.slice_since(1, 10) {
        RingSlice::Hit { events, .. } => {
            assert_eq!(
                events.iter().map(|e| e.seq).collect::<Vec<_>>(),
                vec![2, 3, 4]
            );
        }
        other => panic!("expected Hit, got {other:?}"),
    }

    // Advancing floor evicts seq 2.
    ring.advance_floor(2);
    assert!(matches!(ring.slice_since(1, 10), RingSlice::Behind { .. }));
    assert!(matches!(ring.slice_since(2, 10), RingSlice::Hit { .. }));
}

#[tokio::test]
async fn sse_resume_overflow_resync_malformed_filter_and_heartbeat() {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
    let auth = Arc::new(DigestTokenAuthBackend::new("inst_sse"));
    auth.insert(
        "owner",
        TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
    )
    .unwrap();

    let server = StoreHttpServer::builder(backend)
        .auth_backend(auth)
        .sse_ring_capacity(4)
        .sse_heartbeat_interval(Duration::from_millis(120))
        .rev_epoch("rev-sse-1")
        .build()
        .unwrap();
    let handle = spawn(server).await;
    let base = handle.base_url();
    let http = client();

    // Malformed Last-Event-ID values return 400.
    for bad in [
        "",
        "   ",
        "abc",
        "-1",
        "+1",
        "1.5",
        "999999999999999999999999",
    ] {
        let r = http
            .get(format!("{base}/api/v1/events"))
            .bearer_auth("owner")
            .header("last-event-id", bad)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "bad='{bad}'");
    }

    // Emit 6 events (seq 1..=6) into a ring of capacity 4.
    let mut seqs = Vec::new();
    for i in 1..=6 {
        let tag = if i % 2 == 0 { "even" } else { "odd" };
        seqs.push(emit_node(&http, &base, "owner", &format!("n:{i}"), tag).await);
    }
    let head = *seqs.last().unwrap();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6]);

    // In-ring Last-Event-ID: 2 replays exact [3, 4, 5, 6] with zero duplicates.
    let resp = http
        .get(format!("{base}/api/v1/events"))
        .bearer_auth("owner")
        .header("last-event-id", "2")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let mut reader = SseReader::new(resp);
    let hello = reader.next_frame().await.unwrap();
    assert_eq!(hello.event, "hello");
    assert!(hello.id.is_none(), "hello must not carry id:");
    assert_eq!(hello.data["rev_epoch"], "rev-sse-1");

    let mut got = Vec::new();
    for _ in 0..4 {
        let f = reader.next_frame().await.unwrap();
        assert_eq!(f.event, "store_event");
        let seq = f.data["seq"].as_u64().unwrap();
        assert_eq!(f.id.as_deref(), Some(seq.to_string().as_str()));
        got.push(seq);
    }
    assert_eq!(got, vec![3, 4, 5, 6]);

    // Next frame with no commits is heartbeat carrying head_seq = 6 (no duplicate events).
    let hb = reader.next_frame().await.unwrap();
    assert_eq!(hb.event, "heartbeat");
    assert_eq!(hb.data["head_seq"], head);
    assert_eq!(hb.id.as_deref(), Some("6"));

    // Live commit arrives on the open stream immediately.
    let s7 = emit_node(&http, &base, "owner", "n:7", "odd").await;
    let live = loop {
        let f = reader.next_frame().await.unwrap();
        if f.event != "heartbeat" {
            break f;
        }
    };
    assert_eq!(live.event, "store_event");
    assert_eq!(live.data["seq"], s7);
    drop(reader);

    // Cursor older than ring tail (1, head=7, cap=4) -> resync(gap_exceeded).
    let mut r_gap = SseReader::new(
        http.get(format!("{base}/api/v1/events"))
            .bearer_auth("owner")
            .header("last-event-id", "1")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(r_gap.next_frame().await.unwrap().event, "hello");
    let resync = r_gap.next_frame().await.unwrap();
    assert_eq!(resync.event, "resync");
    assert_eq!(resync.data["reason"], "gap_exceeded");
    assert_eq!(resync.data["head_seq"], s7);
    assert_eq!(resync.id.as_deref(), Some("7"));
    drop(r_gap);

    // cursor_ahead, store_changed, schema_changed.
    for (qs, want) in [
        ("since_seq=99", "cursor_ahead"),
        ("since_seq=7&store_uid=wrong-uid", "store_changed"),
        ("since_seq=7&schema_version=999", "schema_changed"),
    ] {
        let mut r = SseReader::new(
            http.get(format!("{base}/api/v1/events?{qs}"))
                .bearer_auth("owner")
                .send()
                .await
                .unwrap(),
        );
        assert_eq!(r.next_frame().await.unwrap().event, "hello");
        let f = r.next_frame().await.unwrap();
        assert_eq!(f.event, "resync", "qs={qs}");
        assert_eq!(f.data["reason"], want, "qs={qs}");
    }

    // WatchFilter include_tag=even replays only even events in (3, 7] -> [4, 6].
    let mut r_flt = SseReader::new(
        http.get(format!("{base}/api/v1/events?since_seq=3&include_tag=even"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(r_flt.next_frame().await.unwrap().event, "hello");
    assert_eq!(r_flt.next_frame().await.unwrap().data["seq"], 4);
    assert_eq!(r_flt.next_frame().await.unwrap().data["seq"], 6);
    assert_eq!(r_flt.next_frame().await.unwrap().event, "heartbeat");
    drop(r_flt);

    // Pruning events through seq 5 forces resync(gap_exceeded) for Last-Event-ID: 4.
    let prune = http
        .post(format!("{base}/api/v1/admin/prune-events"))
        .bearer_auth("owner")
        .json(&json!({ "through_seq": 5 }))
        .send()
        .await
        .unwrap();
    assert_eq!(prune.status(), StatusCode::OK);
    let mut r_pruned = SseReader::new(
        http.get(format!("{base}/api/v1/events"))
            .bearer_auth("owner")
            .header("last-event-id", "4")
            .send()
            .await
            .unwrap(),
    );
    assert_eq!(r_pruned.next_frame().await.unwrap().event, "hello");
    let pf = r_pruned.next_frame().await.unwrap();
    assert_eq!(pf.event, "resync");
    assert_eq!(pf.data["reason"], "gap_exceeded");
    drop(r_pruned);

    handle.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_closes_active_sse_streams_and_bounds_stalled_connections() {
    use tokio::io::AsyncWriteExt;

    let make_server = |rev_dir: Option<&std::path::Path>| {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    impromptu_store::seed_store_owner(backend.as_ref(), "human:owner").unwrap();
        let auth = Arc::new(DigestTokenAuthBackend::new("inst_sse_shutdown"));
        auth.insert(
            "owner",
            TokenGrant::bearer(Principal::parse("human:owner").unwrap(), AuthScope::Owner),
        )
        .unwrap();
        let mut builder = StoreHttpServer::builder(backend)
            .auth_backend(auth)
            .sse_ring_capacity(512)
            .sse_heartbeat_interval(Duration::from_secs(30))
            .rev_epoch("rev-shutdown-1");
        if let Some(dir) = rev_dir {
            builder = builder.rev_state_dir(dir);
        }
        builder.build().unwrap()
    };

    // 1. All three live SSE streams close cleanly and promptly on shutdown.
    let handle = spawn(make_server(None)).await;
    let addr = handle.local_addr();
    let base = handle.base_url();
    let http = client();

    let mut readers = Vec::new();
    for path in ["/api/v1/events", "/api/v1/traces/stream", "/api/v1/relay/events"] {
        let resp = http
            .get(format!("{base}{path}"))
            .bearer_auth("owner")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "path={path}");
        let mut reader = SseReader::new(resp);
        assert_eq!(reader.next_frame().await.unwrap().event, "hello", "path={path}");
        readers.push((path, reader));
    }

    let t0 = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(1), handle.shutdown())
        .await
        .expect("shutdown with active SSE streams must finish promptly")
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(1), "elapsed={:?}", t0.elapsed());
    for (path, mut reader) in readers {
        while let Some(frame) = reader.next_frame().await {
            assert_eq!(frame.event, "heartbeat", "unexpected frame on {path}: {frame:?}");
        }
    }
    let rebound = TcpListener::bind(addr).await.expect("port must be immediately re-bindable");
    drop(rebound);

    // 2. Unread/backpressured SSE replay + stalled partial HTTP request + rev_state_dir
    //    still finishes within the bounded drain budget (< 2s) and releases the port.
    let rev_dir = tempfile::tempdir().unwrap();
    let handle = spawn(make_server(Some(rev_dir.path()))).await;
    let addr = handle.local_addr();
    let base = handle.base_url();
    let payload = "x".repeat(4096);
    for batch in 0..8 {
        let ops = (0..32)
            .map(|i| CommitOp::PutNode {
                id: Some(format!("bp:{batch}:{i}")),
                tags: vec!["bp".into()],
                owner: OMITTED_ACTOR.into(),
                body: json!({ "p": payload }),
            })
            .collect();
        let resp = http
            .post(format!("{base}/api/v1/commit"))
            .bearer_auth("owner")
            .json(&CommitRequest { ops, ..Default::default() })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let unread_sse = http
        .get(format!("{base}/api/v1/events?since_seq=0"))
        .bearer_auth("owner")
        .send()
        .await
        .unwrap();
    assert_eq!(unread_sse.status(), StatusCode::OK);

    // Send a truncated HTTP header (cannot be expressed via reqwest) to hold a connection open.
    let mut stalled = tokio::net::TcpStream::connect(addr).await.unwrap();
    stalled
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let t1 = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), handle.shutdown())
        .await
        .expect("shutdown with stalled request must finish within 2s")
        .unwrap();
    assert!(t1.elapsed() < Duration::from_secs(2), "elapsed={:?}", t1.elapsed());
    let rebound = TcpListener::bind(addr).await.expect("port must be immediately re-bindable");
    drop(rebound);
    assert!(
        std::fs::read_dir(rev_dir.path()).unwrap().next().is_some(),
        "rev_state_dir checkpoint must still be flushed on shutdown"
    );
    drop(unread_sse);
    drop(stalled);
}
