//! Chrome CDP tests for initial load, shortcuts, geometry, omni, popups, breadcrumbs, splits, and hard refresh.

use crate::impromptu_ui_common::run_seeded_cdp;

#[tokio::test]
async fn impromptu_tmux_ui_cdp_navigation_shortcuts_and_overlays() {
    let body_py = r#"
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ui: typeof window.IMP?.ui, toast: typeof window.IMP?.toast, nav: typeof window.IMP_NAV?.back, shortcuts: typeof window.IMP_SHORTCUTS?.toggleOmni, activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || null, panes: document.querySelectorAll('.pane').length, projRows: document.querySelectorAll('[data-widget=\"projects\"] imp-row').length, projDetail: document.querySelectorAll('[data-widget=\"project-detail\"]').length, fab: document.querySelectorAll('imp-fab').length, omni: document.querySelectorAll('#floatingLayer .tmux-floating-widget[data-widget-kind=\"omni\"] imp-composer textarea').length, omniBtn: document.querySelectorAll('[data-widget=\"omni-btn\"]').length, winbar: document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-window-bar').length, toastHost: document.querySelectorAll('#floatingLayer .tmux-floating-widget[data-widget-kind=\"toast\"]').length, omniInPane: document.querySelectorAll('#stage [data-widget-kind=\"omni\"], .pane [data-widget=\"omni\"]').length, kv: document.querySelectorAll('imp-kv').length, toasts: document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast').length, legacyToasts: document.querySelectorAll('#toastLayer .tmux-toast').length}))()",
        "returnByValue": True,
    })
    v = r["result"]["value"]
    if v["activeWin"] == "w7" and v["panes"] == 3 and v["winbar"] == 1 and v["toastHost"] == 1 and v["omniBtn"] >= 1:
        break
    await asyncio.sleep(0.15)
assert v["ui"] == "function" and v["toast"] == "function" and v["nav"] == "function" and v["shortcuts"] == "function", v
assert v["activeWin"] == "w7" and v["panes"] == 3 and v["fab"] == 0 and v["omni"] == 0 and v["omniBtn"] >= 1 and v["winbar"] == 1 and v["toastHost"] == 1 and v["omniInPane"] == 0, v
assert v["toasts"] == 0 and v["legacyToasts"] == 0, f"historical toast replayed on initial load: {v}"

# Switch to Projects (w2) to verify project widgets before testing overlays/shortcuts/nav.
await call("Runtime.evaluate", {
    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab[data-window-id=\"w2\"]')?.click()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || null, panes: document.querySelectorAll('.pane').length, projRows: document.querySelectorAll('[data-widget=\"projects\"] imp-row').length, projDetail: document.querySelectorAll('[data-widget=\"project-detail\"]').length, kv: document.querySelectorAll('imp-kv').length }))()",
        "returnByValue": True,
    })
    pv_w2 = r["result"]["value"]
    if pv_w2["activeWin"] == "w2" and pv_w2["panes"] == 2 and pv_w2["projRows"] >= 1 and pv_w2["projDetail"] == 1 and pv_w2["kv"] >= 1:
        break
    await asyncio.sleep(0.15)
assert pv_w2["activeWin"] == "w2" and pv_w2["panes"] == 2 and pv_w2["projRows"] >= 1 and pv_w2["projDetail"] == 1 and pv_w2["kv"] >= 1, pv_w2

# Default Mod+Shift+p (Ctrl+Shift+P on Linux/Win, Cmd+Shift+P on macOS/iOS) opens floating W['omni'] and suppresses browser default; old Mod+k does not; Escape / backdrop / omni-btn toggle cleanly.
async def send_key(key, code, modifiers=0, vk=None):
    vkey = vk if vk is not None else (ord(key.upper()) if len(key) == 1 else 27)
    await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})
    await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})

await send_key("k", "KeyK", modifiers=2)
await asyncio.sleep(0.15)
old_k = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
assert old_k["result"]["value"] == 0, f"old Mod+k should not open omni: {old_k}"

btn_badge = await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"omni-btn\"] .w-shortcut-kbd')?.textContent || ''", "returnByValue": True})
assert btn_badge["result"]["value"] == "Ctrl+Shift+P", f"expected Ctrl+Shift+P omni-btn label on Linux, got {btn_badge}"

# Verify preventDefault() blocks browser Ctrl+Shift+P default cleanly.
prev_linux = await call("Runtime.evaluate", {
    "expression": "(() => { const ev = new KeyboardEvent('keydown', { key: 'P', code: 'KeyP', ctrlKey: true, shiftKey: true, bubbles: true, cancelable: true }); const ret = window.dispatchEvent(ev); return { ret, defaultPrevented: ev.defaultPrevented }; })()",
    "returnByValue": True,
})
assert prev_linux["result"]["value"] == {"ret": False, "defaultPrevented": True}, f"Ctrl+Shift+P was not prevented: {prev_linux}"
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 1:
        break
    await asyncio.sleep(0.05)
await send_key("Escape", "Escape", modifiers=0)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 0, "Escape did not close floating omni after dispatchEvent"

await send_key("P", "KeyP", modifiers=10, vk=80)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "(() => ({ omni: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea').length, focused: document.activeElement === document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'), backdrop: document.querySelectorAll('#floatingLayer .w-omni-backdrop').length, kbd: document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] [data-omni-kbd]')?.textContent || '' }))()", "returnByValue": True})
    ov = ro["result"]["value"]
    if ov["omni"] == 1 and ov["focused"] and ov["backdrop"] == 1:
        break
    await asyncio.sleep(0.1)
assert ov["omni"] == 1 and ov["focused"] and ov["backdrop"] == 1 and ov["kbd"] == "Ctrl+Shift+P", f"Mod+Shift+p (Ctrl+Shift+P) did not open/focus floating omni cleanly: {ov}"
await send_key("Escape", "Escape", modifiers=0)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 0, "Escape did not close floating omni"

# Verify Apple OS (MacIntel) resolves Mod+Shift+p to Cmd+Shift+P (metaKey+shiftKey), suppresses default, and rejects Ctrl+Shift+P.
await call("Runtime.evaluate", {
    "expression": "(() => { window.__origPlatDesc = Object.getOwnPropertyDescriptor(Navigator.prototype, 'platform') || Object.getOwnPropertyDescriptor(navigator, 'platform'); Object.defineProperty(navigator, 'platform', { value: 'MacIntel', configurable: true }); window.IMP_SHORTCUTS.set(window.IMP_SHORTCUTS.get()); })()",
    "returnByValue": True,
})
mac_badge = await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"omni-btn\"] .w-shortcut-kbd')?.textContent || ''", "returnByValue": True})
assert mac_badge["result"]["value"] == "⌘⇧P", f"expected ⌘⇧P omni-btn label on macOS, got {mac_badge}"
await send_key("P", "KeyP", modifiers=10, vk=80)
await asyncio.sleep(0.12)
mac_ctrl = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
assert mac_ctrl["result"]["value"] == 0, "Ctrl+Shift+P should not trigger Mod+Shift+p on macOS"
prev_mac = await call("Runtime.evaluate", {
    "expression": "(() => { const ev = new KeyboardEvent('keydown', { key: 'P', code: 'KeyP', metaKey: true, shiftKey: true, bubbles: true, cancelable: true }); const ret = window.dispatchEvent(ev); return { ret, defaultPrevented: ev.defaultPrevented }; })()",
    "returnByValue": True,
})
assert prev_mac["result"]["value"] == {"ret": False, "defaultPrevented": True}, f"Cmd+Shift+P was not prevented on macOS: {prev_mac}"
await send_key("Escape", "Escape", modifiers=0)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
await send_key("P", "KeyP", modifiers=12, vk=80)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 1:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 1, f"Cmd+Shift+P did not open omni on macOS: {ro}"
await send_key("Escape", "Escape", modifiers=0)
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 0, "Escape did not close macOS floating omni"
await call("Runtime.evaluate", {
    "expression": "(() => { if (window.__origPlatDesc) Object.defineProperty(navigator, 'platform', window.__origPlatDesc); else delete navigator.platform; window.IMP_SHORTCUTS.set(window.IMP_SHORTCUTS.get()); })()",
    "returnByValue": True,
})
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"omni-btn\"]')?.click()", "returnByValue": True})
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer .w-omni-backdrop').length", "returnByValue": True})
    if ro["result"]["value"] == 1:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 1, "omni-btn did not open floating omni"
