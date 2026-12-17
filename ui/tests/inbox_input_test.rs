//! Integration & Chrome CDP tests for Track #7 (`CL-7B`):
//! CAS-guarded `POST /api/inbox/{id}/respond`, `GET /api/inbox`, and `input-prompt` UI.

use impromptu_host::OutputTurnExt;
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
use impromptu_core::{Context, Input};
use impromptu_host::Part;
use impromptu_services::input_bridge::{parse_inbox_input_response, store_get_input_handler};
use impromptu_store::CommitOp;
use serde_json::{json, Value};
use std::sync::Arc;

#[tokio::test]
async fn inbox_respond_cas_schema_media_and_event_emission() {
    let (u, _db, store) = Ui::start_seeded("inbox_respond_api.db", |_, _| {}, |c| c).await;

    // 1. Seed a pending input_request, an AOD tool_access_request, and a schema+media input_request.
    for op in [
        CommitOp::PutNode {
            id: Some("inbox_input_1".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker1".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_1",
                "agent": "worker1",
                "prompt": "Pick deployment target",
                "input_schema": { "type": "string", "enum": ["staging", "prod"] },
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_input_2".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker2".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_2",
                "agent": "worker2",
                "prompt": "Upload architecture note and confirm budget",
                "input_schema": {
                    "type": "object",
                    "required": ["budget"],
                    "properties": {
                        "budget": { "type": "integer", "minimum": 1 }
                    }
                },
                "accept_media": ["text/plain", "image/*"],
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_aod_1".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker3".into(),
            body: json!({
                "kind": "tool_access_request",
                "principal": "worker3",
                "scope": "fs.write",
                "reason": "Need write grant",
                "status": "pending"
            }),
        },
    ] {
        store.commit(&[], &[op]).unwrap();
    }

    // 2. GET /api/inbox plays cleanly with both input_request and AOD inbox nodes.
    let list_all = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(list_all.status, 200);
    let list_j: Value = serde_json::from_str(list_all.body()).unwrap();
    assert_eq!(list_j["pending_count"], 3);
    assert_eq!(list_j["pending_input_count"], 2);
    assert_eq!(list_j["count"], 3);

    // 3. Responding to an AOD node via /respond must return 400 (wrong inbox kind).
    let wrong_kind = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"text":"ok"}"#),
    )
    .await;
    assert_eq!(wrong_kind.status, 400);

    // 4. Schema mismatch must return 400.
    let bad_enum = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":"invalid-env"}"#),
    )
    .await;
    assert_eq!(bad_enum.status, 400);

    // 5. Explicit "value": null must NOT shadow "text".
    let ok_1 = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":null,"text":"staging"}"#),
    )
    .await;
    assert_eq!(ok_1.status, 200, "respond failed: {}", ok_1.body());
    let ok_1_j: Value = serde_json::from_str(ok_1.body()).unwrap();
    assert_eq!(ok_1_j["item"]["status"], "responded");
    assert_eq!(ok_1_j["item"]["response"]["value"], "staging");

    // 6. Verify atomic "input.responded" StoreEvent was emitted.
    let events = store.events_since(0, Some(200)).unwrap();
    let resp_ev = events
        .iter()
        .find(|e| e.kind == "input.responded" && e.target == "inbox_input_1")
        .expect("missing input.responded event");
    assert_eq!(resp_ev.payload["status"], "responded");
    assert_eq!(resp_ev.payload["response"]["value"], "staging");

    // 7. Second respond to already-responded item must fail with 409 Conflict.
    let dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"value":"prod"}"#),
    )
    .await;
    assert_eq!(dup.status, 409);

    // 8. Upload a text/plain blob and an application/pdf blob to test accept_media validation.
    let txt_blob = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=spec.txt",
        &[("content-type", "text/plain")],
        Some("architecture spec"),
    )
    .await;
    assert_eq!(txt_blob.status, 201);
    let txt_sha =
        serde_json::from_str::<Value>(txt_blob.body()).unwrap()["id"].as_str().unwrap().to_string();

    let pdf_blob = raw_http(
        u.addr,
        "POST",
        "/api/blobs?filename=disallowed.pdf",
        &[("content-type", "application/pdf")],
        Some("%PDF-1.4"),
    )
    .await;
    assert_eq!(pdf_blob.status, 201);
    let pdf_sha =
        serde_json::from_str::<Value>(pdf_blob.body()).unwrap()["id"].as_str().unwrap().to_string();

    // Disallowed MIME must fail with 400.
    let bad_mime_body = json!({
        "data": { "budget": 50 },
        "media": [{ "blob_sha256": pdf_sha, "mime_type": "application/pdf" }]
    })
    .to_string();
    let bad_mime = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_2/respond",
        &[("content-type", "application/json")],
        Some(&bad_mime_body),
    )
    .await;
    assert_eq!(bad_mime.status, 400, "expected 400 for disallowed mime: {}", bad_mime.body());

    // Valid structured object + allowed text/plain blob succeeds and records Part::FileUri
    // solely in canonical `parts` (no redundant `media` key that would duplicate parts in CL-7A).
    let good_media_body = json!({
        "data": { "budget": 250 },
        "media": [{ "blob_sha256": txt_sha, "mime_type": "text/plain" }]
    })
    .to_string();
    let ok_2 = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_input_2/respond",
        &[("content-type", "application/json")],
        Some(&good_media_body),
    )
    .await;
    assert_eq!(ok_2.status, 200, "expected 200 for valid media: {}", ok_2.body());
    let ok_2_j: Value = serde_json::from_str(ok_2.body()).unwrap();
    assert_eq!(ok_2_j["item"]["response"]["value"]["budget"], 250);
    assert!(
        ok_2_j["item"]["response"].get("media").is_none(),
        "redundant media key must not be persisted alongside parts"
    );
    assert_eq!(ok_2_j["item"]["response"]["parts"][0]["uri"], format!("/api/blobs/{txt_sha}"));
    // Direct cross-crate CL-7A parser check: must produce exactly 1 Part::FileUri.
    let parsed_cl7a = parse_inbox_input_response(&ok_2_j["item"]["response"], None).unwrap();
    assert_eq!(parsed_cl7a.value["budget"], 250);
    assert_eq!(parsed_cl7a.parts.len(), 1);
    assert_eq!(
        parsed_cl7a.parts[0],
        Part::FileUri { mime_type: "text/plain".into(), uri: format!("/api/blobs/{txt_sha}") }
    );

    // 9. Live end-to-end CL-7A `store_get_input_handler` (`get_input` tool) <-> CL-7B
    //    `POST /api/inbox/{id}/respond` with a media attachment: wakes via `input.responded`
    //    and delivers exactly 1 Part::FileUri (proving zero duplicate parts across CL-7A/CL-7B).
    let mut ctx = Context::default();
    let gi = store_get_input_handler(store.clone(), "headless-agent", Some(ctx.cancel.clone()));
    gi.register(&mut ctx);
    let tool = ctx.funcs.iter().find(|f| f.name == "get_input").unwrap().clone();
    let state = None;
    let ctx_arc = Arc::new(ctx);
    let addr = u.addr;
    let sha_for_e2e = txt_sha.clone();
    let wait_task = tokio::spawn(async move {
        tool.invoke(
            Input::new(
                "get_input",
                impromptu_core::Event::new(
                    "tool",
                    json!({
                        "prompt": "Approve rollout with notes?",
                        "input_schema": { "type": "boolean" },
                        "accept_media": ["text/plain"],
                        "timeout_ms": 15_000
                    }),
                ),
                1,
            )
            .with_ctx(ctx_arc),
            state,
        )
        .await
    });
    // Wait for CL-7A to create the pending inbox_input_* node, then respond via CL-7B HTTP API.
    let mut created_id = String::new();
    for _ in 0..100 {
        let list =
            raw_http(addr, "GET", "/api/inbox?status=pending&kind=input_request", &[], None).await;
        let lj: Value = serde_json::from_str(list.body()).unwrap();
        if let Some(first) = lj["items"].as_array().and_then(|a| a.first()) {
            created_id = first["id"].as_str().unwrap().to_string();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!created_id.is_empty(), "CL-7A did not create pending inbox node");
    let e2e_body = json!({
        "value": true,
        "media": [{ "blob_sha256": sha_for_e2e, "mime_type": "text/plain" }]
    })
    .to_string();
    let e2e_resp = raw_http(
        addr,
        "POST",
        &format!("/api/inbox/{created_id}/respond"),
        &[("content-type", "application/json")],
        Some(&e2e_body),
    )
    .await;
    assert_eq!(e2e_resp.status, 200, "e2e respond failed: {}", e2e_resp.body());
    let agent_got = wait_task.await.unwrap().expect("CL-7A get_input tool failed");
    let parsed_out: Value = serde_json::from_str(agent_got.as_text().unwrap_or("")).unwrap();
    assert_eq!(parsed_out["value"], json!(true));
    assert_eq!(
        parsed_out["parts"].as_array().map(|a| a.len()),
        Some(1),
        "expected exactly 1 serialized part in get_input output: {parsed_out}"
    );
    assert_eq!(
        agent_got.parts().len(),
        1,
        "expected exactly 1 part (no CL-7A/CL-7B duplication), got {:?}",
        agent_got.parts()
    );
    assert_eq!(
        agent_got.parts()[0],
        Part::FileUri { mime_type: "text/plain".into(), uri: format!("/api/blobs/{txt_sha}") }
    );

    u.end().await;
}

