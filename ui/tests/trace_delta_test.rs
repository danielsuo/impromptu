use crate::common::*;

#[tokio::test] // allow_core_test
async fn trace_delta_sse_streams_turn_deltas_handles_late_db_and_filters_agent() {
    let u = Ui::start_cfg("trace_delta_late.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    // 1. Connect before traces.db exists; late creation and appends must still emit seq >= 1.
    let mut sse_all = SseConn::ready(u.addr).await.unwrap();
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-a", 1, 0, "turn.start", json!({"text": "run check"})).unwrap();
    tdb.append("worker-a", 1, 1, "model.thought", json!({"text": "thinking "})).unwrap();
    tdb.append("worker-a", 1, 1, "model.chunk", json!({"text": "hello "})).unwrap();
    tdb.append("worker-a", 1, 1, "model.chunk", json!({"text": "world"})).unwrap();
    tdb.append(
        "worker-a",
        1,
        1,
        "tool.call",
        json!({"name": "read_file", "args": {"path": "a.rs"}}),
    )
    .unwrap();
    tdb.append("worker-a", 1, 1, "tool.done", json!({"name": "read_file", "ok": true, "ms": 3}))
        .unwrap();
    tdb.append("worker-b", 1, 1, "model.chunk", json!({"text": "other-agent-msg"})).unwrap();
    tdb.append("worker-a", 1, 1, "turn.done", json!({"status": "completed"})).unwrap();

    let buf = sse_all
        .until(
            3,
            |b| b.contains("event: trace_delta") && b.contains("\"kind\":\"turn.done\""),
            "late_trace_delta",
        )
        .await;
    for needle in [
        "\"agent_id\":\"worker-a\"",
        "\"kind\":\"turn.start\"",
        "\"kind\":\"model.thought\"",
        "\"kind\":\"model.chunk\"",
        "\"text\":\"hello \"",
        "\"text\":\"world\"",
        "\"kind\":\"tool.call\"",
        "\"kind\":\"tool.done\"",
        "\"agent_id\":\"worker-b\"",
        "\"text\":\"other-agent-msg\"",
    ] {
        assert!(buf.contains(needle), "missing `{needle}` in SSE:\n{buf}");
    }

    // 2. ?agent=<id> validates identifier and filters out pre-existing rows + other agents.
    assert_eq!(u.http("GET", "/api/events?agent=bad/id", &[], None).await.status, 400);
    let mut sse_a = SseConn::connect(u.addr, "/api/events?agent=worker-a").await.unwrap();
    sse_a.until(2, |b| b.contains("event: ready"), "agent_ready").await;
    assert!(
        !sse_a.buf.contains("other-agent-msg") && !sse_a.buf.contains("\"kind\":\"turn.start\"")
    );

    tdb.append("worker-b", 2, 1, "model.chunk", json!({"text": "hidden-from-a"})).unwrap();
    tdb.append("worker-a", 2, 1, "model.chunk", json!({"text": "visible-to-a"})).unwrap();
    let buf_a = sse_a.until(3, |b| b.contains("visible-to-a"), "filtered_trace_delta").await;
    assert!(!buf_a.contains("hidden-from-a"), "unexpected other-agent leak:\n{buf_a}");

    drop(sse_a);
    drop(sse_all);
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn trace_delta_sse_enforces_allow_remote_auth() {
    let tok = "td-remote-secret-tok";
    let u = Ui::start_cfg("trace_delta_auth.db", |mut c| {
        c.poll_ms = 20;
        c.allow_remote = true;
        with_tape_plugin(c.with_auth_token(tok))
    })
    .await;

    assert_eq!(u.http("GET", "/api/events", &[], None).await.status, 401);
    assert_eq!(
        u.http("GET", "/api/events", &[("Authorization", "Bearer wrong")], None).await.status,
        401
    );

    let auth_hdr = format!("Bearer {tok}");
    let mut sse = SseConn::connect_with_headers(
        u.addr,
        "/api/events",
        &[("Authorization", auth_hdr.as_str())],
    )
    .await
    .unwrap();
    sse.until(2, |b| b.contains("event: ready"), "auth_ready").await;

    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-auth", 1, 1, "model.thought", json!({"text": "sec thought"})).unwrap();
    tdb.append("worker-auth", 1, 1, "model.chunk", json!({"text": "sec chunk"})).unwrap();
    tdb.append("worker-auth", 1, 1, "tool.call", json!({"name": "grep", "args": {"pattern": "x"}}))
        .unwrap();

    let buf = sse
        .until(
            3,
            |b| {
                b.contains("sec thought")
                    && b.contains("sec chunk")
                    && b.contains("\"kind\":\"tool.call\"")
            },
            "auth_trace_delta",
        )
        .await;
    assert!(buf.contains("event: trace_delta") && buf.contains("\"agent_id\":\"worker-auth\""));

    drop(sse);
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn api_state_reads_usage_table_without_scanning_traces_db() {
    let u = Ui::start_cfg("usage_without_trace_scan.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    let now_ms = impromptu_store::epoch_now_ms();
    impromptu_telemetry::ensure_usage_events_tables(&u.store).unwrap();
    let mk_ev = |id: &str, ts_ms: i64, tok_in: u64, tok_out: u64, lat_ms: u64| {
        impromptu_telemetry::UsageEvent {
            event_id: id.into(),
            dedup_key: None,
            ts_ms,
            provenance: impromptu_telemetry::ObservationProvenance {
                source_kind: impromptu_telemetry::SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: impromptu_telemetry::SourceKind::LiveTurn.default_precedence(),
                host: "local".into(),
                agent_id: "worker-cache".into(),
                ..Default::default()
            },
            target: impromptu_telemetry::ModelTargetRef {
                provider: "cloud_a".into(),
                endpoint: "cloud_a:prod".into(),
                bucket_key: "cloud_a:prod:3p-units-daily".into(),
                model: "model-pro-high".into(),
                ..Default::default()
            },
            tokens: Some(impromptu_telemetry::TokenUsage {
                input_uncached: Some(tok_in),
                output_visible: Some(tok_out),
                ..Default::default()
            }),
            cost: None,
            outcome: impromptu_telemetry::CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                requests_429_tracked: 1,
                latency_ms: Some(lat_ms),
                ..Default::default()
            },
        }
    };
    impromptu_telemetry::ingest_usage(
        &u.store,
        &impromptu_store::human_caller(),
        &[mk_ev("u-state-1", now_ms - 5_000, 1000, 50, 40)],
    )
    .unwrap();

    let r1 = u.http("GET", "/api/state", &[], None).await;
    assert_eq!(r1.status, 200);
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    // Appending un-backfilled rows to traces.db must NOT affect /api/state or /api/usage/summary.
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append(
        "worker-cache",
        1,
        1,
        "step.done",
        json!({"model": "model-pro-high", "tokens_in": 99_999, "tokens_out": 500, "ms": 40}),
    )
    .unwrap();

    let r2 = u.http("GET", "/api/state", &[], None).await;
    assert_eq!(r2.status, 200);
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    let m2 = u.http("GET", "/api/usage/summary?window=24h", &[], None).await;
    assert_eq!(m2.status, 200);
    let mj2: Value = serde_json::from_str(m2.body()).unwrap();
    assert_eq!(mj2["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    // Appending a new silent UsageEvent immediately updates /api/usage/series and refreshes
    // /api/state totals via single-flight SWR without blocking /api/state or scanning traces.db.
    impromptu_telemetry::ingest_usage(
        &u.store,
        &impromptu_store::human_caller(),
        &[mk_ev("u-state-2", now_ms - 1_000, 2500, 75, 60)],
    )
    .unwrap();
    let h3 = u.http("GET", "/api/usage/series?window=24h", &[], None).await;
    assert_eq!(h3.status, 200);
    let hj3: Value = serde_json::from_str(h3.body()).unwrap();
    assert_eq!(hj3["usage_summary"]["tokens_in"].as_u64(), Some(3500));

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut last_tokens_in = None;
    while tokio::time::Instant::now() < deadline {
        let r3 = u.http("GET", "/api/state", &[], None).await;
        assert_eq!(r3.status, 200);
        let j3: Value = serde_json::from_str(r3.body()).unwrap();
        last_tokens_in = j3["usage_summary"]["tokens_in"].as_u64();
        assert!(
            matches!(last_tokens_in, Some(1000 | 3500)),
            "unexpected /api/state tokens_in (must not scan traces.db): {last_tokens_in:?}"
        );
        if last_tokens_in == Some(3500) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(last_tokens_in, Some(3500));

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn trace_delta_and_trajectory_strip_internal_fields_and_normalize_agent_prefix() {
    let u = Ui::start_cfg("trace_delta_sanitize.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    let mut sse = SseConn::connect(u.addr, "/api/events?agent=agent:lead-f-a1b2c3").await.unwrap();
    sse.until(2, |b| b.contains("event: ready"), "sanitize_ready").await;

    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append(
        "lead-f-a1b2c3",
        1,
        0,
        "turn.start",
        json!({
            "turn": 1,
            "trigger_kind": "store.event",
            "cwd": "/secret/workspace/path",
            "user_input": "secret-prompt-envelope",
        }),
    )
    .unwrap();
    tdb.append(
        "lead-f-a1b2c3",
        1,
        1,
        "model.thought",
        json!({
            "turn": 1,
            "step": 1,
            "text": "Checking thread root mapping",
            "signature": "opaque-sig-thought",
        }),
    )
    .unwrap();
    tdb.append(
        "lead-f-a1b2c3",
        1,
        1,
        "tool.call",
        json!({
            "id": "call-1",
            "name": "read_file",
            "args": {"file_path": "a.rs", "signature": "nested-sig-leak"},
            "signature": "opaque-sig-tool",
            "meta": {"internal": "drop-me"},
        }),
    )
    .unwrap();
    tdb.append(
        "lead-f-a1b2c3",
        1,
        1,
        "step.done",
        json!({
            "turn": 1,
            "step": 1,
            "thought": "Checking thread root mapping",
            "signature": "opaque-sig-step",
            "endpoint": "internal-endpoint-host",
            "catalog_delta": {"secret": true},
            "finishReason": "STOP_VENDOR",
            "reply": {"text": "dup-reply-leak", "signature": "opaque-sig-reply"},
            "calls": [{"id": "call-1", "name": "read_file", "signature": "opaque-sig-call"}],
        }),
    )
    .unwrap();
    tdb.append(
        "lead-f-a1b2c3",
        1,
        1,
        "turn.done",
        json!({"turn": 1, "status": "completed", "reply": {"text": "turn-reply-leak"}}),
    )
    .unwrap();

    let buf = sse
        .until(3, |b| b.contains("event: trace_delta") && b.contains("\"kind\":\"turn.done\""), "sanitize_done")
        .await;
    assert!(buf.contains("Checking thread root mapping"), "missing thought:\n{buf}");
    assert!(buf.contains("\"name\":\"read_file\""), "missing tool name:\n{buf}");
    for forbidden in [
        "opaque-sig-",
        "nested-sig-leak",
        "internal-endpoint-host",
        "catalog_delta",
        "STOP_VENDOR",
        "dup-reply-leak",
        "turn-reply-leak",
        "secret-prompt-envelope",
        "/secret/workspace/path",
        "drop-me",
    ] {
        assert!(!buf.contains(forbidden), "trace_delta leaked `{forbidden}`:\n{buf}");
    }

    // `/api/agents/agent:<id>/trajectory` strips `agent:` prefix and applies the same allowlist.
    let mut traj = SseConn::connect(u.addr, "/api/agents/agent:lead-f-a1b2c3/trajectory?limit=50")
        .await
        .unwrap();
    let tbuf = traj.until(3, |b| b.contains("event: ready"), "traj_ready").await;
    assert!(tbuf.contains("\"agent_id\":\"lead-f-a1b2c3\""), "missing normalized agent_id:\n{tbuf}");
    assert!(tbuf.contains("Checking thread root mapping"), "missing trajectory thought:\n{tbuf}");
    for forbidden in ["opaque-sig-", "internal-endpoint-host", "catalog_delta", "secret-prompt-envelope", "dup-reply-leak"] {
        assert!(!tbuf.contains(forbidden), "trajectory leaked `{forbidden}`:\n{tbuf}");
    }

    // Raw TraceDb row keeps `endpoint` intact for telemetry rollups.
    let raw_rows = tdb.since_seq(0, Some("lead-f-a1b2c3"), 50).unwrap();
    let step_row = raw_rows.iter().find(|r| r.kind == "step.done").expect("step.done row");
    assert_eq!(step_row.payload["endpoint"], "internal-endpoint-host");

    drop(traj);
    drop(sse);
    u.end().await;
}

