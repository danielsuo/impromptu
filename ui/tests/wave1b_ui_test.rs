//! Wave 1B integration + Chrome CDP tests for keyed `#stage` reconciliation,
//! `registerWidget()` + `registerDecorator()` lifecycle, 1-row chrome, SVG pane
//! headers + `...` overflow menu, `tablist` semantics, and GPU FAB drag/clearance.

mod common;

use common::*;

fn seed_wave1b(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        Some("coordinating"),
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        Some("testing"),
        Some(json!({ "model": "alpha-flash" })),
        None,
    );
    let _ = store.commit(
        &[],
        &[impromptu_store::CommitOp::PutNode {
            id: Some("wave1b-note".into()),
            tags: vec!["note".into()],
            body: json!({ "title": "Wave 1B seed note", "channel": "impromptu" }),
            owner: "lead".into(),
        }],
    );
}

#[tokio::test]
async fn wave1b_bundle_and_runtime_api_contracts() {
    let (u, _, _store) = Ui::start_seeded("wave1b_contracts.db", seed_wave1b, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["agents"].as_array().unwrap().len(), 2);

    let wjs_res = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(wjs_res.status, 200);
    let wjs = wjs_res.body();
    for sym in [
        "registerWidget",
        "registerDecorator",
        "IMP_VIEWPORT_MODE",
        "IMP_PLUGIN_BAR_DATA",
        "IMP_RUN_HEADER_DECORATORS",
        "formatEventSummary",
        "IMP_SYNC_LAST_EVENT_TEXT",
        "/core/workspace/index.js",
    ] {
        assert!(wjs.contains(sym), "missing Wave 1B symbol '{sym}' in /widgets.js");
    }

    let ws_chrome = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/workspace/chrome.js",
        &[],
        None,
    )
    .await;
    assert_eq!(ws_chrome.status, 200);
    assert!(
        ws_chrome.body().contains("pane-more-menu")
            && ws_chrome.body().contains("pane-hdr-actions")
            && ws_chrome.body().contains("pane-split-h"),
        "missing workspace chrome symbols in /core/workspace/chrome.js"
    );
    let ws_drag = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/workspace/drag.js",
        &[],
        None,
    )
    .await;
    assert_eq!(ws_drag.status, 200);
    assert!(
        ws_drag.body().contains("translate3d"),
        "missing 'translate3d' in /core/workspace/drag.js"
    );

    assert!(
        !wjs.contains("oopPlugin") && !wjs.contains("oop_widgets"),
        "dead oopPlugin/oop_widgets fallbacks must be removed from /widgets.js"
    );
    u.end().await;
}

