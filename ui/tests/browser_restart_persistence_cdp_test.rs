use crate::impromptu_ui_common::*;
use impromptu_store::{Caller, Handle, NodePutReq};
use impromptu_store::{apply_tags, ApplyTagsReq};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use std::path::PathBuf;
use tempfile::tempdir;

#[tokio::test]
async fn browser_restart_restores_slack_channel_thread_draft_and_active_window_cdp() {
    if !crate::impromptu_ui_common::require_chrome_or_skip("browser_restart_persistence_cdp_test") {
        return;
    }

    let dir = tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    let chat = Caller::new("chat");
    upsert_test_agent(&store, "worker-a", "fast/m1", Some("task-1"));
    upsert_test_agent(&store, "chat", "fast/m1", None);
    put_task(&store, &human, "task-1", "First task", "open");

    let design_root_id = store
        .node_put(
            &human,
            NodePutReq {
                tags: vec!["post".into()],
                body: json!({"title": "Design root post", "text": "Design root post body"}),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    apply_tags(
        &store,
        &human,
        ApplyTagsReq {
            node_id: design_root_id.clone(),
            add: vec!["design".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let reply_id = store
        .node_put(
            &chat,
            NodePutReq {
                tags: vec!["post".into()],
                body: json!({"text": "Design thread reply from @chat"}),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    store
        .edge_put(&chat, &reply_id, &Handle::Node(design_root_id.clone()))
        .unwrap();
    upsert_test_agent(&store, "chat", "fast/m1", Some(&design_root_id));
    drop(store);

    let start_ui = |port: u16| {
        let mut cfg = ServerConfig::new(&db);
        cfg.port = port;
        cfg.plugin_roots
            .push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/tape"));
        cfg
    };

    let srv1 = start_server(start_ui(0)).await.unwrap();
    let addr1 = srv1.addr();
    let port = addr1.port();

    let udir = tempdir().unwrap();
    let udir_path = udir.path().to_str().unwrap().to_string();

    let run_chrome_session = |url: String, udir_arg: String, py_body: String| async move {
            let indented: String = py_body.lines().map(|l| format!("            {l}\n")).collect();
            let py = format!(
                r#"
import asyncio, json, subprocess, time, urllib.parse, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
udir = sys.argv[2]
parsed_url = urllib.parse.urlsplit(url)
expected_origin = f"{{parsed_url.scheme}}://{{parsed_url.netloc}}"
p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--window-size=1440,900", f"--user-data-dir={{udir}}", "--remote-debugging-port=0", url],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
ws_url = None
try:
    for _ in range(80):
        time.sleep(0.15)
        try:
            with open(f"{{udir}}/DevToolsActivePort") as f:
                port = f.read().splitlines()[0].strip()
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
            pages = [t for t in targets if t.get("type") == "page"]
            page = (
                next((t for t in pages if (t.get("url") or "").startswith(expected_origin)), None)
                or next((t for t in pages if (t.get("url") or "").startswith("http")), None)
                or (pages[0] if pages else None)
            )
            if page and page.get("webSocketDebuggerUrl"):
                ws_url = page["webSocketDebuggerUrl"]
                break
        except Exception:
            pass
    assert ws_url, "Chrome DevToolsActivePort not ready"

    async def run():
        async with websockets.connect(ws_url) as ws:
            mid = 0
            errs = []
            async def call(method, params=None):
                nonlocal mid
                mid += 1
                cid = mid
                await ws.send(json.dumps({{"id": cid, "method": method, "params": params or {{}}}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("method") == "Runtime.exceptionThrown":
                        errs.append(msg["params"])
                    if msg.get("id") == cid:
                        assert "error" not in msg, msg
                        return msg.get("result", {{}})
            await call("Runtime.enable")
            await call("Page.enable")
            ready = False
            last_rdy = None
            navigated = False
            expected_origin_js = json.dumps(expected_origin)
            ready_expr = (
                "(() => {{ try {{ return {{ href: window.location.href, origin: window.location.origin, "
                "rs: document.readyState, tmux: typeof window.TMUX_RUN_CMD === 'function', "
                "ok: window.location.origin === __EXPECTED_ORIGIN__ && document.readyState === 'complete' && typeof window.TMUX_RUN_CMD === 'function' }}; }} "
                "catch (e) {{ return {{ err: String(e), ok: false }}; }} }})()"
            ).replace("__EXPECTED_ORIGIN__", expected_origin_js)
            for idx in range(130):
                _rdy = await call("Runtime.evaluate", {{
                    "expression": ready_expr,
                    "returnByValue": True,
                }})
                last_rdy = _rdy.get("result", {{}}).get("value") or _rdy
                if isinstance(last_rdy, dict) and last_rdy.get("ok"):
                    ready = True
                    break
                if idx >= 10 and not navigated and isinstance(last_rdy, dict) and (last_rdy.get("href") or "").startswith("about:blank"):
                    navigated = True
                    await call("Page.navigate", {{"url": url}})
                await asyncio.sleep(0.15)
            assert ready, f"Chrome page never reached ready HTTP origin {{expected_origin}}: {{last_rdy}}"
{indented}
            assert not errs, f"uncaught JS exceptions: {{errs}}"
            try:
                await call("Browser.close")
            except Exception:
                pass
    asyncio.run(run())
finally:
    try:
        p.wait(timeout=3)
    except Exception:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#
            );
            let out = tokio::process::Command::new("/usr/bin/python3")
                .args(["-c", &py, &url, &udir_arg])
                .output()
                .await
                .expect("spawn python3 CDP check");
            if out.status.code() == Some(77) {
                return false;
            }
            assert!(
                out.status.success(),
                "CDP session failed:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            true
    };

    // Session 1: Open Slack `#design` thread, type unsent reply draft, verify URL synced, then exit Chrome.
    let py1 = format!(
        r#"
for _ in range(40):
    r = await call("Runtime.evaluate", {{
        "expression": "Boolean(document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]'))",
        "returnByValue": True,
    }})
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.1)
await call("Runtime.evaluate", {{"expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]').click()", "returnByValue": True}})
for _ in range(40):
    r = await call("Runtime.evaluate", {{
        "expression": "Boolean(document.querySelector('[data-post-id=\"{design_root_id}\"] .imp-feed-reply-btn'))",
        "returnByValue": True,
    }})
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.1)
await call("Runtime.evaluate", {{"expression": "document.querySelector('[data-post-id=\"{design_root_id}\"] .imp-feed-reply-btn').click()", "returnByValue": True}})
for _ in range(40):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => ({{ root: document.querySelector('[data-widget=\"thread\"] [data-root-post]')?.dataset.rootPost || '', txt: document.querySelector('[data-widget=\"thread\"]')?.innerText || '', cmp: Boolean(document.querySelector('[data-widget=\"thread\"] imp-composer')), search: window.location.search }}))()",
        "returnByValue": True,
    }})
    s1 = r["result"]["value"]
    if s1["root"] == "{design_root_id}" and "Design thread reply from @chat" in s1["txt"] and s1["cmp"] and "channel=design" in s1["search"] and "thread={design_root_id}" in s1["search"]:
        break
    await asyncio.sleep(0.1)
assert s1["root"] == "{design_root_id}" and "Design thread reply from @chat" in s1["txt"] and s1["cmp"], s1
assert "window=Channels" in s1["search"] and "channel=design" in s1["search"] and "thread={design_root_id}" in s1["search"], s1

# Type an unsent draft into the thread composer (triggering input/draft persistence).
await call("Runtime.evaluate", {{
    "expression": """(() => {{
        const cmp = document.querySelector('[data-widget="thread"] imp-composer');
        const ed = cmp.querySelector('[contenteditable="true"]') || cmp.querySelector('textarea');
        if (ed.tagName === 'TEXTAREA') {{
            ed.value = 'Draft before browser restart';
        }} else {{
            ed.textContent = 'Draft before browser restart';
        }}
        ed.dispatchEvent(new Event('input', {{ bubbles: true }}));
        return cmp.value;
    }})()""",
    "returnByValue": True,
}})
"#
    );
    if !run_chrome_session(format!("http://{addr1}/"), udir_path.clone(), py1).await {
        srv1.shutdown().await;
        return;
    }

    // Restart BOTH server (fresh TmuxEngine!) and browser (same user-data-dir + same origin port, opening bare `/`).
    srv1.shutdown().await;
    let srv2 = start_server(start_ui(port)).await.unwrap();
    let addr2 = srv2.addr();

    let py2 = format!(
        r#"
for _ in range(50):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => ({{ activeWin: document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', root: document.querySelector('[data-widget=\"thread\"] [data-root-post]')?.dataset.rootPost || '', txt: document.querySelector('[data-widget=\"thread\"]')?.innerText || '', liveChip: document.querySelector('[data-widget=\"thread\"] .w-slack-live-card')?.innerText || '', draft: document.querySelector('[data-widget=\"thread\"] imp-composer')?.value || '', feedDraftKey: document.querySelector('[data-widget=\"channel-feed\"] imp-composer')?.getAttribute('draft-key') || '', threadDraftKey: document.querySelector('[data-widget=\"thread\"] imp-composer')?.getAttribute('draft-key') || '', hasSendBtn: Boolean(document.querySelector('[data-widget=\"thread\"] imp-composer [data-composer-send]')), emptyBtn: Boolean(document.querySelector('[data-widget=\"thread\"] imp-composer [data-composer-send].is-empty')), ls: localStorage.getItem('imp_view_state_v1:default'), warmKey: localStorage.getItem('imp_warm_state_active_v1') || '', viewStoreId: window.IMP_VIEW_STATE?.read?.()?.storeId || '', drafts: localStorage.getItem('imp_composer_drafts_v1'), href: location.href }}))()",
        "returnByValue": True,
    }})
    assert "value" in r.get("result", {{}}), f"eval failed: {{r}}"
    s2 = r["result"]["value"]
    if s2["activeWin"] == "w7" and s2["ch"] == "design" and s2["root"] == "{design_root_id}" and "Design thread reply from @chat" in s2["txt"] and "@chat" in s2["liveChip"] and s2["draft"] == "Draft before browser restart" and s2["hasSendBtn"] and s2["emptyBtn"] is False:
        break
    await asyncio.sleep(0.1)
assert s2["activeWin"] == "w7" and s2["ch"] == "design" and s2["root"] == "{design_root_id}", f"Slack selection not restored on browser+server restart: {{s2}}"
assert "Design thread reply from @chat" in s2["txt"], f"Thread messages missing: {{s2}}"
assert "@chat" in s2["liveChip"], f"@chat live chip not rebound on restored thread: {{s2}}"
assert s2["draft"] == "Draft before browser restart" and s2["emptyBtn"] is False, f"Draft not restored: {{s2}}"
assert "|" in s2["warmKey"] and "||" not in s2["warmKey"], f"Expected single-pipe warm key: {{s2['warmKey']}}"
assert s2["viewStoreId"] == "default", f"Expected resolved storeId 'default': {{s2}}"
drafts_obj = json.loads(s2["drafts"] or "{{}}")
assert "slack-thread:default:{design_root_id}" in drafts_obj and "slack-thread:{design_root_id}" not in drafts_obj, f"Draft key must be store-scoped: {{drafts_obj}}"
# Verify multi-store composer draft isolation: Store B (`store_b`) does not read Store A (`default`) feed draft.
iso = await call("Runtime.evaluate", {{
    "expression": """(() => {{
        const cmpA = document.createElement('imp-composer');
        cmpA.setAttribute('draft-key', 'slack-feed:default:design');
        document.body.appendChild(cmpA);
        const edA = cmpA.querySelector('[contenteditable="true"]') || cmpA.querySelector('textarea');
        if (edA.tagName === 'TEXTAREA') edA.value = 'Store A draft only';
        else edA.textContent = 'Store A draft only';
        edA.dispatchEvent(new Event('input', {{ bubbles: true }}));
        const cmpB = document.createElement('imp-composer');
        cmpB.setAttribute('draft-key', 'slack-feed:store_b:design');
        document.body.appendChild(cmpB);
        const valB = cmpB.value;
        cmpA.remove();
        cmpB.remove();
        return {{ valB }};
    }})()""",
    "returnByValue": True,
}})
assert iso["result"]["value"]["valB"] == "", f"Cross-store draft leaked: {{iso}}"

# Close thread on desktop (`desktopThreadCollapsed = true`) and verify persisted view state updates.
await call("Runtime.evaluate", {{"expression": "document.querySelector('[data-widget=\"thread\"] button[aria-label=\"Close thread\"]')?.click()", "returnByValue": True}})
for _ in range(30):
    r = await call("Runtime.evaluate", {{"expression": "localStorage.getItem('imp_view_state_v1:default') || ''", "returnByValue": True}})
    if '"desktopThreadCollapsed":true' in r["result"]["value"]:
        break
    await asyncio.sleep(0.1)
assert '"desktopThreadCollapsed":true' in r["result"]["value"], r["result"]["value"]

# Now switch to Agents (`w5`) and wait for both active tab and persisted view state before closing Chrome #2.
w5_click = await call("Runtime.evaluate", {{
    "expression": "(() => {{ const btn = document.querySelector('.w-win-tab[data-window-id=\"w5\"]'); const activeBefore = document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || ''; btn?.click(); return {{ hasBtn: Boolean(btn), disabled: Boolean(btn?.disabled), activeBefore, activeAfterClick: document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || '', err: document.getElementById('errorText')?.textContent || '', hasNav: typeof window.TMUX_RUN_CMD }}; }})()",
    "returnByValue": True,
}})
for _ in range(40):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => ({{ tab: document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || '', stageWin: document.getElementById('stage')?.dataset.renderedWinId || '', lsWin: (() => {{ try {{ return JSON.parse(localStorage.getItem('imp_view_state_v1:default') || '{{}}').windowId || ''; }} catch {{ return ''; }} }})(), err: document.getElementById('errorText')?.textContent || '' }}))()",
        "returnByValue": True,
    }})
    w5 = r["result"]["value"]
    if w5["tab"] == "w5" and w5["stageWin"] == "w5" and w5["lsWin"] == "w5":
        break
    await asyncio.sleep(0.1)
assert w5["tab"] == "w5" and w5["stageWin"] == "w5" and w5["lsWin"] == "w5", f"w5={{w5}}; w5_click={{w5_click}}"
"#
    );
    if !run_chrome_session(format!("http://{addr2}/"), udir_path.clone(), py2).await {
        srv2.shutdown().await;
        return;
    }

    // Restart server & Chrome #3 at bare `/` -> should restore Agents (`w5`) with clean root trail.
    srv2.shutdown().await;
    let srv3 = start_server(start_ui(port)).await.unwrap();
    let addr3 = srv3.addr();

    let py3 = r#"
for _ in range(40):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || '', trail: window.IMP_NAV?.trail().map(e => e.windowId) || [], backDisabled: document.querySelector('header [data-action=\"nav-back\"]')?.disabled, href: location.href, ls: localStorage.getItem('imp_view_state_v1:default'), warm: localStorage.getItem('imp_warm_state_active_v1'), activeStore: localStorage.getItem('imp_view_state_active_store_v1') }))()",
        "returnByValue": True,
    })
    s3 = r["result"]["value"]
    if s3["activeWin"] == "w5" and s3["trail"] == ["w5"] and s3["backDisabled"] is True:
        break
    await asyncio.sleep(0.1)
