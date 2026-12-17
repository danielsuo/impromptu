//! Chrome CDP regression tests for the recursive collapsible Settings tree,
//! global & per-node Expand/Collapse All, live Settings search, Settings window
//! navigation dedup/split-window active state, and zero console errors at 1920x2092.

mod common;

use common::*;

fn seed_settings_config(tmp_dir: &std::path::Path) -> std::path::PathBuf {
    let cfg_path = tmp_dir.join("config.toml");
    let primary_db = tmp_dir.join("primary.db");
    let store_db = tmp_dir.join("store.db");
    let toml = format!(
        r#"
[store]
path = "{store}"

[[stores]]
alias = "primary"
path = "{primary}"

[ui]
stale_after_secs = 120
developer_mode = false

[ui.shortcuts]
leader = "Space"

[ui.commands.custom_echo]
title = "Custom Echo"
command = "echo hello"

[plugins]
roots = []

[plugins.demo]
enabled = true

[models.entries.alpha]
provider = "local"
"#,
        store = store_db.display(),
        primary = primary_db.display(),
    );
    std::fs::write(&cfg_path, toml).expect("write test config.toml");
    cfg_path
}

// Keep functional CDP tests parallel while isolating strict wall-clock latency
// budget tests from sibling 1920x2092 headless Chrome CPU/compositor contention.
static SETTINGS_CDP_GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

async fn run_settings_cdp(url: &str, label: &str, body_py: &str) {
    let _guard = SETTINGS_CDP_GATE.read().await;
    run_settings_cdp_inner(url, label, body_py).await;
}

async fn run_settings_cdp_exclusive(url: &str, label: &str, body_py: &str) {
    let _guard = SETTINGS_CDP_GATE.write().await;
    run_settings_cdp_inner(url, label, body_py).await;
}

