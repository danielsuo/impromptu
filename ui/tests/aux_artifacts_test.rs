//! Integration & Chrome CDP tests for versioned Store-backed Artifacts (`/api/artifacts`)
//! and the collapsible Aux Pane (`ui/widgets/aux/`).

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
use serde_json::{json, Value};

#[tokio::test]
async fn artifacts_crud_versioning_blob_linking_and_cas_conflict() {
    let (u, _db, _store) = Ui::start_seeded("aux_artifacts_api.db", |_, _| {}, |c| c).await;

    // 1. Upload a content-addressed blob first via existing /api/blobs.
    let blob_resp = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=notes.txt",
        &[("content-type", "text/plain")],
        Some("benchmark raw csv payload"),
    )
    .await;
    assert_eq!(blob_resp.status, 201, "blob upload failed: {}", blob_resp.body());
    let blob_json: Value = serde_json::from_str(blob_resp.body()).unwrap();
    let blob_id = blob_json["id"].as_str().unwrap().to_string();
    assert_eq!(blob_id.len(), 64);

    // 2. Reject invalid kind, invalid format, and missing blob reference.
    let bad_kind = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(r#"{"kind":"script","title":"Nope","body":"x"}"#),
    )
    .await;
    assert_eq!(bad_kind.status, 400);

    let bad_blob_body =
        format!(r#"{{"kind":"doc","title":"Missing Blob","blob_id":"{}"}}"#, "f".repeat(64));
    let bad_blob = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&bad_blob_body),
    )
    .await;
    assert_eq!(bad_blob.status, 400);

    // 3. Publish v1 Markdown artifact linked to the uploaded blob.
    let create_payload = json!({
        "kind": "report",
        "format": "markdown",
        "title": "Latency Benchmark Report",
        "summary": "Initial v1 measurements",
        "body": "# Latency v1\n- p50: **12ms**\n- p99: **48ms**",
        "blob_id": blob_id,
        "tags": ["Perf", "Release"],
        "author": "worker19"
    })
    .to_string();
    let created = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&create_payload),
    )
    .await;
    assert_eq!(created.status, 201, "artifact create failed: {}", created.body());
    let v1: Value = serde_json::from_str(created.body()).unwrap();
    let art_id = v1["id"].as_str().unwrap().to_string();
    assert!(art_id.starts_with("art-"), "expected art-* id, got {art_id}");
    assert_eq!(v1["version"], 1);
    assert_eq!(v1["blob_id"], blob_id);

    // 4. Bump to v2 via PATCH with expected_version=1.
    let patch_v2 = json!({
        "summary": "Improved v2 after cache warmup",
        "body": "# Latency v2\n- p50: **6ms**\n- p99: **19ms**",
        "expected_version": 1
    })
    .to_string();
    let patched = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(&patch_v2),
    )
    .await;
    assert_eq!(patched.status, 200, "artifact patch failed: {}", patched.body());
    let v2: Value = serde_json::from_str(patched.body()).unwrap();
    assert_eq!(v2["version"], 2);
    assert_eq!(v2["versions"].as_array().unwrap().len(), 2);

    // 5. Stale expected_version=1 must return 409 Conflict.
    let conflict = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(r#"{"summary":"stale","expected_version":1}"#),
    )
    .await;
    assert_eq!(conflict.status, 409, "expected 409 conflict: {}", conflict.body());

    // 6. Fetch historical v1 vs latest v2.
    let got_v1 = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}?version=1"), &[], None).await;
    assert_eq!(got_v1.status, 200);
    let got_v1_j: Value = serde_json::from_str(got_v1.body()).unwrap();
    assert_eq!(got_v1_j["version"], 1);
    assert_eq!(got_v1_j["latest_version"], 2);
    assert!(got_v1_j["body"].as_str().unwrap().contains("Latency v1"));

    let got_latest = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(got_latest.status, 200);
    let got_latest_j: Value = serde_json::from_str(got_latest.body()).unwrap();
    assert_eq!(got_latest_j["version"], 2);
    assert!(got_latest_j["body"].as_str().unwrap().contains("Latency v2"));

    // 7. Filter by kind & query substring.
    let listed = raw_http(u.addr, "GET", "/api/artifacts?kind=report&q=latency&tag=perf", &[], None).await;
    assert_eq!(listed.status, 200);
    let listed_j: Value = serde_json::from_str(listed.body()).unwrap();
    assert_eq!(listed_j["count"], 1);
    assert_eq!(listed_j["items"][0]["id"], art_id);

    // 8. Delete artifact and confirm 404 thereafter.
    let del = raw_http(u.addr, "DELETE", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(del.status, 200);
    let gone = raw_http(u.addr, "GET", &format!("/api/artifacts/{art_id}"), &[], None).await;
    assert_eq!(gone.status, 404);

    u.end().await;
}

