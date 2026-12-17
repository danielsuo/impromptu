//! API contract + Chrome CDP E2E regression tests for the Live Runtime Inspector & `*scratch*`
//! (v0.0.1 blocker `TODO #3`):
//! - `GET  /api/inspect` (plugins, hooks + `?event=` priority order, tools + door/policy/schema,
//!   JSON-RPC 2.0 `MethodSpec`s + schemas, layered config provenance + secret redaction, Store
//!   tables + live row counts, recent Store events & turn traces)
//! - `POST /api/inspect/dry-run` (side-effect-free RPC & tool JSON Schema + policy validation,
//!   plus isolated `store/read` fork simulation)
//! - `POST /api/inspect/scratch` (ephemeral, rolled-back `*scratch*` Store commit/read simulator;
//!   proves zero writes or watcher notifications on the live `Store`)
//! - Live Chrome CDP verification of Settings → `Inspector`, all facets, hook probe, `*scratch*`
//!   RPC/tool/Store explorer, `/inspect` command palette routing, and `C-h f` / `C-h s` chords at
//!   both `1440x900` (Dark) and `443x511` (Light) with zero horizontal overflow or console errors.

mod common;

use common::*;
use impromptu_store::backend::{CommitOp, StoreRead, StoreReadResult};
use impromptu_store::Store;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

fn seed_inspector_env(dir: &Path, db_path: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let plugins_root = dir.join("plugins");
    let plug_dir = plugins_root.join("inspector_fixture");
    std::fs::create_dir_all(&plug_dir).expect("mkdir plugin");
    let responder_path = plug_dir.join("responder.sh");
    std::fs::write(
        &responder_path,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\|"[^"]*"\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"plugin/hello"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"capabilities":{}}}\n' "$id" ;;
    *'"plugin/shutdown"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id"; exit 0 ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"method not found"}}\n' "$id" ;;
  esac
done
"#,
    )
    .expect("write responder.sh");
    std::fs::write(
        plug_dir.join("plugin.toml"),
        format!(
            r#"
name = "inspector_fixture"
version = "0.3.0"
rpc_version = 1
description = "Inspector test plugin with hooks, two-way/one-way tools, and table"
cmd = ["/bin/sh", "{responder}"]
handshake = true
emits = ["fixture.*"]

[capabilities]
allow = ["tools", "events.blocking", "events.observe", "events.emit", "tables"]
emit_allow = ["fixture.*"]
read_tables = ["fixture_items"]
write_tables = ["fixture_items"]

[[callbacks]]
pattern = "turn.*"
mode = "blocking"
priority = 12
state = "own"

[[callbacks]]
pattern = "tool.done"
mode = "async"
priority = 55
state = "none"
delivery = "reliable"

[[tools]]
name = "fixture_query"
description = "Query fixture items safely"
door = "two_way"

[tools.parameters]
type = "object"
required = ["query"]
additionalProperties = false

[tools.parameters.properties.query]
type = "string"
minLength = 1

[[tools]]
name = "fixture_destroy"
description = "Irreversibly delete fixture item"
door = "one_way"

[tools.parameters]
type = "object"
required = ["id"]

[tools.parameters.properties.id]
type = "string"

[[tables]]
name = "fixture_items"
primary_key = "id"

[[tables.columns]]
name = "id"
type = "text"

[[tables.columns]]
name = "label"
type = "text"
indexed = true
"#,
            responder = responder_path.display(),
        ),
    )
    .expect("write plugin.toml");

    let cfg_path = dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
model = "inspector-cfg-model"
api_key = "ui-secret-token-must-never-leak"

[store]
path = "{db}"
role = "reviewer"

[roles.reviewer]
model = "inspector-role-model"

[tool_policy]
confirm_one_way = true

[plugins]
paths = ["{plug}"]

[plugins.inspector_fixture]
enabled = true
grant_manifest = true

[plugins.tape]
enabled = false
"#,
            db = db_path.display(),
            plug = plug_dir.display(),
        ),
    )
    .expect("write config.toml");

    (cfg_path, plug_dir)
}

