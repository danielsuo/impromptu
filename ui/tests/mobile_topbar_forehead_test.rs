use crate::common::*;

/// Regression test for `task-4264` (`post-080736` + `post-080695`):
/// verifies breathable mobile topbar buttons (transparent ghost hit targets,
/// centered 30px pet capsule with vertical air, uniform 14px icons) and a clean
/// mobile forehead across Slack, Models, and Agents at 443x511, 390x844, and
/// desktop 1440x900 / 1920x2092 in Light & Dark themes.
#[tokio::test]
async fn mobile_topbar_breathing_room_and_forehead_hierarchy_cdp() {
    if !require_chrome_or_skip("mobile_topbar_forehead_test") {
        return;
    }

    let u = Ui::start_seeded(
        "mobile_topbar_forehead.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", Some("working"), None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 20;
            c
        },
    )
    .await;

    // Seed #general & #design channels with threads so Slack looks realistic.
    u.req("POST", "/api/tags", Some(r#"{"tag":"design"}"#), 200)
        .await;
    let p_gen = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Testing; who responds to this?","author":"human"}}"#),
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
    let rep = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r#"{{"kind":"post","body":{{"text":"Reply from @lead","author":"lead","reply_to":"{p_gen_id}"}},"edges":["node:{p_gen_id}"]}}"#
            )),
            201,
        )
        .await;
    let rep_id = rep["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{rep_id}","dst":"node:{p_gen_id}","tags":["replies_to"]}}"#
        )),
        201,
    )
    .await;

    // Default 6-window workspace (`default.tmux`) has Agents (w5), Models (w6),
    // and Slack (w7, active by default) so `.w-win-mobile-label` renders identically
    // to live Impromptu.
    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;

    let py = r##"
