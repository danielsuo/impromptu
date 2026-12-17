//! Integration test crate root for `impromptu_ui_test` (split into <= 600-LOC modules).

mod browser_restart_persistence_cdp_test;
mod impromptu_ui_common;
mod wave1_surface_cdp_test;
mod project_work_cdp_test;
mod tmux_ui_cdp_collapse_settings_test;
mod tmux_ui_cdp_drag_layout_test;
mod tmux_ui_cdp_nav_test;
mod tmux_ui_cdp_touch_stack_test;
mod tmux_ui_hooks_test;
mod tmux_ui_smoke_test;

#[tokio::test]
async fn impromptu_styles_asset_wrapping_and_compact_header_contract() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = impromptu_ui::ServerConfig::new(dir.path().join("store.db"));
    cfg.port = 0;
    let srv = impromptu_ui::start_server(cfg).await.unwrap();
    let (st, styles_js, _) =
        impromptu_ui_common::http_send(srv.addr(), "GET", "/widgets/impromptu/styles.js", None).await;
    assert_eq!(st, 200);
    for needle in [
        "overflow-wrap: anywhere", "white-space: pre-wrap", "min-width: 0",
        "data-pane-kind=\"nodes\"", "data-pane-kind=\"node-detail\"",
        "data-action=\"pane-split-h\"", "data-action=\"pane-popout\"",
        "padding-inline: var(--imp-space-2, 8px)",
    ] {
        assert!(styles_js.contains(needle), "/widgets/impromptu/styles.js missing {needle}");
    }
    assert!(!styles_js.contains("!important"), "/widgets/impromptu/styles.js must omit !important");
    assert!(!styles_js.contains("window.__IMP_"), "/widgets/impromptu/styles.js leaked window.__IMP_");
    srv.shutdown().await;
}

