//! Headless Chrome CDP E2E tests for uniform floating `TMUX_WIDGETS` chrome
//! (`toast`, `popup`, `update-pill`, `window-bar` / `nav-trail`) and breadcrumb `Back`
//! / history jump polish (`TODO.md #19`).

mod common;

use common::{run_cdp_python_script, upsert_agent, Ui};

#[tokio::test]
async fn floating_chrome_widgets_and_breadcrumb_back_history_e2e() {
    let (ui, _path, _store) = Ui::start_seeded(
        "floating_chrome.db",
        |s, _| {
            upsert_agent(s, "w1", "worker", None, None, None);
        },
        |c| c,
    )
    .await;
    let _ = ui.req("GET", "/api/state", None, 200).await;
    let url = format!("http://{}/", ui.addr);

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]
CHROME_BIN = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            CHROME_BIN, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,960", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            targets = None
            for _ in range(80):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            page = next(t for t in targets if t.get("type") == "page")
            async with websockets.connect(page["webSocketDebuggerUrl"], max_size=8_000_000) as ws:
                cid = 0
                async def send(method, params=None):
                    nonlocal cid
                    cid += 1
                    rid = cid
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == rid:
                            return msg.get("result", {})

                async def ev(expr):
                    r = await send("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, f"JS exception: {r}"
                    return r.get("result", {}).get("value")

                # Wait for bar & floating widgets to hydrate.
                ready = False
                for _ in range(100):
                    ready = await ev("""Boolean(
                      window.IMP?.toast && window.IMP?.popup && window.IMP_NAV &&
                      document.querySelector('#floatingLayer [data-widget-kind="toast"]') &&
                      document.querySelector('#floatingLayer [data-widget-kind="update-pill"]') &&
                      document.querySelector('header button[data-action="nav-back"]') &&
                      document.querySelectorAll('header .w-win-tab').length >= 3
                    )""")
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "floating widgets / window-bar did not hydrate"

                # 1. Toast renders uniformly inside #floatingLayer [data-widget-kind="toast"] even if
                #    the pre-existing toast host was removed (simulating custom layout without display-floating -t toast).
                await ev("""(() => {
                  document.querySelectorAll('#floatingLayer [data-widget-kind="toast"]').forEach(el => el.remove());
                  window.IMP.toast('Uniform floating toast OK', 'ok', 12000);
                })()""")
                toast_ok = False
                for _ in range(40):
                    toast_ok = await ev("""(() => {
                      const t = document.querySelector('#floatingLayer [data-widget-kind="toast"] .w-toast-stack imp-toast');
                      return Boolean(t && t.textContent === 'Uniform floating toast OK' && !document.getElementById('imp-toast-stack'));
                    })()""")
                    if toast_ok:
                        break
                    await asyncio.sleep(0.05)
                assert toast_ok, "toast did not auto-mount uniformly inside #floatingLayer [data-widget-kind=toast]"
                await ev("document.querySelector('#floatingLayer [data-widget-kind=\"toast\"] imp-toast')?.click()")

                # 2. Visible floating update-pill renders inside #floatingLayer [data-widget-kind="update-pill"]
                #    and survives SSE renderFloating() ticks with tmux-floating-widget metadata!
                await ev("""(() => {
                  const st = window.IMP.state();
                  st.upgrade_enabled = true;
                  st.update_status = { available: true, current: '0.4.0', latest: '0.5.0', kind: 'binary' };
                  window.TMUX_RERENDER?.();
                })()""")
                pill_ok = False
                for _ in range(40):
                    pill_ok = await ev("""(() => {
                      const host = document.querySelector('#floatingLayer [data-widget-kind="update-pill"]');
                      const pill = host?.querySelector('.w-update-pill-float #impUpdatePill');
                      return Boolean(host && !host.hidden && host.classList.contains('tmux-floating-widget') && pill);
                    })()""")
                    if pill_ok:
                        break
                    await asyncio.sleep(0.05)
                assert pill_ok, "visible update-pill did not render inside #floatingLayer [data-widget-kind=update-pill]"

                # 3. Popup mounts inside #floatingLayer [data-widget-kind="popup"], closes cleanly, and
                #    does NOT strand a bogus popup entry on IMP_NAV.trail()!
                trail_before = await ev("window.IMP_NAV.trail().length")
                await ev("window.IMP.popup('nodes', 'Popup Audit', { scope: 'work' })")
                popup_open = False
                for _ in range(60):
                    popup_open = await ev("Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"popup\"] .w-popup-card'))")
                    if popup_open:
                        break
                    await asyncio.sleep(0.1)
                assert popup_open, "popup did not render inside #floatingLayer [data-widget-kind=popup]"
                await ev("document.querySelector('#floatingLayer [data-widget-kind=\"popup\"] [data-action=\"popup-close\"]')?.click()")
                popup_closed = False
                for _ in range(60):
                    popup_closed = await ev("!document.querySelector('#floatingLayer [data-widget-kind=\"popup\"] .w-popup-card')")
                    if popup_closed:
                        break
                    await asyncio.sleep(0.1)
                assert popup_closed, "popup did not close cleanly"
                trail_after_popup = await ev("window.IMP_NAV.trail().length")
                assert trail_after_popup == trail_before, f"popup stranded entry on nav trail: before={trail_before} after={trail_after_popup}"

                # 4. Breadcrumb nav-trail + Back button title/aria-label + history menu Jump & Forward!
                win_ids = await ev("Array.from(document.querySelectorAll('header .w-win-tab')).map(b => b.dataset.windowId).slice(0, 3)")
                assert len(win_ids) >= 3, f"expected >= 3 window tabs, got {win_ids}"
                first_win = await ev("document.querySelector('header .w-win-tab.active')?.dataset.windowId")
                other_wins = [w for w in win_ids if w != first_win][:2]
                for target_w in other_wins:
                    await ev(f"document.querySelector('header .w-win-tab[data-window-id=\"{target_w}\"]')?.click()")
                    for _ in range(50):
                        if await ev(f"document.querySelector('header .w-win-tab.active')?.dataset.windowId === '{target_w}'"):
                            break
                        await asyncio.sleep(0.08)

                nav_state = None
                for _ in range(40):
                    nav_state = await ev("""(() => {
                      const back = document.querySelector('header button[data-action="nav-back"]');
                      const hist = document.querySelector('header button[data-action="nav-trail-history"]');
                      return {
                        disabled: Boolean(back?.disabled),
                        title: back?.title || '',
                        aria: back?.getAttribute('aria-label') || '',
                        histHidden: Boolean(hist?.hidden),
                        histText: (hist?.textContent || '').trim(),
                        trailLen: window.IMP_NAV.trail().length,
                      };
                    })()""")
                    if nav_state and not nav_state["disabled"] and not nav_state["histHidden"] and nav_state["trailLen"] >= 3:
                        break
                    await asyncio.sleep(0.08)
                assert nav_state and not nav_state["disabled"], f"Back button stayed disabled: {nav_state}"
                assert nav_state["title"].startswith("Back to ") and nav_state["aria"] == nav_state["title"], f"Back aria-label/title mismatch: {nav_state}"
                assert not nav_state["histHidden"] and "/" in nav_state["histText"], f"History breadcrumb button missing: {nav_state}"

                # Jump directly back to step 1 (first_win) via history menu!
                await ev("document.querySelector('header button[data-action=\"nav-trail-history\"]')?.click()")
                menu_items = 0
                for _ in range(40):
                    menu_items = await ev("document.querySelectorAll('imp-menu [role=\"menuitem\"]').length")
                    if menu_items >= 3:
                        break
                    await asyncio.sleep(0.05)
                assert menu_items >= 3, f"expected >= 3 nav history menu items, got {menu_items}"
                await ev("""(() => {
                  const items = document.querySelectorAll('imp-menu [role="menuitem"]');
                  items[items.length - 1]?.click();
                })()""")
                jumped = False
                for _ in range(60):
                    if await ev(f"document.querySelector('header .w-win-tab.active')?.dataset.windowId === '{first_win}'"):
                        jumped = True
                        break
                    await asyncio.sleep(0.08)
                assert jumped, f"history menu jump did not return to {first_win}"

                # Verify Forward → entry appears in history menu after jumping back and advances to other_wins[0]!
                await ev("document.querySelector('header button[data-action=\"nav-trail-history\"]')?.click()")
                fwd_clicked = False
                for _ in range(40):
                    fwd_clicked = await ev("""(() => {
                      const items = Array.from(document.querySelectorAll('imp-menu [role="menuitem"]'));
                      const fwd = items.find(el => (el.textContent || '').startsWith('Forward →'));
                      if (fwd) { fwd.click(); return true; }
                      return false;
                    })()""")
                    if fwd_clicked:
                        break
                    await asyncio.sleep(0.05)
                assert fwd_clicked, "Forward → menu item did not appear after jumping back"
                fwd_done = False
                for _ in range(60):
                    if await ev(f"document.querySelector('header .w-win-tab.active')?.dataset.windowId === '{other_wins[0]}'"):
                        fwd_done = True
                        break
                    await asyncio.sleep(0.08)
                assert fwd_done, f"Forward → did not advance to {other_wins[0]}"

                # 5. Verify Slack channel_tag / thread_root_id restore AND null-clearing on Back/Jump!
                slack_emits = await ev("""(async () => {
                  const seen = [];
                  const origFetch = window.fetch.bind(window);
                  window.fetch = (input, init) => {
                    const url = typeof input === 'string' ? input : (input?.url || '');
                    if (url.includes('event') && init?.body) {
                      try {
                        const b = JSON.parse(String(init.body));
                        if (b.kind === 'pane.select') seen.push(b.payload);
                      } catch {}
                    }
                    return origFetch(input, init);
                  };
                  try {
                    const w = document.querySelector('header .w-win-tab.active')?.dataset.windowId;
                    window.IMP_NAV.push({ label: 'Slack root', windowId: w, focusThreadRootId: null });
                    window.IMP_NAV.push({ label: '#general thread', windowId: w, focusChannelTag: 'general', focusThreadRootId: 'post-42' });
                    await window.IMP_NAV.back();
                    await window.IMP_NAV.forward();
                  } finally {
                    window.fetch = origFetch;
                  }
                  return seen;
                })()""")
                assert len(slack_emits) >= 2, f"expected >= 2 pane.select emits for Slack back/forward, got {slack_emits}"
                assert slack_emits[-2].get("channel_tag") is None and slack_emits[-2].get("thread_root_id") is None, f"Back did not explicitly clear Slack channel/thread: {slack_emits}"
                assert slack_emits[-1].get("channel_tag") == "general" and slack_emits[-1].get("thread_root_id") == "post-42", f"Forward did not restore Slack channel/thread: {slack_emits}"

                # 6. Mobile viewport (390x844 <= 768px) hides nav-trail-history cleanly!
                await send("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.1)
                mobile_disp = await ev("getComputedStyle(document.querySelector('header button[data-action=\"nav-trail-history\"]')).display")
                assert mobile_disp == "none", f"nav-trail-history not hidden on mobile viewport: {mobile_disp}"
                await send("Emulation.clearDeviceMetricsOverride")

                print("CDP_FLOATING_CHROME_BACK_OK", json.dumps(nav_state))
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except Exception:
                proc.kill()

asyncio.run(main())
"#;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        ui.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP floating chrome test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("CDP_FLOATING_CHROME_BACK_OK"),
        "missing CDP proof: {stdout}"
    );
    eprintln!("{stdout}");

    ui.end().await;
}

