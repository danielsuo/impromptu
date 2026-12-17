//! Chrome CDP E2E + bundle tests for upgraded `W['models']` Observatory widget (`plugins/models/`).

mod common;

use common::*;
use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, ModelMeta, ModelProbe, QuotaBucket, QuotaSample,
};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_ui::ServerConfig;
use impromptu_ui::MODELS_WIDGET_JS;

fn seed_observatory_store(store: &Store, _db_path: &std::path::Path, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    let caller = Caller::new("models-cdp-test");

    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "provider-a:bucket-shared".into(),
            provider: "provider-a".into(),
            surface: "primary".into(),
            rollup_group: None,
            bucket_id: "bucket-shared".into(),
            display_name: "Primary Units Daily".into(),
            sharing_scope: "shared".into(),
            capacity: Some(100_000_000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.08),
            remaining_units_est: Some(8_000_000.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(14.5),
            delta_pct: Some(-3.0),
            meta: json!({"how_usage_affects_quota": ["Weighted tokens: 2x in, 10x out"]}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "provider-a:bucket-isolated".into(),
            provider: "provider-a".into(),
            surface: "sandbox".into(),
            rollup_group: None,
            bucket_id: "bucket-isolated".into(),
            display_name: "Sandbox Pool".into(),
            sharing_scope: "isolated".into(),
            capacity: Some(50_000_000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.88),
            remaining_units_est: Some(44_000_000.0),
            reset_time_ms: Some(now_ms + 7_200_000),
            burn_pct_per_hr: Some(1.1),
            delta_pct: Some(-0.2),
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "provider-b:internal-unlimited".into(),
            provider: "provider-b".into(),
            surface: "gateway".into(),
            rollup_group: None,
            bucket_id: "internal-unlimited".into(),
            display_name: "Provider B Internal".into(),
            sharing_scope: "unthrottled".into(),
            capacity: None,
            capacity_unit: None,
            window: None,
            no_limit: true,
            remaining_fraction: Some(1.0),
            remaining_units_est: None,
            reset_time_ms: None,
            burn_pct_per_hr: None,
            delta_pct: None,
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    for (offset, frac) in [(3_600_000, 0.25), (1_800_000, 0.14), (0, 0.08)] {
        append_quota_sample(
            store,
            &caller,
            QuotaSample {
                id: format!("provider-a:bucket-shared:{}", now_ms - offset),
                bucket_key: "provider-a:bucket-shared".into(),
                ts_ms: now_ms - offset,
                remaining_fraction: Some(frac),
                tokens_in: 1500,
                tokens_cached: 500,
                tokens_out: 400,
                tokens_thought: 100,
                requests: 3,
                errors_429: 1,
                latency_p50_ms: Some(145.0),
            },
            now_ms,
        )
        .unwrap();
    }
    for (offset, frac) in [(3_600_000, 0.92), (0, 0.88)] {
        append_quota_sample(
            store,
            &caller,
            QuotaSample {
                id: format!("provider-a:bucket-isolated:{}", now_ms - offset),
                bucket_key: "provider-a:bucket-isolated".into(),
                ts_ms: now_ms - offset,
                remaining_fraction: Some(frac),
                tokens_in: 600,
                tokens_cached: 200,
                tokens_out: 150,
                tokens_thought: 0,
                requests: 2,
                errors_429: 0,
                latency_p50_ms: Some(82.0),
            },
            now_ms,
        )
        .unwrap();
    }

    let mut meta_sonnet = json!({
        "slot_family": "pro",
        "slot_label": "Slot 2 · Pro",
        "slot_tier": "pro"
    });
    ModelMeta {
        bucket_key: Some("provider-a:bucket-shared".into()),
        aliases: vec!["sonnet-4-6".into()],
        in_config: true,
        cost_shorthand: Some("2x/10x".into()),
        probes: vec![ModelProbe {
            target: "primary".into(),
            status: "429_exhausted".into(),
            http_status: Some(429),
            latency_ms: Some(145),
            detail: Some("Reset in 120s".into()),
            probed_at_ms: Some(now_ms),
        }],
        ..Default::default()
    }
    .merge_into(&mut meta_sonnet);

    let mut meta_beta = json!({});
    ModelMeta {
        bucket_key: Some("provider-a:bucket-isolated".into()),
        in_config: true,
        cost_shorthand: Some("1 req/turn".into()),
        cost_summary: Some("1 req / turn".into()),
        probes: vec![ModelProbe {
            target: "sandbox".into(),
            status: "live".into(),
            http_status: Some(200),
            latency_ms: Some(82),
            detail: Some("OK".into()),
            probed_at_ms: Some(now_ms),
        }],
        ..Default::default()
    }
    .merge_into(&mut meta_beta);

    let mut meta_unlimited = json!({
        "sheddable": true,
        "aggregate_reqs_1h": 12600.0,
        "aggregate_rpm": 210.0,
        "aggregate_throttled_1h": 300.0,
        "aggregate_throttle_pct": 2.38,
        "aggregate_error_pct": 2.38,
        "aggregate_scope": "all_users_1h"
    });
    ModelMeta {
        bucket_key: Some("provider-b:internal-unlimited".into()),
        in_config: false,
        ..Default::default()
    }
    .merge_into(&mut meta_unlimited);

    let m_sonnet = model_from_json(&json!({
        "id": "claude-sonnet-4-6",
        "display_name": "Claude Sonnet 4.6",
        "provider": "provider-a",
        "surface": "primary",
        "bucket_id": "bucket-shared",
        "status": "429_exhausted",
        "available": false,
        "cooldown_until": now_ms + 120_000,
        "last_error": "HTTP 429 quota exhausted",
        "probe_detail": "streamGenerateContent returned 429",
        "max_tokens": 200_000,
        "max_output_tokens": 16_000,
        "meta": meta_sonnet,
    }))
    .unwrap();
    let m_beta = model_from_json(&json!({
        "id": "gemini-2.5-flash",
        "display_name": "Gemini 2.5 Flash",
        "provider": "provider-a",
        "surface": "sandbox",
        "bucket_id": "bucket-isolated",
        "status": "live",
        "available": true,
        "max_tokens": 1_000_000,
        "max_output_tokens": 65_000,
        "meta": meta_beta,
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "provider-a", &[m_sonnet, m_beta], now_ms)
        .unwrap();

    let m_unlimited = model_from_json(&json!({
        "id": "provider-b-unlimited",
        "display_name": "Provider B Unlimited",
        "provider": "provider-b",
        "surface": "gateway",
        "bucket_id": "internal-unlimited",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": meta_unlimited,
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "provider-b", &[m_unlimited], now_ms).unwrap();

    upsert_agent(
        store,
        "agent_a",
        "worker",
        Some("task-1"),
        Some(json!({"model": "claude-sonnet-4-6"})),
        Some(json!({"runtime_model": "claude-sonnet-4-6"})),
    );
    upsert_agent(
        store,
        "agent_b",
        "worker",
        None,
        Some(json!({"model": "gemini-2.5-flash"})),
        Some(json!({"runtime_model": "gemini-2.5-flash"})),
    );

    ensure_usage_tables(store).unwrap();
    append_usage_batch(
        store,
        &caller,
        &[
            UsageRecord {
                id: "m1".into(),
                ts_ms: now_ms - 60_000,
                agent_id: "agent_a".into(),
                provider: "provider-a".into(),
                endpoint: "primary".into(),
                bucket_key: "provider-a:bucket-shared".into(),
                model: "claude-sonnet-4-6".into(),
                requests: 1,
                tokens_in: 1500,
                tokens_cached: 500,
                tokens_out: 400,
                tokens_thought: 100,
                latency_ms: Some(145),
                source: "live".into(),
                ..Default::default()
            },
            UsageRecord {
                id: "m2".into(),
                ts_ms: now_ms - 30_000,
                agent_id: "agent_a".into(),
                provider: "provider-a".into(),
                endpoint: "primary".into(),
                bucket_key: "provider-a:bucket-shared".into(),
                model: "claude-sonnet-4-6".into(),
                requests: 1,
                errors_429: 1,
                http_status: Some(429),
                latency_ms: Some(145),
                source: "live".into(),
                ..Default::default()
            },
            UsageRecord {
                id: "m3".into(),
                ts_ms: now_ms - 15_000,
                agent_id: "agent_b".into(),
                provider: "provider-b".into(),
                endpoint: "gateway".into(),
                bucket_key: "provider-b:internal-unlimited".into(),
                model: "provider-b:provider-b-unlimited".into(),
                requests: 7,
                tokens_in: 700,
                tokens_out: 100,
                latency_ms: Some(90),
                source: "live".into(),
                ..Default::default()
            },
        ],
    )
    .unwrap();
}

#[test]
fn models_widget_bundle_contains_observatory_contracts() {
    for needle in [
        "kind: 'models'",
        "registerWidget",
        "/api/quota/history?window=24h",
        "24h remaining %",
        "/api/models/refresh",
        "/api/agents/bulk",
        "preserveDom",
        "data-mobs-root",
        "mobs-sparkline",
        "Switch Advisor",
        "Status Detail",
        "createFilterBar",
        "createBanner",
        "evaluateFilterAst",
        "createStateCard",
        "mobsQuery",
        "mobsChips",
        "mobsGroupBy",
        "mobsSort",
        "mobs-table",
        "mobs-star-btn",
        "imp:mobs:starred:",
        "resolveBucketForModel",
        "scaleX(",
        "mobs-quota-headline",
        "formatQuotaHeadline",
        "dedupeCostParts",
        "formatModelLimits",
        "Limits & Headroom",
        "Context: ",
        "effectiveProvider",
        "mobs-status",
        "mobs-quota-lanes-summary",
        "shortLaneLabel",
        "createSkeleton",
        "content-visibility: auto",
        "tabular-nums",
        "applyFlatFilterInPlace",
        "Usage (Mine / Total)",
        "mobs-mine-total-row",
        "1. What it is",
        "2. What's going on",
        "3. How we've used it",
        "Open in Usage & Quota",
        "Switch Agents",
        "% cap-429",
    ] {
        assert!(
            MODELS_WIDGET_JS.contains(needle),
            "MODELS_WIDGET_JS missing expected contract `{needle}`"
        );
    }
    for forbidden in [
        "/api/models/probe",
        "Run Live Probe",
        "data-rkey=\"probe:",
        "mobs-adv-list",
        "mobs-adv-row",
        "parseModelOmnibarQuery",
        "getOmnibarCandidates",
        "mobs-omnibar",
        "mobs-filter-pill",
        "mobs-sort-row",
        "buildKpis",
        "No active agents",
        "mobs-provider-sel",
        "Cmd-Slots (",
        "data-mobs-provider",
        "mobs-pill",
        "mkPill",
        "__IMP_MODEL_DETAIL",
        "openModelDetail",
        "kind: 'model-detail'",
        "kind: 'model-usage'",
    ] {
        assert!(
            !MODELS_WIDGET_JS.contains(forbidden),
            "MODELS_WIDGET_JS must not contain removed contract `{forbidden}`"
        );
    }
}

async fn run_models_cdp_body(url: &str, body_py: &str) -> bool {
    let script = format!(
        r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(dir=os.environ.get("SWARM_TMP_ROOT") or None, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={{prof}}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({{"id": cid, "method": method, "params": params or {{}}}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                async def ev(expr):
                    r = await call("Runtime.evaluate", {{"expression": expr, "returnByValue": True}})
                    assert "exceptionDetails" not in r, f"JS exception in CDP eval: {{r}}"
                    return r.get("result", {{}}).get("value")
                async def snap_png(name):
                    sdir = os.environ.get("MODELS_SCREENSHOT_DIR")
                    if not sdir:
                        return
                    os.makedirs(sdir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {{"format": "png"}})
                    with open(os.path.join(sdir, name), "wb") as fh:
                        fh.write(base64.b64decode(res["data"]))
{body}
                assert not errs, f"Unexpected JS runtime exceptions: {{errs}}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#,
        body = body_py
    );
    if let Some(out) = run_cdp_python_script(&script, &[url]).await {
        assert!(
            out.status.success(),
            "CDP models_widget test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        true
    } else {
        false
    }
}

#[tokio::test]
async fn models_widget_observatory_cdp_e2e() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_cdp.db",
        |store, db| seed_observatory_store(store, db, store.now_ms()),
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    ok = await ev("(() => { const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 3); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models flat table did not render"

                # 1. Default flat table: 0 pre-formed .mobs-bucket cards, 3 collapsed summary rows (no sparklines/prose/endpoints),
                #    single compact Expand All toggle in toolbar, 1 crisp status/headroom pill per row.
                snap = await ev("""(() => {
                    const kpiCnt = document.querySelectorAll('.mobs-root .imp-kpi-strip').length;
                    const filterBarCnt = document.querySelectorAll('[data-mobs-filter-bar="1"]').length;
                    const bucketCnt = document.querySelectorAll('.mobs-bucket').length;
                    const tableCnt = document.querySelectorAll('.mobs-table').length;
                    const detailRowCnt = document.querySelectorAll('.mobs-model-detail-row').length;
                    const ths = Array.from(document.querySelectorAll('.mobs-table thead th')).map(e => (e.textContent || '').trim());
                    const rows = Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row')).map(r => {
                        const tds = Array.from(r.children).map(c => c.className);
                        const modelTxt = r.querySelector('.mobs-td-model')?.textContent || '';
                        const quotaTxt = r.querySelector('.mobs-td-quota')?.textContent || '';
                        const costTxt = r.querySelector('.mobs-td-cost')?.textContent || '';
                        const rect = r.getBoundingClientRect();
                        return {
                            id: r.getAttribute('data-rkey'),
                            expanded: r.getAttribute('data-expanded'),
                            tds, modelTxt, quotaTxt, costTxt,
                            h: Math.round(rect.height),
                            hasSpark: Boolean(r.querySelector('.mobs-sparkline')),
                        };
                    });
                    const toolbarBtns = Array.from(document.querySelectorAll('.mobs-toolbar-card button')).map(b => b.textContent);
                    const bucketsWrapTxt = document.querySelector('.mobs-buckets')?.textContent || '';
                    const adv = document.querySelector('.mobs-advisor')?.textContent || '';
                    const advBannerCnt = document.querySelectorAll('.mobs-advisor imp-banner').length;
                    const advListCnt = document.querySelectorAll('.mobs-adv-list, .mobs-adv-row').length;
                    const statusDetailsCnt = document.querySelectorAll('.mobs-status-details').length;
                    const sparkCnt = document.querySelectorAll('.mobs-sparkline').length;
                    const resetTagsCnt = document.querySelectorAll('[data-mobs-reset="1"]').length;
                    const sortVal = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-sort')?.value || '';
                    return { kpiCnt, filterBarCnt, bucketCnt, tableCnt, detailRowCnt, ths, rows, toolbarBtns, bucketsWrapTxt, adv, advBannerCnt, advListCnt, statusDetailsCnt, sparkCnt, resetTagsCnt, sortVal, sw: document.documentElement.scrollWidth, iw: window.innerWidth };
                })()""")
                assert snap["kpiCnt"] == 0 and snap["filterBarCnt"] == 1, f"Models must drop legacy KPI strip and mount <imp-filter-bar>: {snap}"
                assert snap["bucketCnt"] == 0 and snap["tableCnt"] == 1, f"Default view must be flat table without pre-formed buckets: {snap}"
                assert snap["detailRowCnt"] == 0 and snap["sparkCnt"] == 0 and snap["statusDetailsCnt"] == 0 and snap["resetTagsCnt"] == 0, f"Rows must start collapsed by default: {snap}"
                assert "Expand All" in snap["toolbarBtns"] and "Collapse All" not in snap["toolbarBtns"], snap["toolbarBtns"]
                assert snap["ths"] == ["★", "Model", "Quota & Status", "Usage (Mine / Total)", "Limits & Headroom", ""], snap["ths"]
                assert [r["id"] for r in snap["rows"]] == ["m:gemini-2.5-flash", "m:provider-b-unlimited", "m:claude-sonnet-4-6"], snap["rows"]
                for r in snap["rows"]:
                    assert r["expanded"] == "false" and r["hasSpark"] is False and r["h"] <= 56, r
                    assert r["tds"] == ["mobs-td-star", "mobs-td-model", "mobs-td-quota", "mobs-td-usage", "mobs-td-cost", "mobs-td-toggle"], r
                    assert "in /" not in r["modelTxt"] and "Context:" not in r["costTxt"], r
                assert "Live · 88% left" in snap["rows"][0]["quotaTxt"] and "88% left" in snap["rows"][0]["costTxt"], snap["rows"][0]
                assert "Live · Unmetered" in snap["rows"][1]["quotaTxt"], snap["rows"][1]
                assert ("Cooldown" in snap["rows"][2]["quotaTxt"] or "429" in snap["rows"][2]["quotaTxt"]) and "8% left" in snap["rows"][2]["quotaTxt"], snap["rows"][2]
                assert snap["advListCnt"] == 0 and snap["advBannerCnt"] >= 1 and "P0" in snap["adv"] and "1 agent degraded" in snap["adv"], snap
                assert "@agent_a" not in snap["bucketsWrapTxt"] and "@agent_b" not in snap["bucketsWrapTxt"], snap
                assert snap["sortVal"] == "status", snap
                assert "7 / — reqs · 800 / — tok" in snap["bucketsWrapTxt"] and "— / 12.6K reqs · 2% cap-429" in snap["bucketsWrapTxt"], snap["bucketsWrapTxt"]
                assert snap["sw"] <= snap["iw"], snap
                pill_check = await ev("""(() => {
                    const pills = document.querySelectorAll('.mobs-root .mobs-pill').length;
                    const statuses = Array.from(document.querySelectorAll('.mobs-root .mobs-status')).map(el => {
                        const cs = getComputedStyle(el);
                        return { txt: (el.textContent || '').trim(), bw: cs.borderTopWidth, bg: cs.backgroundColor };
                    });
                    return { pills, statuses };
                })()""")
                assert pill_check["pills"] == 0 and len(pill_check["statuses"]) >= 4, pill_check
                assert all(s["bw"] == "0px" and s["bg"] == "rgba(0, 0, 0, 0)" for s in pill_check["statuses"]), pill_check

                await snap_png("desktop_collapsed_light.png")
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.1)
                await snap_png("desktop_collapsed_dark.png")
                await ev("document.documentElement.setAttribute('data-theme', 'light')")

                # F3 & F4 regression: resolveQuotaRegime classifies 1m RPM/QPM/CLI cleanly, and grouped-view name-click row expands AND collapses cleanly.
                regime_chk = await ev("""(() => {
                    const D = window.__IMP_MODELS_DATA;
                    const unknownUnbucketed = D.resolveQuotaRegime({ rpmLimit: null, tpmLimit: null, aggregateCapacity429Pct: null, quotaPct: null, noLimit: false }, undefined);
                    const snapGhost = D.normalizeSnapshot({
                        models: [
                            { id: 'model-alpha', provider: 'provider-a', status: 'live', available: true, no_limit: false, surface: 'provider-a:prod+staging', bucket_id: 'pool-a', meta: { bucket_key: 'provider-a:prod+staging:pool-a', in_config: true } },
                            { id: 'prod/model-alpha', provider: 'provider-a', status: 'live', available: true, no_limit: false, surface: 'provider-a', bucket_id: 'model-alpha', meta: { bucket_key: 'provider-a:provider-a:model-alpha', aliases: ['provider-a:model-alpha'], in_config: false } },
                            { id: 'provider-a:prod/model-alpha', provider: 'provider-a', status: 'live', available: true, no_limit: false, surface: 'provider-a', meta: { aliases: ['provider-a:model-alpha'], in_config: false } },
                            { id: 'prod/model-alpha', provider: 'provider-c', status: 'live', available: true, no_limit: false, surface: 'provider-c', meta: { in_config: false } },
                            { id: 'provider-a:prod/solo-model', provider: 'provider-a', status: 'live', available: true, no_limit: false, surface: 'provider-a', meta: { aliases: ['provider-a:solo-model'], in_config: false } },
                            { id: 'provider-v:model-v', provider: 'provider-v', status: 'live', available: true, no_limit: false, surface: 'provider-v' },
                            { id: 'cli:model-alpha', provider: 'provider-cli', status: 'live', available: true, no_limit: false, surface: 'provider_cli', max_tokens: 1000000, meta: { interactive: false } }
                        ],
                        quota_buckets: [],
                        usage_summary: {
                            per_model: {
                                'provider-a:model-alpha': { requests: 14900, tokens_in: 3000000000, tokens_out: 200000000 },
                                'provider-a:solo-model': { requests: 99, tokens_in: 1000, tokens_out: 100 }
                            }
                        }
                    });
                    const soloModel = snapGhost.models.find(m => m.id === 'provider-a:prod/solo-model');
                    const soloUsage = soloModel ? D.resolveLocalUsage(soloModel, snapGhost) : null;
                    const vModel = snapGhost.models.find(m => m.id === 'provider-v:model-v');
                    const cModel = snapGhost.models.find(m => m.id === 'cli:model-alpha');
                    return {
                        rpm1m: D.resolveQuotaRegime({ rpmLimit: null, tpmLimit: null, aggregateCapacity429Pct: null, quotaPct: null, noLimit: false }, { window: '1m', capacity: 100000, capacityUnit: 'RPM', noLimit: false, remainingPct: null, remainingFraction: null, resetTimeMs: null, burnPctPerHr: null }),
                        cliUnmetered: D.resolveQuotaRegime({ rpmLimit: null, tpmLimit: null, aggregateCapacity429Pct: null, quotaPct: null, noLimit: false }, { window: '', capacity: null, capacityUnit: 'CLI', noLimit: false, remainingPct: null, remainingFraction: null, resetTimeMs: null, burnPctPerHr: null }),
                        pool24h: D.resolveQuotaRegime({ rpmLimit: null, tpmLimit: null, aggregateCapacity429Pct: null, quotaPct: 0.88, noLimit: false }, { window: '24h', capacity: 50000000, capacityUnit: 'units', noLimit: false, remainingPct: 88, remainingFraction: 0.88, resetTimeMs: Date.now() + 3600000, burnPctPerHr: 1.1 }),
                        unknownUnbucketed,
                        ghostPairs: snapGhost.models.map(m => `${m.provider}:${m.id}`),
                        soloReqs: soloUsage ? soloUsage.requests : -1,
                        vNoLim: vModel ? vModel.noLimit : null,
                        vRegime: D.resolveQuotaRegime(vModel, undefined),
                        cliRegime: D.resolveQuotaRegime(cModel, undefined),
                    };
                })()""")
                assert regime_chk["rpm1m"] == "rate_ceiling" and regime_chk["cliUnmetered"] == "unmetered" and regime_chk["pool24h"] == "windowed_pool", regime_chk
                assert regime_chk["unknownUnbucketed"] == "unknown" and regime_chk["vNoLim"] is False and regime_chk["vRegime"] == "unknown" and regime_chk["cliRegime"] == "unknown", regime_chk
                assert "provider-a:prod/model-alpha" not in regime_chk["ghostPairs"] and "provider-a:provider-a:prod/model-alpha" not in regime_chk["ghostPairs"], regime_chk
                assert "provider-a:model-alpha" in regime_chk["ghostPairs"] and "provider-c:prod/model-alpha" in regime_chk["ghostPairs"], f"cross-provider prod/model-alpha must not be dropped: {regime_chk}"
                assert regime_chk["soloReqs"] == 0, f"provider:env-prefixed model must not inherit bare usage: {regime_chk}"

                await ev("(() => { const sel = document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-group'); if (sel) { sel.value = 'bucket'; sel.dispatchEvent(new Event('change', { bubbles: true })); } })()")
                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                await ev("document.querySelector('[data-mobs-open-detail=\"gemini-2.5-flash\"]')?.click()")
                await asyncio.sleep(0.08)
                assert await ev("Boolean(document.querySelector('[data-rkey=\"md:gemini-2.5-flash\"]'))") is True, "Grouped name-click should expand row"
                await ev("document.querySelector('[data-rkey=\"m:gemini-2.5-flash\"] [data-mobs-expand]')?.click()")
                await asyncio.sleep(0.08)
                assert await ev("Boolean(document.querySelector('[data-rkey=\"md:gemini-2.5-flash\"]'))") is False, "Grouped row expanded via name-click must collapse cleanly on chevron click"
                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                await ev("(() => { const sel = document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-group'); if (sel) { sel.value = 'flat'; sel.dispatchEvent(new Event('change', { bubbles: true })); } })()")
                await ev("document.querySelector('[data-rkey=\"m:gemini-2.5-flash\"]')?.click()")
                one_exp = await ev("""(() => {
                    window.TMUX_RERENDER();
                    const sum = document.querySelector('[data-rkey="m:gemini-2.5-flash"]');
                    const det = document.querySelector('[data-rkey="md:gemini-2.5-flash"]');
                    return {
                        expandedAttr: sum?.getAttribute('data-expanded'),
                        hasDet: Boolean(det),
                        sparks: det ? det.querySelectorAll('.mobs-sparkline').length : 0,
                        headline: det?.querySelector('.mobs-quota-headline')?.textContent || '',
                        txt: det?.textContent || '',
                    };
                })()""")
                assert one_exp["expandedAttr"] == "true" and one_exp["hasDet"] is True and one_exp["sparks"] == 1, one_exp
                assert "6M / 50M units · 20h" in one_exp["headline"] and "88% left" in one_exp["txt"] and "Sandbox Pool" in one_exp["txt"], one_exp
                assert "1M ctx / 65K max out" in one_exp["txt"] and "24h remaining %: 88.0% now" in one_exp["txt"], one_exp
                assert "1. What it is" in one_exp["txt"] and "2. What's going on" in one_exp["txt"] and "3. How we've used it" in one_exp["txt"], one_exp
                await snap_png("desktop_expanded_one_light.png")

                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                exp_all = await ev("""(() => {
                    const toolbarBtns = Array.from(document.querySelectorAll('.mobs-toolbar-card button')).map(b => b.textContent);
                    const dets = Array.from(document.querySelectorAll('.mobs-model-detail-row')).map(d => ({
                        id: d.getAttribute('data-rkey'),
                        headline: d.querySelector('.mobs-quota-headline')?.textContent || '',
                        txt: d.textContent || '',
                        hasSpark: Boolean(d.querySelector('.mobs-sparkline')),
                        hasMiniBar: Boolean(d.querySelector('.mobs-mini-bar')),
                    }));
                    const statusDetails = Array.from(document.querySelectorAll('.mobs-status-details')).map(e => e.textContent || '');
                    const resetTags = Array.from(document.querySelectorAll('[data-mobs-reset="1"]')).map(e => e.textContent || '');
                    return { toolbarBtns, dets, statusDetails, resetTags };
                })()""")
                assert "Collapse All" in exp_all["toolbarBtns"] and "Expand All" not in exp_all["toolbarBtns"], exp_all["toolbarBtns"]
                assert [d["id"] for d in exp_all["dets"]] == ["md:gemini-2.5-flash", "md:provider-b-unlimited", "md:claude-sonnet-4-6"], exp_all["dets"]
                # Metered pools show 24h remaining % sparklines; unmetered (NO_LIMIT) model shows zero fake 100% green bar or empty sparkline.
                assert exp_all["dets"][0]["hasSpark"] is True and exp_all["dets"][2]["hasSpark"] is True, exp_all["dets"]
                assert exp_all["dets"][1]["hasMiniBar"] is False, f"Unmetered model must not show fake 100% bar: {exp_all['dets'][1]}"
                assert "Unmetered" in exp_all["dets"][1]["txt"] and "Provider B Internal" in exp_all["dets"][1]["txt"], exp_all["dets"][1]
                assert "Usage Comparison · Mine vs All Users" in exp_all["dets"][1]["txt"], exp_all["dets"][1]
                assert "Reqs (24h)7—" in exp_all["dets"][1]["txt"] and "Reqs (All)7—" in exp_all["dets"][1]["txt"] and "Tokens (24h)800—" in exp_all["dets"][1]["txt"], exp_all["dets"][1]
                assert "RPM (1h)0210" in exp_all["dets"][1]["txt"] and "2.38% (300)" in exp_all["dets"][1]["txt"], exp_all["dets"][1]
                assert "92M / 100M units · 20h" in exp_all["dets"][2]["headline"] and "8% left" in exp_all["dets"][2]["txt"] and "Primary Units Daily" in exp_all["dets"][2]["txt"], exp_all["dets"][2]
                assert "2x/10x" in exp_all["dets"][2]["txt"] and "200K ctx / 16K max out" in exp_all["dets"][2]["txt"], exp_all["dets"][2]
                assert any("Resets in" in t and "PT" in t for t in exp_all["resetTags"]), exp_all["resetTags"]
                assert any("streamGenerateContent returned 429" in d for d in exp_all["statusDetails"]), exp_all["statusDetails"]
                # Clicking Switch Agents... in expanded row opens model-agents popup on provider-b-unlimited cleanly.
                await ev("document.querySelector('[data-mobs-switch-agents=\"provider-b-unlimited\"]')?.click()")
                for _ in range(25):
                    if await ev("document.querySelector('[data-widget=\"model-agents\"]')?.getAttribute('data-mdet-model') === 'provider-b-unlimited'"):
                        break
                    await asyncio.sleep(0.1)
                assert await ev("document.querySelector('[data-widget=\"model-agents\"]')?.getAttribute('data-mdet-model') === 'provider-b-unlimited'"), "Switch Agents... should open model-agents popup on target model"
                await ev("window.IMP?.closePopup?.()")
                await asyncio.sleep(0.1)
                cmp_tbl = await ev("""(() => {
                    const tbl = document.querySelector('[data-mobs-usage-compare="provider-b-unlimited"] [data-mine-all-table]');
                    const ths = tbl ? Array.from(tbl.querySelectorAll('thead th')).map(e => (e.textContent || '').trim()) : [];
                    const rows = tbl ? Array.from(tbl.querySelectorAll('tbody tr')).map(tr => tr.getAttribute('data-compare-row')) : [];
                    return { ths, rows };
                })()""")
                assert cmp_tbl["ths"] == ["Metric", "Mine", "All Users"], cmp_tbl
                assert "reqs_1h" in cmp_tbl["rows"] and "rpm_1h" in cmp_tbl["rows"] and "shed_1h" in cmp_tbl["rows"], cmp_tbl
                await ev("document.querySelector('[data-mobs-view=\"slots\"]')?.click()")
                await asyncio.sleep(0.1)
                slot_cmp = await ev("""(() => {
                    const card = document.querySelector('[data-slot-id="pro"]');
                    const tbl = card?.querySelector('[data-mine-all-table]');
                    const ths = tbl ? Array.from(tbl.querySelectorAll('thead th')).map(e => (e.textContent || '').trim()) : [];
                    const rows = tbl ? Array.from(tbl.querySelectorAll('tbody tr')).map(tr => tr.getAttribute('data-compare-row')) : [];
                    return { hasCard: Boolean(card), ths, rows };
                })()""")
                assert slot_cmp["hasCard"] and slot_cmp["ths"] == ["Metric", "Mine", "All Users"], slot_cmp
                assert "reqs_1h" in slot_cmp["rows"] and "rpm_1h" in slot_cmp["rows"] and "shed_1h" in slot_cmp["rows"], slot_cmp
                await snap_png("desktop_light.png")
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.1)
                await snap_png("desktop_dark.png")
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await ev("document.querySelector('[data-mobs-view=\"models\"]')?.click()")
                await asyncio.sleep(0.1)

                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                col_all = await ev("({ dets: document.querySelectorAll('.mobs-model-detail-row').length, btns: Array.from(document.querySelectorAll('.mobs-toolbar-card button')).map(b => b.textContent) })")
                assert col_all["dets"] == 0 and "Expand All" in col_all["btns"], col_all

                # 1b. Star-to-top: star provider-b-unlimited -> pins to row 0 across sorts, Reset, and Page.reload!
                await ev("document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]').click()")
                star_top = await ev("({ ids: Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey')), pressed: document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]')?.getAttribute('aria-pressed'), hasSvg: Boolean(document.querySelector('[data-mobs-star=\"provider-b-unlimited\"] svg')) })")
                assert star_top["ids"][0] == "m:provider-b-unlimited" and star_top["pressed"] == "true" and star_top["hasSvg"] is True, star_top

                await ev("document.querySelector('[data-th-sort=\"name\"]').click()")
                name_sorted = await ev("Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey'))")
                assert name_sorted == ["m:provider-b-unlimited", "m:claude-sonnet-4-6", "m:gemini-2.5-flash"], f"Starred must stay at top under name:asc: {name_sorted}"

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")
                after_reset = await ev("Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey'))")
                assert after_reset[0] == "m:provider-b-unlimited", f"Reset Filters must preserve user stars: {after_reset}"
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'in:starred';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                star_flt = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey'))")
                assert star_flt == ["m:provider-b-unlimited"], star_flt
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")

                await ev("window.__mobsPreReload = true;")
                await call("Page.reload")
                for _ in range(60):
                    ok = await ev("(() => { if (window.__mobsPreReload) return false; const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-model-row').length === 3); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models widget did not reload after star"
                reload_star = await ev("({ ids: Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey')), pressed: document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]')?.getAttribute('aria-pressed') })")
                assert reload_star["ids"][0] == "m:provider-b-unlimited" and reload_star["pressed"] == "true", f"Star did not persist across reload: {reload_star}"

                # Unstar -> returns to normal status->size->quota->reset ordering.
                await ev("document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]').click()")
                unstarred = await ev("Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey'))")
                assert unstarred == ["m:gemini-2.5-flash", "m:provider-b-unlimited", "m:claude-sonnet-4-6"], unstarred

                # 1c. Explicit by:bucket restores collapsible .mobs-bucket sections + Expand/Collapse + localStorage persistence.
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:bucket';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                init_open = await ev("Array.from(document.querySelectorAll('.mobs-bucket')).map(b => ({ key: b.getAttribute('data-rkey'), open: b.open, hl: b.querySelector('summary .mobs-quota-headline')?.textContent || '' }))")
                assert len(init_open) == 3 and all(item["open"] is False for item in init_open), init_open
                assert any("units · 20h" in item["hl"] for item in init_open), init_open
                shared_sel = '[data-rkey="b:provider-a:bucket-shared"]'
                await ev("window.TMUX_RERENDER()")
                await ev(f"document.querySelector('{shared_sel} > summary').click()")
                await asyncio.sleep(0.08)
                assert await ev(f"(() => {{ window.TMUX_RERENDER(); return document.querySelector('{shared_sel}')?.open; }})()") is True
                sync_col = await ev(f"(() => {{ document.querySelector('{shared_sel} > summary').click(); window.TMUX_RERENDER(); return document.querySelector('{shared_sel}')?.open; }})()")
                assert sync_col is False
                await asyncio.sleep(0.18)
                assert await ev(f"(() => {{ window.TMUX_RERENDER(); return document.querySelector('{shared_sel}')?.open; }})()") is False

                iso_sel = '[data-rkey="b:provider-a:bucket-isolated"]'
                await ev(f"document.querySelector('{iso_sel} > summary').click()")
                await asyncio.sleep(0.1)
                await ev("window.__mobsPreReload = true;")
                await call("Page.reload")
                for _ in range(60):
                    ok = await ev("(() => { if (window.__mobsPreReload) return false; const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-bucket').length === 3); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok
                reload_open = await ev("Object.fromEntries(Array.from(document.querySelectorAll('.mobs-bucket')).map(b => [b.getAttribute('data-rkey'), b.open]))")
                assert reload_open == {
                    "b:provider-a:bucket-isolated": True,
                    "b:provider-a:bucket-shared": False,
                    "b:provider-b:internal-unlimited": False,
                }, reload_open
                await ev(f"document.querySelector('{iso_sel} > summary').click()")
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")

                # 2. Unified Surfaces & Backends view.
                await ev("document.querySelector('[data-mobs-view=\"surfaces\"]')?.click()")
                await asyncio.sleep(0.1)
                b_txt = await ev("(() => ({ open: Boolean(document.querySelector('[data-mobs-surfaces-view=\"1\"]')), txt: document.querySelector('.mobs-backends-grid')?.textContent || '' }))()")
                assert b_txt["open"] is True and "provider-a" in b_txt["txt"] and "provider-b" in b_txt["txt"], b_txt
                await ev("document.querySelector('[data-mobs-view=\"models\"]')?.click()")
                await asyncio.sleep(0.1)

                # 3. Search input + Row & Status Detail open preservation across DOM re-render.
                await ev("""(() => {
                    document.querySelector('[data-mobs-expand="claude-sonnet-4-6"]')?.click();
                    const det = document.querySelector('[data-rkey="status:claude-sonnet-4-6"]');
                    if (det) { det.open = true; det.dispatchEvent(new Event('toggle')); }
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'sonnet';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                await ev("""(() => {
                    const host = document.querySelector('.mobs-root').parentElement;
                    const paneArg = { id: host.closest('[data-pane-id]')?.getAttribute('data-pane-id') || 'models', kind: 'models', title: 'Models' };
                    window.TMUX_WIDGETS['models'](host, paneArg);
                })()""")
                pres = await ev("({ focused: document.activeElement?.classList?.contains('imp-filter-input'), val: document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')?.value || '', rows: document.querySelectorAll('.mobs-model-row:not(.hidden)').length, rowOpen: Boolean(document.querySelector('[data-rkey=\"md:claude-sonnet-4-6\"]:not(.hidden)')), statusOpen: Boolean(document.querySelector('[data-rkey=\"status:claude-sonnet-4-6\"]')?.open) })")
                assert pres == {"focused": True, "val": "sonnet", "rows": 1, "rowOpen": True, "statusOpen": True}, pres
                await ev("document.querySelector('[data-mobs-expand=\"claude-sonnet-4-6\"]')?.click()")

                # 4. <imp-filter-bar> boolean OR, AND, NOT / -term, parens, autocomplete, sort:reset:desc + sort:name:asc.
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:provider-a OR provider:provider-b';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                comma_or = await ev("({ rows: document.querySelectorAll('.mobs-model-row:not(.hidden)').length, search: window.location.search })")
                assert comma_or["rows"] == 3 and "mobsQuery" in comma_or["search"], comma_or

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = '(provider:provider-a OR provider:provider-b) -status:429_exhausted';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                paren_not = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey'))")
                assert set(paren_not) == {"m:gemini-2.5-flash", "m:provider-b-unlimited"}, paren_not

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:provider-b OR status:429_exhausted';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                cross_or = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey'))")
                assert set(cross_or) == {"m:provider-b-unlimited", "m:claude-sonnet-4-6"}, cross_or

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:provider-b AND status:429_exhausted';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                empty_and = await ev("({ rows: document.querySelectorAll('.mobs-model-row:not(.hidden)').length, hasStateCard: Boolean(document.querySelector('.mobs-buckets imp-state-card, .mobs-buckets .imp-state-card')) })")
                assert empty_and["rows"] == 0 and empty_and["hasStateCard"] is True, empty_and

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:provider-';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    inp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                ac_pick = await ev("({ val: document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')?.value || '', rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey')) })")
                assert "provider:provider-a" in ac_pick["val"] and set(ac_pick["rows"]) == {"m:gemini-2.5-flash", "m:claude-sonnet-4-6"}, ac_pick

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'sort:reset:desc';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                assert await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey'))") == ["m:gemini-2.5-flash", "m:claude-sonnet-4-6", "m:provider-b-unlimited"]

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'sort:name';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                sort_name = await ev("({ rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey')), search: window.location.search })")
                assert sort_name["rows"] == ["m:claude-sonnet-4-6", "m:gemini-2.5-flash", "m:provider-b-unlimited"] and "mobsSort=name%3Aasc" in sort_name["search"], f"sort:name must keep asc without double-flipping: {sort_name}"

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'sort:name sonnet';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                sort_name_term = await ev("({ rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey')), search: window.location.search })")
                assert sort_name_term["rows"] == ["m:claude-sonnet-4-6"] and "mobsSort=name%3Aasc" in sort_name_term["search"], f"Typing after sort:name must not flip direction: {sort_name_term}"

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'sort:usage:asc';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                sort_usage_asc = await ev("({ rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(e => e.getAttribute('data-rkey')), search: window.location.search })")
                assert len(sort_usage_asc["rows"]) == 3 and "mobsSort=usage%3Aasc" in sort_usage_asc["search"], f"Directive-only sort:usage:asc must keep all 3 rows and not clobber asc: {sort_usage_asc}"

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"in_config\"]')?.click()")
                await asyncio.sleep(0.08)
                assert "mobsSort=usage%3Aasc" in (await ev("window.location.search") or ""), "Chip toggle must not clobber sort:usage:asc"
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"in_config\"]')?.click()")
                await ev("(() => { const s = document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-sort'); if (s) { s.value = 'quota'; s.dispatchEvent(new Event('change', { bubbles: true })); } })()")
                await asyncio.sleep(0.08)
                assert "mobsSort=quota%3Adesc" in (await ev("window.location.search") or ""), "Sort dropdown after sort:usage:asc must switch to quota"

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:pool';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                by_pool_chk = await ev("({ buckets: document.querySelectorAll('.mobs-bucket').length, rows: document.querySelectorAll('.mobs-model-row').length, groupVal: document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-group')?.value || '' })")
                assert by_pool_chk["buckets"] == 3 and by_pool_chk["rows"] == 3 and by_pool_chk["groupVal"] == "bucket", f"Directive-only by:pool must group cleanly and keep all 3 models visible: {by_pool_chk}"
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")

                # 5. Low Headroom quick chip, by:bucket Collapse/Expand All, Pause/Resume, store-switch, Switch Advisor bulk switch.
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"low_headroom\"]')?.click()")
                low_check = await ev("({ activeChip: document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"low_headroom\"]')?.classList?.contains('active'), rows: document.querySelectorAll('.mobs-model-row:not(.hidden)').length })")
                assert low_check["activeChip"] is True and low_check["rows"] == 1, low_check

                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="low_headroom"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:bucket provider:provider-a';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                assert await ev("document.querySelector('[data-mobs-provider=\"1\"]') === null") is True
                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                exp_res = await ev("Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.open)")
                assert exp_res and all(o is True for o in exp_res), exp_res
                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                col_res = await ev("Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.open)")
                assert col_res and all(o is False for o in col_res), col_res
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")

                await ev("Array.from(document.querySelectorAll('.mobs-hdr-right button')).find(b => b.textContent === 'Pause').click()")
                assert "PAUSED" in await ev("document.querySelector('.mobs-hdr-left')?.textContent || ''")
                sw_res = await ev("""(() => {
                    const origStateFn = window.IMP.state;
                    const origSnap = origStateFn();
                    window.IMP.state = () => Object.assign({}, origSnap, {
                        active_store_id: 'store_b_test',
                        models: [{ id: 'store-b-model', provider: 'provider-b', status: 'live', available: true }],
                        quota_buckets: [], switch_plan: [], slot_rollups: [], endpoint_rollups: [], mine_usage_summary: null,
                    });
                    const host = document.querySelector('.mobs-root').parentElement;
                    const paneArg = { id: host.closest('[data-pane-id]')?.getAttribute('data-pane-id') || 'models', kind: 'models', title: 'Models' };
                    window.TMUX_WIDGETS['models'](host, paneArg);
                    const txt = document.querySelector('.mobs-root')?.textContent || '';
                    window.IMP.state = origStateFn;
                    window.TMUX_WIDGETS['models'](host, paneArg);
                    return txt;
                })()""")
                assert "store-b-model" in sw_res and "claude-sonnet-4-6" not in sw_res, sw_res
                await ev("Array.from(document.querySelectorAll('.mobs-hdr-right button')).find(b => b.textContent === 'Resume').click()")

                await ev("document.querySelector('.mobs-advisor imp-banner button, .mobs-advisor .mobs-btn-primary')?.click()")
                for _ in range(30):
                    t_res = await ev("document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.textContent || ''")
                    if "Switched 1 agent" in t_res:
                        break
                    await asyncio.sleep(0.1)
                assert "Switched 1 agent" in t_res, t_res
                assert await ev("Array.from(document.querySelectorAll('.mobs-root button')).filter(b => /probe/i.test(b.textContent || '')).length") == 0

                # 6. Multi-viewport (900x900 tablet + 390x844 mobile) x Light/Dark theme: zero overflow + collapsed rows fit first screen.
                await ev("if (document.activeElement instanceof HTMLElement) document.activeElement.blur()")
                await call("Emulation.setDeviceMetricsOverride", {"width": 900, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.1)
                tab = await ev("({ sw: document.documentElement.scrollWidth, iw: window.innerWidth })")
                assert tab["sw"] <= tab["iw"], f"Tablet overflow: {tab}"
                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                    await asyncio.sleep(0.15)
                    mob_col = await ev("""(() => {
                        const rows = Array.from(document.querySelectorAll('.mobs-model-row')).map(e => {
                            const br = e.getBoundingClientRect();
                            return { key: e.getAttribute('data-rkey'), top: Math.round(br.top), bottom: Math.round(br.bottom), h: Math.round(br.height) };
                        });
                        const chrome = ['.mobs-hdr', '.mobs-advisor', '.mobs-toolbar-card'].map(sel => {
                            const el = document.querySelector(sel);
                            const br = el?.getBoundingClientRect();
                            return { sel, h: br ? Math.round(br.height) : 0, bottom: br ? Math.round(br.bottom) : 0 };
                        });
                        return {
                            theme: document.documentElement.getAttribute('data-theme'),
                            sw: document.documentElement.scrollWidth,
                            iw: window.innerWidth,
                            kpiCnt: document.querySelectorAll('.mobs-root .imp-kpi-strip').length,
                            rows,
                            chrome,
                            detCnt: document.querySelectorAll('.mobs-model-detail-row').length,
                        };
                    })()""")
                    assert mob_col["sw"] <= mob_col["iw"], f"Mobile collapsed overflow ({theme}): {mob_col}"
                    assert mob_col["kpiCnt"] == 0, f"Models must not render legacy KPI strip: {mob_col}"
                    assert mob_col["detCnt"] == 0 and len(mob_col["rows"]) == 3, mob_col
                    assert all(r["h"] <= 80 for r in mob_col["rows"]), f"Mobile collapsed rows too tall: {mob_col}"
                    assert mob_col["rows"][-1]["bottom"] <= 844, f"All 3 collapsed rows should fit in first 390x844 mobile viewport: {mob_col}"
                    await snap_png(f"mobile_collapsed_{theme}.png")

                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                    await asyncio.sleep(0.15)
                    mob443_col = await ev("""(() => {
                        const fb = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                        const fbRect = fb ? fb.getBoundingClientRect() : null;
                        const advBtns = Array.from(document.querySelectorAll('.mobs-adv-banner-row button')).map(b => {
                            const r = b.getBoundingClientRect();
                            return { txt: (b.textContent || '').trim(), left: Math.round(r.left), right: Math.round(r.right) };
                        });
                        const rows = Array.from(document.querySelectorAll('.mobs-model-row')).map(e => {
                            const br = e.getBoundingClientRect();
                            return { key: e.getAttribute('data-rkey'), top: Math.round(br.top), bottom: Math.round(br.bottom) };
                        });
                        return {
                            theme: document.documentElement.getAttribute('data-theme'),
                            sw: document.documentElement.scrollWidth,
                            iw: window.innerWidth,
                            fbW: fbRect ? Math.round(fbRect.width) : 0,
                            advBtns,
                            hasModal: Boolean(document.querySelector('[data-mdet-root], [data-widget="model-detail"]')),
                            rows,
                        };
                    })()""")
                    assert mob443_col["sw"] <= mob443_col["iw"], f"443x511 overflow ({theme}): {mob443_col}"
                    assert mob443_col["hasModal"] is False, f"443x511 Models screenshot must be unobstructed: {mob443_col}"
                    assert mob443_col["fbW"] >= 180, f"443x511 filter input too narrow: {mob443_col}"
                    assert all(b["left"] >= 0 and b["right"] <= mob443_col["iw"] for b in mob443_col["advBtns"]), f"Advisor button clipped on 443x511 ({theme}): {mob443_col}"
                    assert mob443_col["rows"] and mob443_col["rows"][0]["top"] < 511, f"First model row must be visible above 511px fold: {mob443_col}"
                    await snap_png(f"mobile_443x511_{theme}.png")

                # Expand first row on mobile -> detail block opens cleanly with zero overflow.
                await ev("document.querySelector('[data-mobs-expand=\"gemini-2.5-flash\"]')?.click()")
                await asyncio.sleep(0.1)
                mob_exp = await ev("""(() => {
                    const r = document.querySelector('.mobs-root')?.getBoundingClientRect();
                    const hls = Array.from(document.querySelectorAll('.mobs-quota-headline')).map(e => ({
                        txt: e.textContent || '',
                        right: e.getBoundingClientRect().right,
                    }));
                    const lims = Array.from(document.querySelectorAll('[data-mobs-section="what-it-is"] .imp-kv, [data-mobs-section="what-it-is"] .mobs-detail-meta')).map(e => e.textContent || '');
                    return {
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                        rootRight: r ? r.right : 0,
                        hls,
                        lims,
                    };
                })()""")
                assert mob_exp["sw"] <= mob_exp["iw"], f"Mobile expanded overflow: {mob_exp}"
                assert len(mob_exp["hls"]) >= 1 and len(mob_exp["lims"]) >= 1, mob_exp
                await snap_png("mobile_dark.png")
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.1)
                await snap_png("mobile_light.png")

                # 5b. Tablet (768x1024) + Desktop typography/touch-target regression assertions.
                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.15)
                tab_chk = await ev("""(() => {
                    const root = document.querySelector('.mobs-root');
                    const titleTag = root?.querySelector('.mobs-title')?.tagName || '';
                    const sub11 = Array.from(root ? root.querySelectorAll('*') : []).filter(el => {
                        const r = el.getBoundingClientRect();
                        if (r.width <= 0 || r.height <= 0) return false;
                        const cs = getComputedStyle(el);
                        // Batch-1 tokens.css sets html { font-size: 100% } and --imp-fs-2xs: 0.6875rem (11px); catch any < 11.0px regressions.
                        return parseFloat(cs.fontSize || '12') < 11.0;
                    }).map(el => el.className || el.tagName).slice(0, 5);
                    return { sw: document.documentElement.scrollWidth, iw: window.innerWidth, titleTag, sub11 };
                })()""")
                assert tab_chk["sw"] <= tab_chk["iw"], f"Tablet overflow: {tab_chk}"
                assert tab_chk["titleTag"] == "H1", tab_chk
                assert len(tab_chk["sub11"]) == 0, f"Sub-11px elements found in .mobs-root: {tab_chk}"

                # 6. Wave 2A Dynamism: cold createSkeleton, tabular-nums, content-visibility: auto, 225-row keystroke <25ms, 0ms chip <20ms, 100% <tr> DOM preservation.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.08)
                desk_hitboxes = await ev("""(() => {
                    const hdrEl = document.querySelector('.mobs-hdr');
                    const tblEl = document.querySelector('.mobs-table');
                    const preTableH = (hdrEl && tblEl) ? (tblEl.getBoundingClientRect().top - hdrEl.getBoundingClientRect().top) : 9999;
                    const showing = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-count')?.textContent?.trim() || '';
                    const names = Array.from(document.querySelectorAll('.mobs-model-name-btn')).slice(0, 3).map(e => e.getBoundingClientRect().height);
                    const btns = Array.from(document.querySelectorAll('.mobs-btn-xs')).slice(0, 3).map(e => e.getBoundingClientRect().height);
                    return { preTableH, showing, names, btns };
                })()""")
                assert desk_hitboxes["preTableH"] <= 185, f"Desktop pre-table chrome must stay <= 185px: {desk_hitboxes}"
                await call("Emulation.setDeviceMetricsOverride", {"width": 2400, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.1)
                wide_pre = await ev("(() => { const h = document.querySelector('.mobs-hdr'); const t = document.querySelector('.mobs-table'); return (h && t) ? (t.getBoundingClientRect().top - h.getBoundingClientRect().top) : 9999; })()")
                assert wide_pre <= 145, f"Wide (>=1080px container) pre-table header must stay <= 145px: {wide_pre}"
                for (vw, vh, tag) in [(1440, 900, "1440"), (1024, 768, "1024")]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False})
                    for theme in ("light", "dark"):
                        await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                        await asyncio.sleep(0.1)
                        await snap_png(f"models_{tag}_{theme}.png")
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.08)
                assert desk_hitboxes["showing"] == "3", desk_hitboxes
                assert len(desk_hitboxes["names"]) >= 1 and all(h >= 27.9 for h in desk_hitboxes["names"]), desk_hitboxes
                assert all(h >= 28 for h in desk_hitboxes["btns"]), desk_hitboxes

                skel_probe = await ev("""(() => {
                    const origStateFn = window.IMP.state;
                    const origCold = window.__IMP_MODELS_COLD;
                    const origSettled = origCold ? origCold.settled : false;
                    const origOverlay = origCold ? origCold.rawModelsOverlay : null;
                    if (origCold) {
                        origCold.settled = false;
                        origCold.rawModelsOverlay = null;
                    }
                    window.IMP.state = () => ({ agents: [], nodes: [], models: [], quota_buckets: [], switch_plan: [], usage_summary: {} });
                    const probeHost = document.createElement('div');
                    document.body.appendChild(probeHost);
                    window.TMUX_WIDGETS['models'](probeHost, { id: 'cold-probe', kind: 'models', title: 'Models' });
                    const skelWrap = probeHost.querySelector('[data-rkey="skeleton"]');
                    const skelEls = probeHost.querySelectorAll('imp-skeleton').length;
                    probeHost.remove();
                    window.IMP.state = origStateFn;
                    if (origCold) {
                        origCold.settled = origSettled;
                        origCold.rawModelsOverlay = origOverlay;
                    }
                    window.TMUX_RERENDER();
                    return { hasWrap: Boolean(skelWrap), skelEls };
                })()""")
                assert skel_probe["hasWrap"] is True and skel_probe["skelEls"] >= 2, f"Cold mount must render createSkeleton(): {skel_probe}"

                await ev("""(() => {
                    const origFn = window.IMP.state;
                    const base = origFn();
                    const synthetic = [];
                    for (let i = 0; i < 225; i++) {
                        const isLow = i % 7 === 0;
                        synthetic.push({
                            id: `wave2-model-${String(i).padStart(3, '0')}`,
                            slug: `wave2-model-${String(i).padStart(3, '0')}`,
                            display_name: `Wave2 Model ${i}`,
                            provider: i % 2 === 0 ? 'provider-a' : 'provider-b',
                            surface: 'gateway',
                            status: isLow ? '429_exhausted' : 'live',
                            available: !isLow,
                            in_config: i % 3 === 0,
                            no_limit: i % 5 === 0,
                            quota_pct: isLow ? 5 : 92,
                            buckets: [i % 2 === 0 ? 'provider-a:bucket-isolated' : 'provider-b:internal-unlimited'],
                            cost_shorthand: '1x/5x',
                            max_tokens: 128000 + i,
                        });
                    }
                    window.__mobsOrigStateFn = origFn;
                    window.IMP.state = () => Object.assign({}, base, { models: synthetic });
                    window.TMUX_RERENDER();
                    window.__mobsWave2Rows = Array.from(document.querySelectorAll('.mobs-table tbody > tr.mobs-model-row'));
                    window.__mobsTbodyChildMut = { added: 0, removed: 0 };
                    const tbody = document.querySelector('.mobs-table tbody');
                    window.__mobsMutObs = new MutationObserver((recs) => {
                        for (const r of recs) {
                            window.__mobsTbodyChildMut.added += r.addedNodes.length;
                            window.__mobsTbodyChildMut.removed += r.removedNodes.length;
                        }
                    });
                    if (tbody) window.__mobsMutObs.observe(tbody, { childList: true, subtree: true });
                })()""")

                style_probe = await ev("""(() => {
                    const row = document.querySelector('.mobs-model-row:not(.hidden)');
                    const cntEl = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-count');
                    const cost = document.querySelector('.mobs-cost-compact');
                    const aboveFold = Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).filter(r => r.getBoundingClientRect().bottom <= 900).length;
                    return {
                        totalRows: window.__mobsWave2Rows.length,
                        rowCv: row ? getComputedStyle(row).contentVisibility : '',
                        cntTab: cntEl ? getComputedStyle(cntEl).fontVariantNumeric : '',
                        costTab: cost ? getComputedStyle(cost).fontVariantNumeric : '',
                        aboveFold,
                    };
                })()""")
                assert style_probe["totalRows"] == 225 and style_probe["rowCv"] == "auto", style_probe
                assert style_probe["aboveFold"] >= 12, f"Expected >= 12 model rows above 900px fold with 2-bar chrome: {style_probe}"
                assert "tabular-nums" in style_probe["costTab"], style_probe

                keystroke_stats = await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus();
                    const samples = [];
                    for (const ch of ['w', 'wa', 'wav', 'wave', 'wave2-model-007']) {
                        const t0 = performance.now();
                        inp.value = ch;
                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                        samples.push(performance.now() - t0);
                    }
                    return { maxMs: Math.max(...samples), samples, immediateEcho: inp.value };
                })()""")
                assert keystroke_stats["immediateEcho"] == "wave2-model-007" and keystroke_stats["maxMs"] < 25.0, f"Keystroke handler exceeded 25ms budget: {keystroke_stats}"

                await asyncio.sleep(0.13)
                after_search = await ev("""(() => {
                    const vis = Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)'));
                    const cur = Array.from(document.querySelectorAll('.mobs-table tbody > tr.mobs-model-row'));
                    const allSameRefs = cur.length === window.__mobsWave2Rows.length && cur.every((el, idx) => el === window.__mobsWave2Rows[idx]);
                    const t0 = performance.now();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.value = 'nonexistent_wave2_xyz';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    const zeroDispatchMs = performance.now() - t0;
                    return { visIds: vis.map(r => r.getAttribute('data-rkey')), allSameRefs, zeroDispatchMs };
                })()""")
                assert after_search["visIds"] == ["m:wave2-model-007"] and after_search["allSameRefs"] is True and after_search["zeroDispatchMs"] < 120.0, after_search

                await asyncio.sleep(0.13)
                zero_hit = await ev("""(() => {
                    const visCnt = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                    const hasEmpty = Boolean(document.querySelector('.mobs-buckets .mobs-flat-empty:not(.hidden) imp-state-card'));
                    const t0 = performance.now();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.value = '';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    const clearMs = performance.now() - t0;
                    const visAfterClear = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                    const cur = Array.from(document.querySelectorAll('.mobs-table tbody > tr.mobs-model-row'));
                    const allSameRefs = cur.length === window.__mobsWave2Rows.length && cur.every((el, idx) => el === window.__mobsWave2Rows[idx]);
                    return { visCnt, hasEmpty, clearMs, visAfterClear, allSameRefs };
                })()""")
                assert zero_hit["visCnt"] == 0 and zero_hit["hasEmpty"] is True, zero_hit
                assert zero_hit["clearMs"] < 120.0 and zero_hit["visAfterClear"] == 225 and zero_hit["allSameRefs"] is True, zero_hit

                chip_perf = await ev("""(() => {
                    const cfgChip = document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="in_config"]');
                    const t0 = performance.now();
                    cfgChip.click();
                    const clickMs = performance.now() - t0;
                    const optActive = cfgChip.classList.contains('active') && cfgChip.getAttribute('aria-pressed') === 'true';
                    const liveCnt = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                    cfgChip.click();
                    const restoredCnt = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                    const cur = Array.from(document.querySelectorAll('.mobs-table tbody > tr.mobs-model-row'));
                    const allSameRefs = cur.length === window.__mobsWave2Rows.length && cur.every((el, idx) => el === window.__mobsWave2Rows[idx]);
                    if (window.__mobsMutObs) window.__mobsMutObs.disconnect();
                    const tbodyMut = window.__mobsTbodyChildMut || { added: -1, removed: -1 };
                    window.IMP.state = window.__mobsOrigStateFn;
                    window.TMUX_RERENDER();
                    return { clickMs, optActive, liveCnt, restoredCnt, allSameRefs, tbodyMut };
                })()""")
                assert chip_perf["optActive"] is True and chip_perf["clickMs"] < 20.0, chip_perf
                assert 0 < chip_perf["liveCnt"] < 225 and chip_perf["restoredCnt"] == 225 and chip_perf["allSameRefs"] is True, chip_perf
                assert chip_perf["tbodyMut"] == {"added": 0, "removed": 0}, f"Expected 0 tbody DOM node rebuilds across search/filter/clear: {chip_perf}"
                print("WAVE2_METRICS:", {"maxKeystrokeMs": round(keystroke_stats["maxMs"], 2), "clearMs": round(zero_hit["clearMs"], 2), "chipClickMs": round(chip_perf["clickMs"], 2), "tbodyMut": chip_perf["tbodyMut"], "rowCv": style_probe["rowCv"]})
"#;
    let url = format!("http://{}/", u.addr);
    if run_models_cdp_body(&url, body).await {
        let st = u.req("GET", "/api/state", None, 200).await;
        let agent_a = st["agents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == "agent_a")
            .expect("agent_a in state");
        assert_ne!(
            agent_a["spec"]["model"].as_str().unwrap_or(""),
            "claude-sonnet-4-6",
            "Switch Advisor bulk switch did not update agent_a model: {agent_a}"
        );
    }

    u.end().await;
}

#[tokio::test]
async fn models_widget_multisurface_canary_buckets_cdp() {
    let (u, _, _) =
        Ui::start_seeded(
            "models_widget_canary_cdp.db",
            |store, _db| {
                ensure_model_tables(store).unwrap();
                let caller = Caller::new("models-canary-cdp-test");
                let now_ms = store.now_ms();

                for (
                    bucket_key,
                    provider,
                    surface,
                    bucket_id,
                    display_name,
                    sharing_scope,
                    rem_frac,
                ) in [
                    (
                        "cloud_a:prod+staging:shared-pool-v2",
                        "cloud_a",
                        "cloud_a:prod+staging",
                        "shared-pool-v2",
                        "Shared Pool V2",
                        "SHARED prod+staging (primary)",
                        0.90,
                    ),
                    (
                        "cloud_a:canary:shared-pool-v2",
                        "cloud_a",
                        "cloud_a:canary",
                        "shared-pool-v2",
                        "Shared Pool V2",
                        "ISOLATED canary (primary-test)",
                        0.23,
                    ),
                    (
                        "cloud_a:canary:model-fast-v1",
                        "cloud_a",
                        "cloud_a:canary",
                        "model-fast-v1",
                        "Model Fast V1",
                        "ISOLATED canary (primary-test)",
                        1.0,
                    ),
                    (
                        "alt-provider:shared-pool",
                        "alt-provider",
                        "alt-provider",
                        "shared-pool",
                        "Alt Provider Shared Pool",
                        "shared",
                        0.85,
                    ),
                ] {
                    upsert_quota_bucket(
                        store,
                        &caller,
                        QuotaBucket {
                            bucket_key: bucket_key.into(),
                            provider: provider.into(),
                            surface: surface.into(),
                            rollup_group: None,
                            bucket_id: bucket_id.into(),
                            display_name: display_name.into(),
                            sharing_scope: sharing_scope.into(),
                            capacity: Some(50_000_000.0),
                            capacity_unit: Some("units".into()),
                            window: Some("20h".into()),
                            no_limit: false,
                            remaining_fraction: Some(rem_frac),
                            remaining_units_est: Some(50_000_000.0 * rem_frac),
                            reset_time_ms: Some(now_ms + 3_600_000),
                            burn_pct_per_hr: Some(2.5),
                            delta_pct: Some(-1.0),
                            meta: json!({}),
                            updated_ms: now_ms,
                        },
                    )
                    .unwrap();
                }

                let mut meta_pro = json!({
                    "buckets": [
                        "alt-provider:shared-pool",
                        "cloud_a:canary:shared-pool-v2",
                        "cloud_a:prod+staging:shared-pool-v2"
                    ],
                    "surfaces": ["alt-provider", "cloud_a", "cloud_a:canary", "cloud_a:prod+staging"]
                });
                ModelMeta {
                    bucket_key: Some("cloud_a:prod+staging:shared-pool-v2".into()),
                    surface: Some("cloud_a:prod+staging".into()),
                    in_config: true,
                    probes: vec![
                        ModelProbe {
                            target: "cloud_a:prod+staging".into(),
                            status: "live".into(),
                            http_status: Some(200),
                            latency_ms: Some(110),
                            detail: Some("OK prod+staging".into()),
                            probed_at_ms: Some(now_ms),
                        },
                        ModelProbe {
                            target: "cloud_a:canary".into(),
                            status: "429_exhausted".into(),
                            http_status: Some(429),
                            latency_ms: Some(240),
                            detail: Some("Canary 429 cooldown".into()),
                            probed_at_ms: Some(now_ms),
                        },
                        ModelProbe {
                            target: "alt-provider".into(),
                            status: "dead".into(),
                            http_status: Some(404),
                            latency_ms: Some(50),
                            detail: None,
                            probed_at_ms: Some(now_ms),
                        },
                    ],
                    ..Default::default()
                }
                .merge_into(&mut meta_pro);

                let m_pro = model_from_json(&json!({
                    "id": "model-pro-v2",
                    "display_name": "Model Pro V2",
                    "provider": "cloud_a",
                    "surface": "cloud_a:prod+staging",
                    "bucket_id": "shared-pool-v2",
                    "status": "live",
                    "available": true,
                    "probe_detail": "Primary prod+staging detail",
                    "max_tokens": 1_048_576,
                    "max_output_tokens": 65_536,
                    "meta": meta_pro,
                }))
                .unwrap();
                upsert_models_for_provider(store, &caller, "cloud_a", &[m_pro], now_ms).unwrap();
            },
            |mut cfg: ServerConfig| {
                cfg.poll_ms = 25;
                cfg
            },
        )
        .await;

    let body = r#"
                for _ in range(60):
                    ok = await ev("(() => { const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 2); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models flat table did not render 2 rows (1 Cloud A dual-lane + 1 alt-provider)"

                # 1. Default flat mode shows 2 collapsed summary rows (0 sparklines while collapsed),
                #    then expanding shows 2 Cloud A sparkline lanes (cloud_a:prod+staging + cloud_a:canary) and 1 alt-provider lane.
                assert await ev("document.querySelector('[data-mobs-provider=\"1\"]') === null") is True
                collapsed_rows = await ev("Array.from(document.querySelectorAll('.mobs-model-row')).map(r => ({ key: r.getAttribute('data-rkey'), sparks: r.querySelectorAll('.mobs-sparkline').length, txt: r.textContent || '' }))")
                assert [r["key"] for r in collapsed_rows] == [
                    "m:model-pro-v2@cloud_a",
                    "m:model-pro-v2@alt-provider",
                ], collapsed_rows
                assert all(r["sparks"] == 0 for r in collapsed_rows), collapsed_rows
                assert "prod+staging" in collapsed_rows[0]["txt"] and "90%" in collapsed_rows[0]["txt"], collapsed_rows
                assert "canary" in collapsed_rows[0]["txt"] and "23%" in collapsed_rows[0]["txt"], collapsed_rows
                assert "Dead" in collapsed_rows[1]["txt"], collapsed_rows

                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.12)
                mob443 = await ev("""(() => {
                    const row = document.querySelector('[data-rkey="m:model-pro-v2@cloud_a"]');
                    const mTd = row?.querySelector('.mobs-td-model')?.getBoundingClientRect();
                    const qTd = row?.querySelector('.mobs-td-quota')?.getBoundingClientRect();
                    const costVis = row ? getComputedStyle(row.querySelector('.mobs-td-cost')).display : '';
                    return {
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                        mW: mTd ? Math.round(mTd.width) : 0,
                        qW: qTd ? Math.round(qTd.width) : 0,
                        qTop: qTd ? Math.round(qTd.top) : 0,
                        mTop: mTd ? Math.round(mTd.top) : 0,
                        costVis,
                        lanes: Array.from(row?.querySelectorAll('.mobs-lane-summary') || []).map(e => (e.textContent || '').trim()),
                    };
                })()""")
                assert mob443["sw"] <= mob443["iw"] and mob443["costVis"] == "none", mob443
                assert mob443["mW"] >= 260 and mob443["qTop"] > mob443["mTop"], mob443
                assert len(mob443["lanes"]) == 2, mob443
                await snap_png("multisurface_443_light.png")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.1)

                await ev("document.querySelector('[data-mobs-toggle-all=\"1\"]')?.click()")
                det_rows = await ev("Array.from(document.querySelectorAll('.mobs-model-detail-row')).map(r => ({ key: r.getAttribute('data-rkey'), sparks: r.querySelectorAll('.mobs-sparkline').length, lanes: r.querySelectorAll('.mobs-surface-lane').length, txt: r.textContent || '' }))")
                by_key = {r["key"]: r for r in det_rows}
                cloud_a_row = by_key["md:model-pro-v2@cloud_a"]
                assert cloud_a_row["sparks"] == 2 and cloud_a_row["lanes"] == 2, cloud_a_row
                assert "cloud_a:prod+staging" in cloud_a_row["txt"] and "cloud_a:canary" in cloud_a_row["txt"], cloud_a_row
                assert "shared prod+staging (primary)" in cloud_a_row["txt"].lower() and "isolated canary (primary-test)" in cloud_a_row["txt"].lower(), cloud_a_row
                assert ("90% left" in cloud_a_row["txt"] or "90.0% left" in cloud_a_row["txt"]) and ("23% left" in cloud_a_row["txt"] or "23.0% left" in cloud_a_row["txt"]), cloud_a_row
                assert "LIVE" in cloud_a_row["txt"] and "429_EXHAUSTED" in cloud_a_row["txt"], cloud_a_row
                alt_row = by_key["md:model-pro-v2@alt-provider"]
                assert alt_row["sparks"] == 1 and alt_row["lanes"] == 0 and "DEAD" in alt_row["txt"], alt_row
                # Wave 4B data-trust: 2 surface rows for 1 unique model must report "Showing 1 model" (never "Showing 2 of 1"), and container-query KPI grid adapts to narrow container.
                ms_trust = await ev("""(() => {
                    const rowCount = document.querySelectorAll('.mobs-model-row:not(.hidden)').length;
                    const showing = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-count')?.textContent?.trim() || '';
                    const kpiCnt = document.querySelectorAll('.mobs-root .imp-kpi-strip').length;
                    const ph = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input')?.getAttribute('placeholder') || '';
                    return { rowCount, showing, kpiCnt, phLen: ph.length };
                })()""")
                assert ms_trust["rowCount"] == 2 and ms_trust["showing"] == "1", ms_trust
                assert ms_trust["kpiCnt"] == 0 and ms_trust["phLen"] <= 55, ms_trust

                # Verify Slots tab label ("Slots (N)") avoids mobs-btn-primary and Usage & Quota link opens cleanly.
                usage_kpis = await ev("""(() => {
                    document.querySelector('[data-mobs-view="slots"]')?.click();
                    const slotTab = document.querySelector('.mobs-view-tab.active');
                    return {
                        hasUsageBtn: Boolean(document.querySelector('[data-mobs-open-usage="1"]')),
                        slotHasPrimary: Boolean(slotTab?.classList.contains('mobs-btn-primary')),
                        slotHasActive: Boolean(slotTab),
                        slotText: (slotTab?.textContent || '').trim(),
                    };
                })()""")
                assert usage_kpis["hasUsageBtn"] is True and usage_kpis["slotHasPrimary"] is False and usage_kpis["slotHasActive"] is True and usage_kpis["slotText"].startswith("Slots ("), usage_kpis
                await ev("document.querySelector('[data-mobs-view=\"models\"]')?.click()")
                await asyncio.sleep(0.1)
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.1)
                await snap_png("multisurface_light.png")

                # 2. Focusing empty search box surfaces by:provider and granular provider:cloud_a:{prod+staging,canary} candidates.
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp?.focus();
                    if (inp) { inp.value = 'provider:'; inp.dispatchEvent(new Event('input', { bubbles: true })); }
                })()""")
                await asyncio.sleep(0.08)
                dd_subs = await ev("Array.from(document.querySelectorAll('[data-mobs-filter-bar=\"1\"] .imp-filter-ac-item')).map(e => e.textContent || '')")
                for exp_sub in ("cloud_a:prod+staging", "cloud_a:canary", "cloud_a", "alt-provider"):
                    assert any(exp_sub in t for t in dd_subs), dd_subs

                # 3. Granular provider:cloud_a:canary narrows the expanded Cloud A row to ONLY the canary lane (1 sparkline).
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:cloud_a:canary';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                ap_rows = await ev("Array.from(document.querySelectorAll('.mobs-model-detail-row:not(.hidden)')).map(r => ({ key: r.getAttribute('data-rkey'), sparks: r.querySelectorAll('.mobs-sparkline').length, lanes: r.querySelectorAll('.mobs-surface-lane').length, txt: r.textContent || '' }))")
                assert len(ap_rows) == 1 and ap_rows[0]["key"] == "md:model-pro-v2@cloud_a" and ap_rows[0]["sparks"] == 1 and ap_rows[0]["lanes"] == 0 and "Canary 429 cooldown" in ap_rows[0]["txt"] and "cloud_a:prod+staging" not in ap_rows[0]["txt"], ap_rows

                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-reset="1"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:cloud_a';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                await ev("document.querySelector('[data-mobs-expand=\"model-pro-v2@cloud_a\"]')?.click()")
                await asyncio.sleep(0.08)
                cloud_a_only = await ev("Array.from(document.querySelectorAll('.mobs-model-detail-row:not(.hidden)')).map(r => ({ key: r.getAttribute('data-rkey'), sparks: r.querySelectorAll('.mobs-sparkline').length }))")
                assert cloud_a_only == [{"key": "md:model-pro-v2@cloud_a", "sparks": 2}], cloud_a_only

                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-reset="1"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'provider:alt-provider';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                await ev("document.querySelector('[data-mobs-expand=\"model-pro-v2@alt-provider\"]')?.click()")
                await asyncio.sleep(0.08)
                alt_flat = await ev("document.querySelector('.mobs-model-detail-row:not(.hidden)')?.textContent || ''")
                assert "DEAD" in alt_flat and ("85% left" in alt_flat or "85.0% left" in alt_flat) and "Primary prod+staging detail" not in alt_flat, alt_flat

                # 4. by:provider keeps Cloud A as ONE grouping (showing 2 sparklines when row expanded) separate from alt-provider.
                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-reset="1"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:provider';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                prov_grps = await ev("Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.getAttribute('data-rkey'))")
                assert set(prov_grps) == {
                    "b:g:provider:cloud_a",
                    "b:g:provider:alt-provider",
                }, prov_grps
                await ev("document.querySelector('[data-rkey=\"b:g:provider:cloud_a\"] > summary')?.click()")
                await asyncio.sleep(0.08)
                await ev("document.querySelector('[data-rkey=\"b:g:provider:cloud_a\"] .mobs-model-row')?.click()")
                await asyncio.sleep(0.08)
                cloud_a_grp_dbg = await ev("(() => { const g = document.querySelector('[data-rkey=\"b:g:provider:cloud_a\"]'); return { open: g?.open, rowHtml: g?.querySelector('tbody')?.innerHTML.slice(0, 400), sparks: g?.querySelector('.mobs-model-detail-row')?.querySelectorAll('.mobs-sparkline').length || 0 }; })()")
                assert cloud_a_grp_dbg["sparks"] == 2, cloud_a_grp_dbg

                # 5. Switch to by:bucket -> all 4 sections (including 0-model cloud_a:canary:model-fast-v1) render collapsed.
                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-reset="1"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:bucket';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                init = await ev("Array.from(document.querySelectorAll('.mobs-bucket')).map(b => ({ key: b.getAttribute('data-rkey'), open: b.open, txt: b.querySelector('summary')?.textContent || '' }))")
                keys = {item["key"]: item for item in init}
                assert "b:cloud_a:prod+staging:shared-pool-v2" in keys, init
                assert "b:cloud_a:canary:shared-pool-v2" in keys, init
                assert "b:cloud_a:canary:model-fast-v1" in keys, init
                assert "b:alt-provider:shared-pool" in keys, init
                assert all(item["open"] is False for item in init), init
                assert "0 models" in keys["b:cloud_a:canary:model-fast-v1"]["txt"], keys

                await ev("""(() => {
                    document.querySelector('[data-rkey="b:cloud_a:prod+staging:shared-pool-v2"] > summary').click();
                    document.querySelector('[data-rkey="b:cloud_a:canary:shared-pool-v2"] > summary').click();
                    document.querySelector('[data-rkey="b:alt-provider:shared-pool"] > summary').click();
                })()""")
                await asyncio.sleep(0.08)
                await ev("""(() => {
                    document.querySelector('[data-rkey="b:cloud_a:prod+staging:shared-pool-v2"] .mobs-model-row')?.click();
                    document.querySelector('[data-rkey="b:cloud_a:canary:shared-pool-v2"] .mobs-model-row')?.click();
                    document.querySelector('[data-rkey="b:alt-provider:shared-pool"] .mobs-model-row')?.click();
                })()""")
                await asyncio.sleep(0.08)
                per_sec = await ev("""(() => ({
                    prod: document.querySelector('[data-rkey="b:cloud_a:prod+staging:shared-pool-v2"] .mobs-model-detail-row')?.textContent || '',
                    canary: document.querySelector('[data-rkey="b:cloud_a:canary:shared-pool-v2"] .mobs-model-detail-row')?.textContent || '',
                    alt: document.querySelector('[data-rkey="b:alt-provider:shared-pool"] .mobs-model-detail-row')?.textContent || '',
                }))()""")
                assert "LIVE" in per_sec["prod"] and "Primary prod+staging detail" in per_sec["prod"], per_sec
                assert "429_EXHAUSTED" in per_sec["canary"] and "Canary 429 cooldown" in per_sec["canary"], per_sec
                assert "DEAD" in per_sec["alt"] and "Unavailable" in per_sec["alt"] and "Primary prod+staging detail" not in per_sec["alt"], per_sec
                dead_muted = await ev("Boolean(document.querySelector('[data-rkey=\"b:alt-provider:shared-pool\"] .mobs-bar-fill.is-muted'))")
                assert dead_muted is True, "DEAD lane must render muted bar fill, not bright green 100% left"

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:bucket surface:cloud_a:canary';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                surf_only = await ev("({ keys: Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.getAttribute('data-rkey')), rows: Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey')) })")
                assert set(surf_only["keys"]) == {"b:cloud_a:canary:shared-pool-v2", "b:cloud_a:canary:model-fast-v1"} and surf_only["rows"] == ["m:model-pro-v2"], surf_only

                await ev("""(() => {
                    document.querySelector('[data-mobs-filter-bar="1"] [data-filter-reset="1"]')?.click();
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'by:bucket canary';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                free_ap = await ev("({ keys: Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.getAttribute('data-rkey')), rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey')) })")
                assert set(free_ap["keys"]) == {"b:cloud_a:canary:shared-pool-v2", "b:cloud_a:canary:model-fast-v1"} and free_ap["rows"] == ["m:model-pro-v2"], free_ap

                # 6. Legacy ?mobsProvider=cloud_a:prod+staging and ?mobsFilters=[{col:in_config,op:=,val:false}] hydrate cleanly into <imp-filter-bar>.
                await ev("window.__mobsPreReload = true; window.history.replaceState(null, '', '/?mobsProvider=cloud_a%3Aprod%2Bstaging')")
                await call("Page.reload")
                for _ in range(60):
                    ok2 = await ev("(() => { if (window.__mobsPreReload) return false; const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row:not(.hidden)').length === 1 && document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')); })()")
                    if ok2:
                        break
                    await asyncio.sleep(0.15)
                assert ok2, "Legacy ?mobsProvider=cloud_a:prod+staging did not migrate to 1 row"
                mig = await ev("({ row: document.querySelector('.mobs-model-row:not(.hidden)')?.getAttribute('data-rkey') || '', q: document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')?.value || '' })")
                assert mig["row"] == "m:model-pro-v2@cloud_a" and "provider=cloud_a:prod+staging" in mig["q"], mig

                await ev("window.__mobsPreReload = true; window.history.replaceState(null, '', '/?mobsFilters=' + encodeURIComponent(JSON.stringify([{ col: 'in_config', op: '=', val: 'false' }])))")
                await call("Page.reload")
                for _ in range(60):
                    ok3 = await ev("(() => { if (window.__mobsPreReload) return false; const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')); })()")
                    if ok3:
                        break
                    await asyncio.sleep(0.15)
                assert ok3
                neg_cfg = await ev("({ q: document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input')?.value || '', rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey')) })")
                assert "-in:config" in neg_cfg["q"] and len(neg_cfg["rows"]) == 0, f"Legacy in_config=false must hydrate to -in:config: {neg_cfg}"
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.value = 'in:config';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.1)
                pos_cfg = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey'))")
                assert len(pos_cfg) == 2 and any("alt-provider" in r for r in pos_cfg), f"in:config should match both surfaces of in_config=true model: {pos_cfg}"
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;

    u.end().await;
}

#[tokio::test]
async fn models_widget_low_and_exhausted_statuses_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_low_exhausted_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("models-low-exhausted-cdp");
            let now_ms = store.now_ms();
            for (bkey, prov, surf, bid, dname, rem) in [
                ("provider-a:proj-low", "provider-a", "provider-a", "proj-low", "Provider-A Low", 0.08),
                ("provider-b:proj-zero", "provider-b", "provider-b", "proj-zero", "Provider-B Exhausted", 0.0),
                ("gemini_api:proj-ok", "gemini_api", "gemini_api", "proj-ok", "Gemini API Healthy", 0.92),
            ] {
                upsert_quota_bucket(
                    store,
                    &caller,
                    QuotaBucket {
                        bucket_key: bkey.into(),
                        provider: prov.into(),
                        surface: surf.into(),
                        rollup_group: None,
                        bucket_id: bid.into(),
                        display_name: dname.into(),
                        sharing_scope: format!("SHARED {prov}"),
                        capacity: Some(120.0),
                        capacity_unit: Some("RPM".into()),
                        window: Some("1m".into()),
                        no_limit: false,
                        remaining_fraction: Some(rem),
                        remaining_units_est: Some(120.0 * rem),
                        reset_time_ms: Some(now_ms + 60_000),
                        burn_pct_per_hr: Some(1.0),
                        delta_pct: Some(0.0),
                        meta: json!({}),
                        updated_ms: now_ms,
                    },
                )
                .unwrap();
                append_quota_sample(
                    store,
                    &caller,
                    QuotaSample {
                        bucket_key: bkey.into(),
                        ts_ms: now_ms,
                        remaining_fraction: Some(rem),
                        ..Default::default()
                    },
                    now_ms,
                )
                .unwrap();
            }
            let m_low = model_from_json(&json!({
                "id": "provider-a:model-low",
                "display_name": "Provider-A Low Model",
                "provider": "provider-a",
                "surface": "provider-a",
                "bucket_id": "proj-low",
                "status": "low",
                "available": true,
                "meta": { "bucket_key": "provider-a:proj-low", "surface": "provider-a", "buckets": ["provider-a:proj-low"], "surfaces": ["provider-a"] }
            }))
            .unwrap();
            let m_ex = model_from_json(&json!({
                "id": "provider-b-exhausted-model",
                "display_name": "Provider-B Exhausted Model",
                "provider": "provider-b",
                "surface": "provider-b",
                "bucket_id": "proj-zero",
                "status": "exhausted",
                "available": false,
                "last_error": "quota bucket exhausted (0.0% remaining)",
                "meta": { "bucket_key": "provider-b:proj-zero", "surface": "provider-b", "buckets": ["provider-b:proj-zero"], "surfaces": ["provider-b"] }
            }))
            .unwrap();
            let m_ok = model_from_json(&json!({
                "id": "gemini-api-healthy",
                "display_name": "Gemini API Healthy",
                "provider": "gemini_api",
                "surface": "gemini_api",
                "bucket_id": "proj-ok",
                "status": "live",
                "available": true,
                "meta": {
                    "bucket_key": "gemini_api:proj-ok",
                    "surface": "gemini_api",
                    "buckets": ["gemini_api:proj-ok"],
                    "surfaces": ["gemini_api"],
                    "endpoints": [{
                        "surface": "gemini_api",
                        "url": "https://api.example.com/v1beta/models/flash:streamGenerateContent?alt=sse",
                        "transport": "http-sse",
                        "project": "proj-ok",
                        "target_id": "M901",
                        "backing_model": "flash-2.5",
                        "serving_path": "/serving/flash-prod",
                        "config_path": "config/models.toml",
                        "config_line": 17,
                        "config_url": "https://source.example.com/config/models.toml#L17",
                        "status": "resolved",
                        "detail": "configured via [models.gemini]"
                    }]
                }
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "provider-a", &[m_low], now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "provider-b", &[m_ex], now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "gemini_api", &[m_ok], now_ms).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    ok = await ev("""(() => { const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 3); })()""")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 3 rows"
                rows = await ev("""Array.from(document.querySelectorAll('.mobs-model-row')).map(r => ({
                    key: r.getAttribute('data-rkey'),
                    pills: r.querySelectorAll('.mobs-pill').length,
                    badges: Array.from(r.querySelectorAll('.mobs-status')).map(p => {
                        const cs = getComputedStyle(p);
                        return { cls: p.className, txt: (p.textContent || '').trim(), bw: cs.borderTopWidth, bg: cs.backgroundColor };
                    })
                }))""")
                assert all(r["pills"] == 0 for r in rows), rows
                by_k = {r["key"]: r["badges"] for r in rows}
                assert any(b["txt"] == "Low · 8% left" and "is-warn" in b["cls"] and b["bw"] == "0px" and b["bg"] == "rgba(0, 0, 0, 0)" for b in by_k["m:provider-a:model-low"]), by_k
                assert any(b["txt"] == "Exhausted · 0% left" and "is-bad" in b["cls"] and b["bw"] == "0px" and b["bg"] == "rgba(0, 0, 0, 0)" for b in by_k["m:provider-b-exhausted-model"]), by_k
                assert any(b["txt"] == "Live · 92% left" and "is-live" in b["cls"] and b["bw"] == "0px" and b["bg"] == "rgba(0, 0, 0, 0)" for b in by_k["m:gemini-api-healthy"]), by_k
                await snap_png("low_exhausted_light.png")

                # Expand gemini-api-healthy row and verify 1. What it is endpoint provenance + copy button + config link.
                await ev("document.querySelector('[data-mobs-expand=\"gemini-api-healthy\"]')?.click()")
                await asyncio.sleep(0.08)
                ep_info = await ev("""(() => {
                    const sec = document.querySelector('[data-rkey="md:gemini-api-healthy"] [data-mobs-section="what-it-is"]');
                    const link = sec?.querySelector('a.mobs-ep-link');
                    const copyBtn = sec?.querySelector('[data-mobs-copy-url]');
                    return {
                        txt: sec?.textContent || '',
                        href: link?.getAttribute('href') || '',
                        copyUrl: copyBtn?.getAttribute('data-mobs-copy-url') || '',
                    };
                })()""")
                assert "M901" in ep_info["txt"] and "flash-2.5" in ep_info["txt"] and "/serving/flash-prod" in ep_info["txt"], ep_info
                assert ep_info["href"] == "https://source.example.com/config/models.toml#L17", ep_info
                assert ep_info["copyUrl"] == "https://api.example.com/v1beta/models/flash:streamGenerateContent?alt=sse", ep_info
                # F1 XSS regression: javascript: / data: URLs in endpoint config_url or source_links must never render an <a href>
                xss_check = await ev("""(() => {
                    const raw = structuredClone(window.IMP.state());
                    const target = raw.models.find(m => m.id === 'gemini-api-healthy');
                    target.endpoints[0].config_url = 'javascript:alert(1)';
                    const b = raw.quota_buckets.find(x => x.bucket_key === target.bucket_key);
                    if (b) b.source_links = [{ label: 'Bad', url: 'javascript:alert(2)', detail: '' }];
                    window.IMP.state = () => raw;
                    window.__IMP_MODELS_DATA.rerenderCurrent();
                    const det = document.querySelector('[data-rkey="md:gemini-api-healthy"]');
                    const badLinks = Array.from(det?.querySelectorAll('a[href]') || []).filter(a => !/^https?:/i.test(a.getAttribute('href') || ''));
                    return { badCount: badLinks.length, txt: det?.textContent || '' };
                })()""")
                assert xss_check["badCount"] == 0 and "config/models.toml:17" in xss_check["txt"], xss_check
                await snap_png("endpoints_drawer_light.png")

                # <imp-filter-bar> free-text search matches endpoint targetId and servingPath.
                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = '/serving/flash-prod';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                ep_keys = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey'))")
                assert ep_keys == ["m:gemini-api-healthy"], ep_keys

                await ev("""(() => {
                    const inp = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-input');
                    inp.focus(); inp.value = 'status:exhausted';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.12)
                ex_keys = await ev("Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey'))")
                assert ex_keys == ["m:provider-b-exhausted-model"], ex_keys
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_exclusion_taxonomy_and_mobile_443_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_exclusion_taxonomy_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("models-exclusion-cdp");
            let now_ms = store.now_ms();
            for (bkey, prov, surf, bid, dname, no_lim, rem) in [
                (
                    "vertex:example-vertex-project",
                    "vertex",
                    "vertex",
                    "example-vertex-project",
                    "Vertex AI (global)",
                    true,
                    None,
                ),
                (
                    "cloud_a:prod+staging:default",
                    "cloud_a",
                    "cloud_a:prod+staging",
                    "default",
                    "Cloud A prod+staging",
                    false,
                    Some(0.95),
                ),
                (
                    "cloud_a:canary:default",
                    "cloud_a",
                    "cloud_a:canary",
                    "default",
                    "Cloud A canary",
                    false,
                    Some(0.90),
                ),
            ] {
                upsert_quota_bucket(
                    store,
                    &caller,
                    QuotaBucket {
                        bucket_key: bkey.into(),
                        provider: prov.into(),
                        surface: surf.into(),
                        rollup_group: None,
                        bucket_id: bid.into(),
                        display_name: dname.into(),
                        sharing_scope: "SHARED".into(),
                        capacity: if no_lim { None } else { Some(100.0) },
                        capacity_unit: if no_lim { None } else { Some("units".into()) },
                        window: Some("20h".into()),
                        no_limit: no_lim,
                        remaining_fraction: rem,
                        remaining_units_est: rem.map(|r| r * 100.0),
                        reset_time_ms: Some(now_ms + 3_600_000),
                        burn_pct_per_hr: Some(0.5),
                        delta_pct: Some(0.0),
                        meta: json!({}),
                        updated_ms: now_ms,
                    },
                )
                .unwrap();
            }

            let mut cloud_a_img_meta = json!({
                "buckets": ["cloud_a:prod+staging:default", "cloud_a:canary:default"],
                "surfaces": ["cloud_a", "cloud_a:prod+staging", "cloud_a:canary"],
                "last_error": "non-agent or modality-specific model",
                "probe_detail": "non-agent or modality-specific model",
            });
            let mut img = model_from_json(&json!({
                "id": "gemini-2.5-flash-image",
                "provider": "cloud_a",
                "display_name": "gemini-2.5-flash-image",
                "surface": "cloud_a:prod+staging",
                "bucket_key": "cloud_a:prod+staging:default",
                "bucket_id": "default",
                "status": "non_agent",
                "available": false,
                "last_error": "non-agent or modality-specific model",
                "probe_detail": "non-agent or modality-specific model",
                "probes": [
                    {
                        "target": "cloud_a:prod+staging",
                        "status": "non_agent",
                        "available": false,
                        "detail": "non-agent or modality-specific model",
                        "bucket_key": "cloud_a:prod+staging:default",
                        "updated_ms": now_ms
                    },
                    {
                        "target": "cloud_a:canary",
                        "status": "non_agent",
                        "available": false,
                        "detail": "non-agent or modality-specific model",
                        "bucket_key": "cloud_a:canary:default",
                        "updated_ms": now_ms
                    }
                ]
            }))
            .unwrap();
            img.meta = cloud_a_img_meta.take();

            let vertex_models = vec![
                model_from_json(&json!({
                    "id": "vertex:gemini-2.5-flash",
                    "provider": "vertex",
                    "display_name": "vertex:gemini-2.5-flash",
                    "surface": "vertex",
                    "bucket_key": "vertex:example-vertex-project",
                    "bucket_id": "example-vertex-project",
                    "status": "live",
                    "available": true,
                    "no_limit": true
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "vertex:gemini-2.5-flash-tts",
                    "provider": "vertex",
                    "display_name": "vertex:gemini-2.5-flash-tts",
                    "surface": "vertex",
                    "bucket_key": "vertex:example-vertex-project",
                    "bucket_id": "example-vertex-project",
                    "status": "non_agent",
                    "available": false,
                    "no_limit": true,
                    "last_error": "non-agent / modality-specific publisher model",
                    "probe_detail": "non-agent / modality-specific publisher model"
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "vertex:gemini-1.5-pro-002",
                    "provider": "vertex",
                    "display_name": "vertex:gemini-1.5-pro-002",
                    "surface": "vertex",
                    "bucket_key": "vertex:example-vertex-project",
                    "bucket_id": "example-vertex-project",
                    "status": "dead",
                    "available": false,
                    "no_limit": true,
                    "last_error": "retired or shutdown Vertex model",
                    "probe_detail": "retired or shutdown Vertex model"
                }))
                .unwrap(),
            ];
            let cloud_a_models = vec![
                img,
                model_from_json(&json!({
                    "id": "claude-sonnet-4-6",
                    "provider": "cloud_a",
                    "display_name": "claude-sonnet-4-6",
                    "surface": "cloud_a:prod+staging",
                    "bucket_key": "cloud_a:prod+staging:default",
                    "bucket_id": "default",
                    "status": "excluded",
                    "available": false,
                    "last_error": "dropped fallback -> claude-sonnet-4-6-thinking",
                    "probe_detail": "dropped fallback -> claude-sonnet-4-6-thinking"
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "gpt-6.2-astra-high-bon-le",
                    "provider": "cloud_a",
                    "display_name": "gpt-6.2-astra-high-bon-le",
                    "surface": "cloud_a:prod+staging",
                    "bucket_key": "cloud_a:prod+staging:default",
                    "bucket_id": "default",
                    "status": "unsupported",
                    "available": false,
                    "last_error": "ChatCompletions endpoint mismatch (HTTP 400 on v1beta)",
                    "probe_detail": "ChatCompletions endpoint mismatch (HTTP 400 on v1beta)"
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "vertex", &vertex_models, now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "cloud_a", &cloud_a_models, now_ms).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(120):
                    booted = await ev("Boolean(window.IMP && window.TMUX_APPLY_SNAPSHOT && document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active'))")
                    if booted:
                        break
                    await asyncio.sleep(0.05)
                assert booted, "UI failed to boot"
                ok = False
                for idx in range(100):
                    ok = await ev(f"(() => {{ const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if ({'true' if idx % 10 == 0 else 'false'} && m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length >= 6); }})()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 6 taxonomy rows"

                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.15)

                rows = await ev("""Array.from(document.querySelectorAll('.mobs-model-row')).map(r => ({
                    key: r.getAttribute('data-rkey'),
                    txt: (r.querySelector('.mobs-td-quota')?.textContent || '').trim(),
                    tones: Array.from(r.querySelectorAll('.mobs-status')).map(s => s.className),
                }))""")
                by_k = {r["key"]: r for r in rows}
                assert "Live" in by_k["m:vertex:gemini-2.5-flash"]["txt"], by_k
                assert "Non-agent · TTS" in by_k["m:vertex:gemini-2.5-flash-tts"]["txt"], by_k
                assert all("is-bad" not in c for c in by_k["m:vertex:gemini-2.5-flash-tts"]["tones"]), by_k
                assert "Dead · retired" in by_k["m:vertex:gemini-1.5-pro-002"]["txt"], by_k
                assert "Non-agent" in by_k["m:gemini-2.5-flash-image"]["txt"] and "image" in by_k["m:gemini-2.5-flash-image"]["txt"], by_k
                assert "Dead" not in by_k["m:gemini-2.5-flash-image"]["txt"], by_k
                assert "Dropped · → claude-sonnet-4-6-thinking" in by_k["m:claude-sonnet-4-6"]["txt"], by_k
                assert "Unsupported · HTTP 400" in by_k["m:gpt-6.2-astra-high-bon-le"]["txt"], by_k

                # Low Headroom chip filters only real metered finite pools <=15% (0 here; unavailable/dead/unsupported are separated from low-quota!).
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"low_headroom\"]')?.click()")
                low_rows = await ev("document.querySelectorAll('.mobs-model-row:not(.hidden)').length")
                assert low_rows == 0, f"Expected 0 low-headroom finite pool models, got {low_rows}"
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"low_headroom\"]')?.click()")

                await ev("document.querySelector('.mobs-table')?.scrollIntoView({ block: 'start' })")
                await asyncio.sleep(0.1)
                await snap_png("exclusion_taxonomy_443_light.png")
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_usage_units_and_alignment_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_usage_units_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("models-usage-units-cdp");
            let now_ms = store.now_ms();

            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "cloud_a:prod+staging:shared-pool".into(),
                    provider: "cloud_a".into(),
                    surface: "cloud_a:prod+staging".into(),
                    rollup_group: None,
                    bucket_id: "shared-pool".into(),
                    display_name: "Shared Pool".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(20_000.0),
                    capacity_unit: Some("RPM".into()),
                    window: Some("1m".into()),
                    no_limit: true,
                    remaining_fraction: Some(1.0),
                    remaining_units_est: None,
                    reset_time_ms: None,
                    burn_pct_per_hr: None,
                    delta_pct: None,
                    meta: json!({
                        "aggregate_reqs_1h": 1_200_000.0,
                        "aggregate_rpm": 20_000.0,
                        "aggregate_throttle_pct": 0.0
                    }),
                    updated_ms: now_ms,
                },
            )
            .unwrap();

            // Model 1: active 1h + 24h collector my_usage + remote 1h telemetry (should sort #1 under usage:desc).
            let m_active_1h = model_from_json(&json!({
                "id": "model-active-v1",
                "display_name": "model-active-v1",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": {
                    "bucket_key": "cloud_a:prod+staging:shared-pool",
                    "aggregate_reqs_1h": 665_400.0,
                    "aggregate_rpm": 11_090.0,
                    "aggregate_throttled_1h": 13_308.0,
                    "aggregate_throttle_pct": 2.0,
                    "my_usage": {
                        "scope": "mine",
                        "source": "collector",
                        "w1h": { "requests": 480, "rpm": 8.0, "total_tokens": 120_000, "non_cached_tokens": 90_000 },
                        "w24h": { "requests": 11_500, "total_tokens": 4_200_000_000_i64, "non_cached_tokens": 436_900_000_i64 },
                        "wall": { "requests": 11_500, "total_tokens": 4_200_000_000_i64, "non_cached_tokens": 436_900_000_i64 },
                        "active_agents": ["lead"],
                        "endpoints": {}
                    }
                }
            }))
            .unwrap();

            // Model 2: 0 in 1h, 713 in 24h collector my_usage + remote 1h telemetry (should sort #2 under usage:desc).
            let m_24h_only = model_from_json(&json!({
                "id": "model-pro-v2",
                "display_name": "model-pro-v2",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": {
                    "bucket_key": "cloud_a:prod+staging:shared-pool",
                    "aggregate_reqs_1h": 9_300_000.0,
                    "aggregate_rpm": 154_900.0,
                    "aggregate_throttled_1h": 93_000.0,
                    "aggregate_throttle_pct": 1.0,
                    "my_usage": {
                        "scope": "mine",
                        "source": "collector",
                        "w1h": { "requests": 0, "rpm": 0.0, "total_tokens": 0, "non_cached_tokens": 0 },
                        "w24h": { "requests": 713, "total_tokens": 244_700_000, "non_cached_tokens": 100_000_000 },
                        "wall": { "requests": 713, "total_tokens": 244_700_000, "non_cached_tokens": 100_000_000 },
                        "active_agents": [],
                        "endpoints": {}
                    }
                }
            }))
            .unwrap();

            // Model 3: 0 local usage, pool-only aggregate telemetry (should sort #4 under usage:desc).
            let m_pool_only = model_from_json(&json!({
                "id": "tab_flash_lite",
                "display_name": "tab_flash_lite",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": {
                    "bucket_key": "cloud_a:prod+staging:shared-pool",
                    "my_usage": {
                        "scope": "mine",
                        "source": "collector",
                        "w1h": { "requests": 0, "rpm": 0.0, "total_tokens": 0, "non_cached_tokens": 0 },
                        "w24h": { "requests": 0, "total_tokens": 0, "non_cached_tokens": 0 },
                        "wall": { "requests": 0, "total_tokens": 0, "non_cached_tokens": 0 },
                        "active_agents": [],
                        "endpoints": {}
                    }
                }
            }))
            .unwrap();

            // Model 4: Store-only local usage (no my_usage), no remote aggregate (should sort #3 under usage:desc).
            let m_store_only = model_from_json(&json!({
                "id": "local-store-model",
                "display_name": "local-store-model",
                "provider": "vertex",
                "surface": "vertex",
                "status": "live",
                "available": true,
                "no_limit": true
            }))
            .unwrap();

            upsert_models_for_provider(store, &caller, "cloud_a", &[m_active_1h, m_24h_only, m_pool_only], now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "vertex", &[m_store_only], now_ms).unwrap();

            ensure_usage_tables(store).unwrap();
            append_usage_batch(
                store,
                &caller,
                &[UsageRecord {
                    id: "u-store".into(),
                    ts_ms: now_ms - 120_000,
                    agent_id: "worker1".into(),
                    provider: "vertex".into(),
                    endpoint: "vertex".into(),
                    bucket_key: "".into(),
                    model: "local-store-model".into(),
                    requests: 12,
                    tokens_in: 3000,
                    tokens_out: 1000,
                    source: "live".into(),
                    ..Default::default()
                }],
            )
            .unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    if await ev("window.location.protocol === 'http:' && document.readyState === 'complete'"):
                        break
                    await asyncio.sleep(0.1)
                await ev("window.__mobsPreReload = true; window.history.replaceState(null, '', '/?mobsSort=usage%3Adesc')")
                await call("Page.reload")
                for _ in range(60):
                    ok = await ev("""(() => {
                        if (window.__mobsPreReload) return false;
                        const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab'));
                        const m = tabs.find(t => (t.textContent || '').includes('Models'));
                        if (m && !m.classList.contains('active')) m.click();
                        return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 4);
                    })()""")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 4 rows after ?mobsSort=usage:desc reload"

                snap = await ev("""(() => {
                    const thUsage = document.querySelector('.mobs-th-usage')?.textContent?.trim() || '';
                    const rows = Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row')).map(r => {
                        const br = r.getBoundingClientRect();
                        const lines = Array.from(r.querySelectorAll('.mobs-td-usage .mobs-mine-total-row')).map(el => (el.textContent || '').replace(/\\s+/g, ' ').trim());
                        return {
                            key: r.getAttribute('data-rkey'),
                            h: Math.round(br.height),
                            usageTxt: (r.querySelector('.mobs-td-usage')?.textContent || '').replace(/\\s+/g, ' ').trim(),
                            lines,
                        };
                    });
                    const hasUsageLink = Boolean(document.querySelector('[data-mobs-open-usage="1"]'));
                    return {
                        thUsage,
                        rows,
                        hasUsageLink,
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                    };
                })()""")

                assert "Usage (Mine / Total)" in snap["thUsage"] and "↓" in snap["thUsage"], f"Expected sorted Usage header with Mine / Total: {snap}"
                assert snap["sw"] <= snap["iw"], snap
                assert snap["hasUsageLink"] is True, snap

                assert [r["key"] for r in snap["rows"]] == [
                    "m:model-active-v1",
                    "m:model-pro-v2",
                    "m:local-store-model",
                    "m:tab_flash_lite",
                ], snap["rows"]

                for r in snap["rows"]:
                    assert r["h"] <= 56, f"Collapsed row height exceeded 56px: {r}"

                r_active, r_24h, r_store, r_pool = snap["rows"]
                assert any("1h" in l and "480 / 665.4K reqs" in l and "2% cap-429" in l for l in r_active["lines"]), r_active
                assert any("24h" in l and "11.5K / — reqs" in l and "4.2B / — tok" in l for l in r_active["lines"]), r_active

                assert any("1h" in l and "0 / 9.3M reqs" in l and "1% cap-429" in l for l in r_24h["lines"]), r_24h
                assert any("24h" in l and "713 / — reqs" in l and "244.7M / — tok" in l for l in r_24h["lines"]), r_24h

                assert any("24h" in l and "12 reqs" in l and "4K tok" in l for l in r_store["lines"]), r_store
                assert any("24h" in l and "12 reqs" in l and "4K tok" in l for l in r_store["lines"]), r_store

                assert any("1h" in l and "0 / — reqs" in l for l in r_pool["lines"]) and "1.2M" not in r_pool["usageTxt"], r_pool

                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.1)
                await snap_png("usage_units_1440_light.png")
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.1)
                await snap_png("usage_units_1440_dark.png")

                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                    await asyncio.sleep(0.15)
                    mob = await ev("""(() => {
                        const tblWrap = document.querySelector('.mobs-table-wrap');
                        const rows = Array.from(document.querySelectorAll('.mobs-model-row')).map(r => {
                            const cell = r.querySelector('.mobs-mine-total-cell')?.getBoundingClientRect();
                            return {
                                key: r.getAttribute('data-rkey'),
                                h: Math.round(r.getBoundingClientRect().height),
                                cellRight: cell ? Math.round(cell.right) : 0,
                            };
                        });
                        return {
                            sw: document.documentElement.scrollWidth,
                            iw: window.innerWidth,
                            tblSw: tblWrap ? tblWrap.scrollWidth : 0,
                            tblCw: tblWrap ? tblWrap.clientWidth : 0,
                            rows,
                        };
                    })()""")
                    assert mob["sw"] <= mob["iw"], f"Mobile 443x511 overflow ({theme}): {mob}"
                    assert mob["tblSw"] <= mob["tblCw"] + 1, f"Mobile 443x511 table wrap horizontal overflow ({theme}): {mob}"
                    assert all(r["h"] <= 82 for r in mob["rows"]), f"Mobile 443x511 row too tall ({theme}): {mob}"
                    assert all(0 < r["cellRight"] <= mob["iw"] for r in mob["rows"]), f"Mobile 443x511 paired Mine / Total cell clipped ({theme}): {mob}"
                    await snap_png(f"usage_units_443_{theme}.png")
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_sort_matches_visible_columns_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_sort_visible_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("models-sort-visible-cdp");
            let now_ms = store.now_ms();

            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "cloud_a:prod+staging:shared-pool".into(),
                    provider: "cloud_a".into(),
                    surface: "cloud_a:prod+staging".into(),
                    rollup_group: None,
                    bucket_id: "shared-pool".into(),
                    display_name: "Shared Pool".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(1000.0),
                    capacity_unit: Some("RPM".into()),
                    window: Some("1m".into()),
                    no_limit: true,
                    remaining_fraction: Some(1.0),
                    remaining_units_est: None,
                    reset_time_ms: None,
                    burn_pct_per_hr: None,
                    delta_pct: None,
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();

            // Replicate post-079657: displayName order is slot2 ("Alpha") -> slot4 ("Beta") -> slot1 ("Gamma") -> slot3 ("Delta"),
            // while visible Model column renders id (`pool-slot1-*` .. `pool-slot4-*`).
            let s1 = model_from_json(&json!({
                "id": "pool-slot1-shared-high",
                "display_name": "Gamma Backup Slot 1",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": { "bucket_key": "cloud_a:prod+staging:shared-pool" }
            }))
            .unwrap();
            let s2 = model_from_json(&json!({
                "id": "pool-slot2-shared-high",
                "display_name": "Alpha Pro Slot 2",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": { "bucket_key": "cloud_a:prod+staging:shared-pool" }
            }))
            .unwrap();
            let s3 = model_from_json(&json!({
                "id": "pool-slot3-shared-high",
                "display_name": "Delta Ultra Slot 3",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": { "bucket_key": "cloud_a:prod+staging:shared-pool" }
            }))
            .unwrap();
            let s4 = model_from_json(&json!({
                "id": "pool-slot4-shared-high",
                "display_name": "Beta Flash Slot 4",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": { "bucket_key": "cloud_a:prod+staging:shared-pool" }
            }))
            .unwrap();
            let s1_dropped = model_from_json(&json!({
                "id": "pool-slot1-shared-low",
                "display_name": "Zeta Dropped Slot 1",
                "provider": "cloud_a",
                "surface": "cloud_a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "deprecated",
                "available": false,
                "no_limit": false,
                "meta": {
                    "bucket_key": "cloud_a:prod+staging:shared-pool",
                    "dropped_from": ["pool-slot1-shared-low"]
                }
            }))
            .unwrap();

            upsert_models_for_provider(
                store,
                &caller,
                "cloud_a",
                &[s2, s4, s1, s3, s1_dropped],
                now_ms,
            )
            .unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    if await ev("window.location.protocol === 'http:' && document.readyState === 'complete'"):
                        break
                    await asyncio.sleep(0.1)
                await ev("window.__mobsSortReload = true; window.history.replaceState(null, '', '/?mobsSort=name%3Aasc')")
                await call("Page.reload")
                for _ in range(60):
                    ok = await ev("""(() => {
                        if (window.__mobsSortReload) return false;
                        const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab'));
                        const m = tabs.find(t => (t.textContent || '').includes('Models'));
                        if (m && !m.classList.contains('active')) m.click();
                        return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 5);
                    })()""")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 5 rows"

                names_asc = await ev("Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row .mobs-model-id')).map(e => e.textContent)")
                assert names_asc == [
                    "pool-slot1-shared-high",
                    "pool-slot1-shared-low",
                    "pool-slot2-shared-high",
                    "pool-slot3-shared-high",
                    "pool-slot4-shared-high",
                ], f"name:asc must sort by visible model id, got: {names_asc}"

                # Quota desc must rank unavailable/dropped model below live unmetered models even if sharing an unmetered pool.
                await ev("document.querySelector('[data-th-sort=\"quota\"]')?.click()")
                await asyncio.sleep(0.1)
                quota_desc = await ev("Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row .mobs-model-id')).map(e => e.textContent)")
                assert quota_desc[-1] == "pool-slot1-shared-low", f"quota:desc should place dropped/unavailable model last, got: {quota_desc}"
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_wave5b_ia_reconciliation_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_wave5b_ia_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let now_ms = 1_770_000_000_000i64;
            let caller = Caller::new("wave5b-test");

            for (key, prov, surf, bid, name, scope, cap, no_limit, rem, extra_meta) in [
                (
                    "cloud_a:prod:shared",
                    "cloud_a",
                    "cloud_a:prod",
                    "prod-shared",
                    "Cloud A Prod",
                    "shared",
                    None,
                    true,
                    None,
                    json!({
                        "aggregate": {
                            "reqs_1h": 1_200_000.0,
                            "rpm": 20_000.0,
                            "throttle_pct": 0.5,
                            "capacity_429_1h": 6_000.0,
                            "capacity_429_pct": 0.5,
                            "errors_5xx_1h": 0.0,
                            "errors_5xx_pct": 0.0
                        },
                        "surface_aggregate_totals": {
                            "cloud_a:prod": {
                                "reqs_1h": 1_200_000.0,
                                "rpm": 20_000.0,
                                "capacity_429_pct": 0.5,
                                "errors_5xx_pct": 0.0
                            },
                            "cloud_a:staging": {
                                "reqs_1h": 40_000.0,
                                "rpm": 666.7,
                                "capacity_429_pct": 0.2,
                                "errors_5xx_pct": 0.0
                            }
                        }
                    }),
                ),
                (
                    "cloud_a:staging:shared",
                    "cloud_a",
                    "cloud_a:staging",
                    "staging-shared",
                    "Cloud A Staging",
                    "shared",
                    Some(100.0),
                    false,
                    Some(0.11),
                    json!({}),
                ),
                (
                    "cloud_a:prod+staging:shared",
                    "cloud_a",
                    "cloud_a:prod+staging",
                    "prod-staging-shared",
                    "Cloud A Combined",
                    "shared",
                    Some(100.0),
                    false,
                    Some(0.62),
                    json!({}),
                ),
                (
                    "google:vertex-unmetered",
                    "google",
                    "vertex",
                    "vertex-unmetered",
                    "Vertex Unmetered",
                    "unthrottled",
                    None,
                    true,
                    None,
                    json!({}),
                ),
            ] {
                upsert_quota_bucket(
                    store,
                    &caller,
                    QuotaBucket {
                        bucket_key: key.into(),
                        provider: prov.into(),
                        surface: surf.into(),
                        rollup_group: None,
                        bucket_id: bid.into(),
                        display_name: name.into(),
                        sharing_scope: scope.into(),
                        capacity: cap,
                        capacity_unit: cap.map(|_| "units".into()),
                        window: Some("20h".into()),
                        no_limit,
                        remaining_fraction: rem,
                        remaining_units_est: rem.map(|r| r * 100.0),
                        reset_time_ms: Some(now_ms + 3_600_000),
                        burn_pct_per_hr: Some(2.0),
                        delta_pct: None,
                        meta: extra_meta,
                        updated_ms: now_ms,
                    },
                )
                .unwrap();
            }

            let mut m_slot1_high = model_from_json(&json!({
                "id": "pool-slot1-shared-high",
                "provider": "cloud_a",
                "surface": "prod",
                "surfaces": ["cloud_a:prod", "cloud_a:staging", "cloud_a:prod+staging"],
                "buckets": ["cloud_a:prod:shared", "cloud_a:staging:shared", "cloud_a:prod+staging:shared"],
                "slot_family": "slot1",
                "available": true,
                "status": "live",
                "in_config": true,
                "config_source": "config.toml",
                "cost_shorthand": "$3/$15",
                "cost_summary": "$3/1M in · $15/1M out",
                "no_limit": true,
                "max_tokens": 1_000_000,
                "max_output_tokens": 65_536,
                "aggregate_reqs_1h": 720.0,
                "aggregate_rpm": 12.0,
                "aggregate_throttle_pct": 1.25,
                "aggregate_capacity_429_1h": 9.0,
                "aggregate_capacity_429_pct": 1.25,
                "aggregate_user_quota_429_1h": 0.0,
                "aggregate_user_quota_429_pct": 0.0,
                "aggregate_errors_5xx_1h": 0.0,
                "aggregate_errors_5xx_pct": 0.0
            }))
            .unwrap();
            m_slot1_high.meta = json!({
                "in_config": true,
                "config_source": "config.toml",
                "buckets": ["cloud_a:prod:shared", "cloud_a:staging:shared", "cloud_a:prod+staging:shared"],
                "cost_shorthand": "$3/$15",
                "cost_summary": "$3/1M in · $15/1M out",
                "slot_family": "slot1",
                "my_usage": {
                    "w1h": { "requests": 0, "total_tokens": 0, "non_cached_tokens": 0, "errors_429": 0, "errors_429_tracked": false, "est_weighted_units": 0.0 },
                    "w24h": { "requests": 575, "total_tokens": 4_770_000_000u64, "non_cached_tokens": 442_900_000u64, "errors_429": 0, "errors_429_tracked": false, "est_weighted_units": 95_400_000.0 }
                },
                "aggregate": {
                    "reqs_1h": 720.0,
                    "rpm": 12.0,
                    "throttle_pct": 1.25,
                    "capacity_429_1h": 9.0,
                    "capacity_429_pct": 1.25,
                    "user_quota_429_1h": 0.0,
                    "user_quota_429_pct": 0.0,
                    "errors_5xx_1h": 0.0,
                    "errors_5xx_pct": 0.0
                }
            });

            let mut m_slot1_low = model_from_json(&json!({
                "id": "pool-slot1-shared-low",
                "provider": "cloud_a",
                "surface": "prod",
                "surfaces": ["cloud_a:prod"],
                "buckets": ["cloud_a:prod:shared"],
                "slot_family": "slot1",
                "available": true,
                "status": "live",
                "in_config": false
            }))
            .unwrap();
            m_slot1_low.meta = json!({
                "slot_family": "slot1",
                "my_usage": {
                    "w1h": { "requests": 0, "total_tokens": 0, "non_cached_tokens": 0, "errors_429": 0, "errors_429_tracked": false },
                    "w24h": { "requests": 0, "total_tokens": 0, "non_cached_tokens": 0, "errors_429": 0, "errors_429_tracked": false }
                }
            });

            let mut m_slot2_outage = model_from_json(&json!({
                "id": "pool-slot2-outage",
                "provider": "google",
                "surface": "vertex",
                "surfaces": ["google:vertex"],
                "buckets": ["google:vertex-unmetered"],
                "slot_family": "slot2",
                "available": true,
                "status": "live",
                "in_config": false
            }))
            .unwrap();
            m_slot2_outage.meta = json!({
                "slot_family": "slot2",
                "aggregate": {
                    "reqs_1h": 1229.0,
                    "rpm": 20.5,
                    "throttle_pct": 0.0,
                    "capacity_429_1h": 0.0,
                    "capacity_429_pct": 0.0,
                    "user_quota_429_1h": 0.0,
                    "user_quota_429_pct": 0.0,
                    "errors_5xx_1h": 1229.0,
                    "errors_5xx_pct": 100.0
                }
            });

            upsert_models_for_provider(
                store,
                &caller,
                "mixed",
                &[m_slot1_high, m_slot1_low, m_slot2_outage],
                now_ms,
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    let body = r#"
                for _ in range(60):
                    if await ev("window.location.protocol === 'http:' && document.readyState === 'complete'"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(60):
                    ok = await ev("""(() => {
                        const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab'));
                        const m = tabs.find(t => (t.textContent || '').includes('Models'));
                        if (m && !m.classList.contains('active')) m.click();
                        return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length >= 3);
                    })()""")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 3 rows"

                # Inject realistic Wave 5A slot_rollups, endpoint_rollups, and mismatched global mine_usage_summary
                await ev("""(() => {
                    const origState = window.IMP.state;
                    const cloned = JSON.parse(JSON.stringify(origState()));
                    cloned.config_source = 'config.toml';
                    cloned.usage_summary = {
                        requests: 575,
                        total_tokens: 4770000000,
                        non_cached_tokens: 442900000,
                        cached_tokens: 4327100000
                    };
                    cloned.mine_usage_summary = {
                        source: 'collector',
                        w1h: { requests: 120, total_tokens: 50000000, non_cached_tokens: 10000000, errors_429: 0, errors_429_tracked: false },
                        w24h: { requests: 13100, total_tokens: 4770000000, non_cached_tokens: 442900000, errors_429: 0, errors_429_tracked: false },
                        source_links: [{ label: 'Orphan Footer Link', url: 'https://example.invalid/orphan' }]
                    };
                    cloned.slot_rollups = [
                        {
                            slot_id: 'slot1',
                            label: 'Slot 1 (Shared)',
                            serving_path: 'cloud_a:prod',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false, est_weighted_units: 0 },
                            mine_24h: { requests: 575, total_tokens: 4770000000, non_cached_tokens: 442900000, errors_429: 0, errors_429_tracked: false, est_weighted_units: 95400000 },
                            all_users_1h: { reqs_1h: 720, rpm: 12.0, throttle_pct: 1.25, capacity_429_1h: 9, capacity_429_pct: 1.25, user_quota_429_1h: 0, user_quota_429_pct: 0, errors_5xx_1h: 0, errors_5xx_pct: 0 },
                            by_endpoint: [{ endpoint: 'cloud_a:prod', mine_1h: { requests: 0 }, mine_24h: { requests: 575 }, all_users_1h: { reqs_1h: 720, rpm: 12.0 } }],
                            variant_breakdown: [
                                { model: 'pool-slot1-shared-high', mine_1h: { requests: 0 }, mine_24h: { requests: 575 }, all_users_1h: { reqs_1h: 720, rpm: 12.0 } },
                                { model: 'pool-slot1-shared-low', mine_1h: { requests: 0 }, mine_24h: { requests: 0 }, all_users_1h: null }
                            ],
                            source_links: [{ label: 'Raw Link 1', url: 'https://example.invalid/1' }]
                        },
                        {
                            slot_id: 'slot2',
                            label: 'Slot 2 (Outage)',
                            serving_path: 'google:vertex',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            mine_24h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            all_users_1h: { reqs_1h: 1229, rpm: 20.5, throttle_pct: 0.0, capacity_429_1h: 0, capacity_429_pct: 0.0, errors_5xx_1h: 1229, errors_5xx_pct: 100.0 },
                            by_endpoint: [],
                            variant_breakdown: [{ model: 'pool-slot2-outage', mine_1h: { requests: 0 }, mine_24h: { requests: 0 }, all_users_1h: { reqs_1h: 1229, rpm: 20.5, errors_5xx_pct: 100.0 } }],
                            source_links: []
                        }
                    ];
                    cloned.endpoint_rollups = [
                        {
                            endpoint: 'cloud_a:prod',
                            endpoint_inferred: false,
                            provider: 'cloud_a',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            mine_24h: { requests: 575, total_tokens: 4770000000, non_cached_tokens: 442900000, errors_429: 0, errors_429_tracked: false, est_weighted_units: 95400000 },
                            all_users_1h: { reqs_1h: 720, rpm: 12.0, throttle_pct: 1.25, capacity_429_pct: 1.25, errors_5xx_pct: 0 },
                            telemetry_status: 'live',
                            source_links: [{ label: 'Raw EP Link', url: 'https://example.invalid/ep' }]
                        },
                        {
                            endpoint: 'cloud_a:staging',
                            endpoint_inferred: false,
                            provider: 'cloud_a',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            mine_24h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            all_users_1h: null,
                            surface_totals: { reqs_1h: 1000, rpm: 16.7, capacity_429_pct: 1.0, errors_5xx_pct: 6.5 },
                            telemetry_status: 'live',
                            source_links: []
                        },
                        {
                            endpoint: 'cloud_a:prod+staging',
                            endpoint_inferred: false,
                            provider: 'cloud_a',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            mine_24h: { requests: 575, total_tokens: 4770000000, non_cached_tokens: 442900000, errors_429: 0, errors_429_tracked: false },
                            all_users_1h: null,
                            telemetry_status: 'live',
                            source_links: []
                        },
                        {
                            endpoint: 'google:vertex',
                            endpoint_inferred: true,
                            provider: 'google',
                            mine_1h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            mine_24h: { requests: 0, total_tokens: 0, non_cached_tokens: 0, errors_429: 0, errors_429_tracked: false },
                            all_users_1h: { reqs_1h: 1229, rpm: 20.5, throttle_pct: 0.0, errors_5xx_1h: 1229, errors_5xx_pct: 100.0 },
                            telemetry_status: 'live',
                            source_links: []
                        }
                    ];
                    cloned.selected = { model_id: 'pool-slot2-outage' };
                    window.IMP.state = () => cloned;
                    window.__IMP_MODELS_DATA.expandAndScrollModel('pool-slot2-outage');
                    const host = document.querySelector('.mobs-root').parentElement;
                    const paneArg = { id: host.closest('[data-pane-id]')?.getAttribute('data-pane-id') || 'models', kind: 'models', title: 'Models' };
                    window.TMUX_WIDGETS['models'](host, paneArg);
                })()""")
                await asyncio.sleep(0.15)

                snap = await ev("""(() => {
                    const rollupsDrawer = document.querySelector('.mobs-rollups');
                    const backendsDrawer = document.querySelector('.mobs-backends-details');
                    const viewTabs = Array.from(document.querySelectorAll('[data-mobs-view]')).map(e => e.getAttribute('data-mobs-view'));
                    const groupOpts = Array.from(document.querySelectorAll('[data-mobs-filter-bar="1"] .imp-filter-group option')).map(e => e.getAttribute('value'));
                    const kpiCnt = document.querySelectorAll('.mobs-root .imp-kpi-strip').length;
                    const rows = Array.from(document.querySelectorAll('.mobs-table tbody .mobs-model-row')).map(r => ({
                        key: r.getAttribute('data-rkey'),
                        selected: r.getAttribute('data-selected') === '1' || r.classList.contains('is-selected'),
                        quota: r.querySelector('.mobs-td-quota')?.textContent?.trim() || '',
                        usage: r.querySelector('.mobs-td-usage')?.textContent?.trim() || '',
                        cost: r.querySelector('.mobs-td-cost')?.textContent?.trim() || '',
                    }));
                    return {
                        hasOldRollups: Boolean(rollupsDrawer),
                        hasOldBackends: Boolean(backendsDrawer),
                        viewTabs,
                        groupOpts,
                        kpiCnt,
                        rows,
                        hdrTxt: document.querySelector('.mobs-hdr')?.textContent || '',
                    };
                })()""")

                assert not snap["hasOldRollups"], f"Old collapsed .mobs-rollups drawer must be removed: {snap}"
                assert not snap["hasOldBackends"], f"Old duplicate .mobs-backends-details drawer must be removed: {snap}"
                assert snap["viewTabs"] == ["models", "slots", "surfaces"], snap
                assert set(["flat", "slot", "bucket", "provider", "regime"]).issubset(set(snap["groupOpts"])), snap
                assert snap["kpiCnt"] == 0, snap

                # [P1-6] Zero All Pool injection on 0-traffic model
                row_low = next(r for r in snap["rows"] if r["key"] == "m:pool-slot1-shared-low")
                assert "All Pool" not in row_low["usage"] and "1.2M" not in row_low["usage"], row_low

                # [P0-2] & [P2-2] 5xx >= 1% prominently surfaced as Outage (not Live) + cap-429 label
                row_outage = next(r for r in snap["rows"] if r["key"] == "m:pool-slot2-outage")
                assert "Outage" in row_outage["quota"] and "100% 5xx" in row_outage["quota"] and "Live" not in row_outage["quota"], row_outage
                assert "5xx" in row_outage["usage"], row_outage
                assert row_outage["selected"] is True, f"Inspected model must be highlighted: {row_outage}"
                # [post-083766] Canonical paired Mine / Total formatting across all rows
                for r in snap["rows"]:
                    assert "Mine 0 reqs" not in r["usage"], f"Missing window in usage label: {r}"
                assert "— / 1.2K reqs" in row_outage["usage"], row_outage
                fmt_check = await ev("""(() => {
                    const D = window.__IMP_MODELS_DATA;
                    return {
                        m1h0: D.formatUsageLine({ scope: 'Mine', window: '1h', requests: 0 }),
                        m24h: D.formatUsageLine({ scope: 'Mine', window: '24h', requests: 716, totalTokens: 250700000 }),
                        all1h: D.formatUsageLine({ scope: 'All', window: '1h', requests: 7700000, rpm: 128600, cap429Pct: 1.0 }),
                    };
                })()""")
                assert fmt_check["m1h0"] == "Mine 1h 0 reqs (0/m)", fmt_check
                assert fmt_check["m24h"] == "Mine 24h 716 reqs · 250.7M tok", fmt_check
                assert fmt_check["all1h"] == "All 1h 7.7M reqs (128.6K/m) · 1% cap-429", fmt_check

                # [P1-1], [P1-2], [P2-2], & [P2-3] Multi-lane daily shows 11% left (never Unmetered), prod+staging lane deduped, % cap-429 label, no duplicate $3/$15, no NO_LIMIT clutter
                row_high = next(r for r in snap["rows"] if r["key"].startswith("m:pool-slot1-shared-high"))
                assert "0 / 720 reqs" in row_high["usage"] and "cap-429" in row_high["usage"], row_high
                assert "575 / — reqs · 4.8B / — tok" in row_high["usage"], row_high
                assert "11% left" in row_high["quota"] and "prod+staging" not in row_high["quota"], row_high
                assert not ("$3/$15" in row_high["cost"] and "$3/1M" in row_high["cost"]), row_high
                assert "NO_LIMIT" not in row_high["cost"], row_high

                assert "config.toml" in snap["hdrTxt"], snap

                # [P2-3] Cross-pane out-of-filter cue when inspected model is filtered out
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"in_config\"]')?.click()")
                await asyncio.sleep(0.1)
                cue = await ev("document.querySelector('[data-mobs-out-of-filter=\"1\"]')?.textContent || ''")
                assert "pool-slot2-outage" in cue and "outside" in cue.lower(), cue
                await ev("document.querySelector('[data-mobs-out-of-filter=\"1\"] button')?.click()")
                await asyncio.sleep(0.1)

                # [P1-5] Group: Slot shows additive slot summary row (Sigma variants == slot row + 5xx badge)
                await ev("""(() => {
                    const sel = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-group');
                    sel.value = 'slot';
                    sel.dispatchEvent(new Event('change', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.1)
                slot_grp = await ev("""(() => {
                    const hdrs = Array.from(document.querySelectorAll('.mobs-bucket')).map(b => b.textContent || '');
                    return { count: hdrs.length, hdrs };
                })()""")
                assert slot_grp["count"] >= 2 and any("575" in h for h in slot_grp["hdrs"]) and any("100% 5xx" in h for h in slot_grp["hdrs"]), slot_grp
                await ev("""(() => {
                    const sel = document.querySelector('[data-mobs-filter-bar="1"] .imp-filter-group');
                    sel.value = 'flat';
                    sel.dispatchEvent(new Event('change', { bubbles: true }));
                })()""")
                await asyncio.sleep(0.1)

                # [P2-1], [P1-4] Cmd-Slots view: scoped header == Sigma(slots), no raw provenance links, variant <details> persists across re-render, mobsView URL persists
                await ev("document.querySelector('[data-mobs-view=\"slots\"]')?.click()")
                await asyncio.sleep(0.1)
                url_slots = await ev("new URLSearchParams(window.location.search).get('mobsView')")
                assert url_slots == "slots", f"Expected mobsView=slots in URL, got: {url_slots}"
                slots_view = await ev("""(() => {
                    const root = document.querySelector('.mobs-root');
                    const hdr = document.querySelector('[data-mobs-slots-scope-hdr]')?.textContent || '';
                    const links = document.querySelectorAll('.mobs-slot-card a[href], .mobs-rollups-sources a[href]').length;
                    const txt = root?.textContent || '';
                    const det = document.querySelector('.mobs-slot-variants');
                    if (det) { det.open = true; det.dispatchEvent(new Event('toggle')); }
                    return { hdr, links, hasSlash: txt.includes('Mine 0/575'), hasUntracked: txt.includes('untracked'), has13k: hdr.includes('13.1K') };
                })()""")
                assert "575" in slots_view["hdr"] and not slots_view["has13k"], slots_view
                assert slots_view["links"] == 0, f"Must not render raw provenance link spam in Cmd-Slots view: {slots_view}"
                assert not slots_view["hasSlash"], slots_view
                # Re-render Cmd-Slots view and verify variant <details> stays open
                await ev("window.__IMP_MODELS_DATA && window.__IMP_MODELS_DATA.rerenderCurrent && window.__IMP_MODELS_DATA.rerenderCurrent()")
                await asyncio.sleep(0.1)
                det_open = await ev("Boolean(document.querySelector('.mobs-slot-variants')?.open)")
                assert det_open is True, "Cmd-Slots variant <details> must persist open state across re-render"

                # [P1-1], [P1-4], & [P2-1] Unified Surfaces view: 3-segment cloud_a:prod+staging:shared deduped, map surface_aggregate_totals resolves 1.2M, surface_totals-only row shows 6.50% / 7% 5xx
                await ev("document.querySelector('[data-mobs-view=\"surfaces\"]')?.click()")
                await asyncio.sleep(0.1)
                url_surf = await ev("new URLSearchParams(window.location.search).get('mobsView')")
                assert url_surf == "surfaces", url_surf
                surf_view = await ev("""(() => {
                    const txt = document.querySelector('.mobs-root')?.textContent || '';
                    const hasGhost = Boolean(document.querySelector('[data-surface-row="cloud_a:prod+staging"]'));
                    const dailyRow = document.querySelector('[data-surface-row="cloud_a:staging"]')?.textContent || '';
                    const links = document.querySelectorAll('.mobs-ep-table a[href]').length;
                    const cardsTxt = Array.from(document.querySelectorAll('[data-provider-card]')).map(c => c.textContent || '').join(' | ');
                    return { txt, hasGhost, dailyRow, links, cardsTxt, hasInferred: txt.includes('inferred'), hasSurfTotal: txt.includes('1.2M') };
                })()""")
                assert not surf_view["hasGhost"], f"Ghost cloud_a:prod+staging must be suppressed when cloud_a:prod & cloud_a:staging exist: {surf_view}"
                assert surf_view["links"] == 0 and surf_view["hasInferred"] and surf_view["hasSurfTotal"], surf_view
                assert "1.00% / 6.50%" in surf_view["dailyRow"] and "7% 5xx" in surf_view["dailyRow"], f"surface_totals-only row must render Cap 429 / 5xx & status badge: {surf_view}"
                assert "1 pool · 1 unique model" in surf_view["cardsTxt"] and "1 pools" not in surf_view["cardsTxt"], surf_view

                # [P1-3] Verify empty-Store Refresh action button triggers /api/models/refresh (NOT Models tab!)
                await ev("""(() => {
                    window.__origApi = window.IMP.api;
                    window.__origState = window.IMP.state;
                    window.__refreshCalls = [];
                    window.IMP.api = (path) => {
                        window.__refreshCalls.push(path);
                        return Promise.resolve({ ok: true, data: { ok: true } });
                    };
                    const emptySnap = JSON.parse(JSON.stringify(window.__origState()));
                    emptySnap.models = [];
                    emptySnap.quota_buckets = [];
                    window.IMP.state = () => emptySnap;
                    document.querySelector('[data-mobs-view="models"]')?.click();
                })()""")
                await asyncio.sleep(0.05)
                await ev("document.querySelector('.mobs-buckets button')?.click()")
                await asyncio.sleep(0.05)
                empty_refresh_calls = await ev("""(() => {
                    const out = window.__refreshCalls || [];
                    window.IMP.api = window.__origApi;
                    window.IMP.state = window.__origState;
                    window.__IMP_MODELS_DATA.rerenderCurrent();
                    return out;
                })()""")
                assert "/api/models/refresh" in empty_refresh_calls, f"Empty-Store Refresh must trigger /api/models/refresh, got: {empty_refresh_calls}"
                await ev("document.querySelector('[data-mobs-view=\"surfaces\"]')?.click()")
                await asyncio.sleep(0.1)

                # Responsive & Light/Dark checks with 0 overflow + visual screenshots
                for w, h, mob, tag in [(1440, 900, False, "1440"), (443, 511, True, "443"), (1920, 2092, False, "1920")]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mob})
                    for theme in ("light", "dark"):
                        await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                        await asyncio.sleep(0.1)
                        ov = await ev("""(() => {
                            const epWrap = document.querySelector('.mobs-ep-table-wrap');
                            const row = document.querySelector('[data-surface-row]');
                            const mine = row ? row.querySelector('td.mobs-cmp-mine')?.getBoundingClientRect() : null;
                            const all = row ? row.querySelector('td.mobs-cmp-all')?.getBoundingClientRect() : null;
                            return {
                                sw: document.documentElement.scrollWidth,
                                iw: window.innerWidth,
                                epSw: epWrap ? epWrap.scrollWidth : 0,
                                epCw: epWrap ? epWrap.clientWidth : 0,
                                mineRight: mine ? Math.round(mine.right) : 0,
                                allLeft: all ? Math.round(all.left) : 0,
                                allRight: all ? Math.round(all.right) : 0,
                            };
                        })()""")
                        assert ov["sw"] <= ov["iw"], f"Overflow at {tag} {theme}: {ov}"
                        assert ov["epSw"] <= ov["epCw"] + 1, f"Surfaces table wrap horizontal scroll at {tag} {theme}: {ov}"
                        if tag == "443":
                            assert ov["mineRight"] > 0 and ov["mineRight"] <= ov["allLeft"] + 1 and ov["allRight"] <= ov["iw"], f"Surfaces 443x511 must show 2-column Mine vs Total without clipping ({theme}): {ov}"
                        if tag in ("1440", "443"):
                            await snap_png(f"wave5b_surfaces_{tag}_{theme}.png")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await ev("document.querySelector('[data-mobs-view=\"models\"]')?.click()")
                await asyncio.sleep(0.1)
                url_models = await ev("new URLSearchParams(window.location.search).get('mobsView')")
                assert url_models is None, f"mobsView must be cleared when returning to Models tab, got: {url_models}"
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.1)
                await snap_png("wave5b_models_1440_light.png")
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.1)
                await snap_png("wave5b_models_1440_dark.png")
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_agents_nav_and_no_redundant_agents_btn_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_agents_nav_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let now_ms = store.now_ms();
            let caller = Caller::new("agents-nav-test");
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "cloud_a:prod:shared".into(),
                    provider: "cloud_a".into(),
                    surface: "cloud_a:prod".into(),
                    rollup_group: None,
                    bucket_id: "shared".into(),
                    display_name: "Cloud A Prod".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(100.0),
                    capacity_unit: Some("units".into()),
                    window: Some("20h".into()),
                    no_limit: true,
                    remaining_fraction: None,
                    remaining_units_est: None,
                    reset_time_ms: None,
                    burn_pct_per_hr: None,
                    delta_pct: None,
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
            let m = model_from_json(&json!({
                "id": "model-pro-v2",
                "provider": "cloud_a",
                "display_name": "model-pro-v2",
                "surface": "cloud_a:prod",
                "bucket_key": "cloud_a:prod:shared",
                "bucket_id": "shared",
                "status": "live",
                "available": true,
                "in_config": true
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "cloud_a", &[m], now_ms).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(120):
                    ready = await ev("Boolean(window.IMP && window.TMUX_APPLY_SNAPSHOT && window.TMUX_WIDGETS && window.TMUX_WIDGETS['models'] && window.IMP_BAR && window.IMP_WINDOWS_CACHE && window.IMP_WINDOWS_CACHE.length && document.querySelector('[data-widget-kind=\"window-bar\"] .w-win-tab.active') && document.querySelector('[data-pane-id]'))")
                    if ready:
                        break
                    await asyncio.sleep(0.05)
                assert ready, "UI failed to boot"

                async def activate_preset(pid):
                    ok = await call("Runtime.evaluate", {
                        "expression": f"window.IMP.api('/api/windows/activate', {{ body: {{ id: '{pid}' }}, skipStateRefresh: true }}).then((r) => {{ if (r.ok && window.TMUX_APPLY_SNAPSHOT) {{ window.TMUX_APPLY_SNAPSHOT(r.data, true); return true; }} return false; }})",
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    assert ok.get("result", {}).get("value") is True, f"activate_preset({pid}) failed: {ok}"
                    for _ in range(60):
                        if await ev("Boolean(document.querySelector('.mobs-root') || document.querySelector('[data-widget-kind=\"agent-manager\"]') || document.querySelector('.w-win-tabs'))"):
                            break
                        await asyncio.sleep(0.05)

                # 1. Standalone preset:models at mobile 443x511 + desktop 1440x900:
                #    - Redundant Agents button above Filter bar must be absent.
                #    - Legacy .imp-kpi-strip must be removed (0).
                #    - Healthy Switch Advisor must occupy 0px (hidden, zero `0 alerts` strip).
                #    - Usage & Quota button navigates cleanly without error toasts.
                for vw, vh, mob, tag in [(443, 511, True, "mobile-443"), (1440, 900, False, "desktop-1440")]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": mob})
                    await activate_preset("preset:models")
                    ready_models = False
                    for idx in range(240):
                        if await ev("Boolean(document.querySelector('.mobs-advisor') && document.querySelector('[data-mobs-filter-bar=\"1\"] .imp-filter-input'))"):
                            ready_models = True
                            break
                        if idx in (20, 60):
                            await activate_preset("preset:models")
                        await asyncio.sleep(0.05)
                    assert ready_models, f"{tag}: Models view did not mount"

                    adv_check = await ev("""(() => {
                        const adv = document.querySelector('.mobs-advisor');
                        const advRect = adv ? adv.getBoundingClientRect() : null;
                        const kpiCnt = document.querySelectorAll('.mobs-root .imp-kpi-strip').length;
                        const advBtns = Array.from(document.querySelectorAll('.mobs-advisor button')).map(b => (b.textContent || '').trim());
                        const hdr = document.querySelector('.mobs-hdr');
                        const tbl = document.querySelector('.mobs-table');
                        const preTableH = (hdr && tbl) ? Math.round(tbl.getBoundingClientRect().top - hdr.getBoundingClientRect().top) : 9999;
                        return {
                            hasAdv: Boolean(adv),
                            advHidden: Boolean(adv?.hasAttribute('hidden')),
                            advH: advRect ? Math.round(advRect.height) : -1,
                            kpiCnt,
                            advBtns,
                            hasUsageBtn: Boolean(document.querySelector('[data-mobs-open-usage="1"]')),
                            preTableH,
                        };
                    })()""")
                    assert adv_check["hasAdv"] and adv_check["advHidden"] is True and adv_check["advH"] == 0, f"{tag}: healthy advisor must occupy 0px: {adv_check}"
                    assert adv_check["kpiCnt"] == 0, f"{tag}: legacy KPI strip must be removed: {adv_check}"
                    assert not any("Agents" in t for t in adv_check["advBtns"]), f"{tag}: redundant Agents button above model table must be removed: {adv_check}"
                    assert adv_check["hasUsageBtn"], f"{tag}: missing Usage & Quota button: {adv_check}"
                    if vw == 1440:
                        assert adv_check["preTableH"] <= 130, f"1440x900 2-bar chrome must stay <= 130px: {adv_check}"

                    await ev("document.querySelector('[data-mobs-open-usage=\"1\"]')?.click()")
                    usage_ok = False
                    for _ in range(60):
                        u_state = await ev("""(() => {
                            const toastTxt = document.querySelector('#floatingLayer [data-widget-kind="toast"]')?.textContent || '';
                            const hasUsageQuota = Boolean(document.querySelector('[data-widget="usage-quota"]'));
                            return { toastTxt, hasUsageQuota };
                        })()""")
                        assert "window not found" not in u_state["toastTxt"].lower(), f"{tag}: error toast on Usage & Quota nav: {u_state}"
                        if u_state["hasUsageQuota"]:
                            usage_ok = True
                            break
                        await asyncio.sleep(0.05)
                    assert usage_ok, f"{tag}: Usage & Quota button did not open Usage & Quota: {u_state}"

                # 2. Multi-window preset:default: topbar Windows tabs + Models -> Usage & Quota opens cleanly.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await activate_preset("preset:default")
                await ev("""(() => {
                    const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').trim() === 'Models');
                    tab?.click();
                })()""")
                for _ in range(60):
                    if await ev("Boolean(document.querySelector('[data-mobs-filter-bar=\"1\"]'))"):
                        break
                    await asyncio.sleep(0.05)
                await ev("document.querySelector('[data-mobs-open-usage=\"1\"]')?.click()")
                live_ok = False
                for _ in range(60):
                    st = await ev("""(() => {
                        const toastTxt = document.querySelector('#floatingLayer [data-widget-kind="toast"]')?.textContent || '';
                        const hasUsageQuota = Boolean(document.querySelector('[data-widget="usage-quota"]'));
                        return { toastTxt, hasUsageQuota };
                    })()""")
                    assert "window not found" not in st["toastTxt"].lower(), f"preset:default error toast: {st}"
                    if st["hasUsageQuota"]:
                        live_ok = True
                        break
                    await asyncio.sleep(0.05)
                assert live_ok, f"preset:default Models -> Usage & Quota did not open Usage & Quota: {st}"
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_usage_comparison_table_and_24h_totals_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_usage_cmp_table_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let now_ms = 1_770_000_000_000i64;
            let caller = Caller::new("cmp-table-test");
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "alpha:prod:internal".into(),
                    provider: "alpha".into(),
                    surface: "alpha:prod".into(),
                    bucket_id: "internal".into(),
                    display_name: "Alpha Internal Pool".into(),
                    no_limit: true,
                    updated_ms: now_ms,
                    ..Default::default()
                },
            )
            .unwrap();
            let m = model_from_json(&json!({
                "id": "slot-alpha-1-high",
                "display_name": "Slot 1 Alpha High",
                "provider": "alpha",
                "surface": "alpha:prod",
                "bucket_id": "internal",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": {
                    "surface": "alpha:prod",
                    "bucket_key": "alpha:prod:internal",
                    "slot_family": "slot-alpha-1",
                    "slot_label": "Slot 1 · High",
                    "slot_tier": "Ultra",
                    "serving_path": "/serving/slot-alpha-1",
                    "aggregate_reqs_1h": 13_100.0,
                    "aggregate_rpm": 218.3,
                    "aggregate_throttled_1h": 0.0,
                    "aggregate_throttle_pct": 0.0,
                    "aggregate_errors_5xx_1h": 0.0,
                    "aggregate_errors_5xx_pct": 0.0,
                    "aggregate_reqs_24h": 263_200.0,
                    "aggregate_tokens_24h": 148_500_000_000.0,
                    "aggregate_non_cached_tokens_24h": 18_500_000_000.0,
                    "aggregate_samples": [{
                        "surface": "alpha:prod",
                        "reqs_1h": 13_100.0,
                        "rpm": 218.3,
                        "throttled_1h": 0.0,
                        "errors_1h": 0.0,
                        "throttle_pct": 0.0,
                        "error_pct": 0.0,
                        "reqs_24h": 263_200.0,
                        "tokens_24h": 148_500_000_000.0,
                        "non_cached_tokens_24h": 18_500_000_000.0
                    }],
                    "my_usage": {
                        "w1h": { "requests": 11, "rpm": 0.18, "errors_429": 0, "tokens_in": 12000, "tokens_cached": 8000, "tokens_out": 500, "non_cached_tokens": 4500, "total_tokens": 12500 },
                        "w24h": { "requests": 3495, "errors_429": 0, "tokens_in": 900000, "tokens_cached": 600000, "tokens_out": 50000, "non_cached_tokens": 350000, "total_tokens": 950000 },
                        "wall": { "requests": 3495, "errors_429": 0, "tokens_in": 900000, "tokens_cached": 600000, "tokens_out": 50000, "non_cached_tokens": 350000, "total_tokens": 950000 }
                    }
                }
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "alpha", &[m], now_ms).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    if await ev("window.location.protocol === 'http:' && document.readyState === 'complete' && Boolean(document.querySelector('header .w-win-tab'))"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    await ev("""(() => {
                        const tabs = Array.from(document.querySelectorAll('header .w-win-tab'));
                        const m = tabs.find(t => (t.textContent || '').includes('Models'));
                        if (m && !m.classList.contains('active')) m.click();
                    })()""")
                    if await ev("Boolean(document.querySelector('.mobs-root'))"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    await ev("document.querySelector('[data-mobs-view=\"all\"]')?.click()")
                    if await ev("Boolean(document.querySelector('.mobs-model-row'))"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    if await ev("Boolean(document.querySelector('[data-mobs-usage-compare=\"slot-alpha-1-high\"] .mobs-cmp-tbl'))"):
                        break
                    await ev("document.querySelector('.mobs-model-row')?.click()")
                    await asyncio.sleep(0.15)

                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.1)
                    for (vw, vh) in ((1440, 900), (443, 511)):
                        await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": vw < 600})
                        await asyncio.sleep(0.15)
                        snap = await ev("""(() => {
                            const cmp = document.querySelector('[data-mobs-usage-compare="slot-alpha-1-high"]') || document.querySelector('[data-mobs-usage-compare]');
                            if (!cmp) return {
                                missing: true,
                                winTabs: Array.from(document.querySelectorAll('.w-win-tab')).map(t => ({ t: t.textContent, cls: t.className })),
                                views: Array.from(document.querySelectorAll('[data-mobs-view]')).map(b => ({ v: b.dataset.mobsView, cls: b.className })),
                                rows: document.querySelectorAll('.mobs-model-row').length,
                                expanded: document.querySelectorAll('.mobs-model-detail-row').length,
                                htmlLen: (document.querySelector('.mobs-root')?.innerHTML || '').length
                            };
                            const tbl = cmp.querySelector('.mobs-cmp-tbl');
                            const thead = tbl?.querySelector('thead');
                            const ths = Array.from(thead?.querySelectorAll('th') || []).map(th => ({ text: th.textContent, w: th.getBoundingClientRect().width }));
                            const tblCs = tbl ? getComputedStyle(tbl) : null;
                            const thCs = thead ? getComputedStyle(thead) : null;
                            const reqs24All = cmp.querySelector('[data-compare-row="reqs_24h"] .mobs-cmp-all')?.textContent || '';
                            const reqsAllAll = cmp.querySelector('[data-compare-row="reqs_all"] .mobs-cmp-all')?.textContent || '';
                            const tok24All = cmp.querySelector('[data-compare-row="tok_24h"] .mobs-cmp-all')?.textContent || '';
                            const tblRect = tbl?.getBoundingClientRect();
                            const docOverflow = document.documentElement.scrollWidth > document.documentElement.clientWidth;
                            return {
                                tblDisplay: tblCs?.display,
                                theadDisplay: thCs?.display,
                                ths,
                                tblWidth: tblRect?.width || 0,
                                reqs24All,
                                reqsAllAll,
                                tok24All,
                                docOverflow,
                            };
                        })()""")
                        assert snap and not snap.get("missing"), f"{theme} {vw}x{vh} missing usage compare table: {snap}"
                        assert snap["tblDisplay"] == "table", f"{theme} {vw}x{vh} must render as display:table, got {snap}"
                        assert snap["theadDisplay"] == "table-header-group", f"{theme} {vw}x{vh} thead hidden by outer .mobs-table rule: {snap}"
                        assert [t["text"] for t in snap["ths"]] == ["Metric", "Mine", "All Users"], f"Missing table header cells: {snap}"
                        assert snap["tblWidth"] >= 260, f"Table shrank into chip width: {snap}"
                        assert "1h only" not in snap["reqs24All"] and "263.2K" in snap["reqs24All"], f"Reqs(24h) not populated: {snap}"
                        assert "1h only" not in snap["reqsAllAll"] and snap["reqsAllAll"].strip() == "—", f"Reqs(All) bad label: {snap}"
                        assert "N/A" not in snap["tok24All"] and "148.5B" in snap["tok24All"] and "18.5B uncached" in snap["tok24All"], f"Tokens(24h) not populated: {snap}"
                        assert snap["docOverflow"] is False, f"Horizontal overflow on {theme} {vw}x{vh}: {snap}"
                        if theme == "light" and vw == 443 and os.environ.get("IMP_CMP_SHOT"):
                            await ev("document.querySelector('[data-mobs-usage-compare=\"slot-alpha-1-high\"]')?.scrollIntoView({block: 'center'})")
                            await asyncio.sleep(0.1)
                            shot = await call("Page.captureScreenshot", {"format": "png"})
                            import base64
                            with open(os.environ["IMP_CMP_SHOT"], "wb") as f:
                                f.write(base64.b64decode(shot["data"]))
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_star_hit_target_and_starred_pill_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_star_pill_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("star-pill-test");
            let now_ms = 1_770_000_000_000i64;
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "provider-a:shared".into(),
                    provider: "provider-a".into(),
                    surface: "provider-a".into(),
                    bucket_id: "shared".into(),
                    display_name: "Provider-A Shared".into(),
                    remaining_fraction: Some(0.82),
                    updated_ms: now_ms,
                    ..Default::default()
                },
            )
            .unwrap();
            let models = [
                model_from_json(&json!({
                    "id": "gemini-2.5-flash",
                    "display_name": "Gemini 2.5 Flash",
                    "provider": "provider-a",
                    "surface": "provider-a",
                    "bucket_id": "shared",
                    "status": "live",
                    "available": true,
                    "quota_pct": 0.82,
                    "meta": { "surface": "provider-a", "bucket_key": "provider-a:shared" }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "pool-slot1-shared-high",
                    "display_name": "Pool Slot 1 Shared High",
                    "provider": "provider-a",
                    "surface": "provider-a",
                    "bucket_id": "shared",
                    "status": "live",
                    "available": true,
                    "quota_pct": 0.80,
                    "meta": { "surface": "provider-a", "bucket_key": "provider-a:shared" }
                }))
                .unwrap(),
                model_from_json(&json!({
                    "id": "provider-b-unlimited",
                    "display_name": "Provider B Unlimited",
                    "provider": "provider-b",
                    "surface": "provider-b",
                    "status": "live",
                    "available": true,
                    "no_limit": true,
                    "meta": { "surface": "provider-b" }
                }))
                .unwrap(),
            ];
            upsert_models_for_provider(store, &caller, "provider-a", &models[..2], now_ms).unwrap();
            upsert_models_for_provider(store, &caller, "provider-b", &models[2..], now_ms).unwrap();
        },
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let body = r#"
                for _ in range(60):
                    if await ev("window.location.protocol === 'http:' && document.readyState === 'complete' && Boolean(document.querySelector('header .w-win-tab'))"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    await ev("""(() => {
                        const tabs = Array.from(document.querySelectorAll('header .w-win-tab'));
                        const m = tabs.find(t => (t.textContent || '').includes('Models'));
                        if (m && !m.classList.contains('active')) m.click();
                    })()""")
                    if await ev("Boolean(document.querySelector('.mobs-root'))"):
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    await ev("document.querySelector('[data-mobs-view=\"all\"]')?.click()")
                    if await ev("document.querySelectorAll('.mobs-model-row').length >= 3"):
                        break
                    await asyncio.sleep(0.1)

                # 1. Mobile 443x511: >= 44x44 star hit target, zero bleed to nameBtn/row, Starred chip visible & live count updates.
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 1})
                await asyncio.sleep(0.15)

                geom = await ev("""(() => {
                    const row = document.querySelector('[data-rkey="m:pool-slot1-shared-high"]');
                    row?.scrollIntoView({ block: 'center' });
                    const tdStar = row?.querySelector('.mobs-td-star');
                    const starBtn = row?.querySelector('[data-mobs-star="pool-slot1-shared-high"]');
                    const nameBtn = row?.querySelector('[data-mobs-open-detail="pool-slot1-shared-high"]');
                    const chips = Array.from(document.querySelectorAll('[data-mobs-filter-bar="1"] [data-filter-chip]')).map(p => p.getAttribute('data-filter-chip'));
                    const starredChip = document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]');
                    const sr = starBtn?.getBoundingClientRect();
                    const tr = tdStar?.getBoundingClientRect();
                    const nr = nameBtn?.getBoundingClientRect();
                    const pr = starredChip?.getBoundingClientRect();
                    return {
                        chips,
                        starW: sr ? Math.round(sr.width) : 0,
                        starH: sr ? Math.round(sr.height) : 0,
                        starRight: sr ? sr.right : 0,
                        tdRight: tr ? tr.right : 0,
                        tdCenterY: tr ? (tr.top + tr.height / 2) : 0,
                        nameLeft: nr ? nr.left : 0,
                        chipRight: pr ? pr.right : 9999,
                        chipText: starredChip?.textContent?.trim() || '',
                        selectedKeys: Array.from(document.querySelectorAll('.mobs-model-row.is-selected')).map(r => r.getAttribute('data-rkey')),
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                    };
                })()""")
                assert geom["chips"][:2] == ["starred", "in_use"], f"Starred chip must appear first: {geom}"
                assert geom["starW"] >= 44 and geom["starH"] >= 44, f"Mobile star button must be >=44x44: {geom}"
                assert geom["starRight"] < geom["nameLeft"], f"Star button overlaps/touches model name button: {geom}"
                assert geom["chipRight"] <= geom["iw"], f"Starred chip must fit visibly at 443x511 without horizontal scroll: {geom}"
                assert geom["chipText"] == "Starred" and geom["sw"] <= geom["iw"], geom
                assert "m:pool-slot1-shared-high" not in geom["selectedKeys"], geom

                # Dispatch a real CDP pointer tap right near the right edge of tdStar (inside the 44px cell, adjacent to nameBtn).
                tap_x = max(1.0, float(geom["tdRight"]) - 2.0)
                tap_y = float(geom["tdCenterY"])
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": tap_x, "y": tap_y, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": tap_x, "y": tap_y, "button": "left", "clickCount": 1})
                await asyncio.sleep(0.15)

                after_tap = await ev("""(() => ({
                    ids: Array.from(document.querySelectorAll('.mobs-model-row')).map(r => r.getAttribute('data-rkey')),
                    pressed: document.querySelector('[data-mobs-star="pool-slot1-shared-high"]')?.getAttribute('aria-pressed'),
                    selectedKeys: Array.from(document.querySelectorAll('.mobs-model-row.is-selected')).map(r => r.getAttribute('data-rkey')),
                    expandedCount: document.querySelectorAll('.mobs-model-row.is-expanded').length,
                    hasModal: Boolean(document.querySelector('[data-mdet-root], [data-widget="model-detail"]')),
                    selectionText: (window.getSelection()?.toString() || '').trim(),
                    chipText: document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]')?.textContent?.trim() || '',
                }))()""")
                assert after_tap["ids"][0] == "m:pool-slot1-shared-high" and after_tap["pressed"] == "true", after_tap
                assert after_tap["selectedKeys"] == geom["selectedKeys"] and "m:pool-slot1-shared-high" not in after_tap["selectedKeys"], f"Starring must not change selected/highlighted row: before={geom['selectedKeys']} after={after_tap}"
                assert after_tap["expandedCount"] == 0 and after_tap["hasModal"] is False, f"Starring must not expand rows or open detail: {after_tap}"
                assert after_tap["selectionText"] == "", f"Starring must not highlight text: {after_tap}"
                assert after_tap["chipText"] == "Starred (1)", after_tap

                # Star a second model and verify chip label updates to Starred (2).
                await ev("document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]')?.click()")
                await asyncio.sleep(0.1)
                assert await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"starred\"]')?.textContent?.trim() || ''") == "Starred (2)"

                # Click Starred filter chip -> filters to 2 starred models, updates URL (?mobsChips=starred), persists across reload.
                await ev("document.querySelector('[data-mobs-open-detail=\"provider-b-unlimited\"]')?.click()")
                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"starred\"]')?.click()")
                await asyncio.sleep(0.15)
                flt_443 = await ev("""(() => {
                    const selRow = document.querySelector('.mobs-model-row.is-selected');
                    const selStar = selRow?.querySelector('.mobs-td-star');
                    return {
                        active: document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]')?.classList.contains('active'),
                        rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey')),
                        search: window.location.search,
                        selRowShadow: selRow ? getComputedStyle(selRow).boxShadow : 'none',
                        selStarShadow: selStar ? getComputedStyle(selStar).boxShadow : 'missing',
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                    };
                })()""")
                assert flt_443["active"] is True and len(flt_443["rows"]) == 2 and "mobsChips=starred" in flt_443["search"], flt_443
                assert flt_443["selRowShadow"] != "none" and flt_443["selStarShadow"] == "none", f"Selected mobile row must render single left bar on row, not on tdStar: {flt_443}"
                assert set(flt_443["rows"]) == {"m:pool-slot1-shared-high", "m:provider-b-unlimited"} and flt_443["sw"] <= flt_443["iw"], flt_443

                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.1)
                    await snap_png(f"star_443x511_{theme}.png")

                # Reload with ?mobsChips=starred -> filter and stars persist.
                await ev("window.__mobsPreReload = true;")
                await call("Page.reload")
                for _ in range(60):
                    ok = await ev("(() => { if (window.__mobsPreReload) return false; const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-model-row:not(.hidden)').length === 2); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Starred filter URL state did not persist across reload"

                # 2. Desktop 1440x900 Light/Dark: unstar one while Starred filter active -> count drops to 1 and row exits; Reset restores All while preserving remaining star.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.15)
                await ev("document.querySelector('[data-mobs-star=\"provider-b-unlimited\"]')?.click()")
                await asyncio.sleep(0.15)
                desk_one = await ev("""(() => {
                    const chips = Array.from(document.querySelectorAll('[data-mobs-filter-bar="1"] [data-filter-chip]'));
                    const chipTops = chips.map(p => p.getBoundingClientRect().top);
                    return {
                        rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).map(r => r.getAttribute('data-rkey')),
                        chipText: document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]')?.textContent?.trim() || '',
                        chipSpread: chipTops.length ? (Math.max(...chipTops) - Math.min(...chipTops)) : 999,
                        sw: document.documentElement.scrollWidth,
                        iw: window.innerWidth,
                    };
                })()""")
                assert desk_one["rows"] == ["m:pool-slot1-shared-high"] and desk_one["chipText"] == "Starred (1)" and desk_one["sw"] <= desk_one["iw"], desk_one
                assert desk_one["chipSpread"] <= 2, f"Desktop 1440x900 filter chips must stay on a single horizontal row: {desk_one}"

                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.1)
                    await snap_png(f"star_1440x900_{theme}.png")

                await ev("document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-reset=\"1\"]')?.click()")
                await asyncio.sleep(0.1)
                after_reset = await ev("""(() => ({
                    active: document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]')?.classList.contains('active'),
                    rows: Array.from(document.querySelectorAll('.mobs-model-row:not(.hidden)')).length,
                    chipText: document.querySelector('[data-mobs-filter-bar="1"] [data-filter-chip="starred"]')?.textContent?.trim() || '',
                    search: window.location.search,
                }))()""")
                assert after_reset["active"] is False and after_reset["rows"] == 3 and after_reset["chipText"] == "Starred (1)" and "mobsChips=" not in after_reset["search"], after_reset

                # Unstar last model via direct td.mobs-td-star click -> chip resets to "Starred".
                await ev("document.querySelector('[data-rkey=\"m:pool-slot1-shared-high\"] .mobs-td-star')?.click()")
                await asyncio.sleep(0.1)
                final_pill = await ev("({ text: document.querySelector('[data-mobs-filter-bar=\"1\"] [data-filter-chip=\"starred\"]')?.textContent?.trim() || '' })")
                assert final_pill["text"] == "Starred", final_pill
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}

