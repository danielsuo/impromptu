//! Feature-toggle & plugin-disable graceful-degradation tests for `impromptu_ui` (`post-090805`).

#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::Ui;

#[tokio::test]
async fn disabled_plugins_omit_widgets_return_404_and_keep_ui_healthy() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let disabled_ext = tmp.path().join("disabled_ext");
    let enabled_ext = tmp.path().join("enabled_ext");
    std::fs::create_dir_all(disabled_ext.join("assets")).expect("mkdir");
    std::fs::create_dir_all(enabled_ext.join("assets")).expect("mkdir");

    std::fs::write(
        disabled_ext.join("plugin.toml"),
        "name = \"disabled_ext\"\nversion = \"0.1.0\"\n[[widgets]]\nkind = \"ext-card\"\ntitle = \"Disabled\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .expect("write disabled_ext");
    std::fs::write(disabled_ext.join("assets/card.js"), "console.log('disabled');").unwrap();

    std::fs::write(
        enabled_ext.join("plugin.toml"),
        "name = \"enabled_ext\"\nversion = \"0.1.0\"\n[[widgets]]\nkind = \"ext-card\"\ntitle = \"Enabled\"\nmode = \"module\"\nentry = \"assets/card.js\"\n",
    )
    .expect("write enabled_ext");
    std::fs::write(enabled_ext.join("assets/card.js"), "console.log('enabled');").unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = ["{}", "{}"]

[plugins.disabled_ext]
enabled = false
allow = ["widgets"]

[plugins.enabled_ext]
enabled = true
allow = ["widgets"]

[plugins.skills]
enabled = false

[plugins.tape]
enabled = false

[plugins.models]
enabled = false

[plugins.quota_guard]
enabled = false
"#,
            disabled_ext.display(),
            enabled_ext.display()
        ),
    )
    .expect("write config.toml");

    let (ui, _, _) = Ui::start_seeded(
        "plugin_disable_modularity",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;

    // 1. /api/state stays 200 OK and reports all disabled plugins cleanly.
    let state_json = ui.req("GET", "/api/state", None, 200).await;
    let disabled: Vec<&str> = state_json["disabled_plugins"]
        .as_array()
        .expect("disabled_plugins array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for expected in ["disabled_ext", "skills", "tape", "models"] {
        assert!(
            disabled.contains(&expected),
            "disabled_plugins missing '{expected}': {disabled:?}"
        );
    }

    // 2. Disabled OOP widget returns clean 404 while enabled OOP widget serves 200 OK.
    let dis_r =
        raw_http(ui.addr, "GET", "/widgets/plugins/disabled_ext/ext-card.js", &[], None).await;
    assert_eq!(dis_r.status, 404, "disabled_ext widget must return 404");
    let en_r =
        raw_http(ui.addr, "GET", "/widgets/plugins/enabled_ext/ext-card.js", &[], None).await;
    assert_eq!(en_r.status, 200, "enabled_ext widget must return 200: {}", en_r.body());
    assert!(en_r.body().contains("enabled"));

    // 4. Toggling a config-disabled plugin via API returns 409 Conflict citing config.toml.
    let tog_r = raw_http(
        ui.addr,
        "POST",
        "/api/plugins/disabled_ext/toggle",
        &[("content-type", "application/json")],
        Some(r#"{"enabled":true}"#),
    )
    .await;
    assert_eq!(
        tog_r.status, 409,
        "toggling config-disabled plugin must fail with 409 Conflict: {}",
        tog_r.body()
    );
    assert!(
        tog_r.body().contains("config.toml"),
        "409 conflict message should point user to config.toml: {}",
        tog_r.body()
    );

    // 5. /api/plugins and /api/inspect degrade cleanly (200 OK) when tape & other plugins are disabled.
    let plugins_json = ui.req("GET", "/api/plugins", None, 200).await;
    let plugins = plugins_json["plugins"].as_array().expect("plugins array");
    let dis_row = plugins
        .iter()
        .find(|p| p["name"] == "disabled_ext")
        .expect("disabled_ext present in /api/plugins");
    assert_eq!(dis_row["enabled"], false);
    let en_row = plugins
        .iter()
        .find(|p| p["name"] == "enabled_ext")
        .expect("enabled_ext present in /api/plugins");
    assert_eq!(en_row["enabled"], true);

    let inspect_json = ui.req("GET", "/api/inspect", None, 200).await;
    assert!(inspect_json.is_object(), "/api/inspect should return JSON object when tape is disabled");

    ui.end().await;
}

#[tokio::test]
async fn builtin_plugins_with_config_toml_retain_manifest_grants_and_zero_denied_nodes() {
    use serde_json::Value;

    let tmp = tempfile::tempdir().expect("tempdir");
    let fs_dir = tmp.path().join("builtins/fs");
    let shell_dir = tmp.path().join("builtins/shell");
    std::fs::create_dir_all(fs_dir.join("skills/builtin-fs-skill")).unwrap();
    std::fs::create_dir_all(&shell_dir).unwrap();

    std::fs::write(
        fs_dir.join("skills/builtin-fs-skill/SKILL.md"),
        "---\nname: builtin-fs-skill\ndescription: Built-in fs skill\n---\nBuilt-in skill body\n",
    )
    .unwrap();
    std::fs::write(
        fs_dir.join("plugin.toml"),
        r#"name = "fs"
version = "0.1.0"
emits = ["fs.changed"]
skill_paths = ["./skills"]

[capabilities]
allow = ["tools", "tables", "events.emit", "skills"]

[[tables]]
name = "fs_index_items"
primary_key = "id"
[[tables.columns]]
name = "id"
type = "text"

[[tools]]
name = "acme_virtual_models_long_tool_name"
description = "Long built-in tool name"
"#,
    )
    .unwrap();
    std::fs::write(
        shell_dir.join("plugin.toml"),
        r#"name = "shell"
version = "0.1.0"
consumes = ["fs.changed", "app.start"]

[capabilities]
allow = ["tools", "events.observe"]

[[tools]]
name = "run_shell_command"
description = "Run shell"
"#,
    )
    .unwrap();

    // config.toml exists WITHOUT any [plugins.fs] / [plugins.shell] grant_manifest = true stanzas.
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins]\npaths = []\n").unwrap();

    let (ui, _, _) = Ui::start_seeded(
        "builtin_cfg_grants",
        |_, _| {},
        move |mut cfg| {
            cfg = cfg
                .with_builtin_plugin_roots([fs_dir.clone(), shell_dir.clone()])
                .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "workbench",
                    assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                }]);
            cfg.config_path = Some(cfg_path.clone());
            cfg
        },
    )
    .await;

    let plugins_r = raw_http(ui.addr, "GET", "/api/plugins", &[], None).await;
    assert_eq!(plugins_r.status, 200);
    let plugins_v: Value = serde_json::from_str(plugins_r.body()).unwrap();

    for name in ["fs", "shell"] {
        let row = plugins_v["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == name)
            .unwrap();
        assert_eq!(row["source"], "builtin");
        assert_eq!(row["runtime"]["state"], "running");
        for t in row["details"]["tools"].as_array().unwrap() {
            assert_eq!(t["permitted"], true, "built-in tool denied: {t}");
        }
        for s in row["details"]["skills"].as_array().unwrap() {
            assert_eq!(s["permitted"], true, "built-in skill denied: {s}");
        }
        for tbl in row["details"]["tables"].as_array().unwrap() {
            assert_eq!(tbl["permitted"], true, "built-in table denied: {tbl}");
        }
    }

    let nodes = plugins_v["graph"]["nodes"].as_array().unwrap();
    let edges = plugins_v["graph"]["edges"].as_array().unwrap();
    assert!(
        !nodes.iter().any(|n| n["status"] == "denied"),
        "built-in graph must have 0 denied nodes: {nodes:?}"
    );
    assert!(
        !edges.iter().any(|e| e["meta"]["permitted"] == false),
        "built-in graph must have 0 denied edges: {edges:?}"
    );
    assert!(
        edges.iter().any(|e| {
            e["src"] == "plugin:fs" && e["dst"] == "plugin:shell" && e["kind"] == "plugin_dep"
        }),
        "expected manifest.consumes plugin_dep edge fs -> shell: {edges:?}"
    );
    assert!(
        edges.iter().any(|e| {
            e["src"] == "core:bus" && e["dst"] == "event:app.start" && e["kind"] == "emits"
        }) && edges.iter().any(|e| {
            e["src"] == "event:app.start" && e["dst"] == "plugin:shell" && e["kind"] == "consumes"
        }),
        "expected core:bus -> app.start -> shell edges: {edges:?}"
    );

    let state_r = raw_http(ui.addr, "GET", "/api/state", &[], None).await;
    assert_eq!(state_r.status, 200);
    let state_v: Value = serde_json::from_str(state_r.body()).unwrap();
    assert!(
        state_v["skills"].as_array().unwrap().iter().any(|s| s["name"] == "builtin-fs-skill"),
        "built-in plugin skill must sync even when config.toml exists: {}",
        state_v["skills"]
    );

    if let Some(chrome) = common::cdp_chrome_bin() {
        let base_url = format!("http://{}", ui.addr);
        let py = r#"
import base64, json, os, shutil, socket, struct, subprocess, sys, tempfile, time, urllib.request
chrome_bin, base_url = sys.argv[1], sys.argv[2]

class CdpClient:
    def __init__(self, ws_url):
        rest = ws_url[5:]; host_port, path = rest.split("/", 1); path = "/" + path; host, port = host_port.split(":")
        self.sock = socket.create_connection((host, int(port)), timeout=15)
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall(f"GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n".encode())
        buf = b""
        while b"\r\n\r\n" not in buf: buf += self.sock.recv(4096)
        self.buf = buf.split(b"\r\n\r\n", 1)[1]; self.msg_id = 0
    def _recv_exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk: raise EOFError("ws closed")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]; return out
    def _send_text(self, s):
        p = s.encode("utf-8"); m = os.urandom(4); h = bytearray([0x81]); L = len(p)
        if L < 126: h.append(0x80 | L)
        elif L < 65536: h.append(0x80 | 126); h.extend(struct.pack("!H", L))
        else: h.append(0x80 | 127); h.extend(struct.pack("!Q", L))
        self.sock.sendall(bytes(h) + m + bytes(b ^ m[i % 4] for i, b in enumerate(p)))
    def _recv_frame(self):
        while True:
            b1, b2 = self._recv_exact(2); op = b1 & 0x0f; mk = (b2 & 0x80) != 0; L = b2 & 0x7f
            if L == 126: L = struct.unpack("!H", self._recv_exact(2))[0]
            elif L == 127: L = struct.unpack("!Q", self._recv_exact(8))[0]
            m = self._recv_exact(4) if mk else None; d = self._recv_exact(L)
            if m: d = bytes(b ^ m[i % 4] for i, b in enumerate(d))
            if op == 0x8: raise EOFError("ws close")
            if op == 0x9: continue
            return d.decode("utf-8")
    def call(self, method, params=None):
        self.msg_id += 1; mid = self.msg_id
        self._send_text(json.dumps({"id": mid, "method": method, "params": params or {}}))
        while True:
            msg = json.loads(self._recv_frame())
            if msg.get("id") == mid: return msg.get("result", {})
    def eval_js(self, expr):
        res = self.call("Runtime.evaluate", {"expression": expr, "returnByValue": True, "awaitPromise": True})
        if "exceptionDetails" in res: raise RuntimeError(res["exceptionDetails"])
        return res.get("result", {}).get("value")
    def close(self): self.sock.close()

s = socket.socket(); s.bind(("127.0.0.1", 0)); cdp_port = s.getsockname()[1]; s.close()
tmp_base = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_base, exist_ok=True)
udir = tempfile.mkdtemp(prefix="imp_cdp_builtin_", dir=tmp_base)
chrome = subprocess.Popen(
    [chrome_bin, "--headless", "--no-sandbox", "--disable-gpu", f"--remote-debugging-port={cdp_port}", f"--user-data-dir={udir}", f"{base_url}/"],
    stdout=subprocess.PIPE, stderr=subprocess.PIPE,
)
try:
    ws_url = None
    for _ in range(60):
        try:
            with urllib.request.urlopen(f"http://127.0.0.1:{cdp_port}/json/list", timeout=2) as r:
                pages = [t for t in json.loads(r.read().decode()) if t.get("type") == "page"]
                if pages: ws_url = pages[0]["webSocketDebuggerUrl"]; break
        except Exception: time.sleep(0.1)
    assert ws_url
    cdp = CdpClient(ws_url); cdp.call("Runtime.enable")
    for _ in range(40):
        if cdp.eval_js("Boolean(window.__impWorkbench && document.querySelector('#imp-wb-btn-settings'))"): break
        time.sleep(0.1)
    cdp.eval_js("document.querySelector('#imp-wb-btn-settings')?.click()")
    for _ in range(40):
        if cdp.eval_js("Boolean(document.querySelector('.imp-wb-settings'))"): break
        time.sleep(0.1)
    res = cdp.eval_js("""(async () => {
        const settingsMounted = Boolean(document.querySelector('.imp-wb-settings'));
        const resp = await fetch('/api/plugins');
        const data = await resp.json();
        const nodes = (data.graph && data.graph.nodes) || [];
        const edges = (data.graph && data.graph.edges) || [];
        const deniedNodes = nodes.filter(n => n.status === 'denied').length;
        const deniedEdges = edges.filter(e => e.meta && e.meta.permitted === false).length;
        const runningBuiltins = (data.plugins || []).filter(p => p.source === 'builtin' && p.runtime && p.runtime.state === 'running').map(p => p.name);
        return { settingsMounted, deniedNodes, deniedEdges, nodes: nodes.length, runningBuiltins };
    })()""")
    assert res["settingsMounted"] and res["deniedNodes"] == 0 and res["deniedEdges"] == 0 and res["nodes"] >= 6 and "fs" in res["runningBuiltins"] and "shell" in res["runningBuiltins"], res
    cdp.close()
finally:
    chrome.terminate()
    try: chrome.wait(timeout=3)
    except Exception: chrome.kill()
    shutil.rmtree(udir, ignore_errors=True)
"#;
        let out = tokio::process::Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(chrome.display().to_string())
            .arg(&base_url)
            .output()
            .await
            .expect("run python cdp");
        assert!(
            out.status.success(),
            "Chrome CDP builtin graph test failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    ui.end().await;
}