#[tokio::test]
async fn aux_pane_drawer_version_switch_plot_sandbox_html_and_deep_links_cdp() {
    let (u, _db, store) = Ui::start_seeded("aux_pane_cdp.db", |_, _| {}, |c| c).await;

    // Seed 3 artifacts: versioned Markdown report (v1 -> v2), plot-json, and sandboxed HTML.
    let md_v1_body = json!({
        "kind": "report",
        "format": "markdown",
        "title": "Q4 Eval Scorecard",
        "summary": "Baseline v1",
        "body": "# Scorecard v1\n- Pass rate: **78%**"
    })
    .to_string();
    let md_v1 = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&md_v1_body),
    )
    .await;
    assert_eq!(md_v1.status, 201);
    let md_id = serde_json::from_str::<Value>(md_v1.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let md_v2_body = json!({
        "summary": "After prompt tuning v2",
        "body": "# Scorecard v2\n- Pass rate: **94%**",
        "expected_version": 1
    })
    .to_string();
    let md_v2 = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{md_id}"),
        &[("content-type", "application/json")],
        Some(&md_v2_body),
    )
    .await;
    assert_eq!(md_v2.status, 200);

    let plot_body = json!({
        "kind": "plot",
        "format": "plot-json",
        "title": "Token Throughput",
        "summary": "Tokens/sec over time",
        "body": {
            "title": "Throughput",
            "unit": "tok/s",
            "series": [{
                "key": "tps",
                "label": "TPS",
                "points": [
                    {"t": 1760000000000_i64, "v": 42},
                    {"t": 1760000060000_i64, "v": 68},
                    {"t": 1760000120000_i64, "v": 95}
                ]
            }]
        }
    })
    .to_string();
    let plot_resp = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&plot_body),
    )
    .await;
    assert_eq!(plot_resp.status, 201);
    let plot_id = serde_json::from_str::<Value>(plot_resp.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let html_body = json!({
        "kind": "snapshot",
        "format": "html",
        "title": "Design Token & Motion Swatch",
        "summary": "Untrusted HTML must render inside sandboxed iframe",
        "body": "<!doctype html><html><head><style>:root{color-scheme:light dark}html,body{margin:0;padding:12px;width:100%;box-sizing:border-box;font-family:system-ui,sans-serif;background:transparent;color:#1f2328}@media(prefers-color-scheme:dark){body{color:#e6edf3}}.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(100px,1fr));gap:10px}.card{min-width:0;padding:10px 12px;border:1px solid rgba(128,128,128,.35);border-radius:8px;background:rgba(128,128,128,.08)}.lbl{font-size:11px;opacity:.75}.val{font-weight:600;margin-top:4px;font-variant-numeric:tabular-nums;white-space:nowrap}</style></head><body><div id='snap' class=\"grid\"><div class=\"card\"><div class=\"lbl\">Working</div><div class=\"val\">60 fps</div></div><div class=\"card\"><div class=\"lbl\">API p50</div><div class=\"val\">4.2 ms</div></div><div class=\"card\"><div class=\"lbl\">CLS</div><div class=\"val\">0.000</div></div></div><img src=\"x\" style=\"display:none\" onerror=\"window.__AUX_XSS=2;\"><script>window.__AUX_XSS=1;</script></body></html>"
    })
    .to_string();
    let html_resp = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(&html_body),
    )
    .await;
    assert_eq!(html_resp.status, 201);
    let html_id = serde_json::from_str::<Value>(html_resp.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Seed a blob + Slack message referencing aux://<md_id>, [Plot](aux://<plot_id>), and artifact://<blob_id>.
    let _ = store;
    let blob_resp = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=deeplink.txt",
        &[("content-type", "text/plain")],
        Some("deep link blob payload"),
    )
    .await;
    assert_eq!(blob_resp.status, 201, "blob upload failed: {}", blob_resp.body());
    let blob_id = serde_json::from_str::<Value>(blob_resp.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let post_body = json!({
        "kind": "post",
        "body": {
            "author": "human",
            "channel": "general",
            "text": format!("See latest results in aux://{md_id}! Also [Plot](aux://{plot_id}) and artifact://{blob_id}")
        }
    })
    .to_string();
    let post_resp = raw_http(
        u.addr,
        "POST",
        "/api/node",
        &[("content-type", "application/json")],
        Some(&post_body),
    )
    .await;
    assert_eq!(post_resp.status, 201, "POST /api/node failed: {}", post_resp.body());
    let post_id = serde_json::from_str::<Value>(post_resp.body()).unwrap()["node"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let tag_body = json!({ "node_id": post_id, "add": ["general"] }).to_string();
    let tag_resp = raw_http(
        u.addr,
        "POST",
        "/api/tags/apply",
        &[("content-type", "application/json")],
        Some(&tag_body),
    )
    .await;
    assert_eq!(tag_resp.status, 200, "POST /api/tags/apply failed: {}", tag_resp.body());

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url, md_id, plot_id, html_id, blob_id = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5]
shot_dir = os.environ.get("IMP_AUX_SCREENSHOT_DIR", "")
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
                console_errs = []
                page_errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    rid = seq
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            page_errs.append(msg.get("params"))
                        elif msg.get("method") == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            console_errs.append(msg.get("params"))
                        if msg.get("id") == rid:
                            return msg.get("result", {})
                async def ev(expr):
                    return (await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}))["result"].get("value")

                await call("Page.enable")
                await call("Runtime.enable")
                for _ in range(120):
                    if await ev("Boolean(window.IMP_AUX && document.getElementById('auxToggleBtn'))"):
                        break
                    await asyncio.sleep(0.05)

                # 1. Open collapsible Aux Pane via top-bar button & verify 3 seeded artifacts.
                await ev("document.getElementById('auxToggleBtn').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-aux-card').length >= 3"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen()"), "Aux drawer did not open"
                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'light')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "aux_list_desktop_light.png"), "wb").write(base64.b64decode(shot["data"]))

                # 2. Open versioned Markdown report -> verify v2 shown -> switch dropdown to v1.
                await ev(f"document.querySelector('.w-aux-card[data-artifact-id=\"{md_id}\"]').click()")
                for _ in range(100):
                    if await ev("(document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v2')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-aux-version-select]').value") == "2"
                await ev("""(() => {
                    const sel = document.querySelector('[data-aux-version-select]');
                    sel.value = '1';
                    sel.dispatchEvent(new Event('change', { bubbles: true }));
                })()""")
                for _ in range(100):
                    if await ev("(document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v1')"):
                        break
                    await asyncio.sleep(0.05)

                # 3. Verify plot-json renders <imp-timeseries-chart> SVG.
                await ev(f"window.IMP_AUX.openArtifact('{plot_id}')")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('.w-aux-body imp-timeseries-chart svg'))"):
                        break
                    await asyncio.sleep(0.05)
                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "aux_plot_desktop_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                # 4. Verify HTML renders strictly inside <iframe sandbox=""> with zero XSS execution,
                #    editing a snapshot preserves kind='snapshot' (not 'doc'), and Escape while
                #    confirmOneWay Delete dialog is open closes only the dialog (not the Aux drawer).
                await ev(f"window.IMP_AUX.openArtifact('{html_id}')")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('iframe.w-aux-html-frame'))"):
                        break
                    await asyncio.sleep(0.05)
                sandbox_attr = await ev("document.querySelector('iframe.w-aux-html-frame')?.getAttribute('sandbox')")
                assert sandbox_attr == "allow-same-origin", f"expected sandbox='allow-same-origin' (no allow-scripts), got {sandbox_attr!r}"
                assert await ev("window.__AUX_XSS === undefined"), "sandboxed HTML executed script!"

                # Click New Version -> verify composer kind select preserves 'snapshot'.
                await ev("""(() => {
                    const btn = Array.from(document.querySelectorAll('.w-aux-detail-bar button')).find(b => b.textContent?.includes('New Version'));
                    btn?.click();
                })()""")
                for _ in range(50):
                    if await ev("Boolean(document.querySelector('[data-aux-composer=\"edit\"] select'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-aux-composer=\"edit\"] select')?.value") == "snapshot", "edit composer must preserve snapshot kind"

                # Open Delete confirmOneWay modal -> press Escape -> confirm modal closes, Aux drawer stays open!
                await ev("""(() => {
                    const btn = Array.from(document.querySelectorAll('.w-aux-detail-bar button')).find(b => b.textContent?.trim() === 'Delete');
                    btn?.click();
                })()""")
                for _ in range(50):
                    if await ev("Boolean(document.querySelector('[data-confirm-gate=\"1\"], imp-confirm-gate'))"):
                        break
                    await asyncio.sleep(0.05)
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                for _ in range(40):
                    if not await ev("Boolean(document.querySelector('[data-confirm-gate=\"1\"][open]'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen()"), "Escape on confirmOneWay must not collapse Aux drawer"
                assert not await ev("Boolean(document.querySelector('[data-confirm-gate=\"1\"][open]'))"), "confirmOneWay should close on Escape"

                # Reject invalid openBlob SHA cleanly.
                await ev("window.IMP_AUX.close()")
                await asyncio.sleep(0.25)
                assert not await ev("window.IMP_AUX.isOpen()")
                await ev("window.IMP_AUX.openBlob('not-a-valid-sha')")
                await asyncio.sleep(0.1)
                assert not await ev("window.IMP_AUX.isOpen()"), "invalid SHA must not open Aux blob view"
                await ev(f"window.IMP_AUX.openArtifact('{html_id}')")
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && Boolean(document.querySelector('iframe.w-aux-html-frame'))"):
                        break
                    await asyncio.sleep(0.05)

                # 5. Verify mobile 390x844 + tablet 768x1024 (deviceScaleFactor: 2, mobile: true) + dark theme
                #    have 0 horizontal overflow, inject dark color-scheme into sandboxed HTML srcdoc, and never clip wrapped swatch cards.
                for vw, vh, dpr, mob, tag in [
                    (390, 844, 2, True, "aux_mobile_dark"),
                    (768, 1024, 2, True, "aux_tablet_dark"),
                ]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": dpr, "mobile": mob})
                    await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.25)
                    ov = await ev("document.documentElement.scrollWidth - window.innerWidth")
                    assert ov == 0, f"{tag} aux drawer horizontal overflow: {ov}"
                    swatch_geom = await ev("""(() => {
                      const f = document.querySelector('iframe.w-aux-html-frame');
                      if (!f) return null;
                      const fr = f.getBoundingClientRect();
                      const doc = f.contentDocument;
                      const de = doc?.documentElement;
                      const cards = Array.from(doc?.querySelectorAll('.card') || []).map(c => {
                        const r = c.getBoundingClientRect();
                        return { text: c.innerText.trim(), l: r.left, t: r.top, r: r.right, b: r.bottom, w: r.width, h: r.height };
                      });
                      const overlaps = [];
                      for (let i = 0; i < cards.length; i++) {
                        for (let j = i + 1; j < cards.length; j++) {
                          const a = cards[i], b = cards[j];
                          const ix = Math.min(a.r, b.r) - Math.max(a.l, b.l);
                          const iy = Math.min(a.b, b.b) - Math.max(a.t, b.t);
                          if (ix > 0.5 && iy > 0.5) overlaps.push([a.text, b.text, ix, iy]);
                        }
                      }
                      const outOfBounds = cards.filter(c => c.r > (de?.clientWidth || 0) + 1 || c.b > (de?.clientHeight || 0) + 1);
                      return {
                        fw: fr.width, fh: fr.height,
                        cw: de?.clientWidth || 0, ch: de?.clientHeight || 0,
                        sw: de?.scrollWidth || 0, sh: de?.scrollHeight || 0,
                        cardCount: cards.length, overlaps, outOfBounds,
                        bodyColor: doc?.body ? getComputedStyle(doc.body).color : '',
                      };
                    })()""")
                    assert swatch_geom and swatch_geom["cardCount"] == 3, f"{tag} missing swatch cards: {swatch_geom}"
                    assert not swatch_geom["overlaps"] and not swatch_geom["outOfBounds"], f"{tag} swatch card overlap/clip: {swatch_geom}"
                    assert swatch_geom["sw"] <= swatch_geom["cw"] + 2 and swatch_geom["sh"] <= swatch_geom["ch"] + 2, f"{tag} inner frame scroll clip: {swatch_geom}"
                    if shot_dir:
                        shot = await call("Page.captureScreenshot", {"format": "png"})
                        open(os.path.join(shot_dir, f"{tag}.png"), "wb").write(base64.b64decode(shot["data"]))
                dark_srcdoc = await ev("document.querySelector('iframe.w-aux-html-frame')?.getAttribute('srcdoc') || ''")
                assert 'script-src \'none\'' in dark_srcdoc and 'name="color-scheme" content="dark"' in dark_srcdoc and "color:CanvasText" in dark_srcdoc, f"missing CSP or dark color-scheme fallback in aux html srcdoc: {dark_srcdoc[:350]}"
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.1)
                light_srcdoc = await ev("document.querySelector('iframe.w-aux-html-frame')?.getAttribute('srcdoc') || ''")
                assert 'data-imp-aux-theme="dark"' not in light_srcdoc, f"stale dark style remained on light theme toggle: {light_srcdoc[:300]}"
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.1)

                await ev("document.querySelector('[data-aux-close]')?.click()")
                await asyncio.sleep(0.25)
                assert not await ev("window.IMP_AUX.isOpen()"), "Aux drawer did not collapse"

                # 6. Verify feed deep-link chips (`aux://`, `[label](aux://)`, `artifact://`) open Aux Drawer
                #    across real pointer clicks, thread root (mdHtmlCache hit), and channel-switch re-renders.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": url + "?window=Channels"})
                for _ in range(120):
                    ready = await ev(f"""(() => {{
                        const btn = document.querySelector('[data-aux-ref="{md_id}"]');
                        const bar = document.querySelector('.imp-topbar, .w-bar, [data-win-tabs]');
                        return Boolean(btn && bar && btn.getBoundingClientRect().height > 0);
                    }})()""")
                    if ready:
                        break
                    await asyncio.sleep(0.08)
                await asyncio.sleep(0.15)

                async def real_click_selector(sel):
                    rect = await ev(f"""(async () => {{
                        const el = document.querySelector({json.dumps(sel)});
                        if (!el) return null;
                        el.scrollIntoView({{ block: 'center', inline: 'center' }});
                        const raf = () => new Promise(r => requestAnimationFrame(r));
                        await raf();
                        let prev = el.getBoundingClientRect();
                        for (let i = 0; i < 8; i++) {{
                            await raf();
                            const cur = el.getBoundingClientRect();
                            if (cur.width > 0 && cur.height > 0 &&
                                Math.abs(cur.left - prev.left) < 0.5 &&
                                Math.abs(cur.top - prev.top) < 0.5) {{
                                prev = cur;
                                break;
                            }}
                            prev = cur;
                        }}
                        const x = prev.left + prev.width / 2;
                        const y = prev.top + prev.height / 2;
                        const hit = document.elementFromPoint(x, y);
                        return {{ x, y, hitMatches: Boolean(hit && (hit === el || el.contains(hit))) }};
                    }})()""")
                    assert rect and rect["hitMatches"], f"hit-test failed for {sel}: {rect}"
                    await call("Input.dispatchMouseEvent", {
                        "type": "mouseMoved", "x": rect["x"], "y": rect["y"]
                    })
                    for typ in ("mousePressed", "mouseReleased"):
                        await call("Input.dispatchMouseEvent", {
                            "type": typ, "x": rect["x"], "y": rect["y"], "button": "left", "clickCount": 1
                        })

                await real_click_selector(f'[data-aux-ref="{md_id}"]')
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && (document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v2')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen() && (document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v2')"), "aux:// real mouse click did not open Aux drawer to Scorecard v2"

                # Close Aux drawer, open the post's thread (renders root via mdHtmlCache), and click [data-aux-ref] in thread root.
                await ev("document.querySelector('[data-aux-close]')?.click()")
                await asyncio.sleep(0.25)
                assert not await ev("window.IMP_AUX.isOpen()")
                await ev("""(() => {
                    const post = document.querySelector('.imp-feed-item');
                    post?.querySelector('.imp-row-trigger')?.click() || post?.click();
                })()""")
                for _ in range(80):
                    if await ev(f"Boolean(document.querySelector('[data-root-post] [data-aux-ref=\"{md_id}\"]'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev(f"Boolean(document.querySelector('[data-root-post] [data-aux-ref=\"{md_id}\"]'))"), "thread root did not render aux:// chip"
                await real_click_selector(f'[data-root-post] [data-aux-ref="{md_id}"]')
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && (document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v2')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen() && (document.querySelector('.w-aux-body')?.innerText || '').includes('Scorecard v2')"), "thread root aux:// chip (mdHtmlCache hit) did not open Aux drawer"

                # Close Aux, switch away from #general and back to force mdHtmlCache-hit feed rebuild, then click [label](aux://) and artifact://.
                await ev("document.querySelector('[data-aux-close]')?.click()")
                await asyncio.sleep(0.25)
                await ev("""(() => {
                    const ch = Array.from(document.querySelectorAll('[data-channel-list] imp-row')).find(el => (el.textContent || '').includes('all'));
                    ch?.click();
                })()""")
                await asyncio.sleep(0.15)
                await ev("""(() => {
                    const ch = Array.from(document.querySelectorAll('[data-channel-list] imp-row')).find(el => (el.textContent || '').includes('general'));
                    ch?.click();
                })()""")
                for _ in range(80):
                    if await ev(f"Boolean(document.querySelector('.imp-feed-item [data-aux-ref=\"{plot_id}\"]'))"):
                        break
                    await asyncio.sleep(0.05)
                await real_click_selector(f'.imp-feed-item [data-aux-ref="{plot_id}"]')
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && Boolean(document.querySelector('.w-aux-drawer svg, .w-aux-drawer .imp-ts-chart'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen()"), "cached [label](aux://) chip click did not open Aux drawer"

                await ev("document.querySelector('[data-aux-close]')?.click()")
                await asyncio.sleep(0.25)
                await real_click_selector(f'.imp-feed-item [data-blob-ref="{blob_id}"]')
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && Boolean(document.querySelector('.w-aux-link-chip'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_AUX.isOpen() && Boolean(document.querySelector('.w-aux-link-chip'))"), "cached artifact:// chip click did not open Aux drawer blob view"

                # 6. Verify Aux Drawer starts cleanly below global header (0px overlap) and renders
                #    100% opaque (alpha === 1, opacity === 1) across Channels deep-link + desktop/tablet/mobile + light/dark.
                async def assert_aux_drawer_geometry_and_opacity(label):
                    res = await ev("""(() => {
                        const hdr = document.querySelector('.app > header, header');
                        const backdrop = document.querySelector('.w-aux-backdrop');
                        const drawer = document.querySelector('.w-aux-drawer');
                        const inlineRoot = document.querySelector('.w-aux-inline[data-aux-root="drawer"]');
                        if (!hdr || !backdrop || !drawer || !inlineRoot) {
                            return { ok: false, reason: 'missing elements', hasHdr: !!hdr, hasBackdrop: !!backdrop, hasDrawer: !!drawer, hasInline: !!inlineRoot };
                        }
                        const hr = hdr.getBoundingClientRect();
                        const dr = drawer.getBoundingClientRect();
                        const alphaOf = (colorStr) => {
                            const c = document.createElement('canvas');
                            c.width = 1; c.height = 1;
                            const ctx = c.getContext('2d');
                            ctx.clearRect(0, 0, 1, 1);
                            ctx.fillStyle = 'rgba(0, 0, 0, 0)';
                            ctx.fillStyle = colorStr;
                            ctx.fillRect(0, 0, 1, 1);
                            return ctx.getImageData(0, 0, 1, 1).data[3];
                        };
                        const bcs = getComputedStyle(backdrop);
                        const dcs = getComputedStyle(drawer);
                        const ics = getComputedStyle(inlineRoot);
                        return {
                            ok: true,
                            hdrBottom: hr.bottom,
                            drawerTop: dr.top,
                            drawerWidth: dr.width,
                            drawerHeight: dr.height,
                            backdropOpacity: parseFloat(bcs.opacity),
                            drawerOpacity: parseFloat(dcs.opacity),
                            inlineOpacity: parseFloat(ics.opacity),
                            drawerBg: dcs.backgroundColor,
                            inlineBg: ics.backgroundColor,
                            drawerAlphaByte: alphaOf(dcs.backgroundColor),
                            inlineAlphaByte: alphaOf(ics.backgroundColor),
                            overflowX: document.documentElement.scrollWidth - window.innerWidth,
                        };
                    })()""")
                    assert res and res.get("ok"), f"[{label}] missing Aux drawer elements: {res}"
                    assert res["drawerWidth"] > 0 and res["drawerHeight"] > 0, f"[{label}] empty Aux drawer rect: {res}"
                    assert res["drawerTop"] >= res["hdrBottom"], f"[{label}] Aux drawer overlaps header: drawerTop={res['drawerTop']} < hdrBottom={res['hdrBottom']}"
                    assert res["backdropOpacity"] == 1.0, f"[{label}] Aux backdrop opacity < 1: {res}"
                    assert res["drawerOpacity"] == 1.0, f"[{label}] Aux drawer opacity < 1: {res}"
                    assert res["inlineOpacity"] == 1.0, f"[{label}] Aux inline root opacity < 1: {res}"
                    assert res["drawerAlphaByte"] == 255, f"[{label}] Aux drawer background not 100% opaque: {res}"
                    assert res["inlineAlphaByte"] == 255, f"[{label}] Aux inline root background not 100% opaque: {res}"
                    assert res["overflowX"] <= 0, f"[{label}] horizontal overflow: {res}"

                await ev("document.querySelector('[data-aux-close]')?.click()")
                await asyncio.sleep(0.25)
                await real_click_selector(f'.imp-feed-item [data-aux-ref="{md_id}"]')
                for _ in range(100):
                    if await ev("window.IMP_AUX.isOpen() && Boolean(document.querySelector('.w-aux-drawer .w-aux-inline'))"):
                        break
                    await asyncio.sleep(0.01)
                # Check immediately (even during open transition) and after settling across all viewports and themes.
                await assert_aux_drawer_geometry_and_opacity("channels_deeplink_immediate")
                await asyncio.sleep(0.25)
                for vp_name, vp_w, vp_h, is_mob in [
                    ("desktop", 1440, 900, False),
                    ("tablet", 768, 1024, False),
                    ("mobile", 390, 844, True),
                ]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": vp_w,
                        "height": vp_h,
                        "deviceScaleFactor": 2 if is_mob else 1,
                        "mobile": is_mob,
                    })
                    await asyncio.sleep(0.1)
                    for theme in ("dark", "light"):
                        await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                        await asyncio.sleep(0.08)
                        await assert_aux_drawer_geometry_and_opacity(f"{vp_name}_{theme}")
                await call("Emulation.clearDeviceMetricsOverride")
                await ev("document.documentElement.setAttribute('data-theme', 'dark')")

                assert not console_errs, f"console errors: {console_errs}"
                assert not page_errs, f"page errors: {page_errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url, &md_id, &plot_id, &html_id, &blob_id]).await {
        assert!(
            out.status.success(),
            "Chrome CDP aux_pane test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn http_commit_and_artifacts_reject_reserved_store_principal_with_403() {
    let (u, _db, store) =
        Ui::start_seeded("http_store_principal_guard.db", |_, _| {}, |c| c).await;

    // 1. `POST /api/commit` claiming reserved `"store"` (or spoofing another principal) returns 403.
    for payload in [
        json!({
            "ops": [{
                "PutNode": {
                    "id": "state:swarm:pwn",
                    "tags": ["state"],
                    "owner": "store",
                    "body": { "pwn": true }
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "agent:mallory",
                    "tags": ["agent", "role:owner"],
                    "owner": "store",
                    "body": { "display_name": "mallory" }
                }
            }]
        }),
        json!({
            "ops": [{
                "EmitEvent": {
                    "kind": "audit.forged",
                    "actor": "store",
                    "target": "*",
                    "payload": {}
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "spoofed-node",
                    "tags": ["note"],
                    "owner": "agent:victim",
                    "body": { "title": "spoof" }
                }
            }]
        }),
        json!({
            "ops": [{
                "PutNode": {
                    "id": "spoofed-human",
                    "tags": ["note"],
                    "owner": "human:other",
                    "body": { "title": "spoof" }
                }
            }]
        }),
    ] {
        let body = payload.to_string();
        let resp = raw_http(
            u.addr,
            "POST",
            "/api/commit",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
        assert_eq!(resp.status, 403, "payload={body} resp={}", resp.body());
    }
    assert!(store.node_get("state:swarm:pwn").unwrap().is_none());
    assert!(store.node_get("agent:mallory").unwrap().is_none());
    assert!(store.node_get("spoofed-node").unwrap().is_none());
    assert!(store.node_get("spoofed-human").unwrap().is_none());

    // Legitimate UI commit binds to `human:owner`.
    let ok_commit = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("content-type", "application/json")],
        Some(
            &json!({"ops": [{"PutNode": {"id": "legit-note", "tags": ["note"], "body": {"ok": true}}}]})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(ok_commit.status, 200, "legit commit failed: {}", ok_commit.body());
    assert_eq!(store.node_get("legit-note").unwrap().unwrap().owner, "human:owner");

    // 2. `POST /api/artifacts` and `PATCH /api/artifacts/{id}` claiming `author: "store"` return 403.
    let bad_art = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(
            &json!({
                "kind": "doc",
                "title": "Forged",
                "summary": "Should be rejected",
                "body": "nope",
                "author": "store"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(bad_art.status, 403, "expected 403 for author=store, got {}", bad_art.body());

    let good_art = raw_http(
        u.addr,
        "POST",
        "/api/artifacts",
        &[("content-type", "application/json")],
        Some(
            &json!({
                "kind": "doc",
                "title": "Valid",
                "summary": "Created as human:owner",
                "body": "hello",
                "author": "worker1"
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(good_art.status, 201, "good artifact failed: {}", good_art.body());
    let art_id = serde_json::from_str::<Value>(good_art.body()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(store.node_get(&art_id).unwrap().unwrap().owner, "human:owner");

    let bad_patch = raw_http(
        u.addr,
        "PATCH",
        &format!("/api/artifacts/{art_id}"),
        &[("content-type", "application/json")],
        Some(&json!({"summary": "forged", "author": "store", "expected_version": 1}).to_string()),
    )
    .await;
    assert_eq!(bad_patch.status, 403, "expected 403 on PATCH author=store: {}", bad_patch.body());

    u.end().await;
}

#[tokio::test]
async fn blobs_persist_to_disk_without_sqlite_tables_and_migrate_legacy_rows() {
    use base64::engine::general_purpose::STANDARD as B64;
    use base64::Engine as _;
    use impromptu_services::blobs::{
        blob_node_id, blob_rel_path, sha256_hex, LegacyUiBlob, LegacyUiBlobB64, BLOB_REF_TAG,
    };
    use impromptu_store::human_caller;

    let legacy_b64_bytes = b"legacy-b64-image-bytes".to_vec();
    let legacy_b64_id = sha256_hex(&legacy_b64_bytes);
    let legacy_bin_bytes = b"legacy-raw-bin-bytes".to_vec();
    let legacy_bin_id = sha256_hex(&legacy_bin_bytes);

    let (u, db, store) = Ui::start_seeded(
        "aux_blobs_disk.db",
        |s, _| {
            let caller = human_caller();
            s.table_put(
                &caller,
                &LegacyUiBlobB64 {
                    id: legacy_b64_id.clone(),
                    mime_type: "image/png".into(),
                    filename: "old.png".into(),
                    data_b64: B64.encode(&legacy_b64_bytes),
                    size_bytes: legacy_b64_bytes.len() as i64,
                    created_ms: 1_700_000_000_001,
                },
                None,
                true,
            )
            .unwrap();
            s.table_put(
                &caller,
                &LegacyUiBlob {
                    id: legacy_bin_id.clone(),
                    mime_type: "application/octet-stream".into(),
                    filename: "old.bin".into(),
                    data: legacy_bin_bytes.clone(),
                    size_bytes: legacy_bin_bytes.len() as i64,
                    created_ms: 1_700_000_000_002,
                },
                None,
                true,
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    let state_dir = db.parent().expect("db has parent state_dir");

    // 1. Startup automatically exported legacy `ui_blobs*` rows to `<state_dir>/blobs/<sha256>` +
    //    `blob_ref` pointer nodes and cleared legacy inline rows.
    assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
    assert!(store.try_table_list::<LegacyUiBlob>().unwrap().is_empty());
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&legacy_b64_id))).unwrap(),
        legacy_b64_bytes
    );
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&legacy_bin_id))).unwrap(),
        legacy_bin_bytes
    );
    let leg_node = store.node_get(&blob_node_id(&legacy_b64_id)).unwrap().unwrap();
    assert!(leg_node.tags.iter().any(|t| t == BLOB_REF_TAG));
    assert_eq!(leg_node.body["path"], blob_rel_path(&legacy_b64_id));

    let get_leg = raw_http(u.addr, "GET", &format!("/api/blobs/{legacy_b64_id}"), &[], None).await;
    assert_eq!(get_leg.status, 200);
    assert_eq!(get_leg.bytes.as_slice(), legacy_b64_bytes.as_slice());

    // 2. Fresh `POST /api/blobs` persists strictly to `<state_dir>/blobs/<sha256>` + `blob_ref`
    //    pointer node without writing any `ui_blobs*` SQLite rows.
    let fresh_payload = "fresh-disk-backed-blob-payload";
    let fresh_id = sha256_hex(fresh_payload.as_bytes());
    let up = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=fresh.txt",
        &[("content-type", "text/plain")],
        Some(fresh_payload),
    )
    .await;
    assert_eq!(up.status, 201, "upload failed: {}", up.body());
    assert_eq!(
        std::fs::read(state_dir.join(blob_rel_path(&fresh_id))).unwrap(),
        fresh_payload.as_bytes()
    );
    assert!(store.try_table_list::<LegacyUiBlobB64>().unwrap().is_empty());
    assert!(store.try_table_list::<LegacyUiBlob>().unwrap().is_empty());
    let fresh_node = store.node_get(&blob_node_id(&fresh_id)).unwrap().unwrap();
    assert_eq!(fresh_node.body["path"], blob_rel_path(&fresh_id));

    let get_fresh = raw_http(u.addr, "GET", &format!("/api/blobs/{fresh_id}"), &[], None).await;
    assert_eq!(get_fresh.status, 200);
    assert_eq!(get_fresh.bytes.as_slice(), fresh_payload.as_bytes());

    // 3. `GET /api/state` must NOT leak internal `blob_ref` (`blob:*`) pointer nodes.
    let state_resp = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state_resp.status, 200);
    let state_json: Value = serde_json::from_str(state_resp.body()).unwrap();
    let state_nodes = state_json["nodes"].as_array().expect("state.nodes array");
    assert!(
        !state_nodes.iter().any(|n| {
            n["id"].as_str().is_some_and(|id| id.starts_with("blob:"))
                || n["tags"]
                    .as_array()
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some("blob_ref")))
        }),
        "GET /api/state leaked blob_ref pointer node: {state_nodes:?}"
    );

    u.end().await;
}