await call("Runtime.evaluate", {"expression": "document.querySelector('#floatingLayer .w-omni-backdrop')?.click()", "returnByValue": True})
for _ in range(20):
    ro = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
    if ro["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
assert ro["result"]["value"] == 0, "backdrop click did not close floating omni"

# Geometry checks: W['window-bar'] unified inside single-row <header> above .pane-hdr without occlusion, header tabs hidden, zero floating window-bar, zero breadcrumbs, toast docked bottom-left.
geom = await call("Runtime.evaluate", {
    "expression": "(() => { const hdr = document.querySelector('header')?.getBoundingClientRect(); const wb = document.querySelector('header [data-widget-kind=\"window-bar\"]')?.getBoundingClientRect(); const floatingWb = document.querySelectorAll('#floatingLayer [data-widget-kind=\"window-bar\"]').length; const crumbs = document.querySelectorAll('.w-crumb, .w-breadcrumbs').length; const pane = document.querySelector('#stage .pane .pane-hdr')?.getBoundingClientRect(); const toastHost = document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.getBoundingClientRect(); const tabsDisp = getComputedStyle(document.getElementById('windowTabs')).display; const newDisp = getComputedStyle(document.getElementById('newWindowBtn')).display; const cloneDisp = getComputedStyle(document.getElementById('cloneWindowBtn')).display; return { hdrTop: hdr?.top, hdrBottom: hdr?.bottom, hdrHeight: hdr?.height, wbTop: wb?.top, wbBottom: wb?.bottom, floatingWb, crumbs, paneTop: pane?.top, toastLeft: toastHost?.left, toastBottom: toastHost?.bottom, vh: window.innerHeight, tabsDisp, newDisp, cloneDisp }; })()",
    "returnByValue": True,
})
gv = geom["result"]["value"]
assert gv["floatingWb"] == 0 and gv["crumbs"] == 0, f"floating window-bar or breadcrumbs still present: {gv}"
assert gv["hdrHeight"] <= 48 and gv["wbTop"] >= gv["hdrTop"] - 1 and gv["wbBottom"] <= gv["hdrBottom"] + 1 and gv["hdrBottom"] <= gv["paneTop"], f"window-bar not unified inside single-line header above pane-hdr: {gv}"
assert gv["tabsDisp"] == "none" and gv["newDisp"] == "none" and gv["cloneDisp"] == "none", f"header tabs not hidden: {gv}"
assert gv["toastLeft"] <= 32 and gv["toastBottom"] > gv["vh"] / 2, f"toast host not bottom-left docked: {gv}"

# Click Open Work from Project Details to enter Work (w3, 3 panes).
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"open-project-work\"]')?.click()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId, panes: document.querySelectorAll('#stage .pane').length }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["activeWin"] == "w3" and r["result"]["value"]["panes"] >= 3:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"]["activeWin"] == "w3" and r["result"]["value"]["panes"] >= 3, r

# Server display-message command routes through W['toast'] (not legacy #toastLayer).
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'display-message', text: 'via-tmux', level: 'ok'})", "awaitPromise": True, "returnByValue": True})
dm_res = await call("Runtime.evaluate", {
    "expression": "(() => ({ floatingToasts: Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast')).map(e => e.textContent), legacyToasts: document.querySelectorAll('#toastLayer .tmux-toast').length }))()",
    "returnByValue": True,
})
dm = dm_res["result"]["value"]
assert dm["legacyToasts"] == 0 and any("via-tmux" in t for t in dm["floatingToasts"]), f"display-message bypassed W['toast']: {dm}"

# Rerender during typing preserves floating omni DOM/draft without flicker, and submit closes omni.
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
draft_val = await call("Runtime.evaluate", {
    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.focus(); ta.value = 'Draft In Flight'; ta.dispatchEvent(new Event('input', {bubbles:true})); window.TMUX_RERENDER(); return document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea')?.value; })()",
    "returnByValue": True,
})
assert draft_val["result"]["value"] == "Draft In Flight", draft_val
await call("Runtime.evaluate", {
    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.value = 'CDP Live Task'; ta.dispatchEvent(new Event('input', {bubbles:true})); ta.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true})); })()",
    "returnByValue": True,
})
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({hidden: document.getElementById('popupLayer')?.hidden, omniOpen: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, toast: Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast')).map(e => e.textContent || '').join(' | '), legacyToasts: document.querySelectorAll('#toastLayer .tmux-toast').length, body: document.getElementById('stage')?.innerText || ''}))()",
        "returnByValue": True,
    })
    av = r["result"]["value"]
    if av["hidden"] and av["omniOpen"] == 0 and ("Asked" in av["toast"] or "CDP Live Task" in av["toast"]) and "CDP Live Task" in av["body"]:
        break
    await asyncio.sleep(0.15)
assert av["hidden"] and av["omniOpen"] == 0 and av["legacyToasts"] == 0 and ("Asked" in av["toast"] or "CDP Live Task" in av["toast"]) and "CDP Live Task" in av["body"], av

# Floating W['popup'] mounts inside #floatingLayer (replacing #popupLayer imperative chrome).
await call("Runtime.evaluate", {"expression": "window.IMP.popup('node-detail', 'Inspect Task 1', {node_id: 'task-1'})", "awaitPromise": True, "returnByValue": True})
pop_res = await call("Runtime.evaluate", {
    "expression": "(() => ({ card: document.querySelectorAll('#floatingLayer [data-widget-kind=\"popup\"] .w-popup-card').length, legacyHidden: document.getElementById('popupLayer')?.hidden, kv: document.querySelectorAll('#floatingLayer [data-widget-kind=\"popup\"] imp-kv').length, title: document.querySelector('#floatingLayer [data-widget-kind=\"popup\"] .w-popup-title')?.textContent || '' }))()",
    "returnByValue": True,
})
pv_pop = pop_res["result"]["value"]
assert pv_pop["card"] == 1 and pv_pop["legacyHidden"] and pv_pop["kv"] >= 1 and "Inspect Task 1" in pv_pop["title"], pv_pop
await call("Runtime.evaluate", {"expression": "document.querySelector('#floatingLayer [data-widget-kind=\"popup\"] [data-action=\"popup-close\"]').click()", "returnByValue": True})
for _ in range(20):
    pop_closed = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"popup\"]').length", "returnByValue": True})
    if pop_closed["result"]["value"] == 0:
        break
    await asyncio.sleep(0.1)
assert pop_closed["result"]["value"] == 0, pop_closed

# Nav trail (← Back, zero breadcrumbs) + Lateral window switching in W['window-bar'].
await call("Runtime.evaluate", {
    "expression": "(() => { const rows = Array.from(document.querySelectorAll('.pane imp-row')); const t2 = rows.find(r => (r.textContent || '').includes('task-2')); if (t2) t2.click(); })()",
    "returnByValue": True,
})
await asyncio.sleep(0.2)
await call("Runtime.evaluate", {
    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab[data-window-id=\"w4\"]')?.click()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId, crumbs: document.querySelectorAll('.w-crumb').length, trailLen: window.IMP_NAV?.trail().length || 0, trailTop: window.IMP_NAV?.trail().slice(-1)[0]?.windowId || null, backDisabled: document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    nv = r["result"]["value"]
    if nv["activeWin"] == "w4" and nv["trailTop"] == "w4" and nv["trailLen"] >= 2 and not nv["backDisabled"]:
        break
    await asyncio.sleep(0.15)
assert nv["activeWin"] == "w4" and nv["trailTop"] == "w4" and nv["crumbs"] == 0 and nv["trailLen"] >= 2 and not nv["backDisabled"], nv
# Clickable edge row in W['edges'] (split into w4) pushes nav history and Back steps back cleanly.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'split-window', target: 'p9', dir: 'horizontal', ratio: 0.5, pane_kind: 'edges', pane_title: 'Edges'})", "awaitPromise": True, "returnByValue": True})
for _ in range(20):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelectorAll('[data-widget=\"edges\"] .w-edge-row').length",
        "returnByValue": True,
    })
    if r["result"]["value"] >= 1:
        break
    await asyncio.sleep(0.15)
trail_before_edge = nv["trailLen"]
await call("Runtime.evaluate", {
    "expression": "document.querySelector('[data-widget=\"edges\"] .w-edge-row')?.click()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {
        "expression": "window.IMP_NAV?.trail().length || 0",
        "returnByValue": True,
    })
    if r["result"]["value"] >= trail_before_edge + 1:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"] >= trail_before_edge + 1, f"clickable edge did not push nav history: {r}"
await call("Runtime.evaluate", {
    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]').click()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId, trailLen: window.IMP_NAV?.trail().length || 0 }))()",
        "returnByValue": True,
    })
    bv = r["result"]["value"]
    if bv["trailLen"] == trail_before_edge and bv["activeWin"] == "w4":
        break
    await asyncio.sleep(0.15)
