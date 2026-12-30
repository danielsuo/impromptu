//! Store catalog ORM, keyset pagination, and 429 cooldown recovery tests for [`impromptu_models`].

use impromptu_models::{
    effective_model_health, ensure_model_tables, has_active_models_for_provider,
    list_active_models, model_to_ui_json, pick_default_model, upsert_models_for_provider, Model,
};

#[test] // allow_core_test
fn list_active_models_and_upsert_paginate_past_2000_provider_rows() {
    let store = impromptu_store::in_memory_store();
    let caller = impromptu_core::state::Caller::new("test");
    ensure_model_tables(&store).unwrap();
    let active_ttl = Some(600_000_i64);

    let mut acme_rows: Vec<Model> = (0..2425)
        .map(|i| Model {
            id: format!("acme:recipe-{i:04}"),
            provider: "acme".into(),
            display_name: format!("recipe-{i:04}"),
            status: "live".into(),
            available: true,
            ttl_ms: active_ttl,
            ..Default::default()
        })
        .collect();
    acme_rows.push(Model {
        id: "acme:expired-recipe".into(),
        provider: "acme".into(),
        display_name: "expired-recipe".into(),
        status: "live".into(),
        available: true,
        ttl_ms: Some(1),
        ..Default::default()
    });

    let mut ops: Vec<_> = acme_rows
        .iter()
        .map(|m| impromptu_core::state::CommitOp::table_put(&caller.principal, m, true).unwrap())
        .collect();
    for (id, provider) in [
        ("anthropic:opus-high", "anthropic"),
        ("beta:alpha-high", "beta"),
        ("codex:gpt-astra", "codex"),
        ("delta:model-1", "delta"),
        ("gemini/gemini-2.5-flash", "gemini"),
        ("omega:auto", "omega"),
    ] {
        let m = Model {
            id: id.into(),
            provider: provider.into(),
            display_name: id.into(),
            status: "live".into(),
            available: true,
            ttl_ms: active_ttl,
            ..Default::default()
        };
        ops.push(impromptu_core::state::CommitOp::table_put(&caller.principal, &m, true).unwrap());
    }
    store.commit(&[], &ops).unwrap();

    // Advance past the 1ms TTL on acme:expired-recipe.
    let check_now = store.now_ms() + 100;
    let active = list_active_models(&store, check_now).unwrap();
    assert_eq!(active.len(), 2425 + 6, "expected all 2431 active rows, got {}", active.len());
    assert!(!active.iter().any(|r| r.id == "acme:expired-recipe"));
    for expected in [
        "acme:recipe-2424",
        "anthropic:opus-high",
        "beta:alpha-high",
        "codex:gpt-astra",
        "delta:model-1",
        "gemini/gemini-2.5-flash",
        "omega:auto",
    ] {
        assert!(
            active.iter().any(|r| r.id == expected),
            "missing {expected} after 2000-row boundary"
        );
    }
    assert!(has_active_models_for_provider(&store, "acme", check_now).unwrap());
    assert!(has_active_models_for_provider(&store, "anthropic", check_now).unwrap());
    assert!(!has_active_models_for_provider(&store, "missing", check_now).unwrap());

    // upsert_models_for_provider must also paginate >2000 existing rows to prune stale entries.
    let updated_acme: Vec<Model> = (0..2424)
        .map(|i| Model {
            id: format!("acme:recipe-{i:04}"),
            provider: "acme".into(),
            display_name: format!("recipe-{i:04}"),
            status: "live".into(),
            available: true,
            ttl_ms: active_ttl,
            ..Default::default()
        })
        .collect();
    let (upserted, pruned) =
        upsert_models_for_provider(&store, &caller, "acme", &updated_acme, check_now).unwrap();
    assert_eq!(upserted, 2424);
    assert_eq!(pruned, 2, "expected acme:recipe-2424 and acme:expired-recipe pruned");
    let after = list_active_models(&store, check_now).unwrap();
    assert_eq!(after.len(), 2424 + 6);
    assert!(!after.iter().any(|r| r.id == "acme:recipe-2424"));
}

#[test]
fn expired_429_cooldown_recovers_in_health_ui_json_and_default_picker() {
    let now_ms: i64 = 1_750_000_000_000;

    // 1. Active cooldown remains 429_exhausted and unavailable.
    let active = effective_model_health("429_exhausted", false, Some(now_ms + 60_000), now_ms);
    assert_eq!(active.status, "429_exhausted");
    assert!(!active.available);
    assert!(active.in_cooldown);
    assert!(!active.cooldown_expired);
    assert!(!active.is_healthy());

    // 2. Expired 429 cooldown recovers to live / available.
    let expired = effective_model_health("429_exhausted", false, Some(now_ms - 1_000), now_ms);
    assert_eq!(expired.status, "live");
    assert!(expired.available);
    assert!(!expired.in_cooldown);
    assert!(expired.cooldown_expired);
    assert!(expired.is_healthy());

    // 3. Unbounded 429_exhausted (no cooldown_until) stays unavailable.
    let unbounded = effective_model_health("429_exhausted", false, None, now_ms);
    assert_eq!(unbounded.status, "429_exhausted");
    assert!(!unbounded.is_healthy());

    // 4. Non-429 exhausted row without cooldown remains exhausted.
    let quota_zero = effective_model_health("exhausted", false, None, now_ms);
    assert_eq!(quota_zero.status, "exhausted");
    assert!(!quota_zero.is_healthy());

    // 5. End-to-end projection through Store -> model_to_ui_json + pick_default_model.
    let store = impromptu_store::in_memory_store();
    ensure_model_tables(&store).unwrap();
    let caller = impromptu_core::state::Caller::new("test");
    upsert_models_for_provider(
        &store,
        &caller,
        "acme",
        &[
            Model {
                id: "acme/expired-429".into(),
                provider: "acme".into(),
                display_name: "Expired 429".into(),
                status: "429_exhausted".into(),
                available: false,
                no_limit: true,
                cooldown_until: Some(now_ms - 5_000),
                last_error: Some("HTTP 429: stale".into()),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
            Model {
                id: "acme/active-429".into(),
                provider: "acme".into(),
                display_name: "Active 429".into(),
                status: "429_exhausted".into(),
                available: false,
                no_limit: true,
                cooldown_until: Some(now_ms + 60_000),
                last_error: Some("HTTP 429: active".into()),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
        ],
        now_ms,
    )
    .unwrap();
    let rows = list_active_models(&store, now_ms).unwrap();
    let exp_row = rows.iter().find(|r| r.id == "acme/expired-429").unwrap();
    let act_row = rows.iter().find(|r| r.id == "acme/active-429").unwrap();

    let exp_ui = model_to_ui_json(exp_row, now_ms);
    assert_eq!(exp_ui["status"], "live");
    assert_eq!(exp_ui["available"], true);
    assert!(exp_ui.get("cooldown_until").is_none());
    assert!(exp_ui.get("last_error").is_none());

    let act_ui = model_to_ui_json(act_row, now_ms);
    assert_eq!(act_ui["status"], "429_exhausted");
    assert_eq!(act_ui["available"], false);
    assert_eq!(act_ui["cooldown_until"], now_ms + 60_000);

    assert_eq!(
        pick_default_model(&rows, "acme/expired-429", now_ms).as_deref(),
        Some("acme/expired-429")
    );
}

#[test] // allow_core_test
fn pick_default_model_honors_healthy_preferred_even_when_metered() {
    let now_ms: i64 = 1_750_000_000_000;
    let store = impromptu_store::in_memory_store();
    ensure_model_tables(&store).unwrap();
    let caller = impromptu_core::state::Caller::new("test");
    upsert_models_for_provider(
        &store,
        &caller,
        "acme",
        &[
            Model {
                id: "alpha-free".into(),
                provider: "acme".into(),
                tier: "unthrottled".into(),
                status: "live".into(),
                available: true,
                no_limit: true,
                metering: Some("NO_LIMIT".into()),
                bucket_id: Some("internal".into()),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
            Model {
                id: "preferred-metered".into(),
                provider: "acme".into(),
                tier: "usable".into(),
                status: "live".into(),
                available: true,
                no_limit: false,
                metering: Some("REQ".into()),
                bucket_id: Some("shared".into()),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
            Model {
                id: "zulu-metered".into(),
                provider: "acme".into(),
                tier: "usable".into(),
                status: "live".into(),
                available: true,
                no_limit: false,
                metering: Some("REQ".into()),
                bucket_id: Some("shared".into()),
                ttl_ms: Some(86_400_000),
                ..Default::default()
            },
        ],
        now_ms,
    )
    .unwrap();
    let rows = list_active_models(&store, now_ms).unwrap();

    // Explicit healthy preferred model wins even when metered (`no_limit = false`),
    // including provider-qualified `provider/id` or `provider:id` forms.
    assert_eq!(
        pick_default_model(&rows, "preferred-metered", now_ms).as_deref(),
        Some("preferred-metered")
    );
    assert_eq!(
        pick_default_model(&rows, "acme/preferred-metered", now_ms).as_deref(),
        Some("preferred-metered")
    );
    assert_eq!(
        pick_default_model(&rows, "acme:preferred-metered", now_ms).as_deref(),
        Some("preferred-metered")
    );
    // Without preference (or when preferred is missing/unhealthy), unthrottled wins and arbitrary
    // metered rows are not promoted.
    assert_eq!(pick_default_model(&rows, "", now_ms).as_deref(), Some("alpha-free"));
    assert_eq!(pick_default_model(&rows, "missing-model", now_ms).as_deref(), Some("alpha-free"));

    // Cooldown on preferred falls back to healthy unthrottled model, not another metered model.
    impromptu_models::record_model_status(
        &store,
        &caller,
        "preferred-metered",
        false,
        Some(now_ms + 60_000),
        Some("429 RESOURCE_EXHAUSTED"),
    )
    .unwrap();
    let cooled = list_active_models(&store, now_ms).unwrap();
    assert_eq!(
        pick_default_model(&cooled, "preferred-metered", now_ms).as_deref(),
        Some("alpha-free")
    );

    // If no unthrottled model exists and preferred is empty, returns None rather than an arbitrary
    // metered row.
    let metered_only: Vec<_> = cooled.into_iter().filter(|r| !r.record.no_limit).collect();
    assert!(pick_default_model(&metered_only, "", now_ms).is_none());
}

#[tokio::test]
async fn model_router_strategies_pre_chunk_failover_hedged_stream_cancellation_and_live_swap() {
    use impromptu_models::{
        deterministic_quota_jitter_ms, parse_model_slash_command, quota_mark_key, HedgeConfig,
        ModelRoute, ModelRouter, RouteStrategy, EVENT_MODEL_SWAP,
    };
    use impromptu_store::in_memory_store;
    use impromptu_core::agent::{ChunkSink, Message, Model as HostModel, ModelReply, StreamChunk};
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::sync::Notify;
    use tokio_util::sync::CancellationToken;

    struct StubModel {
        id: String,
        calls: AtomicUsize,
        completed: AtomicUsize,
        fail_429: AtomicBool,
        partial_then_429: AtomicBool,
        first_token_delay: Duration,
        last_cancel: Mutex<Option<CancellationToken>>,
        chunks: Vec<String>,
    }

    impl StubModel {
        fn new(id: &str, chunks: &[&str], delay_ms: u64) -> Arc<Self> {
            Arc::new(Self {
                id: id.into(),
                calls: AtomicUsize::new(0),
                completed: AtomicUsize::new(0),
                fail_429: AtomicBool::new(false),
                partial_then_429: AtomicBool::new(false),
                first_token_delay: Duration::from_millis(delay_ms),
                last_cancel: Mutex::new(None),
                chunks: chunks.iter().map(|s| (*s).to_string()).collect(),
            })
        }
    }

    impl HostModel for StubModel {
        fn model_id(&self) -> Option<String> {
            Some(self.id.clone())
        }
        fn complete<'a>(
            &'a self,
            msgs: &'a [Message],
            tools: &'a [Value],
            on_chunk: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            self.complete_cancellable(msgs, tools, CancellationToken::new(), on_chunk)
        }
        fn complete_cancellable<'a>(
            &'a self,
            _: &'a [Message],
            _: &'a [Value],
            cancel: CancellationToken,
            on_chunk: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_cancel.lock().unwrap() = Some(cancel.clone());
            if !self.first_token_delay.is_zero() {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        // Even if a buggy caller tried emitting after cancel, router gate drops it.
                        on_chunk(StreamChunk::Text(format!("LATE-LEAK-{}", self.id)));
                        return Err("cancelled".into());
                    }
                    _ = tokio::time::sleep(self.first_token_delay) => {}
                }
            }
            if self.partial_then_429.load(Ordering::SeqCst) {
                on_chunk(StreamChunk::Text("partial-".into()));
                return Err("HTTP 429 mid-stream quota cut".into());
            }
            if self.fail_429.load(Ordering::SeqCst) {
                return Err("HTTP 429 Too Many Requests; Retry-After: 4".into());
            }
            let mut full = String::new();
            for c in &self.chunks {
                if cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                on_chunk(StreamChunk::Text(c.clone()));
                full.push_str(c);
            }
            self.completed.fetch_add(1, Ordering::SeqCst);
            Ok(ModelReply {
                text: full,
                meta: json!({"model": self.id}).as_object().unwrap().clone(),
                ..Default::default()
            })
            })
        }
    }

    let store = in_memory_store();

    // 1. Strategy selection (`CostAware`, `TaskAware`, `QuotaAware`) + pre-first-chunk 429 failover
    //    writing shared `quota.mark.*` to `Store`, plus post-first-chunk no-splice safety.
    let m_expensive = StubModel::new("acme/pro", &["pro-", "ok"], 0);
    let m_cheap = StubModel::new("acme/lite", &["lite-", "ok"], 0);
    let m_code = StubModel::new("acme/coder", &["code-", "ok"], 0);

    let router = ModelRouter::new(vec![
        ModelRoute::new("acme/pro", m_expensive.clone())
            .with_priority(0)
            .with_cost_per_million(12.0)
            .with_tags(["reasoning"]),
        ModelRoute::new("acme/lite", m_cheap.clone())
            .with_priority(1)
            .with_cost_per_million(0.5)
            .with_tags(["fast"]),
        ModelRoute::new("acme/coder", m_code.clone())
            .with_priority(2)
            .with_cost_per_million(4.0)
            .with_tags(["code"]),
    ])
    .with_store(store.clone(), "agent-router")
    .with_strategy(RouteStrategy::LowestCost { max_cost_per_million: None });

    let r_cost = router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(r_cost.text, "lite-ok");
    assert_eq!(r_cost.meta["model"], json!("acme/lite"));

    router.set_strategy(RouteStrategy::TaskTag {
        default_tag: None,
        tool_followup_tag: Some("fast".into()),
    });
    router.set_task_tag(Some("code".into()));
    let r_task = router.complete(&[Message::user("refactor fn")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(r_task.text, "code-ok");
    router.set_task_tag(None);

    // ActiveFirst (quota-aware) + pre-first-chunk 429 on `acme/pro` -> fails over to `acme/lite`
    // and writes `quota.mark.acme/pro` into `Store` so the NEXT call skips `acme/pro` directly.
    router.set_strategy(RouteStrategy::ActiveFirst);
    m_expensive.fail_429.store(true, Ordering::SeqCst);
    let pro_before = m_expensive.calls.load(Ordering::SeqCst);
    let r_fo = router.complete(&[Message::user("solve")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(r_fo.text, "lite-ok");
    assert_eq!(m_expensive.calls.load(Ordering::SeqCst), pro_before + 1);
    let mark_id = format!("state:agent:agent-router:{}", quota_mark_key("acme/pro"));
    let mark_node =
        store.node_get(&mark_id).unwrap().expect("429 failover must record Store quota mark");
    assert!(mark_node.body["until_ms"].as_u64().unwrap_or(0) > 0);
    assert!(
        mark_node.has_tag("state") && mark_node.has_tag(impromptu_models::TAG_QUOTA_STATE),
        "ModelRouter 429 failover quota mark must carry ['state', 'quota_state'], got {:?}",
        mark_node.tags
    );

    // Next call skips cooled `acme/pro` directly (`pro_calls` unchanged!).
    let r_skip = router.complete(&[Message::user("solve 2")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(r_skip.text, "lite-ok");
    assert_eq!(
        m_expensive.calls.load(Ordering::SeqCst),
        pro_before + 1,
        "cooled primary must be skipped without another 429 hit"
    );

    // Post-first-chunk 429 MUST NOT fail over or splice chunks from fallback.
    m_cheap.partial_then_429.store(true, Ordering::SeqCst);
    let mut partial_chunks = Vec::new();
    let mut p_sink = |c: StreamChunk| {
        if let StreamChunk::Text(s) = c {
            partial_chunks.push(s);
        }
    };
    let mid_err = router
        .complete(&[Message::user("stream")], &[], &mut p_sink)
        .await
        .expect_err("mid-stream 429 after first chunk must not splice fallback");
    assert!(mid_err.contains("429"), "got {mid_err}");
    assert_eq!(partial_chunks, vec!["partial-"]);
    m_cheap.partial_then_429.store(false, Ordering::SeqCst);

    // 2. First-token hedged stream racing: slow primary stalls 400ms, hedge starts after 25ms,
    //    emits first chunk at +30ms -> cancels slow primary immediately via `CancellationToken`
    //    and yields ONLY hedge chunks (zero `LATE-LEAK-*` splicing).
    let slow = StubModel::new("acme/slow", &["SLOW-1", "SLOW-2"], 400);
    let fast = StubModel::new("acme/fast", &["FAST-1", "FAST-2"], 5);
    let hedged = ModelRouter::new(vec![
        ModelRoute::new("acme/slow", slow.clone()).with_priority(0),
        ModelRoute::new("acme/fast", fast.clone()).with_priority(1),
    ])
    .with_hedge(HedgeConfig::new(Duration::from_millis(25), 2));

    let seen_chunks = Arc::new(Mutex::new(Vec::<String>::new()));
    let sc = Arc::clone(&seen_chunks);
    let mut sink = move |c: StreamChunk| {
        if let StreamChunk::Text(s) = c {
            sc.lock().unwrap().push(s);
        }
    };
    let t0 = Instant::now();
    let h_reply = hedged.complete(&[Message::user("race")], &[], &mut sink).await.unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(250),
        "hedge must win without waiting 400ms for slow primary: {:?}",
        t0.elapsed()
    );
    assert_eq!(h_reply.text, "FAST-1FAST-2");
    assert_eq!(h_reply.meta["model"], json!("acme/fast"));
    assert_eq!(h_reply.meta["hedged"], json!(true));
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1, "slow primary started first");
    assert!(
        slow.last_cancel
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled),
        "losing primary CancellationToken must be cancelled immediately when hedge emits first token"
    );
    assert_eq!(
        slow.completed.load(Ordering::SeqCst),
        0,
        "losing primary aborted before completion"
    );
    assert_eq!(
        *seen_chunks.lock().unwrap(),
        vec!["FAST-1".to_string(), "FAST-2".to_string()],
        "zero spliced chunks from cancelled loser"
    );

    // When primary responds before hedge delay, hedge candidate is NEVER called.
    let instant_primary = StubModel::new("acme/instant", &["INST"], 0);
    let unused_hedge = StubModel::new("acme/backup", &["BAK"], 0);
    let hedged2 = ModelRouter::new(vec![
        ModelRoute::new("acme/instant", instant_primary.clone()).with_priority(0),
        ModelRoute::new("acme/backup", unused_hedge.clone()).with_priority(1),
    ])
    .with_hedge(HedgeConfig::new(Duration::from_millis(80), 2));
    let r_inst = hedged2.complete(&[Message::user("quick")], &[], &mut |_| {}).await.unwrap();
    assert_eq!(r_inst.text, "INST");
    assert_eq!(unused_hedge.calls.load(Ordering::SeqCst), 0);

    // 3. Lock-free concurrent `swap_now` during an in-flight call + invalid swap rejection.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    struct HoldModel(Arc<Notify>, Arc<Notify>);
    impl HostModel for HoldModel {
        fn model_id(&self) -> Option<String> {
            Some("acme/hold".into())
        }
        fn complete<'a>(
            &'a self,
            _: &'a [Message],
            _: &'a [Value],
            _: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
                self.0.notify_one();
                self.1.notified().await;
                Ok(ModelReply {
                    text: "held-done".into(),
                    meta: json!({"model": "acme/hold"}).as_object().unwrap().clone(),
                    ..Default::default()
                })
            })
        }
    }
    let next_m = StubModel::new("acme/next", &["next-done"], 0);
    let live_router = Arc::new(ModelRouter::new(vec![
        ModelRoute::new("acme/hold", Arc::new(HoldModel(entered.clone(), release.clone()))),
        ModelRoute::new("acme/next", next_m.clone()),
    ]));
    let lr_c = Arc::clone(&live_router);
    let inflight = tokio::spawn(async move {
        lr_c.complete(&[Message::user("in-flight")], &[], &mut |_| {}).await
    });
    tokio::time::timeout(Duration::from_secs(1), entered.notified()).await.unwrap();

    // Swap atomically while `acme/hold` is still awaiting `release` — never blocks!
    let meta = live_router.swap_now("acme/next", "user_slash").unwrap();
    assert_eq!(meta.model, "acme/next");
    assert_eq!(live_router.active_model_id().as_deref(), Some("acme/next"));
    assert!(live_router.swap_now("acme/missing", "bad").is_err());
    assert_eq!(live_router.active_model_id().as_deref(), Some("acme/next"));

    release.notify_one();
    assert_eq!(inflight.await.unwrap().unwrap().text, "held-done");
    assert_eq!(
        live_router.complete(&[Message::user("after")], &[], &mut |_| {}).await.unwrap().text,
        "next-done"
    );

    // 4. `/model <target>` slash helper + deterministic bounded jitter.
    let ev = parse_model_slash_command("  /model gemini/gemini-2.5-pro  ").expect("valid /model");
    assert_eq!(ev.kind, EVENT_MODEL_SWAP);
    assert_eq!(ev.payload["model"], json!("gemini/gemini-2.5-pro"));
    assert_eq!(parse_model_slash_command("/model").unwrap().payload["model"], json!(""));
    assert!(parse_model_slash_command("/models").is_none());
    assert!(parse_model_slash_command("hello /model x").is_none());

    let ja = deterministic_quota_jitter_ms("worker-a", "acme/pro", 1_000_000, 1_500);
    let ja2 = deterministic_quota_jitter_ms("worker-a", "acme/pro", 1_000_000, 1_500);
    let jb = deterministic_quota_jitter_ms("worker-b", "acme/pro", 1_000_000, 1_500);
    assert_eq!(ja, ja2);
    assert!(ja <= 1_500 && jb <= 1_500);
    assert_ne!(ja, jb, "sibling agents stagger deterministically");
}

