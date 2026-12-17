//! Chrome CDP tests for responsive omni, Phone/Fold layout transitions, and desktop/Fold grip drag reorder.

use crate::impromptu_ui_common::run_seeded_cdp;

#[tokio::test]
async fn impromptu_tmux_ui_cdp_responsive_omni_and_drag_reorder() {
    let body_py = r#"
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "typeof window.IMP_SHORTCUTS?.openOmni === 'function'",
        "returnByValue": True,
    })
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.15)

# Desktop (1280x800): W['omni'] rect stays rock-steady across rerender & window switches.
await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w2'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-pane', target: 'p2'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
for _ in range(30):
    settled = await call("Runtime.evaluate", {
        "expression": "(() => { const slot = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"]'); const o = slot?.querySelector('.w-omni'); if (!slot || !o) return false; if ((slot.getAnimations?.({ subtree: true }) || []).some(a => a.playState === 'running')) return false; return getComputedStyle(slot).transform === 'none' && getComputedStyle(o).transform === 'none'; })()",
        "returnByValue": True,
    })
    if settled["result"]["value"]:
        break
    await asyncio.sleep(0.05)
desk = await call("Runtime.evaluate", {
    "expression": """(async () => {
        const box = () => {
            const o = document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni');
            if (!o) return null;
            const r = o.getBoundingClientRect();
            return { left: r.left, right: r.right, width: r.width, top: r.top, bottom: r.bottom };
        };
        const b0 = box();
        const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
        ta.focus();
        window.TMUX_RERENDER();
        const b1 = box();
        await window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' });
        const b2 = box();
        await window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w2' });
        const b3 = box();
        return { b0, b1, b2, b3 };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
})
dv = desk["result"]["value"]
for k in ("b1", "b2", "b3"):
    assert abs(dv[k]["left"] - dv["b0"]["left"]) <= 1.0 and abs(dv[k]["width"] - dv["b0"]["width"]) <= 1.0 and abs(dv[k]["bottom"] - dv["b0"]["bottom"]) <= 1.0, f"desktop omni shifted ({k}): {dv}"

# Mobile (390x844): 16px editor font-size, centered bottom-pinned omni, no jitter, and visualViewport keyboard tracking.
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.closeOmni()", "awaitPromise": True, "returnByValue": True})
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.2)
mob = await call("Runtime.evaluate", {
    "expression": """(() => {
        const dock = document.querySelector('#floatingLayer [data-mobile-omni="1"]');
        const cmp = dock?.querySelector('imp-composer');
        const ta = cmp?.querySelector('[data-cmp-editor="1"], .imp-composer-editor, textarea');
        const o = dock?.querySelector('.w-omni');
        const layer = document.getElementById('floatingLayer');
        const box = () => {
            const r = o.getBoundingClientRect();
            return { left: r.left, right: r.right, width: r.width, top: r.top, bottom: r.bottom };
        };
        const fontSize = parseFloat(getComputedStyle(ta).fontSize);
        const m0 = box();
        ta.focus();
        if (ta.tagName === 'TEXTAREA') {
            ta.value = 'Line 1\\nLine 2\\nLine 3';
        } else {
            ta.innerHTML = '<div>Line 1</div><div>Line 2</div><div>Line 3</div>';
        }
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        window.TMUX_RERENDER();
        const m1 = box();
        if (cmp && 'value' in cmp) {
            cmp.value = '';
        } else if (ta.tagName === 'TEXTAREA') {
            ta.value = '';
        } else {
            ta.innerHTML = '';
        }
        ta.dispatchEvent(new Event('input', { bubbles: true }));
        window.scrollTo(0, 200);
        const scrollYAfter = window.scrollY;
        const origVV = window.visualViewport;
        const et = new EventTarget();
        const mockVV = {
            width: 390, height: 480, offsetTop: 40, offsetLeft: 0, scale: 1,
            addEventListener: et.addEventListener.bind(et),
            removeEventListener: et.removeEventListener.bind(et),
        };
        Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => mockVV });
        window.dispatchEvent(new Event('resize'));
        const mKb = box();
        mockVV.offsetLeft = 24; mockVV.width = 320;
        window.dispatchEvent(new Event('resize'));
        const mPan = box();
        mockVV.height = 844; mockVV.offsetTop = 0; mockVV.offsetLeft = 0; mockVV.width = 390;
        window.dispatchEvent(new Event('resize'));
        const mClosed = box();
        Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => origVV });
        window.dispatchEvent(new Event('resize'));
        return { fontSize, scrollYAfter, m0, m1, mKb, mPan, mClosed, layerWidth: layer.getBoundingClientRect().width };
    })()""",
    "returnByValue": True,
})
mv = mob["result"]["value"]
assert mv["fontSize"] >= 16.0, f"mobile omni editor font-size < 16px (triggers iOS zoom): {mv}"
assert mv["scrollYAfter"] == 0, f"root document scrolled on mobile: {mv}"
assert abs((mv["m0"]["left"] + mv["m0"]["right"]) / 2 - 195.0) <= 2.0, f"mobile omni not centered: {mv}"
assert abs(mv["m1"]["left"] - mv["m0"]["left"]) <= 1.0 and abs(mv["m1"]["width"] - mv["m0"]["width"]) <= 1.0 and abs(mv["m1"]["bottom"] - mv["m0"]["bottom"]) <= 1.0 and mv["m1"]["top"] < mv["m0"]["top"], f"mobile omni shifted horizontally/bottom during multiline input+rerender: {mv}"
assert 460.0 <= mv["mKb"]["bottom"] <= 515.0, f"mobile omni did not track above visualViewport keyboard (expected bottom in [460,515]): {mv}"
assert mv["mPan"]["width"] <= 301.0 and abs((mv["mPan"]["left"] + mv["mPan"]["right"]) / 2 - 184.0) <= 2.0 and 460.0 <= mv["mPan"]["bottom"] <= 515.0, f"mobile omni did not track visualViewport horizontal pan/width: {mv}"
assert 780.0 <= mv["mClosed"]["bottom"] <= 835.0 and abs(mv["mClosed"]["left"] - mv["m0"]["left"]) <= 1.0, f"mobile omni did not restore after keyboard close: {mv}"

# Android resizes-content mode (viewport shrinks to 390x500).
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 500, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.15)
rc = await call("Runtime.evaluate", {
    "expression": "(() => { const r = document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] .w-omni').getBoundingClientRect(); return { left: r.left, right: r.right, bottom: r.bottom }; })()",
    "returnByValue": True,
})
rcv = rc["result"]["value"]
assert 410.0 <= rcv["bottom"] <= 492.0 and abs((rcv["left"] + rcv["right"]) / 2 - 195.0) <= 2.0, f"mobile resizes-content omni misplaced: {rcv}"
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.closeOmni()", "awaitPromise": True, "returnByValue": True})

# Phone (390x844): Stacked panes (no .pane-switcher tabs), Projects tap-to-detail (p2 -> p3 -> Back) + 5-pane stack on Impromptu.
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.2)
ph_proj = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane'));
        const rects = panes.map(p => p.getBoundingClientRect());
        const stk = document.querySelector('#stage .pane-switcher [data-action="pane-switcher-more"]')?.getBoundingClientRect();
        return {
            mode: document.body.dataset.viewportMode,
            isPhoneStack: document.querySelector('#stage')?.classList.contains('is-phone-stack') || false,
            switcherCount: document.querySelectorAll('#stage .pane-switcher').length,
            stackBtnH: stk ? Math.round(stk.height) : 0,
            paneCount: panes.length,
            paneIds: panes.map(p => p.dataset.paneId),
            activePaneId: document.querySelector('#stage .pane.active')?.dataset.paneId || null,
            gripCount: document.querySelectorAll('#stage .pane-grip').length,
            rects: rects.map(r => ({ top: r.top, bottom: r.bottom, h: r.height })),
        };
    })()""",
    "returnByValue": True,
})
ppv = ph_proj["result"]["value"]
assert ppv["mode"] == "phone" and not ppv["isPhoneStack"] and ppv["switcherCount"] == 1 and ppv["paneCount"] == 1 and ppv["stackBtnH"] >= 44, f"Phone should default to single-pane switcher: {ppv}"
await call("Runtime.evaluate", {
    "expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"phone-stack-toggle\"]')?.click(); })()",
    "returnByValue": True,
})
await asyncio.sleep(0.15)
ph_proj = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane'));
        const rects = panes.map(p => p.getBoundingClientRect());
        return {
            mode: document.body.dataset.viewportMode,
            isPhoneStack: document.querySelector('#stage')?.classList.contains('is-phone-stack') || false,
            switcherCount: document.querySelectorAll('#stage .pane-switcher').length,
            paneCount: panes.length,
            paneIds: panes.map(p => p.dataset.paneId),
            activePaneId: document.querySelector('#stage .pane.active')?.dataset.paneId || null,
            gripCount: document.querySelectorAll('#stage .pane-grip').length,
            rects: rects.map(r => ({ top: r.top, bottom: r.bottom, h: r.height })),
        };
    })()""",
    "returnByValue": True,
})
ppv = ph_proj["result"]["value"]
assert ppv["mode"] == "phone" and ppv["isPhoneStack"] and ppv["switcherCount"] == 1, f"Phone stack toggle failed: {ppv}"
assert ppv["paneCount"] == 2 and ppv["paneIds"] == ["p2", "p3"] and ppv["activePaneId"] == "p2" and ppv["gripCount"] == 2, f"Phone Projects stack invalid: {ppv}"
assert ppv["rects"][1]["top"] >= ppv["rects"][0]["bottom"], f"Phone Projects panes not vertically stacked: {ppv}"

await call("Runtime.evaluate", {
    "expression": "document.querySelector('#stage .pane[data-pane-id=\"p2\"] imp-row')?.click()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeId: document.querySelector('#stage .pane.active')?.dataset.paneId || null, activeKind: document.querySelector('#stage .pane.active')?.dataset.paneKind || null, backDisabled: document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["activeId"] == "p3" and not r["result"]["value"]["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"]["activeId"] == "p3" and r["result"]["value"]["activeKind"] == "project-detail", f"Phone tap on Projects did not focus p3: {r}"

await call("Runtime.evaluate", {
    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]').click()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelector('#stage .pane.active')?.dataset.paneId || null",
        "returnByValue": True,
    })
    if r["result"]["value"] == "p2":
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == "p2", f"Phone Back did not restore active pane p2: {r}"

# Switch to Impromptu (w3) on Phone: defaults to 1-pane switcher, then opt-in Stack shows all 5 real panes + grips + collapse + tap-to-detail & Back.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.2)
await call("Runtime.evaluate", {
    "expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"phone-stack-toggle\"]')?.click(); })()",
    "returnByValue": True,
})
await asyncio.sleep(0.15)
ph = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane'));
        const switcherCount = document.querySelectorAll('#stage .pane-switcher').length;
        const hdr = panes[0]?.querySelector('.pane-hdr');
        const grip = panes[0]?.querySelector('.pane-grip');
        const hcs = hdr ? getComputedStyle(hdr) : null;
        const gcs = grip ? getComputedStyle(grip) : null;
        const gr = grip ? grip.getBoundingClientRect() : null;
        const rects = panes.map(p => p.getBoundingClientRect());
        return {
            mode: document.body.dataset.viewportMode,
            isPhoneStack: document.querySelector('#stage')?.classList.contains('is-phone-stack') || false,
            hasMultiPane: document.body.classList.contains('has-multi-pane'),
            hasReorderablePanes: document.body.classList.contains('has-reorderable-panes'),
            hdrCursor: hcs?.cursor,
            hdrTouchAction: hcs?.touchAction,
            gripCursor: gcs?.cursor,
            gripTouchAction: gcs?.touchAction,
            gripDisplay: gcs?.display,
            gripBorderTopWidth: gcs?.borderTopWidth,
            gripW: gr ? gr.width : 0,
            gripH: gr ? gr.height : 0,
            paneCount: panes.length,
            gripCount: document.querySelectorAll('#stage .pane-grip').length,
            collapseCount: document.querySelectorAll('#stage [data-action="pane-collapse"]').length,
            switcherCount,
            rects: rects.map(r => ({ top: r.top, bottom: r.bottom, h: r.height })),
        };
    })()""",
    "returnByValue": True,
})
phv = ph["result"]["value"]
assert phv["mode"] == "phone" and phv["isPhoneStack"] and phv["switcherCount"] == 1, f"Phone Impromptu stack invalid: {phv}"
assert phv["hasMultiPane"] and phv["hasReorderablePanes"] and phv["hdrCursor"] != "grab" and phv["hdrTouchAction"] != "none", f"Phone .pane-hdr must not hijack cursor/touch-action: {phv}"
assert phv["gripTouchAction"] == "none" and phv["gripCursor"] == "grab" and phv["gripDisplay"] in ("flex", "inline-flex") and phv["gripW"] >= 34 and phv["gripH"] >= 32 and phv["gripBorderTopWidth"] != "0px" and phv["paneCount"] >= 5 and phv["gripCount"] == phv["paneCount"] and phv["collapseCount"] == phv["paneCount"], f"Phone .pane-grip / stack controls invalid: {phv}"
assert all(phv["rects"][i]["top"] >= phv["rects"][i - 1]["bottom"] for i in range(1, len(phv["rects"]))), f"Phone panes not stacked vertically: {phv}"

