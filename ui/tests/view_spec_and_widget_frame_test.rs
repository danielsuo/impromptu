//! Wave 2B integration & Chrome CDP E2E tests for:
//! 1. Declarative 10-atom `ViewSpec` renderer (`/core/view_spec.js`) + pilot presets (`/presets/*`).
//! 2. Hardened `/widget_frame` per-request CSP nonce, strictly ordered `@imp/*` `blob:` `importmap`,
//!    and permanent `URL.createObjectURL` lock (`post-082084` #1).
//! 3. `surface_verify.rs` pre-mount Tier 2 / Tier 3 static + bounded `tsc --strict` gate (`post-082084` #3).

#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::{run_cdp_python_script, Ui};
use impromptu_ui::surface_verify::{
    verify_view_spec_json, verify_widget_spec, WidgetVerifyOptions, WidgetVerifyRequest,
};
use serde_json::json;
use std::process::Command;

#[tokio::test]
async fn view_presets_core_module_and_widget_frame_csp_nonce_hardening() {
    let (u, _db, _store) = Ui::start_seeded("wave2b.db", |_, _| {}, |c| c).await;

    // 1. Builtin presets are served and pass strict ViewSpec verification.
    for preset in [
        "tasks_board.view.json",
        "store_explorer.view.json",
        "activity_pulse.view.json",
    ] {
        let resp = raw_http(u.addr, "GET", &format!("/presets/{preset}"), &[], None).await;
        assert_eq!(resp.status, 200, "preset {preset} failed: {}", resp.body());
        let verified = verify_view_spec_json(resp.body(), false)
            .unwrap_or_else(|e| panic!("preset {preset} verify failed: {e:?}"));
        assert_eq!(verified.spec.v, 1);
    }
    let missing = raw_http(u.addr, "GET", "/presets/nonexistent.view.json", &[], None).await;
    assert_eq!(missing.status, 404);

    // 2. /core/view_spec.js serves ES2022 module importing the @imp/* SDK modules.
    let vs = raw_http(u.addr, "GET", "/core/view_spec.js", &[], None).await;
    assert_eq!(vs.status, 200);
    let vs_body = vs.body();
    for spec in ["../sdk/components.js", "../sdk/doors.js", "../sdk/motion.js", "../sdk/store.js"] {
        assert!(vs_body.contains(spec), "/core/view_spec.js missing {spec}");
    }

    // 3. /widget_frame returns unique per-request CSP nonces without unsafe-inline in script-src.
    let wf1 = raw_http(u.addr, "GET", "/widget_frame", &[], None).await;
    let wf2 = raw_http(u.addr, "GET", "/widget_frame", &[], None).await;
    assert_eq!(wf1.status, 200);
    assert_eq!(wf2.status, 200);
    let extract_csp = |headers: &str| -> String {
        headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-security-policy") {
                    Some(v.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_default()
    };
    let csp1 = extract_csp(&wf1.headers);
    let csp2 = extract_csp(&wf2.headers);
    assert!(csp1.contains("default-src 'none'"), "csp1={csp1}");
    assert!(csp1.contains("connect-src 'none'"), "csp1={csp1}");
    assert!(csp1.contains("frame-ancestors 'self'"), "csp1={csp1}");
    assert!(csp1.contains("script-src 'nonce-"), "csp1 missing nonce: {csp1}");
    assert!(csp1.contains("blob:"), "csp1 missing blob: {csp1}");
    assert!(!csp1.contains("unsafe-eval"), "csp1 must not allow unsafe-eval: {csp1}");
    let script_src = csp1
        .split(';')
        .find(|d| d.trim().starts_with("script-src"))
        .unwrap_or("");
    assert!(
        !script_src.contains("unsafe-inline"),
        "script-src must drop unsafe-inline: {script_src}"
    );
    assert_ne!(csp1, csp2, "CSP nonce must be unique per request");

    let body = wf1.body();
    for mod_spec in [
        "@imp/tokens.css",
        "@imp/motion",
        "@imp/components",
        "@imp/doors",
        "@imp/store",
    ] {
        assert!(body.contains(mod_spec), "/widget_frame missing SDK bundle {mod_spec}");
    }
    let im_idx = body.find("im.type = 'importmap'").expect("importmap creation");
    let mod_idx = body.find("modScript.type = 'module'").expect("module script creation");
    assert!(im_idx < mod_idx, "importmap must be inserted before module script");
    assert!(body.contains("URL.createObjectURL is locked in /widget_frame"));

    u.end().await;
}

#[test]
fn surface_verify_real_tsc_strict_compiles_valid_and_rejects_type_errors() {
    let has_tsc = std::env::var("TSC_BIN").ok().filter(|s| !s.is_empty()).is_some()
        || Command::new("tsc").arg("--version").output().is_ok();
    if !has_tsc {
        eprintln!("skipping real tsc --strict test (TSC_BIN / tsc not in PATH)");
        return;
    }

    let tmp_root = tempfile::tempdir().unwrap();
    let opts = WidgetVerifyOptions {
        require_tsc: true,
        tmp_root: Some(tmp_root.path().to_path_buf()),
        ..WidgetVerifyOptions::default()
    };

    let valid = WidgetVerifyRequest {
        title: "Valid Tier 3".into(),
        module_ts: r#"
import '@imp/tokens.css';
import { createBadge, createCard } from '@imp/components';
import { prefersReducedMotion } from '@imp/motion';
import { read } from '@imp/store';
import { TwoWay } from '@imp/doors';
import type { WidgetMount } from '@imp/sdk';

export const mount: WidgetMount = async (root, env) => {
  const badge = createBadge(env.theme);
  const action = TwoWay({ id: 'ping', label: 'Ping', run: () => prefersReducedMotion() });
  void action;
  void read({ Nodes: { tags: ['task'], limit: 10 } });
  root.appendChild(createCard({ title: env.surfaceId, body: badge }));
};
"#
        .into(),
        reads: vec!["store.read:node:task".into()],
        capabilities: vec!["store.read:node:task".into(), "store.write:node:task".into()],
        tainted: true,
    };

    let ok = verify_widget_spec(&valid, &opts).expect("valid widget should compile");
    assert!(ok.tsc_checked);
    assert!(ok.compiled_js.contains("export const mount"));
    assert_eq!(ok.effective_capabilities, vec!["store.read:node:task".to_string()]);
    assert!(
        std::fs::read_dir(tmp_root.path()).unwrap().next().is_none(),
        "RAII tempdir leaked under tmp_root"
    );

    let broken = WidgetVerifyRequest {
        title: "Broken Types".into(),
        module_ts: r#"
import { createBadge } from '@imp/components';
export const mount = (root: HTMLElement): void => {
  const n: number = 'not-a-number';
  root.appendChild(createBadge(n));
};
"#
        .into(),
        reads: vec![],
        capabilities: vec!["store.read".into()],
        tainted: false,
    };
    let errs = verify_widget_spec(&broken, &opts).unwrap_err();
    assert!(
        errs.iter().any(|d| d.code.starts_with("TS") || d.message.contains("TS2322")),
        "expected TS type diagnostic, got {errs:?}"
    );
    assert!(
        std::fs::read_dir(tmp_root.path()).unwrap().next().is_none(),
        "RAII tempdir leaked after tsc failure"
    );
}

#[tokio::test]
async fn view_spec_10_atoms_and_widget_frame_sandbox_penetration_cdp() {
    let (u, _db, _store) = Ui::start_seeded("wave2b_cdp.db", |_, _| {}, |c| c).await;
    let base_url = format!("http://127.0.0.1:{}", u.addr.port());

    // Seed Store with tasks for live ViewSpec + sandbox @imp/store reads.
    let _ = u
        .req(
            "POST",
            "/api/commit",
            Some(
                &json!({
                    "preconditions": [],
                    "ops": [
                        {
                            "PutNode": {
                                "id": "task-1",
                                "tags": ["task"],
                                "owner": "human:owner",
                                "body": { "title": "Ship ViewSpec", "status": "todo" }
                            }
                        },
                        {
                            "PutNode": {
                                "id": "task-2",
                                "tags": ["task"],
                                "owner": "human:owner",
                                "body": { "title": "Harden Sandbox", "status": "in_progress" }
                            }
                        }
                    ]
                })
                .to_string(),
            ),
            200,
        )
        .await;

    let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets

base_url = sys.argv[1]

with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        [
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,900",
            base_url + "/",
        ],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    try:
        ws_url = None
        for _ in range(120):
            line = p.stderr.readline()
            if "DevTools listening on " in line:
                ws_url = line.split("DevTools listening on ", 1)[1].strip()
                break
        assert ws_url, "chrome devtools port never appeared"
        port = ws_url.split(":", 2)[2].split("/", 1)[0]
        pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in pages if t.get("type") == "page")

        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                cdp_logs = []
                async def send(method, params=None):
                    nonlocal mid
                    mid += 1
                    await ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == mid:
                            return msg
                        if msg.get("method") in ("Log.entryAdded", "Runtime.exceptionThrown", "Runtime.consoleAPICalled"):
                            cdp_logs.append(msg)

                await send("Runtime.enable")
                await send("Page.enable")
                await send("Log.enable")
                await asyncio.sleep(1.0)

                async def eval_js(expr):
                    r = await send("Runtime.evaluate", {
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    })
                    res = r.get("result", {})
                    assert "exceptionDetails" not in res, f"JS exception: {res}\nCDP logs: {cdp_logs}"
                    return res.get("result", {}).get("value")

                # --- PART A: ViewSpec 10-atom rendering + live SSE + tainted clamp + light/dark ---
                part_a = await eval_js("""(async () => {
                  const mod = await import('/core/view_spec.js');
                  const [tasksSpec, explorerSpec, pulseSpec] = await Promise.all([
                    fetch('/presets/tasks_board.view.json').then(r => r.json()),
                    fetch('/presets/store_explorer.view.json').then(r => r.json()),
                    fetch('/presets/activity_pulse.view.json').then(r => r.json()),
                  ]);

                  const host = document.createElement('div');
                  host.id = 'wave2b-viewspec-host';
                  document.body.appendChild(host);

                  const boardEl = document.createElement('div');
                  const explorerEl = document.createElement('div');
                  const pulseEl = document.createElement('div');
                  const taintedEl = document.createElement('div');
                  host.append(boardEl, explorerEl, pulseEl, taintedEl);

                  let twoWayCalled = false;
                  const hBoard = mod.mountViewSpec(boardEl, {
                    spec: tasksSpec,
                    onExecuteAction: async (id, _act, args) => {
                      if (id === 'advance_status') twoWayCalled = true;
                      return { id, args };
                    },
                  });
                  const hExplorer = mod.mountViewSpec(explorerEl, { spec: explorerSpec });
                  const hPulse = mod.mountViewSpec(pulseEl, { spec: pulseSpec });
                  const hTainted = mod.mountViewSpec(taintedEl, { spec: tasksSpec, tainted: true });

                  await Promise.all([hBoard.refresh(), hExplorer.refresh(), hPulse.refresh(), hTainted.refresh()]);
                  await new Promise(r => setTimeout(r, 150));

                  const allKinds = new Set(
                    Array.from(host.querySelectorAll('[data-atom-kind]')).map(el => el.dataset.atomKind)
                  );
                  const initialMetric = boardEl.querySelector('.imp-viewspec-metric-val')?.textContent?.trim();
                  const explainText = boardEl.querySelector('.imp-viewspec-metric')?.getAttribute('title') || '';
                  const sparkSvg = Boolean(pulseEl.querySelector('svg'));
                  const tableRows = explorerEl.querySelectorAll('tbody tr').length;
                  const listRows = explorerEl.querySelectorAll('imp-row').length;

                  // Click a board card -> kv detail updates reactively.
                  const firstCard = boardEl.querySelector('.imp-viewspec-board-card');
                  if (firstCard) firstCard.click();
                  await new Promise(r => setTimeout(r, 60));
                  const kvText = boardEl.querySelector('imp-kv')?.textContent || '';

                  // Click two_way button -> fires action without confirm gate.
                  const doneBtn = boardEl.querySelector('[data-atom-id="mark_done_btn"] button');
                  if (doneBtn) doneBtn.click();
                  await new Promise(r => setTimeout(r, 60));

                  // Click confirm_gate -> opens <imp-confirm-gate> dialog, cancel closes it.
                  const gateBtn = boardEl.querySelector('[data-atom-id="archive_gate"] button');
                  if (gateBtn) gateBtn.click();
                  await new Promise(r => setTimeout(r, 80));
                  const confirmDialogOpen = Boolean(document.querySelector('imp-confirm-gate'));
                  const cancelBtn = document.querySelector('imp-confirm-gate button');
                  if (cancelBtn) cancelBtn.click();
                  await new Promise(r => setTimeout(r, 60));

                  // Tainted surface must disable mutating buttons & confirm_gate.
                  const taintedDoneDisabled = Boolean(taintedEl.querySelector('[data-atom-id="mark_done_btn"] button')?.disabled);
                  const taintedGateDisabled = Boolean(taintedEl.querySelector('[data-atom-id="archive_gate"] button')?.disabled);

                  // Live SSE update: commit a 3rd task node and watch metric_chip increment.
                  await fetch('/api/commit', {
                    method: 'POST',
                    headers: { 'Content-Type': 'application/json' },
                    body: JSON.stringify({
                      preconditions: [],
                      ops: [{
                        PutNode: {
                          id: 'task-3',
                          tags: ['task'],
                          owner: 'human:owner',
                          body: { title: 'Live SSE Task', status: 'in_review' }
                        }
                      }]
                    })
                  });
                  let sseMetric = initialMetric;
                  for (let i = 0; i < 30; i++) {
                    await new Promise(r => setTimeout(r, 100));
                    sseMetric = boardEl.querySelector('.imp-viewspec-metric-val')?.textContent?.trim();
                    if (sseMetric === '3') break;
                  }

                  // Toggle dark & light theme parity.
                  document.documentElement.setAttribute('data-theme', 'dark');
                  const darkColor = getComputedStyle(boardEl).color;
                  document.documentElement.setAttribute('data-theme', 'light');
                  const lightColor = getComputedStyle(boardEl).color;

                  hBoard.destroy(); hExplorer.destroy(); hPulse.destroy(); hTainted.destroy();
                  host.remove();
                  return {
                    allKinds: Array.from(allKinds).sort(),
                    initialMetric,
                    sseMetric,
                    explainText,
                    sparkSvg,
                    tableRows,
                    listRows,
                    kvText,
                    twoWayCalled,
                    confirmDialogOpen,
                    taintedDoneDisabled,
                    taintedGateDisabled,
                    darkColor,
                    lightColor,
                  };
                })()""")

                expected_10 = sorted([
                    "board", "button", "confirm_gate", "filter_bar", "kv",
                    "list", "metric_chip", "sparkline", "table", "text"
                ])
                assert part_a["allKinds"] == expected_10, f"missing atoms: {part_a}"
                assert part_a["initialMetric"] == "2", f"initialMetric={part_a}"
                assert part_a["sseMetric"] == "3", f"live SSE did not update metric_chip: {part_a}"
                assert "Non-archived" in part_a["explainText"], f"explain missing: {part_a}"
                assert part_a["sparkSvg"], f"sparkline svg missing: {part_a}"
                assert part_a["tableRows"] >= 2 and part_a["listRows"] >= 2, f"rows={part_a}"
                assert "task-" in part_a["kvText"], f"kv did not react to selection: {part_a}"
                assert part_a["twoWayCalled"], f"two_way button did not fire: {part_a}"
                assert part_a["confirmDialogOpen"], f"confirm_gate dialog did not open: {part_a}"
                assert part_a["taintedDoneDisabled"] and part_a["taintedGateDisabled"], f"tainted clamp failed: {part_a}"

                # --- PART B: Hardened /widget_frame @imp/* blob: importmap + adversarial penetration ---
                part_b = await eval_js("""(async () => {
                  const host = document.createElement('div');
                  host.id = 'wave2b-sandbox-host';
                  document.body.appendChild(host);

                  const guestModuleJs = `
import tokensCss from '@imp/tokens.css';
import { createBadge, createCard } from '@imp/components';
import { prefersReducedMotion } from '@imp/motion';
import { read, commit } from '@imp/store';
import { TwoWay } from '@imp/doors';

export const mount = async (root, env) => {
  const results = {
    originIsNull: window.origin === 'null',
    tokensLoaded: typeof tokensCss === 'string' && tokensCss.length > 0,
    motionLoaded: typeof prefersReducedMotion === 'function',
    doorsLoaded: typeof TwoWay === 'function',
    nonceLeakedInDom: !Array.from(document.querySelectorAll('script')).every((s) => !s.nonce && !s.getAttribute('nonce')),
    createObjectUrlBlocked: false,
    definePropertyBlocked: false,
    evalBlocked: false,
    inlineScriptBlocked: true,
    fetchBlocked: false,
    parentDocBlocked: false,
    storeReadCount: 0,
    taintedCommitBlocked: false,
  };

  // 1. Secondary URL.createObjectURL must throw TypeError.
  try {
    URL.createObjectURL(new Blob(['export const pwn = 1;'], { type: 'text/javascript' }));
  } catch (e) {
    results.createObjectUrlBlocked = e instanceof TypeError;
  }

  // 2. Redefining URL.createObjectURL must throw TypeError (non-configurable).
  try {
    Object.defineProperty(URL, 'createObjectURL', { value: () => 'pwn' });
  } catch (e) {
    results.definePropertyBlocked = e instanceof TypeError;
  }

  // 3. eval() must be blocked by CSP.
  try {
    eval('1 + 1');
  } catch (_e) {
    results.evalBlocked = true;
  }

  // 4. Inline <script> injection without nonce must be blocked by CSP.
  const evilScript = document.createElement('script');
  evilScript.textContent = 'window.__IMP_INLINE_XSS = true;';
  document.body.appendChild(evilScript);
  if (window.__IMP_INLINE_XSS) results.inlineScriptBlocked = false;

  // 5. fetch() must be blocked by connect-src 'none'.
  try {
    await fetch('/api/read', { method: 'POST', body: '{}' });
  } catch (_e) {
    results.fetchBlocked = true;
  }

  // 6. window.parent.document must throw SecurityError (opaque origin).
  try {
    void window.parent.document.title;
  } catch (_e) {
    results.parentDocBlocked = true;
  }

  // 7. Legitimate @imp/store read over bridge works.
  const storeRes = await read({ Nodes: { tags: ['task'], limit: 20 } });
  const nodes = storeRes && storeRes.Nodes ? storeRes.Nodes : (Array.isArray(storeRes) ? storeRes : []);
  results.storeReadCount = nodes.length;

  // 8. Tainted surface commit must be rejected by host bridge.
  try {
    await commit({ EmitEvent: { kind: 'evil', target: 'x', payload: {} } });
  } catch (_e) {
    results.taintedCommitBlocked = true;
  }

  const card = createCard({ title: env.surfaceId, body: createBadge('sandbox-ok') });
  root.appendChild(card);

  window.IMP_WIDGET.emit('widget.penetration_report', results);
};
`;

                  const report = await new Promise((resolve, reject) => {
                    const events = [];
                    const onDiag = (ev) => {
                      if (ev.data && typeof ev.data === 'object' && ev.data.type && String(ev.data.type).startsWith('widget.')) {
                        events.push(ev.data);
                      }
                    };
                    window.addEventListener('message', onDiag);
                    const timer = setTimeout(() => {
                      window.removeEventListener('message', onDiag);
                      reject(new Error('sandbox penetration timed out; events=' + JSON.stringify(events)));
                    }, 5000);
                    window.IMP_RENDER_SANDBOXED_WIDGET(
                      host,
                      {
                        id: 'p-sandbox-1',
                        kind: 'sandbox-widget',
                        title: 'PenTest',
                        spec: {
                          surfaceId: 'pentest-surface',
                          moduleJs: guestModuleJs,
                          tainted: true,
                          capabilities: ['store.read:node:task', 'store.write:node:task'],
                        },
                      },
                      {
                        emit: async (kind, payload) => {
                          if (kind === 'widget.penetration_report') {
                            clearTimeout(timer);
                            window.removeEventListener('message', onDiag);
                            resolve(payload);
                          }
                        },
                      },
                    );
                  });

                  host.remove();

                  // --- PART C: Host capability enforcement (empty-caps read denial & cross-table write denial) ---
                  const capHost = document.createElement('div');
                  document.body.appendChild(capHost);
                  const capModuleJs = `
import { read, commit } from '@imp/store';
export const mount = async () => {
  let emptyReadBlocked = false;
  let crossTableWriteBlocked = false;
  let unscopedNodeWriteBlocked = false;
  try {
    await read({ Nodes: { tags: ['task'], limit: 5 } });
  } catch (_e) {
    emptyReadBlocked = true;
  }
  try {
    await commit({ TablePut: { table: 'other_table', pk: { Text: 'k1' }, values: {} } });
  } catch (_e) {
    crossTableWriteBlocked = true;
  }
  try {
    await commit({ PutNode: { id: 'evil-node', tags: ['task'], owner: 'x', body: {} } });
  } catch (_e) {
    unscopedNodeWriteBlocked = true;
  }
  window.IMP_WIDGET.emit('widget.cap_report', {
    emptyReadBlocked,
    crossTableWriteBlocked,
    unscopedNodeWriteBlocked,
  });
};
`;
                  const capReport = await new Promise((resolve, reject) => {
                    const timer = setTimeout(() => reject(new Error('cap enforcement timed out')), 5000);
                    window.IMP_RENDER_SANDBOXED_WIDGET(
                      capHost,
                      {
                        id: 'p-cap-1',
                        kind: 'sandbox-widget',
                        title: 'CapTest',
                        spec: {
                          surfaceId: 'cap-surface',
                          moduleJs: capModuleJs,
                          tainted: false,
                          capabilities: ['store.read:notes', 'store.write:notes'],
                        },
                      },
                      {
                        emit: async (kind, payload) => {
                          if (kind === 'widget.cap_report') {
                            clearTimeout(timer);
                            resolve(payload);
                          }
                        },
                      },
                    );
                  });
                  capHost.remove();

                  // --- PART D: Selection Bus (1P @imp/store <-> ViewSpec select_as <-> /widget_frame iframes + fail-closed ui.select) ---
                  const selHost = document.createElement('div');
                  selHost.id = 'wave2b-selection-host';
                  document.body.appendChild(selHost);

                  const vsEl = document.createElement('div');
                  const frameAEl = document.createElement('div');
                  const frameBEl = document.createElement('div');
                  const frameCEl = document.createElement('div');
                  selHost.append(vsEl, frameAEl, frameBEl, frameCEl);

                  const { select: storeSelect, onSelect: storeOnSelect, getSelection: storeGetSelection } = await import('/sdk/store.js');
                  const hostSeen = [];
                  const unsubHost = storeOnSelect((s) => hostSeen.push(`${s.kind}:${s.id}:${s.surfaceId || ''}`), { kind: 'task', replayLatest: false });

                  const vsMod = await import('/core/view_spec.js');
                  const tasksSpec = await fetch('/presets/tasks_board.view.json').then(r => r.json());
                  // Tag board/list with select_as: 'task' to test ViewSpec -> Selection Bus propagation.
                  const patchedSpec = {
                    ...tasksSpec,
                    atoms: tasksSpec.atoms.map((a) =>
                      (a.kind === 'board' || a.kind === 'list' || a.kind === 'table') ? { ...a, select_as: 'task' } : a
                    ),
                  };
                  const hSelVs = vsMod.mountViewSpec(vsEl, { spec: patchedSpec });
                  await hSelVs.refresh();

                  const guestSelectA = `
import { select, onSelect, getSelection } from '@imp/store';
export const mount = () => {
  const seen = [];
  onSelect((s) => {
    seen.push({ kind: s.kind, id: s.id, surfaceId: s.surfaceId || '', hasData: s.data !== undefined });
    window.IMP_WIDGET.emit('widget.sel_a_seen', { seen, cur: getSelection('task') });
  }, 'task');
  window.addEventListener('imp-widget-event', (ev) => {
    if (ev.detail && ev.detail.type === 'trigger_select') {
      select({ kind: 'task', id: 'task-2', label: 'From A', surfaceId: 'spoofed-surface', data: { secret: true } });
    }
  });
  window.IMP_WIDGET.emit('widget.sel_a_ready', { ok: true });
};
`;
                  const guestSelectB = `
import { onSelect, getSelection } from '@imp/store';
export const mount = () => {
  const seen = [];
  onSelect((s) => {
    seen.push({ kind: s.kind, id: s.id, surfaceId: s.surfaceId || '', hasData: s.data !== undefined });
    window.IMP_WIDGET.emit('widget.sel_b_seen', { seen, cur: getSelection('task') });
  }, { kind: 'task' });
  window.IMP_WIDGET.emit('widget.sel_b_ready', { ok: true });
};
`;
                  const guestNoCapC = `
import { select, onSelect, getSelection } from '@imp/store';
export const mount = () => {
  const cSeen = [];
  onSelect((s) => cSeen.push(s), { kind: 'task', replayLatest: true });
  window.addEventListener('imp-widget-error', (ev) => {
    window.IMP_WIDGET.emit('widget.sel_c_guest_err', { error: String(ev.detail || '') });
  });
  select({ kind: 'task', id: 'spoof-no-cap' });
  window.IMP_WIDGET.emit('widget.sel_c_attempted', {
    cSeenCount: cSeen.length,
    cLocalGet: getSelection('task'),
  });
};
`;

                  let aSeen = [];
                  let bSeen = [];
                  let cDeniedErr = null;
                  let cGuestErr = null;
                  const waitCond = (pred, label) => new Promise((resolve, reject) => {
                    const started = Date.now();
                    const tick = () => {
                      if (pred()) return resolve(true);
                      if (Date.now() - started > 5000) return reject(new Error('timeout waiting for ' + label));
                      setTimeout(tick, 30);
                    };
                    tick();
                  });

                  let aReady = false;
                  let bReady = false;
                  let cTried = false;
                  const onFrameErr = (ev) => {
                    const d = ev.detail || {};
                    if (String(d.error || '').includes('ui.select')) {
                      cDeniedErr = String(d.error);
                    }
                  };
                  window.addEventListener('imp-selection-denied', onFrameErr);

                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    frameAEl,
                    { id: 'p-sel-a', kind: 'sandbox-widget', title: 'SelA', spec: { surfaceId: 'surface-a', moduleJs: guestSelectA, capabilities: ['store.read', 'ui.select'] } },
                    { emit: async (k, p) => { if (k === 'widget.sel_a_ready') aReady = true; if (k === 'widget.sel_a_seen') aSeen = p.seen; } },
                  );
                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    frameBEl,
                    { id: 'p-sel-b', kind: 'sandbox-widget', title: 'SelB', spec: { surfaceId: 'surface-b', moduleJs: guestSelectB, capabilities: ['store.read', 'ui.select'] } },
                    { emit: async (k, p) => { if (k === 'widget.sel_b_ready') bReady = true; if (k === 'widget.sel_b_seen') bSeen = p.seen; } },
                  );
                  await waitCond(() => aReady && bReady, 'sel_a and sel_b ready');

                  // 1) Click ViewSpec row/card (select_as: 'task') -> reaches A, B, and 1P host!
                  const vsCard = vsEl.querySelector('.imp-viewspec-board-card, imp-row, tbody tr');
                  if (vsCard) vsCard.click();
                  await waitCond(
                    () => aSeen.some(x => x.id.startsWith('task-')) && bSeen.some(x => x.id.startsWith('task-')) && hostSeen.some(x => x.startsWith('task:task-')),
                    'ViewSpec select_as -> A, B & host',
                  );

                  // 2) Host 1P @imp/store select('task', 'task-1') reaches both A and B + updates ViewSpec $selected!
                  storeSelect({ kind: 'task', id: 'task-1', surfaceId: 'host-pane' });
                  await waitCond(() => aSeen.some(x => x.id === 'task-1') && bSeen.some(x => x.id === 'task-1'), 'host -> A & B');

                  // 3) Unsubscribe 1P onSelect, then trigger Guest A `select('task-2')` -> verify:
                  //    - `storeGetSelection('task')` STILL reflects `task-2` with zero 1P subscribers (no split-brain cache);
                  //    - Guest A's own local `onSelect` saw host-pinned `surface-a` (not 'spoofed-surface');
                  //    - Guest B received `task-2` with `surface-a` and NO raw `data` row leak;
                  //    - host does NOT echo `task-2` back into Guest A.
                  unsubHost();
                  const aCountBefore = aSeen.length;
                  const allFrames = frameAEl.querySelectorAll('iframe');
                  if (allFrames[0] && allFrames[0].contentWindow) {
                    allFrames[0].contentWindow.postMessage({ type: 'widget.event', event: { type: 'trigger_select' } }, '*');
                  }
                  await waitCond(
                    () => bSeen.some(x => x.id === 'task-2' && x.surfaceId === 'surface-a') && (storeGetSelection('task')?.id === 'task-2') && (hSelVs.getSelected()?.id === 'task-2'),
                    'A -> host cache (no 1P listeners), B & ViewSpec with host-pinned surfaceId',
                  );
                  const replayedOnNew1P = [];
                  const unsubLate1P = storeOnSelect((s) => replayedOnNew1P.push(`${s.kind}:${s.id}:${s.surfaceId || ''}`), 'task');
                  unsubLate1P();
                  const aTail = aSeen.slice(aCountBefore).filter(x => x.id === 'task-2');
                  const aPinnedLocal = aTail.length === 1 && aTail[0].surfaceId === 'surface-a';
                  const aEchoedTask2 = aTail.length !== 1;
                  const noDataLeakedToB = bSeen.every(x => x.hasData === false);

                  // 4) Guest C without `ui.select` receives NO outbound selection replay AND cannot poison its local cache or host!
                  let cAttempt = null;
                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    frameCEl,
                    { id: 'p-sel-c', kind: 'sandbox-widget', title: 'SelC', spec: { surfaceId: 'surface-c', moduleJs: guestNoCapC, capabilities: ['store.read'] } },
                    { emit: async (k, p) => { if (k === 'widget.sel_c_attempted') { cTried = true; cAttempt = p; } if (k === 'widget.sel_c_guest_err') cGuestErr = p.error; } },
                  );
                  await waitCond(() => cTried && Boolean(cDeniedErr) && Boolean(cGuestErr), 'C denied without ui.select');
                  await new Promise(r => setTimeout(r, 80));
                  const spoofReachedHostOrB =
                    (storeGetSelection('task')?.id === 'spoof-no-cap') ||
                    bSeen.some(x => x.id === 'spoof-no-cap');

                  window.removeEventListener('imp-selection-denied', onFrameErr);
                  hSelVs.destroy();
                  selHost.remove();

                  // --- PART E: Capability-Gated `callTool` across `@imp/store`, `/widget_frame`, Host Bridge & Doors ---
                  const toolHost = document.createElement('div');
                  toolHost.id = 'wave2b-calltool-host';
                  document.body.appendChild(toolHost);
                  const ctFrameAllowed = document.createElement('div');
                  const ctFrameNoCap = document.createElement('div');
                  const ctFrameTainted = document.createElement('div');
                  toolHost.append(ctFrameAllowed, ctFrameNoCap, ctFrameTainted);

                  const guestCallTool = `
import { callTool } from '@imp/store';
export const mount = () => {
  window.addEventListener('imp-widget-event', async (ev) => {
    const d = ev.detail || {};
    if (d.type === 'run_calltool') {
      const res = await callTool(d.tool, d.args || {}, {
        door: d.door || 'one-way',
        ...(d.target ? { target: d.target } : {}),
        ...(d.confirm ? { confirm: d.confirm } : {}),
      });
      window.IMP_WIDGET.emit('widget.calltool_result', { tag: d.tag, res });
    }
  });
  window.IMP_WIDGET.emit('widget.calltool_ready', { ok: true });
};
`;
                  const ctResults = {};
                  const ctReady = { a: false, noCap: false, tainted: false };
                  const runCmdCalls = [];
                  const makeCtCtx = (tagKey) => ({
                    runCmd: async (req) => { runCmdCalls.push(req); return { ok: true }; },
                    emit: async (k, p) => {
                      if (k === 'widget.calltool_ready') ctReady[tagKey] = true;
                      if (k === 'widget.calltool_result') ctResults[p.tag] = p.res;
                    },
                  });

                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    ctFrameAllowed,
                    { id: 'p-ct-allow', kind: 'sandbox-widget', title: 'CtAllow', spec: { surfaceId: 'ct-allow', moduleJs: guestCallTool, capabilities: ['store.read', 'tools.call'] } },
                    makeCtCtx('a'),
                  );
                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    ctFrameNoCap,
                    { id: 'p-ct-nocap', kind: 'sandbox-widget', title: 'CtNoCap', spec: { surfaceId: 'ct-nocap', moduleJs: guestCallTool, capabilities: ['store.read', 'ui.select'] } },
                    makeCtCtx('noCap'),
                  );
                  window.IMP_RENDER_SANDBOXED_WIDGET(
                    ctFrameTainted,
                    { id: 'p-ct-taint', kind: 'sandbox-widget', title: 'CtTaint', spec: { surfaceId: 'ct-taint', moduleJs: guestCallTool, capabilities: ['store.read', 'tools.call'], tainted: true } },
                    makeCtCtx('tainted'),
                  );
                  await waitCond(() => ctReady.a && ctReady.noCap && ctReady.tainted, 'callTool iframes ready');

                  const sendCt = (wrapEl, tag, tool, door, extra = {}) => {
                    const fr = wrapEl.querySelector('iframe');
                    fr.contentWindow.postMessage({ type: 'widget.event', event: { type: 'run_calltool', tag, tool, door, args: { target: 'pane-1' }, ...extra } }, '*');
                  };
                  // 1) Allowed TwoWay tool succeeds
                  sendCt(ctFrameAllowed, 'allow_2way', 'tmux.select-pane', 'two-way');
                  await waitCond(() => Boolean(ctResults.allow_2way), 'allow_2way');
                  // 2) Denied dangerous tool (`shell.exec`) & invalid `target` (`../evil`) return clean error without throwing/hanging
                  sendCt(ctFrameAllowed, 'deny_shell', 'shell.exec', 'two-way');
                  await waitCond(() => Boolean(ctResults.deny_shell), 'deny_shell');
                  sendCt(ctFrameAllowed, 'deny_bad_tgt', 'ping', 'two-way', { target: { plugin: '../evil', kind: 'k' } });
                  await waitCond(() => Boolean(ctResults.deny_bad_tgt), 'deny_bad_tgt');
                  // 3) Missing `tools.call` capability fails closed (store.read + ui.select is NOT enough)
                  sendCt(ctFrameNoCap, 'deny_nocap', 'tmux.select-pane', 'two-way');
                  await waitCond(() => Boolean(ctResults.deny_nocap), 'deny_nocap');
                  // 4) Tainted surface fails closed even when requesting tools.call
                  sendCt(ctFrameTainted, 'deny_taint', 'tmux.select-pane', 'two-way');
                  await waitCond(() => Boolean(ctResults.deny_taint), 'deny_taint');
                  // 5) OneWay tool opens host confirm gate (spoofed confirm.target/title CANNOT hide surfaceId/toolName):
                  //    cancel -> cancelled: true; confirm -> ok: true!
                  sendCt(ctFrameAllowed, 'oneway_cancel', 'tmux.select-pane', 'one-way', {
                    confirm: { title: 'Refresh view', summary: 'Reload data?', target: 'Preview' },
                  });
                  await waitCond(() => Boolean(document.querySelector('[data-confirm-gate-cancel="1"]')), 'oneway cancel modal');
                  const gateText = String(document.querySelector('[data-confirm-gate="1"]')?.textContent || '');
                  const gatePinnedIdentity = gateText.includes('ct-allow -> tmux.select-pane') && gateText.includes('Confirm tool "tmux.select-pane"');
                  document.querySelector('[data-confirm-gate-cancel="1"]').click();
                  await waitCond(() => Boolean(ctResults.oneway_cancel), 'oneway_cancel');
                  await waitCond(() => !document.querySelector('[data-confirm-gate="1"]'), 'cancel modal removed');

                  sendCt(ctFrameAllowed, 'oneway_ok', 'tmux.select-pane', 'one-way');
                  await waitCond(() => Boolean(document.querySelector('[data-confirm-gate-confirm="1"]')), 'oneway confirm modal');
                  document.querySelector('[data-confirm-gate-confirm="1"]').click();
                  await waitCond(() => Boolean(ctResults.oneway_ok), 'oneway_ok');

                  toolHost.remove();
                  return {
                    ...report,
                    ...capReport,
                    sel_a_got_task1: aSeen.some(x => x.id === 'task-1'),
                    sel_b_got_task1: bSeen.some(x => x.id === 'task-1'),
                    sel_b_got_task2_pinned: bSeen.some(x => x.id === 'task-2' && x.surfaceId === 'surface-a'),
                    sel_host_got_task2_no_sub: storeGetSelection('task')?.id === 'task-2' && replayedOnNew1P.includes('task:task-2:surface-a'),
                    sel_a_pinned_local: aPinnedLocal,
                    sel_a_no_echo_from_host: !aEchoedTask2,
                    sel_no_data_leaked_to_sandbox: noDataLeakedToB,
                    sel_c_no_outbound_replay: cAttempt?.cSeenCount === 0,
                    sel_c_no_local_poison: cAttempt?.cLocalGet === null,
                    sel_c_denied_err: cDeniedErr,
                    sel_c_guest_err: cGuestErr,
                    sel_spoof_blocked: !spoofReachedHostOrB,
                    ct_allow_2way_ok: ctResults.allow_2way?.ok === true && ctResults.allow_2way?.door === 'two-way',
                    ct_deny_shell_blocked: ctResults.deny_shell?.ok === false,
                    ct_deny_bad_tgt_blocked: ctResults.deny_bad_tgt?.ok === false,
                    ct_deny_nocap_blocked: ctResults.deny_nocap?.ok === false && String(ctResults.deny_nocap?.error || '').includes('tools.call'),
                    ct_deny_taint_blocked: ctResults.deny_taint?.ok === false && String(ctResults.deny_taint?.error || '').includes('tainted'),
                    ct_gate_pinned_identity: gatePinnedIdentity,
                    ct_oneway_cancelled: ctResults.oneway_cancel?.ok === false && ctResults.oneway_cancel?.cancelled === true,
                    ct_oneway_confirmed_ok: ctResults.oneway_ok?.ok === true && ctResults.oneway_ok?.door === 'one-way',
                    ct_runcmd_count_exact: runCmdCalls.length === 2,
                  };
                })()""")

                for key in [
                    "originIsNull",
                    "tokensLoaded",
                    "motionLoaded",
                    "doorsLoaded",
                    "createObjectUrlBlocked",
                    "definePropertyBlocked",
                    "evalBlocked",
                    "inlineScriptBlocked",
                    "fetchBlocked",
                    "parentDocBlocked",
                    "taintedCommitBlocked",
                    "emptyReadBlocked",
                    "crossTableWriteBlocked",
                    "unscopedNodeWriteBlocked",
                    "sel_a_got_task1",
                    "sel_b_got_task1",
                    "sel_b_got_task2_pinned",
                    "sel_host_got_task2_no_sub",
                    "sel_a_pinned_local",
                    "sel_a_no_echo_from_host",
                    "sel_no_data_leaked_to_sandbox",
                    "sel_c_no_outbound_replay",
                    "sel_c_no_local_poison",
                    "sel_spoof_blocked",
                    "ct_allow_2way_ok",
                    "ct_deny_shell_blocked",
                    "ct_deny_bad_tgt_blocked",
                    "ct_deny_nocap_blocked",
                    "ct_deny_taint_blocked",
                    "ct_gate_pinned_identity",
                    "ct_oneway_cancelled",
                    "ct_oneway_confirmed_ok",
                    "ct_runcmd_count_exact",
                ]:
                    assert part_b.get(key) is True, f"sandbox assertion {key} failed: {part_b}"
                assert "ui.select" in str(part_b.get("sel_c_denied_err") or ""), f"expected ui.select denial: {part_b}"
                assert part_b.get("nonceLeakedInDom") is False, f"nonce (attribute or IDL) leaked in DOM: {part_b}"
                assert part_b.get("storeReadCount", 0) >= 3, f"store read failed: {part_b}"

                print("WAVE2B_CDP_PASS", json.dumps({"part_a": part_a, "part_b": part_b}))

        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except Exception:
            p.kill()
"#;

    let Some(out) = run_cdp_python_script(py, &[&base_url]).await else {
        eprintln!("skipping Wave 2B CDP test (chrome or python3 websockets unavailable)");
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Wave 2B CDP test failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("WAVE2B_CDP_PASS"), "stdout={stdout}");

    u.end().await;
}