#[tokio::test]
async fn ui_cleanup_impromptu_and_projects_tablet_regression() {
    use impromptu_store::NodePutReq;
    use impromptu_ui::{start_server, ServerConfig};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    impromptu_ui_common::upsert_test_agent(&store, "worker-a", "fast/m1", Some("task-demo-blocked"));
    let long_sha = "0123456789abcdef".repeat(4);
    let long_fp = "[audit-key:vision:layout|impromptu|desktop_1280|unbroken_fingerprint_segment_0123456789abcdef0123456789abcdef]";
    let long_desc = format!(
        "Blocked pending sign-off\n\n### Tracked Fingerprints\n\
- `{long_fp}` (`P1`) **layout issue on impromptu**\n\
- Path: `/var/lib/impromptu/audit/run_latest/screenshots/desktop_1280_dark_impromptu_unbroken_name_0123456789abcdef.png`\n\
- Blob: `/api/blobs/{long_sha}`\n\
- URL: https://example.invalid/api/blobs/{long_sha}/view?ref=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
- Link: [impromptu_unbroken_proof_label_{long_sha}](/api/blobs/{long_sha})\n\
- Aux: aux://art-node-1000000000000-1-unbroken-artifact-id-0123456789\n\
> Auto-closure rule: `[audit-key:vision:layout|impromptu|tablet|bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb]`\n\n\
```text\n{long_fp} /api/blobs/{long_sha}/fenced/unbroken/line/0123456789\n```\n\n\
[ui_context: window=Impromptu, pane=node-detail]"
    );
    store.node_put(&human, NodePutReq {
        id: Some("task-demo-blocked".into()),
        tags: vec!["task".into()],
        body: json!({
            "title": "Enable cross-provider quota rollover alert threshold config",
            "status": "blocked",
            "description": long_desc,
            "steps": [
                format!("Verify `{long_fp}` wraps cleanly without clipping"),
                format!("Check `/api/blobs/{long_sha}` inside detail bounds")
            ]
        }),
        ..Default::default()
    }).unwrap();
    let rel_dst = impromptu_store::Handle::Node(format!("task-related-unbroken-{long_sha}"));
    store.edge_put_kind(&human, "task-demo-blocked", &rel_dst, "relates_to").unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("msg-ui-ctx".into()),
                tags: vec!["message".into(), "omni".into()],
                body: json!({
                    "author": "human",
                    "body": "build me a new window with chat feed of mentions\n\n[ui_context: model=fast/m1, window=Slack, pane=channel-feed]",
                    "to": ["agent:lead"]
                }),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("impromptu-roadmap".into()),
                tags: vec!["roadmap".into()],
                body: json!({
                    "items": [{"id": "rm-1", "title": "Roadmap test item", "detail": "Verify placeholder width", "status": "planned"}],
                    "features": [{"id": "ft-1", "title": "Shipped feature", "detail": "Verify compact render"}]
                }),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("impromptu-health".into()),
                tags: vec!["health".into()],
                body: json!({
                    "total_prod_loc": 1200,
                    "total_test_loc": 800,
                    "crate_count": 4,
                    "ts_files": 10,
                    "crates": [
                        {"crate": "ui", "prod_loc": 600, "test_loc": 400, "files": 5},
                        {"crate": "store", "prod_loc": 600, "test_loc": 400, "files": 5}
                    ]
                }),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("project-impromptu".into()),
                tags: vec!["project".into()],
                body: json!({"title": "Impromptu", "status": "active"}),
                ..Default::default()
            },
        )
        .unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    let ran = impromptu_ui_common::run_chrome_cdp(
        addr,
        r##"
async def ev(expr):
    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
    assert "exceptionDetails" not in r, r
    return r["result"].get("value")

async def switch_win(name):
    ok = await ev(f"""(() => {{
        const btn = Array.from(document.querySelectorAll('.w-win-tab')).find(el => (el.textContent || '').includes({json.dumps(name)}));
        if (btn) {{ btn.click(); return true; }}
        if (typeof window.TMUX_RUN_CMD === 'function') {{
            window.TMUX_RUN_CMD({{ cmd: 'select-window', target: {json.dumps(name)} }});
            return true;
        }}
        return false;
    }})()""")
    assert ok, f"missing window {name}"
    for _ in range(30):
        await asyncio.sleep(0.08)
        cur = await ev("document.querySelector('.w-win-tab.active')?.textContent || document.querySelector('#floatingLayer .w-win-title')?.textContent || ''")
        if name in (cur or ""):
            break

# 1. Desktop 1440x900 & 1280x800 Impromptu checks
await switch_win("Impromptu")
for dw, dh in ((1440, 900), (1280, 800)):
    await call("Emulation.setDeviceMetricsOverride", {"width": dw, "height": dh, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False})
    await asyncio.sleep(0.2)
    desk_id = await ev("""(() => {
        const kv = document.querySelector('.pane[data-pane-kind="node-detail"] imp-kv');
        const idText = kv ? Array.from(kv.querySelectorAll('.imp-kv-row')).map(r => r.textContent || '').join(' ') : '';
        const dupBadges = Array.from(document.querySelectorAll('.pane[data-pane-kind="node-detail"] .imp-toolbar imp-badge, .pane[data-pane-kind="node-detail"] .imp-toolbar .imp-badge'))
            .map(b => (b.textContent || '').trim())
            .filter(t => t.startsWith('#\u2026') || t.startsWith('#...'));
        const clippedPills = Array.from(document.querySelectorAll('.pane[data-pane-kind="node-detail"] .imp-tag-pill, .pane[data-pane-kind="nodes"] .imp-tag-pill'))
            .filter(el => el.scrollWidth > el.clientWidth + 1)
            .map(el => (el.textContent || '').trim());
        return { hasFullId: idText.includes('task-demo-blocked'), dupBadges, clippedPills };
    })()""")
    assert desk_id["hasFullId"], f"Expected full task-demo-blocked ID in node-detail at {dw}x{dh}: {desk_id}"
    assert not desk_id["dupBadges"], f"Unexpected truncated #…/#... badge on node-detail at {dw}x{dh}: {desk_id}"
    assert not desk_id["clippedPills"], f"Clipped tag pills on desktop {dw}x{dh}: {desk_id}"
await asyncio.sleep(0.1)
imp_m = await ev("""(() => {
    const convText = document.querySelector('.pane[data-pane-kind="conversation"] .w-conv-feed')?.innerText || '';
    const dupBadges = Array.from(document.querySelectorAll('.pane[data-pane-kind="node-detail"] .imp-toolbar imp-badge, .pane[data-pane-kind="node-detail"] .imp-toolbar .imp-badge'))
        .map(b => (b.textContent || '').trim())
        .filter(t => t.startsWith('#\u2026') || t.startsWith('#...'));
    const rawDet = document.querySelector('.pane[data-pane-kind="node-detail"] details[data-node-raw-json]');
    const rawInitiallyClosed = Boolean(rawDet && !rawDet.open);
    const rawInitialLen = rawDet ? (rawDet.querySelector('pre')?.textContent || '').length : -1;
    if (rawDet && !rawDet.open) rawDet.open = true;
    const rmInput = document.querySelector('.pane[data-pane-kind="roadmap"] input[type="search"]');
    let placeholderClip = false;
    if (rmInput && rmInput.placeholder) {
        const cs = getComputedStyle(rmInput);
        const canvas = document.createElement('canvas');
        const ctx = canvas.getContext('2d');
        ctx.font = `${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
        const textW = ctx.measureText(rmInput.placeholder).width;
        const padL = parseFloat(cs.paddingLeft) || 0;
        const padR = parseFloat(cs.paddingRight) || 0;
        placeholderClip = textW > (rmInput.clientWidth - padL - padR + 1);
    }
    return {
        hasFeedLeak: convText.includes('feed]') || convText.includes('ui_context'),
        dupBadges,
        rawInitiallyClosed,
        rawInitialLen,
        placeholder: rmInput ? rmInput.placeholder : '',
        placeholderClip,
    };
})()""")
assert not imp_m["hasFeedLeak"], f"Discussion leaked ui_context/feed]: {imp_m}"
assert not imp_m["dupBadges"], f"Unexpected truncated #…/#... badge on node-detail: {imp_m}"
assert imp_m["rawInitiallyClosed"] and imp_m["rawInitialLen"] == 0, f"Raw JSON should stay collapsed and lazy until opened: {imp_m}"
await asyncio.sleep(0.05)
raw_opened = await ev("document.querySelector('.pane[data-pane-kind=\"node-detail\"] details[data-node-raw-json] pre')?.textContent || ''")
assert len(raw_opened.strip()) > 0, "Raw JSON should populate when details is opened"
assert imp_m["placeholder"] and not imp_m["placeholderClip"], f"Roadmap placeholder clipped at 1280px: {imp_m}"

# 1a. Hidden-pane SSE/update dirty-deferral check (zero childList/subsequent mutations while hidden, reconciles on show)
defer_res = await ev("""(async () => {
    const nodesPane = document.querySelector('#stage .pane[data-pane-kind="nodes"]');
    const rmPane = document.querySelector('#stage .pane[data-pane-kind="roadmap"]');
    const nodesBody = nodesPane?.querySelector(':scope > .pane-body');
    const rmBody = rmPane?.querySelector(':scope > .pane-body');
    if (!nodesBody || !rmBody) return { ok: false, reason: 'missing pane bodies' };
    nodesPane.hidden = true;
    rmPane.hidden = true;
    await new Promise(r => setTimeout(r, 40));
    let childMut = 0;
    const mutLog = [];
    const mo = new MutationObserver((recs) => {
        for (const r of recs) if (r.type === 'childList' || r.target !== nodesBody && r.target !== rmBody) {
            childMut++;
            mutLog.push({ type: r.type, target: r.target?.tagName + '.' + r.target?.className, attr: r.attributeName, added: r.addedNodes?.length || 0, removed: r.removedNodes?.length || 0 });
        }
    });
    mo.observe(nodesBody, { childList: true, subtree: true, attributes: true });
    mo.observe(rmBody, { childList: true, subtree: true, attributes: true });
    await fetch('/api/node', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ tags: ['task'], body: { title: 'Hidden Deferred Node', status: 'open' } }),
    });
    for (let i = 0; i < 30; i++) {
        if ((window.IMP?.state()?.nodes || []).some(n => n.body?.title === 'Hidden Deferred Node')) break;
        await new Promise(r => setTimeout(r, 40));
    }
    window.TMUX_RERENDER?.();
    await new Promise(r => setTimeout(r, 80));
    let idleMut = 0;
    const mo2 = new MutationObserver((recs) => { idleMut += recs.length; });
    mo2.observe(nodesBody, { childList: true, subtree: true, attributes: true });
    mo2.observe(rmBody, { childList: true, subtree: true, attributes: true });
    window.TMUX_RERENDER?.();
    await new Promise(r => setTimeout(r, 60));
    mo.disconnect();
    mo2.disconnect();
    const dirtyWhileHidden = nodesBody.dataset.impDeferredDirty === '1' && rmBody.dataset.impDeferredDirty === '1';
    nodesPane.hidden = false;
    rmPane.hidden = false;
    window.TMUX_RERENDER?.();
    await new Promise(r => setTimeout(r, 80));
    const clearedOnShow = !nodesBody.dataset.impDeferredDirty && !rmBody.dataset.impDeferredDirty;
    const hasNewNode = (nodesBody.textContent || '').includes('Hidden Deferred Node');
    return { ok: childMut === 0 && idleMut === 0 && dirtyWhileHidden && clearedOnShow && hasNewNode, childMut, mutLog, idleMut, dirtyWhileHidden, clearedOnShow, hasNewNode };
})()""")
assert defer_res and defer_res["ok"], f"Hidden-pane dirty-defer failed: {defer_res}"

# 1b. Ideas & Detail long-token wrapping + Impromptu header/toolbar parity across breakpoints & themes
DETAIL_CHECK_JS = """(() => {
    const p = document.querySelector('#stage .pane[data-pane-kind="node-detail"]');
    const body = p?.querySelector(':scope > .pane-body');
    const desc = body?.querySelector('[data-node-desc="task-demo-blocked"]');
    const steps = body?.querySelector('[data-node-steps="task-demo-blocked"]');
    if (!p || !body || !desc || !steps) return { missing: true };
    const br = body.getBoundingClientRect();
    const lb = br.left + body.clientLeft - 1, rb = br.left + body.clientLeft + body.clientWidth + 1;
    const bad = [];
    const rec = (kind, el, r) => { if (bad.length < 8) bad.push({ kind, tag: el.tagName, cls: String(el.className || ''), l: Math.round(r.left), r: Math.round(r.right), rb: Math.round(rb), txt: (el.textContent || '').slice(0, 40) }); };
    for (const pre of body.querySelectorAll('pre, .imp-md-codeblock, .w-pre')) {
        const r = pre.getBoundingClientRect();
        if ((r.width || r.height) && (pre.scrollWidth > pre.clientWidth + 1 || r.right > rb || r.left < lb)) rec(`pre(${pre.scrollWidth}>${pre.clientWidth})`, pre, r);
    }
    for (const el of body.querySelectorAll('[data-node-desc] :is(code,a,.imp-md-chip,li,.imp-md-p,.imp-md-quote), [data-node-steps] :is(div,code), [data-node-edges] .w-link')) {
        for (const r of el.getClientRects()) if (r.width > 0 && (r.right > rb || r.left < lb)) { rec('rect', el, r); break; }
    }
    for (const root of [desc, steps]) {
        const w = document.createTreeWalker(root, NodeFilter.SHOW_TEXT); let tn;
        while ((tn = w.nextNode())) {
            if (!(tn.nodeValue || '').trim()) continue;
            const rg = document.createRange(); rg.selectNodeContents(tn);
            for (const r of rg.getClientRects()) if (r.width > 0 && (r.right > rb || r.left < lb)) { rec('text', tn.parentElement || root, r); break; }
        }
    }
    const fp = '[audit-key:vision:layout|impromptu|desktop_1280|unbroken_fingerprint_segment_0123456789abcdef0123456789abcdef]';
    return { paneW: Math.round(p.getBoundingClientRect().width), bodySW: body.scrollWidth, bodyCW: body.clientWidth,
        docOverflow: document.documentElement.scrollWidth - window.innerWidth,
        hasVerbatimFp: (desc.textContent || '').includes(fp) && (steps.textContent || '').includes(fp), bad };
})()"""
HDR_CHECK_JS = """(() => Array.from(document.querySelectorAll('#stage .pane:not(.is-collapsed-h)')).map(p => {
    const hdr = p.querySelector(':scope > .pane-hdr'), title = hdr?.querySelector(':scope > .pane-title');
    const hr = hdr?.getBoundingClientRect(), pr = p.getBoundingClientRect();
    const vis = Array.from(hdr?.querySelectorAll(':scope > .pane-grip, :scope > .pane-title, :scope > button, :scope > .pane-hdr-actions > button') || [])
        .filter(el => { const r = el.getBoundingClientRect(); return getComputedStyle(el).display !== 'none' && r.width > 0 && r.height > 0; });
    const rects = vis.map(el => ({ id: el.dataset.action || el.className.split(' ')[0], r: el.getBoundingClientRect() }));
    const overlaps = [];
    for (let i = 0; i < rects.length; i++) {
        if (rects[i].r.right > pr.right + 1 || rects[i].r.left < pr.left - 1) overlaps.push(`clip:${rects[i].id}`);
        for (let j = i + 1; j < rects.length; j++) {
            const a = rects[i].r, b = rects[j].r;
            if (!(a.right <= b.left + 1 || a.left >= b.right - 1 || a.bottom <= b.top + 1 || a.top >= b.bottom - 1)) overlaps.push(`${rects[i].id}<>${rects[j].id}`);
        }
    }
    const pills = p.querySelector('[data-nodes-scope-bar] .w-pill-row'), kv = p.querySelector('imp-kv');
    const acts = hdr?.querySelector(':scope > .pane-hdr-actions')?.getBoundingClientRect();
    const col = hdr?.querySelector(':scope > button.pane-collapse-btn')?.getBoundingClientRect();
    return { kind: p.dataset.paneKind, text: title ? title.textContent.trim() : '', paneW: Math.round(pr.width),
        titleSW: title ? title.scrollWidth : 0, titleCW: title ? title.clientWidth : 0,
        clipped: Boolean(title && hr && hr.height > 0 && title.scrollWidth > title.clientWidth),
        rightGap: (hr && acts) ? Math.round(hr.right - acts.right) : 0, colH: col ? Math.round(col.height) : 0,
        overlaps, actions: rects.map(x => x.id),
        domActions: Array.from(hdr?.querySelectorAll(':scope > .pane-hdr-actions > button') || []).map(b => b.dataset.action),
        pillsSW: pills ? pills.scrollWidth : 0, pillsCW: pills ? pills.clientWidth : 0,
        hasFullId: kv ? (kv.textContent || '').includes('task-demo-blocked') : false };
}))()"""
layout_errs = []
await ev("window.__testNodesBody = document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] > .pane-body'); window.__testDetailBody = document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] > .pane-body');")
for vw, vh, mob, touch in ((1440, 900, False, False), (1280, 800, False, False), (1176, 1568, True, True), (1024, 768, False, False), (1024, 768, True, True), (961, 768, True, True), (900, 1024, True, True), (820, 1180, True, True), (768, 1024, True, True)):
    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 2 if vw == 768 else 1, "mobile": mob})
    await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5} if touch else {"enabled": False})
    await asyncio.sleep(0.2)
    for theme in ("light", "dark"):
        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
        await asyncio.sleep(0.1)
        dm = await ev(DETAIL_CHECK_JS)
        if not (dm and not dm.get("missing") and dm["hasVerbatimFp"] and dm["bodySW"] <= dm["bodyCW"] and dm["docOverflow"] <= 0 and not dm["bad"]):
            layout_errs.append(f"node-detail overflow at {vw}x{vh} touch={touch} ({theme}): {dm}")
        hm = await ev(HDR_CHECK_JS); by_kind = {h["kind"]: h for h in hm}
        assert "nodes" in by_kind and "node-detail" in by_kind and by_kind["node-detail"]["hasFullId"], f"missing panes at {vw}x{vh} ({theme}): {hm}"
        assert by_kind["nodes"]["text"] == "Requests & Tasks" and by_kind["node-detail"]["text"] == "Ideas & Detail", f"unexpected pane titles: {hm}"
        for h in hm:
            if h["clipped"] or h["overlaps"] or h["rightGap"] > 16: layout_errs.append(f"header issue at {vw}x{vh} touch={touch} ({theme}): {h}")
            if touch and h["colH"] and h["colH"] < 30: layout_errs.append(f"collapse btn short at {vw}x{vh} ({theme}): {h}")
            assert {"pane-split-h", "pane-split-v", "pane-zoom-toggle", "pane-popout", "pane-feedback", "pane-close"} <= set(h["domActions"]), f"deleted pane action at {vw}x{vh}: {h}"
        if vw >= 1280:
            for k in ("nodes", "node-detail"):
                if not {"pane-split-h", "pane-split-v", "pane-popout"} <= set(by_kind[k]["actions"]): layout_errs.append(f"desktop {vw} hid inline actions: {by_kind[k]}")
        if by_kind["nodes"]["paneW"] >= 330 and by_kind["nodes"]["pillsSW"] > by_kind["nodes"]["pillsCW"] + 1: layout_errs.append(f"nodes scope pills clipped at {vw}x{vh} touch={touch} ({theme}): {by_kind['nodes']}")
    if vw in (768, 900):
        menu_chk = await ev("""(() => {
            const hdrMore = document.querySelectorAll('#stage .pane-hdr [data-action="pane-more"]').length;
            const mb = document.querySelector('#stage .pane-switcher [data-action="pane-switcher-more"]');
            if (!mb) return { hdrMore, items: [] };
            mb.focus(); mb.click();
            const menu = mb.parentElement?.querySelector('.pane-more-menu');
            const items = menu && !menu.hidden ? Array.from(menu.querySelectorAll('[data-more-action]')).map(el => el.dataset.moreAction) : [];
            mb.click();
            const r = mb.getBoundingClientRect();
            return { hdrMore, items, w: r.width, h: r.height };
        })()""")
        assert menu_chk["hdrMore"] == 0 and menu_chk["w"] >= 44 and {"split-h", "split-v", "zoom", "popout", "pane-feedback", "close"} <= set(menu_chk["items"]), f"tablet overflow menu incomplete at {vw}: {menu_chk}"
    if vw == 1024 and not touch:
        assert await ev("(() => { const b = document.querySelector('[data-widget-kind=\"omni-btn\"] button'); return Boolean(b && b.getBoundingClientRect().width > 0); })()"), "1024px missing Command palette trigger"
    if vw == 820:
        for key in ("Home", "End", "Enter"):
            await ev(f"document.querySelector('#stage .fold-split > .gutter')?.dispatchEvent(new KeyboardEvent('keydown', {{ key: {json.dumps(key)}, bubbles: true }}))")
            await asyncio.sleep(0.08)
            for h in await ev(HDR_CHECK_JS):
                if h["clipped"] or h["overlaps"]: layout_errs.append(f"resized fold ({key}) header clipped: {h}")
            dm_r = await ev(DETAIL_CHECK_JS)
            if dm_r["bodySW"] > dm_r["bodyCW"] or dm_r["bad"]: layout_errs.append(f"resized fold ({key}) detail overflow: {dm_r}")
        for mw in ("355px", "260px"):
            await ev(f"document.querySelector('#stage .fold-split > .split-child').style.maxWidth = {json.dumps(mw)}")
            await asyncio.sleep(0.08)
            for h in await ev(HDR_CHECK_JS):
                if h["clipped"] or h["overlaps"]: layout_errs.append(f"{mw} fold header clipped: {h}")
                if mw == "355px" and h["kind"] == "nodes" and h["pillsSW"] > h["pillsCW"]: layout_errs.append(f"355px pills clipped: {h}")
        await ev("document.querySelector('#stage .fold-split > .split-child').style.maxWidth = ''")
