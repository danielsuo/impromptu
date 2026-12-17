//! Cross-pane selection/split EventQueue hooks and edge/node tags UI isolation tests.

use crate::impromptu_ui_common::{
    find_pane, pane_select, put_task, run_chrome_cdp, seed_tmux_ui_fixture, tmux_cmd,
};
use impromptu_store::{Handle};
use impromptu_swarm::{EDGE_KIND_BLOCKS, EDGE_KIND_DEPENDS_ON};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn impromptu_tmux_ui_wires_cross_pane_selection_and_split_hooks() {
    let fx = seed_tmux_ui_fixture().await;
    let addr = fx.addr;

    // Selecting a project on Projects (p2) syncs project_id into Project Details (p3) and emits
    // selection.changed.
    let ev_proj = pane_select(addr, json!({"pane": "p2", "project_id": "project-impromptu"})).await;
    assert!(ev_proj["emitted"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["kind"] == "selection.changed"
            && e["payload"]["project_id"] == "project-impromptu"));
    let w0_proj = serde_json::to_string(&ev_proj["state"]["sessions"][0]["windows"][0]).unwrap();
    assert!(w0_proj.contains("\"project_id\":\"project-impromptu\""));

    // Splitting a project-detail pane from p3 inherits selected project_id via pane.split hook.
    let sp_proj_val = tmux_cmd(addr, "split-window -h -t p3 -k project-detail").await;
    let p19 = find_pane(&sp_proj_val["state"]["sessions"][0]["windows"][0]["root"], "p19")
        .expect("p19 split pane missing from windows[0]");
    assert_eq!(p19["kind"], "project-detail");
    assert_eq!(p19["spec"]["project_id"], "project-impromptu");
    tmux_cmd(addr, "kill-pane -t p19").await;

    // Cross-pane agent selection via ui/tmux priority EventQueue hook.
    // Selecting worker-a (working_on = task-1) in Agents window (p12) syncs node_id=task-1 in Work
    // (w3/w4).
    let ev_wa = pane_select(addr, json!({"pane": "p12", "agent_id": "worker-a"})).await;
    let wa_w1 = serde_json::to_string(&ev_wa["state"]["sessions"][0]["windows"][1]).unwrap();
    let wa_w3 = serde_json::to_string(&ev_wa["state"]["sessions"][0]["windows"][3]).unwrap();
    assert!(wa_w3.contains("\"agent_id\":\"worker-a\""));
    assert!(wa_w1.contains("\"node_id\":\"task-1\""));

    let ev_a = pane_select(addr, json!({"pane": "p12", "agent_id": "worker-b"})).await;
    assert!(ev_a["emitted"].as_array().unwrap().iter().any(|e| e["kind"] == "selection.changed"));
    let w1_panes = serde_json::to_string(&ev_a["state"]["sessions"][0]["windows"][1]).unwrap();
    let w3_panes = serde_json::to_string(&ev_a["state"]["sessions"][0]["windows"][3]).unwrap();
    assert!(w3_panes.contains("\"agent_id\":\"worker-b\""));
    assert!(w1_panes.contains("\"kind\":\"conversation\""));

    // Cross-pane node selection via ui/tmux priority EventQueue hook:
    // selecting task-1 (worked on by worker-a) on p4 resolves agent_id=worker-a into Agents window.
    let ev_n1_val = pane_select(addr, json!({"pane": "p4", "node_id": "task-1"})).await;
    let ev_n1_w1 = serde_json::to_string(&ev_n1_val["state"]["sessions"][0]["windows"][1]).unwrap();
    let ev_n1_w3 = serde_json::to_string(&ev_n1_val["state"]["sessions"][0]["windows"][3]).unwrap();
    assert!(ev_n1_w3.contains("\"agent_id\":\"worker-a\""));
    assert!(ev_n1_w1.contains("\"node_id\":\"task-1\""));

    let ev_n = pane_select(addr, json!({"pane": "p4", "node_id": "task-2"})).await;
    let w3_after_n = serde_json::to_string(&ev_n["state"]["sessions"][0]["windows"][3]).unwrap();
    assert!(w3_after_n.contains("\"agent_id\":\"worker-b\""));
    let w1_after_n = serde_json::to_string(&ev_n["state"]["sessions"][0]["windows"][1]).unwrap();
    assert!(w1_after_n.contains("\"node_id\":\"task-2\""));

    // Splitting a skills pane from p13 (agent-detail) inherits selected agent_id via pane.split
    // hook.
    let sp_val = tmux_cmd(addr, "split-window -h -t p13 -k skills").await;
    let p20 = find_pane(&sp_val["state"]["sessions"][0]["windows"][3]["root"], "p20")
        .expect("p20 split pane missing from windows[3]");
    assert_eq!(p20["kind"], "skills");
    assert_eq!(p20["spec"]["agent_id"], "worker-b");

    // Conversation pane (p7) sets/clears thread_id while preserving node_id, and split inherits
    // both.
    let ev_th = pane_select(addr, json!({"pane": "p7", "thread_id": "thread-9"})).await;
    let w1_th = serde_json::to_string(&ev_th["state"]["sessions"][0]["windows"][1]).unwrap();
    assert!(w1_th.contains("\"thread_id\":\"thread-9\""));
    assert!(w1_th.contains("\"node_id\":\"task-2\""));

    let ev_clr = pane_select(addr, json!({"pane": "p7", "thread_id": null})).await;
    let w1_clr = serde_json::to_string(&ev_clr["state"]["sessions"][0]["windows"][1]).unwrap();
    assert!(!w1_clr.contains("\"thread_id\":\"thread-9\""));

    let sp_conv_val = tmux_cmd(addr, "split-window -h -t p7 -k conversation").await;
    let p21 = find_pane(&sp_conv_val["state"]["sessions"][0]["windows"][1]["root"], "p21")
        .expect("p21 split pane missing from windows[1]");
    assert_eq!(p21["kind"], "conversation");
    assert_eq!(p21["spec"]["node_id"], "task-2");

    fx.srv.shutdown().await;
}

