//! Chrome CDP tests for composable header widgets, directional pane collapse, standalone tmux-cmd, and Settings layout.

use crate::impromptu_ui_common::{http_send, run_chrome_cdp, seed_tmux_ui_fixture, tmux_cmd};
use serde_json::{json, Value};

#[tokio::test]
async fn impromptu_tmux_ui_cdp_collapse_and_settings() {
    let fx = seed_tmux_ui_fixture().await;
    let body_py = r#"
# Composable widgets (tmux-cmd, refresh, settings-btn, header-actions, window-bar rollup) + Settings layout.
await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.15)
comp = await call("Runtime.evaluate", {
    "expression": """(() => {
        const hdr = document.getElementById('hdrRight');
        const ha = hdr?.querySelector('[data-widget="header-actions"]');
        const cmd = document.getElementById('cmdForm');
        const thm = document.getElementById('themeToggleBtn');
        const ref = document.getElementById('hardRefreshBtn');
        const set = document.getElementById('settingsBtn');
        const tr = thm?.getBoundingClientRect();
        const rr = ref?.getBoundingClientRect();
        const sr = set?.getBoundingClientRect();
        const wbKinds = Array.from(document.querySelectorAll('header [data-widget-kind="window-bar"] .w-rollup-slot')).map(e => e.dataset.widgetKind);
        const floatingWb = document.querySelectorAll('#floatingLayer [data-widget-kind="window-bar"]').length;
        const crumbs = document.querySelectorAll('.w-crumb, .w-breadcrumbs').length;
        return {
            hasHeaderActions: Boolean(ha),
            cmdCount: document.querySelectorAll('header #cmdForm').length,
            thmCount: document.querySelectorAll('#themeToggleBtn').length,
            refCount: document.querySelectorAll('#hardRefreshBtn').length,
            setCount: document.querySelectorAll('#settingsBtn').length,
            thmWidget: Boolean(thm?.closest('[data-widget-kind="theme-toggle"]')),
            refWidget: Boolean(ref?.closest('[data-widget-kind="refresh"]')),
            setWidget: Boolean(set?.closest('[data-widget-kind="settings-btn"]')),
            thmNextToRef: Boolean(tr && rr && rr.left >= tr.right - 1 && tr.width >= 24 && tr.height >= 24),
            setRightOfRef: Boolean(rr && sr && sr.left >= rr.right - 1 && sr.width > 0 && sr.height > 0),
            wbKinds,
            floatingWb,
            crumbs,
        };
    })()""",
    "returnByValue": True,
})
cv = comp["result"]["value"]
assert cv["hasHeaderActions"] and cv["thmWidget"] and cv["refWidget"] and cv["setWidget"], f"header widgets not composed via W[...]: {cv}"
assert cv["cmdCount"] == 0 and cv["floatingWb"] == 0 and cv["crumbs"] == 0, f"header tmux-cmd/floating window-bar/breadcrumbs still present: {cv}"
assert cv["thmCount"] == 1 and cv["refCount"] == 1 and cv["setCount"] == 1, f"duplicate header IDs: {cv}"
assert cv["thmNextToRef"] and cv["setRightOfRef"], f"theme-toggle/refresh/settings-btn order broken: {cv}"
assert set(["nav-trail", "window-tabs", "layout-picker", "store-picker"]).issubset(set(cv["wbKinds"])), f"window-bar rollup missing sub-widgets: {cv}"

# Regression (task-3978): Top-right theme toggle flips Light <-> Dark, syncs aria-pressed + SVG, and persists across reload.
await call("Runtime.evaluate", {"expression": "document.getElementById('themeToggleBtn')?.click()"})
await asyncio.sleep(0.1)
thm_dark = (await call("Runtime.evaluate", {
    "expression": "(() => ({ attr: document.documentElement.getAttribute('data-theme'), stored: localStorage.getItem('imp_theme'), pressed: document.getElementById('themeToggleBtn')?.getAttribute('aria-pressed'), resolved: document.getElementById('themeToggleBtn')?.dataset.resolvedTheme, hasSvg: Boolean(document.getElementById('themeToggleBtn')?.querySelector('svg')) }))()",
    "returnByValue": True,
}))["result"]["value"]
assert thm_dark["attr"] == "dark" and thm_dark["stored"] == "dark" and thm_dark["pressed"] == "true" and thm_dark["resolved"] == "dark" and thm_dark["hasSvg"], f"theme-toggle did not switch to dark: {thm_dark}"
await call("Page.reload", {"ignoreCache": False})
for _ in range(40):
    await asyncio.sleep(0.1)
    reloaded_ok = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.getElementById('themeToggleBtn') && document.getElementById('settingsBtn'))",
        "returnByValue": True,
    }))["result"]["value"]
    if reloaded_ok:
        break
