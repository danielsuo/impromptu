//! Regression tests for `Project Work` (`project_work`) action icons, narrow/tablet
//! subpane headers, composite internal node ID stripping, `Similar nodes` formatting
//! and navigation, and inline Markdown bold/code pairing.

use crate::impromptu_ui_common;
use agent_test_common::http::raw_http;
use impromptu_store::{NodePutReq, Store};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn seed_project_work_store(store: &Store) {
    let human = impromptu_store::human_caller();
    impromptu_ui_common::upsert_test_agent(store, "worker-a", "fast/m1", Some("task-42"));
    let put = |id: &str, tags: &[&str], body: serde_json::Value| {
        store
            .node_put(
                &human,
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|t| (*t).to_string()).collect(),
                    body,
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let overlap = &[
        "task", "ui", "layout", "scope:ui", "has-attachments", "status:resolved",
        "node-1797284579696-18",
    ];
    // Seed feedback first so it would be `list[0]` if fallback failed to exclude feedback.
    put(
        "node-1797379870585-97",
        &["feedback", "has-attachments", "status:resolved", "ui", "layout", "scope:ui", "node-1797284579696-18"],
        json!({
            "title": "[REGRESSION][P1][agentic-visual-audit] layout issue on agents (mobile)",
            "status": "resolved",
            "body": "Visual layout violation on agents (mobile)."
        }),
    );
    put(
        "task-fb-node-1797201730642-1",
        overlap,
        json!({
            "title": "What is fair share limit vs trigger limit? This is really confusing",
            "status": "blocked",
            "description": "What is fair share limit vs trigger limit? This is really confusing\n\nAttachments:\n- screenshot.png (image/png, /api/blobs/0123456789abcdef)"
        }),
    );
    put(
        "task-fb-node-1797195994251-1",
        overlap,
        json!({"title": "Clarify quota slot labels", "status": "in_progress", "description": "Clarify quota slot labels"}),
    );
    put("node-1797381062383-7", overlap, json!({"status": "open"}));
    put(
        "state:human:owner:cursor",
        &["state", "task", "ui", "layout", "scope:ui", "has-attachments", "status:resolved"],
        json!({"cursor": 42}),
    );
    // Internal state node with a machine ID (not `state:`-prefixed) to exercise server `tags`.
    put(
        "node-1797381069999-9",
        &["state", "task", "ui", "layout", "scope:ui", "has-attachments", "status:resolved"],
        json!({"cursor": 99}),
    );
    for (id, tags, title, status) in [
        ("node-1797415848450-55", &["task", "project_work"][..], "Fix project work card formatting", "open"),
        ("fb-node-1797284579696-18", &["task", "project_work"][..], "Collapse standalone binaries", "open"),
        ("art-node-1797415848442-54", &["task", "artifact"][..], "Audit proof snapshot", "open"),
        ("post-1797415848442-9", &["task", "note"][..], "Follow-up summary note", "open"),
        (
            "task-fb-node-1797284670190-20",
            &["node-1797284670190-20", "task"][..],
            "[Architecture] Addendum to binary collapse (node-1797284579696-18): extend CLI",
            "open",
        ),
        ("task-42", &["task", "sim-probe"][..], "Short ID task card", "in_review"),
        ("goal-42", &["task", "goal", "sim-empty-probe"][..], "Short ID goal card", "open"),
        ("kn-000123", &["task", "knowledge"][..], "Short ID knowledge card", "open"),
    ] {
        put(id, tags, json!({"title": title, "status": status, "description": title}));
    }
    put(
        "post-108855",
        &["post"],
        json!({"text": "Audit checklist registered in checks.json for verification.", "status": "open"}),
    );
    put(
        "msg-md-code-star",
        &["message"],
        json!({
            "author": "agent:lead",
            "body": "4. **Inproc worker `cwd` & inherited `IMP_*` env:** `run_shell_command` inherited `IMP_STATE_DIR`, so unset `IMP_*` for isolated reruns.",
            "to": ["role:reviewer"]
        }),
    );
}

#[tokio::test]
async fn project_work_assets_and_similar_tags_contract() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    seed_project_work_store(&store);
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    for path in [
        "/components/format.js",
        "/components/post_markdown.js",
        "/widgets/bar/shared.js",
        "/widgets/bar/decorators.js",
        "/widgets/impromptu/styles.js",
        "/widgets/impromptu/nodes_views.js",
        "/widgets/store/tags_widget.js",
    ] {
        let resp = raw_http(addr, "GET", path, &[], None).await;
        assert_eq!(resp.status, 200, "GET {path} failed");
        let body = resp.body();
        assert!(!body.contains("window.__IMP_"), "{path} must not read window.__IMP_*");
        assert!(!body.contains("!important"), "{path} must not contain !important");
        assert!(!body.contains('\u{25eb}'), "{path} must not contain Unicode split-box glyph");
    }

    let shared = raw_http(addr, "GET", "/widgets/bar/shared.js", &[], None).await;
    assert!(shared.body().contains("createIcon('chat'"), "bar/shared.js should render chat SVG");
    let decs = raw_http(addr, "GET", "/widgets/bar/decorators.js", &[], None).await;
    assert!(decs.body().contains("'Thread', 'chat'"), "Thread button should use chat icon kind");
    let styles = raw_http(addr, "GET", "/widgets/impromptu/styles.js", &[], None).await;
    assert!(
        styles.body().contains("data-pane-kind=\"nodes\"") && styles.body().contains("max-width: 425px"),
        "impromptu/styles.js should compact narrow project_work pane headers"
    );
    let tags = raw_http(addr, "GET", "/widgets/store/tags_widget.js", &[], None).await;
    assert!(
        tags.body().contains("resolveSimilarNodeDisplay") && tags.body().contains("data-similar-node-id"),
        "tags_widget.js should format similar nodes with data-similar-node-id"
    );
    let sim = raw_http(addr, "GET", "/api/tags/similar?node_id=task-fb-node-1797201730642-1", &[], None).await;
    assert_eq!(sim.status, 200);
    let sim_json: serde_json::Value = serde_json::from_str(sim.body()).unwrap();
    let state_hit = sim_json["similar_nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["node_id"] == "node-1797381069999-9")
        .expect("expected overlapping state node in raw similarity response");
    assert!(
        state_hit["tags"].as_array().is_some_and(|ts| ts.iter().any(|t| t == "state")),
        "expected /api/tags/similar to attach node tags without altering scoring: {state_hit}"
    );
    srv.shutdown().await;
}

#[test]
fn project_work_id_and_similar_formatters_node_unit() {
    let explicit_node = std::env::var("NODE_BIN").ok().filter(|v| !v.trim().is_empty());
    let node_bin = explicit_node.clone().unwrap_or_else(|| "node".into());
    if Command::new(&node_bin).arg("--version").output().is_err() {
        assert!(explicit_node.is_none(), "explicit NODE_BIN={node_bin} failed to execute");
        return;
    }
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let format_path = manifest_dir.join("components/dist/format.js");
    let tags_path = manifest_dir.join("widgets/store/dist/tags_widget.js");
    if !format_path.is_file() || !tags_path.is_file() {
        return;
    }
    let format_url = format!("file://{}", format_path.display());
    let tags_url = format!("file://{}", tags_path.display());
    let js = format!(
        r#"
import assert from 'node:assert/strict';
import {{ register }} from 'node:module';
import {{ stripRawNodeId, deriveNodeHeadline, deriveNodeSubtitle }} from '{format_url}';

for (const id of [
  'node-1797415848450-55', 'task-fb-node-1797201730642-1', 'fb-node-1797284579696-18',
  'art-node-1797415848442-54', 'post-1797415848442-9', 'review-node-1797415848442-3',
  'task-fb-1797201730642-1', 'task-fb-node-1797201730642-1-deadbeef',
  'w-task-fb-node-1797201730642-1-a3', 'art-deadbeef',
  'aux://art-node-1797415848442-54', 'node:node-1797415848450-55',
]) {{
  assert.equal(stripRawNodeId(id), '', `stripRawNodeId(${{id}})`);
  assert.equal(deriveNodeSubtitle({{ id, body: {{ title: 'Same', description: 'Same\n\nAttachments:\n- a.png' }} }}, 'Same'), '', id);
  assert.equal(deriveNodeHeadline({{ id, tags: ['task'], body: {{}} }}), 'Task', id);
}}
for (const id of ['task-42', 'task-123', 'goal-42', 'kn-000123', 'post-108855', 'art-demo-report']) {{
  assert.equal(stripRawNodeId(id), id);
  assert.equal(deriveNodeSubtitle({{ id, body: {{ title: 'Same', description: 'Same' }} }}, 'Same'), id);
}}
assert.equal(stripRawNodeId('[Architecture] Addendum to binary collapse (node-1797284579696-18): extend'), '[Architecture] Addendum to binary collapse: extend');
assert.equal(stripRawNodeId('Fix render() crash'), 'Fix render() crash');
assert.equal(stripRawNodeId('See `task-fb-node-1797201730642-1` now'), 'See now');
assert.equal(stripRawNodeId('a · node-1797415848450-55 · fb-node-1797284579696-18 · b'), 'a · b');
assert.equal(stripRawNodeId(' · task-fb-node-1797201730642-1 · '), '');
assert.equal(stripRawNodeId('task-fb-node-1797201730642-1 - Fix bug'), 'Fix bug');
assert.equal(stripRawNodeId('Fix bug - fb-node-1797284579696-18'), 'Fix bug');
assert.equal(stripRawNodeId('task-fb-node-1797201730642-1: Fix bug'), 'Fix bug');
assert.equal(stripRawNodeId('Owner directive:'), 'Owner directive:');
assert.equal(stripRawNodeId('Keep (task-42) intact'), 'Keep (task-42) intact');
assert.equal(deriveNodeSubtitle({{ id: 'task-fb-node-1797284670190-20', body: {{ title: 'Addendum (node-1797284579696-18)', description: 'Addendum (node-1797284579696-18)' }} }}, 'Addendum'), '');
const longSub = deriveNodeSubtitle({{ id: 'task-99', body: {{ title: 'T', description: 'x'.repeat(88) + ' task-fb-node-1797201730642-1 end' }} }}, 'T');
assert.ok(!longSub.includes('task-fb') && !longSub.includes('node-'), longSub);

const shimUrl = 'data:text/javascript,' + encodeURIComponent(`
  export {{ stripRawNodeId, deferHiddenPaneRender, isPaneBodyVisible }} from '{format_url}';
  const noop = () => ({{}});
  export const createBadge = noop, createButton = noop, createItemRow = noop, createStateCard = noop, createToolbar = noop;
`);
register('data:text/javascript,' + encodeURIComponent(`
  export async function resolve(s, c, next) {{
    return s === '@imp/components' ? {{ url: ${{JSON.stringify(shimUrl)}}, shortCircuit: true }} : next(s, c);
  }}
`));
const {{ resolveSimilarNodeDisplay: resolve }} = await import('{tags_url}');
assert.equal(typeof resolve, 'function');

const reg = resolve({{
  node_id: 'node-1797379870585-97',
  title: '[REGRESSION][P1][agentic-visual-audit] layout issue on agents (mobile)',
  score: 1.0,
  shared_tags: ['feedback', 'has-attachments', 'status:resolved', 'node-1797284579696-18', 'ephemeral_for:task-fb-node-1797201730642-1'],
}}, null, ['feedback']);
assert.equal(reg.label, 'Layout issue on agents (mobile)');
assert.deepEqual(reg.sharedTags, ['feedback', 'has-attachments', 'status:resolved']);
assert.equal(reg.badgeText, '100% (feedback, has-attachments +1)');

const uiCard = resolve({{ node_id: 'node-1797381062916-16', title: '[UI][P1] impromptu: 2 deduplicated findings', score: 0.778, shared_tags: ['task', 'ui'] }}, null, []);
assert.equal(uiCard.label, 'Impromptu: 2 deduplicated findings');
assert.equal(uiCard.badgeText, '78% (task, ui)');

assert.equal(resolve({{ node_id: 'node-1797381062383-7', title: 'node-1797381062383-7', score: 0.6, shared_tags: ['note'] }}, {{ id: 'node-1797381062383-7', tags: ['note'], body: {{ text: 'Check quota threshold' }} }}, []).label, 'Check quota threshold');
assert.equal(resolve({{ node_id: 'task-fb-node-1797201730642-1', title: 'task-fb-node-1797201730642-1', score: 0.5, shared_tags: ['task'] }}, null, []).label, 'Feedback task');
assert.equal(resolve({{ node_id: 'node-1797381062383-7', title: 'node-1797381062383-7', score: 0.5, shared_tags: ['task'] }}, null, []).label, 'Untitled task');
assert.equal(resolve({{ node_id: 'node-1797999999999-88', title: '', score: 0.5, shared_tags: ['ui'] }}, null, []).label, 'Related item');
assert.equal(resolve({{ node_id: 'node-1797999999999-87', title: '', score: 0.5, shared_tags: ['ui'], tags: ['feedback', 'ui'] }}, null, []).label, 'Feedback item');
assert.equal(resolve({{ node_id: 'art-node-1797415848442-54', title: '', score: 0.5, shared_tags: ['ui'] }}, null, []).label, 'Untitled artifact');
assert.equal(resolve({{ node_id: 'post-1797415848442-9', title: '', score: 0.5, shared_tags: ['ui'] }}, null, []).label, 'Untitled post');
assert.equal(resolve({{ node_id: 'task-42', title: 'task-42', score: 0.5, shared_tags: ['task'] }}, null, []).label, 'task-42');
assert.equal(resolve({{ node_id: 'state:human:owner:cursor', title: 'x', score: 1, shared_tags: ['task'] }}, null, []), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-1', title: 'x', score: 1, shared_tags: ['task'] }}, null, ['state']), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-5', title: 'x', score: 1, shared_tags: ['task'], tags: ['state', 'task'] }}, null, []), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-2', title: 'x', score: 1, shared_tags: ['blob_ref'] }}, null, []), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-3', title: 'x', score: 1, shared_tags: ['task'] }}, {{ id: 'node-1797999999999-3', deleted: true }}, []), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-4', title: '', score: 0.5, shared_tags: [] }}, null, []), null);
assert.equal(resolve({{ node_id: 'node-1797999999999-6', title: '[REGRESSION][P1] - layout issue', score: 0.8, shared_tags: ['feedback'] }}, null, []).label, 'Layout issue');
assert.equal(resolve({{ node_id: 'node-1797999999999-7', title: '[audit-key:vision:layout|project_work|tablet] clipped header', score: 0.8, shared_tags: ['task'] }}, null, []).label, 'Clipped header');
assert.equal(resolve({{ node_id: 'node-1797999999999-8', title: '[REGRESSION][P1]', score: 0.8, shared_tags: ['feedback'] }}, null, []).label, 'Feedback item');
"#
    );
    let out = Command::new(&node_bin).args(["--input-type=module", "-e", &js]).output().expect("run node");
    assert!(
        out.status.success(),
        "node unit test failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn project_work_icons_headers_ids_and_similar_nodes_cdp() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    seed_project_work_store(&store);
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let ran = impromptu_ui_common::run_chrome_cdp(
        addr,
        r##"
import re

async def ev(expr):
    r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
    assert "exceptionDetails" not in r, r
    return r["result"].get("value")

async def wait_for(expr, label, tries=60, delay=0.08):
    last = None
    for _ in range(tries):
        last = await ev(expr)
        if last:
            return last
        await asyncio.sleep(delay)
    raise AssertionError(f"timed out waiting for {label}: last={last}")

await wait_for("Boolean(window.IMP?.state?.()?.nodes?.length >= 10 && document.querySelectorAll('.w-win-tab').length >= 3)", "initial boot")
await ev("""(() => {
    const btn = Array.from(document.querySelectorAll('.w-win-tab')).find(el => (el.textContent || '').includes('Project Work'));
    if (btn) btn.click(); else window.TMUX_RUN_CMD({ cmd: 'select-window', target: 'Project Work' });
})()""")
await wait_for("""Boolean(
    document.querySelectorAll('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id]').length >= 12 &&
    document.querySelector('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id="task-fb-node-1797201730642-1"]') &&
    document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-action="open-thread-pane"]') &&
    document.querySelector('#stage .pane[data-pane-kind="conversation"] .w-conv-msg-body')
)""", "Project Work panes mounted and chunk-hydrated")

# 0. Browser ESM check for formatters + post_markdown + appendInlineMarkdown.
esm_unit = await ev(r"""(async () => {
    const fmt = await import('/components/format.js');
    const md = await import('/components/post_markdown.js');
    const mdEl = md.renderPostMarkdown('4. **Inproc worker `cwd` & inherited `IMP_*` env:** `run_shell_command` and unset `IMP_*` now.');
    const inlineHost = document.createElement('div');
    fmt.appendInlineMarkdown(inlineHost, '**Check `ui/**` and `IMP_*`:** ok');
    return {
        fbSub: fmt.stripRawNodeId(fmt.deriveNodeSubtitle({ id: 'task-fb-node-1797201730642-1', body: { title: 'T', description: 'T' } }, 'T')),
        postSub: fmt.deriveNodeSubtitle({ id: 'post-1797415848442-9', body: { title: 'T', description: 'T' } }, 'T'),
        shortSub: fmt.deriveNodeSubtitle({ id: 'task-42', body: { title: 'T', description: 'T' } }, 'T'),
        parens: fmt.stripRawNodeId('Addendum (node-1797284579696-18): ok'),
        mdStrong: mdEl.querySelector('strong')?.textContent || '',
        mdCodes: Array.from(mdEl.querySelectorAll('code')).map(c => c.textContent),
        mdText: mdEl.textContent || '',
        inlineStrong: inlineHost.querySelector('strong')?.textContent || '',
        inlineCodes: Array.from(inlineHost.querySelectorAll('code')).map(c => c.textContent),
    };
})()""")
assert esm_unit["fbSub"] == "" and esm_unit["postSub"] == "" and esm_unit["shortSub"] == "task-42", esm_unit
assert esm_unit["parens"] == "Addendum: ok", esm_unit
assert esm_unit["mdStrong"] == "Inproc worker cwd & inherited IMP_* env:", esm_unit
assert esm_unit["mdCodes"] == ["cwd", "IMP_*", "run_shell_command", "IMP_*"], esm_unit
assert "`" not in esm_unit["mdText"] and "**" not in esm_unit["mdText"], esm_unit
assert esm_unit["inlineStrong"] == "Check ui/** and IMP_*:" and esm_unit["inlineCodes"] == ["ui/**", "IMP_*"], esm_unit

# 1. Task cards: zero stray composite ID fragments, short IDs preserved, canonical data-node-id intact.
cards = await ev("""Array.from(document.querySelectorAll('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id]')).map(r => ({
    id: r.dataset.nodeId,
    title: (r.querySelector('.imp-row-title')?.textContent || '').trim(),
    sub: (r.querySelector('.imp-row-sub')?.textContent || '').trim(),
    text: (r.innerText || '').trim(),
}))""")
by_id = {c["id"]: c for c in cards}
machine_ids = ("task-fb-node-1797201730642-1", "node-1797415848450-55", "fb-node-1797284579696-18", "art-node-1797415848442-54", "post-1797415848442-9", "task-fb-node-1797284670190-20")
short_ids = ("task-42", "goal-42", "kn-000123")
for req_id in machine_ids + short_ids:
    assert req_id in by_id, f"missing card {req_id} in {list(by_id)}"
bad_id_re = re.compile(r"(task-fb-|(?<![A-Za-z0-9])fb-|(?<![A-Za-z0-9])art-|(?<![A-Za-z0-9])review-|node-\d+|post-\d{8,}|#\u2026|#\.\.\.|\(\s*\))")
for c in cards:
    assert not bad_id_re.search(c["text"]), f"leaked internal ID/fragment on card {c}"
    assert not c["sub"].startswith(("·", "-")) and not c["sub"].endswith(("·", "-")) and "· ·" not in c["text"], f"orphan separator: {c}"
for machine_id in machine_ids:
    assert by_id[machine_id]["sub"] == "", f"expected empty subtitle for {machine_id}: {by_id[machine_id]}"
assert by_id["task-fb-node-1797284670190-20"]["title"] == "[Architecture] Addendum to binary collapse: extend CLI", by_id["task-fb-node-1797284670190-20"]
for sid in short_ids:
    assert by_id[sid]["sub"] == sid, f"expected clean short ID subtitle {sid}: {by_id[sid]}"

# 2. Conversations pane renders bold + inline code containing `*` cleanly.
conv_md = await wait_for("""(() => {
    const body = document.querySelector('#stage .pane[data-pane-kind="conversation"] .w-conv-msg-body');
    if (!body || !body.querySelector('code')) return null;
    return { text: body.innerText || '', strong: body.querySelector('strong')?.textContent || '' };
})()""", "conversation rich markdown")
assert conv_md["strong"] == "Inproc worker cwd & inherited IMP_* env:" and "`" not in conv_md["text"] and "**" not in conv_md["text"], conv_md

# 3. Card selection preserves canonical node.id and hydrates clean Similar nodes.
await ev("""document.querySelector('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id="task-fb-node-1797201730642-1"]').click()""")
await wait_for("""(() => {
    const cid = document.querySelector('#stage .pane[data-pane-kind="node-detail"] .w-copy-id-btn')?.textContent?.trim();
    const sim = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-sim-node="task-fb-node-1797201730642-1"] [data-similar-box="1"]');
    return cid === 'task-fb-node-1797201730642-1' && Boolean(sim);
})()""", "primary task selected + similar box")

async def check_similar_box(label):
    sim = await ev("""(() => {
        const box = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-similar-box="1"]');
        if (!box) return null;
        const br = box.getBoundingClientRect();
        const links = Array.from(box.querySelectorAll('button[data-similar-node-id]')).map(b => ({
            id: b.dataset.similarNodeId, text: (b.textContent || '').trim(), right: b.getBoundingClientRect().right,
        }));
        const badges = Array.from(box.querySelectorAll('imp-badge, .imp-badge')).map(b => ({
            text: (b.textContent || '').trim(), right: b.getBoundingClientRect().right,
        }));
        return { text: box.innerText || '', sw: box.scrollWidth, cw: box.clientWidth, boxRight: br.right, links, badges };
    })()""")
    assert sim and sim["links"], f"{label}: missing similar box links: {sim}"
    assert not bad_id_re.search(sim["text"]), f"{label}: leaked raw ID in similar box: {sim}"
    for tok in ("[REGRESSION]", "[P1]", "[agentic-visual-audit]", "state:human:owner:cursor"):
        assert tok not in sim["text"], f"{label}: leaked {tok}: {sim}"
    ids = {l["id"]: l["text"] for l in sim["links"]}
    assert "state:human:owner:cursor" not in ids and "node-1797381069999-9" not in ids, f"{label}: state node leaked: {ids}"
    assert ids.get("task-fb-node-1797195994251-1") == "Clarify quota slot labels", f"{label}: {ids}"
    assert ids.get("node-1797379870585-97") == "Layout issue on agents (mobile)", f"{label}: {ids}"
    assert ids.get("node-1797381062383-7") == "Untitled task", f"{label}: {ids}"
    assert sim["sw"] <= sim["cw"] + 1, f"{label}: similar box overflow: {sim}"
    for it in sim["links"] + sim["badges"]:
        assert it["right"] <= sim["boxRight"] + 1.5, f"{label}: clipped past similar box: {it} vs {sim['boxRight']}"

bad_glyph = re.compile(r"[\[\]\u25a0-\u25ff\u2600-\u27bf\u2b00-\u2bff\ufffd]")
async def check_icons_and_headers(label, expect_all_inline=False, check_touch_h=False, expect_detail=True, expect_nodes=True):
    snap = await ev(r"""(() => {
        const iconCheck = (sel) => {
            const btn = document.querySelector(sel);
            if (!btn) return null;
            const r = btn.getBoundingClientRect();
            if (getComputedStyle(btn).display === 'none' || r.width === 0 || r.height === 0) return { hidden: true };
            const svg = btn.querySelector('svg');
            const sr = svg ? svg.getBoundingClientRect() : null;
            const pbr = btn.closest('.pane-body')?.getBoundingClientRect() || null;
            return {
                hidden: false, text: (btn.textContent || '').trim(), btnRight: r.right, bodyRight: pbr ? pbr.right : null,
                viewBox: svg?.getAttribute('viewBox') || '', wAttr: Number(svg?.getAttribute('width') || 0),
                hAttr: Number(svg?.getAttribute('height') || 0), stroke: svg?.getAttribute('stroke') || '',
                ariaHidden: svg?.getAttribute('aria-hidden') || '', sw: sr ? sr.width : 0, sh: sr ? sr.height : 0,
                paths: svg ? Array.from(svg.querySelectorAll('path')).map(p => p.getAttribute('d') || '') : [],
            };
        };
        const panes = Array.from(document.querySelectorAll('#stage .pane')).filter(p => {
            const r = p.getBoundingClientRect(); return r.width > 0 && r.height > 0;
        }).map(p => {
            const hdr = p.querySelector(':scope > .pane-hdr');
            const hdrVis = Boolean(hdr && getComputedStyle(hdr).display !== 'none' && hdr.getBoundingClientRect().height > 0);
            const title = hdr?.querySelector(':scope > .pane-title');
            const actions = hdr?.querySelector(':scope > .pane-hdr-actions');
            const col = hdr?.querySelector(':scope > .pane-collapse-btn');
            const tr = title?.getBoundingClientRect(), ar = actions?.getBoundingClientRect(), cr = col?.getBoundingClientRect(), hr = hdr?.getBoundingClientRect();
            const btns = actions ? Array.from(actions.querySelectorAll(':scope > button')) : [];
            const body = p.querySelector(':scope > .pane-body');
            return {
                kind: p.dataset.paneKind, paneW: Math.round(p.getBoundingClientRect().width), hdrVis,
                titleText: title ? title.textContent.trim() : '', titleSW: title ? title.scrollWidth : 0, titleCW: title ? title.clientWidth : 0,
                overlaps: Boolean(hdrVis && tr && ((ar && ar.width > 0 && tr.right > ar.left + 1) || (cr && cr.width > 0 && tr.right > cr.left + 1))),
                actionsClipped: Boolean(hdrVis && ar && hr && ar.right > hr.right + 1), colH: cr ? cr.height : 0,
                domActions: btns.length, visActions: btns.filter(b => getComputedStyle(b).display !== 'none' && b.getBoundingClientRect().width > 0).length,
                hasPaneMore: Boolean(hdr?.querySelector('[data-action="pane-more"]')),
                bodySW: body ? body.scrollWidth : 0, bodyCW: body ? body.clientWidth : 0,
            };
        });
        const sm = document.querySelector('#stage .pane-switcher [data-action="pane-switcher-more"]')?.getBoundingClientRect();
        return {
            docSW: document.documentElement.scrollWidth, docCW: document.documentElement.clientWidth,
            thread: iconCheck('#stage .pane[data-pane-kind="node-detail"] [data-action="open-thread-pane"]'),
            inspect: iconCheck('#stage .pane[data-pane-kind="node-detail"] [data-action="inspect-popup"]'),
            detailBtn: iconCheck('#stage .pane[data-pane-kind="nodes"] [data-action="open-detail-pane"]'),
            panes, switcherMoreVis: Boolean(sm && sm.width > 0 && sm.height > 0),
        };
    })()""")
    assert snap["docSW"] <= snap["docCW"] + 1, f"{label}: doc overflow {snap['docSW']} > {snap['docCW']}"
    for key, txt, req in (("thread", "Thread", expect_detail), ("inspect", "Inspect", expect_detail), ("detailBtn", "+ Detail", False)):
        ic = snap[key]
        if not ic or ic.get("hidden"):
            assert not req, f"{label}: missing {key}: {snap}"
            continue
        assert ic["text"] == txt and not bad_glyph.search(ic["text"]), f"{label}: bad {key} text: {ic}"
        assert ic["viewBox"] == "0 0 24 24" and ic["wAttr"] >= 12 and ic["hAttr"] >= 12 and ic["sw"] >= 10 and ic["sh"] >= 10, f"{label}: bad {key} svg: {ic}"
        assert ic["stroke"] == "currentColor" and ic["ariaHidden"] == "true" and ic["paths"], f"{label}: bad {key} attrs: {ic}"
        if ic["bodyRight"] is not None:
            assert ic["btnRight"] <= ic["bodyRight"] + 1.5, f"{label}: {key} clipped: {ic}"
        if key == "thread":
            assert any("l-4 4" in d for d in ic["paths"]), f"{label}: Thread must use chat bubble SVG: {ic}"
    kinds = {p["kind"] for p in snap["panes"]}
    assert (not expect_nodes or "nodes" in kinds) and (not expect_detail or "node-detail" in kinds), f"{label}: {kinds}"
    for p in snap["panes"]:
        assert not p["hasPaneMore"] and p["bodySW"] <= p["bodyCW"] + 1, f"{label}: pane overflow/more: {p}"
        if p["hdrVis"]:
            assert p["titleSW"] <= p["titleCW"] and not p["overlaps"] and not p["actionsClipped"], f"{label}: header clip/overlap: {p}"
            assert p["domActions"] >= 5 and (not expect_all_inline or p["visActions"] == p["domActions"]), f"{label}: actions: {p}"
            assert not (check_touch_h and 0 < p["colH"] < 30), f"{label}: collapse touch height: {p}"
    return snap

# 4. Responsive sweep: desktop, desktop_1280, tablet (1024 & 768 + forced 368/260px), mobile in dark & light.
for name, w, h, dpr, mobile, touch, all_inline in (
    ("desktop", 1440, 900, 1, False, False, True),
    ("desktop_1280", 1280, 800, 1, False, False, True),
    ("tablet_1024_fine", 1024, 768, 1, False, False, False),
    ("tablet_1024_touch", 1024, 768, 1, True, True, False),
    ("tablet_768", 768, 1024, 2, True, True, False),
):
    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": dpr, "mobile": mobile, "hasTouch": touch})
    await call("Emulation.setTouchEmulationEnabled", {"enabled": True, "maxTouchPoints": 5} if touch else {"enabled": False})
    await asyncio.sleep(0.2)
    for theme in ("dark", "light"):
        await ev(f"window.IMP.setTheme({json.dumps(theme)})")
        await asyncio.sleep(0.12)
        snap = await check_icons_and_headers(f"{name}/{theme}", expect_all_inline=all_inline, check_touch_h=touch)
        await check_similar_box(f"{name}/{theme}")
        if name == "tablet_768":
            assert snap["switcherMoreVis"], f"{name}/{theme}: pane-switcher-more missing"
            for fw in (450, 428, 368, 260):
                await ev(f"""(() => {{ const sc = document.querySelector('#stage .pane[data-pane-kind="nodes"]')?.closest('.split-child'); if (sc) {{ sc.style.setProperty('flex', '0 0 {fw}px', 'important'); sc.style.maxWidth = '{fw}px'; }} }})()""")
                await asyncio.sleep(0.08)
                await check_icons_and_headers(f"{name}_{fw}/{theme}", check_touch_h=True)
                await check_similar_box(f"{name}_{fw}/{theme}")
            await ev("""(() => { const sc = document.querySelector('#stage .pane[data-pane-kind="nodes"]')?.closest('.split-child'); if (sc) { sc.style.removeProperty('flex'); sc.style.removeProperty('max-width'); } })()""")

await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True, "hasTouch": True})
await asyncio.sleep(0.2)
for theme in ("dark", "light"):
    await ev(f"window.IMP.setTheme({json.dumps(theme)})")
    await asyncio.sleep(0.1)
    await ev("""Array.from(document.querySelectorAll('#stage .pane-switcher .pane-pill')).find(b => (b.textContent || '').includes('Outstanding'))?.click()""")
    await asyncio.sleep(0.12)
    await check_icons_and_headers(f"mobile_nodes/{theme}", expect_detail=False, expect_nodes=True)
    await ev("""Array.from(document.querySelectorAll('#stage .pane-switcher .pane-pill')).find(b => (b.textContent || '').includes('Task / Detail'))?.click()""")
    await asyncio.sleep(0.12)
    await check_icons_and_headers(f"mobile_detail/{theme}", expect_detail=True, expect_nodes=False)
    await check_similar_box(f"mobile_detail/{theme}")