assert await ev("window.__testNodesBody === document.querySelector('#stage .pane[data-pane-kind=\"nodes\"] > .pane-body') && window.__testDetailBody === document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] > .pane-body')"), "preserveDom lost pane-body identity across resize"
assert not layout_errs, "Impromptu layout regressions:\n" + "\n".join(layout_errs[:16])

# 1c. Mobile 390x844 tab-collapse: switch to Ideas & Detail and verify zero overflow in light & dark, then verify pane.select sync & restore touch=off
await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
await asyncio.sleep(0.2)
await ev("Array.from(document.querySelectorAll('#stage .pane-switcher .pane-pill')).find(b => b.textContent.includes('Ideas & Detail'))?.click()")
for _ in range(20):
    if await ev("Boolean(document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] [data-node-desc=\"task-demo-blocked\"]'))"): break
    await asyncio.sleep(0.08)
for theme in ("light", "dark"):
    await ev(f"window.IMP.setTheme({json.dumps(theme)})"); await asyncio.sleep(0.1)
    dm_m = await ev(DETAIL_CHECK_JS)
    assert dm_m and not dm_m.get("missing") and dm_m["bodySW"] <= dm_m["bodyCW"] and dm_m["docOverflow"] <= 0 and not dm_m["bad"], f"mobile node-detail overflow ({theme}): {dm_m}"
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 2, "mobile": True}); await asyncio.sleep(0.2)
await ev("Array.from(document.querySelectorAll('#stage .pane-switcher .pane-pill')).find(b => b.textContent.includes('Requests & Tasks'))?.click()"); await asyncio.sleep(0.1)
await ev("Array.from(document.querySelectorAll('#stage .pane[data-pane-kind=\"nodes\"] imp-row .imp-row-trigger')).find(b => (b.closest('imp-row')?.textContent || '').includes('Hidden Deferred Node'))?.click()")
for _ in range(25):
    if await ev("(document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] .imp-toolbar')?.textContent || '').includes('Hidden Deferred Node')"): break
    await asyncio.sleep(0.08)