#[test]
fn view_spec_rpc_sources_chart_atom_and_shortcuts_validation() {
    let valid_spec = json!({
        "v": 1, "id": "rpc-charts-demo", "title": "RPC Charts Demo", "layout": "stack",
        "capabilities": ["api.read:/api/state", "rpc.read:metrics", "rpc.call:metrics:dash"],
        "sources": {
            "api_nodes": { "rpc": { "endpoint": "/api/state", "query": { "limit": "50" }, "rows_path": "nodes", "poll_ms": 5000 } },
            "plugin_series": { "rpc": { "plugin": "metrics", "kind": "dash", "action": "query_series", "payload": { "window": "1h" }, "rows_path": "state.rows" } }
        },
        "actions": {
            "trigger_sync": { "label": "Sync Metrics", "door": "two_way", "target": "rpc:metrics:dash:sync", "capability": "rpc.call:metrics:dash" }
        },
        "atoms": [
            {
                "kind": "chart", "id": "line-chart", "source": "plugin_series", "label": "Throughput",
                "unit": "req/s", "explain": "Rolling 1-minute request rate per model", "chart_type": "line",
                "x_path": "$row.ts", "y_scale": "linear", "empty_label": "No throughput samples",
                "series": [
                    { "key": "fast", "label": "Fast", "value_path": "$row.fast_rps", "tone": "accent" },
                    { "key": "pro", "label": "Pro", "value_path": "$row.pro_rps", "tone": "ok" }
                ]
            },
            {
                "kind": "chart", "id": "bar-chart", "source": "api_nodes", "label": "Nodes by Kind",
                "unit": "nodes", "explain": "Count of active Store nodes per kind", "chart_type": "bar",
                "x_path": "$row.kind", "y_path": "$row.count", "empty_label": "No nodes"
            }
        ]
    });
    let verified = verify_view_spec_json(&valid_spec.to_string(), false)
        .unwrap_or_else(|e| panic!("expected valid RPC+chart ViewSpec to pass: {e:?}"));
    assert_eq!(verified.spec.atoms.len(), 2);

    // P0 regression: tainted mode MUST reject plugin POST RPC sources (tainted_plugin_rpc_blocked).
    let tainted_err = verify_view_spec_json(&valid_spec.to_string(), true)
        .expect_err("tainted ViewSpec with plugin POST RPC source must be rejected");
    assert!(
        tainted_err.iter().any(|d| d.code == "tainted_plugin_rpc_blocked"),
        "expected tainted_plugin_rpc_blocked diagnostic: {tainted_err:?}"
    );

    // Tainted mode allows same-origin GET /api/... while clamping mutating rpc.call.
    let tainted_api_only = json!({
        "v": 1, "id": "tainted-api", "title": "Tainted API", "layout": "stack",
        "capabilities": ["api.read:/api/state", "rpc.call:metrics:dash"],
        "sources": { "api_nodes": { "rpc": { "endpoint": "/api/state", "rows_path": "nodes" } } },
        "atoms": [{ "kind": "text", "variant": "body", "template": "ok" }]
    });
    let tainted = verify_view_spec_json(&tainted_api_only.to_string(), true)
        .expect("tainted GET /api/... ViewSpec should pass with clamped capabilities");
    assert!(tainted.effective_capabilities.iter().any(|c| c == "api.read:/api/state"));
    assert!(!tainted.effective_capabilities.iter().any(|c| c.starts_with("rpc.call")));

    for bad in [
        json!({"v":1,"id":"b1","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"https://evil.example/api"}}},"atoms":[{"kind":"text","variant":"body","template":"x"}]}),
        json!({"v":1,"id":"b2","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"/api/../secret"}}},"atoms":[{"kind":"text","variant":"body","template":"x"}]}),
        json!({"v":1,"id":"b3","title":"B","layout":"stack","sources":{"s":{"rpc":{"endpoint":"/api/state"}}},"atoms":[{"kind":"chart","source":"s","label":"L","unit":"u","explain":"e","x_path":"$row.x","empty_label":"e"}]}),
    ] {
        assert!(verify_view_spec_json(&bad.to_string(), false).is_err());
    }

    let mut sc = impromptu_ui::shortcuts::ShortcutsConfig::default();
    sc.custom.insert("jump_custom".into(), "ctrl+shift+9".into());
    sc.custom.insert("select-window -t Models".into(), "mod+alt+m".into());
    let validated = impromptu_ui::shortcuts::validate_shortcuts(&sc).expect("valid custom shortcuts");
    assert_eq!(validated.custom.get("jump_custom").map(String::as_str), Some("Ctrl+Shift+9"));
    assert_eq!(validated.custom.get("select-window -t Models").map(String::as_str), Some("Mod+Alt+m"));

    let mut dup = impromptu_ui::shortcuts::ShortcutsConfig::default();
    dup.custom.insert("collide_builtin".into(), "Mod+,".into());
    assert!(impromptu_ui::shortcuts::validate_shortcuts(&dup).is_err());
}

#[tokio::test]
async fn declarative_ui_views_spec_panes_and_custom_shortcuts_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let panes_dir = dir.path().join("panes");
    std::fs::create_dir_all(&panes_dir).expect("mkdir panes");
    let file_view = json!({
        "v": 1, "id": "latency-board", "title": "Latency Board", "layout": "stack",
        "sources": { "nodes": { "rpc": { "endpoint": "/api/state", "rows_path": "nodes" } } },
        "atoms": [{ "kind": "metric_chip", "source": "nodes", "label": "Total Nodes", "unit": "nodes", "explain": "Live count of nodes", "agg": "count", "empty_label": "No nodes" }]
    });
    std::fs::write(panes_dir.join("latency_board.view.json"), file_view.to_string()).unwrap();

    let cfg_path = dir.path().join("config.toml");
    let cfg_toml = format!(
        r#"[panes]
paths = [{panes:?}]
[ui.shortcuts.custom]
"split-window -v -k latency_board" = "Mod+Shift+8"
[ui.commands.open_custom_metrics]
title = "Open Custom Metrics"
kind = "tmux_cmd"
target = "split-window -h -k custom_metrics -T 'Custom Metrics'"
shortcut = "Mod+Shift+9"
[ui.views.latency_board]
v = 1
id = "inline-shadowed"
title = "Inline Shadowed"
layout = "stack"
[ui.views.latency_board.sources.nodes.rpc]
endpoint = "/api/state"
rows_path = "nodes"
[[ui.views.latency_board.atoms]]
kind = "text"
variant = "body"
template = "must not shadow file-backed pane"
[ui.views.custom_metrics]
v = 1
id = "custom-metrics"
title = "Custom Metrics"
layout = "stack"
[ui.views.custom_metrics.sources.items.rpc]
endpoint = "/api/state"
rows_path = "nodes"
[[ui.views.custom_metrics.atoms]]
kind = "metric_chip"
id = "kpi-nodes"
source = "items"
label = "Tracked Metrics"
unit = "rows"
explain = "Total Store rows returned by /api/state"
agg = "count"
empty_label = "No rows"
[[ui.views.custom_metrics.atoms]]
kind = "chart"
id = "line-latency"
source = "items"
label = "Metric Trend"
unit = "ms"
explain = "Sample latency values per node"
chart_type = "line"
x_path = "$row.body.ts"
y_path = "$row.body.latency_ms"
empty_label = "No trend samples"
[[ui.views.custom_metrics.atoms]]
kind = "chart"
id = "bar-latency"
source = "items"
label = "Latency Breakdown"
unit = "ms"
explain = "Per-item latency bar chart"
chart_type = "bar"
x_path = "$row.body.label"
y_path = "$row.body.latency_ms"
empty_label = "No breakdown rows"
[[ui.views.custom_metrics.atoms]]
kind = "table"
id = "tbl-metrics"
source = "items"
row_key = "$row.id"
empty_label = "No rows"
[[ui.views.custom_metrics.atoms.columns]]
key = "label"
label = "Item"
path = "$row.body.label"
[[ui.views.custom_metrics.atoms.columns]]
key = "latency"
label = "Latency"
path = "$row.body.latency_ms"
numeric = true
"#,
        panes = panes_dir.display().to_string(),
    );
    std::fs::write(&cfg_path, cfg_toml).expect("write config.toml");

    let cfg_path_clone = cfg_path.clone();
    let (u, _db, _store) = Ui::start_seeded(
        "decl_ui_comp.db",
        |s, _| {
            let rows = [
                ("alpha", json!(42)),
                ("beta", json!(95)),
                ("gamma", json!(64)),
                ("missing-null", json!(null)),
                ("missing-blank", json!("")),
            ];
            for (idx, (label, ms)) in rows.iter().enumerate() {
                s.commit(
                    &[],
                    &[impromptu_store::CommitOp::PutNode {
                        id: Some(format!("metric-{idx}")),
                        tags: vec!["metric".into()],
                        owner: "bench".into(),
                        body: json!({ "ts": 1_760_000_000_000_i64 + (idx as i64) * 60_000, "label": label, "latency_ms": ms }),
                    }],
                )
                .unwrap();
            }
        },
        move |mut c| {
            c.config_path = Some(cfg_path_clone);
            c
        },
    )
    .await;

    let state_resp = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state_resp.status, 200, "GET /api/state failed: {}", state_resp.body());
    let state_json: serde_json::Value = serde_json::from_str(state_resp.body()).unwrap();
    let widgets = state_json["plugin_widgets"].as_array().expect("plugin_widgets array");
    for kind in ["custom_metrics", "latency_board"] {
        let w = widgets
            .iter()
            .find(|w| w["plugin"] == "local" && w["kind"] == kind)
            .unwrap_or_else(|| panic!("expected local:{kind} in plugin_widgets: {widgets:?}"));
        assert_eq!(w["mode"], "spec");
        assert_eq!(w["spec_url"].as_str(), Some(format!("/widgets/plugins/local/{kind}.spec.json").as_str()));
        let spec_resp = raw_http(u.addr, "GET", &format!("/widgets/plugins/local/{kind}.spec.json"), &[], None).await;
        assert_eq!(spec_resp.status, 200, "spec fetch for {kind} failed: {}", spec_resp.body());
        let verified = verify_view_spec_json(spec_resp.body(), false).unwrap();
        assert_eq!(verified.spec.v, 1);
        if kind == "latency_board" {
            // P1 regression: file-backed pane in [panes].paths must match both /api/state and .spec.json.
            assert_eq!(w["title"], "Latency Board");
            assert_eq!(verified.spec.title, "Latency Board");
        }
    }
    assert_eq!(state_json["shortcuts"]["custom"]["split-window -v -k latency_board"], "Mod+Shift+8");
    assert_eq!(state_json["commands"]["open_custom_metrics"]["shortcut"], "Mod+Shift+9");

    // Real headless Chrome CDP E2E: press custom [ui.commands] shortcut (Ctrl+Shift+9) to mount
    // the declarative [ui.views.custom_metrics] pane, verify <imp-timeseries-chart>, bar chart,
    // KPI chip, and <imp-table> all render live data from /api/state with zero TS/JS.
    let base_url = format!("http://{}", u.addr);
    let py = r##"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

url = sys.argv[1]
chrome = shutil.which("google-chrome") or shutil.which("chromium") or "/usr/bin/google-chrome"
prof = tempfile.mkdtemp(prefix="imp_decl_ui_")
p = subprocess.Popen(
    [chrome, "--headless=new", "--no-sandbox", "--disable-gpu",
     "--remote-debugging-port=0", f"--user-data-dir={prof}", "about:blank"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)

def ws_url():
    pf = os.path.join(prof, "DevToolsActivePort")
    for _ in range(100):
        if os.path.exists(pf):
            port = int(open(pf).read().splitlines()[0])
            for t in json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=2).read()):
                if t.get("type") == "page" and t.get("webSocketDebuggerUrl"):
                    return t["webSocketDebuggerUrl"]
        time.sleep(0.05)
    raise RuntimeError("CDP timeout")

try:
    async def run():
        async with websockets.connect(ws_url(), max_size=32*1024*1024) as ws:
            mid = 0
            errs = []
            async def call(m, params=None):
                nonlocal mid; mid += 1; rid = mid
                await ws.send(json.dumps({"id": rid, "method": m, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("method") == "Runtime.exceptionThrown":
                        errs.append(msg.get("params", {}))
                    if msg.get("id") == rid:
                        return msg.get("result", {})
            async def ev(expr):
                r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                return r.get("result", {}).get("value")

            await call("Page.enable"); await call("Runtime.enable")
            await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 840, "deviceScaleFactor": 1, "mobile": False})
            await call("Page.navigate", {"url": url})
            for _ in range(80):
                if await ev("Boolean(window.IMP_SHORTCUTS && window.IMP_COMMANDS && document.querySelector('#stage'))"):
                    break
                await asyncio.sleep(0.1)
            await asyncio.sleep(0.5)

            # 1) Fire [ui.commands.open_custom_metrics] shortcut (Ctrl+Shift+9) directly via keydown.
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 10, "key": "(", "code": "Digit9", "windowsVirtualKeyCode": 57})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 10, "key": "(", "code": "Digit9", "windowsVirtualKeyCode": 57})

            res = None
            for _ in range(80):
                res = await ev("""(() => {
                    const root = document.querySelector('[data-pane-kind="custom_metrics"] .imp-viewspec');
                    if (!root) return null;
                    const tsSvg = root.querySelector('imp-timeseries-chart svg');
                    const bars = root.querySelectorAll('.imp-viewspec-bars .imp-viewspec-bar-row').length;
                    const tblRows = root.querySelectorAll('imp-table tbody tr').length;
                    const kpiVal = root.querySelector('.imp-viewspec-metric-val')?.textContent?.trim() || '';
                    return { mounted: true, hasTsSvg: Boolean(tsSvg), bars, tblRows, kpiVal };
                })()""")
                if res and res.get("hasTsSvg") and res.get("bars", 0) >= 3 and res.get("tblRows", 0) >= 3:
                    break
                await asyncio.sleep(0.1)

            if not (res and res.get("mounted")):
                diag = await ev("""(() => ({
                    shortcuts: window.IMP_SHORTCUTS?.get?.(),
                    panes: Array.from(document.querySelectorAll('#stage [data-pane-kind]')).map(el => ({
                        kind: el.getAttribute('data-pane-kind'),
                        text: (el.textContent || '').slice(0, 140),
                    })),
                    hasCustomWidget: typeof window.TMUX_WIDGETS?.custom_metrics,
                }))()""")
                raise AssertionError(f"custom_metrics ViewSpec pane did not mount via Ctrl+Shift+9: res={res} diag={diag} errs={errs}")
            assert res.get("hasTsSvg"), f"Expected <imp-timeseries-chart> SVG: {res}"
            assert res.get("bars") == 3, f"Expected exactly 3 numeric bars (null/blank rows skipped, not 0): {res}"
            assert res.get("tblRows") == 5, f"Expected 5 table rows: {res}"
            assert res.get("kpiVal") == "5", f"Expected KPI count=5: {res}"

            # P0 client-side regression: tainted ViewSpec must NOT fire plugin POST RPCs on mount.
            tainted_rpc_calls = await ev("""(async () => {
                let calls = 0; const orig = window.fetch;
                window.fetch = (...a) => { if (String(a[0] || '').includes('/api/plugins/widgets/')) calls += 1; return orig(...a); };
                try {
                    const mod = await import('/core/view_spec.js');
                    const host = document.createElement('div'); document.body.appendChild(host);
                    const h = mod.mountViewSpec(host, {
                        tainted: true,
                        spec: { v: 1, id: 'tainted-rpc', title: 'Tainted RPC', layout: 'stack',
                            sources: { s: { rpc: { plugin: 'p', kind: 'k', action: 'mutate', poll_ms: 1000 } } },
                            atoms: [{ kind: 'text', variant: 'body', template: 'guard' }] },
                    });
                    await new Promise(r => setTimeout(r, 150));
                    h.destroy(); host.remove();
                    return calls;
                } finally { window.fetch = orig; }
            })()""")
            assert tainted_rpc_calls == 0, f"Tainted ViewSpec fired {tainted_rpc_calls} plugin POST RPC(s)"

            # 2) Fire [ui.shortcuts.custom] direct tmux command shortcut (Ctrl+Shift+8) for standalone latency_board.view.json.
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 10, "key": "*", "code": "Digit8", "windowsVirtualKeyCode": 56})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 10, "key": "*", "code": "Digit8", "windowsVirtualKeyCode": 56})
            board_ok = False
            for _ in range(60):
                board_ok = bool(await ev("Boolean(document.querySelector('[data-pane-kind=\"latency_board\"] .imp-viewspec .imp-viewspec-metric-val'))"))
                if board_ok:
                    break
                await asyncio.sleep(0.1)
            assert board_ok, "Standalone latency_board.view.json did not mount via [ui.shortcuts.custom] Ctrl+Shift+8"
            assert not errs, f"Unexpected JS errors: {errs}"
            print("DECL_UI_COMP_CDP_PASS", json.dumps(res))

    asyncio.run(run())
