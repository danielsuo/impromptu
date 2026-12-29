//! Integration tests for canonical OSS `UsageEvent`, `QuotaProfile`, `QuotaSnapshot`,
//! `CapabilityValue`, `TokenUsage` normalizers, `UsageSourceCursor`, and `ingest_usage`/`ingest_quota`.

use impromptu_store::{open_store_path, Caller, Store, StoreBackendExt};
use impromptu_telemetry::{
    cursor_key, ensure_usage_cursor_table, file_stat_full, harness_transcript_event_id,
    ingest_quota, ingest_usage, live_turn_event_id, load_usage_cursors, provider_sync_event_id,
    query_quota_profiles, query_quota_snapshots, query_usage_events, safe_tail_seek_offset,
    CallOutcome, CapabilityValue, ContextTier, CostAccounting, CostSource, DerivationKind, FileStat,
    GuardrailAxis, GuardrailAxisKind, GuardrailCompleteness, IngestQuotaStats, IngestUsageStats,
    ModelTargetRef, ObservationProvenance, OverflowPolicy, PoolHealthSignals, QuotaConstraint,
    QuotaPoolKind, QuotaProfile, QuotaSnapshot, RateAxisLimit, RateLimitSource, SharingScope,
    SourceKind, TokenUsage, UnavailableReason, UnmeteredReason, UsageEvent, UsageSourceCursor,
    WeightedUnits,
};
use std::io::Write;
use tempfile::tempdir;

fn open_test_store() -> (tempfile::TempDir, Store, Caller) {
    let dir = tempdir().unwrap();
    let store = open_store_path(dir.path().join("store.db")).unwrap();
    (dir, store, Caller::new("telemetry-test"))
}

fn base_target(bucket_key: &str) -> ModelTargetRef {
    ModelTargetRef {
        provider: "anthropic".into(),
        endpoint: "anthropic-direct".into(),
        bucket_key: bucket_key.into(),
        rollup_group: Some("anthropic:claude-4-sonnet".into()),
        model: "claude-sonnet-4".into(),
        context_tier: ContextTier::Standard,
        tier_cutoff_tokens: Some(200_000),
        service_tier: None,
    }
}

#[test]
fn retry_and_429_separation_never_collapses_attempts() {
    let (_dir, store, caller) = open_test_store();
    let ts = 1_760_000_000_000i64;
    let host = "ws-a";
    let sess = "sess-retry-1";

    // Same millisecond, same session+turn, 3 failed 429 retry attempts + 1 completed attempt.
    // Even if callers mistakenly pass `dedup_key` on a 429/zero-token retry, `normalized()` strips it.
    let mut events = Vec::new();
    for attempt in 0..3u32 {
        events.push(UsageEvent {
            event_id: live_turn_event_id(host, sess, 4, attempt),
            dedup_key: Some("turn-4-corr".into()),
            ts_ms: ts,
            provenance: ObservationProvenance {
                source_kind: SourceKind::LiveTurn,
                source_id: "live".into(),
                precedence: 3,
                host: host.into(),
                agent_id: "worker1".into(),
                session_id: Some(sess.into()),
                task_id: Some("task-10".into()),
                turn_seq: Some(4),
                attempt_seq: attempt,
                ..Default::default()
            },
            target: base_target("anthropic:claude-4-sonnet"),
            tokens: None,
            cost: None,
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 0,
                errors_429: 1,
                errors_other: 0,
                requests_429_tracked: 1,
                http_status: Some(429),
                throttle_reason: Some("rate_limit_exceeded".into()),
                retry_after_ms: Some(1500),
                attempt_idx: attempt,
                is_retry: attempt > 0,
                ..Default::default()
            },
        });
    }
    events.push(UsageEvent {
        event_id: live_turn_event_id(host, sess, 4, 3),
        dedup_key: Some("turn-4-corr".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: host.into(),
            agent_id: "worker1".into(),
            session_id: Some(sess.into()),
            task_id: Some("task-10".into()),
            turn_seq: Some(4),
            attempt_seq: 3,
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(
            Some(120),
            Some(800),
            Some(200),
            Some(0),
            Some(200),
            Some(90),
        )),
        cost: Some(CostAccounting {
            billed_usd: Some(0.012),
            shadow_usd: Some(0.012),
            weighted_units: Some(WeightedUnits {
                unit: "credits".into(),
                value: 1.5,
            }),
            cost_source: Some(CostSource::ProviderReported),
        }),
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            latency_ms: Some(640),
            ttft_ms: Some(110),
            http_status: Some(200),
            attempt_idx: 3,
            is_retry: true,
            ..Default::default()
        },
    });

    let stats = ingest_usage(&store, &caller, &events).unwrap();
    assert_eq!(
        stats,
        IngestUsageStats {
            inserted: 4,
            upgraded: 0,
            deduped: 0,
        }
    );

    let stored = query_usage_events(&store, ts, Some(ts), None, 20).unwrap();
    assert_eq!(stored.len(), 4);
    assert_eq!(stored.iter().filter(|e| e.dedup_key.is_none()).count(), 3);
    assert_eq!(
        stored.iter().filter_map(|e| e.dedup_key.as_deref()).collect::<Vec<_>>(),
        vec!["turn-4-corr"]
    );
    assert_eq!(stored.iter().map(|e| e.outcome.http_attempts).sum::<u64>(), 4);
    assert_eq!(stored.iter().map(|e| e.outcome.errors_429).sum::<u64>(), 3);
    assert_eq!(stored.iter().map(|e| e.outcome.completed_turns).sum::<u64>(), 1);

    // An errors_other > 0 attempt also strips dedup_key.
    let err_other_ev = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-err", 1, 0),
        dedup_key: Some("should-strip-err".into()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-err".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: base_target("openai:gpt-5.4"),
        tokens: Some(TokenUsage::from_openai(Some(10), Some(0), Some(5), None)),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            errors_other: 1,
            ..Default::default()
        },
    }
    .normalized_with_id(impromptu_telemetry::events::derive_usage_event_id)
    .unwrap();
    assert_eq!(err_other_ev.dedup_key, None);
}