assert await ev("(document.querySelector('#stage .pane[data-pane-kind=\"node-detail\"] .imp-toolbar')?.textContent || '').includes('Hidden Deferred Node')"), "pane.select sync failed on tablet"
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})

# 2. Tablet 768x1024 Projects header check (light & dark)
await switch_win("Projects")
await call("Emulation.setDeviceMetricsOverride", {"width": 768, "height": 1024, "deviceScaleFactor": 1, "mobile": True, "hasTouch": True})
await asyncio.sleep(0.25)
for theme in ("light", "dark"):
    await ev(f"window.IMP.setTheme({json.dumps(theme)})")
    await asyncio.sleep(0.15)
    proj_m = await ev("""(() => {
        const panes = Array.from(document.querySelectorAll('#stage .pane[data-pane-kind="projects"], #stage .pane[data-pane-kind="project-detail"]'));
        return panes.map(p => {
            const title = p.querySelector(':scope > .pane-hdr > .pane-title');
            const actions = p.querySelector(':scope > .pane-hdr > .pane-hdr-actions');
            const tr = title ? title.getBoundingClientRect() : null;
            const ar = actions ? actions.getBoundingClientRect() : null;
            return {
                kind: p.dataset.paneKind,
                text: title ? title.textContent.trim() : '',
                clipped: title ? title.scrollWidth > title.clientWidth + 1 : true,
                overlapsActions: Boolean(tr && ar && tr.right > ar.left + 1),
            };
        });
    })()""")
    assert len(proj_m) == 2, f"Expected both Projects panes on tablet ({theme}): {proj_m}"
    for pm in proj_m:
        assert not pm["clipped"] and not pm["overlapsActions"], f"Projects header clipped/overlapped ({theme}): {pm}"