finally:
    p.terminate()
    try: p.wait(timeout=5)
    except Exception: p.kill()
    shutil.rmtree(prof, ignore_errors=True)
"##;
    let Some(out) = run_cdp_python_script(py, &[&base_url]).await else {
        eprintln!("skipping declarative UI composition CDP test (chrome or websockets unavailable)");
        u.end().await;
        return;
    };
    assert!(
        out.status.success(),
        "Declarative UI composition CDP test failed!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("DECL_UI_COMP_CDP_PASS"));
    u.end().await;
}

#[tokio::test]
async fn plugin_commands_inline_widget_spec_and_tmux_bind_key_wire_end_to_end() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let plug_dir = tmp.path().join("myplug");
    std::fs::create_dir_all(&plug_dir).expect("mkdir myplug");
    std::fs::write(
        plug_dir.join("plugin.toml"),
        r#"
name = "myplug"
version = "0.1.0"

[[widgets]]
kind = "inline_summary"
title = "Inline Summary"
mode = "spec"

[widgets.spec]
v = 1
id = "inline-summary"
title = "Inline Summary"
layout = "stack"

[widgets.spec.sources.items.read.Nodes]
tags = ["metric"]
limit = 10

[[widgets.spec.atoms]]
kind = "metric_chip"
source = "items"
label = "Inline Metrics"
unit = "rows"
explain = "Total inline metric nodes"
agg = "count"
empty_label = "No rows"

[[commands]]
id = "plug_open_inline"
title = "Open Inline Summary"
kind = "split_pane"
target = "inline_summary"
shortcut = "Mod+Shift+7"

[[commands]]
id = "override_me"
title = "Plugin Default Title"
kind = "tmux_cmd"
target = "list-windows"

[[commands]]
id = "myplug.dotted"
title = "Dotted Plugin Command"
kind = "tmux_cmd"
target = "list-windows"

[[commands]]
id = "a_plugin_cmd"
title = "Alpha Plugin Chord Steal Guard"
kind = "tmux_cmd"
target = "list-windows"
shortcut = "Mod+Shift+5"
"#,
    )
    .expect("write plugin.toml");

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = ["{plug}"]