#[test]
fn cross_source_precedence_upgrades_transcript_to_live_and_skips_lower_sync() {
    let (_dir, store, caller) = open_test_store();
    let ts = 1_760_000_100_000i64;
    let dk = "req-shared-42".to_string();

    let transcript = UsageEvent {
        event_id: harness_transcript_event_id("claude_code", "ws-a", "/tmp/sess.jsonl", 18),
        dedup_key: Some(dk.clone()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "claude_code".into(),
            precedence: 2,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            harness: Some("claude".into()),
            file_path_or_id: Some("/tmp/sess.jsonl".into()),
            line_or_offset: Some(18),
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(
            Some(50),
            Some(500),
            Some(0),
            Some(0),
            None,
            Some(40),
        )),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, &[transcript]).unwrap(),
        IngestUsageStats {
            inserted: 1,
            upgraded: 0,
            deduped: 0,
        }
    );

    // Higher-precedence LiveTurn arrives later with same `dedup_key` -> replaces transcript row atomically.
    let live = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-1", 1, 0),
        dedup_key: Some(dk.clone()),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-1".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(
            Some(55),
            Some(500),
            Some(100),
            Some(0),
            Some(100),
            Some(42),
        )),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            latency_ms: Some(320),
            ttft_ms: Some(80),
            http_status: Some(200),
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, std::slice::from_ref(&live)).unwrap(),
        IngestUsageStats {
            inserted: 0,
            upgraded: 1,
            deduped: 0,
        }
    );

    // Lower-precedence ProviderSyncApi arrives afterwards -> ignored (`deduped == 1`).
    let sync_api = UsageEvent {
        event_id: provider_sync_event_id(&dk, 0),
        dedup_key: Some(dk),
        ts_ms: ts,
        provenance: ObservationProvenance {
            source_kind: SourceKind::ProviderSyncApi,
            source_id: "anthropic_usage_api".into(),
            precedence: 1,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            provider_request_id: Some("req-shared-42".into()),
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(
            Some(55),
            Some(500),
            None,
            None,
            None,
            Some(42),
        )),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, &[sync_api]).unwrap(),
        IngestUsageStats {
            inserted: 0,
            upgraded: 0,
            deduped: 1,
        }
    );

    // Retry-recovered LiveTurn (attempt 0 = 429, attempt 1 = 200 with is_retry=true) MUST retain
    // its `dedup_key` so a subsequent HarnessTranscript with the same `dedup_key` deduplicates.
    let retry_dk = "req-retry-recovered-99".to_string();
    let retry_429 = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-rr", 1, 0),
        dedup_key: Some(retry_dk.clone()),
        ts_ms: ts + 100,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-rr".into()),
            turn_seq: Some(1),
            attempt_seq: 0,
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: None,
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 0,
            errors_429: 1,
            requests_429_tracked: 1,
            http_status: Some(429),
            attempt_idx: 0,
            is_retry: false,
            ..Default::default()
        },
    };
    let retry_ok = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-rr", 1, 1),
        dedup_key: Some(retry_dk.clone()),
        ts_ms: ts + 200,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-rr".into()),
            turn_seq: Some(1),
            attempt_seq: 1,
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(Some(50), Some(100), None, None, None, Some(25))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            attempt_idx: 1,
            is_retry: true,
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, &[retry_429, retry_ok]).unwrap(),
        IngestUsageStats {
            inserted: 2,
            upgraded: 0,
            deduped: 0,
        }
    );
    let retry_transcript = UsageEvent {
        event_id: harness_transcript_event_id("claude_code", "ws-a", "/tmp/rr.jsonl", 10),
        dedup_key: Some(retry_dk),
        ts_ms: ts + 200,
        provenance: ObservationProvenance {
            source_kind: SourceKind::HarnessTranscript,
            source_id: "claude_code".into(),
            precedence: 2,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            harness: Some("claude".into()),
            file_path_or_id: Some("/tmp/rr.jsonl".into()),
            line_or_offset: Some(10),
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(Some(50), Some(100), None, None, None, Some(25))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, &[retry_transcript]).unwrap(),
        IngestUsageStats {
            inserted: 0,
            upgraded: 0,
            deduped: 1,
        }
    );

    // Concurrent `ingest_usage` writers racing on identical `dedup_key`s converge cleanly.
    let mut handles = Vec::new();
    for worker_idx in 0..4usize {
        let store_c = store.clone();
        let caller_c = Caller::new(format!("w-{worker_idx}"));
        handles.push(std::thread::spawn(move || {
            let ev_tr = UsageEvent {
                event_id: harness_transcript_event_id("h-conc", "ws-a", "/tmp/conc.jsonl", 1),
                dedup_key: Some("conc-dk-1".into()),
                ts_ms: ts + 500,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::HarnessTranscript,
                    source_id: "h-conc".into(),
                    precedence: 2,
                    host: "ws-a".into(),
                    agent_id: "worker1".into(),
                    file_path_or_id: Some("/tmp/conc.jsonl".into()),
                    line_or_offset: Some(1),
                    ..Default::default()
                },
                target: base_target("anthropic:claude-4-sonnet"),
                tokens: Some(TokenUsage::from_anthropic(Some(10), Some(0), None, None, None, Some(5))),
                cost: None,
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    ..Default::default()
                },
            };
            let ev_live = UsageEvent {
                event_id: live_turn_event_id("ws-a", "sess-conc", 1, 0),
                dedup_key: Some("conc-dk-1".into()),
                ts_ms: ts + 500,
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: 3,
                    host: "ws-a".into(),
                    agent_id: "worker1".into(),
                    session_id: Some("sess-conc".into()),
                    turn_seq: Some(1),
                    attempt_seq: 0,
                    ..Default::default()
                },
                target: base_target("anthropic:claude-4-sonnet"),
                tokens: Some(TokenUsage::from_anthropic(Some(10), Some(0), None, None, None, Some(5))),
                cost: None,
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: 1,
                    requests_429_tracked: 1,
                    ..Default::default()
                },
            };
            let batch = if worker_idx % 2 == 0 { vec![ev_tr] } else { vec![ev_live] };
            ingest_usage(&store_c, &caller_c, &batch).unwrap();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let conc_rows = query_usage_events(&store, ts + 500, Some(ts + 500), None, 20).unwrap();
    assert_eq!(
        conc_rows.iter().filter(|e| e.dedup_key.as_deref() == Some("conc-dk-1")).count(),
        1
    );

    // Indexed `dedup_key` upgrade continues working past 5,000 rows (`> Store` default cap).
    let mut bulk = Vec::with_capacity(5_020);
    for idx in 0..5_020u64 {
        bulk.push(UsageEvent {
            event_id: live_turn_event_id("ws-a", "sess-bulk", idx, 0),
            dedup_key: Some(format!("bulk-dk-{idx}")),
            ts_ms: ts + 1_000 + idx as i64,
            provenance: ObservationProvenance {
                source_kind: SourceKind::HarnessTranscript,
                source_id: "bulk".into(),
                precedence: 2,
                host: "ws-a".into(),
                agent_id: "worker1".into(),
                file_path_or_id: Some("/tmp/bulk.jsonl".into()),
                line_or_offset: Some(idx),
                ..Default::default()
            },
            target: base_target("anthropic:claude-4-sonnet"),
            tokens: Some(TokenUsage::from_anthropic(Some(1), Some(0), None, None, None, Some(1))),
            cost: None,
            outcome: CallOutcome {
                http_attempts: 1,
                completed_turns: 1,
                ..Default::default()
            },
        });
    }
    assert_eq!(ingest_usage(&store, &caller, &bulk).unwrap().inserted, 5_020);
    let upgrade_5015 = UsageEvent {
        event_id: live_turn_event_id("ws-a", "sess-bulk-live", 5015, 0),
        dedup_key: Some("bulk-dk-5015".into()),
        ts_ms: ts + 6_015,
        provenance: ObservationProvenance {
            source_kind: SourceKind::LiveTurn,
            source_id: "live".into(),
            precedence: 3,
            host: "ws-a".into(),
            agent_id: "worker1".into(),
            session_id: Some("sess-bulk-live".into()),
            turn_seq: Some(5015),
            attempt_seq: 0,
            ..Default::default()
        },
        target: base_target("anthropic:claude-4-sonnet"),
        tokens: Some(TokenUsage::from_anthropic(Some(2), Some(0), None, None, None, Some(2))),
        cost: None,
        outcome: CallOutcome {
            http_attempts: 1,
            completed_turns: 1,
            requests_429_tracked: 1,
            ..Default::default()
        },
    };
    assert_eq!(
        ingest_usage(&store, &caller, &[upgrade_5015]).unwrap(),
        IngestUsageStats {
            inserted: 0,
            upgraded: 1,
            deduped: 0,
        }
    );

    let stored = query_usage_events(&store, ts, Some(ts), None, 20).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].provenance.source_kind, SourceKind::LiveTurn);
    assert_eq!(stored[0].event_id, live.event_id);
    assert_eq!(stored[0].outcome.latency_ms, Some(320));
}

