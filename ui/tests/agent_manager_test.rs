//! Standalone Chrome CDP E2E tests for `W['agent-manager']` and `ModelPickerPopover`.

mod common;

use common::*;
use impromptu_models::{
    ensure_model_tables, model_from_json, upsert_models_for_provider, upsert_quota_bucket,
    ModelMeta, QuotaBucket,
};
use impromptu_store::{Caller, NodePutReq, Store};
use impromptu_swarm::{agent_list, ActorBody};
use impromptu_tape::{traces_db_path_for_store, TraceDb};

fn seed_observatory_agents_and_models(store: &Store, store_path: &std::path::Path) {
    ensure_model_tables(store).unwrap();
    let caller = Caller::new("test-seed");
    let now_ms = store.now_ms();

    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:bucket-low".into(),
            provider: "provider-a".into(),
            surface: "prod".into(),
            rollup_group: None,
            bucket_id: "bucket-low".into(),
            display_name: "Low Headroom Bucket".into(),
            sharing_scope: "shared".into(),
            capacity: Some(5_000.0),
            capacity_unit: Some("requests".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.04),
            remaining_units_est: Some(200.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(12.0),
            delta_pct: Some(-2.0),
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:bucket-healthy".into(),
            provider: "provider-a".into(),
            surface: "canary".into(),
            rollup_group: None,
            bucket_id: "bucket-healthy".into(),
            display_name: "Healthy Bucket".into(),
            sharing_scope: "isolated".into(),
            capacity: Some(20_000.0),
            capacity_unit: Some("requests".into()),
            window: Some("20h".into()),
            no_limit: false,
            remaining_fraction: Some(0.94),
            remaining_units_est: Some(18_800.0),
            reset_time_ms: Some(now_ms + 7_200_000),
            burn_pct_per_hr: Some(0.5),
            delta_pct: Some(0.0),
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:bucket-unlimited".into(),
            provider: "provider-b".into(),
            surface: "unlimited".into(),
            rollup_group: None,
            bucket_id: "bucket-unlimited".into(),
            display_name: "Unlimited Bucket".into(),
            sharing_scope: "internal".into(),
            capacity: None,
            capacity_unit: None,
            window: None,
            no_limit: true,
            remaining_fraction: Some(1.0),
            remaining_units_est: None,
            reset_time_ms: None,
            burn_pct_per_hr: Some(0.0),
            delta_pct: Some(0.0),
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    let mut meta_low = json!({});
    ModelMeta {
        bucket_key: Some("primary:bucket-low".into()),
        aliases: vec!["pro-alias".into()],
        cost_summary: Some("4.0 in / 20.0 out".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta_low);

    let mut meta_healthy = json!({});
    ModelMeta {
        bucket_key: Some("primary:bucket-healthy".into()),
        aliases: vec!["flash-alias".into()],
        cost_summary: Some("1 req/turn".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta_healthy);

    let mut meta_unlim = json!({
        "is_best_choice": true,
    });
    ModelMeta {
        bucket_key: Some("primary:bucket-unlimited".into()),
        aliases: vec!["lite-alias".into()],
        cost_summary: Some("NO_LIMIT".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta_unlim);

    let m_low = model_from_json(&json!({
        "id": "alpha-pro",
        "provider": "provider-a",
        "surface": "prod",
        "bucket_id": "bucket-low",
        "status": "live",
        "available": true,
        "max_tokens": 200000,
        "max_output_tokens": 16000,
        "meta": meta_low,
    }))
    .unwrap();
    let m_healthy = model_from_json(&json!({
        "id": "alpha-flash",
        "provider": "provider-a",
        "surface": "canary",
        "bucket_id": "bucket-healthy",
        "status": "live",
        "available": true,
        "max_tokens": 1000000,
        "max_output_tokens": 64000,
        "meta": meta_healthy,
    }))
    .unwrap();
    let m_unlim = model_from_json(&json!({
        "id": "unlimited-lite",
        "provider": "provider-b",
        "surface": "unlimited",
        "bucket_id": "bucket-unlimited",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": meta_unlim,
    }))
    .unwrap();

    upsert_models_for_provider(store, &caller, "provider-a", &[m_low, m_healthy], now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "provider-b", &[m_unlim], now_ms).unwrap();

    upsert_agent(
        store,
        "lead",
        "lead",
        Some("task-1"),
        Some(json!({"model": "alpha-flash"})),
        Some(json!({
            "runtime_model": "alpha-flash",
            "context_tokens": 25000,
            "context_limit": 200000,
            "recent_429_count": 0
        })),
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        None,
        Some(json!({"model": "alpha-pro"})),
        Some(json!({
            "runtime_model": "alpha-pro",
            "context_tokens": 140000,
            "context_limit": 200000,
            "recent_429_count": 3
        })),
    );
    store
        .node_put(
            &impromptu_store::human_caller(),
            NodePutReq {
                id: Some("agent:worker2".into()),
                tags: vec!["actor".into(), "agent".into(), "role:worker".into(), "offline".into()],
                body: serde_json::to_value(ActorBody {
                    endpoints: Vec::new(),
                    spec: json!({"model": "alpha-pro"}),
                    meta: json!({"runtime_model": "alpha-pro"}),
                    heartbeat_ms: Some(now_ms - 600_000),
                })
                .unwrap(),
                expected_version: None,
            },
        )
        .unwrap();

    let tdb = TraceDb::open(traces_db_path_for_store(store_path)).unwrap();
    tdb.append(
        "worker1",
        1,
        1,
        "step.done",
        json!({
            "model": "alpha-pro",
            "tokens_in": 4000,
            "tokens_cached": 1000,
            "tokens_out": 1200,
            "tokens_thought": 400,
            "ms": 380
        }),
    )
    .unwrap();
    tdb.append(
        "worker1",
        2,
        1,
        "model.error",
        json!({
            "model": "alpha-pro",
            "error": "HTTP 429 exhausted",
            "ms": 720
        }),
    )
    .unwrap();
}

#[tokio::test]
async fn agent_manager_grouped_bulk_picker_and_sse_cdp() {
    let (u, _, store) =
        Ui::start_seeded("agent_manager_cdp.db", seed_observatory_agents_and_models, |mut c| {
            c.poll_ms = 25;
            common::with_tape_plugin(c)
        })
        .await;
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["agents"].as_array().unwrap().len(), 3);

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
sse_poke_url = base_url + "/api/agents/lead/start"

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,960", base_url],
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
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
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
                await call("Page.addScriptToEvaluateOnNewDocument", {
                    "source": """(() => {
                        window.IMP_DISABLE_SHARED_WORKER = true;
                        const OrigES = window.EventSource;
                        window.__sseTargets = [];
                        window.EventSource = function(url, init) {
                            const es = new OrigES(url, init);
                            window.__sseTargets.push(es);
                            return es;
                        };
                        window.EventSource.prototype = OrigES.prototype;
                        window.EventSource.CONNECTING = OrigES.CONNECTING;
                        window.EventSource.OPEN = OrigES.OPEN;
                        window.EventSource.CLOSED = OrigES.CLOSED;
                    })()"""
                })
                await call("Page.reload")

                # Wait for UI + Agents window tab + IMP_MODEL_PICKER, then switch to Agents window.
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length === 3 && window.IMP_MODEL_PICKER && Array.from(document.querySelectorAll('.w-win-tab')).some(b => (b.textContent || '').includes('Agents')))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "UI failed to hydrate"

                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Agents')).click()",
                })

                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const w = document.querySelector('[data-widget=\"agent-manager\"] [data-agent-id=\"worker1\"]'); return Boolean(w && (w.innerText || '').includes('2 req')); })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "agent-manager did not mount with usage telemetry"

                # 1. Verify Status -> Role groups (Needs Attention first), telemetry badges, context bar, and Switch Advisor.
                check = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const keys = Array.from(document.querySelectorAll('[data-am-list] > [data-group-key]')).map(e => e.getAttribute('data-group-key'));
                        const sAtt = Boolean(document.querySelector('[data-group-key="status:attention"]'));
                        const sWork = Boolean(document.querySelector('[data-group-key="status:working"]'));
                        const sStop = Boolean(document.querySelector('[data-group-key="status:stopped"]'));
                        const rLead = Boolean(document.querySelector('[data-group-key="role:working:lead"]'));
                        const rWorkerAtt = Boolean(document.querySelector('[data-group-key="role:attention:worker"]'));
                        const w1 = document.querySelector('[data-agent-id="worker1"]');
                        const w1Txt = w1 ? w1.innerText : '';
                        const advBtn = w1 ? w1.querySelector('[data-action="quick-switch"]') : null;
                        const sAttEl = document.querySelector('[data-group-key="status:attention"]');
                        const kpiEl = document.querySelector('[data-am-summary] imp-kpi-strip');
                        const ctxFill = w1 ? w1.querySelector('.am-ctx-fill') : null;
                        const bulkBar = document.querySelector('[data-am-bulk-bar]');
                        return {
                            keys,
                            sAtt: Boolean(sAttEl),
                            sAttTag: sAttEl ? sAttEl.tagName : '',
                            sWork,
                            sStop,
                            rLead,
                            rWorkerAtt,
                            w1Txt,
                            w1Tag: w1 ? w1.tagName : '',
                            hasKpi: Boolean(kpiEl),
                            ctxTransform: ctxFill ? (ctxFill.getAttribute('style') || '') : '',
                            bulkHiddenAtZero: Boolean(bulkBar && bulkBar.hidden),
                            hasAdv: Boolean(advBtn)
                        };
                    })()""",
                    "returnByValue": True,
                })
                cv = check["result"]["value"]
                assert cv["sAtt"] and cv["sWork"] and cv["sStop"], cv
                assert cv["sAttTag"] == "IMP-SECTION", cv
                assert cv["w1Tag"] == "IMP-ROW", cv
                assert cv["hasKpi"] and cv["bulkHiddenAtZero"], cv
                assert "scaleX(" in cv["ctxTransform"], cv
                assert cv["keys"][0] == "status:attention", cv["keys"]
                assert cv["rLead"] and cv["rWorkerAtt"], cv
                assert "primary:bucket-low" in cv["w1Txt"], cv["w1Txt"]
                assert "4%" in cv["w1Txt"], cv["w1Txt"]
                assert "ctx 140K/200K" in cv["w1Txt"], cv["w1Txt"]
                assert "429: 3" in cv["w1Txt"], cv["w1Txt"]
                assert "2 req" in cv["w1Txt"], cv["w1Txt"]
                assert cv["hasAdv"], cv

                # 2. Verify collapsible Status group toggle.
                toggled = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const btn = document.querySelector('[data-toggle-key="status:stopped"]');
                        btn.click();
                        const collapsed = document.querySelector('[data-group-key="status:stopped"]').classList.contains('is-collapsed');
                        btn.click();
                        const expanded = !document.querySelector('[data-group-key="status:stopped"]').classList.contains('is-collapsed');
                        return { collapsed, expanded };
                    })()""",
                    "returnByValue": True,
                })
                assert toggled["result"]["value"]["collapsed"] and toggled["result"]["value"]["expanded"], toggled

                # 3. Verify Switch Advisor quick-switch updates worker1's model.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"worker1\"] [data-action=\"quick-switch\"]').click()",
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "window.IMP.state().agents.find(a => a.id === 'worker1')?.spec?.model",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] in ("alpha-flash", "unlimited-lite"):
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] in ("alpha-flash", "unlimited-lite"), r

                # 4. Verify ModelPickerPopover search by alias + ModelInfoPopover + row selection.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"lead\"] [data-action=\"open-model-picker\"]').click()",
                })
                mp = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pop = document.getElementById('modelPickerPopover');
                        const open = pop.classList.contains('is-open');
                        const s = document.getElementById('modelPickerSearch');
                        s.value = 'lite-alias';
                        s.dispatchEvent(new Event('input', {bubbles: true}));
                        const items = Array.from(pop.querySelectorAll('.mp-item')).map(b => b.dataset.mpSlug);
                        const infoBtn = pop.querySelector('.mp-info-btn[data-mp-info-slug="unlimited-lite"]');
                        if (!infoBtn) return { open, items, noInfoBtn: true, models: window.IMP.state().models };
                        infoBtn.click();
                        const infoPop = document.getElementById('modelInfoPopover');
                        const infoOpen = infoPop.classList.contains('is-open');
                        const infoText = infoPop.innerText;
                        pop.querySelector('.mp-item[data-mp-slug="unlimited-lite"]').click();
                        return { open, items, infoOpen, infoText };
                    })()""",
                    "returnByValue": True,
                })
                assert "value" in mp["result"], f"mp failed: {mp}"
                mv = mp["result"]["value"]
                assert mv["open"] and mv["items"] == ["unlimited-lite"], mv
                assert mv["infoOpen"] and "Unmetered" in mv["infoText"], mv
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "window.IMP.state().agents.find(a => a.id === 'lead')?.spec?.model",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "unlimited-lite":
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == "unlimited-lite", r
                tip_chk = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const btn = document.querySelector('[data-agent-id="lead"] [data-action="open-model-picker"]');
                        const title = btn ? btn.title : '';
                        let muts = 0;
                        let stateFetches = 0;
                        let winFetches = 0;
                        const origFetch = window.fetch.bind(window);
                        window.fetch = async (...args) => {
                            const url = String(args[0] || '');
                            if (url.startsWith('/api/state')) stateFetches += 1;
                            if (url.startsWith('/api/windows')) winFetches += 1;
                            return origFetch(...args);
                        };
                        const obs = new MutationObserver((list) => { muts += list.length; });
                        const tabs = document.querySelector('header .w-win-tabs');
                        const stage = document.getElementById('stage');
                        if (tabs) obs.observe(tabs, { childList: true, subtree: true });
                        if (stage) obs.observe(stage, { childList: true, subtree: true });
                        // Wait for initial SSE /api/state snapshot to settle into lastLiveStateJson.
                        await window.IMP.refresh();
                        await new Promise(res => setTimeout(res, 100));
                        muts = 0;
                        stateFetches = 0;
                        winFetches = 0;
                        // Fire a real non-window SSE store_changed tick and verify:
                        // 1) /api/state IS polled via scheduleRefreshStoreState,
                        // 2) /api/windows is NOT refetched for non-window kind='usage',
                        // 3) 0 tab/stage DOM mutations occur when /api/state payload is unchanged.
                        for (const tgt of (window.__sseTargets || [])) {
                            tgt.dispatchEvent(new MessageEvent('store_changed', {
                                data: JSON.stringify({ kind: 'usage', table: 'usage' }),
                            }));
                        }
                        const deadline = Date.now() + 1500;
                        while (stateFetches === 0 && Date.now() < deadline) {
                            await new Promise(res => setTimeout(res, 40));
                        }
                        await new Promise(res => setTimeout(res, 150));
                        obs.disconnect();
                        window.fetch = origFetch;
                        return { title, muts, stateFetches, winFetches, targets: (window.__sseTargets || []).length };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert ("unlimited-lite" in (tip_chk["title"] or "") or "alpha-flash" in (tip_chk["title"] or "")) and " · " in (tip_chk["title"] or "") and "provider-a94%" not in (tip_chk["title"] or ""), f"Bad tooltip on agent model picker button: {tip_chk}"
                assert tip_chk["targets"] >= 1 and tip_chk["stateFetches"] >= 1, f"SSE tick did not trigger /api/state poll: {tip_chk}"
                assert tip_chk["winFetches"] == 0, f"Non-window store_changed refetched /api/windows: {tip_chk}"
                assert tip_chk["muts"] == 0, f"Unexpected DOM mutations on unchanged SSE tick: {tip_chk}"

                # 4b. Pin ModelInfoPopover on alpha-flash, mutate bucket headroom in Store, verify live refresh.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"lead\"] [data-action=\"open-model-picker\"]').click()",
                })
                pin_res = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pop = document.getElementById('modelPickerPopover');
                        const infoBtn = pop.querySelector('.mp-info-btn[data-mp-info-slug="alpha-flash"]');
                        infoBtn.click();
                        const infoPop = document.getElementById('modelInfoPopover');
                        return { open: infoPop.classList.contains('is-open'), text: infoPop.innerText };
                    })()""",
                    "returnByValue": True,
                })
                assert pin_res["result"]["value"]["open"] and "94%" in pin_res["result"]["value"]["text"], pin_res

                import os
                port = int(base_url.rsplit(":", 1)[1])
                sig_path = os.path.join(tempfile.gettempdir(), f"am_sse_sig_{port}")
                with open(sig_path, "w") as sf:
                    sf.write("1")
                for _ in range(40):
                    await call("Runtime.evaluate", {"expression": "window.IMP.refresh()", "awaitPromise": True})
                    ref_res = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const infoPop = document.getElementById('modelInfoPopover');
                            return { open: infoPop.classList.contains('is-open'), text: infoPop.innerText };
                        })()""",
                        "returnByValue": True,
                    })
                    if ref_res["result"]["value"]["open"] and "55%" in ref_res["result"]["value"]["text"]:
                        break
                    await asyncio.sleep(0.1)
                assert ref_res["result"]["value"]["open"] and "55%" in ref_res["result"]["value"]["text"], ref_res
                hover_intent = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const infoBtn = document.querySelector('.mp-info-btn[data-mp-info-slug="alpha-flash"]');
                        const infoPop = document.getElementById('modelInfoPopover');
                        infoBtn.click(); // unpin
                        await new Promise(r => setTimeout(r, 30));
                        const afterUnpin = infoPop.classList.contains('is-open');
                        infoBtn.dispatchEvent(new MouseEvent('mouseenter', {bubbles: false}));
                        await new Promise(r => setTimeout(r, 30));
                        const beforeDelay = infoPop.classList.contains('is-open');
                        let afterDelay = false;
                        for (let i = 0; i < 12; i++) {
                            await new Promise(r => setTimeout(r, 40));
                            if (infoPop.classList.contains('is-open')) {
                                afterDelay = true;
                                break;
                            }
                        }
                        infoBtn.dispatchEvent(new MouseEvent('mouseleave', {bubbles: false}));
                        await new Promise(r => setTimeout(r, 200));
                        infoBtn.dispatchEvent(new FocusEvent('focusin', {bubbles: true}));
                        const onFocusIn = infoPop.classList.contains('is-open');
                        return { afterUnpin, beforeDelay, afterDelay, onFocusIn };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                hv = hover_intent["result"]["value"]
                assert (not hv["afterUnpin"]) and (not hv["beforeDelay"]) and hv["afterDelay"] and hv["onFocusIn"], hv
                empty_mp = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const s = document.getElementById('modelPickerSearch');
                        s.value = 'no-such-model-xyz';
                        s.dispatchEvent(new Event('input', {bubbles: true}));
                        return Boolean(document.querySelector('#modelPickerList imp-state-card'));
                    })()""",
                    "returnByValue": True,
                })
                assert empty_mp["result"]["value"], "Expected imp-state-card on empty model search"
                # 4b2. Wave 5 (P1-11): Verify modelInfoPopover is non-inert inside backdrop, Esc closes pinned info then picker, and backdrop click dismisses picker.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const s = document.getElementById('modelPickerSearch');
                        s.value = '';
                        s.dispatchEvent(new Event('input', {bubbles: true}));
                        const infoBtn = document.querySelector('#modelPickerPopover .mp-info-btn[data-mp-info-slug="alpha-flash"]');
                        infoBtn.click();
                    })()""",
                })
                inert_chk = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const bd = document.getElementById('modelPickerBackdrop');
                        const info = document.getElementById('modelInfoPopover');
                        return { insideBd: bd.contains(info), inert: Boolean(info.inert), infoOpen: info.classList.contains('is-open'), popOpen: window.IMP_MODEL_PICKER.isOpen() };
                    })()""",
                    "returnByValue": True,
                })
                ic = inert_chk["result"]["value"]
                assert ic["insideBd"] and (not ic["inert"]) and ic["infoOpen"] and ic["popOpen"], ic
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape"})
                esc1 = (await call("Runtime.evaluate", {
                    "expression": "({ infoOpen: document.getElementById('modelInfoPopover').classList.contains('is-open'), popOpen: window.IMP_MODEL_PICKER.isOpen() })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert (not esc1["infoOpen"]) and esc1["popOpen"], esc1
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape"})
                esc2 = (await call("Runtime.evaluate", {
                    "expression": "window.IMP_MODEL_PICKER.isOpen()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert not esc2, "Second Escape did not close ModelPickerPopover"

                # Reopen and verify clicking backdrop dismisses ModelPickerPopover.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"lead\"] [data-action=\"open-model-picker\"]').click()",
                })
                await call("Runtime.evaluate", {
                    "expression": "document.getElementById('modelPickerBackdrop').dispatchEvent(new MouseEvent('click', {bubbles: true}))",
                })
                bd_closed = (await call("Runtime.evaluate", {
                    "expression": "window.IMP_MODEL_PICKER.isOpen()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert not bd_closed, "Backdrop click did not dismiss ModelPickerPopover"

                # 4c. Verify initial bulk-res is hidden, create-worker form collapsed by default, no NO_LIMIT/0-req noise, and Select All matches bucketKey & working_on filters.
                flt_sel = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const createForm = document.querySelector('[data-am-create]');
                        const createHiddenInit = createForm ? createForm.hidden : false;
                        document.querySelector('[data-action="toggle-create-worker"]').click();
                        const createOpenAfterToggle = createForm ? !createForm.hidden : false;
                        document.querySelector('[data-action="toggle-create-worker"]').click();
                        const noLimitPills = [...document.querySelectorAll('.mp-pill')].filter(p => p.textContent?.trim() === 'NO_LIMIT').length;
                        const zeroUsagePills = [...document.querySelectorAll('.mp-pill')].filter(p => p.textContent?.trim() === '0 req · 0 tok/m').length;
                        const bulkRes = document.querySelector('[data-am-bulk-result]');
                        const bulkResDisplay = bulkRes ? getComputedStyle(bulkRes).display : '';
                        const srSelects = document.querySelectorAll('.am-sr-only, select[data-agent-model]').length;
                        const zero429Pills = [...document.querySelectorAll('.mp-pill')].filter(p => p.textContent?.trim() === '429: 0').length;
                        const f = document.querySelector('[data-am-filter]');
                        const bulkBar = document.querySelector('[data-am-bulk-bar]');
                        f.value = 'task-1';
                        f.dispatchEvent(new Event('input', {bubbles: true}));
                        document.querySelector('[data-action="bulk-select-all"]').click();
                        const bulkVisible = !bulkBar.hidden;
                        const taskSel = document.querySelector('[data-am-sel-count]')?.textContent;
                        const leadChk1 = document.querySelector('[data-agent-id="lead"] [data-am-select-agent]')?.checked;
                        document.querySelector('[data-action="bulk-select-none"]').click();
                        const bulkHiddenAfterNone = bulkBar.hidden;

                        f.value = 'primary:bucket-healthy';
                        f.dispatchEvent(new Event('input', {bubbles: true}));
                        document.querySelector('[data-action="bulk-select-all"]').click();
                        const bktSel = document.querySelector('[data-am-sel-count]')?.textContent;
                        const leadChk2 = document.querySelector('[data-agent-id="lead"] [data-am-select-agent]')?.checked;
                        document.querySelector('[data-action="bulk-select-none"]').click();
                        return { createHiddenInit, createOpenAfterToggle, noLimitPills, zeroUsagePills, bulkResDisplay, srSelects, zero429Pills, taskSel, leadChk1, bktSel, leadChk2, bulkVisible, bulkHiddenAfterNone };
                    })()""",
                    "returnByValue": True,
                })
                assert "value" in flt_sel["result"], flt_sel
                fv = flt_sel["result"]["value"]
                assert fv["createHiddenInit"] and fv["createOpenAfterToggle"] and fv["noLimitPills"] == 0 and fv["zeroUsagePills"] == 0, fv
                assert fv["bulkResDisplay"] == "none" and fv["srSelects"] == 0 and fv["zero429Pills"] == 0, fv
                assert fv["bulkVisible"] and fv["bulkHiddenAfterNone"], fv
                assert fv["taskSel"] == "1 selected" and fv["leadChk1"] and fv["bktSel"] == "1 selected" and fv["leadChk2"], fv

                # 5. Select worker1 & worker2, filter to "worker", trigger SSE update, confirm state preserved!
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const f = document.querySelector('[data-am-filter]');
                        f.value = 'worker';
                        f.dispatchEvent(new Event('input', {bubbles: true}));
                        document.querySelector('[data-agent-id="worker1"] [data-am-select-agent]').click();
                        document.querySelector('[data-agent-id="worker2"] [data-am-select-agent]').click();
                    })()""",
                })
                req = urllib.request.Request(sse_poke_url, data=b"{}", method="POST", headers={"Content-Type": "application/json", "Origin": base_url})
                urllib.request.urlopen(req).read()
                await asyncio.sleep(0.35)

                pres = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const f = document.querySelector('[data-am-filter]').value;
                        const c1 = document.querySelector('[data-agent-id="worker1"] [data-am-select-agent]')?.checked;
                        const c2 = document.querySelector('[data-agent-id="worker2"] [data-am-select-agent]')?.checked;
                        const leadHidden = !document.querySelector('[data-agent-id="lead"]');
                        const selTxt = document.querySelector('[data-am-sel-count]')?.textContent;
                        return { f, c1, c2, leadHidden, selTxt };
                    })()""",
                    "returnByValue": True,
                })
                pv = pres["result"]["value"]
                assert pv["f"] == "worker" and pv["c1"] and pv["c2"] and pv["leadHidden"] and pv["selTxt"] == "2 selected", pv

                # 6. Bulk Set Model via ModelPickerPopover -> /api/agents/bulk.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"bulk-set-model\"]').click()",
                })
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('#modelPickerPopover .mp-item[data-mp-slug=\"alpha-flash\"]').click()",
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const st = window.IMP.state();
                            const w1m = st.agents.find(a => a.id === 'worker1')?.spec?.model;
                            const w2m = st.agents.find(a => a.id === 'worker2')?.spec?.model;
                            const bTxt = document.querySelector('[data-am-bulk-result-text]')?.textContent || '';
                            return { w1m, w2m, bTxt };
                        })()""",
                        "returnByValue": True,
                    })
                    v = r["result"]["value"]
                    if v["w1m"] == "alpha-flash" and v["w2m"] == "alpha-flash" and "2/2 succeeded" in v["bTxt"]:
                        break
                    await asyncio.sleep(0.1)
                assert v["w1m"] == "alpha-flash" and v["w2m"] == "alpha-flash" and "2/2 succeeded" in v["bTxt"], v

                # 7. Bulk Start & Bulk Stop.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"bulk-start\"]').click()",
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-am-bulk-result-text]')?.textContent || ''",
                        "returnByValue": True,
                    })
                    if "Bulk start: 2/2 succeeded" in r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert "Bulk start: 2/2 succeeded" in r["result"]["value"], r

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"bulk-stop\"]').click()",
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-am-bulk-result-text]')?.textContent || ''",
                        "returnByValue": True,
                    })
                    if "Bulk stop: 2/2 succeeded" in r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert "Bulk stop: 2/2 succeeded" in r["result"]["value"], r

                # 8. Single-agent Delete opens unified #amBulkDeleteModal (then Cancel), and Bulk Delete confirms and deletes worker1 & worker2.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"worker1\"] [data-action=\"delete-agent\"]').click()",
                })
                single_ok = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const m = document.getElementById('amBulkDeleteModal');
                        const btn = m?.querySelector('[data-action="confirm-bulk-delete"]');
                        const cancel = m?.querySelector('[data-action="cancel-bulk-delete"]');
                        const res = { open: Boolean(m?.classList.contains('is-open')), btnText: btn?.textContent || '', title: m?.querySelector('.imp-popup-title')?.textContent || '' };
                        cancel?.click();
                        return res;
                    })()""",
                    "returnByValue": True,
                })
                sv = single_ok["result"]["value"]
                assert sv["open"] and sv["btnText"] == "Delete agent" and "worker1" in sv["title"], sv

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"bulk-delete\"]').click()",
                })
                modal_ok = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const m = document.getElementById('amBulkDeleteModal');
                        return { open: m.classList.contains('is-open'), text: m.innerText };
                    })()""",
                    "returnByValue": True,
                })
                assert modal_ok["result"]["value"]["open"] and "worker1" in modal_ok["result"]["value"]["text"] and "worker2" in modal_ok["result"]["value"]["text"], modal_ok
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"confirm-bulk-delete\"]').click()",
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "window.IMP.state().agents.map(a => a.id)",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == ["lead"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == ["lead"], r
                assert errs == [], f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
"#;

    let url = format!("http://127.0.0.1:{}", u.addr.port());
    let bucket_update_port = u.addr.port();
    let store_for_update = store.clone();
    let upd_task = tokio::spawn(async move {
        // Wait for test signal file before mutating bucket headroom for SSE refresh regression check.
        let sig = std::env::temp_dir().join(format!("am_sse_sig_{bucket_update_port}"));
        for _ in 0..900 {
            if sig.exists() {
                let _ = std::fs::remove_file(&sig);
                let now_ms = store_for_update.now_ms();
                upsert_quota_bucket(
                    &store_for_update,
                    &Caller::new("test-sse-update"),
                    QuotaBucket {
                        bucket_key: "primary:bucket-healthy".into(),
                        provider: "provider-a".into(),
                        surface: "canary".into(),
                        rollup_group: None,
                        bucket_id: "bucket-healthy".into(),
                        display_name: "Healthy Bucket".into(),
                        sharing_scope: "isolated".into(),
                        capacity: Some(20_000.0),
                        capacity_unit: Some("requests".into()),
                        window: Some("20h".into()),
                        no_limit: false,
                        remaining_fraction: Some(0.55),
                        remaining_units_est: Some(11_000.0),
                        reset_time_ms: Some(now_ms + 7_200_000),
                        burn_pct_per_hr: Some(3.5),
                        delta_pct: Some(-1.0),
                        meta: json!({}),
                        updated_ms: now_ms,
                    },
                )
                .unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        upd_task.abort();
        u.end().await;
        return;
    };
    upd_task.abort();
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // Verify Store recorded bulk start/stop/delete events cleanly.
    let evs = store.events_since(0, None).unwrap();
    let kinds: Vec<&str> = evs.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"agent.start"), "{kinds:?}");
    assert!(kinds.contains(&"agent.stop"), "{kinds:?}");
    assert!(kinds.contains(&"agent.delete"), "{kinds:?}");
    let remaining = agent_list(&store, None, None).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, "agent:lead");

    u.end().await;
}