#[tokio::test]
async fn inbox_input_prompt_ui_schema_media_cancel_and_responsive_cdp() {
    let (u, _db, store) = Ui::start_seeded("inbox_ui_cdp.db", |_, _| {}, |c| c).await;

    for op in [
        CommitOp::PutNode {
            id: Some("inbox_input_enum".into()),
            tags: vec!["inbox".into()],
            owner: "agent:lead".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_enum",
                "agent": "lead",
                "prompt": "Select rollout channel for v0.0.2",
                "input_schema": { "type": "string", "enum": ["canary", "staging", "prod"] },
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_input_obj".into()),
            tags: vec!["inbox".into()],
            owner: "agent:release-bot".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_obj",
                "agent": "release-bot",
                "prompt": "Confirm release owner and attach notes",
                "input_schema": {
                    "type": "object",
                    "required": ["owner"],
                    "properties": {
                        "owner": { "type": "string", "title": "Release Owner" },
                        "dry_run": { "type": "boolean", "title": "Dry Run", "default": true }
                    }
                },
                "accept_media": ["text/plain", "image/*"],
                "status": "pending"
            }),
        },
        CommitOp::PutNode {
            id: Some("inbox_input_cancel".into()),
            tags: vec!["inbox".into()],
            owner: "agent:worker9".into(),
            body: json!({
                "kind": "input_request",
                "inbox_kind": "input_request",
                "request_id": "inbox_input_cancel",
                "agent": "worker9",
                "prompt": "Optional follow-up notes?",
                "status": "pending"
            }),
        },
    ] {
        store.commit(&[], &[op]).unwrap();
    }

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
shot_dir = os.environ.get("IMP_INBOX_SCREENSHOT_DIR", "")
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
                    if await ev("Boolean(window.IMP_INBOX && document.getElementById('inboxToggleBtn'))"):
                        break
                    await asyncio.sleep(0.05)

                # 0. Verify #inboxPendingBadge is eagerly styled as a pill BEFORE clicking Inbox,
                #    AND updates live when an `input.requested` imp-store-event arrives!
                for _ in range(100):
                    if await ev("document.getElementById('inboxPendingBadge')?.textContent === '3' && !document.getElementById('inboxPendingBadge')?.hidden"):
                        break
                    await asyncio.sleep(0.05)
                badge_style = await ev("""(() => {
                    const b = document.getElementById('inboxPendingBadge');
                    const cs = getComputedStyle(b);
                    return { text: b.textContent, hidden: b.hidden, radius: cs.borderRadius, display: cs.display };
                })()""")
                assert badge_style["text"] == "3" and not badge_style["hidden"], f"badge not hydrated: {badge_style}"
                assert badge_style["radius"] == "999px" and badge_style["display"] in ("inline-flex", "flex"), f"badge not eagerly styled: {badge_style}"

                # Seed a 4th prompt via POST /api/node and emit imp-store-event -> badge updates live to 4!
                await ev("""(async () => {
                    await fetch('/api/node', {
                        method: 'POST',
                        headers: { 'content-type': 'application/json' },
                        body: JSON.stringify({
                            id: 'inbox_input_live',
                            tags: ['inbox'],
                            body: { kind: 'input_request', inbox_kind: 'input_request', request_id: 'inbox_input_live', agent: 'live-bot', prompt: 'Live SSE arrival check', status: 'pending' }
                        })
                    });
                    window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'input.requested', target: 'inbox_input_live' } }));
                })()""")
                for _ in range(100):
                    if await ev("document.getElementById('inboxPendingBadge')?.textContent === '4'"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.getElementById('inboxPendingBadge')?.textContent") == "4", "badge did not live-update to 4 on input.requested"

                # 1. Open Input Prompts drawer via top-bar button & verify all 4 pending prompts.
                await ev("document.getElementById('inboxToggleBtn').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-inbox-card[data-inbox-status=\"pending\"]').length === 4"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("window.IMP_INBOX.isOpen()"), "Inbox drawer did not open"

                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'light')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "inbox_desktop_light.png"), "wb").write(base64.b64decode(shot["data"]))

                # 2. Answer enum choice prompt ('canary') and verify it resolves.
                await ev("""(() => {
                    const card = document.querySelector('[data-inbox-id="inbox_input_enum"]');
                    const choice = Array.from(card.querySelectorAll('.w-inbox-choice')).find(b => b.textContent?.trim() === 'canary');
                    choice.click();
                    card.querySelector('[data-inbox-submit]').click();
                })()""")
                for _ in range(100):
                    if await ev("!document.querySelector('[data-inbox-id=\"inbox_input_enum\"][data-inbox-status=\"pending\"]')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("!document.querySelector('[data-inbox-id=\"inbox_input_enum\"][data-inbox-status=\"pending\"]')"), "enum prompt did not resolve"

                # 3. Answer structured object prompt with a real text/plain file upload -> /api/blobs.
                await ev("""(async () => {
                    const card = document.querySelector('[data-inbox-id="inbox_input_obj"]');
                    const inp = card.querySelector('[data-field-key="owner"]');
                    inp.value = 'alice';
                    const fileIn = card.querySelector('[data-inbox-file-input]');
                    const dt = new DataTransfer();
                    dt.items.add(new File(['release checklist ok'], 'notes.txt', { type: 'text/plain' }));
                    fileIn.files = dt.files;
                    fileIn.dispatchEvent(new Event('change', { bubbles: true }));
                })()""")
                for _ in range(100):
                    if await ev("Boolean(document.querySelector('[data-inbox-id=\"inbox_input_obj\"] [data-media-sha]'))"):
                        break
                    await asyncio.sleep(0.05)

                if shot_dir:
                    await ev("document.documentElement.setAttribute('data-theme', 'dark')")
                    await asyncio.sleep(0.15)
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "inbox_desktop_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                await ev("document.querySelector('[data-inbox-id=\"inbox_input_obj\"] [data-inbox-submit]').click()")
                for _ in range(100):
                    if await ev("!document.querySelector('[data-inbox-id=\"inbox_input_obj\"][data-inbox-status=\"pending\"]')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("!document.querySelector('[data-inbox-id=\"inbox_input_obj\"][data-inbox-status=\"pending\"]')"), "object prompt did not resolve"

                # 4. Mobile 443x511 overflow check before cancelling the final prompt.
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                await asyncio.sleep(0.15)
                ov = await ev("document.documentElement.scrollWidth - window.innerWidth")
                assert ov == 0, f"mobile inbox drawer overflow: {ov}"
                if shot_dir:
                    shot = await call("Page.captureScreenshot", {"format": "png"})
                    open(os.path.join(shot_dir, "inbox_mobile_dark.png"), "wb").write(base64.b64decode(shot["data"]))

                # 5. Cancel remaining prompts, switch to Resolved tab -> verify 4 resolved cards.
                await ev("document.querySelector('[data-inbox-id=\"inbox_input_live\"] [data-inbox-cancel]')?.click()")
                await asyncio.sleep(0.15)
                await ev("document.querySelector('[data-inbox-id=\"inbox_input_cancel\"] [data-inbox-cancel]').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-inbox-card[data-inbox-status=\"pending\"]').length === 0"):
                        break
                    await asyncio.sleep(0.05)
                await ev("document.querySelector('[data-inbox-tab=\"resolved\"]').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-inbox-card').length === 4"):
                        break
                    await asyncio.sleep(0.05)

                # 6. Escape collapses Inbox drawer cleanly.
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
                await asyncio.sleep(0.25)
                assert not await ev("window.IMP_INBOX.isOpen()"), "Escape did not collapse Inbox drawer"

                assert not console_errs, f"console errors: {console_errs}"
                assert not page_errs, f"page errors: {page_errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP inbox_input test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        // Verify Store persisted all 3 final states cleanly after Chrome interactions.
        let n_enum = store.node_get("inbox_input_enum").unwrap().unwrap();
        assert_eq!(n_enum.body["status"], "responded");
        assert_eq!(n_enum.body["response"]["value"], "canary");
        let n_obj = store.node_get("inbox_input_obj").unwrap().unwrap();
        assert_eq!(n_obj.body["status"], "responded");
        assert_eq!(n_obj.body["response"]["value"]["owner"], "alice");
        assert_eq!(n_obj.body["response"]["parts"].as_array().unwrap().len(), 1);
        let n_cancel = store.node_get("inbox_input_cancel").unwrap().unwrap();
        assert_eq!(n_cancel.body["status"], "cancelled");
    }

    u.end().await;
}

