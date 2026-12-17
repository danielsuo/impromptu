//! Unit, hook-propagation, and Chrome CDP E2E tests for `W['model-agents']`
//! (`model_detail_widget.ts`) and `PR-3` removal of standalone `model-detail` / `model-usage`.

mod common;

use common::*;
use impromptu_models::{
    append_quota_sample, ensure_model_tables, model_from_json, upsert_models_for_provider,
    upsert_quota_bucket, QuotaBucket, QuotaSample,
};
use impromptu_store::{Caller, Store};
use impromptu_telemetry::{append_usage_batch, ensure_usage_tables, UsageRecord};
use impromptu_tmux::TmuxEngine;
use impromptu_ui::{ServerConfig, MODELS_WIDGET_JS};
use serde_json::Value;
use std::path::Path;

fn seed_model_agents_store(store: &Store, _db: &Path, now_ms: i64) {
    ensure_model_tables(store).unwrap();
    ensure_usage_tables(store).unwrap();
    let caller = Caller::new("model-agents-test");

    upsert_agent(
        store,
        "agent_a",
        "worker",
        Some("task-1"),
        Some(json!({"model": "model-beta-high"})),
        Some(json!({"runtime_model": "model-beta-high"})),
    );
    upsert_agent(
        store,
        "agent_b",
        "worker",
        None,
        Some(json!({"model": "provider-b-unlimited"})),
        None,
    );

    for (bkey, prov, surf, bid, dname, scope, no_lim, rem) in [
        ("provider-a:prod:g4", "provider-a", "provider-a:prod", "g4", "Provider A Prod", "shared", false, Some(0.81)),
        ("provider-b:internal", "provider-b", "provider-b", "internal", "Provider B Unmetered", "shared", true, None),
    ] {
        upsert_quota_bucket(
            store,
            &caller,
            QuotaBucket {
                bucket_key: bkey.into(),
                provider: prov.into(),
                surface: surf.into(),
                rollup_group: None,
                bucket_id: bid.into(),
                display_name: dname.into(),
                sharing_scope: scope.into(),
                capacity: (!no_lim).then_some(100_000.0),
                capacity_unit: (!no_lim).then(|| "units".into()),
                window: Some("20h".into()),
                no_limit: no_lim,
                remaining_fraction: rem,
                remaining_units_est: rem.map(|f| f * 100_000.0),
                reset_time_ms: (!no_lim).then_some(now_ms + 3_600_000),
                burn_pct_per_hr: (!no_lim).then_some(4.5),
                delta_pct: Some(-1.2),
                meta: json!({}),
                updated_ms: now_ms,
            },
        )
        .unwrap();
        if let Some(f) = rem {
            append_quota_sample(
                store,
                &caller,
                QuotaSample {
                    id: format!("{bkey}:{now_ms}"),
                    bucket_key: bkey.into(),
                    ts_ms: now_ms,
                    remaining_fraction: Some(f),
                    tokens_in: 1200,
                    tokens_cached: 400,
                    tokens_out: 300,
                    tokens_thought: 50,
                    requests: 4,
                    errors_429: 0,
                    latency_p50_ms: Some(110.0),
                },
                now_ms,
            )
            .unwrap();
        }
    }

    let m_a = model_from_json(&json!({
        "id": "model-beta-high",
        "display_name": "Model Beta High",
        "provider": "provider-a",
        "surface": "provider-a:prod",
        "bucket_id": "g4",
        "status": "live",
        "available": true,
        "context_window": 1_000_000,
        "max_output_tokens": 65_536,
        "meta": {
            "bucket_key": "provider-a:prod:g4",
            "in_config": true,
        }
    }))
    .unwrap();

    let m_b = model_from_json(&json!({
        "id": "provider-b-unlimited",
        "display_name": "Provider B Unlimited",
        "provider": "provider-b",
        "surface": "provider-b",
        "bucket_id": "internal",
        "status": "live",
        "available": true,
        "no_limit": true,
        "meta": {
            "bucket_key": "provider-b:internal",
            "in_config": true,
        }
    }))
    .unwrap();

    upsert_models_for_provider(store, &caller, "provider-a", &[m_a], now_ms).unwrap();
    upsert_models_for_provider(store, &caller, "provider-b", &[m_b], now_ms).unwrap();

    append_usage_batch(
        store,
        &caller,
        &[UsageRecord {
            id: "u1".into(),
            ts_ms: now_ms - 120_000,
            agent_id: "agent_a".into(),
            provider: "provider-a".into(),
            endpoint: "provider-a:prod".into(),
            bucket_key: "provider-a:prod:g4".into(),
            model: "model-beta-high".into(),
            requests: 5,
            tokens_in: 4000,
            tokens_cached: 1000,
            tokens_out: 800,
            tokens_thought: 200,
            latency_ms: Some(105),
            source: "live".into(),
            ..Default::default()
        }],
    )
    .unwrap();
}