[plugins.myplug]
allow = ["widgets", "layouts"]

[ui.commands.override_me]
title = "User Overridden Title"
kind = "tmux_cmd"
target = "list-windows"

[ui.commands.z_user_cmd]
title = "User Claims Shift+5"
kind = "tmux_cmd"
target = "list-windows"
shortcut = "Mod+Shift+5"
"#,
            plug = plug_dir.display()
        ),
    )
    .expect("write config.toml");

    let cfg_path_clone = cfg_path.clone();
    let (u, _db, _store) = Ui::start_seeded(
        "track3_wiring.db",
        |s, _| {
            s.commit(
                &[],
                &[impromptu_store::CommitOp::PutNode {
                    id: Some("m-1".into()),
                    tags: vec!["metric".into()],
                    owner: "bench".into(),
                    body: json!({ "label": "ok", "latency_ms": 10 }),
                }],
            )
            .unwrap();
        },
        move |mut c| {
            c.config_path = Some(cfg_path_clone);
            c
        },
    )
    .await;

    // 1. Verify /api/state projects WidgetDescriptor.spec -> spec_url AND merges [[commands]]
    // with [ui.commands] taking precedence on ID collision.
    let state_resp = raw_http(u.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state_resp.status, 200, "GET /api/state failed: {}", state_resp.body());
    let state_json: serde_json::Value = serde_json::from_str(state_resp.body()).unwrap();
    let widgets = state_json["plugin_widgets"].as_array().unwrap();
    let pw = widgets
        .iter()
        .find(|w| w["plugin"] == "myplug" && w["kind"] == "inline_summary")
        .unwrap_or_else(|| panic!("missing myplug:inline_summary in {widgets:?}"));
    assert_eq!(pw["mode"], "spec");
    assert_eq!(pw["spec_url"], "/widgets/plugins/myplug/inline_summary.spec.json");

    let spec_resp =
        raw_http(u.addr, "GET", "/widgets/plugins/myplug/inline_summary.spec.json", &[], None).await;
    assert_eq!(spec_resp.status, 200, "inline spec fetch failed: {}", spec_resp.body());
    let spec_json: serde_json::Value = serde_json::from_str(spec_resp.body()).unwrap();
    assert_eq!(spec_json["id"], "inline-summary");

    assert_eq!(state_json["commands"]["plug_open_inline"]["target"], "inline_summary");
    assert_eq!(state_json["commands"]["plug_open_inline"]["shortcut"], "Mod+Shift+7");
    assert_eq!(state_json["commands"]["override_me"]["title"], "User Overridden Title");
    assert_eq!(state_json["commands"]["myplug.dotted"]["title"], "Dotted Plugin Command");
    assert!(
        state_json["commands"]["a_plugin_cmd"].get("shortcut").is_none(),
        "plugin shortcut must be suppressed when [ui.commands.z_user_cmd] claims the same chord: {}",
        state_json["commands"]["a_plugin_cmd"]
    );
    assert_eq!(state_json["commands"]["z_user_cmd"]["shortcut"], "Mod+Shift+5");

    // 2. Verify .tmux bind-key / unbind-key persists on TmuxState.bindings via /tmux/api/cmd.
    let bind_resp = raw_http(
        u.addr,
        "POST",
        "/tmux/api/cmd",
        &[("content-type", "application/json")],
        Some(r#"{"cmd":"bind-key -T \"Open Tasks Split\" \"Mod+Shift+6\" \"split-window -h -k tasks\""}"#),
    )
    .await;
    assert_eq!(bind_resp.status, 200, "bind-key failed: {}", bind_resp.body());
    let bind_json: serde_json::Value = serde_json::from_str(bind_resp.body()).unwrap();
    assert_eq!(bind_json["state"]["bindings"]["Mod+Shift+6"]["command"], "split-window -h -k tasks");

    // 3. CDP browser verification: Ctrl+Shift+7 mounts plugin inline ViewSpec; Ctrl+Shift+6 fires
    // .tmux bind-key; unbind-key removes the binding cleanly.
    let base_url = format!("http://{}", u.addr);
    let py = r##"
import asyncio, json, os, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base_url = sys.argv[1]
chrome = shutil.which("google-chrome") or shutil.which("chromium") or shutil.which("chromium-browser")
assert chrome, "chrome binary missing"
prof = tempfile.mkdtemp(prefix="imp_cdp_t3_")
p = subprocess.Popen(
    [chrome, "--headless=new", "--no-sandbox", "--disable-gpu", "--remote-debugging-port=0",
     f"--user-data-dir={prof}", "about:blank"],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
)
try:
    ws_url = None
    for _ in range(50):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{p.pid}" if False else "about:blank", timeout=0.2):
                pass
        except Exception:
            pass
        # Read DevToolsActivePort from profile
        port_file = os.path.join(prof, "DevToolsActivePort")
        if os.path.exists(port_file):
            port = open(port_file).read().splitlines()[0].strip()
            with urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list", timeout=1) as r:
                tabs = json.loads(r.read().decode())
                for t in tabs:
                    if t.get("webSocketDebuggerUrl"):
                        ws_url = t["webSocketDebuggerUrl"]
                        break
        if ws_url:
            break
        time.sleep(0.1)
    assert ws_url, "CDP websocket never became ready"

    async def run():
        async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
            seq = 0
            errs = []
            async def call(method, params=None):
                nonlocal seq
                seq += 1
                rid = seq
                await ws.send(json.dumps({"id": rid, "method": method, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("method") == "Runtime.exceptionThrown":
                        errs.append(msg.get("params", {}))
                    if msg.get("id") == rid:
                        return msg.get("result", {})
            async def ev(expr):
                r = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                return r.get("result", {}).get("value")

            await call("Page.enable"); await call("Runtime.enable")
            await call("Emulation.setDeviceMetricsOverride", {"width": 1280, "height": 840, "deviceScaleFactor": 1, "mobile": False})
            await call("Page.navigate", {"url": base_url})
            for _ in range(80):
                if await ev("Boolean(window.IMP_SHORTCUTS && window.IMP_COMMANDS && window.IMP_TMUX_STATE && document.querySelector('#stage'))"):
                    break
                await asyncio.sleep(0.1)
            await asyncio.sleep(0.5)

            # A) Ctrl+Shift+7 fires plugin.toml [[commands]] -> mounts inline_summary ViewSpec!
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 10, "key": "&", "code": "Digit7", "windowsVirtualKeyCode": 55})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 10, "key": "&", "code": "Digit7", "windowsVirtualKeyCode": 55})
            inline_val = None
            for _ in range(60):
                inline_val = await ev("document.querySelector('[data-pane-kind=\"inline_summary\"] .imp-viewspec-metric-val')?.textContent?.trim() || null")
                if inline_val:
                    break
                await asyncio.sleep(0.1)
            assert inline_val == "1", f"Expected inline_summary KPI=1 via plugin [[commands]], got {inline_val!r}"

            # B) Ctrl+Shift+6 fires .tmux bind-key -> mounts tasks split!
            await call("Input.dispatchKeyEvent", {"type": "keyDown", "modifiers": 10, "key": "^", "code": "Digit6", "windowsVirtualKeyCode": 54})
            await call("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": 10, "key": "^", "code": "Digit6", "windowsVirtualKeyCode": 54})
            tasks_ok = False
            for _ in range(60):
                tasks_ok = bool(await ev("Boolean(document.querySelector('[data-pane-kind=\"tasks\"]'))"))
                if tasks_ok:
                    break
                await asyncio.sleep(0.1)
            assert tasks_ok, "Expected tasks pane to mount via .tmux bind-key Ctrl+Shift+6"

            # C) Palette providers expose both .tmux bind-key and plugin.toml [[commands]].
            items_tmux = await ev("(async () => (await window.IMP_COMMANDS.listCommands('Open Tasks Split')).map(i => i.title))()")
            assert "Open Tasks Split" in (items_tmux or []), f"Expected binding in palette: {items_tmux}"
            items_plug = await ev("(async () => (await window.IMP_COMMANDS.listCommands('Open Inline Summary')).map(i => i.title))()")
            assert "Open Inline Summary" in (items_plug or []), f"Expected plugin command in palette: {items_plug}"
            assert not errs, f"Unexpected JS errors: {errs}"
            print("TRACK3_CDP_PASS")

    asyncio.run(run())