"##,
    )
    .await;
    if impromptu_ui_common::require_cdp_enabled() {
        assert!(ran, "IMP_REQUIRE_CDP=1: CDP test skipped");
    }
    srv.shutdown().await;
}

#[tokio::test]
async fn impromptu_and_settings_desktop_tablet_dark_latency_budget_cdp() {
    use impromptu_store::NodePutReq;
    use impromptu_ui::{start_server, ServerConfig};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    for i in 0..40 {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(format!("task-perf-{i}")),
                    tags: vec!["task".into()],
                    body: json!({"title": format!("Perf work item {i}"), "status": if i % 3 == 0 { "in_progress" } else { "open" }}),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let rm_items: Vec<_> = (0..10).map(|i| json!({"id": format!("rm-{i}"), "title": format!("Roadmap {i}"), "detail": "perf check", "status": "planned"})).collect();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("impromptu-roadmap".into()),
                tags: vec!["roadmap".into()],
                body: json!({"items": rm_items, "features": []}),
                ..Default::default()
            },
        )
        .unwrap();
    let crates: Vec<_> = (0..15).map(|i| json!({"crate": format!("crate_{i}"), "prod_loc": 500 + i * 20, "test_loc": 200, "files": 4})).collect();
    store
        .node_put(
            &human,
            NodePutReq {
                id: Some("impromptu-health".into()),
                tags: vec!["health".into()],
                body: json!({"total_prod_loc": 9000, "total_test_loc": 3000, "crate_count": 15, "ts_files": 40, "crates": crates}),
                ..Default::default()
            },
        )
        .unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let ran = impromptu_ui_common::run_chrome_cdp(
        srv.addr(),
        r##"
async def ev(expr):
    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
    assert "exceptionDetails" not in r, r
    return r["result"].get("value")

await ev("""
window.__measureT = async (actionFn, readyFn, maxWaitMs = 1200) => {
  return await new Promise((resolve) => {
    const t0 = performance.now();
    const finish = (res) => resolve(res);
    const acted = Boolean(actionFn());
    const syncMs = Number((performance.now() - t0).toFixed(2));
    if (!acted) { finish({ acted: false, ok: false, syncMs, raf1Ms: syncMs, totalMs: syncMs }); return; }
    requestAnimationFrame(() => {
      const raf1Ms = Number((performance.now() - t0).toFixed(2));
      const poll = () => {
        const nowMs = performance.now() - t0;
        if (readyFn()) {
          requestAnimationFrame(() => {
            finish({ acted: true, ok: true, syncMs, raf1Ms, totalMs: Number((performance.now() - t0).toFixed(2)) });
          });
        } else if (nowMs >= maxWaitMs) {
          finish({ acted: true, ok: false, syncMs, raf1Ms, totalMs: Number(nowMs.toFixed(2)) });
        } else {
          setTimeout(poll, 16);
        }
      };
      poll();
    });
  });
};
""")

for label, vw, vh, mob in [("desktop", 1440, 900, False), ("tablet", 1176, 1568, True)]:
    await call("Emulation.setDeviceMetricsOverride", {"width": vw, "height": vh, "deviceScaleFactor": 1, "mobile": mob, "hasTouch": mob})
    await ev("window.IMP.setTheme('dark')")
    for _ in range(40):
        if await ev("Boolean(document.querySelector('.w-win-tab[data-window-id]'))"):
            break
        await asyncio.sleep(0.05)
    await asyncio.sleep(0.25)
    # Warm Settings once on initial viewport if not cached yet, then measure switches.
    for i in range(3):
        r_proj = await ev("""window.__measureT(
          () => { const b = Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'projects'); if (b) b.click(); return !!b; },
          () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'projects' && document.querySelectorAll('#stage .pane').length > 0
        )""")
        assert r_proj["ok"], f"{label} Projects failed: {r_proj}"
        await asyncio.sleep(0.1)
        r_imp = await ev("""window.__measureT(
          () => { const b = Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === 'impromptu'); if (b) b.click(); return !!b; },
          () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'impromptu' && document.querySelectorAll('#stage .pane').length > 0
        )""")
        assert r_imp["ok"] and r_imp["syncMs"] < 40.0 and r_imp["totalMs"] < 85.0, f"{label} dark Impromptu switch #{i} exceeded budget: {r_imp}"
        await asyncio.sleep(0.1)
    r_set = await ev("""window.__measureT(
      () => {
        const sel = document.querySelector('select[data-action="window-select"]');
        if (sel && sel.offsetParent !== null) {
          const opt = Array.from(sel.options).find(o => o.value === 'preset:settings' || (o.textContent || '').trim().toLowerCase() === 'settings');
          if (opt) { sel.value = opt.value; sel.dispatchEvent(new Event('change', { bubbles: true })); return true; }
        }
        const b = document.querySelector('[data-widget="settings-btn"] button, #settingsBtn');
        if (b) b.click();
        return !!b;
      },
      () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
    )""")
    assert r_set["ok"], f"{label} dark Settings open failed: {r_set}"
    if label == "tablet":
        assert r_set["syncMs"] < 40.0 and r_set["totalMs"] < 85.0, f"tablet dark Settings window-select exceeded budget: {r_set}"
    await asyncio.sleep(0.12)
    await ev("document.querySelector('[data-widget=\"settings-btn\"] button, #settingsBtn')?.click()")
    await asyncio.sleep(0.12)
    r_set_warm = await ev("""window.__measureT(
      () => { const b = document.querySelector('[data-widget="settings-btn"] button, #settingsBtn'); if (b) b.click(); return !!b; },
      () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
    )""")
    assert r_set_warm["ok"] and r_set_warm["syncMs"] < 40.0 and r_set_warm["totalMs"] < 85.0, f"{label} dark warm Settings exceeded budget: {r_set_warm}"
    await asyncio.sleep(0.1)
    await ev("document.querySelector('[data-widget=\"settings-btn\"] button, #settingsBtn')?.click()")
    await asyncio.sleep(0.12)
"##,
    )
    .await;
    if impromptu_ui_common::require_cdp_enabled() {
        assert!(ran, "IMP_REQUIRE_CDP=1: CDP test skipped");
    }
    srv.shutdown().await;
}