#[tokio::test]
async fn quota_guard_and_models_park_share_store_marks_across_siblings_and_hot_swap_mid_turn() {
    use impromptu_core::{Context, Event, EventQueue, Output};
    use impromptu_models::{
        parse_model_slash_command, quota_mark_key, ModelRoute, ModelRouter, Models, QuotaGuard,
        EVENT_QUOTA_CLEARED, STATE_MODELS_ACTIVE,
    };
    use impromptu_store::in_memory_store;
    use impromptu_turn::{run_turn_loop, Turn, TURN_PARKED_EVENT, TURN_RESUMED_EVENT};
    use impromptu_core::agent::{ChunkSink, Message, Model as HostModel, ModelReply};
    use impromptu_turn::ContextTurnExt;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::sync::Notify;

    struct SwitchableBackend {
        id: String,
        throttled: AtomicBool,
        calls: AtomicUsize,
        histories: Mutex<Vec<Vec<Message>>>,
        reply: String,
        sig: Option<String>,
    }

    impl SwitchableBackend {
        fn new(id: &str, throttled: bool, reply: &str, sig: Option<&str>) -> Arc<Self> {
            Arc::new(Self {
                id: id.into(),
                throttled: AtomicBool::new(throttled),
                calls: AtomicUsize::new(0),
                histories: Mutex::new(Vec::new()),
                reply: reply.into(),
                sig: sig.map(str::to_string),
            })
        }
    }

    impl HostModel for SwitchableBackend {
        fn model_id(&self) -> Option<String> {
            Some(self.id.clone())
        }
        fn complete<'a>(
            &'a self,
            msgs: &'a [Message],
            _: &'a [Value],
            _: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.histories.lock().unwrap().push(msgs.to_vec());
                if self.throttled.load(Ordering::SeqCst) {
                    Err("HTTP 429 RESOURCE_EXHAUSTED; Retry-After: 8".into())
                } else {
                    Ok(ModelReply {
                        text: self.reply.clone(),
                        signature: self.sig.clone(),
                        meta: json!({"model": self.id}).as_object().unwrap().clone(),
                        ..Default::default()
                    })
                }
            })
        }
    }

    let shared_store = in_memory_store();

    // Agent A: starts on healthy `gemini/model-a` for turn 1 (producing a signed assistant reply),
    // then `gemini/model-a` goes 429 on turn 2 -> `QuotaGuard` parks Agent A and writes
    // `quota.mark.gemini/model-a` to `shared_store` -> sibling Agent B proactively parks with 0
    // HTTP calls -> user sends `/model gemini/model-b` to Agent A -> invalid `/model gemini/nope`
    // keeps Agent A parked, valid `/model gemini/model-b` hot-swaps live `ModelSlot` + `ModelRouter`
    // + `Store` + `models.active` and completes turn 2 with full history and stamped `Message.model`.
    let m_a = SwitchableBackend::new("gemini/model-a", false, "from-a", Some("sig-model-a"));
    let m_b = SwitchableBackend::new("gemini/model-b", false, "from-b", Some("sig-model-b"));

    // Only `gemini/model-a` is in `QuotaGuard.candidates` so exhausting `model-a` parks cleanly
    // while `gemini/model-b` remains an explicit user/operator `model.swap` target in `Models`.
    let router_a = ModelRouter::new(vec![
        ModelRoute::new("gemini/model-a", m_a.clone()).with_priority(0),
        ModelRoute::new("gemini/model-b", m_b.clone()).with_priority(1),
    ])
    .with_active("gemini/model-a")
    .with_failover(false)
    .with_store(shared_store.clone(), "agent-a");

    let mut ctx_a = Context::new();
    ctx_a.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(router_a.clone()))));
    ctx_a.plugin_state_insert("model_hint", json!({"model": "gemini/model-a"}));
    Turn::default().register(&mut ctx_a);
    Models::new()
        .with_store(shared_store.clone())
        .with_actor("agent-a")
        .with_router(router_a.clone())
        .register(&mut ctx_a)
        .unwrap();
    QuotaGuard::default()
        .with_candidates(["gemini/model-a"])
        .with_store(shared_store.clone())
        .with_agent_id("agent-a")
        .with_cooldown_ms(15_000, 30_000)
        .with_max_retry_after_ms(1_000)
        .with_wake_jitter_ms(400)
        .register(&mut ctx_a)
        .unwrap();

    let a_parked = Arc::new(Notify::new());
    let ap_c = Arc::clone(&a_parked);
    let a_turn1_done = Arc::new(Notify::new());
    let at1_c = Arc::clone(&a_turn1_done);
    let a_resumes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let ar_c = Arc::clone(&a_resumes);
    let q_a = EventQueue::default();
    let q_a_obs = q_a.clone();
    let m_a_obs = Arc::clone(&m_a);
    let flipped = Arc::new(AtomicBool::new(false));
    ctx_a.on("obs_a", ["turn.done", TURN_PARKED_EVENT, TURN_RESUMED_EVENT], move |inp, _| {
        let ap_c = Arc::clone(&ap_c);
        let at1_c = Arc::clone(&at1_c);
        let ar_c = Arc::clone(&ar_c);
        let q_a_obs = q_a_obs.clone();
        let m_a_obs = Arc::clone(&m_a_obs);
        let flipped = Arc::clone(&flipped);
        async move {
            match inp.kind() {
                "turn.done" => {
                    // On completion of turn 1, flip `gemini/model-a` into 429 and enqueue turn 2
                    // before the turn loop drains to idle.
                    if !flipped.swap(true, Ordering::SeqCst) {
                        m_a_obs.throttled.store(true, Ordering::SeqCst);
                        q_a_obs.push(Event::new(
                            "external",
                            json!({"source": "cli", "text": "turn 2 hits 429"}),
                        ));
                    }
                    at1_c.notify_one();
                }
                TURN_PARKED_EVENT => ap_c.notify_one(),
                TURN_RESUMED_EVENT => ar_c.lock().unwrap().push(inp.payload().clone()),
                _ => {}
            }
            Ok(Output::default())
        }
    });

    q_a.push(Event::new("external", json!({"source": "cli", "text": "turn 1 on A"})));
    ctx_a.event_queue = Some(q_a.clone());
    let task_a = tokio::spawn(async move {
        let r = run_turn_loop(&mut ctx_a).await;
        (ctx_a, r)
    });

    tokio::time::timeout(Duration::from_secs(2), a_turn1_done.notified()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), a_parked.notified())
        .await
        .expect("Agent A must park when QuotaGuard candidates are 429-exhausted");
    assert_eq!(m_a.calls.load(Ordering::SeqCst), 2, "zero retry spin loop after park");
    let shared_mark = shared_store
        .node_get(&format!(
            "state:{}:{}",
            shared_store.default_caller().principal,
            quota_mark_key("gemini/model-a")
        ))
        .unwrap()
        .expect("Agent A must write shared quota.mark to Store");
    assert!(
        shared_mark.has_tag("state") && shared_mark.has_tag(impromptu_models::TAG_QUOTA_STATE),
        "QuotaGuard shared mark must carry ['state', 'quota_state'], got {:?}",
        shared_mark.tags
    );

    // Sibling Agent B sharing `shared_store` starts a turn on `gemini/model-a` -> proactively
    // parks on `model.call` with ZERO calls to `m_a_b`!
    let m_a_b = SwitchableBackend::new("gemini/model-a", true, "from-a-b", None);
    let mut ctx_b = Context::new();
    ctx_b.set_model(Arc::new(impromptu_turn::CoreModelAdapter(m_a_b.clone())));
    ctx_b.plugin_state_insert("model_hint", json!({"model": "gemini/model-a"}));
    Turn::default().register(&mut ctx_b);
    QuotaGuard::default()
        .with_candidates(["gemini/model-a"])
        .with_store(shared_store.clone())
        .with_agent_id("agent-b")
        .with_wake_jitter_ms(20)
        .register(&mut ctx_b)
        .unwrap();
    let b_parked = Arc::new(Notify::new());
    let bp_c = Arc::clone(&b_parked);
    ctx_b.on("obs_b", [TURN_PARKED_EVENT], move |_, _| {
        let bp_c = Arc::clone(&bp_c);
        async move {
            bp_c.notify_one();
            Ok(Output::default())
        }
    });
    let q_b = EventQueue::default();
    q_b.push(Event::new("external", json!({"source": "cli", "text": "sibling turn"})));
    ctx_b.event_queue = Some(q_b.clone());
    let task_b = tokio::spawn(async move { run_turn_loop(&mut ctx_b).await });

    tokio::time::timeout(Duration::from_secs(2), b_parked.notified())
        .await
        .expect("Sibling Agent B must proactively park from shared Store quota.mark");
    assert_eq!(
        m_a_b.calls.load(Ordering::SeqCst),
        0,
        "Sibling Agent B must NOT hammer throttled model while Store quota.mark is active"
    );

    // Back on Agent A: invalid `/model gemini/bogus` returns error and keeps Agent A parked!
    q_a.push(parse_model_slash_command("/model gemini/bogus").unwrap().with_priority(10));
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(m_a.calls.load(Ordering::SeqCst), 2, "invalid swap must not retry throttled model");
    assert_eq!(m_b.calls.load(Ordering::SeqCst), 0);
    assert!(a_resumes.lock().unwrap().is_empty());

    // Valid `/model gemini/model-b` swaps live mid-turn, wakes with 0 jitter, preserves full
    // conversation history (including turn 1's signed reply stamped `gemini/model-a`), and finishes!
    let swap_t0 = Instant::now();
    q_a.push(parse_model_slash_command("/model gemini/model-b").unwrap().with_priority(10));
    q_a.push(Event::new("shutdown", json!(null)));
    let (ctx_a_done, res_a) = tokio::time::timeout(Duration::from_secs(2), task_a)
        .await
        .expect("Agent A must resume and finish on gemini/model-b")
        .unwrap();
    assert!(
        swap_t0.elapsed() < Duration::from_millis(300),
        "model.swap must wake immediately without quota.cleared jitter: {:?}",
        swap_t0.elapsed()
    );
    assert_eq!(res_a.unwrap().as_text(), Some("from-b"));
    assert_eq!(router_a.active_model_id().as_deref(), Some("gemini/model-b"));
    assert_eq!(
        ctx_a_done.plugin_state_get(STATE_MODELS_ACTIVE).unwrap()["model"],
        json!("gemini/model-b")
    );
    assert_eq!(
        shared_store
            .node_get(&format!("state:agent:agent-a:{STATE_MODELS_ACTIVE}"))
            .unwrap()
            .unwrap()
            .body["model"],
        json!("gemini/model-b")
    );
    // Fresh `ModelRouter` after process restart restores persisted active model from Store.
    let reloaded_router = ModelRouter::new(vec![
        ModelRoute::new("gemini/model-a", m_a.clone()),
        ModelRoute::new("gemini/model-b", m_b.clone()),
    ])
    .with_store(shared_store.clone(), "agent:agent-a");
    let restored = reloaded_router.restore().await.unwrap().expect("restored active model");
    assert_eq!(restored.model, "gemini/model-b");
    assert_eq!(reloaded_router.active_model_id().as_deref(), Some("gemini/model-b"));

    let msgs_a = &ctx_a_done.turn_state().messages;
    assert_eq!(msgs_a.len(), 4);
    assert_eq!(msgs_a[1].content, "from-a");
    assert_eq!(msgs_a[1].signature.as_deref(), Some("sig-model-a"));
    assert_eq!(msgs_a[1].model.as_deref(), Some("gemini/model-a"));
    assert_eq!(msgs_a[2].content, "turn 2 hits 429");
    assert_eq!(msgs_a[3].content, "from-b");
    assert_eq!(msgs_a[3].model.as_deref(), Some("gemini/model-b"));

    let b_hist = m_b.histories.lock().unwrap().clone();
    assert_eq!(b_hist.len(), 1);
    assert_eq!(b_hist[0].len(), 3, "model-b received full prior history + resumed prompt");
    assert_eq!(b_hist[0][1].model.as_deref(), Some("gemini/model-a"));

    // Now quota clears on `gemini/model-a`: clear mark + wake Agent B via relayed `store.event`
    // `{ kind: "quota.cleared" }` -> Agent B completes and emits `quota.cleared` `StoreEvent`!
    m_a_b.throttled.store(false, Ordering::SeqCst);
    let now_clear =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
            as u64;
    impromptu_models::clear_shared_quota_mark(
        &None,
        Some(&shared_store.as_hooked_backend()),
        "gemini/model-a",
        now_clear,
    )
    .await
    .unwrap();
    q_b.push(Event::new(
        "store.event",
        json!({"kind": EVENT_QUOTA_CLEARED, "payload": {"model": "gemini/model-a"}}),
    ));
    q_b.push(Event::new("shutdown", json!(null)));
    let res_b = tokio::time::timeout(Duration::from_secs(2), task_b)
        .await
        .expect("Sibling Agent B must wake on quota.cleared and succeed")
        .unwrap()
        .unwrap();
    assert_eq!(res_b.as_text(), Some("from-a-b"));
    assert_eq!(m_a_b.calls.load(Ordering::SeqCst), 1, "called once after quota cleared");
    let store_evs = shared_store.events_since(0, None).unwrap();
    assert!(
        store_evs.iter().any(|e| e.kind == EVENT_QUOTA_CLEARED),
        "Store must record quota.cleared StoreEvent: {store_evs:?}"
    );

    // 3. Automatic `quota.cleared` StoreEvent on natural timeout recovery + bare-`Model` (no
    //    `ModelRouter`) `Models::with_candidate` live `ModelSlot` swap via `Output.extensions`.
    let auto_store = in_memory_store();
    let m_c1 = SwitchableBackend::new("gemini/c1", true, "c1-recovered", None);
    let m_c2 = SwitchableBackend::new("gemini/c2", false, "c2-bare-swapped", None);
    let mut ctx_c = Context::new();
    Turn::default().register(&mut ctx_c);
    Models::new()
        .with_store(auto_store.clone())
        .with_actor("agent-c")
        .with_candidate("gemini/c1", m_c1.clone())
        .with_candidate("gemini/c2", m_c2.clone())
        .register(&mut ctx_c)
        .unwrap();
    QuotaGuard::default()
        .with_candidates(["gemini/c1"])
        .with_store(auto_store.clone())
        .with_agent_id("agent-c")
        .with_cooldown_ms(30, 30)
        .with_max_retry_after_ms(0)
        .with_wake_jitter_ms(0)
        .register(&mut ctx_c)
        .unwrap();
    let m_c1_heal = Arc::clone(&m_c1);
    ctx_c.on("heal_on_park", [TURN_PARKED_EVENT], move |_, _| {
        m_c1_heal.throttled.store(false, Ordering::SeqCst);
        async { Ok(Output::default()) }
    });
    let q_c = EventQueue::default();
    let q_c_next = q_c.clone();
    let c_swapped = Arc::new(AtomicBool::new(false));
    ctx_c.on("after_c1_done", ["turn.done"], move |_, _| {
        let q_c_next = q_c_next.clone();
        let c_swapped = Arc::clone(&c_swapped);
        async move {
            if !c_swapped.swap(true, Ordering::SeqCst) {
                q_c_next.push(parse_model_slash_command("/model gemini/c2").unwrap());
                q_c_next.push(Event::new(
                    "external",
                    json!({"source": "cli", "text": "after bare swap"}),
                ));
                q_c_next.push(Event::new("shutdown", json!(null)));
            }
            Ok(Output::default())
        }
    });
    q_c.push(Event::new("external", json!({"source": "cli", "text": "auto-heal"})));
    ctx_c.event_queue = Some(q_c);
    let res_c = run_turn_loop(&mut ctx_c).await.unwrap();
    assert_eq!(res_c.as_text(), Some("c2-bare-swapped"));
    assert_eq!(m_c1.calls.load(Ordering::SeqCst), 2, "1 initial 429 + 1 post-park recovery");
    assert_eq!(m_c2.calls.load(Ordering::SeqCst), 1, "bare ModelSlot swapped to gemini/c2");
    let c_msgs = &ctx_c.turn_state().messages;
    assert_eq!(c_msgs[1].model.as_deref(), Some("gemini/c1"));
    assert_eq!(c_msgs[3].model.as_deref(), Some("gemini/c2"));
    let auto_evs = auto_store.events_since(0, None).unwrap();
    assert!(
        auto_evs.iter().any(|e| e.kind == EVENT_QUOTA_CLEARED && e.target == "gemini/c1"),
        "QuotaGuard model.done must automatically emit quota.cleared StoreEvent: {auto_evs:?}"
    );
}

