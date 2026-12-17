//! Chrome CDP tests for Phone stacked-pane touch scroll/drag/collapse/zoom and Fold touchCancel recovery.

use crate::impromptu_ui_common::run_seeded_cdp;

#[tokio::test]
async fn impromptu_tmux_ui_cdp_phone_touch_stack_and_fold_cancel() {
    let body_py = r#"
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})

# Regression (task-4122 + task-3314 + task-3320 + task-3324): Phone (390x844) defaults to single-pane .pane-switcher with Stack toggle; opting into Stack yields .is-phone-stack with touch scroll, immediate .pane-grip touch drag-and-drop, collapse, and zoom.
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
await asyncio.sleep(0.2)
phone_default_check = await call("Runtime.evaluate", {
    "expression": "(() => ({ mode: document.body.dataset.viewportMode, switcherCount: document.querySelectorAll('#stage .pane-switcher').length, paneCount: document.querySelectorAll('#stage .pane').length, stackEl: !!document.querySelector('#stage .pane-stage-body.is-phone-stack'), stackToggleH: document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]')?.getBoundingClientRect().height || 0 }))()",
    "returnByValue": True,
})
pdc = phone_default_check["result"]["value"]
assert pdc["mode"] == "phone" and pdc["switcherCount"] == 1 and pdc["paneCount"] == 1 and not pdc["stackEl"] and pdc["stackToggleH"] >= 44, f"Phone default switcher check failed: {pdc}"
await call("Runtime.evaluate", {"expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"phone-stack-toggle\"]')?.click(); })()", "returnByValue": True})
await asyncio.sleep(0.15)
phone_stack_check = await call("Runtime.evaluate", {
    "expression": "(() => ({ mode: document.body.dataset.viewportMode, switcherCount: document.querySelectorAll('#stage .pane-switcher').length, paneCount: document.querySelectorAll('#stage .pane').length, stackEl: !!document.querySelector('#stage .pane-stage-body.is-phone-stack') }))()",
    "returnByValue": True,
})
psc = phone_stack_check["result"]["value"]
assert psc["mode"] == "phone" and psc["switcherCount"] == 1 and psc["paneCount"] >= 5 and psc["stackEl"], f"Phone stack check failed: {psc}"

# Real touch vertical scroll on .pane-body in Phone mode.
scroll_prep = await call("Runtime.evaluate", {
    "expression": "(() => { const stack = document.querySelector('#stage .pane-stage-body.is-phone-stack'); if (stack) stack.scrollTop = 0; const st = document.createElement('style'); st.id = 'cdp-touch-scroll-test'; st.textContent = '#stage .pane .pane-body { max-height: 80px !important; overflow: auto !important; }'; document.head.appendChild(st); const pb = document.querySelector('#stage .pane .pane-body'); const r = pb?.getBoundingClientRect(); return pb && r ? { x: r.left + r.width / 2, y: r.top + r.height / 2, top: r.top, bottom: r.bottom, sh: pb.scrollHeight, ch: pb.clientHeight } : null; })()",
    "returnByValue": True,
})
sp = scroll_prep["result"]["value"]
assert sp and sp["sh"] > sp["ch"], f"Phone scroll setup failed: {sp}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": sp["x"], "y": sp["y"], "id": 12}]})
for dy in (20, 45, 70):
    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": sp["x"], "y": sp["y"] - dy, "id": 12}]})
    await asyncio.sleep(0.02)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.1)
st_after = await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane .pane-body')?.scrollTop || 0", "returnByValue": True})
await call("Runtime.evaluate", {"expression": "document.getElementById('cdp-touch-scroll-test')?.remove()", "returnByValue": True})
assert st_after["result"]["value"] > 0, f"Phone touch scroll on .pane-body failed: {st_after}"

