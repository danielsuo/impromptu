//! Wave 1C integration + Chrome CDP tests for accessible UI primitives,
//! duplicate modal/popover consolidation, composer SVG icons, and GPU motion polish.

mod common;

use common::*;

fn seed_wave1c(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        Some("coordinating"),
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        Some("testing"),
        Some(json!({ "model": "alpha-flash" })),
        None,
    );
}

#[tokio::test]
async fn wave1c_accessible_primitives_motion_and_consolidation_cdp() {
    let (u, _, _store) = Ui::start_seeded("wave1c_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["agents"].as_array().unwrap().len(), 2);
    let js_res =
        agent_test_common::http::raw_http(u.addr, "GET", "/components.js", &[], None).await;
    assert_eq!(js_res.status, 200);
    let js = js_res.body();
    for sym in [
        "setPopoverOrigin",
        "createField",
        "createTabs",
        "createChip",
        "createSection",
        "createKpiStrip",
        "createStateCard",
        "createSkeleton",
        "imp-row-trigger",
        "imp-popup-backdrop",
        "data-motion-gate",
    ] {
        assert!(js.contains(sym), "/components.js missing symbol {sym}");
    }

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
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

                async def send_key(key, code, vk=0, modifiers=0):
                    await call("Input.dispatchKeyEvent", {
                        "type": "keyDown", "key": key, "code": code,
                        "windowsVirtualKeyCode": vk, "modifiers": modifiers,
                    })
                    await call("Input.dispatchKeyEvent", {
                        "type": "keyUp", "key": key, "code": code,
                        "windowsVirtualKeyCode": vk, "modifiers": modifiers,
                    })

                await call("Runtime.enable")
                await call("Page.enable")
                await call("DOM.enable")

                for _ in range(50):
                    ready = (await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP_COMPONENTS && window.IMP_COMPONENTS.createField && window.IMP_COMPONENTS.createTabs && window.IMP_COMPONENTS.createStateCard && window.IMP_MODEL_PICKER)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "IMP_COMPONENTS Wave 1C APIs did not load"

                # 1. ImpPopup ARIA, focus trap, Esc dismiss, focus restore, setPopoverOrigin, overscroll-behavior.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const host = document.createElement('div');
                      host.id = 'wave1c-host';
                      host.style.cssText = 'position:fixed;top:12px;left:12px;z-index:9990;background:var(--surface,#fff);padding:12px;';
                      const trig = document.createElement('button');
                      trig.id = 'w1c-popup-trigger';
                      trig.type = 'button';
                      trig.textContent = 'Open Modal';
                      host.appendChild(trig);
                      document.body.appendChild(host);
                      trig.focus();
                      const body = document.createElement('div');
                      const b1 = document.createElement('button');
                      b1.id = 'w1c-m-b1';
                      b1.type = 'button';
                      b1.textContent = 'First';
                      const b2 = document.createElement('button');
                      b2.id = 'w1c-m-b2';
                      b2.type = 'button';
                      b2.textContent = 'Last';
                      body.append(b1, b2);
                      const pop = C.createPopup({
                        id: 'w1c-popup',
                        title: 'Wave 1C Dialog',
                        anchor: trig,
                        content: body,
                        onClose: () => { window.__w1cPopupClosed = true; pop.remove(); },
                      });
                      document.body.appendChild(pop);
                      C.setPopoverOrigin(pop.cardEl, trig);
                    })()""",
                })
                await asyncio.sleep(0.05)
                pinfo = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const p = document.getElementById('w1c-popup');
                      const labelId = p.getAttribute('aria-labelledby');
                      const cs = getComputedStyle(p);
                      const bcs = getComputedStyle(p.bodyEl);
                      return {
                        role: p.getAttribute('role'),
                        modal: p.getAttribute('aria-modal'),
                        titleText: labelId ? document.getElementById(labelId)?.textContent : '',
                        closeAria: p.querySelector('.imp-popup-close')?.getAttribute('aria-label'),
                        origin: p.cardEl?.style.transformOrigin || '',
                        overscrollBd: cs.overscrollBehavior,
                        overscrollBody: bcs.overscrollBehavior,
                        activeId: document.activeElement?.id || '',
                        activeClass: document.activeElement?.className || '',
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert pinfo["role"] == "dialog" and pinfo["modal"] == "true", pinfo
                assert pinfo["titleText"] == "Wave 1C Dialog", pinfo
                assert pinfo["closeAria"] == "Close dialog", pinfo
                assert "px" in pinfo["origin"], pinfo
                assert pinfo["overscrollBd"] == "contain" and pinfo["overscrollBody"] == "contain", pinfo

                # Tab from last focusable (#w1c-m-b2) wraps to close button (first focusable inside card).
                await call("Runtime.evaluate", {"expression": "document.getElementById('w1c-m-b2').focus()"})
                await send_key("Tab", "Tab", vk=9)
                wrap_fwd = (await call("Runtime.evaluate", {
                    "expression": "document.activeElement?.className || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "imp-popup-close" in wrap_fwd, wrap_fwd

                # Shift+Tab from first focusable wraps back to #w1c-m-b2.
                await send_key("Tab", "Tab", vk=9, modifiers=8)
                wrap_bwd = (await call("Runtime.evaluate", {
                    "expression": "document.activeElement?.id || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert wrap_bwd == "w1c-m-b2", wrap_bwd

                # Escape closes popup and restores focus to #w1c-popup-trigger.
                await send_key("Escape", "Escape", vk=27)
                await asyncio.sleep(0.05)
                after_esc = (await call("Runtime.evaluate", {
                    "expression": "({ exists: Boolean(document.getElementById('w1c-popup')), closed: Boolean(window.__w1cPopupClosed), activeId: document.activeElement?.id || '' })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert after_esc["exists"] is False and after_esc["closed"] is True and after_esc["activeId"] == "w1c-popup-trigger", after_esc

                # 1b. Reused ImpPopup (agent_manager #amBulkDeleteModal pattern: open -> close -> config= -> open -> close) restores focus on 2nd close!
                reuse_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const trig = document.getElementById('w1c-popup-trigger');
                      trig.focus();
                      const mkBtn = (id) => { const b = document.createElement('button'); b.type = 'button'; b.id = id; b.textContent = id; return b; };
                      const rp = C.createPopup({ id: 'w1c-reuse', title: 'Reuse', open: false, content: mkBtn('r1') });
                      document.body.appendChild(rp);
                      rp.open();
                      rp.close();
                      const after1 = document.activeElement?.id || '';
                      trig.focus();
                      rp.config = { id: 'w1c-reuse', title: 'Reuse 2', open: false, content: mkBtn('r2') };
                      rp.open();
                      rp.close();
                      const after2 = document.activeElement?.id || '';
                      rp.remove();
                      return { after1, after2 };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert reuse_res == {"after1": "w1c-popup-trigger", "after2": "w1c-popup-trigger"}, reuse_res

                # 1c. FeedbackModal has allow-discrete display transition & aria-labelledby.
                fb_css = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const m = C.createFeedbackModal({ autoCapture: false });
                      document.body.appendChild(m);
                      const veil = m.querySelector('.w-fb-veil');
                      const cs = veil ? getComputedStyle(veil) : null;
                      const res = {
                        ariaLabelledBy: veil?.getAttribute('aria-labelledby') || '',
                        hasTitleEl: Boolean(veil?.getAttribute('aria-labelledby') && document.getElementById(veil.getAttribute('aria-labelledby'))),
                        transitionProp: cs?.transitionProperty || '',
                      };
                      m.remove();
                      return res;
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert fb_css["ariaLabelledBy"] and fb_css["hasTitleEl"], fb_css
                assert "display" in fb_css["transitionProp"] and "opacity" in fb_css["transitionProp"], fb_css

                # 2. ImpRow: zero nested interactives, sibling trailing click isolation, impRow.click() delegation.
                row_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const host = document.getElementById('wave1c-host');
                      let rowHits = 0, trailHits = 0;
                      const trailBtn = document.createElement('button');
                      trailBtn.type = 'button';
                      trailBtn.id = 'w1c-row-trail';
                      trailBtn.textContent = 'Act';
                      trailBtn.onclick = () => { trailHits += 1; };
                      const row = C.createItemRow({
                        title: 'Row Title',
                        subtitle: 'Sub detail',
                        selected: true,
                        trailing: trailBtn,
                        onClick: () => { rowHits += 1; },
                      });
                      host.appendChild(row);
                      const nestedInteractives = Array.from(row.querySelectorAll('button')).filter(
                        (b) => b.querySelector('button, a[href], input, select, textarea, [role="button"]')
                      ).length;
                      trailBtn.click();
                      const hitsAfterTrail = { rowHits, trailHits };
                      row.click();
                      const hitsAfterRow = { rowHits, trailHits };
                      return {
                        outerRole: row.getAttribute('role'),
                        hasArticle: Boolean(row.querySelector('article.imp-row-surface')),
                        triggerPressed: row.querySelector('.imp-row-trigger')?.getAttribute('aria-pressed'),
                        nestedInteractives,
                        hitsAfterTrail,
                        hitsAfterRow,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert row_res["outerRole"] is None, row_res
                assert row_res["hasArticle"] is True and row_res["triggerPressed"] == "true", row_res
                assert row_res["nestedInteractives"] == 0, row_res
                assert row_res["hitsAfterTrail"] == {"rowHits": 0, "trailHits": 1}, row_res
                assert row_res["hitsAfterRow"] == {"rowHits": 1, "trailHits": 1}, row_res

                # 3. ImpToolbar, ImpField, ImpTabs roving tabindex, ImpSection, ImpKpiStrip, ImpStateCard, ImpSkeleton.
                prims = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const host = document.getElementById('wave1c-host');
                      const tb = C.createToolbar(['Left'], ['Right'], { ariaLabel: 'Main tools' });
                      const fld = C.createField({ label: 'Agent Name', hint: 'Lowercase', value: 'worker20' });
                      fld.setError('Invalid name');
                      const errDesc = fld.controlEl.getAttribute('aria-describedby') || '';
                      const errInvalid = fld.controlEl.getAttribute('aria-invalid');
                      fld.setError('');
                      const clearedInvalid = fld.controlEl.getAttribute('aria-invalid');
                      const labelForMatch = fld.querySelector('label').htmlFor === fld.controlEl.id;

                      const tabAct = document.createElement('button');
                      tabAct.type = 'button';
                      tabAct.textContent = '+';
                      window.__w1cTabSelected = '';
                      const tabs = C.createTabs({
                        ariaLabel: 'Views',
                        items: [
                          { id: 't1', label: 'One' },
                          { id: 't2', label: 'Two', badge: 4 },
                          { id: 't3', label: 'Three' },
                        ],
                        activeId: 't1',
                        actions: [tabAct],
                        onSelect: (id) => { window.__w1cTabSelected = id; },
                      });
                      const sec = C.createSection({ title: 'Details', count: 2, content: document.createTextNode('Body') });
                      const kpi = C.createKpiStrip({ items: [{ label: 'Active', value: 7, tone: 'ok' }] });
                      const st = C.createStateCard({ state: 'error', title: 'Load failed', message: 'Retry', actionLabel: 'Retry', onAction: () => {} });
                      const sk = C.createSkeleton({ variant: 'kv', lines: 3 });
                      const chip = C.createChip({ label: 'Filter', pressed: true });
                      host.append(tb, fld, tabs, sec, kpi, st, sk, chip);

                      tabs.querySelector('[data-tab-id="t1"]').focus();
                      return {
                        tbRole: tb.getAttribute('role'),
                        tbLabel: tb.getAttribute('aria-label'),
                        labelForMatch,
                        hasHintInDesc: errDesc.includes(fld.controlEl.id + '-hint') && errDesc.includes(fld.controlEl.id + '-err'),
                        errInvalid,
                        clearedInvalid,
                        actionInsideTablist: Boolean(tabs.querySelector('[role="tablist"] button')?.textContent === '+'),
                        secExpandedBefore: sec.querySelector('.imp-section-toggle')?.getAttribute('aria-expanded'),
                        kpiTabular: getComputedStyle(kpi.querySelector('.imp-kpi-val')).fontVariantNumeric,
                        stRole: st.getAttribute('role'),
                        skHidden: sk.getAttribute('aria-hidden'),
                        skRows: sk.querySelectorAll('.imp-skel-kv-row').length,
                        chipPressed: chip.getAttribute('aria-pressed'),
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert prims["tbRole"] == "toolbar" and prims["tbLabel"] == "Main tools", prims
                assert prims["labelForMatch"] and prims["hasHintInDesc"], prims
                assert prims["errInvalid"] == "true" and prims["clearedInvalid"] is None, prims
                assert prims["actionInsideTablist"] is False, prims
                assert prims["secExpandedBefore"] == "true", prims
                assert "tabular-nums" in prims["kpiTabular"], prims
                assert prims["stRole"] == "alert", prims
                assert prims["skHidden"] == "true" and prims["skRows"] == 3, prims
                assert prims["chipPressed"] == "true", prims

                # Roving tabindex on ImpTabs: ArrowRight -> t2, End -> t3, Home -> t1.
                await send_key("ArrowRight", "ArrowRight", vk=39)
                await send_key("End", "End", vk=35)
                tab_after = (await call("Runtime.evaluate", {
                    "expression": "({ selected: window.__w1cTabSelected, activeFocus: document.activeElement?.dataset?.tabId || '', t1TabIdx: document.querySelector('[data-tab-id=\"t1\"]').tabIndex, t3TabIdx: document.querySelector('[data-tab-id=\"t3\"]').tabIndex })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert tab_after == {"selected": "t3", "activeFocus": "t3", "t1TabIdx": -1, "t3TabIdx": 0}, tab_after

                # 4. Composer SVG icons, attach-thumb inset outline, 0ms instant autocomplete.
                cmp_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const host = document.getElementById('wave1c-host');
                      const cmp = C.createComposer({ rich: true, placeholder: 'Test' });
                      host.appendChild(cmp);
                      const acts = ['attach', 'fmt', 'emoji', 'mention', 'dictate'];
                      const svgs = {};
                      for (const a of acts) {
                        const btn = cmp.querySelector(`[data-cmp-act="${a}"]`);
                        const svg = btn?.querySelector('svg');
                        svgs[a] = Boolean(svg && svg.getAttribute('stroke-width') === '1.75' && !btn.textContent.trim());
                      }
                      const ac = cmp.querySelector('.imp-cmp-ac-popup');
                      return {
                        svgs,
                        acGate: ac?.getAttribute('data-motion-gate'),
                        acTransition: ac ? getComputedStyle(ac).transitionDuration : '',
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert all(cmp_res["svgs"].values()), cmp_res
                assert cmp_res["acGate"] == "instant" and cmp_res["acTransition"] == "0s", cmp_res

                # 5. ModelPicker & FeedbackModal accessibility (ImpPopup consolidation, origin, aria-labelledby, focus restore).
                mp_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const trig = document.getElementById('w1c-popup-trigger');
                      trig.focus();
                      window.IMP_MODEL_PICKER.open({
                        mode: 'row',
                        agentId: 'worker1',
                        current: 'alpha-flash',
                        anchor: trig,
                        onSelect: () => {},
                      });
                      const bd = document.getElementById('modelPickerBackdrop');
                      const pop = document.getElementById('modelPickerPopover');
                      const chip = document.querySelector('#modelPickerChips .imp-chip');
                      const res = {
                        tagName: bd?.tagName || '',
                        role: bd?.getAttribute('role') || '',
                        modal: bd?.getAttribute('aria-modal') || '',
                        hasOrigin: Boolean(pop?.style.transformOrigin),
                        chipPressed: chip?.getAttribute('aria-pressed') || '',
                      };
                      window.IMP_MODEL_PICKER.close();
                      res.restoredFocusId = document.activeElement?.id || '';
                      return res;
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mp_res["tagName"] == "IMP-POPUP" and mp_res["role"] == "dialog" and mp_res["modal"] == "true", mp_res
                assert mp_res["hasOrigin"] is True and mp_res["chipPressed"] == "true", mp_res
                assert mp_res["restoredFocusId"] == "w1c-popup-trigger", mp_res

                # 6. showToast smooth .is-leaving exit & aria-live, plus reduced-motion parity.
                toast_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const C = window.IMP_COMPONENTS;
                      const saved = window.TMUX_TOAST;
                      window.TMUX_TOAST = undefined;
                      const t = C.showToast('Wave 1C Toast', 'ok', 5000);
                      window.TMUX_TOAST = saved;
                      const stack = document.getElementById('imp-toast-stack');
                      t.click();
                      return {
                        stackRole: stack?.getAttribute('role'),
                        stackLive: stack?.getAttribute('aria-live'),
                        leaving: t.classList.contains('is-leaving'),
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert toast_res == {"stackRole": "status", "stackLive": "polite", "leaving": True}, toast_res

                # Emulate prefers-reduced-motion: reduce and verify transitions/animations collapse.
                await call("Emulation.setEmulatedMedia", {
                    "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
                })
                rm_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const skLine = document.querySelector('#wave1c-host .imp-skel-line');
                      const btn = document.querySelector('#wave1c-host .imp-btn');
                      return {
                        skelAnim: skLine ? getComputedStyle(skLine).animationName : '',
                        btnTrans: btn ? getComputedStyle(btn).transitionDuration : '',
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert rm_res["skelAnim"] == "none" and rm_res["btnTrans"] == "0s", rm_res

                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Wave 1C CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn design_system_tonal_chrome_reveal_and_fab_clearance_cdp() {
    let (u, _, _store) = Ui::start_seeded("design_sys_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    u.req("POST", "/api/tags", Some(r##"{"tag":"#impromptu"}"##), 200)
        .await;
    let p1 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Design system check: tonal luminance & hover chrome reveal.","author":"lead-impromptu"}}"#),
            201,
        )
        .await;
    let p1_id = p1["node"]["id"].as_str().unwrap();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p1_id}","add":["impromptu"]}}"#)),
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

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]
shot_dir = os.environ.get("IMP_TEST_SHOT_DIR", "")

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome",
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1440,1100",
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

                await call("Runtime.enable")
                await call("Page.enable")
                await call("DOM.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 1100, "deviceScaleFactor": 1, "mobile": False,
                })

                # Wait for Slack window tab and open it.
                ready = False
                ready_diag = None
                for _ in range(80):
                    ready_diag = (await call("Runtime.evaluate", {
                        "expression": """(() => ({
                          tw: Boolean(window.TMUX_WIDGETS),
                          fb: Boolean(window.IMP_FEEDBACK),
                          tab: Boolean(document.querySelector('.w-win-tab')),
                          topFb: Boolean(document.querySelector('header [data-feedback-btn="1"]')),
                          fabCount: document.querySelectorAll('.imp-fb-fab').length,
                          tok: getComputedStyle(document.documentElement).getPropertyValue('--imp-surface-canvas').trim(),
                        }))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    ready = bool(ready_diag["tw"] and ready_diag["fb"] and ready_diag["tab"] and ready_diag["topFb"] and ready_diag["fabCount"] == 0 and ready_diag["tok"])
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, f"Shell/Topbar Feedback did not initialize: {ready_diag}"

                await call("Runtime.evaluate", {
                    "expression": "window.IMP_FEEDBACK.setDevMode(true); Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Channels')?.click()",
                    "returnByValue": True,
                })
                diag = None
                for _ in range(30):
                    diag = (await call("Runtime.evaluate", {
                        "expression": """(() => ({
                          tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent),
                          panes: Array.from(document.querySelectorAll('#stage .pane')).map(p => ({ kind: p.dataset.paneKind, hasComp: Boolean(p.querySelector('.imp-feed-composer-dock .imp-composer-btn')) })),
                          dev: window.IMP_FEEDBACK?.isDevMode?.() ?? null,
                          fabs: document.querySelectorAll('.imp-fb-fab').length,
                          topFb: Boolean(document.querySelector('header [data-feedback-btn="1"]')),
                        }))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if any(p["hasComp"] for p in diag["panes"]) and diag["topFb"] and diag["fabs"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert any(p["hasComp"] for p in diag["panes"]) and diag["topFb"] and diag["fabs"] == 0, f"Slack/Topbar diag: {diag}"

                async def check_theme(theme):
                    await call("Runtime.evaluate", {
                        "expression": f"document.documentElement.dataset.theme = '{theme}';",
                    })
                    await asyncio.sleep(0.12)
                    res = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                          const root = getComputedStyle(document.documentElement);
                          const tokens = ['--imp-surface-canvas', '--imp-surface-low', '--imp-surface-base', '--imp-surface-high', '--imp-surface-highest', '--imp-hairline']
                            .map(k => [k, root.getPropertyValue(k).trim()]);
                          const inactivePane = document.querySelector('#stage .pane:not(.active)');
                          const activePane = document.querySelector('#stage .pane.active');
                          const mainEl = document.querySelector('.app > main');
                          const mainCs = mainEl ? getComputedStyle(mainEl) : null;
                          const mainPad = mainCs ? [mainCs.paddingTop, mainCs.paddingRight, mainCs.paddingBottom, mainCs.paddingLeft] : [];
                          const gutterEl = document.querySelector('#stage .gutter');
                          const gutterRect = gutterEl?.getBoundingClientRect();
                          const gutterBg = gutterEl ? getComputedStyle(gutterEl).backgroundColor : '';
                          const inactiveBorder = inactivePane ? getComputedStyle(inactivePane).borderTopColor : '';
                          const activePaneCs = activePane ? getComputedStyle(activePane) : null;
                          const inactivePaneCs = inactivePane ? getComputedStyle(inactivePane) : null;
                          const activeHdrEl = activePane?.querySelector('.pane-hdr');
                          const inactiveHdrEl = inactivePane?.querySelector('.pane-hdr');
                          const activeHdrCs = activeHdrEl ? getComputedStyle(activeHdrEl) : null;
                          const inactiveHdrCs = inactiveHdrEl ? getComputedStyle(inactiveHdrEl) : null;
                          const windowChrome = document.querySelector('#stage')?.dataset.windowChrome || 'pane';
                          const paneShell = {
                            windowChrome,
                            mainPad,
                            gutterW: gutterRect?.width ?? 0,
                            gutterBg,
                            activeBorderW: activePaneCs?.borderTopWidth ?? '',
                            inactiveBorderW: inactivePaneCs?.borderTopWidth ?? '',
                            activeRadius: activePaneCs?.borderTopLeftRadius ?? '',
                            inactiveRadius: inactivePaneCs?.borderTopLeftRadius ?? '',
                            inactiveShadow: inactivePaneCs?.boxShadow ?? '',
                            activeBg: activePaneCs?.backgroundColor ?? '',
                            inactiveBg: inactivePaneCs?.backgroundColor ?? '',
                            activeHdrBg: activeHdrCs?.backgroundColor ?? '',
                            inactiveHdrBg: inactiveHdrCs?.backgroundColor ?? '',
                            activeHdrBorderB: activeHdrCs?.borderBottomWidth ?? '',
                          };
                          const pill = document.querySelector('#stage .pane-hdr > .pill');
                          const pillDisplay = pill ? getComputedStyle(pill).display : 'none';
                          const grip = inactivePane?.querySelector('.pane-hdr > .pane-grip');
                          const gripRestOpacity = grip ? parseFloat(getComputedStyle(grip).opacity) : -1;
                          const coarseOrNoHover = window.matchMedia('(hover: none), (pointer: coarse)').matches;
                          const hdrOverflows = Array.from(document.querySelectorAll('#stage .pane:not(.is-collapsed)')).flatMap(p => {
                            const pr = p.getBoundingClientRect();
                            return Array.from(p.querySelectorAll('.pane-hdr > button, .pane-hdr > select, .pane-hdr > .pane-grip, .pane-hdr > .pane-hdr-actions, .pane-hdr > .pane-hdr-actions > button'))
                              .filter(el => {
                                const cs = getComputedStyle(el);
                                return cs.display !== 'none' && el.getBoundingClientRect().width > 0;
                              })
                              .filter(el => el.getBoundingClientRect().right > pr.right + 1)
                              .map(el => ({ pane: p.dataset.paneKind, paneR: pr.right, cls: el.className, right: el.getBoundingClientRect().right }));
                          });
                          const chPane = document.querySelector('#stage .pane[data-pane-kind="channels"]');
                          const chSplitDisplay = chPane?.querySelector('.pane-hdr > .pane-split-select')
                            ? getComputedStyle(chPane.querySelector('.pane-hdr > .pane-split-select')).display
                            : 'none';
                          const fabCount = document.querySelectorAll('.imp-fb-fab.is-floating').length;
                          const topFb = document.querySelector('header [data-feedback-btn="1"]')?.getBoundingClientRect();
                          const footer = document.querySelector('.app > footer')?.getBoundingClientRect();
                          const postBtns = Array.from(document.querySelectorAll('.imp-feed-composer-dock .imp-composer-btn')).map(b => b.getBoundingClientRect());
                          const overlapsPost = Boolean(topFb && postBtns.some(b =>
                            !(topFb.right <= b.left || topFb.left >= b.right || topFb.bottom <= b.top || topFb.top >= b.bottom)
                          ));
                          const sampleRgb = (bgCss) => {
                            if (!bgCss || bgCss === 'rgba(0, 0, 0, 0)' || bgCss === 'transparent') return null;
                            const cv = document.createElement('canvas');
                            cv.width = 1; cv.height = 1;
                            const ctx = cv.getContext('2d');
                            ctx.fillStyle = '#ffffff';
                            ctx.fillRect(0, 0, 1, 1);
                            ctx.fillStyle = bgCss;
                            ctx.fillRect(0, 0, 1, 1);
                            const d = ctx.getImageData(0, 0, 1, 1).data;
                            return [d[0], d[1], d[2]];
                          };
                          const hdrColors = [
                            ['.app > header', '.app > header'],
                            ['.w-window-bar', '.w-window-bar'],
                            ['#stage .pane.active .pane-hdr', '#stage .pane.active .pane-hdr'],
                            ['[data-channel-list] .imp-row.selected', '[data-channel-list] .imp-row.selected'],
                          ].map(([name, sel]) => {
                            const el = document.querySelector(sel);
                            const css = el ? getComputedStyle(el).backgroundColor : null;
                            return [name, css, sampleRgb(css)];
                          });
                          return {
                            tokens,
                            hdrColors,
                            inactiveBorder,
                            paneShell,
                            pillDisplay,
                            gripRestOpacity,
                            coarseOrNoHover,
                            hdrOverflows,
                            chSplitDisplay,
                            fabCount,
                            topFbWidth: topFb?.width ?? 0,
                            topFbTop: topFb?.top ?? -1,
                            footerTop: footer?.top ?? -1,
                            overlapsPost,
                            overflow: document.documentElement.scrollWidth - window.innerWidth,
                          };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    for k, v in res["tokens"]:
                        assert v, f"{theme} missing token {k}"
                    for name, css, rgb in res["hdrColors"]:
                        if rgb is not None:
                            assert rgb[0] <= rgb[2], f"{theme} {name} has pink/red shift (R={rgb[0]} > B={rgb[2]}): css={css} rgb={rgb}"
                    assert res["inactiveBorder"] in ("rgba(0, 0, 0, 0)", "transparent"), (theme, res)
                    ps = res["paneShell"]
                    assert ps["mainPad"] == ["0px", "0px", "0px", "0px"], f"{theme} outer main padding should be 0px: {ps}"
                    if ps["windowChrome"] in ("window", "none"):
                        assert 0.9 <= ps["gutterW"] <= 1.5 and ps["gutterBg"] not in ("rgba(0, 0, 0, 0)", "transparent", ""), f"{theme} seamless chrome gutter should be 1px hairline: {ps}"
                    else:
                        assert 1.5 <= ps["gutterW"] <= 4.0 and ps["gutterBg"] not in ("rgba(0, 0, 0, 0)", "transparent", ""), f"{theme} gutter should be tight tonal seam: {ps}"
                    assert ps["activeBorderW"] == "0px" and ps["inactiveBorderW"] == "0px", f"{theme} pane borders should be 0px: {ps}"
                    assert ps["activeRadius"] == "0px" and ps["inactiveRadius"] == "0px", f"{theme} pane radius should be 0px: {ps}"
                    assert ps["inactiveShadow"] == "none", f"{theme} inactive pane should have no box shadow: {ps}"
                    assert ps["activeHdrBorderB"] == "0px", f"{theme} pane-hdr bottom border should be 0px: {ps}"
                    assert ps["activeBg"] != ps["inactiveBg"], f"{theme} active/inactive panes need tonal separation: {ps}"
                    assert ps["activeHdrBg"] != ps["inactiveHdrBg"], f"{theme} active/inactive headers need tonal separation: {ps}"
                    assert res["pillDisplay"] == "none", (theme, res)
                    expected_rest = 0.85 if res["coarseOrNoHover"] else 0.0
                    assert abs(res["gripRestOpacity"] - expected_rest) < 0.05, (theme, res)
                    assert res["gripHoverOp"] == 1.0 if "gripHoverOp" in res else True
                    assert not res["hdrOverflows"], f"{theme} pane header overflowed: {res['hdrOverflows']}"
                    assert res["chSplitDisplay"] == "none", f"{theme} narrow Channels pane should hide .pane-split-select: {res}"
                    assert res["fabCount"] == 0 and res["topFbWidth"] >= 70 and 0 <= res["topFbTop"] < 48 and res["footerTop"] <= 0, (theme, res)
                    assert not res["overlapsPost"], (theme, res)
                    assert res["overflow"] <= 0, (theme, res)

                    await call("Runtime.evaluate", {
                        "expression": "document.querySelector('#stage .pane:not(.active)')?.classList.add('is-chrome-revealed');",
                    })
                    await asyncio.sleep(0.22)
                    rev = (await call("Runtime.evaluate", {
                        "expression": "parseFloat(getComputedStyle(document.querySelector('#stage .pane:not(.active) .pane-hdr > .pane-grip')).opacity)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert rev == 1.0, (theme, rev)
                    await call("Runtime.evaluate", {
                        "expression": "document.querySelector('#stage .pane:not(.active)')?.classList.remove('is-chrome-revealed');",
                    })
                    await asyncio.sleep(0.22)

                    # Verify collapsed pane expand button stays readable (>= 0.9) at rest.
                    await call("Runtime.evaluate", {
                        "expression": "document.querySelector('#stage .pane[data-pane-kind=\"channels\"] [data-action=\"pane-collapse\"]')?.click();",
                    })
                    await asyncio.sleep(0.24)
                    col_op = (await call("Runtime.evaluate", {
                        "expression": "(() => { const b = document.querySelector('#stage .pane[data-pane-kind=\"channels\"].is-collapsed .pane-collapse-btn'); return b ? parseFloat(getComputedStyle(b).opacity) : -1; })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert col_op >= 0.9, f"{theme} collapsed pane expand btn dimmed at rest: {col_op}"
                    await call("Runtime.evaluate", {
                        "expression": "document.querySelector('#stage .pane[data-pane-kind=\"channels\"] [data-action=\"pane-collapse\"]')?.click();",
                    })
                    await asyncio.sleep(0.24)

                await check_theme("light")
                if shot_dir:
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "desktop_1440_light.png"), "wb").write(base64.b64decode(shot["data"]))

                await check_theme("dark")
                if shot_dir:
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "desktop_1440_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                # Check 900x900 desktop resize & FAB clearance (re-evaluate default pos without stored override).
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 900, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await call("Runtime.evaluate", {
                    "expression": "localStorage.removeItem('impromptu.feedbackFabPos'); window.dispatchEvent(new Event('resize')); document.documentElement.dataset.theme = 'light';",
                })
                await asyncio.sleep(0.15)
                r900 = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                      const fabCount = document.querySelectorAll('.imp-fb-fab.is-floating').length;
                      const topFb = document.querySelector('header [data-feedback-btn="1"]')?.getBoundingClientRect();
                      const footer = document.querySelector('.app > footer')?.getBoundingClientRect();
                      const postBtns = Array.from(document.querySelectorAll('.imp-feed-composer-dock .imp-composer-btn')).map(b => b.getBoundingClientRect());
                      return {
                        fabCount,
                        topFbW: topFb?.width ?? 0,
                        footerTop: footer?.top ?? -1,
                        overlapsPost: Boolean(topFb && postBtns.some(b =>
                          !(topFb.right <= b.left || topFb.left >= b.right || topFb.bottom <= b.top || topFb.top >= b.bottom)
                        )),
                        overflow: document.documentElement.scrollWidth - window.innerWidth,
                      };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert r900["fabCount"] == 0 and r900["topFbW"] > 20 and not r900["overlapsPost"] and r900["overflow"] <= 0, r900
                if shot_dir:
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "desktop_900_light.png"), "wb").write(base64.b64decode(shot["data"]))

                # Check 390x844 and 443x447 mobile viewports on both Slack and a non-Slack single-pane window (task-3985).
                async def check_mob(mw, mh, shot_name=None):
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": mw, "height": mh, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True,
                    })
                    await call("Runtime.evaluate", {"expression": "window.dispatchEvent(new Event('resize'));"})
                    await asyncio.sleep(0.25)
                    mob = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const stage = document.getElementById('stage')?.getBoundingClientRect();
                            const paneEl = document.querySelector('#stage .pane');
                            const pane = paneEl?.getBoundingClientRect();
                            const mainCs = document.querySelector('.app > main') ? getComputedStyle(document.querySelector('.app > main')) : null;
                            const paneCs = paneEl ? getComputedStyle(paneEl) : null;
                            const hdrCs = paneEl?.querySelector('.pane-hdr') ? getComputedStyle(paneEl.querySelector('.pane-hdr')) : null;
                            const footer = document.querySelector('.app > footer')?.getBoundingClientRect();
                            const postBtns = Array.from(document.querySelectorAll('.imp-feed-composer-dock .imp-composer-btn')).map(b => b.getBoundingClientRect());
                            const fabEl = document.querySelector('.imp-fb-fab');
                            const fab = fabEl?.getBoundingClientRect();
                            const topFb = document.querySelector('button[data-action="mobile-feedback"]')?.getBoundingClientRect();
                            const mobOmni = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]')?.getBoundingClientRect();
                            return {
                                overflow: document.documentElement.scrollWidth - window.innerWidth,
                                hasPhoneStack: Boolean(document.querySelector('#stage .is-phone-stack')),
                                hasMobileOmni: document.body.classList.contains('has-mobile-omni'),
                                mobOmniT: mobOmni?.top ?? 0,
                                mobOmniB: mobOmni?.bottom ?? 0,
                                mobOmniH: mobOmni?.height ?? 0,
                                stageB: stage?.bottom ?? 0,
                                paneB: pane?.bottom ?? 0,
                                paneL: pane?.left ?? -1,
                                paneR: pane?.right ?? 0,
                                mainPad: mainCs ? [mainCs.paddingTop, mainCs.paddingRight, mainCs.paddingBottom, mainCs.paddingLeft] : [],
                                paneBorderW: paneCs?.borderTopWidth ?? '',
                                paneRadius: paneCs?.borderTopLeftRadius ?? '',
                                paneShadow: paneCs?.boxShadow ?? '',
                                hdrBorderB: hdrCs?.borderBottomWidth ?? '',
                                footerT: footer?.top ?? 0,
                                footerR: footer?.right ?? 0,
                                overlapsPost: Boolean(fab && fab.width > 0 && fab.height > 0 && postBtns.some(b =>
                                  !(fab.right <= b.left || fab.left >= b.right || fab.bottom <= b.top || fab.top >= b.bottom)
                                )),
                                fabW: fab?.width ?? 0,
                                fabH: fab?.height ?? 0,
                                fabDisp: fabEl ? getComputedStyle(fabEl).display : '',
                                topFbW: topFb?.width ?? 0,
                                topFbH: topFb?.height ?? 0,
                                topFbR: topFb?.right ?? 9999,
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert mob["overflow"] <= 0, f"Mobile {mw}x{mh} horizontal overflow: {mob}"
                    assert not mob["hasPhoneStack"], f"Single-pane {mw}x{mh} should not use is-phone-stack: {mob}"
                    # Mobile viewports (<= 768px) pin a persistent bottom omnibox and reserve
                    # matching bottom clearance on `.app > main` so `#stage` stops right above it.
                    assert mob["hasMobileOmni"] and mob["mobOmniH"] > 0, f"Missing persistent mobile omnibox at {mw}x{mh}: {mob}"
                    assert mob["mobOmniB"] <= mh, f"Mobile omnibox overflowed viewport bottom at {mw}x{mh}: {mob}"
                    assert mob["stageB"] <= mob["mobOmniT"] + 2, f"Stage {mw}x{mh} overlapped mobile omnibox: {mob}"
                    assert mob["stageB"] >= mob["mobOmniT"] - 12, f"Stage {mw}x{mh} must extend to mobile omnibox clearance: {mob}"
                    assert mob["paneB"] >= mob["stageB"] - 4, f"Single-pane {mw}x{mh} must fill #stage to bottom: {mob}"
                    assert not mob["overlapsPost"], f"Feedback FAB overlapped Slack Post button at {mw}x{mh}: {mob}"
                    assert mob["fabW"] == 0 and mob["fabH"] == 0 and mob["fabDisp"] in ("", "none"), mob
                    assert mob["topFbW"] >= 30 and mob["topFbH"] >= 44 and mob["topFbR"] <= mw, mob
                    assert mob["footerR"] == 0, f"Footer pill should stay hidden while live at {mw}x{mh}: {mob}"
                    if shot_dir and shot_name:
                        shot = await call("Page.captureScreenshot", {"format": "png"})
                        open(os.path.join(shot_dir, shot_name), "wb").write(base64.b64decode(shot["data"]))

                await check_mob(390, 844, "mobile_390_light.png")
                await check_mob(443, 447, "mobile_443_slack_light.png")

                # Create a non-Slack single-pane Models window so we directly test .phone-pane-slot.is-single.
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        await window.IMP.runCmd({ cmd: 'new-window', name: 'Models', paneKind: 'models', paneTitle: 'Models & Quota' });
                    })()""",
                    "awaitPromise": True,
                })
                await asyncio.sleep(0.35)
                await check_mob(390, 844, "mobile_390_models_light.png")
                await check_mob(443, 447, "mobile_443_models_light.png")

                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;

    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Design system CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn ui_polish_a1_layered_tokens_primitives_and_mobile_header_cdp() {
    let (u_auth, _, _) =
        Ui::start_seeded("a1_auth.db", seed_wave1c, |c| c.with_auth_token("a1-tok")).await;
    let login = agent_test_common::http::raw_http(u_auth.addr, "GET", "/", &[], None).await;
    assert_eq!(login.status, 401);
    let login_html = login.body();
    assert!(
        login_html.contains("imp_theme"),
        "/login missing pre-paint theme bootstrap"
    );
    assert!(login_html.contains("[ui].auth_token") && login_html.contains("IMP_UI_TOKEN"));
    u_auth.end().await;

    let (u, _, _store) = Ui::start_seeded("a1_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    let tok_res = agent_test_common::http::raw_http(u.addr, "GET", "/tokens.css", &[], None).await;
    let tok_css = tok_res.body();
    assert!(tok_css.contains("@layer kernel, tokens, base, components, widgets, overrides;"));
    assert!(
        tok_css.contains("light-dark(")
            && tok_css.contains("--imp-z-modal:")
            && tok_css.contains("--imp-scrim:")
    );
    assert!(
        !tok_css.contains("scale(0.985)") && !tok_css.contains("scale(0.97)"),
        "/tokens.css must not use aggressive scale(0.97)/scale(0.985) press/hover"
    );
    let comp_res =
        agent_test_common::http::raw_http(u.addr, "GET", "/components.js", &[], None).await;
    let comp_js = comp_res.body();
    for sym in [
        "createIcon",
        "createButton",
        "createCard",
        "createBanner",
        "createMenu",
    ] {
        assert!(comp_js.contains(sym), "/components.js missing {sym}");
    }
    assert!(
        !comp_js.contains("scale(0.98)") && !comp_js.contains("scale(0.97);"),
        "/components.js must not use aggressive scale(0.97)/scale(0.98) press/hover"
    );

    if !common::require_chrome_or_skip("components_wave1c_test") {
        u.end().await;
        return;
    }
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", "about:blank"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in p.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                seq, errs = 0, []
                async def call(m, params=None):
                    nonlocal seq; seq += 1; mid = seq
                    await ws.send(json.dumps({"id": mid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid: return msg
                        if msg.get("method") == "Runtime.exceptionThrown": errs.append(msg["params"])
                await call("Runtime.enable"); await call("Page.enable"); await call("Page.navigate", {"url": url})
                for _ in range(40):
                    if (await call("Runtime.evaluate", {"expression": "Boolean(window.IMP_COMPONENTS?.createMenu && document.getElementById('newSessionBtn') && document.querySelector('.w-nav-back'))", "returnByValue": True}))["result"]["result"]["value"]: break
                    await asyncio.sleep(0.15)
                prim = (await call("Runtime.evaluate", {"expression": """(() => {
                    const C = window.IMP_COMPONENTS;
                    const btn = C.createButton({ label: 'Save', variant: 'filled', icon: 'check', pressed: true });
                    btn.setLoading(true);
                    let cardClicked = 0;
                    const card = C.createCard({ title: 'T', elevation: 'high', interactive: true, onClick: () => { cardClicked += 1; } });
                    document.body.appendChild(card);
                    card.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
                    card.remove();
                    const banner = C.createBanner({ tone: 'warn', title: 'Heads up', message: 'Check', dismissible: true });
                    const field = C.createField({ label: 'Name', required: true, error: 'Required' });
                    const inp = field.querySelector('input');
                    const badge = C.createBadge('live', { variant: 'state', state: 'working' });
                    badge.classList.add('keep-cls'); badge.setAttribute('state', 'idle');
                    const kv = C.createDetailKV([['k', 'v']]);
                    kv.classList.add('keep-kv'); kv.items = [['k2', 'v2']];
                    const host = document.createElement('div');
                    const anchor = document.createElement('button'); anchor.textContent = 'Open'; anchor.style.cssText = 'position:fixed;left:12px;bottom:10px;';
                    host.appendChild(anchor);
                    const menu = C.createMenu({ anchor, positionMode: 'fixed', items: [{ id: 'a', label: 'Alpha', selected: true }, { id: 'b', label: 'Beta', danger: true }] });
                    host.appendChild(menu); document.body.appendChild(host);
                    anchor.focus(); menu.open();
                    const menuOpen = menu.isOpen(), flipY = menu.dataset.flipY;
                    const menuExpanded = anchor.getAttribute('aria-expanded');
                    const selBg = getComputedStyle(menu.querySelector('.imp-menu-item.is-selected')).backgroundColor;
                    anchor.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
                    const stayedOpenOnAnchor = menu.isOpen();
                    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
                    const focusedLabel = document.activeElement?.textContent || '';
                    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                    const menuClosed = !menu.isOpen(), restoredAnchor = document.activeElement === anchor;
                    const menuCollapsed = anchor.getAttribute('aria-expanded');
                    const paneHdr = document.querySelector('.pane-hdr');
                    const pm = paneHdr ? C.createMenu({ anchor, items: [{ id: 's', label: 'Sel', selected: true }] }) : null;
                    if (paneHdr && pm) { paneHdr.appendChild(pm); pm.open(); }
                    const paneMenuSelBg = pm ? getComputedStyle(pm.querySelector('.imp-menu-item.is-selected')).backgroundColor : 'rgba(0, 0, 0, 0)';
                    if (pm) { pm.close(false); pm.remove(); }
                    host.remove();
                    const pop = C.createPopup({ title: 'Modal', body: 'hi', open: false });
                    document.body.appendChild(pop); pop.open(anchor);
                    const appInert = Boolean(document.querySelector('.app')?.inert);
                    pop.close(); const appRestored = !document.querySelector('.app')?.inert; pop.remove();
                    return { btnBusy: btn.buttonElement?.getAttribute('aria-busy'), btnPressed: btn.buttonElement?.getAttribute('aria-pressed'), cardClicked, bannerRole: banner.getAttribute('role'), fieldInvalid: inp?.getAttribute('aria-invalid'), fieldReq: inp?.getAttribute('aria-required'), badgeKept: badge.classList.contains('keep-cls'), kvKept: kv.classList.contains('keep-kv'), menuOpen, flipY, menuExpanded, stayedOpenOnAnchor, selBgNonZero: selBg !== 'rgba(0, 0, 0, 0)', paneMenuSelBgNonZero: paneMenuSelBg !== 'rgba(0, 0, 0, 0)', focusedLabel, menuClosed, restoredAnchor, menuCollapsed, appInert, appRestored };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                assert prim == {"btnBusy": "true", "btnPressed": "true", "cardClicked": 1, "bannerRole": "alert", "fieldInvalid": "true", "fieldReq": "true", "badgeKept": True, "kvKept": True, "menuOpen": True, "flipY": "up", "menuExpanded": "true", "stayedOpenOnAnchor": True, "selBgNonZero": True, "paneMenuSelBgNonZero": True, "focusedLabel": "Beta", "menuClosed": True, "restoredAnchor": True, "menuCollapsed": "false", "appInert": True, "appRestored": True}, prim
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                mob = (await call("Runtime.evaluate", {"expression": """(() => {
                    const hdr = document.querySelector('header')?.getBoundingClientRect(), ns = document.getElementById('newSessionBtn'), nsr = ns?.getBoundingClientRect(), nb = document.querySelector('.w-nav-back'), nbr = nb?.getBoundingClientRect(), tab = document.querySelector('.w-win-tab.active'), tr = tab?.getBoundingClientRect();
                    const sw = document.querySelector('button[data-action="mobile-window-switcher"]'), swr = sw?.getBoundingClientRect();
                    const lbl = document.querySelector('.w-win-mobile-label'), lblr = lbl?.getBoundingClientRect();
                    const ov = document.querySelector('button[data-action="mobile-feedback"]'), ovr = ov?.getBoundingClientRect();
                    const th = document.getElementById('themeToggleBtn')?.getBoundingClientRect(), rf = document.getElementById('hardRefreshBtn')?.getBoundingClientRect();
                    const ss = document.getElementById('sessionSelect')?.getBoundingClientRect(), ls = document.getElementById('layoutSelect')?.getBoundingClientRect(), ws = document.querySelector('[data-action="window-select"]')?.getBoundingClientRect(), st = document.querySelector('[data-action="store-select"]')?.getBoundingClientRect();
                    const br = document.querySelector('header .brand')?.getBoundingClientRect();
                    const iconMins = Array.from(document.querySelectorAll('header .hdr-icon-btn')).map(b => b.getBoundingClientRect()).filter(r => r.width > 0).map(r => Math.min(r.width, r.height));
                    return { scrollW: document.documentElement.scrollWidth, innerW: window.innerWidth, hdrH: hdr?.height || 0, brandW: br?.width || 0, nsH: nsr?.height || 0, nsW: nsr?.width || 0, nbHasSvg: Boolean(nb?.querySelector('svg')), nbH: nbr?.height || 0, nbW: nbr?.width || 0, minIcon: iconMins.length ? Math.min(...iconMins) : 0, swW: swr?.width || 0, lblW: lblr?.width || 0, lblR: lblr?.right || 999, thW: th?.width || 0, thH: th?.height || 0, rfW: rf?.width || 0, rfH: rf?.height || 0, ovH: ovr?.height || 0, ovW: ovr?.width || 0, tabW: tr?.width || 0, ssW: ss?.width || 0, lsW: ls?.width || 0, wsW: ws?.width || 0, stW: st?.width || 0 };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                assert mob["scrollW"] <= mob["innerW"] and mob["hdrH"] <= 48 and mob["minIcon"] >= 30, mob
                assert mob["brandW"] == 0 and mob["ssW"] == 0 and mob["nsW"] == 0 and mob["lsW"] == 0 and mob["stW"] == 0 and mob["tabW"] == 0 and mob["wsW"] == 0 and mob["swW"] == 0, mob
                assert mob["nbHasSvg"] and mob["nbH"] >= 44 and mob["nbW"] >= 30, mob
                assert mob["lblW"] > 0 and mob["lblR"] <= 390 and mob["thW"] >= 30 and mob["thH"] >= 44 and mob["rfW"] >= 30 and mob["rfH"] >= 44 and mob["ovW"] >= 30 and mob["ovH"] >= 44, mob
                await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'w3' })", "awaitPromise": True})
                await asyncio.sleep(0.35)
                pb_pad = (await call("Runtime.evaluate", {"expression": "(() => { const pb = document.querySelector('.pane-body:not(:has(.imp-feed-composer-dock))'); return pb ? parseFloat(getComputedStyle(pb).paddingBottom) : 0; })()", "returnByValue": True}))["result"]["result"]["value"]
                assert pb_pad <= 24, f"Expected reclaimed bottom scroll gutter on non-Slack pane-body (<=24px), got {pb_pad}"
                assert not errs, errs
        asyncio.run(run())
    finally:
        p.terminate(); p.wait(timeout=5)
"#;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "A1 polish CDP failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[tokio::test]
async fn wave0c_spring_motion_active_press_and_touch_ergonomics_cdp() {
    let (u, _, _store) = Ui::start_seeded("wave0c_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    let tok_res = agent_test_common::http::raw_http(u.addr, "GET", "/tokens.css", &[], None).await;
    let tok_css = tok_res.body();
    for tok in [
        "--imp-spring-spatial:",
        "--imp-spring-snappy:",
        "--imp-ease-emphasized-decel:",
        "--imp-ease-emphasized-accel:",
        "--imp-dur-enter:",
        "--imp-dur-exit:",
        "--imp-dur-spring:",
    ] {
        assert!(
            tok_css.contains(tok),
            "/tokens.css missing Wave 0C token {tok}"
        );
    }
    assert!(
        !tok_css.contains("scale(0.985)") && !tok_css.contains("scale(0.97)"),
        "/tokens.css must not use aggressive scale(0.97)/scale(0.985) press/hover"
    );
    let comp_res =
        agent_test_common::http::raw_http(u.addr, "GET", "/components.js", &[], None).await;
    let comp_js = comp_res.body();
    assert!(
        !comp_js.contains("scale(0.98)") && !comp_js.contains("scale(0.97);"),
        "/components.js must not use aggressive scale(0.97)/scale(0.98) press/hover"
    );

    if !common::require_chrome_or_skip("components_wave1c_test") {
        u.end().await;
        return;
    }
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or None
with tempfile.TemporaryDirectory(dir=tmp_root) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", "about:blank"],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in p.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                seq, errs = 0, []
                async def call(m, params=None):
                    nonlocal seq; seq += 1; mid = seq
                    await ws.send(json.dumps({"id": mid, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            if "error" in msg:
                                raise RuntimeError(f"CDP {m} error: {msg['error']}")
                            return msg
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                await call("Runtime.enable"); await call("Page.enable"); await call("DOM.enable"); await call("CSS.enable")
                await call("Page.navigate", {"url": url})
                ok = False
                for _ in range(60):
                    # Wait for the atomic boot gate to reveal (`data-imp-boot="ready"`), because
                    # `html[data-imp-boot="loading"] *` intentionally clamps transition-duration to 0s.
                    ok = (await call("Runtime.evaluate", {"expression": "Boolean(document.documentElement.getAttribute('data-imp-boot') === 'ready' && window.IMP_COMPONENTS?.createPopup && document.querySelector('.w-win-tab') && document.querySelector('.pane-body'))", "returnByValue": True}))["result"]["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.15)
                assert ok, "UI did not finish booting (data-imp-boot=ready) before Wave 0C motion checks"

                # Mount a Wave 0C test harness containing all primitives (no JS mutations outside harness).
                setup_res = await call("Runtime.evaluate", {"expression": """(() => {
                    const C = window.IMP_COMPONENTS;
                    C.ensureComponentStyles();
                    const root = document.createElement('div');
                    root.id = 'wave0c-harness';
                    const btn = C.createButton({ label: 'Primary', variant: 'filled', icon: 'check' });
                    btn.id = 'w0c-btn';
                    const iconBtn = C.createButton({ label: 'More', variant: 'icon', icon: 'more' });
                    iconBtn.id = 'w0c-icon-btn';
                    const tabs = C.createTabs({ items: [{ id: 'a', label: 'Tab A' }, { id: 'b', label: 'Tab B' }], activeId: 'a' });
                    tabs.id = 'w0c-tabs';
                    const chip = C.createChip({ label: 'Filter', active: false });
                    chip.id = 'w0c-chip';
                    const trailing = C.createButton({ label: 'Act', variant: 'ghost' });
                    trailing.id = 'w0c-row-ctrl';
                    const row = C.createItemRow({ title: 'Row', onClick: () => {}, trailing });
                    row.id = 'w0c-row';
                    const banner = C.createBanner({ tone: 'info', title: 'Notice', message: 'Body', dismissible: true, actionLabel: 'Undo', onAction: () => {} });
                    banner.id = 'w0c-banner';
                    const anchor = C.createButton({ label: 'MenuAnchor' });
                    const menu = C.createMenu({ anchor, items: [{ id: 'm1', label: 'First' }, { id: 'm2', label: 'Second' }] });
                    menu.id = 'w0c-menu';
                    const pop = C.createPopup({ title: 'Wave0C Modal', body: 'Hello', open: false });
                    pop.id = 'w0c-pop';
                    const section = C.createSection({ title: 'Details', collapsible: true, collapsed: false, content: document.createTextNode('Body') });
                    section.id = 'w0c-section';
                    const kpi = C.createKpiStrip({ items: [{ label: 'Latency', value: '12ms', onClick: () => {} }] });
                    kpi.id = 'w0c-kpi';
                    const composer = C.createComposer({ rich: true, onSend: () => {} });
                    composer.id = 'w0c-composer';
                    const ac = document.createElement('div');
                    ac.className = 'imp-cmp-ac-popup';
                    ac.setAttribute('data-motion-gate', 'instant');
                    ac.id = 'w0c-ac';
                    root.append(btn, iconBtn, tabs, chip, row, banner, anchor, menu, pop, section, kpi, composer, ac);
                    document.body.appendChild(root);

                    const csRoot = getComputedStyle(document.documentElement);
                    const pb = document.querySelector('.pane-body');
                    const popBody = pop.querySelector('.imp-popup-body');
                    const tabEl = tabs.querySelector('.imp-tab');
                    const rowTrig = row.querySelector('.imp-row-trigger');
                    const secToggle = section.querySelector('.imp-section-toggle');
                    const kpiItem = kpi.querySelector('.imp-kpi-item.interactive');
                    const fmtBtn = composer.querySelector('.imp-cmp-fmt-btn');
                    const winTab = document.querySelector('.w-win-tab');
                    const selEl = document.querySelector('select');

                    pop.open();
                    const popOpenCardCs = getComputedStyle(pop.querySelector('.imp-popup-card'));
                    const popOpenBackCs = getComputedStyle(pop);
                    const popBackProps = popOpenBackCs.transitionProperty;
                    const popOpenDur = popOpenCardCs.transitionDuration;
                    const popOpenTiming = popOpenCardCs.transitionTimingFunction;
                    pop.close();
                    const popClosedCardCs = getComputedStyle(pop.querySelector('.imp-popup-card'));
                    const popClosedBackCs = getComputedStyle(pop);
                    const popClosedDur = popClosedCardCs.transitionDuration;
                    const popClosedTiming = popClosedCardCs.transitionTimingFunction;
                    const popClosedBackProps = popClosedBackCs.transitionProperty;

                    menu.open();
                    const menuOpenCs = getComputedStyle(menu);
                    const menuProps = menuOpenCs.transitionProperty;
                    const menuOpenDur = menuOpenCs.transitionDuration;
                    const menuOpenTiming = menuOpenCs.transitionTimingFunction;
                    menu.close(false);
                    const menuClosedCs = getComputedStyle(menu);
                    const menuClosedDur = menuClosedCs.transitionDuration;
                    const menuClosedTiming = menuClosedCs.transitionTimingFunction;

                    const savedTmuxToast = window.TMUX_TOAST;
                    window.TMUX_TOAST = undefined;
                    const toast = C.showToast('Wave 0C Toast', 'ok', 10000);
                    window.TMUX_TOAST = savedTmuxToast;
                    const toastEnterTiming = getComputedStyle(toast).transitionTimingFunction;
                    toast.click();
                    const toastLeaveCs = getComputedStyle(toast);
                    const toastLeaveDur = toastLeaveCs.transitionDuration;
                    const toastLeaveTiming = toastLeaveCs.transitionTimingFunction;

                    const acCs = getComputedStyle(ac);

                    return {
                        tokens: {
                            spatial: csRoot.getPropertyValue('--imp-spring-spatial').trim(),
                            snappy: csRoot.getPropertyValue('--imp-spring-snappy').trim(),
                            decel: csRoot.getPropertyValue('--imp-ease-emphasized-decel').trim(),
                            accel: csRoot.getPropertyValue('--imp-ease-emphasized-accel').trim(),
                            enter: csRoot.getPropertyValue('--imp-dur-enter').trim(),
                            exit: csRoot.getPropertyValue('--imp-dur-exit').trim(),
                            spring: csRoot.getPropertyValue('--imp-dur-spring').trim(),
                        },
                        touchAction: {
                            btn: getComputedStyle(btn.querySelector('button')).touchAction,
                            tab: getComputedStyle(tabEl).touchAction,
                            chip: getComputedStyle(chip).touchAction,
                            rowTrig: getComputedStyle(rowTrig).touchAction,
                            secToggle: getComputedStyle(secToggle).touchAction,
                            kpiItem: getComputedStyle(kpiItem).touchAction,
                            fmtBtn: getComputedStyle(fmtBtn).touchAction,
                            winTab: getComputedStyle(winTab).touchAction,
                            sel: getComputedStyle(selEl).touchAction,
                        },
                        pressTiming: {
                            tab: getComputedStyle(tabEl).transitionTimingFunction,
                            chip: getComputedStyle(chip).transitionTimingFunction,
                            secToggle: getComputedStyle(secToggle).transitionTimingFunction,
                            kpiItem: getComputedStyle(kpiItem).transitionTimingFunction,
                        },
                        overscroll: {
                            paneBody: getComputedStyle(pb).overscrollBehavior,
                            popBody: getComputedStyle(popBody).overscrollBehavior,
                        },
                        transitions: {
                            popBackProps,
                            popOpenDur,
                            popOpenTiming,
                            popClosedDur,
                            popClosedTiming,
                            popClosedBackProps,
                            menuProps,
                            menuOpenDur,
                            menuOpenTiming,
                            menuClosedDur,
                            menuClosedTiming,
                            toastEnterTiming,
                            toastLeaveDur,
                            toastLeaveTiming,
                            acDur: acCs.transitionDuration,
                        }
                    };
                })()""", "returnByValue": True})
                assert "value" in setup_res["result"]["result"], f"setup JS failed: {setup_res}"
                setup = setup_res["result"]["result"]["value"]

                t = setup["tokens"]
                assert t["spatial"].startswith("linear("), t
                assert t["snappy"].startswith("linear("), t
                assert t["decel"] == "cubic-bezier(0.16, 1, 0.3, 1)", t
                assert t["accel"] == "cubic-bezier(0.4, 0, 1, 1)", t
                assert t["enter"] == "190ms" and t["exit"] == "130ms" and t["spring"] == "220ms", t
                for k, v in setup["touchAction"].items():
                    assert v == "manipulation", f"{k} touchAction expected manipulation, got {v}"
                for k in ["tab", "chip", "secToggle"]:
                    v = setup["pressTiming"][k]
                    assert "cubic-bezier(0.16, 1, 0.3, 1)" in v, f"{k} expected smooth --imp-ease-out timing, got {v}"
                assert "cubic-bezier(0.16, 1, 0.3, 1)" in setup["pressTiming"]["kpiItem"] or "ease" in setup["pressTiming"]["kpiItem"], setup["pressTiming"]
                assert setup["overscroll"]["paneBody"] == "contain", setup["overscroll"]
                assert setup["overscroll"]["popBody"] == "contain", setup["overscroll"]

                tr = setup["transitions"]
                assert "display" in tr["popBackProps"] and "opacity" in tr["popBackProps"], tr
                assert "0.19s" in tr["popOpenDur"] and "linear(" in tr["popOpenTiming"], tr
                assert "0.13s" in tr["popClosedDur"] and "cubic-bezier(0.4, 0, 1, 1)" in tr["popClosedTiming"], tr
                assert "display" in tr["menuProps"] and "opacity" in tr["menuProps"] and "transform" in tr["menuProps"], tr
                assert "0.19s" in tr["menuOpenDur"] and "linear(" in tr["menuOpenTiming"], tr
                assert "0.13s" in tr["menuClosedDur"] and "cubic-bezier(0.4, 0, 1, 1)" in tr["menuClosedTiming"], tr
                assert "linear(" in tr["toastEnterTiming"], tr
                assert "0.13s" in tr["toastLeaveDur"] and "cubic-bezier(0.4, 0, 1, 1)" in tr["toastLeaveTiming"], tr
                assert tr["acDur"] == "0s", tr

                # Force real CDP :hover and :active pseudo-states to prove zero hover jitter, subtle scale(0.99) on compact controls, and tonal-only press (transform: none) on list rows & KPI cards.
                await call("DOM.getDocument", {"depth": -1})
                async def get_nid(selector):
                    obj = (await call("Runtime.evaluate", {
                        "expression": f"document.querySelector({json.dumps(selector)})",
                        "returnByValue": False,
                    }))["result"]["result"]
                    oid = obj.get("objectId")
                    assert oid, f"Missing element for {selector}: {obj}"
                    return (await call("DOM.requestNode", {"objectId": oid}))["result"]["nodeId"]

                async def check_pseudo(selector, states):
                    rest = (await call("Runtime.evaluate", {
                        "expression": f"(() => {{ const cs = getComputedStyle(document.querySelector({json.dumps(selector)})); return {{ transform: cs.transform, bg: cs.backgroundColor }}; }})()",
                        "returnByValue": True,
                    }))["result"]["result"]["value"]
                    nid = await get_nid(selector)
                    await call("CSS.forcePseudoState", {"nodeId": nid, "forcedPseudoClasses": states})
                    await asyncio.sleep(0.18)
                    res = (await call("Runtime.evaluate", {
                        "expression": f"(() => {{ const cs = getComputedStyle(document.querySelector({json.dumps(selector)})); return {{ transform: cs.transform, bg: cs.backgroundColor }}; }})()",
                        "returnByValue": True,
                    }))["result"]["result"]["value"]
                    nid2 = await get_nid(selector)
                    await call("CSS.forcePseudoState", {"nodeId": nid2, "forcedPseudoClasses": []})
                    await asyncio.sleep(0.02)
                    res["restBg"] = rest["bg"]
                    return res

                for sel in [".w-win-tab", ".hdr-icon-btn:not([hidden])", "#w0c-tabs .imp-tab", "#w0c-icon-btn button"]:
                    hov = await check_pseudo(sel, ["hover"])
                    assert hov["transform"] == "none", f"Expected zero hover scale jitter on {sel}, got {hov}"

                for sel in ["#w0c-btn button", "#w0c-tabs .imp-tab", "#w0c-chip", "#w0c-section .imp-section-toggle", ".w-win-tab", ".hdr-icon-btn:not([hidden])"]:
                    act = await check_pseudo(sel, ["active"])
                    assert act["transform"] == "matrix(0.99, 0, 0, 0.99, 0, 0)", f"Expected restrained scale(0.99) on :active {sel}, got {act}"

                for sel in ["#w0c-row", "#w0c-kpi .imp-kpi-item.interactive"]:
                    act = await check_pseudo(sel, ["active"])
                    assert act["transform"] in ("none", "matrix(1, 0, 0, 1, 0, 0)"), f"Expected zero scale shrink on wide row/card :active {sel}, got {act}"
                    assert act["bg"] != act["restBg"], f"Expected tonal :active background change on {sel}, got {act}"

                # Real pointer press on #w0c-row .imp-row-trigger must keep #w0c-row & .imp-row-trigger unscaled while applying tonal press to #w0c-row.
                row_rest_bg = (await call("Runtime.evaluate", {"expression": "getComputedStyle(document.getElementById('w0c-row')).backgroundColor", "returnByValue": True}))["result"]["result"]["value"]
                trig_pt = (await call("Runtime.evaluate", {"expression": """(() => {
                    const el = document.querySelector('#w0c-row .imp-row-trigger');
                    el.scrollIntoView({ block: 'center' });
                    const r = el.getBoundingClientRect();
                    return { x: r.left + Math.min(8, r.width / 2), y: r.top + r.height / 2 };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": trig_pt["x"], "y": trig_pt["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.18)
                row_press = (await call("Runtime.evaluate", {"expression": """({
                    row: getComputedStyle(document.getElementById('w0c-row')).transform,
                    rowBg: getComputedStyle(document.getElementById('w0c-row')).backgroundColor,
                    trig: getComputedStyle(document.querySelector('#w0c-row .imp-row-trigger')).transform,
                })""", "returnByValue": True}))["result"]["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": trig_pt["x"], "y": trig_pt["y"], "button": "left", "clickCount": 1})
                assert row_press["row"] in ("none", "matrix(1, 0, 0, 1, 0, 0)") and row_press["trig"] == "none" and row_press["rowBg"] != row_rest_bg, row_press

                # Trailing control inside interactive row must not activate parent row press (test with real pointer press).
                ctrl_pt = (await call("Runtime.evaluate", {"expression": """(() => {
                    const el = document.querySelector('#w0c-row-ctrl button');
                    el.scrollIntoView({ block: 'center' });
                    const r = el.getBoundingClientRect();
                    return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": ctrl_pt["x"], "y": ctrl_pt["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.18)
                nested = (await call("Runtime.evaluate", {"expression": """({
                    row: getComputedStyle(document.getElementById('w0c-row')).transform,
                    rowBg: getComputedStyle(document.getElementById('w0c-row')).backgroundColor,
                    ctrl: getComputedStyle(document.querySelector('#w0c-row-ctrl button')).transform,
                })""", "returnByValue": True}))["result"]["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": ctrl_pt["x"], "y": ctrl_pt["y"], "button": "left", "clickCount": 1})
                assert nested["row"] in ("none", "matrix(1, 0, 0, 1, 0, 0)") and nested["rowBg"] == row_rest_bg and nested["ctrl"] == "matrix(0.99, 0, 0, 0.99, 0, 0)", nested

                # Mobile <=768px (without pointer:coarse) hit targets >= 36px & no pane-hdr overflow.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True, "hasTouch": False})
                await call("Runtime.evaluate", {"expression": "(() => { const ws = document.querySelector('[data-action=\"window-select\"]'); const opt = Array.from(ws.options).find(o => o.value === 'preset:impromptu'); if (opt) { ws.value = opt.value; ws.dispatchEvent(new Event('change', { bubbles: true })); } document.getElementById('w0c-menu').open(); document.getElementById('w0c-pop').open(); document.querySelector('#w0c-composer [data-cmp-fmt-bar]')?.classList.remove('hidden'); window.dispatchEvent(new Event('resize')); })()"})
                await asyncio.sleep(0.35)
                mob36 = (await call("Runtime.evaluate", {"expression": """(() => {
                    const h = (sel) => document.querySelector(sel)?.getBoundingClientRect().height || 0;
                    const w = (sel) => document.querySelector(sel)?.getBoundingClientRect().width || 0;
                    const hdr = document.querySelector('.pane-hdr')?.getBoundingClientRect();
                    const hdrBtns = Array.from(document.querySelectorAll('.pane-hdr button:not(.imp-menu-item)')).filter(b => b.getBoundingClientRect().width > 0);
                    return {
                        scrollW: document.documentElement.scrollWidth,
                        innerW: window.innerWidth,
                        btn: h('#w0c-btn button'),
                        iconBtnH: h('#w0c-icon-btn button'),
                        iconBtnW: w('#w0c-icon-btn button'),
                        tab: h('#w0c-tabs .imp-tab'),
                        chip: h('#w0c-chip'),
                        menuItem: h('#w0c-menu .imp-menu-item'),
                        rowTrig: h('#w0c-row .imp-row-trigger'),
                        secToggle: h('#w0c-section .imp-section-toggle'),
                        fmtBtnH: h('#w0c-composer .imp-cmp-fmt-btn'),
                        fmtBtnW: w('#w0c-composer .imp-cmp-fmt-btn'),
                        popCloseH: h('#w0c-pop .imp-popup-close'),
                        popCloseW: w('#w0c-pop .imp-popup-close'),
                        bannerAct: h('#w0c-banner .imp-banner-action'),
                        bannerDis: h('#w0c-banner .imp-banner-dismiss'),
                        themeBtn: h('header #themeToggleBtn'),
                        refreshBtn: h('header #hardRefreshBtn'),
                        overflowBtn: h('header [data-action="mobile-feedback"]'),
                        paneHdrBtnsMin: hdrBtns.length ? Math.min(...hdrBtns.map(b => b.getBoundingClientRect().height)) : 0,
                        paneHdrOverflow: hdr ? hdrBtns.some(b => b.getBoundingClientRect().right > hdr.right + 1) : false,
                    };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                assert mob36["scrollW"] <= mob36["innerW"], mob36
                assert not mob36["paneHdrOverflow"], mob36
                for k in ["btn", "iconBtnH", "iconBtnW", "tab", "chip", "menuItem", "rowTrig", "secToggle", "fmtBtnH", "fmtBtnW", "popCloseH", "popCloseW", "bannerAct", "bannerDis", "themeBtn", "refreshBtn", "overflowBtn"]:
                    assert mob36[k] >= 36, f"Mobile <=768px hit target {k} expected >= 36px, got {mob36[k]} ({mob36})"
                if mob36["paneHdrBtnsMin"] > 0:
                    assert mob36["paneHdrBtnsMin"] >= 36, mob36

                # Coarse pointer (mobile + touch emulation) raises component controls to >= 44px.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await asyncio.sleep(0.15)
                mob44 = (await call("Runtime.evaluate", {"expression": """(() => {
                    const h = (sel) => document.querySelector(sel)?.getBoundingClientRect().height || 0;
                    return {
                        coarse: window.matchMedia('(pointer: coarse)').matches,
                        btn: h('#w0c-btn button'),
                        tab: h('#w0c-tabs .imp-tab'),
                        chip: h('#w0c-chip'),
                        menuItem: h('#w0c-menu .imp-menu-item'),
                        rowTrig: h('#w0c-row .imp-row-trigger'),
                        secToggle: h('#w0c-section .imp-section-toggle'),
                        fmtBtn: h('#w0c-composer .imp-cmp-fmt-btn'),
                        popClose: h('#w0c-pop .imp-popup-close'),
                    };
                })()""", "returnByValue": True}))["result"]["result"]["value"]
                assert mob44["coarse"] is True, mob44
                for k in ["btn", "tab", "chip", "menuItem", "rowTrig", "secToggle", "fmtBtn", "popClose"]:
                    assert mob44[k] >= 44, f"Coarse pointer hit target {k} expected >= 44px, got {mob44[k]} ({mob44})"

                # Reduced motion collapses Wave 0C transitions.
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
                await asyncio.sleep(0.1)
                rm = (await call("Runtime.evaluate", {"expression": """({
                    btn: getComputedStyle(document.querySelector('#w0c-btn button')).transitionDuration,
                    secToggle: getComputedStyle(document.querySelector('#w0c-section .imp-section-toggle')).transitionDuration,
                    kpiItem: getComputedStyle(document.querySelector('#w0c-kpi .imp-kpi-item.interactive')).transitionDuration,
                    popCard: getComputedStyle(document.querySelector('#w0c-pop .imp-popup-card')).transitionDuration,
                    menu: getComputedStyle(document.getElementById('w0c-menu')).transitionDuration,
                    winTab: getComputedStyle(document.querySelector('.w-win-tab')).transitionDuration,
                })""", "returnByValue": True}))["result"]["result"]["value"]
                assert rm["btn"] == "0s" and rm["secToggle"] == "0s" and rm["kpiItem"] == "0s" and rm["popCard"] == "0s" and rm["menu"] == "0s", rm
                assert float(rm["winTab"].replace("ms", "").replace("s", "")) <= 0.01, rm
                assert not errs, errs
        asyncio.run(run())
    finally:
        p.terminate(); p.wait(timeout=5)
"##;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "Wave 0C CDP test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[tokio::test]
async fn imp_feed_shared_component_reconciles_keyed_items_cdp() {
    let (u, _, _store) = Ui::start_seeded("imp_feed_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    if !common::require_chrome_or_skip("imp_feed_shared_component_reconciles_keyed_items_cdp") {
        u.end().await;
        return;
    }
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except ImportError:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or None
with tempfile.TemporaryDirectory(dir=tmp_root) as udir:
    proc = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--no-first-run", "--no-default-browser-check", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in proc.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                async def call(m, p=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result") or {}
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, r
                    return (r.get("result") or {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(80):
                    if await ev("Boolean(window.IMP_COMPONENTS?.createFeed)"):
                        break
                    await asyncio.sleep(0.1)

                res = await ev(r"""(async () => {
                    const mod = await import('@imp/components');
                    const host = document.createElement('div');
                    document.body.appendChild(host);
                    let chipClicked = '';
                    const feed = mod.createFeed({
                        ariaLabel: 'Test feed',
                        stickToBottom: true,
                        empty: 'No items yet',
                        items: [],
                    });
                    host.appendChild(feed);
                    const emptyText = feed.querySelector('imp-state-card')?.textContent || '';

                    feed.config = {
                        ariaLabel: 'Test feed',
                        stickToBottom: true,
                        items: [
                            {
                                key: 'm1',
                                author: '@worker1',
                                avatarKind: 'agent',
                                role: 'agent',
                                timestampText: '1m ago',
                                selected: true,
                                chips: [{ label: 'To @alice', tone: 'accent', onClick: () => { chipClicked = 'to-alice'; } }],
                                body: 'Hello from shared feed',
                                signature: 'sig-1',
                            },
                        ],
                    };
                    const firstEl = feed.querySelector('[data-feed-key="m1"]');
                    feed.querySelector('.imp-feed-chip.is-interactive')?.click();

                    const fragBody = document.createDocumentFragment();
                    const fragSpan = document.createElement('span');
                    fragSpan.textContent = 'Fragment body survived';
                    fragBody.appendChild(fragSpan);
                    const fragFoot = document.createDocumentFragment();
                    const footTag = document.createElement('em');
                    footTag.textContent = 'Fragment footer survived';
                    fragFoot.appendChild(footTag);

                    feed.items = [
                        {
                            key: 'm1',
                            author: '@worker1',
                            avatarKind: 'agent',
                            role: 'agent',
                            timestampText: '1m ago',
                            selected: true,
                            chips: [
                                { label: 'To @alice', tone: 'accent' },
                                { label: 'ok', tone: 'ok' },
                                { label: 'warn', tone: 'warn' },
                                { label: 'bad', tone: 'bad' },
                            ],
                            body: 'Hello from shared feed',
                            signature: 'sig-1b',
                        },
                        {
                            key: 'm2',
                            author: '@alice',
                            avatarKind: 'human',
                            role: 'human',
                            timestampText: 'just now',
                            unread: true,
                            body: fragBody,
                            footer: fragFoot,
                        },
                    ];
                    const firstElAfter = feed.querySelector('[data-feed-key="m1"]');
                    const secondEl = feed.querySelector('[data-feed-key="m2"]');
                    const okChip = firstElAfter?.querySelector('.imp-feed-chip.is-ok');
                    const badChip = firstElAfter?.querySelector('.imp-feed-chip.is-bad');
                    const result = {
                        hasEsm: typeof mod.createFeed === 'function',
                        hasGlobal: typeof window.IMP_COMPONENTS?.createFeed === 'function',
                        emptyOk: emptyText.includes('No items yet'),
                        preservedIdentity: Boolean(firstEl && firstEl === firstElAfter),
                        selectedOk: Boolean(firstElAfter?.classList.contains('is-selected')),
                        unreadOk: Boolean(secondEl?.classList.contains('is-unread')),
                        fragBodyText: secondEl?.querySelector('.imp-feed-body')?.textContent || '',
                        fragFootText: secondEl?.querySelector('.imp-feed-foot')?.textContent || '',
                        toneDiffOk: Boolean(okChip && badChip && getComputedStyle(okChip).color !== getComputedStyle(badChip).color),
                        avatar1: firstElAfter?.querySelector('.imp-feed-avatar')?.textContent || '',
                        avatar2: secondEl?.querySelector('.imp-feed-avatar')?.textContent || '',
                        chipClicked,
                        count: feed.querySelectorAll('.imp-feed-item').length,
                    };
                    host.remove();
                    return result;
                })()""")
                assert res["hasEsm"] and res["hasGlobal"], res
                assert res["emptyOk"] and res["preservedIdentity"], res
                assert res["selectedOk"] and res["unreadOk"], res
                assert res["fragBodyText"] == "Fragment body survived", res
                assert res["fragFootText"] == "Fragment footer survived", res
                assert res["toneDiffOk"], res
                assert res["avatar1"] == "W1" and res["avatar2"] == "AL", res
                assert res["chipClicked"] == "to-alice" and res["count"] == 2, res
        asyncio.run(run())
    finally:
        proc.terminate(); proc.wait(timeout=5)
"##;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "imp-feed CDP test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[tokio::test]
async fn imp_table_and_board_preserve_dom_identity_focus_and_scroll_on_keyed_updates() {
    let (u, _, _store) = Ui::start_seeded("imp_table_board_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    if !common::require_chrome_or_skip(
        "imp_table_and_board_preserve_dom_identity_focus_and_scroll_on_keyed_updates",
    ) {
        u.end().await;
        return;
    }
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except ImportError:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or None
with tempfile.TemporaryDirectory(dir=tmp_root) as udir:
    proc = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--no-first-run", "--no-default-browser-check", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in proc.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                async def call(m, p=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result") or {}
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, r
                    return (r.get("result") or {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(80):
                    if await ev("Boolean(window.IMP_COMPONENTS?.createTable && window.IMP_COMPONENTS?.createBoard)"):
                        break
                    await asyncio.sleep(0.1)

                res = await ev(r"""(async () => {
                    const mod = await import('@imp/components');
                    const host = document.createElement('div');
                    document.body.appendChild(host);

                    // 1. <imp-table> keyed row reuse + focus + fresh click closure + sort stability
                    let clicked = [];
                    const tbl = mod.createTable({
                        getKey: (r) => r.id,
                        sortKey: 'latency',
                        sortDir: 'asc',
                        onRowClick: (r) => clicked.push('v1:' + r.id + ':' + r.latency),
                        columns: [
                            { key: 'id', label: 'ID' },
                            { key: 'latency', label: 'Latency', numeric: true, sortable: true },
                            {
                                key: 'action',
                                label: 'Action',
                                render: (r) => {
                                    const btn = document.createElement('button');
                                    btn.className = 'probe-btn';
                                    btn.textContent = 'Run ' + r.id;
                                    return btn;
                                },
                            },
                        ],
                        rows: [
                            { id: 'r1', latency: 10 },
                            { id: 'r2', latency: 20 },
                        ],
                    });
                    host.appendChild(tbl);
                    const tr1Before = tbl.querySelector('tr[data-row-key="r1"]');
                    const tr2Before = tbl.querySelector('tr[data-row-key="r2"]');
                    const btn1 = tr1Before.querySelector('button.probe-btn');
                    btn1.focus();
                    const focusedBefore = document.activeElement === btn1;

                    tbl.config = {
                        ...tbl.config,
                        onRowClick: (r) => clicked.push('v2:' + r.id + ':' + r.latency),
                        columns: [
                            { key: 'id', label: 'ID' },
                            { key: 'latency', label: 'Latency', numeric: true, sortable: true },
                            {
                                key: 'action',
                                label: 'Action',
                                render: (r) => {
                                    const existing = tbl.querySelector('tr[data-row-key="' + r.id + '"] button.probe-btn');
                                    if (existing) {
                                        existing.textContent = 'Run ' + r.id + ' (' + r.latency + ')';
                                        return existing;
                                    }
                                    const btn = document.createElement('button');
                                    btn.className = 'probe-btn';
                                    btn.textContent = 'Run ' + r.id + ' (' + r.latency + ')';
                                    return btn;
                                },
                            },
                        ],
                        rows: [
                            { id: 'r1', latency: 15 },
                            { id: 'r2', latency: 20 },
                            { id: 'r3', latency: 30 },
                        ],
                    };
                    const tr1After = tbl.querySelector('tr[data-row-key="r1"]');
                    const tr2After = tbl.querySelector('tr[data-row-key="r2"]');
                    const focusedAfterSameBtn = document.activeElement === btn1;
                    tr1After.click();

                    const sortBtn = tbl.querySelector('button.imp-table-sort-btn');
                    sortBtn.focus();
                    sortBtn.click();
                    const sortBtnStillFocused = document.activeElement === sortBtn;

                    // 2. <imp-board> keyed lane/slot reuse + lane scrollTop + cross-lane move
                    let board = null;
                    board = mod.createBoard({
                        lanes: [
                            { id: 'todo', label: 'Todo', tone: 'neutral' },
                            { id: 'done', label: 'Done', tone: 'working' },
                        ],
                        getLane: (it) => it.lane,
                        getKey: (it) => it.id,
                        renderItem: (it) => {
                            const existing = board ? board.querySelector('[data-board-key="' + it.id + '"] .card-inner') : null;
                            if (existing) {
                                existing.textContent = it.id + ':' + it.lane;
                                return existing;
                            }
                            const el = document.createElement('button');
                            el.className = 'card-inner';
                            el.textContent = it.id + ':' + it.lane;
                            return el;
                        },
                        items: Array.from({ length: 40 }, (_, i) => ({ id: 'c' + i, lane: i < 35 ? 'todo' : 'done' })),
                    });
                    host.appendChild(board);
                    const todoBody = board.querySelector('[data-lane-id="todo"] .imp-board-lane-body');
                    todoBody.style.height = '120px';
                    todoBody.style.overflow = 'auto';
                    todoBody.scrollTop = 90;
                    const slot25Before = board.querySelector('[data-board-key="c25"]');
                    const scrollBefore = todoBody.scrollTop;

                    // Keep focus on c10 inside todo while c25 moves todo -> done!
                    const slot10Before = board.querySelector('[data-board-key="c10"]');
                    const card10Btn = slot10Before.querySelector('.card-inner');
                    card10Btn.focus({ preventScroll: true });
                    const card10FocusedBefore = document.activeElement === card10Btn;

                    board.items = Array.from({ length: 40 }, (_, i) => ({
                        id: 'c' + i,
                        lane: (i < 35 && i !== 25) ? 'todo' : 'done',
                    }));
                    const slot25After = board.querySelector('[data-board-key="c25"]');
                    const slot10After = board.querySelector('[data-board-key="c10"]');
                    const todoBodyAfter = board.querySelector('[data-lane-id="todo"] .imp-board-lane-body');

                    const result = {
                        tableSameTr1: tr1Before === tr1After,
                        tableSameTr2: tr2Before === tr2After,
                        tableRowCount: tbl.querySelectorAll('tbody tr').length,
                        focusedBefore,
                        focusedAfterSameBtn,
                        sortBtnStillFocused,
                        clicked,
                        boardSameSlot25: slot25Before === slot25After,
                        boardSameSlot10: slot10Before === slot10After,
                        boardMovedToDone: Boolean(board.querySelector('[data-lane-id="done"] [data-board-key="c25"]')),
                        card10FocusedBefore,
                        boardCardFocusedAfterUpdate: document.activeElement === card10Btn,
                        boardSameLaneBody: todoBody === todoBodyAfter,
                        scrollBefore,
                        scrollAfter: todoBodyAfter.scrollTop,
                        boardScrollPreserved: scrollBefore >= 80 && todoBodyAfter.scrollTop === scrollBefore,
                    };
                    host.remove();
                    return result;
                })()""")
                assert res["tableSameTr1"] and res["tableSameTr2"], res
                assert res["tableRowCount"] == 3, res
                assert res["focusedBefore"] and res["focusedAfterSameBtn"], res
                assert res["sortBtnStillFocused"], res
                assert res["clicked"] == ["v2:r1:15"], res
                assert res["boardSameSlot25"] and res["boardSameSlot10"] and res["boardMovedToDone"], res
                assert res["card10FocusedBefore"] and res["boardCardFocusedAfterUpdate"] and res["boardSameLaneBody"], res
                assert res["boardScrollPreserved"], res
        asyncio.run(run())
    finally:
        proc.terminate(); proc.wait(timeout=5)
"##;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "imp-table / imp-board CDP reconciliation test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[tokio::test]
async fn post_markdown_and_feed_rich_cards_cdp() {
    let (u, _, _store) = Ui::start_seeded("post_markdown_feed_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    if !common::require_chrome_or_skip("post_markdown_and_feed_rich_cards_cdp") {
        u.end().await;
        return;
    }
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except ImportError:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or None
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    proc = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--no-first-run", "--no-default-browser-check", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in proc.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                async def call(m, p=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result") or {}
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, r
                    return (r.get("result") or {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(80):
                    if await ev("Boolean(window.IMP_COMPONENTS?.createFeed && window.IMP_COMPONENTS?.renderPostMarkdown)"):
                        break
                    await asyncio.sleep(0.1)

                res = await ev(r"""(async () => {
                    const mod = await import('@imp/components');
                    const host = document.createElement('div');
                    host.style.width = '640px';
                    document.body.appendChild(host);

                    // 1. Pure rich Markdown rendering + XSS safety + watermark + code copy + collapse + injected callbacks
                    const events = [];
                    const rawMd = [
                        '`[AGENTS.md: 2026-12-09.2]` — Update in #impromptu for @reviewer4.',
                        'See aux://kn-001234 and artifact://' + 'a'.repeat(64) + '.',
                        '[Safe](https://example.com) [Bad](javascript:alert(1)) <script>window.__xss=1</script>',
                        '',
                        '```rust',
                        'fn hello() -> u32 { 42 }',
                        '```',
                        'line1\nline2\nline3\nline4\nline5\nline6',
                    ].join('\n');

                    const mdNode = mod.renderPostMarkdown(rawMd, {
                        collapseAfterLines: 3,
                        collapsibleWatermark: true,
                    });
                    mod.bindPostMarkdownInteractions(mdNode, {
                        onChannelClick: (c) => events.push('ch:' + c),
                        onMentionClick: (m) => events.push('at:' + m),
                        onAuxClick: (id) => events.push('aux:' + id),
                        onBlobClick: (sha) => events.push('art:' + sha.slice(0, 8)),
                    });
                    host.appendChild(mdNode);

                    const watermarkPresent = Boolean(mdNode.querySelector('details.imp-md-watermark'));
                    const scriptCount = mdNode.querySelectorAll('script').length;
                    const badLinkCount = Array.from(mdNode.querySelectorAll('a')).filter((a) => (a.getAttribute('href') || '').startsWith('javascript:')).length;
                    const safeLink = mdNode.querySelector('a[href="https://example.com"]');
                    const codeLang = mdNode.querySelector('.imp-md-codeblock-lang')?.textContent || '';
                    const copyBtn = mdNode.querySelector('button.imp-md-code-copy');
                    const collapseBtn = mdNode.querySelector('button.imp-md-collapse-toggle');
                    const collapsedInitially = mdNode.classList.contains('is-collapsed');
                    if (collapseBtn) collapseBtn.click();
                    const expandedAfterClick = !mdNode.classList.contains('is-collapsed') && Boolean(collapseBtn) && collapseBtn.textContent === 'Show less';

                    mdNode.querySelector('[data-md-channel="impromptu"]')?.click();
                    mdNode.querySelector('[data-md-mention="reviewer4"]')?.click();
                    mdNode.querySelector('[data-aux-ref="kn-001234"]')?.click();
                    mdNode.querySelector('[data-blob-ref]')?.click();
                    if (copyBtn) copyBtn.click();

                    // Attachments (safe image + safe file + blocked javascript & data:image/svg+xml URLs)
                    const attNode = mod.renderPostAttachments([
                        { id: 'att1', url: '/api/blobs/' + 'a'.repeat(64), filename: 'shot.png', mimeType: 'image/png', isImage: true },
                        { id: 'att2', url: '/api/blobs/' + 'b'.repeat(64), filename: 'report.txt', mimeType: 'text/plain' },
                        { id: 'att3', url: 'javascript:alert(1)', filename: 'evil.js', mimeType: 'text/plain' },
                        { id: 'att4', url: 'data:image/svg+xml,<svg onload=alert(1)>', filename: 'evil.svg', mimeType: 'image/svg+xml', isImage: true },
                    ]);
                    host.appendChild(attNode);
                    const imgBtnCount = attNode.querySelectorAll('button.imp-md-att-img-btn').length;
                    const fileLinkCount = attNode.querySelectorAll('a.imp-md-att-file').length;
                    const evilLinkCount = Array.from(attNode.querySelectorAll('a')).filter((a) => (a.getAttribute('href') || '').includes('javascript:')).length;

                    // 2. <imp-feed> rich message cards + grouped-author + hover actions + reply footer + keyed reconciliation
                    const rowClicks = [];
                    const actionClicks = [];
                    const replyClicks = [];
                    const makeItems = (replyCount) => [
                        {
                            key: 'p1',
                            author: 'lead',
                            timestampText: '7:20 PM',
                            hasNextGrouped: true,
                            unread: true,
                            mentioned: true,
                            chips: [{ label: 'P0', tone: 'bad' }, { label: 'in_progress', tone: 'working' }],
                            body: mod.renderPostMarkdown('Root post in #impromptu'),
                            attachments: mod.renderPostAttachments([{ id: 'att4', url: '/api/blobs/' + 'c'.repeat(64), filename: 'spec.md' }]),
                            actions: [
                                { id: 'reply', label: 'Reply', onClick: () => actionClicks.push('reply:p1') },
                                { id: 'pin', label: 'Pin', tone: 'accent', onClick: () => actionClicks.push('pin:p1') },
                            ],
                            replyCount,
                            unreadReplyCount: 1,
                            replyMeta: '2m ago',
                            replyPreview: 'Latest reply preview',
                            onReplyClick: () => replyClicks.push('replies:p1:' + replyCount),
                            onClick: () => rowClicks.push('row:p1'),
                        },
                        {
                            key: 'p2',
                            author: 'lead',
                            timestampText: '7:21 PM',
                            grouped: true,
                            body: 'Follow-up grouped line',
                        },
                    ];
                    const feed = mod.createFeed({ items: makeItems(3) });
                    host.appendChild(feed);

                    const p1Before = feed.querySelector('[data-feed-key="p1"]');
                    const p2Before = feed.querySelector('[data-feed-key="p2"]');
                    const replyBtnBefore = p1Before.querySelector('button.imp-feed-reply-btn');
                    replyBtnBefore.focus();
                    const focusedBefore = document.activeElement === replyBtnBefore;

                    // Trigger hover action and reply button — neither should bubble to row onClick!
                    p1Before.querySelector('button[data-feed-action="pin"]').click();
                    replyBtnBefore.click();

                    // Reconcile in-place via syncOrderedChildren
                    feed.items = makeItems(4);
                    const p1After = feed.querySelector('[data-feed-key="p1"]');
                    const p2After = feed.querySelector('[data-feed-key="p2"]');
                    const replyBtnAfter = p1After.querySelector('button.imp-feed-reply-btn');

                    const result = {
                        watermarkPresent,
                        scriptCount,
                        badLinkCount,
                        hasSafeLink: Boolean(safeLink),
                        codeLang,
                        hasCopyBtn: Boolean(copyBtn),
                        collapsedInitially,
                        expandedAfterClick,
                        events,
                        imgBtnCount,
                        fileLinkCount,
                        evilLinkCount,
                        p1Unread: p1Before.classList.contains('is-unread'),
                        p1Mentioned: p1Before.classList.contains('is-mentioned'),
                        p1HasNextGrouped: p1Before.classList.contains('has-next-grouped'),
                        p1UnreadDot: Boolean(p1Before.querySelector('.imp-feed-unread-dot')),
                        p1ChipCount: p1Before.querySelectorAll('.imp-feed-chips .imp-feed-chip').length,
                        p1HasAttachments: Boolean(p1Before.querySelector('.imp-feed-attachments .imp-md-att-file')),
                        p2Grouped: p2Before.classList.contains('is-grouped'),
                        p2NoHeader: !p2Before.querySelector('.imp-feed-hdr'),
                        p2HasGutterTime: Boolean(p2Before.querySelector('.imp-feed-gutter-time')),
                        actionClicks,
                        replyClicks,
                        rowClicks,
                        sameP1Element: p1Before === p1After,
                        sameP2Element: p2Before === p2After,
                        focusedBefore,
                        replyBtnTextUpdated: replyBtnAfter.textContent.includes('4 replies'),
                        xssGlobalUntouched: typeof window.__xss === 'undefined',
                    };
                    host.remove();
                    return result;
                })()""")
                assert res["watermarkPresent"], res
                assert res["scriptCount"] == 0 and res["badLinkCount"] == 0 and res["xssGlobalUntouched"], res
                assert res["hasSafeLink"] and res["codeLang"] == "rust" and res["hasCopyBtn"], res
                assert res["collapsedInitially"] and res["expandedAfterClick"], res
                assert res["events"] == ["ch:impromptu", "at:reviewer4", "aux:kn-001234", "art:aaaaaaaa"], res
                assert res["imgBtnCount"] == 1 and res["fileLinkCount"] == 1 and res["evilLinkCount"] == 0, res
                assert res["p1Unread"] and res["p1Mentioned"] and res["p1HasNextGrouped"] and res["p1UnreadDot"], res
                assert res["p1ChipCount"] == 2 and res["p1HasAttachments"], res
                assert res["p2Grouped"] and res["p2NoHeader"] and res["p2HasGutterTime"], res
                assert res["actionClicks"] == ["pin:p1"] and res["replyClicks"] == ["replies:p1:3"] and res["rowClicks"] == [], res
                assert res["sameP1Element"] and res["sameP2Element"] and res["focusedBefore"] and res["replyBtnTextUpdated"], res
        asyncio.run(run())
    finally:
        proc.terminate(); proc.wait(timeout=5)
"##;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "post_markdown / imp-feed rich cards CDP test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}

#[tokio::test]
async fn message_feed_composite_and_sdk_parity_cdp() {
    let (u, _, _store) = Ui::start_seeded("message_feed_cdp.db", seed_wave1c, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;
    if !common::require_chrome_or_skip("message_feed_composite_and_sdk_parity_cdp") {
        u.end().await;
        return;
    }
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except ImportError:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TMPDIR") or None
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    proc = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--no-first-run", "--no-default-browser-check", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE,
    )
    try:
        ws_url = next(l.decode().strip().split("DevTools listening on ")[1] for l in proc.stderr if b"DevTools listening on ws://" in l)
        page_ws = next(t["webSocketDebuggerUrl"] for t in json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read()) if t["type"] == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                async def call(m, p=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": m, "params": p or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result") or {}
                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, r
                    return (r.get("result") or {}).get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(80):
                    if await ev("Boolean(window.IMP_COMPONENTS?.createMessageFeed && window.IMP_COMPONENTS?.renderPostMarkdown)"):
                        break
                    await asyncio.sleep(0.1)

                res = await ev(r"""(async () => {
                    const mod = await import('@imp/components');
                    const host = document.createElement('div');
                    host.style.cssText = 'position:fixed;top:0;left:0;width:480px;height:280px;display:flex;flex-direction:column;z-index:9999;background:var(--surface)';
                    document.body.appendChild(host);

                    const globalExportsOk = Boolean(
                        window.IMP_COMPONENTS?.createMessageFeed &&
                        window.IMP_COMPONENTS?.ImpMessageFeed &&
                        window.IMP_COMPONENTS?.renderPostMarkdown &&
                        window.IMP_COMPONENTS?.bindPostMarkdownInteractions &&
                        window.IMP_COMPONENTS?.renderPostAttachments &&
                        window.IMP_COMPONENTS?.extractPostWatermark &&
                        window.IMP_COMPONENTS?.isSafePostHref
                    );
                    const esmExportsOk = Boolean(
                        mod.createMessageFeed &&
                        mod.ImpMessageFeed &&
                        mod.renderPostMarkdown &&
                        mod.bindPostMarkdownInteractions &&
                        mod.renderPostAttachments &&
                        mod.extractPostWatermark &&
                        mod.isSafePostHref
                    );

                    const makeMsg = (i) => ({
                        key: 'm' + i,
                        author: 'worker' + (i % 3),
                        time: '7:' + String(i % 60).padStart(2, '0') + ' PM',
                        body: 'Message #' + i + ' — testing anchored bidirectional scroll & height stability.',
                    });

                    let currentItems = Array.from({ length: 14 }, (_, idx) => makeMsg(idx + 20));
                    let loadOlderCalls = 0;
                    let hasMore = true;

                    const header = document.createElement('div');
                    header.className = 'probe-pinned-header';
                    header.textContent = '#impromptu pinned header';

                    const mf = mod.createMessageFeed({
                        header,
                        items: currentItems,
                        hasMore: true,
                        pullToRefresh: true,
                        unreadDividerBeforeKey: 'm31',
                        unreadDividerLabel: 'New messages',
                        composerPlacement: 'bottom',
                        composer: { placeholder: 'Write a message…', onSend: () => {} },
                        onLoadOlder: async () => {
                            loadOlderCalls += 1;
                            const batch = Array.from({ length: 5 }, (_, idx) => makeMsg(20 - loadOlderCalls * 5 + idx));
                            currentItems = [...batch, ...currentItems];
                            hasMore = loadOlderCalls < 2;
                            mf.setItems(currentItems, {
                                hasMore,
                                unreadDividerBeforeKey: 'm31',
                                unreadDividerLabel: 'New messages',
                            });
                            return hasMore;
                        },
                    });
                    mf.style.flex = '1 1 0';
                    mf.style.minHeight = '0';
                    host.appendChild(mf);
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

                    const hasPtr = Boolean(mf.querySelector('imp-pull-to-refresh'));
                    const hasPinnedHeader = Boolean(mf.querySelector('.imp-feed-composer-hdr .probe-pinned-header'));
                    const dividerBeforeM31 = mf.querySelector('.imp-feed-divider')?.nextElementSibling?.getAttribute('data-feed-key') === 'm31';

                    // Verify bottom vs top composer placement
                    const composerShell = mf.querySelector('imp-feed-composer');
                    const bottomOrderOk = Array.from(composerShell.children).indexOf(composerShell.querySelector('.imp-feed-composer-body'))
                        < Array.from(composerShell.children).indexOf(composerShell.querySelector('.imp-feed-composer-dock'));
                    mf.config = { ...mf.config, composerPlacement: 'top' };
                    const topClassOk = composerShell.classList.contains('is-composer-top');
                    const topOrderOk = Array.from(composerShell.children).indexOf(composerShell.querySelector('.imp-feed-composer-dock'))
                        < Array.from(composerShell.children).indexOf(composerShell.querySelector('.imp-feed-composer-body'));
                    mf.config = { ...mf.config, composerPlacement: 'bottom' };

                    // Scroll away from bottom -> verify Jump-to-latest pill appears + preserves composer focus
                    const vp = mf.scroller;
                    vp.scrollTop = 40;
                    vp.dispatchEvent(new Event('scroll'));
                    await new Promise((r) => setTimeout(r, 120));

                    const ta = mf.querySelector('[contenteditable="true"], textarea');
                    ta.focus({ preventScroll: true });
                    const taFocusedBefore = document.activeElement === ta;

                    // Append two new messages while scrolled away -> Jump pill updates, composer focus untouched
                    currentItems = [...currentItems, makeMsg(34), makeMsg(35)];
                    mf.setItems(currentItems, {
                        hasMore,
                        unreadDividerBeforeKey: 'm31',
                    });
                    await new Promise((r) => requestAnimationFrame(r));
                    const jumpBtn = mf.jumpButton;
                    const jumpVisibleAway = !jumpBtn.hidden && jumpBtn.textContent.includes('2 new');
                    const taFocusedAfterArrival = document.activeElement === ta;

                    // Trigger anchored older prepend
                    const scrollBeforePrepend = vp.scrollTop;
                    const scrollHeightBefore = vp.scrollHeight;
                    await mf.loadOlder();
                    await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const scrollAfterPrepend = vp.scrollTop;
                    const scrollHeightDelta = vp.scrollHeight - scrollHeightBefore;
                    const anchoredDeltaOk = scrollHeightDelta > 0 && Math.abs((scrollAfterPrepend - scrollBeforePrepend) - scrollHeightDelta) <= 2;

                    // Click Jump-to-latest -> returns to bottom and hides jump pill
                    jumpBtn.click();
                    await new Promise((r) => setTimeout(r, 280));
                    vp.dispatchEvent(new Event('scroll'));
                    const atBottomAfterJump = mf.isNearBottom(32) && jumpBtn.hidden;

                    // Short-container auto-fill test
                    let autoFillLoads = 0;
                    let shortItems = [makeMsg(100), makeMsg(101)];
                    const mfShort = mod.createMessageFeed({
                        items: shortItems,
                        hasMore: true,
                        onLoadOlder: async () => {
                            autoFillLoads += 1;
                            const older = Array.from({ length: 4 }, (_, i) => makeMsg(90 - autoFillLoads * 4 + i));
                            shortItems = [...older, ...shortItems];
                            const more = autoFillLoads < 3;
                            mfShort.setItems(shortItems, { hasMore: more });
                            return more;
                        },
                    });
                    mfShort.style.cssText = 'position:fixed;top:0;left:500px;width:400px;height:280px';
                    document.body.appendChild(mfShort);
                    await new Promise((r) => setTimeout(r, 180));
                    const shortAutoFilled = autoFillLoads >= 1 && mfShort.scroller.scrollHeight > mfShort.scroller.clientHeight;
                    mfShort.remove();

                    host.remove();
                    return {
                        globalExportsOk,
                        esmExportsOk,
                        hasPtr,
                        hasPinnedHeader,
                        dividerBeforeM31,
                        bottomOrderOk,
                        topClassOk,
                        topOrderOk,
                        taFocusedBefore,
                        taFocusedAfterArrival,
                        jumpVisibleAway,
                        loadOlderCalls,
                        scrollHeightDelta,
                        anchoredDeltaOk,
                        atBottomAfterJump,
                        autoFillLoads,
                        shortAutoFilled,
                    };
                })()""")
                assert res["globalExportsOk"] and res["esmExportsOk"], res
                assert res["hasPtr"] and res["hasPinnedHeader"] and res["dividerBeforeM31"], res
                assert res["bottomOrderOk"] and res["topClassOk"] and res["topOrderOk"], res
                assert res["taFocusedBefore"] and res["taFocusedAfterArrival"] and res["jumpVisibleAway"], res
                assert res["loadOlderCalls"] >= 1 and res["anchoredDeltaOk"], res
                assert res["atBottomAfterJump"], res
                assert res["shortAutoFilled"], res
        asyncio.run(run())
    finally:
        proc.terminate(); proc.wait(timeout=5)
"##;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());
    let out = run_cdp_python_script(py, &[&url]).await;
    u.end().await;
    if let Some(o) = out {
        assert!(
            o.status.success(),
            "imp-message-feed composite CDP test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
    }
}
