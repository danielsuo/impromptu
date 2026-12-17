//! Regression tests for `task-5891`: fast, crisp, zero-CLS boot sequence across
//! mobile (`390x844`, `443x511`) and desktop (`1440x900`) in Light & Dark themes,
//! including cold, warm, `500ms`-delayed `/api/state`, and HTTP-500 fallback loads.

use crate::common::*;

#[tokio::test]
async fn boot_shell_html_contract_and_cached_version() {
    let u = Ui::start_seeded("boot_shell_contract.db", |_, _| {}, |c| c).await;

    let rz = agent_test_common::http::raw_http(u.addr, "GET", "/readyz", &[], None).await;
    assert_eq!(rz.status, 200);
    let rz_json: serde_json::Value = serde_json::from_str(rz.body()).unwrap();
    let ui_ver = rz_json["ui_version"].as_str().expect("readyz ui_version");

    let idx = agent_test_common::http::raw_http(u.addr, "GET", "/", &[], None).await;
    assert_eq!(idx.status, 200);
    let html = idx.body();

    let idx2 = agent_test_common::http::raw_http(u.addr, "GET", "/index.html", &[], None).await;
    assert_eq!(idx2.status, 200);
    assert_eq!(html, idx2.body(), "GET / and GET /index.html must match");

    let expected_meta = format!("<meta name=\"store-ui-version\" content=\"{ui_ver}\">");
    assert!(html.contains(&expected_meta), "GET / missing cached store-ui-version meta");

    let head_end = html.find("</head>").expect("missing </head>");
    let importmap_pos = html.find("<script type=\"importmap\">").expect("missing importmap");
    let boot_css_pos = html.find("<style id=\"imp-boot-css\">").expect("missing imp-boot-css");
    let boot_css_end = html[boot_css_pos..].find("</style>").expect("unclosed imp-boot-css") + boot_css_pos;
    let preload_pos = html
        .find("<link rel=\"modulepreload\" href=\"/core/workspace/index.js\">")
        .expect("missing workspace modulepreload");
    let boot_js_pos = html.find("<script id=\"imp-boot-js\">").expect("missing imp-boot-js");
    let tokens_pos = html
        .find("<link id=\"imp-tokens-css\" rel=\"stylesheet\" href=\"/tokens.css\">")
        .expect("missing imp-tokens-css");
    let components_pos = html
        .find("<script type=\"module\" src=\"/components.js\">")
        .expect("missing /components.js");

    assert!(importmap_pos < preload_pos, "importmap must precede modulepreload links");
    assert!(boot_css_pos < tokens_pos, "critical boot CSS must precede /tokens.css");
    assert!(boot_js_pos < tokens_pos, "boot prefetch script must precede /tokens.css");
    assert!(tokens_pos < head_end, "tokens.css must stay inside <head>");
    assert!(head_end < components_pos, "components.js must stay in <body>");
    assert!(
        !html[boot_css_pos..boot_css_end].contains("!important"),
        "imp-boot-css must not use !important"
    );
    for href in [
        "/sdk/components.js",
        "/sdk/motion.js",
        "/sdk/doors.js",
        "/core/workspace/index.js",
        "/widgets/bar/index.js",
        "/widgets/palette/index.js",
        "/widgets/pet/index.js",
    ] {
        assert!(
            html.contains(&format!("<link rel=\"modulepreload\" href=\"{href}\">")),
            "missing modulepreload for {href}"
        );
    }
    assert!(html.contains("id=\"impBootShell\""), "missing #impBootShell");
    assert!(
        html.contains("} else if (uiState) { stage.innerHTML = \"\"; stage.textContent = \"No active window. Use + Window or + Session.\"; }"),
        "premature empty-window text must be guarded on uiState"
    );

    let post_root = agent_test_common::http::raw_http(u.addr, "POST", "/", &[], None).await;
    assert_eq!(post_root.status, 405, "POST / must remain 405 Method Not Allowed");

    let gal = agent_test_common::http::raw_http(u.addr, "GET", "/components", &[], None).await;
    assert_eq!(gal.status, 200);
    assert!(
        !gal.body().contains("impBootShell") && !gal.body().contains("imp-boot-js"),
        "/components gallery must not include workspace boot shell or state prefetch"
    );

    u.end().await;
}

