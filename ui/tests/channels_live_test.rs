use crate::common::*;
use impromptu_store::{Caller, CommitOp, Handle};
use serde_json::json;

#[tokio::test]
async fn slack_live_agent_thinking_preview_in_feed_and_thread() {
    if !require_chrome_or_skip("slack_live_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_live.db",
        |s, _| {
            upsert_agent(s, "worker1", "worker", None, None, None);
        },
        |c| c,
    )
    .await;
    let url = format!("http://{}/", u.addr);

    let root = u
        .req(
            "POST",
            "/api/node",
            Some(r##"{"kind":"post","body":{"text":"Please audit @worker1 live status","author":"human","channel":"general"}}"##),
            201,
        )
        .await;
    let root_id = root["node"]["id"].as_str().unwrap().to_string();

    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r##"{{"node_id":"{root_id}","add":["general"]}}"##)),
        200,
    )
    .await;

    // Seed a second root post + simultaneous targeted worker2 + untargeted channel agent `chat`
    // to prove multiple simultaneous working agents render inline per-message without a bottom banner.
    let root2 = u
        .req(
            "POST",
            "/api/node",
            Some(r##"{"kind":"post","body":{"text":"How are these chips populated?","author":"human","channel":"general"}}"##),
            201,
        )
        .await;
    let root_id_2 = root2["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r##"{{"node_id":"{root_id_2}","add":["general"]}}"##)),
        200,
    )
    .await;
    upsert_agent(
        &u.store,
        "worker2",
        "worker",
        Some(&root_id_2),
        Some(json!({ "active_turn": true, "turn_phase": "working" })),
        None,
    );
    upsert_agent(
        &u.store,
        "chat",
        "chat",
        None,
        None,
        Some(json!({ "active_turn": true, "turn_phase": "working", "channel": "general" })),
    );

    // Mark worker1 actively working on root_id and emit live thinking/tool/chunk Store events.
    upsert_agent(
        &u.store,
        "worker1",
        "worker",
        Some(&root_id),
        Some(json!({ "active_turn": true, "turn_phase": "thinking" })),
        None,
    );
    let wc = Caller::new("worker1");
    u.store
        .emit_event(
            &wc,
            "model.thought",
            "slack",
            Some(json!({ "agent": "worker1", "text": "Checking slack_views and trace stream" })),
        )
        .unwrap();
    u.store
        .emit_event(
            &wc,
            "tool.call",
            "slack",
            Some(json!({ "agent": "worker1", "name": "read_file", "args": { "path": "ui/assets/slack_views.ts" } })),
        )
        .unwrap();
    u.store
        .emit_event(
            &wc,
            "tool.done",
            "slack",
            Some(json!({ "agent": "worker1", "name": "read_file", "ok": true, "ms": 42 })),
        )
        .unwrap();
    u.store
        .emit_event(
            &wc,
            "model.chunk",
            "slack",
            Some(json!({ "agent": "worker1", "delta": "Initial analysis: " })),
        )
        .unwrap();

    // One-shot control socket to transition worker1 -> idle + reply mid-test.
    let ctrl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ctrl_port = ctrl.local_addr().unwrap().port();
    let store_ref = u.store.clone();
    let root_for_ctrl = root_id.clone();
    let ctrl_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = ctrl.accept().await {
            use tokio::io::AsyncWriteExt;
            upsert_agent(&store_ref, "worker1", "worker", Some(""), None, None);
            let c = Caller::new("worker1");
            store_ref
                .emit_event(&c, "turn.done", "slack", Some(json!({ "agent": "worker1" })))
                .unwrap();
            let rep_id = "reply-worker1-live".to_string();
            store_ref
                .commit_as(
                    &c,
                    &[],
                    &[
                        CommitOp::PutNode {
                            id: Some(rep_id.clone()),
                            tags: vec!["message".into()],
                            owner: "agent:worker1".into(),
                            body: json!({
                                "body": "Final worker1 answer",
                                "author": "worker1",
                                "node_id": root_for_ctrl,
                            }),
                        },
                        CommitOp::PutEdge {
                            actor: "worker1".into(),
                            src: rep_id,
                            dst: Handle::Node(root_for_ctrl),
                            kind: None,
                        },
                    ],
                )
                .unwrap();
            let _ = sock.write_all(b"done\n").await;
        }
    });

    let py = r##"
