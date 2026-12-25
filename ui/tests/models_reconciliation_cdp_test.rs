//! End-to-end Chrome CDP reconciliation, CLS stability, and live SSE refresh
//! suite for the canonical Workbench `Quota` (`/?view=quota`) and `Guardrails`
//! (`/?view=guardrails`) surfaces, seeded strictly via `Store`.

mod common;

use common::{run_cdp_python_script_exclusive, upsert_agent, with_tape_plugin, Ui};
use impromptu_models::{ensure_model_tables, model_from_json, upsert_models_for_provider};
use impromptu_telemetry::{
    ingest_quota, CapabilityValue, GuardrailAxis, GuardrailAxisKind, QuotaConstraint,
    QuotaPoolKind, QuotaProfile, QuotaSnapshot, SharingScope,
};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{
    ensure_usage_events_tables, ingest_usage, CallOutcome, ModelTargetRef, ObservationProvenance,
    SourceKind, TokenUsage, UsageEvent,
};
use impromptu_ui::ServerConfig;
use serde_json::json;
use std::path::Path;

fn with_workbench_models_assets(cfg: ServerConfig) -> ServerConfig {
    with_tape_plugin(cfg).with_embedded_plugin_assets([
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "models",
            assets: impromptu_models::EMBEDDED_UI_ASSETS,
        },
    ])
}