# Immediate touch drag-and-drop on .pane-grip in Phone stack (NO 150ms hold wait) reorders panes vertically.
grip_drag_prep = await call("Runtime.evaluate", {
    "expression": """(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]'));
        const g0 = panes[0]?.querySelector('.pane-grip')?.getBoundingClientRect();
        const h1 = panes[1]?.querySelector('.pane-hdr')?.getBoundingClientRect();
        return panes.length >= 2 && g0 && h1 ? {
            id0: panes[0].dataset.paneId,
            id1: panes[1].dataset.paneId,
            k0: panes[0].dataset.paneKind,
            k1: panes[1].dataset.paneKind,
            gx: g0.left + g0.width / 2, gy: g0.top + g0.height / 2,
            tx: h1.left + h1.width / 2, ty: h1.top + h1.height / 2,
        } : null;
    })()""",
    "returnByValue": True,
})
gdp = grip_drag_prep["result"]["value"]
assert gdp and gdp["k0"] != gdp["k1"], f"Phone grip drag prep failed: {gdp}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": gdp["gx"], "y": gdp["gy"], "id": 21}]})
await asyncio.sleep(0.02)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": gdp["gx"], "y": gdp["gy"] + 16, "id": 21}]})
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": gdp["tx"], "y": gdp["ty"], "id": 21}]})
await asyncio.sleep(0.04)
grip_mid = await call("Runtime.evaluate", {
    "expression": "(() => { const slot = document.querySelector('#stage .pane-drop-slot.is-target'); return { dragged: document.querySelectorAll('#stage .pane.is-dragged-pane').length, targetSlot: document.querySelectorAll('#stage .pane-drop-slot.is-target').length, slotH: slot ? slot.getBoundingClientRect().height : 0, sel: window.getSelection()?.toString() || '' }; })()",
    "returnByValue": True,
})
gmv = grip_mid["result"]["value"]
assert gmv["dragged"] == 1 and gmv["targetSlot"] == 1 and gmv["slotH"] >= 180 and gmv["sel"] == "", f"Phone immediate .pane-grip touch drag failed or slot collapsed: {gmv}"

# Drag down into the bottom edge of .is-phone-stack to verify edge auto-scroll increments stack.scrollTop.
edge_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const st = document.querySelector('#stage .pane-stage-body.is-phone-stack'); const r = st?.getBoundingClientRect(); return st && r ? { x: r.left + r.width / 2, y: r.bottom - 16, before: st.scrollTop } : null; })()",
    "returnByValue": True,
})
ep = edge_pt["result"]["value"]
assert ep, "Missing .is-phone-stack for edge auto-scroll"
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": ep["x"], "y": ep["y"], "id": 21}]})
await asyncio.sleep(0.25)
post_autoscroll = await call("Runtime.evaluate", {
    "expression": "document.querySelector('#stage .pane-stage-body.is-phone-stack')?.scrollTop || 0",
    "returnByValue": True,
})
assert post_autoscroll["result"]["value"] > ep["before"], f"Phone stack edge auto-scroll did not increment scrollTop: before={ep['before']} after={post_autoscroll}"
# Move back onto panes[1] slot before release so panes[0] <-> panes[1] swap assertion stays exact.
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": gdp["tx"], "y": gdp["ty"] - post_autoscroll["result"]["value"], "id": 21}]})
await asyncio.sleep(0.04)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})

grip_swapped = False
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": f"(() => ({{ k0: document.querySelector('#stage .pane[data-pane-id=\"{gdp['id0']}\"]')?.dataset.paneKind || null, k1: document.querySelector('#stage .pane[data-pane-id=\"{gdp['id1']}\"]')?.dataset.paneKind || null, dragging: document.body.classList.contains('is-pane-dragging') }}))()",
        "returnByValue": True,
    })
    gsv = r["result"]["value"]
    if gsv["k0"] == gdp["k1"] and gsv["k1"] == gdp["k0"] and not gsv["dragging"]:
        grip_swapped = True
        break
    await asyncio.sleep(0.1)
assert grip_swapped, f"Phone .pane-grip touch drag did not commit swap-pane: {gsv}"

# Negative regression (task-3324): touching/swiping .pane-title in Phone stack must NOT start drag, and vertical swipe on .pane-title scrolls .is-phone-stack normally.
title_drag_prep = await call("Runtime.evaluate", {
    "expression": """(() => {
        const stack = document.querySelector('#stage .pane-stage-body.is-phone-stack');
        if (stack) stack.scrollTop = 0;
        const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]'));
        const t1 = panes[1]?.querySelector('.pane-hdr .pane-title')?.getBoundingClientRect();
        return panes.length >= 2 && t1 ? {
            id0: panes[0].dataset.paneId,
            id1: panes[1].dataset.paneId,
            k0: panes[0].dataset.paneKind,
            k1: panes[1].dataset.paneKind,
            tx1: t1.left + 12, ty1: t1.top + t1.height / 2,
        } : null;
    })()""",
    "returnByValue": True,
})
tdp = title_drag_prep["result"]["value"]
assert tdp and tdp["k0"] != tdp["k1"], f"Phone title non-drag prep failed: {tdp}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": tdp["tx1"], "y": tdp["ty1"], "id": 22}]})
await asyncio.sleep(0.2)
for dy in (30, 70, 120):
    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": tdp["tx1"], "y": tdp["ty1"] - dy, "id": 22}]})
    await asyncio.sleep(0.02)