#[tokio::test]
async fn http_unified_inbox_approvals_reviews_and_digests_round_trip() {
    let (u, _, store) = Ui::start_seeded(
        "unified_inbox_http",
        |store, _| {
            for op in [
                CommitOp::PutNode {
                    id: Some("inbox_input_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "agent:worker1".into(),
                    body: json!({
                        "kind": "input_request",
                        "inbox_kind": "input_request",
                        "blocked_kind": "input_request",
                        "request_id": "inbox_input_u1",
                        "agent": "worker1",
                        "prompt": "Pick target",
                        "status": "pending"
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_aod_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "blocked_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "worker1",
                        "tool": "run_shell",
                        "scope": "exec:cargo test",
                        "reason": "Verify crate",
                        "choices": ["allow_once", "allow_session", "amend", "deny"]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_aod_amend_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "blocked_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "worker1",
                        "tool": "run_shell",
                        "scope": "exec:cargo",
                        "target": "cargo clippy",
                        "reason": "Verify clippy",
                        "choices": ["allow_once", "allow_session", "amend", "deny"]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-review-u1".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker2".into(),
                    body: json!({
                        "title": "Review API polish",
                        "description": "Approve unified inbox changes",
                        "status": "in_review",
                        "owner": "worker2",
                        "reviewers": ["human"],
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-changes-u1".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker2".into(),
                    body: json!({
                        "title": "Review changes path",
                        "description": "Request changes regression",
                        "status": "in_review",
                        "owner": "worker2",
                        "reviewers": ["human"],
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_dig_u1".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "digest",
                        "inbox_kind": "digest",
                        "blocked_kind": "digest",
                        "agent": "cron",
                        "title": "Proactive Cron Digest",
                        "summary": "All nightly checks passed",
                        "source": "cron.tick",
                        "status": "pending"
                    }),
                },
            ] {
                store.commit(&[], &[op]).unwrap();
            }
        },
        |c| c,
    )
    .await;

    // 1. Unified GET /api/inbox returns all 4 categories with `by_kind` counts and `blocked_kind`.
    let list_res = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    assert_eq!(list_res.status, 200);
    let body: Value = serde_json::from_str(list_res.body()).unwrap();
    assert_eq!(body["pending_count"], 6);
    assert_eq!(body["by_kind"]["input_request"], 1);
    assert_eq!(body["by_kind"]["tool_access_request"], 2);
    assert_eq!(body["by_kind"]["review_request"], 2);
    assert_eq!(body["by_kind"]["digest"], 1);
    assert_eq!(body["items"].as_array().unwrap().len(), 6);

    // 2. Resolve tool_access_request (`allow_session` + `amend` with `amended_target`); double-respond -> 409.
    let aod_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"allow_session"}"#),
    )
    .await;
    assert_eq!(aod_res.status, 200);
    let aod_json: Value = serde_json::from_str(aod_res.body()).unwrap();
    assert_eq!(aod_json["item"]["kind"], "tool_access_request");
    assert_eq!(aod_json["item"]["blocked_kind"], "tool_access_request");
    assert_ne!(aod_json["item"]["status"], "pending");

    let amend_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_amend_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"amend","amended_target":"cargo test"}"#),
    )
    .await;
    assert_eq!(amend_res.status, 200);
    let grants = impromptu_services::tool_access::list_active_tool_grants(
        &store,
        Some("worker1"),
        impromptu_store::epoch_now_ms(),
    )
    .unwrap();
    assert!(
        grants.iter().any(|g| g.target.as_deref() == Some("cargo test")),
        "expected ToolGrant with amended_target='cargo test', got {grants:?}"
    );

    let aod_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_aod_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"decision":"deny"}"#),
    )
    .await;
    assert_eq!(aod_dup.status, 409);

    // 3. Approve + Request-Changes on in_review tasks; `changes` task remains visible in `status=resolved` with verdict & comment.
    let rev_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-review-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"approve","comment":"ship it"}"#),
    )
    .await;
    assert_eq!(rev_res.status, 200);
    let task_node = store.node_get("task-review-u1").unwrap().unwrap();
    assert_eq!(task_node.body["status"], "approved");

    let changes_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-changes-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"changes","comment":"needs test"}"#),
    )
    .await;
    assert_eq!(changes_res.status, 200);
    assert_eq!(store.node_get("task-changes-u1").unwrap().unwrap().body["status"], "in_progress");

    let resolved_list = raw_http(u.addr, "GET", "/api/inbox?status=resolved", &[], None).await;
    let resolved_json: Value = serde_json::from_str(resolved_list.body()).unwrap();
    let changes_item = resolved_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "task-changes-u1")
        .expect("changes-reviewed task must remain visible in resolved inbox");
    assert_eq!(changes_item["verdict"], "changes");
    assert_eq!(changes_item["comment"], "needs test");
    let rev_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/task-review-u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"verdict":"changes"}"#),
    )
    .await;
    assert_eq!(rev_dup.status, 409);

    // 4. Acknowledge proactive digest -> status becomes `resolved`; double-ack -> 409.
    let dig_res = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_dig_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"action":"acknowledge"}"#),
    )
    .await;
    assert_eq!(dig_res.status, 200);
    let dig_node = store.node_get("inbox_dig_u1").unwrap().unwrap();
    assert_eq!(dig_node.body["status"], "resolved");
    let dig_dup = raw_http(
        u.addr,
        "POST",
        "/api/inbox/inbox_dig_u1/respond",
        &[("content-type", "application/json")],
        Some(r#"{"action":"dismiss"}"#),
    )
    .await;
    assert_eq!(dig_dup.status, 409);

    // Only the unanswered input_request remains pending.
    let final_list = raw_http(u.addr, "GET", "/api/inbox?status=pending", &[], None).await;
    let final_json: Value = serde_json::from_str(final_list.body()).unwrap();
    assert_eq!(final_json["pending_count"], 1);
    assert_eq!(final_json["by_kind"]["input_request"], 1);
    assert_eq!(final_json["by_kind"]["tool_access_request"], 0);
    assert_eq!(final_json["by_kind"]["review_request"], 0);
    assert_eq!(final_json["by_kind"]["digest"], 0);

    u.end().await;
}

