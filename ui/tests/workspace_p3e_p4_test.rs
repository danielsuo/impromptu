//! P3E + P4 tests for `ui/core/workspace/*` ES2022 migration
//! (`pane_ux` + `pane_drag`), accessible keyboard-resizable splitters,
//! mobile `44px` tap-target floor, `prefers-reduced-motion` parity, and
//! Light/Dark surface contrast.

#[allow(dead_code)]
mod common;

use common::Ui;
use serde_json::json;

#[tokio::test]
async fn workspace_feature_routes_and_purity_contracts() {
    let (u, _db, _store) = Ui::start_seeded("workspace_p3e_routes.db", |_, _| {}, |c| c).await;

    for mod_name in [
        "index.js",
        "types.js",
        "actions.js",
        "styles.js",
        "layout.js",
        "chrome.js",
        "stage.js",
        "navigation.js",
        "drag.js",
        "overlay.js",
    ] {
        let path = format!("/core/workspace/{mod_name}");
        let res = agent_test_common::http::raw_http(u.addr, "GET", &path, &[], None).await;
        assert_eq!(res.status, 200, "GET {path} failed with {}", res.status);
        let body = res.body();
        assert!(
            !body.contains("window.__IMP_"),
            "{path} must not read/write window.__IMP_*"
        );
        assert!(
            !body.contains("window.IMP_"),
            "{path} must not read/write window.IMP_*"
        );
        assert!(
            !body.contains("window.TMUX_"),
            "{path} must not read/write window.TMUX_*"
        );
        assert!(
            !body.contains("!important"),
            "{path} must contain zero !important overrides"
        );
    }

    // Verify @imp/* composition in workspace modules.
    let chrome_js = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/workspace/chrome.js",
        &[],
        None,
    )
    .await;
    assert!(chrome_js.body().contains("@imp/components"));
    assert!(chrome_js.body().contains("@imp/motion"));
    assert!(chrome_js.body().contains("@imp/doors"));

    let drag_js = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/workspace/drag.js",
        &[],
        None,
    )
    .await;
    assert!(drag_js.body().contains("@imp/motion"));
    assert!(drag_js.body().contains("@imp/doors"));

    let overlay_js = agent_test_common::http::raw_http(
        u.addr,
        "GET",
        "/core/workspace/overlay.js",
        &[],
        None,
    )
    .await;
    assert!(overlay_js.body().contains("@imp/components"));
    assert!(overlay_js.body().contains("@imp/doors"));

    // Verify /widgets.js uses thin loader bridge and no longer embeds legacy monolith bodies.
    let wres = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(wres.status, 200);
    let wjs = wres.body();
    assert!(
        wjs.contains("/core/workspace/index.js"),
        "/widgets.js missing /core/workspace/index.js loader bridge"
    );
    for legacy in [
        "COMPANION_PREFS",
        "PANE_TO_PILL_SCALE",
        "is-collapsed-split-h",
    ] {
        assert!(
            !wjs.contains(legacy),
            "/widgets.js still embeds legacy pane_ux/pane_drag marker: {legacy}"
        );
    }

    // Verify /tokens.css P4 tap-target floor + removed L845 !important.
    let tok = agent_test_common::http::raw_http(u.addr, "GET", "/tokens.css", &[], None).await;
    assert_eq!(tok.status, 200);
    let css = tok.body();
    assert!(css.contains(".pane-switcher-more"));
    assert!(css.contains(".imp-tab"));
    assert!(css.contains(".imp-chip"));
    assert!(
        !css.contains(".pane-split-select {\n    display: none !important;"),
        "/tokens.css should drop non-reduced-motion !important on .pane-split-select"
    );

    u.end().await;
}

#[tokio::test]
async fn workspace_p3e_p4_a11y_tap_targets_and_themes_cdp() {
    if !common::require_chrome_or_skip("workspace_p3e_p4_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "workspace_p3e_cdp.db",
        |s, _| {
            common::upsert_agent(s, "worker1", "worker", Some("working"), None, None);
            common::upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:default"}"#),
        200,
    )
    .await;
    let _ = u
        .req(
            "POST",
            "/api/node",
            Some(&json!({"kind":"note","body":{"title":"Workspace P3E test note"}}).to_string()),
            201,
        )
        .await;

    let py = r##"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
tmp_base = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
if tmp_base:
    os.makedirs(tmp_base, exist_ok=True)
profile = tempfile.mkdtemp(prefix="imp_ws_p3e_", dir=tmp_base)

chrome = subprocess.Popen(
    [
        "/usr/bin/google-chrome",
        "--headless=new",
        "--no-sandbox",
        "--disable-gpu",
        "--remote-debugging-port=0",
        f"--user-data-dir={profile}",
        "about:blank",
    ],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
    text=True,
)

def read_ws_url():
    port_file = os.path.join(profile, "DevToolsActivePort")
    for _ in range(100):
        if os.path.exists(port_file):
            with open(port_file) as f:
                lines = [l.strip() for l in f if l.strip()]
            if lines:
                port = int(lines[0])
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as r:
                    tabs = json.loads(r.read().decode())
                for t in tabs:
                    if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                        return t["webSocketDebuggerUrl"]
        time.sleep(0.05)
    raise RuntimeError("Chrome DevToolsActivePort timeout")

async def run():
    ws_url = read_ws_url()
    errors = []
    async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
        mid = 0
        async def call(method, params=None):
            nonlocal mid
            mid += 1
            req_id = mid
            await ws.send(json.dumps({"id": req_id, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("id") == req_id:
                    if "error" in msg:
                        raise RuntimeError(f"CDP {method} error: {msg['error']}")
                    return msg.get("result", {})
                if msg.get("method") == "Runtime.exceptionThrown":
                    errors.append(json.dumps(msg.get("params", {})))

        async def ev(expr):
            res = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
            if res.get("exceptionDetails"):
                raise RuntimeError(f"JS exception: {res['exceptionDetails']}")
            return res.get("result", {}).get("value")

        async def wait_for(expr, timeout=8.0):
            t0 = time.time()
            while time.time() - t0 < timeout:
                val = await ev(expr)
                if val:
                    return val
                await asyncio.sleep(0.08)
            raise RuntimeError(f"Timed out waiting for: {expr}")

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False
        })
        await call("Page.navigate", {"url": url})
        await wait_for("document.querySelectorAll('#stage .pane[data-pane-id]').length >= 2 && document.querySelectorAll('#stage .gutter[role=\"separator\"]').length >= 1")

        # 1. Desktop Light & Dark theme surface contrast + accessible splitter keyboard resize
        themes = {}
        for theme in ("light", "dark"):
            await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
            await asyncio.sleep(0.08)
            snap = await ev("""(() => {
                const bg = getComputedStyle(document.body).backgroundColor;
                const overflow = document.documentElement.scrollWidth - window.innerWidth;
                const g = document.querySelector('#stage .gutter[role="separator"]');
                return {
                    bg,
                    overflow,
                    hasGutter: !!g,
                    tabIndex: g ? g.tabIndex : -1,
                    orientation: g ? g.getAttribute('aria-orientation') : null,
                    valNow: g ? Number(g.getAttribute('aria-valuenow')) : null,
                    label: g ? g.getAttribute('aria-label') : null,
                };
            })()""")
            assert snap["overflow"] <= 1, f"Desktop {theme} overflow: {snap}"
            assert snap["hasGutter"] and snap["tabIndex"] == 0, f"Inaccessible gutter: {snap}"
            assert snap["orientation"] in ("vertical", "horizontal"), f"Missing aria-orientation: {snap}"
            assert snap["label"], f"Missing aria-label: {snap}"
            themes[theme] = snap["bg"]
        assert themes["light"] != themes["dark"], f"Light/Dark surfaces identical: {themes}"

        # Keyboard resize via ArrowRight on focused desktop separator
        before_now = await ev("""(() => {
            const g = document.querySelector('#stage .gutter.horizontal[role="separator"]');
            if (!g) return null;
            g.focus();
            return Number(g.getAttribute('aria-valuenow'));
        })()""")
        assert before_now is not None, "Expected horizontal separator on desktop"
        await ev("""(() => {
            const g = document.querySelector('#stage .gutter.horizontal[role="separator"]');
            g.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
        })()""")
        after_now = await ev("Number(document.querySelector('#stage .gutter.horizontal[role=\"separator\"]')?.getAttribute('aria-valuenow'))")
        assert after_now > before_now, f"Expected ArrowRight to increase aria-valuenow: {before_now} -> {after_now}"

        # Collapse & expand pane without !important
        col_res = await ev("""(() => {
            const btn = document.querySelector('#stage .pane[data-pane-id] [data-action="pane-collapse"]');
            const pane = btn?.closest('.pane');
            if (!btn || !pane) return null;
            const beforeW = pane.getBoundingClientRect().width;
            btn.click();
            const collapsedW = pane.getBoundingClientRect().width;
            const collapsed = pane.classList.contains('is-collapsed');
            btn.click();
            const restoredW = pane.getBoundingClientRect().width;
            return { beforeW, collapsedW, collapsed, restoredW };
        })()""")
        assert col_res and col_res["collapsed"] and col_res["collapsedW"] <= 46, f"Collapse failed: {col_res}"
        assert col_res["restoredW"] > 80, f"Expand failed: {col_res}"

        # 2. Mobile 443x511: switch to Impromptu/Agents multi-pane window and verify >=44px tap targets + 0 overflow
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True
        })
        await ev("window.dispatchEvent(new Event('resize'))")
        await ev("""(async () => {
            const btns = Array.from(document.querySelectorAll('.w-win-tab, [data-win-id]'));
            const target = btns.find(b => /Agents|Impromptu|Models/i.test(b.textContent || ''));
            if (target) target.click();
            else if (window.TMUX_RUN_CMD) await window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'Impromptu' });
        })()""")
        await wait_for("document.body.dataset.viewportMode === 'phone' && document.querySelectorAll('#stage .pane-switcher .pane-pill').length >= 2")
        for theme in ("light", "dark"):
            await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
            await asyncio.sleep(0.06)
            mob = await ev("""(() => {
                const pills = Array.from(document.querySelectorAll('#stage .pane-switcher .pane-pill'));
                const more = document.querySelector('#stage .pane-switcher [data-action="pane-switcher-more"]');
                const tablist = document.querySelector('#stage .pane-switcher-tabs[role="tablist"]');
                return {
                    overflow: document.documentElement.scrollWidth - window.innerWidth,
                    hasTablist: !!tablist,
                    minPillH: Math.min(...pills.map(p => p.getBoundingClientRect().height)),
                    moreW: more ? more.getBoundingClientRect().width : 0,
                    moreH: more ? more.getBoundingClientRect().height : 0,
                };
            })()""")
            assert mob["overflow"] <= 1, f"Mobile {theme} overflow: {mob}"
            assert mob["hasTablist"], f"Mobile {theme} missing tablist: {mob}"
            assert mob["minPillH"] >= 43.5, f"Mobile {theme} pill height < 44px: {mob}"
            assert mob["moreW"] >= 43.5 and mob["moreH"] >= 43.5, f"Mobile {theme} more btn < 44px: {mob}"

        # 3. Reduced-motion parity
        await call("Emulation.setEmulatedMedia", {
            "features": [{"name": "prefers-reduced-motion", "value": "reduce"}]
        })
        rm = await ev("window.matchMedia('(prefers-reduced-motion: reduce)').matches")
        assert rm is True, "prefers-reduced-motion emulation failed"
        await ev("document.querySelectorAll('#stage .pane-switcher .pane-pill')[1]?.click()")
        await asyncio.sleep(0.15)
        assert not errors, f"Console/runtime errors during CDP test: {errors}"

try:
    asyncio.run(run())
finally:
    chrome.terminate()
    try:
        chrome.wait(timeout=3)
    except Exception:
        chrome.kill()
    shutil.rmtree(profile, ignore_errors=True)
"##;

    let url = format!("http://{}/", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "workspace_p3e_p4 CDP failed (exit={:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    u.end().await;
}

#[tokio::test]
async fn declarative_chrome_modes_seamless_tonal_surfaces_and_actions_cdp() {
    if !common::require_chrome_or_skip("workspace_p3e_p4_test") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "workspace_chrome_modes_cdp.db",
        |s, _| {
            common::upsert_agent(s, "lead", "lead", Some("working"), None, None);
            common::upsert_agent(s, "worker1", "worker", Some("working"), None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    // Seed realistic #general + #design posts and a threaded reply via /api/node.
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "post-1",
                "kind": "message",
                "tags": ["general"],
                "body": {
                    "text": "Seamless declarative chrome modes ('pane' | 'window' | 'none') render tonal surfaces (--imp-surface-canvas -> base -> high) with 1px --imp-hairline seams.",
                    "author": "lead",
                }
            })
            .to_string(),
        ),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "post-2",
                "kind": "message",
                "tags": ["general"],
                "body": {
                    "text": "Verified keyboard hotkeys (Ctrl+B z), window-bar menu, and mobile 390x844 light/dark parity.",
                    "author": "worker1",
                    "reply_to": "post-1",
                },
                "edges": ["node:post-1"]
            })
            .to_string(),
        ),
        201,
    )
    .await;
    u.req(
        "POST",
        "/api/node",
        Some(
            &json!({
                "id": "post-3",
                "kind": "message",
                "tags": ["design"],
                "body": {
                    "text": "Inspector windows keep default chrome: 'pane' while unified layouts stay crisp.",
                    "author": "lead",
                }
            })
            .to_string(),
        ),
        201,
    )
    .await;

    // 1. Purity check: zero raw #hex colors and zero !important in workspace & bar styles.
    for path in ["/core/workspace/styles.js", "/widgets/bar/styles.js"] {
        let res = agent_test_common::http::raw_http(u.addr, "GET", path, &[], None).await;
        assert_eq!(res.status, 200, "GET {path} failed");
        let body = res.body();
        assert!(!body.contains("!important"), "{path} must have 0 !important");
        for (idx, ch) in body.char_indices() {
            if ch == '#' {
                let tail: String = body[idx + 1..].chars().take(3).collect();
                let is_hex = tail.len() == 3 && tail.chars().all(|c| c.is_ascii_hexdigit());
                assert!(!is_hex, "{path} must have 0 raw #hex colors (at {idx}: #{tail})");
            }
        }
    }

    // 2. Preset /api/windows metadata exposes declarative chrome modes & rejects invalid values.
    let wbody = u.req("GET", "/api/windows", None, 200).await;
    let windows = wbody["windows"].as_array().expect("windows array");
    let by_id = |id: &str| {
        windows
            .iter()
            .find(|w| w["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("missing preset window {id}"))
    };
    assert_eq!(by_id("preset:channels")["chrome"], "none");
    for id in [
        "preset:agents",
        "preset:models",
        "preset:usage",
        "preset:settings",
        "preset:components",
    ] {
        assert_eq!(by_id(id)["chrome"], "window", "{id} should use window chrome");
    }
    for id in ["preset:default", "preset:impromptu", "preset:project-work"] {
        let expected = if id == "preset:default" { "none" } else { "pane" };
        assert_eq!(by_id(id)["chrome"], expected, "{id} chrome mismatch");
    }

    // Boundary validation: invalid window chrome, pane spec chrome, and pane spec surface -> 400.
    for bad in [
        json!({ "title": "Bad", "chrome": "floating", "panes": [{ "kind": "nodes" }] }),
        json!({ "title": "BadPane", "panes": [{ "kind": "nodes", "spec": { "chrome": "card" } }] }),
        json!({ "title": "BadSurf", "panes": [{ "kind": "nodes", "spec": { "surface": "neon" } }] }),
        json!({
            "title": "BadScript",
            "script": "new-window -n Bad -k nodes -T Nodes -S '{\"chrome\":\"bogus\"}'",
        }),
    ] {
        u.req("POST", "/api/windows", Some(&bad.to_string()), 400).await;
    }

    // Store-backed mixed window: window chrome 'window' inherited by pane[0], overridden to 'pane' on pane[1].
    let mixed_res = u
        .req(
            "POST",
            "/api/windows",
            Some(
                &json!({
                    "id": "win-mixed-chrome",
                    "title": "Mixed Chrome",
                    "chrome": "window",
                    "panes": [
                        { "kind": "nodes", "title": "Seamless List", "surface": "canvas" },
                        { "kind": "node-detail", "title": "Inspector Detail", "chrome": "pane", "surface": "base" }
                    ]
                })
                .to_string(),
            ),
            201,
        )
        .await;
    assert_eq!(mixed_res["window"]["chrome"], "window");

    // Store-backed mixed window WITHOUT window-level chrome: pane[0] explicit 'window', pane[1] defaults to 'pane'.
    u.req(
        "POST",
        "/api/windows",
        Some(
            &json!({
                "id": "win-unpinned-mixed",
                "title": "Unpinned Mixed",
                "panes": [
                    { "kind": "nodes", "title": "Headless List", "chrome": "window", "surface": "canvas" },
                    { "kind": "node-detail", "title": "Headered Detail" }
                ]
            })
            .to_string(),
        ),
        201,
    )
    .await;

    // 3. Live Chrome CDP verification across desktop (1440x900) + mobile (390x844), light + dark.
    let py = r##"
import asyncio, base64, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
shot_dir = os.environ.get("IMP_SHOT_DIR", "")
if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)

chrome_bin = os.environ.get("CHROME_BIN") or shutil.which("google-chrome") or shutil.which("chromium")
assert chrome_bin, "Chrome binary not found"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_base, exist_ok=True)
profile = tempfile.mkdtemp(prefix="imp_chrome_modes_", dir=tmp_base)
chrome = None
ws_url = None

