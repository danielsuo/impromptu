//! Integration & Chrome CDP tests for Track #21 (`CL-21B`):
//! - SSE `resync` frames on large `?since` gaps & future cursors
//! - Store-scoped `send_dedupe` idempotency on `POST /api/reply` (`201` -> `200 deduped` / `409`)
//! - `POST /api/presence` & `GET /api/presence` lease aggregation + `plugins/cron` compatibility
//! - Real 2-tab Chrome CDP `SharedWorker` SSE mux (`sse_connections == 1` across 2 tabs!) + fallback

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
mod store_common;

use impromptu_cron::PresenceState;
use impromptu_store::{CommitOp, NodeQuery};
use serde_json::{json, Value};
use store_common::common::*;

#[tokio::test]
async fn sse_resync_frames_send_dedupe_and_presence_cron_interop() {
    let u = Ui::start_seeded("sse_mux_api.db", |_, _| {}, |c| c).await;
    let store = u.store.clone();

    // 1. Seed a thread root for send_dedupe tests.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("dedupe_root_1".into()),
                tags: vec!["post".into()],
                owner: "human:owner".into(),
                body: json!({ "author": "human", "text": "Dedupe root" }),
            }],
        )
        .unwrap();

    // 2. First POST /api/reply with send_dedupe -> 201 Created, deduped: false.
    let req1 = json!({
        "thread_id": "dedupe_root_1",
        "body": "Idempotent reply payload",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r1 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&req1),
    )
    .await;
    assert_eq!(r1.status, 201, "first reply failed: {}", r1.body());
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["deduped"], false);
    let msg_id_1 = j1["message"]["id"].as_str().unwrap().to_string();

    // 3. Replay with identical send_dedupe + payload -> 200 OK, deduped: true, same message id,
    //    and strictly 1 message node persisted in Store.
    let r2 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&req1),
    )
    .await;
    assert_eq!(r2.status, 200, "deduped replay should return 200: {}", r2.body());
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["deduped"], true);
    assert_eq!(j2["message"]["id"], msg_id_1);

    let msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(100),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(msg_count, 1, "replayed send_dedupe must not duplicate message nodes");

    // 4. Reusing the same send_dedupe key with a different body or thread_id -> 409 Conflict!
    let mismatch_body = json!({
        "thread_id": "dedupe_root_1",
        "body": "DIFFERENT payload reusing same key",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r_conflict_1 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&mismatch_body),
    )
    .await;
    assert_eq!(r_conflict_1.status, 409, "mismatched body must return 409");

    let mismatch_thread = json!({
        "thread_id": "other_thread_99",
        "body": "Idempotent reply payload",
        "send_dedupe": "req-abc-001"
    })
    .to_string();
    let r_conflict_2 = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(&mismatch_thread),
    )
    .await;
    assert_eq!(r_conflict_2.status, 409, "mismatched thread_id must return 409");

    // 4b. Concurrent double-submit regression: two simultaneous identical POST /api/reply
    //     calls with the same send_dedupe key must serialize -> one 201, one 200 deduped:true,
    //     identical message.id, and strictly 1 new message node persisted in Store!
    let concurrent_req = json!({
        "thread_id": "dedupe_root_1",
        "body": "Concurrent double-click payload",
        "send_dedupe": "req-concurrent-002"
    })
    .to_string();
    let (rc1, rc2) = tokio::join!(
        raw_http(
            u.addr,
            "POST",
            "/api/reply",
            &[("content-type", "application/json")],
            Some(&concurrent_req),
        ),
        raw_http(
            u.addr,
            "POST",
            "/api/reply",
            &[("content-type", "application/json")],
            Some(&concurrent_req),
        ),
    );
    let mut statuses = [rc1.status, rc2.status];
    statuses.sort();
    assert_eq!(
        statuses,
        [200, 201],
        "expected one 201 + one 200 deduped for concurrent double-submit: {:?} / {:?}",
        rc1.body(),
        rc2.body()
    );
    let jc1: Value = serde_json::from_str(rc1.body()).unwrap();
    let jc2: Value = serde_json::from_str(rc2.body()).unwrap();
    assert_eq!(jc1["message"]["id"], jc2["message"]["id"]);
    assert_ne!(jc1["deduped"], jc2["deduped"]);
    let msg_count_after_concurrent = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(100),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(
        msg_count_after_concurrent, 2,
        "concurrent double-submit must only create 1 additional message node"
    );

    // 5. SSE resync frame: connect with ?since far ahead of head_seq -> receives `event: resync`!
    let mut sse_ahead = SseConn::connect_with_headers(u.addr, "/api/events?since=999999", &[])
        .await
        .unwrap();
    sse_ahead
        .until(
            3,
            |b| b.contains("event: resync") && b.contains("\"cursor_ahead\""),
            "expected resync frame for cursor_ahead",
        )
        .await;
    drop(sse_ahead);

    // 6. SSE resync frame on large missed gap (> 200 events): emit 205 lightweight events,
    //    then reconnect with ?since=1 -> server emits `event: resync` (`gap_exceeded`)!
    let ops: Vec<CommitOp> = (0..205)
        .map(|i| CommitOp::EmitEvent {
            kind: "bench.ping".into(),
            actor: "human:owner".into(),
            target: format!("node:ping_{i}"),
            payload: json!({"i": i}),
        })
        .collect();
    store.commit(&[], &ops).unwrap();
    let mut sse_gap = SseConn::connect_with_headers(u.addr, "/api/events?since=1", &[])
        .await
        .unwrap();
    sse_gap
        .until(
            3,
            |b| b.contains("event: resync") && b.contains("\"gap_exceeded\""),
            "expected resync frame for gap_exceeded",
        )
        .await;
    drop(sse_gap);

    // 7. POST /api/presence & GET /api/presence + direct `impromptu_cron::PresenceState` compat.
    let p1 = raw_http(
        u.addr,
        "POST",
        "/api/presence",
        &[("content-type", "application/json")],
        Some(r#"{"client_id":"tab-alpha","active":true,"visible":true,"tab_count":1,"reason":"focus"}"#),
    )
    .await;
    assert_eq!(p1.status, 200, "presence post failed: {}", p1.body());
    let pj1: Value = serde_json::from_str(p1.body()).unwrap();
    assert_eq!(pj1["active"], true);
    assert_eq!(pj1["active_clients"], 1);

    let p2 = raw_http(
        u.addr,
        "POST",
        "/api/presence",
        &[("content-type", "application/json")],
        Some(r#"{"client_id":"tab-beta","active":true,"visible":true,"tab_count":1,"reason":"connect"}"#),
    )
    .await;
    assert_eq!(p2.status, 200);
    let pj2: Value = serde_json::from_str(p2.body()).unwrap();
    assert_eq!(pj2["active_clients"], 2);

    // Verify plugins/cron `PresenceState::update_from_signal` accepts the exact signal shape!
    let mut cron_presence = PresenceState::default();
    let cron_signal = json!({
        "kind": "presence",
        "active": pj2["active"],
        "active_clients": pj2["active_clients"],
        "last_seen_ms": pj2["last_seen_ms"],
        "ts_ms": pj2["last_seen_ms"],
    });
    assert!(cron_presence.update_from_signal(&cron_signal, pj2["last_seen_ms"].as_u64().unwrap()));
    assert!(cron_presence.active);
    assert_eq!(cron_presence.active_clients, 2);

    // Closing both tabs transitions presence back to idle (`active: false, active_clients: 0`).
    for cid in ["tab-alpha", "tab-beta"] {
        let body = json!({"client_id": cid, "active": false, "visible": false, "tab_count": 0, "reason": "pagehide"}).to_string();
        let r = raw_http(
            u.addr,
            "POST",
            "/api/presence",
            &[("content-type", "application/json")],
            Some(&body),
        )
        .await;
        assert_eq!(r.status, 200);
    }
    let g_idle = raw_http(u.addr, "GET", "/api/presence", &[], None).await;
    assert_eq!(g_idle.status, 200);
    let gj: Value = serde_json::from_str(g_idle.body()).unwrap();
    assert_eq!(gj["active"], false);
    assert_eq!(gj["active_clients"], 0);
    // Verify idle `last_seen_ms` remains anchored to the last active viewer timestamp (does not advance while idle).
    let idle_ts_1 = gj["last_seen_ms"].as_u64().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let g_idle_2 = raw_http(u.addr, "GET", "/api/presence", &[], None).await;
    let gj_2: Value = serde_json::from_str(g_idle_2.body()).unwrap();
    assert_eq!(
        gj_2["last_seen_ms"].as_u64().unwrap(),
        idle_ts_1,
        "idle last_seen_ms must not advance when no active clients are present"
    );

    // 8. Static /sse_mux_worker.js and /core/sse_mux/index.js endpoints serve JS cleanly.
    let w_js = raw_http(u.addr, "GET", "/sse_mux_worker.js", &[], None).await;
    assert_eq!(w_js.status, 200);
    assert!(w_js.body().contains("EventSource"));
    let m_js = raw_http(u.addr, "GET", "/core/sse_mux/index.js", &[], None).await;
    assert_eq!(m_js.status, 200);
    assert!(m_js.body().contains("openMuxEventSource"));

    u.end().await;
}

#[tokio::test]
async fn shared_worker_two_tab_sse_mux_direct_fallback_and_presence_cdp() {
    let u = Ui::start_seeded("sse_mux_cdp.db", |_, _| {}, |c| c).await;

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
shot_dir = os.environ.get("IMP_SSE_SCREENSHOT_DIR", "")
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
        base_http = ws_url.replace("ws://", "http://").split("/devtools/")[0]

        def get_pages():
            return [t for t in json.loads(urllib.request.urlopen(base_http + "/json/list").read()) if t.get("type") == "page"]

        async def cdp_session(page_ws_url):
            ws = await websockets.connect(page_ws_url, max_size=16 * 1024 * 1024)
            seq = [0]
            errs = []
            async def call(method, params=None):
                seq[0] += 1
                rid = seq[0]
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
            return ws, call, ev, errs

        async def run():
            # 1. Connect Tab 1 and wait for SharedWorker SSE mux to connect.
            pages = get_pages()
            ws1, call1, ev1, errs1 = await cdp_session(pages[0]["webSocketDebuggerUrl"])
            for _ in range(120):
                st = await ev1("window.IMP_SSE_MUX || null")
                if st and st.get("connected") and st.get("mode") == "shared-worker":
                    break
                await asyncio.sleep(0.05)
            st1 = await ev1("window.IMP_SSE_MUX")
            assert st1 and st1.get("mode") == "shared-worker" and st1.get("connected"), f"Tab 1 did not connect via SharedWorker: {st1}"

            # 2. Open Tab 2 to the SAME origin -> verify SharedWorker multiplexes BOTH tabs over 1 SSE connection!
            await call1("Target.createTarget", {"url": url})
            tab2_target = None
            for _ in range(80):
                ps = get_pages()
                others = [t for t in ps if t["webSocketDebuggerUrl"] != pages[0]["webSocketDebuggerUrl"]]
                if others:
                    tab2_target = others[0]
                    break
                await asyncio.sleep(0.05)
            assert tab2_target, "failed to open Tab 2"
            ws2, call2, ev2, errs2 = await cdp_session(tab2_target["webSocketDebuggerUrl"])
            for _ in range(120):
                st = await ev2("window.IMP_SSE_MUX || null")
                if st and st.get("connected") and st.get("mode") == "shared-worker" and st.get("portCount", 0) >= 2:
                    break
                await asyncio.sleep(0.05)
            st2 = await ev2("window.IMP_SSE_MUX")
            assert st2 and st2.get("mode") == "shared-worker" and st2.get("portCount", 0) >= 2, f"Tab 2 did not share SharedWorker: {st2}"

            # 3. Verify GET /api/presence shows strictly 1 upstream SSE connection across BOTH tabs
            #    AND active viewer presence (active=true, active_clients >= 1 for foreground tab)!
            pres = None
            for _ in range(40):
                pres = json.loads(urllib.request.urlopen(url.rstrip("/") + "/api/presence").read())
                if pres.get("active") is True and pres.get("active_clients", 0) >= 1 and pres.get("sse_connections") == 1:
                    break
                await asyncio.sleep(0.05)
            assert pres["sse_connections"] == 1, f"expected 1 muxed SSE connection for 2 tabs, got {pres}"
            assert pres["active"] is True and pres["active_clients"] >= 1, f"expected active presence >=1: {pres}"

            # 4. Install imp-store-event listeners on BOTH tabs, write a Store node, and verify BOTH receive it!
            for ev in (ev1, ev2):
                await ev("window.__gotEv = false; window.addEventListener('imp-store-event', () => { window.__gotEv = true; });")
            await ev1("""fetch('/api/node', {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ kind: 'note', body: { text: 'mux-broadcast-check' } })
            })""")
            for _ in range(100):
                if await ev1("window.__gotEv") and await ev2("window.__gotEv"):
                    break
                await asyncio.sleep(0.05)
            assert await ev1("window.__gotEv") and await ev2("window.__gotEv"), "both tabs did not receive muxed SSE store_event"

            if shot_dir:
                await ev1("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.15)
                shot = await call1("Page.captureScreenshot", {"format": "png"})
                open(os.path.join(shot_dir, "sse_desktop_light.png"), "wb").write(base64.b64decode(shot["data"]))
                await call1("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await ev1("document.documentElement.setAttribute('data-theme', 'dark')")
                await asyncio.sleep(0.15)
                ov = await ev1("document.documentElement.scrollWidth - window.innerWidth")
                assert ov == 0, f"mobile overflow: {ov}"
                shot_m = await call1("Page.captureScreenshot", {"format": "png"})
                open(os.path.join(shot_dir, "sse_mobile_dark.png"), "wb").write(base64.b64decode(shot_m["data"]))

            # 5. Verify graceful direct EventSource fallback when SharedWorker is disabled.
            fb_status = await ev2("""(async () => {
                const mod = await import('/core/sse_mux/index.js');
                let latest = null;
                const es = mod.openMuxEventSource({ disableSharedWorker: true, onStatus: (st) => { latest = st; } });
                await new Promise((r) => setTimeout(r, 300));
                es.close();
                return latest;
            })()""")
            assert fb_status and fb_status.get("mode") == "direct" and fb_status.get("connected"), f"direct fallback failed: {fb_status}"

            assert not errs1, f"Tab 1 errors: {errs1}"
            assert not errs2, f"Tab 2 errors: {errs2}"
            await ws2.close()
            await ws1.close()

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP sse_mux_presence test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn browser_auto_refreshes_on_boot_id_restart_ui_update_and_state_fallback_cdp() {
    use impromptu_ui::{start_server, ServerConfig};

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("auto_refresh_cdp.db");
    let _seed = impromptu_store::open_store_path(&db).unwrap();
    let fe_dir = tmp.path().join("ui/assets");
    let plug_dir = tmp.path().join("plugins/demo_card");
    let plug_assets = plug_dir.join("assets");
    std::fs::create_dir_all(&fe_dir).unwrap();
    std::fs::create_dir_all(&plug_assets).unwrap();
    std::fs::write(plug_assets.join("card.js"), "window.__DEMO_CARD_REV = 'rev1';\n").unwrap();
    let cfg_toml = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_toml,
        format!("[panes]\npaths = [{:?}]\n", plug_assets.to_string_lossy()),
    )
    .unwrap();

    let phase_req = tmp.path().join("phase.req");
    let phase_ack = tmp.path().join("phase.ack");

    let make_cfg = {
        let db = db.clone();
        let fe_dir = fe_dir.clone();
        let cfg_toml = cfg_toml.clone();
        let plug_dir = plug_dir.clone();
        move |port: u16| {
            let mut c = ServerConfig::new(&db);
            c.port = port;
            c.hot_reload = true;
            c.poll_ms = 30;
            c.frontend_dir = Some(fe_dir.clone());
            c.config_path = Some(cfg_toml.clone());
            c.plugin_roots = vec![plug_dir.clone()];
            c
        }
    };

    let srv1 = start_server(make_cfg(0)).await.unwrap();
    let port = srv1.addr().port();
    let base_css = raw_http(srv1.addr(), "GET", "/tokens.css", &[], None).await.body().to_string();
    let url = format!("http://127.0.0.1:{port}/");

    let py = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, urllib.request, websockets

url, phase_req, phase_ack = sys.argv[1], sys.argv[2], sys.argv[3]
tmp_base = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
chrome = shutil.which("google-chrome") or shutil.which("chromium") or "/usr/bin/google-chrome"
prof = tempfile.mkdtemp(prefix="imp_refresh_cdp_", dir=tmp_base)
p = None
try:
    p = subprocess.Popen(
        [chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,800", url],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    for line in p.stdout:
        if "DevTools listening on " in line:
            ws_url = line.strip().split("DevTools listening on ", 1)[1]
            break
    assert ws_url, "chrome did not expose DevTools URL"
    base_http = ws_url.replace("ws://", "http://").split("/devtools/")[0]
    pages = [t for t in json.loads(urllib.request.urlopen(base_http + "/json/list").read()) if t.get("type") == "page"]

    async def run():
        ws = await websockets.connect(pages[0]["webSocketDebuggerUrl"], max_size=16 * 1024 * 1024)
        seq = [0]
        navs = [0]
        errs = []

        async def pump_until(pred, timeout=12.0):
            loop = asyncio.get_running_loop()
            dl = loop.time() + timeout
            while loop.time() < dl:
                try:
                    raw = await asyncio.wait_for(ws.recv(), timeout=0.1)
                except asyncio.TimeoutError:
                    if pred():
                        return
                    continue
                msg = json.loads(raw)
                m = msg.get("method")
                if m == "Page.loadEventFired":
                    navs[0] += 1
                elif m == "Runtime.exceptionThrown":
                    errs.append(("page", msg.get("params")))
                if pred():
                    return
            raise AssertionError(f"timed out waiting for auto-reload (navs={navs[0]})")

        async def call(method, params=None):
            seq[0] += 1
            rid = seq[0]
            await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
            while True:
                msg = json.loads(await ws.recv())
                m = msg.get("method")
                if m == "Page.loadEventFired":
                    navs[0] += 1
                elif m == "Runtime.exceptionThrown":
                    errs.append(("page", msg.get("params")))
                if msg.get("id") == rid:
                    return msg.get("result", {})

        async def ev(expr):
            r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
            return r.get("result", {}).get("value")

        async def wait_connected():
            st = None
            for _ in range(160):
                st = await ev("""(() => ({
                    mux: window.IMP_SSE_MUX || null,
                    ui: document.querySelector('meta[name="store-ui-version"]')?.getAttribute('content') || '',
                    search: location.search,
                }))()""")
                if st and st.get("mux") and st["mux"].get("connected") and st.get("ui") and "_r=" not in st.get("search", ""):
                    return st
                await asyncio.sleep(0.05)
            raise AssertionError(f"SSE mux did not connect cleanly: {st}")

        async def request_phase(name):
            with open(phase_req, "w") as f:
                f.write(name)
            for _ in range(200):
                if os.path.exists(phase_ack):
                    txt = open(phase_ack).read().strip()
                    if txt.startswith(name + ":"):
                        return txt.split(":", 1)[1]
                await asyncio.sleep(0.05)
            raise AssertionError(f"phase {name} not acked")

        await call("Page.enable")
        await call("Runtime.enable")

        init = await wait_connected()
        ui1 = init["ui"]
        assert await ev("window.__DEMO_CARD_REV") == "rev1"
        await ev("window.__PRE_RESTART_MARKER = 'alive'")

        # (a) Backend + plugin-asset-only restart (same ui_version, new boot_id, zero manual reload).
        n0 = navs[0]
        boot2 = await request_phase("restart_same_ui")
        await pump_until(lambda: navs[0] > n0, timeout=12.0)
        after_a = await wait_connected()
        assert after_a["ui"] == ui1, f"expected unchanged ui_version {ui1}, got {after_a}"
        assert await ev("typeof window.__PRE_RESTART_MARKER") == "undefined"
        st_a = await ev("fetch('/api/state').then(r => r.json())")
        assert st_a["boot_id"] == boot2, f"expected boot2={boot2}, got {st_a.get('boot_id')}"
        assert await ev("window.__DEMO_CARD_REV") == "rev2", "plugin script must execute rev2 after restart"
        n_stable = navs[0]
        await asyncio.sleep(0.5)
        assert navs[0] == n_stable, f"unexpected reload loop after restart: {navs[0]} > {n_stable}"

        # (b) UI-changed restart (new ui_version + new boot_id, ?_r= scrubbed, new CSS live).
        await ev("window.__PRE_UI_MARKER = 'alive'")
        n1 = navs[0]
        boot3 = await request_phase("restart_new_ui")
        await pump_until(lambda: navs[0] > n1, timeout=12.0)
        after_b = await wait_connected()
        assert after_b["ui"] != ui1, f"expected rotated ui_version (was {ui1}), got {after_b}"
        assert "_r=" not in after_b["search"], f"?_r= cache-buster must be scrubbed: {after_b}"
        assert await ev("typeof window.__PRE_UI_MARKER") == "undefined"
        probe_b = await ev("getComputedStyle(document.documentElement).getPropertyValue('--imp-refresh-probe').trim()")
        assert probe_b == "37px", f"expected live --imp-refresh-probe=37px, got {probe_b!r}"
        st_b = await ev("fetch('/api/state').then(r => r.json())")
        assert st_b["boot_id"] == boot3

        # (c) Live frontend_reload SSE without server restart.
        n2 = navs[0]
        _ = await request_phase("live_css_edit")
        await pump_until(lambda: navs[0] > n2, timeout=12.0)
        after_c = await wait_connected()
        assert after_c["ui"] != after_b["ui"]
        probe_c = await ev("getComputedStyle(document.documentElement).getPropertyValue('--imp-refresh-probe').trim()")
        assert probe_c == "99px", f"expected live --imp-refresh-probe=99px, got {probe_c!r}"

        # (d) Live /api/state boot_id fallback when SSE has not emitted a new ready frame (inject
        #     a synthetic new boot_id on a single /api/state fetch, triggered via focus/refresh).
        await ev("""(() => {
            window.__PRE_STATE_FALLBACK = 'alive';
            const origFetch = window.fetch.bind(window);
            let injected = false;
            window.fetch = async (...args) => {
                const res = await origFetch(...args);
                const u = typeof args[0] === 'string' ? args[0] : (args[0]?.url || '');
                if (!injected && u.includes('/api/state')) {
                    injected = true;
                    const body = await res.clone().json();
                    body.boot_id = 'synthetic-state-poll-boot-id';
                    return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
                }
                return res;
            };
        })()""")
        n3 = navs[0]
        await ev("window.IMP.refresh()")
        await pump_until(lambda: navs[0] > n3, timeout=12.0)
        _ = await wait_connected()
        assert await ev("typeof window.__PRE_STATE_FALLBACK") == "undefined"
        _ = await request_phase("done")

        assert not errs, f"page exceptions during auto-refresh: {errs}"
        await ws.close()

    asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
    shutil.rmtree(prof, ignore_errors=True)
"#;

    let controller = {
        let phase_req = phase_req.clone();
        let phase_ack = phase_ack.clone();
        let fe_dir = fe_dir.clone();
        let plug_dir = plug_dir.clone();
        tokio::spawn(async move {
            let mut cur = Some(srv1);
            let mut handled = String::new();
            let dl = tokio::time::Instant::now() + std::time::Duration::from_secs(45);
            while tokio::time::Instant::now() < dl {
                let req =
                    std::fs::read_to_string(&phase_req).unwrap_or_default().trim().to_string();
                if !req.is_empty() && req != handled {
                    handled = req.clone();
                    match req.as_str() {
                        "restart_same_ui" => {
                            if let Some(s) = cur.take() {
                                s.shutdown().await;
                            }
                            std::fs::write(
                                plug_dir.join("assets/card.js"),
                                "window.__DEMO_CARD_REV = 'rev2';\n",
                            )
                            .unwrap();
                            let s2 = start_server(make_cfg(port)).await.unwrap();
                            let rz = raw_http(s2.addr(), "GET", "/readyz", &[], None).await;
                            let v: Value = serde_json::from_str(rz.body()).unwrap();
                            let b = v["boot_id"].as_str().unwrap().to_string();
                            cur = Some(s2);
                            std::fs::write(&phase_ack, format!("{req}:{b}")).unwrap();
                        }
                        "restart_new_ui" => {
                            if let Some(s) = cur.take() {
                                s.shutdown().await;
                            }
                            std::fs::write(
                                fe_dir.join("tokens.css"),
                                format!("{base_css}\n:root {{ --imp-refresh-probe: 37px; }}\n"),
                            )
                            .unwrap();
                            let s3 = start_server(make_cfg(port)).await.unwrap();
                            let rz = raw_http(s3.addr(), "GET", "/readyz", &[], None).await;
                            let v: Value = serde_json::from_str(rz.body()).unwrap();
                            let b = v["boot_id"].as_str().unwrap().to_string();
                            cur = Some(s3);
                            std::fs::write(&phase_ack, format!("{req}:{b}")).unwrap();
                        }
                        "live_css_edit" => {
                            std::fs::write(
                                fe_dir.join("tokens.css"),
                                format!("{base_css}\n:root {{ --imp-refresh-probe: 99px; }}\n"),
                            )
                            .unwrap();
                            std::fs::write(&phase_ack, format!("{req}:ok")).unwrap();
                        }
                        "done" => {
                            std::fs::write(&phase_ack, "done:ok").unwrap();
                            break;
                        }
                        _ => {}
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            cur
        })
    };

    let req_s = phase_req.to_string_lossy().into_owned();
    let ack_s = phase_ack.to_string_lossy().into_owned();
    let out = run_cdp_python_script(py, &[&url, &req_s, &ack_s]).await;
    if out.is_none() {
        controller.abort();
        return;
    }
    let out = out.unwrap();
    let _ = std::fs::write(&phase_req, "done");
    let final_srv = controller.await.ok().flatten();
    if let Some(s) = final_srv {
        s.shutdown().await;
    }
    assert!(
        out.status.success(),
        "Chrome CDP auto-refresh test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