#[tokio::test]
async fn chrome_cdp_unified_inbox_filters_review_digest_and_blocked_kind_prompt() {
    let (u, _, store) = Ui::start_seeded(
        "cdp_unified_inbox",
        |store, _| {
            for op in [
                CommitOp::PutNode {
                    id: Some("inbox_aod_cdp".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "tool_access_request",
                        "inbox_kind": "tool_access_request",
                        "blocked_kind": "tool_access_request",
                        "status": "pending",
                        "principal": "worker1",
                        "tool": "run_shell",
                        "scope": "exec:ls",
                        "reason": "Inspect workspace",
                        "choices": ["allow_once", "allow_session", "amend", "deny"]
                    }),
                },
                CommitOp::PutNode {
                    id: Some("task-rev-cdp".into()),
                    tags: vec!["task".into()],
                    owner: "agent:worker2".into(),
                    body: json!({
                        "title": "Verify unified inbox CDP",
                        "description": "Review request in unified inbox",
                        "status": "in_review",
                        "owner": "worker2",
                        "reviewers": ["human"],
                        "required_approvals": 1
                    }),
                },
                CommitOp::PutNode {
                    id: Some("inbox_dig_cdp".into()),
                    tags: vec!["inbox".into()],
                    owner: "human:owner".into(),
                    body: json!({
                        "kind": "digest",
                        "inbox_kind": "digest",
                        "blocked_kind": "digest",
                        "agent": "cron",
                        "title": "Hourly Summary",
                        "summary": "Zero regressions detected",
                        "source": "cron.tick",
                        "status": "pending"
                    }),
                },
            ] {
                store.commit(&[], &[op]).unwrap();
            }
        },
        |c| c,
    )
    .await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

