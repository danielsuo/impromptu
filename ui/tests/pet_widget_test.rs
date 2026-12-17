//! Wave 2E integration + Chrome CDP tests for the flagship `pet` companion
//! widget and visual shell fit-and-finish polish in `tokens.css`.

mod common;

use common::*;

fn seed_pet_swarm(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        None,
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        Some("task-pet-1"),
        Some(json!({ "model": "alpha-flash" })),
        None,
    );
    let _ = store.commit(
        &[],
        &[impromptu_store::CommitOp::PutNode {
            id: Some("task-pet-1".into()),
            tags: vec!["task".into()],
            body: json!({ "title": "Wave 2E pet companion", "status": "in_progress" }),
            owner: "worker1".into(),
        }],
    );
}

fn seed_pet_attention(store: &impromptu_store::Store, _db: &std::path::Path) {
    upsert_agent(
        store,
        "lead",
        "lead",
        None,
        Some(json!({ "model": "alpha-pro" })),
        None,
    );
    upsert_agent(
        store,
        "worker1",
        "worker",
        None,
        Some(json!({ "model": "alpha-flash" })),
        Some(json!({ "last_error": "429 quota exhausted" })),
    );
}

async fn run_pet_cdp(u: &Ui, label: &str, body_py: &str) {
    let indented = body_py
        .lines()
        .map(|l| format!("                {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let py = format!(
        r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{{os.getuid()}}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={{udir}}", "--window-size=1440,900", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(50):
                try:
                    with open(f"{{udir}}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "Chrome DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=20*1024*1024) as ws:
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
                            errs.append(msg)
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {{}})

                await call("Runtime.enable")
{indented}
                assert not errs, f"JS runtime exceptions: {{errs}}"
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

asyncio.run(main())
"#
    );
    let addr_url = format!("http://{}/", u.addr);
    let Some(out) = run_cdp_python_script(&py, &[&addr_url]).await else {
        return;
    };
    assert!(
        out.status.success(),
        "{label} CDP test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn pet_widget_and_shell_polish_contracts() {
    let (u, _, _store) = Ui::start_seeded("pet_contracts.db", seed_pet_swarm, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let css_res = agent_test_common::http::raw_http(u.addr, "GET", "/tokens.css", &[], None).await;
    assert_eq!(css_res.status, 200);
    let css = css_res.body();
    for sel in [
        ".app > header .brand",
        ".app .pane.active",
        "#statusText::before",
        ".app > footer",
    ] {
        assert!(
            css.contains(sel),
            "/tokens.css missing shell selector '{sel}'"
        );
    }
    assert!(
        !css.contains(".imp-pet-pill"),
        "/tokens.css should not embed .imp-pet-* widget CSS"
    );

    let wjs_res = agent_test_common::http::raw_http(u.addr, "GET", "/widgets.js", &[], None).await;
    assert_eq!(wjs_res.status, 200);
    let wjs = wjs_res.body();
    for sym in [
        "IMP_PET",
        "/widgets/pet/index.js",
        "kind: 'pet'",
        "IMP_TMUX_STATE",
    ] {
        assert!(wjs.contains(sym), "/widgets.js missing '{sym}'");
    }
    assert!(
        !wjs.contains("createFab"),
        "/widgets.js must not reference createFab"
    );
    for forbidden in [
        "hide-pill",
        "show-pill",
        "Hide Pill",
        "Show Pill",
        "hidePill",
        "showPill",
    ] {
        assert!(
            !wjs.contains(forbidden),
            "/widgets.js must not expose '{forbidden}'"
        );
    }

    let pet_idx_res =
        agent_test_common::http::raw_http(u.addr, "GET", "/widgets/pet/index.js", &[], None).await;
    assert_eq!(pet_idx_res.status, 200);
    let pet_idx = pet_idx_res.body();
    for sym in [
        "deriveSwarmMood",
        "registerPetFeature",
        "imp-pet-pill",
        "kind: 'pet'",
    ] {
        assert!(
            pet_idx.contains(sym),
            "/widgets/pet/index.js missing '{sym}'"
        );
    }
    let pet_css_res =
        agent_test_common::http::raw_http(u.addr, "GET", "/widgets/pet/styles.js", &[], None)
            .await;
    assert_eq!(pet_css_res.status, 200);
    let pet_css = pet_css_res.body();
    for sym in ["imp-pet-styles", ".imp-pet-pill", "@keyframes imp-pet-bob"] {
        assert!(
            pet_css.contains(sym),
            "/widgets/pet/styles.js missing '{sym}'"
        );
    }

    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    if manifest_dir.join("widgets").is_dir() {
        assert!(
            manifest_dir.join("widgets/pet/index.ts").is_file()
                && manifest_dir.join("widgets/pet/styles.ts").is_file()
                && manifest_dir.join("widgets/pet/types.ts").is_file(),
            "ui/widgets/pet/ must own Swarm Companion feature sources"
        );
    }
    assert!(
        !manifest_dir.join("../plugins/pet").exists(),
        "plugins/pet/ must be removed now that Swarm Companion lives under ui/widgets/pet/"
    );

    let st = u.req("GET", "/api/state", None, 200).await;
    assert_eq!(st["agents"].as_array().map(|a| a.len()), Some(2));

    u.end().await;
}

#[tokio::test]
async fn pet_widget_live_mood_popover_pane_and_responsive_cdp() {
    if !common::require_chrome_or_skip("pet_widget_test") {
        return;
    }
    let (u, _, _store) = Ui::start_seeded("pet_cdp.db", seed_pet_swarm, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let body = r#"
for _ in range(40):
    r = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.getElementById('statusText')?.textContent === 'live' && document.getElementById('impPetBtn')?.dataset.petMood === 'working' && window.IMP?.state()?.agents?.length === 2)",
        "returnByValue": True,
    }))["result"]["value"]
    if r:
        break
    await asyncio.sleep(0.1)