# Tap task-2 in Nodes (p4) -> auto-focus companion detail/conversation pane + push breadcrumb, Back -> return to Nodes (p4).
await call("Runtime.evaluate", {
    "expression": "(() => { const rows = Array.from(document.querySelectorAll('#stage .pane[data-pane-id=\"p4\"] imp-row')); const t2 = rows.find(x => (x.textContent || '').includes('task-2')); t2?.click(); })()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeId: document.querySelector('#stage .pane.active')?.dataset.paneId || null, backDisabled: document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]')?.disabled, crumbs: document.querySelectorAll('.w-crumb').length, trailLen: window.IMP_NAV?.trail().length || 0 }))()",
        "returnByValue": True,
    })
    dv_ph = r["result"]["value"]
    if dv_ph["activeId"] and dv_ph["activeId"] != "p4" and not dv_ph["backDisabled"] and dv_ph["trailLen"] >= 2:
        break
    await asyncio.sleep(0.1)
assert dv_ph["activeId"] != "p4" and not dv_ph["backDisabled"] and dv_ph["crumbs"] == 0 and dv_ph["trailLen"] >= 2, f"Phone tap-to-detail did not focus companion pane + push nav history: {dv_ph}"

await call("Runtime.evaluate", {
    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]').click()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelector('#stage .pane.active')?.dataset.paneId || null",
        "returnByValue": True,
    })
    if r["result"]["value"] == "p4":
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == "p4", f"Phone Back did not restore previous active pane p4: {r}"