#[tokio::test]
async fn edge_and_node_tags_ui_controls_and_click_isolation() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("edge_tags_cdp.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    put_task(&store, &human, "task-1", "First tagged task", "open");
    put_task(&store, &human, "task-2", "Second task", "open");

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let body_py = r#"
# Switch to w4 (Project Work: outstanding nodes + node-detail).
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'select-window', target: 'w4'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ nodesTagsBar: document.querySelectorAll('[data-pane-kind=\"nodes\"] [data-tags-bar]').length, detailTags: document.querySelectorAll('[data-pane-kind=\"node-detail\"] [data-node-tags]').length, detailEdges: document.querySelectorAll('[data-pane-kind=\"node-detail\"] [data-node-edges]').length }))()",
        "returnByValue": True,
    })
    ev0 = r["result"]["value"]
    if ev0["nodesTagsBar"] >= 1 and ev0["detailTags"] >= 1 and ev0["detailEdges"] >= 1:
        break
    await asyncio.sleep(0.15)
assert ev0["nodesTagsBar"] >= 1 and ev0["detailTags"] >= 1 and ev0["detailEdges"] >= 1, f"Empty tag/edge UI missing on 0-tag store: {ev0}"

# Split an Edges pane in w4 and verify Edge tags bar + inline + Edge form appear even with 0 edges/tags.
await call("Runtime.evaluate", {"expression": "window.TMUX_RUN_CMD({cmd: 'split-window', target: 'p9', dir: 'horizontal', ratio: 0.5, pane_kind: 'edges', pane_title: 'Edges'})", "awaitPromise": True, "returnByValue": True})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ edgeBar: document.querySelectorAll('[data-widget=\"edges\"] [data-edge-tags-bar]').length, edgeForm: document.querySelectorAll('[data-widget=\"edges\"] [data-edge-create-form]').length }))()",
        "returnByValue": True,
    })
    ef = r["result"]["value"]
    if ef["edgeBar"] >= 1 and ef["edgeForm"] >= 1:
        break
    await asyncio.sleep(0.15)