thm_persisted = (await call("Runtime.evaluate", {
    "expression": "(() => ({ attr: document.documentElement.getAttribute('data-theme'), stored: localStorage.getItem('imp_theme'), pressed: document.getElementById('themeToggleBtn')?.getAttribute('aria-pressed') }))()",
    "returnByValue": True,
}))["result"]["value"]
assert thm_persisted["attr"] == "dark" and thm_persisted["stored"] == "dark" and thm_persisted["pressed"] == "true", f"dark theme did not persist across reload: {thm_persisted}"
await call("Runtime.evaluate", {"expression": "document.getElementById('themeToggleBtn')?.click()"})
await asyncio.sleep(0.1)
thm_light = (await call("Runtime.evaluate", {
    "expression": "(() => ({ attr: document.documentElement.getAttribute('data-theme'), stored: localStorage.getItem('imp_theme'), pressed: document.getElementById('themeToggleBtn')?.getAttribute('aria-pressed') }))()",
    "returnByValue": True,
}))["result"]["value"]
assert thm_light["attr"] == "light" and thm_light["stored"] == "light" and thm_light["pressed"] == "false", f"theme-toggle did not restore light: {thm_light}"
await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('system')"})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.15)

# Regression (task-3346): Directional collapsible panes on Desktop (vertical in column, left/right horizontal for edge columns, omitted on middle/lone panes, persists across SSE rerender).
w3_before = await call("Runtime.evaluate", {
    "expression": """(() => {
        const r = (id) => { const el = document.querySelector(`#stage .pane[data-pane-id="${id}"]`); const b = el?.getBoundingClientRect(); return el ? { mode: el.dataset.collapseMode, btn: !!el.querySelector('[data-action="pane-collapse"]'), w: b?.width || 0, h: b?.height || 0, left: b?.left || 0 } : null; };
        return { p4: r('p4'), p5: r('p5'), p7: r('p7'), p6: r('p6'), p8: r('p8') };
    })()""",
    "returnByValue": True,
})
w3b = w3_before["result"]["value"]
assert w3b["p4"]["mode"] == "left" and w3b["p4"]["btn"], f"w3 p4 should be leftmost collapse mode: {w3b}"
assert w3b["p7"]["mode"] == "vertical" and w3b["p6"]["mode"] == "vertical" and w3b["p8"]["mode"] == "vertical", f"w3 vertical column panes misclassified: {w3b}"

# (a) Vertical column collapse: collapse p6 in col 2 -> header strip only, sibling p8 expands vertically, then restore.
await asyncio.sleep(0.35)
await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p6\"] [data-action=\"pane-collapse\"]')?.click()", "returnByValue": True})
va = None
for _ in range(20):
    await asyncio.sleep(0.05)
    v_after = await call("Runtime.evaluate", {
        "expression": """(() => {
            const p6 = document.querySelector('#stage .pane[data-pane-id="p6"]');
            const p8 = document.querySelector('#stage .pane[data-pane-id="p8"]');
            const r6 = p6?.getBoundingClientRect();
            const r8 = p8?.getBoundingClientRect();
            return {
                c6: p6?.classList.contains('is-collapsed') && p6?.classList.contains('is-collapsed-vertical'),
                inert6: Boolean(p6?.querySelector('.pane-body')?.inert),
                bodyH6: p6?.querySelector('.pane-body')?.getBoundingClientRect().height || 0,
                h6: r6?.height || 0,
                h8: r8?.height || 0,
            };
        })()""",
        "returnByValue": True,
    })
    va = v_after["result"]["value"]
    if va["c6"] and va["inert6"] and va["bodyH6"] == 0 and va["h6"] <= 48 and va["h8"] > w3b["p8"]["h"] + 40:
        break
assert va["c6"] and va["inert6"] and va["bodyH6"] == 0 and va["h6"] <= 48 and va["h8"] > w3b["p8"]["h"] + 40, f"Vertical collapse did not collapse p6 and expand p8: {va} (before={w3b})"
await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p6\"] [data-action=\"pane-collapse\"]')?.click()", "returnByValue": True})
v_restored_val = None
for _ in range(20):
    await asyncio.sleep(0.05)
    v_restored = await call("Runtime.evaluate", {"expression": "(() => { const p6 = document.querySelector('#stage .pane[data-pane-id=\"p6\"]'); return { collapsed: p6?.classList.contains('is-collapsed'), inert: Boolean(p6?.querySelector('.pane-body')?.inert) }; })()", "returnByValue": True})
    v_restored_val = v_restored["result"]["value"]
    if not v_restored_val["collapsed"] and not v_restored_val["inert"]:
        break
assert not v_restored_val["collapsed"] and not v_restored_val["inert"], "Vertical expand failed to restore p6"

# (b) Leftmost column horizontal-left collapse, SSE rerender persistence, and one-tap rail expand.
await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p4\"] [data-action=\"pane-collapse\"]')?.click()", "returnByValue": True})
await asyncio.sleep(0.05)
await call("Runtime.evaluate", {"expression": "window.TMUX_RERENDER()", "returnByValue": True})
la = None
for _ in range(20):
    await asyncio.sleep(0.05)
    l_after = await call("Runtime.evaluate", {
        "expression": """(() => {
            const p4 = document.querySelector('#stage .pane[data-pane-id="p4"]');
            const p5 = document.querySelector('#stage .pane[data-pane-id="p5"]');
            const r4 = p4?.getBoundingClientRect();
            const r5 = p5?.getBoundingClientRect();
            const btn = p4?.querySelector('[data-action="pane-collapse"]');
            const ttl = p4?.querySelector('.pane-hdr .pane-title')?.getBoundingClientRect();
            return {
                c4: p4?.classList.contains('is-collapsed') && p4?.classList.contains('is-collapsed-left'),
                inert4: Boolean(p4?.querySelector('.pane-body')?.inert),
                bodyH4: p4?.querySelector('.pane-body')?.getBoundingClientRect().height || 0,
                w4: r4?.width || 0,
                left4: r4?.left || 0,
                btnExpanded: btn?.getAttribute('aria-expanded') || '',
                hasSvg: Boolean(btn?.querySelector('svg')),
                ttlH: ttl?.height || 0,
                ttlW: ttl?.width || 0,
                left5: r5?.left || 0,
                w5: r5?.width || 0,
            };
        })()""",
        "returnByValue": True,
    })
    la = l_after["result"]["value"]
    if la["c4"] and la["inert4"] and la["bodyH4"] == 0 and 34 <= la["w4"] <= 42 and la["left4"] <= 32 and la["btnExpanded"] == "false" and la["hasSvg"] and la["ttlH"] > la["ttlW"] and la["left5"] < w3b["p5"]["left"] - 80 and la["w5"] > w3b["p5"]["w"] + 40:
        break