fn seed_reconciliation_store(store: &Store, _db: &Path, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_events_tables(store).unwrap();
    let caller = Caller::new("wave-5d-cdp");

    upsert_agent(
        store,
        "agent_alpha",
        "worker",
        Some("task-5d-a"),
        Some(json!({"model": "slot1-pro-high"})),
        Some(json!({"runtime_model": "slot1-pro-high"})),
    );
    upsert_agent(
        store,
        "agent_beta",
        "worker",
        Some("task-5d-b"),
        Some(json!({"model": "slot2-backup-xhigh"})),
        Some(json!({"runtime_model": "slot2-backup-xhigh"})),
    );

    // Multi-bucket pools for `slot1-pro-high`:
    // - pool-a: steady downward slope on unaligned timestamps
    // - pool-b: sharp reset drop (0.20 -> 0.92) so `[data-mdet-qplot]` emits multi-segment M paths
    // - pool-iso: isolated singleton sample so `<circle>` marker renders cleanly
    let seed_profiles = vec![
        QuotaProfile {
            bucket_key: "primary:prod:pool-a".into(),
            provider: "primary".into(),
            surface: "primary:prod".into(),
            bucket_id: "pool-a".into(),
            display_name: "Primary Prod Pool A".into(),
            pool_kind: QuotaPoolKind::Slot,
            sharing_scope: SharingScope::SharedUser,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "20h".into(),
                window_ms: 72_000_000,
                unit: "units".into(),
                remaining_fraction: Some(0.60),
                remaining_units: Some(600.0),
                limit_units: Some(1000.0),
                reset_at_ms: Some(now_ms + 3_600_000),
                burn_pct_per_hr: Some(12.0),
                eta_to_exhaust_ms: Some(5 * 3_600_000),
                scopes_sharing_cap: vec![],
            }],
            errors_429_tracked: true,
            meta: Some(json!({
                "shared_model_count": 2,
                "est_weighted_units_1h": 14.5,
                "est_weighted_units_24h": 92.0,
                "burn_window_label": "1h",
                "aggregate_reqs_1h": 1000.0,
                "aggregate_rpm": 16.67,
                "aggregate_capacity_429_1h": 100.0,
                "aggregate_capacity_429_pct": 10.0,
                "aggregate_user_quota_429_1h": 50.0,
                "aggregate_user_quota_429_pct": 5.0,
                "aggregate_errors_5xx_1h": 150.0,
                "aggregate_errors_5xx_pct": 15.0
            })),
            updated_ms: now_ms,
            ..Default::default()
        },
        QuotaProfile {
            bucket_key: "primary:edge:pool-b".into(),
            provider: "primary".into(),
            surface: "primary:edge".into(),
            bucket_id: "pool-b".into(),
            display_name: "Primary Edge Pool B".into(),
            sharing_scope: SharingScope::Isolated,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "20h".into(),
                window_ms: 72_000_000,
                unit: "units".into(),
                remaining_fraction: Some(0.88),
                remaining_units: Some(440.0),
                limit_units: Some(500.0),
                reset_at_ms: Some(now_ms + 3_600_000),
                burn_pct_per_hr: Some(2.4),
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            meta: Some(json!({ "shared_model_count": 1, "burn_window_label": "1h" })),
            updated_ms: now_ms,
            ..Default::default()
        },
        QuotaProfile {
            bucket_key: "primary:iso:pool-c".into(),
            provider: "primary".into(),
            surface: "primary:iso".into(),
            bucket_id: "pool-c".into(),
            display_name: "Primary Iso Singleton".into(),
            sharing_scope: SharingScope::Isolated,
            constraints: vec![QuotaConstraint::RollingBudget {
                id: "20h".into(),
                window_ms: 72_000_000,
                unit: "REQ".into(),
                remaining_fraction: Some(0.77),
                remaining_units: Some(154.0),
                limit_units: Some(200.0),
                reset_at_ms: Some(now_ms + 3_600_000),
                burn_pct_per_hr: None,
                eta_to_exhaust_ms: None,
                scopes_sharing_cap: vec![],
            }],
            meta: Some(json!({ "shared_model_count": 1 })),
            updated_ms: now_ms,
            ..Default::default()
        },
    ];
    let seed_snaps: Vec<QuotaSnapshot> = [
        ("primary:prod:pool-a", 35i64, 0.72),
        ("primary:prod:pool-a", 25, 0.68),
        ("primary:prod:pool-a", 15, 0.64),
        ("primary:prod:pool-a", 5, 0.60),
        ("primary:edge:pool-b", 32, 0.25),
        ("primary:edge:pool-b", 22, 0.20),
        ("primary:edge:pool-b", 12, 0.92),
        ("primary:edge:pool-b", 2, 0.88),
        ("primary:iso:pool-c", 18, 0.77),
    ]
    .into_iter()
    .map(|(bk, mins_ago, rf)| QuotaSnapshot {
        bucket_key: bk.into(),
        constraint_id: "20h".into(),
        ts_ms: now_ms - mins_ago * 60_000,
        remaining_fraction: Some(rf),
        reset_at_ms: Some(now_ms + 3_600_000),
        ..Default::default()
    })
    .collect();
    ingest_quota(store, &caller, &seed_profiles, &seed_snaps).unwrap();

    // Store trace records for `slot1-pro-high` across two agents and four age buckets:
    // - t-5m: 2 reqs (`agent_alpha`, 1 x 429) -> 15m = 2 (0.13 req/min, NOT w1h/15)
    // - t-30m: 4 reqs (`2` `agent_alpha`, `2` `agent_beta`) -> 1h = 6
    // - t-3h: 6 reqs (`agent_beta`) -> 6h = 12
    // - t-48h: 10 reqs (`agent_alpha`) -> all = 22 (`agent_alpha` = 14, `agent_beta` = 8)
    let mut traces = Vec::new();
    let mut seq = 0u64;
    for (dt_ms, agent, count, errs_429) in [
        (5 * 60_000i64, "agent_alpha", 2usize, 1u64),
        (30 * 60_000, "agent_alpha", 2, 0),
        (30 * 60_000, "agent_beta", 2, 0),
        (3 * 3_600_000, "agent_beta", 6, 0),
        (48 * 3_600_000, "agent_alpha", 10, 0),
    ] {
        for i in 0..count {
            seq += 1;
            let e429 = if i == 0 { errs_429 } else { 0 };
            traces.push(UsageEvent {
                event_id: format!("cdp-reconcile-{seq}"),
                dedup_key: None,
                ts_ms: now_ms - dt_ms + (i as i64 * 15),
                provenance: ObservationProvenance {
                    source_kind: SourceKind::LiveTurn,
                    source_id: "live".into(),
                    precedence: SourceKind::LiveTurn.default_precedence(),
                    host: "local".into(),
                    agent_id: agent.into(),
                    ..Default::default()
                },
                target: ModelTargetRef {
                    provider: "primary".into(),
                    endpoint: "primary:prod".into(),
                    bucket_key: "primary:prod:pool-a".into(),
                    model: "slot1-pro-high".into(),
                    ..Default::default()
                },
                tokens: Some(TokenUsage {
                    input_uncached: Some(600),
                    cache_read: Some(400),
                    output_visible: Some(200),
                    output_thought: Some(100),
                    ..Default::default()
                }),
                cost: None,
                outcome: CallOutcome {
                    http_attempts: 1,
                    completed_turns: u64::from(e429 == 0),
                    errors_429: e429,
                    requests_429_tracked: 1,
                    ..Default::default()
                },
            });
        }
    }
    ingest_usage(store, &caller, &traces).unwrap();

    // Models:
    // - Slot 1 has 2 non-zero variants (`slot1-pro-high` trace-backed + `slot1-pro-medium` collector-only)
    // - Slot 2 has 1 collector-only model with `errors_429_tracked: false` and 100% 5xx outage
    // - `out-of-cfg-model` has `in_config: false` for testing `[data-mobs-out-of-filter]`
    let m_slot1_high = model_from_json(&json!({
        "id": "slot1-pro-high",
        "display_name": "Slot 1 Pro High",
        "provider": "primary",
        "surface": "primary:prod",
        "bucket_id": "pool-a",
        "status": "live",
        "available": true,
        "meta": {
            "bucket_key": "primary:prod:pool-a",
            "buckets": ["primary:prod:pool-a", "primary:edge:pool-b", "primary:iso:pool-c"],
            "in_config": true,
            "slot_family": "slot1",
            "slot_label": "Slot 1 · Pro",
            "slot_tier": "Pro",
            "serving_path": "/pool/slot-1",
            "aggregate_reqs_1h": 1000.0,
            "aggregate_rpm": 16.67,
            "aggregate_capacity_429_1h": 100.0,
            "aggregate_capacity_429_pct": 10.0,
            "aggregate_user_quota_429_1h": 50.0,
            "aggregate_user_quota_429_pct": 5.0,
            "aggregate_errors_5xx_1h": 150.0,
            "aggregate_errors_5xx_pct": 15.0,
            "aggregate_samples": [{
                "surface": "primary:prod",
                "reqs_1h": 1000.0,
                "rpm": 16.67,
                "capacity_429_1h": 100.0,
                "capacity_429_pct": 10.0,
                "user_quota_429_1h": 50.0,
                "user_quota_429_pct": 5.0,
                "errors_5xx_1h": 150.0,
                "errors_5xx_pct": 15.0
            }],
            "my_usage": {
                "source": "store",
                "w1h": { "requests": 6, "rpm": 0.10, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 6000, "tokens_cached": 2400, "tokens_out": 1200, "tokens_thought": 600, "total_tokens": 7800, "est_weighted_units": 14.5 },
                "w24h": { "requests": 12, "rpm": 0.008, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 12000, "tokens_cached": 4800, "tokens_out": 2400, "tokens_thought": 1200, "total_tokens": 15600, "est_weighted_units": 92.0 },
                "wall": { "requests": 22, "rpm": null, "errors_429": 1, "errors_429_tracked": true, "tokens_in": 22000, "tokens_cached": 8800, "tokens_out": 4400, "tokens_thought": 2200, "total_tokens": 28600 },
                "endpoints": {
                    "primary:prod": {
                        "endpoint_label": "primary:prod",
                        "w1h": { "requests": 6, "rpm": 0.10, "errors_429": 1, "errors_429_tracked": true },
                        "w24h": { "requests": 12, "rpm": 0.008, "errors_429": 1, "errors_429_tracked": true },
                        "wall": { "requests": 22, "rpm": null, "errors_429": 1, "errors_429_tracked": true }
                    }
                }
            }
        }
    }))
    .unwrap();

    let m_slot1_med = model_from_json(&json!({
        "id": "slot1-pro-medium",
        "display_name": "Slot 1 Pro Medium",
        "provider": "primary",
        "surface": "primary:prod",
        "bucket_id": "pool-a",
        "status": "live",
        "available": true,
        "meta": {
            "bucket_key": "primary:prod:pool-a",
            "in_config": true,
            "slot_family": "slot1",
            "slot_label": "Slot 1 · Pro",
            "slot_tier": "Pro",
            "serving_path": "/pool/slot-1",
            "aggregate_reqs_1h": 200.0,
            "aggregate_rpm": 3.33,
            "aggregate_samples": [{
                "surface": "primary:prod",
                "reqs_1h": 200.0,
                "rpm": 3.33,
                "capacity_429_1h": 0.0,
                "capacity_429_pct": 0.0,
                "user_quota_429_1h": 0.0,
                "user_quota_429_pct": 0.0,
                "errors_5xx_1h": 0.0,
                "errors_5xx_pct": 0.0
            }],
            "my_usage": {
                "source": "collector",
                "w1h": { "requests": 4, "rpm": 0.07, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 4000, "tokens_cached": 0, "tokens_out": 800, "tokens_thought": 0, "total_tokens": 4800 },
                "w24h": { "requests": 8, "rpm": 0.006, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 8000, "tokens_cached": 0, "tokens_out": 1600, "tokens_thought": 0, "total_tokens": 9600 },
                "wall": { "requests": 8, "rpm": null, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 8000, "tokens_cached": 0, "tokens_out": 1600, "tokens_thought": 0, "total_tokens": 9600 },
                "endpoints": {
                    "primary:prod": {
                        "endpoint_label": "primary:prod",
                        "w1h": { "requests": 4, "rpm": 0.07, "errors_429": 0, "errors_429_tracked": false },
                        "w24h": { "requests": 8, "rpm": 0.006, "errors_429": 0, "errors_429_tracked": false }
                    }
                }
            }
        }
    }))
    .unwrap();

    let m_slot2 = model_from_json(&json!({
        "id": "slot2-backup-xhigh",
        "display_name": "Slot 2 Backup XHigh",
        "provider": "primary",
        "surface": "primary:prod",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": {
            "in_config": true,
            "metering": "NO_LIMIT",
            "slot_family": "slot2",
            "slot_label": "Slot 2 · Backup",
            "slot_tier": "Backup",
            "serving_path": "/pool/slot-2",
            "aggregate_reqs_1h": 500.0,
            "aggregate_rpm": 8.33,
            "aggregate_errors_5xx_1h": 500.0,
            "aggregate_errors_5xx_pct": 100.0,
            "aggregate_samples": [{
                "surface": "primary:prod",
                "reqs_1h": 500.0,
                "rpm": 8.33,
                "capacity_429_1h": 0.0,
                "capacity_429_pct": 0.0,
                "user_quota_429_1h": 0.0,
                "user_quota_429_pct": 0.0,
                "errors_5xx_1h": 500.0,
                "errors_5xx_pct": 100.0
            }],
            "my_usage": {
                "source": "collector",
                "w1h": { "requests": 60, "rpm": 1.0, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 6000, "tokens_cached": 1000, "tokens_out": 1200, "tokens_thought": 0, "total_tokens": 7200 },
                "w24h": { "requests": 180, "rpm": 0.125, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 18000, "tokens_cached": 3000, "tokens_out": 3600, "tokens_thought": 0, "total_tokens": 21600 },
                "wall": { "requests": 180, "rpm": null, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 18000, "tokens_cached": 3000, "tokens_out": 3600, "tokens_thought": 0, "total_tokens": 21600 },
                "endpoints": {
                    "primary:prod": {
                        "endpoint_label": "primary:prod",
                        "w1h": { "requests": 60, "rpm": 1.0, "errors_429": 0, "errors_429_tracked": false },
                        "w24h": { "requests": 180, "rpm": 0.125, "errors_429": 0, "errors_429_tracked": false }
                    }
                }
            }
        }
    }))
    .unwrap();

    let m_out = model_from_json(&json!({
        "id": "out-of-cfg-model",
        "display_name": "Out Of Config Model",
        "provider": "secondary",
        "surface": "secondary:edge",
        "status": "live",
        "available": true,
        "meta": {
            "in_config": false,
            "my_usage": {
                "source": "collector",
                "w1h": { "requests": 1, "rpm": 0.02, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 500, "tokens_cached": 0, "tokens_out": 100, "tokens_thought": 0, "total_tokens": 600 },
                "w24h": { "requests": 4, "rpm": 0.003, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 2000, "tokens_cached": 0, "tokens_out": 400, "tokens_thought": 0, "total_tokens": 2400 },
                "wall": { "requests": 4, "rpm": null, "errors_429": 0, "errors_429_tracked": false, "tokens_in": 2000, "tokens_cached": 0, "tokens_out": 400, "tokens_thought": 0, "total_tokens": 2400 },
                "endpoints": {
                    "secondary:edge": {
                        "endpoint_label": "secondary:edge",
                        "w1h": { "requests": 1, "rpm": 0.02, "errors_429": 0, "errors_429_tracked": false },
                        "w24h": { "requests": 4, "rpm": 0.003, "errors_429": 0, "errors_429_tracked": false }
                    }
                }
            }
        }
    }))
    .unwrap();

    upsert_models_for_provider(
        store,
        &caller,
        "primary",
        &[m_slot1_high, m_slot1_med, m_slot2],
        now_ms,
    )
    .unwrap();
    upsert_models_for_provider(store, &caller, "secondary", &[m_out], now_ms).unwrap();
}