#[test]
fn token_normalizers_and_capability_values_preserve_disjoint_counts_and_unavailable() {
    let openai = TokenUsage::from_openai(Some(1_000), Some(400), Some(250), Some(50));
    assert_eq!(openai.input_uncached, Some(600));
    assert_eq!(openai.cache_read, Some(400));
    assert_eq!(openai.total_input(), Some(1_000));
    assert_eq!(openai.output_visible, Some(200));
    assert_eq!(openai.output_thought, Some(50));
    assert_eq!(openai.total_output(), Some(250));
    assert_eq!(openai.total_tokens(), Some(1_250));

    let anthropic =
        TokenUsage::from_anthropic(Some(300), Some(700), Some(120), Some(80), Some(250), Some(90));
    assert_eq!(anthropic.input_uncached, Some(300));
    assert_eq!(anthropic.cache_read, Some(700));
    assert_eq!(anthropic.cache_write_other, Some(50));
    assert_eq!(anthropic.cache_write_total(), Some(250));
    assert_eq!(anthropic.uncached_input(), Some(550));
    assert_eq!(anthropic.total_input(), Some(1_250));
    assert_eq!(anthropic.context_tier_input(), Some(1_250));

    let gemini = TokenUsage::from_gemini(Some(900), Some(200), Some(60), Some(100), Some(40));
    assert_eq!(gemini.input_uncached, Some(700));
    assert_eq!(gemini.uncached_input(), Some(760));
    assert_eq!(gemini.total_input(), Some(960));
    assert_eq!(gemini.total_output(), Some(140));

    let missing_tokens = TokenUsage::default();
    assert_eq!(missing_tokens.total_tokens(), None);
    assert!(!missing_tokens.has_any_tokens());

    let cv_rep = CapabilityValue::reported(42u64, 1000);
    let cv_der =
        CapabilityValue::derived(12.5f64, DerivationKind::UncachedFromTotalMinusCacheRead, 1000);
    let cv_unavail: CapabilityValue<u64> =
        CapabilityValue::unavailable(UnavailableReason::TranscriptOmits429Retries);
    assert_eq!(cv_rep.value(), Some(&42));
    assert_eq!(cv_der.value(), Some(&12.5));
    assert_eq!(cv_unavail.value(), None);
    assert!(cv_unavail.is_unavailable());
    let rep_json = serde_json::to_value(&cv_rep).unwrap();
    assert_eq!(rep_json["origin"], serde_json::json!("reported"));
    let round: CapabilityValue<u64> =
        serde_json::from_value(serde_json::to_value(&cv_unavail).unwrap()).unwrap();
    assert_eq!(round, cv_unavail);
}