async fn start_inspector_ui() -> (tempfile::TempDir, Store, Ui) {
    let env_dir = tempfile::tempdir().expect("tempdir");
    let env_path = env_dir.path().to_path_buf();
    let (ui, _db, store) = Ui::start_seeded(
        "inspector.db",
        |s, _db| {
            common::upsert_agent(s, "inspector-seed", "worker", None, None, None);
            s.commit(
                &[],
                &[CommitOp::PutNode {
                    id: Some("live-node-1".into()),
                    tags: vec!["task".into()],
                    owner: "seed".into(),
                    body: json!({"title": "live task"}),
                }],
            )
            .expect("seed live-node-1");
        },
        move |mut cfg| {
            let (cfg_path, plugins_root) = seed_inspector_env(&env_path, &cfg.store_path);
            cfg.hot_reload = false;
            cfg.config_path = Some(cfg_path);
            cfg.plugin_roots.push(plugins_root);
            with_tape_plugin(cfg)
        },
    )
    .await;
    // Wait for background PluginHost initial reconcile to settle before sampling head_seq.
    let mut settled = false;
    let mut last_plugins = json!([]);
    for _ in 0..80 {
        let snap = ui.req("GET", "/api/inspect", None, 200).await;
        last_plugins = snap["plugins"].clone();
        settled = snap["plugins"].as_array().is_some_and(|ps| {
            ps.iter().any(|p| {
                p["name"] == "inspector_fixture"
                    && p["runtime"]["state"].as_str() == Some("running")
            })
        });
        if settled {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        settled,
        "inspector_fixture did not reach running state within 4s: {last_plugins}"
    );
    (env_dir, store, ui)
}

fn read_node_title(store: &Store, id: &str) -> Option<String> {
    match store.read(StoreRead::Node { id: id.into() }).expect("read node") {
        StoreReadResult::Node(Some(n)) => n.body["title"].as_str().map(str::to_string),
        _ => None,
    }
}

#[tokio::test]
async fn api_inspect_dry_run_and_scratch_introspect_live_runtime_with_zero_side_effects() {
    let (_tmp, store, ui) = start_inspector_ui().await;
    let seq_before = store.head_seq().expect("head_seq");
    let mut live_watch = store.subscribe_all().expect("subscribe_all");

    // 1. GET /api/inspect?event=turn.start
    let snap = ui.req("GET", "/api/inspect?event=turn.start", None, 200).await;
    let raw_snap = serde_json::to_string(&snap).unwrap();
    assert!(
        !raw_snap.contains("ui-secret-token-must-never-leak"),
        "GET /api/inspect leaked secret api_key"
    );
    assert_eq!(snap["event_filter"], json!("turn.start"));
    assert!(snap["summary"]["plugins_total"].as_u64().unwrap() >= 1);
    assert!(snap["plugins"].as_array().unwrap().iter().any(|p| p["name"] == "inspector_fixture"));

    // Hooks matched in non-decreasing priority order.
    let matched = snap["matched_hooks"].as_array().expect("matched_hooks");
    assert!(matched.iter().any(|h| h["plugin"] == "inspector_fixture" && h["priority"] == 12));
    for w in matched.windows(2) {
        assert!(w[0]["priority"].as_i64().unwrap() <= w[1]["priority"].as_i64().unwrap());
    }

    // Tools include kernel + store + plugin tools with door class & JSON Schemas.
    let tools = snap["tools"].as_array().expect("tools");
    assert!(tools.iter().any(|t| t["name"] == "get_input" && t["source_kind"] == "kernel"));
    assert!(
        tools.iter().any(|t| t["name"] == "fixture_query" && t["door"] == "two_way"),
        "missing fixture_query"
    );
    assert!(
        tools.iter().any(|t| t["name"] == "fixture_destroy" && t["door"] == "one_way"),
        "missing one_way fixture_destroy"
    );

    // JSON-RPC 2.0 MethodSpecs + schemas.
    let methods = snap["methods"].as_array().expect("methods");
    assert!(methods.iter().any(|m| m["method"] == "store/read" && m["input_schema"].is_object()));
    assert!(methods.iter().any(|m| m["method"] == "tools/call" && m["input_schema"].is_object()));

    // Layered config provenance (defaults -> config -> role:reviewer -> env -> runtime).
    let cfg_entries = snap["config"]["entries"].as_array().expect("config entries");
    let model_entry = cfg_entries.iter().find(|e| e["key"] == "model").expect("model entry");
    assert_eq!(model_entry["value"], json!("inspector-role-model"));
    assert_eq!(model_entry["source_kind"], json!("role"));
    assert!(model_entry["overridden"].as_array().unwrap().iter().any(|o| o["layer_id"] == "config"));

    // Store tables + recent events.
    let tables = snap["tables"].as_array().expect("tables");
    assert!(
        tables.iter().any(|t| t["name"] == "fixture_items" && t["owner"] == json!("inspector_fixture")),
        "missing fixture_items in {tables:?}"
    );
    assert!(!snap["recent_events"].as_array().unwrap().is_empty());

    // 2. POST /api/inspect/dry-run (RPC + simulated store/read + Tool)
    let rpc_ok = ui
        .req(
            "POST",
            "/api/inspect/dry-run",
            Some(
                &json!({
                    "kind": "rpc",
                    "method": "store/read",
                    "params": { "store": "default", "read": { "Node": { "id": "live-node-1" } } },
                    "simulate_read": true,
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(rpc_ok["dry_run"], json!(true));
    assert_eq!(rpc_ok["persisted"], json!(false));
    assert_eq!(rpc_ok["report"]["valid"], json!(true), "rpc_ok: {rpc_ok}");
    assert_eq!(
        rpc_ok["report"]["simulated_result"]["result"]["Node"]["body"]["title"],
        json!("live task"),
        "expected simulated read from forked snapshot: {rpc_ok}"
    );

    let rpc_bad = ui
        .req(
            "POST",
            "/api/inspect/dry-run",
            Some(
                &json!({
                    "kind": "rpc",
                    "method": "tools/call",
                    "params": { "name": 123, "turn": "bad" },
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(rpc_bad["report"]["valid"], json!(false));
    assert!(!rpc_bad["report"]["errors"].as_array().unwrap().is_empty());

    let tool_ok = ui
        .req(
            "POST",
            "/api/inspect/dry-run",
            Some(
                &json!({
                    "kind": "tool",
                    "name": "fixture_query",
                    "args": { "query": "hello" },
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(tool_ok["dry_run"], json!(true));
    assert_eq!(tool_ok["persisted"], json!(false));
    assert_eq!(tool_ok["report"]["valid"], json!(true), "tool_ok: {tool_ok}");
    assert_eq!(tool_ok["report"]["permitted"], json!(true));

    let tool_bad = ui
        .req(
            "POST",
            "/api/inspect/dry-run",
            Some(
                &json!({
                    "kind": "tool",
                    "name": "fixture_query",
                    "args": { "query": 42, "unexpected": true },
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(tool_bad["report"]["valid"], json!(false));

    let tool_one_way = ui
        .req(
            "POST",
            "/api/inspect/dry-run",
            Some(
                &json!({
                    "kind": "tool",
                    "name": "fixture_destroy",
                    "args": { "id": "x1" },
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(tool_one_way["report"]["door"], json!("one_way"));
    assert_eq!(tool_one_way["dry_run"], json!(true));
    assert_eq!(tool_one_way["persisted"], json!(false));

    // 3. POST /api/inspect/scratch: uncommitted Store commit + CAS + read-back; zero live writes
    let scratch = ui
        .req(
            "POST",
            "/api/inspect/scratch",
            Some(
                &json!({
                    "preconditions": [{ "NodeVersion": { "id": "live-node-1", "expected": 1 } }],
                    "ops": [
                        {
                            "PutNode": {
                                "id": "scratch-ui-1",
                                "tags": ["note"],
                                "owner": "agent:seed",
                                "body": { "title": "ephemeral scratch note" }
                            }
                        },
                        {
                            "PutNode": {
                                "id": "live-node-1",
                                "tags": ["task"],
                                "owner": "agent:seed",
                                "body": { "title": "mutated only in scratch" }
                            }
                        }
                    ],
                    "reads": [{ "Node": { "id": "scratch-ui-1" } }],
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(scratch["ok"], json!(true), "scratch failed: {scratch}");
    assert_eq!(scratch["rolled_back"], json!(true));
    assert_eq!(scratch["diff"]["nodes_created"].as_array().unwrap().len(), 1);
    assert_eq!(scratch["diff"]["nodes_updated"].as_array().unwrap().len(), 1);
    assert_eq!(
        scratch["reads"][0]["result"]["Node"]["body"]["title"],
        json!("ephemeral scratch note")
    );

    // 4. Regression: adding an unseeded plugin to config.toml after boot must be discovered
    // read-only by GET /api/inspect and POST /api/inspect/scratch (both empty=false & empty=true)
    // with ZERO live Store writes (head_seq unchanged, 0 watch events).
    let extra_plug_dir = _tmp.path().join("plugins/unseeded_probe");
    std::fs::create_dir_all(&extra_plug_dir).expect("mkdir unseeded_probe");
    std::fs::write(
        extra_plug_dir.join("plugin.toml"),
        r#"
name = "unseeded_probe"
version = "0.1.0"
rpc_version = 1
cmd = ["impromptu-unseeded-probe"]

[capabilities]
allow = ["tools"]

[[tools]]
name = "unseeded_ping"
description = "Ping from unseeded plugin"
door = "read"

[tools.parameters]
type = "object"
"#,
    )
    .expect("write unseeded_probe/plugin.toml");
    let cfg_path = _tmp.path().join("config.toml");
    let prev_cfg = std::fs::read_to_string(&cfg_path).expect("read config.toml");
    let updated_cfg = prev_cfg.replace(
        "[plugins.inspector_fixture]",
        "[plugins.unseeded_probe]\nenabled = true\ngrant_manifest = true\n\n[plugins.inspector_fixture]",
    );
    let updated_cfg = updated_cfg.replace(
        "paths = [",
        &format!("paths = [\"{}\", ", extra_plug_dir.display()),
    );
    std::fs::write(&cfg_path, updated_cfg).expect("update config.toml");

    let snap2 = ui.req("GET", "/api/inspect", None, 200).await;
    assert!(
        snap2["plugins"].as_array().unwrap().iter().any(|p| p["name"] == "unseeded_probe"),
        "expected unseeded_probe in read-only GET /api/inspect"
    );
    let head_after = store.head_seq().expect("head_seq after unseeded GET /api/inspect");
    assert_eq!(
        head_after,
        seq_before,
        "GET /api/inspect must NOT seed plugins into the live Store (events: {:?})",
        store.events_since(seq_before, None).unwrap_or_default()
    );

    let scratch_empty = ui
        .req(
            "POST",
            "/api/inspect/scratch",
            Some(
                &json!({
                    "empty": true,
                    "ops": [{
                        "PutNode": {
                            "id": "empty-scratch-1",
                            "tags": ["note"],
                            "owner": "inspector",
                            "body": { "title": "from empty fork" }
                        }
                    }],
                    "reads": [{ "Node": { "id": "live-node-1" } }],
                })
                .to_string(),
            ),
            200,
        )
        .await;
    assert_eq!(scratch_empty["ok"], json!(true));
    assert_eq!(scratch_empty["rolled_back"], json!(true));
    assert_eq!(
        scratch_empty["reads"][0]["result"]["Node"],
        Value::Null,
        "empty=true must start from an empty snapshot without reading live Store"
    );

    // Live Store head_seq, rows, and watchers remain 100% untouched.
    assert_eq!(store.head_seq().expect("head_seq after"), seq_before);
    assert_eq!(read_node_title(&store, "scratch-ui-1"), None);
    assert_eq!(read_node_title(&store, "live-node-1").as_deref(), Some("live task"));
    assert!(
        tokio::time::timeout(Duration::from_millis(40), live_watch.recv()).await.is_err(),
        "inspect & scratch endpoints must never emit live store watch events"
    );

    ui.end().await;
}

#[tokio::test]
async fn inspector_ui_cdp_facets_scratch_palette_and_ch_chords_desktop_and_mobile() {
    if !require_chrome_or_skip("inspector_ui_cdp_facets_scratch_palette_and_ch_chords") {
        return;
    }
    let (_tmp, store, ui) = start_inspector_ui().await;
    let seq_before = store.head_seq().expect("head_seq");
    let url = format!("http://{}/", ui.addr);
    let chrome = cdp_chrome_bin().expect("chrome").display().to_string();

    let py = r#"
import asyncio, base64, json, os, subprocess, sys, tempfile, urllib.request
import websockets

CHROME, URL = sys.argv[1], sys.argv[2]
SHOTS_DIR = os.environ.get("IMP_CAPTURE_SHOTS_DIR", "")

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            CHROME, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--remote-debugging-port=0", f"--user-data-dir={udir}",
            "--window-size=1440,900", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(60):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=25*1024*1024) as ws:
                mid = 0
                js_errs = []
                console_errs = []

                async def send(method, params=None):
                    nonlocal mid
                    mid += 1
                    cur = mid
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cur:
                            if "error" in msg:
                                raise RuntimeError(f"{method}: {msg['error']}")
                            return msg.get("result", {})
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            js_errs.append(str(msg.get("params")))
                        elif m == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            console_errs.append(str(msg.get("params")))

                async def ev(expr):
                    r = await send("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"eval error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                async def wait_for(expr, timeout=8.0, label="condition"):
                    end = asyncio.get_event_loop().time() + timeout
                    last = None
                    while asyncio.get_event_loop().time() < end:
                        last = await ev(expr)
                        if last:
                            return last
                        await asyncio.sleep(0.08)
                    diag = await ev("JSON.stringify({ url: location.href, panel: !!document.querySelector('[data-settings-panel=\"inspector\"]'), hidden: document.querySelector('[data-settings-panel=\"inspector\"]')?.hidden, tools: Array.from(document.querySelectorAll('[data-inspect-tool]')).map(e => e.getAttribute('data-inspect-tool')), rootText: (document.querySelector('[data-runtime-inspector]')?.textContent || '').slice(0, 200) })")
                    raise AssertionError(f"timed out waiting for {label} (last={last}, diag={diag}, js_errs={js_errs}, console_errs={console_errs})")

                async def snap(name):
                    if not SHOTS_DIR:
                        return
                    os.makedirs(SHOTS_DIR, exist_ok=True)
                    r = await send("Page.captureScreenshot", {"format": "png"})
                    with open(os.path.join(SHOTS_DIR, f"{name}.png"), "wb") as f:
                        f.write(base64.b64decode(r["data"]))

                await send("Page.enable")
                await send("Runtime.enable")

                await wait_for("typeof window.IMP_OPEN_SETTINGS_SECTION === 'function' && Boolean(document.querySelector('[data-widget=\"omni-btn\"]'))", label="app + palette boot")

                # 1. C-h f self-documenting two-key chord opens Settings -> Inspector -> Tools
                await ev("""(() => {
                  if (document.activeElement && document.activeElement.blur) document.activeElement.blur();
                  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'h', ctrlKey: true, bubbles: true, cancelable: true }));
                  document.dispatchEvent(new KeyboardEvent('keydown', { key: 'f', bubbles: true, cancelable: true }));
                  return true;
                })()""")
                await wait_for("""(() => {
                  const p = document.querySelector('[data-settings-panel="inspector"]');
                  return p && !p.hidden && document.querySelector('[data-inspect-tool="fixture_query"]') !== null;
                })()""", label="C-h f opens Inspector -> Tools with fixture_query")
                await snap("inspector_tools_1440_dark")

                # 2. Click "Dry-run" on fixture_query -> opens *scratch* tool dry-run and validates
                await ev("""(() => {
                  const row = document.querySelector('[data-inspect-tool="fixture_query"]');
                  const btn = row.querySelector('[data-action="inspector-try-tool"]');
                  btn.click();
                  return true;
                })()""")
                await wait_for("document.querySelector('[data-action=\"scratch-tool-run\"]') !== null", label="scratch tool form")
                await ev("document.querySelector('[data-action=\"scratch-tool-run\"]').click()")
                res_txt = await wait_for("""(() => {
                  const r = document.querySelector('[data-scratch-result]');
                  return r && r.textContent.includes('fixture_query') ? r.textContent : '';
                })()""", label="scratch tool dry-run result")
                assert "fixture_query" in res_txt, f"unexpected tool dry-run result: {res_txt}"

                # 3. Switch *scratch* to Store Commit and simulate an uncommitted node commit
                await ev("""(() => {
                  const tab = document.querySelector('[data-inspector-scratch] [data-scratch-mode="commit"]');
                  tab.click();
                  return true;
                })()""")
                await wait_for("document.querySelector('[data-action=\"scratch-commit-run\"]') !== null", label="scratch commit form")
                seq_pre = await ev("(async () => (await (await fetch('/api/inspect')).json()).head_seq)()")
                await ev("document.querySelector('[data-action=\"scratch-commit-run\"]').click()")
                store_txt = await wait_for("""(() => {
                  const r = document.querySelector('[data-scratch-result="ok"]');
                  return r && /rolled_back|rolled back/i.test(r.textContent) ? r.textContent : '';
                })()""", label="scratch store rolled back result")
                assert "rolled_back" in store_txt or "rolled back" in store_txt.lower(), f"missing rollback receipt: {store_txt}"
                seq_post = await ev("(async () => (await (await fetch('/api/inspect')).json()).head_seq)()")
                assert seq_post == seq_pre, f"*scratch* mutated live head_seq: {seq_pre} -> {seq_post}"
                await snap("inspector_scratch_1440_dark")

                # 4. Walk remaining facets: Plugins, Hooks (+ event probe), RPC Methods, Config, Tables, Live Trace
                for fid, sel in [
                    ("plugins", '[data-inspect-plugin="inspector_fixture"]'),
                    ("hooks", '[data-inspector-list="hooks"]'),
                    ("methods", '[data-inspect-method="store/read"]'),
                    ("config", '[data-inspect-config-key="model"]'),
                    ("tables", '[data-inspect-table="fixture_items"]'),
                    ("trace", '[data-inspector-list="trace"]'),
                ]:
                    await ev(f"document.querySelector('[data-runtime-inspector] [data-inspector-facet=\"{fid}\"]').click()")
                    await wait_for(f"document.querySelector('{sel}') !== null", label=f"facet {fid}")

                # Verify Config never leaks redacted secret and shows role provenance
                cfg_check = await ev("""(() => {
                  document.querySelector('[data-runtime-inspector] [data-inspector-facet="config"]').click();
                  const txt = document.querySelector('[data-runtime-inspector]').textContent || '';
                  return { leaked: txt.includes('ui-secret-token-must-never-leak'), hasRole: txt.includes('inspector-role-model') };
                })()""")
                assert not cfg_check["leaked"], "UI leaked secret api_key"
                assert cfg_check["hasRole"], "UI missing role-layer model provenance"
                await snap("inspector_config_1440_dark")

                # Verify Command Palette `/inspect hooks turn.start` provider wires directly into Inspector -> Hooks
                palette_ok = await ev("""(async () => {
                  const items = await window.IMP_COMMANDS.listCommands('/inspect hooks turn.start', {});
                  const hit = items.find(i => i.id === 'cmd:inspect');
                  if (!hit) return false;
                  return await window.IMP_COMMANDS.runCommand('/inspect hooks turn.start', {});
                })()""")
                assert palette_ok, "cmd:inspect missing from command palette"
                await wait_for("""(() => {
                  const probe = document.querySelector('[data-inspector-event-probe]');
                  return probe && probe.value === 'turn.start';
                })()""", label="palette /inspect hooks turn.start")

                # Verify desktop 1440x900 zero horizontal overflow
                d_ovf = await ev("""(() => {
                  const r = document.querySelector('[data-runtime-inspector]');
                  return r.scrollWidth - r.clientWidth;
                })()""")
                assert d_ovf <= 1, f"desktop inspector overflow: {d_ovf}px"

                # 5. Mobile 443x511 Light theme check (zero horizontal overflow)
                await send("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 511, "deviceScaleFactor": 2, "mobile": True,
                })
                await ev("document.documentElement.setAttribute('data-theme', 'light')")
                await asyncio.sleep(0.15)
                m_ovf = await ev("""(() => {
                  const s = document.querySelector('.w-settings-scroll');
                  return s ? (s.scrollWidth - s.clientWidth) : 0;
                })()""")
                assert m_ovf <= 1, f"mobile 443x511 light overflow: {m_ovf}px"
                await snap("inspector_hooks_443_light")

                assert not js_errs, f"uncaught JS exceptions: {js_errs}"
                assert not console_errs, f"console.error calls: {console_errs}"
        finally:
            proc.kill()
            proc.wait()

asyncio.run(main())
"#;

    let out = run_cdp_python_script(py, &[&chrome, &url]).await.expect("cdp python");
    assert!(
        out.status.success(),
        "inspector CDP failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    // Even after interactive Chrome CDP *scratch* runs, live nodes are untouched and no scratch nodes persisted.
    let _ = seq_before;
    assert_eq!(read_node_title(&store, "live-node-1").as_deref(), Some("live task"));
    assert_eq!(read_node_title(&store, "scratch-demo-1"), None);

    ui.end().await;
}

#[tokio::test]
async fn retired_builtin_plugin_is_pruned_and_clears_inspector_warnings_api_and_cdp() {
    let env_dir = tempfile::tempdir().expect("tempdir");
    let db_path = env_dir.path().join("retired_builtin.db");
    let cfg_path = env_dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins]\npaths = []\n").expect("write config.toml");

    let store_plug_dir = env_dir.path().join("builtins/store_fixture");
    std::fs::create_dir_all(&store_plug_dir).expect("mkdir store_fixture");
    std::fs::write(
        store_plug_dir.join("plugin.toml"),
        r#"
name = "store_fixture"
version = "0.1.0"
rpc_version = 1
description = "Active builtin owning tags_apply"
cmd = ["impromptu-store-fixture"]

[capabilities]
allow = ["tools"]

[[tools]]
name = "tags_apply"
description = "Apply canonical tags"
door = "two_way"

[tools.parameters]
type = "object"
"#,
    )
    .expect("write store_fixture/plugin.toml");

    // Leftover materialized manifest matching the retired `tags` builtin consolidated into `store`.
    let retired_tags_dir = env_dir.path().join("state_plugins/tags");
    std::fs::create_dir_all(&retired_tags_dir).expect("mkdir retired tags");
    std::fs::write(
        retired_tags_dir.join("plugin.toml"),
        r#"
name = "tags"
version = "0.1.0"
rpc_version = 1
description = "Retired standalone tags builtin"
cmd = ["impromptu-tags"]
emits = ["tags.applied", "tags.merged", "nodes.merged"]
consumes = ["node.put"]

[capabilities]
allow = ["tools", "tables", "events.emit", "events.observe"]
emit_allow = ["tags.applied", "tags.merged", "nodes.merged"]
tables_allow = ["tags"]

[[tables]]
name = "tags"
access = "read_write"

[[callbacks]]
pattern = "node.put"
mode = "observe"
state = "none"

[[tools]]
name = "tags_apply"
description = "Legacy duplicate tags_apply"
door = "two_way"

[tools.parameters]
type = "object"
"#,
    )
    .expect("write tags/plugin.toml");

    let start_with_builtins = |roots: Vec<std::path::PathBuf>| {
        let db = db_path.clone();
        let cfg_p = cfg_path.clone();
        async move {
            let mut cfg = impromptu_ui::ServerConfig::new(&db).with_builtin_plugin_roots(roots);
            cfg.port = 0;
            cfg.hot_reload = false;
            cfg.config_path = Some(cfg_p);
            let srv = impromptu_ui::start_server(cfg).await.expect("start_server");
            let addr = srv.addr();
            Ui { _tmp: tempfile::tempdir().expect("ui tmp"), addr, srv }
        }
    };

    // 1. Pre-upgrade host seeds both `store_fixture` and `tags` as `source = "builtin"`.
    let store = impromptu_store::open_store_path(&db_path).expect("open store");
    let ui_old = start_with_builtins(vec![store_plug_dir.clone(), retired_tags_dir.clone()]).await;
    let old_plugins = ui_old.req("GET", "/api/plugins", None, 200).await;
    assert!(
        old_plugins["plugins"].as_array().unwrap().iter().any(|p| p["name"] == "tags"),
        "expected legacy tags builtin seeded: {old_plugins}"
    );
    assert!(
        !old_plugins["graph"]["report"]["errors"].as_array().unwrap().is_empty(),
        "expected duplicate/unowned-table contract errors while retired tags is present"
    );
    let old_inspect = ui_old.req("GET", "/api/inspect", None, 200).await;
    let old_warnings = old_inspect["contract_warnings"].as_array().unwrap();
    assert_eq!(old_warnings.len(), 4, "expected 4 tags contract warnings, got: {old_warnings:?}");
    ui_old.end().await;

    // 2. Upgraded host drops `tags` from `builtin_plugin_roots` while the stale manifest stays on
    //    disk (mirroring `~/.local/state/impromptu/plugins/tags/plugin.toml`).
    assert!(retired_tags_dir.join("plugin.toml").is_file());
    let ui_new = start_with_builtins(vec![store_plug_dir.clone()]).await;

    let new_inspect = ui_new.req("GET", "/api/inspect", None, 200).await;
    assert_eq!(
        new_inspect["contract_warnings"],
        json!([]),
        "retired builtin warnings leaked into /api/inspect: {new_inspect}"
    );
    assert_eq!(new_inspect["summary"]["warnings_count"], json!(0));
    let insp_names: Vec<&str> = new_inspect["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(insp_names, vec!["store_fixture"]);

    let new_plugins = ui_new.req("GET", "/api/plugins", None, 200).await;
    let plug_names: Vec<&str> = new_plugins["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert_eq!(plug_names, vec!["store_fixture"]);
    assert_eq!(new_plugins["graph"]["report"]["errors"], json!([]));
    assert_eq!(new_plugins["graph"]["report"]["warnings"], json!([]));
    assert!(
        store.raw_table_get("plugins", "tags").expect("raw_table_get").is_none(),
        "retired builtin row must be deleted from Store without leaving a tombstone"
    );

    // 3. Live Chrome CDP check at the reported 1920x2092 viewport: Settings -> Inspector renders
    //    zero warning banners, no `tags` card, and zero JS/console/HTTP errors.
    if require_chrome_or_skip("retired_builtin_plugin_inspector_cdp") {
        let url = format!("http://{}/?ltw=5m", ui_new.addr);
        let chrome = cdp_chrome_bin().expect("chrome").display().to_string();
        let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, urllib.request
import websockets

CHROME, URL = sys.argv[1], sys.argv[2]

async def main():
    tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
    os.makedirs(tmp_root, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
        proc = subprocess.Popen([
            CHROME, "--headless=new", "--no-sandbox", "--disable-gpu",
            "--disable-dev-shm-usage", "--remote-debugging-port=0",
            f"--user-data-dir={udir}", "--window-size=1920,2092", URL,
        ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            port = None
            for _ in range(60):
                try:
                    with open(f"{udir}/DevToolsActivePort") as f:
                        port = f.read().splitlines()[0].strip()
                    targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                    if any(t.get("type") == "page" for t in targets):
                        break
                except Exception:
                    pass
                await asyncio.sleep(0.1)
            assert port, "DevToolsActivePort not ready"
            targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
            ws_url = [t for t in targets if t.get("type") == "page"][0]["webSocketDebuggerUrl"]

            async with websockets.connect(ws_url, max_size=16*1024*1024) as ws:
                mid = 0
                js_errs, console_errs, http_errs = [], [], []

                async def send(method, params=None):
                    nonlocal mid
                    mid += 1
                    cur = mid
                    await ws.send(json.dumps({"id": cur, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("id") == cur:
                            if "error" in msg:
                                raise RuntimeError(f"{method}: {msg['error']}")
                            return msg.get("result", {})
                        m = msg.get("method")
                        if m == "Runtime.exceptionThrown":
                            js_errs.append(str(msg.get("params")))
                        elif m == "Runtime.consoleAPICalled" and msg.get("params", {}).get("type") == "error":
                            console_errs.append(str(msg.get("params")))
                        elif m == "Network.responseReceived":
                            resp = msg.get("params", {}).get("response", {})
                            if resp.get("status", 0) >= 400:
                                http_errs.append(f"{resp.get('status')} {resp.get('url')}")

                async def ev(expr):
                    r = await send("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"eval error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                async def wait_for(expr, timeout=10.0, label="condition"):
                    end = asyncio.get_event_loop().time() + timeout
                    while asyncio.get_event_loop().time() < end:
                        val = await ev(expr)
                        if val:
                            return val
                        await asyncio.sleep(0.08)
                    raise AssertionError(f"timed out waiting for {label} (js={js_errs}, console={console_errs}, http={http_errs})")

                await send("Page.enable")
                await send("Runtime.enable")
                await send("Network.enable")
                await send("Emulation.setDeviceMetricsOverride", {
                    "width": 1920, "height": 2092, "deviceScaleFactor": 1, "mobile": False,
                })
                await wait_for("typeof window.IMP_OPEN_SETTINGS_SECTION === 'function'", label="settings opener")
                await ev("window.IMP_OPEN_SETTINGS_SECTION('inspector')")
                await wait_for("""(() => {
                  const p = document.querySelector('[data-settings-panel="inspector"]');
                  return p && !p.hidden && document.querySelector('[data-inspect-plugin="store_fixture"]') !== null;
                })()""", label="Inspector -> Plugins with store_fixture")

                snap = await ev("""(() => {
                  const root = document.querySelector('[data-runtime-inspector]');
                  const wh = root.querySelector('.w-insp-warnings');
                  const summary = (root.querySelector('[data-inspector-summary]')?.textContent || '').trim();
                  return {
                    hasTags: root.querySelector('[data-inspect-plugin="tags"]') !== null,
                    warningsHidden: Boolean(wh && wh.hidden),
                    warningCount: wh ? wh.children.length : -1,
                    warningText: wh ? wh.textContent.trim() : '',
                    summary,
                    overflow: root.scrollWidth - root.clientWidth,
                  };
                })()""")
                assert not snap["hasTags"], f"retired tags plugin rendered: {snap}"
                assert snap["warningsHidden"] and snap["warningCount"] == 0, f"unexpected warning banners: {snap}"
                assert "warning" not in snap["summary"].lower(), f"unexpected warning badge: {snap}"
                assert snap["overflow"] <= 1, f"inspector overflow at 1920x2092: {snap}"
                assert not js_errs, f"JS errors: {js_errs}"
                assert not console_errs, f"console errors: {console_errs}"
                assert not http_errs, f"HTTP errors: {http_errs}"
        finally:
            proc.kill()
            proc.wait()

asyncio.run(main())
"#;
        let out = run_cdp_python_script(py, &[&chrome, &url]).await.expect("cdp python");
        assert!(
            out.status.success(),
            "retired builtin inspector CDP failed ({:?}):\nstdout: {}\nstderr: {}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    ui_new.end().await;
}