#[tokio::test]
async fn boot_sequence_zero_cls_and_no_flash_cdp() {
    if !require_chrome_or_skip("boot_sequence_test") {
        return;
    }

    let u = Ui::start_seeded(
        "boot_sequence_cdp.db",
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

    u.req("POST", "/api/tags", Some(r#"{"tag":"design"}"#), 200)
        .await;
    let p_gen = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Boot sequence smoke post in #general","author":"human"}}"#),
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
            Some(r#"{"kind":"post","body":{"text":"Ready and crisp on frame 0.","author":"lead"}}"#),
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
if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)

CASES = [
    ("mob_390_dark_cold",   390,  844, "dark",  0,   True,  False),
    ("mob_390_dark_slow",   390,  844, "dark",  500, True,  False),
    ("mob_443_light_slow",  443,  511, "light", 500, True,  False),
    ("mob_443_dark_warm",   443,  511, "dark",  0,   False, False),
    ("desk_1440_light_cold", 1440, 900, "light", 0,  True,  False),
    ("desk_1440_dark_slow",  1440, 900, "dark",  500, True, False),
    ("desk_1440_light_warm", 1440, 900, "light", 0,  False, False),
    ("desk_1440_state_500",  1440, 900, "dark",  0,  True,  True),
]

def build_init_js(theme):
    return f"""
    (() => {{
      try {{ localStorage.setItem('imp_theme', {json.dumps(theme)}); }} catch (e) {{}}
      window.__origFetchRef = window.fetch;
      window.__bootLog = {{ shifts: [], cls: 0, snaps: [], bootSeq: [], sawNoActiveWin: false, revealAt: null }};
      try {{
        new PerformanceObserver((list) => {{
          for (const e of list.getEntries()) {{
            if (!e.hadRecentInput) {{
              window.__bootLog.cls += e.value;
              window.__bootLog.shifts.push({{
                t: Math.round(e.startTime),
                v: Number(e.value.toFixed(6)),
                src: (e.sources || []).map(s => {{
                  const n = s.node;
                  const tag = n ? (n.tagName + (n.id ? '#' + n.id : '') + (typeof n.className === 'string' && n.className.trim() ? '.' + n.className.trim().split(/\\s+/).slice(0,2).join('.') : '')) : '?';
                  return {{
                    tag,
                    prev: s.previousRect && [Math.round(s.previousRect.x), Math.round(s.previousRect.y), Math.round(s.previousRect.width), Math.round(s.previousRect.height)],
                    cur: s.currentRect && [Math.round(s.currentRect.x), Math.round(s.currentRect.y), Math.round(s.currentRect.width), Math.round(s.currentRect.height)],
                  }};
                }}),
              }});
            }}
          }}
        }}).observe({{ type: 'layout-shift', buffered: true }});
      }} catch (e) {{}}
      const vis = (sel) => {{
        const el = document.querySelector(sel);
        if (!el) return false;
        for (let cur = el; cur && cur.nodeType === 1; cur = cur.parentElement) {{
          const cs = getComputedStyle(cur);
          if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) <= 0) return false;
        }}
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      }};
      const rectH = (sel) => {{
        const el = document.querySelector(sel);
        if (!el || getComputedStyle(el).display === 'none') return -1;
        return Math.round(el.getBoundingClientRect().height);
      }};
      let lastBoot = null;
      let lastSig = '';
      const obs = new MutationObserver(() => {{
        const de = document.documentElement;
        const b = de ? de.getAttribute('data-imp-boot') : null;
        if (b !== lastBoot) {{
          lastBoot = b;
          window.__bootLog.bootSeq.push({{ b, t: Math.round(performance.now()) }});
          if (b === 'ready' && window.__bootLog.revealAt === null) {{
            window.__bootLog.revealAt = Math.round(performance.now());
          }}
        }}
        const st = document.getElementById('stage');
        if (st && (st.textContent || '').includes('No active window')) {{
          window.__bootLog.sawNoActiveWin = true;
        }}
      }});
      obs.observe(document, {{ childList: true, subtree: true, attributes: true, attributeFilter: ['data-imp-boot'] }});
      const sample = () => {{
        if (document.body) {{
          const app = document.querySelector('.app');
          const hdr = document.querySelector('.app > header');
          const main = document.querySelector('.app > main');
          const stage = document.getElementById('stage');
          const hr = hdr ? hdr.getBoundingClientRect() : null;
          const skelEl = document.querySelector('#impBootShell .imp-boot-skel');
          const visUndef = Array.from(document.querySelectorAll(':not(:defined)')).filter(el => {{
            const cs = getComputedStyle(el);
            const r = el.getBoundingClientRect();
            return cs.display !== 'none' && cs.visibility !== 'hidden' && r.width > 0 && r.height > 0;
          }}).map(e => e.tagName.toLowerCase());
          const snap = {{
            t: Math.round(performance.now()),
            boot: document.documentElement.getAttribute('data-imp-boot'),
            theme: document.documentElement.getAttribute('data-theme'),
            bg: getComputedStyle(document.body).backgroundColor,
            appHidden: app ? (getComputedStyle(app).visibility === 'hidden' || Number(getComputedStyle(app).opacity) === 0) : true,
            hdrH: hr ? Math.round(hr.height) : -1,
            mainPt: main ? getComputedStyle(main).paddingTop : '',
            mainPb: main ? getComputedStyle(main).paddingBottom : '',
            shellVis: vis('#impBootShell'),
            shellHdrH: rectH('#impBootShell .imp-boot-hdr'),
            shellOmniH: rectH('#impBootShell .imp-boot-omni'),
            skelOp: skelEl ? Number(Number(getComputedStyle(skelEl).opacity).toFixed(2)) : -1,
            rawBrand: vis('.app > header > .brand'),
            rawSess: vis('.app > header > #sessionSelect'),
            rawNewSess: vis('.app > header > #newSessionBtn'),
            rawNewWin: vis('.app > header > #newWindowBtn'),
            rawClone: vis('.app > header > #cloneWindowBtn'),
            rawLayout: vis('.app > header > #layoutSelect'),
            rawCmd: vis('.app > header #hdrRight > #cmdForm'),
            rawRefresh: vis('.app > header #hdrRight > #hardRefreshBtn'),
            winBar: vis('#impHeaderWinBar .w-window-bar'),
            hdrActs: vis('#hdrRight .w-header-actions'),
            ftrVis: vis('.app > footer'),
            panes: document.querySelectorAll('#stage .pane').length,
            mobOmni: vis('#floatingLayer [data-mobile-omni="1"] .w-omni'),
            noActiveWin: Boolean(stage && (stage.textContent || '').includes('No active window')),
            visUndef,
          }};
          const sig = JSON.stringify({{ ...snap, t: 0, skelOp: 0 }});
          if (sig !== lastSig) {{
            lastSig = sig;
            window.__bootLog.snaps.push(snap);
          }}
        }}
        if (performance.now() < 4500) requestAnimationFrame(sample);
      }};
      requestAnimationFrame(sample);
    }})();
    """

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--window-size=1440,900", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    try:
        ws_url = None
        for _ in range(40):
            time.sleep(0.15)
            try:
                port = open(f"{udir}/DevToolsActivePort").read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevTools websocket did not come up"

        async def run():
            async with websockets.connect(ws_url, max_size=64 * 1024 * 1024) as ws:
                mid = 0
                pending = {}
                paused = []
                exceptions = []
                fail_state_500 = False
                fail_500_count = 0

                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    rid = mid
                    fut = asyncio.get_event_loop().create_future()
                    pending[rid] = fut
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    return await fut

                async def reader():
                    nonlocal fail_500_count
                    try:
                        async for raw in ws:
                            msg = json.loads(raw)
                            if "id" in msg and msg["id"] in pending:
                                pending.pop(msg["id"]).set_result(msg)
                            elif msg.get("method") == "Fetch.requestPaused":
                                pr = msg["params"]
                                rurl = pr["request"]["url"]
                                if fail_state_500 and rurl.endswith("/api/state") and "/tmux/" not in rurl and fail_500_count == 0:
                                    fail_500_count += 1
                                    body_b64 = base64.b64encode(b'{"error":"simulated"}').decode()
                                    asyncio.create_task(call("Fetch.fulfillRequest", {
                                        "requestId": pr["requestId"],
                                        "responseCode": 500,
                                        "responseHeaders": [{"name": "Content-Type", "value": "application/json"}],
                                        "body": body_b64,
                                    }))
                                else:
                                    paused.append((time.monotonic(), pr["requestId"], rurl))
                            elif msg.get("method") == "Runtime.exceptionThrown":
                                ed = msg["params"].get("exceptionDetails", {})
                                desc = ed.get("exception", {}).get("description") or ed.get("text", "exception")
                                exceptions.append(f"{desc} ({ed.get('url','')}:{ed.get('lineNumber','')})")
                    except Exception:
                        pass

                async def eval_js(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True})
                    return r.get("result", {}).get("result", {}).get("value")

                async def save_shot(name):
                    if not shot_dir:
                        return
                    r = await call("Page.captureScreenshot", {"format": "png"})
                    data = r.get("result", {}).get("data")
                    if data:
                        with open(os.path.join(shot_dir, f"{name}.png"), "wb") as f:
                            f.write(base64.b64decode(data))

                rtask = asyncio.create_task(reader())
                await call("Page.enable")
                await call("Runtime.enable")
                await call("Network.enable")

                active_script_id = None
                results = []

                for name, w, h, theme, delay_ms, cold, is_500 in CASES:
                    is_mob = w <= 768
                    exp_hdr = 48 if is_mob else 41
                    exp_bg = "oklch(0.145 0.016 250)" if theme == "dark" else "oklch(0.935 0.01 250)"

                    await call("Page.navigate", {"url": "about:blank"})
                    await asyncio.sleep(0.05)
                    if active_script_id:
                        await call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": active_script_id})
                        active_script_id = None
                    if cold:
                        await call("Network.clearBrowserCache")
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": w, "height": h, "deviceScaleFactor": 1, "mobile": is_mob,
                    })
                    add_r = await call("Page.addScriptToEvaluateOnNewDocument", {"source": build_init_js(theme)})
                    active_script_id = add_r["result"]["identifier"]

                    exceptions.clear()
                    paused.clear()
                    fail_state_500 = is_500
                    fail_500_count = 0
                    use_fetch = delay_ms > 0 or is_500
                    if use_fetch:
                        await call("Fetch.enable", {"patterns": [{"urlPattern": "*/api/state*"}]})

                    stop_rel = False
                    async def releaser():
                        while not stop_rel:
                            await asyncio.sleep(0.015)
                            now = time.monotonic()
                            keep = []
                            for ts, rid, rurl in list(paused):
                                # Delay only /api/state (not /tmux/api/state) so we also verify
                                # the shell stays steady while tmux is ready and store is pending.
                                wait_ms = 0 if (is_500 or "/tmux/" in rurl) else delay_ms
                                if (now - ts) * 1000 >= wait_ms:
                                    asyncio.create_task(call("Fetch.continueRequest", {"requestId": rid}))
                                else:
                                    keep.append((ts, rid, rurl))
                            paused[:] = keep
                    rel_task = asyncio.create_task(releaser()) if use_fetch else None

                    await call("Page.navigate", {"url": url})

                    mid_check = None
                    if delay_ms >= 500:
                        await asyncio.sleep(0.30)
                        mid_check = await eval_js("""({
                          boot: document.documentElement.getAttribute('data-imp-boot'),
                          shell: Boolean(document.getElementById('impBootShell')),
                          skelOp: (() => { const e = document.querySelector('#impBootShell .imp-boot-skel'); return e ? Number(getComputedStyle(e).opacity) : -1; })(),
                          bg: getComputedStyle(document.body).backgroundColor,
                          hdrH: Math.round(document.querySelector('#impBootShell .imp-boot-hdr')?.getBoundingClientRect().height || -1),
                          omniH: Math.round(document.querySelector('#impBootShell .imp-boot-omni')?.getBoundingClientRect().height || -1),
                        })""")
                        await save_shot(f"{name}_loading")

                    # Wait until data-imp-boot === 'ready'
                    ready = False
                    for _ in range(90):
                        st = await eval_js("document.documentElement.getAttribute('data-imp-boot')")
                        if st == "ready":
                            ready = True
                            break
                        await asyncio.sleep(0.05)
                    assert ready, f"{name}: did not reach data-imp-boot=ready"

                    # Wait briefly after reveal to catch any post-reveal layout shifts.
                    await asyncio.sleep(0.45)
                    await save_shot(f"{name}_settled")

                    if rel_task:
                        stop_rel = True
                        await rel_task
                        for _, rid, _ in paused:
                            await call("Fetch.continueRequest", {"requestId": rid})
                        paused.clear()
                        await call("Fetch.disable")

                    report = json.loads(await eval_js("""JSON.stringify({
                      log: window.__bootLog,
                      shellExists: Boolean(document.getElementById('impBootShell')),
                      fetchRestored: window.fetch === window.__origFetchRef,
                      paint: performance.getEntriesByType('paint').map(e => ({ name: e.name, t: Math.round(e.startTime) })),
                      nav: (() => { const n = performance.getEntriesByType('navigation')[0]; return n ? { respEnd: Math.round(n.responseEnd), dcl: Math.round(n.domContentLoadedEventEnd), load: Math.round(n.loadEventEnd) } : null; })(),
                      res: performance.getEntriesByType('resource')
                        .filter(r => r.name.endsWith('/api/state') || r.name.endsWith('/widgets.js'))
                        .map(r => ({ name: r.name.replace(location.origin, ''), s: Math.round(r.startTime), e: Math.round(r.responseEnd) })),
                      finalWinBar: Boolean(document.querySelector('#impHeaderWinBar .w-window-bar')),
                      finalHdrActs: Boolean(document.querySelector('#hdrRight .w-header-actions')),
                      finalPanes: document.querySelectorAll('#stage .pane').length,
                      finalMobOmni: Boolean(document.querySelector('#floatingLayer [data-mobile-omni="1"] .w-omni')),
                      finalOmniH: document.documentElement.style.getPropertyValue('--imp-mobile-omni-h'),
                      finalMainPb: getComputedStyle(document.querySelector('.app > main')).paddingBottom,
                      finalHdrH: Math.round(document.querySelector('.app > header').getBoundingClientRect().height),
                    })"""))

                    log = report["log"]
                    summary = {
                        "case": name,
                        "cls": round(log["cls"], 6),
                        "shifts": log["shifts"],
                        "revealAt": log["revealAt"],
                        "paint": report["paint"],
                        "nav": report["nav"],
                        "snaps": len(log["snaps"]),
                        "bootSeq": log["bootSeq"],
                        "res": report["res"],
                    }
                    print(json.dumps(summary), flush=True)
                    results.append(summary)

                    assert not exceptions, f"{name}: uncaught exceptions: {exceptions}"
                    assert not report["shellExists"], f"{name}: #impBootShell leaked after ready"
                    assert report["fetchRestored"], f"{name}: window.fetch was not restored after ready"
                    assert report["finalWinBar"] and report["finalHdrActs"] and report["finalPanes"] > 0, f"{name}: incomplete final shell: {report}"
                    assert report["finalHdrH"] == exp_hdr, f"{name}: finalHdrH={report['finalHdrH']} != {exp_hdr}"
                    if is_mob:
                        assert report["finalMobOmni"], f"{name}: mobile omnibox missing"
                        assert report["finalMainPb"] == "68px", f"{name}: finalMainPb={report['finalMainPb']} (omniH={report['finalOmniH']})"

                    # Monotonic single loading -> ready transition.
                    seq_vals = [x["b"] for x in log["bootSeq"] if x["b"] is not None]
                    assert seq_vals == ["loading", "ready"], f"{name}: unexpected bootSeq={log['bootSeq']}"

                    if is_500:
                        assert log["revealAt"] is not None and log["revealAt"] < 2200, f"{name}: HTTP-500 fallback was too slow: {log['revealAt']}ms"
                        continue

                    assert log["cls"] < 0.005, f"{name}: CLS={log['cls']} >= 0.005 shifts={log['shifts']}"
                    assert not log["sawNoActiveWin"], f"{name}: saw 'No active window' during boot"

                    if mid_check is not None:
                        assert mid_check["boot"] == "loading" and mid_check["shell"], f"{name}: boot shell vanished early: {mid_check}"
                        assert mid_check["bg"] == exp_bg, f"{name}: mid-load bg mismatch: {mid_check}"
                        assert mid_check["hdrH"] == exp_hdr, f"{name}: mid-load shell hdrH mismatch: {mid_check}"
                        assert mid_check["skelOp"] > 0.3, f"{name}: slow-load skeleton did not fade in: {mid_check}"
                        if is_mob:
                            assert mid_check["omniH"] == 52, f"{name}: mid-load mobile omni shell height != 52: {mid_check}"

                    for s in log["snaps"]:
                        assert s["boot"] in ("loading", "ready"), f"{name}: frame missing data-imp-boot: {s}"
                        assert s["theme"] == theme, f"{name}: theme flash: {s}"
                        assert s["bg"] == exp_bg, f"{name}: background flash (expected {exp_bg}): {s}"
                        assert s["hdrH"] == exp_hdr, f"{name}: header height jump: {s}"
                        assert s["mainPt"] == "0px", f"{name}: main paddingTop bounce: {s}"
                        if is_mob:
                            assert s["mainPb"] == report["finalMainPb"], f"{name}: mobile main paddingBottom jump: {s}"
                        for rk in ("rawBrand", "rawSess", "rawNewSess", "rawNewWin", "rawClone", "rawLayout", "rawCmd", "rawRefresh"):
                            assert not s[rk], f"{name}: raw tmux control {rk} flashed: {s}"
                        assert not s["ftrVis"], f"{name}: footer pill flashed during boot: {s}"
                        assert not s["noActiveWin"], f"{name}: 'No active window' flashed: {s}"
                        assert not s["visUndef"], f"{name}: visible undefined custom elements: {s}"
                        if s["boot"] == "loading":
                            assert s["appHidden"] and s["shellVis"], f"{name}: loading frame leaked .app: {s}"
                            assert s["shellHdrH"] == exp_hdr, f"{name}: shell header height mismatch: {s}"
                            if is_mob:
                                assert s["shellOmniH"] == 52, f"{name}: shell omni height mismatch: {s}"
                        else:
                            assert not s["shellVis"], f"{name}: shell visible after ready: {s}"
                            assert s["winBar"] and s["hdrActs"] and s["panes"] > 0, f"{name}: partial first ready frame: {s}"
                            if is_mob:
                                assert s["mobOmni"], f"{name}: mobile omni missing on ready frame: {s}"

                    # Verify parallel prefetch started before /widgets.js finished and was not duplicated.
                    api_state = [r for r in report["res"] if r["name"] == "/api/state"]
                    tmux_state = [r for r in report["res"] if r["name"] == "/tmux/api/state"]
                    widgets_js = [r for r in report["res"] if r["name"] == "/widgets.js"]
                    assert len(api_state) >= 1 and len(tmux_state) == 1, f"{name}: unexpected state fetches: {report['res']}"
                    if widgets_js:
                        assert api_state[0]["s"] <= widgets_js[0]["e"] + 5, f"{name}: /api/state was not prefetched in parallel with /widgets.js: {report['res']}"
                        assert tmux_state[0]["s"] <= widgets_js[0]["e"] + 5, f"{name}: /tmux/api/state was not prefetched in parallel with /widgets.js: {report['res']}"

                # Verify theme toggle still updates color-scheme & computed background after boot.
                toggled_before = await eval_js("""(() => {
                  const before = {
                    t: document.documentElement.getAttribute('data-theme'),
                    cs: getComputedStyle(document.documentElement).colorScheme,
                    bcs: getComputedStyle(document.body).colorScheme,
                    bg: getComputedStyle(document.body).backgroundColor,
                    hbg: getComputedStyle(document.documentElement).backgroundColor,
                    style: document.documentElement.getAttribute('style'),
                  };
                  const btn = document.getElementById('themeToggleBtn');
                  if (!btn) return { err: 'missing themeToggleBtn' };
                  btn.click();
                  return {
                    before,
                    sync: {
                      t: document.documentElement.getAttribute('data-theme'),
                      cs: getComputedStyle(document.documentElement).colorScheme,
                      bcs: getComputedStyle(document.body).colorScheme,
                      bg: getComputedStyle(document.body).backgroundColor,
                      hbg: getComputedStyle(document.documentElement).backgroundColor,
                      canvas: getComputedStyle(document.documentElement).getPropertyValue('--imp-surface-canvas'),
                      style: document.documentElement.getAttribute('style'),
                    },
                  };
                })()""")
                await asyncio.sleep(0.1)
                toggled_after = await eval_js("""({
                  t: document.documentElement.getAttribute('data-theme'),
                  cs: getComputedStyle(document.documentElement).colorScheme,
                  bg: getComputedStyle(document.body).backgroundColor,
                  hbg: getComputedStyle(document.documentElement).backgroundColor,
                })""")
                toggled = {**toggled_before, "after": toggled_after}
                assert "err" not in toggled and toggled["before"]["t"] != toggled["after"]["t"] and toggled["before"]["bg"] != toggled["after"]["bg"], f"theme toggle broken after boot: {toggled}"

                rtask.cancel()
                print("ALL_BOOT_CASES_OK", flush=True)

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"##;

    let url = format!("http://{}/", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP boot sequence test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    println!("{}", String::from_utf8_lossy(&out.stdout));
    u.end().await;
}
