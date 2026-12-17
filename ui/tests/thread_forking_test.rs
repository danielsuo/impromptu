//! Integration & Chrome CDP tests for Track #12 (`CL-12B`):
//! Lightweight thread forking (`POST /api/threads/{id}/fork`), branch lineage
//! (`GET /api/threads/{id}/lineage`, `GET /api/threads/branches`), and the pure-ES2022
//! `ui/widgets/branches/` drawer + Slack thread `Fork` action.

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
use impromptu_store::{human_caller, CommitOp, NodeQuery};
use impromptu_swarm::{reply_in_store, ReplyReq};
use serde_json::{json, Value};

#[tokio::test]
async fn thread_fork_cas_lineage_cutoff_zero_duplication_and_isolation() {
    let (u, _db, store) = Ui::start_seeded("thread_fork_api.db", |_, _| {}, |c| c).await;

    // 1. Seed a root thread with two replies.
    store
        .commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("thread_root_1".into()),
                tags: vec!["post".into()],
                owner: "human:owner".into(),
                body: json!({
                    "author": "human",
                    "channel": "general",
                    "text": "Design proposal: caching layer for Store queries"
                }),
            }],
        )
        .unwrap();
    let m1 = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Option A: in-memory LRU cache".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let _m2 = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Option B: SQLite prepared statement pool".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    let before_msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(500),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(before_msg_count, 2);

    // 2. Stale expected_parent_version CAS must return 409 Conflict.
    let stale_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(r#"{"title":"Stale","expected_parent_version":999}"#),
    )
    .await;
    assert_eq!(stale_fork.status, 409, "expected 409 conflict: {}", stale_fork.body());

    // 3. Fork from m1 anchor with structured BranchSummary -> 201 Created, zero message duplication.
    let fork_payload = json!({
        "branch_id": "branch_opt_a",
        "branch_anchor": m1.message.id,
        "title": "Explore Option A (LRU)",
        "summary": {
            "summary": "Testing bounded LRU cache for hot node lookups",
            "lessons": ["Keep invalidation tied to head_seq"],
            "abandoned_attempts": ["Unbounded HashMap"],
            "open_questions": ["Target hit rate?"]
        },
        "expected_parent_version": 1
    })
    .to_string();
    let fork_resp = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(&fork_payload),
    )
    .await;
    assert_eq!(fork_resp.status, 201, "fork failed: {}", fork_resp.body());
    let fork_j: Value = serde_json::from_str(fork_resp.body()).unwrap();
    assert_eq!(fork_j["branch"]["id"], "branch_opt_a");
    assert_eq!(fork_j["branch"]["isolated"], true);
    assert_eq!(fork_j["branch"]["isolated_branch"], true);
    assert_eq!(fork_j["branch"]["anchor_cutoff_id"], m1.message.id);
    assert_eq!(fork_j["branch"]["anchor_cutoff_empty"], false);
    assert!(fork_j["branch"]["anchor_cutoff_at"].as_i64().is_some());
    assert_eq!(fork_j["lineage"]["root_id"], "thread_root_1");

    // Zero message duplication after forking.
    let after_msg_count = store
        .node_query(NodeQuery {
            tags: vec!["message".into()],
            limit: Some(500),
            ..Default::default()
        })
        .unwrap()
        .len();
    assert_eq!(after_msg_count, 2, "forking must not duplicate messages");

    // Duplicate custom branch_id must return 409 Conflict.
    let dup_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/thread_root_1/fork",
        &[("content-type", "application/json")],
        Some(&fork_payload),
    )
    .await;
    assert_eq!(dup_fork.status, 409, "duplicate branch_id should return 409");

    // 4. Post a branch-local reply on branch_opt_a AND a post-fork reply on thread_root_1.
    let br_reply = raw_http(
        u.addr,
        "POST",
        "/api/reply",
        &[("content-type", "application/json")],
        Some(r#"{"thread_id":"branch_opt_a","body":"LRU prototype achieves 94% hit rate"}"#),
    )
    .await;
    assert_eq!(br_reply.status, 201, "branch reply failed: {}", br_reply.body());

    let _post_fork_parent = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec!["node:thread_root_1".into()],
            body: "Parent post-fork chatter that must stay out of branch_opt_a".into(),
            thread_id: Some("thread_root_1".into()),
            ..Default::default()
        },
    )
    .unwrap();

    // 5. Nested fork: thread_root_1 -> branch_opt_a -> branch_opt_a_sub.
    let child_fork = raw_http(
        u.addr,
        "POST",
        "/api/threads/branch_opt_a/fork",
        &[("content-type", "application/json")],
        Some(r#"{"branch_id":"branch_opt_a_sub","title":"Tune Eviction Policy","summary":{"summary":"Comparing S3-FIFO vs LRU"}}"#),
    )
    .await;
    assert_eq!(child_fork.status, 201, "child fork failed: {}", child_fork.body());

    // 6. GET /api/threads/branch_opt_a_sub/lineage verifies hops, inherited summaries, and cutoff!
    let lin_resp = raw_http(
        u.addr,
        "GET",
        "/api/threads/branch_opt_a_sub/lineage?include_messages=true&include_ancestors=true",
        &[],
        None,
    )
    .await;
    assert_eq!(lin_resp.status, 200, "lineage failed: {}", lin_resp.body());
    let lin_j: Value = serde_json::from_str(lin_resp.body()).unwrap();
    assert_eq!(lin_j["lineage"]["root_id"], "thread_root_1");
    assert_eq!(lin_j["lineage"]["hops"].as_array().unwrap().len(), 2);
    assert_eq!(lin_j["lineage"]["inherited_summaries"].as_array().unwrap().len(), 2);
    assert_eq!(lin_j["tree_branches"].as_array().unwrap().len(), 2);
    let msgs = lin_j["messages"].as_array().unwrap();
    assert!(
        msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("Option A")),
        "expected inherited anchor message Option A in {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("94% hit rate")),
        "expected inherited branch_opt_a message in {msgs:?}"
    );
    assert!(
        !msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("Option B")),
        "Option B came after m1 anchor cutoff and must NOT appear in branch_opt_a_sub"
    );
    assert!(
        !msgs.iter().any(|m| m["text"].as_str().unwrap_or("").contains("post-fork chatter")),
        "post-fork parent reply must NOT leak into branch_opt_a_sub"
    );

    // 7. GET /api/threads/branches?parent_id=thread_root_1 returns direct children.
    let br_list = raw_http(u.addr, "GET", "/api/threads/branches?parent_id=thread_root_1", &[], None).await;
    assert_eq!(br_list.status, 200);
    let br_list_j: Value = serde_json::from_str(br_list.body()).unwrap();
    assert_eq!(br_list_j["count"], 1);
    assert_eq!(br_list_j["items"][0]["id"], "branch_opt_a");

    u.end().await;
}