# 5. Similar nodes click + keyboard (Enter) navigation, missing-node fallback, and all-state hiding.
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False, "hasTouch": False})
await call("Emulation.setTouchEmulationEnabled", {"enabled": False})
await asyncio.sleep(0.2)
await ev("""document.querySelector('#stage .pane[data-pane-kind="node-detail"] button[data-similar-node-id="task-fb-node-1797195994251-1"]').click()""")
await wait_for("""(() => {
    const cid = document.querySelector('#stage .pane[data-pane-kind="node-detail"] .w-copy-id-btn')?.textContent?.trim();
    const next = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-sim-node="task-fb-node-1797195994251-1"] button[data-similar-node-id="node-1797379870585-97"]');
    return cid === 'task-fb-node-1797195994251-1' && Boolean(next);
})()""", "similar node click navigation")
await call("Page.bringToFront")
focused_sim = await ev("""(() => {
    const b = document.querySelector('#stage .pane[data-pane-kind="node-detail"] button[data-similar-node-id="node-1797379870585-97"]');
    b?.scrollIntoView({ block: 'nearest' });
    b?.focus();
    return document.activeElement?.dataset?.similarNodeId || '';
})()""")
assert focused_sim == "node-1797379870585-97", f"failed to focus similar node button: {focused_sim}"
await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Enter", "code": "Enter", "text": "\r", "unmodifiedText": "\r", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13})
await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13, "nativeVirtualKeyCode": 13})
await wait_for("""document.querySelector('#stage .pane[data-pane-kind="node-detail"] .w-copy-id-btn')?.textContent?.trim() === 'node-1797379870585-97'""", "similar node Enter navigation")