await asyncio.sleep(0.15)
mid_title_check = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), holding: document.querySelectorAll('.is-pane-holding').length, dragged: document.querySelectorAll('.pane.is-dragged-pane').length, scrollTop: document.querySelector('#stage .pane-stage-body.is-phone-stack')?.scrollTop || 0 }))()",
    "returnByValue": True,
})
mtc = mid_title_check["result"]["value"]
assert not mtc["dragging"] and mtc["holding"] == 0 and mtc["dragged"] == 0 and mtc["scrollTop"] > 0, f"Phone .pane-title touch unexpectedly dragged or blocked stack scroll: {mtc}"
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.15)
post_title_kinds = await call("Runtime.evaluate", {
    "expression": f"(() => ({{ k0: document.querySelector('#stage .pane[data-pane-id=\"{tdp['id0']}\"]')?.dataset.paneKind || null, k1: document.querySelector('#stage .pane[data-pane-id=\"{tdp['id1']}\"]')?.dataset.paneKind || null }}))()",
    "returnByValue": True,
})
ptk = post_title_kinds["result"]["value"]
assert ptk["k0"] == tdp["k0"] and ptk["k1"] == tdp["k1"], f"Phone .pane-title touch unexpectedly reordered panes: {ptk}"

# Real touch tap on Phone collapse button and Zoom/Unzoom button inside .pane-hdr, plus spurious pointercancel resilience & scrolled-stack drag.
await call("Runtime.evaluate", {
    "expression": "(() => { const st = document.querySelector('#stage .pane-stage-body.is-phone-stack'); if (st) st.scrollTop = 0; })()",
    "returnByValue": True,
})
await asyncio.sleep(0.05)
collapse_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const st = document.querySelector('#stage .pane-stage-body.is-phone-stack'); const b = document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-collapse\"]'); const r = b?.getBoundingClientRect(); const hit = r ? document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2) : null; return r ? { x: r.left + r.width / 2, y: r.top + r.height / 2, scrollTop: st?.scrollTop || 0, hitTag: hit?.tagName, hitAction: hit?.getAttribute?.('data-action'), hitCls: hit?.className } : null; })()",
    "returnByValue": True,
})
cpt = collapse_pt["result"]["value"]
assert cpt, "Missing collapse button on Phone pane-hdr"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": cpt["x"], "y": cpt["y"], "id": 23}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.05)
collapsed_state = await call("Runtime.evaluate", {
    "expression": "(() => { const p = document.querySelector('#stage .pane'); return { collapsed: p?.classList.contains('is-collapsed'), collapseMode: p?.dataset.collapseMode || null, bodyH: p?.querySelector('.pane-body')?.getBoundingClientRect().height || 0 }; })()",
    "returnByValue": True,
})
assert collapsed_state["result"]["value"]["collapsed"] and collapsed_state["result"]["value"]["collapseMode"] == "vertical" and collapsed_state["result"]["value"]["bodyH"] == 0, f"Phone collapse tap failed: {collapsed_state} cpt={cpt}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": cpt["x"], "y": cpt["y"], "id": 24}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.05)
expanded_state = await call("Runtime.evaluate", {
    "expression": "(() => { const p = document.querySelector('#stage .pane'); return { collapsed: p?.classList.contains('is-collapsed'), bodyH: p?.querySelector('.pane-body')?.getBoundingClientRect().height || 0 }; })()",
    "returnByValue": True,
})
assert not expanded_state["result"]["value"]["collapsed"] and expanded_state["result"]["value"]["bodyH"] > 50, f"Phone expand tap failed: {expanded_state}"