#[tokio::test]
async fn thread_fork_slack_ui_breadcrumbs_reply_switcher_and_responsive_cdp() {
    let (u, _db, store) = Ui::start_seeded("thread_fork_cdp.db", |_, _| {}, |c| c).await;

    // Seed a Slack channel post + reply so we can open the Slack thread and click "Fork".
    let post_body = json!({
        "kind": "post",
        "body": {
            "author": "human",
            "channel": "general",
            "text": "Evaluating storage backend indexing options"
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
    assert_eq!(post_resp.status, 201);
    let root_id = serde_json::from_str::<Value>(post_resp.body()).unwrap()["node"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let tag_body = json!({ "node_id": root_id, "add": ["general"] }).to_string();
    let tag_resp = raw_http(
        u.addr,
        "POST",
        "/api/tags/apply",
        &[("content-type", "application/json")],
        Some(&tag_body),
    )
    .await;
    assert_eq!(tag_resp.status, 200);

    let _ = reply_in_store(
        &store,
        &human_caller(),
        ReplyReq {
            to: vec![format!("node:{root_id}")],
            body: "Benchmarking B-tree vs inverted tag index".into(),
            thread_id: Some(root_id.clone()),
            ..Default::default()
        },
    )
    .unwrap();

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url, root_id = sys.argv[1], sys.argv[2]
shot_dir = os.environ.get("IMP_BRANCH_SCREENSHOT_DIR", "")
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
                    if await ev("Boolean(window.IMP_BRANCHES)"):
                        break
                    await asyncio.sleep(0.05)

                # 1. Open Slack thread and click the inline "Fork" button in the thread header.
                for _ in range(100):
                    if await ev(f"Boolean(document.querySelector('[data-post-id=\"{root_id}\"]'))"):
                        break
                    await asyncio.sleep(0.05)
                await ev(f"(document.querySelector('[data-post-id=\"{root_id}\"] .imp-row-trigger') || document.querySelector('[data-post-id=\"{root_id}\"]'))?.click()")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('[data-action=\"channel-fork-thread\"]'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("Boolean(document.querySelector('[data-action=\"channel-fork-thread\"]'))"), "channel-fork-thread button did not render"
                await ev("document.querySelector('[data-action=\"channel-fork-thread\"]').click()")
                for _ in range(100):
                    if await ev("window.IMP_BRANCHES.isOpen() && Boolean(document.querySelector('[data-branch-fork-form]'))"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("Boolean(document.querySelector('[data-branch-fork-form]'))"), "fork form did not open"

                # 2. Fill out Fork form with title + summary + lesson and create the fork.
                await ev("""(() => {
                    document.querySelector('[data-fork-title]').value = 'Inverted Tag Index Spike';
                    document.querySelector('[data-fork-summary]').value = 'Measure tag lookup latency under 10k nodes';
                    document.querySelector('[data-fork-lessons]').value = 'Keep snapshot cutoff immutable';
                    document.querySelector('[data-fork-submit]').click();
                })()""")
                for _ in range(100):
                    if await ev("document.querySelectorAll('[data-crumb-id]').length === 2"):
                        break
                    await asyncio.sleep(0.05)
                dbg = await ev("({ crumbs: document.querySelectorAll('[data-crumb-id]').length, err: document.querySelector('.w-branch-err')?.textContent, active: window.IMP_BRANCHES.activeId(), html: document.querySelector('[data-branch-crumbs]')?.innerHTML })")
                assert dbg["crumbs"] == 2, f"expected 2 breadcrumbs (root -> branch), got {dbg}, console={console_errs}, page={page_errs}"
                assert await ev("Boolean(document.querySelector('[data-branch-summary]'))"), "expected inherited summary card"
                assert await ev("document.querySelectorAll('[data-msg-inherited=\"1\"]').length >= 1"), "expected inherited ancestor messages"
                # Verify Slack parent post reply count stays strictly at 1 after forking (zero branch node leak!).
                parent_row_after_fork = await ev(f"document.querySelector('[data-post-id=\"{root_id}\"]')?.innerText || ''")
                assert "1 reply" in parent_row_after_fork and "2 replies" not in parent_row_after_fork, f"branch leaked into Slack parent reply count: {parent_row_after_fork!r}"

                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'light')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "branch_desktop_light.png"), "wb").write(base64.b64decode(shot["data"]))

                # 3. Post an isolated branch reply and verify it renders with branch badge
                #    AND does NOT leak into the parent Slack post reply count (stays at 1 reply).
                await ev("""(() => {
                    const ta = document.querySelector('[data-branch-reply-input]');
                    ta.value = 'Inverted index cuts p99 lookup to 0.4ms';
                    document.querySelector('[data-branch-reply-send]').click();
                })()""")
                for _ in range(100):
                    if await ev("(document.querySelector('.w-branch-scroll')?.innerText || '').includes('0.4ms')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("(document.querySelector('.w-branch-scroll')?.innerText || '').includes('0.4ms')"), "branch reply did not appear"
                await asyncio.sleep(0.2)
                parent_row_after_reply = await ev(f"document.querySelector('[data-post-id=\"{root_id}\"]')?.innerText || ''")
                assert "1 reply" in parent_row_after_reply and "2 replies" not in parent_row_after_reply and "3 replies" not in parent_row_after_reply, f"isolated branch reply leaked into parent Slack thread: {parent_row_after_reply!r}"

                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "branch_desktop_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                # 4. Switch back to Root Thread via Branch Switcher pill, then switch back to branch.
                branch_id = await ev("window.IMP_BRANCHES.activeId()")
                await ev(f"document.querySelector('[data-switch-branch-id=\"{root_id}\"]').click()")
                for _ in range(100):
                    if await ev(f"window.IMP_BRANCHES.activeId() === '{root_id}'"):
                        break
                    await asyncio.sleep(0.05)
                await ev(f"document.querySelector('[data-switch-branch-id=\"{branch_id}\"]').click()")
                for _ in range(100):
                    if await ev(f"window.IMP_BRANCHES.activeId() === '{branch_id}'"):
                        break
                    await asyncio.sleep(0.05)

                # 5. Mobile 443x511 dark mode overflow check + Escape collapse.
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await asyncio.sleep(0.15)
                ov = await ev("document.documentElement.scrollWidth - window.innerWidth")
                assert ov == 0, f"mobile branch drawer overflow: {ov}"
                if shot_dir:
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "branch_mobile_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                assert not await ev("window.IMP_BRANCHES.isOpen()"), "Escape did not collapse Branch drawer"

                assert not console_errs, f"console errors: {console_errs}"
                assert not page_errs, f"page errors: {page_errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url, &root_id]).await {
        assert!(
            out.status.success(),
            "Chrome CDP thread_forking test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}
