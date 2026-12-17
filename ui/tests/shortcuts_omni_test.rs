//! TOML `[ui.shortcuts]`, TypeScript shortcut dispatcher, and floating `W['omni']` CDP tests.

use crate::common::*;

#[tokio::test]
async fn shortcuts_toml_override_window_cycling_and_mobile_command_palette() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        "[ui.shortcuts]\ntoggle_omni = \"Mod+p\"\nnext_window = \"Mod+]\"\nprev_window = \"Mod+[\"\nfocus_tmux_cmd = \"Mod+;\"\ndismiss = \"Escape\"\n",
    )
    .unwrap();

    let u = Ui::start_seeded(
        "shortcuts_cdp.db",
        |s, _| {
            put_node(
                s,
                "lead",
                "project-impromptu",
                json!({"kind": "project", "title": "Impromptu", "status": "active", "summary": "Workspace"}),
            );
            put_node(
                s,
                "lead",
                "work-1",
                json!({"kind": "task", "title": "Verify shortcuts", "status": "open"}),
            );
        },
        move |c| c.with_config_path(&cfg_p),
    )
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["shortcuts"]["toggle_omni"], json!("Mod+p"));
    assert_eq!(st["shortcuts"]["next_window"], json!("Mod+]"));

    let py = r#"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1280,900", f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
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
                page = next(t for t in targets if t.get("type") == "page" and t.get("url", "").startswith("http"))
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

                async def send_key(key, code, modifiers=0, vk=None):
                    vkey = vk if vk is not None else (ord(key.upper()) if len(key) == 1 else 27)
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})

                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ href: location.href, ready: document.readyState, omni: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, btn: document.querySelectorAll('[data-widget=\"omni-btn\"]').length, activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '', sc: window.IMP_SHORTCUTS?.get() || null }))()",
                        "returnByValue": True,
                    })
                    v = r["result"]["value"]
                    if v["activeWin"] == "w7" and v["btn"] >= 1 and v["sc"] and v["sc"]["toggle_omni"] == "Mod+p":
                        break
                    await asyncio.sleep(0.15)
                assert v["sc"] is not None and v["omni"] == 0 and v["sc"]["toggle_omni"] == "Mod+p" and v["sc"]["toggle_feedback"] == "Mod+Shift+f", (v, errs)

                # Mod+Shift+f with developer mode disabled must not open feedback modal and shows a clear toast.
                await send_key("F", "KeyF", modifiers=10, vk=70)
                for _ in range(20):
                    r_fb0 = await call("Runtime.evaluate", {"expression": "(() => ({ open: Boolean(document.querySelector('[data-fb-modal=\"1\"]:not([hidden])')), toast: document.querySelector('#floatingLayer [data-widget-kind=\"toast\"]')?.textContent || '' }))()", "returnByValue": True})
                    if "Developer Mode" in r_fb0["result"]["value"]["toast"]:
                        break
                    await asyncio.sleep(0.1)
                assert r_fb0["result"]["value"]["open"] is False and "Developer Mode" in r_fb0["result"]["value"]["toast"], r_fb0

                # Overridden Mod+p opens floating W['omni'], whereas default Mod+Shift+p does not.
                await send_key("P", "KeyP", modifiers=10, vk=80)
                await asyncio.sleep(0.15)
                r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
                assert r["result"]["value"] == 0, "default Mod+Shift+p opened omni despite TOML override to Mod+p"

                await send_key("p", "KeyP", modifiers=2)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "(() => ({ omni: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, focused: document.activeElement === document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea') }))()", "returnByValue": True})
                    if r["result"]["value"]["omni"] == 1 and r["result"]["value"]["focused"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"]["omni"] == 1 and r["result"]["value"]["focused"], r

                # Desktop (1280x800): centered middle/upper-center palette with downward menu inside viewport.
                await call("Runtime.evaluate", {"expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.value = '>'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()", "returnByValue": True})
                desk_geom = None
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const o = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni')?.getBoundingClientRect(); const m = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu'); const mr = m && !m.hidden ? m.getBoundingClientRect() : null; return o && mr && mr.height > 10 ? { o: { left: o.left, right: o.right, top: o.top, bottom: o.bottom, width: o.width, height: o.height }, m: { top: mr.top, bottom: mr.bottom, height: mr.height } } : null; })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        desk_geom = r["result"]["value"]
                        break
                    await asyncio.sleep(0.1)
                assert desk_geom is not None, "Desktop omni menu did not open for '>'"
                do, dm = desk_geom["o"], desk_geom["m"]
                assert abs((do["left"] + do["right"]) / 2.0 - 640.0) < 20.0, f"Desktop omni not horizontally centered: {desk_geom}"
                assert 100.0 <= do["top"] <= 360.0 and do["bottom"] <= 460.0, f"Desktop omni not centered vertically in middle/upper-center: {desk_geom}"
                assert dm["top"] >= do["bottom"] and dm["bottom"] <= 800.0, f"Desktop omni menu must drop downward inside viewport: {desk_geom}"

                await send_key("Escape", "Escape", modifiers=0, vk=27)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
                    if r["result"]["value"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 0, "Escape did not dismiss omni"

                # Window cycling (Mod+] / Mod+[) from w7 -> w8 -> w2 and back -> w8 -> w7.
                await send_key("]", "BracketRight", modifiers=2, vk=221)
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = window.IMP_TMUX_STATE?.()?.state; const sess = st?.sessions?.find(s => s.id === st.active_session) || st?.sessions?.[0]; return { tab: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '', stage: document.getElementById('stage')?.dataset.renderedWinId || '', stateWin: sess?.active_window || '' }; })()", "returnByValue": True})
                    rv = r["result"]["value"]
                    if rv["tab"] == "w8" and rv["stage"] == "w8" and rv["stateWin"] == "w8":
                        break
                    await asyncio.sleep(0.1)
                assert rv["tab"] == "w8" and rv["stage"] == "w8" and rv["stateWin"] == "w8", f"Mod+] did not advance from w7 to w8: {r}"

                await send_key("]", "BracketRight", modifiers=2, vk=221)
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = window.IMP_TMUX_STATE?.()?.state; const sess = st?.sessions?.find(s => s.id === st.active_session) || st?.sessions?.[0]; return { tab: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '', stage: document.getElementById('stage')?.dataset.renderedWinId || '', stateWin: sess?.active_window || '' }; })()", "returnByValue": True})
                    rv = r["result"]["value"]
                    if rv["tab"] == "w2" and rv["stage"] == "w2" and rv["stateWin"] == "w2":
                        break
                    await asyncio.sleep(0.1)
                assert rv["tab"] == "w2" and rv["stage"] == "w2" and rv["stateWin"] == "w2", f"Mod+] did not wrap from w8 to w2: {r}"

                await send_key("[", "BracketLeft", modifiers=2, vk=219)
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = window.IMP_TMUX_STATE?.()?.state; const sess = st?.sessions?.find(s => s.id === st.active_session) || st?.sessions?.[0]; return { tab: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '', stage: document.getElementById('stage')?.dataset.renderedWinId || '', stateWin: sess?.active_window || '' }; })()", "returnByValue": True})
                    rv = r["result"]["value"]
                    if rv["tab"] == "w8" and rv["stage"] == "w8" and rv["stateWin"] == "w8":
                        break
                    await asyncio.sleep(0.1)
                assert rv["tab"] == "w8" and rv["stage"] == "w8" and rv["stateWin"] == "w8", f"Mod+[ did not wrap back to w8: {r}"

                await send_key("[", "BracketLeft", modifiers=2, vk=219)
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = window.IMP_TMUX_STATE?.()?.state; const sess = st?.sessions?.find(s => s.id === st.active_session) || st?.sessions?.[0]; return { tab: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '', stage: document.getElementById('stage')?.dataset.renderedWinId || '', stateWin: sess?.active_window || '' }; })()", "returnByValue": True})
                    rv = r["result"]["value"]
                    if rv["tab"] == "w7" and rv["stage"] == "w7" and rv["stateWin"] == "w7":
                        break
                    await asyncio.sleep(0.1)
                assert rv["tab"] == "w7" and rv["stage"] == "w7" and rv["stateWin"] == "w7", f"Mod+[ did not return from w8 to w7: {r}"

                await send_key(";", "Semicolon", modifiers=2, vk=186)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); return { open: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, focused: document.activeElement === ta, val: ta?.value || '' }; })()", "returnByValue": True})
                    if r["result"]["value"]["open"] == 1 and r["result"]["value"]["focused"] and r["result"]["value"]["val"].startswith(":"):
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"]["open"] == 1 and r["result"]["value"]["focused"] and r["result"]["value"]["val"].startswith(":"), f"Mod+; did not open Command Palette in tmux ':' mode: {r}"
                before_panes = (await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage .pane').length", "returnByValue": True}))["result"]["value"]
                await call("Runtime.evaluate", {"expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.value = ': split-window -h'; ta.dispatchEvent(new Event('input', {bubbles:true})); ta.dispatchEvent(new KeyboardEvent('keydown', {key:'Enter', bubbles:true})); })()", "returnByValue": True})
                for _ in range(25):
                    r_split = await call("Runtime.evaluate", {"expression": "(() => ({ panes: document.querySelectorAll('#stage .pane').length, open: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length }))()", "returnByValue": True})
                    if r_split["result"]["value"]["panes"] == before_panes + 1 and r_split["result"]["value"]["open"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert r_split["result"]["value"]["panes"] == before_panes + 1 and r_split["result"]["value"]["open"] == 0, f"Command Palette ': split-window -h' failed: {r_split}"

                # Live shortcut update rebinds hotkey & omni-btn hint immediately.
                await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS.set({ toggle_omni: 'Mod+o' })", "returnByValue": True})
                btn_hint = (await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"omni-btn\"] .w-shortcut-kbd')?.textContent || ''", "returnByValue": True}))["result"]["value"]
                assert "O" in btn_hint.upper(), btn_hint
                await send_key("o", "KeyO", modifiers=2)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
                    if r["result"]["value"] == 1:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 1, "Updated Mod+o did not open omni"
                await send_key("Escape", "Escape", modifiers=0, vk=27)

                # Edit [ui.shortcuts].toggle_omni in Settings (W['settings']) via Mod+, and verify live rebind without reload.
                await send_key(",", "Comma", modifiers=2, vk=188)
                for _ in range(25):
                    r = await call("Runtime.evaluate", {"expression": "(() => ({ omni: document.querySelectorAll('[data-config-field=\"ui.shortcuts.toggle_omni\"]').length, fb: document.querySelectorAll('[data-config-field=\"ui.shortcuts.toggle_feedback\"]').length }))()", "returnByValue": True})
                    if r["result"]["value"]["omni"] == 1 and r["result"]["value"]["fb"] == 1:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["omni"] == 1 and r["result"]["value"]["fb"] == 1, f"Settings did not render [ui.shortcuts] fields: {r}"
                await call("Runtime.evaluate", {
                    "expression": "(() => { const inp = document.querySelector('[data-config-field=\"ui.shortcuts.toggle_omni\"]'); inp.value = 'Mod+j'; inp.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-action=\"settings-save\"]')?.click(); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {"expression": "(() => ({ okBanner: document.querySelector('[data-settings-banner=\"ok\"]')?.textContent || '', sc: window.IMP_SHORTCUTS?.get() || null }))()", "returnByValue": True})
                    if r["result"]["value"]["okBanner"] and r["result"]["value"]["sc"] and r["result"]["value"]["sc"]["toggle_omni"] == "Mod+j":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["sc"]["toggle_omni"] == "Mod+j", r
                has_back = (await call("Runtime.evaluate", {"expression": "document.querySelectorAll('[data-action=\"settings-back\"]').length", "returnByValue": True}))["result"]["value"]
                assert has_back == 0, "Redundant Back to Workspace button should be removed"
                await send_key(",", "Comma", modifiers=2, vk=188)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length", "returnByValue": True})
                    if r["result"]["value"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 0, "Mod+, did not return to workspace from Settings"

                await send_key("j", "KeyJ", modifiers=2)
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length", "returnByValue": True})
                    if r["result"]["value"] == 1:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 1, "Settings-saved Mod+j did not open omni live"
                await send_key("Escape", "Escape", modifiers=0, vk=27)

                # Mobile (390x844): persistent bottom omnibox is docked at bottom with menu hidden by default,
                # omni-btn visible in 1-row header (chrome <= 104px), opens upward command menu, command run dismisses menu.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                mob = None
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const rb = (el) => {
                                if (!el) return null;
                                const b = el.getBoundingClientRect();
                                return { top: b.top, bottom: b.bottom, left: b.left, right: b.right, width: b.width, height: b.height };
                            };
                            const hdr = document.querySelector('header');
                            const hdrRow = document.querySelector('.w-header-actions');
                            const btn = document.querySelector('[data-widget="omni-btn"]');
                            const winBar = document.querySelector('header [data-widget-kind="window-bar"] .w-window-bar');
                            const stage = document.getElementById('stage');
                            return {
                                omni: document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length,
                                mobileOmni: document.querySelectorAll('#floatingLayer [data-mobile-omni="1"]').length,
                                menuOpen: document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-menu:not([hidden])').length,
                                panes: document.querySelectorAll('#stage .pane').length,
                                docScrollW: document.documentElement.scrollWidth,
                                innerW: window.innerWidth,
                                hdrRect: rb(hdr),
                                hdrActionsScrollW: hdrRow ? hdrRow.scrollWidth : 0,
                                hdrActionsClientW: hdrRow ? hdrRow.clientWidth : 0,
                                omniBtnCount: document.querySelectorAll('[data-widget="omni-btn"]').length,
                                omniBtnRect: rb(btn),
                                winBarRect: rb(winBar),
                                stageRect: rb(stage),
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    mob = r["result"]["value"]
                    if mob["omniBtnCount"] == 1 and mob["omniBtnRect"] is not None and mob["mobileOmni"] == 1 and mob["menuOpen"] == 0 and mob["panes"] >= 1:
                        break
                    await asyncio.sleep(0.05)
                assert mob["mobileOmni"] == 1 and mob["menuOpen"] == 0 and mob["panes"] >= 1, mob
                assert mob["omniBtnCount"] == 1 and mob["omniBtnRect"] is not None, mob
                ob = mob["omniBtnRect"]
                hr = mob["hdrRect"]
                assert ob["width"] >= 28 and ob["height"] >= 28, f"omni-btn too small on mobile: {mob}"
                assert ob["left"] >= 0 and ob["right"] <= 390 and ob["top"] >= 0 and ob["bottom"] <= hr["bottom"] + 1, f"omni-btn clipped or outside header on mobile: {mob}"
                assert hr["height"] <= 48, f"mobile header wrapped past 1 row (>48px): {mob}"
                wb_h = mob["winBarRect"]["height"] if mob["winBarRect"] else 0
                assert hr["height"] + wb_h <= 104, f"mobile top chrome exceeds 104px budget: {mob}"
                assert mob["docScrollW"] <= mob["innerW"] + 1, f"mobile horizontal overflow: {mob}"
                assert mob["hdrActionsScrollW"] <= mob["hdrActionsClientW"] + 1, f"header actions overflowed on mobile: {mob}"
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"omni-btn\"]')?.click()", "returnByValue": True})
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu:not([hidden])').length", "returnByValue": True})
                    if r["result"]["value"] == 1:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 1, "mobile omni-btn did not open bottom omni menu"
                # Mobile (390x844): remains bottom-docked with upward menu so soft keyboard doesn't occlude results.
                await call("Runtime.evaluate", {"expression": "(() => { const cmp = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer'); const inp = cmp?.querySelector('[data-cmp-editor=\"1\"], textarea'); if (cmp && inp) { cmp.value = '>'; inp.dispatchEvent(new Event('input', {bubbles:true})); } })()", "returnByValue": True})
                mob_geom = None
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => { const o = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni')?.getBoundingClientRect(); const m = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu'); const mr = m && !m.hidden ? m.getBoundingClientRect() : null; return o && mr && mr.height > 10 ? { o: { top: o.top, bottom: o.bottom }, m: { top: mr.top, bottom: mr.bottom } } : null; })()",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        mob_geom = r["result"]["value"]
                        break
                    await asyncio.sleep(0.1)
                assert mob_geom is not None, "Mobile omni menu did not open for '>'"
                assert mob_geom["o"]["bottom"] >= 700.0, f"Mobile omni must remain bottom-docked: {mob_geom}"
                assert mob_geom["m"]["bottom"] <= mob_geom["o"]["top"] and mob_geom["m"]["top"] >= 0.0, f"Mobile omni menu must open upward above palette: {mob_geom}"

                await call("Runtime.evaluate", {"expression": "(() => { const cmp = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer'); const inp = cmp?.querySelector('[data-cmp-editor=\"1\"], textarea'); if (cmp && inp) { cmp.value = '>Impromptu'; inp.dispatchEvent(new Event('input', {bubbles:true})); } })()", "returnByValue": True})
                await asyncio.sleep(0.08)
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                for _ in range(25):
                    r = await call("Runtime.evaluate", {"expression": "(() => ({ menuOpen: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu:not([hidden])').length, activeWin: document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || '' }))()", "returnByValue": True})
                    if r["result"]["value"]["menuOpen"] == 0 and r["result"]["value"]["activeWin"] == "w3":
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]["menuOpen"] == 0 and r["result"]["value"]["activeWin"] == "w3", r

                # task-4413 regression: Command Palette trigger keeps the 'command' (⌘) SVG icon before, during, and after tap (never swaps to 'search') across 1440x900 & 443x511 Light/Dark.
                for vw, vh, is_mob in [(1440, 900, False), (443, 511, True)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2 if is_mob else 1, "mobile": is_mob})
                    for theme in ("light", "dark"):
                        await call("Runtime.evaluate", {"expression": f"window.IMP.setTheme({json.dumps(theme)})", "returnByValue": True})
                        await asyncio.sleep(0.1)
                        read_omni_icon = """(() => {
                            const btn = document.querySelector('header button.w-omni-btn');
                            const icon = btn?.querySelector('.w-omni-btn-icon');
                            const svg = icon?.querySelector('svg');
                            const paths = svg ? Array.from(svg.querySelectorAll('path')).map(p => p.getAttribute('d') || '') : [];
                            const lbl = btn?.querySelector('.w-omni-btn-label');
                            const mob = document.querySelector('#floatingLayer [data-mobile-omni="1"]');
                            return {
                                hasBtn: Boolean(btn),
                                title: btn?.title || '',
                                labelText: lbl?.textContent?.trim() || '',
                                labelDisplay: lbl ? getComputedStyle(lbl).display : 'none',
                                searchEnhanced: icon?.dataset.searchEnhanced || '',
                                paths,
                                omniOpen: mob
                                    ? (mob.querySelector('.w-omni-menu:not([hidden])') ? 1 : 0)
                                    : document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length,
                            };
                        })()"""
                        before = (await call("Runtime.evaluate", {"expression": read_omni_icon, "returnByValue": True}))["result"]["value"]
                        assert before["hasBtn"] and before["searchEnhanced"] == "", (vw, theme, before)
                        assert any("M15 6v12" in d for d in before["paths"]), f"Expected command icon before tap ({vw}/{theme}): {before}"
                        assert not any("M11 19a8 8" in d for d in before["paths"]), f"Unexpected search icon before tap ({vw}/{theme}): {before}"
                        assert before["title"].startswith("Command Palette"), (vw, theme, before)
                        if is_mob:
                            assert before["labelDisplay"] == "none", (vw, theme, before)
                        else:
                            assert before["labelText"] == "Command" and before["labelDisplay"] != "none", (vw, theme, before)

                        await call("Runtime.evaluate", {"expression": "document.querySelector('header button.w-omni-btn')?.click(); window.TMUX_RERENDER?.();", "returnByValue": True})
                        for _ in range(20):
                            opened = (await call("Runtime.evaluate", {"expression": read_omni_icon, "returnByValue": True}))["result"]["value"]
                            if opened["omniOpen"] == 1:
                                break
                            await asyncio.sleep(0.08)
                        assert opened["omniOpen"] == 1 and opened["searchEnhanced"] == "", (vw, theme, opened)
                        assert opened["paths"] == before["paths"], f"Command icon changed when tapped ({vw}/{theme}): before={before} opened={opened}"

                        await send_key("Escape", "Escape", modifiers=0, vk=27)
                        for _ in range(20):
                            closed = (await call("Runtime.evaluate", {"expression": read_omni_icon, "returnByValue": True}))["result"]["value"]
                            if closed["omniOpen"] == 0:
                                break
                            await asyncio.sleep(0.08)
                        assert closed["omniOpen"] == 0 and closed["paths"] == before["paths"], f"Command icon changed after close ({vw}/{theme}): before={before} closed={closed}"

                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP shortcuts test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn shortcuts_toml_config_defaults_validation_and_state_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        "[ui.shortcuts]\ntoggle_omni = \"Ctrl+Shift+P\"\nopen_settings = \"Alt+s\"\n",
    )
    .unwrap();

    assert_eq!(impromptu_ui::ShortcutsConfig::default().toggle_omni, "Mod+Shift+p");
    assert_eq!(impromptu_ui::ShortcutsConfig::default().toggle_feedback, "Mod+Shift+f");

    let loaded = impromptu_ui::load_ui_shortcuts(Some(&cfg_p)).unwrap();
    assert_eq!(loaded.toggle_omni, "Ctrl+Shift+p");
    assert_eq!(loaded.toggle_feedback, "Mod+Shift+f");
    assert_eq!(loaded.open_settings, "Alt+s");
    assert_eq!(loaded.dismiss, "Escape");
    assert!(impromptu_ui::validate_shortcuts(&loaded).is_ok());

    let dup =
        impromptu_ui::ShortcutsConfig { open_settings: "Mod+Shift+p".into(), ..Default::default() };
    assert!(impromptu_ui::validate_shortcuts(&dup).is_err());

    let u = Ui::start_cfg("shortcuts.db", move |c| c.with_config_path(&cfg_p)).await;
    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["shortcuts"]["toggle_omni"], json!("Ctrl+Shift+p"));
    assert_eq!(st["shortcuts"]["toggle_feedback"], json!("Mod+Shift+f"));
    assert_eq!(st["shortcuts"]["open_settings"], json!("Alt+s"));
    assert_eq!(st["shortcuts"]["focus_tmux_cmd"], json!("Mod+;"));
    assert_eq!(st["shortcuts"]["dismiss"], json!("Escape"));

    let cfg_get = u.req("GET", "/api/config", None, 200).await;
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["toggle_omni"], json!("Ctrl+Shift+p"));
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["toggle_feedback"], json!("Mod+Shift+f"));
    assert_eq!(cfg_get["config"]["ui"]["shortcuts"]["next_window"], json!("Mod+]"));

    let bad_sc = u
        .req(
            "POST",
            "/api/config",
            Some(&json!({"config":{"ui":{"shortcuts":{"toggle_omni":"BadMod+k"}}}}).to_string()),
            400,
        )
        .await;
    assert!(bad_sc["error"].as_str().unwrap_or("").contains("invalid modifier"));

    let dup_sc = u
        .req(
            "POST",
            "/api/config",
            Some(&json!({"config":{"ui":{"shortcuts":{"toggle_omni":"Mod+Shift+p","open_settings":"Mod+Shift+p"}}}}).to_string()),
            400,
        )
        .await;
    assert!(dup_sc["error"].as_str().unwrap_or("").contains("duplicate"));

    u.end().await;
}

