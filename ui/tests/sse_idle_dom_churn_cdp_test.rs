//! Chrome CDP regression test for `sse-idle-dom-churn` (`task-4886`).
//!
//! Verifies that across `Impromptu`, `Project Work`, `Models`, and `Usage`:
//! 1. During a 900ms idle SSE window right after tab activation (which triggers
//!    `TmuxStatePersister` `ui_tmux_state_default` store writes and SSE ticks),
//!    `#stage` records `< 5` DOM mutations (target `0`).
//! 2. When an explicit live `/api/state` refresh and `TMUX_RERENDER()` run on
//!    unchanged domain slices (simulating unrelated background SSE traffic),
//!    `#stage` still records `< 5` DOM mutations (target `0`).

#[allow(dead_code)]
mod common;

use common::{
    open_store, require_chrome_or_skip, run_cdp_python_script, upsert_agent, with_tape_plugin,
};
use impromptu_models::{
    ensure_model_tables, model_from_json, upsert_models_for_provider, upsert_quota_bucket,
    QuotaBucket,
};
use impromptu_store::{Handle, NodePutReq, Store};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;

fn seed_churn_store(store: &Store) {
    let caller = impromptu_store::human_caller();
    let now_ms = store.now_ms();

    upsert_agent(
        store,
        "lead",
        "lead",
        Some("proj-1"),
        Some(json!({"model": "fast/m1"})),
        Some(json!({"model": "fast/m1"})),
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        Some("task-1"),
        Some(json!({"model": "fast/m2"})),
        Some(json!({"model": "fast/m2"})),
    );

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("proj-1".into()),
                tags: vec!["project".into()],
                body: json!({"title": "SSE Idle Churn Project", "status": "active"}),
                ..Default::default()
            },
        )
        .unwrap();

    for i in 1..=8 {
        let status = if i == 1 {
            "in_progress"
        } else if i % 3 == 0 {
            "done"
        } else {
            "open"
        };
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-{i}")),
                    tags: vec!["task".into()],
                    body: json!({
                        "title": format!("Idle churn task {i}"),
                        "status": status,
                        "description": format!("Detailed description for task {i}"),
                        "steps": ["Step A: verify idle SSE", "Step B: assert zero churn"],
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    store.edge_put(&caller, "proj-1", &Handle::Node("task-1".into())).unwrap();
    store.edge_put(&caller, "task-1", &Handle::Node("task-2".into())).unwrap();
    store.edge_put(&caller, "task-1", &Handle::Agent("worker1".into())).unwrap();

    // Seed Channels posts + replies, inbox items, and a plot artifact for full regression coverage.
    for (pid, txt, author) in [
        ("post-root-1", "Channel root #1 with **markdown** and `code`", "lead"),
        ("post-root-2", "Channel root #2 status update", "worker1"),
        ("post-root-3", "Channel root #3 benchmark summary", "lead"),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(pid.into()),
                    tags: vec!["post".into(), "general".into()],
                    body: json!({
                        "kind": "post",
                        "channel": "general",
                        "author": author,
                        "text": txt,
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    for (rid, txt, author) in [
        ("post-rep-1", "Thread reply #1", "worker1"),
        ("post-rep-2", "Thread reply #2", "lead"),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(rid.into()),
                    tags: vec!["post".into(), "general".into()],
                    body: json!({
                        "kind": "post",
                        "channel": "general",
                        "author": author,
                        "text": txt,
                        "reply_to": "post-root-1",
                        "thread_id": "post-root-1",
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    store.edge_put(&caller, "post-rep-1", &Handle::Node("post-root-1".into())).unwrap();
    store.edge_put(&caller, "post-rep-2", &Handle::Node("post-root-1".into())).unwrap();

    for (iid, body) in [
        (
            "inbox_input_1",
            json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_1",
                "agent": "worker1",
                "prompt": "Pick deployment target",
                "input_schema": { "type": "string", "enum": ["staging", "prod"] },
                "status": "pending"
            }),
        ),
        (
            "inbox_aod_1",
            json!({
                "kind": "tool_access_request",
                "principal": "worker1",
                "scope": "fs.write",
                "reason": "Need write grant",
                "status": "pending"
            }),
        ),
        (
            "inbox_rev_1",
            json!({
                "kind": "review_request",
                "agent": "worker1",
                "title": "Review ui regression fix",
                "status": "pending"
            }),
        ),
    ] {
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(iid.into()),
                    tags: vec!["inbox".into()],
                    body,
                    ..Default::default()
                },
            )
            .unwrap();
    }

    store
        .node_put(
            &caller,
            NodePutReq {
                id: Some("art-plot-1".into()),
                tags: vec!["artifact".into(), "plot".into()],
                body: json!({
                    "kind": "plot",
                    "format": "plot-json",
                    "title": "Latency vs Budget",
                    "summary": "Tab-switch render time vs 100ms budget",
                    "body": serde_json::to_string(&json!({
                        "title": "Latency vs Budget",
                        "unit": "ms",
                        "series": [{
                            "label": "p50",
                            "points": [
                                { "tsMs": now_ms - 180_000, "value": 12.0 },
                                { "tsMs": now_ms - 120_000, "value": 18.0 },
                                { "tsMs": now_ms - 60_000, "value": 15.0 }
                            ]
                        }]
                    })).unwrap(),
                }),
                ..Default::default()
            },
        )
        .unwrap();

    ensure_model_tables(store).unwrap();
    ensure_usage_tables(store).unwrap();
    let models = vec![
        model_from_json(&json!({
            "id": "fast/m1",
            "provider": "primary",
            "surface": "primary:east",
            "status": "available",
            "available": true
        }))
        .unwrap(),
        model_from_json(&json!({
            "id": "fast/m2",
            "provider": "primary",
            "surface": "primary:east",
            "status": "available",
            "available": true
        }))
        .unwrap(),
    ];
    upsert_models_for_provider(store, &caller, "primary", &models, now_ms).unwrap();
    upsert_quota_bucket(
        store,
        &caller,
        QuotaBucket {
            bucket_key: "primary:east:pool-a".into(),
            provider: "primary".into(),
            surface: "primary:east".into(),
            bucket_id: "pool-a".into(),
            display_name: "Primary East Pool".into(),
            sharing_scope: "shared_account".into(),
            capacity: Some(1000.0),
            capacity_unit: Some("units".into()),
            window: Some("20h".into()),
            remaining_fraction: Some(0.80),
            remaining_units_est: Some(800.0),
            reset_time_ms: Some(now_ms + 3_600_000),
            burn_pct_per_hr: Some(4.5),
            delta_pct: Some(-1.0),
            meta: json!({"shared_model_count": 2}),
            updated_ms: now_ms,
            ..Default::default()
        },
    )
    .unwrap();
    append_usage_batch(
        store,
        &caller,
        &[UsageRecord {
            id: "churn-u1".into(),
            ts_ms: now_ms - 120_000,
            agent_id: "lead".into(),
            provider: "primary".into(),
            endpoint: "primary:east".into(),
            model: "fast/m1".into(),
            bucket_key: "primary:east:pool-a".into(),
            requests: 4,
            tokens_in: 1200,
            tokens_out: 300,
            ..Default::default()
        }],
    )
    .unwrap();
}

#[tokio::test]
async fn sse_idle_dom_churn_zero_across_core_views_cdp() {
    if !require_chrome_or_skip("sse_idle_dom_churn_zero_across_core_views_cdp") {
        return;
    }

    let (_tmp, db, store) = open_store("sse_idle_dom_churn.db");
    seed_churn_store(&store);
    let mut cfg = with_tape_plugin(ServerConfig::new(&db));
    cfg.port = 0;
    cfg.poll_ms = 50;
    let srv = start_server(cfg).await.unwrap();
    let url = format!("http://127.0.0.1:{}/", srv.addr().port());

    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
chrome = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_base, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    proc = subprocess.Popen(
        [
            chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={prof}",
            "--window-size=1440,900", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    try:
        ws_url = None
        for _ in range(120):
            line = proc.stderr.readline()
            if "DevTools listening on " in line:
                ws_url = line.split("DevTools listening on ", 1)[1].strip()
                break
            if proc.poll() is not None:
                break
        assert ws_url, "Chrome DevTools WS URL never appeared"
        port = ws_url.split(":", 2)[2].split("/", 1)[0]
        pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
                rid = 0
                errs, console_errs = [], []

                async def call(method, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        elif m == "Runtime.consoleAPICalled":
                            p = msg.get("params") or {}
                            if p.get("type") == "error":
                                console_errs.append(p)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    assert "exceptionDetails" not in r, f"JS exception: {r}"
                    return (r.get("result") or {}).get("value")

                async def wait_for(expr, desc, timeout=12.0):
                    deadline = time.time() + timeout
                    while time.time() < deadline:
                        val = await ev(expr)
                        if val:
                            return val
                        await asyncio.sleep(0.1)
                    raise AssertionError(f"Timed out waiting for: {desc}")

                async def activate_tab(label):
                    ok = await ev(f"""(() => {{
                        const want = {json.dumps(label.lower())};
                        const tabs = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab'));
                        const t = tabs.find(el => (el.textContent || '').trim().toLowerCase() === want)
                            || tabs.find(el => (el.textContent || '').trim().toLowerCase().includes(want));
                        if (t) {{
                            t.click();
                            return true;
                        }}
                        if (want === 'settings') {{
                            const sb = document.getElementById('settingsBtn');
                            if (sb) {{
                                sb.click();
                                return true;
                            }}
                        }}
                        return false;
                    }})()""")
                    assert ok, f"Window tab not found: {label}"
                    await wait_for(
                        f"""(() => {{
                            const want = {json.dumps(label.lower())};
                            const active = document.querySelector('header [data-widget-kind="window-bar"] .w-win-tab.active');
                            const txt = (active?.textContent || '').trim().toLowerCase();
                            return txt === want || txt.includes(want);
                        }})()""",
                        f"active tab {label}",
                    )

                async def measure_stage_mutations(window_ms=900, mode="idle"):
                    return await ev(f"""(async () => {{
                        const target = document.querySelector('#stage') || document.body;
                        let count = 0;
                        const byBucket = new Map();
                        const samples = [];
                        const mo = new MutationObserver((recs) => {{
                            for (const r of recs) {{
                                count += 1;
                                const el = r.target instanceof Element ? r.target : r.target.parentElement;
                                const pane = el && el.closest ? el.closest('.pane[data-pane-kind]') : null;
                                const k = pane ? pane.getAttribute('data-pane-kind') : 'stage';
                                byBucket.set(k, (byBucket.get(k) || 0) + 1);
                                if (samples.length < 12) {{
                                    samples.push(`${{k}}:${{r.type}}:${{r.attributeName || ''}}:${{el?.className || el?.tagName || ''}}`);
                                }}
                            }}
                        }});
                        mo.observe(target, {{ childList: true, attributes: true, characterData: true, subtree: true }});
                        const m = {json.dumps(mode)};
                        if (m === 'sse_tmux_write') {{
                            // Commit an internal ui_tmux_state_default node.put directly to Store,
                            // triggering a real server SSE `store_event` without a user tmux command.
                            const res = await fetch('/api/node', {{
                                method: 'POST',
                                headers: {{ 'content-type': 'application/json' }},
                                body: JSON.stringify({{
                                    id: 'ui_tmux_state_default',
                                    tags: ['ui_tmux_state'],
                                    body: {{ ping: Date.now() }},
                                }}),
                            }});
                            if (!res.ok) throw new Error(`ui_tmux_state_default write failed: ${{res.status}}`);
                        }} else if (m === 'forced_rerender') {{
                            if (typeof window.IMP?.refresh === 'function') await window.IMP.refresh();
                            if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
                        }}
                        await new Promise((r) => setTimeout(r, {window_ms}));
                        mo.disconnect();
                        const hotspots = Array.from(byBucket.entries())
                            .sort((a, b) => b[1] - a[1])
                            .slice(0, 6)
                            .map(([k, v]) => `${{k}}:${{v}}`);
                        return {{ count, hotspots, samples, byBucket: Object.fromEntries(byBucket.entries()) }};
                    }})()""")

                await call("Runtime.enable")
                await call("Page.enable")

                await wait_for(
                    "Boolean(window.IMP?.state?.() && document.querySelector('#stage .pane'))",
                    "UI shell boot",
                )

                checks = [
                    (
                        "Impromptu",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] .w-list imp-row'))",
                    ),
                    (
                        "Project Work",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] .w-list') && document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] [data-node-status-controls]'))",
                    ),
                    (
                        "Models",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"models\"] .mobs-root'))",
                    ),
                    (
                        "Usage",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"usage-quota\"] [data-widget=\"usage-quota\"]') && !document.body.innerText.includes('Loading usage'))",
                    ),
                    (
                        "Channels",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"] [data-post-id=\"post-root-1\"]'))",
                    ),
                    (
                        "Agents",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"agent-manager\"] [data-am-list]'))",
                    ),
                    (
                        "Settings",
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"settings\"] [data-widget=\"settings\"] imp-tabs'))",
                    ),
                ]

                failures = []
                for tab_name, ready_expr in checks:
                    await activate_tab(tab_name)
                    await wait_for(ready_expr, f"{tab_name} ready")
                    if tab_name == "Channels":
                        # Open thread pane so idle SSE checks cover channels + channel-feed + thread together.
                        await ev("""(() => {
                            const post = document.querySelector('#stage .pane[data-pane-kind="channel-feed"] [data-post-id="post-root-1"]');
                            if (post) post.click();
                        })()""")
                        await wait_for(
                            "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"thread\"] [data-reply-id=\"post-rep-1\"]'))",
                            "Channels thread ready",
                        )
                        # Wait for initial markNodesRead / pane.select SSE echo (~600ms) to finish before idle check.
                        await asyncio.sleep(0.55)
                    # Allow initial post-mount rAF/chunk settles (same ~450ms settle as demo_audit).
                    await asyncio.sleep(0.45)

                    idle = await measure_stage_mutations(900, mode="idle")
                    print(f"[idle-900ms] {tab_name}: count={idle['count']} hotspots={idle['hotspots']} samples={idle['samples']}")
                    if idle["count"] >= 5:
                        failures.append(f"idle {tab_name}: {idle['count']} ({idle['hotspots']})")

                    sse_echo = await measure_stage_mutations(900, mode="sse_tmux_write")
                    print(f"[sse-tmux-write-900ms] {tab_name}: count={sse_echo['count']} hotspots={sse_echo['hotspots']} samples={sse_echo['samples']}")
                    if sse_echo["count"] >= 5:
                        failures.append(f"sse_tmux_write {tab_name}: {sse_echo['count']} ({sse_echo['hotspots']})")

                    rerender = await measure_stage_mutations(900, mode="forced_rerender")
                    print(f"[forced-rerender-900ms] {tab_name}: count={rerender['count']} hotspots={rerender['hotspots']} samples={rerender['samples']}")
                    stage_muts = rerender["byBucket"].get("stage", 0)
                    if tab_name in ("Models", "Usage", "Settings"):
                        if stage_muts != 0:
                            failures.append(f"forced_rerender stage {tab_name}: {stage_muts}")
                        if rerender["count"] >= 5:
                            failures.append(f"forced_rerender {tab_name}: {rerender['count']} ({rerender['hotspots']})")
                    elif tab_name in ("Channels", "Agents"):
                        # Forced IMP.refresh() + TMUX_RERENDER updates relative timestamps ("just now" -> "4s ago");
                        # assert no full-feed or full-roster rebuild (< 35 vs 80+ baseline).
                        if rerender["count"] >= 35:
                            failures.append(f"forced_rerender {tab_name}: {rerender['count']} ({rerender['hotspots']})")
                    else:
                        if stage_muts != 0:
                            failures.append(f"forced_rerender stage {tab_name}: {stage_muts}")
                        # On Impromptu / Project Work, health & roadmap & stage must be 0,
                        # and total forced-rerender churn stays tightly bounded (< 30 vs 222-941 baseline).
                        for zero_pane in ("health", "roadmap"):
                            zm = rerender["byBucket"].get(zero_pane, 0)
                            if zm != 0:
                                failures.append(f"forced_rerender {zero_pane} on {tab_name}: {zm}")
                        if rerender["count"] >= 30:
                            failures.append(f"forced_rerender {tab_name}: {rerender['count']} ({rerender['hotspots']})")

                # Open Aux drawer + plot artifact over Channels and confirm zero background thread churn.
                await ev("""(async () => {
                    const res = await fetch('/api/artifacts', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({
                            kind: 'plot',
                            format: 'plot-json',
                            title: 'Latency vs Budget',
                            summary: 'Tab-switch render time vs 100ms budget',
                            body: JSON.stringify({
                                title: 'Latency vs Budget',
                                unit: 'ms',
                                series: [{
                                    label: 'p50',
                                    points: [
                                        { tsMs: Date.now() - 180000, value: 12.0 },
                                        { tsMs: Date.now() - 120000, value: 18.0 },
                                        { tsMs: Date.now() - 60000, value: 15.0 }
                                    ]
                                }]
                            })
                        })
                    });
                    if (!res.ok) throw new Error('POST /api/artifacts failed: ' + res.status);
                })()""")
                await activate_tab("Channels")
                await wait_for(
                    "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"thread\"] [data-reply-id=\"post-rep-1\"]'))",
                    "Channels thread before Aux",
                )
                await ev("document.querySelector('button[data-aux-toggle=\"1\"]')?.click()")
                await wait_for(
                    "Boolean(Array.from(document.querySelectorAll('.w-aux-card')).find(x => (x.textContent||'').includes('Latency vs Budget')))",
                    "Aux list card",
                )
                await ev("Array.from(document.querySelectorAll('.w-aux-card')).find(x => (x.textContent||'').includes('Latency vs Budget'))?.click()")
                await wait_for("Boolean(document.querySelector('.w-aux-body imp-timeseries-chart, .w-aux-body svg'))", "Aux plot rendered")
                await asyncio.sleep(0.35)
                aux_bg_churn = await measure_stage_mutations(900, mode="sse_tmux_write")
                print(f"[aux-plot-bg-sse-900ms] count={aux_bg_churn['count']} hotspots={aux_bg_churn['hotspots']}")
                if aux_bg_churn["count"] >= 5:
                    failures.append(f"aux_plot background churn: {aux_bg_churn['count']} ({aux_bg_churn['hotspots']})")
                await ev("document.querySelector('button[data-aux-toggle=\"1\"]')?.click()")
                await asyncio.sleep(0.25)

                # Mobile viewport (390x844): verify inbox_drawer has single-row non-wrapping filters and CLS <= 0.020.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True,
                })
                await asyncio.sleep(0.2)
                await ev("""(() => {
                    window.__clsSum = 0;
                    window.__clsPo = new PerformanceObserver((list) => {
                        for (const e of list.getEntries()) {
                            if (!e.hadRecentInput) window.__clsSum += e.value;
                        }
                    });
                    window.__clsPo.observe({ type: 'layout-shift', buffered: false });
                    document.querySelector('button[data-inbox-toggle="1"]')?.click();
                })()""")
                await wait_for("Boolean(document.querySelector('.w-inbox-drawer .w-inbox-card'))", "Mobile inbox cards")
                await asyncio.sleep(0.45)
                # Trigger an SSE tick while mobile inbox drawer is open, then inspect CLS & filter bar height.
                await ev("""(async () => {
                    await fetch('/api/node', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({ id: 'ui_tmux_state_default', tags: ['ui_tmux_state'], body: { ping: Date.now() } }),
                    });
                })()""")
                await asyncio.sleep(0.6)
                mobile_inbox = await ev("""(() => {
                    window.__clsPo?.disconnect();
                    const f = document.querySelector('.w-inbox-drawer .w-inbox-filters');
                    const cs = f ? getComputedStyle(f) : null;
                    const pBadge = document.querySelector('.w-inbox-drawer [role="tab"][data-tab-id="pending"] .imp-tab-badge');
                    return {
                        cls: window.__clsSum || 0,
                        flexWrap: cs ? cs.flexWrap : '',
                        overflowX: cs ? cs.overflowX : '',
                        filterH: f ? f.getBoundingClientRect().height : 0,
                        cards: document.querySelectorAll('.w-inbox-drawer .w-inbox-card').length,
                        pendingTabBadge: pBadge ? (pBadge.textContent || '').trim() : '',
                    };
                })()""")
                print(f"[mobile-inbox-drawer] {mobile_inbox}")
                if mobile_inbox["cls"] > 0.020:
                    failures.append(f"mobile inbox_drawer CLS={mobile_inbox['cls']:.4f} > 0.020")
                if mobile_inbox["flexWrap"] != "nowrap" or mobile_inbox["filterH"] > 68:
                    failures.append(f"mobile inbox_drawer filter wrap/height: {mobile_inbox}")
                if mobile_inbox["cards"] < 3:
                    failures.append(f"mobile inbox_drawer missing seeded cards: {mobile_inbox}")
                if mobile_inbox["pendingTabBadge"] != "3":
                    failures.append(f"mobile inbox_drawer pending tab badge mismatch: {mobile_inbox}")
                await call("Emulation.clearDeviceMetricsOverride")

                # Frame-pacing regression guard: verify switch transition stays fast (<= 250ms)
                # AND post-settle rAF frame pacing stays smooth (p95 <= 50.0ms, max <= 85.0ms)
                # across Impromptu, Agents, aux_drawer, aux_drawer_plot, and inbox_drawer.
                async def measure_frame_pacing(label, trigger_js, settle_ms=420):
                    res = await ev(f"""(async () => {{
                        const t0 = performance.now();
                        {trigger_js}
                        await new Promise((r) => requestAnimationFrame(() => r()));
                        const switchMs = performance.now() - t0;
                        await new Promise((r) => setTimeout(r, 250));
                        const deltas = [];
                        await new Promise((resolve) => {{
                            let prev = 0;
                            let end = 0;
                            const step = (now) => {{
                                if (prev > 0) deltas.push(now - prev);
                                else end = now + {settle_ms};
                                prev = now;
                                if (now >= end) resolve();
                                else requestAnimationFrame(step);
                            }};
                            requestAnimationFrame(step);
                        }});
                        const sorted = deltas.slice().sort((a, b) => a - b);
                        const postMaxMs = sorted.length ? sorted[sorted.length - 1] : 0;
                        const postP95Ms = sorted.length ? sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * 0.95))] : 0;
                        return {{
                            label: {json.dumps(label)},
                            frames: deltas.length,
                            switchMs: Math.round(switchMs * 10) / 10,
                            postMaxMs: Math.round(postMaxMs * 10) / 10,
                            postP95Ms: Math.round(postP95Ms * 10) / 10,
                        }};
                    }})()""")
                    print(f"[frame-pacing] {res}")
                    if res["switchMs"] > 250.0 or res["postP95Ms"] > 50.0 or res["postMaxMs"] > 85.0:
                        failures.append(
                            f"frame-pacing {label}: switch={res['switchMs']}ms postP95={res['postP95Ms']}ms postMax={res['postMaxMs']}ms"
                        )

                await activate_tab("Usage")
                await asyncio.sleep(0.2)
                await measure_frame_pacing(
                    "impromptu",
                    "Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.trim() === 'Impromptu')?.click();",
                )
                await measure_frame_pacing(
                    "agents",
                    "Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.trim() === 'Agents')?.click();",
                )
                await measure_frame_pacing(
                    "aux_drawer",
                    "document.querySelector('button[data-aux-toggle=\"1\"]')?.click();",
                )
                await measure_frame_pacing(
                    "aux_drawer_plot",
                    "Array.from(document.querySelectorAll('.w-aux-card')).find(x => (x.textContent||'').includes('Latency vs Budget'))?.click();",
                )
                await ev("document.querySelector('button[data-aux-toggle=\"1\"]')?.click()")
                await asyncio.sleep(0.15)
                await measure_frame_pacing(
                    "inbox_drawer",
                    "document.querySelector('button[data-inbox-toggle=\"1\"]')?.click();",
                )
                await ev("document.querySelector('button[data-inbox-toggle=\"1\"]')?.click()")
                await asyncio.sleep(0.15)

                # Regression check: hidden Settings DOM must record 0 mutations while another tab is active,
                # and light-mode Settings section action buttons must have visible dark-on-light contrast.
                await activate_tab("Settings")
                await wait_for("Boolean(document.querySelector('#stage .pane[data-pane-kind=\"settings\"] [data-widget=\"settings\"] imp-tabs'))", "Settings ready for theme/hidden check")
                theme_check = await ev("""(async () => {
                    window.IMP_TOKENS?.setTheme?.('light');
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    await new Promise((r) => setTimeout(r, 80));
                    const switchingLeft = document.documentElement.getAttribute('data-theme-switching');
                    const btns = Array.from(document.querySelectorAll('#stage .pane[data-pane-kind="settings"] .w-settings-section-actions button, #stage .pane[data-pane-kind="settings"] .w-settings-pane .imp-btn-outlined, #stage .pane[data-pane-kind="settings"] imp-button > button'));
                    const c = document.createElement('canvas');
                    c.width = 1; c.height = 1;
                    const ctx = c.getContext('2d');
                    const toRgb = (cssColor) => {
                        if (!ctx || !cssColor || cssColor === 'transparent' || cssColor === 'rgba(0, 0, 0, 0)') return null;
                        ctx.clearRect(0, 0, 1, 1);
                        ctx.fillStyle = cssColor;
                        ctx.fillRect(0, 0, 1, 1);
                        const d = ctx.getImageData(0, 0, 1, 1).data;
                        return d[3] < 20 ? null : [d[0], d[1], d[2]];
                    };
                    const relLum = ([r, g, b]) => {
                        const lin = (v) => {
                            const s = v / 255;
                            return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
                        };
                        return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
                    };
                    const lowContrast = [];
                    for (const b of btns) {
                        const cs = getComputedStyle(b);
                        const fg = toRgb(cs.color);
                        const bg = toRgb(cs.backgroundColor) || [255, 255, 255];
                        if (!fg) continue;
                        const l1 = relLum(fg), l2 = relLum(bg);
                        const ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
                        if (ratio < 4.5) {
                            lowContrast.push({ txt: (b.textContent || '').trim(), color: cs.color, bg: cs.backgroundColor, ratio: Math.round(ratio * 100) / 100 });
                        }
                    }
                    window.IMP_TOKENS?.setTheme?.('dark');
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    return {
                        themeAfterLight: switchingLeft,
                        btnCount: btns.length,
                        lowContrast,
                    };
                })()""")
                print(f"[settings-light-contrast] {theme_check}")
                if theme_check["themeAfterLight"] is not None:
                    failures.append(f"data-theme-switching lingered after rAF: {theme_check['themeAfterLight']}")
                if theme_check["btnCount"] == 0 or theme_check["lowContrast"]:
                    failures.append(f"settings light-mode button contrast failure: {theme_check}")

                # Switch away from Settings and verify cached/hidden [data-widget="settings"] receives 0 mutations during SSE + rerender.
                await ev("""(() => {
                    window.__hiddenSettingsRoot = document.querySelector('#stage .pane[data-pane-kind="settings"] [data-widget="settings"]');
                })()""")
                await activate_tab("Usage")
                await wait_for("Boolean(document.querySelector('#stage .pane[data-pane-kind=\"usage-quota\"] [data-widget=\"usage-quota\"]'))", "Usage after Settings")
                await asyncio.sleep(0.2)
                await ev("""(() => {
                    const sr = window.__hiddenSettingsRoot;
                    window.__hiddenSettingsMut = 0;
                    window.__hiddenSettingsSamples = [];
                    window.__hiddenSettingsMo?.disconnect();
                    if (sr) {
                        window.__hiddenSettingsMo = new MutationObserver((list) => {
                            window.__hiddenSettingsMut += list.length;
                            for (const r of list) {
                                if (window.__hiddenSettingsSamples.length < 10) {
                                    const el = r.target instanceof Element ? r.target : r.target.parentElement;
                                    window.__hiddenSettingsSamples.push(`${r.type}:${r.attributeName || ''}:${el?.className || el?.tagName || ''}`);
                                }
                            }
                        });
                        window.__hiddenSettingsMo.observe(sr, { childList: true, subtree: true, attributes: true, characterData: true });
                    }
                })()""")
                await ev("""(async () => {
                    await fetch('/api/node', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({ id: 'ui_tmux_state_default', tags: ['ui_tmux_state'], body: { ping: Date.now() } }),
                    });
                    if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
                })()""")
                await asyncio.sleep(0.45)
                hidden_settings_mut = await ev("(() => { window.__hiddenSettingsMo?.disconnect(); const ok = Boolean(window.__hiddenSettingsRoot); window.__hiddenSettingsRoot = null; return { tracked: ok, count: window.__hiddenSettingsMut || 0, samples: window.__hiddenSettingsSamples || [] }; })()")
                print(f"[hidden-settings-churn] {hidden_settings_mut}")
                if not hidden_settings_mut["tracked"] or hidden_settings_mut["count"] != 0:
                    failures.append(f"hidden Settings DOM mutated during inactive SSE/rerender: {hidden_settings_mut}")

                # Regression check: desktop_1280 nav highlight sync + effectiveWindowId guard + zero raw art-* IDs.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.25)
                await activate_tab("Usage")
                await asyncio.sleep(0.2)
                nav_1280 = await ev("""(() => {
                    const activeEl = document.querySelector('.w-win-tab.active');
                    const activeTab = activeEl?.textContent?.trim() || '';
                    const activeVisible = Boolean(activeEl && !activeEl.hidden && activeEl.getBoundingClientRect().width > 0);
                    const stageUsage = Boolean(document.querySelector('#stage .pane[data-pane-kind="usage-quota"]'));
                    const guardOk = typeof window.IMP_OPTIMISTIC_STAGE_WINDOW === 'function'
                        && typeof window.IMP_EFFECTIVE_STAGE_WIN_ID === 'function'
                        && (() => {
                            const usageTab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.trim() === 'Usage');
                            const usageWinId = usageTab?.getAttribute('data-window-id') || 'win-usage';
                            window.IMP_OPTIMISTIC_STAGE_WINDOW(usageWinId);
                            const eff = window.IMP_EFFECTIVE_STAGE_WIN_ID('win-agents');
                            window.IMP_CLEAR_EXPLICIT_WIN_GUARD?.();
                            return eff === usageWinId;
                        })();
                    const auxArtMatch = Array.from(document.querySelectorAll('.w-aux-card, .w-aux-inspector'))
                        .map(el => el.textContent || '')
                        .find(t => /\\bart-[0-9a-f]{4,}\\b/i.test(t));
                    return { activeTab, activeVisible, stageUsage, guardOk, auxArtMatch: auxArtMatch || null };
                })()""")
                print(f"[desktop-1280-nav-sync] {nav_1280}")
                if nav_1280["activeTab"] != "Usage" or not nav_1280["activeVisible"] or not nav_1280["stageUsage"] or not nav_1280["guardOk"]:
                    failures.append(f"desktop_1280 Usage nav highlight/guard failure: {nav_1280}")
                if nav_1280["auxArtMatch"]:
                    failures.append(f"raw art-* ID leaked in Aux UI: {nav_1280['auxArtMatch']}")
                await call("Emulation.clearDeviceMetricsOverride")
                await asyncio.sleep(0.2)

                assert not failures, f"DOM churn / CLS / frame-pacing failures: {failures}"

                # Verify setStyleFlexIfChanged restores split flex after external .style.flex
                # mutation (e.g., gutter drag or pane collapse/expand) without stale cache drift.
                await activate_tab("Impromptu")
                await wait_for(
                    "Boolean(document.querySelector('#stage .split > .split-child'))",
                    "Impromptu split children",
                )
                flex_restored = await ev("""(() => {
                    const child = document.querySelector('#stage .split > .split-child');
                    if (!child) return false;
                    const origGrow = child.style.flexGrow;
                    child.style.flex = '0 0 38px';
                    if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
                    return child.style.flexGrow === origGrow && child.style.flexBasis !== '38px';
                })()""")
                assert flex_restored, "setStyleFlexIfChanged failed to restore split flex after external mutation"

                assert not errs, f"JS runtime exceptions: {errs}"
                assert not console_errs, f"Console errors: {console_errs}"

        asyncio.run(run())
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success(),
            "SSE idle DOM churn CDP test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn first_screen_render_latency_stays_under_budget_in_cdp() {
    if !require_chrome_or_skip("first_screen_render_latency_stays_under_budget_in_cdp") {
        return;
    }

    let (_dir, db, store) = open_store("first_render_cdp.db");
    seed_churn_store(&store);
    drop(store);

    let mut cfg = with_tape_plugin(ServerConfig::new(db));
    cfg.port = 0;
    let srv = start_server(cfg).await.expect("start_server");
    let url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
chrome_bin = os.environ["IMP_CHROME_BIN"]
tmp_root = (
    os.environ.get("TEST_TMPDIR")
    or os.environ.get("SWARM_TMP_ROOT")
    or f"/tmp/swarm-{os.getuid()}"
)
os.makedirs(tmp_root, exist_ok=True)
user_data_dir = tempfile.mkdtemp(prefix="chrome-first-render-", dir=tmp_root)
proc = subprocess.Popen(
    [
        chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={user_data_dir}",
        "--window-size=1440,900", "about:blank",
    ],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    for _ in range(120):
        line = proc.stderr.readline()
        if "DevTools listening on " in line:
            ws_url = line.split("DevTools listening on ", 1)[1].strip()
            break
        if proc.poll() is not None:
            break
    assert ws_url, "Chrome DevTools WS URL never appeared"
    port = ws_url.split(":", 2)[2].split("/", 1)[0]
    pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
    page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

    async def run():
        async with websockets.connect(page_ws, max_size=16_000_000) as ws:
            rid = 0
            errs, console_errs = [], []

            async def call(method, params=None):
                nonlocal rid
                rid += 1
                cid = rid
                await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    m = msg.get("method")
                    if m == "Runtime.exceptionThrown":
                        errs.append(msg["params"])
                    elif m == "Runtime.consoleAPICalled":
                        p = msg.get("params") or {}
                        if p.get("type") == "error":
                            console_errs.append(p)
                    if msg.get("id") == cid:
                        assert "error" not in msg, msg
                        return msg.get("result", {})

            async def ev(expr):
                r = await call("Runtime.evaluate", {
                    "expression": expr,
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert "exceptionDetails" not in r, f"JS exception: {r}"
                return (r.get("result") or {}).get("value")

            await call("Page.enable")
            await call("Runtime.enable")
            t_nav = time.monotonic()
            await call("Page.navigate", {"url": url})

            deadline = time.time() + 10.0
            first_pane_ms = None
            while time.time() < deadline:
                ready = await ev("""(() => {
                    const panes = document.querySelectorAll('#stage .pane');
                    const txt = (document.querySelector('#stage')?.innerText || '').trim();
                    const tabs = document.querySelectorAll('header [data-widget-kind="window-bar"] .w-win-tab');
                    return panes.length > 0 && tabs.length > 0 && txt.length > 0;
                })()""")
                if ready:
                    first_pane_ms = (time.monotonic() - t_nav) * 1000.0
                    break
                await asyncio.sleep(0.025)
            assert first_pane_ms is not None, "First meaningful screen never rendered within 10s"

            metrics = await ev("""(() => {
                const nav = performance.getEntriesByType('navigation')[0];
                const fcp = performance.getEntriesByName('first-contentful-paint')[0];
                return {
                    ttfb_ms: nav ? Math.round(nav.responseStart - nav.requestStart) : null,
                    dcl_ms: nav ? Math.round(nav.domContentLoadedEventEnd) : null,
                    fcp_ms: fcp ? Math.round(fcp.startTime) : null,
                };
            })()""")
            print(f"[cdp-first-render] first_pane_ms={first_pane_ms:.1f} metrics={metrics}")
            assert first_pane_ms < 3000.0, f"First meaningful screen took {first_pane_ms:.1f}ms (budget < 3000ms): {metrics}"
            if metrics.get("fcp_ms") is not None:
                assert metrics["fcp_ms"] < 2000, f"FCP took {metrics['fcp_ms']}ms (budget < 2000ms)"
            assert not errs, f"JS runtime exceptions: {errs}"
            assert not console_errs, f"Console errors: {console_errs}"

    asyncio.run(run())
finally:
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
    shutil.rmtree(user_data_dir, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stdout.is_empty() {
            println!("{stdout}");
        }
        assert!(
            out.status.success(),
            "First screen render CDP test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    srv.shutdown().await;
}

fn seed_project_work_cls_store(store: &Store) {
    seed_churn_store(store);
    let caller = impromptu_store::human_caller();

    // Give every task overlapping tags, a multi-line description, and edges so
    // whichever task auto-selects in `node-detail` triggers async `/api/tags/similar`
    // hydration and exercises `scrollbar-gutter: stable` on desktop and tablet.
    for i in 1..=8 {
        let status = if i == 1 {
            "in_progress"
        } else if i % 3 == 0 {
            "done"
        } else {
            "open"
        };
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("task-{i}")),
                    tags: vec!["task".into(), "ui".into(), "layout".into()],
                    body: json!({
                        "title": format!(
                            "Audit layout stability checklist item {i}: verify CLS, rAF frame pacing, and containment"
                        ),
                        "status": status,
                        "description": format!(
                            "Detailed description for task {i}. Ensures async similar-node hydration lands at the trailing edge of node-detail without shifting status pills, edges, raw JSON, or the reply composer."
                        ),
                        "steps": ["Step A: check cold switch CLS", "Step B: check live SSE tick CLS"],
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
        let peer = if i == 8 { 1 } else { i + 1 };
        store
            .edge_put(&caller, &format!("task-{i}"), &Handle::Node(format!("task-{peer}")))
            .unwrap();
    }

    // Seed 60 tall markdown conversation messages (including a wide unbroken inline
    // token) so `<imp-feed>` virtualizes with `content-visibility: auto`, runs
    // `prepareBottomPin()` (`data-cv-hold="1"`), and releases holds across rAFs.
    let wide_token = "unbroken_containment_probe_".repeat(6);
    for i in 1..=60 {
        let author = if i % 2 == 0 { "agent:lead" } else { "agent:worker1" };
        let body = format!(
            "[task] task-1 update #{i}: verifying layout containment stability across virtualized feed rows.\n\n\
             1. Keep `contain: layout style paint` active while `data-cv-hold=\"1\"` or `:focus-within` overrides `content-visibility`.\n\
             2. Preserve cached feed DOM and non-empty message bodies when switching windows while the pane body is detached.\n\
             3. Probe token: `{wide_token}`\n\
             4. Pin populated virtualized feeds to the bottom before offscreen top rows unlock at scrollTop=0."
        );
        store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some(format!("msg-cls-{i:02}")),
                    tags: vec!["message".into()],
                    body: json!({
                        "author": author,
                        "body": body,
                        "to": ["agent:lead"],
                        "node_id": "task-1",
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

#[tokio::test]
async fn project_work_cls_navigation_and_sse_tick_cdp() {
    if !require_chrome_or_skip("project_work_cls_navigation_and_sse_tick_cdp") {
        return;
    }

    let (_dir, db, store) = open_store("project_work_cls_cdp.db");
    seed_project_work_cls_store(&store);
    drop(store);

    let mut cfg = with_tape_plugin(ServerConfig::new(db));
    cfg.port = 0;
    let srv = start_server(cfg).await.expect("start_server");
    let url = format!("http://{}/", srv.addr());

    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
chrome_bin = os.environ["IMP_CHROME_BIN"]
tmp_root = (
    os.environ.get("TEST_TMPDIR")
    or os.environ.get("SWARM_TMP_ROOT")
    or f"/tmp/swarm-{os.getuid()}"
)
os.makedirs(tmp_root, exist_ok=True)
user_data_dir = tempfile.mkdtemp(prefix="chrome-pw-cls-", dir=tmp_root)
proc = subprocess.Popen(
    [
        chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={user_data_dir}",
        "--window-size=1440,900", "about:blank",
    ],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)

OBSERVER_JS = """(() => {
  if (window.__pwClsObs) window.__pwClsObs.disconnect();
  const entries = [];
  const obs = new PerformanceObserver((list) => {
    for (const e of list.getEntries()) {
      const sources = (e.sources || []).map((s) => {
        const n = s.node;
        const el = n && n.nodeType === 1 ? n : (n && n.parentElement ? n.parentElement : null);
        const inStage = Boolean(el && el.closest && el.closest('#stage'));
        const pane = el && el.closest ? el.closest('[data-pane-kind]')?.getAttribute('data-pane-kind') : null;
        const pr = s.previousRect, cr = s.currentRect;
        return {
          tag: el ? el.tagName : null,
          cls: el ? String(el.className || '').slice(0, 60) : '',
          pane,
          inStage,
          prev: [Math.round(pr.x), Math.round(pr.y), Math.round(pr.width), Math.round(pr.height)],
          curr: [Math.round(cr.x), Math.round(cr.y), Math.round(cr.width), Math.round(cr.height)],
        };
      });
      entries.push({
        value: e.value,
        hadRecentInput: Boolean(e.hadRecentInput),
        inStage: sources.some((s) => s.inStage),
        sources,
      });
    }
  });
  obs.observe({ type: 'layout-shift', buffered: false });
  window.__pwClsObs = obs;
  window.__pwClsDrain = () => entries.splice(0, entries.length);
  return true;
})()"""

try:
    ws_url = None
    for _ in range(120):
        line = proc.stderr.readline()
        if "DevTools listening on " in line:
            ws_url = line.split("DevTools listening on ", 1)[1].strip()
            break
        if proc.poll() is not None:
            break
    assert ws_url, "Chrome DevTools WS URL never appeared"
    port = ws_url.split(":", 2)[2].split("/", 1)[0]
    pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
    page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

    async def run():
        async with websockets.connect(page_ws, max_size=16_000_000) as ws:
            rid = 0
            errs, console_errs = [], []

            async def call(method, params=None):
                nonlocal rid
                rid += 1
                cid = rid
                await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    m = msg.get("method")
                    if m == "Runtime.exceptionThrown":
                        errs.append(msg["params"])
                    elif m == "Runtime.consoleAPICalled":
                        p = msg.get("params") or {}
                        if p.get("type") == "error":
                            console_errs.append(p)
                    if msg.get("id") == cid:
                        assert "error" not in msg, msg
                        return msg.get("result", {})

            async def ev(expr):
                r = await call("Runtime.evaluate", {
                    "expression": expr,
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert "exceptionDetails" not in r, f"JS exception: {r}"
                return (r.get("result") or {}).get("value")

            async def wait_for(expr, desc, timeout=10.0):
                deadline = time.time() + timeout
                while time.time() < deadline:
                    val = await ev(expr)
                    if val:
                        return val
                    await asyncio.sleep(0.05)
                raise AssertionError(f"Timed out waiting for: {desc}")

            async def wait_rafs(n=6):
                await ev(f"""new Promise((resolve) => {{
                    let left = {n};
                    const step = () => {{ if (--left <= 0) resolve(true); else requestAnimationFrame(step); }};
                    requestAnimationFrame(step);
                }})""")

            async def switch_window(label):
                acted = await ev(f"""(() => {{
                    const want = {json.dumps(label.lower())};
                    const tabs = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]'));
                    const found = tabs.find((el) => (el.textContent || '').trim().toLowerCase() === want);
                    if (found) {{
                        found.scrollIntoView({{ block: 'nearest', inline: 'nearest' }});
                        found.click();
                        return 'tab';
                    }}
                    const sel = document.querySelector('select[data-action="window-select"]');
                    if (sel) {{
                        const opt = Array.from(sel.options).find((o) => (o.textContent || '').trim().toLowerCase().includes(want));
                        if (opt) {{
                            sel.value = opt.value;
                            sel.dispatchEvent(new Event('change', {{ bubbles: true }}));
                            return 'select';
                        }}
                    }}
                    return null;
                }})()""")
                assert acted, f"Could not switch to window {label}"

            def summarize(entries):
                rel = [e for e in entries if not e["hadRecentInput"]]
                total = sum(e["value"] for e in rel)
                stage = sum(e["value"] for e in rel if e["inStage"])
                return total, stage, rel

            async def inspect_detail_and_feed():
                return await ev("""(() => {
                    const feed = document.querySelector('#stage .pane[data-pane-kind="conversation"] imp-feed');
                    const items = feed ? Array.from(feed.querySelectorAll(':scope > .imp-feed-item')) : [];
                    const bodies = items.map((it) => it.querySelector('.imp-feed-body'));
                    const nonEmpty = bodies.filter((b) => b && (b.textContent || '').trim().length > 0).length;
                    const held = feed ? feed.querySelectorAll('[data-cv-hold="1"]').length : -1;
                    const detail = document.querySelector('#stage .pane[data-pane-kind="node-detail"] > .pane-body');
                    const kids = detail ? Array.from(detail.children) : [];
                    const idxOf = (sel) => kids.findIndex((el) => el.matches(sel));
                    const simBox = detail ? detail.querySelector('[data-sim-node] [data-similar-box="1"]') : null;
                    return {
                        feed: feed ? {
                            items: items.length,
                            bodyCount: bodies.filter(Boolean).length,
                            nonEmpty,
                            held,
                            sh: feed.scrollHeight,
                            st: feed.scrollTop,
                            ch: feed.clientHeight,
                            sw: feed.scrollWidth,
                            cw: feed.clientWidth,
                        } : null,
                        detail: detail ? {
                            statusIdx: idxOf('[data-node-status-controls]'),
                            tagsIdx: idxOf('[data-node-tags]'),
                            edgesIdx: idxOf('[data-node-edges]'),
                            composerIdx: idxOf('imp-composer'),
                            simIdx: idxOf('[data-sim-node]'),
                            childCount: kids.length,
                            hasSimBox: Boolean(simBox),
                            gutter: getComputedStyle(detail).scrollbarGutter,
                        } : null,
                    };
                })()""")

            await call("Page.enable")
            await call("Runtime.enable")

            profiles = [
                ("desktop", 1440, 900, "dark"),
                ("desktop", 1440, 900, "light"),
                ("tablet", 1024, 768, "dark"),
                ("tablet", 1024, 768, "light"),
                ("mobile", 390, 844, "dark"),
                ("mobile", 390, 844, "light"),
            ]

            for vp, w, h, theme in profiles:
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": w, "height": h, "deviceScaleFactor": 1, "mobile": w < 600,
                })
                # Start on Projects and reload so Project Work caches & similarCache are cold.
                await call("Page.navigate", {"url": url})
                await wait_for(
                    "Boolean(window.IMP?.state?.()?.conversation?.length >= 60 && document.querySelector('#stage .pane') && (document.querySelectorAll('.w-win-tab[data-window-id]').length >= 3 || document.querySelector('select[data-action=\"window-select\"]')))",
                    f"{vp}/{theme} initial boot",
                )
                await switch_window("Projects")
                await wait_rafs(3)
                await asyncio.sleep(0.15)
                await call("Page.navigate", {"url": url})
                await wait_for(
                    "Boolean(window.IMP?.state?.()?.conversation?.length >= 60 && document.querySelector('#stage .pane') && (document.querySelectorAll('.w-win-tab[data-window-id]').length >= 3 || document.querySelector('select[data-action=\"window-select\"]')))",
                    f"{vp}/{theme} cold boot on Projects",
                )
                await ev(f"document.documentElement.setAttribute('data-theme', {json.dumps(theme)})")
                await wait_rafs(4)
                await asyncio.sleep(0.25)
                await ev(OBSERVER_JS)
                await ev("window.__pwClsDrain()")

                # 1. Cold switch into Project Work (including cv-hold release & async /api/tags/similar).
                await switch_window("Project Work")
                if vp != "mobile":
                    await wait_for(
                        """(() => {
                            const f = document.querySelector('#stage .pane[data-pane-kind="conversation"] imp-feed');
                            const sim = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-sim-node] [data-similar-box="1"]');
                            return Boolean(f && f.querySelectorAll(':scope > .imp-feed-item').length >= 60 && f.querySelectorAll('[data-cv-hold="1"]').length === 0 && sim);
                        })()""",
                        f"{vp}/{theme} Project Work feed + cv-hold release + similar box",
                    )
                else:
                    await wait_for(
                        "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] .w-list'))",
                        f"{vp}/{theme} Project Work mobile pane",
                    )
                await wait_rafs(6)
                await asyncio.sleep(0.4)
                sw_total, sw_stage, sw_entries = summarize(await ev("window.__pwClsDrain()"))
                assert sw_total <= 0.005, f"{vp}/{theme} cold switch CLS {sw_total:.5f} > 0.005: {json.dumps(sw_entries)}"
                assert sw_stage <= 0.001, f"{vp}/{theme} cold switch #stage CLS {sw_stage:.5f} > 0.001: {json.dumps(sw_entries)}"

                if vp != "mobile":
                    snap = await inspect_detail_and_feed()
                    f = snap["feed"]
                    d = snap["detail"]
                    assert f["items"] == 60 and f["nonEmpty"] == 60, f"{vp}/{theme} bad cold feed: {f}"
                    assert f["sh"] > f["ch"] + 500, f"{vp}/{theme} feed not scrollable/virtualized: {f}"
                    assert abs(f["sh"] - f["st"] - f["ch"]) <= 2, f"{vp}/{theme} feed not bottom-pinned: {f}"
                    assert f["sw"] <= f["cw"] + 1, f"{vp}/{theme} feed horizontal overflow: {f}"
                    assert d["gutter"] == "stable", f"{vp}/{theme} missing scrollbar-gutter: stable: {d}"
                    assert 0 <= d["statusIdx"] < d["tagsIdx"] < d["edgesIdx"] < d["composerIdx"] < d["simIdx"] == d["childCount"] - 1, (
                        f"{vp}/{theme} bad node-detail order: {d}"
                    )

                # 2. Live SSE tick (real Store write + /api/state refresh + TMUX_RERENDER with warm similarCache).
                await ev("window.__pwClsDrain()")
                await ev("""(async () => {
                    const res = await fetch('/api/node', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({
                            id: 'ui_tmux_state_default',
                            tags: ['ui_tmux_state'],
                            body: { ping: Date.now() },
                        }),
                    });
                    if (!res.ok) throw new Error(`sse write failed: ${res.status}`);
                    if (typeof window.IMP?.refresh === 'function') await window.IMP.refresh();
                    if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
                })()""")
                await wait_rafs(6)
                await asyncio.sleep(0.5)
                sse_total, sse_stage, sse_entries = summarize(await ev("window.__pwClsDrain()"))
                assert sse_total <= 0.005, f"{vp}/{theme} SSE tick CLS {sse_total:.5f} > 0.005: {json.dumps(sse_entries)}"
                assert sse_stage <= 0.001, f"{vp}/{theme} SSE tick #stage CLS {sse_stage:.5f} > 0.001: {json.dumps(sse_entries)}"

                if vp != "mobile":
                    snap_after = await inspect_detail_and_feed()
                    d2 = snap_after["detail"]
                    assert 0 <= d2["statusIdx"] < d2["tagsIdx"] < d2["edgesIdx"] < d2["composerIdx"] < d2["simIdx"] == d2["childCount"] - 1, (
                        f"{vp}/{theme} node-detail reordered after SSE/rerender: {d2}"
                    )

                # 3. Desktop: verify cv-hold containment invariant & warm switch preserves all 60 bodies.
                warm_total = 0.0
                if vp == "desktop":
                    hold_check = await ev("""(async () => {
                        const feed = document.querySelector('#stage .pane[data-pane-kind="conversation"] imp-feed');
                        const tail = Array.from(feed.querySelectorAll(':scope > .imp-feed-item')).slice(-8);
                        window.__pwClsDrain();
                        for (const el of tail) el.dataset.cvHold = '1';
                        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const heldContain = getComputedStyle(tail[tail.length - 1]).contain;
                        const heldOverflow = feed.scrollWidth - feed.clientWidth;
                        for (const el of tail) delete el.dataset.cvHold;
                        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                        return { heldContain, heldOverflow };
                    })()""")
                    hold_total, _, hold_entries = summarize(await ev("window.__pwClsDrain()"))
                    hc = hold_check["heldContain"]
                    assert hc == "content" or ("layout" in hc and "paint" in hc and "style" in hc), (
                        f"{vp}/{theme} cv-hold dropped containment: {hold_check}"
                    )
                    assert hold_check["heldOverflow"] <= 1, f"{vp}/{theme} cv-hold overflow: {hold_check}"
                    assert hold_total == 0.0, f"{vp}/{theme} cv-hold release CLS {hold_total:.5f}: {json.dumps(hold_entries)}"

                    await switch_window("Projects")
                    await wait_rafs(4)
                    await asyncio.sleep(0.15)
                    await ev("window.__pwClsDrain()")
                    await switch_window("Project Work")
                    await wait_for(
                        """(() => {
                            const f = document.querySelector('#stage .pane[data-pane-kind="conversation"] imp-feed');
                            return Boolean(f && f.querySelectorAll(':scope > .imp-feed-item').length === 60 && f.querySelectorAll('[data-cv-hold="1"]').length === 0);
                        })()""",
                        f"{vp}/{theme} warm Project Work switch",
                    )
                    await wait_rafs(6)
                    await asyncio.sleep(0.3)
                    warm_total, warm_stage, warm_entries = summarize(await ev("window.__pwClsDrain()"))
                    assert warm_total <= 0.005, f"{vp}/{theme} warm switch CLS {warm_total:.5f} > 0.005: {json.dumps(warm_entries)}"
                    assert warm_stage <= 0.001, f"{vp}/{theme} warm switch #stage CLS {warm_stage:.5f} > 0.001: {json.dumps(warm_entries)}"
                    warm_snap = await inspect_detail_and_feed()
                    wf = warm_snap["feed"]
                    assert wf["items"] == 60 and wf["bodyCount"] == 60 and wf["nonEmpty"] == 60, (
                        f"{vp}/{theme} warm switch wiped feed bodies: {wf}"
                    )
                    assert abs(wf["sh"] - wf["st"] - wf["ch"]) <= 2, f"{vp}/{theme} warm feed not bottom-pinned: {wf}"

                print(
                    f"[cdp-pw-cls] {vp}/{theme} cold={sw_total:.5f} (stage={sw_stage:.5f}) "
                    f"sse={sse_total:.5f} (stage={sse_stage:.5f}) warm={warm_total:.5f}"
                )

            assert not errs, f"JS runtime exceptions: {errs}"
            assert not console_errs, f"Console errors: {console_errs}"

    asyncio.run(run())
finally:
    proc.terminate()
    try:
        proc.wait(timeout=3)
    except subprocess.TimeoutExpired:
        proc.kill()
    shutil.rmtree(user_data_dir, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !stdout.is_empty() {
            println!("{stdout}");
        }
        assert!(
            out.status.success(),
            "Project Work CLS CDP test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }

    srv.shutdown().await;
}
