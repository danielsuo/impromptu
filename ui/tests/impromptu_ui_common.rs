//! Shared fixture and Chrome CDP helpers for `impromptu_ui_test` submodules.

use agent_test_common::http::raw_http;
use impromptu_skills::{sync_skills_state_to_store, SkillEntry, SkillsState};
use impromptu_store::{apply_tags, ApplyTagsReq, Caller, Handle, NodePutReq, Store};
use impromptu_swarm::{ActorUpsertReq};
use impromptu_tape::TraceDb;
use impromptu_ui::{start_server, ServerConfig, ServerHandle};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::PathBuf;
use tempfile::{tempdir, TempDir};

pub struct SeededTmuxUi {
    pub _dir: TempDir,
    pub test_cfg_path: PathBuf,
    pub srv: ServerHandle,
    pub addr: SocketAddr,
}

pub fn upsert_test_agent(s: &Store, id: &str, model: &str, working_on: Option<&str>) {
    impromptu_swarm::actor_upsert_host_spawn(
        s,
        &Caller::new(id),
        ActorUpsertReq {
            id: Some(id.into()),
            handles: vec![format!("agent:{id}"), "role:worker".into()],
            working_on: working_on.map(str::to_string),
            spec: Some(json!({})),
            meta: Some(json!({"model": model})),
            ..Default::default()
        },
        &["role:worker".into()],
    )
    .unwrap();
}

pub fn put_task(s: &Store, caller: &Caller, id: &str, title: &str, status: &str) {
    let req = NodePutReq {
        id: Some(id.into()),
        tags: vec!["task".into()],
        body: json!({"title": title, "status": status}),
        ..Default::default()
    };
    s.node_put(caller, req).unwrap();
}