import asyncio, base64, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=443,511", url,
        ],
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
            async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    req_id = mid
                    await ws.send(json.dumps({"id": req_id, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == req_id:
                            return msg["result"]

                await call("Page.enable")
                await call("Runtime.enable")

                async def ev(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res["result"].get("value")

                async def snap(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    data = (await call("Page.captureScreenshot", {"format": "png"}))["data"]
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(data))

                for _ in range(60):
                    ok = await ev("""Boolean(
                        document.getElementById('statusText')?.textContent === 'live' &&
                        document.querySelector('header button[data-action="mobile-feedback"]') &&
                        document.getElementById('impPetBtn') &&
                        !document.getElementById('impPetBtn').hidden &&
                        document.querySelector('[data-widget="channel-feed"]')
                    )""")
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "App shell / Slack / pet pill did not finish booting"

                async def switch_window(win_name):
                    wid = {"Agents": "w5", "Models": "w6", "Channels": "w7"}[win_name]
                    await ev(f"window.TMUX_RUN_CMD('select-window -t {wid}')")
                    for _ in range(50):
                        cur = await ev(f"""(() => {{
                            const lbl = document.querySelector('.w-win-mobile-label')?.textContent?.trim();
                            const tab = document.querySelector('.w-win-tab.active')?.textContent?.trim();
                            const nameOk = (lbl || tab || '') === {json.dumps(win_name)};
                            const isMob = window.innerWidth <= 768;
                            if (!nameOk) return false;
                            if (isMob && {json.dumps(win_name)} !== 'Channels') {{
                                return Boolean(document.querySelector('#stage .pane-switcher .pane-pill.active'));
                            }}
                            if (isMob && {json.dumps(win_name)} === 'Channels') {{
                                return Boolean(document.querySelector('[data-channel-feed-hdr]'));
                            }}
                            return true;
                        }})()""")
                        if cur:
                            break
                        await asyncio.sleep(0.12)
                    await asyncio.sleep(0.2)

                async def inspect_topbar():
                    return await ev("""(() => {
                        const hdr = document.querySelector('header');
                        const hr = hdr?.getBoundingClientRect();
                        const hcs = hdr ? getComputedStyle(hdr) : null;
                        const pet = document.getElementById('impPetBtn');
                        const petSlot = pet?.closest('.w-rollup-slot');
                        const pr = pet?.getBoundingClientRect();
                        const pcs = pet ? getComputedStyle(pet) : null;
                        const sels = [
                            ['back', 'header button.w-nav-back'],
                            ['omni', 'header button.w-omni-btn'],
                            ['chat', '#chatNavBtn'],
                            ['quota', '#quotaNavBtn'],
                            ['theme', '#themeToggleBtn'],
                            ['refresh', '#hardRefreshBtn'],
                            ['info', '#infoBtn'],
                            ['settings', '#settingsBtn'],
                            ['feedback', 'header button[data-action="mobile-feedback"]'],
                        ];
                        const btns = {};
                        const rects = [];
                        for (const [k, sel] of sels) {
                            const el = document.querySelector(sel);
                            if (!el) continue;
                            const r = el.getBoundingClientRect();
                            const cs = getComputedStyle(el);
                            const svg = el.querySelector('svg');
                            const sr = svg ? svg.getBoundingClientRect() : null;
                            btns[k] = {
                                w: Math.round(r.width * 10) / 10,
                                h: Math.round(r.height * 10) / 10,
                                left: Math.round(r.left * 10) / 10,
                                right: Math.round(r.right * 10) / 10,
                                top: Math.round(r.top * 10) / 10,
                                bottom: Math.round(r.bottom * 10) / 10,
                                bg: cs.backgroundColor,
                                borderTopColor: cs.borderTopColor,
                                borderTopWidth: cs.borderTopWidth,
                                svgW: sr ? Math.round(sr.width * 10) / 10 : 0,
                                svgH: sr ? Math.round(sr.height * 10) / 10 : 0,
                                svgTopAir: sr && hr ? Math.round((sr.top - hr.top) * 10) / 10 : -1,
                                svgBotAir: sr && hr ? Math.round((hr.bottom - sr.bottom) * 10) / 10 : -1,
                            };
                            if (r.width > 0) rects.push({ k, left: r.left, right: r.right });
                        }
                        if (pr && pr.width > 0) rects.push({ k: 'pet', left: pr.left, right: pr.right });
                        const lbl = document.querySelector('.w-win-mobile-label');
                        const lr = lbl?.getBoundingClientRect();
                        if (lr && lr.width > 0) rects.push({ k: 'label', left: lr.left, right: lr.right });
                        rects.sort((a, b) => a.left - b.left);
                        let overlap = false;
                        for (let i = 1; i < rects.length; i++) {
                            if (rects[i].left < rects[i - 1].right - 0.5) overlap = true;
                        }
                        return {
                            scrollW: document.documentElement.scrollWidth,
                            innerW: window.innerWidth,
                            hdrH: hr ? Math.round(hr.height * 10) / 10 : 0,
                            hdrBottom: hr ? Math.round(hr.bottom * 10) / 10 : 0,
                            hdrBg: hcs?.backgroundColor || '',
                            overlap,
                            lblText: lbl?.textContent?.trim() || '',
                            lblW: lr ? Math.round(lr.width) : 0,
                            pet: pr ? {
                                w: Math.round(pr.width * 10) / 10,
                                h: Math.round(pr.height * 10) / 10,
                                topAir: hr ? Math.round((pr.top - hr.top) * 10) / 10 : -1,
                                botAir: hr ? Math.round((hr.bottom - pr.bottom) * 10) / 10 : -1,
                                radius: parseFloat(pcs?.borderRadius || '0'),
                                slotMarginRight: petSlot ? parseFloat(getComputedStyle(petSlot).marginRight || '0') : 0,
                                right: Math.round(pr.right * 10) / 10,
                            } : null,
                            btns,
                        };
                    })()""")

                def is_transparent(c):
                    return c in ("rgba(0, 0, 0, 0)", "transparent")

                # 1. Mobile 443x511 (Light & Dark) across Slack, Models, and Agents.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                for vw, vh in [(443, 511), (390, 844)]:
                    min_btn_w = 30 if vw <= 420 else 33 if vw <= 460 else 44
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                    })
                    await asyncio.sleep(0.25)

                    themes = ("light", "dark") if vw == 443 else ("light",)
                    windows = ("Channels", "Models", "Agents") if vw == 443 else ("Channels",)

                    for theme in themes:
                        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                        await asyncio.sleep(0.15)
                        for win_name in windows:
                            await switch_window(win_name)
                            tb = await inspect_topbar()
                            assert tb["scrollW"] <= tb["innerW"], (vw, theme, win_name, tb)
                            assert not tb["overlap"], (vw, theme, win_name, tb)
                            assert tb["lblText"] == win_name and tb["lblW"] >= 28, f"Mobile window label missing on {win_name}: {tb}"
                            assert 47 <= tb["hdrH"] <= 48.5, f"Expected 48px mobile header on {win_name} ({vw}x{vh}/{theme}), got {tb}"

                            # All 9 topbar icon buttons: transparent ghost rest state, >=min_btn_w x 44 hit target, >=14px vertical SVG air.
                            assert "info" in tb["btns"] and "chat" in tb["btns"] and "quota" in tb["btns"], f"Missing topbar button in {win_name} ({vw}/{theme}): {tb}"
                            for k, b in tb["btns"].items():
                                assert is_transparent(b["bg"]), f"Topbar {k} has solid slab fill on {win_name} ({vw}/{theme}): {b}"
                                assert b["borderTopWidth"] == "0px" or is_transparent(b["borderTopColor"]), f"Topbar {k} has visible border box: {b}"
                                assert b["w"] >= min_btn_w and b["h"] >= 44, f"Topbar {k} hit target too small: {b}"
                                assert b["right"] <= vw + 0.5, f"Topbar {k} clipped past {vw}px: {b}"
                                assert b["svgTopAir"] >= 14 and b["svgBotAir"] >= 14, f"Topbar {k} SVG lacks vertical breathing room: {b}"

                            # Pet pill: sleek 28-32px capsule centered vertically with >=8px top & bottom air.
                            pet = tb["pet"]
                            assert pet is not None, (vw, theme, win_name, tb)
                            assert 28 <= pet["h"] <= 32, f"Pet pill should be compact 30px capsule (not 44px slab): {pet}"
                            assert pet["topAir"] >= 8 and pet["botAir"] >= 8, f"Pet pill crammed against header edges: {pet}"
                            assert pet["radius"] >= 15, f"Pet pill lost capsule radius: {pet}"
                            assert pet["slotMarginRight"] >= 4, f"Pet pill missing group separation gap: {pet}"

                            if win_name == "Channels":
                                sf = await ev("""(() => {
                                    const hdr = document.querySelector('header')?.getBoundingClientRect();
                                    const feedHdr = document.querySelector('[data-channel-feed-hdr]');
                                    const fr = feedHdr?.getBoundingClientRect();
                                    const fcs = feedHdr ? getComputedStyle(feedHdr) : null;
                                    const back = feedHdr?.querySelector('.w-slack-back');
                                    const br = back?.getBoundingClientRect();
                                    const bcs = back ? getComputedStyle(back) : null;
                                    const inlineBugs = Array.from(document.querySelectorAll('#stage [data-pane-feedback="1"], #stage .w-slack-fb-btn'))
                                        .filter(el => {
                                            const r = el.getBoundingClientRect();
                                            return r.width > 0 && r.height > 0 && getComputedStyle(el).display !== 'none';
                                        }).length;
                                    return {
                                        hdrBottom: hdr ? Math.round(hdr.bottom * 10) / 10 : 0,
                                        feedHdrTop: fr ? Math.round(fr.top * 10) / 10 : 0,
                                        feedHdrBottom: fr ? Math.round(fr.bottom * 10) / 10 : 0,
                                        feedHdrBg: fcs?.backgroundColor || '',
                                        backW: br ? Math.round(br.width) : 0,
                                        backH: br ? Math.round(br.height) : 0,
                                        backBg: bcs?.backgroundColor || '',
                                        backBorderColor: bcs?.borderTopColor || '',
                                        backBorderW: bcs?.borderTopWidth || '',
                                        inlineBugs,
                                    };
                                })()""")
                                assert sf["inlineBugs"] == 0, f"Duplicate inline Slack [bug] icon still visible ({vw}/{theme}): {sf}"
                                assert is_transparent(sf["backBg"]), f".w-slack-back still renders solid box ({vw}/{theme}): {sf}"
                                assert sf["backBorderW"] == "0px" or is_transparent(sf["backBorderColor"]), f".w-slack-back still renders bordered box: {sf}"
                                assert sf["backW"] >= 44 and sf["backH"] >= 44, f".w-slack-back hit area < 44x44: {sf}"
                                assert sf["feedHdrTop"] - sf["hdrBottom"] <= 2.5, f"Floating gap above Slack sub-header: {sf}"
                                assert sf["feedHdrBottom"] <= 95, f"Slack forehead too tall: {sf}"
                                assert sf["feedHdrBg"] != tb["hdrBg"], f"Slack sub-header merges with header surface: {sf['feedHdrBg']} vs {tb['hdrBg']}"
                            else:
                                ps = await ev("""(() => {
                                    const sw = document.querySelector('#stage .pane-switcher');
                                    const act = sw?.querySelector('.pane-pill.active');
                                    const more = sw?.querySelector('.pane-switcher-more');
                                    const swcs = sw ? getComputedStyle(sw) : null;
                                    const acs = act ? getComputedStyle(act) : null;
                                    const mcs = more ? getComputedStyle(more) : null;
                                    return {
                                        paneCount: document.querySelectorAll('#stage .pane[data-pane-id]').length,
                                        hasSw: Boolean(sw),
                                        swBg: swcs?.backgroundColor || '',
                                        actBg: acs?.backgroundColor || '',
                                        actBorderTopW: acs?.borderTopWidth || '',
                                        actBorderTopC: acs?.borderTopColor || '',
                                        actBorderLeftW: acs?.borderLeftWidth || '',
                                        actBorderLeftC: acs?.borderLeftColor || '',
                                        actBorderBotW: acs?.borderBottomWidth || '',
                                        moreBg: mcs?.backgroundColor || '',
                                    };
                                })()""")
                                if win_name == "Models":
                                    assert not ps["hasSw"], f"Single-pane {win_name} should hide .pane-switcher: {ps}"
                                else:
                                    assert ps["hasSw"], (vw, theme, win_name, ps)
                                    assert ps["swBg"] != tb["hdrBg"], f"{win_name} .pane-switcher shares <header> surface tone ({theme}): {ps['swBg']} == {tb['hdrBg']}"
                                    assert ps["actBorderTopW"] == "0px" or is_transparent(ps["actBorderTopC"]), f"{win_name} active pane-pill has square top border box ({theme}): {ps}"
                                    assert ps["actBorderLeftW"] == "0px" or is_transparent(ps["actBorderLeftC"]), f"{win_name} active pane-pill has square left border box ({theme}): {ps}"
                                    assert ps["actBorderBotW"] == "2px", f"{win_name} active pane-pill missing 2px accent underline ({theme}): {ps}"
                                    if theme == "light":
                                        assert is_transparent(ps["actBg"]), f"{win_name} active pane-pill should have transparent light background: {ps}"
                                    assert is_transparent(ps["moreBg"]), f"{win_name} .pane-switcher-more should be ghost transparent: {ps}"

                            if vw == 443:
                                await snap(f"mobile_443x511_{win_name.lower()}_{theme}.png")
                            elif vw == 390:
                                await snap(f"mobile_390x844_{win_name.lower()}_{theme}.png")

                # 2. Desktop regression check (1440x900 & 1920x2092, Light & Dark).
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                for vw, vh in [(1440, 900), (1920, 2092)]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False,
                    })
                    await asyncio.sleep(0.2)
                    for theme in ("light", "dark"):
                        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                        await switch_window("Channels")
                        desk = await ev("""(() => {
                            const hdr = document.querySelector('header')?.getBoundingClientRect();
                            const fb = document.querySelector('header button[data-action="mobile-feedback"]')?.getBoundingClientRect();
                            const pet = document.getElementById('impPetBtn')?.getBoundingClientRect();
                            return {
                                scrollW: document.documentElement.scrollWidth,
                                innerW: window.innerWidth,
                                hdrH: hdr ? Math.round(hdr.height) : 0,
                                fbH: fb ? Math.round(fb.height) : 0,
                                petH: pet ? Math.round(pet.height) : 0,
                                paneCount: document.querySelectorAll('#stage .pane').length,
                            };
                        })()""")
                        assert desk["scrollW"] <= desk["innerW"], (vw, theme, desk)
                        assert 34 <= desk["hdrH"] <= 46 and 26 <= desk["fbH"] <= 32, (vw, theme, desk)
                        assert 22 <= desk["petH"] <= 30, (vw, theme, desk)
                        assert desk["paneCount"] >= 2, (vw, theme, desk)
                        if vw == 1440:
                            await snap(f"desktop_1440x900_slack_{theme}.png")

                # 3. Topbar Chat (#chatNavBtn) & Quota Guardrails (#quotaNavBtn) 1-tap navigation + active state checks.
                await ev("document.getElementById('quotaNavBtn').click()")
                quota_ok = False
                for _ in range(40):
                    await asyncio.sleep(0.1)
                    st_q = await ev("""(() => {
                        const qb = document.getElementById('quotaNavBtn');
                        const cb = document.getElementById('chatNavBtn');
                        const slotsTab = document.querySelector('#stage [data-widget="usage-quota"] [data-tab-id="slots"]');
                        const activeWin = document.querySelector('.w-win-tab.active')?.textContent?.trim() || '';
                        return {
                            activeWin,
                            qActive: Boolean(qb?.classList.contains('active')),
                            qPressed: qb?.getAttribute('aria-pressed') || '',
                            cActive: Boolean(cb?.classList.contains('active')),
                            cPressed: cb?.getAttribute('aria-pressed') || '',
                            slotsSelected: slotsTab?.getAttribute('aria-selected') || '',
                            search: window.location.search,
                        };
                    })()""")
                    if st_q["slotsSelected"] == "true" and st_q["qActive"]:
                        quota_ok = st_q
                        break
                assert quota_ok, "Clicking #quotaNavBtn did not navigate to Usage -> Slot Pools & Guardrails with active state"
                assert quota_ok["qPressed"] == "true" and not quota_ok["cActive"] and quota_ok["cPressed"] == "false", quota_ok
                assert "mode=guardrails" in quota_ok["search"] or "mode=slots" in quota_ok["search"], quota_ok
                await snap("desktop_1440x900_quota_guardrails.png")

                # Switching Usage tab to Explore Usage clears #quotaNavBtn active highlight.
                await ev("document.querySelector('#stage [data-widget=\"usage-quota\"] [data-tab-id=\"explore\"]')?.click()")
                await asyncio.sleep(0.12)
                after_exp = await ev("""(() => {
                    const qb = document.getElementById('quotaNavBtn');
                    return { qActive: Boolean(qb?.classList.contains('active')), qPressed: qb?.getAttribute('aria-pressed') || '' };
                })()""")
                assert not after_exp["qActive"] and after_exp["qPressed"] == "false", after_exp

                # Clicking #chatNavBtn navigates straight to Channels and activates #chatNavBtn.
                await ev("document.getElementById('chatNavBtn').click()")
                chat_ok = False
                for _ in range(40):
                    await asyncio.sleep(0.1)
                    st_c = await ev("""(() => {
                        const qb = document.getElementById('quotaNavBtn');
                        const cb = document.getElementById('chatNavBtn');
                        const activeWin = document.querySelector('.w-win-tab.active')?.textContent?.trim() || '';
                        const hasFeed = Boolean(document.querySelector('#stage [data-widget="channel-feed"], #stage [data-widget="channels"]'));
                        return {
                            activeWin,
                            hasFeed,
                            cActive: Boolean(cb?.classList.contains('active')),
                            cPressed: cb?.getAttribute('aria-pressed') || '',
                            qActive: Boolean(qb?.classList.contains('active')),
                        };
                    })()""")
                    if st_c["hasFeed"] and st_c["cActive"]:
                        chat_ok = st_c
                        break
                assert chat_ok, "Clicking #chatNavBtn did not navigate to Channels with active state"
                assert chat_ok["cPressed"] == "true" and not chat_ok["qActive"], chat_ok

                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;

    let url = format!("http://{}/", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP mobile topbar & forehead hierarchy test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn update_pill_zero_crowding_and_interactive_menu_cdp() {
    if !require_chrome_or_skip("mobile_topbar_forehead_test") {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let check_sh = tmp.path().join("check_update.sh");
    std::fs::write(
        &check_sh,
        "#!/bin/sh\necho '{\"available\":true,\"current\":\"cl/1038775866\",\"latest\":\"cl/1038821789\",\"summary\":\"impromptu: motion library primitives\",\"channel\":\"head\"}'\n",
    )
    .unwrap();
    let apply_sh = tmp.path().join("apply_update.sh");
    std::fs::write(&apply_sh, "#!/bin/sh\necho 'building update'\necho 'ready to restart'\nexit 0\n")
        .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&check_sh, &apply_sh] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    // Server A: matches live default ([upgrade].enabled = false, update available = true).
    let u_ro = Ui::start_seeded(
        "upd_menu_ro.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", Some("working"), None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c.upgrade.enabled = false;
            c.upgrade.poll_secs = 0;
            c.upgrade.check_cmd = Some(vec![check_sh.display().to_string()]);
            c
        },
    )
    .await;
    let ck_ro = u_ro.req("POST", "/api/update/check", Some("{}"), 200).await;
    assert_eq!(ck_ro["update_status"]["available"], json!(true));
    let st_after_ck = u_ro.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_after_ck["update_status"]["available"], json!(true), "state={st_after_ck}");

    // Server B: [upgrade].enabled = true with apply_cmd configured.
    let u_rw = Ui::start_seeded(
        "upd_menu_rw.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", Some("working"), None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c.upgrade.enabled = true;
            c.upgrade.poll_secs = 0;
            c.upgrade.check_cmd = Some(vec![check_sh.display().to_string()]);
            c.upgrade.apply_cmd = Some(vec![apply_sh.display().to_string()]);
            c
        },
    )
    .await;
    let ck_rw = u_rw.req("POST", "/api/update/check", Some("{}"), 200).await;
    assert_eq!(
        (ck_rw["update_status"]["available"].clone(), ck_rw["update_status"]["can_apply"].clone()),
        (json!(true), json!(true))
    );

    let py = r##"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL_RO = sys.argv[1]