# Phone Zoom & Unzoom via touch tap on inline Maximize/Restore icon (still zero .pane-switcher tabs).
ph_zoom_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const b = document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-zoom-toggle\"]'); const r = b?.getBoundingClientRect(); return r && r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()",
    "returnByValue": True,
})
pzp = ph_zoom_pt["result"]["value"]
assert pzp, "Missing inline Maximize icon in Phone stack"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": pzp["x"], "y": pzp["y"], "id": 25}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "(() => ({ count: document.querySelectorAll('#stage .pane').length, sw: document.querySelectorAll('#stage .pane-switcher').length, anims: (document.getElementById('stage')?.getAnimations?.({ subtree: true }) || []).some(a => a.playState === 'running') }))()", "returnByValue": True})
    if r["result"]["value"]["count"] == 1 and not r["result"]["value"]["anims"]:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"]["count"] == 1 and r["result"]["value"]["sw"] == 0, f"Phone Zoom failed: {r}"
ph_unzoom_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const b = document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-zoom-toggle\"]'); const r = b?.getBoundingClientRect(); return r && r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()",
    "returnByValue": True,
})
puz = ph_unzoom_pt["result"]["value"]
assert puz, "Missing inline Restore icon in zoomed Phone pane"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": puz["x"], "y": puz["y"], "id": 26}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] >= 5:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] >= 5, f"Phone Unzoom did not restore stacked panes: {r}"
await asyncio.sleep(0.18)

# Scroll down Phone stack, then drag panes[2] onto panes[3] via .pane-grip while a spurious pointercancel fires mid-drag.
scrolled_prep = await call("Runtime.evaluate", {
    "expression": """(() => {
        const stack = document.querySelector('#stage .pane-stage-body.is-phone-stack');
        if (!stack) return null;
        stack.scrollTop = Math.min(420, stack.scrollHeight - stack.clientHeight);
        const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]'));
        const g2 = panes[2]?.querySelector('.pane-grip')?.getBoundingClientRect();
        const h3 = panes[3]?.querySelector('.pane-hdr')?.getBoundingClientRect();
        return panes.length >= 4 && stack.scrollTop > 0 && g2 && h3 ? {
            scrollTop: stack.scrollTop,
            id2: panes[2].dataset.paneId,
            id3: panes[3].dataset.paneId,
            k2: panes[2].dataset.paneKind,
            k3: panes[3].dataset.paneKind,
            gx: g2.left + g2.width / 2, gy: g2.top + g2.height / 2,
            hx: h3.left + h3.width / 2, hy: h3.top + h3.height / 2,
        } : null;
    })()""",
    "returnByValue": True,
})
scp = scrolled_prep["result"]["value"]
assert scp and scp["k2"] != scp["k3"], f"Scrolled Phone stack prep failed: {scp}"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": scp["gx"], "y": scp["gy"], "id": 27}]})
await asyncio.sleep(0.02)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": scp["gx"], "y": scp["gy"] + 16, "id": 27}]})
await call("Runtime.evaluate", {
    "expression": "window.dispatchEvent(new PointerEvent('pointercancel', { pointerId: 999, pointerType: 'touch', bubbles: true }))",
    "returnByValue": True,
})
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": scp["hx"], "y": scp["hy"], "id": 27}]})
await asyncio.sleep(0.04)
sc_mid = await call("Runtime.evaluate", {
    "expression": "(() => { const rj = (r) => r ? {t: Math.round(r.top), b: Math.round(r.bottom), h: Math.round(r.height)} : null; const st = document.querySelector('#stage .pane-stage-body.is-phone-stack'); return { dragged: document.querySelectorAll('#stage .pane.is-dragged-pane').length, targetSlot: document.querySelectorAll('#stage .pane-drop-slot.is-target').length, hdr: rj(document.querySelector('header')?.getBoundingClientRect()), sr: rj(st?.getBoundingClientRect()), scrollTop: st?.scrollTop, slots: Array.from(document.querySelectorAll('#stage .pane-slot')).map(e => ({id: e.dataset.paneId, hasPh: !!e.querySelector('.pane-drop-slot'), hasTarget: !!e.querySelector('.pane-drop-slot.is-target'), r: rj(e.getBoundingClientRect())})) }; })()",
    "returnByValue": True,
})
assert sc_mid["result"]["value"]["dragged"] == 1 and sc_mid["result"]["value"]["targetSlot"] == 1, f"Spurious pointercancel broke scrolled TouchEvent drag: {sc_mid} scp={scp}"
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
sc_swapped = False
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": f"(() => ({{ k2: document.querySelector('#stage .pane[data-pane-id=\"{scp['id2']}\"]')?.dataset.paneKind || null, k3: document.querySelector('#stage .pane[data-pane-id=\"{scp['id3']}\"]')?.dataset.paneKind || null, dragging: document.body.classList.contains('is-pane-dragging') }}))()",
        "returnByValue": True,
    })
    scv2 = r["result"]["value"]
    if scv2["k2"] == scp["k3"] and scv2["k3"] == scp["k2"] and not scv2["dragging"]:
        sc_swapped = True
        break
    await asyncio.sleep(0.1)