#[tokio::test]
async fn models_reconciliation_workbench_quota_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "wave_5d_reconcile_cdp.db",
        |store, db| seed_reconciliation_store(store, db, store.now_ms()),
        |cfg: ServerConfig| {
            let mut cfg = with_workbench_models_assets(cfg);
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let api_models = u.req("GET", "/api/usage/series?window=24h", None, 200).await;
    assert_eq!(
        api_models["mine_usage_summary"]["w1h"]["requests"].as_u64(),
        Some(71)
    );
    assert_eq!(
        api_models["mine_usage_summary"]["w24h"]["requests"].as_u64(),
        Some(204)
    );
    let api_ep_scoped = u
        .req(
            "GET",
            "/api/usage/series?window=24h&endpoint=secondary:edge",
            None,
            200,
        )
        .await;
    assert_eq!(
        api_ep_scoped["mine_usage_summary"]["w1h"]["requests"].as_u64(),
        Some(1)
    );
    assert_eq!(
        api_ep_scoped["mine_usage_summary"]["w24h"]["requests"].as_u64(),
        Some(4)
    );
    assert_eq!(
        api_ep_scoped["slot_rollups"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|s| s["mine_24h"]["requests"].as_u64().unwrap_or(0) > 0)
            .count(),
        0,
        "secondary:edge endpoint scope must yield 0 non-zero slot1/slot2 primary:prod rollups"
    );
    let api_15m = u
        .req(
            "GET",
            "/api/usage/series?window=15m&model=slot1-pro-high",
            None,
            200,
        )
        .await;
    assert_eq!(api_15m["usage_summary"]["requests"].as_u64(), Some(2));

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

base_url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

FIND_VIEW_JS = """(() => {
    const findDeep = (root, sel) => {
        const hit = root.querySelector?.(sel);
        if (hit) return hit;
        for (const el of root.querySelectorAll?.('*') || []) {
            if (el.shadowRoot) {
                const sub = findDeep(el.shadowRoot, sel);
                if (sub) return sub;
            }
        }
        return null;
    };
    const v = findDeep(document, 'imp-models-quota-view');
    if (!v) return null;
    const sr = v.shadowRoot || v;
    const content = sr.querySelector('[data-part="content"]');
    return {
        state: v.dataset.state || '',
        hidden: Boolean(content?.hidden),
        text: (sr.textContent || '').replace(/\\s+/g, ' ').trim(),
    };
})()"""

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={prof}",
        "--window-size=1440,900", "about:blank",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    try:
        ws_url = None
        for _ in range(100):
            pf = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(pf):
                port = open(pf).read().splitlines()[0].strip()
                try:
                    tabs = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=1).read())
                    pages = [t for t in tabs if t.get("type") == "page"]
                    if pages:
                        ws_url = pages[0]["webSocketDebuggerUrl"]
                        break
                except Exception:
                    pass
            time.sleep(0.05)
        assert ws_url, "Chrome CDP not ready"

        async def run():
            errors = []
            async with websockets.connect(ws_url, max_size=2**23) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        meth = msg.get("method")
                        if meth == "Runtime.exceptionThrown":
                            errors.append(f"exc:{msg['params']}")
                        elif meth == "Runtime.consoleAPICalled" and msg["params"].get("type") == "error":
                            errors.append(f"console:{msg['params'].get('args')}")
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                async def ev(expr):
                    r = await asyncio.wait_for(
                        call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}),
                        timeout=10.0,
                    )
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                async def wait_for(expr, msg, timeout_s=8.0):
                    deadline = time.monotonic() + timeout_s
                    last = None
                    while time.monotonic() < deadline:
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.05)
                    href = await ev("location.href")
                    raise AssertionError(f"{msg} (last={last!r}, href={href!r})")

                await call("Runtime.enable")
                await call("Page.enable")

                # 1. Canonical `/?view=quota` renders seeded pools and models at `/` without `layout=mvp`.
                await call("Page.navigate", {"url": f"{base_url}/?view=quota"})
                snap = await wait_for(
                    f"(() => {{ const s = {FIND_VIEW_JS}; return s && !s.hidden && s.text.includes('Primary Prod Pool A') ? s : null; }})()",
                    "canonical /?view=quota did not render seeded Primary Prod Pool A",
                )
                assert "layout=" not in (await ev("location.href")), await ev("location.href")
                assert "Primary Prod Pool A" in snap["text"]

                # 2. Stale `/?layout=mvp&view=quota&tab=slots&window=1h#s1` strips `layout=mvp` and
                # elides redundant default `view=quota` via replaceState (this fixture mounts only
                # workbench `settings` [1000] and models `quota` [50]; specs/workbench.md §7.3 #2-#3).
                await call("Page.navigate", {"url": f"{base_url}/?layout=mvp&view=quota&tab=slots&window=1h#s1"})
                await wait_for(
                    f"(() => {{ const s = {FIND_VIEW_JS}; const p = window.__impWorkbench?.params?.value; return s && location.pathname === '/' && location.search === '?tab=slots&window=1h' && location.hash === '#s1' && p?.view === 'quota' && p?.tab === 'slots' && p?.window === '1h'; }})()",
                    "stale ?layout=mvp deep link did not canonicalize",
                )

                # 3. `/guardrails` redirects to `/?view=guardrails` (no `layout=mvp`) and normalizes to quota/slots.
                await call("Page.navigate", {"url": f"{base_url}/guardrails"})
                await wait_for(
                    "location.pathname === '/' && !location.search.includes('layout=') && window.__impWorkbench?.params?.value?.view === 'quota' && window.__impWorkbench?.params?.value?.tab === 'slots'",
                    "/guardrails did not normalize to canonical /?view=quota&tab=slots",
                )

                # 4. Responsive viewports (desktop, tablet, mobile) render with zero horizontal overflow.
                for vw, vh, mob in [(1440, 900, False), (1024, 768, False), (390, 844, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 2, "mobile": mob,
                    })
                    await call("Page.navigate", {"url": f"{base_url}/?view=quota"})
                    await wait_for(
                        f"(() => {{ const s = {FIND_VIEW_JS}; return s && !s.hidden; }})()",
                        f"quota view missing at {vw}x{vh}",
                    )
                    await asyncio.sleep(0.2)
                    overflow = int(await ev("Math.max(0, document.documentElement.scrollWidth - window.innerWidth)"))
                    assert overflow == 0, f"horizontal overflow {overflow}px at {vw}x{vh}"

                assert not errors, f"unexpected console/page errors: {errors}"
                print(json.dumps({"ok": True, "errors": 0}))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&base_url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "models_reconciliation_workbench_quota_cdp failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[tokio::test]