finally:
    p.terminate()
    try: p.wait(timeout=5)
    except Exception: p.kill()
    shutil.rmtree(prof, ignore_errors=True)
"##;
    if let Some(out) = run_cdp_python_script(py, &[&base_url]).await {
        assert!(
            out.status.success(),
            "Track 3 CDP test failed!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("TRACK3_CDP_PASS"));
    } else {
        eprintln!("skipping Track 3 CDP test (chrome or websockets unavailable)");
    }

    let unbind_resp = raw_http(
        u.addr,
        "POST",
        "/tmux/api/cmd",
        &[("content-type", "application/json")],
        Some(r#"{"cmd":"unbind-key \"Mod+Shift+6\""}"#),
    )
    .await;
    assert_eq!(unbind_resp.status, 200);
    let unbind_json: serde_json::Value = serde_json::from_str(unbind_resp.body()).unwrap();
    assert!(unbind_json["state"]["bindings"].get("Mod+Shift+6").is_none());

    u.end().await;
}

#[tokio::test]
async fn view_spec_feed_atom_renders_imp_feed_and_zero_flicker_on_sse_heartbeat() {
    if !common::require_chrome_or_skip(
        "view_spec_feed_atom_renders_imp_feed_and_zero_flicker_on_sse_heartbeat",
    ) {
        return;
    }

    let (u, _db, _store) = Ui::start_seeded(
        "view_spec_feed_zero_flicker.db",
        |store, _| {
            let caller = impromptu_store::human_caller();
            for (id, sender, space, snippet, status) in [
                ("m-1", "Alice", "Eng Core", "Please review @alex the cache CL", "unread"),
                ("m-2", "Bob", "Impromptu", "Merged fix for @alex", "read"),
            ] {
                store
                    .node_put(
                        &caller,
                        impromptu_store::NodePutReq {
                            id: Some(id.into()),
                            tags: vec!["chat_mention".into()],
                            body: json!({
                                "sender": sender,
                                "space_label": space,
                                "date": "2:10 PM PT",
                                "snippet": snippet,
                                "status": status,
                            }),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
        },
        |c| c,
    )
    .await;

    let spec = json!({
        "v": 1,
        "id": "team-mentions-feed",
        "title": "Team Chat Mentions",
        "layout": "split",
        "sources": {
            "mentions": { "read": { "Nodes": { "tags": ["chat_mention"], "limit": 50 } } }
        },
        "atoms": [
            {
                "kind": "feed",
                "region": "main",
                "source": "mentions",
                "row_key": "$row.id",
                "author": "$row.body.sender",
                "timestamp": "$row.body.date",
                "body": "$row.body.snippet",
                "role": "$row.body.space_label",
                "chips": ["$row.body.status"],
                "unread": "$row.body.status",
                "empty_label": "No mentions yet",
                "select_as": "mention"
            },
            {
                "kind": "kv",
                "region": "detail",
                "title": "Mention Detail",
                "bind": "$selected",
                "empty_label": "Select a mention",
                "fields": [
                    { "label": "Sender", "path": "$selected.body.sender" },
                    { "label": "Space", "path": "$selected.body.space_label" },
                    { "label": "Message", "path": "$selected.body.snippet" }
                ]
            }
        ]
    });
    impromptu_ui::surface_verify::verify_view_spec_json(&spec.to_string(), false)
        .expect("feed ViewSpec must verify cleanly");

    let spec_json_str = spec.to_string();
    let base_url = format!("http://{}", u.addr);

    let py = r##"
import asyncio, json, shutil, subprocess, sys, tempfile, time, urllib.request
import websockets

base, spec_raw = sys.argv[1], sys.argv[2]
prof = tempfile.mkdtemp(prefix="imp_vs_feed_")
p = subprocess.Popen(
    ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
     "--remote-debugging-port=0", f"--user-data-dir={prof}", base],
    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
)
try:
    port = None
    for _ in range(50):
        try:
            port = int(open(f"{prof}/DevToolsActivePort").read().splitlines()[0])
            break
        except Exception:
            time.sleep(0.1)
    assert port
    pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
    ws_url = next(x["webSocketDebuggerUrl"] for x in pages if x.get("type") == "page")

    def post_json(path, payload):
        req = urllib.request.Request(
            f"{base}{path}",
            data=json.dumps(payload).encode(),
            headers={"Content-Type": "application/json", "Origin": base},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=5) as resp:
            return json.loads(resp.read())

    async def run():
        async with websockets.connect(ws_url, max_size=8*1024*1024) as ws:
            seq = 0
            async def call(m, params=None):
                nonlocal seq
                seq += 1
                my = seq
                await ws.send(json.dumps({"id": my, "method": m, "params": params or {}}))
                while True:
                    msg = json.loads(await ws.recv())
                    if msg.get("id") == my:
                        return msg.get("result", {})
            async def ev(expr):
                r = await call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
                return r.get("result", {}).get("value")

            await call("Runtime.enable")
            for _ in range(50):
                if await ev("Boolean(window.IMP && window.IMP_TMUX)"):
                    break
                await asyncio.sleep(0.1)

            mounted = await ev(f"""(async () => {{
                const mod = await import('/core/view_spec.js');
                const host = document.createElement('div');
                host.id = 'feedTestHost';
                document.body.appendChild(host);
                window.__feedHandle = mod.mountViewSpec(host, {{ spec: {spec_raw} }});
                await window.__feedHandle.refresh();
                for (let i = 0; i < 40; i++) {{
                    if (host.querySelectorAll('imp-feed article.imp-feed-item').length === 2) break;
                    await new Promise(r => setTimeout(r, 50));
                }}
                window.__feedEl = host.querySelector('imp-feed');
                const items = Array.from(host.querySelectorAll('imp-feed article.imp-feed-item'));
                if (items[0]) items[0].click();
                await new Promise(r => setTimeout(r, 50));
                return {{
                    count: items.length,
                    hasUnread: Boolean(host.querySelector('imp-feed article.imp-feed-item.is-unread')),
                    text: host.textContent || '',
                }};
            }})()""")
            assert mounted["count"] == 2, mounted
            assert mounted["hasUnread"], mounted
            assert "Alice" in mounted["text"] and "Please review @alex" in mounted["text"], mounted
            assert "Eng Core" in mounted["text"], mounted

            # Wait for initial entrance stage animation (~350ms) to finish before observing steady-state SSE.
            await asyncio.sleep(0.5)
            # Observe #feedTestHost across unrelated Store SSE mutations -> expect 0 DOM flicker.
            await ev("""(() => {
                window.__feedMuts = 0;
                window.__feedMutLog = [];
                const obs = new MutationObserver((list) => {
                    window.__feedMuts += list.length;
                    for (const r of list) {
                        window.__feedMutLog.push({ t: r.type, tag: r.target.tagName, attr: r.attributeName, add: r.addedNodes.length, rem: r.removedNodes.length });
                    }
                });
                obs.observe(document.getElementById('feedTestHost'), { childList: true, subtree: true, attributes: true });
                window.__feedObs = obs;
            })()""")
            post_json("/api/node", {"tags": ["note"], "body": {"text": "unrelated noise 1"}})
            post_json("/api/event", {"kind": "agent.heartbeat", "target": "chat"})
            await asyncio.sleep(0.6)
            muts_res = await ev("(() => { window.__feedObs.disconnect(); return { n: window.__feedMuts, log: window.__feedMutLog }; })()")
            assert muts_res["n"] == 0, f"Unrelated SSE events flickered <imp-feed> DOM: {muts_res}"

            # Append a new chat_mention node -> <imp-feed> reconciles in place without replacing element.
            post_json("/api/node", {
                "id": "m-3",
                "tags": ["chat_mention"],
                "body": {"sender": "Carol", "space_label": "Design", "date": "2:25 PM PT", "snippet": "Ping @alex", "status": "unread"}
            })
            updated = await ev("""(async () => {
                for (let i = 0; i < 40; i++) {
                    if (document.querySelectorAll('#feedTestHost imp-feed article.imp-feed-item').length === 3) break;
                    await new Promise(r => setTimeout(r, 50));
                }
                const host = document.getElementById('feedTestHost');
                const feedEl = host.querySelector('imp-feed');
                return {
                    count: host.querySelectorAll('imp-feed article.imp-feed-item').length,
                    sameFeedEl: feedEl === window.__feedEl,
                    hasCarol: (host.textContent || '').includes('Carol'),
                };
            })()""")
            assert updated["count"] == 3 and updated["sameFeedEl"] and updated["hasCarol"], updated
            print("FEED_ZERO_FLICKER_PASS")

    asyncio.run(run())
finally:
    p.terminate()
    try: p.wait(timeout=5)
    except Exception: p.kill()
    shutil.rmtree(prof, ignore_errors=True)
"##;

    if let Some(out) = run_cdp_python_script(py, &[&base_url, &spec_json_str]).await {
        assert!(
            out.status.success(),
            "Feed zero-flicker CDP test failed!\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("FEED_ZERO_FLICKER_PASS"));
    } else {
        eprintln!("skipping feed CDP test (chrome or websockets unavailable)");
    }

    u.end().await;
}
