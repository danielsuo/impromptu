use crate::common::*;
use impromptu_store::{Caller, CommitOp, Handle};
use impromptu_store::{apply_tags, ApplyTagsReq};
use std::collections::HashSet;

#[tokio::test]
async fn api_feed_cursor_pagination_beyond_global_500_cap() {
    let u = Ui::start_seeded(
        "api_feed_paging.db",
        |s, _| {
            let caller = Caller::new("alice");
            let mut root_65_id = String::new();
            // Seed 65 posts in #feedtest.
            for i in 1..=65 {
                let id = format!("fp-{i:03}");
                let res = s
                    .commit(
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(id.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:alice".into(),
                            body: json!({
                                "text": format!("Feedtest post #{i:02}"),
                                "author": "alice"
                            }),
                        }],
                    )
                    .unwrap();
                let node_id = res.nodes[0].id.clone();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: node_id.clone(),
                        add: vec!["feedtest".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
                if i == 65 {
                    root_65_id = node_id;
                }
            }
            // Seed 60 replies onto post #65.
            for r in 1..=60 {
                let rid = format!("fr-{r:03}");
                s.commit(
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:bob".into(),
                            body: json!({
                                "text": format!("Thread reply #{r:02}"),
                                "author": "bob",
                                "reply_to": root_65_id
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "agent:bob".into(),
                            src: rid.clone(),
                            dst: Handle::Node(root_65_id.clone()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            }
            // Push all #feedtest posts outside /api/state's global 500-node slice.
            let ops: Vec<CommitOp> = (1..=520)
                .map(|t| CommitOp::PutNode {
                    id: Some(format!("noise-{t:04}")),
                    tags: vec!["task".into()],
                    owner: "agent:alice".into(),
                    body: json!({"title": format!("Noise task {t}")}),
                })
                .collect();
            s.commit(&[], &ops).unwrap();
        },
        |c| c,
    )
    .await;

    // Verify /api/state missed the older #feedtest posts due to the 500-node global cap.
    let state = u.req("GET", "/api/state", None, 200).await;
    let state_feed_count = state["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["id"].as_str().is_some_and(|id| id.starts_with("fp-")))
        .count();
    assert_eq!(
        state_feed_count, 0,
        "expected #feedtest to be pushed out of global 500 cap"
    );

    // Walk /api/feed backwards with limit=25 across all 65 posts.
    let mut collected: Vec<String> = Vec::new();
    let mut cursor: Option<(i64, String)> = None;
    let mut pages = 0usize;
    loop {
        let path = match cursor {
            Some((ts, ref bid)) => {
                format!("/api/feed?channel=feedtest&limit=25&before_ts={ts}&before_id={bid}")
            }
            None => "/api/feed?channel=feedtest&limit=25".to_string(),
        };
        let page = u.req("GET", &path, None, 200).await;
        assert_eq!(page["ok"], json!(true));
        assert_eq!(page["channel"], json!("feedtest"));
        let posts = page["posts"].as_array().unwrap();
        let page_ids: Vec<String> = posts
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        pages += 1;
        let mut next = page_ids;
        next.extend(collected);
        collected = next;
        let has_more = page["has_more"].as_bool().unwrap();
        if !has_more {
            break;
        }
        let nc = &page["next_cursor"];
        cursor = Some((
            nc["before_ts"].as_i64().unwrap(),
            nc["before_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(pages, 3);
    assert_eq!(collected.len(), 65);
    let unique: HashSet<&String> = collected.iter().collect();
    assert_eq!(unique.len(), 65);
    assert_eq!(collected.first().unwrap(), "fp-001");
    assert_eq!(collected.last().unwrap(), "fp-065");

    // Tag a post with `feedalias` and merge `feedalias` -> `feedtest` in place.
    u.req(
        "POST",
        "/api/tags/apply",
        Some(r#"{"node_id":"fp-065","add":["feedalias"]}"#),
        200,
    )
    .await;
    u.req(
        "POST",
        "/api/tags/merge",
        Some(r#"{"source_tag":"feedalias","target_tag":"feedtest"}"#),
        200,
    )
    .await;
    // Merged source tag `feedalias` is drained in place while canonical `#feedtest` keeps newest 10.
    let alias_page = u
        .req("GET", "/api/feed?channel=%23feedalias&limit=10", None, 200)
        .await;
    assert_eq!(alias_page["posts"].as_array().unwrap().len(), 0);
    let canon_page = u
        .req("GET", "/api/feed?channel=%23feedtest&limit=10", None, 200)
        .await;
    assert_eq!(canon_page["channel"], json!("feedtest"));
    assert_eq!(canon_page["posts"].as_array().unwrap().len(), 10);
    assert_eq!(canon_page["has_more"], json!(true));

    // Thread pagination walks all 60 replies on fp-065.
    let mut rep_collected: Vec<String> = Vec::new();
    let mut rep_cursor: Option<(i64, String)> = None;
    let mut rep_pages = 0usize;
    loop {
        let path = match rep_cursor {
            Some((ts, ref bid)) => {
                format!("/api/feed?thread_root_id=fp-065&limit=25&before_ts={ts}&before_id={bid}")
            }
            None => "/api/feed?thread_root_id=fp-065&limit=25".to_string(),
        };
        let page = u.req("GET", &path, None, 200).await;
        let reps = page["replies"].as_array().unwrap();
        let ids: Vec<String> = reps
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        rep_pages += 1;
        let mut next = ids;
        next.extend(rep_collected);
        rep_collected = next;
        if !page["has_more"].as_bool().unwrap() {
            break;
        }
        let nc = &page["next_cursor"];
        rep_cursor = Some((
            nc["before_ts"].as_i64().unwrap(),
            nc["before_id"].as_str().unwrap().to_string(),
        ));
    }
    assert_eq!(rep_pages, 3);
    assert_eq!(rep_collected.len(), 60);
    assert_eq!(rep_collected.first().unwrap(), "fr-001");
    assert_eq!(rep_collected.last().unwrap(), "fr-060");

    // Missing thread root returns 404.
    u.req("GET", "/api/feed?thread_root_id=missing-node", None, 404)
        .await;
    u.end().await;
}

#[tokio::test]
async fn feed_scroll_bottom_anchored_eager_paging_ptr_and_jump_cdp() {
    if !require_chrome_or_skip("feed_scroll_test") {
        return;
    }

    let u = Ui::start_seeded(
        "feed_scroll_cdp.db",
        |s, _| {
            let caller = Caller::new("alice");
            for i in 1..=75 {
                let id = format!("gen-{i:03}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("Feed message #{i:02} with enough text for scrolling verification."),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["general".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for r in 1..=60 {
                let rid = format!("gen75-rep-{r:03}");
                s.commit(
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:bob".into(),
                            body: json!({
                                "text": format!("Thread reply #{r:02} for bottom anchor and paging test."),
                                "author": "bob",
                                "reply_to": "gen-075"
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "agent:bob".into(),
                            src: rid.clone(),
                            dst: Handle::Node("gen-075".into()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            }
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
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
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=8.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < deadline:
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})

                # Switch to Slack workspace tab.
                await wait_until("Array.from(document.querySelectorAll('.w-win-tab')).some(b => b.textContent.includes('Channels'))")
                await eval_js("Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent.includes('Channels')).click()")

                # 1. Verify feed starts bottom-anchored showing gen-075 and Jump-to-Bottom is hidden.
                await wait_until("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    return l && l.querySelector('[data-post-id="gen-075"]') && l.scrollHeight > l.clientHeight;
                })()""")
                await asyncio.sleep(0.2)
                s0 = await eval_js("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    return {
                        distBottom: l.scrollHeight - l.scrollTop - l.clientHeight,
                        scrollTop: l.scrollTop,
                        count: l.querySelectorAll('[data-post-id]').length,
                        jumpHidden: btn ? btn.classList.contains('hidden') : null,
                    };
                })()""")
                assert s0["distBottom"] <= 28, f"Expected bottom-anchored start, got {s0}"
                assert s0["jumpHidden"] is True, f"Jump button should start hidden at bottom: {s0}"
                assert s0["count"] == 30, f"Expected initial 30-post window, got {s0}"

                # 2. Scroll up slightly -> triggers immediate eager upward history paging & shows Jump-to-Bottom!
                await eval_js("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    l.scrollTop = Math.max(0, l.scrollTop - 160);
                    l.dispatchEvent(new Event('scroll'));
                })()""")
                await wait_until("document.querySelectorAll('[data-mf-scroller] [data-post-id]').length >= 60")
                s_up = await eval_js("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    return {
                        count: l.querySelectorAll('[data-post-id]').length,
                        distBottom: l.scrollHeight - l.scrollTop - l.clientHeight,
                        jumpHidden: btn ? btn.classList.contains('hidden') : null,
                        hasOlder: Boolean(l.querySelector('[data-post-id="gen-020"]')),
                    };
                })()""")
                assert s_up["hasOlder"] is True, f"Expected eager older page loaded: {s_up}"
                assert s_up["distBottom"] > 72, f"Expected viewport to stay scrolled up without jumping to bottom: {s_up}"
                assert s_up["jumpHidden"] is False, f"Expected Jump-to-Bottom button visible when scrolled up: {s_up}"

                # 3. Incoming new post while scrolled up MUST NOT snap viewport to bottom & increments unseen badge!
                await eval_js("""(async () => {
                    const r = await fetch('/api/node', {
                        method: 'POST',
                        headers: {'Content-Type': 'application/json'},
                        body: JSON.stringify({kind: 'post', body: {text: 'Incoming SSE post #76', author: 'alice'}})
                    }).then(x => x.json());
                    await fetch('/api/tags/apply', {
                        method: 'POST',
                        headers: {'Content-Type': 'application/json'},
                        body: JSON.stringify({node_id: r.node.id, add: ['general']})
                    });
                })()""")
                await wait_until("Array.from(document.querySelectorAll('[data-mf-scroller] [data-post-id]')).some(el => el.textContent.includes('Incoming SSE post #76'))")
                s_sse = await eval_js("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    const cs = btn ? getComputedStyle(btn) : null;
                    return {
                        distBottom: l.scrollHeight - l.scrollTop - l.clientHeight,
                        btnText: btn ? btn.textContent : '',
                        jumpHidden: btn ? btn.classList.contains('hidden') : null,
                        jumpFgDistinct: Boolean(cs && cs.color !== cs.backgroundColor),
                    };
                })()""")
                assert s_sse["distBottom"] > 72, f"SSE update hijacked scroll position back to bottom: {s_sse}"
                assert "1 new" in s_sse["btnText"] and s_sse["jumpFgDistinct"], f"Expected unseen badge on jump button: {s_sse}"

                # 4. Under prefers-reduced-motion: reduce, transitions are disabled and Jump-to-Bottom scrolls cleanly.
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
                rm_scroll = await eval_js("""(() => {
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return {
                        btnDur: btn ? getComputedStyle(btn).transitionDuration : '',
                        ptrDur: ptr ? getComputedStyle(ptr).transitionDuration : '',
                    };
                })()""")
                assert float(rm_scroll["btnDur"].rstrip("s")) <= 1e-5 and float(rm_scroll["ptrDur"].rstrip("s")) <= 1e-5, rm_scroll
                await eval_js("document.querySelector('[data-widget=\"channel-feed\"] [data-mf-jump-latest]').click()")
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]})
                await wait_until("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    return l && (l.scrollHeight - l.scrollTop - l.clientHeight) <= 28 && btn.classList.contains('hidden');
                })()""")

                # 5. Open thread on gen-075 -> starts anchored at bottom showing gen75-rep-060, eager paging works!
                await eval_js("document.querySelector('[data-post-id=\"gen-075\"]').click()")
                await wait_until("Boolean(document.querySelector('[data-mf-scroller] [data-reply-id=\"gen75-rep-060\"]'))")
                await asyncio.sleep(0.15)
                t0 = await eval_js("""(() => {
                    const s = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    return {
                        distBottom: s.scrollHeight - s.scrollTop - s.clientHeight,
                        count: s.querySelectorAll('[data-reply-id]').length,
                        jumpHidden: btn ? btn.classList.contains('hidden') : null,
                    };
                })()""")
                assert t0["distBottom"] <= 28 and t0["jumpHidden"] is True, f"Thread should start at bottom: {t0}"
                assert t0["count"] == 50, f"Thread initial page should be 50 replies: {t0}"

                await eval_js("""(() => {
                    const s = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    s.scrollTop = Math.max(0, s.scrollTop - 160);
                    s.dispatchEvent(new Event('scroll'));
                })()""")
                await wait_until("Boolean(document.querySelector('[data-widget=\"thread\"] [data-mf-scroller] [data-reply-id=\"gen75-rep-001\"]'))")
                t_up = await eval_js("""(() => {
                    const s = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const btn = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    return {
                        distBottom: s.scrollHeight - s.scrollTop - s.clientHeight,
                        jumpHidden: btn ? btn.classList.contains('hidden') : null,
                    };
                })()""")
                assert t_up["distBottom"] > 72 and t_up["jumpHidden"] is False, f"Thread scroll position & jump button failed: {t_up}"
                await eval_js("document.querySelector('[data-widget=\"thread\"] [data-mf-jump-latest]').click()")
                await wait_until("""(() => {
                    const s = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    return s && (s.scrollHeight - s.scrollTop - s.clientHeight) <= 28;
                })()""")

                # 6. Mobile viewport (390x844, dark theme) + touch pull-to-refresh at top of channel feed.
                await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True})
                await eval_js("document.querySelector('[data-action=\"channel-nav-back\"]').click()")
                await wait_until("document.body.classList.contains('is-slack-mobile-nav') && Boolean(document.querySelector('[data-widget=\"channel-feed\"] [data-mf-scroller]'))")
                await asyncio.sleep(0.15)

                await eval_js("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    l.scrollTop = 0;
                    l.dispatchEvent(new Event('scroll'));
                })()""")
                await wait_until("Boolean(document.querySelector('[data-mf-scroller] [data-post-id=\"gen-001\"]'))")
                await eval_js("""(async () => {
                    window.__feedCalls = [];
                    const origFetch = window.fetch.bind(window);
                    window.fetch = (...args) => {
                        if (String(args[0]).includes('/api/feed')) window.__feedCalls.push(String(args[0]));
                        return origFetch(...args);
                    };
                    const l = document.querySelector('[data-mf-scroller]');
                    l.scrollTop = 0;
                    l.dispatchEvent(new Event('scroll'));
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                })()""")
                await wait_until("""(() => {
                    const l = document.querySelector('[data-mf-scroller]');
                    if (!l) return false;
                    if (l.scrollTop > 1) { l.scrollTop = 0; return false; }
                    return true;
                })()""")
                box = await eval_js("""(() => {
                    const r = document.querySelector('[data-mf-scroller]').getBoundingClientRect();
                    return {x: Math.round(r.left + r.width / 2), y: Math.round(r.top + 40)};
                })()""")
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": box["x"], "y": box["y"], "id": 1}]})
                for step in range(1, 8):
                    await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": box["x"], "y": box["y"] + step * 20, "id": 1}]})
                    await asyncio.sleep(0.02)
                ptr_seen = await wait_until("Boolean(document.querySelector('[data-widget=\"channel-feed\"] .imp-ptr')?.classList.contains('is-ready'))")
                assert ptr_seen is True, "Expected pull-to-refresh indicator ready state on touch pull"
                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                await wait_until("window.__feedCalls.some(u => u.includes('/api/feed?') && !u.includes('before_ts='))")

                # Verify SSE incoming post #77 also renders cleanly while scrolled up.
                await eval_js("""(async () => {
                    const r = await fetch('/api/node', {
                        method: 'POST',
                        headers: {'Content-Type': 'application/json'},
                        body: JSON.stringify({kind: 'post', body: {text: 'Pull-to-refresh post #77', author: 'alice'}})
                    }).then(x => x.json());
                    await fetch('/api/tags/apply', {
                        method: 'POST',
                        headers: {'Content-Type': 'application/json'},
                        body: JSON.stringify({node_id: r.node.id, add: ['general']})
                    });
                })()""")
                await wait_until("Array.from(document.querySelectorAll('[data-mf-scroller] [data-post-id]')).some(el => el.textContent.includes('Pull-to-refresh post #77'))")

                # Check Jump-to-Bottom button fits cleanly in mobile viewport and zero horizontal overflow.
                mob = await eval_js("""(() => {
                    const btn = document.querySelector('[data-widget="channel-feed"] [data-mf-jump-latest]');
                    const r = btn.getBoundingClientRect();
                    return {
                        overflowX: document.documentElement.scrollWidth - window.innerWidth,
                        btnHidden: btn.classList.contains('hidden'),
                        btnRight: r.right,
                        btnBottom: r.bottom,
                    };
                })()""")
                assert mob["overflowX"] <= 0, f"Mobile horizontal overflow: {mob}"
                assert mob["btnHidden"] is False and mob["btnRight"] <= 390 and mob["btnBottom"] <= 844, mob
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Feed scroll CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn api_feed_immutable_cursor_survives_edits_between_pages() {
    let u = Ui::start_seeded(
        "api_feed_immutable_cursor.db",
        |s, _| {
            let caller = Caller::new("alice");
            for i in 1..=40 {
                let id = format!("ep-{i:03}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("Edit test post #{i:02}"),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["editfeed".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for r in 1..=35 {
                let rid = format!("er-{r:03}");
                s.commit(
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rid.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:bob".into(),
                            body: json!({
                                "text": format!("Edit test reply #{r:02}"),
                                "author": "bob",
                                "reply_to": "ep-040"
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "agent:bob".into(),
                            src: rid.clone(),
                            dst: Handle::Node("ep-040".into()),
                            kind: Some("replies_to".into()),
                        },
                    ],
                )
                .unwrap();
            }
        },
        |c| c,
    )
    .await;

    // Fetch channel page 1 (limit=15 -> ep-026..ep-040) and thread page 1 (limit=15 -> er-021..er-035).
    let ch1 = u
        .req("GET", "/api/feed?channel=editfeed&limit=15", None, 200)
        .await;
    assert_eq!(ch1["has_more"], json!(true));
    let mut collected_ch: Vec<String> = ch1["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(collected_ch.len(), 15);
    assert_eq!(collected_ch.first().unwrap(), "ep-026");

    let th1 = u
        .req("GET", "/api/feed?thread_root_id=ep-040&limit=15", None, 200)
        .await;
    assert_eq!(th1["has_more"], json!(true));
    let mut collected_th: Vec<String> = th1["replies"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(collected_th.len(), 15);
    assert_eq!(collected_th.first().unwrap(), "er-021");

    // Edit an older channel post (ep-010), a page-1 post (ep-035), an older reply (er-010),
    // and a page-1 reply (er-030) to advance Node.updated_at between page fetches.
    tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    for (id, text) in [
        ("ep-010", "Edited old channel post #10"),
        ("ep-035", "Edited page-1 channel post #35"),
        ("er-010", "Edited old thread reply #10"),
        ("er-030", "Edited page-1 thread reply #30"),
    ] {
        let body = json!({ "id": id, "kind": "post", "body": { "text": text, "author": "alice" } })
            .to_string();
        u.req("POST", "/api/node", Some(&body), 200).await;
    }

    // Walk remaining channel pages using page-1 cursor.
    let mut ch_cursor = Some((
        ch1["next_cursor"]["before_ts"].as_i64().unwrap(),
        ch1["next_cursor"]["before_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ));
    while let Some((ts, bid)) = ch_cursor.take() {
        let path = format!("/api/feed?channel=editfeed&limit=15&before_ts={ts}&before_id={bid}");
        let page = u.req("GET", &path, None, 200).await;
        let mut next: Vec<String> = page["posts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        next.extend(collected_ch);
        collected_ch = next;
        if page["has_more"].as_bool().unwrap() {
            ch_cursor = Some((
                page["next_cursor"]["before_ts"].as_i64().unwrap(),
                page["next_cursor"]["before_id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            ));
        }
    }
    assert_eq!(collected_ch.len(), 40);
    let ch_set: HashSet<&String> = collected_ch.iter().collect();
    assert_eq!(ch_set.len(), 40);
    assert_eq!(collected_ch.first().unwrap(), "ep-001");
    assert_eq!(collected_ch.last().unwrap(), "ep-040");

    // Walk remaining thread pages using page-1 cursor.
    let mut th_cursor = Some((
        th1["next_cursor"]["before_ts"].as_i64().unwrap(),
        th1["next_cursor"]["before_id"]
            .as_str()
            .unwrap()
            .to_string(),
    ));
    while let Some((ts, bid)) = th_cursor.take() {
        let path =
            format!("/api/feed?thread_root_id=ep-040&limit=15&before_ts={ts}&before_id={bid}");
        let page = u.req("GET", &path, None, 200).await;
        let mut next: Vec<String> = page["replies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap().to_string())
            .collect();
        next.extend(collected_th);
        collected_th = next;
        if page["has_more"].as_bool().unwrap() {
            th_cursor = Some((
                page["next_cursor"]["before_ts"].as_i64().unwrap(),
                page["next_cursor"]["before_id"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            ));
        }
    }
    assert_eq!(collected_th.len(), 35);
    let th_set: HashSet<&String> = collected_th.iter().collect();
    assert_eq!(th_set.len(), 35);
    assert_eq!(collected_th.first().unwrap(), "er-001");
    assert_eq!(collected_th.last().unwrap(), "er-035");
    u.end().await;
}

#[tokio::test]
async fn api_feed_and_client_reply_heuristic_parity_cdp() {
    let u = Ui::start_seeded(
        "api_feed_parity.db",
        |s, _| {
            let caller = Caller::new("alice");
            let nodes = vec![
                CommitOp::PutNode {
                    id: Some("root-1".into()),
                    tags: vec!["post".into()],
                    owner: "agent:alice".into(),
                    body: json!({ "text": "Root 1", "author": "alice" }),
                },
                CommitOp::PutNode {
                    id: Some("rep-untagged".into()),
                    tags: vec!["post".into()],
                    owner: "agent:bob".into(),
                    body: json!({ "text": "Untagged edge reply", "author": "bob" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:bob".into(),
                    src: "rep-untagged".into(),
                    dst: Handle::Node("root-1".into()),
                    kind: None,
                },
                CommitOp::PutNode {
                    id: Some("rep-tagged".into()),
                    tags: vec!["post".into()],
                    owner: "agent:bob".into(),
                    body: json!({ "text": "Tagged replies_to reply", "author": "bob" }),
                },
                CommitOp::PutEdge {
                    actor: "agent:bob".into(),
                    src: "rep-tagged".into(),
                    dst: Handle::Node("root-1".into()),
                    kind: None,
                },
                CommitOp::PutNode {
                    id: Some("rep-body-reply-to".into()),
                    tags: vec!["post".into()],
                    owner: "agent:bob".into(),
                    body: json!({ "text": "Body reply_to", "author": "bob", "reply_to": "root-1" }),
                },
                CommitOp::PutNode {
                    id: Some("rep-body-node-id".into()),
                    tags: vec!["post".into()],
                    owner: "agent:bob".into(),
                    body: json!({ "text": "Body node_id", "author": "bob", "node_id": "root-1" }),
                },
                CommitOp::PutNode {
                    id: Some("root-mention".into()),
                    tags: vec!["post".into()],
                    owner: "agent:alice".into(),
                    body: json!({ "text": "Post mentioning root-1", "author": "alice" }),
                },
            ];
            for op in &nodes {
                s.commit(&[], std::slice::from_ref(op)).unwrap();
            }
            for nid in [
                "root-1",
                "rep-untagged",
                "rep-tagged",
                "rep-body-reply-to",
                "rep-body-node-id",
                "root-mention",
            ] {
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: nid.into(),
                        add: vec!["parity".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            s.edge_put_kind(&caller, "rep-tagged", &Handle::Node("root-1".into()), "replies_to")
                .unwrap();
            s.edge_put_kind(&caller, "root-mention", &Handle::Node("root-1".into()), "mentions")
                .unwrap();
        },
        |c| c,
    )
    .await;

    let feed = u.req("GET", "/api/feed?channel=parity", None, 200).await;
    let mut server_roots: Vec<String> = feed["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    server_roots.sort();
    assert_eq!(server_roots, vec!["root-1", "root-mention"]);

    if !require_chrome_or_skip("feed_scroll_test") {
        u.end().await;
        return;
    }

    let url = format!("http://{}/", u.addr);
    let server_roots_json = serde_json::to_string(&server_roots).unwrap();
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
expected_roots = sorted(json.loads(sys.argv[2]))
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1280,800", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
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

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                deadline = time.monotonic() + 8.0
                got = None
                while time.monotonic() < deadline:
                    got = await eval_js("""(() => {
                        if (!window.IMP || !window.IMP_SLACK_INDEX) return null;
                        const st = window.IMP.state();
                        if (!st || !st.nodes || !st.nodes.length) return null;
                        const idx = window.IMP_SLACK_INDEX.buildSlackIndex(st, 'parity');
                        return {
                            roots: (idx.rootsByChannel.get('parity') || []).map(n => n.id).sort(),
                            replies: (idx.repliesByRoot.get('root-1') || []).map(n => n.id).sort(),
                        };
                    })()""")
                    if got and got.get("roots"):
                        break
                    await asyncio.sleep(0.08)
                assert got, "Client index did not hydrate"
                assert got["roots"] == expected_roots, f"Client roots {got['roots']} != server roots {expected_roots}"
                assert got["replies"] == [
                    "rep-body-node-id",
                    "rep-body-reply-to",
                    "rep-tagged",
                    "rep-untagged",
                ], f"Client reply parity mismatch: {got['replies']}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url, &server_roots_json]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Parity CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn feed_refresh_timeout_and_channel_switch_does_not_stick_ptr() {
    if !require_chrome_or_skip("feed_scroll_test") {
        return;
    }

    let u = Ui::start_seeded(
        "feed_refresh_timeout_cdp.db",
        |s, _| {
            let caller = Caller::new("alice");
            for (ch, count) in [("general", 5), ("other", 3)] {
                for i in 1..=count {
                    let id = format!("{ch}-{i:02}");
                    s.commit(
                        &[],
                        &[CommitOp::PutNode {
                            id: Some(id.clone()),
                            tags: vec!["post".into()],
                            owner: "agent:alice".into(),
                            body: json!({
                                "text": format!("{ch} post #{i:02}"),
                                "author": "alice"
                            }),
                        }],
                    )
                    .unwrap();
                    apply_tags(
                        s,
                        &caller,
                        ApplyTagsReq {
                            node_id: id,
                            add: vec![ch.into()],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                }
            }
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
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
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=14.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < deadline:
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.1)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                await call("Runtime.enable")
                await call("Page.enable")
                await wait_until("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const ptr = feed?.querySelector('.imp-ptr');
                    return !!ptr && feed.querySelectorAll('[data-post-id]').length >= 5;
                })()""")
                assert await eval_js("document.querySelectorAll('.w-slack-refresh-btn, [data-action=\"refresh-feed\"], [data-action=\"refresh-thread\"]').length") == 0

                async def trigger_pull_refresh():
                    await wait_until("""(() => {
                        const mf = document.querySelector('[data-widget="channel-feed"] imp-message-feed');
                        return !!mf && !mf.querySelector('imp-pull-to-refresh')?.handle?.isRefreshing();
                    })()""", timeout=2.5)
                    await eval_js("""(() => {
                        const scroller = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                        if (scroller) {
                            scroller.scrollTop = 0;
                            scroller.dispatchEvent(new Event('scroll'));
                        }
                    })()""")
                    await asyncio.sleep(0.22)
                    await eval_js("""(() => {
                        const scroller = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                        if (scroller) scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -300, bubbles: true }));
                    })()""")

                # Case A: Hang /api/feed indefinitely (rejecting only if AbortSignal aborts)
                # and verify Refreshing pill (.imp-ptr) recovers cleanly without staying stuck.
                await eval_js("""(() => {
                    window.__origFetch = window.fetch.bind(window);
                    window.__feedFetchCount = 0;
                    window.__hangFeed = true;
                    window.__deferredFeedResolvers = [];
                    window.fetch = (input, init) => {
                        const u = typeof input === 'string' ? input : (input && input.url) || '';
                        if (u.includes('/api/feed')) {
                            window.__feedFetchCount++;
                            if (window.__hangFeed) {
                                return new Promise((resolve, reject) => {
                                    const sig = init && init.signal;
                                    if (sig) {
                                        if (sig.aborted) {
                                            reject(new DOMException('Aborted', 'AbortError'));
                                            return;
                                        }
                                        sig.addEventListener('abort', () => {
                                            reject(new DOMException('Aborted', 'AbortError'));
                                        }, { once: true });
                                    }
                                });
                            }
                            if (window.__deferFeed) {
                                return new Promise((resolve) => {
                                    window.__deferredFeedResolvers.push(() => resolve(window.__origFetch(input, init)));
                                });
                            }
                        }
                        return window.__origFetch(input, init);
                    };
                })()""")
                await trigger_pull_refresh()

                # Confirm Refreshing pill appeared.
                ptr_shown = await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptr && ptr.classList.contains('is-visible') && ptr.classList.contains('is-refreshing') && (ptr.textContent || '').includes('Refreshing');
                })()""", timeout=3.0)
                assert ptr_shown

                # Must auto-recover once bounded timeout fires (should not stay stuck forever).
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const ptrHost = document.querySelector('[data-widget="channel-feed"] imp-pull-to-refresh');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing') && ptrHost && !ptrHost.handle?.isRefreshing() && !!feed;
                })()""", timeout=14.0)

                # Subsequent refresh after recovery must actually fire /api/feed and succeed.
                before_cnt = await eval_js("window.__feedFetchCount")
                await eval_js("window.__hangFeed = false;")
                await trigger_pull_refresh()
                await wait_until(f"window.__feedFetchCount > {before_cnt}", timeout=4.0)
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const ptrHost = document.querySelector('[data-widget="channel-feed"] imp-pull-to-refresh');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing') && ptrHost && !ptrHost.handle?.isRefreshing();
                })()""", timeout=4.0)

                # Case B: Channel switch mid-refresh & re-render / store-change listener idempotency.
                await eval_js("window.__deferFeed = true;")
                await trigger_pull_refresh()
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptr && ptr.classList.contains('is-visible') && ptr.classList.contains('is-refreshing');
                })()""", timeout=3.0)

                # Switch to #other while #general refresh is in flight, then switch back to #general.
                await eval_js("""(() => {
                    document.querySelector('[data-widget="channels"] [data-channel-tag="other"]')?.click();
                })()""")
                await wait_until("""(() => document.querySelector('[data-widget="channel-feed"]')?.dataset.channelTag === 'other')()""", timeout=4.0)
                await eval_js("""(() => {
                    document.querySelector('[data-widget="channels"] [data-channel-tag="general"]')?.click();
                })()""")
                await wait_until("""(() => document.querySelector('[data-widget="channel-feed"]')?.dataset.channelTag === 'general')()""", timeout=4.0)

                # Returning to #general while refresh is in-flight shows Refreshing, then clears cleanly when deferred request resolves.
                await eval_js("""(() => {
                    window.__deferFeed = false;
                    while (window.__deferredFeedResolvers.length) {
                        window.__deferredFeedResolvers.shift()();
                    }
                })()""")
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const ptrHost = document.querySelector('[data-widget="channel-feed"] imp-pull-to-refresh');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing') && ptrHost && !ptrHost.handle?.isRefreshing();
                })()""", timeout=5.0)

                # Re-attaching controls with a changed feedKey on the same scroller (e.g. store switch)
                # must tear down old listeners and not fire duplicate requests on wheel pull-to-refresh.
                dup_count = await eval_js("""(async () => {
                    const mf = document.querySelector('[data-widget="channel-feed"] imp-message-feed');
                    const scroller = mf.scroller;
                    let calls = 0;
                    const fakeOnRefresh = async () => { calls++; };
                    const prevCfg = mf.config;
                    mf.config = { ...prevCfg, refreshKey: 'storeA::channel:general', onRefresh: fakeOnRefresh };
                    mf.config = { ...prevCfg, refreshKey: 'storeB::channel:general', onRefresh: fakeOnRefresh };
                    scroller.scrollTop = 0;
                    scroller.dispatchEvent(new Event('scroll'));
                    await new Promise(r => setTimeout(r, 220));
                    scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -300, bubbles: true }));
                    await new Promise(r => setTimeout(r, 60));
                    return calls;
                })()""")
                # Timeout in IMP.api() must resolve cleanly as { ok: false, status: 408 } rather than throwing unhandled AbortError.
                api_timeout_res = await eval_js("""(async () => {
                    window.__hangFeed = true;
                    try {
                        return await window.IMP.api('/api/feed?channel=general', { timeoutMs: 80 });
                    } finally {
                        window.__hangFeed = false;
                    }
                })()""")
                assert api_timeout_res == {"ok": False, "status": 408, "data": {"error": "Request timed out"}}, api_timeout_res

                # Triggering blur after channel switches must prune detached mounts cleanly without errors.
                await eval_js("window.dispatchEvent(new Event('blur'))")
                assert dup_count == 1, f"expected 1 refresh call after re-binding feedKey, got {dup_count}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Feed refresh timeout/switch CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn feed_refresh_fast_spinner_and_non_overlapping_pill() {
    if !require_chrome_or_skip("feed_scroll_test") {
        return;
    }

    let u = Ui::start_seeded(
        "feed_refresh_spinner_cdp.db",
        |s, _| {
            let caller = Caller::new("alice");
            for i in 1..=5 {
                let id = format!("gen-{i:02}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("general post #{i:02}"),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["general".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,900", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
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
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=8.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < timeout_deadline(deadline):
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.05)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                def timeout_deadline(d):
                    return d

                await call("Runtime.enable")
                await call("Page.enable")
                await wait_until("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const hist = feed?.querySelector('[data-mf-history-status="beginning"]');
                    const ptr = feed?.querySelector('.imp-ptr');
                    return !!ptr && !!hist && feed.querySelectorAll('[data-post-id]').length >= 5;
                })()""")
                assert await eval_js("document.querySelectorAll('.w-slack-refresh-btn, [data-action=\"refresh-feed\"], [data-action=\"refresh-thread\"]').length") == 0
                init_align = await eval_js("""(() => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const posts = Array.from(list?.querySelectorAll('.imp-feed-item') || []);
                    const listR = list?.getBoundingClientRect();
                    const lastR = posts.length ? posts[posts.length - 1].getBoundingClientRect() : null;
                    return {
                        scrollPadTop: list ? parseFloat(getComputedStyle(list).scrollPaddingTop) : 0,
                        atBottom: list ? (list.scrollTop + list.clientHeight >= list.scrollHeight - 2) : false,
                        lastVisibleBottomOk: Boolean(listR && lastR && lastR.bottom <= listR.bottom + 2),
                    };
                })()""")
                assert init_align["scrollPadTop"] >= 4 and init_align["atBottom"] and init_align["lastVisibleBottomOk"], init_align

                async def trigger_pull_refresh():
                    await wait_until("""(() => {
                        const mf = document.querySelector('[data-widget="channel-feed"] imp-message-feed');
                        return !!mf && !mf.querySelector('imp-pull-to-refresh')?.handle?.isRefreshing();
                    })()""", timeout=2.5)
                    await eval_js("""(() => {
                        const scroller = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                        if (scroller) {
                            scroller.scrollTop = 0;
                            scroller.dispatchEvent(new Event('scroll'));
                        }
                    })()""")
                    await asyncio.sleep(0.22)
                    await eval_js("""(() => {
                        const scroller = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                        if (scroller) scroller.dispatchEvent(new WheelEvent('wheel', { deltaY: -300, bubbles: true }));
                    })()""")

                # 1. Delay /api/state by 5s while keeping /api/feed immediate.
                # Refresh must finish promptly via /api/feed without waiting 5s on /api/state.
                await eval_js("""(() => {
                    window.__origFetch = window.fetch.bind(window);
                    window.__deferFeed = false;
                    window.__deferredFeedResolvers = [];
                    window.__slowStateDelayMs = 5000;
                    window.fetch = (input, init) => {
                        const u = typeof input === 'string' ? input : (input && input.url) || '';
                        if (u.includes('/api/state') && window.__slowStateDelayMs > 0) {
                            return new Promise((resolve, reject) => {
                                const t = setTimeout(() => resolve(window.__origFetch(input, init)), window.__slowStateDelayMs);
                                if (init && init.signal) {
                                    init.signal.addEventListener('abort', () => {
                                        clearTimeout(t);
                                        reject(new DOMException('Aborted', 'AbortError'));
                                    }, { once: true });
                                }
                            });
                        }
                        if (u.includes('/api/feed') && window.__deferFeed) {
                            return new Promise((resolve) => {
                                window.__deferredFeedResolvers.push(() => resolve(window.__origFetch(input, init)));
                            });
                        }
                        return window.__origFetch(input, init);
                    };
                })()""")

                t0 = time.monotonic()
                await trigger_pull_refresh()
                await wait_until("""(() => {
                    const ptrHost = document.querySelector('[data-widget="channel-feed"] imp-pull-to-refresh');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptrHost && !ptrHost.handle?.isRefreshing() && ptr && !ptr.classList.contains('is-refreshing');
                })()""", timeout=2.5)
                elapsed_ms = (time.monotonic() - t0) * 1000.0
                assert elapsed_ms < 2000.0, f"Feed refresh was stalled by slow /api/state: {elapsed_ms:.1f}ms"

                # 2. Defer /api/feed so refresh stays in-flight and inspect spinner + non-overlapping geometry.
                await eval_js("""(() => {
                    window.__slowStateDelayMs = 0;
                    window.__deferFeed = true;
                })()""")
                await trigger_pull_refresh()
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptr && ptr.classList.contains('is-visible') && ptr.classList.contains('is-refreshing');
                })()""", timeout=2.0)
                await asyncio.sleep(0.22)  # allow 160ms padding/transform transition to settle

                active_info = await eval_js("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const ptr = feed.querySelector('.imp-ptr');
                    const hist = feed.querySelector('[data-mf-history-status="beginning"]');
                    const ptrSvg = ptr?.querySelector('svg');
                    const ptrCs = ptrSvg ? getComputedStyle(ptrSvg) : null;
                    const pRect = ptr?.getBoundingClientRect();
                    const hRect = hist?.getBoundingClientRect();
                    return {
                        ptrBottom: pRect ? pRect.bottom : null,
                        histTop: hRect ? hRect.top : null,
                        ptrAnimName: ptrCs ? ptrCs.animationName : 'none',
                        ptrAnimDur: ptrCs ? ptrCs.animationDuration : '0s',
                    };
                })()""")
                assert active_info["ptrBottom"] is not None and active_info["histTop"] is not None, active_info
                assert active_info["ptrBottom"] <= active_info["histTop"] + 1.0, (
                    f"Refreshing pill overlaps 'Beginning of #general': {active_info}"
                )
                assert active_info["ptrAnimName"] not in ("", "none") and active_info["ptrAnimDur"] != "0s", (
                    f"Refreshing pill lacks spinning animation: {active_info}"
                )

                # 3. TMUX_RERENDER() while refresh is in-flight must keep pill spinner state intact.
                rerender_ptr = await eval_js("""(() => {
                    window.TMUX_RERENDER?.();
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const ptrHost = document.querySelector('[data-widget="channel-feed"] imp-pull-to-refresh');
                    return {
                        visible: ptr?.classList.contains('is-visible') || false,
                        refreshing: ptr?.classList.contains('is-refreshing') || false,
                        ptrActive: ptrHost?.classList.contains('is-ptr-active') || false,
                    };
                })()""")
                assert rerender_ptr["visible"] and rerender_ptr["refreshing"] and rerender_ptr["ptrActive"], rerender_ptr

                # 4. prefers-reduced-motion disables spin animations cleanly.
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
                rm_info = await eval_js("""(() => {
                    const ptrSvg = document.querySelector('[data-widget="channel-feed"] .imp-ptr svg');
                    return {
                        ptrAnimName: ptrSvg ? getComputedStyle(ptrSvg).animationName : '',
                    };
                })()""")
                assert rm_info["ptrAnimName"] == "none", rm_info
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]})

                # 5. Resolve deferred /api/feed and confirm clean dismissal of pill.
                await eval_js("""(() => {
                    window.__deferFeed = false;
                    while (window.__deferredFeedResolvers.length) {
                        window.__deferredFeedResolvers.shift()();
                    }
                })()""")
                await wait_until("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const ptr = feed.querySelector('.imp-ptr');
                    const bodyWrap = feed.querySelector('.imp-mf-viewport');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing')
                        && bodyWrap && !bodyWrap.classList.contains('is-ptr-active');
                })()""", timeout=3.0)
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Feed refresh fast/spinner/non-overlap CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn feed_refresh_latches_without_flitting_on_wheel_inertia_and_rerender_cdp() {
    if !require_chrome_or_skip("feed_scroll_test") {
        return;
    }

    let u = Ui::start_seeded(
        "feed_refresh_no_flit_cdp.db",
        |s, _| {
            let caller = Caller::new("alice");
            for i in 1..=5 {
                let id = format!("nf-{i:02}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("No-flit post #{i:02}"),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["general".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            for i in 1..=45 {
                let id = format!("long-{i:02}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("Scrollable channel post #{i:02} for normal scroll vs PTR boundary checks."),
                            "author": "alice"
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["longfeed".into()],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1920,2092", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                console_errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        elif msg.get("method") == "Runtime.consoleAPICalled":
                            p0 = msg.get("params", {})
                            if p0.get("type") == "error":
                                console_errs.append(p0)
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=8.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < deadline:
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.05)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1920, "height": 2092, "deviceScaleFactor": 1, "mobile": False})

                await wait_until("Array.from(document.querySelectorAll('.w-win-tab')).some(b => b.textContent.includes('Channels'))")
                await eval_js("Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent.includes('Channels')).click()")
                await wait_until("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const ptr = feed?.querySelector('.imp-ptr');
                    return !!ptr && feed.querySelectorAll('[data-post-id]').length >= 5;
                })()""")
                await asyncio.sleep(0.25)

                # 1. Tiny incidental upward wheel nudge on desktop 1920x2092 must not flash PTR.
                small_nudge = await eval_js("""(() => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -12, bubbles: true }));
                    return {
                        vis: ptr.classList.contains('is-visible'),
                        ref: ptr.classList.contains('is-refreshing'),
                    };
                })()""")
                assert not small_nudge["vis"] and not small_nudge["ref"], f"Small desktop wheel nudge misfired PTR: {small_nudge}"
                await asyncio.sleep(0.28)

                # 2. Continuous trackpad wheel inertia stream at top must transition cleanly:
                # Pull to refresh -> Refreshing (once) -> dismissed, with ZERO flitting back to Pull to refresh.
                stream_res = await eval_js("""(async () => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const log = [];
                    const t0 = performance.now();
                    const snap = () => ({
                        t: Math.round(performance.now() - t0),
                        text: (ptr.textContent || '').trim(),
                        vis: ptr.classList.contains('is-visible'),
                        ready: ptr.classList.contains('is-ready'),
                        ref: ptr.classList.contains('is-refreshing'),
                    });
                    const obs = new MutationObserver(() => {
                        const s = snap();
                        const prev = log[log.length - 1];
                        if (!prev || prev.text !== s.text || prev.vis !== s.vis || prev.ready !== s.ready || prev.ref !== s.ref) {
                            log.push(s);
                        }
                    });
                    obs.observe(ptr, { attributes: true, childList: true, subtree: true, characterData: true });
                    for (let i = 0; i < 18; i++) {
                        list.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
                        await new Promise(r => setTimeout(r, 20));
                    }
                    await new Promise(r => setTimeout(r, 450));
                    obs.disconnect();
                    return {
                        transitions: log,
                        endVis: ptr.classList.contains('is-visible'),
                        endRef: ptr.classList.contains('is-refreshing'),
                    };
                })()""")
                transitions = stream_res["transitions"]
                refreshing_entries = [e for e in transitions if e["vis"] and e["ref"]]
                release_flashes = [e for e in transitions if e["vis"] and not e["ref"] and e["text"] == "Release to refresh"]
                assert len(refreshing_entries) == 1, f"Expected single clean Refreshing phase across wheel stream, got {transitions}"
                assert not release_flashes, f"Unexpected synchronous Release to refresh flash on wheel trigger: {transitions}"
                first_ref_idx = next(i for i, e in enumerate(transitions) if e["vis"] and e["ref"])
                post_ref_pull_flits = [e for e in transitions[first_ref_idx + 1:] if e["vis"] and not e["ref"]]
                assert not post_ref_pull_flits, f"Flitted back to Pull to refresh after Refreshing started: {transitions}"
                assert not stream_res["endVis"] and not stream_res["endRef"], f"PTR failed to dismiss cleanly: {stream_res}"

                # 3. Mid-pull TMUX_RERENDER() + micro-bounce must not wipe Pull to refresh,
                # and mid-refresh TMUX_RERENDER() must preserve spinner <svg> identity until deferred /api/feed resolves.
                await asyncio.sleep(0.28)
                mid_pull_res = await eval_js("""(() => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
                    const beforeRerender = { vis: ptr.classList.contains('is-visible'), text: (ptr.textContent || '').trim() };
                    window.TMUX_RERENDER?.();
                    const afterRerender = { vis: ptr.classList.contains('is-visible'), text: (ptr.textContent || '').trim() };
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: 0, bubbles: true }));
                    const afterMicroBounce = { vis: ptr.classList.contains('is-visible'), text: (ptr.textContent || '').trim() };
                    return { beforeRerender, afterRerender, afterMicroBounce };
                })()""")
                assert mid_pull_res["beforeRerender"]["vis"] and mid_pull_res["afterRerender"]["vis"], f"TMUX_RERENDER wiped active pull: {mid_pull_res}"
                assert mid_pull_res["afterMicroBounce"]["vis"], f"Zero-delta wheel micro-bounce wiped active pull: {mid_pull_res}"

                # Defer /api/feed and complete the pull to test mid-refresh latch + SVG identity stability.
                await eval_js("""(() => {
                    window.__origFetch = window.fetch.bind(window);
                    window.__deferFeed = true;
                    window.__deferredFeedResolvers = [];
                    window.fetch = (input, init) => {
                        const u = typeof input === 'string' ? input : (input && input.url) || '';
                        if (u.includes('/api/feed') && window.__deferFeed) {
                            return new Promise((resolve) => {
                                window.__deferredFeedResolvers.push(() => resolve(window.__origFetch(input, init)));
                            });
                        }
                        return window.__origFetch(input, init);
                    };
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }));
                })()""")
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptr && ptr.classList.contains('is-visible') && ptr.classList.contains('is-refreshing');
                })()""", timeout=2.0)
                mid_refresh_res = await eval_js("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const svg0 = ptr.querySelector('svg');
                    window.TMUX_RERENDER?.();
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -80, bubbles: true }));
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: 10, bubbles: true }));
                    const svg1 = ptr.querySelector('svg');
                    return {
                        vis: ptr.classList.contains('is-visible'),
                        ref: ptr.classList.contains('is-refreshing'),
                        text: (ptr.textContent || '').trim(),
                        sameSvg: Boolean(svg0 && svg0 === svg1),
                    };
                })()""")
                assert mid_refresh_res["vis"] and mid_refresh_res["ref"] and mid_refresh_res["text"] == "Refreshing", mid_refresh_res
                assert mid_refresh_res["sameSvg"], f"Spinner <svg> was destroyed/recreated on re-render during refresh: {mid_refresh_res}"

                await eval_js("""(() => {
                    window.__deferFeed = false;
                    while (window.__deferredFeedResolvers.length) window.__deferredFeedResolvers.shift()();
                })()""")
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const bodyWrap = document.querySelector('[data-widget="channel-feed"] .imp-mf-viewport');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing')
                        && bodyWrap && !bodyWrap.classList.contains('is-ptr-active');
                })()""", timeout=3.0)

                # 4. Normal scrolling from bottom to top in a scrollable channel must not misfire PTR.
                await eval_js("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"longfeed\"]')?.click()")
                await wait_until("""(() => {
                    const feed = document.querySelector('[data-widget="channel-feed"]');
                    const list = feed?.querySelector('[data-mf-scroller]');
                    return feed?.dataset.channelTag === 'longfeed' && list && list.scrollHeight > list.clientHeight;
                })()""", timeout=4.0)
                await asyncio.sleep(0.25)
                scroll_to_top_misfire = await eval_js("""(async () => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    let anyPtr = false;
                    const obs = new MutationObserver(() => {
                        if (ptr.classList.contains('is-visible') || ptr.classList.contains('is-refreshing')) anyPtr = true;
                    });
                    obs.observe(ptr, { attributes: true });
                    // Simulate scrolling continuously to the top and trailing inertia hitting scrollTop=0.
                    list.scrollTop = 120;
                    list.dispatchEvent(new Event('scroll'));
                    for (let i = 0; i < 16; i++) {
                        if (list.scrollTop > 0) {
                            list.scrollTop = Math.max(0, list.scrollTop - 40);
                            list.dispatchEvent(new Event('scroll'));
                        }
                        list.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
                        await new Promise(r => setTimeout(r, 20));
                    }
                    obs.disconnect();
                    return anyPtr;
                })()""")
                assert scroll_to_top_misfire is False, "Normal continuous scroll-to-top wheel inertia misfired PTR"

                # 5. Mid-pull channel switch & return must reset ptrStates so Pull to refresh is not stranded.
                await eval_js("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"general\"]')?.click()")
                await wait_until("document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag === 'general'", timeout=4.0)
                await asyncio.sleep(0.22)
                started_pull = await eval_js("""(() => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -40, bubbles: true }));
                    return { vis: ptr.classList.contains('is-visible'), text: (ptr.textContent || '').trim() };
                })()""")
                assert started_pull["vis"] and started_pull["text"] == "Pull to refresh", started_pull
                await eval_js("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"longfeed\"]')?.click()")
                await wait_until("document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag === 'longfeed'", timeout=4.0)
                await eval_js("document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"general\"]')?.click()")
                await wait_until("document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag === 'general'", timeout=4.0)
                returned_ptr = await eval_js("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    const bodyWrap = document.querySelector('[data-widget="channel-feed"] .imp-mf-viewport');
                    return {
                        vis: ptr.classList.contains('is-visible'),
                        ref: ptr.classList.contains('is-refreshing'),
                        active: bodyWrap.classList.contains('is-ptr-active'),
                    };
                })()""")
                assert not returned_ptr["vis"] and not returned_ptr["ref"] and not returned_ptr["active"], (
                    f"Mid-pull channel switch stranded PTR state on return: {returned_ptr}"
                )
                await asyncio.sleep(0.22)
                retrigger_ok = await eval_js("""(() => {
                    const list = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    list.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true }));
                    return ptr.classList.contains('is-visible') && ptr.classList.contains('is-refreshing');
                })()""")
                assert retrigger_ok, "PTR remained latched after mid-pull channel switch & return"
                await wait_until("""(() => {
                    const ptr = document.querySelector('[data-widget="channel-feed"] .imp-ptr');
                    return ptr && !ptr.classList.contains('is-visible') && !ptr.classList.contains('is-refreshing');
                })()""", timeout=3.0)

                assert not errs, f"JS runtime errors: {errs}"
                assert not console_errs, f"Console errors: {console_errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Feed refresh no-flit CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn mobile_keyboard_keeps_feeds_pinned_and_jump_button_keeps_focus() {
    if !require_chrome_or_skip("feed_scroll_test") {
        return;
    }

    let u = Ui::start_seeded(
        "mobile_keyboard_feed_pin_cdp.db",
        |s, _| {
            let caller = Caller::new("alice");
            let mut ops = vec![CommitOp::PutNode {
                id: Some("thread-root".into()),
                tags: vec!["post".into()],
                owner: "agent:alice".into(),
                body: json!({
                    "text": "Mobile keyboard root post",
                    "author": "alice",
                }),
            }];
            for i in 1..=26 {
                let id = format!("rep-{i:02}");
                ops.push(CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["post".into()],
                    owner: "agent:alice".into(),
                    body: json!({
                        "text": format!("Reply #{i:02} — verifying feed stays pinned to bottom above the mobile keyboard without showing a spurious jump button."),
                        "author": if i % 2 == 0 { "bob" } else { "alice" },
                        "reply_to": "thread-root",
                    }),
                });
                ops.push(CommitOp::PutEdge {
                    actor: "agent:alice".into(),
                    src: id,
                    dst: Handle::Node("thread-root".into()),
                    kind: None,
                });
            }
            s.commit(&[], &ops).unwrap();
            apply_tags(
                s,
                &caller,
                ApplyTagsReq {
                    node_id: "thread-root".into(),
                    add: vec!["general".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        },
        |c| c,
    )
    .await;

    for i in 1..=22 {
        let body = json!({
            "body": format!("Discussion message #{i:02} — verifying <imp-feed> stays pinned to bottom when the mobile keyboard opens."),
        })
        .to_string();
        u.req("POST", "/api/reply", Some(&body), 201).await;
    }

    let url = format!("http://{}/?window=Channels&channel=general&thread=thread-root", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=443,511", url,
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    port = parts[0]
                    with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list") as r:
                        tabs = json.loads(r.read())
                        for t in tabs:
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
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
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=14.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < deadline:
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})

                # 1. Switch to Slack -> #general -> drill into thread-root at 443x511.
                await wait_until("typeof window.TMUX_RUN_CMD === 'function' && Boolean(document.querySelector('.w-win-tab'))")
                await eval_js("Array.from(document.querySelectorAll('.w-win-tab')).find(t => t.textContent.trim() === 'Channels')?.click()")
                await wait_until("Boolean(document.querySelector('[data-mf-scroller] [data-post-id=\"thread-root\"]'))")
                await eval_js("document.querySelector('[data-mf-scroller] [data-post-id=\"thread-root\"] .imp-feed-reply-btn')?.click() || document.querySelector('[data-mf-scroller] [data-post-id=\"thread-root\"]')?.click()")

                ready = await wait_until("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    if (!sc || !cmp || !jb) return null;
                    if (sc.scrollHeight <= sc.clientHeight + 40) return null;
                    const dist = Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight);
                    return dist <= 6 ? { sh: sc.scrollHeight, ch: sc.clientHeight, top: sc.scrollTop, dist, jbHidden: jb.classList.contains('hidden') } : null;
                })()""")
                assert ready["jbHidden"], f"Jump button should be hidden at bottom: {ready}"

                # Focus thread composer and instrument blur counter.
                await eval_js("""(() => {
                    window.__kbdBlurCount = 0;
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    cmp.addEventListener('blur', () => { window.__kbdBlurCount += 1; });
                    cmp.focus();
                })()""")
                await asyncio.sleep(0.15)

                # 2a. Simulate interactive-widget=resizes-content keyboard shrink (443x260).
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 260, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                after_resize = await eval_js("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    return {
                        ch: sc.clientHeight,
                        sh: sc.scrollHeight,
                        top: sc.scrollTop,
                        dist: Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight),
                        jbHidden: jb.classList.contains('hidden'),
                    };
                })()""")
                assert after_resize["ch"] < ready["ch"], f"Scroller did not shrink: {after_resize} vs {ready}"
                assert after_resize["dist"] <= 6, f"Slack Thread detached from bottom on keyboard open: {after_resize}"
                assert after_resize["jbHidden"], f"Spurious jump button appeared when keyboard opened: {after_resize}"

                # 2b. Restore 443x511, then simulate visualViewport-only keyboard shrink (iOS/overlay keyboard).
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.2)
                await eval_js("""(() => {
                    const listeners = [];
                    const origVV = window.visualViewport;
                    window.__origVV = origVV;
                    const mockVV = {
                        width: 443, height: 260, offsetLeft: 0, offsetTop: 0, pageLeft: 0, pageTop: 0, scale: 1,
                        addEventListener: (t, fn) => listeners.push([t, fn]),
                        removeEventListener: () => {},
                    };
                    Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => mockVV });
                    window.dispatchEvent(new Event('resize'));
                })()""")
                await asyncio.sleep(0.25)
                vv_res = await eval_js("""(() => {
                    const app = document.querySelector('.app');
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    return {
                        appH: app ? app.getBoundingClientRect().height : 0,
                        ch: sc.clientHeight,
                        dist: Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight),
                        jbHidden: jb.classList.contains('hidden'),
                    };
                })()""")
                assert vv_res["appH"] <= 265, f".app did not shrink to visualViewport height: {vv_res}"
                assert vv_res["dist"] <= 6, f"Slack Thread detached on visualViewport shrink: {vv_res}"
                assert vv_res["jbHidden"], f"Spurious jump button appeared on visualViewport shrink: {vv_res}"

                # Restore real visualViewport, shrink to 443x260, scroll up, and tap Jump button with real mouse events.
                await eval_js("""(() => {
                    if ('__origVV' in window) {
                        Object.defineProperty(window, 'visualViewport', { configurable: true, get: () => window.__origVV });
                    }
                    window.dispatchEvent(new Event('resize'));
                })()""")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 260, "deviceScaleFactor": 2, "mobile": True})
                await wait_until(f"""(() => {{
                    const app = document.querySelector('.app');
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    return app && sc && app.getBoundingClientRect().height <= 265 && sc.clientHeight < {ready['ch']};
                }})()""")
                await eval_js("""(() => {
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    cmp.focus();
                    window.__kbdBlurCount = 0;
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    sc.scrollTop = 20;
                    sc.dispatchEvent(new Event('scroll'));
                })()""")
                jb_box = await wait_until("""(() => {
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    if (!jb || jb.classList.contains('hidden')) return null;
                    if ((jb.getAnimations?.() || []).some(a => a.playState === 'running')) return null;
                    const r = jb.getBoundingClientRect();
                    return r.width > 0 && r.height > 0 && r.bottom <= 260 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
                })()""")
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": jb_box["x"], "y": jb_box["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.03)
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": jb_box["x"], "y": jb_box["y"], "button": "left", "clickCount": 1})
                jumped = await wait_until("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    const dist = Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight);
                    if (dist <= 6 && jb.classList.contains('hidden')) {
                        return {
                            dist,
                            stillFocused: document.activeElement === cmp || cmp.contains(document.activeElement),
                            blurCount: window.__kbdBlurCount,
                        };
                    }
                    return null;
                })()""")
                assert jumped["stillFocused"] and jumped["blurCount"] == 0, f"Tapping jump-to-bottom stole focus / dismissed keyboard: {jumped}"

                # 2c. Repeat jump-to-bottom tap with real mobile touchStart/touchEnd events.
                await eval_js("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    sc.scrollTop = 20;
                    sc.dispatchEvent(new Event('scroll'));
                })()""")
                jb_box2 = await wait_until("""(() => {
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    if (!jb || jb.classList.contains('hidden')) return null;
                    if ((jb.getAnimations?.() || []).some(a => a.playState === 'running')) return null;
                    const r = jb.getBoundingClientRect();
                    return r.width > 0 && r.height > 0 && r.bottom <= 260 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
                })()""")
                await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": jb_box2["x"], "y": jb_box2["y"], "id": 71}]})
                await asyncio.sleep(0.03)
                await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                jumped_touch = await wait_until("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    const dist = Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight);
                    if (dist <= 6 && jb.classList.contains('hidden')) {
                        return {
                            dist,
                            stillFocused: document.activeElement === cmp || cmp.contains(document.activeElement),
                            blurCount: window.__kbdBlurCount,
                        };
                    }
                    return null;
                })()""")
                assert jumped_touch["stillFocused"] and jumped_touch["blurCount"] == 0, f"Touch tapping jump-to-bottom stole focus / dismissed keyboard: {jumped_touch}"

                # 2d. iOS Safari blur-to-body fallback: touchstart snapshots active editor,
                # Safari blurs editor to document.body, and click restores focus to editor.
                await eval_js("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    sc.scrollTop = 20;
                    sc.dispatchEvent(new Event('scroll'));
                })()""")
                await wait_until("Boolean(document.querySelector('[data-widget=\"thread\"] [data-mf-jump-latest]:not(.hidden)'))")
                ios_res = await eval_js("""(() => {
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    cmp.focus();
                    const r = jb.getBoundingClientRect();
                    const t = typeof Touch === 'function' ? new Touch({ identifier: 91, target: jb, clientX: r.left + 2, clientY: r.top + 2 }) : null;
                    const ev = t && typeof TouchEvent === 'function'
                        ? new TouchEvent('touchstart', { bubbles: true, cancelable: true, touches: [t], targetTouches: [t], changedTouches: [t] })
                        : new Event('touchstart', { bubbles: false });
                    jb.dispatchEvent(ev);
                    cmp.blur();
                    const blurredToBody = document.activeElement !== cmp;
                    jb.click();
                    return {
                        blurredToBody,
                        restoredToComposer: document.activeElement === cmp || cmp.contains(document.activeElement),
                    };
                })()""")
                assert ios_res["blurredToBody"] and ios_res["restoredToComposer"], f"iOS Safari blur-to-body fallback failed: {ios_res}"

                # 2e. When composer is NOT focused (e.g. keyboard dismissed earlier), activating jumpBtn must NOT yank focus back to composer.
                await eval_js("""(() => {
                    const sc = document.querySelector('[data-widget="thread"] [data-mf-scroller]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    cmp.blur();
                    sc.scrollTop = 20;
                    sc.dispatchEvent(new Event('scroll'));
                })()""")
                await wait_until("Boolean(document.querySelector('[data-widget=\"thread\"] [data-mf-jump-latest]:not(.hidden)'))")
                unfocused_res = await eval_js("""(() => {
                    const jb = document.querySelector('[data-widget="thread"] [data-mf-jump-latest]');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    jb.focus();
                    jb.click();
                    return {
                        yankedToComposer: document.activeElement === cmp || cmp.contains(document.activeElement),
                    };
                })()""")
                assert not unfocused_res["yankedToComposer"], f"Jump button yanked focus into unfocused composer: {unfocused_res}"

                # 3. Now verify <imp-feed> (Discussion pane in Impromptu window) also stays pinned when keyboard opens.
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.15)
                await eval_js("""(() => {
                    Array.from(document.querySelectorAll('.w-win-tab')).find(t => t.textContent.trim() === 'Impromptu')?.click();
                })()""")
                await wait_until("""(() => {
                    if (!document.querySelector('imp-feed.w-conv-feed')) {
                        const impTab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => t.textContent.trim() === 'Impromptu');
                        if (impTab && !impTab.classList.contains('active')) impTab.click();
                    }
                    const pill = Array.from(document.querySelectorAll('.pane-pill')).find(p => p.textContent.includes('Discussion'));
                    if (pill && !pill.classList.contains('active')) pill.click();
                    const feed = document.querySelector('imp-feed.w-conv-feed');
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    return feed && cmp && feed.scrollHeight > feed.clientHeight + 30 ? true : false;
                })()""", timeout=12.0)
                await eval_js("""(() => {
                    const cmp = document.querySelector('#floatingLayer [data-mobile-omni="1"] imp-composer [contenteditable="true"], #floatingLayer [data-mobile-omni="1"] imp-composer textarea');
                    const feed = document.querySelector('imp-feed.w-conv-feed');
                    feed.scrollTop = feed.scrollHeight;
                    cmp.focus();
                })()""")
                await asyncio.sleep(0.1)
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 260, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                imp_feed_res = await eval_js("""(() => {
                    const feed = document.querySelector('imp-feed.w-conv-feed');
                    return {
                        sh: feed.scrollHeight,
                        ch: feed.clientHeight,
                        top: feed.scrollTop,
                        dist: Math.max(0, feed.scrollHeight - feed.scrollTop - feed.clientHeight),
                    };
                })()""")
                assert imp_feed_res["dist"] <= 6, f"<imp-feed> detached from bottom on keyboard open: {imp_feed_res}"

                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Mobile keyboard feed pin CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn feed_subpage_hydration_refresh_gap_scroll_cancel_and_fifth_mention_cdp() {
    let u = Ui::start_seeded(
        "feed_subpage_and_gap.db",
        |s, _| {
            let caller = Caller::new("alice");
            // 1. Seed 20 roots (< CHANNEL_PAGE_SIZE=30) in #subpage that overflow a 900px viewport,
            // with post #20 carrying 5 mentions where @human is the 5th mention.
            for i in 1..=20 {
                let id = format!("sub-{i:02}");
                let mut ops = vec![CommitOp::PutNode {
                    id: Some(id.clone()),
                    tags: vec!["post".into()],
                    owner: "agent:alice".into(),
                    body: json!({
                        "text": format!("Subpage post #{i:02}\nLine two to guarantee vertical overflow past viewport."),
                        "author": "alice",
                        "channel": "subpage",
                    }),
                }];
                if i == 20 {
                    for m in ["agent:a1", "agent:a2", "agent:a3", "agent:a4", "agent:human"] {
                        ops.push(CommitOp::PutEdge {
                            src: id.clone(),
                            dst: Handle::parse(m).unwrap(),
                            kind: Some("mentions".into()),
                            actor: "agent:alice".into(),
                        });
                    }
                }
                s.commit(&[], &ops).unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["subpage".into()],
                        remove: vec![],
                        expected_version: None,
                    },
                )
                .unwrap();
            }
            // 2. Seed 5 roots in #gapchan (later extended by 35 posts to test PTR page-gap recovery).
            for i in 1..=5 {
                let id = format!("gap-{i:02}");
                s.commit(
                    &[],
                    &[CommitOp::PutNode {
                        id: Some(id.clone()),
                        tags: vec!["post".into()],
                        owner: "agent:alice".into(),
                        body: json!({
                            "text": format!("Gap post #{i:02}"),
                            "author": "alice",
                            "channel": "gapchan",
                        }),
                    }],
                )
                .unwrap();
                apply_tags(
                    s,
                    &caller,
                    ApplyTagsReq {
                        node_id: id,
                        add: vec!["gapchan".into()],
                        remove: vec![],
                        expected_version: None,
                    },
                )
                .unwrap();
            }
        },
        |c| c,
    )
    .await;

    let url = format!("http://{}/?window=Channels&channel=subpage", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
base = url.split("/?")[0]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1280,760", "about:blank",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(50):
            dpath = os.path.join(udir, "DevToolsActivePort")
            if os.path.exists(dpath):
                parts = open(dpath).read().strip().splitlines()
                if len(parts) >= 2:
                    with urllib.request.urlopen(f"http://127.0.0.1:{parts[0]}/json/list") as r:
                        for t in json.loads(r.read()):
                            if t.get("type") == "page":
                                ws_url = t["webSocketDebuggerUrl"]
                                break
            if ws_url:
                break
            time.sleep(0.1)
        assert ws_url, "CDP websocket never became ready"

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                mid = 0
                errs = []
                feed_reqs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)
                        elif msg.get("method") == "Network.requestWillBeSent":
                            u_req = msg.get("params", {}).get("request", {}).get("url", "")
                            if "/api/feed?" in u_req:
                                feed_reqs.append(u_req)
                        if msg.get("id") == cid:
                            return msg.get("result", {})

                async def eval_js(expr):
                    res = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                    return res.get("result", {}).get("value")

                async def wait_until(expr, timeout=14.0):
                    deadline = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < deadline:
                        last = await eval_js(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"Timed out waiting for: {expr} (last={last})")

                await call("Runtime.enable")
                await call("Network.enable")
                await call("Page.enable")
                await call("Page.navigate", {"url": url})

                # 1. Sub-page-size overflowing channel (#subpage, 20 < 30 roots):
                # initial hydration MUST record has_more=false -> "20 threads" + "Beginning of #subpage"
                # with zero redundant before_ts fetch, and 5th @human mention sets .is-mentioned.
                sub = await wait_until("""(() => {
                    const hdr = document.querySelector('[data-channel-feed-count]')?.textContent?.trim() || '';
                    const hist = document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]')?.textContent?.trim() || '';
                    const sc = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    const p20 = document.querySelector('[data-post-id="sub-20"]');
                    if (hdr !== '20 threads' || !p20 || !sc) return null;
                    return {
                        hdr,
                        hist,
                        overflows: sc.scrollHeight > sc.clientHeight + 80,
                        mentioned: p20.classList.contains('is-mentioned'),
                        items: document.querySelectorAll('[data-widget="channel-feed"] .imp-feed-item').length,
                    };
                })()""")
                assert sub["overflows"], f"#subpage should overflow viewport: {sub}"
                assert sub["hdr"] == "20 threads", sub
                assert sub["hist"] == "Beginning of #subpage", sub
                assert sub["mentioned"] is True, f"5th @human mention failed to mark .is-mentioned: {sub}"
                assert sub["items"] == 20, sub
                await asyncio.sleep(0.2)
                sub_reqs = [r for r in feed_reqs if "channel=subpage" in r]
                assert len(sub_reqs) == 1 and "before_ts=" not in sub_reqs[0], f"Expected 1 clean hydrate without before_ts: {sub_reqs}"

                # 2. pinToBottom() mid-smooth-scroll cancels animation and stays pinned to bottom.
                pin_res = await eval_js("""(async () => {
                    const mf = document.querySelector('[data-widget="channel-feed"] imp-message-feed');
                    const sc = mf.scroller;
                    sc.scrollTop = 0;
                    sc.dispatchEvent(new Event('scroll'));
                    mf.scrollToBottom(true);
                    await new Promise((r) => setTimeout(r, 40));
                    mf.pinToBottom();
                    await new Promise((r) => setTimeout(r, 260));
                    return {
                        stuck: mf.stuckToBottom,
                        dist: Math.max(0, sc.scrollHeight - sc.scrollTop - sc.clientHeight),
                    };
                })()""")
                assert pin_res["stuck"] is True and pin_res["dist"] <= 4, f"pinToBottom did not cancel smooth scroll cleanly: {pin_res}"

                # 3. Switch to #gapchan (5 roots -> Beginning of #gapchan), intercept >30 new server posts
                # while suppressing SSE state updates, trigger pull-to-refresh -> flips back to has_more=true,
                # and scrolling up fills the middle gap posts #06..#10 + #01..#05 contiguously (all 40).
                await eval_js("""document.querySelector('[data-widget="channels"] [data-channel-tag="gapchan"]').click()""")
                await wait_until("""document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]')?.textContent?.trim() === 'Beginning of #gapchan'""")
                # Synthesize a >30-post gap on the server while masking /api/state so only PTR /api/feed delivers #11..#40.
                await eval_js("""(() => {
                    const origFetch = window.fetch.bind(window);
                    window.__origGapFetch = origFetch;
                    window.fetch = (input, init) => {
                        const u = typeof input === 'string' ? input : (input?.url || '');
                        if (u.includes('/api/state')) {
                            return new Promise(() => {});
                        }
                        return origFetch(input, init);
                    };
                })()""")
                for i in range(6, 41):
                    body = json.dumps({"tags": ["post"], "body": {"text": f"Gap post #{i:02}", "author": "alice", "channel": "gapchan"}}).encode()
                    req = urllib.request.Request(f"{base}/api/node", data=body, headers={"Content-Type": "application/json"}, method="POST")
                    created = json.loads(urllib.request.urlopen(req).read())
                    nid = created["node"]["id"]
                    treq = urllib.request.Request(
                        f"{base}/api/tags/apply",
                        data=json.dumps({"node_id": nid, "add": ["gapchan"]}).encode(),
                        headers={"Content-Type": "application/json"},
                        method="POST",
                    )
                    urllib.request.urlopen(treq).read()
                # Trigger PTR via wheel-up at top of scroller while /api/state stays masked.
                await eval_js("""(() => {
                    const sc = document.querySelector('[data-widget="channel-feed"] [data-mf-scroller]');
                    sc.scrollTop = 0;
                    for (let k = 0; k < 5; k++) {
                        sc.dispatchEvent(new WheelEvent('wheel', { deltaY: -120, bubbles: true, cancelable: true }));
                    }
                })()""")
                after_ptr = await wait_until("""(() => {
                    const texts = Array.from(document.querySelectorAll('[data-widget="channel-feed"] .imp-feed-item')).map(el => el.textContent || '');
                    const has40 = texts.some(t => t.includes('Gap post #40'));
                    const hist = document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]')?.textContent?.trim() || '';
                    if (!has40) return null;
                    return { count: texts.length, hist, has11: texts.some(t => t.includes('Gap post #11')), has08: texts.some(t => t.includes('Gap post #08')) };
                })()""")
                assert after_ptr["has11"], after_ptr
                if not after_ptr["has08"]:
                    assert "Beginning" not in after_ptr["hist"], f"PTR dropped has_more on >30-post gap: {after_ptr}"
                    await eval_js("""document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]').click()""")
                full = await wait_until("""(() => {
                    const texts = Array.from(document.querySelectorAll('[data-widget="channel-feed"] .imp-feed-item')).map(el => el.textContent || '');
                    const hist = document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]')?.textContent?.trim() || '';
                    if (texts.length < 40 || hist !== 'Beginning of #gapchan') return null;
                    const missing = [];
                    for (let i = 1; i <= 40; i++) {
                        const tok = `Gap post #${String(i).padStart(2, '0')}`;
                        if (!texts.some(t => t.includes(tok))) missing.push(tok);
                    }
                    return { count: texts.length, hist, missing };
                })()""")
                await eval_js("window.fetch = window.__origGapFetch;")
                assert full["count"] == 40 and not full["missing"], f"Gap posts stranded after older-page load: {full}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Subpage hydration & refresh gap CDP test failed:\nstdout:\n{}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