assert la["c4"] and la["inert4"] and la["bodyH4"] == 0 and 34 <= la["w4"] <= 42 and la["left4"] <= 32 and la["btnExpanded"] == "false" and la["hasSvg"] and la["ttlH"] > la["ttlW"], f"Leftmost collapse/SSE persistence failed: {la}"
assert la["left5"] < w3b["p5"]["left"] - 80 and la["w5"] > w3b["p5"]["w"] + 40, f"Middle/right columns did not expand leftward: {la} (before={w3b})"

# One-tap expand on collapsed left rail (.pane-title inside rail).
await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p4\"] .pane-hdr .pane-title')?.click()", "returnByValue": True})
lr = None
for _ in range(20):
    await asyncio.sleep(0.05)
    l_restored = await call("Runtime.evaluate", {"expression": "(() => { const p4 = document.querySelector('#stage .pane[data-pane-id=\"p4\"]'); return { collapsed: p4?.classList.contains('is-collapsed'), inert: Boolean(p4?.querySelector('.pane-body')?.inert), w: p4?.getBoundingClientRect().width || 0, bodyH: p4?.querySelector('.pane-body')?.getBoundingClientRect().height || 0 }; })()", "returnByValue": True})
    lr = l_restored["result"]["value"]
    if not lr["collapsed"] and not lr["inert"] and lr["w"] > 200 and lr["bodyH"] > 100:
        break
assert not lr["collapsed"] and not lr["inert"] and lr["w"] > 200 and lr["bodyH"] > 100, f"Left rail one-tap expand failed: {lr}"

# (c) & (d) Switch to w4 (Project Work: leftmost p9, middle p10/edges, rightmost p11) -> verify middle column has NO collapse button, rightmost collapses right + expands, and lone zoomed pane has NO collapse button.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w4'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.1)
w4_before = await call("Runtime.evaluate", {
    "expression": """(() => {
        const r = (id) => { const el = document.querySelector(`#stage .pane[data-pane-id="${id}"]`); const b = el?.getBoundingClientRect(); return el ? { mode: el.dataset.collapseMode, btn: !!el.querySelector('[data-action="pane-collapse"]'), w: b?.width || 0, right: b?.right || 0 } : null; };
        return { p9: r('p9'), p10: r('p10'), p11: r('p11') };
    })()""",
    "returnByValue": True,
})
w4b = w4_before["result"]["value"]
assert w4b["p9"]["mode"] == "left" and w4b["p9"]["btn"], f"w4 p9 should be left mode: {w4b}"
assert w4b["p10"]["mode"] == "none" and not w4b["p10"]["btn"], f"w4 middle p10 must omit collapse button: {w4b}"
assert w4b["p11"]["mode"] == "right" and w4b["p11"]["btn"], f"w4 p11 should be right mode: {w4b}"

await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p11\"] [data-action=\"pane-collapse\"]')?.click()", "returnByValue": True})
await asyncio.sleep(0.05)
await call("Runtime.evaluate", {"expression": "window.TMUX_RERENDER()", "returnByValue": True})
ra = None
for _ in range(20):
    await asyncio.sleep(0.05)
    r_after = await call("Runtime.evaluate", {
        "expression": """(() => {
            const p10 = document.querySelector('#stage .pane[data-pane-id="p10"]');
            const p11 = document.querySelector('#stage .pane[data-pane-id="p11"]');
            const r10 = p10?.getBoundingClientRect();
            const r11 = p11?.getBoundingClientRect();
            const btn = p11?.querySelector('[data-action="pane-collapse"]');
            return {
                c11: p11?.classList.contains('is-collapsed') && p11?.classList.contains('is-collapsed-right'),
                inert11: Boolean(p11?.querySelector('.pane-body')?.inert),
                bodyH11: p11?.querySelector('.pane-body')?.getBoundingClientRect().height || 0,
                w11: r11?.width || 0,
                right11: r11?.right || 0,
                btnExpanded: btn?.getAttribute('aria-expanded') || '',
                hasSvg: Boolean(btn?.querySelector('svg')),
                w10: r10?.width || 0,
                right10: r10?.right || 0,
            };
        })()""",
        "returnByValue": True,
    })
    ra = r_after["result"]["value"]
    if ra["c11"] and ra["inert11"] and ra["bodyH11"] == 0 and 34 <= ra["w11"] <= 42 and abs(ra["right11"] - w4b["p11"]["right"]) <= 4 and ra["btnExpanded"] == "false" and ra["hasSvg"] and ra["w10"] > w4b["p10"]["w"] + 80 and ra["right10"] > w4b["p10"]["right"] + 80:
        break