async fn run_settings_cdp_inner(url: &str, label: &str, body_py: &str) {
    let indented =
        body_py.lines().map(|l| format!("                {l}")).collect::<Vec<_>>().join("\n");
    let py = format!(
        r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request
try:
    import websockets
except Exception:
    sys.exit(77)

URL = sys.argv[1]
SHOTS_DIR = os.environ.get("IMP_CAPTURE_SHOTS_DIR", "")

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{{os.getuid()}}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            "/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={{udir}}", "--window-size=1920,2092", URL,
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
                console_errs = []
                log_errs = []
                http_errs = []
                async def call(method, params=None):
                    nonlocal mid
                    mid += 1
                    rid = mid
                    await ws.send(json.dumps({{"id": rid, "method": method, "params": params or {{}}}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        elif m == "Runtime.consoleAPICalled":
                            p = msg.get("params") or {{}}
                            if p.get("type") == "error":
                                console_errs.append(p)
                        elif m == "Log.entryAdded":
                            entry = (msg.get("params") or {{}}).get("entry") or {{}}
                            if entry.get("level") == "error":
                                log_errs.append(entry)
                        elif m == "Network.responseReceived":
                            resp = (msg.get("params") or {{}}).get("response") or {{}}
                            if int(resp.get("status") or 0) >= 400:
                                http_errs.append({{"url": resp.get("url"), "status": resp.get("status")}})
                        if msg.get("id") == rid:
                            if "error" in msg:
                                raise RuntimeError(msg["error"])
                            return msg["result"]

                async def eval_js(expr):
                    r = await call("Runtime.evaluate", {{
                        "expression": expr,
                        "awaitPromise": True,
                        "returnByValue": True,
                    }})
                    assert "exceptionDetails" not in r, f"JS exception: {{r}}"
                    return r["result"].get("value")

                def is_transient_nav_err(exc):
                    err = exc.args[0] if exc.args else None
                    if not isinstance(err, dict) or err.get("code") != -32000:
                        return False
                    msg = str(err.get("message") or "")
                    return any(s in msg for s in (
                        "Inspected target navigated or closed",
                        "Execution context was destroyed",
                        "Cannot find context",
                    ))

                await call("Runtime.enable")
                await call("Page.enable")
                await call("Log.enable")
                await call("Network.enable")

                ready = False
                for _ in range(80):
                    try:
                        ready = await eval_js("Boolean(document.documentElement.getAttribute('data-imp-boot') === 'ready' && window.IMP?.state?.() && document.getElementById('settingsBtn'))")
                    except RuntimeError as exc:
                        if not is_transient_nav_err(exc):
                            raise
                        ready = False
                    if ready:
                        break
                    await asyncio.sleep(0.1)
                assert ready, "UI shell not ready"

{indented}

                fb_errs = await eval_js("(() => window.IMP_FEEDBACK?.context?.()?.errors || [])()")
                assert not errs, f"Runtime exceptions ({label}): {{errs}}"
                assert not console_errs, f"Console errors ({label}): {{console_errs}}"
                assert not log_errs, f"Log errors ({label}): {{log_errs}}"
                assert not http_errs, f"HTTP >= 400 errors ({label}): {{http_errs}}"
                assert not fb_errs, f"Feedback error ring non-empty ({label}): {{fb_errs}}"
        finally:
            proc.terminate()
            proc.wait(timeout=5)

asyncio.run(main())
"#,
        label = label,
        indented = indented,
    );

    let Some(out) = run_cdp_python_script(&py, &[url]).await else {
        eprintln!("skipping CDP test ({label}): chrome or python3 websockets unavailable");
        return;
    };
    assert!(
        out.status.success(),
        "CDP ({label}) failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn settings_collapsible_tree_search_and_nav_dedup_cdp() {
    let cfg_tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(cfg_tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "settings_widget_test.db",
        |store, _db| {
            upsert_agent(store, "lead", "lead", None, Some(json!({ "model": "alpha" })), None);
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let cfg_json = u.req("GET", "/api/config", None, 200).await;
    assert!(cfg_json["ok"].as_bool() == Some(true), "GET /api/config failed: {cfg_json}");
    let url = format!("http://127.0.0.1:{}/?theme=dark", u.addr.port());

    let py = r#"
# 1. Rapid concurrent IMP_OPEN_SETTINGS calls must open only 1 Settings window (no duplicate tabs)
dedup = await eval_js("""(async () => {
  await Promise.all([window.IMP_OPEN_SETTINGS(), window.IMP_OPEN_SETTINGS()]);
  for (let i = 0; i < 30; i++) {
    if (document.querySelector('#stage [data-pane-kind="settings"] [data-config-section="ui"]')) break;
    await new Promise((r) => setTimeout(r, 80));
  }
  const tabs = Array.from(document.querySelectorAll('.w-window-bar .w-win-tab[data-window-id]')).map((t) => (t.textContent || '').trim());
  const tmuxSnap = window.IMP_TMUX_STATE?.()?.state;
  const sess = (tmuxSnap?.sessions || []).find((s) => s.id === tmuxSnap?.active_session) || tmuxSnap?.sessions?.[0];
  const wins = sess?.windows || [];
  const settingsWins = wins.filter((w) => (w.name || '').toLowerCase() === 'settings');
  return {
    settingsWinCount: settingsWins.length,
    settingsTabCount: tabs.filter((t) => t === 'Settings').length,
    activeBtn: document.getElementById('settingsBtn')?.classList.contains('active'),
  };
})()""")
assert dedup["settingsWinCount"] == 1, f"Expected 1 Settings window, got {dedup}"
assert dedup["settingsTabCount"] == 1, f"Expected 1 Settings tab, got {dedup}"
assert dedup["activeBtn"] is True, f"Expected #settingsBtn active: {dedup}"

# 2. All sections and subsections are collapsed by default
initial = await eval_js("""(() => {
  const sections = Array.from(document.querySelectorAll('[data-widget="settings"] [data-config-section]'));
  const expanded = sections.filter((el) => el.getAttribute('data-collapsed') === '0' || el.querySelector(':scope > .w-settings-section-hdr [data-action="section-toggle"]')?.getAttribute('aria-expanded') === 'true');
  const uiSec = document.querySelector('[data-widget="settings"] [data-config-section="ui"]');
  const uiBody = uiSec?.querySelector(':scope > .w-settings-section-body');
  const staleInput = document.querySelector('[data-widget="settings"] [data-config-field="ui.stale_after_secs"]');
  const nestedEcho = document.querySelector('[data-widget="settings"] [data-config-section="ui.commands.custom_echo"]');
  return {
    sectionCount: sections.length,
    expandedCount: expanded.length,
    hasUi: Boolean(uiSec),
    hasNestedEcho: Boolean(nestedEcho),
    uiBodyHidden: Boolean(uiBody && (uiBody.hidden || uiBody.getBoundingClientRect().height === 0)),
    staleStillMounted: Boolean(staleInput),
    staleRectH: staleInput ? staleInput.getBoundingClientRect().height : -1,
    hasSearchInput: Boolean(document.querySelector('[data-widget="settings"] [data-settings-search="1"]')),
    hasExpandAll: Boolean(document.querySelector('[data-widget="settings"] [data-action="settings-expand-all"]')),
    hasCollapseAll: Boolean(document.querySelector('[data-widget="settings"] [data-action="settings-collapse-all"]')),
  };
})()""")
assert initial["sectionCount"] >= 8, f"Expected sections rendered: {initial}"
assert initial["hasUi"] and initial["hasNestedEcho"], f"Expected recursive nested section ui.commands.custom_echo: {initial}"
assert initial["expandedCount"] == 0, f"All sections must be collapsed by default: {initial}"
assert initial["uiBodyHidden"], f"Collapsed [ui] body must be hidden: {initial}"
assert initial["staleStillMounted"] and initial["staleRectH"] == 0, f"Fields stay mounted in DOM while hidden when collapsed: {initial}"
assert initial["hasSearchInput"] and initial["hasExpandAll"] and initial["hasCollapseAll"], f"Missing toolbar controls: {initial}"

# 3. Single toggle expands node only (children remain collapsed); collapsing parent recursively collapses children
rec = await eval_js("""(() => {
  const toggle = (sec) => document.querySelector(`[data-widget="settings"] [data-config-section="${sec}"] > .w-settings-section-hdr [data-action="section-toggle"]`).click();
  const isExpanded = (sec) => document.querySelector(`[data-widget="settings"] [data-config-section="${sec}"]`)?.getAttribute('data-collapsed') === '0';
  toggle('ui');
  const afterExpandUi = { ui: isExpanded('ui'), cmds: isExpanded('ui.commands'), echo: isExpanded('ui.commands.custom_echo'), shortcuts: isExpanded('ui.shortcuts') };
  toggle('ui.commands');
  toggle('ui.commands.custom_echo');
  const afterExpandDeep = { ui: isExpanded('ui'), cmds: isExpanded('ui.commands'), echo: isExpanded('ui.commands.custom_echo') };
  toggle('ui'); // collapse parent recursively
  const afterCollapseUi = { ui: isExpanded('ui'), cmds: isExpanded('ui.commands'), echo: isExpanded('ui.commands.custom_echo') };
  toggle('ui'); // re-expand parent: children must remain collapsed
  const afterReexpandUi = { ui: isExpanded('ui'), cmds: isExpanded('ui.commands'), echo: isExpanded('ui.commands.custom_echo') };
  toggle('ui');
  return { afterExpandUi, afterExpandDeep, afterCollapseUi, afterReexpandUi };
})()""")
assert rec["afterExpandUi"] == {"ui": True, "cmds": False, "echo": False, "shortcuts": False}, rec
assert rec["afterExpandDeep"] == {"ui": True, "cmds": True, "echo": True}, rec
assert rec["afterCollapseUi"] == {"ui": False, "cmds": False, "echo": False}, rec
assert rec["afterReexpandUi"] == {"ui": True, "cmds": False, "echo": False}, rec

# 4. Per-node Expand/Collapse subtree controls on [ui]
per_node = await eval_js("""(() => {
  const isExpanded = (sec) => document.querySelector(`[data-widget="settings"] [data-config-section="${sec}"]`)?.getAttribute('data-collapsed') === '0';
  const uiSec = document.querySelector('[data-widget="settings"] [data-config-section="ui"]');
  const expBtn = uiSec.querySelector(':scope > .w-settings-section-hdr [data-action="section-expand-subtree"]');
  const colBtn = uiSec.querySelector(':scope > .w-settings-section-hdr [data-action="section-collapse-subtree"]');
  if (!expBtn || !colBtn) return { missing: true };
  expBtn.click();
  const expandedState = {
    ui: isExpanded('ui'),
    cmds: isExpanded('ui.commands'),
    echo: isExpanded('ui.commands.custom_echo'),
    shortcuts: isExpanded('ui.shortcuts'),
    plugins: isExpanded('plugins'),
  };
  colBtn.click();
  const collapsedState = {
    ui: isExpanded('ui'),
    cmds: isExpanded('ui.commands'),
    echo: isExpanded('ui.commands.custom_echo'),
    shortcuts: isExpanded('ui.shortcuts'),
  };
  return { missing: false, expandedState, collapsedState };
})()""")
assert not per_node.get("missing"), f"Missing per-node Expand/Collapse controls on [ui]: {per_node}"
assert per_node["expandedState"] == {"ui": True, "cmds": True, "echo": True, "shortcuts": True, "plugins": False}, per_node
assert per_node["collapsedState"] == {"ui": False, "cmds": False, "echo": False, "shortcuts": False}, per_node

# 5. Global Expand All / Collapse All
global_toggle = await eval_js("""(() => {
  const allSecs = () => Array.from(document.querySelectorAll('[data-widget="settings"] [data-config-section]'));
  document.querySelector('[data-widget="settings"] [data-action="settings-expand-all"]').click();
  const expandedCount = allSecs().filter((el) => el.getAttribute('data-collapsed') === '0').length;
  document.querySelector('[data-widget="settings"] [data-action="settings-collapse-all"]').click();
  const collapsedCount = allSecs().filter((el) => el.getAttribute('data-collapsed') === '1').length;
  return { total: allSecs().length, expandedCount, collapsedCount };
})()""")
assert global_toggle["expandedCount"] == global_toggle["total"], global_toggle
assert global_toggle["collapsedCount"] == global_toggle["total"], global_toggle

# 6. Live Settings Search: auto-expands matching parents/children, filters unmatched, empty state & clear restores pre-search collapsed state
search_res = await eval_js("""(() => {
  const inp = document.querySelector('[data-widget="settings"] [data-settings-search="1"]');
  const setSearch = (q) => {
    inp.value = q;
    inp.dispatchEvent(new Event('input', { bubbles: true }));
  };
  setSearch('custom_echo');
  const echoSec = document.querySelector('[data-widget="settings"] [data-config-section="ui.commands.custom_echo"]');
  const uiSec = document.querySelector('[data-widget="settings"] [data-config-section="ui"]');
  const pluginsSec = document.querySelector('[data-widget="settings"] [data-config-section="plugins"]');
  const staleField = document.querySelector('[data-widget="settings"] [data-config-field="ui.stale_after_secs"]')?.closest('imp-field');
  const matchSnap = {
    uiVisible: uiSec && !uiSec.hidden && uiSec.getAttribute('data-collapsed') === '0',
    echoVisible: echoSec && !echoSec.hidden && echoSec.getAttribute('data-collapsed') === '0',
    pluginsHidden: Boolean(pluginsSec && pluginsSec.hidden),
    staleHidden: Boolean(staleField && staleField.hidden),
  };

  setSearch('zzzz_no_such_setting_xyz');
  const emptyCard = document.querySelector('[data-widget="settings"] [data-settings-search-empty="1"]');
  const emptySnap = { emptyVisible: Boolean(emptyCard && !emptyCard.hidden) };

  document.querySelector('[data-widget="settings"] [data-action="settings-search-clear"]').click();
  const allSecs = Array.from(document.querySelectorAll('[data-widget="settings"] [data-config-section]'));
  const restored = {
    queryAfterClear: inp.value,
    visibleSections: allSecs.filter((el) => !el.hidden).length,
    totalSections: allSecs.length,
    expandedAfterClear: allSecs.filter((el) => el.getAttribute('data-collapsed') === '0').length,
    emptyHiddenAfterClear: Boolean(emptyCard && emptyCard.hidden),
  };
  return { matchSnap, emptySnap, restored };
})()""")
assert search_res["matchSnap"] == {"uiVisible": True, "echoVisible": True, "pluginsHidden": True, "staleHidden": True}, search_res
assert search_res["emptySnap"]["emptyVisible"] is True, search_res
assert search_res["restored"]["queryAfterClear"] == "", search_res
assert search_res["restored"]["visibleSections"] == search_res["restored"]["totalSections"], search_res
assert search_res["restored"]["expandedAfterClear"] == 0, search_res
assert search_res["restored"]["emptyHiddenAfterClear"] is True, search_res

# 6b. Tab switching (Plugins -> Graph -> Raw -> General) + Reload + Skills plugin mount (zero 404s) + no duplicate Open feedback button
tab_check = await eval_js("""(async () => {
  const pane = document.querySelector('#stage [data-pane-kind="settings"]');
  const badHttp = [];
  const origFetch = window.fetch.bind(window);
  window.fetch = async (...args) => {
    const res = await origFetch(...args);
    if (res.status >= 400) badHttp.push({ url: String(args[0]), status: res.status });
    return res;
  };
  let pluginsSnap = null;
  try {
    for (const m of ['plugins', 'graph', 'raw', 'structured']) {
      pane.querySelector(`[data-settings-mode="${m}"]`)?.click();
      await new Promise((r) => setTimeout(r, 120));
      if (m === 'plugins') {
        pluginsSnap = {
          hasSkillsMountApi: typeof window.IMP_SKILLS_PATHS?.mount === 'function',
          hasSkillPathsCard: Boolean(pane.querySelector('[data-skill-paths-card="1"]')),
          hasSkillPathInput: Boolean(pane.querySelector('[data-skill-path-input="1"]')),
          hasSkillPathAdd: Boolean(pane.querySelector('[data-action="skill-path-add"]')),
        };
      }
    }
    pane.querySelector('[data-action="settings-reload"]')?.click();
    await new Promise((r) => setTimeout(r, 120));
  } finally {
    window.fetch = origFetch;
  }
  return {
    inStructured: Boolean(pane.querySelector('[data-settings-search="1"]')),
    duplicateOpenFeedbackBtn: Boolean(pane.querySelector('[data-action="open-feedback"]')),
    pluginsSnap,
    badHttp,
  };
})()""")
assert tab_check["inStructured"] is True, tab_check
assert tab_check["duplicateOpenFeedbackBtn"] is False, f"Redundant Settings Open feedback button must be removed: {tab_check}"
assert tab_check["pluginsSnap"] == {
    "hasSkillsMountApi": True,
    "hasSkillPathsCard": True,
    "hasSkillPathInput": True,
    "hasSkillPathAdd": True,
}, f"Settings Plugins & Skills must mount canonical plugins/skills card: {tab_check}"
assert tab_check["badHttp"] == [], f"Settings tab switching produced HTTP >=400 errors: {tab_check}"

async def snap_and_check(name, w, h, mobile, theme):
    await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": theme}]})
    await call("Emulation.setDeviceMetricsOverride", {"width": w, "height": h, "deviceScaleFactor": 1, "mobile": mobile})
    await eval_js(f"document.documentElement.setAttribute('data-theme', '{theme}')")
    await asyncio.sleep(0.2)
    ov = await eval_js("""(() => {
      const root = document.querySelector('[data-widget="settings"]');
      const tb = root?.querySelector('[data-settings-toolbar="1"]');
      const scroll = root?.querySelector('.w-settings-scroll');
      return {
        docOverflow: document.documentElement.scrollWidth > document.documentElement.clientWidth,
        scrollOverflow: scroll ? scroll.scrollWidth > scroll.clientWidth + 2 : false,
        toolbarVisible: Boolean(tb && tb.getBoundingClientRect().height > 0),
        toolbarFits: tb ? tb.getBoundingClientRect().right <= window.innerWidth + 1 : false,
      };
    })()""")
    assert not ov["docOverflow"] and not ov["scrollOverflow"], f"{name} overflow: {ov}"
    assert ov["toolbarVisible"] and ov["toolbarFits"], f"{name} toolbar clip: {ov}"
    if SHOTS_DIR:
        os.makedirs(SHOTS_DIR, exist_ok=True)
        shot = await call("Page.captureScreenshot", {"format": "png"})
        with open(os.path.join(SHOTS_DIR, f"{name}.png"), "wb") as f:
            f.write(base64.b64decode(shot["data"]))

await eval_js("document.querySelector('[data-widget=\"settings\"] [data-config-section=\"ui\"] > .w-settings-section-hdr [data-action=\"section-expand-subtree\"]')?.click()")
await snap_and_check("settings_1440x900_dark", 1440, 900, False, "dark")
await snap_and_check("settings_1440x900_light", 1440, 900, False, "light")
await snap_and_check("settings_443x511_dark", 443, 511, True, "dark")
await snap_and_check("settings_443x511_light", 443, 511, True, "light")
await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
await call("Emulation.setDeviceMetricsOverride", {"width": 1920, "height": 2092, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await eval_js("document.querySelector('[data-widget=\"settings\"] [data-action=\"settings-collapse-all\"]')?.click()")

# 7. Split Settings window still keeps #settingsBtn active and IMP_OPEN_SETTINGS closes it instead of spawning another
split_res = await eval_js("""(async () => {
  await window.TMUX_RUN_CMD({ cmd: 'split-window', dir: 'horizontal', ratio: 0.5, pane_kind: 'feed' });
  for (let i = 0; i < 20; i++) {
    if (document.querySelectorAll('#stage [data-pane-id]').length >= 2) break;
    await new Promise((r) => setTimeout(r, 50));
  }
  const panesAfterSplit = document.querySelectorAll('#stage [data-pane-id]').length;
  const activeWithSplit = document.getElementById('settingsBtn')?.classList.contains('active');
  const preSnap = window.IMP_TMUX_STATE?.()?.state;
  const preSess = (preSnap?.sessions || []).find((s) => s.id === preSnap?.active_session) || preSnap?.sessions?.[0];
  const preActiveWin = (preSess?.windows || []).find((w) => w.id === preSess?.active_window);
  await window.IMP_OPEN_SETTINGS();
  for (let i = 0; i < 20; i++) {
    if (!document.querySelector('#stage [data-pane-kind="settings"]')) break;
    await new Promise((r) => setTimeout(r, 50));
  }
  const tmuxSnap = window.IMP_TMUX_STATE?.()?.state;
  const sess = (tmuxSnap?.sessions || []).find((s) => s.id === tmuxSnap?.active_session) || tmuxSnap?.sessions?.[0];
  const settingsWins = (sess?.windows || []).filter((w) => (w.name || '').toLowerCase() === 'settings');
  return {
    panesAfterSplit,
    activeWithSplit,
    preActiveWinName: preActiveWin?.name,
    preWinNames: (preSess?.windows || []).map((w) => ({ id: w.id, name: w.name })),
    postWinNames: (sess?.windows || []).map((w) => ({ id: w.id, name: w.name })),
    btnCount: document.querySelectorAll('#settingsBtn').length,
    btnClass: document.getElementById('settingsBtn')?.className,
    settingsWinCountAfterToggle: settingsWins.length,
    stillInSettings: Boolean(document.querySelector('#stage [data-pane-kind="settings"]')),
  };
})()""")
assert split_res["panesAfterSplit"] >= 2, f"Expected split window to create 2 panes: {split_res}"
assert split_res["activeWithSplit"] is True, f"Split Settings window must stay active: {split_res}"
assert split_res["settingsWinCountAfterToggle"] == 0 and not split_res["stillInSettings"], f"Toggling split Settings must close it: {split_res}"

# 8. Sequential rapid #settingsBtn clicks (~25ms apart) queue and settle cleanly without stalling
rapid_seq = await eval_js("""(async () => {
  const btn = document.getElementById('settingsBtn');
  btn.click();
  await new Promise((r) => setTimeout(r, 25));
  const openMid = Boolean(document.querySelector('#stage [data-pane-kind="settings"]'));
  btn.click();
  await new Promise((r) => setTimeout(r, 25));
  btn.click();
  for (let i = 0; i < 40; i++) {
    const settled = Boolean(document.querySelector('#stage [data-pane-kind="settings"]')) && btn.classList.contains('active');
    if (settled) break;
    await new Promise((r) => setTimeout(r, 50));
  }
  await new Promise((r) => setTimeout(r, 200));
  return {
    openMid,
    finalOpen: Boolean(document.querySelector('#stage [data-pane-kind="settings"]')),
    finalActive: Boolean(btn.classList.contains('active')),
  };
})()""")
assert rapid_seq["openMid"] and rapid_seq["finalOpen"] and rapid_seq["finalActive"], f"Sequential rapid Settings toggles did not settle: {rapid_seq}"

# 9. Dirty Settings queued toggle must NOT optimistically leave before confirmation, and Cancel preserves Settings
dirty_guard = await eval_js("""(async () => {
  const inp = document.querySelector('[data-widget="settings"] input[type="text"], [data-widget="settings"] input:not([type="checkbox"])');
  if (!inp) return { skipped: true };
  inp.value = inp.value + '-dirty';
  inp.dispatchEvent(new Event('input', { bubbles: true }));
  const btn = document.getElementById('settingsBtn');
  btn.click();
  await new Promise((r) => setTimeout(r, 25));
  btn.click();
  for (let i = 0; i < 30; i++) {
    if (document.querySelector('[data-confirm-gate="1"][open]')) break;
    await new Promise((r) => setTimeout(r, 40));
  }
  const stillVisibleBeforeCancel = Boolean(document.querySelector('#stage [data-pane-kind="settings"]'));
  document.querySelector('[data-confirm-gate="1"] button[data-action="cancel"]')?.click();
  await new Promise((r) => setTimeout(r, 100));
  return {
    stillVisibleBeforeCancel,
    stillOpenAfterCancel: Boolean(document.querySelector('#stage [data-pane-kind="settings"]')),
  };
})()""")
if not dirty_guard.get("skipped"):
    assert dirty_guard["stillVisibleBeforeCancel"] and dirty_guard["stillOpenAfterCancel"], f"Dirty Settings left optimistically before confirmation: {dirty_guard}"
"#;

    run_settings_cdp(&url, "settings_collapsible_tree_search_and_nav_dedup", py).await;
    u.end().await;
}

#[tokio::test]
async fn settings_back_and_toggle_return_cdp() {
    let cfg_tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(cfg_tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "settings_back_nav_test.db",
        |store, _db| {
            upsert_agent(store, "lead", "lead", None, Some(json!({ "model": "alpha" })), None);
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/?theme=light", u.addr.port());

    let py = r#"
async def wait_for(expr, label, timeout_iters=40):
    for _ in range(timeout_iters):
        val = await eval_js(expr)
        if val:
            return val
        await asyncio.sleep(0.1)
    snap = await eval_js(NAV_SNAP_JS)
    raise AssertionError(f"Timed out waiting for {label}; snap={snap}")

# Helper to read current window name + Back button state + IMP_NAV trail
NAV_SNAP_JS = """(() => {
  const st = window.IMP_TMUX_STATE?.()?.state;
  const sess = (st?.sessions || []).find((s) => s.id === st?.active_session) || st?.sessions?.[0];
  const wins = sess?.windows || [];
  const activeWin = wins.find((w) => w.id === sess?.active_window) || wins[0];
  const backBtn = document.querySelector('button[data-action="nav-back"]');
  const trail = (window.IMP_NAV?.trail?.() || []).map((e) => ({ id: e.windowId, label: e.label }));
  return {
    activeWinId: activeWin?.id || null,
    activeWinName: activeWin?.name || null,
    settingsWinCount: wins.filter((w) => (w.name || '').toLowerCase() === 'settings').length,
    settingsPaneCount: document.querySelectorAll('#stage [data-pane-kind="settings"]').length,
    backDisabled: backBtn ? backBtn.disabled : null,
    backAriaDisabled: backBtn ? backBtn.getAttribute('aria-disabled') : null,
    backTitle: backBtn ? backBtn.title : null,
    backOpacity: backBtn ? getComputedStyle(backBtn).opacity : null,
    trail,
    mobileLabel: document.querySelector('.w-win-mobile-label')?.textContent?.trim() || null,
  };
})()"""

# 1. Mobile 443x511 (Light): navigate to Models -> Settings -> < Back -> Models -> Settings -> history.back() -> Models -> Settings -> gear toggle -> Models
await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
await eval_js("document.documentElement.setAttribute('data-theme', 'light')")
await asyncio.sleep(0.2)

await eval_js("window.IMP_BAR.activateWindow('preset:models')")
models_ready = await wait_for(
    "(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models' && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Models'; })()",
    "Models window active",
)
assert models_ready

# Open Settings via gear button on mobile
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 1 && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Settings'", "mobile Settings open")
snap_s1 = await eval_js(NAV_SNAP_JS)
assert snap_s1["activeWinName"] == "Settings", snap_s1
assert snap_s1["mobileLabel"] == "Settings", snap_s1
assert snap_s1["backDisabled"] is False, f"< Back stayed disabled on mobile Settings: {snap_s1}"
assert snap_s1["backAriaDisabled"] is None, f"aria-disabled should be cleared: {snap_s1}"
assert float(snap_s1["backOpacity"]) > 0.5, f"< Back opacity stayed dimmed: {snap_s1}"
assert "Models" in (snap_s1["backTitle"] or ""), f"< Back tooltip should target Models: {snap_s1}"
assert [e["label"] for e in snap_s1["trail"][-2:]] == ["Models", "Settings"], snap_s1

# Click < Back button -> must return to Models
await eval_js("document.querySelector('button[data-action=\"nav-back\"]').click()")
await wait_for("(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models' && document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 0; })()", "mobile < Back to Models")
snap_m1 = await eval_js(NAV_SNAP_JS)
assert snap_m1["activeWinName"] == "Models" and snap_m1["trail"][-1]["label"] == "Models", snap_m1

# Re-open Settings via gear button -> Android/browser history.back() -> must return to Models
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 1 && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Settings'", "mobile Settings reopen")
await eval_js("window.history.back()")
await wait_for("(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models' && document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 0; })()", "mobile history.back() to Models")

# Re-open Settings via gear button -> tap gear button again to toggle off -> must close Settings, return to Models, and prune dead Settings trail entry
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 1 && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Settings'", "mobile Settings reopen for toggle")
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models' && (s?.windows || []).every(x => (x.name || '').toLowerCase() !== 'settings') && (window.IMP_NAV?.trail?.() || []).every(e => e.label !== 'Settings'); })()", "mobile gear toggle close Settings")
snap_toggle_m = await eval_js(NAV_SNAP_JS)
assert snap_toggle_m["activeWinName"] == "Models", snap_toggle_m
assert snap_toggle_m["settingsWinCount"] == 0, snap_toggle_m
assert all(e["label"] != "Settings" for e in snap_toggle_m["trail"]), f"Dead Settings entry lingered in trail: {snap_toggle_m}"

# 2. Desktop 1440x900 (Dark): verify < Back and gear toggle return cleanly to Models
await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await asyncio.sleep(0.2)

await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 1 && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Settings'", "desktop Settings open")
snap_d_open = await eval_js(NAV_SNAP_JS)
assert snap_d_open["backDisabled"] is False and "Models" in (snap_d_open["backTitle"] or ""), snap_d_open

await eval_js("document.querySelector('button[data-action=\"nav-back\"]').click()")
await wait_for("(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models'; })()", "desktop < Back to Models")

await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("document.querySelectorAll('#stage [data-pane-kind=\"settings\"]').length === 1 && (window.IMP_NAV?.trail?.() || []).slice(-1)[0]?.label === 'Settings'", "desktop Settings reopen")
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("(() => { const st = window.IMP_TMUX_STATE?.()?.state; const s = (st?.sessions || [])[0]; const w = (s?.windows || []).find(x => x.id === s?.active_window); return (w?.name || '') === 'Models' && (s?.windows || []).every(x => (x.name || '').toLowerCase() !== 'settings') && (window.IMP_NAV?.trail?.() || []).every(e => e.label !== 'Settings'); })()", "desktop gear toggle close Settings")
"#;

    run_settings_cdp(&url, "settings_back_and_toggle_return", py).await;
    u.end().await;
}

#[tokio::test]
async fn settings_runtime_quick_toggles_and_sync_cdp() {
    let cfg_tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(cfg_tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "settings_quick_toggles.db",
        |_store, _db| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/?theme=light", u.addr.port());

    let py = r#"
async def wait_for(expr, label):
    for _ in range(40):
        val = await eval_js(expr)
        if val:
            return val
        await asyncio.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {label}")

await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "light"}]})
await call("Emulation.setDeviceMetricsOverride", {"width": 443, "height": 511, "deviceScaleFactor": 1, "mobile": True})
await eval_js("document.documentElement.setAttribute('data-theme', 'light')")
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("Boolean(document.querySelector('[data-settings-runtime-toggles=\"1\"]'))", "runtime quick toggles mounted")

defaults = await eval_js("""(() => ({
  hotReload: document.querySelector('[data-settings-quick-toggle="ui.hot_reload"]')?.checked,
  allowRestart: document.querySelector('[data-settings-quick-toggle="ui.allow_restart"]')?.checked,
  upgradeEnabled: document.querySelector('[data-settings-quick-toggle="upgrade.enabled"]')?.checked,
  allowRemote: document.querySelector('[data-settings-quick-toggle="upgrade.allow_remote"]')?.checked,
}))()""")
assert defaults == {
    "hotReload": True,
    "allowRestart": True,
    "upgradeEnabled": True,
    "allowRemote": False,
}, f"Unexpected default quick toggle states: {defaults}"

# Expand [ui] section and verify bidirectional sync between quick toggle and schema field
await eval_js("""(() => {
  const sec = document.querySelector('[data-config-section="ui"]');
  if (sec && sec.getAttribute('data-collapsed') === '1') {
    sec.querySelector('.w-settings-section-toggle')?.click();
  }
})()""")
await wait_for("Boolean(document.querySelector('[data-config-field=\"ui.allow_restart\"]'))", "[ui].allow_restart schema field")

await eval_js("document.querySelector('[data-settings-quick-toggle=\"ui.allow_restart\"]').click()")
synced_off = await eval_js("""(() => ({
  quick: document.querySelector('[data-settings-quick-toggle="ui.allow_restart"]')?.checked,
  schema: document.querySelector('[data-config-field="ui.allow_restart"]')?.checked,
  dirty: !document.querySelector('[data-settings-dirty="1"]')?.hidden,
}))()""")
assert synced_off == {"quick": False, "schema": False, "dirty": True}, synced_off

# Switch to Desktop 1440x900 Dark and toggle schema field back ON -> quick toggle must sync back ON
await call("Emulation.setEmulatedMedia", {"features": [{"name": "prefers-color-scheme", "value": "dark"}]})
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await eval_js("document.querySelector('[data-config-field=\"ui.allow_restart\"]').click()")
synced_on = await eval_js("""(() => ({
  quick: document.querySelector('[data-settings-quick-toggle="ui.allow_restart"]')?.checked,
  schema: document.querySelector('[data-config-field="ui.allow_restart"]')?.checked,
}))()""")
assert synced_on == {"quick": True, "schema": True}, synced_on

# Discard draft cleanly
await eval_js("document.querySelector('[data-action=\"settings-discard\"]')?.click()")
"#;

    run_settings_cdp(&url, "settings_runtime_quick_toggles_and_sync", py).await;
    u.end().await;
}

fn scan_widget_source_hygiene(ui_dir: &std::path::Path) {
    let widgets = ["models", "settings", "aux", "inbox", "branches", "friction", "onboarding"];
    for widget in widgets {
        let dir = ui_dir.join("widgets").join(widget);
        let mut ts_count = 0usize;
        let mut imports_components = false;
        for entry in std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("read_dir {dir:?}: {e}")) {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|s| s.to_str()) != Some("ts") {
                continue;
            }
            ts_count += 1;
            let src = std::fs::read_to_string(&path).expect("read ts");
            if src.contains("@imp/components") {
                imports_components = true;
            }
            for (idx, raw) in src.lines().enumerate() {
                let line = raw.trim();
                let line_no = idx + 1;
                if line.starts_with("//") || line.starts_with('*') || line.starts_with("/*") {
                    continue;
                }
                let has_any_kw = |needle: &str| {
                    line.match_indices(needle).any(|(idx, _)| {
                        line[idx + needle.len()..]
                            .chars()
                            .next()
                            .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
                    })
                };
                assert!(
                    !has_any_kw(": any") && !has_any_kw(" as any") && !line.contains("<any>"),
                    "{path:?}:{line_no}: forbidden `any` type: {line}"
                );
                assert!(
                    !line.contains("!important"),
                    "{path:?}:{line_no}: forbidden `!important`: {line}"
                );
                for fn_lit in ["rgba(", "rgb(", "hsla(", "hsl("] {
                    assert!(
                        !line.contains(fn_lit),
                        "{path:?}:{line_no}: forbidden raw color `{fn_lit}`: {line}"
                    );
                }
                let bytes = line.as_bytes();
                for i in 0..bytes.len() {
                    if bytes[i] == b'#' {
                        let mut hex_len = 0usize;
                        while i + 1 + hex_len < bytes.len()
                            && bytes[i + 1 + hex_len].is_ascii_hexdigit()
                        {
                            hex_len += 1;
                        }
                        let next_ok = i + 1 + hex_len >= bytes.len()
                            || !(bytes[i + 1 + hex_len].is_ascii_alphanumeric()
                                || bytes[i + 1 + hex_len] == b'_'
                                || bytes[i + 1 + hex_len] == b'-');
                        assert!(
                            !(matches!(hex_len, 3 | 4 | 6 | 8) && next_ok),
                            "{path:?}:{line_no}: forbidden raw hex color: {line}"
                        );
                    }
                }
                if let Some(pos) = line.find("font-size:") {
                    let rest = line[pos + "font-size:".len()..].trim_start();
                    let num_end = rest
                        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
                        .unwrap_or(rest.len());
                    if rest[num_end..].starts_with("px") {
                        if let Ok(px) = rest[..num_end].parse::<f32>() {
                            assert!(
                                px >= 11.0,
                                "{path:?}:{line_no}: sub-11px font-size ({px}px): {line}"
                            );
                        }
                    }
                }
            }
        }
        assert!(ts_count > 0, "no .ts files in {dir:?}");
        assert!(imports_components, "widget `{widget}` must compose @imp/components");
    }
}

#[tokio::test]
async fn bespoke_widgets_compose_imp_components_focus_ring_and_tabular_nums_cdp() {
    let manifest_ui = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if manifest_ui.join("widgets/usage/index.ts").is_file() {
        scan_widget_source_hygiene(&manifest_ui);
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "bespoke_widgets_imp_components.db",
        |_store, _db| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/?theme=light", u.addr.port());

    let py = r#"
import base64

async def wait_for(expr, label):
    for _ in range(50):
        val = await eval_js(expr)
        if val:
            return val
        await asyncio.sleep(0.1)
    raise AssertionError(f"Timed out waiting for {label}")

shot_dir = os.environ.get("IMP_SHOT_DIR", "").strip()
async def snap(name):
    if not shot_dir:
        return
    os.makedirs(shot_dir, exist_ok=True)
    await asyncio.sleep(0.15)
    s = await call("Page.captureScreenshot", {"format": "png"})
    with open(os.path.join(shot_dir, name), "wb") as fh:
        fh.write(base64.b64decode(s["data"]))

await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'light')")

# Seed a conversation post (for branches drawer) and validate tokens.css ring + tabular-nums rules.
seed_id = await eval_js("""(async () => {
  const r = await fetch('/api/node', {
    method: 'POST',
    headers: {'content-type': 'application/json'},
    body: JSON.stringify({tags: ['post', 'channel:general'], body: {message: 'Root thread post for branch drawer', channel: 'general'}}),
  });
  const d = await r.json();
  return d?.node?.id || d?.id || '';
})()""")

# 1. Settings (Structured + Plugins + Inspector + *scratch*): @imp/components, :focus-visible ring, tabular-nums
await eval_js("document.getElementById('settingsBtn').click()")
await wait_for("Boolean(document.querySelector('[data-widget=\"settings\"] imp-tabs'))", "settings mounted")
settings_check = await eval_js("""(() => {
  const pane = document.querySelector('[data-widget="settings"]');
  const badge = pane?.querySelector('imp-badge');
  return {
    tabs: Boolean(pane?.querySelector('imp-tabs')),
    toolbar: Boolean(pane?.querySelector('imp-toolbar')),
    fields: (pane?.querySelectorAll('imp-field').length || 0),
    buttons: (pane?.querySelectorAll('imp-button').length || 0),
    badgeTabular: badge ? getComputedStyle(badge).fontVariantNumeric.includes('tabular-nums') : false,
  };
})()""")
assert settings_check["tabs"] and settings_check["toolbar"] and settings_check["fields"] >= 3 and settings_check["buttons"] >= 3, settings_check
assert settings_check["badgeTabular"], settings_check

# Keyboard focus-visible check on <imp-field> input AND <imp-button>
await eval_js("document.querySelector('[data-settings-search=\"1\"]').focus()")
await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9})
await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9})
focus_btn = await eval_js("""(() => {
  const a = document.activeElement;
  if (!a) return null;
  const cs = getComputedStyle(a);
  return {tag: a.tagName, matches: a.matches(':focus-visible'), ow: cs.outlineWidth, os: cs.outlineStyle, bs: cs.boxShadow};
})()""")
assert focus_btn and focus_btn["matches"] and focus_btn["ow"] == "2px" and focus_btn["os"] == "solid" and focus_btn["bs"] != "none", focus_btn

await eval_js("document.querySelector('[data-settings-search=\"1\"]').focus()")
focus_inp = await eval_js("""(() => {
  const a = document.activeElement;
  if (!a) return null;
  const cs = getComputedStyle(a);
  return {tag: a.tagName, cls: a.className, matches: a.matches(':focus-visible'), ow: cs.outlineWidth, bs: cs.boxShadow};
})()""")
assert focus_inp and focus_inp["matches"] and focus_inp["ow"] == "2px" and focus_inp["bs"] != "none", focus_inp

# Plugins + Inspector tabs compose <imp-list>, <imp-card>, <imp-badge>, <imp-state-card>/<imp-toolbar>
await eval_js("""Array.from(document.querySelectorAll('[data-widget="settings"] [role="tab"]')).find(t => (t.textContent || '').includes('Plugins'))?.click()""")
await wait_for("Boolean(document.querySelector('[data-widget=\"settings\"] imp-list'))", "plugins tab")
plug_check = await eval_js("""(() => {
  const p = document.querySelector('[data-widget="settings"]');
  const st = p?.querySelector('.w-plugin-state');
  return {
    lists: p?.querySelectorAll('imp-list').length || 0,
    cards: p?.querySelectorAll('imp-card').length || 0,
    stateHasPill: st ? st.classList.contains('imp-state-pill') : true,
  };
})()""")
assert plug_check["lists"] >= 1 and plug_check["stateHasPill"], plug_check

await eval_js("""Array.from(document.querySelectorAll('[data-widget="settings"] [role="tab"]')).find(t => (t.textContent || '').includes('Inspector'))?.click()""")
await wait_for("Boolean(document.querySelector('[data-inspector-summary=\"1\"] imp-badge'))", "inspector summary")
await snap("settings_inspector_light.png")

# 2. Models window: @imp/components composition + tabular-nums + light & dark
await wait_for("""(() => {
  const m = Array.from(document.querySelectorAll('.w-win-tab')).find(t => (t.textContent || '').includes('Models'));
  if (m && !m.classList.contains('active')) m.click();
  return Boolean(document.querySelector('.mobs-root'));
})()""", "models observatory root")
models_check = await eval_js("""(() => {
  const r = document.querySelector('.mobs-root');
  const num = r?.querySelector('.imp-num, imp-badge, .imp-badge');
  return {
    buttons: r?.querySelectorAll('imp-button').length || 0,
    badges: r?.querySelectorAll('imp-badge, .imp-badge').length || 0,
    filterOrState: Boolean(r?.querySelector('imp-filter-bar, imp-state-card')),
    tabular: num ? getComputedStyle(num).fontVariantNumeric.includes('tabular-nums') : false,
  };
})()""")
assert models_check["buttons"] >= 2 and models_check["badges"] >= 1 and models_check["filterOrState"] and models_check["tabular"], models_check
await snap("models_light.png")

# 2b. Filter-bar & composite-input single-ring check (.imp-filter-search ringed, .imp-filter-bar + inner inputs unringed)
await eval_js("document.querySelector('.mobs-root .imp-filter-input').focus()")
on_filter_input = await eval_js("""(() => {
  const fb = document.querySelector('.mobs-root .imp-filter-bar');
  const fs = fb.querySelector('.imp-filter-search');
  const fi = fb.querySelector('.imp-filter-input');
  return {
    barBs: getComputedStyle(fb).boxShadow,
    searchBs: getComputedStyle(fs).boxShadow,
    inpOs: getComputedStyle(fi).outlineStyle,
    inpBs: getComputedStyle(fi).boxShadow,
  };
})()""")
assert on_filter_input["barBs"] == "none" and on_filter_input["searchBs"] != "none", on_filter_input
assert on_filter_input["inpOs"] == "none" and on_filter_input["inpBs"] == "none", on_filter_input

await call("Input.dispatchKeyEvent", {"type": "keyDown", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9})
await call("Input.dispatchKeyEvent", {"type": "keyUp", "key": "Tab", "code": "Tab", "windowsVirtualKeyCode": 9})
await eval_js("document.querySelector('.mobs-root .imp-filter-chips button').focus()")
on_filter_chip = await eval_js("""(() => {
  const fb = document.querySelector('.mobs-root .imp-filter-bar');
  const fs = fb.querySelector('.imp-filter-search');
  const chip = document.activeElement;
  return {
    insideBar: fb.contains(chip),
    matches: chip?.matches(':focus-visible'),
    barBs: getComputedStyle(fb).boxShadow,
    searchBs: getComputedStyle(fs).boxShadow,
    chipBs: chip ? getComputedStyle(chip).boxShadow : 'none',
  };
})()""")
assert on_filter_chip["insideBar"] and on_filter_chip["matches"] and on_filter_chip["barBs"] == "none" and on_filter_chip["searchBs"] == "none" and on_filter_chip["chipBs"] != "none", on_filter_chip

comp_focus = await eval_js("""(() => {
  const host = document.createElement('div');
  host.innerHTML = '<div class="w-omni"><textarea class="imp-composer-input"></textarea></div><div class="imp-composer is-rich"><textarea class="imp-composer-input"></textarea></div>';
  document.body.appendChild(host);
  const [omniIn, richIn] = host.querySelectorAll('.imp-composer-input');
  omniIn.focus();
  const onOmni = {matches: omniIn.matches(':focus-visible'), os: getComputedStyle(omniIn).outlineStyle, bs: getComputedStyle(omniIn).boxShadow};
  richIn.focus();
  const onRich = {matches: richIn.matches(':focus-visible'), os: getComputedStyle(richIn).outlineStyle, bs: getComputedStyle(richIn).boxShadow};
  host.remove();
  return {onOmni, onRich};
})()""")
assert comp_focus["onOmni"] == {"matches": True, "os": "none", "bs": "none"}, comp_focus
assert comp_focus["onRich"] == {"matches": True, "os": "none", "bs": "none"}, comp_focus

# 2c. Shared semantic <imp-badge variant="state" state="ok|warn|bad|info"> colors in light & dark themes
for theme in ("light", "dark"):
    await eval_js(f"document.documentElement.setAttribute('data-theme', {theme!r})")
    pill_colors = await eval_js("""(() => {
      const wrap = document.createElement('div');
      document.body.appendChild(wrap);
      const mk = (variant, state) => {
        const b = document.createElement('imp-badge');
        if (variant) b.setAttribute('variant', variant);
        if (state) b.setAttribute('state', state);
        b.textContent = state || 'neutral';
        wrap.appendChild(b);
        return getComputedStyle(b).color;
      };
      const out = {muted: mk('pill', ''), ok: mk('state', 'ok'), warn: mk('state', 'warn'), bad: mk('state', 'bad'), info: mk('state', 'info')};
      wrap.remove();
      return out;
    })()""")
    assert len({pill_colors["muted"], pill_colors["ok"], pill_colors["warn"], pill_colors["bad"], pill_colors["info"]}) == 5, (theme, pill_colors)

# 3. All 5 drawers (aux, inbox, onboarding, friction, branches): @imp/components + <imp-state-card> + tabular-nums + mobile 390x844
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")

async def check_drawer(name, open_js, root_sel, close_js):
    await eval_js(open_js)
    await wait_for(f"Boolean(document.querySelector('{root_sel}'))", f"{name} drawer mounted")
    await asyncio.sleep(0.2)
    info = await eval_js(f"""(() => {{
      const r = document.querySelector('{root_sel}');
      const b = r?.querySelector('imp-badge');
      return {{
        toolbar: Boolean(r?.querySelector('imp-toolbar')),
        buttons: r?.querySelectorAll('imp-button').length || 0,
        listOrState: Boolean(r?.querySelector('imp-list, imp-state-card')),
        badgeTabular: b ? getComputedStyle(b).fontVariantNumeric.includes('tabular-nums') : true,
      }};
    }})()""")
    assert info["toolbar"] and info["buttons"] >= 1 and info["listOrState"] and info["badgeTabular"], (name, info)
    if name == "friction":
        fric_score = await eval_js("""(() => {
          const sb = document.querySelector('.w-friction-drawer [data-friction-score="1"]');
          return {pill: sb?.classList.contains('imp-state-pill'), state: sb?.getAttribute('state'), color: sb ? getComputedStyle(sb).color : ''};
        })()""")
        assert fric_score["pill"] and fric_score["state"] == "ok" and fric_score["color"] == pill_colors["ok"], fric_score
    if name in ("inbox", "onboarding"):
        await snap(f"drawer_{name}_dark.png")
    await call("Emulation.setDeviceMetricsOverride", {"width": 390, "height": 844, "deviceScaleFactor": 2, "mobile": True})
    await asyncio.sleep(0.1)
    overflow = await eval_js("document.documentElement.scrollWidth - window.innerWidth")
    assert overflow <= 0, f"{name} mobile 390x844 overflow: {overflow}px"
    if name == "onboarding":
        await snap("drawer_onboarding_mobile_390x844.png")
    await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
    await eval_js(close_js)
    await asyncio.sleep(0.1)

await check_drawer("aux", "window.IMP_AUX.open()", ".w-aux-drawer", "window.IMP_AUX.close()")
await check_drawer("inbox", "window.IMP_INBOX.open()", ".w-inbox-drawer", "window.IMP_INBOX.close()")
await check_drawer(
    "onboarding",
    "document.querySelector('[data-onboarding-pill-open]').click()",
    ".w-onboarding-drawer",
    "window.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true}))",
)
await check_drawer(
    "friction",
    "document.getElementById('frictionToggleBtn').click()",
    ".w-friction-drawer",
    "window.dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true}))",
)
assert seed_id, "expected POST /api/node to return seeded post id"
await check_drawer("branches", f"window.IMP_BRANCHES.open({seed_id!r})", ".w-branch-drawer", "window.IMP_BRANCHES.close()")
"#;

    run_settings_cdp(&url, "bespoke_widgets_imp_components_focus_tabular", py).await;
    u.end().await;
}

#[tokio::test]
async fn settings_skeleton_settle_retry_and_cache_cdp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "settings_skeleton_settle.db",
        |_store, _db| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());

    let py = r#"