#[test]
fn model_detail_widget_bundle_and_layout_contracts() {
    assert!(
        MODELS_WIDGET_JS.contains("kind: 'model-agents'"),
        "MODELS_WIDGET_JS must register model-agents"
    );
    assert!(
        MODELS_WIDGET_JS.contains("/api/agents/bulk"),
        "MODELS_WIDGET_JS must support /api/agents/bulk switching"
    );
    assert!(
        MODELS_WIDGET_JS.contains("createStateCard"),
        "MODELS_WIDGET_JS must use @imp/components createStateCard"
    );
    for forbidden in [
        "kind: 'model-detail'",
        "kind: 'model-usage'",
        "__IMP_MODEL_DETAIL",
        "openModelDetail",
        "'This Model'",
        "'Active Agents Only'",
        "'All Account Pools'",
    ] {
        assert!(
            !MODELS_WIDGET_JS.contains(forbidden),
            "MODELS_WIDGET_JS must not contain deleted PR-3 artifact `{forbidden}`"
        );
    }

    let eng = TmuxEngine::from_script(include_str!("../layouts/models.tmux")).unwrap();
    let win = &eng.state().sessions[0].windows[0];
    assert_eq!(win.name, "Models");
    let panes = win.root.panes();
    assert_eq!(panes.len(), 1, "models.tmux should focus strictly on single-pane `models`: {panes:?}");
    assert_eq!(panes[0].kind, "models");
    assert_eq!(win.active_pane, panes[0].id);
}

