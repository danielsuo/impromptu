//! Chrome CDP & CSS regression tests for unified `<select>` and dropdown styles across all windows on desktop & mobile.

use crate::common::*;
use impromptu_models::{
    ensure_model_tables, model_from_json, upsert_models_for_provider, upsert_quota_bucket,
    ModelMeta, ModelProbe, QuotaBucket,
};
use impromptu_telemetry::{append_usage_batch, UsageRecord};
use impromptu_store::Caller;

#[tokio::test]
async fn select_dropdowns_unified_chevron_padding_and_mobile_sizing_cdp() {
    let now_ms = 1_760_000_000_000i64;
    let u = Ui::start_seeded(
        "select_styles.db",
        |s, _| {
            ensure_model_tables(s).unwrap();
            let caller = Caller::new("select-styles-test");
            upsert_quota_bucket(
                s,
                &caller,
                QuotaBucket {
                    bucket_key: "provider-a:bucket-shared".into(),
                    provider: "provider-a".into(),
                    surface: "primary".into(),
                    rollup_group: None,
                    bucket_id: "bucket-shared".into(),
                    display_name: "Primary Pool".into(),
                    sharing_scope: "shared".into(),
                    capacity: Some(100_000.0),
                    capacity_unit: Some("units".into()),
                    window: Some("20h".into()),
                    no_limit: false,
                    remaining_fraction: Some(0.05),
                    remaining_units_est: Some(5_000.0),
                    reset_time_ms: Some(now_ms + 3_600_000),
                    burn_pct_per_hr: Some(12.0),
                    delta_pct: Some(-2.0),
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
            upsert_quota_bucket(
                s,
                &caller,
                QuotaBucket {
                    bucket_key: "provider-a:bucket-iso".into(),
                    provider: "provider-a".into(),
                    surface: "sandbox".into(),
                    rollup_group: None,
                    bucket_id: "bucket-iso".into(),
                    display_name: "Sandbox Pool".into(),
                    sharing_scope: "isolated".into(),
                    capacity: Some(100_000.0),
                    capacity_unit: Some("units".into()),
                    window: Some("20h".into()),
                    no_limit: false,
                    remaining_fraction: Some(0.92),
                    remaining_units_est: Some(92_000.0),
                    reset_time_ms: Some(now_ms + 7_200_000),
                    burn_pct_per_hr: Some(1.0),
                    delta_pct: Some(0.0),
                    meta: json!({}),
                    updated_ms: now_ms,
                },
            )
            .unwrap();
            let mut meta_exhausted = json!({});
            ModelMeta {
                bucket_key: Some("provider-a:bucket-shared".into()),
                in_config: true,
                probes: vec![ModelProbe {
                    target: "primary".into(),
                    status: "429_exhausted".into(),
                    http_status: Some(429),
                    latency_ms: Some(120),
                    detail: Some("Reset in 120s".into()),
                    probed_at_ms: Some(now_ms),
                }],
                ..Default::default()
            }
            .merge_into(&mut meta_exhausted);
            let mut meta_live = json!({});
            ModelMeta {
                bucket_key: Some("provider-a:bucket-iso".into()),
                in_config: true,
                probes: vec![ModelProbe {
                    target: "sandbox".into(),
                    status: "live".into(),
                    http_status: Some(200),
                    latency_ms: Some(60),
                    detail: Some("OK".into()),
                    probed_at_ms: Some(now_ms),
                }],
                ..Default::default()
            }
            .merge_into(&mut meta_live);
            let m_ex = model_from_json(&json!({
                "id": "claude-sonnet-4-6",
                "display_name": "Claude Sonnet 4.6",
                "provider": "provider-a",
                "surface": "primary",
                "bucket_id": "bucket-shared",
                "status": "429_exhausted",
                "available": false,
                "meta": meta_exhausted,
            }))
            .unwrap();
            let m_ok = model_from_json(&json!({
                "id": "gemini-2.5-flash",
                "display_name": "Gemini 2.5 Flash",
                "provider": "provider-a",
                "surface": "sandbox",
                "bucket_id": "bucket-iso",
                "status": "live",
                "available": true,
                "meta": meta_live,
            }))
            .unwrap();
            upsert_models_for_provider(s, &caller, "provider-a", &[m_ex, m_ok], now_ms).unwrap();
            let recent_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis() as i64;
            append_usage_batch(
                s,
                &caller,
                &[
                    UsageRecord {
                        id: "sel-u1".into(),
                        ts_ms: recent_ms - 60_000,
                        agent_id: "agent_a".into(),
                        provider: "provider-a".into(),
                        endpoint: "primary".into(),
                        bucket_key: "provider-a:bucket-shared".into(),
                        model: "claude-sonnet-4-6".into(),
                        requests: 3,
                        tokens_in: 1200,
                        tokens_out: 300,
                        source: "live".into(),
                        ..Default::default()
                    },
                    UsageRecord {
                        id: "sel-u2".into(),
                        ts_ms: recent_ms - 60_000,
                        agent_id: "agent_a".into(),
                        provider: "provider-a".into(),
                        endpoint: "sandbox".into(),
                        bucket_key: "provider-a:bucket-iso".into(),
                        model: "gemini-2.5-flash".into(),
                        requests: 2,
                        tokens_in: 800,
                        tokens_out: 200,
                        source: "live".into(),
                        ..Default::default()
                    },
                ],
            )
            .unwrap();

            upsert_agent(
                s,
                "agent_a",
                "worker",
                Some("work-1"),
                Some(json!({"model": "claude-sonnet-4-6"})),
                Some(json!({"runtime_model": "claude-sonnet-4-6"})),
            );
            put_node(
                s,
                "lead",
                "project-impromptu",
                json!({"kind": "project", "title": "Impromptu", "status": "active"}),
            );
            put_node(
                s,
                "lead",
                "work-1",
                json!({"kind": "task", "title": "Select style check", "status": "open"}),
            );
            put_node(
                s,
                "lead",
                "channel-general",
                json!({"kind": "channel", "name": "general", "title": "General"}),
            );
        },
        |c| c,
    )
    .await;

    let r = u.http("GET", "/", &[], None).await;
    assert_eq!(r.status, 200);
    let html = r.body();
    assert!(html.contains("--select-chev:"));
    assert!(html.contains("appearance: none"));
    assert!(html.contains("input, textarea { font-size: 16px; }"));
    assert!(!html.contains("input, select, textarea { font-size: 16px; }"));
    assert!(html.contains(r#":root, html[data-theme="light"]"#));
    assert!(html.contains(r#"html[data-theme="dark"] { color-scheme: dark; --bg:"#));

    for path in ["/tokens.css", "/widget_frame"] {
        let resp = u.http("GET", path, &[], None).await;
        assert_eq!(resp.status, 200, "{path} status");
        let body = resp.body();
        assert!(body.contains("appearance: none"), "{path} missing appearance: none fallback");
        assert!(body.contains("@supports (appearance: base-select)"), "{path} missing base-select @supports");
        assert!(body.contains("select::picker(select)"), "{path} missing ::picker(select) styling");
        assert!(body.contains("select::picker-icon"), "{path} missing ::picker-icon override");
        assert!(body.contains("html[data-theme=\"light\"] select"), "{path} missing explicit light color-scheme");
        assert!(body.contains("html[data-theme=\"dark\"] select"), "{path} missing explicit dark color-scheme");
    }

    let py = r####"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
with tempfile.TemporaryDirectory(dir=os.environ.get("SWARM_TMP_ROOT") or None, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1440,900", f"--user-data-dir={udir}", "--remote-debugging-port=0", url],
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
                page = next(t for t in targets if t.get("type") == "page" and t.get("url", "").startswith("http"))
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
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})

                # Wait for header + bar + pane selects to mount.
                ready = False
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "(() => !!document.querySelector('select[data-action=\"window-select\"]') && document.querySelectorAll('#stage .pane-split-select').length === 0 && document.querySelectorAll('.w-win-tab[data-window-id]').length >= 6)()", "returnByValue": True})
                    if r["result"]["value"]:
                        ready = True
                        break
                    await asyncio.sleep(0.15)
                assert ready, "Expected select elements and default windows did not mount"

                # Also mount a representative .imp-toolbar select so toolbar padding is verified.
                await call("Runtime.evaluate", {"expression": "(() => { const d = document.createElement('div'); d.className = 'imp-toolbar'; const s = document.createElement('select'); s.id = 'testToolbarSel'; const o = document.createElement('option'); o.textContent = 'All'; s.appendChild(o); d.appendChild(s); document.body.appendChild(d); })()"})

                inspect_js = """(() => {
                    const collectDeep = (root, selector) => {
                        const out = [];
                        const walk = (n) => {
                            if (!n) return;
                            if (n.querySelectorAll) out.push(...n.querySelectorAll(selector));
                            const kids = n.querySelectorAll ? n.querySelectorAll('*') : [];
                            for (const k of kids) {
                                if (k.shadowRoot) walk(k.shadowRoot);
                            }
                        };
                        walk(root);
                        return out;
                    };
                    const styleInfo = (el) => {
                        if (!el) return null;
                        const cs = getComputedStyle(el);
                        const r = el.getBoundingClientRect();
                        return {
                            borderRadius: cs.borderRadius,
                            borderColor: cs.borderColor,
                            color: cs.color,
                            backgroundColor: cs.backgroundColor,
                            height: r.height,
                        };
                    };
                    const firstVisible = (sel) => [...document.querySelectorAll(sel)].find(el => {
                        const r = el.getBoundingClientRect();
                        return r.width > 0 && r.height > 0;
                    }) || document.querySelector(sel);
                    const btn = firstVisible('#newSessionBtn');
                    const paneBtn = firstVisible('.pane-hdr button');
                    const usageBtn = firstVisible('[data-mdet-win]');
                    const amCreateBtn = firstVisible('.w-inline-form button');
                    const barBtn = firstVisible('.w-win-tab');
                    const sels = collectDeep(document, 'select').map(el => {
                        const cs = getComputedStyle(el);
                        const iconCs = getComputedStyle(el, '::picker-icon');
                        const r = el.getBoundingClientRect();
                        const isSrOnly = el.classList.contains('am-sr-only') || cs.clip === 'rect(0px, 0px, 0px, 0px)';
                        const app = cs.appearance || cs.webkitAppearance || '';
                        const usesBaseIcon = app === 'base-select' && (iconCs.backgroundImage || '').includes('data:image/svg+xml');
                        const bgImg = usesBaseIcon ? (iconCs.backgroundImage || '') : (cs.backgroundImage || '');
                        const padR = parseFloat(cs.paddingRight || '0');
                        return {
                            id: el.id || '',
                            cls: el.className || '',
                            action: el.getAttribute('data-action') || '',
                            inForm: !!el.closest('.w-inline-form'),
                            inBar: !!el.closest('.w-window-bar'),
                            usageMetric: el.hasAttribute('data-usage-metric'),
                            usageAgent: el.hasAttribute('data-usage-agent'),
                            appearance: app,
                            bgImg,
                            padR,
                            padL: parseFloat(cs.paddingLeft || '0'),
                            fontSize: parseFloat(cs.fontSize || '0'),
                            borderRadius: cs.borderRadius,
                            borderColor: cs.borderColor,
                            color: cs.color,
                            backgroundColor: cs.backgroundColor,
                            height: r.height,
                            right: r.right,
                            visible: !isSrOnly && r.width > 2 && r.height > 2 && cs.display !== 'none' && cs.visibility !== 'hidden',
                        };
                    });
                    const rowPickers = collectDeep(document, '.row-model-sel').map(el => {
                        const cs = getComputedStyle(el);
                        const chev = el.querySelector('.mp-chev');
                        const chevCs = chev ? getComputedStyle(chev) : null;
                        const r = el.getBoundingClientRect();
                        return {
                            height: r.height,
                            right: r.right,
                            visible: r.width > 0 && r.height > 0,
                            chevBg: chevCs ? (chevCs.backgroundImage || '') : '',
                            chevText: chev ? (chev.textContent || '') : '',
                            borderRadius: cs.borderRadius,
                            borderColor: cs.borderColor,
                        };
                    });
                    const probe = document.createElement('div');
                    probe.style.cssText = 'position:fixed;visibility:hidden;background:var(--surface);color:var(--fg);border:1px solid var(--bd);';
                    document.body.appendChild(probe);
                    const probeCs = getComputedStyle(probe);
                    const surfaceColor = probeCs.backgroundColor;
                    const fgColor = probeCs.color;
                    const bdColor = probeCs.borderTopColor;
                    probe.remove();
                    return {
                        supportsBaseSelect: CSS.supports('appearance', 'base-select'),
                        supportsPicker: CSS.supports('selector(::picker(select))'),
                        chevVar: getComputedStyle(document.documentElement).getPropertyValue('--select-chev').trim(),
                        surfaceVar: getComputedStyle(document.documentElement).getPropertyValue('--surface').trim(),
                        surfaceColor,
                        fgColor,
                        bdColor,
                        docColorScheme: getComputedStyle(document.documentElement).colorScheme,
                        btn: styleInfo(btn),
                        paneBtn: styleInfo(paneBtn),
                        usageBtn: styleInfo(usageBtn),
                        amCreateBtn: styleInfo(amCreateBtn),
                        barBtn: styleInfo(barBtn),
                        sels,
                        rowPickers,
                        vw: window.innerWidth,
                    };
                })()"""

                async def switch_window(wid):
                    await call("Runtime.evaluate", {
                        "expression": f"document.querySelector('.w-win-tab[data-window-id=\"{wid}\"]')?.click()",
                    })
                    for _ in range(30):
                        ok = (await call("Runtime.evaluate", {
                            "expression": f"(() => {{ const s0 = window.IMP_TMUX_STATE?.()?.state?.sessions?.[0]; const st = document.getElementById('stage'); return s0?.active_window === '{wid}' && st?.dataset?.renderedWinId === '{wid}'; }})()",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if ok:
                            break
                        await asyncio.sleep(0.1)
                    await asyncio.sleep(0.1)

                async def verify_open_picker(selector_js, label, expected_scheme, snap, vw):
                    if not snap["supportsBaseSelect"] or not snap["supportsPicker"]:
                        return
                    raw = await call("Runtime.evaluate", {
                        "expression": f"""(() => {{
                            try {{
                                const el = {selector_js};
                                if (!el) return {{ found: false }};
                                const r = el.getBoundingClientRect();
                                if (r.width <= 2 || r.height <= 2 || getComputedStyle(el).display === 'none') return {{ found: false, hidden: true }};
                                el.focus();
                                el.showPicker();
                                const open = el.matches(':open');
                                const pcs = getComputedStyle(el, '::picker(select)');
                                const opt = el.querySelector('option');
                                const or = opt ? opt.getBoundingClientRect().toJSON() : null;
                                return {{
                                    found: true,
                                    open,
                                    appearance: getComputedStyle(el).appearance,
                                    pickerAppearance: pcs.appearance,
                                    pickerBg: pcs.backgroundColor,
                                    pickerColor: pcs.color,
                                    pickerBorder: pcs.borderTopColor,
                                    pickerColorScheme: pcs.colorScheme,
                                    optRect: or,
                                }};
                            }} catch (err) {{
                                return {{ found: false, err: String(err && err.stack ? err.stack : err) }};
                            }}
                        }})()""",
                        "userGesture": True,
                        "returnByValue": True,
                    })
                    assert "value" in raw.get("result", {}), f"[{label}] Runtime.evaluate failed: {raw}"
                    res = raw["result"]["value"]
                    assert res.get("found"), f"[{label}] picker target not found/visible: {res}"
                    assert res["open"], f"[{label}] showPicker() did not open select: {res}"
                    assert res["appearance"] == "base-select", f"[{label}] expected base-select: {res}"
                    assert res["pickerAppearance"] == "base-select", f"[{label}] ::picker(select) fell back to system menu: {res}"
                    assert res["pickerBg"] == snap["surfaceColor"], f"[{label}] ::picker(select) bg mismatch: {res['pickerBg']} vs {snap['surfaceColor']}"
                    assert res["pickerBg"] not in ("rgb(18, 18, 18)", "rgba(0, 0, 0, 0)"), f"[{label}] system/transparent picker bg: {res}"
                    assert res["pickerColor"] == snap["fgColor"], f"[{label}] ::picker(select) fg mismatch: {res['pickerColor']} vs {snap['fgColor']}"
                    assert res["pickerBorder"] == snap["bdColor"], f"[{label}] ::picker(select) border mismatch: {res['pickerBorder']} vs {snap['bdColor']}"
                    assert res["pickerColorScheme"] == expected_scheme, f"[{label}] ::picker(select) colorScheme mismatch: {res['pickerColorScheme']} vs {expected_scheme}"
                    if res["optRect"]:
                        assert res["optRect"]["width"] > 0 and res["optRect"]["height"] > 0, f"[{label}] empty option rect: {res}"
                        assert res["optRect"]["left"] >= -1.0 and res["optRect"]["right"] <= vw + 1.0, f"[{label}] opened picker overflows viewport {vw}: {res['optRect']}"
                    await call("Runtime.evaluate", {"expression": f"(() => {{ const el = {selector_js}; el?.blur(); }})()"})

                wins = (await call("Runtime.evaluate", {
                    "expression": "[...document.querySelectorAll('.w-win-tab[data-window-id]')].map(b => ({id: b.dataset.windowId, text: (b.textContent||'').trim()}))",
                    "returnByValue": True,
                }))["result"]["value"]
                win_by_name = {w["text"]: w["id"] for w in wins}
                for req in ("Projects", "Impromptu", "Project Work", "Agents", "Models", "Channels"):
                    assert req in win_by_name, f"Missing default window {req} in {win_by_name}"

                async def verify_all_windows(mode_label, mobile, expected_scheme):
                    vw = 390.0 if mobile else 1440.0
                    seen_classes = set()
                    seen_usage = 0
                    seen_row_pickers = 0
                    for wname in ("Projects", "Impromptu", "Project Work", "Agents", "Models", "Usage", "Channels"):
                        await switch_window(win_by_name[wname])
                        if wname == "Usage":
                            # Wait for Usage & Quota selects to mount
                            for _ in range(30):
                                expr = "!!document.querySelector('select.uq-select') && !document.querySelector('.mobs-provider-sel')"
                                ok = (await call("Runtime.evaluate", {
                                    "expression": expr,
                                    "returnByValue": True,
                                }))["result"]["value"]
                                if ok:
                                    break
                                await asyncio.sleep(0.15)
                        snap = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                        exp_app = "base-select" if snap["supportsBaseSelect"] else "none"
                        for s in snap["sels"]:
                            if not s["visible"]:
                                continue
                            for tok in s["cls"].split():
                                seen_classes.add(tok)
                            if s["action"]:
                                seen_classes.add("action:" + s["action"])
                            if s["id"]:
                                seen_classes.add("#" + s["id"])
                            assert s["appearance"] == exp_app, f"[{mode_label} {wname}] select appearance mismatch (expected {exp_app}): {s}"
                            assert "data:image/svg+xml" in s["bgImg"], f"[{mode_label} {wname}] select missing SVG chevron: {s}"
                            assert s["padR"] >= 20.0, f"[{mode_label} {wname}] select right padding too tight (<20px): {s}"
                            assert s["borderRadius"] == snap["btn"]["borderRadius"], f"[{mode_label} {wname}] borderRadius mismatch: {s} vs {snap['btn']}"
                            assert s["borderColor"] == snap["btn"]["borderColor"], f"[{mode_label} {wname}] borderColor mismatch: {s} vs {snap['btn']}"
                            assert s["color"] == snap["btn"]["color"], f"[{mode_label} {wname}] color mismatch: {s} vs {snap['btn']}"
                            assert s["backgroundColor"] == snap["btn"]["backgroundColor"], f"[{mode_label} {wname}] backgroundColor mismatch: {s} vs {snap['btn']}"
                            if mobile:
                                assert s["fontSize"] <= 12.5, f"[{mode_label} {wname}] mobile select fontSize != <=12px: {s}"
                                assert s["right"] <= vw + 1.0, f"[{mode_label} {wname}] mobile select overflows viewport: {s}"
                            if s["id"] in ("sessionSelect", "layoutSelect"):
                                assert abs(s["height"] - snap["btn"]["height"]) <= 2.5, f"[{mode_label} {wname}] header select height mismatch: {s} vs {snap['btn']}"
                            if "pane-split-select" in s["cls"] and snap["paneBtn"]:
                                assert abs(s["height"] - snap["paneBtn"]["height"]) <= 2.5, f"[{mode_label} {wname}] split select height mismatch: {s} vs {snap['paneBtn']}"
                            if s["inForm"] and snap["amCreateBtn"]:
                                assert abs(s["height"] - snap["amCreateBtn"]["height"]) <= 2.0, f"[{mode_label} {wname}] form select height mismatch: {s} vs {snap['amCreateBtn']}"
                            if s["inBar"] and snap["barBtn"]:
                                assert abs(s["height"] - snap["barBtn"]["height"]) <= 2.5, f"[{mode_label} {wname}] bar select height mismatch: {s} vs {snap['barBtn']}"
                            if s["usageMetric"] or s["usageAgent"]:
                                seen_usage += 1
                                assert snap["usageBtn"] and abs(s["height"] - snap["usageBtn"]["height"]) <= 2.5, f"[{mode_label} {wname}] usage select height mismatch: {s}"
                        if wname == "Projects":
                            if not mobile:
                                for sel_expr in (
                                    "document.querySelector('select[data-action=\"window-select\"]')",
                                ):
                                    await verify_open_picker(sel_expr, f"{mode_label} {wname} {sel_expr}", expected_scheme, snap, vw)
                            else:
                                mob_ws_w = (await call("Runtime.evaluate", {
                                    "expression": "document.querySelector('select[data-action=\"window-select\"]')?.getBoundingClientRect().width || 0",
                                    "returnByValue": True,
                                }))["result"]["value"]
                                assert mob_ws_w == 0, f"[{mode_label}] Expected window-select hidden on mobile, got width={mob_ws_w}"
                            hidden_hdr = (await call("Runtime.evaluate", {
                                "expression": "(() => ({ ssW: document.querySelector('#sessionSelect')?.getBoundingClientRect().width || 0, lsW: document.querySelector('#layoutSelect')?.getBoundingClientRect().width || 0, splitCount: document.querySelectorAll('#stage .pane-split-select').length, storePickerCount: document.querySelectorAll('select[data-action=\"store-select\"]').length }))()",
                                "returnByValue": True,
                            }))["result"]["value"]
                            assert hidden_hdr == {"ssW": 0, "lsW": 0, "splitCount": 0, "storePickerCount": 0}, f"[{mode_label}] Expected hidden legacy header/split selects: {hidden_hdr}"
                            more_menu = (await call("Runtime.evaluate", {
                                "expression": """(() => {
                                    const hdrMoreCount = document.querySelectorAll('#stage .pane-hdr [data-action="pane-more"]').length;
                                    const btn = [...document.querySelectorAll('[data-action="pane-switcher-more"]')].find(b => b.getBoundingClientRect().width > 0);
                                    if (!btn) return { skip: true, hdrMoreCount };
                                    btn.click();
                                    const menu = btn.parentElement?.querySelector('.pane-more-menu');
                                    if (!menu || menu.hidden) return { open: false, hdrMoreCount };
                                    const cs = getComputedStyle(menu);
                                    const r = menu.getBoundingClientRect().toJSON();
                                    btn.click();
                                    return { skip: false, hdrMoreCount, open: true, bg: cs.backgroundColor, border: cs.borderTopColor, rect: r };
                                })()""",
                                "returnByValue": True,
                            }))["result"]["value"]
                            assert more_menu["hdrMoreCount"] == 0, f"[{mode_label}] .pane-hdr [data-action='pane-more'] must be removed: {more_menu}"
                            if not more_menu.get("skip"):
                                assert more_menu.get("open"), f"[{mode_label}] .pane-more-menu did not open: {more_menu}"
                                assert more_menu["bg"] == snap["surfaceColor"], f"[{mode_label}] .pane-more-menu bg mismatch: {more_menu}"
                                assert more_menu["border"] == snap["bdColor"], f"[{mode_label}] .pane-more-menu border mismatch: {more_menu}"
                                assert more_menu["rect"]["left"] >= -1.0 and more_menu["rect"]["right"] <= vw + 1.0, f"[{mode_label}] .pane-more-menu overflows viewport: {more_menu}"
                        elif wname == "Usage":
                            await verify_open_picker("document.querySelector('select.uq-select')", f"{mode_label} Usage select", expected_scheme, snap, vw)
                        for rp in snap["rowPickers"]:
                            if not rp["visible"]:
                                continue
                            seen_row_pickers += 1
                            assert "data:image/svg+xml" in rp["chevBg"], f"[{mode_label} {wname}] .row-model-sel chevron missing SVG: {rp}"
                            assert rp["chevText"] == "", f"[{mode_label} {wname}] .row-model-sel chevron should not use unicode text: {rp}"
                            assert rp["height"] >= 27.0, f"[{mode_label} {wname}] .row-model-sel height < 27px: {rp}"
                            assert rp["borderRadius"] == snap["btn"]["borderRadius"], f"[{mode_label} {wname}] .row-model-sel radius mismatch: {rp}"
                            if mobile:
                                assert rp["right"] <= vw + 1.0, f"[{mode_label} {wname}] .row-model-sel overflows mobile viewport: {rp}"
                    req_classes = ("uq-select",) if mobile else ("action:window-select", "uq-select")
                    for req_cls in req_classes:
                        assert req_cls in seen_classes, f"[{mode_label}] Expected {req_cls} mounted during sweep, saw {sorted(seen_classes)}"
                    assert seen_row_pickers >= 1, f"[{mode_label}] Expected .row-model-sel picker in Agents, saw {seen_row_pickers}"

                    # Also verify <imp-field type="select"> keeps --select-chev, padding-right >= 20, <=12.5px mobile font, and themed ::picker(select)
                    await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const f = window.IMP.ui().createField({
                                label: 'Field Select Check',
                                type: 'select',
                                options: [{ value: 'a', label: 'Alpha Option' }, { value: 'b', label: 'Beta Option' }],
                                value: 'a',
                            });
                            f.id = 'testImpFieldSelectWrap';
                            document.body.appendChild(f);
                        })()"""
                    })
                    try:
                        field_snap = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                        fsel = next((s for s in field_snap["sels"] if "imp-field-select" in s["cls"]), None)
                        assert fsel, f"[{mode_label}] Missing .imp-field-select"
                        exp_app = "base-select" if field_snap["supportsBaseSelect"] else "none"
                        assert fsel["appearance"] == exp_app, f"[{mode_label}] .imp-field-select appearance mismatch: {fsel}"
                        assert "data:image/svg+xml" in fsel["bgImg"], f"[{mode_label}] .imp-field-select missing SVG chevron: {fsel}"
                        assert fsel["padR"] >= 20.0, f"[{mode_label}] .imp-field-select right padding < 20px: {fsel}"
                        if mobile:
                            assert fsel["fontSize"] <= 12.5, f"[{mode_label}] mobile .imp-field-select fontSize > 12.5px: {fsel}"
                        await verify_open_picker("document.querySelector('#testImpFieldSelectWrap select')", f"{mode_label} imp-field-select", expected_scheme, field_snap, vw)
                    finally:
                        await call("Runtime.evaluate", {"expression": "document.getElementById('testImpFieldSelectWrap')?.remove()"})

                    # Also verify formatTrigger(..., { busy: true }) renders SVG chevron with zero unicode glyph
                    busy_chev = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const b = document.createElement('button');
                            b.className = 'row-model-sel';
                            document.body.appendChild(b);
                            try {
                                window.IMP_MODEL_PICKER.formatTrigger(b, 'x', { busy: true });
                                const c = b.querySelector('.mp-chev');
                                const cs = c ? getComputedStyle(c) : null;
                                return {
                                    hasChev: !!c,
                                    chevText: c ? (c.textContent || '') : '',
                                    chevBg: cs ? (cs.backgroundImage || '') : '',
                                };
                            } finally {
                                b.remove();
                            }
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert busy_chev["hasChev"] and busy_chev["chevText"] == "" and "data:image/svg+xml" in busy_chev["chevBg"], (
                        f"[{mode_label}] Busy .row-model-sel chevron mismatch: {busy_chev}"
                    )

                    # Also check Settings modal/view selects and Wave 2B primitives (ImpTabs, ImpField, ImpPopup prompt, dirty-nav guard)
                    await call("Runtime.evaluate", {"expression": "window.IMP_OPEN_SETTINGS ? window.IMP_OPEN_SETTINGS(true) : false", "awaitPromise": True, "returnByValue": True})
                    s_ready = False
                    for _ in range(30):
                        s_ready = (await call("Runtime.evaluate", {
                            "expression": "Boolean(document.querySelector('[data-widget=\"settings\"] imp-tabs') && document.querySelector('[data-widget=\"settings\"] imp-field'))",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if s_ready:
                            break
                        await asyncio.sleep(0.1)
                    assert s_ready, f"[{mode_label} Settings] Settings widget did not mount"
                    settings_snap = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                    exp_app = "base-select" if settings_snap["supportsBaseSelect"] else "none"
                    for s in settings_snap["sels"]:
                        if not s["visible"]:
                            continue
                        assert s["appearance"] == exp_app, f"[{mode_label} Settings] select appearance mismatch: {s}"
                        assert "data:image/svg+xml" in s["bgImg"], f"[{mode_label} Settings] select missing SVG chevron: {s}"
                        assert s["padR"] >= 20.0, f"[{mode_label} Settings] select right padding < 20px: {s}"
                        if mobile:
                            assert s["right"] <= vw + 1.0, f"[{mode_label} Settings] mobile select overflows viewport: {s}"
                    w2b_settings = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const pane = document.querySelector('[data-widget="settings"]');
                            const hasTabs = Boolean(pane && pane.querySelector('imp-tabs'));
                            const hasFields = Boolean(pane && pane.querySelector('imp-field'));
                            const hasBackBtn = Boolean(pane?.querySelector('[data-action="settings-back"]'));
                            const hdrBar = pane?.querySelector('.w-settings-hdr-bar');
                            const tabsEl = hdrBar?.querySelector('imp-tabs');
                            const reloadBtn = hdrBar?.querySelector('[data-action="settings-reload"]');
                            const saveBtn = hdrBar?.querySelector('[data-action="settings-save"]');
                            const barRect = hdrBar?.getBoundingClientRect();
                            const tabsRect = tabsEl?.getBoundingClientRect();
                            const reloadRect = reloadBtn?.getBoundingClientRect();
                            const saveRect = saveBtn?.getBoundingClientRect();
                            const addSec = pane?.querySelector('[data-action="add-config-section"]');
                            addSec?.click();
                            const promptModal = document.getElementById('settingsTextPromptModal');
                            const promptOpen = Boolean(promptModal && promptModal.classList.contains('is-open'));
                            const promptHasField = Boolean(promptModal && promptModal.querySelector('imp-field'));
                            promptModal?.querySelector('[data-action="settings-prompt-cancel"]')?.click();
                            return {
                                hasTabs,
                                hasFields,
                                hasBackBtn,
                                reloadTxt: reloadBtn?.textContent?.trim() || '',
                                saveTxt: saveBtn?.textContent?.trim() || '',
                                barOk: Boolean(barRect && tabsRect && reloadRect && saveRect &&
                                    tabsRect.width > 0 && reloadRect.width > 0 && saveRect.width > 0 &&
                                    reloadRect.right <= barRect.right + 1 && saveRect.right <= barRect.right + 1 &&
                                    Math.abs(reloadRect.top - saveRect.top) <= 2),
                                promptOpen,
                                promptHasField,
                            };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert w2b_settings["hasTabs"] and w2b_settings["hasFields"], f"[{mode_label} Settings] missing Wave 2B ImpTabs/ImpField: {w2b_settings}"
                    assert not w2b_settings["hasBackBtn"], f"[{mode_label} Settings] redundant settings-back button should be removed: {w2b_settings}"
                    assert w2b_settings["reloadTxt"] == "Reload" and w2b_settings["saveTxt"] == "Save config" and w2b_settings["barOk"], f"[{mode_label} Settings] header-bar alignment mismatch: {w2b_settings}"
                    assert w2b_settings["promptOpen"] and w2b_settings["promptHasField"], f"[{mode_label} Settings] ImpPopup prompt failed: {w2b_settings}"
                    dirty_guard = (await call("Runtime.evaluate", {
                        "expression": """(() => {
                            const f = document.querySelector('[data-widget="settings"] [data-config-field="ui.stale_after_secs"]');
                            if (!f) return { skip: true };
                            const orig = f.value;
                            f.value = String((Number(orig || '10') || 10) + 1);
                            f.dispatchEvent(new Event('input', { bubbles: true }));
                            const hasDirtyBadge = Boolean(document.querySelector('[data-widget="settings"] [data-settings-dirty]'));
                            document.getElementById('settingsBtn')?.click();
                            const modal = document.getElementById('settingsConfirmModal');
                            const openAfterBtn = Boolean(modal && modal.classList.contains('is-open'));
                            modal?.querySelector('[data-action="settings-confirm-cancel"]')?.click();
                            const stillInSettings = document.querySelectorAll('#stage [data-pane-kind="settings"]').length > 0;
                            document.getElementById('settingsBtn')?.click();
                            const openAgain = Boolean(modal && modal.classList.contains('is-open'));
                            modal?.querySelector('[data-action="settings-confirm-ok"]')?.click();
                            return { skip: false, hasDirtyBadge, openAfterBtn, stillInSettings, openAgain };
                        })()""",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if not dirty_guard.get("skip"):
                        assert dirty_guard["hasDirtyBadge"] and dirty_guard["openAfterBtn"] and dirty_guard["stillInSettings"] and dirty_guard["openAgain"], f"[{mode_label} Settings] dirty leave guard failed: {dirty_guard}"
                    await call("Runtime.evaluate", {"expression": "(() => { document.querySelector('.tmux-popup-layer:not([hidden]) .tmux-popup-hdr button')?.click(); return window.IMP_BAR?.activateWindow?.('preset:default'); })()", "awaitPromise": True})
                    for _ in range(20):
                        left_settings = (await call("Runtime.evaluate", {
                            "expression": "document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 0",
                            "returnByValue": True,
                        }))["result"]["value"]
                        if left_settings:
                            break
                        await asyncio.sleep(0.1)

                # 1. Desktop Light (prefers-color-scheme: light)
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await asyncio.sleep(0.2)
                desk_light = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                assert "%235a6678" in desk_light["chevVar"], f"Expected light chevron: {desk_light['chevVar']}"
                await verify_all_windows("desktop-light", False, "light")

                # 2. Desktop Dark (prefers-color-scheme: dark)
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
                await asyncio.sleep(0.2)
                desk_dark = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                assert "%239aa7b8" in desk_dark["chevVar"], f"Expected dark chevron: {desk_dark['chevVar']}"
                await verify_all_windows("desktop-dark", False, "dark")

                # 3. Explicit data-theme="light" while prefers-color-scheme: dark (must synchronize surface + chevron + ::picker(select)!)
                await call("Runtime.evaluate", {"expression": "document.documentElement.setAttribute('data-theme', 'light')"})
                await asyncio.sleep(0.15)
                forced_light = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                assert "%235a6678" in forced_light["chevVar"], f"Forced data-theme=light chevron desync: {forced_light['chevVar']}"
                assert forced_light["surfaceColor"] == desk_light["surfaceColor"], f"Forced data-theme=light surface desync: {forced_light['surfaceColor']} vs {desk_light['surfaceColor']}"
                assert desk_light["surfaceColor"] != desk_dark["surfaceColor"], f"Light/dark --surface computed color must differ: {desk_light['surfaceColor']} vs {desk_dark['surfaceColor']}"
                # Verify live /tokens.css has balanced braces, isolates ::picker(select) inside @supports, and keeps explicit Light .pane-split-select overrides.
                tokens_css = urllib.request.urlopen(url.split("/?")[0].rstrip("/") + "/tokens.css").read().decode("utf-8")
                depth, in_supports, supports_depth, outside = 0, False, 0, []
                for line in tokens_css.splitlines():
                    trimmed = line.strip()
                    if not in_supports and trimmed.startswith("@supports (appearance: base-select)"):
                        in_supports, supports_depth = True, depth
                    for ch in line:
                        if ch == "{": depth += 1
                        elif ch == "}": depth -= 1
                        assert depth >= 0, f"Negative brace depth in tokens.css at: {line}"
                    if not in_supports:
                        if not trimmed.startswith("/*"):
                            outside.append(line)
                    elif depth <= supports_depth:
                        in_supports = False
                assert depth == 0, f"Unbalanced braces in tokens.css: {depth}"
                assert "::picker(select)" not in "\n".join(outside), "tokens.css must isolate ::picker(select) inside @supports (appearance: base-select)"
                assert 'html[data-theme="light"] .app .pane-split-select' in tokens_css, "Missing explicit Light .pane-split-select rule in tokens.css"
                # Verify select & .pane-split-select never fall back to dark scheme under forced-light + dark OS (even with appearance: none),
                # waiting for any CSS background-color transition after data-theme='light' to finish first.
                for _ in range(20):
                    forced_light_selects = (await call("Runtime.evaluate", {"expression": """(() => {
                        const probe = document.createElement('select');
                        probe.style.appearance = 'none';
                        probe.innerHTML = '<option>Fallback</option>';
                        document.body.appendChild(probe);
                        const btn = document.querySelector('#newSessionBtn');
                        const ws = document.querySelector('select[data-action="window-select"]');
                        const ss = document.querySelector('#sessionSelect');
                        const ls = document.querySelector('#layoutSelect');
                        const animating = [btn, ws, ss, ls].some(el => el && (el.getAnimations?.() || []).some(a => a.playState === 'running'));
                        const normColor = (c) => { const cv = document.createElement('canvas'); cv.width = cv.height = 1; const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1); const d = ctx.getImageData(0, 0, 1, 1).data; return `rgb(${d[0]},${d[1]},${d[2]})`; };
                        const snap = (el) => el ? { cs: getComputedStyle(el).colorScheme, bg: normColor(getComputedStyle(el).backgroundColor), fg: normColor(getComputedStyle(el).color) } : null;
                        const out = { animating, btn: snap(btn), ws: snap(ws), ss: snap(ss), ls: snap(ls), probe: snap(probe) };
                        probe.remove();
                        return out;
                    })()""", "returnByValue": True}))["result"]["value"]
                    if not forced_light_selects.get("animating") and all(
                        forced_light_selects.get(k) and forced_light_selects[k]["bg"] == forced_light_selects["btn"]["bg"]
                        for k in ("ws", "ss", "ls", "probe")
                    ):
                        break
                    await asyncio.sleep(0.05)
                for k in ("ws", "ss", "ls", "probe"):
                    assert forced_light_selects[k], f"Missing {k}: {forced_light_selects}"
                    assert forced_light_selects[k]["cs"] == "light", f"{k} colorScheme desync in forced-light: {forced_light_selects}"
                    assert forced_light_selects[k]["bg"] == forced_light_selects["btn"]["bg"], f"{k} bg != light button bg: {forced_light_selects}"
                await verify_open_picker("document.querySelector('select[data-action=\"window-select\"]')", "forced-light window-select", "light", forced_light, 1440.0)

                # 4. Explicit data-theme="dark" while prefers-color-scheme: light
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                await call("Runtime.evaluate", {"expression": "document.documentElement.setAttribute('data-theme', 'dark')"})
                await asyncio.sleep(0.15)
                forced_dark = (await call("Runtime.evaluate", {"expression": inspect_js, "returnByValue": True}))["result"]["value"]
                assert "%239aa7b8" in forced_dark["chevVar"], f"Forced data-theme=dark chevron desync: {forced_dark['chevVar']}"
                assert forced_dark["surfaceColor"] == desk_dark["surfaceColor"], f"Forced data-theme=dark surface desync: {forced_dark['surfaceColor']} vs {desk_dark['surfaceColor']}"
                await verify_open_picker("document.querySelector('select[data-action=\"window-select\"]')", "forced-dark window-select", "dark", forced_dark, 1440.0)
                dark_active_colors = (await call("Runtime.evaluate", {"expression": "(() => { const b = document.querySelector('button.active, .w-win-tab.active'); if (!b) return null; const cs = getComputedStyle(b); return { color: cs.color, bg: cs.backgroundColor }; })()", "returnByValue": True}))["result"]["value"]
                assert dark_active_colors and dark_active_colors["color"] != "rgb(255, 255, 255)", f"Dark active button still uses low-contrast #fff: {dark_active_colors}"

                # 4b. Canonical Intl.* formatters + IMP.setTheme persistence & theme-color sync
                intl_and_theme = (await call("Runtime.evaluate", {"expression": """(() => {
                    const now = Date.now();
                    const fmtNum = window.IMP.fmtNumber(12345);
                    const fmtPct = window.IMP.fmtPct(42.5, 1);
                    const fmtDt = window.IMP.fmtDateTime(now);
                    const fmtRel = window.IMP.fmtRelTime(now - 40 * 3600 * 1000, now);
                    window.IMP.setTheme('dark');
                    const storedDark = localStorage.getItem('imp_theme');
                    const metaDark = document.getElementById('theme-color-meta')?.getAttribute('content');
                    window.IMP.setTheme('light');
                    const storedLight = localStorage.getItem('imp_theme');
                    const metaLight = document.getElementById('theme-color-meta')?.getAttribute('content');
                    window.IMP.setTheme('system');
                    return { fmtNum, fmtPct, fmtDt, fmtRel, storedDark, metaDark, storedLight, metaLight, modeAfterReset: window.IMP.getTheme() };
                })()""", "returnByValue": True}))["result"]["value"]
                assert intl_and_theme["fmtNum"] not in ("", "—"), intl_and_theme
                assert "%" in intl_and_theme["fmtPct"], intl_and_theme
                assert intl_and_theme["fmtDt"] not in ("", "—"), intl_and_theme
                assert "m" not in intl_and_theme["fmtRel"] or "mo" in intl_and_theme["fmtRel"], f"40h should scale to days, not minutes: {intl_and_theme}"
                assert intl_and_theme["storedDark"] == "dark" and intl_and_theme["metaDark"] == "#0c1219", intl_and_theme
                assert intl_and_theme["storedLight"] == "light" and intl_and_theme["metaLight"] == "#f3f5f8", intl_and_theme
                assert intl_and_theme["modeAfterReset"] == "system", intl_and_theme
                await call("Runtime.evaluate", {"expression": "document.documentElement.removeAttribute('data-theme')"})

                # 4c. Task-4120 Batch 1 Design Invariants: rem root, font stack, bottom clearance, h1, Dark disabled CTA, Command Palette 5 quick actions
                assert "oklch(0.50 0.20 27)" in tokens_css, f"Expected tightened Light --bad contrast in tokens.css"
                b1_desk = (await call("Runtime.evaluate", {"expression": """(() => {
                    const rcs = getComputedStyle(document.documentElement);
                    const bcs = getComputedStyle(document.body);
                    const pb = document.querySelector('.pane-body:not(:has(.imp-feed-composer-dock))');
                    const h1 = document.querySelector('h1');
                    return {
                        rootFs: parseFloat(rcs.fontSize),
                        bodyFs: parseFloat(bcs.fontSize),
                        fontSans: rcs.getPropertyValue('--imp-font-sans'),
                        fontMono: rcs.getPropertyValue('--imp-font-mono'),
                        fs2xs: rcs.getPropertyValue('--imp-fs-2xs').trim(),
                        fsXs: rcs.getPropertyValue('--imp-fs-xs').trim(),
                        fsSm: rcs.getPropertyValue('--imp-fs-sm').trim(),
                        bottomChrome: rcs.getPropertyValue('--imp-bottom-chrome-h').trim(),
                        pbPadBottom: pb ? parseFloat(getComputedStyle(pb).paddingBottom) : 0,
                        h1Count: document.querySelectorAll('h1').length,
                        h1Text: h1 ? h1.textContent.trim() : '',
                    };
                })()""", "returnByValue": True}))["result"]["value"]
                assert abs(b1_desk["rootFs"] - 16.0) < 0.2, f"Expected 1rem=16px on html: {b1_desk}"
                assert abs(b1_desk["bodyFs"] - 14.0) < 0.2, f"Expected 14px body font-size: {b1_desk}"
                assert "Inter" not in b1_desk["fontSans"] and "JetBrains Mono" not in b1_desk["fontMono"], b1_desk
                assert b1_desk["fs2xs"] == "0.6875rem" and b1_desk["fsXs"] == "0.75rem" and b1_desk["fsSm"] == "0.8125rem", b1_desk
                assert b1_desk["pbPadBottom"] <= 16.0, f"Expected reclaimed desktop bottom clearance (<=16px): {b1_desk}"
                assert b1_desk["h1Count"] >= 1 and b1_desk["h1Text"], f"Expected >=1 semantic h1 landmark: {b1_desk}"

                # Open Command Palette and verify 5 default quick actions + >=11px micro-text + empty Enter no-op
                await call("Runtime.evaluate", {"expression": "window.IMP_SHORTCUTS?.openOmni?.() || document.querySelector('[data-action=\"open-omni\"]')?.click()"})
                for _ in range(30):
                    omni_snap = (await call("Runtime.evaluate", {"expression": """(() => {
                        const menu = document.querySelector('#floatingLayer [data-widget-kind="omni"] .w-omni-menu');
                        const items = Array.from(document.querySelectorAll('#floatingLayer [data-widget-kind="omni"] .w-omni-item'));
                        const kind = items[0]?.querySelector('.w-omni-kind');
                        return {
                            open: Boolean(menu && !menu.hidden),
                            count: items.length,
                            kindFs: kind ? parseFloat(getComputedStyle(kind).fontSize) : 0,
                            activeCount: items.filter(e => e.classList.contains('active')).length,
                        };
                    })()""", "returnByValue": True}))["result"]["value"]
                    if omni_snap["open"] and omni_snap["count"] == 5:
                        break
                    await asyncio.sleep(0.1)
                assert omni_snap["open"] and omni_snap["count"] == 5, f"Expected 5 default Command Palette actions: {omni_snap}"
                assert omni_snap["kindFs"] >= 11.0, f"Expected .w-omni-kind >= 11px: {omni_snap}"
                assert omni_snap["activeCount"] == 1, f"Expected index 0 highlighted on Command Palette: {omni_snap}"
                win_before = (await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab.active')?.dataset.windowId || ''", "returnByValue": True}))["result"]["value"]
                await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter"})
                await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter"})
                for _ in range(20):
                    closed = not (await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('#floatingLayer [data-widget-kind=\"omni\"] .w-omni'))", "returnByValue": True}))["result"]["value"]
                    if closed:
                        break
                    await asyncio.sleep(0.05)
                assert closed, "Empty Enter in Command Palette should dismiss cleanly"
                win_after = (await call("Runtime.evaluate", {"expression": "document.querySelector('.w-win-tab.active')?.dataset.windowId || ''", "returnByValue": True}))["result"]["value"]
                assert win_after == win_before, f"Empty Enter in Command Palette should not execute/switch window: {win_before} -> {win_after}"

                # Open Settings in Dark mode and check visible <h1> + readable disabled Save Config button
                await call("Runtime.evaluate", {"expression": "document.documentElement.setAttribute('data-theme', 'dark'); document.getElementById('settingsBtn').click();"})
                for _ in range(40):
                    set_snap = (await call("Runtime.evaluate", {"expression": """(() => {
                        const h1 = document.querySelector('#stage h1.w-settings-h1');
                        const saveBtn = document.querySelector('#stage [data-action="settings-save"] button, #stage button[data-action="settings-save"]');
                        if (!h1 || !saveBtn) return null;
                        const cs = getComputedStyle(saveBtn);
                        const normRgb = (c) => { const cv = document.createElement('canvas'); cv.width = cv.height = 1; const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1); const d = ctx.getImageData(0, 0, 1, 1).data; return [d[0], d[1], d[2]]; };
                        const lum = ([r, g, b]) => 0.2126 * r + 0.7152 * g + 0.0722 * b;
                        const fgRgb = normRgb(cs.color);
                        const bgRgb = normRgb(cs.backgroundColor);
                        return {
                            h1Text: h1.textContent.trim(),
                            disabled: saveBtn.disabled,
                            color: cs.color,
                            bg: cs.backgroundColor,
                            fgRgb,
                            bgRgb,
                            lumDiff: Math.abs(lum(fgRgb) - lum(bgRgb)),
                        };
                    })()""", "returnByValue": True}))["result"]["value"]
                    if set_snap:
                        break
                    await asyncio.sleep(0.15)
                assert set_snap and set_snap["h1Text"] == "Settings" and set_snap["disabled"], set_snap
                assert set_snap["lumDiff"] >= 55.0, f"Dark disabled Save Config contrast too low: {set_snap}"
                await call("Runtime.evaluate", {"expression": "document.documentElement.removeAttribute('data-theme')"})

                # 5. Mobile Light + Dark (390x844) across all windows
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
                await asyncio.sleep(0.25)
                mob_pb = (await call("Runtime.evaluate", {"expression": "(() => { const pb = document.querySelector('.pane-body:not(:has(.imp-feed-composer-dock))'); return pb ? parseFloat(getComputedStyle(pb).paddingBottom) : 0; })()", "returnByValue": True}))["result"]["value"]
                assert mob_pb <= 16.0, f"Expected reclaimed mobile bottom clearance (<=16px), got {mob_pb}"
                await verify_all_windows("mobile-light", True, "light")
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
                await asyncio.sleep(0.2)
                await verify_all_windows("mobile-dark", True, "dark")

                # 6. Task-4179: Mobile viewport 100% height fill, opaque html/body/.app, & zero-black-bottom-row
                await call("Runtime.evaluate", {"expression": "document.getElementById('testToolbarSel')?.parentElement?.remove(); document.documentElement.scrollTop = 0; document.body.scrollTop = 0;"})
                import base64, struct, zlib
                def png_row_pixels(png_bytes, row_from_bottom=1):
                    assert png_bytes[:8] == b'\x89PNG\r\n\x1a\n'
                    pos, idat, w, h, ctype = 8, bytearray(), 0, 0, 0
                    while pos < len(png_bytes):
                        ln, ct = struct.unpack('>I4s', png_bytes[pos:pos+8])
                        chunk = png_bytes[pos+8:pos+8+ln]
                        pos += 12 + ln
                        if ct == b'IHDR':
                            w, h, _, ctype = struct.unpack('>IIBB', chunk[:10])
                        elif ct == b'IDAT':
                            idat.extend(chunk)
                    raw = zlib.decompress(bytes(idat))
                    bpp = 4 if ctype == 6 else 3
                    stride = 1 + w * bpp
                    prev = bytearray(w * bpp)
                    target_y = h - row_from_bottom
                    for y in range(target_y + 1):
                        f = raw[y * stride]
                        scan = bytearray(raw[y * stride + 1 : (y + 1) * stride])
                        if f == 1:
                            for i in range(bpp, len(scan)): scan[i] = (scan[i] + scan[i - bpp]) & 0xff
                        elif f == 2:
                            for i in range(len(scan)): scan[i] = (scan[i] + prev[i]) & 0xff
                        elif f == 3:
                            for i in range(len(scan)):
                                a = scan[i - bpp] if i >= bpp else 0
                                scan[i] = (scan[i] + ((a + prev[i]) >> 1)) & 0xff
                        elif f == 4:
                            for i in range(len(scan)):
                                a = scan[i - bpp] if i >= bpp else 0
                                b = prev[i]
                                c = prev[i - bpp] if i >= bpp else 0
                                p0 = a + b - c
                                pa, pb, pc = abs(p0 - a), abs(p0 - b), abs(p0 - c)
                                pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
                                scan[i] = (scan[i] + pr) & 0xff
                        prev = scan
                    return (w, h, [tuple(prev[x*bpp : x*bpp+bpp]) for x in (2, w // 4, w // 2, (3 * w) // 4, w - 3)])

                await switch_window(win_by_name["Channels"])
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                shots_dir = os.environ.get("TASK_4179_SHOTS_DIR")
                for scheme in ("light", "dark"):
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": scheme}]})
                    for (vw, vh) in ((443, 862), (443, 511), (390, 844)):
                        await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2.4375, "mobile": True, "hasTouch": True})
                        await asyncio.sleep(0.3)
                        # Drill into #general channel-feed so .imp-feed-composer-dock is active on mobile
                        await call("Runtime.evaluate", {"expression": "document.querySelector('[data-widget=\"channels\"] imp-row[data-channel-tag]')?.click()", "returnByValue": True})
                        await asyncio.sleep(0.3)
                        vp = (await call("Runtime.evaluate", {
                            "awaitPromise": True,
                            "expression": """(async () => {
                                const h = window.innerHeight, w = window.innerWidth;
                                const htmlCs = getComputedStyle(document.documentElement);
                                const bodyCs = getComputedStyle(document.body);
                                const appEl = document.querySelector('.app');
                                const appCs = getComputedStyle(appEl);
                                const layerEl = document.getElementById('floatingLayer');
                                const dockEl = document.querySelector('#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]');
                                const cmpEl = dockEl?.querySelector('imp-composer');
                                const paneEl = document.querySelector('#stage .pane');
                                const rects = {};
                                for (const [k, sel] of [['html', 'html'], ['body', 'body'], ['app', '.app'], ['main', '.app > main'], ['stage', '#stage'], ['pane', '#stage .pane']]) {
                                    const el = document.querySelector(sel);
                                    rects[k] = el ? el.getBoundingClientRect().toJSON() : null;
                                }
                                // Test feedback_canvas.ts foreignObject clone invariants
                                const clone = document.documentElement.cloneNode(true);
                                clone.setAttribute('xmlns', 'http://www.w3.org/1999/xhtml');
                                clone.querySelectorAll('script').forEach(e => e.remove());
                                clone.style.width = w + 'px';
                                clone.style.height = h + 'px';
                                clone.style.margin = '0';
                                if (htmlCs.backgroundColor && htmlCs.backgroundColor !== 'rgba(0, 0, 0, 0)') {
                                    clone.style.backgroundColor = htmlCs.backgroundColor;
                                }
                                const cloneBody = clone.querySelector('body');
                                if (cloneBody) { cloneBody.style.height = '100%'; cloneBody.style.minHeight = '100%'; }
                                const cssList = Array.from(document.styleSheets).map(s => { try { return Array.from(s.cssRules).map(r => r.cssText).join('\\n'); } catch { return ''; } });
                                const nodes = Array.from(clone.querySelectorAll('link[rel="stylesheet"], style'));
                                if (nodes.length === cssList.length) {
                                    nodes.forEach((n, i) => {
                                        if (n.tagName === 'LINK') { const st = document.createElement('style'); st.textContent = cssList[i]; n.parentNode.replaceChild(st, n); }
                                        else n.textContent = cssList[i];
                                    });
                                }
                                const dpr = window.devicePixelRatio || 1;
                                const svgW = Math.round(w * dpr), svgH = Math.round(h * dpr);
                                const xhtml = new XMLSerializer().serializeToString(clone);
                                const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="${svgW}" height="${svgH}" viewBox="0 0 ${w} ${h}"><foreignObject width="${w}" height="${h}">${xhtml}</foreignObject></svg>`;
                                const img = await new Promise((res, rej) => { const el = new Image(); el.onload = () => res(el); el.onerror = rej; el.src = 'data:image/svg+xml;charset=utf-8,' + encodeURIComponent(svg); });
                                const cv = document.createElement('canvas'); cv.width = svgW; cv.height = svgH;
                                const ctx = cv.getContext('2d'); ctx.drawImage(img, 0, 0, svgW, svgH);
                                const foBottom = [4, Math.floor(svgW / 2), svgW - 5].map(px => Array.from(ctx.getImageData(px, svgH - 1, 1, 1).data));
                                return {
                                    w, h,
                                    htmlBg: htmlCs.backgroundColor,
                                    bodyBg: bodyCs.backgroundColor,
                                    appBg: appCs.backgroundColor,
                                    appPos: appCs.position,
                                    appPadBottom: appCs.paddingBottom,
                                    dockPadBottom: layerEl ? getComputedStyle(layerEl).bottom : null,
                                    cmpBottomGap: appEl && cmpEl ? Math.round(appEl.getBoundingClientRect().bottom - cmpEl.getBoundingClientRect().bottom) : null,
                                    dockTop: dockEl ? dockEl.getBoundingClientRect().top : null,
                                    overflowX: document.documentElement.scrollWidth - w,
                                    rects,
                                    foBottom,
                                };
                            })()""",
                            "returnByValue": True,
                        }))["result"]["value"]
                        assert vp["htmlBg"] not in ("", "rgba(0, 0, 0, 0)", "transparent"), f"[{scheme} {vw}x{vh}] html background must be opaque: {vp}"
                        assert vp["appPos"] == "fixed", f"[{scheme} {vw}x{vh}] .app must be fixed to viewport edges: {vp}"
                        assert vp["appPadBottom"] == "0px", f"[{scheme} {vw}x{vh}] .app must not clip bottom via padding-bottom: {vp}"
                        assert vp["overflowX"] <= 0, f"[{scheme} {vw}x{vh}] horizontal overflow detected: {vp}"
                        if vp["dockPadBottom"] is not None:
                            assert vp["dockPadBottom"] == "12px", f"[{scheme} {vw}x{vh}] unexpected dock padding-bottom: {vp}"
                            assert vp["cmpBottomGap"] is not None and 10 <= vp["cmpBottomGap"] <= 22, f"[{scheme} {vw}x{vh}] composer bottom gap out of range: {vp}"
                        for k in ("html", "body", "app", "main"):
                            r = vp["rects"][k]
                            assert r is not None and abs(r["bottom"] - vh) <= 1.0, f"[{scheme} {vw}x{vh}] {k} does not fill 100% viewport height: {r} vs {vh}"
                        assert vp["dockTop"] is not None and vp["rects"]["pane"]["bottom"] <= vp["dockTop"] + 2.0, f"[{scheme} {vw}x{vh}] pane overlaps mobile omni dock: {vp}"
                        for px in vp["foBottom"]:
                            assert px[3] == 255, f"[{scheme} {vw}x{vh}] foreignObject bottom row has alpha != 255: {vp['foBottom']}"
                            if scheme == "light":
                                assert min(px[0], px[1], px[2]) >= 200, f"[{scheme} {vw}x{vh}] foreignObject bottom row dark/black in light mode: {vp['foBottom']}"
                            else:
                                assert not (px[0] == 0 and px[1] == 0 and px[2] == 0), f"[{scheme} {vw}x{vh}] foreignObject bottom row pure black in dark mode: {vp['foBottom']}"
                        shot = await call("Page.captureScreenshot", {"format": "png"})
                        png_bytes = base64.b64decode(shot["data"])
                        sw, sh, bottom_row = png_row_pixels(png_bytes, 1)
                        if shots_dir:
                            os.makedirs(shots_dir, exist_ok=True)
                            with open(os.path.join(shots_dir, f"slack_{scheme}_{vw}x{vh}.png"), "wb") as sf:
                                sf.write(png_bytes)
                        for rgb in bottom_row:
                            if scheme == "light":
                                assert min(rgb[0], rgb[1], rgb[2]) >= 200, f"[{scheme} {vw}x{vh}] screenshot bottom row dark/black in light mode ({sw}x{sh}): {bottom_row}"
                            else:
                                assert not (rgb[0] == 0 and rgb[1] == 0 and rgb[2] == 0), f"[{scheme} {vw}x{vh}] screenshot bottom row pure black in dark mode ({sw}x{sh}): {bottom_row}"

                # 7. Task-4196 Wave 4C: OKLCH/OKLab Semantic Containers (>=5.5:1 & R>=B), 3-Role Grammar, Scrollbars/color-scheme, Mobile Height Pairing
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                w4c_res = (await call("Runtime.evaluate", {
                    "awaitPromise": True,
                    "expression": """(async () => {
                        const normRgb = (c) => {
                            const cv = document.createElement('canvas'); cv.width = cv.height = 1;
                            const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
                            const d = ctx.getImageData(0, 0, 1, 1).data;
                            return [d[0], d[1], d[2]];
                        };
                        const relLum = ([r, g, b]) => {
                            const lin = (v) => { const s = v / 255; return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
                            return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
                        };
                        const contrast = (a, b) => {
                            const l1 = relLum(a), l2 = relLum(b);
                            return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
                        };
                        const probePair = (bgExpr, fgExpr, clsName) => {
                            const el = document.createElement('div');
                            if (clsName) el.className = clsName;
                            else { el.style.backgroundColor = bgExpr; el.style.color = fgExpr; }
                            el.textContent = 'probe';
                            document.body.appendChild(el);
                            const cs = getComputedStyle(el);
                            const bg = normRgb(cs.backgroundColor);
                            const fg = normRgb(cs.color);
                            el.remove();
                            return { bg, fg, cr: contrast(bg, fg) };
                        };
                        const byTheme = {};
                        for (const theme of ['light', 'dark']) {
                            document.documentElement.setAttribute('data-theme', theme);
                            await new Promise(r => setTimeout(r, 60));
                            const containers = {};
                            for (const role of ['accent', 'ok', 'warn', 'bad', 'info']) {
                                containers[role] = probePair(`var(--imp-${role}-container)`, `var(--imp-on-${role}-container)`);
                            }
                            const toasts = {
                                ok: probePair('', '', 'tmux-toast ok'),
                                warn: probePair('', '', 'tmux-toast warn'),
                                err: probePair('', '', 'tmux-toast err'),
                            };
                            const hdr = document.querySelector('.app > header');
                            const winTab = document.querySelector('.w-window-bar .w-win-tab.active');
                            const tabInd = document.querySelector('.w-win-tabs[data-indicator-ready="1"] > .imp-sliding-indicator');
                            const tabIndR = tabInd ? tabInd.getBoundingClientRect() : null;
                            const hdrBg = hdr ? normRgb(getComputedStyle(hdr).backgroundColor) : [0, 0, 0];
                            const tabCs = winTab ? getComputedStyle(winTab) : null;
                            const tabBg = tabCs ? normRgb(tabCs.backgroundColor) : [0, 0, 0];
                            const dlg = document.createElement('dialog');
                            dlg.className = 'imp-modal';
                            document.body.appendChild(dlg);
                            const dlgCs = getComputedStyle(dlg);
                            const dlgScheme = dlgCs.colorScheme;
                            const dlgScrollbar = dlgCs.scrollbarWidth;
                            dlg.remove();
                            const appEl = document.querySelector('.app');
                            const pbEl = document.querySelector('.app .pane-body');
                            byTheme[theme] = {
                                containers,
                                toasts,
                                hdrLum: relLum(hdrBg),
                                tabLum: relLum(tabBg),
                                tabShadow: tabCs ? tabCs.boxShadow : '',
                                hasTabIndicator: Boolean(tabIndR && tabIndR.width >= 10 && tabIndR.height >= 2),
                                docScheme: getComputedStyle(document.documentElement).colorScheme,
                                bodyScheme: getComputedStyle(document.body).colorScheme,
                                dlgScheme,
                                dlgScrollbar,
                                appScrollbar: appEl ? getComputedStyle(appEl).scrollbarWidth : '',
                                pbScrollbar: pbEl ? getComputedStyle(pbEl).scrollbarWidth : '',
                            };
                        }
                        document.documentElement.removeAttribute('data-theme');
                        return byTheme;
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                for theme in ("light", "dark"):
                    t = w4c_res[theme]
                    assert t["docScheme"] == theme and t["bodyScheme"] == theme and t["dlgScheme"] == theme, (theme, t)
                    assert t["appScrollbar"] == "thin" and t["pbScrollbar"] == "thin" and t["dlgScrollbar"] == "thin", (theme, t)
                    for role, p in t["containers"].items():
                        assert p["cr"] >= 5.5, f"[{theme}] --imp-{role}-container contrast {p['cr']:.2f} < 5.5: {p}"
                    for tk, tp in t["toasts"].items():
                        assert tp["cr"] >= 5.5, f"[{theme}] .tmux-toast.{tk} contrast {tp['cr']:.2f} < 5.5: {tp}"
                dark_c = w4c_res["dark"]["containers"]
                assert dark_c["warn"]["bg"][0] >= dark_c["warn"]["bg"][2] + 8, f"Dark --imp-warn-container shifted teal/blue: {dark_c['warn']}"
                assert dark_c["bad"]["bg"][0] > dark_c["bad"]["bg"][2] + 6, f"Dark --imp-bad-container shifted purple/blue: {dark_c['bad']}"
                assert dark_c["ok"]["bg"][1] > dark_c["ok"]["bg"][0] + 6, f"Dark --imp-ok-container lost green hue: {dark_c['ok']}"
                # Verify dark active window tab has crisp elevated contrast over header & accent bottom indicator
                assert abs(w4c_res["dark"]["tabLum"] - w4c_res["dark"]["hdrLum"]) >= 0.025 and (w4c_res["dark"]["tabShadow"] != "none" or w4c_res["dark"]["hasTabIndicator"]), w4c_res["dark"]

                # Verify 3-role grammar: Impromptu filter pills use --imp-accent-container (not solid --accent), and mobile height pairing
                await switch_window(win_by_name["Impromptu"])
                await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5})
                await asyncio.sleep(0.3)
                mob_w4c = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const normRgb = (c) => {
                            const cv = document.createElement('canvas'); cv.width = cv.height = 1;
                            const ctx = cv.getContext('2d'); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1);
                            const d = ctx.getImageData(0, 0, 1, 1).data;
                            return `rgb(${d[0]},${d[1]},${d[2]})`;
                        };
                        const probe = document.createElement('div');
                        probe.style.cssText = 'background:var(--imp-accent-container);color:var(--accent);';
                        document.body.appendChild(probe);
                        const pCs = getComputedStyle(probe);
                        const accentContainerRgb = normRgb(pCs.backgroundColor);
                        const accentRgb = normRgb(pCs.color);
                        probe.remove();
                        const pill = document.querySelector('.w-pill-btn.active');
                        const pillRow = document.querySelector('.w-pill-row');
                        const form = document.querySelector('.w-inline-form');
                        const formInp = form?.querySelector('input:not([type="checkbox"]):not([type="radio"])');
                        const formBtn = form?.querySelector('button');
                        const badge = document.querySelector('.imp-badge, .w-tag-chip');
                        return {
                            accentContainerRgb,
                            accentRgb,
                            pillBg: pill ? normRgb(getComputedStyle(pill).backgroundColor) : '',
                            pillH: pill ? pill.getBoundingClientRect().height : 0,
                            pillGap: pillRow ? parseFloat(getComputedStyle(pillRow).columnGap || getComputedStyle(pillRow).gap || '0') : 0,
                            inpH: formInp ? formInp.getBoundingClientRect().height : 0,
                            btnH: formBtn ? formBtn.getBoundingClientRect().height : 0,
                            badgeH: badge ? badge.getBoundingClientRect().height : 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                if mob_w4c["pillBg"]:
                    assert mob_w4c["pillBg"] == mob_w4c["accentContainerRgb"] and mob_w4c["pillBg"] != mob_w4c["accentRgb"], mob_w4c
                    assert 35.0 <= mob_w4c["pillH"] <= 41.0 and mob_w4c["pillGap"] >= 5.5, mob_w4c
                if mob_w4c["inpH"] > 0 and mob_w4c["btnH"] > 0:
                    assert mob_w4c["inpH"] >= 43.0 and mob_w4c["btnH"] >= 43.0 and abs(mob_w4c["inpH"] - mob_w4c["btnH"]) <= 2.0, mob_w4c
                if mob_w4c["badgeH"] > 0:
                    assert mob_w4c["badgeH"] <= 30.0, f"In-card metadata badge inflated: {mob_w4c}"

                assert "#3b82f6" not in tokens_css.lower() and "#2563eb" not in tokens_css.lower(), "Hardcoded hex blue found in tokens.css"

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
            "Chrome CDP select_styles test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test]
async fn skills_settings_tab_switch_mobile_and_desktop_cdp() {
    if !require_chrome_or_skip("select_styles_test") {
        return;
    }
    let u = Ui::start_seeded(
        "skills_settings_tab_switch.db",
        |store, _db| {
            upsert_agent(
                store,
                "lead",
                "lead",
                Some("coordinating"),
                Some(json!({ "model": "alpha-pro" })),
                None,
            );
            upsert_agent(
                store,
                "worker1",
                "worker",
                Some("testing"),
                Some(json!({ "model": "alpha-flash" })),
                None,
            );
            let mut entries = Vec::with_capacity(101);
            for i in 0..101 {
                let sname = format!("skill-{i:03}");
                entries.push(impromptu_skills::SkillEntry {
                    name: sname.clone(),
                    description: format!("Skill {i} description for Settings/Skills switch test"),
                    source: "default".to_string(),
                    path: Some(format!("/tmp/skills/{sname}/SKILL.md")),
                    enabled: true,
                    model_invocable: true,
                    user_invocable: true,
                });
            }
            let sk_state = impromptu_skills::SkillsState {
                loaded_count: entries.len(),
                invocable: entries.iter().map(|e| e.name.clone()).collect(),
                available: entries,
                ..Default::default()
            };
            impromptu_skills::sync_skills_state_to_store(
                store,
                &Caller::new("lead"),
                "lead",
                Some("lead"),
                &sk_state,
            )
            .unwrap();
            impromptu_skills::sync_skills_state_to_store(
                store,
                &Caller::new("worker1"),
                "worker1",
                Some("worker"),
                &sk_state,
            )
            .unwrap();
        },
        |mut c| {
            c.poll_ms = 25;
            c
        },
    )
    .await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]

async def main():
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=443,511", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(50):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "Chrome DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=20*1024*1024) as ws:
                mid = 0
                errs = []
                console_errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    await ws.send(json.dumps({"id": cid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            errs.append(msg.get("params"))
                        elif m == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            console_errs.append(msg.get("params"))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            res = msg.get("result", {})
                            assert "exceptionDetails" not in res, res
                            return res

                await call("Runtime.enable")
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True,
                })
                await call("Emulation.setTouchEmulationEnabled", {"enabled": True})

                for _ in range(60):
                    r = (await call("Runtime.evaluate", {
                        "expression": "Boolean(document.querySelector('#stage .pane[data-pane-id]') && window.IMP_OPEN_SETTINGS && window.IMP?.runCmd)",
                        "returnByValue": True,
                    }))["result"]["value"]
                    if r:
                        break
                    await asyncio.sleep(0.1)

                # Open Settings and split horizontally with Skills (Settings | Skills).
                await call("Runtime.evaluate", {
                    "expression": "window.IMP_OPEN_SETTINGS()",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                await asyncio.sleep(0.35)
                await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const p = document.querySelector('#stage .pane[data-pane-id]');
                        await window.IMP.runCmd({
                            cmd: 'split-window',
                            target: p.dataset.paneId,
                            dir: 'horizontal',
                            ratio: 0.45,
                            pane_kind: 'skills',
                            pane_title: 'Skills',
                        });
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                await asyncio.sleep(0.4)

                scroll_diag = (await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const list = document.querySelector('#stage .w-skills-list');
                        const body = document.querySelector('#stage .pane[data-pane-kind="skills"] .pane-body');
                        const scroller = (list && list.scrollHeight > list.clientHeight + 20) ? list : body;
                        if (scroller) scroller.scrollTop = 240;
                        return {
                            rows: list ? list.children.length : 0,
                            scrollTop: scroller ? scroller.scrollTop : 0,
                        };
                    })()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert scroll_diag["rows"] >= 100 and scroll_diag["scrollTop"] >= 200, f"Skills list did not scroll: {scroll_diag}"

                # Install DOM identity, row rebuild, and opacity-0 flicker probes.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const initialSkillsPane = document.querySelector('#stage .pane[data-pane-kind="skills"]');
                        window.__tabProbe = {
                            seenPaneById: initialSkillsPane ? { [initialSkillsPane.dataset.paneId]: initialSkillsPane } : {},
                            newPaneObjects: 0,
                            skillsRowsCreated: 0,
                            minOpacity: 1.0,
                        };
                        const stage = document.getElementById('stage');
                        const mo = new MutationObserver((muts) => {
                            for (const m of muts) {
                                for (const n of m.addedNodes) {
                                    if (n.nodeType === 1 && n.classList?.contains('pane')) {
                                        const pid = n.dataset.paneId || '';
                                        const prev = window.__tabProbe.seenPaneById[pid];
                                        if (prev && prev !== n) {
                                            window.__tabProbe.newPaneObjects++;
                                        } else if (!prev && pid) {
                                            window.__tabProbe.seenPaneById[pid] = n;
                                        }
                                        const pb = n.querySelector('.pane-body');
                                        if (pb) {
                                            const op = parseFloat(getComputedStyle(pb).opacity || '1');
                                            if (op < window.__tabProbe.minOpacity) window.__tabProbe.minOpacity = op;
                                        }
                                    }
                                    if (n.nodeType === 1 && n.classList?.contains('w-skills-list')) {
                                        window.__tabProbe.skillsRowsCreated += n.children.length;
                                    }
                                }
                            }
                        });
                        mo.observe(stage, { childList: true, subtree: true });
                    })()""",
                })

                # Switch Settings <-> Skills via mouse clicks and touch taps with realistic 8px tap jitter.
                for step in range(4):
                    pills = (await call("Runtime.evaluate", {
                        "expression": "Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => ({ id: p.dataset.paneId, text: p.textContent, active: p.classList.contains('active'), r: p.getBoundingClientRect().toJSON() }))",
                        "returnByValue": True,
                    }))["result"]["value"]
                    assert [p["text"] for p in pills] == ["Settings", "Skills"], f"Tab order flipped: {pills}"
                    target = [p for p in pills if not p["active"]][0]
                    cx = target["r"]["left"] + target["r"]["width"] / 2
                    cy = target["r"]["top"] + target["r"]["height"] / 2

                    if step % 2 == 0:
                        await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": cx, "y": cy, "button": "left", "clickCount": 1})
                        await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": cx, "y": cy, "button": "left", "clickCount": 1})
                    else:
                        await call("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": cx, "y": cy, "id": 70 + step}]})
                        await call("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": cx - 8, "y": cy + 2, "id": 70 + step}]})
                        await call("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
                        await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": cx - 8, "y": cy + 2, "button": "left", "clickCount": 1})
                        await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": cx - 8, "y": cy + 2, "button": "left", "clickCount": 1})

                    switched = False
                    for _ in range(30):
                        st = (await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const pills = Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => ({ text: p.textContent, active: p.classList.contains('active') }));
                                const panes = document.querySelectorAll('#stage .pane');
                                const body = document.querySelector('#stage .pane .pane-body');
                                const op = body ? parseFloat(getComputedStyle(body).opacity || '1') : 0;
                                return { pills, paneCount: panes.length, op };
                            })()""",
                            "returnByValue": True,
                        }))["result"]["value"]
                        assert st["paneCount"] == 1, f"Expected 1 visible #stage .pane in phone switcher, got {st}"
                        assert st["op"] >= 0.99, f"Visible opacity-0 flicker detected on tab switch: {st}"
                        if any(p["active"] and p["text"] == target["text"] for p in st["pills"]):
                            switched = True
                            break
                        await asyncio.sleep(0.015)
                    assert switched, f"Tab did not switch to {target['text']}"
                    await asyncio.sleep(0.15)

                probe = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                        probe: {
                            newPaneObjects: window.__tabProbe.newPaneObjects,
                            skillsRowsCreated: window.__tabProbe.skillsRowsCreated,
                            minOpacity: window.__tabProbe.minOpacity,
                        },
                        pills: Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => p.textContent),
                        skillsScrollTop: (() => {
                            const list = document.querySelector('#stage .w-skills-list');
                            const body = document.querySelector('#stage .pane[data-pane-kind="skills"] .pane-body');
                            const scroller = (list && list.scrollHeight > list.clientHeight + 20) ? list : body;
                            return scroller ? scroller.scrollTop : -1;
                        })(),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert errs == [] and console_errs == [], f"Console/page errors detected: errs={errs} console={console_errs}"
                assert probe["pills"] == ["Settings", "Skills"], f"Tab order flipped: {probe}"
                assert probe["probe"]["newPaneObjects"] == 0, f"Phone tab switch rebuilt .pane DOM: {probe}"
                assert probe["probe"]["skillsRowsCreated"] == 0, f"Skills rows rebuilt on tab switch: {probe}"
                assert probe["probe"]["minOpacity"] >= 0.99, f"@starting-style flicker occurred: {probe}"
                assert probe["skillsScrollTop"] >= 200, f"Skills scrollTop lost across tab switch: {probe}"

                # Rapid back-to-back click: click Settings then immediately click Skills (<10ms apart) -> must stay on Skills.
                await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const pills = Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill'));
                        const setPill = pills.find(p => p.textContent === 'Settings');
                        const skPill = pills.find(p => p.textContent === 'Skills');
                        setPill?.click();
                        skPill?.click();
                    })()""",
                })
                await asyncio.sleep(0.25)
                rapid_active = (await call("Runtime.evaluate", {
                    "expression": "document.querySelector('.pane-switcher-tabs .pane-pill.active')?.textContent || ''",
                    "returnByValue": True,
                }))["result"]["value"]
                assert rapid_active == "Skills", f"Rapid back-to-back click reverted to stale pane: {rapid_active}"

                # Deliberate >14px pill drag must not throw NotFoundError and must reorder cleanly.
                pill_rects = (await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => ({ text: p.textContent, r: p.getBoundingClientRect().toJSON() }))",
                    "returnByValue": True,
                }))["result"]["value"]
                p0, p1 = pill_rects[0], pill_rects[1]
                sx = p0["r"]["left"] + p0["r"]["width"] / 2
                sy = p0["r"]["top"] + p0["r"]["height"] / 2
                tx = p1["r"]["left"] + p1["r"]["width"] / 2
                ty = p1["r"]["top"] + p1["r"]["height"] / 2
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": sx, "y": sy, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": sx + 18, "y": sy, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": tx, "y": ty, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": tx, "y": ty, "button": "left", "clickCount": 1})
                await asyncio.sleep(0.25)
                assert errs == [] and console_errs == [], f"Console/page errors on pill drag: errs={errs} console={console_errs}"
                swapped_pills = (await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => p.textContent)",
                    "returnByValue": True,
                }))["result"]["value"]
                assert swapped_pills == ["Skills", "Settings"], f"Deliberate pill drag did not reorder: {swapped_pills}"
                # Drag back to restore Settings | Skills order for desktop check.
                pill_rects2 = (await call("Runtime.evaluate", {
                    "expression": "Array.from(document.querySelectorAll('.pane-switcher-tabs .pane-pill')).map(p => ({ text: p.textContent, r: p.getBoundingClientRect().toJSON() }))",
                    "returnByValue": True,
                }))["result"]["value"]
                q0, q1 = pill_rects2[0], pill_rects2[1]
                sx2 = q0["r"]["left"] + q0["r"]["width"] / 2
                sy2 = q0["r"]["top"] + q0["r"]["height"] / 2
                tx2 = q1["r"]["left"] + q1["r"]["width"] / 2
                ty2 = q1["r"]["top"] + q1["r"]["height"] / 2
                await call("Input.dispatchMouseEvent", {"type": "mousePressed", "x": sx2, "y": sy2, "button": "left", "clickCount": 1})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": sx2 + 18, "y": sy2, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": tx2, "y": ty2, "button": "left"})
                await call("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": tx2, "y": ty2, "button": "left", "clickCount": 1})
                await asyncio.sleep(0.25)

                # Desktop 1440x900 side-by-side Settings | Skills remains intact with 0 errors.
                await call("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False,
                })
                await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
                await asyncio.sleep(0.25)
                desk = (await call("Runtime.evaluate", {
                    "expression": """(() => ({
                        mode: document.body.dataset.viewportMode,
                        kinds: Array.from(document.querySelectorAll('#stage .pane')).map(p => p.dataset.paneKind),
                    }))()""",
                    "returnByValue": True,
                }))["result"]["value"]
                assert desk["mode"] == "desktop" and desk["kinds"] == ["settings", "skills"], desk
                assert errs == [] and console_errs == [], f"Desktop errors: errs={errs} console={console_errs}"
        finally:
            proc.terminate()
            proc.wait(timeout=5)

asyncio.run(main())
"#;

    let Some(out) = run_cdp_python_script(py, &[&format!("http://127.0.0.1:{}", u.addr.port())]).await else {
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Skills/Settings tab switch CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    u.end().await;
}
