use impromptu_core::plugin::load_spec_from_path_with_default_grant;
use impromptu_core::{
    lock_or_recover, CancellationToken, Context, Event, EventQueue, Func, Output, Plugin,
};
use impromptu_pulse::state::{apply_signal, PulseState};
use impromptu_pulse::{
    discover_sources, CollectRequest, DedupKey, Pulse, PulseBatchPayload, PulseCheckReq,
    PulseClock, PulseConfig, PulseDismissReq, PulseDismissResp, PulseReport, PulseRunReq,
    PulseSignal, PulseSourcesReq, PulseSourcesResp, PulseTier, SignalOutcome, SignalResult,
    SourceBinding, SourceId, SourceStatus, DEFAULT_STATE_NODE_ID, EVENT_PULSE_COLLECTED,
    EVENT_PULSE_DIGEST, EVENT_PULSE_SIGNAL, EVENT_PULSE_TICK, EVENT_PULSE_URGENT, MAX_INTERVAL_MS,
    MAX_PENDING_ITEMS, MAX_SEEN_ITEMS, STATE_NODE_TAG, TOOL_PULSE_CHECK, TOOL_PULSE_DISMISS,
    TOOL_PULSE_RUN, TOOL_PULSE_SOURCES, URGENT_EVENT_PRIORITY,
};
use impromptu_store::{in_memory_store, Caller, NodePutReq};
use impromptu_turn::plugin::ExecPlugins;
use impromptu_turn::{
    event_triggers_turn, ContextToolExt, ContextTurnExt, DoorClass, FuncToolExt, ToolCall,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tempfile::TempDir;
use tokio::task::JoinSet;

fn manual_clock(initial_ms: u64) -> (Arc<AtomicU64>, PulseClock) {
    let now = Arc::new(AtomicU64::new(initial_ms));
    let reader = Arc::clone(&now);
    (now, Arc::new(move || reader.load(Ordering::SeqCst)))
}

fn src(name: &str) -> SourceId {
    SourceId::parse(name).expect("valid source id")
}

fn key(name: &str) -> DedupKey {
    DedupKey::parse(name).expect("valid dedup key")
}

fn drain_all(q: &EventQueue) -> Vec<Event> {
    q.drain_where(|_| true)
}

async fn call_tool_json(
    ctx: &mut Context,
    name: &str,
    args: Value,
    q: &EventQueue,
    stop: &CancellationToken,
) -> Result<Value, String> {
    let call = ToolCall {
        id: format!("call-{name}"),
        name: name.to_string(),
        args,
        signature: None,
    };
    let res = ctx
        .invoke_tool_checked(call, 1, 1, q, stop)
        .await
        .expect("tool call not preempted");
    let text = res.output?;
    serde_json::from_str(&text).map_err(|e| format!("invalid JSON tool output '{text}': {e}"))
}

/// Standalone contributor that depends only on `impromptu_core` (zero `Pulse` types).
struct ChatContributor {
    seen_requests: Arc<Mutex<Vec<Value>>>,
    responses: Arc<Mutex<Vec<Result<Value, String>>>>,
}

impl Plugin for ChatContributor {
    fn name(&self) -> &str {
        "chat"
    }

    fn register(&self, ctx: &mut Context) -> Result<(), String> {
        let seen = Arc::clone(&self.seen_requests);
        let responses = Arc::clone(&self.responses);
        ctx.func(Func::on(
            "pulse.collect.chat",
            ["pulse.collect.chat"],
            move |inp, _| {
                let seen = Arc::clone(&seen);
                let responses = Arc::clone(&responses);
                async move {
                    lock_or_recover(&seen).push(inp.payload().clone());
                    let next = {
                        let mut guard = lock_or_recover(&responses);
                        if guard.is_empty() {
                            Ok(json!({ "items": [] }))
                        } else {
                            guard.remove(0)
                        }
                    }?;
                    Ok(Output {
                        value: next,
                        ..Output::default()
                    })
                }
            },
        ));
        ctx.on("chat.notify", ["chat.incoming"], |inp, _| async move {
            let id = inp.payload()["id"].as_str().unwrap_or("msg-1");
            Ok(Output::default().with_emit(Event::new(
                "pulse.signal",
                json!({
                    "source": "chat",
                    "dedup_key": id,
                    "title": format!("Direct mention {id}"),
                    "tier": "digest"
                }),
            )))
        });
        Ok(())
    }
}

#[tokio::test]
async fn pulse_zero_contributors_is_silent_noop_and_cadence_off_by_default() {
    let store = Arc::new(in_memory_store());
    let (_now, clock) = manual_clock(1_000);
    let pulse = Pulse::default()
        .with_store(Arc::clone(&store))
        .with_clock(clock);
    assert!(!pulse.config().enabled);
    assert!(pulse.is_persistent());

    let mut ctx = Context::new();
    ctx.install(&pulse).unwrap();

    // Double-install is rejected cleanly.
    assert!(ctx.install(&pulse).is_err());

    // Opt-in cadence defaults to off: zero background sources spawned.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let mut bg = JoinSet::new();
    ctx.spawn_sources(&q, &stop, &mut bg);
    assert!(bg.is_empty());

    let sources: PulseSourcesResp = serde_json::from_value(
        call_tool_json(&mut ctx, TOOL_PULSE_SOURCES, Value::Null, &q, &stop)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(sources.sources.is_empty());
    assert!(!sources.cadence_enabled);
    assert!(sources.persistent);

    let check: PulseReport = serde_json::from_value(
        call_tool_json(&mut ctx, TOOL_PULSE_CHECK, Value::Null, &q, &stop)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(check.dry_run && check.quiet);
    assert!(check.emitted_events.is_empty());

    let run: PulseReport = serde_json::from_value(
        call_tool_json(&mut ctx, TOOL_PULSE_RUN, json!({}), &q, &stop)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!run.dry_run && run.quiet);
    assert_eq!(run.counts.polled_sources, 0);
    assert!(run.emitted_events.is_empty());
    assert!(drain_all(&q).is_empty());

    // Quiet no-op skips creating/writing the Store state node.
    assert!(store.node_get(DEFAULT_STATE_NODE_ID).unwrap().is_none());

    // `ctx.run()` exits immediately when no background cadence is enabled.
    tokio::time::timeout(Duration::from_secs(2), ctx.run())
        .await
        .expect("run should not block when cadence is disabled")
        .unwrap();
}

#[tokio::test]
async fn pulse_dynamic_pull_watermark_cursor_dry_run_and_late_load() {
    let (now, clock) = manual_clock(10_000);
    let mut source_config = BTreeMap::new();
    source_config.insert(src("chat"), json!({ "room": "general" }));
    let pulse = Pulse::new(PulseConfig {
        source_config,
        ..PulseConfig::default()
    })
    .unwrap()
    .with_clock(clock);

    // Install Pulse BEFORE the contributor (load-order independence).
    let mut ctx = Context::new();
    ctx.install(&pulse).unwrap();
    // Wildcard observers must not be mistaken for pull contributors.
    ctx.on("observer.all", ["pulse.collect.*"], |_, _| async {
        Ok(Output::default())
    });
    assert!(discover_sources(&ctx).is_empty());

    let seen_reqs = Arc::new(Mutex::new(Vec::new()));
    let responses = Arc::new(Mutex::new(vec![
        // 1. Dry-run preview
        Ok(json!({
            "items": [{ "dedup_key": "m1", "title": "Preview message", "tier": "digest" }],
            "cursor": "c-preview",
            "next_hint_ms": 30_000
        })),
        // 2. First committing run (includes silent, digest, and duplicate)
        Ok(json!({
            "items": [
                { "dedup_key": "m1", "title": "First message", "tier": "digest", "future_field": true },
                { "dedup_key": "m1", "title": "Duplicate in same batch", "tier": "digest" },
                { "dedup_key": "s1", "title": "Background status", "tier": "silent" }
            ],
            "cursor": "c1",
            "next_hint_ms": 60_000
        })),
        // 3. Second committing run: cursor omitted -> preserves "c1"; only silent item -> quiet
        Ok(json!({
            "items": [{ "dedup_key": "s2", "title": "Still quiet", "tier": "silent" }]
        })),
        // 4. Third committing run: empty cursor clears stored cursor; re-sent m1 deduplicated,
        //    m2 escalates from digest to urgent in the same batch.
        Ok(json!({
            "items": [
                { "dedup_key": "m1", "title": "Already seen", "tier": "digest" },
                { "dedup_key": "m2", "title": "Heads up", "tier": "digest" },
                { "dedup_key": "m2", "title": "Heads up NOW", "tier": "urgent" }
            ],
            "cursor": ""
        })),
    ]));
    ctx.install(&ChatContributor {
        seen_requests: Arc::clone(&seen_reqs),
        responses,
    })
    .unwrap();

    // Hidden from LLM tool specs (only Pulse's own 4 tools exist).
    let tool_names: Vec<String> = ctx
        .base_tool_specs()
        .into_iter()
        .filter_map(|v| v["name"].as_str().map(str::to_string))
        .collect();
    assert!(!tool_names.iter().any(|n| n.starts_with("pulse.collect.")));

    let q = EventQueue::default();
    let stop = CancellationToken::new();

    // 1. Dry-run does not advance watermark/cursor or emit events.
    let preview = pulse.check(&ctx, PulseCheckReq::default()).await.unwrap();
    assert!(preview.dry_run && !preview.quiet);
    assert_eq!(preview.digest.len(), 1);
    assert!(preview.emitted_events.is_empty());

    // 2. First committing run still sees since_ms=None, cursor=None, and forwarded config.
    let run1: PulseReport = serde_json::from_value(
        call_tool_json(&mut ctx, TOOL_PULSE_RUN, json!({}), &q, &stop)
            .await
            .unwrap(),
    )
    .unwrap();
    assert!(!run1.quiet);
    assert_eq!(run1.digest.len(), 1);
    assert_eq!(run1.digest[0].source, src("chat"));
    assert_eq!(run1.digest[0].timestamp_ms, 10_000);
    assert_eq!(run1.counts.deduplicated, 1);
    assert_eq!(run1.counts.silent, 1);
    assert!(run1.silent.is_empty());
    assert_eq!(run1.emitted_events, vec![EVENT_PULSE_DIGEST]);

    let emitted1 = drain_all(&q);
    assert_eq!(emitted1.len(), 1);
    assert_eq!(emitted1[0].kind, EVENT_PULSE_DIGEST);
    assert!(!event_triggers_turn(&emitted1[0]));
    let batch1: PulseBatchPayload = serde_json::from_value(emitted1[0].payload.clone()).unwrap();
    assert_eq!(batch1.count, 1);
    assert_eq!(batch1.items[0].dedup_key, key("m1"));

    // 3. Second run at t=20_000 sees since_ms=10_000, cursor="c1"; min_tier=silent inspects
    //    silent items without emitting any event.
    now.store(20_000, Ordering::SeqCst);
    let (run2, ev2) = pulse
        .run(
            &ctx,
            PulseRunReq {
                min_tier: Some(PulseTier::Silent),
                ..PulseRunReq::default()
            },
        )
        .await
        .unwrap();
    assert!(run2.quiet);
    assert!(ev2.is_empty());
    assert_eq!(run2.silent.len(), 1);
    assert_eq!(run2.sources[0].cursor.as_deref(), Some("c1"));

    // 4. Third run at t=30_000 clears cursor and emits only urgent m2.
    now.store(30_000, Ordering::SeqCst);
    let (run3, ev3) = pulse.run(&ctx, PulseRunReq::default()).await.unwrap();
    assert!(!run3.quiet);
    assert_eq!(run3.urgent.len(), 1);
    assert_eq!(run3.urgent[0].title, "Heads up NOW");
    assert!(run3.digest.is_empty());
    assert_eq!(run3.counts.deduplicated, 2);
    assert_eq!(run3.sources[0].cursor, None);
    assert_eq!(ev3.len(), 1);
    assert_eq!(ev3[0].kind, EVENT_PULSE_URGENT);
    assert_eq!(ev3[0].priority, URGENT_EVENT_PRIORITY);

    let reqs: Vec<CollectRequest> = lock_or_recover(&seen_reqs)
        .iter()
        .cloned()
        .map(|v| serde_json::from_value(v).unwrap())
        .collect();
    assert_eq!(reqs.len(), 4);
    assert_eq!((reqs[0].since_ms, reqs[0].cursor.as_deref()), (None, None));
    assert_eq!((reqs[1].since_ms, reqs[1].cursor.as_deref()), (None, None));
    assert_eq!(reqs[1].config, json!({ "room": "general" }));
    assert_eq!(
        (reqs[2].since_ms, reqs[2].cursor.as_deref()),
        (Some(10_000), Some("c1"))
    );
    assert_eq!(
        (reqs[3].since_ms, reqs[3].cursor.as_deref()),
        (Some(20_000), Some("c1"))
    );

    // Unloading the contributor drops it from active discovery while keeping inactive health.
    ctx.funcs.retain(|f| f.name != "pulse.collect.chat");
    let active = pulse.sources(&ctx, PulseSourcesReq::default()).unwrap();
    assert!(active.sources.is_empty());
    let all = pulse
        .sources(
            &ctx,
            PulseSourcesReq {
                include_inactive: true,
            },
        )
        .unwrap();
    assert_eq!(all.sources.len(), 1);
    assert!(!all.sources[0].discovered);
    assert_eq!(all.sources[0].health.since_ms, Some(30_000));
    assert_eq!(all.sources[0].health.cursor, None);
}

#[tokio::test]
async fn pulse_isolates_error_timeout_panic_spoof_duplicate_and_non_read_tool() {
    let (now, clock) = manual_clock(5_000);
    let pulse = Pulse::new(PulseConfig {
        source_timeout_ms: 80,
        ..PulseConfig::default()
    })
    .unwrap()
    .with_clock(clock);

    let mut ctx = Context::new();
    ctx.install(&pulse).unwrap();

    // Healthy source.
    ctx.on(
        "pulse.collect.healthy",
        std::iter::empty::<&str>(),
        |_, _| async {
            Ok(Output {
                value: json!({
                    "items": [{ "dedup_key": "ok-1", "title": "All good", "tier": "digest" }],
                    "cursor": "h1"
                }),
                ..Output::default()
            })
        },
    );

    // Flaky source: succeeds once to establish cursor/watermark, fails next, then recovers.
    let flaky_fail = Arc::new(AtomicBool::new(false));
    let flaky_flag = Arc::clone(&flaky_fail);
    ctx.on(
        "pulse.collect.flaky",
        ["pulse.collect.flaky"],
        move |_, _| {
            let flaky_flag = Arc::clone(&flaky_flag);
            async move {
                if flaky_flag.load(Ordering::SeqCst) {
                    Err("upstream unavailable".into())
                } else {
                    Ok(Output {
                        value: json!({ "items": [], "cursor": "f1" }),
                        ..Output::default()
                    })
                }
            }
        },
    );

    // Slow source exceeding 80ms timeout.
    ctx.on("pulse.collect.slow", ["pulse.collect.slow"], |_, _| async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        Ok(Output {
            value: json!({ "items": [{ "dedup_key": "late", "title": "Too late" }] }),
            ..Output::default()
        })
    });

    // Panicking source.
    ctx.on("pulse.collect.boom", ["pulse.collect.boom"], |_, _| async {
        panic!("simulated contributor panic");
    });

    // Malformed response source.
    ctx.on(
        "pulse.collect.bad_json",
        ["pulse.collect.bad_json"],
        |_, _| async { Ok(Output::text("{not-json")) },
    );

    // Cross-source spoofing attempt.
    ctx.on(
        "pulse.collect.spoof",
        ["pulse.collect.spoof"],
        |_, _| async {
            Ok(Output {
                value: json!({
                    "items": [{ "source": "healthy", "dedup_key": "x", "title": "Spoofed" }],
                    "cursor": "should-not-save"
                }),
                ..Output::default()
            })
        },
    );

    // Duplicate registrations for the same source ID.
    ctx.on("dup.a", ["pulse.collect.dup"], |_, _| async {
        Ok(Output::default())
    });
    ctx.on("dup.b", ["pulse.collect.dup"], |_, _| async {
        Ok(Output::default())
    });

    // Non-read tool contributor must be rejected.
    ctx.tool(
        Func::tool(
            json!({ "name": "pulse.collect.mutating", "description": "bad", "parameters": {} }),
            |_| async { Ok(Output::text(r#"{"items":[]}"#)) },
        )
        .with_door(DoorClass::TwoWay),
    );

    let (report, events) = pulse.run(&ctx, PulseRunReq::default()).await.unwrap();
    assert_eq!(report.digest.len(), 1);
    assert_eq!(report.digest[0].source, src("healthy"));
    assert_eq!(events.len(), 1);
    assert_eq!(report.counts.polled_sources, 8);
    assert_eq!(report.counts.failed_sources, 6);

    let by_src: BTreeMap<_, _> = report
        .sources
        .iter()
        .map(|s| (s.source.as_str(), s))
        .collect();
    assert_eq!(by_src["healthy"].status, SourceStatus::Ok);
    assert_eq!(by_src["flaky"].status, SourceStatus::Ok);
    assert_eq!(by_src["slow"].status, SourceStatus::Timeout);
    assert_eq!(by_src["boom"].status, SourceStatus::Error);
    assert!(by_src["boom"]
        .error
        .as_deref()
        .unwrap()
        .contains("panicked"));
    assert_eq!(by_src["bad_json"].status, SourceStatus::Error);
    assert_eq!(by_src["spoof"].status, SourceStatus::Error);
    assert_eq!(by_src["spoof"].cursor, None);
    assert_eq!(by_src["dup"].status, SourceStatus::Error);
    assert!(by_src["dup"]
        .error
        .as_deref()
        .unwrap()
        .contains("duplicate"));
    assert_eq!(by_src["mutating"].status, SourceStatus::Error);
    assert!(by_src["mutating"]
        .error
        .as_deref()
        .unwrap()
        .contains("read"));

    // Flaky fails at t=6_000: preserves cursor="f1" and since_ms=5_000.
    now.store(6_000, Ordering::SeqCst);
    flaky_fail.store(true, Ordering::SeqCst);
    let (r2, _) = pulse
        .run(
            &ctx,
            PulseRunReq {
                sources: Some(vec![src("flaky")]),
                ..PulseRunReq::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(r2.sources[0].status, SourceStatus::Error);
    let info = pulse.sources(&ctx, PulseSourcesReq::default()).unwrap();
    let flaky_info = info
        .sources
        .iter()
        .find(|s| s.source == src("flaky"))
        .unwrap();
    assert_eq!(flaky_info.health.cursor.as_deref(), Some("f1"));
    assert_eq!(flaky_info.health.since_ms, Some(5_000));
    assert_eq!(flaky_info.health.consecutive_failures, 1);

    // Flaky recovers at t=7_000: clears error and consecutive_failures.
    now.store(7_000, Ordering::SeqCst);
    flaky_fail.store(false, Ordering::SeqCst);
    pulse
        .run(
            &ctx,
            PulseRunReq {
                sources: Some(vec![src("flaky")]),
                ..PulseRunReq::default()
            },
        )
        .await
        .unwrap();
    let info = pulse.sources(&ctx, PulseSourcesReq::default()).unwrap();
    let flaky_info = info
        .sources
        .iter()
        .find(|s| s.source == src("flaky"))
        .unwrap();
    assert_eq!(flaky_info.health.status, SourceStatus::Ok);
    assert_eq!(flaky_info.health.since_ms, Some(7_000));
    assert_eq!(flaky_info.health.consecutive_failures, 0);
    assert!(flaky_info.health.last_error.is_none());
}

#[tokio::test]
async fn pulse_push_signal_dedup_batching_urgent_escalation_and_suppression() {
    let (now, clock) = manual_clock(1_000);
    let pulse = Pulse::default().with_clock(clock);
    let mut ctx = Context::new();
    ctx.install(&pulse).unwrap();
    let q = EventQueue::default();
    let stop = CancellationToken::new();

    async fn push(
        ctx: &mut Context,
        payload: Value,
        q: &EventQueue,
        stop: &CancellationToken,
    ) -> SignalResult {
        let ev = Event::new(EVENT_PULSE_SIGNAL, payload);
        let out = ctx.dispatch_event(ev, 1, q, stop).await.unwrap();
        serde_json::from_value::<SignalResult>(out.value).unwrap()
    }

    // Digest signal is batched, not emitted immediately.
    let r1 = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "t1", "title": "Thread 1", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r1.outcome, SignalOutcome::Queued);
    assert!(drain_all(&q).is_empty());

    // Duplicate (source, dedup_key) is dropped; same dedup_key on another source is kept.
    let r_dup = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "t1", "title": "Thread 1 again", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_dup.outcome, SignalOutcome::Duplicate);

    let r_other = push(
        &mut ctx,
        json!({ "source": "code_review", "dedup_key": "t1", "title": "PR 1", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_other.outcome, SignalOutcome::Queued);

    // Silent signal is ignored without queuing or emitting.
    let r_silent = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "s1", "title": "Heartbeat", "tier": "silent" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_silent.outcome, SignalOutcome::Silent);

    // Escalating a queued digest item to urgent emits immediately and removes it from pending.
    let r_esc = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "t1", "title": "Thread 1 URGENT", "tier": "urgent" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_esc.outcome, SignalOutcome::UrgentEmitted);
    let urgent_events = drain_all(&q);
    assert_eq!(urgent_events.len(), 1);
    assert_eq!(urgent_events[0].kind, EVENT_PULSE_URGENT);
    assert!(!event_triggers_turn(&urgent_events[0]));

    // Duplicate urgent signal is deduplicated.
    let r_urg_dup = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "t1", "title": "Thread 1 URGENT", "tier": "urgent" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_urg_dup.outcome, SignalOutcome::Duplicate);
    assert!(drain_all(&q).is_empty());

    // Queue another item and permanently dismiss it before the run.
    let r_drop = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "noisy", "title": "Noisy", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_drop.outcome, SignalOutcome::Queued);
    let dismiss_resp: PulseDismissResp = serde_json::from_value(
        call_tool_json(
            &mut ctx,
            TOOL_PULSE_DISMISS,
            json!({ "source": "chat", "dedup_key": "noisy", "reason": "not relevant" }),
            &q,
            &stop,
        )
        .await
        .unwrap(),
    )
    .unwrap();
    assert!(dismiss_resp.suppressed && dismiss_resp.removed_pending);
    assert_eq!(dismiss_resp.until_ms, None);

    // Dismissed key blocks even urgent pushes.
    let r_supp = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "noisy", "title": "Noisy!", "tier": "urgent" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(r_supp.outcome, SignalOutcome::Suppressed);
    assert!(drain_all(&q).is_empty());

    // One-off urgent-only run preserves queued code_review:t1 digest item.
    let (urgent_only, ev_u) = pulse
        .run(
            &ctx,
            PulseRunReq {
                min_tier: Some(PulseTier::Urgent),
                ..PulseRunReq::default()
            },
        )
        .await
        .unwrap();
    assert!(urgent_only.quiet && ev_u.is_empty());
    assert_eq!(urgent_only.counts.filtered, 1);

    // Normal run flushes only code_review:t1 (chat:t1 already emitted as urgent, noisy dismissed).
    let (flushed, ev_d) = pulse.run(&ctx, PulseRunReq::default()).await.unwrap();
    assert_eq!(flushed.digest.len(), 1);
    assert_eq!(flushed.digest[0].source, src("code_review"));
    assert_eq!(ev_d.len(), 1);
    assert_eq!(ev_d[0].kind, EVENT_PULSE_DIGEST);

    // Snooze the already-seen code_review:t1 for 5_000ms: suppressed before expiry, resurfaces at expiry.
    let snoozed = pulse
        .dismiss(PulseDismissReq {
            source: src("code_review"),
            dedup_key: key("t1"),
            snooze_ms: Some(5_000),
            until_ms: None,
            reason: Some("after lunch".into()),
            clear: false,
        })
        .await
        .unwrap();
    assert_eq!(snoozed.until_ms, Some(6_000));

    now.store(5_999, Ordering::SeqCst);
    let during = push(
        &mut ctx,
        json!({ "source": "code_review", "dedup_key": "t1", "title": "PR 1", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(during.outcome, SignalOutcome::Suppressed);

    now.store(6_000, Ordering::SeqCst);
    let after = push(
        &mut ctx,
        json!({ "source": "code_review", "dedup_key": "t1", "title": "PR 1", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(after.outcome, SignalOutcome::Queued);

    // Clearing permanent dismissal lets chat:noisy resurface.
    let cleared = pulse
        .dismiss(PulseDismissReq {
            source: src("chat"),
            dedup_key: key("noisy"),
            snooze_ms: None,
            until_ms: None,
            reason: None,
            clear: true,
        })
        .await
        .unwrap();
    assert!(cleared.cleared && !cleared.suppressed);
    let resurfaced = push(
        &mut ctx,
        json!({ "source": "chat", "dedup_key": "noisy", "title": "Back", "tier": "digest" }),
        &q,
        &stop,
    )
    .await;
    assert_eq!(resurfaced.outcome, SignalOutcome::Queued);

    // Malformed pulse.signal fails cleanly.
    let bad = ctx
        .dispatch_event(
            Event::new(EVENT_PULSE_SIGNAL, json!({ "source": "BAD!" })),
            2,
            &q,
            &stop,
        )
        .await;
    assert!(bad.is_err());
}

#[tokio::test]
async fn pulse_store_persistence_survives_fresh_instance_and_rejects_untagged_node() {
    let store = Arc::new(in_memory_store());
    let (now, clock) = manual_clock(50_000);

    let p1 = Pulse::default()
        .with_store(Arc::clone(&store))
        .with_clock(Arc::clone(&clock));
    let mut ctx1 = Context::new();
    ctx1.install(&p1).unwrap();
    let seen1 = Arc::new(Mutex::new(Vec::new()));
    ctx1.install(&ChatContributor {
        seen_requests: Arc::clone(&seen1),
        responses: Arc::new(Mutex::new(vec![Ok(json!({
            "items": [{ "dedup_key": "m1", "title": "Persisted", "tier": "digest" }],
            "cursor": "cur-42"
        }))])),
    })
    .unwrap();

    p1.run(&ctx1, PulseRunReq::default()).await.unwrap();
    p1.dismiss(PulseDismissReq {
        source: src("chat"),
        dedup_key: key("muted"),
        snooze_ms: None,
        until_ms: None,
        reason: None,
        clear: false,
    })
    .await
    .unwrap();
    p1.ingest_signal(PulseSignal {
        source: src("code_review"),
        dedup_key: key("pr-9"),
        title: "Queued across restart".into(),
        summary: None,
        tier: PulseTier::Digest,
        url: None,
        timestamp_ms: None,
        meta: Value::Null,
    })
    .await
    .unwrap();

    let node = store.node_get(DEFAULT_STATE_NODE_ID).unwrap().unwrap();
    assert!(node.has_tag(STATE_NODE_TAG));

    // Fresh Pulse instance backed by the same Store resumes cursor, seen, dismissal, and pending.
    now.store(60_000, Ordering::SeqCst);
    let p2 = Pulse::default()
        .with_store(Arc::clone(&store))
        .with_clock(clock);
    let mut ctx2 = Context::new();
    ctx2.install(&p2).unwrap();
    let seen2 = Arc::new(Mutex::new(Vec::new()));
    ctx2.install(&ChatContributor {
        seen_requests: Arc::clone(&seen2),
        responses: Arc::new(Mutex::new(vec![Ok(json!({
            "items": [
                { "dedup_key": "m1", "title": "Already emitted", "tier": "digest" },
                { "dedup_key": "muted", "title": "Still muted", "tier": "urgent" },
                { "dedup_key": "m2", "title": "Brand new", "tier": "digest" }
            ],
            "cursor": "cur-43"
        }))])),
    })
    .unwrap();

    let (report, events) = p2.run(&ctx2, PulseRunReq::default()).await.unwrap();
    let req2: CollectRequest = serde_json::from_value(lock_or_recover(&seen2)[0].clone()).unwrap();
    assert_eq!(req2.since_ms, Some(50_000));
    assert_eq!(req2.cursor.as_deref(), Some("cur-42"));
    assert_eq!(report.counts.deduplicated, 1);
    assert_eq!(report.counts.suppressed, 1);
    assert!(report.urgent.is_empty());
    let keys: Vec<String> = report.digest.iter().map(|i| i.key()).collect();
    assert_eq!(keys, vec!["code_review:pr-9", "chat:m2"]);
    assert_eq!(events.len(), 1);

    // Colliding untagged node is rejected instead of overwritten.
    store
        .node_put(
            &Caller::agent("other").unwrap(),
            NodePutReq {
                id: Some("pulse:foreign".into()),
                tags: vec!["note".into()],
                body: json!({ "hello": "world" }),
                expected_version: None,
            },
        )
        .unwrap();
    let p_bad = Pulse::new(PulseConfig {
        state_node_id: "pulse:foreign".into(),
        ..PulseConfig::default()
    })
    .unwrap()
    .with_store(store);
    assert!(p_bad
        .sources(&ctx2, PulseSourcesReq::default())
        .unwrap_err()
        .contains(STATE_NODE_TAG));
}

#[tokio::test]
async fn pulse_oop_plugin_toml_callback_and_tool_and_runs_without_pulse() {
    let dir = TempDir::new().unwrap();
    let review_dir = dir.path().join("code_review");
    std::fs::create_dir_all(&review_dir).unwrap();
    let cb_script = review_dir.join("collect.sh");
    let cb_log = review_dir.join("req.json");
    std::fs::write(
        &cb_script,
        format!(
            "#!/bin/sh\ncat > \"{}\"\nprintf '%s\\n' '{{\"ok\":true,\"emit\":[{{\"kind\":\"pulse.collected\",\"payload\":{{\"items\":[{{\"dedup_key\":\"pr-7\",\"title\":\"Review PR 7\",\"tier\":\"digest\"}}],\"cursor\":\"rev-7\",\"next_hint_ms\":120000}}}}]}}'\n",
            cb_log.display()
        ),
    )
    .unwrap();
    std::fs::write(
        review_dir.join("plugin.toml"),
        format!(
            r#"name = "code_review"
version = "0.1.0"

[capabilities]
allow = ["events.blocking", "events.emit"]
emit_allow = ["pulse.collected", "pulse.signal"]

[[callbacks]]
pattern = "pulse.collect.code_review"
mode = "blocking"
state = "none"
on_timeout = "fail_closed"
command = ["/bin/sh", "{}"]
"#,
            cb_script.display()
        ),
    )
    .unwrap();

    let chat_dir = dir.path().join("chat_oop");
    std::fs::create_dir_all(&chat_dir).unwrap();
    let tool_script = chat_dir.join("collect_tool.sh");
    std::fs::write(
        &tool_script,
        "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' '{\"items\":[{\"dedup_key\":\"dm-3\",\"title\":\"Urgent DM\",\"tier\":\"urgent\"}],\"cursor\":\"dm-3\"}'\n",
    )
    .unwrap();
    std::fs::write(
        chat_dir.join("plugin.toml"),
        format!(
            r#"name = "chat_oop"
version = "0.1.0"

[capabilities]
allow = ["tools"]

[[tools]]
name = "pulse.collect.chat_oop"
description = "Optional pulse pull provider for chat_oop"
door = "read"
command = ["/bin/sh", "{}"]
"#,
            tool_script.display()
        ),
    )
    .unwrap();

    // (a) Contributors (both in-proc and OOP) run cleanly when Pulse is NOT installed.
    let specs_alone = vec![
        load_spec_from_path_with_default_grant(&review_dir, None, true).unwrap(),
        load_spec_from_path_with_default_grant(&chat_dir, None, true).unwrap(),
    ];
    let mut exec_alone = ExecPlugins::from_specs(specs_alone);
    exec_alone.prepare().await.unwrap();
    let mut ctx_alone = Context::new();
    ctx_alone.install(&exec_alone).unwrap();
    ctx_alone
        .install(&ChatContributor {
            seen_requests: Arc::new(Mutex::new(Vec::new())),
            responses: Arc::new(Mutex::new(Vec::new())),
        })
        .unwrap();
    let q_alone = EventQueue::default();
    q_alone.push(Event::new("chat.incoming", json!({ "id": "m-solo" })));
    ctx_alone.event_queue = Some(q_alone);
    ctx_alone.run().await.unwrap();
    assert!(!cb_log.exists(), "callback should not run without Pulse");

    // (b) With Pulse installed, both OOP bindings are discovered and polled cleanly.
    let specs = vec![
        load_spec_from_path_with_default_grant(&review_dir, None, true).unwrap(),
        load_spec_from_path_with_default_grant(&chat_dir, None, true).unwrap(),
    ];
    let mut exec = ExecPlugins::from_specs(specs);
    exec.prepare().await.unwrap();

    let (now, clock) = manual_clock(100_000);
    let pulse = Pulse::default().with_clock(clock);
    let mut ctx = Context::new();
    ctx.install(&exec).unwrap();
    ctx.install(&pulse).unwrap();

    // OOP callback contributor stays hidden from LLM tool specs.
    let tool_names: Vec<String> = ctx
        .base_tool_specs()
        .into_iter()
        .filter_map(|v| v["name"].as_str().map(str::to_string))
        .collect();
    assert!(!tool_names.contains(&"pulse.collect.code_review".to_string()));
    assert!(tool_names.contains(&"pulse.collect.chat_oop".to_string()));

    let listed = pulse.sources(&ctx, PulseSourcesReq::default()).unwrap();
    assert_eq!(listed.sources.len(), 2);
    assert_eq!(listed.sources[0].source, src("chat_oop"));
    assert_eq!(listed.sources[0].binding, Some(SourceBinding::Tool));
    assert_eq!(listed.sources[1].source, src("code_review"));
    assert_eq!(listed.sources[1].binding, Some(SourceBinding::Callback));
    assert_eq!(listed.sources[1].plugin.as_deref(), Some("code_review"));

    let q = EventQueue::default();
    let stop = CancellationToken::new();
    let report: PulseReport = serde_json::from_value(
        call_tool_json(&mut ctx, TOOL_PULSE_RUN, json!({}), &q, &stop)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(report.urgent.len(), 1);
    assert_eq!(report.urgent[0].key(), "chat_oop:dm-3");
    assert_eq!(report.digest.len(), 1);
    assert_eq!(report.digest[0].key(), "code_review:pr-7");

    // `pulse.collected` never leaks onto the global EventQueue; urgent dequeues before digest.
    let emitted = drain_all(&q);
    let kinds: Vec<&str> = emitted.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, vec![EVENT_PULSE_URGENT, EVENT_PULSE_DIGEST]);
    assert!(!kinds.contains(&EVENT_PULSE_COLLECTED));

    // Second run forwards persisted cursor and since_ms to the OOP callback.
    now.store(110_000, Ordering::SeqCst);
    let (r2, ev2) = pulse.run(&ctx, PulseRunReq::default()).await.unwrap();
    assert!(r2.quiet && ev2.is_empty());
    let logged: Value = serde_json::from_str(&std::fs::read_to_string(&cb_log).unwrap()).unwrap();
    assert_eq!(logged["params"]["payload"]["since_ms"], json!(100_000));
    assert_eq!(logged["params"]["payload"]["cursor"], json!("rev-7"));
}

#[tokio::test]
async fn pulse_opt_in_cadence_emits_digest_and_tainted_turn_enforces_doors() {
    let pulse = Pulse::new(PulseConfig {
        enabled: true,
        interval_ms: 25,
        ..PulseConfig::default()
    })
    .unwrap();

    let mut ctx = Context::new();
    ctx.install(&pulse).unwrap();

    // Verify tool DoorClass enforcement on a tainted turn.
    let q = EventQueue::default();
    let stop = CancellationToken::new();
    ctx.update_turn_state(|s| s.tainted = true);
    assert!(
        call_tool_json(&mut ctx, TOOL_PULSE_SOURCES, json!({}), &q, &stop)
            .await
            .is_ok()
    );
    assert!(
        call_tool_json(&mut ctx, TOOL_PULSE_CHECK, json!({}), &q, &stop)
            .await
            .is_ok()
    );
    assert!(
        call_tool_json(&mut ctx, TOOL_PULSE_RUN, json!({}), &q, &stop)
            .await
            .is_err()
    );
    assert!(call_tool_json(
        &mut ctx,
        TOOL_PULSE_DISMISS,
        json!({ "source": "chat", "dedup_key": "k" }),
        &q,
        &stop
    )
    .await
    .is_err());
    ctx.update_turn_state(|s| s.tainted = false);

    let polls = Arc::new(AtomicUsize::new(0));
    let polls_c = Arc::clone(&polls);
    ctx.on("pulse.collect.chat", ["pulse.collect.chat"], move |_, _| {
        let polls_c = Arc::clone(&polls_c);
        async move {
            let n = polls_c.fetch_add(1, Ordering::SeqCst);
            let items = if n == 0 {
                json!([{ "dedup_key": "tick-1", "title": "Scheduled ping", "tier": "digest" }])
            } else {
                json!([])
            };
            Ok(Output {
                value: json!({ "items": items }),
                ..Output::default()
            })
        }
    });

    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_c = Arc::clone(&ticks);
    ctx.on("test.count_tick", [EVENT_PULSE_TICK], move |_, _| {
        ticks_c.fetch_add(1, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });

    let digests = Arc::new(Mutex::new(Vec::new()));
    let digests_c = Arc::clone(&digests);
    ctx.on(
        "test.stop_on_digest",
        [EVENT_PULSE_DIGEST],
        move |inp, _| {
            let digests_c = Arc::clone(&digests_c);
            async move {
                lock_or_recover(&digests_c).push(inp.payload().clone());
                Ok(Output::default().with_emit(Event::new("shutdown", json!({}))))
            }
        },
    );

    tokio::time::timeout(Duration::from_secs(3), ctx.run())
        .await
        .expect("periodic pulse.tick should fire and trigger shutdown")
        .unwrap();
    assert!(ticks.load(Ordering::SeqCst) >= 1);
    assert_eq!(lock_or_recover(&digests).len(), 1);
}

#[test]
fn pulse_config_validation_allowlist_and_bounded_state() {
    assert!(PulseConfig::from_value(&json!({ "unknown": 1 })).is_err());
    assert!(PulseConfig::from_value(&json!({ "interval_ms": 0 })).is_err());
    assert!(PulseConfig::from_value(&json!({ "interval_ms": MAX_INTERVAL_MS + 1 })).is_err());
    assert!(PulseConfig::from_value(&json!({ "source_timeout_ms": 0 })).is_err());
    assert!(PulseConfig::from_value(&json!({ "state_node_id": " pulse:state " })).is_err());
    assert!(PulseConfig::from_value(&json!({ "sources": ["Bad.Source"] })).is_err());
    assert!(SourceId::parse("a:b").is_err());
    assert!(SourceId::parse("*").is_err());
    assert!(DedupKey::parse("has\nnewline").is_err());

    // Dismiss argument validation.
    assert!(PulseDismissReq {
        source: src("chat"),
        dedup_key: key("k"),
        snooze_ms: Some(10),
        until_ms: Some(200),
        reason: None,
        clear: false,
    }
    .into_action(100)
    .is_err());
    assert!(PulseDismissReq {
        source: src("chat"),
        dedup_key: key("k"),
        snooze_ms: Some(10),
        until_ms: None,
        reason: None,
        clear: true,
    }
    .into_action(100)
    .is_err());
    assert!(PulseDismissReq {
        source: src("chat"),
        dedup_key: key("k"),
        snooze_ms: None,
        until_ms: Some(100),
        reason: None,
        clear: false,
    }
    .into_action(100)
    .is_err());
    assert!(PulseDismissReq {
        source: src("chat"),
        dedup_key: key("k"),
        snooze_ms: Some(0),
        until_ms: None,
        reason: None,
        clear: false,
    }
    .into_action(100)
    .is_err());

    // Source allowlist + bounded pending and seen capacities.
    let cfg = PulseConfig {
        sources: vec![src("chat")],
        ..PulseConfig::default()
    };
    let mut state = PulseState::default();
    let blocked = PulseSignal {
        source: src("other"),
        dedup_key: key("k0"),
        title: "Blocked".into(),
        summary: None,
        tier: PulseTier::Urgent,
        url: None,
        timestamp_ms: None,
        meta: Value::Null,
    }
    .into_item(1)
    .unwrap();
    assert_eq!(
        apply_signal(&mut state, &cfg, blocked, 1).0.outcome,
        SignalOutcome::Filtered
    );

    let mut saw_eviction = false;
    for i in 0..=MAX_PENDING_ITEMS {
        let item = PulseSignal {
            source: src("chat"),
            dedup_key: key(&format!("p-{i}")),
            title: format!("Item {i}"),
            summary: None,
            tier: PulseTier::Digest,
            url: None,
            timestamp_ms: None,
            meta: Value::Null,
        }
        .into_item(i as u64)
        .unwrap();
        let (res, _) = apply_signal(&mut state, &cfg, item, i as u64);
        saw_eviction |= res.evicted_pending;
    }
    assert!(saw_eviction);
    assert_eq!(state.pending.len(), MAX_PENDING_ITEMS);
    assert_eq!(state.pending[0].dedup_key, key("p-1"));

    for i in 0..=MAX_SEEN_ITEMS {
        let item = PulseSignal {
            source: src("chat"),
            dedup_key: key(&format!("u-{i}")),
            title: format!("Urgent {i}"),
            summary: None,
            tier: PulseTier::Urgent,
            url: None,
            timestamp_ms: None,
            meta: Value::Null,
        }
        .into_item(i as u64)
        .unwrap();
        apply_signal(&mut state, &cfg, item, i as u64);
    }
    assert_eq!(state.seen.len(), MAX_SEEN_ITEMS);
    assert!(!state.seen.contains_key("chat:u-0"));
}
