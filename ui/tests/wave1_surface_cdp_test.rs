//! Chrome CDP regression tests for Wave 1 surface fixes (P0-1..P0-6, P1-3, P1-5, P2-7).

use crate::impromptu_ui_common::run_seeded_cdp;

#[tokio::test]
async fn wave1_mobile_switcher_1024_topbar_forward_history_and_p0_regressions_cdp() {
    let py = r#"
import base64, os

shots_dir = os.environ.get("WAVE1_SURFACE_SHOTS_DIR", "")
def save_shot(name, b64):
    if shots_dir:
        os.makedirs(shots_dir, exist_ok=True)
        with open(os.path.join(shots_dir, name), "wb") as fp:
            fp.write(base64.b64decode(b64))

await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.25)

# Wait for window-bar, tabs, and mobile-web-app-capable meta tag.
for _ in range(40):
    r = await call("Runtime.evaluate", {
        "expression": """(() => ({
            tabs: document.querySelectorAll('.w-win-tab[data-window-id]').length,
            layoutsBtn: Boolean(document.querySelector('button[data-action="layouts-menu"]')),
            omniLabel: document.querySelector('[data-widget="omni-btn"] .w-omni-btn-label')?.textContent || '',
            omniKbd: document.querySelector('[data-widget="omni-btn"] .w-shortcut-kbd')?.textContent || '',
            omniIconW: document.querySelector('[data-widget="omni-btn"] .w-omni-btn-icon svg')?.getBoundingClientRect().width || 0,
            omniIconH: document.querySelector('[data-widget="omni-btn"] .w-omni-btn-icon svg')?.getBoundingClientRect().height || 0,
            mobileCapable: document.querySelector('meta[name="mobile-web-app-capable"]')?.getAttribute('content') || '',
            backDisabled: Boolean(document.querySelector('button[data-action="nav-back"]')?.disabled),
            backTitle: document.querySelector('button[data-action="nav-back"]')?.title || '',
        }))()""",
        "returnByValue": True,
    })
    boot = r["result"]["value"]
    if boot["tabs"] >= 6 and boot["layoutsBtn"] and boot["omniLabel"] == "Command":
        break
    await asyncio.sleep(0.15)

assert boot["tabs"] >= 6, boot
assert boot["layoutsBtn"], boot
assert boot["omniLabel"] == "Command" and boot["omniKbd"] in ("Ctrl+Shift+P", "⌘⇧P"), boot
assert boot["omniIconW"] >= 12 and boot["omniIconH"] >= 12, boot
assert boot["mobileCapable"] == "yes", boot
assert boot["backDisabled"] and "No previous step" in boot["backTitle"], boot

# P0-3: .imp-badge[hidden] must be display:none.
badge_disp = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const b = document.createElement('imp-badge');
        b.className = 'imp-badge';
        b.hidden = true;
        b.textContent = 'steering...';
        document.body.appendChild(b);
        const d = getComputedStyle(b).display;
        b.remove();
        return d;
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert badge_disp == "none", f"Expected [hidden] .imp-badge display:none, got {badge_disp}"

if shots_dir:
    shot = await call("Page.captureScreenshot", {"format": "png"})
    save_shot("wave1_1440x900.png", shot["data"])

# P1-3: 1024x768 desktop topbar fits all 7 tabs unclipped + Layouts dropdown.
await call("Emulation.setDeviceMetricsOverride", {"width": 1024, "height": 768, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.25)
snap_1024 = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const wt = document.querySelector('.w-win-tabs');
        const wtr = wt?.getBoundingClientRect();
        const tabs = Array.from(document.querySelectorAll('.w-win-tab')).map(t => {
            const r = t.getBoundingClientRect();
            return { txt: t.textContent.trim(), l: r.left, r: r.right, w: r.width };
        });
        const omniLbl = document.querySelector('[data-widget="omni-btn"] .w-omni-btn-label');
        const omniKbd = document.querySelector('[data-widget="omni-btn"] .w-shortcut-kbd');
        return {
            scrollW: document.documentElement.scrollWidth,
            innerW: window.innerWidth,
            wtScrollW: wt?.scrollWidth || 0,
            wtClientW: wt?.clientWidth || 0,
            wtRight: wtr?.right || 0,
            tabs,
            allClipped: tabs.filter(t => t.r > (wtr?.right || 0) + 1),
            omniCollapsed: getComputedStyle(omniLbl).display === 'none' && getComputedStyle(omniKbd).display === 'none',
            omniIconW: document.querySelector('[data-widget="omni-btn"] .w-omni-btn-icon svg')?.getBoundingClientRect().width || 0,
            layoutsVisible: (document.querySelector('button[data-action="layouts-menu"]')?.getBoundingClientRect().width || 0) > 40,
            viewSelVisible: (document.querySelector('select[data-action="window-select"]')?.getBoundingClientRect().width || 0) > 40,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert snap_1024["scrollW"] <= snap_1024["innerW"], snap_1024
assert snap_1024["wtScrollW"] <= snap_1024["wtClientW"] + 1 and not snap_1024["allClipped"], snap_1024
assert snap_1024["omniCollapsed"] and snap_1024["omniIconW"] >= 12 and snap_1024["layoutsVisible"] and snap_1024["viewSelVisible"], snap_1024

if shots_dir:
    shot = await call("Page.captureScreenshot", {"format": "png"})
    save_shot("wave1_1024x768.png", shot["data"])

# P0-4 Desktop: history.back() then history.forward() restores forward entries; new push trims forward branch.
await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab[data-window-id=\"w2\"]').click()"})
for _ in range(30):
    st = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), backTitle: document.querySelector('button[data-action=\"nav-back\"]')?.title || '', backDisabled: Boolean(document.querySelector('button[data-action=\"nav-back\"]')?.disabled) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if st["active"] == "w2" and st["trail"] == ["w7", "w2"] and not st["backDisabled"]:
        break
    await asyncio.sleep(0.1)
assert st["active"] == "w2" and st["trail"] == ["w7", "w2"] and "Back to" in st["backTitle"], st

await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab[data-window-id=\"w3\"]').click()"})
for _ in range(30):
    st3 = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if st3["active"] == "w3" and st3["trail"] == ["w7", "w2", "w3"]:
        break
    await asyncio.sleep(0.1)
assert st3["active"] == "w3" and st3["trail"] == ["w7", "w2", "w3"], st3

# Back then Forward!
await call("Runtime.evaluate", {"expression": "window.history.back()"})
for _ in range(30):
    b = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), canFwd: Boolean(window.IMP_NAV.canForward?.()) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if b["active"] == "w2" and b["trail"] == ["w7", "w2"] and b["canFwd"]:
        break
    await asyncio.sleep(0.1)
assert b["active"] == "w2" and b["trail"] == ["w7", "w2"] and b["canFwd"], b