await ev("""(() => {
    const orig = window.fetch.bind(window);
    window.__origFetchPw = orig;
    const mk = (body) => new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });
    window.fetch = async (input, init) => {
        const url = typeof input === 'string' ? input : (input?.url || '');
        if (url.includes('/api/tags/similar') && url.includes('node_id=task-42')) {
            return mk({ node_id: 'task-42', similar_tags: [], similar_nodes: [
                { node_id: 'state:worker:tmp', title: 'state:worker:tmp', shared_tags: ['sim-probe'], score: 1.0 },
                { node_id: 'node-1797999999999-88', title: 'node-1797999999999-88', shared_tags: ['feedback', 'sim-probe'], score: 0.75 },
                { node_id: 'node-1797999999999-89', title: '', shared_tags: [], score: 0.5 },
            ]});
        }
        if (url.includes('/api/tags/similar') && url.includes('node_id=goal-42')) {
            return mk({ node_id: 'goal-42', similar_tags: [], similar_nodes: [
                { node_id: 'state:worker:only', title: 'internal', shared_tags: ['state'], score: 1.0 },
            ]});
        }
        return orig(input, init);
    };
})()""")
await ev("""document.querySelector('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id="task-42"]').click()""")
missing_sim = await wait_for("""(() => {
    const box = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-sim-node="task-42"] [data-similar-box="1"]');
    return box ? { text: box.innerText || '', links: Array.from(box.querySelectorAll('button[data-similar-node-id]')).map(b => [b.dataset.similarNodeId, b.textContent.trim()]) } : null;
})()""", "missing-node similar box")
assert missing_sim["links"] == [["node-1797999999999-88", "Feedback item"]] and not bad_id_re.search(missing_sim["text"]), missing_sim
await ev("""document.querySelector('#stage .pane[data-pane-kind="nodes"] imp-row[data-node-id="goal-42"]').click()""")
empty_sim = await wait_for("""(() => {
    const host = document.querySelector('#stage .pane[data-pane-kind="node-detail"] [data-sim-node="goal-42"]');
    return host && host.dataset.simLoadedSig ? { display: getComputedStyle(host).display, children: host.childElementCount } : null;
})()""", "all-state similar host settled")
assert empty_sim == {"display": "none", "children": 0}, empty_sim
await ev("if (window.__origFetchPw) { window.fetch = window.__origFetchPw; delete window.__origFetchPw; }")