assert bv["trailLen"] == trail_before_edge and bv["activeWin"] == "w4", f"Back did not step back one nav history entry: {bv}"
await call("Runtime.evaluate", {"expression": "window.IMP_NAV?.jump(0)", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId, backDisabled: document.querySelector('header [data-widget-kind=\"window-bar\"] [data-action=\"nav-back\"]')?.disabled, trail: window.IMP_NAV?.trail().map(e => e.windowId) || [] }))()",
        "returnByValue": True,
    })
    bv2 = r["result"]["value"]
    if bv2["activeWin"] == "w7" and bv2["backDisabled"] and len(bv2["trail"]) == 1:
        break
    await asyncio.sleep(0.15)
assert bv2["activeWin"] == "w7" and bv2["backDisabled"] and len(bv2["trail"]) == 1, f"Nav jump(0) did not return to w8: {bv2}"

# Switch to Work (w3) for split-window (+ Split & Thread ◫) and kill-pane (×) controls.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.15)

# In-Window split-window (+ Split & Thread ◫) and kill-pane (×) controls.
before_panes = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
bp = before_panes["result"]["value"]
await call("Runtime.evaluate", {
    "expression": "document.querySelector('[data-action=\"open-thread-pane\"]')?.click()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == bp + 1:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"] == bp + 1, f"Thread split button did not add pane: {r}"
close_res = await call("Runtime.evaluate", {
    "expression": "(() => { const panes = Array.from(document.querySelectorAll('#stage .pane')); const thPane = panes.filter(p => (p.querySelector('.pane-hdr')?.textContent || '').includes('conversation')).pop(); const closeBtn = thPane?.querySelector('.pane-hdr [data-action=\"pane-close\"]'); const wasDisabled = closeBtn?.disabled; closeBtn?.click(); return { paneId: thPane?.dataset.paneId || '', hasClose: Boolean(closeBtn), wasDisabled, err: document.getElementById('errorText')?.textContent || '' }; })()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == bp:
        break
    await asyncio.sleep(0.15)
else:
    diag = await call("Runtime.evaluate", {
        "expression": "(() => ({ panes: Array.from(document.querySelectorAll('#stage .pane')).map(p => ({ id: p.dataset.paneId, kind: p.dataset.paneKind, hdr: p.querySelector('.pane-hdr')?.textContent || '', hasMore: Boolean(p.querySelector('[data-action=\"pane-more\"]')), hasClose: Boolean(p.querySelector('[data-action=\"pane-close\"]')) })) }))()",
        "returnByValue": True,
    })
    assert r["result"]["value"] == bp, f"kill-pane did not close Thread pane: {r}; close_res={close_res}; diag={diag}"

# Verify .pane-split-select and .pane-hdr [data-action="pane-more"] are removed, and inline Split horizontal / Close icons work.
await call("Runtime.evaluate", {
    "expression": """(() => {
        if (document.querySelectorAll('#stage .pane-split-select').length > 0) throw new Error('pane-split-select still present');
        if (document.querySelectorAll('#stage .pane-hdr [data-action="pane-more"]').length > 0) throw new Error('pane-more still present on pane-hdr');
        const splitBtn = document.querySelector('#stage .pane .pane-hdr [data-action="pane-split-h"]');
        if (!splitBtn) throw new Error('missing inline pane-split-h button');
        splitBtn.click();
    })()""",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == bp + 1:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"] == bp + 1, f"split-window did not add pane: {r}"
await call("Runtime.evaluate", {
    "expression": "(() => { const panes = Array.from(document.querySelectorAll('#stage .pane')); const lastPane = panes[panes.length - 1]; lastPane?.querySelector('.pane-hdr [data-action=\"pane-close\"]')?.click(); })()",
    "returnByValue": True,
})
for _ in range(20):
    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True})
    if r["result"]["value"] == bp:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"] == bp, f"kill-pane did not close pane: {r}"

# Floating widget unmounts cleanly via close-floating and remounts via display-floating.
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'close-floating', target: 'omni'})", "awaitPromise": True, "returnByValue": True})
unm = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
assert unm["result"]["value"] == 0, f"omni did not unmount on close-floating: {unm}"
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'display-floating', kind: 'omni', title: 'Omni'})", "awaitPromise": True, "returnByValue": True})
rem = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea').length", "returnByValue": True})
assert rem["result"]["value"] == 1, f"omni did not remount on display-floating: {rem}"
await call("Page.reload", {"ignoreCache": True})
await asyncio.sleep(0.6)
r = await call("Runtime.evaluate", {
    "expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast, #toastLayer .tmux-toast').length",
    "returnByValue": True,
})
assert r["result"]["value"] == 0, f"stale toast replayed after reload: {r}"

# Top-right hard refresh button clears caches, hard-reloads, and strips _r.
pos = await call("Runtime.evaluate", {
    "expression": "(() => { const b = document.getElementById('hardRefreshBtn'); const f = document.getElementById('impHeaderWinBar'); const m = document.querySelector('main'); if (!b || !f || !m) return null; const br = b.getBoundingClientRect(), fr = f.getBoundingClientRect(), mr = m.getBoundingClientRect(); return { w: br.width, h: br.height, right: br.right, fRight: fr.right, top: br.top, mTop: mr.top }; })()",
    "returnByValue": True,
})
pv2 = pos["result"]["value"]
assert pv2 and pv2["w"] > 0 and pv2["h"] > 0 and pv2["right"] >= pv2["fRight"] and pv2["top"] < pv2["mTop"], f"hardRefreshBtn not top-right: {pv2}"
await call("Runtime.evaluate", {
    "expression": "window.__preHardRefreshMarker = 'alive'; ('caches' in window ? caches.open('impromptu-store-shell-test').then(c => c.put('/', new Response('stale'))) : Promise.resolve())",
    "awaitPromise": True,
    "returnByValue": True,
})
await call("Runtime.evaluate", {
    "expression": "document.getElementById('hardRefreshBtn').click()",
    "returnByValue": True,
})
reloaded = False
for _ in range(40):
    await asyncio.sleep(0.15)
    try:
        chk = await call("Runtime.evaluate", {
            "expression": "(() => ({ marker: window.__preHardRefreshMarker || null, search: window.location.search, panes: document.querySelectorAll('.pane').length, btn: !!document.getElementById('hardRefreshBtn') }))()",
            "returnByValue": True,
        })
        cv = chk["result"]["value"]
        if cv["marker"] is None and cv["btn"] and cv["panes"] >= 2 and "_r=" not in cv["search"]:
            reloaded = True
            break
    except Exception:
        pass
assert reloaded, "hardRefreshBtn did not hard-reload page and strip _r"
has_stale_cache = await call("Runtime.evaluate", {
    "expression": "('caches' in window ? caches.keys().then(ks => ks.includes('impromptu-store-shell-test')) : Promise.resolve(false))",
    "awaitPromise": True,
    "returnByValue": True,
})
assert not has_stale_cache["result"]["value"], "hardRefreshBtn did not clear CacheStorage"
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn impromptu_tmux_ui_cdp_toast_and_hard_refresh_recovery() {
    let body_py = r#"
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "typeof window.TMUX_TOAST === 'function' && typeof window.TMUX_RERENDER === 'function' && !!document.getElementById('hardRefreshBtn') && !!document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')",
        "returnByValue": True,
    })
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"], "UI never became ready"

