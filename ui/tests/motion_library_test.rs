//! Chrome CDP + bundle tests for Linear-style `ui/components/motion.ts`:
//! exit-before-hide/remove, rapid open/close interruption safety,
//! interruptible `animateScroll`, `acPopup` instant gate, and `prefers-reduced-motion`.

mod common;

use common::*;

fn seed_motion(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        Some("coordinating"),
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
}

#[tokio::test]
async fn motion_library_exit_interruption_scroll_and_reduced_motion_cdp() {
    let (u, _, _store) = Ui::start_seeded("motion_cdp.db", seed_motion, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert!(st.is_object());
    let js_res = agent_test_common::http::raw_http(u.addr, "GET", "/components.js", &[], None).await;
    assert_eq!(js_res.status, 200);
    let js = js_res.body();
    for sym in [
        "IMP_MOTION",
        "animateEnter",
        "animateDismiss",
        "animateHeight",
        "animateScroll",
        "animateIconAction",
        "attachSlidingIndicator",
        "attachSwipePager",
        "animateFlip",
        "cancelMotion",
        "prefersReducedMotion",
    ] {
        assert!(js.contains(sym), "/components.js missing symbol {sym}");
    }

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]

swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1280,900",
            base_url,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(
            urllib.request.urlopen(
                ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list"
            ).read()
        )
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
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("DOM.enable")

                diag = {}
                ready = False
                for _ in range(50):
                    diag = (await call("Runtime.evaluate", {
                        "expression": "({ hasImp: Boolean(window.IMP), hasComp: Boolean(window.IMP_COMPONENTS), hasMotion: Boolean(window.IMP_COMPONENTS?.motion), hasAnimate: typeof window.IMP_COMPONENTS?.motion?.animateEnter, hasMenu: Boolean(window.IMP_COMPONENTS?.createMenu), hasPopup: Boolean(window.IMP_COMPONENTS?.createPopup) })",
                        "returnByValue": True,
                    }))["result"]["value"]
                    ready = bool(diag and diag.get("hasComp") and diag.get("hasMotion") and diag.get("hasAnimate") == "function" and diag.get("hasMenu") and diag.get("hasPopup"))
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, f"IMP_COMPONENTS.motion did not initialize (diag={diag!r}, errs={errs})"

                # 1. Verify Linear spring curves & API surface + exit-before-hide on ImpMenu & ImpPopup + rapid reopen interruption.
                r1_raw = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const ui = window.IMP.ui();
                        const m = ui.motion;
                        const anchor = document.createElement('button');
                        anchor.id = 'm-anchor';
                        anchor.textContent = 'Trigger';
                        document.body.appendChild(anchor);

                        const menu = ui.createMenu({
                            anchor,
                            items: [{ id: 'a', label: 'Action A' }, { id: 'b', label: 'Action B' }],
                        });
                        document.body.appendChild(menu);
                        menu.open(anchor);
                        const openActiveCount = menu.getAnimations().length;

                        // Close triggers exit animation before setting hidden=true.
                        menu.close(false);
                        const midClose = {
                            isOpen: menu.isOpen(),
                            hiddenImmediate: menu.hidden,
                            leavingFlag: menu.dataset.motionLeaving || '',
                            hasLeavingClass: menu.classList.contains('is-leaving'),
                            exitAnims: menu.getAnimations().length,
                        };

                        // Rapidly re-open mid-dismiss: must abort pending hide!
                        menu.open(anchor);
                        const afterReopen = {
                            isOpen: menu.isOpen(),
                            hidden: menu.hidden,
                            leavingFlag: menu.dataset.motionLeaving || '',
                        };
                        await new Promise((r) => setTimeout(r, 240));
                        const afterWait = {
                            isOpen: menu.isOpen(),
                            hidden: menu.hidden,
                        };

                        // Clean full close settles to hidden=true.
                        menu.close(false);
                        await new Promise((r) => setTimeout(r, 240));
                        const afterSettle = {
                            isOpen: menu.isOpen(),
                            hidden: menu.hidden,
                            leavingFlag: menu.dataset.motionLeaving || '',
                        };

                        // Popup exit-before-hide + waitForClose.
                        const pop = ui.createPopup({ title: 'Modal', width: '320px', open: false });
                        document.body.appendChild(pop);
                        pop.open(anchor);
                        const popOpenAnims = (pop.cardEl?.getAnimations().length || 0) + pop.getAnimations().length;
                        pop.close();
                        const popMid = {
                            isOpen: pop.isOpen(),
                            hiddenImmediate: pop.hasAttribute('hidden'),
                            leavingFlag: pop.dataset.motionLeaving || '',
                        };
                        await pop.waitForClose();
                        const popSettled = {
                            hiddenAfter: pop.hasAttribute('hidden'),
                            leavingAfter: pop.dataset.motionLeaving || '',
                        };

                        // Toast exit-before-remove via W['toast'] (window.TMUX_TOAST).
                        window.TMUX_TOAST('Saved motion', 'ok', 4000);
                        const toastEl = document.querySelector('#floatingLayer [data-widget-kind="toast"] imp-toast, #imp-toast-stack imp-toast');
                        if (toastEl) toastEl.click();
                        const toastMid = toastEl ? {
                            connectedImmediately: toastEl.isConnected,
                            leavingClass: toastEl.classList.contains('is-leaving'),
                        } : null;
                        await new Promise((r) => setTimeout(r, 240));
                        const toastRemoved = toastEl ? !toastEl.isConnected : true;

                        // Section animateHeight smooth collapse/expand.
                        const sec = ui.createSection({
                            title: 'Motion Section',
                            collapsed: false,
                            content: Object.assign(document.createElement('div'), { textContent: 'Line 1 Line 2 Line 3' }),
                        });
                        document.body.appendChild(sec);
                        const secBody = sec.querySelector('.imp-section-body');
                        const secBtn = sec.querySelector('.imp-section-toggle');
                        secBtn?.click();
                        const secMidCollapse = {
                            expandedAttr: secBtn?.getAttribute('aria-expanded'),
                            bodyAnims: secBody?.getAnimations().length || 0,
                            leavingFlag: secBody?.dataset.motionLeaving || '',
                        };
                        await new Promise((r) => setTimeout(r, 260));
                        const secCollapsed = secBody?.hidden;
                        const secLeavingCleared = (secBody?.dataset.motionLeaving || '') === '';
                        secBtn?.click();
                        const secMidExpand = {
                            expandedAttr: secBtn?.getAttribute('aria-expanded'),
                            hiddenAfterReopen: secBody?.hidden,
                        };
                        await new Promise((r) => setTimeout(r, 260));

                        // animateHeight with hiddenClass option (P1 #2 + P2 #5).
                        const hcBox = document.createElement('div');
                        hcBox.style.padding = '8px';
                        hcBox.textContent = 'Collapsible inline form';
                        document.body.appendChild(hcBox);
                        const hcPromise = m.animateHeight(hcBox, false, { durationMs: 160, hiddenClass: 'hidden' });
                        const hcLeavingDuring = hcBox.dataset.motionLeaving || '';
                        await hcPromise;
                        const hcAfter = {
                            hasHiddenClass: hcBox.classList.contains('hidden'),
                            hiddenProp: hcBox.hidden,
                            leavingAfter: hcBox.dataset.motionLeaving || '',
                        };
                        hcBox.remove();

                        // Composer emojiPop exit-before-hidden while acPopup stays instant.
                        const cmp = ui.createComposer({ placeholder: 'Test', rich: true });
                        document.body.appendChild(cmp);
                        const emojiBtn = cmp.querySelector('[data-cmp-act="emoji"]');
                        const emojiPop = cmp.querySelector('[data-cmp-emoji-pop]');
                        const acPop = cmp.querySelector('[data-cmp-ac]');
                        emojiBtn?.click();
                        const emojiOpened = !emojiPop?.classList.contains('hidden');
                        emojiBtn?.click();
                        const emojiMid = {
                            stillVisibleDuringExit: !emojiPop?.classList.contains('hidden'),
                            leavingFlag: emojiPop?.dataset.motionLeaving || '',
                            anims: emojiPop?.getAnimations().length || 0,
                            popClass: emojiPop?.className || '',
                        };
                        await new Promise((r) => setTimeout(r, 220));
                        const emojiHiddenAfter = emojiPop?.classList.contains('hidden');
                        const acGate = acPop?.getAttribute('data-motion-gate');

                        sec.remove();
                        cmp.remove();
                        menu.remove();
                        pop.remove();
                        anchor.remove();
                        return {
                            springLinear: m.easing.springLinear.startsWith('linear('),
                            springSettled: m.easing.springSettled.startsWith('linear('),
                            openActiveCount,
                            midClose,
                            afterReopen,
                            afterWait,
                            afterSettle,
                            popOpenAnims,
                            popMid,
                            popSettled,
                            toastMid,
                            toastRemoved,
                            secMidCollapse,
                            secCollapsed,
                            secLeavingCleared,
                            secMidExpand,
                            hcLeavingDuring,
                            hcAfter,
                            emojiOpened,
                            emojiMid,
                            emojiHiddenAfter,
                            acGate,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert "value" in r1_raw.get("result", {}), f"r1 threw: {r1_raw!r}"
                r1 = r1_raw["result"]["value"]

                assert r1["springLinear"] and r1["springSettled"], r1
                assert r1["openActiveCount"] >= 1, r1
                assert r1["midClose"]["isOpen"] is False, r1
                assert r1["midClose"]["hiddenImmediate"] is False, r1
                assert r1["midClose"]["leavingFlag"] == "1" and r1["midClose"]["hasLeavingClass"] is True, r1
                assert r1["midClose"]["exitAnims"] >= 1, r1
                assert r1["afterReopen"]["isOpen"] is True and r1["afterReopen"]["hidden"] is False and r1["afterReopen"]["leavingFlag"] == "", r1
                assert r1["afterWait"]["isOpen"] is True and r1["afterWait"]["hidden"] is False, r1
                assert r1["afterSettle"]["isOpen"] is False and r1["afterSettle"]["hidden"] is True and r1["afterSettle"]["leavingFlag"] == "", r1
                assert r1["popOpenAnims"] >= 1, r1
                assert r1["popMid"]["isOpen"] is False and r1["popMid"]["hiddenImmediate"] is False and r1["popMid"]["leavingFlag"] == "1", r1
                assert r1["popSettled"]["hiddenAfter"] is True and r1["popSettled"]["leavingAfter"] == "", r1
                if r1["toastMid"] is not None:
                    assert r1["toastMid"]["connectedImmediately"] is True and r1["toastMid"]["leavingClass"] is True, r1
                    assert r1["toastRemoved"] is True, r1
                assert r1["secMidCollapse"]["expandedAttr"] == "false" and r1["secMidCollapse"]["bodyAnims"] >= 1 and r1["secMidCollapse"]["leavingFlag"] == "1", r1
                assert r1["secCollapsed"] is True and r1["secLeavingCleared"] is True, r1
                assert r1["secMidExpand"]["expandedAttr"] == "true" and r1["secMidExpand"]["hiddenAfterReopen"] is False, r1
                assert r1["hcLeavingDuring"] == "1" and r1["hcAfter"]["hasHiddenClass"] is True and r1["hcAfter"]["hiddenProp"] is False and r1["hcAfter"]["leavingAfter"] == "", r1
                assert r1["emojiOpened"] is True and r1["emojiMid"]["stillVisibleDuringExit"] is True and r1["emojiMid"]["leavingFlag"] == "1", r1
                assert r1["emojiHiddenAfter"] is True and r1["acGate"] == "instant", r1

                # 2. Interruptible smooth scroll: wheel event cancels animateScroll & real feed_scroll jumpBtn cleanly.
                r2 = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const m = window.IMP.ui().motion;
                        const box = document.createElement('div');
                        box.style.cssText = 'position:fixed;top:10px;left:10px;width:240px;height:160px;overflow:auto;z-index:9999;';
                        const inner = document.createElement('div');
                        inner.style.height = '1800px';
                        box.appendChild(inner);
                        document.body.appendChild(box);
                        const p = m.animateScroll(box, { top: 1200, durationMs: 320 });
                        await new Promise((r) => setTimeout(r, 45));
                        const midTop = box.scrollTop;
                        box.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
                        const res = await p;
                        const stoppedTop = box.scrollTop;
                        await new Promise((r) => setTimeout(r, 120));
                        const afterTop = box.scrollTop;
                        box.remove();

                        // Real <imp-message-feed> jumpBtn smooth scroll + wheel interruption (P1 #1).
                        const mf = window.IMP_COMPONENTS.createMessageFeed({
                            items: Array.from({ length: 40 }, (_, i) => ({
                                key: `m-${i}`,
                                author: 'agent',
                                body: `Message row ${i} with enough content to overflow`,
                            })),
                        });
                        mf.style.cssText = 'position:fixed;top:10px;left:280px;width:260px;height:160px;z-index:9999;';
                        document.body.appendChild(mf);
                        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const fsScroller = mf.scroller;
                        const jumpBtn = mf.querySelector('[data-mf-jump-latest]');
                        fsScroller.scrollTop = 0;
                        fsScroller.dispatchEvent(new Event('scroll'));
                        jumpBtn.click();
                        const stuckDuring = mf.stuckToBottom;
                        await new Promise((r) => setTimeout(r, 50));
                        const jumpMidTop = fsScroller.scrollTop;
                        fsScroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -50, bubbles: true }));
                        await new Promise((r) => setTimeout(r, 120));
                        const jumpAfterWheel = {
                            top: fsScroller.scrollTop,
                            stuckToBottom: mf.stuckToBottom,
                        };
                        mf.remove();
                        return { midTop, res, stoppedTop, afterTop, stuckDuring, jumpMidTop, jumpAfterWheel };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert r2["midTop"] > 0 and r2["midTop"] < 1200, r2
                assert r2["res"]["cancelled"] is True and r2["res"]["finished"] is False, r2
                assert abs(r2["afterTop"] - r2["stoppedTop"]) <= 1, r2
                assert r2["stuckDuring"] is True and r2["jumpMidTop"] > 0 and r2["jumpMidTop"] < 1800, r2
                assert r2["jumpAfterWheel"]["stuckToBottom"] is False and r2["jumpAfterWheel"]["top"] < 1800, r2

                # 3. Reduced motion collapses animations to instant and runs dismiss cleanup synchronously.
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
                })
                r3 = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const ui = window.IMP.ui();
                        const m = ui.motion;
                        const anchor = document.createElement('button');
                        document.body.appendChild(anchor);
                        const menu = ui.createMenu({
                            anchor,
                            items: [{ id: 'x', label: 'X' }],
                        });
                        document.body.appendChild(menu);
                        menu.open(anchor);
                        const animsInReduced = menu.getAnimations().length;
                        menu.close(false);
                        const hiddenSync = menu.hidden;
                        menu.remove();
                        anchor.remove();
                        return {
                            reduced: m.prefersReducedMotion(),
                            animsInReduced,
                            hiddenSync,
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert r3["reduced"] is True and r3["animsInReduced"] == 0 and r3["hiddenSync"] is True, r3
                assert not errs, f"Unexpected page errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
"#;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Motion library CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn motion_interactions_swipe_indicator_icons_flip_and_reduced_motion_cdp() {
    if !common::require_chrome_or_skip("motion_library_test") {
        return;
    }

    let (u, _, _store) = Ui::start_seeded("motion_interactions_cdp.db", seed_motion, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let py = r##"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1280,820",
            base_url,
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(
            urllib.request.urlopen(
                ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list"
            ).read()
        )
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=16_000_000) as ws:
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
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    res = await call("Runtime.evaluate", {
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    assert "exceptionDetails" not in res, res
                    return res.get("result", {}).get("value")

                async def snap(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    img = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, f"{name}.png"), "wb") as f:
                        f.write(base64.b64decode(img["data"]))

                await call("Runtime.enable")
                await call("Page.enable")
                await call("DOM.enable")

                # Wait for full boot + window tabs + motion 4 new primitives.
                boot = None
                for _ in range(80):
                    boot = await ev("""(() => {
                        const m = window.IMP_COMPONENTS?.motion;
                        const tabs = document.querySelector('.w-win-tabs');
                        const ind = tabs?.querySelector('.imp-sliding-indicator.w-win-tab-indicator');
                        return {
                            ok: Boolean(
                                m &&
                                typeof m.animateIconAction === 'function' &&
                                typeof m.attachSlidingIndicator === 'function' &&
                                typeof m.attachSwipePager === 'function' &&
                                typeof m.animateFlip === 'function' &&
                                tabs && ind && ind.classList.contains('is-ready')
                            ),
                            tabCount: tabs ? tabs.querySelectorAll('.w-win-tab').length : 0,
                        };
                    })()""")
                    if boot and boot.get("ok") and boot.get("tabCount", 0) >= 2:
                        break
                    await asyncio.sleep(0.1)
                assert boot and boot.get("ok"), f"Motion 4 primitives / window tab indicator failed to boot: {boot!r}, errs={errs}"

                # 1. Desktop window tab sliding indicator is visible (non-transparent accent) and glides on tab switch.
                win_ind = await ev("""(async () => {
                    const tabs = document.querySelector('.w-win-tabs');
                    const ind = tabs.querySelector('.imp-sliding-indicator.w-win-tab-indicator');
                    const bg = getComputedStyle(ind).backgroundColor;
                    const beforeTx = ind.style.transform;
                    const allTabs = Array.from(tabs.querySelectorAll('.w-win-tab'));
                    const target = allTabs.find(t => !t.classList.contains('active'));
                    target.click();
                    await new Promise(r => setTimeout(r, 80));
                    const afterTx = ind.style.transform;
                    return {
                        readyAttr: tabs.dataset.indicatorReady,
                        bg,
                        beforeTx,
                        afterTx,
                        moved: beforeTx !== afterTx,
                    };
                })()""")
                assert win_ind["readyAttr"] == "1", win_ind
                assert win_ind["bg"] not in ("rgba(0, 0, 0, 0)", "transparent", ""), win_ind
                assert win_ind["moved"] is True, win_ind

                # 2. Icon micro-animations: gear-spin on Settings click, bug-scurry on Feedback open, icon-swap on Theme toggle, FLIP settle.
                icons_res = await ev("""(async () => {
                    const m = window.IMP_COMPONENTS.motion;
                    // Theme toggle icon-swap WAAPI animation
                    const themeBtn = document.querySelector('[data-widget="theme-toggle"]');
                    themeBtn.click();
                    const themeSvg = themeBtn.querySelector('svg');
                    const themeAnims = themeSvg ? themeSvg.getAnimations().length : 0;

                    // Feedback bug-scurry busy animation while modal opens
                    const fbBtn = document.querySelector('button[data-action="mobile-feedback"]');
                    if (window.IMP_FEEDBACK?.open) {
                        window.IMP_FEEDBACK.open();
                    }
                    const bugAnimDuring = fbBtn ? fbBtn.dataset.impIconAnim || '' : '';
                    const bugBusyDuring = fbBtn ? fbBtn.getAttribute('aria-busy') || '' : '';
                    await new Promise(r => setTimeout(r, 520));
                    const bugAnimAfter = fbBtn ? fbBtn.dataset.impIconAnim || '' : '';
                    if (window.IMP_FEEDBACK?.close) window.IMP_FEEDBACK.close();

                    // Settings gear-spin busy animation + settle
                    const setBtn = document.querySelector('#settingsBtn, .w-settings-btn');
                    const gearHandle = m.animateIconAction(setBtn, 'gear-spin', { mode: 'busy', minDurationMs: 120 });
                    const gearDuring = setBtn.dataset.impIconAnim || '';
                    const gearBusy = setBtn.getAttribute('aria-busy') || '';
                    gearHandle.stop();
                    await new Promise(r => setTimeout(r, 200));
                    const gearAfter = setBtn.dataset.impIconAnim || '';

                    // FLIP drop/reorder settle launches WAAPI transform animation
                    const box = document.createElement('div');
                    box.style.cssText = 'position:fixed;left:40px;top:40px;width:80px;height:40px;';
                    document.body.appendChild(box);
                    let flipAnims = 0;
                    const flipP = m.animateFlip(box, () => { box.style.left = '180px'; }, { durationMs: 180 });
                    flipAnims = box.getAnimations().length;
                    const flipOut = await flipP;
                    box.remove();

                    return {
                        themeAnims,
                        bugAnimDuring,
                        bugBusyDuring,
                        bugAnimAfter,
                        gearDuring,
                        gearBusy,
                        gearAfter,
                        flipAnims,
                        flipFinished: flipOut.finished,
                    };
                })()""")
                assert icons_res["themeAnims"] >= 1, icons_res
                assert icons_res["bugAnimDuring"] == "bug-scurry" and icons_res["bugBusyDuring"] == "true", icons_res
                assert icons_res["bugAnimAfter"] == "", icons_res
                assert icons_res["gearDuring"] == "gear-spin" and icons_res["gearBusy"] == "true", icons_res
                assert icons_res["gearAfter"] == "", icons_res
                assert icons_res["flipAnims"] >= 1 and icons_res["flipFinished"] is True, icons_res

                # 3. Mobile 443x511: switch to multi-pane Models/Agents window and test continuous 1:1 swipe pager,
                #    sliding indicator tracking, rubber-band edge, <=20px OS edge guard, and inner horizontal-scroller yield!
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443,
                    "height": 511,
                    "deviceScaleFactor": 2,
                    "mobile": True,
                })
                await asyncio.sleep(0.25)

                # Switch to Models window (multi-pane on phone: 2+ pane pills).
                sw_ok = await ev("""(async () => {
                    const snap = window.IMP_TMUX_STATE?.();
                    const sess = snap?.state?.sessions?.find(s => s.id === snap?.state?.active_session) || snap?.state?.sessions?.[0];
                    const multi = sess?.windows?.find(w => {
                        const panes = window.IMP?.extractPanes?.(w.root) || [];
                        return panes.length >= 2 && !panes.some(p => p.kind === 'channels');
                    });
                    if (!multi) return { ok: false };
                    await window.TMUX_RUN_CMD({ cmd: 'select-window', target: multi.id });
                    for (let i = 0; i < 40; i++) {
                        const pills = document.querySelectorAll('.pane-switcher-tabs .pane-pill');
                        if (pills.length >= 2) {
                            const firstId = pills[0].dataset.paneId;
                            if (!pills[0].classList.contains('active') && firstId) {
                                await window.TMUX_RUN_CMD({ cmd: 'select-pane', target: firstId });
                                await new Promise(r => setTimeout(r, 120));
                            }
                            return { ok: true, winName: multi.name, pillCount: pills.length };
                        }
                        await new Promise(r => setTimeout(r, 80));
                    }
                    return { ok: false };
                })()""")
                assert sw_ok and sw_ok.get("ok"), f"Could not activate multi-pane window on mobile: {sw_ok!r}"
                await snap("01_mobile_before_swipe")

                # Test (a) <=20px OS edge guard, (b) inner horizontal scroller yield, (c) rubber-band at pane 0,
                # (d) 1:1 mid-swipe tracking + sliding indicator live progress, (e) swipe commit to pane 1!
                swipe_res = await ev("""(async () => {
                    const body = document.querySelector('#stage .pane-stage-body');
                    const tabs = document.querySelector('.pane-switcher-tabs');
                    const ind = document.querySelector('.pane-switcher .imp-sliding-indicator.pane-switcher-indicator');
                    const pills = Array.from(tabs.querySelectorAll('.pane-pill'));
                    const p0Id = pills[0].dataset.paneId;
                    const p1Id = pills[1].dataset.paneId;

                    const firePtr = (target, type, x, y, id = 11) => {
                        target.dispatchEvent(new PointerEvent(type, {
                            bubbles: true, cancelable: true, pointerType: 'touch', isPrimary: true,
                            pointerId: id, clientX: x, clientY: y,
                        }));
                    };

                    // (a) OS back-edge guard (start at x=10 <= 20px): must NOT track!
                    const slot0 = body.querySelector(':scope > .phone-pane-slot');
                    firePtr(slot0, 'pointerdown', 10, 260, 1);
                    firePtr(slot0, 'pointermove', 95, 260, 1);
                    const edgeTracking = body.dataset.swipeTracking || '';
                    const edgeTx = slot0.style.transform || '';
                    firePtr(slot0, 'pointerup', 95, 260, 1);

                    // (b) Inner horizontal scroller yield: must NOT hijack horizontal drag!
                    const innerScroller = document.createElement('div');
                    innerScroller.style.cssText = 'position:relative;width:200px;height:40px;overflow-x:auto;';
                    const innerWide = document.createElement('div');
                    innerWide.style.cssText = 'width:800px;height:40px;';
                    innerScroller.appendChild(innerWide);
                    slot0.appendChild(innerScroller);
                    firePtr(innerWide, 'pointerdown', 220, 260, 2);
                    firePtr(innerWide, 'pointermove', 110, 260, 2);
                    const innerTracking = body.dataset.swipeTracking || '';
                    firePtr(innerWide, 'pointerup', 110, 260, 2);
                    innerScroller.remove();

                    // (c) Rubber-band at first pane (dragging right when index=0): bounded positive tx <= 64, stays on p0.
                    firePtr(slot0, 'pointerdown', 120, 260, 3);
                    firePtr(slot0, 'pointermove', 280, 260, 3);
                    const rbTx = slot0.style.transform || '';
                    firePtr(slot0, 'pointerup', 280, 260, 3);
                    await new Promise(r => setTimeout(r, 240));
                    const afterRbActive = tabs.querySelector('.pane-pill.active')?.dataset.paneId;

                    // (d) Continuous 1:1 tracking dragging left toward pane 1 + indicator moves in lockstep!
                    const indTxBefore = ind.style.transform;
                    firePtr(slot0, 'pointerdown', 320, 260, 4);
                    firePtr(slot0, 'pointermove', 300, 260, 4);
                    firePtr(slot0, 'pointermove', 200, 260, 4);
                    const midTrackFlag = body.dataset.swipeTracking || '';
                    const midSlotTx = slot0.style.transform || '';
                    const midIndTx = ind.style.transform || '';
                    // Commit release (dx = -120px >= 22% of 443px)
                    firePtr(slot0, 'pointerup', 200, 260, 4);
                    await new Promise(r => setTimeout(r, 260));
                    const afterCommitActive = tabs.querySelector('.pane-pill.active')?.dataset.paneId;
                    const afterCommitIndTx = ind.style.transform || '';
                    const switcherRect = document.querySelector('.pane-switcher').getBoundingClientRect();
                    const indRect = ind.getBoundingClientRect();
                    const indBottomDrift = Math.abs(indRect.bottom - switcherRect.bottom);

                    return {
                        indicatorReady: tabs.dataset.indicatorReady,
                        p0Id, p1Id,
                        edgeTracking, edgeTx,
                        innerTracking,
                        rbTx, afterRbActive,
                        indTxBefore, midTrackFlag, midSlotTx, midIndTx,
                        afterCommitActive, afterCommitIndTx,
                        indBottomDrift,
                    };
                })()""")
                assert swipe_res["indicatorReady"] == "1", swipe_res
                assert swipe_res["indBottomDrift"] <= 2.5, f"Sliding indicator detached from .pane-switcher bottom: {swipe_res}"
                assert swipe_res["edgeTracking"] == "" and swipe_res["edgeTx"] == "", f"OS edge guard failed: {swipe_res}"
                assert swipe_res["innerTracking"] == "", f"Inner horizontal scroller yield failed: {swipe_res}"
                assert swipe_res["rbTx"].startswith("translate3d(") and "-" not in swipe_res["rbTx"], f"Rubber band missing: {swipe_res}"
                assert swipe_res["afterRbActive"] == swipe_res["p0Id"], f"Rubber band wrongly switched pane: {swipe_res}"
                assert swipe_res["midTrackFlag"] == "1", f"Swipe tracking flag not set: {swipe_res}"
                assert swipe_res["midSlotTx"].startswith("translate3d(-"), f"1:1 negative translate3d missing mid-swipe: {swipe_res}"
                assert swipe_res["midIndTx"] != swipe_res["indTxBefore"], f"Indicator did not track finger live: {swipe_res}"
                assert swipe_res["afterCommitActive"] == swipe_res["p1Id"], f"Swipe did not commit to pane 1: {swipe_res}"
                await snap("02_mobile_after_swipe_commit")

                # (f) Real CDP Input.dispatchTouchEvent (fires native pointer* + touch* together!):
                #     verify real touch drag commits cleanly back from pane 1 -> pane 0,
                #     2-finger multi-touch cancels an active swipe, and trailing click is suppressed!
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "configuration": "mobile"})
                await call("Input.dispatchTouchEvent", {
                    "type": "touchStart",
                    "touchPoints": [{"x": 100, "y": 280, "id": 1}],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchMove",
                    "touchPoints": [{"x": 140, "y": 280, "id": 1}],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchMove",
                    "touchPoints": [{"x": 260, "y": 280, "id": 1}],
                })
                mid_real_touch = await ev("""(() => {
                    const body = document.querySelector('#stage .pane-stage-body');
                    const slot = body?.querySelector(':scope > .phone-pane-slot');
                    return {
                        tracking: body?.dataset.swipeTracking || '',
                        tx: slot?.style.transform || '',
                        touchAction: getComputedStyle(body).touchAction,
                    };
                })()""")
                assert mid_real_touch["tracking"] == "1", f"Real touch did not lock horizontal: {mid_real_touch}"
                assert mid_real_touch["tx"].startswith("translate3d("), f"Real touch did not translate slot: {mid_real_touch}"
                await call("Input.dispatchTouchEvent", {
                    "type": "touchEnd",
                    "touchPoints": [],
                })
                await asyncio.sleep(0.28)
                after_real_touch = await ev("document.querySelector('.pane-switcher-tabs .pane-pill.active')?.dataset.paneId")
                assert after_real_touch == swipe_res["p0Id"], f"Real touch swipe did not return to pane 0: {after_real_touch}"

                # 2-finger multi-touch cancel while dragging left from pane 0 -> must abort & stay on pane 0!
                await call("Input.dispatchTouchEvent", {
                    "type": "touchStart",
                    "touchPoints": [{"x": 320, "y": 280, "id": 2}],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchMove",
                    "touchPoints": [{"x": 220, "y": 280, "id": 2}],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchStart",
                    "touchPoints": [{"x": 220, "y": 280, "id": 2}, {"x": 160, "y": 280, "id": 3}],
                })
                await call("Input.dispatchTouchEvent", {
                    "type": "touchEnd",
                    "touchPoints": [],
                })
                await asyncio.sleep(0.22)
                after_mt = await ev("""(() => ({
                    active: document.querySelector('.pane-switcher-tabs .pane-pill.active')?.dataset.paneId,
                    tracking: document.querySelector('#stage .pane-stage-body')?.dataset.swipeTracking || '',
                }))()""")
                assert after_mt["active"] == swipe_res["p0Id"] and after_mt["tracking"] == "", f"Multi-touch cancel failed: {after_mt}"

                # Trailing click suppression + <imp-tabs> disconnect/reconnect indicator preservation.
                extra_res = await ev("""(async () => {
                    // Trailing click suppression after horizontal swipe
                    const body = document.querySelector('#stage .pane-stage-body');
                    const probe = document.createElement('button');
                    probe.type = 'button';
                    probe.textContent = 'probe';
                    let clicks = 0;
                    probe.addEventListener('click', () => { clicks++; });
                    body.appendChild(probe);
                    probe.dispatchEvent(new PointerEvent('pointerdown', {
                        bubbles: true, cancelable: true, pointerType: 'touch', isPrimary: true,
                        pointerId: 99, clientX: 200, clientY: 260,
                    }));
                    probe.dispatchEvent(new PointerEvent('pointermove', {
                        bubbles: true, cancelable: true, pointerType: 'touch', isPrimary: true,
                        pointerId: 99, clientX: 240, clientY: 260,
                    }));
                    probe.dispatchEvent(new PointerEvent('pointerup', {
                        bubbles: true, cancelable: true, pointerType: 'touch', isPrimary: true,
                        pointerId: 99, clientX: 240, clientY: 260,
                    }));
                    probe.click();
                    probe.remove();

                    // <imp-tabs> disconnect + reconnect preserves sliding indicator
                    const host = document.createElement('div');
                    host.style.cssText = 'position:fixed;left:20px;top:20px;width:300px;';
                    document.body.appendChild(host);
                    const tabsEl = window.IMP_COMPONENTS.createTabs({
                        items: [{ id: 'a', label: 'Alpha' }, { id: 'b', label: 'Beta' }],
                        activeId: 'a',
                    });
                    host.appendChild(tabsEl);
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    tabsEl.remove();
                    host.appendChild(tabsEl);
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const ind = tabsEl.querySelector('.imp-sliding-indicator');
                    const txBefore = ind ? ind.style.transform : '';
                    tabsEl.setActive('b');
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const txAfter = ind ? ind.style.transform : '';
                    const ready = Boolean(ind && ind.classList.contains('is-ready'));
                    host.remove();
                    return { clicks, ready, txBefore, txAfter, moved: txBefore !== txAfter };
                })()""")
                assert extra_res["clicks"] == 0, f"Trailing click leaked after horizontal swipe: {extra_res}"
                assert extra_res["ready"] is True and extra_res["moved"] is True, f"<imp-tabs> lost indicator on reconnect: {extra_res}"
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})

                # 4. Reduced motion collapse for all 4 new primitives.
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
                })
                rm_res = await ev("""(async () => {
                    const m = window.IMP_COMPONENTS.motion;
                    const setBtn = document.querySelector('#settingsBtn, .w-settings-btn');
                    const h = m.animateIconAction(setBtn, 'gear-spin', { mode: 'busy', minDurationMs: 200 });
                    const animAttrInRm = setBtn.dataset.impIconAnim || '';
                    const busyInRm = setBtn.getAttribute('aria-busy') || '';
                    h.stop();
                    const busyAfterStop = setBtn.getAttribute('aria-busy') || '';

                    const box = document.createElement('div');
                    box.style.cssText = 'position:fixed;left:20px;top:20px;width:40px;height:40px;';
                    document.body.appendChild(box);
                    const p = m.animateFlip(box, () => { box.style.left = '120px'; });
                    const flipAnimsInRm = box.getAnimations().length;
                    await p;
                    box.remove();

                    return {
                        reduced: m.prefersReducedMotion(),
                        animAttrInRm,
                        busyInRm,
                        busyAfterStop,
                        flipAnimsInRm,
                    };
                })()""")
                assert rm_res["reduced"] is True, rm_res
                assert rm_res["animAttrInRm"] == "", rm_res
                assert rm_res["busyInRm"] == "true" and rm_res["busyAfterStop"] == "", rm_res
                assert rm_res["flipAnimsInRm"] == 0, rm_res
                assert not errs, f"Unexpected page errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