assert s3["activeWin"] == "w5" and s3["trail"] == ["w5"] and s3["backDisabled"] is True, f"Active window not restored cleanly: {s3}"
"#
    .to_string();
    if !run_chrome_session(format!("http://{addr3}/"), udir_path.clone(), py3).await {
        srv3.shutdown().await;
        return;
    }

    // Fresh Chrome profile opening URL deep link `/?window=Channels&channel=design&thread=<id>` (reusing run_chrome_session).
    let udir_fresh = tempdir().unwrap();
    let fresh_url = format!(
        "http://{addr3}/?window=Channels&channel=design&thread={design_root_id}"
    );
    let py_deep = format!(
        r#"
for _ in range(50):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => ({{ activeWin: document.querySelector('.w-win-tab.active')?.getAttribute('data-window-id') || '', ch: document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || '', root: document.querySelector('[data-widget=\"thread\"] [data-root-post]')?.dataset.rootPost || '' }}))()",
        "returnByValue": True,
    }})
    v = r.get("result", {{}}).get("value") or {{}}
    if v.get("activeWin") == "w7" and v.get("ch") == "design" and v.get("root") == "{design_root_id}":
        break
    await asyncio.sleep(0.1)
assert v.get("activeWin") == "w7" and v.get("ch") == "design" and v.get("root") == "{design_root_id}", f"URL deep link failed: {{v}}"
"#
    );
    if !run_chrome_session(
        fresh_url,
        udir_fresh.path().to_str().unwrap().to_string(),
        py_deep,
    )
    .await
    {
        srv3.shutdown().await;
        return;
    }
    srv3.shutdown().await;

    // Live store with nodes (`task` + `agent`) and 0 `node_tags` must settle on empty state (never hang on Loading).
    let dir_empty = tempdir().unwrap();
    let db_empty = dir_empty.path().join("empty_tags.db");
    let store_empty = impromptu_store::open_store_path(&db_empty).unwrap();
    upsert_test_agent(&store_empty, "worker-a", "fast/m1", Some("task-1"));
    put_task(&store_empty, &impromptu_store::human_caller(), "task-1", "Task without tags", "open");
    drop(store_empty);
    let mut cfg_empty = ServerConfig::new(&db_empty);
    cfg_empty.port = 0;
    cfg_empty
        .plugin_roots
        .push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/tape"));
    let srv_empty = start_server(cfg_empty).await.unwrap();
    let udir_empty = tempdir().unwrap();
    let py_empty = r#"
for _ in range(50):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ feed: document.querySelector('[data-widget=\"channel-feed\"]')?.innerText || '', thread: document.querySelector('[data-widget=\"thread\"]')?.innerText || '' }))()",
        "returnByValue": True,
    })
    v = r.get("result", {}).get("value") or {}
    if "No threads in #general yet" in v.get("feed", "") and "No thread selected" in v.get("thread", ""):
        break
    await asyncio.sleep(0.1)
assert "No threads in #general yet" in v.get("feed", ""), f"0-node_tags feed hung on Loading: {v}"
assert "No thread selected" in v.get("thread", ""), f"0-node_tags thread hung on Loading thread: {v}"
"#
    .to_string();
    let _ = run_chrome_session(
        format!(
            "http://{}/?window=Channels&channel=general&thread=node-missing-999",
            srv_empty.addr()
        ),
        udir_empty.path().to_str().unwrap().to_string(),
        py_empty,
    )
    .await;
    srv_empty.shutdown().await;
}