# Programmatic IMP_NAV.forward() must go through wrapped jump(), sync window.history.state.impNavSeq, and preserve Back.
seq_before_imp_fwd = (await call("Runtime.evaluate", {
    "expression": "window.history.state?.impNavSeq ?? -1",
    "returnByValue": True,
}))["result"]["value"]
await call("Runtime.evaluate", {"expression": "window.IMP_NAV.forward()", "awaitPromise": True})
for _ in range(30):
    imp_fwd = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), canFwd: Boolean(window.IMP_NAV.canForward?.()), seq: window.history.state?.impNavSeq ?? -1 }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if imp_fwd["active"] == "w3" and imp_fwd["trail"] == ["w7", "w2", "w3"] and not imp_fwd["canFwd"] and imp_fwd["seq"] > seq_before_imp_fwd:
        break
    await asyncio.sleep(0.1)
assert imp_fwd["active"] == "w3" and imp_fwd["trail"] == ["w7", "w2", "w3"] and not imp_fwd["canFwd"] and imp_fwd["seq"] > seq_before_imp_fwd, (seq_before_imp_fwd, imp_fwd)

# Browser history.back() -> history.forward() round-trip after IMP_NAV.forward().
await call("Runtime.evaluate", {"expression": "window.history.back()"})
for _ in range(30):
    b_mid = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), canFwd: Boolean(window.IMP_NAV.canForward?.()) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if b_mid["active"] == "w2" and b_mid["trail"] == ["w7", "w2"] and b_mid["canFwd"]:
        break
    await asyncio.sleep(0.1)
assert b_mid["active"] == "w2" and b_mid["trail"] == ["w7", "w2"] and b_mid["canFwd"], b_mid

await call("Runtime.evaluate", {"expression": "window.history.forward()"})
for _ in range(30):
    fwd = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), canFwd: Boolean(window.IMP_NAV.canForward?.()) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if fwd["active"] == "w3" and fwd["trail"] == ["w7", "w2", "w3"] and not fwd["canFwd"]:
        break
    await asyncio.sleep(0.1)
assert fwd["active"] == "w3" and fwd["trail"] == ["w7", "w2", "w3"] and not fwd["canFwd"], fwd