"##;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Motion interactions CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn seed_raf_perf(store: &impromptu_store::Store, _db: &std::path::Path) {
    seed_motion(store, _db);
    for (id, title) in [("proj-alpha", "Alpha Workspace"), ("proj-beta", "Beta Runtime")] {
        let _ = store.commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(id.into()),
                tags: vec!["project".into()],
                owner: "lead".into(),
                body: json!({
                    "title": title,
                    "status": "active",
                    "summary": "Perf audit seeded project",
                    "workspace": "/tmp/ws",
                }),
            }],
        );
    }
    for i in 0..12 {
        let nid = format!("node-raf-{i:02}");
        let _ = store.commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(nid),
                tags: vec!["task".into()],
                owner: "lead".into(),
                body: json!({
                    "title": format!("Work item {i}"),
                    "status": "in_progress",
                    "priority": 1,
                }),
            }],
        );
    }
    for i in 0..8 {
        let _ = store.commit(
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some(format!("post-raf-{i:02}")),
                tags: vec!["post".into(), "general".into()],
                owner: "lead".into(),
                body: json!({
                    "channel": "general",
                    "author": "lead",
                    "text": format!("Thread update #{i} on project work."),
                }),
            }],
        );
    }
}

#[tokio::test]
async fn project_work_projects_and_aux_drawer_raf_frame_pacing_cdp() {
    let (u, _, _store) = Ui::start_seeded("raf_perf_cdp.db", seed_raf_perf, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let node_ids: Vec<String> = (0..12).map(|i| format!("node-raf-{i:02}")).collect();
    let tag_req = json!({ "node_ids": node_ids, "add": ["perf"], "remove": [] });
    let _ = u.req("POST", "/api/tags/apply", Some(&tag_req.to_string()), 200).await;

    for i in 0..28 {
        let body = json!({
            "kind": "report",
            "title": format!("Perf Report #{i}"),
            "summary": format!("Summary line for artifact {i}"),
            "format": "markdown",
            "body": format!("# Report {i}\n\n- Metric A: `{i}ms`\n- Metric B: `16.7ms`\n"),
        });
        let res = u.req("POST", "/api/artifacts", Some(&body.to_string()), 201).await;
        assert!(res["id"].is_string(), "seed artifact {i}: {res}");
    }

    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
import websockets

base_url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900",
            base_url,
        ],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        ws_url = None
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=2**24) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cur = mid
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cur:
                            assert "error" not in msg, msg["error"]
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg.get("params"))
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if "exceptionDetails" in r:
                        raise AssertionError(f"JS exception: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(120):
                    if await ev("Boolean(document.querySelector('header .w-win-tab') && window.IMP_AUX && typeof window.TMUX_RERENDER === 'function')"):
                        break
                    await asyncio.sleep(0.05)

                # 1. Projects window: zero idle DOM mutations on unchanged TMUX_RERENDER ticks.
                proj_res = await ev("""(async () => {
                    document.querySelector('.w-win-tab[title="Projects"]')?.click();
                    for (let i = 0; i < 60 && !document.querySelector('[data-widget="project-detail"]'); i++) {
                        await new Promise(r => setTimeout(r, 25));
                    }
                    await new Promise(r => setTimeout(r, 120));
                    const listHost = document.querySelector('[data-widget="projects"]');
                    const detailHost = document.querySelector('[data-widget="project-detail"]');
                    let idleMutations = 0;
                    const mo = new MutationObserver((recs) => { idleMutations += recs.length; });
                    if (listHost) mo.observe(listHost, { childList: true, subtree: true, characterData: true });
                    if (detailHost) mo.observe(detailHost, { childList: true, subtree: true, characterData: true });
                    window.TMUX_RERENDER();
                    await new Promise(r => setTimeout(r, 80));
                    window.TMUX_RERENDER();
                    await new Promise(r => setTimeout(r, 80));
                    mo.disconnect();
                    return {
                        hasProjects: Boolean(listHost),
                        hasDetail: Boolean(detailHost),
                        idleMutations,
                    };
                })()""")
                assert proj_res["hasProjects"] and proj_res["hasDetail"], proj_res
                assert proj_res["idleMutations"] == 0, f"Projects must have 0 idle DOM mutations: {proj_res}"

                # 1b. Mutating a task status in place must update Projects row subtitle (no stale listSig cache).
                proj_update_res = await ev("""(async () => {
                    const rowBefore = document.querySelector('[data-project-id="proj-alpha"]')?.textContent || '';
                    const st = window.IMP?.state ? window.IMP.state() : null;
                    const task = Array.isArray(st?.nodes) ? st.nodes.find((n) => n.id === 'node-raf-00') : null;
                    const ver = Number(task?.version || 0);
                    const res = await fetch('/api/commit', {
                        method: 'POST',
                        headers: { 'Content-Type': 'application/json' },
                        body: JSON.stringify({
                            preconditions: ver > 0 ? [{ NodeVersion: { id: 'node-raf-00', expected: ver } }] : [],
                            ops: [{
                                PutNode: {
                                    id: 'node-raf-00',
                                    tags: Array.isArray(task?.tags) ? task.tags : ['task'],
                                    owner: 'human:owner',
                                    body: { title: 'Work item 0', status: 'done', priority: 1 },
                                }
                            }]
                        }),
                    });
                    for (let i = 0; i < 80; i++) {
                        const rowNow = document.querySelector('[data-project-id="proj-alpha"]')?.textContent || '';
                        if (rowNow !== rowBefore && /1 done/.test(rowNow)) {
                            return { ok: true, status: res.status, rowBefore, rowNow };
                        }
                        await new Promise(r => setTimeout(r, 25));
                    }
                    return {
                        ok: false,
                        status: res.status,
                        rowBefore,
                        rowNow: document.querySelector('[data-project-id="proj-alpha"]')?.textContent || '',
                    };
                })()""")
                assert proj_update_res["ok"], f"Projects row subtitle stayed stale after task transition: {proj_update_res}"

                # 2. Project Work window: tab switch + row click + similar-tag hydration stay <= 35ms rAF,
                #    and fetchSimilarForNode updates [data-similar-box] without calling TMUX_RERENDER().
                pw_res = await ev("""(async () => {
                    const switchDts = [];
                    let switchRunning = true;
                    let switchPrev = performance.now();
                    const switchLoop = (now) => {
                        switchDts.push(now - switchPrev);
                        switchPrev = now;
                        if (switchRunning) requestAnimationFrame(switchLoop);
                    };
                    await new Promise(r => requestAnimationFrame(r));
                    switchPrev = performance.now();
                    requestAnimationFrame(switchLoop);

                    document.querySelector('.w-win-tab[title="Project Work"]')?.click();
                    for (let i = 0; i < 80 && !(
                        document.querySelector('.pane[data-pane-kind="nodes"] [data-node-id]') &&
                        document.querySelector('.pane[data-pane-kind="node-detail"]') &&
                        document.querySelector('.pane[data-pane-kind="conversation"] .w-count')
                    ); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    await new Promise(r => setTimeout(r, 200));
                    switchRunning = false;
                    await new Promise(r => setTimeout(r, 300));

                    const dts = [];
                    let running = true;
                    let prev = performance.now();
                    const loop = (now) => {
                        dts.push(now - prev);
                        prev = now;
                        if (running) requestAnimationFrame(loop);
                    };
                    await new Promise(r => requestAnimationFrame(r));
                    prev = performance.now();
                    requestAnimationFrame(loop);

                    const origRerender = window.TMUX_RERENDER;
                    let extraRerenders = 0;
                    window.TMUX_RERENDER = function(...args) {
                        extraRerenders += 1;
                        return origRerender.apply(this, args);
                    };
                    const rows = Array.from(document.querySelectorAll('[data-node-id]'));
                    const second = rows.find(r => r.getAttribute('data-node-id') === 'node-raf-01');
                    second?.click();
                    for (let i = 0; i < 80 && !document.querySelector('[data-sim-node="node-raf-01"] [data-similar-box="1"]'); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    await new Promise(r => setTimeout(r, 150));
                    window.TMUX_RERENDER = origRerender;
                    running = false;
                    return {
                        rowCount: rows.length,
                        simBoxCount: document.querySelectorAll('[data-similar-box="1"]').length,
                        secondSimLoaded: Boolean(document.querySelector('[data-sim-node="node-raf-01"] [data-similar-box="1"]')),
                        extraRerenders,
                        switchMaxDt: Math.round(Math.max(...switchDts.slice(1), 0) * 10) / 10,
                        clickMaxDt: Math.round(Math.max(...dts.slice(1), 0) * 10) / 10,
                    };
                })()""")
                assert pw_res["simBoxCount"] >= 1 and pw_res["secondSimLoaded"], pw_res
                assert pw_res["extraRerenders"] == 0, f"fetchSimilarForNode must not trigger global TMUX_RERENDER: {pw_res}"
                assert pw_res["switchMaxDt"] <= 35.0, f"Project Work tab switch rAF hitch > 35ms: {pw_res}"
                assert pw_res["clickMaxDt"] <= 35.0, f"Project Work nodes row click rAF hitch > 35ms: {pw_res}"

                # 3. Aux drawer: 28 cards + detail open + close without rAF frame hitch.
                aux_res = await ev("""(async () => {
                    const dts = [];
                    let running = true;
                    let prev = performance.now();
                    const loop = (now) => {
                        dts.push(now - prev);
                        prev = now;
                        if (running) requestAnimationFrame(loop);
                    };
                    requestAnimationFrame(loop);

                    document.getElementById('auxToggleBtn')?.click();
                    for (let i = 0; i < 120 && document.querySelectorAll('.w-aux-card').length < 28; i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    const cardsRendered = document.querySelectorAll('.w-aux-card').length;
                    document.querySelector('.w-aux-card')?.click();
                    for (let i = 0; i < 100 && !document.querySelector('.w-aux-body'); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    const detailOpened = Boolean(document.querySelector('.w-aux-body'));
                    document.querySelector('[data-aux-close]')?.click();
                    await new Promise(r => setTimeout(r, 280));
                    running = false;
                    return {
                        cardsRendered,
                        detailOpened,
                        closed: !window.IMP_AUX.isOpen(),
                        maxDt: Math.round(Math.max(...dts.slice(1), 0) * 10) / 10,
                    };
                })()""")
                assert aux_res["cardsRendered"] == 28 and aux_res["detailOpened"] and aux_res["closed"], aux_res
                assert aux_res["maxDt"] <= 35.0, f"aux_drawer rAF hitch > 35ms: {aux_res}"

                # 4. Regression checks:
                #    (a) Switching scope from 'outstanding' -> 'catalog' (Health/Roadmap) -> 'all'
                #        must preserve done tasks and catalog nodes (no dropped base rows).
                #    (b) Conversation selection fast path with > 80 messages preserves total count.
                scope_res = await ev("""(async () => {
                    const mk = (tag, title, status) => window.IMP.api('/api/node', {
                        body: { tags: [tag], title, body: { title, status } },
                    });
                    await mk('task', 'Regression Done Task', 'done');
                    await mk('health', 'Regression Health Check', 'open');
                    await mk('roadmap', 'Regression Roadmap Item', 'open');
                    await window.IMP.refresh(true);
                    await new Promise(r => setTimeout(r, 80));
                    const nodes = window.IMP.state()?.nodes || [];
                    const findByTitle = (t) => nodes.find(n => n.body?.title === t)?.id || '';
                    const doneId = findByTitle('Regression Done Task');
                    const healthId = findByTitle('Regression Health Check');
                    const roadId = findByTitle('Regression Roadmap Item');

                    const visibleNodeIds = () =>
                        Array.from(document.querySelectorAll('.pane[data-pane-kind="nodes"] imp-row[data-node-id]'))
                            .filter(el => el.style.display !== 'none')
                            .map(el => el.getAttribute('data-node-id'));

                    document.querySelector('[data-nodes-scope-bar] [data-scope="catalog"]')?.click();
                    for (let i = 0; i < 40 && !(healthId && visibleNodeIds().includes(healthId)); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    const catalogIds = visibleNodeIds();
                    const catalogEmpty = Boolean(document.querySelector('.pane[data-pane-kind="nodes"] .w-scope-empty'));

                    document.querySelector('[data-nodes-scope-bar] [data-scope="all"]')?.click();
                    for (let i = 0; i < 40 && !(doneId && visibleNodeIds().includes(doneId)); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    const allIds = visibleNodeIds();

                    document.querySelector('[data-nodes-scope-bar] [data-scope="outstanding"]')?.click();
                    await new Promise(r => setTimeout(r, 80));

                    await Promise.all(
                        Array.from({ length: 85 }, (_, i) =>
                            window.IMP.api('/api/reply', {
                                body: { body: `Bulk message ${i} for count test`, node_id: 'node-raf-00' },
                            }),
                        ),
                    );
                    await window.IMP.refresh(true);
                    for (let i = 0; i < 40 && !(document.querySelector('.pane[data-pane-kind="conversation"] .w-count')?.textContent || '').includes('85'); i++) {
                        await new Promise(r => setTimeout(r, 25));
                    }
                    const countBefore = document.querySelector('.pane[data-pane-kind="conversation"] .w-count')?.textContent || '';
                    document.querySelector('.pane[data-pane-kind="nodes"] imp-row[data-node-id="node-raf-02"]')?.click();
                    await new Promise(r => setTimeout(r, 120));
                    const countAfter = document.querySelector('.pane[data-pane-kind="conversation"] .w-count')?.textContent || '';

                    return {
                        catalogHasHealth: Boolean(healthId && catalogIds.includes(healthId)),
                        catalogHasRoadmap: Boolean(roadId && catalogIds.includes(roadId)),
                        catalogEmpty,
                        allHasDone: Boolean(doneId && allIds.includes(doneId)),
                        allHasHealth: Boolean(healthId && allIds.includes(healthId)),
                        allHasTask: allIds.includes('node-raf-00') || allIds.some(id => id.startsWith('node-raf-')),
                        countBefore,
                        countAfter,
                    };
                })()""")
                assert scope_res["catalogHasHealth"] and scope_res["catalogHasRoadmap"] and not scope_res["catalogEmpty"], scope_res
                assert scope_res["allHasDone"] and scope_res["allHasHealth"] and scope_res["allHasTask"], scope_res
                assert "85" in scope_res["countBefore"] and scope_res["countBefore"] == scope_res["countAfter"], scope_res
                assert not errs, f"Unexpected page errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
"##;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "rAF frame pacing CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn transition_budget_modal_stacking_and_splitter_sse_persistence_cdp() {
    let (u, _, _store) = Ui::start_seeded("perf_budget_cdp.db", seed_raf_perf, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
import websockets

base_url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900",
            base_url,
        ],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        ws_url = None
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=2**24) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cur = mid
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cur:
                            if "error" in msg:
                                raise AssertionError(f"{method} error: {msg['error']}")
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg.get("params"))
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if "exceptionDetails" in r:
                        raise AssertionError(f"JS exception: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(120):
                    if await ev("Boolean(document.querySelector('header .w-win-tab') && typeof window.TMUX_RERENDER === 'function' && window.IMP_SHORTCUTS)"):
                        break
                    await asyncio.sleep(0.05)

                # 1. Feedback modal opens <= 100ms, sets data-popup-kind='feedback-modal',
                #    and hides open Command Palette visually without breaking .is-open state.
                fb_res = await ev("""(async () => {
                    await window.IMP_SHORTCUTS.openOmni('');
                    await new Promise(r => setTimeout(r, 220));
                    const t0 = performance.now();
                    let maxDt = 0, last = t0, done = false;
                    const dts = [];
                    const rafTick = (now) => {
                        if (done) return;
                        dts.push(now - last);
                        last = now;
                        requestAnimationFrame(rafTick);
                    };
                    requestAnimationFrame(rafTick);
                    document.querySelector('[data-feedback-btn]')?.click();
                    for (let i = 0; i < 60 && !document.querySelector('imp-popup[data-popup-kind="feedback-modal"].is-open:not([hidden])'); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    const openMs = Math.round((performance.now() - t0) * 10) / 10;
                    await new Promise(r => setTimeout(r, 120));
                    done = true;
                    maxDt = Math.round(Math.max(...dts.slice(1), 0) * 10) / 10;
                    const fb = document.querySelector('imp-popup[data-popup-kind="feedback-modal"].is-open');
                    const omni = document.querySelector('.w-omni-backdrop.is-open');
                    const omniCs = omni ? getComputedStyle(omni) : null;
                    return {
                        openMs,
                        maxDt,
                        hasFeedbackKind: Boolean(fb),
                        omniStillOpen: Boolean(omni),
                        omniHiddenVisually: omniCs ? (omniCs.opacity === '0' && omniCs.pointerEvents === 'none') : false,
                    };
                })()""")
                assert fb_res["hasFeedbackKind"] and fb_res["omniStillOpen"] and fb_res["omniHiddenVisually"], fb_res
                assert fb_res["openMs"] <= 100.0 and fb_res["maxDt"] <= 40.0, f"feedback_modal:open regressed: {fb_res}"

                await ev("""(async () => {
                    document.querySelector('imp-popup[data-popup-kind="feedback-modal"]')?.close?.();
                    await new Promise(r => setTimeout(r, 250));
                })()""")

                # 2. Command palette close <= 100ms.
                pal_close = await ev("""(async () => {
                    const t0 = performance.now();
                    document.querySelector('.w-omni-close')?.click();
                    for (let i = 0; i < 60 && document.querySelector('.w-omni-backdrop.is-open:not([hidden])'); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    return Math.round((performance.now() - t0) * 10) / 10;
                })()""")
                assert pal_close <= 100.0, f"command_palette:close > 100ms: {pal_close}"

                # 3. Pet popover close <= 100ms (if present).
                pet_close = await ev("""(async () => {
                    const pill = document.querySelector('[data-widget="pet-pill"] button, .imp-pet-pill');
                    if (!pill) return { skipped: true };
                    pill.click();
                    for (let i = 0; i < 40 && !document.querySelector('.imp-pet-popover:not([hidden])'); i++) {
                        await new Promise(r => setTimeout(r, 10));
                    }
                    await new Promise(r => setTimeout(r, 180));
                    const t0 = performance.now();
                    pill.click();
                    for (let i = 0; i < 40 && document.querySelector('.imp-pet-popover:not([hidden])'); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    return { skipped: false, closeMs: Math.round((performance.now() - t0) * 10) / 10 };
                })()""")
                assert not pet_close.get("skipped") and pet_close["closeMs"] <= 100.0, f"pet_popover:close > 100ms: {pet_close}"

                # 4. Window switch latencies across Projects / Impromptu / Agents / Models / Usage / Channels <= 100ms.
                win_switches = await ev("""(async () => {
                    const results = {};
                    for (const label of ['Projects', 'Impromptu', 'Agents', 'Models', 'Usage', 'Channels']) {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => (t.textContent || '').trim() === label);
                        if (!tab) { results[label] = { missing: true }; continue; }
                        await new Promise(r => setTimeout(r, 40));
                        const t0 = performance.now();
                        tab.click();
                        for (let i = 0; i < 60 && !tab.classList.contains('active'); i++) {
                            await new Promise(r => requestAnimationFrame(r));
                        }
                        await new Promise(r => requestAnimationFrame(r));
                        results[label] = Math.round((performance.now() - t0) * 10) / 10;
                    }
                    return results;
                })()""")
                for label, ms in win_switches.items():
                    assert isinstance(ms, (int, float)) and ms <= 100.0, f"window_switch:{label} > 100ms: {win_switches}"

                # 5. Settings button toggle open + return <= 100ms.
                settings_ms = await ev("""(async () => {
                    const btn = document.getElementById('settingsBtn');
                    if (!btn) return { missing: true };
                    const t0 = performance.now();
                    btn.click();
                    for (let i = 0; i < 60 && !document.querySelector('#stage [data-pane-kind="settings"]'); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    const openMs = Math.round((performance.now() - t0) * 10) / 10;
                    for (let i = 0; i < 80 && !btn.classList.contains('active'); i++) {
                        await new Promise(r => setTimeout(r, 10));
                    }
                    await new Promise(r => setTimeout(r, 120));
                    const t1 = performance.now();
                    btn.click();
                    for (let i = 0; i < 60 && document.querySelector('#stage [data-pane-kind="settings"]'); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    const closed = !document.querySelector('#stage [data-pane-kind="settings"]');
                    const backMs = Math.round((performance.now() - t1) * 10) / 10;
                    return { openMs, backMs, closed };
                })()""")
                assert settings_ms["closed"] and settings_ms["openMs"] <= 100.0 and settings_ms["backMs"] <= 100.0, f"settings_btn:toggle > 100ms: {settings_ms}"

                # 6. Channels thread open + close <= 100ms.
                thread_ms = await ev("""(async () => {
                    const chTab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => (t.textContent || '').trim() === 'Channels');
                    chTab?.click();
                    for (let i = 0; i < 40 && !document.querySelector('[data-widget="channel-feed"] .imp-feed-reply-btn'); i++) {
                        await new Promise(r => setTimeout(r, 15));
                    }
                    const initClose = document.querySelector('[data-widget="thread"] [data-action="channel-close-thread"]');
                    if (initClose && document.querySelector('[data-widget="thread"]')?.getAttribute('data-thread-collapsed') !== '1') {
                        initClose.click();
                        for (let i = 0; i < 40 && document.querySelector('[data-widget="thread"]')?.getAttribute('data-thread-collapsed') !== '1'; i++) {
                            await new Promise(r => setTimeout(r, 10));
                        }
                    }
                    const openBtn = document.querySelector('[data-widget="channel-feed"] .imp-feed-reply-btn');
                    if (!openBtn || !document.querySelector('[data-widget="thread"]')) return { skipped: true };
                    const isThreadOpen = () => {
                        const th = document.querySelector('[data-widget="thread"]');
                        return Boolean(th && th.getAttribute('data-thread-collapsed') === null);
                    };
                    const isThreadCollapsed = () => {
                        const th = document.querySelector('[data-widget="thread"]');
                        return Boolean(th && th.getAttribute('data-thread-collapsed') === '1');
                    };
                    const t0 = performance.now();
                    openBtn.click();
                    for (let i = 0; i < 60 && !isThreadOpen(); i++) {
                        await new Promise(r => setTimeout(r, 8));
                    }
                    const opened = isThreadOpen();
                    const openMs = Math.round((performance.now() - t0) * 10) / 10;
                    const closeBtn = document.querySelector('[data-widget="thread"] [data-action="channel-close-thread"]');
                    let closeMs = 0;
                    let closed = false;
                    if (closeBtn) {
                        const t1 = performance.now();
                        closeBtn.click();
                        for (let i = 0; i < 60 && !isThreadCollapsed(); i++) {
                            await new Promise(r => setTimeout(r, 8));
                        }
                        closed = isThreadCollapsed();
                        closeMs = Math.round((performance.now() - t1) * 10) / 10;
                    }
                    return { skipped: false, opened, closed, openMs, closeMs };
                })()""")
                assert not thread_ms.get("skipped") and thread_ms["opened"] and thread_ms["closed"] and thread_ms["openMs"] <= 100.0 and thread_ms["closeMs"] <= 100.0, f"channels thread open/close > 100ms: {thread_ms}"

                # 7. Horizontal pane splitter drag persists across TMUX_RERENDER SSE tick.
                split_before = await ev("""(async () => {
                    document.querySelector('.w-win-tab[title="Projects"]')?.click();
                    for (let i = 0; i < 60 && !(
                        document.querySelector('[data-widget="project-detail"]') &&
                        document.querySelector('#stage .gutter.horizontal[role="separator"]')
                    ); i++) {
                        await new Promise(r => setTimeout(r, 20));
                    }
                    await new Promise(r => setTimeout(r, 80));
                    const g = document.querySelector('#stage .gutter.horizontal[role="separator"]');
                    const next = g?.nextElementSibling;
                    if (!g || !next) return null;
                    const gr = g.getBoundingClientRect();
                    return { gx: gr.left + gr.width / 2, gy: gr.top + gr.height / 2, nextW: next.getBoundingClientRect().width };
                })()""")
                if split_before:
                    gx, gy = split_before["gx"], split_before["gy"]
                    await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": gx, "y": gy, "button": "left", "clickCount": 1})
                    for step in range(1, 5):
                        await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": gx + 70 * (step / 4), "y": gy, "button": "left", "buttons": 1})
                        await asyncio.sleep(0.03)
                    await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": gx + 70, "y": gy, "button": "left", "clickCount": 1})
                    split_after = await ev("""(async () => {
                        window.TMUX_RERENDER();
                        await new Promise(r => setTimeout(r, 120));
                        const g = document.querySelector('#stage .gutter.horizontal[role="separator"]');
                        return g?.nextElementSibling?.getBoundingClientRect().width || 0;
                    })()""")
                    moved = split_before["nextW"] - split_after
                    assert moved >= 25.0, f"splitter snapped back across TMUX_RERENDER: before={split_before['nextW']} after={split_after}"

                # 8. R2 regression checks:
                #    (a) attachSlidingIndicator updates width/left on text change, reorder, display:none, and static host.
                #    (b) <imp-feed stickToBottom> stays pinned when an existing item grows in place.
                #    (c) Feedback modal user file attachment cancels scheduled 480ms autoCapture.
                r2_reg = await ev("""(async () => {
                    const ui = window.IMP.ui();
                    // (a) attachSlidingIndicator
                    const host = document.createElement('div');
                    host.style.cssText = 'position:static;display:flex;width:420px;gap:8px;padding:4px;';
                    const b1 = document.createElement('button');
                    b1.dataset.tabId = 'a';
                    b1.className = 'active';
                    b1.textContent = 'A';
                    const b2 = document.createElement('button');
                    b2.dataset.tabId = 'b';
                    b2.textContent = 'Beta';
                    host.append(b1, b2);
                    document.body.appendChild(host);
                    const ctrl = ui.motion.attachSlidingIndicator({
                        container: host,
                        activeSelector: '.active',
                        mode: 'pill',
                    });
                    ctrl.sync(false);
                    const ind = host.querySelector('.imp-sliding-indicator');
                    const parseTxX = (el) => {
                        const t = el.style.transform || '';
                        const i = t.indexOf('(');
                        return i >= 0 ? parseFloat(t.slice(i + 1)) : NaN;
                    };
                    const w1 = parseFloat(ind.style.width);
                    const l1 = b1.offsetLeft;
                    b1.textContent = 'Alpha Much Wider Tab';
                    ctrl.sync(false);
                    const w2 = parseFloat(ind.style.width);
                    host.insertBefore(b2, b1);
                    ctrl.sync(false);
                    const lReordered = b1.offsetLeft;
                    const indLeftAfterReorder = parseTxX(ind);
                    b2.style.display = 'none';
                    ctrl.sync(false);
                    const lHidden = b1.offsetLeft;
                    const indLeftAfterHide = parseTxX(ind);
                    const hostPos = host.style.position;
                    ctrl.destroy();
                    host.remove();

                    // (b) <imp-feed stickToBottom> in-place item growth
                    const feed = ui.createFeed({
                        stickToBottom: true,
                        virtualizeMinItems: 100,
                        items: Array.from({ length: 12 }, (_, i) => ({
                            key: `k-${i}`,
                            author: 'agent',
                            body: `Row ${i}`,
                        })),
                    });
                    feed.style.cssText = 'position:fixed;top:10px;left:10px;width:260px;height:140px;overflow:auto;z-index:9999;';
                    document.body.appendChild(feed);
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    feed.scrollToBottom(false);
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    feed.items = Array.from({ length: 12 }, (_, i) => ({
                        key: `k-${i}`,
                        author: 'agent',
                        body: i === 11 ? 'Grown '.repeat(35) : `Row ${i}`,
                    }));
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const feedGap = feed.scrollHeight - feed.scrollTop - feed.clientHeight;
                    feed.remove();

                    // (c) Feedback autoCapture cancelled by user attachment during 480ms window
                    let fbOk = false;
                    if (window.IMP_FEEDBACK) {
                        window.IMP_FEEDBACK.open();
                        const fileInput = document.querySelector('[data-fb-modal="1"] [data-fb-file-input="1"]');
                        const c = document.createElement('canvas');
                        c.width = 7;
                        c.height = 5;
                        const ctx = c.getContext('2d');
                        ctx.fillStyle = '#00ff00';
                        ctx.fillRect(0, 0, 7, 5);
                        const blob = await new Promise((r) => c.toBlob(r, 'image/png'));
                        if (fileInput && blob) {
                            const dt = new DataTransfer();
                            dt.items.add(new File([blob], 'user.png', { type: 'image/png' }));
                            fileInput.files = dt.files;
                            fileInput.dispatchEvent(new Event('change', { bubbles: true }));
                        }
                        await new Promise((r) => setTimeout(r, 650));
                        const fbCanvas = document.querySelector('[data-fb-modal="1"] [data-fb-canvas="1"]');
                        const imgW = fbCanvas ? fbCanvas.dataset.fbNaturalW : '';
                        const imgH = fbCanvas ? fbCanvas.dataset.fbNaturalH : '';
                        const capturing = Boolean(document.querySelector('[data-fb-modal="1"] [data-fb-capturing="1"]'));
                        fbOk = imgW === '7' && imgH === '5' && !capturing;
                        window.IMP_FEEDBACK.close();
                    }
                    return { hostPos, w1, w2, l1, lReordered, indLeftAfterReorder, lHidden, indLeftAfterHide, feedGap, fbOk };
                })()""")
                assert r2_reg["hostPos"] == "relative", r2_reg
                assert r2_reg["w2"] > r2_reg["w1"] + 20, f"indicator did not resize on label change: {r2_reg}"
                assert abs(r2_reg["indLeftAfterReorder"] - r2_reg["lReordered"]) <= 2, r2_reg
                assert abs(r2_reg["indLeftAfterHide"] - r2_reg["lHidden"]) <= 2, r2_reg
                assert r2_reg["feedGap"] <= 2, f"feed failed to stay pinned on in-place item growth: {r2_reg}"
                assert r2_reg["fbOk"] is True, f"480ms autoCapture clobbered user attachment: {r2_reg}"

                assert not errs, f"Unexpected page errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
"##;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "transition budget / modal stacking / splitter CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