async fn models_workbench_dark_cls_and_sse_stability_cdp() {
    let (_dir, db, store) = common::open_store("models_workbench_dark_cls_stability.db");
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    seed_reconciliation_store(&store, &db, now_ms);

    let mut bulk_models = Vec::new();
    for i in 0..250usize {
        let id = format!("cls-model-{i:03}");
        let m = model_from_json(&json!({
            "id": id,
            "display_name": id,
            "provider": "primary",
            "surface": "primary:prod",
            "bucket_id": if i % 2 == 0 { "pool-a" } else { "pool-b" },
            "status": if i % 11 == 0 { "degraded" } else { "live" },
            "available": true,
            "meta": {
                "bucket_key": if i % 2 == 0 { "primary:prod:pool-a" } else { "primary:edge:pool-b" },
                "usage_summary": {
                    "source": "collector",
                    "w1h": { "requests": (i % 15) + 1, "rpm": ((i % 15) as f64) / 60.0, "tokens_in": 1200, "tokens_out": 300, "total_tokens": 1500 },
                    "w24h": { "requests": ((i % 25) + 1) * 4, "rpm": 0.05, "tokens_in": 4800, "tokens_out": 1200, "total_tokens": 6000 }
                }
            }
        }))
        .unwrap();
        bulk_models.push(m);
    }
    upsert_models_for_provider(&store, &caller, "primary", &bulk_models, now_ms).unwrap();

    let tmp = tempfile::tempdir().unwrap();
    let tick_file = tmp.path().join("sse_tick.txt");
    let tick_bg = tick_file.clone();
    let store_bg = store.clone();
    let bg = tokio::spawn(async move {
        let caller = impromptu_store::human_caller();
        for _ in 0..2400 {
            if std::fs::read_to_string(&tick_bg)
                .ok()
                .as_deref()
                .map(str::trim)
                == Some("go")
            {
                for tick in 1..=3i64 {
                    let ts = store_bg.now_ms();
                    ingest_quota(
                        &store_bg,
                        &caller,
                        &[QuotaProfile {
                            bucket_key: "primary:prod:pool-a".into(),
                            provider: "primary".into(),
                            surface: "primary:prod".into(),
                            bucket_id: "pool-a".into(),
                            display_name: "Primary Prod Pool A".into(),
                            pool_kind: QuotaPoolKind::Slot,
                            sharing_scope: SharingScope::SharedUser,
                            constraints: vec![QuotaConstraint::RollingBudget {
                                id: "5h".into(),
                                window_ms: 18_000_000,
                                unit: "req".into(),
                                remaining_fraction: Some(0.70 - (tick as f64) * 0.05),
                                remaining_units: Some(700.0 - (tick as f64) * 50.0),
                                limit_units: Some(1000.0),
                                reset_at_ms: Some(ts + 3_600_000),
                                burn_pct_per_hr: Some(4.0 + tick as f64),
                                eta_to_exhaust_ms: None,
                                scopes_sharing_cap: vec![],
                            }],
                            updated_ms: ts,
                            ..Default::default()
                        }],
                        &[],
                    )
                    .unwrap();
                    store_bg
                        .emit_event(
                            &caller,
                            impromptu_models::QUOTA_UPDATED_EVENT,
                            impromptu_models::QUOTA_EVENT_TARGET,
                            Some(json!({ "tick": tick, "ts_ms": ts })),
                        )
                        .unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                }
                let _ = std::fs::write(&tick_bg, "done");
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    });

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let mut cfg = with_workbench_models_assets(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}", srv.addr());
    let tick_arg = tick_file.display().to_string();

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

local_url, tick_file = sys.argv[1], sys.argv[2]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

READY_JS = """(() => {
    const findDeep = (root, sel) => {
        const hit = root.querySelector?.(sel);
        if (hit) return hit;
        for (const el of root.querySelectorAll?.('*') || []) {
            if (el.shadowRoot) {
                const sub = findDeep(el.shadowRoot, sel);
                if (sub) return sub;
            }
        }
        return null;
    };
    const v = findDeep(document, 'imp-models-quota-view');
    if (!v) return false;
    const sr = v.shadowRoot || v;
    const content = sr.querySelector('[data-part="content"]');
    return Boolean(content && !content.hidden && (sr.textContent || '').includes('Primary Prod Pool A'));
})()"""

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={prof}",
        "--window-size=1440,900", "about:blank",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    try:
        ws_url = None
        for _ in range(100):
            pf = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(pf):
                port = open(pf).read().splitlines()[0].strip()
                try:
                    tabs = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=1).read())
                    pages = [t for t in tabs if t.get("type") == "page"]
                    if pages:
                        ws_url = pages[0]["webSocketDebuggerUrl"]
                        break
                except Exception:
                    pass
            time.sleep(0.05)
        assert ws_url, "Chrome CDP not ready"

        async def run():
            errors = []
            async with websockets.connect(ws_url, max_size=2**23) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        meth = msg.get("method")
                        if meth == "Runtime.exceptionThrown":
                            errors.append(f"exc:{msg['params']}")
                        elif meth == "Runtime.consoleAPICalled" and msg["params"].get("type") == "error":
                            errors.append(f"console:{msg['params'].get('args')}")
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                async def ev(expr):
                    r = await asyncio.wait_for(
                        call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}),
                        timeout=10.0,
                    )
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-color-scheme", "value": "dark"}],
                })
                await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
                    window.__cls = 0;
                    new PerformanceObserver((list) => {
                        for (const e of list.getEntries()) {
                            if (!e.hadRecentInput) window.__cls += e.value;
                        }
                    }).observe({ type: 'layout-shift', buffered: true });
                """})

                for label, vw, vh in [("desktop_dark", 1440, 900), ("tablet_dark", 1024, 768)]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False,
                    })
                    await call("Page.navigate", {"url": f"{local_url}/?view=quota"})
                    ready = False
                    for _ in range(100):
                        if await ev(READY_JS):
                            ready = True
                            break
                        await asyncio.sleep(0.05)
                    assert ready, f"{label}: /?view=quota did not reach ready state"
                    await asyncio.sleep(0.3)
                    render_cls = float(await ev("Number(window.__cls.toFixed(5))"))
                    overflow = int(await ev("Math.max(0, document.documentElement.scrollWidth - window.innerWidth)"))
                    dark_ok = await ev("window.matchMedia('(prefers-color-scheme: dark)').matches && getComputedStyle(document.documentElement).colorScheme.includes('dark')")
                    assert dark_ok, f"{label}: expected dark color-scheme active"
                    assert overflow == 0, f"{label}: horizontal overflow {overflow}px"
                    assert render_cls <= 0.02, f"{label}: initial render CLS {render_cls} > 0.02"

                    # Switch views via canonical Workbench without layout shift or ?layout=mvp.
                    await ev("window.__cls = 0; window.__impWorkbench.navigateView('settings');")
                    await asyncio.sleep(0.25)
                    assert await ev("location.search") == "?view=settings"
                    await ev("window.__impWorkbench.navigateView('quota');")
                    await asyncio.sleep(0.25)
                    assert await ev("location.pathname") == "/" and "layout=" not in (await ev("location.search"))
                    switch_cls = float(await ev("Number(window.__cls.toFixed(5))"))
                    assert switch_cls <= 0.02, f"{label}: view switch CLS {switch_cls} > 0.02"

                # Live Store SSE ticks must not cause layout shift.
                await ev("window.__cls = 0")
                open(tick_file, "w").write("go")
                for _ in range(100):
                    if open(tick_file).read().strip() == "done":
                        break
                    await asyncio.sleep(0.05)
                assert open(tick_file).read().strip() == "done", "live SSE tick task did not complete"
                await asyncio.sleep(0.35)
                sse_cls = float(await ev("Number(window.__cls.toFixed(5))"))
                assert sse_cls <= 0.02, f"live SSE CLS {sse_cls} > 0.02"
                assert not errors, f"unexpected errors: {errors}"
                print(json.dumps({
                    "render_cls": render_cls,
                    "switch_cls": switch_cls,
                    "sse_cls": sse_cls,
                    "errors": 0,
                }))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&local_url, &tick_arg]).await else {
        bg.abort();
        srv.shutdown().await;
        return;
    };
    let _ = bg.await;
    srv.shutdown().await;
    println!(
        "models_workbench_dark_cls_and_sse_stability_cdp:\n{}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert!(
        out.status.success(),
        "models_workbench_dark_cls_and_sse_stability_cdp failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn write_quota_refresh_snapshot(
    store: &Store,
    remaining_fraction: f64,
    slot_in_tps: f64,
    sample_ts_ms: i64,
) {
    let caller = Caller::new("quota-live-test");
    let pool_cap = 1_000.0;
    let pool_rem = (remaining_fraction * pool_cap).round();
    let per_user_usage = ((1.0 - remaining_fraction) * 100.0).round();
    let ep_in_tps = 100_000.0;
    let share = slot_in_tps / ep_in_tps;
    let share_limit = 0.25;
    let mk_axis = |axis: GuardrailAxisKind, unit: &str, acct: f64, pool: f64, floor: f64| {
        GuardrailAxis::from_series(
            axis,
            Some(unit.into()),
            CapabilityValue::unavailable(impromptu_telemetry::UnavailableReason::NoSamplesInEpoch),
            CapabilityValue::reported(acct, sample_ts_ms),
            CapabilityValue::reported(pool, sample_ts_ms),
            Some(share_limit),
            Some(floor),
        )
    };
    ingest_quota(
        store,
        &caller,
        &[
            QuotaProfile {
                bucket_key: "primary:prod:pool-live".into(),
                provider: "primary".into(),
                surface: "primary:prod".into(),
                bucket_id: "pool-live".into(),
                display_name: "Primary Live Pool".into(),
                sharing_scope: SharingScope::Isolated,
                constraints: vec![QuotaConstraint::RollingBudget {
                    id: "5h".into(),
                    window_ms: 18_000_000,
                    unit: "requests".into(),
                    remaining_fraction: Some(remaining_fraction),
                    remaining_units: Some(pool_rem),
                    limit_units: Some(pool_cap),
                    reset_at_ms: Some(sample_ts_ms + 3 * 3_600_000),
                    burn_pct_per_hr: Some(8.0),
                    eta_to_exhaust_ms: None,
                    scopes_sharing_cap: vec![],
                }],
                meta: Some(json!({
                    "shared_model_count": 1,
                    "metrics5m": [{
                        "id": "requests",
                        "label": "Requests",
                        "unit": "req",
                        "accountMine": per_user_usage,
                        "level": 100.0,
                        "tsMs": sample_ts_ms,
                    }],
                })),
                updated_ms: sample_ts_ms,
                ..Default::default()
            },
            QuotaProfile {
                bucket_key: "shared:guardrail:slot-alpha".into(),
                provider: "shared".into(),
                surface: "shared:prod".into(),
                bucket_id: "slot-alpha".into(),
                display_name: "Slot Alpha · Pro".into(),
                pool_kind: QuotaPoolKind::Slot,
                sharing_scope: SharingScope::SharedPool,
                constraints: vec![QuotaConstraint::SharedPoolGuardrail {
                    id: "slot-alpha".into(),
                    window_ms: 300_000,
                    sample_ts_ms: Some(sample_ts_ms),
                    require_overload: true,
                    endpoint_overloaded: None,
                    overload_error_rate: None,
                    clamp_hours: None,
                    upstream_lag_ms: None,
                    volume_floor_met: Some(true),
                    would_trigger: Some(false),
                    completeness: impromptu_telemetry::GuardrailCompleteness::Complete,
                    axes: vec![
                        mk_axis(GuardrailAxisKind::Qps, "req/s", 0.5, 50.0, 1.0),
                        mk_axis(
                            GuardrailAxisKind::InputTps,
                            "tok/s",
                            slot_in_tps,
                            ep_in_tps,
                            1_000.0,
                        ),
                        mk_axis(GuardrailAxisKind::OutputTps, "tok/s", 200.0, 20_000.0, 500.0),
                    ],
                }],
                meta: Some(json!({
                    "slotId": "slot-alpha",
                    "metrics5m": [{
                        "id": "input_tps",
                        "label": "Input TPS",
                        "unit": "tok/s",
                        "accountMine": slot_in_tps,
                        "pool": ep_in_tps,
                        "shareLimit": share_limit,
                        "shareUsage": share,
                        "level": ep_in_tps * share_limit,
                        "tsMs": sample_ts_ms,
                    }],
                })),
                updated_ms: sample_ts_ms,
                ..Default::default()
            },
        ],
        &[
            QuotaSnapshot {
                bucket_key: "primary:prod:pool-live".into(),
                constraint_id: "5h".into(),
                ts_ms: sample_ts_ms,
                remaining_fraction: Some(remaining_fraction),
                remaining_units: Some(pool_rem),
                limit_units: Some(pool_cap),
                reset_at_ms: Some(sample_ts_ms + 3 * 3_600_000),
                ..Default::default()
            },
            QuotaSnapshot {
                bucket_key: "shared:guardrail:slot-alpha".into(),
                constraint_id: "slot-alpha".into(),
                ts_ms: sample_ts_ms,
                remaining_fraction: Some((1.0 - (share / share_limit)).clamp(0.0, 1.0)),
                account_mine: Some(slot_in_tps),
                pool_total: Some(ep_in_tps),
                ..Default::default()
            },
        ],
    )
    .unwrap();

    let model = model_from_json(&json!({
        "id": "primary-pro",
        "display_name": "Primary Pro",
        "provider": "primary",
        "tier": "Pro",
        "status": "ok",
        "available": true,
        "surface": "primary:prod",
        "bucket_id": "pool-live",
        "bucket_display_name": "Primary Live Pool",
        "sharing_scope": "per_user",
        "quota_pct": (remaining_fraction * 100.0).round(),
        "capacity": pool_cap,
        "capacity_unit": "requests",
        "window": "5h",
        "no_limit": false,
        "meta": {
            "bucket_key": "primary:prod:pool-live",
            "updated_ms": sample_ts_ms,
        },
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "primary", &[model], sample_ts_ms).unwrap();
}

#[tokio::test]
async fn quota_live_sse_streaming_and_interactive_refresh_e2e_cdp() {
    use impromptu_models::{
        MODELS_REFRESH_EVENT, QUOTA_EVENT_TARGET, QUOTA_REFRESH_FAILED_EVENT,
        QUOTA_REFRESH_STARTED_EVENT, QUOTA_UPDATED_EVENT,
    };
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("store.db");
    let store = impromptu_store::open_store_target(&db.display().to_string(), None).unwrap();
    ensure_model_tables(&store).unwrap();
    ensure_usage_events_tables(&store).unwrap();

    let epoch_ms = || -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    let now_ms = epoch_ms();
    // Seed 26h-stale per-user + shared-slot guardrail rows matching the original `:7701` failure.
    let stale_ms = now_ms - 26 * 3_600_000;
    write_quota_refresh_snapshot(&store, 0.80, 2_500.0, stale_ms);

    // Stage file lets the CDP script advance phases deterministically without monkeypatching `IMP`:
    //   phase 1 -> background SSE push writes fresh rows (0.62, 5_000 tok/s) + emits `quota.updated`
    //   phase 2 -> collector answers next `models.refresh` with started + fresh (0.45, 10_000 tok/s) + updated(partial warning)
    //   phase 3 -> collector answers next `models.refresh` with started + failed("Upstream collector timeout")
    //   phase 4 -> background SSE push writes newer (0.90, 2_000 tok/s) + `quota.updated` (auto-clears error)
    //   phase 5 -> collector stays silent on `models.refresh` (proves honest `no_collector` notice)
    let phase_file = tmp.path().join("phase.txt");
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let refresh_count_bg = Arc::clone(&refresh_count);
    let store_bg = store.clone();
    let phase_bg = phase_file.clone();
    let stop_bg = Arc::new(AtomicBool::new(false));
    let stop_tok = Arc::clone(&stop_bg);
    let bg = tokio::spawn(async move {
        let caller = Caller::new("quota-live-collector");
        let mut cursor = store_bg.head_seq().unwrap();
        let mut sse_pushed_1 = false;
        let mut sse_pushed_4 = false;
        let mut offline_pushed_6 = false;
        let mut online_pushed_7 = false;
        let mut online_pushed_8 = false;
        let put_extra_model = |st: &impromptu_store::Store, c: &Caller, id: &str| {
            st.table_put(
                c,
                &impromptu_models::Model {
                    id: id.into(),
                    provider: "primary".into(),
                    tier: "Pro".into(),
                    display_name: id.into(),
                    surface: Some("primary:prod".into()),
                    bucket_id: Some("pool-live".into()),
                    available: true,
                    status: "ok".into(),
                    meta: json!({ "bucket_key": "primary:prod:pool-live" }),
                    ..Default::default()
                },
                None,
                false,
            )
            .unwrap();
        };
        loop {
            if stop_tok.load(Ordering::Relaxed) {
                break;
            }
            let phase = std::fs::read_to_string(&phase_bg).unwrap_or_default().trim().to_string();
            if phase == "1" && !sse_pushed_1 {
                sse_pushed_1 = true;
                let ts = epoch_ms();
                write_quota_refresh_snapshot(&store_bg, 0.62, 5_000.0, ts);
                store_bg
                    .emit_event(
                        &caller,
                        QUOTA_UPDATED_EVENT,
                        QUOTA_EVENT_TARGET,
                        Some(json!({ "models": 1, "buckets": 2, "ts_ms": ts })),
                    )
                    .unwrap();
            } else if phase == "4" && !sse_pushed_4 {
                sse_pushed_4 = true;
                let ts = epoch_ms() + 500;
                write_quota_refresh_snapshot(&store_bg, 0.90, 2_000.0, ts);
                store_bg
                    .emit_event(
                        &caller,
                        QUOTA_UPDATED_EVENT,
                        QUOTA_EVENT_TARGET,
                        Some(json!({ "models": 1, "buckets": 2, "ts_ms": ts })),
                    )
                    .unwrap();
            } else if phase == "6" && !offline_pushed_6 {
                // Commit 2 Store table deltas while offline (`headSeq = seq + 2 <= seq + K`,
                // within `maxGap`, where `K = 3` injected quota deltas advanced `lastTxSeq`).
                offline_pushed_6 = true;
                put_extra_model(&store_bg, &caller, "alpha:offline-lag-1");
                put_extra_model(&store_bg, &caller, "alpha:offline-lag-2");
                cursor = cursor.max(store_bg.head_seq().unwrap());
                std::fs::write(&phase_bg, "6_ready").unwrap();
            } else if phase == "7" && !online_pushed_7 {
                // Commit the single live delta at `seq + 3 == old lastTxSeq` with NO `quota.updated`
                // event so it must arrive purely via the live SSE `delta` stream without being dropped.
                online_pushed_7 = true;
                put_extra_model(&store_bg, &caller, "alpha:post-online-3");
                cursor = cursor.max(store_bg.head_seq().unwrap());
            } else if phase == "8" && !online_pushed_8 {
                online_pushed_8 = true;
                let ts = epoch_ms() + 1_200;
                write_quota_refresh_snapshot(&store_bg, 0.94, 1_500.0, ts);
                store_bg
                    .emit_event(
                        &caller,
                        QUOTA_UPDATED_EVENT,
                        QUOTA_EVENT_TARGET,
                        Some(json!({ "models": 4, "buckets": 2, "ts_ms": ts })),
                    )
                    .unwrap();
            }
            let evs = store_bg.events_since(cursor, Some(100)).unwrap_or_default();
            let mut req_seq: Option<u64> = None;
            for ev in evs {
                cursor = cursor.max(ev.seq);
                if ev.kind == MODELS_REFRESH_EVENT {
                    refresh_count_bg.fetch_add(1, Ordering::SeqCst);
                    req_seq = Some(ev.seq);
                }
            }
            if let Some(rseq) = req_seq {
                if phase == "2" {
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_REFRESH_STARTED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({ "request_seq": rseq, "force": true })),
                        )
                        .unwrap();
                    // Untagged mid-cycle `quota.updated` must NOT settle `runModelsRefresh()` early.
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_UPDATED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({ "models": 1, "buckets": 2, "ts_ms": epoch_ms() + 50 })),
                        )
                        .unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(320)).await;
                    let ts = epoch_ms() + 200;
                    write_quota_refresh_snapshot(&store_bg, 0.45, 10_000.0, ts);
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_UPDATED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({
                                "models": 1,
                                "buckets": 2,
                                "ts_ms": ts,
                                "request_seq": rseq,
                                "warnings": ["secondary: upstream partial"],
                            })),
                        )
                        .unwrap();
                } else if phase == "3" {
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_REFRESH_STARTED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({ "request_seq": rseq, "force": true })),
                        )
                        .unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_REFRESH_FAILED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({
                                "request_seq": rseq,
                                "error": "Upstream collector timeout",
                            })),
                        )
                        .unwrap();
                } else if phase == "9" || phase == "9_release" {
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_REFRESH_STARTED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({ "request_seq": rseq, "force": true })),
                        )
                        .unwrap();
                    let wait_until = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    while std::time::Instant::now() < wait_until && !stop_tok.load(Ordering::Relaxed) {
                        if std::fs::read_to_string(&phase_bg).unwrap_or_default().trim() == "9_release" {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                    let ts = epoch_ms() + 2_000;
                    write_quota_refresh_snapshot(&store_bg, 0.94, 15_000.0, ts);
                    store_bg
                        .emit_event(
                            &caller,
                            QUOTA_UPDATED_EVENT,
                            QUOTA_EVENT_TARGET,
                            Some(json!({ "models": 4, "buckets": 2, "ts_ms": ts, "request_seq": rseq })),
                        )
                        .unwrap();
                }
                // phase == "5": intentionally emit nothing to verify honest `no_collector` notice.
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    });

    let mut cfg = with_tape_plugin(ServerConfig::new(&db)).with_embedded_plugin_assets([
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "models",
            assets: impromptu_models::EMBEDDED_UI_ASSETS,
        },
    ]);
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}", srv.addr());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

local_url = sys.argv[1]
phase_file = sys.argv[2]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or os.environ.get("SWARM_TMPDIR") or None

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--disable-background-timer-throttling",
        "--disable-renderer-backgrounding",
        "--disable-backgrounding-occluded-windows",
        "--remote-debugging-port=0", f"--user-data-dir={prof}",
        "--window-size=1440,900", "about:blank"
    ], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
    try:
        ws_url = None
        for _ in range(100):
            line = p.stderr.readline()
            if "DevTools listening on " in line:
                ws_url = line.split("DevTools listening on ", 1)[1].strip()
                break
        assert ws_url
        port = ws_url.split(":", 2)[2].split("/", 1)[0]
        pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

        async def run():
            console_errors = []
            net_log = []
            async with websockets.connect(page_ws, max_size=32_000_000) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        method = msg.get("method")
                        if method == "Runtime.exceptionThrown":
                            console_errors.append(json.dumps(msg.get("params", {})))
                        elif method == "Runtime.consoleAPICalled":
                            if msg.get("params", {}).get("type") == "error":
                                console_errors.append(json.dumps(msg.get("params", {})))
                        elif method == "Network.eventSourceMessageReceived":
                            pm = msg.get("params", {})
                            net_log.append(("sse", pm.get("eventName"), str(pm.get("data"))[:120]))
                        elif method == "Network.requestWillBeSent":
                            u = msg.get("params", {}).get("request", {}).get("url", "")
                            if "/api/" in u:
                                net_log.append(("req", u.split("/api/", 1)[1], str(msg.get("params", {}).get("request", {}).get("postData", ""))[:90]))
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "returnByValue": True,
                        "awaitPromise": True,
                    })
                    if "exceptionDetails" in r:
                        raise RuntimeError(r["exceptionDetails"])
                    return r.get("result", {}).get("value")

                async def wait_for(label, fn, timeout_s=8.0):
                    t0 = time.monotonic()
                    last = None
                    while time.monotonic() - t0 < timeout_s:
                        last = await fn()
                        if last:
                            return last
                        await asyncio.sleep(0.05)
                    diag = await ev(SNAP_JS)
                    raise AssertionError(f"timed out waiting for {label}; pill={(diag or {}).get('pillLabel')!r}; arias={(diag or {}).get('poolArias')!r}; snap_tail={str((diag or {}).get('text',''))[-200:]!r}; net={net_log[-10:]!r}; errs={console_errors!r}")

                SNAP_JS = """(() => {
                    const findDeep = (root, sel) => {
                        if (!root) return null;
                        const hit = root.querySelector?.(sel);
                        if (hit) return hit;
                        for (const el of root.querySelectorAll?.('*') || []) {
                            if (el.shadowRoot) {
                                const sub = findDeep(el.shadowRoot, sel);
                                if (sub) return sub;
                            }
                        }
                        return null;
                    };
                    const view = findDeep(document, 'imp-models-quota-view');
                    const pill = findDeep(document, 'imp-models-quota-pill');
                    if (!view) return null;
                    const sr = (view.shadowRoot || view) || view;
                    const btn = sr.querySelector('[data-part="refresh"]');
                    const topBtn = document.querySelector('#pane-topbar [data-action="refresh-quota"]');
                    const topIcon = topBtn?.querySelector(':scope > imp-icon');
                    const topSvg = topIcon?.querySelector('svg');
                    const topbar = document.querySelector('#pane-topbar');
                    const inlineErr = sr.querySelector('[data-part="inline-error"]');
                    const content = sr.querySelector('[data-part="content"]');
                    const plot = findDeep(sr, 'imp-plot');
                    const pillRoot = pill?.shadowRoot || pill;
                    const pillBtn = pillRoot?.querySelector('button');
                    return {
                        state: view.dataset.state || '',
                        contentHidden: Boolean(content?.hidden),
                        text: (sr.textContent || '').replace(/\\s+/g, ' ').trim(),
                        refreshLabel: (btn?.textContent || '').trim(),
                        refreshBusy: (btn?.getAttribute('aria-busy') === 'true' || btn?.hasAttribute('loading')) ? 'true' : 'false',
                        refreshAriaBusy: btn?.getAttribute('aria-busy'),
                        refreshAriaLabel: btn?.getAttribute('aria-label') || '',
                        inViewRefreshDisplay: btn ? getComputedStyle(btn).display : '',
                        topRefreshBusy: topBtn?.getAttribute('aria-busy') === 'true' ? 'true' : 'false',
                        topRefreshAriaBusy: topBtn?.getAttribute('aria-busy'),
                        topRefreshAriaDisabled: topBtn?.getAttribute('aria-disabled'),
                        topRefreshDisabled: Boolean(topBtn?.disabled),
                        topRefreshLoading: topBtn?.dataset?.loading || '',
                        topRefreshAriaLabel: topBtn?.getAttribute('aria-label') || '',
                        topRefreshRect: topBtn ? (() => { const r = topBtn.getBoundingClientRect(); return { w: r.width, h: r.height }; })() : null,
                        topRefreshIconAnim: topIcon ? getComputedStyle(topIcon).animationName : '',
                        topRefreshIconWidth: topSvg ? topSvg.getBoundingClientRect().width : 0,
                        topRefreshFocused: Boolean(topBtn && document.activeElement === topBtn),
                        topbarOverflow: topbar ? topbar.scrollWidth - topbar.clientWidth : 0,
                        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                        compactSlots: view.hasAttribute('data-compact-slots'),
                        horizOverflow: view.scrollWidth - view.clientWidth,
                        inlineErrHidden: inlineErr ? Boolean(inlineErr.hidden) : true,
                        inlineErrText: inlineErr && !inlineErr.hidden ? (inlineErr.textContent || '').trim() : '',
                        hasPlot: Boolean(plot),
                        pillLabel: pillBtn?.getAttribute('aria-label') || (pillRoot?.textContent || '').trim(),
                        flashes: window.__quotaEmptyFlashes || [],
                        epRowCount: sr.querySelectorAll('[data-part="ep-row"]').length,
                        slotCardCount: sr.querySelectorAll('[data-part="slot-card"]').length,
                        modelCount: (view.snapshot?.models || []).length,
                        primaryRemPct: (() => {
                            const p = (view.snapshot?.buckets || []).find((b) => b.bucketKey === 'primary:prod:pool-live')?.remainingPct;
                            return typeof p === 'number' && Number.isFinite(p) ? Math.round(p) : null;
                        })(),
                    };
                })()"""

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Network.enable")
                await call("Page.navigate", {"url": f"{local_url}/?view=quota"})

                # Bare /?view=quota defaults to the Slots tab when a shared-slot guardrail bucket is present.
                init_slots = await wait_for("initial default Slots quota view", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    const v = document.querySelector('imp-models-quota-view');
                    return s && !s.contentHidden && v && v.scope === 'shared-slot' && s.text.includes('Slot Alpha') ? s : null;
                }})()"""))
                assert "tab=" not in (await ev("location.search")), await ev("location.search")
                assert "Slot Alpha" in init_slots["text"]

                # Legacy tab=models normalizes to tab=slots and keeps non-slot pools excluded.
                await ev("window.__impWorkbench.navigateView('quota', { tab: 'models' })")

                init = await wait_for("initial stale quota view", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && !s.contentHidden && location.search.includes('tab=slots') && s.text.includes('Slot Alpha') ? s : null;
                }})()"""))
                assert "Primary Live Pool" not in init["text"] and init["epRowCount"] == 0, init["text"][-400:]
                assert "Stale" in init["text"] or "expired" in init["text"].lower(), (
                    f"expected stale/expired initial state in {init['text'][-400:]}"
                )
                assert init["primaryRemPct"] != 62 and "20%" not in init["text"], (init["primaryRemPct"], init["text"][-400:])

                # Install MutationObserver to prove 0 empty/loading/error flashes across all updates.
                await ev("""(() => {
                    window.__quotaEmptyFlashes = [];
                    const findDeep = (root, sel) => {
                        const hit = root.querySelector?.(sel);
                        if (hit) return hit;
                        for (const el of root.querySelectorAll?.('*') || []) {
                            if (el.shadowRoot) {
                                const sub = findDeep(el.shadowRoot, sel);
                                if (sub) return sub;
                            }
                        }
                        return null;
                    };
                    const view = findDeep(document, 'imp-models-quota-view');
                    const content = (view.shadowRoot || view).querySelector('[data-part="content"]');
                    const check = () => {
                        const st = view.dataset.state || '';
                        if (st === 'empty' || st === 'loading' || st === 'error' || content.hidden) {
                            window.__quotaEmptyFlashes.push(st || 'content-hidden');
                        }
                    };
                    new MutationObserver(check).observe(view, { attributes: True if False else true, attributeFilter: ['data-state'] });
                    new MutationObserver(check).observe(content, { attributes: true, attributeFilter: ['hidden'] });
                })()""".replace("True if False else true", "true"))

                # Offline cache must be seeded with the SSR `imp-schema-version` fence before the
                # first checkpoint so `syncStoreFence()` never wipes `snap:quota_summary` as stale v1.
                cache_sv = await wait_for("cached snap:quota_summary schemaVersion", lambda: ev("""(() => {
                    const oc = globalThis[Symbol.for('imp.offlineCache.v1')];
                    const pk = oc?.peekPage?.('snap:quota_summary');
                    const meta = Number(document.querySelector('meta[name="imp-schema-version"]')?.content || 0);
                    return pk ? { meta, pkSv: pk.schemaVersion } : null;
                })()"""))
                assert cache_sv["meta"] > 1 and cache_sv["pkSv"] == cache_sv["meta"], (
                    f"snap:quota_summary schemaVersion must match SSR imp-schema-version: {cache_sv}"
                )

                # Phase 1: background SSE `quota.updated` streams in without reload or button click.
                with open(phase_file, "w") as f:
                    f.write("1")
                init_pill_js = json.dumps(init["pillLabel"])
                after_sse = await wait_for("live SSE quota.updated (10% -> 20%, 80% -> 62% + pill update)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.primaryRemPct === 62 && s.text.includes('20%') && (s.text.toLowerCase().includes('just now') || s.text.includes('0m')) && s.pillLabel && s.pillLabel !== {init_pill_js} ? s : null;
                }})()"""))
                assert after_sse["flashes"] == [], f"empty flash during SSE: {after_sse['flashes']}"
                assert after_sse["slotCardCount"] == 1 and after_sse["epRowCount"] == 0, "expected only shared-slot card rendered"
                assert after_sse["pillLabel"] != init["pillLabel"], (
                    f"topbar quota pill must update live: before={init['pillLabel']!r} after={after_sse['pillLabel']!r}"
                )

                # Phase 2: rapid double-click Refresh -> single-flight, `Refreshing…` busy state, live 62% -> 45% + pill update.
                with open(phase_file, "w") as f:
                    f.write("2")
                await ev("""(() => {
                    const findDeep = (root, sel) => {
                        const hit = root.querySelector?.(sel);
                        if (hit) return hit;
                        for (const el of root.querySelectorAll?.('*') || []) {
                            if (el.shadowRoot) {
                                const sub = findDeep(el.shadowRoot, sel);
                                if (sub) return sub;
                            }
                        }
                        return null;
                    };
                    const view = findDeep(document, 'imp-models-quota-view');
                    const btn = (view.shadowRoot || view).querySelector('[data-part="refresh"]');
                    btn.click();
                    btn.click();
                })()""")
                busy = await wait_for("Refresh button in-flight state", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.refreshBusy === 'true' ? s : null;
                }})()"""), timeout_s=3.0)
                assert not busy["contentHidden"], "content hidden while refreshing"
                assert "Refreshing" in busy["refreshLabel"], f"got label {busy['refreshLabel']!r}"
                # Untagged mid-cycle `quota.updated` (~80ms in) must NOT settle Refresh early.
                await asyncio.sleep(0.18)
                still_busy = await ev(SNAP_JS)
                assert still_busy["refreshBusy"] == "true", (
                    f"untagged in-flight quota.updated settled Refresh early: {still_busy!r}"
                )

                sse_pill_js = json.dumps(after_sse["pillLabel"])
                after_click = await wait_for("Refresh click completion (20% -> 40%, 62% -> 45% + partial warning + pill update)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.refreshBusy === 'false' && s.primaryRemPct === 45 && s.text.includes('40%') && s.pillLabel && s.pillLabel !== {sse_pill_js} ? s : null;
                }})()"""))
                assert not after_click["inlineErrHidden"] and "secondary: upstream partial" in after_click["inlineErrText"], (
                    f"expected non-blocking partial warning banner, got: {after_click['inlineErrText']!r}"
                )
                assert after_click["pillLabel"] != after_sse["pillLabel"], (
                    f"topbar pill must update on Refresh: {after_sse['pillLabel']!r} -> {after_click['pillLabel']!r}"
                )

                # Phase 3: upstream collector failure -> non-blocking inline banner, existing 45% rows preserved.
                with open(phase_file, "w") as f:
                    f.write("3")
                await ev("""(() => {
                    const findDeep = (root, sel) => {
                        const hit = root.querySelector?.(sel);
                        if (hit) return hit;
                        for (const el of root.querySelectorAll?.('*') || []) {
                            if (el.shadowRoot) {
                                const sub = findDeep(el.shadowRoot, sel);
                                if (sub) return sub;
                            }
                        }
                        return null;
                    };
                    findDeep(document, 'imp-models-quota-view').querySelector('[data-part="refresh"]').click();
                })()""")
                after_fail = await wait_for("non-blocking failure banner", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.refreshBusy === 'false' && !s.inlineErrHidden ? s : null;
                }})()"""))
                assert "Upstream collector timeout" in after_fail["inlineErrText"], after_fail["inlineErrText"]
                assert "40%" in after_fail["text"] and after_fail["primaryRemPct"] == 45 and not after_fail["contentHidden"]

                # Phase 4: fresher background SSE `quota.updated` (8% slot / 90% pool) auto-clears the inline banner.
                with open(phase_file, "w") as f:
                    f.write("4")
                after_recover = await wait_for("recovery SSE update (8% / 90%)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.primaryRemPct === 90 && s.text.includes('8%') && s.inlineErrHidden ? s : null;
                }})()"""))

                # Phase 5: no active collector responds -> honest non-blocking notice after ACK window, 90% preserved.
                with open(phase_file, "w") as f:
                    f.write("5")
                await ev("""(() => {
                    const findDeep = (root, sel) => {
                        const hit = root.querySelector?.(sel);
                        if (hit) return hit;
                        for (const el of root.querySelectorAll?.('*') || []) {
                            if (el.shadowRoot) {
                                const sub = findDeep(el.shadowRoot, sel);
                                if (sub) return sub;
                            }
                        }
                        return null;
                    };
                    findDeep(document, 'imp-models-quota-view').querySelector('[data-part="refresh"]').click();
                })()""")
                after_nocol = await wait_for("honest no-collector notice", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.refreshBusy === 'false' && !s.inlineErrHidden ? s : null;
                }})()"""), timeout_s=10.0)
                assert "No active quota collector" in after_nocol["inlineErrText"], after_nocol["inlineErrText"]
                assert "8%" in after_nocol["text"] and after_nocol["primaryRemPct"] == 90 and not after_nocol["contentHidden"]

                # Phase 6/7 (R1 P1-1 regression): after K >= 3 injected quota deltas advanced
                # `ingestor.lastTxSeq = seq + K`, go offline, commit 2 Store node deltas within
                # `maxGap`, trigger `online` reconnect, then commit a 3rd live node + 94% quota
                # update (`txSeq <= old lastTxSeq`). Zero deltas may be silently dropped.
                await call("Network.emulateNetworkConditions", {
                    "offline": True, "latency": 0, "downloadThroughput": 0, "uploadThroughput": 0,
                })
                await ev("window.dispatchEvent(new Event('offline'))")
                await asyncio.sleep(0.12)
                with open(phase_file, "w") as f:
                    f.write("6")
                t0 = time.monotonic()
                while open(phase_file).read().strip() != "6_ready":
                    assert time.monotonic() - t0 < 5.0, "timed out waiting for offline commits"
                    await asyncio.sleep(0.02)
                await call("Network.emulateNetworkConditions", {
                    "offline": False, "latency": 0, "downloadThroughput": -1, "uploadThroughput": -1,
                })
                await ev("window.dispatchEvent(new Event('online'))")
                # Both offline-lag model rows (`seq + 1`, `seq + 2`) must surface on reconnect (3 models in catalog snapshot).
                await wait_for("offline-lag-1 + offline-lag-2 after online reconnect (3 models)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.modelCount === 3 ? s : null;
                }})()"""))
                # Pure live SSE delta at `seq + 3 == old lastTxSeq` (no quota.updated) must apply (4 models).
                with open(phase_file, "w") as f:
                    f.write("7")
                await wait_for("post-online live SSE delta seq+3 (4 models, zero dropped deltas)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.modelCount === 4 ? s : null;
                }})()"""))
                # Subsequent injected quota table delta on the reconnected stream must also apply (`6%` slot / `94%` pool).
                with open(phase_file, "w") as f:
                    f.write("8")
                after_online = await wait_for("post-online live SSE quota.updated (6% / 94%)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.primaryRemPct === 94 && s.text.includes('6%') && s.inlineErrHidden ? s : null;
                }})()"""))

                # Phase 9 (task-17): mobile 443x862 in-shell `/?view=quota&tab=slots&window=5m`
                # topbar Refresh via Enter shows visible spinning icon, >=44px target, 0 overflow,
                # stays focusable (aria-disabled, no focus drop), deduplicates concurrent click/Space,
                # preserves slot-card DOM while busy, and updates live slot telemetry (6% -> 60%).
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 862, "deviceScaleFactor": 2, "mobile": True,
                })
                await call("Page.navigate", {"url": f"{local_url}/?view=quota&tab=slots&window=5m"})
                slots_init = await wait_for("mobile tab=slots view", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.compactSlots && s.topRefreshRect && s.text.includes('Slot Alpha') && s.text.includes('6%') ? s : null;
                }})()"""))
                assert slots_init["inViewRefreshDisplay"] == "none", slots_init["inViewRefreshDisplay"]
                assert slots_init["topRefreshRect"]["w"] >= 44 and slots_init["topRefreshRect"]["h"] >= 44, slots_init["topRefreshRect"]
                assert slots_init["topRefreshIconWidth"] >= 12, slots_init["topRefreshIconWidth"]
                assert slots_init["topRefreshAriaLabel"] == "Refresh quota", slots_init["topRefreshAriaLabel"]
                assert slots_init["horizOverflow"] <= 1 and slots_init["topbarOverflow"] <= 1 and slots_init["docOverflow"] <= 1, slots_init
                with open(phase_file, "w") as f:
                    f.write("9")
                focused_before = await ev("""(() => {
                    const view = document.querySelector('imp-models-quota-view');
                    window.__t17Card = view.querySelector('[data-part="slot-card"]');
                    const btn = document.querySelector('#pane-topbar [data-action="refresh-quota"]');
                    window.__t17TopBtn = btn;
                    btn.focus();
                    return { focused: document.activeElement === btn, activeTag: document.activeElement?.tagName, disabled: btn.disabled, tabIndex: btn.tabIndex };
                })()""")
                assert focused_before["focused"], f"could not focus topbar refresh button: {focused_before!r}"
                shot_dir = os.environ.get("QUOTA_SCREENSHOT_DIR", "").strip()
                async def save_shot(name):
                    if not shot_dir:
                        return
                    import base64
                    os.makedirs(shot_dir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as sf:
                        sf.write(base64.b64decode(res["data"]))
                await ev("document.documentElement.dataset.theme = 'terminal'; document.documentElement.dataset.scheme = 'light';")
                await save_shot("task17_inshell_443x862_terminal_light_idle.png")
                # Blink activates a native <button> on Enter via keypress (`char` with text='\r').
                await call("Input.dispatchKeyEvent", {"type": "rawKeyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13, "text": "\r"})
                await call("Input.dispatchKeyEvent", {"type": "char", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13, "text": "\r"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13})
                slots_busy = await wait_for("mobile tab=slots topbar refresh spinning", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.topRefreshBusy === 'true' && s.topRefreshLoading === 'true' ? s : null;
                }})()"""), timeout_s=5.0)
                # Duplicate click + Space while busy must coalesce into the single in-flight request.
                await ev("document.querySelector('#pane-topbar [data-action=\"refresh-quota\"]').click()")
                await call("Input.dispatchKeyEvent", {"type": "rawKeyDown", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "nativeVirtualKeyCode": 32, "text": " "})
                await call("Input.dispatchKeyEvent", {"type": "char", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "nativeVirtualKeyCode": 32, "text": " "})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": " ", "code": "Space", "windowsVirtualKeyCode": 32, "nativeVirtualKeyCode": 32})
                assert slots_busy["topRefreshIconAnim"] == "imp-wb-spin", slots_busy
                assert slots_busy["topRefreshIconWidth"] >= 12, slots_busy
                assert not slots_busy["topRefreshDisabled"], slots_busy
                assert slots_busy["topRefreshAriaDisabled"] == "true", slots_busy
                assert slots_busy["topRefreshAriaLabel"] == "Refreshing quota…", slots_busy
                assert slots_busy["topRefreshFocused"], "focus lost while refreshing mobile tab=slots"
                # Allow `models.refresh` and `quota.refresh.started` SSE deltas (poll_ms=25) to arrive while busy.
                await asyncio.sleep(0.15)
                same_nodes = await ev("""({
                    hadCard: Boolean(window.__t17Card),
                    card: Boolean(window.__t17Card) && document.querySelector('imp-models-quota-view [data-part="slot-card"]') === window.__t17Card,
                    btn: document.querySelector('#pane-topbar [data-action="refresh-quota"]') === window.__t17TopBtn,
                })""")
                assert same_nodes["hadCard"] and same_nodes["card"], f"slot card DOM node replaced when entering refreshing state: {same_nodes!r}"
                assert same_nodes["btn"], "topbar refresh button replaced when entering refreshing state"
                await save_shot("task17_inshell_443x862_terminal_light_busy.png")
                with open(phase_file, "w") as f:
                    f.write("9_release")
                slots_done = await wait_for("mobile tab=slots refresh completion (60%)", lambda: ev(f"""(() => {{
                    const s = {SNAP_JS};
                    return s && s.topRefreshBusy === 'false' && s.refreshBusy === 'false' && s.text.includes('60%') ? s : null;
                }})()"""))
                assert slots_done["topRefreshAriaBusy"] is None, slots_done["topRefreshAriaBusy"]
                assert slots_done["topRefreshAriaDisabled"] is None, slots_done["topRefreshAriaDisabled"]
                assert slots_done["topRefreshLoading"] == "", slots_done["topRefreshLoading"]
                assert slots_done["refreshAriaBusy"] is None, slots_done["refreshAriaBusy"]
                assert slots_done["topRefreshFocused"], "focus lost after mobile tab=slots refresh completed"
                assert slots_done["horizOverflow"] <= 1 and slots_done["topbarOverflow"] <= 1 and slots_done["docOverflow"] <= 1, slots_done
                await save_shot("task17_inshell_443x862_terminal_light_done.png")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 375, "height": 812, "deviceScaleFactor": 2, "mobile": True,
                })
                await ev("document.documentElement.dataset.scheme = 'dark';")
                await asyncio.sleep(0.05)
                slots_375 = await ev(SNAP_JS)
                assert slots_375["topRefreshRect"]["w"] >= 44 and slots_375["topRefreshRect"]["h"] >= 44, slots_375["topRefreshRect"]
                assert slots_375["horizOverflow"] <= 1 and slots_375["topbarOverflow"] <= 1 and slots_375["docOverflow"] <= 1, slots_375
                await save_shot("task17_inshell_375x812_terminal_dark_done.png")

                assert after_online["flashes"] == [], f"empty flashes recorded: {after_online['flashes']}"
                assert console_errors == [], f"console/page errors: {console_errors}"
                print(json.dumps({
                    "init_pill": init["pillLabel"],
                    "sse_pill": after_sse["pillLabel"],
                    "click_pill": after_click["pillLabel"],
                    "partial_warning": after_click["inlineErrText"],
                    "recover_pill": after_recover["pillLabel"],
                    "no_collector_notice": after_nocol["inlineErrText"],
                    "post_online_reconnected": True,
                    "empty_flashes": len(after_online["flashes"]),
                    "console_errors": len(console_errors),
                }))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let phase_arg = phase_file.to_string_lossy().into_owned();
    let out = run_cdp_python_script_exclusive(script, &[&local_url, &phase_arg]).await;
    stop_bg.store(true, Ordering::Relaxed);
    let _ = bg.await;
    srv.shutdown().await;
    let Some(out) = out else {
        return;
    };
    println!(
        "quota_live_sse_streaming_and_interactive_refresh_e2e_cdp:\n{}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert!(
        out.status.success(),
        "quota_live_sse_streaming_and_interactive_refresh_e2e_cdp failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(
        refresh_count.load(Ordering::SeqCst),
        4,
        "rapid double-click in phase 2 and Enter+click in phase 9 must coalesce into 1 single-flight models.refresh each (total 4 across phases 2, 3, 5, 9)"
    );
}