assert sc_swapped, f"Scrolled Phone stack touch drag did not commit swap-pane: {scv2}"

# Real touch tap on .pane-hdr inline Maximize/Restore icon works even when has-multi-pane in Fold mode,
# and adjacent .pane-hdr-actions ::after touch hitboxes stay disjoint (pane-close never steals taps from pane-feedback).
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 900, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.2)
hitbox_check = await call("Runtime.evaluate", {
    "expression": """(() => {
        const btns = Array.from(document.querySelectorAll('#stage .pane .pane-hdr .pane-hdr-actions > button'));
        const fb = btns.find(b => b.dataset.action === 'pane-feedback');
        const cl = btns.find(b => b.dataset.action === 'pane-close');
        if (!fb || !cl) return { ok: false, reason: 'missing buttons' };
        const fr = fb.getBoundingClientRect();
        const cr = cl.getBoundingClientRect();
        const hitRightOfFb = document.elementFromPoint(fr.right - 0.5, fr.top + fr.height / 2);
        const hitMidGapFbSide = document.elementFromPoint(fr.right + 0.5, fr.top + fr.height / 2);
        const hitLeftOfClose = document.elementFromPoint(cr.left + 0.5, cr.top + cr.height / 2);
        const hitTopEdgeOfFb = document.elementFromPoint(fr.left + fr.width / 2, fr.top - 2);
        return {
            ok: (hitRightOfFb === fb || fb.contains(hitRightOfFb))
                && hitMidGapFbSide !== cl && !cl.contains(hitMidGapFbSide)
                && (hitLeftOfClose === cl || cl.contains(hitLeftOfClose))
                && (hitTopEdgeOfFb === fb || fb.contains(hitTopEdgeOfFb)),
            hitRightAction: hitRightOfFb?.closest('button')?.dataset.action || null,
            hitGapAction: hitMidGapFbSide?.closest('button')?.dataset.action || null,
            hitCloseAction: hitLeftOfClose?.closest('button')?.dataset.action || null,
            hitTopEdgeAction: hitTopEdgeOfFb?.closest('button')?.dataset.action || null,
        };
    })()""",
    "returnByValue": True,
})
assert hitbox_check["result"]["value"]["ok"], f"Adjacent .pane-hdr-actions ::after hitboxes overlap: {hitbox_check}"
zoom_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const b = document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-zoom-toggle\"]'); const r = b?.getBoundingClientRect(); return r && r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()",
    "returnByValue": True,
})
zp = zoom_pt["result"]["value"]
assert zp, "Missing inline Maximize icon inside .pane-hdr"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": zp["x"], "y": zp["y"], "id": 13}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == 1:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == 1, f"Touch tap on .pane-hdr Maximize failed: {r}"

# Unzoom via touch tap so Fold returns to 2 panes, then verify touchCancel mid-drag on .pane-grip restores clean state.
unzoom_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const b = document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-zoom-toggle\"]'); const r = b?.getBoundingClientRect(); return r && r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null; })()",
    "returnByValue": True,
})
uzp = unzoom_pt["result"]["value"]
assert uzp, "Missing inline Restore icon inside zoomed .pane-hdr"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": uzp["x"], "y": uzp["y"], "id": 14}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == 2:
        break
    await asyncio.sleep(0.1)
assert r["result"]["value"] == 2, f"Touch tap unzoom failed: {r}"