# 1. Floating toast DOM node is preserved across TMUX_RERENDER() and auto-dismisses cleanly.
await call("Runtime.evaluate", {
    "expression": "(() => { window.TMUX_TOAST('Rerender safe toast', 'info', 900); window.__toastEl = document.querySelector('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast'); })()",
    "returnByValue": True,
})
t0 = await call("Runtime.evaluate", {
    "expression": "(() => { const before = window.__toastEl; window.TMUX_RERENDER(); return { existed: !!before, stillConnected: !!before && before.isConnected, count: document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast').length }; })()",
    "returnByValue": True,
})
tv0 = t0["result"]["value"]
assert tv0["existed"] and tv0["stillConnected"] and tv0["count"] == 1, f"TMUX_RERENDER wiped active toast DOM node: {tv0}"

dismissed = False
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast').length",
        "returnByValue": True,
    })
    if r["result"]["value"] == 0:
        dismissed = True
        break
    await asyncio.sleep(0.1)
assert dismissed, "Toast did not auto-dismiss after durationMs"

# 2. Extreme/non-finite durationMs (e.g. Infinity) is clamped/sanitized so it neither expires at 0ms nor stays stuck forever.
await call("Runtime.evaluate", {
    "expression": "window.TMUX_TOAST('Clamped infinite toast', 'info', Infinity)",
    "returnByValue": True,
})
await asyncio.sleep(0.25)
inf_alive = await call("Runtime.evaluate", {
    "expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast').length",
    "returnByValue": True,
})
assert inf_alive["result"]["value"] == 1, f"Infinity durationMs overflowed timer instead of clamping to bounded display: {inf_alive}"
await call("Runtime.evaluate", {
    "expression": "document.querySelector('#floatingLayer [data-widget-kind=\"toast\"] .tmux-toast')?.click()",
    "returnByValue": True,
})
await asyncio.sleep(0.1)

# 2b. Standalone components/toast.ts fallback also clamps Infinity durationMs instead of expiring at 0ms.
await call("Runtime.evaluate", {
    "expression": "(() => { window.__savedTmuxToast = window.TMUX_TOAST; window.TMUX_TOAST = undefined; window.IMP_COMPONENTS.showToast('Standalone infinite toast', 'info', Infinity); })()",
    "returnByValue": True,
})
await asyncio.sleep(0.25)
standalone_alive = await call("Runtime.evaluate", {
    "expression": "(() => { const cnt = document.querySelectorAll('#imp-toast-stack imp-toast').length; document.querySelector('#imp-toast-stack imp-toast')?.click(); window.TMUX_TOAST = window.__savedTmuxToast; return cnt; })()",
    "returnByValue": True,
})
assert standalone_alive["result"]["value"] == 1, f"Standalone showToast Infinity durationMs overflowed timer: {standalone_alive}"

# 3. hardRefreshApp recovers #hardRefreshBtn (.is-spinning / disabled) and SSE if navigation is aborted/cancelled.
# Give the page real user activation so Chrome honors beforeunload cancellation.
btn_rect = await call("Runtime.evaluate", {
    "expression": "(() => { const r = document.getElementById('hardRefreshBtn').getBoundingClientRect(); return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; })()",
    "returnByValue": True,
})
bx = btn_rect["result"]["value"]["x"]
by = btn_rect["result"]["value"]["y"]
await call("Runtime.evaluate", {
    "expression": "window.addEventListener('beforeunload', (e) => { e.preventDefault(); e.returnValue = ''; }, { once: true });",
    "returnByValue": True,
})
await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": bx, "y": by, "button": "left", "clickCount": 1})
await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": bx, "y": by, "button": "left", "clickCount": 1})

for i in range(40):
    await ws.send(json.dumps({"id": 999900 + i, "method": "Page.handleJavaScriptDialog", "params": {"accept": False}}))
    handled = False
    while True:
        msg = json.loads(await ws.recv())
        if msg.get("id") == 999900 + i:
            handled = "error" not in msg
            break
    if handled:
        break
    await asyncio.sleep(0.15)

recovered = False
last_btn = None
for _ in range(40):
    r = await call("Runtime.evaluate", {
        "expression": "(() => { const b = document.getElementById('hardRefreshBtn'); return { disabled: b.disabled, spinning: b.classList.contains('is-spinning'), busy: b.getAttribute('aria-busy'), title: b.title }; })()",
        "returnByValue": True,
    })
    last_btn = r["result"]["value"]
    if not last_btn["disabled"] and not last_btn["spinning"] and last_btn["busy"] is None:
        recovered = True
        break
    await asyncio.sleep(0.15)
assert recovered, f"hardRefreshBtn stayed stuck spinning/disabled after cancelled navigation: {last_btn}"
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn impromptu_tmux_ui_cdp_wave1_zero_thrash_and_optimistic_tabs() {
    let body_py = r#"
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "typeof window.TMUX_RERENDER === 'function' && !!document.querySelector('header .w-win-tab-indicator') && !!document.querySelector('header select[data-action=\"window-select\"]')",
        "returnByValue": True,
    })
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.15)
assert r["result"]["value"], "Window tabs indicator or layout picker never became ready"

# 1. Desktop: .split-child has zero layout-property transitions; tab & select DOM nodes survive TMUX_RERENDER().
desktop_check = await call("Runtime.evaluate", {
    "expression": """(() => {
      const sc = document.querySelector('#stage .split-child');
      const tp = sc ? getComputedStyle(sc).transitionProperty : '';
      const tabBefore = document.querySelector('header .w-win-tab[data-window-id]');
      const selBefore = document.querySelector('header select[data-action="window-select"]');
      window.TMUX_RERENDER();
      const tabAfter = document.querySelector('header .w-win-tab[data-window-id]');
      const selAfter = document.querySelector('header select[data-action="window-select"]');
      return {
        tp,
        tabPreserved: !!tabBefore && tabBefore === tabAfter,
        selPreserved: !!selBefore && selBefore === selAfter,
      };
    })()""",
    "returnByValue": True,
})
dv = desktop_check["result"]["value"]
for prop in ("flex-grow", "width", "max-width"):
    assert prop not in dv["tp"], f".split-child still transitions layout property {prop}: {dv}"
assert dv["tabPreserved"], f"window-tabs did not preserve .w-win-tab DOM node across TMUX_RERENDER: {dv}"
assert dv["selPreserved"], f"layout-picker did not preserve <select> DOM node across TMUX_RERENDER: {dv}"