#[tokio::test]
async fn wave1b_keyed_stage_decorators_chrome_and_fab_cdp() {
    if !common::require_chrome_or_skip("wave1b_ui_test") {
        return;
    }
    let (u, _, _store) = Ui::start_seeded("wave1b_cdp.db", seed_wave1b, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(50):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "Chrome DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=20*1024*1024) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg.get("params"))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            res = msg.get("result", {})
                            assert "exceptionDetails" not in res, res
                            return res

                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })

                # Wait for initial stage + floating chrome.
                for _ in range(60):
                    r = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('#stage .pane[data-pane-id]') && window.IMP?.registerWidget && window.IMP?.registerDecorator)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if r:
                        break
                    await asyncio.sleep(0.1)
                assert r, "UI stage did not initialize"

                # 1. Switch to Projects (default chrome='pane'; default active Channels uses
                # chrome='none' and split-window inherits it), then register custom widget +
                # priority-ordered decorators, split pane, test keyed preservation & AbortSignal.
                setup_res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const st = window.IMP_TMUX_STATE?.()?.state;
                        const sess = (st?.sessions || []).find(s => s.id === st?.active_session) || (st?.sessions || [])[0];
                        const projWin = (sess?.windows || []).find(w => w.name === 'Projects');
                        if (!projWin) return { splitHasProbe: false, missingProjects: true };
                        await window.TMUX_RUN_CMD({ cmd: 'select-window', target: projWin.id });
                        window.__w1bLog = [];
                        window.__w1bSignals = [];
                        window.IMP.registerWidget({
                            kind: 'wave1b-probe',
                            title: 'Wave1B Probe',
                            splitMenu: true,
                            preserveDom: true,
                            render: (body, _pane, ctx) => {
                                window.__w1bLog.push({ isUpdate: ctx.isUpdate, mode: ctx.viewportMode, aborted: ctx.signal.aborted });
                                window.__w1bSignals.push(ctx.signal);
                                if (!ctx.isUpdate) {
                                    const box = document.createElement('div');
                                    box.className = 'w1b-probe-box';
                                    box.textContent = 'probe-mounted';
                                    body.appendChild(box);
                                }
                            },
                        });
                        window.IMP.registerDecorator({
                            kind: 'wave1b-probe',
                            id: 'dec-late',
                            priority: 20,
                            headerActions: () => {
                                const b = document.createElement('button');
                                b.type = 'button';
                                b.dataset.w1bDec = '20';
                                b.textContent = 'D2';
                                return [b];
                            },
                        });
                        window.IMP.registerDecorator({
                            kind: 'wave1b-probe',
                            id: 'dec-early',
                            priority: 10,
                            beforeRender: (_body, pane) => pane,
                            headerActions: () => {
                                const b = document.createElement('button');
                                b.type = 'button';
                                b.dataset.w1bDec = '10';
                                b.textContent = 'D1';
                                return [b];
                            },
                            afterBody: (body) => {
                                body.dataset.w1bAfter = '1';
                            },
                        });
                        const splitHasProbe = (window.TMUX_SPLIT_KINDS || []).some(k => k.kind === 'wave1b-probe');
                        const detailPane = window.IMP.extractPanes(projWin.root).find(p => p.kind === 'project-detail');
                        await window.TMUX_RUN_CMD({
                            cmd: 'split-window',
                            target: detailPane ? detailPane.id : null,
                            dir: 'horizontal',
                            ratio: 0.45,
                            pane_kind: 'wave1b-probe',
                            pane_title: 'Wave1B Probe',
                        });
                        return { splitHasProbe };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert setup_res["splitHasProbe"], setup_res

                for _ in range(40):
                    probe = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const pane = document.querySelector('#stage .pane[data-pane-kind="wave1b-probe"]');
                            if (!pane) return null;
                            window.__probePaneEl = pane;
                            window.__probeBoxEl = pane.querySelector('.w1b-probe-box');
                            const body = pane.querySelector('.pane-body');
                            const decs = Array.from(pane.querySelectorAll('.imp-pane-dec-actions > button')).map(b => b.dataset.w1bDec || b.dataset.paneFeedback || '');
                            const hdr = pane.querySelector('.pane-hdr');
                            const ttl = hdr?.querySelector('.pane-title');
                            return {
                                paneId: pane.dataset.paneId,
                                role: body?.getAttribute('role'),
                                labelledBy: body?.getAttribute('aria-labelledby'),
                                titleId: ttl?.id,
                                preserveDom: body?.dataset.preserveDom,
                                afterAttr: body?.dataset.w1bAfter,
                                decOrder: decs,
                                log: window.__w1bLog,
                                hdrH: hdr ? Math.round(hdr.getBoundingClientRect().height) : 0,
                                ttlMinW: ttl ? parseFloat(getComputedStyle(ttl).minWidth) : 0,
                                hasSplitHBtn: Boolean(hdr?.querySelector('.pane-hdr-actions [data-action="pane-split-h"] svg')),
                                hasSplitVBtn: Boolean(hdr?.querySelector('.pane-hdr-actions [data-action="pane-split-v"] svg')),
                                hasMoreBtn: Boolean(hdr?.querySelector('[data-action="pane-more"] svg')),
                                hasGripSvg: Boolean(hdr?.querySelector('.pane-grip svg')),
                                hasZoomSvg: Boolean(hdr?.querySelector('.pane-hdr-actions [data-action="pane-zoom-toggle"] svg')),
                                hasFeedbackSvg: Boolean(hdr?.querySelector('.pane-hdr-actions [data-action="pane-feedback"] svg')),
                                hasCloseSvg: Boolean(hdr?.querySelector('.pane-hdr-actions [data-action="pane-close"] svg')),
                                legacySplitSelect: Boolean(hdr?.querySelector('.pane-split-select')),
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if probe:
                        break
                    await asyncio.sleep(0.1)

                assert probe, "wave1b-probe pane did not mount"
                assert probe["role"] == "region", probe
                assert probe["labelledBy"] == probe["titleId"] and probe["titleId"], probe
                assert probe["preserveDom"] == "wave1b-probe" and probe["afterAttr"] == "1", probe
                assert probe["decOrder"][:2] == ["10", "20"], probe
                assert probe["log"][0] == {"isUpdate": False, "mode": "desktop", "aborted": False}, probe
                assert probe["hdrH"] >= 40 and probe["ttlMinW"] >= 72, probe
                assert not probe["hasMoreBtn"] and not probe["legacySplitSelect"], probe
                assert probe["hasSplitHBtn"] and probe["hasSplitVBtn"] and probe["hasZoomSvg"] and probe["hasFeedbackSvg"] and probe["hasCloseSvg"] and probe["hasGripSvg"], probe

                # Wave 4C / task-4807: Pane header collapse & 5 inline actions stay >= 0.85 opacity at rest while drag grip stays hidden on desktop.
                w4c_pane_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pane = document.querySelector('#stage .pane:not(.active)');
                        const col = pane?.querySelector('.pane-hdr > .pane-collapse-btn');
                        const actions = pane?.querySelector('.pane-hdr > .pane-hdr-actions');
                        const grip = pane?.querySelector('.pane-hdr > .pane-grip');
                        return {
                            coarseOrNoHover: window.matchMedia('(hover: none), (pointer: coarse)').matches,
                            colOp: col ? parseFloat(getComputedStyle(col).opacity) : -1,
                            actionsOp: actions ? parseFloat(getComputedStyle(actions).opacity) : -1,
                            gripOp: grip ? parseFloat(getComputedStyle(grip).opacity) : -1,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert w4c_pane_res["colOp"] >= 0.85 and w4c_pane_res["actionsOp"] >= 0.85, w4c_pane_res
                exp_grip = 0.88 if w4c_pane_res["coarseOrNoHover"] else 0.0
                assert abs(w4c_pane_res["gripOp"] - exp_grip) < 0.05, w4c_pane_res

                # Verify 6 compact inline icons (Split H/V, Maximize, Pop out, Feedback, Close), zero dot menu, and Maximize/Restore toggle works.
                actions_res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const pane = window.__probePaneEl;
                        const hdr = pane.querySelector('.pane-hdr');
                        const btns = Array.from(hdr.querySelectorAll('.pane-hdr-actions > button'));
                        const actions = btns.map(b => b.dataset.action);
                        const titles = btns.map(b => b.title);
                        const arias = btns.map(b => b.getAttribute('aria-label'));
                        const zoomBtn = hdr.querySelector('[data-action="pane-zoom-toggle"]');
                        const pressedBefore = zoomBtn?.getAttribute('aria-pressed');
                        zoomBtn?.click();
                        await new Promise(r => setTimeout(r, 250));
                        const zoomedCount = document.querySelectorAll('#stage .pane').length;
                        const zoomBtnAfter = document.querySelector('#stage .pane[data-pane-kind="wave1b-probe"] [data-action="pane-zoom-toggle"]');
                        const pressedAfter = zoomBtnAfter?.getAttribute('aria-pressed');
                        const titleAfter = zoomBtnAfter?.title;
                        zoomBtnAfter?.click();
                        await new Promise(r => setTimeout(r, 250));
                        const restoredCount = document.querySelectorAll('#stage .pane').length;
                        return {
                            actions,
                            titles,
                            arias,
                            hasMoreMenu: Boolean(hdr.querySelector('.pane-more-wrap, .pane-more-menu, [data-action="pane-more"]')),
                            pressedBefore,
                            zoomedCount,
                            pressedAfter,
                            titleAfter,
                            restoredCount,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert not actions_res["hasMoreMenu"], actions_res
                assert actions_res["actions"] == ["pane-split-h", "pane-split-v", "pane-zoom-toggle", "pane-popout", "pane-feedback", "pane-close"], actions_res
                assert actions_res["titles"] == ["Split horizontal", "Split vertical", "Maximize pane", "Pop out pane", "Send feedback on pane", "Close pane"], actions_res
                assert actions_res["arias"] == actions_res["titles"], actions_res
                assert actions_res["pressedBefore"] == "false" and actions_res["zoomedCount"] == 1, actions_res
                assert actions_res["pressedAfter"] == "true" and actions_res["titleAfter"] == "Restore pane" and actions_res["restoredCount"] >= 2, actions_res

                # Trigger #stage re-render -> verify same DOM node preserved + isUpdate=true + signal alive.
                rerender_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        window.TMUX_RERENDER();
                        const paneNow = document.querySelector('#stage .pane[data-pane-kind="wave1b-probe"]');
                        const boxNow = paneNow?.querySelector('.w1b-probe-box');
                        return {
                            samePane: paneNow === window.__probePaneEl,
                            sameBox: boxNow === window.__probeBoxEl,
                            lastLog: window.__w1bLog[window.__w1bLog.length - 1],
                            abortedBeforeClose: window.__w1bSignals[0]?.aborted,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert rerender_res["samePane"] and rerender_res["sameBox"], rerender_res
                assert rerender_res["lastLog"] == {"isUpdate": True, "mode": "desktop", "aborted": False}, rerender_res
                assert rerender_res["abortedBeforeClose"] is False, rerender_res

                # Close wave1b-probe pane -> verify AbortSignal aborts!
                close_res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const pid = window.__probePaneEl.dataset.paneId;
                        await window.TMUX_RUN_CMD({ cmd: 'kill-pane', target: pid });
                        return {
                            abortedAfterClose: window.__w1bSignals[0]?.aborted,
                            stillPresent: Boolean(document.querySelector('#stage .pane[data-pane-kind="wave1b-probe"]')),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert close_res["abortedAfterClose"] is True and not close_res["stillPresent"], close_res

                # 2. Verify #lastEventText human formatting + zero floating FAB in live shell + standalone <imp-feedback-fab> drag GPU translate3d + hidden live footer.
                fab_res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        window.IMP_FEEDBACK.setDevMode(true);
                        await new Promise(r => setTimeout(r, 80));
                        const liveFabCount = document.querySelectorAll('.imp-fb-fab').length;
                        const clearLive = getComputedStyle(document.documentElement).getPropertyValue('--imp-fab-clearance').trim();
                        const fab = window.IMP_COMPONENTS.createFeedbackFab({ floating: true, draggable: true, hidden: false, storageKey: 'impromptu.wave1bFabPos' });
                        document.body.appendChild(fab);
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const footer = document.querySelector('footer');
                        const pet = document.getElementById('impPetBtn');
                        const header = document.querySelector('.app > header');
                        const evNode = document.getElementById('lastEventText');
                        const btn = fab.button;
                        const fr0 = btn.getBoundingClientRect();
                        const sx = Math.round(fr0.left + fr0.width / 2);
                        const sy = Math.round(fr0.top + fr0.height / 2);
                        btn.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 7, button: 0, clientX: sx, clientY: sy, bubbles: true }));
                        btn.dispatchEvent(new PointerEvent('pointermove', { pointerId: 7, button: 0, clientX: sx - 40, clientY: sy - 60, bubbles: true }));
                        const syncDragging = btn.classList.contains('dragging');
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const midTransform = btn.style.transform;
                        const frMid = btn.getBoundingClientRect();
                        btn.dispatchEvent(new PointerEvent('pointerup', { pointerId: 7, button: 0, clientX: sx - 40, clientY: sy - 60, bubbles: true }));
                        const fr1 = btn.getBoundingClientRect();
                        await new Promise(r => setTimeout(r, 120));
                        const fr2 = btn.getBoundingClientRect();
                        fab.remove();
                        const ftrDisplay = footer ? getComputedStyle(footer).display : '';
                        window.IMP_FEEDBACK.setDevMode(false);
                        await new Promise(r => setTimeout(r, 50));
                        const clearOff = getComputedStyle(document.documentElement).getPropertyValue('--imp-fab-clearance').trim();
                        return {
                            evText: evNode?.textContent || '',
                            liveFabCount,
                            clearLive,
                            midTransform,
                            syncDragging,
                            petInHeader: Boolean(header && pet && header.contains(pet)),
                            ftrDisplay,
                            midX: Math.round(frMid.left),
                            midY: Math.round(frMid.top),
                            dropX: Math.round(fr1.left),
                            dropY: Math.round(fr1.top),
                            settledX: Math.round(fr2.left),
                            settledY: Math.round(fr2.top),
                            clearOff,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert fab_res["liveFabCount"] == 0 and fab_res["clearLive"] in ("", "0px"), fab_res
                assert "translate3d(" in fab_res["midTransform"] and fab_res["syncDragging"], fab_res
                assert abs(fab_res["dropX"] - fab_res["midX"]) <= 1 and abs(fab_res["dropY"] - fab_res["midY"]) <= 1, fab_res
                assert abs(fab_res["settledX"] - fab_res["dropX"]) <= 1 and abs(fab_res["settledY"] - fab_res["dropY"]) <= 1, fab_res
                assert fab_res["petInHeader"] and fab_res["ftrDisplay"] == "none", fab_res
                assert fab_res["clearOff"] in ("", "0px"), fab_res
                assert '{"cmd"' not in fab_res["evText"], fab_res
                assert fab_res["evText"].startswith("Live · Synced ") and fab_res["evText"].endswith(" PT"), fab_res

                # 3. Switch to Impromptu multi-pane window and verify Fold (768x900) tablist + Phone (390x844) 1-row chrome.
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Impromptu')?.click()",
                })
                await asyncio.sleep(0.25)

                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 768, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.25)
                fold_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const mode = window.IMP_VIEWPORT_MODE?.();
                        const tablist = document.querySelector('#stage .pane-switcher-tabs[role="tablist"]');
                        const childrenRoles = Array.from(tablist?.children || []).map(el => el.getAttribute('role'));
                        const tabs = Array.from(tablist?.querySelectorAll('[role="tab"]') || []);
                        const countInside = Boolean(tablist?.querySelector('.pane-switcher-count'));
                        const zoomInside = Boolean(tablist?.querySelector('.pane-pill-zoom'));
                        if (tabs.length >= 2) {
                            const activeTab = tabs.find(t => t.tabIndex === 0) || tabs[0];
                            activeTab.focus();
                            tablist.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }));
                        }
                        const focusedTabIdx = tabs.indexOf(document.activeElement);
                        return { mode, hasTablist: Boolean(tablist), childrenRoles, countInside, zoomInside, focusedTabIdx, tabCount: tabs.length };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert fold_res["mode"] == "fold" and fold_res["hasTablist"], fold_res
                assert not fold_res["countInside"] and not fold_res["zoomInside"], fold_res
                assert all(r == "tab" for r in fold_res["childrenRoles"]), fold_res
                assert fold_res["tabCount"] >= 2 and fold_res["focusedTabIdx"] >= 0, fold_res

                # Wave 4C: Mobile .pane-switcher-tabs emits data-scroll-right/left fade markers on horizontal overflow.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True,
                })
                await asyncio.sleep(0.25)
                phone_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const mode = window.IMP_VIEWPORT_MODE?.();
                        const bar = document.querySelector('.w-window-bar');
                        const br = bar?.getBoundingClientRect();
                        const selects = Array.from(document.querySelectorAll('.w-window-bar select')).map(s => Math.round(s.getBoundingClientRect().right));
                        return {
                            mode,
                            barH: br ? Math.round(br.height) : 0,
                            scrollW: document.documentElement.scrollWidth,
                            clientW: document.documentElement.clientWidth,
                            maxSelRight: selects.length ? Math.max(...selects) : 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert phone_res["mode"] == "phone" and phone_res["barH"] <= 44, phone_res
                assert phone_res["scrollW"] <= phone_res["clientW"] + 1, phone_res
                assert phone_res["maxSelRight"] <= 391, phone_res

                fade_res = (await call("Runtime.evaluate", {
                    "awaitPromise": True,
                    "expression": """(async () => {
                        const tabs = document.querySelector('.pane-switcher-tabs');
                        if (!tabs) return { skip: true };
                        const extras = [];
                        for (let i = 0; i < 6; i++) {
                            const b = document.createElement('button');
                            b.className = 'pane-pill';
                            b.textContent = 'Overflow Tab ' + i;
                            tabs.appendChild(b);
                            extras.push(b);
                        }
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const atStartRight = tabs.getAttribute('data-scroll-right');
                        const atStartLeft = tabs.getAttribute('data-scroll-left');
                        const maskStart = getComputedStyle(tabs).webkitMaskImage || getComputedStyle(tabs).maskImage || '';
                        tabs.scrollLeft = 40;
                        tabs.dispatchEvent(new Event('scroll'));
                        await new Promise(r => requestAnimationFrame(r));
                        const midLeft = tabs.getAttribute('data-scroll-left');
                        extras.forEach(e => e.remove());
                        return { skip: false, atStartRight, atStartLeft, midLeft, maskStart };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                if not fade_res.get("skip"):
                    assert fade_res["atStartRight"] == "1" and fade_res["atStartLeft"] is None, fade_res
                    assert fade_res["midLeft"] == "1" and "linear-gradient" in fade_res["maskStart"], fade_res

                assert not errs, f"JS runtime exceptions: {errs}"
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

asyncio.run(main())
"#;

    let addr_url = format!("http://{}/", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&addr_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Wave 1B Chrome CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn wave0b_api_skip_refresh_sse_coalesce_and_warm_cache_cdp() {
    if !common::require_chrome_or_skip("wave1b_ui_test") {
        return;
    }
    let (u, _, _store) = Ui::start_seeded("wave0b_cdp.db", seed_wave1b, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let py = r#"
import asyncio, http.client, json, subprocess, sys, tempfile, urllib.parse, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]
PARSED = urllib.parse.urlparse(URL)
ORIGIN = f"{PARSED.scheme}://{PARSED.netloc}"

def post_node(title):
    conn = http.client.HTTPConnection(PARSED.hostname, PARSED.port, timeout=5)
    body = json.dumps({"kind": "note", "body": {"title": title}})
    conn.request("POST", "/api/node", body=body, headers={
        "Content-Type": "application/json",
        "Origin": ORIGIN,
    })
    resp = conn.getresponse()
    raw = resp.read()
    conn.close()
    assert resp.status in (200, 201), (resp.status, raw)

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", "about:blank",
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(50):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "Chrome DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=20*1024*1024) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg.get("params"))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            res = msg.get("result", {})
                            assert "exceptionDetails" not in res, res
                            return res

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Page.addScriptToEvaluateOnNewDocument", {
                    "source": """(() => {
                        const origFetch = window.fetch.bind(window);
                        const w0b = window.__w0bFetch = {
                            stateCalls: 0,
                            stateCompleted: 0,
                            stateInFlight: 0,
                            maxConcurrentState: 0,
                            delayStateMs: Number(sessionStorage.getItem('__w0bDelayBootStateMs') || '0') || 0,
                            holdNextState: false,
                            releaseHold: null,
                        };
                        window.fetch = async (input, init) => {
                            const url = typeof input === 'string' ? input : (input && input.url ? input.url : '');
                            const isState = url.includes('/api/state');
                            if (isState) {
                                w0b.stateCalls += 1;
                                w0b.stateInFlight += 1;
                                if (w0b.stateInFlight > w0b.maxConcurrentState) {
                                    w0b.maxConcurrentState = w0b.stateInFlight;
                                }
                            }
                            try {
                                if (isState && w0b.holdNextState) {
                                    w0b.holdNextState = false;
                                    await new Promise((resolve) => { w0b.releaseHold = resolve; });
                                } else if (isState && w0b.delayStateMs > 0) {
                                    await new Promise((resolve) => setTimeout(resolve, w0b.delayStateMs));
                                }
                                return await origFetch(input, init);
                            } finally {
                                if (isState) {
                                    w0b.stateInFlight -= 1;
                                    w0b.stateCompleted += 1;
                                }
                            }
                        };
                    })();"""
                })
                await call("Page.navigate", {"url": URL})

                for _ in range(80):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP?.state && window.IMP.state().agents?.length === 2 && localStorage.getItem('imp_warm_state_active_v1'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "Initial UI state + warm cache did not populate"

                # 1. Verify /api/windows/activate and skipStateRefresh=true trigger ZERO GET /api/state calls,
                #    and normal non-GET api() calls do not block awaiting /api/state.
                act_res = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const w0b = window.__w0bFetch;
                        w0b.stateCalls = 0;
                        w0b.stateCompleted = 0;
                        w0b.maxConcurrentState = 0;
                        w0b.delayStateMs = 350;

                        const t0 = performance.now();
                        const rAct = await window.IMP.api('/api/windows/activate', { body: { id: 'preset:impromptu' } });
                        const dtAct = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 220));
                        const stateCallsAfterActivate = w0b.stateCalls;

                        const tSkip = performance.now();
                        const rSkip = await window.IMP.api('/api/node', {
                            body: { kind: 'note', body: { title: 'w0b-skip-flag' } },
                            skipStateRefresh: true,
                        });
                        const dtSkip = performance.now() - tSkip;
                        const stateCallsImmediatelyAfterSkip = w0b.stateCalls;
                        await new Promise(r => setTimeout(r, 600));
                        w0b.stateCalls = 0;

                        const t1 = performance.now();
                        const rMut = await window.IMP.api('/api/node', {
                            body: { kind: 'note', body: { title: 'w0b-nonblock' } },
                        });
                        const dtMut = performance.now() - t1;

                        await new Promise(r => setTimeout(r, 650));
                        w0b.delayStateMs = 0;
                        return {
                            actOk: rAct.ok,
                            dtAct,
                            stateCallsAfterActivate,
                            skipOk: rSkip.ok,
                            dtSkip,
                            stateCallsImmediatelyAfterSkip,
                            mutOk: rMut.ok,
                            dtMut,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert act_res["actOk"] and act_res["skipOk"] and act_res["mutOk"], act_res
                assert act_res["stateCallsAfterActivate"] == 0, act_res
                assert act_res["stateCallsImmediatelyAfterSkip"] == 0, act_res
                assert act_res["dtAct"] < 250, f"/api/windows/activate blocked on /api/state: {act_res}"
                assert act_res["dtSkip"] < 250, f"skipStateRefresh blocked on /api/state: {act_res}"
                assert act_res["dtMut"] < 250, f"non-GET api() blocked on /api/state: {act_res}"

                # 2. Verify SSE stream omits duplicate `event: refresh` and coalesces rapid bursts.
                sse_conn = http.client.HTTPConnection(PARSED.hostname, PARSED.port, timeout=5)
                sse_conn.request("GET", "/api/events")
                sse_resp = sse_conn.getresponse()
                assert sse_resp.status == 200, sse_resp.status
                # Read until ready event frame completes.
                buf = b""
                while b"event: ready" not in buf or not buf.endswith(b"\n\n"):
                    chunk = sse_resp.read1(4096)
                    assert chunk, "SSE closed before ready"
                    buf += chunk

                await call("Runtime.evaluate", {
                    "expression": "(() => { window.__w0bFetch.stateCalls = 0; window.__w0bFetch.maxConcurrentState = 0; })()",
                })
                for i in range(6):
                    post_node(f"w0b-burst-{i}")

                # Drain SSE until burst-5 arrives, then check one more short poll window.
                sse_burst = b""
                deadline = asyncio.get_running_loop().time() + 5.0
                while b"w0b-burst-5" not in sse_burst:
                    assert asyncio.get_running_loop().time() < deadline, sse_burst
                    chunk = sse_resp.read1(4096)
                    if chunk:
                        sse_burst += chunk
                sse_conn.close()
                sse_text = sse_burst.decode("utf-8", errors="replace")
                assert sse_text.count("event: store_event") >= 6, sse_text
                assert "event: refresh" not in sse_text, f"duplicate SSE refresh emitted: {sse_text}"

                await asyncio.sleep(0.45)
                burst_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const w0b = window.__w0bFetch;
                        const nodes = window.IMP.state().nodes || [];
                        return {
                            stateCalls: w0b.stateCalls,
                            maxConcurrentState: w0b.maxConcurrentState,
                            hasBurstLast: nodes.some(n => n?.body?.title === 'w0b-burst-5'),
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert 1 <= burst_res["stateCalls"] <= 2, burst_res
                assert burst_res["maxConcurrentState"] <= 1, burst_res
                assert burst_res["hasBurstLast"], burst_res

                # 3. Verify mid-flight invalidation queues one follow-up refresh without concurrent /api/state.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const w0b = window.__w0bFetch;
                        w0b.stateCalls = 0;
                        w0b.maxConcurrentState = 0;
                        w0b.holdNextState = true;
                        window.__w0bMidFlight = window.IMP.refresh();
                    })()""",
                })
                await asyncio.sleep(0.05)
                post_node("w0b-midflight")
                await asyncio.sleep(0.20)
                mid_before = (await call("Runtime.evaluate", {
                    "expression": "({ stateCalls: window.__w0bFetch.stateCalls, inFlight: window.__w0bFetch.stateInFlight, maxConc: window.__w0bFetch.maxConcurrentState })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mid_before["stateCalls"] == 1 and mid_before["inFlight"] == 1 and mid_before["maxConc"] == 1, mid_before

                mid_after = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        window.__w0bFetch.releaseHold?.();
                        await window.__w0bMidFlight;
                        await new Promise(r => setTimeout(r, 100));
                        const nodes = window.IMP.state().nodes || [];
                        return {
                            stateCalls: window.__w0bFetch.stateCalls,
                            maxConc: window.__w0bFetch.maxConcurrentState,
                            hasMidflight: nodes.some(n => n?.body?.title === 'w0b-midflight'),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert mid_after["maxConc"] == 1, mid_after
                assert mid_after["stateCalls"] == 2, mid_after
                assert mid_after["hasMidflight"], mid_after

                # 4. Verify warm-shell localStorage snapshot cache hydrates cold open before /api/state resolves,
                #    and rejects stale ui_version safely.
                cache_check = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const activeKey = localStorage.getItem('imp_warm_state_active_v1');
                        const raw = activeKey ? localStorage.getItem('imp_warm_state_v1:' + activeKey) : null;
                        const env = raw ? JSON.parse(raw) : null;
                        sessionStorage.setItem('__w0bDelayBootStateMs', '500');
                        window.__w0bPrevPage = true;
                        return {
                            activeKey,
                            rawLen: raw ? raw.length : 0,
                            v: env?.v,
                            storeId: env?.store_id,
                            agentsLen: env?.state?.agents?.length,
                            savedAt: env?.saved_at || 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert cache_check["activeKey"] and 0 < cache_check["rawLen"] <= 180000, cache_check
                assert cache_check["v"] == 1 and cache_check["storeId"] == "default" and cache_check["agentsLen"] == 2, cache_check

                await call("Page.reload")
                for _ in range(80):
                    warm = (await call("Runtime.evaluate", {
                        "expression": "(!window.__w0bPrevPage && window.IMP) ? { agents: window.IMP.state().agents.length, completed: window.__w0bFetch.stateCompleted } : null",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if warm is not None:
                        break
                    await asyncio.sleep(0.01)
                assert warm is not None and warm["agents"] == 2 and warm["completed"] == 0, warm

                # Wait for live /api/state to complete and persistWarmStateShell to flush, then tamper ui_version -> stale cache must be rejected.
                prev_saved_at = cache_check["savedAt"]
                for _ in range(40):
                    done = (await call("Runtime.evaluate", {
                        "expression": f"(() => {{ if (window.__w0bFetch.stateCompleted < 1) return false; const ak = localStorage.getItem('imp_warm_state_active_v1'); const env = ak ? JSON.parse(localStorage.getItem('imp_warm_state_v1:' + ak) || 'null') : null; return Boolean(env && env.saved_at > {prev_saved_at}); }})()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if done:
                        break
                    await asyncio.sleep(0.05)
                assert done, "Live /api/state did not complete after warm reload"

                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const ak = localStorage.getItem('imp_warm_state_active_v1');
                        const k = 'imp_warm_state_v1:' + ak;
                        const env = JSON.parse(localStorage.getItem(k));
                        env.ui_version = 'stale-deadbeef-000';
                        localStorage.setItem(k, JSON.stringify(env));
                        window.__w0bPrevPage = true;
                    })()""",
                })
                await call("Page.reload")
                for _ in range(80):
                    stale = (await call("Runtime.evaluate", {
                        "expression": "(!window.__w0bPrevPage && window.IMP) ? { agents: window.IMP.state().agents.length, completed: window.__w0bFetch.stateCompleted } : null",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if stale is not None:
                        break
                    await asyncio.sleep(0.01)
                assert stale is not None and stale["agents"] == 0 and stale["completed"] == 0, stale

                assert not errs, f"JS runtime exceptions: {errs}"
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

asyncio.run(main())
"#;

    let addr_url = format!("http://{}/", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&addr_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Wave 0B Chrome CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