# Select Conversation (p7) in Phone stack before Fold resize draft & scroll checks.
await call("Runtime.evaluate", {
    "expression": "window.TMUX_RUN_CMD({cmd: 'select-pane', target: 'p7'})",
    "awaitPromise": True,
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelector('#stage .pane.active')?.dataset.paneId || null",
        "returnByValue": True,
    })
    if r["result"]["value"] == "p7":
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == "p7", f"Phone select p7 failed: {r}"

# Fold unfolded (768x900): 2 side-by-side balanced panes + pills + count badge + 1-tap Zoom/Unzoom + draft & scroll preservation across resize.
pre_scroll = await call("Runtime.evaluate", {
    "expression": "(() => { const st = document.createElement('style'); st.id = 'cdp-scroll-test'; st.textContent = '#stage .pane[data-pane-id=\"p7\"] .pane-body { max-height: 12px !important; overflow: auto !important; }'; document.head.appendChild(st); const p7 = document.querySelector('#stage .pane[data-pane-id=\"p7\"]'); const stageCmp = p7?.querySelector('imp-composer'); const mobCmp = document.querySelector('#floatingLayer [data-mobile-omni=\"1\"] imp-composer'); const cmp = (stageCmp && getComputedStyle(stageCmp).display !== 'none') ? stageCmp : (mobCmp || stageCmp); const ed = cmp?.querySelector('[data-cmp-editor=\"1\"]'); if (cmp && ed) { ed.focus(); cmp.value = 'FoldDraft'; ed.dispatchEvent(new Event('input', {bubbles:true})); } if (stageCmp && stageCmp !== cmp) { stageCmp.value = 'FoldDraft'; } const pb = p7?.querySelector('.pane-body'); if (pb) { pb.scrollTop = 48; } return pb ? { sh: pb.scrollHeight, ch: pb.clientHeight, st: pb.scrollTop } : null; })()",
    "returnByValue": True,
})
assert pre_scroll["result"]["value"] and pre_scroll["result"]["value"]["st"] >= 30, f"pre_scroll failed: {pre_scroll}"
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 900, "deviceScaleFactor": 2, "mobile": False})
await asyncio.sleep(0.2)
fd = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane'));
        const r0 = panes[0]?.getBoundingClientRect();
        const r1 = panes[1]?.getBoundingClientRect();
        const pills = document.querySelectorAll('#stage .pane-switcher .pane-pill').length;
        const countBadge = document.querySelectorAll('#stage .pane-switcher .pane-switcher-count').length;
        const swRect = document.querySelector('#stage .pane-switcher')?.getBoundingClientRect();
        const moreBtn = !!document.querySelector('#stage .pane-switcher [data-action="pane-switcher-more"]');
        const p7 = document.querySelector('#stage .pane[data-pane-id="p7"]');
        const draft = p7?.querySelector('imp-composer')?.value || null;
        const scrollTop = p7?.querySelector('.pane-body')?.scrollTop || 0;
        return {
            mode: document.body.dataset.viewportMode,
            paneCount: panes.length,
            r0: r0 ? { left: r0.left, top: r0.top, w: r0.width, h: r0.height } : null,
            r1: r1 ? { left: r1.left, top: r1.top, w: r1.width, h: r1.height } : null,
            pills, countBadge, swH: swRect ? Math.round(swRect.height) : 0, moreBtn, draft, scrollTop,
            activeWin: document.querySelector('header [data-widget-kind="window-bar"] .w-win-tab.active')?.dataset.windowId,
        };
    })()""",
    "returnByValue": True,
})
fdv = fd["result"]["value"]
assert fdv["mode"] == "fold" and fdv["paneCount"] == 2 and fdv["pills"] >= 5 and fdv["countBadge"] == 0 and fdv["moreBtn"], f"Fold mode invalid: {fdv}"
assert abs(fdv["r0"]["top"] - fdv["r1"]["top"]) <= 2.0 and fdv["r1"]["left"] > fdv["r0"]["left"] and fdv["r0"]["w"] >= 260 and fdv["r1"]["w"] >= 260 and fdv["r0"]["h"] >= 450 and fdv["r1"]["h"] >= 450, f"Fold panes not side-by-side balanced full height: {fdv}"
assert fdv["draft"] == "FoldDraft" and fdv["scrollTop"] >= 30 and fdv["activeWin"] == "w3", f"Fold resize lost draft/scroll/window: {fdv}"

# Zoom & Unzoom via .pane-switcher ⋯ menu on Fold.
await call("Runtime.evaluate", {"expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"pane-zoom-toggle\"]')?.click(); })()", "returnByValue": True})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == 1:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == 1, f"Fold zoom failed: {r}"
await call("Runtime.evaluate", {"expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"pane-zoom-toggle\"]')?.click(); })()", "returnByValue": True})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == 2:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == 2, f"Fold unzoom failed: {r}"

# Desktop (1280x800): preserves active window/pane/draft; dragging .pane-title does NOT start drag, while pointer drag on .pane-grip reorders swap-pane cleanly.
await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.2)
drag_prep = await call("Runtime.evaluate", {
    "expression": """(() => {
        const p4 = document.querySelector('#stage .pane[data-pane-id="p4"]');
        const p5 = document.querySelector('#stage .pane[data-pane-id="p5"]');
        const grip4 = p4?.querySelector('.pane-grip')?.getBoundingClientRect();
        const t4 = p4?.querySelector('.pane-hdr .pane-title')?.getBoundingClientRect();
        const h5 = p5?.querySelector('.pane-hdr')?.getBoundingClientRect();
        return {
            mode: document.body.dataset.viewportMode,
            panes: document.querySelectorAll('#stage .pane').length,
            activePane: document.querySelector('#stage .pane.active')?.dataset.paneId || null,
            draft: document.querySelector('#stage .pane[data-pane-id="p7"] imp-composer')?.value || null,
            scrollTop: document.querySelector('#stage .pane[data-pane-id="p7"] .pane-body')?.scrollTop || 0,
            k4: p4?.dataset.paneKind || null,
            k5: p5?.dataset.paneKind || null,
            tx1: t4 ? t4.left + 8 : 0, ty1: t4 ? t4.top + t4.height / 2 : 0,
            gx1: grip4 ? grip4.left + grip4.width / 2 : 0, gy1: grip4 ? grip4.top + grip4.height / 2 : 0,
            x2: h5 ? h5.left + 24 : 0, y2: h5 ? h5.top + h5.height / 2 : 0,
        };
    })()""",
    "returnByValue": True,
})
dp = drag_prep["result"]["value"]
assert dp["mode"] == "desktop" and dp["panes"] >= 3 and dp["activePane"] == "p7" and dp["draft"] == "FoldDraft" and dp["scrollTop"] >= 30, f"Desktop resize lost state: {dp}"
await call("Runtime.evaluate", {"expression": "document.getElementById('cdp-scroll-test')?.remove()", "returnByValue": True})
assert dp["k4"] and dp["k5"] and dp["k4"] != dp["k5"] and dp["gx1"] > 0 and dp["tx1"] > 0, dp

# Regression (task-3324): dragging .pane-title must NOT initiate pane drag.
await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": dp["tx1"], "y": dp["ty1"], "button": "left", "clickCount": 1})
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dp["tx1"] + 24, "y": dp["ty1"] + 12, "button": "left"})
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dp["x2"], "y": dp["y2"], "button": "left"})
await asyncio.sleep(0.05)
non_grip_drag = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), dragged: document.querySelectorAll('.pane.is-dragged-pane').length, k4: document.querySelector('#stage .pane[data-pane-id=\"p4\"]')?.dataset.paneKind || null, k5: document.querySelector('#stage .pane[data-pane-id=\"p5\"]')?.dataset.paneKind || null }))()",
    "returnByValue": True,
})
ngd = non_grip_drag["result"]["value"]
assert not ngd["dragging"] and ngd["dragged"] == 0 and ngd["k4"] == dp["k4"] and ngd["k5"] == dp["k5"], f"Desktop drag on .pane-title unexpectedly initiated drag: {ngd}"
await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": dp["x2"], "y": dp["y2"], "button": "left", "clickCount": 1})
await call("Runtime.evaluate", {"expression": "window.getSelection()?.removeAllRanges()", "returnByValue": True})

# Positive: dragging .pane-grip lifts and reorders panes cleanly without selecting text.
await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": dp["gx1"], "y": dp["gy1"], "button": "left", "clickCount": 1})
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dp["gx1"] + 4, "y": dp["gy1"], "button": "left"})
pre_slop_sel = await call("Runtime.evaluate", {"expression": "window.getSelection()?.toString() || ''", "returnByValue": True})
assert pre_slop_sel["result"]["value"] == "", f"Pre-slop mouse drag on .pane-grip selected text: {pre_slop_sel}"
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dp["gx1"] + 16, "y": dp["gy1"] + 6, "button": "left"})
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": dp["x2"], "y": dp["y2"], "button": "left"})
await asyncio.sleep(0.1)
mid_drag = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragged: document.querySelectorAll('.pane.is-dragged-pane').length, targetSlot: document.querySelectorAll('#stage .pane-drop-slot.is-target').length, sel: window.getSelection()?.toString() || '' }))()",
    "returnByValue": True,
})
mdv = mid_drag["result"]["value"]
assert mdv["dragged"] == 1 and mdv["targetSlot"] == 1 and mdv["sel"] == "", f"Mid-drag pickup/target-slot highlight missing or selected text: {mdv}"
await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": dp["x2"], "y": dp["y2"], "button": "left", "clickCount": 1})

swapped = False
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ k4: document.querySelector('#stage .pane[data-pane-id=\"p4\"]')?.dataset.paneKind || null, k5: document.querySelector('#stage .pane[data-pane-id=\"p5\"]')?.dataset.paneKind || null, dragging: document.body.classList.contains('is-pane-dragging') }))()",
        "returnByValue": True,
    })
    sv = r["result"]["value"]
    if sv["k4"] == dp["k5"] and sv["k5"] == dp["k4"] and not sv["dragging"]:
        swapped = True
        break
    await asyncio.sleep(0.1)
assert swapped, f"Pointer drag-and-drop on .pane-grip did not commit swap-pane: {sv} (expected {dp['k5']}, {dp['k4']})"

# Regression (task-3309 + task-3324): Fold mode (768x900) — .pane-grip holds touch guards (NOT whole .pane-hdr); touch on .pane-title must NOT start drag, while .pane-grip reorders cleanly.
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 900, "deviceScaleFactor": 2, "mobile": True})
await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
await asyncio.sleep(0.2)
fold_drag_prep = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane'));
        const h0 = panes[0]?.querySelector('.pane-hdr');
        const g0 = panes[0]?.querySelector('.pane-grip');
        const h1 = panes[1]?.querySelector('.pane-hdr');
        const t0 = h0?.querySelector('.pane-title');
        const hcs = h0 ? getComputedStyle(h0) : null;
        const gcs = g0 ? getComputedStyle(g0) : null;
        const bcs = panes[0]?.querySelector('.pane-body') ? getComputedStyle(panes[0].querySelector('.pane-body')) : null;
        const rg0 = g0?.getBoundingClientRect();
        const rt0 = t0?.getBoundingClientRect();
        const r1 = h1?.getBoundingClientRect();
        return {
            id0: panes[0]?.dataset.paneId || null,
            id1: panes[1]?.dataset.paneId || null,
            k0: panes[0]?.dataset.paneKind || null,
            k1: panes[1]?.dataset.paneKind || null,
            hdrTouchAction: hcs?.touchAction,
            hdrCursor: hcs?.cursor,
            gripUserSelect: gcs?.userSelect,
            gripWebkitUserSelect: gcs?.webkitUserSelect,
            gripTouchAction: gcs?.touchAction,
            bodyUserSelect: bcs?.userSelect,
            tx0: rt0 ? rt0.left + 8 : 0, ty0: rt0 ? rt0.top + rt0.height / 2 : 0,
            gx0: rg0 ? rg0.left + rg0.width / 2 : 0, gy0: rg0 ? rg0.top + rg0.height / 2 : 0,
            x1: r1 ? r1.left + 24 : 0, y1: r1 ? r1.top + r1.height / 2 : 0,
        };
    })()""",
    "returnByValue": True,
})
fdp = fold_drag_prep["result"]["value"]
assert fdp["gripUserSelect"] == "none" and fdp["gripWebkitUserSelect"] == "none" and fdp["gripTouchAction"] == "none", f"Fold .pane-grip CSS missing selection/touch guards: {fdp}"
assert fdp["hdrTouchAction"] != "none" and fdp["hdrCursor"] != "grab", f"Fold .pane-hdr must not hijack cursor/touch-action: {fdp}"
assert fdp["bodyUserSelect"] != "none", f"Pane body text selection must stay enabled: {fdp}"
assert fdp["id0"] and fdp["id1"] and fdp["k0"] != fdp["k1"] and fdp["gx0"] > 0 and fdp["tx0"] > 0, fdp