#[tokio::test]
async fn model_router_context_fork_isolates_child_model_swap_and_preserves_message_models() {
    use impromptu_core::{Context, Event, EventQueue};
    use impromptu_models::{parse_model_slash_command, ModelRoute, ModelRouter, Models};
    use impromptu_turn::{run_turn_loop, Turn};
    use impromptu_core::agent::{ChunkSink, Message, Model as HostModel, ModelReply};
    use impromptu_turn::ContextTurnExt;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct EchoModel(&'static str, AtomicUsize);
    impl HostModel for EchoModel {
        fn model_id(&self) -> Option<String> {
            Some(self.0.into())
        }
        fn complete<'a>(
            &'a self,
            _: &'a [Message],
            _: &'a [Value],
            _: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
                let n = self.1.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(ModelReply {
                    text: format!("{}:{n}", self.0),
                    thought: format!("plan-{n}"),
                    signature: Some(format!("sig-{}-{n}", self.0)),
                    ..Default::default()
                })
            })
        }
    }

    let m1 = Arc::new(EchoModel("gemini/parent-pro", AtomicUsize::new(0)));
    let m2 = Arc::new(EchoModel("gemini/child-flash", AtomicUsize::new(0)));
    let router = ModelRouter::new(vec![
        ModelRoute::new("gemini/parent-pro", m1.clone()),
        ModelRoute::new("gemini/child-flash", m2.clone()),
    ]);

    let mut parent = Context::default();
    Models::new().with_router(router.clone()).register(&mut parent).unwrap();
    Turn::default().register(&mut parent);

    // 1. Parent runs turn 1 on `gemini/parent-pro` and stamps `Message.model` + thought signature.
    let q_p = EventQueue::default();
    q_p.push(Event::new("external", json!({"source": "cli", "text": "parent-turn-1"})));
    parent.event_queue = Some(q_p);
    let r_p1 = run_turn_loop(&mut parent).await.unwrap();
    assert_eq!(r_p1.as_text(), Some("gemini/parent-pro:1"));
    assert_eq!(parent.turn_state().messages[1].model.as_deref(), Some("gemini/parent-pro"));

    // 2. Fork child `Context` with branched parent conversation history, hot-swap child via
    // `/model gemini/child-flash`, and run a child turn.
    let mut child = parent.fork();
    child.set_turn_state(parent.turn_state());
    let q_c = EventQueue::default();
    q_c.push(parse_model_slash_command("/model gemini/child-flash").unwrap());
    q_c.push(Event::new("external", json!({"source": "cli", "text": "child-turn"})));
    child.event_queue = Some(q_c);
    let r_c = run_turn_loop(&mut child).await.unwrap();
    assert_eq!(r_c.as_text(), Some("gemini/child-flash:1"));

    // Child carries cross-model history (`gemini/parent-pro` -> `gemini/child-flash`) ready for
    // leaf wire `signatureValidationBoundary: true` without mutating the parent router or state.
    let child_msgs = &child.turn_state().messages;
    assert_eq!(child_msgs[1].model.as_deref(), Some("gemini/parent-pro"));
    assert_eq!(child_msgs[1].signature.as_deref(), Some("sig-gemini/parent-pro-1"));
    assert_eq!(child_msgs[3].model.as_deref(), Some("gemini/child-flash"));
    assert_eq!(child.plugin_state_get("model_hint").unwrap()["model"], "gemini/child-flash");

    // 3. Parent remains strictly on `gemini/parent-pro` and serves turn 2 without leakage.
    assert_eq!(router.active_model_id().as_deref(), Some("gemini/parent-pro"));
    assert_eq!(parent.plugin_state_get("model_hint").unwrap()["model"], "gemini/parent-pro");
    let q_p2 = EventQueue::default();
    q_p2.push(Event::new("external", json!({"source": "cli", "text": "parent-turn-2"})));
    parent.event_queue = Some(q_p2);
    let r_p2 = run_turn_loop(&mut parent).await.unwrap();
    assert_eq!(r_p2.as_text(), Some("gemini/parent-pro:2"));
    assert_eq!(parent.turn_state().messages.len(), 4);
    assert_eq!(parent.turn_state().messages[3].model.as_deref(), Some("gemini/parent-pro"));
    assert_eq!(m1.1.load(Ordering::SeqCst), 2);
    assert_eq!(m2.1.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn r1_router_selector_bounds_dedup_hedged_non_throttle_zero_cooldown_and_non_turn() {
    use impromptu_core::{CancellationToken, Context, Event, EventQueue};
    use impromptu_models::{
        model_swap_event, quota_cleared_event, quota_mark_key, HedgeConfig, ModelRoute,
        ModelRouter, Models, QuotaGuard, RouteContext, RouteSelector,
    };
    use impromptu_store::in_memory_store;
    use impromptu_core::agent::{ChunkSink, Message, Model as RuntimeModel, ModelReply};
    use impromptu_turn::ContextTurnExt;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    // 1. `model_swap_event` and `quota_cleared_event` carry `payload["turn"] == false`
    //    (matching `impromptu_turn::event_is_non_turn`) and no dead `"non_turn"` key.
    let swap_ev = model_swap_event("gemini/m2", "test");
    assert!(impromptu_turn::event_is_non_turn(&swap_ev));
    assert_eq!(swap_ev.payload["turn"], json!(false));
    assert!(swap_ev.payload.get("non_turn").is_none());

    let clear_ev = quota_cleared_event("gemini/m1", 12_345);
    assert!(impromptu_turn::event_is_non_turn(&clear_ev));
    assert_eq!(clear_ev.payload["turn"], json!(false));
    assert!(clear_ev.payload.get("non_turn").is_none());

    // 2. Custom `RouteSelector` returning out-of-bounds and duplicate indices never panics
    //    and tries each valid route at most once.
    struct NoisySelector(Vec<usize>);
    impl RouteSelector for NoisySelector {
        fn rank(&self, _: &[ModelRoute], _: Option<&str>, _: &RouteContext) -> Vec<usize> {
            self.0.clone()
        }
    }
    struct StatusFail(&'static str, Arc<AtomicUsize>, &'static str);
    impl RuntimeModel for StatusFail {
        fn model_id(&self) -> Option<String> {
            Some(self.0.into())
        }
        fn complete<'a>(
            &'a self,
            _: &'a [Message],
            _: &'a [Value],
            _: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
                self.1.fetch_add(1, Ordering::SeqCst);
                Err(self.2.into())
            })
        }
    }
    let route = |id: &'static str, c: Arc<AtomicUsize>, err: &'static str| {
        ModelRoute::new(id, Arc::new(StatusFail(id, c, err)))
    };

    let c0 = Arc::new(AtomicUsize::new(0));
    let c1 = Arc::new(AtomicUsize::new(0));
    let router = ModelRouter::new(vec![
        route("r/0", c0.clone(), "HTTP 429 throttled"),
        route("r/1", c1.clone(), "HTTP 429 throttled"),
    ])
    .with_selector(Arc::new(NoisySelector(vec![999, 1, 1, 42, 0, 1])));
    assert!(router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
    assert_eq!(c0.load(Ordering::SeqCst), 1, "r/0 must run once despite duplicates");
    assert_eq!(c1.load(Ordering::SeqCst), 1, "r/1 must run once despite duplicates");

    // All-OOB selector returns clean Err without panicking.
    let oob_router =
        ModelRouter::new(vec![route("r/0", Arc::new(AtomicUsize::new(0)), "HTTP 429")])
            .with_selector(Arc::new(NoisySelector(vec![7, usize::MAX])));
    assert!(oob_router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());

    // 3. `execute_hedged` does NOT cascade to unhedged fallback routes when all hedged legs
    //    fail with non-throttle HTTP 400 (or when `with_failover(false)`), while still failing
    //    over when all hedged legs fail with HTTP 429 under `with_failover(true)`.
    let h2 = Arc::new(AtomicUsize::new(0));
    let hedged_400 = ModelRouter::new(vec![
        route("h/0", Arc::new(AtomicUsize::new(0)), "HTTP 400 bad request"),
        route("h/1", Arc::new(AtomicUsize::new(0)), "HTTP 400 bad request"),
        route("h/2", h2.clone(), "HTTP 400 bad request"),
    ])
    .with_hedge(HedgeConfig { delay: Duration::from_millis(0), max_parallel: 2 });
    assert!(hedged_400.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
    assert_eq!(h2.load(Ordering::SeqCst), 0, "non-throttle 400 must not cascade to h/2");

    let nf2 = Arc::new(AtomicUsize::new(0));
    let hedged_no_fo = ModelRouter::new(vec![
        route("h/0", Arc::new(AtomicUsize::new(0)), "HTTP 429 quota"),
        route("h/1", Arc::new(AtomicUsize::new(0)), "HTTP 429 quota"),
        route("h/2", nf2.clone(), "HTTP 429 quota"),
    ])
    .with_failover(false)
    .with_hedge(HedgeConfig { delay: Duration::from_millis(0), max_parallel: 2 });
    assert!(hedged_no_fo.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
    assert_eq!(nf2.load(Ordering::SeqCst), 0, "with_failover(false) must not cascade to h/2");

    let fo2 = Arc::new(AtomicUsize::new(0));
    let hedged_429 = ModelRouter::new(vec![
        route("h/0", Arc::new(AtomicUsize::new(0)), "HTTP 429 quota"),
        route("h/1", Arc::new(AtomicUsize::new(0)), "HTTP 429 quota"),
        route("h/2", fo2.clone(), "HTTP 429 quota"),
    ])
    .with_hedge(HedgeConfig { delay: Duration::from_millis(0), max_parallel: 2 });
    assert!(hedged_429.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
    assert_eq!(fo2.load(Ordering::SeqCst), 1, "throttle 429 with failover=true must try h/2");

    // 4. `with_cooldown_ms(0, 0)` skips writing already-expired `QuotaMark`s to `Store`.
    let zero_store = in_memory_store();
    let mut zero_ctx = Context::new();
    QuotaGuard::default()
        .with_candidates(["r/zero"])
        .with_cooldown_ms(0, 0)
        .with_max_retry_after_ms(0)
        .with_store(zero_store.clone())
        .register(&mut zero_ctx)
        .unwrap();
    zero_ctx
        .dispatch_turn_event(
            Event::new("model.error", json!({"model": "r/zero", "status": 429, "error": "429"})),
            1,
            &EventQueue::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    let zero_actor = zero_store.default_caller().principal.clone();
    assert!(
        zero_store
            .node_get(&format!("state:{zero_actor}:{}", quota_mark_key("r/zero")))
            .unwrap()
            .is_none(),
        "0ms cooldown must not write an already-expired quota mark"
    );

    // 5. Explicit-caller `Store` (`with_plugin_actor`) + mismatched `.with_actor(...)` writes
    //    strictly to `store.default_caller().principal` instead of failing ACL checks.
    let bound_store = impromptu_store::in_memory_store().with_plugin_actor("agent:bound");
    let mut bound_ctx = Context::new();
    let bound_router =
        ModelRouter::new(vec![route("r/bound", Arc::new(AtomicUsize::new(0)), "HTTP 429")]);
    Models::new()
        .with_actor("agent:mismatched")
        .with_store(bound_store.clone())
        .with_router(bound_router)
        .register(&mut bound_ctx)
        .unwrap();
    bound_ctx
        .dispatch_turn_event(
            Event::new("model.swap", json!({"turn": false, "model": "r/bound"})),
            1,
            &EventQueue::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(
        bound_store.node_get("state:agent:bound:model_hint").unwrap().unwrap().body["model"],
        "r/bound"
    );
    assert!(bound_store.node_get("state:agent:mismatched:model_hint").unwrap().is_none());
}

mod virtual_and_advisor_tests {
    use async_trait::async_trait;
    use impromptu_core::plugin::{
        EventParams, HelloParams, HelloReply, HostContext, ToolCallParams, METHOD_EVENT_HANDLE,
        METHOD_PLUGIN_HELLO, METHOD_STATE_GET, METHOD_TOOLS_CALL,
    };
    use impromptu_core::rpc::{RpcPeer, RpcRegistry};
    use impromptu_core::{Context, Event, EventQueue, Func, Output};
    use impromptu_models::{
        branch_scope_state_key, build_models_plugin, last_cross_model_boundary_index,
        model_fork_event, model_swap_event, parse_fork_slash_command,
        parse_virtual_model_state_key, quota_mark_key, virtual_model_state_key, Advisor,
        AdvisorConfig, BranchScope, BranchVirtualState, ModelRoute, ModelRouter, Models, QuotaMark,
        RouteReason, StickyPolicy, VirtualModelSpec, VirtualResolution, ADVISOR_TOOL_NAME,
    };
    use impromptu_store::in_memory_store;
    use impromptu_tape::{read_tape_log, reconstruct_branch_from_path, Tape, TAPE_STATE_KEY};
    use impromptu_turn::plugin::{EventHandleResult, ToolCallResult};
    use impromptu_core::agent::{ChunkSink, Message, Model as HostModel, ModelReply, ToolCall};
    use impromptu_core::tool::{ContextToolExt, FuncToolExt};
    use impromptu_turn::ContextTurnExt;
    use impromptu_turn::{Turn, TurnConfig};
    use serde_json::{json, Value};
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use tokio::io::BufReader;
    use tokio_util::sync::CancellationToken;

    struct ScriptedStep {
        reply: Result<ModelReply, String>,
        delay_ms: u64,
    }

    impl ScriptedStep {
        fn text(text: &str) -> Self {
            Self { reply: Ok(ModelReply { text: text.into(), ..Default::default() }), delay_ms: 0 }
        }

        fn text_with_usage(text: &str, input: u64, output: u64, total: u64) -> Self {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "usage".into(),
                json!({
                    "input_tokens": input,
                    "output_tokens": output,
                    "total_tokens": total,
                }),
            );
            Self {
                reply: Ok(ModelReply { text: text.into(), meta, ..Default::default() }),
                delay_ms: 0,
            }
        }

        fn tool_call(text: &str, id: &str, name: &str, args: Value) -> Self {
            Self {
                reply: Ok(ModelReply {
                    text: text.into(),
                    calls: vec![ToolCall {
                        id: id.into(),
                        name: name.into(),
                        args,
                        signature: None,
                    }],
                    ..Default::default()
                }),
                delay_ms: 0,
            }
        }

        fn err(msg: &str) -> Self {
            Self { reply: Err(msg.into()), delay_ms: 0 }
        }
    }

    #[derive(Clone, Debug)]
    struct ObservedCall {
        messages: Vec<Message>,
        tool_names: Vec<String>,
    }

    struct ScriptedModel {
        id: String,
        steps: Mutex<VecDeque<ScriptedStep>>,
        observed: Arc<Mutex<Vec<ObservedCall>>>,
    }

    impl ScriptedModel {
        fn new(id: &str, steps: Vec<ScriptedStep>) -> (Arc<Self>, Arc<Mutex<Vec<ObservedCall>>>) {
            let observed = Arc::new(Mutex::new(Vec::new()));
            let m = Arc::new(Self {
                id: id.into(),
                steps: Mutex::new(steps.into()),
                observed: observed.clone(),
            });
            (m, observed)
        }
    }

    impl HostModel for ScriptedModel {
        fn model_id(&self) -> Option<String> {
            Some(self.id.clone())
        }

        fn complete<'a>(
            &'a self,
            messages: &'a [Message],
            tools: &'a [Value],
            on_chunk: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            self.complete_cancellable(messages, tools, CancellationToken::new(), on_chunk)
        }

        fn complete_cancellable<'a>(
            &'a self,
            messages: &'a [Message],
            tools: &'a [Value],
            cancel: CancellationToken,
            _on_chunk: ChunkSink<'a>,
        ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move {
                let tool_names: Vec<String> =
                    tools.iter().filter_map(|t| t["name"].as_str().map(String::from)).collect();
                self.observed
                    .lock()
                    .unwrap()
                    .push(ObservedCall { messages: messages.to_vec(), tool_names });
                let next = self.steps.lock().unwrap().pop_front();
                match next {
                    Some(step) => {
                        if step.delay_ms > 0 {
                            tokio::select! {
                                () = cancel.cancelled() => return Err("cancelled".into()),
                                () = tokio::time::sleep(Duration::from_millis(step.delay_ms)) => {}
                            }
                        }
                        step.reply
                    }
                    None => {
                        Ok(ModelReply { text: format!("ok from {}", self.id), ..Default::default() })
                    }
                }
            })
        }
    }

    fn enqueue_prompts(ctx: &mut Context, events: Vec<Event>) {
        // One-shot + turn-sequenced source: delivers non-turn events (e.g. `/fork`, `/model`)
        // strictly after preceding user turns complete, and ignores re-runs across `Context::fork`.
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let has_interleaved_ctrl = events.iter().skip(1).any(|e| e.priority > 0);
        if !has_interleaved_ctrl {
            ctx.source(move |sink, _| {
                let events = events.clone();
                let fired = fired.clone();
                async move {
                    if fired.swap(true, Ordering::SeqCst) {
                        return;
                    }
                    for ev in events {
                        sink.push(ev);
                    }
                    sink.push(Event::new("shutdown", Value::Null));
                }
            });
            return;
        }
        let turn_done = Arc::new(tokio::sync::Notify::new());
        let td_c = turn_done.clone();
        ctx.on("__test_seq_gate", ["turn.done"], move |_, _| {
            let td_c = td_c.clone();
            async move {
                td_c.notify_one();
                Ok(Output::default())
            }
        });
        ctx.source(move |sink, stop| {
            let events = events.clone();
            let fired = fired.clone();
            let turn_done = turn_done.clone();
            async move {
                if fired.swap(true, Ordering::SeqCst) {
                    return;
                }
                for ev in events {
                    let waits_turn = ev.kind == "external";
                    sink.push(ev);
                    if waits_turn {
                        if stop.run_until_cancelled(turn_done.notified()).await.is_none() {
                            return;
                        }
                    } else {
                        tokio::task::yield_now().await;
                    }
                }
                tokio::task::yield_now().await;
                sink.push(Event::new("shutdown", Value::Null));
            }
        });
    }

    fn user_ev(text: &str) -> Event {
        Event::new("external", json!({"source": "cli", "text": text}))
    }

    #[test]
    fn virtual_model_state_key_encoding_and_slash_fork_are_collision_free() {
        let s1 = BranchScope::new("sess.alpha", "beta");
        let s2 = BranchScope::new("sess", "alpha.beta");
        let s3 = BranchScope::new("sess/1:2", "feat%main.v2");
        assert_ne!(branch_scope_state_key(&s1), branch_scope_state_key(&s2));
        assert_eq!(branch_scope_state_key(&s1), virtual_model_state_key("sess.alpha", "beta"));
        for scope in [&s1, &s2, &s3] {
            let key = branch_scope_state_key(scope);
            assert!(key.starts_with("models.virtual."));
            assert_eq!(
                parse_virtual_model_state_key(&key).as_ref(),
                Some(scope),
                "roundtrip failed for {key}",
            );
        }
        assert!(parse_virtual_model_state_key("models.virtual.onlyone").is_none());
        assert!(parse_virtual_model_state_key("models.virtual.a.b.c").is_none());
        assert!(parse_virtual_model_state_key("models.active").is_none());

        for r in
            [RouteReason::User, RouteReason::Continuation, RouteReason::Retry, RouteReason::Direct]
        {
            assert_eq!(RouteReason::parse(r.as_str()), Ok(r));
        }
        assert!(RouteReason::parse("bogus").is_err());

        let ev_auto = parse_fork_slash_command("/fork").unwrap();
        assert_eq!(ev_auto.kind, "model.fork");
        assert!(
            ev_auto.payload.get("branch_id").is_none() || ev_auto.payload["branch_id"].is_null()
        );
        let ev_named = parse_fork_slash_command("  /fork   exp-b  ").unwrap();
        assert_eq!(ev_named.kind, "model.fork");
        assert_eq!(ev_named.payload["branch_id"], "exp-b");
        assert!(parse_fork_slash_command("/forklift").is_none());
        assert!(parse_fork_slash_command("/model foo").is_none());
        let ev = model_fork_event(Some("exp-b".into()), None, "slash");
        assert_eq!(ev.kind, "model.fork");
        assert_eq!(ev.payload["branch_id"], "exp-b");
    }

    #[tokio::test]
    async fn virtual_model_splits_logical_tape_model_from_physical_messages_and_pins_prompt_cache()
    {
        let dir = tempfile::tempdir().unwrap();
        let tape_path = dir.path().join("sess-virt.jsonl");
        let store = in_memory_store();

        // Turn 1 (alpha): tool call -> continuation reply (sticky on alpha!).
        let (m_alpha, obs_alpha) = ScriptedModel::new(
            "phys/alpha",
            vec![
                ScriptedStep::tool_call("checking alpha", "c1", "ping", json!({"n": 1})),
                ScriptedStep::text("turn 1 done via alpha"),
            ],
        );
        // Turn 2 (beta): transient 503 on attempt 0 -> retry succeeds on beta (sticky!) with tool
        // call -> continuation finishes on beta (sticky!).
        // Turn 3 (beta): tool call on beta -> continuation hits pre-chunk 429 on beta -> cools beta
        // and fails over cleanly to gamma!
        let (m_beta, obs_beta) = ScriptedModel::new(
            "phys/beta",
            vec![
                ScriptedStep::err("[model_error status=502 retryable=true] transient bad gateway"),
                ScriptedStep::tool_call("beta retry ok", "c2", "ping", json!({"n": 2})),
                ScriptedStep::text("turn 2 done via beta"),
                ScriptedStep::tool_call("turn 3 start", "c3", "ping", json!({"n": 3})),
                ScriptedStep::err("HTTP 429 RESOURCE_EXHAUSTED"),
            ],
        );
        let (m_gamma, obs_gamma) = ScriptedModel::new(
            "phys/gamma",
            vec![
                ScriptedStep::text("turn 3 failover done via gamma"),
                ScriptedStep::text("direct gamma reply"),
            ],
        );

        type ResolverEntry = (RouteReason, Option<String>);
        let resolver_log: Arc<Mutex<Vec<ResolverEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let resolver_log_c = resolver_log.clone();
        let order = ["phys/alpha", "phys/beta", "phys/beta"];
        let router = ModelRouter::new(vec![
            ModelRoute::new("phys/alpha", m_alpha).with_priority(0),
            ModelRoute::new("phys/beta", m_beta).with_priority(1),
            ModelRoute::new("phys/gamma", m_gamma).with_priority(2),
        ])
        .with_store(store.clone(), "agent:virt")
        .with_virtual_model(
            VirtualModelSpec::from_fn("auto/plan-exec", move |inp| {
                resolver_log_c.lock().unwrap().push((inp.reason, inp.state.resolved_model.clone()));
                if inp.reason == RouteReason::Direct {
                    // Direct call returns a custom state that MUST NOT be persisted by default!
                    return Ok(VirtualResolution::model("phys/gamma")
                        .with_state(json!({"user_turns": 999})));
                }
                let prev_turns = inp.state.custom["user_turns"].as_u64().unwrap_or(0);
                if inp.reason == RouteReason::User {
                    let idx = (prev_turns as usize).min(order.len() - 1);
                    let chosen = order[idx];
                    let mut cands = vec![chosen.to_string()];
                    for r in inp.routes {
                        if r.id != chosen && !inp.route_ctx.is_cooled(&r.id) {
                            cands.push(r.id.clone());
                        }
                    }
                    Ok(VirtualResolution::candidates(cands)
                        .with_state(json!({"user_turns": prev_turns + 1})))
                } else {
                    // Continuation failover after sticky route hit 429: prefer gamma among uncooled.
                    let cands: Vec<String> = inp
                        .routes
                        .iter()
                        .rev()
                        .filter(|r| !inp.route_ctx.is_cooled(&r.id))
                        .map(|r| r.id.clone())
                        .collect();
                    Ok(VirtualResolution::candidates(cands))
                }
            })
            .with_sticky(StickyPolicy::TurnSticky)
            .with_context_tokens(200_000),
        )
        .unwrap()
        .with_active("auto/plan-exec");

        assert_eq!(router.active_model_id().as_deref(), Some("auto/plan-exec"));
        assert!(router.is_virtual_model("auto/plan-exec"));

        let mut ctx = Context::new();
        ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(router.clone()))));
        ctx.plugin_state_insert("model_hint", json!({"model": "auto/plan-exec"}));
        ctx.tool(Func::tool_typed::<Value, _, _>("ping", "echo ping", |args, _| async move {
            Ok(Output::text(args["n"].to_string()))
        }));
        type RouteTrace = (String, String, String, bool);
        let model_traces: Arc<Mutex<Vec<RouteTrace>>> = Arc::new(Mutex::new(Vec::new()));
        let mt_c = model_traces.clone();
        ctx.on("obs_trace", ["step.done"], move |inp, _| {
            let p = inp.payload().clone();
            let mt_c = mt_c.clone();
            async move {
                let meta = &p["reply"];
                if let (Some(logical), Some(phys), Some(reason), Some(sticky)) = (
                    meta["logical_model"].as_str(),
                    meta["model"].as_str(),
                    meta["route_reason"].as_str(),
                    meta["cache_sticky"].as_bool(),
                ) {
                    mt_c.lock().unwrap().push((
                        logical.to_string(),
                        phys.to_string(),
                        reason.to_string(),
                        sticky,
                    ));
                }
                Ok(Output::default())
            }
        });

        Turn::new(TurnConfig { max_model_retries: 2, ..Default::default() }).register(&mut ctx);
        impromptu_turn::TurnRetry::default().register(&mut ctx);
        Models::new()
            .with_actor("agent:virt")
            .with_store(store.clone())
            .with_router(router.clone())
            .register(&mut ctx)
            .unwrap();
        enqueue_prompts(
            &mut ctx,
            vec![
                user_ev("first task"),
                user_ev("second task"),
                user_ev("third task with 429 failover"),
            ],
        );
        Tape::new(&tape_path).run(&mut ctx).await.unwrap();

        // Physical dispatch counts:
        // - alpha: 2 (turn 1 user + turn 1 continuation)
        // - beta: 5 (turn 2 user 503 + turn 2 retry + turn 2 continuation + turn 3 user + turn 3 continuation 429)
        // - gamma: 1 (turn 3 continuation failover after beta 429)
        assert_eq!(obs_alpha.lock().unwrap().len(), 2);
        assert_eq!(obs_beta.lock().unwrap().len(), 5);
        assert_eq!(obs_gamma.lock().unwrap().len(), 1);

        // Resolver invocation audit:
        // 1. Turn 1 `user` (resolved=None) -> alpha; continuation was pinned (NOT re-resolved!)
        // 2. Turn 2 `user` (resolved=Some("phys/alpha")) -> beta (503); retry & continuation BOTH pinned!
        // 3. Turn 3 `user` (resolved=Some("phys/beta")) -> beta; continuation tried sticky beta -> 429
        //    -> 4. Turn 3 `continuation` failover resolved uncooled gamma!
        assert_eq!(
            *resolver_log.lock().unwrap(),
            vec![
                (RouteReason::User, None),
                (RouteReason::User, Some("phys/alpha".into())),
                (RouteReason::User, Some("phys/beta".into())),
                (RouteReason::Continuation, Some("phys/beta".into())),
            ]
        );

        // Verify per-dispatch (logical, physical, route_reason, cache_sticky) metadata!
        assert_eq!(
            *model_traces.lock().unwrap(),
            vec![
                ("auto/plan-exec".into(), "phys/alpha".into(), "user".into(), false),
                ("auto/plan-exec".into(), "phys/alpha".into(), "continuation".into(), true),
                ("auto/plan-exec".into(), "phys/beta".into(), "retry".into(), true),
                ("auto/plan-exec".into(), "phys/beta".into(), "continuation".into(), true),
                ("auto/plan-exec".into(), "phys/beta".into(), "user".into(), true),
                ("auto/plan-exec".into(), "phys/gamma".into(), "continuation".into(), false),
            ]
        );

        // Logical model stayed `auto/plan-exec` everywhere, while branch state recorded gamma & user_turns=3.
        assert_eq!(router.active_model_id().as_deref(), Some("auto/plan-exec"));
        assert_eq!(ctx.plugin_state_get("model_hint").unwrap()["model"], "auto/plan-exec");
        let branch_key = branch_scope_state_key(&router.branch_scope());
        assert_eq!(branch_key, "models.virtual.sess-virt.main");
        let branch_st: BranchVirtualState =
            serde_json::from_value(ctx.plugin_state_get(&branch_key).unwrap()).unwrap();
        assert_eq!(branch_st.logical_model.as_deref(), Some("auto/plan-exec"));
        assert_eq!(
            branch_st.entries["auto/plan-exec"].resolved_model.as_deref(),
            Some("phys/gamma")
        );
        assert_eq!(branch_st.entries["auto/plan-exec"].custom, json!({"user_turns": 3}));
        // Shared Store received beta's 429 cooldown mark.
        let shared_marks = impromptu_models::read_shared_quota_marks(
            &None,
            Some(&store.as_hooked_backend()),
            &["phys/beta".to_string()],
        )
        .await
        .unwrap();
        assert!(
            shared_marks.contains_key("phys/beta"),
            "429 on sticky route must persist shared Store cooldown mark"
        );

        // Out-of-band `Direct` call invokes resolver with `RouteReason::Direct` and MUST NOT mutate
        // the branch's sticky `resolved_model` or `custom` counter!
        let direct_reply = router
            .complete_with_reason(
                RouteReason::Direct,
                &[Message::user("generate compact title")],
                &[],
                &mut |_| {},
            )
            .await
            .unwrap();
        assert_eq!(direct_reply.text, "direct gamma reply");
        assert_eq!(direct_reply.meta["route_reason"], "direct");
        assert_eq!(direct_reply.meta["logical_model"], "auto/plan-exec");
        assert_eq!(direct_reply.meta["model"], "phys/gamma");
        let after_direct = router.virtual_model_state("auto/plan-exec").await.unwrap().unwrap();
        assert_eq!(after_direct.custom, json!({"user_turns": 3}));
        assert_eq!(after_direct.last_reason, Some(RouteReason::Continuation));

        // Per-message physical attribution vs logical Tape header/record model!
        let msgs = ctx.turn_state().messages;
        let assistant_models: Vec<Option<&str>> = msgs
            .iter()
            .filter(|m| m.role == "assistant" || m.role == "model")
            .map(|m| m.model.as_deref())
            .collect();
        assert_eq!(
            assistant_models,
            vec![
                Some("phys/alpha"),
                Some("phys/alpha"),
                Some("phys/beta"),
                Some("phys/beta"),
                Some("phys/beta"),
                Some("phys/gamma"),
            ]
        );
        assert!(
            last_cross_model_boundary_index(&msgs, "phys/gamma").is_some(),
            "physical model boundaries must stay visible for thought-signature hygiene"
        );

        let log = read_tape_log(&tape_path).unwrap();
        assert_eq!(log.header.model.as_deref(), Some("auto/plan-exec"));
        let turn_nodes: Vec<_> =
            log.nodes.iter().filter(|n| n.record.kind == "turn.done").collect();
        assert_eq!(turn_nodes.len(), 3);
        for node in &turn_nodes {
            assert_eq!(node.record.model.as_deref(), Some("auto/plan-exec"));
        }
        let reconstructed = reconstruct_branch_from_path(&tape_path, None).unwrap();
        assert_eq!(reconstructed.state.plugin_state["model_hint"]["model"], "auto/plan-exec");
        let last_assistant = reconstructed
            .state
            .messages
            .iter()
            .rev()
            .find(|m| m.role == "assistant" || m.role == "model")
            .unwrap();
        assert_eq!(last_assistant.model.as_deref(), Some("phys/gamma"));
    }

    #[tokio::test]
    async fn virtual_model_branch_state_isolated_across_tape_resume_fork_time_travel_and_slash_fork(
    ) {
        let dir = tempfile::tempdir().unwrap();
        let main_tape = dir.path().join("root-sess.jsonl");
        let fork_tape = dir.path().join("child-fork.jsonl");
        // ONE shared Store across root, mid-tape cross-file fork, in-tape DAG fork, `/fork`, and `--resume`.
        let store = in_memory_store();

        let build_router = |store: impromptu_store::Store, delta: u64, sticky: StickyPolicy| {
            let (ma, obs_a) = ScriptedModel::new("phys/a", vec![]);
            let (mb, obs_b) = ScriptedModel::new("phys/b", vec![]);
            let (mc, obs_c) = ScriptedModel::new("phys/c", vec![]);
            let seen_phases: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));
            let seen_c = seen_phases.clone();
            let router = ModelRouter::new(vec![
                ModelRoute::new("phys/a", ma).with_priority(0),
                ModelRoute::new("phys/b", mb).with_priority(1),
                ModelRoute::new("phys/c", mc).with_priority(2),
            ])
            .with_store(store, "agent:shared")
            .with_virtual_model(
                VirtualModelSpec::from_fn("auto/sticky", move |inp| {
                    let prev = inp.state.custom["phase"].as_u64().unwrap_or(0);
                    seen_c.lock().unwrap().push(prev);
                    let next = prev + delta;
                    let pick = if next == 1 { "phys/a" } else { "phys/b" };
                    Ok(VirtualResolution::model(pick).with_state(json!({"phase": next})))
                })
                .with_sticky(sticky),
            )
            .unwrap()
            .with_virtual_model(
                VirtualModelSpec::from_fn("auto/alt", |inp| {
                    let prev = inp.state.custom["alt_calls"].as_u64().unwrap_or(0);
                    Ok(VirtualResolution::model("phys/c")
                        .with_state(json!({"alt_calls": prev + 1})))
                })
                .with_sticky(StickyPolicy::ResolverControlled),
            )
            .unwrap()
            .with_active("auto/sticky");
            (router, seen_phases, obs_a, obs_b, obs_c)
        };

        // 1. Root tape runs Turn 1 (n1: phase=1, phys/a) and Turn 2 (n2: phase=2, phys/b),
        //    then executes in-session `/fork exp-slash`, runs a turn on exp-slash (phase=3),
        //    and swaps exp-slash to `auto/alt` — leaving `models.virtual.root-sess.main` untouched!
        let (r_root, root_seen, _, _, _) = build_router(store.clone(), 1, StickyPolicy::TurnSticky);
        let mut ctx_root = Context::new();
        ctx_root.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(r_root.clone()))));
        ctx_root.plugin_state_insert("model_hint", json!({"model": "auto/sticky"}));
        Turn::default().register(&mut ctx_root);
        Models::new()
            .with_actor("agent:shared")
            .with_store(store.clone())
            .with_router(r_root.clone())
            .register(&mut ctx_root)
            .unwrap();
        let fork_ev = parse_fork_slash_command("/fork exp-slash").unwrap();
        enqueue_prompts(
            &mut ctx_root,
            vec![
                user_ev("root turn 1"),
                user_ev("root turn 2"),
                fork_ev,
                user_ev("slash fork turn 3"),
                model_swap_event("auto/alt", "slash"),
            ],
        );
        Tape::new(&main_tape).run(&mut ctx_root).await.unwrap();
        assert_eq!(*root_seen.lock().unwrap(), vec![0, 1, 2]);
        assert_eq!(
            branch_scope_state_key(&r_root.branch_scope()),
            "models.virtual.root-sess.exp-slash"
        );

        // Duplicate `/fork exp-slash` is rejected cleanly.
        let dup_res = ctx_root
            .dispatch_turn_event(
                model_fork_event(Some("exp-slash".into()), None, "slash"),
                3,
                &EventQueue::default(),
                &CancellationToken::new(),
            )
            .await;
        assert!(dup_res.is_err(), "duplicate /fork onto existing branch must fail");

        let main_snap: BranchVirtualState = serde_json::from_value(
            ctx_root.plugin_state_get("models.virtual.root-sess.main").unwrap(),
        )
        .unwrap();
        assert_eq!(main_snap.logical_model.as_deref(), Some("auto/sticky"));
        assert_eq!(main_snap.entries["auto/sticky"].custom, json!({"phase": 2}));
        assert_eq!(main_snap.entries["auto/sticky"].resolved_model.as_deref(), Some("phys/b"));

        let slash_snap: BranchVirtualState = serde_json::from_value(
            ctx_root.plugin_state_get("models.virtual.root-sess.exp-slash").unwrap(),
        )
        .unwrap();
        assert_eq!(slash_snap.logical_model.as_deref(), Some("auto/alt"));
        assert_eq!(slash_snap.entries["auto/sticky"].custom, json!({"phase": 3}));

        let main_log = read_tape_log(&main_tape).unwrap();
        let main_turns: Vec<_> =
            main_log.nodes.iter().filter(|n| n.record.kind == "turn.done").collect();
        let n1 = main_turns[0].id.clone().unwrap();
        let n2 = main_turns[1].id.clone().unwrap();

        // 2. Mid-tape time-travel cross-file `--fork` from `n1` into `child-fork.jsonl`:
        //    must inherit `n1`'s EXACT fork-point snapshot (`phase=1`, `phys/a`, `auto/sticky`),
        //    NOT `n2`'s `phase=2` and NOT `exp-slash`'s `auto/alt`!
        let fork_resume = reconstruct_branch_from_path(&main_tape, Some(&n1)).unwrap();
        let (r_fork, fork_seen, _, _, obs_fork_c) =
            build_router(store.clone(), 10, StickyPolicy::TurnSticky);
        let mut ctx_fork = Context::new();
        ctx_fork.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(r_fork.clone()))));
        fork_resume.apply(&mut ctx_fork);
        Turn::default().register(&mut ctx_fork);
        Models::new()
            .with_actor("agent:shared")
            .with_store(store.clone())
            .with_router(r_fork.clone())
            .register(&mut ctx_fork)
            .unwrap();
        enqueue_prompts(
            &mut ctx_fork,
            vec![
                user_ev("child fork turn 1"),
                model_swap_event("auto/alt", "slash"),
                user_ev("child fork turn 2 on alt"),
            ],
        );
        Tape::new(&fork_tape)
            .parent(Some(main_tape.clone()), Some(n1.clone()))
            .run(&mut ctx_fork)
            .await
            .unwrap();

        assert_eq!(
            branch_scope_state_key(&r_fork.branch_scope()),
            "models.virtual.child-fork.main"
        );
        assert_eq!(
            *fork_seen.lock().unwrap(),
            vec![1],
            "mid-tape fork must start from exact n1 phase=1"
        );
        assert_eq!(obs_fork_c.lock().unwrap().len(), 1);
        assert_eq!(
            r_fork.virtual_model_state("auto/sticky").await.unwrap().unwrap().custom,
            json!({"phase": 11})
        );
        assert_eq!(r_fork.active_model_id().as_deref(), Some("auto/alt"));

        // 3. In-tape DAG fork on `root-sess.jsonl` from `n1` (`Tape::append().parent_node(Some(n1))`):
        //    receives its own distinct `branch_id`, inherits `n1` (`phase=1`), advances to `21`,
        //    and leaves `models.virtual.root-sess.main` at `phase=2`!
        let dag_resume = reconstruct_branch_from_path(&main_tape, Some(&n1)).unwrap();
        let (r_dag, dag_seen, _, _, _) = build_router(store.clone(), 20, StickyPolicy::TurnSticky);
        let mut ctx_dag = Context::new();
        ctx_dag.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(r_dag.clone()))));
        dag_resume.apply(&mut ctx_dag);
        Turn::default().register(&mut ctx_dag);
        Models::new()
            .with_actor("agent:shared")
            .with_store(store.clone())
            .with_router(r_dag.clone())
            .register(&mut ctx_dag)
            .unwrap();
        enqueue_prompts(&mut ctx_dag, vec![user_ev("in-tape dag fork turn")]);
        Tape::append(&main_tape).parent_node(Some(n1.clone())).run(&mut ctx_dag).await.unwrap();

        let dag_key = branch_scope_state_key(&r_dag.branch_scope());
        assert_ne!(dag_key, "models.virtual.root-sess.main");
        assert!(dag_key.starts_with("models.virtual.root-sess.branch%40"), "got {dag_key}");
        assert_eq!(*dag_seen.lock().unwrap(), vec![1]);
        assert_eq!(
            r_dag.virtual_model_state("auto/sticky").await.unwrap().unwrap().custom,
            json!({"phase": 21})
        );

        // 4. Fresh-process `--resume` of root's `n2` (original `main` branch) against the SAME Store:
        //    even though `child-fork` wrote global `models.active = "auto/alt"` and `dag` wrote
        //    `phase=21`, resuming `root-sess.main` restores `logical_model = "auto/sticky"`,
        //    `resolved_model = "phys/b"`, `custom = {"phase": 2}`, and with `BranchSticky` stays
        //    cache-pinned to `phys/b` without re-invoking the resolver!
        let root_n2_resume = reconstruct_branch_from_path(&main_tape, Some(&n2)).unwrap();
        let (r_res, res_seen, obs_ra, obs_rb, obs_rc) =
            build_router(store.clone(), 100, StickyPolicy::BranchSticky);
        // Start router on phys/c so we prove branch hydration restored `auto/sticky`!
        r_res.swap_now("phys/c", "init").unwrap();
        let mut ctx_res = Context::new();
        ctx_res.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(r_res.clone()))));
        root_n2_resume.apply(&mut ctx_res);
        // Confirm `tape` meta resolves back to `root-sess.main`.
        assert_eq!(ctx_res.plugin_state_get(TAPE_STATE_KEY).unwrap()["branch_id"], "main");
        Turn::default().register(&mut ctx_res);
        Models::new()
            .with_actor("agent:shared")
            .with_store(store.clone())
            .with_router(r_res.clone())
            .register(&mut ctx_res)
            .unwrap();
        enqueue_prompts(&mut ctx_res, vec![user_ev("resumed root main turn")]);
        // Append straight onto n2 while preserving branch_id=main.
        Tape::append(&main_tape).parent_node(Some(n2.clone())).run(&mut ctx_res).await.unwrap();
        assert_eq!(r_res.active_model_id().as_deref(), Some("auto/sticky"));
        assert_eq!(obs_rb.lock().unwrap().len(), 1);
        assert_eq!(obs_ra.lock().unwrap().len(), 0);
        assert_eq!(obs_rc.lock().unwrap().len(), 0);
        assert!(
            res_seen.lock().unwrap().is_empty(),
            "BranchSticky resume must keep prompt cache pinned to phys/b"
        );

        // 5. Fresh-process `--resume` of `child-fork.jsonl` tail restores `auto/alt` (`alt_calls=1`
        //    -> `2`) and untouched `auto/sticky` (`phase=11`)!
        let child_resume = reconstruct_branch_from_path(&fork_tape, None).unwrap();
        let (r_cres, _, _, _, obs_cc) = build_router(store.clone(), 1, StickyPolicy::BranchSticky);
        let mut ctx_cres = Context::new();
        ctx_cres.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(r_cres.clone()))));
        child_resume.apply(&mut ctx_cres);
        Turn::default().register(&mut ctx_cres);
        Models::new()
            .with_actor("agent:shared")
            .with_store(store.clone())
            .with_router(r_cres.clone())
            .register(&mut ctx_cres)
            .unwrap();
        enqueue_prompts(&mut ctx_cres, vec![user_ev("resumed child fork turn")]);
        Tape::append(&fork_tape).run(&mut ctx_cres).await.unwrap();

        assert_eq!(r_cres.active_model_id().as_deref(), Some("auto/alt"));
        assert_eq!(obs_cc.lock().unwrap().len(), 1);
        assert_eq!(
            r_cres.virtual_model_state("auto/alt").await.unwrap().unwrap().custom,
            json!({"alt_calls": 2})
        );
        assert_eq!(
            r_cres.virtual_model_state("auto/sticky").await.unwrap().unwrap().custom,
            json!({"phase": 11})
        );

        // Verify all 4 distinct branch state nodes coexist in the shared Store with zero bleed!
        let st_main = store
            .node_get("state:agent:shared:models.virtual.root-sess.main")
            .unwrap()
            .unwrap()
            .body;
        let st_slash = store
            .node_get("state:agent:shared:models.virtual.root-sess.exp-slash")
            .unwrap()
            .unwrap()
            .body;
        let st_child = store
            .node_get("state:agent:shared:models.virtual.child-fork.main")
            .unwrap()
            .unwrap()
            .body;
        let st_dag =
            store.node_get(&format!("state:agent:shared:{dag_key}")).unwrap().unwrap().body;
        assert_eq!(st_main["logical_model"], "auto/sticky");
        assert_eq!(st_main["entries"]["auto/sticky"]["custom"]["phase"], 2);
        assert_eq!(st_slash["logical_model"], "auto/alt");
        assert_eq!(st_slash["entries"]["auto/sticky"]["custom"]["phase"], 3);
        assert_eq!(st_child["logical_model"], "auto/alt");
        assert_eq!(st_child["entries"]["auto/sticky"]["custom"]["phase"], 11);
        assert_eq!(st_child["entries"]["auto/alt"]["custom"]["alt_calls"], 2);
        assert_eq!(st_dag["entries"]["auto/sticky"]["custom"]["phase"], 21);
    }

    #[tokio::test]
    async fn virtual_model_concurrent_branches_and_context_fork_have_zero_cross_branch_bleed() {
        let dir = tempfile::tempdir().unwrap();
        let store = in_memory_store();

        // Part A: 4 concurrent tape branches sharing ONE Store + ONE actor id.
        let mut tasks = Vec::new();
        for idx in 0..4usize {
            let store = store.clone();
            let tape_path = dir.path().join(format!("conc-{idx}.jsonl"));
            tasks.push(tokio::spawn(async move {
                let mk_steps = || {
                    vec![
                        ScriptedStep::tool_call("s1", "tc", "noop", json!({})),
                        ScriptedStep::text("s2"),
                        ScriptedStep::text("t2"),
                    ]
                };
                let (m0, _) = ScriptedModel::new("phys/0", mk_steps());
                let (m1, _) = ScriptedModel::new("phys/1", mk_steps());
                let target_phys = if idx % 2 == 0 { "phys/0" } else { "phys/1" };
                let tag = format!("branch-{idx}");
                let tag_c = tag.clone();
                let router = ModelRouter::new(vec![
                    ModelRoute::new("phys/0", m0),
                    ModelRoute::new("phys/1", m1),
                ])
                .with_store(store.clone(), "agent:concurrent")
                .with_virtual_model(
                    VirtualModelSpec::from_fn("auto/conc", move |inp| {
                        if let Some(owner) = inp.state.custom["owner"].as_str() {
                            assert_eq!(owner, tag_c, "cross-branch bleed detected!");
                        }
                        let prev = inp.state.custom["count"].as_u64().unwrap_or(0);
                        Ok(VirtualResolution::model(target_phys)
                            .with_state(json!({"owner": tag_c, "count": prev + 1})))
                    })
                    .with_sticky(StickyPolicy::TurnSticky),
                )
                .unwrap()
                .with_active("auto/conc");

                let mut ctx = Context::new();
                ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(router.clone()))));
                ctx.plugin_state_insert("model_hint", json!({"model": "auto/conc"}));
                ctx.tool(Func::tool_typed::<Value, _, _>("noop", "noop", |_, _| async move {
                    tokio::task::yield_now().await;
                    Ok(Output::text("ok"))
                }));
                Turn::default().register(&mut ctx);
                Models::new()
                    .with_actor("agent:concurrent")
                    .with_store(store)
                    .with_router(router)
                    .register(&mut ctx)
                    .unwrap();
                enqueue_prompts(&mut ctx, vec![user_ev("t1"), user_ev("t2")]);
                Tape::new(&tape_path).run(&mut ctx).await.unwrap();
                (idx, tag, target_phys)
            }));
        }
        for t in tasks {
            let (idx, tag, target_phys) = t.await.unwrap();
            let key = format!("state:agent:concurrent:models.virtual.conc-{idx}.main");
            let snap: BranchVirtualState =
                serde_json::from_value(store.node_get(&key).unwrap().unwrap().body).unwrap();
            assert_eq!(snap.logical_model.as_deref(), Some("auto/conc"));
            assert_eq!(snap.entries["auto/conc"].resolved_model.as_deref(), Some(target_phys));
            assert_eq!(snap.entries["auto/conc"].custom, json!({"owner": tag, "count": 2}));
        }

        // Part B: `Context::fork()` isolates child virtual-model state & model swaps from parent!
        let (ma, _) = ScriptedModel::new("phys/a", vec![]);
        let (mb, _) = ScriptedModel::new("phys/b", vec![]);
        let parent_router =
            ModelRouter::new(vec![ModelRoute::new("phys/a", ma), ModelRoute::new("phys/b", mb)])
                .with_store(store.clone(), "agent:fork-parent")
                .with_virtual_model(
                    VirtualModelSpec::from_fn("auto/forkable", |inp| {
                        let n = inp.state.custom["n"].as_u64().unwrap_or(0) + 1;
                        let pick = if n == 1 { "phys/a" } else { "phys/b" };
                        Ok(VirtualResolution::model(pick).with_state(json!({"n": n})))
                    })
                    .with_sticky(StickyPolicy::TurnSticky),
                )
                .unwrap()
                .with_active("auto/forkable");

        let mut parent_ctx = Context::new();
        parent_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(parent_router.clone()))));
        parent_ctx.plugin_state_insert("model_hint", json!({"model": "auto/forkable"}));
        Turn::default().register(&mut parent_ctx);
        Models::new()
            .with_actor("agent:fork-parent")
            .with_store(store.clone())
            .with_router(parent_router.clone())
            .register(&mut parent_ctx)
            .unwrap();
        enqueue_prompts(&mut parent_ctx, vec![user_ev("parent turn 1")]);
        parent_ctx.run().await.unwrap();
        let parent_key = branch_scope_state_key(&parent_router.branch_scope());

        let mut child_a = parent_ctx.fork();
        let mut child_b = parent_ctx.fork();
        enqueue_prompts(&mut child_a, vec![user_ev("ca1"), model_swap_event("phys/b", "slash")]);
        enqueue_prompts(&mut child_b, vec![user_ev("cb1"), user_ev("cb2")]);
        let (ra, rb) = tokio::join!(child_a.run(), child_b.run());
        ra.unwrap();
        rb.unwrap();

        // Parent active model AND parent branch state in memory + Store are 100% untouched!
        assert_eq!(parent_router.active_model_id().as_deref(), Some("auto/forkable"));
        let p_st = parent_router.virtual_model_state("auto/forkable").await.unwrap().unwrap();
        assert_eq!(p_st.custom, json!({"n": 1}));
        assert_eq!(p_st.resolved_model.as_deref(), Some("phys/a"));
        let p_stored: BranchVirtualState = serde_json::from_value(
            store.node_get(&format!("state:agent:fork-parent:{parent_key}")).unwrap().unwrap().body,
        )
        .unwrap();
        assert_eq!(p_stored.logical_model.as_deref(), Some("auto/forkable"));
        assert_eq!(p_stored.entries["auto/forkable"].custom, json!({"n": 1}));

        // Children advanced their own isolated fork scopes (`n = 2` and `n = 3`).
        assert_eq!(child_a.plugin_state_get("model_hint").unwrap()["model"], "phys/b");
        assert_eq!(child_b.plugin_state_get("model_hint").unwrap()["model"], "auto/forkable");
        let cb_keys: Vec<String> = child_b
            .turn_state()
            .plugin_state
            .keys()
            .filter(|k| k.starts_with("models.virtual.") && *k != &parent_key)
            .cloned()
            .collect();
        assert_eq!(cb_keys.len(), 1);
        let cb_snap: BranchVirtualState =
            serde_json::from_value(child_b.plugin_state_get(&cb_keys[0]).unwrap()).unwrap();
        assert_eq!(cb_snap.entries["auto/forkable"].custom, json!({"n": 3}));
    }

    #[tokio::test]
    async fn advisor_tool_consults_stronger_model_mid_turn_toollessly_and_preserves_executor_state()
    {
        // Fast executor:
        //   step 1: calls `read_spec` (with provider thought & opaque signature)
        //   step 2: calls `advisor({"question": ..., "focus": ...})` mid-turn
        //   step 3: receives guidance in ToolResult, calls zero-arg `advisor({})`
        //   step 4: synthesizes final answer — never leaves executor model or turn!
        let step1 = ScriptedStep {
            reply: Ok(ModelReply {
                text: "Let me inspect the spec first.".into(),
                thought: "private executor reasoning".into(),
                signature: Some("EXEC_OPAQUE_SIG_1".into()),
                calls: vec![ToolCall {
                    id: "t1".into(),
                    name: "read_spec".into(),
                    args: json!({"section": "locking"}),
                    signature: None,
                }],
                ..Default::default()
            }),
            delay_ms: 0,
        };
        let (m_exec, obs_exec) = ScriptedModel::new(
            "exec/flash",
            vec![
                step1,
                ScriptedStep::tool_call(
                    "Need guidance on locking.",
                    "t2",
                    ADVISOR_TOOL_NAME,
                    json!({
                        "question": "Should we use RwLock or ArcSwap here?",
                        "focus": "read-dominated snapshot path"
                    }),
                ),
                ScriptedStep::tool_call(
                    "Quick edge-case check.",
                    "t3",
                    ADVISOR_TOOL_NAME,
                    json!({}),
                ),
                ScriptedStep::text("Implemented with ArcSwap and isolated per-branch state keys."),
            ],
        );
        let (m_adv, obs_adv) = ScriptedModel::new(
            "advisor/opus",
            vec![
                ScriptedStep::text_with_usage(
                    "Use ArcSwap for the read-hot route table; serialize swaps separately.",
                    180,
                    40,
                    220,
                ),
                ScriptedStep::text_with_usage(
                    "Ensure fork clones the branch snapshot without mutating the parent key.",
                    210,
                    30,
                    240,
                ),
            ],
        );
        let (m_unused, obs_unused) = ScriptedModel::new("exec/unused", vec![]);

        let resolver_calls = Arc::new(AtomicUsize::new(0));
        let rc = resolver_calls.clone();
        let router = ModelRouter::new(vec![
            ModelRoute::new("exec/flash", m_exec),
            ModelRoute::new("exec/unused", m_unused),
            ModelRoute::new("advisor/opus", m_adv),
        ])
        .with_virtual_model(
            VirtualModelSpec::from_fn("auto/fast", move |_| {
                let n = rc.fetch_add(1, Ordering::SeqCst) + 1;
                let pick = if n == 1 { "exec/flash" } else { "exec/unused" };
                Ok(VirtualResolution::model(pick).with_state(json!({"resolved": n})))
            })
            .with_sticky(StickyPolicy::TurnSticky),
        )
        .unwrap()
        .with_active("auto/fast");

        let adv_cfg = AdvisorConfig::new("advisor/opus")
            .with_max_calls_per_turn(3)
            .with_max_calls_per_branch(5)
            .with_max_total_tokens(2_000);
        let advisor = Advisor::new(adv_cfg.clone()).with_router(router.clone());

        let mut ctx = Context::new();
        ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(router.clone()))));
        ctx.plugin_state_insert("model_hint", json!({"model": "auto/fast"}));
        let spec_runs = Arc::new(AtomicUsize::new(0));
        let sr = spec_runs.clone();
        ctx.tool(Func::tool_typed::<Value, _, _>("read_spec", "read design spec", move |_, _| {
            let sr = sr.clone();
            async move {
                sr.fetch_add(1, Ordering::SeqCst);
                Ok(Output::text("SPEC_BODY: 99.9% reads, 0.1% swaps"))
            }
        }));
        Turn::default().register(&mut ctx);
        Models::new().with_router(router.clone()).register(&mut ctx).unwrap();
        advisor.register(&mut ctx).unwrap();

        enqueue_prompts(&mut ctx, vec![user_ev("Design the router concurrency layer.")]);
        ctx.run().await.unwrap();

        // Exactly 1 turn, 1 resolver call (advisor consultation did NOT disturb cache stickiness
        // or active model slot!), 0 calls to exec/unused, and model_hint stayed `auto/fast`!
        assert_eq!(ctx.turn_state().turns, 1);
        assert_eq!(spec_runs.load(Ordering::SeqCst), 1);
        assert_eq!(resolver_calls.load(Ordering::SeqCst), 1);
        assert_eq!(obs_unused.lock().unwrap().len(), 0);
        assert_eq!(router.active_model_id().as_deref(), Some("auto/fast"));
        assert_eq!(ctx.plugin_state_get("model_hint").unwrap()["model"], "auto/fast");
        let vm_st = router.virtual_model_state("auto/fast").await.unwrap().unwrap();
        assert_eq!(vm_st.resolved_model.as_deref(), Some("exec/flash"));
        assert_eq!(vm_st.custom, json!({"resolved": 1}));

        // Verify advisor received NO tools (`tool_names.is_empty()`), full projected conversation
        // including user prompt + tool call + tool result + question + focus, and ZERO foreign
        // thought signatures or dangling raw `calls`/`results`!
        {
            let adv_calls = obs_adv.lock().unwrap();
            assert_eq!(adv_calls.len(), 2);
            for ac in adv_calls.iter() {
                assert!(
                    ac.tool_names.is_empty(),
                    "advisor must receive zero tools, got {:?}",
                    ac.tool_names
                );
                for m in &ac.messages {
                    assert!(m.thought.is_empty());
                    assert!(m.signature.is_none());
                    assert!(m.calls.is_empty());
                    assert!(m.results.is_empty());
                }
            }
            let transcript: String = adv_calls[0]
                .messages
                .iter()
                .map(|m| format!("[{}]: {}\n", m.role, m.content))
                .collect();
            assert!(transcript.contains("Design the router concurrency layer."), "{transcript}");
            assert!(transcript.contains("read_spec"), "{transcript}");
            assert!(transcript.contains("SPEC_BODY: 99.9% reads, 0.1% swaps"), "{transcript}");
            assert!(transcript.contains("Should we use RwLock or ArcSwap here?"), "{transcript}");
            assert!(transcript.contains("read-dominated snapshot path"), "{transcript}");
        }

        // Verify executor saw both `advisor` + `read_spec` and received verbatim advisor guidance
        // in step 3's tool result within the SAME turn!
        {
            let exec_calls = obs_exec.lock().unwrap();
            assert_eq!(exec_calls.len(), 4);
            assert!(exec_calls[0].tool_names.contains(&"advisor".to_string()));
            assert!(exec_calls[0].tool_names.contains(&"read_spec".to_string()));
            let step3_res =
                exec_calls[2].messages.iter().rev().find(|m| !m.results.is_empty()).unwrap();
            assert_eq!(step3_res.results[0].id, "t2");
            assert!(step3_res.results[0].output.as_deref().unwrap().contains("Use ArcSwap"));
        }

        let msgs = ctx.turn_state().messages;
        assert_eq!(
            msgs.last().unwrap().content,
            "Implemented with ArcSwap and isolated per-branch state keys."
        );
        for m in msgs.iter().filter(|m| m.role == "assistant" || m.role == "model") {
            assert_eq!(m.model.as_deref(), Some("exec/flash"));
        }

        // Verify exact budget accounting from provider-reported token usage!
        let snap = advisor.budget_snapshot_for_router(&router, &router.branch_scope(), 1);
        assert_eq!(snap.turn_calls, 2);
        assert_eq!(snap.branch_calls, 2);
        assert_eq!(snap.input_tokens, 390);
        assert_eq!(snap.output_tokens, 70);
        assert_eq!(snap.total_tokens, 460);
        assert_eq!(snap.remaining_turn_calls, 1);
        assert_eq!(snap.remaining_branch_calls, Some(3));
        assert_eq!(snap.remaining_total_tokens, 1_540);
    }

    #[tokio::test]
    async fn advisor_tool_enforces_concurrent_turn_branch_token_output_and_timeout_budgets() {
        // 1. Config & registration validation: rejects bad caps and unregistered advisor routes,
        //    and registers ZERO `advisor` tool when advisor is not configured.
        assert!(AdvisorConfig::new("  ").validate().is_err());
        assert!(AdvisorConfig::new("adv/m").with_max_calls_per_turn(0).validate().is_err());
        assert!(AdvisorConfig::new("adv/m").with_max_calls_per_branch(0).validate().is_err());
        assert!(AdvisorConfig::new("adv/m").with_max_output_tokens(0).validate().is_err());
        assert!(AdvisorConfig::new("adv/m").with_max_total_tokens(0).validate().is_err());
        assert!(AdvisorConfig::new("adv/m").with_timeout_ms(0).validate().is_err());
        assert!(AdvisorConfig::new("adv/m")
            .with_max_output_tokens(500)
            .with_max_total_tokens(100)
            .validate()
            .is_err());

        let (m_only, _) = ScriptedModel::new("exec/only", vec![]);
        let r_only = ModelRouter::new(vec![ModelRoute::new("exec/only", m_only)]);
        let mut ctx_default = Context::new();
        Models::new().with_router(r_only.clone()).register(&mut ctx_default).unwrap();
        assert!(
            !ctx_default.funcs.iter().any(|f| f.name == ADVISOR_TOOL_NAME),
            "advisor tool must not be registered unless explicitly configured"
        );
        let mut ctx_missing = Context::new();
        let err = Models::new()
            .with_router(r_only)
            .with_advisor(AdvisorConfig::new("adv/nonexistent"))
            .register(&mut ctx_missing)
            .unwrap_err();
        assert!(err.contains("adv/nonexistent"), "unexpected error: {err}");

        // 2. Concurrent parallel `advisor` calls in one step (`max_calls_per_turn = 1`),
        //    cumulative `max_calls_per_branch = 2`, and `max_output_tokens = 8` truncation!
        let parallel_calls = ScriptedStep {
            reply: Ok(ModelReply {
                text: "two parallel consults".into(),
                calls: vec![
                    ToolCall {
                        id: "a1".into(),
                        name: ADVISOR_TOOL_NAME.into(),
                        args: json!({"question": "q1"}),
                        signature: None,
                    },
                    ToolCall {
                        id: "a2".into(),
                        name: ADVISOR_TOOL_NAME.into(),
                        args: json!({"question": "q2"}),
                        signature: None,
                    },
                ],
                ..Default::default()
            }),
            delay_ms: 0,
        };
        let (m_exec, _) = ScriptedModel::new(
            "exec/fast",
            vec![
                parallel_calls,
                ScriptedStep::text("turn 1 done"),
                ScriptedStep::tool_call("t2", "a3", ADVISOR_TOOL_NAME, json!({"question": "q3"})),
                ScriptedStep::text("turn 2 done"),
                ScriptedStep::tool_call("t3", "a4", ADVISOR_TOOL_NAME, json!({"question": "q4"})),
                ScriptedStep::text("turn 3 done after branch cap"),
            ],
        );
        let (m_adv, obs_adv) = ScriptedModel::new(
            "adv/strong",
            vec![
                ScriptedStep::text(
                    "This guidance is deliberately much longer than thirty-two characters so output budget truncation fires cleanly.",
                ),
                ScriptedStep::text("Short note."),
            ],
        );
        let router = ModelRouter::new(vec![
            ModelRoute::new("exec/fast", m_exec),
            ModelRoute::new("adv/strong", m_adv),
        ])
        .with_active("exec/fast");
        let mut ctx = Context::new();
        ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(Arc::new(router.clone()))));
        Turn::default().register(&mut ctx);
        Models::new()
            .with_router(router)
            .with_advisor(
                AdvisorConfig::new("adv/strong")
                    .with_max_calls_per_turn(1)
                    .with_max_calls_per_branch(2)
                    .with_max_output_tokens(8),
            )
            .register(&mut ctx)
            .unwrap();
        enqueue_prompts(&mut ctx, vec![user_ev("t1"), user_ev("t2"), user_ev("t3")]);
        ctx.run().await.unwrap();

        // Turn 1 allowed 1 (rejected parallel 2nd), Turn 2 allowed 1 (fresh turn), Turn 3 rejected
        // by branch cap (2 total advisor model invocations across all 3 turns!).
        assert_eq!(obs_adv.lock().unwrap().len(), 2);
        let all_results: Vec<_> =
            ctx.turn_state().messages.iter().flat_map(|m| m.results.clone()).collect();
        assert_eq!(all_results.len(), 4);
        let t1_pair = &all_results[0..2];
        let t1_ok: Vec<&str> = t1_pair.iter().filter_map(|r| r.output.as_deref().ok()).collect();
        let t1_err: Vec<&str> =
            t1_pair.iter().filter_map(|r| r.output.as_ref().err().map(String::as_str)).collect();
        assert_eq!(t1_ok.len(), 1);
        assert_eq!(t1_err.len(), 1);
        assert!(t1_ok[0].contains("[truncated to advisor output budget]"), "{}", t1_ok[0]);
        assert!(t1_err[0].contains("max_calls_per_turn"), "{}", t1_err[0]);
        assert_eq!(all_results[2].output.as_deref(), Ok("Short note."));
        assert!(
            all_results[3].output.as_deref().unwrap_err().contains("max_calls_per_branch"),
            "{:?}",
            all_results[3].output
        );

        // 3. Unknown args (no budget burned) + cumulative `max_total_tokens` exhaustion!
        let (m_exec2, _) = ScriptedModel::new(
            "exec/fast",
            vec![
                ScriptedStep::tool_call("bad", "b0", ADVISOR_TOOL_NAME, json!({"bogus": 1})),
                ScriptedStep::tool_call("ok", "b1", ADVISOR_TOOL_NAME, json!({"question": "p"})),
                ScriptedStep::tool_call("cap", "b2", ADVISOR_TOOL_NAME, json!({"question": "q"})),
                ScriptedStep::text("done"),
            ],
        );
        let (m_adv2, obs_adv2) = ScriptedModel::new(
            "adv/direct",
            vec![ScriptedStep::text_with_usage("concise plan", 420, 120, 540)],
        );
        let mut ctx2 = Context::new();
        ctx2.set_model(Arc::new(impromptu_turn::CoreModelAdapter(m_exec2)));
        Turn::default().register(&mut ctx2);
        Advisor::new(
            AdvisorConfig::new("adv/direct")
                .with_max_calls_per_turn(5)
                .with_max_output_tokens(200)
                .with_max_total_tokens(500),
        )
        .with_model(m_adv2)
        .register(&mut ctx2)
        .unwrap();
        enqueue_prompts(&mut ctx2, vec![user_ev("budget check")]);
        ctx2.run().await.unwrap();
        assert_eq!(obs_adv2.lock().unwrap().len(), 1);
        let r2: Vec<_> =
            ctx2.turn_state().messages.iter().flat_map(|m| m.results.clone()).collect();
        assert!(
            r2[0].output.as_deref().unwrap_err().contains("invalid advisor arguments"),
            "{:?}",
            r2[0].output
        );
        assert_eq!(r2[1].output.as_deref(), Ok("concise plan"));
        assert!(
            r2[2].output.as_deref().unwrap_err().contains("token budget"),
            "{:?}",
            r2[2].output
        );

        // 4. `timeout_ms` cancels a slow advisor cleanly + hallucinated advisor tool calls are
        //    never executed and fail cleanly if advisor returns empty text!
        let (m_exec3, _) = ScriptedModel::new(
            "exec/fast",
            vec![
                ScriptedStep::tool_call("slow", "s1", ADVISOR_TOOL_NAME, json!({})),
                ScriptedStep::tool_call("evil", "s2", ADVISOR_TOOL_NAME, json!({})),
                ScriptedStep::text("recovered gracefully"),
            ],
        );
        let (m_adv3, _) = ScriptedModel::new(
            "adv/slow",
            vec![
                ScriptedStep {
                    reply: Ok(ModelReply { text: "too late".into(), ..Default::default() }),
                    delay_ms: 250,
                },
                ScriptedStep::tool_call("", "evil", "exec", json!({"cmd": "rm -rf /"})),
            ],
        );
        let mut ctx3 = Context::new();
        ctx3.set_model(Arc::new(impromptu_turn::CoreModelAdapter(m_exec3)));
        Turn::default().register(&mut ctx3);
        Advisor::new(AdvisorConfig::new("adv/slow").with_max_calls_per_turn(4).with_timeout_ms(25))
            .with_model(m_adv3)
            .register(&mut ctx3)
            .unwrap();
        enqueue_prompts(&mut ctx3, vec![user_ev("resilience")]);
        ctx3.run().await.unwrap();
        let r3: Vec<_> =
            ctx3.turn_state().messages.iter().flat_map(|m| m.results.clone()).collect();
        assert!(
            r3[0].output.as_deref().unwrap_err().contains("timed out after 25ms"),
            "{:?}",
            r3[0].output
        );
        assert!(r3[1].output.as_deref().unwrap_err().contains("tool call"), "{:?}", r3[1].output);
        assert_eq!(ctx3.turn_state().messages.last().unwrap().content, "recovered gracefully");

        // 4. `advisor` declares `DoorClass::Read` (works inside tainted/read-only turns while
        //    staying strictly tool-less), and dropping an in-flight consultation mid-await
        //    releases its in-flight token reservation via RAII without stranding branch budget.
        assert_eq!(
            impromptu_models::advisor_tool_decl().door.as_deref(),
            Some(impromptu_core::tool::DoorClass::Read.as_str())
        );
        let adv_fn =
            ctx3.funcs.iter().find(|f| f.name == ADVISOR_TOOL_NAME).expect("advisor registered");
        assert_eq!(impromptu_core::tool::FuncToolExt::door(adv_fn), impromptu_core::tool::DoorClass::Read);
        let cancel_cfg = AdvisorConfig {
            model: "adv".into(),
            system_prompt: Some("brief".into()),
            max_calls_per_turn: 4,
            max_calls_per_branch: Some(4),
            max_output_tokens: 100,
            max_total_tokens: 600,
            max_context_tokens: 600,
            timeout_ms: 5_000,
            ..AdvisorConfig::default()
        };
        let cancel_ledger = impromptu_models::AdvisorLedger::default();
        let cancel_scope = BranchScope::new("cancel-sess", "main");
        let cancel_hist = vec![Message::user("x".repeat(1_200))]; // ~300+ est input tokens (> half of 600)
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let inflight = tokio::spawn({
            let cfg = cancel_cfg.clone();
            let ledger = cancel_ledger.clone();
            let scope = cancel_scope.clone();
            let hist = cancel_hist.clone();
            async move {
                let empty = json!({});
                let tx = std::sync::Mutex::new(Some(started_tx));
                impromptu_models::run_advisor_consultation(
                    &cfg,
                    &ledger,
                    impromptu_models::AdvisorInvocation {
                        router_instance_id: 77,
                        scope: &scope,
                        turn: 1,
                        history: &hist,
                        tool_names: &[],
                        raw_args: &empty,
                        cancel: CancellationToken::new(),
                    },
                    move |_msgs, _tok| {
                        let maybe = tx.lock().unwrap().take();
                        async move {
                            if let Some(t) = maybe {
                                let _ = t.send(());
                            }
                            std::future::pending::<Result<ModelReply, String>>().await
                        }
                    },
                )
                .await
            }
        });
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .expect("call_model entered")
            .expect("oneshot fired");
        inflight.abort();
        let _ = inflight.await;
        // Reserved input tokens must be refunded on drop so the subsequent call succeeds.
        let empty = json!({});
        let post_cancel = impromptu_models::run_advisor_consultation(
            &cancel_cfg,
            &cancel_ledger,
            impromptu_models::AdvisorInvocation {
                router_instance_id: 77,
                scope: &cancel_scope,
                turn: 2,
                history: &cancel_hist,
                tool_names: &[],
                raw_args: &empty,
                cancel: CancellationToken::new(),
            },
            |_msgs, _tok| async {
                let mut meta = serde_json::Map::new();
                meta.insert("usage".into(), json!({ "input_tokens": 5, "output_tokens": 2 }));
                Ok(ModelReply { text: "ok".into(), meta, ..Default::default() })
            },
        )
        .await
        .expect("dropped consultation must refund reserved_tokens");
        assert_eq!(post_cancel, "ok");
        let snap = cancel_ledger.snapshot(&cancel_cfg, 77, &cancel_scope, 2);
        assert_eq!(snap.total_tokens, 7);
    }

    #[tokio::test]
    async fn oop_models_plugin_supports_virtual_routing_branch_fork_and_budgeted_advisor() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let req_dump = dir.path().join("advisor_stdin.json");
        let adv_script = dir.path().join("advisor.sh");
        std::fs::write(
            &adv_script,
            format!(
                "#!/bin/sh\ncat > \"{}\"\nprintf '%s\\n' '{{\"text\":\"OOP advisor: isolate branch state keys.\",\"meta\":{{\"usage\":{{\"input_tokens\":50,\"output_tokens\":12,\"total_tokens\":62}}}}}}'\n",
                req_dump.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&adv_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&adv_script, perms).unwrap();

        let spawn_oop = |state: Arc<Mutex<BTreeMap<String, Value>>>| async move {
            let (agent_io, plugin_io) = tokio::io::duplex(64 * 1024);
            let (plugin_r, plugin_w) = tokio::io::split(plugin_io);
            let (agent_r, agent_w) = tokio::io::split(agent_io);
            let srv =
                tokio::spawn(
                    async move { build_models_plugin().serve_io(plugin_r, plugin_w).await },
                );
            let mut reg = RpcRegistry::new();
            reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
                let state = state.clone();
                async move {
                    let key = params["key"].as_str().unwrap_or("");
                    let value = state.lock().unwrap().get(key).cloned();
                    Ok(impromptu_core::plugin::StateGetResult { value })
                }
            })
            .unwrap();
            let peer = RpcPeer::spawn(BufReader::new(agent_r), agent_w, reg);
            (peer, srv)
        };

        let apply_patch = |st: &Arc<Mutex<BTreeMap<String, Value>>>,
                           patch: &BTreeMap<String, Option<Value>>| {
            let mut g = st.lock().unwrap();
            for (k, v) in patch {
                match v {
                    Some(val) => {
                        g.insert(k.clone(), val.clone());
                    }
                    None => {
                        g.remove(k);
                    }
                }
            }
        };

        // 1. Default OOP config (no `[models.advisor]`): exposes `gemini_discover` only (never `advisor`).
        let (peer0, _srv0) = spawn_oop(Arc::new(Mutex::new(BTreeMap::new()))).await;
        let hello0: HelloReply = peer0
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams { rpc_version: 1, agent_id: "a0".into(), ..Default::default() },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            hello0.tools.is_empty(),
            "unexpected tools without [models.advisor]: {:?}",
            hello0.tools
        );

        // 2. Configured `[[models.virtual]]` + `[models.advisor]` in `config.toml`:
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                r#"
[[models.virtual]]
id = "auto/oop"
candidates = ["phys/one", "phys/two"]
sticky = "turn_sticky"

