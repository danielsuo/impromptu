use crate::common::*;
use impromptu_store::{Caller, NodePutReq, StoreRecord};

#[tokio::test] // allow_core_test
async fn trace_delta_sse_streams_turn_deltas_handles_late_db_and_filters_agent() {
    let u = Ui::start_cfg("trace_delta_late.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    // 1. Default `/api/events` (`traces=0`) emits zero `trace_delta`, while `?traces=1` connects
    //    even before traces.db exists and streams seq >= 1.
    let mut sse_default = SseConn::ready(u.addr).await.unwrap();
    let mut sse_all = SseConn::connect(u.addr, "/api/events?traces=1").await.unwrap();
    sse_all.until(2, |b| b.contains("event: ready"), "traces_all_ready").await;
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

    // 2. ?traces=1&agent=<id> validates identifier and filters out pre-existing rows + other agents.
    assert_eq!(u.http("GET", "/api/events?agent=bad/id", &[], None).await.status, 400);
    assert_eq!(u.http("GET", "/api/events?traces=1&agent=bad/id", &[], None).await.status, 400);
    let mut sse_a = SseConn::connect(u.addr, "/api/events?traces=1&agent=worker-a").await.unwrap();
    sse_a.until(2, |b| b.contains("event: ready"), "agent_ready").await;
    assert!(
        !sse_a.buf.contains("other-agent-msg") && !sse_a.buf.contains("\"kind\":\"turn.start\"")
    );

    tdb.append("worker-b", 2, 1, "model.chunk", json!({"text": "hidden-from-a"})).unwrap();
    tdb.append("worker-a", 2, 1, "model.chunk", json!({"text": "visible-to-a"})).unwrap();
    let buf_a = sse_a.until(3, |b| b.contains("visible-to-a"), "filtered_trace_delta").await;
    assert!(!buf_a.contains("hidden-from-a"), "unexpected other-agent leak:\n{buf_a}");

    // Emit a sentinel store event so `sse_default` proves it drained past all trace writes with
    // zero `trace_delta` frames when `traces` is omitted (`traces=0` default).
    u.store
        .emit_event(&Caller::new("system"), "test.sentinel", "trace-default-off", None)
        .unwrap();
    let buf_def =
        sse_default.until(3, |b| b.contains("trace-default-off"), "default_sentinel").await;
    assert!(
        !buf_def.contains("event: trace_delta") && !buf_def.contains("event: trace_reset"),
        "default /api/events must suppress trace_delta:\n{buf_def}"
    );

    drop(sse_default);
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
        "/api/events?traces=1",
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

    let mut sse =
        SseConn::connect(u.addr, "/api/events?traces=1&agent=agent:lead-f-a1b2c3").await.unwrap();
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

fn parse_chrome_summary_frames(buf: &str) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut in_chrome = false;
    let mut data = String::new();
    for raw in buf.lines() {
        let line = raw.trim_end_matches('\r');
        // Skip HTTP/1.1 chunked transfer-encoding size lines between `event:` and `data:`.
        if !line.is_empty() && line.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if line.is_empty() {
            if in_chrome && !data.is_empty() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) {
                    out.push(v);
                }
            }
            in_chrome = false;
            data.clear();
        } else if let Some(ev) = line.strip_prefix("event:") {
            in_chrome = ev.trim() == "chrome_summary";
            data.clear();
        } else if in_chrome {
            if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.trim_start());
            }
        }
    }
    out
}

