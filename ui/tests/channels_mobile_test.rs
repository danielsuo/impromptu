use crate::common::*;

#[tokio::test]
async fn slack_mobile_navigational_drilldown_and_viewports() {
    if !require_chrome_or_skip("slack_mobile_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_mobile.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    // Seed #design channel with multiple posts and thread replies.
    u.req("POST", "/api/tags", Some(r#"{"tag":"design"}"#), 200)
        .await;
    let p_gen = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"General announcement","author":"alice"}}"#),
            201,
        )
        .await;
    let p_gen_id = p_gen["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p_gen_id}","add":["general"]}}"#)),
        200,
    )
    .await;

    let mut design_root_id = String::new();
    for i in 1..=3 {
        let p = u
            .req(
                "POST",
                "/api/node",
                Some(&format!(
                    r#"{{"kind":"post","body":{{"text":"Design post #{i} discussing mobile navigation","author":"alice"}}}}"#
                )),
                201,
            )
            .await;
        let pid = p["node"]["id"].as_str().unwrap().to_string();
        u.req(
            "POST",
            "/api/tags/apply",
            Some(&format!(r#"{{"node_id":"{pid}","add":["design"]}}"#)),
            200,
        )
        .await;
        if i == 1 {
            design_root_id = pid;
        }
    }
    let rep = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r#"{{"kind":"post","body":{{"text":"Thread reply from @worker1","author":"worker1","reply_to":"{design_root_id}"}},"edges":["node:{design_root_id}"]}}"#
            )),
            201,
        )
        .await;
    let rep_id = rep["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{rep_id}","dst":"node:{design_root_id}","tags":["replies_to"]}}"#
        )),
        201,
    )
    .await;

    for preset in [
        "preset:default",
        "preset:impromptu",
        "preset:project-work",
        "preset:agents",
        "preset:models",
        "preset:channels",
    ] {
        u.req(
            "POST",
            "/api/windows/activate",
            Some(&format!(r#"{{"id":"{preset}"}}"#)),
            200,
        )
        .await;
    }

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, base64, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                page = next(t for t in targets if t.get("type") == "page")
                ws_url = page["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")

                async def snap():
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const rb = (el) => {
                                if (!el) return null;
                                const r = el.getBoundingClientRect();
                                return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, w: r.width, h: r.height };
                            };
                            const panes = Array.from(document.querySelectorAll('#stage .pane')).map(p => ({
                                id: p.dataset.paneId,
                                kind: p.dataset.paneKind,
                                rect: rb(p),
                            }));
                            return {
                                innerW: window.innerWidth,
                                innerH: window.innerHeight,
                                overflowX: document.documentElement.scrollWidth - window.innerWidth,
                                isSlackMobileNav: document.body.classList.contains('is-slack-mobile-nav'),
                                isPhoneStack: Boolean(document.querySelector('#stage .is-phone-stack')),
                                switcherCount: document.querySelectorAll('#stage .pane-switcher').length,
                                paneCount: panes.length,
                                paneKinds: panes.map(p => p.kind),
                                panes,
                                stageRect: rb(document.getElementById('stage')),
                                topBarRect: rb(document.querySelector('#floatingLayer [data-dock="top"]')),
                                bodyBg: getComputedStyle(document.body).backgroundColor,
                                feedListRect: rb(document.querySelector('[data-mf-scroller]')),
                                feedCompRect: rb(document.querySelector('[data-channel-feed-composer]')),
                                mobOmniRect: rb(document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]')),
                                threadScrollRect: rb(document.querySelector('[data-mf-scroller]')),
                                threadCompRect: rb(document.querySelector('[data-channel-thread-composer]')),
                                chListRect: rb(document.querySelector('[data-channel-list]')),
                                feedBackDisplay: (() => { const b = document.querySelector('[data-action="channel-nav-channels"]'); return b ? getComputedStyle(b).display : null; })(),
                                threadBackDisplay: (() => { const b = document.querySelector('[data-action="channel-nav-back"]'); return b ? getComputedStyle(b).display : null; })(),
                                activeChannel: document.querySelector('[data-widget="channel-feed"]')?.dataset.channelTag || '',
                                threadText: document.querySelector('[data-widget="thread"]')?.innerText || '',
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    return r.get("result", {}).get("value")

                async def wait_for(pred, desc):
                    last = None
                    for _ in range(30):
                        last = await snap()
                        if isinstance(last, dict) and pred(last):
                            return last
                        await asyncio.sleep(0.1)
                    raise AssertionError(f"Timeout waiting for {desc}: {last}")

                # Wait for initial HTTP navigation + tmux runtime readiness before snap().
                _rdy = False
                for _ in range(60):
                    _rr = await call("Runtime.evaluate", {
                        "expression": "window.location.protocol.startsWith('http') && document.readyState === 'complete' && typeof window.TMUX_RUN_CMD === 'function'",
                        "returnByValue": True,
                    })
                    if _rr.get("result", {}).get("value") is True:
                        _rdy = True
                        break
                    await asyncio.sleep(0.15)
                assert _rdy, "Slack mobile CDP page did not finish initial HTTP/runtime readiness"

                # 1. Phone 390x844: single full-height view, no multi-pane vertical stack, no pane-switcher tabs.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                s = await wait_for(
                    lambda v: v["isSlackMobileNav"] and v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"] and bool(v["feedListRect"]),
                    "390x844 initial single channel-feed pane",
                )
                assert not s["isPhoneStack"] and s["switcherCount"] == 0, s
                assert s["overflowX"] <= 0, s
                assert s["panes"][0]["rect"]["right"] <= 390, s
                assert not s["topBarRect"] or s["stageRect"]["top"] >= s["topBarRect"]["bottom"] - 1, s
                assert s["panes"][0]["rect"]["h"] >= s["stageRect"]["h"] - 6, s
                assert s["feedListRect"] and s["feedListRect"]["h"] >= 260, s
                assert s["feedCompRect"] and s["feedCompRect"]["bottom"] <= 844, s
                assert s["feedBackDisplay"] and s["feedBackDisplay"] != "none", s

                # 2. Tap in-pane '← Channels' -> Channels single view -> tap '#design' -> Channel Feed (#design).
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]').click()", "returnByValue": True})
                s = await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channels"] and bool(v["chListRect"]), "390x844 channels view")
                assert s["chListRect"] and s["chListRect"]["h"] >= 260 and s["overflowX"] <= 0, s

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]').click()", "returnByValue": True})
                s = await wait_for(
                    lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"] and v["activeChannel"] == "design" and bool(v["feedListRect"]),
                    "390x844 #design feed drill-down",
                )
                assert s["feedListRect"] and s["feedListRect"]["h"] >= 260, s

                # 3. Tap post -> drills into single full-height Thread view -> Back returns to Channel Feed.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-mf-scroller] .imp-feed-reply-btn').click()", "returnByValue": True})
                s = await wait_for(
                    lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["thread"] and "Thread reply from @worker1" in v["threadText"],
                    "390x844 thread drill-down",
                )
                assert s["panes"][0]["rect"]["h"] >= s["stageRect"]["h"] - 6, s
                assert s["threadScrollRect"] and s["threadScrollRect"]["h"] >= 220, s
                assert s["threadCompRect"] and s["threadCompRect"]["bottom"] <= 844, s
                assert s["threadBackDisplay"] and s["threadBackDisplay"] != "none", s

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-back\"]').click()", "returnByValue": True})
                s = await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"] and bool(v["feedListRect"]), "390x844 thread back to feed")

                # 4. Global window-bar Back after drilling into thread also returns to channel-feed.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-mf-scroller] .imp-feed-reply-btn').click()", "returnByValue": True})
                await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["thread"], "390x844 second thread drill-down")
                await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]').click()", "returnByValue": True})
                await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"], "390x844 window-bar back to feed")

                # 5. Short mobile 443x447: single active view fits inside 447px height without clipping or squashing,
                #    compact 38px auto-grow editor, compact 32x32px icon-only send & tool buttons on a single row,
                #    compact reply pills (<= 28px tall), dock clearance CSS var, caret send-menu is suppressed,
                #    refresh button is absent, and Enter inserts a newline on mobile.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
                s = await wait_for(
                    lambda v: v["innerW"] == 443 and v["innerH"] == 447 and v["isSlackMobileNav"] and v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"],
                    "443x447 single channel-feed",
                )
                assert not s["isPhoneStack"] and s["overflowX"] <= 0, s
                assert s["panes"][0]["rect"]["bottom"] <= 447, s
                assert s["feedListRect"] and s["feedListRect"]["h"] >= 70, s
                assert s["mobOmniRect"] and s["mobOmniRect"]["bottom"] <= 447 and s["panes"][0]["rect"]["bottom"] <= s["mobOmniRect"]["top"] + 2, s

                mob_cmp = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const stageDock = document.querySelector('[data-channel-feed-composer]');
                        const dock = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]');
                        const cmp = dock?.querySelector('imp-composer');
                        const caret = cmp?.querySelector('.imp-cmp-send-caret');
                        const menu = cmp?.querySelector('.imp-cmp-send-menu');
                        const btn = cmp?.querySelector('.imp-composer-btn');
                        const ed = cmp?.querySelector('[data-cmp-editor="1"]');
                        const back = document.querySelector('[data-widget="channel-feed"] .w-slack-back');
                        const mainRow = cmp?.querySelector('.imp-cmp-main-row');
                        const moreBtn = cmp?.querySelector('[data-cmp-act="more"]');
                        const fmtToggle = cmp?.querySelector('[data-cmp-act="fmt"]');
                        const toolsPop = cmp?.querySelector('[data-cmp-tools-pop]');
                        const fmtBar = cmp?.querySelector('[data-cmp-fmt-bar]');
                        const rowBtns = [moreBtn, fmtToggle, btn].filter(Boolean);
                        const replyPills = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-reply-btn'));
                        const fab = document.querySelector('.imp-fb-fab')?.getBoundingClientRect();
                        const br = btn?.getBoundingClientRect();
                        const backR = back?.getBoundingClientRect();
                        caret?.click();
                        const cmpRectRest = cmp?.getBoundingClientRect();
                        const edR = ed?.getBoundingClientRect();
                        const emptyBg = btn ? getComputedStyle(btn).backgroundColor : '';
                        if (ed) {
                            ed.textContent = 'hi';
                            ed.dispatchEvent(new Event('input', { bubbles: true }));
                        }
                        const typedBg = btn ? getComputedStyle(btn).backgroundColor : '';
                        let grownH = 0;
                        let grownBtnBottomDiff = 999;
                        if (ed) {
                            ed.innerHTML = '<div>line1</div><div>line2</div><div>line3</div><div>line4</div>';
                            ed.dispatchEvent(new Event('input', { bubbles: true }));
                            grownH = Math.round(ed.getBoundingClientRect().height);
                            if (btn && moreBtn) {
                                grownBtnBottomDiff = Math.abs(Math.round(btn.getBoundingClientRect().bottom - moreBtn.getBoundingClientRect().bottom));
                            }
                            ed.innerHTML = '';
                            ed.dispatchEvent(new Event('input', { bubbles: true }));
                        }
                        const resetCmpH = cmp ? Math.round(cmp.getBoundingClientRect().height) : 0;

                        // Progressive disclosure: [+] tools popover (0px composer reflow) & [Aa] formatting bar
                        const toolsInitiallyHidden = Boolean(toolsPop && toolsPop.classList.contains('hidden'));
                        const fmtInitiallyHidden = Boolean(fmtBar && fmtBar.classList.contains('hidden'));
                        moreBtn?.click();
                        await new Promise(r => setTimeout(r, 180));
                        const toolsPopRect = toolsPop?.getBoundingClientRect();
                        const cmpHWithToolsPop = cmp ? Math.round(cmp.getBoundingClientRect().height) : 0;
                        const popToolRects = Array.from(toolsPop?.querySelectorAll('.imp-cmp-tool-btn') || []).map(b => {
                            const r = b.getBoundingClientRect();
                            return { w: Math.round(r.width), h: Math.round(r.height) };
                        });
                        const toolsPopOpen = Boolean(toolsPop && !toolsPop.classList.contains('hidden'));
                        moreBtn?.click();
                        await new Promise(r => setTimeout(r, 180));

                        fmtToggle?.click();
                        await new Promise(r => setTimeout(r, 200));
                        const fmtBarOpen = Boolean(fmtBar && !fmtBar.classList.contains('hidden'));
                        const fmtBarRect = fmtBar?.getBoundingClientRect();
                        const fmtBarOverflow = fmtBar ? fmtBar.scrollWidth - fmtBar.clientWidth : 0;
                        fmtToggle?.click();
                        await new Promise(r => setTimeout(r, 200));
                        const fmtBarClosed = Boolean(fmtBar && fmtBar.classList.contains('hidden'));

                        const rowBtnRects = rowBtns.map(b => {
                            const r = b.getBoundingClientRect();
                            return { w: Math.round(r.width), h: Math.round(r.height), top: Math.round(r.top), left: Math.round(r.left), right: Math.round(r.right) };
                        });
                        const rowTops = rowBtnRects.map(t => t.top).concat(edR ? [Math.round(edR.top)] : []);
                        const rowWrapSpread = rowTops.length ? Math.max(...rowTops) - Math.min(...rowTops) : 0;
                        const layerEl = document.getElementById('floatingLayer');
                        const dockPadBottom = layerEl ? getComputedStyle(layerEl).bottom : '';
                        document.documentElement.style.setProperty('--imp-dock-bottom-clearance', '24px');
                        const overrideClearPad = layerEl ? getComputedStyle(layerEl).bottom : '';
                        document.documentElement.style.removeProperty('--imp-dock-bottom-clearance');
                        const appEl = document.querySelector('.app');
                        const appR = appEl?.getBoundingClientRect();
                        const mainR = document.querySelector('.app > main')?.getBoundingClientRect();
                        const paneR = document.querySelector('#stage .pane')?.getBoundingClientRect();
                        const dockR = dock?.getBoundingClientRect();
                        const cmpR = cmp?.getBoundingClientRect();
                        const feedHZeroClear = document.querySelector('[data-mf-scroller]')?.getBoundingClientRect().height || 0;
                        return {
                            refreshCount: document.querySelectorAll('.w-slack-refresh-btn, [data-action="refresh-feed"], [data-action="refresh-thread"]').length,
                            stageDockHidden: Boolean(stageDock && getComputedStyle(stageDock).display === 'none'),
                            caretDisplay: caret ? getComputedStyle(caret).display : '',
                            menuHidden: !menu || getComputedStyle(menu).display === 'none' || menu.classList.contains('hidden'),
                            isCoarse: window.matchMedia('(pointer: coarse)').matches,
                            hasMainRow: Boolean(mainRow),
                            cmpH: cmpRectRest ? Math.round(cmpRectRest.height) : 0,
                            resetCmpH,
                            btnW: br ? Math.round(br.width) : 0,
                            btnH: br ? Math.round(br.height) : 0,
                            btnText: (btn?.textContent || '').trim(),
                            btnAria: btn?.getAttribute('aria-label') || '',
                            btnHasSvg: Boolean(btn?.querySelector('svg')),
                            inlineSameRow: Boolean(edR && br && moreBtn && moreBtn.getBoundingClientRect().right <= edR.left + 4 && br.left >= edR.right - 2),
                            replyPillMaxH: replyPills.length ? Math.max(...replyPills.map(p => Math.round(p.getBoundingClientRect().height))) : 0,
                            backW: backR ? Math.round(backR.width) : 0,
                            backH: backR ? Math.round(backR.height) : 0,
                            rowBtnCount: rowBtnRects.length,
                            rowBtnMinW: rowBtnRects.length ? Math.min(...rowBtnRects.map(t => t.w)) : 0,
                            rowBtnMinH: rowBtnRects.length ? Math.min(...rowBtnRects.map(t => t.h)) : 0,
                            rowBtnMaxH: rowBtnRects.length ? Math.max(...rowBtnRects.map(t => t.h)) : 0,
                            rowWrapSpread,
                            mainRowOverflow: mainRow ? mainRow.scrollWidth - mainRow.clientWidth : 0,
                            toolsInitiallyHidden,
                            fmtInitiallyHidden,
                            toolsPopOpen,
                            toolsPopCount: popToolRects.length,
                            toolsPopInBounds: Boolean(toolsPopRect && toolsPopRect.left >= 0 && toolsPopRect.right <= 443),
                            cmpHWithToolsPop,
                            fmtBarOpen,
                            fmtBarInBounds: Boolean(fmtBarRect && fmtBarRect.left >= 0 && fmtBarRect.right <= 443),
                            fmtBarOverflow,
                            fmtBarClosed,
                            btnOpacity: btn ? parseFloat(getComputedStyle(btn).opacity) : 0,
                            emptyDiffersFromTyped: Boolean(emptyBg && typedBg && emptyBg !== typedBg),
                            edH: edR ? Math.round(edR.height) : 0,
                            grownH,
                            grownBtnBottomDiff,
                            enterKeyHint: ed?.getAttribute('enterkeyhint') || '',
                            dockPadBottom,
                            overrideClearPad,
                            appPos: appEl ? getComputedStyle(appEl).position : '',
                            appBottom: appR ? Math.round(appR.bottom) : 0,
                            mainBottom: mainR ? Math.round(mainR.bottom) : 0,
                            paneBottom: paneR ? Math.round(paneR.bottom) : 0,
                            dockTop: dockR ? Math.round(dockR.top) : 0,
                            dockBottom: dockR ? Math.round(dockR.bottom) : 0,
                            cmpBottomGap: appR && cmpR ? Math.round(appR.bottom - cmpR.bottom) : -1,
                            feedHZeroClear: Math.round(feedHZeroClear),
                            overlapsFab: Boolean(fab && br && !(fab.right <= br.left || fab.left >= br.right || fab.bottom <= br.top || fab.top >= br.bottom)),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_cmp["refreshCount"] == 0 and mob_cmp["stageDockHidden"], mob_cmp
                assert mob_cmp["caretDisplay"] == "none" and mob_cmp["menuHidden"], mob_cmp
                assert mob_cmp["isCoarse"], f"Expected coarse pointer with touch emulation enabled: {mob_cmp}"
                assert mob_cmp["hasMainRow"], mob_cmp
                assert 36 <= mob_cmp["cmpH"] <= 46 and mob_cmp["resetCmpH"] <= 46, mob_cmp
                assert not mob_cmp["btnText"] and mob_cmp["btnAria"] == "Send" and mob_cmp["btnHasSvg"], mob_cmp
                assert 28 <= mob_cmp["btnH"] <= 36 and 28 <= mob_cmp["btnW"] <= 36 and mob_cmp["btnH"] <= mob_cmp["edH"] + 2, mob_cmp
                assert mob_cmp["inlineSameRow"] and mob_cmp["rowWrapSpread"] <= 4 and mob_cmp["mainRowOverflow"] <= 1, mob_cmp
                assert mob_cmp["btnOpacity"] == 1.0 and mob_cmp["emptyDiffersFromTyped"], mob_cmp
                assert mob_cmp["replyPillMaxH"] <= 28, mob_cmp
                assert mob_cmp["backW"] >= 44 and mob_cmp["backH"] >= 44, mob_cmp
                assert mob_cmp["rowBtnCount"] == 3 and 28 <= mob_cmp["rowBtnMinW"] <= 36 and 28 <= mob_cmp["rowBtnMinH"] <= 36 and mob_cmp["rowBtnMaxH"] <= 36, mob_cmp
                assert mob_cmp["toolsInitiallyHidden"] and mob_cmp["fmtInitiallyHidden"], mob_cmp
                assert mob_cmp["toolsPopOpen"] and mob_cmp["toolsPopCount"] == 4 and mob_cmp["toolsPopInBounds"] and mob_cmp["cmpHWithToolsPop"] == mob_cmp["cmpH"], mob_cmp
                assert mob_cmp["fmtBarOpen"] and mob_cmp["fmtBarInBounds"] and mob_cmp["fmtBarOverflow"] <= 1 and mob_cmp["fmtBarClosed"], mob_cmp
                assert 30 <= mob_cmp["edH"] <= 38 and mob_cmp["grownH"] > mob_cmp["edH"] + 16 and mob_cmp["grownBtnBottomDiff"] <= 2, mob_cmp
                assert mob_cmp["dockPadBottom"] == "12px" and mob_cmp["overrideClearPad"] == "24px", mob_cmp
                assert mob_cmp["appPos"] == "fixed" and mob_cmp["appBottom"] == 447 and mob_cmp["mainBottom"] == 447 and mob_cmp["paneBottom"] <= mob_cmp["dockTop"] + 2, mob_cmp
                assert 10 <= mob_cmp["cmpBottomGap"] <= 22, mob_cmp
                assert mob_cmp["feedHZeroClear"] >= 275, mob_cmp
                assert mob_cmp["enterKeyHint"] == "enter", mob_cmp
                assert not mob_cmp["overlapsFab"], mob_cmp

                mob_send = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const cmp = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"] imp-composer');
                        const moreBtn = cmp?.querySelector('[data-cmp-act="more"]');
                        const toolsPop = cmp?.querySelector('[data-cmp-tools-pop]');
                        const mentionBtn = cmp?.querySelector('[data-cmp-act="mention"]');
                        const acPopup = cmp?.querySelector('[data-cmp-ac]');
                        const sendBtn = cmp?.querySelector('[data-composer-send="1"]');
                        moreBtn?.click();
                        await new Promise(r => setTimeout(r, 120));
                        mentionBtn?.click();
                        await new Promise(r => setTimeout(r, 120));
                        const acOpenAfterMention = Boolean(acPopup && !acPopup.classList.contains('hidden'));
                        const acRect = acPopup?.getBoundingClientRect();
                        const toolsClosedAfterMention = Boolean(toolsPop && toolsPop.classList.contains('hidden'));
                        if (cmp) cmp.value = 'hello from 1-line mobile';
                        sendBtn?.click();
                        return {
                            acOpenAfterMention,
                            acInBounds: Boolean(acRect && acRect.left >= 0 && acRect.right <= 443),
                            toolsClosedAfterMention,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_send["acOpenAfterMention"] and mob_send["acInBounds"] and mob_send["toolsClosedAfterMention"], mob_send
                s = await wait_for(
                    lambda v: v["paneKinds"] == ["thread"] and "hello from 1-line mobile" in v["threadText"],
                    "443x447 thread auto-open after mobile send",
                )
                th_cmp_h = (await call("Runtime.evaluate", {
                    "expression": "Math.round(document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni=\"1\"] imp-composer')?.getBoundingClientRect().height || 0)",
                    "returnByValue": True,
                }))["result"]["value"]
                assert 24 <= th_cmp_h <= 46, th_cmp_h
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-back\"]').click()", "returnByValue": True})
                s = await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"], "443x447 back to feed after mobile send")
                posted_ok = False
                for _ in range(30):
                    posted = await call("Runtime.evaluate", {
                        "expression": "(document.querySelector('[data-mf-scroller]')?.innerText || '').includes('hello from 1-line mobile')",
                        "returnByValue": True,
                    })
                    if posted["result"]["value"]:
                        posted_ok = True
                        break
                    await asyncio.sleep(0.1)
                assert posted_ok, "posted mobile message missing from feed"

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-mf-scroller] .imp-feed-reply-btn').click()", "returnByValue": True})
                s = await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["thread"], "443x447 thread drill-down")
                assert s["panes"][0]["rect"]["bottom"] <= 447, s
                assert s["threadScrollRect"] and s["threadScrollRect"]["h"] >= 60, s
                assert s["mobOmniRect"] and s["mobOmniRect"]["bottom"] <= 447 and s["panes"][0]["rect"]["bottom"] <= s["mobOmniRect"]["top"] + 2, s
                th_hdr = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                        title: document.querySelector('[data-widget="thread"] [data-channel-thread-title]')?.textContent || '',
                        backLabel: document.querySelector('[data-widget="thread"] [data-channel-back-label]')?.textContent || '',
                        backH: Math.round(document.querySelector('[data-widget="thread"] .w-slack-back')?.getBoundingClientRect().height || 0),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert th_hdr["title"] == "Thread" and th_hdr["backLabel"] == "#design" and th_hdr["backH"] >= 44, th_hdr

                # Mobile keyboard Enter inserts newline in thread composer rather than submitting.
                await call("Runtime.evaluate", {"expression": """(() => {
                    const ed = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]');
                    ed.focus();
                    ed.textContent = 'line1';
                    const r = document.createRange();
                    r.selectNodeContents(ed);
                    r.collapse(false);
                    const sel = window.getSelection();
                    sel.removeAllRanges();
                    sel.addRange(r);
                    ed.dispatchEvent(new Event('input', { bubbles: true }));
                })()"""})
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.insertText", {"text": "line2"})
                mob_nl = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                        val: document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"] imp-composer')?.value || '',
                        replies: document.querySelectorAll('[data-widget="thread"] .imp-feed-item[data-reply-id]').length,
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "line1\nline2" in mob_nl["val"], f"Mobile Enter should insert newline, got: {mob_nl}"

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-back\"]').click()", "returnByValue": True})
                await wait_for(lambda v: v["paneCount"] == 1 and v["paneKinds"] == ["channel-feed"], "443x447 back to feed")

                # 6. 768x900 boundary: still mobile navigational mode (<= 768px).
                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 900, "deviceScaleFactor": 2, "mobile": False})
                s = await wait_for(
                    lambda v: v["innerW"] == 768 and v["isSlackMobileNav"] and v["paneCount"] == 1,
                    "768x900 mobile boundary",
                )
                assert not s["isPhoneStack"] and s["overflowX"] <= 0, s

                # 7. Desktop 1440x900 (light & dark) + 443x511 (light & dark): restores 3-column layout and hides mobile back button.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False})
                s_light = await wait_for(
                    lambda v: v["innerW"] == 1440 and not v["isSlackMobileNav"] and v["paneKinds"] == ["channels", "channel-feed", "thread"],
                    "1440x900 light desktop 3-column restoration",
                )
                assert s_light["feedBackDisplay"] == "none" and s_light["overflowX"] <= 0, s_light
                assert all(p["rect"]["right"] <= 1440 for p in s_light["panes"]), s_light
                desk_cmp = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const btn = cmp?.querySelector('.imp-composer-btn');
                        const ed = cmp?.querySelector('[data-cmp-editor="1"]');
                        const pills = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-reply-btn'));
                        const br = btn?.getBoundingClientRect();
                        const edR = ed?.getBoundingClientRect();
                        return {
                            btnText: (btn?.textContent || '').trim(),
                            btnAria: btn?.getAttribute('aria-label') || '',
                            btnHasSvg: Boolean(btn?.querySelector('svg')),
                            btnW: br ? Math.round(br.width) : 0,
                            btnH: br ? Math.round(br.height) : 0,
                            edH: edR ? Math.round(edR.height) : 0,
                            replyPillMaxH: pills.length ? Math.max(...pills.map(p => Math.round(p.getBoundingClientRect().height))) : 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert not desk_cmp["btnText"] and desk_cmp["btnAria"] == "Send" and desk_cmp["btnHasSvg"], desk_cmp
                assert 24 <= desk_cmp["btnW"] <= 32 and 24 <= desk_cmp["btnH"] <= 32 and desk_cmp["btnH"] <= desk_cmp["edH"], desk_cmp
                assert desk_cmp["replyPillMaxH"] <= 26, desk_cmp
                if shot_dir:
                    await asyncio.sleep(0.35)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "slack_1440x900_light.png"), "wb").write(base64.b64decode(shot["data"]))

                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
                s_dark = await wait_for(
                    lambda v: v["bodyBg"] != s_light["bodyBg"] and v["paneKinds"] == ["channels", "channel-feed", "thread"],
                    "1440x900 dark theme switch",
                )
                assert s_dark["feedBackDisplay"] == "none" and s_dark["overflowX"] <= 0, s_dark
                if shot_dir:
                    await asyncio.sleep(0.35)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "slack_1440x900_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                if shot_dir:
                    await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                    await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                    await wait_for(lambda v: v["innerW"] == 443 and v["innerH"] == 511 and v["isSlackMobileNav"] and v["paneKinds"] == ["channel-feed"], "443x511 light screenshot")
                    await asyncio.sleep(0.35)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "slack_443x511_light.png"), "wb").write(base64.b64decode(shot["data"]))
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
                    await wait_for(lambda v: v["bodyBg"] != s_light["bodyBg"] and v["innerW"] == 443 and v["innerH"] == 511, "443x511 dark screenshot")
                    await asyncio.sleep(0.35)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "slack_443x511_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
                s_mob_dark = await wait_for(
                    lambda v: v["innerW"] == 390 and v["isSlackMobileNav"] and v["paneCount"] == 1,
                    "390x844 dark mobile nav",
                )
                assert s_mob_dark["bodyBg"] == s_dark["bodyBg"] and s_mob_dark["overflowX"] <= 0, s_mob_dark
                row_390 = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"] imp-composer');
                        const mainRow = cmp?.querySelector('.imp-cmp-main-row');
                        const btns = Array.from(mainRow?.querySelectorAll('.imp-cmp-tool-btn, .imp-composer-btn') || []);
                        const tops = btns.map(b => Math.round(b.getBoundingClientRect().top));
                        return {
                            cmpH: cmp ? Math.round(cmp.getBoundingClientRect().height) : 0,
                            count: btns.length,
                            minW: btns.length ? Math.min(...btns.map(b => Math.round(b.getBoundingClientRect().width))) : 0,
                            minH: btns.length ? Math.min(...btns.map(b => Math.round(b.getBoundingClientRect().height))) : 0,
                            wrapSpread: tops.length ? Math.max(...tops) - Math.min(...tops) : 0,
                            scrollOverflow: mainRow ? mainRow.scrollWidth - mainRow.clientWidth : 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert row_390["cmpH"] <= 46 and row_390["count"] == 3 and 28 <= row_390["minW"] <= 36 and 28 <= row_390["minH"] <= 36 and row_390["wrapSpread"] <= 4 and row_390["scrollOverflow"] <= 1, row_390
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
                mob_a11y = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const posts = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'));
                        return {
                            count: posts.length,
                            allFeedArticle: posts.every(p => p.tagName === 'ARTICLE' && p.classList.contains('imp-feed-item') && Boolean(p.dataset.feedKey)),
                            nestedBad: posts.some(p => Boolean(p.querySelector('button button, [role="button"] button, [role="button"] a'))),
                            refreshCount: document.querySelectorAll('.w-slack-refresh-btn, [data-action="refresh-feed"], [data-action="refresh-thread"]').length,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_a11y["count"] > 0 and mob_a11y["allFeedArticle"] and not mob_a11y["nestedBad"] and mob_a11y["refreshCount"] == 0, mob_a11y

                # Mobile unified omnibox regression:
                # 1) registerFloatingHook pushes to live window.TMUX_FLOATING (not dead TMUX_FLOATING_HOOKS).
                # 2) Typing '/' on a bound mobile channel feed opens the menu, backspacing '/' closes it,
                #    and typing + submitting a normal message posts to the active channel feed (not Ask Agent).
                has_hook = (await call("Runtime.evaluate", {
                    "expression": "Array.isArray(window.TMUX_FLOATING) && window.TMUX_FLOATING.some(f => typeof f === 'function')",
                    "returnByValue": True,
                }))["result"]["value"]
                assert has_hook is True, "registerFloatingHook did not register into window.TMUX_FLOATING"
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] imp-composer [data-cmp-editor=\"1\"]')?.focus()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.05)
                await call("Input.insertText", {"text": "/"})
                slash_open = False
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const m = document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] .w-omni-menu'); return Boolean(m && !m.hidden); })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        slash_open = True
                        break
                    await asyncio.sleep(0.08)
                assert slash_open, "Typing '/' in bound mobile omnibox did not open menu"
                await call("Input.dispatchKeyEvent", {"type": "rawKeyDown", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Backspace", "code": "Backspace", "windowsVirtualKeyCode": 8})
                slash_closed = False
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const m = document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] .w-omni-menu'); const cmp = document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] imp-composer'); return Boolean(m && m.hidden && (cmp?.value || '').trim() === ''); })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        slash_closed = True
                        break
                    await asyncio.sleep(0.08)
                assert slash_closed, "Backspacing '/' in bound mobile omnibox left menu open"
                await call("Input.insertText", {"text": "mobile unified post after slash"})
                await asyncio.sleep(0.05)
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] imp-composer .imp-composer-btn')?.click()",
                    "returnByValue": True,
                })
                posted_in_feed = False
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item')).some(el => (el.textContent || '').includes('mobile unified post after slash')))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        posted_in_feed = True
                        break
                    await asyncio.sleep(0.1)
                assert posted_in_feed, "Submitting normal text after '/' -> Backspace hijacked or failed to post to active channel feed"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Slack mobile CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_mobile_bottom_edge_and_zero_dock_clearance() {
    if !require_chrome_or_skip("slack_mobile_test") {
        return;
    }
    let u = Ui::start_seeded(
        "slack_mobile_bottom.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;
    u.req("POST", "/api/tags", Some(r#"{"tag":"design"}"#), 200)
        .await;
    let p = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Design root post","author":"alice"}}"#),
            201,
        )
        .await;
    let pid = p["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{pid}","add":["design"]}}"#)),
        200,
    )
    .await;
    let rep = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r#"{{"kind":"post","body":{{"text":"Thread reply","author":"worker1","reply_to":"{pid}"}},"edges":["node:{pid}"]}}"#
            )),
            201,
        )
        .await;
    let rep_id = rep["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{rep_id}","dst":"node:{pid}","tags":["replies_to"]}}"#
        )),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:channels"}"#),
        200,
    )
    .await;
    let url = format!("http://{}/", u.addr);

    let py = r##"