async fn run_chrome_session(url: String, udir_arg: String, py_body: String) -> bool {
    let indented: String = py_body.lines().map(|l| format!("            {l}\n")).collect();
    let py = format!(
        r#"
import asyncio, json, subprocess, time, urllib.parse, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
udir = sys.argv[2]
parsed_url = urllib.parse.urlsplit(url)
expected_origin = f"{{parsed_url.scheme}}://{{parsed_url.netloc}}"
p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--window-size=1440,900", f"--user-data-dir={{udir}}", "--remote-debugging-port=0", url],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
ws_url = None
try:
    for _ in range(80):
        time.sleep(0.15)
        try:
            with open(f"{{udir}}/DevToolsActivePort") as f:
                port = f.read().splitlines()[0].strip()
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
            pages = [t for t in targets if t.get("type") == "page"]
            page = (
                next((t for t in pages if (t.get("url") or "").startswith(expected_origin)), None)
                or next((t for t in pages if (t.get("url") or "").startswith("http")), None)
                or (pages[0] if pages else None)
            )
            if page and page.get("webSocketDebuggerUrl"):
                ws_url = page["webSocketDebuggerUrl"]
                break
        except Exception:
            pass
    assert ws_url, f"Chrome DevToolsActivePort never became ready: stderr={{p.stderr.read()}}"

    async def run():
        async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
            mid = 0
            errs = []
            async def call(method, params=None):
                nonlocal mid
                mid += 1
                rid = mid
                await ws.send(json.dumps({{"id": rid, "method": method, "params": params or {{}}}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("method") == "Runtime.exceptionThrown":
                        errs.append(msg)
                    if msg.get("id") == rid:
                        if "error" in msg:
                            raise RuntimeError(msg["error"])
                        return msg.get("result", {{}})
            await call("Runtime.enable")
            await call("Page.enable")
            ready = False
            navigated = False
            last_rdy = None
            expected_origin_js = json.dumps(expected_origin)
            ready_expr = (
                "(() => {{ try {{ return {{ href: window.location.href, origin: window.location.origin, "
                "rs: document.readyState, tmux: typeof window.TMUX_RUN_CMD === 'function', "
                "ok: window.location.origin === __EXPECTED_ORIGIN__ && document.readyState === 'complete' && typeof window.TMUX_RUN_CMD === 'function' }}; }} "
                "catch (e) {{ return {{ err: String(e), ok: false }}; }} }})()"
            ).replace("__EXPECTED_ORIGIN__", expected_origin_js)
            for idx in range(130):
                _rdy = await call("Runtime.evaluate", {{
                    "expression": ready_expr,
                    "returnByValue": True,
                }})
                last_rdy = _rdy.get("result", {{}}).get("value") or _rdy
                if isinstance(last_rdy, dict) and last_rdy.get("ok"):
                    ready = True
                    break
                if idx >= 10 and not navigated and isinstance(last_rdy, dict) and (last_rdy.get("href") or "").startswith("about:blank"):
                    navigated = True
                    await call("Page.navigate", {{"url": url}})
                await asyncio.sleep(0.15)
            assert ready, f"Chrome page never reached ready HTTP origin {{expected_origin}}: {{last_rdy}}"
{indented}
            assert not errs, f"uncaught JS exceptions: {{errs}}"
            try:
                await call("Browser.close")
            except Exception:
                pass
    asyncio.run(run())
finally:
    try:
        p.wait(timeout=3)
    except Exception:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#
    );
    let out = tokio::process::Command::new("/usr/bin/python3")
        .args(["-c", &py, &url, &udir_arg])
        .output()
        .await
        .expect("spawn python3 CDP check");
    if out.status.code() == Some(77) {
        return false;
    }
    assert!(
        out.status.success(),
        "CDP session failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

async fn http_json(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> (u16, serde_json::Value) {
    let (code, _raw, parsed) = http_send(addr, method, path, body).await;
    (code, parsed.unwrap_or(serde_json::Value::Null))
}

#[tokio::test]
async fn full_tmux_state_persists_across_ui_server_restarts_and_excludes_feed() {
    let tmp = tempdir().unwrap();
    let db = tmp.path().join("tmux_restart.db");
    let st = impromptu_store::open_store_path(&db).unwrap();
    drop(st);

    // 1. Boot Server #1, mutate full TmuxState (new window, split ratio, zoom, binding, floating pane).
    let mut cfg1 = ServerConfig::new(db.clone());
    cfg1.port = 0;
    let srv1 = start_server(cfg1).await.unwrap();
    let addr1 = srv1.addr();
    for cmd in [
        "new-window -n CustomLab -k agents -T Agents",
        "split-window -h -r 0.35 -k tasks -T Tasks",
        "resize-pane -Z",
        "bind-key -T \"Lab Split\" Mod+9 split-window -h",
        "display-floating -t lab_float -k notes -T Notes",
    ] {
        let (code, body) =
            http_json(addr1, "POST", "/tmux/api/cmd", Some(json!({ "cmd": cmd }))).await;
        assert_eq!(code, 200, "tmux cmd '{cmd}' failed: {body}");
    }
    let (st1_code, state1) = http_json(addr1, "GET", "/tmux/api/state", None).await;
    assert_eq!(st1_code, 200);
    // Graceful shutdown flushes persisted TmuxState deterministically to Store.
    srv1.shutdown().await;

    // 2. Boot Server #2 on the SAME Store (simulating `exec()` restart) and assert exact TmuxState survival!
    let mut cfg2 = ServerConfig::new(db.clone());
    cfg2.port = 0;
    let srv2 = start_server(cfg2).await.unwrap();
    let addr2 = srv2.addr();
    let (st2_code, state2) = http_json(addr2, "GET", "/tmux/api/state", None).await;
    assert_eq!(st2_code, 200);
    assert_eq!(
        state2["state"], state1["state"],
        "full TmuxState must survive UI restart identically"
    );

    let ts2 = &state2["state"];
    let wins = ts2["sessions"][0]["windows"].as_array().expect("windows array");
    let lab_win = wins
        .iter()
        .find(|w| w["name"].as_str() == Some("CustomLab"))
        .expect("CustomLab window restored after restart");
    assert!(lab_win["zoomed_pane"].as_str().is_some(), "zoomed_pane must survive restart");
    assert_eq!(
        ts2["bindings"]["Mod+9"]["command"].as_str(),
        Some("split-window -h"),
        "key binding must survive restart"
    );
    assert!(
        ts2["floating"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|f| f["id"].as_str() == Some("lab_float"))),
        "floating pane must survive restart"
    );

    // 3. Subsequent split on Server #2 must not collide with any restored pane ID.
    let (sp_code, sp_body) = http_json(
        addr2,
        "POST",
        "/tmux/api/cmd",
        Some(json!({ "cmd": "split-window -v -k models -T Models" })),
    )
    .await;
    assert_eq!(sp_code, 200, "post-restart split failed: {sp_body}");

    // 4. Persisted `ui_tmux_state_default` must NEVER leak into `/api/feed` (even if tagged #general).
    let (tag_code, _) = http_json(
        addr2,
        "POST",
        "/api/tags/apply",
        Some(json!({
            "node_id": "ui_tmux_state_default",
            "add": ["general"],
        })),
    )
    .await;
    assert_eq!(tag_code, 200);
    let (feed_code, feed_body) = http_json(addr2, "GET", "/api/feed?channel=general", None).await;
    assert_eq!(feed_code, 200);
    let items = feed_body["items"].as_array().cloned().unwrap_or_default();
    assert!(
        items.iter().all(|it| it["id"].as_str() != Some("ui_tmux_state_default")),
        "ui_tmux_state_default must never appear in /api/feed: {items:?}"
    );
    srv2.shutdown().await;
}

#[tokio::test]
async fn dev_rebuild_api_and_sse_stream_gate_auth_config_and_logs() {
    use impromptu_ui::upgrade::DevConfig;
    use serde_json::Value;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    // 1. Validate fail-closed `timeout_secs == 0`.
    assert!(
        DevConfig { timeout_secs: 0, ..Default::default() }.validate().is_err(),
        "DevConfig with timeout_secs=0 must fail closed"
    );

    // 2. Default disabled `[dev]` returns 403 on BOTH POST /api/dev/rebuild and GET /api/dev/rebuild/stream.
    let tmp = tempdir().unwrap();
    let db_off = tmp.path().join("dev_off.db");
    let mut cfg_off = ServerConfig::new(db_off);
    cfg_off.port = 0;
    let srv_off = start_server(cfg_off).await.unwrap();
    let (st_code, st_body) = http_json(srv_off.addr(), "GET", "/api/dev/rebuild/status", None).await;
    assert_eq!(st_code, 200);
    assert_eq!(st_body["enabled"], json!(false));
    let (post_off, _) = http_json(srv_off.addr(), "POST", "/api/dev/rebuild", None).await;
    assert_eq!(post_off, 403, "disabled [dev] rebuild must return 403");
    let (stream_off, _) = http_json(srv_off.addr(), "GET", "/api/dev/rebuild/stream", None).await;
    assert_eq!(stream_off, 403, "disabled [dev] rebuild SSE stream must return 403");
    srv_off.shutdown().await;

    // 3. Enabled `[dev]` with `bind = "127.0.0.1:0"` (host:port format!) allows loopback rebuild/stream,
    //    rejects non-loopback `Host:` headers with 403 (and redacts logs/error on status), and serializes
    //    with `state.upgrade_lock` (409 on concurrent rebuild or `/api/restart`).
    let db_on = tmp.path().join("dev_on.db");
    let mut cfg = ServerConfig::new(db_on);
    cfg.bind = "127.0.0.1:0".into();
    cfg.port = 0;
    cfg.allow_restart = true;
    cfg.dev = DevConfig {
        enabled: true,
        allow_remote: false,
        rebuild_cmd: Some(vec![
            "sh".into(),
            "-c".into(),
            "echo build-step-1; sleep 0.25; echo build-step-2 >&2; echo build-done".into(),
        ]),
        restart_after_rebuild: false,
        timeout_secs: 30,
    };
    let srv_on = start_server(cfg).await.unwrap();
    let addr = srv_on.addr();

    // Helper for raw HTTP request with custom `Host:` header (testing non-loopback rejection).
    let raw_http_status_and_body = |host_hdr: String, method: String, path: String| async move {
        let mut sock = TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n"
        );
        sock.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut sock, &mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf).to_string();
        let code: u16 = text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
        (code, body)
    };
    let (rem_stream_code, _) =
        raw_http_status_and_body("evil.example:7700".into(), "GET".into(), "/api/dev/rebuild/stream".into())
            .await;
    assert_eq!(rem_stream_code, 403, "remote Host on /api/dev/rebuild/stream must return 403");

    // Connect SSE stream BEFORE triggering POST /api/dev/rebuild.
    let mut sse_sock = TcpStream::connect(addr).await.unwrap();
    sse_sock
        .write_all(
            format!("GET /api/dev/rebuild/stream HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut reader = BufReader::new(sse_sock);
    let mut hdr_line = String::new();
    reader.read_line(&mut hdr_line).await.unwrap();
    assert!(hdr_line.contains("200"), "loopback /api/dev/rebuild/stream with host:port bind must succeed: {hdr_line}");
    loop {
        hdr_line.clear();
        reader.read_line(&mut hdr_line).await.unwrap();
        if hdr_line == "\r\n" || hdr_line.is_empty() {
            break;
        }
    }

    let (post_code, post_body) = http_json(addr, "POST", "/api/dev/rebuild", None).await;
    assert_eq!(post_code, 202, "expected 202 Accepted on POST /api/dev/rebuild with host:port bind: {post_body}");

    // While rebuild is running, BOTH a second POST /api/dev/rebuild AND POST /api/restart must fail with 409 Conflict!
    let (dup_code, _) = http_json(addr, "POST", "/api/dev/rebuild", None).await;
    assert_eq!(dup_code, 409, "concurrent POST /api/dev/rebuild must return 409");
    let (rst_code, _) = http_json(addr, "POST", "/api/restart", None).await;
    assert_eq!(rst_code, 409, "concurrent POST /api/restart during dev rebuild must return 409 (upgrade_lock held)");

    let mut seen_events = Vec::new();
    let mut seen_lines = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut cur_event = String::new();
    while tokio::time::Instant::now() < deadline {
        let mut line = String::new();
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .expect("SSE read timeout")
            .unwrap();
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if let Some(ev) = trimmed.strip_prefix("event:") {
            cur_event = ev.trim().to_string();
        } else if let Some(data) = trimmed.strip_prefix("data:") {
            let v: Value = serde_json::from_str(data.trim()).unwrap_or(Value::Null);
            seen_events.push((cur_event.clone(), v.clone()));
            if cur_event == "rebuild_log" {
                if let Some(l) = v["line"].as_str() {
                    seen_lines.push(l.to_string());
                }
            } else if cur_event == "rebuild_done" {
                assert_eq!(v["status"], json!("succeeded"));
                assert_eq!(v["exit_code"], json!(0));
                break;
            }
        }
    }
    assert!(
        seen_events.iter().any(|(k, _)| k == "rebuild_done"),
        "expected rebuild_done SSE event, got: {seen_events:?}"
    );
    assert!(
        seen_lines.iter().any(|l| l.contains("build-step-1"))
            && seen_lines.iter().any(|l| l.contains("build-step-2"))
            && seen_lines.iter().any(|l| l.contains("build-done")),
        "expected live stdout + stderr lines in SSE stream, got: {seen_lines:?}"
    );

    // Non-loopback `Host:` on GET /api/dev/rebuild/status must redact `logs` & `error` and set `enabled: false`!
    let (rem_st_code, rem_st_raw) =
        raw_http_status_and_body("evil.example:7700".into(), "GET".into(), "/api/dev/rebuild/status".into())
            .await;
    assert_eq!(rem_st_code, 200);
    let rem_st: Value = serde_json::from_str(&rem_st_raw).expect("valid status json");
    assert_eq!(rem_st["enabled"], json!(false), "remote Host status must report enabled=false: {rem_st}");
    assert_eq!(rem_st["logs"], json!([]), "remote Host status must redact logs: {rem_st}");
    assert_eq!(rem_st["error"], Value::Null, "remote Host status must redact error: {rem_st}");
    srv_on.shutdown().await;

    // 4. Non-zero exit code reports `failed` with exact `exit_code`.
    let db_fail = tmp.path().join("dev_fail.db");
    let mut cfg_fail = ServerConfig::new(db_fail);
    cfg_fail.port = 0;
    cfg_fail.dev = DevConfig {
        enabled: true,
        allow_remote: false,
        rebuild_cmd: Some(vec!["sh".into(), "-c".into(), "echo failing-step >&2; exit 7".into()]),
        restart_after_rebuild: false,
        timeout_secs: 30,
    };
    let srv_fail = start_server(cfg_fail).await.unwrap();
    let (f_code, _) = http_json(srv_fail.addr(), "POST", "/api/dev/rebuild", None).await;
    assert_eq!(f_code, 202);
    let mut final_snap = Value::Null;
    for _ in 0..40 {
        let (_, snap) = http_json(srv_fail.addr(), "GET", "/api/dev/rebuild/status", None).await;
        if snap["running"] == json!(false) && snap["status"] != json!("idle") {
            final_snap = snap;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(final_snap["status"], json!("failed"), "expected failed status: {final_snap}");
    assert_eq!(final_snap["exit_code"], json!(7), "expected exit_code=7: {final_snap}");
    srv_fail.shutdown().await;
}

#[tokio::test]
async fn dev_rebuild_one_click_popup_live_stream_cdp_e2e() {
    use impromptu_ui::upgrade::DevConfig;

    if !require_chrome_or_skip("dev_rebuild_one_click_popup_live_stream_cdp_e2e") {
        return;
    }

    let tmp = tempdir().unwrap();
    let db = tmp.path().join("dev_rebuild_cdp.db");
    let mut cfg = ServerConfig::new(db);
    cfg.port = 0;
    cfg.dev = DevConfig {
        enabled: true,
        allow_remote: false,
        rebuild_cmd: Some(vec![
            "sh".into(),
            "-c".into(),
            "echo '[1/3] Compiling workspace...'; sleep 0.05; echo '[2/3] Bundling ES2022 modules...' >&2; echo '[3/3] Rebuild complete!'".into(),
        ]),
        restart_after_rebuild: false,
        timeout_secs: 30,
    };
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let shot_dir = std::env::var("IMP_CAPTURE_DEV_REBUILD_SHOTS").unwrap_or_default();
    let udir = tempdir().unwrap();

    let py = format!(
        r#"
import base64, os
shot_dir = {shot_dir:?}
await call("Emulation.setDeviceMetricsOverride", {{"width": 1366, "height": 840, "deviceScaleFactor": 1, "mobile": False}})
for _ in range(50):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => {{ const b = document.getElementById('impDevRebuildBtn'); return b && !b.hidden ? b.textContent : ''; }})()",
        "returnByValue": True,
    }})
    if r.get("result", {{}}).get("value") == "[dev] Rebuild":
        break
    await asyncio.sleep(0.1)
assert r.get("result", {{}}).get("value") == "[dev] Rebuild", f"Missing [dev] Rebuild button: {{r}}"

# 1-click trigger opens live log popup and streams build output!
await call("Runtime.evaluate", {{
    "expression": "document.getElementById('impDevRebuildBtn').click()",
    "returnByValue": True,
}})
snap = {{}}
for _ in range(60):
    r = await call("Runtime.evaluate", {{
        "expression": "(() => {{ const p = document.getElementById('impDevRebuildPopup'); const l = document.getElementById('impDevRebuildLog'); const b = p?.querySelector('.imp-dev-rebuild-badge'); return {{ visible: !!(p && !p.hidden), badge: b?.textContent || '', log: l?.textContent || '' }}; }})()",
        "returnByValue": True,
    }})
    snap = r.get("result", {{}}).get("value") or {{}}
    if snap.get("visible") and "Succeeded (exit 0)" in snap.get("badge", "") and "[3/3] Rebuild complete!" in snap.get("log", ""):
        break
    await asyncio.sleep(0.1)
assert snap.get("visible") is True, f"Popup did not open: {{snap}}"
assert "Succeeded (exit 0)" in snap.get("badge", ""), f"Expected Succeeded badge: {{snap}}"
for needle in ("[1/3] Compiling workspace...", "[2/3] Bundling ES2022 modules...", "[3/3] Rebuild complete!"):
    assert needle in snap.get("log", ""), f"Missing streamed line {{needle!r}} in {{snap}}"

if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)
    await call("Runtime.evaluate", {{"expression": "document.documentElement.setAttribute('data-theme', 'light')"}})
    await asyncio.sleep(0.15)
    s_light = await call("Page.captureScreenshot", {{"format": "png"}})
    open(os.path.join(shot_dir, "dev_rebuild_light.png"), "wb").write(base64.b64decode(s_light["data"]))
    await call("Runtime.evaluate", {{"expression": "document.documentElement.setAttribute('data-theme', 'dark')"}})
    await asyncio.sleep(0.15)
    s_dark = await call("Page.captureScreenshot", {{"format": "png"}})
    open(os.path.join(shot_dir, "dev_rebuild_dark.png"), "wb").write(base64.b64decode(s_dark["data"]))

# Pressing Escape closes the popup cleanly.
await call("Input.dispatchKeyEvent", {{"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27}})
await asyncio.sleep(0.1)
closed = await call("Runtime.evaluate", {{
    "expression": "document.getElementById('impDevRebuildPopup')?.hidden === true",
    "returnByValue": True,
}})
assert closed.get("result", {{}}).get("value") is True, f"Escape did not close popup: {{closed}}"
"#
    );
    let _ = run_chrome_session(
        format!("http://{addr}/"),
        udir.path().to_str().unwrap().to_string(),
        py,
    )
    .await;
    srv.shutdown().await;
}

#[tokio::test]
async fn usage_reload_persistence_and_stale_slack_url_canonicalization_cdp() {
    if !require_chrome_or_skip("usage_reload_persistence_and_stale_slack_url_canonicalization_cdp")
    {
        return;
    }

    let dir = tempdir().unwrap();
    let db = dir.path().join("reload_usage.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    let chat = Caller::new("chat");

    let root_id = store
        .node_put(
            &human,
            NodePutReq {
                tags: vec!["post".into()],
                body: json!({"title": "UI polish root", "text": "Splitter + reload check"}),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    apply_tags(
        &store,
        &human,
        ApplyTagsReq {
            node_id: root_id.clone(),
            add: vec!["ui-polish".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let reply_id = store
        .node_put(
            &chat,
            NodePutReq {
                tags: vec!["post".into()],
                body: json!({"text": "Reply inside #ui-polish thread"}),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
    store
        .edge_put(&chat, &reply_id, &Handle::Node(root_id.clone()))
        .unwrap();
    drop(store);

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let udir = tempdir().unwrap();

    let py = format!(
        r#"
import asyncio, json, os, subprocess, sys, time, urllib.parse, urllib.request
try:
    import websockets
except Exception as exc:
    if os.environ.get("IMP_REQUIRE_CDP") == "1":
        raise
    sys.exit(77)

base = sys.argv[1]
udir = sys.argv[2]
root_id = {root_id:?}

p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--window-size=1440,900", f"--user-data-dir={{udir}}", "--remote-debugging-port=0", f"{{base}}/"],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
try:
    ws_url = None
    for _ in range(80):
        time.sleep(0.15)
        try:
            with open(f"{{udir}}/DevToolsActivePort") as f:
                port = f.read().splitlines()[0].strip()
            pages = [t for t in json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read()) if t.get("type") == "page"]
            if pages:
                ws_url = pages[0]["webSocketDebuggerUrl"]
                break
        except Exception:
            pass
    assert ws_url, "Chrome DevTools endpoint not reachable"

    async def run():
        async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
            mid = 0
            errs = []
            async def call(method, params=None):
                nonlocal mid
                mid += 1
                cur = mid
                await ws.send(json.dumps({{"id": cur, "method": method, "params": params or {{}}}}))
                while True:
                    m = json.loads(await ws.recv())
                    if m.get("method") == "Runtime.exceptionThrown":
                        errs.append(m["params"])
                    if m.get("id") == cur:
                        assert "error" not in m, m
                        return m.get("result", {{}})
            async def ev(expr, await_promise=False):
                r = await call("Runtime.evaluate", {{
                    "expression": expr,
                    "returnByValue": True,
                    "awaitPromise": await_promise,
                }})
                assert "exceptionDetails" not in r.get("result", {{}}), f"eval exception: {{r}}"
                return r.get("result", {{}}).get("value")

            async def wait_ready():
                for _ in range(60):
                    ok = await ev(
                        "Boolean(location.href.startsWith(" + json.dumps(base) + ") "
                        "&& document.querySelectorAll('.w-win-tab[data-window-id]').length >= 7 "
                        "&& document.querySelector('.w-win-tab.active') "
                        "&& typeof window.TMUX_RUN_CMD === 'function')"
                    )
                    if ok:
                        return
                    await asyncio.sleep(0.1)
                raise AssertionError("workspace shell did not mount")

            async def state_snap():
                return await ev("""(() => {{
                    const act = document.querySelector('.w-win-tab.active');
                    const sp = new URLSearchParams(window.location.search);
                    return {{
                        id: act?.dataset?.windowId || '',
                        label: (act?.textContent || '').trim(),
                        search: window.location.search,
                        win: sp.get('window'),
                        ch: sp.get('channel'),
                        th: sp.get('thread'),
                        feedCh: document.querySelector('[data-widget="channel-feed"]')?.dataset?.channelTag || '',
                        threadRoot: document.querySelector('[data-widget="thread"] [data-root-post]')?.dataset?.rootPost || '',
                    }};
                }})()""")

            async def open_ui_polish_thread(expected_win_name):
                for _ in range(40):
                    if await ev("Boolean(document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"ui-polish\"]'))"):
                        break
                    await asyncio.sleep(0.1)
                await ev("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"ui-polish\"]').click()")
                for _ in range(40):
                    if await ev(f"Boolean(document.querySelector('[data-post-id=\"{{root_id}}\"] .imp-feed-reply-btn'))"):
                        break
                    await asyncio.sleep(0.1)
                await ev(f"document.querySelector('[data-post-id=\"{{root_id}}\"] .imp-feed-reply-btn').click()")
                snap = {{}}
                for _ in range(40):
                    snap = await state_snap()
                    if snap["win"] == expected_win_name and snap["ch"] == "ui-polish" and snap["th"] == root_id:
                        return snap
                    await asyncio.sleep(0.1)
                raise AssertionError(f"channel/thread URL did not sync for {{expected_win_name!r}}: {{snap}}")

            async def switch_to_usage_and_reload(context):
                await ev("document.querySelector('.w-win-tab[data-window-id=\"w8\"]').click()")
                before = {{}}
                for _ in range(40):
                    before = await state_snap()
                    if before["id"] == "w8" and before["label"] == "Usage":
                        break
                    await asyncio.sleep(0.1)
                await asyncio.sleep(0.25)
                before = await state_snap()
                assert before["id"] == "w8" and before["win"] is None and before["ch"] is None and before["th"] is None, (
                    f"[{{context}}] switching to Usage left foreign query params: {{before}}"
                )
                await ev("window.__reloadMarker = 1")
                await call("Page.reload", {{"ignoreCache": False}})
                for _ in range(60):
                    if await ev("window.__reloadMarker === undefined"):
                        break
                    await asyncio.sleep(0.1)
                await wait_ready()
                await asyncio.sleep(0.35)
                after = await state_snap()
                assert after["id"] == "w8" and after["label"] == "Usage" and after["win"] is None, (
                    f"[{{context}}] reload lost active Usage window: {{after}}"
                )

            await call("Runtime.enable")
            await call("Page.enable")
            await wait_ready()

            # 1. Pre-rename persisted 'Slack' channel window (exact post-099732 live :7701 repro with ?mobsView=surfaces) -> Usage -> reload.
            await ev("window.TMUX_RUN_CMD({{ cmd: 'rename-window', target: 'w7', name: 'Slack' }})", await_promise=True)
            await ev("window.history.replaceState(window.history.state, '', '/?mobsView=surfaces')")
            await open_ui_polish_thread("Slack")
            await switch_to_usage_and_reload("persisted-Slack-window")

            # 2. Arbitrary renamed channel window ('Team Chat') -> Usage -> reload.
            await ev("window.TMUX_RUN_CMD({{ cmd: 'rename-window', target: 'w7', name: 'Team Chat' }})", await_promise=True)
            await ev("document.querySelector('.w-win-tab[data-window-id=\"w7\"]').click()")
            for _ in range(40):
                s = await state_snap()
                if s["id"] == "w7" and s["win"] == "Team Chat" and s["ch"] == "ui-polish" and s["th"] == root_id:
                    break
                await asyncio.sleep(0.1)
            assert s["id"] == "w7" and s["win"] == "Team Chat", f"expected Team Chat window URL: {{s}}"
            await switch_to_usage_and_reload("custom-renamed-channel-window")

            # 3. Canonical 'Channels' window: stale /?window=Slack&channel=ui-polish&thread=<id> deep link from Usage routes to Channels and canonicalizes URL, then switching back to Usage survives reload.
            await ev("window.TMUX_RUN_CMD({{ cmd: 'rename-window', target: 'w7', name: 'Channels' }})", await_promise=True)
            stale_url = f"{{base}}/?window=Slack&channel=ui-polish&thread={{urllib.parse.quote(root_id)}}"
            await call("Page.navigate", {{"url": stale_url}})
            await wait_ready()
            canon = {{}}
            for _ in range(50):
                canon = await state_snap()
                if canon["id"] == "w7" and canon["win"] == "Channels" and canon["ch"] == "ui-polish" and canon["th"] == root_id and canon["threadRoot"] == root_id:
                    break
                await asyncio.sleep(0.1)
            assert canon["id"] == "w7" and canon["label"] == "Channels" and canon["win"] == "Channels" and canon["ch"] == "ui-polish" and canon["th"] == root_id, (
                f"stale window=Slack deep link did not route and canonicalize to Channels: {{canon}}"
            )
            await switch_to_usage_and_reload("canonical-Channels-window")

            # 4. Bare unresolvable /?window=Slack while on Usage stays on Usage and scrubs the stale query param.
            await call("Page.navigate", {{"url": f"{{base}}/?window=Slack"}})
            await wait_ready()
            bare = {{}}
            for _ in range(30):
                bare = await state_snap()
                if bare["id"] == "w8" and bare["win"] is None:
                    break
                await asyncio.sleep(0.1)
            assert bare["id"] == "w8" and bare["label"] == "Usage" and bare["win"] is None, (
                f"bare stale window=Slack was not scrubbed on Usage: {{bare}}"
            )

            # 5. Foreign non-channel /?window=Models -> Usage -> reload strips window=Models and keeps Usage.
            await call("Page.navigate", {{"url": f"{{base}}/?window=Models"}})
            await wait_ready()
            for _ in range(30):
                if (await state_snap())["id"] == "w6":
                    break
                await asyncio.sleep(0.1)
            await ev("window.history.replaceState(window.history.state, '', '/?window=Models')")
            await switch_to_usage_and_reload("foreign-Models-window-param")

            # 6. Valid Usage deep link (?window=Usage&mode=explore&tw=6h) and legacy time-window (?window=1h&metric=tokens_all) stay intact on Usage and clear on leaving.
            await call("Page.navigate", {{"url": f"{{base}}/?window=Usage&mode=explore&tw=6h&metric=tokens_all&group=model"}})
            await wait_ready()
            await asyncio.sleep(0.25)
            u_deep = await state_snap()
            assert u_deep["id"] == "w8" and u_deep["win"] == "Usage" and "tw=6h" in u_deep["search"], (
                f"valid Usage deep link was unexpectedly stripped: {{u_deep}}"
            )
            await call("Page.navigate", {{"url": f"{{base}}/?window=1h&metric=tokens_all"}})
            await wait_ready()
            await asyncio.sleep(0.25)
            u_tw = await state_snap()
            assert u_tw["id"] == "w8" and u_tw["win"] == "1h", (
                f"legacy Usage time-window param was unexpectedly stripped: {{u_tw}}"
            )
            await ev("document.querySelector('.w-win-tab[data-window-id=\"w5\"]').click()")
            left = {{}}
            for _ in range(30):
                left = await state_snap()
                if left["id"] == "w5" and left["search"] == "":
                    break
                await asyncio.sleep(0.1)
            assert left["id"] == "w5" and left["search"] == "", f"Usage params leaked onto Agents: {{left}}"

            assert not errs, f"uncaught JS exceptions: {{errs}}"
            try:
                await call("Browser.close")
            except Exception:
                pass

    asyncio.run(run())
finally:
    try:
        p.wait(timeout=3)
    except Exception:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#
    );

    let out = tokio::process::Command::new("/usr/bin/python3")
        .args(["-c", &py, &format!("http://{addr}"), udir.path().to_str().unwrap()])
        .output()
        .await
        .expect("spawn python3 CDP check");
    srv.shutdown().await;
    if out.status.code() == Some(77) && std::env::var("IMP_REQUIRE_CDP").as_deref() != Ok("1") {
        return;
    }
    assert!(
        out.status.success(),
        "usage_reload_persistence CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn hot_reload_and_server_restart_keep_topbar_buttons_idempotent_cdp() {
    if !crate::impromptu_ui_common::require_chrome_or_skip(
        "hot_reload_and_server_restart_keep_topbar_buttons_idempotent_cdp",
    ) {
        return;
    }

    let dir = tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    upsert_test_agent(&store, "worker-a", "fast/m1", Some("task-1"));
    put_task(&store, &human, "task-1", "First task", "open");
    drop(store);

    let start_ui = |port: u16| {
        let mut cfg = ServerConfig::new(&db);
        cfg.port = port;
        cfg.hot_reload = true;
        cfg.frontend_dir = None;
        cfg
    };

    let mut srv = start_server(start_ui(0)).await.unwrap();
    let addr = srv.addr();
    let port = addr.port();
    let sig_dir = dir.path().join("signals");
    std::fs::create_dir_all(&sig_dir).unwrap();
    let udir = tempdir().unwrap();

    let py = r#"
import asyncio, json, os, subprocess, sys, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base = sys.argv[1]
udir = sys.argv[2]
sig_dir = sys.argv[3]
bar_widgets_js_path = sys.argv[4]

p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--window-size=443,862", f"--user-data-dir={udir}", "--remote-debugging-port=0",
     "about:blank"],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
ws_url = None
try:
    for _ in range(80):
        time.sleep(0.15)
        try:
            with open(f"{udir}/DevToolsActivePort") as f:
                cport = f.read().splitlines()[0].strip()
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{cport}/json").read())
            pages = [t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
            if pages:
                ws_url = pages[0]["webSocketDebuggerUrl"]
                break
        except Exception:
            pass
    assert ws_url, "Chrome DevToolsActivePort not ready"

    EXPECTED_SLOTS = [
        "plugin-controls", "pet-pill", "omni-btn", "friction-toggle",
        "inbox-toggle", "aux-toggle", "chat-btn", "quota-btn",
        "theme-toggle", "refresh", "info-btn", "settings-btn", "mobile-feedback",
    ]
    EXPECTED_BUTTONS = {
        "omni-btn": "header button.w-omni-btn",
        "friction-toggle": "header button.w-friction-toggle-btn",
        "inbox-toggle": "header button.w-inbox-toggle-btn",
        "aux-toggle": "header button.w-aux-toggle-btn",
        "chat-btn": "header button.w-chat-nav-btn",
        "quota-btn": "header button.w-quota-nav-btn",
        "theme-toggle": "header button[data-widget='theme-toggle']",
        "refresh": "header button.w-refresh-btn",
        "info-btn": "header button.w-info-btn",
        "settings-btn": "header button.w-settings-btn",
        "mobile-feedback": "header button[data-action='mobile-feedback']",
    }

    async def run():
        async with websockets.connect(ws_url, max_size=8 * 1024 * 1024) as ws:
            mid = 0
            pending = {}
            exceptions = []
            readyz_502 = False
            readyz_502_hits = 0

            async def reader():
                nonlocal readyz_502_hits
                try:
                    async for raw in ws:
                        msg = json.loads(raw)
                        if "id" in msg:
                            fut = pending.pop(msg["id"], None)
                            if fut and not fut.done():
                                fut.set_result(msg)
                            continue
                        method = msg.get("method")
                        params = msg.get("params") or {}
                        if method == "Runtime.exceptionThrown":
                            exceptions.append(params.get("exceptionDetails", {}))
                        elif method == "Fetch.requestPaused":
                            rid = params["requestId"]
                            req_url = params.get("request", {}).get("url", "")
                            if readyz_502 and "/readyz" in req_url:
                                readyz_502_hits += 1
                                await send_no_wait("Fetch.fulfillRequest", {
                                    "requestId": rid,
                                    "responseCode": 502,
                                    "responseHeaders": [{"name": "content-type", "value": "text/plain"}],
                                    "body": "",
                                })
                            else:
                                await send_no_wait("Fetch.continueRequest", {"requestId": rid})
                except Exception:
                    pass

            async def send_no_wait(method, params=None):
                nonlocal mid
                mid += 1
                await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))

            async def call(method, params=None, timeout=15.0):
                nonlocal mid
                mid += 1
                cid = mid
                fut = asyncio.get_running_loop().create_future()
                pending[cid] = fut
                await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                res = await asyncio.wait_for(fut, timeout=timeout)
                assert "error" not in res, f"{method} failed: {res}"
                return res.get("result", {})

            async def ev(expr, await_promise=False):
                r = await call("Runtime.evaluate", {
                    "expression": expr,
                    "returnByValue": True,
                    "awaitPromise": await_promise,
                })
                assert "exceptionDetails" not in r, f"eval threw: {r}"
                return r.get("result", {}).get("value")

            async def ev_safe(expr):
                try:
                    return await ev(expr)
                except Exception:
                    return None

            rtask = asyncio.create_task(reader())
            try:
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Fetch.enable", {"patterns": [{"urlPattern": "*/readyz*"}]})
                await call("Page.addScriptToEvaluateOnNewDocument", {
                    "source": """
                      window.__impRejections = [];
                      window.__impErrors = [];
                      window.__impDocToken = Math.random().toString(36).slice(2) + '-' + Date.now();
                      window.addEventListener('unhandledrejection', (e) => {
                        window.__impRejections.push(String((e.reason && (e.reason.message || e.reason)) || 'unknown'));
                      });
                      window.addEventListener('error', (e) => {
                        window.__impErrors.push(String(e.message || e.error || 'unknown'));
                      });
                    """
                })

                snap_js = f"""(() => {{
                  const hdr = document.querySelector('header');
                  const hdrRight = document.getElementById('hdrRight');
                  const rows = document.querySelectorAll('header .w-header-actions');
                  const slots = Array.from(document.querySelectorAll('header .w-header-actions > .w-rollup-slot'))
                    .map((s) => s.dataset.widgetKind || '');
                  const btnSels = {json.dumps(EXPECTED_BUTTONS)};
                  const btnCounts = {{}};
                  for (const [k, sel] of Object.entries(btnSels)) {{
                    btnCounts[k] = document.querySelectorAll(sel).length;
                  }}
                  const legacyVis = ['#sessionSelect', '#newSessionBtn', '#windowTabs', '#newWindowBtn', '#cloneWindowBtn', '#layoutSelect']
                    .filter((sel) => {{
                      const el = document.querySelector(sel);
                      return el && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0;
                    }});
                  const fl = Array.isArray(window.TMUX_FLOATING) ? window.TMUX_FLOATING : [];
                  return {{
                    token: window.__impDocToken || '',
                    href: location.href,
                    bootId: window.IMP?.state?.()?.boot_id || '',
                    hdrRightChildren: hdrRight ? hdrRight.childElementCount : -1,
                    rowCount: rows.length,
                    winBarCount: document.querySelectorAll('header #impHeaderWinBar').length,
                    slots,
                    btnCounts,
                    petBtnCount: document.querySelectorAll('header #impPetBtn').length,
                    legacyVis,
                    floatingToastSpecs: fl.filter((h) => h && typeof h === 'object' && h.kind === 'toast').length,
                    floatingUpdateSpecs: fl.filter((h) => h && typeof h === 'object' && h.kind === 'update-pill').length,
                    floatingBarCleanups: fl.filter((h) => typeof h === 'function' && h.__impBarCleanup).length,
                    floatingPaletteHooks: fl.filter((h) => typeof h === 'function' && h.__impPaletteHook).length,
                    hasBarData: typeof window.IMP_PLUGIN_BAR_DATA === 'function',
                    rejections: (window.__impRejections || []).slice(),
                    errors: (window.__impErrors || []).slice(),
                  }};
                }})()"""

                async def wait_settled(prev_token=None, expect_boot_diff=None, timeout_s=20.0):
                    deadline = time.monotonic() + timeout_s
                    last = None
                    while time.monotonic() < deadline:
                        s = await ev_safe(snap_js)
                        last = s
                        if (
                            s
                            and s["token"]
                            and (prev_token is None or s["token"] != prev_token)
                            and s["bootId"]
                            and (expect_boot_diff is None or s["bootId"] != expect_boot_diff)
                            and s["hasBarData"]
                            and s["rowCount"] == 1
                            and s["winBarCount"] == 1
                            and all(s["btnCounts"].get(k) == 1 for k in EXPECTED_BUTTONS)
                            and s["petBtnCount"] == 1
                        ):
                            return s
                        await asyncio.sleep(0.15)
                    raise AssertionError(f"topbar did not settle: prev={prev_token} diff_boot={expect_boot_diff} last={last}")

                def assert_exact_1x(s, label):
                    assert s["rowCount"] == 1, f"[{label}] duplicate .w-header-actions: {s}"
                    assert s["hdrRightChildren"] == 1, f"[{label}] stray #hdrRight children: {s}"
                    assert s["winBarCount"] == 1, f"[{label}] expected 1 #impHeaderWinBar: {s}"
                    assert s["slots"] == EXPECTED_SLOTS, f"[{label}] unexpected slots: {s['slots']}"
                    for k in EXPECTED_BUTTONS:
                        assert s["btnCounts"][k] == 1, f"[{label}] {k} count != 1: {s['btnCounts']}"
                    assert s["petBtnCount"] == 1, f"[{label}] petBtnCount != 1: {s}"
                    assert s["legacyVis"] == [], f"[{label}] legacy header controls visible: {s['legacyVis']}"
                    assert s["floatingToastSpecs"] == 1, f"[{label}] toast floating spec dup: {s}"
                    assert s["floatingUpdateSpecs"] == 1, f"[{label}] update-pill floating spec dup: {s}"
                    assert s["floatingBarCleanups"] == 1, f"[{label}] bar cleanup hook dup: {s}"
                    assert s["rejections"] == [], f"[{label}] unhandled rejections: {s['rejections']}"
                    assert s["errors"] == [], f"[{label}] uncaught errors: {s['errors']}"

                async def assert_clicks_work(label):
                    res = await ev("""(() => {
                      const before = document.documentElement.getAttribute('data-theme') || '';
                      const tbtn = document.querySelector("header button[data-widget='theme-toggle']");
                      tbtn.click();
                      const after = document.documentElement.getAttribute('data-theme') || '';
                      tbtn.click();
                      const ibtn = document.querySelector('header button.w-info-btn');
                      ibtn.click();
                      const infoOpen = Boolean(document.querySelector('[data-info-dialog="1"]'));
                      document.querySelector('imp-popup.is-open .imp-popup-close')?.click();
                      return { before, after, infoOpen };
                    })()""")
                    assert res["before"] != res["after"], f"[{label}] theme-toggle click dead: {res}"
                    assert res["infoOpen"], f"[{label}] info-btn click dead: {res}"

                restart_idx = 0
                async def trigger_real_server_restart():
                    nonlocal restart_idx
                    restart_idx += 1
                    req = os.path.join(sig_dir, f"restart_req_{restart_idx}")
                    done = os.path.join(sig_dir, f"restart_done_{restart_idx}")
                    with open(req, "w") as f:
                        f.write("1")
                    deadline = time.monotonic() + 15.0
                    while time.monotonic() < deadline:
                        if os.path.exists(done):
                            return
                        await asyncio.sleep(0.05)
                    raise AssertionError(f"server restart {restart_idx} timed out")

                bar_widgets_js = open(bar_widgets_js_path, "r", encoding="utf-8").read()

                for (vp_name, width, height, is_mobile) in [
                    ("mobile_443x862", 443, 862, True),
                    ("desktop_1440x900", 1440, 900, False),
                ]:
                    await call("Emulation.setDeviceMetricsOverride", {
                        "width": width, "height": height,
                        "deviceScaleFactor": 2 if is_mobile else 1,
                        "mobile": is_mobile, "hasTouch": is_mobile,
                    })
                    await call("Page.navigate", {"url": f"{base}/?window=Slack&channel=general"})
                    s = await wait_settled()
                    assert_exact_1x(s, f"{vp_name}:initial")

                    # 1. Inject duplicate slots, duplicate inner button, stray row, and duplicate
                    #    mountRollup items + re-run bar_widgets.js; assert strict 1x pruning & live clicks.
                    await ev(f"""(() => {{
                      const hdrRight = document.getElementById('hdrRight');
                      const row = hdrRight.querySelector(':scope > .w-header-actions');
                      const chatSlot = row.querySelector('[data-widget-kind="chat-btn"]');
                      chatSlot.appendChild(chatSlot.querySelector('button').cloneNode(true));
                      row.appendChild(chatSlot.cloneNode(true));
                      const strayRow = row.cloneNode(true);
                      hdrRight.appendChild(strayRow);
                      const strayBtn = document.createElement('button');
                      strayBtn.type = 'button';
                      strayBtn.textContent = 'stray';
                      hdrRight.appendChild(strayBtn);
                      const infoBtn = row.querySelector('button.w-info-btn');
                      infoBtn.onclick = null;
                      window.TMUX_RERENDER();
                      window.IMP_REFRESH_HEADER_ACTIONS?.();
                      const tmp = document.createElement('div');
                      window.IMP_BAR.mountRollup(tmp, [
                        {{ id: 'x', kind: 'chat-btn' }},
                        {{ id: 'x', kind: 'chat-btn' }},
                        {{ id: 'y', kind: 'quota-btn' }},
                      ], {{}}, {{ preserveDom: true }});
                      if (tmp.childElementCount !== 2) {{
                        throw new Error('mountRollup failed to dedup items: ' + tmp.childElementCount);
                      }}
                    }})()""")
                    s = await ev(snap_js)
                    assert_exact_1x(s, f"{vp_name}:after_dup_prune")
                    await assert_clicks_work(f"{vp_name}:after_dup_prune")

                    # Re-evaluating bar_widgets.js bridge must not duplicate TMUX_FLOATING entries or buttons.
                    await ev(f"(0, eval)({json.dumps(bar_widgets_js)});")
                    await asyncio.sleep(0.2)
                    s = await wait_settled()
                    assert_exact_1x(s, f"{vp_name}:after_bridge_reeval")

                    # 2. Simulate 3x consecutive SSE ready reconnects (same boot_id) + rerenders.
                    for i in range(3):
                        await ev("""(() => {
                          window.dispatchEvent(new CustomEvent('imp-server-ready'));
                          window.dispatchEvent(new CustomEvent('imp-update-status', { detail: window.IMP.state().update_status || null }));
                          window.IMP_REFRESH_HEADER_ACTIONS?.();
                          window.TMUX_RERENDER?.();
                        })()""")
                        await ev("window.IMP.refresh()", await_promise=True)
                        s = await ev(snap_js)
                        assert_exact_1x(s, f"{vp_name}:reconnect_{i+1}")

                    # 3. Trigger Hot Reload Frontend 3x consecutively (first one gates behind a brief /readyz 502).
                    for i in range(3):
                        prev_tok = s["token"]
                        if i == 0:
                            readyz_502 = True
                            readyz_502_hits = 0
                        await ev_safe("void window.IMP_PLUGIN_BAR_DATA().hotReloadFrontend()")
                        if i == 0:
                            for _ in range(30):
                                if readyz_502_hits >= 2:
                                    break
                                await asyncio.sleep(0.05)
                            assert readyz_502_hits >= 1, f"[{vp_name}] hardRefreshApp did not probe /readyz"
                            still_tok = await ev_safe("window.__impDocToken")
                            assert still_tok == prev_tok, f"[{vp_name}] navigated while /readyz returned 502!"
                            readyz_502 = False
                        s = await wait_settled(prev_token=prev_tok)
                        assert_exact_1x(s, f"{vp_name}:hot_reload_{i+1}")
                    await assert_clicks_work(f"{vp_name}:after_3x_hot_reload")

                    # 4. Real server restart (new boot_id on same port) -> SSE ready reconnect reloads cleanly once.
                    prev_tok = s["token"]
                    prev_boot = s["bootId"]
                    await trigger_real_server_restart()
                    s = await wait_settled(prev_token=prev_tok, expect_boot_diff=prev_boot, timeout_s=25.0)
                    assert_exact_1x(s, f"{vp_name}:after_server_restart")
                    await assert_clicks_work(f"{vp_name}:after_server_restart")

                assert not exceptions, f"CDP Runtime.exceptionThrown: {exceptions}"
                try:
                    await call("Browser.close", timeout=3.0)
                except Exception:
                    pass
            finally:
                rtask.cancel()

    asyncio.run(run())
finally:
    try:
        p.wait(timeout=3)
    except Exception:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#;

    let bar_widgets_js = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets/dist/bar_widgets.js")
        .to_string_lossy()
        .to_string();
    let mut child = tokio::process::Command::new("/usr/bin/python3")
        .args([
            "-c",
            py,
            &format!("http://{addr}"),
            udir.path().to_str().unwrap(),
            sig_dir.to_str().unwrap(),
            &bar_widgets_js,
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn python3 CDP check");

    let mut handled_restart = 0usize;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        if let Some(st) = child.try_wait().expect("poll python3") {
            break st;
        }
        let next_idx = handled_restart + 1;
        let req_path = sig_dir.join(format!("restart_req_{next_idx}"));
        if req_path.exists() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv.shutdown()).await;
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            let mut restarted = None;
            for _ in 0..20 {
                match start_server(start_ui(port)).await {
                    Ok(s) => {
                        restarted = Some(s);
                        break;
                    }
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
                }
            }
            srv = restarted.expect("rebind restarted UI server on same port");
            std::fs::write(sig_dir.join(format!("restart_done_{next_idx}")), "ok").unwrap();
            handled_restart = next_idx;
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            panic!("hot_reload_and_server_restart_keep_topbar_buttons_idempotent_cdp timed out");
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };

    let mut stdout = String::new();
    let mut stderr = String::new();
    if let Some(mut o) = child.stdout.take() {
        use tokio::io::AsyncReadExt;
        let _ = o.read_to_string(&mut stdout).await;
    }
    if let Some(mut e) = child.stderr.take() {
        use tokio::io::AsyncReadExt;
        let _ = e.read_to_string(&mut stderr).await;
    }
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv.shutdown()).await;
    if status.code() == Some(77) && std::env::var("IMP_REQUIRE_CDP").as_deref() != Ok("1") {
        return;
    }
    assert!(
        status.success(),
        "hot_reload_and_server_restart CDP test failed (restarts={handled_restart}):\nstdout={stdout}\nstderr={stderr}"
    );
    assert_eq!(handled_restart, 2, "expected 1 real restart per viewport");
}

#[tokio::test]
async fn transient_palette_import_failure_recovers_without_rejections_or_duplicates_cdp() {
    if !crate::impromptu_ui_common::require_chrome_or_skip(
        "transient_palette_import_failure_recovers_without_rejections_or_duplicates_cdp",
    ) {
        return;
    }

    let dir = tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    upsert_test_agent(&store, "worker-a", "fast/m1", Some("task-1"));
    put_task(&store, &human, "task-1", "First task", "open");
    drop(store);

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.hot_reload = true;
    cfg.frontend_dir = None;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let udir = tempdir().unwrap();

    let py = r#"
import asyncio, json, subprocess, sys, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

base = sys.argv[1]
udir = sys.argv[2]

p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--window-size=443,862", f"--user-data-dir={udir}", "--remote-debugging-port=0",
     "about:blank"],
    stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
)
ws_url = None
try:
    for _ in range(80):
        time.sleep(0.15)
        try:
            with open(f"{udir}/DevToolsActivePort") as f:
                cport = f.read().splitlines()[0].strip()
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{cport}/json").read())
            pages = [t for t in targets if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
            if pages:
                ws_url = pages[0]["webSocketDebuggerUrl"]
                break
        except Exception:
            pass
    assert ws_url, "Chrome DevToolsActivePort not ready"

    async def run():
        async with websockets.connect(ws_url, max_size=8 * 1024 * 1024) as ws:
            mid = 0
            pending = {}
            exceptions = []
            outage = True
            palette_urls = []
            bar_urls = []
            palette_inits = []
            bar_inits = []
            palette_502 = 0
            bar_502 = 0
            readyz_502 = 0

            async def send_no_wait(method, params=None):
                nonlocal mid
                mid += 1
                await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))

            async def reader():
                nonlocal palette_502, bar_502, readyz_502
                try:
                    async for raw in ws:
                        msg = json.loads(raw)
                        if "id" in msg:
                            fut = pending.pop(msg["id"], None)
                            if fut and not fut.done():
                                fut.set_result(msg)
                            continue
                        method = msg.get("method")
                        params = msg.get("params") or {}
                        if method == "Runtime.exceptionThrown":
                            exceptions.append(params.get("exceptionDetails", {}))
                        elif method == "Network.requestWillBeSent" and outage:
                            req_url = params.get("request", {}).get("url", "")
                            init_type = (params.get("initiator") or {}).get("type", "")
                            if "/widgets/palette/index.js" in req_url:
                                palette_inits.append(init_type)
                            elif "/widgets/bar/index.js" in req_url:
                                bar_inits.append(init_type)
                        elif method == "Fetch.requestPaused":
                            rid = params["requestId"]
                            req_url = params.get("request", {}).get("url", "")
                            if "/widgets/palette/index.js" in req_url:
                                palette_urls.append(req_url)
                                if outage:
                                    palette_502 += 1
                                    await send_no_wait("Fetch.fulfillRequest", {
                                        "requestId": rid, "responseCode": 502,
                                        "responseHeaders": [{"name": "content-type", "value": "text/plain"}],
                                        "body": "",
                                    })
                                    continue
                            elif "/widgets/bar/index.js" in req_url:
                                bar_urls.append(req_url)
                                if outage:
                                    bar_502 += 1
                                    await send_no_wait("Fetch.fulfillRequest", {
                                        "requestId": rid, "responseCode": 502,
                                        "responseHeaders": [{"name": "content-type", "value": "text/plain"}],
                                        "body": "",
                                    })
                                    continue
                            elif "/readyz" in req_url and outage:
                                readyz_502 += 1
                                await send_no_wait("Fetch.fulfillRequest", {
                                    "requestId": rid, "responseCode": 502,
                                    "responseHeaders": [{"name": "content-type", "value": "text/plain"}],
                                    "body": "",
                                })
                                continue
                            await send_no_wait("Fetch.continueRequest", {"requestId": rid})
                except Exception:
                    pass

            async def call(method, params=None, timeout=15.0):
                nonlocal mid
                mid += 1
                cid = mid
                fut = asyncio.get_running_loop().create_future()
                pending[cid] = fut
                await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                res = await asyncio.wait_for(fut, timeout=timeout)
                assert "error" not in res, f"{method} failed: {res}"
                return res.get("result", {})

            async def ev(expr, await_promise=False):
                r = await call("Runtime.evaluate", {
                    "expression": expr,
                    "returnByValue": True,
                    "awaitPromise": await_promise,
                })
                assert "exceptionDetails" not in r, f"eval threw: {r}"
                return r.get("result", {}).get("value")

            rtask = asyncio.create_task(reader())
            try:
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Network.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 862, "deviceScaleFactor": 2,
                    "mobile": True, "hasTouch": True,
                })
                await call("Fetch.enable", {
                    "patterns": [
                        {"urlPattern": "*/widgets/palette/index.js*"},
                        {"urlPattern": "*/widgets/bar/index.js*"},
                        {"urlPattern": "*/readyz*"},
                    ]
                })
                await call("Page.addScriptToEvaluateOnNewDocument", {
                    "source": """
                      window.__impRejections = [];
                      window.addEventListener('unhandledrejection', (e) => {
                        window.__impRejections.push(String((e.reason && (e.reason.message || e.reason)) || 'unknown'));
                      });
                    """
                })

                await call("Page.navigate", {"url": f"{base}/?window=Slack&channel=general"})

                # Wait until both dynamic imports hit 502 and back off onto /readyz.
                # Note: <head> also emits <link rel="modulepreload"> for both modules, so the
                # initial outage may see 1 parser/preload fetch plus 1 script import() fetch each.
                deadline = time.monotonic() + 10.0
                while time.monotonic() < deadline:
                    if (
                        palette_502 >= 1
                        and bar_502 >= 1
                        and readyz_502 >= 1
                        and "script" in palette_inits
                        and "script" in bar_inits
                    ):
                        break
                    await asyncio.sleep(0.05)
                assert palette_502 >= 1 and bar_502 >= 1 and readyz_502 >= 1, (
                    f"expected 502 outage hits: palette={palette_502} bar={bar_502} readyz={readyz_502} "
                    f"palette_inits={palette_inits} bar_inits={bar_inits}"
                )
                palette_before = palette_502
                bar_before = bar_502

                # Spam 6 rerenders during the outage (reproducing the 10x rejection storm).
                during = await ev("""(() => {
                  for (let i = 0; i < 6; i += 1) window.TMUX_RERENDER?.();
                  const hasWinBar = document.body.classList.contains('has-window-bar');
                  const legacyVis = ['#sessionSelect', '#newSessionBtn', '#windowTabs', '#newWindowBtn', '#cloneWindowBtn', '#layoutSelect']
                    .filter((sel) => {
                      const el = document.querySelector(sel);
                      return el && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().width > 0;
                    });
                  return { hasWinBar, legacyVis, rejections: window.__impRejections.slice() };
                })()""")
                await asyncio.sleep(0.35)
                assert palette_502 == palette_before and palette_502 <= 2, (
                    f"palette import flooded during /readyz 502: before={palette_before} after={palette_502} "
                    f"urls={palette_urls} inits={palette_inits}"
                )
                assert bar_502 == bar_before and bar_502 <= 2, (
                    f"bar import flooded during /readyz 502: before={bar_before} after={bar_502} "
                    f"urls={bar_urls} inits={bar_inits}"
                )
                assert palette_inits.count("script") == 1 and all(
                    t in ("parser", "preload", "script") for t in palette_inits
                ), f"unexpected palette 502 initiators: {palette_inits} urls={palette_urls}"
                assert bar_inits.count("script") == 1 and all(
                    t in ("parser", "preload", "script") for t in bar_inits
                ), f"unexpected bar 502 initiators: {bar_inits} urls={bar_urls}"
                assert not any("_imp_retry=" in u for u in palette_urls), (
                    f"palette retried before /readyz recovered: {palette_urls}"
                )
                assert not any("_imp_retry=" in u for u in bar_urls), (
                    f"bar retried before /readyz recovered: {bar_urls}"
                )
                assert during["rejections"] == [], f"unhandled rejections during outage: {during}"
                if during["hasWinBar"]:
                    assert during["legacyVis"] == [], f"legacy header buttons leaked while bar loading: {during}"

                # Lift outage -> /readyz returns 200 -> cache-busted retry recovers cleanly once.
                outage = False
                recovered = None
                deadline = time.monotonic() + 15.0
                while time.monotonic() < deadline:
                    recovered = await ev("""(() => ({
                      omniBtns: document.querySelectorAll('header button.w-omni-btn').length,
                      chatBtns: document.querySelectorAll('header button.w-chat-nav-btn').length,
                      quotaBtns: document.querySelectorAll('header button.w-quota-nav-btn').length,
                      themeBtns: document.querySelectorAll("header button[data-widget='theme-toggle']").length,
                      rows: document.querySelectorAll('header .w-header-actions').length,
                      winBars: document.querySelectorAll('header #impHeaderWinBar').length,
                      mobileOmnis: document.querySelectorAll('#floatingLayer [data-mobile-omni="1"]').length,
                      rejections: window.__impRejections.slice(),
                    }))()""")
                    if (
                        recovered["omniBtns"] == 1
                        and recovered["chatBtns"] == 1
                        and recovered["quotaBtns"] == 1
                        and recovered["winBars"] == 1
                    ):
                        break
                    await asyncio.sleep(0.1)

                assert recovered and recovered["omniBtns"] == 1, f"palette did not recover: {recovered} urls={palette_urls}"
                assert recovered["chatBtns"] == 1 and recovered["quotaBtns"] == 1 and recovered["themeBtns"] == 1, recovered
                assert recovered["rows"] == 1 and recovered["winBars"] == 1, recovered
                assert recovered["mobileOmnis"] <= 1, f"duplicate mobile omni widget: {recovered}"
                assert recovered["rejections"] == [], f"unhandled rejections after recovery: {recovered}"
                assert any("_imp_retry=" in u for u in palette_urls), f"expected cache-busted palette retry: {palette_urls}"
                assert any("_imp_retry=" in u for u in bar_urls), f"expected cache-busted bar retry: {bar_urls}"

                cmd_count = await ev("(async () => (await window.IMP_COMMANDS.listCommands('')).length)()", await_promise=True)
                assert cmd_count > 0, f"recovered command palette returned 0 commands"
                assert not exceptions, f"CDP Runtime.exceptionThrown: {exceptions}"
                try:
                    await call("Browser.close", timeout=3.0)
                except Exception:
                    pass
            finally:
                rtask.cancel()

    asyncio.run(run())
finally:
    try:
        p.wait(timeout=3)
    except Exception:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#;

    let out = tokio::process::Command::new("/usr/bin/python3")
        .args(["-c", py, &format!("http://{addr}"), udir.path().to_str().unwrap()])
        .output()
        .await
        .expect("spawn python3 CDP check");
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), srv.shutdown()).await;
    if out.status.code() == Some(77) && std::env::var("IMP_REQUIRE_CDP").as_deref() != Ok("1") {
        return;
    }
    assert!(
        out.status.success(),
        "transient_palette_import_failure CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
