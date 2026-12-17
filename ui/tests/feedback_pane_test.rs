//! Per-pane bug-icon feedback button, pane-cropped screenshot, and widget/plugin context tests.

use crate::common::*;
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn per_pane_bug_icon_scoped_capture_and_plugin_context_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let plugin_dir = dir.path().join("ops_plug");
    std::fs::create_dir_all(plugin_dir.join("assets")).unwrap();
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        "name = \"ops_plug\"\nversion = \"0.1.0\"\n[[widgets]]\nkind = \"ops-card\"\ntitle = \"Ops Card\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .unwrap();
    std::fs::write(
        plugin_dir.join("assets/card.js"),
        "window.TMUX_WIDGETS['ops_plug:ops-card'] = (body) => { body.innerHTML = '<div style=\"padding:16px;background:#1e3a8a;color:#fff;font-weight:700\">Ops Telemetry Pane</div>'; };\n",
    )
    .unwrap();

    let out_log = dir.path().join("feedback_runs.jsonl");
    let saved_dir = dir.path().join("saved_pngs");
    std::fs::create_dir_all(&saved_dir).unwrap();
    let sink = dir.path().join("sink.sh");
    std::fs::write(
        &sink,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\npayload=\"$(cat)\"\nfor tok in $(printf '%s' \"$payload\" | tr '\",[]' '   '); do\n  case \"$tok\" in *.png) [ -f \"$tok\" ] && cp -f \"$tok\" '{}/' ;; esac\ndone\nprintf '%s\\n' \"$payload\" >> '{}'\nprintf '{{\"ok\":true}}'\n",
            saved_dir.display(),
            out_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&sink, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[plugins]\npaths = [{:?}]\n[plugins.ops_plug]\nallow = [\"widgets\", \"layouts\"]\n[ui]\ndeveloper_mode = false\n[ui.feedback]\nscript = {:?}\n",
            plugin_dir.display().to_string(),
            sink.display().to_string(),
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_pane_cdp.db", {
        let cfg_p = cfg_p.clone();
        let plugin_dir = plugin_dir.clone();
        move |mut c| {
            c.plugin_roots = vec![plugin_dir];
            c.with_config_path(&cfg_p)
        }
    })
    .await;

    // 1. Verify HTTP POST /api/feedback formats pane + plugin context cleanly.
    let post_resp = u
        .req(
            "POST",
            "/api/feedback",
            Some(
                &json!({
                    "title": "HTTP pane context",
                    "body": "Pane check",
                    "context": {
                        "scope": "pane",
                        "url": "/",
                        "window": "main",
                        "pane": {
                            "pane_id": "p2",
                            "widget": "ops_plug:ops-card",
                            "title": "Ops Card",
                            "plugin_id": "ops_plug"
                        }
                    }
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(post_resp["ok"], json!(true));
    let mut lines0 = String::new();
    for _ in 0..100 {
        if let Ok(s) = std::fs::read_to_string(&out_log) {
            if !s.trim().is_empty() {
                lines0 = s;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let rec0: Value = serde_json::from_str(lines0.lines().next().unwrap()).unwrap();
    assert_eq!(rec0["context"]["pane"]["plugin_id"], json!("ops_plug"));
    assert!(rec0["text"].as_str().unwrap().contains("pane=p2"));
    assert!(rec0["text"].as_str().unwrap().contains("widget=ops_plug:ops-card"));
    assert!(rec0["text"].as_str().unwrap().contains("plugin=ops_plug"));

    let py = r#"
import asyncio, json, os, struct, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
out_log = sys.argv[2]
saved_dir = sys.argv[3]

def png_dims(path):
    with open(path, "rb") as f:
        data = f.read(24)
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"bad png header: {data[:8]!r}"
    return struct.unpack(">II", data[16:24])

swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,860", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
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
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")

                # Wait for UI + plugin widget registration, then split window with the plugin widget.
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ imp: Boolean(window.IMP), fb: Boolean(window.IMP_FEEDBACK), wid: Boolean(window.TMUX_WIDGETS?.['ops_plug:ops-card']), wkeys: Object.keys(window.TMUX_WIDGETS || {}), pluginWidgets: window.IMP?.state?.()?.plugin_widgets || null, panes: document.querySelectorAll('#stage .pane[data-pane-id]').length }))()",
                        "returnByValue": True,
                    })
                    rv = r["result"]["value"]
                    if rv["imp"] and rv["fb"] and rv["wid"] and rv["panes"] >= 1:
                        break
                    await asyncio.sleep(0.15)
                assert rv["imp"] and rv["fb"] and rv["wid"] and rv["panes"] >= 1, f"Not ready: {rv} errs={errs}"

                # Switch to Projects (default chrome='pane') to verify inline per-pane header bug icons.
                await call("Runtime.evaluate", {
                    "expression": "[...document.querySelectorAll('header .w-win-tab')].find(t => t.textContent.trim() === 'Projects')?.click()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.25)
                await call("Runtime.evaluate", {
                    "expression": "window.IMP.runCmd({ cmd: 'split-window', dir: 'vertical', pane_kind: 'ops_plug:ops-card', pane_title: 'Ops Card' })",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r2 = await call("Runtime.evaluate", {
                        "expression": "(() => { const p = document.querySelector('#stage .pane[data-pane-kind=\"ops_plug:ops-card\"]'); const fbBtn = p?.querySelector('.pane-hdr [data-action=\"pane-feedback\"]'); const hdr = p?.querySelector('.pane-hdr'); if (!p || !fbBtn || !hdr) return null; const pr = p.getBoundingClientRect(); const br = fbBtn.getBoundingClientRect(); const hr = hdr.getBoundingClientRect(); return { id: p.dataset.paneId, pw: pr.width, ph: pr.height, bw: br.width, bh: br.height, bRight: br.right, hRight: hr.right, overflow: hdr.scrollWidth > hdr.clientWidth + 1, topFbBtns: document.querySelectorAll('header [data-feedback-btn=\"1\"]').length, fabCount: document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length, inlineBugBtns: document.querySelectorAll('#stage .pane-hdr > .pane-fb-btn, #stage .pane-hdr .imp-pane-dec-actions [data-pane-feedback=\"1\"]').length, moreCount: document.querySelectorAll('#stage .pane-hdr [data-action=\"pane-more\"]').length, fbIconCount: document.querySelectorAll('#stage .pane-hdr .pane-hdr-actions [data-action=\"pane-feedback\"]').length, paneCount: document.querySelectorAll('#stage .pane[data-pane-id]').length }; })()",
                        "returnByValue": True,
                    })
                    if r2["result"]["value"] and r2["result"]["value"]["pw"] > 100:
                        break
                    await asyncio.sleep(0.15)
                v2 = r2["result"]["value"]
                assert v2 and v2["paneCount"] >= 2 and v2["inlineBugBtns"] == 0 and v2["moreCount"] == 0 and v2["fbIconCount"] == v2["paneCount"], v2
                assert v2["topFbBtns"] == 1 and v2["fabCount"] == 0 and v2["bw"] >= 16 and v2["bh"] >= 16, v2
                assert v2["bRight"] <= v2["hRight"] + 2 and not v2["overflow"], v2

                # Check mobile viewport (390x844) layout keeps switcher overflow trigger >=44px without overflow.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                mob = (await call("Runtime.evaluate", {
                    "expression": "(() => { const more = document.querySelector('#stage .pane-switcher [data-action=\"pane-switcher-more\"]'); const sw = document.querySelector('#stage .pane-switcher'); const mr = more?.getBoundingClientRect(); const sr = sw?.getBoundingClientRect(); return { hasMore: Boolean(more), mw: mr?.width || 0, mh: mr?.height || 0, fits: Boolean(mr && sr && mr.right <= sr.right + 2), overflow: Boolean(sw && sw.scrollWidth > sw.clientWidth + 2) }; })()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob["hasMore"] and mob["mw"] >= 44 and mob["mh"] >= 44 and mob["fits"] and not mob["overflow"], mob

                # Restore desktop viewport (1280x860) and trigger pane-scoped feedback directly via inline Feedback icon while developer_mode = false.
                await call("Emulation.clearDeviceMetricsOverride")
                await asyncio.sleep(0.25)
                pane_rect = (await call("Runtime.evaluate", {
                    "expression": "(() => { const p = document.querySelector('#stage .pane[data-pane-kind=\"ops_plug:ops-card\"]'); const r = p.getBoundingClientRect(); const fb = p.querySelector('.pane-hdr [data-action=\"pane-feedback\"]'); fb.click(); return { w: r.width, h: r.height, id: p.dataset.paneId }; })()",
                    "returnByValue": True,
                }))["result"]["value"]

                for _ in range(35):
                    st_modal = (await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '', badge: document.querySelector('[data-fb-pane-badge=\"1\"]')?.textContent || '', badgeHidden: document.querySelector('[data-fb-pane-badge=\"1\"]')?.hasAttribute('hidden') }))()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st_modal["open"] and st_modal["cap"] == "Retake Pane":
                        break
                    await asyncio.sleep(0.15)
                assert st_modal["open"] and st_modal["cap"] == "Retake Pane" and not st_modal["badgeHidden"], st_modal
                assert "Ops Card" in st_modal["badge"] and "ops_plug" in st_modal["badge"], st_modal
                assert "(ops_plug)" not in st_modal["badge"], st_modal

                # [P1] Trigger a #stage re-render and verify the keyed pane DOM node is preserved/reconciled, then click Retake Pane.
                await call("Runtime.evaluate", {
                    "expression": "(() => { window.__oldPane = document.querySelector('#stage .pane[data-pane-kind=\"ops_plug:ops-card\"]'); window.dispatchEvent(new Event('resize')); return window.IMP.runCmd({ cmd: 'select-pane', target: window.__oldPane.dataset.paneId }); })()",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                await asyncio.sleep(0.15)
                preserved = (await call("Runtime.evaluate", {
                    "expression": "Boolean(window.__oldPane && window.__oldPane.isConnected && document.querySelector('#stage .pane[data-pane-kind=\"ops_plug:ops-card\"]') === window.__oldPane)",
                    "returnByValue": True,
                }))["result"]["value"]
                assert preserved, "Expected keyed #stage re-render to preserve original pane DOM node"
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-capture=\"1\"]').click()"})
                for _ in range(30):
                    retake_canv = (await call("Runtime.evaluate", {
                        "expression": "(() => { const cap = document.querySelector('[data-fb-capture=\"1\"]')?.textContent || ''; const c = document.querySelector('[data-fb-canvas=\"1\"]'); return (cap === 'Retake Pane' && c) ? { w: c.width, natW: Number(c.dataset.fbNaturalW || 0), natH: Number(c.dataset.fbNaturalH || 0) } : null; })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if retake_canv and retake_canv["natW"] > 100:
                        break
                    await asyncio.sleep(0.15)
                assert retake_canv and retake_canv["natW"] < 1800, f"Retake Pane after re-render must stay pane-cropped, got {retake_canv}"
                canv = retake_canv

                # [P2] Check 390px mobile modal header containment so badge truncates cleanly without squeezing close button.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.2)
                mob_hdr = (await call("Runtime.evaluate", {
                    "expression": "(() => { const hdr = document.querySelector('.w-fb-hdr'); const title = hdr?.querySelector('.w-fb-hdr-title'); const closeBtn = hdr?.querySelector('[data-fb-close=\"1\"]'); const hr = hdr?.getBoundingClientRect(); const tr = title?.getBoundingClientRect(); const cr = closeBtn?.getBoundingClientRect(); return { ok: Boolean(hdr && title && closeBtn), hScroll: hdr?.scrollWidth || 0, hClient: hdr?.clientWidth || 0, trRight: tr?.right || 0, crLeft: cr?.left || 0, crW: cr?.width || 0, hrRight: hr?.right || 0 }; })()",
                    "returnByValue": True,
                }))["result"]["value"]
                assert mob_hdr["ok"] and mob_hdr["crW"] >= 20 and mob_hdr["trRight"] <= mob_hdr["crLeft"] + 2 and mob_hdr["crLeft"] + mob_hdr["crW"] <= mob_hdr["hrRight"] + 2 and mob_hdr["hScroll"] <= mob_hdr["hClient"] + 2, mob_hdr
                await call("Emulation.clearDeviceMetricsOverride")
                await asyncio.sleep(0.2)

                pane_ratio = pane_rect["w"] / pane_rect["h"]
                shot_ratio = canv["natW"] / canv["natH"]
                assert abs(pane_ratio - shot_ratio) < 0.12, f"Aspect mismatch: pane={pane_ratio:.3f} shot={shot_ratio:.3f} ({canv}, {pane_rect})"

                # Submit pane feedback and verify JSON + cropped PNG attachment on disk.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); const b = document.querySelector('[data-fb-body=\"1\"]'); t.value = 'Pane bug report'; t.dispatchEvent(new Event('input', {bubbles:true})); b.value = 'Clipped label in pane'; b.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                    "returnByValue": True,
                })
                for _ in range(35):
                    if not (await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.isOpen()", "returnByValue": True}))["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                for _ in range(25):
                    with open(out_log) as f:
                        lines = [ln.strip() for ln in f if ln.strip()]
                    if len(lines) >= 2:
                        break
                    await asyncio.sleep(0.15)
                assert len(lines) >= 2, lines
                pane_payload = json.loads(lines[1])
                assert pane_payload["context"]["scope"] == "pane", pane_payload["context"]
                assert pane_payload["context"]["pane"]["pane_id"] == pane_rect["id"], pane_payload["context"]
                assert pane_payload["context"]["pane"]["widget"] == "ops_plug:ops-card", pane_payload["context"]
                assert pane_payload["context"]["pane"]["plugin_id"] == "ops_plug", pane_payload["context"]
                assert len(pane_payload["attachment_paths"]) == 1, pane_payload
                assert "pane-screenshot.png" in pane_payload["attachment_paths"][0], pane_payload
                pw, ph = png_dims(os.path.join(saved_dir, os.path.basename(pane_payload["attachment_paths"][0])))
                assert pw == canv["natW"] and ph == canv["natH"] and pw < 1800, (pw, ph, canv)

                # Enable developer_mode and open via top-right Feedback button -> must reset to general full-viewport feedback.
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.setDevMode(true); document.querySelector('header [data-feedback-btn=\"1\"]').click();", "returnByValue": True})
                for _ in range(35):
                    st_fab = (await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '', badgeHidden: document.querySelector('[data-fb-pane-badge=\"1\"]')?.hasAttribute('hidden') }))()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st_fab["open"] and st_fab["cap"] == "Retake Viewport":
                        break
                    await asyncio.sleep(0.15)
                assert st_fab["open"] and st_fab["cap"] == "Retake Viewport" and st_fab["badgeHidden"], st_fab
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                for _ in range(30):
                    fab_canv = (await call("Runtime.evaluate", {
                        "expression": "(() => { const c = document.querySelector('[data-fb-canvas=\"1\"]'); return c ? Number(c.dataset.fbNaturalW || 0) : 0; })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if fab_canv >= 2000:
                        break
                    await asyncio.sleep(0.15)
                assert fab_canv >= 2000, f"Floating FAB must capture full viewport, got natW={fab_canv}"
                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); t.value = 'General viewport note'; t.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    with open(out_log) as f:
                        lines = [ln.strip() for ln in f if ln.strip()]
                    if len(lines) >= 3:
                        break
                    await asyncio.sleep(0.15)
                assert len(lines) >= 3, lines
                gen_payload = json.loads(lines[2])
                assert gen_payload["context"].get("scope") == "viewport" and "pane" not in gen_payload["context"], gen_payload["context"]
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    let out_log_s = out_log.display().to_string();
    let saved_dir_s = saved_dir.display().to_string();
    let Some(out) = run_cdp_python_script(py, &[&url, &out_log_s, &saved_dir_s]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP per-pane feedback test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    u.end().await;
}

#[tokio::test]
async fn slack_desktop_and_mobile_per_panel_bug_icon_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let out_log = dir.path().join("slack_feedback_runs.jsonl");
    let sink = dir.path().join("sink.sh");
    std::fs::write(
        &sink,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\npayload=\"$(cat)\"\nprintf '%s\\n' \"$payload\" >> '{}'\nprintf '{{\"ok\":true}}'\n",
            out_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&sink, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = false\n[ui.feedback]\nscript = {:?}\n",
            sink.display().to_string(),
        ),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_slack_cdp.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    u.req("POST", "/api/tags", Some(r#"{"tag":"design"}"#), 200).await;
    let p_root = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Slack panel root","author":"alice"}}"#),
            201,
        )
        .await;
    let root_id = p_root["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{root_id}","add":["design"]}}"#)),
        200,
    )
    .await;
    let p_rep = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r#"{{"kind":"post","body":{{"text":"Slack thread reply","author":"worker1","reply_to":"{root_id}"}},"edges":["node:{root_id}"]}}"#
            )),
            201,
        )
        .await;
    let rep_id = p_rep["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{rep_id}","dst":"node:{root_id}","tags":["replies_to"]}}"#
        )),
        201,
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
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
out_log = sys.argv[2]

swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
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
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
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
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")

                async def check_visible_bugs():
                    return (await call("Runtime.evaluate", {
                        "expression": """(() => Array.from(document.querySelectorAll('#stage .pane[data-pane-id]')).map(p => {
                            const visible = Array.from(p.querySelectorAll('[data-pane-feedback="1"]')).filter(b => {
                                const cs = getComputedStyle(b);
                                const r = b.getBoundingClientRect();
                                return cs.display !== 'none' && cs.visibility !== 'hidden' && r.width >= 16 && r.height >= 16;
                            });
                            const btn = visible[0] || null;
                            const br = btn?.getBoundingClientRect();
                            const pr = p.getBoundingClientRect();
                            const hit = br ? document.elementFromPoint(br.left + br.width / 2, br.top + br.height / 2) : null;
                            return {
                                id: p.dataset.paneId,
                                kind: p.dataset.paneKind,
                                visibleCount: visible.length,
                                bw: br ? Math.round(br.width) : 0,
                                bh: br ? Math.round(br.height) : 0,
                                fitsPane: Boolean(br && br.left >= pr.left - 1 && br.right <= pr.right + 1 && br.right <= window.innerWidth + 1),
                                clickable: Boolean(hit && btn && (hit === btn || btn.contains(hit))),
                            };
                        }))()""",
                        "returnByValue": True,
                    }))["result"]["value"]

                for _ in range(50):
                    st = (await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_FEEDBACK && document.querySelectorAll('#stage .pane[data-pane-kind=\"channels\"]').length)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st:
                        break
                    await asyncio.sleep(0.15)
                assert st, "Slack workspace did not initialize"

                # 1. Desktop 1440x900 and narrow 1024x768 Slack (channels.tmux uses declarative chrome: 'none'):
                #    zero per-pane .pane-hdr clutter or duplicate inline bug icons, while topbar Feedback and
                #    window-bar Layouts -> Send feedback on pane remain clickable without overflow.
                for vw, vh in [(1440, 900), (1024, 768)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2, "mobile": False})
                    await asyncio.sleep(0.25)
                    inline_bugs = await check_visible_bugs()
                    assert len(inline_bugs) == 3 and all(x["visibleCount"] == 0 for x in inline_bugs), (vw, inline_bugs)
                    hdr_ok = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-id]')).map(p => {
                                const hdr = p.querySelector('.pane-hdr');
                                return {
                                    kind: p.dataset.paneKind,
                                    chrome: p.dataset.chrome,
                                    surface: p.dataset.surface || '',
                                    hdrH: hdr ? hdr.getBoundingClientRect().height : 0,
                                };
                            });
                            const topFb = document.querySelector('header [data-feedback-btn="1"]');
                            const tr = topFb?.getBoundingClientRect();
                            const layoutsBtn = document.querySelector('[data-action="layouts-menu"]');
                            layoutsBtn?.click();
                            const menuFb = document.querySelector('.imp-menu-item[data-action="bar-pane-feedback"]');
                            const hasMenuFb = Boolean(menuFb && !menuFb.closest('[hidden]'));
                            layoutsBtn?.click();
                            return {
                                windowChrome: document.querySelector('#stage')?.dataset.windowChrome,
                                panes,
                                topFbFits: Boolean(tr && tr.width >= 24 && tr.height >= 24 && tr.right <= window.innerWidth + 1),
                                hasMenuFb,
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert hdr_ok["windowChrome"] == "none" and hdr_ok["topFbFits"] and hdr_ok["hasMenuFb"], (vw, hdr_ok)
                    assert len(hdr_ok["panes"]) == 3 and all(x["chrome"] == "none" and x["hdrH"] == 0 for x in hdr_ok["panes"]), (vw, hdr_ok)

                # 2. Mobile 390x844 and tablet 768x900 (is-slack-mobile-nav): zero duplicate inline .w-slack-fb-btn;
                #    single topbar mobile-feedback button handles pane-scoped feedback across channels, channel-feed, and thread.
                async def check_topbar_fb():
                    return (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const b = document.querySelector('header button[data-action="mobile-feedback"]');
                            const r = b?.getBoundingClientRect();
                            return {
                                exists: Boolean(b),
                                bw: r ? Math.round(r.width) : 0,
                                bh: r ? Math.round(r.height) : 0,
                                fits: Boolean(r && r.right <= window.innerWidth + 1 && r.width > 0 && r.height > 0),
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]

                await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 900, "deviceScaleFactor": 2, "mobile": False})
                await asyncio.sleep(0.25)
                tab_feed = await check_visible_bugs()
                tab_top = await check_topbar_fb()
                assert len(tab_feed) == 1 and tab_feed[0]["kind"] == "channel-feed" and tab_feed[0]["visibleCount"] == 0, tab_feed
                assert tab_top["exists"] and tab_top["fits"] and tab_top["bw"] >= 44 and tab_top["bh"] >= 44, tab_top

                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.3)
                mob_feed = await check_visible_bugs()
                mob_top = await check_topbar_fb()
                assert len(mob_feed) == 1 and mob_feed[0]["kind"] == "channel-feed" and mob_feed[0]["visibleCount"] == 0, mob_feed
                assert mob_top["exists"] and mob_top["fits"] and mob_top["bw"] >= 40 and mob_top["bh"] >= 44, mob_top

                # Navigate to Channels — still 0 duplicate inline bugs.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"channel-nav-channels\"]').click()"})
                for _ in range(30):
                    cur = await check_visible_bugs()
                    if cur and cur[0]["kind"] == "channels":
                        break
                    await asyncio.sleep(0.15)
                assert cur and cur[0]["kind"] == "channels" and cur[0]["visibleCount"] == 0, cur

                # Select #design -> open thread -> click single topbar feedback button and verify full-viewport submission.
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]').click()"})
                for _ in range(30):
                    cur2 = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || ''",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if cur2 == "design":
                        break
                    await asyncio.sleep(0.15)
                assert cur2 == "design"
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channel-feed\"] .imp-feed-reply-btn').click()"})
                for _ in range(30):
                    mob_th = await check_visible_bugs()
                    if mob_th and mob_th[0]["kind"] == "thread":
                        break
                    await asyncio.sleep(0.15)
                assert mob_th and mob_th[0]["kind"] == "thread" and mob_th[0]["visibleCount"] == 0, mob_th

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('header button[data-action=\"mobile-feedback\"]')?.click()",
                })
                for _ in range(30):
                    modal = (await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '' }))()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if modal["open"] and modal["cap"] == "Retake Viewport":
                        break
                    await asyncio.sleep(0.15)
                assert modal["open"] and modal["cap"] == "Retake Viewport", modal
                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); t.value = 'Mobile Slack thread bug'; t.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                })
                for _ in range(30):
                    if os.path.exists(out_log) and open(out_log).read().strip():
                        break
                    await asyncio.sleep(0.15)
                rec = json.loads(open(out_log).read().splitlines()[0])
                assert rec["context"]["scope"] == "viewport" and rec["title"] == "Mobile Slack thread bug", rec
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    let out_log_s = out_log.display().to_string();
    let Some(out) = run_cdp_python_script(py, &[&url, &out_log_s]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP Slack per-pane feedback test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    u.end().await;
}