#[tokio::test]
async fn agent_manager_needs_attention_section_and_recovery() {
    let (u, _, store) = Ui::start_seeded(
        "agent_manager_attention_cdp.db",
        |store, _| {
            let now = store.now_ms();
            let _c = Caller::new("test-seed-attention");
            upsert_agent(
                store,
                "lead",
                "lead",
                Some("task-1"),
                Some(json!({ "model": "alpha-flash" })),
                Some(json!({ "runtime_model": "alpha-flash" })),
            );
            upsert_agent(
                store,
                "worker_idle",
                "worker",
                None,
                Some(json!({ "model": "alpha-flash" })),
                Some(json!({ "runtime_model": "alpha-flash" })),
            );
            upsert_agent(
                store,
                "worker_err",
                "worker",
                None,
                Some(json!({ "model": "alpha-flash" })),
                Some(json!({ "status": "error", "last_error": "HTTP 500 backend failure" })),
            );
            upsert_agent(
                store,
                "worker_429",
                "worker",
                None,
                Some(json!({ "model": "alpha-flash" })),
                Some(json!({ "throttled": true, "recent_429_count": 4 })),
            );
            for (aid, offline) in [("worker_stale", false), ("worker_off", true)] {
                let mut tags = vec!["actor".into(), "agent".into(), "role:worker".into()];
                if offline {
                    tags.push("offline".into());
                }
                store
                    .node_put(
                        &impromptu_store::human_caller(),
                        NodePutReq {
                            id: Some(format!("agent:{aid}")),
                            tags,
                            body: serde_json::to_value(ActorBody {
                                endpoints: Vec::new(),
                                spec: json!({ "model": "alpha-flash" }),
                                meta: json!({ "runtime_model": "alpha-flash" }),
                                heartbeat_ms: Some(now - 600_000),
                            })
                            .unwrap(),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;
    let url = format!("http://{}", u.addr);
    let port = u.addr.port();

    let py = format!(
        r#"
import asyncio, json, pathlib, subprocess, tempfile, urllib.request, websockets

url = {url:?}
sig_dir = pathlib.Path(tempfile.gettempdir())
def sig_write(step_name):
    (sig_dir / f"am_att_sig_{port}_{{step_name}}").write_text("1")

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
        proc = subprocess.Popen(
            ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
             "--remote-debugging-port=0", f"--user-data-dir={{prof}}",
             "--window-size=1360,960", url],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        try:
            ws_url = None
            for line in proc.stdout:
                if "DevTools listening on " in line:
                    ws_url = line.strip().split("DevTools listening on ", 1)[1]
                    break
            assert ws_url, "chrome devtools url missing"
            targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
            page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                seq = 0
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    await ws.send(json.dumps({{"id": seq, "method": method, "params": params or {{}}}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == seq:
                            return msg["result"]
                await call("Runtime.enable")
                for _ in range(80):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length === 6 && Array.from(document.querySelectorAll('.w-win-tab')).some(b => (b.textContent || '').includes('Agents')))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {{
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Agents')).click()",
                }})
                for _ in range(80):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('[data-group-key=\"status:attention\"]') && document.querySelector('[data-agent-id=\"worker_err\"]') && document.querySelector('[data-agent-id=\"worker_idle\"]'))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                check = await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const keys = Array.from(document.querySelectorAll('[data-am-list] > [data-group-key]')).map(e => e.getAttribute('data-group-key'));
                        const attGroup = document.querySelector('[data-group-key="status:attention"]');
                        const attIds = attGroup ? Array.from(attGroup.querySelectorAll('[data-agent-id]')).map(e => e.getAttribute('data-agent-id')) : [];
                        const waitGroup = document.querySelector('[data-group-key="status:waiting"]');
                        const waitIds = waitGroup ? Array.from(waitGroup.querySelectorAll('[data-agent-id]')).map(e => e.getAttribute('data-agent-id')) : [];
                        const summaryTxt = document.querySelector('[data-am-summary]')?.innerText || '';
                        const cssTxt = document.getElementById('imp-agent-manager-css')?.textContent || '';
                        const errTxt = document.querySelector('[data-agent-id="worker_err"] [data-am-attention]')?.innerText || '';
                        const t429Txt = document.querySelector('[data-agent-id="worker_429"] [data-am-attention]')?.innerText || '';
                        const staleTxt = document.querySelector('[data-agent-id="worker_stale"] [data-am-attention]')?.innerText || '';
                        return {{ keys, attIds, waitIds, summaryTxt, cssTxt, errTxt, t429Txt, staleTxt }};
                    }})()""",
                    "returnByValue": True,
                }})
                cv = check["result"]["value"]
                assert cv["keys"] == ["status:attention", "status:working", "status:waiting", "status:stopped"], cv
                assert cv["attIds"] == ["worker_err", "worker_429", "worker_stale"], cv
                assert cv["waitIds"] == ["worker_idle"], cv
                assert "NEEDS ATTENTION" in cv["summaryTxt"].upper() and "3" in cv["summaryTxt"] and "3 attention" not in cv["summaryTxt"].lower(), cv["summaryTxt"]
                assert ".am-group.is-attention" in cv["cssTxt"] and ".am-attention-row" in cv["cssTxt"], cv["cssTxt"]
                assert "[data-am-summary] .imp-kpi-strip" in cv["cssTxt"] and "flex-direction: row" in cv["cssTxt"], cv["cssTxt"]
                assert "HTTP 500 backend failure" in cv["errTxt"], cv["errTxt"]
                assert "4× 429" in cv["t429Txt"], cv["t429Txt"]
                assert "stale" in cv["staleTxt"].lower(), cv["staleTxt"]

                # Second stale agent hoists one shared stale banner at top of Attention group and hides duplicate per-card stale rows.
                sig_write("stale2")
                hoist_res = {{}}
                for _ in range(40):
                    hoist_res = (await call("Runtime.evaluate", {{
                        "expression": """(() => {{
                            const banner = document.querySelector('[data-group-key="status:attention"] [data-am-stale-group-banner="1"]');
                            const s1 = document.querySelector('[data-agent-id="worker_stale"] [data-am-attention]');
                            const s2 = document.querySelector('[data-agent-id="worker_stale_2"] [data-am-attention]');
                            const errEl = document.querySelector('[data-agent-id="worker_err"] [data-am-attention]');
                            return {{
                                banner: banner?.innerText || '',
                                s1Hidden: Boolean(s1?.hidden),
                                s2Hidden: Boolean(s2?.hidden),
                                errHidden: Boolean(errEl?.hidden),
                            }};
                        }})()""",
                        "returnByValue": True,
                    }}))["result"]["value"]
                    if hoist_res["banner"] and hoist_res["s1Hidden"] and hoist_res["s2Hidden"]:
                        break
                    await asyncio.sleep(0.1)
                assert hoist_res["banner"] and hoist_res["s1Hidden"] and hoist_res["s2Hidden"] and not hoist_res["errHidden"], hoist_res
                sig_write("stale2_clear")
                for _ in range(40):
                    clr_res = (await call("Runtime.evaluate", {{
                        "expression": "Array.from(document.querySelectorAll('[data-group-key=\"status:attention\"] [data-agent-id]')).map(e => e.getAttribute('data-agent-id'))",
                        "returnByValue": True,
                    }}))["result"]["value"]
                    if "worker_stale_2" not in clr_res:
                        break
                    await asyncio.sleep(0.1)

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const f = document.querySelector('[data-am-filter]');
                        f.value = 'HTTP 500';
                        f.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    }})()""",
                }})
                fcheck = await call("Runtime.evaluate", {{
                    "expression": "Array.from(document.querySelectorAll('[data-agent-id]')).map(e => e.getAttribute('data-agent-id'))",
                    "returnByValue": True,
                }})
                assert fcheck["result"]["value"] == ["worker_err"], fcheck
                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const f = document.querySelector('[data-am-filter]');
                        f.value = '';
                        f.dispatchEvent(new Event('input', {{ bubbles: true }}));
                    }})()""",
                }})

                sig_write("1")
                recovered = False
                for _ in range(80):
                    rc = await call("Runtime.evaluate", {{
                        "expression": """(() => {{
                            const attIds = Array.from(document.querySelectorAll('[data-group-key="status:attention"] [data-agent-id]')).map(e => e.getAttribute('data-agent-id'));
                            const waitIds = Array.from(document.querySelectorAll('[data-group-key="status:waiting"] [data-agent-id]')).map(e => e.getAttribute('data-agent-id'));
                            const summaryTxt = document.querySelector('[data-am-summary]')?.innerText || '';
                            return {{ attIds, waitIds, summaryTxt }};
                        }})()""",
                        "returnByValue": True,
                    }})
                    rv = rc["result"]["value"]
                    if rv["attIds"] == ["worker_429", "worker_stale"] and "worker_err" in rv["waitIds"]:
                        assert "NEEDS ATTENTION" in rv["summaryTxt"].upper() and "2" in rv["summaryTxt"] and "2 attention" not in rv["summaryTxt"].lower(), rv["summaryTxt"]
                        recovered = True
                        break
                    await asyncio.sleep(0.1)
                assert recovered, "worker_err did not move out of Needs Attention after recovery"

                sig_write("2")
                all_healthy = False
                for _ in range(80):
                    rc0 = await call("Runtime.evaluate", {{
                        "expression": """(() => {{
                            const keys = Array.from(document.querySelectorAll('[data-am-list] > [data-group-key]')).map(e => e.getAttribute('data-group-key'));
                            const attIds = Array.from(document.querySelectorAll('[data-group-key="status:attention"] [data-agent-id]')).map(e => e.getAttribute('data-agent-id'));
                            const summaryTxt = document.querySelector('[data-am-summary]')?.innerText || '';
                            return {{ keys, attIds, summaryTxt }};
                        }})()""",
                        "returnByValue": True,
                    }})
                    rv0 = rc0["result"]["value"]
                    if rv0["keys"] == ["status:working", "status:waiting", "status:stopped"] and "attention" not in rv0["summaryTxt"].lower():
                        all_healthy = True
                        break
                    await asyncio.sleep(0.1)
                assert all_healthy, f"Needs Attention was not hidden when count reached 0: {{rv0}}"

                sig_write("3")
                parity_ok = False
                for _ in range(80):
                    rc3 = await call("Runtime.evaluate", {{
                        "expression": """(() => {{
                            const keys = Array.from(document.querySelectorAll('[data-am-list] > [data-group-key]')).map(e => e.getAttribute('data-group-key'));
                            const attGrp = document.querySelector('[data-group-key="status:attention"]');
                            const attIds = attGrp ? Array.from(attGrp.querySelectorAll('[data-agent-id]')).map(e => e.getAttribute('data-agent-id')) : [];
                            const attTxt = attGrp ? attGrp.innerText : '';
                            const summaryTxt = document.querySelector('[data-am-summary]')?.innerText || '';
                            return {{ keys, attIds, attTxt, summaryTxt }};
                        }})()""",
                        "returnByValue": True,
                    }})
                    rv3 = rc3["result"]["value"]
                    if set(rv3["attIds"]) == {{"worker_err", "worker_429", "worker_stale"}}:
                        assert rv3["keys"] == ["status:attention", "status:working", "status:waiting", "status:stopped"], rv3
                        assert "NEEDS ATTENTION" in rv3["summaryTxt"].upper() and "3" in rv3["summaryTxt"] and "3 attention" not in rv3["summaryTxt"].lower(), rv3["summaryTxt"]
                        assert "review " in rv3["attTxt"] and "n-rev1" in rv3["attTxt"], rv3["attTxt"]
                        assert "waiting " in rv3["attTxt"] and "n-blk1" in rv3["attTxt"], rv3["attTxt"]
                        assert "owner @mention" in rv3["attTxt"], rv3["attTxt"]
                        parity_ok = True
                        break
                    await asyncio.sleep(0.1)
                assert parity_ok, "Store attention parity (review_overdue, waiting_overdue, owner_mention) did not surface in Needs Attention"
        finally:
            proc.terminate()
            proc.wait(timeout=5)

asyncio.run(main())
"#,
    );

    let store_upd = store.clone();
    let upd_task = tokio::spawn(async move {
        let sig_for = |name: &str| std::env::temp_dir().join(format!("am_att_sig_{port}_{name}"));
        let mut done_stale2 = false;
        let mut done_stale2_clear = false;
        let mut step = 0u8;
        for _ in 0..900 {
            if !done_stale2 && sig_for("stale2").exists() {
                done_stale2 = true;
                let _ = std::fs::remove_file(sig_for("stale2"));
                let now_ms = store_upd.now_ms();
                store_upd
                    .node_put(
                        &impromptu_store::human_caller(),
                        NodePutReq {
                            id: Some("agent:worker_stale_2".into()),
                            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
                            body: serde_json::to_value(ActorBody {
                                endpoints: Vec::new(),
                                spec: json!({ "model": "alpha-flash" }),
                                meta: json!({ "runtime_model": "alpha-flash" }),
                                heartbeat_ms: Some(now_ms - 600_000),
                            })
                            .unwrap(),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
            if !done_stale2_clear && sig_for("stale2_clear").exists() {
                done_stale2_clear = true;
                let _ = std::fs::remove_file(sig_for("stale2_clear"));
                upsert_agent(
                    &store_upd,
                    "worker_stale_2",
                    "worker",
                    None,
                    Some(json!({ "model": "alpha-flash" })),
                    Some(json!({ "runtime_model": "alpha-flash" })),
                );
            }
            if step == 0 && sig_for("1").exists() {
                step = 1;
                let _ = std::fs::remove_file(sig_for("1"));
                upsert_agent(
                    &store_upd,
                    "worker_err",
                    "worker",
                    None,
                    Some(json!({ "model": "alpha-flash" })),
                    Some(json!({ "status": "idle" })),
                );
            }
            if step == 1 && sig_for("2").exists() {
                step = 2;
                let _ = std::fs::remove_file(sig_for("2"));
                upsert_agent(
                    &store_upd,
                    "worker_429",
                    "worker",
                    None,
                    Some(json!({ "model": "alpha-flash" })),
                    Some(json!({ "status": "idle", "throttled": false, "recent_429_count": 0 })),
                );
                upsert_agent(
                    &store_upd,
                    "worker_stale",
                    "worker",
                    None,
                    Some(json!({ "model": "alpha-flash" })),
                    Some(json!({ "runtime_model": "alpha-flash" })),
                );
            }
            if step == 2 && sig_for("3").exists() {
                let _ = std::fs::remove_file(sig_for("3"));
                let now_ms = impromptu_store::epoch_now_ms();
                store_upd
                    .commit_as(
                        &impromptu_store::Caller::new("lead"),
                        &[],
                        &[
                            impromptu_store::CommitOp::PutNode {
                                id: Some("n-rev1".into()),
                                tags: vec!["task".into()],
                                owner: "agent:lead".into(),
                                body: json!({
                                    "status": "in_review",
                                    "reviewers": ["worker_err"],
                                    "reviews": [],
                                    "updated_at": now_ms - 3_600_000,
                                }),
                            },
                            impromptu_store::CommitOp::PutNode {
                                id: Some("n-blk1".into()),
                                tags: vec!["task".into()],
                                owner: "agent:lead".into(),
                                body: json!({
                                    "status": "blocked",
                                    "waiting_on": "needs @worker_429 ack",
                                    "updated_at": now_ms - 2_700_000,
                                }),
                            },
                            impromptu_store::CommitOp::PutEdge {
                                src: "n-rev1".into(),
                                dst: impromptu_store::Handle::Agent("worker_idle".into()),
                                actor: "lead".into(),
                                kind: None,
                            },
                        ],
                    )
                    .unwrap();
                store_upd
                    .commit_as(
                        &impromptu_store::Caller::human("owner").unwrap(),
                        &[],
                        &[impromptu_store::CommitOp::PutNode {
                            id: Some("n-msg1".into()),
                            tags: vec!["message".into()],
                            owner: "human:owner".into(),
                            body: json!({
                                "body": "@worker_stale and @worker_idle-extra please respond",
                                "to": ["worker_stale"],
                                "thread_id": "n-msg1",
                            }),
                        }],
                    )
                    .unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });

    let Some(out) = run_cdp_python_script(&py, &[]).await else {
        upd_task.abort();
        u.end().await;
        return;
    };
    upd_task.abort();
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn wave2c_agents_and_settings_keyed_patching_and_optimistic_cdp() {
    let (u, _, store) =
        Ui::start_seeded("wave2c_cdp.db", seed_observatory_agents_and_models, |mut c| {
            c.poll_ms = 25;
            common::with_tape_plugin(c)
        })
        .await;
    let port = u.addr.port();

    let py = format!(
        r#"
import asyncio, json, os, pathlib, subprocess, sys, tempfile, time, urllib.request, websockets

base_url = sys.argv[1]
scratch_base = pathlib.Path(os.environ.get("SWARM_TMP_ROOT") or tempfile.gettempdir())
scratch_base.mkdir(parents=True, exist_ok=True)
sig_path = scratch_base / "w2c_sig_{port}"

with tempfile.TemporaryDirectory(dir=str(scratch_base), ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={{prof}}", "--window-size=1440,960", base_url],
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

                await call("Runtime.enable")
                await call("Page.enable")

                for _ in range(60):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length === 3 && window.IMP_MODEL_PICKER && window.TMUX_RUN_CMD)",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "UI failed to hydrate"

                # Open agents + agent-detail window
                await call("Runtime.evaluate", {{
                    "expression": "window.TMUX_RUN_CMD({{ cmd: 'new-window', name: 'AgentsWave2C', pane_kind: 'agents', pane_title: 'Agents' }})",
                    "awaitPromise": True,
                }})
                await call("Runtime.evaluate", {{
                    "expression": "window.TMUX_RUN_CMD({{ cmd: 'split-window', dir: 'horizontal', ratio: 0.5, pane_kind: 'agent-detail', pane_title: 'Agent Detail' }})",
                    "awaitPromise": True,
                }})

                for _ in range(40):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('[data-pane-kind=\"agents\"] [data-agent-id=\"worker1\"]') && document.querySelector('[data-pane-kind=\"agent-detail\"] imp-composer [data-cmp-editor=\"1\"]'))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                if not r["result"]["value"]:
                    diag = await call("Runtime.evaluate", {{
                        "expression": "JSON.stringify({{ hasW1: Boolean(document.querySelector('[data-pane-kind=\"agents\"] [data-agent-id=\"worker1\"]')), hasEd: Boolean(document.querySelector('[data-pane-kind=\"agent-detail\"] imp-composer [data-cmp-editor=\"1\"]')), panes: Array.from(document.querySelectorAll('#stage .pane')).map(p => ({{ id: p.dataset.paneId, kind: p.dataset.paneKind, html: p.querySelector('.pane-body')?.innerHTML }})) }})",
                        "returnByValue": True,
                    }})
                    raise AssertionError(f"agents/agent-detail panes did not mount: {{diag}}")

                # Verify preserveDom + capture node identity + type steer draft
                prep = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const ab = document.querySelector('[data-pane-kind="agents"] .pane-body');
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        const rLead = ab.querySelector('[data-agent-id="lead"]');
                        const rW1 = ab.querySelector('[data-agent-id="worker1"]');
                        const cmp = db.querySelector('imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        ed.focus();
                        cmp.value = 'steer draft text';
                        ed.dispatchEvent(new Event('input', {{ bubbles: true }}));
                        window.__w2c = {{ ab, db, rLead, rW1, cmp, ed }};
                        return {{ aPres: ab.dataset.preserveDom, dPres: db.dataset.preserveDom }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert prep["aPres"] == "agents", prep
                assert prep["dPres"] == "agent-detail", prep

                # Trigger SSE update on worker1 + explicit TMUX_RERENDER
                sig_path.write_text("1")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {{
                        "expression": "document.querySelector('[data-pane-kind=\"agents\"] [data-agent-id=\"worker1\"] [data-agent-row-status]')?.textContent?.trim() || ''",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"] == "idle":
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == "idle", f"worker1 did not update via SSE: {{r}}"

                await call("Runtime.evaluate", {{"expression": "window.TMUX_RERENDER?.()"}})
                kept = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const ab = document.querySelector('[data-pane-kind="agents"] .pane-body');
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        const rLead = ab.querySelector('[data-agent-id="lead"]');
                        const rW1 = ab.querySelector('[data-agent-id="worker1"]');
                        const cmp = db.querySelector('imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        return {{
                            sameLead: rLead === window.__w2c.rLead,
                            sameW1: rW1 === window.__w2c.rW1,
                            sameTa: ed === window.__w2c.ed,
                            draft: cmp.value,
                            focused: document.activeElement === ed,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert kept["sameLead"] and kept["sameW1"] and kept["sameTa"], f"DOM nodes recreated: {{kept}}"
                assert kept["draft"] == "steer draft text" and kept["focused"], f"Composer draft/focus lost: {{kept}}"

                # Optimistic selection in agents pane
                opt_sel = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const ab = document.querySelector('[data-pane-kind="agents"] .pane-body');
                        const trig = ab.querySelector('[data-agent-id="worker1"] .imp-row-trigger');
                        trig.click();
                        return {{
                            w1Sel: ab.querySelector('[data-agent-id="worker1"]').classList.contains('selected'),
                            leadSel: ab.querySelector('[data-agent-id="lead"]').classList.contains('selected'),
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert opt_sel["w1Sel"] and not opt_sel["leadSel"], opt_sel

                # Re-select lead for optimistic detail actions + install fetch interceptor
                await call("Runtime.evaluate", {{
                    "expression": "document.querySelector('[data-pane-kind=\"agents\"] [data-agent-id=\"lead\"] .imp-row-trigger').click()"
                }})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {{
                        "expression": "document.querySelector('[data-pane-kind=\"agent-detail\"] strong')?.textContent?.trim() || ''",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"] == "lead":
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == "lead"

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        window.__origFetch = window.fetch.bind(window);
                        window.__deferred = {{}};
                        window.__fetchCounts = {{ plugins: 0, skills: 0 }};
                        window.fetch = (input, init) => {{
                            const url = typeof input === 'string' ? input : input.url;
                            if (url.endsWith('/api/plugins')) window.__fetchCounts.plugins += 1;
                            if (url.endsWith('/api/skills/paths')) window.__fetchCounts.skills += 1;
                            if (url.includes('/api/agents/lead/model') || url.includes('/api/agents/lead/interrupt') || url.endsWith('/api/steer')) {{
                                return new Promise((resolve) => {{ window.__deferred[url] = resolve; }});
                            }}
                            return window.__origFetch(input, init);
                        }};
                    }})()"""
                }})

                # 1) Optimistic set_model + rollback on 500
                await call("Runtime.evaluate", {{
                    "expression": "document.querySelector('[data-pane-kind=\"agent-detail\"] [data-action=\"open-model-picker\"]').click()"
                }})
                for _ in range(20):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('.mp-item[data-mp-slug=\"unlimited-lite\"]'))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)
                assert r["result"]["value"]
                opt_model = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        document.querySelector('.mp-item[data-mp-slug="unlimited-lite"]').click();
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        return {{
                            btnTxt: db.querySelector('[data-action="open-model-picker"]').textContent,
                            kvVals: Array.from(db.querySelectorAll('.imp-kv-val')).map(e => e.textContent),
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert ("Switching" in opt_model["btnTxt"] or "unlimited-lite" in opt_model["btnTxt"]) and any("unlimited-lite" in v for v in opt_model["kvVals"]), opt_model

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const k = Object.keys(window.__deferred).find(u => u.includes('/model'));
                        window.__deferred[k](new Response(JSON.stringify({{ error: 'boom' }}), {{ status: 500, headers: {{ 'Content-Type': 'application/json' }} }}));
                        delete window.__deferred[k];
                    }})()"""
                }})
                await asyncio.sleep(0.15)
                rb_model = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        return {{
                            btnTxt: db.querySelector('[data-action="open-model-picker"]').textContent,
                            kvVals: Array.from(db.querySelectorAll('.imp-kv-val')).map(e => e.textContent),
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert "alpha-flash" in rb_model["btnTxt"] and any("alpha-flash" in v for v in rb_model["kvVals"]), rb_model

                # 2) Optimistic interrupt + rollback on 500
                opt_int = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        db.querySelector('[data-action="interrupt-agent"]').click();
                        return {{
                            badge: db.querySelector('[data-agent-detail-status]').textContent,
                            btn: db.querySelector('[data-action="interrupt-agent"]').textContent,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert opt_int["badge"] == "interrupting" and "Interrupting" in opt_int["btn"], opt_int

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const k = Object.keys(window.__deferred).find(u => u.includes('/interrupt'));
                        window.__deferred[k](new Response(JSON.stringify({{ error: 'boom' }}), {{ status: 500, headers: {{ 'Content-Type': 'application/json' }} }}));
                        delete window.__deferred[k];
                    }})()"""
                }})
                await asyncio.sleep(0.15)
                rb_int = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        return {{
                            badge: db.querySelector('[data-agent-detail-status]').textContent,
                            btnDisabled: db.querySelector('[data-action="interrupt-agent"]').disabled,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert rb_int["badge"] != "interrupting" and not rb_int["btnDisabled"], rb_int

                # 3) Optimistic steer + ImpComposer rollback on 500
                opt_steer = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        const cmp = db.querySelector('imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        cmp.value = 'hello steer';
                        ed.dispatchEvent(new Event('input', {{ bubbles: true }}));
                        db.querySelector('imp-composer [data-composer-send="1"]').click();
                        const stBadge = db.querySelector('[data-agent-detail-steering]');
                        return {{ steeringVisible: stBadge ? !stBadge.hidden : false, taVal: cmp.value }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert opt_steer["steeringVisible"] and opt_steer["taVal"] == "", opt_steer

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const k = Object.keys(window.__deferred).find(u => u.endsWith('/api/steer'));
                        window.__deferred[k](new Response(JSON.stringify({{ error: 'boom' }}), {{ status: 500, headers: {{ 'Content-Type': 'application/json' }} }}));
                        delete window.__deferred[k];
                    }})()"""
                }})
                await asyncio.sleep(0.15)
                rb_steer = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
                        const stBadge = db.querySelector('[data-agent-detail-steering]');
                        return {{
                            steeringHidden: stBadge ? stBadge.hidden : true,
                            taVal: db.querySelector('imp-composer').value,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert rb_steer["steeringHidden"] and rb_steer["taVal"] == "hello steer", rb_steer

                # 4) Settings keyed DOM patching + cached /api/plugins & /api/skills/paths
                await call("Runtime.evaluate", {{"expression": "document.getElementById('settingsBtn').click()"}})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('[data-config-field=\"ui.stale_after_secs\"]'))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "Settings structured panel did not load"

                await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        window.__sRefs = {{
                            hdr: document.querySelector('.w-settings-hdr'),
                            field: document.querySelector('[data-config-field="ui.stale_after_secs"]'),
                            devRow: document.querySelector('[data-settings-devmode-row]'),
                        }};
                        document.querySelector('[data-settings-mode="plugins"]').click();
                    }})()"""
                }})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('[data-plugins-card]') && window.__fetchCounts.plugins >= 1 && window.__fetchCounts.skills >= 1)",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "Plugins tab did not fetch initial metadata"

                # Switch plugins -> graph -> plugins -> raw -> structured and check 0 redundant fetches + 0 DOM teardowns
                await call("Runtime.evaluate", {{"expression": "document.querySelector('[data-settings-mode=\"graph\"]').click()"}})
                for _ in range(20):
                    r = await call("Runtime.evaluate", {{
                        "expression": "Boolean(document.querySelector('[data-plugin-graph]'))",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)
                assert r["result"]["value"], "Dependency graph did not render"
                pg_edge_res = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const edge = document.querySelector('[data-plugin-graph] .pg-edge');
                        const css = document.getElementById('imp-plugin-graph-css')?.textContent || '';
                        return {{
                            hasEdge: Boolean(edge),
                            opacity: edge ? getComputedStyle(edge).opacity : '',
                            hasRule: css.includes('opacity: 0.22'),
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert pg_edge_res["hasRule"] and (not pg_edge_res["hasEdge"] or pg_edge_res["opacity"] == "0.22"), pg_edge_res

                res_tabs = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const panelDisplay = () => Object.fromEntries(
                            Array.from(document.querySelectorAll('[data-settings-panel]'))
                                .map(el => [el.dataset.settingsPanel, getComputedStyle(el).display])
                        );
                        const t0 = performance.now();
                        document.querySelector('[data-settings-mode="plugins"]').click();
                        const dPlugins = panelDisplay();
                        document.querySelector('[data-settings-mode="graph"]').click();
                        const dGraph = panelDisplay();
                        document.querySelector('[data-settings-mode="raw"]').click();
                        const dRaw = panelDisplay();
                        document.querySelector('[data-settings-mode="structured"]').click();
                        const dStruct = panelDisplay();
                        const elapsedMs = performance.now() - t0;
                        return {{
                            elapsedMs,
                            dPlugins,
                            dGraph,
                            dRaw,
                            dStruct,
                            sameHdr: document.querySelector('.w-settings-hdr') === window.__sRefs.hdr,
                            sameField: document.querySelector('[data-config-field="ui.stale_after_secs"]') === window.__sRefs.field,
                            sameDevRow: document.querySelector('[data-settings-devmode-row]') === window.__sRefs.devRow,
                            counts: window.__fetchCounts,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                for active, dmap in [
                    ("plugins", res_tabs["dPlugins"]),
                    ("graph", res_tabs["dGraph"]),
                    ("raw", res_tabs["dRaw"]),
                    ("structured", res_tabs["dStruct"]),
                ]:
                    assert dmap.get(active) != "none", f"Active panel {{active}} hidden: {{dmap}}"
                    for k, v in dmap.items():
                        if k != active:
                            assert v == "none", f"Inactive panel {{k}} leaked display={{v}} when {{active}} active: {{dmap}}"
                assert res_tabs["sameHdr"] and res_tabs["sameField"] and res_tabs["sameDevRow"], f"Settings rebuilt DOM: {{res_tabs}}"
                assert res_tabs["counts"]["plugins"] == 1 and res_tabs["counts"]["skills"] == 1, f"Redundant plugin/skill fetches on tab switch: {{res_tabs}}"
                assert res_tabs["elapsedMs"] < 50.0, f"Tab switches too slow: {{res_tabs}}"

                # Explicit Reload button forces fresh metadata fetch
                await call("Runtime.evaluate", {{
                    "expression": "document.querySelector('[data-settings-mode=\"plugins\"]').click(); document.querySelector('[data-action=\"plugins-reload\"]').click();"
                }})
                for _ in range(20):
                    r = await call("Runtime.evaluate", {{
                        "expression": "window.__fetchCounts.plugins >= 2 && window.__fetchCounts.skills >= 2",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)
                assert r["result"]["value"], "Explicit Reload did not refresh /api/plugins and /api/skills/paths"

                # Wave 4D checks: Settings tabs strip, zero (true)/(false) checkbox labels, Source chip, Agent Manager offline disabled Stop/Interrupt + placeholder
                w4d_set = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        document.querySelector('[data-settings-mode="structured"]')?.click();
                        const tablist = document.querySelector('.w-settings-hdr-bar .imp-tablist');
                        const boolLbls = Array.from(document.querySelectorAll('.w-settings-section .imp-field-label')).map(e => (e.textContent || '').trim());
                        const hasBoolSuffix = boolLbls.some(t => t.endsWith('(true)') || t.endsWith('(false)'));
                        const chips = Array.from(document.querySelectorAll('.w-settings-chip')).map(e => (e.textContent || '').trim());
                        const reloadEl = document.querySelector('[data-action="settings-reload"]');
                        const saveEl = document.querySelector('[data-action="settings-save"]');
                        return {{
                            tabsWrap: tablist ? getComputedStyle(tablist).flexWrap : '',
                            hasBoolSuffix,
                            chips,
                            actionsRightAligned: Boolean(tablist && reloadEl && saveEl && reloadEl.getBoundingClientRect().left > tablist.getBoundingClientRect().left),
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert w4d_set["tabsWrap"] == "nowrap", w4d_set
                assert not w4d_set["hasBoolSuffix"], w4d_set
                assert not any(c.startswith("config_file:") for c in w4d_set["chips"]), w4d_set
                assert w4d_set["actionsRightAligned"], w4d_set

                await call("Runtime.evaluate", {{
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => (e.textContent || '').includes('Agents'))?.click()",
                    "returnByValue": True,
                }})
                w4d_am = None
                for _ in range(25):
                    r = await call("Runtime.evaluate", {{
                        "expression": """(() => {{
                            const filterEl = document.querySelector('[data-am-filter]');
                            const w2Card = document.querySelector('[data-agent-id="worker2"]');
                            if (!filterEl || !w2Card) return null;
                            const offlineNotes = Array.from(document.querySelectorAll('[data-am-offline-note]')).filter(e => !e.hidden);
                            const staleBanners = Array.from(document.querySelectorAll('[data-am-stale-group-banner]')).filter(e => !e.hidden);
                            const cardAttRows = Array.from(document.querySelectorAll('[data-am-attention]')).filter(e => !e.hidden);
                            return {{
                                filterPh: filterEl.getAttribute('placeholder') || '',
                                w2StopDis: Boolean(w2Card.querySelector('[data-action="stop-agent"]')?.disabled),
                                w2IntDis: Boolean(w2Card.querySelector('[data-action="interrupt-agent"]')?.disabled),
                                offlineBannerCount: offlineNotes.length,
                                staleGroupBannerCount: staleBanners.length,
                                cardStaleAttCount: cardAttRows.filter(e => (e.textContent || '').includes('STALE')).length,
                            }};
                        }})()""",
                        "returnByValue": True,
                    }})
                    if r["result"]["value"]:
                        w4d_am = r["result"]["value"]
                        break
                    await asyncio.sleep(0.1)
                assert w4d_am and w4d_am["filterPh"] == "Filter agents (ID, role, model)…", w4d_am
                assert w4d_am["w2StopDis"] and w4d_am["w2IntDis"], w4d_am
                assert w4d_am["staleGroupBannerCount"] == 0 and w4d_am["cardStaleAttCount"] == 0, w4d_am

                # Offline-store stale-suppression regression (Wave 4D P1-3): when swarmOnline is false, show 1 offline banner, 0 hoisted stale banners, and 0 per-card STALE attention rows.
                off_am = (await call("Runtime.evaluate", {{
                    "expression": """(() => {{
                        const origStateFn = window.IMP.state;
                        const snap = origStateFn();
                        const fake = Object.assign({{}}, snap, {{
                            swarm_online: false,
                            agents: (snap.agents || []).map((a) => Object.assign({{}}, a, {{ offline: true, stale: true, heartbeat_age_secs: 600 }})),
                        }});
                        window.IMP.state = () => fake;
                        window.TMUX_RERENDER?.();
                        const offlineNotes = Array.from(document.querySelectorAll('[data-am-offline-note]')).filter(e => !e.hidden);
                        const staleBanners = Array.from(document.querySelectorAll('[data-am-stale-group-banner]')).filter(e => !e.hidden);
                        const cardStaleAtt = Array.from(document.querySelectorAll('[data-am-attention]')).filter(e => !e.hidden && (e.textContent || '').includes('STALE'));
                        window.IMP.state = origStateFn;
                        return {{
                            offlineBannerCount: offlineNotes.length,
                            staleGroupBannerCount: staleBanners.length,
                            cardStaleAttCount: cardStaleAtt.length,
                        }};
                    }})()""",
                    "returnByValue": True,
                }}))["result"]["value"]
                assert off_am["offlineBannerCount"] == 1 and off_am["staleGroupBannerCount"] == 0 and off_am["cardStaleAttCount"] == 0, off_am

        asyncio.run(run())
    finally:
        sig_path.unlink(missing_ok=True)
        p.terminate()
        p.wait(timeout=5)
"#,
    );

    let tmp_base = std::env::var_os("SWARM_TMP_ROOT")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let sig_cleanup = tmp_base.join(format!("w2c_sig_{port}"));
    let sig_task = sig_cleanup.clone();
    let store_upd = store.clone();
    let upd_task = tokio::spawn(async move {
        for _ in 0..900 {
            if std::fs::read_to_string(&sig_task).is_ok() {
                let _ = std::fs::remove_file(&sig_task);
                upsert_agent(
                    &store_upd,
                    "worker1",
                    "worker",
                    None,
                    Some(json!({ "model": "alpha-flash" })),
                    Some(json!({ "status": "idle" })),
                );
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    });

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(&py, &[&base]).await else {
        upd_task.abort();
        let _ = std::fs::remove_file(&sig_cleanup);
        u.end().await;
        return;
    };
    upd_task.abort();
    let _ = std::fs::remove_file(&sig_cleanup);
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn agent_manager_pull_to_refresh_touch_mouse_wheel_and_status_cdp() {
    let (u, _, _store) =
        Ui::start_seeded("agent_ptr_cdp.db", seed_observatory_agents_and_models, |mut c| {
            c.poll_ms = 25;
            common::with_tape_plugin(c)
        })
        .await;
    let port = u.addr.port();

    let py = r#"
import asyncio, json, os, pathlib, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
scratch_base = pathlib.Path(os.environ.get("SWARM_TMP_ROOT") or tempfile.gettempdir())
scratch_base.mkdir(parents=True, exist_ok=True)

with tempfile.TemporaryDirectory(dir=str(scratch_base), ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,511", base_url],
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
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True})

                hydrated = False
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length >= 2 && window.TMUX_RUN_CMD && window.IMP_COMPONENTS?.attachPullToRefresh)",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        hydrated = True
                        break
                    await asyncio.sleep(0.1)
                if not hydrated:
                    diag = (await call("Runtime.evaluate", {
                        "expression": "JSON.stringify({ imp: Boolean(window.IMP), agents: window.IMP?.state?.()?.agents?.length, tmux: Boolean(window.TMUX_RUN_CMD), comps: Object.keys(window.IMP_COMPONENTS || {}), ui: Object.keys(window.IMP?.ui?.() || {}) })",
                        "returnByValue": True,
                    }))["result"]["value"]
                    raise AssertionError(f"UI failed to hydrate: {diag}")

                await call("Runtime.evaluate", {
                    "expression": "window.TMUX_RUN_CMD({ cmd: 'new-window', name: 'AgentsPTR', pane_kind: 'agent-manager', pane_title: 'Agents' })",
                    "awaitPromise": True,
                })

                ready = False
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"agent-manager\"] [data-am-refresh-status]') && document.querySelector('[data-widget=\"agent-manager\"]')?.closest('.pane-body')?.querySelector('.imp-ptr'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        ready = True
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Agent Manager pane did not mount"

                init_status = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-am-refresh-status]')?.textContent || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "Pull to refresh" in init_status, init_status

                for vw, vh in [(390, 844), (443, 511)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": True})
                    await asyncio.sleep(0.05)
                    idle_ptr = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                            const bar = pb.querySelector('.am-refresh-bar');
                            const st = pb.querySelector('[data-am-refresh-status]');
                            const pill = pb.querySelector('.imp-ptr');
                            const barRect = bar.getBoundingClientRect();
                            const stRect = st.getBoundingClientRect();
                            const barCs = getComputedStyle(bar);
                            const stCs = getComputedStyle(st);
                            const pillCs = getComputedStyle(pill);
                            return {
                                barHeight: barRect.height,
                                barOpacity: barCs.opacity,
                                barVisibility: barCs.visibility,
                                barOverflow: barCs.overflow,
                                stIdle: st.classList.contains('is-idle'),
                                stHeight: stRect.height,
                                stOpacity: stCs.opacity,
                                stVisibility: stCs.visibility,
                                stOverflow: stCs.overflow,
                                pillVisibleClass: pill.classList.contains('is-visible'),
                                pillOpacity: pillCs.opacity,
                                pillVisibility: pillCs.visibility,
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert idle_ptr["stIdle"], f"[{vw}x{vh}] status should be is-idle: {idle_ptr}"
                    assert idle_ptr["barHeight"] <= 0.5 and idle_ptr["stHeight"] <= 0.5, f"[{vw}x{vh}] idle PTR leaked layout height: {idle_ptr}"
                    assert idle_ptr["barOpacity"] == "0" and idle_ptr["stOpacity"] == "0", f"[{vw}x{vh}] idle PTR opacity non-zero: {idle_ptr}"
                    assert idle_ptr["barVisibility"] == "hidden" and idle_ptr["stVisibility"] == "hidden", f"[{vw}x{vh}] idle PTR visibility not hidden: {idle_ptr}"
                    assert idle_ptr["barOverflow"] == "hidden" and idle_ptr["stOverflow"] == "hidden", f"[{vw}x{vh}] idle PTR overflow not hidden: {idle_ptr}"
                    assert not idle_ptr["pillVisibleClass"] and idle_ptr["pillOpacity"] == "0" and idle_ptr["pillVisibility"] == "hidden", (
                        f"[{vw}x{vh}] idle PTR pill visible at rest: {idle_ptr}"
                    )

                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        window.__ptrCalls = 0;
                        const origRefresh = window.IMP.refresh;
                        window.IMP.refresh = async () => {
                            window.__ptrCalls += 1;
                            await new Promise(r => setTimeout(r, 220));
                            return await origRefresh();
                        };
                    })()""",
                })

                box = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        pb.scrollTop = 0;
                        const sb = pb.querySelector('[data-am-summary]').getBoundingClientRect();
                        return { x: Math.round(sb.left + sb.width / 2), y: Math.round(sb.top + sb.height / 2) };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]

                # 0) Partial touch drag reveals pull indicator, then release below threshold collapses cleanly back to idle 0 height
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": box["x"], "y": box["y"], "id": 1}]})
                for dy in (18, 36):
                    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": box["x"], "y": box["y"] + dy, "id": 1}]})
                    await asyncio.sleep(0.02)
                partial_pull = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        const st = pb.querySelector('[data-am-refresh-status]');
                        const p = pb.querySelector('.imp-ptr');
                        return {
                            vis: p?.classList.contains('is-visible'),
                            stIdle: st?.classList.contains('is-idle'),
                            stHeight: st?.getBoundingClientRect().height || 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert partial_pull["vis"] and not partial_pull["stIdle"] and partial_pull["stHeight"] > 0, partial_pull
                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                await asyncio.sleep(0.22)
                cancelled_rest = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        const bar = pb.querySelector('.am-refresh-bar');
                        const st = pb.querySelector('[data-am-refresh-status]');
                        const p = pb.querySelector('.imp-ptr');
                        return {
                            barHeight: bar.getBoundingClientRect().height,
                            stHeight: st.getBoundingClientRect().height,
                            stOpacity: getComputedStyle(st).opacity,
                            stVisibility: getComputedStyle(st).visibility,
                            pillVis: p.classList.contains('is-visible'),
                            pillOpacity: getComputedStyle(p).opacity,
                            pillVisibility: getComputedStyle(p).visibility,
                            calls: window.__ptrCalls,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert cancelled_rest["barHeight"] <= 0.5 and cancelled_rest["stHeight"] <= 0.5, cancelled_rest
                assert cancelled_rest["stOpacity"] == "0" and cancelled_rest["stVisibility"] == "hidden", cancelled_rest
                assert not cancelled_rest["pillVis"] and cancelled_rest["pillOpacity"] == "0" and cancelled_rest["pillVisibility"] == "hidden", cancelled_rest
                assert cancelled_rest["calls"] == 0, cancelled_rest

                # 1) Touch drag below -> above threshold -> release -> Refreshing -> Updated
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": box["x"], "y": box["y"], "id": 1}]})
                for dy in (18, 36, 54):
                    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": box["x"], "y": box["y"] + dy, "id": 1}]})
                    await asyncio.sleep(0.02)
                pull_state = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        const p = pb.querySelector('.imp-ptr');
                        return { vis: p?.classList.contains('is-visible'), ready: p?.classList.contains('is-ready'), txt: p?.textContent || '' };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert pull_state["vis"] and not pull_state["ready"] and "Pull to refresh" in pull_state["txt"], pull_state

                for dy in (90, 125, 160):
                    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": box["x"], "y": box["y"] + dy, "id": 1}]})
                    await asyncio.sleep(0.02)
                ready_state = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const p = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body').querySelector('.imp-ptr');
                        return { vis: p?.classList.contains('is-visible'), ready: p?.classList.contains('is-ready'), txt: p?.textContent || '' };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert ready_state["vis"] and ready_state["ready"] and "Release to refresh" in ready_state["txt"], ready_state

                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                ref_seen = False
                for _ in range(30):
                    if (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"agent-manager\"]').closest('.pane-body').querySelector('.imp-ptr.is-refreshing'))",
                        "returnByValue": True,
                    }))["result"]["value"]:
                        ref_seen = True
                        break
                    await asyncio.sleep(0.03)
                assert ref_seen, "Touch release did not enter is-refreshing"

                settled = False
                for _ in range(50):
                    if (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                            const p = pb.querySelector('.imp-ptr');
                            const status = document.querySelector('[data-am-refresh-status]')?.textContent || '';
                            return !p.classList.contains('is-visible') && !p.classList.contains('is-refreshing') && status.includes('Updated') && window.__ptrCalls === 1;
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]:
                        settled = True
                        break
                    await asyncio.sleep(0.05)
                assert settled, "Touch PTR did not settle with Updated status"

                # 2) Desktop mouse drag on non-interactive pane surface
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1200, "height": 800, "deviceScaleFactor": 1, "mobile": False})
                mbox = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        pb.scrollTop = 0;
                        const rb = pb.querySelector('.am-refresh-bar').getBoundingClientRect();
                        return { x: Math.round(rb.left + rb.width / 2), y: Math.round(rb.top + rb.height / 2) };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": mbox["x"], "y": mbox["y"], "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": mbox["x"], "y": mbox["y"] + 150, "button": "left", "buttons": 1})
                mouse_ready = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const p = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body').querySelector('.imp-ptr');
                        return { vis: p?.classList.contains('is-visible'), ready: p?.classList.contains('is-ready') };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mouse_ready["vis"] and mouse_ready["ready"], mouse_ready
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": mbox["x"], "y": mbox["y"] + 150, "button": "left", "clickCount": 1})
                mouse_settled = False
                for _ in range(50):
                    if (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const p = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body').querySelector('.imp-ptr');
                            return !p.classList.contains('is-visible') && !p.classList.contains('is-refreshing') && window.__ptrCalls === 2;
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]:
                        mouse_settled = True
                        break
                    await asyncio.sleep(0.05)
                assert mouse_settled, "Mouse drag PTR did not trigger and settle"

                # 3) Wheel overscroll triggers without flashing 'Release to refresh'
                await asyncio.sleep(0.25)
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        window.__wheelReadyFlash = false;
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        const p = pb.querySelector('.imp-ptr');
                        new MutationObserver(() => {
                            if (p.classList.contains('is-ready') || (p.textContent || '').includes('Release to refresh')) {
                                window.__wheelReadyFlash = true;
                            }
                        }).observe(p, { attributes: true, childList: true, subtree: true });
                    })()""",
                })
                for _ in range(2):
                    await call("Input.dispatchMouseEvent", {"type": "mouseWheel", "x": mbox["x"], "y": mbox["y"], "deltaX": 0, "deltaY": -80})
                    await asyncio.sleep(0.04)
                wheel_settled = False
                for _ in range(50):
                    if (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const p = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body').querySelector('.imp-ptr');
                            return !p.classList.contains('is-visible') && !p.classList.contains('is-refreshing') && window.__ptrCalls === 3;
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]:
                        wheel_settled = True
                        break
                    await asyncio.sleep(0.05)
                assert wheel_settled, "Wheel overscroll PTR did not trigger"
                wheel_flash = (await call("Runtime.evaluate", {"expression": "window.__wheelReadyFlash", "returnByValue": True}))["result"]["value"]
                assert not wheel_flash, "Wheel overscroll flashed Release to refresh"

                # 4) Generic <imp-pull-to-refresh>, child wrapping, DOM reparenting, custom wheelTriggerPx > maxPx+40, and Agents rebuild recovery
                comp_ok = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        let hits = 0;
                        const el = window.IMP_COMPONENTS.createPullToRefresh({
                            showStatus: true,
                            mouseDrag: true,
                            onRefresh: async () => { hits += 1; },
                        });
                        el.appendChild(document.createTextNode('widget body'));
                        document.body.appendChild(el);
                        await el.triggerRefresh();
                        const initialOk = el.tagName.toLowerCase() === 'imp-pull-to-refresh'
                            && Boolean(el.scrollerEl?.classList.contains('imp-ptr-scroll'))
                            && (el.scrollerEl?.textContent || '').includes('widget body')
                            && Boolean(el.querySelector('.imp-ptr'))
                            && Boolean(el.statusEl?.textContent?.includes('Updated'))
                            && hits === 1;
                        // Reparenting / moving in the DOM must re-attach the handle cleanly.
                        el.remove();
                        document.body.appendChild(el);
                        await el.triggerRefresh();
                        const reparentOk = Boolean(el.handle) && hits === 2;
                        el.remove();

                        // Custom wheelTriggerPx > maxPx + 40 (default maxPx=88 -> 128) must remain reachable.
                        let wheelHits = 0;
                        const customHost = document.createElement('div');
                        customHost.style.cssText = 'position:relative;width:240px;height:120px;overflow:auto;';
                        customHost.textContent = 'custom wheel ptr';
                        document.body.appendChild(customHost);
                        const customHandle = window.IMP_COMPONENTS.attachPullToRefresh({
                            container: customHost,
                            scroller: customHost,
                            key: 'test:custom-wheel',
                            wheelTriggerPx: 200,
                            wheelAtTopGraceMs: 0,
                            cooldownMs: 0,
                            minRefreshMs: 10,
                            onRefresh: async () => { wheelHits += 1; },
                        });
                        customHost.dispatchEvent(new WheelEvent('wheel', { deltaY: -150, bubbles: true }));
                        customHost.dispatchEvent(new WheelEvent('wheel', { deltaY: -60, bubbles: true }));
                        await new Promise((r) => setTimeout(r, 40));
                        customHandle.destroy();
                        customHost.remove();

                        // Agents pane-body rebuild (innerHTML='' + re-render) must destroy stale PTR handle & bind to new statusEl.
                        const pb = document.querySelector('[data-widget="agent-manager"]').closest('.pane-body');
                        pb.innerHTML = '';
                        delete pb.dataset.amMounted;
                        await window.IMP.refresh();
                        for (let i = 0; i < 40 && !pb.querySelector('[data-am-refresh-status]'); i++) {
                            await new Promise((r) => setTimeout(r, 25));
                        }
                        const rebuiltStatus = pb.querySelector('[data-am-refresh-status]');
                        const pbRect = pb.getBoundingClientRect();
                        const tx = Math.round(pbRect.left + pbRect.width / 2);
                        const ty = Math.round(pbRect.top + 40);
                        const beforeRebuildCalls = window.__ptrCalls;
                        pb.dispatchEvent(new TouchEvent('touchstart', { touches: [new Touch({ identifier: 9, target: pb, clientX: tx, clientY: ty })], bubbles: true }));
                        pb.dispatchEvent(new TouchEvent('touchmove', { touches: [new Touch({ identifier: 9, target: pb, clientX: tx, clientY: ty + 110 })], bubbles: true }));
                        pb.dispatchEvent(new TouchEvent('touchend', { changedTouches: [new Touch({ identifier: 9, target: pb, clientX: tx, clientY: ty + 110 })], bubbles: true }));
                        for (let i = 0; i < 40 && window.__ptrCalls < beforeRebuildCalls + 1; i++) {
                            await new Promise((r) => setTimeout(r, 25));
                        }
                        const rebuildOk = Boolean(rebuiltStatus && rebuiltStatus.isConnected && window.__ptrCalls === beforeRebuildCalls + 1);

                        return initialOk && reparentOk && wheelHits === 1 && rebuildOk;
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert comp_ok, "Generic <imp-pull-to-refresh> / reparent / custom wheelTriggerPx / Agents rebuild recovery failed"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

fn seed_mobile_layout_agents_and_models(store: &Store, store_path: &std::path::Path) {
    ensure_model_tables(store).unwrap();
    let caller = Caller::new("test-seed-mobile");
    let now_ms = store.now_ms();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "cloud_a:prod+staging:internal".into(),
            provider: "cloud_a".into(),
            surface: "prod+staging".into(),
            rollup_group: None,
            bucket_id: "internal".into(),
            display_name: "Cloud A Internal".into(),
            sharing_scope: "internal".into(),
            capacity: None,
            capacity_unit: None,
            window: None,
            no_limit: true,
            remaining_fraction: Some(1.0),
            remaining_units_est: None,
            reset_time_ms: None,
            burn_pct_per_hr: Some(0.0),
            delta_pct: Some(0.0),
            meta: json!({}),
            updated_ms: now_ms,
        },
    )
    .unwrap();

    let mut meta = json!({});
    ModelMeta {
        bucket_key: Some("cloud_a:prod+staging:internal".into()),
        in_config: true,
        ..Default::default()
    }
    .merge_into(&mut meta);

    let m_xhigh = model_from_json(&json!({
        "id": "pool-slot4-shared-xhigh",
        "provider": "cloud_a",
        "surface": "prod+staging",
        "bucket_id": "internal",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": meta,
    }))
    .unwrap();
    let m_high = model_from_json(&json!({
        "id": "pool-slot3-shared-high",
        "provider": "cloud_a",
        "surface": "prod+staging",
        "bucket_id": "internal",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": meta,
    }))
    .unwrap();
    upsert_models_for_provider(store, &caller, "cloud_a", &[m_xhigh, m_high], now_ms).unwrap();

    for (id, role, model) in [
        ("chat", "chat", "pool-slot4-shared-xhigh"),
        ("lead", "lead", "pool-slot3-shared-high"),
        ("reviewer", "reviewer", "pool-slot3-shared-high"),
        ("worker1", "worker", "pool-slot4-shared-xhigh"),
        ("worker2", "worker", "pool-slot4-shared-xhigh"),
        ("worker3", "worker", "pool-slot4-shared-xhigh"),
    ] {
        upsert_agent(
            store,
            id,
            role,
            None,
            Some(json!({"model": model})),
            Some(json!({"runtime_model": model, "recent_429_count": 0})),
        );
    }

    let tdb = TraceDb::open(traces_db_path_for_store(store_path)).unwrap();
    for (id, tok) in [("chat", 4000), ("lead", 12000), ("worker1", 1800), ("worker2", 9000)] {
        tdb.append(
            id,
            1,
            1,
            "step.done",
            json!({
                "model": "pool-slot4-shared-xhigh",
                "tokens_in": tok,
                "tokens_cached": 500,
                "tokens_out": 800,
                "ms": 220
            }),
        )
        .unwrap();
    }
}

#[tokio::test]
async fn agent_manager_mobile_toolbar_and_single_row_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "agent_manager_mobile_layout_cdp.db",
        seed_mobile_layout_agents_and_models,
        common::with_tape_plugin,
    )
    .await;
    let port = u.addr.port();

    let py = r#"
import asyncio, json, os, pathlib, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
scratch_base = pathlib.Path(os.environ.get("SWARM_TMP_ROOT") or tempfile.gettempdir())
scratch_base.mkdir(parents=True, exist_ok=True)

with tempfile.TemporaryDirectory(dir=str(scratch_base), ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,511", base_url],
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
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})

                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length >= 6 && window.TMUX_RUN_CMD && Array.from(document.querySelectorAll('.w-win-tab')).some(e => (e.textContent || '').includes('Agents')))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "UI did not hydrate"

                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => (e.textContent || '').includes('Agents'))?.click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-widget=\"agent-manager\"] [data-agent-id=\"chat\"] [data-action=\"open-model-picker\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "Agent Manager did not render chat row"

                for vw, vh, is_mob in [(443, 511, True), (768, 1024, False), (1440, 900, False)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": is_mob})
                    for theme in ("light", "dark"):
                        await call("Runtime.evaluate", {
                            "expression": f"document.documentElement.setAttribute('data-theme', '{theme}');",
                        })
                        await asyncio.sleep(0.12)

                        await call("Runtime.evaluate", {
                            "expression": "if (document.querySelector('[data-am-bulk-bar]')?.hidden) document.querySelector('[data-action=\"bulk-select-all\"]')?.click();",
                        })
                        await asyncio.sleep(0.08)

                        snap = (await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const mgr = document.querySelector('[data-widget="agent-manager"]');
                                const paneBody = mgr.closest('.pane-body');
                                const tb = mgr.querySelector('[data-am-controls]');
                                const tbR = tb.getBoundingClientRect();
                                const pbR = paneBody.getBoundingClientRect();
                                const mainCtrls = Array.from(tb.querySelectorAll('[data-am-filter], [data-action="toggle-create-worker"], [data-action="bulk-select-all"]'))
                                  .filter(el => el.offsetParent !== null)
                                  .map(el => {
                                    const r = el.getBoundingClientRect();
                                    return {
                                      label: (el.textContent || el.getAttribute('placeholder') || '').trim(),
                                      left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height,
                                      clipped: el.scrollWidth > el.clientWidth + 1,
                                    };
                                  });
                                const bulkBtns = Array.from(tb.querySelectorAll('[data-am-bulk-bar] button'))
                                  .filter(el => el.offsetParent !== null)
                                  .map(el => {
                                    const r = el.getBoundingClientRect();
                                    return {
                                      label: (el.textContent || '').trim(),
                                      left: r.left, top: r.top, right: r.right, bottom: r.bottom, width: r.width, height: r.height,
                                      clipped: el.scrollWidth > el.clientWidth + 1,
                                    };
                                  });
                                const allTbEls = [...mainCtrls, ...bulkBtns];
                                const overlaps = [];
                                for (let i = 0; i < allTbEls.length; i++) {
                                  for (let j = i + 1; j < allTbEls.length; j++) {
                                    const a = allTbEls[i], b = allTbEls[j];
                                    const ix = Math.min(a.right, b.right) - Math.max(a.left, b.left);
                                    const iy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
                                    if (ix > 1 && iy > 1) overlaps.push([a.label, b.label, ix, iy]);
                                  }
                                }
                                const mgrW = mgr.getBoundingClientRect().width;
                                const rows = Array.from(mgr.querySelectorAll('.am-agent-row')).map(row => {
                                  const rr = row.getBoundingClientRect();
                                  const ttlEl = row.querySelector('.imp-row-title');
                                  const ttl = ttlEl?.getBoundingClientRect();
                                  const picker = row.querySelector('[data-action="open-model-picker"]');
                                  const pr = picker?.getBoundingClientRect();
                                  const more = row.querySelector('[data-action="agent-more"]');
                                  const mr = more?.getBoundingClientRect();
                                  const tel = row.querySelector('[data-am-telemetry]');
                                  const inlineActionBtns = Array.from(row.querySelectorAll('[data-action="start-agent"], [data-action="stop-agent"], [data-action="interrupt-agent"]'))
                                    .filter(el => !el.closest('imp-menu') && el.offsetParent !== null).length;
                                  return {
                                    id: row.dataset.agentId,
                                    mgrW,
                                    height: rr.height,
                                    scrollOverflow: row.scrollWidth > row.clientWidth + 1,
                                    titleNotClipped: Boolean(ttlEl && ttlEl.scrollWidth <= ttlEl.clientWidth + 1),
                                    sameRowPicker: Boolean(ttl && pr && Math.abs(pr.top - ttl.top) <= 14),
                                    wrappedPickerClean: Boolean(ttl && pr && pr.top >= ttl.bottom - 2),
                                    sameRowMore: Boolean(ttl && mr && Math.abs(mr.top - ttl.top) <= 14),
                                    pickerBeforeMore: Boolean(pr && mr && pr.right <= mr.left + 1),
                                    pickerInsideRow: Boolean(pr && pr.right <= rr.right + 1),
                                    moreInsideRow: Boolean(mr && mr.right <= rr.right + 1),
                                    pickerHeight: pr ? pr.height : 0,
                                    telVisible: Boolean(tel && !tel.hidden && tel.offsetParent !== null),
                                    inlineActionBtns,
                                  };
                                });
                                return {
                                  paneOverflow: paneBody.scrollWidth > paneBody.clientWidth + 1,
                                  tbRightOk: tbR.right <= pbR.right + 1,
                                  mainCtrls,
                                  bulkBtns,
                                  overlaps,
                                  rows,
                                };
                            })()""",
                            "returnByValue": True,
                        }))["result"]["value"]

                        assert not snap["paneOverflow"], f"[{vw}x{vh} {theme}] pane horizontal overflow: {snap}"
                        assert snap["tbRightOk"], f"[{vw}x{vh} {theme}] toolbar overflows pane: {snap}"
                        assert snap["overlaps"] == [], f"[{vw}x{vh} {theme}] toolbar overlaps: {snap['overlaps']}"
                        for c in snap["mainCtrls"] + snap["bulkBtns"]:
                            assert not c["clipped"], f"[{vw}x{vh} {theme}] clipped control: {c}"
                        bulk_heights = [b["height"] for b in snap["bulkBtns"]]
                        assert bulk_heights and max(bulk_heights) <= 44 and (max(bulk_heights) - min(bulk_heights)) <= 4, (
                            f"[{vw}x{vh} {theme}] uneven/tall bulk buttons: {snap['bulkBtns']}"
                        )
                        for row in snap["rows"]:
                            assert row["height"] <= 56, f"[{vw}x{vh} {theme}] multi-row agent card: {row}"
                            assert not row["scrollOverflow"], f"[{vw}x{vh} {theme}] row horizontal overflow: {row}"
                            assert row["titleNotClipped"], f"[{vw}x{vh} {theme}] agent name truncated: {row}"
                            assert row["sameRowMore"], f"[{vw}x{vh} {theme}] more button wrapped off line 1: {row}"
                            if row["mgrW"] <= 390:
                                assert row["wrappedPickerClean"], f"[{vw}x{vh} {theme}] narrow pane picker should wrap cleanly onto line 2: {row}"
                            else:
                                assert row["sameRowPicker"], f"[{vw}x{vh} {theme}] controls wrapped off single row: {row}"
                                assert row["pickerBeforeMore"], f"[{vw}x{vh} {theme}] bad control alignment: {row}"
                            assert row["pickerInsideRow"] and row["moreInsideRow"], f"[{vw}x{vh} {theme}] control overflows row: {row}"
                            assert row["pickerHeight"] >= 27, f"[{vw}x{vh} {theme}] picker < 27px: {row}"
                            assert not row["telVisible"] and row["inlineActionBtns"] == 0, f"[{vw}x{vh} {theme}] row clutter: {row}"

                        await call("Runtime.evaluate", {
                            "expression": "document.querySelector('[data-action=\"bulk-select-none\"]')?.click();",
                        })

                menu_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const chat = document.querySelector('[data-agent-id="chat"]');
                        chat.querySelector('[data-action="agent-more"]').click();
                        const menu = chat.querySelector('[data-am-more-menu]');
                        const items = Array.from(menu.querySelectorAll('button')).map(b => ({
                          action: b.getAttribute('data-action'),
                          text: (b.textContent || '').trim(),
                          visible: b.offsetParent !== null,
                        }));
                        chat.querySelector('[data-action="agent-more"]').click();
                        return { isOpen: menu.classList.contains('is-open'), items };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                actions = [it["action"] for it in menu_res["items"]]
                assert "start-agent" in actions and "stop-agent" in actions and "interrupt-agent" in actions and "delete-agent" in actions, menu_res

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"chat\"] .imp-row-trigger').click()",
                })
                await asyncio.sleep(0.15)
                det_txt = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-pane-kind=\"agent-detail\"]')?.innerText || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "chat" in det_txt and "pool-slot4-shared-xhigh" in det_txt, det_txt
                chat_seen = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-agent-id=\"chat\"] [data-am-seen]')?.textContent || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert chat_seen.startswith("seen ") and "never" not in chat_seen.lower(), chat_seen
                assert "never" not in det_txt.lower(), det_txt

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn agent_manager_store_scoped_usage_and_honest_window_cdp() {
    use impromptu_telemetry::{append_usage_batch, UsageRecord};

    let (u, _, _store) = Ui::start_seeded(
        "agent_usage_scope_cdp.db",
        |store, store_path| {
            seed_observatory_agents_and_models(store, store_path);
            upsert_agent(
                store,
                "worker-stale",
                "worker",
                None,
                Some(json!({ "model": "pro-model", "recent_429_count": 1 })),
                Some(json!({ "status": "idle" })),
            );
            let caller = Caller::new("test-seed");
            let now_ms = store.now_ms();
            let min_recent = ((now_ms - 5 * 60_000) / 60_000) * 60_000;
            let min_stale = ((now_ms - 2 * 60 * 60_000) / 60_000) * 60_000;

            append_usage_batch(
                store,
                &caller,
                &[
                    // Stale 2h-old store-native usage on worker-stale (7 req, 89.1K tok, 0 in last 15m).
                    UsageRecord {
                        id: "live:w_stale:1".into(),
                        ts_ms: min_stale + 10_000,
                        agent_id: "worker-stale".into(),
                        provider: "provider-a".into(),
                        endpoint: "primary:bucket-low".into(),
                        model: "pro-model".into(),
                        requests: 7,
                        tokens_in: 80_000,
                        tokens_out: 9_142,
                        source: "live".into(),
                        ..Default::default()
                    },
                    // Recent 5m-old store-native usage on lead (3 req, 4.5K tok -> 300 tok/m over 15m).
                    UsageRecord {
                        id: "live:lead:recent".into(),
                        ts_ms: min_recent + 5_000,
                        agent_id: "lead".into(),
                        provider: "provider-a".into(),
                        endpoint: "primary:bucket-healthy".into(),
                        model: "alpha-flash".into(),
                        requests: 3,
                        tokens_in: 3_000,
                        tokens_out: 1_500,
                        source: "live".into(),
                        ..Default::default()
                    },
                    // External swarm collector_1m collision on unused worker2 (179 req, 67.26M tok).
                    UsageRecord {
                        id: format!("collector_1m:{min_recent}:worker2:ext"),
                        ts_ms: min_recent,
                        agent_id: "worker2".into(),
                        provider: "provider-a".into(),
                        endpoint: "primary:bucket-healthy".into(),
                        model: "alpha-flash".into(),
                        requests: 179,
                        tokens_in: 66_000_000,
                        tokens_out: 1_260_000,
                        source: "collector_1m".into(),
                        ..Default::default()
                    },
                ],
            )
            .unwrap();
        },
        |mut c| {
            c.poll_ms = 25;
            common::with_tape_plugin(c)
        },
    )
    .await;
    let port = u.addr.port();

    let py = r#"
import asyncio, json, os, pathlib, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
scratch_base = pathlib.Path(os.environ.get("SWARM_TMP_ROOT") or tempfile.gettempdir())
scratch_base.mkdir(parents=True, exist_ok=True)

with tempfile.TemporaryDirectory(dir=str(scratch_base), ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,800", base_url],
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
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                hydrated = False
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP?.state?.()?.agents?.length >= 3 && window.TMUX_RUN_CMD)",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        hydrated = True
                        break
                    await asyncio.sleep(0.1)
                assert hydrated, "UI failed to hydrate"

                await call("Runtime.evaluate", {
                    "expression": "window.TMUX_RUN_CMD({ cmd: 'new-window', name: 'AgentsUsage', pane_kind: 'agent-manager', pane_title: 'Agents' })",
                    "awaitPromise": True,
                })
                await call("Runtime.evaluate", {
                    "expression": "window.TMUX_RUN_CMD({ cmd: 'split-window', dir: 'horizontal', ratio: 0.5, pane_kind: 'agent-detail', pane_title: 'Agent Detail' })",
                    "awaitPromise": True,
                })

                ready = False
                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-agent-id=\"worker2\"] .imp-row-trigger') && document.querySelector('[data-pane-kind=\"agent-detail\"] [data-agent-detail-wrap]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        ready = True
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Agent Manager and Agent Detail did not mount"

                async def select_detail(aid):
                    await call("Runtime.evaluate", {
                        "expression": f"document.querySelector('[data-agent-id=\"{aid}\"] .imp-row-trigger').click()"
                    })
                    for _ in range(30):
                        r = await call("Runtime.evaluate", {
                            "expression": f"document.querySelector('[data-pane-kind=\"agent-detail\"] strong')?.textContent?.trim() === '{aid}'",
                            "returnByValue": True,
                        })
                        if r["result"]["value"]:
                            break
                        await asyncio.sleep(0.05)
                    assert r["result"]["value"], f"Agent Detail did not switch to {aid}"
                    return (await call("Runtime.evaluate", {
                        "expression": "[...document.querySelectorAll('[data-pane-kind=\"agent-detail\"] .imp-kv-val')].map(e => e.textContent.trim())",
                        "returnByValue": True,
                    }))["result"]["value"]

                w2_detail = await select_detail("worker2")
                w_stale_detail = await select_detail("worker-stale")
                lead_detail = await select_detail("lead")

                chk = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pills = id => [...document.querySelectorAll(`[data-agent-id="${id}"] [data-am-telemetry] .mp-pill`)].map(e => e.textContent.trim());
                        return {
                            wStalePills: pills('worker-stale'),
                            w2Pills: pills('worker2'),
                            allZero: [...document.querySelectorAll('.mp-pill')].filter(p => p.textContent?.trim() === '0 req · 0 tok/m').length,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]

                # worker2 must have 0 usage pills (external collector_1m excluded) and 0 req (24h) in Agent Detail.
                assert not any("req" in p for p in chk["w2Pills"]), chk
                assert any("0 req (24h)" in v for v in w2_detail), w2_detail
                # worker-stale (attention row + Agent Detail) must label 24h cumulative tokens without fake tok/m burn rate.
                assert any(p.startswith("24h: 7 req") and "tok/m" not in p for p in chk["wStalePills"]), chk
                assert any("24h: 7 req" in v and "tok/m" not in v for v in w_stale_detail), w_stale_detail
                # lead (recent 5m ago) must label 15m active rate in Agent Detail.
                assert any("15m: 3 req · 300 tok/m" in v for v in lead_detail), lead_detail
                assert chk["allZero"] == 0, chk

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
/// Regression test for `task-4546`:
/// 1. `<imp-feed-composer>` (`createFeedComposer`) powers Slack Channel Feed, Discussion
///    (`conversation`), and merged `Agent Detail`.
/// 2. Default `Agents` window retires the separate `trajectory` pane/tab and embeds the live
///    `<imp-feed>` trajectory directly inside `Agent Detail` between the compact header and the
///    bottom-docked rich `Steer` `<imp-composer>` on both desktop (`1440x900`) and mobile
///    (`443x511`).
#[tokio::test]
async fn agent_detail_merged_trajectory_and_shared_feed_composer_cdp() {
    let (u, db_path, _store) =
        Ui::start_seeded("agent_detail_merged_cdp.db", seed_observatory_agents_and_models, |mut c| {
            c.poll_ms = 25;
            common::with_builtin_tape_plugin(c)
        })
        .await;
    let tdb = TraceDb::open(traces_db_path_for_store(&db_path)).unwrap();
    tdb.append(
        "worker1",
        3,
        0,
        "model.reply",
        json!({"text": "Merged live trajectory stream inside Agent Detail!"}),
    )
    .unwrap();
    drop(tdb);
    let port = u.addr.port();

    let py = r#"
import asyncio, json, os, socket, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base = sys.argv[1]
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    cdp_port = s.getsockname()[1]

tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="imp_fc_", dir=tmp_root, ignore_cleanup_errors=True) as user_dir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            f"--remote-debugging-port={cdp_port}",
            f"--user-data-dir={user_dir}",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=1) as r:
                    tabs = json.loads(r.read())
                if tabs:
                    ws_url = tabs[0]["webSocketDebuggerUrl"]
                    break
            except Exception:
                time.sleep(0.1)
        assert ws_url, "Chrome CDP did not start"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": f"{base}/"})

                # 1. Slack Channel Feed mounts <imp-feed-composer>
                for _ in range(60):
                    ok = await ev("Boolean(document.querySelector('[data-pane-kind=\"channel-feed\"] imp-feed-composer'))")
                    if ok:
                        break
                    await asyncio.sleep(0.1)
                assert ok, "Slack Channel Feed missing <imp-feed-composer>"

                # 2. Project Work -> Discussion mounts <imp-feed-composer>
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent||'').includes('Project Work'))?.click()")
                for _ in range(50):
                    conv_ok = await ev("Boolean(document.querySelector('[data-pane-kind=\"conversation\"] imp-feed-composer imp-feed.w-conv-feed') && document.querySelector('[data-pane-kind=\"conversation\"] imp-feed-composer imp-composer.is-rich'))")
                    if conv_ok:
                        break
                    await asyncio.sleep(0.1)
                assert conv_ok, "Discussion (conversation) missing <imp-feed-composer> + <imp-feed> + rich <imp-composer>"

                # 3. Agents window has NO separate trajectory pane; Agent Detail mounts merged trajectory + pinned rich Steer composer
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent||'').includes('Agents'))?.click()")
                for _ in range(50):
                    ad_ready = await ev("Boolean(document.querySelector('[data-pane-kind=\"agent-detail\"] imp-feed-composer imp-feed.ad-traj-feed'))")
                    if ad_ready:
                        break
                    await asyncio.sleep(0.1)
                assert ad_ready, "Agent Detail missing merged <imp-feed-composer> + <imp-feed.ad-traj-feed>"

                # Select worker1 and confirm its live trace entry renders inside Agent Detail's trajectory feed
                await ev("document.querySelector('[data-pane-kind=\"agent-manager\"] [data-agent-id=\"worker1\"] .imp-row-trigger, [data-pane-kind=\"agent-manager\"] [data-agent-id=\"worker1\"]')?.click()")
                traj_text = ""
                for _ in range(50):
                    traj_text = await ev("document.querySelector('[data-pane-kind=\"agent-detail\"] imp-feed.ad-traj-feed')?.innerText || ''") or ""
                    if "Merged live trajectory stream inside Agent Detail!" in traj_text:
                        break
                    await asyncio.sleep(0.1)
                assert "Merged live trajectory stream inside Agent Detail!" in traj_text, f"Trajectory entry not rendered in Agent Detail: {traj_text!r}"

                desk = await ev("""(() => {
                    const panes = Array.from(document.querySelectorAll('.pane')).map(p => p.getAttribute('data-pane-kind'));
                    const ad = document.querySelector('[data-pane-kind="agent-detail"]');
                    const fc = ad.querySelector('imp-feed-composer');
                    const hdr = ad.querySelector('[data-agent-detail-header]').getBoundingClientRect();
                    const body = fc.querySelector('.imp-feed-composer-body').getBoundingClientRect();
                    const dock = fc.querySelector('.imp-feed-composer-dock').getBoundingClientRect();
                    const paneBody = ad.querySelector('.pane-body').getBoundingClientRect();
                    return {
                        panes,
                        hasTrajectoryPane: panes.includes('trajectory'),
                        hasRichSteer: Boolean(fc.querySelector('imp-composer.is-rich')),
                        hdrBottom: hdr.bottom,
                        bodyTop: body.top,
                        bodyBottom: body.bottom,
                        bodyH: body.height,
                        dockTop: dock.top,
                        dockBottom: dock.bottom,
                        paneBottom: paneBody.bottom,
                    };
                })()""")
                assert not desk["hasTrajectoryPane"], f"Separate trajectory pane still present: {desk}"
                assert desk["hasRichSteer"], f"Rich steer composer missing: {desk}"
                assert desk["hdrBottom"] <= desk["bodyTop"] + 2, f"Header overlaps trajectory feed: {desk}"
                assert desk["bodyBottom"] <= desk["dockTop"] + 2, f"Trajectory feed overlaps steer dock: {desk}"
                assert desk["bodyH"] >= 200, f"Trajectory feed did not expand to fill vertical space: {desk}"
                assert 0 <= desk["paneBottom"] - desk["dockBottom"] <= 24, f"Steer composer not pinned to bottom of Agent Detail: {desk}"

                # 4. Mobile 443x511 layout check: Agent Detail keeps header -> scrollable trajectory -> pinned bottom mobile omnibox
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await asyncio.sleep(0.4)
                await ev("Array.from(document.querySelectorAll('button')).find(b => (b.textContent||'').trim() === 'Agent Detail')?.click()")
                await asyncio.sleep(0.4)
                mob = await ev("""(() => {
                    const ad = document.querySelector('[data-pane-kind="agent-detail"]');
                    const fc = ad.querySelector('imp-feed-composer');
                    const hdr = ad.querySelector('[data-agent-detail-header]').getBoundingClientRect();
                    const body = fc.querySelector('.imp-feed-composer-body').getBoundingClientRect();
                    const dock = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]').getBoundingClientRect();
                    const app = document.querySelector('.app').getBoundingClientRect();
                    const tabTexts = Array.from(document.querySelectorAll('button')).map(b => (b.textContent||'').trim());
                    return {
                        hasTrajectoryTab: tabTexts.includes('Trajectory'),
                        hdrBottom: hdr.bottom,
                        bodyTop: body.top,
                        bodyBottom: body.bottom,
                        bodyH: body.height,
                        dockTop: dock.top,
                        dockBottom: dock.bottom,
                        appBottom: app.bottom,
                    };
                })()""")
                assert not mob["hasTrajectoryTab"], f"Mobile still shows Trajectory tab: {mob}"
                assert mob["hdrBottom"] <= mob["bodyTop"] + 2 and mob["bodyBottom"] <= mob["dockTop"] + 2, mob
                assert mob["bodyH"] >= 80, f"Mobile trajectory feed too cramped: {mob}"
                assert 10 <= mob["appBottom"] - mob["dockBottom"] <= 24, f"Mobile steer dock not pinned to bottom: {mob}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"#;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

/// Regression test for `task-5502`: verifies Agents window responsive layout
/// across Tablet (768x1024), Mobile (390x844, 443x511), and Desktop (1440x900),
/// ensuring zero clipped headers/pickers, visible quota pills, compact wrapped
/// rows on <= 390px panes, zero horizontal overflow, and fast window switching.
#[tokio::test]
async fn agents_responsive_tablet_mobile_and_switch_budget_cdp() {
    if !require_chrome_or_skip("agent_manager_test::responsive_tablet_mobile") {
        return;
    }

    let (u, _db_path, _store) = Ui::start_seeded(
        "agents_responsive_5502.db",
        |s, dir| {
            seed_observatory_agents_and_models(s, dir);
            upsert_agent(
                s,
                "worker_long_handle_1",
                "worker",
                Some("task-99"),
                Some(json!({"model": "alpha-flash"})),
                Some(json!({"runtime_model": "alpha-flash"})),
            );
            upsert_agent(
                s,
                "reviewer_primary_1",
                "reviewer",
                None,
                Some(json!({"model": "alpha-pro"})),
                Some(json!({"runtime_model": "alpha-pro"})),
            );
        },
        |mut c| {
            c.poll_ms = 25;
            common::with_builtin_tape_plugin(c)
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let port = u.addr.port();
    let py = r##"
import asyncio, base64, json, os, socket, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
chrome_bin = os.environ.get("CHROME_BIN", "/usr/bin/google-chrome")
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    cdp_port = s.getsockname()[1]

tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="imp_am5502_", dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
            f"--remote-debugging-port={cdp_port}", f"--user-data-dir={prof}", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=1) as r:
                    tabs = json.loads(r.read())
                if tabs:
                    ws_url = tabs[0]["webSocketDebuggerUrl"]
                    break
            except Exception:
                time.sleep(0.1)
        assert ws_url, "Chrome CDP did not start"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(r["exceptionDetails"])
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": f"{base_url}/"})
                for _ in range(60):
                    ok = await ev("Boolean(document.querySelector('.w-win-tab'))")
                    if ok:
                        break
                    await asyncio.sleep(0.1)
                assert ok, "Workspace tabs never rendered"
                await asyncio.sleep(0.4)

                # Switch from default active window (Slack) to Agents while sampling rAF deltas.
                sw = await ev("""(async () => {
                    const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(el => (el.textContent || '').toLowerCase().includes('agents'));
                    if (!tab) return { error: 'no agents tab' };
                    let last = performance.now();
                    let maxDt = 0;
                    let running = true;
                    const tick = (now) => {
                        const dt = now - last;
                        if (dt > maxDt) maxDt = dt;
                        last = now;
                        if (running) requestAnimationFrame(tick);
                    };
                    requestAnimationFrame(tick);
                    await new Promise(r => requestAnimationFrame(r));
                    const t0 = performance.now();
                    tab.click();
                    const syncClickMs = performance.now() - t0;
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const afterTwoRafMs = performance.now() - t0;
                    await new Promise(r => setTimeout(r, 350));
                    running = false;
                    return { syncClickMs, afterTwoRafMs, maxDt };
                })()""")
                assert "error" not in sw, f"Missing Agents tab: {sw}"
                print("SWITCH_TIMING:", json.dumps(sw))
                assert sw["syncClickMs"] < 50.0, f"Synchronous click render too slow: {sw}"
                assert sw["afterTwoRafMs"] < 100.0, f"Window switch two-rAF settle too slow: {sw}"
                assert sw["maxDt"] <= 68.0, f"rAF frame stall during window switch to Agents: {sw}"

                # 1. Tablet 768x1024 inspection in BOTH dark and light themes
                for theme in ("dark", "light"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.2)
                    if shot_dir:
                        shot = await call("Page.captureScreenshot", {"format": "png"})
                        with open(os.path.join(shot_dir, f"tablet_{theme}_agents_5502.png"), "wb") as fh:
                            fh.write(base64.b64decode(shot["data"]))
                    tab768 = await ev("""(() => {
                        const docOverflow = document.documentElement.scrollWidth - window.innerWidth;
                        const amPane = document.querySelector('.pane[data-pane-kind="agent-manager"], .pane[data-pane-kind="agents"]');
                        const hdr = amPane.querySelector(':scope > .pane-hdr');
                        const prevChrome = amPane.getAttribute('data-chrome');
                        if (prevChrome === 'window' || prevChrome === 'none') amPane.setAttribute('data-chrome', 'pane');
                        const hdrRect = hdr.getBoundingClientRect();
                        const titleEl = hdr.querySelector('.pane-title');
                        const titleRect = titleEl.getBoundingClientRect();
                        const acts = hdr.querySelector('.pane-hdr-actions');
                        const actsRect = acts.getBoundingClientRect();
                        const visActBtns = Array.from(acts.querySelectorAll('button')).filter(b => getComputedStyle(b).display !== 'none');
                        const hdrBtnOverflow = visActBtns.some(b => b.getBoundingClientRect().right > hdrRect.right + 1);
                        const titleUntruncated = titleRect.width > 40 && titleRect.right <= actsRect.left + 1 && titleEl.scrollWidth <= titleEl.clientWidth + 1;
                        const titleW = titleRect.width, titleSW = titleEl.scrollWidth, titleCW = titleEl.clientWidth;
                        if (prevChrome) amPane.setAttribute('data-chrome', prevChrome);
                        const rows = Array.from(amPane.querySelectorAll('.am-agent-row'));
                        const rowStats = rows.map(row => {
                            const rr = row.getBoundingClientRect();
                            const topRect = row.querySelector('.imp-row-top')?.getBoundingClientRect();
                            const leadRect = row.querySelector('.am-row-lead')?.getBoundingClientRect();
                            const trig = row.querySelector('.imp-row-trigger')?.getBoundingClientRect();
                            const badges = row.querySelector('.am-row-badges')?.getBoundingClientRect();
                            const moreBtn = row.querySelector('.am-more-btn')?.getBoundingClientRect();
                            const sel = row.querySelector('.row-model-sel');
                            const sr = sel?.getBoundingClientRect();
                            const meta = sel?.querySelector('.mp-btn-meta')?.getBoundingClientRect();
                            const pills = Array.from(sel?.querySelectorAll('.mp-pill') || []).filter(p => getComputedStyle(p).display !== 'none' && p.getBoundingClientRect().width > 0);
                            const clippedPills = pills.filter(p => {
                                const pr = p.getBoundingClientRect();
                                return p.scrollWidth > p.clientWidth + 1 || (sr && (pr.right > sr.right + 1 || pr.left < sr.left - 1));
                            }).map(p => p.textContent);
                            return {
                                id: row.dataset.agentId,
                                h: rr.height,
                                topH: topRect ? topRect.height : rr.height,
                                overflowX: row.scrollWidth - row.clientWidth,
                                pickerW: sr ? sr.width : 0,
                                pickerRightOverflow: sr ? (sr.right - rr.right) : 0,
                                metaOverflow: (meta && sr) ? (meta.right - sr.right) : 0,
                                pillCount: pills.length,
                                pillTexts: pills.map(p => p.textContent),
                                clippedPills,
                                line1OrderOk: Boolean(leadRect && trig && moreBtn && leadRect.right <= trig.left + 2 && trig.right <= moreBtn.left + 2),
                                overlapTrigSel: Boolean(trig && sr && trig.bottom > sr.top + 2 && trig.right > sr.left + 2),
                                overlapBadgeSel: Boolean(badges && sr && badges.bottom > sr.top + 2 && badges.right > sr.left + 2),
                            };
                        });
                        const adPane = document.querySelector('.pane[data-pane-kind="agent-detail"]');
                        const adWrap = adPane?.querySelector('.ad-wrap');
                        const adBody = adPane?.querySelector('.pane-body');
                        return {
                            docOverflow,
                            amPaneW: amPane.getBoundingClientRect().width,
                            titleText: titleEl.textContent,
                            titleWidth: titleW,
                            titleScrollW: titleSW,
                            titleClientW: titleCW,
                            titleUntruncated,
                            hdrBtnOverflow,
                            rowCount: rows.length,
                            rowStats,
                            adOverflowX: adBody ? (adBody.scrollWidth - adBody.clientWidth) : 0,
                            adWrapOverflowX: adWrap ? (adWrap.scrollWidth - adWrap.clientWidth) : 0,
                        };
                    })()""")
                    print(f"TAB768_{theme}:", json.dumps(tab768))
                    assert tab768["docOverflow"] <= 1, f"Tablet 768 {theme} horizontal overflow: {tab768}"
                    assert tab768["titleUntruncated"], f"Tablet 768 {theme} Agent Manager title clipped/overlapping actions: {tab768}"
                    assert not tab768["hdrBtnOverflow"], f"Tablet 768 {theme} pane header action buttons overflow: {tab768}"
                    assert tab768["rowCount"] >= 2, f"Expected >= 2 rows ({theme}): {tab768}"
                    for rs in tab768["rowStats"]:
                        assert rs["overflowX"] <= 1, f"Row overflow at 768x1024 ({theme}): {rs}"
                        assert rs["topH"] <= 68, f"Row header/picker wrap too tall at 768x1024 ({theme}): {rs}"
                        assert rs["line1OrderOk"], f"Row line-1 order broken (lead->title->more) at 768x1024 ({theme}): {rs}"
                        assert rs["pickerW"] >= 150, f"Picker too narrow at 768x1024 ({theme}): {rs}"
                        assert rs["pillCount"] >= 1, f"Quota pill hidden at 768x1024 ({theme}): {rs}"
                        assert not rs["clippedPills"], f"Quota pills clipped at 768x1024 ({theme}): {rs}"
                        assert rs["metaOverflow"] <= 1, f"Picker pills clipped outside button at 768x1024 ({theme}): {rs}"
                        assert not rs["overlapTrigSel"] and not rs["overlapBadgeSel"], f"Row elements overlap at 768x1024 ({theme}): {rs}"
                    assert tab768["adOverflowX"] <= 1 and tab768["adWrapOverflowX"] <= 1, f"Agent Detail overflow at 768x1024 ({theme}): {tab768}"

                # 2. Mobile 390x844 and 443x511: visible quota pills, zero overlap, zero horizontal overflow
                for mw, mh in [(390, 844), (443, 511)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": mw, "height": mh, "deviceScaleFactor": 1, "mobile": True})
                    await asyncio.sleep(0.35)
                    await ev("Array.from(document.querySelectorAll('button')).find(b => (b.textContent || '').trim() === 'Agents')?.click()")
                    await asyncio.sleep(0.3)
                    mob = await ev("""(() => {
                        const docOverflow = document.documentElement.scrollWidth - window.innerWidth;
                        const rows = Array.from(document.querySelectorAll('.am-agent-row'));
                        const rowStats = rows.map(row => {
                            const rr = row.getBoundingClientRect();
                            const badges = row.querySelector('.am-row-badges')?.getBoundingClientRect();
                            const sel = row.querySelector('.row-model-sel');
                            const sr = sel?.getBoundingClientRect();
                            const meta = sel?.querySelector('.mp-btn-meta')?.getBoundingClientRect();
                            const pills = Array.from(sel?.querySelectorAll('.mp-pill') || []).filter(p => getComputedStyle(p).display !== 'none' && p.getBoundingClientRect().width > 0);
                            const clippedPills = pills.filter(p => {
                                const pr = p.getBoundingClientRect();
                                return p.scrollWidth > p.clientWidth + 1 || (sr && (pr.right > sr.right + 1 || pr.left < sr.left - 1));
                            }).map(p => p.textContent);
                            return {
                                id: row.dataset.agentId,
                                overflowX: row.scrollWidth - row.clientWidth,
                                pillCount: pills.length,
                                clippedPills,
                                metaOverflow: (meta && sr) ? (meta.right - sr.right) : 0,
                                overlapBadgeSel: Boolean(badges && sr && badges.bottom > sr.top + 2 && badges.right > sr.left + 2),
                            };
                        });
                        return { docOverflow, rowCount: rows.length, rowStats };
                    })()""")
                    assert mob["docOverflow"] <= 1, f"Mobile {mw}x{mh} overflow: {mob}"
                    assert mob["rowCount"] >= 2, f"Mobile {mw}x{mh} missing rows: {mob}"
                    for rs in mob["rowStats"]:
                        assert rs["overflowX"] <= 1, f"Mobile {mw}x{mh} row overflow: {rs}"
                        assert rs["pillCount"] >= 1, f"Mobile {mw}x{mh} quota pill hidden: {rs}"
                        assert not rs["clippedPills"], f"Mobile {mw}x{mh} quota pills clipped: {rs}"
                        assert rs["metaOverflow"] <= 1, f"Mobile {mw}x{mh} picker meta overflow: {rs}"
                        assert not rs["overlapBadgeSel"], f"Mobile {mw}x{mh} badge/picker overlap: {rs}"

                # 3. Desktop 1440x900: standard single-row layout preserved
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.35)
                desk = await ev("""(() => {
                    const rows = Array.from(document.querySelectorAll('.am-agent-row'));
                    return rows.map(row => ({
                        id: row.dataset.agentId,
                        topH: row.querySelector('.imp-row-top')?.getBoundingClientRect().height || row.getBoundingClientRect().height,
                        overflowX: row.scrollWidth - row.clientWidth,
                        pillCount: Array.from(row.querySelectorAll('.row-model-sel .mp-pill')).filter(p => getComputedStyle(p).display !== 'none' && p.getBoundingClientRect().width > 0).length,
                    }));
                })()""")
                assert len(desk) >= 2, desk
                for rs in desk:
                    assert rs["overflowX"] <= 1 and rs["topH"] <= 48 and rs["pillCount"] >= 1, f"Desktop row regression: {rs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"##;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script_exclusive(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

/// Regression guard (`task-5854`): switching to `Agents` and receiving live SSE ticks
/// must keep Cumulative Layout Shift (CLS) <= 0.010 (well under the 0.020 gate budget)
/// across desktop (dark/light) and mobile (dark).
#[tokio::test]
async fn agents_layout_stability_cls_cdp() {
    if !require_chrome_or_skip("agent_manager_test::agents_layout_stability_cls_cdp") {
        return;
    }

    let (u, _db_path, _store) = Ui::start_seeded(
        "agents_cls_5854.db",
        |s, dir| {
            seed_observatory_agents_and_models(s, dir);
            for i in 1..=6 {
                upsert_agent(
                    s,
                    &format!("worker_cls_{i}"),
                    "worker",
                    Some("task-1"),
                    Some(json!({"model": "alpha-flash"})),
                    Some(json!({"runtime_model": "alpha-flash"})),
                );
            }
        },
        |mut c| {
            c.poll_ms = 25;
            common::with_builtin_tape_plugin(c)
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let port = u.addr.port();
    let py = r##"
import asyncio, json, os, socket, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
chrome_bin = os.environ.get("CHROME_BIN", "/usr/bin/google-chrome")
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    cdp_port = s.getsockname()[1]

tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="imp_am5854_", dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
            f"--remote-debugging-port={cdp_port}", f"--user-data-dir={prof}", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=1) as r:
                    tabs = json.loads(r.read())
                if tabs:
                    ws_url = tabs[0]["webSocketDebuggerUrl"]
                    break
            except Exception:
                time.sleep(0.1)
        assert ws_url, "Chrome CDP did not start"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(r["exceptionDetails"])
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")

                for name, w, h, mob, theme in [
                    ("desktop_dark", 1440, 900, False, "dark"),
                    ("desktop_light", 1440, 900, False, "light"),
                    ("mobile_dark", 390, 844, True, "dark"),
                ]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": w,
                        "height": h,
                        "deviceScaleFactor": 2 if mob else 1,
                        "mobile": mob,
                    })
                    await call("Page.navigate", {"url": f"{base_url}/?theme={theme}"})
                    ok = False
                    for _ in range(60):
                        ok = await ev("Boolean(window.IMP && window.IMP.state && (window.IMP.state().agents || []).length >= 6 && document.querySelector('.w-win-tab'))")
                        if ok:
                            break
                        await asyncio.sleep(0.1)
                    assert ok, f"Workspace never hydrated on {name}"
                    await asyncio.sleep(0.35)

                    await ev("""(() => {
                        window.__cls5854 = [];
                        window.__clsObs5854?.disconnect();
                        window.__clsObs5854 = new PerformanceObserver((list) => {
                            for (const e of list.getEntries()) {
                                if (e.hadRecentInput) continue;
                                window.__cls5854.push({
                                    value: e.value,
                                    sources: (e.sources || []).map(s => ({
                                        tag: s.node ? (s.node.tagName + "#" + (s.node.id||"") + "." + (s.node.className||"")) : null,
                                        prev: s.previousRect ? [s.previousRect.y, s.previousRect.height] : null,
                                        curr: s.currentRect ? [s.currentRect.y, s.currentRect.height] : null,
                                    }))
                                });
                            }
                        });
                        window.__clsObs5854.observe({type: "layout-shift", buffered: false});
                        const tab = Array.from(document.querySelectorAll('.w-win-tab, button')).find(x => (x.textContent || '').trim() === 'Agents');
                        if (!tab) throw new Error('Missing Agents tab');
                        tab.click();
                    })()""")

                    has_rows = False
                    for _ in range(40):
                        has_rows = await ev("document.querySelectorAll('.am-agent-row').length >= 6")
                        if has_rows:
                            break
                        await asyncio.sleep(0.1)
                    assert has_rows, f"Agent rows did not render on {name}"
                    await asyncio.sleep(0.4)

                    await ev("""(async () => {
                        await fetch('/api/node', {
                            method: 'POST',
                            headers: { 'content-type': 'application/json' },
                            body: JSON.stringify({ id: 'ui_tmux_state_default', tags: ['ui_tmux_state'], body: { ping: Date.now() } }),
                        });
                    })()""")
                    await asyncio.sleep(0.5)

                    stats = await ev("""(() => {
                        window.__clsObs5854?.disconnect();
                        const entries = window.__cls5854 || [];
                        const cls = entries.reduce((a, b) => a + b.value, 0);
                        const trajBar = document.querySelector('.ad-traj-bar');
                        return {
                            cls,
                            entries,
                            rows: document.querySelectorAll('.am-agent-row').length,
                            trajH: trajBar ? trajBar.getBoundingClientRect().height : 0,
                        };
                    })()""")
                    print(f"CLS_CHECK {name}: cls={stats['cls']:.6f} rows={stats['rows']} trajH={stats['trajH']}")
                    assert stats["cls"] <= 0.010, f"CLS exceeded 0.010 on {name}: {stats}"
                    if not mob:
                        assert stats["trajH"] >= 30.0, f"Expected reserved traj bar height on {name}: {stats}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"##;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script(py, &[&base]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn agents_row_pulldown_speed_and_anchoring_cdp() {
    if !require_chrome_or_skip("agent_manager_test::agents_row_pulldown_speed_and_anchoring_cdp") {
        return;
    }

    let (u, _db_path, _store) = Ui::start_seeded(
        "agents_pulldown_5882.db",
        |s, dir| {
            seed_observatory_agents_and_models(s, dir);
            let caller = Caller::new("test-seed");
            let now_ms = s.now_ms();
            let mut extra_models = Vec::new();
            for i in 0..260 {
                extra_models.push(model_from_json(&json!({
                    "slug": format!("extra-model-{i:03}"),
                    "provider": if i % 2 == 0 { "cloud_a" } else { "vertex" },
                    "surface": "prod",
                    "bucket_key": if i % 3 == 0 { "primary:bucket-healthy" } else { "primary:bucket-unlimited" },
                    "available": true,
                    "status": "live",
                    "cost_summary": "1.0 in / 2.0 out"
                })).unwrap());
            }
            upsert_models_for_provider(s, &caller, "extra", &extra_models, now_ms).unwrap();

            for i in 1..=10 {
                upsert_agent(
                    s,
                    &format!("worker_scroll_{i:02}"),
                    if i <= 3 { "worker" } else { "reviewer" },
                    Some("task-5882"),
                    Some(json!({"model": "alpha-flash"})),
                    Some(json!({"runtime_model": "alpha-flash"})),
                );
            }
        },
        |mut c| {
            c.poll_ms = 25;
            common::with_builtin_tape_plugin(c)
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let port = u.addr.port();
    let py = r##"
import asyncio, base64, json, os, socket, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
chrome_bin = os.environ.get("CHROME_BIN", "/usr/bin/google-chrome")
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
with socket.socket() as s:
    s.bind(("127.0.0.1", 0))
    cdp_port = s.getsockname()[1]

tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(prefix="imp_am5882_", dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
            f"--remote-debugging-port={cdp_port}", f"--user-data-dir={prof}", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(60):
            try:
                with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=1) as r:
                    tabs = json.loads(r.read())
                if tabs:
                    ws_url = tabs[0]["webSocketDebuggerUrl"]
                    break
            except Exception:
                time.sleep(0.1)
        assert ws_url, "Chrome CDP did not start"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(r["exceptionDetails"])
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")

                for label, vw, vh, mob in [
                    ("mobile_443", 443, 511, True),
                    ("mobile_390", 390, 844, True),
                    ("desktop_1440", 1440, 900, False),
                ]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 2 if mob else 1, "mobile": mob,
                    })
                    await call("Page.navigate", {"url": f"{base_url}/?theme=light"})
                    for _ in range(60):
                        ok = await ev("Boolean(window.IMP?.state?.()?.agents?.length >= 10 && document.querySelector('.w-win-tab'))")
                        if ok:
                            break
                        await asyncio.sleep(0.1)
                    assert ok, f"Hydration failed on {label}"
                    await asyncio.sleep(0.25)

                    await ev("""(() => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => (x.textContent || '').includes('Agents'));
                        if (!tab) throw new Error('Missing Agents tab');
                        tab.click();
                    })()""")
                    for _ in range(40):
                        has_rows = await ev("document.querySelectorAll('.am-agent-row [data-action=\"agent-more\"]').length >= 10")
                        if has_rows:
                            break
                        await asyncio.sleep(0.05)
                    assert has_rows, f"Rows missing on {label}"
                    await asyncio.sleep(0.25)

                    await ev("""(() => {
                        window.__amClsEntries = [];
                        new PerformanceObserver((list) => {
                            for (const e of list.getEntries()) {
                                if (!e.hadRecentInput) window.__amClsEntries.push(e.value);
                            }
                        }).observe({ type: 'layout-shift', buffered: false });
                    })()""")

                    # Measure at scrollTop=0 AND scrolled
                    for scroll_y in [0, 180]:
                        await ev(f"""(() => {{
                            const pb = document.querySelector('[data-widget="agent-manager"]')?.closest('.pane-body');
                            if (pb) pb.scrollTop = {scroll_y};
                        }})()""")
                        await asyncio.sleep(0.05)

                        probe = await ev("""(async () => {
                            const pb = document.querySelector('[data-widget="agent-manager"]')?.closest('.pane-body');
                            const rows = Array.from(document.querySelectorAll('[data-widget="agent-manager"] .am-agent-row'));
                            const targetRow = rows.find(r => {
                                const rr = r.getBoundingClientRect();
                                return rr.top >= 110 && rr.bottom <= window.innerHeight - 120;
                            }) || rows[0];
                            const moreBtn = targetRow.querySelector('[data-action="agent-more"]');
                            const menu = targetRow.querySelector('[data-am-more-menu]');

                            const t0 = performance.now();
                            moreBtn.click();
                            const clickMs = performance.now() - t0;
                            await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                            const twoRafMs = performance.now() - t0;

                            const br = moreBtn.getBoundingClientRect();
                            const mr = menu.getBoundingClientRect();
                            const flipY = menu.dataset.flipY || '';
                            const menuClassAt2Raf = menu.className;
                            const menuHiddenAt2Raf = menu.hidden;
                            await new Promise(r => setTimeout(r, 90));
                            const opacityAt90ms = getComputedStyle(menu).opacity;

                            const omni = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]');
                            const omniTop = (omni && !omni.hasAttribute('hidden') && getComputedStyle(omni).display !== 'none')
                                ? omni.getBoundingClientRect().top
                                : window.innerHeight;

                            const selBtn = targetRow.querySelector('[data-action="open-model-picker"]');
                            moreBtn.click();
                            await new Promise(r => setTimeout(r, 90));

                            const mp0 = performance.now();
                            selBtn.click();
                            const mpClickMs = performance.now() - mp0;
                            await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                            const mpTwoRafMs = performance.now() - mp0;
                            const mpPop = document.getElementById('modelPickerPopover');
                            const mpr = mpPop ? mpPop.getBoundingClientRect() : null;
                            const sbr = selBtn.getBoundingClientRect();
                            const mpCount = mpPop ? mpPop.querySelectorAll('.mp-item').length : 0;
                            document.getElementById('modelPickerBackdrop')?.click();
                            await new Promise(r => setTimeout(r, 120));

                            const clsTotal = (window.__amClsEntries || []).reduce((s, v) => s + v, 0);

                            return {
                                agentId: targetRow.dataset.agentId,
                                vw: window.innerWidth,
                                vh: window.innerHeight,
                                omniTop,
                                scrollTop: pb ? pb.scrollTop : -1,
                                btnTop: br.top,
                                btnBottom: br.bottom,
                                menuTop: mr.top,
                                menuBottom: mr.bottom,
                                menuLeft: mr.left,
                                menuRight: mr.right,
                                flipY,
                                menuClassAt2Raf,
                                menuHiddenAt2Raf,
                                opacityAt90ms,
                                clickMs,
                                twoRafMs,
                                mpClickMs,
                                mpTwoRafMs,
                                mpCount,
                                selBtnBottom: sbr.bottom,
                                mpTop: mpr ? mpr.top : null,
                                mpBottom: mpr ? mpr.bottom : null,
                                mpLeft: mpr ? mpr.left : null,
                                mpRight: mpr ? mpr.right : null,
                                clsTotal,
                            };
                        })()""")
                        assert probe["menuHiddenAt2Raf"] is False and "is-open" in probe["menuClassAt2Raf"], (label, scroll_y, probe)
                        assert probe["opacityAt90ms"] == "1", (label, scroll_y, probe)
                        assert probe["clickMs"] < 50.0, (label, scroll_y, probe)
                        assert probe["menuTop"] >= 4.0 and probe["menuBottom"] <= probe["vh"] - 4.0, (label, scroll_y, probe)
                        assert probe["menuLeft"] >= 4.0 and probe["menuRight"] <= probe["vw"] - 4.0, (label, scroll_y, probe)
                        if mob:
                            assert probe["menuBottom"] <= probe["omniTop"] - 4.0, (label, scroll_y, probe)
                        if probe["flipY"] == "up":
                            gap = probe["btnTop"] - probe["menuBottom"]
                            assert -2.0 <= gap <= 12.0, (label, scroll_y, gap, probe)
                        else:
                            gap = probe["menuTop"] - probe["btnBottom"]
                            assert -2.0 <= gap <= 12.0, (label, scroll_y, gap, probe)

                        assert probe["mpCount"] >= 260, (label, scroll_y, probe)
                        assert probe["mpClickMs"] < (140.0 if scroll_y == 0 else 80.0), (label, scroll_y, probe)
                        assert probe["mpTop"] is not None, (label, scroll_y, probe)
                        assert probe["mpTop"] >= 4.0 and probe["mpBottom"] <= probe["vh"] - 4.0, (label, scroll_y, probe)
                        assert probe["mpLeft"] >= 4.0 and probe["mpRight"] <= probe["vw"] - 4.0, (label, scroll_y, probe)
                        if not mob:
                            assert abs(probe["mpTop"] - probe["selBtnBottom"]) <= 16.0 or probe["mpBottom"] <= probe["btnTop"] + 16.0, (label, scroll_y, probe)
                        assert probe["clsTotal"] == 0, (label, scroll_y, probe)

                        if shot_dir and label == "mobile_443" and scroll_y == 0:
                            await ev("document.querySelector('[data-widget=\"agent-manager\"] .am-agent-row [data-action=\"agent-more\"]').click()")
                            await asyncio.sleep(0.15)
                            shot = await call("Page.captureScreenshot", {"format": "png"})
                            with open(os.path.join(shot_dir, f"pulldown_{label}.png"), "wb") as f:
                                f.write(base64.b64decode(shot["data"]))
                            await ev("document.querySelector('[data-widget=\"agent-manager\"] .am-agent-row [data-action=\"agent-more\"]').click()")
                            await asyncio.sleep(0.15)

                    # Cache edge-case regressions:
                    # (1) Scroll preservation across refresh()
                    # (2) Single CURRENT pill after filter-detach -> close -> reopen on another model
                    cache_reg = await ev("""(async () => {
                        const rowPro = document.querySelector('[data-widget="agent-manager"] .am-agent-row[data-agent-id="worker1"] [data-action="open-model-picker"]');
                        const rowFlash = document.querySelector('[data-widget="agent-manager"] .am-agent-row[data-agent-id="lead"] [data-action="open-model-picker"]');
                        rowPro.click();
                        const search = document.getElementById('modelPickerSearch');
                        search.value = 'extra';
                        search.dispatchEvent(new Event('input', { bubbles: true }));
                        document.getElementById('modelPickerBackdrop').click();
                        await new Promise(r => setTimeout(r, 120));

                        rowFlash.click();
                        const currentSlugs = Array.from(document.querySelectorAll('#modelPickerList .mp-item-row'))
                            .filter(r => Array.from(r.querySelectorAll('.mp-pill')).some(p => (p.textContent || '').trim() === 'CURRENT'))
                            .map(r => r.querySelector('.mp-item')?.dataset?.mpSlug || '');

                        const listEl = document.getElementById('modelPickerList');
                        listEl.scrollTop = 240;
                        const beforeRefreshScroll = listEl.scrollTop;
                        window.IMP_MODEL_PICKER?.refresh?.();
                        const afterRefreshScroll = listEl.scrollTop;
                        document.getElementById('modelPickerBackdrop').click();
                        await new Promise(r => setTimeout(r, 120));
                        return { currentSlugs, beforeRefreshScroll, afterRefreshScroll };
                    })()""")
                    assert cache_reg["currentSlugs"] == ["alpha-flash"], (label, cache_reg)
                    assert cache_reg["beforeRefreshScroll"] >= 200 and cache_reg["afterRefreshScroll"] == cache_reg["beforeRefreshScroll"], (label, cache_reg)

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"##;

    let base = format!("http://127.0.0.1:{port}");
    let Some(out) = run_cdp_python_script_exclusive(py, &[&base]).await else {
        u.end().await;
        return;
    };
    println!("STDOUT:\n{}", String::from_utf8_lossy(&out.stdout));
    assert!(
        out.status.success(),
        "CDP failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