#[tokio::test]
async fn models_widget_truthful_quota_and_headless_cli_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "models_widget_truthful_quota_cdp.db",
        |store, _db| {
            ensure_model_tables(store).unwrap();
            let caller = Caller::new("models-truthful-cdp");
            let now_ms = store.now_ms();
            upsert_quota_bucket(
                store,
                &caller,
                QuotaBucket {
                    bucket_key: "provider-a:prod+staging:shared-pool".into(),
                    provider: "provider-a".into(),
                    surface: "provider-a:prod+staging".into(),
                    rollup_group: Some("prod+staging".into()),
                    bucket_id: "shared-pool".into(),
                    display_name: "Provider A Shared Pool".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(20000.0),
                    capacity_unit: Some("REQ".into()),
                    window: Some("20h".into()),
                    no_limit: false,
                    remaining_fraction: Some(0.41),
                    remaining_units_est: Some(8200.0),
                    reset_time_ms: Some(now_ms + 3_600_000),
                    burn_pct_per_hr: Some(16.0),
                    delta_pct: Some(-1.0),
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
            let m_canon = model_from_json(&json!({
                "id": "model-alpha",
                "display_name": "model-alpha",
                "provider": "provider-a",
                "surface": "provider-a:prod+staging",
                "bucket_id": "shared-pool",
                "status": "live",
                "available": true,
                "no_limit": false,
                "quota_pct": 41.0,
                "meta": { "bucket_key": "provider-a:prod+staging:shared-pool", "in_config": true }
            }))
            .unwrap();
            let m_ghost = model_from_json(&json!({
                "id": "prod/model-alpha",
                "display_name": "model-alpha",
                "provider": "provider-a",
                "surface": "provider-a",
                "bucket_id": "model-alpha",
                "status": "live",
                "available": true,
                "no_limit": false,
                "meta": { "bucket_key": "provider-a:provider-a:model-alpha", "aliases": ["provider-a:model-alpha"], "in_config": false }
            }))
            .unwrap();
            let m_other_prov_env = model_from_json(&json!({
                "id": "prod/model-beta",
                "display_name": "prod/model-beta",
                "provider": "provider-v",
                "surface": "provider-v",
                "status": "live",
                "available": true,
                "no_limit": false,
                "meta": { "in_config": false }
            }))
            .unwrap();
            let m_cli = model_from_json(&json!({
                "id": "cli:model-alpha",
                "display_name": "cli:model-alpha",
                "provider": "provider-cli",
                "surface": "provider_cli",
                "status": "live",
                "available": true,
                "no_limit": false,
                "max_tokens": 1000000,
                "meta": {
                    "in_config": false,
                    "interactive": false,
                    "runtime_mode": "Headless CLI (non-interactive stream-json; interactive prompts & native tool loop unsupported)"
                }
            }))
            .unwrap();
            let m_unmetered = model_from_json(&json!({
                "id": "provider-b-unlimited",
                "display_name": "provider-b-unlimited",
                "provider": "provider-b",
                "surface": "provider-b",
                "status": "live",
                "available": true,
                "no_limit": true,
                "meta": { "in_config": true }
            }))
            .unwrap();
            upsert_models_for_provider(store, &caller, "provider-a", &[m_canon, m_ghost], now_ms).unwrap();
            for (prov, m) in [
                ("provider-v", m_other_prov_env),
                ("provider-cli", m_cli),
                ("provider-b", m_unmetered),
            ] {
                upsert_models_for_provider(store, &caller, prov, &[m], now_ms).unwrap();
            }
        },
        |c| c,
    )
    .await;

    let body = r#"
                for _ in range(60):
                    ok = await ev("(() => { const tabs = Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab')); const m = tabs.find(t => (t.textContent || '').includes('Models')); if (m && !m.classList.contains('active')) m.click(); return Boolean(document.querySelector('.mobs-root') && document.querySelectorAll('.mobs-table tbody .mobs-model-row').length === 4); })()")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Models table did not render 4 rows (ghost prod/model-alpha should be deduplicated)"

                rows = await ev("""(() => {
                    const out = {};
                    for (const tr of document.querySelectorAll('.mobs-table tbody .mobs-model-row')) {
                        const k = tr.getAttribute('data-rkey');
                        out[k] = {
                            quota: tr.querySelector('.mobs-td-quota')?.textContent || '',
                            cost: tr.querySelector('.mobs-td-cost')?.textContent || '',
                        };
                    }
                    return out;
                })()""")
                assert "m:prod/model-alpha" not in rows, rows
                assert "41% left" in rows["m:model-alpha"]["cost"], rows["m:model-alpha"]
                assert "Quota unknown" in rows["m:prod/model-beta"]["cost"] and "Unmetered" not in rows["m:prod/model-beta"]["cost"] and "No hard cap" not in rows["m:prod/model-beta"]["cost"], rows["m:prod/model-beta"]
                assert "Live · Headless CLI" in rows["m:cli:model-alpha"]["quota"], rows["m:cli:model-alpha"]
                assert "1M ctx" in rows["m:cli:model-alpha"]["cost"] and "No quota cap" not in rows["m:cli:model-alpha"]["cost"] and "Unmetered" not in rows["m:cli:model-alpha"]["cost"], rows["m:cli:model-alpha"]
                assert "Unmetered" in rows["m:provider-b-unlimited"]["cost"] and "No hard cap" in rows["m:provider-b-unlimited"]["cost"], rows["m:provider-b-unlimited"]

                await ev("document.querySelector('[data-mobs-expand=\"cli:model-alpha\"]')?.click()")
                await asyncio.sleep(0.1)
                c_det = await ev("document.querySelector('[data-rkey=\"md:cli:model-alpha\"]')?.textContent || ''")
                assert "Runtime Mode" in c_det and "Headless CLI" in c_det and "Quota Unknown" in c_det, c_det
"#;
    let url = format!("http://{}/", u.addr);
    run_models_cdp_body(&url, body).await;
    u.end().await;
}
