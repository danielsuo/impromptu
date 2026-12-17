use impromptu_store::{open_store_path, Caller, NodePutReq};
use impromptu_telemetry::backfill::{
    backfill_usage_to_store_with_models, cursor_path, load_backfill_cursor, save_backfill_cursor,
    BackfillModelMeta,
};
use impromptu_telemetry::ingest::{TraceUsageSource, UsageBackfillCursor};
use impromptu_telemetry::{
    append_usage_batch, ensure_usage_tables, query_usage_window, UsageQuery, UsageRecord,
};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use tempfile::TempDir;

struct FakeTraceEntry {
    created_at: i64,
    agent_id: String,
    kind: String,
    payload: serde_json::Value,
}

impl TraceUsageSource for FakeTraceEntry {
    fn created_at(&self) -> i64 {
        self.created_at
    }
    fn agent_id(&self) -> &str {
        &self.agent_id
    }
    fn kind(&self) -> &str {
        &self.kind
    }
    fn payload(&self) -> &serde_json::Value {
        &self.payload
    }
}

#[test]
fn cursor_roundtrip_and_missing_defaults() {
    let dir = TempDir::new().unwrap();
    let store_path = dir.path().join("store.db");
    assert_eq!(cursor_path(&store_path), dir.path().join(".usage_backfill_cursor.json"));
    assert_eq!(load_backfill_cursor(&store_path), UsageBackfillCursor::default());

    let cur = UsageBackfillCursor { trace_seq: 42, ..Default::default() };
    save_backfill_cursor(&store_path, &cur).unwrap();
    assert_eq!(load_backfill_cursor(&store_path).trace_seq, 42);

    let alt_path = dir.path().join("custom.db");
    assert_eq!(cursor_path(&alt_path), dir.path().join(".custom.usage_backfill_cursor.json"));
}

#[test]
fn backfill_attributes_models_dedups_and_advances_cursor() {
    let dir = TempDir::new().unwrap();
    let store_path = dir.path().join("store.db");
    let store = open_store_path(&store_path).unwrap();
    ensure_usage_tables(&store).unwrap();
    let caller = Caller::new("human:owner");
    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("agent:alpha".into()),
                tags: vec!["actor".into(), "agent".into()],
                body: json!({ "spec": { "model": "cloud_a:gemini-2.5-pro" }, "meta": {} }),
                ..Default::default()
            },
        )
        .unwrap();

    let base_ts = 1_764_640_000_000i64;
    // Existing row at base_ts should deduplicate identical trace sample, while collector_1m must not suppress it.
    append_usage_batch(
        &store,
        &caller,
        &[
            UsageRecord {
                id: "existing-1".into(),
                ts_ms: base_ts,
                agent_id: "alpha".into(),
                provider: "cloud_a".into(),
                endpoint: "canary".into(),
                bucket_key: "canary:pro".into(),
                model: "cloud_a:gemini-2.5-pro".into(),
                requests: 1,
                tokens_in: 100,
                tokens_cached: 0,
                tokens_cache_write: 0,
                tokens_out: 25,
                tokens_thought: 0,
                weighted_units: None,
                billed_usd: None,
                shadow_usd: None,
                latency_ms: None,
                http_status: None,
                errors_429: 0,
                source: "trace".into(),
            },
            UsageRecord {
                id: "collector_1m:row".into(),
                ts_ms: base_ts + 2_000,
                agent_id: "alpha".into(),
                provider: "cloud_a".into(),
                endpoint: "canary".into(),
                bucket_key: "canary:pro".into(),
                model: "cloud_a:gemini-2.5-pro".into(),
                requests: 1,
                tokens_in: 300,
                tokens_cached: 0,
                tokens_cache_write: 0,
                tokens_out: 75,
                tokens_thought: 0,
                weighted_units: None,
                billed_usd: None,
                shadow_usd: None,
                latency_ms: None,
                http_status: None,
                errors_429: 0,
                source: "collector_1m".into(),
            },
        ],
    )
    .unwrap();

    let traces = vec![
        (
            1,
            FakeTraceEntry {
                created_at: base_ts + 500,
                agent_id: "alpha".into(),
                kind: "step.done".into(),
                payload: json!({
                    "tokens_in": 100,
                    "tokens_out": 25,
                }),
            },
        ),
        (
            2,
            FakeTraceEntry {
                created_at: base_ts + 2_500,
                agent_id: "alpha".into(),
                kind: "step.done".into(),
                payload: json!({
                    "tokens_in": 300,
                    "tokens_out": 75,
                    "cost_usd": 0.42,
                    "cost_source": "corp_internal",
                }),
            },
        ),
    ];

    // Also drop a telemetry.jsonl row to exercise incremental file offset tracking.
    let tel_path = dir.path().join("telemetry.jsonl");
    fs::write(
        &tel_path,
        format!(
            "{}\n",
            json!({
                "kind": "step.done",
                "ts_ms": base_ts + 5_000,
                "agent": "alpha",
                "model": "gemini-2.5-pro",
                "tokens_in": 500,
                "tokens_out": 90,
                "cost_usd": 0.15,
                "cost_source": "billed",
            })
        ),
    )
    .unwrap();

    let mut models = HashMap::new();
    models.insert(
        "gemini-2.5-pro".into(),
        BackfillModelMeta {
            provider: "cloud_a".into(),
            endpoint: "canary".into(),
            bucket_key: "canary:pro".into(),
        },
    );

    let inserted = backfill_usage_to_store_with_models(&store, &store_path, &traces, &models).unwrap();
    assert_eq!(inserted, 2, "expected 1 trace + 1 telemetry row (duplicate skipped, collector_1m ignored)");

    let rows = query_usage_window(&store, &UsageQuery::default()).unwrap();
    let trace_row = rows.iter().find(|r| r.tokens_in == 300 && r.source != "collector_1m").unwrap();
    assert_eq!(trace_row.provider, "cloud_a");
    assert_eq!(trace_row.endpoint, "canary");
    assert_eq!(trace_row.bucket_key, "canary:pro");
    assert_eq!(trace_row.shadow_usd, Some(0.42));
    assert_eq!(trace_row.billed_usd, None);

    let tel_row = rows.iter().find(|r| r.tokens_in == 500).unwrap();
    assert_eq!(tel_row.billed_usd, Some(0.15));
    assert_eq!(tel_row.shadow_usd, None);

    let cur = load_backfill_cursor(&store_path);
    assert_eq!(cur.trace_seq, 2);

    // Re-running with same traces/file must insert 0 rows.
    let second = backfill_usage_to_store_with_models(&store, &store_path, &traces, &models).unwrap();
    assert_eq!(second, 0);
}