# Negative: touching & holding .pane-title in Fold mode must NOT start drag.
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": fdp["tx0"], "y": fdp["ty0"], "id": 10}]})
await asyncio.sleep(0.2)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": fdp["x1"], "y": fdp["y1"], "id": 10}]})
await asyncio.sleep(0.05)
fold_title_drag = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), holding: document.querySelectorAll('.is-pane-holding').length, dragged: document.querySelectorAll('.pane.is-dragged-pane').length }))()",
    "returnByValue": True,
})
ftd = fold_title_drag["result"]["value"]
assert not ftd["dragging"] and ftd["holding"] == 0 and ftd["dragged"] == 0, f"Fold touch on .pane-title unexpectedly initiated drag: {ftd}"
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})

# Positive: immediate touch drag on .pane-grip (including vertical component) without waiting 150ms.
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": fdp["gx0"], "y": fdp["gy0"], "id": 1}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": fdp["gx0"], "y": fdp["gy0"] + 22, "id": 1}]})
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": fdp["x1"], "y": fdp["y1"], "id": 1}]})
await asyncio.sleep(0.05)
fold_mid = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragged: document.querySelectorAll('.pane.is-dragged-pane').length, stageDragged: document.querySelectorAll('#stage .pane.is-dragged-pane').length, detachedBodyDragged: document.querySelectorAll('body > .pane.is-dragged-pane').length, targetSlot: document.querySelectorAll('#stage .pane-drop-slot.is-target').length, sel: window.getSelection()?.toString() || '' }))()",
    "returnByValue": True,
})
fmv = fold_mid["result"]["value"]
assert fmv["dragged"] == 1 and fmv["stageDragged"] == 1 and fmv["detachedBodyDragged"] == 0 and fmv["targetSlot"] == 1 and fmv["sel"] == "", f"Immediate .pane-grip touch drag failed, detached paneEl, or selected text: {fmv}"
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})