assert ra["c11"] and ra["inert11"] and ra["bodyH11"] == 0 and 34 <= ra["w11"] <= 42 and abs(ra["right11"] - w4b["p11"]["right"]) <= 4 and ra["btnExpanded"] == "false" and ra["hasSvg"], f"Rightmost collapse/SSE persistence failed: {ra} (before={w4b})"
assert ra["w10"] > w4b["p10"]["w"] + 80 and ra["right10"] > w4b["p10"]["right"] + 80, f"Middle pane p10 did not expand rightward: {ra} (before={w4b})"

await call("Runtime.evaluate", {"expression": "document.querySelector('#stage .pane[data-pane-id=\"p11\"] [data-action=\"pane-collapse\"]')?.click()", "returnByValue": True})
rr = None
for _ in range(20):
    await asyncio.sleep(0.05)
    r_restored = await call("Runtime.evaluate", {"expression": "(() => { const p11 = document.querySelector('#stage .pane[data-pane-id=\"p11\"]'); return { collapsed: p11?.classList.contains('is-collapsed'), inert: Boolean(p11?.querySelector('.pane-body')?.inert), w: p11?.getBoundingClientRect().width || 0 }; })()", "returnByValue": True})
    rr = r_restored["result"]["value"]
    if not rr["collapsed"] and not rr["inert"] and rr["w"] > 200:
        break
assert not rr["collapsed"] and not rr["inert"] and rr["w"] > 200, f"Right rail expand failed: {rr}"

# Zoomed lone pane omits collapse controls; temporary 2-col -> role-change adapt test in scratch window.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'resize-pane', target: 'p10', zoom: true})", "awaitPromise": True, "returnByValue": True})
zoomed_col = await call("Runtime.evaluate", {"expression": "(() => ({ cnt: document.querySelectorAll('#stage [data-action=\"pane-collapse\"]').length, mode: document.querySelector('#stage .pane')?.dataset.collapseMode || null }))()", "returnByValue": True})
assert zoomed_col["result"]["value"]["cnt"] == 0 and zoomed_col["result"]["value"]["mode"] == "none", f"Zoomed lone pane exposed collapse button: {zoomed_col}"
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'resize-pane', target: 'p10', zoom: true})", "awaitPromise": True, "returnByValue": True})

# Role-change test in scratch window: collapse leftmost pane left, then split it vertically -> adapts to 'vertical' (no horizontal rail).
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'new-window', name: 'CollapseScratch'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'split-window', dir: 'horizontal', ratio: 0.4})", "awaitPromise": True, "returnByValue": True})
scratch_id = await call("Runtime.evaluate", {
    "expression": "(() => { const p = document.querySelector('#stage .pane[data-collapse-mode=\"left\"]'); p?.querySelector('[data-action=\"pane-collapse\"]')?.click(); return p?.dataset.paneId || null; })()",
    "returnByValue": True,
})
sl_id = scratch_id["result"]["value"]
sl = None
for _ in range(20):
    await asyncio.sleep(0.05)
    scratch_left = await call("Runtime.evaluate", {
        "expression": f"(() => {{ const p = document.querySelector('#stage .pane[data-pane-id=\"{sl_id}\"]'); return p ? {{ id: p.dataset.paneId, cLeft: p.classList.contains('is-collapsed-left'), w: p.getBoundingClientRect().width }} : null; }})()",
        "returnByValue": True,
    })
    sl = scratch_left["result"]["value"]
    if sl and sl["cLeft"] and 34 <= sl["w"] <= 42:
        break
assert sl and sl["cLeft"] and 34 <= sl["w"] <= 42, f"Scratch leftmost collapse failed: {sl}"
await call("Runtime.evaluate", {"expression": f"window.TMUX_RUN_CMD({{cmd: 'split-window', target: '{sl['id']}', dir: 'vertical', ratio: 0.5}})", "awaitPromise": True, "returnByValue": True})
ad = None
for _ in range(20):
    await asyncio.sleep(0.05)
    adapted = await call("Runtime.evaluate", {
        "expression": f"(() => {{ const p = document.querySelector('#stage .pane[data-pane-id=\"{sl['id']}\"]'); return {{ mode: p?.dataset.collapseMode, cVert: p?.classList.contains('is-collapsed-vertical'), cLeft: p?.classList.contains('is-collapsed-left'), w: p?.getBoundingClientRect().width || 0, bodyH: p?.querySelector('.pane-body')?.getBoundingClientRect().height || 0 }}; }})()",
        "returnByValue": True,
    })
    ad = adapted["result"]["value"]
    if ad["mode"] == "vertical" and ad["cVert"] and not ad["cLeft"] and ad["w"] > 150 and ad["bodyH"] == 0:
        break
assert ad["mode"] == "vertical" and ad["cVert"] and not ad["cLeft"] and ad["w"] > 150 and ad["bodyH"] == 0, f"Leftmost pane split vertically did not adapt to vertical collapse: {ad}"
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'kill-window'})", "awaitPromise": True, "returnByValue": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w3'})", "awaitPromise": True, "returnByValue": True})
await asyncio.sleep(0.1)