assert ef["edgeBar"] >= 1 and ef["edgeForm"] >= 1, f"Empty edges tag/create controls missing: {ef}"

# Create an edge with type tag 'depends_on' via + Edge form in W['edges'].
await call("Runtime.evaluate", {
    "expression": "(() => { const f = document.querySelector('[data-widget=\"edges\"] [data-edge-create-form]'); f.querySelector('[name=\"src\"]').value = 'task-1'; f.querySelector('[name=\"dst\"]').value = 'node:task-2'; f.querySelector('[name=\"tags\"]').value = 'depends_on'; f.requestSubmit(); })()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ rows: document.querySelectorAll('[data-widget=\"edges\"] .w-edge-row').length, edgeTxt: document.querySelector('[data-widget=\"edges\"] .w-edge-row')?.innerText || '' }))()",
        "returnByValue": True,
    })
    er = r["result"]["value"]
    if er["rows"] >= 1 and "depends_on" in er["edgeTxt"]:
        break
    await asyncio.sleep(0.15)
assert er["rows"] >= 1 and "depends_on" in er["edgeTxt"], f"Inline + Edge did not render typed edge: {er}"

# Clicking + tag and submitting inline input on .w-edge-row MUST NOT push nav history.
trail_before = (await call("Runtime.evaluate", {
    "expression": "window.IMP_NAV?.trail().length || 0",
    "returnByValue": True,
}))["result"]["value"]
await call("Runtime.evaluate", {
    "expression": "document.querySelector('[data-widget=\"edges\"] .w-edge-row [data-edge-add-tag]')?.click()",
    "returnByValue": True,
})
await call("Runtime.evaluate", {
    "expression": "(() => { const inp = document.querySelector('[data-widget=\"edges\"] .w-edge-row [data-edge-tag-input]'); inp.value = 'blocking'; inp.closest('form').requestSubmit(); })()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "(() => ({ txt: document.querySelector('[data-widget=\"edges\"] .w-edge-row')?.innerText || '', trailLen: window.IMP_NAV?.trail().length || 0 }))()",
        "returnByValue": True,
    })
    et2 = r["result"]["value"]
    if "blocking" in et2["txt"]:
        break
    await asyncio.sleep(0.15)
assert "blocking" in et2["txt"], f"Inline + tag on edge row failed: {et2}"
assert et2["trailLen"] == trail_before, f"Clicking + tag on edge row leaked to row.onclick navigation: {et2} (before={trail_before})"

# Select task-1 in w4's node-detail pane and verify [data-node-edges="task-1"] shows connected edge + edge-type tags.
await call("Runtime.evaluate", {
    "expression": "window.TMUX_RUN_CMD({cmd: 'select-pane', target: 'p10'})",
    "awaitPromise": True,
    "returnByValue": True,
})
await call("Runtime.evaluate", {
    "expression": "Array.from(document.querySelectorAll('[data-pane-kind=\"nodes\"] imp-row')).find(el => el.dataset.nodeId === 'task-1' || el.querySelector('.imp-row-title')?.textContent?.trim() === 'task-1')?.click()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "document.querySelector('[data-pane-kind=\"node-detail\"] [data-node-edges=\"task-1\"]')?.innerText || ''",
        "returnByValue": True,
    })
    ne_txt = r["result"]["value"]
    if "task-2" in ne_txt and "depends_on" in ne_txt and "blocking" in ne_txt:
        break
    await asyncio.sleep(0.15)
assert "task-2" in ne_txt and "depends_on" in ne_txt and "blocking" in ne_txt, f"node-detail missing connected edge/tags: {ne_txt}"

