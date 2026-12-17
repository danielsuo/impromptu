use crate::common::*;

#[tokio::test]
async fn slack_preset_tags_create_and_pane_select_sync() {
    let u = Ui::start_cfg("slack_api.db", |c| c).await;

    // 1. POST /api/tags normalizes leading '#' and persists catalog tag in Store.
    let created = u
        .req("POST", "/api/tags", Some(r##"{"tag":"#Design"}"##), 200)
        .await;
    assert_eq!(created["ok"], true);
    assert_eq!(created["tag"]["name"], "design");

    // Idempotent repeat POST returns existing tag cleanly.
    let again = u
        .req("POST", "/api/tags", Some(r#"{"name":"design"}"#), 200)
        .await;
    assert_eq!(again["tag"]["name"], "design");

    // POST /api/tags/apply also accepts leading '#' at the HTTP boundary.
    let post = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Hello channel","author":"human"}}"#),
            201,
        )
        .await;
    let post_id = post["node"]["id"].as_str().unwrap().to_string();
    let applied = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(&format!(r##"{{"node_id":"{post_id}","add":["#Design"]}}"##)),
            200,
        )
        .await;
    assert_eq!(applied["tags"], json!(["design"]));

    // 2. GET /api/windows exposes preset:channels and activating it builds 3-column Slack layout.
    let wins = u.req("GET", "/api/windows?include_presets=true", None, 200).await;
    assert!(wins["windows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["id"] == "preset:channels" && w["title"] == "Channels"));

    let act = u
        .req("POST", "/api/windows/activate", Some(r#"{"id":"preset:channels"}"#), 200)
        .await;
    let slack_win = &act["state"]["sessions"][0]["windows"][0];
    assert_eq!(slack_win["name"], "Channels");
    let win_json = serde_json::to_string(slack_win).unwrap();
    assert!(win_json.contains("\"kind\":\"channels\""));
    assert!(win_json.contains("\"kind\":\"channel-feed\""));
    assert!(win_json.contains("\"kind\":\"thread\""));

    // 3. pane.select propagates channel_tag & thread_root_id across channels/channel-feed/thread.
    let sel_body = json!({
        "kind": "pane.select",
        "priority": 10,
        "payload": { "pane": "p1", "channel_tag": "#design", "thread_root_id": post_id }
    })
    .to_string();
    let sel = u.req("POST", "/tmux/api/event", Some(&sel_body), 200).await;
    assert!(sel["emitted"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "selection.changed"
            && e["payload"]["channel_tag"] == "design"
            && e["payload"]["thread_root_id"] == post_id));
    let synced_json = serde_json::to_string(&sel["state"]["sessions"][0]["windows"][0]).unwrap();
    assert!(synced_json.contains("\"channel_tag\":\"design\""));
    assert!(synced_json.contains(&format!("\"thread_root_id\":\"{post_id}\"")));
}

#[tokio::test]
async fn slack_blob_upload_and_security_headers() {
    let u = Ui::start_cfg("slack_blobs.db", |c| c).await;
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let png_bytes = b"PNG-binary-payload-v1";

    // Empty body rejected.
    let empty = u
        .http(
            "POST",
            "/api/blobs?filename=empty.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some(""),
        )
        .await;
    assert_eq!(empty.status, 400, "{}", empty.body());

    // Upload valid PNG (path traversal sanitized).
    let up = u
        .http(
            "POST",
            "/api/blobs?filename=../../shot.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some("PNG-binary-payload-v1"),
        )
        .await;
    assert_eq!(up.status, 201, "{}", up.body());
    let meta: Value = serde_json::from_slice(&up.bytes).unwrap();
    assert_eq!(meta["ok"], true);
    assert_eq!(meta["filename"], "shot.png");
    assert_eq!(meta["is_image"], true);
    let blob_id = meta["id"].as_str().unwrap().to_string();
    let blob_url = meta["url"].as_str().unwrap().to_string();
    assert_eq!(blob_url, format!("/api/blobs/{blob_id}"));

    // Content-addressed duplicate returns 200 with same ID.
    let dup = u
        .http(
            "POST",
            "/api/blobs?filename=shot2.png",
            &[("Origin", &orig), ("Content-Type", "image/png")],
            Some("PNG-binary-payload-v1"),
        )
        .await;
    assert_eq!(dup.status, 200, "{}", dup.body());
    let dup_meta: Value = serde_json::from_slice(&dup.bytes).unwrap();
    assert_eq!(dup_meta["id"], blob_id);

    // GET PNG serves inline with nosniff.
    let got = u.http("GET", &blob_url, &[], None).await;
    assert_eq!(got.status, 200);
    assert_eq!(got.bytes, png_bytes);

    // SVG upload is sandboxed & forced to attachment download (zero inline SVG XSS).
    let svg = u
        .http(
            "POST",
            "/api/blobs?filename=evil.svg",
            &[("Origin", &orig), ("Content-Type", "image/svg+xml")],
            Some("<svg onload=alert(1)/>"),
        )
        .await;
    assert_eq!(svg.status, 201, "{}", svg.body());
    let svg_meta: Value = serde_json::from_slice(&svg.bytes).unwrap();
    assert_eq!(svg_meta["is_image"], false);
    let svg_got = u.http("GET", svg_meta["url"].as_str().unwrap(), &[], None).await;
    assert_eq!(svg_got.status, 200);
    let svg_hdrs = svg_got.headers.to_ascii_lowercase();
    assert!(svg_hdrs.contains("content-disposition: attachment; filename=\"evil.svg\""), "{svg_hdrs}");
    assert!(svg_hdrs.contains("content-security-policy: sandbox"), "{svg_hdrs}");

    // Invalid blob ID rejected.
    let bad_id = u.http("GET", "/api/blobs/not-a-sha256", &[], None).await;
    assert_eq!(bad_id.status, 400);

    u.end().await;
}

#[tokio::test]
async fn slack_layout_end_to_end_channels_root_posts_and_threads() {
    if !require_chrome_or_skip("slack_layout_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_cdp.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
            upsert_agent(s, "lead", "lead", None, None, None);
        },
        |c| c,
    )
    .await;
    let url = format!("http://{}/", u.addr);

    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                page = next(t for t in targets if t.get("type") == "page")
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
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1360, "height": 840, "deviceScaleFactor": 1, "mobile": False})

                # Wait for initial HTTP navigation + tmux runtime readiness before querying DOM state.
                _rdy = False
                for _ in range(60):
                    _rr = await call("Runtime.evaluate", {
                        "expression": "window.location.protocol.startsWith('http') && document.readyState === 'complete' && typeof window.TMUX_RUN_CMD === 'function'",
                        "returnByValue": True,
                    })
                    if _rr.get("result", {}).get("value") is True:
                        _rdy = True
                        break
                    await asyncio.sleep(0.15)
                assert _rdy, "Slack CDP page did not finish initial HTTP/runtime readiness"

                # Verify Slack is active by default and 3 panes mount: channels, channel-feed, thread, with #general active.
                v = None
                for _ in range(35):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent),
                            activeTab: document.querySelector('.w-win-tab.active')?.textContent || '',
                            paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(e => e.dataset.paneKind),
                            channels: Boolean(document.querySelector('[data-widget="channels"]')),
                            feed: Boolean(document.querySelector('[data-widget="channel-feed"]')),
                            thread: Boolean(document.querySelector('[data-widget="thread"]')),
                            activeCh: document.querySelector('[data-widget="channels"] [data-channel-list] imp-row.selected')?.dataset.channelTag || '',
                            feedHdr: document.querySelector('[data-channel-feed-hdr]')?.textContent || '',
                            emptyThread: document.querySelector('[data-widget="thread"] imp-state-card')?.textContent || '',
                            emptyIsStateCard: Boolean(document.querySelector('[data-widget="thread"] imp-state-card')),
                            overflow: document.documentElement.scrollWidth - window.innerWidth,
                            hasW: Boolean(window.TMUX_WIDGETS && window.TMUX_WIDGETS['channels']),
                        }))()""",
                        "returnByValue": True,
                    })
                    v = r.get("result", {}).get("value")
                    if isinstance(v, dict) and v["activeTab"] == "Channels" and v["channels"] and v["feed"] and v["thread"] and v["activeCh"] == "general":
                        break
                    await asyncio.sleep(0.15)
                assert isinstance(v, dict) and v["activeTab"] == "Channels", (v, errs)
                assert v["channels"] and v["feed"] and v["thread"], (v, errs)
                assert v["activeCh"] == "general" and "#general" in v["feedHdr"], v
                assert "Select a post" in v["emptyThread"] and v["emptyIsStateCard"], v
                assert v["overflow"] <= 0, v

                # Verify desktop single-row compact composer + [+] tools popover + Aa formatting disclosure.
                desk_cmp = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const mainRow = cmp?.querySelector('.imp-cmp-main-row');
                        const ed = cmp?.querySelector('[data-cmp-editor="1"]');
                        const moreBtn = cmp?.querySelector('[data-cmp-act="more"]');
                        const fmtToggle = cmp?.querySelector('[data-cmp-act="fmt"]');
                        const sendBtn = cmp?.querySelector('[data-composer-send="1"]');
                        const caretBtn = cmp?.querySelector('.imp-cmp-send-caret');
                        const toolsPop = cmp?.querySelector('[data-cmp-tools-pop]');
                        const fmtBar = cmp?.querySelector('[data-cmp-fmt-bar]');
                        const cmpRect = cmp?.getBoundingClientRect();
                        const edRect = ed?.getBoundingClientRect();
                        const sendRect = sendBtn?.getBoundingClientRect();
                        const moreRect = moreBtn?.getBoundingClientRect();
                        const fmtRect = fmtToggle?.getBoundingClientRect();
                        const restH = cmpRect ? Math.round(cmpRect.height) : 0;
                        const rowAligned = Boolean(
                            edRect && sendRect && moreRect && fmtRect &&
                            Math.abs(sendRect.bottom - edRect.bottom) <= 10 &&
                            Math.abs(moreRect.bottom - sendRect.bottom) <= 4 &&
                            Math.abs(fmtRect.bottom - sendRect.bottom) <= 4
                        );
                        moreBtn?.click();
                        await new Promise(r => setTimeout(r, 150));
                        const popRect = toolsPop?.getBoundingClientRect();
                        const toolsPopOpen = Boolean(toolsPop && !toolsPop.classList.contains('hidden'));
                        const hDuringPop = cmp ? Math.round(cmp.getBoundingClientRect().height) : 0;
                        ed?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
                        await new Promise(r => setTimeout(r, 320));
                        const toolsClosedOnEsc = Boolean(toolsPop && toolsPop.classList.contains('hidden'));
                        moreBtn?.click();
                        await new Promise(r => setTimeout(r, 150));
                        fmtToggle?.click();
                        await new Promise(r => setTimeout(r, 220));
                        const fmtOpen = Boolean(fmtBar && !fmtBar.classList.contains('hidden'));
                        const toolsClosedOnFmt = Boolean(toolsPop && toolsPop.classList.contains('hidden'));
                        fmtToggle?.click();
                        await new Promise(r => setTimeout(r, 220));
                        return {
                            hasMainRow: Boolean(mainRow),
                            restH,
                            rowAligned,
                            caretVisible: Boolean(caretBtn && getComputedStyle(caretBtn).display !== 'none'),
                            toolsPopOpen,
                            toolsPopInBounds: Boolean(popRect && popRect.top >= 0 && popRect.left >= 0 && popRect.right <= window.innerWidth),
                            zeroReflowPop: hDuringPop === restH,
                            toolsClosedOnEsc,
                            fmtOpen,
                            toolsClosedOnFmt,
                            fmtClosed: Boolean(fmtBar && fmtBar.classList.contains('hidden')),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert desk_cmp["hasMainRow"] and 24 <= desk_cmp["restH"] <= 46, desk_cmp
                assert desk_cmp["rowAligned"] and desk_cmp["caretVisible"], desk_cmp
                assert desk_cmp["toolsPopOpen"] and desk_cmp["toolsPopInBounds"] and desk_cmp["zeroReflowPop"] and desk_cmp["toolsClosedOnEsc"], desk_cmp
                assert desk_cmp["fmtOpen"] and desk_cmp["toolsClosedOnFmt"] and desk_cmp["fmtClosed"], desk_cmp

                # Post a root message in #general using shared <imp-composer>.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        cmp.value = 'Root post in general';
                        document.querySelector('[data-channel-feed-composer] imp-composer [data-composer-send]').click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item')).map(e => e.innerText)",
                        "returnByValue": True,
                    })
                    posts = r["result"]["value"]
                    if any("Root post in general" in t for t in posts):
                        break
                    await asyncio.sleep(0.15)
                assert len(posts) == 1 and "Root post in general" in posts[0], posts

                # Create #design inline in W['channels'], switch to it, and verify feed filters cleanly.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const inp = document.querySelector('[data-new-channel-input]');
                        inp.value = '#design';
                        document.querySelector('[data-create-channel-form] button[type="submit"]').click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            activeCh: document.querySelector('[data-widget="channels"] [data-channel-list] imp-row.selected')?.dataset.channelTag || '',
                            chList: Array.from(document.querySelectorAll('[data-widget="channels"] [data-channel-list] imp-row')).map(e => e.dataset.channelTag),
                            feedPosts: document.querySelectorAll('[data-mf-scroller] .imp-feed-item').length,
                        }))()""",
                        "returnByValue": True,
                    })
                    dv = r["result"]["value"]
                    if dv["activeCh"] == "design" and "design" in dv["chList"] and dv["feedPosts"] == 0:
                        break
                    await asyncio.sleep(0.15)
                assert dv["activeCh"] == "design" and "design" in dv["chList"] and dv["feedPosts"] == 0, dv

                # Post a root message in #design.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        cmp.value = 'Design spec kickoff';
                        document.querySelector('[data-channel-feed-composer] imp-composer [data-composer-send]').click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Array.from(document.querySelectorAll('[data-widget=\"channel-feed\"] [data-mf-scroller] .imp-feed-item')).map(e => e.innerText)",
                        "returnByValue": True,
                    })
                    dposts = r["result"]["value"]
                    if any("Design spec kickoff" in t for t in dposts):
                        break
                    await asyncio.sleep(0.15)
                assert len(dposts) == 1 and "Design spec kickoff" in dposts[0], dposts

                # Verify root post is <imp-row> with zero nested interactives, and clicking non-interactive body text opens thread.
                row_check = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const post = document.querySelector('[data-mf-scroller] .imp-feed-item');
                        const rect = post?.querySelector('.imp-feed-body')?.getBoundingClientRect();
                        const hit = rect ? document.elementFromPoint(rect.left + 8, rect.top + 8) : null;
                        return {
                            tag: post?.tagName || '',
                            isFeedItem: Boolean(post?.classList.contains('imp-feed-item') && post?.dataset.feedKey),
                            nestedInteractive: Boolean(post?.querySelector('button button, [role="button"] button, [role="button"] a')),
                            bodyInsidePost: Boolean(hit && post && post.contains(hit)),
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert row_check["tag"] == "ARTICLE" and row_check["isFeedItem"] and not row_check["nestedInteractive"], row_check
                assert row_check["bodyInsidePost"], row_check

                # Click the root post in #design to open it in W['thread'].
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-mf-scroller] .imp-feed-item').click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            rootTxt: document.querySelector('[data-widget="thread"] .imp-feed-item[data-root-post]')?.innerText || '',
                            hasComposer: Boolean(document.querySelector('[data-channel-thread-composer] imp-composer [data-cmp-editor="1"]')),
                        }))()""",
                        "returnByValue": True,
                    })
                    tv = r["result"]["value"]
                    if "Design spec kickoff" in tv["rootTxt"] and tv["hasComposer"]:
                        break
                    await asyncio.sleep(0.15)
                assert "Design spec kickoff" in tv["rootTxt"] and tv["hasComposer"], tv

                # Post a reply in W['thread'] using shared <imp-composer> with @mention.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-thread-composer] imp-composer');
                        cmp.value = 'Looks crisp @worker1!';
                        document.querySelector('[data-channel-thread-composer] imp-composer [data-composer-send]').click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            replies: Array.from(document.querySelectorAll('[data-widget="thread"] .imp-feed-item[data-reply-id]')).map(e => e.innerText),
                            feedPosts: Array.from(document.querySelectorAll('[data-widget="channel-feed"] [data-mf-scroller] .imp-feed-item')).map(e => e.querySelector('.imp-feed-body')?.innerText || ''),
                            previews: Array.from(document.querySelectorAll('[data-widget="channel-feed"] [data-mf-scroller] .imp-feed-foot')).map(e => e.innerText),
                            pill: document.querySelector('[data-widget="channel-feed"] [data-mf-scroller] .imp-feed-reply-btn')?.textContent || '',
                            threadVal: document.querySelector('[data-channel-thread-composer] imp-composer')?.value ?? null,
                        }))()""",
                        "returnByValue": True,
                    })
                    rv = r["result"]["value"]
                    if any("Looks crisp" in t for t in rv["replies"]) and "1 reply" in rv["pill"] and rv["threadVal"] == "":
                        break
                    await asyncio.sleep(0.15)
                assert len(rv["replies"]) == 1 and "Looks crisp" in rv["replies"][0], rv
                assert rv["threadVal"] == "", rv
                # Reply must NOT appear as a root post in channel-feed, only inside its inline reply preview!
                assert len(rv["feedPosts"]) == 1 and "Looks crisp" not in rv["feedPosts"][0], rv
                assert len(rv["previews"]) == 1 and "1 reply" in rv["previews"][0] and "·" in rv["previews"][0], rv
                assert "1 reply" in rv["pill"], rv

                # Test rich composer UX in #general: Aa toolbar, emoji, @ / # autocomplete, attachment upload, lightbox.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"general\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || ''",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "general":
                        break
                    await asyncio.sleep(0.1)

                rich_ux = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        const fmtBar = cmp.querySelector('[data-cmp-fmt-bar]');
                        const fmtToggle = cmp.querySelector('[data-cmp-act="fmt"]');
                        const dictate = cmp.querySelector('[data-cmp-act="dictate"]');
                        const initiallyHidden = fmtBar.classList.contains('hidden');
                        fmtToggle.click();
                        const openAfterClick = !fmtBar.classList.contains('hidden');

                        // Bold button wrap preserving selection in contenteditable.
                        ed.focus();
                        cmp.value = 'hello world';
                        const tn = ed.firstChild.firstChild || ed.firstChild;
                        const rng = document.createRange();
                        rng.setStart(tn, 0);
                        rng.setEnd(tn, 5);
                        const sel = window.getSelection();
                        sel.removeAllRanges();
                        sel.addRange(rng);
                        cmp.querySelector('[data-fmt="bold"]').click();
                        const afterBold = cmp.value;
                        const hasStrongDom = Boolean(ed.querySelector('strong'));

                        // Complete searchable emoji picker: >= 200 emojis, categories, search, Recent localStorage, keyboard nav.
                        const endRng = document.createRange();
                        endRng.selectNodeContents(ed);
                        endRng.collapse(false);
                        sel.removeAllRanges();
                        sel.addRange(endRng);
                        cmp.querySelector('[data-cmp-act="emoji"]').click();
                        const emojiPop = cmp.querySelector('[data-cmp-emoji-pop]');
                        const emojiOpen = !emojiPop.classList.contains('hidden');
                        const catTabs = Array.from(emojiPop.querySelectorAll('[data-emoji-cat]')).map(e => e.dataset.emojiCat);
                        const totalEmojiButtons = emojiPop.querySelectorAll('[data-emoji]').length;
                        const searchInp = emojiPop.querySelector('[data-cmp-emoji-search]');
                        searchInp.value = 'rocket';
                        searchInp.dispatchEvent(new Event('input', {bubbles: true}));
                        const rocketCount = emojiPop.querySelectorAll('[data-emoji]').length;
                        const rocketBtn = emojiPop.querySelector('[data-emoji="🚀"]');
                        rocketBtn.click();
                        const afterEmoji = cmp.value;
                        const recentStored = JSON.parse(localStorage.getItem('imp_composer_recent_emojis_v1') || '[]');

                        // Reopen emoji popover and test category tab + ArrowRight/Enter keyboard selection + Escape close.
                        cmp.querySelector('[data-cmp-act="emoji"]').click();
                        const recentHasRocket = Boolean(emojiPop.querySelector('[data-cmp-emoji-recent] [data-emoji="🚀"]'));
                        emojiPop.querySelector('[data-emoji-cat="flags"]')?.click();
                        const flagsCount = emojiPop.querySelectorAll('[data-emoji]').length;
                        searchInp.dispatchEvent(new KeyboardEvent('keydown', {key: 'ArrowRight', bubbles: true, cancelable: true}));
                        searchInp.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
                        const afterEmojiKbd = cmp.value;
                        cmp.querySelector('[data-cmp-act="emoji"]').click();
                        searchInp.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true}));
                        await new Promise(r => setTimeout(r, 300));
                        const emojiClosedEsc = emojiPop.classList.contains('hidden');

                        // Verify plain-text paste strips arbitrary HTML markup in rich mode.
                        cmp.value = '';
                        const pasteDt = new DataTransfer();
                        pasteDt.setData('text/html', '<b style="color:red">html</b> <i>tag</i>');
                        pasteDt.setData('text/plain', 'plain pasted');
                        ed.dispatchEvent(new ClipboardEvent('paste', {clipboardData: pasteDt, bubbles: true, cancelable: true}));
                        const afterPlainPaste = cmp.value;
                        const pasteHasBTag = Boolean(ed.querySelector('b, i'));

                        // Send options menu toggles cleanly.
                        cmp.querySelector('[data-cmp-act="send-menu"]').click();
                        const sendMenuOpen = !cmp.querySelector('[data-cmp-send-menu]').classList.contains('hidden');
                        cmp.querySelector('[data-cmp-act="send-menu"]').click();

                        // @ button + keyboard navigation (ArrowDown / Enter).
                        cmp.value = 'ping ';
                        const setEndCaret = () => {
                            ed.focus();
                            const r2 = document.createRange();
                            r2.selectNodeContents(ed);
                            r2.collapse(false);
                            const s2 = window.getSelection();
                            s2.removeAllRanges();
                            s2.addRange(r2);
                        };
                        setEndCaret();
                        cmp.querySelector('[data-cmp-act="mention"]').click();
                        const acPopup = cmp.querySelector('[data-cmp-ac]');
                        const acOpenAt = !acPopup.classList.contains('hidden');
                        const acItemsAt = Array.from(acPopup.querySelectorAll('.imp-cmp-ac-label')).map(e => e.textContent);
                        cmp.value = 'ping @wor';
                        setEndCaret();
                        ed.dispatchEvent(new Event('input', {bubbles: true}));
                        ed.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
                        const afterAtAccept = cmp.value;

                        // :shortcode: autocomplete + non-trigger on @role:lead and 12:30.
                        cmp.value = '@role:lead 12:30 ';
                        setEndCaret();
                        ed.dispatchEvent(new Event('input', {bubbles: true}));
                        const noEmojiOnTime = acPopup.classList.contains('hidden');
                        cmp.value = 'ship :roc';
                        setEndCaret();
                        ed.dispatchEvent(new Event('input', {bubbles: true}));
                        const acOpenEmoji = !acPopup.classList.contains('hidden');
                        const acEmojiFirst = acPopup.querySelector('.imp-cmp-ac-label')?.textContent || '';
                        ed.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true, cancelable: true}));
                        const afterShortcodeAccept = cmp.value;

                        // Escape closes popup.
                        cmp.value = afterAtAccept + '@';
                        setEndCaret();
                        ed.dispatchEvent(new Event('input', {bubbles: true}));
                        const openBeforeEsc = !acPopup.classList.contains('hidden');
                        ed.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true, cancelable: true}));
                        const closedAfterEsc = acPopup.classList.contains('hidden');

                        // # tag autocomplete with Tab + plain URL with #fragment and @userinfo (must NOT create tag/mention).
                        cmp.value = '**Hello** @worker1 @role:lead `ignored` https://example.com/page#section https://user@example.com/a check #des';
                        setEndCaret();
                        ed.dispatchEvent(new Event('input', {bubbles: true}));
                        const acOpenHash = !acPopup.classList.contains('hidden');
                        ed.dispatchEvent(new KeyboardEvent('keydown', {key: 'Tab', bubbles: true, cancelable: true}));
                        const afterHashTab = cmp.value;

                        // Attach a valid 1x1 PNG file via hidden file input.
                        const pngBytes = new Uint8Array([137,80,78,71,13,10,26,10,0,0,0,13,73,72,68,82,0,0,0,1,0,0,0,1,8,6,0,0,0,31,21,196,137,0,0,0,10,73,68,65,84,120,156,99,0,1,0,0,5,0,1,13,10,45,180,0,0,0,0,73,69,78,68,174,66,96,130]);
                        const file = new File([pngBytes], 'diagram.png', {type: 'image/png'});
                        const dt = new DataTransfer();
                        dt.items.add(file);
                        const fin = cmp.querySelector('input.imp-cmp-file-input');
                        fin.files = dt.files;
                        fin.dispatchEvent(new Event('change', {bubbles: true}));
                        const attachChip = cmp.querySelector('[data-cmp-attach-bar] .imp-cmp-attach-name')?.textContent || '';

                        return {
                            initiallyHidden, openAfterClick, hasDictate: Boolean(dictate), sendMenuOpen,
                            afterBold, hasStrongDom, emojiOpen, catTabs, totalEmojiButtons, rocketCount,
                            afterEmoji, recentStored, recentHasRocket, flagsCount, emojiClosedEsc,
                            acOpenAt, acItemsAt, afterAtAccept, noEmojiOnTime, acOpenEmoji, acEmojiFirst,
                            afterShortcodeAccept, openBeforeEsc, closedAfterEsc, acOpenHash, afterHashTab, attachChip
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                ru = rich_ux["result"]["value"]
                assert ru["initiallyHidden"] and ru["openAfterClick"], ru
                assert ru["hasDictate"] and ru["sendMenuOpen"], ru
                assert ru["afterBold"] == "**hello** world" and ru["hasStrongDom"], ru
                assert ru["emojiOpen"] and ru["totalEmojiButtons"] >= 200, ru
                assert len(ru["catTabs"]) >= 8 and ru["rocketCount"] >= 1, ru
                assert ru["afterEmoji"] == "**hello** world🚀", ru
                assert "🚀" in ru["recentStored"] and ru["recentHasRocket"], ru
                assert ru["flagsCount"] >= 5 and ru["emojiClosedEsc"], ru
                assert ru["acOpenAt"] and "@worker1" in ru["acItemsAt"], ru
                assert ru["afterAtAccept"] == "ping @worker1 ", ru
                assert ru["noEmojiOnTime"] and ru["acOpenEmoji"] and "🚀" in ru["acEmojiFirst"], ru
                assert "🚀" in ru["afterShortcodeAccept"], ru
                assert ru["openBeforeEsc"] and ru["closedAfterEsc"], ru
                assert ru["acOpenHash"] and ru["afterHashTab"].endswith("#design "), ru
                assert ru["attachChip"] == "diagram.png", ru

                # Submit the rich post (with bold, @worker1, @role:lead, #design, and PNG attachment).
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-channel-feed-composer] imp-composer [data-composer-send]').click()",
                    "returnByValue": True,
                })
                for _ in range(35):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const cards = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'));
                            const rich = cards.find(c => c.innerText.includes('Hello') && c.querySelector('.imp-md-att-img'));
                            if (!rich) return null;
                            return {
                                postId: rich.dataset.postId,
                                hasStrong: Boolean(rich.querySelector('.imp-feed-body strong')),
                                hasCode: Boolean(rich.querySelector('.imp-feed-body code.imp-md-code')),
                                mentions: Array.from(rich.querySelectorAll('.imp-md-mention')).map(e => e.textContent),
                                inlineTags: Array.from(rich.querySelectorAll('.imp-md-channel')).map(e => e.textContent),
                                links: Array.from(rich.querySelectorAll('.imp-md-link')).map(e => e.getAttribute('href')),
                                imgSrc: rich.querySelector('.imp-md-att-img')?.getAttribute('src') || '',
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    rv2 = r["result"]["value"]
                    if rv2:
                        break
                    await asyncio.sleep(0.15)
                assert rv2 and rv2["hasStrong"] and rv2["hasCode"], (
                    rv2,
                    errs,
                    await call("Runtime.evaluate", {
                        "expression": "JSON.stringify({val: document.querySelector('[data-channel-feed-composer] imp-composer')?.value, chips: document.querySelectorAll('[data-cmp-attach-bar] .imp-cmp-attach-chip').length, nodes: window.IMP.state().nodes.filter(n => n.kind === 'post').map(n => n.body)})",
                        "returnByValue": True,
                    }),
                )
                assert "@worker1" in rv2["mentions"] and "@role:lead" in rv2["mentions"], rv2
                assert "@example.com" not in rv2["mentions"], rv2
                assert "#design" in rv2["inlineTags"] and "#section" not in rv2["inlineTags"], rv2
                assert "https://example.com/page#section" in rv2["links"], rv2
                assert rv2["imgSrc"].startswith("/api/blobs/"), rv2

                # Verify channel-feed composer text and attachments cleared immediately after submit (post-062709)
                # AND newly submitted root post automatically opened in Thread pane (task-3411).
                cleared = await call("Runtime.evaluate", {
                    "expression": """(() => ({
                        val: document.querySelector('[data-channel-feed-composer] imp-composer')?.value ?? null,
                        chips: document.querySelectorAll('[data-channel-feed-composer] [data-cmp-attach-bar] .imp-cmp-attach-chip').length,
                        autoThreadRoot: document.querySelector('[data-widget="thread"]')?.dataset.threadRootId || '',
                    }))()""",
                    "returnByValue": True,
                })
                assert cleared["result"]["value"]["val"] == "" and cleared["result"]["value"]["chips"] == 0, cleared
                if cleared["result"]["value"]["autoThreadRoot"] != rv2["postId"]:
                    for _ in range(25):
                        r = await call("Runtime.evaluate", {
                            "expression": "document.querySelector('[data-widget=\"thread\"]')?.dataset.threadRootId || ''",
                            "returnByValue": True,
                        })
                        if r["result"]["value"] == rv2["postId"]:
                            cleared["result"]["value"]["autoThreadRoot"] = r["result"]["value"]
                            break
                        await asyncio.sleep(0.15)
                assert cleared["result"]["value"]["autoThreadRoot"] == rv2["postId"], cleared

                # Live Markdown auto-formatting regression via real browser typing (Input.insertText + Backspace).
                async def type_text(txt):
                    for ch in txt:
                        await call("Input.insertText", {"text": ch})

                async def press_key(key, code, vk=0, shift=False):
                    mods = 8 if shift else 0
                    await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": mods})
                    await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk, "modifiers": mods})

                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        cmp.value = '';
                        cmp.querySelector('[data-cmp-editor="1"]').focus();
                    })()""",
                    "returnByValue": True,
                })
                # 1. Inline triggers: **bold** + unformatted tail, *italic*, _under_, `code`, ~~strike~~, [docs](https://example.com) + unsafe link guard + :tada: shortcode.
                await type_text("**bold** plain *em* _em2_ `code` ~~del~~ [docs](https://example.com) [bad](javascript:alert(1)) :tada:")
                inline_live = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        return {
                            strong: Array.from(ed.querySelectorAll('strong')).map(e => e.textContent),
                            em: Array.from(ed.querySelectorAll('em')).map(e => e.textContent),
                            code: Array.from(ed.querySelectorAll('code')).map(e => e.textContent),
                            del: Array.from(ed.querySelectorAll('del')).map(e => e.textContent),
                            links: Array.from(ed.querySelectorAll('a')).map(e => ({t: e.textContent, h: e.getAttribute('href')})),
                            md: cmp.value,
                        };
                    })()""",
                    "returnByValue": True,
                })
                il = inline_live["result"]["value"]
                assert il["strong"] == ["bold"], il
                assert il["em"] == ["em", "em2"], il
                assert il["code"] == ["code"], il
                assert il["del"] == ["del"], il
                assert il["links"] == [{"t": "docs", "h": "https://example.com"}], il
                assert "**bold** plain" in il["md"] and "*em*" in il["md"] and "`code`" in il["md"] and "~~del~~" in il["md"] and "[docs](https://example.com)" in il["md"] and "🎉" in il["md"], il

                # 2. Immediate Backspace unwrap after inline conversion.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        cmp.value = '';
                        cmp.querySelector('[data-cmp-editor="1"]').focus();
                    })()""",
                    "returnByValue": True,
                })
                await type_text("**undo**")
                has_strong_before_bs = (await call("Runtime.evaluate", {
                    "expression": "Boolean(document.querySelector('[data-channel-feed-composer] imp-composer [data-cmp-editor=\"1\"] strong'))",
                    "returnByValue": True,
                }))["result"]["value"]
                await press_key("Backspace", "Backspace", 8)
                after_inline_bs = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        return { hasStrong: Boolean(ed.querySelector('strong')), text: ed.textContent || '' };
                    })()""",
                    "returnByValue": True,
                })
                assert has_strong_before_bs is True, "expected **undo** to convert before Backspace"
                assert after_inline_bs["result"]["value"]["hasStrong"] is False and "**undo" in after_inline_bs["result"]["value"]["text"], after_inline_bs

                # 3. Block triggers: - bullet list + Backspace unwrap, 1. ordered list, > blockquote, ``` code block + lossless submit.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        cmp.value = '';
                        cmp.querySelector('[data-cmp-editor="1"]').focus();
                    })()""",
                    "returnByValue": True,
                })
                await type_text("- ")
                await press_key("Backspace", "Backspace", 8)
                ul_unwrapped = (await call("Runtime.evaluate", {
                    "expression": "Boolean(document.querySelector('[data-channel-feed-composer] imp-composer [data-cmp-editor=\"1\"] ul'))",
                    "returnByValue": True,
                }))["result"]["value"]
                assert ul_unwrapped is False, "Backspace in empty <li> should unwrap <ul>"

                await type_text("- item one")
                await press_key("Enter", "Enter", 13, shift=True)
                await type_text("item two")
                await press_key("Enter", "Enter", 13, shift=True)
                await press_key("Enter", "Enter", 13, shift=True)
                await type_text("1. step one")
                await press_key("Enter", "Enter", 13, shift=True)
                await press_key("Enter", "Enter", 13, shift=True)
                await type_text("> quoted **bold**")
                await press_key("Enter", "Enter", 13, shift=True)
                await press_key("Enter", "Enter", 13, shift=True)
                await type_text("``` ")
                await type_text("let x = 1;")
                block_live = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]');
                        return {
                            ulItems: Array.from(ed.querySelectorAll('ul li')).map(e => e.textContent),
                            olItems: Array.from(ed.querySelectorAll('ol li')).map(e => e.textContent),
                            quote: ed.querySelector('blockquote')?.textContent || '',
                            pre: ed.querySelector('pre code')?.textContent || '',
                            md: cmp.value,
                        };
                    })()""",
                    "returnByValue": True,
                })
                bl = block_live["result"]["value"]
                assert bl["ulItems"] == ["item one", "item two"], bl
                assert bl["olItems"] == ["step one"], bl
                assert "quoted" in bl["quote"], bl
                assert "let x = 1;" in bl["pre"], bl
                assert "- item one" in bl["md"] and "1. step one" in bl["md"] and "> quoted **bold**" in bl["md"] and "```" in bl["md"], bl
                # Submit live-formatted message and verify it lands cleanly in the feed.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-channel-feed-composer] imp-composer [data-composer-send]').click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const cards = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'));
                            return cards.find(c => c.innerText.includes('item one') && c.querySelector('pre.imp-md-codeblock'))?.innerText || null;
                        })()""",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"], "Submitted live-formatted post should render list/quote/codeblock in feed"
                for _ in range(20):
                    settled = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('.imp-mf-viewport')?.innerText.includes('item one'))",
                        "returnByValue": True,
                    })
                    if settled["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)

                # Clicking attached image opens lightbox popup without losing state.
                await call("Runtime.evaluate", {
                    "expression": "(() => { const b = document.querySelector('[data-mf-scroller] .imp-md-att-img-btn'); b.focus(); b.click(); })()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const pop = document.querySelector('imp-popup.is-open');
                            const card = pop?.querySelector('.imp-popup-card');
                            return {
                                hasImg: Boolean(card?.querySelector('.imp-md-lightbox-img')),
                                focusInPopup: Boolean(card && (card === document.activeElement || card.contains(document.activeElement))),
                                hasOrigin: Boolean(card && card.style.transformOrigin && card.style.transformOrigin !== 'center'),
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]["hasImg"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"]["hasImg"] and r["result"]["value"]["focusInPopup"] and r["result"]["value"]["hasOrigin"], r["result"]["value"]
                await call("Runtime.evaluate", {
                    "expression": "window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r_esc = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            openCount: document.querySelectorAll('imp-popup.is-open').length,
                            restoredFocus: document.activeElement === document.querySelector('[data-mf-scroller] .imp-md-att-img-btn'),
                        }))()""",
                        "returnByValue": True,
                    })
                    if r_esc["result"]["value"]["openCount"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert r_esc["result"]["value"]["openCount"] == 0 and r_esc["result"]["value"]["restoredFocus"], r_esc["result"]["value"]

                # Verify untagged store_reply-style agent reply (kind:'message', body.body, edge -> node:<root> without replies_to tag)
                # and body.report reply render cleanly in both channel-feed pill and thread (post-062734).
                await call("Runtime.evaluate", {
                    "expression": f"""(async () => {{
                        const rootId = {json.dumps(rv2['postId'])};
                        await window.IMP.api('/api/node', {{
                            body: {{
                                kind: 'message',
                                body: {{ body: 'Agent analysis via body.body', node_id: rootId, author: 'lead' }},
                                edges: ['node:' + rootId],
                            }},
                        }});
                        await window.IMP.api('/api/node', {{
                            body: {{
                                kind: 'message',
                                body: {{ report: 'Structured `report` reply', reply_to: rootId, author: 'chat' }},
                            }},
                        }});
                        await window.IMP.refresh();
                    }})()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const card = document.querySelector('[data-post-id="{rv2["postId"]}"]');
                            const foot = card?.querySelector('.imp-feed-foot');
                            const pill = card?.querySelector('.imp-feed-reply-btn');
                            const prev = card?.querySelector('.imp-feed-reply-preview');
                            const repMatches = ((card?.innerText || '').match(/\\b2 replies\\b/g) || []).length;
                            const pillR = pill?.getBoundingClientRect();
                            const prevR = prev?.getBoundingClientRect();
                            return {{
                                pill: pill?.textContent || '',
                                previewText: foot?.innerText || '',
                                pillInsideFoot: Boolean(foot && pill && foot.contains(pill)),
                                hasPreview: Boolean(prev && foot?.contains(prev)),
                                singleRow: Boolean(pillR && (!prevR || Math.abs(pillR.top - prevR.top) <= 6)),
                                repMatches,
                            }};
                        }})()""",
                        "returnByValue": True,
                    })
                    if "2 replies" in r["result"]["value"]["pill"] and "2 replies" in r["result"]["value"]["previewText"]:
                        break
                    await asyncio.sleep(0.15)
                assert "2 replies" in r["result"]["value"]["pill"], r["result"]["value"]
                assert "2 replies" in r["result"]["value"]["previewText"] and "`" not in r["result"]["value"]["previewText"], r["result"]["value"]
                assert (
                    r["result"]["value"]["pillInsideFoot"]
                    and r["result"]["value"]["hasPreview"]
                    and r["result"]["value"]["singleRow"]
                    and r["result"]["value"]["repMatches"] == 1
                ), r["result"]["value"]
                for _ in range(20):
                    settled = (await call("Runtime.evaluate", {
                        "expression": "(() => { const c = document.querySelector('[data-channel-thread-composer] .imp-cmp-send-caret'); const r = c?.getBoundingClientRect(); return Boolean(r && r.width > 0 && r.height > 0); })()",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if settled:
                        break
                    await asyncio.sleep(0.1)
                slack_ux_res = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const refreshCount = document.querySelectorAll('.w-slack-refresh-btn, [data-action="refresh-feed"], [data-action="refresh-thread"]').length;
                        const inspectComposer = (dockSel) => {
                            const dock = document.querySelector(dockSel);
                            const paneBody = dock?.closest('.pane-body');
                            const cmp = dock?.querySelector('imp-composer');
                            const btn = cmp?.querySelector('.imp-composer-btn');
                            const caret = cmp?.querySelector('.imp-cmp-send-caret');
                            const ed = cmp?.querySelector('[data-cmp-editor="1"]');
                            const menu = cmp?.querySelector('[data-cmp-send-menu]');
                            const fmtBtn = cmp?.querySelector('[data-cmp-act="fmt-toggle"]');
                            const paneR = paneBody?.getBoundingClientRect();
                            const cmpR = cmp?.getBoundingClientRect();
                            const btnR = btn?.getBoundingClientRect();
                            const caretR = caret?.getBoundingClientRect();
                            const btnCs = btn ? getComputedStyle(btn) : null;
                            const caretCs = caret ? getComputedStyle(caret) : null;
                            const emptyBtnBg = btnCs ? btnCs.backgroundColor : '';
                            const emptyCaretBg = caretCs ? caretCs.backgroundColor : '';
                            if (ed) {
                                ed.textContent = 'hello';
                                ed.dispatchEvent(new Event('input', { bubbles: true }));
                            }
                            const typedBtnBg = btn ? getComputedStyle(btn).backgroundColor : '';
                            const typedCaretBg = caret ? getComputedStyle(caret).backgroundColor : '';
                            // Open Send dropdown via caret click and verify visible, non-clipped geometry inside pane.
                            caret?.click();
                            const menuR = menu?.getBoundingClientRect();
                            const menuCs = menu ? getComputedStyle(menu) : null;
                            const menuItems = menu ? menu.querySelectorAll('[data-send-opt]').length : 0;
                            const menuVisibleInPane = Boolean(
                                menu && !menu.hidden && !menu.classList.contains('hidden')
                                && menuCs && menuCs.display !== 'none'
                                && menuR && paneR && caretR
                                && menuR.width >= 160 && menuR.height >= 60
                                && menuR.left >= paneR.left - 4 && menuR.right <= paneR.right + 4
                                && menuR.top >= paneR.top && menuR.bottom <= caretR.top + 4
                            );
                            // Clicking 'Clear draft' clears editor and closes menu.
                            menu?.querySelector('[data-send-opt="clear"]')?.click();
                            const clearedVal = cmp?.value || '';
                            const menuClosedAfterClear = Boolean(menu && (menu.hidden || menu.classList.contains('hidden')));
                            // Verify expanded Aa toolbar keeps balanced bottom/side clearance.
                            fmtBtn?.click();
                            const expandedR = cmp?.getBoundingClientRect();
                            const expandedBottomGap = expandedR && paneR ? paneR.bottom - expandedR.bottom : -1;
                            fmtBtn?.click();
                            return {
                                caretVisible: Boolean(caret && caretCs && caretCs.display !== 'none'),
                                emptyBgSame: Boolean(emptyBtnBg && emptyBtnBg === emptyCaretBg),
                                typedBgSame: Boolean(typedBtnBg && typedBtnBg === typedCaretBg),
                                emptyDiffersFromTyped: Boolean(emptyBtnBg && typedBtnBg && emptyBtnBg !== typedBtnBg),
                                splitInnerRadiiZero: Boolean(
                                    btnCs && caretCs
                                    && btnCs.borderTopRightRadius === '0px'
                                    && btnCs.borderBottomRightRadius === '0px'
                                    && caretCs.borderTopLeftRadius === '0px'
                                    && caretCs.borderBottomLeftRadius === '0px'
                                ),
                                splitSeamGapPx: btnR && caretR ? Math.abs(caretR.left - btnR.right) : 99,
                                splitHeightDiffPx: btnR && caretR ? Math.abs(caretR.height - btnR.height) : 99,
                                leftGap: cmpR && paneR ? cmpR.left - paneR.left : -1,
                                rightGap: cmpR && paneR ? paneR.right - cmpR.right : -1,
                                bottomGap: cmpR && paneR ? paneR.bottom - cmpR.bottom : -1,
                                expandedBottomGap,
                                menuItems,
                                menuVisibleInPane,
                                clearedVal,
                                menuClosedAfterClear,
                                dockBorderTop: dock ? getComputedStyle(dock).borderTopWidth : '',
                            };
                        };
                        return {
                            refreshCount,
                            feed: inspectComposer('[data-channel-feed-composer]'),
                            thread: inspectComposer('[data-channel-thread-composer]'),
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert slack_ux_res["refreshCount"] == 0, slack_ux_res
                for pane_key in ("feed", "thread"):
                    ux = slack_ux_res[pane_key]
                    assert ux["caretVisible"] and ux["emptyBgSame"] and ux["typedBgSame"], (pane_key, ux)
                    assert ux["emptyDiffersFromTyped"], (pane_key, ux)
                    assert ux["splitInnerRadiiZero"] and ux["splitSeamGapPx"] <= 1.0 and ux["splitHeightDiffPx"] <= 1.0, (pane_key, ux)
                    assert ux["leftGap"] >= 12 and ux["rightGap"] >= 12 and abs(ux["leftGap"] - ux["rightGap"]) <= 4, (pane_key, ux)
                    assert 10 <= ux["bottomGap"] <= 28 and 10 <= ux["expandedBottomGap"] <= 28, (pane_key, ux)
                    assert ux["menuItems"] == 3 and ux["menuVisibleInPane"] and ux["clearedVal"] == "" and ux["menuClosedAfterClear"], (pane_key, ux)
                    assert ux["dockBorderTop"] == "0px", (pane_key, ux)
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-post-id=\"{rv2['postId']}\"] .imp-feed-reply-btn').click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => Array.from(document.querySelectorAll('[data-widget="thread"] .imp-feed-item[data-reply-id]')).map(e => e.innerText))()""",
                        "returnByValue": True,
                    })
                    agent_replies = r["result"]["value"]
                    if any("Agent analysis via body.body" in t for t in agent_replies) and any("Structured report reply" in t for t in agent_replies):
                        break
                    await asyncio.sleep(0.15)
                assert any("Agent analysis via body.body" in t for t in agent_replies), agent_replies
                assert any("Structured report reply" in t for t in agent_replies), agent_replies

                # Verify preset:channels via window-select activates cleanly too.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const ws = document.querySelector('[data-action="window-select"]');
                        ws.value = 'preset:channels';
                        ws.dispatchEvent(new Event('change', {bubbles: true}));
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent),
                            ch: Boolean(document.querySelector('[data-widget="channels"]')),
                            overflow: document.documentElement.scrollWidth - window.innerWidth,
                        }))()""",
                        "returnByValue": True,
                    })
                    pv = r["result"]["value"]
                    if pv["tabs"] == ["Channels"] and pv["ch"]:
                        break
                    await asyncio.sleep(0.15)
                assert pv["tabs"] == ["Channels"] and pv["ch"] and pv["overflow"] <= 0, pv

                # Closing optional right thread pane and clicking '1 reply' re-opens it with the thread.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const tp = document.querySelector('#stage .pane[data-pane-kind="thread"]');
                        tp?.querySelector('.pane-hdr [data-action="pane-close"]')?.click();
                    })()""",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('#stage .pane[data-pane-kind=\"thread\"]').length",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"] == 0, "thread pane should close"

                # Switch back to #design and verify closing/re-opening optional right thread pane restores 'Looks crisp @worker1!'.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-widget=\"channels\"] [data-channel-tag=\"design\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.querySelector('[data-widget=\"channel-feed\"]')?.dataset.channelTag || ''",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] == "design":
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-mf-scroller] .imp-feed-reply-btn')?.click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            hasThread: Boolean(document.querySelector('#stage .pane[data-pane-kind="thread"]')),
                            threadText: document.querySelector('[data-widget="thread"]')?.innerText || '',
                        }))()""",
                        "returnByValue": True,
                    })
                    rt = r["result"]["value"]
                    if rt["hasThread"] and "Looks crisp @worker1!" in rt["threadText"]:
                        break
                    await asyncio.sleep(0.15)
                assert rt["hasThread"] and "Looks crisp @worker1!" in rt["threadText"], rt

                # Check narrow/mobile viewport overflow <= 0 as well.
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.2)
                mob = await call("Runtime.evaluate", {
                    "expression": "document.documentElement.scrollWidth - window.innerWidth",
                    "returnByValue": True,
                })
                assert mob["result"]["value"] <= 0, mob
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    if let Ok(raw) = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/layouts/channels.tmux")) {
        assert!(
            raw.contains("# 3-column Channel View workspace"),
            "ui/layouts/channels.tmux should use Channel View copy"
        );
    }
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Slack CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let edges = u.store.edge_list(None, None).unwrap();
    let nodes = u
        .store
        .node_query(impromptu_store::NodeQuery {
            owner: None,
            tags: vec!["post".into()],
            limit: Some(50),
            ..Default::default()
        })
        .unwrap();
    let rich_post = nodes
        .iter()
        .find(|n| {
            n.body["text"]
                .as_str()
                .is_some_and(|t| t.contains("**Hello**") && t.contains("@worker1"))
        })
        .expect("rich post stored");
    assert!(edges.iter().any(|e| e.src == rich_post.id && e.dst == "agent:worker1"));
    assert!(edges.iter().any(|e| e.src == rich_post.id && e.dst == "role:lead"));
    assert!(!edges.iter().any(|e| e.src == rich_post.id && e.dst == "agent:example.com"));
    let snap = impromptu_store::list_tags_snapshot(&u.store).unwrap();
    assert!(snap
        .node_tags
        .iter()
        .any(|nt| nt.node_id == rich_post.id && nt.tag == "design"));
    assert!(snap
        .node_tags
        .iter()
        .any(|nt| nt.node_id == rich_post.id && nt.tag == "general"));
    assert!(!snap
        .node_tags
        .iter()
        .any(|nt| nt.node_id == rich_post.id && nt.tag == "section"));
    let reply_post = nodes
        .iter()
        .find(|n| {
            n.body["text"]
                .as_str()
                .is_some_and(|t| t.contains("Looks crisp @worker1!"))
        })
        .expect("thread reply stored");
    assert!(edges.iter().any(|e| e.src == reply_post.id && e.dst == "agent:worker1"));
    u.end().await;
}

#[tokio::test]
async fn cdp_skip_exit_77_returns_none_instead_of_false_success() {
    let out = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], false).await;
    assert!(
        out.is_none(),
        "exit(77) with require_cdp=false must map to None so callers skip post-CDP DB assertions"
    );
}

#[tokio::test]
#[should_panic(expected = "IMP_REQUIRE_CDP=1")]
async fn cdp_require_cdp_panics_on_exit_77() {
    let _ = run_cdp_python_script_opt("import sys; sys.exit(77)", &[], true).await;
}

#[tokio::test]
async fn project_details_open_slack_cdp_e2e() {
    if !require_chrome_or_skip("slack_layout_test") {
        return;
    }
    let u = Ui::start_cfg("cdp_project_open_slack.db", |mut c| {
        c.poll_ms = 15;
        c
    })
    .await;

    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                port = open(f"{udir}/DevToolsActivePort").read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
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
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})

                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Projects'))",
                        "returnByValue": True,
                    })
                    if r.get("result", {}).get("value") is True:
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Projects')?.click()",
                    "returnByValue": True,
                })

                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-project-view=\"Channels\"]') && document.querySelector('[data-action=\"open-channels-layout-card\"]') && document.querySelector('[data-channels-pane=\"thread\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"] is True, "Project Details missing Open Slack card controls"

                # 1. Card Open Slack -> focuses Slack window in-place.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"open-channels-layout-card\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind), tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent) }))()",
                        "returnByValue": True,
                    })
                    sv = r["result"]["value"]
                    if sv["activeWin"] == "Channels" and sv["paneKinds"] == ["channels", "channel-feed", "thread"]:
                        break
                    await asyncio.sleep(0.15)
                assert sv["activeWin"] == "Channels" and sv["paneKinds"] == ["channels", "channel-feed", "thread"], sv
                assert "Projects" in sv["tabs"], sv

                # 2. Return to Projects and click Thread chip on Slack card -> focuses Thread pane in Slack.
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Projects')?.click()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab.active')?.textContent || ''", "returnByValue": True})
                    if r["result"]["value"] == "Projects":
                        break
                    await asyncio.sleep(0.15)

                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-channels-pane=\"thread\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-channels-pane=\"thread\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', activeKind: document.querySelector('#stage .pane.active')?.dataset?.paneKind || '' }))()",
                        "returnByValue": True,
                    })
                    tv = r["result"]["value"]
                    if tv["activeWin"] == "Channels" and tv["activeKind"] == "thread":
                        break
                    await asyncio.sleep(0.15)
                assert tv["activeWin"] == "Channels" and tv["activeKind"] == "thread", tv

                # 3. Return to Projects, close Slack window, click card Open Slack -> activates preset:channels fallback.
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Projects')?.click()",
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab.active')?.textContent || ''", "returnByValue": True})
                    if r["result"]["value"] == "Projects":
                        break
                    await asyncio.sleep(0.15)

                await call("Runtime.evaluate", {
                    "expression": "(() => { const id = Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent === 'Channels')?.getAttribute('data-window-id'); return id ? window.IMP.runCmd({ cmd: 'kill-window', target: id }) : null; })()",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(20):
                    r = await call("Runtime.evaluate", {
                        "expression": "Array.from(document.querySelectorAll('.w-win-tab')).map(e => e.textContent)",
                        "returnByValue": True,
                    })
                    if "Channels" not in r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert "Channels" not in r["result"]["value"], r["result"]["value"]

                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-action=\"open-channels-layout-card\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.1)
                assert r["result"]["value"], "open-slack-layout-card button did not render"
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"open-channels-layout-card\"]')?.click()",
                    "returnByValue": True,
                })
                for _ in range(25):
                    r = await call("Runtime.evaluate", {
                        "expression": "(() => ({ activeWin: document.querySelector('.w-win-tab.active')?.textContent || '', paneKinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind) }))()",
                        "returnByValue": True,
                    })
                    fv = r["result"]["value"]
                    if fv["activeWin"] == "Channels" and fv["paneKinds"] == ["channels", "channel-feed", "thread"]:
                        break
                    await asyncio.sleep(0.15)
                assert fv["activeWin"] == "Channels" and fv["paneKinds"] == ["channels", "channel-feed", "thread"], fv
                assert not errs, f"Uncaught JS errors: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
    let addr_url = format!("http://{}", u.addr);
    let Some(out) = run_cdp_python_script(py, &[&addr_url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn slack_wave2b_keyed_dom_optimistic_and_arrival_highlight_cdp() {
    if !require_chrome_or_skip("slack_layout_test") {
        return;
    }
    let u = Ui::start_cfg("slack_wave2b.db", |c| c).await;
    let p1 = u
        .req(
            "POST",
            "/api/node",
            Some(r##"{"kind":"post","body":{"text":"Initial post alpha **bold**","author":"human","channel":"general"}}"##),
            201,
        )
        .await;
    let p1_id = p1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r##"{{"node_id":"{p1_id}","add":["general"]}}"##)),
        200,
    )
    .await;
    let r1 = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r##"{{"kind":"post","body":{{"text":"Initial reply","author":"worker1","channel":"general","reply_to":"{p1_id}"}},"edges":["node:{p1_id}"]}}"##
            )),
            201,
        )
        .await;
    let r1_id = r1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(r##"{{"src":"{r1_id}","dst":"node:{p1_id}","tags":["replies_to"]}}"##)),
        201,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, p1_id, r1_id = sys.argv[1], sys.argv[2], sys.argv[3]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(80):
            try:
                with open(f"{udir}/DevToolsActivePort", "r") as f:
                    port = int(f.read().splitlines()[0].strip())
                break
            except Exception:
                time.sleep(0.1)
        assert port
        page_ws = None
        for _ in range(50):
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                for t in targets:
                    if t.get("type") == "page":
                        page_ws = t["webSocketDebuggerUrl"]
                        break
                if page_ws:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        assert page_ws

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
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": f"Boolean(document.querySelector('[data-mf-scroller] [data-post-id=\"{p1_id}\"]'))",
                        "returnByValue": True,
                    })
                    if r.get("result", {}).get("value"):
                        break
                    await asyncio.sleep(0.15)
                assert r.get("result", {}).get("value")

                # Open thread p1_id and capture keyed DOM references.
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-mf-scroller] [data-post-id=\"{p1_id}\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": f"Boolean(document.querySelector('[data-widget=\"thread\"] [data-reply-id=\"{r1_id}\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
                assert r["result"]["value"]

                init_state = (await call("Runtime.evaluate", {
                    "expression": f"""(() => {{
                        window.__keptCh = document.querySelector('[data-widget="channels"] [data-channel-tag="general"]');
                        window.__keptPost = document.querySelector('[data-mf-scroller] [data-post-id="{p1_id}"]');
                        window.__keptReply = document.querySelector('[data-widget="thread"] [data-reply-id="{r1_id}"]');
                        return {{
                            initialPostArrived: window.__keptPost.classList.contains('is-newly-arrived'),
                            initialReplyArrived: window.__keptReply.classList.contains('is-newly-arrived'),
                        }};
                    }})()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert not init_state["initialPostArrived"] and not init_state["initialReplyArrived"], init_state

                # External post arrives via API + refresh: existing DOM nodes keep === identity & new post gets arrival highlight.
                ext = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const nr = await window.IMP.api('/api/node', {
                            skipStateRefresh: true,
                            body: { kind: 'post', body: { text: 'External arrival ping', author: 'worker1', channel: 'general' } },
                        });
                        const nid = nr.data.node.id;
                        await window.IMP.api('/api/tags/apply', {
                            skipStateRefresh: true,
                            body: { node_id: nid, add: ['general'], source: 'worker1' },
                        });
                        await window.IMP.refresh();
                        const newEl = document.querySelector(`[data-mf-scroller] [data-post-id="${nid}"]`);
                        return {
                            nid,
                            chSame: document.querySelector('[data-widget="channels"] [data-channel-tag="general"]') === window.__keptCh,
                            postSame: document.querySelector('[data-mf-scroller] [data-post-id="' + """ + json.dumps(p1_id) + """ + '"]') === window.__keptPost,
                            replySame: document.querySelector('[data-widget="thread"] [data-reply-id="' + """ + json.dumps(r1_id) + """ + '"]') === window.__keptReply,
                            newHasArrive: Boolean(newEl && newEl.classList.contains('is-newly-arrived')),
                            oldHasArrive: window.__keptPost.classList.contains('is-newly-arrived'),
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert ext["chSame"] and ext["postSame"] and ext["replySame"], ext
                assert ext["newHasArrive"] and not ext["oldHasArrive"], ext

                # 0ms optimistic send (delayed /api/node) -> immediate .is-optimistic -> reconciles on ack.
                opt_ok = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const origFetch = window.fetch;
                        let delayedNext = true;
                        window.fetch = async (input, init) => {
                            const urlStr = typeof input === 'string' ? input : (input && input.url) || '';
                            if (delayedNext && urlStr.includes('/api/node')) {
                                delayedNext = false;
                                await new Promise(r => setTimeout(r, 180));
                            }
                            return origFetch(input, init);
                        };
                        try {
                            const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                            cmp.value = 'Optimistic rocket';
                            document.querySelector('[data-channel-feed-composer] imp-composer [data-composer-send]').click();
                            await new Promise(r => setTimeout(r, 20));
                            const immEl = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'))
                                .find(e => e.innerText.includes('Optimistic rocket'));
                            const immOpt = Boolean(immEl && immEl.classList.contains('is-optimistic'));
                            for (let i = 0; i < 30; i++) {
                                const settled = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'))
                                    .find(e => e.innerText.includes('Optimistic rocket') && !e.classList.contains('is-optimistic'));
                                if (settled) {
                                    return { immOpt, settledId: settled.dataset.postId || '' };
                                }
                                await new Promise(r => setTimeout(r, 40));
                            }
                            return { immOpt, settledId: '' };
                        } finally {
                            window.fetch = origFetch;
                        }
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert opt_ok["immOpt"] and opt_ok["settledId"] and not opt_ok["settledId"].startswith("optimistic-"), opt_ok

                # Failed /api/node rolls back optimistic row and restores composer draft.
                opt_fail = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const origFetch = window.fetch;
                        window.fetch = async (input, init) => {
                            const urlStr = typeof input === 'string' ? input : (input && input.url) || '';
                            if (urlStr.includes('/api/node')) {
                                await new Promise(r => setTimeout(r, 120));
                                return new Response(JSON.stringify({ error: 'simulated boom' }), {
                                    status: 500,
                                    headers: { 'Content-Type': 'application/json' },
                                });
                            }
                            return origFetch(input, init);
                        };
                        try {
                            const cmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                            const sendBtn = cmp.querySelector('[data-composer-send]');
                            for (let i = 0; i < 30 && sendBtn.disabled; i++) {
                                await new Promise(r => setTimeout(r, 15));
                            }
                            cmp.value = 'Failing optimistic post';
                            sendBtn.click();
                            await new Promise(r => setTimeout(r, 20));
                            const immCount = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'))
                                .filter(e => e.innerText.includes('Failing optimistic post') && e.classList.contains('is-optimistic')).length;
                            for (let i = 0; i < 30; i++) {
                                const rem = Array.from(document.querySelectorAll('[data-mf-scroller] .imp-feed-item'))
                                    .filter(e => e.innerText.includes('Failing optimistic post')).length;
                                if (rem === 0 && cmp.value === 'Failing optimistic post') {
                                    return { immCount, rolledBack: true, restoredVal: cmp.value };
                                }
                                await new Promise(r => setTimeout(r, 40));
                            }
                            return { immCount, rolledBack: false, restoredVal: cmp.value };
                        } finally {
                            window.fetch = origFetch;
                        }
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert opt_fail["immCount"] == 1 and opt_fail["rolledBack"] and opt_fail["restoredVal"] == "Failing optimistic post", opt_fail
                assert not errs, f"JS runtime errors: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
    let Some(out) = run_cdp_python_script(py, &[&url, &p1_id, &r1_id]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Wave 2B CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn slack_wave3_hierarchy_collapsible_thread_and_badges_cdp() {
    if !require_chrome_or_skip("slack_layout_test") {
        return;
    }
    let u = Ui::start_cfg("slack_wave3.db", |c| c).await;
    let p1 = u
        .req(
            "POST",
            "/api/node",
            Some(r##"{"kind":"post","body":{"text":"`[AGENTS.md: 2026-11-24.1 (Nov 24 14:45 PT)]` Check (`node-123`) status","author":"human","channel":"general"}}"##),
            201,
        )
        .await;
    let p1_id = p1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r##"{{"node_id":"{p1_id}","add":["general","design"]}}"##)),
        200,
    )
    .await;
    let r1 = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r##"{{"kind":"post","body":{{"text":"`[AGENTS.md: 2026-11-24.1 (Nov 24 14:45 PT)]` Confirmed fix","author":"worker1","channel":"general","reply_to":"{p1_id}"}},"edges":["node:{p1_id}"]}}"##
            )),
            201,
        )
        .await;
    let r1_id = r1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(r##"{{"src":"{r1_id}","dst":"node:{p1_id}","tags":["replies_to"]}}"##)),
        201,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, p1_id, r1_id = sys.argv[1], sys.argv[2], sys.argv[3]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(80):
            try:
                with open(f"{udir}/DevToolsActivePort", "r") as f:
                    port = int(f.read().splitlines()[0].strip())
                break
            except Exception:
                time.sleep(0.1)
        assert port
        page_ws = None
        for _ in range(50):
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                for t in targets:
                    if t.get("type") == "page":
                        page_ws = t["webSocketDebuggerUrl"]
                        break
                if page_ws:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        assert page_ws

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
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": url})

                for _ in range(100):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => ({{
                            post: Boolean(document.querySelector('[data-post-id="{p1_id}"]')),
                            repPrev: Boolean(document.querySelector('[data-post-id="{p1_id}"] .w-slack-reply-preview')),
                            thread: Boolean(document.querySelector('[data-widget="thread"]')),
                            channels: Boolean(document.querySelector('[data-widget="channels"]')),
                        }}) )()""",
                        "returnByValue": True,
                    })
                    v = r["result"]["value"]
                    if v["post"] and v["repPrev"] and v["thread"] and v["channels"]:
                        break
                    await asyncio.sleep(0.1)

                w3 = (await call("Runtime.evaluate", {
                    "expression": f"""(() => {{
                        const threadEl = document.querySelector('[data-widget="thread"]');
                        const threadPane = document.querySelector('.pane[data-pane-kind="thread"]');
                        const feedPane = document.querySelector('.pane[data-pane-kind="channel-feed"]');
                        const post = document.querySelector('[data-post-id="{p1_id}"]');
                        const pills = Array.from(post.querySelectorAll('.imp-feed-chip.is-neutral')).map(e => e.textContent);
                        const wm = post.querySelector('.imp-md-watermark');
                        const wmSum = wm?.querySelector('.imp-md-watermark-sum')?.textContent || '';
                        const repFoot = post.querySelector('.imp-feed-foot');
                        const repPrevTxt = repFoot?.textContent || '';
                        const repPrevTitle = repFoot?.querySelector('[title]')?.getAttribute('title') || '';
                        const codeEl = post.querySelector('.imp-md-code');
                        const codePadL = codeEl ? parseFloat(getComputedStyle(codeEl).paddingLeft) : -1;
                        const chAct = document.querySelector('[data-channel-list] imp-row.selected[data-channel-tag="general"]');
                        const chActBg = chAct ? getComputedStyle(chAct).backgroundColor : '';
                        const unreadPills = document.querySelectorAll('.w-ch-count.has-unread').length;
                        const form = document.querySelector('[data-create-channel-form]');
                        const formInitiallyHidden = Boolean(form && getComputedStyle(form).display === 'none');
                        document.querySelector('[data-action="toggle-create-channel"]').click();
                        const formOpened = Boolean(form && !form.classList.contains('hidden') && document.activeElement === document.querySelector('[data-new-channel-input]'));
                        document.querySelector('[data-action="toggle-create-channel"]').click();
                        return {{
                            hasCloseOnEmpty: Boolean(threadEl.querySelector('[data-action="channel-close-thread"]')),
                            initThreadPaneW: Math.round(threadPane.getBoundingClientRect().width),
                            initFeedPaneW: Math.round(feedPane.getBoundingClientRect().width),
                            pills,
                            avatarHuman: Boolean(post.querySelector('.imp-feed-avatar.is-human')),
                            wmCollapsed: Boolean(wm && !wm.open && wmSum.includes('AGENTS.md')),
                            repPrevTxt,
                            repPrevTitle,
                            codePadL,
                            chActBg,
                            unreadPills,
                            formInitiallyHidden,
                            formOpened,
                        }};
                    }})()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert w3["hasCloseOnEmpty"] and w3["initThreadPaneW"] >= 300 and w3["initFeedPaneW"] < 900, w3
                assert w3["pills"] == ["#design"], f"Should omit #general pill in #general: {w3}"
                assert w3["avatarHuman"] and w3["wmCollapsed"], w3
                assert "1 reply" in w3["repPrevTxt"] and "2026-11-24.1" in w3["repPrevTitle"], w3
                scrolled_state = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const list = document.querySelector('[data-mf-scroller]');
                        const body = document.querySelector('.imp-mf-viewport');
                        if (!list || !body) return null;
                        const init = body.getAttribute('data-scrolled') || '';
                        const pad = document.createElement('div');
                        pad.style.height = '1200px';
                        pad.style.flexShrink = '0';
                        list.appendChild(pad);
                        list.scrollTop = 80;
                        list.dispatchEvent(new Event('scroll'));
                        const after = body.getAttribute('data-scrolled') || '';
                        list.scrollTop = 0;
                        list.dispatchEvent(new Event('scroll'));
                        pad.remove();
                        return { init, after, reset: body.getAttribute('data-scrolled') || '' };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert scrolled_state == {"init": "", "after": "1", "reset": ""}, scrolled_state
                assert 0 <= w3["codePadL"] <= 3.5, w3
                assert w3["chActBg"] != "rgb(37, 99, 235)" and w3["unreadPills"] == 2, w3
                assert w3["formInitiallyHidden"] and w3["formOpened"], w3

                # Click x on empty desktop Thread pane to collapse 3rd column (+460px for feed).
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"channel-close-thread\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(50):
                    emp_col = (await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            collapsedAttr: document.querySelector('[data-widget="thread"]')?.getAttribute('data-thread-collapsed'),
                            threadPaneW: Math.round(document.querySelector('.pane[data-pane-kind="thread"]').getBoundingClientRect().width),
                            feedPaneW: Math.round(document.querySelector('.pane[data-pane-kind="channel-feed"]').getBoundingClientRect().width),
                        }))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if emp_col["collapsedAttr"] == "1" and emp_col["threadPaneW"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert emp_col["collapsedAttr"] == "1" and emp_col["threadPaneW"] == 0 and emp_col["feedPaneW"] >= 1050, emp_col

                # Click post to expand desktop Thread, inspect agent role chip + reply watermark, then close via x.
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-post-id=\"{p1_id}\"] .imp-feed-reply-btn').click()",
                    "returnByValue": True,
                })
                for _ in range(50):
                    open_v = (await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const threadEl = document.querySelector('[data-widget="thread"]');
                            const threadPane = document.querySelector('.pane[data-pane-kind="thread"]');
                            const feedPane = document.querySelector('.pane[data-pane-kind="channel-feed"]');
                            const rep = document.querySelector('[data-reply-id="{r1_id}"]');
                            return {{
                                collapsedAttr: threadEl.getAttribute('data-thread-collapsed'),
                                threadPaneW: Math.round(threadPane.getBoundingClientRect().width),
                                feedPaneW: Math.round(feedPane.getBoundingClientRect().width),
                                title: threadEl.querySelector('[data-channel-thread-title]')?.textContent || '',
                                hasClose: Boolean(threadEl.querySelector('[data-action="channel-close-thread"]')),
                                repAvatarAgent: Boolean(rep?.querySelector('.imp-feed-avatar.is-agent')),
                                repRoleBadge: rep?.querySelector('.imp-feed-role')?.textContent || '',
                                repWmCollapsed: Boolean(rep?.querySelector('.imp-md-watermark') && !rep.querySelector('.imp-md-watermark').open),
                            }};
                        }})()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if open_v["collapsedAttr"] is None and open_v["threadPaneW"] >= 300 and open_v["repAvatarAgent"]:
                        break
                    await asyncio.sleep(0.1)
                assert open_v["collapsedAttr"] is None and open_v["threadPaneW"] >= 300 and open_v["title"] == "Thread" and open_v["hasClose"], open_v
                assert open_v["repAvatarAgent"] and open_v["repRoleBadge"] == "agent" and open_v["repWmCollapsed"], open_v

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"channel-close-thread\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(50):
                    closed_v = (await call("Runtime.evaluate", {
                        "expression": """(() => ({
                            collapsedAttr: document.querySelector('[data-widget="thread"]')?.getAttribute('data-thread-collapsed'),
                            threadPaneW: Math.round(document.querySelector('.pane[data-pane-kind="thread"]').getBoundingClientRect().width),
                            feedPaneW: Math.round(document.querySelector('.pane[data-pane-kind="channel-feed"]').getBoundingClientRect().width),
                        }))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if closed_v["collapsedAttr"] == "1" and closed_v["threadPaneW"] == 0:
                        break
                    await asyncio.sleep(0.1)
                assert closed_v["collapsedAttr"] == "1" and closed_v["threadPaneW"] == 0 and closed_v["feedPaneW"] >= 1050, closed_v

                # Opening p1_id marks p1_id + r1_id read:$USER; then new post in inactive #design sets #design unread pill; switching to #design + Mark read clears it.
                for _ in range(50):
                    cleared_init = (await call("Runtime.evaluate", {
                        "expression": "document.querySelectorAll('.w-ch-count.has-unread').length",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if cleared_init == 0:
                        break
                    await asyncio.sleep(0.1)
                assert cleared_init == 0, f"Opening p1_id should clear initial unreads: {cleared_init}"

                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const r = await fetch('/api/node', {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ kind: 'post', body: { text: 'Unread design ping', author: 'worker1', channel: 'design' } }),
                        });
                        const d = await r.json();
                        await fetch('/api/tags/apply', {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ node_id: d.node.id, add: ['design'] }),
                        });
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(50):
                    unr = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const cnt = document.querySelector('[data-channel-tag="design"] .w-ch-count');
                            return { hasUnread: Boolean(cnt?.classList.contains('has-unread')), text: cnt?.textContent || '' };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if unr["hasUnread"]:
                        break
                    await asyncio.sleep(0.1)
                assert unr["hasUnread"] and unr["text"] == "1", unr
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-channel-tag=\"design\"]').click()", "returnByValue": True})
                for _ in range(50):
                    mr_vis = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-action=\"mark-channel-read\"]:not(.hidden)'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if mr_vis:
                        break
                    await asyncio.sleep(0.1)
                assert mr_vis, "Mark read button should be visible for unread #design channel"
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"mark-channel-read\"]').click()", "returnByValue": True})
                for _ in range(50):
                    clr = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-channel-tag=\"design\"] .w-ch-count')?.classList.contains('has-unread'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if not clr:
                        break
                    await asyncio.sleep(0.1)
                assert not clr, "Clicking Mark read in #design should clear unread pill"

                # New kind='message' post arriving in inactive #general triggers unread pill.
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const r = await fetch('/api/node', {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ kind: 'message', body: { text: 'Unread message-kind ping', author: 'worker1', channel: 'general' } }),
                        });
                        const d = await r.json();
                        await fetch('/api/tags/apply', {
                            method: 'POST',
                            headers: { 'Content-Type': 'application/json' },
                            body: JSON.stringify({ node_id: d.node.id, add: ['general'] }),
                        });
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(50):
                    unr_msg = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const cnt = document.querySelector('[data-channel-tag="general"] .w-ch-count');
                            return { hasUnread: Boolean(cnt?.classList.contains('has-unread')), text: cnt?.textContent || '' };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if unr_msg["hasUnread"]:
                        break
                    await asyncio.sleep(0.1)
                assert unr_msg["hasUnread"] and unr_msg["text"] == "1", unr_msg

                # Switching active_store_id reflects Store B's own read:$USER tags cleanly.
                store_sw = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const st = window.IMP.state();
                        const user = (st.human_user || 'human').toLowerCase();
                        st.active_store_id = 'store-b';
                        st.nodes = [
                            { id: 'mb-1', kind: 'message', created_at: 10, updated_at: 10, owner: 'human', body: { text: 'Store B ops msg', author: 'human', channel: 'ops' } },
                            { id: 'mb-2', kind: 'message', created_at: 11, updated_at: 11, owner: 'human', body: { text: 'Store B design msg', author: 'human', channel: 'design' } },
                        ];
                        st.node_tags = [
                            { node_id: 'mb-1', tag: 'ops' },
                            { node_id: 'mb-1', tag: `read:${user}` },
                            { node_id: 'mb-2', tag: 'design' },
                            { node_id: 'mb-2', tag: `read:${user}` },
                        ];
                        st.tags = [{ name: 'design', count: 1 }, { name: 'ops', count: 1 }];
                        window.TMUX_RERENDER?.();
                        return {
                            unreadAfterSwitch: document.querySelectorAll('.w-ch-count.has-unread').length,
                            opsCount: document.querySelector('[data-channel-tag="ops"] .w-ch-count')?.textContent || '',
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert store_sw["unreadAfterSwitch"] == 0 and store_sw["opsCount"] == "1", store_sw
                assert not errs, f"JS runtime errors: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
    let Some(out) = run_cdp_python_script(py, &[&url, &p1_id, &r1_id]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Wave 3 CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn slack_agent_links_and_message_thread_drilldown() {
    if !require_chrome_or_skip("slack_layout_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_agent_links.db",
        |s, _| {
            impromptu_swarm::actor_upsert_host_spawn(
                s,
                &impromptu_store::Caller::new("human:human"),
                impromptu_swarm::ActorUpsertReq {
                    id: Some("human:human".into()),
                    handles: vec!["human:human".into(), "role:human".into()],
                    ..Default::default()
                },
                &["role:human".into()],
            )
            .unwrap();
            upsert_agent(s, "lead", "lead", None, None, None);
            upsert_agent(s, "chat", "chat", None, None, None);
            upsert_agent(s, "worker1", "worker", None, None, None);
        },
        |mut c| {
            c.poll_ms = 15;
            c
        },
    )
    .await;

    let p1 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Checking @worker1 and [docs](https://example.com) in #general","author":"lead","channel":"general"}}"#),
            201,
        )
        .await;
    let p1_id = p1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p1_id}","add":["general"]}}"#)),
        200,
    )
    .await;
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{p1_id}","dst":"agent:worker1","tags":["mentions"]}}"#
        )),
        201,
    )
    .await;

    let r1 = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(
                r#"{{"kind":"post","body":{{"text":"Reply from chat to @lead","author":"chat","channel":"general","reply_to":"{p1_id}"}},"edges":["node:{p1_id}"]}}"#
            )),
            201,
        )
        .await;
    let r1_id = r1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(
            r#"{{"src":"{r1_id}","dst":"node:{p1_id}","tags":["replies_to"]}}"#
        )),
        201,
    )
    .await;

    let p2 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Second message body for thread drilldown","author":"lead","channel":"general"}}"#),
            201,
        )
        .await;
    let p2_id = p2["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p2_id}","add":["general"]}}"#)),
        200,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, p1_id, p2_id = sys.argv[1], sys.argv[2], sys.argv[3]

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as td:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={td}", "--window-size=1280,800", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        port = None
        for _ in range(80):
            try:
                with open(f"{td}/DevToolsActivePort", "r") as f:
                    port = int(f.read().splitlines()[0].strip())
                break
            except Exception:
                time.sleep(0.1)
        assert port
        ws_url = None
        for _ in range(50):
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                for t in targets:
                    if t.get("type") == "page":
                        ws_url = t["webSocketDebuggerUrl"]
                        break
                if ws_url:
                    break
            except Exception:
                pass
            time.sleep(0.1)
        assert ws_url

        async def run():
            async with websockets.connect(ws_url, max_size=16_000_000) as ws:
                mid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal mid
                    mid += 1
                    i = mid
                    await ws.send(json.dumps({"id": i, "method": m, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == i:
                            if "error" in msg:
                                raise RuntimeError(f"CDP {m}: {msg['error']}")
                            return msg["result"]
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": url})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if r.get("exceptionDetails"):
                        raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                async def wait_for(expr, desc="condition"):
                    last = None
                    for _ in range(80):
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"Timed out waiting for {desc}; last={last}")

                await wait_for(f"""(() => Boolean(document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author') && document.querySelector('[data-post-id="{p2_id}"]')))()""", "initial Slack feed")

                # Desktop Light: structure & non-nested interactives + bodyHitsTrigger
                chk = await ev(f"""(() => {{
                    const p1 = document.querySelector('[data-post-id="{p1_id}"]');
                    const rect = p1?.querySelector('.imp-feed-body')?.getBoundingClientRect();
                    const hit = rect ? document.elementFromPoint(rect.left + 8, rect.top + 8) : null;
                    return {{
                        tag: p1?.tagName,
                        isFeedItem: Boolean(p1?.classList.contains('imp-feed-item') && p1?.dataset.feedKey),
                        nestedBad: Boolean(p1?.querySelector('button button, [role="button"] button, [role="button"] a')),
                        bodyInsidePost: Boolean(hit && p1 && p1.contains(hit)),
                    }};
                }})()""")
                assert chk["tag"] == "ARTICLE" and chk["isFeedItem"] and not chk["nestedBad"] and chk["bodyInsidePost"], chk

                async def go_back_to_slack():
                    await ev("""(() => {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.includes('Channels'));
                        tab?.click();
                    })()""")
                    await wait_for(f"""(() => Boolean(document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author')))()""", "Slack feed after tab switch")

                async def assert_agent_detail(want_id):
                    try:
                        st = await wait_for(f"""(() => {{
                            const det = document.querySelector('.pane[data-pane-kind="agent-detail"] [data-agent-detail-wrap]');
                            const title = det?.querySelector('strong')?.textContent || '';
                            const win = document.querySelector('.w-win-tab.active')?.textContent || '';
                            return (title === '{want_id}' && win.includes('Agents')) ? {{ title, win }} : null;
                        }})()""", f"Agent Detail for {want_id}")
                    except AssertionError as e:
                        diag = await ev("""(() => ({
                            tabs: Array.from(document.querySelectorAll('.w-win-tab')).map(t => ({ txt: t.textContent, act: t.classList.contains('active') })),
                            panes: Array.from(document.querySelectorAll('#stage .pane')).map(p => ({ kind: p.dataset.paneKind, id: p.dataset.paneId })),
                            hasWidgetFn: typeof window.TMUX_WIDGETS?.['agent-detail'],
                            detTitle: document.querySelector('.pane[data-pane-kind="agent-detail"] [data-agent-detail-wrap] strong')?.textContent || '',
                            detBodyHtml: document.querySelector('.pane[data-pane-kind="agent-detail"] .pane-body')?.innerHTML?.slice(0, 400) || '',
                            popup: document.querySelector('#floatingLayer [data-widget-kind="popup"]')?.innerHTML?.slice(0, 300) || '',
                            agents: (window.IMP?.state()?.agents || []).map(a => a.id),
                            tmuxWins: (window.IMP_TMUX_STATE?.()?.state?.sessions?.[0]?.windows || []).map(w => ({ id: w.id, name: w.name, activePane: w.active_pane })),
                            events: (window.IMP_TMUX_STATE?.()?.events || []).slice(-30),
                            p13: window.IMP_TMUX_STATE?.()?.state?.sessions?.[0]?.windows?.find(w => w.name === 'Agents')?.root,
                        }))()""")
                        raise AssertionError(f"{e}; errs={errs}; diag={diag}")
                    assert st["title"] == want_id, st

                # 1) Tap author header (`lead`) -> opens Agent Detail(lead) without opening Thread on p1
                await ev(f"""document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author').click()""")
                await assert_agent_detail("lead")
                await go_back_to_slack()
                thread_open = await ev("""document.querySelector('.pane[data-pane-kind="thread"] [data-root-post]')?.dataset.rootPost || ''""")
                assert thread_open == "", f"Author click must not open thread, got {thread_open}"

                # 2) Tap inline `@worker1` mention -> Agent Detail(worker1)
                await ev(f"""document.querySelector('[data-post-id="{p1_id}"] .imp-feed-body .imp-md-mention[data-md-mention]').click()""")
                await assert_agent_detail("worker1")
                await go_back_to_slack()

                # 3) Tap reply preview author (`chat`) -> Agent Detail(chat)
                await ev(f"""document.querySelector('[data-post-id="{p1_id}"] .w-ch-reply-author[data-agent-link]').click()""")
                await assert_agent_detail("chat")
                await go_back_to_slack()

                # 4) Tap footer mention pills (`@role:lead` -> lead, `@worker1` -> worker1)
                await ev(f"""Array.from(document.querySelectorAll('[data-post-id="{p1_id}"] .imp-feed-chip.is-accent')).find(e => e.textContent === '@role:lead').click()""")
                await assert_agent_detail("lead")
                await go_back_to_slack()
                await ev(f"""Array.from(document.querySelectorAll('[data-post-id="{p1_id}"] .imp-feed-chip.is-accent')).find(e => e.textContent === '@worker1').click()""")
                await assert_agent_detail("worker1")
                await go_back_to_slack()

                # 5) Tap message body on p2 -> opens Thread view for p2
                await ev(f"""(() => {{
                    const r = document.querySelector('[data-post-id="{p2_id}"] .imp-feed-body').getBoundingClientRect();
                    document.elementFromPoint(r.left + 8, r.top + 8).click();
                }})()""")
                await wait_for(f"""(() => Boolean(document.querySelector('.pane[data-pane-kind="thread"] [data-root-post="{p2_id}"]')))()""", "p2 thread opened from body")

                # 6) Tap reply count button (non-author) on p1 -> opens Thread view for p1
                await ev(f"""(() => {{
                    const r = document.querySelector('[data-post-id="{p1_id}"] .imp-feed-reply-btn').getBoundingClientRect();
                    document.elementFromPoint(r.left + 8, r.top + 8).click();
                }})()""")
                await wait_for(f"""(() => Boolean(document.querySelector('.pane[data-pane-kind="thread"] [data-root-post="{p1_id}"]')))()""", "p1 thread opened from reply preview")

                # 7) Tap root author (`lead`), root inline `@worker1`, and reply author (`chat`) inside Thread view -> Agent Detail
                await ev("""document.querySelector('.pane[data-pane-kind="thread"] .imp-feed-item[data-root-post] button.imp-feed-author').click()""")
                await assert_agent_detail("lead")
                await go_back_to_slack()
                await ev("""document.querySelector('.pane[data-pane-kind="thread"] .imp-feed-item[data-root-post] .imp-md-mention[data-md-mention]').click()""")
                await assert_agent_detail("worker1")
                await go_back_to_slack()
                await ev("""document.querySelector('.pane[data-pane-kind="thread"] .imp-feed-item[data-reply-id] button.imp-feed-author').click()""")
                await assert_agent_detail("chat")
                await go_back_to_slack()

                # 8) Text selection guard: active selection prevents thread switch on body click
                await ev(f"""(() => {{
                    const body = document.querySelector('[data-post-id="{p2_id}"] .imp-feed-body');
                    const range = document.createRange();
                    range.selectNodeContents(body);
                    const sel = window.getSelection();
                    sel.removeAllRanges();
                    sel.addRange(range);
                    body.click();
                }})()""")
                await asyncio.sleep(0.15)
                cur_root = await ev("""document.querySelector('.pane[data-pane-kind="thread"] [data-root-post]')?.dataset.rootPost || ''""")
                assert cur_root == p1_id, f"Selection guard should keep thread at {p1_id}, got {cur_root}"
                await ev("""window.getSelection()?.removeAllRanges()""")

                # Desktop Dark check
                await ev("""document.documentElement.setAttribute('data-theme', 'dark')""")
                await asyncio.sleep(0.1)

                # Mobile 443x511 Light & Dark
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await ev("""document.documentElement.setAttribute('data-theme', 'light')""")
                # Navigate back from thread to channel-feed on mobile
                await wait_for("""Boolean(document.querySelector('.pane[data-pane-kind="thread"] [data-action="channel-nav-back"]')?.offsetParent !== null)""", "mobile channel-nav-back button")
                await ev("""document.querySelector('.pane[data-pane-kind="thread"] [data-action="channel-nav-back"]')?.click()""")
                await wait_for(f"""(() => Boolean(document.querySelector('.pane[data-pane-kind="channel-feed"] [data-post-id="{p1_id}"] button.imp-feed-author')))()""", "mobile channel-feed")
                await asyncio.sleep(0.1)

                # Mobile tap `lead` author link -> lands on active `agent-detail` pane (NOT agent-manager)
                await ev(f"""document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author').click()""")
                mob_det = await wait_for("""(() => {
                    const panes = Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind);
                    const title = document.querySelector('.pane[data-pane-kind="agent-detail"] [data-agent-detail-wrap] strong')?.textContent || '';
                    return (panes.includes('agent-detail') && title === 'lead') ? { panes, title } : null;
                })()""", "mobile agent-detail pane active")
                assert mob_det["panes"] == ["agent-detail"] and mob_det["title"] == "lead", mob_det

                # Back to mobile Slack channel-feed -> tap message body -> Thread pane opens (Dark mode)
                await go_back_to_slack()
                await ev("""document.documentElement.setAttribute('data-theme', 'dark')""")
                await ev(f"""(() => {{
                    const r = document.querySelector('[data-post-id="{p1_id}"] .imp-feed-body').getBoundingClientRect();
                    document.elementFromPoint(r.left + 8, r.top + 8).click();
                }})()""")
                mob_thr = await wait_for(f"""(() => {{
                    const panes = Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind);
                    const root = document.querySelector('.pane[data-pane-kind="thread"] [data-root-post]')?.dataset.rootPost || '';
                    return (panes.includes('thread') && root === '{p1_id}') ? {{ panes, root }} : null;
                }})()""", "mobile thread opened from message tap")
                assert mob_thr["panes"] == ["thread"] and mob_thr["root"] == p1_id, mob_thr
                await asyncio.sleep(0.1)

                # Standalone preset:channels popup fallback when no Agents window exists
                await ev("""fetch('/api/windows/activate', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ id: 'preset:channels' }) })""")
                await call("Page.reload")
                await wait_for(f"""(() => !Array.from(document.querySelectorAll('.w-win-tab')).some(b => b.textContent?.includes('Agents')) && Boolean(document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author')))()""", "preset:channels active")
                await ev(f"""document.querySelector('[data-post-id="{p1_id}"] button.imp-feed-author').click()""")
                pop = await wait_for("""(() => {
                    const p = document.querySelector('#floatingLayer [data-widget-kind="popup"]');
                    const title = p?.querySelector('[data-agent-detail-wrap] strong')?.textContent || '';
                    return title === 'lead' ? { title } : null;
                })()""", "preset:channels popup agent-detail")
                assert pop["title"] == "lead", pop

                assert not errs, f"JS runtime errors: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"##;
    let Some(out) = run_cdp_python_script(py, &[&url, &p1_id, &p2_id]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Slack agent links & message drilldown CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn channels_surface_switch_latency_dom_and_reflow_guard_cdp() {
    if !require_chrome_or_skip("channels_surface_switch_latency_dom_and_reflow_guard_cdp") {
        return;
    }
    let u = Ui::start_cfg("channels_switch_perf.db", |c| c).await;

    // Seed a heavy store: 150 root posts in #general, 60 thread replies on the latest root,
    // and 4 unread posts in #design so unread badges, virtualization/content-visibility,
    // and rapid Usage <-> Channels <-> thread switching are all exercised under real load.
    let mut thread_root_id = String::new();
    for i in 0..150usize {
        let author = if i % 3 == 0 { "lead" } else { "worker1" };
        let body = format!(
            r##"{{"kind":"post","body":{{"text":"Channel perf post #{i:03} — verifying `surface-switch-latency` and scroll anchor stability across 150 posts.","author":"{author}","channel":"general"}},"tags":["general"]}}"##
        );
        let res = u.req("POST", "/api/node", Some(&body), 201).await;
        thread_root_id = res["node"]["id"].as_str().unwrap().to_string();
    }
    for j in 0..60usize {
        let author = if j % 2 == 0 { "worker2" } else { "reviewer1" };
        let body = format!(
            r##"{{"kind":"post","body":{{"text":"Thread reply #{j:02} with detail block and status note.","author":"{author}","channel":"general","reply_to":"{thread_root_id}","thread_id":"{thread_root_id}"}},"tags":["general"],"edges":["node:{thread_root_id}"]}}"##
        );
        let rep = u.req("POST", "/api/node", Some(&body), 201).await;
        let rid = rep["node"]["id"].as_str().unwrap();
        u.req(
            "POST",
            "/api/edge",
            Some(&format!(
                r##"{{"src":"{rid}","dst":"node:{thread_root_id}","tags":["replies_to"]}}"##
            )),
            201,
        )
        .await;
    }
    for k in 0..4usize {
        let body = format!(
            r##"{{"kind":"post","body":{{"text":"Unread design note #{k}","author":"designer","channel":"design"}},"tags":["design"]}}"##
        );
        u.req("POST", "/api/node", Some(&body), 201).await;
    }

    let url = format!("http://{}/", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url, thread_root_id = sys.argv[1], sys.argv[2]
chrome_bin = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "google-chrome"
tmp_parent = os.environ.get("TEST_TMPDIR") or os.environ.get("TMPDIR") or None

with tempfile.TemporaryDirectory(prefix="imp_cdp_ch_perf_", dir=tmp_parent, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            chrome_bin,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--window-size=1440,900",
            f"--user-data-dir={udir}",
            "--remote-debugging-port=0",
            url,
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        port_file = os.path.join(udir, "DevToolsActivePort")
        deadline = time.time() + 15.0
        while not os.path.exists(port_file):
            if time.time() > deadline:
                raise RuntimeError("timed out waiting for DevToolsActivePort")
            time.sleep(0.05)
        port = int(open(port_file, encoding="utf-8").read().splitlines()[0])
        ws_url = None
        while time.time() < deadline and not ws_url:
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=2).read())
                ws_url = next((t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page"), None)
            except Exception:
                time.sleep(0.05)
        assert ws_url, "no CDP page target found"

        async def run():
            async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
                seq = 0
                errs = []

                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cur = seq
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cur:
                            if "error" in msg:
                                raise RuntimeError(f"{method} failed: {msg['error']}")
                            return msg.get("result", {})

                async def ev(expr, await_promise=False):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "returnByValue": True,
                        "awaitPromise": await_promise,
                    })
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                async def wait_for(expr, desc, timeout=10.0):
                    end = time.time() + timeout
                    while time.time() < end:
                        v = await ev(expr)
                        if v:
                            return v
                        await asyncio.sleep(0.04)
                    raise AssertionError(f"timeout waiting for {desc}")

                await call("Page.enable")
                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await wait_for(
                    "Array.from(document.querySelectorAll('.w-win-tab')).some(t => t.textContent?.includes('Channels'))",
                    "workspace window bar ready",
                )

                # Start on Usage so switching into Channels exercises a full cross-window mount.
                await ev("""(() => {
                    const t = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.includes('Usage') || b.textContent?.includes('Agents'));
                    t?.click();
                })()""")
                await asyncio.sleep(0.15)

                # 1. Measure Channels switch latency + per-item getBoundingClientRect calls + hidden emoji DOM.
                ch_switch = await ev("""(async () => {
                    let itemRects = 0;
                    const origRect = Element.prototype.getBoundingClientRect;
                    Element.prototype.getBoundingClientRect = function() {
                        if (this && this.classList && this.classList.contains('imp-feed-item')) itemRects++;
                        return origRect.call(this);
                    };
                    let syncMs = 0, raf1Ms = 0;
                    try {
                        const tab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.includes('Channels'));
                        const t0 = performance.now();
                        tab.click();
                        syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(() => r()));
                        raf1Ms = performance.now() - t0;
                    } finally {
                        Element.prototype.getBoundingClientRect = origRect;
                    }
                    const sc = document.querySelector('[data-widget="channel-feed"] .imp-mf-scroller');
                    return {
                        syncMs,
                        raf1Ms,
                        itemRects,
                        stageNodes: document.getElementById('stage')?.querySelectorAll('*').length || 0,
                        emojiBtns: document.querySelectorAll('.imp-cmp-emoji-pop .imp-cmp-emoji-btn').length,
                        postCount: document.querySelectorAll('[data-widget="channel-feed"] article.imp-feed-item[data-post-id]').length,
                        hasThreadRootBeforeSelect: Boolean(document.querySelector('.w-slack-thread-root')),
                        distFromBottom: sc ? Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop) : -1,
                        scrollHeight: sc ? sc.scrollHeight : 0,
                        clientHeight: sc ? sc.clientHeight : 0,
                        anyInert: Boolean(document.querySelector('#stage [inert]')),
                    };
                })()""", await_promise=True)
                assert ch_switch["postCount"] >= 20, ch_switch
                assert ch_switch["emojiBtns"] == 0, f"emoji buttons must lazy-mount on open: {ch_switch}"
                assert not ch_switch["hasThreadRootBeforeSelect"], ch_switch
                assert not ch_switch["anyInert"], ch_switch
                assert ch_switch["itemRects"] <= 4, f"expected zero O(N) item rect loop on switch: {ch_switch}"
                assert ch_switch["syncMs"] < 250.0 and ch_switch["raf1Ms"] < 600.0, f"Channels switch too slow: {ch_switch}"
                assert ch_switch["scrollHeight"] > ch_switch["clientHeight"], ch_switch
                assert ch_switch["distFromBottom"] <= 4.0, f"initial bottom pin regressed: {ch_switch}"

                # Allow initial /api/feed hydration to settle and verify both bottom pin and
                # zero per-item layout reads (getBoundingClientRect + offsetHeight) when pinning
                # an already-visible/unskipped tail.
                await asyncio.sleep(0.15)
                post_hydrate = await ev("""(() => {
                    const mf = document.querySelector('[data-widget="channel-feed"] imp-message-feed');
                    const sc = mf.querySelector('.imp-mf-scroller');
                    let reads = 0;
                    const origRect = Element.prototype.getBoundingClientRect;
                    const origOffH = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
                    Element.prototype.getBoundingClientRect = function() {
                        if (this?.classList?.contains('imp-feed-item')) reads++;
                        return origRect.call(this);
                    };
                    if (origOffH?.get) {
                        Object.defineProperty(HTMLElement.prototype, 'offsetHeight', {
                            configurable: true,
                            get() {
                                if (this?.classList?.contains('imp-feed-item')) reads++;
                                return origOffH.get.call(this);
                            },
                        });
                    }
                    try {
                        mf.scrollToBottom(false);
                    } finally {
                        Element.prototype.getBoundingClientRect = origRect;
                        if (origOffH) Object.defineProperty(HTMLElement.prototype, 'offsetHeight', origOffH);
                    }
                    return { dist: Math.abs(sc.scrollHeight - sc.clientHeight - sc.scrollTop), reads };
                })()""")
                assert post_hydrate["dist"] <= 4.0 and post_hydrate["reads"] == 0, f"unskipped pin regressed: {post_hydrate}"

                # 2. Click latest post to open 60-reply thread: verify .w-slack-thread-root, latency,
                #    zero hidden emoji buttons across both composers, and immediate focus/keyboard/clickability.
                thr_switch = await ev(f"""(async () => {{
                    let itemRects = 0;
                    const origRect = Element.prototype.getBoundingClientRect;
                    Element.prototype.getBoundingClientRect = function() {{
                        if (this && this.classList && this.classList.contains('imp-feed-item')) itemRects++;
                        return origRect.call(this);
                    }};
                    let syncMs = 0, raf1Ms = 0;
                    try {{
                        const post = document.querySelector('[data-widget="channel-feed"] [data-post-id="{thread_root_id}"]');
                        const t0 = performance.now();
                        post.click();
                        syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(() => r()));
                        raf1Ms = performance.now() - t0;
                    }} finally {{
                        Element.prototype.getBoundingClientRect = origRect;
                    }}
                    const rootEl = document.querySelector('.w-slack-thread-root');
                    const threadInput = document.querySelector(
                        '[data-channel-thread-composer] [contenteditable="true"], [data-channel-thread-composer] textarea'
                    );
                    threadInput?.focus();
                    const focusedOk = Boolean(threadInput && document.activeElement === threadInput);
                    const drawerBtn = document.querySelector('[data-widget="thread"] [data-action="channel-drawer-thread"]');
                    const forkBtn = document.querySelector('[data-widget="thread"] [data-action="channel-fork-thread"]');
                    return {{
                        syncMs,
                        raf1Ms,
                        itemRects,
                        hasThreadRoot: Boolean(rootEl),
                        rootPostId: rootEl?.dataset.rootPost || '',
                        replyCount: document.querySelectorAll('[data-widget="thread"] article.imp-feed-item[data-reply-id]').length,
                        emojiBtns: document.querySelectorAll('.imp-cmp-emoji-pop .imp-cmp-emoji-btn').length,
                        focusedOk,
                        anyInert: Boolean(document.querySelector('#stage [inert]')),
                        hasDrawerBtn: Boolean(drawerBtn && !drawerBtn.disabled && !drawerBtn.hidden),
                        hasForkBtn: Boolean(forkBtn && !forkBtn.disabled),
                    }};
                }})()""", await_promise=True)
                assert thr_switch["hasThreadRoot"] and thr_switch["rootPostId"] == thread_root_id, thr_switch
                assert thr_switch["replyCount"] >= 20, thr_switch
                assert thr_switch["emojiBtns"] == 0, thr_switch
                assert thr_switch["focusedOk"] and not thr_switch["anyInert"], thr_switch
                assert thr_switch["hasDrawerBtn"] and thr_switch["hasForkBtn"], thr_switch
                assert thr_switch["itemRects"] <= 4, f"expected zero O(N) item rect loop on thread open: {thr_switch}"
                assert thr_switch["syncMs"] < 250.0 and thr_switch["raf1Ms"] < 600.0, f"Thread switch too slow: {thr_switch}"

                # 3. Verify lazy emoji picker materializes on click, filters, inserts emoji, and closes on Escape.
                emoji_check = await ev("""(async () => {
                    const dock = document.querySelector('[data-channel-thread-composer]');
                    const cmp = dock.querySelector('imp-composer');
                    const btn = dock.querySelector('[data-cmp-act="emoji"]');
                    if (cmp) cmp.value = '';
                    btn.click();
                    await new Promise(r => requestAnimationFrame(() => r()));
                    const pop = dock.querySelector('.imp-cmp-emoji-pop');
                    const openCount = pop.querySelectorAll('.imp-cmp-emoji-btn').length;
                    const search = pop.querySelector('.imp-cmp-emoji-search');
                    search.value = 'rocket';
                    search.dispatchEvent(new Event('input', { bubbles: true }));
                    const filteredBtns = Array.from(pop.querySelectorAll('.imp-cmp-emoji-btn'));
                    const firstEmoji = filteredBtns[0]?.dataset.emoji || '';
                    filteredBtns[0]?.click();
                    const afterInsertVal = cmp ? cmp.value : (dock.querySelector('[contenteditable="true"]')?.textContent || '');
                    const waitHidden = async () => {
                        const end = performance.now() + 800;
                        while (performance.now() < end) {
                            if (pop.classList.contains('hidden') || pop.hidden) return true;
                            await new Promise(r => setTimeout(r, 25));
                        }
                        return false;
                    };
                    const closedAfterPick = await waitHidden();
                    btn.click();
                    await new Promise(r => requestAnimationFrame(() => r()));
                    const reopened = !pop.classList.contains('hidden') && !pop.hidden;
                    const hasRecent = pop.querySelector('.imp-cmp-emoji-btn')?.dataset.emoji === firstEmoji;
                    search.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                    const closedAfterEsc = await waitHidden();
                    if (cmp) cmp.value = '';
                    return { openCount, filteredCount: filteredBtns.length, firstEmoji, afterInsertVal, closedAfterPick, reopened, hasRecent, closedAfterEsc };
                })()""", await_promise=True)
                assert emoji_check["openCount"] > 100, emoji_check
                assert emoji_check["filteredCount"] >= 1 and emoji_check["firstEmoji"], emoji_check
                assert emoji_check["firstEmoji"] in emoji_check["afterInsertVal"], emoji_check
                assert emoji_check["closedAfterPick"] and emoji_check["reopened"] and emoji_check["hasRecent"] and emoji_check["closedAfterEsc"], emoji_check

                # 4. Scroll mid-feed, check #design unread badge, and rapidly flip Usage <-> Channels
                #    across both dark and light themes: visual scroll anchor, thread selection, and unreads stay intact.
                before_rapid = await ev("""(async () => {
                    const sc = document.querySelector('[data-widget="channel-feed"] .imp-mf-scroller');
                    const maxTop = Math.max(0, sc.scrollHeight - sc.clientHeight);
                    sc.scrollTop = Math.max(200, maxTop - 520);
                    sc.dispatchEvent(new Event('scroll'));
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    sc.dispatchEvent(new Event('scroll'));
                    const deadline = performance.now() + 10000;
                    const readFeedState = () => {
                        const rows = Array.from(sc.querySelectorAll('article.imp-feed-item[data-post-id]'));
                        const stubs = rows.filter(el => !(el.querySelector('.imp-feed-body')?.textContent || '').trim()).length;
                        const loading = Boolean(document.querySelector('[data-widget="channel-feed"] [data-mf-history-status="loading"]'));
                        return { count: rows.length, stubs, loading };
                    };
                    while (performance.now() < deadline) {
                        const snap0 = readFeedState();
                        if (!snap0.loading && snap0.stubs === 0) {
                            await new Promise(r => setTimeout(r, 120));
                            const snap1 = readFeedState();
                            if (!snap1.loading && snap1.stubs === 0 && snap1.count === snap0.count) break;
                        }
                        await new Promise(r => setTimeout(r, 30));
                    }
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const sTop = sc.getBoundingClientRect().top;
                    const items = Array.from(sc.querySelectorAll('article.imp-feed-item[data-post-id]'));
                    const anchor = items.find(el => el.getBoundingClientRect().bottom > sTop + 8);
                    const designRow = document.querySelector('[data-widget="channels"] [data-channel-tag="design"]');
                    const designUnread = designRow?.dataset.unreadCount || designRow?.textContent || '';
                    const histStatus = document.querySelector('[data-widget="channel-feed"] [data-mf-history-status]')?.dataset.mfHistoryStatus || '';
                    return {
                        targetScrollTop: sc.scrollTop,
                        distFromBottom: sc.scrollHeight - sc.clientHeight - sc.scrollTop,
                        anchorPostId: anchor?.dataset.postId || '',
                        anchorOffset: anchor ? anchor.getBoundingClientRect().top - sTop : 0,
                        designUnread,
                        histStatus,
                    };
                })()""", await_promise=True)
                assert before_rapid["histStatus"] != "loading", f"eager loadOlder did not settle before rapid switch: {before_rapid}"
                assert before_rapid["anchorPostId"] and before_rapid["distFromBottom"] > 300 and "4" in str(before_rapid["designUnread"]), before_rapid

                rapid = await ev(f"""(async () => {{
                    const samples = [];
                    for (let i = 0; i < 4; i++) {{
                        document.documentElement.dataset.theme = i % 2 === 0 ? 'light' : 'dark';
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const other = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.includes('Usage') || b.textContent?.includes('Agents'));
                        other.click();
                        await new Promise(r => setTimeout(r, 80));
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const chTab = Array.from(document.querySelectorAll('.w-win-tab')).find(b => b.textContent?.includes('Channels'));
                        const t0 = performance.now();
                        chTab.click();
                        const syncMs = performance.now() - t0;
                        await new Promise(r => requestAnimationFrame(() => r()));
                        samples.push({{ round: i, theme: document.documentElement.dataset.theme, syncMs, raf1Ms: performance.now() - t0 }});
                        await new Promise(r => setTimeout(r, 80));
                    }}
                    await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    const sc = document.querySelector('[data-widget="channel-feed"] .imp-mf-scroller');
                    const sTop = sc.getBoundingClientRect().top;
                    const anchorEl = sc.querySelector('article.imp-feed-item[data-post-id="{before_rapid["anchorPostId"]}"]');
                    const designRow = document.querySelector('[data-widget="channels"] [data-channel-tag="design"]');
                    const selectedPost = document.querySelector('[data-widget="channel-feed"] article.imp-feed-item.is-selected')?.dataset.postId || '';
                    const threadRoot = document.querySelector('.w-slack-thread-root')?.dataset.rootPost || '';
                    const rafSorted = samples.map(s => s.raf1Ms).slice().sort((a, b) => a - b);
                    return {{
                        samples,
                        maxSyncMs: Math.max(...samples.map(s => s.syncMs)),
                        medianRaf1Ms: rafSorted[Math.floor(rafSorted.length / 2)],
                        maxRaf1Ms: Math.max(...rafSorted),
                        scrollTop: sc.scrollTop,
                        distFromBottom: sc.scrollHeight - sc.clientHeight - sc.scrollTop,
                        hasAnchor: Boolean(anchorEl),
                        anchorOffset: anchorEl ? anchorEl.getBoundingClientRect().top - sTop : 9999,
                        designUnread: designRow?.dataset.unreadCount || designRow?.textContent || '',
                        selectedPost,
                        threadRoot,
                    }};
                }})()""", await_promise=True)
                assert rapid["maxSyncMs"] < 150.0 and rapid["medianRaf1Ms"] < 450.0 and rapid["maxRaf1Ms"] < 600.0, f"rapid switch slow: {rapid}"
                assert rapid["hasAnchor"] and abs(rapid["anchorOffset"] - before_rapid["anchorOffset"]) <= 96.0, (before_rapid, rapid)
                assert abs(rapid["scrollTop"] - before_rapid["targetScrollTop"]) <= 96.0, (before_rapid, rapid)
                assert rapid["scrollTop"] > 100 and rapid["distFromBottom"] > 200, (before_rapid, rapid)
                assert rapid["selectedPost"] == thread_root_id and rapid["threadRoot"] == thread_root_id, rapid
                assert "4" in str(rapid["designUnread"]), rapid

                # 5. Live reply + unread invalidation (guards buildSlackIndex memo), plus standalone
                #    <imp-feed stickToBottom=false> prepend anchor preservation (no externalScroller).
                await ev(f"""fetch('/api/node', {{
                    method: 'POST',
                    headers: {{ 'Content-Type': 'application/json' }},
                    body: JSON.stringify({{
                        kind: 'post',
                        body: {{ text: 'Live memo-invalidation reply #60', author: 'worker3', channel: 'general', reply_to: '{thread_root_id}', thread_id: '{thread_root_id}' }},
                        tags: ['general'],
                        edges: ['node:{thread_root_id}'],
                    }}),
                }}).then(r => r.json())""", await_promise=True)
                await wait_for(
                    "document.querySelector('[data-widget=\"thread\"]')?.textContent?.includes('Live memo-invalidation reply #60')",
                    "live thread reply rendered through buildSlackIndex memo",
                )
                standalone = await ev("""(async () => {
                    const host = document.createElement('div');
                    host.style.cssText = 'position:fixed;left:0;top:0;width:320px;height:180px;z-index:9999;background:#111;';
                    const feed = document.createElement('imp-feed');
                    feed.style.cssText = 'display:block;height:180px;overflow-y:auto;';
                    host.appendChild(feed);
                    document.body.appendChild(host);
                    try {
                        const mk = (k) => ({ key: `k${k}`, author: 'bot', bodyText: `Row ${k}\\nLine B\\nLine C` });
                        feed.config = { items: Array.from({ length: 20 }, (_, i) => mk(i + 10)), stickToBottom: false };
                        feed.scrollTop = 260;
                        feed.dispatchEvent(new Event('scroll'));
                        const anchor = feed.querySelector('[data-feed-key="k16"]');
                        const beforeTop = anchor.getBoundingClientRect().top;
                        feed.items = [
                            ...Array.from({ length: 5 }, (_, i) => mk(i)),
                            ...Array.from({ length: 20 }, (_, i) => mk(i + 10)),
                        ];
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const afterTop = feed.querySelector('[data-feed-key="k16"]').getBoundingClientRect().top;
                        return { drift: Math.abs(afterTop - beforeTop), scrollTop: feed.scrollTop };
                    } finally {
                        host.remove();
                    }
                })()""", await_promise=True)
                assert standalone["scrollTop"] > 260 and standalone["drift"] <= 4.0, standalone

                # 5b. Verify thread slide-over drawer opens cleanly without stealing the live pane mount,
                #     then closes with zero leftover [inert] elements.
                drawer_ok = await ev("""(async () => {
                    const btn = document.querySelector('[data-widget="thread"] [data-action="channel-drawer-thread"]');
                    btn.click();
                    await new Promise(r => requestAnimationFrame(() => r()));
                    const roots = document.querySelectorAll('.w-slack-thread-root').length;
                    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                    await new Promise(r => setTimeout(r, 220));
                    return { roots, anyInertAfterClose: Boolean(document.querySelector('#stage [inert]')) };
                })()""", await_promise=True)
                assert drawer_ok["roots"] >= 2 and not drawer_ok["anyInertAfterClose"], drawer_ok

                # 5c. Warm-mount reconnect composer safety: pending attachment-only submit + blob URL
                #     revocation, popover close on detach + Escape/outside-mousedown dismissal after
                #     reconnect, and cross-surface shared-draftKey reconciliation (edit & send).
                warm_cmp = await ev("""(async () => {
                    const chTab = () => Array.from(document.querySelectorAll('.w-win-tab')).find(t => /channels/i.test(t.textContent || ''));
                    const ovTab = () => Array.from(document.querySelectorAll('.w-win-tab')).find(t => /overview|usage|home/i.test(t.textContent || ''));
                    const feedCmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                    const pngBytes = Uint8Array.from(
                        atob('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII='),
                        c => c.charCodeAt(0),
                    );
                    const addFile = (cmp, name) => {
                        const dt = new DataTransfer();
                        dt.items.add(new File([pngBytes], name, { type: 'image/png' }));
                        const inp = cmp.querySelector('input[type="file"]');
                        inp.files = dt.files;
                        inp.dispatchEvent(new Event('change', { bubbles: true }));
                    };
                    const revoked = [];
                    const origRevoke = URL.revokeObjectURL.bind(URL);
                    URL.revokeObjectURL = (u) => { revoked.push(String(u)); return origRevoke(u); };
                    const uploadCalls = [];
                    const origFetch = window.fetch.bind(window);
                    window.fetch = async (input, init) => {
                        const u = typeof input === 'string' ? input : (input?.url || '');
                        if (u.includes('/api/blob')) uploadCalls.push(u);
                        return origFetch(input, init);
                    };
                    try {
                        addFile(feedCmp, 'warm-roundtrip.png');
                        const thumbSrc = feedCmp.querySelector('.imp-cmp-attach-thumb')?.getAttribute('src') || '';
                        // Leave + tools popover open across the window switch to verify detach closes it.
                        feedCmp.querySelector('[data-cmp-act="more"]').click();
                        const openBeforeDetach = !feedCmp.querySelector('[data-cmp-tools-pop]').classList.contains('hidden');

                        ovTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));
                        chTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));

                        const reCmp = document.querySelector('[data-channel-feed-composer] imp-composer');
                        const sameInstance = reCmp === feedCmp;
                        const closedOnReturn = reCmp.querySelector('[data-cmp-tools-pop]').classList.contains('hidden');
                        const chipAfterReturn = reCmp.querySelectorAll('.imp-cmp-attach-chip').length;
                        const sendBtn = reCmp.querySelector('[data-composer-send]');
                        const sendReady = Boolean(sendBtn && !sendBtn.classList.contains('is-empty'));
                        const notRevokedEarly = Boolean(thumbSrc.startsWith('blob:')) && !revoked.includes(thumbSrc);

                        // Attachment-only submit after warm reconnect must upload the blob & revoke preview URL.
                        sendBtn.click();
                        for (let i = 0; i < 80 && !revoked.includes(thumbSrc); i++) {
                            await new Promise(r => setTimeout(r, 25));
                        }
                        const chipAfterSend = reCmp.querySelectorAll('.imp-cmp-attach-chip').length;
                        const revokedAfterSend = revoked.includes(thumbSrc);

                        // Escape and outside-mousedown dismissal must still work after warm reconnect.
                        const moreBtn = reCmp.querySelector('[data-cmp-act="more"]');
                        const toolsPop = reCmp.querySelector('[data-cmp-tools-pop]');
                        moreBtn.click();
                        reCmp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                        await new Promise(r => setTimeout(r, 220));
                        const toolsEscapeClosed = toolsPop.classList.contains('hidden');

                        moreBtn.click();
                        document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
                        const toolsOutsideClosed = toolsPop.classList.contains('hidden');

                        moreBtn.click();
                        reCmp.querySelector('[data-cmp-act="emoji"]').click();
                        const emojiPop = reCmp.querySelector('[data-cmp-emoji-pop]');
                        const emojiOpened = !emojiPop.classList.contains('hidden');
                        document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
                        await new Promise(r => setTimeout(r, 220));
                        const emojiOutsideClosed = emojiPop.classList.contains('hidden');

                        reCmp.querySelector('[data-cmp-act="send-menu"]').click();
                        const sendMenu = reCmp.querySelector('[data-cmp-send-menu]');
                        const menuOpened = !sendMenu.classList.contains('hidden');
                        document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
                        await new Promise(r => setTimeout(r, 80));
                        const menuOutsideClosed = sendMenu.classList.contains('hidden');

                        moreBtn.click();
                        reCmp.querySelector('[data-cmp-act="mention"]').click();
                        const acPop = reCmp.querySelector('[data-cmp-ac]');
                        const acOpened = !acPop.classList.contains('hidden');
                        document.body.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
                        const acOutsideClosed = acPop.classList.contains('hidden');
                        reCmp.value = '';

                        // Cross-surface shared-draftKey edit & send while warm thread mount is detached.
                        const thrCmp = document.querySelector('[data-channel-thread-composer] imp-composer');
                        const dk = thrCmp.config.draftKey;
                        thrCmp.value = 'stale inline draft';
                        thrCmp.querySelector('[data-cmp-act="fmt"]').click();
                        addFile(thrCmp, 'stale-thread.png');
                        const thrThumbSrc = thrCmp.querySelector('.imp-cmp-attach-thumb')?.getAttribute('src') || '';
                        ovTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));

                        const peer = document.createElement('imp-composer');
                        let peerSent = null;
                        peer.config = {
                            rich: true,
                            draftKey: dk,
                            onSubmit: async (trimmed, _raw, atts) => {
                                peerSent = { trimmed, attCount: atts.length };
                                return true;
                            },
                        };
                        document.body.appendChild(peer);
                        peer.value = 'updated in drawer';
                        peer.remove();

                        chTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const syncedEdit = thrCmp.value === 'updated in drawer';

                        ovTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));
                        document.body.appendChild(peer);
                        peer.querySelector('[data-composer-send]').click();
                        await new Promise(r => setTimeout(r, 40));
                        peer.remove();

                        chTab().click();
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const clearedAfterPeerSend =
                            thrCmp.value === '' &&
                            thrCmp.querySelectorAll('.imp-cmp-attach-chip').length === 0 &&
                            thrCmp.querySelector('[data-cmp-fmt-bar]').classList.contains('hidden') &&
                            thrCmp.querySelector('[data-composer-send]').classList.contains('is-empty');

                        return {
                            sameInstance, openBeforeDetach, closedOnReturn,
                            chipAfterReturn, sendReady, notRevokedEarly,
                            uploads: uploadCalls.length, chipAfterSend, revokedAfterSend,
                            toolsEscapeClosed, toolsOutsideClosed,
                            emojiOpened, emojiOutsideClosed,
                            menuOpened, menuOutsideClosed,
                            acOpened, acOutsideClosed,
                            syncedEdit, peerSent, clearedAfterPeerSend,
                            thrRevoked: Boolean(thrThumbSrc) && revoked.includes(thrThumbSrc),
                        };
                    } finally {
                        URL.revokeObjectURL = origRevoke;
                        window.fetch = origFetch;
                    }
                })()""", await_promise=True)
                assert (
                    warm_cmp["sameInstance"]
                    and warm_cmp["openBeforeDetach"]
                    and warm_cmp["closedOnReturn"]
                    and warm_cmp["chipAfterReturn"] == 1
                    and warm_cmp["sendReady"]
                    and warm_cmp["notRevokedEarly"]
                    and warm_cmp["uploads"] == 1
                    and warm_cmp["chipAfterSend"] == 0
                    and warm_cmp["revokedAfterSend"]
                    and warm_cmp["toolsEscapeClosed"]
                    and warm_cmp["toolsOutsideClosed"]
                    and warm_cmp["emojiOpened"]
                    and warm_cmp["emojiOutsideClosed"]
                    and warm_cmp["menuOpened"]
                    and warm_cmp["menuOutsideClosed"]
                    and warm_cmp["acOpened"]
                    and warm_cmp["acOutsideClosed"]
                    and warm_cmp["syncedEdit"]
                    and warm_cmp["peerSent"] == {"trimmed": "updated in drawer", "attCount": 1}
                    and warm_cmp["clearedAfterPeerSend"]
                    and warm_cmp["thrRevoked"]
                ), f"warm composer reconnect safety regressed: {warm_cmp}"

                # 6. Verify window-bar overflow invalidates cleanly on narrow -> wide resize.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 780, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.12)
                await ev("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))", await_promise=True)
                narrow_bar = await ev("""(() => {
                    const tabs = document.querySelector('.w-win-tabs');
                    const more = document.querySelector('.w-win-more-btn');
                    const active = document.querySelector('.w-win-tab.active');
                    return {
                        activeVisible: Boolean(active && !active.hidden),
                        moreExists: Boolean(more),
                        moreHidden: Boolean(more?.hidden),
                        overflowPx: tabs ? tabs.scrollWidth - tabs.clientWidth : 0,
                    };
                })()""")
                assert narrow_bar["moreExists"] and narrow_bar["activeVisible"] and narrow_bar["overflowPx"] <= 2, narrow_bar
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.12)
                await ev("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))", await_promise=True)
                wide_bar = await ev("""(() => {
                    const hiddenTabs = Array.from(document.querySelectorAll('.w-win-tab')).filter(t => t.hidden).length;
                    const more = document.querySelector('.w-win-more-btn');
                    return { hiddenTabs, moreExists: Boolean(more), moreHidden: Boolean(more?.hidden) };
                })()""")
                assert wide_bar["moreExists"] and wide_bar["hiddenTabs"] == 0 and wide_bar["moreHidden"], wide_bar

                # 7. Verify window-switch sync JS (< 40ms visible + overflow), idle SSE zero-churn,
                #    and thread-pane splitter drag persistence across SSE ticks.
                win_perf = await ev("""(async () => {
                    const chTab = () => Array.from(document.querySelectorAll('.w-win-tab')).find(t => /channels/i.test(t.textContent || ''));
                    const ovTab = () => Array.from(document.querySelectorAll('.w-win-tab')).find(t => /overview|usage|home/i.test(t.textContent || ''));
                    const t0 = performance.now();
                    ovTab()?.click();
                    const ovSyncMs = performance.now() - t0;
                    await new Promise(r => requestAnimationFrame(() => r()));
                    const t1 = performance.now();
                    chTab()?.click();
                    const chSyncMs = performance.now() - t1;
                    for (let i = 0; i < 40; i++) {
                        await new Promise(r => requestAnimationFrame(() => r()));
                        const feedItems = document.querySelectorAll('[data-widget="channel-feed"] .imp-feed-item').length;
                        if (document.querySelector('[data-widget="channel-feed"]') && feedItems >= 40) break;
                    }
                    await new Promise(r => setTimeout(r, 120));

                    const feedRoot = document.querySelector('[data-widget="channel-feed"]');
                    const thrRoot = document.querySelector('[data-widget="thread"]');
                    let idleMuts = 0;
                    const mo = new MutationObserver((recs) => { idleMuts += recs.length; });
                    if (feedRoot) mo.observe(feedRoot, { childList: true, subtree: true, characterData: true, attributes: true });
                    if (thrRoot) mo.observe(thrRoot, { childList: true, subtree: true, characterData: true, attributes: true });
                    window.TMUX_RERENDER?.();
                    window.TMUX_RERENDER?.();
                    await new Promise(r => setTimeout(r, 80));
                    mo.disconnect();
                    return { ovSyncMs, chSyncMs, idleMuts };
                })()""", await_promise=True)
                assert win_perf["ovSyncMs"] < 40.0 and win_perf["chSyncMs"] < 40.0, f"window switch sync JS >= 40ms: {win_perf}"
                assert win_perf["idleMuts"] == 0, f"expected zero idle DOM mutations on channel-feed/thread rerender: {win_perf}"

                # Overflow tab click sync JS budget (< 40ms) at 780x900.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 780, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.15)
                ovf_perf = await ev("""(async () => {
                    const hiddenTab = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(t => t.hidden);
                    if (!hiddenTab) return { skipped: true, syncMs: 0 };
                    const t0 = performance.now();
                    hiddenTab.click();
                    const syncMs = performance.now() - t0;
                    const activeNow = hiddenTab.classList.contains('active') && !hiddenTab.hidden;
                    await new Promise(r => requestAnimationFrame(() => r()));
                    return { skipped: false, syncMs, activeNow };
                })()""", await_promise=True)
                assert ovf_perf["skipped"] or (ovf_perf["activeNow"] and ovf_perf["syncMs"] < 40.0), f"overflow tab click >= 40ms: {ovf_perf}"
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await asyncio.sleep(0.15)

                # Switch back to Channels and verify thread splitter drag persists across 1s SSE tick.
                split_info = await ev("""(async () => {
                    const chTab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => /channels/i.test(t.textContent || ''));
                    chTab?.click();
                    await new Promise(r => setTimeout(r, 150));
                    const gutters = Array.from(document.querySelectorAll('#stage .gutter.horizontal[role="separator"]'))
                        .filter(g => g.offsetParent !== null && !g.classList.contains('is-collapsed-gutter'));
                    const g = gutters[gutters.length - 1];
                    if (!g) return null;
                    const r = g.getBoundingClientRect();
                    const next = g.nextElementSibling;
                    return { gx: r.left + r.width / 2, gy: r.top + r.height / 2, beforeW: next ? next.getBoundingClientRect().width : 0 };
                })()""", await_promise=True)
                assert split_info and split_info["beforeW"] > 0, f"missing thread splitter: {split_info}"
                gx, gy = split_info["gx"], split_info["gy"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": gx, "y": gy, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": gx - 60, "y": gy, "button": "left", "buttons": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": gx - 60, "y": gy, "button": "left", "clickCount": 1})
                await asyncio.sleep(1.05)
                after_w = await ev("""(() => {
                    const gutters = Array.from(document.querySelectorAll('#stage .gutter.horizontal[role="separator"]'))
                        .filter(g => g.offsetParent !== null && !g.classList.contains('is-collapsed-gutter'));
                    const g = gutters[gutters.length - 1];
                    return g?.nextElementSibling ? g.nextElementSibling.getBoundingClientRect().width : 0;
                })()""")
                assert after_w - split_info["beforeW"] >= 20.0, f"thread splitter snapped back: before={split_info['beforeW']}, after={after_w}"

                # Switching from foreign query params (/?mode=slots&focus=slot-1) to Channels #design
                # strips mode/focus in one coalesced replaceState while keeping window=Channels&channel=design.
                url_coalesce = await ev("""(async () => {
                    const chTab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => /channels/i.test(t.textContent || ''));
                    const ovTab = Array.from(document.querySelectorAll('.w-win-tab')).find(t => /overview|usage|home/i.test(t.textContent || ''));
                    document.querySelector('[data-widget="channels"] [data-channel-tag="design"]')?.click();
                    for (let i = 0; i < 30; i++) {
                        await new Promise(r => setTimeout(r, 30));
                        if (new URLSearchParams(location.search).get('channel') === 'design') break;
                    }
                    ovTab?.click();
                    for (let i = 0; i < 30; i++) {
                        await new Promise(r => setTimeout(r, 30));
                        if (!document.querySelector('[data-widget="channel-feed"]')) break;
                    }
                    window.history.replaceState(window.history.state, '', '/?mode=slots&focus=slot-1');
                    chTab?.click();
                    for (let i = 0; i < 40; i++) {
                        await new Promise(r => setTimeout(r, 30));
                        const sp = new URLSearchParams(location.search);
                        if (document.querySelector('[data-widget="channel-feed"]') && sp.get('channel') === 'design') break;
                    }
                    await Promise.resolve();
                    const sp = new URLSearchParams(location.search);
                    return {
                        search: location.search,
                        mode: sp.get('mode'),
                        focus: sp.get('focus'),
                        win: sp.get('window'),
                        ch: sp.get('channel'),
                    };
                })()""", await_promise=True)
                assert (
                    url_coalesce["mode"] is None
                    and url_coalesce["focus"] is None
                    and url_coalesce["win"] == "Channels"
                    and url_coalesce["ch"] == "design"
                ), f"foreign query params leaked or channel missing after switch: {url_coalesce}"

                assert not errs, f"JS runtime errors: {errs}"
                print(json.dumps({
                    "channels_switch": ch_switch,
                    "thread_switch": thr_switch,
                    "rapid_max_sync_ms": round(rapid["maxSyncMs"], 2),
                    "rapid_max_raf1_ms": round(rapid["maxRaf1Ms"], 2),
                    "win_perf": win_perf,
                    "ovf_perf": ovf_perf,
                }))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"##;
    let Some(out) = run_cdp_python_script_exclusive(py, &[&url, &thread_root_id]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "channels surface-switch latency & reflow guard CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}

#[tokio::test]
async fn channels_narrow_pane_composer_header_non_overlap_and_stale_blank_prune_cdp() {
    if !require_chrome_or_skip("channels_narrow_pane_and_stale_blank_prune_cdp") {
        return;
    }

    let u = Ui::start_seeded(
        "channels_narrow_blank_prune.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
            upsert_agent(s, "worker2", "worker", None, None, None);
            let human = impromptu_store::human_caller();
            let worker1 = impromptu_store::Caller::new("worker1");
            let worker2 = impromptu_store::Caller::new("worker2");

            let root1 = s
                .node_put(
                    &human,
                    impromptu_store::NodePutReq {
                        id: Some("slack-ui-1".into()),
                        tags: vec!["post".into()],
                        body: json!({
                            "author": "human",
                            "text": "Let's evaluate every panel against Tufte data-ink principles.",
                        }),
                        ..Default::default()
                    },
                )
                .unwrap()
                .id;
            impromptu_store::apply_tags(
                s,
                &human,
                impromptu_store::ApplyTagsReq {
                    node_id: root1.clone(),
                    add: vec!["ui-polish".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            let rep1 = s
                .node_put(
                    &worker2,
                    impromptu_store::NodePutReq {
                        tags: vec!["post".into()],
                        body: json!({
                            "author": "worker2",
                            "text": "Audit checklist registered.",
                        }),
                        ..Default::default()
                    },
                )
                .unwrap()
                .id;
            s.edge_put(&worker2, &rep1, &impromptu_store::Handle::Node(root1.clone()))
                .unwrap();

            let root2 = s
                .node_put(
                    &worker1,
                    impromptu_store::NodePutReq {
                        tags: vec!["post".into()],
                        body: json!({
                            "author": "worker1",
                            "text": "Published baseline report in aux://art-demo-report — click to open directly.",
                        }),
                        ..Default::default()
                    },
                )
                .unwrap()
                .id;
            impromptu_store::apply_tags(
                s,
                &worker1,
                impromptu_store::ApplyTagsReq {
                    node_id: root2,
                    add: vec!["ui-polish".into()],
                    ..Default::default()
                },
            )
            .unwrap();

            // Persist a workspace snapshot whose Channels window contains stale p31/p32 blank panes.
            let stale_tmux_body: serde_json::Value = serde_json::from_str(
                r#"{
                    "schema_version": 1,
                    "state": {
                        "active_session": "s1",
                        "next_session": 2,
                        "next_window": 3,
                        "next_pane": 33,
                        "sessions": [{
                            "id": "s1",
                            "name": "impromptu",
                            "active_window": "w1",
                            "windows": [{
                                "id": "w1",
                                "name": "Slack",
                                "active_pane": "p16",
                                "zoomed_pane": null,
                                "layout": "tiled",
                                "params": {},
                                "root": {
                                    "node": "split",
                                    "dir": "horizontal",
                                    "ratio": 0.2,
                                    "a": {
                                        "node": "pane",
                                        "id": "p15",
                                        "title": "Channels",
                                        "kind": "channels",
                                        "spec": { "chrome": "none", "surface": "canvas", "channel_tag": "ui-polish", "thread_root_id": "slack-ui-1" }
                                    },
                                    "b": {
                                        "node": "split",
                                        "dir": "horizontal",
                                        "ratio": 0.25,
                                        "a": {
                                            "node": "pane",
                                            "id": "p16",
                                            "title": "Channel",
                                            "kind": "channel-feed",
                                            "spec": { "chrome": "none", "surface": "base", "channel_tag": "ui-polish", "thread_root_id": "slack-ui-1" }
                                        },
                                        "b": {
                                            "node": "split",
                                            "dir": "horizontal",
                                            "ratio": 0.34,
                                            "a": {
                                                "node": "pane",
                                                "id": "p31",
                                                "title": "pane p31",
                                                "kind": "blank",
                                                "spec": null
                                            },
                                            "b": {
                                                "node": "split",
                                                "dir": "horizontal",
                                                "ratio": 0.5,
                                                "a": {
                                                    "node": "pane",
                                                    "id": "p32",
                                                    "title": "pane p32",
                                                    "kind": "blank",
                                                    "spec": null
                                                },
                                                "b": {
                                                    "node": "pane",
                                                    "id": "p17",
                                                    "title": "Thread",
                                                    "kind": "thread",
                                                    "spec": { "chrome": "none", "surface": "high", "channel_tag": "ui-polish", "thread_root_id": "slack-ui-1" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }]
                        }]
                    }
                }"#,
            )
            .unwrap();
            s.node_put(
                &human,
                impromptu_store::NodePutReq {
                    id: Some("ui_tmux_state_default".into()),
                    tags: vec!["ui_tmux_state".into()],
                    body: stale_tmux_body,
                    ..Default::default()
                },
            )
            .unwrap();
        },
        |c| c,
    )
    .await;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());

    let py = r##"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

url = sys.argv[1]
chrome_bin = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "google-chrome"
tmp_parent = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or os.environ.get("TMPDIR") or None

with tempfile.TemporaryDirectory(prefix="imp_cdp_ch_narrow_", dir=tmp_parent, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [
            chrome_bin,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--disable-dev-shm-usage",
            "--window-size=1440,900",
            f"--user-data-dir={udir}",
            "--remote-debugging-port=0",
            url,
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        port_file = os.path.join(udir, "DevToolsActivePort")
        deadline = time.time() + 15.0
        while not os.path.exists(port_file):
            if time.time() > deadline:
                raise RuntimeError("timed out waiting for DevToolsActivePort")
            time.sleep(0.05)
        port = int(open(port_file, encoding="utf-8").read().splitlines()[0])
        ws_url = None
        while time.time() < deadline and not ws_url:
            try:
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=2).read())
                ws_url = next((t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page"), None)
            except Exception:
                time.sleep(0.05)
        assert ws_url, "no CDP page target found"

        async def run():
            async with websockets.connect(ws_url, max_size=32 * 1024 * 1024) as ws:
                seq = 0
                errs = []

                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    cur = seq
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cur:
                            if "error" in msg:
                                raise RuntimeError(f"{method} failed: {msg['error']}")
                            return msg.get("result", {})

                async def ev(expr, await_promise=False):
                    r = await call("Runtime.evaluate", {
                        "expression": expr,
                        "returnByValue": True,
                        "awaitPromise": await_promise,
                    })
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(60):
                    ready = await ev("Boolean(document.querySelector('[data-widget=\"channel-feed\"] .imp-feed-item'))")
                    if ready:
                        break
                    await asyncio.sleep(0.05)

                # 1. Stale blank panes p31/p32 must be pruned from DOM immediately AND killed on server.
                pruned = await ev("""(() => ({
                    blanks: document.querySelectorAll('#stage .pane[data-pane-kind="blank"]').length,
                    stageText: document.getElementById('stage')?.innerText || '',
                    paneIds: Array.from(document.querySelectorAll('#stage .pane[data-pane-id]')).map(p => p.dataset.paneId),
                }))()""")
                assert pruned["blanks"] == 0, f"stale blank panes leaked into DOM: {pruned}"
                assert "p31" not in pruned["paneIds"] and "p32" not in pruned["paneIds"], pruned
                assert "Emit pane.select" not in pruned["stageText"], pruned

                server_pruned = False
                for _ in range(30):
                    st = await ev("fetch('/api/tmux/state').then(r => r.json())", await_promise=True)
                    raw = json.dumps(st)
                    if '"p31"' not in raw and '"p32"' not in raw:
                        server_pruned = True
                        break
                    await asyncio.sleep(0.05)
                assert server_pruned, "stale p31/p32 panes were not killed in server TmuxState"

                # Reload must keep 0 stale blank panes.
                await call("Page.reload", {"ignoreCache": True})
                for _ in range(60):
                    if await ev("Boolean(document.querySelector('[data-widget=\"channel-feed\"] .imp-feed-item'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelectorAll('#stage .pane[data-pane-kind=\"blank\"]').length") == 0

                # 2. Mobile viewport (390x844) must use clean Slack mobile nav (no p31/p32/Th tab strip).
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                mob = None
                for _ in range(40):
                    mob = await ev("""(() => ({
                        isSlackMob: document.body.classList.contains('is-slack-mobile-nav'),
                        switcherTabs: Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(el => el.textContent?.trim()),
                    }))()""")
                    if mob["isSlackMob"]:
                        break
                    await asyncio.sleep(0.05)
                assert mob["isSlackMob"] and not mob["switcherTabs"], f"mobile Slack nav broke: {mob}"

                # 3. Narrow desktop channel-feed (~260px): composer placeholder must stay single-line
                #    and post header timestamp must not clip or overlap Reply / 1 reply.
                await call("Emulation.setDeviceMetricsOverride", {"width": 1000, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                for _ in range(40):
                    if not await ev("document.body.classList.contains('is-slack-mobile-nav')"):
                        break
                    await asyncio.sleep(0.05)
                await ev("""(async () => {
                    await window.TMUX_RUN_CMD({ cmd: 'resize-pane', target: 'p16', peer: 'p17', ratio: 0.31 });
                })()""", await_promise=True)
                await asyncio.sleep(0.15)
                narrow = await ev("""(() => {
                    const feedPane = document.querySelector('#stage .pane[data-pane-kind="channel-feed"]');
                    const feedW = feedPane ? feedPane.getBoundingClientRect().width : 0;
                    const ed = document.querySelector('[data-widget="channel-feed"] .w-ch-composer-dock .imp-composer-editor');
                    const edRect = ed ? ed.getBoundingClientRect() : null;
                    const row = document.querySelector('[data-widget="channel-feed"] .w-ch-composer-dock .imp-cmp-main-row');
                    const rowOverflow = row ? (row.scrollWidth - row.clientWidth) : 999;
                    const hdrIssues = [];
                    for (const hdr of document.querySelectorAll('[data-widget="channel-feed"] .w-ch-mf .imp-feed-hdr')) {
                        const t = hdr.querySelector('.imp-feed-time');
                        const tr = hdr.querySelector('.imp-feed-trailing');
                        if (!t) continue;
                        const tRect = t.getBoundingClientRect();
                        if (t.scrollWidth > t.clientWidth + 1) hdrIssues.push('time-clipped:' + t.textContent);
                        if (tRect.height > 24) hdrIssues.push('time-wrapped:' + tRect.height);
                        if (tr) {
                            const trRect = tr.getBoundingClientRect();
                            const overlap = !(
                                tRect.right <= trRect.left + 1 ||
                                trRect.right <= tRect.left + 1 ||
                                tRect.bottom <= trRect.top + 1 ||
                                trRect.bottom <= tRect.top + 1
                            );
                            if (overlap) hdrIssues.push('time-trailing-overlap');
                        }
                    }
                    return {
                        feedW: Math.round(feedW),
                        edH: edRect ? Math.round(edRect.height) : 999,
                        rowOverflow,
                        hdrIssues,
                    };
                })()""")
                assert narrow["feedW"] < 300, f"expected narrow channel-feed pane <300px, got {narrow}"
                assert narrow["edH"] <= 42, f"composer placeholder wrapped vertically: {narrow}"
                assert narrow["rowOverflow"] <= 1, f"composer row overflowed: {narrow}"
                assert not narrow["hdrIssues"], f"narrow header layout issues: {narrow}"

                # 4. Explicit in-session split-window blank pane must still render cleanly.
                await ev("window.TMUX_RUN_CMD({ cmd: 'split-window', target: 'p16', dir: 'horizontal', ratio: 0.5 })", await_promise=True)
                await asyncio.sleep(0.15)
                in_session_blanks = await ev("document.querySelectorAll('#stage .pane[data-pane-kind=\"blank\"]').length")
                assert in_session_blanks == 1, f"explicit in-session blank split was hidden: {in_session_blanks}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"##;
    let Some(out) = run_cdp_python_script(py, &[&url]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "channels narrow pane & stale blank prune CDP failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