# Standalone mount of tmux-cmd inside a pane works while header has zero #cmdForm.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'split-window', dir: 'horizontal', ratio: 0.5, pane_kind: 'tmux-cmd', pane_title: 'Standalone Cmd'})", "awaitPromise": True, "returnByValue": True})
standalone = await call("Runtime.evaluate", {
    "expression": "(() => ({ stageCmds: document.querySelectorAll('#stage [data-pane-kind=\"tmux-cmd\"] .w-tmux-cmd').length, headerCmds: document.querySelectorAll('header #cmdForm').length }))()",
    "returnByValue": True,
})
sv = standalone["result"]["value"]
assert sv["stageCmds"] == 1 and sv["headerCmds"] == 0, f"standalone tmux-cmd mount failed: {sv}"

# Capture pre-Settings window bar tabs & active window, then click Settings gear.
pre_win_snap = await call("Runtime.evaluate", {
    "expression": "(() => ({ tabs: Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab[data-window-id]')).map(t => ({ id: t.dataset.windowId, active: t.classList.contains('active') })), panes: document.querySelectorAll('#stage .pane').length }))()",
    "returnByValue": True,
})
pre_tabs = pre_win_snap["result"]["value"]["tabs"]
pre_active_id = next((t["id"] for t in pre_tabs if t["active"]), None)
assert len(pre_tabs) >= 2 and pre_active_id, f"Expected >=2 workspace tabs before Settings: {pre_tabs}"

await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
settings_loaded = False
for _ in range(30):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ panes: document.querySelectorAll('#stage .pane').length, settingsPanes: document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length, omniCount: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, sections: Array.from(document.querySelectorAll('[data-config-section]')).map(e => e.dataset.configSection), fields: Array.from(document.querySelectorAll('[data-config-field]')).map(e => e.dataset.configField), tabs: Array.from(document.querySelectorAll('header [data-widget-kind=\"window-bar\"] .w-win-tab[data-window-id]')).map(t => t.dataset.windowId), apiKeyVal: document.querySelector('[data-config-field=\"swarm.api_key\"]')?.value || '', staleVal: document.querySelector('[data-config-field=\"ui.stale_after_secs\"]')?.value || '', activeBtn: document.getElementById('settingsBtn')?.classList.contains('active') }))()",
        "returnByValue": True,
    })
    stv = r["result"]["value"]
    if stv["panes"] == 1 and stv["settingsPanes"] == 1 and "swarm" in stv["sections"] and stv["apiKeyVal"] == "[REDACTED]":
        settings_loaded = True
        break
    await asyncio.sleep(0.15)
assert settings_loaded, f"Settings layout did not load combined config: {stv}"
assert stv["omniCount"] == 0, f"Opening Settings unexpectedly mounted W['omni']: {stv}"
assert stv["activeBtn"] and stv["staleVal"] == "42", f"Unexpected settings state: {stv}"
for exp_tab in pre_tabs:
    assert exp_tab["id"] in stv["tabs"], f"Opening Settings wiped prior window {exp_tab}: {stv['tabs']}"
for exp_sec in ("store", "stores", "ui", "ui.shortcuts", "ui.feedback", "upgrade", "plugins", "skills", "models", "swarm", "roles"):
    assert exp_sec in stv["sections"], f"Settings view omitted section {exp_sec}: {stv['sections']}"
for exp_field in ("ui.auth_token", "ui.frontend_dir", "ui.developer_mode", "ui.feedback.script", "ui.shortcuts.toggle_omni", "ui.shortcuts.open_settings", "ui.shortcuts.dismiss"):
    assert exp_field in stv["fields"], f"Settings view omitted field {exp_field}: {stv['fields']}"