#[tokio::test]
async fn mobile_390x844_omni_and_hot_reload_widgets_bundle_cdp() {
    let manifest_fe = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets");
    let use_real_fe = manifest_fe.join("dist/models_widget.js").is_file();

    let u = Ui::start_cfg("mobile_omni_hr.db", move |mut c| {
        if use_real_fe {
            c.hot_reload = true;
            c.frontend_dir = Some(manifest_fe.clone());
        }
        c
    })
    .await;

    let widgets_resp = u.http("GET", "/widgets.js", &[], None).await;
    let widgets_js = widgets_resp.body();
    assert!(
        widgets_js.contains("W['omni-btn']") && widgets_js.contains("/widgets/models/obs_widget.js"),
        "widgets.js missing models_widget lazy bridge or omni-btn"
    );

    let _has_node_ws = cdp_node_has_websocket();
    if cdp_chrome_bin().is_some() && _has_node_ws {
        let js = r#"
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const [url] = process.argv.slice(1);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
(async () => {
  const tmpRoot = process.env.SWARM_TMP_ROOT || path.join('/tmp', 'swarm-' + process.getuid());
  fs.mkdirSync(tmpRoot, { recursive: true });
  const tmp = fs.mkdtempSync(path.join(tmpRoot, 'imp-omni-cdp-'));
  const chrome = spawn('/usr/bin/google-chrome', [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--window-size=390,844',
    `--user-data-dir=${tmp}`, '--remote-debugging-port=0', url,
  ], { stdio: 'ignore' });
  let ws = null;
  try {
    let wsUrl = null;
    for (let i = 0; i < 40; i++) {
      await sleep(150);
      try {
        const port = fs.readFileSync(path.join(tmp, 'DevToolsActivePort'), 'utf8').split(/\r?\n/)[0].trim();
        const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
        const page = targets.find((t) => t.type === 'page' && (t.url || '').includes('127.0.0.1')) || targets.find((t) => t.type === 'page');
        if (page) { wsUrl = page.webSocketDebuggerUrl; break; }
      } catch {}
    }
    if (!wsUrl) throw new Error('Chrome DevToolsActivePort not ready');
    ws = new WebSocket(wsUrl);
    await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
    let mid = 0;
    const pending = new Map();
    const errs = [];
    ws.onmessage = (ev) => {
      const msg = JSON.parse(ev.data);
      if (msg.method === 'Runtime.exceptionThrown') errs.push(msg.params);
      if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
    };
    const call = (method, params = {}) => new Promise((res, rej) => {
      const id = ++mid;
      pending.set(id, (msg) => msg.error ? rej(msg.error) : res(msg.result || {}));
      ws.send(JSON.stringify({ id, method, params }));
    });
    const evalJs = async (expression) => (await call('Runtime.evaluate', { expression, returnByValue: true })).result.value;

    await call('Runtime.enable');
    await call('Page.enable');
    await call('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });

    let snap = null;
    for (let i = 0; i < 40; i++) {
      snap = await evalJs(`(() => {
        const rb = (el) => {
          if (!el) return null;
          const b = el.getBoundingClientRect();
          return { top: b.top, bottom: b.bottom, left: b.left, right: b.right, width: b.width, height: b.height };
        };
        const hdr = document.querySelector('header');
        const hdrRow = document.querySelector('.w-header-actions');
        const btn = document.querySelector('[data-widget="omni-btn"]');
        const winBar = document.querySelector('header [data-widget-kind="window-bar"] .w-window-bar');
        return {
          ready: Boolean(hdr && hdrRow && btn && winBar && window.IMP_SHORTCUTS),
          docScrollW: document.documentElement.scrollWidth,
          innerW: window.innerWidth,
          hdrRect: rb(hdr),
          hdrActionsScrollW: hdrRow ? hdrRow.scrollWidth : 0,
          hdrActionsClientW: hdrRow ? hdrRow.clientWidth : 0,
          omniBtnCount: document.querySelectorAll('[data-widget="omni-btn"]').length,
          omniBtnRect: rb(btn),
          winBarRect: rb(winBar),
        };
      })()`);
      if (snap && snap.ready) break;
      if (errs.length) break;
      await sleep(150);
    }
    if (errs.length) throw new Error('JS exceptions: ' + JSON.stringify(errs));
    if (!snap || !snap.ready) throw new Error('Mobile UI not ready: ' + JSON.stringify(snap));
    if (snap.omniBtnCount !== 1 || !snap.omniBtnRect) throw new Error('Missing omni-btn: ' + JSON.stringify(snap));
    const ob = snap.omniBtnRect;
    const hr = snap.hdrRect;
    if (ob.width < 28 || ob.height < 28) throw new Error('omni-btn too small: ' + JSON.stringify(snap));
    if (ob.left < 0 || ob.right > 390 || ob.top < 0 || ob.bottom > hr.bottom + 1) {
      throw new Error('omni-btn clipped or outside header: ' + JSON.stringify(snap));
    }
    if (hr.height > 48) throw new Error('mobile header exceeded 1 row (>48px): ' + JSON.stringify(snap));
    if (hr.height + snap.winBarRect.height > 104) {
      throw new Error('mobile top chrome exceeded 104px: ' + JSON.stringify(snap));
    }
    if (snap.docScrollW > snap.innerW + 1) throw new Error('mobile horizontal overflow: ' + JSON.stringify(snap));
    if (snap.hdrActionsScrollW > snap.hdrActionsClientW + 1) {
      throw new Error('header actions overflowed on mobile: ' + JSON.stringify(snap));
    }

    await evalJs(`document.querySelector('[data-widget="omni-btn"]')?.click()`);
    let opened = null;
    for (let i = 0; i < 20; i++) {
      opened = await evalJs(`(() => {
        const o = document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni');
        const inp = o?.querySelector('imp-composer [data-cmp-editor="1"], imp-composer textarea');
        const menu = o?.querySelector('.w-omni-menu:not([hidden])');
        if (!o || !inp || !menu) return null;
        const r = o.getBoundingClientRect();
        return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height };
      })()`);
      if (opened) break;
      await sleep(100);
    }
    if (!opened || opened.left < 0 || opened.right > 390 || opened.bottom > 844) {
      throw new Error('mobile omni failed to open inside 390x844: ' + JSON.stringify(opened));
    }
    await evalJs(`(() => {
      const cmp = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer');
      const inp = cmp?.querySelector('[data-cmp-editor="1"], textarea');
      if (cmp && inp) {
        inp.focus();
        cmp.value = '>Impromptu';
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      }
    })()`);
    await sleep(80);
    await call('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    await call('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    let switched = null;
    for (let i = 0; i < 25; i++) {
      switched = await evalJs(`(() => ({
        mobileOmni: document.querySelectorAll('#floatingLayer [data-mobile-omni="1"]').length,
        menuOpen: document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-menu:not([hidden])').length,
        activeWin: document.querySelector('header [data-widget-kind="window-bar"] .w-win-tab.active')?.dataset.windowId || '',
      }))()`);
      if (switched && switched.mobileOmni === 1 && switched.menuOpen === 0 && switched.activeWin === 'w3') break;
      await sleep(150);
    }
    if (!switched || switched.mobileOmni !== 1 || switched.menuOpen !== 0 || switched.activeWin !== 'w3') {
      throw new Error('mobile omni command did not navigate & dismiss menu: ' + JSON.stringify(switched));
    }
    if (errs.length) throw new Error('JS exceptions after interaction: ' + JSON.stringify(errs));
  } finally {
    if (ws) ws.close();
    chrome.kill('SIGKILL');
    await sleep(100);
    try { fs.rmSync(tmp, { recursive: true, force: true }); } catch {}
  }
})();
"#;
        let url = format!("http://{}/", u.addr);
        let out = tokio::process::Command::new("node")
            .arg("-e")
            .arg(js)
            .arg(&url)
            .output()
            .await
            .expect("run node cdp test");
        assert!(
            out.status.success(),
            "Node CDP mobile omnibox test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn command_palette_api_config_commands_and_llm_fallback_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        "[ui.commands.open_models]\ntitle = \"Open Models\"\nsubtitle = \"Jump to Models window\"\nkind = \"open_window\"\ntarget = \"Models\"\naliases = [\"models\"]\n",
    )
    .unwrap();

    let u = Ui::start_seeded(
        "cmd_palette_cdp.db",
        |s, _| {
            upsert_agent(s, "lead", "lead", None, Some(json!({ "model": "gemini-2.5-pro" })), None);
            put_node(
                s,
                "lead",
                "work-42",
                json!({"kind": "task", "title": "Review palette design", "status": "open"}),
            );
        },
        move |c| c.with_config_path(&cfg_p),
    )
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(
        st["commands"]["open_models"]["title"],
        json!("Open Models"),
        "commands={:?}, keys={:?}",
        st["commands"],
        st.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>())
    );
    assert_eq!(st["commands"]["open_models"]["kind"], json!("open_window"));

    let widgets_resp = u.http("GET", "/widgets.js", &[], None).await;
    let widgets_js = widgets_resp.body();
    assert!(
        widgets_js.contains("IMP_COMMANDS") && widgets_js.contains("IMP_COMMAND_PALETTE_CORE"),
        "widgets.js missing extracted command_palette API"
    );

    let _has_node_ws = cdp_node_has_websocket();
    if cdp_chrome_bin().is_some() && _has_node_ws {
        let js = r#"
const fs = require('fs');
const path = require('path');
const { spawn } = require('child_process');

const [url] = process.argv.slice(1);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
(async () => {
  const tmpRoot = process.env.SWARM_TMP_ROOT || path.join('/tmp', 'swarm-' + process.getuid());
  fs.mkdirSync(tmpRoot, { recursive: true });
  const tmp = fs.mkdtempSync(path.join(tmpRoot, 'imp-cmd-palette-cdp-'));
  const chrome = spawn('/usr/bin/google-chrome', [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--window-size=1280,800',
    `--user-data-dir=${tmp}`, '--remote-debugging-port=0', url,
  ], { stdio: 'ignore' });
  let ws = null;
  try {
    let wsUrl = null;
    for (let i = 0; i < 40; i++) {
      await sleep(150);
      try {
        const port = fs.readFileSync(path.join(tmp, 'DevToolsActivePort'), 'utf8').split(/\r?\n/)[0].trim();
        const targets = await (await fetch(`http://127.0.0.1:${port}/json`)).json();
        const page = targets.find((t) => t.type === 'page' && (t.url || '').includes('127.0.0.1')) || targets.find((t) => t.type === 'page');
        if (page) { wsUrl = page.webSocketDebuggerUrl; break; }
      } catch {}
    }
    if (!wsUrl) throw new Error('Chrome DevToolsActivePort not ready');
    ws = new WebSocket(wsUrl);
    await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
    let mid = 0;
    const pending = new Map();
    const errs = [];
    ws.onmessage = (ev) => {
      const msg = JSON.parse(ev.data);
      if (msg.method === 'Runtime.exceptionThrown') errs.push(msg.params);
      if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
    };
    const call = (method, params = {}) => new Promise((res, rej) => {
      const id = ++mid;
      pending.set(id, (msg) => msg.error ? rej(msg.error) : res(msg.result || {}));
      ws.send(JSON.stringify({ id, method, params }));
    });
    const evalJs = async (expression) => {
      const r = await call('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true });
      if (r.exceptionDetails) throw new Error('JS exception: ' + JSON.stringify(r.exceptionDetails));
      return r.result ? r.result.value : undefined;
    };

    await call('Runtime.enable');
    await call('Page.enable');
    await call('Emulation.setDeviceMetricsOverride', { width: 1280, height: 800, deviceScaleFactor: 1, mobile: false });

    let ready = false;
    for (let i = 0; i < 40; i++) {
      ready = await evalJs(`(() => Boolean(window.IMP_COMMANDS && window.IMP && window.IMP.commands === window.IMP_COMMANDS && window.IMP.state()?.commands?.open_models))()`);
      if (ready) break;
      await sleep(150);
    }
    if (!ready) throw new Error('IMP_COMMANDS or st.commands not ready; errs=' + JSON.stringify(errs));

    // 1. Register custom command & provider via window.IMP_COMMANDS and verify 0ms autocomplete + execution.
    await evalJs(`(() => {
      window.__helloRan = 0;
      window.__unregHello = window.IMP_COMMANDS.registerCommand({
        id: 'custom.hello',
        kind: 'cmd',
        title: 'Hello Palette',
        subtitle: 'Test registered command',
        aliases: ['hello'],
        run: () => { window.__helloRan += 1; return true; },
      });
      window.__unregProv = window.IMP_COMMANDS.registerProvider({
        id: 'custom.provider',
        provide: (q) => q.includes('prov') ? [{
          id: 'prov.item',
          kind: 'cmd',
          title: 'Provider Ping',
          subtitle: 'Dynamic item',
          run: () => true,
        }] : [],
      });
    })()`);

    const provIds = await evalJs(`(async () => (await window.IMP_COMMANDS.listCommands('prov')).map(c => c.id))()`);
    if (!Array.isArray(provIds) || !provIds.includes('prov.item')) {
      throw new Error('custom provider missing from listCommands: ' + JSON.stringify(provIds));
    }

    await evalJs(`window.IMP_COMMANDS.open()`);
    for (let i = 0; i < 20; i++) {
      if (await evalJs(`Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea'))`)) break;
      await sleep(100);
    }

    const syncIds = await evalJs(`(() => {
      const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
      ta.value = 'Hello Palette';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const ids = Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item')).map(e => e.dataset.omniId);
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      return ids;
    })()`);
    if (!syncIds || syncIds[0] !== 'custom.hello') {
      throw new Error('0ms custom.hello command did not rank first: ' + JSON.stringify(syncIds));
    }
    for (let i = 0; i < 20; i++) {
      if (await evalJs(`window.__helloRan === 1 && document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length === 0`)) break;
      await sleep(100);
    }
    if ((await evalJs(`window.__helloRan`)) !== 1) {
      throw new Error('custom.hello did not execute');
    }

    // 2. Declarative [ui.commands.open_models] executes and switches window to Models.
    await evalJs(`window.IMP_COMMANDS.open()`);
    for (let i = 0; i < 20; i++) {
      if (await evalJs(`Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea'))`)) break;
      await sleep(100);
    }
    const cfgIds = await evalJs(`(() => {
      const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
      ta.value = '/open_models';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const ids = Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item')).map(e => e.dataset.omniId);
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      return ids;
    })()`);
    if (!cfgIds || cfgIds[0] !== 'cfg:open_models') {
      throw new Error('cfg:open_models missing: ' + JSON.stringify(cfgIds));
    }
    let switchedModels = '';
    for (let i = 0; i < 20; i++) {
      switchedModels = await evalJs(`document.querySelector('header [data-widget-kind="window-bar"] .w-win-tab.active')?.textContent || ''`);
      const closed = await evalJs(`document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length === 0`);
      if (switchedModels.includes('Models') && closed) break;
      await sleep(100);
    }
    if (!switchedModels.includes('Models')) {
      throw new Error('cfg:open_models did not switch to Models: ' + switchedModels);
    }

    // 3. Unrecognized natural-language input shows LLM fallback as primary row and routes to /api/reply.
    await evalJs(`window.IMP_COMMANDS.open()`);
    for (let i = 0; i < 20; i++) {
      if (await evalJs(`Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea'))`)) break;
      await sleep(100);
    }
    const fbInfo = await evalJs(`(() => {
      const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
      ta.value = 'why are models throttled right now?';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const first = document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-item.active');
      return first ? {
        id: first.dataset.omniId,
        kind: first.querySelector('.w-omni-kind')?.textContent,
        title: first.querySelector('.w-omni-title')?.textContent,
        sub: first.querySelector('.w-omni-sub')?.textContent,
      } : null;
    })()`);
    if (!fbInfo || fbInfo.id !== 'llm:fallback' || fbInfo.kind !== 'llm') {
      throw new Error('LLM fallback row not active first item: ' + JSON.stringify(fbInfo));
    }
    if (process.env.IMP_PALETTE_SCREENSHOT) {
      const shot = await call('Page.captureScreenshot', { format: 'png' });
      fs.writeFileSync(process.env.IMP_PALETTE_SCREENSHOT, Buffer.from(shot.data, 'base64'));
    }
    await evalJs(`(() => {
      const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
    })()`);
    for (let i = 0; i < 25; i++) {
      if ((await evalJs(`document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length`)) === 0) break;
      await sleep(100);
    }
    if ((await evalJs(`document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length`)) !== 0) {
      throw new Error('palette did not close after LLM fallback submission');
    }

    // 3b. Verify LLM fallback message was tagged into Slack #omni and renders with replies (task-4525).
    const omniSlack = await evalJs(`(async () => {
      let msg = null;
      let hasOmniTag = false;
      for (let i = 0; i < 25; i++) {
        await window.IMP.refresh();
        const st = window.IMP.state();
        msg = (st.conversation || []).find(m => (m.body || '').includes('why are models throttled right now?'));
        hasOmniTag = Boolean(msg && (st.node_tags || []).some(nt => nt.node_id === msg.id && nt.tag === 'omni'));
        if (msg && hasOmniTag) break;
        await new Promise(r => setTimeout(r, 100));
      }
      if (!msg || !hasOmniTag) return { msgId: msg?.id || null, hasOmniTag };
      await window.IMP.api('/api/node', {
        body: { kind: 'message', body: { text: 'Investigating model throttling now.', reply_to: msg.id, author: 'lead' } },
        skipStateRefresh: true,
      });
      await window.IMP.refresh();
      const channelsTab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => /channels/i.test(b.textContent || ''));
      if (channelsTab) channelsTab.click();
      let omniChBtn = null;
      for (let i = 0; i < 20; i++) {
        omniChBtn = document.querySelector('[data-channel-list] [data-channel-tag="omni"]');
        if (omniChBtn) break;
        await new Promise(r => setTimeout(r, 100));
      }
      if (omniChBtn) omniChBtn.click();
      let omniPost = null;
      for (let i = 0; i < 20; i++) {
        omniPost = document.querySelector('[data-post-id="' + msg.id + '"]');
        if (omniPost) break;
        await new Promise(r => setTimeout(r, 100));
      }
      const postText = omniPost ? (omniPost.textContent || '') : '';
      const hasReplyPill = Boolean(omniPost && omniPost.querySelector('.imp-feed-reply-btn') && /1 reply/i.test(postText));
      const modelsTab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => /models/i.test(b.textContent || ''));
      if (modelsTab) modelsTab.click();
      await new Promise(r => setTimeout(r, 150));
      return {
        msgId: msg.id,
        hasOmniTag,
        hasOmniChannel: Boolean(omniChBtn),
        hasOmniPost: Boolean(omniPost && postText.includes('why are models throttled right now?')),
        hasReplyPill,
      };
    })()`);
    if (!omniSlack || !omniSlack.hasOmniTag || !omniSlack.hasOmniChannel || !omniSlack.hasOmniPost || !omniSlack.hasReplyPill) {
      throw new Error('Command Palette LLM fallback did not route visibly into Slack #omni: ' + JSON.stringify(omniSlack));
    }

    // 4. Custom onFallback intercepts runFallback cleanly.
    const customFb = await evalJs(`(async () => {
      let captured = null;
      const unreg = window.IMP_COMMANDS.onFallback((ctx) => {
        captured = ctx;
        return true;
      });
      const ok = await window.IMP_COMMANDS.runFallback('custom fallback probe');
      unreg();
      window.__unregHello();
      window.__unregProv();
      return { ok, prompt: captured?.prompt, target: captured?.target, model: captured?.uiContext?.selectedModel };
    })()`);
    if (!customFb || !customFb.ok || customFb.prompt !== 'custom fallback probe') {
      throw new Error('custom onFallback failed: ' + JSON.stringify(customFb));
    }

    // 5. Wave 1 & Wave 6: Command Palette opens & closes client-side in 0ms, sets dialog ARIA + index 0 + Window ranking + Escape focus restore.
    const zeroMsPalette = await evalJs(`(async () => {
      const netCmds = [];
      const origFetch = window.fetch;
      window.fetch = (input, init) => {
        const u = typeof input === 'string' ? input : (input?.url || '');
        if (u.includes('/tmux/api/cmd')) netCmds.push(String(init?.body || ''));
        return origFetch(input, init);
      };
      try {
        const btn = document.querySelector('[data-widget-kind="omni-btn"] button');
        if (!btn) return { err: 'missing omni-btn' };
        btn.focus();
        btn.click();
        await Promise.resolve();
        const dlg = document.querySelector('#floatingLayer [data-widget-kind="omni"] [data-omni-backdrop]');
        const items = Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item'));
        const firstKind = items[0]?.querySelector('.w-omni-kind')?.textContent || '';
        const firstActive = items[0]?.classList.contains('active') || false;
        const taOpen = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea');
        const focusedNow = !!taOpen && document.activeElement === taOpen;
        taOpen.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => setTimeout(r, 90));
        const restoredFocus =
          document.activeElement === btn ||
          Boolean(document.activeElement?.closest('[data-widget-kind="omni-btn"]'));
        const countAfterClose = document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length;
        return {
          opened: !!taOpen,
          focusedNow,
          role: dlg?.getAttribute('role'),
          ariaModal: dlg?.getAttribute('aria-modal'),
          firstKind,
          firstActive,
          restoredFocus,
          countAfterClose,
          floatingNetCalls: netCmds.filter((b) => b.includes('display-floating') || b.includes('close-floating')).length,
        };
      } finally {
        window.fetch = origFetch;
      }
    })()`);
    if (
      !zeroMsPalette ||
      !zeroMsPalette.opened ||
      !zeroMsPalette.focusedNow ||
      zeroMsPalette.role !== 'dialog' ||
      zeroMsPalette.ariaModal !== 'true' ||
      !zeroMsPalette.firstActive ||
      zeroMsPalette.firstKind === 'cmd' ||
      !zeroMsPalette.restoredFocus ||
      zeroMsPalette.countAfterClose !== 0 ||
      zeroMsPalette.floatingNetCalls !== 0
    ) {
      throw new Error('0ms client-side Command Palette check failed: ' + JSON.stringify(zeroMsPalette));
    }

    // 7. Wave 4D checks: Palette grouping/icons/preset dedup/node-id strip, 1024x768 Discussion >= 200px, and 443x511 >= 3 list cards above fold.
    await evalJs(`(async () => {
      for (let i = 1; i <= 4; i++) {
        await window.IMP.api('/api/node', {
          body: { id: 'node-1796222387082-' + i, kind: 'task', title: 'Wave 4D Task ' + i, body: { status: 'open' } },
          skipStateRefresh: true,
        });
      }
      for (let i = 1; i <= 3; i++) {
        await window.IMP.api('/api/reply', {
          body: { body: 'Discussion message ' + i, to: ['default'] },
          skipStateRefresh: true,
        });
      }
      await window.IMP.refresh();
    })()`);

    await evalJs(`window.IMP_COMMANDS.open()`);
    for (let i = 0; i < 20; i++) {
      if (await evalJs(`Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-group'))`)) break;
      await sleep(100);
    }
    const palW4d = await evalJs(`(() => {
      const root = document.querySelector('#floatingLayer [data-widget-kind="omni"]');
      const ta = root.querySelector('imp-composer textarea');
      const groups0 = Array.from(root.querySelectorAll('.w-omni-group')).map(e => e.textContent);
      const icons0 = root.querySelectorAll('.w-omni-item .w-omni-ico svg').length;
      ta.value = 'Impromptu';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const impIds = Array.from(root.querySelectorAll('.w-omni-item')).map(e => e.dataset.omniId);
      ta.value = 'Wave 4D Task';
      ta.dispatchEvent(new Event('input', { bubbles: true }));
      const nodeTexts = Array.from(root.querySelectorAll('.w-omni-item')).map(e => e.textContent || '');
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', code: 'Escape', bubbles: true, cancelable: true }));
      return { groups0, icons0, impIds, nodeTexts };
    })()`);
    if (!palW4d.groups0.includes('Workspaces') || palW4d.icons0 < 1) {
      throw new Error('Wave 4D palette groups/icons missing: ' + JSON.stringify(palW4d));
    }
    if (palW4d.impIds.includes('view:preset:impromptu')) {
      throw new Error('Wave 4D preset duplicate not removed: ' + JSON.stringify(palW4d.impIds));
    }
    if (palW4d.nodeTexts.some(t => /node-1796222387082/.test(t))) {
      throw new Error('Wave 4D raw node-<timestamp> leaked in palette: ' + JSON.stringify(palW4d.nodeTexts));
    }

    await call('Emulation.setDeviceMetricsOverride', { width: 1024, height: 768, deviceScaleFactor: 1, mobile: false });
    await evalJs(`window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'Impromptu' })`);
    await sleep(350);
    const fold1024 = await evalJs(`(() => {
      const conv = document.querySelector('#stage .pane[data-pane-kind="conversation"]');
      const list = conv?.querySelector('.w-conv-feed, imp-feed, .w-list');
      const inlineMeta = Boolean(conv?.querySelector('.w-conv-composer-wrap .imp-cmp-actions .w-conv-composer-meta select'));
      return { convListH: list ? Math.round(list.getBoundingClientRect().height) : 0, inlineMeta };
    })()`);
    if (fold1024.convListH < 200 || !fold1024.inlineMeta) {
      throw new Error('Wave 4D 1024x768 Discussion >= 200px or inline meta failed: ' + JSON.stringify(fold1024));
    }

    await call('Emulation.setDeviceMetricsOverride', { width: 443, height: 511, deviceScaleFactor: 2, mobile: true });
    await sleep(350);
    const fold443 = await evalJs(`(() => {
      const nodesPane = document.querySelector('#stage .pane[data-pane-kind="nodes"]');
      const rows = Array.from(nodesPane?.querySelectorAll('.w-list imp-row') || []);
      const rowRects = rows.map(r => {
        const rc = r.getBoundingClientRect();
        return { h: Math.round(rc.height), top: Math.round(rc.top), bot: Math.round(rc.bottom), hidden: r.hidden, txt: (r.textContent || '').trim() };
      });
      const visibleAboveFold = rowRects.filter(rc => !rc.hidden && rc.h > 0 && rc.top >= 0 && rc.bot <= 511).length;
      const cmp = nodesPane?.querySelector('imp-composer');
      const hasToggle = Boolean(nodesPane?.querySelector('[data-action="toggle-new-node"]'));
      const detBtn = nodesPane?.querySelector('button[data-action="open-detail-pane"]');
      const detRc = detBtn ? detBtn.getBoundingClientRect() : null;
      const detHidden = !detBtn || getComputedStyle(detBtn).display === 'none' || detRc.height === 0;
      const leakedIds = rowRects.filter(rc => rc.txt.includes('#…') || /\\bnode-\\d{8,}/.test(rc.txt)).map(rc => rc.txt);
      return { visibleAboveFold, cmpHidden: Boolean(cmp?.hidden), hasToggle, detHidden, leakedIds, rowCount: rows.length, rowRects: rowRects.slice(0, 6) };
    })()`);
    if (fold443.visibleAboveFold < 3 || !fold443.cmpHidden || !fold443.hasToggle || !fold443.detHidden || fold443.leakedIds.length > 0) {
      throw new Error('Wave 4D 443x511 density/detail-hide/id-strip failed: ' + JSON.stringify(fold443));
    }

    if (errs.length) throw new Error('Unexpected JS exceptions: ' + JSON.stringify(errs));
  } finally {
    if (ws) ws.close();
    chrome.kill('SIGKILL');
    await sleep(100);
    try { fs.rmSync(tmp, { recursive: true, force: true }); } catch {}
  }
})();
"#;
        let out = tokio::process::Command::new("node")
            .arg("-e")
            .arg(js)
            .arg(format!("http://{}/", u.addr))
            .output()
            .await
            .expect("spawn node command palette cdp test");
        assert!(
            out.status.success(),
            "Node CDP command palette test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let st = u.req("GET", "/api/state", None, 200).await;
        let msgs = st["conversation"].as_array().expect("conversation messages array");
        let found_msg = msgs.iter().find(|m| {
            let body = m["body"].as_str().unwrap_or("");
            body.contains("why are models throttled right now?")
                && body.contains("[ui_context:")
                && body.contains("window=Models")
                && body.contains("pane=models")
                && m["to"] == json!(["agent:lead"])
        });
        let msg = found_msg.unwrap_or_else(|| {
            panic!("LLM fallback message not persisted in /api/state conversation: {st}")
        });
        let msg_id = msg["id"].as_str().expect("fallback message id");
        let node_tags = st["node_tags"].as_array().expect("node_tags array");
        assert!(
            node_tags.iter().any(|nt| nt["node_id"] == msg_id && nt["tag"] == "omni"),
            "LLM fallback message {msg_id} missing `omni` channel tag in node_tags: {node_tags:?}"
        );
    } else {
        let reply_body = json!({
            "body": "why are models throttled right now?\n\n[ui_context: window=Models, pane=models]",
            "to": ["agent:lead"],
        })
        .to_string();
        u.req("POST", "/api/reply", Some(&reply_body), 201).await;
        let st = u.req("GET", "/api/state", None, 200).await;
        let msgs = st["conversation"].as_array().expect("conversation messages array");
        assert!(
            msgs.iter().any(|m| m["body"]
                .as_str()
                .unwrap_or("")
                .contains("why are models throttled right now?")),
            "LLM fallback message missing in /api/state conversation: {st}"
        );
    }

    u.end().await;
}

#[tokio::test]
async fn palette_enter_dismisses_across_empty_cmd_and_ask_agent_cdp() {
    // Part A: 0-agent server -> empty Enter, Go click, ArrowDown+Enter, /refresh Enter, AND no-agent guard!
    let u0 = Ui::start_cfg("palette_enter_no_agent.db", |mut c| {
        c.poll_ms = 20;
        c
    })
    .await;
    let url0 = format!("http://{}/", u0.addr);
    let shot_dir = std::env::var("IMP_PALETTE_SCREENSHOT_DIR").unwrap_or_default();
    let py0 = r##"
import asyncio, base64, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, shot_dir = sys.argv[1:3]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(80):
            try:
                with open(f"{udir}/DevToolsActivePort", "r") as f:
                    port = int(f.read().splitlines()[0].strip())
                break
            except Exception:
                time.sleep(0.1)
        assert port
        page_ws = None
        for _ in range(50):
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                for t in targets:
                    if t.get("type") == "page":
                        page_ws = t["webSocketDebuggerUrl"]
                        break
                if page_ws:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        assert page_ws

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
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                async def send_key(key, code, modifiers=0, vk=None):
                    vkey = vk if vk is not None else (ord(key.upper()) if len(key) == 1 else 13)
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": modifiers, "key": key, "code": code, "windowsVirtualKeyCode": vkey})

                async def save_shot(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(res["data"]))

                async def open_omni():
                    await call("Runtime.evaluate", {"expression": "document.querySelector('header button.w-omni-btn')?.click()", "returnByValue": True})
                    for _ in range(30):
                        v = (await call("Runtime.evaluate", {
                            "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer [data-cmp-editor=\"1\"], #floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); return { open: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, focused: Boolean(ta && document.activeElement === ta), menuOpen: Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu:not([hidden])')) }; })()",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if v["open"] == 1 and v["focused"] and v["menuOpen"]:
                            return v
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"Omni did not open & focus: {v}")

                async def wait_omni_closed(label, max_secs=1.5):
                    steps = int(max_secs / 0.05)
                    for _ in range(steps):
                        c = (await call("Runtime.evaluate", {
                            "expression": "(() => ({ menuOpen: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"] .w-omni-menu:not([hidden])').length, backdrop: document.querySelectorAll('#floatingLayer .w-omni-backdrop').length }))()",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if c["menuOpen"] == 0 and c["backdrop"] == 0:
                            return
                        await asyncio.sleep(0.05)
                    raise AssertionError(f"Command Palette failed to dismiss ({label}): {c}")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})

                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('header button.w-omni-btn') && window.IMP_TMUX_STATE?.())",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready

                # 1. Mobile 443x511 Light: Empty Command Palette + Enter dismisses cleanly without switching windows.
                await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('light')", "returnByValue": True})
                await asyncio.sleep(0.1)
                win_before = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                await open_omni()
                await save_shot("palette_mobile_light_before.png")
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                await wait_omni_closed("443x511 light empty Enter")
                win_after = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('header [data-widget-kind=\"window-bar\"] .w-win-tab.active')?.dataset.windowId || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert win_after == win_before, f"Empty Enter unexpectedly switched window {win_before} -> {win_after}"
                await save_shot("palette_mobile_light_after.png")

                # 2. Mobile 443x511 Dark: Open -> Enter dismisses; Go button on empty input also dismisses.
                await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('dark')", "returnByValue": True})
                await asyncio.sleep(0.1)
                await open_omni()
                await save_shot("palette_mobile_dark_before.png")
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                await wait_omni_closed("443x511 dark empty Enter")
                await save_shot("palette_mobile_dark_after.png")

                # Empty Go button click dismisses too.
                await open_omni()
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] [data-composer-send]')?.click()",
                    "returnByValue": True,
                })
                await wait_omni_closed("443x511 Go button empty click")

                # 3. ArrowDown on empty palette -> Enter runs navigated quick action AND dismisses.
                await open_omni()
                await send_key("ArrowDown", "ArrowDown", modifiers=0, vk=40)
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                await wait_omni_closed("443x511 ArrowDown + Enter")

                # 4. Slash command `/refresh` + Enter dismisses cleanly.
                await open_omni()
                await call("Runtime.evaluate", {
                    "expression": "(() => { const cmp = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer'); const inp = cmp?.querySelector('[data-cmp-editor=\"1\"], textarea'); if (cmp && inp) { cmp.value = '/refresh'; inp.dispatchEvent(new Event('input', {bubbles:true})); } })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                await wait_omni_closed("443x511 /refresh Enter")

                # 5. No-agent guard: when agents=[], ask-agent stays open and shows Open Agent Manager banner.
                await open_omni()
                await call("Runtime.evaluate", {
                    "expression": "(() => { const cmp = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer'); const inp = cmp?.querySelector('[data-cmp-editor=\"1\"], textarea'); if (cmp && inp) { cmp.value = 'hello no agents'; inp.dispatchEvent(new Event('input', {bubbles:true})); } })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                await send_key("Enter", "Enter", modifiers=0, vk=13)
                await asyncio.sleep(0.15)
                guard = (await call("Runtime.evaluate", {
                    "expression": "(() => { const b = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .imp-banner'); return { omni: document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"]').length, warnVisible: Boolean(b && !b.parentElement?.hidden && (b.textContent || '').includes('No active agent')) }; })()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert guard["omni"] == 1 and guard["warnVisible"], f"No-agent guard must stay open with warning banner: {guard}"

                assert not errs, f"Unexpected JS errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out0) = run_cdp_python_script(py0, &[&url0, &shot_dir]).await else {
        u0.end().await;
        return;
    };
    u0.end().await;
    assert!(
        out0.status.success(),
        "Command Palette Enter dismissal CDP test (0-agent) failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out0.stdout),
        String::from_utf8_lossy(&out0.stderr)
    );

    // Part B: With active agent -> slow /api/reply (600ms) still dismisses Command Palette immediately on Enter (< 350ms)!
    let u1 = Ui::start_cfg("palette_enter_ask_agent.db", |mut c| {
        c.poll_ms = 20;
        c
    })
    .await;
    upsert_agent(&u1.store, "lead", "lead", None, None, Some(json!({ "model": "sonnet" })));
    let url1 = format!("http://{}/", u1.addr);
    let py1 = r##"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(80):
            try:
                with open(f"{udir}/DevToolsActivePort", "r") as f:
                    port = int(f.read().splitlines()[0].strip())
                break
            except Exception:
                time.sleep(0.1)
        assert port
        page_ws = None
        for _ in range(50):
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                for t in targets:
                    if t.get("type") == "page":
                        page_ws = t["webSocketDebuggerUrl"]
                        break
                if page_ws:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        assert page_ws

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
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('header button.w-omni-btn') && (window.IMP.state().agents || []).length > 0)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready

                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const origFetch = window.fetch.bind(window);
                        window.__replyResolved = false;
                        window.fetch = async (input, init) => {
                            const urlStr = typeof input === 'string' ? input : (input?.url || '');
                            if (urlStr.includes('/api/reply')) {
                                await new Promise(r => setTimeout(r, 600));
                                const res = await origFetch(input, init);
                                window.__replyResolved = true;
                                return res;
                            }
                            return origFetch(input, init);
                        };
                        document.querySelector('header button.w-omni-btn')?.click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(30):
                    focused = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea') === document.activeElement)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if focused:
                        break
                    await asyncio.sleep(0.08)
                assert focused
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.value = 'summarize active alerts'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})

                for _ in range(7):
                    c = (await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('#floatingLayer [data-widget-kind=\"omni\"], #floatingLayer .w-omni-backdrop').length",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if c == 0:
                        break
                    await asyncio.sleep(0.05)
                assert c == 0, "Command Palette did not dismiss immediately on slow ask-agent Enter"
                still_pending = (await call("Runtime.evaluate", {"expression": "window.__replyResolved === false", "returnByValue": True}))["result"]["value"]
                assert still_pending, "Expected palette to dismiss before slow /api/reply resolved"
                for _ in range(30):
                    if (await call("Runtime.evaluate", {"expression": "window.__replyResolved === true", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)

                # Docked (!isFloating) omni pane: submit once via Enter, then confirm menu still opens on subsequent input.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('header button.w-omni-btn')?.click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    if (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'))", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.05)
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea'); ta.value = '/split omni'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                for _ in range(30):
                    docked = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('#stage .w-omni imp-composer textarea'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if docked:
                        break
                    await asyncio.sleep(0.08)
                assert docked, "Docked omni pane did not mount after /split omni"
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#stage .w-omni imp-composer textarea'); ta.focus(); ta.value = '/refresh'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 0, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13})
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": "(() => { const ta = document.querySelector('#stage .w-omni imp-composer textarea'); ta.focus(); ta.value = '/refresh'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.1)
                docked_menu_ok = (await call("Runtime.evaluate", {
                    "expression": "Boolean(document.querySelector('#stage .w-omni .w-omni-menu:not([hidden]) button'))",
                    "returnByValue": True,
                }))["result"]["value"]
                assert docked_menu_ok, "Docked (!isFloating) omni menu stopped opening after 1 submit"
                assert not errs, f"Unexpected JS errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;
    let Some(out1) = run_cdp_python_script(py1, &[&url1]).await else {
        u1.end().await;
        return;
    };
    u1.end().await;
    assert!(
        out1.status.success(),
        "Command Palette Enter dismissal CDP test (ask-agent) failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out1.stdout),
        String::from_utf8_lossy(&out1.stderr)
    );
}

#[tokio::test]
async fn omnibox_plugin_decoupling_sources_toggle_noise_and_persistence_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let plugs_root = dir.path().join("plugs");
    let acme_dir = plugs_root.join("acme_notes");
    std::fs::create_dir_all(&acme_dir).unwrap();
    let script_path = acme_dir.join("acme.sh");
    std::fs::write(
        &script_path,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"acme_notes","commands":[{"id":"acme.create","title":"Create Acme Note","subtitle":"Custom OOP plugin action","kind":"insert_mention","target":"@acme:new","aliases":["acme","/acme"]}],"objects":[{"id":"note-1","title":"Acme Architecture Note","subtitle":"Saved team note","mention":"@acme:arch","action_kind":"insert_mention","keywords":["acme","architecture"]}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    )
    .unwrap();
    let zebra_dir = plugs_root.join("zebra_notes");
    std::fs::create_dir_all(&zebra_dir).unwrap();
    let zebra_script = zebra_dir.join("zebra.sh");
    std::fs::write(
        &zebra_script,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -n "$id" ] || continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"zebra_notes","commands":[{"id":"zebra.secret","title":"Zebra Hidden Command","kind":"insert_mention","target":"@zebra:cmd","default_enabled":false}],"objects":[{"id":"zebra-1","title":"Zebra Design Note","subtitle":"Post-skills OOP note","prefix":"@","mention":"@zebra:design","action_kind":"insert_mention","keywords":["zebra","design"]}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
  esac
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&zebra_script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        acme_dir.join("plugin.toml"),
        "name = \"acme_notes\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./acme.sh\"]\nhandshake = true\n[capabilities]\nallow = [\"widgets\"]\n",
    )
    .unwrap();
    std::fs::write(
        zebra_dir.join("plugin.toml"),
        "name = \"zebra_notes\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"./zebra.sh\"]\nhandshake = true\n[capabilities]\nallow = [\"widgets\"]\n",
    )
    .unwrap();

    let skills_root = dir.path().join("skills");
    let skill_dir = skills_root.join("omega-review");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: omega-review\ndescription: Custom omega review skill\n---\nBody\n",
    )
    .unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[feedback]\ndeveloper_mode = true\n\n[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.acme_notes]\nallow = [\"widgets\"]\n\n[plugins.zebra_notes]\nallow = [\"widgets\"]\n\n[skills]\npaths = [\"{}\"]\n",
            acme_dir.display(),
            zebra_dir.display(),
            skills_root.display(),
        ),
    )
    .unwrap();

    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let repo_root = std::fs::canonicalize(manifest_dir.parent().unwrap())
        .expect("canonicalize workspace root for builtin plugin manifests");
    let builtin_roots = vec![
        repo_root.join("plugins/skills"),
        repo_root.join("plugins/models"),
        repo_root.join("plugins/feedback"),
    ];

    let u = Ui::start_seeded(
        "omnibox_sources_cdp.db",
        |s, _| {
            put_node(
                s,
                "lead",
                "project-impromptu",
                json!({"kind": "project", "title": "Impromptu", "status": "active"}),
            );
            s.node_add_tags(&impromptu_store::Caller::new("lead"), "project-impromptu", vec!["mytag".into()], None).unwrap();
        },
        move |c| {
            c.with_config_path(&cfg_path)
                .with_builtin_plugin_roots(builtin_roots.clone())
        },
    )
    .await;

    // 1. /api/state projects plugin_objects + plugin-tagged commands from built-in and OOP plugins.
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(6);
    let st = loop {
        let snap = u.req("GET", "/api/state", None, 200).await;
        if snap["commands"].get("acme.create").is_some()
            && snap["commands"].get("zebra.secret").is_some()
            && snap["plugin_objects"]
                .as_array()
                .is_some_and(|a| {
                    a.iter().any(|o| o["plugin"] == "acme_notes")
                        && a.iter().any(|o| o["plugin"] == "zebra_notes")
                })
        {
            break snap;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for OOP acme_notes/zebra_notes omnibox descriptors in /api/state: {snap}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let cmds = st["commands"].as_object().expect("/api/state.commands object");
    assert!(cmds.contains_key("skills.browse"), "expected skills.browse in /api/state.commands: {cmds:?}");
    assert!(cmds.contains_key("models.switch"), "expected models.switch in /api/state.commands: {cmds:?}");
    assert!(cmds.contains_key("feedback.report"), "expected feedback.report in /api/state.commands: {cmds:?}");
    assert!(cmds.contains_key("acme.create"), "expected OOP acme.create in /api/state.commands: {cmds:?}");
    assert_eq!(cmds["acme.create"]["plugin"], json!("acme_notes"));

    let objs = st["plugin_objects"].as_array().expect("/api/state.plugin_objects array");
    assert!(
        objs.iter().any(|o| o["plugin"] == "skills" && o["title"] == "omega-review"),
        "expected skills plugin_object for omega-review, got {objs:?}"
    );
    assert!(
        objs.iter().any(|o| o["plugin"] == "acme_notes" && o["title"] == "Acme Architecture Note"),
        "expected OOP acme_notes plugin_object, got {objs:?}"
    );

    let py = r##"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1280,900", f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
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
                page = next(t for t in targets if t.get("type") == "page" and t.get("url", "").startswith("http"))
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

                async def eval_js(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    return r.get("result", {}).get("value")

                async def wait_for(expr, label):
                    for _ in range(40):
                        try:
                            val = await eval_js(expr)
                        except AssertionError as exc:
                            err_txt = str(exc)
                            if "-32000" not in err_txt or not any(
                                s in err_txt
                                for s in (
                                    "Inspected target navigated or closed",
                                    "Execution context was destroyed",
                                    "Cannot find context",
                                )
                            ):
                                raise
                            val = None
                        if val:
                            return val
                        await asyncio.sleep(0.1)
                    raise AssertionError(f"timed out waiting for {label}; errs={errs}")

                async def send_key(key, code, vk=27):
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})

                await wait_for("""(() => Boolean(window.IMP_COMMANDS?.sources && document.querySelector('[data-widget="omni-btn"]')))()""", "IMP_COMMANDS.sources ready")

                # 1. Verify noise controls via API: tmux commands only appear on ':', panes/tags default off.
                unprefixed_split = await eval_js("""window.IMP_COMMANDS.listCommands('split-window').then(arr => arr.map(x => x.id))""")
                assert not any(x.startswith('tmux:') for x in unprefixed_split), f"tmux commands leaked into unprefixed query: {unprefixed_split}"
                prefixed_split = await eval_js("""window.IMP_COMMANDS.listCommands(':split-window').then(arr => arr.map(x => x.id))""")
                assert any(x.startswith('tmux:') for x in prefixed_split), f"tmux commands missing for ':' query: {prefixed_split}"

                sources = await eval_js("""window.IMP_COMMANDS.sources.listSources()""")
                src_map = {s["id"]: s for s in sources}
                assert src_map["builtin:panes"]["enabled"] is False, src_map["builtin:panes"]
                assert src_map["builtin:tags"]["enabled"] is False, src_map["builtin:tags"]
                assert src_map["plugin:acme_notes:commands"]["enabled"] is True, src_map
                assert src_map["plugin:acme_notes:objects:note-1"]["enabled"] is True, src_map
                assert src_map["plugin:skills:commands"]["enabled"] is True, src_map
                # P1 #2/#3: zebra_notes (sorting after skills) is not starved, and default_enabled=false command stays off.
                assert src_map["plugin:zebra_notes:commands"]["enabled"] is False, src_map["plugin:zebra_notes:commands"]
                assert src_map["plugin:zebra_notes:objects:zebra-1"]["enabled"] is True, src_map
                zebra_objs = await eval_js("""window.IMP_COMMANDS.listCommands('@Zebra').then(arr => arr.map(x => x.id))""")
                assert "plugin-obj:zebra_notes:zebra-1:zebra-1" in zebra_objs, zebra_objs
                zebra_hidden_cmds = await eval_js("""window.IMP_COMMANDS.listCommands('Zebra Hidden').then(arr => arr.map(x => x.id))""")
                assert "plugin-cmd:zebra.secret" not in zebra_hidden_cmds, zebra_hidden_cmds
                # P1 #3: '#' explicitPrefix activates builtin:tags even when defaultEnabled=false.
                hash_tags = await eval_js("""window.IMP_COMMANDS.listCommands('#mytag').then(arr => arr.map(x => x.id))""")
                assert "tag:mytag" in hash_tags, f"#mytag missing despite explicitPrefix '#': {hash_tags}"

                # P1 #1: feedback.report widget_action opens the feedback modal & insert_mention works on rich imp-composer.
                assert await eval_js("""window.IMP_COMMANDS.runCommand('/report-feedback')""") is True
                await wait_for("""Boolean(document.querySelector('[data-fb-modal="1"]:not([hidden])'))""", "feedback modal opened from widget_action")
                await eval_js("""window.IMP_FEEDBACK?.close()""")
                await wait_for("""Boolean(document.querySelector('#stage imp-composer .imp-composer-editor'))""", "stage rich composer ready")
                assert await eval_js("""window.IMP_COMMANDS.runCommand('/acme')""") is True
                rich_val = await eval_js("""(() => { const c = Array.from(document.querySelectorAll('#stage imp-composer')).find(x => x.offsetParent !== null) || document.querySelector('#stage imp-composer'); const v = c?.value || ''; if (c) c.value = ''; return v; })()""")
                assert "@acme:new" in rich_val, f"insert_mention failed on rich composer: {rich_val!r}"

                # 2. Open omnibox, verify dynamic plugin objects & commands show up and unprefixed list <= 8 items.
                await eval_js("""document.querySelector('[data-widget="omni-btn"]').click()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea'))""", "omni opened")
                await eval_js("""(() => { const ta = document.querySelector('#floatingLayer [data-widget-kind="omni"] imp-composer textarea'); ta.value = 'acme'; ta.dispatchEvent(new Event('input', {bubbles:true})); })()""")
                acme_items = await wait_for("""(() => {
                    const items = Array.from(document.querySelectorAll('#floatingLayer .w-omni-menu:not([hidden]) .w-omni-item'));
                    return items.length ? items.map(b => ({ id: b.dataset.omniId, title: b.querySelector('.w-omni-title')?.textContent || '' })) : null;
                })()""", "acme items rendered")
                acme_ids = [x["id"] for x in acme_items]
                assert len(acme_items) <= 8, acme_items
                assert "plugin-cmd:acme.create" in acme_ids and "plugin-obj:acme_notes:note-1:note-1" in acme_ids, acme_items

                # 3. Open Sources panel, check Esc closes Sources first without dismissing omnibox.
                await eval_js("""document.querySelector('#floatingLayer [data-action="omni-sources"]').click()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-omni-sources-panel="1"]:not([hidden])'))""", "sources panel open")
                await send_key("Escape", "Escape", 27)
                await wait_for("""(() => {
                    const p = document.querySelector('#floatingLayer [data-omni-sources-panel="1"]');
                    const o = document.querySelector('#floatingLayer [data-widget-kind="omni"]');
                    return Boolean(p && p.hidden && o);
                })()""", "Esc closes sources panel first while keeping omni open")

                # 4. Re-open Sources, toggle off acme_notes commands & Objects category, verify live filtering + persistence.
                await eval_js("""document.querySelector('#floatingLayer [data-action="omni-sources"]').click()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-omni-sources-panel="1"]:not([hidden])'))""", "sources panel reopen")
                await eval_js("""document.querySelector('#floatingLayer [data-omni-source-toggle="plugin:acme_notes:commands"]').click()""")
                await eval_js("""document.querySelector('#floatingLayer [data-omni-cat-toggle="objects"]').click()""")
                await eval_js("""document.querySelector('#floatingLayer [data-action="omni-sources-done"]').click()""")
                await wait_for("""(() => {
                    const btn = document.querySelector('#floatingLayer [data-action="omni-sources"]');
                    const p = document.querySelector('#floatingLayer [data-omni-sources-panel="1"]');
                    return Boolean(p && p.hidden && btn && btn.textContent.includes('off'));
                })()""", "sources toggles applied")

                after_toggle = await eval_js("""window.IMP_COMMANDS.listCommands('acme').then(arr => arr.map(x => x.id))""")
                assert "plugin-cmd:acme.create" not in after_toggle and "plugin-obj:acme_notes:note-1:note-1" not in after_toggle, after_toggle

                # Verify mobile viewport 390x844 bottom-pinned omnibox has reachable Sources toggle with zero layout shift.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await eval_js("""window.__preMobileReload = 1""")
                await call("Page.reload", {"ignoreCache": True})
                await wait_for("""(() => !window.__preMobileReload && Boolean(document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] .w-omni') && window.IMP_COMMANDS?.sources))()""", "mobile persistent omni ready")
                await eval_js("""document.querySelector('[data-widget="omni-btn"]')?.click()""")
                await wait_for("""Boolean(document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] .w-omni-menu-hdr [data-action="omni-sources"]'))""", "mobile inline Sources button visible")
                before_box = await eval_js("""(() => { const r = document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] .w-omni').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, height: r.height }; })()""")
                await eval_js("""document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] .w-omni-menu-hdr [data-action="omni-sources"]').click()""")
                await wait_for("""Boolean(document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] [data-omni-sources-panel="1"]:not([hidden])'))""", "mobile sources panel open")
                after_box = await eval_js("""(() => { const r = document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] .w-omni').getBoundingClientRect(); return { top: r.top, bottom: r.bottom, height: r.height }; })()""")
                assert abs(after_box["height"] - before_box["height"]) <= 1 and abs(after_box["bottom"] - before_box["bottom"]) <= 1, (before_box, after_box)
                ov = await eval_js("""(() => document.documentElement.scrollWidth - document.documentElement.clientWidth)()""")
                assert ov <= 1, f"mobile horizontal overflow {ov} with Sources open"
                await eval_js("""document.querySelector('.tmux-floating-widget[data-mobile-omni="1"] [data-action="omni-sources-done"]').click()""")

                # 5. Reload page -> localStorage persistence retains disabled sources, Reset restores defaults.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
                await eval_js("""window.__preReload = 1""")
                await call("Page.reload", {"ignoreCache": True})
                await wait_for("""(() => !window.__preReload && Boolean(window.IMP_COMMANDS?.sources?.listSources().some(s => s.id === 'plugin:acme_notes:commands') && document.querySelector('[data-widget="omni-btn"]')))()""", "reload ready")
                persisted = await eval_js("""window.IMP_COMMANDS.listCommands('acme').then(arr => arr.map(x => x.id))""")
                assert "plugin-cmd:acme.create" not in persisted and "plugin-obj:acme_notes:note-1:note-1" not in persisted, f"prefs did not persist: {persisted}"

                await eval_js("""document.querySelector('[data-widget="omni-btn"]').click()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-action="omni-sources"]'))""", "omni after reload")
                await eval_js("""document.querySelector('#floatingLayer [data-action="omni-sources"]').click()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-action="omni-sources-reset"]'))""", "reset btn")
                await eval_js("""document.querySelector('#floatingLayer [data-action="omni-sources-reset"]').click()""")
                restored = await eval_js("""window.IMP_COMMANDS.listCommands('acme').then(arr => arr.map(x => x.id))""")
                assert "plugin-cmd:acme.create" in restored and "plugin-obj:acme_notes:note-1:note-1" in restored, f"reset failed: {restored}"

                # 6. Corrupted localStorage recovers cleanly with zero uncaught exceptions.
                await eval_js("""localStorage.setItem('imp.omnibox.sources.v1', '{broken-json'); window.__preReload = 2;""")
                await call("Page.reload", {"ignoreCache": True})
                await wait_for("""(() => !window.__preReload && Boolean(window.IMP_COMMANDS?.sources?.listSources().some(s => s.id === 'plugin:acme_notes:commands')))()""", "reload after corrupt storage")
                recovered = await eval_js("""window.IMP_COMMANDS.listCommands('acme').then(arr => arr.map(x => x.id))""")
                assert "plugin-cmd:acme.create" in recovered, f"corrupt storage recovery failed: {recovered}"
                assert not errs, f"Uncaught JS errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;
    let Some(out) = run_cdp_python_script(py, &[&format!("http://{}", u.addr)]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Omnibox plugin decoupling & Sources CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn mobile_omnibox_focus_suppression_completion_triggers_and_keyboard_dismiss_cdp() {
    if !require_chrome_or_skip(
        "mobile_omnibox_focus_suppression_completion_triggers_and_keyboard_dismiss_cdp",
    ) {
        return;
    }
    let u = Ui::start_seeded(
        "mobile_omni_focus_dismiss_cdp.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
            put_node(
                s,
                "lead",
                "project-impromptu",
                json!({"kind": "project", "title": "Impromptu", "status": "active", "summary": "Workspace"}),
            );
        },
        |c| c,
    )
    .await;

    u.req("POST", "/api/tags", Some(r#"{"tag":"general"}"#), 200)
        .await;
    let p_gen = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Welcome to #general mobile omnibox test","author":"lead"}}"#),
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

    let py = r##"
import asyncio, base64, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

base_url = sys.argv[1]
shot_dir = os.environ.get("IMP_OMNI_SHOT_DIR", "")
if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=443,511", f"--user-data-dir={udir}", "--remote-debugging-port=0",
         f"{base_url}/?window=Slack&channel=general"],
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
                page = next(t for t in targets if t.get("type") == "page" and t.get("url", "").startswith("http"))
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

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_for(expr, label, timeout_iters=45):
                    for _ in range(timeout_iters):
                        val = await eval_js(expr)
                        if val:
                            return val
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"timed out waiting for {label}; errs={errs}")

                async def tap_center(selector):
                    pt = await eval_js(f"""(() => {{
                        const el = document.querySelector({json.dumps(selector)});
                        if (!el) return null;
                        const r = el.getBoundingClientRect();
                        return {{ x: r.left + r.width / 2, y: r.top + r.height / 2 }};
                    }})()""")
                    assert pt, f"missing tap target: {selector}"
                    await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": pt["x"], "y": pt["y"], "button": "left", "clickCount": 1})
                    await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": pt["x"], "y": pt["y"], "button": "left", "clickCount": 1})

                async def send_key(key, code, vk=27):
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk})

                async def save_shot(name):
                    if not shot_dir:
                        return
                    await asyncio.sleep(0.2)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(shot["data"]))

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})

                # 1. 443x511 Slack view: tapping/focusing the empty mobile omnibox MUST NOT pop up Quick actions.
                await wait_for("""(() => Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]') && window.IMP_SHORTCUTS))()""", "443x511 mobile omni ready")
                await tap_center('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')
                await asyncio.sleep(0.2)
                bare_focus = await eval_js("""(() => {
                    const ed = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]');
                    const menu = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu');
                    const ac = document.querySelector('#floatingLayer [data-mobile-omni="1"] [data-cmp-ac="1"]');
                    return {
                        focused: document.activeElement === ed,
                        menuHidden: Boolean(menu && menu.hidden),
                        acHidden: Boolean(!ac || ac.classList.contains('hidden')),
                    };
                })()""")
                assert bare_focus["focused"] and bare_focus["menuHidden"] and bare_focus["acHidden"], f"Empty mobile omnibox focus popped up menu: {bare_focus}"
                await save_shot("after_443x511_bare_focus_no_popup.png")

                # 2. Typing '/' opens completions cleanly above the omnibox; Backspace closes it.
                await call("Input.insertText", {"text": "/"})
                slash_rect = await wait_for("""(() => {
                    const menu = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden])');
                    const omni = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni');
                    if (!menu || !omni) return null;
                    const mr = menu.getBoundingClientRect();
                    const or = omni.getBoundingClientRect();
                    return mr.height > 20 ? { mrTop: mr.top, mrBottom: mr.bottom, orTop: or.top, count: menu.querySelectorAll('.w-omni-item').length } : null;
                })()""", "slash completion popup open at 443x511")
                assert slash_rect["mrTop"] >= 0 and slash_rect["mrBottom"] <= slash_rect["orTop"] + 4 and slash_rect["count"] >= 1, slash_rect
                await save_shot("after_443x511_slash_completions.png")

                await send_key("Backspace", "Backspace", 8)
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu[hidden]'))""", "clearing '/' closes menu")

                # 3. '@' trigger opens completions and blurring composer immediately closes the popup.
                await call("Input.insertText", {"text": "@"})
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden]) .w-omni-item, #floatingLayer [data-mobile-omni="1"] [data-cmp-ac="1"]:not(.hidden) .imp-cmp-ac-item'))""", "'@' completion popup open")
                await eval_js("""document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')?.blur()""")
                await wait_for("""(() => {
                    const menu = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu');
                    const ac = document.querySelector('#floatingLayer [data-mobile-omni="1"] [data-cmp-ac="1"]');
                    return Boolean(menu && menu.hidden && (!ac || ac.classList.contains('hidden')));
                })()""", "blur immediately dismisses '@' completion popup")
                await eval_js("""(() => { const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer'); if (cmp) cmp.value = ''; })()""")

                # 4. Drill into #general channel feed (boundStageComposer): plain text keeps menu hidden; '/' opens; clearing closes.
                await eval_js("""document.querySelector('[data-widget="channels"] [data-channel="general"], [data-widget="channels"] .imp-row')?.click()""")
                await wait_for("""(() => {
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer');
                    const ph = cmp?.querySelector('[data-cmp-editor="1"]')?.getAttribute('data-placeholder') || '';
                    return ph.toLowerCase().includes('message');
                })()""", "bound channel feed mobile omnibox")
                await tap_center('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')
                await call("Input.insertText", {"text": "hello world"})
                await asyncio.sleep(0.15)
                plain_chat = await eval_js("""(() => {
                    const menu = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu');
                    return Boolean(menu && menu.hidden);
                })()""")
                assert plain_chat, "Plain chat typing in channel feed popped up completion menu"
                await eval_js("""(() => { const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer'); if (cmp) { cmp.value = ''; cmp.querySelector('[data-cmp-editor="1"]')?.dispatchEvent(new Event('input', {bubbles:true})); } })()""")

                # 5. Explicit top-bar command palette button opens Quick actions, Sources toggle works without blur race, outside tap dismisses.
                await tap_center('[data-widget="omni-btn"]')
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden]) [data-action="omni-sources"]'))""", "explicit omni-btn opens menu with Sources")
                await tap_center('#floatingLayer [data-mobile-omni="1"] [data-action="omni-sources"]')
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] [data-omni-sources-panel="1"]:not([hidden])'))""", "Sources toggle works without blur race")
                await tap_center('#floatingLayer [data-mobile-omni="1"] [data-action="omni-sources-done"]')
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden])'))""", "Done restores open menu")
                await tap_center('header .w-win-tab')
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu[hidden]'))""", "outside tap dismisses menu")

                # 6. 390x844 mobile: non-empty search query opens completions; visualViewport keyboard collapse dismisses without blur; tap item executes cleanly.
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
                await wait_for("""window.innerWidth === 390 && window.innerHeight === 844""", "390x844 dark ready")
                await eval_js("""Array.from(document.querySelectorAll('.w-win-tab')).find(t => t.textContent?.trim() === 'Impromptu')?.click()""")
                await wait_for("""(() => {
                    const active = document.querySelector('.w-win-tab.active')?.textContent?.trim() || '';
                    const ph = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')?.getAttribute('data-placeholder') || '';
                    return active === 'Impromptu' && !ph.toLowerCase().includes('message');
                })()""", "nav-mode mobile omnibox on Impromptu")
                await tap_center('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')
                await asyncio.sleep(0.15)
                assert await eval_js("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu[hidden]'))"""), "390x844 empty focus opened menu"

                # Simulate Android soft-keyboard open (vv height 844 -> 500) -> type query -> collapse (500 -> 844) without blurring.
                await eval_js("""(() => {
                    const listeners = [];
                    const mockVV = {
                        width: 390, height: 500, offsetLeft: 0, offsetTop: 0, pageLeft: 0, pageTop: 0, scale: 1,
                        addEventListener: (t, fn) => listeners.push([t, fn]),
                        removeEventListener: () => {},
                    };
                    window.__mockVV = mockVV;
                    window.__mockVVListeners = listeners;
                    Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => mockVV });
                    window.dispatchEvent(new Event('resize'));
                })()""")
                await call("Input.insertText", {"text": "Impromptu"})
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden]) .w-omni-item'))""", "query opened completion menu")
                await eval_js("""(() => {
                    window.__mockVV.height = 844;
                    window.dispatchEvent(new Event('resize'));
                })()""")
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu[hidden]'))""", "visualViewport keyboard collapse dismissed completion popup")
                await save_shot("after_390x844_keyboard_dismiss.png")

                # Re-open with '>' and tap an item via mouse events (no blur race); verify command executes and clears input.
                await eval_js("""(() => { const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer'); if (cmp) cmp.value = ''; })()""")
                await tap_center('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')
                await call("Input.insertText", {"text": ">Channels"})
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden]) .w-omni-item'))""", "'>Channels' item rendered")
                await tap_center('#floatingLayer [data-mobile-omni="1"] .w-omni-menu .w-omni-item')
                await wait_for("""(() => {
                    const active = document.querySelector('.w-win-tab.active')?.textContent?.trim() || '';
                    const menu = document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu');
                    return active === 'Channels' && Boolean(menu && menu.hidden);
                })()""", "tapping '>' item executed navigation without blur race")

                # Escape dismisses open mobile completion popup.
                await tap_center('#floatingLayer [data-mobile-omni="1"] imp-composer [data-cmp-editor="1"]')
                await call("Input.insertText", {"text": "/"})
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu:not([hidden])'))""", "menu open before Escape")
                await send_key("Escape", "Escape", 27)
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni-menu[hidden]'))""", "Escape dismissed menu")

                # 7. 1440x900 desktop parity: no mobile dock, Command button opens floating modal with Quick actions, clicking title does not blank menu, Esc closes cleanly.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False})
                await wait_for("""window.innerWidth === 1440 && !document.querySelector('#floatingLayer [data-mobile-omni="1"]')""", "1440x900 desktop parity")
                await tap_center('[data-widget="omni-btn"]')
                await wait_for("""Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-menu:not([hidden]) .w-omni-item'))""", "desktop floating Command Palette opened")
                await tap_center('#floatingLayer [data-widget-kind="omni"] .w-omni-bar-title')
                await asyncio.sleep(0.2)
                assert await eval_js("""Boolean(document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-menu:not([hidden]) .w-omni-item'))"""), "desktop floating Command Palette blanked after clicking title"
                await send_key("Escape", "Escape", 27)
                await wait_for("""document.querySelectorAll('#floatingLayer [data-widget-kind="omni"]').length === 0""", "Escape closed desktop Command Palette")

                assert not errs, f"Uncaught JS errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;
    let Some(out) = run_cdp_python_script(py, &[&format!("http://{}", u.addr)]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Mobile omnibox focus suppression & keyboard dismiss CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
