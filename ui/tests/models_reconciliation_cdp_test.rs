//! End-to-end Wave 5D Chrome CDP reconciliation & responsive layout suite
//! for the 4-pane `Models` workspace (`models`, `model-detail`, `model-usage`,
//! `model-agents`), seeded strictly via `Store` (no `IMP.state` monkeypatching).

mod common;

use common::{
    run_cdp_python_script, run_cdp_python_script_exclusive, upsert_agent, with_tape_plugin, Ui,
};
use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, QuotaBucket, QuotaSample,
};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_ui::ServerConfig;
use serde_json::json;
use std::path::Path;

fn seed_reconciliation_store(store: &Store, _db: &Path, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_tables(store).unwrap();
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
    for b in [
        QuotaBucket {
            bucket_key: "primary:prod:pool-a".into(),
            provider: "primary".into(),
            surface: "primary:prod".into(),
            rollup_group: None,
            bucket_id: "pool-a".into(),
            display_name: "Primary Prod Pool A".into(),
            sharing_scope: "shared_account".into(),
            capacity: Some(1000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.60),
            remaining_units_est: Some(600.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(12.0),
            delta_pct: Some(-2.0),
            meta: json!({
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
            }),
            updated_ms: now_ms,
        },
        QuotaBucket {
            bucket_key: "primary:edge:pool-b".into(),
            provider: "primary".into(),
            surface: "primary:edge".into(),
            rollup_group: None,
            bucket_id: "pool-b".into(),
            display_name: "Primary Edge Pool B".into(),
            sharing_scope: "isolated".into(),
            capacity: Some(500.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.88),
            remaining_units_est: Some(440.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(2.4),
            delta_pct: Some(-0.8),
            meta: json!({ "shared_model_count": 1, "burn_window_label": "1h" }),
            updated_ms: now_ms,
        },
        QuotaBucket {
            bucket_key: "primary:iso:pool-c".into(),
            provider: "primary".into(),
            surface: "primary:iso".into(),
            rollup_group: None,
            bucket_id: "pool-c".into(),
            display_name: "Primary Iso Singleton".into(),
            sharing_scope: "isolated".into(),
            capacity: Some(200.0),
            capacity_unit: Some("REQ".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.77),
            remaining_units_est: Some(154.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: None,
            delta_pct: None,
            meta: json!({ "shared_model_count": 1 }),
            updated_ms: now_ms,
        },
    ] {
        upsert_quota_bucket(store, &caller, b).unwrap();
    }

    for (bk, mins_ago, rf) in [
        ("primary:prod:pool-a", 35i64, 0.72),
        ("primary:prod:pool-a", 25, 0.68),
        ("primary:prod:pool-a", 15, 0.64),
        ("primary:prod:pool-a", 5, 0.60),
        ("primary:edge:pool-b", 32, 0.25),
        ("primary:edge:pool-b", 22, 0.20),
        ("primary:edge:pool-b", 12, 0.92),
        ("primary:edge:pool-b", 2, 0.88),
        ("primary:iso:pool-c", 18, 0.77),
    ] {
        let ts = now_ms - mins_ago * 60_000;
        append_quota_sample(
            store,
            &caller,
            QuotaSample {
                id: format!("{bk}:{ts}"),
                ts_ms: ts,
                bucket_key: bk.into(),
                remaining_fraction: Some(rf),
                ..Default::default()
            },
            now_ms,
        )
        .unwrap();
    }

    // Store trace records for `slot1-pro-high` across two agents and four age buckets:
    // - t-5m: 2 reqs (`agent_alpha`, 1 x 429) -> 15m = 2 (0.13 req/min, NOT w1h/15)
    // - t-30m: 4 reqs (`2` `agent_alpha`, `2` `agent_beta`) -> 1h = 6
    // - t-3h: 6 reqs (`agent_beta`) -> 6h = 12
    // - t-48h: 10 reqs (`agent_alpha`) -> all = 22 (`agent_alpha` = 14, `agent_beta` = 8)
    let mut traces = Vec::new();
    for (dt_ms, agent, count, errs_429) in [
        (5 * 60_000i64, "agent_alpha", 2usize, 1i64),
        (30 * 60_000, "agent_alpha", 2, 0),
        (30 * 60_000, "agent_beta", 2, 0),
        (3 * 3_600_000, "agent_beta", 6, 0),
        (48 * 3_600_000, "agent_alpha", 10, 0),
    ] {
        for i in 0..count {
            traces.push(UsageRecord {
                ts_ms: now_ms - dt_ms + (i as i64 * 15),
                agent_id: agent.into(),
                provider: "primary".into(),
                endpoint: "primary:prod".into(),
                bucket_key: "primary:prod:pool-a".into(),
                model: "slot1-pro-high".into(),
                requests: 1,
                errors_429: if i == 0 { errs_429 } else { 0 },
                tokens_in: 1000,
                tokens_cached: 400,
                tokens_out: 200,
                tokens_thought: 100,
                source: "live".into(),
                ..Default::default()
            });
        }
    }
    append_usage_batch(store, &caller, &traces).unwrap();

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
async fn wave_5d_models_reconciliation_4pane_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "wave_5d_reconcile_cdp.db",
        |store, db| seed_reconciliation_store(store, db, store.now_ms()),
        |cfg: ServerConfig| {
            let mut cfg = with_tape_plugin(cfg);
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let api_models = u.req("GET", "/api/models", None, 200).await;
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
            "/api/quota/history?window=24h&endpoint=secondary:edge",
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
            "/api/quota/history?window=15m&model=slot1-pro-high",
            None,
            200,
        )
        .await;
    assert_eq!(api_15m["usage_summary"]["requests"].as_u64(), Some(2));

    let url = format!("http://{}/?window=models&model=slot1-pro-high", u.addr);
    let script = r#"
import asyncio, json, os, re, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
tmp_root = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_root, exist_ok=True)

with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            '/usr/bin/google-chrome',
            '--headless=new',
            '--no-sandbox',
            '--disable-gpu',
            '--remote-debugging-port=0',
            f'--user-data-dir={udir}',
            url,
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        async def run():
            port = None
            deadline = time.monotonic() + 15.0
            while time.monotonic() < deadline:
                if p.poll() is not None:
                    raise RuntimeError(f'chrome exited early with {p.returncode}')
                try:
                    with open(f'{udir}/DevToolsActivePort') as f:
                        port = f.read().splitlines()[0].strip()
                    pages = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json').read())
                    if any(x.get('type') == 'page' for x in pages):
                        break
                except Exception:
                    port = None
                await asyncio.sleep(0.1)
            assert port, 'Chrome DevToolsActivePort not ready within 15s'
            pages = json.loads(urllib.request.urlopen(f'http://127.0.0.1:{port}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')

            async with websockets.connect(page_ws, max_size=2**24) as ws:
                cid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal cid
                    cid += 1
                    my = cid
                    await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                    while True:
                        raw = await ws.recv()
                        msg = json.loads(raw)
                        if msg.get('id') == my:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append('exceptionThrown: ' + str(msg['params']))
                        if msg.get('method') == 'Runtime.consoleAPICalled':
                            if msg.get('params', {}).get('type') == 'error':
                                errs.append('console.error: ' + str(msg['params']))

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Emulation.setDeviceMetricsOverride', {'width': 1920, 'height': 2092, 'deviceScaleFactor': 1, 'mobile': False})
                async def ev(expr):
                    r = await call('Runtime.evaluate', {'expression': expr, 'awaitPromise': True, 'returnByValue': True})
                    return r.get('result', {}).get('value')

                async def wait_for(expr, msg, timeout=5.0, step=0.1):
                    end = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < end:
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(step)
                    diag = await ev("({ win: document.querySelector('.w-win-tab.active')?.textContent, search: window.location.search, det: Boolean(document.querySelector('[data-rkey^=\"md:slot1-pro-high\"]')), uq: Boolean(document.querySelector('[data-widget=\"usage-quota\"]')), html: document.querySelector('[data-widget=\"usage-quota\"]')?.innerHTML?.slice(0, 600), paths: Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] path')).map(p => p.getAttribute('d')) })")
                    raise AssertionError(f'{msg} (last={last!r}, diag={diag!r})')

                await wait_for(
                    "Boolean(window.IMP?.api && document.querySelector('.w-win-tab'))",
                    'App shell and window tabs did not boot',
                    timeout=6.0,
                )
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Models'))?.click()")

                await wait_for(
                    """(() => {
                        const kinds = Array.from(document.querySelectorAll('#stage .pane[data-pane-kind]')).map(p => p.dataset.paneKind);
                        return kinds.length === 1 && kinds[0] === 'models'
                            && Boolean(document.querySelector('[data-mobs-open-usage="1"]'))
                            && Boolean(document.querySelector('.mobs-table tbody .mobs-model-row'));
                    })()""",
                    'Focused single-pane Models workspace did not become ready',
                    timeout=8.0,
                )

                # 1. Navigate to Usage & Quota window and verify Explore Usage + Quota Pools SVG curves + agent filter.
                await ev("document.querySelector('[data-mobs-open-usage=\"1\"]')?.click()")
                await wait_for(
                    """(() => {
                        const uq = document.querySelector('[data-widget="usage-quota"]');
                        const svgPaths = Array.from(document.querySelectorAll('[data-widget="usage-quota"] imp-timeseries-chart svg.imp-ts-svg path')).map(p => p.getAttribute('d') || '');
                        return Boolean(uq && svgPaths.some(d => d.startsWith('M ')));
                    })()""",
                    'Usage & Quota window did not render live SVG chart',
                    timeout=8.0,
                )
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] imp-tabs [role=\"tab\"]')).find(t => (t.textContent || '').includes('Quota Pools'))?.click()")
                await wait_for(
                    "Boolean(document.querySelector('[data-widget=\"usage-quota\"] [data-usage-mode=\"pools\"] tbody tr'))",
                    'Quota Pools mode did not mount pool table',
                    timeout=6.0,
                )
                await ev("Array.from(document.querySelectorAll('[data-widget=\"usage-quota\"] [data-usage-mode=\"pools\"] tbody tr')).find(tr => (tr.textContent || '').includes('Primary Edge Pool B'))?.click()")
                pools_snap = await wait_for(
                    """(() => {
                        const modeRoot = document.querySelector('[data-widget="usage-quota"] [data-usage-mode="pools"]');
                        if (!modeRoot || !(modeRoot.textContent || '').includes('Primary Edge Pool B')) return null;
                        const paths = Array.from(modeRoot.querySelectorAll('imp-timeseries-chart svg.imp-ts-svg path[data-role="line"]'))
                            .map(p => p.getAttribute('d') || '')
                            .filter(d => d.startsWith('M '));
                        const segments = paths.flatMap(d => d.split(/(?=M )/)).filter(s => s.startsWith('M '));
                        return segments.length >= 2 ? { lines: segments, rawPaths: paths } : null;
                    })()""",
                    'Reset-drop bucket must split into >=2 segment paths in Quota Pools',
                    timeout=6.0,
                )
                assert len(pools_snap['lines']) >= 2, f'Reset-drop bucket must split into >=2 segment paths in Quota Pools: {pools_snap}'

                # 2. Return to Models window and click `slot2-backup-xhigh` -> expands 3-section row + verify 2-step A -> Models -> B deep link updates Usage & Quota (F2).
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Models'))?.click()")
                await wait_for("Boolean(document.querySelector('.mobs-table tbody .mobs-model-row'))", 'Models window did not remount')
                await ev("document.querySelector('.mobs-table tbody .mobs-model-row [data-mobs-open-detail=\"slot2-backup-xhigh\"]')?.click()")
                c_snap = await wait_for(
                    """(() => {
                        const det = document.querySelector('[data-rkey^="md:slot2-backup-xhigh"]');
                        if (!det) return null;
                        const txt = det.textContent || '';
                        const has3 = txt.includes('1. What it is') && txt.includes("2. What's going on") && txt.includes("3. How we've used it");
                        return has3 ? { txt, hasOpenUsage: Boolean(det.querySelector('[data-mobs-open-usage-row="slot2-backup-xhigh"]')) } : null;
                    })()""",
                    'Row click did not expand 3-section detail row for slot2-backup-xhigh',
                )
                assert c_snap['hasOpenUsage'] is True and '— (untracked)' not in c_snap['txt'] and '— (24h window)' not in c_snap['txt'], c_snap

                # F2: Open in Usage & Quota from row A (slot2-backup-xhigh -> slot=slot2) -> switch back to Models -> open from row B (slot1-pro-high -> mode=pools)
                await ev("document.querySelector('[data-mobs-open-usage-row=\"slot2-backup-xhigh\"]')?.click()")
                await wait_for(
                    "Boolean(document.querySelector('.w-win-tab.active')?.textContent?.includes('Usage') && document.querySelector('[data-widget=\"usage-quota\"]') && window.location.search.includes('slot=slot2'))",
                    'First deep link to Usage & Quota (A) did not apply',
                )
                await asyncio.sleep(0.15)
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Models'))?.click()")
                await wait_for(
                    "Boolean(document.querySelector('.w-win-tab.active')?.textContent?.includes('Models') && document.querySelector('.mobs-table tbody .mobs-model-row [data-mobs-open-detail=\"slot1-pro-high\"]'))",
                    'Models window did not become active with slot1-pro-high after A',
                )
                await asyncio.sleep(0.15)
                await ev("document.querySelector('.mobs-table tbody .mobs-model-row [data-mobs-open-detail=\"slot1-pro-high\"]')?.click()")
                await wait_for("Boolean(document.querySelector('[data-mobs-open-usage-row=\"slot1-pro-high\"]'))", 'slot1-pro-high row did not expand')
                await ev("document.querySelector('[data-mobs-open-usage-row=\"slot1-pro-high\"]')?.click()")
                await wait_for(
                    """(() => {
                        const uq = document.querySelector('[data-widget="usage-quota"]');
                        const paths = Array.from(document.querySelectorAll('[data-widget="usage-quota"] imp-timeseries-chart svg.imp-ts-svg path')).map(p => p.getAttribute('d') || '');
                        return Boolean(uq && window.location.search.includes('mode=pools') && window.location.search.includes('pool=') && !window.location.search.includes('slot2') && paths.some(d => d.startsWith('M ')));
                    })()""",
                    'Second deep link to Usage & Quota (B) stayed stuck on stale target A',
                )
                await asyncio.sleep(0.15)
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Models'))?.click()")
                await wait_for("Boolean(document.querySelector('.w-win-tab.active')?.textContent?.includes('Models') && document.querySelector('.mobs-table tbody .mobs-model-row') && !document.querySelector('[data-widget=\"usage-quota\"]'))", 'Models window did not become active after B')
                await asyncio.sleep(0.15)

                # 3. Out-of-filter cue + scoped Models table subset recomputation via search/pills
                await ev("document.querySelector('.mobs-table tbody .mobs-model-row [data-mobs-open-detail=\"out-of-cfg-model\"]')?.click()")
                await wait_for(
                    "Boolean(document.querySelector('[data-rkey^=\"md:out-of-cfg-model\"]'))",
                    'Clicking out-of-cfg-model did not expand its row',
                )
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"in_config\"]')?.click()")
                cue = await wait_for(
                    "(() => { const el = document.querySelector('[data-mobs-out-of-filter=\"1\"]'); return el ? { present: true, text: el.textContent || '' } : null; })()",
                    'Out-of-filter cue did not appear',
                )
                assert 'out-of-cfg-model' in cue['text'], f'Out-of-filter cue text mismatch: {cue}'
                await ev("document.querySelector('[data-mobs-out-of-filter=\"1\"] button')?.click()")
                await wait_for(
                    "!document.querySelector('[data-mobs-out-of-filter=\"1\"]')",
                    'Clearing out-of-filter cue did not restore visibility',
                )

                # Narrow Models view via <imp-filter-bar> search to 1 model (`slot2-backup-xhigh`) and verify scoped row count & result count recompute
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.value = 'slot2-backup-xhigh';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                filtered_grp = await wait_for(
                    """(() => {
                        const rows = Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row:not(.hidden):not([hidden])'));
                        const showing = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-count')?.textContent?.trim() || '';
                        const rowIds = rows.map(r => r.querySelector('[data-mobs-open-detail]')?.getAttribute('data-mobs-open-detail') || '');
                        return rows.length === 1 && showing === '1' ? { rows: rows.length, showing, rowIds } : null;
                    })()""",
                    'Filtering Models view to slot2-backup-xhigh did not narrow visible rows/showing count',
                )
                assert filtered_grp['rowIds'] == ['slot2-backup-xhigh'], f'Unexpected filtered row: {filtered_grp}'
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.value = '';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                restored_cnt = await wait_for(
                    """(() => {
                        const vis = Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row:not(.hidden):not([hidden])')).map(r => r.querySelector('[data-mobs-open-detail]')?.getAttribute('data-mobs-open-detail'));
                        const uniq = new Set(vis.filter(Boolean));
                        const showing = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-count')?.textContent?.trim() || '';
                        return uniq.size === 4 && showing === '4' ? { vis, uniq: Array.from(uniq), showing } : null;
                    })()""",
                    'Clearing search did not restore all 4 unique models',
                )
                # Provider-neutral lane merging collapses slot1-pro-high's 3 primary:* buckets
                # (prod, edge, iso) into 1 multi-lane row; verify all 4 unique rows and all 3 lanes.
                assert len(restored_cnt['uniq']) == 4 and len(restored_cnt['vis']) == 4, restored_cnt
                await ev("document.querySelector('[data-rkey=\"m:slot1-pro-high\"] [data-mobs-open-detail=\"slot1-pro-high\"]')?.click()")
                slot1_lanes = await wait_for(
                    "(() => { const n = document.querySelectorAll('[data-rkey=\"md:slot1-pro-high\"] .mobs-surface-lane').length; return n > 0 ? n : null; })()",
                    'Expanded slot1-pro-high did not render merged surface lanes',
                )
                assert slot1_lanes == 3, f'Expected 3 merged primary:* lanes, got {slot1_lanes}'

                # 5. Scoped `Cmd-Slot` & `Surfaces` DOM numerical equality: scopedHeader == Σ(slotCards) == Σ(childVariantRows)
                await ev("document.querySelector('[data-mobs-view=\"slots\"]')?.click()")
                await wait_for(
                    "Boolean(document.querySelector('[data-mobs-slots-scope-hdr]') && document.querySelectorAll('.mobs-slot-card').length === 2)",
                    'Cmd-Slots view did not render 2 slot cards',
                )
                await ev("document.querySelectorAll('.mobs-slot-variants').forEach(d => { d.open = true; })")
                slots_dom = await ev("""(() => {
                    const hdr = document.querySelector('[data-mobs-slots-scope-hdr]')?.textContent || '';
                    const cards = Array.from(document.querySelectorAll('.mobs-slot-card')).map(c => ({
                        id: c.dataset.slotId || '',
                        m1: c.querySelector('[data-compare-row="reqs_1h"] .mobs-cmp-mine')?.textContent || '',
                        a1: c.querySelector('[data-compare-row="reqs_1h"] .mobs-cmp-all')?.textContent || '',
                        m24: c.querySelector('[data-compare-row="reqs_24h"] .mobs-cmp-mine')?.textContent || '',
                        variants: Array.from(c.querySelectorAll('.mobs-slot-variants .mobs-slot-ep-row')).map(r => r.textContent || ''),
                    }));
                    return { hdr, cards };
                })()""")

                def parse_num(txt, pat):
                    m = re.search(pat, txt)
                    assert m, f'Pattern {pat} not found in {txt!r}'
                    val = float(m.group(1).replace(',', ''))
                    suf = (m.group(2) if m.lastindex and m.lastindex >= 2 else '') or ''
                    mult = {'K': 1_000, 'M': 1_000_000}.get(suf.upper(), 1)
                    return int(round(val * mult))

                hdr_m1 = parse_num(slots_dom['hdr'], r'Mine 1h:?\s*([\d,.]+)([KM])?\s*reqs')
                hdr_m24 = parse_num(slots_dom['hdr'], r'Mine 24h:?\s*([\d,.]+)([KM])?\s*reqs')
                hdr_a1 = parse_num(slots_dom['hdr'], r'All 1h:?\s*([\d,.]+)([KM])?\s*reqs')
                sum_cards_m1 = sum_cards_m24 = sum_cards_a1 = 0
                for c in slots_dom['cards']:
                    cm1 = parse_num(c['m1'], r'([\d,.]+)([KM])?')
                    cm24 = parse_num(c['m24'], r'([\d,.]+)([KM])?')
                    ca1 = parse_num(c['a1'], r'([\d,.]+)([KM])?')
                    sum_cards_m1 += cm1
                    sum_cards_m24 += cm24
                    sum_cards_a1 += ca1
                    vm1 = sum(parse_num(v, r'1h:\s*([\d,.]+)([KM])?\s*/') for v in c['variants'])
                    vm24 = sum(parse_num(v, r'24h:\s*([\d,.]+)([KM])?\s*/') for v in c['variants'])
                    va1 = sum(parse_num(v, r'1h:\s*[\d,.]+[KM]?\s*/\s*([\d,.]+)([KM])?\s*reqs') for v in c['variants'])
                    assert (cm1, cm24, ca1) == (vm1, vm24, va1), f'Slot {c["id"]} card {(cm1, cm24, ca1)} != Σ(variants) {(vm1, vm24, va1)}'
                assert (hdr_m1, hdr_m24, hdr_a1) == (sum_cards_m1, sum_cards_m24, sum_cards_a1), f'Scoped header {(hdr_m1, hdr_m24, hdr_a1)} != Σ(cards) {(sum_cards_m1, sum_cards_m24, sum_cards_a1)}'
                assert (hdr_m1, hdr_m24, hdr_a1) == (70, 200, 1700), f'Unexpected slot totals: {(hdr_m1, hdr_m24, hdr_a1)}'
                # Note: `buildSlotsView` in `models_advisor.ts` has no UI search/filter toolbar (`models_widget.ts:77`);
                # scoped `slot_rollups` narrowing is verified via `/api/quota/history?endpoint=secondary:edge` above.

                await ev("document.querySelector('[data-mobs-view=\"surfaces\"]')?.click()")
                surf_dom = await wait_for(
                    """(() => {
                        const hdr = document.querySelector('[data-mobs-surfaces-scope-hdr]')?.textContent || '';
                        const rows = Array.from(document.querySelectorAll('[data-mobs-surfaces-view="1"] tbody tr[data-surface-row]')).map(tr => ({
                            surface: tr.dataset.surfaceRow || '',
                            mineCell: tr.children[1]?.textContent || '',
                            allCell: tr.children[4]?.textContent || '',
                        }));
                        return rows.length >= 2 && hdr.includes('Mine 1h') ? { hdr, rows } : null;
                    })()""",
                    'Surfaces view did not render expected rows',
                )
                surf_hdr_m1 = parse_num(surf_dom['hdr'], r'Mine 1h:?\s*([\d,.]+)([KM])?\s*reqs')
                surf_hdr_m24 = parse_num(surf_dom['hdr'], r'Mine 24h:?\s*([\d,.]+)([KM])?\s*reqs')
                sum_surf_m1 = sum(parse_num(r['mineCell'], r'([\d,.]+)([KM])?\s*/') for r in surf_dom['rows'])
                sum_surf_m24 = sum(parse_num(r['mineCell'], r'/\s*([\d,.]+)([KM])?') for r in surf_dom['rows'])
                sum_surf_all1h = sum(
                    parse_num(r['allCell'], r'([\d,.]+)([KM])?')
                    for r in surf_dom['rows']
                    if re.search(r'[\d]', r['allCell'])
                )
                assert (surf_hdr_m1, surf_hdr_m24) == (sum_surf_m1, sum_surf_m24), f'Surfaces header {(surf_hdr_m1, surf_hdr_m24)} != Σ(rows) {(sum_surf_m1, sum_surf_m24)}'
                assert sum_surf_all1h == 1700, f'Surfaces All 1h sum {sum_surf_all1h} != 1700: {surf_dom}'
                await ev("document.querySelector('[data-mobs-view=\"models\"]')?.click()")
                await wait_for("Boolean(document.querySelector('.mobs-table tbody .mobs-model-row'))", 'Failed returning to Models view')

                # 6. Responsive overflow & console error check across 1920x2092, 1440x900, 443x511 in Light & Dark
                for theme in ['light', 'dark']:
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    for w, h in [(1920, 2092), (1440, 900), (443, 511), (390, 844)]:
                        await call('Emulation.setDeviceMetricsOverride', {'width': w, 'height': h, 'deviceScaleFactor': 1, 'mobile': w < 600})
                        for view in ['models', 'slots', 'surfaces']:
                            await ev(f"document.querySelector('[data-mobs-view=\"{view}\"]')?.click()")
                            ov = await wait_for(
                                f"""(() => {{
                                    const tabEl = document.querySelector('[data-mobs-view="{view}"]');
                                    const active = tabEl?.getAttribute('aria-selected') === 'true' || tabEl?.getAttribute('aria-pressed') === 'true';
                                    if (!active) return null;
                                    return {{ sw: document.documentElement.scrollWidth, iw: window.innerWidth }};
                                }})()""",
                                f'{theme} {w}x{h} {view} did not activate',
                            )
                            assert ov['sw'] <= ov['iw'], f'Horizontal overflow on {theme} {w}x{h} {view}: {ov}'

                assert not errs, f'Browser console/runtime errors detected: {errs}'

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "Wave 5D CDP reconciliation test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}

#[tokio::test]
async fn cls_layout_stability_regression_cdp() {
    let (_dir, db, store) = common::open_store("cls_layout_stability.db");
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    seed_reconciliation_store(&store, &db, now_ms);
    let mut bulk_models: Vec<serde_json::Value> = Vec::new();
    for i in 1..=60 {
        bulk_models.push(json!({
            "id": format!("model-cls-{i:03}"),
            "provider": if i % 3 == 0 { "provider-a" } else { "provider-b" },
            "status": if i % 4 == 0 { "low" } else { "live" },
            "available": true,
            "quota_bucket": "bucket-1"
        }));
    }
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("models".into()),
        tags: vec!["models".into()],
        body: json!({
            "models": bulk_models,
            "quota_buckets": [
                {"bucket_key": "bucket-1", "display_name": "Shared Bucket", "remaining_pct": 82.5, "regime": "windowed_pool"}
            ]
        }),
        ..Default::default()
    }).unwrap();
    for i in 1..=18 {
        store.node_put(&caller, impromptu_store::NodePutReq {
            id: Some(format!("task-cls-{i}")),
            tags: vec!["task".into()],
            body: json!({
                "title": format!("CLS probe task #{i} with realistic title length"),
                "status": if i <= 4 { "in_progress" } else if i <= 8 { "blocked" } else { "open" },
                "description": format!("Detailed description for task {i} with multiple lines of context.")
            }),
            ..Default::default()
        }).unwrap();
    }
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("impromptu-health".into()),
        tags: vec!["health".into()],
        body: json!({"strict_arch": true, "tests_passed": true, "oss_purity": true, "total_prod_loc": 12345, "total_test_loc": 6789, "crate_count": 11, "ts_files": 42}),
        ..Default::default()
    }).unwrap();
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("impromptu-roadmap".into()),
        tags: vec!["roadmap".into()],
        body: json!({"items": [{"id": "r1", "title": "Roadmap item 1", "status": "planned", "phase": "P1"}]}),
        ..Default::default()
    }).unwrap();
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("post-cls-1".into()),
        tags: vec!["post".into(), "general".into()],
        body: json!({"channel": "general", "author": "human", "text": "Root post 1 for CLS probe"}),
        ..Default::default()
    }).unwrap();
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("post-cls-2".into()),
        tags: vec!["post".into(), "general".into()],
        body: json!({"channel": "general", "author": "agent_alpha", "text": "Root post 2 for CLS probe with reply"}),
        ..Default::default()
    }).unwrap();
    store.node_put(&caller, impromptu_store::NodePutReq {
        id: Some("rep-cls-1".into()),
        tags: vec!["post".into(), "general".into()],
        body: json!({"channel": "general", "parent_id": "post-cls-2", "author": "agent_alpha", "text": "First reply inside thread"}),
        ..Default::default()
    }).unwrap();
    store.edge_put(&caller, "rep-cls-1", &impromptu_store::Handle::Node("post-cls-2".into())).unwrap();

    let mut cfg = with_tape_plugin(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

local_url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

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
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            return msg.get("result", {})
                async def ev(expr):
                    r = await asyncio.wait_for(call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}), timeout=8.0)
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
                    window.__clsPhase = [];
                    const rj = (r) => r ? {x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height)} : null;
                    const desc = (el) => {
                        if (!el) return null;
                        const tag = el.tagName;
                        const id = el.id ? '#' + el.id : '';
                        const cls = String(el.className || '').trim().split(/\\s+/).filter(Boolean).slice(0,3).join('.');
                        const dk = el.dataset ? (el.dataset.widget || el.dataset.paneKind || el.dataset.postId || el.dataset.nodeId || el.dataset.rkey || '') : '';
                        return tag + id + (cls ? '.' + cls : '') + (dk ? '[' + dk + ']' : '');
                    };
                    new PerformanceObserver((list) => {
                        for (const e of list.getEntries()) {
                            if (!e.hadRecentInput) {
                                window.__clsPhase.push({
                                    v: Number(e.value.toFixed(5)),
                                    t: Math.round(e.startTime),
                                    sources: (e.sources || []).map(s => ({
                                        node: desc(s.node),
                                        prev: rj(s.previousRect),
                                        curr: rj(s.currentRect),
                                    }))
                                });
                            }
                        }
                    }).observe({type: 'layout-shift', buffered: true});
                """})

                async def check_surface(name, w, h, mobile, theme, tab_name, wait_ready_js, actions, check_raf=False):
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 2 if mobile else 1, "mobile": mobile})
                    await call("Page.navigate", {"url": local_url})
                    for _ in range(50):
                        if await ev("document.readyState === 'complete' && document.documentElement.getAttribute('data-imp-boot') === 'ready' && Boolean(window.IMP) && document.querySelectorAll('.w-win-tab').length > 0"):
                            break
                        await asyncio.sleep(0.05)
                    await ev(f"localStorage.setItem('impromptu_theme', '{theme}'); document.documentElement.setAttribute('data-theme', '{theme}');")
                    await asyncio.sleep(0.3)
                    await ev("window.__clsPhase.splice(0)")
                    await ev(f"Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === {json.dumps(tab_name)})?.click()")
                    for _ in range(40):
                        if await ev(wait_ready_js):
                            break
                        await asyncio.sleep(0.05)
                    if check_raf:
                        raf_info = await ev("""new Promise(resolve => {
                            let prev = 0, maxDt = 0, endAt = 0;
                            function tick(now) {
                                if (prev > 0) {
                                    const dt = now - prev;
                                    if (dt > maxDt) maxDt = dt;
                                } else {
                                    endAt = now + 450;
                                }
                                prev = now;
                                if (now < endAt) requestAnimationFrame(tick);
                                else resolve({ maxDt: Number(maxDt.toFixed(1)) });
                            }
                            requestAnimationFrame(tick);
                        })""")
                        max_dt = raf_info["maxDt"]
                        assert max_dt <= 50.0, f"{name} post-mount rAF max_dt={max_dt}ms > 50ms: {raf_info}"
                    await asyncio.sleep(0.12)
                    sw = await ev("window.__clsPhase.splice(0)")
                    await asyncio.sleep(0.8)
                    post_sw = await ev("window.__clsPhase.splice(0)")
                    sw_cls = sum(x["v"] for x in (sw or []))
                    post_cls = sum(x["v"] for x in (post_sw or []))
                    assert sw_cls <= 0.02, f"{name} switch CLS={sw_cls:.4f} > 0.02: {sw}"
                    assert post_cls <= 0.02, f"{name} post-120ms CLS={post_cls:.4f} > 0.02: {post_sw}"
                    for act_name, js, wait_s, max_cls in actions:
                        await ev("window.__clsPhase.splice(0)")
                        await ev(js)
                        await asyncio.sleep(wait_s)
                        entries = await ev("window.__clsPhase.splice(0)")
                        tot = sum(x["v"] for x in (entries or []))
                        assert tot <= max_cls, f"{name}::{act_name} CLS={tot:.4f} > {max_cls}: {entries}"

                await check_surface(
                    "impromptu_desktop_dark", 1440, 900, False, "dark", "Impromptu",
                    "Boolean(document.querySelector('[data-widget=\"nodes\"]'))",
                    [
                        ("sse_add_task", """(async () => {
                            await fetch('/api/node', {method:'POST', headers:{'content-type':'application/json'}, body: JSON.stringify({id:'task-cls-99', tags:['task'], body:{title:'SSE task', status:'in_progress'}})});
                        })()""", 0.5, 0.02),
                        ("sse_update_task", """(async () => {
                            await fetch('/api/node', {method:'POST', headers:{'content-type':'application/json'}, body: JSON.stringify({id:'task-cls-1', tags:['task'], body:{title:'Updated task title much longer so it might wrap across lines in the list row', status:'blocked'}})});
                        })()""", 0.5, 0.02),
                    ]
                )
                await check_surface(
                    "models_desktop_dark", 1440, 900, False, "dark", "Models",
                    "Boolean(document.querySelector('.mobs-root'))",
                    [],
                    check_raf=True,
                )
                await check_surface(
                    "models_mobile_light", 390, 844, True, "light", "Models",
                    "Boolean(document.querySelector('.mobs-root'))",
                    [
                        ("subtab_slots", "Array.from(document.querySelectorAll('.mobs-root button,[role=\"tab\"]')).find(b => /slot/i.test(b.textContent||''))?.click()", 0.4, 0.02),
                        ("subtab_surfaces", "Array.from(document.querySelectorAll('.mobs-root button,[role=\"tab\"]')).find(b => /surface/i.test(b.textContent||''))?.click()", 0.4, 0.02),
                        ("subtab_catalog", "Array.from(document.querySelectorAll('.mobs-root button,[role=\"tab\"]')).find(b => /catalog/i.test(b.textContent||''))?.click()", 0.4, 0.02),
                        ("toggle_advisor", "document.querySelector('[data-mobs-advisor-toggle]')?.click()", 0.35, 0.02),
                        ("toggle_filters_open", "document.querySelector('[data-mobs-filters-toggle]')?.click()", 0.35, 0.005),
                        ("toggle_filters_close", "document.querySelector('[data-mobs-filters-toggle]')?.click()", 0.35, 0.005),
                    ]
                )
                await check_surface(
                    "channels_mobile_light", 390, 844, True, "light", "Channels",
                    "Boolean(document.querySelector('[data-widget=\"channel-feed\"] [data-post-id], [data-widget=\"channels\"]'))",
                    [
                        ("sse_new_post", """(async () => {
                            const b = JSON.stringify({id:'post-cls-m1', tags:['post','general'], body:{channel:'general', author:'agent_alpha', text:'Mobile SSE post arrival'}});
                            await fetch('/api/node', {method:'POST', headers:{'content-type':'application/json'}, body: b});
                        })()""", 0.5, 0.02),
                        ("sse_live_trace", """(async () => {
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:301, kind:'turn.start', payload:{}}}));
                            await new Promise(r => setTimeout(r, 120));
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:302, kind:'tool.call', payload:{name:'read_file', args:{path:'a.ts'}}}}));
                        })()""", 0.4, 0.02),
                    ]
                )
                await check_surface(
                    "slack_thread_desktop_dark", 1440, 900, False, "dark", "Channels",
                    "Boolean(document.querySelector('[data-widget=\"channel-feed\"] [data-post-id]'))",
                    [
                        ("open_thread", "document.querySelector('[data-widget=\"channel-feed\"] [data-post-id]')?.click()", 0.5, 0.02),
                        ("sse_thread_stream", """(async () => {
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:401, kind:'turn.start', payload:{}}}));
                            await new Promise(r => setTimeout(r, 120));
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:402, kind:'model.thought', payload:{text:'Thinking about CLS...'}}}));
                            await new Promise(r => setTimeout(r, 120));
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:403, kind:'tool.call', payload:{name:'edit_file', args:{path:'channel_views.ts'}}}}));
                            await new Promise(r => setTimeout(r, 120));
                            window.dispatchEvent(new CustomEvent('imp-trace-delta', {detail: {agent_id:'agent_alpha', seq:404, kind:'model.chunk', payload:{text:'Chunk 1\\n\\nChunk 2'}}}));
                        })()""", 0.5, 0.02),
                        ("sse_thread_reply", """(async () => {
                            const b = JSON.stringify({id:'rep-cls-thr2', tags:['post','general'], body:{channel:'general', parent_id:'post-cls-2', author:'agent_alpha', text:'New thread reply via SSE'}});
                            await fetch('/api/node', {method:'POST', headers:{'content-type':'application/json'}, body: b});
                        })()""", 0.5, 0.02),
                    ]
                )
        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&local_url]).await else {
        srv.shutdown().await;
        return;
    };
    assert!(
        out.status.success(),
        "CLS regression failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    srv.shutdown().await;
}

#[tokio::test]
async fn models_desktop_dark_cls_and_frame_pacing_cdp() {
    let (_dir, db, store) = common::open_store("models_desktop_dark_cls_raf.db");
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    seed_reconciliation_store(&store, &db, now_ms);

    let mut bulk_buckets = Vec::new();
    let mut bulk_models = Vec::new();
    for bi in 0..8usize {
        let bk = format!("primary:pool-cls-{bi:02}");
        bulk_buckets.push(QuotaBucket {
            bucket_key: bk.clone(),
            provider: "primary".into(),
            surface: "primary:edge".into(),
            rollup_group: None,
            bucket_id: format!("pool-cls-{bi:02}"),
            display_name: format!("Primary Shared Quota Pool #{bi:02}"),
            sharing_scope: if bi % 2 == 0 { "shared_account".into() } else { "isolated".into() },
            capacity: Some(1000.0),
            capacity_unit: Some("QPM/TPM".into()),
            window: Some("1m".into()),
            no_limit: bi % 5 == 0,
            remaining_fraction: Some(0.20 + ((bi % 7) as f64) * 0.10),
            remaining_units_est: Some(400.0),
            reset_time_ms: Some(now_ms + 1_800_000),
            burn_pct_per_hr: Some(3.5),
            delta_pct: Some(-1.2),
            meta: json!({ "shared_model_count": 12 }),
            updated_ms: now_ms,
        });
        for si in 0..2i64 {
            let ts = now_ms - (si + 1) * 300_000;
            append_quota_sample(
                &store,
                &caller,
                QuotaSample {
                    id: format!("{bk}:{ts}"),
                    ts_ms: ts,
                    bucket_key: bk.clone(),
                    remaining_fraction: Some(0.5 + ((si % 4) as f64) * 0.1),
                    ..Default::default()
                },
                now_ms,
            )
            .unwrap();
        }
    }
    for b in bulk_buckets {
        upsert_quota_bucket(&store, &caller, b).unwrap();
    }
    for i in 1..=247usize {
        let bi = i % 8;
        let bk = format!("primary:pool-cls-{bi:02}");
        // Deliberately make rows 1..18 short/compact and rows 19+ wider/varied so auto table layout
        // would resize columns across deferred rAF chunk appends if not fixed.
        let id = if i <= 18 {
            format!("m-{i:02}")
        } else if i % 4 == 0 {
            format!("model-catalog-very-long-variant-name-entry-{i:03}")
        } else {
            format!("model-cls-catalog-entry-{i:03}")
        };
        let status = if i % 7 == 0 { "low" } else if i % 11 == 0 { "cooldown" } else { "live" };
        let m = model_from_json(&json!({
            "id": id,
            "display_name": id,
            "provider": if i % 3 == 0 { "primary" } else { "secondary" },
            "surface": if i % 3 == 0 { "primary:edge" } else { "secondary:prod" },
            "bucket_id": format!("pool-cls-{bi:02}"),
            "status": status,
            "available": status != "cooldown",
            "no_limit": bi % 5 == 0,
            "meta": {
                "bucket_key": bk,
                "in_config": i % 2 == 0,
                "aggregate_reqs_1h": if i <= 18 { 10.0 } else { (i as f64) * 420.0 },
                "aggregate_rpm": if i <= 18 { 0.2 } else { (i as f64) * 7.0 },
                "aggregate_capacity_429_pct": if i % 9 == 0 { 12.5 } else { 0.0 },
                "aggregate_user_quota_429_pct": if i > 18 && i % 5 == 0 { 28.4 } else { 0.0 },
                "my_usage": {
                    "source": "collector",
                    "w1h": { "requests": if i <= 18 { 0 } else { i % 15 }, "rpm": ((i % 15) as f64) / 60.0, "tokens_in": 1200 * (i % 8), "tokens_out": 300 * (i % 8), "total_tokens": 1500 * (i % 8) },
                    "w24h": { "requests": if i <= 18 { 0 } else { (i % 25) * 4 }, "rpm": 0.05, "tokens_in": 4800 * (i % 8), "tokens_out": 1200 * (i % 8), "total_tokens": 6000 * (i % 8) }
                }
            }
        }))
        .unwrap();
        bulk_models.push(m);
    }
    upsert_models_for_provider(&store, &caller, "primary", &bulk_models, now_ms).unwrap();

    let mut cfg = with_tape_plugin(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

local_url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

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
            print("connecting ws", flush=True)
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            return msg.get("result", {})
                async def ev(expr):
                    r = await asyncio.wait_for(call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}), timeout=10.0)
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
                    window.__clsPhase = [];
                    const rj = (r) => r ? {x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height)} : null;
                    const desc = (el) => {
                        if (!el) return null;
                        const tag = el.tagName;
                        const id = el.id ? '#' + el.id : '';
                        const cls = String(el.className || '').trim().split(/\\s+/).filter(Boolean).slice(0,3).join('.');
                        const dk = el.dataset ? (el.dataset.rkey || el.dataset.modelId || '') : '';
                        return tag + id + (cls ? '.' + cls : '') + (dk ? '[' + dk + ']' : '');
                    };
                    new PerformanceObserver((list) => {
                        for (const e of list.getEntries()) {
                            if (!e.hadRecentInput) {
                                window.__clsPhase.push({
                                    v: Number(e.value.toFixed(5)),
                                    t: Math.round(e.startTime),
                                    sources: (e.sources || []).map(s => ({
                                        node: desc(s.node),
                                        prev: rj(s.previousRect),
                                        curr: rj(s.currentRect),
                                    }))
                                });
                            }
                        }
                    }).observe({type: 'layout-shift', buffered: true});
                """})
                for label, w, h, theme in [("desktop_dark", 1440, 900, "dark"), ("tablet_light", 768, 1024, "light"), ("mobile_dark", 390, 844, "dark")]:
                    is_mob = w <= 500
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": is_mob})
                    await call("Page.navigate", {"url": local_url})
                    for _ in range(50):
                        if await ev("document.readyState === 'complete' && document.documentElement.getAttribute('data-imp-boot') === 'ready' && Boolean(window.IMP) && document.querySelectorAll('.w-win-tab').length > 0"):
                            break
                        await asyncio.sleep(0.05)
                    await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                    await asyncio.sleep(0.15)
                    await ev(f"localStorage.setItem('impromptu_theme', '{theme}'); document.documentElement.setAttribute('data-theme', '{theme}');")
                    await asyncio.sleep(0.25)
                    await ev("window.__clsPhase.splice(0)")

                    # Mirror demo_audit: switch to Models, settle 450ms, then measure post-settle rAF(450ms) + 900ms idle DOM mutations & CLS
                    sw = await ev("""(async () => {
                        const t0 = performance.now();
                        Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Models')?.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 450));
                        return { syncMs: Number(syncMs.toFixed(1)) };
                    })()""")
                    sw_cls_entries = await ev("window.__clsPhase.splice(0)")
                    sw_cls = sum(x["v"] for x in (sw_cls_entries or []))

                    await ev("""(() => {
                        window.__idleMobsMutations = 0;
                        const target = document.querySelector('.mobs-root') || document.body;
                        if (window.__idleMobsObs) window.__idleMobsObs.disconnect();
                        window.__idleMobsObs = new MutationObserver((recs) => {
                            window.__idleMobsMutations += recs.length;
                        });
                        window.__idleMobsObs.observe(target, { childList: true, subtree: true, attributes: true });
                    })()""")

                    raf_info = await ev("""new Promise(resolve => {
                        const times = [];
                        const start = performance.now();
                        function step(t) {
                            times.push(t);
                            if (t - start >= 450) {
                                let maxDt = 0;
                                for (let i = 1; i < times.length; i++) {
                                    const dt = times[i] - times[i - 1];
                                    if (dt > maxDt) maxDt = dt;
                                }
                                resolve({ maxDt: Number(maxDt.toFixed(1)), frames: times.length });
                            } else {
                                requestAnimationFrame(step);
                            }
                        }
                        requestAnimationFrame(step);
                    })""")
                    await asyncio.sleep(0.45)
                    idle_mutations = await ev("(() => { window.__idleMobsObs?.disconnect(); return window.__idleMobsMutations || 0; })()")
                    post_cls_entries = await ev("window.__clsPhase.splice(0)")
                    post_cls = sum(x["v"] for x in (post_cls_entries or []))
                    row_count = await ev("document.querySelectorAll('.mobs-model-row').length")
                    horiz_overflow = await ev("Math.max(0, document.documentElement.scrollWidth - window.innerWidth)")
                    print(json.dumps({
                        "surface": label,
                        "syncMs": sw["syncMs"],
                        "sw_cls": sw_cls,
                        "post_cls": post_cls,
                        "idle_mutations": idle_mutations,
                        "raf_info": raf_info,
                        "row_count": row_count,
                        "horiz_overflow": horiz_overflow,
                    }), flush=True)

                    assert row_count >= 240, f"{label}: expected >= 240 rendered model rows after 450ms settle, got {row_count}"
                    assert idle_mutations == 0, f"{label}: expected 0 idle DOM mutations in [450ms..1350ms] window, got {idle_mutations}"
                    assert horiz_overflow == 0, f"{label}: horizontal overflow {horiz_overflow}px > 0"
                    assert sw["syncMs"] <= 50.0, f"{label} window_switch:models sync_ms={sw['syncMs']} > 50ms"
                    assert sw_cls <= 0.02, f"{label} switch CLS={sw_cls:.4f} > 0.02: {sw_cls_entries}"
                    assert post_cls <= 0.02, f"{label} post-mount CLS={post_cls:.4f} > 0.02: {post_cls_entries}"
                    assert raf_info["maxDt"] <= 50.0, f"{label} post-mount rAF maxDt={raf_info['maxDt']}ms > 50ms: {raf_info}"
        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&local_url]).await else {
        srv.shutdown().await;
        return;
    };
    println!(
        "models_desktop_dark metrics:\n{}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert!(
        out.status.success(),
        "models_desktop_dark CLS/rAF regression failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    srv.shutdown().await;
}