# Wave 6 Settings & Graph checks: Dev Mode scoped to General only, no break-all prose, full-width path, compact [] inputs, single Graph empty state + Add plugin CTA, deduped Plugins CTAs.
w6_settings = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const devRow = document.querySelector('[data-settings-devmode-row]');
        const devDesc = devRow?.querySelector('.w-settings-desc');
        const storePathField = document.querySelector('[data-config-field="store.path"]')?.closest('.imp-field');
        const emptyArrFields = Array.from(document.querySelectorAll('[data-config-field]'))
            .filter((el) => (el.value || '').trim() === '[]');
        return {
            devVisibleOnGeneral: Boolean(devRow && !devRow.hidden),
            devDescWordBreak: devDesc ? getComputedStyle(devDesc).wordBreak : null,
            storePathFull: Boolean(storePathField && storePathField.classList.contains('is-full')),
            emptyArrCount: emptyArrFields.length,
            emptyArrAllInputs: emptyArrFields.every((el) => el.tagName === 'INPUT'),
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert w6_settings["devVisibleOnGeneral"], w6_settings
assert w6_settings["devDescWordBreak"] != "break-all", w6_settings
assert w6_settings["storePathFull"] and w6_settings["emptyArrCount"] >= 1 and w6_settings["emptyArrAllInputs"], w6_settings

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"raw\"]')?.click()", "returnByValue": True})
await asyncio.sleep(0.1)
dev_on_raw = (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-settings-devmode-row]')?.hidden)", "returnByValue": True}))["result"]["value"]
assert dev_on_raw is True, "Developer Mode banner should be hidden on Raw Config tab"

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"graph\"]')?.click()", "returnByValue": True})
await asyncio.sleep(0.15)
w6_graph = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const panel = document.querySelector('[data-settings-panel="graph"]');
        const mount = panel?.querySelector('[data-plugin-graph-mount]');
        if (!mount || !window.IMP_PLUGIN_GRAPH) return { missingMount: true };
        window.IMP_PLUGIN_GRAPH.render(mount, {
            plugins: [],
            graph: null,
            selectedNodeId: null,
            filterKind: 'all',
            searchQuery: '',
            pendingPlugins: new Set(),
            onSelectNode: () => {},
            onFilterKind: () => {},
            onSearchQuery: () => {},
            onTogglePlugin: async () => {},
            onRestartPlugin: async () => {},
            onRemovePlugin: async () => {},
        });
        const empty = mount.querySelector('[data-plugin-graph-empty]');
        const kpis = mount.querySelector('[data-plugin-graph-kpis]');
        const filter = mount.querySelector('[data-plugin-graph-filter]');
        const legend = mount.querySelector('[data-plugin-graph-legend]');
        const inspector = mount.querySelector('[data-plugin-inspector]');
        const cta = mount.querySelector('[data-action="graph-add-plugin"]');
        cta?.click();
        const pluginsTabActive = document.querySelector('[data-settings-mode="plugins"]')?.classList.contains('active')
            || document.querySelector('[data-settings-panel="plugins"]')?.hidden === false;
        const dupCta = document.querySelector('[data-action="plugins-empty-cta"]');
        const dupReload = document.querySelector('[data-action="skill-paths-reload"]');
        return {
            hadEmpty: Boolean(empty),
            hadKpisWhenZero: Boolean(kpis),
            hadFilterWhenZero: Boolean(filter),
            hadLegendWhenZero: Boolean(legend),
            hadInspectorWhenZero: Boolean(inspector),
            hadCta: Boolean(cta),
            pluginsTabActive,
            hasDupCta: Boolean(dupCta),
            hasDupReload: Boolean(dupReload),
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert w6_graph["hadEmpty"] and w6_graph["hadCta"], w6_graph
assert not w6_graph["hadKpisWhenZero"] and not w6_graph["hadFilterWhenZero"] and not w6_graph["hadLegendWhenZero"] and not w6_graph["hadInspectorWhenZero"], w6_graph
assert w6_graph["pluginsTabActive"] and not w6_graph["hasDupCta"] and not w6_graph["hasDupReload"], w6_graph
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"structured\"]')?.click()", "returnByValue": True})
await asyncio.sleep(0.1)

# Clean Settings hides Discard (<imp-button> [hidden] must win over .imp-button-host inline-flex) and wraps source chips on 390x844 mobile.
clean_discard = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.querySelector('[data-action="settings-discard"]');
        const host = btn?.closest('.imp-button-host') || btn;
        const dirtyPill = document.querySelector('[data-settings-dirty]');
        return {
            discardDisplay: host ? getComputedStyle(host).display : null,
            dirtyDisplay: dirtyPill ? getComputedStyle(dirtyPill).display : null,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert clean_discard["discardDisplay"] == "none", f"Clean Settings should hide Discard button, got: {clean_discard}"
assert clean_discard["dirtyDisplay"] == "none", f"Clean Settings should hide Unsaved changes badge, got: {clean_discard}"

await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.1)
mobile_chips = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const pane = document.querySelector('.w-settings-pane');
        const sources = pane?.querySelector('.w-settings-sources');
        let probe = null;
        if (sources) {
            probe = document.createElement('span');
            probe.className = 'w-settings-chip';
            probe.textContent = 'plugins: plugin_root:workspaces/impromptu-demo/very/long/nested/directory/without/spaces/plugins';
            sources.appendChild(probe);
        }
        const pr = pane?.getBoundingClientRect();
        const chips = Array.from(document.querySelectorAll('.w-settings-chip')).map((c) => {
            const r = c.getBoundingClientRect();
            return { text: c.textContent, left: r.left, right: r.right, paneRight: pr?.right || 0, wrap: getComputedStyle(c).overflowWrap };
        });
        probe?.remove();
        return { paneRight: pr?.right || 0, overflow: chips.filter(c => c.right > c.paneRight + 1), chipsCount: chips.length };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mobile_chips["chipsCount"] >= 1 and len(mobile_chips["overflow"]) == 0, f"Settings source chip overflowed 390px mobile pane: {mobile_chips}"
await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.1)

# Edit value in Structured mode -> verify Discard becomes inline-flex, then save -> Discard returns to none.
await call("Runtime.evaluate", {
    "expression": "(() => { const inp = document.querySelector('[data-config-field=\"ui.stale_after_secs\"]'); inp.value = '99'; inp.dispatchEvent(new Event('input', { bubbles: true })); })()",
    "returnByValue": True,
})
dirty_discard = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.querySelector('[data-action="settings-discard"]');
        const host = btn?.closest('.imp-button-host') || btn;
        return host ? { display: getComputedStyle(host).display, hidden: Boolean(host.hidden), w: host.getBoundingClientRect().width } : null;
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert dirty_discard and dirty_discard["display"] in ("inline-flex", "flex") and not dirty_discard["hidden"] and dirty_discard["w"] > 0, f"Dirty Settings should show Discard, got: {dirty_discard}"