async def wait_for(expr, label, limit=50):
    for _ in range(limit):
        try:
            val = await eval_js(expr)
        except RuntimeError as exc:
            if not is_transient_nav_err(exc):
                raise
            val = None
        if val:
            return val
        await asyncio.sleep(0.05)
    raise AssertionError(f"Timed out waiting for {label}")

# 1. Delayed /api/config (>850ms): skeleton must auto-settle by ~650ms, then hydrate cleanly once config resolves
delay_script = (await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
(() => {
  window.__testBootTag = 'delay';
  try { sessionStorage.removeItem('imp_settings_config_cache_v1'); } catch {}
  const origFetch = window.fetch.bind(window);
  window.__testConfigMode = 'delay';
  window.fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : (input && input.url) || '';
    if (url.includes('/api/config') && (!init || !init.method || init.method === 'GET')) {
      if (window.__testConfigMode === 'delay') {
        await new Promise((r) => setTimeout(r, 950));
      }
    }
    return origFetch(input, init);
  };
})();
"""}))["identifier"]
await call("Page.reload", {"ignoreCache": True})
await wait_for("window.__testBootTag === 'delay' && typeof window.IMP_OPEN_SETTINGS === 'function'", "IMP_OPEN_SETTINGS ready", 80)

await eval_js("void window.IMP_OPEN_SETTINGS()")
await wait_for("Boolean(document.querySelector('#stage [data-pane-kind=\"settings\"] [data-widget=\"settings\"]'))", "settings mounted", 60)

# Within ~850ms (before the 950ms config delay finishes), skeleton must settle to Syncing configuration state card
settled_mid = await wait_for("""(() => {
  const root = document.querySelector('#stage [data-widget="settings"]');
  if (!root) return null;
  const skel = root.querySelector('.imp-skeleton');
  const card = root.querySelector('imp-state-card');
  const skelHidden = Boolean(!skel || skel.hidden || getComputedStyle(skel).display === 'none');
  const cardVisible = Boolean(card && !card.hidden && (card.textContent || '').includes('Syncing configuration'));
  if (skelHidden && cardVisible) return { skelHidden, cardVisible, title: card.querySelector('.imp-state-title')?.textContent };
  return null;
})()""", "skeleton auto-settle before delayed /api/config resolves", 25)
assert settled_mid["skelHidden"] and settled_mid["cardVisible"], settled_mid

# Once the 950ms /api/config completes, sections render and sessionStorage cache is populated
hydrated = await wait_for("""(() => {
  const root = document.querySelector('#stage [data-widget="settings"]');
  if (!root) return null;
  const sec = root.querySelector('[data-config-section="ui"]');
  const skel = root.querySelector('.imp-skeleton');
  if (!sec || !skel) return null;
  return {
    hasUiSection: Boolean(sec),
    skelHidden: Boolean(skel.hidden),
    cached: Boolean(sessionStorage.getItem('imp_settings_config_cache_v1')),
    errBanner: Boolean(root.querySelector('[data-settings-banner="err"]')),
  };
})()""", "delayed config hydrated", 40)
assert hydrated["hasUiSection"] and hydrated["skelHidden"] and hydrated["cached"] and not hydrated["errBanner"], hydrated
await call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": delay_script})
await eval_js("(async () => { if (document.querySelector('#stage [data-pane-kind=\"settings\"]')) await window.IMP_OPEN_SETTINGS(); })()")

# 2. Failed /api/config on cold load -> Retry button recovers cleanly
fail_script = (await call("Page.addScriptToEvaluateOnNewDocument", {"source": """
(() => {
  window.__testBootTag = 'fail';
  try { sessionStorage.removeItem('imp_settings_config_cache_v1'); } catch {}
  const origFetch = window.fetch.bind(window);
  window.__testConfigMode = 'fail';
  window.fetch = async (input, init) => {
    const url = typeof input === 'string' ? input : (input && input.url) || '';
    if (url.includes('/api/config') && (!init || !init.method || init.method === 'GET')) {
      if (window.__testConfigMode === 'fail') {
        return new Response(JSON.stringify({ ok: false, error: 'Injected config failure' }), {
          status: 500,
          headers: { 'Content-Type': 'application/json' },
        });
      }
    }
    return origFetch(input, init);
  };
})();
"""}))["identifier"]
await call("Page.reload", {"ignoreCache": True})
await wait_for("window.__testBootTag === 'fail' && typeof window.IMP_OPEN_SETTINGS === 'function'", "IMP_OPEN_SETTINGS ready after fail reload", 80)
await eval_js("void window.IMP_OPEN_SETTINGS()")
err_state = await wait_for("""(() => {
  const root = document.querySelector('#stage [data-widget="settings"]');
  if (!root) return null;
  const skel = root.querySelector('.imp-skeleton');
  const card = root.querySelector('imp-state-card.is-error');
  const retry = card?.querySelector('.imp-state-action');
  const banner = root.querySelector('[data-settings-banner="err"]');
  if (!skel || !skel.hidden || !card || card.hidden || !retry || !banner) return null;
  return { title: card.querySelector('.imp-state-title')?.textContent, retryText: retry.textContent };
})()""", "error state + Retry on failed /api/config", 40)
assert err_state["title"] == "Unable to load configuration" and err_state["retryText"] == "Retry", err_state

# Switch mode to normal and click Retry
await eval_js("""(() => {
  window.__testConfigMode = 'normal';
  document.querySelector('#stage [data-widget="settings"] imp-state-card.is-error .imp-state-action')?.click();
})()""")
recovered = await wait_for("""(() => {
  const root = document.querySelector('#stage [data-widget="settings"]');
  const sec = root?.querySelector('[data-config-section="ui"]');
  const skel = root?.querySelector('.imp-skeleton');
  const banner = root?.querySelector('[data-settings-banner="err"]');
  if (!sec || !skel || !skel.hidden || banner) return null;
  return { ok: true, cached: Boolean(sessionStorage.getItem('imp_settings_config_cache_v1')) };
})()""", "Retry recovers config cleanly", 40)
assert recovered["ok"] and recovered["cached"], recovered
await call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": fail_script})
await eval_js("(async () => { if (document.querySelector('#stage [data-pane-kind=\"settings\"]')) await window.IMP_OPEN_SETTINGS(); })()")

# 3. Warm sessionStorage cache + subtab switch (General -> Plugins -> General) stays skeleton-free and < 100ms on desktop dark
warm_script = (await call("Page.addScriptToEvaluateOnNewDocument", {"source": "window.__testBootTag = 'warm';"}))["identifier"]
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await call("Page.reload", {"ignoreCache": False})
await wait_for("window.__testBootTag === 'warm' && typeof window.IMP_OPEN_SETTINGS === 'function'", "IMP_OPEN_SETTINGS ready warm reload", 80)
await call("Page.removeScriptToEvaluateOnNewDocument", {"identifier": warm_script})
warm = await eval_js("""(async () => {
  document.documentElement.setAttribute('data-theme', 'dark');
  if (!document.querySelector('#stage [data-pane-kind="settings"]')) {
    await window.IMP_OPEN_SETTINGS();
  }
  const root = document.querySelector('#stage [data-widget="settings"]');
  const skel = root?.querySelector('.imp-skeleton');
  const sec = root?.querySelector('[data-config-section="ui"]');
  const pluginsTab = root?.querySelector('[data-settings-mode="plugins"]');
  const genTab = root?.querySelector('[data-settings-mode="structured"]');
  let subtabMs = -1;
  if (pluginsTab && genTab) {
    pluginsTab.click();
    await new Promise((r) => requestAnimationFrame(r));
    const t0 = performance.now();
    genTab.click();
    await new Promise((r) => requestAnimationFrame(r));
    subtabMs = performance.now() - t0;
  }
  return {
    hasSection: Boolean(sec),
    skelVisible: Boolean(skel && !skel.hidden && getComputedStyle(skel).display !== 'none'),
    subtabMs,
  };
})()""")
assert warm["hasSection"] and not warm["skelVisible"], warm
assert warm["subtabMs"] >= 0 and warm["subtabMs"] < 100, f"subtab switch too slow: {warm}"
"#;

    run_settings_cdp(&url, "settings_skeleton_settle_retry_and_cache", py).await;
    u.end().await;
}

#[tokio::test]
async fn settings_and_impromptu_switch_latency_budget_cdp() {
    use impromptu_store::NodePutReq;
    use serde_json::json;

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = seed_settings_config(tmp.path());
    let (u, _db, _store) = Ui::start_seeded(
        "settings_impromptu_latency.db",
        |store, _db| {
            let human = impromptu_store::human_caller();
            for i in 0..60 {
                store
                    .node_put(
                        &human,
                        NodePutReq {
                            id: Some(format!("task-perf-{i:02}")),
                            tags: vec!["task".into()],
                            body: json!({
                                "title": format!("Task {i:02}: verify `markdown` & [link](x) render latency"),
                                "description": format!("Detailed description for task {i:02} with `inline_code`"),
                                "status": if i % 4 == 0 { "in_progress" } else { "open" }
                            }),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            let items: Vec<_> = (0..10)
                .map(|i| json!({"id": format!("rm-{i}"), "title": format!("Roadmap item {i}"), "detail": "Deferred detail", "status": "planned"}))
                .collect();
            store
                .node_put(
                    &human,
                    NodePutReq {
                        id: Some("impromptu-roadmap".into()),
                        tags: vec!["roadmap".into()],
                        body: json!({ "items": items, "features": [] }),
                        ..Default::default()
                    },
                )
                .unwrap();
            let crates: Vec<_> = (0..15)
                .map(|i| json!({"crate": format!("crate_{i}"), "prod_loc": 500 - i * 10, "test_loc": 120, "files": 4}))
                .collect();
            store
                .node_put(
                    &human,
                    NodePutReq {
                        id: Some("impromptu-health".into()),
                        tags: vec!["health".into()],
                        body: json!({
                            "total_prod_loc": 7500,
                            "total_test_loc": 1800,
                            "crate_count": 15,
                            "ts_files": 40,
                            "crates": crates
                        }),
                        ..Default::default()
                    },
                )
                .unwrap();
        },
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());

    let py = r#"
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await asyncio.sleep(0.25)

await eval_js("""
window.__measureT = async (actionFn, readyFn, maxWaitMs = 1200) => {
  return await new Promise((resolve) => {
    const t0 = performance.now();
    let maxDt = 0;
    let lastFrame = t0;
    let done = false;
    function trackRaf(now) {
      if (done) return;
      const dt = now - lastFrame;
      if (dt > maxDt) maxDt = dt;
      lastFrame = now;
      requestAnimationFrame(trackRaf);
    }
    requestAnimationFrame(trackRaf);
    const finish = (res) => {
      done = true;
      resolve({ ...res, maxDtMs: Number(maxDt.toFixed(2)) });
    };
    const acted = Boolean(actionFn());
    const syncMs = Number((performance.now() - t0).toFixed(2));
    if (!acted) { finish({ acted: false, ok: false, totalMs: syncMs, syncMs, raf1Ms: syncMs, readyMs: syncMs }); return; }
    requestAnimationFrame(() => {
      const raf1Ms = Number((performance.now() - t0).toFixed(2));
      const poll = () => {
        const nowMs = performance.now() - t0;
        if (readyFn()) {
          const readyMs = Number(nowMs.toFixed(2));
          requestAnimationFrame(() => {
            const settleMs = Number((performance.now() - t0).toFixed(2));
            finish({ acted: true, ok: true, totalMs: settleMs, syncMs, raf1Ms, readyMs });
          });
        } else if (nowMs >= maxWaitMs) {
          finish({ acted: true, ok: false, totalMs: Number(nowMs.toFixed(2)), syncMs, raf1Ms, readyMs: Number(nowMs.toFixed(2)) });
        } else {
          setTimeout(poll, 16);
        }
      };
      poll();
    });
  });
};
""")

# 1. Cold first click on #settingsBtn must resolve synchronously (< 100ms total)
r_set0 = await eval_js("""window.__measureT(
  () => { const b = document.querySelector('[data-widget="settings-btn"] button, #settingsBtn'); if (b) b.click(); return !!b; },
  () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
)""")
assert r_set0["ok"] and r_set0["syncMs"] < 50.0 and r_set0["totalMs"] < 100.0, f"1st-click Settings exceeded budget: {r_set0}"

# Verify zero/low DOM mutation churn on Settings during a 950ms idle SSE/rerender window
idle_churn = await eval_js("""(async () => {
  for (let i = 0; i < 30; i++) {
    if (document.querySelector('[data-settings-panel="structured"] [data-config-section]')) break;
    await new Promise(r => setTimeout(r, 30));
  }
  await new Promise(r => setTimeout(r, 250));
  const root = document.querySelector('[data-widget="settings"], .w-settings-pane');
  let muts = 0;
  const mo = new MutationObserver((recs) => { muts += recs.length; });
  if (root) mo.observe(root, { childList: true, subtree: true, characterData: true, attributes: true });
  window.TMUX_RERENDER?.();
  await new Promise(r => setTimeout(r, 950));
  mo.disconnect();
  return muts;
})()""")
assert idle_churn <= 25, f"Settings idle DOM churn exceeded 25 mutations: {idle_churn}"

# Verify lazy-loaded Settings tabs still mount cleanly
for m in ("plugins", "graph", "inspector", "raw", "structured"):
    await eval_js(f"document.querySelector('[data-settings-mode=\"{m}\"]')?.click()")
    ok_tab = False
    for _ in range(30):
        ok_tab = await eval_js(f"Boolean(document.querySelector('[data-settings-panel=\"{m}\"]:not([hidden])'))")
        if ok_tab:
            break
        await asyncio.sleep(0.03)
    assert ok_tab, f"Settings lazy tab {m} failed to become visible"

# 2. Projects <-> Impromptu switch latency on desktop (1440x900 dark) with 60 work nodes + 15 crates + 10 roadmap items
for i in range(3):
    r_proj = await eval_js("""window.__measureT(
      () => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'projects'); if (b) b.click(); return !!b; },
      () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'projects' && document.querySelectorAll('#stage .pane').length > 0
    )""")
    assert r_proj["ok"], f"Projects switch failed: {r_proj}"
    await asyncio.sleep(0.1)
    r_imp = await eval_js("""window.__measureT(
      () => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'impromptu'); if (b) b.click(); return !!b; },
      () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'impromptu' && document.querySelectorAll('#stage .pane').length > 0
    )""")
    assert r_imp["ok"] and r_imp["syncMs"] < 40.0 and r_imp["totalMs"] < 85.0, f"Impromptu desktop switch #{i} exceeded budget: {r_imp}"
    await asyncio.sleep(0.1)

# 3. Rapid settingsBtn toggle cycles (40ms cadence) on desktop dark must never bounce back or exceed budget
for i in range(4):
    was_open = await eval_js("Boolean(document.querySelector('[data-widget=\"settings\"], .w-settings-pane'))")
    ready = "() => !document.querySelector('[data-widget=\"settings\"], .w-settings-pane')" if was_open else "() => Boolean(document.querySelector('[data-widget=\"settings\"], .w-settings-pane'))"
    r_tog = await eval_js(f"""window.__measureT(
      () => {{ const b = document.querySelector('[data-widget="settings-btn"] button, #settingsBtn'); if (b) b.click(); return !!b; }},
      {ready}
    )""")
    assert r_tog["ok"] and r_tog["syncMs"] < 40.0 and r_tog["totalMs"] < 85.0, f"settings_btn desktop toggle #{i} (was_open={was_open}) failed/slow: {r_tog}"
    await asyncio.sleep(0.04)

# Close Settings if open before tablet checks
if await eval_js("Boolean(document.querySelector('[data-widget=\"settings\"], .w-settings-pane'))"):
    await eval_js("document.querySelector('[data-widget=\"settings-btn\"] button, #settingsBtn')?.click()")
    await asyncio.sleep(0.15)

# 4. Tablet dark (1176x1568) Impromptu & Settings (<select data-action="window-select"> + #settingsBtn) latency budgets
await call("Emulation.setDeviceMetricsOverride", {"width": 1176, "height": 1568, "deviceScaleFactor": 1, "mobile": True, "hasTouch": True})
await asyncio.sleep(0.25)
for i in range(3):
    r_tproj = await eval_js("""window.__measureT(
      () => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'projects'); if (b) b.click(); return !!b; },
      () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'projects' && document.querySelectorAll('#stage .pane').length > 0
    )""")
    assert r_tproj["ok"], f"Tablet Projects switch failed: {r_tproj}"
    await asyncio.sleep(0.1)
    r_timp = await eval_js("""window.__measureT(
      () => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'impromptu'); if (b) b.click(); return !!b; },
      () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'impromptu' && document.querySelectorAll('#stage .pane').length > 0
    )""")
    assert r_timp["ok"] and r_timp["syncMs"] < 40.0 and r_timp["totalMs"] < 85.0, f"Impromptu tablet switch #{i} exceeded budget: {r_timp}"
    await asyncio.sleep(0.1)

# Switch to Settings via window-select dropdown (preset:settings) then close/reopen via #settingsBtn
r_tset_sel = await eval_js("""window.__measureT(
  () => {
    const sel = document.querySelector('select[data-action="window-select"]');
    if (!sel) return false;
    const opt = Array.from(sel.options).find(o => o.value === 'preset:settings' || (o.textContent || '').trim().toLowerCase() === 'settings');
    if (!opt) return false;
    sel.value = opt.value;
    sel.dispatchEvent(new Event('change', { bubbles: true }));
    return true;
  },
  () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
)""")
assert r_tset_sel["ok"] and r_tset_sel["syncMs"] < 40.0 and r_tset_sel["totalMs"] < 85.0, f"Settings tablet window-select exceeded budget: {r_tset_sel}"
await asyncio.sleep(0.15)
await eval_js("document.querySelector('[data-widget=\"settings-btn\"] button, #settingsBtn')?.click()")
await asyncio.sleep(0.15)
r_tset_btn = await eval_js("""window.__measureT(
  () => { const b = document.querySelector('[data-widget="settings-btn"] button, #settingsBtn'); if (b) b.click(); return !!b; },
  () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
)""")
assert r_tset_btn["ok"] and r_tset_btn["syncMs"] < 40.0 and r_tset_btn["totalMs"] < 85.0, f"Settings tablet #settingsBtn exceeded budget: {r_tset_btn}"
"#;

    run_settings_cdp_exclusive(&url, "settings_and_impromptu_switch_latency_budget", py).await;
    u.end().await;
}

#[tokio::test]
async fn settings_desktop_dark_window_switch_4x_latency_cdp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_path = tmp.path().join("config.toml");
    let primary_db = tmp.path().join("primary.db");
    let store_db = tmp.path().join("store.db");
    let long_prompt = "You are a specialized autonomous agent. ".repeat(30);
    let toml = format!(
        r#"
[store]
path = "{store}"

[[stores]]
alias = "primary"
path = "{primary}"

[ui]
stale_after_secs = 120
developer_mode = false
hot_reload = true
allow_restart = true
construction_mode = true

[ui.shortcuts]
leader = "Space"

[ui.feedback]
timeout_secs = 30

[ui.commands.custom_echo]
title = "Custom Echo"
command = "echo hello"

[upgrade]
enabled = true
allow_remote = false
poll_secs = 3600

[plugins]
roots = []

[plugins.demo]
enabled = true

[skills]
enforce_allowed_tools = true

[models]
default = "alpha"

[models.policy]
allowed_providers = ["local", "gemini"]
blocked_providers = []
require_https = true

[models.retry]
max_retries_per_target = 2
retry_backoff_ms = 200
failover_on_429 = true
failover_on_5xx = true
failover_on_4xx = false
failover_on_transport_error = true

[models.entries.alpha]
provider = "local"

[roles.lead]
system_prompt = "{prompt}"

[roles.worker]
error_target = "lead"
system_prompt = "{prompt}"

[roles.reviewer]
error_target = "lead"
watch_targets = ["impromptu"]
system_prompt = "{prompt}"

[roles.chat]
error_target = "lead"
watch_targets = ["general"]
system_prompt = "{prompt}"
"#,
        store = store_db.display(),
        primary = primary_db.display(),
        prompt = long_prompt,
    );
    std::fs::write(&cfg_path, toml).expect("write realistic settings config.toml");

    let (u, _db, _store) = Ui::start_seeded(
        "settings_desktop_dark_4x.db",
        |_store, _db| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;
    let url = format!("http://127.0.0.1:{}/", u.addr.port());

    let py = r#"
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await asyncio.sleep(0.25)

await eval_js("""
window.__measureT = async (actionFn, readyFn, maxWaitMs = 1200) => {
  return await new Promise((resolve) => {
    const t0 = performance.now();
    let maxDt = 0;
    let lastFrame = t0;
    let done = false;
    function trackRaf(now) {
      if (done) return;
      const dt = now - lastFrame;
      if (dt > maxDt) maxDt = dt;
      lastFrame = now;
      requestAnimationFrame(trackRaf);
    }
    requestAnimationFrame(trackRaf);
    const finish = (res) => {
      done = true;
      resolve({ ...res, maxDtMs: Number(maxDt.toFixed(2)) });
    };
    const acted = Boolean(actionFn());
    const syncMs = Number((performance.now() - t0).toFixed(2));
    if (!acted) { finish({ acted: false, ok: false, totalMs: syncMs, syncMs, raf1Ms: syncMs, readyMs: syncMs }); return; }
    requestAnimationFrame(() => {
      const raf1Ms = Number((performance.now() - t0).toFixed(2));
      const poll = () => {
        const nowMs = performance.now() - t0;
        if (readyFn()) {
          const readyMs = Number(nowMs.toFixed(2));
          requestAnimationFrame(() => {
            const settleMs = Number((performance.now() - t0).toFixed(2));
            finish({ acted: true, ok: true, totalMs: settleMs, syncMs, raf1Ms, readyMs });
          });
        } else if (nowMs >= maxWaitMs) {
          finish({ acted: true, ok: false, totalMs: Number(nowMs.toFixed(2)), syncMs, raf1Ms, readyMs: Number(nowMs.toFixed(2)) });
        } else {
          setTimeout(poll, 16);
        }
      };
      poll();
    });
  });
};
window.__cfgFetchCount = 0;
const origFetch = window.fetch.bind(window);
window.fetch = async (input, init) => {
  const url = typeof input === 'string' ? input : (input && input.url) || '';
  if (url.includes('/api/config')) window.__cfgFetchCount += 1;
  return await origFetch(input, init);
};
""")

samples = []
# Switch 0: initial cold click on #settingsBtn
s0 = await eval_js("""window.__measureT(
  () => { const b = document.querySelector('[data-widget="settings-btn"] button, button[title*="Settings" i], button[aria-label*="Settings" i]'); if (b) b.click(); return !!b; },
  () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
)""")
samples.append(("switch_0_btn", s0))

# Wait for post-paint progressive hydration of collapsed sections to complete
hydrated_ok = False
for _ in range(40):
    hydrated_ok = await eval_js("Boolean(document.querySelector('[data-settings-panel=\"structured\"] [data-config-field=\"models.default_model\"]') || document.querySelector('[data-settings-panel=\"structured\"] [data-config-section=\"roles\"] [data-config-field]'))")
    if hydrated_ok:
        break
    await asyncio.sleep(0.025)
assert hydrated_ok, "Post-paint progressive hydration did not populate collapsed sections"

res_check = await eval_js("""(() => {
  const resEntries = performance.getEntriesByType('resource');
  const settingsRes = resEntries
    .filter(e => e.name.includes('/widgets/settings/'))
    .map(e => e.name.split('/').slice(-2).join('/'));
  const cfgResourceCount = resEntries.filter(e => e.name.includes('/api/config')).length;
  const p = document.querySelector('.w-settings-pane');
  return {
    settingsRes,
    cfgFetchCount: window.__cfgFetchCount,
    cfgResourceCount,
    cards: p ? p.querySelectorAll('imp-state-card').length : -1,
    sections: p ? p.querySelectorAll('.w-settings-section').length : 0,
  };
})()""")
assert sorted(res_check["settingsRes"]) == [
    "settings/index.js",
    "settings/styles.js",
    "settings/toml.js",
    "settings/tree.js",
], f"Expected acyclic core Settings modules without lazy sub-tabs: {res_check}"
assert res_check["cfgFetchCount"] <= 1 and 1 <= res_check["cfgResourceCount"] <= 2, f"Expected deduplicated /api/config fetch (<=1 post-click, 1-2 total), got {res_check}"
assert res_check["cards"] <= 4, f"Expected lazy empty state cards (<=4), got {res_check}"
assert res_check["sections"] >= 20, f"Expected all sections rendered: {res_check}"

# Switches 1..3: Projects <-> Settings via .w-win-tab
for i in range(1, 4):
    await eval_js("""(() => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'projects'); if (b) b.click(); return !!b; })()""")
    await asyncio.sleep(0.15)
    si = await eval_js("""window.__measureT(
      () => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'settings'); if (b) b.click(); return !!b; },
      () => (document.querySelector('.w-win-tab.active')?.textContent || '').trim().toLowerCase() === 'settings' && document.querySelectorAll('#stage .pane').length > 0
    )""")
    samples.append((f"switch_{i}_tab", si))
    await asyncio.sleep(0.15)

for name, s in samples:
    assert s["ok"], f"{name} failed: {s}"
    assert s["syncMs"] < 50.0, f"{name} sync_ms {s['syncMs']}ms >= 50ms: {s}"
    is_cold = name == "switch_0_btn"
    dt_cap = 60.0 if is_cold else 35.0
    total_cap = 100.0 if is_cold else 85.0
    assert s["maxDtMs"] <= dt_cap, f"{name} rAF max_dt {s['maxDtMs']}ms > {dt_cap}ms: {s}"
    assert s["totalMs"] < total_cap, f"{name} total_ms {s['totalMs']}ms >= {total_cap}ms: {s}"

# Regression 1 (R1 finding #2): Aborting post-paint batch via General -> Plugins -> General must still hydrate & sync collapsed sections
await eval_js("document.querySelector('[data-settings-mode=\"raw\"]')?.click()")
await eval_js("document.querySelector('[data-settings-raw-fmt=\"json\"]')?.click()")
for _ in range(30):
    if await eval_js("Boolean(document.querySelector('[data-settings-panel=\"raw\"]:not([hidden]) textarea.w-settings-raw')?.value.includes('poll_secs'))"):
        break
    await asyncio.sleep(0.03)
aborted_ok = await eval_js("""(async () => {
  const ta = document.querySelector('textarea.w-settings-raw');
  const sp = document.querySelector('[data-settings-panel="structured"]');
  if (!ta || !sp) return false;
  const parsed = JSON.parse(ta.value);
  parsed.upgrade = { ...(parsed.upgrade || {}), poll_secs: 5400 };
  ta.value = JSON.stringify(parsed, null, 2);
  ta.dispatchEvent(new Event('input', { bubbles: true }));
  let bailed = false;
  const mo = new MutationObserver(() => {
    if (!bailed && !sp.hidden) {
      bailed = true;
      mo.disconnect();
      document.querySelector('[data-settings-mode="plugins"]')?.click();
    }
  });
  mo.observe(sp, { attributes: true, attributeFilter: ['hidden'] });
  document.querySelector('[data-settings-mode="structured"]')?.click();
  for (let i = 0; i < 30 && !bailed; i++) await new Promise(r => setTimeout(r, 10));
  mo.disconnect();
  return bailed;
})()""")
assert aborted_ok, "Failed to trigger mid-batch General -> Plugins abort"
await asyncio.sleep(0.08)
await eval_js("document.querySelector('[data-settings-mode=\"structured\"]')?.click()")
resync_info = None
for _ in range(40):
    resync_info = await eval_js("""(() => {
      const sp = document.querySelector('[data-settings-panel="structured"]');
      const poll = document.querySelector('[data-settings-panel="structured"] [data-config-field="upgrade.poll_secs"]');
      const storePath = document.querySelector('[data-settings-panel="structured"] [data-config-field="store.path"]');
      const skillsEnf = document.querySelector('[data-settings-panel="structured"] [data-config-field="skills.enforce_allowed_tools"]');
      const activeMode = sp?.dataset?.activeSettingsMode || '';
      return { activeMode, pollVal: poll ? poll.value : null, hasStore: Boolean(storePath), hasSkills: Boolean(skillsEnf) };
    })()""")
    if resync_info and resync_info["pollVal"] == "5400" and resync_info["hasStore"] and resync_info["hasSkills"]:
        break
    await asyncio.sleep(0.03)
assert resync_info and resync_info["pollVal"] == "5400" and resync_info["hasStore"] and resync_info["hasSkills"], f"Aborted post-paint batch did not resume/sync collapsed upgrade.poll_secs after General -> Plugins -> General: {resync_info}"
await eval_js("document.querySelector('[data-action=\"settings-discard\"]')?.click()")
await asyncio.sleep(0.05)

# Regression 2 (R1 finding #1): Bare inspector/scratch targets via IMP_OPEN_SETTINGS_SECTION must open Inspector tab (not General search)
for target, expected_facet in [("scratch", "scratch"), ("inspector", "plugins")]:
    await eval_js("document.querySelector('[data-settings-mode=\"structured\"]')?.click()")
    await asyncio.sleep(0.05)
    await eval_js(f"void window.IMP_OPEN_SETTINGS_SECTION({target!r})")
    routed = None
    for _ in range(40):
        routed = await eval_js("""(() => {
          const inspVisible = Boolean(document.querySelector('[data-settings-panel="inspector"]:not([hidden])'));
          const activeFacet = document.querySelector('[data-settings-panel="inspector"] .w-insp-facet-tabs [role="tab"][aria-selected="true"]')?.getAttribute('data-tab-id') || '';
          const searchVal = document.querySelector('[data-settings-search="1"]')?.value || '';
          return inspVisible && activeFacet ? { inspVisible, activeFacet, searchVal } : null;
        })()""")
        if routed and routed["activeFacet"] == expected_facet:
            break
        await asyncio.sleep(0.03)
    assert routed and routed["inspVisible"] and routed["activeFacet"] == expected_facet and routed["searchVal"] == "", f"Bare target {target!r} routed wrong: {routed}"

# Switch back to Projects before warm-cache reload so s_warm measures opening Settings from Projects
await eval_js("""(() => { const b = Array.from(document.querySelectorAll('.w-win-tab[data-window-id]')).find(e => e.textContent.trim().toLowerCase() === 'projects'); if (b) b.click(); return !!b; })()""")
await asyncio.sleep(0.15)

# Warm-cache reload + Settings open check
await eval_js("window.__preWarmReload = 1")
await call("Page.reload", {"ignoreCache": False})
warm_ready = False
for _ in range(120):
    try:
        warm_ready = await eval_js("Boolean(!window.__preWarmReload && document.documentElement.getAttribute('data-imp-boot') === 'ready' && window.IMP?.state?.() && document.getElementById('settingsBtn'))")
    except RuntimeError as exc:
        if not is_transient_nav_err(exc):
            raise
        warm_ready = False
    if warm_ready:
        break
    await asyncio.sleep(0.05)
assert warm_ready, "UI shell not ready after warm reload"
await call("Emulation.setDeviceMetricsOverride", {"width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False})
await eval_js("document.documentElement.setAttribute('data-theme', 'dark')")
await asyncio.sleep(0.25)
await eval_js("""
window.__measureT = async (actionFn, readyFn, maxWaitMs = 1200) => {
  return await new Promise((resolve) => {
    const t0 = performance.now();
    let maxDt = 0;
    let lastFrame = t0;
    let done = false;
    function trackRaf(now) {
      if (done) return;
      const dt = now - lastFrame;
      if (dt > maxDt) maxDt = dt;
      lastFrame = now;
      requestAnimationFrame(trackRaf);
    }
    requestAnimationFrame(trackRaf);
    const finish = (res) => { done = true; resolve({ ...res, maxDtMs: Number(maxDt.toFixed(2)) }); };
    const acted = Boolean(actionFn());
    const syncMs = Number((performance.now() - t0).toFixed(2));
    if (!acted) { finish({ acted: false, ok: false, totalMs: syncMs, syncMs, raf1Ms: syncMs, readyMs: syncMs }); return; }
    requestAnimationFrame(() => {
      const raf1Ms = Number((performance.now() - t0).toFixed(2));
      const poll = () => {
        const nowMs = performance.now() - t0;
        if (readyFn()) {
          const readyMs = Number(nowMs.toFixed(2));
          requestAnimationFrame(() => {
            const settleMs = Number((performance.now() - t0).toFixed(2));
            finish({ acted: true, ok: true, totalMs: settleMs, syncMs, raf1Ms, readyMs });
          });
        } else if (nowMs >= maxWaitMs) {
          finish({ acted: true, ok: false, totalMs: Number(nowMs.toFixed(2)), syncMs, raf1Ms, readyMs: Number(nowMs.toFixed(2)) });
        } else setTimeout(poll, 16);
      };
      poll();
    });
  });
};
""")
s_warm = await eval_js("""window.__measureT(
  () => { const b = document.querySelector('[data-widget="settings-btn"] button, button[title*="Settings" i], button[aria-label*="Settings" i]'); if (b) b.click(); return !!b; },
  () => Boolean(document.querySelector('[data-widget="settings"], .w-settings-pane'))
)""")
assert s_warm["ok"] and s_warm["totalMs"] < 95.0 and s_warm["maxDtMs"] <= 55.0, f"Warm Settings open exceeded budget: {s_warm}"
"#;

    run_settings_cdp_exclusive(&url, "settings_desktop_dark_window_switch_4x_latency", py).await;
    u.end().await;
}