import asyncio, json, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(40):
            time.sleep(0.15)
            try:
                port = open(f"{udir}/DevToolsActivePort").read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t for t in targets if t.get("type") == "page")["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevTools endpoint did not open"

        async def run():
            async with websockets.connect(ws_url) as ws:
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

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})

                async def snap():
                    res = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const appEl = document.querySelector('.app');
                            const mainEl = document.querySelector('.app > main');
                            const paneEl = document.querySelector('#stage .pane');
                            const layerEl = document.getElementById('floatingLayer');
                            const dockEl = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]');
                            const cmpEl = dockEl?.querySelector('imp-composer');
                            const appR = appEl?.getBoundingClientRect();
                            const mainR = mainEl?.getBoundingClientRect();
                            const paneR = paneEl?.getBoundingClientRect();
                            const dockR = dockEl?.getBoundingClientRect();
                            const cmpR = cmpEl?.getBoundingClientRect();
                            return {
                                innerW: window.innerWidth,
                                innerH: window.innerHeight,
                                isSlackMobileNav: document.body.classList.contains('is-slack-mobile-nav'),
                                hasNavChannelsBtn: Boolean(document.querySelector('[data-action="channel-nav-channels"]')),
                                hasDesignRow: Array.from(document.querySelectorAll('[data-channel-list] imp-row')).some(e => e.textContent.includes('design')),
                                paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(e => e.getAttribute('data-pane-kind')),
                                appPos: appEl ? getComputedStyle(appEl).position : '',
                                appBottom: appR ? Math.round(appR.bottom) : 0,
                                mainBottom: mainR ? Math.round(mainR.bottom) : 0,
                                paneBottom: paneR ? Math.round(paneR.bottom) : 0,
                                dockTop: dockR ? Math.round(dockR.top) : 0,
                                dockPadBottom: layerEl ? getComputedStyle(layerEl).bottom : '',
                                cmpBottomGap: appR && cmpR ? Math.round(appR.bottom - cmpR.bottom) : -1,
                                overflowX: document.documentElement.scrollWidth - window.innerWidth,
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    return res.get("result", {}).get("value")

                async def wait_for(pred, desc):
                    last = None
                    for _ in range(50):
                        last = await snap()
                        if isinstance(last, dict) and pred(last):
                            return last
                        await asyncio.sleep(0.12)
                    raise AssertionError(f"Timeout waiting for {desc}; last={last}")

                _rdy = False
                for _ in range(60):
                    _rr = await call("Runtime.evaluate", {
                        "expression": "window.location.protocol.startsWith('http') && document.readyState === 'complete' && typeof window.TMUX_RUN_CMD === 'function'",
                        "returnByValue": True,
                    })
                    if _rr.get("result", {}).get("value") is True:
                        _rdy = True
                        break
                    await asyncio.sleep(0.15)
                assert _rdy, "Slack mobile bottom-edge CDP page did not finish initial HTTP/runtime readiness"

                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 862, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True})
                await wait_for(lambda v: v["innerW"] == 443 and v["innerH"] == 862 and v["isSlackMobileNav"] and len(v["paneKinds"]) == 1 and v["hasNavChannelsBtn"], "slack mobile 443x862")
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]')?.click()", "returnByValue": True})
                await wait_for(lambda v: v["paneKinds"] == ["channels"] and v["hasDesignRow"], "channels 443x862")
                await call("Runtime.evaluate", {"expression": "Array.from(document.querySelectorAll('[data-channel-list] imp-row')).find(e => e.textContent.includes('design'))?.click()", "returnByValue": True})
                await wait_for(lambda v: v["paneKinds"] == ["channel-feed"] and v["appBottom"] == 862, "design channel-feed")

                for scheme in ("light", "dark"):
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
                    for (vw, vh) in ((443, 862), (443, 511)):
                        await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True})
                        v = await wait_for(lambda s: s["innerW"] == vw and s["innerH"] == vh and s["appBottom"] == vh and s["paneKinds"] == ["channel-feed"], f"{scheme} {vw}x{vh}")
                        assert v["appPos"] == "fixed" and v["appBottom"] == vh and v["mainBottom"] == vh and v["paneBottom"] <= v["dockTop"] + 2, f"[{scheme} {vw}x{vh}] {v}"
                        assert v["dockPadBottom"] == "12px" and 10 <= v["cmpBottomGap"] <= 22 and v["overflowX"] <= 0, f"[{scheme} {vw}x{vh}] {v}"

                # Verify safe-area inset propagation via --imp-bottom-chrome-h keeps .app/main flush at vh while adding +8px breathing room above safe-area
                sa = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        document.documentElement.style.setProperty('--imp-bottom-chrome-h', '24px');
                        const mainR = document.querySelector('.app > main')?.getBoundingClientRect();
                        const layerEl = document.getElementById('floatingLayer');
                        const padB = layerEl ? getComputedStyle(layerEl).bottom : '';
                        document.documentElement.style.removeProperty('--imp-bottom-chrome-h');
                        return { mainBottom: mainR ? Math.round(mainR.bottom) : 0, padB };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert sa["mainBottom"] == 511 and sa["padB"] == "32px", sa

                # Verify thread drilldown also has comfortable 12px dock bottom breathing room and extends flush to bottom edge
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"open-thread\"], .imp-feed-reply-btn')?.click()", "returnByValue": True})
                tv = await wait_for(lambda s: s["paneKinds"] == ["thread"], "thread view")
                assert tv["appPos"] == "fixed" and tv["appBottom"] == 511 and tv["mainBottom"] == 511 and tv["paneBottom"] <= tv["dockTop"] + 2, tv
                assert tv["dockPadBottom"] == "12px" and 10 <= tv["cmpBottomGap"] <= 22 and tv["overflowX"] <= 0, tv

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Slack mobile bottom-edge CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_feed_and_thread_density_dedup_cdp() {
    if !require_chrome_or_skip("slack_mobile_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_density_dedup.db",
        |s, _| {
            upsert_agent(s, "lead", "lead", None, None, None);
            upsert_agent(s, "worker1", "worker", None, None, None);
        },
        |mut c| {
            c.poll_ms = 20;
            c
        },
    )
    .await;

    let mut post_ids = Vec::new();
    for text in [
        "Testing; who responds to this?",
        "Let's see if lead can delegate work",
        "Another test for lead to delegate work",
        "Is anyone responding?",
        "Hello?",
    ] {
        let p = u
            .req(
                "POST",
                "/api/node",
                Some(&serde_json::json!({
                    "kind": "post",
                    "body": { "text": text, "author": "human" }
                }).to_string()),
                201,
            )
            .await;
        let pid = p["node"]["id"].as_str().unwrap().to_string();
        u.req(
            "POST",
            "/api/tags/apply",
            Some(&serde_json::json!({ "node_id": pid, "add": ["general"] }).to_string()),
            200,
        )
        .await;
        post_ids.push(pid);
    }

    // Add 2 consecutive replies by `lead` on post 0 (to verify both feed dedup & thread same-author grouping),
    // and 1 reply by `lead` on post 1 & post 2.
    for (idx, body) in [
        (0usize, "I'm here and listening!"),
        (0usize, "Second follow-up right after."),
        (1usize, "Delegating to @worker1 now."),
        (2usize, "Routed to worker1."),
    ] {
        let root = &post_ids[idx];
        let rep = u
            .req(
                "POST",
                "/api/node",
                Some(&serde_json::json!({
                    "kind": "post",
                    "body": { "text": body, "author": "lead", "reply_to": root },
                    "edges": [format!("node:{root}")]
                }).to_string()),
                201,
            )
            .await;
        let rid = rep["node"]["id"].as_str().unwrap().to_string();
        u.req(
            "POST",
            "/api/edge",
            Some(&serde_json::json!({
                "src": rid,
                "dst": format!("node:{root}"),
                "tags": ["replies_to"]
            }).to_string()),
            201,
        )
        .await;
    }

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let p_with_rep = post_ids[0].clone();
    let p_no_rep = post_ids[3].clone();

    let py = r##"
import asyncio, base64, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url, p_with_rep, p_no_rep = sys.argv[1], sys.argv[2], sys.argv[3]
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
shot_prefix = os.environ.get("IMP_TEST_SHOT_PREFIX", "after")
capture_only = os.environ.get("IMP_TEST_CAPTURE_ONLY", "") == "1"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=443,511", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                port = open(f"{udir}/DevToolsActivePort").read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal mid
                    mid += 1
                    rid = mid
                    await ws.send(json.dumps({"id": rid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == rid:
                            return msg.get("result", {})

                async def ev(expr):
                    return (await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})).get("result", {}).get("value")

                async def snap(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    data = (await call("Page.captureScreenshot", {"format": "png"}))["data"]
                    with open(os.path.join(shot_dir, f"{shot_prefix}_{name}"), "wb") as f:
                        f.write(base64.b64decode(data))

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})

                for _ in range(60):
                    ok = await ev(f"Boolean(document.querySelector('[data-post-id=\"{p_with_rep}\"] .imp-feed-reply-btn') && document.querySelector('[data-post-id=\"{p_no_rep}\"]'))")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "Seeded Slack posts did not render"

                # 1. Mobile 443x511 Light & Dark feed + thread density checks.
                for theme in ("light", "dark"):
                    await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                    await asyncio.sleep(0.15)
                    feed_m = await ev(f"""(() => {{
                        const posts = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'));
                        const byId = id => document.querySelector('[data-post-id="' + id + '"]');
                        const pw = byId({json.dumps(p_with_rep)});
                        const pn = byId({json.dumps(p_no_rep)});
                        const r = el => el ? Math.round(el.getBoundingClientRect().height * 10) / 10 : 0;
                        let maxGap = 0;
                        for (let i = 1; i < posts.length; i++) {{
                            const g = posts[i].getBoundingClientRect().top - posts[i - 1].getBoundingClientRect().bottom;
                            if (g > maxGap) maxGap = Math.round(g * 10) / 10;
                        }}
                        const pwTxt = pw ? pw.innerText : '';
                        const repMatches = (pwTxt.match(/\\b2 replies\\b/g) || []).length;
                        const pwFoot = pw?.querySelector('.imp-feed-foot');
                        const pwPrev = pw?.querySelector('.imp-feed-foot');
                        const pwPill = pw?.querySelector('.imp-feed-reply-btn');
                        const pwPrevBg = pwFoot ? getComputedStyle(pwFoot).backgroundColor : '';
                        const pnFoot = pn?.querySelector('.imp-feed-foot');
                        const pnHdrPill = pn?.querySelector('.imp-feed-hdr .imp-feed-reply-btn');
                        const hdrBtn = pw?.querySelector('.imp-feed-hdr button.imp-feed-author');
                        return {{
                            scrollW: document.documentElement.scrollWidth,
                            innerW: window.innerWidth,
                            pwH: r(pw),
                            pnH: r(pn),
                            pwHdrH: r(pw?.querySelector('.imp-feed-hdr')),
                            pwPrevH: r(pwPrev),
                            pwFootH: r(pwFoot),
                            hdrBtnPadTop: hdrBtn ? getComputedStyle(hdrBtn).paddingTop : '',
                            maxGap,
                            repMatches,
                            pillInsidePrev: Boolean(pwPrev && pwPill && pwPrev.contains(pwPill)),
                            pwPrevBg,
                            pnHasFoot: Boolean(pnFoot),
                            pnHasHdrReply: Boolean(pnHdrPill),
                        }};
                    }})()""")
                    await snap(f"443x511_feed_{theme}.png")
                    if not capture_only:
                        assert feed_m["scrollW"] <= feed_m["innerW"], (theme, feed_m)
                        assert feed_m["repMatches"] == 1, f"Duplicate reply count text on feed post ({theme}): {feed_m}"
                        assert feed_m["pillInsidePrev"], f"Reply pill should be merged into single inline thread row ({theme}): {feed_m}"
                        assert feed_m["pwPrevBg"] in ("rgba(0, 0, 0, 0)", "transparent"), f"Reply row should not be a heavy gray box ({theme}): {feed_m}"
                        assert feed_m["pwH"] <= 76, f"Feed post w/ reply too tall ({theme}): {feed_m}"
                        assert feed_m["pnH"] <= 54, f"0-reply feed post too tall ({theme}): {feed_m}"
                        assert not feed_m["pnHasFoot"] and feed_m["pnHasHdrReply"], f"0-reply post w/o tags should inline Reply on header with 0 footer ({theme}): {feed_m}"
                        assert feed_m["pwHdrH"] <= 22, f"Author header inflated by button padding bleed ({theme}): {feed_m}"
                        assert feed_m["maxGap"] <= 2.5, f"Excessive inter-message gap ({theme}): {feed_m}"

                # Open thread on p_with_rep (2 consecutive replies by `lead`) and verify compact thread spacing + same-author grouping.
                await ev("window.IMP.setTheme('light')")
                await ev(f"document.querySelector('[data-post-id=\"{p_with_rep}\"] .imp-feed-reply-btn')?.click()")
                for _ in range(40):
                    th_ok = await ev(f"Boolean(document.querySelector('.pane[data-pane-kind=\"thread\"] [data-root-post=\"{p_with_rep}\"]') && document.querySelectorAll('.imp-feed-item[data-reply-id]').length === 2)")
                    if th_ok:
                        break
                    await asyncio.sleep(0.12)
                assert th_ok, "Thread with 2 replies did not open"
                th_m = await ev("""(() => {
                    const root = document.querySelector('.imp-feed-item[data-root-post]');
                    const reps = Array.from(document.querySelectorAll('.imp-feed-item[data-reply-id]'));
                    const r = el => el ? Math.round(el.getBoundingClientRect().height * 10) / 10 : 0;
                    return {
                        rootH: r(root),
                        rootRadius: root ? getComputedStyle(root).borderRadius : '',
                        rep0H: r(reps[0]),
                        rep0PadBottom: reps[0] ? parseFloat(getComputedStyle(reps[0]).paddingBottom) : -1,
                        rep1H: r(reps[1]),
                        rep1PadTop: reps[1] ? parseFloat(getComputedStyle(reps[1]).paddingTop) : -1,
                        rep1Grouped: Boolean(reps[1]?.classList.contains('is-grouped')),
                        rep1HasHdr: Boolean(reps[1]?.querySelector('.imp-feed-hdr')),
                        gapBetweenReplies: reps.length >= 2 ? Math.round((reps[1].getBoundingClientRect().top - reps[0].getBoundingClientRect().bottom) * 10) / 10 : -1,
                    };
                })()""")
                await snap("443x511_thread_light.png")
                if not capture_only:
                    assert th_m["rootH"] <= 64 and th_m["rootRadius"] == "0px", th_m
                    assert th_m["rep0H"] <= 54 and th_m["rep0PadBottom"] <= 2.0, th_m
                    assert th_m["rep1Grouped"] and not th_m["rep1HasHdr"] and th_m["rep1H"] <= 34 and th_m["rep1PadTop"] <= 2.0, th_m
                    assert th_m["gapBetweenReplies"] <= 2.5, th_m

                # 2. Desktop 1440x900 Light & Dark checks.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False})
                await asyncio.sleep(0.25)
                for theme in ("light", "dark"):
                    await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                    await asyncio.sleep(0.15)
                    dm = await ev(f"""(() => {{
                        const pw = document.querySelector('[data-post-id="{p_with_rep}"]');
                        const pn = document.querySelector('[data-post-id="{p_no_rep}"]');
                        const r = el => el ? Math.round(el.getBoundingClientRect().height * 10) / 10 : 0;
                        const repMatches = ((pw?.innerText || '').match(/\\b2 replies\\b/g) || []).length;
                        return {{
                            scrollW: document.documentElement.scrollWidth,
                            innerW: window.innerWidth,
                            pwH: r(pw),
                            pnH: r(pn),
                            repMatches,
                        }};
                    }})()""")
                    await snap(f"1440x900_slack_{theme}.png")
                    if not capture_only:
                        assert dm["scrollW"] <= dm["innerW"] and dm["repMatches"] == 1 and dm["pwH"] <= 78 and dm["pnH"] <= 56, (theme, dm)

                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url, &p_with_rep, &p_no_rep]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Slack feed/thread density & dedup CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn channels_tablet_fast_thread_open_and_no_empty_thread_screen() {
    if !require_chrome_or_skip("channels_tablet_fast_thread_open") {
        return;
    }

    let u = Ui::start_seeded(
        "channels_tablet_regression.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    u.req("POST", "/api/tags", Some(r#"{"tag":"ui-polish"}"#), 200)
        .await;
    let p = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Tablet channel post for fast thread open","author":"alice"}}"#),
            201,
        )
        .await;
    let post_id = p["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{post_id}","add":["ui-polish"]}}"#)),
        200,
    )
    .await;
    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:channels"}"#),
        200,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, post_id = sys.argv[1], sys.argv[2]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=768,1024", f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                page = next(t for t in targets if t.get("type") == "page")
                ws_url = page["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    assert "exceptionDetails" not in r, r
                    return r["result"].get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": True, "hasTouch": True})
                for _ in range(60):
                    if await ev("window.location.protocol.startsWith('http') && document.readyState === 'complete' && document.documentElement.getAttribute('data-imp-boot') === 'ready' && typeof window.TMUX_RUN_CMD === 'function' && Boolean(document.querySelector('[data-widget=\"channel-feed\"]'))"):
                        break
                    await asyncio.sleep(0.12)

                # Navigate via '< Channels' -> '#ui-polish'
                await ev("document.querySelector('[data-action=\"channel-nav-channels\"]')?.click()")
                for _ in range(30):
                    if await ev("Boolean(document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"ui-polish\"]'))"):
                        break
                    await asyncio.sleep(0.08)
                await ev("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"ui-polish\"]')?.click()")
                for _ in range(30):
                    if await ev(f"Boolean(document.querySelector('[data-post-id=\"{post_id}\"]'))"):
                        break
                    await asyncio.sleep(0.08)

                # Measure thread open latency on tablet 768x1024 (until .w-slack-thread-root mounts)
                t_res = await ev(f"""(async () => {{
                    const t0 = performance.now();
                    const msg = document.querySelector('[data-post-id="{post_id}"]');
                    if (!msg) return {{ok: false, ms: -1}};
                    msg.click();
                    const syncReady = Boolean(document.querySelector('.w-slack-thread-root'));
                    let raf1Ms = 0;
                    await new Promise((r) => requestAnimationFrame(() => {{
                        raf1Ms = performance.now() - t0;
                        r();
                    }}));
                    while (performance.now() - t0 < 500) {{
                        if (document.querySelector('.w-slack-thread-root')) {{
                            return {{ ok: true, syncReady, raf1Ms, readyMs: performance.now() - t0 }};
                        }}
                        await new Promise((r) => setTimeout(r, 8));
                    }}
                    return {{ ok: false, syncReady, raf1Ms, readyMs: performance.now() - t0 }};
                }})()""")
                print(f"tablet_thread_open={t_res}", flush=True)
                assert t_res["ok"] and t_res["readyMs"] < 100.0, f"Tablet thread_open slow/failed: {t_res}"

                # Back out of thread on tablet 768x1024: must return directly to channel-feed, never stuck on 'No thread selected'
                close_res = await ev("""(async () => {
                    const t0 = performance.now();
                    const btn = document.querySelector('[data-widget="thread"] [data-action="channel-nav-back"]') || document.querySelector('[data-action="channel-close-thread"]');
                    if (!btn) return {ok: false, reason: 'missing back/close button'};
                    btn.click();
                    while (performance.now() - t0 < 500) {
                        const feed = document.querySelector('[data-widget="channel-feed"]');
                        if (feed) {
                            return {
                                ok: true,
                                readyMs: performance.now() - t0,
                                noThreadText: (document.body.innerText || '').includes('No thread selected'),
                            };
                        }
                        await new Promise((r) => setTimeout(r, 8));
                    }
                    return {
                        ok: false,
                        readyMs: performance.now() - t0,
                        noThreadText: (document.body.innerText || '').includes('No thread selected'),
                    };
                })()""")
                assert close_res["ok"] and not close_res["noThreadText"], f"Tablet back/close-thread failed: {close_res}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script_exclusive(py, &[&url, &post_id]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Channels tablet fast thread_open regression failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn channels_window_switch_transition_latency_and_frame_pacing_cdp() {
    if !require_chrome_or_skip("channels_window_switch_transition_latency_and_frame_pacing_cdp") {
        return;
    }

    let u = Ui::start_seeded(
        "channels_transition_perf.db",
        |s, _| {
            for i in 0..8usize {
                let id = if i == 0 { "lead".to_string() } else { format!("worker{i}") };
                let role = if i == 0 { "lead" } else { "worker" };
                upsert_agent(s, &id, role, None, None, None);
            }
            let caller = impromptu_store::human_caller();
            for i in 0..300usize {
                s.node_put(
                    &caller,
                    impromptu_store::NodePutReq {
                        id: Some(format!("fb-{i:04}")),
                        tags: vec!["feedback".into()],
                        body: json!({
                            "title": format!("Feedback item #{i}"),
                            "text": format!("Captured screenshot and DOM diagnostic payload #{i}."),
                            "surface": "usage",
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    for t in 0..35usize {
        u.req(
            "POST",
            "/api/tags",
            Some(&format!(r#"{{"tag":"chan-{t:02}"}}"#)),
            200,
        )
        .await;
    }
    let mut thread_root_id = String::new();
    for i in 0..150usize {
        let author = if i % 3 == 0 { "lead" } else { "worker1" };
        let body = json!({
            "kind": "post",
            "body": {
                "text": format!("Channel post #{i:03} — checking `window_switch:channels` @worker1 #chan-01\n```rust\nlet x = {i};\n```"),
                "author": author,
                "channel": "general"
            },
            "tags": ["general"]
        })
        .to_string();
        let res = u.req("POST", "/api/node", Some(&body), 201).await;
        thread_root_id = res["node"]["id"].as_str().unwrap().to_string();
    }
    for j in 0..60usize {
        let author = if j % 2 == 0 { "worker2" } else { "worker3" };
        let body = json!({
            "kind": "post",
            "body": {
                "text": format!("Thread reply #{j:02} with `inline_code` and status update."),
                "author": author,
                "channel": "general",
                "reply_to": thread_root_id,
                "thread_id": thread_root_id
            },
            "tags": ["general"],
            "edges": [format!("node:{thread_root_id}")]
        })
        .to_string();
        let rep = u.req("POST", "/api/node", Some(&body), 201).await;
        let rid = rep["node"]["id"].as_str().unwrap();
        u.req(
            "POST",
            "/api/edge",
            Some(&format!(
                r#"{{"src":"{rid}","dst":"node:{thread_root_id}","tags":["replies_to"]}}"#
            )),
            201,
        )
        .await;
    }

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
chrome_bin = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"
tmp_parent = (
    os.environ.get("TEST_TMPDIR")
    or os.environ.get("SWARM_TMP_ROOT")
    or os.environ.get("TMPDIR")
    or f"/tmp/swarm-{os.getuid()}"
)
os.makedirs(tmp_parent, exist_ok=True)

with tempfile.TemporaryDirectory(prefix="imp_cdp_ch_sw_", dir=tmp_parent, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            chrome_bin,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--window-size=1440,900",
            f"--user-data-dir={udir}",
            "--remote-debugging-port=0",
            url,
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        ws_url = None
        for _ in range(100):
            line = p.stderr.readline()
            if "DevTools listening on " in line:
                ws_url = line.split("DevTools listening on ", 1)[1].strip()
                break
        assert ws_url, "Chrome DevTools listening line not found"
        port = ws_url.split(":", 2)[2].split("/", 1)[0]
        targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=3).read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=32 * 1024 * 1024) as ws:
                rid = 0
                errs = []

                async def call(m, params=None):
                    nonlocal rid
                    rid += 1
                    cid = rid
                    await ws.send(json.dumps({"id": cid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    r = await asyncio.wait_for(
                        call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}),
                        timeout=12.0,
                    )
                    assert "exceptionDetails" not in r, r.get("exceptionDetails")
                    return (r.get("result") or {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")

                cases = [
                    ("desktop_dark", 1440, 900, False, "dark"),
                    ("desktop_light", 1440, 900, False, "light"),
                    ("desktop_1280_dark", 1280, 800, False, "dark"),
                    ("tablet_dark", 768, 1024, True, "dark"),
                    ("mobile_dark", 390, 844, True, "dark"),
                ]
                failures = []
                for label, w, h, is_mob, theme in cases:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": w, "height": h, "deviceScaleFactor": 1, "mobile": is_mob, "hasTouch": is_mob,
                    })
                    await call("Page.navigate", {"url": url})
                    for _ in range(80):
                        if await ev("document.readyState === 'complete' && Boolean(window.IMP) && document.querySelectorAll('.w-win-tab').length > 0"):
                            break
                        await asyncio.sleep(0.05)
                    await ev(f"localStorage.setItem('impromptu_theme', '{theme}'); document.documentElement.setAttribute('data-theme', '{theme}');")
                    await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                    await asyncio.sleep(0.35)

                    cold = await ev("""(async () => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Channels');
                        const times = [];
                        let stop = false;
                        function pump(now) {
                            times.push(now);
                            if (!stop) requestAnimationFrame(pump);
                        }
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const t0 = performance.now();
                        requestAnimationFrame(pump);
                        tab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(r));
                        const raf1Ms = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 450));
                        stop = true;
                        let maxDt = 0;
                        const dts = [];
                        for (let i = 1; i < times.length; i++) {
                            const dt = times[i] - times[i - 1];
                            dts.push(Number(dt.toFixed(1)));
                            if (dt > maxDt) maxDt = dt;
                        }
                        const sortedDts = dts.slice().sort((a, b) => a - b);
                        const medianDt = sortedDts.length ? sortedDts[Math.floor(sortedDts.length / 2)] : 0;
                        const sc = document.querySelector('[data-widget="channel-feed"] .imp-mf-scroller');
                        const distFromBottom = sc ? Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop) : -1;
                        return {
                            syncMs: Number(syncMs.toFixed(1)),
                            raf1Ms: Number(raf1Ms.toFixed(1)),
                            maxDt: Number(maxDt.toFixed(1)),
                            medianDt: Number(medianDt.toFixed(1)),
                            dts: dts.slice(0, 12),
                            posts: document.querySelectorAll('[data-widget="channel-feed"] article.imp-feed-item').length,
                            channels: document.querySelectorAll('[data-widget="channels"] [data-channel-tag]').length,
                            distFromBottom: Number(distFromBottom.toFixed(1)),
                        };
                    })()""")

                    await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Impromptu')?.click()")
                    await asyncio.sleep(0.25)

                    warm = await ev("""(async () => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Channels');
                        const times = [];
                        let stop = false;
                        function pump(now) {
                            times.push(now);
                            if (!stop) requestAnimationFrame(pump);
                        }
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const t0 = performance.now();
                        requestAnimationFrame(pump);
                        tab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(r));
                        const raf1Ms = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 450));
                        stop = true;
                        let maxDt = 0;
                        const dts = [];
                        for (let i = 1; i < times.length; i++) {
                            const dt = times[i] - times[i - 1];
                            dts.push(Number(dt.toFixed(1)));
                            if (dt > maxDt) maxDt = dt;
                        }
                        const sortedDts = dts.slice().sort((a, b) => a - b);
                        const medianDt = sortedDts.length ? sortedDts[Math.floor(sortedDts.length / 2)] : 0;
                        const sc = document.querySelector('[data-widget="channel-feed"] .imp-mf-scroller');
                        const distFromBottom = sc ? Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop) : -1;
                        return {
                            syncMs: Number(syncMs.toFixed(1)),
                            raf1Ms: Number(raf1Ms.toFixed(1)),
                            maxDt: Number(maxDt.toFixed(1)),
                            medianDt: Number(medianDt.toFixed(1)),
                            dts: dts.slice(0, 12),
                            posts: document.querySelectorAll('[data-widget="channel-feed"] article.imp-feed-item').length,
                            channels: document.querySelectorAll('[data-widget="channels"] [data-channel-tag]').length,
                            distFromBottom: Number(distFromBottom.toFixed(1)),
                        };
                    })()""")

                    thread_open = None
                    if label == "mobile_dark":
                        thread_open = await ev("""(async () => {
                            const posts = Array.from(document.querySelectorAll('[data-widget="channel-feed"] article.imp-feed-item[data-post-id]'));
                            const target = posts[posts.length - 1];
                            if (!target) return { ok: false, reason: 'no_post' };
                            const t0 = performance.now();
                            target.click();
                            const syncMs = performance.now() - t0;
                            await new Promise(r => requestAnimationFrame(r));
                            const raf1Ms = performance.now() - t0;
                            const end = performance.now() + 1200;
                            while (performance.now() < end) {
                                if (document.querySelector('[data-widget="thread"] .w-slack-thread-root') &&
                                    document.querySelectorAll('[data-widget="thread"] article.imp-feed-item').length >= 10) break;
                                await new Promise(r => setTimeout(r, 8));
                            }
                            const settleMs = performance.now() - t0;
                            const replies = document.querySelectorAll('[data-widget="thread"] article.imp-feed-item').length;
                            return {
                                ok: Boolean(document.querySelector('[data-widget="thread"] .w-slack-thread-root')) && replies >= 10,
                                replies,
                                syncMs: Number(syncMs.toFixed(1)),
                                raf1Ms: Number(raf1Ms.toFixed(1)),
                                settleMs: Number(settleMs.toFixed(1)),
                            };
                        })()""")

                    project_work = await ev("""(async () => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(x => x.textContent?.trim() === 'Project Work');
                        if (!tab) return { ok: false, reason: 'no_tab' };
                        const times = [];
                        let stop = false;
                        function pump(now) {
                            times.push(now);
                            if (!stop) requestAnimationFrame(pump);
                        }
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const t0 = performance.now();
                        requestAnimationFrame(pump);
                        tab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(r));
                        const raf1Ms = performance.now() - t0;
                        await new Promise(r => setTimeout(r, 450));
                        stop = true;
                        let maxDt = 0;
                        const dts = [];
                        for (let i = 1; i < times.length; i++) {
                            const dt = times[i] - times[i - 1];
                            dts.push(Number(dt.toFixed(1)));
                            if (dt > maxDt) maxDt = dt;
                        }
                        return {
                            ok: document.querySelectorAll('#stage .pane[data-pane-id]').length >= 1,
                            syncMs: Number(syncMs.toFixed(1)),
                            raf1Ms: Number(raf1Ms.toFixed(1)),
                            maxDt: Number(maxDt.toFixed(1)),
                        };
                    })()""")

                    print(json.dumps({"label": label, "cold": cold, "warm": warm, "thread_open": thread_open, "project_work": project_work}), flush=True)
                    if not (cold["syncMs"] <= 55.0 and cold["raf1Ms"] < 100.0 and cold["maxDt"] <= 34.0 and cold["posts"] >= 20 and cold["distFromBottom"] <= 4.0):
                        failures.append(f"{label} cold: {cold}")
                    if not (warm["syncMs"] <= 45.0 and warm["raf1Ms"] < 100.0 and warm["maxDt"] <= 34.0 and warm["posts"] >= 20 and warm["distFromBottom"] <= 4.0):
                        failures.append(f"{label} warm: {warm}")
                    if thread_open is not None and not (thread_open["ok"] and thread_open["syncMs"] <= 10.0 and thread_open["raf1Ms"] < 100.0 and thread_open["settleMs"] < 250.0 and thread_open["replies"] >= 10):
                        failures.append(f"{label} thread_open: {thread_open}")
                    if project_work is not None and not (project_work["ok"] and project_work["syncMs"] <= 75.0 and project_work["raf1Ms"] < 100.0 and project_work["maxDt"] <= 34.0):
                        failures.append(f"{label} project_work: {project_work}")
                assert not errs, f"JS runtime errors: {errs}"
                assert not failures, "Channels window_switch regressed:\n" + "\n".join(failures)

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script_exclusive(py, &[&url]).await else {
        u.end().await;
        return;
    };
    println!(
        "channels_transition metrics:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
    u.end().await;
    assert!(
        out.status.success(),
        "channels_window_switch_transition_latency_and_frame_pacing_cdp failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