#[tokio::test]
async fn impromptu_large_store_switch_virtualization_and_hydration_cdp() {
    use impromptu_store::NodePutReq;
    use impromptu_ui::{start_server, ServerConfig};
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    for i in 0..60 {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(format!("task-virt-{i:02}")),
                    tags: vec!["task".into(), "ui".into()],
                    body: json!({
                        "title": format!("Virtualized work item {i:02}"),
                        "status": if i % 2 == 0 { "in_progress" } else { "open" },
                    }),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    // Build a >10KB multi-block markdown report so leading heavy blocks get
    // `data-cv-block="1"` while trailing blocks stay eager for CLS-free pinning.
    let mut long_report = String::from("Review report summary\n\n");
    for sec in 0..8 {
        long_report.push_str(&format!("### Section {sec}\n\n"));
        for bullet in 0..12 {
            long_report.push_str(&format!(
                "- Item {sec}.{bullet}: verified `ui/widgets/impromptu/styles.ts` and `ui/components/feed.ts` containment invariants across resize and warm switch.\n"
            ));
        }
        long_report.push('\n');
    }
    for i in 0..60 {
        let body = if i == 58 {
            long_report.clone()
        } else {
            format!("Message #{i:02}: **status** update with `token_{i:02}` for task-virt-00.")
        };
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(format!("msg-virt-{i:02}")),
                    tags: vec!["message".into()],
                    body: json!({"author": "agent:worker1", "body": body, "node_id": "task-virt-00"}),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let ran = impromptu_ui_common::run_chrome_cdp(
        srv.addr(),
        r##"
async def ev(expr):
    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
    assert "exceptionDetails" not in r, r
    return r["result"].get("value")

await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 800, "deviceScaleFactor": 1, "mobile": False})
for _ in range(60):
    if await ev("Boolean(document.querySelector('.w-win-tab[data-window-id]')) && Boolean(window.IMP_SLACK_MD?.renderRichPostBody)"):
        break
    await asyncio.sleep(0.05)

await ev("""
window.__clickTab = (name) => {
  const b = Array.from(document.querySelectorAll('.w-win-tab')).find(e => e.textContent.trim().toLowerCase() === name);
  if (!b) throw new Error('missing tab: ' + name);
  b.click();
};
window.__cls = 0;
new PerformanceObserver((list) => {
  for (const e of list.getEntries()) if (!e.hadRecentInput) window.__cls += e.value;
}).observe({ type: 'layout-shift', buffered: false });
""")

# Ensure we start on Projects, then cold-mount Impromptu and verify offscreen
# conversation messages defer markdown rendering, and resume after switching away.
await ev("if ((document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() !== 'projects') window.__clickTab('projects');")
await asyncio.sleep(0.2)
cold_snap = await ev("""(() => {
  window.__clickTab('impromptu');
  const f = document.querySelector('.pane[data-pane-kind="conversation"] .w-conv-feed');
  if (!f) return null;
  const items = Array.from(f.children);
  const stubs = items.filter(c => (c.dataset.feedSig || '').startsWith('stub:')).length;
  window.__clickTab('projects');
  return { total: items.length, stubs };
})()""")
assert cold_snap and cold_snap["total"] == 60 and cold_snap["stubs"] >= 48, f"expected deferred offscreen stubs on cold mount, got {cold_snap}"
await asyncio.sleep(0.2)

await ev("window.__cls = 0; window.__clickTab('impromptu');")
for _ in range(60):
    rem = await ev("Array.from(document.querySelectorAll('.w-conv-feed > .imp-feed-item')).filter(c => (c.dataset.feedSig || '').startsWith('stub:')).length")
    if rem == 0:
        break
    await asyncio.sleep(0.05)
await asyncio.sleep(0.2)

settled = await ev("""(() => {
  const f = document.querySelector('.pane[data-pane-kind="conversation"] .w-conv-feed');
  const items = Array.from(f.children);
  const report = items.find(c => c.dataset.feedKey === 'msg-virt-58');
  const md = report?.querySelector('.imp-md-body');
  const wl = document.querySelector('.pane[data-pane-kind="nodes"] .w-list');
  const lastRow = wl?.lastElementChild;
  return {
    total: items.length,
    stubs: items.filter(c => (c.dataset.feedSig || '').startsWith('stub:')).length,
    nonEmpty: items.filter(c => (c.querySelector('.w-conv-msg-body')?.textContent || '').trim().length > 0).length,
    distBot: f.scrollHeight - f.scrollTop - f.clientHeight,
    cvBlocks: md ? md.querySelectorAll(':scope > [data-cv-block="1"]').length : 0,
    lastBlockCv: md?.lastElementChild?.dataset?.cvBlock || '',
    lastRowShrink: lastRow ? getComputedStyle(lastRow).flexShrink : '',
    lastRowH: lastRow ? lastRow.offsetHeight : 0,
    feedContain: getComputedStyle(f).contain,
    cls: window.__cls,
  };
})()""")
assert settled["total"] == 60 and settled["stubs"] == 0 and settled["nonEmpty"] == 60, f"hydration incomplete: {settled}"
assert settled["distBot"] <= 2, f"feed lost bottom pin: {settled}"
assert settled["cvBlocks"] > 0 and settled["lastBlockCv"] == "", f"long report block virtualization mismatch: {settled}"
assert settled["lastRowShrink"] == "0" and settled["lastRowH"] >= 80, f"offscreen imp-row collapsed: {settled}"
assert settled["feedContain"] == "strict", f"expected strict containment on conversation feed: {settled}"
assert settled["cls"] <= 0.020, f"CLS exceeded budget: {settled}"

# Warm re-attach must reuse the feed node and emit zero redundant badge/dot attribute mutations.
await ev("""
window.__feedRef = document.querySelector('.w-conv-feed');
window.__badgeMuts = 0;
const mo = new MutationObserver(recs => { window.__badgeMuts += recs.length; });
for (const el of document.querySelectorAll('#stage imp-badge, #stage imp-status-dot')) mo.observe(el, { attributes: true });
window.__clickTab('projects');
""")
await asyncio.sleep(0.15)
await ev("window.__cls = 0; window.__clickTab('impromptu');")
await asyncio.sleep(0.25)
warm = await ev("""(() => {
  const f = document.querySelector('.w-conv-feed');
  return { sameFeed: f === window.__feedRef, badgeMuts: window.__badgeMuts, distBot: f.scrollHeight - f.scrollTop - f.clientHeight, cls: window.__cls };
})()""")
assert warm["sameFeed"] and warm["badgeMuts"] == 0 and warm["distBot"] <= 2 and warm["cls"] <= 0.020, f"warm switch regression: {warm}"

# Floating-widget pointer-events override via custom property preserves revert-layer and modal/popup interactivity.
pe = await ev("""(() => {
  const st = document.createElement('style');
  st.textContent = '@layer widgets { .probe-pe-none { pointer-events: none; } }';
  document.head.appendChild(st);
  const w = document.createElement('div');
  w.className = 'tmux-floating-widget';
  const c = document.createElement('div');
  c.className = 'probe-pe-none';
  w.appendChild(c);
  document.getElementById('floatingLayer').appendChild(w);
  const closed = getComputedStyle(c).pointerEvents;
  w.dataset.dock = 'modal';
  const modal = [getComputedStyle(w).pointerEvents, getComputedStyle(c).pointerEvents];
  delete w.dataset.dock;
  const pop = document.createElement('imp-popup');
  pop.className = 'is-open';
  w.appendChild(pop);
  const popup = [getComputedStyle(w).pointerEvents, getComputedStyle(c).pointerEvents];
  w.remove(); st.remove();
  return { closed, modal, popup };
})()""")
assert pe == {"closed": "none", "modal": ["none", "auto"], "popup": ["none", "auto"]}, f"pointer-events regression: {pe}"
"##,
    )
    .await;
    if impromptu_ui_common::require_cdp_enabled() {
        assert!(ran, "IMP_REQUIRE_CDP=1: CDP test skipped");
    }
    srv.shutdown().await;
}