cancel_pt = await call("Runtime.evaluate", {
    "expression": "(() => { const g = document.querySelector('#stage .pane .pane-grip')?.getBoundingClientRect(); return g ? { x: g.left + g.width / 2, y: g.top + g.height / 2 } : null; })()",
    "returnByValue": True,
})
cp = cancel_pt["result"]["value"]
assert cp, "Missing .pane-grip for touchCancel test"
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": cp["x"], "y": cp["y"], "id": 15}]})
await asyncio.sleep(0.025)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": cp["x"] + 24, "y": cp["y"] + 8, "id": 15}]})
await asyncio.sleep(0.04)
await call("Input.dispatchTouchEvent", {"type": "touchCancel", "touchPoints": []})
await asyncio.sleep(0.1)
post_cancel = await call("Runtime.evaluate", {
    "expression": "(() => ({ dragging: document.body.classList.contains('is-pane-dragging'), dragged: document.querySelectorAll('.pane.is-dragged-pane').length, dropSlots: document.querySelectorAll('#stage .pane-drop-slot').length, stagePanes: document.querySelectorAll('#stage .pane').length }))()",
    "returnByValue": True,
})
pcv = post_cancel["result"]["value"]
assert not pcv["dragging"] and pcv["dragged"] == 0 and pcv["dropSlots"] == 0 and pcv["stagePanes"] == 2, f"touchCancel mid-drag left stuck drag state: {pcv}"
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn impromptu_tmux_ui_cdp_single_line_header_more_split_and_phone_resize() {
    let body_py = r#"
# 1. Desktop (1440x900): single-line header <= 48px, legacy selects hidden, tonal active tab, no .pane-split-select, and ⋮ Split with….
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
for _ in range(40):
    boot = (await call("Runtime.evaluate", {
        "expression": "Boolean(window.IMP?.api && document.querySelector('.w-win-tab[data-window-id]') && document.querySelector('select[data-action=\"window-select\"]'))",
        "returnByValue": True,
    }))["result"]["value"]
    if boot:
        break
    await asyncio.sleep(0.1)
assert boot, "Header window-bar did not mount"
await call("Runtime.evaluate", {
    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent?.trim() === 'Models')?.click()",
})
for _ in range(40):
    ok = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"models\"]'))",
        "returnByValue": True,
    }))["result"]["value"]
    if ok:
        break
    await asyncio.sleep(0.1)
assert ok, "Models window did not mount"