pub async fn seed_tmux_ui_fixture() -> SeededTmuxUi {
    let dir = tempdir().unwrap();
    let db = dir.path().join("store.db");
    let store = impromptu_store::open_store_path(&db).unwrap();
    let human = impromptu_store::human_caller();
    upsert_test_agent(&store, "worker-a", "fast/m1", Some("task-1"));
    upsert_test_agent(&store, "worker-b", "fast/m2", None);
    put_task(&store, &human, "task-1", "First task", "open");
    put_task(&store, &human, "task-2", "Second task", "in_progress");
    store
        .edge_put_kind(&human, "task-2", &Handle::Agent("worker-b".into()), "assigned")
        .unwrap();
    let tag_node = |id: &str, add: Vec<&str>| {
        let req = ApplyTagsReq {
            node_id: id.into(),
            add: add.into_iter().map(str::to_string).collect(),
            ..Default::default()
        };
        apply_tags(&store, &human, req).unwrap();
    };
    tag_node("task-1", vec!["ui", "auth"]);
    tag_node("task-2", vec!["ui"]);

    let sk_path = dir.path().join("sk/demo/SKILL.md");
    std::fs::create_dir_all(sk_path.parent().unwrap()).unwrap();
    std::fs::write(&sk_path, "# Demo Skill\nHelps worker-b.\n").unwrap();
    let sk_state = SkillsState {
        loaded_count: 1,
        invocable: vec!["demo-skill".into()],
        available: vec![SkillEntry {
            name: "demo-skill".into(),
            description: "Demo skill".into(),
            source: sk_path.display().to_string(),
            path: Some(sk_path.display().to_string()),
            enabled: true,
            model_invocable: true,
            user_invocable: true,
        }],
        ..Default::default()
    };
    sync_skills_state_to_store(&store, &Caller::new("worker-b"), "worker-b", Some("worker"), &sk_state)
        .unwrap();

    let tdb = TraceDb::open(impromptu_tape::traces_db_path_for_store(&db)).unwrap();
    tdb.append("worker-b", 1, 0, "turn.start", json!({"text": "investigating task-2"})).unwrap();

    std::fs::write(
        dir.path().join("models.json"),
        serde_json::to_vec(&json!({
            "default_model": "fast/m1",
            "models": [
                {"id": "fast/m1", "provider": "cloud_a", "no_limit": true, "status": "live"},
                {"id": "fast/m2", "provider": "cloud_a"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let test_cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &test_cfg_path,
        "[ui]\nstale_after_secs = 42\n\n[swarm]\napi_key = \"test-secret-keep\"\nmax_workers = 3\n",
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db).with_config_path(&test_cfg_path);
    cfg.port = 0;
    cfg.plugin_roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../plugins/tape"));
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();
    SeededTmuxUi { _dir: dir, test_cfg_path, srv, addr }
}

#[path = "common.rs"]
#[allow(dead_code)]
mod cdp_common;

pub use cdp_common::{require_cdp_enabled, require_chrome_or_skip};

pub async fn run_seeded_cdp(body_py: &str) {
    let fx = seed_tmux_ui_fixture().await;
    let ran = run_chrome_cdp(fx.addr, body_py).await;
    if require_cdp_enabled() {
        assert!(ran, "IMP_REQUIRE_CDP=1: run_chrome_cdp skipped");
    }
    fx.srv.shutdown().await;
}

pub async fn http_send_with_origin(
    addr: SocketAddr,
    method: &str,
    path: &str,
    origin: Option<&str>,
    body: Option<Value>,
) -> (u16, String, String, Option<Value>) {
    let payload = body.map(|v| v.to_string());
    let mut hdrs = Vec::new();
    if let Some(o) = origin {
        hdrs.push(("Origin", o));
    }
    let reply = raw_http(addr, method, path, &hdrs, payload.as_deref()).await;
    let body = reply.body().to_string();
    let parsed = serde_json::from_str::<Value>(&body).ok();
    (reply.status, reply.headers, body, parsed)
}

pub async fn http_send(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, String, Option<Value>) {
    let (st, _, b, p) = http_send_with_origin(addr, method, path, None, body).await;
    (st, b, p)
}

pub async fn tmux_cmd(addr: SocketAddr, cmd: &str) -> Value {
    let (st, _, body) = http_send(addr, "POST", "/tmux/api/cmd", Some(json!({"cmd": cmd}))).await;
    assert_eq!(st, 200, "tmux cmd failed: {cmd}");
    body.unwrap()
}

pub async fn pane_select(addr: SocketAddr, payload: Value) -> Value {
    let body = json!({"kind": "pane.select", "priority": 10, "payload": payload});
    let (st, _, res) = http_send(addr, "POST", "/tmux/api/event", Some(body)).await;
    assert_eq!(st, 200, "pane.select failed");
    res.unwrap()
}

pub fn find_pane<'a>(node: &'a Value, target_id: &str) -> Option<&'a Value> {
    if node.get("id").and_then(|v| v.as_str()) == Some(target_id) {
        return Some(node);
    }
    node.get("a")
        .and_then(|a| find_pane(a, target_id))
        .or_else(|| node.get("b").and_then(|b| find_pane(b, target_id)))
}

static CDP_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

pub async fn run_chrome_cdp(addr: SocketAddr, body_py: &str) -> bool {
    let req = require_cdp_enabled();
    let Some(chrome) = cdp_common::cdp_chrome_bin_opt(req) else {
        return false;
    };
    let Some(py_bin) = cdp_common::cdp_python_bin_opt(req) else {
        return false;
    };
    let _permit = CDP_SLOTS.acquire().await.unwrap();
    let indented: String = body_py.lines().map(|l| format!("                {l}\n")).collect();
    let py = format!(
        r#"
import asyncio, json, os, subprocess, tempfile, time, urllib.request, sys
try:
    import websockets
except Exception:
    sys.exit(77)

url = sys.argv[1]
chrome_bin = os.environ.get("IMP_CHROME_BIN") or "/usr/bin/google-chrome"
tmp_base = os.environ.get("TEST_TMPDIR") or os.environ.get("SWARM_TMP_ROOT") or None
with tempfile.TemporaryDirectory(dir=tmp_base, ignore_cleanup_errors=True) as udir:
    p = subprocess.Popen(
        [chrome_bin, "--headless=new", "--no-sandbox", "--disable-gpu",
         "--window-size=1280,900", f"--user-data-dir={{udir}}", "--remote-debugging-port=0", url],
        stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
    )
    ws_url = None
    try:
        for _ in range(80):
            time.sleep(0.15)
            try:
                with open(f"{{udir}}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{{port}}/json").read())
                page = next(t for t in targets if t.get("type") == "page")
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
                    await ws.send(json.dumps({{"id": cid, "method": method, "params": params or {{}}}}))
                    while True:
                        msg = json.loads(await ws.recv())
                        if msg.get("method") == "Runtime.exceptionThrown":
                            errs.append(msg["params"])
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg.get("result", {{}})
                await call("Runtime.enable")
                await call("Page.enable")
                for _ in range(60):
                    _rdy = await call("Runtime.evaluate", {{"expression": "typeof window.TMUX_RUN_CMD === 'function'", "returnByValue": True}})
                    if _rdy["result"]["value"]:
                        break
                    await asyncio.sleep(0.15)
{indented}
                assert not errs, f"uncaught JS exceptions: {{errs}}"
        asyncio.run(run())
    finally:
        p.terminate()
        try:
            p.wait(timeout=5)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait(timeout=5)
"#
    );
    let out = tokio::process::Command::new(&py_bin)
        .env("IMP_CHROME_BIN", &chrome)
        .args(["-c", &py, &format!("http://{addr}/")])
        .output()
        .await
        .expect("spawn python3 CDP check");
    if out.status.code() == Some(77) {
        assert!(
            !req,
            "IMP_REQUIRE_CDP=1: CDP browser script exited with skip code 77: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        return false;
    }
    assert!(
        out.status.success(),
        "headless Chrome DOM check failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    true
}