URL_RW = sys.argv[2]
RUNTIME_UPDATES_JS_PATH = sys.argv[3]
SHOT_DIR = os.environ.get("IMP_SCREENSHOT_DIR", "")

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", URL_RO,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(60):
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
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setFocusEmulationEnabled", {"enabled": True})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    ex = r.get("exceptionDetails")
                    assert not ex, ex
                    return r.get("result", {}).get("value")

                async def snap(name):
                    if not SHOT_DIR:
                        return
                    os.makedirs(SHOT_DIR, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(SHOT_DIR, name), "wb") as f:
                        f.write(base64.b64decode(res["data"]))

                async def wait_for_pill():
                    for _ in range(80):
                        ok = await ev("""(() => {
                            const p = document.getElementById('impUpdatePill');
                            const host = document.getElementById('impFloatingUpdateHost');
                            const r = p?.getBoundingClientRect();
                            return Boolean(p && host && !host.hidden && r && r.width > 0);
                        })()""")
                        if ok:
                            return
                        await asyncio.sleep(0.1)
                    diag = await ev("""(async () => ({
                        apiStateUpd: (await fetch('/api/state').then(r => r.json())).update_status,
                        data: window.IMP_PLUGIN_BAR_DATA?.(),
                        pill: document.getElementById('impUpdatePill')?.outerHTML || null,
                        host: document.getElementById('impFloatingUpdateHost')?.outerHTML || null,
                    }))()""")
                    raise AssertionError(f"#impUpdatePill never became visible; diag={diag}; errs={errs}")

                await wait_for_pill()

                # 1. Zero crowding across 443x511 (Light & Dark), 390x844 (Light), and 1440x900 (Light & Dark)
                #    with update_status.available = true (cl/1038821789): pill floats centered below <header>.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                for vw, vh, themes in [(443, 511, ("light", "dark")), (390, 844, ("light",))]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw, "height": vh, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                    })
                    await asyncio.sleep(0.2)
                    for theme in themes:
                        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                        await asyncio.sleep(0.15)
                        m = await ev("""(() => {
                            const hdr = document.querySelector('header');
                            const hr = hdr?.getBoundingClientRect();
                            const inHeader = Boolean(document.querySelector('header #impUpdatePill'));
                            const floatWrap = document.querySelector('#impFloatingUpdateHost .w-update-pill-float');
                            const fr = floatWrap?.getBoundingClientRect();
                            const pill = document.getElementById('impUpdatePill');
                            const pr = pill?.getBoundingClientRect();
                            const dismissBtn = floatWrap?.querySelector('.w-update-pill-dismiss');
                            const dr = dismissBtn?.getBoundingClientRect();
                            const sels = [
                                ['back', 'header button.w-nav-back'],
                                ['label', '.w-win-mobile-label'],
                                ['pet', '#impPetBtn'],
                                ['omni', 'header button.w-omni-btn'],
                                ['theme', '#themeToggleBtn'],
                                ['refresh', '#hardRefreshBtn'],
                                ['info', '#infoBtn'],
                                ['settings', '#settingsBtn'],
                                ['feedback', 'header button[data-action="mobile-feedback"]'],
                            ];
                            const boxes = {};
                            const rects = [];
                            for (const [k, s] of sels) {
                                const el = document.querySelector(s);
                                if (!el) continue;
                                const r = el.getBoundingClientRect();
                                boxes[k] = {
                                    w: Math.round(r.width * 10) / 10,
                                    h: Math.round(r.height * 10) / 10,
                                    left: Math.round(r.left * 10) / 10,
                                    right: Math.round(r.right * 10) / 10,
                                };
                                if (r.width > 0) rects.push({ k, left: r.left, right: r.right });
                            }
                            rects.sort((a, b) => a.left - b.left);
                            let overlap = false;
                            for (let i = 1; i < rects.length; i++) {
                                if (rects[i].left < rects[i - 1].right - 0.5) overlap = true;
                            }
                            const floatCenter = fr ? (fr.left + fr.right) / 2 : -1;
                            const vpCenter = window.innerWidth / 2;
                            return {
                                scrollW: document.documentElement.scrollWidth,
                                innerW: window.innerWidth,
                                overlap,
                                inHeader,
                                hdrBottom: hr ? Math.round(hr.bottom * 10) / 10 : 0,
                                floatTop: fr ? Math.round(fr.top * 10) / 10 : 0,
                                floatLeft: fr ? Math.round(fr.left * 10) / 10 : 0,
                                floatRight: fr ? Math.round(fr.right * 10) / 10 : 0,
                                centerDelta: Math.round(Math.abs(floatCenter - vpCenter) * 10) / 10,
                                pillW: pr ? Math.round(pr.width * 10) / 10 : 0,
                                pillH: pr ? Math.round(pr.height * 10) / 10 : 0,
                                dismissW: dr ? Math.round(dr.width * 10) / 10 : 0,
                                pillText: pill ? pill.textContent.trim() : '',
                                boxes,
                            };
                        })()""")
                        assert m["scrollW"] <= m["innerW"], (vw, theme, m)
                        assert not m["overlap"], (vw, theme, m)
                        assert not m["inHeader"], f"Update pill must not be inside <header>: {m}"
                        assert m["floatTop"] >= m["hdrBottom"] + 4, f"Floating pill must clear <header>: {m}"
                        assert m["centerDelta"] <= 2.5, f"Floating pill must be horizontally centered: {m}"
                        assert m["floatLeft"] >= 8 and m["floatRight"] <= vw - 8, m
                        assert m["pillW"] > 80 and m["pillH"] >= 30 and m["dismissW"] >= 28, m
                        assert "Update available" in m["pillText"], m
                        for k in ("label", "info", "settings", "feedback"):
                            assert k in m["boxes"] and m["boxes"][k]["w"] > 20, (vw, theme, k, m["boxes"])
                            assert m["boxes"][k]["right"] <= vw + 0.5, (vw, theme, k, m["boxes"])
                        if vw == 443:
                            await snap(f"update_443x511_{theme}.png")

                # 1b. Zero vertical flow space consumed on Usage window (443x511 & 1440x900, Light & Dark):
                #     Update FAB floats out-of-flow (position: fixed) with identical Usage & Quota header
                #     Y-offset and #stage top/scrollTop whether shown or dismissed, and zero overlap.
                for vw_u, vh_u, mob_u in [(443, 511, True), (1440, 900, False)]:
                    await call("Emulation.setTouchEmulationEnabled", {"enabled": mob_u, "maxTouchPoints": 5} if mob_u else {"enabled": False})
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vw_u, "height": vh_u, "deviceScaleFactor": 2 if mob_u else 1, "mobile": mob_u, "hasTouch": mob_u,
                    })
                    await ev("window.sessionStorage.removeItem('imp.dismissedUpdateKeys')")
                    await call("Page.navigate", {"url": f"{URL_RO}?window=Usage"})
                    await wait_for_pill()
                    for _ in range(50):
                        uq_ready = await ev("Boolean(document.querySelector('#stage .uq-header'))")
                        if uq_ready:
                            break
                        await asyncio.sleep(0.1)
                    assert uq_ready, f"Usage & Quota header did not render at {vw_u}x{vh_u}"
                    await asyncio.sleep(0.2)
                    shown = None
                    for theme in ("light", "dark"):
                        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                        await asyncio.sleep(0.15)
                        shown = await ev("""(() => {
                            const host = document.getElementById('impFloatingUpdateHost');
                            const floatWrap = host?.querySelector('.w-update-pill-float');
                            const stage = document.getElementById('stage');
                            const hdr = document.querySelector('header');
                            const uqHdr = document.querySelector('#stage .uq-header');
                            const uqTitle = document.querySelector('#stage .uq-title');
                            const hr = hdr?.getBoundingClientRect();
                            const fr = floatWrap?.getBoundingClientRect();
                            const sr = stage?.getBoundingClientRect();
                            const ur = uqHdr?.getBoundingClientRect();
                            const tr = uqTitle?.getBoundingClientRect();
                            const overlapsRect = (a, b) => Boolean(a && b && a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top);
                            const tabOverlap = Array.from(document.querySelectorAll('#stage .uq-header .imp-tab, #stage .uq-tw-strip button')).some((el) => overlapsRect(fr, el.getBoundingClientRect()));
                            return {
                                hostPos: host ? getComputedStyle(host).position : '',
                                stagePadTop: stage ? getComputedStyle(stage).paddingTop : '',
                                stageTop: sr ? Math.round(sr.top * 10) / 10 : -1,
                                uqHdrTop: ur ? Math.round(ur.top * 10) / 10 : -1,
                                uqTitleTop: tr ? Math.round(tr.top * 10) / 10 : -1,
                                scrollTop: document.scrollingElement ? document.scrollingElement.scrollTop : 0,
                                overlapHdr: overlapsRect(fr, hr),
                                overlapUqHdr: overlapsRect(fr, ur) || tabOverlap,
                                floatBottom: fr ? Math.round(fr.bottom * 10) / 10 : -1,
                                innerH: window.innerHeight,
                            };
                        })()""")
                        assert shown["hostPos"] == "fixed", (vw_u, theme, shown)
                        assert shown["stagePadTop"] == "0px", f"Update FAB consumed #stage padding-top ({vw_u}x{vh_u}): {shown}"
                        assert not shown["overlapHdr"], f"Update FAB overlaps <header> ({vw_u}x{vh_u}): {shown}"
                        assert not shown["overlapUqHdr"], f"Update FAB overlaps Usage & Quota header/tabs ({vw_u}x{vh_u}): {shown}"
                        assert shown["floatBottom"] <= shown["innerH"] - 4, (vw_u, theme, shown)
                        await snap(f"update_usage_{vw_u}x{vh_u}_{theme}.png")

                    # Dismiss and verify Usage & Quota header Y-offset & #stage top stay identical (0px shift).
                    await ev("document.querySelector('#impFloatingUpdateHost .w-update-pill-dismiss').click()")
                    for _ in range(30):
                        if await ev("Boolean(document.getElementById('impFloatingUpdateHost')?.hidden)"):
                            break
                        await asyncio.sleep(0.05)
                    await asyncio.sleep(0.2)
                    hidden_metrics = await ev("""(() => {
                        const stage = document.getElementById('stage');
                        const uqHdr = document.querySelector('#stage .uq-header');
                        const uqTitle = document.querySelector('#stage .uq-title');
                        return {
                            stageTop: stage ? Math.round(stage.getBoundingClientRect().top * 10) / 10 : -1,
                            uqHdrTop: uqHdr ? Math.round(uqHdr.getBoundingClientRect().top * 10) / 10 : -1,
                            uqTitleTop: uqTitle ? Math.round(uqTitle.getBoundingClientRect().top * 10) / 10 : -1,
                            scrollTop: document.scrollingElement ? document.scrollingElement.scrollTop : 0,
                        };
                    })()""")
                    assert abs(shown["stageTop"] - hidden_metrics["stageTop"]) <= 0.5, (vw_u, shown, hidden_metrics)
                    assert abs(shown["uqHdrTop"] - hidden_metrics["uqHdrTop"]) <= 0.5, (vw_u, shown, hidden_metrics)
                    assert abs(shown["uqTitleTop"] - hidden_metrics["uqTitleTop"]) <= 0.5, (vw_u, shown, hidden_metrics)
                    assert shown["scrollTop"] == hidden_metrics["scrollTop"], (vw_u, shown, hidden_metrics)

                # Restore mobile touch + dismissed state & navigate back for part 2.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await ev("window.sessionStorage.removeItem('imp.dismissedUpdateKeys')")
                await call("Page.navigate", {"url": URL_RO})
                await wait_for_pill()

                # 2. Dismiss (x) hides the floating pill for the current version, and a newer version re-shows it;
                #    then tap-to-refresh triggers hard refresh on Server A (can_apply = false).
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                })
                await ev("window.IMP.setTheme('light')")
                await asyncio.sleep(0.15)
                await ev("document.querySelector('#impFloatingUpdateHost .w-update-pill-dismiss').click()")
                for _ in range(30):
                    hid = await ev("Boolean(document.getElementById('impFloatingUpdateHost')?.hidden)")
                    if hid:
                        break
                    await asyncio.sleep(0.05)
                assert hid, "Clicking dismiss (x) did not hide #impFloatingUpdateHost"
                info_dot = await ev("document.getElementById('infoBtn')?.dataset.updateAvailable")
                assert info_dot == "1", f"Expected #infoBtn update-available dot to remain active after pill dismiss: {info_dot}"
                await snap("update_443x511_dismissed.png")

                # Re-emitting the same update version stays dismissed; a newer version re-surfaces it.
                await ev("""window.dispatchEvent(new CustomEvent('imp-update-status', {
                    detail: { available: true, current: 'cl/1038775866', latest: 'cl/1038821789', channel: 'head' }
                }))""")
                await asyncio.sleep(0.1)
                assert await ev("Boolean(document.getElementById('impFloatingUpdateHost')?.hidden)")

                # Clear dismissed state via Check for Updates (or newer status) and verify tap-to-refresh reloads.
                await ev("window.sessionStorage.removeItem('imp.dismissedUpdateKeys')")
                await ev("""(() => {
                    const prev = window.IMP_PLUGIN_BAR_DATA();
                    const nextUpd = { ...(prev.updateStatus || {}), available: true, latest: 'cl/1039999999', channel: 'head', can_apply: false };
                    const orig = window.IMP_PLUGIN_BAR_DATA;
                    window.IMP_PLUGIN_BAR_DATA = () => ({ ...orig(), updateStatus: nextUpd });
                    window.dispatchEvent(new CustomEvent('imp-update-status', { detail: nextUpd }));
                })()""")
                await wait_for_pill()
                await snap("update_443x511_reshown.png")

                await ev("window.__impBeforeReload = 1; document.getElementById('impUpdatePill').click()")
                for _ in range(50):
                    reloaded = False
                    try:
                        reloaded = await ev("document.readyState === 'complete' && Boolean(window.IMP && !window.__impBeforeReload && document.querySelector('.w-omni-btn') && document.getElementById('settingsBtn'))")
                    except Exception:
                        reloaded = False
                    if reloaded:
                        break
                    await asyncio.sleep(0.1)
                assert reloaded, "Tapping #impUpdatePill on non-applyable update did not trigger refresh"

                # Wait for Server A's real update_status (cl/1038821789) via Check for Updates,
                # then click #impUpdatePill for cl/1038821789 itself and assert it refreshes AND stays
                # dismissed across reload even though Server A still reports cl/1038821789.
                await ev("window.IMP_OPEN_UPDATE_DIALOG?.({ mode: 'inspect' })")
                await asyncio.sleep(0.15)
                await ev("document.querySelector('imp-popup.is-open [data-action=\"update-check\"]')?.click()")
                await wait_for_pill()
                await ev("document.querySelector('imp-popup.is-open .w-popup-close, imp-popup.is-open button[aria-label=\"Close\"]')?.click()")
                await asyncio.sleep(0.15)

                await ev("window.__impBeforeReload2 = 1; document.getElementById('impUpdatePill').click()")
                for _ in range(50):
                    reloaded2 = False
                    try:
                        reloaded2 = await ev("document.readyState === 'complete' && Boolean(window.IMP && window.IMP_OPEN_UPDATE_DIALOG && !window.__impBeforeReload2 && document.querySelector('.w-omni-btn') && document.getElementById('settingsBtn'))")
                    except Exception:
                        reloaded2 = False
                    if reloaded2:
                        break
                    await asyncio.sleep(0.1)
                assert reloaded2, "Tapping #impUpdatePill for server-backed cl/1038821789 did not trigger refresh"

                for _ in range(50):
                    hydrated = await ev("window.IMP_PLUGIN_BAR_DATA?.()?.updateStatus?.latest === 'cl/1038821789'")
                    if hydrated:
                        break
                    await asyncio.sleep(0.1)
                assert hydrated, "Reloaded page never hydrated Server A update_status cl/1038821789"
                await asyncio.sleep(0.25)

                post_click_state = await ev("""(() => {
                    const host = document.getElementById('impFloatingUpdateHost');
                    const pill = document.getElementById('impUpdatePill');
                    return {
                        hostPresent: Boolean(host),
                        hostHidden: !host || Boolean(host.hidden),
                        pillVisible: Boolean(pill && host && !host.hidden && pill.getBoundingClientRect().width > 0),
                        dismissed: window.sessionStorage.getItem('imp.dismissedUpdateKeys') || '',
                        latest: window.IMP_PLUGIN_BAR_DATA?.()?.updateStatus?.latest || '',
                    };
                })()""")
                assert post_click_state["hostHidden"] and not post_click_state["pillVisible"], f"Update pill stayed visible after clicking Update to refresh: {post_click_state}"
                assert "upd:cl/1038821789|head" in post_click_state["dismissed"], post_click_state
                await snap("update_443x511_after_click_refresh_dismissed.png")

                # Explicit Check for Updates clears dismissed keys and re-surfaces cl/1038821789.
                await ev("window.IMP_OPEN_UPDATE_DIALOG?.({ mode: 'inspect' })")
                await asyncio.sleep(0.15)
                await ev("document.querySelector('imp-popup.is-open [data-action=\"update-check\"]')?.click()")
                await wait_for_pill()
                await ev("document.querySelector('imp-popup.is-open .w-popup-close, imp-popup.is-open button[aria-label=\"Close\"]')?.click()")
                await asyncio.sleep(0.15)

                # 3. Desktop 1440x900 (Light & Dark) on Server B ([upgrade].enabled = true, can_apply = true):
                #    verify centered floating capsule + tapping opens One-Way Door Update & Hot-Restart dialog.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False,
                })
                await call("Page.navigate", {"url": URL_RW})
                await wait_for_pill()
                for theme in ("light", "dark"):
                    await ev(f"window.IMP.setTheme({json.dumps(theme)})")
                    await asyncio.sleep(0.15)
                    dm = await ev("""(() => {
                        const hdr = document.querySelector('header');
                        const hr = hdr?.getBoundingClientRect();
                        const floatWrap = document.querySelector('#impFloatingUpdateHost .w-update-pill-float');
                        const fr = floatWrap.getBoundingClientRect();
                        const p = document.getElementById('impUpdatePill');
                        const pr = p.getBoundingClientRect();
                        const infoBtn = document.getElementById('infoBtn');
                        const ir = infoBtn?.getBoundingClientRect();
                        const floatCenter = (fr.left + fr.right) / 2;
                        return {
                            scrollW: document.documentElement.scrollWidth,
                            innerW: window.innerWidth,
                            inHeader: Boolean(document.querySelector('header #impUpdatePill')),
                            hasInfoBtn: Boolean(infoBtn && ir && ir.width >= 24 && ir.height >= 24),
                            infoUpdateDot: infoBtn?.dataset.updateAvailable || '',
                            floatTop: Math.round(fr.top),
                            hdrBottom: hr ? Math.round(hr.bottom) : 0,
                            centerDelta: Math.round(Math.abs(floatCenter - window.innerWidth / 2) * 10) / 10,
                            pillW: Math.round(pr.width),
                            pillH: Math.round(pr.height),
                            text: p.textContent.trim(),
                        };
                    })()""")
                    assert dm["scrollW"] <= dm["innerW"], dm
                    assert not dm["inHeader"], dm
                    assert dm["hasInfoBtn"] and dm["infoUpdateDot"] == "1", dm
                    assert dm["floatTop"] >= dm["hdrBottom"] + 4, dm
                    assert dm["centerDelta"] <= 2.5, dm
                    assert 28 <= dm["pillH"] <= 38 and dm["pillW"] <= 360, dm
                    assert "Update available" in dm["text"] and "cl/1038821789" in dm["text"], dm
                    await snap(f"update_1440x900_{theme}.png")

                    # Clicking top-right Info icon opens Impromptu Info popover with live running vs latest CL + ui_version + boot_id.
                    await ev("document.getElementById('infoBtn').click()")
                    await asyncio.sleep(0.2)
                    info_dlg = await ev("""(async () => {
                        const st = await (await fetch('/api/state')).json();
                        const popup = document.querySelector('imp-popup.is-open');
                        const title = popup?.querySelector('.imp-popup-title')?.textContent?.trim() || '';
                        const dlg = popup?.querySelector('[data-info-dialog="1"]');
                        const rows = {};
                        dlg?.querySelectorAll('.imp-kv-row').forEach((r) => {
                            const k = r.querySelector('.imp-kv-key')?.textContent?.trim() || '';
                            const v = r.querySelector('.imp-kv-val')?.textContent?.trim() || '';
                            if (k) rows[k] = v;
                        });
                        const logBox = dlg?.querySelector('.w-update-log-box');
                        const bannerTexts = Array.from(dlg?.querySelectorAll('.imp-banner') || []).map((b) => b.textContent?.trim() || '');
                        const detailsEl = dlg?.querySelector('[data-update-details="1"]');
                        const advEl = dlg?.querySelector('[data-update-advanced="1"]');
                        const primaryBtns = dlg?.querySelectorAll('.w-update-actions-primary button') || [];
                        return {
                            open: Boolean(popup && dlg),
                            title,
                            rows,
                            logBoxHidden: Boolean(logBox?.hidden),
                            bannerCount: bannerTexts.length,
                            detailsCollapsed: Boolean(detailsEl && !detailsEl.open),
                            advCollapsed: Boolean(advEl && !advEl.open),
                            primaryBtnCount: primaryBtns.length,
                            apiBootId: st.boot_id || '',
                            apiUiVersion: st.ui_version || '',
                        };
                    })()""")
                    assert info_dlg["open"] and info_dlg["title"] == "Impromptu Info", info_dlg
                    assert info_dlg["logBoxHidden"], f"Empty log box must be hidden when idle: {info_dlg}"
                    assert info_dlg["bannerCount"] == 0, f"Redundant banner should be hidden in idle inspect mode: {info_dlg}"
                    assert info_dlg["detailsCollapsed"], f"Technical details should be collapsed by default: {info_dlg}"
                    assert info_dlg["advCollapsed"], f"Advanced menu should be collapsed by default: {info_dlg}"
                    assert info_dlg["primaryBtnCount"] == 1, f"Expected single primary CTA: {info_dlg}"
                    assert info_dlg["rows"].get("Running Version") == "cl/1038775866", info_dlg
                    assert info_dlg["rows"].get("Latest Version") == "cl/1038821789", info_dlg
                    assert "Update available" in info_dlg["rows"].get("Status", ""), info_dlg
                    assert info_dlg["apiUiVersion"] and info_dlg["rows"].get("UI Version") == info_dlg["apiUiVersion"], info_dlg
                    assert info_dlg["apiBootId"] and info_dlg["rows"].get("Boot ID") == info_dlg["apiBootId"], info_dlg
                    await snap(f"info_1440x900_{theme}.png")
                    await ev("document.querySelector('imp-popup.is-open .imp-popup-close')?.click()")
                    await asyncio.sleep(0.15)

                # Verify active updating state renders spinning pill, animated spinner card, stage strip,
                # live elapsed timer, and buffered log lines (both dark desktop & light mobile).
                await ev("window.IMP.setTheme('dark')")
                await ev("""(() => {
                    const prev = window.IMP_PLUGIN_BAR_DATA;
                    window.__origBarData = prev;
                    const busyStatus = {
                        available: true,
                        status: 'updating',
                        stage: 'building',
                        started_at_ms: Date.now() - 14000,
                        current: 'rev/100',
                        latest: 'rev/101',
                        channel: 'head',
                        can_apply: false,
                        logs: ['Syncing workspace to rev/101...', 'Compiling ui binaries...'],
                    };
                    window.IMP_PLUGIN_BAR_DATA = () => ({
                        ...prev(),
                        updateStatus: busyStatus,
                        upgradeLogs: busyStatus.logs,
                    });
                    window.dispatchEvent(new CustomEvent('imp-update-status', { detail: busyStatus }));
                })()""")
                await asyncio.sleep(0.15)
                updating_pill = await ev("""(() => {
                    const pill = document.getElementById('impUpdatePill');
                    const spinIcon = pill?.querySelector('.imp-icon-spin');
                    return {
                        text: pill?.textContent?.trim() || '',
                        disabled: Boolean(pill?.disabled),
                        hasSpinIcon: Boolean(spinIcon),
                    };
                })()""")
                assert not updating_pill["disabled"] and updating_pill["hasSpinIcon"], updating_pill
                assert "Building…" in updating_pill["text"], updating_pill
                await ev("document.getElementById('impUpdatePill').click()")
                await asyncio.sleep(0.2)
                updating_dlg = await ev("""(() => {
                    const p = document.querySelector('imp-popup.is-open [data-update-dialog="1"]');
                    const card = p?.querySelector('[data-update-progress="1"] imp-state-card.is-loading');
                    const spinSvg = card?.querySelector('.imp-state-icon svg.is-spin');
                    const stages = {};
                    p?.querySelectorAll('.w-update-stage').forEach((s) => {
                        stages[s.dataset.stage || ''] = s.className;
                    });
                    const logBox = p?.querySelector('.w-update-log-box');
                    const elapsed = p?.querySelector('[data-update-elapsed="1"]')?.textContent?.trim() || '';
                    return {
                        hasSpinnerCard: Boolean(card && spinSvg),
                        title: card?.querySelector('.imp-state-title')?.textContent?.trim() || '',
                        elapsed,
                        stages,
                        logHidden: Boolean(logBox?.hidden),
                        logText: logBox?.innerText || '',
                    };
                })()""")
                assert updating_dlg["hasSpinnerCard"], f"Expected animated loading spinner card: {updating_dlg}"
                assert "Rebuilding" in updating_dlg["title"], updating_dlg
                assert updating_dlg["elapsed"] and updating_dlg["elapsed"].endswith("s"), updating_dlg
                assert "is-done" in updating_dlg["stages"].get("syncing", ""), updating_dlg
                assert "is-active" in updating_dlg["stages"].get("building", ""), updating_dlg
                assert not updating_dlg["logHidden"] and "Compiling ui binaries" in updating_dlg["logText"], updating_dlg
                assert await ev("Boolean(document.querySelector('[data-update-stream].mono'))"), "StreamLog should preserve mono class"
                await snap("update_1440x900_updating_dark.png")
                await ev("document.querySelector('imp-popup.is-open .imp-popup-close')?.click()")
                await asyncio.sleep(0.15)
                # Also verify 443x511 mobile viewport (light inspect + dark updating) has zero overflow and collapsed disclosure.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                })
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True})
                await asyncio.sleep(0.15)
                await ev("document.getElementById('impUpdatePill').click()")
                await asyncio.sleep(0.2)
                mob_updating = await ev("""(() => {
                    const p = document.querySelector('imp-popup.is-open [data-update-dialog="1"]');
                    const card = p?.querySelector('[data-update-progress="1"] imp-state-card.is-loading');
                    const spinSvg = card?.querySelector('.imp-state-icon svg.is-spin');
                    const detailsEl = p?.querySelector('[data-update-details="1"]');
                    return {
                        scrollW: document.documentElement.scrollWidth,
                        innerW: window.innerWidth,
                        hasSpinner: Boolean(card && spinSvg),
                        detailsCollapsed: Boolean(detailsEl && !detailsEl.open),
                    };
                })()""")
                assert mob_updating["scrollW"] <= mob_updating["innerW"], mob_updating
                assert mob_updating["hasSpinner"] and mob_updating["detailsCollapsed"], mob_updating
                await snap("update_443x511_updating_dark.png")
                await ev("document.querySelector('imp-popup.is-open .imp-popup-close')?.click()")
                await asyncio.sleep(0.15)

                # Restore original bar data adapter before testing live /api/restart flow.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False,
                })
                await ev("""(() => {
                    if (window.__origBarData) {
                        window.IMP_PLUGIN_BAR_DATA = window.__origBarData;
                        delete window.__origBarData;
                    }
                    window.dispatchEvent(new CustomEvent('imp-update-status', { detail: window.IMP_PLUGIN_BAR_DATA().updateStatus }));
                })()""")
                await wait_for_pill()
                await ev("window.IMP.setTheme('light')")
                # Verify runtime_updates syncFromServerStatus updates snapshot logs across polls and clears on idle.
                ru_js = open(RUNTIME_UPDATES_JS_PATH, "r", encoding="utf-8").read()
                snap_res = await ev(f"""(() => {{
                    (0, eval)({json.dumps(ru_js)});
                    const rt = window.IMP_INIT_UPDATES({{
                        getStoreState: () => ({{}}),
                        getInitialUiVersion: () => 'v1',
                        refreshStoreState: async () => {{}},
                        closeStoreEvents: () => {{}},
                        clearWarmStateCache: () => {{}},
                        connectStoreEvents: () => {{}},
                        api: async () => ({{ ok: true, data: {{}} }}),
                        toast: () => {{}},
                    }});
                    delete window.IMP_INIT_UPDATES;
                    rt.syncFromServerStatus({{ status: 'updating', stage: 'syncing', logs: ['Background sync: syncing...'] }});
                    const s1 = rt.getUpgradeLogs();
                    rt.syncFromServerStatus({{ status: 'updating', stage: 'staging', logs: ['Background sync: verifying dev candidate'] }});
                    const s2 = rt.getUpgradeLogs();
                    rt.syncFromServerStatus({{ status: 'up_to_date', logs: [] }});
                    const s3 = rt.getUpgradeLogs();
                    return {{ s1, s2, s3 }};
                }})()""")
                assert snap_res["s1"] == ["Background sync: syncing..."], snap_res
                assert snap_res["s2"] == ["Background sync: verifying dev candidate"], snap_res
                assert snap_res["s3"] == [], snap_res
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                })
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True})
                await ev("window.IMP_OPEN_UPDATE_DIALOG?.({ mode: 'inspect', view: 'info' })")
                await asyncio.sleep(0.2)
                mob_info = await ev("""(() => {
                    const p = document.querySelector('imp-popup.is-open [data-update-dialog="1"]');
                    return {
                        scrollW: document.documentElement.scrollWidth,
                        innerW: window.innerWidth,
                        advCollapsed: Boolean(p?.querySelector('[data-update-advanced="1"]:not([open])')),
                        primaryBtns: p?.querySelectorAll('.w-update-actions-primary button').length || 0,
                    };
                })()""")
                assert mob_info["scrollW"] <= mob_info["innerW"], mob_info
                assert mob_info["advCollapsed"] and mob_info["primaryBtns"] == 1, mob_info
                await snap("info_443x511_light.png")
                await ev("document.querySelector('imp-popup.is-open .imp-popup-close')?.click()")
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False,
                })
                await asyncio.sleep(0.15)

                # Verify tapping pill opens One-Way Door confirm step for Update & Hot Restart,
                # plus Hot Restart UI Server double-click / re-entrancy protection.
                await ev("window.IMP.setTheme('light')")
                await ev("document.getElementById('impUpdatePill').click()")
                await asyncio.sleep(0.2)
                dlg_rw = await ev("""(() => {
                    const p = document.querySelector('imp-popup.is-open [data-update-dialog="1"]');
                    return {
                        text: p?.innerText || '',
                        hasConfirm: Boolean(p?.querySelector('[data-action="confirm-update-restart"]')),
                    };
                })()""")
                assert dlg_rw["hasConfirm"] and "Confirm One-Way Action" in dlg_rw["text"], dlg_rw
                await snap("update_1440x900_confirm_dialog.png")

                # Confirm Hot Restart Server via One-Way Door flow:
                # 1) clicking confirm immediately disables the button + sets upgradeBusy
                # 2) concurrent restartServer() call fails cleanly without clearing upgradeBusy
                # 3) /api/restart completes with Hot-restarting UI server log line.
                await ev("""document.querySelector('imp-popup.is-open [data-action="update-back"]').click()""")
                await asyncio.sleep(0.1)
                await ev("""document.querySelector('imp-popup.is-open [data-action="update-hot-restart"]').click()""")
                await asyncio.sleep(0.1)
                reent = await ev("""(async () => {
                    const btn = document.querySelector('imp-popup.is-open [data-action="confirm-hot-restart"]');
                    if (!btn) return null;
                    btn.click();
                    const btnAfter = document.querySelector('imp-popup.is-open [data-action="confirm-hot-restart"]');
                    const dup = await window.IMP_PLUGIN_BAR_DATA().restartServer();
                    return {
                        disabledImmediately: Boolean(btnAfter?.disabled),
                        busyImmediately: Boolean(window.IMP_PLUGIN_BAR_DATA().upgradeBusy),
                        dupOk: dup?.ok,
                        dupErr: dup?.error || '',
                    };
                })()""")
                assert reent is not None, "Expected Confirm Hot Restart One-Way Door button"
                assert reent["disabledImmediately"] and reent["busyImmediately"], reent
                assert reent["dupOk"] is False and "already in progress" in reent["dupErr"], reent
                for _ in range(40):
                    done = await ev("""(() => {
                        const s = document.querySelector('[data-update-stream]');
                        const txt = s ? s.innerText : '';
                        return txt.includes('Hot-restarting UI server');
                    })()""")
                    if done:
                        break
                    await asyncio.sleep(0.1)
                assert done, "Expected Hot-restarting UI server log line after confirming /api/restart"

                assert not errs, f"JS exceptions: {errs}"
        finally:
            proc.terminate()
            proc.wait(timeout=5)