# Also verify task-1 displays human title 'First tagged task' before its node ID, inserts .imp-row-sub under .imp-row-surface (never .imp-row-trigger), and untitled nodes drop duplicate .imp-row-sub.
await call("Runtime.evaluate", {
    "expression": """(async () => {
        const r = Array.from(document.querySelectorAll('[data-pane-kind="nodes"] imp-row')).find(el => el.dataset.nodeId === 'task-1');
        r?.querySelector('.imp-row-sub')?.remove();
        if (r) delete r.dataset.impHumanized;
        await window.IMP.api('/api/node', { body: { id: 'untitled-node-1', kind: 'task', body: { status: 'open' } } });
        await window.IMP.refresh();
    })()""",
    "awaitPromise": True,
})
for _ in range(25):
    nd_meta = await call("Runtime.evaluate", {
        "expression": """(() => {
            const rows = Array.from(document.querySelectorAll('[data-pane-kind="nodes"] imp-row'));
            const r1 = rows.find(el => el.dataset.nodeId === 'task-1');
            const r2 = rows.find(el => el.dataset.nodeId === 'untitled-node-1');
            const sub1 = r1?.querySelector('.imp-row-sub');
            return {
                t1: r1 ? { title: r1.querySelector('.imp-row-title')?.textContent?.trim() || '', sub: sub1?.textContent?.trim() || '', inSurface: Boolean(sub1?.parentElement?.classList.contains('imp-row-surface')), inTrigger: Boolean(sub1?.closest('.imp-row-trigger')) } : null,
                u1: r2 ? { title: r2.querySelector('.imp-row-title')?.textContent?.trim() || '', hasSub: Boolean(r2.querySelector('.imp-row-sub')) } : null,
            };
        })()""",
        "returnByValue": True,
    })
    v = nd_meta["result"]["value"]
    if v["t1"] and v["t1"]["sub"] == "task-1" and v["u1"]:
        break
    await asyncio.sleep(0.1)
assert nd_meta["result"]["value"] == {
    "t1": {"title": "First tagged task", "sub": "task-1", "inSurface": True, "inTrigger": False},
    "u1": {"title": "untitled-node-1", "hasSub": False},
}, nd_meta

# Tag task-1 as 'ui' in W['node-detail'] and verify W['nodes'] (outstanding) tag filter hides task-2!
await call("Runtime.evaluate", {
    "expression": "(() => { const f = document.querySelector('[data-pane-kind=\"node-detail\"] [data-node-tags-form=\"task-1\"]'); f.querySelector('input').value = 'ui'; f.requestSubmit(); })()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "Array.from(document.querySelectorAll('[data-pane-kind=\"nodes\"] [data-tags-bar] .imp-pill')).some(p => (p.textContent || '').includes('ui'))",
        "returnByValue": True,
    })
    if r["result"]["value"]:
        break
    await asyncio.sleep(0.15)
await call("Runtime.evaluate", {
    "expression": "(() => { const pill = Array.from(document.querySelectorAll('[data-pane-kind=\"nodes\"] [data-tags-bar] .imp-pill')).find(p => (p.textContent || '').includes('ui')); pill?.querySelector('button, span')?.click(); })()",
    "returnByValue": True,
})
for _ in range(25):
    r = await call("Runtime.evaluate", {
        "expression": "Array.from(document.querySelectorAll('[data-pane-kind=\"nodes\"] imp-row')).filter(el => el.style.display !== 'none').map(el => el.dataset.nodeId || el.querySelector('.imp-row-title')?.textContent?.trim())",
        "returnByValue": True,
    })
    vis = r["result"]["value"]
    if vis == ["task-1"]:
        break
    await asyncio.sleep(0.15)
assert vis == ["task-1"], f"outstanding scope W['nodes'] tag filter did not hide untagged task-2: {vis}"
"#;
    let _ = run_chrome_cdp(addr, body_py).await;
    srv.shutdown().await;
}