import asyncio, json, socket, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, root_id, ctrl_port, root_id_2 = sys.argv[1], sys.argv[2], int(sys.argv[3]), sys.argv[4]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    try:
        ws_url = None
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t for t in targets if t.get("type") == "page")["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "chrome did not expose page target"

        async def run():
            async with websockets.connect(ws_url, max_size=2**22) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)

                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels')?.click()",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const card = document.querySelector('[data-post-id="{root_id}"]');
                            const hdr = card?.querySelector('.imp-feed-hdr');
                            const hdrRight = hdr?.querySelector('.w-ch-hdr-trailing');
                            const liveSlot = hdrRight?.querySelector('[data-channel-post-live]');
                            const extra = card?.querySelector('.imp-feed-item-extra');
                            const author = hdr?.querySelector('.imp-feed-author');
                            const replyBtn = hdrRight?.querySelector('.imp-feed-reply-btn');
                            const strip = card?.querySelector('[data-slack-live-post="{root_id}"]');
                            if (!strip) return null;
                            const rect = strip.getBoundingClientRect();
                            const replyR = replyBtn?.getBoundingClientRect();
                            const authorR = author?.getBoundingClientRect();
                            const card2 = document.querySelector('[data-post-id="{root_id_2}"]');
                            const strips2 = Array.from(card2?.querySelectorAll('.w-ch-hdr-trailing [data-slack-live-post="{root_id_2}"]') || []).map(el => el.innerText || '');
                            const banner = document.querySelector('[data-channel-live-feed]');
                            const bannerHidden = !banner || banner.classList.contains('hidden') || getComputedStyle(banner).display === 'none';
                            return {{
                                text: strip.innerText || '',
                                h: Math.round(rect.height * 10) / 10,
                                inHdrRight: Boolean(hdrRight && hdrRight.contains(strip)),
                                inLiveSlot: Boolean(liveSlot && liveSlot.contains(strip)),
                                inExtra: Boolean(extra && extra.contains(strip)),
                                sameRowAsReply: Boolean(replyR && Math.abs(rect.top - replyR.top) <= 6),
                                leftOfReply: Boolean(replyR && rect.right <= replyR.left + 1),
                                rightOfAuthor: Boolean(authorR && rect.left > authorR.right),
                                strips2,
                                bannerHidden,
                            }};
                        }})()""",
                        "returnByValue": True,
                    })
                    lv_strip = r["result"]["value"]
                    if lv_strip and "@worker1" in lv_strip["text"] and any("@worker2" in s for s in lv_strip["strips2"]) and any("@chat" in s for s in lv_strip["strips2"]):
                        break
                    await asyncio.sleep(0.15)
                assert lv_strip and "@worker1" in lv_strip["text"], (
                    lv_strip,
                    await call("Runtime.evaluate", {
                        "expression": "JSON.stringify({activeWin: document.querySelector('.w-win-tab.active')?.textContent, feedHtml: document.querySelector('[data-widget=\"channel-feed\"]')?.innerHTML, agents: window.IMP.state().agents, events: window.IMP.state().events})",
                        "returnByValue": True,
                    }),
                )
                # Feed live strip stays compact, inline in .w-ch-hdr-trailing to the left of Reply,
                # with simultaneous agents per-message and bottom feed banner hidden (task-4463 / task-4466).
                assert lv_strip["h"] <= 28, f"Feed live working indicator too tall: {lv_strip}"
                assert "Initial analysis:" not in lv_strip["text"], f"Feed live strip must not dump streaming prose into channel feed: {lv_strip}"
                assert (
                    lv_strip["inHdrRight"]
                    and lv_strip["inLiveSlot"]
                    and not lv_strip["inExtra"]
                    and lv_strip["sameRowAsReply"]
                    and lv_strip["leftOfReply"]
                    and lv_strip["rightOfAuthor"]
                    and lv_strip["bannerHidden"]
                    and any("@worker2" in s for s in lv_strip["strips2"])
                    and any("@chat" in s for s in lv_strip["strips2"])
                ), f"Expected inline header-right per-message working chips to left of Reply: {lv_strip}"

                # Click live strip -> opens thread with expandable live thinking/working card.
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-slack-live-post=\"{root_id}\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const card = document.querySelector('[data-slack-live-card="worker1"]');
                            if (!card) return null;
                            return {
                                hdr: card.querySelector('.w-slack-live-hdr')?.innerText || '',
                                thought: card.querySelector('[data-live-thought]')?.innerText || '',
                                tools: card.querySelector('[data-live-tools]')?.innerText || '',
                                stream: card.querySelector('[data-live-stream]')?.innerText || '',
                                elapsed: card.querySelector('[data-live-since]')?.textContent || '',
                                stripTag: document.querySelector('[data-slack-live-post]')?.tagName || '',
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    lv = r["result"]["value"]
                    if lv and "Checking slack_views" in lv["thought"] and "read_file" in lv["tools"]:
                        break
                    await asyncio.sleep(0.15)
                assert lv and "Checking slack_views" in lv["thought"], lv
                assert "read_file" in lv["tools"] and "42ms" in lv["tools"], lv
                assert "Initial analysis:" in lv["stream"], lv
                assert lv["elapsed"] == "now" or lv["elapsed"].endswith("ago") or lv["elapsed"].endswith("s"), lv
                assert lv["stripTag"] == "BUTTON", lv

                # Focus thread composer, type draft, fire live imp-trace-delta chunk, verify rAF-throttled in-place update keeps focus + draft!
                pres = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const cmp = document.querySelector('[data-channel-thread-composer] imp-composer');
                        const ed = cmp.querySelector('[data-cmp-editor="1"]') || cmp.querySelector('textarea');
                        ed.focus();
                        cmp.value = 'Keep typing while streaming';
                        window.dispatchEvent(new CustomEvent('imp-trace-delta', {
                            detail: { seq: 101, agent_id: 'worker1', kind: 'model.chunk', payload: { text: 'looking great!' } }
                        }));
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        return {
                            focused: document.activeElement === ed || ed.contains(document.activeElement),
                            taVal: cmp.value,
                            stream: document.querySelector('[data-slack-live-card="worker1"] [data-live-stream]')?.innerText || '',
                        };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                pv = pres["result"]["value"]
                assert pv["focused"] and pv["taVal"] == "Keep typing while streaming", pv
                assert "looking great!" in pv["stream"], pv

                # Rapid multi-chunk burst: coalesced to 1 render on next rAF, preserving live card & completed Markdown block DOM identity!
                raf_res = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        window.dispatchEvent(new CustomEvent('imp-trace-delta', {
                            detail: {
                                seq: 200,
                                agent_id: 'worker1',
                                kind: 'model.chunk',
                                payload: { text: "\\n\\nCompleted alpha.\\n\\n```rust\\nfn ok() {}\\n```\\n\\nTail start:" },
                            },
                        }));
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                        const keptCard = document.querySelector('[data-slack-live-card="worker1"]');
                        const keptBlock = document.querySelector('[data-slack-live-card="worker1"] [data-live-stream] .w-slack-live-block');
                        const origRender = window.IMP_SLACK_MD.renderRichPostBody;
                        let renderCalls = 0;
                        window.IMP_SLACK_MD.renderRichPostBody = function(...args) {
                            renderCalls += 1;
                            return origRender.apply(this, args);
                        };
                        try {
                            for (let i = 0; i < 15; i++) {
                                window.dispatchEvent(new CustomEvent('imp-trace-delta', {
                                    detail: { seq: 201 + i, agent_id: 'worker1', kind: 'model.chunk', payload: { text: ' c' + i } },
                                }));
                            }
                            const syncCalls = renderCalls;
                            await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                            const rafCalls = renderCalls;
                            return {
                                hasKeptBlock: Boolean(keptBlock),
                                cardSame: document.querySelector('[data-slack-live-card="worker1"]') === keptCard,
                                blockSame: document.querySelector('[data-slack-live-card="worker1"] [data-live-stream] .w-slack-live-block') === keptBlock,
                                syncCalls,
                                rafCalls,
                                streamText: document.querySelector('[data-slack-live-card="worker1"] [data-live-stream]')?.innerText || '',
                            };
                        } finally {
                            window.IMP_SLACK_MD.renderRichPostBody = origRender;
                        }
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                rv = raf_res["result"]["value"]
                assert rv["hasKeptBlock"] and rv["cardSame"] and rv["blockSame"], rv
                assert rv["syncCalls"] == 0 and rv["rafCalls"] == 1, rv
                assert "c14" in rv["streamText"] and "Completed alpha." in rv["streamText"], rv

                # Collapse/expand toggle hides/reveals details cleanly and updates aria-expanded.
                tog = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const btn = document.querySelector('[data-live-toggle="worker1"]');
                        const body = document.querySelector('[data-live-body="worker1"]');
                        const initialExpanded = btn.getAttribute('aria-expanded');
                        btn.click();
                        const expandedAfterFirst = btn.getAttribute('aria-expanded');
                        await new Promise(r => setTimeout(r, 200));
                        const hiddenAfterFirst = body.classList.contains('hidden');
                        btn.click();
                        const shownAfterSecond = !body.classList.contains('hidden');
                        const expandedAfterSecond = btn.getAttribute('aria-expanded');
                        return { initialExpanded, hiddenAfterFirst, expandedAfterFirst, shownAfterSecond, expandedAfterSecond };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                assert tog["result"]["value"] == {
                    "initialExpanded": "true",
                    "hiddenAfterFirst": True,
                    "expandedAfterFirst": "false",
                    "shownAfterSecond": True,
                    "expandedAfterSecond": "true",
                }, tog

                # Reduced motion disables live pulse animation.
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
                rm = await call("Runtime.evaluate", {
                    "expression": "getComputedStyle(document.querySelector('[data-slack-live-card=\"worker1\"] .w-slack-live-dot')).animationName",
                    "returnByValue": True,
                })
                assert rm["result"]["value"] == "none", rm
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "no-preference"}]})

                # Transition worker1 -> idle + permanent reply via Rust control port.
                with socket.create_connection(("127.0.0.1", ctrl_port), timeout=5) as sock:
                    sock.recv(32)
                await call("Runtime.evaluate", {
                    "expression": "window.IMP.refresh()",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const settled = document.querySelector('[data-widget="thread"] [data-slack-settled-activity="worker1"]');
                            const settledBtn = settled?.querySelector('[data-settled-toggle="worker1"]');
                            const settledBody = settled?.querySelector('[data-settled-body="worker1"]');
                            const feedSettled = document.querySelectorAll('[data-widget="channel-feed"] [data-slack-settled-activity], [data-widget="channel-feed"] [data-slack-live-card], [data-post-id="{root_id}"] [data-slack-live-post]').length;
                            const root2StillWorking = document.querySelectorAll('[data-post-id="{root_id_2}"] [data-slack-live-post="{root_id_2}"]').length;
                            return {{
                                livePost: Boolean(document.querySelector('[data-slack-live-post="{root_id}"]')),
                                liveCard: Boolean(document.querySelector('[data-slack-live-card="worker1"]')),
                                feedSettled,
                                root2StillWorking,
                                hasSettledInThread: Boolean(settled),
                                settledExpanded: settledBtn?.getAttribute('aria-expanded') || '',
                                settledHidden: Boolean(settledBody?.classList.contains('hidden')),
                                settledH: settled ? Math.round(settled.getBoundingClientRect().height * 10) / 10 : 0,
                                replies: Array.from(document.querySelectorAll('[data-widget="thread"] .imp-feed-item[data-reply-id]')).map(e => e.innerText),
                            }};
                        }})()""",
                        "returnByValue": True,
                    })
                    done_v = r["result"]["value"]
                    if not done_v["livePost"] and not done_v["liveCard"] and done_v["hasSettledInThread"] and any("Final worker1 answer" in t for t in done_v["replies"]):
                        break
                    await asyncio.sleep(0.15)
                assert not done_v["livePost"] and not done_v["liveCard"], done_v
                assert done_v["feedSettled"] == 0, f"Settled agent activity must not appear in channel feed: {done_v}"
                assert done_v["root2StillWorking"] == 2, f"Simultaneous agents on root_id_2 must remain live independently: {done_v}"
                assert done_v["hasSettledInThread"] and done_v["settledExpanded"] == "false" and done_v["settledHidden"], f"Settled activity should be collapsed in thread: {done_v}"
                assert done_v["settledH"] <= 32, f"Collapsed settled activity row too tall: {done_v}"
                assert any("Final worker1 answer" in t for t in done_v["replies"]), done_v

                # Expand settled activity inside thread -> shows completed thinking & tool chips!
                exp = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const btn = document.querySelector('[data-settled-toggle="worker1"]');
                        btn?.click();
                        const body = document.querySelector('[data-settled-body="worker1"]');
                        return {
                            expanded: btn?.getAttribute('aria-expanded') || '',
                            hidden: Boolean(body?.classList.contains('hidden')),
                            text: body?.innerText || '',
                        };
                    })()""",
                    "returnByValue": True,
                })
                ev_exp = exp["result"]["value"]
                assert ev_exp["expanded"] == "true" and not ev_exp["hidden"] and "Checking slack_views" in ev_exp["text"] and "read_file" in ev_exp["text"], ev_exp
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let port_arg = ctrl_port.to_string();
    let Some(out) = run_cdp_python_script(py, &[&url, &root_id, &port_arg, &root_id_2]).await else {
        ctrl_task.abort();
        u.end().await;
        return;
    };
    if out.status.success() {
        let _ = ctrl_task.await;
    } else {
        ctrl_task.abort();
    }
    u.end().await;
    assert!(
        out.status.success(),
        "Slack live preview CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_read_user_tag_and_unread_indicators_cdp() {
    let u = Ui::start_cfg("slack_read_user.db", |mut c| {
        c.poll_ms = 20;
        c.with_human_user("alice")
    })
    .await;
    upsert_agent(&u.store, "worker1", "worker", None, None, Some(json!({"model": "sonnet"})));

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["human_user"], "alice");

    // p1: unread by human (only read by agent worker1), with 1 unread reply r1.
    let p1 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Investigate cache miss in /readyz","title":"Ready probe check","author":"worker1","channel":"general"}}"#),
            201,
        )
        .await;
    let p1_id = p1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p1_id}","add":["general","read:worker1"],"source":"worker1"}}"#)),
        200,
    )
    .await;

    let r1 = u
        .req(
            "POST",
            "/api/node",
            Some(&format!(r#"{{"kind":"post","body":{{"text":"Confirmed bounded timeout holds.","author":"worker1","channel":"general","reply_to":"{p1_id}"}},"edges":["node:{p1_id}"]}}"#)),
            201,
        )
        .await;
    let r1_id = r1["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/edge",
        Some(&format!(r#"{{"src":"{r1_id}","dst":"node:{p1_id}","tags":["replies_to"]}}"#)),
        201,
    )
    .await;

    // p2: authored and already read by alice.
    let p2 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Deployment looks green.","author":"alice","channel":"general"}}"#),
            201,
        )
        .await;
    let p2_id = p2["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p2_id}","add":["general","read:alice"],"source":"alice"}}"#)),
        200,
    )
    .await;

    // p3: unread in #ops.
    let p3 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Canary traffic shifted to 100%.","author":"worker1","channel":"ops"}}"#),
            201,
        )
        .await;
    let p3_id = p3["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p3_id}","add":["ops"],"source":"worker1"}}"#)),
        200,
    )
    .await;

    // p4: unread in #docs (to test Mark-All-Read after Mark-Channel-Read clears #ops).
    let p4 = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Updated runbook links.","author":"worker1","channel":"docs"}}"#),
            201,
        )
        .await;
    let p4_id = p4["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{p4_id}","add":["docs"],"source":"worker1"}}"#)),
        200,
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let shot_dir = std::env::var("IMP_SLACK_READ_SCREENSHOT_DIR").unwrap_or_default();
    let py = r##"
import asyncio, base64, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, p1_id, r1_id, p2_id, p3_id, p4_id, shot_dir = sys.argv[1:8]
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

                async def save_shot(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(res["data"]))

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Page.navigate", {"url": url})

                for _ in range(100):
                    ready = (await call("Runtime.evaluate", {
                        "expression": f"""(() => Boolean(
                            document.querySelector('[data-post-id="{p1_id}"]') &&
                            document.querySelector('[data-post-id="{p2_id}"]') &&
                            document.querySelector('[data-channel-tag="ops"]')
                        ))()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready

                before = (await call("Runtime.evaluate", {
                    "expression": f"""(() => {{
                        const chTags = Array.from(document.querySelectorAll('[data-channel-tag]')).map(e => e.getAttribute('data-channel-tag'));
                        const genCnt = document.querySelector('[data-channel-tag="general"] .w-ch-count');
                        const opsCnt = document.querySelector('[data-channel-tag="ops"] .w-ch-count');
                        const c1 = document.querySelector('[data-post-id="{p1_id}"]');
                        const c2 = document.querySelector('[data-post-id="{p2_id}"]');
                        return {{
                            chTags,
                            hasReadChannel: chTags.some(t => t && t.startsWith('read:')),
                            genUnread: Boolean(genCnt?.classList.contains('has-unread')),
                            genText: genCnt?.textContent || '',
                            opsUnread: Boolean(opsCnt?.classList.contains('has-unread')),
                            opsText: opsCnt?.textContent || '',
                            c1Unread: c1?.classList.contains('is-unread'),
                            c1Dot: Boolean(c1?.querySelector('.imp-feed-unread-dot')),
                            c1ReplyUnread: Boolean(c1?.querySelector('.imp-feed-reply-btn.has-unread')),
                            c1ReplyTxt: c1?.querySelector('.imp-feed-reply-btn')?.textContent || '',
                            c2Unread: c2?.classList.contains('is-unread'),
                            c2ReadAttr: c2?.getAttribute('data-read-by-human'),
                            markReadVisible: Boolean(document.querySelector('[data-action="mark-channel-read"]:not(.hidden)')),
                            markAllVisible: Boolean(document.querySelector('[data-action="mark-all-read"]:not(.hidden)')),
                        }};
                    }})()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert not before["hasReadChannel"], f"read:* must never appear as channel: {before}"
                assert before["genUnread"] and before["genText"] == "2", before
                assert before["opsUnread"] and before["opsText"] == "1", before
                assert before["c1Unread"] and before["c1Dot"] and before["c1ReplyUnread"] and "1 new" in before["c1ReplyTxt"], before
                assert not before["c2Unread"] and before["c2ReadAttr"] == "1", before
                assert before["markReadVisible"] and before["markAllVisible"], before
                await save_shot("slack_read_before.png")

                # Open p1 thread -> marks p1 and r1 read:alice in Store without touching read:worker1!
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-post-id=\"{p1_id}\"] .imp-feed-reply-btn').click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    after_open = (await call("Runtime.evaluate", {
                        "expression": f"""(async () => {{
                            const r = await fetch('/api/tags?tags=read:alice');
                            const d = await r.json();
                            const nt = d.node_tags || {{}};
                            const c1 = document.querySelector('[data-post-id="{p1_id}"]');
                            const genCnt = document.querySelector('[data-channel-tag="general"] .w-ch-count');
                            const rootEl = document.querySelector('[data-root-post="{p1_id}"]');
                            const repEl = document.querySelector('[data-reply-id="{r1_id}"]');
                            const applyCount = performance.getEntriesByType('resource').filter(e => e.name.includes('/api/tags/apply')).length;
                            return {{
                                p1Read: Boolean(nt['{p1_id}']?.includes('read:alice')),
                                r1Read: Boolean(nt['{r1_id}']?.includes('read:alice')),
                                c1Unread: Boolean(c1?.classList.contains('is-unread')),
                                genUnread: Boolean(genCnt?.classList.contains('has-unread')),
                                seenText: rootEl?.querySelector('.w-ch-seen-meta')?.textContent || '',
                                rootReadAttr: rootEl?.getAttribute('data-read-by-human'),
                                repReadAttr: repEl?.getAttribute('data-read-by-human'),
                                applyCount,
                            }};
                        }})()""",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if after_open["p1Read"] and after_open["r1Read"] and not after_open["c1Unread"] and not after_open["genUnread"]:
                        break
                    await asyncio.sleep(0.1)
                assert after_open["p1Read"] and after_open["r1Read"], after_open
                assert not after_open["c1Unread"] and not after_open["genUnread"], after_open
                assert "@worker1" in after_open["seenText"] and after_open["rootReadAttr"] == "1" and after_open["repReadAttr"] == "1", after_open
                assert after_open["applyCount"] == 1, f"Expected single batched /api/tags/apply call, got {after_open}"
                await save_shot("slack_read_after_thread.png")

                # Trigger rerender & verify zero redundant /api/tags/apply writes on already-read nodes.
                rerender_apply = (await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        window.TMUX_RERENDER?.();
                        await new Promise(r => setTimeout(r, 120));
                        return performance.getEntriesByType('resource').filter(e => e.name.includes('/api/tags/apply')).length;
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }))["result"]["value"]
                assert rerender_apply == 1, f"Must not re-write read:$USER on rerender: {rerender_apply}"

                # Reload full page: #general remains read, #ops and #docs stay unread (1 each).
                await call("Runtime.evaluate", {"expression": "window.__beforeReload = 1;", "returnByValue": True})
                await call("Page.reload")
                for _ in range(100):
                    reloaded = (await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            if (window.__beforeReload) return null;
                            const c1 = document.querySelector('[data-post-id="{p1_id}"]');
                            const genCnt = document.querySelector('[data-channel-tag="general"] .w-ch-count');
                            const opsCnt = document.querySelector('[data-channel-tag="ops"] .w-ch-count');
                            const docsCnt = document.querySelector('[data-channel-tag="docs"] .w-ch-count');
                            if (!c1 || !genCnt || !opsCnt || !docsCnt) return null;
                            return {{
                                c1Unread: c1.classList.contains('is-unread'),
                                genUnread: genCnt.classList.contains('has-unread'),
                                opsUnread: opsCnt.classList.contains('has-unread'),
                                opsText: opsCnt.textContent || '',
                                docsUnread: docsCnt.classList.contains('has-unread'),
                                docsText: docsCnt.textContent || '',
                            }};
                        }})()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if reloaded:
                        break
                    await asyncio.sleep(0.1)
                assert reloaded and not reloaded["c1Unread"] and not reloaded["genUnread"], reloaded
                assert reloaded["opsUnread"] and reloaded["opsText"] == "1", reloaded
                assert reloaded["docsUnread"] and reloaded["docsText"] == "1", reloaded

                # Switch to #ops -> test failure rollback first (1st /api/tags/apply returns 503 -> unread & Mark read restore cleanly), then retry succeeds!
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-channel-tag=\"ops\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(50):
                    ops_vis = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-action=\"mark-channel-read\"]:not(.hidden)'))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ops_vis:
                        break
                    await asyncio.sleep(0.1)
                assert ops_vis, "Mark read button must be visible on unread #ops"
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const origFetch = window.fetch.bind(window);
                        window.__origFetch = origFetch;
                        let failedOnce = false;
                        window.fetch = async (input, init) => {
                            const urlStr = typeof input === 'string' ? input : (input?.url || '');
                            if (!failedOnce && urlStr.includes('/api/tags/apply')) {
                                failedOnce = true;
                                return new Response(JSON.stringify({ error: 'simulated restart' }), {
                                    status: 503,
                                    headers: { 'Content-Type': 'application/json' },
                                });
                            }
                            return origFetch(input, init);
                        };
                    })()""",
                    "returnByValue": True,
                })
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"mark-channel-read\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    rolled_back = (await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const st = window.IMP.state();
                            const opsCnt = document.querySelector('[data-channel-tag="ops"] .w-ch-count');
                            const mrVis = Boolean(document.querySelector('[data-action="mark-channel-read"]:not(.hidden)'));
                            const leakedTag = (st.node_tags || []).some(nt => nt.node_id === '{p3_id}' && nt.tag === 'read:alice');
                            return {{
                                opsUnread: Boolean(opsCnt?.classList.contains('has-unread')),
                                mrVis,
                                leakedTag,
                            }};
                        }})()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if rolled_back["opsUnread"] and rolled_back["mrVis"] and not rolled_back["leakedTag"]:
                        break
                    await asyncio.sleep(0.1)
                assert rolled_back["opsUnread"] and rolled_back["mrVis"] and not rolled_back["leakedTag"], f"Failed markRead did not roll back cleanly: {rolled_back}"
                await call("Runtime.evaluate", {
                    "expression": "if (window.__origFetch) { window.fetch = window.__origFetch; delete window.__origFetch; }",
                    "returnByValue": True,
                })
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"mark-channel-read\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    after_ops = (await call("Runtime.evaluate", {
                        "expression": f"""(async () => {{
                            const r = await fetch('/api/tags?tags=read:alice');
                            const d = await r.json();
                            const nt = d.node_tags || {{}};
                            const opsCnt = document.querySelector('[data-channel-tag="ops"] .w-ch-count');
                            const docsCnt = document.querySelector('[data-channel-tag="docs"] .w-ch-count');
                            return {{
                                p3Read: Boolean(nt['{p3_id}']?.includes('read:alice')),
                                opsUnread: Boolean(opsCnt?.classList.contains('has-unread')),
                                docsUnread: Boolean(docsCnt?.classList.contains('has-unread')),
                            }};
                        }})()""",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if after_ops["p3Read"] and not after_ops["opsUnread"]:
                        break
                    await asyncio.sleep(0.1)
                assert after_ops["p3Read"] and not after_ops["opsUnread"] and after_ops["docsUnread"], after_ops

                # Click Mark all read -> marks #docs (p4) read:alice and clears all unread badges & buttons.
                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-action=\"mark-all-read\"]').click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    after_all = (await call("Runtime.evaluate", {
                        "expression": f"""(async () => {{
                            const r = await fetch('/api/tags?tags=read:alice');
                            const d = await r.json();
                            const nt = d.node_tags || {{}};
                            const rW = await (await fetch('/api/tags?tags=read:worker1')).json();
                            return {{
                                p3Read: Boolean(nt['{p3_id}']?.includes('read:alice')),
                                p4Read: Boolean(nt['{p4_id}']?.includes('read:alice')),
                                worker1Preserved: Boolean(rW.node_tags?.['{p1_id}']?.includes('read:worker1')),
                                unreadChannels: document.querySelectorAll('.w-ch-count.has-unread').length,
                                markAllHidden: Boolean(document.querySelector('[data-action="mark-all-read"].hidden')),
                            }};
                        }})()""",
                        "awaitPromise": True,
                        "returnByValue": True,
                    }))["result"]["value"]
                    if after_all["p4Read"] and after_all["unreadChannels"] == 0 and after_all["markAllHidden"]:
                        break
                    await asyncio.sleep(0.1)
                assert after_all["p3Read"] and after_all["p4Read"] and after_all["worker1Preserved"] and after_all["unreadChannels"] == 0 and after_all["markAllHidden"], after_all
                await save_shot("slack_read_after_mark_all.png")
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url, &p1_id, &r1_id, &p2_id, &p3_id, &p4_id, &shot_dir]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Slack read:$USER CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_live_thinking_card_compact_padding_cdp() {
    if !require_chrome_or_skip("slack_live_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_live_thinking_padding.db",
        |s, _| {
            upsert_agent(
                s,
                "chat",
                "chat",
                None,
                None,
                Some(json!({ "active_turn": true, "turn_phase": "working", "channel": "general" })),
            );
        },
        |c| c,
    )
    .await;

    let root = u
        .req(
            "POST",
            "/api/node",
            Some(r#"{"kind":"post","body":{"text":"Are you up to help?","author":"human","channel":"general"}}"#),
            201,
        )
        .await;
    let root_id = root["node"]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/api/tags/apply",
        Some(&format!(r#"{{"node_id":"{root_id}","add":["general"]}}"#)),
        200,
    )
    .await;

    for (author, text) in [
        ("lead", "Yes, I'm here and ready to help! What would you like to work on?"),
        ("human", "What tools do you have access to?"),
    ] {
        let rep = u
            .req(
                "POST",
                "/api/node",
                Some(&format!(
                    r#"{{"kind":"post","body":{{"text":"{text}","author":"{author}","channel":"general","reply_to":"{root_id}"}},"edges":["node:{root_id}"]}}"#
                )),
                201,
            )
            .await;
        let rep_id = rep["node"]["id"].as_str().unwrap().to_string();
        u.req(
            "POST",
            "/api/edge",
            Some(&format!(r#"{{"src":"{rep_id}","dst":"node:{root_id}","tags":["replies_to"]}}"#)),
            201,
        )
        .await;
    }

    let url = format!("http://{}/", u.addr);
    let shot_dir = std::env::var("IMP_SLACK_LIVE_SCREENSHOT_DIR").unwrap_or_default();
    let py = r##"
import asyncio, base64, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, root_id, shot_dir = sys.argv[1:4]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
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
                page_ws = next(t for t in targets if t.get("type") == "page")["webSocketDebuggerUrl"]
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

                async def save_shot(name):
                    if not shot_dir:
                        return
                    os.makedirs(shot_dir, exist_ok=True)
                    res = await call("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(shot_dir, name), "wb") as f:
                        f.write(base64.b64decode(res["data"]))

                async def measure_live_card():
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const slot = document.querySelector('[data-channel-thread-live]');
                            const card = slot?.querySelector('[data-slack-live-card="chat"]');
                            const hdr = card?.querySelector('.w-slack-live-hdr');
                            const toggle = card?.querySelector('[data-live-toggle="chat"]');
                            const body = card?.querySelector('[data-live-body="chat"]');
                            const status = card?.querySelector('.w-slack-live-status');
                            if (!slot || !card || !hdr || !toggle || !body) return null;
                            const sr = slot.getBoundingClientRect();
                            const cr = card.getBoundingClientRect();
                            const hr = hdr.getBoundingClientRect();
                            const tr = toggle.getBoundingClientRect();
                            const stR = status ? status.getBoundingClientRect() : null;
                            const csCard = getComputedStyle(card);
                            const csBody = getComputedStyle(body);
                            const csToggle = getComputedStyle(toggle);
                            const csAfter = getComputedStyle(toggle, '::after');
                            return {
                                coarse: window.matchMedia('(pointer: coarse)').matches,
                                theme: document.documentElement.getAttribute('data-theme') || 'auto',
                                slotW: Math.round(sr.width * 10) / 10,
                                cardW: Math.round(cr.width * 10) / 10,
                                cardH: Math.round(cr.height * 10) / 10,
                                hdrH: Math.round(hr.height * 10) / 10,
                                toggleH: Math.round(tr.height * 10) / 10,
                                toggleText: (toggle.innerText || '').trim(),
                                statusH: stR ? Math.round(stR.height * 10) / 10 : 0,
                                statusText: (status?.innerText || '').trim(),
                                cardPadTop: parseFloat(csCard.paddingTop) || 0,
                                cardPadBottom: parseFloat(csCard.paddingBottom) || 0,
                                bodyPadBottom: parseFloat(csBody.paddingBottom) || 0,
                                togglePadTop: parseFloat(csToggle.paddingTop) || 0,
                                togglePadBottom: parseFloat(csToggle.paddingBottom) || 0,
                                afterContent: csAfter.content,
                                afterInset: `${csAfter.top}/${csAfter.bottom}`,
                                bodyHidden: body.classList.contains('hidden'),
                            };
                        })()""",
                        "returnByValue": True,
                    })
                    return r["result"]["value"]

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await call("Page.navigate", {"url": url})

                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels')?.click()",
                    "returnByValue": True,
                })
                for _ in range(60):
                    r = await call("Runtime.evaluate", {
                        "expression": f"Boolean(document.querySelector('[data-post-id=\"{root_id}\"] .imp-feed-reply-btn'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.1)
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('[data-post-id=\"{root_id}\"] .imp-feed-reply-btn')?.click()",
                    "returnByValue": True,
                })

                for _ in range(80):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const card = document.querySelector('[data-channel-thread-live] [data-slack-live-card="chat"]');
                            const st = card?.querySelector('.w-slack-live-status');
                            return Boolean(card && st && st.textContent.includes('Thinking'));
                        })()""",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.1)

                failures = []
                configs = [
                    ("mobile_light", True, 443, 511, 2, "light"),
                    ("mobile_dark", True, 443, 511, 2, "dark"),
                    ("desktop_light", False, 1440, 900, 1, "light"),
                    ("desktop_dark", False, 1440, 900, 1, "dark"),
                ]
                metrics = {}
                for label, is_mobile, w, h, dpr, theme in configs:
                    if is_mobile:
                        await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                    else:
                        await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": dpr, "mobile": is_mobile})
                    await call("Runtime.evaluate", {
                        "expression": f"document.documentElement.setAttribute('data-theme', '{theme}')",
                        "returnByValue": True,
                    })
                    await asyncio.sleep(0.12)
                    m = await measure_live_card()
                    metrics[label] = m
                    await save_shot(f"{label}.png")
                    assert m is not None, f"Missing live card in {label}"
                    if is_mobile and not m["coarse"]:
                        failures.append(f"{label}: expected pointer:coarse=True, got {m}")
                    if m["toggleH"] > 24:
                        failures.append(f"{label}: toggleH={m['toggleH']}px > 24px ({m})")
                    if m["hdrH"] > 24:
                        failures.append(f"{label}: hdrH={m['hdrH']}px > 24px ({m})")
                    if m["cardH"] > 56 or m["cardH"] < 34:
                        failures.append(f"{label}: cardH={m['cardH']}px out of [34, 56] ({m})")
                    if m["bodyPadBottom"] > 0:
                        failures.append(f"{label}: redundant bodyPadBottom={m['bodyPadBottom']}px > 0 ({m})")
                    if m["cardW"] < m["slotW"] - 20:
                        failures.append(f"{label}: cardW={m['cardW']}px does not span slotW={m['slotW']}px ({m})")
                    if m["statusH"] < 12:
                        failures.append(f"{label}: statusH={m['statusH']}px cramped ({m})")

                # Verify mobile coarse collapse/expand toggle + collapsed height + live thought box padding.
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                await call("Runtime.evaluate", {"expression": "document.documentElement.setAttribute('data-theme', 'light')", "returnByValue": True})
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-live-toggle=\"chat\"]').click()", "returnByValue": True})
                await asyncio.sleep(0.22)
                collapsed = await measure_live_card()
                assert collapsed["bodyHidden"] and collapsed["toggleText"] == "Show details", collapsed
                if collapsed["cardH"] > 34:
                    failures.append(f"collapsed: cardH={collapsed['cardH']}px > 34px ({collapsed})")
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-live-toggle=\"chat\"]').click()", "returnByValue": True})
                await asyncio.sleep(0.22)

                # Emit live thought + tool pills and verify compact card stays clean with zero overflow.
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        window.dispatchEvent(new CustomEvent('imp-trace-delta', {
                            detail: { seq: 1, agent_id: 'chat', kind: 'model.thought', payload: { text: 'Inspecting tools' } }
                        }));
                        await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                thought_m = await measure_live_card()
                await save_shot("mobile_light_thought.png")
                if thought_m["toggleH"] > 24:
                    failures.append(f"thought: toggleH={thought_m['toggleH']}px > 24px ({thought_m})")

                print("METRICS:", json.dumps(metrics))
                assert not failures, f"Live card padding/size assertions failed: {failures}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url, &root_id, &shot_dir]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Slack live thinking card compact padding CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_channel_row_press_motion_cdp() {
    if !require_chrome_or_skip("slack_live_test") {
        return;
    }

    let u = Ui::start_seeded(
        "slack_ch_row_press.db",
        |s, _| {
            upsert_agent(s, "chat", "chat", None, None, None);
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    for (ch, text) in [("general", "hello general"), ("design", "design item")] {
        let post = u
            .req(
                "POST",
                "/api/node",
                Some(&format!(
                    r#"{{"kind":"post","body":{{"text":"{text}","author":"human","channel":"{ch}"}}}}"#
                )),
                201,
            )
            .await;
        let pid = post["node"]["id"].as_str().unwrap().to_string();
        u.req(
            "POST",
            "/api/tags/apply",
            Some(&format!(r#"{{"node_id":"{pid}","add":["{ch}"]}}"#)),
            200,
        )
        .await;
    }

    let url = format!("http://{}/?window=Channels", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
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
                page_ws = next(t for t in targets if t.get("type") == "page")["webSocketDebuggerUrl"]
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
                await call("Page.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True})
                for _ in range(80):
                    ok = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.body?.classList.contains('is-slack-mobile-nav') && (document.querySelector('[data-channel-list] imp-row') || document.querySelector('[data-action=\"channel-nav-channels\"]')))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if ok:
                        break
                    await asyncio.sleep(0.1)
                for _ in range(40):
                    vis = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const row = document.querySelector('[data-channel-list] imp-row[data-channel-tag="design"]');
                            if (row && row.getBoundingClientRect().width > 0) return true;
                            document.querySelector('[data-action="channel-nav-channels"]')?.click();
                            return false;
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if vis:
                        break
                    await asyncio.sleep(0.15)
                assert vis, "Expected [data-channel-list] imp-row[data-channel-tag='feedback'] visible on mobile channels view"

                # First check compact + button on Channels view uses subtle scale(0.99) micro-press (never 0.97).
                add_pt = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const add = document.querySelector('.w-ch-add-btn');
                        if (!add) return null;
                        const r = add.getBoundingClientRect();
                        return r.width > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert add_pt, "Expected .w-ch-add-btn visible on mobile channels view"
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": add_pt["x"], "y": add_pt["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.18)
                add_pressed = (await call("Runtime.evaluate", {
                    "expression": "getComputedStyle(document.querySelector('.w-ch-add-btn')).transform",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": add_pt["x"], "y": add_pt["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.1)
                assert add_pressed == "matrix(0.99, 0, 0, 0.99, 0, 0)", f"Expected restrained scale(0.99) on compact button, got {add_pressed}"

                # Check wide [data-channel-list] imp-row uses tonal press only (zero horizontal scale shrink).
                rest = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const row = document.querySelector('[data-channel-tag="design"]');
                        row.scrollIntoView({ block: 'center' });
                        const r = row.getBoundingClientRect();
                        const cs = getComputedStyle(row);
                        return { x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width, transform: cs.transform, bg: cs.backgroundColor };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": rest["x"], "y": rest["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.18)
                pressed = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const row = document.querySelector('[data-channel-tag="design"]');
                        const r = row.getBoundingClientRect();
                        const cs = getComputedStyle(row);
                        return { w: r.width, transform: cs.transform, bg: cs.backgroundColor };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": rest["x"], "y": rest["y"], "button": "left", "clickCount": 1})
                await asyncio.sleep(0.12)
                assert pressed["transform"] in ("none", "matrix(1, 0, 0, 1, 0, 0)"), f"Wide [data-channel-list] imp-row must not scale-shrink on press: {pressed}"
                assert abs(pressed["w"] - rest["w"]) < 0.5, f"Wide [data-channel-list] imp-row width changed on press: rest={rest} pressed={pressed}"
                assert pressed["bg"] != rest["bg"], f"Expected tonal press background on [data-channel-list] imp-row: rest={rest} pressed={pressed}"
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
        "Slack channel row press motion CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn slack_live_omni_explicit_target_excludes_unrelated_working_chat_agent() {
    if !require_chrome_or_skip("slack_live_test") {
        return;
    }
    let u = Ui::start_seeded(
        "slack_live_omni_routing.db",
        |s, _p| {
            // Both `lead` and `chat` are simultaneously in `active_turn = true` without
            // `working_on` / `meta.channel` (the exact state observed live when both appeared
            // to respond to `#omni`).
            upsert_agent(
                s,
                "lead",
                "lead",
                None,
                Some(json!({"model": "mock-model"})),
                Some(json!({"active_turn": true, "turn_phase": "thinking", "active_form": "Building Team Chat Mentions"})),
            );
            upsert_agent(
                s,
                "chat",
                "chat",
                None,
                Some(json!({"model": "mock-model"})),
                Some(json!({"active_turn": true, "turn_phase": "thinking", "active_form": "Idle chatter"})),
            );
        },
        |c| c,
    )
    .await;

    // Dispatch an Omni prompt via the exact `/api/reply` + `/api/tags/apply` flow used by
    // `ui/widgets/palette/llm_fallback.ts`, addressed solely to `agent:lead` in `#omni`.
    let reply = u
        .req(
            "POST",
            "/api/reply",
            Some(
                &json!({
                    "body": "build me a new window with team chat feed of mentions",
                    "to": ["agent:lead"],
                })
                .to_string(),
            ),
            201,
        )
        .await;
    let omni_id = reply["message"]["id"]
        .as_str()
        .or_else(|| reply["conversation_message"]["id"].as_str())
        .or_else(|| reply["node"]["id"].as_str())
        .expect("omni reply message id")
        .to_string();
    let _ = u
        .req(
            "POST",
            "/api/tags/apply",
            Some(&json!({"node_id": &omni_id, "add": ["omni"]}).to_string()),
            200,
        )
        .await;

    let state_chk = u.req("GET", "/api/state", None, 200).await;
    assert!(
        state_chk["node_tags"]
            .as_array()
            .is_some_and(|a| a.iter().any(|t| t["node_id"] == omni_id && t["tag"] == "omni")),
        "expected omni node_tag in /api/state: {}",
        state_chk["node_tags"]
    );

    let url = format!("http://{}/?window=Channels", u.addr);
    let py = r##"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url, omni_id = sys.argv[1], sys.argv[2]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
chrome_bin = os.environ.get("IMP_CHROME_BIN") or os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1280,900",
         f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    try:
        ws_url = None
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                ws_url = next(t for t in targets if t.get("type") == "page")["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "chrome did not expose page target"

        async def run():
            async with websockets.connect(ws_url, max_size=2**22) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg)

                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)

                await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'channels')?.click()",
                    "returnByValue": True,
                })
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('[data-channel-tag=\"omni\"]'))",
                        "returnByValue": True,
                    })
                    if r["result"]["value"] is True:
                        break
                    await asyncio.sleep(0.15)

                await call("Runtime.evaluate", {
                    "expression": "document.querySelector('[data-channel-tag=\"omni\"]')?.click()",
                    "returnByValue": True,
                })
                feed_agents = []
                last_dbg = None
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            const post = document.querySelector('.imp-feed-item[data-post-id="{omni_id}"]');
                            const posts = Array.from(document.querySelectorAll('.imp-feed-item')).map(e => e.dataset.postId);
                            const chs = Array.from(document.querySelectorAll('[data-channel-tag]')).map(e => e.dataset.channelTag);
                            const strips = post ? Array.from(post.querySelectorAll('.w-slack-live-strip')).map(el => el.dataset.liveAgent) : null;
                            const st = window.IMP && window.IMP.state ? window.IMP.state() : null;
                            return {{
                                strips,
                                posts,
                                chs,
                                activeCh: document.querySelector('[data-channel-live-feed]')?.dataset?.channelTag || null,
                                stNodes: st ? (st.nodes || []).map(n => n.id + ':' + n.kind) : null,
                                stTags: st ? (st.node_tags || []).map(t => t.node_id + ':' + t.tag) : null,
                                stAgents: st ? (st.agents || []).map(a => a.id + ':' + Boolean(a.meta && a.meta.active_turn)) : null,
                            }};
                        }})()""",
                        "returnByValue": True,
                    })
                    last_dbg = r["result"].get("value")
                    val = (last_dbg or {}).get("strips")
                    if isinstance(val, list) and "lead" in val:
                        feed_agents = val
                        break
                    await asyncio.sleep(0.15)

                assert feed_agents == ["lead"], f"Expected only lead live strip on #omni post addressed to agent:lead, got {feed_agents} (dbg={last_dbg}, errs={errs})"

                # Open thread view via the live strip button and confirm only @lead renders there too (not @chat).
                await call("Runtime.evaluate", {
                    "expression": f"document.querySelector('.w-slack-live-strip[data-slack-live-post=\"{omni_id}\"]')?.click()",
                    "returnByValue": True,
                })
                thread_agents = []
                for _ in range(40):
                    r = await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const slot = document.querySelector('[data-channel-thread-live]');
                            if (!slot) return null;
                            return Array.from(slot.querySelectorAll('[data-slack-live-card]')).map(el => el.dataset.slackLiveCard);
                        })()""",
                        "returnByValue": True,
                    })
                    val = r["result"].get("value")
                    if isinstance(val, list) and "lead" in val:
                        thread_agents = val
                        break
                    await asyncio.sleep(0.15)

                assert thread_agents == ["lead"], f"Expected only lead live card in #omni thread, got {thread_agents}"
                assert not errs, f"JS runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except Exception:
            p.kill()
"##;

    let Some(out) = run_cdp_python_script(py, &[&url, &omni_id]).await else {
        u.end().await;
        return;
    };
    u.end().await;
    assert!(
        out.status.success(),
        "Omni explicit-target Slack live attribution CDP test failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