#[tokio::test]
async fn settings_developer_mode_parity_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_p = dir.path().join("config.toml");
    std::fs::write(&cfg_p, "[ui]\ndeveloper_mode = true\n").unwrap();

    let u = Ui::start_cfg("settings_devmode_parity.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let py = r####"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
chrome = next((p for p in [shutil.which("google-chrome"), shutil.which("chromium"), "/usr/bin/google-chrome"] if p and os.path.exists(p)), None)
if not chrome:
    sys.exit(77)

with tempfile.TemporaryDirectory() as prof:
    p = subprocess.Popen(
        [chrome, "--headless=new", "--no-sandbox", "--disable-gpu", "--remote-debugging-port=0",
         f"--user-data-dir={prof}", "--window-size=1280,900", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(50):
            dp = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(dp):
                lines = open(dp).read().splitlines()
                if lines and lines[0].isdigit():
                    port = int(lines[0])
                    break
            time.sleep(0.1)
        assert port
        ws_url = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())[0]["webSocketDebuggerUrl"]

        async def run():
            async with websockets.connect(ws_url, max_size=10_000_000) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Page.navigate", {"url": url})
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_FEEDBACK && document.getElementById('settingsBtn') && document.querySelector('header [data-feedback-btn=\"1\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "UI failed to boot"

                # Clear localStorage override so initial state strictly comes from config/state.feedback
                await call("Runtime.evaluate", {"expression": "localStorage.removeItem('impromptu.devMode'); window.__preReload = true;"})
                await call("Page.reload", {"ignoreCache": True})
                # Wait for full boot (after reload, including #stage .pane + settingsBtn + IMP_BAR), then open Settings while localStorage('impromptu.devMode') === null
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(!window.__preReload && window.IMP && window.IMP_FEEDBACK && typeof window.IMP_OPEN_SETTINGS === 'function' && window.IMP_BAR?.activateWindow && window.IMP.state()?.feedback?.developer_mode === true && document.querySelector('#stage .pane') && document.getElementById('settingsBtn'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "feedback.developer_mode did not hydrate"

                # Open Settings while localStorage('impromptu.devMode') === null
                await call("Runtime.evaluate", {"expression": "window.IMP_OPEN_SETTINGS()", "awaitPromise": True, "returnByValue": True})
                for _ in range(60):
                    snap = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const top = document.querySelector('[data-settings-devmode="1"]');
                            const cfg = document.querySelector('[data-config-field="ui.developer_mode"]');
                            const fabCount = document.querySelectorAll('[data-fb-fab="1"], .imp-fb-fab.is-floating').length;
                            const hdrFb = document.querySelector('header [data-feedback-btn="1"]');
                            return {
                                ready: Boolean(top && cfg && hdrFb),
                                ls: localStorage.getItem('impromptu.devMode'),
                                topChecked: top ? top.checked : null,
                                cfgChecked: cfg ? cfg.checked : null,
                                fabCount,
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if snap["ready"] and snap["topChecked"] and snap["cfgChecked"]:
                        break
                    await asyncio.sleep(0.15)
                assert snap["ready"] and snap["ls"] is None and snap["topChecked"] is True and snap["cfgChecked"] is True and snap["fabCount"] == 0, f"Cold Settings DevMode parity failed: {snap}"

                # External setDevMode(false) while Settings is open must immediately uncheck both checkboxes with zero localStorage shadow drift and zero duplicate Open feedback trigger.
                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.setDevMode(false)"})
                await asyncio.sleep(0.15)
                after = (await call("Runtime.evaluate", {
                    "expression": "({ topChecked: document.querySelector('[data-settings-devmode=\"1\"]')?.checked, cfgChecked: document.querySelector('[data-config-field=\"ui.developer_mode\"]')?.checked, lsAfterToggle: localStorage.getItem('impromptu.devMode'), dupOpenFb: Boolean(document.querySelector('[data-action=\"open-feedback\"]')), fabCount: document.querySelectorAll('[data-fb-fab=\"1\"], .imp-fb-fab.is-floating').length, hdrFbW: document.querySelector('header [data-feedback-btn=\"1\"]')?.getBoundingClientRect().width ?? 0 })",
                    "returnByValue": True,
                }))["result"]["value"]
                assert after["topChecked"] is False and after["cfgChecked"] is False and after["lsAfterToggle"] is None and after["dupOpenFb"] is False and after["fabCount"] == 0 and after["hdrFbW"] > 20, f"Live imp-dev-mode-change sync failed: {after}"
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"####;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP settings_developer_mode_parity failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn feedback_triage_displays_sent_and_failed_hook_status_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let script_p = dir.path().join("hook_status.sh");
    std::fs::write(
        &script_p,
        "#!/usr/bin/env bash\nPAYLOAD=\"$(cat)\"\nif grep -q 'FAIL_HOOK' <<<\"$PAYLOAD\"; then echo 'boom' >&2; exit 7; fi\nprintf '{\"ok\":true}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&script_p, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!("[ui]\ndeveloper_mode = true\n[ui.feedback]\nscript = {:?}\n", script_p),
    )
    .unwrap();

    let u = Ui::start_cfg("feedback_triage_hook_status.db", {
        let cfg_p = cfg_p.clone();
        move |c| c.with_config_path(&cfg_p)
    })
    .await;

    let sent_resp = u
        .req("POST", "/api/feedback", Some(&json!({"title": "OK_HOOK report"}).to_string()), 200)
        .await;
    let fail_resp = u
        .req("POST", "/api/feedback", Some(&json!({"title": "FAIL_HOOK report"}).to_string()), 200)
        .await;
    let sent_id = sent_resp["id"].as_str().unwrap().to_string();
    let fail_id = fail_resp["id"].as_str().unwrap().to_string();

    for _ in 0..100 {
        let list = u.req("GET", "/api/feedback?limit=10", None, 200).await;
        let items = list["items"].as_array().unwrap();
        let s_done = items.iter().any(|i| i["id"] == sent_id && i["hook"]["status"] == "sent");
        let f_done = items.iter().any(|i| i["id"] == fail_id && i["hook"]["status"] == "failed");
        if s_done && f_done {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let py = r####"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url, sent_id, fail_id = sys.argv[1], sys.argv[2], sys.argv[3]
chrome = next((p for p in [shutil.which("google-chrome"), shutil.which("chromium"), "/usr/bin/google-chrome"] if p and os.path.exists(p)), None)
if not chrome:
    sys.exit(77)

with tempfile.TemporaryDirectory() as prof:
    p = subprocess.Popen(
        [chrome, "--headless=new", "--no-sandbox", "--disable-gpu", "--remote-debugging-port=0",
         f"--user-data-dir={prof}", "--window-size=1280,900", "about:blank"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(50):
            dp = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(dp):
                lines = open(dp).read().splitlines()
                if lines and lines[0].isdigit():
                    port = int(lines[0])
                    break
            time.sleep(0.1)
        assert port
        ws_url = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())[0]["webSocketDebuggerUrl"]

        async def run():
            async with websockets.connect(ws_url, max_size=10_000_000) as ws:
                seq = 0
                errs = []
                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cid = seq
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Page.navigate", {"url": url})
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(window.IMP && window.IMP_FEEDBACK?.openTriage)",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.openTriage()"})
                for _ in range(40):
                    ready = (await call("Runtime.evaluate", {
                        "expression": f"Boolean(document.querySelector('[data-fb-triage-item=\"{sent_id}\"]') && document.querySelector('[data-fb-triage-item=\"{fail_id}\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.15)
                assert ready

                await call("Runtime.evaluate", {"expression": f"document.querySelector('[data-fb-triage-item=\"{sent_id}\"]').click()"})
                await asyncio.sleep(0.1)
                sent_text = (await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-fb-triage-detail=\"{sent_id}\"]')?.textContent || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "Sent" in sent_text and "Executed" not in sent_text, sent_text

                await call("Runtime.evaluate", {"expression": f"document.querySelector('[data-fb-triage-item=\"{fail_id}\"]').click()"})
                await asyncio.sleep(0.1)
                fail_text = (await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-fb-triage-detail=\"{fail_id}\"]')?.textContent || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert "Failed" in fail_text and "boom" in fail_text and "Executed" not in fail_text, fail_text
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"####;
    let url = format!("http://{}/", u.addr);
    let sent_s = sent_id.clone();
    let fail_s = fail_id.clone();
    if let Some(out) = run_cdp_python_script(py, &[&url, &sent_s, &fail_s]).await {
        assert!(
            out.status.success(),
            "Chrome CDP triage hook status test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn agents_bar_pane_feedback_crops_to_active_pane_only_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let out_log = dir.path().join("agents_feedback_runs.jsonl");
    let saved_dir = dir.path().join("saved_pngs");
    std::fs::create_dir_all(&saved_dir).unwrap();
    let sink = dir.path().join("sink.sh");
    std::fs::write(
        &sink,
        format!(
            "#!/usr/bin/env bash\nset -euo pipefail\npayload=\"$(cat)\"\nfor tok in $(printf '%s' \"$payload\" | tr '\",[]' '   '); do\n  case \"$tok\" in *.png) [ -f \"$tok\" ] && cp -f \"$tok\" '{}/' ;; esac\ndone\nprintf '%s\\n' \"$payload\" >> '{}'\nprintf '{{\"ok\":true}}'\n",
            saved_dir.display(),
            out_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&sink, std::fs::Permissions::from_mode(0o755)).unwrap();

    let cfg_p = dir.path().join("config.toml");
    std::fs::write(
        &cfg_p,
        format!(
            "[ui]\ndeveloper_mode = false\n[ui.feedback]\nscript = {:?}\n",
            sink.display().to_string(),
        ),
    )
    .unwrap();

    let u = Ui::start_seeded(
        "feedback_agents_pane_cdp.db",
        |store, _| {
            upsert_agent(
                store,
                "alpha",
                "worker",
                None,
                Some(json!({"model": "test-m"})),
                None,
            );
        },
        {
            let cfg_p = cfg_p.clone();
            move |c| c.with_config_path(&cfg_p)
        },
    )
    .await;

    u.req(
        "POST",
        "/api/windows/activate",
        Some(r#"{"id":"preset:agents"}"#),
        200,
    )
    .await;

    let py = r#"
import asyncio, json, os, struct, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
out_log = sys.argv[2]
saved_dir = sys.argv[3]

def png_dims(path):
    with open(path, "rb") as f:
        data = f.read(24)
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"bad png header: {data[:8]!r}"
    return struct.unpack(">II", data[16:24])

swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)
with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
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
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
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
                        if msg.get("id") == cid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Runtime.enable")
                await call("Page.enable")

                for _ in range(50):
                    ag = (await call("Runtime.evaluate", {
                        "expression": "(() => { const p1 = document.querySelector('#stage .pane[data-pane-kind=\"agent-manager\"]'); const p2 = document.querySelector('#stage .pane[data-pane-kind=\"agent-detail\"]'); return (window.IMP && window.IMP_FEEDBACK && p1 && p2) ? { p2Id: p2.dataset.paneId, w: p2.getBoundingClientRect().width, h: p2.getBoundingClientRect().height, sig: p2.querySelector('[data-dec-toolbar-sig]')?.getAttribute('data-dec-toolbar-sig') || '' } : null; })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ag and ag["w"] > 100:
                        break
                    await asyncio.sleep(0.15)
                assert ag and ag["w"] < 1400, f"Agents split panes did not mount: {ag}"
                assert not any(ord(ch) < 32 for ch in ag["sig"]), f"Control chars in data-dec-toolbar-sig: {ag['sig']!r}"

                # Click Agent Detail pane, immediately trigger window-pane-actions -> Send feedback on pane.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const p2 = document.querySelector('#stage .pane[data-pane-kind=\"agent-detail\"]'); p2.click(); document.querySelector('[data-action=\"window-pane-actions\"]')?.click(); })()",
                    "returnByValue": True,
                })
                await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('.imp-menu-item[data-action=\"bar-pane-feedback\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(40):
                    st_ag = (await call("Runtime.evaluate", {
                        "expression": "(() => ({ open: window.IMP_FEEDBACK.isOpen(), cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '', badge: document.querySelector('[data-fb-pane-badge=\"1\"]')?.textContent || '' }))()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if st_ag["open"] and st_ag["cap"] == "Retake Pane":
                        break
                    await asyncio.sleep(0.15)
                assert st_ag["open"] and st_ag["cap"] == "Retake Pane" and "agent-detail" in st_ag["badge"], st_ag

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                for _ in range(30):
                    ag_canv = (await call("Runtime.evaluate", {
                        "expression": "(() => { const c = document.querySelector('[data-fb-canvas=\"1\"]'); return c ? { natW: Number(c.dataset.fbNaturalW || 0), natH: Number(c.dataset.fbNaturalH || 0) } : null; })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ag_canv and ag_canv["natW"] > 100:
                        break
                    await asyncio.sleep(0.15)
                assert ag_canv and ag_canv["natW"] < 2000, f"Agents pane feedback must crop to Agent Detail pane only, got {ag_canv}"
                ag_ratio = ag["w"] / ag["h"]
                ag_shot_ratio = ag_canv["natW"] / ag_canv["natH"]
                assert abs(ag_ratio - ag_shot_ratio) < 0.12, f"Agents pane aspect mismatch: pane={ag_ratio:.3f} shot={ag_shot_ratio:.3f}"

                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); t.value = 'Agents pane note'; t.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                    "returnByValue": True,
                })
                lines = []
                for _ in range(25):
                    if os.path.exists(out_log):
                        with open(out_log) as f:
                            lines = [ln.strip() for ln in f if ln.strip()]
                    if len(lines) >= 1:
                        break
                    await asyncio.sleep(0.15)
                assert len(lines) >= 1, lines
                ag_payload = json.loads(lines[0])
                assert ag_payload["context"]["scope"] == "pane" and ag_payload["context"]["pane"]["pane_id"] == ag["p2Id"], ag_payload["context"]
                assert len(ag_payload["attachment_paths"]) == 1 and "pane-screenshot.png" in ag_payload["attachment_paths"][0], ag_payload
                apw, aph = png_dims(os.path.join(saved_dir, os.path.basename(ag_payload["attachment_paths"][0])))
                assert apw == ag_canv["natW"] and aph == ag_canv["natH"] and apw < 2000, (apw, aph, ag_canv)

                # At 1920x2092 DPR 2: verify closing full-viewport feedback never leaks the stale
                # viewport screenshot into pane feedback, sibling panes and .w-fb-popup-veil are
                # excluded, and upgraded custom elements + content-visibility:auto content render.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1920, "height": 2092, "deviceScaleFactor": 2, "mobile": False,
                })
                await asyncio.sleep(0.25)
                probe_meta = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        if (!customElements.get('imp-fb-probe')) {
                            customElements.define('imp-fb-probe', class extends HTMLElement {});
                        }
                        const p1 = document.querySelector('#stage .pane[data-pane-kind="agent-manager"]');
                        const p2 = document.querySelector('#stage .pane[data-pane-kind="agent-detail"]');
                        const sib = document.createElement('div');
                        sib.id = 'fb-sib-sentinel';
                        sib.style.cssText = 'position:absolute;inset:0;background:rgb(255,0,255);z-index:5;pointer-events:none;';
                        if (getComputedStyle(p1).position === 'static') p1.style.position = 'relative';
                        p1.appendChild(sib);
                        const body2 = p2.querySelector('.pane-body') || p2;
                        const ce = document.createElement('imp-fb-probe');
                        ce.id = 'fb-ce-sentinel';
                        ce.style.cssText = 'display:block;width:160px;height:120px;background:rgb(0,200,80);flex-shrink:0;';
                        const cv = document.createElement('div');
                        cv.id = 'fb-cv-sentinel';
                        cv.style.cssText = 'display:block;width:160px;height:120px;content-visibility:auto;contain-intrinsic-size:160px 120px;flex-shrink:0;';
                        const cvInner = document.createElement('div');
                        cvInner.style.cssText = 'width:160px;height:120px;background:rgb(0,180,220);';
                        cv.appendChild(cvInner);
                        body2.prepend(cv);
                        body2.prepend(ce);
                        const r = p2.getBoundingClientRect();
                        return { p2Id: p2.dataset.paneId, w: r.width, h: r.height };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.open()"})
                for _ in range(50):
                    vp_cap = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent || ''",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if vp_cap == "Retake Viewport":
                        break
                    await asyncio.sleep(0.1)
                assert vp_cap == "Retake Viewport", vp_cap
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]').click()"})
                vp_nat_w = 0
                for _ in range(20):
                    vp_nat_w = (await call("Runtime.evaluate", {
                        "expression": "Number(document.querySelector('[data-fb-canvas=\"1\"]')?.dataset.fbNaturalW || 0)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if vp_nat_w > 0:
                        break
                    await asyncio.sleep(0.05)
                assert vp_nat_w > 3000, f"Expected full-viewport capture width at 1920x2092 DPR2, got {vp_nat_w}"

                await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.close()"})
                await asyncio.sleep(0.25)

                # Add a .w-fb-popup-veil overlay to prove popup-hosted feedback veils are stripped.
                imm = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const veil = document.createElement('div');
                        veil.id = 'fb-popup-veil-sentinel';
                        veil.className = 'w-fb-popup-veil';
                        veil.style.cssText = 'position:fixed;inset:0;background:rgb(255,0,0);z-index:290;pointer-events:none;';
                        document.body.appendChild(veil);
                        const p2 = document.querySelector('#stage .pane[data-pane-kind="agent-detail"]');
                        window.IMP_FEEDBACK.open({
                            targetEl: p2,
                            pane: { pane_id: p2.dataset.paneId, widget: 'agent-detail', title: 'Agent Detail' },
                        });
                        document.querySelector('[data-fb-shot-toggle="1"]')?.click();
                        return {
                            cap: document.querySelector('[data-fb-capture="1"]')?.textContent || '',
                            hasRemove: Boolean(document.querySelector('[data-fb-clear-shot="1"]')),
                            hasCanvas: Boolean(document.querySelector('[data-fb-canvas="1"]')),
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert imm["cap"] == "Capturing\u2026" and not imm["hasRemove"] and not imm["hasCanvas"], (
                    f"Stale viewport screenshot leaked into pane feedback before capture settled: {imm}"
                )

                for _ in range(50):
                    p2_cap = (await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-fb-capture=\"1\"]')?.textContent || ''",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if p2_cap == "Retake Pane":
                        break
                    await asyncio.sleep(0.1)
                assert p2_cap == "Retake Pane", p2_cap
                px_stats = (await call("Runtime.evaluate", {
                    "awaitPromise": True,
                    "expression": """(async () => {
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const c = document.querySelector('[data-fb-canvas="1"]');
                        if (!c) return null;
                        const ctx = c.getContext('2d');
                        const d = ctx.getImageData(0, 0, c.width, c.height).data;
                        let magenta = 0, red = 0, green = 0, cyan = 0;
                        for (let i = 0; i < d.length; i += 16) {
                            const r = d[i], g = d[i+1], b = d[i+2];
                            if (r > 220 && g < 35 && b > 220) magenta++;
                            if (r > 220 && g < 35 && b < 35) red++;
                            if (r < 35 && g > 165 && b > 45 && b < 115) green++;
                            if (r < 35 && g > 145 && b > 185) cyan++;
                        }
                        document.getElementById('fb-popup-veil-sentinel')?.remove();
                        document.getElementById('fb-sib-sentinel')?.remove();
                        document.getElementById('fb-ce-sentinel')?.remove();
                        document.getElementById('fb-cv-sentinel')?.remove();
                        return {
                            natW: Number(c.dataset.fbNaturalW || 0),
                            natH: Number(c.dataset.fbNaturalH || 0),
                            magenta, red, green, cyan,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert px_stats and 0 < px_stats["natW"] < vp_nat_w - 400, (px_stats, vp_nat_w)
                assert abs((probe_meta["w"] / probe_meta["h"]) - (px_stats["natW"] / px_stats["natH"])) < 0.05, (probe_meta, px_stats)
                assert px_stats["magenta"] == 0, f"Sibling pane bled into pane screenshot: {px_stats}"
                assert px_stats["red"] == 0, f".w-fb-popup-veil was not stripped from pane screenshot: {px_stats}"
                assert px_stats["green"] > 20, f"Upgraded custom element hidden by :not(:defined): {px_stats}"
                assert px_stats["cyan"] > 20, f"content-visibility:auto content skipped in pane screenshot: {px_stats}"

                # Missing, detached (empty pane_id), and hidden pane targets must fail closed
                # (no screenshot attached) instead of falling back to a full-viewport screenshot.
                for label, open_js in [
                    ("detached", "window.IMP_FEEDBACK.open({ targetEl: document.createElement('div'), pane: { pane_id: '', widget: 'agent-detail' } })"),
                    ("hidden", "(() => { const h = document.createElement('div'); h.id = 'fb-hidden-pane'; h.style.display = 'none'; document.body.appendChild(h); window.IMP_FEEDBACK.open({ targetEl: h, pane: { pane_id: 'fb-hidden-pane', widget: 'agent-detail' } }); })()"),
                    ("missing", "window.IMP_FEEDBACK.open({ targetEl: null, pane: { pane_id: 'nonexistent-pane', widget: 'agent-detail' } })"),
                ]:
                    await call("Runtime.evaluate", {"expression": "window.IMP_FEEDBACK.close()"})
                    await asyncio.sleep(0.25)
                    await call("Runtime.evaluate", {"expression": open_js})
                    st_miss = None
                    for _ in range(40):
                        st_miss = (await call("Runtime.evaluate", {
                            "expression": "({ cap: document.querySelector('[data-fb-capture=\"1\"]')?.textContent || '', hasRemove: Boolean(document.querySelector('[data-fb-clear-shot=\"1\"]')) })",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if st_miss["cap"] and st_miss["cap"] != "Capturing\u2026":
                            break
                        await asyncio.sleep(0.1)
                    await call("Runtime.evaluate", {"expression": "document.querySelector('[data-fb-shot-toggle=\"1\"]')?.click(); document.getElementById('fb-hidden-pane')?.remove();"})
                    has_canvas = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-fb-canvas=\"1\"]'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert st_miss["cap"] == "Capture Pane" and not st_miss["hasRemove"] and not has_canvas, (
                        f"Pane target {label!r} fell back to viewport capture: {st_miss}, has_canvas={has_canvas}"
                    )

                await call("Runtime.evaluate", {
                    "expression": "(() => { const t = document.querySelector('[data-fb-title=\"1\"]'); t.value = 'Missing pane note'; t.dispatchEvent(new Event('input', {bubbles:true})); document.querySelector('[data-fb-submit=\"1\"]').click(); })()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    with open(out_log) as f:
                        lines = [ln.strip() for ln in f if ln.strip()]
                    if len(lines) >= 2:
                        break
                    await asyncio.sleep(0.15)
                assert len(lines) >= 2, lines
                miss_payload = json.loads(lines[1])
                assert miss_payload["context"]["scope"] == "pane" and miss_payload["attachment_paths"] == [], miss_payload
                assert not errs, f"JS exceptions: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    let out_log_s = out_log.display().to_string();
    let saved_dir_s = saved_dir.display().to_string();
    let Some(out) = run_cdp_python_script(py, &[&url, &out_log_s, &saved_dir_s]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Chrome CDP Agents bar pane feedback test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    u.end().await;
}