desk = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const hdr = document.querySelector('header')?.getBoundingClientRect();
        const wb = document.getElementById('impHeaderWinBar')?.getBoundingClientRect();
        const main = document.querySelector('main')?.getBoundingClientRect();
        const actTab = document.querySelector('.w-win-tab.active');
        const actBg = actTab ? getComputedStyle(actTab).backgroundColor : '';
        const ssW = document.getElementById('sessionSelect')?.getBoundingClientRect().width || 0;
        const nsW = document.getElementById('newSessionBtn')?.getBoundingClientRect().width || 0;
        const lsW = document.getElementById('layoutSelect')?.getBoundingClientRect().width || 0;
        const brW = document.querySelector('header .brand')?.getBoundingClientRect().width || 0;
        const stCount = document.querySelectorAll('select[data-action="store-select"]').length;
        const splitSelCount = document.querySelectorAll('#stage .pane-split-select').length;
        return {
            hdrH: hdr?.height || 0,
            wbInHdr: Boolean(hdr && wb && wb.top >= hdr.top - 1 && wb.bottom <= hdr.bottom + 1),
            mainTop: main?.top || 0,
            ssW, nsW, lsW, brW, stCount, splitSelCount, actBg,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert 0 < desk["hdrH"] <= 48 and desk["wbInHdr"] and desk["mainTop"] <= 52, desk
assert desk["ssW"] == 0 and desk["nsW"] == 0 and desk["lsW"] == 0 and desk["brW"] == 0 and desk["stCount"] == 0, desk
assert desk["splitSelCount"] == 0 and "0.5 0.175 258" not in desk["actBg"], desk

# Split Models pane via ⋮ overflow menu ("Split with…"): first collapse docked right-hand model panes if present so 1->2 split yields 2 panes for mobile stack check.
await call("Runtime.evaluate", {"expression": """(async () => {
    const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]'));
    for (const p of panes.slice(1).reverse()) {
        const extra = p.dataset.paneId;
        if (extra && window.IMP?.runCmd) await window.IMP.runCmd({ cmd: 'kill-pane', target: extra });
    }
})()"""})
for _ in range(30):
    one_pane = (await call("Runtime.evaluate", {
        "expression": "document.querySelectorAll('#stage .pane').length === 1",
        "returnByValue": True,
    }))["result"]["value"]
    if one_pane:
        break
    await asyncio.sleep(0.1)
assert one_pane, "Failed to collapse Models to 1 pane before split test"
split_res = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const hasMore = Boolean(document.querySelector('#stage .pane .pane-hdr [data-action="pane-more"]'));
        const btn = document.querySelector('#stage .pane .pane-hdr [data-action="pane-split-h"]');
        if (btn) btn.click();
        return { hasMore, clicked: Boolean(btn) };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
if not split_res["clicked"]:
    # Single-pane win hides .pane-hdr on desktop; test split via window.TMUX_RUN_CMD then verify inline icons appear on both panes.
    await call("Runtime.evaluate", {
        "expression": "window.TMUX_RUN_CMD({ cmd: 'split-window', dir: 'horizontal', ratio: 0.45, pane_kind: 'events', pane_title: 'Events' })",
        "awaitPromise": True,
    })
assert not split_res["hasMore"], split_res
for _ in range(40):
    split_ok = (await call("Runtime.evaluate", {
        "expression": "document.querySelectorAll('#stage .pane').length === 2",
        "returnByValue": True,
    }))["result"]["value"]
    if split_ok:
        break
    await asyncio.sleep(0.1)
assert split_ok, "Split did not add second pane"

# 2. Mobile 443x447 (Models 2-pane stack): single-line inline header, full-height fill, touch drag resize + dblclick reset + collapse reflow.
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
await asyncio.sleep(0.25)

mob_default = (await call("Runtime.evaluate", {
    "expression": "(() => ({ switcher: document.querySelectorAll('#stage .pane-switcher').length, singleSlot: document.querySelectorAll('#stage .phone-pane-slot.is-single').length, stackCount: document.querySelectorAll('#stage .pane-stage-body.is-phone-stack').length }))()",
    "returnByValue": True,
}))["result"]["value"]
assert mob_default["switcher"] == 1 and mob_default["singleSlot"] == 1 and mob_default["stackCount"] == 0, mob_default
await call("Runtime.evaluate", {"expression": "(() => { const mb = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); mb?.click(); mb?.parentElement?.querySelector('[data-action=\"phone-stack-toggle\"]')?.click(); })()", "returnByValue": True})
await asyncio.sleep(0.15)
mob_before = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const hdr = document.querySelector('header')?.getBoundingClientRect();
        const wb = document.getElementById('impHeaderWinBar')?.getBoundingClientRect();
        const main = document.querySelector('main')?.getBoundingClientRect();
        const stage = document.getElementById('stage')?.getBoundingClientRect();
        const stack = document.querySelector('#stage .pane-stage-body.is-phone-stack');
        const padBottom = stack ? parseFloat(getComputedStyle(stack).paddingBottom || '0') : 0;
        const slots = Array.from(document.querySelectorAll('#stage .pane-stage-body.is-phone-stack > .phone-pane-slot'));
        const gutters = Array.from(document.querySelectorAll('#stage .pane-stage-body.is-phone-stack > .phone-stack-gutter'));
        const r0 = slots[0]?.getBoundingClientRect();
        const r1 = slots[1]?.getBoundingClientRect();
        const gr = gutters[0]?.getBoundingClientRect();
        return {
            scrollW: document.documentElement.scrollWidth,
            innerW: window.innerWidth,
            hdrH: hdr?.height || 0,
            wbInHdr: Boolean(hdr && wb && wb.top >= hdr.top - 1 && wb.bottom <= hdr.bottom + 1),
            mainTop: main?.top || 0,
            slotCount: slots.length,
            gutterCount: gutters.length,
            gutterRole: gutters[0]?.getAttribute('role') || '',
            h0: r0 ? Math.round(r0.height) : 0,
            h1: r1 ? Math.round(r1.height) : 0,
            padBottom: Math.round(padBottom),
            bottomGap: (stage && r1) ? Math.round(stage.bottom - padBottom - r1.bottom) : 999,
            gx: gr ? gr.left + gr.width / 2 : 0,
            gy: gr ? gr.top + gr.height / 2 : 0,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_before["scrollW"] <= mob_before["innerW"] and 0 < mob_before["hdrH"] <= 48 and mob_before["wbInHdr"] and mob_before["mainTop"] <= 50, mob_before
assert mob_before["slotCount"] == 2 and mob_before["gutterCount"] == 1 and mob_before["gutterRole"] == "separator", mob_before
assert mob_before["padBottom"] <= 20 and mob_before["bottomGap"] <= 4, f"Expected reclaimed bottom clearance on phone stack, got {mob_before}"

# Touch drag gutter downward by +55px -> top pane grows, bottom pane shrinks.
await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": mob_before["gx"], "y": mob_before["gy"], "id": 41}]})
await asyncio.sleep(0.02)
await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": mob_before["gx"], "y": mob_before["gy"] + 55, "id": 41}]})
await asyncio.sleep(0.03)
await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
await asyncio.sleep(0.18)

mob_after_drag = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const slots = Array.from(document.querySelectorAll('#stage .pane-stage-body.is-phone-stack > .phone-pane-slot'));
        const r0 = slots[0]?.getBoundingClientRect();
        const r1 = slots[1]?.getBoundingClientRect();
        const g = document.querySelector('#stage .phone-stack-gutter');
        return { h0: r0 ? Math.round(r0.height) : 0, h1: r1 ? Math.round(r1.height) : 0, ariaNow: g?.getAttribute('aria-valuenow') || '' };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_after_drag["h0"] > mob_before["h0"] + 25 and mob_after_drag["h1"] < mob_before["h1"] - 25, (mob_before, mob_after_drag)

# Double-click equalizes weights back near 50/50.
await call("Runtime.evaluate", {
    "expression": "document.querySelector('#stage .phone-stack-gutter')?.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }))",
})
await asyncio.sleep(0.06)
mob_eq = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const slots = Array.from(document.querySelectorAll('#stage .pane-stage-body.is-phone-stack > .phone-pane-slot'));
        return { h0: Math.round(slots[0].getBoundingClientRect().height), h1: Math.round(slots[1].getBoundingClientRect().height) };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert abs(mob_eq["h0"] - mob_eq["h1"]) <= 6, mob_eq

# Collapse first pane -> first slot shrinks to header height, second pane fills remaining viewport height.
await call("Runtime.evaluate", {
    "expression": "document.querySelector('#stage .pane .pane-hdr [data-action=\"pane-collapse\"]')?.click()",
})
await asyncio.sleep(0.18)
mob_col = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const stage = document.getElementById('stage')?.getBoundingClientRect();
        const stack = document.querySelector('#stage .pane-stage-body.is-phone-stack');
        const padBottom = stack ? parseFloat(getComputedStyle(stack).paddingBottom || '0') : 0;
        const slots = Array.from(document.querySelectorAll('#stage .pane-stage-body.is-phone-stack > .phone-pane-slot'));
        const r0 = slots[0]?.getBoundingClientRect();
        const r1 = slots[1]?.getBoundingClientRect();
        return {
            collapsed0: slots[0]?.classList.contains('is-slot-collapsed'),
            h0: r0 ? Math.round(r0.height) : 0,
            h1: r1 ? Math.round(r1.height) : 0,
            padBottom: Math.round(padBottom),
            bottomGap: (stage && r1) ? Math.round(stage.bottom - padBottom - r1.bottom) : 999,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_col["collapsed0"] and mob_col["h0"] <= 52 and mob_col["h1"] > mob_eq["h1"] + 60 and mob_col["padBottom"] <= 20 and mob_col["bottomGap"] <= 4, mob_col

# 3. Single-window session on mobile hides redundant window switcher while Views… lives in overflow menu.
await call("Runtime.evaluate", {
    "expression": "window.TMUX_RUN_CMD({ cmd: 'new-session', name: 'solo-s' })",
    "awaitPromise": True,
})
for _ in range(30):
    single_win = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const wt = document.querySelector('.w-win-tabs');
            const slot = wt?.closest('.w-rollup-slot[data-widget-kind="window-tabs"]');
            const vs = document.querySelector('select[data-action="window-select"]');
            const ov = document.querySelector('button[data-action="mobile-feedback"]');
            return wt ? { count: wt.dataset.winCount || '', slotW: slot?.getBoundingClientRect().width || 0, vsW: vs?.getBoundingClientRect().width || 0, ovW: ov?.getBoundingClientRect().width || 0 } : null;
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if single_win and single_win["count"] == "1":
        break
    await asyncio.sleep(0.1)
assert single_win and single_win["count"] == "1" and single_win["slotW"] == 0 and single_win["vsW"] == 0 and single_win["ovW"] >= 33, single_win
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
"#;
    run_seeded_cdp(body_py).await;
}
