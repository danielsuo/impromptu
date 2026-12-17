//! Integration + real headless Chrome CDP tests for:
//! 1. `<imp-feed>` / `<imp-message-feed>` CSS `content-visibility: auto` +
//!    `contain-intrinsic-size` off-screen skipping and bottom-pin + mid-feed
//!    scroll-anchor preservation across 500+ messages.
//! 2. `renderPostMarkdown` Web Worker (`highlight_worker.js`) + idle
//!    (`requestIdleCallback`) syntax-highlight offload with zero external deps,
//!    exact `textContent` preservation, cache reuse, and size-cap safety.
//! 3. Live `@imp/components` Component Gallery (`GET /components` and
//!    `ui/layouts/components.tmux` / `preset:components`) covering all 33
//!    `imp-*` primitives across light/dark, focus, hover, empty, and loading states.

mod common;

use agent_test_common::http::raw_http;
use common::*;

async fn run_gallery_cdp(url: &str, label: &str, body_py: &str) {
    let indented = body_py
        .lines()
        .map(|l| format!("                {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let py = format!(
        r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{{os.getuid()}}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={{udir}}", "--window-size=1440,900", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(60):
                try:
                    with open(f"{{udir}}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "Chrome DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=20 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                bad_http = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({{"id": cid, "method": method, "params": params or {{}}}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            errs.append(msg)
                        elif m == "Network.responseReceived":
                            resp = msg.get("params", {{}}).get("response", {{}})
                            st = resp.get("status", 200)
                            rurl = resp.get("url", "")
                            if st >= 400 and not rurl.endswith("/favicon.ico"):
                                bad_http.append((st, rurl))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {{}})

                async def ev(expr, await_promise=False):
                    r = await call("Runtime.evaluate", {{
                        "expression": expr,
                        "returnByValue": True,
                        "awaitPromise": await_promise,
                    }})
                    assert "exceptionDetails" not in r, r
                    return r.get("result", {{}}).get("value")

                async def wait_for(expr, desc, timeout=8.0):
                    deadline = asyncio.get_running_loop().time() + timeout
                    last = None
                    while asyncio.get_running_loop().time() < deadline:
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.05)
                    raise AssertionError(f"Timed out waiting for {{desc}} (last={{last!r}})")

                await call("Runtime.enable")
                await call("Network.enable")
                await call("Page.enable")
{indented}
                assert not errs, f"JS runtime exceptions: {{errs}}"
                assert not bad_http, f"HTTP >= 400 responses: {{bad_http}}"
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

asyncio.run(main())
"#
    );
    let Some(out) = run_cdp_python_script(&py, &[url]).await else {
        return;
    };
    assert!(
        out.status.success(),
        "{label} CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn component_gallery_http_and_preset_contracts() {
    let (u, _, _store) = Ui::start_seeded(
        "gallery_http.db",
        |s, _| {
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |mut c| {
            c.poll_ms = 50;
            c
        },
    )
    .await;

    // 1. Standalone GET /components route returns the embedded ESM HTML shell.
    let res = raw_http(u.addr, "GET", "/components", &[], None).await;
    assert_eq!(res.status, 200, "GET /components: {}", res.body());
    let ct = res.headers.to_ascii_lowercase();
    let html = res.body();
    assert!(ct.contains("content-type: text/html"), "unexpected headers: {}", res.headers);
    assert!(html.contains("@imp/components Gallery"), "missing gallery title");
    assert!(html.contains("\"@imp/components\":\"/sdk/components.js\""), "missing importmap");
    assert!(html.contains("/widgets/gallery/index.js"), "missing gallery module entry");
    assert!(html.contains("/tokens.css"), "missing canonical tokens.css link");

    // 2. Gallery and highlight-worker ESM endpoints serve pure JS with zero bundler/external deps.
    for path in [
        "/components/highlight_worker.js",
        "/components/feed.js",
        "/components/message_feed.js",
        "/components/post_markdown.js",
        "/widgets/gallery/index.js",
        "/widgets/gallery/sections_core.js",
        "/widgets/gallery/sections_data.js",
        "/widgets/gallery/styles.js",
    ] {
        let mr = raw_http(u.addr, "GET", path, &[], None).await;
        assert_eq!(mr.status, 200, "GET {path}: {}", mr.body());
        let mct = mr.headers.to_ascii_lowercase();
        assert!(
            mct.contains("javascript"),
            "expected JS content-type for {path}, got {}",
            mr.headers
        );
        assert!(!mr.body().is_empty(), "empty module body for {path}");
    }

    // 3. GET /api/windows?include_presets=true exposes preset:components and activates it.
    let wins = u
        .req("GET", "/api/windows?include_presets=true", None, 200)
        .await;
    let presets = wins["windows"].as_array().expect("windows array");
    assert!(
        presets
            .iter()
            .any(|w| w["id"] == "preset:components" && w["title"] == "Component Gallery"),
        "preset:components missing from /api/windows: {presets:?}"
    );
    let act = u
        .req(
            "POST",
            "/api/windows/activate",
            Some(r#"{"id":"preset:components"}"#),
            200,
        )
        .await;
    assert_eq!(act["ok"], true, "failed to activate preset:components: {act}");

    u.end().await;
}

#[tokio::test]
async fn component_gallery_all_primitives_and_states_cdp() {
    let (u, _, _store) = Ui::start_seeded("gallery_cdp.db", |_, _| {}, |mut c| {
        c.poll_ms = 50;
        c
    })
    .await;

    let gallery_url = format!("http://{}/components?theme=light", u.addr);
    let workspace_url = format!("http://{}/", u.addr);
    let json_tags = serde_json::json!([
        "imp-icon",
        "imp-button",
        "imp-card",
        "imp-banner",
        "imp-menu",
        "imp-composer",
        "imp-badge",
        "imp-dot",
        "imp-row",
        "imp-toolbar",
        "imp-field",
        "imp-tabs",
        "imp-section",
        "imp-kpi-strip",
        "imp-state-card",
        "imp-skeleton",
        "imp-stream",
        "imp-kv",
        "imp-popup",
        "imp-pull-to-refresh",
        "imp-toast",
        "imp-fab",
        "imp-list",
        "imp-feed",
        "imp-feed-composer",
        "imp-message-feed",
        "imp-table",
        "imp-board",
        "imp-sparkline",
        "imp-timeseries-chart",
        "imp-filter-bar",
        "imp-proposal-bar",
        "imp-confirm-gate",
    ])
    .to_string();
    let script = r#"
await wait_for(
    "Boolean(document.querySelector('.imp-gal-shell') && document.querySelectorAll('[data-specimen]').length >= 25)",
    "gallery shell mount",
)

# 1. Every single registered @imp/components primitive is defined and mounted.
cov = await ev("""(() => {
    const tags = __TAGS__;
    const missingDef = tags.filter(t => !customElements.get(t));
    const missingDom = tags.filter(t => !document.querySelector(t));
    const shell = document.querySelector('.imp-gal-shell');
    return {
        missingDef,
        missingDom,
        specimens: document.querySelectorAll('[data-specimen]').length,
        horizOverflow: shell.scrollWidth - shell.clientWidth,
        hasChip: Boolean(document.querySelector('.imp-chip')),
        hasMarkdown: Boolean(document.querySelector('.imp-md-body')),
        hasAttachment: Boolean(document.querySelector('[data-specimen="message-feed"] a[href="/tokens.css"]')),
        hasCoreStyles: Boolean(document.querySelector('[data-gallery-category="core-styles"]')),
        hasCorePalette: Boolean(document.querySelector('[data-specimen="core-palette"] .imp-gal-swatch')),
        hasCoreType: Boolean(document.querySelector('[data-specimen="core-typography-radii"] .imp-gal-type-row')),
        autoOpenPopups: document.querySelectorAll('.imp-popup-backdrop.is-open').length,
    };
})()""")
assert not cov["missingDef"], f"unregistered imp-* tags: {cov}"
assert not cov["missingDom"], f"unmounted imp-* tags in gallery: {cov}"
assert cov["hasChip"] and cov["hasMarkdown"] and cov["hasAttachment"], cov
assert cov["hasCoreStyles"] and cov["hasCorePalette"] and cov["hasCoreType"], cov
assert cov["autoOpenPopups"] == 0, f"unexpected auto-open modal scrim on load: {cov}"
assert cov["horizOverflow"] <= 1, f"desktop horizontal overflow: {cov}"

# 2. Light and dark themes both apply cleanly with distinct computed surface & text colors.
theme_cmp = await ev("""(async () => {
    const sample = () => {
        const shell = document.querySelector('.imp-gal-shell');
        const cs = getComputedStyle(shell);
        const card = getComputedStyle(document.querySelector('.imp-gal-specimen'));
        return {
            attr: document.documentElement.dataset.theme || '',
            scheme: getComputedStyle(document.documentElement).colorScheme,
            bg: cs.backgroundColor,
            fg: cs.color,
            cardBg: card.backgroundColor,
            stored: localStorage.getItem('imp_theme'),
        };
    };
    document.querySelector('[data-gallery-theme-btn="light"]').click();
    await new Promise(r => requestAnimationFrame(r));
    const light = sample();
    document.querySelector('[data-gallery-theme-btn="dark"]').click();
    await new Promise(r => requestAnimationFrame(r));
    const dark = sample();
    return { light, dark };
})()""", await_promise=True)
assert theme_cmp["light"]["attr"] == "light" and theme_cmp["light"]["stored"] == "light", theme_cmp
assert theme_cmp["dark"]["attr"] == "dark" and theme_cmp["dark"]["stored"] == "dark", theme_cmp
assert theme_cmp["light"]["bg"] != theme_cmp["dark"]["bg"], theme_cmp
assert theme_cmp["light"]["fg"] != theme_cmp["dark"]["fg"], theme_cmp
assert theme_cmp["light"]["cardBg"] != theme_cmp["dark"]["cardBg"], theme_cmp

# 3. Hover, Focus, Empty, and Loading states all render cleanly and update primitives.
states = await ev("""(async () => {
    const tick = () => new Promise(r => requestAnimationFrame(r));
    const ghostSelector = '[data-specimen="button"] .imp-btn-ghost';
    const baseBg = getComputedStyle(document.querySelector(ghostSelector)).backgroundColor;

    document.querySelector('[data-gallery-state-btn="hover"]').click();
    await tick();
    const hoverBg = getComputedStyle(document.querySelector(ghostSelector)).backgroundColor;

    document.querySelector('[data-gallery-state-btn="focus"]').click();
    await tick();
    const focusBtnCs = getComputedStyle(document.querySelector('[data-specimen="button"] button:not(:disabled)'));
    const focusInputCs = getComputedStyle(document.querySelector('[data-specimen="field"] input:not(:disabled)'));
    const focusCardCs = getComputedStyle(document.querySelector('[data-specimen="card"] .imp-card.is-interactive:not([aria-disabled="true"])'));
    const focus = {
        btnStyle: focusBtnCs.outlineStyle,
        btnWidth: focusBtnCs.outlineWidth,
        inputStyle: focusInputCs.outlineStyle,
        inputWidth: focusInputCs.outlineWidth,
        cardStyle: focusCardCs.outlineStyle,
    };

    document.querySelector('[data-gallery-state-btn="empty"]').click();
    await tick();
    const emptyInfo = {
        listEmpty: Boolean(document.querySelector('[data-specimen="list"] imp-state-card')),
        tableEmpty: Boolean(document.querySelector('[data-specimen="table"] imp-state-card')),
        feedEmpty: Boolean(document.querySelector('[data-specimen="feed"] imp-state-card')),
        msgFeedEmpty: Boolean(document.querySelector('[data-specimen="message-feed"] imp-state-card')),
        boardRows: document.querySelectorAll('[data-specimen="board"] .imp-board-empty').length,
        streamText: document.querySelector('[data-specimen="stream"]')?.textContent || '',
        chartText: document.querySelector('[data-specimen="timeseries-chart"]')?.textContent || '',
    };

    document.querySelector('[data-gallery-state-btn="loading"]').click();
    await tick();
    const loadingInfo = {
        busyBtns: document.querySelectorAll('[data-specimen="button"] button[aria-busy="true"]').length,
        listLoading: Boolean(document.querySelector('[data-specimen="list"] .imp-state-card')),
        feedLoading: Boolean(document.querySelector('[data-specimen="feed"] .imp-state-card')),
        chartSkeleton: Boolean(document.querySelector('[data-specimen="timeseries-chart"] imp-skeleton')),
        proposalDisabled: document.querySelectorAll('[data-specimen="proposal-bar"] button:disabled').length,
    };

    document.querySelector('[data-gallery-state-btn="default"]').click();
    await tick();
    return {
        baseBg,
        hoverBg,
        focus,
        emptyInfo,
        loadingInfo,
    };
})()""", await_promise=True)
assert states["baseBg"] != states["hoverBg"], f"hover state did not shift ghost button surface: {states}"
assert states["focus"]["btnStyle"] == "solid" and states["focus"]["btnWidth"] == "2px", states
assert states["focus"]["inputStyle"] == "solid" and states["focus"]["inputWidth"] == "2px", states
assert states["focus"]["cardStyle"] == "solid", states
assert all([
    states["emptyInfo"]["listEmpty"],
    states["emptyInfo"]["tableEmpty"],
    states["emptyInfo"]["feedEmpty"],
    states["emptyInfo"]["msgFeedEmpty"],
    states["emptyInfo"]["boardRows"] == 4,
    "No events" in states["emptyInfo"]["streamText"],
    "No latency samples" in states["emptyInfo"]["chartText"],
]), states["emptyInfo"]
assert states["loadingInfo"]["busyBtns"] >= 2, states["loadingInfo"]
assert states["loadingInfo"]["listLoading"] and states["loadingInfo"]["feedLoading"], states["loadingInfo"]
assert states["loadingInfo"]["chartSkeleton"] and states["loadingInfo"]["proposalDisabled"] >= 3, states["loadingInfo"]

# 4. Interactive popup, confirm-gate, reduced-motion toggle, search filter, and 390px mobile fit.
inter = await ev("""(async () => {
    const tick = () => new Promise(r => requestAnimationFrame(r));
    const popBtn = document.querySelector('[data-specimen="popup"] button');
    popBtn.focus();
    popBtn.click();
    await tick();
    const popOpen = Boolean(document.querySelector('[data-specimen="popup"] imp-popup.is-open'));
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await tick();

    const gateBtn = document.querySelector('[data-specimen="confirm-gate"] button');
    gateBtn.click();
    await tick();
    const gateOpen = Boolean(document.querySelector('[data-specimen="confirm-gate"] imp-popup.is-open'));
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    await tick();

    document.querySelector('[data-gallery-motion-btn="reduced"]').click();
    const reduced = document.querySelector('.imp-gal-shell').classList.contains('is-reduced-motion');

    const searchInput = document.querySelector('[data-gallery-search] input');
    searchInput.value = 'imp-feed';
    searchInput.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise(r => setTimeout(r, 80));
    const filteredCount = document.querySelectorAll('[data-specimen]').length;
    searchInput.value = '';
    searchInput.dispatchEvent(new Event('input', { bubbles: true }));
    await new Promise(r => setTimeout(r, 80));
    const restoredCount = document.querySelectorAll('[data-specimen]').length;
    return { popOpen, gateOpen, reduced, filteredCount, restoredCount };
})()""", await_promise=True)
assert inter["popOpen"] and inter["gateOpen"] and inter["reduced"], inter
assert 1 <= inter["filteredCount"] <= 3 and inter["restoredCount"] >= 25, inter

# Mobile viewport (390x844) keeps zero shell horizontal overflow.
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.1)
mob_overflow = await ev("(() => { const s = document.querySelector('.imp-gal-shell'); return s.scrollWidth - s.clientWidth; })()")
assert mob_overflow <= 1, f"mobile gallery overflow: {mob_overflow}"
await call("Emulation.clearDeviceMetricsOverride")

# 5. Live markdown code block inside gallery highlighted via Web Worker.
hl_state = await wait_for(
    "(() => { const c = document.querySelector('[data-specimen=\"message-feed\"] .imp-md-codeblock code'); return c && c.dataset.highlighted === '1' ? c.dataset.hlState : ''; })()",
    "gallery worker-highlighted code block",
)
assert hl_state in ("worker", "cache"), f"expected worker highlight in gallery, got {hl_state!r}"

# 6. Activate preset:components (ui/layouts/components.tmux) and verify embedded pane mounts all 33 primitives.
await ev("""fetch('/api/windows/activate', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ id: 'preset:components' }),
}).then(r => r.json())""", await_promise=True)
await call("Page.navigate", {"url": __WS_URL__})
await wait_for(
    "Boolean(document.querySelector('.imp-gal-shell.is-embedded') && document.querySelectorAll('.imp-gal-shell.is-embedded [data-specimen]').length >= 25)",
    "preset:components embedded gallery pane",
)
embedded_missing = await ev("""(() => {
    const root = document.querySelector('.imp-gal-shell.is-embedded');
    return __TAGS__.filter(t => !root.querySelector(t));
})()""")
assert not embedded_missing, f"embedded preset:components missing tags: {embedded_missing}"
"#
    .replace("__TAGS__", &json_tags)
    .replace("__WS_URL__", &serde_json::to_string(&workspace_url).unwrap());
    run_gallery_cdp(
        &gallery_url,
        "component_gallery_all_primitives_and_states",
        &script,
    )
    .await;

    u.end().await;
}

#[tokio::test]
async fn feed_content_visibility_500_scroll_pin_and_worker_highlight_cdp() {
    let (u, _, _store) = Ui::start_seeded("feed_cv_worker_cdp.db", |_, _| {}, |mut c| {
        c.poll_ms = 50;
        c
    })
    .await;

    let gallery_url = format!("http://{}/components", u.addr);
    run_gallery_cdp(
        &gallery_url,
        "feed_content_visibility_500_scroll_pin_and_worker_highlight",
        r#"
await wait_for("Boolean(document.querySelector('.imp-gal-shell'))", "page bootstrap")

# 1. Mount a 520-message <imp-message-feed> with variable-height items and verify
#    content-visibility: auto skipping, bottom scroll-pin, resize pin, mid-feed
#    append + prepend anchor stability, and virtualize:false opt-out.
cv = await ev("""(async () => {
    const mod = await import('@imp/components');
    const frames = async (n = 3) => {
        for (let i = 0; i < n; i++) await new Promise(r => requestAnimationFrame(r));
    };

    document.body.replaceChildren();
    const host = document.createElement('div');
    host.style.cssText = 'width:760px;height:520px;display:flex;flex-direction:column;overflow:hidden;';
    document.body.appendChild(host);

    const makeItem = (n) => {
        const extra = n % 7 === 0
            ? ('\\n' + Array.from({ length: 8 }, (_, k) => `  detail line ${k + 1} for item #${n}`).join('\\n'))
            : (n % 3 === 0 ? '\\n  second line with contextual detail and timestamp receipt' : '');
        return {
            key: `msg-${n}`,
            author: n % 2 === 0 ? 'worker' : 'lead',
            timestampText: `12:${String(n % 60).padStart(2, '0')}`,
            body: `Message #${n}: 60fps virtualized thread payload.${extra}`,
        };
    };

    let items = Array.from({ length: 520 }, (_, i) => makeItem(i + 1));
    const mf = mod.createMessageFeed({
        items,
        stickToBottom: true,
        autoFill: false,
        composer: { placeholder: 'Reply…', submitLabel: 'Send', draftKey: null },
    });
    mf.style.cssText = 'flex:1;min-height:0;height:100%;';
    host.appendChild(mf);
    await frames(4);

    const feed = mf.feed;
    const scroller = mf.scroller;
    const firstRow = feed.querySelector('.imp-feed-item');
    const lastRow = feed.querySelector('.imp-feed-item:last-of-type');
    const firstCs = getComputedStyle(firstRow);
    const lastCs = getComputedStyle(lastRow);
    const firstCv = firstCs.contentVisibility;
    const firstCis = firstCs.containIntrinsicSize;
    const lastCv = lastCs.contentVisibility;
    const initialStats = feed.getVirtualizationStats();
    const distFromBottom = () => scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop;
    const initialBottomDist = distFromBottom();

    // Append 10 new messages while pinned at bottom -> remains pinned.
    for (let k = 521; k <= 530; k++) items = [...items, makeItem(k)];
    mf.config = { ...mf.config, items };
    await frames(4);
    const afterAppendBottomDist = distFromBottom();

    // Shrink viewport height while pinned -> remains pinned.
    host.style.height = '420px';
    await frames(4);
    const afterResizeBottomDist = distFromBottom();

    // Scroll to mid-feed (~45%), wait for CV settle, then append 10 tail messages ->
    // reading anchor stays stable and feed does NOT yank to bottom.
    scroller.scrollTop = Math.floor(scroller.scrollHeight * 0.45);
    scroller.dispatchEvent(new Event('scroll'));
    await frames(4);

    const pickVisibleAnchor = () => {
        const sr = scroller.getBoundingClientRect();
        for (const row of feed.querySelectorAll('.imp-feed-item')) {
            const rr = row.getBoundingClientRect();
            if (rr.height > 0 && rr.bottom > sr.top + 24 && rr.top < sr.bottom - 24) {
                return { key: row.dataset.feedKey, offset: rr.top - sr.top };
            }
        }
        return null;
    };
    const midAnchor = pickVisibleAnchor();
    const offsetOf = (key) => {
        const sr = scroller.getBoundingClientRect();
        const row = feed.querySelector(`.imp-feed-item[data-feed-key="${key}"]`);
        return row ? row.getBoundingClientRect().top - sr.top : null;
    };

    for (let k = 531; k <= 540; k++) items = [...items, makeItem(k)];
    mf.config = { ...mf.config, items };
    await frames(4);
    const tailDrift = Math.abs(offsetOf(midAnchor.key) - midAnchor.offset);
    const stayedUnpinned = distFromBottom() > 500;

    // Prepend 15 older messages at head while reading mid-feed -> anchor stays put.
    const anchorBeforePrepend = pickVisibleAnchor();
    const older = Array.from({ length: 15 }, (_, i) => makeItem(-(15 - i)));
    items = [...older, ...items];
    mf.config = { ...mf.config, items };
    await frames(4);
    const prependDrift = Math.abs(offsetOf(anchorBeforePrepend.key) - anchorBeforePrepend.offset);

    // Confirm rendered row cached its measured height in contain-intrinsic-size.
    const anchorRow = feed.querySelector(`.imp-feed-item[data-feed-key="${anchorBeforePrepend.key}"]`);
    const anchorIntrinsic = anchorRow.style.containIntrinsicSize || getComputedStyle(anchorRow).containIntrinsicSize;

    // Jump directly to a currently CV-skipped item (msg-42) -> lands cleanly in viewport.
    const jumped = mf.scrollToKey('msg-42', { block: 'start' });
    await frames(4);
    const jumpOffset = offsetOf('msg-42');

    // Re-pin to bottom via scrollToBottom and verify exact bottom landing across 555 rows.
    mf.scrollToBottom(false);
    await frames(4);
    const repinBottomDist = distFromBottom();

    // Direct standalone <imp-feed> (own scroller) with 520 rows also skips off-screen items & preserves bottom + mid-feed pin.
    const standalone = mod.createFeed({
        items: items.slice(0, 520),
        stickToBottom: true,
    });
    standalone.style.cssText = 'width:760px;height:360px;overflow-y:auto;';
    host.replaceChildren(standalone);
    await frames(4);
    const standaloneStats = standalone.getVirtualizationStats();
    const standaloneBottomDist = standalone.scrollHeight - standalone.clientHeight - standalone.scrollTop;
    standalone.config = { ...standalone.config, items: [...standalone.config.items, makeItem(999)] };
    await frames(4);
    const standaloneAppendDist = standalone.scrollHeight - standalone.clientHeight - standalone.scrollTop;
    standalone.scrollTop = Math.floor(standalone.scrollHeight * 0.45);
    standalone.dispatchEvent(new Event('scroll'));
    await frames(4);
    const sRect0 = standalone.getBoundingClientRect();
    let sAnchor = null;
    for (const row of standalone.itemElements) {
        const rr = row.getBoundingClientRect();
        if (rr.height > 0 && rr.bottom > sRect0.top + 24 && rr.top < sRect0.bottom - 24) {
            sAnchor = { key: row.dataset.feedKey, offset: rr.top - sRect0.top };
            break;
        }
    }
    standalone.config = {
        ...standalone.config,
        items: [makeItem(-99), makeItem(-98), ...standalone.config.items, makeItem(1000)],
    };
    await frames(4);
    const sAnchorRow = standalone.getItemElement(sAnchor.key);
    const standaloneMidDrift = Math.abs((sAnchorRow.getBoundingClientRect().top - standalone.getBoundingClientRect().top) - sAnchor.offset);
    const standaloneJumped = standalone.scrollToKey('msg-42', { block: 'start' });
    await frames(4);
    const standaloneJumpOffset = Math.abs(
        standalone.getItemElement('msg-42').getBoundingClientRect().top - standalone.getBoundingClientRect().top,
    );

    // Opt-out virtualize: false disables content-visibility skipping cleanly.
    standalone.config = { ...standalone.config, items: items.slice(0, 40), virtualize: false };
    await frames(2);
    const optOutStats = standalone.getVirtualizationStats();
    const optOutCv = getComputedStyle(standalone.querySelector('.imp-feed-item')).contentVisibility;

    return {
        firstCv,
        firstCis,
        lastCv,
        initialStats,
        initialBottomDist,
        afterAppendBottomDist,
        afterResizeBottomDist,
        tailDrift,
        stayedUnpinned,
        prependDrift,
        anchorIntrinsic,
        jumped,
        jumpOffset,
        repinBottomDist,
        standaloneStats,
        standaloneBottomDist,
        standaloneAppendDist,
        standaloneMidDrift,
        standaloneJumped,
        standaloneJumpOffset,
        optOutStats,
        optOutCv,
    };
})()""", await_promise=True)

assert cv["firstCv"] == "auto", f"expected content-visibility: auto, got {cv}"
assert "auto" in cv["firstCis"] and "px" in cv["firstCis"], f"expected contain-intrinsic-size auto <px>: {cv}"
assert cv["initialStats"]["virtualized"] is True, cv
assert cv["initialStats"]["total"] == 520, cv
assert cv["initialStats"]["skipped"] >= 400, f"expected >=400 of 520 rows skipped off-screen: {cv['initialStats']}"
assert cv["initialStats"]["rendered"] <= 120, cv["initialStats"]
assert cv["initialBottomDist"] <= 4, f"initial bottom pin drifted: {cv}"
assert cv["afterAppendBottomDist"] <= 4, f"append bottom pin drifted: {cv}"
assert cv["afterResizeBottomDist"] <= 4, f"resize bottom pin drifted: {cv}"
assert cv["stayedUnpinned"] and cv["tailDrift"] <= 4, f"mid-feed append drifted: {cv}"
assert cv["prependDrift"] <= 6, f"mid-feed prepend drifted: {cv}"
assert "px" in cv["anchorIntrinsic"], cv
assert cv["jumped"] is True and cv["jumpOffset"] is not None and -4 <= cv["jumpOffset"] <= 16, f"scrollToKey drifted: {cv}"
assert cv["repinBottomDist"] <= 4, f"re-pin bottom drifted: {cv}"
assert cv["standaloneStats"]["skipped"] >= 400 and cv["standaloneBottomDist"] <= 4 and cv["standaloneAppendDist"] <= 4, cv
assert cv["standaloneMidDrift"] <= 2 and cv["standaloneJumped"] is True and cv["standaloneJumpOffset"] <= 6, cv
assert cv["optOutStats"]["virtualized"] is False and cv["optOutStats"]["skipped"] == 0, cv
assert cv["optOutCv"] == "visible", cv

# 2. Verify Web Worker highlight offload, LRU cache hit, idle fallback, sync short path,
#    literal XSS safety, and max-char plain-text cap in renderPostMarkdown.
hl = await ev("""(async () => {
    const mod = await import('@imp/components');
    const waitState = async (el, timeoutMs = 4000) => {
        const t0 = performance.now();
        while (performance.now() - t0 < timeoutMs) {
            if (el.dataset.hlState && el.dataset.hlState !== 'pending') return el.dataset.hlState;
            await new Promise(r => setTimeout(r, 15));
        }
        return el.dataset.hlState || '';
    };

    const heavyLines = [
        '// Heavy Rust block with literal <script>window.__xss = 1</script> check',
        '#[derive(Debug, Clone)]',
        'pub struct HighlightJob {',
        '    pub id: u64,',
        '    pub label: String,',
        '}',
    ];
    for (let i = 0; i < 24; i++) {
        heavyLines.push(`pub fn compute_step_${i}(x: usize) -> usize { let msg = "ok_${i}"; x + ${i * 3} + msg.len() }`);
    }
    const heavyCode = heavyLines.join('\\n');
    const heavyMd = '```rust\\n' + heavyCode + '\\n```';

    const el1 = mod.renderPostMarkdown(heavyMd, { highlightCode: 'auto' });
    document.body.appendChild(el1);
    const code1 = el1.querySelector('.imp-md-codeblock code');
    const syncState1 = code1.dataset.hlState;
    const syncTextMatch = code1.textContent === heavyCode;
    const finalState1 = await waitState(code1);
    const finalTextMatch1 = code1.textContent === heavyCode;
    const tokenKinds = [...new Set(
        [...code1.querySelectorAll('.imp-md-tok')].map(s => [...s.classList].find(c => c.startsWith('is-')))
    )].sort();
    const xssFired = Boolean(window.__xss) || Boolean(code1.querySelector('script'));

    // Second render of identical heavy block resolves from bounded LRU cache without worker round-trip.
    const el2 = mod.renderPostMarkdown(heavyMd, { highlightCode: 'auto' });
    document.body.appendChild(el2);
    const code2 = el2.querySelector('.imp-md-codeblock code');
    const cacheInitial = code2.dataset.hlState;
    const cacheState = await waitState(code2);
    const cacheTextMatch = code2.textContent === heavyCode;

    // Explicit 'idle' fallback schedules via requestIdleCallback without main-thread block.
    const pyCode = Array.from(
        { length: 20 },
        (_, i) => `# step ${i}\\ndef transform_${i}(items):\\n    return [x * ${i + 2} for x in items if x is not None and "k_${i}"]`,
    ).join('\\n');
    const elIdle = mod.renderPostMarkdown('```python\\n' + pyCode + '\\n```', { highlightCode: 'idle' });
    document.body.appendChild(elIdle);
    const codeIdle = elIdle.querySelector('.imp-md-codeblock code');
    const idleInitial = codeIdle.dataset.hlState;
    const idleFinal = await waitState(codeIdle);
    const idleTextMatch = codeIdle.textContent === pyCode;
    const idleTokCount = codeIdle.querySelectorAll('.imp-md-tok').length;

    // Short fenced block (< POST_HIGHLIGHT_OFFLOAD_CHARS) highlights synchronously.
    const shortCode = 'const answer = 42; // fast path';
    const elShort = mod.renderPostMarkdown('```ts\\n' + shortCode + '\\n```');
    const codeShort = elShort.querySelector('.imp-md-codeblock code');

    // Oversized block (> POST_HIGHLIGHT_MAX_CHARS) stays plain text without OOM/stall.
    const hugeCode = 'let x = 1;\\n'.repeat(Math.ceil((mod.POST_HIGHLIGHT_MAX_CHARS + 128) / 11)).trimEnd();
    const elHuge = mod.renderPostMarkdown('```rust\\n' + hugeCode + '\\n```');
    const codeHuge = elHuge.querySelector('.imp-md-codeblock code');

    return {
        heavyLen: heavyCode.length,
        syncState1,
        syncTextMatch,
        finalState1,
        finalTextMatch1,
        tokenKinds,
        xssFired,
        cacheState,
        cacheTextMatch,
        idleInitial,
        idleFinal,
        idleTextMatch,
        idleTokCount,
        shortState: codeShort.dataset.hlState,
        shortHighlighted: codeShort.dataset.highlighted,
        hugeState: codeHuge.dataset.hlState,
        hugeHighlighted: codeHuge.dataset.highlighted || '',
        hugeTextMatch: codeHuge.textContent === hugeCode,
    };
})()""", await_promise=True)

assert hl["syncState1"] == "pending" and hl["syncTextMatch"], f"heavy code should offload async: {hl}"
assert hl["finalState1"] == "worker" and hl["finalTextMatch1"], f"expected worker completion: {hl}"
for kind in ("is-kw", "is-str", "is-com", "is-num", "is-type", "is-fn", "is-attr"):
    assert kind in hl["tokenKinds"], f"missing token kind {kind} in {hl['tokenKinds']}"
assert not hl["xssFired"], hl
assert hl["cacheState"] == "cache" and hl["cacheTextMatch"], hl
assert hl["idleInitial"] == "pending" and hl["idleFinal"] == "idle", hl
assert hl["idleTextMatch"] and hl["idleTokCount"] >= 40, hl
assert hl["shortState"] == "sync" and hl["shortHighlighted"] == "1", hl
assert hl["hugeState"] == "skipped" and hl["hugeHighlighted"] == "" and hl["hugeTextMatch"], hl
"#,
    )
    .await;

    u.end().await;
}