#[tokio::test]
async fn models_tablet_dark_window_switch_transition_cdp() {
    let (_dir, db, store) = common::open_store("models_tablet_dark_transition.db");
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    seed_reconciliation_store(&store, &db, now_ms);

    let mut bulk_buckets = Vec::new();
    let mut bulk_models = Vec::new();
    for bi in 0..16usize {
        let bk = format!("primary:pool-tr-{bi:02}");
        bulk_buckets.push(QuotaBucket {
            bucket_key: bk.clone(),
            provider: "primary".into(),
            surface: "primary:edge".into(),
            rollup_group: None,
            bucket_id: format!("pool-tr-{bi:02}"),
            display_name: format!("Primary Shared Quota Pool #{bi:02}"),
            sharing_scope: if bi % 2 == 0 { "shared_account".into() } else { "isolated".into() },
            capacity: Some(1000.0),
            capacity_unit: Some("QPM/TPM".into()),
            window: Some("1m".into()),
            no_limit: bi % 5 == 0,
            remaining_fraction: Some(0.20 + ((bi % 7) as f64) * 0.10),
            remaining_units_est: Some(400.0),
            reset_time_ms: Some(now_ms + 1_800_000),
            burn_pct_per_hr: Some(3.5),
            delta_pct: Some(-1.2),
            meta: json!({ "shared_model_count": 12 }),
            updated_ms: now_ms,
        });
    }
    for b in bulk_buckets {
        upsert_quota_bucket(&store, &caller, b).unwrap();
    }
    for i in 1..=247usize {
        let bi = i % 16;
        let bk = format!("primary:pool-tr-{bi:02}");
        let id = format!("model-tr-catalog-entry-{i:03}");
        let status = if i % 7 == 0 { "low" } else if i % 11 == 0 { "cooldown" } else { "live" };
        let m = model_from_json(&json!({
            "id": id,
            "display_name": id,
            "provider": if i % 3 == 0 { "primary" } else { "secondary" },
            "surface": if i % 3 == 0 { "primary:edge" } else { "secondary:prod" },
            "bucket_id": format!("pool-tr-{bi:02}"),
            "status": status,
            "available": status != "cooldown",
            "no_limit": bi % 5 == 0,
            "meta": {
                "bucket_key": bk,
                "in_config": i % 2 == 0,
                "aggregate_reqs_1h": (i as f64) * 420.0,
                "aggregate_rpm": (i as f64) * 7.0,
                "my_usage": {
                    "source": "collector",
                    "w1h": { "requests": i % 15, "rpm": ((i % 15) as f64) / 60.0, "tokens_in": 1200 * (i % 8), "tokens_out": 300 * (i % 8), "total_tokens": 1500 * (i % 8) },
                    "w24h": { "requests": (i % 25) * 4, "rpm": 0.05, "tokens_in": 4800 * (i % 8), "tokens_out": 1200 * (i % 8), "total_tokens": 6000 * (i % 8) }
                }
            }
        }))
        .unwrap();
        bulk_models.push(m);
    }
    upsert_models_for_provider(&store, &caller, "primary", &bulk_models, now_ms).unwrap();

    let mut cfg = with_tape_plugin(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

local_url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or os.environ.get("SWARM_TMPDIR") or None

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--disable-background-timer-throttling",
        "--disable-renderer-backgrounding",
        "--disable-backgrounding-occluded-windows",
        "--remote-debugging-port=0", f"--user-data-dir={prof}",
        "--window-size=768,1024", "about:blank"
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
            async with websockets.connect(page_ws, max_size=32_000_000) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            return msg.get("result", {})
                async def ev(expr):
                    r = await asyncio.wait_for(call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}), timeout=10.0)
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                cases = [
                    ("tablet_dark", 768, 1024, "dark"),
                    ("tablet_light", 768, 1024, "light"),
                    ("desktop_dark", 1440, 900, "dark"),
                    ("desktop_light", 1440, 900, "light"),
                    ("desktop_1280_dark", 1280, 800, "dark"),
                    ("mobile_dark", 390, 844, "dark"),
                    ("mobile_light", 390, 844, "light"),
                ]
                failures = []
                for idx, (label, w, h, theme) in enumerate(cases):
                    is_mob = w <= 500
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": is_mob})
                    await call("Page.navigate", {"url": local_url})
                    for _ in range(60):
                        if await ev("document.readyState === 'complete' && document.documentElement.getAttribute('data-imp-boot') === 'ready' && Boolean(window.IMP) && document.querySelectorAll('.w-win-tab').length > 0"):
                            break
                        await asyncio.sleep(0.05)
                    await ev(f"localStorage.setItem('impromptu_theme', '{theme}'); document.documentElement.setAttribute('data-theme', '{theme}');")
                    await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                    await asyncio.sleep(0.3)

                    # Measure cold first switch into Models (t0 -> rAF1 -> settled)
                    cold = await ev("""(async () => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Models');
                        const times = [];
                        let stop = false;
                        function pump(now) {
                            times.push(now);
                            if (!stop) requestAnimationFrame(pump);
                        }
                        await new Promise(r => requestAnimationFrame(() => { times.push(performance.now()); r(); }));
                        const t0 = performance.now();
                        requestAnimationFrame(pump);
                        tab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(r));
                        const raf1Ms = performance.now() - t0;
                        const deadline = performance.now() + 500;
                        while (performance.now() < deadline) {
                            if (document.querySelectorAll('.mobs-model-row').length >= 6 && tab.classList.contains('active')) break;
                            await new Promise(r => setTimeout(r, 8));
                        }
                        const visibleMs = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 600));
                        stop = true;
                        let maxDt = 0;
                        for (let i = 1; i < times.length; i++) {
                            const dt = times[i] - times[i - 1];
                            if (dt > maxDt) maxDt = dt;
                        }
                        return {
                            syncMs: Number(syncMs.toFixed(1)),
                            raf1Ms: Number(raf1Ms.toFixed(1)),
                            visibleMs: Number(visibleMs.toFixed(1)),
                            maxDt: Number(maxDt.toFixed(1)),
                            rows: document.querySelectorAll('.mobs-model-row').length,
                        };
                    })()""")

                    # Now switch away to Impromptu and back to Models (warm switch!)
                    await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                    await asyncio.sleep(0.25)

                    warm = await ev("""(async () => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Models');
                        const times = [];
                        let stop = false;
                        function pump(now) {
                            times.push(now);
                            if (!stop) requestAnimationFrame(pump);
                        }
                        await new Promise(r => requestAnimationFrame(() => { times.push(performance.now()); r(); }));
                        const t0 = performance.now();
                        requestAnimationFrame(pump);
                        tab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(r));
                        const raf1Ms = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 600));
                        stop = true;
                        let maxDt = 0;
                        for (let i = 1; i < times.length; i++) {
                            const dt = times[i] - times[i - 1];
                            if (dt > maxDt) maxDt = dt;
                        }
                        return {
                            syncMs: Number(syncMs.toFixed(1)),
                            raf1Ms: Number(raf1Ms.toFixed(1)),
                            maxDt: Number(maxDt.toFixed(1)),
                            rows: document.querySelectorAll('.mobs-model-row').length,
                        };
                    })()""")

                    # Verify idle SSE snapshot clone produces 0 DOM mutations in .mobs-root and filter clear keeps <= 34ms rAF pacing.
                    idle_and_clear = await ev("""(async () => {
                        const root = document.querySelector('.mobs-root');
                        let idleMut = 0;
                        const mo = new MutationObserver((recs) => { idleMut += recs.length; });
                        if (root) mo.observe(root, { childList: true, subtree: true, attributes: true, characterData: true });
                        const st = window.IMP?.state?.();
                        if (st && typeof window.__IMP_MODELS_DATA?.rerenderCurrent === 'function') {
                            for (let k = 0; k < 3; k++) {
                                const clone = JSON.parse(JSON.stringify(st));
                                clone.server_now_ms = Date.now() + k * 1000;
                                if (typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
                                    window.TMUX_APPLY_SNAPSHOT(clone, false);
                                } else {
                                    window.__IMP_MODELS_DATA.rerenderCurrent();
                                }
                                await new Promise(r => setTimeout(r, 80));
                            }
                        }
                        mo.disconnect();

                        const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                        let clearMaxDt = 0;
                        let restoredRows = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                        if (inp) {
                            inp.value = 'claude';
                            inp.dispatchEvent(new Event('input', { bubbles: true }));
                            await new Promise(r => setTimeout(r, 200));
                            const times = [];
                            let stop = false;
                            function pump(now) {
                                times.push(now);
                                if (!stop) requestAnimationFrame(pump);
                            }
                            await new Promise(r => requestAnimationFrame(() => { times.push(performance.now()); r(); }));
                            requestAnimationFrame(pump);
                            inp.value = '';
                            inp.dispatchEvent(new Event('input', { bubbles: true }));
                            await new Promise(r => setTimeout(r, 250));
                            stop = true;
                            for (let i = 1; i < times.length; i++) {
                                const dt = times[i] - times[i - 1];
                                if (dt > clearMaxDt) clearMaxDt = dt;
                            }
                            restoredRows = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                        }
                        return { idleMut, clearMaxDt: Number(clearMaxDt.toFixed(1)), restoredRows };
                    })()""")

                    print(json.dumps({"label": label, "cold": cold, "warm": warm, "idle_and_clear": idle_and_clear}), flush=True)
                    if not (cold["rows"] >= 240 and warm["rows"] >= 240):
                        failures.append(f"{label} rows: cold={cold['rows']} warm={warm['rows']}")
                    if not (cold["syncMs"] < 60.0 and cold["raf1Ms"] < 80.0 and cold["maxDt"] <= 52.0):
                        failures.append(f"{label} cold: {cold}")
                    if not (warm["syncMs"] < 60.0 and warm["raf1Ms"] < 80.0 and warm["maxDt"] <= 52.0):
                        failures.append(f"{label} warm: {warm}")
                    if idle_and_clear["idleMut"] > 0:
                        failures.append(f"{label} idle SSE mutations: {idle_and_clear}")
                    if idle_and_clear["clearMaxDt"] > 52.0 or idle_and_clear["restoredRows"] < 240:
                        failures.append(f"{label} filter_clear: {idle_and_clear}")
                assert not failures, "Transitions regressed:\n" + "\n".join(failures)
        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&local_url]).await else {
        srv.shutdown().await;
        return;
    };
    println!(
        "models_tablet_dark_transition metrics:\n{}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert!(
        out.status.success(),
        "models_tablet_dark_window_switch_transition_cdp failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    srv.shutdown().await;
}

