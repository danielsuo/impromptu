use super::common::*;

#[tokio::test] // allow_core_test
async fn dynamic_plugins_and_skill_paths_lifecycle_and_cdp() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_plug = tmp.path().join("cfg_plug");
    let dyn_plug = tmp.path().join("dyn_plug");
    let cdp_plug = tmp.path().join("cdp_plug");
    let bad_plug_missing = tmp.path().join("bad_missing");
    let bad_plug_escape = tmp.path().join("bad_escape");
    let bad_plug_reserved = tmp.path().join("bad_reserved");
    for d in [
        cfg_plug.join("assets"),
        dyn_plug.join("assets"),
        dyn_plug.join("layouts"),
        cdp_plug.join("assets"),
        bad_plug_missing.clone(),
        bad_plug_escape.clone(),
        bad_plug_reserved.clone(),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        cfg_plug.join("plugin.toml"),
        "name = \"cfg_plug\"\nversion = \"0.1.0\"\n[[widgets]]\nkind = \"cfg-card\"\ntitle = \"Cfg Card\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .unwrap();
    std::fs::write(
        cfg_plug.join("assets/card.js"),
        "window.TMUX_WIDGETS['cfg_plug:cfg-card']=()=>{};",
    )
    .unwrap();

    std::fs::write(
        dyn_plug.join("plugin.toml"),
        "name = \"dyn_plug\"\nversion = \"0.2.0\"\n[[widgets]]\nkind = \"dyn-card\"\ntitle = \"Dyn Card\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .unwrap();
    std::fs::write(
        dyn_plug.join("assets/card.js"),
        "window.TMUX_WIDGETS['dyn_plug:dyn-card']=()=>{};",
    )
    .unwrap();
    std::fs::write(
        dyn_plug.join("layouts/dyn_layout.tmux"),
        "new-session -n dyn\nset-pane -t p1 -k dyn_plug:dyn-card -T \"Dyn\"\n",
    )
    .unwrap();

    std::fs::write(
        cdp_plug.join("plugin.toml"),
        "name = \"cdp_plug\"\nversion = \"0.3.0\"\n[[widgets]]\nkind = \"cdp-card\"\ntitle = \"CDP Card\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .unwrap();
    std::fs::write(
        cdp_plug.join("assets/card.js"),
        "window.TMUX_WIDGETS['cdp_plug:cdp-card']=()=>{};",
    )
    .unwrap();

    std::fs::write(
        bad_plug_escape.join("plugin.toml"),
        "name = \"bad_escape\"\n[[widgets]]\nkind = \"esc\"\nmode = \"module\"\nentry = \"../escape.js\"\n",
    )
    .unwrap();
    std::fs::write(
        bad_plug_reserved.join("plugin.toml"),
        "name = \"bad_reserved\"\n[[tables]]\nname = \"plugins\"\nprimary_key = \"name\"\n[[tables.columns]]\nname = \"name\"\ntype = \"text\"\n",
    )
    .unwrap();

    let cfg_skills = tmp.path().join("cfg_skills");
    let dyn_skills = tmp.path().join("dyn_skills");
    let cdp_skills = tmp.path().join("cdp_skills");
    let empty_skills = tmp.path().join("empty_skills");
    for d in [
        cfg_skills.join("cfg-skill"),
        dyn_skills.join("dyn-skill"),
        cdp_skills.join("cdp-skill"),
        empty_skills.clone(),
    ] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(
        cfg_skills.join("cfg-skill/SKILL.md"),
        "---\nname: cfg-skill\ndescription: Cfg Skill\n---\nCFG",
    )
    .unwrap();
    std::fs::write(
        dyn_skills.join("dyn-skill/SKILL.md"),
        "---\nname: dyn-skill\ndescription: Dyn Skill\n---\nDYN",
    )
    .unwrap();
    std::fs::write(
        cdp_skills.join("cdp-skill/SKILL.md"),
        "---\nname: cdp-skill\ndescription: CDP Skill\n---\nCDP",
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.cfg_plug]\nallow = [\"widgets\", \"layouts\"]\n\n[plugins.dyn_plug]\nallow = [\"widgets\", \"layouts\"]\n\n[plugins.cdp_plug]\nallow = [\"widgets\", \"layouts\"]\n\n[skills]\npaths = [\"{}\"]\n",
            cfg_plug.display(),
            cfg_skills.display(),
        ),
    )
    .unwrap();

    let tok = "step5-tok";
    let auth = [("Authorization", "Bearer step5-tok")];
    let u = Ui::start_cfg("step5_dyn.db", |mut c| {
        c.config_path = Some(cfg_path.clone());
        c.auth_token = Some(tok.into());
        c
    })
    .await;

    // 1. Seeded config plugin and skill path appear in GET endpoints and /api/state.
    let gp = u.http("GET", "/api/plugins", &auth, None).await;
    assert_eq!(gp.status, 200, "{}", gp.body());
    let gp_v: Value = serde_json::from_str(gp.body()).unwrap();
    assert_eq!(gp_v["plugins"].as_array().unwrap().len(), 1);
    assert_eq!(gp_v["plugins"][0]["name"], json!("cfg_plug"));

    let gs = u.http("GET", "/api/skills/paths", &auth, None).await;
    assert_eq!(gs.status, 200, "{}", gs.body());
    let gs_v: Value = serde_json::from_str(gs.body()).unwrap();
    assert_eq!(gs_v["skill_paths"].as_array().unwrap().len(), 1);

    // 2. Invalid/escaping/reserved plugin & empty/missing skill paths fail closed with 400.
    for bad in [&bad_plug_missing, &bad_plug_escape, &bad_plug_reserved] {
        let res = u
            .http(
                "POST",
                "/api/plugins",
                &auth,
                Some(&serde_json::to_string(&json!({ "path": bad.display().to_string() })).unwrap()),
            )
            .await;
        assert_eq!(res.status, 400, "expected 400 for {}: {}", bad.display(), res.body());
    }
    for bad in [&empty_skills, &tmp.path().join("missing_skills")] {
        let res = u
            .http(
                "POST",
                "/api/skills/paths",
                &auth,
                Some(&serde_json::to_string(&json!({ "path": bad.display().to_string() })).unwrap()),
            )
            .await;
        assert_eq!(res.status, 400, "expected 400 for {}: {}", bad.display(), res.body());
    }

    // 3. Dynamically add plugin + toggle off/on + verify live widget/layout serving.
    let add_p = u
        .http(
            "POST",
            "/api/plugins",
            &auth,
            Some(
                &serde_json::to_string(&json!({ "path": dyn_plug.display().to_string() })).unwrap(),
            ),
        )
        .await;
    assert_eq!(add_p.status, 200, "{}", add_p.body());
    assert_eq!(u.http("GET", "/widgets/plugins/dyn_plug/dyn-card.js", &auth, None).await.status, 200);
    let st_add: Value =
        serde_json::from_str(u.http("GET", "/api/state", &auth, None).await.body()).unwrap();
    assert!(
        st_add["oop_widgets"].as_array().unwrap().iter().any(|w| w["id"] == "dyn_plug:dyn-card"),
        "expected dyn_plug:dyn-card in oop_widgets: {st_add}"
    );
    assert!(
        st_add["oop_layouts"].as_array().unwrap().iter().any(|l| l["id"] == "dyn_plug:dyn_layout"),
        "expected dyn_plug:dyn_layout in oop_layouts: {st_add}"
    );
    let api_plugins: Value =
        serde_json::from_str(u.http("GET", "/api/plugins", &auth, None).await.body()).unwrap();
    assert!(api_plugins["graph"]["nodes"].is_array(), "missing graph.nodes: {api_plugins}");
    assert!(api_plugins["graph"]["edges"].is_array(), "missing graph.edges: {api_plugins}");
    let dyn_row = api_plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "dyn_plug")
        .unwrap();
    assert_eq!(dyn_row["impact"]["widgets"], json!(["dyn_plug:dyn-card"]));
    assert_eq!(dyn_row["impact"]["layouts"], json!(["dyn_plug:dyn_layout"]));

    let tog_off =
        u.http("POST", "/api/plugins/dyn_plug/toggle", &auth, Some(r#"{"enabled":false}"#)).await;
    assert_eq!(tog_off.status, 200, "{}", tog_off.body());
    assert_eq!(u.http("GET", "/widgets/plugins/dyn_plug/dyn-card.js", &auth, None).await.status, 404);
    let st_off: Value =
        serde_json::from_str(u.http("GET", "/api/state", &auth, None).await.body()).unwrap();
    assert!(
        !st_off["oop_widgets"].as_array().unwrap().iter().any(|w| w["id"] == "dyn_plug:dyn-card"),
        "disabled dyn_plug still exposed in oop_widgets"
    );

    let tog_on =
        u.http("POST", "/api/plugins/dyn_plug/toggle", &auth, Some(r#"{"enabled":true}"#)).await;
    assert_eq!(tog_on.status, 200, "{}", tog_on.body());
    assert_eq!(u.http("GET", "/widgets/plugins/dyn_plug/dyn-card.js", &auth, None).await.status, 200);

    // Removing config-seeded plugin writes tombstone so /api/state reload never resurrects it.
    let del_cfg = u.http("DELETE", "/api/plugins/cfg_plug", &auth, None).await;
    assert_eq!(del_cfg.status, 200, "{}", del_cfg.body());
    let st_after_del: Value =
        serde_json::from_str(u.http("GET", "/api/state", &auth, None).await.body()).unwrap();
    assert!(
        !st_after_del["plugins"].as_array().unwrap().iter().any(|p| p["name"] == "cfg_plug"),
        "removed config plugin resurrected on /api/state"
    );

    // 4. Dynamically add skill path, toggle config path off/on, and remove cleanly.
    let add_s = u
        .http(
            "POST",
            "/api/skills/paths",
            &auth,
            Some(
                &serde_json::to_string(&json!({ "path": dyn_skills.display().to_string() }))
                    .unwrap(),
            ),
        )
        .await;
    assert_eq!(add_s.status, 200, "{}", add_s.body());
    let add_s_v: Value = serde_json::from_str(add_s.body()).unwrap();
    let dyn_sp_id = add_s_v["skill_path"]["id"].as_str().unwrap().to_string();
    let st_sk: Value =
        serde_json::from_str(u.http("GET", "/api/state", &auth, None).await.body()).unwrap();
    assert!(
        st_sk["skills"].as_array().unwrap().iter().any(|s| s["name"] == "dyn-skill"),
        "expected dyn-skill in skills: {st_sk}"
    );

    let cfg_sp_id = std::fs::canonicalize(&cfg_skills).unwrap().display().to_string();
    let sk_off = u
        .http(
            "POST",
            "/api/skills/paths/toggle",
            &auth,
            Some(&serde_json::to_string(&json!({ "id": cfg_sp_id, "enabled": false })).unwrap()),
        )
        .await;
    assert_eq!(sk_off.status, 200, "{}", sk_off.body());
    let st_sk_off: Value =
        serde_json::from_str(u.http("GET", "/api/state", &auth, None).await.body()).unwrap();
    assert!(
        !st_sk_off["skills"].as_array().unwrap().iter().any(|s| s["name"] == "cfg-skill"),
        "disabled cfg-skill should be pruned from skills"
    );
    assert_eq!(
        st_sk_off["skill_paths"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == cfg_sp_id)
            .unwrap()["enabled"],
        json!(false)
    );

    let del_sp = u
        .http(
            "DELETE",
            "/api/skills/paths",
            &auth,
            Some(&serde_json::to_string(&json!({ "id": dyn_sp_id })).unwrap()),
        )
        .await;
    assert_eq!(del_sp.status, 200, "{}", del_sp.body());

    // 5. Real Chrome CDP check: Settings -> Plugins & Skills tab on desktop (1440x900) + mobile (390x844), dark & light.
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets
base_url, tok, cdp_plug, cdp_skills = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900",
         f"{base_url}/?token={tok}"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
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
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.getElementById('settingsBtn'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-settings-mode=\"plugins\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"plugins\"]').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-plugins-card]') && document.querySelector('[data-skill-paths-card]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)

                # Add plugin via UI form
                await call("Runtime.evaluate", {
                    "expression": f"(() => {{ const inp = document.querySelector('[data-plugin-path-input]'); inp.value = {json.dumps(cdp_plug)}; inp.dispatchEvent(new Event('input', {{bubbles:true}})); document.querySelector('[data-action=\"plugin-add\"]').click(); }})()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-plugin-row=\"cdp_plug\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("cdp_plug did not appear in UI list")

                # Add skill path via UI form
                await call("Runtime.evaluate", {
                    "expression": f"(() => {{ const inp = document.querySelector('[data-skill-path-input]'); inp.value = {json.dumps(cdp_skills)}; inp.dispatchEvent(new Event('input', {{bubbles:true}})); document.querySelector('[data-action=\"skill-path-add\"]').click(); }})()",
                    "returnByValue": True,
                })
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "document.querySelectorAll('[data-skill-path-row]').length >= 2", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    diag = await call("Runtime.evaluate", {
                        "expression": "(() => ({ rows: Array.from(document.querySelectorAll('[data-skill-path-row]')).map(e => e.getAttribute('data-skill-path-row')), banner: document.querySelector('.w-settings-banner, .w-banner, .imp-banner')?.textContent || '', inputVal: document.querySelector('[data-skill-path-input]')?.value || '', cardText: document.querySelector('[data-skill-paths-card]')?.textContent || '' }))()",
                        "returnByValue": True,
                    })
                    raise AssertionError(f"cdp_skills did not appear in UI list: {diag}")

                # Verify desktop (1440x900) and mobile (390x844) across dark & light themes.
                for w, h in [(1440, 900), (390, 844)]:
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": w < 600})
                    for theme in ("dark", "light"):
                        await call("Runtime.evaluate", {"expression": f"document.documentElement.dataset.theme = '{theme}'", "returnByValue": True})
                        await asyncio.sleep(0.1)
                        chk = await call("Runtime.evaluate", {
                            "expression": """(() => {
                                const root = document.querySelector('[data-widget="settings"]');
                                const pCard = document.querySelector('[data-plugins-card]');
                                const sCard = document.querySelector('[data-skill-paths-card]');
                                return {
                                    ok: Boolean(root && pCard && sCard),
                                    docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                                    rootRect: root ? root.getBoundingClientRect().width : 0,
                                    pRect: pCard ? pCard.getBoundingClientRect().width : 0,
                                    sRect: sCard ? sCard.getBoundingClientRect().width : 0,
                                };
                            })()""",
                            "returnByValue": True,
                        })
                        v = chk["result"]["value"]
                        assert v["ok"] and v["docOverflow"] <= 1, f"Layout issue at {w}x{h} {theme}: {v}"
                        assert v["pRect"] > 100 and v["sRect"] > 100, f"Collapsed cards at {w}x{h} {theme}: {v}"

                # Verify zero OOP wording in Settings -> Plugins & Skills tab and card.
                oop_chk = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const tab = document.querySelector('[data-settings-mode="plugins"]');
                        const card = document.querySelector('[data-plugins-card]');
                        return {
                            tabText: tab ? tab.textContent.trim() : '',
                            hasOop: Boolean((card && /\\bOOP\\b/i.test(card.textContent || '')) || (tab && /\\bOOP\\b/i.test(tab.textContent || ''))),
                            hasCompact: Boolean(card && /\\bw:\\d+\\s+l:\\d+/.test(card.textContent || '')),
                        };
                    })()""",
                    "returnByValue": True,
                })
                assert oop_chk["result"]["value"]["tabText"] == "Plugins & Skills", oop_chk
                assert not oop_chk["result"]["value"]["hasOop"], oop_chk
                assert not oop_chk["result"]["value"]["hasCompact"], oop_chk

                # Switch to dedicated Dependency Graph tab and verify interactive graph, legend, zoom/fit, hover highlight + tooltip, click-to-inspect, and filter
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"graph\"]').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-graph-node=\"plugin:cdp_plug\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                graph_chk = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        const g = document.querySelector('[data-plugin-graph]');
                        const legend = document.querySelector('[data-plugin-graph-legend]');
                        const fitBtn = document.querySelector('[data-graph-zoom-fit]');
                        const zoomInBtn = document.querySelector('[data-graph-zoom-in]');
                        const insp = document.querySelector('[data-plugin-inspector]');
                        const pNode = document.querySelector('[data-graph-node="plugin:cdp_plug"]');
                        const wNode = document.querySelector('[data-graph-node="widget:cdp_plug:cdp-card"]');
                        if (!g || !legend || !fitBtn || !zoomInBtn || !insp || !pNode || !wNode) return { ok: false, reason: 'missing graph nodes' };
                        zoomInBtn.click();
                        const zoomedW = document.querySelector('.pg-svg')?.style.width || '';
                        fitBtn.click();
                        const fitW = document.querySelector('.pg-svg')?.style.width || '';
                        pNode.dispatchEvent(new MouseEvent('mouseenter', { bubbles: true }));
                        const tip = document.querySelector('[data-plugin-graph-tooltip]');
                        const tipText = tip && !tip.hidden ? tip.textContent : '';
                        const hoveredHighlighted = pNode.classList.contains('is-highlighted') && wNode.classList.contains('is-highlighted');
                        pNode.dispatchEvent(new MouseEvent('mouseleave', { bubbles: true }));
                        pNode.dispatchEvent(new MouseEvent('click', { bubbles: true }));
                        const pNodeAfter = document.querySelector('[data-graph-node="plugin:cdp_plug"]');
                        const impact = document.querySelector('[data-plugin-impact="cdp_plug"]')?.textContent || '';
                        const inspText = document.querySelector('[data-plugin-inspector]')?.textContent || '';
                        return {
                            ok: true,
                            zoomedW,
                            fitW,
                            tipText,
                            hoveredHighlighted,
                            selected: pNodeAfter?.getAttribute('data-selected'),
                            impact,
                            inspHasPlugin: inspText.includes('cdp_plug'),
                            edgesCount: document.querySelectorAll('[data-graph-edge]').length,
                        };
                    })()""",
                    "returnByValue": True,
                })
                gv = graph_chk["result"]["value"]
                assert gv["ok"] and gv["zoomedW"] == "120%" and gv["fitW"] == "100%", gv
                assert gv["hoveredHighlighted"] and "cdp_plug" in gv["tipText"], gv
                assert gv["selected"] == "1" and gv["inspHasPlugin"] and "widget:cdp_plug:cdp-card" in gv["impact"], gv
                assert gv["edgesCount"] >= 1, gv

                # Verify graph kind filter & search input keep focus
                flt_chk = await call("Runtime.evaluate", {
                    "expression": """(() => {
                        document.querySelector('[data-graph-filter-kind="widget"]').click();
                        const wVis = Boolean(document.querySelector('[data-graph-node="widget:cdp_plug:cdp-card"]'));
                        document.querySelector('[data-graph-filter-kind="all"]').click();
                        const inp = document.querySelector('[data-plugin-graph-filter]');
                        inp.focus();
                        inp.value = 'cdp';
                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                        const focused = document.activeElement && document.activeElement.getAttribute('data-plugin-graph-filter') === '1';
                        const hasCdp = Boolean(document.querySelector('[data-graph-node="plugin:cdp_plug"]'));
                        inp.value = '';
                        inp.dispatchEvent(new Event('input', { bubbles: true }));
                        return { wVis, focused, hasCdp };
                    })()""",
                    "returnByValue": True,
                })
                fv = flt_chk["result"]["value"]
                assert fv["wVis"] and fv["focused"] and fv["hasCdp"], fv

                # Reset to desktop metrics and return to Plugins & Skills before clicking row toggle/remove
                await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"plugins\"]')?.click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const el = document.querySelector('[data-plugin-row=\"cdp_plug\"] [data-action=\"plugin-toggle\"]'); return Boolean(el && !el.disabled); })()", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)

                # Toggle and remove cdp_plug via checkbox and Remove button
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"plugin-toggle\"][data-plugin-name=\"cdp_plug\"]').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = document.querySelector('[data-plugin-state=\"cdp_plug\"]')?.textContent; const chk = document.querySelector('[data-action=\"plugin-toggle\"][data-plugin-name=\"cdp_plug\"]')?.checked; return st === 'stopped' && chk === false; })()", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    dbg = await call("Runtime.evaluate", {"expression": "({st: document.querySelector('[data-plugin-state=\"cdp_plug\"]')?.textContent, chk: document.querySelector('[data-action=\"plugin-toggle\"][data-plugin-name=\"cdp_plug\"]')?.checked, banner: document.querySelector('[data-settings-banner]')?.textContent})", "returnByValue": True})
                    raise AssertionError(f"cdp_plug checkbox toggle did not update DOM to stopped: dbg={dbg['result'].get('value')} errs={errs}")

                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"plugin-remove\"][data-plugin-name=\"cdp_plug\"]').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "!document.querySelector('[data-plugin-row=\"cdp_plug\"]')", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("cdp_plug removal did not remove row from DOM")
                assert not errs, f"uncaught JS exceptions: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let base_url = format!("http://{}", u.addr);
    let cdp_plug_s = cdp_plug.display().to_string();
    let cdp_skills_s = cdp_skills.display().to_string();
    if let Some(out) = run_cdp_python_script(py, &[&base_url, tok, &cdp_plug_s, &cdp_skills_s]).await {
        assert!(
            out.status.success(),
            "Chrome CDP dynamic plugins/skills check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn plugin_host_live_lifecycle_checkbox_sse_restart_and_detach() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let p_live = root.join("plugs/live_svc");
    let p_crash = root.join("plugs/crash_svc");
    std::fs::create_dir_all(&p_live).unwrap();
    std::fs::create_dir_all(&p_crash).unwrap();

    let pid_log = root.join("live_pids.txt");
    let run_sh = p_live.join("run.sh");
    std::fs::write(
        &run_sh,
        format!(
            r#"#!/bin/sh
echo $$ >> "{}"
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"live_svc","widgets":[{{"kind":"live-panel","title":"Live Panel"}}]}}}}\n' "$id"
      ;;
    *'"method":"widget/action"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"ok":true,"state":{{"pid":%s}}}}}}\n' "$id" "$$"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
  esac
done
"#,
            pid_log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&run_sh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(p_live.join("frame.html"), "<div>Live Frame</div>").unwrap();
    std::fs::write(
        p_live.join("plugin.toml"),
        "name = \"live_svc\"\nrpc_version = 1\ndefault_enabled = false\ncmd = [\"/bin/sh\", \"run.sh\"]\nhandshake = true\n[[widgets]]\nkind = \"live-panel\"\ntitle = \"Live Panel\"\nmode = \"iframe\"\nentry = \"frame.html\"\n",
    )
    .unwrap();

    let crash_flag = root.join("crash_once.flag");
    let crash_sh = p_crash.join("crash.sh");
    std::fs::write(
        &crash_sh,
        format!(
            r#"#!/bin/sh
if [ ! -f "{}" ]; then
  echo "boom_on_boot" >&2
  exit 7
fi
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"rpc_version":1,"name":"crash_svc"}}}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
  esac
done
"#,
            crash_flag.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&crash_sh, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        p_crash.join("plugin.toml"),
        "name = \"crash_svc\"\nrpc_version = 1\ncmd = [\"/bin/sh\", \"crash.sh\"]\nhandshake = true\n",
    )
    .unwrap();

    let cfg_path = root.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n[plugins.live_svc]\nallow = [\"widgets\"]\n",
            p_live.display(),
            p_crash.display()
        ),
    )
    .unwrap();

    let db2 = root.join("secondary.db");
    {
        let _s2 = impromptu_store::open_store_path(&db2).unwrap();
    }

    let tok = "host_tok";
    let u = Ui::start_cfg("plugin_host_live", |c| {
        c.with_config_path(&cfg_path).with_auth_token(tok).with_store("secondary", &db2)
    })
    .await;
    let auth_hdr = format!("Bearer {tok}");
    let auth = [("authorization", auth_hdr.as_str())];
    assert_eq!(u.http("GET", "/api/plugins?store_id=secondary", &auth, None).await.status, 200);
    let mut sse = SseConn::connect_with_headers(u.addr, "/api/events", &auth).await.unwrap();
    let ready_ev = sse
        .until(
            5,
            |f| f.contains("event: ready") && f.contains("plugin_statuses"),
            "sse ready",
        )
        .await;
    assert!(ready_ev.contains("plugin_statuses"), "{ready_ev}");

    // 1. default_enabled = false keeps live_svc stopped without spawning subprocess; crash_svc reports error.
    let mut running_seen = false;
    let mut crash_err_seen = false;
    for _ in 0..30 {
        let res = u.http("GET", "/api/plugins", &auth, None).await;
        let body: Value = serde_json::from_slice(&res.bytes).unwrap();
        let list = body["plugins"].as_array().unwrap();
        let live = list.iter().find(|p| p["name"] == "live_svc").unwrap();
        let crash = list.iter().find(|p| p["name"] == "crash_svc").unwrap();
        assert_eq!(live["enabled"], json!(false));
        assert_eq!(live["runtime"]["state"], json!("stopped"));
        assert!(!pid_log.exists(), "default_enabled=false plugin should not spawn");
        if crash["runtime"]["state"] == json!("error")
            && crash["runtime"]["last_error"].as_str().unwrap_or("").contains("boom_on_boot")
        {
            crash_err_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(crash_err_seen, "crashing plugin should surface last_error");

    // 2. Enabling live_svc starts the child process, populates PID + started_at_ms, and pushes plugin_status SSE.
    let tog_on = u
        .http("POST", "/api/plugins/live_svc/toggle", &auth, Some(r#"{"enabled":true}"#))
        .await;
    assert_eq!(tog_on.status, 200, "{}", tog_on.body());
    let sse_status = sse
        .until(5, |f| f.contains("event: plugin_status") && f.contains("live_svc"), "sse plugin_status")
        .await;
    assert!(sse_status.contains("plugin_status"), "{sse_status}");

    let mut live_pid = None;
    for _ in 0..30 {
        let res = u.http("GET", "/api/plugins", &auth, None).await;
        let body: Value = serde_json::from_slice(&res.bytes).unwrap();
        let live = body["plugins"].as_array().unwrap().iter().find(|p| p["name"] == "live_svc").unwrap();
        if live["runtime"]["state"] == json!("running") {
            live_pid = live["runtime"]["pid"].as_i64();
            running_seen = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(running_seen && live_pid.is_some(), "live_svc did not reach running with pid");

    // 3. Widget action routes through PluginHost's already-running child (same PID, 1 spawn).
    let act = u
        .http(
            "POST",
            "/api/plugins/widgets/live_svc/live-panel/action",
            &auth,
            Some(r#"{"action":"ping","payload":{}}"#),
        )
        .await;
    assert_eq!(act.status, 200, "{}", act.body());
    let act_json: Value = serde_json::from_slice(&act.bytes).unwrap();
    assert_eq!(act_json["state"]["pid"], json!(live_pid.unwrap()));
    assert_eq!(std::fs::read_to_string(&pid_log).unwrap().lines().count(), 1);

    // 3b. Restarting live_svc while Running waits for the fresh post-restart PID (never returns stale pre-restart PID).
    let rst_live = u.http("POST", "/api/plugins/live_svc/restart", &auth, Some("{}")).await;
    assert_eq!(rst_live.status, 200, "{}", rst_live.body());
    let rst_live_json: Value = serde_json::from_slice(&rst_live.bytes).unwrap();
    assert_eq!(rst_live_json["runtime"]["state"], json!("running"), "{rst_live_json}");
    let restarted_pid = rst_live_json["runtime"]["pid"].as_i64().unwrap();
    assert_ne!(
        restarted_pid,
        live_pid.unwrap(),
        "restart must return fresh PID rather than stale pre-restart PID"
    );
    assert_eq!(std::fs::read_to_string(&pid_log).unwrap().lines().count(), 2);

    // 3c. Mutating a non-active mounted store (?store=secondary) never restarts/pokes or leaks active-store runtime.
    let rst_sec =
        u.http("POST", "/api/plugins/live_svc/restart?store=secondary", &auth, Some("{}")).await;
    assert_eq!(rst_sec.status, 400, "{}", rst_sec.body());
    let tog_sec = u
        .http(
            "POST",
            "/api/plugins/live_svc/toggle?store=secondary",
            &auth,
            Some(r#"{"enabled":false}"#),
        )
        .await;
    assert_eq!(tog_sec.status, 200, "{}", tog_sec.body());
    let tog_sec_json: Value = serde_json::from_slice(&tog_sec.bytes).unwrap();
    assert!(tog_sec_json.get("runtime").is_none(), "{tog_sec_json}");
    assert_eq!(std::fs::read_to_string(&pid_log).unwrap().lines().count(), 2);
    let act_after_sec = u
        .http(
            "POST",
            "/api/plugins/widgets/live_svc/live-panel/action",
            &auth,
            Some(r#"{"action":"ping","payload":{}}"#),
        )
        .await;
    assert_eq!(act_after_sec.status, 200, "{}", act_after_sec.body());
    assert_eq!(
        serde_json::from_slice::<Value>(&act_after_sec.bytes).unwrap()["state"]["pid"],
        json!(restarted_pid)
    );

    // 4. Restarting crash_svc after fixing its script clears backoff and reaches running.
    std::fs::write(&crash_flag, "ok").unwrap();
    let rst = u.http("POST", "/api/plugins/crash_svc/restart", &auth, Some("{}")).await;
    assert_eq!(rst.status, 200, "{}", rst.body());
    let mut crash_recovered = false;
    for _ in 0..30 {
        let res = u.http("GET", "/api/plugins", &auth, None).await;
        let body: Value = serde_json::from_slice(&res.bytes).unwrap();
        let crash = body["plugins"].as_array().unwrap().iter().find(|p| p["name"] == "crash_svc").unwrap();
        if crash["runtime"]["state"] == json!("running") {
            crash_recovered = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(crash_recovered, "crash_svc did not recover after POST /api/plugins/crash_svc/restart");

    // 5. Disabling live_svc stops the subprocess cleanly and hides its widget/status.
    let tog_off = u
        .http("POST", "/api/plugins/live_svc/toggle", &auth, Some(r#"{"enabled":false}"#))
        .await;
    assert_eq!(tog_off.status, 200, "{}", tog_off.body());
    let st_after = u.http("GET", "/api/state", &auth, None).await;
    let st_json: Value = serde_json::from_slice(&st_after.bytes).unwrap();
    assert!(st_json["plugin_widgets"].as_array().unwrap().is_empty());
    let live_after = st_json["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "live_svc")
        .unwrap();
    assert_eq!(live_after["runtime"]["state"], json!("stopped"));
    assert!(live_after["runtime"]["pid"].is_null());

    // 6. Chrome CDP check: toggle checkbox ON -> live running/PID/uptime/Restart in Settings -> Plugins + open iframe -> toggle OFF detaches iframe cleanly.
    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets
base_url, tok = sys.argv[1], sys.argv[2]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900",
         f"{base_url}/?token={tok}"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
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
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.getElementById('settingsBtn'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-settings-mode=\"plugins\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"plugins\"]').click()", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-plugin-row=\"live_svc\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                # Click checkbox ON -> live_svc runs with PID & uptime & Restart button
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"plugin-toggle\"][data-plugin-name=\"live_svc\"]').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": """(() => {
                        const st = document.querySelector('[data-plugin-state="live_svc"]')?.textContent;
                        const pid = document.querySelector('[data-plugin-pid="live_svc"]')?.textContent || '';
                        const up = document.querySelector('[data-plugin-uptime="live_svc"]')?.textContent || '';
                        const rst = document.querySelector('[data-action="plugin-restart"][data-plugin-name="live_svc"]');
                        return st === 'running' && pid.startsWith('PID ') && up.startsWith('up ') && rst && !rst.disabled;
                    })()""", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("live_svc checkbox ON did not surface running/PID/uptime/Restart in Settings -> Plugins")
                # Open live-panel widget via TMUX_RUN_CMD and verify iframe mounts, then uncheck -> iframe detaches cleanly.
                await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({ cmd: 'split-window', target: null, dir: 'horizontal', ratio: 0.4, pane_kind: 'live-panel', pane_title: 'Live' })", "returnByValue": True})
                for _ in range(30):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('iframe.imp-sandbox-frame'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("live-panel iframe did not mount")
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-action=\"plugin-toggle\"][data-plugin-name=\"live_svc\"]').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "(() => { const st = document.querySelector('[data-plugin-state=\"live_svc\"]')?.textContent; const ifr = document.querySelector('iframe.imp-sandbox-frame'); return st === 'stopped' && !ifr; })()", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError("unchecking live_svc did not stop plugin and detach mounted iframe")
                assert not errs, f"uncaught JS exceptions: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let base_url = format!("http://{}", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&base_url, tok]).await {
        assert!(
            out.status.success(),
            "Chrome CDP live plugin checkbox/status/detach check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn plugin_graph_cross_plugin_events_tables_widgets_and_impact() {
    let tmp = tempfile::tempdir().unwrap();
    let prod = tmp.path().join("producer");
    let cons = tmp.path().join("consumer");
    std::fs::create_dir_all(prod.join("assets")).unwrap();
    std::fs::create_dir_all(cons.join("assets")).unwrap();

    std::fs::write(
        prod.join("plugin.toml"),
        r#"
name = "producer"
version = "1.0.0"
description = "Emits custom events and owns producer_items table."
emits = ["producer.updated"]

[[tools]]
name = "prod_ping"
description = "Ping tool"

[tools.parameters]
type = "object"

[[tables]]
name = "producer_items"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"
"#,
    )
    .unwrap();

    std::fs::write(
        cons.join("plugin.toml"),
        r#"
name = "consumer"
version = "0.2.0"
consumes = ["turn.start", "producer.updated", "unmatched.topic"]

[[callbacks]]
pattern = "turn.start"
mode = "blocking"
priority = 10

[[callbacks]]
pattern = "producer.updated"
mode = "observe"

[[callbacks]]
pattern = "unmatched.topic"
mode = "observe"

[[tables]]
name = "producer_items"
access = "read"

[[widgets]]
kind = "cons-view"
title = "Consumer View"
mode = "module"
entry = "assets/view.js"
subscribes = ["producer.updated"]
tables = ["producer_items"]
"#,
    )
    .unwrap();
    std::fs::write(cons.join("assets/view.js"), "window.TMUX_WIDGETS['consumer:cons-view']=()=>{};")
        .unwrap();

    let cfg = tmp.path().join("config.toml");
    std::fs::write(
        &cfg,
        format!(
            "[plugins]\npaths = [\"{}\", \"{}\"]\n\n[plugins.producer]\nallow = [\"tools\", \"events.emit\", \"tables\"]\n\n[plugins.consumer]\nallow = [\"events.blocking\", \"events.observe\", \"tables\", \"widgets\"]\nread_tables = [\"producer_items\"]\n",
            prod.display(),
            cons.display(),
        ),
    )
    .unwrap();

    let auth = [("Authorization", "Bearer pg-tok")];
    let u = Ui::start_cfg("pg_graph.db", |mut c| {
        c.config_path = Some(cfg.clone());
        c.auth_token = Some("pg-tok".into());
        c
    })
    .await;

    let body: Value =
        serde_json::from_str(u.http("GET", "/api/plugins", &auth, None).await.body()).unwrap();
    let arr = body["plugins"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    let p_row = arr.iter().find(|r| r["name"] == "producer").unwrap();
    let c_row = arr.iter().find(|r| r["name"] == "consumer").unwrap();

    assert_eq!(p_row["impact"]["tools"], json!(["prod_ping"]));
    assert_eq!(p_row["impact"]["owned_tables"], json!(["producer_items"]));
    assert_eq!(p_row["impact"]["downstream_plugins"], json!(["consumer"]));
    assert_eq!(p_row["impact"]["downstream_widgets"], json!(["consumer:cons-view"]));
    assert!(
        c_row["details"]["contract_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("unmatched.topic")),
        "expected unmatched.topic warning: {c_row}"
    );

    let nodes = body["graph"]["nodes"].as_array().unwrap();
    let edges = body["graph"]["edges"].as_array().unwrap();
    assert!(nodes.iter().any(|n| n["id"] == "core:bus"));
    assert!(nodes.iter().any(|n| n["id"] == "tool:prod_ping"));
    assert!(nodes.iter().any(|n| n["id"] == "table:producer_items"));
    assert!(nodes.iter().any(|n| n["id"] == "widget:consumer:cons-view"));
    assert!(edges.iter().any(|e| {
        e["src"] == "plugin:producer" && e["dst"] == "plugin:consumer" && e["kind"] == "plugin_dep"
    }));
    assert!(body["graph"]["stats"]["warnings"].as_u64().unwrap() >= 1);

    u.end().await;
}

#[tokio::test]
async fn builtin_core_plugins_surface_and_guard_cdp() {
    let tmp = tempfile::tempdir().unwrap();
    let builtin_root = tmp.path().join("builtin_plugins");
    let fs_dir = builtin_root.join("fs");
    let shell_dir = builtin_root.join("shell");
    std::fs::create_dir_all(&fs_dir).unwrap();
    std::fs::create_dir_all(&shell_dir).unwrap();
    std::fs::write(
        fs_dir.join("plugin.toml"),
        r#"
name = "fs"
version = "0.1.0"
emits = ["fs.changed"]
[[tools]]
name = "read_file"
description = "Read file"
"#,
    )
    .unwrap();
    std::fs::write(
        shell_dir.join("plugin.toml"),
        r#"
name = "shell"
version = "0.1.0"
consumes = ["fs.changed"]
[[tools]]
name = "run_shell_command"
description = "Run shell command"
"#,
    )
    .unwrap();

    let tok = "builtin-tok";
    let auth = [("Authorization", "Bearer builtin-tok")];
    let u = Ui::start_cfg("builtin_plugins_cdp.db", |mut c| {
        c = c.with_builtin_plugin_roots([fs_dir.clone(), shell_dir.clone()]);
        c.auth_token = Some(tok.into());
        c
    })
    .await;

    // 1. /api/plugins surfaces built-in plugins with source=="builtin" & runtime.state=="running" + graph edges.
    let gp = u.http("GET", "/api/plugins", &auth, None).await;
    assert_eq!(gp.status, 200, "{}", gp.body());
    let body: Value = serde_json::from_str(gp.body()).unwrap();
    let arr = body["plugins"].as_array().unwrap();
    assert_eq!(arr.len(), 2, "expected fs + shell: {body}");
    for name in ["fs", "shell"] {
        let row = arr.iter().find(|r| r["name"] == name).unwrap();
        assert_eq!(row["source"], "builtin");
        assert_eq!(row["runtime"]["state"], "running");
    }
    assert_eq!(body["graph"]["stats"]["plugins"], 2);
    assert_eq!(body["graph"]["stats"]["running_plugins"], 2);
    assert_eq!(body["graph"]["stats"]["tools"], 2);
    assert_eq!(body["graph"]["stats"]["events"], 1);
    assert!(body["graph"]["edges"].as_array().unwrap().len() >= 2);

    // 2. Built-in core plugins fail closed (400) on toggle, restart, and delete.
    let t_res = u
        .http("POST", "/api/plugins/fs/toggle", &auth, Some(r#"{"enabled":false}"#))
        .await;
    assert_eq!(t_res.status, 400, "{}", t_res.body());
    assert!(t_res.body().contains("managed by the host runtime"), "{}", t_res.body());

    let r_res = u.http("POST", "/api/plugins/fs/restart", &auth, Some("{}")).await;
    assert_eq!(r_res.status, 400, "{}", r_res.body());

    let d_res = u.http("DELETE", "/api/plugins/fs", &auth, None).await;
    assert_eq!(d_res.status, 400, "{}", d_res.body());

    // 3. Chrome CDP check at 443x511 (Light) & 1440x900 (Dark): Settings -> Plugins & Dependency Graph.
    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request, websockets

base_url, tok = sys.argv[1], sys.argv[2]
tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=443,511",
        f"{base_url}/?token={tok}",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        port = None
        for _ in range(50):
            try:
                with open(f"{prof}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                break
            except Exception:
                import time; time.sleep(0.1)
        assert port
        targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
        ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

        async def run():
            async with websockets.connect(ws_url, max_size=8_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    rid = mid
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        m = json.loads(await ws.recv())
                        if m.get("method") == "Runtime.exceptionThrown":
                            errs.append(m["params"])
                        if m.get("id") == rid:
                            return m.get("result", {})

                await call("Runtime.enable")
                await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
                await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.getElementById('settingsBtn'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.documentElement.setAttribute('data-theme', 'light')", "returnByValue": True})
                await call("Runtime.evaluate", {"expression": "document.getElementById('settingsBtn').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-settings-mode=\"plugins\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"plugins\"]').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-plugin-row=\"fs\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)

                p_chk = await call("Runtime.evaluate", {"expression": """(() => {
                    const row = document.querySelector('[data-plugin-row="fs"]');
                    const state = document.querySelector('[data-plugin-state="fs"]')?.textContent;
                    const toggle = row?.querySelector('[data-action="plugin-toggle"]');
                    const restart = row?.querySelector('[data-action="plugin-restart"]');
                    const remove = row?.querySelector('[data-action="plugin-remove"]');
                    return {
                        hasRow: Boolean(row),
                        state,
                        toggleDisabled: Boolean(toggle?.disabled),
                        restartDisabled: Boolean(restart?.disabled),
                        removeHidden: Boolean(!remove || remove.hidden || remove.closest('[hidden]')),
                    };
                })()""", "returnByValue": True})
                pv = p_chk["result"]["value"]
                assert pv["hasRow"] and pv["state"] == "running" and pv["toggleDisabled"] and pv["restartDisabled"] and pv["removeHidden"], pv

                # Switch to Dependency Graph at 443x511 Light and 1440x900 Dark
                await call("Runtime.evaluate", {"expression": "document.querySelector('[data-settings-mode=\"graph\"]').click()", "returnByValue": True})
                for _ in range(40):
                    r = await call("Runtime.evaluate", {"expression": "Boolean(document.querySelector('[data-graph-node=\"plugin:fs\"]'))", "returnByValue": True})
                    if r["result"].get("value"):
                        break
                    await asyncio.sleep(0.15)

                for w, h, mobile, theme in [(443, 511, True, "light"), (1440, 900, False, "dark")]:
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": theme}]})
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mobile})
                    await call("Runtime.evaluate", {"expression": f"document.documentElement.setAttribute('data-theme', '{theme}')", "returnByValue": True})
                    await asyncio.sleep(0.15)
                    g_chk = await call("Runtime.evaluate", {"expression": """(() => ({
                        fsNode: Boolean(document.querySelector('[data-graph-node="plugin:fs"]')),
                        shellNode: Boolean(document.querySelector('[data-graph-node="plugin:shell"]')),
                        toolNode: Boolean(document.querySelector('[data-graph-node="tool:read_file"]')),
                        evtNode: Boolean(document.querySelector('[data-graph-node="event:fs.changed"]')),
                        edges: document.querySelectorAll('[data-graph-edge]').length,
                    }))()""", "returnByValue": True})
                    gv = g_chk["result"]["value"]
                    assert gv["fsNode"] and gv["shellNode"] and gv["toolNode"] and gv["evtNode"] and gv["edges"] >= 2, (w, h, theme, gv)
                assert not errs, f"uncaught JS exceptions: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let base_url = format!("http://{}", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&base_url, tok]).await {
        assert!(
            out.status.success(),
            "Chrome CDP builtin core plugins check failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    u.end().await;
}

#[tokio::test] // allow_core_test
async fn plugin_graph_contracts_cascade_toggle_config_hot_reload_and_cdp() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");

    // Create a real runnable JSON-RPC OOP plugin that supports zero-restart `config/reload`
    // and records every reloaded config payload + its stable PID.
    let quota_dir = tmp.path().join("live_quota");
    std::fs::create_dir_all(&quota_dir).unwrap();
    let reload_log = tmp.path().join("reload_log.jsonl");
    let reload_method_json =
        serde_json::to_string(&impromptu_host::plugin::rpc::plugin_methods()).unwrap();
    let hello_json = serde_json::json!({
        "rpc_version": 1,
        "name": "live_quota",
        "version": "0.1.0",
        "methods": serde_json::from_str::<Value>(&reload_method_json).unwrap(),
    })
    .to_string();
    let hello_path = quota_dir.join("hello.json");
    std::fs::write(&hello_path, &hello_json).unwrap();
    let script_path = quota_dir.join("run.sh");
    std::fs::write(
        &script_path,
        format!(
            r#"#!/bin/sh
reloads=0
log_path='{log_path}'
hello=$(cat '{hello_path}')
while IFS= read -r line; do"#,
            log_path = reload_log.to_string_lossy(),
            hello_path = hello_path.to_string_lossy(),
        ) + r#"
  [ -z "$line" ] && continue
  rid=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$rid" "$hello"
      ;;
    *'"method":"config/reload"'*)
      reloads=$((reloads + 1))
      printf '{"pid":%d,"reloads":%d,"req":%s}\n' "$$" "$reloads" "$line" >> "$log_path"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"applied":true}}\n' "$rid"
      ;;
    *'"method":"plugin/shutdown"'*)
      [ -n "$rid" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$rid"
      exit 0
      ;;
    *)
      [ -n "$rid" ] && printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$rid"
      ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::write(
        quota_dir.join("plugin.toml"),
        r#"
name = "live_quota"
version = "0.1.0"
rpc_version = 1
description = "Live OOP quota guard supporting zero-restart config/reload."
cmd = ["/bin/sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000
requires = ["turn"]

[capabilities]
allow = ["tools"]

[[groups]]
name = "live_quota"
scope = "agent"
kind = "policy"
description = "Rate-limit policy with live hot-reloadable config."
requires = ["turn"]
on = ["tool.call"]

[groups.config_schema]
type = "object"
additionalProperties = false

[groups.config_schema.properties.enabled]
type = "boolean"
default = true

[groups.config_schema.properties.max_rps]
type = "integer"
default = 10
minimum = 1
maximum = 500
description = "Maximum requests per second."

[groups.config_schema.properties.mode]
type = "string"
default = "balanced"
enum = ["balanced", "strict", "burst"]
description = "Rate limiter enforcement mode."

[[tools]]
name = "quota_status"
description = "Inspect live quota config."
door = "read"

[tools.parameters]
type = "object"
additionalProperties = false
"#,
    )
    .unwrap();

    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [\"{}\"]\n\n[plugins.live_quota]\nenabled = true\nmax_rps = 10\nmode = \"balanced\"\n",
            quota_dir.display()
        ),
    )
    .unwrap();

    // Collect all first-party `plugins/*/plugin.toml` roots from the repo workspace / runfiles.
    let ws_plugins = std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .and_then(|m| std::path::Path::new(&m).parent().map(|p| p.join("plugins")))
        .filter(|p| p.join("swarm/plugin.toml").is_file())
        .or_else(|| {
            fn walk(dir: &std::path::Path, depth: usize) -> Option<std::path::PathBuf> {
                if dir.join("plugins/swarm/plugin.toml").is_file() {
                    return Some(dir.join("plugins"));
                }
                if depth == 0 {
                    return None;
                }
                for e in std::fs::read_dir(dir).ok()?.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        if let Some(hit) = walk(&p, depth - 1) {
                            return Some(hit);
                        }
                    }
                }
                None
            }
            std::env::var_os("TEST_SRCDIR").and_then(|s| walk(std::path::Path::new(&s), 8))
        })
        .and_then(|p| std::fs::canonicalize(p).ok())
        .expect("workspace plugins/ directory");
    let mut builtin_roots: Vec<std::path::PathBuf> = std::fs::read_dir(&ws_plugins)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("plugin.toml").is_file())
        .collect();
    builtin_roots.sort();

    let tok = "contracts-tok";
    let auth = [("Authorization", "Bearer contracts-tok")];
    let live_db = tmp.path().join("live_contracts_store.db");
    let live_store = impromptu_store::in_memory_store();
    // Register lightweight live Store hook groups matching the 4-group Swarm wake/review/dag
    // closure so `/api/plugin_groups/toggle` mutates both `config.toml` and the live Store hooks.
    use impromptu_host::{EntityScope, FuncContractExt};
    struct StubStoreGroup(&'static str, &'static str, &'static [&'static str]);
    impl impromptu_core::Plugin for StubStoreGroup {
        fn name(&self) -> &str {
            self.0
        }
        fn register(&self, ctx: &mut impromptu_core::Context) -> Result<(), String> {
            ctx.func(
                impromptu_core::Func::on(
                    format!("{}.rule", self.0),
                    [self.1],
                    |_, _| async { Ok(impromptu_core::Output::default()) },
                )
                .with_contract("Live Store policy hook", self.2, &[], &[], &["store"])
                .with_scope(EntityScope::Store),
            );
            Ok(())
        }
    }
    for stub in [
        StubStoreGroup("task_dag", "store.commit.after", &["task.unblocked"]),
        StubStoreGroup("review_gate", "store.commit.after", &["task.approved", "review.changes_requested"]),
        StubStoreGroup("wake_router", "task.unblocked", &["wake.dispatch"]),
        StubStoreGroup("attention_cap", "wake.dispatch", &["wake.deliver"]),
    ] {
        live_store.install_hook_plugin(&stub).expect("install live store group");
    }
    let opener = std::sync::Arc::new(impromptu_store::RpcStoreOpener::default());
    let live_store_for_cfg = live_store.clone();
    let live_db_for_cfg = live_db.clone();
    let cfg_path_for_cfg = cfg_path.clone();
    let u = Ui::start_cfg("plugin_graph_contracts.db", move |mut c| {
        c.store_path = live_db_for_cfg.clone();
        c.with_preopened_store(live_store_for_cfg, live_db_for_cfg, opener)
            .with_config_path(&cfg_path_for_cfg)
            .with_builtin_plugin_roots(builtin_roots.clone())
            .with_auth_token(tok)
    })
    .await;

    // 1. GET /api/plugin_graph returns strict-clean 6-check contracts across both `agent` and
    //    `store` scopes with group config schemas, schemes, state keys, and cross-scope relays.
    let g_res = u.http("GET", "/api/plugin_graph", &auth, None).await;
    assert_eq!(g_res.status, 200, "{}", g_res.body());
    let g_json: Value = serde_json::from_str(g_res.body()).unwrap();
    let checks = g_json["checks"].as_array().unwrap();
    assert_eq!(checks.len(), 6, "{checks:?}");
    for chk in checks {
        assert_eq!(chk["passed"], true, "contract check failed: {}", g_json["report"]);
    }
    assert_eq!(g_json["report"]["errors"].as_array().unwrap().len(), 0);
    assert_eq!(g_json["report"]["warnings"].as_array().unwrap().len(), 0);

    let nodes = g_json["graph"]["nodes"].as_array().unwrap();
    for expected_id in [
        "plugin:turn",
        "group:agent:loop_breaker",
        "group:agent:safe_shell",
        "group:agent:spawn",
        "group:agent:actor_bridge",
        "plugin:live_quota",
        "plugin:store",
        "group:store:protected_writes",
        "plugin:rbac",
        "group:store:task_dag",
        "group:store:path_locks",
        "group:store:review_gate",
        "group:store:pool_caps",
        "group:store:actor_liveness",
        "group:store:wake_router",
        "group:store:attention_cap",
    ] {
        assert!(
            nodes.iter().any(|n| n["id"] == expected_id),
            "missing graph node '{expected_id}'"
        );
    }
    assert!(
        g_json["graph"]["edges"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "cross_scope_relay"),
        "expected cross-scope relay edges in graph"
    );

    let chk_res = u.http("GET", "/api/plugin_graph/check?strict=true", &auth, None).await;
    assert_eq!(chk_res.status, 200, "{}", chk_res.body());
    let chk_json: Value = serde_json::from_str(chk_res.body()).unwrap();
    assert_eq!(chk_json["ok"], true, "{chk_json}");

    // 2. Pinned groups (`turn`, `store`) refuse disable; coupled `wake_router` supports dry-run
    //    preflight, fails closed (409) without cascade/force, and atomically toggles both
    //    config.toml AND live Store HookRegistry when `with_connected: true`.
    for (pinned, sc) in [("turn", "agent"), ("store", "store")] {
        let p = u
            .http(
                "POST",
                &format!("/api/plugins/groups/{pinned}/toggle"),
                &auth,
                Some(&format!(r#"{{"scope":"{sc}","enabled":false}}"#)),
            )
            .await;
        assert_eq!(p.status, 403, "pinned {pinned}: {}", p.body());
        assert!(p.body().contains("pinned"), "{}", p.body());
    }

    let dry = u
        .http(
            "POST",
            "/api/plugins/groups/wake_router/toggle",
            &auth,
            Some(r#"{"scope":"store","enabled":false,"dry_run":true}"#),
        )
        .await;
    assert_eq!(dry.status, 200, "{}", dry.body());
    let dry_json: Value = serde_json::from_str(dry.body()).unwrap();
    assert_eq!(
        dry_json["impact"]["connected_group"],
        json!(["wake_router", "attention_cap", "review_gate", "task_dag"])
    );

    let unforced = u
        .http(
            "POST",
            "/api/plugins/groups/wake_router/toggle",
            &auth,
            Some(r#"{"scope":"store","enabled":false}"#),
        )
        .await;
    assert_eq!(unforced.status, 409, "{}", unforced.body());
    assert!(live_store.hooks().unwrap().is_group_enabled("wake_router"));

    let casc_off = u
        .http(
            "POST",
            "/api/plugins/groups/wake_router/toggle",
            &auth,
            Some(r#"{"scope":"store","enabled":false,"co_toggle":true}"#),
        )
        .await;
    assert_eq!(casc_off.status, 200, "{}", casc_off.body());
    for g in ["wake_router", "attention_cap", "review_gate", "task_dag"] {
        assert!(!live_store.hooks().unwrap().is_group_enabled(g), "expected live Store group {g} off");
    }
    let chk_off = u.http("GET", "/api/plugin_graph/check?strict=true", &auth, None).await;
    assert_eq!(chk_off.status, 200, "{}", chk_off.body());
    assert_eq!(serde_json::from_str::<Value>(chk_off.body()).unwrap()["ok"], true, "{}", chk_off.body());

    let casc_on = u
        .http(
            "POST",
            "/api/plugins/groups/wake_router/toggle",
            &auth,
            Some(r#"{"scope":"store","enabled":true,"co_toggle":true}"#),
        )
        .await;
    assert_eq!(casc_on.status, 200, "{}", casc_on.body());
    for g in ["wake_router", "attention_cap", "review_gate", "task_dag"] {
        assert!(live_store.hooks().unwrap().is_group_enabled(g), "expected live Store group {g} on");
    }

    // 3. Schema-validated config edit + zero-restart OOP `config/reload` (stable subprocess PID).
    let mut pid_before_opt = None;
    let mut last_rt = Value::Null;
    for _ in 0..30 {
        let st_before: Value =
            serde_json::from_str(u.http("GET", "/api/plugins", &auth, None).await.body()).unwrap();
        if let Some(p) = st_before["plugins"].as_array().unwrap().iter().find(|p| p["name"] == "live_quota") {
            last_rt = p["runtime"].clone();
            if let Some(pid) = p["runtime"]["pid"].as_u64() {
                pid_before_opt = Some(pid);
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let pid_before = pid_before_opt
        .unwrap_or_else(|| panic!("live_quota running pid before config reload: {last_rt}"));

    let bad_cfg = u
        .http(
            "PATCH",
            "/api/plugins/groups/live_quota/config",
            &auth,
            Some(r#"{"scope":"agent","config":{"max_rps":0}}"#),
        )
        .await;
    assert_eq!(bad_cfg.status, 400, "{}", bad_cfg.body());
    assert!(!reload_log.exists(), "invalid config patch must not trigger config/reload");

    let ok_cfg = u
        .http(
            "PATCH",
            "/api/plugins/groups/live_quota/config",
            &auth,
            Some(r#"{"scope":"agent","config":{"max_rps":42,"mode":"strict"}}"#),
        )
        .await;
    assert_eq!(ok_cfg.status, 200, "{}", ok_cfg.body());
    let ok_cfg_json: Value = serde_json::from_str(ok_cfg.body()).unwrap();
    assert_eq!(ok_cfg_json["ok"], true, "{ok_cfg_json}");
    assert_eq!(ok_cfg_json["config"]["max_rps"], 42, "{ok_cfg_json}");
    for _ in 0..40 {
        if reload_log.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(reload_log.exists(), "expected PluginHost reconcile to deliver config/reload");
    let st_after: Value =
        serde_json::from_str(u.http("GET", "/api/plugins", &auth, None).await.body()).unwrap();
    let pid_after = st_after["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "live_quota")
        .and_then(|p| p["runtime"]["pid"].as_u64())
        .expect("live_quota pid after config reload");
    assert_eq!(pid_before, pid_after, "config/reload must be zero-restart (stable PID)");
    let log_line: Value =
        serde_json::from_str(std::fs::read_to_string(&reload_log).unwrap().trim()).unwrap();
    assert_eq!(log_line["pid"].as_u64(), Some(pid_before));
    assert_eq!(log_line["reloads"], 1);
    let delivered_cfg = log_line["req"]["params"]["group_configs"]["live_quota"]["config"]
        .as_object()
        .map(|_| &log_line["req"]["params"]["group_configs"]["live_quota"]["config"])
        .unwrap_or(&log_line["req"]["params"]["config"]);
    assert_eq!(delivered_cfg["max_rps"], 42, "{log_line}");
    assert_eq!(delivered_cfg["mode"], "strict", "{log_line}");

    // 4. Headless Chrome CDP E2E across 1440x900 & 390x844 in light + dark.
    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

base_url, tok = sys.argv[1], sys.argv[2]
shot_dir = os.environ.get("IMP_GRAPH_SCREENSHOT_DIR", "").strip()
if shot_dir:
    os.makedirs(shot_dir, exist_ok=True)
chrome_bin = (
    os.environ.get("IMP_CHROME_BIN", "").strip()
    or os.environ.get("CHROME_BIN", "").strip()
    or "/usr/bin/google-chrome"
)
tmp_root = os.environ.get("SWARM_TMP_ROOT", "").strip() or None
if tmp_root:
    os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen([
        chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1440,900",
        f"{base_url}/?token={tok}",
    ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        port = None
        for _ in range(50):
            try:
                with open(f"{prof}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                break
            except Exception:
                time.sleep(0.1)
        assert port, "Chrome DevToolsActivePort not written"
        targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
        ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

        async def run():
            async with websockets.connect(ws_url, max_size=16_000_000) as ws:
                mid = 0
                errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    rid = mid
                    await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                    while True:
                        m = json.loads(await asyncio.wait_for(ws.recv(), timeout=20))
                        if m.get("method") == "Runtime.exceptionThrown":
                            errs.append(m["params"])
                        if m.get("id") == rid:
                            return m.get("result", {})

                async def eval_js(expr):
                    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True})
                    return r.get("result", {}).get("value")

                async def wait_for(expr, label, tries=50):
                    for _ in range(tries):
                        v = await eval_js(expr)
                        if v:
                            return v
                        await asyncio.sleep(0.12)
                    diag = await eval_js("({banner: document.querySelector('[data-settings-banner], .imp-banner')?.textContent || '', gates: document.querySelectorAll('imp-confirm-gate, [data-confirm-gate], dialog[open]').length, insp: (document.querySelector('[data-plugin-inspector]')?.textContent || '').slice(0, 300)})")
                    raise AssertionError(f"timed out waiting for {label}: {diag} errs={errs[:2]}")

                async def set_view(w, h, mobile, theme):
                    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": theme}]})
                    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 2, "mobile": mobile})
                    await eval_js(f"document.documentElement.setAttribute('data-theme', '{theme}')")
                    await asyncio.sleep(0.2)

                async def save_shot(name):
                    if not shot_dir:
                        return
                    cap = await call("Page.captureScreenshot", {"format": "png"})
                    if cap.get("data"):
                        with open(os.path.join(shot_dir, f"{name}.png"), "wb") as f:
                            f.write(base64.b64decode(cap["data"]))

                await call("Page.enable")
                await call("Runtime.enable")
                await set_view(1440, 900, False, "light")
                await wait_for("Boolean(document.getElementById('settingsBtn'))", "settingsBtn")
                await eval_js("document.getElementById('settingsBtn').click()")
                await wait_for("Boolean(document.querySelector('[data-settings-mode=\"graph\"]'))", "graph tab")
                await eval_js("document.querySelector('[data-settings-mode=\"graph\"]').click()")
                await wait_for("Boolean(document.querySelector('[data-graph-node=\"group:store:wake_router\"]'))", "wake_router node")

                health = await eval_js("""(() => ({
                    pills: document.querySelectorAll('.pg-health-pill').length,
                    hasCheckBtn: Boolean(document.querySelector('[data-action="graph-run-check"]')),
                    scopeTabs: Array.from(document.querySelectorAll('[data-graph-scope]')).map(e => e.getAttribute('data-graph-scope')),
                    nodes: document.querySelectorAll('[data-graph-node]').length,
                    edges: document.querySelectorAll('[data-graph-edge]').length,
                    relayEdges: document.querySelectorAll('[data-edge-kind="cross_scope_relay"]').length,
                }))()""")
                assert health["pills"] == 6 and health["hasCheckBtn"], health
                assert health["scopeTabs"] == ["all", "agent", "store"], health
                assert health["nodes"] >= 16 and health["edges"] >= 20 and health["relayEdges"] >= 1, health

                # Pinned `plugin:store` / `store` group refuses toggle in UI (disabled + Pinned or builtin guard).
                await eval_js("document.querySelector('[data-graph-node=\"plugin:store\"]').dispatchEvent(new MouseEvent('click', {bubbles:true}))")
                pinned_state = await wait_for("""(() => {
                    const b = document.querySelector('[data-toggle-group="store"][data-toggle-scope="store"]')
                        || document.querySelector('[data-plugin-inspector] [data-inspector-action="toggle"]');
                    return b ? { disabled: b.disabled, text: b.textContent.trim() } : null;
                })()""", "pinned store toggle")
                assert pinned_state["disabled"], pinned_state

                # Filter to Store scope (must hide Agent-only plugins/groups like `turn` and `spawn_limits`)
                # & inspect `wake_router`: config schema editor + impact preview + coupled toggle.
                await eval_js("document.querySelector('[data-graph-scope=\"store\"]').click()")
                await wait_for("document.querySelector('[data-graph-node=\"group:store:wake_router\"]') && !document.querySelector('[data-graph-node=\"plugin:turn\"]') && !document.querySelector('[data-graph-node=\"group:agent:spawn_limits\"]')", "store scope applied")
                await eval_js("document.querySelector('[data-graph-node=\"group:store:wake_router\"]').dispatchEvent(new MouseEvent('click', {bubbles:true}))")
                wr_info = await wait_for("""(() => {
                    const ed = document.querySelector('[data-group-config-editor="wake_router"]');
                    const tog = document.querySelector('[data-toggle-group="wake_router"]');
                    return (ed && tog) ? {
                        fields: Array.from(ed.querySelectorAll('[data-group-config-field]')).map(e => e.getAttribute('data-group-config-field')),
                        funcs: document.querySelectorAll('[data-func-name]').length,
                        inspectorText: document.querySelector('[data-plugin-inspector]')?.textContent || '',
                    } : null;
                })()""", "wake_router inspector")
                assert "default_human_mentions_only" in wr_info["fields"] and wr_info["funcs"] >= 1, wr_info

                await save_shot("desktop_1440x900_light")

                # Save schema-generated config field (`default_human_mentions_only = true`) live from Inspector.
                await eval_js("""(() => {
                    const inp = document.querySelector('[data-group-config-field="default_human_mentions_only"]');
                    inp.checked = true;
                    inp.dispatchEvent(new Event('change', {bubbles:true}));
                    document.querySelector('[data-group-config-save="wake_router"]').click();
                })()""")
                await wait_for("""(() => {
                    const b = document.querySelector('[data-plugin-inspector] [data-toggle-group="wake_router"]');
                    return Boolean(b && !b.disabled && document.body.textContent.includes("Saved config for group 'wake_router'"));
                })()""", "wake_router config save finished")

                # Proactive Impact Preview + `Disable Coupled (4)` button render right in the Inspector.
                co_group = await wait_for("""(() => {
                    const el = document.querySelector('[data-co-toggle-group]');
                    const btn = document.querySelector('[data-plugin-inspector] [data-inspector-action="co-toggle-group"]');
                    return (el && btn && !btn.disabled) ? { group: el.getAttribute('data-co-toggle-group'), label: btn.textContent.trim() } : null;
                })()""", "wake_router impact preview")
                assert co_group["group"] == "wake_router,attention_cap,review_gate,task_dag", co_group
                assert "4" in co_group["label"], co_group

                await set_view(1440, 900, False, "dark")
                await save_shot("desktop_1440x900_dark")

                # Clicking single `Disable Group` triggers the 409 confirmOneWay modal listing all 4 groups;
                # cancelling leaves wake_router enabled.
                await eval_js("document.querySelector('[data-plugin-inspector] [data-toggle-group=\"wake_router\"]').click()")
                gate_text = await wait_for("""(() => {
                    const g = document.querySelector('[data-confirm-gate="1"]');
                    return g ? g.textContent : null;
                })()""", "confirmOneWay cascade gate")
                assert "attention_cap" in gate_text and "review_gate" in gate_text and "task_dag" in gate_text, gate_text
                await eval_js("""(() => {
                    const btns = Array.from(document.querySelectorAll('[data-confirm-gate="1"] button'));
                    const cancel = btns.find(b => b.textContent.includes('Cancel')) || btns[0];
                    cancel?.click();
                })()""")
                await wait_for("""(() => {
                    const b = document.querySelector('[data-plugin-inspector] [data-inspector-action="co-toggle-group"]');
                    return !document.querySelector('[data-confirm-gate="1"]') && Boolean(b && !b.disabled);
                })()""", "confirmOneWay dismissed")

                # Atomically disable all 4 coupled Store policies via `Disable Coupled (4)` and then re-enable.
                await eval_js("document.querySelector('[data-plugin-inspector] [data-inspector-action=\"co-toggle-group\"]').click()")
                after_off = await wait_for("""(() => {
                    const b = document.querySelector('[data-plugin-inspector] [data-toggle-group="wake_router"]');
                    return (b && !b.disabled && b.textContent.includes('Enable')) ? b.textContent.trim() : null;
                })()""", "wake_router disabled via coupled toggle")
                assert "Enable" in after_off, after_off

                await wait_for("""(() => {
                    const b = document.querySelector('[data-plugin-inspector] [data-inspector-action="co-toggle-group"]');
                    return Boolean(b && !b.disabled);
                })()""", "reenable coupled btn")
                await eval_js("document.querySelector('[data-plugin-inspector] [data-inspector-action=\"co-toggle-group\"]').click()")
                await wait_for("""(() => {
                    const b = document.querySelector('[data-plugin-inspector] [data-toggle-group="wake_router"]');
                    return Boolean(b && !b.disabled && b.textContent.includes('Disable'));
                })()""", "wake_router re-enabled")

                # Check all 4 viewport x theme combinations for zero horizontal overflow & readable controls.
                for w, h, mobile, theme, label in [
                    (1440, 900, False, "light", None),
                    (1440, 900, False, "dark", None),
                    (390, 844, True, "light", "mobile_390x844_light"),
                    (390, 844, True, "dark", "mobile_390x844_dark"),
                ]:
                    await set_view(w, h, mobile, theme)
                    ov = await eval_js("""(() => ({
                        docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
                        hasGraph: Boolean(document.querySelector('[data-plugin-graph]')),
                        hasInspector: Boolean(document.querySelector('[data-plugin-inspector]')),
                    }))()""")
                    assert ov["docOverflow"] <= 1 and ov["hasGraph"] and ov["hasInspector"], (w, h, theme, ov)
                    if label:
                        await save_shot(label)

                assert not errs, f"uncaught JS exceptions: {errs}"
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
    let base_url = format!("http://{}", u.addr);
    if let Some(out) = run_cdp_python_script(py, &[&base_url, tok]).await {
        assert!(
            out.status.success(),
            "Chrome CDP plugin contract graph test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let saved_toml = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(
            saved_toml.contains("default_human_mentions_only = true"),
            "expected Inspector config edit in config.toml, got:\n{saved_toml}"
        );
    }
    u.end().await;
}

/// Regression test covering:
/// 1. Unsplit Agent OOP plugin live `PATCH /api/plugins/groups/<name>/config` zero-restart
///    `config/reload` delivery with host-owned `"enabled"` stripped from `spec.config`, plus
///    `POST /api/plugins/groups/<name>/toggle` stopping and re-spawning the subprocess cleanly.
/// 2. Multi-group OOP plugin disabling ONLY its primary group (`primary == spec.name`) keeps the
///    subprocess alive on the same PID and live-reloads `group_configs` with sibling group active;
///    disabling the whole plugin in Store (`POST /api/plugins/<name>/toggle {"enabled":false}`)
///    stops the subprocess and marks every `[[groups]]` entry `enabled = false` in `/api/plugins/graph`.
/// 3. Merging `plugins/store/plugin.toml` with a live Agent `Context` running `Store` + a Store
///    `Context` with OOP plugins yields zero `DuplicateOwner` errors and zero phantom
///    `exec_plugins` / cross-scope `host_tools` groups.
#[tokio::test]
async fn unsplit_and_multigroup_agent_group_toggle_config_reload_and_store_merge_e2e() {
    // Part A: Live `Store` Agent `Context` + `plugins/store/plugin.toml` + `StoreHooks` OOP merge.
    let ws_plugins = option_env!("CARGO_MANIFEST_DIR")
        .and_then(|d| std::path::Path::new(d).parent())
        .map(|p| p.join("plugins"))
        .filter(|p| p.join("store/plugin.toml").is_file())
        .or_else(|| {
            fn walk(dir: &std::path::Path, depth: usize) -> Option<std::path::PathBuf> {
                if depth == 0 {
                    return None;
                }
                if dir.file_name().and_then(|n| n.to_str()) == Some("plugins")
                    && dir.join("store/plugin.toml").is_file()
                {
                    return Some(dir.to_path_buf());
                }
                for e in std::fs::read_dir(dir).ok()?.flatten() {
                    let p = e.path();
                    if p.is_dir() {
                        if let Some(hit) = walk(&p, depth - 1) {
                            return Some(hit);
                        }
                    }
                }
                None
            }
            std::env::var_os("TEST_SRCDIR").and_then(|s| walk(std::path::Path::new(&s), 8))
        })
        .expect("workspace plugins/ directory");
    let store_spec = impromptu_host::plugin::load_spec_from_path_with_default_grant(
        &ws_plugins.join("store"),
        None,
        true,
    )
    .unwrap();
    let mem_store = impromptu_store::in_memory_store();
    let mut agent_ctx = impromptu_core::Context::new();
    agent_ctx.install(&mem_store).unwrap();
    let mut merged = impromptu_services::ContractGraph::new().with_host_bridge_producers();
    merged.ingest_spec(&store_spec, true, None);
    merged.ingest_context(&agent_ctx, impromptu_host::EntityScope::Agent);
    let sc = merged
        .group(impromptu_host::EntityScope::Agent, "store_client")
        .expect("canonical store_client group");
    assert_eq!(sc.source, impromptu_services::ContractSource::Merged);
    assert_eq!(sc.emit_schemes, vec!["store"]);
    assert!(
        merged
            .group(impromptu_host::EntityScope::Agent, "store")
            .is_none(),
        "Agent scope must not create a duplicate 'store' group alongside 'store_client'"
    );
    let dup_findings: Vec<_> = merged
        .check()
        .findings
        .into_iter()
        .filter(|f| f.kind == impromptu_services::ContractFindingKind::DuplicateOwner)
        .collect();
    assert!(dup_findings.is_empty(), "unexpected DuplicateOwner: {dup_findings:?}");

    // Part B: Unsplit `solo_live` + multi-group `duo_live` under live `PluginHost`.
    let tmp = tempfile::tempdir().unwrap();
    let plug_root = tmp.path().join("plugins");
    let solo_dir = plug_root.join("solo_live");
    let duo_dir = plug_root.join("duo_live");
    std::fs::create_dir_all(&solo_dir).unwrap();
    std::fs::create_dir_all(&duo_dir).unwrap();

    let solo_hello_log = tmp.path().join("solo_hello.jsonl");
    let solo_reload_log = tmp.path().join("solo_reload.jsonl");
    let duo_reload_log = tmp.path().join("duo_reload.jsonl");

    let write_runner = |dir: &std::path::Path,
                        name: &str,
                        hello_log: Option<&std::path::Path>,
                        reload_log: &std::path::Path| {
        let hello_path = dir.join("hello.json");
        std::fs::write(
            &hello_path,
            serde_json::json!({
                "rpc_version": 1,
                "name": name,
                "version": "0.1.0",
                "methods": impromptu_host::plugin::rpc::plugin_methods(),
            })
            .to_string(),
        )
        .unwrap();
        let hello_echo = match hello_log {
            Some(p) => format!("printf '%s\\n' \"$line\" >> '{}'", p.display()),
            None => ":".to_string(),
        };
        std::fs::write(
            dir.join("run.sh"),
            format!(
                r#"#!/bin/sh
hello=$(cat '{}')
while IFS= read -r line; do
  [ -z "$line" ] && continue
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      {hello_echo}
      printf '{{"jsonrpc":"2.0","id":%s,"result":%s}}\n' "$id" "$hello"
      ;;"#,
                hello_path.display()
            ) + &format!(
                r#"
    *'"method":"config/reload"'*)
      printf '%s\n' "$line" >> '{}'
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"applied":true}}}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      exit 0
      ;;
    *)
      [ -n "$id" ] && printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id"
      ;;
  esac
done
"#,
                reload_log.display()
            ),
        )
        .unwrap();
    };
    write_runner(&solo_dir, "solo_live", Some(&solo_hello_log), &solo_reload_log);
    write_runner(&duo_dir, "duo_live", None, &duo_reload_log);

    std::fs::write(
        solo_dir.join("plugin.toml"),
        r#"
name = "solo_live"
version = "0.1.0"
rpc_version = 1
description = "Unsplit Agent OOP plugin with top-level config_schema."
cmd = ["/bin/sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000

[config_schema]
type = "object"
additionalProperties = false
[config_schema.properties]
limit = { type = "integer", minimum = 1, maximum = 500 }
mode = { type = "string", enum = ["fast", "safe"] }
"#,
    )
    .unwrap();
    std::fs::write(
        duo_dir.join("plugin.toml"),
        r#"
name = "duo_live"
version = "0.1.0"
rpc_version = 1
description = "Multi-group Agent OOP plugin exercising primary-vs-bundle toggles."
cmd = ["/bin/sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000

[[groups]]
name = "duo_live"
scope = "agent"
kind = "capability"
on = ["app.start"]

[[groups]]
name = "duo_helper"
scope = "agent"
kind = "policy"
on = ["app.start"]
"#,
    )
    .unwrap();

    // Build an unsplit `default_enabled = false` plugin `opt_live` (with config_schema + tool) and
    // an unsplit plugin `boot_off` seeded disabled via initial `[plugins.boot_off].enabled = false`.
    let opt_dir = tmp.path().join("opt_live");
    std::fs::create_dir_all(&opt_dir).unwrap();
    let opt_log = tmp.path().join("opt_hello.jsonl");
    let opt_reload_log = tmp.path().join("opt_reload.jsonl");
    write_runner(&opt_dir, "opt_live", Some(&opt_log), &opt_reload_log);
    std::fs::write(
        opt_dir.join("plugin.toml"),
        r#"
name = "opt_live"
version = "0.1.0"
rpc_version = 1
default_enabled = false
cmd = ["/bin/sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000

[capabilities]
allow = ["tools"]

[config_schema]
type = "object"
additionalProperties = false
[config_schema.properties]
timeout_ms = { type = "integer", minimum = 10, default = 1000 }

[[tools]]
name = "opt_ping"
description = "Optional ping"
door = "read"
parameters = { type = "object" }
"#,
    )
    .unwrap();

    let boot_dir = tmp.path().join("boot_off");
    std::fs::create_dir_all(&boot_dir).unwrap();
    let boot_log = tmp.path().join("boot_hello.jsonl");
    let boot_reload_log = tmp.path().join("boot_reload.jsonl");
    write_runner(&boot_dir, "boot_off", Some(&boot_log), &boot_reload_log);
    std::fs::write(
        boot_dir.join("plugin.toml"),
        r#"
name = "boot_off"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/sh", "run.sh"]
handshake = true
handshake_timeout_ms = 5000

[capabilities]
allow = ["events.async"]

[[events]]
pattern = "app.start"
mode = "async"
"#,
    )
    .unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.boot_off]\nenabled = false\n").unwrap();
    let tok = "r1-edge-tok";
    let auth = [("Authorization", "Bearer r1-edge-tok")];
    let u = Ui::start_cfg("r1-edge", |mut c| {
        c.auth_token = Some(tok.into());
        c.config_path = Some(cfg_path.clone());
        c.plugin_roots = vec![
            solo_dir.clone(),
            duo_dir.clone(),
            opt_dir.clone(),
            boot_dir.clone(),
        ];
        c
    })
    .await;

    let wait_state = |plugin: &'static str, want: &'static str| {
        let u_ref = &u;
        async move {
            let mut last = Value::Null;
            for _ in 0..80 {
                let r = u_ref.http("GET", "/api/plugins", &auth, None).await;
                let j: Value = serde_json::from_str(r.body()).unwrap();
                if let Some(p) = j["plugins"]
                    .as_array()
                    .and_then(|a| a.iter().find(|p| p["name"] == plugin))
                {
                    last = p.clone();
                    if p["runtime"]["state"] == want
                        && (want != "running" || p["runtime"]["pid"].as_u64().is_some())
                    {
                        return p.clone();
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("timed out waiting for {plugin} state={want}, last={last}");
        }
    };

    let solo_boot = wait_state("solo_live", "running").await;
    let solo_pid = solo_boot["runtime"]["pid"].as_u64().unwrap();
    let duo_boot = wait_state("duo_live", "running").await;
    let duo_pid = duo_boot["runtime"]["pid"].as_u64().unwrap();

    // 1a. PATCH config on unsplit `solo_live` fires live `config/reload` on the same PID with
    //     `params.config == {"limit": 77, "mode": "safe"}` and NO `"enabled"` key.
    let patch_res = u
        .http(
            "PATCH",
            "/api/plugins/groups/solo_live/config",
            &auth,
            Some(r#"{"scope":"agent","config":{"limit":77,"mode":"safe"}}"#),
        )
        .await;
    assert_eq!(patch_res.status, 200, "{}", patch_res.body());
    let mut solo_reload_line = String::new();
    for _ in 0..80 {
        if let Ok(s) = std::fs::read_to_string(&solo_reload_log) {
            if let Some(first) = s.lines().next() {
                solo_reload_line = first.to_string();
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!solo_reload_line.is_empty(), "unsplit Agent plugin must receive live config/reload");
    let solo_rpc: Value = serde_json::from_str(&solo_reload_line).unwrap();
    assert_eq!(
        solo_rpc["params"]["config"],
        json!({"limit": 77, "mode": "safe"}),
        "unsplit config/reload must deliver [plugins.solo_live] with 'enabled' stripped: {solo_rpc}"
    );
    assert!(solo_rpc["params"]["config"].get("enabled").is_none());
    let solo_still = wait_state("solo_live", "running").await;
    assert_eq!(solo_still["runtime"]["pid"].as_u64(), Some(solo_pid));

    // 1b. Group-disabling unsplit `solo_live` stops the child process and marks it disabled in
    //     both `/api/plugins` and runtime discovery; re-enabling spawns it with clean `hello.config`
    //     (still containing `{"limit": 77, "mode": "safe"}` and zero `"enabled"` key).
    let solo_off = u
        .http(
            "POST",
            "/api/plugins/groups/solo_live/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":false}"#),
        )
        .await;
    assert_eq!(solo_off.status, 200, "{}", solo_off.body());
    let solo_stopped = wait_state("solo_live", "stopped").await;
    assert_eq!(solo_stopped["enabled"], false);
    assert_eq!(solo_stopped["config_disabled"], true);

    let solo_on = u
        .http(
            "POST",
            "/api/plugins/groups/solo_live/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":true}"#),
        )
        .await;
    assert_eq!(solo_on.status, 200, "{}", solo_on.body());
    let solo_restarted = wait_state("solo_live", "running").await;
    assert_eq!(solo_restarted["enabled"], true);
    assert_eq!(solo_restarted["config_disabled"], false);
    let last_hello: Value = serde_json::from_str(
        std::fs::read_to_string(&solo_hello_log)
            .unwrap()
            .lines()
            .last()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        last_hello["params"]["config"],
        json!({"limit": 77, "mode": "safe"}),
        "re-spawned unsplit plugin must receive clean hello.config without 'enabled': {last_hello}"
    );
    assert!(last_hello["params"]["config"].get("enabled").is_none());

    // 2a. Disabling ONLY the primary group `duo_live` (`== spec.name`) keeps `duo_live` subprocess
    //     running on `duo_pid` and delivers live `config/reload` with `duo_live=false, duo_helper=true`.
    let duo_primary_off = u
        .http(
            "POST",
            "/api/plugins/groups/duo_live/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":false}"#),
        )
        .await;
    assert_eq!(duo_primary_off.status, 200, "{}", duo_primary_off.body());
    let mut duo_reload_line = String::new();
    for _ in 0..80 {
        if let Ok(s) = std::fs::read_to_string(&duo_reload_log) {
            if let Some(first) = s.lines().next() {
                duo_reload_line = first.to_string();
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(!duo_reload_line.is_empty(), "primary-only disable must live-reload multi-group plugin");
    let duo_rpc: Value = serde_json::from_str(&duo_reload_line).unwrap();
    assert_eq!(duo_rpc["params"]["group_configs"]["duo_live"]["enabled"], false);
    assert_eq!(duo_rpc["params"]["group_configs"]["duo_helper"]["enabled"], true);
    let duo_alive = wait_state("duo_live", "running").await;
    assert_eq!(
        duo_alive["runtime"]["pid"].as_u64(),
        Some(duo_pid),
        "disabling primary group alone must not stop subprocess while sibling group stays enabled"
    );
    assert_eq!(duo_alive["enabled"], true);
    assert_eq!(duo_alive["config_disabled"], false);

    let g_res = u.http("GET", "/api/plugin_graph", &auth, None).await;
    let g_json: Value = serde_json::from_str(g_res.body()).unwrap();
    let group_enabled = |j: &Value, name: &str| -> bool {
        let duo_plug = j["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "duo_live")
            .expect("duo_live plugin row");
        duo_plug["details"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["name"] == name)
            .unwrap_or_else(|| panic!("missing group detail {name}"))["enabled"]
            .as_bool()
            .unwrap()
    };
    let helper_node_enabled = |j: &Value| -> bool {
        j["graph"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["id"] == "group:agent:duo_helper")
            .expect("group:agent:duo_helper node")["meta"]["enabled"]
            .as_bool()
            .unwrap()
    };
    assert!(!group_enabled(&g_json, "duo_live"));
    assert!(group_enabled(&g_json, "duo_helper"));
    assert!(helper_node_enabled(&g_json));

    // 2b. Re-enable `duo_live`, then disable the whole `duo_live` plugin in Store via
    //     `POST /api/plugins/duo_live/toggle {"enabled":false}` (no config disable) — subprocess
    //     stops AND both `duo_live` and `duo_helper` report `enabled = false` in `/api/plugins/graph`.
    let duo_primary_on = u
        .http(
            "POST",
            "/api/plugins/groups/duo_live/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":true}"#),
        )
        .await;
    assert_eq!(duo_primary_on.status, 200, "{}", duo_primary_on.body());

    let duo_store_off = u
        .http(
            "POST",
            "/api/plugins/duo_live/toggle",
            &auth,
            Some(r#"{"enabled":false}"#),
        )
        .await;
    assert_eq!(duo_store_off.status, 200, "{}", duo_store_off.body());
    let _ = wait_state("duo_live", "stopped").await;

    let g_after = u.http("GET", "/api/plugin_graph", &auth, None).await;
    let g_after_json: Value = serde_json::from_str(g_after.body()).unwrap();
    assert!(
        !group_enabled(&g_after_json, "duo_live"),
        "whole-plugin Store disable must mark primary group disabled"
    );
    assert!(
        !group_enabled(&g_after_json, "duo_helper"),
        "whole-plugin Store disable must mark sibling group disabled"
    );
    assert!(
        !helper_node_enabled(&g_after_json),
        "whole-plugin Store disable must mark sibling graph node disabled"
    );

    // 2c. Re-enabling ONLY `duo_helper` via `POST /api/plugins/groups/duo_helper/toggle` while
    //     `duo_live`'s Store `PluginRecord.enabled == false` flips the Store record on, spawns the
    //     subprocess, enables `duo_helper`, AND keeps untoggled non-pinned sibling `duo_live` off.
    let helper_only_on = u
        .http(
            "POST",
            "/api/plugins/groups/duo_helper/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":true}"#),
        )
        .await;
    assert_eq!(helper_only_on.status, 200, "{}", helper_only_on.body());
    let duo_respawned = wait_state("duo_live", "running").await;
    assert_eq!(duo_respawned["enabled"], true);
    assert_eq!(duo_respawned["config_disabled"], false);
    let g_helper_only = u.http("GET", "/api/plugin_graph", &auth, None).await;
    let g_helper_json: Value = serde_json::from_str(g_helper_only.body()).unwrap();
    assert!(
        !group_enabled(&g_helper_json, "duo_live"),
        "enabling only duo_helper must not inadvertently enable sibling duo_live"
    );
    assert!(
        group_enabled(&g_helper_json, "duo_helper") && helper_node_enabled(&g_helper_json),
        "duo_helper must be active after group toggle enable"
    );

    // 3a. `default_enabled = false` unsplit `opt_live`: saving `[plugins.opt_live]` parameters via
    //     `PATCH /api/plugins/groups/opt_live/config` (no `enabled` key) must NOT auto-enable or spawn it.
    let patch_opt = u
        .http(
            "PATCH",
            "/api/plugins/groups/opt_live/config",
            &auth,
            Some(r#"{"scope":"agent","config":{"timeout_ms":500}}"#),
        )
        .await;
    assert_eq!(patch_opt.status, 200, "{}", patch_opt.body());
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(!opt_log.exists(), "parameter-only patch must not spawn default_enabled=false plugin");
    let g_opt_off: Value =
        serde_json::from_str(u.http("GET", "/api/plugin_graph", &auth, None).await.body())
            .unwrap();
    let opt_row = g_opt_off["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "opt_live")
        .expect("opt_live row");
    assert_eq!(opt_row["enabled"], false);
    assert_eq!(opt_row["details"]["groups"][0]["enabled"], false);
    let d_opt = impromptu_host::plugin::discover_config_and_root_plugins(
        Some(&cfg_path),
        std::slice::from_ref(&opt_dir),
    )
    .unwrap();
    assert!(
        !d_opt.iter().find(|(s, _, _)| s.name == "opt_live").unwrap().1,
        "discover must keep default_enabled=false opt_live disabled with parameter-only [plugins.opt_live]"
    );

    // 3b. Store-level toggle `POST /api/plugins/opt_live/toggle {"enabled":true}` with parameter-only
    //     `[plugins.opt_live] timeout_ms = 500` spawns `opt_live`, delivers `{"timeout_ms":500}`,
    //     and reports `enabled = true` in `/api/plugins/graph`.
    let opt_store_on = u
        .http(
            "POST",
            "/api/plugins/opt_live/toggle",
            &auth,
            Some(r#"{"enabled":true}"#),
        )
        .await;
    assert_eq!(opt_store_on.status, 200, "{}", opt_store_on.body());
    let _ = wait_state("opt_live", "running").await;
    let read_jsonl = |p: &std::path::Path| -> Vec<Value> {
        std::fs::read_to_string(p)
            .unwrap()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    let opt_events = read_jsonl(&opt_log);
    assert_eq!(opt_events.last().unwrap()["params"]["config"], json!({"timeout_ms": 500}));
    let g_opt_store_on: Value =
        serde_json::from_str(u.http("GET", "/api/plugin_graph", &auth, None).await.body())
            .unwrap();
    let opt_row_on = g_opt_store_on["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "opt_live")
        .unwrap();
    assert_eq!(opt_row_on["enabled"], true);
    assert_eq!(opt_row_on["config_disabled"], false);
    assert_eq!(opt_row_on["details"]["groups"][0]["enabled"], true);

    // Toggle `opt_live` off in Store, then re-enable via `POST /api/plugins/groups/opt_live/toggle`
    // — must flip Store `PluginRecord.enabled = true`, spawn `opt_live`, preserve `timeout_ms = 500`
    // (stripping `"enabled"`), and report `enabled = true` / `running` in `/api/plugins/graph`.
    let opt_store_off = u
        .http(
            "POST",
            "/api/plugins/opt_live/toggle",
            &auth,
            Some(r#"{"enabled":false}"#),
        )
        .await;
    assert_eq!(opt_store_off.status, 200, "{}", opt_store_off.body());
    let _ = wait_state("opt_live", "stopped").await;

    let opt_group_on = u
        .http(
            "POST",
            "/api/plugins/groups/opt_live/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":true}"#),
        )
        .await;
    assert_eq!(opt_group_on.status, 200, "{}", opt_group_on.body());
    let opt_running = wait_state("opt_live", "running").await;
    assert_eq!(opt_running["enabled"], true);
    let opt_events2 = read_jsonl(&opt_log);
    assert_eq!(opt_events2.last().unwrap()["params"]["config"], json!({"timeout_ms": 500}));
    assert!(opt_events2.last().unwrap()["params"]["config"].get("enabled").is_none());

    // 3c. `boot_off` seeded disabled from initial `[plugins.boot_off].enabled = false`:
    //     `POST /api/plugins/groups/boot_off/toggle {"scope":"agent","enabled":true}` activates
    //     both config and Store `PluginRecord` and spawns `boot_off`.
    let g_boot_before: Value =
        serde_json::from_str(u.http("GET", "/api/plugin_graph", &auth, None).await.body())
            .unwrap();
    let boot_before = g_boot_before["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "boot_off")
        .expect("boot_off row");
    assert_eq!(boot_before["enabled"], false);
    assert_eq!(boot_before["config_disabled"], true);
    assert!(!boot_log.exists());

    let boot_group_on = u
        .http(
            "POST",
            "/api/plugins/groups/boot_off/toggle",
            &auth,
            Some(r#"{"scope":"agent","enabled":true}"#),
        )
        .await;
    assert_eq!(boot_group_on.status, 200, "{}", boot_group_on.body());
    let boot_running = wait_state("boot_off", "running").await;
    assert_eq!(boot_running["enabled"], true);
    assert_eq!(boot_running["config_disabled"], false);
    let g_boot_after: Value =
        serde_json::from_str(u.http("GET", "/api/plugin_graph", &auth, None).await.body())
            .unwrap();
    let boot_after = g_boot_after["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "boot_off")
        .unwrap();
    assert_eq!(boot_after["enabled"], true);
    assert_eq!(boot_after["config_disabled"], false);
    assert_eq!(boot_after["details"]["groups"][0]["enabled"], true);
    assert_eq!(boot_after["runtime"]["state"], "running");

    u.end().await;
}