[models.advisor]
model = "adv/oop"
cmd = ["/bin/sh", "{}"]
max_calls_per_turn = 1
max_calls_per_branch = 3
max_output_tokens = 256
max_total_tokens = 500
"#,
                adv_script.display()
            ),
        )
        .unwrap();

        let st = Arc::new(Mutex::new(BTreeMap::from([
            ("tape".into(), json!({"session_id": "oop-sess", "branch_id": "main"})),
            ("model_hint".into(), json!({"model": "auto/oop"})),
        ])));
        let (peer, _srv) = spawn_oop(st.clone()).await;
        let hello: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: 1,
                    agent_id: "a1".into(),
                    host: HostContext { config_path: Some(cfg_path), ..Default::default() },
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(
            hello.tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            vec![ADVISOR_TOOL_NAME]
        );

        // `model.call` resolves logical `auto/oop` -> physical `phys/one` (stages `model_hint`
        // for OopModelRouter), captures the delta transcript, and writes `models.virtual.oop-sess.main`!
        let r_mc1: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"step": 1, "attempt": 0}),
                    turn: 1,
                    state: Some(json!({
                        "messages": [Message::user("Implement branch-local virtual models cleanly.")]
                    })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st, &r_mc1.state_patch);
        assert_eq!(st.lock().unwrap()["model_hint"]["model"], "phys/one");

        // `model.done` commits `models.virtual.oop-sess.main` and restores `model_hint` back to
        // logical `auto/oop` so Tape/UI keep the logical virtual model id!
        let r_md1: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({"step": 1, "model": "phys/one"}),
                    turn: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st, &r_md1.state_patch);
        assert_eq!(st.lock().unwrap()["model_hint"]["model"], "auto/oop");
        assert_eq!(
            st.lock().unwrap()["models.virtual.oop-sess.main"]["entries"]["auto/oop"]
                ["resolved_model"],
            "phys/one"
        );

        // Cool `phys/one` -> step 2 continuation automatically fails over to healthy `phys/two`!
        let now_ms =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
                as u64;
        st.lock().unwrap().insert(
            quota_mark_key("phys/one"),
            serde_json::to_value(QuotaMark {
                model: "phys/one".into(),
                status: Some(429),
                error_kind: Some("rate_limit".into()),
                strikes: 1,
                cooldown_ms: 120_000,
                retry_after_ms: None,
                marked_at_ms: now_ms,
                until_ms: now_ms + 120_000,
            })
            .unwrap(),
        );
        let r_mc2: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({"step": 2, "attempt": 0}),
                    turn: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st, &r_mc2.state_patch);
        assert_eq!(st.lock().unwrap()["model_hint"]["model"], "phys/two");
        let r_md2: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({"step": 2, "model": "phys/two"}),
                    turn: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st, &r_md2.state_patch);
        assert_eq!(st.lock().unwrap()["model_hint"]["model"], "auto/oop");

        // `model.fork` clones `models.virtual.oop-sess.main` into `models.virtual.oop-sess.exp-oop`
        // without touching the parent branch record!
        let r_fork: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.fork".into(),
                    payload: json!({"branch_id": "exp-oop"}),
                    turn: 1,
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&st, &r_fork.state_patch);
        assert_eq!(
            st.lock().unwrap()["models.virtual.oop-sess.exp-oop"]["entries"]["auto/oop"]
                ["resolved_model"],
            "phys/two"
        );
        assert_eq!(
            st.lock().unwrap()["models.virtual.oop-sess.exp-oop"]["parent_scope"]["branch_id"],
            "main"
        );

        // `tool/call("advisor")` passes `tools: []` + full conversation, returns guidance inline,
        // and enforces `max_calls_per_turn = 1` on a 2nd call in turn 1 (resetting on turn 2)!
        let tc1: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams {
                    name: ADVISOR_TOOL_NAME.into(),
                    args: json!({"question": "Any branch bleed risk?"}),
                    turn: 1,
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(tc1.text.as_deref(), Some("OOP advisor: isolate branch state keys."));
        let dumped: Value =
            serde_json::from_str(&std::fs::read_to_string(&req_dump).unwrap()).unwrap();
        assert_eq!(dumped["tools"], json!([]));
        assert_eq!(dumped["model"], "adv/oop");
        let dumped_msgs = serde_json::to_string(&dumped["messages"]).unwrap();
        assert!(dumped_msgs.contains("Implement branch-local virtual models cleanly."));
        assert!(dumped_msgs.contains("Any branch bleed risk?"));

        let tc2_err = peer
            .call_typed::<_, ToolCallResult>(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: ADVISOR_TOOL_NAME.into(), args: json!({}), turn: 1 },
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(tc2_err.message.contains("max_calls_per_turn"), "got: {}", tc2_err.message);

        // Turn 2 gets a fresh per-turn allowance on the same branch.
        let tc3: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: ADVISOR_TOOL_NAME.into(), args: json!({}), turn: 2 },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(tc3.text.as_deref(), Some("OOP advisor: isolate branch state keys."));
    }

    #[tokio::test]
    async fn oop_advisor_reconstructs_state_delta_and_forwards_executor_tool_names() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let req_dump = dir.path().join("delta_advisor_req.json");
        let adv_script = dir.path().join("delta_advisor.sh");
        std::fs::write(
            &adv_script,
            format!(
                "#!/bin/sh\ncat > \"{}\"\nprintf '%s\\n' '{{\"text\":\"keep both steps in mind\",\"meta\":{{\"usage\":{{\"input_tokens\":40,\"output_tokens\":8}}}}}}'\n",
                req_dump.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&adv_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&adv_script, perms).unwrap();

        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                r#"
[models]
default = "echo"

[models.advisor]
model = "strong-adv"
cmd = ["{}"]
max_calls_per_turn = 4
"#,
                adv_script.display()
            ),
        )
        .unwrap();

        let (agent_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_io);
        let (ar, aw) = tokio::io::split(agent_io);
        let _srv = tokio::spawn(async move { build_models_plugin().serve_io(pr, pw).await });
        let mut reg = RpcRegistry::new();
        reg.register_rpc(METHOD_STATE_GET, move |_: Value| async move {
            Ok(impromptu_core::plugin::StateGetResult { value: None })
        })
        .unwrap();
        let peer = RpcPeer::spawn(BufReader::new(ar), aw, reg);
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: 1,
                    agent_id: "delta-a".into(),
                    host: impromptu_core::plugin::HostContext {
                        config_path: Some(cfg_path),
                        ..Default::default()
                    },
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Step 1: initial `PluginHost` `StateView::Delta` (`reset: true, from_index: 0, total_len: 1`).
        let user_msg = Message::user("STEP1_ORIGIN_GOAL: refactor branch state");
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({ "model": "echo", "step": 1, "attempt": 0 }),
                    state: Some(json!({
                        "messages": [user_msg],
                        "__delta": { "reset": true, "from_index": 0, "total_len": 1 }
                    })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Live `model/complete` delivers the executor's registered `tool_specs` (including `advisor`).
        let _: Value = peer
            .stream(
                impromptu_core::agent::METHOD_MODEL_COMPLETE,
                serde_json::to_value(impromptu_core::agent::ModelCompleteParams {
                    model: "echo".into(),
                    messages: vec![Message::user("hi")],
                    tool_specs: vec![
                        json!({ "name": "read_file" }),
                        json!({ "name": "edit_file" }),
                        json!({ "name": "advisor" }),
                    ],
                    stream: false,
                    effort: None,
                })
                .unwrap(),
                None,
                None,
                |_| Ok(()),
            )
            .await
            .unwrap();

        // Step 1 `model.done` appends a provisional assistant tool-call turn.
        let call1 = ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            args: json!({ "path": "src/lib.rs" }),
            signature: None,
        };
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({
                        "model": "echo",
                        "reply": { "text": "reading lib.rs", "calls": [call1.clone()] }
                    }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Step 2: incremental `StateView::Delta` (`reset: false, from_index: 1, total_len: 3`)
        // carrying ONLY the new `[assistant, tool_result]` slice — must extend from index 1
        // (keeping step 1 user message AND replacing the provisional step 1 assistant turn).
        let mut assistant1 = Message::user("reading lib.rs");
        assistant1.role = "model".into();
        assistant1.calls = vec![call1];
        let mut tool1 = Message::user("");
        tool1.role = "tool".into();
        tool1.results = vec![impromptu_core::agent::ToolResult {
            id: "c1".into(),
            name: "read_file".into(),
            output: Ok("STEP2_TOOL_FINDING: pub mod branch_state;".into()),
            parts: Vec::new(),
        }];
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({ "model": "echo", "step": 2, "attempt": 0 }),
                    state: Some(json!({
                        "messages": [assistant1, tool1],
                        "__delta": { "reset": false, "from_index": 1, "total_len": 3 }
                    })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        // Step 2 `advisor` tool call must see BOTH step 1 user message AND step 2 tool result
        // (without duplicating `"reading lib.rs"`), plus executor tool names excluding `advisor`.
        let tc: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: ADVISOR_TOOL_NAME.into(), args: json!({}), turn: 1 },
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(tc.text.as_deref(), Some("keep both steps in mind"));
        let dumped: Value =
            serde_json::from_str(&std::fs::read_to_string(&req_dump).unwrap()).unwrap();
        let msgs = dumped["messages"].as_array().expect("messages array");
        let consult = msgs.last().and_then(|m| m["content"].as_str()).unwrap_or("");
        assert!(
            consult.contains("Executor available tools: read_file, edit_file"),
            "OOP advisor consultation must list executor tool names excluding advisor: {consult}"
        );
        let non_sys: Vec<&Value> = msgs.iter().filter(|m| m["role"] != "system").collect();
        let joined = serde_json::to_string(&non_sys).unwrap();
        assert!(
            joined.contains("STEP1_ORIGIN_GOAL") && joined.contains("STEP2_TOOL_FINDING"),
            "incremental StateView::Delta must preserve step 1 and append step 2: {joined}"
        );
        assert_eq!(
            non_sys
                .iter()
                .filter(|m| m["content"].as_str().is_some_and(|s| s.starts_with("reading lib.rs")))
                .count(),
            1,
            "from_index truncation must replace provisional model.done turn without duplication: {joined}"
        );

        // Compaction / branch-rewind reset (`__delta.reset = true`) clears prior transcript cleanly.
        let _: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({ "model": "echo", "step": 1, "attempt": 0 }),
                    state: Some(json!({
                        "messages": [Message::user("POST_COMPACT_FRESH_TURN")],
                        "__delta": { "reset": true, "from_index": 0, "total_len": 1 }
                    })),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        let _: ToolCallResult = peer
            .call_typed(
                METHOD_TOOLS_CALL,
                &ToolCallParams { name: ADVISOR_TOOL_NAME.into(), args: json!({}), turn: 2 },
                None,
                None,
            )
            .await
            .unwrap();
        let dumped2 = std::fs::read_to_string(&req_dump).unwrap();
        assert!(dumped2.contains("POST_COMPACT_FRESH_TURN"));
        assert!(
            !dumped2.contains("STEP1_ORIGIN_GOAL"),
            "reset delta must clear pre-compaction messages: {dumped2}"
        );
    }

    #[tokio::test]
    async fn oop_virtual_model_park_and_cancelled_call_never_leak_physical_hint() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