#[tokio::test]
async fn models_desktop_dark_cls_stability_cdp() {
    let (_dir, db, store) = common::open_store("models_desktop_dark_cls_stability.db");
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();
    seed_reconciliation_store(&store, &db, now_ms);

    let mut bulk_models = Vec::new();
    for i in 0..250 {
        let id = format!("cls-model-{i:03}");
        let m = model_from_json(&json!({
            "id": id,
            "provider": "primary",
            "surface": "primary:prod",
            "bucket_key": if i % 2 == 0 { "primary:prod:pool-a" } else { "primary:edge:pool-b" },
            "status": if i % 11 == 0 { "degraded" } else { "live" },
            "available": true,
            "meta": {
                "usage_summary": {
                    "source": "collector",
                    "w1h": {
                        "requests": (i % 15) + 1,
                        "rpm": ((i % 15) as f64) / 60.0,
                        "tokens_in": 1200 * ((i % 8) + 1),
                        "tokens_out": 300 * ((i % 8) + 1),
                        "total_tokens": 1500 * ((i % 8) + 1)
                    },
                    "w24h": {
                        "requests": ((i % 25) + 1) * 4,
                        "rpm": 0.05,
                        "tokens_in": 4800 * ((i % 8) + 1),
                        "tokens_out": 1200 * ((i % 8) + 1),
                        "total_tokens": 6000 * ((i % 8) + 1)
                    }
                }
            }
        }))
        .unwrap();
        bulk_models.push(m);
    }
    upsert_models_for_provider(&store, &caller, "primary", &bulk_models, now_ms).unwrap();

    let mut cfg = with_tape_plugin(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 25;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let local_url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

local_url = sys.argv[1]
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
            async with websockets.connect(page_ws, max_size=32_000_000) as ws:
                rid = 0
                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            return msg.get("result", {})
                async def ev(expr):
                    r = await asyncio.wait_for(call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}), timeout=10.0)
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
                    window.__clsTotal = 0;
                    try {
                        const po = new PerformanceObserver((list) => {
                            for (const entry of list.getEntries()) {
                                if (!entry.hadRecentInput) window.__clsTotal += entry.value || 0;
                            }
                        });
                        po.observe({ type: 'layout-shift', buffered: true });
                    } catch {}
                    window.__clsReset = () => { window.__clsTotal = 0; };
                    window.__clsGet = () => Number((window.__clsTotal || 0).toFixed(4));
                """})
                await call("Page.navigate", {"url": local_url})
                for _ in range(60):
                    if await ev("document.readyState === 'complete' && Boolean(window.IMP) && document.querySelectorAll('.w-win-tab').length > 0"):
                        break
                    await asyncio.sleep(0.05)
                await ev("localStorage.setItem('impromptu_theme', 'dark'); document.documentElement.setAttribute('data-theme', 'dark');")
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                await asyncio.sleep(0.35)

                # Reset right after clicking Models tab (matching demo_audit capture_surface flow) + also measure across full Models switch -> chunk -> history fetch.
                await ev("window.__clsReset()")
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Models')?.click()")
                for _ in range(50):
                    if await ev("document.querySelectorAll('.mobs-model-row').length >= 16"):
                        break
                    await asyncio.sleep(0.02)
                await asyncio.sleep(1.2)
                render_cls = await ev("window.__clsGet()")
                hdr_height = await ev("document.querySelector('.mobs-hdr')?.getBoundingClientRect().height || 0")
                row_count = await ev("document.querySelectorAll('.mobs-model-row').length")

                # Simulate live SSE update ticks changing config_source, model metrics, and status badges.
                await ev("window.__clsReset()")
                await ev("""(async () => {
                    const st = window.IMP?.state?.();
                    if (st && typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
                        for (let tick = 1; tick <= 3; tick++) {
                            const next = JSON.parse(JSON.stringify(st));
                            next.server_now_ms = Date.now() + tick * 12000;
                            next.config_source = 'config/providers/primary/models/very_long_model_config_path_name_for_cls_test_' + tick + '.toml';
                            if (Array.isArray(next.models)) {
                                for (let i = 0; i < Math.min(12, next.models.length); i++) {
                                    const m = next.models[i];
                                    if (!m.meta) m.meta = {};
                                    if (!m.meta.usage_summary) m.meta.usage_summary = {};
                                    m.meta.usage_summary.w1h = { requests: 100 + tick * 17 + i, rpm: 12.5 + tick, tokens_in: 500000, tokens_out: 45000, total_tokens: 545000 };
                                    if (tick === 2 && i === 3) {
                                        m.status = 'degraded';
                                    }
                                }
                            }
                            window.TMUX_APPLY_SNAPSHOT(next, false);
                            await new Promise(r => setTimeout(r, 150));
                        }
                    }
                    await new Promise(r => setTimeout(r, 350));
                })()""")
                sse_cls = await ev("window.__clsGet()")
                hdr_height_after_sse = await ev("document.querySelector('.mobs-hdr')?.getBoundingClientRect().height || 0")

                print(json.dumps({
                    "render_cls": render_cls,
                    "sse_cls": sse_cls,
                    "hdr_height": hdr_height,
                    "hdr_height_after_sse": hdr_height_after_sse,
                    "row_count": row_count,
                }))
                assert row_count >= 250, f"expected >=250 rows, got {row_count}"
                assert render_cls <= 0.020, f"Models initial render CLS {render_cls} > 0.020"
                assert sse_cls <= 0.020, f"Models SSE tick CLS {sse_cls} > 0.020"
                assert hdr_height <= 46 and hdr_height_after_sse <= 46, f"Header wrapped: {hdr_height} -> {hdr_height_after_sse}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    let Some(out) = run_cdp_python_script_exclusive(script, &[&local_url]).await else {
        srv.shutdown().await;
        return;
    };
    println!(
        "models_desktop_dark_cls_stability_cdp metrics:\n{}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
    assert!(
        out.status.success(),
        "models_desktop_dark_cls_stability_cdp failed!\nSTDOUT:\n{}\nSTDERR:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    srv.shutdown().await;
}