#[tokio::test]
async fn win_tabs_desktop_no_clipping_and_overflow_menu_cdp() {
    let (ui, _path, _store) = Ui::start_seeded(
        "win_tabs_clip.db",
        |s, _| {
            upsert_agent(s, "w1", "worker", None, None, None);
        },
        |c| c,
    )
    .await;
    for name in ["Project Work", "Observatory"] {
        let body = serde_json::json!({ "cmd": "new-window", "name": name }).to_string();
        let res = ui.req("POST", "/tmux/api/cmd", Some(&body), 200).await;
        assert_eq!(res["ok"], true, "new-window {name} failed: {res}");
    }
    let url = format!("http://{}/", ui.addr);

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]
CHROME_BIN = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            CHROME_BIN, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            targets = None
            for _ in range(80):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as resp:
                        targets = json.loads(resp.read().decode())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            page = next(t for t in targets if t.get("type") == "page")
            async with websockets.connect(page["webSocketDebuggerUrl"], max_size=8_000_000) as ws:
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
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, f"JS exception: {r}"
                    return r.get("result", {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.enable")

                for _ in range(80):
                    if await ev("Boolean(document.querySelector('header .w-win-tabs')) && Boolean(window.IMP_NAV)"):
                        break
                    await asyncio.sleep(0.1)

                tab_count = 0
                for _ in range(50):
                    tab_count = await ev("document.querySelectorAll('header .w-win-tab').length") or 0
                    if tab_count >= 9:
                        break
                    await asyncio.sleep(0.1)
                assert tab_count >= 9, f"failed to seed 9 windows, got {tab_count}"

                for vw, vh in [(1440, 900), (1280, 800)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False})
                    await asyncio.sleep(0.25)
                    layout = await ev("""(() => {
                      const tabsEl = document.querySelector('header .w-win-tabs');
                      const pr = tabsEl?.getBoundingClientRect();
                      const clipped = [];
                      const visibleTabs = [];
                      document.querySelectorAll('header .w-win-tab').forEach(el => {
                        const cs = getComputedStyle(el);
                        const r = el.getBoundingClientRect();
                        if (el.hidden || cs.display === 'none' || r.width <= 2) return;
                        visibleTabs.push(el.dataset.windowId);
                        if (pr && (r.right > pr.right + 4 || r.left < pr.left - 4)) {
                          clipped.push({ id: el.dataset.windowId, text: el.textContent.trim(), rRight: r.right, pRight: pr.right });
                        }
                      });
                      const omniLbl = document.querySelector('header .w-omni-btn-label');
                      const fbBtn = document.querySelector('header .w-mobile-feedback-btn');
                      const moreBtn = document.querySelector('header button[data-action="window-overflow-menu"]');
                      return {
                        clipped,
                        visibleCount: visibleTabs.length,
                        scrollW: tabsEl?.scrollWidth || 0,
                        clientW: tabsEl?.clientWidth || 0,
                        omniDisplay: omniLbl ? getComputedStyle(omniLbl).display : 'none',
                        omniText: omniLbl?.textContent?.trim() || '',
                        fbW: fbBtn ? fbBtn.getBoundingClientRect().width : 0,
                        moreHidden: moreBtn ? Boolean(moreBtn.hidden) : true,
                        moreText: moreBtn?.textContent?.trim() || '',
                      };
                    })()""")
                    print(f"WIN_TABS_{vw}x{vh}:", json.dumps(layout))
                    assert not layout["clipped"], f"clipped .w-win-tab at {vw}x{vh}: {layout}"
                    assert layout["scrollW"] <= layout["clientW"], f"win-tabs horizontal spill at {vw}x{vh}: {layout}"
                    assert layout["visibleCount"] >= 5, f"too few visible tabs at {vw}x{vh}: {layout}"
                    assert layout["omniDisplay"] != "none" and layout["omniText"] == "Command", f"Command label missing at {vw}x{vh}: {layout}"
                    if vw == 1440:
                        assert layout["fbW"] >= 70, f"Feedback button < 70px at 1440px: {layout}"

                # Verify overflow +N menu activates a hidden tab and promotes it inline at 1280px.
                has_more = await ev("(() => { const b = document.querySelector('header button[data-action=\"window-overflow-menu\"]'); return b && !b.hidden; })()")
                assert has_more, "expected +N overflow menu at 1280px with 9 windows"
                await ev("document.querySelector('header button[data-action=\"window-overflow-menu\"]')?.click()")
                picked_wid = None
                for _ in range(30):
                    picked_wid = await ev("""(() => {
                      const items = Array.from(document.querySelectorAll('imp-menu [role="menuitem"][data-action="window-overflow-item"]'));
                      if (!items.length) return null;
                      const target = items[items.length - 1];
                      const wid = target.getAttribute('data-window-id');
                      target.click();
                      return wid;
                    })()""")
                    if picked_wid:
                        break
                    await asyncio.sleep(0.05)
                assert picked_wid, "overflow menu did not render window-overflow-item"
                promoted = False
                for _ in range(40):
                    promoted = await ev(f"""(() => {{
                      const tab = document.querySelector('header .w-win-tab[data-window-id="{picked_wid}"]');
                      const tabsEl = document.querySelector('header .w-win-tabs');
                      if (!tab || !tabsEl || tab.hidden || !tab.classList.contains('active')) return false;
                      const pr = tabsEl.getBoundingClientRect();
                      const r = tab.getBoundingClientRect();
                      return r.width > 2 && r.right <= pr.right + 4 && r.left >= pr.left - 4;
                    }})()""")
                    if promoted:
                        break
                    await asyncio.sleep(0.08)
                assert promoted, f"selected overflow window {picked_wid} was not promoted inline cleanly"
                print("CDP_WIN_TABS_OVERFLOW_OK")
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except Exception:
                proc.kill()

asyncio.run(main())
"#;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        ui.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP win-tabs test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("CDP_WIN_TABS_OVERFLOW_OK"),
        "missing CDP proof: {stdout}"
    );
    eprintln!("{stdout}");

    ui.end().await;
}
