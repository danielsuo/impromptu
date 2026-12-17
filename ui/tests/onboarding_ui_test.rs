//! Integration & real Chrome CDP tests for Getting Started / User Onboarding (`task-4690`):
//! - `GET /api/onboarding` & `POST /api/onboarding` backend-agnostic Store node persistence
//! - Slack/feed isolation for `kind = "onboarding_state"` nodes
//! - Real Chrome CDP E2E: first-run floating pill, interactive checklist actions (Live Inspector,
//!   Command Palette, Plugins), persistent dismissal across full page reload, `/onboarding` reopen,
//!   `Escape` dismissal, mobile `443x511` 0 overflow, and Light/Dark/Mobile screenshots.

#[allow(
    dead_code,
    unused_imports,
    clippy::await_holding_lock,
    clippy::collapsible_if,
    clippy::needless_return,
    clippy::redundant_closure,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::unnecessary_unwrap
)]
mod common;

use agent_test_common::http::raw_http;
use common::*;
use impromptu_store::NodeQuery;
use serde_json::{json, Value};

#[tokio::test]
async fn onboarding_api_persistence_validation_and_feed_isolation() {
    let (u, _db, store) = Ui::start_seeded("onboarding_api.db", |_, _| {}, |c| c).await;

    // 1. Default state before any user interaction.
    let r0 = raw_http(u.addr, "GET", "/api/onboarding", &[], None).await;
    assert_eq!(r0.status, 200, "GET /api/onboarding failed: {}", r0.body());
    let j0: Value = serde_json::from_str(r0.body()).unwrap();
    assert_eq!(j0["dismissed"], false);
    assert_eq!(j0["completed_steps"], json!([]));
    assert_eq!(j0["total_steps"], 4);

    // 2. Reject unknown step IDs with 400 Bad Request.
    let bad = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"not_a_real_step"}"#),
    )
    .await;
    assert_eq!(bad.status, 400);

    // 3. Mark steps idempotently (with whitespace trimming) & persist in backend-agnostic Store node.
    let r1 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"  palette  "}"#),
    )
    .await;
    assert_eq!(r1.status, 200);
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["completed_steps"], json!(["palette"]));

    let r2 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"mark_step":"inspector","dismissed":true}"#),
    )
    .await;
    assert_eq!(r2.status, 200);
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["dismissed"], true);
    assert_eq!(j2["completed_steps"], json!(["inspector", "palette"]));

    // Verify Store node `kind = "onboarding_state"` exists cleanly and is excluded from `/api/feed`
    // even if tagged with a channel tag (`#general`).
    let nodes = store
        .node_query(NodeQuery {
            tags: vec!["onboarding_state".into()],
            limit: Some(10),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, "onboarding_state_default");
    // Even if tagged with a channel tag (`general`) via /api/tags/apply,
    // `/api/feed?channel=general` must strictly exclude `onboarding_state` nodes!
    let tag_resp = raw_http(
        u.addr,
        "POST",
        "/api/tags/apply",
        &[("content-type", "application/json")],
        Some(r#"{"node_id":"onboarding_state_default","add":["general"]}"#),
    )
    .await;
    assert_eq!(
        tag_resp.status,
        200,
        "POST /api/tags/apply failed: {}",
        tag_resp.body()
    );
    let feed_resp = raw_http(u.addr, "GET", "/api/feed?channel=general", &[], None).await;
    assert_eq!(
        feed_resp.status,
        200,
        "GET /api/feed?channel=general failed: {}",
        feed_resp.body()
    );
    let feed_json: Value = serde_json::from_str(feed_resp.body()).unwrap();
    let feed_items = feed_json["items"]
        .as_array()
        .or_else(|| feed_json["posts"].as_array())
        .or_else(|| feed_json["threads"].as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !feed_items.iter().any(|it| {
            it["id"] == "onboarding_state_default"
                || it["kind"] == "onboarding_state"
                || it["root"]["id"] == "onboarding_state_default"
        }),
        "onboarding_state node must never leak into /api/feed: {feed_json}"
    );
    assert!(
        !feed_resp.body().contains("onboarding_state_default"),
        "onboarding_state_default leaked into /api/feed response body: {}",
        feed_resp.body()
    );

    // 4. Reset restores clean first-run state.
    let r3 = raw_http(
        u.addr,
        "POST",
        "/api/onboarding",
        &[("content-type", "application/json")],
        Some(r#"{"reset":true}"#),
    )
    .await;
    assert_eq!(r3.status, 200);
    let j3: Value = serde_json::from_str(r3.body()).unwrap();
    assert_eq!(j3["dismissed"], false);
    assert_eq!(j3["completed_steps"], json!([]));

    u.end().await;
}

#[tokio::test]
async fn onboarding_tour_first_run_checklist_dismiss_reload_and_mobile_cdp() {
    let (u, _db, _store) = Ui::start_seeded("onboarding_cdp.db", |_, _| {}, |c| c).await;

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
shot_dir = os.environ.get("IMP_ONBOARDING_SCREENSHOT_DIR", "")
if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None

with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "chrome did not expose DevTools URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        target = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(target, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    rid = seq
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(("page", msg.get("params")))
                        elif msg.get("method") == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            errs.append(("console", msg.get("params")))
                        if msg.get("id") == rid:
                            return msg.get("result", {})
                async def ev(expr):
                    return (await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}))["result"].get("value")

                await call("Page.enable")
                await call("Runtime.enable")

                # 1. First-run non-blocking desktop pill surfaces cleanly without opening a blocking modal.
                for _ in range(120):
                    if await ev("Boolean(document.getElementById('impOnboardingPill')) && document.getElementById('impOnboardingPill').hidden === false"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.getElementById('impOnboardingPill')?.hidden === false"), "first-run Getting Started pill did not appear"
                assert not await ev("Boolean(document.querySelector('.w-onboarding-backdrop.is-open'))"), "onboarding drawer must not auto-open"

                # 1b. Verify Getting Started dock never overlaps #stage and nav tabs carry title tooltips (`kn-025347`).
                for vw, vh in [(1440, 900), (1280, 800), (768, 1024)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": False})
                    await asyncio.sleep(0.12)
                    layout_chk = await ev("""(() => {
                        const pill = document.getElementById('impOnboardingPill');
                        const dock = document.querySelector('.w-onboarding-dock');
                        const main = document.querySelector('.app > main');
                        const pr = pill?.getBoundingClientRect();
                        const mr = main?.getBoundingClientRect();
                        const tabs = Array.from(document.querySelectorAll('.w-win-tab')).map(t => ({
                            text: (t.textContent || '').trim(),
                            title: t.getAttribute('title') || '',
                        }));
                        return {
                            inDock: Boolean(dock && pill && dock.contains(pill)),
                            noOverlap: Boolean(pr && mr && pr.top >= mr.bottom - 1),
                            tabsOk: tabs.length > 0 && tabs.every(t => t.title === t.text && t.title.length > 0),
                            tabs,
                        };
                    })()""")
                    assert layout_chk["inDock"], f"[{vw}x{vh}] pill not docked inside .w-onboarding-dock: {layout_chk}"
                    assert layout_chk["noOverlap"], f"[{vw}x{vh}] pill overlaps main/#stage: {layout_chk}"
                    assert layout_chk["tabsOk"], f"[{vw}x{vh}] missing/mismatched .w-win-tab title tooltip: {layout_chk['tabs']}"

                # 1c. Verify 768x1024 Aux drawer expands full-width without leaving a cramped left pane sliver.
                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.1)
                await ev("document.querySelector('[data-aux-toggle]')?.click()")
                for _ in range(80):
                    if await ev("Boolean(document.querySelector('.w-aux-backdrop.is-open .w-aux-drawer'))"):
                        break
                    await asyncio.sleep(0.05)
                aux_w = await ev("Math.round(document.querySelector('.w-aux-drawer')?.getBoundingClientRect().width || 0)")
                assert aux_w >= 768, f"768px Aux drawer should fill viewport width (>=768), got {aux_w}"
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.15)
                await call("Emulation.clearDeviceMetricsOverride")
                await asyncio.sleep(0.1)

                # 2. Click pill -> interactive 4-step checklist drawer opens at 0 / 4.
                await ev("document.querySelector('[data-onboarding-pill-open]').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('[data-onboarding-step]').length === 4"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-onboarding-count]')?.textContent") == "0 / 4"

                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'light')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "onboarding_desktop_light.png"), "wb").write(base64.b64decode(shot["data"]))

                # 3. Check step 1 (palette) via checkbox -> updates to 1 / 4 persisted in Store!
                await ev("document.querySelector('[data-onboarding-check=\"palette\"]').click()")
                for _ in range(100):
                    if await ev("document.querySelector('[data-onboarding-count]')?.textContent === '1 / 4'"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-onboarding-count]')?.textContent") == "1 / 4"

                # 4. Click live action for Step 2 (Open Live Inspector) -> marks step 2 complete & opens Inspector!
                await ev("document.querySelector('[data-onboarding-action=\"inspector\"]').click()")
                for _ in range(100):
                    if await ev("document.getElementById('impOnboardingPill')?.textContent?.includes('2/4')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.getElementById('impOnboardingPill')?.textContent?.includes('2/4')"), "live action did not update progress to 2/4"

                # 4b. Re-open drawer (verifying pill hides while drawer is open!) and click Step 3 ("Try Split / Layouts")
                #     -> verifies Command Palette opens with real imp-composer textarea prefilled to 'split'!
                await ev("window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: {} }))")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('.w-onboarding-backdrop.is-open'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.getElementById('impOnboardingPill')?.hidden === true"), "pill should hide while onboarding drawer is open"
                await ev("document.querySelector('[data-onboarding-action=\"windows\"]').click()")
                for _ in range(100):
                    val = await ev("document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea, #floatingLayer [data-widget-kind=\"omni\"] .imp-composer-input')?.value")
                    if val == "split":
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] imp-composer textarea, #floatingLayer [data-widget-kind=\"omni\"] .imp-composer-input')?.value") == "split", "Step 3 did not prefill Command Palette textarea with 'split'"
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.15)

                # 5. Re-open drawer, capture Desktop Dark mode screenshot, then click "Don't show again".
                await ev("window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: {} }))")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('.w-onboarding-backdrop.is-open'))"):
                        break
                    await asyncio.sleep(0.05)
                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.15)
                    shot_d = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "onboarding_desktop_dark.png"), "wb").write(base64.b64decode(shot_d["data"]))

                # Mobile 443x511 dark mode 0 overflow check while drawer is open!
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await asyncio.sleep(0.15)
                ov = await ev("document.documentElement.scrollWidth - window.innerWidth")
                assert ov == 0, f"mobile onboarding drawer overflow: {ov}"
                if shot_dir:
                    shot_m = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "onboarding_mobile_dark.png"), "wb").write(base64.b64decode(shot_m["data"]))
                await call("Emulation.clearDeviceMetricsOverride")

                # Click "Don't show again" -> closes drawer & hides pill persistently across FULL PAGE RELOAD!
                await ev("document.querySelector('[data-onboarding-dismiss]').click()")
                for _ in range(100):
                    if await ev("document.getElementById('impOnboardingPill')?.hidden === true && !document.querySelector('.w-onboarding-backdrop.is-open')"):
                        break
                    await asyncio.sleep(0.05)

                await call("Page.reload", {"ignoreCache": True})
                await asyncio.sleep(0.7)
                assert await ev("!document.getElementById('impOnboardingPill') || document.getElementById('impOnboardingPill').hidden === true"), "dismissed pill reappeared after full reload!"

                # 6. Verify reopening anytime via imp:onboarding-open + Escape dismissal works cleanly!
                await ev("window.dispatchEvent(new CustomEvent('imp:onboarding-open', { detail: {} }))")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('.w-onboarding-backdrop.is-open')) && document.querySelector('[data-onboarding-count]')?.textContent === '3 / 4'"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-onboarding-count]')?.textContent") == "3 / 4"
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                assert not await ev("Boolean(document.querySelector('.w-onboarding-backdrop.is-open'))"), "Escape did not close onboarding drawer"

                assert not errs, f"browser errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP onboarding_ui_test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}