# 2. Optimistic 0ms tab click updates .active & .w-win-tab-indicator synchronously BEFORE fetch('/tmux/api/cmd') resolves,
#    and layout-picker focus does not fire /api/windows when cache is warm.
opt_check = await call("Runtime.evaluate", {
    "expression": """(async () => {
      const tabs = Array.from(document.querySelectorAll('header .w-win-tab[data-window-id]'));
      if (tabs.length < 2) return { skipped: true };
      const inactive = tabs.find(t => !t.classList.contains('active'));
      const targetId = inactive.dataset.windowId;
      const ind = document.querySelector('header .w-win-tab-indicator');
      const txBefore = ind ? ind.style.transform : '';
      let releaseFetch = null;
      let cmdCalls = 0;
      let winCalls = 0;
      const origFetch = window.fetch;
      window.fetch = (input, init) => {
        const u = typeof input === 'string' ? input : (input?.url || '');
        if (u.includes('/tmux/api/cmd')) {
          cmdCalls += 1;
          return new Promise((res) => { releaseFetch = () => res(origFetch(input, init)); });
        }
        if (u.includes('/api/windows') && !u.includes('/activate')) {
          winCalls += 1;
        }
        return origFetch(input, init);
      };
      try {
        const sel = document.querySelector('header select[data-action="window-select"]');
        if (window.IMP_WINDOWS_CACHE && window.IMP_WINDOWS_CACHE.length > 0 && sel) {
          sel.focus();
          sel.blur();
        }
        const tClick0 = performance.now();
        inactive.click();
        const clickSyncMs = performance.now() - tClick0;
        const activeNow = inactive.classList.contains('active');
        const txNow = ind ? ind.style.transform : '';
        const readyNow = ind ? ind.classList.contains('is-ready') : false;
        const paneBodiesBeforeSettle = Array.from(document.querySelectorAll('#stage .pane > .pane-body')).filter((b) => !b.dataset.preserveDom);
        const targetPaneIds = new Set(
          paneBodiesBeforeSettle.map((b) => b.closest('.pane')?.dataset.paneId).filter(Boolean),
        );
        let nonPreserveRemounts = 0;
        let sawStoreRerender = false;
        const origMount = window.TMUX_MOUNT_WIDGET;
        const origRer = window.TMUX_RERENDER;
        window.TMUX_RERENDER = () => {
          sawStoreRerender = true;
          return origRer();
        };
        if (typeof origMount === 'function') {
          window.TMUX_MOUNT_WIDGET = (body, pane, ctx, raw) => {
            if (!sawStoreRerender && targetPaneIds.has(pane?.id) && !body?.dataset?.preserveDom) {
              nonPreserveRemounts += 1;
            }
            return origMount(body, pane, ctx, raw);
          };
        }
        try {
          if (releaseFetch) releaseFetch();
          await new Promise((r) => setTimeout(r, 150));
        } finally {
          if (typeof origMount === 'function') window.TMUX_MOUNT_WIDGET = origMount;
          window.TMUX_RERENDER = origRer;
        }
        // Double optimisticSelectWindow must not clobber prevWinId on rollback.
        const firstTab = tabs.find((t) => t.dataset.windowId !== targetId);
        let rollbackRestored = true;
        if (firstTab && window.IMP_BAR_OPTIMISTIC?.selectWindow) {
          const rb1 = window.IMP_BAR_OPTIMISTIC.selectWindow(firstTab.dataset.windowId);
          const rb2 = window.IMP_BAR_OPTIMISTIC.selectWindow(firstTab.dataset.windowId);
          rb2();
          const afterRb2 = document.querySelector('header .w-win-tab.active')?.dataset.windowId;
          rb1();
          const afterRb1 = document.querySelector('header .w-win-tab.active')?.dataset.windowId;
          rollbackRestored = afterRb2 === firstTab.dataset.windowId && afterRb1 === targetId;
        }
        return { skipped: false, targetId, clickSyncMs, activeNow, readyNow, txChanged: txNow !== txBefore && txNow.includes('translateX('), cmdCalls, winCalls, nonPreserveRemounts, rollbackRestored };
      } finally {
        window.fetch = origFetch;
      }
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
})
ov = opt_check["result"]["value"]
if not ov.get("skipped"):
    assert ov["activeNow"] and ov["readyNow"] and ov["txChanged"], f"Tab click did not update 0ms optimistically before fetch resolved: {ov}"
    assert ov["clickSyncMs"] < 40.0, f"Optimistic tab click sync JS exceeded 40ms budget: {ov}"
    assert ov["cmdCalls"] >= 1, f"select-window never sent server command: {ov}"
    assert ov["winCalls"] == 0, f"layout-picker focus triggered redundant /api/windows fetch: {ov}"
    assert ov["nonPreserveRemounts"] == 0 and ov["rollbackRestored"], f"Double-wipe or rollback regression: {ov}"

# 3. Phone & Fold zero-thrash stage reconciliation: shell, body, slots/split, and panes keep identical DOM nodes across TMUX_RERENDER().
for mode, w, h in [("phone", 390, 844), ("fold", 820, 900)]:
    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mode == "phone"})
    await call("Runtime.evaluate", {"expression": "window.dispatchEvent(new Event('resize')); window.TMUX_RERENDER();"})
    await asyncio.sleep(0.15)
    stage_keep = await call("Runtime.evaluate", {
        "expression": """((expectedMode) => {
          const shell0 = document.querySelector('#stage > .tmux-responsive-shell');
          const body0 = shell0?.querySelector(':scope > .pane-stage-body');
          const pane0 = document.querySelector('#stage .pane[data-pane-id]');
          const fold0 = document.querySelector('#stage .fold-split');
          window.TMUX_RERENDER();
          const shell1 = document.querySelector('#stage > .tmux-responsive-shell');
          const body1 = shell1?.querySelector(':scope > .pane-stage-body');
          const pane1 = document.querySelector('#stage .pane[data-pane-id]');
          const fold1 = document.querySelector('#stage .fold-split');
          return {
            mode: document.body.dataset.viewportMode,
            expectedMode,
            shellSame: !!shell0 && shell0 === shell1,
            bodySame: !!body0 && body0 === body1,
            paneSame: !!pane0 && pane0 === pane1,
            foldSame: expectedMode !== 'fold' || (!!fold0 && fold0 === fold1),
          };
        })(%r)""" % mode,
        "returnByValue": True,
    })
    sv = stage_keep["result"]["value"]
    assert sv["mode"] == mode and sv["shellSame"] and sv["bodySame"] and sv["paneSame"] and sv["foldSame"], f"Zero-thrash stage reconciliation failed in {mode}: {sv}"

# 4. Measure live CDP timings (w2<->w3 optimistic switch, Command Palette open, pane collapse, Views... activate with 0 /api/state calls).
await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.dispatchEvent(new Event('resize')); window.TMUX_RERENDER();"})
await asyncio.sleep(0.1)
timings = await call("Runtime.evaluate", {
    "expression": """(async () => {
      const tabs = Array.from(document.querySelectorAll('header .w-win-tab[data-window-id]'));
      const otherTab = tabs.find((t) => !t.classList.contains('active'));
      const t0 = performance.now();
      otherTab?.click();
      const tabSwitchMs = Number((performance.now() - t0).toFixed(3));
      await new Promise((r) => setTimeout(r, 80));

      const omniBtn = document.querySelector('[data-widget-kind="omni-btn"] button');
      const p0 = performance.now();
      omniBtn?.click();
      const paletteOpenMs = Number((performance.now() - p0).toFixed(3));
      const paletteOpen = !!document.querySelector('#floatingLayer [data-widget-kind="omni"]');
      await window.IMP_SHORTCUTS?.closeOmni?.();

      const colBtn = document.querySelector('#stage [data-action="pane-collapse"]');
      const c0 = performance.now();
      colBtn?.click();
      const collapseMs = Number((performance.now() - c0).toFixed(3));
      const collapsedNow = !!colBtn?.closest('.pane')?.classList.contains('is-collapsed');
      if (collapsedNow) colBtn?.click();

      let stateFetchesDuringViews = 0;
      const origFetch = window.fetch;
      window.fetch = (input, init) => {
        const u = typeof input === 'string' ? input : (input?.url || '');
        if (u.includes('/api/state')) stateFetchesDuringViews += 1;
        return origFetch(input, init);
      };
      let viewsActivateMs = null;
      try {
        const sel = document.querySelector('header select[data-action="window-select"]');
        const opt = Array.from(sel?.options || []).find((o) => o.value);
        if (sel && opt) {
          sel.value = opt.value;
          const v0 = performance.now();
          await sel.onchange(new Event('change'));
          viewsActivateMs = Number((performance.now() - v0).toFixed(3));
        }
      } finally {
        window.fetch = origFetch;
      }
      return { tabSwitchMs, paletteOpenMs, paletteOpen, collapseMs, collapsedNow, viewsActivateMs, stateFetchesDuringViews };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
})
tv = timings["result"]["value"]
import os as _os
if _os.environ.get("WAVE1_TIMINGS_OUT"):
    with open(_os.environ["WAVE1_TIMINGS_OUT"], "w") as _f:
        _f.write(json.dumps(tv))
assert tv["paletteOpen"] and tv["collapsedNow"], f"Timing probe interaction failed: {tv}"
assert tv["stateFetchesDuringViews"] == 0, f"Views... triggered /api/state blocking refresh: {tv}"
assert tv["tabSwitchMs"] < 100.0 and tv["paletteOpenMs"] < 100.0 and tv["collapseMs"] < 100.0, f"Optimistic 0ms interaction took >=100ms: {tv}"
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn select_window_by_name_and_stale_initial_state_snapshot_regression_cdp() {
    let body_py = r#"
for _ in range(40):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ ready: !!(window.IMP?.runCmd && window.TMUX_RUN_CMD && window.TMUX_APPLY_SNAPSHOT && window.IMP_TMUX_STATE?.()?.state), tabCount: document.querySelectorAll('header .w-win-tab[data-window-id]').length, activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId || null }))()",
        "returnByValue": True,
    })
    init_v = r["result"]["value"]
    if init_v["ready"] and init_v["tabCount"] >= 2 and init_v["activeWin"]:
        break
    await asyncio.sleep(0.1)