desk = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.getElementById('impPetBtn');
        const st = document.getElementById('statusText');
        const brand = document.querySelector('.app > header .brand');
        const header = document.querySelector('.app > header');
        const footer = document.querySelector('.app > footer');
        return {
            inHeader: Boolean(header && btn && header.contains(btn)),
            footerHidden: Boolean(footer && getComputedStyle(footer).display === 'none'),
            statusText: st?.textContent || '',
            mood: btn?.dataset.petMood || '',
            lbl: btn?.querySelector('.imp-pet-label')?.textContent || '',
            cnt: btn?.querySelector('.imp-pet-count')?.textContent || '',
            title: btn?.title || '',
            brandRadius: brand ? getComputedStyle(brand).borderRadius : '',
            scrollW: document.documentElement.scrollWidth,
            clientW: document.documentElement.clientWidth,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert desk["inHeader"] and desk["footerHidden"] and desk["statusText"] == "live", desk
assert desk["mood"] == "working" and desk["lbl"] == "1 working" and desk["cnt"] == "1", desk
assert desk["brandRadius"] == "6px" and desk["scrollW"] <= desk["clientW"] + 1, desk

await call("Runtime.evaluate", {"expression": "window.IMP.setTheme('dark'); document.getElementById('impPetBtn').click();", "returnByValue": True})
await asyncio.sleep(0.05)
pop = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const p = document.getElementById('impPetPopover');
        const btn = document.getElementById('impPetBtn');
        return {
            open: Boolean(p && !p.hidden),
            role: p?.getAttribute('role') || '',
            expanded: btn?.getAttribute('aria-expanded') || '',
            focusAgents: Array.from(p?.querySelectorAll('[data-pet-agent]') || []).map(e => e.dataset.petAgent),
            kpis: Array.from(p?.querySelectorAll('.imp-pet-kpi-val') || []).map(e => e.textContent),
            moodTag: p?.querySelector('.imp-pet-mood-tag')?.textContent || '',
            sectionLbl: p?.querySelector('.imp-pet-section-lbl')?.textContent || '',
            workingIsOk: Boolean(p?.querySelector('.imp-pet-kpi-val')?.classList.contains('is-ok')),
            darkTheme: document.documentElement.getAttribute('data-theme'),
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert pop["open"] and pop["role"] == "dialog" and pop["expanded"] == "true", pop
assert pop["focusAgents"] == ["worker1"] and pop["kpis"] == ["1", "0", "1", "0"] and pop["darkTheme"] == "dark", pop
assert pop["moodTag"] == "working" and pop["sectionLbl"] == "Agents (2)" and pop["workingIsOk"], pop

# P1 regression check: focusing + clicking .imp-pet-stage-btn + firing unchanged SSE events preserves node identity, focus & is-pat hop.
pat_res = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const stage = document.querySelector('#impPetPopover .imp-pet-stage-btn');
        window.__petStageRef = stage;
        stage.focus();
        stage.click();
        window.dispatchEvent(new CustomEvent('imp-store-event', { detail: { kind: 'refresh' } }));
        window.TMUX_RERENDER?.();
        return new Promise((resolve) => queueMicrotask(() => {
            const cur = document.querySelector('#impPetPopover .imp-pet-stage-btn');
            resolve({
                sameNode: cur === window.__petStageRef,
                focused: document.activeElement === window.__petStageRef,
                hasPatClass: Boolean(cur?.querySelector('.imp-pet-svg')?.classList.contains('is-pat')),
            });
        }));
    })()""",
    "awaitPromise": True,
    "returnByValue": True,
}))["result"]["value"]
assert pat_res == {"sameNode": True, "focused": True, "hasPatClass": True}, pat_res

await call("Runtime.evaluate", {"expression": "document.querySelector('#impPetPopover [data-pet-action=\"quiet\"]').click()", "returnByValue": True})
await asyncio.sleep(0.05)
quiet_res = (await call("Runtime.evaluate", {
    "expression": "({ pressed: document.querySelector('#impPetPopover [data-pet-action=\"quiet\"]')?.getAttribute('aria-pressed'), svgQuiet: document.querySelector('#impPetPopover .imp-pet-svg')?.dataset.petQuiet || '' })",
    "returnByValue": True,
}))["result"]["value"]
assert quiet_res == {"pressed": "true", "svgQuiet": "1"}, quiet_res

await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Escape", "code": "Escape", "windowsVirtualKeyCode": 27})
await asyncio.sleep(0.05)
after_esc = (await call("Runtime.evaluate", {
    "expression": "({ hidden: Boolean(document.getElementById('impPetPopover')?.hidden), activeId: document.activeElement?.id || '' })",
    "returnByValue": True,
}))["result"]["value"]
assert after_esc["hidden"] and after_esc["activeId"] == "impPetBtn", after_esc

await call("Runtime.evaluate", {"expression": "document.getElementById('impPetBtn').click(); document.querySelector('#impPetPopover [data-pet-action=\"pin-pane\"]').click();", "returnByValue": True})
pane_mounted = False
for _ in range(30):
    pane_mounted = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.querySelector('#stage .pane[data-pane-kind=\"pet\"] [data-imp-pet-pane=\"1\"]'))",
        "returnByValue": True,
    }))["result"]["value"]
    if pane_mounted:
        break
    await asyncio.sleep(0.1)
assert pane_mounted, "pet pane did not mount after Pin Pane"

await call("Runtime.evaluate", {"expression": "document.getElementById('impPetBtn').click()", "returnByValue": True})
await asyncio.sleep(0.05)
no_hide = (await call("Runtime.evaluate", {
    "expression": """(() => ({
        hideBtn: Boolean(document.querySelector('#impPetPopover [data-pet-action="hide-pill"]')),
        showBtn: Boolean(document.querySelector('#stage .pane[data-pane-kind="pet"] [data-pet-action="show-pill"]')),
        apiHide: typeof window.IMP_PET?.hide,
        apiShow: typeof window.IMP_PET?.show,
        prefs: window.IMP_PET?.prefs?.(),
    }))()""",
    "returnByValue": True,
}))["result"]["value"]
assert not no_hide["hideBtn"] and not no_hide["showBtn"], no_hide
assert no_hide["apiHide"] == "undefined" and no_hide["apiShow"] == "undefined", no_hide
assert "hidden" not in (no_hide["prefs"] or {}), no_hide

# Regression: legacy persisted `hidden: true` in localStorage must be ignored and scrubbed on load so the pill stays visible.
await call("Runtime.evaluate", {
    "expression": "window.localStorage.setItem('imp.pet.prefs', JSON.stringify({ quiet: true, hidden: true }))",
    "returnByValue": True,
})
await call("Page.reload")
await asyncio.sleep(0.2)
recovered = None
for _ in range(40):
    try:
        ready = (await call("Runtime.evaluate", {
            "expression": "Boolean(document.getElementById('statusText')?.textContent === 'live' && document.getElementById('impPetBtn') && window.IMP?.state()?.agents?.length === 2)",
            "returnByValue": True,
        }))["result"]["value"]
        if ready:
            recovered = (await call("Runtime.evaluate", {
                "expression": """(() => {
                    const btn = document.getElementById('impPetBtn');
                    const br = btn?.getBoundingClientRect();
                    const raw = window.localStorage.getItem('imp.pet.prefs');
                    return {
                        present: Boolean(btn),
                        hiddenAttr: Boolean(btn?.hidden),
                        btnW: br ? Math.round(br.width) : 0,
                        rawPrefs: raw ? JSON.parse(raw) : null,
                        apiPrefs: window.IMP_PET?.prefs?.(),
                    };
                })()""",
                "returnByValue": True,
            }))["result"]["value"]
            break
    except Exception:
        pass
    await asyncio.sleep(0.1)
assert recovered and recovered["present"] and not recovered["hiddenAttr"] and recovered["btnW"] > 20, recovered
assert recovered["rawPrefs"] == {"quiet": True} and recovered["apiPrefs"] == {"quiet": True}, recovered

await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-reduced-motion", "value": "reduce"}]})
await asyncio.sleep(0.15)
mob = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.getElementById('impPetBtn');
        const lbl = btn?.querySelector('.imp-pet-label');
        const br = btn?.getBoundingClientRect();
        return {
            scrollW: document.documentElement.scrollWidth,
            clientW: document.documentElement.clientWidth,
            lblDisplay: lbl ? getComputedStyle(lbl).display : '',
            btnW: br ? Math.round(br.width) : 0,
            btnRight: br ? Math.round(br.right) : 0,
            reducedMotion: matchMedia('(prefers-reduced-motion: reduce)').matches,
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert mob["scrollW"] <= mob["clientW"] + 1 and mob["lblDisplay"] == "none", mob
assert mob["btnW"] > 20 and mob["btnRight"] <= 391 and mob["reducedMotion"], mob
"#;

    run_pet_cdp(&u, "pet_widget_live", body).await;
    u.end().await;
}

#[tokio::test]
async fn pet_widget_attention_mood_and_agent_jump_cdp() {
    if !common::require_chrome_or_skip("pet_widget_test") {
        return;
    }
    let (u, _, _store) = Ui::start_seeded("pet_attn_cdp.db", seed_pet_attention, |mut c| {
        c.poll_ms = 25;
        c
    })
    .await;

    let body = r#"
for _ in range(40):
    ready = (await call("Runtime.evaluate", {
        "expression": "document.getElementById('impPetBtn')?.dataset.petMood === 'attention'",
        "returnByValue": True,
    }))["result"]["value"]
    if ready:
        break
    await asyncio.sleep(0.1)

attn = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.getElementById('impPetBtn');
        btn.click();
        const row = document.querySelector('#impPetPopover [data-pet-agent="worker1"]');
        const cntEl = btn?.querySelector('.imp-pet-count');
        const popTag = document.querySelector('#impPetPopover .imp-pet-mood-tag');
        const popSvg = document.querySelector('#impPetPopover .imp-pet-svg');
        return {
            mood: btn?.dataset.petMood || '',
            severity: btn?.dataset.petSeverity || '',
            cnt: cntEl?.textContent || '',
            cntDisplay: cntEl ? getComputedStyle(cntEl).display : '',
            lbl: btn?.querySelector('.imp-pet-label')?.textContent || '',
            popTagSeverity: popTag?.dataset.petSeverity || '',
            popSvgSeverity: popSvg?.dataset.petSeverity || '',
            inspectBtn: Boolean(document.querySelector('#impPetPopover [data-pet-action="open-agents"]')),
            detail: row?.querySelector('.imp-pet-focus-detail')?.textContent || '',
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert attn["mood"] == "attention" and attn["severity"] == "bad", attn
assert attn["cnt"] == "!1" and attn["lbl"] == "1 alert" and attn["cntDisplay"] == "none", attn
assert attn["popTagSeverity"] == "bad" and attn["popSvgSeverity"] == "bad" and attn["inspectBtn"], attn
assert "429 quota exhausted" in attn["detail"], attn

# Verify stale-only attention renders amber warn severity (`2 stale`) in pill & popover without `!` alarm.
await call("Runtime.evaluate", {
    "expression": """(() => {
        const orig = window.IMP.state.bind(window.IMP);
        window.IMP.state = () => ({
            ...orig(),
            agents: [
                { id: 's1', status: 'stale', stale: true },
                { id: 's2', status: 'stale', stale: true },
            ],
        });
        window.dispatchEvent(new CustomEvent('imp-store-state'));
    })()""",
})
await asyncio.sleep(0.15)
stale_attn = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.getElementById('impPetBtn');
        const popTag = document.querySelector('#impPetPopover .imp-pet-mood-tag');
        const popSvg = document.querySelector('#impPetPopover .imp-pet-svg');
        const cntEl = btn?.querySelector('.imp-pet-count');
        return {
            mood: btn?.dataset.petMood || '',
            severity: btn?.dataset.petSeverity || '',
            lbl: btn?.querySelector('.imp-pet-label')?.textContent || '',
            cntDisplay: cntEl ? getComputedStyle(cntEl).display : '',
            popTagText: popTag?.textContent || '',
            popTagSeverity: popTag?.dataset.petSeverity || '',
            popSvgSeverity: popSvg?.dataset.petSeverity || '',
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert stale_attn["mood"] == "attention" and stale_attn["severity"] == "warn", stale_attn
assert stale_attn["lbl"] == "2 stale" and stale_attn["cntDisplay"] == "none", stale_attn
assert stale_attn["popTagText"] == "stale" and stale_attn["popTagSeverity"] == "warn", stale_attn
assert stale_attn["popSvgSeverity"] == "warn", stale_attn

await call("Runtime.evaluate", {
    "expression": "document.querySelector('#impPetPopover [data-pet-action=\"open-agents\"]')?.click()",
    "returnByValue": True,
})
jumped = False
for _ in range(30):
    jumped = (await call("Runtime.evaluate", {
        "expression": "Boolean(document.getElementById('impPetPopover')?.hidden && document.querySelector('.w-win-tab.active')?.textContent === 'Agents')",
        "returnByValue": True,
    }))["result"]["value"]
    if jumped:
        break
    await asyncio.sleep(0.1)
assert jumped, "Clicking attention agent row did not jump to Agents window"

# Verify tasks-only active state (working=0, tasksInProgress=2) distinguishes tasks from idle agents.
await call("Runtime.evaluate", {
    "expression": """(() => {
        const orig = window.IMP.state.bind(window.IMP);
        window.IMP.state = () => ({
            ...orig(),
            agents: [
                { id: 'w1', status: 'idle', offline: false },
                { id: 'w2', status: 'idle', offline: false },
            ],
            nodes: [
                { id: 't1', tags: ['task'], status: 'in_progress', body: { status: 'in_progress' } },
                { id: 't2', tags: ['task'], status: 'in_progress', body: { status: 'in_progress' } },
                { id: 't3', tags: ['task'], status: 'in_review', body: { status: 'in_review' } },
            ],
        });
        window.dispatchEvent(new CustomEvent('imp-store-state'));
    })()""",
})
await asyncio.sleep(0.15)
tasks_only = (await call("Runtime.evaluate", {
    "expression": """(() => {
        const btn = document.getElementById('impPetBtn');
        btn?.click();
        const p = document.getElementById('impPetPopover');
        const tag = p?.querySelector('.imp-pet-mood-tag');
        return {
            mood: btn?.dataset.petMood || '',
            lbl: btn?.querySelector('.imp-pet-label')?.textContent || '',
            cnt: btn?.querySelector('.imp-pet-count')?.textContent || '',
            title: btn?.title || '',
            popOpen: Boolean(p && !p.hidden),
            popTagText: tag?.textContent || '',
            popTagMood: tag?.dataset.petMood || '',
            popSubs: Array.from(p?.querySelectorAll('.imp-pet-sub') || []).map(e => e.textContent || ''),
            sectionLbl: p?.querySelector('.imp-pet-section-lbl')?.textContent || '',
            kpis: Array.from(p?.querySelectorAll('.imp-pet-kpi-val') || []).map(e => e.textContent || ''),
            workingIsOk: Boolean(p?.querySelector('.imp-pet-kpi-val')?.classList.contains('is-ok')),
            tasksBar: p?.querySelector('.imp-pet-tasks-bar')?.textContent || '',
        };
    })()""",
    "returnByValue": True,
}))["result"]["value"]
assert tasks_only["mood"] == "working" and tasks_only["lbl"] == "2 tasks active" and tasks_only["cnt"] == "2", tasks_only
assert "2 tasks in progress" in tasks_only["title"], tasks_only
assert tasks_only["popOpen"] and tasks_only["popTagMood"] == "working" and tasks_only["popTagText"] == "tasks active", tasks_only
assert tasks_only["popSubs"] == ["2 tasks in progress · 2 idle agents", "0 agents working · 1 in review"], tasks_only
assert tasks_only["sectionLbl"] == "Agents (2)" and tasks_only["kpis"] == ["0", "0", "2", "0"] and not tasks_only["workingIsOk"], tasks_only
assert tasks_only["tasksBar"] == "Tasks: 2 active · 1 review · 0 todo", tasks_only
"#;

    run_pet_cdp(&u, "pet_widget_attention", body).await;
    u.end().await;
}