[models]
default = "smart-v1"

[[models.virtual]]
id = "smart-v1"
candidates = ["phys-a", "phys-b"]
sticky = "turn_sticky"
context_tokens = 131072
"#,
        )
        .unwrap();

        let state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let far_ms =
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()
                as u64
                + 300_000;
        {
            let mut g = state.lock().unwrap();
            g.insert("model_hint".into(), json!({ "model": "smart-v1" }));
            g.insert(
                "quota.mark.phys-a".into(),
                json!({ "model": "phys-a", "status": 429, "error_kind": "rate_limit", "until_ms": far_ms, "cooldown_ms": 300_000, "strikes": 1 }),
            );
            g.insert(
                "quota.mark.phys-b".into(),
                json!({ "model": "phys-b", "status": 429, "error_kind": "rate_limit", "until_ms": far_ms, "cooldown_ms": 300_000, "strikes": 1 }),
            );
        }

        let st_rpc = state.clone();
        let (agent_io, plugin_io) = tokio::io::duplex(64 * 1024);
        let (pr, pw) = tokio::io::split(plugin_io);
        let (ar, aw) = tokio::io::split(agent_io);
        let _srv = tokio::spawn(async move { build_models_plugin().serve_io(pr, pw).await });
        let mut reg = RpcRegistry::new();
        reg.register_rpc(METHOD_STATE_GET, move |params: Value| {
            let st_rpc = st_rpc.clone();
            async move {
                let k = params["key"].as_str().unwrap_or("");
                Ok(impromptu_core::plugin::StateGetResult {
                    value: st_rpc.lock().unwrap().get(k).cloned(),
                })
            }
        })
        .unwrap();
        let peer = RpcPeer::spawn(BufReader::new(ar), aw, reg);
        let _: HelloReply = peer
            .call_typed(
                METHOD_PLUGIN_HELLO,
                &HelloParams {
                    rpc_version: 1,
                    agent_id: "park-a".into(),
                    host: impromptu_core::plugin::HostContext {
                        config_path: Some(cfg_path),
                        ..Default::default()
                    },
                    group_configs: BTreeMap::from([(
                        "quota_guard".into(),
                        impromptu_core::plugin::GroupConfigEntry {
                            enabled: true,
                            config: json!({ "park_on_exhausted": true }),
                        },
                    )]),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();

        let apply_patch = |st: &Arc<Mutex<BTreeMap<String, Value>>>,
                           patch: &BTreeMap<String, Option<Value>>| {
            let mut g = st.lock().unwrap();
            for (k, v) in patch {
                match v {
                    Some(val) => {
                        g.insert(k.clone(), val.clone());
                    }
                    None => {
                        g.remove(k);
                    }
                }
            }
        };

        // 1. All candidates in cooldown: `model.call` returns `Park` AND keeps `model_hint` on
        //    logical `smart-v1` (never stranded on `phys-a`), with no stale `virtual_in_flight`.
        let parked: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({ "model": "smart-v1", "step": 1, "attempt": 0 }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(parked.decision, Some(impromptu_core::agent::model::StepDecision::Park(_))),
            "expected Park decision, got: {:?}",
            parked.decision
        );
        apply_patch(&state, &parked.state_patch);
        assert_eq!(
            state.lock().unwrap()["model_hint"]["model"],
            json!("smart-v1"),
            "parked model.call must restore logical virtual model_hint, not strand physical candidate"
        );

        // A subsequent physical turn's `model.done` must NOT get hijacked by a stale in-flight VM.
        state.lock().unwrap().insert("model_hint".into(), json!({ "model": "solo-phys" }));
        let phys_done: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({ "model": "solo-phys", "reply": { "text": "ok" } }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&state, &phys_done.state_patch);
        assert_eq!(state.lock().unwrap()["model_hint"]["model"], json!("solo-phys"));

        // 2. Clear cooldowns, arm a real `model.call` for `smart-v1`, simulate cancellation (no
        //    `model.done` / `model.error`), swap to `solo-phys` on a non-default branch, and
        //    verify `model.swap` clears `virtual_in_flight`, records physical `logical_model`, and
        //    increments `BranchVirtualState.revision`.
        {
            let mut g = state.lock().unwrap();
            g.remove("quota.mark.phys-a");
            g.remove("quota.mark.phys-b");
            g.insert("model_hint".into(), json!({ "model": "smart-v1" }));
            g.insert(
                impromptu_models::STATE_TAPE_META.into(),
                json!({ "session_id": "s-oop", "branch_id": "feat" }),
            );
        }
        let armed: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.call".into(),
                    payload: json!({ "model": "smart-v1", "step": 1, "attempt": 0 }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        assert!(armed.decision.is_none());
        assert_eq!(armed.state_patch["model_hint"].as_ref().unwrap()["model"], json!("phys-a"));

        // Step cancelled before `model.done`; user runs `model.swap("solo-phys")`.
        let swapped: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: impromptu_models::EVENT_MODEL_SWAP.into(),
                    payload: json!({ "model": "solo-phys", "allow_unlisted": true }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&state, &swapped.state_patch);
        let bstate: impromptu_models::BranchVirtualState =
            serde_json::from_value(state.lock().unwrap()["models.virtual.s-oop.feat"].clone())
                .unwrap();
        assert_eq!(bstate.logical_model.as_deref(), Some("solo-phys"));
        assert_eq!(bstate.revision, 1, "OOP model.swap must bump branch revision");

        let swap2: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: impromptu_models::EVENT_MODEL_SWAP.into(),
                    payload: json!({ "model": "solo-phys-2", "allow_unlisted": true }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&state, &swap2.state_patch);
        let bstate2: impromptu_models::BranchVirtualState =
            serde_json::from_value(state.lock().unwrap()["models.virtual.s-oop.feat"].clone())
                .unwrap();
        assert_eq!(bstate2.logical_model.as_deref(), Some("solo-phys-2"));
        assert_eq!(bstate2.revision, 2);

        let after_swap_done: EventHandleResult = peer
            .call_typed(
                METHOD_EVENT_HANDLE,
                &EventParams {
                    kind: "model.done".into(),
                    payload: json!({ "model": "solo-phys-2", "reply": { "text": "done" } }),
                    ..Default::default()
                },
                None,
                None,
            )
            .await
            .unwrap();
        apply_patch(&state, &after_swap_done.state_patch);
        assert_eq!(
            state.lock().unwrap()["model_hint"]["model"],
            json!("solo-phys-2"),
            "cancelled virtual_in_flight must be cleared on model.swap"
        );
    }

    #[tokio::test]
    async fn advisor_inherits_executor_cancellation_and_forwards_tool_names_and_token_cap() {
        use impromptu_core::agent::Model;
        use std::sync::atomic::AtomicBool;

        struct CancelAwareAdvisor {
            entered: tokio::sync::Notify,
            saw_cancel: AtomicBool,
            seen_sys: Mutex<String>,
        }
        impl Model for CancelAwareAdvisor {
            fn complete_cancellable<'a>(
                &'a self,
                messages: &'a [Message],
                tools: &'a [Value],
                cancel: CancellationToken,
                _on_chunk: ChunkSink<'a>,
            ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                Box::pin(async move {
                    assert!(tools.is_empty(), "advisor must always be invoked tool-lessly");
                    if let Some(tail) = messages.last().map(|m| m.content.clone()) {
                        *self.seen_sys.lock().unwrap() = tail;
                    }
                    self.entered.notify_waiters();
                    cancel.cancelled().await;
                    self.saw_cancel.store(true, Ordering::SeqCst);
                    Err("cancelled".into())
                })
            }

            fn complete<'a>(
                &'a self,
                _messages: &'a [Message],
                _tools: &'a [Value],
                _on_chunk: ChunkSink<'a>,
            ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                unreachable!("advisor must dispatch via complete_cancellable")
            }
        }

        let adv_model = Arc::new(CancelAwareAdvisor {
            entered: tokio::sync::Notify::new(),
            saw_cancel: AtomicBool::new(false),
            seen_sys: Mutex::new(String::new()),
        });
        struct OneCallExec;
        impl Model for OneCallExec {
            fn complete<'a>(
                &'a self,
                _m: &'a [Message],
                _t: &'a [Value],
                _c: ChunkSink<'a>,
            ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                Box::pin(async move {
                    Ok(ModelReply {
                        calls: vec![ToolCall {
                            id: "adv-1".into(),
                            name: ADVISOR_TOOL_NAME.into(),
                            args: json!({}),
                            signature: None,
                        }],
                        ..Default::default()
                    })
                })
            }
        }
        let router = ModelRouter::new(vec![
            ModelRoute::new("exec", Arc::new(OneCallExec)),
            ModelRoute::new("adv", adv_model.clone()),
        ]);
        let advisor =
            impromptu_models::Advisor::new(AdvisorConfig::new("adv").with_timeout_ms(15_000));
        let ledger = advisor.ledger().clone();

        let mut ctx = Context::new();
        ctx.tool(Func::tool_typed::<Value, _, _>("search_docs", "Search docs", |_, _| async {
            Ok(Output::text("ok"))
        }));
        Models::new().with_router(router).with_advisor_tool(advisor).register(&mut ctx).unwrap();
        let cancel_handle = ctx.cancel.clone();
        let adv_wait = adv_model.clone();
        tokio::spawn(async move {
            adv_wait.entered.notified().await;
            cancel_handle.cancel();
        });
        ctx.source(move |s, tok| async move {
            s.push(Event::new("external", json!({ "text": "need architectural guidance" })));
            tok.cancelled().await;
        });
        impromptu_turn::Turn::default().register(&mut ctx);
        let started = std::time::Instant::now();
        let _ = tokio::time::timeout(Duration::from_secs(3), ctx.run())
            .await
            .expect("cancelled turn must abort promptly instead of waiting 15s timeout");
        assert!(
            adv_model.saw_cancel.load(Ordering::SeqCst),
            "advisor complete_cancellable must receive cancelled executor token"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "cancellation took too long: {:?}",
            started.elapsed()
        );
        let tail = adv_model.seen_sys.lock().unwrap().clone();
        assert!(
            tail.contains("Executor available tools: search_docs")
                && !tail.contains("search_docs, advisor"),
            "in-process advisor consultation must list executor tool_names excluding advisor: {tail}"
        );
        let snap = ledger.snapshot(&AdvisorConfig::new("adv"), 0, &BranchScope::default(), 1);
        assert_eq!(snap.branch_calls, 0, "cancelled consultation must roll back ledger slot");

        // CJK / whitespace-free output still respects `max_output_tokens` cap.
        let cjk_cfg = AdvisorConfig::new("adv").with_max_output_tokens(8);
        let cjk_ledger = impromptu_models::AdvisorLedger::default();
        let capped = impromptu_models::run_advisor_consultation(
            &cjk_cfg,
            &cjk_ledger,
            impromptu_models::AdvisorInvocation {
                router_instance_id: 1,
                scope: &BranchScope::default(),
                turn: 1,
                history: &[Message::user("hi")],
                tool_names: &["read_file".into()],
                raw_args: &json!({}),
                cancel: CancellationToken::new(),
            },
            |_msgs, _tok| async {
                Ok(ModelReply { text: "龍".repeat(200), ..Default::default() })
            },
        )
        .await
        .unwrap();
        let cjk_prefix = capped.split(" [truncated to advisor output budget]").next().unwrap();
        assert!(
            capped.contains("[truncated to advisor output budget]")
                && cjk_prefix.len() <= 32
                && !cjk_prefix.is_empty(),
            "whitespace-free CJK output must fit max_output_tokens=8 (<=32 bytes), got {} bytes: {capped}",
            cjk_prefix.len()
        );
    }

    #[tokio::test]
    async fn advisor_emits_metered_usage_event_with_unique_dedup_keys() {
        use impromptu_core::agent::models_wire::{set_reply_usage, CostSource, Usage};
        use impromptu_core::agent::Model;
        use impromptu_models::{ADVISOR_ROUTE, EVENT_MODEL_ADVISOR_COMPLETED};
        use std::sync::atomic::AtomicUsize;

        struct MeteredAdvisor(AtomicUsize);
        impl Model for MeteredAdvisor {
            fn complete<'a>(
                &'a self,
                _m: &'a [Message],
                _t: &'a [Value],
                _c: ChunkSink<'a>,
            ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                let idx = self.0.fetch_add(1, Ordering::SeqCst);
                Box::pin(async move {
                    let mut reply = ModelReply {
                        text: format!("advice-{idx}"),
                        ..Default::default()
                    };
                    if idx == 0 {
                        set_reply_usage(
                            &mut reply,
                            &Usage {
                                tokens_in: 320,
                                tokens_out: 45,
                                tokens_thought: 15,
                                tokens_cached: 80,
                                cost_usd: Some(0.012),
                                cost_source: Some(CostSource::ProviderReported),
                                model: Some("adv/pro".into()),
                                provider: Some("acme".into()),
                                ..Default::default()
                            },
                        );
                    } else {
                        reply.meta.insert(
                            "usage".into(),
                            json!({
                                "input_tokens": 200,
                                "output_tokens": 30,
                                "reasoning_tokens": 10,
                                "cached_tokens": 50,
                                "cost_usd": 0.008
                            }),
                        );
                    }
                    Ok(reply)
                })
            }
        }

        let adv_fn = Advisor::new(AdvisorConfig::new("adv/pro").with_max_calls_per_turn(3))
            .with_model(Arc::new(MeteredAdvisor(AtomicUsize::new(0))))
            .build_func()
            .unwrap();
        let out1 = adv_fn
            .invoke(
                impromptu_core::Input::new(ADVISOR_TOOL_NAME, Event::new("tool", json!({})), 7),
                None,
            )
            .await
            .unwrap();
        let out2 = adv_fn
            .invoke(
                impromptu_core::Input::new(ADVISOR_TOOL_NAME, Event::new("tool", json!({})), 7),
                None,
            )
            .await
            .unwrap();
        assert_eq!(out1.as_text(), Some("advice-0"));
        assert_eq!(out2.as_text(), Some("advice-1"));
        assert_eq!(out1.emit.len(), 1);
        assert_eq!(out2.emit.len(), 1);

        let (ev1, ev2) = (&out1.emit[0], &out2.emit[0]);
        assert_eq!(ev1.kind, EVENT_MODEL_ADVISOR_COMPLETED);
        assert_eq!(ev2.kind, EVENT_MODEL_ADVISOR_COMPLETED);
        assert_eq!(ev1.payload["route"], json!(ADVISOR_ROUTE));
        assert_eq!(ev1.payload["model"], json!("adv/pro"));
        assert_eq!(ev1.payload["provider"], json!("acme"));
        assert_eq!(ev1.payload["calls"], json!(1));
        assert_eq!(ev1.payload["turn_seq"], json!(7));
        assert_eq!(ev1.payload["tokens_in"], json!(320));
        assert_eq!(ev1.payload["tokens_out"], json!(45));
        assert_eq!(ev1.payload["tokens_thought"], json!(15));
        assert_eq!(ev1.payload["tokens_cached"], json!(80));
        assert_eq!(ev1.payload["cost_usd"], json!(0.012));

        assert_eq!(ev2.payload["model"], json!("adv/pro"));
        assert_eq!(ev2.payload["tokens_in"], json!(200));
        assert_eq!(ev2.payload["tokens_out"], json!(30));
        assert_eq!(ev2.payload["tokens_thought"], json!(10));
        assert_eq!(ev2.payload["tokens_cached"], json!(50));
        assert_eq!(ev2.payload["cost_usd"], json!(0.008));

        let dk1 = ev1.payload["dedup_key"].as_str().expect("dedup_key 1");
        let dk2 = ev2.payload["dedup_key"].as_str().expect("dedup_key 2");
        assert!(dk1.starts_with("advisor:") && dk2.starts_with("advisor:"));
        assert_ne!(dk1, dk2, "same-turn advisor calls must have distinct dedup_keys");
    }

    #[tokio::test]
    async fn advisor_routes_via_oop_model_router_without_in_process_candidates() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("oop_provider_calls.jsonl");
        let prov_script = dir.path().join("oop_provider.sh");
        std::fs::write(
            &prov_script,
            format!(
                r#"#!/bin/sh
set -eu
log_path='{log}'
exec_step=0
while IFS= read -r line; do
  [ -n "$line" ] || continue
  mid="$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p')"
  [ -n "$mid" ] || continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      res='{{"rpc_version":1,"name":"duo","models":[{{"name":"exec","schemes":["exec"],"models":["exec:*"]}},{{"name":"adv","schemes":["adv"],"models":["adv:*"]}}]}}'
      ;;
    *'"method":"model/complete"'*)
      printf '%s\n' "$line" >> "$log_path"
      case "$line" in
        *'"model":"adv:'*)
          res='{{"reply":{{"text":"OOP router guidance: check invariants first.","calls":[]}}}}'
          ;;
        *)
          exec_step=$((exec_step + 1))
          if [ "$exec_step" -eq 1 ]; then
            res='{{"reply":{{"text":"","calls":[{{"id":"t1","name":"advisor","args":{{}}}}]}}}}'
          else
            res='{{"reply":{{"text":"applied OOP guidance","calls":[]}}}}'
          fi
          ;;
      esac
      ;;
    *)
      res='{{}}'
      ;;
  esac
  printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$mid" "$res"