asyncio.run(main())
"##;

    let url_ro = format!("http://{}/", u_ro.addr);
    let url_rw = format!("http://{}/", u_rw.addr);
    let runtime_updates_js = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/dist/runtime_updates.js")
        .display()
        .to_string();
    let Some(out) = run_cdp_python_script(py, &[&url_ro, &url_rw, &runtime_updates_js]).await else {
        u_ro.end().await;
        u_rw.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP update pill & menu test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u_ro.end().await;
    u_rw.end().await;
}

#[tokio::test] // allow_core_test
async fn hot_reload_auto_refresh_idle_and_typing_guard_cdp() {
    if !require_chrome_or_skip("mobile_topbar_forehead_test") {
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let fe = tmp.path().join("fe");
    std::fs::create_dir_all(&fe).unwrap();
    let src_tokens = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/tokens.css");
    let tokens_dst = fe.join("tokens.css");
    let base_tokens = std::fs::read_to_string(&src_tokens).unwrap();
    std::fs::write(&tokens_dst, &base_tokens).unwrap();

    let fe_cfg = fe.clone();
    let u = Ui::start_cfg("hr_auto_cdp.db", move |mut c| {
        c.hot_reload = true;
        c.frontend_dir = Some(fe_cfg.clone());
        c
    })
    .await;

    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]
TOKENS_PATH = sys.argv[2]

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1280,800", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(60):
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
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setFocusEmulationEnabled", {"enabled": True})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    ex = r.get("exceptionDetails")
                    assert not ex, ex
                    return r.get("result", {}).get("value")

                # Wait for initial SSE connection & bar feature load.
                for _ in range(50):
                    ready = await ev("Boolean(window.IMP && window.IMP_BAR && window.IMP.state()?.hot_reload === true)")
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "UI did not finish initializing"
                await asyncio.sleep(0.5)
                await ev("window.__impReloadEpoch = 1")

                # 1. Idle hot-reload: touch tokens.css -> auto-refreshes cleanly
                with open(TOKENS_PATH, "a") as f:
                    f.write("\n/* hot-reload-cdp-1 */\n")
                    f.flush()
                    os.fsync(f.fileno())
                reloaded1 = False
                for _ in range(60):
                    try:
                        reloaded1 = await ev("Boolean(window.IMP && window.IMP_BAR && !window.__impReloadEpoch)")
                    except Exception:
                        reloaded1 = False
                    if reloaded1:
                        break
                    await asyncio.sleep(0.15)
                if not reloaded1:
                    tok_disk_len = os.path.getsize(TOKENS_PATH)
                    diag1 = await ev("""(async () => ({
                        url: window.location.href,
                        liveApiVer: (await fetch('/api/state').then(r => r.json())).ui_version,
                        tokensHttpLen: (await fetch('/tokens.css', {cache:'no-store'}).then(r => r.text())).length,
                        stateVer: window.IMP?.state?.()?.ui_version,
                        metaVer: document.querySelector('meta[name="store-ui-version"]')?.getAttribute('content'),
                        barData: window.IMP_PLUGIN_BAR_DATA?.(),
                    }))()""")
                    raise AssertionError(f"Idle page did not auto-refresh on hot reload: tok_path={TOKENS_PATH} tok_disk_len={tok_disk_len} diag={diag1} errs={errs}")

                # Wait for reloaded page to finish booting.
                for _ in range(50):
                    try:
                        ready2 = await ev("Boolean(window.IMP && window.IMP_BAR && window.IMP.state()?.hot_reload === true)")
                    except Exception:
                        ready2 = False
                    if ready2:
                        break
                    await asyncio.sleep(0.1)
                assert ready2
                await asyncio.sleep(0.5)
                await ev("window.__impReloadEpoch = 2")

                # 2. Active typing guard: focus non-empty textarea -> hot-reload defers & surfaces floating pill,
                #    then clearing/submitting the input triggers auto-refresh cleanly.
                await ev("""(() => {
                    const ta = document.createElement('textarea');
                    ta.id = 'cdpDraftInput';
                    ta.value = 'unsaved user draft';
                    document.body.appendChild(ta);
                    ta.focus();
                })()""")
                with open(TOKENS_PATH, "a") as f:
                    f.write("\n/* hot-reload-cdp-2 */\n")
                    f.flush()
                    os.fsync(f.fileno())

                pill_seen = False
                for _ in range(60):
                    st = await ev("""(() => {
                        const p = document.getElementById('impUpdatePill');
                        const host = document.getElementById('impFloatingUpdateHost');
                        return {
                            epoch: window.__impReloadEpoch || null,
                            pillVisible: Boolean(p && host && !host.hidden && p.getBoundingClientRect().width > 0),
                            pillText: p ? p.textContent.trim() : '',
                        };
                    })()""")
                    assert st["epoch"] == 2, f"Reloaded while user was actively typing! {st}"
                    if st["pillVisible"] and "Update ready" in st["pillText"]:
                        pill_seen = True
                        break
                    await asyncio.sleep(0.15)
                assert pill_seen, "Expected floating pill to show 'Update ready' while typing deferred reload"

                # Clicking x Dismiss via real pointer event while typing must hide the pill WITHOUT blurring/reloading
                # or wiping the unsaved draft.
                drect = await ev("""(() => {
                    const btn = document.querySelector('#impFloatingUpdateHost .w-update-pill-dismiss');
                    const r = btn.getBoundingClientRect();
                    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
                })()""")
                await call("Input.dispatchMouseEvent", {
                    "type": "mousePressed", "x": drect["x"], "y": drect["y"], "button": "left", "clickCount": 1,
                })
                await call("Input.dispatchMouseEvent", {
                    "type": "mouseReleased", "x": drect["x"], "y": drect["y"], "button": "left", "clickCount": 1,
                })
                await asyncio.sleep(0.35)
                after_dismiss = await ev("""(() => ({
                    epoch: window.__impReloadEpoch || null,
                    hostHidden: Boolean(document.getElementById('impFloatingUpdateHost')?.hidden),
                    activeId: document.activeElement?.id || null,
                    draft: document.getElementById('cdpDraftInput')?.value || '',
                }))()""")
                assert after_dismiss["epoch"] == 2, f"Dismissing pill while typing triggered reload! {after_dismiss}"
                assert after_dismiss["hostHidden"], f"Dismiss button did not hide pill: {after_dismiss}"
                assert after_dismiss["activeId"] == "cdpDraftInput", f"Dismiss stole focus from active input: {after_dismiss}"
                assert after_dismiss["draft"] == "unsaved user draft", after_dismiss

                # Clear input (e.g. submit) without even blurring -> triggers auto-refresh cleanly.
                await ev("""(() => {
                    const ta = document.getElementById('cdpDraftInput');
                    ta.value = '';
                    ta.dispatchEvent(new Event('input', { bubbles: true }));
                })()""")
                reloaded2 = False
                for _ in range(50):
                    try:
                        reloaded2 = await ev("Boolean(window.IMP && window.IMP_BAR && !window.__impReloadEpoch)")
                    except Exception:
                        reloaded2 = False
                    if reloaded2:
                        break
                    await asyncio.sleep(0.15)
                if not reloaded2:
                    diag2 = await ev("""(() => ({
                        epoch: window.__impReloadEpoch || null,
                        activeId: document.activeElement?.id || document.activeElement?.tagName || null,
                        taVal: document.getElementById('cdpDraftInput')?.value,
                        barData: window.IMP_PLUGIN_BAR_DATA?.(),
                        pillText: document.getElementById('impUpdatePill')?.textContent,
                    }))()""")
                    raise AssertionError(f"Page did not auto-refresh after active input cleared: diag={diag2} errs={errs}")
                assert not errs, f"JS exceptions: {errs}"
        finally:
            proc.terminate()
            proc.wait(timeout=5)

asyncio.run(main())
"##;

    let url = format!("http://{}/", u.addr);
    let tokens_arg = tokens_dst.display().to_string();
    let Some(out) = run_cdp_python_script(py, &[&url, &tokens_arg]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP hot-reload auto-refresh test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