#[test]
fn compositional_quota_profiles_and_snapshots_roundtrip_with_stale_guard() {
    let (_dir, store, caller) = open_test_store();
    let ts = 1_760_000_500_000i64;

    let profile = QuotaProfile {
        bucket_key: "anthropic:claude-4-sonnet".into(),
        rollup_group: Some("anthropic:claude-4-sonnet".into()),
        display_name: "Anthropic Claude Sonnet 4".into(),
        pool_kind: QuotaPoolKind::Model,
        sharing_scope: SharingScope::SharedUser,
        stale_after_ms: 900_000,
        updated_ms: ts,
        errors_429_tracked: true,
        constraints: vec![
            QuotaConstraint::RollingBudget {
                id: "5h".into(),
                window_ms: 5 * 3_600_000,
                unit: "pct".into(),
                remaining_fraction: Some(0.72),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: Some(ts + 10_000_000),
                burn_pct_per_hr: Some(5.6),
                eta_to_exhaust_ms: Some(46_000_000),
                scopes_sharing_cap: vec!["claude-sonnet-4".into(), "claude-opus-4".into()],
            },
            QuotaConstraint::RollingBudget {
                id: "7d".into(),
                window_ms: 7 * 86_400_000,
                unit: "pct".into(),
                remaining_fraction: Some(0.91),
                remaining_units: None,
                limit_units: None,
                reset_at_ms: Some(ts + 400_000_000),
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            },
            QuotaConstraint::RateLimit {
                id: "1m_headers".into(),
                window_ms: 60_000,
                source: RateLimitSource::ResponseHeaders,
                retry_after_ms: None,
                axes: vec![
                    RateAxisLimit {
                        unit: "rpm".into(),
                        limit: 200.0,
                        remaining: Some(180.0),
                        reset_at_ms: Some(ts + 45_000),
                        burndown_multiplier: None,
                    },
                    RateAxisLimit {
                        unit: "tpm".into(),
                        limit: 400_000.0,
                        remaining: Some(390_000.0),
                        reset_at_ms: Some(ts + 45_000),
                        burndown_multiplier: Some(1.0),
                    },
                ],
            },
            QuotaConstraint::SharedPoolGuardrail {
                id: "shared_pool".into(),
                window_ms: 60_000,
                require_overload: true,
                endpoint_overloaded: Some(false),
                overload_error_rate: Some(0.01),
                volume_floor_met: Some(true),
                would_trigger: Some(false),
                sample_ts_ms: None,
                clamp_hours: None,
                completeness: GuardrailCompleteness::LocalOnly,
                upstream_lag_ms: None,
                axes: vec![GuardrailAxis {
                    axis: GuardrailAxisKind::WeightedTps,
                    unit: Some("units/s".into()),
                    local_mine: CapabilityValue::reported(12_000.0, ts),
                    account_mine: CapabilityValue::derived(
                        12_000.0,
                        DerivationKind::AccountFallbackToLocalMine,
                        ts,
                    ),
                    pool_total: CapabilityValue::unavailable(
                        UnavailableReason::DynamicSharedQuotaNoStaticCap,
                    ),
                    share: CapabilityValue::unavailable(
                        UnavailableReason::DynamicSharedQuotaNoStaticCap,
                    ),
                    limit_share: Some(0.25),
                    min_floor: Some(5_000.0),
                }],
            },
            QuotaConstraint::CreditBalance {
                id: "usd_balance".into(),
                unit: "usd".into(),
                remaining: Some(42.5),
                limit: Some(100.0),
                spend_window_ms: Some(2_592_000_000),
                reset_at_ms: Some(ts + 2_000_000_000),
            },
            QuotaConstraint::ProvisionedCapacity {
                id: "pt_eu".into(),
                unit_name: "GSU".into(),
                allocated_units: 8.0,
                utilization_pct: Some(61.5),
                overflow_policy: Some(OverflowPolicy::PaygOverage),
            },
            QuotaConstraint::LocalCapacity {
                id: "ollama_local".into(),
                running_requests: Some(2),
                concurrency_limit: Some(4),
                queue_depth: Some(1),
                kv_cache_util_pct: Some(48.0),
                prefix_cache_hit_pct: Some(72.0),
                loaded_vram_bytes: None,
                decode_tok_per_s: Some(85.0),
            },
            QuotaConstraint::Unmetered {
                id: "unmetered".into(),
                reason: UnmeteredReason::LocalHardware,
            },
        ],
        health_signals: Some(PoolHealthSignals {
            errors_429: CapabilityValue::reported(2, ts),
            latency_p50_ms: CapabilityValue::reported(420, ts),
            errors_429_tracked: true,
            overflow_policy: Some(OverflowPolicy::Reject429),
            ..Default::default()
        }),
        ..Default::default()
    };

    let snapshots = vec![
        QuotaSnapshot {
            id: String::new(),
            bucket_key: "anthropic:claude-4-sonnet".into(),
            constraint_id: "5h".into(),
            ts_ms: ts,
            remaining_fraction: Some(0.72),
            errors_429: 2,
            latency_p50_ms: Some(420),
            ..Default::default()
        },
        QuotaSnapshot {
            id: String::new(),
            bucket_key: "anthropic:claude-4-sonnet".into(),
            constraint_id: "7d".into(),
            ts_ms: ts,
            remaining_fraction: Some(0.91),
            ..Default::default()
        },
    ];

    assert_eq!(
        ingest_quota(&store, &caller, std::slice::from_ref(&profile), &snapshots).unwrap(),
        IngestQuotaStats {
            profiles_upserted: 1,
            snapshots_upserted: 2,
        }
    );

    // Older updated_ms profile is rejected by stale guard; identical snapshots remain idempotent.
    let mut older_profile = profile.clone();
    older_profile.updated_ms = ts - 60_000;
    older_profile.display_name = "STALE".into();
    let res2 = ingest_quota(&store, &caller, &[older_profile], &snapshots).unwrap();
    assert_eq!(res2.profiles_upserted, 0);

    let profiles = query_quota_profiles(&store).unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0], profile);
    assert_eq!(profiles[0].constraints.len(), 8);

    let snaps = query_quota_snapshots(&store, Some("anthropic:claude-4-sonnet"), ts, 10).unwrap();
    assert_eq!(snaps.len(), 2);
}