#[tokio::test]
async fn node_detail_renders_dependency_readiness_blocked_and_ready() {
    let dir = tempdir().unwrap();
    let db = dir.path().join("deps_readiness_cdp.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    put_task(&store, &human, "dep-a", "Build schema", "todo");
    put_task(&store, &human, "dep-b", "Wire watcher", "in_progress");
    put_task(&store, &human, "task-join", "Ship release", "blocked");
    store
        .edge_put_kind(&human, "task-join", &Handle::Node("dep-a".into()), EDGE_KIND_DEPENDS_ON)
        .unwrap();
    store
        .edge_put_kind(&human, "dep-b", &Handle::Node("task-join".into()), EDGE_KIND_BLOCKS)
        .unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let body_py = r#"
async def inspect_deps(node_id):
    await call("Runtime.evaluate", {"expression": "window.IMP.closePopup()", "awaitPromise": True})
    await call("Runtime.evaluate", {
        "expression": f"window.IMP.popup('node-detail', 'Inspect {node_id}', {{ node_id: '{node_id}' }})",
        "awaitPromise": True,
        "returnByValue": True,
    })
    for _ in range(25):
        r = await call("Runtime.evaluate", {
            "expression": f"""(() => {{
                const pop = document.querySelector('#floatingLayer .w-popup-body');
                if (!pop || !pop.querySelector('[data-node-status-controls="{node_id}"]')) return null;
                window.TMUX_RERENDER?.();
                const secs = pop.querySelectorAll('[data-node-deps="{node_id}"]');
                const sec = secs[0] || null;
                return {{
                    count: secs.length,
                    readiness: sec?.getAttribute('data-node-readiness') || '',
                    text: sec?.innerText || '',
                    rows: sec ? sec.querySelectorAll('imp-row').length : 0,
                }};
            }})()""",
            "returnByValue": True,
        })
        v = r.get("result", {}).get("value")
        if v is not None:
            return v
        await asyncio.sleep(0.1)
    raise AssertionError(f"popup missing for {node_id}: last={r}")

# 1. Node without incoming dependency edges omits the Dependencies section entirely.
leaf = await inspect_deps("dep-a")
assert leaf["count"] == 0, f"expected 0 dep sections on leaf node, got {leaf}"

# 2. Both blockers unresolved (`depends_on` + `blocks`) -> single `Blocked (2/2)` section.
s0 = await inspect_deps("task-join")
assert s0["count"] == 1 and s0["readiness"] == "blocked" and s0["rows"] == 2, s0
assert "Blocked (2/2)" in s0["text"] and "Build schema" in s0["text"] and "Wire watcher" in s0["text"], s0

# 3. Partial completion (`dep-a` -> `done`) -> `Blocked (1/2)`.
await call("Runtime.evaluate", {
    "expression": "(async () => { await window.IMP.api('/api/node', { body: { id: 'dep-a', kind: 'task', body: { title: 'Build schema', status: 'done' } } }); await window.IMP.refresh(); })()",
    "awaitPromise": True,
})
s1 = await inspect_deps("task-join")
assert s1["count"] == 1 and s1["readiness"] == "blocked" and "Blocked (1/2)" in s1["text"], s1

# 4. Final blocker (`dep-b` -> `done`) -> `Ready` (with zero duplicate sections across rerenders).
await call("Runtime.evaluate", {
    "expression": "(async () => { await window.IMP.api('/api/node', { body: { id: 'dep-b', kind: 'task', body: { title: 'Wire watcher', status: 'done' } } }); await window.IMP.refresh(); })()",
    "awaitPromise": True,
})
s2 = await inspect_deps("task-join")
assert s2["count"] == 1 and s2["readiness"] == "ready" and "Ready" in s2["text"] and "Blocked (" not in s2["text"], s2
await call("Runtime.evaluate", {"expression": "window.IMP.closePopup()", "awaitPromise": True})
"#;
    let _ = run_chrome_cdp(addr, body_py).await;
    srv.shutdown().await;
}