await call("Runtime.evaluate", {
    "expression": "document.querySelector('[data-action=\"settings-save\"]')?.click()",
    "returnByValue": True,
})
saved_ok = False
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => { const btn = document.querySelector('[data-action=\"settings-discard\"]'); const host = btn?.closest('.imp-button-host') || btn; return { bannerKind: document.querySelector('[data-settings-banner]')?.dataset.settingsBanner || '', dirtyHidden: Boolean(document.querySelector('[data-settings-dirty]')?.hidden), discardDisplay: host ? getComputedStyle(host).display : null }; })()",
        "returnByValue": True,
    })
    if r["result"]["value"]["bannerKind"] == "ok" and r["result"]["value"]["dirtyHidden"] and r["result"]["value"]["discardDisplay"] == "none":
        saved_ok = True
        break
    await asyncio.sleep(0.15)
assert saved_ok, f"Settings save did not complete cleanly: {r}"

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"raw\"]')?.click()", "returnByValue": True})
toml_txt = await call("Runtime.evaluate", {
    "expression": "document.querySelector('[data-settings-raw=\"toml\"]')?.value || ''",
    "returnByValue": True,
})
assert "stale_after_secs = 99" in toml_txt["result"]["value"] and "[REDACTED]" in toml_txt["result"]["value"], f"Raw TOML missing expected content: {toml_txt}"

# Invalid Raw TOML blocks mode switch with inline error banner and preserves raw text.
await call("Runtime.evaluate", {
    "expression": "(() => { const ta = document.querySelector('[data-settings-raw=\"toml\"]'); ta.value = '[ui\\nbad = '; ta.dispatchEvent(new Event('input', { bubbles: true })); document.querySelector('[data-settings-mode=\"structured\"]')?.click(); })()",
    "returnByValue": True,
})
bad_switch = False
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ bannerKind: document.querySelector('[data-settings-banner]')?.dataset.settingsBanner || '', rawStillPresent: Boolean(document.querySelector('[data-settings-raw=\"toml\"]')) }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["bannerKind"] == "err" and r["result"]["value"]["rawStillPresent"]:
        bad_switch = True
        break
    await asyncio.sleep(0.1)
assert bad_switch, f"Invalid Raw TOML did not block mode switch cleanly: {r}"

# Valid Raw TOML edit carries over into Structured mode when switching tabs.
await call("Runtime.evaluate", {
    "expression": "(() => { const ta = document.querySelector('[data-settings-raw=\"toml\"]'); ta.value = '[ui]\\nstale_after_secs = 144\\n\\n[swarm]\\napi_key = \"[REDACTED]\"\\nmax_workers = 7\\n'; ta.dispatchEvent(new Event('input', { bubbles: true })); document.querySelector('[data-settings-mode=\"structured\"]')?.click(); })()",
    "returnByValue": True,
})
toml_to_struct = False
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ staleVal: document.querySelector('[data-config-field=\"ui.stale_after_secs\"]')?.value || '', workersVal: document.querySelector('[data-config-field=\"swarm.max_workers\"]')?.value || '' }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["staleVal"] == "144" and r["result"]["value"]["workersVal"] == "7":
        toml_to_struct = True
        break
    await asyncio.sleep(0.1)
assert toml_to_struct, f"Raw TOML edits did not sync into Structured mode: {r}"

await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
confirm_clicked = False
for _ in range(25):
    cr = await call("Runtime.evaluate", {
        "expression": "(() => { const m = document.getElementById('settingsConfirmModal'); const b = m?.querySelector('[data-action=\"settings-confirm-ok\"]'); if (m?.classList.contains('is-open') && b) { b.click(); return true; } return false; })()",
        "returnByValue": True,
    })
    if cr["result"]["value"]:
        confirm_clicked = True
        break
    await asyncio.sleep(0.1)
assert confirm_clicked, "Expected #settingsConfirmModal when leaving dirty Settings via #settingsBtn"
returned = False
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ settingsPanes: document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length, panes: document.querySelectorAll('#stage .pane').length, noSettingsWin: (window.IMP_TMUX_STATE?.().state?.sessions?.[0]?.windows || []).every(w => w.name !== 'Settings') }))()",
        "returnByValue": True,
    })
    if r["result"]["value"]["settingsPanes"] == 0 and r["result"]["value"]["panes"] >= 2 and r["result"]["value"]["noSettingsWin"]:
        returned = True
        break
    await asyncio.sleep(0.15)
assert returned, f"Clicking settingsBtn + confirm did not return from Settings layout: {r}"
"#;
    if run_chrome_cdp(fx.addr, body_py).await {
        let persisted_cfg = std::fs::read_to_string(&fx.test_cfg_path).unwrap();
        assert!(
            persisted_cfg.contains("stale_after_secs = 99")
                && persisted_cfg.contains("test-secret-keep"),
            "persisted config.toml missing updated field or clobbered secret: {persisted_cfg}"
        );
    }
    fx.srv.shutdown().await;
}

