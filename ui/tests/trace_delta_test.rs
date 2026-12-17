use crate::common::*;

#[tokio::test] // allow_core_test
async fn trace_delta_sse_streams_turn_deltas_handles_late_db_and_filters_agent() {
    let u = Ui::start_cfg("trace_delta_late.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    // 1. Connect before traces.db exists; late creation and appends must still emit seq >= 1.
    let mut sse_all = SseConn::ready(u.addr).await.unwrap();
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-a", 1, 0, "turn.start", json!({"text": "run check"})).unwrap();
    tdb.append("worker-a", 1, 1, "model.thought", json!({"text": "thinking "})).unwrap();
    tdb.append("worker-a", 1, 1, "model.chunk", json!({"text": "hello "})).unwrap();
    tdb.append("worker-a", 1, 1, "model.chunk", json!({"text": "world"})).unwrap();
    tdb.append(
        "worker-a",
        1,
        1,
        "tool.call",
        json!({"name": "read_file", "args": {"path": "a.rs"}}),
    )
    .unwrap();
    tdb.append("worker-a", 1, 1, "tool.done", json!({"name": "read_file", "ok": true, "ms": 3}))
        .unwrap();
    tdb.append("worker-b", 1, 1, "model.chunk", json!({"text": "other-agent-msg"})).unwrap();
    tdb.append("worker-a", 1, 1, "turn.done", json!({"status": "completed"})).unwrap();

    let buf = sse_all
        .until(
            3,
            |b| b.contains("event: trace_delta") && b.contains("\"kind\":\"turn.done\""),
            "late_trace_delta",
        )
        .await;
    for needle in [
        "\"agent_id\":\"worker-a\"",
        "\"kind\":\"turn.start\"",
        "\"kind\":\"model.thought\"",
        "\"kind\":\"model.chunk\"",
        "\"text\":\"hello \"",
        "\"text\":\"world\"",
        "\"kind\":\"tool.call\"",
        "\"kind\":\"tool.done\"",
        "\"agent_id\":\"worker-b\"",
        "\"text\":\"other-agent-msg\"",
    ] {
        assert!(buf.contains(needle), "missing `{needle}` in SSE:\n{buf}");
    }

    // 2. ?agent=<id> validates identifier and filters out pre-existing rows + other agents.
    assert_eq!(u.http("GET", "/api/events?agent=bad/id", &[], None).await.status, 400);
    let mut sse_a = SseConn::connect(u.addr, "/api/events?agent=worker-a").await.unwrap();
    sse_a.until(2, |b| b.contains("event: ready"), "agent_ready").await;
    assert!(
        !sse_a.buf.contains("other-agent-msg") && !sse_a.buf.contains("\"kind\":\"turn.start\"")
    );

    tdb.append("worker-b", 2, 1, "model.chunk", json!({"text": "hidden-from-a"})).unwrap();
    tdb.append("worker-a", 2, 1, "model.chunk", json!({"text": "visible-to-a"})).unwrap();
    let buf_a = sse_a.until(3, |b| b.contains("visible-to-a"), "filtered_trace_delta").await;
    assert!(!buf_a.contains("hidden-from-a"), "unexpected other-agent leak:\n{buf_a}");

    // 3. Embedded runtime.js + tape widget.js wire trace_delta incremental DOM + auto-scroll.
    let wjs = u.http("GET", "/widgets.js", &[], None).await;
    assert_eq!(wjs.status, 200);
    check_html(
        wjs.body(),
        "addEventListener('trace_delta' ;; TMUX_TRACE_DELTA ;; TMUX_TRACE_RESET ;; w-traj-turn ;; w-traj-thought ;; w-traj-chunk ;; isNearBottom ;; applyDeltaToMounted",
        "",
    );

    drop(sse_a);
    drop(sse_all);
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn trace_delta_sse_enforces_allow_remote_auth() {
    let tok = "td-remote-secret-tok";
    let u = Ui::start_cfg("trace_delta_auth.db", |mut c| {
        c.poll_ms = 20;
        c.allow_remote = true;
        with_tape_plugin(c.with_auth_token(tok))
    })
    .await;

    assert_eq!(u.http("GET", "/api/events", &[], None).await.status, 401);
    assert_eq!(
        u.http("GET", "/api/events", &[("Authorization", "Bearer wrong")], None).await.status,
        401
    );

    let auth_hdr = format!("Bearer {tok}");
    let mut sse = SseConn::connect_with_headers(
        u.addr,
        "/api/events",
        &[("Authorization", auth_hdr.as_str())],
    )
    .await
    .unwrap();
    sse.until(2, |b| b.contains("event: ready"), "auth_ready").await;

    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append("worker-auth", 1, 1, "model.thought", json!({"text": "sec thought"})).unwrap();
    tdb.append("worker-auth", 1, 1, "model.chunk", json!({"text": "sec chunk"})).unwrap();
    tdb.append("worker-auth", 1, 1, "tool.call", json!({"name": "grep", "args": {"pattern": "x"}}))
        .unwrap();

    let buf = sse
        .until(
            3,
            |b| {
                b.contains("sec thought")
                    && b.contains("sec chunk")
                    && b.contains("\"kind\":\"tool.call\"")
            },
            "auth_trace_delta",
        )
        .await;
    assert!(buf.contains("event: trace_delta") && buf.contains("\"agent_id\":\"worker-auth\""));

    drop(sse);
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn api_state_reads_usage_table_without_scanning_traces_db() {
    let u = Ui::start_cfg("usage_without_trace_scan.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    let now_ms = impromptu_store::epoch_now_ms();
    impromptu_telemetry::ensure_usage_tables(&u.store).unwrap();
    impromptu_telemetry::append_usage_record(
        &u.store,
        &impromptu_store::human_caller(),
        impromptu_telemetry::UsageRecord {
            id: "u-state-1".into(),
            ts_ms: now_ms - 5_000,
            agent_id: "worker-cache".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:3p-units-daily".into(),
            model: "model-pro-high".into(),
            requests: 1,
            tokens_in: 1000,
            tokens_out: 50,
            latency_ms: Some(40),
            source: "live".into(),
            ..Default::default()
        },
    )
    .unwrap();

    let r1 = u.http("GET", "/api/state", &[], None).await;
    assert_eq!(r1.status, 200);
    let j1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(j1["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    // Appending un-backfilled rows to traces.db must NOT affect /api/state or /api/models.
    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append(
        "worker-cache",
        1,
        1,
        "step.done",
        json!({"model": "model-pro-high", "tokens_in": 99_999, "tokens_out": 500, "ms": 40}),
    )
    .unwrap();

    let r2 = u.http("GET", "/api/state", &[], None).await;
    assert_eq!(r2.status, 200);
    let j2: Value = serde_json::from_str(r2.body()).unwrap();
    assert_eq!(j2["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    let m2 = u.http("GET", "/api/models", &[], None).await;
    assert_eq!(m2.status, 200);
    let mj2: Value = serde_json::from_str(m2.body()).unwrap();
    assert_eq!(mj2["usage_summary"]["tokens_in"].as_u64(), Some(1000));

    // Appending a new silent UsageRecord immediately updates /api/usage/history and refreshes
    // /api/state totals via single-flight SWR without blocking /api/state or scanning traces.db.
    impromptu_telemetry::append_usage_record(
        &u.store,
        &impromptu_store::human_caller(),
        impromptu_telemetry::UsageRecord {
            id: "u-state-2".into(),
            ts_ms: now_ms - 1_000,
            agent_id: "worker-cache".into(),
            provider: "cloud_a".into(),
            endpoint: "cloud_a:prod".into(),
            bucket_key: "cloud_a:prod:3p-units-daily".into(),
            model: "model-pro-high".into(),
            requests: 1,
            tokens_in: 2500,
            tokens_out: 75,
            latency_ms: Some(60),
            source: "live".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let h3 = u.http("GET", "/api/usage/history?window=24h", &[], None).await;
    assert_eq!(h3.status, 200);
    let hj3: Value = serde_json::from_str(h3.body()).unwrap();
    assert_eq!(hj3["usage_summary"]["tokens_in"].as_u64(), Some(3500));

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut last_tokens_in = None;
    while tokio::time::Instant::now() < deadline {
        let r3 = u.http("GET", "/api/state", &[], None).await;
        assert_eq!(r3.status, 200);
        let j3: Value = serde_json::from_str(r3.body()).unwrap();
        last_tokens_in = j3["usage_summary"]["tokens_in"].as_u64();
        assert!(
            matches!(last_tokens_in, Some(1000 | 3500)),
            "unexpected /api/state tokens_in (must not scan traces.db): {last_tokens_in:?}"
        );
        if last_tokens_in == Some(3500) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(last_tokens_in, Some(3500));

    u.end().await;
}

#[tokio::test]
async fn tool_ui_renderer_inheritance_renders_trajectory_cards_cdp() {
    if !require_chrome_or_skip("trace_delta_test") {
        return;
    }

    let u = Ui::start_cfg("tool_ui_inheritance_cdp.db", |mut c| {
        c.poll_ms = 20;
        with_tape_plugin(c)
    })
    .await;

    let tdb =
        impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
    tdb.append(
        "worker-ui",
        1,
        1,
        "tool.call",
        json!({
            "id": "c-bash",
            "name": "safe_bash",
            "args": { "command": "cargo test -p impromptu_core" },
            "ui_renderer": "bash",
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        1,
        1,
        "tool.done",
        json!({
            "id": "c-bash",
            "name": "safe_bash",
            "ok": true,
            "ms": 18,
            "output": "test result: ok.",
            "ui_renderer": "bash",
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        1,
        2,
        "tool.call",
        json!({
            "id": "c-mcp",
            "name": "mcp__github__read_file",
            "args": { "file_path": "README.md", "offset": 1, "limit": 20 },
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        1,
        3,
        "tool.call",
        json!({
            "id": "c-deploy",
            "name": "deploy_bash",
            "args": { "script": "deploy.sh" },
            "ui_renderer": "bash",
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        1,
        4,
        "tool.call",
        json!({
            "id": "c-custom",
            "name": "custom_widget_ping",
            "args": { "ping": true },
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        2,
        0,
        "turn.start",
        json!({
            "text": "<system-reminder>\n{\"type\":\"STORE_EVENT\",\"seq\":2133414,\"kind\":\"source.inbound\",\"author\":\"human:owner\",\"target\":\"chat\",\"store\":\"default\",\"node_id\":\"node-1797357060846-8\",\"preview\":\"{\\\"text\\\":\\\"`task-fb-node-1797356100172-60` is queued.\\\\n\\\\nDetails here.\\\"}\"}\n</system-reminder>"
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        2,
        1,
        "tool.call",
        json!({
            "id": "c-node-get",
            "name": "node_get",
            "args": { "id": "node-1797357060846-8" },
        }),
    )
    .unwrap();
    tdb.append(
        "worker-ui",
        2,
        1,
        "tool.done",
        json!({
            "id": "c-node-get",
            "name": "node_get",
            "ok": true,
            "ms": 2,
            "output": "{\"id\":\"node-1797357060846-8\",\"body\":{\"text\":\"line1\\n\\nline2\"}}",
        }),
    )
    .unwrap();

    let base_url = format!("http://{}", u.addr);
    let script = r#"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
chrome_bin = os.environ.get('CHROME_BIN', 'google-chrome')
tmp_base = os.environ.get('TEST_TMPDIR') or os.environ.get('SWARM_TMP_ROOT') or f'/tmp/swarm-{os.getuid()}'
os.makedirs(tmp_base, exist_ok=True)
chrome_profile = tempfile.mkdtemp(prefix='tool_ui_cdp_', dir=tmp_base)
p = None
try:
    with open('/dev/null', 'wb') as dn:
        p = subprocess.Popen(
            [
                chrome_bin,
                '--headless=new',
                '--no-sandbox',
                '--disable-gpu',
                f'--user-data-dir={chrome_profile}',
                '--remote-debugging-port=0',
                'about:blank',
            ],
            stdout=dn, stderr=subprocess.PIPE, text=True,
        )
        ws_url = None
        deadline = time.monotonic() + 15
        while True:
            line = p.stderr.readline()
            if 'DevTools listening on ' in line:
                ws_url = line.strip().split('DevTools listening on ', 1)[1]
                break
            if p.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError('chrome did not start')

        async def run():
            base = ws_url.replace('ws://', 'http://').split('/devtools/')[0]
            pages = json.loads(urllib.request.urlopen(f'{base}/json').read())
            page_ws = next(x['webSocketDebuggerUrl'] for x in pages if x.get('type') == 'page')
            async with websockets.connect(page_ws, max_size=2**24) as ws:
                cid = 0
                errs = []
                async def call(m, params=None):
                    nonlocal cid
                    cid += 1
                    my = cid
                    await ws.send(json.dumps({'id': my, 'method': m, 'params': params or {}}))
                    while True:
                        raw = await ws.recv()
                        msg = json.loads(raw)
                        if msg.get('method') == 'Runtime.exceptionThrown':
                            errs.append(msg.get('params'))
                        if msg.get('id') == my:
                            if 'error' in msg:
                                raise RuntimeError(msg['error'])
                            return msg.get('result', {})

                async def ev(expr):
                    res = await call('Runtime.evaluate', {'expression': expr, 'returnByValue': True, 'awaitPromise': True})
                    return res.get('result', {}).get('value')

                await call('Runtime.enable')
                await call('Page.enable')
                await call('Page.navigate', {'url': f'{base_url}/'})
                for _ in range(100):
                    if await ev("Boolean(window.IMP && window.IMP_COMPONENTS && typeof window.IMP_MOUNT_TRAJECTORY_FEED === 'function')"):
                        break
                    await asyncio.sleep(0.05)

                mounted = await ev("""(() => {
                    try {
                        const host = document.createElement('div');
                        host.id = 'test-traj-host';
                        const feedEl = document.createElement('div');
                        host.appendChild(feedEl);
                        document.body.appendChild(host);
                        window.IMP_MOUNT_TRAJECTORY_FEED({ host, feedEl, agentId: 'worker-ui' });
                        return { ok: true };
                    } catch (e) {
                        return { ok: false, err: String(e), imp: Boolean(window.IMP), c: Boolean(window.IMP_COMPONENTS), mount: typeof window.IMP_MOUNT_TRAJECTORY_FEED };
                    }
                })()""")
                assert mounted and mounted.get('ok'), f'mount failed: {mounted} errs={errs}'

                snapshot = None
                for _ in range(80):
                    snapshot = await ev("""(() => {
                        const root = document.getElementById('test-traj-host');
                        const items = Array.from(root?.querySelectorAll('imp-row') || []);
                        if (items.length < 8) return null;
                        return items.map(el => ({
                            renderer: el.getAttribute('data-tool-renderer'),
                            inherits: el.getAttribute('data-tool-inherits'),
                            text: el.innerText,
                            hasRawCode: Boolean(el.querySelector('code[data-raw-code="1"]')),
                            subText: el.querySelector('.imp-row-sub')?.textContent || '',
                        }));
                    })()""")
                    if snapshot:
                        break
                    await asyncio.sleep(0.05)

                assert snapshot is not None, f'Trajectory rows did not render: {snapshot}'
                bash_call = next((x for x in snapshot if x['renderer'] == 'bash' and '$ cargo test -p impromptu_core' in x['text']), None)
                assert bash_call is not None and bash_call['inherits'] == 'bash', snapshot
                assert 'inherits bash' in bash_call['text'].lower(), bash_call

                bash_done = next((x for x in snapshot if x['renderer'] == 'bash' and 'test result: ok.' in x['text']), None)
                assert bash_done is not None and bash_done['inherits'] == 'bash', snapshot

                mcp_read = next((x for x in snapshot if x['renderer'] == 'read_file' and 'README.md (L1+20)' in x['text']), None)
                assert mcp_read is not None and mcp_read['inherits'] == 'read_file', snapshot

                deploy_custom = next((x for x in snapshot if 'deploy_bash' in x['text']), None)
                assert deploy_custom is not None and deploy_custom['renderer'] == 'bash' and 'deploy.sh' in deploy_custom['text'], deploy_custom

                custom_row = next((x for x in snapshot if 'custom_widget_ping' in x['text']), None)
                assert custom_row is not None and custom_row['renderer'] is None, custom_row

                turn_start_row = next((x for x in snapshot if 'turn.start' in x['text'] and 'source.inbound' in x['text']), None)
                assert turn_start_row is not None, snapshot
                assert '<system-reminder>' not in turn_start_row['subText'] and '\\\\n\\\\n' not in turn_start_row['subText'], turn_start_row
                assert 'human:owner → chat' in turn_start_row['subText'] and turn_start_row['hasRawCode'], turn_start_row

                node_get_rows = [x for x in snapshot if 'node_get' in x['text']]
                assert len(node_get_rows) == 2 and all(x['hasRawCode'] and x['subText'] == '' for x in node_get_rows), node_get_rows
                assert len(errs) == 0, f'Unexpected JS errors: {errs}'

        asyncio.run(run())
finally:
    if p is not None:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
            p.wait()
    shutil.rmtree(chrome_profile, ignore_errors=True)
"#;

    if let Some(out) = run_cdp_python_script(script, &[&base_url]).await {
        assert!(
            out.status.success(),
            "tool_ui_renderer_inheritance_renders_trajectory_cards_cdp failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }
    u.end().await;
}