#[test]
fn usage_cursors_persist_in_telemetry_db_and_guard_tail_seek() {
    let (dir, store, caller) = open_test_store();
    ensure_usage_cursor_table(&store).unwrap();

    let log_path = dir.path().join("transcript.jsonl");
    {
        let mut f = std::fs::File::create(&log_path).unwrap();
        writeln!(f, "{{\"ok\":1}}").unwrap();
    }
    let stat = file_stat_full(&log_path).unwrap();
    let key = cursor_key("test_src", &log_path);
    let cursor = UsageSourceCursor {
        key: key.clone(),
        source_id: "test_src".into(),
        path: log_path.to_string_lossy().into_owned(),
        mtime_ms: stat.mtime_ms,
        size_bytes: stat.size_bytes as i64,
        byte_offset: stat.size_bytes as i64,
        processed_count: 1,
        min_ts_ms: 1000,
        max_ts_ms: 1000,
        updated_at_ms: 1000,
        inode: stat.inode,
    };
    let tel = impromptu_telemetry::telemetry_store(&store).unwrap();
    tel.table_put(&caller, &cursor, None, true).unwrap();

    let loaded = load_usage_cursors(&store).unwrap();
    assert_eq!(loaded.get(&key), Some(&cursor));
    assert_eq!(safe_tail_seek_offset(Some(&cursor), Some(stat)), stat.size_bytes);
    assert_eq!(
        safe_tail_seek_offset(
            Some(&cursor),
            Some(FileStat {
                mtime_ms: stat.mtime_ms + 1,
                size_bytes: 2,
                inode: stat.inode,
            })
        ),
        0
    );
    assert_eq!(
        safe_tail_seek_offset(
            Some(&cursor),
            Some(FileStat {
                mtime_ms: stat.mtime_ms + 1,
                size_bytes: stat.size_bytes + 50,
                inode: stat.inode + 1,
            })
        ),
        0
    );
}