url = sys.argv[1]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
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
                    if await ev("Boolean(window.IMP_INBOX && document.getElementById('inboxToggleBtn'))"):
                        break
                    await asyncio.sleep(0.05)

                # Load inbox module via `#inboxToggleBtn`, close it, then test `imp:ui-prompt` blockedKind routing!
                await ev("document.getElementById('inboxToggleBtn').click()")
                for _ in range(100):
                    if await ev("window.IMP_INBOX.isOpen() && document.querySelectorAll('[data-inbox-filter]').length >= 5"):
                        break
                    await asyncio.sleep(0.05)
                await ev("window.IMP_INBOX.close()")
                await asyncio.sleep(0.25)

                # 1. Dispatch `imp:ui-prompt` with blockedKind -> opens unified Inbox filtered to Approvals!
                await ev("window.dispatchEvent(new CustomEvent('imp:ui-prompt', { detail: { blockedKind: 'tool_access_request', prompt: 'Allow shell access' } }))")
                for _ in range(100):
                    if await ev("window.IMP_INBOX.isOpen() && document.querySelectorAll('[data-inbox-id=\"inbox_aod_cdp\"]').length === 1"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-inbox-filter=\"tool_access_request\"]')?.classList.contains('is-active')"), "expected Approvals filter active"
                assert await ev("document.querySelectorAll('.w-inbox-card').length === 1"), "expected only tool_access_request under Approvals filter"

                # 2. Switch to All -> all 3 cards (approval, review, digest) visible.
                await ev("document.querySelector('[data-inbox-filter=\"all\"]').click()")
                for _ in range(50):
                    if await ev("document.querySelectorAll('.w-inbox-card').length === 3"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelectorAll('.w-inbox-card').length === 3"), "expected 3 unified cards"

                # 3. Approve review card + Acknowledge digest card + Allow Once approval card via UI.
                await ev("""(() => {
                    const card = document.querySelector('[data-inbox-id="task-rev-cdp"]');
                    card.querySelector('[data-inbox-review-comment]').value = 'looks solid';
                    card.querySelector('[data-inbox-review-verdict="approve"]').click();
                })()""")
                for _ in range(100):
                    if await ev("!document.querySelector('[data-inbox-id=\"task-rev-cdp\"]')"):
                        break
                    await asyncio.sleep(0.05)

                await ev("document.querySelector('[data-inbox-id=\"inbox_dig_cdp\"] [data-inbox-digest-action=\"acknowledge\"]').click()")
                for _ in range(100):
                    if await ev("!document.querySelector('[data-inbox-id=\"inbox_dig_cdp\"]')"):
                        break
                    await asyncio.sleep(0.05)

                await ev("document.querySelector('[data-inbox-id=\"inbox_aod_cdp\"] [data-inbox-aod-decision=\"allow_once\"]').click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-inbox-card').length === 0"):
                        break
                    await asyncio.sleep(0.05)

                # 4. Switch to Resolved tab -> verify tab-scoped counts (not pending 0 counts) & review verdict/comment shown.
                await ev("Array.from(document.querySelectorAll('.w-inbox-tab')).find(b => b.textContent.includes('Resolved')).click()")
                for _ in range(100):
                    if await ev("document.querySelectorAll('.w-inbox-card').length === 3"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-inbox-filter=\"all\"]')?.textContent.includes('All (3)')"), "expected Resolved tab All (3) count"
                assert await ev("document.querySelector('[data-inbox-id=\"task-rev-cdp\"] .w-inbox-answer-pre')?.textContent.includes('looks solid')"), "expected review verdict/comment in Resolved view"

                # 5. Custom blockedKind renders active clearable chip, and plain open() resets it back to All.
                await ev("window.dispatchEvent(new CustomEvent('imp:ui-prompt', { detail: { blockedKind: 'one_way_gate', prompt: 'Gate confirmation' } }))")
                for _ in range(50):
                    if await ev("document.querySelector('[data-inbox-filter-custom=\"one_way_gate\"]')?.classList.contains('is-active')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("document.querySelector('[data-inbox-filter-custom=\"one_way_gate\"]')?.textContent.includes('blocked:one_way_gate')"), "expected custom blockedKind chip"
                await ev("window.IMP_INBOX.open()")
                for _ in range(50):
                    if await ev("document.querySelector('[data-inbox-filter=\"all\"]')?.classList.contains('is-active')"):
                        break
                    await asyncio.sleep(0.05)
                assert await ev("!document.querySelector('[data-inbox-filter-custom]')"), "expected plain open() to clear custom blockedKind chip"

                assert not console_errs, f"console errors: {console_errs}"
                assert not page_errs, f"page errors: {page_errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let url = format!("http://{}/", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&url]).await {
        assert!(
            out.status.success(),
            "Chrome CDP unified_inbox test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(store.node_get("task-rev-cdp").unwrap().unwrap().body["status"], "approved");
        assert_eq!(store.node_get("inbox_dig_cdp").unwrap().unwrap().body["status"], "resolved");
        assert_ne!(store.node_get("inbox_aod_cdp").unwrap().unwrap().body["status"], "pending");
    }

    u.end().await;
}