#[tokio::test] // allow_core_test
async fn m0_2_trace_scopes_default_off_and_chrome_summary_rail_extras() {
    use impromptu_models::{
        QuotaConstraint, QuotaPoolKind, QuotaProfile, SharingScope, QUOTA_UPDATED_EVENT,
    };
    use impromptu_telemetry::QuotaProfileRecord;

    let u = Ui::start_cfg("m0_2_sse_chrome.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    // 1. Fail-closed parameter validation for `traces` and `trace_scopes`.
    for bad in [
        "/api/events?traces=maybe",
        "/api/events?traces=2",
        "/api/events?traces=1&trace_scopes=bad/id",
        "/api/events?traces=1&trace_scopes=unknown:foo",
        "/api/events?traces=1&trace_scopes=agent:worker1,,agent:worker2",
        "/api/events?traces=1&trace_scopes=session:bad/sess",
    ] {
        assert_eq!(
            u.http("GET", bad, &[], None).await.status,
            400,
            "expected 400 for `{bad}`"
        );
    }
    let too_many = (0..65).map(|i| format!("agent:w{i}")).collect::<Vec<_>>().join(",");
    assert_eq!(
        u.http("GET", &format!("/api/events?traces=1&trace_scopes={too_many}"), &[], None)
            .await
            .status,
        400
    );

    // 2. Multi-scope lease filtering (`agent:worker1,agent:worker2,session:sess-9`), scope
    //    narrowing to `agent:worker2`, and full downgrade back to `traces=0` default.
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    let mut sse_off = SseConn::connect(
        u.addr,
        "/api/events?chrome_summary=1&exclude_prefixes=agent:&exclude_tags=heartbeat",
    )
    .await
    .unwrap();
    let mut sse_scoped = SseConn::connect(
        u.addr,
        "/api/events?traces=1&trace_scopes=agent:worker1,agent:worker2,session:sess-9",
    )
    .await
    .unwrap();
    sse_off
        .until(2, |b| !parse_chrome_summary_frames(b).is_empty(), "initial_chrome_summary")
        .await;
    sse_scoped.until(2, |b| b.contains("event: ready"), "scoped_ready").await;

    tdb.append("worker3", 1, 1, "model.chunk", json!({"text": "drop-worker3"})).unwrap();
    tdb.append(
        "worker4",
        1,
        1,
        "model.chunk",
        json!({"text": "drop-sess-other", "session_id": "sess-other"}),
    )
    .unwrap();
    tdb.append("worker1", 1, 1, "model.chunk", json!({"text": "hit-worker1"})).unwrap();
    tdb.append(
        "worker4",
        1,
        1,
        "model.chunk",
        json!({"text": "hit-sess9", "session_id": "sess-9"}),
    )
    .unwrap();
    tdb.append("worker2", 1, 1, "model.chunk", json!({"text": "hit-worker2"})).unwrap();
    let scoped_buf = sse_scoped
        .until(
            3,
            |b| {
                b.contains("hit-worker1")
                    && b.contains("hit-sess9")
                    && b.contains("hit-worker2")
            },
            "multi_scope_hits",
        )
        .await;
    assert!(!scoped_buf.contains("drop-worker3"), "leaked worker3:\n{scoped_buf}");
    assert!(!scoped_buf.contains("drop-sess-other"), "leaked sess-other:\n{scoped_buf}");
    assert!(
        scoped_buf.contains("\"session_id\":\"sess-9\""),
        "sanitized trace_delta must retain validated session_id:\n{scoped_buf}"
    );

    // Narrow to `agent:worker2` (Tab A closed) -> worker1 stops, worker2 stays live.
    drop(sse_scoped);
    let mut sse_w2 = SseConn::connect(
        u.addr,
        "/api/events?traces=1&trace_scopes=agent:worker2",
    )
    .await
    .unwrap();
    sse_w2.until(2, |b| b.contains("event: ready"), "w2_ready").await;
    tdb.append("worker1", 2, 1, "model.chunk", json!({"text": "after-close-worker1"})).unwrap();
    tdb.append("worker2", 2, 1, "model.chunk", json!({"text": "after-close-worker2"})).unwrap();
    let w2_buf =
        sse_w2.until(3, |b| b.contains("after-close-worker2"), "w2_survives").await;
    assert!(!w2_buf.contains("after-close-worker1"), "worker1 leaked after narrow:\n{w2_buf}");
    drop(sse_w2);

    // Even with no trace subscribers left, appending more traces emits 0 `trace_delta` on `sse_off`.
    tdb.append("worker2", 3, 1, "model.chunk", json!({"text": "all-leases-dropped"})).unwrap();

    // 3. Initial `chrome_summary` carries all 4 M0.2 rail-badge fields.
    let init_frames = parse_chrome_summary_frames(&sse_off.buf);
    let init = init_frames.last().expect("initial chrome_summary json");
    assert_eq!(init["flywheel_needs_you"], 0);
    assert!(init["quota_top"].is_null(), "expected null quota_top, got {init}");
    assert_eq!(init["agents_counts"], json!({"working": 0, "idle": 0, "online": 0}));
    assert_eq!(init["diff_attention"], 0);

    // 3a. `agents_counts`: online idle -> working -> 20 routine heartbeats (0 extra frames) -> offline.
    let now_ms = impromptu_store::epoch_now_ms();
    let put_agent = |working_on: Option<&str>, active_turn: bool, offline: bool, hb: i64| {
        let mut tags = vec!["actor".to_string(), "agent".to_string()];
        if offline {
            tags.push("offline".to_string());
        }
        u.store
            .node_put(
                &Caller::new("worker1"),
                NodePutReq {
                    id: Some("agent:worker1".into()),
                    tags,
                    body: json!({
                        "working_on": working_on,
                        "heartbeat_ms": hb,
                        "offline": offline,
                        "meta": { "active_turn": active_turn },
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    put_agent(None, false, false, now_ms);
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b)
                    .last()
                    .is_some_and(|f| f["agents_counts"] == json!({"working": 0, "idle": 1, "online": 1}))
            },
            "agent_idle",
        )
        .await;
    put_agent(Some("task-1"), true, false, now_ms + 10);
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b)
                    .last()
                    .is_some_and(|f| f["agents_counts"] == json!({"working": 1, "idle": 0, "online": 1}))
            },
            "agent_working",
        )
        .await;
    let frames_before_hb = parse_chrome_summary_frames(&sse_off.buf).len();
    for i in 0..20 {
        put_agent(Some("task-1"), true, false, now_ms + 20 + i);
    }
    u.store.emit_event(&Caller::new("system"), "test.hb.done", "hb-20", None).unwrap();
    sse_off.until(3, |b| b.contains("hb-20"), "hb_sentinel").await;
    assert_eq!(
        parse_chrome_summary_frames(&sse_off.buf).len(),
        frames_before_hb,
        "20 routine agent heartbeats must emit 0 chrome_summary frames"
    );
    put_agent(None, false, true, now_ms + 100);
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b)
                    .last()
                    .is_some_and(|f| f["agents_counts"] == json!({"working": 0, "idle": 0, "online": 0}))
            },
            "agent_offline",
        )
        .await;

    // 3b. `quota_top`: picks worst health/used pct (`warn` -> `danger`) with compact window label.
    let tel = impromptu_telemetry::telemetry_store(&u.store).unwrap();
    tel.ensure_table(&QuotaProfileRecord::SCHEMA).unwrap();
    let warn_rec = QuotaProfileRecord::from_profile(&QuotaProfile {
        bucket_key: "acme:api:fast".into(),
        provider: "acme".into(),
        surface: "api".into(),
        bucket_id: "fast".into(),
        display_name: "Acme Fast".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 600_000,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "w5h".into(),
            window_ms: 5 * 3_600_000,
            unit: "tokens".into(),
            remaining_fraction: Some(0.18),
            remaining_units: None,
            limit_units: None,
            reset_at_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        ..Default::default()
    })
    .unwrap();
    tel.table_put(&Caller::new("system"), &warn_rec, None, false).unwrap();
    u.store.emit_event(&Caller::new("system"), QUOTA_UPDATED_EVENT, "quota", None).unwrap();
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b).last().is_some_and(|f| {
                    f["quota_top"] == json!({"pct": 82, "window": "5h", "health": "warn"})
                })
            },
            "quota_warn",
        )
        .await;
    let danger_rec = QuotaProfileRecord::from_profile(&QuotaProfile {
        bucket_key: "acme:api:pro".into(),
        provider: "acme".into(),
        surface: "api".into(),
        bucket_id: "pro".into(),
        display_name: "Acme Pro".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 600_000,
        constraints: vec![QuotaConstraint::RollingBudget {
            id: "w7d".into(),
            window_ms: 7 * 86_400_000,
            unit: "tokens".into(),
            remaining_fraction: Some(0.06),
            remaining_units: None,
            limit_units: None,
            reset_at_ms: Some(now_ms + 86_400_000),
            burn_pct_per_hr: None,
            eta_to_exhaust_ms: None,
            scopes_sharing_cap: vec![],
        }],
        ..Default::default()
    })
    .unwrap();
    tel.table_put(&Caller::new("system"), &danger_rec, None, false).unwrap();
    u.store.emit_event(&Caller::new("system"), QUOTA_UPDATED_EVENT, "quota", None).unwrap();
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b).last().is_some_and(|f| {
                    f["quota_top"] == json!({"pct": 94, "window": "7d", "health": "danger"})
                })
            },
            "quota_danger",
        )
        .await;

    // 3c. `diff_attention`: open review in attention -> 1; landed -> 0.
    u.store
        .node_put(
            &Caller::new("system"),
            NodePutReq {
                id: Some("diff:review:ck-42".into()),
                tags: vec!["diff_review".into()],
                body: json!({
                    "change_key": "ck-42",
                    "review": {
                        "state": "pending",
                        "participants": [{"id": "alice", "in_attention": true}],
                    },
                }),
                ..Default::default()
            },
        )
        .unwrap();
    sse_off
        .until(
            3,
            |b| parse_chrome_summary_frames(b).last().is_some_and(|f| f["diff_attention"] == 1),
            "diff_attention_1",
        )
        .await;
    u.store
        .node_put(
            &Caller::new("system"),
            NodePutReq {
                id: Some("diff:review:ck-42".into()),
                tags: vec!["diff_review".into()],
                body: json!({
                    "change_key": "ck-42",
                    "review": {
                        "state": "landed",
                        "participants": [{"id": "alice", "in_attention": true}],
                    },
                }),
                ..Default::default()
            },
        )
        .unwrap();
    sse_off
        .until(
            3,
            |b| parse_chrome_summary_frames(b).last().is_some_and(|f| f["diff_attention"] == 0),
            "diff_attention_0",
        )
        .await;

    // 3d. `flywheel_needs_you`: blocked task increments count in lockstep with dashboard verdict.
    let create_task = u
        .http(
            "POST",
            "/api/tasks",
            &[("content-type", "application/json")],
            Some(
                &json!({
                    "title": "Blocked on owner signoff",
                    "status": "blocked",
                    "priority": 1,
                    "tags": ["flywheel"],
                    "blocked_reason": "awaiting ruling",
                })
                .to_string(),
            ),
        )
        .await;
    assert!(
        create_task.status == 200 || create_task.status == 201,
        "POST /api/tasks status={} body={}",
        create_task.status,
        create_task.body()
    );
    sse_off
        .until(
            3,
            |b| {
                parse_chrome_summary_frames(b)
                    .last()
                    .is_some_and(|f| f["flywheel_needs_you"].as_u64().unwrap_or(0) >= 1)
            },
            "flywheel_needs_you_1",
        )
        .await;
    let dash_res = u.http("GET", "/api/flywheel/dashboard?window=24h", &[], None).await;
    assert_eq!(dash_res.status, 200);
    let dash_json: serde_json::Value = serde_json::from_str(dash_res.body()).unwrap();
    let last_chrome = parse_chrome_summary_frames(&sse_off.buf).pop().unwrap();
    assert_eq!(
        last_chrome["flywheel_needs_you"],
        dash_json["verdict"]["needs_you_count"],
        "chrome_summary.flywheel_needs_you must match dashboard verdict 1:1"
    );
    assert!(
        !sse_off.buf.contains("event: trace_delta") && !sse_off.buf.contains("event: trace_reset"),
        "default /api/events must never emit trace_delta:\n{}",
        sse_off.buf
    );

    drop(sse_off);
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn chrome_summary_quota_top_honors_quota_dial_and_config_updates() {
    use impromptu_models::{
        QuotaConstraint, QuotaPoolKind, QuotaProfile, SharingScope, QUOTA_UPDATED_EVENT,
    };
    use impromptu_telemetry::QuotaProfileRecord;

    let cfg_dir = tempfile::tempdir().unwrap();
    let cfg_path = cfg_dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[models]\nquota_dial = \"slot-max\"\n").unwrap();
    let cp = cfg_path.clone();
    let u = Ui::start_cfg("chrome_quota_dial.db", move |mut c| {
        c.poll_ms = 20;
        c.config_path = Some(cp);
        c
    })
    .await;

    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let tel = impromptu_telemetry::telemetry_store(&u.store).unwrap();
    tel.ensure_table(&QuotaProfileRecord::SCHEMA).unwrap();
    let sys = Caller::new("system");
    let put_prof = |p: QuotaProfile| {
        let rec = QuotaProfileRecord::from_profile(&p).unwrap();
        tel.table_put(&sys, &rec, None, false).unwrap();
    };
    let rolling = |id: &str, window_ms: i64, rem: f64| QuotaConstraint::RollingBudget {
        id: id.into(),
        window_ms,
        unit: "tokens".into(),
        remaining_fraction: Some(rem),
        remaining_units: None,
        limit_units: None,
        reset_at_ms: Some(now_ms + 3_600_000),
        burn_pct_per_hr: None,
        eta_to_exhaust_ms: None,
        scopes_sharing_cap: vec![],
    };

    // Unrelated per-model pool at 22% (20h), hidden 95% pool, and disabled-provider 90% pool.
    put_prof(QuotaProfile {
        bucket_key: "other:api:model-a".into(),
        provider: "other".into(),
        display_name: "Other Model".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 900_000,
        constraints: vec![rolling("w20h", 20 * 3_600_000, 0.7752)],
        ..Default::default()
    });
    put_prof(QuotaProfile {
        bucket_key: "other:api:hidden".into(),
        provider: "other".into(),
        display_name: "Hidden".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 900_000,
        constraints: vec![rolling("w1h", 3_600_000, 0.05)],
        meta: Some(json!({ "hidden": true })),
        ..Default::default()
    });
    put_prof(QuotaProfile {
        bucket_key: "muted:api:pool".into(),
        provider: "muted".into(),
        display_name: "Muted".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        updated_ms: now_ms,
        stale_after_ms: 900_000,
        constraints: vec![rolling("w1h", 3_600_000, 0.10)],
        meta: Some(json!({ "provider_enabled": false })),
        ..Default::default()
    });
    // Two matching `slot-max` plugin-dial pools: fresh 18% beats stale 95%.
    put_prof(QuotaProfile {
        bucket_key: "slot:alpha".into(),
        provider: "router".into(),
        display_name: "Slot Alpha".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        updated_ms: now_ms,
        stale_after_ms: 900_000,
        meta: Some(json!({
            "dial": {
                "source": "slot-max",
                "value": 18.0,
                "cap": 100.0,
                "ratio": 0.181,
                "window": "5m",
                "tsMs": now_ms,
                "staleAfterMs": 900_000,
                "targetRoute": "?view=quota",
                "warnPct": 75.0,
                "dangerPct": 90.0
            }
        })),
        ..Default::default()
    });
    put_prof(QuotaProfile {
        bucket_key: "slot:stale".into(),
        provider: "router".into(),
        display_name: "Slot Stale".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        updated_ms: now_ms - 1_200_000,
        stale_after_ms: 900_000,
        meta: Some(json!({
            "dial": {
                "source": "slot-max",
                "ratio": 0.95,
                "window": "5m",
                "tsMs": now_ms - 1_200_000,
                "staleAfterMs": 900_000
            }
        })),
        ..Default::default()
    });
    // Provider-fallback pool with no `dial` on `other`, plus a blocked-provider check later.
    let mut sse = SseConn::connect(u.addr, "/api/events?chrome_summary=1").await.unwrap();
    sse.until(
        3,
        |b| {
            parse_chrome_summary_frames(b)
                .last()
                .is_some_and(|f| f["quota_top"] == json!({"pct": 18, "window": "5m", "health": "ok"}))
        },
        "quota_dial_slot_max_fresh_18",
    )
    .await;

    // Provider fallback (`quota_dial = "other"`) via live `config.updated` skips hidden 95% -> 22%.
    std::fs::write(&cfg_path, "[models]\nquota_dial = \"other\"\n").unwrap();
    u.store.emit_event(&sys, "config.updated", "ui", None).unwrap();
    sse.until(
        3,
        |b| {
            parse_chrome_summary_frames(b)
                .last()
                .is_some_and(|f| f["quota_top"] == json!({"pct": 22, "window": "20h", "health": "ok"}))
        },
        "quota_dial_provider_fallback_22",
    )
    .await;

    // Unknown source via `settings.updated` returns null (never leaks unrelated pools).
    std::fs::write(&cfg_path, "[models]\nquota_dial = \"missing-source\"\n").unwrap();
    u.store.emit_event(&sys, "settings.updated", "ui", None).unwrap();
    sse.until(
        3,
        |b| parse_chrome_summary_frames(b).last().is_some_and(|f| f["quota_top"].is_null()),
        "quota_dial_unknown_null",
    )
    .await;

    // Explicit `default` ignores `slot-max` and skips hidden/provider_enabled=false/blocked_providers.
    put_prof(QuotaProfile {
        bucket_key: "slot:stale".into(),
        provider: "router".into(),
        display_name: "Slot Stale".into(),
        pool_kind: QuotaPoolKind::Slot,
        sharing_scope: SharingScope::SharedPool,
        updated_ms: now_ms,
        stale_after_ms: 900_000,
        meta: Some(json!({
            "dial": {
                "source": "slot-max",
                "cap": 0.0,
                "window": "5m",
                "tsMs": now_ms,
                "staleAfterMs": 900_000
            }
        })),
        ..Default::default()
    });
    std::fs::write(&cfg_path, "[models]\nquota_dial = \"default\"\n").unwrap();
    u.store.emit_event(&sys, "config.updated", "ui", None).unwrap();
    sse.until(
        3,
        |b| {
            parse_chrome_summary_frames(b)
                .last()
                .is_some_and(|f| f["quota_top"] == json!({"pct": 22, "window": "20h", "health": "ok"}))
        },
        "quota_dial_default_22",
    )
    .await;

    // Switching back to `slot-max` picks the fresh zero-cap blocked slot (100%, blocked) over 18%.
    std::fs::write(&cfg_path, "[models]\nquota_dial = \"slot-max\"\n").unwrap();
    u.store.emit_event(&sys, QUOTA_UPDATED_EVENT, "quota", None).unwrap();
    sse.until(
        3,
        |b| {
            parse_chrome_summary_frames(b).last().is_some_and(|f| {
                f["quota_top"] == json!({"pct": 100, "window": "5m", "health": "blocked"})
            })
        },
        "quota_dial_blocked_wins",
    )
    .await;

    // Malformed config fails closed to null instead of falling back to an unrelated pool.
    std::fs::write(&cfg_path, "[models]\nquota_dial = [\n").unwrap();
    u.store.emit_event(&sys, "config.updated", "ui", None).unwrap();
    sse.until(
        3,
        |b| parse_chrome_summary_frames(b).last().is_some_and(|f| f["quota_top"].is_null()),
        "quota_dial_malformed_null",
    )
    .await;

    drop(sse);
    u.end().await;
}