async def run():
    async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
        seq = 0
        errors = []

        async def call(method, params=None):
            nonlocal seq
            seq += 1
            cid = seq
            await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("method") == "Runtime.exceptionThrown":
                    errors.append(msg["params"])
                if msg.get("id") == cid:
                    if "error" in msg:
                        raise RuntimeError(f"{method}: {msg['error']}")
                    return msg.get("result", {})

        async def ev(expr, await_promise=False):
            r = await call("Runtime.evaluate", {
                "expression": expr,
                "returnByValue": True,
                "awaitPromise": await_promise,
            })
            if "exceptionDetails" in r:
                raise RuntimeError(f"eval error: {r['exceptionDetails']}")
            return r.get("result", {}).get("value")

        async def snap(name):
            if not shot_dir:
                return
            s = await call("Page.captureScreenshot", {"format": "png"})
            with open(os.path.join(shot_dir, name), "wb") as f:
                f.write(base64.b64decode(s["data"]))

        async def select_win(label):
            ok = await ev(f"""(() => {{
                const tab = [...document.querySelectorAll('.w-win-tab')].find(b => b.textContent.trim() === {json.dumps(label)});
                if (!tab) return false;
                tab.click();
                return true;
            }})()""")
            assert ok, f"missing window tab {label}"
            for _ in range(40):
                cur = await ev("document.querySelector('.w-win-tab.active')?.textContent?.trim() || ''")
                if cur == label:
                    break
                await asyncio.sleep(0.08)
            await asyncio.sleep(0.2)

        async def set_theme(theme):
            await ev(f"document.documentElement.dataset.theme = '{theme}'; document.documentElement.style.colorScheme = '{theme}';")
            await asyncio.sleep(0.28)

        async def inspect_stage():
            return await ev("""(() => {
                const resolveTokenBg = (varExpr) => {
                    const p = document.createElement('div');
                    p.style.cssText = `position:fixed;left:-9999px;top:0;width:2px;height:2px;background:${varExpr};`;
                    document.body.appendChild(p);
                    const c = getComputedStyle(p).backgroundColor;
                    p.remove();
                    return c;
                };
                const tokens = {
                    canvas: resolveTokenBg('var(--imp-surface-canvas)'),
                    low: resolveTokenBg('var(--imp-surface-low)'),
                    base: resolveTokenBg('var(--imp-surface-base)'),
                    high: resolveTokenBg('var(--imp-surface-high)'),
                    hairline: resolveTokenBg('var(--imp-hairline)'),
                };
                const stage = document.querySelector('#stage');
                const panes = [...document.querySelectorAll('#stage .pane[data-pane-id]')].map(p => {
                    const cs = getComputedStyle(p);
                    const hdr = p.querySelector(':scope > .pane-hdr');
                    const hcs = hdr ? getComputedStyle(hdr) : null;
                    const hr = hdr ? hdr.getBoundingClientRect() : null;
                    const body = p.querySelector(':scope > .pane-body');
                    const pr = p.getBoundingClientRect();
                    const br = body ? body.getBoundingClientRect() : null;
                    return {
                        id: p.dataset.paneId,
                        kind: p.dataset.paneKind,
                        active: p.classList.contains('active'),
                        collapsed: p.classList.contains('is-collapsed'),
                        chrome: p.dataset.chrome,
                        surface: p.dataset.surface || null,
                        bg: cs.backgroundColor,
                        borderW: cs.borderTopWidth,
                        radius: cs.borderTopLeftRadius,
                        shadow: cs.boxShadow,
                        hdrDisplay: hcs ? hcs.display : 'none',
                        hdrH: hr ? Math.round(hr.height) : 0,
                        bodyTopDelta: (pr && br) ? Math.round(br.top - pr.top) : -1,
                        paneW: Math.round(pr.width),
                        ariaLabel: body?.getAttribute('aria-label') || null,
                        ariaLabelledBy: body?.getAttribute('aria-labelledby') || null,
                    };
                });
                const gutters = [...document.querySelectorAll('#stage .gutter')].filter(g => {
                    const r = g.getBoundingClientRect();
                    return r.width > 0 && r.height > 0;
                }).map(g => {
                    const r = g.getBoundingClientRect();
                    const cs = getComputedStyle(g);
                    const afterOp = parseFloat(getComputedStyle(g, '::after').opacity || '1');
                    return {
                        w: Math.round(r.width * 10) / 10,
                        h: Math.round(r.height * 10) / 10,
                        x: r.left + r.width / 2,
                        y: r.top + r.height / 2,
                        bg: cs.backgroundColor,
                        afterOp,
                    };
                });
                const paneBtn = document.querySelector('button[data-action="window-pane-actions"]');
                const layoutsBtn = document.querySelector('button[data-action="layouts-menu"]');
                return {
                    windowChrome: stage?.dataset.windowChrome || null,
                    bodyChrome: document.body.dataset.windowChrome || null,
                    tokens,
                    panes,
                    gutters,
                    paneBtnVisible: Boolean(paneBtn && !paneBtn.hidden && paneBtn.getBoundingClientRect().width > 0),
                    layoutsBtnVisible: Boolean(layoutsBtn && layoutsBtn.getBoundingClientRect().width > 0),
                    overflowX: document.documentElement.scrollWidth - window.innerWidth,
                };
            })()""")

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 1440, "height": 900, "deviceScaleFactor": 2, "mobile": False,
        })

        for _ in range(60):
            if await ev("document.querySelectorAll('#stage .pane[data-pane-kind=\"channel-feed\"] .imp-feed-reply-btn').length >= 1"):
                break
            await asyncio.sleep(0.1)

        # Open thread reply so all 3 panes (channels + channel-feed + thread) are visible side-by-side.
        await ev("document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"] .imp-feed-reply-btn')?.click()")
        await asyncio.sleep(0.3)

        # A. Desktop 1440x900: Channels (chrome='none') in light & dark
        for theme in ("light", "dark"):
            await set_theme(theme)
            st = await inspect_stage()
            assert st["windowChrome"] == "none" and st["bodyChrome"] == "none", (theme, st)
            assert not st["paneBtnVisible"] and st["layoutsBtnVisible"], (theme, st)
            assert st["overflowX"] <= 0, (theme, st)
            by_kind = {p["kind"]: p for p in st["panes"]}
            assert set(by_kind) == {"channels", "channel-feed", "thread"}, (theme, st)
            expected_surface = {
                "channels": ("canvas", st["tokens"]["canvas"]),
                "channel-feed": ("base", st["tokens"]["base"]),
                "thread": ("high", st["tokens"]["high"]),
            }
            for kind, (surf, tok_bg) in expected_surface.items():
                p = by_kind[kind]
                assert p["chrome"] == "none" and p["surface"] == surf, (theme, kind, p)
                assert p["hdrDisplay"] == "none" and p["hdrH"] == 0 and p["bodyTopDelta"] == 0, (theme, kind, p)
                assert p["borderW"] == "0px" and p["radius"] == "0px" and p["shadow"] == "none", (theme, kind, p)
                assert p["bg"] == tok_bg, f"{theme} {kind} bg {p['bg']} != --imp-surface-{surf} {tok_bg}"
                assert p["ariaLabel"] and not p["ariaLabelledBy"], (theme, kind, p)
            assert by_kind["channels"]["bg"] != by_kind["channel-feed"]["bg"], (theme, by_kind)
            assert by_kind["channel-feed"]["bg"] != by_kind["thread"]["bg"], (theme, by_kind)
            assert len(st["gutters"]) == 2, (theme, st["gutters"])
            for g in st["gutters"]:
                assert g["w"] == 1.0 and g["bg"] == st["tokens"]["hairline"] and g["afterOp"] == 0.0, (theme, g, st["tokens"])
            await snap(f"channels_none_desktop_{theme}.png")

        # Verify 1px hairline gutter remains pointer-resizable via invisible hit area.
        st0 = await inspect_stage()
        rail_w0 = next(p["paneW"] for p in st0["panes"] if p["kind"] == "channels")
        gx, gy = st0["gutters"][0]["x"], st0["gutters"][0]["y"]
        await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": gx, "y": gy, "button": "left", "clickCount": 1})
        await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": gx + 48, "y": gy, "button": "left", "buttons": 1})
        await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": gx + 48, "y": gy, "button": "left", "clickCount": 1})
        await asyncio.sleep(0.2)
        st_resized = await inspect_stage()
        rail_w1 = next(p["paneW"] for p in st_resized["panes"] if p["kind"] == "channels")
        assert rail_w1 >= rail_w0 + 25, f"1px hairline gutter did not resize: {rail_w0} -> {rail_w1}"

        # Verify keyboard hotkey (Ctrl+Shift+P Command Palette -> resize-pane -Z) zooms and unzooms in chrome='none',
        # and keyboard ArrowRight on the 1px --imp-hairline splitter gutter resizes cleanly.
        async def run_palette_cmd(query, item_id):
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "P", "code": "KeyP", "modifiers": 10, "windowsVirtualKeyCode": 80})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "P", "code": "KeyP", "modifiers": 10, "windowsVirtualKeyCode": 80})
            inp_sel = '#floatingLayer [data-widget-kind="omni"] imp-composer textarea'
            for _ in range(30):
                if await ev(f"Boolean(document.querySelector({json.dumps(inp_sel)}))"):
                    break
                await asyncio.sleep(0.05)
            await ev(f"""(() => {{
                const ta = document.querySelector({json.dumps(inp_sel)});
                ta.focus();
                ta.value = {json.dumps(query)};
                ta.dispatchEvent(new Event('input', {{ bubbles: true }}));
            }})()""")
            item_sel = f'#floatingLayer [data-widget-kind="omni"] [data-omni-id={json.dumps(item_id)}]'
            for _ in range(30):
                if await ev(f"Boolean(document.querySelector({json.dumps(item_sel)}))"):
                    break
                await asyncio.sleep(0.05)
            assert await ev(f"Boolean(document.querySelector({json.dumps(item_sel)}))"), f"Palette missing {item_id} for {query}"
            await ev(f"""(() => {{
                const ta = document.querySelector({json.dumps(inp_sel)});
                ta.dispatchEvent(new KeyboardEvent('keydown', {{ key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }}));
            }})()""")
            await asyncio.sleep(0.3)

        # Tmux palette commands are gated behind the ':' prefix.
        await run_palette_cmd(":resize-pane -Z", "tmux:toggle-zoom")
        assert len((await inspect_stage())["panes"]) == 1, "Command Palette :resize-pane -Z did not zoom in chrome='none'"
        await run_palette_cmd(":resize-pane -Z", "tmux:toggle-zoom")
        assert len((await inspect_stage())["panes"]) == 3, "Command Palette :resize-pane -Z did not unzoom in chrome='none'"

        kbd_w0 = next(p["paneW"] for p in (await inspect_stage())["panes"] if p["kind"] == "channels")
        await ev("""(() => {
            const g = document.querySelector('#stage .gutter');
            g.focus();
            g.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', code: 'ArrowRight', bubbles: true }));
        })()""")
        await asyncio.sleep(0.22)
        kbd_w1 = next(p["paneW"] for p in (await inspect_stage())["panes"] if p["kind"] == "channels")
        assert kbd_w1 > kbd_w0, f"Keyboard ArrowRight on 1px hairline gutter did not resize: {kbd_w0} -> {kbd_w1}"

        # Verify Layouts menu collapse/expand rail + Close pane + thread reopen preserving chrome='none' & surface='high'.
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        focus_channels = await ev("""(() => {
            const item = [...document.querySelectorAll('.imp-menu-item[data-action="bar-pane-focus"]')]
                .find(b => b.textContent.includes('Channels'));
            if (!item) return false;
            item.click();
            return true;
        })()""")
        assert focus_channels, "Layouts menu missing Focus: Channels"
        await asyncio.sleep(0.2)
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        collapsed_ok = await ev("""(() => {
            const item = document.querySelector('.imp-menu-item[data-action="bar-pane-collapse"]');
            if (!item) return false;
            item.click();
            return true;
        })()""")
        assert collapsed_ok, "Layouts menu missing Collapse pane"
        await asyncio.sleep(0.25)
        rail_col = next(p for p in (await inspect_stage())["panes"] if p["kind"] == "channels")
        assert rail_col["collapsed"] and rail_col["hdrDisplay"] != "none" and rail_col["hdrH"] > 0, rail_col
        await ev("document.querySelector('#stage .pane[data-pane-kind=\"channels\"] [data-action=\"pane-collapse\"]').click()")
        await asyncio.sleep(0.25)
        rail_exp = next(p for p in (await inspect_stage())["panes"] if p["kind"] == "channels")
        assert not rail_exp["collapsed"] and rail_exp["hdrDisplay"] == "none" and rail_exp["hdrH"] == 0, rail_exp
        await run_palette_cmd("collapse pane", "cmd:collapse-pane")
        assert next(p for p in (await inspect_stage())["panes"] if p["kind"] == "channels")["collapsed"]
        await run_palette_cmd("collapse pane", "cmd:collapse-pane")
        assert not next(p for p in (await inspect_stage())["panes"] if p["kind"] == "channels")["collapsed"]

        # Split pane in Channels (chrome='none') via Layouts menu -> inherits chrome='none', keeps 1px seams & menu; then close.
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-split-h\"]').click()")
        await asyncio.sleep(0.25)
        st_ch_sp = await inspect_stage()
        assert len(st_ch_sp["panes"]) == 4 and st_ch_sp["windowChrome"] == "none" and not st_ch_sp["paneBtnVisible"], st_ch_sp
        assert all(p["chrome"] == "none" and p["hdrH"] == 0 for p in st_ch_sp["panes"]), st_ch_sp
        assert all(min(g["w"], g["h"]) == 1.0 for g in st_ch_sp["gutters"]), st_ch_sp
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-close\"]').click()")
        await asyncio.sleep(0.25)
        assert len((await inspect_stage())["panes"]) == 3

        # Close thread pane via Layouts menu and reopen by clicking reply pill -> stays chrome='none', surface='high'.
        await ev("document.querySelector('#stage .pane[data-pane-kind=\"thread\"]').click()")
        await asyncio.sleep(0.2)
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-close\"]').click()")
        for _ in range(30):
            if len((await inspect_stage())["panes"]) == 2:
                break
            await asyncio.sleep(0.08)
        assert len((await inspect_stage())["panes"]) == 2
        await ev("document.querySelector('#stage .pane[data-pane-kind=\"channel-feed\"] .imp-feed-reply-btn').click()")
        for _ in range(30):
            st_re = await inspect_stage()
            if any(p["kind"] == "thread" for p in st_re["panes"]):
                break
            await asyncio.sleep(0.08)
        th_re = next(p for p in st_re["panes"] if p["kind"] == "thread")
        assert st_re["windowChrome"] == "none" and th_re["chrome"] == "none" and th_re["surface"] == "high" and th_re["hdrH"] == 0, st_re

        # B. Desktop 1440x900: Agents & Models (chrome='window') in light & dark + window-bar Pane actions menu.
        await select_win("Agents")
        for theme in ("light", "dark"):
            await set_theme(theme)
            st = await inspect_stage()
            assert st["windowChrome"] == "window" and st["paneBtnVisible"], (theme, st)
            by_kind = {p["kind"]: p for p in st["panes"]}
            assert set(by_kind) == {"agent-manager", "agent-detail"}, (theme, st)
            assert by_kind["agent-manager"]["bg"] == st["tokens"]["canvas"], (theme, by_kind)
            assert by_kind["agent-detail"]["bg"] == st["tokens"]["base"], (theme, by_kind)
            for p in st["panes"]:
                assert p["chrome"] == "window" and p["hdrDisplay"] == "none" and p["hdrH"] == 0 and p["shadow"] == "none", (theme, p)
            assert len(st["gutters"]) == 1 and st["gutters"][0]["w"] == 1.0 and st["gutters"][0]["bg"] == st["tokens"]["hairline"], (theme, st)
        await snap("agents_window_desktop_dark.png")

        await ev("document.querySelector('button[data-action=\"window-pane-actions\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-zoom-toggle\"]').click()")
        await asyncio.sleep(0.22)
        assert len((await inspect_stage())["panes"]) == 1, "window-pane-actions zoom failed"
        await ev("document.querySelector('button[data-action=\"window-pane-actions\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-zoom-toggle\"]').click()")
        await asyncio.sleep(0.22)
        assert len((await inspect_stage())["panes"]) == 2, "window-pane-actions restore failed"

        # Split right in Agents (chrome='window') -> inherits chrome='window', keeps window-pane-actions & 1px seams; then close.
        await ev("document.querySelector('button[data-action=\"window-pane-actions\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-split-h\"]').click()")
        await asyncio.sleep(0.25)
        st_ag_sp = await inspect_stage()
        assert len(st_ag_sp["panes"]) == 3 and st_ag_sp["windowChrome"] == "window" and st_ag_sp["paneBtnVisible"], st_ag_sp
        assert all(p["chrome"] == "window" and p["hdrH"] == 0 for p in st_ag_sp["panes"]), st_ag_sp
        assert all(min(g["w"], g["h"]) == 1.0 for g in st_ag_sp["gutters"]), st_ag_sp
        await ev("document.querySelector('button[data-action=\"window-pane-actions\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('.imp-menu-item[data-action=\"bar-pane-close\"]').click()")
        await asyncio.sleep(0.25)
        assert len((await inspect_stage())["panes"]) == 2

        await select_win("Models")
        st_mod = await inspect_stage()
        assert st_mod["windowChrome"] == "window" and st_mod["paneBtnVisible"], st_mod
        assert len(st_mod["panes"]) == 1 and st_mod["panes"][0]["hdrH"] == 0 and st_mod["panes"][0]["bg"] == st_mod["tokens"]["base"], st_mod

        # C. Desktop 1440x900: Impromptu (default chrome='pane' dev/inspector window) keeps full per-pane headers.
        await set_theme("light")
        await select_win("Impromptu")
        st_dev = await inspect_stage()
        assert st_dev["windowChrome"] == "pane" and not st_dev["paneBtnVisible"], st_dev
        assert len(st_dev["panes"]) >= 3, st_dev
        for p in st_dev["panes"]:
            assert p["chrome"] == "pane" and p["hdrDisplay"] != "none" and p["hdrH"] >= 28 and p["ariaLabelledBy"], p
        assert all(min(g["w"], g["h"]) == 2.0 for g in st_dev["gutters"]), st_dev
        await snap("impromptu_pane_desktop_light.png")

        # D. Store-backed mixed window (win.params.chrome='window' + pane[1] override chrome='pane').
        act = await ev("window.IMP_BAR.activateWindow('win-mixed-chrome')", await_promise=True)
        assert act is True, act
        for _ in range(30):
            st_mix = await inspect_stage()
            if {p["kind"] for p in st_mix["panes"]} == {"nodes", "node-detail"} and len(st_mix["panes"]) == 2:
                break
            await asyncio.sleep(0.08)
        mix_by_kind = {p["kind"]: p for p in st_mix["panes"]}
        assert st_mix["windowChrome"] == "window" and st_mix["paneBtnVisible"], st_mix
        assert mix_by_kind["nodes"]["chrome"] == "window" and mix_by_kind["nodes"]["hdrH"] == 0 and mix_by_kind["nodes"]["bg"] == st_mix["tokens"]["canvas"], mix_by_kind
        assert mix_by_kind["node-detail"]["chrome"] == "pane" and mix_by_kind["node-detail"]["hdrH"] >= 36 and mix_by_kind["node-detail"]["bg"] == st_mix["tokens"]["base"], mix_by_kind
        assert len(st_mix["gutters"]) == 1 and st_mix["gutters"][0]["w"] == 1.0, st_mix

        # D2. Mixed window without win.params.chrome: pane[0] 'window' retains pane menu & Layouts controls; pane[1] stays 'pane'.
        assert await ev("window.IMP_BAR.activateWindow('win-unpinned-mixed')", await_promise=True) is True
        await asyncio.sleep(0.25)
        st_unp = await inspect_stage()
        unp_by_kind = {p["kind"]: p for p in st_unp["panes"]}
        assert st_unp["windowChrome"] == "pane", st_unp
        assert unp_by_kind["nodes"]["chrome"] == "window" and unp_by_kind["nodes"]["hdrH"] == 0, unp_by_kind
        assert unp_by_kind["node-detail"]["chrome"] == "pane" and unp_by_kind["node-detail"]["hdrH"] >= 28, unp_by_kind
        assert not st_unp["paneBtnVisible"], "pane-chrome active pane should not show window-pane-actions"
        await ev("document.querySelector('#stage .pane[data-pane-kind=\"nodes\"]').click()")
        await asyncio.sleep(0.22)
        st_unp_hl = await inspect_stage()
        assert st_unp_hl["paneBtnVisible"], f"headless pane in unpinned mixed window lost window-pane-actions: {st_unp_hl}"
        await ev("document.querySelector('[data-action=\"layouts-menu\"]').click()")
        await asyncio.sleep(0.08)
        has_lay_split = await ev("Boolean(document.querySelector('.imp-menu-item[data-action=\"bar-pane-split-h\"]'))")
        assert has_lay_split, "headless pane in unpinned mixed window lost Layouts pane controls"
        await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
        await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
        await asyncio.sleep(0.08)

        # E. Mobile 390x844 (light & dark): Channels (chrome='none') + Agents (chrome='window' incl. phone stack).
        await select_win("Channels")
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True,
        })
        await asyncio.sleep(0.25)
        for theme in ("light", "dark"):
            await set_theme(theme)
            st_m = await inspect_stage()
            assert st_m["windowChrome"] == "none" and st_m["overflowX"] <= 0, (theme, st_m)
            assert len(st_m["panes"]) == 1 and st_m["panes"][0]["hdrH"] == 0 and st_m["panes"][0]["shadow"] == "none", (theme, st_m)
            await snap(f"channels_none_mobile_{theme}.png")

        assert await ev("window.IMP_BAR.activateWindow('preset:agents')", await_promise=True) is True
        await asyncio.sleep(0.25)
        for theme in ("light", "dark"):
            await set_theme(theme)
            st_ma = await inspect_stage()
            assert st_ma["windowChrome"] == "window" and st_ma["overflowX"] <= 0, (theme, st_ma)
            assert all(p["hdrH"] == 0 and p["chrome"] == "window" for p in st_ma["panes"]), (theme, st_ma)
        await ev("document.querySelector('[data-action=\"pane-switcher-more\"]').click()")
        await asyncio.sleep(0.08)
        await ev("document.querySelector('[data-action=\"phone-stack-toggle\"]').click()")
        await asyncio.sleep(0.25)
        stack_info = await ev("""(() => {
            const g = document.querySelector('#stage .phone-stack-gutter');
            const r = g?.getBoundingClientRect();
            const cs = g ? getComputedStyle(g) : null;
            const p = document.createElement('div');
            p.style.cssText = 'position:fixed;left:-9999px;background:var(--imp-hairline);';
            document.body.appendChild(p);
            const hl = getComputedStyle(p).backgroundColor;
            p.remove();
            const panes = [...document.querySelectorAll('#stage .pane[data-pane-id]')].map(el => ({
                kind: el.dataset.paneKind,
                hdrH: Math.round(el.querySelector(':scope > .pane-hdr')?.getBoundingClientRect().height || 0),
            }));
            return { gh: r ? Math.round(r.height * 10) / 10 : -1, gbg: cs?.backgroundColor || '', hl, panes };
        })()""")
        assert stack_info["gh"] == 1.0 and stack_info["gbg"] == stack_info["hl"], stack_info
        assert len(stack_info["panes"]) == 2 and all(p["hdrH"] == 0 for p in stack_info["panes"]), stack_info

        assert not errors, f"Runtime exceptions during chrome modes CDP: {errors}"