# 6. Stale/evicted pane.spec.node_id keeps header, copy-ID, and tags box aligned on one work node.
await ev("""(async () => {
    const pid = document.querySelector('#stage .pane[data-pane-kind="node-detail"]')?.dataset.paneId;
    await window.TMUX_RUN_CMD({ cmd: 'set-pane-spec', target: pid, spec: { node_id: 'node-1797000000000-999' } });
})()""")
await asyncio.sleep(0.25)
aligned = await ev("""(() => {
    const body = document.querySelector('#stage .pane[data-pane-kind="node-detail"] > .pane-body');
    return {
        hdrId: body?.querySelector('.imp-toolbar strong')?.getAttribute('title') || '',
        copyId: body?.querySelector('.w-copy-id-btn')?.textContent?.trim() || '',
        tagsId: body?.querySelector('[data-node-tags]')?.getAttribute('data-node-tags') || '',
    };
})()""")
assert aligned["hdrId"] and aligned["hdrId"] == aligned["copyId"] == aligned["tagsId"] and aligned["hdrId"] != "node-1797379870585-97", aligned
"##,
    )
    .await;
    if impromptu_ui_common::require_cdp_enabled() {
        assert!(ran, "IMP_REQUIRE_CDP=1: CDP test skipped");
    }
    srv.shutdown().await;
}