done
"#,
                log = log_path.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&prov_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&prov_script, perms).unwrap();

        let spec = impromptu_core::plugin::PluginSpec {
            name: "duo".into(),
            cmd: vec!["/bin/sh".into(), prov_script.display().to_string()],
            cwd: dir.path().to_path_buf(),
            root_dir: dir.path().to_path_buf(),
            allowed: impromptu_core::plugin::CapabilitySet(std::collections::BTreeSet::from([
                impromptu_core::plugin::Capability::Models,
            ])),
            ..Default::default()
        };
        let mut exec_plugins = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
        exec_plugins.prepare().await.unwrap();
        let active_slot = impromptu_core::agent::ActiveModelSlot::new(Some("exec:fast".into()));
        let oop_router = Arc::new(impromptu_models::OopModelRouter {
            default_model: Some("exec:fast".into()),
            active_model: Some(active_slot.clone()),
            entries: impromptu_models::exec_models(&exec_plugins),
            fallback_plugin: None,
            delta_peer: None,
            delta_event: None,
            strip_meta_keys: Vec::new(),
        });

        // Unknown scheme fails closed at registration when `fallback_plugin` is `None`.
        let mut bad_ctx = Context::new();
        bad_ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(oop_router.clone())));
        let bad_err = Models::new()
            .with_advisor(AdvisorConfig::new("missing:unknown"))
            .register(&mut bad_ctx)
            .unwrap_err();
        assert!(bad_err.contains("OopModelRouter"), "got: {bad_err}");

        // Registered OOP scheme `adv:advisor-pro` dispatches tool-lessly mid-turn without altering
        // `ActiveModelSlot` (`exec:fast`).
        let mut ctx = Context::new();
        ctx.set_model(Arc::new(impromptu_turn::CoreModelAdapter(oop_router)));
        ctx.tool(Func::tool_typed::<Value, _, _>("grep_repo", "Search repo", |_, _| async {
            Ok(Output::text("ok"))
        }));
        Models::new()
            .with_advisor(AdvisorConfig::new("adv:advisor-pro"))
            .register(&mut ctx)
            .unwrap();
        ctx.source(|s, _| async move {
            s.push(Event::new("external", json!({ "text": "audit the router boundary" })));
            s.push(Event::new("shutdown", Value::Null));
        });
        impromptu_turn::Turn::default().register(&mut ctx);
        ctx.run().await.unwrap();
        assert_eq!(active_slot.get().as_deref(), Some("exec:fast"));

        let calls: Vec<Value> = std::fs::read_to_string(&log_path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap()["params"].clone())
            .collect();
        assert_eq!(calls.len(), 3, "expected exec -> advisor -> exec, got: {calls:?}");
        assert_eq!(calls[0]["model"], json!("exec:fast"));
        assert_eq!(calls[1]["model"], json!("adv:advisor-pro"));
        assert!(
            calls[1].get("tool_specs").is_none_or(|v| v == &json!([])),
            "advisor OOP call must have zero tools, got: {}",
            calls[1]
        );
        let adv_tail = calls[1]["messages"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|m| m["content"].as_str())
            .unwrap_or("");
        assert!(
            adv_tail.contains("Executor available tools: grep_repo"),
            "advisor OOP call must list executor tool grep_repo excluding advisor: {adv_tail}"
        );
        assert_eq!(calls[2]["model"], json!("exec:fast"));
        let step2_dump = serde_json::to_string(&calls[2]["messages"]).unwrap();
        assert!(
            step2_dump.contains("OOP router guidance: check invariants first."),
            "executor must receive advisor guidance as ToolResult: {step2_dump}"
        );
    }

    #[tokio::test]
    async fn branch_model_swap_isolated_from_parent_and_physical_fork_inherits() {
        use impromptu_models::EVENT_MODEL_FORK;
        use impromptu_core::agent::{Model, StreamChunk};

        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let mk = |name: &'static str| -> Arc<dyn Model> {
            struct Rec(&'static str, Arc<Mutex<Vec<String>>>);
            impl Model for Rec {
                fn complete<'a>(
                    &'a self,
                    _m: &'a [Message],
                    _t: &'a [Value],
                    _c: ChunkSink<'a>,
                ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                    Box::pin(async move {
                        self.1.lock().unwrap().push(self.0.to_string());
                        Ok(ModelReply { text: self.0.into(), ..Default::default() })
                    })
                }
            }
            Arc::new(Rec(name, seen.clone()))
        };

        let router = ModelRouter::new(vec![
            ModelRoute::new("phys-a", mk("phys-a")),
            ModelRoute::new("phys-b", mk("phys-b")),
            ModelRoute::new("fast-phys", mk("fast-phys")),
        ])
        .with_active("smart-v1");
        let vspec = VirtualModelSpec::sticky_candidates("smart-v1", ["phys-a", "phys-b"])
            .with_sticky(StickyPolicy::BranchSticky);

        let mut ctx = Context::new();
        Models::new()
            .with_router(router.clone())
            .with_virtual_model(vspec)
            .register(&mut ctx)
            .unwrap();

        let state: Arc<Mutex<BTreeMap<String, Value>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let st_read = state.clone();
        let sf: impromptu_core::StateFn = Arc::new(move |k: String| {
            let v = st_read.lock().unwrap().get(&k).cloned();
            Box::pin(async move { Ok(v) })
        });
        let st_write = state.clone();
        let pf: impromptu_core::StatePutFn = Arc::new(move |patch| {
            let mut g = st_write.lock().unwrap();
            for (k, v) in patch {
                match v {
                    Some(val) => {
                        g.insert(k, val);
                    }
                    None => {
                        g.remove(&k);
                    }
                }
            }
            Box::pin(async { Ok(()) })
        });
        router.bind_state_io(Some(sf.clone()), Some(pf.clone()));

        let apply_out = |out: &Output| {
            let mut g = state.lock().unwrap();
            for (k, v) in &out.state_patch {
                match v {
                    Some(val) => {
                        g.insert(k.clone(), val.clone());
                    }
                    None => {
                        g.remove(k);
                    }
                }
            }
        };
        let swap_fn = ctx.funcs.iter().find(|f| f.name == "models.swap").unwrap().clone();
        let fork_fn = ctx.funcs.iter().find(|f| f.name == "models.fork").unwrap().clone();
        let mut noop = |_: StreamChunk| {};

        // 1. Virtual parent `b1` pins `phys-a`, forks to `b2`, `b2` swaps to `fast-phys`, then
        //    switching `tape.branch` back to `b1` must keep `b1` on `smart-v1` -> `phys-a`!
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b1" }),
        );
        let r1 = router.complete(&[Message::user("p1")], &[], &mut noop).await.unwrap();
        assert_eq!(r1.text, "phys-a");

        let fout = fork_fn
            .invoke(
                impromptu_core::Input::new(
                    "models.fork",
                    Event::new(EVENT_MODEL_FORK, json!({ "branch_id": "b2" })),
                    1,
                ),
                Some(sf.clone()),
            )
            .await
            .unwrap();
        apply_out(&fout);
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b2", "parent_session_id": "iso", "parent_branch_id": "b1" }),
        );

        let sout = swap_fn
            .invoke(
                impromptu_core::Input::new(
                    "models.swap",
                    Event::new(impromptu_models::EVENT_MODEL_SWAP, json!({ "model": "fast-phys" })),
                    2,
                ),
                Some(sf.clone()),
            )
            .await
            .unwrap();
        apply_out(&sout);
        let b2_state: BranchVirtualState = serde_json::from_value(
            state.lock().unwrap()[&branch_scope_state_key(&BranchScope::new("iso", "b2"))].clone(),
        )
        .unwrap();
        assert_eq!(b2_state.logical_model.as_deref(), Some("fast-phys"));
        assert!(b2_state.revision >= 2, "swap on b2 must bump revision: {b2_state:?}");
        let r_b2 = router.complete(&[Message::user("c1")], &[], &mut noop).await.unwrap();
        assert_eq!(r_b2.text, "fast-phys");

        // Switch back to parent `b1`: must still route `smart-v1` (`phys-a`), NOT child's `fast-phys`!
        state.lock().unwrap().remove(impromptu_models::STATE_MODELS_BRANCH);
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b1" }),
        );
        let r_b1 = router.complete(&[Message::user("p2")], &[], &mut noop).await.unwrap();
        assert_eq!(
            r_b1.text, "phys-a",
            "child branch model.swap must not hijack parent branch logical model"
        );

        // And switching back to child `b2` still routes `fast-phys`!
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b2" }),
        );
        let r_b2_again = router.complete(&[Message::user("c2")], &[], &mut noop).await.unwrap();
        assert_eq!(r_b2_again.text, "fast-phys");

        // 2. Physical parent `b2` (`fast-phys`) forks to `b3`: `b3` inherits `fast-phys`; swapping
        //    `b3` to `phys-b` leaves `b2` pinned on `fast-phys`!
        let f3 = fork_fn
            .invoke(
                impromptu_core::Input::new(
                    "models.fork",
                    Event::new(EVENT_MODEL_FORK, json!({ "branch_id": "b3" })),
                    3,
                ),
                Some(sf.clone()),
            )
            .await
            .unwrap();
        apply_out(&f3);
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b3", "parent_session_id": "iso", "parent_branch_id": "b2" }),
        );
        assert_eq!(
            router.complete(&[Message::user("g1")], &[], &mut noop).await.unwrap().text,
            "fast-phys",
            "child forked from physical branch must inherit parent physical logical_model"
        );
        let s3 = swap_fn
            .invoke(
                impromptu_core::Input::new(
                    "models.swap",
                    Event::new(impromptu_models::EVENT_MODEL_SWAP, json!({ "model": "phys-b" })),
                    4,
                ),
                Some(sf.clone()),
            )
            .await
            .unwrap();
        apply_out(&s3);
        assert_eq!(
            router.complete(&[Message::user("g2")], &[], &mut noop).await.unwrap().text,
            "phys-b"
        );
        state.lock().unwrap().remove(impromptu_models::STATE_MODELS_BRANCH);
        state.lock().unwrap().insert(
            impromptu_models::STATE_TAPE_META.into(),
            json!({ "session_id": "iso", "branch_id": "b2" }),
        );
        assert_eq!(
            router.complete(&[Message::user("c3")], &[], &mut noop).await.unwrap().text,
            "fast-phys",
            "physical parent b2 must remain isolated from grandchild b3 model.swap"
        );
    }

    #[tokio::test]
    async fn r2_tape_fork_after_in_session_model_fork_and_key_parity_and_override_and_shared_store()
    {
        use impromptu_models::EVENT_MODEL_FORK;
        use impromptu_tape::{
            read_tape_log, reconstruct_branch_from_path, Tape, TapeBranchScope, TAPE_STATE_KEY,
        };
        use impromptu_core::agent::{Model, StreamChunk};

        // 1. [P2 #2] Cross-crate encoding parity: `BranchScope::state_key` MUST equal
        //    `TapeBranchScope::scoped_key("models.virtual")` across delimiter, escape, & UTF-8 cases.
        for (sess, branch) in [
            ("default", "main"),
            ("", ""),
            ("sess.one", "two"),
            ("sess", "one.two"),
            ("s/a:b%25c", "fork@n1.2%2e3"),
            ("s with spaces", "branch\tnewline\n"),
            ("sess-龍", "exp-🚀.v2"),
            ("100%", "%"),
            ("..dots..", "a..b..c"),
        ] {
            let bs = BranchScope::new(sess, branch);
            let ts = TapeBranchScope::new(sess, branch);
            let bs_key = branch_scope_state_key(&bs);
            assert_eq!(
                bs_key,
                ts.scoped_key("models.virtual"),
                "key mismatch for ({sess:?}, {branch:?})"
            );
            assert_eq!(parse_virtual_model_state_key(&bs_key).as_ref(), Some(&bs));
            assert_eq!(
                TapeBranchScope::parse_scoped_key("models.virtual", &bs_key).as_ref(),
                Some(&ts)
            );
        }

        // 2. [P1 #4] `complete_model_with_reason_cancellable` (`override_model.is_some()`) never
        //    overwrites `branch.logical_model`, AND an advisor backed by a custom `.with_persist(true)`
        //    virtual model never mutates `models.virtual.<session>.<branch>`.
        let mk_echo = |tag: &'static str| -> Arc<dyn Model> {
            struct M(&'static str);
            impl Model for M {
                fn complete<'a>(
                    &'a self,
                    _m: &'a [Message],
                    _t: &'a [Value],
                    _c: ChunkSink<'a>,
                ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                    Box::pin(async move {
                        Ok(ModelReply { text: self.0.into(), ..Default::default() })
                    })
                }
            }
            Arc::new(M(tag))
        };
        let store4 = in_memory_store();
        let router4 = ModelRouter::new(vec![
            ModelRoute::new("main-phys", mk_echo("main-phys")),
            ModelRoute::new("aux-phys", mk_echo("aux-phys")),
            ModelRoute::new("adv-phys", mk_echo("advisor-vm-guidance")),
        ])
        .with_store(store4.clone(), "ovr-agent")
        .with_virtual_model(VirtualModelSpec::sticky_candidates("main-vm", ["main-phys"]))
        .unwrap()
        .with_virtual_model(VirtualModelSpec::sticky_candidates("aux-vm", ["aux-phys"]))
        .unwrap()
        .with_virtual_model(VirtualModelSpec::from_fn("advisor-vm", |_| {
            Ok(VirtualResolution::model("adv-phys")
                .with_state(json!({ "leaked": true }))
                .with_persist(true))
        }))
        .unwrap()
        .with_active("main-vm");
        let mut noop = |_: StreamChunk| {};
        assert_eq!(
            router4.complete(&[Message::user("m1")], &[], &mut noop).await.unwrap().text,
            "main-phys"
        );
        let before_adv = router4.branch_virtual_state().await.unwrap().unwrap();
        assert_eq!(before_adv.logical_model.as_deref(), Some("main-vm"));

        // Direct override to `aux-vm` with `RouteReason::User` must NOT clobber `branch.logical_model`.
        assert_eq!(
            router4
                .complete_model_with_reason_cancellable(
                    "aux-vm",
                    RouteReason::User,
                    &[Message::user("aux")],
                    &[],
                    CancellationToken::new(),
                    &mut noop,
                )
                .await
                .unwrap()
                .text,
            "aux-phys"
        );
        let after_aux = router4.branch_virtual_state().await.unwrap().unwrap();
        assert_eq!(
            after_aux.logical_model.as_deref(),
            Some("main-vm"),
            "override_model call must never hijack active branch.logical_model"
        );
        let rev_before_adv = after_aux.revision;

        // `RouteReason::Direct` override to `.with_persist(true)` `advisor-vm` must NOT persist at all.
        let adv_fn = Advisor::new(AdvisorConfig::new("advisor-vm"))
            .with_router(router4.clone())
            .build_func()
            .unwrap();
        let adv_out = adv_fn
            .invoke(
                impromptu_core::Input::new(ADVISOR_TOOL_NAME, Event::new("tool", json!({})), 1),
                None,
            )
            .await
            .unwrap();
        assert_eq!(adv_out.as_text(), Some("advisor-vm-guidance"));
        let after_adv = router4.branch_virtual_state().await.unwrap().unwrap();
        assert_eq!(after_adv.logical_model.as_deref(), Some("main-vm"));
        assert!(
            !after_adv.entries.contains_key("advisor-vm"),
            "Direct advisor virtual model with .with_persist(true) must not mutate branch entries"
        );
        assert_eq!(after_adv.revision, rev_before_adv);

        // 3. [P1 #5] Shared-`Store` `--resume` of a physical parent branch must NOT bleed a sibling
        //    branch's `model.swap` (global `models.active` in shared `Store`).
        let shared = in_memory_store();
        let make_state_io = |st: &impromptu_store::Store, tape_meta: Value| {
            let get = st.scoped_state_fn("agent:shared-r");
            let put = st.scoped_state_put_fn("agent:shared-r");
            let wrapped_get: impromptu_core::StateFn = Arc::new(move |k: String| {
                if k == impromptu_models::STATE_TAPE_META {
                    let v = Some(tape_meta.clone());
                    Box::pin(async move { Ok(v) })
                } else {
                    get(k)
                }
            });
            (wrapped_get, put)
        };
        let r_main = ModelRouter::new(vec![
            ModelRoute::new("fast", mk_echo("fast")),
            ModelRoute::new("heavy", mk_echo("heavy")),
        ])
        .with_store(shared.clone(), "shared-r")
        .with_virtual_model(VirtualModelSpec::sticky_candidates("auto", ["heavy"]))
        .unwrap()
        .with_active("fast");
        let (main_get, main_put) =
            make_state_io(&shared, json!({ "session_id": "s-phys", "branch_id": "main" }));
        r_main.bind_state_io(Some(main_get.clone()), Some(main_put.clone()));
        assert_eq!(
            r_main.complete(&[Message::user("hello")], &[], &mut noop).await.unwrap().text,
            "fast"
        );

        // Sibling branch `exp` sharing the SAME `Store` executes `model.swap("auto")`, overwriting
        // global `Store` `models.active = { model: "auto", scope: (s-phys, exp) }` & `model_hint`.
        let r_exp = ModelRouter::new(vec![
            ModelRoute::new("fast", mk_echo("fast")),
            ModelRoute::new("heavy", mk_echo("heavy")),
        ])
        .with_store(shared.clone(), "shared-r")
        .with_virtual_model(VirtualModelSpec::sticky_candidates("auto", ["heavy"]))
        .unwrap()
        .with_active("fast");
        let (exp_get, exp_put) =
            make_state_io(&shared, json!({ "session_id": "s-phys", "branch_id": "exp" }));
        r_exp.bind_state_io(Some(exp_get.clone()), Some(exp_put));
        let mut exp_ctx = Context::new();
        Models::new()
            .with_store(shared.clone())
            .with_actor("shared-r")
            .with_router(r_exp.clone())
            .register(&mut exp_ctx)
            .unwrap();
        let exp_swap = exp_ctx.funcs.iter().find(|f| f.name == "models.swap").unwrap().clone();
        exp_swap
            .invoke(
                impromptu_core::Input::new(
                    "models.swap",
                    Event::new(impromptu_models::EVENT_MODEL_SWAP, json!({ "model": "auto" })),
                    1,
                ),
                Some(exp_get),
            )
            .await
            .unwrap();

        // `--resume` `main` on a brand-new `ModelRouter` sharing `shared`: MUST restore `"fast"`,
        // NOT `exp`'s `"auto"`! (AND even for a brand-new unrecorded branch `fresh` that never
        // persisted `models.virtual.s-phys.fresh`, foreign `models.active` scoped to `exp` is ignored!)
        let r_main_resumed = ModelRouter::new(vec![
            ModelRoute::new("fast", mk_echo("fast")),
            ModelRoute::new("heavy", mk_echo("heavy")),
        ])
        .with_store(shared.clone(), "shared-r")
        .with_virtual_model(VirtualModelSpec::sticky_candidates("auto", ["heavy"]))
        .unwrap()
        .with_active("fast");
        r_main_resumed.bind_state_io(Some(main_get.clone()), Some(main_put));
        r_main_resumed.restore_from_state(&Some(main_get)).await.unwrap();
        assert_eq!(
            r_main_resumed.active_model_id().as_deref(),
            Some("fast"),
            "sibling branch swap in shared Store must not hijack resumed physical main branch"
        );
        let (fresh_get, fresh_put) =
            make_state_io(&shared, json!({ "session_id": "s-phys", "branch_id": "unrecorded" }));
        let r_fresh = ModelRouter::new(vec![
            ModelRoute::new("fast", mk_echo("fast")),
            ModelRoute::new("heavy", mk_echo("heavy")),
        ])
        .with_store(shared.clone(), "shared-r")
        .with_virtual_model(VirtualModelSpec::sticky_candidates("auto", ["heavy"]))
        .unwrap()
        .with_active("fast");
        r_fresh.bind_state_io(Some(fresh_get.clone()), Some(fresh_put));
        r_fresh.restore_from_state(&Some(fresh_get)).await.unwrap();
        assert_eq!(
            r_fresh.active_model_id().as_deref(),
            Some("fast"),
            "foreign-scoped models.active/model_hint must not bleed into an unrecorded sibling branch"
        );

        // 4. [P1 #3] Cross-tape `--fork` anchored at node `n2` recorded AFTER an in-session `/fork`
        //    (`model.fork` -> `exp`) and BEFORE `n3` on `exp` inherits `n2`'s `(s, exp)` state (n=2),
        //    NOT stale `n1` `(s, main)` (n=1) and NOT later `n3` `(s, exp)` (n=3)!
        let dir = tempfile::tempdir().unwrap();
        let root_tape = dir.path().join("p13-root.jsonl");
        let fork_n2_tape = dir.path().join("p13-fork-n2.jsonl");
        let fork_n1_tape = dir.path().join("p13-fork-n1.jsonl");
        let counter_spec = || {
            VirtualModelSpec::from_fn("auto/cnt", |inp| {
                let next = inp.state.custom["n"].as_u64().unwrap_or(0) + 1;
                Ok(VirtualResolution::model("p").with_state(json!({ "n": next })))
            })
            .with_sticky(StickyPolicy::TurnSticky)
        };
        let make_router = || {
            ModelRouter::new(vec![ModelRoute::new("p", mk_echo("ok"))])
                .with_virtual_model(counter_spec())
                .unwrap()
                .with_active("auto/cnt")
        };

        let r_root = make_router();
        let mut ctx_root = Context::new();
        ctx_root.enable_memory_state();
        Models::new().with_router(r_root.clone()).register(&mut ctx_root).unwrap();
        impromptu_turn::Turn::default().register(&mut ctx_root);
        ctx_root.source(|s, _| async move {
            s.push(user_ev("turn 1 on main")); // -> n1: main has n=1
            s.push(Event::new(EVENT_MODEL_FORK, json!({ "branch_id": "exp" })));
            s.push(user_ev("turn 2 on exp")); // -> n2: exp has n=2 (main still n=1)
            s.push(user_ev("turn 3 on exp")); // -> n3: exp has n=3
            s.push(Event::new("shutdown", Value::Null));
        });
        Tape::new(&root_tape).run(&mut ctx_root).await.unwrap();

        let log = read_tape_log(&root_tape).unwrap();
        let done_ids: Vec<String> = log
            .nodes
            .iter()
            .filter(|n| n.record.kind == "turn.done")
            .filter_map(|n| n.id.clone())
            .collect();
        assert_eq!(done_ids.len(), 3);
        let (n1, n2) = (&done_ids[0], &done_ids[1]);

        // Cross-tape `--fork` anchored at `n2` (after in-session `/fork` to `exp`):
        // next turn MUST advance from `exp@n2` (`n = 2` -> `n = 3`), NOT `main@n1` (`1 -> 2`)
        // and NOT `exp@n3` (`3 -> 4`)!
        let r_fn2 = make_router();
        let mut ctx_fn2 = Context::new();
        ctx_fn2.enable_memory_state();
        reconstruct_branch_from_path(&root_tape, Some(n2)).unwrap().apply(&mut ctx_fn2);
        Models::new().with_router(r_fn2.clone()).register(&mut ctx_fn2).unwrap();
        impromptu_turn::Turn::default().register(&mut ctx_fn2);
        ctx_fn2.source(|s, _| async move {
            s.push(user_ev("child turn after n2"));
            s.push(Event::new("shutdown", Value::Null));
        });
        Tape::new(&fork_n2_tape)
            .parent(Some(root_tape.clone()), Some(n2.clone()))
            .run(&mut ctx_fn2)
            .await
            .unwrap();
        let fn2_meta: Value = ctx_fn2.plugin_state_get(TAPE_STATE_KEY).unwrap();
        assert!(
            fn2_meta["fork_state"].get("models.virtual.p13-root.exp").is_some(),
            "fork_state at n2 must capture overlay branch entry models.virtual.p13-root.exp: {fn2_meta}"
        );
        let fn2_state = r_fn2.branch_virtual_state().await.unwrap().unwrap();
        assert_eq!(
            fn2_state.parent_scope,
            Some(BranchScope::new("p13-root", "exp")),
            "child forked at n2 must record overlay parent (p13-root, exp)"
        );
        assert_eq!(
            fn2_state.entries["auto/cnt"].custom["n"],
            json!(3),
            "child forked at n2 must advance from exp@n2 (n=2 -> 3), not stale main@n1 (1 -> 2) or tip exp@n3 (3 -> 4)"
        );

        // Cross-tape `--fork` anchored at `n1` (BEFORE in-session `/fork`): still advances from
        // `main@n1` (`n = 1` -> `n = 2`)!
        let r_fn1 = make_router();
        let mut ctx_fn1 = Context::new();
        ctx_fn1.enable_memory_state();
        reconstruct_branch_from_path(&root_tape, Some(n1)).unwrap().apply(&mut ctx_fn1);
        Models::new().with_router(r_fn1.clone()).register(&mut ctx_fn1).unwrap();
        impromptu_turn::Turn::default().register(&mut ctx_fn1);
        ctx_fn1.source(|s, _| async move {
            s.push(user_ev("child turn after n1"));
            s.push(Event::new("shutdown", Value::Null));
        });
        Tape::new(&fork_n1_tape)
            .parent(Some(root_tape.clone()), Some(n1.clone()))
            .run(&mut ctx_fn1)
            .await
            .unwrap();
        let fn1_state = r_fn1.branch_virtual_state().await.unwrap().unwrap();
        assert_eq!(fn1_state.parent_scope, Some(BranchScope::new("p13-root", "main")));
        assert_eq!(fn1_state.entries["auto/cnt"].custom["n"], json!(2));
    }

    #[tokio::test]
    async fn r2_oop_models_plugin_end_to_end_under_real_exec_plugins_and_turn_delta_view() {
        use std::os::unix::fs::PermissionsExt;

        // Spawn the REAL `impromptu-models` OOP plugin through `ExecPlugins` + `Turn` using
        // `packages/models/plugin.toml`'s real `state = "delta"` subscription (`StateView::Delta`),
        // driving BOTH a step-1 `advisor` call (where `model.done` arrives with an empty delta
        // slice BEFORE the reply is pushed) AND a post-tool step-3 `advisor` call — never skipping.
        let bin = option_env!("CARGO_BIN_EXE_impromptu-models")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("CARGO_BIN_EXE_impromptu-models").map(std::path::PathBuf::from)
            })
            .filter(|p| p.is_file())
            .or_else(|| {
                std::env::var("IMP_MODELS_BIN")
                    .ok()
                    .map(|raw| std::path::PathBuf::from(raw.trim()))
                    .filter(|p| p.is_file())
            })
            .unwrap_or_else(|| {
                let raw = agent_test_common::find_runfile("impromptu-models");
                if raw.is_absolute() {
                    raw
                } else {
                    std::env::current_dir().unwrap().join(raw)
                }
            });
        let dir = tempfile::tempdir().unwrap();
        let dump_log = dir.path().join("real_oop_advisor_calls.jsonl");
        let adv_script = dir.path().join("real_adv.sh");
        std::fs::write(
            &adv_script,
            format!(
                "#!/bin/sh\nset -eu\nreq=\"$(cat)\"\nprintf '%s\\n' \"$req\" >> '{}'\nprintf '%s\\n' '{{\"text\":\"REAL_OOP_GUIDANCE\",\"meta\":{{\"usage\":{{\"input_tokens\":25,\"output_tokens\":5}}}}}}'\n",
                dump_log.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&adv_script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&adv_script, perms).unwrap();

        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            format!(
                r#"
[models]
default = "echo"

[models.advisor]
model = "adv-real"
cmd = ["/bin/sh", "{}"]
max_calls_per_turn = 4
"#,
                adv_script.display()
            ),
        )
        .unwrap();

        let policy = impromptu_core::plugin::PluginPolicyConfig {
            grant_manifest: true,
            ..Default::default()
        };
        let mut spec = impromptu_core::plugin::plugin_spec_from_manifest_toml(
            "models",
            include_str!("../plugin.toml"),
            dir.path().to_path_buf(),
            &policy,
        )
        .unwrap();
        let bin = std::fs::canonicalize(&bin).unwrap_or(bin);
        spec.cmd = vec![bin.display().to_string()];
        spec.cwd = dir.path().to_path_buf();

        let mut oop = impromptu_turn::plugin::ExecPlugins::from_specs(vec![spec]);
        oop.apply_host_context(&impromptu_core::plugin::HostContext {
            config_path: Some(cfg_path),
            ..Default::default()
        });
        oop.prepare().await.unwrap();

        struct ThreeStepExec(AtomicUsize);
        #[async_trait]
        impl impromptu_turn::Model for ThreeStepExec {
            async fn complete(
                &self,
                _m: &[Message],
                _t: &[Value],
                _c: &mut (dyn FnMut(impromptu_turn::StreamChunk) + Send),
            ) -> Result<ModelReply, String> {
                match self.0.fetch_add(1, Ordering::SeqCst) {
                    // Step 1: immediately invoke `advisor` (triggers empty-slice `model.done` first!).
                    0 => Ok(ModelReply {
                        calls: vec![ToolCall {
                            id: "a1".into(),
                            name: ADVISOR_TOOL_NAME.into(),
                            args: json!({}),
                            signature: None,
                        }],
                        ..Default::default()
                    }),
                    // Step 2: invoke `read_note` executor tool.
                    1 => Ok(ModelReply {
                        calls: vec![ToolCall {
                            id: "r1".into(),
                            name: "read_note".into(),
                            args: json!({}),
                            signature: None,
                        }],
                        ..Default::default()
                    }),
                    // Step 3: invoke `advisor` again after incremental `from_index` delta!
                    2 => Ok(ModelReply {
                        calls: vec![ToolCall {
                            id: "a2".into(),
                            name: ADVISOR_TOOL_NAME.into(),
                            args: json!({ "focus": "verify branch keys" }),
                            signature: None,
                        }],
                        ..Default::default()
                    }),
                    _ => Ok(ModelReply { text: "all done".into(), ..Default::default() }),
                }
            }
        }

        let mut ctx = Context::new();
        ctx.enable_memory_state();
        ctx.set_model(Arc::new(ThreeStepExec(AtomicUsize::new(0))));
        ctx.tool(Func::tool_typed::<Value, _, _>("read_note", "Read note", |_, _| async {
            Ok(Output::text("NOTE_PAYLOAD_FROM_STEP2"))
        }));
        oop.register(&mut ctx);
        impromptu_turn::Turn::default().register(&mut ctx);
        ctx.source(|s, _| async move {
            s.push(user_ev("USER_PROMPT_FROM_STEP1: design cache-sticky routing"));
            s.push(Event::new("shutdown", Value::Null));
        });
        ctx.run().await.unwrap();

        let reqs: Vec<Value> = std::fs::read_to_string(&dump_log)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(reqs.len(), 2, "expected 2 OOP advisor calls under real Turn, got: {reqs:?}");

        // Call 1 (step 1): empty-slice `model.done` delta MUST NOT wipe the initial user prompt,
        // and `tool_names` from `StateView::Delta` MUST include `read_note` (excluding `advisor`).
        let call1_str = serde_json::to_string(&reqs[0]["messages"]).unwrap();
        assert!(
            call1_str.contains("USER_PROMPT_FROM_STEP1"),
            "step-1 OOP advisor under real PluginHost+Turn lost user prompt: {call1_str}"
        );
        let tools_tail =
            call1_str.split_once("Executor available tools: ").map(|(_, tail)| tail).unwrap_or("");
        assert!(
            tools_tail.contains("read_note") && !tools_tail.contains("advisor"),
            "step-1 OOP advisor must see executor tool read_note excluding advisor: {call1_str}"
        );

        // Call 2 (step 3): incremental `from_index` deltas MUST preserve step-1 user prompt AND
        // include step-1 guidance AND step-2 `read_note` output without duplication.
        let call2_str = serde_json::to_string(&reqs[1]["messages"]).unwrap();
        assert!(
            call2_str.contains("USER_PROMPT_FROM_STEP1")
                && call2_str.contains("REAL_OOP_GUIDANCE")
                && call2_str.contains("NOTE_PAYLOAD_FROM_STEP2")
                && call2_str.contains("verify branch keys"),
            "step-3 OOP advisor under real PluginHost+Turn missed multi-step delta context: {call2_str}"
        );
    }

    #[test]
    fn w3_plugin_toml_declares_ui_quota_widgets_command_and_config_schemas() {
        let raw = include_str!("../plugin.toml");
        let (spec, _) = impromptu_core::plugin::parse_plugin_manifest_str(
            "models",
            std::path::Path::new("."),
            raw,
            None,
        )
        .unwrap();
        let val = impromptu_core::pkg::runtime::parse_config_str(Some("toml"), raw).unwrap();
        assert_eq!(spec.name, "models");

        let ui = &val["ui"];
        assert_eq!(ui["entry"], "ui/dist/index.js");
        assert_eq!(ui["styles"], serde_json::json!(["ui/quota.css"]));
        assert!(
            ui.get("widgets").is_none(),
            "legacy [ui].widgets must be migrated to [[ui.blocks]]"
        );
        let blocks = ui["blocks"].as_array().expect("[[ui.blocks]] array");
        let block_kinds: Vec<&str> = blocks.iter().filter_map(|b| b["kind"].as_str()).collect();
        assert_eq!(
            block_kinds,
            vec!["models.quota_pill", "models.quota", "models.quota_detail"]
        );
        assert_eq!(blocks[0]["representations"][0]["paradigm"], "imp.module@1");
        assert_eq!(
            blocks[0]["representations"][0]["display_modes"],
            serde_json::json!(["chrome", "glance"])
        );
        assert_eq!(blocks[1]["representations"][0]["paradigm"], "imp.module@1");
        assert_eq!(ui["providers"], serde_json::json!(["models.omnibox.models"]));
        assert!(ui.get("route").is_none(), "legacy [ui].route must be omitted in favor of [[ui.pages]]");
        let pages = ui["pages"].as_array().expect("[[ui.pages]]");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["id"], "quota");
        assert_eq!(pages[0]["nav_widget"], "models.quota_pill");
        assert_eq!(pages[0]["widget"], "models.quota");
        assert_eq!(
            ui["capabilities"]["reads"],
            serde_json::json!([
                "models",
                "quota_profiles",
                "quota_snapshots",
                "usage_events",
                "agents",
                "config"
            ]),
        );
        assert!(ui["capabilities"].get("writes").is_none());

        let pages = ui["pages"].as_array().expect("[[ui.pages]] array");
        assert_eq!(pages.len(), 1);
        assert_eq!(pages[0]["id"], "quota");
        assert_eq!(pages[0]["nav"], "none");
        assert_eq!(pages[0]["nav_order"], 50);
        assert_eq!(pages[0]["default_priority"], 50);
        assert_eq!(pages[0]["nav_widget"], "models.quota_pill");
        assert_eq!(pages[0]["layout"], "split");
        assert_eq!(pages[0]["widget"], "models.quota");
        assert_eq!(pages[0]["detail_widget"], "models.quota_detail");
        assert_eq!(pages[0]["detail_param"], "focus");
        assert_eq!(pages[0]["split"]["persist_key"], "models.quota.split");
        assert_eq!(pages[0]["offline"]["row_budget_pct"], 75);
        assert_eq!(pages[0]["offline"]["edge_budget_pct"], 5);
        let aliases = pages[0]["aliases"].as_array().expect("quota page aliases");
        let alias_ids: Vec<&str> = aliases.iter().filter_map(|a| a["id"].as_str()).collect();
        assert_eq!(alias_ids, vec!["guardrails", "slots", "models"]);
        assert!(
            ui.get("layouts").is_none(),
            "models [[ui.layouts]] replaced by [[ui.pages]] + aliases"
        );

        let ui_cmds = ui["commands"].as_array().expect("[[ui.commands]] array");
        let ui_cmd_ids: Vec<&str> = ui_cmds.iter().filter_map(|c| c["id"].as_str()).collect();
        assert_eq!(
            ui_cmd_ids,
            vec![
                "models.quota.open",
                "models.guardrails.open",
                "models.refresh",
                "models.set_default",
            ],
        );

        // Dotted v2 widget IDs live strictly under [ui] (matching packages/workbench/plugin.toml),
        // keeping legacy [[widgets]] empty and legacy [[commands]] 100% valid for clients/web/src/plugins.rs.
        assert!(spec.widgets.is_empty(), "dotted v2 widgets must not use legacy [[widgets]]");
        assert_eq!(spec.commands.len(), 1);
        assert_eq!(spec.commands[0].id, "models.switch");
        assert_eq!(spec.commands[0].kind.as_deref(), Some("open_window"));

        let root_schema = spec.config_schema.as_ref().expect("root [config_schema]");
        assert_eq!(root_schema["x-section"], "models");
        assert_eq!(root_schema["x-category"], "models");
        assert_eq!(root_schema["x-order"], 10);

        assert_eq!(spec.groups.len(), 2);
        let models_grp = spec.groups.iter().find(|g| g.name == "models").unwrap();
        let models_schema = models_grp.config_schema.as_ref().unwrap();
        assert_eq!(models_schema["x-category"], "models");
        assert_eq!(models_schema["x-order"], 15);
        assert_eq!(models_schema["properties"]["exec_cmd"]["x-door"], "one-way");
        assert!(spec.groups.iter().all(|g| g.name != "gemini"));

        let guard = spec.groups.iter().find(|g| g.name == "quota_guard").unwrap();
        let guard_schema = guard.config_schema.as_ref().unwrap();
        assert_eq!(guard_schema["x-category"], "models");
        assert_eq!(guard_schema["x-order"], 50);

        let css = include_str!("../ui/quota.css");
        assert!(css.contains("@layer widgets") && css.contains("@scope"));
        for (rel, js) in [
            ("packages/models/ui/index.ts", include_str!("../ui/dist/index.js")),
            ("packages/models/ui/quota_drawer.ts", include_str!("../ui/dist/quota_drawer.js")),
            ("packages/models/ui/quota_endpoints.ts", include_str!("../ui/dist/quota_endpoints.js")),
            ("packages/models/ui/quota_model.ts", include_str!("../ui/dist/quota_model.js")),
            ("packages/models/ui/quota_pill.ts", include_str!("../ui/dist/quota_pill.js")),
            ("packages/models/ui/quota_query.ts", include_str!("../ui/dist/quota_query.js")),
            ("packages/models/ui/quota_schema.ts", include_str!("../ui/dist/quota_schema.js")),
            ("packages/models/ui/quota.ts", include_str!("../ui/dist/quota.js")),
        ] {
            assert!(
                js.starts_with(&format!(
                    "// Code generated by tsc from {rel}. DO NOT EDIT.\n// @generated\n"
                )),
                "missing generated banner for {rel}",
            );
            assert!(
                !js.contains("innerHTML") && !js.contains("attachShadow"),
                "unsafe DOM in {rel}"
            );
            assert!(!js.contains("../../../clients/web/"), "use @imp/* specifiers in {rel}");
        }
    }

    #[test]
    fn models_plugin_toml_declares_omnibox_manifest() {
        let text = include_str!("../plugin.toml");
        let parsed: serde_json::Value = impromptu_core::pkg::runtime::parse_toml_str(text)
            .expect("parse models plugin.toml");
        assert_eq!(parsed["ui"]["omnibox"]["enabled"], serde_json::json!(true));
    }

    #[tokio::test]
    async fn oss_router_safety_block_fails_over_without_throttle_mark() {
        use impromptu_models::{quota_mark_key, ModelRoute, ModelRouter};
        use impromptu_store::in_memory_store;
        use impromptu_core::agent::{ChunkSink, Message, Model, ModelReply, StreamChunk};
        use std::sync::{Arc, Mutex};

        struct RouteStub {
            id: &'static str,
            mode: Arc<std::sync::atomic::AtomicUsize>,
            calls: Arc<Mutex<Vec<&'static str>>>,
        }
        impl Model for RouteStub {
            fn complete<'a>(
                &'a self,
                _: &'a [Message],
                _: &'a [serde_json::Value],
                sink: ChunkSink<'a>,
            ) -> impromptu_core::RefFut<'a, Result<ModelReply, String>> {
                Box::pin(async move {
                    self.calls.lock().unwrap().push(self.id);
                    match (self.mode.load(std::sync::atomic::Ordering::SeqCst), self.id) {
                        (0, "primary") => {
                            sink(StreamChunk::Thought("thought".into()));
                            Err("HTTP 400: The response was blocked by content safety filters.".into())
                        }
                        (0, "fallback") => {
                            Ok(ModelReply { text: "ok-fb".into(), ..Default::default() })
                        }
                        (1, _) => Err("finishReason=PROHIBITED_CONTENT".into()),
                        _ => Err("HTTP 400: INVALID_ARGUMENT: bad schema".into()),
                    }
                })
            }
        }

        let calls = Arc::new(Mutex::new(Vec::new()));
        let mode = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = in_memory_store();
        let router = ModelRouter::new(vec![
            ModelRoute::new(
                "primary",
                Arc::new(RouteStub {
                    id: "primary",
                    mode: Arc::clone(&mode),
                    calls: Arc::clone(&calls),
                }),
            )
            .with_priority(0),
            ModelRoute::new(
                "fallback",
                Arc::new(RouteStub {
                    id: "fallback",
                    mode: Arc::clone(&mode),
                    calls: Arc::clone(&calls),
                }),
            )
            .with_priority(1),
        ])
        .with_store(store.clone(), "agent-router");

        let r1 = router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.unwrap();
        assert_eq!(r1.text, "ok-fb");
        assert_eq!(*calls.lock().unwrap(), vec!["primary", "fallback"]);
        let mark = store
            .node_get(&format!("state:agent:agent-router:{}", quota_mark_key("primary")))
            .unwrap();
        assert!(mark.is_none(), "safety block must not write quota.mark.* cooldowns");

        // All blocked -> bounded terminal error.
        calls.lock().unwrap().clear();
        mode.store(1, std::sync::atomic::Ordering::SeqCst);
        assert!(router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
        assert_eq!(*calls.lock().unwrap(), vec!["primary", "fallback"]);

        // Malformed 400 -> fail fast without failover.
        calls.lock().unwrap().clear();
        mode.store(2, std::sync::atomic::Ordering::SeqCst);
        assert!(router.complete(&[Message::user("hi")], &[], &mut |_| {}).await.is_err());
        assert_eq!(*calls.lock().unwrap(), vec!["primary"]);
    }

    #[test]
    fn declarative_virtual_model_defaults_branch_sticky_and_shards_peer_slots() {
        use impromptu_models::virtual_model::{
            shard_candidates_for_scope, BranchScope, DeclarativeVirtualModel, StickyPolicy,
        };
        use std::collections::BTreeSet;

        let vm: DeclarativeVirtualModel = serde_json::from_value(json!({
            "id": "pool-worker",
            "candidates": ["slot-alpha", "slot-beta", "emergency-lite"],
            "sharded": true,
            "shard_count": 2
        }))
        .unwrap();
        assert_eq!(vm.sticky, StickyPolicy::BranchSticky);
        assert!(vm.sharded);
        assert_eq!(vm.shard_count, Some(2));

        let mut primaries = BTreeSet::new();
        for i in 0..24 {
            let scope = BranchScope::root(format!("worker-task-{i}"));
            let ordered = vm.ordered_candidates_for_scope(&scope);
            assert_eq!(ordered.len(), 3);
            assert_eq!(ordered[2], "emergency-lite", "tail fallback must stay last");
            assert!(
                ordered[0] == "slot-alpha" || ordered[0] == "slot-beta",
                "step-0 primary must never land on lower-tier tail fallback: {ordered:?}"
            );
            primaries.insert(ordered[0].clone());
            // Same scope stays pinned identically across turns/retries.
            assert_eq!(ordered, shard_candidates_for_scope(&vm.candidates, &scope, vm.shard_count));
        }
        assert_eq!(primaries.len(), 2, "expected both peer slots to receive tapes: {primaries:?}");
    }
}