#[tokio::test]
async fn model_detail_pane_select_and_split_propagate_model_id() {
    let (u, _, _) = Ui::start_seeded(
        "model_agents_hooks.db",
        |store, db| seed_model_agents_store(store, db, store.now_ms()),
        |c: ServerConfig| c,
    )
    .await;

    let act = u
        .req("POST", "/api/windows/activate", Some(r#"{"id":"preset:models"}"#), 200)
        .await;
    assert_eq!(act["ok"], true);

    // Split a model-agents pane from p1, then emit pane.select with model_id.
    let sp0 = u
        .req(
            "POST",
            "/tmux/api/cmd",
            Some(r#"{"cmd":"split-window","target":"p1","dir":"horizontal","ratio":0.5,"pane_kind":"model-agents","pane_title":"Agents"}"#),
            200,
        )
        .await;
    assert_eq!(sp0["ok"], true);

    let ev_res = u
        .req(
            "POST",
            "/tmux/api/event",
            Some(r#"{"kind":"pane.select","payload":{"model_id":"model-beta-high"}}"#),
            200,
        )
        .await;
    assert_eq!(ev_res["ok"], true);

    let st = u.req("GET", "/tmux/api/state", None, 200).await;
    let mut found_spec = None;
    let mut agents_pane_id = String::new();
    for sess in st["state"]["sessions"].as_array().unwrap() {
        for win in sess["windows"].as_array().unwrap() {
            let mut stack = vec![&win["root"]];
            while let Some(node) = stack.pop() {
                if node.get("kind").and_then(|v| v.as_str()) == Some("model-agents") {
                    agents_pane_id = node["id"].as_str().unwrap().to_string();
                    found_spec = node["spec"]["model_id"].as_str().map(str::to_string);
                }
                if let Some(a) = node.get("a") {
                    stack.push(a);
                }
                if let Some(b) = node.get("b") {
                    stack.push(b);
                }
            }
        }
    }
    assert_eq!(found_spec.as_deref(), Some("model-beta-high"));

    let has_sel_changed = ev_res["events"].as_array().unwrap().iter().any(|e| {
        e["kind"] == "selection.changed" && e["payload"]["model_id"] == "model-beta-high"
    });
    assert!(has_sel_changed, "expected selection.changed with model_id in {ev_res:?}");

    let split_body = json!({
        "cmd": "split-window",
        "target": agents_pane_id,
        "dir": "vertical",
        "ratio": 0.5,
        "pane_kind": "model-agents",
        "pane_title": "Agents 2"
    });
    let sp_res = u.req("POST", "/tmux/api/cmd", Some(&split_body.to_string()), 200).await;
    assert_eq!(sp_res["ok"], true);

    let st2 = u.req("GET", "/tmux/api/state", None, 200).await;
    let mut agents_specs: Vec<Value> = Vec::new();
    for sess in st2["state"]["sessions"].as_array().unwrap() {
        for win in sess["windows"].as_array().unwrap() {
            let mut stack = vec![&win["root"]];
            while let Some(node) = stack.pop() {
                if node.get("kind").and_then(|v| v.as_str()) == Some("model-agents") {
                    agents_specs.push(node["spec"]["model_id"].clone());
                }
                if let Some(a) = node.get("a") {
                    stack.push(a);
                }
                if let Some(b) = node.get("b") {
                    stack.push(b);
                }
            }
        }
    }
    assert_eq!(agents_specs.len(), 2);
    assert!(agents_specs.iter().all(|v| v == "model-beta-high"), "{agents_specs:?}");

    u.end().await;
}

#[tokio::test]
async fn model_agents_popup_and_bulk_switch_cdp() {
    let (u, _, _) = Ui::start_seeded(
        "model_agents_cdp.db",
        |store, db| seed_model_agents_store(store, db, store.now_ms()),
        |mut cfg: ServerConfig| {
            cfg.poll_ms = 25;
            cfg
        },
    )
    .await;

    let url = format!("http://{}/", u.addr);
    let script = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
tmp_root = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1440,900", f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )
    ws_url = None
    try:
        for _ in range(40):
            time.sleep(0.15)
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                page = next(t for t in targets if t.get("type") == "page" and t.get("url", "").startswith("http"))
                ws_url = page["webSocketDebuggerUrl"]
                break
            except Exception:
                pass
        assert ws_url, "Chrome DevToolsActivePort not ready"

        async def run():
            async with websockets.connect(ws_url, max_size=8_000_000) as ws:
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
                            errs.append(str(msg["params"]))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {})

                async def ev(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in r, r
                    return r.get("result", {}).get("value")

                async def wait_for(expr, msg, timeout=6.0):
                    end = time.monotonic() + timeout
                    last = None
                    while time.monotonic() < end:
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.12)
                    diag = await ev("({ row: document.querySelector('[data-mdet-agent-row=\"agent_b\"]')?.innerHTML, toast: document.querySelector('.tmux-toast')?.textContent, apply: document.querySelector('[data-mdet-apply=\"1\"]')?.innerHTML, ag: window.IMP?.state?.()?.agents?.find(a => a.id === 'agent_b') })")
                    raise AssertionError(f"{msg} (last={last!r}, diag={diag!r})")

                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await wait_for("Boolean(window.IMP?.api && window.__IMP_MODELS_DATA && document.querySelector('.w-win-tab'))", "UI did not boot")

                # Switch to Models window -> strictly single `models` pane (zero model-detail / model-usage).
                await ev("Array.from(document.querySelectorAll('.w-win-tab')).find(b => (b.textContent || '').includes('Models'))?.click()")
                kinds = await wait_for(
                    """(() => {
                        const ps = Array.from(document.querySelectorAll('#stage .pane[data-pane-kind]')).map(p => p.dataset.paneKind);
                        return ps.includes('models') && document.querySelector('.mobs-table tbody .mobs-model-row') ? ps : null;
                    })()""",
                    "Models window did not mount",
                )
                assert kinds == ["models"], f"Expected focused single-pane Models window, got {kinds}"
                assert await ev("Boolean(window.TMUX_WIDGETS['model-detail'] || window.TMUX_WIDGETS['model-usage'])") is False

                # Open model-agents popup, switch model select, and bulk switch agent_b -> model-beta-high.
                await ev("void window.__IMP_MODELS_DATA.openModelAgents('provider-b-unlimited')")
                await wait_for(
                    "document.querySelector('[data-widget=\"model-agents\"]')?.getAttribute('data-mdet-model') === 'provider-b-unlimited'",
                    "model-agents popup did not open on provider-b-unlimited",
                )
                await ev("""(() => {
                    const sel = document.querySelector('[data-widget="model-agents"] .mdet-select');
                    sel.value = 'model-beta-high';
                    sel.dispatchEvent(new Event('change', { bubbles: true }));
                })()""")
                await wait_for(
                    "document.querySelector('[data-widget=\"model-agents\"]')?.getAttribute('data-mdet-model') === 'model-beta-high'",
                    "model-agents select change did not update target model",
                )
                await ev("document.querySelector('[data-mdet-agent-check=\"agent_b\"]')?.click()")
                await wait_for(
                    "document.querySelector('[data-mdet-apply=\"1\"] button')?.disabled === false",
                    "apply button did not enable after checking agent_b",
                )
                await ev("document.querySelector('[data-mdet-apply=\"1\"] button, [data-mdet-apply=\"1\"]')?.click()")
                await wait_for(
                    "(() => { const row = document.querySelector('[data-mdet-agent-row=\"agent_b\"]'); const ok = row?.querySelector('imp-badge.imp-state-pill.ok'); if (ok && ok.textContent.includes('model-beta-high')) return true; return false; })()",
                    "agent_b bulk switch did not update to model-beta-high",
                )
                await ev("window.IMP?.closePopup?.()")
                await wait_for(
                    "!document.querySelector('[data-widget=\"model-agents\"]')",
                    "model-agents popup did not close",
                )
                # F6 regression: reopening Switch Agents on provider-b-unlimited after changing select to model-beta-high must honor provider-b-unlimited!
                await ev("void window.__IMP_MODELS_DATA.openModelAgents('provider-b-unlimited')")
                await wait_for(
                    "document.querySelector('[data-widget=\"model-agents\"]')?.getAttribute('data-mdet-model') === 'provider-b-unlimited'",
                    "Reopened model-agents popup stuck on stale previous select instead of provider-b-unlimited",
                )
                await ev("window.IMP?.closePopup?.()")
                await wait_for(
                    "!document.querySelector('[data-widget=\"model-agents\"]')",
                    "Reopened model-agents popup did not close",
                )

                # Responsive check across Light/Dark on 1440x900, 443x511, 390x844
                for theme in ("light", "dark"):
                    await ev(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    for w, h in ((1440, 900), (443, 511), (390, 844)):
                        await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": w < 600})
                        await asyncio.sleep(0.15)
                        ov = await ev("({ sw: document.documentElement.scrollWidth, iw: window.innerWidth })")
                        assert ov["sw"] <= ov["iw"], f"Horizontal overflow on {theme} {w}x{h}: {ov}"

                # Usage & Quota -> button opens Usage window cleanly
                await ev("document.querySelector('[data-mobs-open-usage=\"1\"]')?.click()")
                await wait_for(
                    "Boolean(document.querySelector('[data-widget=\"usage-quota\"]'))",
                    "Usage & Quota -> button did not open Usage & Quota widget",
                )
                assert not errs, f"Console/runtime errors: {errs}"

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=3)
        except subprocess.TimeoutExpired:
            p.kill()
"#;
    if let Some(out) = run_cdp_python_script(script, &[&url]).await {
        assert!(
            out.status.success(),
            "model-agents CDP test failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}