fn count_settings_wins(state: &Value) -> Vec<String> {
    state["sessions"][0]["windows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|w| w["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("settings")))
        .filter_map(|w| w["id"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test]
async fn settings_singleton_and_models_resize_cdp() {
    let fx = seed_tmux_ui_fixture().await;
    let (st, _, act1) = http_send(fx.addr, "POST", "/api/windows/activate", Some(json!({"id": "preset:settings"}))).await;
    assert_eq!(st, 200);
    let sw = count_settings_wins(&act1.unwrap()["state"]);
    assert_eq!(sw.len(), 1, "expected 1 Settings window initially: {sw:?}");
    tmux_cmd(fx.addr, "split-window -h -k skills -T Skills").await;
    tmux_cmd(fx.addr, "select-window -t w6").await;
    let (st2, _, act2) = http_send(fx.addr, "POST", "/api/windows/activate", Some(json!({"id": "preset:settings"}))).await;
    assert_eq!(st2, 200);
    let sw2 = count_settings_wins(&act2.unwrap()["state"]);
    assert_eq!(sw2, sw, "split Settings window must focus existing instead of duplicating: {sw2:?}");
    tmux_cmd(fx.addr, "new-window -n Settings -k settings -T Settings").await;
    let (_, _, st_after_new) = http_send(fx.addr, "GET", "/tmux/api/state", None).await;
    assert_eq!(count_settings_wins(&st_after_new.unwrap()["state"]).len(), 1, "new-window -n Settings must not create duplicate");
    tmux_cmd(fx.addr, "select-window -t w6").await;
    let body_py = r#"
await call("Runtime.evaluate", {"expression": """(() => {
    window.__t4204Errs = [];
    window.addEventListener('error', e => window.__t4204Errs.push('err:' + e.message));
    window.addEventListener('unhandledrejection', e => window.__t4204Errs.push('rej:' + e.reason));
})()"""})
for w, h in [(1920, 2092), (1280, 900), (1920, 2092), (443, 511), (1920, 2092)]:
    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": w < 600})
    await asyncio.sleep(0.2)
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"feedback-open\"], .imp-fb-fab')?.click()"})
await asyncio.sleep(0.3)
r = (await call("Runtime.evaluate", {"expression": "JSON.stringify({errs: window.__t4204Errs, tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent.trim())})", "returnByValue": True}))["result"]["value"]
d = json.loads(r)
assert len(d["errs"]) == 0, f"unexpected console/window errors on Models resize: {d}"
assert d["tabs"].count("Settings") <= 1, f"duplicate Settings tabs in bar: {d['tabs']}"
"#;
    let _ = run_chrome_cdp(fx.addr, body_py).await;
    fx.srv.shutdown().await;
}

#[tokio::test]
async fn sole_settings_window_saved_activation_replaces_via_bridge() {
    let fx = seed_tmux_ui_fixture().await;
    let (_, _, st0) = http_send(fx.addr, "GET", "/tmux/api/state", None).await;
    let initial_wids: Vec<String> = st0.unwrap()["state"]["sessions"][0]["windows"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["id"].as_str().map(str::to_string))
        .collect();
    // Create a single Settings window (with only `skills` pane), then kill all other windows so it is sole.
    tmux_cmd(fx.addr, "new-window -n Settings -k skills -T Skills").await;
    for wid in initial_wids {
        tmux_cmd(fx.addr, &format!("kill-window -t {wid}")).await;
    }
    let (_, _, st_sole) = http_send(fx.addr, "GET", "/tmux/api/state", None).await;
    let sole_wins = st_sole.unwrap()["state"]["sessions"][0]["windows"].as_array().unwrap().clone();
    assert_eq!(sole_wins.len(), 1);
    assert_eq!(sole_wins[0]["name"], "Settings");
    let old_sole_wid = sole_wins[0]["id"].as_str().unwrap().to_string();

    // Save a custom "Settings" window in Store with [settings, jobs] panes, then activate it.
    let (create_st, _, create_body) = http_send(
        fx.addr,
        "POST",
        "/api/windows",
        Some(json!({
            "title": "Settings",
            "panes": [
                {"kind": "settings", "title": "Settings"},
                {"kind": "jobs", "title": "Jobs"}
            ]
        })),
    )
    .await;
    assert_eq!(create_st, 201, "save window failed: {create_body:?}");
    let saved_id = create_body.unwrap()["window"]["id"].as_str().unwrap().to_string();

    let (act_st, _, act_body) = http_send(
        fx.addr,
        "POST",
        "/api/windows/activate",
        Some(json!({"id": saved_id})),
    )
    .await;
    assert_eq!(act_st, 200, "activate failed: {act_body:?}");
    let act_json = act_body.unwrap();
    let wins = act_json["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 1, "must still have 1 window after replacing sole Settings window: {wins:?}");
    assert_eq!(wins[0]["name"], "Settings");
    assert_ne!(wins[0]["id"].as_str().unwrap(), old_sole_wid, "sole Settings window must be replaced");

    let mut kinds = Vec::new();
    fn collect_kinds(node: &serde_json::Value, out: &mut Vec<String>) {
        match node.get("node").and_then(|v| v.as_str()) {
            Some("pane") => {
                if let Some(k) = node.get("kind").and_then(|v| v.as_str()) {
                    out.push(k.to_string());
                }
            }
            Some("split") => {
                if let Some(a) = node.get("a") { collect_kinds(a, out); }
                if let Some(b) = node.get("b") { collect_kinds(b, out); }
            }
            _ => {}
        }
    }
    collect_kinds(&wins[0]["root"], &mut kinds);
    assert_eq!(kinds, vec!["settings".to_string(), "jobs".to_string()], "replaced window must keep pane[0]=settings and pane[1]=jobs, not old skills");
    fx.srv.shutdown().await;
}