# P0-2 & P0-6: On Impromptu (w3), test row tag clickability and Inspect popup zero duplication across rerenders.
p06 = (await call("Runtime.evaluate", {
    "expression": """(async () => {
        await window.IMP.api('/api/tags/apply', { body: { node_id: 'task-1', add: ['general'], source: 'human' } });
        window.TMUX_RERENDER?.();
        await new Promise(r => setTimeout(r, 140));
        const tagBtn = document.querySelector('#stage [data-node-row-tags="task-1"] button');
        if (!tagBtn) return { ok: false, reason: 'no tagBtn' };
        const r = tagBtn.getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        const hitsTag = Boolean(hit && (hit === tagBtn || tagBtn.contains(hit)));
        tagBtn.click();
        await new Promise(r => setTimeout(r, 80));
        await window.IMP.popup('node-detail', 'Inspect task-1', { node_id: 'task-1' });
        await new Promise(r => setTimeout(r, 140));
        window.TMUX_RERENDER?.();
        window.TMUX_RERENDER?.();
        await new Promise(r => setTimeout(r, 140));
        const popBody = document.querySelector('#floatingLayer .w-popup-body');
        const counts = {
            kv: popBody ? popBody.querySelectorAll('imp-kv').length : 0,
            status: popBody ? popBody.querySelectorAll('[data-node-status-controls]').length : 0,
            tags: popBody ? popBody.querySelectorAll('[data-node-tags]').length : 0,
            edges: popBody ? popBody.querySelectorAll('[data-node-edges]').length : 0,
        };
        await window.IMP.closePopup();
        return { ok: true, hitsTag, hitTagName: hit?.tagName, hitCls: hit?.className, counts };
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert p06["ok"] and p06["hitsTag"], p06
assert p06["counts"] == {"kv": 1, "status": 1, "tags": 1, "edges": 1}, p06

# Back to w2 (stepping back from w3#general -> w3 -> w2), then navigate to w5 -> forward branch trimmed.
await call("Runtime.evaluate", {"expression": "window.history.back()"})
await asyncio.sleep(0.15)
await call("Runtime.evaluate", {"expression": "window.history.back()"})
for _ in range(30):
    b2 = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if b2["active"] == "w2" and b2["trail"] == ["w7", "w2"]:
        break
    await asyncio.sleep(0.1)
await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab[data-window-id=\"w5\"]').click()"})
for _ in range(30):
    b5 = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, trail: window.IMP_NAV.trail().map(e => e.windowId), canFwd: Boolean(window.IMP_NAV.canForward?.()) }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if b5["active"] == "w5" and b5["trail"] == ["w7", "w2", "w5"] and not b5["canFwd"]:
        break
    await asyncio.sleep(0.1)
assert b5["active"] == "w5" and b5["trail"] == ["w7", "w2", "w5"] and not b5["canFwd"], b5

# P1-5: Cross-window URL query-param cleanup (including all Models params: mobsFilter/mobsQuery/mobsFilters/mobsGroupBy/mobsSort).
await call("Runtime.evaluate", {
    "expression": "window.history.replaceState(window.history.state, '', '?mobsFilter=fast&mobsQuery=alpha&mobsFilters=cloud_a&mobsGroupBy=provider&mobsSort=latency&window=1h&metric=tokens&model=m1&quotaScope=model')"
})
await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab[data-window-id=\"w7\"]').click()"})
for _ in range(30):
    q = (await call("Runtime.evaluate", {
        "expression": "(() => ({ active: document.querySelector('.w-win-tab.active')?.dataset.windowId, search: window.location.search }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if q["active"] == "w7" and q["search"] == "":
        break
    await asyncio.sleep(0.1)
assert q["active"] == "w7" and q["search"] == "", q

# P0-1 & P0-4 + task-4174 Mobile (390x844 and 443x511, Light & Dark): no mobile window dropdown (Omni switches windows), compact title label, direct Theme/Refresh buttons, deduplicated overflow, & Slack non-ping-pong Back.
for vw, vh, sname_light, sname_dark in (
    (390, 844, "mobile_topbar_390x844_light.png", "mobile_topbar_390x844_dark.png"),
    (443, 511, "mobile_topbar_443x511_light.png", "mobile_topbar_443x511_dark.png"),
):
    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2, "mobile": True})
    await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('light')"})
    await asyncio.sleep(0.25)
    min_icon_w = 30 if vw <= 420 else 33 if vw <= 460 else 44
    mob = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const sw = document.querySelector('button[data-action="mobile-window-switcher"]');
            const lbl = document.querySelector('.w-win-mobile-label');
            const ovCount = document.querySelectorAll('button[data-action="mobile-overflow-menu"]').length;
            const fb = document.querySelector('button[data-action="mobile-feedback"]');
            const om = document.querySelector('button[data-action="open-omni"]');
            const nb = document.querySelector('button[data-action="nav-back"]');
            const th = document.getElementById('themeToggleBtn');
            const rf = document.getElementById('hardRefreshBtn');
            const st = document.getElementById('settingsBtn');
            const controls = [nb, lbl, document.getElementById('impPetBtn'), om, th, rf, fb, st]
                .filter(el => el && el.getBoundingClientRect().width > 0)
                .map(el => ({ tag: el.dataset.action || el.id || el.className, r: el.getBoundingClientRect() }))
                .sort((a, b) => a.r.left - b.r.left);
            let overlap = false;
            for (let i = 1; i < controls.length; i++) {
                if (controls[i].r.left < controls[i - 1].r.right - 0.5) overlap = true;
            }
            const lblr = lbl?.getBoundingClientRect();
            const fbr = fb?.getBoundingClientRect();
            const omr = om?.getBoundingClientRect();
            const nbr = nb?.getBoundingClientRect();
            const thr = th?.getBoundingClientRect();
            const rfr = rf?.getBoundingClientRect();
            const str = st?.getBoundingClientRect();
            const hdr = document.querySelector('header')?.getBoundingClientRect();
            return {
                scrollW: document.documentElement.scrollWidth,
                innerW: window.innerWidth,
                hdrH: hdr?.height || 0,
                overlap,
                hasSwitcherBtn: Boolean(sw),
                ovCount,
                controls: controls.map(c => ({ tag: c.tag, l: Math.round(c.r.left), r: Math.round(c.r.right), w: Math.round(c.r.width), h: Math.round(c.r.height) })),
                lblText: lbl?.textContent?.trim() || '',
                lblW: lblr?.width || 0, lblH: lblr?.height || 0, lblR: lblr?.right || 9999,
                fbH: fbr?.height || 0, fbW: fbr?.width || 0,
                omH: omr?.height || 0, omW: omr?.width || 0,
                nbH: nbr?.height || 0, nbW: nbr?.width || 0,
                thH: thr?.height || 0, thW: thr?.width || 0, thR: thr?.right || 9999,
                rfH: rfr?.height || 0, rfW: rfr?.width || 0, rfR: rfr?.right || 9999,
                stR: str?.right || 9999,
                tabsW: document.querySelector('.w-win-tabs')?.getBoundingClientRect().width || 0,
                viewSelW: document.querySelector('select[data-action="window-select"]')?.getBoundingClientRect().width || 0,
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    assert mob["scrollW"] <= mob["innerW"] and mob["hdrH"] <= 48 and not mob["overlap"], mob
    assert not mob["hasSwitcherBtn"], f"Mobile window dropdown should be removed (Omni handles switching): {mob}"
    assert mob["ovCount"] == 0, f"Three-dots mobile-overflow should be absent: {mob}"
    assert mob["lblText"] == "Channels" and 20 <= mob["lblW"] <= 96 and mob["lblR"] <= vw, f"Expected compact Channels title label, got {mob}"
    assert mob["thH"] >= 44 and mob["thW"] >= min_icon_w and mob["thR"] <= vw, f"Theme toggle missing or clipped on mobile: {mob}"
    assert mob["rfH"] >= 44 and mob["rfW"] >= min_icon_w and mob["rfR"] <= vw, f"Hard refresh missing or clipped on mobile: {mob}"
    assert mob["stR"] <= vw, mob
    assert mob["fbH"] >= 44 and mob["fbW"] >= min_icon_w and mob["omH"] >= 44 and mob["omW"] >= min_icon_w and mob["nbH"] >= 44 and mob["nbW"] >= min_icon_w, mob
    assert mob["tabsW"] == 0 and mob["viewSelW"] == 0, mob
    if shots_dir:
        shot = await call("Page.captureScreenshot", {"format": "png"})
        save_shot(sname_light, shot["data"])
    # 1-tap Light -> Dark via direct mobile topbar button!
    await call("Runtime.evaluate", {"expression": "document.getElementById('themeToggleBtn').click()"})
    await asyncio.sleep(0.18)
    mob_dark = (await call("Runtime.evaluate", {
        "expression": "(() => ({ theme: document.documentElement.getAttribute('data-theme'), scrollW: document.documentElement.scrollWidth, innerW: window.innerWidth }))()",
        "returnByValue": True,
    }))["result"]["value"]
    assert mob_dark["theme"] == "dark" and mob_dark["scrollW"] <= mob_dark["innerW"], mob_dark
    if shots_dir:
        shot = await call("Page.captureScreenshot", {"format": "png"})
        save_shot(sname_dark, shot["data"])
    await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('light')"})

# Test Omni switches to Projects on mobile, updating the compact title label.
await call("Runtime.evaluate", {"expression": "document.querySelector('button[data-action=\"open-omni\"]').click()"})
await asyncio.sleep(0.15)
await call("Runtime.evaluate", {
    "expression": """(() => {
        const cmp = document.querySelector('.w-omni imp-composer');
        const inp = cmp?.querySelector('[data-cmp-editor="1"], textarea');
        if (cmp && inp) {
            cmp.value = 'Projects';
            inp.dispatchEvent(new Event('input', { bubbles: true }));
        }
    })()""",
})
await asyncio.sleep(0.15)
await call("Runtime.evaluate", {
    "expression": """(() => {
        const rows = Array.from(document.querySelectorAll('.w-omni-item'));
        const proj = rows.find(r => (r.querySelector('.w-omni-title')?.textContent || '').trim() === 'Projects');
        if (proj) proj.click();
    })()""",
})
for _ in range(30):
    sw_lbl = (await call("Runtime.evaluate", {
        "expression": "document.querySelector('.w-win-mobile-label')?.textContent?.trim() || ''",
        "returnByValue": True,
    }))["result"]["value"]
    if sw_lbl == "Projects":
        break
    await asyncio.sleep(0.1)
assert sw_lbl == "Projects", sw_lbl

# Verify desktop Views picker has no literal ellipsis truncation (`Views` not `Views…`).
views_opt = (await call("Runtime.evaluate", {
    "expression": "document.querySelector('select[data-action=\"window-select\"]')?.options?.[0]?.textContent || ''",
    "returnByValue": True,
}))["result"]["value"]
assert views_opt == "Views", f"Expected 'Views' without ellipsis, got {views_opt!r}"

# Verify mobile three-dots overflow is absent, replaced by topbar Feedback button, and tapping mobile title does not open Omni.
mob_hdr = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const ov = document.querySelector('button[data-action="mobile-overflow-menu"]');
        const fb = document.querySelector('button[data-action="mobile-feedback"]');
        const lbl = document.querySelector('.w-win-mobile-label');
        const fbr = fb ? fb.getBoundingClientRect() : null;
        return {
            ovCount: document.querySelectorAll('button[data-action="mobile-overflow-menu"]').length,
            fbTag: fb?.tagName || '',
            fbW: fbr ? Math.round(fbr.width) : 0,
            fbH: fbr ? Math.round(fbr.height) : 0,
            lblTag: lbl?.tagName || '',
            lblAction: lbl?.dataset.action || '',
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_hdr["ovCount"] == 0, mob_hdr
assert mob_hdr["fbTag"] == "BUTTON" and mob_hdr["fbW"] >= 33 and mob_hdr["fbH"] >= 44, mob_hdr
assert mob_hdr["lblTag"] != "BUTTON" and mob_hdr["lblAction"] != "mobile-title-omni", mob_hdr
await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-mobile-label')?.click()"})
await asyncio.sleep(0.2)
assert not (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('.w-omni-backdrop'))", "returnByValue": True}))["result"]["value"], "Tapping mobile title unexpectedly opened Omni"
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w7' })"})
for _ in range(30):
    slk = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.querySelector('[data-action=\"channel-nav-channels\"]'))",
        "returnByValue": True,
    }))["result"]["value"]
    if slk:
        break
    await asyncio.sleep(0.1)

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]').click()"})
for _ in range(30):
    c_len = (await call("Runtime.evaluate", {
        "expression": "(() => ({ hasChannels: Boolean(document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"general\"]')), len: window.IMP_NAV.trail().length, top: window.IMP_NAV.trail().slice(-1)[0]?.label || '' }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if c_len["hasChannels"] and c_len["top"] == "Channels":
        break
    await asyncio.sleep(0.1)
base_len = c_len["len"]
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"general\"]').click()"})
for _ in range(30):
    g_len = (await call("Runtime.evaluate", {
        "expression": "window.IMP_NAV.trail().length",
        "returnByValue": True,
    }))["result"]["value"]
    if g_len == base_len + 1:
        break
    await asyncio.sleep(0.1)
assert g_len == base_len + 1, (base_len, g_len)
# Tap < Channels: MUST pop back to base_len (Channels), NOT push base_len + 2!
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]').click()"})
for _ in range(30):
    pop_st = (await call("Runtime.evaluate", {
        "expression": "(() => ({ len: window.IMP_NAV.trail().length, top: window.IMP_NAV.trail().slice(-1)[0]?.label || '' }))()",
        "returnByValue": True,
    }))["result"]["value"]
    if pop_st["len"] == base_len and pop_st["top"] == "Channels":
        break
    await asyncio.sleep(0.1)
assert pop_st["len"] == base_len and pop_st["top"] == "Channels", pop_st
"#;
    run_seeded_cdp(py).await;
}

#[tokio::test]
async fn wave5_ia_copy_and_state_cdp() {
    let py = r###"
# 1. Projects window (w2): no phantom Save Project, + New project collapsed, Agents (3 panes), humanized recent nodes.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w2' })"})
for _ in range(30):
    pv = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const pd = document.querySelector('[data-widget="project-detail"]');
            const pl = document.querySelector('[data-widget="projects"]');
            const createForm = pl?.querySelector('[data-projects-create]');
            return {
                ok: Boolean(pd && pl),
                saveBtns: document.querySelectorAll('[data-action="save-project-node"]').length,
                createHidden: createForm ? createForm.hidden : false,
                txt: pd ? pd.innerText : '',
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if pv["ok"] and "Agents (3 panes)" in pv["txt"]:
        break
    await asyncio.sleep(0.1)
assert pv["ok"] and pv["saveBtns"] == 0 and pv["createHidden"], pv
assert "Agents (3 panes)" in pv["txt"] and "Agents (4 panes)" not in pv["txt"], pv

# 2. Seed an auto-ID report node + markdown conversation message linked to it, then inspect Impromptu (w3).
await call("Runtime.evaluate", {
    "expression": """(async () => {
        await window.IMP.api('/api/node', {
            body: {
                id: 'node-1796224724075-2',
                tags: ['report'],
                body: {
                    text: 'Wave 5 report summary\\nDetails follow',
                    description: 'Summary line\\n\\n### Tracked Fingerprints\\n- item one\\n\\n> Auto-closure rule: verified'
                },
            },
        });
        await window.IMP.api('/api/reply', {
            body: {
                node_id: 'node-1796224724075-2',
                body: 'Hello `inline_code` and **bold**',
            },
        });
        await window.IMP.refresh();
        window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' });
    })()""",
    "awaitPromise": True,
})
for _ in range(40):
    wv = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const nodeRow = document.querySelector('[data-pane-kind="nodes"] imp-row[data-node-id="node-1796224724075-2"]');
            const titleTxt = nodeRow?.querySelector('.imp-row-title')?.textContent?.trim() || '';
            const subTxt = nodeRow?.querySelector('.imp-row-sub')?.textContent?.trim() || '';
            const rowTxt = nodeRow?.innerText || '';
            const badgeTexts = nodeRow
                ? Array.from(nodeRow.querySelectorAll('imp-badge'))
                    .filter(b => !b.hidden && getComputedStyle(b).display !== 'none')
                    .map(b => b.textContent?.trim() || '')
                : [];
            if (nodeRow && !document.querySelector('[data-pane-kind="node-detail"] .w-copy-id-btn')?.textContent?.includes('node-1796224724075-2')) {
                nodeRow.click();
            }
            const detailCopyId = document.querySelector('[data-pane-kind="node-detail"] .w-copy-id-btn')?.textContent?.trim() || '';
            const descEl = document.querySelector('[data-pane-kind="node-detail"] [data-node-desc="node-1796224724075-2"]');
            const descHeading = descEl?.querySelector('.imp-md-heading.is-h3')?.textContent?.trim() || '';
            const descQuote = descEl?.querySelector('.imp-md-quote')?.textContent?.trim() || '';
            const descRawText = descEl?.innerText || '';
            const conv = document.querySelector('[data-pane-kind="conversation"]');
            const convTxt = conv ? conv.innerText : '';
            const convHasFeed = Boolean(conv && conv.querySelector('imp-feed.w-conv-feed'));
            const convFeedItems = conv ? conv.querySelectorAll('imp-feed.w-conv-feed .imp-feed-item').length : 0;
            const convBespokeList = Boolean(conv && conv.querySelector('.w-list'));
            const convCode = Boolean(conv && conv.querySelector('.w-conv-msg-body code'));
            const convStrong = Boolean(conv && conv.querySelector('.w-conv-msg-body strong'));
            const convWrap = Boolean(conv && conv.querySelector('.w-conv-composer-wrap .w-conv-composer-meta select'));
            return { titleTxt, subTxt, rowTxt, badgeTexts, detailCopyId, descHeading, descQuote, descRawText, convTxt, convHasFeed, convFeedItems, convBespokeList, convCode, convStrong, convWrap };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if wv["titleTxt"] == "Wave 5 report summary" and wv["detailCopyId"] == "node-1796224724075-2" and wv["convCode"] and wv["descHeading"] == "Tracked Fingerprints":
        break
    await asyncio.sleep(0.1)
assert wv["titleTxt"] == "Wave 5 report summary", wv
assert "#…" not in wv["subTxt"] and "node-" not in wv["subTxt"] and "#…" not in wv["rowTxt"] and "node-" not in wv["rowTxt"], wv
assert "To do" not in wv["badgeTexts"] and wv["badgeTexts"].count("report") == 1, wv
assert wv["detailCopyId"] == "node-1796224724075-2", wv
assert wv["descHeading"] == "Tracked Fingerprints" and "Auto-closure rule" in wv["descQuote"] and ('#' * 3 + ' ') not in wv["descRawText"], wv
assert wv["convHasFeed"] and wv["convFeedItems"] >= 1 and not wv["convBespokeList"], wv
assert "node:node-" not in wv["convTxt"] and wv["convCode"] and wv["convStrong"] and wv["convWrap"], wv

# 3. Mobile (390x844): switching to Projects (w2) opens on p2 (Projects list), NOT p3 (Project Details).
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w2' })"})
for _ in range(30):
    mob = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const proj = document.querySelector('#stage [data-widget="projects"]');
            const detail = document.querySelector('#stage [data-widget="project-detail"]');
            const pRect = proj ? proj.getBoundingClientRect() : null;
            const dRect = detail ? detail.getBoundingClientRect() : null;
            return {
                visibleProjects: Boolean(pRect && pRect.width > 0 && pRect.height > 0),
                visibleDetail: Boolean(dRect && dRect.width > 0 && dRect.height > 0),
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if mob["visibleProjects"] and not mob["visibleDetail"]:
        break
    await asyncio.sleep(0.1)
assert mob["visibleProjects"] and not mob["visibleDetail"], mob

# 4. Agents (w5) & Model Picker checks (1440x900 + 443x447): unified lastSeenMs, 1 Unmetered pill, no duplicate role badge, ... overflow menu, slim strip with >=2 rows at 443x447, and Model Picker title/subtitle/info hit target.
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w5' })"})
for _ in range(30):
    ag = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const mgr = document.querySelector('[data-widget="agent-manager"]');
            const det = document.querySelector('[data-pane-kind="agent-detail"]');
            const wa = mgr?.querySelector('[data-agent-id="worker-a"]');
            const detTxt = det?.innerText || '';
            if (wa && !detTxt.includes('worker-a')) {
                wa.querySelector('.imp-row-trigger')?.click();
            }
            const waSeen = wa?.querySelector('[data-am-seen]')?.textContent?.trim() || '';
            const waTxt = wa?.innerText || '';
            const unmeteredCount = (waTxt.match(/Unmetered/g) || []).length;
            const badgeTexts = wa ? Array.from(wa.querySelectorAll('[data-am-badges] imp-badge')).map(b => b.textContent?.trim() || '') : [];
            const inlineDel = wa?.querySelector('[data-action="delete-agent"]');
            const moreBtn = wa?.querySelector('[data-action="agent-more"]');
            return {
                ok: Boolean(mgr && det && wa && detTxt.includes('worker-a')),
                waSeen,
                detTxt,
                unmeteredCount,
                badgeTexts,
                moreBtn: Boolean(moreBtn),
                inlineDelVisible: Boolean(inlineDel && inlineDel.offsetParent !== null),
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if ag["ok"] and ag["waSeen"] and ag["moreBtn"]:
        break
    await asyncio.sleep(0.15)
assert ag["ok"] and "never" not in ag["waSeen"].lower(), ag
seen_rel = ag["waSeen"].replace("seen ", "", 1)
assert seen_rel in ag["detTxt"], (ag["waSeen"], ag["detTxt"])
assert ag["unmeteredCount"] == 1, ag
assert "worker" not in ag["badgeTexts"], ag["badgeTexts"]
assert ag["moreBtn"] and not ag["inlineDelVisible"], ag

# Open Model Picker on desktop: verify title, Current subtitle, >=32px info hit target.
await call("Runtime.evaluate", {"expression": "document.querySelector('[data-agent-id=\"worker-a\"] [data-action=\"open-model-picker\"]')?.click()"})
for _ in range(30):
    mp = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const pop = document.getElementById('modelPickerPopover');
            const ttl = pop?.querySelector('.mp-title-stack')?.innerText || '';
            const infoBtn = pop?.querySelector('.mp-info-btn');
            const rect = infoBtn ? infoBtn.getBoundingClientRect() : null;
            return {
                open: Boolean(window.IMP_MODEL_PICKER?.isOpen()),
                ttl,
                infoW: rect ? rect.width : 0,
                infoH: rect ? rect.height : 0,
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if mp["open"] and mp["infoW"] >= 32:
        break
    await asyncio.sleep(0.1)
assert mp["open"] and "Switch model for @worker-a" in mp["ttl"] and "Current: fast/m1" in mp["ttl"], mp
assert mp["infoW"] >= 32 and mp["infoH"] >= 32, mp
await call("Runtime.evaluate", {"expression": "window.IMP_MODEL_PICKER?.close()"})

# Mobile compact viewport (443x447): >=2 agent rows visible inside viewport and >=44px info hit target.
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 447, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.25)
mob_ag = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const rows = Array.from(document.querySelectorAll('[data-widget="agent-manager"] [data-agent-id]'));
        const rects = rows.map(r => {
            const rc = r.getBoundingClientRect();
            return { id: r.getAttribute('data-agent-id'), top: Math.round(rc.top), bottom: Math.round(rc.bottom), height: Math.round(rc.height), width: Math.round(rc.width) };
        });
        const visibleRows = rects.filter(rc => rc.width > 0 && rc.height > 0 && rc.top < 447 && rc.bottom > 0).length;
        return { totalRows: rows.length, visibleRows, rects };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_ag["totalRows"] >= 2 and mob_ag["visibleRows"] >= 2, mob_ag

await call("Runtime.evaluate", {"expression": "document.querySelector('[data-agent-id=\"worker-a\"] [data-action=\"open-model-picker\"]')?.click()"})
await asyncio.sleep(0.2)
mob_mp = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const infoBtn = document.querySelector('#modelPickerPopover .mp-info-btn');
        const rect = infoBtn ? infoBtn.getBoundingClientRect() : null;
        return { infoW: rect ? rect.width : 0, infoH: rect ? rect.height : 0 };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob_mp["infoW"] >= 44 and mob_mp["infoH"] >= 44, mob_mp
await call("Runtime.evaluate", {"expression": "window.IMP_MODEL_PICKER?.close()"})

import base64, os
shots_dir = os.environ.get("IMP_WAVE5_SHOTS_DIR")
if shots_dir:
    os.makedirs(shots_dir, exist_ok=True)
    async def snap(name, win_id, theme, w, h, mobile=False, open_picker=False):
        await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 2 if mobile else 1, "mobile": mobile})
        await call("Runtime.evaluate", {"expression": f"(async () => {{ document.documentElement.dataset.theme = '{theme}'; await window.TMUX_RUN_CMD({{ cmd: 'select-window', target: '{win_id}' }}); }})()", "awaitPromise": True})
        await asyncio.sleep(0.35)
        if open_picker:
            await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"open-model-picker\"]')?.click()"})
            await asyncio.sleep(0.25)
        data = (await call("Page.captureScreenshot", {"format": "png"}))["data"]
        with open(os.path.join(shots_dir, f"{name}.png"), "wb") as f:
            f.write(base64.b64decode(data))
        if open_picker:
            await call("Runtime.evaluate", {"expression": "window.IMP_MODEL_PICKER?.close()"})
            await asyncio.sleep(0.15)
    for theme in ("light", "dark"):
        await snap(f"projects_1440x900_{theme}", "w2", theme, 1440, 900)
        await snap(f"impromptu_1440x900_{theme}", "w3", theme, 1440, 900)
        await snap(f"agents_1440x900_{theme}", "w5", theme, 1440, 900)
        await snap(f"model_picker_1440x900_{theme}", "w5", theme, 1440, 900, open_picker=True)
        await snap(f"projects_443x447_{theme}", "w2", theme, 443, 447, mobile=True)
        await snap(f"agents_443x447_{theme}", "w5", theme, 443, 447, mobile=True)
        await snap(f"model_picker_443x447_{theme}", "w5", theme, 443, 447, mobile=True, open_picker=True)
"###;
    run_seeded_cdp(py).await;
}

#[tokio::test]
async fn task_4199_mobile_feedback_and_title_cdp() {
    let py = r###"
# Track console errors explicitly and enable developer mode so floating desktop FAB is active, then verify mobile suppresses it.
await call("Runtime.evaluate", {"expression": """(() => {
    window.__t4199ConsoleErrs = [];
    const origErr = console.error;
    console.error = (...args) => { window.__t4199ConsoleErrs.push(args.map(String).join(' ')); return origErr.apply(console, args); };
    window.IMP_FEEDBACK?.setDevMode?.(true);
})()"""})
await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn')?.click()"})
for _ in range(40):
    ready = (await call("Runtime.evaluate", {
        "expression": "(() => { const lbl = document.querySelector('.w-win-mobile-label'); return lbl && lbl.textContent.trim() === 'Settings'; })()",
        "returnByValue": True,
    }))["result"]["value"]
    if ready:
        break
    await asyncio.sleep(0.1)
await asyncio.sleep(0.3)

mob = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const ovCount = document.querySelectorAll('button[data-action="mobile-overflow-menu"]').length;
        const fb = document.querySelector('button[data-action="mobile-feedback"]');
        const fbr = fb ? fb.getBoundingClientRect() : null;
        const fab = document.querySelector('[data-fb-fab="1"]');
        const fabR = fab ? fab.getBoundingClientRect() : null;
        const fabDisp = fab ? getComputedStyle(fab).display : '';
        const lbl = document.querySelector('.w-win-mobile-label');
        const lblR = lbl ? lbl.getBoundingClientRect() : null;
        return {
            ovCount,
            fbTag: fb?.tagName || '',
            fbW: fbr ? Math.round(fbr.width) : 0,
            fbH: fbr ? Math.round(fbr.height) : 0,
            fbRight: fbr ? Math.round(fbr.right) : 0,
            fabW: fabR ? Math.round(fabR.width) : 0,
            fabH: fabR ? Math.round(fabR.height) : 0,
            fabDisp,
            lblText: lbl?.textContent?.trim() || '',
            lblTag: lbl?.tagName || '',
            lblAction: lbl?.dataset.action || '',
            lblW: lblR ? Math.round(lblR.width) : 0,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob["ovCount"] == 0, f"Three-dots overflow still present: {mob}"
assert mob["fbTag"] == "BUTTON" and mob["fbW"] >= 33 and mob["fbH"] >= 44 and mob["fbRight"] <= 443, mob
assert mob["fabW"] == 0 and mob["fabH"] == 0 and mob["fabDisp"] in ("", "none"), f"Floating FAB should not exist on mobile: {mob}"
assert mob["lblText"] == "Settings" and mob["lblTag"] != "BUTTON" and mob["lblAction"] != "mobile-title-omni", mob

# Tapping the Settings title must NOT open Omni.
await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-mobile-label')?.click()"})
await asyncio.sleep(0.2)
omni_after_title = (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('.w-omni-backdrop'))", "returnByValue": True}))["result"]["value"]
assert not omni_after_title, "Tapping mobile Settings title opened Omni"

# Topbar Feedback button opens Send Feedback modal.
await call("Runtime.evaluate", {"expression": "document.querySelector('button[data-action=\"mobile-feedback\"]')?.click()"})
for _ in range(30):
    fb_open = (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('.w-fb-veil.is-open'))", "returnByValue": True}))["result"]["value"]
    if fb_open:
        break
    await asyncio.sleep(0.1)
assert fb_open, "Topbar Feedback button did not open Send Feedback modal"
await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK?.close?.()"})
await asyncio.sleep(0.15)

# Omni (🔍) covers every former three-dots action: windows, Layouts, Views, + New window, Save current layout..., Settings, Send Feedback.
await call("Runtime.evaluate", {"expression": "document.querySelector('button.w-omni-btn')?.click()"})
for _ in range(25):
    ta_ok = (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu:not([hidden])') && document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer [data-cmp-editor=\"1\"], #floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'))", "returnByValue": True}))["result"]["value"]
    if ta_ok:
        break
    await asyncio.sleep(0.1)
assert ta_ok, "Omni failed to open via magnifying glass button"

omni_audit = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const cmp = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer');
        const ta = cmp?.querySelector('[data-cmp-editor="1"], textarea');
        const q = (val) => {
            cmp.value = val;
            ta.dispatchEvent(new Event('input', { bubbles: true }));
            return Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item')).map(el => ({
                id: el.dataset.omniId || '',
                kind: el.dataset.kind || '',
                title: el.querySelector('.w-omni-title')?.textContent?.trim() || '',
            }));
        };
        return {
            empty: q(''),
            projects: q('Projects'),
            layouts: q('layouts'),
            views: q('views'),
            newWin: q('new window'),
            saveLayout: q('save current layout'),
            settings: q('Settings'),
            feedback: q('feedback'),
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert any(i["title"] == "Projects" for i in omni_audit["projects"]), omni_audit["projects"]
assert any("layout" in i["title"].lower() or "layout" in i["id"].lower() for i in omni_audit["layouts"]), omni_audit["layouts"]
assert any(i["kind"] in ("win", "view") or "view" in i["id"].lower() for i in omni_audit["views"]), omni_audit["views"]
assert any("new window" in i["title"].lower() or "new-window" in i["id"].lower() for i in omni_audit["newWin"]), omni_audit["newWin"]
assert any("save current layout" in i["title"].lower() or "save-layout" in i["id"].lower() or "save-window" in i["id"].lower() for i in omni_audit["saveLayout"]), omni_audit["saveLayout"]
assert any(i["title"] == "Settings" for i in omni_audit["settings"]), omni_audit["settings"]
assert any("send feedback" in i["title"].lower() or "feedback" in i["id"].lower() for i in omni_audit["feedback"]), omni_audit["feedback"]

await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape"})
await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape"})
await asyncio.sleep(0.15)

# Desktop 1440x900: top-right header Feedback button visible, zero floating bottom-right pill.
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await asyncio.sleep(0.25)
desk = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const fb = document.querySelector('button[data-action="mobile-feedback"]');
        const fbr = fb ? fb.getBoundingClientRect() : null;
        const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
        const tabs = Array.from(document.querySelectorAll('.w-win-tab')).filter(t => t.getBoundingClientRect().width > 0);
        return {
            ovCount: document.querySelectorAll('button[data-action="mobile-overflow-menu"]').length,
            fbW: fbr ? Math.round(fbr.width) : 0,
            fbH: fbr ? Math.round(fbr.height) : 0,
            fbRight: fbr ? Math.round(fbr.right) : 0,
            fabCount,
            tabCount: tabs.length,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert desk["ovCount"] == 0 and desk["fbW"] >= 70 and desk["fbH"] >= 28 and desk["fbRight"] <= 1440, desk
assert desk["fabCount"] == 0, f"Floating bottom-right FAB must not exist on desktop: {desk}"
assert desk["tabCount"] >= 2, desk

console_errs = (await call("Runtime.evaluate", {"expression": "window.__t4199ConsoleErrs || []", "returnByValue": True}))["result"]["value"]
assert console_errs == [], f"Unexpected console errors: {console_errs}"

import base64, os
shots_dir = os.environ.get("IMP_TASK4199_SHOTS_DIR")
if shots_dir:
    os.makedirs(shots_dir, exist_ok=True)
    async def save_shot(name):
        data = (await call("Page.captureScreenshot", {"format": "png"}))["data"]
        with open(os.path.join(shots_dir, f"{name}.png"), "wb") as f:
            f.write(base64.b64decode(data))
    for theme in ("light", "dark"):
        await call("Runtime.evaluate", {"expression": f"window.IMP.setTheme('{theme}')"})
        await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
        await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
        await asyncio.sleep(0.25)
        await save_shot(f"mobile_443x511_{theme}")
        await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
        await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
        await asyncio.sleep(0.25)
        await save_shot(f"desktop_1440x900_{theme}")
    await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('light')"})
"###;
    run_seeded_cdp(py).await;
}

#[tokio::test]
async fn task_4526_unified_rich_message_composers_cdp() {
    let py = r###"
await call("Runtime.evaluate", {"expression": """(() => {
    window.__t4526ConsoleErrs = [];
    const origErr = console.error;
    console.error = (...args) => { window.__t4526ConsoleErrs.push(args.map(String).join(' ')); return origErr.apply(console, args); };
})()"""})

# 1. Desktop 1440x900: Impromptu window (w3) -> conversation & node-detail composers must be rich-text.
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' })"})
for _ in range(40):
    w3 = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const firstRow = document.querySelector('[data-pane-kind="nodes"] imp-row[data-node-id]');
            if (firstRow && !document.querySelector('[data-pane-kind="node-detail"] imp-composer')) {
                firstRow.click();
            }
            const inspectCmp = (sel) => {
                const cmp = document.querySelector(sel);
                if (!cmp) return null;
                const ed = cmp.querySelector('[data-cmp-editor="1"]');
                const ta = cmp.querySelector('textarea');
                const more = cmp.querySelector('[data-cmp-act="more"]');
                const fmt = cmp.querySelector('[data-cmp-act="fmt"]');
                const send = cmp.querySelector('[data-composer-send="1"]');
                const r = cmp.getBoundingClientRect();
                return {
                    isRich: cmp.classList.contains('is-rich'),
                    hasEditor: Boolean(ed && ed.isContentEditable),
                    hasTextarea: Boolean(ta),
                    hasMore: Boolean(more),
                    hasFmt: Boolean(fmt),
                    hasSend: Boolean(send),
                    w: Math.round(r.width),
                    h: Math.round(r.height),
                    right: Math.round(r.right),
                };
            };
            const conv = inspectCmp('[data-pane-kind="conversation"] imp-composer');
            const detail = inspectCmp('[data-pane-kind="node-detail"] imp-composer');
            const convMetaSelect = Boolean(document.querySelector('[data-pane-kind="conversation"] .w-conv-composer-wrap .imp-cmp-actions .w-conv-composer-meta select'));
            return { conv, detail, convMetaSelect };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if w3["conv"] and w3["detail"] and w3["conv"]["isRich"] and w3["detail"]["isRich"]:
        break
    await asyncio.sleep(0.15)

assert w3["conv"] and w3["conv"]["isRich"] and w3["conv"]["hasEditor"] and not w3["conv"]["hasTextarea"], f"conversation composer not rich: {w3}"
assert w3["conv"]["hasMore"] and w3["conv"]["hasFmt"] and w3["conv"]["hasSend"] and w3["convMetaSelect"], f"conversation rich controls/meta missing: {w3}"
assert w3["detail"] and w3["detail"]["isRich"] and w3["detail"]["hasEditor"] and not w3["detail"]["hasTextarea"], f"node-detail composer not rich: {w3}"
assert w3["detail"]["hasMore"] and w3["detail"]["hasFmt"] and w3["detail"]["hasSend"], f"node-detail rich controls missing: {w3}"

# Send a rich markdown message via conversation composer and verify bold rendering.
await call("Runtime.evaluate", {
    "expression": """(() => {
        const cmp = document.querySelector('[data-pane-kind="conversation"] imp-composer');
        const ed = cmp.querySelector('[data-cmp-editor="1"]');
        ed.focus();
        cmp.value = '**Rich4526** check';
        ed.dispatchEvent(new Event('input', { bubbles: true }));
        cmp.querySelector('[data-composer-send="1"]').click();
    })()"""
})
for _ in range(30):
    sent = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const conv = document.querySelector('[data-pane-kind="conversation"]');
            const cmp = conv?.querySelector('imp-composer');
            const feed = conv?.querySelector('imp-feed.w-conv-feed');
            const feedItem = feed?.querySelector('.imp-feed-item');
            const strongs = Array.from(conv?.querySelectorAll('.w-conv-msg-body strong') || []).map(el => el.textContent);
            return {
                cmpVal: cmp?.value || '',
                strongs,
                hasFeed: Boolean(feed),
                hasBespokeList: Boolean(conv?.querySelector('.w-list')),
                hasAvatar: Boolean(feedItem?.querySelector('.imp-feed-avatar')),
                hasAuthor: Boolean(feedItem?.querySelector('.imp-feed-author')),
                hasRole: Boolean(feedItem?.querySelector('.imp-feed-role')),
                hasTime: Boolean(feedItem?.querySelector('.imp-feed-time')),
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if "Rich4526" in sent["strongs"]:
        break
    await asyncio.sleep(0.15)
assert "Rich4526" in sent["strongs"] and sent["cmpVal"] == "", f"conversation rich send failed: {sent}"
assert sent["hasFeed"] and not sent["hasBespokeList"], f"conversation did not use <imp-feed>: {sent}"
assert sent["hasAvatar"] and sent["hasAuthor"] and sent["hasRole"] and sent["hasTime"], f"feed item meta missing: {sent}"

# 2. Desktop 1440x900: Agents window (w5) -> agent-detail steer composer must be rich-text.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w5' })"})
for _ in range(40):
    ag = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const wa = document.querySelector('[data-widget="agent-manager"] [data-agent-id="worker-a"]');
            const det = document.querySelector('[data-pane-kind="agent-detail"]');
            if (wa && !det?.innerText?.includes('worker-a')) {
                wa.querySelector('.imp-row-trigger')?.click();
            }
            const cmp = det?.querySelector('imp-composer');
            const ed = cmp?.querySelector('[data-cmp-editor="1"]');
            const ta = cmp?.querySelector('textarea');
            return {
                ready: Boolean(cmp && det?.innerText?.includes('worker-a')),
                isRich: Boolean(cmp && cmp.classList.contains('is-rich')),
                hasEditor: Boolean(ed && ed.isContentEditable),
                hasTextarea: Boolean(ta),
                hasMore: Boolean(cmp?.querySelector('[data-cmp-act="more"]')),
                hasFmt: Boolean(cmp?.querySelector('[data-cmp-act="fmt"]')),
                hasSend: Boolean(cmp?.querySelector('[data-composer-send="1"]')),
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if ag["ready"] and ag["isRich"]:
        break
    await asyncio.sleep(0.15)
assert ag["ready"] and ag["isRich"] and ag["hasEditor"] and not ag["hasTextarea"], f"agent-detail composer not rich: {ag}"
assert ag["hasMore"] and ag["hasFmt"] and ag["hasSend"], f"agent-detail rich controls missing: {ag}"

# 3. Mobile 443x511 (post-086103 exact viewport): conversation & agent-detail rich composers fit cleanly without horizontal overflow.
await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' })"})
await asyncio.sleep(0.25)
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-pane', target: 'p7' })"})
for _ in range(30):
    mob_conv = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const conv = document.querySelector('#stage [data-pane-kind="conversation"]');
            const mainEl = document.querySelector('.app > main');
            const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer');
            const feed = conv?.querySelector('imp-feed.w-conv-feed');
            const r = cmp ? cmp.getBoundingClientRect() : null;
            const fr = feed ? feed.getBoundingClientRect() : null;
            return {
                isRich: Boolean(cmp && cmp.classList.contains('is-rich')),
                hasFeed: Boolean(feed),
                hasBespokeList: Boolean(conv?.querySelector('.w-list')),
                feedItemCount: feed ? feed.querySelectorAll('.imp-feed-item').length : 0,
                feedRight: fr ? Math.round(fr.right) : 0,
                hasEditor: Boolean(cmp?.querySelector('[data-cmp-editor="1"]')),
                hasTextarea: Boolean(cmp?.querySelector('textarea')),
                w: r ? Math.round(r.width) : 0,
                h: r ? Math.round(r.height) : 0,
                right: r ? Math.round(r.right) : 0,
                mainPadBottom: mainEl ? parseFloat(getComputedStyle(mainEl).paddingBottom) : 0,
                cmpBottomGap: r ? Math.round(window.innerHeight - r.bottom) : -1,
                scrollW: document.documentElement.scrollWidth,
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if mob_conv["w"] > 0:
        break
    await asyncio.sleep(0.1)
assert mob_conv["isRich"] and mob_conv["hasEditor"] and not mob_conv["hasTextarea"], mob_conv
assert mob_conv["hasFeed"] and not mob_conv["hasBespokeList"] and mob_conv["feedItemCount"] >= 1, mob_conv
assert mob_conv["h"] >= 36 and mob_conv["h"] <= 46 and mob_conv["right"] <= 443 and mob_conv["feedRight"] <= 443 and mob_conv["scrollW"] <= 443, mob_conv
assert mob_conv["mainPadBottom"] >= 50.0 and mob_conv["cmpBottomGap"] >= 10, mob_conv

await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w5' })"})
await asyncio.sleep(0.3)
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-pane', target: 'p13' })"})
for _ in range(40):
    ag_mob = (await call("Runtime.evaluate", {
        "expression": """(() => {
            const mainEl = document.querySelector('.app > main');
            const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer');
            const r = cmp ? cmp.getBoundingClientRect() : null;
            return {
                padB: mainEl ? parseFloat(getComputedStyle(mainEl).paddingBottom) : 0,
                hasRich: Boolean(cmp && cmp.classList.contains('is-rich')),
                cmpBottomGap: r ? Math.round(window.innerHeight - r.bottom) : -1,
                scrollW: document.documentElement.scrollWidth,
            };
        })()""",
        "returnByValue": True,
    }))["result"]["value"]
    if ag_mob["hasRich"] and ag_mob["padB"] >= 50.0:
        break
    await asyncio.sleep(0.15)
assert ag_mob["hasRich"] and ag_mob["padB"] >= 50.0 and ag_mob["cmpBottomGap"] >= 10 and ag_mob["scrollW"] <= 443, ag_mob

import base64, os
shots_dir = os.environ.get("IMP_TASK4534_SHOTS_DIR") or os.environ.get("IMP_TASK4526_SHOTS_DIR")
if shots_dir:
    os.makedirs(shots_dir, exist_ok=True)
    await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#toast, .imp-toast, .toast, [data-toast]').forEach(el => el.remove())"})
    async def save_shot(name):
        data = (await call("Page.captureScreenshot", {"format": "png"}))["data"]
        with open(os.path.join(shots_dir, f"{name}.png"), "wb") as f:
            f.write(base64.b64decode(data))
    for theme in ("light", "dark"):
        await call("Runtime.evaluate", {"expression": f"window.IMP.setTheme('{theme}')"})
        await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
        await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
        await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' }); window.TMUX_RUN_CMD({ cmd: 'select-pane', target: 'p7' });"})
        await asyncio.sleep(0.3)
        await save_shot(f"mobile_443x511_conv_{theme}")
        await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
        await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
        await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' })"})
        await asyncio.sleep(0.3)
        await save_shot(f"desktop_1440x900_impromptu_{theme}")
        await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w5' })"})
        await asyncio.sleep(0.3)
        await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"agent-manager\"] [data-agent-id=\"worker-a\"] .imp-row-trigger')?.click()"})
        await asyncio.sleep(0.25)
        await save_shot(f"desktop_1440x900_agents_{theme}")
    await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('light')"})

console_errs = (await call("Runtime.evaluate", {"expression": "window.__t4526ConsoleErrs || []", "returnByValue": True}))["result"]["value"]
assert console_errs == [], f"Unexpected console errors: {console_errs}"
"###;
    run_seeded_cdp(py).await;
}