assert init_v["ready"] and init_v["tabCount"] >= 2, init_v

# 1. Calling select-window by window NAME ('Models') must not trigger spurious rollback().
models_res = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      const prevSnap = window.IMP_TMUX_STATE();
      const prevState = JSON.parse(JSON.stringify(prevSnap.state));
      const sess = prevState.sessions.find((s) => s.id === prevState.active_session) || prevState.sessions[0];
      const modelsWin = sess.windows.find((w) => w.name === 'Models');
      if (!modelsWin) return { missingModels: true };
      await window.IMP.runCmd({ cmd: 'select-window', target: 'Models' });
      const stage = document.getElementById('stage');
      const actTab = document.querySelector('header .w-win-tab.active')?.dataset.windowId || null;
      const hasModelsPane = !!document.querySelector('#stage [data-pane-kind="models"]');
      window.__prevInitialState = prevState;
      return {
        missingModels: false,
        modelsId: modelsWin.id,
        renderedWinId: stage?.dataset.renderedWinId || null,
        actTab,
        hasModelsPane,
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert not models_res.get("missingModels"), models_res
assert models_res["renderedWinId"] == models_res["modelsId"], f"select-window by name rolled back stage: {models_res}"
assert models_res["actTab"] == models_res["modelsId"], f"select-window by name rolled back active tab: {models_res}"
assert models_res["hasModelsPane"], f"Models pane not rendered immediately after select-window: {models_res}"

# 2. A stale initial GET /tmux/api/state snapshot ({ ok: true, state, events: [] }, initial=true)
#    arriving after explicit new-window + split-window must be dropped and never recreate preserveDom nodes.
stale_res = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      await window.TMUX_RUN_CMD({ cmd: 'new-window', name: 'StaleTest', pane_kind: 'agents', pane_title: 'Agents' });
      await window.TMUX_RUN_CMD({ cmd: 'split-window', dir: 'horizontal', ratio: 0.5, pane_kind: 'agent-detail', pane_title: 'Agent Detail' });
      for (let i = 0; i < 40; i++) {
        if (document.querySelector('[data-pane-kind="agents"] .pane-body') &&
            document.querySelector('[data-pane-kind="agent-detail"] imp-composer [data-cmp-editor="1"]')) {
          break;
        }
        await new Promise((r) => setTimeout(r, 50));
      }
      const stage = document.getElementById('stage');
      const winId = stage?.dataset.renderedWinId || '';
      const ab = document.querySelector('[data-pane-kind="agents"] .pane-body');
      const db = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
      const ta = db?.querySelector('imp-composer [data-cmp-editor="1"]');
      ta?.focus();

      // Replay stale initial /tmux/api/state envelope (ok: true, no emitted, no id, initial=true).
      window.TMUX_APPLY_SNAPSHOT({ ok: true, state: window.__prevInitialState, events: [] }, true);
      window.TMUX_RERENDER?.();

      // Replay stale explicit /tmux/api/cmd envelope with older event seq (< maxTmuxEventSeq).
      window.TMUX_APPLY_SNAPSHOT({ ok: true, emitted: [{ seq: 1, kind: 'window.selected' }], state: window.__prevInitialState, events: [{ seq: 1, kind: 'window.selected', payload: {} }] }, false);
      window.TMUX_RERENDER?.();

      const abAfter = document.querySelector('[data-pane-kind="agents"] .pane-body');
      const dbAfter = document.querySelector('[data-pane-kind="agent-detail"] .pane-body');
      const taAfter = dbAfter?.querySelector('imp-composer [data-cmp-editor="1"]');
      const panesBeforeSeq = document.querySelectorAll('#stage .pane').length;

      // Concurrent split-window + kill-pane without awaiting the first call must serialize cleanly.
      const splitTarget = document.querySelector('#stage .pane[data-pane-kind="agents"]')?.dataset.paneId;
      let panesAfterSeq = panesBeforeSeq;
      if (splitTarget) {
        const p1 = window.TMUX_RUN_CMD({ cmd: 'split-window', target: splitTarget, dir: 'horizontal', ratio: 0.5, pane_kind: 'events', pane_title: 'Events' });
        const p2 = window.TMUX_RUN_CMD({ cmd: 'kill-pane', target: splitTarget });
        await Promise.all([p1, p2]);
        panesAfterSeq = document.querySelectorAll('#stage .pane').length;
      }
      return {
        winId,
        winIdAfter: stage?.dataset.renderedWinId || '',
        aPres: ab?.dataset.preserveDom || '',
        dPres: db?.dataset.preserveDom || '',
        sameAb: !!ab && ab === abAfter,
        sameDb: !!db && db === dbAfter,
        sameTa: !!ta && ta === taAfter,
        focused: document.activeElement === taAfter,
        panesBeforeSeq,
        panesAfterSeq,
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert stale_res["winId"] and stale_res["winIdAfter"] == stale_res["winId"], f"stale initial state overwrote stage: {stale_res}"
assert stale_res["aPres"] == "agents" and stale_res["dPres"] == "agent-detail", stale_res
assert stale_res["sameAb"] and stale_res["sameDb"] and stale_res["sameTa"] and stale_res["focused"], f"preserveDom nodes/focus lost: {stale_res}"
assert stale_res["panesAfterSeq"] == stale_res["panesBeforeSeq"], f"concurrent split-window + kill-pane raced: {stale_res}"

# 3. Tablet (768x1024) fold-split on Agents + Agent Detail keeps balanced split widths (>=260px) and never pushes Close offscreen (>768px).
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.25)
fold_agents = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const children = Array.from(document.querySelectorAll('#stage .fold-split > .split-child')).map(el => Math.round(el.getBoundingClientRect().width));
        const closeBtn = document.querySelector('#stage [data-pane-kind="agent-detail"] .pane-hdr [data-action="pane-close"]');
        const cr = closeBtn ? closeBtn.getBoundingClientRect() : null;
        return {
            mode: document.body.dataset.viewportMode,
            children,
            closeRight: cr ? Math.round(cr.right) : 999,
            closeW: cr ? Math.round(cr.width) : 0,
            scrollW: document.documentElement.scrollWidth,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert fold_agents["mode"] == "fold" and len(fold_agents["children"]) == 2, fold_agents
assert min(fold_agents["children"]) >= 260 and fold_agents["closeW"] >= 20 and fold_agents["closeRight"] <= 768 and fold_agents["scrollW"] <= 768, fold_agents

# 4. Phone (<560px) collapses inactive window tabs cleanly and prevents mid-word slicing, while inline-form keeps 120px min-width.
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.2)
narrow_tabs = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const visTabs = Array.from(document.querySelectorAll('.w-win-tab')).filter(t => t.getBoundingClientRect().width > 0);
        const ivCss = document.getElementById('imp-impromptu-views-css')?.textContent || '';
        return {
            visCount: visTabs.length,
            visActive: visTabs.every(t => t.classList.contains('active')),
            hasInlineMinW: ivCss.includes('min-width: 120px'),
            scrollW: document.documentElement.scrollWidth,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert narrow_tabs["visCount"] <= 1 and narrow_tabs["visActive"] and narrow_tabs["hasInlineMinW"] and narrow_tabs["scrollW"] <= 443, narrow_tabs
"#;
    run_seeded_cdp(body_py).await;
}

#[tokio::test]
async fn android_swipe_back_popstate_syncs_trail_slack_drilldown_and_overlays_cdp() {
    let body_py = r#"
for _ in range(40):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ ready: !!(window.IMP?.api && window.IMP_NAV?.trail && window.IMP_BACK && document.querySelector('header [data-action=\"nav-back\"]') && document.querySelector('header .w-win-tab[data-window-id=\"w2\"]')), histState: window.history.state, trailLen: window.IMP_NAV?.trail().length || 0 }))()",
        "returnByValue": True,
    })
    init_v = r["result"]["value"]
    if init_v["ready"] and init_v["trailLen"] == 1 and isinstance(init_v["histState"], dict) and init_v["histState"].get("impNavSession"):
        break
    await asyncio.sleep(0.1)