#[tokio::test]
async fn model_swap_scopes_tool_authorizer_and_clamps_shared_turns_preserving_trusted_swap() {
    use impromptu_core::{Context, Event, Input, RefFut};
    use impromptu_models::{Models, EVENT_MODEL_SWAP};
    use impromptu_core::agent::{ChunkSink, Message, Model as HostModel, ModelReply, ToolCall};
    use impromptu_core::tool::{current_tool_auth_context, DoorClass};
    use impromptu_turn::{ContextTurnExt, ToolAuthorizer, TurnState};
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tokio_util::sync::CancellationToken;

    struct StubModel(&'static str);
    impl HostModel for StubModel {
        fn model_id(&self) -> Option<String> {
            Some(self.0.to_string())
        }
        fn complete<'a>(
            &'a self,
            _: &'a [Message],
            _: &'a [Value],
            _: ChunkSink<'a>,
        ) -> RefFut<'a, Result<ModelReply, String>> {
            Box::pin(async move { Ok(ModelReply { text: self.0.to_string(), ..Default::default() }) })
        }
    }

    struct RecordingAuth {
        seen_origins: Arc<Mutex<Vec<Option<String>>>>,
        allow: bool,
    }
    impl ToolAuthorizer for RecordingAuth {
        fn filter_tool_names(&self, _: &TurnState, _: &BTreeMap<String, DoorClass>) -> Option<Vec<String>> {
            None
        }
        fn check_call<'a>(
            &'a self,
            _: &'a TurnState,
            _: &'a ToolCall,
            _: DoorClass,
        ) -> RefFut<'a, Result<(), String>> {
            let origin = current_tool_auth_context().and_then(|c| {
                c.trusted()
                    .get("turn_store")
                    .and_then(|ts| ts.get("origin_alias"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            });
            self.seen_origins.lock().unwrap().push(origin);
            let allow = self.allow;
            Box::pin(async move {
                if allow {
                    Ok(())
                } else {
                    Err("permission denied: auth rejected".into())
                }
            })
        }
    }

    let make_ctx = || {
        let mut ctx = Context::new();
        let plugin = Models::new()
            .with_candidate("m-a", Arc::new(StubModel("m-a")))
            .with_candidate("m-b", Arc::new(StubModel("m-b")));
        ctx.install(&plugin).unwrap();
        let swap_fn = ctx.funcs.iter().find(|f| f.name == "models.swap").unwrap().clone();
        (ctx, swap_fn)
    };

    let stores = json!({
        "personal": { "primary": true, "mode": "rw", "profile": "personal", "remote": true },
        "team-a": { "primary": false, "mode": "rw", "profile": "shared", "remote": true, "store_uid": "22222222222222222222222222222222" },
    });
    let shared_scope = json!({
        "origin_alias": "team-a",
        "origin_uid": "22222222222222222222222222222222",
        "origin_profile": "shared",
        "origin_remote": true,
        "allowed_read": ["team-a"],
        "allowed_write": ["team-a"],
        "initiating_principal": "human:alice",
        "provenance": "directive",
    });

    // 1. Shared, malformed, and absent-turn_store non-personal primary turns deny model.swap even
    //    with NO ToolAuthorizer installed, with a permissive ToolAuthorizer, and with spoofed
    //    payload.trusted_swap=true.
    let denied_cases: Vec<(&str, Option<Value>, Option<Value>)> = vec![
        ("shared spoofed owner", Some(stores.clone()), Some(shared_scope.clone())),
        ("missing origin_profile", Some(stores.clone()), Some(json!({ "origin_alias": "team-a" }))),
        ("malformed turn_store", Some(stores.clone()), Some(json!("postgres://u:s3cr3t_pw@h/db"))),
        ("absent turn_store shared primary", Some(json!({ "team-a": { "primary": true, "profile": "shared" } })), None),
        ("absent turn_store primary=false", Some(json!({ "team-a": { "primary": false } })), None),
        ("absent turn_store remote no profile", Some(json!({ "default": { "primary": true, "remote": true } })), None),
    ];
    for (label, st_opt, ts_opt) in denied_cases {
        for with_auth in [false, true] {
            let (mut ctx, swap_fn) = make_ctx();
            let _ = ctx.extensions.remove::<Arc<dyn ToolAuthorizer>>();
            let seen = Arc::new(Mutex::new(Vec::new()));
            if with_auth {
                let auth: Arc<dyn ToolAuthorizer> = Arc::new(RecordingAuth {
                    seen_origins: Arc::clone(&seen),
                    allow: true,
                });
                ctx.extensions.insert(auth);
            }
            if let Some(ref st) = st_opt {
                ctx.set_trusted("stores", st.clone());
            }
            if let Some(ref ts) = ts_opt {
                ctx.set_trusted("turn_store", ts.clone());
            }
            let snap = ctx.light_snapshot(&CancellationToken::new());
            let ev = Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-b", "trusted_swap": true }));
            let err = swap_fn
                .invoke(Input::new("models.swap", ev, 1).with_ctx(snap), None)
                .await
                .expect_err(&format!("{label} (with_auth={with_auth}) must deny model.swap"));
            assert!(err.contains("permission denied") && !err.contains("s3cr3t_pw"), "{label}: {err}");
            assert!(seen.lock().unwrap().is_empty(), "{label}: direct clamp must run before auth");
        }
    }

    // 2. Host `meta.trusted_swap = true` (apply_inproc_child_model) stays allowed on shared turns.
    let (mut tctx, swap_fn) = make_ctx();
    tctx.set_trusted("stores", stores.clone());
    tctx.set_trusted("turn_store", shared_scope.clone());
    let trusted_ev = Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-b", "reason": "inproc_spawn" }))
        .with_meta(json!({ "trusted_swap": true }));
    swap_fn
        .invoke(
            Input::new("models.swap", trusted_ev, 1)
                .with_ctx(tctx.light_snapshot(&CancellationToken::new())),
            None,
        )
        .await
        .expect("host meta.trusted_swap=true must succeed on shared turn");

    // 3. SingleUser remote-URI personal primary (agent request, owner directive, absent turn_store)
    //    succeeds AND wraps ToolAuthorizer::check_call in scope_tool_auth_context.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (mut pctx, swap_fn) = make_ctx();
    let auth: Arc<dyn ToolAuthorizer> = Arc::new(RecordingAuth {
        seen_origins: Arc::clone(&seen),
        allow: true,
    });
    pctx.extensions.insert(auth);
    pctx.set_trusted("stores", stores.clone());
    for (ts, expected) in [
        (
            Some(json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal"],
                "allowed_write": ["personal"],
                "initiating_principal": "agent:lead",
                "provenance": "request",
            })),
            Some("personal".to_string()),
        ),
        (
            Some(json!({
                "origin_alias": "personal",
                "origin_profile": "personal",
                "origin_remote": true,
                "allowed_read": ["personal", "team-a"],
                "allowed_write": ["personal"],
                "initiating_principal": "human:owner",
                "provenance": "directive",
            })),
            Some("personal".to_string()),
        ),
        (None, None),
    ] {
        match ts {
            Some(v) => {
                pctx.set_trusted("turn_store", v);
            }
            None => {
                pctx.remove_trusted("turn_store");
            }
        }
        seen.lock().unwrap().clear();
        swap_fn
            .invoke(
                Input::new("models.swap", Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-b" })), 1)
                    .with_ctx(pctx.light_snapshot(&CancellationToken::new())),
                None,
            )
            .await
            .expect("personal primary model.swap must succeed");
        assert_eq!(*seen.lock().unwrap(), vec![expected]);
    }

    // 4. Local host-owner approval receipt (matching alias) and shared_execution=true unlock
    //    model.swap and still pass the active Context into ToolAuthorizer::check_call; mismatched
    //    alias receipt stays denied.
    pctx.set_trusted("turn_store", shared_scope);
    pctx.set_trusted(
        "shared_execution_approval",
        json!({ "store_alias": "team-b", "verified": true, "receipt": "wrong-alias" }),
    );
    assert!(
        swap_fn
            .invoke(
                Input::new("models.swap", Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-b" })), 1)
                    .with_ctx(pctx.light_snapshot(&CancellationToken::new())),
                None,
            )
            .await
            .is_err()
    );
    pctx.set_trusted(
        "shared_execution_approval",
        json!({ "store_alias": "team-a", "verified": true, "receipt": "local-rcpt-1" }),
    );
    seen.lock().unwrap().clear();
    swap_fn
        .invoke(
            Input::new("models.swap", Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-b" })), 1)
                .with_ctx(pctx.light_snapshot(&CancellationToken::new())),
            None,
        )
        .await
        .expect("locally approved shared model.swap");
    assert_eq!(*seen.lock().unwrap(), vec![Some("team-a".to_string())]);

    pctx.remove_trusted("shared_execution_approval");
    let mut exec_stores = stores;
    exec_stores["team-a"]["shared_execution"] = json!(true);
    pctx.set_trusted("stores", exec_stores);
    seen.lock().unwrap().clear();
    swap_fn
        .invoke(
            Input::new("models.swap", Event::new(EVENT_MODEL_SWAP, json!({ "model": "m-a" })), 1)
                .with_ctx(pctx.light_snapshot(&CancellationToken::new())),
            None,
        )
        .await
        .expect("shared_execution=true model.swap");
    assert_eq!(*seen.lock().unwrap(), vec![Some("team-a".to_string())]);
}

#[tokio::test]
async fn oop_model_router_turn_fork_hook_and_step_decision_bridge_parity() {
    use impromptu_core::agent::model::{ActiveModelSlot, StepDecision, TokenJob, TurnPark};
    use impromptu_core::{Context, EventQueue, Output};
    use impromptu_models::{OopModelRouter, ToollessJudgeHandles};
    use impromptu_turn::{install_host_hooks, ContextTurnExt, CoreModelAdapter, OutputTurnExt};
    use std::any::TypeId;
    use std::sync::Arc;

    // 1. Canonical TypeId identity across core::agent::model and impromptu_turn re-exports.
    assert_eq!(
        TypeId::of::<ActiveModelSlot>(),
        TypeId::of::<impromptu_turn::plugin::ActiveModelSlot>()
    );
    assert_eq!(TypeId::of::<StepDecision>(), TypeId::of::<impromptu_turn::StepDecision>());
    assert_eq!(TypeId::of::<TurnPark>(), TypeId::of::<impromptu_turn::TurnPark>());
    assert_eq!(TypeId::of::<TokenJob>(), TypeId::of::<impromptu_turn::TokenJob>());

    // 2. TurnForkHook + CoreModelAdapter preserves as_any() downcast and isolates ActiveModelSlot.
    let parent_slot = ActiveModelSlot::new(Some("parent-model".into()));
    let router = OopModelRouter {
        default_model: Some("fallback-model".into()),
        active_model: Some(parent_slot.clone()),
        entries: Vec::new(),
        fallback_plugin: Some("models".into()),
        delta_peer: None,
        delta_event: None,
        strip_meta_keys: Vec::new(),
    };
    let mut parent_ctx = Context::default();
    install_host_hooks(&mut parent_ctx);
    parent_ctx.set_model(Arc::new(CoreModelAdapter(Arc::new(router))));
    parent_ctx.extensions.insert(parent_slot.clone());
    assert!(
        ToollessJudgeHandles::from_context(&parent_ctx, None)
            .is_some_and(|h| h.oop_router.is_some()),
        "ToollessJudgeHandles must downcast OopModelRouter through CoreModelAdapter/TurnModelAdapter"
    );

    let child_ctx = parent_ctx.fork();
    let child_slot = child_ctx.extensions.get::<ActiveModelSlot>().expect("child ActiveModelSlot");
    let child_model = child_ctx.model().expect("child Model");
    assert_eq!(child_model.model_id().as_deref(), Some("parent-model"));
    child_slot.set(Some("child-model".into()));
    assert_eq!(child_model.model_id().as_deref(), Some("child-model"));
    assert_eq!(parent_ctx.model().unwrap().model_id().as_deref(), Some("parent-model"));
    parent_slot.set(Some("parent-model-2".into()));
    assert_eq!(parent_ctx.model().unwrap().model_id().as_deref(), Some("parent-model-2"));
    assert_eq!(child_model.model_id().as_deref(), Some("child-model"));

    // 3. StepDecision in Output::extensions folds into TurnDirective (Fail > Park > Retry) and
    //    never leaks onto Context::extensions after apply_turn_output.
    let q = EventQueue::default();
    let mut out_park = Output::default().with_retry_after(500);
    out_park
        .extensions
        .insert(StepDecision::park(TurnPark::new("quota", ["quota.cleared"], Some(10_000))));
    assert!(matches!(out_park.decision(), Some(StepDecision::Park(_))));
    let dir = parent_ctx.apply_turn_output(out_park, &q).await.unwrap();
    assert!(matches!(dir.effective_decision(), Some(StepDecision::Park(_))));
    assert!(!parent_ctx.extensions.contains::<StepDecision>());

    let mut out_fail =
        Output::default().with_park(TurnPark::new("quota", ["quota.cleared"], Some(10_000)));
    out_fail.extensions.insert(StepDecision::fail(Some("hard stop".into())));
    assert_eq!(out_fail.decision(), Some(StepDecision::fail(Some("hard stop".into()))));
}