fold_swapped = False
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": f"(() => ({{ k0: document.querySelector('#stage .pane[data-pane-id=\"{fdp['id0']}\"]')?.dataset.paneKind || null, k1: document.querySelector('#stage .pane[data-pane-id=\"{fdp['id1']}\"]')?.dataset.paneKind || null, dragging: document.body.classList.contains('is-pane-dragging'), sel: window.getSelection()?.toString() || '' }}))()",
        "returnByValue": True,
    })
    fsv = r["result"]["value"]
    if fsv["k0"] == fdp["k1"] and fsv["k1"] == fdp["k0"] and not fsv["dragging"] and fsv["sel"] == "":
        fold_swapped = True
        break
    await asyncio.sleep(0.1)
assert fold_swapped, f"Fold .pane-grip touch drag did not commit swap-pane: {fsv} (expected {fdp['k1']}, {fdp['k0']})"

# Regression (task-3314 + task-3318): renderStage() firing during 150ms touch hold on .pane-grip defers cleanly instead of cancelling hold or hijacking detached DOM, and lifts pane cleanly until touchEnd.
hold_race_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const g = document.querySelector('#stage .pane .pane-grip')?.getBoundingClientRect(); return g ? { x: g.left + g.width / 2, y: g.top + g.height / 2 } : null; })()",
    "returnByValue": True,
})
hrp = hold_race_pt["result"]["value"]
assert hrp, f"Missing .pane-grip for hold-race check: {hrp}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": hrp["x"], "y": hrp["y"], "id": 9}]})
await asyncio.sleep(0.025)
holding_pre = await call("Runtime.evaluate", {
    "expression": "document.querySelectorAll('#stage .pane.is-pane-holding').length",
    "returnByValue": True,
})
assert holding_pre["result"]["value"] == 1, f"Immediate .is-pane-holding feedback missing on touchStart: {holding_pre}"
await call("Runtime.evaluate", {"expression": "window.TMUX_RERENDER()"})
await asyncio.sleep(0.22)
lifted_check = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), dragged: document.querySelectorAll('#stage .pane.is-dragged-pane').length, detached: document.querySelectorAll('body > .pane.is-dragged-pane').length, dropSlots: document.querySelectorAll('#stage .pane-drop-slot').length, stagePanes: document.querySelectorAll('#stage .pane').length }))()",
    "returnByValue": True,
})
lcv = lifted_check["result"]["value"]
assert lcv["dragging"] and lcv["dragged"] == 1 and lcv["detached"] == 0 and lcv["dropSlots"] == 1 and lcv["stagePanes"] == 2, f"Touch hold after deferred rerender did not lift pane cleanly: {lcv}"
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.1)
stuck_check = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), dragged: document.querySelectorAll('.pane.is-dragged-pane').length, holding: document.querySelectorAll('.is-pane-holding').length, dropSlots: document.querySelectorAll('#stage .pane-drop-slot').length, stagePanes: document.querySelectorAll('#stage .pane').length }))()",
    "returnByValue": True,
})
scv = stuck_check["result"]["value"]
assert not scv["dragging"] and scv["dragged"] == 0 and scv["holding"] == 0 and scv["dropSlots"] == 0 and scv["stagePanes"] == 2, f"Touch hold release left stuck drag state: {scv}"
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn slack_nested_split_gutter_drag_resizes_thread_without_snapback() {
    let body_py = r#"
await call("Emulation.setDeviceMetricsOverride", {"width": 1920, "height": 1080, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w7'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'kill-pane', target: 'p16'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'split-window', target: 'p15', dir: 'horizontal', ratio: 0.60, pane_kind: 'channel-feed', pane_title: 'Channel'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.2)
pre = await call("Runtime.evaluate", {
    "expression": """(() => {
        const ch = document.querySelector('#stage .pane[data-pane-kind="channels"]')?.getBoundingClientRect();
        const cf = document.querySelector('#stage .pane[data-pane-kind="channel-feed"]')?.getBoundingClientRect();
        const th = document.querySelector('#stage .pane[data-pane-kind="thread"]')?.getBoundingClientRect();
        const g = document.querySelector('#stage > .split.horizontal > .gutter.horizontal')?.getBoundingClientRect();
        return { chW: ch?.width || 0, cfW: cf?.width || 0, thW: th?.width || 0, gx: g ? g.left + g.width / 2 : 0, gy: g ? g.top + g.height / 2 : 0 };
    })()""",
    "returnByValue": True,
})
pv = pre["result"]["value"]
assert pv["thW"] > 1400 and pv["cfW"] < 220 and pv["gx"] > 0, f"Precondition Slack nested split not reproduced: {pv}"
await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": pv["gx"], "y": pv["gy"], "button": "left", "clickCount": 1})
await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": 1248, "y": pv["gy"], "button": "left"})
await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": 1248, "y": pv["gy"], "button": "left", "clickCount": 1})
await asyncio.sleep(0.35)
after = await call("Runtime.evaluate", {
    "expression": "(() => ({ chW: document.querySelector('#stage .pane[data-pane-kind=\"channels\"]')?.getBoundingClientRect().width || 0, cfW: document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"]')?.getBoundingClientRect().width || 0, thW: document.querySelector('#stage .pane[data-pane-kind=\"thread\"]')?.getBoundingClientRect().width || 0 }))()",
    "returnByValue": True,
})
av = after["result"]["value"]
assert av["thW"] < 800 and av["cfW"] > 420 and av["chW"] > 600, f"Slack Thread pane snapped back instead of shrinking: before={pv} after={av}"
shot = await call("Page.captureScreenshot", {"format": "png"})
assert len(shot.get("data", "")) > 1000, "missing post-resize screenshot"
await call("Runtime.evaluate", {"expression": "window.__preReload = 1", "returnByValue": True})
await call("Page.reload", {"ignoreCache": False})
for _ in range(50):
    await asyncio.sleep(0.15)
    rdy = await call("Runtime.evaluate", {"expression": "!window.__preReload && typeof window.TMUX_RUN_CMD === 'function' && !!document.querySelector('#stage .pane[data-pane-kind=\"thread\"]')", "returnByValue": True})
    if rdy["result"]["value"]:
        break
reloaded = await call("Runtime.evaluate", {
    "expression": "(() => ({ chW: document.querySelector('#stage .pane[data-pane-kind=\"channels\"]')?.getBoundingClientRect().width || 0, cfW: document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"]')?.getBoundingClientRect().width || 0, thW: document.querySelector('#stage .pane[data-pane-kind=\"thread\"]')?.getBoundingClientRect().width || 0 }))()",
    "returnByValue": True,
})
rv = reloaded["result"]["value"]
assert rv["thW"] < 800 and rv["cfW"] > 420, f"Resized Thread width did not persist across reload: {rv}"
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn slack_post_mouseup_rerender_holds_dragged_ratio_without_snapback() {
    let body_py = r#"
await call("Emulation.setDeviceMetricsOverride", {"width": 1920, "height": 1080, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd:'select-window',target:'w7'})", "awaitPromise": True, "returnByValue": True}); await asyncio.sleep(0.2)
pv = (await call("Runtime.evaluate", {"expression": "(() => { const th = document.querySelector('#stage .pane[data-pane-kind=\"thread\"]')?.getBoundingClientRect(); const gs = Array.from(document.querySelectorAll('#stage .gutter.horizontal')).map(g => g.getBoundingClientRect()); const g = gs[1] || gs[0]; return { thW: th?.width || 0, gx: g ? g.left + g.width / 2 : 0, gy: g ? g.top + g.height / 2 : 0 }; })()", "returnByValue": True}))["result"]["value"]
assert pv["thW"] > 500 and pv["gx"] > 0, f"Precondition Slack split missing: {pv}"
await call("Runtime.evaluate", {"expression": "(() => { const orig = window.TMUX_RUN_CMD; window.TMUX_RUN_CMD = async (p) => { await new Promise(r => setTimeout(r, 300)); return orig(p); }; })()", "returnByValue": True})
for kind, x in [("mousePressed", pv["gx"]), ("mouseMoved", pv["gx"] + 280), ("mouseReleased", pv["gx"] + 280)]:
    await call("Input.dispatchMouseEvent", {"type": kind, "x": x, "y": pv["gy"], "button": "left", **({"clickCount": 1} if kind != "mouseMoved" else {})})
await asyncio.sleep(0.05); await call("Runtime.evaluate", {"expression": "window.TMUX_RERENDER()", "returnByValue": True})
w_expr = "document.querySelector('#stage .pane[data-pane-kind=\"thread\"]')?.getBoundingClientRect().width || 0"
post_up = (await call("Runtime.evaluate", {"expression": w_expr, "returnByValue": True}))["result"]["value"]
assert post_up < pv["thW"] - 200, f"Post-mouseup SSE rerender snapped Thread back: before={pv['thW']} post_up={post_up}"
await asyncio.sleep(0.45); settled = (await call("Runtime.evaluate", {"expression": w_expr, "returnByValue": True}))["result"]["value"]
assert settled < pv["thW"] - 200, f"Settled Thread width snapped back: before={pv['thW']} settled={settled}"
"#;
    run_seeded_cdp(body_py).await;
}