assert init_v["ready"] and init_v["trailLen"] == 1 and init_v["histState"].get("impNavSession"), f"Initial history/nav state missing: {init_v}"

# Seed #general + #design Slack posts and a thread reply for mobile drilldown swipe-back verification.
await call("Runtime.evaluate", {
    "expression": """(async () => {
      const g = await window.IMP.api('/api/node', { body: { kind: 'post', body: { text: 'General root post', author: 'alice' } } });
      await window.IMP.api('/api/tags/apply', { body: { node_id: g.data.node.id, add: ['general'] } });
      const d = await window.IMP.api('/api/node', { body: { kind: 'post', body: { text: 'Design root post', author: 'alice' } } });
      const dId = d.data.node.id;
      await window.IMP.api('/api/tags/apply', { body: { node_id: dId, add: ['design'] } });
      const rep = await window.IMP.api('/api/node', { body: { kind: 'post', body: { text: 'Design thread reply', author: 'worker-a', reply_to: dId }, edges: ['node:' + dId] } });
      await window.IMP.api('/api/edge', { body: { src: rep.data.node.id, dst: 'node:' + dId, tags: ['replies_to'] } });
      await window.IMP.refresh();
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
})

# 1. Desktop navigation + replaceState(null, ...) preservation + window.history.back() stepping.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w2'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w4'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled, histState: window.history.state }))()",
        "returnByValue": True,
    })
    dv = r["result"]["value"]
    if dv["activeWin"] == "w4" and dv["trail"] == ["w7", "w2", "w4"] and not dv["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert dv["activeWin"] == "w4" and dv["trail"] == ["w7", "w2", "w4"] and not dv["backDisabled"], dv

# Simulate query-param replaceState(null, ...) like usage_views.ts / models_data.ts; impNav metadata must survive.
rs_check = (await call("Runtime.evaluate", {
    "expression": """(() => {
      const before = window.history.state;
      window.history.replaceState(null, '', window.location.pathname + '?window=1h&metric=requests');
      const after = window.history.state;
      return {
        search: window.location.search,
        sameSession: !!before?.impNavSession && before.impNavSession === after?.impNavSession,
        sameSeq: typeof before?.impNavSeq === 'number' && before.impNavSeq === after?.impNavSeq,
      };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert rs_check["search"] == "?window=1h&metric=requests" and rs_check["sameSession"] and rs_check["sameSeq"], rs_check

# Open Omni overlay and hit browser history.back() (Android swipe-back): closes Omni without popping trail!
await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.openOmni()", "awaitPromise": True, "returnByValue": True})
omni_open = (await call("Runtime.evaluate", {
    "expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length",
    "returnByValue": True,
}))["result"]["value"]
assert omni_open == 1, f"Omni did not open: {omni_open}"
await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ omni: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    ov = r["result"]["value"]
    if ov["omni"] == 0 and ov["activeWin"] == "w4" and ov["trail"] == ["w7", "w2", "w4"]:
        break
    await asyncio.sleep(0.1)
assert ov["omni"] == 0 and ov["activeWin"] == "w4" and ov["trail"] == ["w7", "w2", "w4"], f"history.back() with Omni open should dismiss Omni only: {ov}"

# Rapid back-to-back Omni open -> close -> open -> close must serialize cleanly without popping a trail entry underneath.
rapid_omni = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      await window.IMP_SHORTCUTS.openOmni();
      await window.IMP_SHORTCUTS.closeOmni();
      await window.IMP_SHORTCUTS.openOmni();
      await window.IMP_SHORTCUTS.closeOmni();
      await new Promise((r) => setTimeout(r, 150));
      return {
        omni: document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length,
        activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId,
        trail: window.IMP_NAV.trail().map(e => e.windowId),
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert rapid_omni == {"omni": 0, "activeWin": "w4", "trail": ["w7", "w2", "w4"]}, rapid_omni

# Desktop swipe-back (history.back() twice: w4 -> w2 -> w8), no duplicate trail entries, Back disabled at root.
await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    b1 = r["result"]["value"]
    if b1["activeWin"] == "w2" and b1["trail"] == ["w7", "w2"] and not b1["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert b1["activeWin"] == "w2" and b1["trail"] == ["w7", "w2"] and not b1["backDisabled"], f"First history.back() failed: {b1}"

await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    b0 = r["result"]["value"]
    if b0["activeWin"] == "w7" and b0["trail"] == ["w7"] and b0["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert b0["activeWin"] == "w7" and b0["trail"] == ["w7"] and b0["backDisabled"], f"Second history.back() failed: {b0}"

# 2. Custom IMP_NAV.registerBackHandler (automatic history slot at trail.length == 1) & imp:popstate seam verification.
custom_hook = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      window.__popHandlerHits = 0;
      window.__popEventHits = 0;
      const rootSeq = window.history.state?.impNavSeq;
      const unreg1 = window.IMP_NAV.registerBackHandler(() => {
        window.__popHandlerHits += 1;
        return true;
      });
      const backEnabledWithHandler = !document.querySelector('header [data-action="nav-back"]')?.disabled;
      const slotSeq1 = window.history.state?.impNavSeq;
      window.history.back();
      await new Promise((r) => setTimeout(r, 120));
      const afterHandlerSwipe = {
        fnHits: window.__popHandlerHits,
        seqAfterSwipe: window.history.state?.impNavSeq,
        trail: window.IMP_NAV.trail().map((e) => e.windowId),
      };
      unreg1();

      // Verify imp:popstate cancelable interception + programmatic unreg() pops slot cleanly.
      const unreg2 = window.IMP_NAV.registerBackHandler(() => {
        window.__popHandlerHits += 1;
        return true;
      });
      window.addEventListener('imp:popstate', (e) => {
        window.__popEventHits += 1;
        e.preventDefault();
      }, { once: true });
      window.history.back();
      await new Promise((r) => setTimeout(r, 120));
      const afterEventCancel = { evHits: window.__popEventHits, fnHits: window.__popHandlerHits };
      unreg2();

      // Verify programmatic unreg() without swipe-back pops its own history slot back to rootSeq.
      const unreg3 = window.IMP_NAV.registerBackHandler(() => true);
      const slotSeq3 = window.history.state?.impNavSeq;
      unreg3();
      await new Promise((r) => setTimeout(r, 120));
      return {
        rootSeq,
        slotSeq1,
        backEnabledWithHandler,
        afterHandlerSwipe,
        afterEventCancel,
        slotSeq3,
        seqAfterUnreg3: window.history.state?.impNavSeq,
        backDisabledAtEnd: !!document.querySelector('header [data-action="nav-back"]')?.disabled,
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert custom_hook["backEnabledWithHandler"] is True, custom_hook
assert custom_hook["slotSeq1"] != custom_hook["rootSeq"], custom_hook
assert custom_hook["afterHandlerSwipe"] == {"fnHits": 1, "seqAfterSwipe": custom_hook["rootSeq"], "trail": ["w7"]}, custom_hook
assert custom_hook["afterEventCancel"] == {"evHits": 1, "fnHits": 1}, custom_hook
assert custom_hook["slotSeq3"] != custom_hook["rootSeq"] and custom_hook["seqAfterUnreg3"] == custom_hook["rootSeq"] and custom_hook["backDisabledAtEnd"], custom_hook

# 2b. Rapid 2x UI < Back clicks + UI < Back immediately followed by forward nav + Android swipe-back.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w2'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w4'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    rv2 = r["result"]["value"]
    if rv2["activeWin"] == "w4" and rv2["trail"] == ["w7", "w2", "w4"]:
        break
    await asyncio.sleep(0.1)
assert rv2["activeWin"] == "w4" and rv2["trail"] == ["w7", "w2", "w4"], rv2

rapid_back = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      let spuriousPop = 0;
      const onPop = () => { spuriousPop += 1; };
      window.addEventListener('imp:popstate', onPop);
      const btn = document.querySelector('header [data-action="nav-back"]');
      btn.click();
      btn.click();
      for (let i = 0; i < 30; i++) {
        const t = window.IMP_NAV.trail().map(e => e.windowId);
        const w = document.querySelector('header .w-win-tab.active')?.dataset.windowId;
        if (w === 'w7' && t.length === 1) break;
        await new Promise((r) => setTimeout(r, 80));
      }
      await new Promise((r) => setTimeout(r, 120));
      window.removeEventListener('imp:popstate', onPop);
      return {
        spuriousPop,
        activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId,
        trail: window.IMP_NAV.trail().map(e => e.windowId),
        backDisabled: !!document.querySelector('header [data-action="nav-back"]')?.disabled,
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert rapid_back == {"spuriousPop": 0, "activeWin": "w7", "trail": ["w7"], "backDisabled": True}, rapid_back

# 2c. UI Back immediately followed by forward push/nav -> pendingHistoryOps drain -> swipe-back not swallowed.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w2'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w4'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["activeWin"] == "w4" and r["result"]["value"]["trail"] == ["w7", "w2", "w4"]:
        break
    await asyncio.sleep(0.1)

sync_overlap = (await call("Runtime.evaluate", {
    "expression": """(async () => {
      await window.IMP_NAV.back();
      window.IMP_NAV.push({ label: 'Models', windowId: 'w6' });
      await new Promise((r) => setTimeout(r, 150));
      return {
        trailBeforeBack: window.IMP_NAV.trail().map(e => e.windowId),
        seqBeforeBack: window.history.state?.impNavSeq,
      };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert sync_overlap["trailBeforeBack"] == ["w7", "w2", "w6"], sync_overlap

await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    so_back = r["result"]["value"]
    if so_back["activeWin"] == "w2" and so_back["trail"] == ["w7", "w2"]:
        break
    await asyncio.sleep(0.1)
assert so_back["activeWin"] == "w2" and so_back["trail"] == ["w7", "w2"], f"Swipe-back after back+push was swallowed: {so_back}"

# 2d. Real select-window w5 -> click UI < Back -> select-window w5 -> swipe-back returns to w2 -> w8.
await asyncio.sleep(0.1)
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w5'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    bn = r["result"]["value"]
    if bn["activeWin"] == "w5" and bn["trail"] == ["w7", "w2", "w5"]:
        break
    await asyncio.sleep(0.1)
assert bn["activeWin"] == "w5" and bn["trail"] == ["w7", "w2", "w5"], f"Forward nav trail mismatch: {bn}"

await call("Runtime.evaluate", {"expression": "document.querySelector('header [data-action=\"nav-back\"]')?.click()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["activeWin"] == "w2" and r["result"]["value"]["trail"] == ["w7", "w2"]:
        break
    await asyncio.sleep(0.1)
await asyncio.sleep(0.1)
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w5'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    bn2 = r["result"]["value"]
    if bn2["activeWin"] == "w5" and bn2["trail"] == ["w7", "w2", "w5"]:
        break
    await asyncio.sleep(0.1)
assert bn2["activeWin"] == "w5" and bn2["trail"] == ["w7", "w2", "w5"], f"select-window w5 after UI Back failed: {bn2}"

await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    })
    bn_back = r["result"]["value"]
    if bn_back["activeWin"] == "w2" and bn_back["trail"] == ["w7", "w2"]:
        break
    await asyncio.sleep(0.1)
assert bn_back["activeWin"] == "w2" and bn_back["trail"] == ["w7", "w2"], f"Swipe-back after Back-then-forward failed: {bn_back}"

await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('header .w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    bn_root = r["result"]["value"]
    if bn_root["activeWin"] == "w7" and bn_root["trail"] == ["w7"] and bn_root["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert bn_root["activeWin"] == "w7" and bn_root["trail"] == ["w7"] and bn_root["backDisabled"], bn_root

# 3. Mobile 443x447 Slack drilldown: #general -> < Channels -> #design -> Thread -> history.back() x3 back to #general!
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ mob: document.body.classList.contains('is-slack-mobile-nav'), kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    m0 = r["result"]["value"]
    if m0["mob"] and m0["kind"] == "channel-feed" and m0["ch"] == "general" and m0["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert m0["mob"] and m0["kind"] == "channel-feed" and m0["ch"] == "general" and m0["backDisabled"], m0

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]')?.click()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', trailLen: window.IMP_NAV.trail().length, backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    m1 = r["result"]["value"]
    if m1["kind"] == "channels" and m1["trailLen"] == 2 and not m1["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert m1["kind"] == "channels" and m1["trailLen"] == 2 and not m1["backDisabled"], m1

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]')?.click()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', trailLen: window.IMP_NAV.trail().length }))()",
        "returnByValue": True,
    })
    m2 = r["result"]["value"]
    if m2["kind"] == "channel-feed" and m2["ch"] == "design" and m2["trailLen"] == 3:
        break
    await asyncio.sleep(0.1)
assert m2["kind"] == "channel-feed" and m2["ch"] == "design" and m2["trailLen"] == 3, m2

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channel-feed\"] .imp-feed-reply-btn')?.click()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', txt: document.querySelector('[data-widget=\"thread\"]')?.innerText || '', trailLen: window.IMP_NAV.trail().length }))()",
        "returnByValue": True,
    })
    m3 = r["result"]["value"]
    if m3["kind"] == "thread" and "Design thread reply" in m3["txt"] and m3["trailLen"] == 4:
        break
    await asyncio.sleep(0.1)
assert m3["kind"] == "thread" and "Design thread reply" in m3["txt"] and m3["trailLen"] == 4, m3

# Android swipe-back #1: Thread -> #design channel-feed
await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', trailLen: window.IMP_NAV.trail().length, backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    s2 = r["result"]["value"]
    if s2["kind"] == "channel-feed" and s2["ch"] == "design" and s2["trailLen"] == 3 and not s2["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert s2["kind"] == "channel-feed" and s2["ch"] == "design" and s2["trailLen"] == 3 and not s2["backDisabled"], f"Swipe-back #1 (Thread -> #design) failed: {s2}"

# Android swipe-back #2: #design channel-feed -> Channels
await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', trailLen: window.IMP_NAV.trail().length, backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    s1 = r["result"]["value"]
    if s1["kind"] == "channels" and s1["trailLen"] == 2 and not s1["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert s1["kind"] == "channels" and s1["trailLen"] == 2 and not s1["backDisabled"], f"Swipe-back #2 (#design -> Channels) failed: {s1}"

# Android swipe-back #3: Channels -> #general channel-feed (root)
await call("Runtime.evaluate", {"expression": "window.history.back()", "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ kind: document.querySelector('#stage .pane')?.dataset.paneKind || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', trailLen: window.IMP_NAV.trail().length, backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled }))()",
        "returnByValue": True,
    })
    s0 = r["result"]["value"]
    if s0["kind"] == "channel-feed" and s0["ch"] == "general" and s0["trailLen"] == 1 and s0["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert s0["kind"] == "channel-feed" and s0["ch"] == "general" and s0["trailLen"] == 1 and s0["backDisabled"], f"Swipe-back #3 (Channels -> #general) failed: {s0}"

# 4. Reload cleanly resets nav session without stale history state.
prev_sess = rs_check
await call("Page.reload", {"ignoreCache": True})
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ ready: !!(window.IMP_NAV && document.querySelector('header [data-action=\"nav-back\"]')), trailLen: window.IMP_NAV?.trail().length || 0, backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled, sess: window.history.state?.impNavSession || null }))()",
        "returnByValue": True,
    })
    rv = r["result"]["value"]
    if rv["ready"] and rv["trailLen"] == 1 and rv["backDisabled"] and rv["sess"]:
        break
    await asyncio.sleep(0.1)
assert rv["ready"] and rv["trailLen"] == 1 and rv["backDisabled"] and rv["sess"], f"Reload reset failed: {rv}"
"#;
    run_seeded_cdp(body_py).await;
}