try:
    chrome = subprocess.Popen(
        [
            chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--disable-dev-shm-usage", "--remote-debugging-port=0",
            f"--user-data-dir={profile}", "--window-size=1440,900", url,
        ],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    deadline = time.time() + 15
    while time.time() < deadline:
        line = chrome.stderr.readline()
        if "DevTools listening on " in line:
            base = line.split("DevTools listening on ", 1)[1].strip()
            port = base.split(":")[2].split("/")[0]
            for _ in range(30):
                try:
                    tabs = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2).read())
                    pages = [t for t in tabs if t.get("type") == "page"]
                    if pages:
                        ws_url = pages[0]["webSocketDebuggerUrl"]
                        break
                except Exception:
                    time.sleep(0.1)
            break
    assert ws_url, "Failed to attach CDP"
    asyncio.run(run())
finally:
    if chrome is not None:
        chrome.terminate()
        try:
            chrome.wait(timeout=3)
        except Exception:
            chrome.kill()
    shutil.rmtree(profile, ignore_errors=True)
"##;

    let url = format!("http://{}/", u.addr);
    let Some(out) = common::run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "declarative_chrome_modes CDP failed (exit={:?})\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    u.end().await;
}

#[tokio::test]
async fn local_and_multiwindow_script_chrome_listing_and_activation() {
    let dir = tempfile::tempdir().unwrap();
    let wins_dir = dir.path().join("windows");
    std::fs::create_dir_all(&wins_dir).unwrap();
    std::fs::write(
        wins_dir.join("seamless_tmux.tmux"),
        "new-session -n impromptu\n\
         new-window -n SeamlessTmux -k channels -T Channels -S '{\"chrome\":\"none\",\"surface\":\"canvas\"}'\n\
         kill-window -t w1\n\
         split-window -h -k channel-feed -T Feed -S '{\"chrome\":\"none\",\"surface\":\"base\"}'\n",
    )
    .unwrap();
    std::fs::write(
        wins_dir.join("seamless_json.json"),
        json!({
            "title": "Seamless JSON",
            "chrome": "window",
            "panes": [
                { "kind": "nodes", "title": "List", "surface": "canvas" },
                { "kind": "node-detail", "title": "Detail", "surface": "base" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        wins_dir.join("mixed_unpinned.json"),
        json!({
            "title": "Mixed Unpinned",
            "panes": [
                { "kind": "nodes", "title": "Headless", "chrome": "window" },
                { "kind": "node-detail", "title": "Headered" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        wins_dir.join("multi_script.json"),
        json!({
            "title": "Multi Window App",
            "chrome": "window",
            "script": "new-session -n impromptu\nnew-window -n Alpha -k nodes -T Alpha\nkill-window -t w1\nnew-window -n Beta -k health -T Beta\n"
        })
        .to_string(),
    )
    .unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, format!("[windows]\npaths = [{:?}]\n", wins_dir)).unwrap();
    let (u, _, _) = common::Ui::start_seeded("local_chrome_windows.db", |_, _| {}, move |c| {
        c.with_config_path(&cfg_path)
    })
    .await;

    let listing = u.req("GET", "/api/windows", None, 200).await;
    let rows = listing["windows"].as_array().unwrap();
    let chrome_of = |id: &str| {
        rows.iter()
            .find(|w| w["id"].as_str() == Some(id))
            .unwrap_or_else(|| panic!("missing window {id} in {rows:?}"))["chrome"]
            .as_str()
            .map(str::to_string)
    };
    assert_eq!(chrome_of("local:seamless_tmux").as_deref(), Some("none"));
    assert_eq!(chrome_of("local:seamless_json").as_deref(), Some("window"));
    assert_eq!(chrome_of("local:mixed_unpinned").as_deref(), Some("pane"));
    assert_eq!(chrome_of("local:multi_script").as_deref(), Some("window"));

    // Multi-window JSON + script activation stamps chrome on every window (not only active_window).
    let act_multi = u
        .req(
            "POST",
            "/api/windows/activate",
            Some(&json!({ "id": "local:multi_script" }).to_string()),
            200,
        )
        .await;
    let multi_wins = act_multi["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(multi_wins.len(), 2, "multi_wins={multi_wins:?}");
    for w in multi_wins {
        assert_eq!(w["params"]["chrome"].as_str(), Some("window"), "window missing chrome: {w}");
    }

    // Unpinned mixed JSON window preserves omitted second pane as 'pane' without sibling bleed.
    let act_mix = u
        .req(
            "POST",
            "/api/windows/activate",
            Some(&json!({ "id": "local:mixed_unpinned" }).to_string()),
            200,
        )
        .await;
    let root = &act_mix["state"]["sessions"][0]["windows"][0]["root"];
    assert_eq!(root["a"]["spec"]["chrome"].as_str(), Some("window"), "root={root}");
    assert_eq!(root["b"]["spec"]["chrome"].as_str(), Some("pane"), "root={root}");

    // Multi-window store-backed script window (additive) also stamps chrome on all new windows.
    u.req(
        "POST",
        "/api/windows",
        Some(
            &json!({
                "id": "win-multi-add",
                "title": "Multi Add",
                "chrome": "none",
                "script": "new-window -n Gamma -k nodes -T Gamma\nnew-window -n Delta -k health -T Delta\n"
            })
            .to_string(),
        ),
        201,
    )
    .await;
    let act_add = u
        .req(
            "POST",
            "/api/windows/activate",
            Some(&json!({ "id": "win-multi-add" }).to_string()),
            200,
        )
        .await;
    let add_wins = act_add["state"]["sessions"][0]["windows"].as_array().unwrap();
    for name in ["Gamma", "Delta"] {
        let w = add_wins.iter().find(|w| w["name"].as_str() == Some(name)).unwrap();
        assert_eq!(w["params"]["chrome"].as_str(), Some("none"), "{name} missing chrome: {w}");
    }

    u.end().await;
}

/// Live Chrome CDP test for the unified shell overlay/drawer/pane-popout Z-layer:
/// - All 5 side drawers (`aux`, `inbox`, `onboarding`, `friction`, `branches`) mount as
///   `<imp-popup data-variant="drawer">` atop the single `@imp/components` stack with
///   `@imp/motion` entrance/exit animations and zero bespoke backdrop/Escape forks.
/// - Slide-over detail & thread drawers, live drawer<->popout toggle, and `Open Pane` split dock.
/// - `pane-popout` across both pane-chrome (`[data-action="pane-popout"]`) and window-chrome
///   top-bar (`[data-action="bar-pane-popout"]` / `[data-action="bar-pane-drawer"]`).
/// - Strict 4-deep LIFO Escape + focus-return + Z-layer + `inert` stacking (including top-layer
///   Feedback over 3 stacked drawers/popouts) and `IMP_NAV.back()` pop without trail drift.
/// - Light & Dark theme surface/scrim contrast with zero console/page errors.
#[tokio::test]
async fn shell_overlay_drawer_popout_lifo_escape_focus_and_zlayer_cdp() {
    if !common::require_chrome_or_skip("shell_overlay_desktop_cdp") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "shell_overlay_desktop.db",
        |s, _| {
            common::upsert_agent(s, "lead", "lead", Some("working"), None, None);
            common::upsert_agent(s, "worker1", "worker", Some("idle"), None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    let _ = u
        .req(
            "POST",
            "/api/node",
            Some(
                &json!({
                    "id": "task-overlay-1",
                    "kind": "task",
                    "title": "Unified Overlay Drawer Task",
                    "status": "in_progress",
                    "body": "Verify unified ImpPopup drawer/sheet/popout coordinator.",
                    "tags": ["ui", "overlay"]
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let _ = u
        .req(
            "POST",
            "/api/artifacts",
            Some(
                &json!({
                    "kind": "doc",
                    "title": "Overlay Architecture Note",
                    "summary": "Single ImpPopup + @imp/motion coordinator.",
                    "body": "# Unified Overlay\n\nOne LIFO stack across drawers, sheets, modals, and popouts."
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let _ = u
        .req(
            "POST",
            "/api/node",
            Some(
                &json!({
                    "id": "thread-overlay-root",
                    "tags": ["post"],
                    "body": {
                        "author": "human",
                        "channel": "general",
                        "text": "Root thread post for branch & thread drawer verification"
                    }
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let root_post_id = "thread-overlay-root".to_string();

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request, websockets

base_url = sys.argv[1]
root_post_id = sys.argv[2]
chrome = os.environ.get("CHROME_BIN") or shutil.which("google-chrome") or shutil.which("chromium")
assert chrome, "Chrome binary not found"

tmp_base = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
if tmp_base:
    os.makedirs(tmp_base, exist_ok=True)
profile = tempfile.mkdtemp(prefix="imp-cdp-overlay-desk-", dir=tmp_base)
proc = subprocess.Popen(
    [
        chrome,
        "--headless=new",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--remote-debugging-port=0",
        f"--user-data-dir={profile}",
        "about:blank",
    ],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
    text=True,
)

def read_ws_url():
    port_file = os.path.join(profile, "DevToolsActivePort")
    for _ in range(100):
        if os.path.exists(port_file):
            with open(port_file) as f:
                lines = [l.strip() for l in f if l.strip()]
            if lines:
                port = int(lines[0])
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as r:
                    tabs = json.loads(r.read().decode())
                for t in tabs:
                    if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                        return t["webSocketDebuggerUrl"]
        time.sleep(0.05)
    raise RuntimeError("Chrome DevToolsActivePort timeout")

async def run():
    ws_url = read_ws_url()
    errors = []
    async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
        mid = 0
        async def call(method, params=None):
            nonlocal mid
            mid += 1
            req_id = mid
            await ws.send(json.dumps({"id": req_id, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("id") == req_id:
                    if "error" in msg:
                        raise RuntimeError(f"CDP {method}: {msg['error']}")
                    return msg.get("result", {})
                m = msg.get("method")
                if m == "Runtime.exceptionThrown":
                    errors.append(str(msg.get("params", {})))
                elif m == "Runtime.consoleAPICalled":
                    p = msg.get("params", {})
                    if p.get("type") == "error":
                        errors.append("console.error: " + json.dumps(p.get("args", [])))

        async def ev(expr):
            res = await call("Runtime.evaluate", {
                "expression": expr,
                "awaitPromise": True,
                "returnByValue": True,
            })
            if "exceptionDetails" in res:
                raise RuntimeError(f"JS exception: {res['exceptionDetails']}")
            return res.get("result", {}).get("value")

        async def press_escape():
            await call("Input.dispatchKeyEvent", {
                "type": "rawKeyDown",
                "key": "Escape",
                "code": "Escape",
                "windowsVirtualKeyCode": 27,
                "nativeVirtualKeyCode": 27,
            })
            await call("Input.dispatchKeyEvent", {
                "type": "keyUp",
                "key": "Escape",
                "code": "Escape",
                "windowsVirtualKeyCode": 27,
                "nativeVirtualKeyCode": 27,
            })
            await asyncio.sleep(0.06)

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
        })
        await call("Page.navigate", {"url": base_url + "/"})

        for _ in range(80):
            ready = await ev("""Boolean(
                window.IMP &&
                window.IMP_OVERLAY &&
                window.IMP_COMPONENTS?.getOpenPopupStack &&
                window.IMP_AUX &&
                window.IMP_INBOX &&
                window.IMP_BRANCHES &&
                window.IMP_FEEDBACK &&
                document.querySelector('#stage .pane')
            )""")
            if ready:
                break
            await asyncio.sleep(0.1)
        assert ready, f"workspace overlay shell did not boot; errors={errors}"

        # Close any auto-opened first-run drawer cleanly before assertions.
        await ev("""(() => {
            while (window.IMP_COMPONENTS.dismissTopPopup()) {}
        })()""")
        await asyncio.sleep(0.22)

        # 1. All 5 migrated side drawers share <imp-popup data-variant="drawer"> + @imp/motion + Escape + focus return.
        anchor_setup = await ev("""(() => {
            const btn = Array.from(document.querySelectorAll('header button:not([hidden]):not([disabled])'))
                .find(b => b.getClientRects().length > 0);
            if (!btn) return false;
            btn.dataset.testOverlayAnchor = '1';
            return true;
        })()""")
        assert anchor_setup

        drawer_openers = [
            ("aux", "window.IMP_AUX.open()"),
            ("inbox", "window.IMP_INBOX.open()"),
            ("onboarding", "window.dispatchEvent(new CustomEvent('imp:onboarding-open'))"),
            ("friction", "window.dispatchEvent(new CustomEvent('imp:friction-open'))"),
            ("branches", f"window.IMP_BRANCHES.open({{ threadId: {json.dumps(root_post_id)} }})"),
        ]
        for name, opener in drawer_openers:
            info = await ev(f"""(async () => {{
                const anchor = document.querySelector('[data-test-overlay-anchor="1"]');
                anchor.focus();
                await ({opener});
                await new Promise(r => setTimeout(r, 40));
                const stack = window.IMP_COMPONENTS.getOpenPopupStack();
                const top = stack[stack.length - 1];
                const card = top?.cardEl;
                const animCount = (top?.getAnimations?.().length || 0) + (card?.getAnimations?.().length || 0);
                await new Promise(r => setTimeout(r, 220));
                const rect = card?.getBoundingClientRect();
                const hdr = document.querySelector('.app > header');
                const hdrBottom = hdr ? Math.max(0, Math.ceil(hdr.getBoundingClientRect().bottom)) : 0;
                return {{
                    stackLen: stack.length,
                    tag: top?.tagName,
                    variant: top?.dataset.variant,
                    side: top?.dataset.side,
                    role: top?.getAttribute('role'),
                    ariaModal: top?.getAttribute('aria-modal'),
                    mobileSheet: top?.isSheetPresentation?.() || false,
                    hdrBottom,
                    right: rect ? Math.round(rect.right) : -1,
                    top: rect ? Math.round(rect.top) : -1,
                    height: rect ? Math.round(rect.height) : -1,
                    width: rect ? Math.round(rect.width) : -1,
                    animCount,
                    focusInside: Boolean(top && top.contains(document.activeElement)),
                    stageInert: Boolean(document.getElementById('stage')?.closest('[inert]')),
                }};
            }})()""")
            assert info["stackLen"] == 1, f"{name}: {info}"
            assert info["tag"] == "IMP-POPUP", f"{name}: {info}"
            assert info["variant"] == "drawer" and info["side"] == "right", f"{name}: {info}"
            assert info["role"] == "dialog" and info["ariaModal"] == "true", f"{name}: {info}"
            assert info["mobileSheet"] is False, f"{name}: {info}"
            assert info["hdrBottom"] > 0, f"{name}: {info}"
            assert info["right"] == 1440 and info["top"] == info["hdrBottom"] and info["height"] == 900 - info["hdrBottom"], f"{name}: {info}"
            assert 280 <= info["width"] <= 900, f"{name}: {info}"
            assert info["animCount"] >= 1, f"{name} missing @imp/motion WAAPI entrance: {info}"
            assert info["focusInside"] is True, f"{name} did not focus inside drawer: {info}"
            assert info["stageInert"] is True, f"{name} did not inert #stage: {info}"

            await press_escape()
            after = await ev("""(() => ({
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                focusRestored: document.activeElement?.dataset?.testOverlayAnchor === '1',
                inertLeft: document.querySelectorAll('[inert]').length,
            }))()""")
            assert after["stackLen"] == 0, f"{name} Escape did not close: {after}"
            assert after["focusRestored"] is True, f"{name} Escape did not restore focus: {after}"
            assert after["inertLeft"] == 0, f"{name} leaked inert nodes: {after}"
            await asyncio.sleep(0.18)

        # 2. Window-chrome: top-bar pane actions support both "Open pane in drawer" & "Pop out pane",
        #    and slide-over thread/detail drawers support drawer<->popout toggle + IMP_NAV.back() dismissal.
        bar_popout = await ev("""(async () => {
            await window.TMUX_RUN_CMD({
                cmd: 'new-window',
                name: 'OverlayWinChrome',
                pane_kind: 'nodes',
                pane_title: 'Tasks',
                pane_spec: { scope: 'work', chrome: 'window' },
            });
            for (let i = 0; i < 40; i++) {
                if (document.querySelector('header [data-action="window-pane-actions"]:not([hidden])')) break;
                await new Promise(r => setTimeout(r, 50));
            }
            const actBtn = document.querySelector('header [data-action="window-pane-actions"]:not([hidden])');
            if (!actBtn) return { missing: true };
            actBtn.focus();
            actBtn.click();
            await new Promise(r => setTimeout(r, 50));
            const popItem = document.querySelector('[data-action="bar-pane-popout"]');
            if (!popItem) return { missingItem: true };
            popItem.click();
            await new Promise(r => setTimeout(r, 60));
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const r = top?.cardEl?.getBoundingClientRect();
            return {
                mode: top?.dataset.overlayMode,
                variant: top?.dataset.variant,
                kind: top?.dataset.popupKind,
                sourcePaneId: top?.dataset.sourcePaneId || '',
                centered: Boolean(r && r.left > 80 && r.right < 1360 && r.top > 20 && r.bottom < 880),
                hasToggle: Boolean(top?.querySelector('[data-action="overlay-toggle-mode"]')),
                hasSplit: Boolean(top?.querySelector('[data-action="popup-split-pane"]')),
            };
        })()""")
        assert bar_popout.get("mode") == "popout" and bar_popout.get("variant") == "modal", bar_popout
        assert bar_popout.get("sourcePaneId") and bar_popout.get("centered"), bar_popout
        assert bar_popout.get("hasToggle") and bar_popout.get("hasSplit"), bar_popout

        # Toggle popout -> slide-over drawer in place, verify right-edge drawer geometry, then pop via IMP_NAV.back().
        toggled = await ev("""(async () => {
            const trailBefore = window.IMP_NAV.trail().length;
            document.querySelector('imp-popup.is-open [data-action="overlay-toggle-mode"]').click();
            await new Promise(r => setTimeout(r, 240));
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const r = top?.cardEl?.getBoundingClientRect();
            const hdr = document.querySelector('.app > header');
            const hdrBottom = hdr ? Math.max(0, Math.ceil(hdr.getBoundingClientRect().bottom)) : 0;
            const asDrawer = {
                mode: top?.dataset.overlayMode,
                variant: top?.dataset.variant,
                hdrBottom,
                right: r ? Math.round(r.right) : -1,
                top: r ? Math.round(r.top) : -1,
                height: r ? Math.round(r.height) : -1,
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
            };
            await window.IMP_NAV.back();
            await new Promise(r => setTimeout(r, 60));
            return {
                asDrawer,
                stackAfterBack: window.IMP_COMPONENTS.getOpenPopupStack().length,
                trailBefore,
                trailAfter: window.IMP_NAV.trail().length,
            };
        })()""")
        d = toggled["asDrawer"]
        assert d["mode"] == "drawer" and d["variant"] == "drawer", toggled
        assert d["hdrBottom"] > 0 and d["right"] == 1440, toggled
        assert d["top"] == d["hdrBottom"] and d["height"] == 900 - d["hdrBottom"], toggled
        assert d["stackLen"] == 1, toggled
        assert toggled["stackAfterBack"] == 0, toggled
        assert toggled["trailAfter"] == toggled["trailBefore"], toggled

        # 3. Pane-chrome window (Inspector): test pane-header [data-action="pane-popout"] + focus return,
        #    and slide-over detail drawer -> "Open Pane" split promotion.
        popout_res = await ev("""(async () => {
            await window.TMUX_RUN_CMD({
                cmd: 'new-window',
                name: 'OverlayPaneChrome',
                pane_kind: 'nodes',
                pane_title: 'Tasks',
                pane_spec: { scope: 'work', chrome: 'pane' },
            });
            await window.TMUX_RUN_CMD({
                cmd: 'split-window',
                dir: 'horizontal',
                ratio: 0.5,
                pane_kind: 'node-detail',
                pane_title: 'Detail',
                pane_spec: { node_id: 'task-overlay-1', chrome: 'pane' },
            });
            for (let i = 0; i < 40; i++) {
                const candidate = document.querySelector('#stage .pane [data-action="pane-popout"]');
                if (candidate && candidate.getBoundingClientRect().width > 0) break;
                await new Promise(r => setTimeout(r, 50));
            }
            const btn = document.querySelector('#stage .pane [data-action="pane-popout"]');
            if (!btn) return { noBtn: true };
            const paneId = btn.closest('.pane')?.dataset.paneId || '';
            btn.focus();
            btn.click();
            await new Promise(r => setTimeout(r, 60));
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            return {
                paneId,
                mode: top?.dataset.overlayMode,
                sourcePaneId: top?.dataset.sourcePaneId,
                bodyHasContent: (top?.bodyEl?.childElementCount || 0) > 0,
            };
        })()""")
        assert popout_res.get("mode") == "popout", popout_res
        assert popout_res.get("sourcePaneId") == popout_res.get("paneId") and popout_res.get("paneId"), popout_res
        assert popout_res.get("bodyHasContent") is True, popout_res

        await press_escape()
        focus_back = await ev("""(() => {
            const ae = document.activeElement;
            const b = document.querySelector('#stage .pane [data-action="pane-popout"]');
            return {
                action: ae?.dataset?.action || ae?.closest?.('[data-action]')?.dataset?.action || '',
                paneId: ae?.closest?.('.pane')?.dataset?.paneId || '',
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                btnRect: b ? b.getBoundingClientRect().toJSON() : null,
                btnInert: Boolean(b?.closest('[inert]')),
                btnVis: b ? getComputedStyle(b).visibility : '',
            };
        })()""")
        assert focus_back["action"] == "pane-popout" and focus_back["paneId"] == popout_res["paneId"], focus_back
        assert focus_back["stackLen"] == 0, focus_back

        # Open slide-over detail drawer for task-overlay-1 + promote to split pane via Open Pane.
        split_res = await ev("""(async () => {
            const panesBefore = document.querySelectorAll('#stage .pane').length;
            const id = window.IMP.drawer(
                'node-detail',
                'Unified Overlay Drawer Task',
                { node_id: 'task-overlay-1' },
                { allowSplit: true }
            );
            await new Promise(r => setTimeout(r, 80));
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const text = top?.textContent || '';
            const hasTask = text.includes('Unified Overlay Drawer Task');
            const isDrawer = top?.dataset.variant === 'drawer' && top?.dataset.overlayMode === 'drawer';
            const noNestedDecorator = !top?.querySelector('[data-action="inspect-popup"]');
            top.querySelector('[data-action="popup-split-pane"]').click();
            for (let i = 0; i < 40; i++) {
                if (
                    document.querySelectorAll('#stage .pane').length > panesBefore &&
                    window.IMP_COMPONENTS.getOpenPopupStack().length === 0
                ) {
                    break;
                }
                await new Promise(r => setTimeout(r, 50));
            }
            return {
                id,
                hasTask,
                isDrawer,
                noNestedDecorator,
                panesBefore,
                panesAfter: document.querySelectorAll('#stage .pane').length,
                stackAfter: window.IMP_COMPONENTS.getOpenPopupStack().length,
            };
        })()""")
        assert split_res["hasTask"] and split_res["isDrawer"] and split_res["noNestedDecorator"], split_res
        assert split_res["panesAfter"] == split_res["panesBefore"] + 1, split_res
        assert split_res["stackAfter"] == 0, split_res

        # 4. 4-deep LIFO Escape + focus-return + Z-layer + inert stack:
        #    trigger0 -> Aux drawer (L1) -> Detail drawer (L2) -> Thread popout (L3) -> Top-layer Feedback (L4).
        deep = await ev(f"""(async () => {{
            const t0 = document.querySelector('[data-test-overlay-anchor="1"]');
            t0.focus();
            await window.IMP_AUX.open();
            await new Promise(r => setTimeout(r, 50));
            const l1 = window.IMP_COMPONENTS.getOpenPopupStack()[0];
            const t1 = l1.querySelector('button:not([disabled])');
            t1.dataset.testStackTrigger = 'L1';
            t1.focus();

            window.IMP.drawer('node-detail', 'Detail L2', {{ node_id: 'task-overlay-1' }}, {{ focusTrigger: t1 }});
            await new Promise(r => setTimeout(r, 50));
            const l2 = window.IMP_COMPONENTS.getOpenPopupStack()[1];
            const t2 = l2.querySelector('button:not([disabled])');
            t2.dataset.testStackTrigger = 'L2';
            t2.focus();

            window.IMP_OVERLAY.open({{
                kind: 'thread',
                title: 'Thread L3',
                spec: {{ channel_tag: 'general', thread_root_id: {json.dumps(root_post_id)} }},
                mode: 'popout',
                focusTrigger: t2,
            }});
            await new Promise(r => setTimeout(r, 50));
            const l3 = window.IMP_COMPONENTS.getOpenPopupStack()[2];
            const t3 = l3.querySelector('button:not([disabled])');
            t3.dataset.testStackTrigger = 'L3';
            t3.focus();

            window.IMP_FEEDBACK.open();
            await new Promise(r => setTimeout(r, 60));
            const stack = window.IMP_COMPONENTS.getOpenPopupStack();
            const zs = stack.map(p => Number(getComputedStyle(p).zIndex || 0));
            const inerts = stack.map(p => Boolean(p.closest('[inert]')));
            return {{ len: stack.length, zs, inerts }};
        }})()""")
        assert deep["len"] == 4, deep
        assert deep["zs"][0] < deep["zs"][1] < deep["zs"][2] < deep["zs"][3], deep
        assert deep["zs"][3] >= 300, deep
        assert deep["inerts"] == [True, True, True, False], deep

        # Unwind all 4 layers one Escape at a time and verify exact LIFO focus + inert recovery.
        for expected_len, expected_trigger in [(3, "L3"), (2, "L2"), (1, "L1"), (0, "ROOT")]:
            await press_escape()
            step = await ev("""(() => {
                const stack = window.IMP_COMPONENTS.getOpenPopupStack();
                const ae = document.activeElement;
                const trig = ae?.dataset?.testStackTrigger
                    || (ae?.dataset?.testOverlayAnchor === '1' ? 'ROOT' : ae?.tagName || 'NONE');
                return {
                    len: stack.length,
                    trig,
                    inerts: stack.map(p => Boolean(p.closest('[inert]'))),
                    totalInert: document.querySelectorAll('[inert]').length,
                };
            })()""")
            assert step["len"] == expected_len, f"expected stack={expected_len}, got {step}"
            assert step["trig"] == expected_trigger, f"expected focus={expected_trigger}, got {step}"
            if expected_len > 0:
                assert step["inerts"] == [True] * (expected_len - 1) + [False], step
            else:
                assert step["totalInert"] == 0, step

        # 5. Light & Dark theme surface/scrim contrast check on drawer + popout.
        themes = await ev("""(async () => {
            const out = {};
            for (const theme of ['light', 'dark']) {
                document.documentElement.dataset.theme = theme;
                window.IMP.drawer('node-detail', 'Theme Check', { node_id: 'task-overlay-1' });
                await new Promise(r => setTimeout(r, 40));
                const top = window.IMP_COMPONENTS.getTopOpenPopup();
                const scrimCs = getComputedStyle(top);
                const cardCs = getComputedStyle(top.cardEl);
                out[theme] = {
                    scrimBg: scrimCs.backgroundColor,
                    cardBg: cardCs.backgroundColor,
                    cardFg: cardCs.color,
                };
                window.IMP_COMPONENTS.dismissTopPopup();
                await new Promise(r => setTimeout(r, 40));
            }
            return out;
        })()""")
        for mode in ("light", "dark"):
            t = themes[mode]
            assert t["cardBg"] not in ("rgba(0, 0, 0, 0)", "transparent", ""), (mode, t)
            assert t["scrimBg"] not in ("rgba(0, 0, 0, 0)", "transparent", ""), (mode, t)
            assert t["cardBg"] != t["cardFg"], (mode, t)
        assert themes["light"]["cardBg"] != themes["dark"]["cardBg"], themes

        # 8. Interleaved #floatingLayer <-> document.body Z-order, sibling floating
        #    overlays (including dock="drawer"), single-modal window-bar inert,
        #    long-title single-line header <imp-button> actions, and body-portaled
        #    .imp-menu single-Escape yield.
        await ev("""(async () => {
            while (window.IMP_COMPONENTS.dismissTopPopup()) {}
            await new Promise(r => setTimeout(r, 120));
            await window.IMP.popup('node-detail', 'Floating L1 Modal', { node_id: 'task-overlay-1' }, { id: 'pop-l1' });
        })()""")
        for _ in range(40):
            if await ev("Boolean(document.querySelector('#floatingLayer [data-floating-id=\"pop-l1\"] imp-popup.is-open'))"):
                break
            await asyncio.sleep(0.05)

        single_float = await ev("""(() => {
            const layer = document.getElementById('floatingLayer');
            const p1 = document.querySelector('#floatingLayer [data-floating-id="pop-l1"] imp-popup.is-open');
            const p1Host = p1?.closest('.tmux-floating-widget');
            const winBar = layer?.querySelector('[data-widget-kind="window-bar"]');
            const main = document.querySelector('.app > main');
            const header = document.querySelector('.app > header');
            const footer = document.querySelector('.app > footer');
            return {
                layerPos: layer ? getComputedStyle(layer).position : '',
                layerZ: layer ? getComputedStyle(layer).zIndex : '',
                p1HostZ: p1Host ? Number(getComputedStyle(p1Host).zIndex || 0) : 0,
                hasWinBar: Boolean(winBar),
                winBarInert: !winBar || Boolean(winBar.inert || winBar.closest('[inert]')),
                winBarZ: winBar ? Number(getComputedStyle(winBar).zIndex || 0) : 45,
                shellInert: Boolean(main?.inert && header?.inert && footer?.inert),
                p1Inert: Boolean(p1?.inert || p1?.closest('[inert]')),
            };
        })()""")
        assert single_float["layerPos"] == "static" and single_float["layerZ"] == "auto", single_float
        assert single_float["p1HostZ"] == 60 and single_float["winBarZ"] < single_float["p1HostZ"], single_float
        assert single_float["winBarInert"] and single_float["shellInert"] and not single_float["p1Inert"], single_float

        # Stack L2 (body drawer with very long title) + L3 (#floatingLayer omni palette)
        interleaved = await ev("""(async () => {
            window.IMP.drawer(
                'node-detail',
                'Unify shell overlay, drawer, bottom sheet & pane-popout Z-layer across every workspace surface',
                { node_id: 'task-overlay-1' },
            );
            await new Promise(r => setTimeout(r, 260));
            const p1 = document.querySelector('#floatingLayer [data-floating-id="pop-l1"] imp-popup.is-open');
            const p1Host = p1.closest('.tmux-floating-widget');
            const p2 = window.IMP_COMPONENTS.getTopOpenPopup();
            // Verify single-line non-shrinking <imp-button> header actions on L2
            const hdrHosts = Array.from(p2.cardEl.querySelectorAll('.imp-popup-hdr imp-button'));
            const hdrMetrics = hdrHosts.map(h => {
                const b = h.querySelector('button') || h;
                const hr = h.getBoundingClientRect();
                const br = b.getBoundingClientRect();
                return {
                    text: (b.textContent || '').trim(),
                    hostW: Math.round(hr.width * 10) / 10,
                    btnW: Math.round(br.width * 10) / 10,
                    btnH: Math.round(br.height * 10) / 10,
                    left: Math.round(br.left * 10) / 10,
                    right: Math.round(br.right * 10) / 10,
                    whiteSpace: getComputedStyle(b).whiteSpace,
                };
            });
            // Now open L3: #floatingLayer omni Command Palette
            window.IMP_SHORTCUTS.toggleOmni();
            const p3 = window.IMP_COMPONENTS.getTopOpenPopup();
            const p3Host = p3.closest('.tmux-floating-widget');
            const layer = document.getElementById('floatingLayer');
            // Hit-test where L2 drawer sits: L3 backdrop covers viewport at z=64
            const r2 = p2.cardEl.getBoundingClientRect();
            const probeX = Math.round(r2.left + r2.width * 0.5);
            const probeY = Math.round(r2.top + r2.height * 0.5);
            const hitWithL3 = document.elementFromPoint(probeX, probeY);
            // Also verify sibling #floatingLayer ordering when adding L2' vs L1:
            return {
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                p3InFloating: Boolean(layer && layer.contains(p3)),
                p2OnBody: p2.parentElement === document.body || p2.parentElement?.parentElement === document.body,
                layerPos: getComputedStyle(layer).position,
                layerZ: getComputedStyle(layer).zIndex,
                z1: Number(getComputedStyle(p1Host).zIndex || 0),
                z2: Number(getComputedStyle(p2).zIndex || 0),
                z3: Number(getComputedStyle(p3Host).zIndex || 0),
                p1Inert: Boolean(p1Host.inert),
                p2Inert: Boolean(p2.inert || p2.closest('[inert]')),
                p3Inert: Boolean(p3.inert || p3.closest('[inert]')),
                hitL3: Boolean(hitWithL3 && p3.contains(hitWithL3)),
                probeX,
                probeY,
                hdrMetrics,
            };
        })()""")
        assert interleaved["stackLen"] == 3 and interleaved["p3InFloating"] and interleaved["p2OnBody"], interleaved
        assert interleaved["layerPos"] == "static" and interleaved["layerZ"] == "auto", interleaved
        assert interleaved["z1"] < interleaved["z2"] < interleaved["z3"], interleaved
        assert interleaved["p1Inert"] and interleaved["p2Inert"] and not interleaved["p3Inert"], interleaved
        assert interleaved["hitL3"], interleaved
        assert len(interleaved["hdrMetrics"]) == 2, interleaved["hdrMetrics"]
        for m in interleaved["hdrMetrics"]:
            assert m["whiteSpace"] == "nowrap" and m["hostW"] >= m["btnW"] - 0.5 and m["btnH"] <= 36, interleaved["hdrMetrics"]
        assert interleaved["hdrMetrics"][0]["right"] <= interleaved["hdrMetrics"][1]["left"] + 0.5, interleaved["hdrMetrics"]

        # Verify at L2 (with L3 closed via Escape): hit-test on overlapping point hits L2 (never L1!)
        await press_escape()
        after_l3 = await ev(f"""(() => {{
            const p1 = document.querySelector('#floatingLayer [data-floating-id="pop-l1"] imp-popup.is-open');
            const p1Host = p1?.closest('.tmux-floating-widget');
            const p2 = window.IMP_COMPONENTS.getTopOpenPopup();
            const hit = document.elementFromPoint({interleaved["probeX"]}, {interleaved["probeY"]});
            return {{
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                hitL2: Boolean(hit && p2 && p2.contains(hit)),
                p1Inert: Boolean(p1Host?.inert || p1Host?.closest('[inert]')),
                p2Inert: Boolean(p2?.inert || p2?.closest('[inert]')),
            }};
        }})()""")
        assert after_l3 == {"stackLen": 2, "hitL2": True, "p1Inert": True, "p2Inert": False}, after_l3

        # Body-portaled <imp-menu> open over L2: single Escape closes ONLY menu, preserving L2 + L1!
        await ev("""(() => {
            const p2 = window.IMP_COMPONENTS.getTopOpenPopup();
            const anchor = p2.cardEl.querySelector('.imp-popup-close');
            const menu = window.IMP_COMPONENTS.createMenu({
                items: [{ id: 'act', label: 'Portaled action' }],
            });
            menu.id = 'test-portaled-imp-menu';
            document.body.appendChild(menu);
            menu.open(anchor);
        })()""")
        assert await ev("Boolean(document.getElementById('test-portaled-imp-menu')?.classList.contains('is-open'))")
        await press_escape()
        after_menu_esc = await ev("""(() => {
            const m = document.getElementById('test-portaled-imp-menu');
            const closed = !m || !m.classList.contains('is-open');
            m?.remove();
            return {
                menuClosed: closed,
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                kinds: window.IMP_COMPONENTS.getOpenPopupStack().map(p => p.dataset.overlayId || p.dataset.popupKind || ''),
            };
        })()""")
        assert after_menu_esc["menuClosed"] is True and after_menu_esc["stackLen"] == 2, after_menu_esc

        # Sibling #floatingLayer overlay with mode='drawer' (data-dock='drawer') stacks strictly above L1 & L2!
        await ev("""window.IMP.popup('node-detail', 'Floating Sibling Drawer', { node_id: 'task-overlay-1' }, { id: 'pop-sib-drawer', mode: 'drawer' })""")
        for _ in range(40):
            if await ev("Boolean(document.querySelector('#floatingLayer [data-floating-id=\"pop-sib-drawer\"] imp-popup.is-open'))"):
                break
            await asyncio.sleep(0.05)
        sib = await ev("""(() => {
            const h1 = document.querySelector('#floatingLayer [data-floating-id="pop-l1"]');
            const h3 = document.querySelector('#floatingLayer [data-floating-id="pop-sib-drawer"]');
            const p2 = window.IMP_COMPONENTS.getOpenPopupStack()[1];
            return {
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                dock3: h3?.dataset.dock || '',
                pos3: h3 ? getComputedStyle(h3).position : '',
                z1: h1 ? Number(getComputedStyle(h1).zIndex || 0) : 0,
                z2: p2 ? Number(getComputedStyle(p2).zIndex || 0) : 0,
                z3: h3 ? Number(getComputedStyle(h3).zIndex || 0) : 0,
                h1Inert: Boolean(h1?.inert),
                h3Inert: Boolean(h3?.inert),
            };
        })()""")
        assert sib["stackLen"] == 3 and sib["dock3"] == "drawer" and sib["pos3"] == "fixed", sib
        assert sib["z1"] < sib["z2"] < sib["z3"] and sib["h1Inert"] and not sib["h3Inert"], sib

        # Unwind all 3 via LIFO Escape -> stack 0, window-bar non-inert!
        await press_escape()
        assert await ev("window.IMP_COMPONENTS.getOpenPopupStack().length") == 2
        await press_escape()
        assert await ev("window.IMP_COMPONENTS.getOpenPopupStack().length") == 1
        await press_escape()
        unwound = await ev("""(() => {
            const wb = document.querySelector('#floatingLayer [data-widget-kind="window-bar"]');
            return {
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                wbInert: Boolean(wb && (wb.inert || wb.closest('[inert]'))),
            };
        })()""")
        assert unwound == {"stackLen": 0, "wbInert": False}, unwound

        assert not errors, f"Console/runtime errors: {errors}"

try:
    asyncio.run(asyncio.wait_for(run(), timeout=25))
finally:
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
    shutil.rmtree(profile, ignore_errors=True)
"#;

    let out = tokio::process::Command::new("python3")
        .args(["-c", script, &base_url, &root_post_id])
        .output()
        .await
        .expect("spawn python3 shell_overlay_desktop_cdp");
    assert!(
        out.status.success(),
        "shell_overlay_desktop_cdp failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    u.end().await;
}

/// Live Chrome CDP mobile (`390x844`) touch test verifying:
/// - Existing mobile panes-to-tabs break stays intact with zero horizontal overflow.
/// - Slide-over drawers (shell overlay, Aux, Branch) adapt to rounded bottom sheets with a drag handle,
///   alongside explicit `IMP.sheet(...)` bottom sheets.
/// - `attachSheetDrag` physics: short pull snaps back without dismissing; scrolled inner container yields
///   to native scroll; downward drag past threshold commits dismissal, removes `inert`, and restores focus.
/// - `env(safe-area-inset-bottom)` / `--imp-bottom-chrome-h` defaults to `0px` and adds full `34px` bottom
///   clearance to bottom sheets, channel composers, and mobile pane tab bars on notched viewports.
/// - `prefers-reduced-motion: reduce` settles immediately while preserving drag commit & LIFO Escape.
#[tokio::test]
async fn mobile_bottom_sheet_drag_safe_area_and_reduced_motion_cdp() {
    if !common::require_chrome_or_skip("shell_overlay_mobile_cdp") {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "shell_overlay_mobile.db",
        |s, _| {
            common::upsert_agent(s, "lead", "lead", Some("working"), None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    let _ = u
        .req(
            "POST",
            "/api/node",
            Some(
                &json!({
                    "id": "task-mobile-sheet",
                    "kind": "task",
                    "title": "Mobile Bottom Sheet Task",
                    "status": "in_progress",
                    "body": "Line\n".repeat(48),
                    "tags": ["mobile", "sheet"]
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let _ = u
        .req(
            "POST",
            "/api/node",
            Some(
                &json!({
                    "id": "thread-mobile-root",
                    "tags": ["post"],
                    "body": {
                        "author": "human",
                        "channel": "general",
                        "text": "Mobile sheet root thread"
                    }
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let root_post_id = "thread-mobile-root".to_string();

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request, websockets

base_url = sys.argv[1]
root_post_id = sys.argv[2]
chrome = os.environ.get("CHROME_BIN") or shutil.which("google-chrome") or shutil.which("chromium")
assert chrome, "Chrome binary not found"

tmp_base = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
if tmp_base:
    os.makedirs(tmp_base, exist_ok=True)
profile = tempfile.mkdtemp(prefix="imp-cdp-overlay-mob-", dir=tmp_base)
proc = subprocess.Popen(
    [
        chrome,
        "--headless=new",
        "--no-sandbox",
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--remote-debugging-port=0",
        f"--user-data-dir={profile}",
        "about:blank",
    ],
    stdout=subprocess.DEVNULL,
    stderr=subprocess.PIPE,
    text=True,
)

def read_ws_url():
    port_file = os.path.join(profile, "DevToolsActivePort")
    for _ in range(100):
        if os.path.exists(port_file):
            with open(port_file) as f:
                lines = [l.strip() for l in f if l.strip()]
            if lines:
                port = int(lines[0])
                with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2) as r:
                    tabs = json.loads(r.read().decode())
                for t in tabs:
                    if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                        return t["webSocketDebuggerUrl"]
        time.sleep(0.05)
    raise RuntimeError("Chrome DevToolsActivePort timeout")

async def run():
    ws_url = read_ws_url()
    errors = []
    async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
        mid = 0
        async def call(method, params=None):
            nonlocal mid
            mid += 1
            req_id = mid
            await ws.send(json.dumps({"id": req_id, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                if msg.get("id") == req_id:
                    if "error" in msg:
                        raise RuntimeError(f"CDP {method}: {msg['error']}")
                    return msg.get("result", {})
                m = msg.get("method")
                if m == "Runtime.exceptionThrown":
                    errors.append(str(msg.get("params", {})))
                elif m == "Runtime.consoleAPICalled":
                    p = msg.get("params", {})
                    if p.get("type") == "error":
                        errors.append("console.error: " + json.dumps(p.get("args", [])))

        async def ev(expr):
            res = await call("Runtime.evaluate", {
                "expression": expr,
                "awaitPromise": True,
                "returnByValue": True,
            })
            if "exceptionDetails" in res:
                raise RuntimeError(f"JS exception: {res['exceptionDetails']}")
            return res.get("result", {}).get("value")

        await call("Page.enable")
        await call("Runtime.enable")
        await call("Emulation.setDeviceMetricsOverride", {
            "width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True,
        })
        await call("Emulation.setTouchEmulationEnabled", {"enabled": True})
        await call("Page.navigate", {"url": base_url + "/"})

        for _ in range(80):
            ready = await ev("""Boolean(
                window.IMP &&
                window.IMP_OVERLAY &&
                window.IMP_COMPONENTS?.getOpenPopupStack &&
                window.IMP_BRANCHES &&
                document.querySelector('#stage .pane')
            )""")
            if ready:
                break
            await asyncio.sleep(0.1)
        assert ready, f"mobile shell did not boot; errors={errors}"

        await ev("while (window.IMP_COMPONENTS.dismissTopPopup()) {}")
        await asyncio.sleep(0.2)

        # 1. Verify env(safe-area-inset-bottom) clearance on channel composer + zero horizontal overflow.
        composer_safe = await ev("""(async () => {
            // Open #general feed on mobile Channels window so feed composer is visible.
            const chRow = document.querySelector('#stage [data-channel-tag="general"], #stage .w-ch-row');
            if (chRow) {
                chRow.click();
                await new Promise(r => setTimeout(r, 120));
            }
            const defaultSafe = getComputedStyle(document.documentElement)
                .getPropertyValue('--imp-bottom-chrome-h').trim();
            const wrap = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer') || document.querySelector('#stage .imp-mf-composer-wrap, #stage .w-ch-composer-wrap, #stage imp-composer');
            const rect0 = wrap ? wrap.getBoundingClientRect() : null;
            document.documentElement.style.setProperty('--imp-bottom-chrome-h', '34px');
            await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
            const inputEl = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea') || document.querySelector('#stage imp-composer textarea, #stage imp-composer [contenteditable="true"]');
            const inputRect34 = inputEl ? inputEl.getBoundingClientRect() : null;
            const rect34 = wrap ? wrap.getBoundingClientRect() : null;
            const overflow34 = document.documentElement.scrollWidth - window.innerWidth;
            document.documentElement.style.removeProperty('--imp-bottom-chrome-h');
            await new Promise(r => requestAnimationFrame(r));
            return {
                viewportMode: document.body.dataset.viewportMode,
                defaultSafe,
                hasWrap: Boolean(wrap),
                hasInput: Boolean(inputEl),
                top0: rect0 ? Math.round(rect0.top) : -1,
                top34: rect34 ? Math.round(rect34.top) : -1,
                inputBottom34: inputRect34 ? Math.round(inputRect34.bottom) : -1,
                overflow34,
            };
        })()""")
        assert composer_safe["viewportMode"] == "phone", composer_safe
        assert composer_safe["defaultSafe"] in ("0px", "env(safe-area-inset-bottom, 0px)"), composer_safe
        assert composer_safe["overflow34"] <= 0, composer_safe
        if composer_safe["hasInput"]:
            assert composer_safe["inputBottom34"] <= 844 - 34 + 1, composer_safe
            assert composer_safe["top0"] - composer_safe["top34"] >= 30, composer_safe

        # 2. Responsive drawer -> bottom sheet + safe-area padding + drag physics (snap-back, scroll guard, commit).
        sheet_info = await ev(f"""(async () => {{
            const trig = Array.from(document.querySelectorAll('header button:not([hidden]):not([disabled])'))
                .find(b => b.getClientRects().length > 0);
            trig.dataset.mobSheetTrigger = '1';
            trig.focus();
            window.IMP.drawer('node-detail', 'Mobile Detail Sheet', {{ node_id: 'task-mobile-sheet' }}, {{ focusTrigger: trig }});
            await new Promise(r => setTimeout(r, 240));
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const card = top.cardEl;
            const handle = card.querySelector('.imp-popup-sheet-handle');
            const r = card.getBoundingClientRect();
            const hr = handle?.getBoundingClientRect();
            const radius = parseFloat(getComputedStyle(card).borderTopLeftRadius || '0');
            const pb0 = parseFloat(getComputedStyle(card).paddingBottom || '0');
            document.documentElement.style.setProperty('--imp-bottom-chrome-h', '34px');
            await new Promise(r => requestAnimationFrame(r));
            const pb34 = parseFloat(getComputedStyle(card).paddingBottom || '0');
            document.documentElement.style.removeProperty('--imp-bottom-chrome-h');
            await new Promise(r => requestAnimationFrame(r));
            return {{
                isSheet: top.isSheetPresentation(),
                left: Math.round(r.left),
                width: Math.round(r.width),
                bottom: Math.round(r.bottom),
                radius,
                pb0,
                pb34,
                hasHandle: Boolean(handle && hr && hr.height >= 4),
                hx: hr ? Math.round(hr.left + hr.width / 2) : 195,
                hy: hr ? Math.round(hr.top + hr.height / 2) : Math.round(r.top + 10),
            }};
        }})()""")
        assert sheet_info["isSheet"] is True, sheet_info
        assert sheet_info["left"] == 0 and sheet_info["width"] == 390 and sheet_info["bottom"] == 844, sheet_info
        assert sheet_info["radius"] >= 10, sheet_info
        assert sheet_info["pb34"] - sheet_info["pb0"] >= 33, sheet_info
        assert sheet_info["hasHandle"] is True, sheet_info

        # 2a. Short drag (30px < commit threshold) moves live then snaps back while staying open.
        short_drag = await ev("""(async () => {
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const card = top.cardEl;
            const handle = card.querySelector('.imp-popup-sheet-handle');
            const r = handle.getBoundingClientRect();
            const x = r.left + r.width / 2;
            const y0 = r.top + r.height / 2;
            const mk = (type, y) => new PointerEvent(type, {
                bubbles: true, cancelable: true, pointerId: 11, pointerType: 'touch',
                isPrimary: true, clientX: x, clientY: y, button: 0, buttons: type === 'pointerup' ? 0 : 1,
            });
            handle.dispatchEvent(mk('pointerdown', y0));
            handle.dispatchEvent(mk('pointermove', y0 + 14));
            handle.dispatchEvent(mk('pointermove', y0 + 30));
            const dragging = card.dataset.sheetDragging === '1';
            const midTx = card.style.transform;
            const midScrim = top.style.opacity;
            const midComputedOpacity = getComputedStyle(top).opacity;
            handle.dispatchEvent(mk('pointerup', y0 + 30));
            await new Promise(r2 => setTimeout(r2, 220));
            return {
                dragging,
                midTx,
                midScrim,
                midComputedOpacity,
                stillOpen: top.isOpen(),
                afterDragging: card.dataset.sheetDragging || '',
            };
        })()""")
        assert short_drag["dragging"] is True and "translate3d" in short_drag["midTx"], short_drag
        assert short_drag["midScrim"] == "" and short_drag["midComputedOpacity"] == "1", short_drag
        assert short_drag["stillOpen"] is True and short_drag["afterDragging"] == "", short_drag

        # 2b. Scrolled inner body (scrollTop > 0) yields to native scrolling instead of hijacking into sheet dismiss.
        scroll_guard = await ev("""(() => {
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const card = top.cardEl;
            const scroller = document.createElement('div');
            scroller.style.cssText = 'height:120px;overflow-y:auto;';
            const tall = document.createElement('div');
            tall.style.cssText = 'height:600px;';
            scroller.appendChild(tall);
            top.bodyEl.prepend(scroller);
            scroller.scrollTop = 80;
            const mk = (type, y) => new PointerEvent(type, {
                bubbles: true, cancelable: true, pointerId: 12, pointerType: 'touch',
                isPrimary: true, clientX: 195, clientY: y, button: 0, buttons: type === 'pointerup' ? 0 : 1,
            });
            tall.dispatchEvent(mk('pointerdown', 420));
            tall.dispatchEvent(mk('pointermove', 660));
            const hijacked = card.dataset.sheetDragging === '1';
            tall.dispatchEvent(mk('pointerup', 660));
            scroller.remove();
            return { hijacked, stillOpen: top.isOpen() };
        })()""")
        assert scroll_guard == {"hijacked": False, "stillOpen": True}, scroll_guard

        # 2c. Full downward drag (240px > commit threshold) commits sheet dismissal & restores focus.
        commit_drag = await ev("""(async () => {
            const top = window.IMP_COMPONENTS.getTopOpenPopup();
            const handle = top.cardEl.querySelector('.imp-popup-sheet-handle');
            const r = handle.getBoundingClientRect();
            const x = r.left + r.width / 2;
            const y0 = r.top + r.height / 2;
            const mk = (type, y) => new PointerEvent(type, {
                bubbles: true, cancelable: true, pointerId: 13, pointerType: 'touch',
                isPrimary: true, clientX: x, clientY: y, button: 0, buttons: type === 'pointerup' ? 0 : 1,
            });
            handle.dispatchEvent(mk('pointerdown', y0));
            for (const dy of [20, 80, 160, 240]) {
                await new Promise(r2 => setTimeout(r2, 16));
                handle.dispatchEvent(mk('pointermove', y0 + dy));
            }
            handle.dispatchEvent(mk('pointerup', y0 + 240));
            await new Promise(r2 => setTimeout(r2, 220));
            return {
                stackLen: window.IMP_COMPONENTS.getOpenPopupStack().length,
                focusRestored: document.activeElement?.dataset?.mobSheetTrigger === '1',
                inertLeft: document.querySelectorAll('[inert]').length,
            };
        })()""")
        assert commit_drag == {"stackLen": 0, "focusRestored": True, "inertLeft": 0}, commit_drag

        # 3. Mobile panes-to-tabs break on multi-pane window remains intact alongside bottom sheets & safe-area.
        mob_tabs = await ev("""(async () => {
            await window.TMUX_RUN_CMD({
                cmd: 'new-window',
                name: 'MobMulti',
                pane_kind: 'nodes',
                pane_title: 'Tasks',
                pane_spec: { scope: 'work' },
            });
            await window.TMUX_RUN_CMD({
                cmd: 'split-window',
                dir: 'horizontal',
                ratio: 0.5,
                pane_kind: 'node-detail',
                pane_title: 'Detail',
                pane_spec: { node_id: 'task-mobile-sheet' },
            });
            for (let i = 0; i < 40; i++) {
                if (document.querySelectorAll('#stage .pane-switcher .pane-pill').length >= 2) break;
                await new Promise(r => setTimeout(r, 50));
            }
            const bar = document.querySelector('#stage .pane-switcher');
            const tabCount = bar ? bar.querySelectorAll('.pane-pill, [role="tab"]').length : 0;
            const visiblePanes = Array.from(document.querySelectorAll('#stage .pane')).filter(
                p => p.getBoundingClientRect().width > 0 && p.getBoundingClientRect().height > 0
            );
            // Also verify a thread bottom sheet with a feed composer transfers safe-area to the dock (zero double padding).
            document.documentElement.style.setProperty('--imp-bottom-chrome-h', '34px');
            window.IMP.sheet('thread', 'Thread Sheet', { channel_tag: 'general', thread_root_id: 'thread-mobile-root' });
            await new Promise(r => setTimeout(r, 140));
            const sheet = window.IMP_COMPONENTS.getTopOpenPopup();
            const cardPb = sheet?.cardEl ? parseFloat(getComputedStyle(sheet.cardEl).paddingBottom || '0') : -1;
            const dock = sheet?.querySelector('.imp-feed-composer-dock');
            const dockPb = dock ? parseFloat(getComputedStyle(dock).paddingBottom || '0') : -1;
            const hasThreadBody = (sheet?.textContent || '').includes('Mobile sheet root thread');
            const drawerBtnHidden = Boolean(sheet?.querySelector('[data-action="channel-drawer-thread"]')?.hidden);
            window.IMP_COMPONENTS.dismissTopPopup();
            document.documentElement.style.removeProperty('--imp-bottom-chrome-h');
            await new Promise(r => setTimeout(r, 180));
            return {
                hasBar: Boolean(bar),
                tabCount,
                visiblePaneCount: visiblePanes.length,
                cardPb,
                dockPb,
                hasThreadBody,
                drawerBtnHidden,
                overflow: document.documentElement.scrollWidth - window.innerWidth,
            };
        })()""")
        assert mob_tabs["hasBar"] is True and mob_tabs["tabCount"] >= 2 and mob_tabs["visiblePaneCount"] == 1, mob_tabs
        assert mob_tabs["overflow"] <= 0, mob_tabs
        assert mob_tabs["hasThreadBody"] is True and mob_tabs["drawerBtnHidden"] is True, mob_tabs
        assert mob_tabs["cardPb"] == 0 and mob_tabs["dockPb"] >= 34, mob_tabs

        # 4. prefers-reduced-motion: reduce settles instantaneously + explicit IMP.sheet + Branch sheet dismiss cleanly.
        await call("Emulation.setEmulatedMedia", {
            "features": [{"name": "prefers-reduced-motion", "value": "reduce"}],
        })
        reduced = await ev(f"""(async () => {{
            const trig = document.querySelector('[data-mob-sheet-trigger="1"]');
            trig.focus();
            await window.IMP_BRANCHES.open({{ threadId: {json.dumps(root_post_id)} }});
            const b = window.IMP_COMPONENTS.getTopOpenPopup();
            const branchSheet = b?.isSheetPresentation?.() || false;
            const branchAnims = (b?.getAnimations?.().length || 0) + (b?.cardEl?.getAnimations?.().length || 0);

            window.IMP.sheet('node-detail', 'Explicit Sheet', {{ node_id: 'task-mobile-sheet' }});
            const s = window.IMP_COMPONENTS.getTopOpenPopup();
            const explicitSheet = s?.dataset.variant === 'sheet' && s?.isSheetPresentation?.();
            const stack2 = window.IMP_COMPONENTS.getOpenPopupStack().length;

            // Drag-dismiss explicit top sheet under reduced motion -> leaves Branch sheet intact underneath!
            const h = s.cardEl.querySelector('.imp-popup-sheet-handle');
            const hr = h.getBoundingClientRect();
            const mk = (type, y) => new PointerEvent(type, {{
                bubbles: true, cancelable: true, pointerId: 14, pointerType: 'touch',
                isPrimary: true, clientX: hr.left + hr.width / 2, clientY: y,
                button: 0, buttons: type === 'pointerup' ? 0 : 1,
            }});
            h.dispatchEvent(mk('pointerdown', hr.top + 4));
            h.dispatchEvent(mk('pointermove', hr.top + 240));
            h.dispatchEvent(mk('pointerup', hr.top + 240));
            const stack1 = window.IMP_COMPONENTS.getOpenPopupStack().length;
            const branchStillTop = window.IMP_COMPONENTS.getTopOpenPopup() === b;

            window.IMP_COMPONENTS.dismissTopPopup();
            await new Promise(r2 => setTimeout(r2, 0));
            const stack0 = window.IMP_COMPONENTS.getOpenPopupStack().length;
            const hiddenImmediately = b.hasAttribute('hidden') && s.hasAttribute('hidden');
            const focusRestored = document.activeElement?.dataset?.mobSheetTrigger === '1';
            return {{
                branchSheet, branchAnims, explicitSheet, stack2, stack1,
                branchStillTop, stack0, hiddenImmediately, focusRestored,
            }};
        }})()""")
        assert reduced == {
            "branchSheet": True,
            "branchAnims": 0,
            "explicitSheet": True,
            "stack2": 2,
            "stack1": 1,
            "branchStillTop": True,
            "stack0": 0,
            "hiddenImmediately": True,
            "focusRestored": True,
        }, reduced

        # 5. Real-touch (pointerdown -> touchstart -> pointermove -> cancelable touchmove)
        #    on non-handle sheet body:
        #    (a) hides no-op Pop out / Drawer toggle on mobile sheet & keeps Open Pane single-line,
        #    (b) defers setPointerCapture until vertical lock so tappable non-button items keep targets,
        #    (c) yields to imp-pull-to-refresh inside sheet body without dragging/dismissing,
        #    (d) cancels touchmove once vertical lock engages and dismisses cleanly on non-handle pull.
        real_touch = await ev("""(async () => {
            window.IMP.drawer(
                'node-detail',
                'Long mobile sheet title verifying hidden Pop out & single-line Open Pane',
                { node_id: 'task-mobile-sheet' },
            );
            const p = window.IMP_COMPONENTS.getTopOpenPopup();
            const card = p.cardEl;
            const toggleBtn = card.querySelector('[data-action="overlay-toggle-mode"]');
            const toggleHost = toggleBtn?.closest('imp-button') || toggleBtn;
            const toggleHidden = Boolean(toggleHost && getComputedStyle(toggleHost).display === 'none');
            const openPaneHost = Array.from(card.querySelectorAll('.imp-popup-hdr imp-button'))
                .find(h => getComputedStyle(h).display !== 'none');
            const openPaneBtn = openPaneHost?.querySelector('button') || openPaneHost;
            const openPaneSingleLine = Boolean(
                openPaneHost &&
                openPaneBtn &&
                openPaneHost.getBoundingClientRect().width >= openPaneBtn.getBoundingClientRect().width - 0.5 &&
                openPaneBtn.getBoundingClientRect().height <= 44.5 &&
                getComputedStyle(openPaneBtn).whiteSpace === 'nowrap',
            );

            // Inject a non-button tappable row and an <imp-pull-to-refresh> region into sheet body
            const body = card.querySelector('.imp-popup-body');
            body.scrollTop = 0;
            const tapRow = document.createElement('div');
            tapRow.className = 'test-plain-tap-row';
            tapRow.style.cssText = 'height:40px;padding:8px;';
            tapRow.textContent = 'Plain tappable item';
            let tapClicks = 0;
            tapRow.addEventListener('click', () => { tapClicks += 1; });
            const ptr = document.createElement('imp-pull-to-refresh');
            const ptrInner = document.createElement('div');
            ptrInner.style.cssText = 'height:48px;padding:8px;';
            ptrInner.textContent = 'PTR content';
            ptr.appendChild(ptrInner);
            body.prepend(ptr);
            body.prepend(tapRow);

            const mkPtr = (type, id, x, y) => new PointerEvent(type, {
                bubbles: true, cancelable: true, pointerId: id, pointerType: 'touch',
                isPrimary: true, clientX: x, clientY: y,
                button: 0, buttons: type === 'pointerup' ? 0 : 1,
            });
            const mkTouch = (type, target, x, y) => {
                const t = new Touch({
                    identifier: 1, target, clientX: x, clientY: y,
                    pageX: x, pageY: y, radiusX: 4, radiusY: 4,
                });
                const list = type === 'touchend' ? [] : [t];
                return new TouchEvent(type, {
                    bubbles: true, cancelable: type === 'touchmove',
                    touches: list, targetTouches: list, changedTouches: [t],
                });
            };

            // (b) Tap on non-button row: no eager setPointerCapture, click reaches tapRow
            const tr = tapRow.getBoundingClientRect();
            const tx = tr.left + 40, ty = tr.top + 16;
            let capturedOnDown = false;
            const origCap = card.setPointerCapture.bind(card);
            let capturedIds = [];
            card.setPointerCapture = (pid) => {
                capturedIds.push(pid);
                try { origCap(pid); } catch {}
            };
            tapRow.dispatchEvent(mkPtr('pointerdown', 31, tx, ty));
            capturedOnDown = capturedIds.includes(31);
            tapRow.dispatchEvent(mkTouch('touchstart', tapRow, tx, ty));
            tapRow.dispatchEvent(mkPtr('pointerup', 31, tx, ty));
            tapRow.dispatchEvent(mkTouch('touchend', tapRow, tx, ty));
            tapRow.click();

            // (c) Pull downward inside <imp-pull-to-refresh>: sheet ignores PTR and stays open
            const pr = ptrInner.getBoundingClientRect();
            const px = pr.left + 40, py = pr.top + 12;
            ptrInner.dispatchEvent(mkPtr('pointerdown', 32, px, py));
            ptrInner.dispatchEvent(mkTouch('touchstart', ptrInner, px, py));
            ptrInner.dispatchEvent(mkPtr('pointermove', 32, px, py + 24));
            const ptrTm = mkTouch('touchmove', ptrInner, px, py + 24);
            ptrInner.dispatchEvent(ptrTm);
            const ptrSheetDragging = card.dataset.sheetDragging === '1';
            ptrInner.dispatchEvent(mkPtr('pointermove', 32, px, py + 240));
            ptrInner.dispatchEvent(mkPtr('pointerup', 32, px, py + 240));
            ptrInner.dispatchEvent(mkTouch('touchend', ptrInner, px, py + 240));
            const openAfterPtr = p.isOpen();

            // (d) Real-touch pull downward on non-handle tapRow: locks vertical, captures pointer,
            //     cancels touchmove, and dismisses sheet past threshold!
            tapRow.dispatchEvent(mkPtr('pointerdown', 33, tx, ty));
            const noEagerCap33 = !capturedIds.includes(33);
            tapRow.dispatchEvent(mkTouch('touchstart', tapRow, tx, ty));
            tapRow.dispatchEvent(mkPtr('pointermove', 33, tx, ty + 24));
            const deferredCap33 = capturedIds.includes(33);
            const bodyTm = mkTouch('touchmove', tapRow, tx, ty + 24);
            tapRow.dispatchEvent(bodyTm);
            const touchmoveCanceled = bodyTm.defaultPrevented;
            tapRow.dispatchEvent(mkPtr('pointermove', 33, tx, ty + 260));
            tapRow.dispatchEvent(mkPtr('pointerup', 33, tx, ty + 260));
            tapRow.dispatchEvent(mkTouch('touchend', tapRow, tx, ty + 260));
            const dismissedByBodyPull = !p.isOpen() && window.IMP_COMPONENTS.getOpenPopupStack().length === 0;

            return {
                toggleHidden,
                openPaneSingleLine,
                capturedOnDown,
                tapClicks,
                ptrSheetDragging,
                openAfterPtr,
                noEagerCap33,
                deferredCap33,
                touchmoveCanceled,
                dismissedByBodyPull,
            };
        })()""")
        assert real_touch == {
            "toggleHidden": True,
            "openPaneSingleLine": True,
            "capturedOnDown": False,
            "tapClicks": 1,
            "ptrSheetDragging": False,
            "openAfterPtr": True,
            "noEagerCap33": True,
            "deferredCap33": True,
            "touchmoveCanceled": True,
            "dismissedByBodyPull": True,
        }, real_touch

        assert not errors, f"Console/runtime errors: {errors}"

try:
    asyncio.run(asyncio.wait_for(run(), timeout=25))
finally:
    proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
    shutil.rmtree(profile, ignore_errors=True)
"#;

    let out = tokio::process::Command::new("python3")
        .args(["-c", script, &base_url, &root_post_id])
        .output()
        .await
        .expect("spawn python3 shell_overlay_mobile_cdp");
    assert!(
        out.status.success(),
        "shell_overlay_mobile_cdp failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    u.end().await;
}
