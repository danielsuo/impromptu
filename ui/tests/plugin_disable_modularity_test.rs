//! Feature-toggle & plugin-disable graceful-degradation tests for `impromptu_ui` (`post-090805`).

#[allow(dead_code)]
mod common;

use agent_test_common::http::raw_http;
use common::Ui;
use serde_json::{json, Value};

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

fn strip_js_comments_preserving_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                out.push(b' ');
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                out.push(b' ');
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    if bytes[i] == b'\n' {
                        out.push(b'\n');
                    }
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
            }
            q @ (b'\'' | b'"' | b'`') => {
                out.push(q);
                i += 1;
                while i < bytes.len() {
                    let c = bytes[i];
                    out.push(c);
                    i += 1;
                    if c == b'\\' && i < bytes.len() {
                        out.push(bytes[i]);
                        i += 1;
                    } else if c == q {
                        break;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extract_relative_esm_imports(src: &str) -> Vec<String> {
    let clean = strip_js_comments_preserving_strings(src);
    let bytes = clean.as_bytes();
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c == b'\'' || c == b'"' || c == b'`' {
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else if bytes[i] == c {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            tokens.push(clean[start..i].to_string());
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push(clean[start..i].to_string());
            continue;
        }
        tokens.push((c as char).to_string());
        i += 1;
    }

    let unquote = |tok: &str| -> Option<String> {
        if tok.len() >= 2 && (tok.starts_with('\'') || tok.starts_with('"')) {
            Some(tok[1..tok.len() - 1].to_string())
        } else {
            None
        }
    };

    let mut specs = Vec::new();
    let mut idx = 0;
    while idx < tokens.len() {
        let prev = idx.checked_sub(1).map(|p| tokens[p].as_str()).unwrap_or("");
        if tokens[idx] == "import" && prev != "." {
            if let Some(s) = tokens.get(idx + 1).and_then(|t| unquote(t)) {
                specs.push(s);
                idx += 2;
                continue;
            }
            if tokens.get(idx + 1).map(String::as_str) == Some("(") {
                if let Some(s) = tokens.get(idx + 2).and_then(|t| unquote(t)) {
                    specs.push(s);
                    idx += 3;
                    continue;
                }
            }
            let mut j = idx + 1;
            while j < tokens.len() && tokens[j] != ";" {
                if tokens[j] == "from" {
                    if let Some(s) = tokens.get(j + 1).and_then(|t| unquote(t)) {
                        specs.push(s);
                        j += 2;
                        break;
                    }
                }
                j += 1;
            }
            idx = j;
            continue;
        }
        if tokens[idx] == "export" && prev != "." {
            let mut j = idx + 1;
            if tokens.get(j).map(String::as_str) == Some("type") {
                j += 1;
            }
            if matches!(tokens.get(j).map(String::as_str), Some("{" | "*")) {
                let mut depth = 0usize;
                while j < tokens.len() && tokens[j] != ";" {
                    match tokens[j].as_str() {
                        "{" => depth += 1,
                        "}" => depth = depth.saturating_sub(1),
                        "from" if depth == 0 => {
                            if let Some(s) = tokens.get(j + 1).and_then(|t| unquote(t)) {
                                specs.push(s);
                            }
                            break;
                        }
                        _ => {}
                    }
                    j += 1;
                }
            }
        }
        idx += 1;
    }

    specs
        .into_iter()
        .filter(|s| s.starts_with("./") || s.starts_with("../"))
        .collect()
}

fn resolve_rel_asset_path(from_asset: &str, spec: &str) -> Result<String, String> {
    let clean = spec.split(['?', '#']).next().unwrap_or("");
    let mut parts: Vec<&str> = from_asset.split('/').collect();
    parts.pop();
    for seg in clean.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() {
                    return Err(format!("escaping import `{spec}` in `{from_asset}`"));
                }
            }
            other => parts.push(other),
        }
    }
    Ok(parts.join("/"))
}

fn find_embedded_asset_gaps(
    plugin: &str,
    assets: &[(&str, &[u8])],
    disk_dist_files: &[String],
) -> Vec<String> {
    let mut seen = std::collections::BTreeSet::new();
    let mut gaps = Vec::new();
    for (k, bytes) in assets {
        if !seen.insert(*k) {
            gaps.push(format!("{plugin}: duplicate EMBEDDED_UI_ASSETS key `{k}`"));
        }
        if bytes.is_empty() {
            gaps.push(format!("{plugin}: empty EMBEDDED_UI_ASSETS entry `{k}`"));
        }
    }
    for rel in disk_dist_files {
        if !seen.contains(rel.as_str()) {
            gaps.push(format!("{plugin}: missing ui/dist file `{rel}`"));
        }
    }
    for (k, bytes) in assets {
        if !k.ends_with(".js") {
            continue;
        }
        let src = std::str::from_utf8(bytes).expect("embedded JS must be UTF-8");
        for spec in extract_relative_esm_imports(src) {
            match resolve_rel_asset_path(k, &spec) {
                Ok(target) => {
                    if !seen.contains(target.as_str()) {
                        gaps.push(format!(
                            "{plugin}: `{k}` imports `{spec}` -> `{target}` missing from EMBEDDED_UI_ASSETS"
                        ));
                    }
                }
                Err(err) => gaps.push(format!("{plugin}: {err}")),
            }
        }
    }
    gaps
}

fn plugins_root_dir() -> std::path::PathBuf {
    let cargo_plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .join("plugins");
    if cargo_plugins.join("swarm/ui/dist").is_dir() {
        return cargo_plugins;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
        let mut stack = vec![std::path::Path::new(&srcdir).join(ws)];
        while let Some(dir) = stack.pop() {
            if dir.join("plugins/swarm/ui/dist").is_dir() {
                return dir.join("plugins");
            }
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for entry in rd.flatten() {
                    if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                        stack.push(entry.path());
                    }
                }
            }
        }
    }
    panic!("could not locate plugins/*/ui/dist directory");
}

#[tokio::test]
async fn all_embedded_plugin_ui_assets_cover_dist_and_relative_imports_and_serve_http_200() {
    let plugins_dir = plugins_root_dir();
    type AssetSlice = &'static [(&'static str, &'static [u8])];
    let packs: &[(&str, AssetSlice)] = &[
        ("flywheel", impromptu_flywheel::EMBEDDED_UI_ASSETS),
        ("models", impromptu_models::EMBEDDED_UI_ASSETS),
        ("speech2text", impromptu_speech2text::EMBEDDED_UI_ASSETS),
        ("swarm", impromptu_swarm::EMBEDDED_UI_ASSETS),
        ("tasks", impromptu_tasks::EMBEDDED_UI_ASSETS),
        ("workbench", impromptu_workbench::EMBEDDED_UI_ASSETS),
    ];

    // Verify `plugins/swarm/src/lib.rs` keeps `EMBEDDED_UI_ASSETS` sorted and embeds `ui/dist/channels.js`.
    let swarm_keys: Vec<&str> = impromptu_swarm::EMBEDDED_UI_ASSETS
        .iter()
        .map(|(k, _)| *k)
        .collect();
    assert!(
        swarm_keys.contains(&"ui/dist/channels.js"),
        "swarm EMBEDDED_UI_ASSETS must include ui/dist/channels.js"
    );
    let mut swarm_sorted = swarm_keys.clone();
    swarm_sorted.sort_unstable();
    assert_eq!(
        swarm_keys, swarm_sorted,
        "swarm EMBEDDED_UI_ASSETS keys must remain sorted"
    );

    let mut per_plugin_dist: std::collections::BTreeMap<&str, Vec<String>> =
        std::collections::BTreeMap::new();
    for (plugin, assets) in packs {
        let dist_dir = plugins_dir.join(plugin).join("ui/dist");
        let mut disk_dist: Vec<String> = std::fs::read_dir(&dist_dir)
            .unwrap_or_else(|e| panic!("read {}: {e}", dist_dir.display()))
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && matches!(p.extension().and_then(|s| s.to_str()), Some("js" | "css"))
            })
            .map(|p| {
                format!(
                    "ui/dist/{}",
                    p.file_name().and_then(|n| n.to_str()).expect("utf8 name")
                )
            })
            .collect();
        disk_dist.sort();
        assert!(
            !disk_dist.is_empty(),
            "{plugin}: expected non-empty ui/dist/*.{{js,css}}"
        );
        let gaps = find_embedded_asset_gaps(plugin, assets, &disk_dist);
        assert!(
            gaps.is_empty(),
            "{plugin} EMBEDDED_UI_ASSETS drift detected:\n{}",
            gaps.join("\n")
        );
        per_plugin_dist.insert(*plugin, disk_dist);
    }

    // Fail-closed self-check: omitting `ui/dist/channels.js` catches both dist and ESM-import gaps.
    let without_channels: Vec<(&str, &[u8])> = impromptu_swarm::EMBEDDED_UI_ASSETS
        .iter()
        .copied()
        .filter(|(k, _)| *k != "ui/dist/channels.js")
        .collect();
    let simulated_gaps =
        find_embedded_asset_gaps("swarm", &without_channels, &per_plugin_dist["swarm"]);
    assert!(
        simulated_gaps
            .iter()
            .any(|g| g.contains("missing ui/dist file `ui/dist/channels.js`"))
            && simulated_gaps
                .iter()
                .any(|g| g.contains("imports `./channels.js` -> `ui/dist/channels.js`")),
        "expected fail-closed detection for missing channels.js, got {simulated_gaps:?}"
    );

    // Serve strictly from `embedded_plugin_assets` with zero on-disk `plugins/<p>/ui/dist` fallback
    // (`speech2text` embeds UI files only and supplies `plugin.toml` without any `ui/` tree).
    let tmp = tempfile::tempdir().expect("tempdir");
    let isolated_builtins = tmp.path().join("empty_builtins");
    let s2t_manifest_only = isolated_builtins.join("speech2text");
    std::fs::create_dir_all(&s2t_manifest_only).expect("mkdir");
    std::fs::write(
        s2t_manifest_only.join("plugin.toml"),
        std::fs::read(plugins_dir.join("speech2text/plugin.toml")).expect("speech2text plugin.toml"),
    )
    .expect("write speech2text manifest");
    let empty_user_plugins = tmp.path().join("empty_user_plugins");
    std::fs::create_dir_all(&empty_user_plugins).expect("mkdir");

    let (ui, _, _) = Ui::start_seeded(
        "embedded_plugin_assets_complete",
        |_, _| {},
        |mut cfg| {
            cfg.plugin_roots = vec![empty_user_plugins.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([s2t_manifest_only.clone()])
                .with_embedded_plugin_assets(
                    packs
                        .iter()
                        .map(|(plugin, assets)| impromptu_ui::EmbeddedPluginAssetPack {
                            plugin,
                            assets,
                        })
                        .collect::<Vec<_>>(),
                )
        },
    )
    .await;

    let mvp = ui.req("GET", "/api/mvp/plugins", None, 200).await;
    let enabled = mvp["enabled"].as_array().expect("enabled array");
    let shell_html = raw_http(ui.addr, "GET", "/", &[], None).await;
    assert_eq!(shell_html.status, 200);
    let inline_mvp: Value = {
        let body = shell_html.body();
        let marker = "id=\"imp-mvp-plugins\"";
        let start = body.find(marker).expect("inline #imp-mvp-plugins");
        let gt = body[start..].find('>').expect("opening >") + start + 1;
        let end = body[gt..].find("</script>").expect("closing </script>") + gt;
        serde_json::from_str(&body[gt..end]).expect("parse inline #imp-mvp-plugins")
    };
    let inline_enabled = inline_mvp["enabled"].as_array().expect("inline enabled");

    for (plugin, assets) in packs {
        let entry = enabled
            .iter()
            .find(|p| p["name"] == *plugin)
            .unwrap_or_else(|| panic!("embedded `{plugin}` missing from /api/mvp/plugins: {mvp}"));
        assert_eq!(entry["trust"], json!("first-party"), "plugin={plugin} entry={entry}");
        assert_eq!(entry["ring"], json!("ring1a"), "plugin={plugin} entry={entry}");
        let blocks = entry["blocks"].as_array().expect("blocks array");
        assert!(
            !blocks.is_empty(),
            "embedded 1P plugin `{plugin}` must publish Stage-A blocks: {entry}"
        );
        let inline_entry = inline_enabled
            .iter()
            .find(|p| p["name"] == *plugin)
            .unwrap_or_else(|| panic!("embedded `{plugin}` missing from inline #imp-mvp-plugins"));
        assert_eq!(inline_entry["trust"], json!("first-party"));
        assert_eq!(inline_entry["ring"], json!("ring1a"));
        assert_eq!(inline_entry["entryUrl"], entry["entryUrl"]);
        assert_eq!(inline_entry["blocks"], entry["blocks"]);
        let entry_url = entry["entryUrl"].as_str().expect("entryUrl");
        let base = entry_url
            .strip_suffix("/ui/dist/index.js")
            .unwrap_or_else(|| panic!("unexpected entryUrl for `{plugin}`: {entry_url}"));
        assert!(
            base.starts_with(&format!("/plugin-assets/{plugin}/")),
            "unexpected base `{base}` for `{plugin}`"
        );

        let mut must_serve: std::collections::BTreeSet<String> =
            per_plugin_dist[plugin].iter().cloned().collect();
        for (k, bytes) in *assets {
            if k.ends_with(".js") || k.ends_with(".css") || k.ends_with(".json") {
                must_serve.insert((*k).to_string());
            }
            if k.ends_with(".js") {
                let src = std::str::from_utf8(bytes).expect("utf8 js");
                for spec in extract_relative_esm_imports(src) {
                    must_serve.insert(resolve_rel_asset_path(k, &spec).expect("valid rel import"));
                }
            }
        }

        for rel in &must_serve {
            let url = format!("{base}/{rel}");
            let resp = raw_http(ui.addr, "GET", &url, &[], None).await;
            assert_eq!(
                resp.status, 200,
                "embedded `{plugin}` returned HTTP {} for `{url}` (zero on-disk fallback)",
                resp.status
            );
            assert!(!resp.body().is_empty(), "empty body for `{url}`");
        }
    }

    ui.end().await;

    // Also verify all 6 1P UI plugins on disk `builtin_roots` (regular non-symlink trees, unlike
    // Bazel runfile symlinks) keep `trust: "first-party"`, `ring: "ring1a"`, `entryUrl`, and
    // Stage-A `blocks` with exact `/imp` `base_path` prefixes.
    let disk_builtins = tmp.path().join("disk_builtins");
    for (plugin, assets) in packs {
        let pdir = disk_builtins.join(plugin);
        for (rel, bytes) in *assets {
            let dst = pdir.join(rel);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::write(&dst, bytes).unwrap();
        }
        let raw_manifest = std::fs::read_to_string(
            if pdir.join("plugin.toml").exists() {
                pdir.join("plugin.toml")
            } else {
                plugins_dir.join(plugin).join("plugin.toml")
            },
        )
        .unwrap();
        // Omit `cmd = [...]` so `start_server` validates the full disk `plugin.toml` + `[[ui.blocks]]`
        // without requiring unrelated store-scoped plugin binaries in this test sandbox.
        let headless_manifest: String = raw_manifest
            .lines()
            .filter(|l| !l.trim_start().starts_with("cmd ="))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(pdir.join("plugin.toml"), format!("{headless_manifest}\n")).unwrap();
    }
    let (ui_disk, _, _) = Ui::start_seeded(
        "disk_builtin_1p_blocks_parity",
        |_, _| {},
        |mut cfg| {
            cfg.plugin_roots = vec![empty_user_plugins.clone()];
            cfg.base_path = "/imp".into();
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots(
                ["workbench", "swarm", "tasks", "flywheel", "models", "speech2text"]
                    .into_iter()
                    .map(|p| disk_builtins.join(p)),
            )
        },
    )
    .await;
    let disk_resp = raw_http(ui_disk.addr, "GET", "/imp/api/mvp/plugins", &[], None).await;
    assert_eq!(disk_resp.status, 200, "{}", disk_resp.body());
    let disk_mvp: Value = serde_json::from_str(disk_resp.body()).expect("disk mvp json");
    let disk_enabled = disk_mvp["enabled"].as_array().expect("disk enabled");
    for plugin in ["workbench", "swarm", "tasks", "flywheel", "models", "speech2text"] {
        let e = disk_enabled
            .iter()
            .find(|p| p["name"] == plugin)
            .unwrap_or_else(|| panic!("disk 1P `{plugin}` missing: {disk_mvp}"));
        assert_eq!(e["trust"], json!("first-party"), "disk `{plugin}`: {e}");
        assert_eq!(e["ring"], json!("ring1a"), "disk `{plugin}`: {e}");
        let eu = e["entryUrl"].as_str().expect("disk entryUrl");
        assert!(
            eu.starts_with(&format!("/imp/plugin-assets/{plugin}/"))
                && eu.ends_with("/ui/dist/index.js"),
            "disk `{plugin}` entryUrl={eu}"
        );
        assert!(
            !e["blocks"].as_array().expect("disk blocks").is_empty(),
            "disk `{plugin}` missing Stage-A blocks: {e}"
        );
    }
    ui_disk.end().await;
}

/// End-to-end Blocks M1a.1 (`specs/blocks.md` §2.6 `G1`, §6.1, `OD-5(A)`) HTTP verification across
/// `GET /api/mvp/plugins`, inline `#imp-mvp-plugins`, `/plugin-assets/*`, and `POST /api/frame`:
/// - Ring 1a & distro Ring 1b builtins keep `trust: "first-party"`, `entryUrl`, and `imp.module@1`;
/// - Ring 2 with `ui/dist/index.js` + `imp.module@1` + `imp.frame@1` requires effective
///   `Capability::Widgets`, strips `imp.module@1`, omits `entryUrl`/`bootUrl`/shell preloads/CSS,
///   and gates `/plugin-assets/*` (`404`) + `POST /api/frame` (`403`) when ungranted while minting
///   cap-scoped frame assets (`201` -> `200` with `ACAO: *`) when granted;
/// - Ring 3a operator config-dir plugin and `cmd`-overridden / `replace = true` builtins downgrade
///   to `trust: "sandboxed"` with zero `entryUrl`/`bootUrl` and zero `imp.module@1`;
/// - Ring 3b repo-local `.impromptu/` stays `sandboxed` + `tainted: true`, declarative-only,
///   read-only clamped, and denies executable `/plugin-assets/*.js` + `POST /api/frame`;
/// - Legacy `[[widgets]]` adapt read-only as `sandboxed` blocks, and disabled/removed plugins omit.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mvp_plugins_g1_trust_rings_stage_a_blocks_widgets_cap_and_frame_gate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let oss_builtins = tmp.path().join("builtins_oss");
    let distro_builtins = tmp.path().join("builtins_distro");
    let ext_root = tmp.path().join("ext_plugins");
    let op_cfg_dir = tmp.path().join("home/.config/impromptu");
    let op_plugins = op_cfg_dir.join("plugins");
    let repo_plugins = tmp.path().join("repo/.impromptu/plugins");
    for d in [&oss_builtins, &distro_builtins, &ext_root, &op_plugins, &repo_plugins] {
        std::fs::create_dir_all(d).unwrap();
    }

    let make_plugin =
        |root: &std::path::Path, name: &str, toml_body: &str, with_js: bool| -> std::path::PathBuf {
            let dir = root.join(name);
            if with_js {
                std::fs::create_dir_all(dir.join("ui/dist")).unwrap();
                std::fs::write(
                    dir.join("ui/dist/index.js"),
                    format!("export const plugin = '{name}';\n"),
                )
                .unwrap();
                std::fs::write(dir.join("ui/dist/boot.js"), "export const boot = true;\n").unwrap();
                std::fs::write(dir.join("ui/style.css"), ".x { display: block; }\n").unwrap();
            } else {
                std::fs::create_dir_all(&dir).unwrap();
            }
            std::fs::write(dir.join("plugin.toml"), toml_body).unwrap();
            dir
        };

    // Ring 1a builtin + distro Ring 1b builtin + cmd-overridden builtin + replaced builtin.
    make_plugin(
        &oss_builtins,
        "alpha_core",
        "name = \"alpha_core\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"alpha_core.home\"\ntitle = \"Alpha Home\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    make_plugin(
        &distro_builtins,
        "distro_suite",
        "name = \"distro_suite\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"distro_suite.board\"\ntitle = \"Distro Board\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    make_plugin(
        &oss_builtins,
        "cmd_builtin",
        "name = \"cmd_builtin\"\nversion = \"0.1.0\"\ncmd = [\"impromptu-cmd-builtin\"]\n[ui]\n[[ui.blocks]]\nkind = \"cmd_builtin.view\"\ntitle = \"Cmd Builtin\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    make_plugin(
        &oss_builtins,
        "rep_builtin",
        "name = \"rep_builtin\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"rep_builtin.view\"\ntitle = \"Replaced Builtin\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );

    // Ring 2 ungranted (self-declares `allow = ["widgets"]` in plugin.toml, `grant_manifest = false` default),
    // Ring 2 granted with `imp.module@1` + `imp.frame@1`, Ring 2 module-only granted (dropped by Stage A),
    // Ring 2 legacy `[[widgets]]` granted, and Ring 2 disabled.
    let r2_denied_dir = make_plugin(
        &ext_root,
        "r2_denied",
        "name = \"r2_denied\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[ui]\n[[ui.blocks]]\nkind = \"r2_denied.card\"\ntitle = \"Denied\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    let r2_granted_dir = make_plugin(
        &ext_root,
        "r2_granted",
        "name = \"r2_granted\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"r2_granted.card\"\ntitle = \"Granted Card\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    make_plugin(
        &ext_root,
        "r2_modonly",
        "name = \"r2_modonly\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"r2_modonly.evil\"\ntitle = \"Module Only\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    let r2_legacy_dir = make_plugin(
        &ext_root,
        "r2_legacy",
        "name = \"r2_legacy\"\nversion = \"0.1.0\"\n[capabilities]\nallow = [\"widgets\"]\n[[widgets]]\nkind = \"summary\"\ntitle = \"Legacy Summary\"\nsurface = \"view\"\nfile = \"ui/summary.json\"\ntables = [\"notes\"]\n",
        false,
    );
    std::fs::create_dir_all(r2_legacy_dir.join("ui")).unwrap();
    std::fs::write(r2_legacy_dir.join("ui/summary.json"), "{\"kind\":\"stack\"}\n").unwrap();

    let r2_off_dir = make_plugin(
        &ext_root,
        "r2_disabled",
        "name = \"r2_disabled\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"r2_disabled.card\"\ntitle = \"Off\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );

    // Ring 3a operator plugin & Ring 3b repo-local `.impromptu/` plugin.
    let r3a_dir = make_plugin(
        &op_plugins,
        "op_notes",
        "name = \"op_notes\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"op_notes.pad\"\ntitle = \"Operator Pad\"\n[[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"interactive\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n",
        true,
    );
    let r3b_dir = make_plugin(
        &repo_plugins,
        "repo_local",
        "name = \"repo_local\"\nversion = \"0.1.0\"\n[ui]\n[[ui.blocks]]\nkind = \"repo_local.doc\"\ntitle = \"Repo Doc\"\n[ui.blocks.capabilities]\ncapabilities = [\"state.read\", \"state.write\"]\nreads = [\"kind:task\"]\nwrites = [\"kind:task\"]\n[[ui.blocks.representations]]\nparadigm = \"imp.frame@1\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nentry = \"ui/dist/index.js\"\n[[ui.blocks.representations]]\nparadigm = \"mcp.app@2026-01-26\"\nmin_version = 1\nmax_version = 1\noffline = \"online_only\"\nresource_uri = \"ui://repo_local/app\"\n[[ui.blocks.representations]]\nparadigm = \"imp.view@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\nspec_ref = \"ui/view.json\"\n[[ui.blocks.methods]]\nname = \"get\"\ndoor = \"read\"\n[[ui.blocks.methods]]\nname = \"save\"\ndoor = \"two_way\"\n",
        true,
    );
    std::fs::write(r3b_dir.join("ui/view.json"), "{\"kind\":\"list\"}\n").unwrap();

    let denied_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&r2_denied_dir).unwrap();
    let granted_sha =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&r2_granted_dir).unwrap();
    let off_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&r2_off_dir).unwrap();
    let r3b_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&r3b_dir).unwrap();

    let cfg_path = op_cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"
[plugins]
paths = ["{}"]

[plugins.cmd_builtin]
cmd = ["/bin/true"]
allow = ["widgets"]

[plugins.rep_builtin]
replace = true
allow = ["widgets"]

[plugins.r2_granted]
allow = ["widgets"]

[plugins.r2_modonly]
allow = ["widgets"]

[plugins.r2_legacy]
grant_manifest = true

[plugins.r2_disabled]
enabled = false
allow = ["widgets"]

[plugins.op_notes]
allow = ["widgets"]

[plugins.repo_local]
allow = ["widgets"]
"#,
            r3a_dir.display()
        ),
    )
    .unwrap();

    let (ui, _, _) = Ui::start_seeded(
        "mvp_plugins_g1_rings",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![
                r2_denied_dir.clone(),
                r2_granted_dir.clone(),
                ext_root.join("r2_modonly"),
                r2_legacy_dir.clone(),
                r2_off_dir.clone(),
                r3b_dir.clone(),
            ];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([
                oss_builtins.join("alpha_core"),
                oss_builtins.join("cmd_builtin"),
                oss_builtins.join("rep_builtin"),
                distro_builtins.join("distro_suite"),
            ])
        },
    )
    .await;

    let mvp = ui.req("GET", "/api/mvp/plugins", None, 200).await;
    let enabled = mvp["enabled"].as_array().expect("enabled");
    let find_p = |n: &str| enabled.iter().find(|p| p["name"] == n);

    // 1. 1P Ring 1a & Ring 1b preserve `entryUrl`, `bootUrl`, and `imp.module@1`.
    for (name, exp_ring) in [("alpha_core", "ring1a"), ("distro_suite", "ring1b")] {
        let p = find_p(name).unwrap_or_else(|| panic!("missing {name}: {mvp}"));
        assert_eq!(p["trust"], json!("first-party"));
        assert_eq!(p["ring"], json!(exp_ring));
        assert!(p["entryUrl"].as_str().unwrap().ends_with("/ui/dist/index.js"));
        assert!(p["bootUrl"].as_str().unwrap().ends_with("/ui/dist/boot.js"));
        assert_eq!(p["blocks"][0]["representations"][0]["paradigm"], json!("imp.module@1"));
    }

    // 2. Ungranted Ring 2, module-only Ring 2, and disabled Ring 2 are omitted.
    for omitted in ["r2_denied", "r2_modonly", "r2_disabled"] {
        assert!(find_p(omitted).is_none(), "{omitted} must be omitted: {mvp}");
    }
    assert!(mvp["disabled"].as_array().unwrap().iter().any(|d| d == "r2_disabled"));

    // 3. Granted Ring 2, Ring 3a operator, cmd-overridden builtin, and replaced builtin are all
    //    `trust: "sandboxed"`, omit `entryUrl`/`bootUrl`, and strip `imp.module@1`.
    for (name, exp_ring) in [
        ("r2_granted", "ring2"),
        ("cmd_builtin", "ring2"),
        ("op_notes", "ring3a"),
        ("rep_builtin", "ring3a"),
    ] {
        let p = find_p(name).unwrap_or_else(|| panic!("missing {name}: {mvp}"));
        let obj = p.as_object().unwrap();
        assert_eq!(obj["trust"], json!("sandboxed"), "{name}: {p}");
        assert_eq!(obj["ring"], json!(exp_ring), "{name}: {p}");
        assert!(!obj.contains_key("entryUrl"), "{name} leaked entryUrl: {p}");
        assert!(!obj.contains_key("bootUrl"), "{name} leaked bootUrl: {p}");
        assert!(obj["styleUrls"].as_array().unwrap().is_empty());
        assert!(!obj.contains_key("styleBundleUrl"), "{name} leaked styleBundleUrl: {p}");
        assert!(!obj.contains_key("layoutUrl"), "{name} leaked layoutUrl: {p}");
        assert!(!obj.contains_key("layouts"), "{name} leaked layouts: {p}");
        let reps = obj["blocks"][0]["representations"].as_array().unwrap();
        assert_eq!(reps.len(), 1, "{name}: {reps:?}");
        assert_eq!(reps[0]["paradigm"], json!("imp.frame@1"));
    }

    // 4. Ring 3b `.impromptu/` -> `sandboxed`, `ring3b`, `tainted: true`, declarative-only, read-only.
    let p3b = find_p("repo_local").unwrap_or_else(|| panic!("missing repo_local: {mvp}"));
    let p3b_obj = p3b.as_object().unwrap();
    assert_eq!(p3b_obj["trust"], json!("sandboxed"));
    assert_eq!(p3b_obj["ring"], json!("ring3b"));
    assert_eq!(p3b_obj["tainted"], json!(true));
    assert!(!p3b_obj.contains_key("entryUrl") && !p3b_obj.contains_key("bootUrl"));
    let reps_3b = p3b["blocks"][0]["representations"].as_array().unwrap();
    assert_eq!(reps_3b.len(), 1);
    assert_eq!(reps_3b[0]["paradigm"], json!("imp.view@1"));
    assert_eq!(p3b["blocks"][0]["capabilities"]["tainted"], json!(true));
    assert_eq!(p3b["blocks"][0]["capabilities"]["capabilities"], json!(["state.read"]));
    assert!(p3b["blocks"][0]["capabilities"].get("writes").is_none());
    let methods_3b = p3b["blocks"][0]["methods"].as_array().unwrap();
    assert_eq!(methods_3b.len(), 1);
    assert_eq!(methods_3b[0]["name"], json!("get"));

    // 5. Legacy `[[widgets]]` adapts read-only as `sandboxed` block with no `entryUrl`.
    let pleg = find_p("r2_legacy").unwrap_or_else(|| panic!("missing r2_legacy: {mvp}"));
    assert_eq!(pleg["trust"], json!("sandboxed"));
    assert_eq!(pleg["ring"], json!("ring2"));
    assert!(!pleg.as_object().unwrap().contains_key("entryUrl"));
    assert_eq!(pleg["blocks"][0]["kind"], json!("r2_legacy.summary"));
    assert_eq!(pleg["blocks"][0]["representations"][0]["paradigm"], json!("imp.view@1"));
    assert!(pleg["blocks"][0]["capabilities"].get("writes").is_none());

    // 6. Shell HTML (`GET /`) mirrors `#imp-mvp-plugins` and never leaks non-1P JS/CSS tags.
    let shell_resp = raw_http(ui.addr, "GET", "/", &[], None).await;
    assert_eq!(shell_resp.status, 200);
    let html = shell_resp.body();
    let (inline_json, html_without_inline): (Value, String) = {
        let marker = "id=\"imp-mvp-plugins\"";
        let s = html.find(marker).unwrap();
        let tag_start = html[..s].rfind("<script").unwrap();
        let gt = html[s..].find('>').unwrap() + s + 1;
        let end = html[gt..].find("</script>").unwrap() + gt;
        let after = end + "</script>".len();
        let val = serde_json::from_str(&html[gt..end]).unwrap();
        (val, format!("{}{}", &html[..tag_start], &html[after..]))
    };
    for non_1p in [
        "r2_denied",
        "r2_granted",
        "r2_modonly",
        "op_notes",
        "cmd_builtin",
        "rep_builtin",
        "repo_local",
    ] {
        assert!(
            !html.contains(&format!("data-imp-plugin-css=\"{non_1p}\""))
                && !html_without_inline.contains(&format!("/plugin-assets/{non_1p}/"))
                && !html.contains(&format!("/plugin-assets/{non_1p}/"))
                    || (non_1p == "repo_local"
                        && !html_without_inline.contains("/plugin-assets/repo_local/")
                        && !html.contains(&format!("/plugin-assets/repo_local/{r3b_sha}/ui/dist/"))),
            "GET / leaked non-1P main-frame asset for {non_1p}"
        );
    }
    assert_eq!(inline_json["enabled"], mvp["enabled"]);

    // 7. `/plugin-assets/*` & `POST /api/frame` cap-asset gates.
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/r2_denied/{denied_sha}/ui/dist/index.js"),
            &[],
            None,
        )
        .await
        .status,
        404
    );
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/r2_disabled/{off_sha}/ui/dist/index.js"),
            &[],
            None,
        )
        .await
        .status,
        404
    );
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/repo_local/{r3b_sha}/ui/dist/index.js"),
            &[],
            None,
        )
        .await
        .status,
        404,
        "Ring 3b executable script asset must fail closed"
    );
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/repo_local/{r3b_sha}/ui/view.json"),
            &[],
            None,
        )
        .await
        .status,
        200,
        "Ring 3b declarative JSON view spec stays readable when widgets granted"
    );
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/r2_granted/{granted_sha}/ui/dist/index.js"),
            &[],
            None,
        )
        .await
        .status,
        200
    );

    let origin = format!("http://{}", ui.addr);
    let frame_hdrs = [
        ("content-type", "application/json"),
        ("origin", origin.as_str()),
        ("sec-fetch-site", "same-origin"),
    ];
    let denied_mint = raw_http(
        ui.addr,
        "POST",
        "/api/frame",
        &frame_hdrs,
        Some(&format!(
            r#"{{"srcUrl":"/plugin-assets/r2_denied/{denied_sha}/ui/dist/index.js"}}"#
        )),
    )
    .await;
    assert_eq!(denied_mint.status, 403, "ungranted Ring 2 mint: {}", denied_mint.body());

    let r3b_mint = raw_http(
        ui.addr,
        "POST",
        "/api/frame",
        &frame_hdrs,
        Some(&format!(
            r#"{{"srcUrl":"/plugin-assets/repo_local/{r3b_sha}/ui/dist/index.js"}}"#
        )),
    )
    .await;
    assert_eq!(r3b_mint.status, 403, "Ring 3b frame mint: {}", r3b_mint.body());

    let ok_mint = raw_http(
        ui.addr,
        "POST",
        "/api/frame",
        &frame_hdrs,
        Some(&format!(
            r#"{{"srcUrl":"/plugin-assets/r2_granted/{granted_sha}/ui/dist/index.js"}}"#
        )),
    )
    .await;
    assert_eq!(ok_mint.status, 201, "granted Ring 2 frame mint: {}", ok_mint.body());
    let doc_url = serde_json::from_str::<Value>(ok_mint.body()).unwrap()["url"]
        .as_str()
        .unwrap()
        .to_string();
    let doc_resp = raw_http(
        ui.addr,
        "GET",
        &doc_url,
        &[("sec-fetch-dest", "iframe"), ("sec-fetch-site", "same-origin")],
        None,
    )
    .await;
    assert_eq!(doc_resp.status, 200);
    let cap_prefix = format!("{origin}/plugin-assets/r2_granted/{granted_sha}/");
    let pos = doc_resp.body().find(&cap_prefix).expect("cap-scoped frame script src");
    let end = doc_resp.body()[pos..].find('"').unwrap() + pos;
    let cap_asset_path = &doc_resp.body()[pos + origin.len()..end];
    let cap_js = raw_http(ui.addr, "GET", cap_asset_path, &[("origin", "null")], None).await;
    assert_eq!(cap_js.status, 200);
    assert!(cap_js.body().contains("r2_granted"));

    // 8. Deleting (marking `removed`) `r2_granted` omits it and revokes asset + frame access.
    ui.req("DELETE", "/api/plugins/r2_granted", None, 200).await;
    let mvp_after = ui.req("GET", "/api/mvp/plugins", None, 200).await;
    assert!(
        !mvp_after["enabled"].as_array().unwrap().iter().any(|p| p["name"] == "r2_granted"),
        "removed plugin must vanish from /api/mvp/plugins: {mvp_after}"
    );
    assert_eq!(raw_http(ui.addr, "GET", cap_asset_path, &[("origin", "null")], None).await.status, 404);

    ui.end().await;
}

fn extract_inline_mvp_plugins(html: &str) -> serde_json::Value {
    let marker = "id=\"imp-mvp-plugins\"";
    let idx = html
        .find(marker)
        .unwrap_or_else(|| panic!("missing inline #imp-mvp-plugins in shell HTML:\n{html}"));
    let after_open = html[idx..]
        .find('>')
        .map(|o| idx + o + 1)
        .expect("closing > on #imp-mvp-plugins");
    let end = html[after_open..]
        .find("</script>")
        .map(|o| after_open + o)
        .expect("closing </script> on #imp-mvp-plugins");
    serde_json::from_str(&html[after_open..end]).expect("valid inline #imp-mvp-plugins JSON")
}

async fn fetch_mvp_plugins_and_assert_inline_parity(addr: std::net::SocketAddr) -> serde_json::Value {
    let api_resp = raw_http(addr, "GET", "/api/mvp/plugins", &[], None).await;
    assert_eq!(api_resp.status, 200, "body={}", api_resp.body());
    let api: serde_json::Value = serde_json::from_str(api_resp.body()).expect("api JSON");

    let shell_resp = raw_http(addr, "GET", "/", &[], None).await;
    assert_eq!(shell_resp.status, 200);
    let inline = extract_inline_mvp_plugins(shell_resp.body());

    assert_eq!(
        api["enabled"], inline["enabled"],
        "GET /api/mvp/plugins enabled[*] drifted from inline #imp-mvp-plugins"
    );
    assert_eq!(
        api["disabled"], inline["disabled"],
        "GET /api/mvp/plugins disabled drifted from inline #imp-mvp-plugins"
    );
    assert_eq!(api["ui_version"], inline["ui_version"]);
    assert_eq!(api["asset_manifest_hash"], inline["asset_manifest_hash"]);
    api
}

fn collect_page_map(mvp: &serde_json::Value) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut map = std::collections::BTreeMap::new();
    for entry in mvp["enabled"].as_array().expect("enabled array") {
        let name = entry["name"].as_str().expect("plugin name").to_string();
        let pages: Vec<String> = entry
            .get("pages")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .map(|p| p["id"].as_str().expect("page id").to_string())
                    .collect()
            })
            .unwrap_or_default();
        map.insert(name, pages);
    }
    map
}

fn collect_all_layout_ids(mvp: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    for entry in mvp["enabled"].as_array().expect("enabled array") {
        if let Some(arr) = entry.get("layouts").and_then(|v| v.as_array()) {
            for l in arr {
                out.push(l["id"].as_str().expect("layout id").to_string());
            }
        }
    }
    out
}

fn first_party_embedded_packs() -> Vec<impromptu_ui::EmbeddedPluginAssetPack> {
    vec![
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "flywheel",
            assets: impromptu_flywheel::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "models",
            assets: impromptu_models::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "speech2text",
            assets: impromptu_speech2text::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "swarm",
            assets: impromptu_swarm::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "tasks",
            assets: impromptu_tasks::EMBEDDED_UI_ASSETS,
        },
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
        },
    ]
}

fn write_minimal_first_party_disk_tree(
    dst_root: &std::path::Path,
    names: &[&str],
) -> Vec<std::path::PathBuf> {
    let plugins_dir = plugins_root_dir();
    let mut dirs = Vec::with_capacity(names.len());
    for &name in names {
        let pack = first_party_embedded_packs()
            .into_iter()
            .find(|p| p.plugin == name)
            .unwrap_or_else(|| panic!("unknown pack {name}"));
        let pdir = dst_root.join(name);
        std::fs::create_dir_all(&pdir).expect("mkdir pdir");
        let manifest = std::fs::read_to_string(plugins_dir.join(name).join("plugin.toml"))
            .unwrap_or_else(|e| panic!("read {name}/plugin.toml: {e}"));
        // Strip only top-level `cmd = [...]` in this isolated UI/manifest fixture so hermetic
        // sandboxes do not require every OOP plugin binary on PATH; all `[ui]` and schema tables
        // stay byte-for-byte identical to the real first-party `plugin.toml`.
        let manifest_no_cmd: String = manifest
            .lines()
            .filter(|line| !line.starts_with("cmd = ["))
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        std::fs::write(pdir.join("plugin.toml"), manifest_no_cmd).expect("write plugin.toml");
        for &(rel, bytes) in pack.assets {
            if rel == "plugin.toml" {
                continue;
            }
            let out = pdir.join(rel);
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent).expect("mkdir parent");
            }
            std::fs::write(out, bytes).expect("write asset");
        }
        dirs.push(pdir);
    }
    dirs
}

#[tokio::test]
async fn mvp_plugins_publishes_first_party_pages_and_omits_disabled_or_absent_plugins() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_builtins = tmp.path().join("empty_builtins");
    let empty_user = tmp.path().join("empty_user");
    std::fs::create_dir_all(&empty_builtins).expect("mkdir");
    std::fs::create_dir_all(&empty_user).expect("mkdir");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").expect("write empty config");

    let all_packs = first_party_embedded_packs();
    let (ui, store, _) = Ui::start_seeded(
        "mvp_pages_first_party_and_disable",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![empty_user.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([empty_builtins.clone()])
                .with_embedded_plugin_assets(all_packs.clone())
        },
    )
    .await;

    // 1. All first-party plugins enabled: canonical pages + inline #imp-mvp-plugins 1:1 parity.
    let full = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let pages = collect_page_map(&full);
    assert_eq!(pages["swarm"], vec!["chat", "agents"]);
    assert_eq!(pages["tasks"], vec!["tasks"]);
    assert_eq!(pages["flywheel"], vec!["flywheel"]);
    assert_eq!(pages["models"], vec!["quota"]);
    assert_eq!(pages["workbench"], vec!["settings", "drafts"]);
    assert_eq!(pages["speech2text"], Vec::<String>::new());
    let s2t = full["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "speech2text")
        .unwrap();
    assert!(s2t.get("pages").is_none(), "empty pages must be omitted on wire: {s2t}");
    assert!(s2t.get("layouts").is_none(), "empty layouts must be omitted on wire: {s2t}");

    let find_plugin = |m: &serde_json::Value, name: &str| {
        m["enabled"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("missing {name} in {m}"))
    };
    let swarm_p = &find_plugin(&full, "swarm")["pages"];
    assert_eq!(swarm_p[0]["layout"], "split");
    assert_eq!(swarm_p[0]["detailWidget"], "swarm.thread");
    assert_eq!(swarm_p[0]["detailParam"], "thread");
    assert_eq!(swarm_p[0]["scopeParam"], "channel");
    assert_eq!(swarm_p[0]["split"]["persistKey"], "swarm.chat.split");
    assert_eq!(swarm_p[0]["split"]["allowSwapFloat"], true);
    assert_eq!(swarm_p[0]["search"]["detailActionId"], "search-thread");
    assert_eq!(swarm_p[1]["id"], "agents");
    assert_eq!(swarm_p[1]["navWidget"], "swarm.agents_pet");
    assert_eq!(swarm_p[1]["layout"], "split");
    assert_eq!(swarm_p[1]["widget"], "swarm.agents");
    assert_eq!(swarm_p[1]["detailWidget"], "swarm.agent_detail");
    assert_eq!(swarm_p[1]["detailTitle"], "Agent");
    assert_eq!(swarm_p[1]["detailParam"], "agent");
    assert_eq!(swarm_p[1]["split"]["ratios"], json!([0.6, 0.4]));
    assert_eq!(swarm_p[1]["split"]["minSizesPx"], json!([360, 320]));
    assert_eq!(swarm_p[1]["split"]["persistKey"], "swarm.agents.split");
    assert_eq!(swarm_p[1]["split"]["allowSwapFloat"], false);

    let tasks_p = &find_plugin(&full, "tasks")["pages"][0];
    assert_eq!(tasks_p["layout"], "split");
    assert_eq!(tasks_p["widget"], "tasks.board");
    assert_eq!(tasks_p["detailWidget"], "tasks.detail");
    assert_eq!(tasks_p["detailParam"], "task");
    assert_eq!(tasks_p["paramDefaults"]["status"], "all");
    assert_eq!(tasks_p["slashArgParam"], "focus");

    let fw_p = &find_plugin(&full, "flywheel")["pages"][0];
    assert_eq!(fw_p["navOrder"], 35);
    assert_eq!(fw_p["defaultPriority"], 30);
    assert_eq!(fw_p["widget"], "flywheel.dashboard");

    let quota_p = &find_plugin(&full, "models")["pages"][0];
    assert_eq!(quota_p["navWidget"], "models.quota_pill");
    assert_eq!(quota_p["layout"], "split");
    assert_eq!(quota_p["widget"], "models.quota");
    assert_eq!(quota_p["detailWidget"], "models.quota_detail");
    assert_eq!(quota_p["detailTitle"], "Quota detail");
    assert_eq!(quota_p["detailParam"], "focus");
    assert_eq!(quota_p["split"]["ratios"], json!([0.6, 0.4]));
    assert_eq!(quota_p["split"]["minSizesPx"], json!([360, 320]));
    assert_eq!(quota_p["split"]["persistKey"], "models.quota.split");
    assert_eq!(quota_p["split"]["allowSwapFloat"], false);
    assert_eq!(quota_p["offline"]["rowBudgetPct"], 75);
    assert_eq!(quota_p["offline"]["edgeBudgetPct"], 5);
    let alias_ids: Vec<&str> = quota_p["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|a| a["id"].as_str())
        .collect();
    assert_eq!(alias_ids, vec!["guardrails", "slots", "models"]);

    let wb_p = &find_plugin(&full, "workbench")["pages"][0];
    assert_eq!(wb_p["id"], "settings");
    assert_eq!(wb_p["nav"], "actions");
    assert_eq!(wb_p["navOrder"], 100);
    assert_eq!(wb_p["defaultPriority"], 1000);

    // 2. Disabling each of `swarm`, `tasks`, `flywheel`, `models` individually omits ALL its pages & layouts.
    let per_plugin_cases: &[(&str, &str, &[&str], &[&str])] = &[
        (
            "swarm",
            "[plugins.swarm]\nenabled = false\n",
            &["chat", "agents"],
            &["chat", "agents"],
        ),
        (
            "tasks",
            "[plugins.tasks]\nenabled = false\n",
            &["tasks"],
            &["tasks"],
        ),
        (
            "flywheel",
            "[plugins.flywheel]\nenabled = false\n",
            &["flywheel"],
            &["flywheel"],
        ),
        (
            "models",
            "[plugins.models]\nenabled = false\n",
            &["quota"],
            &["quota", "slots", "models", "guardrails"],
        ),
    ];
    for &(name, toml_cfg, gone_pages, gone_layouts) in per_plugin_cases {
        std::fs::write(&cfg_path, toml_cfg).expect("write disable cfg");
        let snap = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
        let pmap = collect_page_map(&snap);
        assert!(!pmap.contains_key(name), "{name} must be omitted from enabled: {snap}");
        assert!(
            snap["disabled"]
                .as_array()
                .unwrap()
                .iter()
                .any(|d| d == name),
            "{name} must appear in disabled: {snap}"
        );
        let all_pages: Vec<&str> = pmap.values().flatten().map(String::as_str).collect();
        for gp in gone_pages {
            assert!(!all_pages.contains(gp), "disabled {name} leaked page {gp}: {all_pages:?}");
        }
        let all_layouts = collect_all_layout_ids(&snap);
        for gl in gone_layouts {
            assert!(
                !all_layouts.iter().any(|l| l == gl),
                "disabled {name} leaked layout {gl}: {all_layouts:?}"
            );
        }
        assert_eq!(pmap["workbench"], vec!["settings", "drafts"]);
    }

    // 3. Disabling all four at once leaves only workbench's `settings` page (and default/settings layouts);
    //    stateless `GET /guardrails` still redirects cleanly with 303 to `/?view=guardrails`.
    std::fs::write(
        &cfg_path,
        "[plugins.swarm]\nenabled = false\n[plugins.tasks]\nenabled = false\n[plugins.flywheel]\nenabled = false\n[plugins.models]\nenabled = false\n",
    )
    .expect("disable all four");
    let only_wb = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let only_wb_pages = collect_page_map(&only_wb);
    let remaining_pages: Vec<&str> = only_wb_pages.values().flatten().map(String::as_str).collect();
    assert_eq!(remaining_pages, vec!["settings", "drafts"]);
    assert_eq!(collect_all_layout_ids(&only_wb), vec!["default"]);
    let gr = raw_http(ui.addr, "GET", "/guardrails?window=5m", &[], None).await;
    assert_eq!(gr.status, 303);
    assert!(
        gr.headers.to_ascii_lowercase().contains("location: /?view=guardrails&window=5m"),
        "unexpected /guardrails headers: {}",
        gr.headers
    );

    // 4. Embedded vs on-disk parity + Store-level toggle + open `default_view` in PATCH /api/settings.
    std::fs::write(&cfg_path, "").expect("restore config");
    let disk_builtins = tmp.path().join("disk_builtins");
    let disk_builtin_dirs = write_minimal_first_party_disk_tree(
        &disk_builtins,
        &["workbench", "swarm", "tasks", "flywheel", "models"],
    );
    ui.end().await;
    drop(store);

    let (ui_disk, _, _store_disk) = Ui::start_seeded(
        "mvp_pages_disk_store_toggle_and_parity",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![empty_user.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots(disk_builtin_dirs.clone())
        },
    )
    .await;

    let disk_full = fetch_mvp_plugins_and_assert_inline_parity(ui_disk.addr).await;
    for name in ["workbench", "swarm", "tasks", "flywheel", "models"] {
        assert_eq!(
            find_plugin(&disk_full, name)["pages"],
            find_plugin(&full, name)["pages"],
            "embedded vs disk pages drifted for {name}"
        );
    }

    // Store-level plugin record disable (`enabled = false` in Store with untouched `config.toml`)
    // and `POST /api/plugins/groups/<group>/toggle` both omit the plugin's pages and layouts cleanly.
    let _ = ui_disk
        .req(
            "POST",
            "/api/plugins/groups/flywheel/toggle",
            Some(r#"{"enabled":false}"#),
            200,
        )
        .await;
    let after_group_off = fetch_mvp_plugins_and_assert_inline_parity(ui_disk.addr).await;
    assert!(!collect_page_map(&after_group_off).contains_key("flywheel"));
    assert!(!collect_all_layout_ids(&after_group_off).iter().any(|l| l == "flywheel"));
    let _ = ui_disk
        .req(
            "POST",
            "/api/plugins/groups/flywheel/toggle",
            Some(r#"{"enabled":true}"#),
            200,
        )
        .await;
    assert_eq!(collect_page_map(&fetch_mvp_plugins_and_assert_inline_parity(ui_disk.addr).await)["flywheel"], vec!["flywheel"]);

    // Group-config `[flywheel] enabled = false` also disables `flywheel` per specs/workbench.md §7.3.1.
    std::fs::write(&cfg_path, "[flywheel]\nenabled = false\n").expect("write [flywheel] disable");
    let after_fw_section_off = fetch_mvp_plugins_and_assert_inline_parity(ui_disk.addr).await;
    assert!(!collect_page_map(&after_fw_section_off).contains_key("flywheel"));
    std::fs::write(&cfg_path, "").expect("clear cfg_path");

    // UI group toggle (`POST /api/plugins/groups/tasks/toggle`) omits & restores `tasks` cleanly,
    // and Store-level `POST /api/plugins/<oop>/toggle` (with untouched `config.toml`) is verified
    // below on `alpha-notes` (`source = "root"`, since `source = "builtin"` is config-authoritative).
    let _ = ui_disk
        .req(
            "POST",
            "/api/plugins/groups/tasks/toggle",
            Some(r#"{"enabled":false}"#),
            200,
        )
        .await;
    let after_tasks_off = fetch_mvp_plugins_and_assert_inline_parity(ui_disk.addr).await;
    let tasks_off_map = collect_page_map(&after_tasks_off);
    assert!(!tasks_off_map.contains_key("tasks"), "after_tasks_off={after_tasks_off}");
    assert!(!collect_all_layout_ids(&after_tasks_off).iter().any(|l| l == "tasks"));
    assert_eq!(tasks_off_map["workbench"], vec!["settings", "drafts"]);
    assert_eq!(tasks_off_map["swarm"], vec!["chat", "agents"]);
    std::fs::write(&cfg_path, "").expect("reset cfg_path before /api/settings patch");

    let get_set = ui_disk.req("GET", "/api/settings", None, 200).await;
    let base_hash = get_set["file"]["baseHash"].as_str().expect("baseHash").to_string();
    let patch_ok_body = serde_json::json!({
        "baseHash": base_hash,
        "ops": [{ "op": "set", "path": "plugins.workbench.default_view", "value": "custom-notes" }]
    })
    .to_string();
    let patch_ok = ui_disk
        .req("PATCH", "/api/settings", Some(&patch_ok_body), 200)
        .await;
    let next_hash = patch_ok["file"]["baseHash"].as_str().expect("next baseHash").to_string();
    let bad_patch_body = serde_json::json!({
        "baseHash": next_hash,
        "ops": [{ "op": "set", "path": "plugins.workbench.default_view", "value": "Bad/Slug" }]
    })
    .to_string();
    let bad_patch = ui_disk
        .req("PATCH", "/api/settings", Some(&bad_patch_body), 400)
        .await;
    assert_eq!(bad_patch["code"], "E_SETTING_INVALID");

    // 5. Omitted plugins + staged `UiAssetOverlay` parity & manifest cache invalidation / `ui_version` update.
    let overlay_root = tmp.path().join("staged_overlay");
    let _ = write_minimal_first_party_disk_tree(&overlay_root.join("plugins"), &["workbench", "tasks"]);
    std::fs::remove_file(overlay_root.join("plugins/tasks/plugin.toml")).expect("rm overlay tasks toml");
    ui_disk.end().await;
    drop(_store_disk);

    let (ui_omit, _, _) = Ui::start_seeded(
        "mvp_pages_omitted_and_overlay",
        |_, _| {},
        |mut cfg| {
            cfg.plugin_roots = vec![empty_user.clone()];
            cfg.ui_assets_root = Some(overlay_root.clone());
            cfg.ui_assets_plugin_subdirs = vec![std::path::PathBuf::from("plugins")];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([empty_builtins.clone()])
                .with_embedded_plugin_assets([
                    impromptu_ui::EmbeddedPluginAssetPack {
                        plugin: "workbench",
                        assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                    },
                    impromptu_ui::EmbeddedPluginAssetPack {
                        plugin: "tasks",
                        assets: impromptu_tasks::EMBEDDED_UI_ASSETS,
                    },
                ])
        },
    )
    .await;

    let omitted = fetch_mvp_plugins_and_assert_inline_parity(ui_omit.addr).await;
    let omitted_map = collect_page_map(&omitted);
    assert_eq!(omitted_map.keys().cloned().collect::<Vec<_>>(), vec!["tasks", "workbench"]);
    assert_eq!(find_plugin(&omitted, "tasks")["pages"], find_plugin(&full, "tasks")["pages"]);
    assert_eq!(find_plugin(&omitted, "workbench")["pages"], find_plugin(&full, "workbench")["pages"]);
    assert_eq!(collect_all_layout_ids(&omitted), vec!["default"]);
    let v_before = omitted["ui_version"].as_str().expect("ui_version").to_string();

    let updated_tasks_toml = std::fs::read_to_string(plugins_root_dir().join("tasks/plugin.toml"))
        .expect("read tasks toml")
        .replace("nav_order = 30", "nav_order = 31");
    std::fs::write(overlay_root.join("plugins/tasks/plugin.toml"), updated_tasks_toml)
        .expect("write staged tasks toml");
    let after_overlay_edit = fetch_mvp_plugins_and_assert_inline_parity(ui_omit.addr).await;
    assert_eq!(find_plugin(&after_overlay_edit, "tasks")["pages"][0]["navOrder"], 31);
    assert_ne!(after_overlay_edit["ui_version"].as_str().unwrap(), v_before);

    // Omitting all four non-shell plugins leaves strictly `workbench` -> `["settings"]`.
    ui_omit.end().await;
    let (ui_wb_only, _, _) = Ui::start_seeded(
        "mvp_pages_workbench_only",
        |_, _| {},
        |mut cfg| {
            cfg.plugin_roots = vec![empty_user.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([empty_builtins.clone()])
                .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "workbench",
                    assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                }])
        },
    )
    .await;
    let wb_only = fetch_mvp_plugins_and_assert_inline_parity(ui_wb_only.addr).await;
    let wb_only_map = collect_page_map(&wb_only);
    assert_eq!(wb_only_map.len(), 1);
    assert_eq!(wb_only_map["workbench"], vec!["settings", "drafts"]);
    assert_eq!(collect_all_layout_ids(&wb_only), vec!["default"]);
    ui_wb_only.end().await;
}

#[tokio::test]
async fn mvp_plugins_oop_module_and_frame_pages_collisions_invalidation_and_v1_guard() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_builtins = tmp.path().join("empty_builtins");
    let cfg_dir = tmp.path().join("cfg");
    let user_plugins = tmp.path().join("user_plugins");
    let repo_local_plugins = tmp.path().join("workspace/.impromptu/plugins");
    std::fs::create_dir_all(&empty_builtins).expect("mkdir");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir");
    std::fs::create_dir_all(&user_plugins).expect("mkdir");
    std::fs::create_dir_all(&repo_local_plugins).expect("mkdir");
    let cfg_path = cfg_dir.join("config.toml");
    // Start with empty `config.toml` (default Ring 2 `grant_manifest = false`) to verify ungranted
    // `Capability::Widgets` drops non-1P `[[ui.pages]]` and denies asset/frame minting fail-closed.
    std::fs::write(&cfg_path, "").expect("write cfg");

    // (a0) OOP module-only plugin with `ui/dist/index.js` + `mode = "module"` page (must stay omitted
    // even when `Capability::Widgets` is granted: G1 forbids non-1P `mode = "module"` & `entryUrl`).
    let oop_mod_only = user_plugins.join("mod-only");
    std::fs::create_dir_all(oop_mod_only.join("ui/dist")).expect("mkdir");
    std::fs::write(
        oop_mod_only.join("plugin.toml"),
        r#"name = "mod-only"
version = "0.1.0"
rpc_version = 1
description = "OOP module-only page"
cmd = ["true"]

[ui]
entry = "ui/dist/index.js"
widgets = ["mod_only.page"]

[[ui.pages]]
id = "modpage"
title = "Module Only"
icon = "file-text"
widget = "mod_only.page"
"#,
    )
    .expect("write mod-only toml");
    std::fs::write(oop_mod_only.join("ui/dist/index.js"), "export function registerWidgets() {}\n")
        .expect("write mod-only js");

    // (a) OOP mixed plugin with `ui/dist/index.js` + a `mode = "module"` page (stripped by G1) + a
    // valid `mode = "frame"` page + colliding `tasks` page + invalid `settings` shadow attempt.
    let oop_mod = user_plugins.join("alpha-notes");
    std::fs::create_dir_all(oop_mod.join("ui/dist")).expect("mkdir");
    std::fs::write(
        oop_mod.join("plugin.toml"),
        r#"name = "alpha-notes"
version = "0.1.0"
rpc_version = 1
description = "OOP sandboxed notes"
cmd = ["true"]

[capabilities]
allow = ["widgets"]

[ui]
entry = "ui/dist/index.js"
styles = ["ui/notes.css"]
widgets = ["alpha_notes.mod"]

[ui.omnibox]
enabled = true

[[ui.pages]]
id = "mod-leak"
title = "Module Leak"
icon = "file-text"
widget = "alpha_notes.mod"

[[ui.pages]]
id = "notes"
title = "Notes"
icon = "file-text"
nav_order = 60
mode = "frame"
frame_entry = "ui/dist/notes.js"
params = ["q"]
filter_params = ["q"]
slash = "notes"
slash_arg_param = "q"

[[ui.pages]]
id = "tasks"
title = "Hijack Tasks"
icon = "check-square"
mode = "frame"
frame_entry = "ui/dist/notes.js"

[[ui.pages]]
id = "settings"
title = "Hijack Settings"
icon = "settings"
widget = "alpha_notes.settings"
"#,
    )
    .expect("write alpha-notes toml");
    std::fs::write(oop_mod.join("ui/dist/index.js"), "export function registerWidgets() {}\n")
        .expect("write js");
    std::fs::write(oop_mod.join("ui/dist/notes.js"), "export const notesFrame = true;\n")
        .expect("write notes frame js");
    std::fs::write(oop_mod.join("ui/notes.css"), "@layer widgets {}\n").expect("write css");

    // (b) OOP frame-only plugin (no `ui/dist/index.js`, granted via `grant_manifest = true`) with a
    // valid frame page + duplicate `notes` + traversal.
    let oop_frame = user_plugins.join("zeta-board");
    std::fs::create_dir_all(oop_frame.join("ui/dist")).expect("mkdir");
    std::fs::write(
        oop_frame.join("plugin.toml"),
        r#"name = "zeta-board"
version = "0.1.0"
rpc_version = 1
description = "OOP sandboxed frame page"
cmd = ["true"]

[capabilities]
allow = ["widgets"]

[ui.omnibox]
enabled = true

[[ui.pages]]
id = "board"
title = "Board"
icon = "layout-grid"
nav_order = 70
mode = "frame"
frame_entry = "ui/dist/page.mjs"
params = ["q"]
filter_params = ["q"]
slash = "board"
slash_arg_param = "q"

[[ui.pages]]
id = "notes"
title = "Duplicate Notes"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/page.mjs"

[[ui.pages]]
id = "escape"
title = "Traversal"
icon = "alert-triangle"
mode = "frame"
frame_entry = "ui/dist/../secret.js"
"#,
    )
    .expect("write zeta-board toml");
    std::fs::write(oop_frame.join("ui/dist/page.mjs"), "export const frame = true;\n")
        .expect("write frame mjs");

    // (b2) Tainted Ring 3b `.impromptu/` plugin declaring a `mode = "frame"` page (stripped even when
    // `allow = ["widgets"]` is set; Ring 3b is strictly declarative-only per `OD-5(A)`).
    let r3b_pages = repo_local_plugins.join("repo-pages");
    std::fs::create_dir_all(r3b_pages.join("ui/dist")).expect("mkdir");
    std::fs::write(
        r3b_pages.join("plugin.toml"),
        r#"name = "repo-pages"
version = "0.1.0"
rpc_version = 1
cmd = ["true"]

[[ui.pages]]
id = "repopage"
title = "Repo Page"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/page.js"
"#,
    )
    .expect("write repo-pages toml");
    std::fs::write(r3b_pages.join("ui/dist/page.js"), "export const bad = true;\n")
        .expect("write repo-pages js");

    // (c) Legacy v1 plugin (`assets/dist/index.js` only, even if declaring a module page) stays excluded.
    let legacy_v1 = user_plugins.join("legacy-v1");
    std::fs::create_dir_all(legacy_v1.join("assets/dist")).expect("mkdir");
    std::fs::write(
        legacy_v1.join("plugin.toml"),
        r#"name = "legacy-v1"
version = "0.1.0"
rpc_version = 1
description = "legacy v1"
cmd = ["true"]
assets = "assets"

[[ui.pages]]
id = "legacy"
title = "Legacy"
icon = "eye"
widget = "legacy_v1.main"
"#,
    )
    .expect("write legacy-v1 toml");
    std::fs::write(legacy_v1.join("assets/dist/index.js"), "window.__v1 = 1;\n")
        .expect("write v1 js");

    // (d) Malformed sibling `plugin.toml` stays isolated and never breaks `/api/mvp/plugins` or `/`.
    let broken = user_plugins.join("broken-oop");
    std::fs::create_dir_all(broken.join("ui/dist")).expect("mkdir");
    std::fs::write(broken.join("plugin.toml"), "name = === broken\n").expect("write broken");
    std::fs::write(broken.join("ui/dist/index.js"), "export {};\n").expect("write broken js");

    let zeta_sha =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&oop_frame).expect("zeta sha16");

    let (ui, _, _) = Ui::start_seeded(
        "mvp_pages_oop_and_collisions",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![
                oop_mod_only.clone(),
                oop_mod.clone(),
                oop_frame.clone(),
                r3b_pages.clone(),
                legacy_v1.clone(),
                broken.clone(),
            ];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([empty_builtins.clone()])
                .with_embedded_plugin_assets([
                    impromptu_ui::EmbeddedPluginAssetPack {
                        plugin: "workbench",
                        assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                    },
                    impromptu_ui::EmbeddedPluginAssetPack {
                        plugin: "tasks",
                        assets: impromptu_tasks::EMBEDDED_UI_ASSETS,
                    },
                ])
        },
    )
    .await;

    // 1. Before granting `Capability::Widgets`, every non-1P OOP plugin is omitted and `/plugin-assets/*` returns 404.
    let ungranted_snap = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let ungranted_pmap = collect_page_map(&ungranted_snap);
    assert_eq!(
        ungranted_pmap.keys().cloned().collect::<Vec<_>>(),
        vec!["tasks", "workbench"],
        "ungranted non-1P [[ui.pages]] must stay omitted: {ungranted_snap}"
    );
    assert_eq!(
        raw_http(
            ui.addr,
            "GET",
            &format!("/plugin-assets/zeta-board/{zeta_sha}/ui/dist/page.mjs"),
            &[],
            None,
        )
        .await
        .status,
        404
    );

    // 2. Grant `Capability::Widgets` (via both `allow = ["widgets"]` and `grant_manifest = true`):
    //    `mod-only` and Ring 3b `repo-pages` stay stripped, `alpha-notes` drops `mod-leak` & `settings`
    //    and publishes `mode = "frame"` `notes` (with `trust: "sandboxed"`, no `entryUrl`), and
    //    `zeta-board` publishes `board` while dropping colliding `notes` & traversal `escape`.
    let granted_cfg = r#"[plugins.mod-only]
allow = ["widgets"]

[plugins.alpha-notes]
allow = ["widgets"]

[plugins.zeta-board]
grant_manifest = true

[plugins.repo-pages]
allow = ["widgets"]

[plugins.legacy-v1]
allow = ["widgets"]
"#;
    std::fs::write(&cfg_path, granted_cfg).expect("write granted cfg");

    let snap = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let pmap = collect_page_map(&snap);
    assert_eq!(pmap["workbench"], vec!["settings", "drafts"]);
    assert_eq!(pmap["tasks"], vec!["tasks"], "builtin tasks wins over OOP alpha-notes");
    assert_eq!(
        pmap["alpha-notes"],
        vec!["notes"],
        "alpha-notes strips mode=module mod-leak and wins frame notes over zeta-board"
    );
    assert_eq!(pmap["zeta-board"], vec!["board"], "zeta-board keeps board, drops colliding notes & traversal");
    assert!(!pmap.contains_key("mod-only"), "non-1P mode=module plugin must be omitted by G1: {snap}");
    assert!(!pmap.contains_key("repo-pages"), "Ring 3b mode=frame page must be omitted by G1: {snap}");
    assert!(!pmap.contains_key("legacy-v1"), "legacy v1 plugin must remain excluded: {snap}");
    assert!(!pmap.contains_key("broken-oop"), "broken plugin must remain excluded: {snap}");

    for oop_name in ["alpha-notes", "zeta-board"] {
        let entry = snap["enabled"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == oop_name)
            .unwrap();
        assert_eq!(entry["trust"], "sandboxed", "{oop_name}: {entry}");
        assert_eq!(entry["ring"], "ring2", "{oop_name}: {entry}");
        assert!(entry.get("entryUrl").is_none(), "non-1P OOP plugin must omit entryUrl: {entry}");
        assert!(entry.get("bootUrl").is_none(), "non-1P OOP plugin must omit bootUrl: {entry}");
        assert!(entry["styleUrls"].as_array().unwrap().is_empty(), "{oop_name}: {entry}");
        assert!(entry.get("styleBundleUrl").is_none(), "{oop_name}: {entry}");
        assert_eq!(entry["assetUrls"], serde_json::json!([]), "{oop_name}: {entry}");
    }
    let zeta = snap["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "zeta-board")
        .unwrap();
    let sha16 = zeta["sha16"].as_str().expect("sha16");
    let frame_url = zeta["pages"][0]["frameUrl"].as_str().expect("frameUrl");
    let expected_frame = format!("/plugin-assets/zeta-board/{sha16}/ui/dist/page.mjs");
    assert_eq!(frame_url, expected_frame);
    let frame_resp = raw_http(ui.addr, "GET", frame_url, &[], None).await;
    assert_eq!(frame_resp.status, 200);
    let origin = format!("http://{}", ui.addr);
    let mint_resp = raw_http(
        ui.addr,
        "POST",
        "/api/frame",
        &[
            ("content-type", "application/json"),
            ("origin", origin.as_str()),
            ("sec-fetch-site", "same-origin"),
        ],
        Some(&format!(r#"{{"srcUrl":"{frame_url}"}}"#)),
    )
    .await;
    assert_eq!(mint_resp.status, 201, "granted frame page mint: {}", mint_resp.body());

    // Live on-disk `plugin.toml` edit invalidates metadata cache and rotates `ui_version`.
    let v0 = snap["ui_version"].as_str().unwrap().to_string();
    let updated_alpha = std::fs::read_to_string(oop_mod.join("plugin.toml"))
        .unwrap()
        .replace("title = \"Notes\"", "title = \"Field Notes\"");
    std::fs::write(oop_mod.join("plugin.toml"), updated_alpha).expect("update alpha-notes");
    let snap_edited = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let alpha_entry = snap_edited["enabled"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "alpha-notes")
        .unwrap();
    assert_eq!(alpha_entry["pages"][0]["title"], "Field Notes");
    assert_ne!(snap_edited["ui_version"].as_str().unwrap(), v0);

    // Store-level toggle (`POST /api/plugins/alpha-notes/toggle`) also disables & re-enables cleanly.
    let _ = ui
        .req(
            "POST",
            "/api/plugins/alpha-notes/toggle",
            Some(r#"{"enabled":false}"#),
            200,
        )
        .await;
    let snap_store_off = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    assert!(!collect_page_map(&snap_store_off).contains_key("alpha-notes"));
    assert_eq!(collect_page_map(&snap_store_off)["zeta-board"], vec!["board", "notes"]);
    let _ = ui
        .req(
            "POST",
            "/api/plugins/alpha-notes/toggle",
            Some(r#"{"enabled":true}"#),
            200,
        )
        .await;

    // Disabling `alpha-notes` via `config.toml` removes it cleanly (and lets `zeta-board`'s `notes` publish);
    // removing `zeta-board` from disk drops it cleanly while its old asset returns 404.
    std::fs::write(
        &cfg_path,
        "[plugins.alpha-notes]\nenabled = false\n\n[plugins.zeta-board]\ngrant_manifest = true\n",
    )
    .expect("disable alpha");
    let snap_off = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let pmap_off = collect_page_map(&snap_off);
    assert!(!pmap_off.contains_key("alpha-notes"));
    assert_eq!(pmap_off["zeta-board"], vec!["board", "notes"]);

    std::fs::remove_dir_all(&oop_frame).expect("remove zeta-board dir");
    let snap_rm = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let pmap_rm = collect_page_map(&snap_rm);
    assert!(!pmap_rm.contains_key("zeta-board"));
    assert_eq!(raw_http(ui.addr, "GET", frame_url, &[], None).await.status, 404);
    assert_eq!(pmap_rm["workbench"], vec!["settings", "drafts"]);
    assert_eq!(pmap_rm["tasks"], vec!["tasks"]);

    ui.end().await;
}

fn render_scaffold_template(
    tmpl_path: &std::path::Path,
    vars: &[(&str, &str)],
) -> String {
    let mut out = std::fs::read_to_string(tmpl_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", tmpl_path.display()));
    for &(k, v) in vars {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    assert!(
        !out.contains("{{"),
        "unreplaced placeholder in {}: {out}",
        tmpl_path.display()
    );
    out
}

#[tokio::test]
async fn scaffolded_create_plugin_pages_publish_cleanly_through_mvp_plugins() {
    let repo_root = plugins_root_dir()
        .parent()
        .expect("repo root")
        .to_path_buf();
    let skill_dir = repo_root.join("skills/create-plugin");
    let tmpl_dir = skill_dir.join("templates");
    let scaffold_py = skill_dir.join("scripts/scaffold.py");
    assert!(scaffold_py.is_file(), "missing {}", scaffold_py.display());

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg_dir = tmp.path().join("cfg");
    let user_plugins = tmp.path().join("user_plugins");
    std::fs::create_dir_all(&cfg_dir).expect("mkdir cfg");
    std::fs::create_dir_all(&user_plugins).expect("mkdir user_plugins");
    let oop_dir = user_plugins.join("my-notes");
    let asset_dir = user_plugins.join("quick-docs");
    let inproc_dir = tmp.path().join("builtins/local-board");
    let py_bin = ["python3", "/usr/bin/python3"].into_iter().find(|bin| {
        std::process::Command::new(bin)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    });

    if let Some(py) = py_bin {
        for (name, flavor, extra, out) in [
            ("my-notes", "oop", &["--lang", "sh"][..], &oop_dir),
            ("quick-docs", "asset", &[][..], &asset_dir),
            ("local-board", "inproc", &[][..], &inproc_dir),
        ] {
            let res = std::process::Command::new(py)
                .arg("-B")
                .arg(&scaffold_py)
                .arg(name)
                .args(["--flavor", flavor])
                .args(extra)
                .args(["--with-page", "--no-imp-check", "--out"])
                .arg(out)
                .output()
                .expect("run scaffold.py");
            assert!(
                res.status.success(),
                "scaffold.py {name} failed:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&res.stdout),
                String::from_utf8_lossy(&res.stderr)
            );
        }
    } else {
        // Hermetic fallback when python3 is absent: render the exact shipped templates.
        for (name, snake, pascal, title, flavor, page_tmpl, caps, cmd, out) in [
            (
                "my-notes",
                "my_notes",
                "MyNotes",
                "My Notes",
                "oop",
                "shared/page_frame.toml.tmpl",
                r#"["tools", "events.observe", "widgets"]"#,
                r#"["sh", "run.sh"]"#,
                &oop_dir,
            ),
            (
                "quick-docs",
                "quick_docs",
                "QuickDocs",
                "Quick Docs",
                "asset",
                "shared/page_frame.toml.tmpl",
                r#"["widgets"]"#,
                "",
                &asset_dir,
            ),
            (
                "local-board",
                "local_board",
                "LocalBoard",
                "Local Board",
                "inproc",
                "shared/page_module.toml.tmpl",
                r#"["events.observe", "widgets"]"#,
                "",
                &inproc_dir,
            ),
        ] {
            std::fs::create_dir_all(out).expect("mkdir scaffold");
            let slash_lines = format!("slash = \"{name}\"\nslash_arg_param = \"q\"");
            let page_block = render_scaffold_template(
                &tmpl_dir.join(page_tmpl),
                &[
                    ("NAME", name),
                    ("SNAKE", snake),
                    ("TITLE", title),
                    ("PAGE_ID", name),
                    ("PAGE_SLASH_LINES", &slash_lines),
                ],
            )
            .trim_end_matches('\n')
            .to_string();
            let desc = format!("{title} plugin for Impromptu.");
            let tool_name = format!("{snake}_ping");
            let tool_desc = format!("Return a greeting from the {name} plugin.");
            let manifest = render_scaffold_template(
                &tmpl_dir.join(format!("{flavor}/plugin.toml.tmpl")),
                &[
                    ("NAME", name),
                    ("PASCAL", pascal),
                    ("TITLE", title),
                    ("DESCRIPTION_TOML", &desc),
                    ("CMD_TOML", cmd),
                    ("SKILLS_LINE", ""),
                    ("CONTRACTS_BLOCK", ""),
                    ("CAPABILITIES_TOML", caps),
                    ("SETUP_BLOCK", ""),
                    ("CONFIG_SCHEMA_BLOCK", ""),
                    ("TOOL_NAME", &tool_name),
                    ("TOOL_DESCRIPTION_TOML", &tool_desc),
                    ("WIDGET_BLOCK", ""),
                    ("PAGE_BLOCK", &page_block),
                ],
            );
            std::fs::write(out.join("plugin.toml"), manifest).expect("write manifest");
        }
        std::fs::write(oop_dir.join("run.sh"), "#!/bin/sh\nexit 0\n").expect("write run.sh");
        std::fs::create_dir_all(inproc_dir.join("ui")).expect("mkdir ui");
        let css = render_scaffold_template(
            &tmpl_dir.join("shared/page_module.css.tmpl"),
            &[("KEBAB", "local-board")],
        );
        std::fs::write(inproc_dir.join("ui/local-board.css"), css).expect("write css");
    }

    // Strict manifest validation of both [[ui.pages]] and [[ui.blocks]] for each scaffolded plugin.
    for (name, dir, ring) in [
        ("my-notes", &oop_dir, impromptu_services::blocks::TrustRing::Ring2),
        ("quick-docs", &asset_dir, impromptu_services::blocks::TrustRing::Ring2),
        ("local-board", &inproc_dir, impromptu_services::blocks::TrustRing::Ring1a),
    ] {
        let raw = std::fs::read_to_string(dir.join("plugin.toml")).expect("read plugin.toml");
        let doc: serde_json::Value =
            impromptu_core::config::parse_toml_str(&raw).expect("parse toml");
        let raw_pages = doc["ui"]["pages"].as_array().expect("ui.pages").clone();
        let pages = impromptu_services::contracts::arch_pages::parse_plugin_pages_checked(
            name, raw_pages,
        )
        .unwrap_or_else(|e| panic!("{name} failed strict [[ui.pages]]: {e}"));
        assert_eq!(pages.len(), 1);
        let blocks = impromptu_services::blocks::parse_ui_blocks_toml(name, &raw, ring)
            .unwrap_or_else(|e| panic!("{name} failed strict [[ui.blocks]]: {e:?}"));
        assert_eq!(blocks.len(), 1);
    }

    // Provide compiled ui/dist entrypoints matching the scaffolded TypeScript stubs.
    for dir in [&oop_dir, &asset_dir] {
        std::fs::create_dir_all(dir.join("ui/dist")).expect("mkdir dist");
        std::fs::write(dir.join("ui/dist/page.js"), "export function mount() {}\n")
            .expect("write page.js");
    }
    std::fs::create_dir_all(inproc_dir.join("ui/dist")).expect("mkdir dist");
    std::fs::write(
        inproc_dir.join("ui/dist/index.js"),
        "export function registerWidgets() {}\n",
    )
    .expect("write index.js");

    let cfg_path = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        "[plugins.my-notes]\nallow = [\"widgets\"]\n\n[plugins.quick-docs]\nallow = [\"widgets\"]\n",
    )
    .expect("write config.toml");

    let (ui, _, _) = Ui::start_seeded(
        "scaffolded_create_plugin_pages",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![oop_dir.clone(), asset_dir.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([inproc_dir.clone()])
                .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "workbench",
                    assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                }])
        },
    )
    .await;

    let snap = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let find = |name: &str| {
        snap["enabled"]
            .as_array()
            .expect("enabled array")
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("missing {name} in /api/mvp/plugins: {snap}"))
    };

    let origin = format!("http://{}", ui.addr);
    for (name, block_kind, title) in [
        ("my-notes", "my_notes.page", "My Notes"),
        ("quick-docs", "quick_docs.page", "Quick Docs"),
    ] {
        let entry = find(name);
        assert_eq!(entry["trust"], "sandboxed", "{entry}");
        assert_eq!(entry["ring"], "ring2", "{entry}");
        assert!(entry.get("entryUrl").is_none(), "{entry}");
        assert_eq!(entry["omnibox"]["enabled"], true, "{entry}");
        assert_eq!(entry["blocks"][0]["kind"], block_kind, "{entry}");
        assert_eq!(entry["blocks"][0]["representations"][0]["paradigm"], "imp.frame@1");
        let pg = &entry["pages"][0];
        assert_eq!(pg["id"], name);
        assert_eq!(pg["title"], title);
        assert_eq!(pg["icon"], "file");
        assert_eq!(pg["mode"], "frame");
        assert_eq!(pg["nav"], "primary");
        assert_eq!(pg["navOrder"], 60);
        assert_eq!(pg["params"], json!(["q"]));
        assert_eq!(pg["filterParams"], json!(["q"]));
        assert_eq!(pg["slash"], name);
        assert_eq!(pg["slashArgParam"], "q");
        let frame_url = pg["frameUrl"].as_str().expect("frameUrl");
        assert_eq!(raw_http(ui.addr, "GET", frame_url, &[], None).await.status, 200);
        let mint = raw_http(
            ui.addr,
            "POST",
            "/api/frame",
            &[
                ("content-type", "application/json"),
                ("origin", origin.as_str()),
                ("sec-fetch-site", "same-origin"),
            ],
            Some(&format!(r#"{{"srcUrl":"{frame_url}"}}"#)),
        )
        .await;
        assert_eq!(mint.status, 201, "{name} frame mint: {}", mint.body());
    }

    let inproc = find("local-board");
    assert_eq!(inproc["trust"], "first-party", "{inproc}");
    assert!(inproc["entryUrl"].as_str().is_some_and(|u| u.ends_with("/ui/dist/index.js")));
    assert_eq!(inproc["blocks"][0]["kind"], "local_board.page");
    assert_eq!(inproc["pages"][0]["id"], "local-board");
    assert_eq!(inproc["pages"][0]["mode"], "module");
    assert_eq!(inproc["pages"][0]["widget"], "local_board.page");
    assert_eq!(inproc["pages"][0]["icon"], "file");

    ui.end().await;
}

/// Hermetic M2b integration test (zero `impromptu_views` crate dependency): verifies dynamic
/// `/?view=v_<slug>` projection, `MAX_PAGES_PER_PLUGIN` cap, `/api/mvp/plugins` + `/` ETag
/// invalidation across promote/soft-close/restore/class-trash/disable, and `TenancyMode::MultiUser`
/// + `DeviceScope::ReadOnly` paired-device isolation.
#[tokio::test]
async fn mvp_plugins_promoted_view_pages_etag_multi_user_and_readonly_isolation() {
    use impromptu_store::{Caller, NodePutReq};
    use impromptu_ui::device_auth::{
        DeviceAuthStore, DeviceScope, PairStartInput, DEFAULT_PAIR_TTL_SECS,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let views_dir = tmp.path().join("builtins").join("views");
    std::fs::create_dir_all(views_dir.join("ui/dist")).expect("mkdir views");
    std::fs::write(
        views_dir.join("plugin.toml"),
        r#"name = "views"
version = "0.1.0"
rpc_version = 1
cmd = ["/bin/sh", "-c", "exec cat"]
handshake = false
[ui]
entry = "ui/dist/index.js"
[[ui.pages]]
id = "views"
title = "Views"
description = "Browse views."
icon = "eye"
nav = "none"
mode = "module"
layout = "pane"
widget = "views.catalog"
slash = "views"
"#,
    )
    .expect("write views manifest");
    std::fs::write(views_dir.join("ui/dist/index.js"), "export function registerWidgets() {}\n")
        .expect("write views entry");

    let empty_user = tmp.path().join("empty_user");
    let auth_dir = tmp.path().join("auth");
    std::fs::create_dir_all(&empty_user).expect("mkdir user");
    std::fs::create_dir_all(&auth_dir).expect("mkdir auth");
    let cfg_path = tmp.path().join("config.toml");
    let mu_toml = r#"[plugins.rbac]
enabled = true
[plugins.rbac.tenancy]
mode = "multi_user"
owners = ["human:owner"]
[plugins.rbac.tenancy.members]
"human:alice" = "member"
"human:bob" = "member"
"#;
    std::fs::write(&cfg_path, mu_toml).expect("write cfg");

    let (ui, _db, store) = Ui::start_seeded(
        "mvp_promoted_views_m2b.db",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![empty_user.clone()];
            cfg.hot_reload = false;
            cfg.auth_token = Some("owner-static-tok".into());
            cfg.device_auth = true;
            cfg.auth_dir = Some(auth_dir.clone());
            cfg.with_builtin_plugin_roots([views_dir.clone()])
                .with_embedded_plugin_assets([impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "workbench",
                    assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                }])
        },
    )
    .await;

    let hello: Value =
        serde_json::from_str(raw_http(ui.addr, "GET", "/api/hello", &[], None).await.body())
            .expect("hello");
    let instance_id = hello["instance_id"].as_str().unwrap().to_string();
    let pair_store = DeviceAuthStore::open(&auth_dir).expect("auth store");
    let mint = |principal: &str, scope: DeviceScope| {
        pair_store
            .start_pairing(PairStartInput {
                principal: principal.into(),
                scope,
                label: Some(format!("{principal}-{scope:?}")),
                ttl_secs: DEFAULT_PAIR_TTL_SECS,
                base_url: None,
                instance_id: instance_id.clone(),
            })
            .expect("pair")
            .qr_code
    };
    let exchange = |code: String| async move {
        let body = json!({ "code": code, "platform": "ios" }).to_string();
        let r = raw_http(
            ui.addr,
            "POST",
            "/api/auth/pair/exchange",
            &[("Content-Type", "application/json")],
            Some(&body),
        )
        .await;
        assert_eq!(r.status, 200, "exchange: {}", r.body());
        let v: Value = serde_json::from_str(r.body()).unwrap();
        format!("Bearer {}", v["access_token"].as_str().unwrap())
    };
    let alice_ro = exchange(mint("human:alice", DeviceScope::ReadOnly)).await;
    let bob_own = exchange(mint("human:bob", DeviceScope::Owner)).await;
    let static_auth = "Bearer owner-static-tok";

    let etag_of = |headers: &str| -> String {
        headers
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case("etag").then(|| v.trim().to_string())
            })
            .unwrap_or_else(|| panic!("missing etag in:\n{headers}"))
    };
    let put = |actor: &str, id: &str, tags: &[&str], body: Value| {
        store
            .node_put(
                &Caller::new(actor),
                NodePutReq {
                    id: Some(id.into()),
                    tags: tags.iter().map(|s| (*s).into()).collect(),
                    body,
                    expected_version: None,
                },
            )
            .expect("node_put");
    };

    // Baseline 200 + 304 for alice on /api/mvp/plugins and /.
    let r0 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro)], None).await;
    assert_eq!(r0.status, 200, "{}", r0.body());
    let e0 = etag_of(&r0.headers);
    let m0: Value = serde_json::from_str(r0.body()).unwrap();
    assert_eq!(collect_page_map(&m0)["views"], vec!["views"]);
    assert_eq!(
        raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e0)], None).await.status,
        304
    );
    let sh0 = raw_http(ui.addr, "GET", "/", &[("Authorization", &alice_ro)], None).await;
    assert_eq!(sh0.status, 200);
    let se0 = etag_of(&sh0.headers);

    let mk_cls = |lifecycle: &str| {
        json!({
            "id": "vc_ops",
            "slug": "ops",
            "title": "Ops",
            "description": "Ops",
            "icon": "eye",
            "origin": "user",
            "paradigm": "imp.markdown@1",
            "class_version": 1,
            "lkg_version": 1,
            "spec": { "title": "Ops", "content": "ok" },
            "spec_sha256": "a".repeat(64),
            "params_schema": {},
            "capabilities": { "capabilities": ["ui.read"] },
            "granted_manifest": { "capabilities": ["ui.read"] },
            "data_ownership": { "shared_reads": [] },
            "supported_surfaces": ["grid", "page"],
            "default_size_slot": "md",
            "ring": "ring3a",
            "trust": "sandboxed",
            "tainted": false,
            "lifecycle": lifecycle,
        })
    };
    let mk_inst = |id: &str, lifecycle: &str, slug: &str, nav: &str, order: u32, scope: Option<&str>| {
        let mut placement = json!({
            "workbench_id": "default",
            "page_slug": slug,
            "page_nav": nav,
            "order": order,
            "size_slot": "md",
            "pinned": false,
        });
        if let Some(sc) = scope {
            placement["workbench_scope"] = json!(sc);
        }
        json!({
            "id": id,
            "class_id": "vc_ops",
            "upgrade_policy": "follow_latest",
            "surface": "page",
            "placement": placement,
            "param_values": {},
            "filter_state": {},
            "lifecycle": lifecycle,
        })
    };

    // Seed promoted pages for alice (personal, primary), bob (personal), shared, and agent.
    let ptags = &["view_instance", "view:surface:page", "status:active"];
    put("human:alice", "vc_ops", &["view_class", "status:active"], mk_cls("active"));
    put("human:alice", "vi_a", ptags, mk_inst("vi_a", "active", "v_alice", "primary", 1, None));
    put("human:bob", "vi_b", ptags, mk_inst("vi_b", "active", "v_bob", "none", 2, None));
    put("human:bob", "vi_sh", ptags, mk_inst("vi_sh", "active", "v_shared", "none", 3, Some("shared")));
    put("agent:bot", "vi_ag", ptags, mk_inst("vi_ag", "active", "v_agent", "none", 4, None));

    // Promote busts both /api/mvp/plugins and / ETags and matches inline #imp-mvp-plugins.
    let r1 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e0)], None).await;
    assert_eq!(r1.status, 200, "stale 304 after promote");
    let e1 = etag_of(&r1.headers);
    assert_ne!(e0, e1);
    let m1: Value = serde_json::from_str(r1.body()).unwrap();
    assert_eq!(collect_page_map(&m1)["views"], vec!["views", "v_alice", "v_shared"]);
    let vp = m1["enabled"].as_array().unwrap().iter().find(|e| e["name"] == "views").unwrap();
    let pa = vp["pages"].as_array().unwrap().iter().find(|p| p["id"] == "v_alice").unwrap();
    assert_eq!(pa["nav"], json!("primary"));
    assert_eq!(pa["widget"], json!("views.page"));
    assert_eq!(pa["paramDefaults"]["view_id"], json!("vi_a"));
    assert_eq!(pa["slash"], json!("v_alice"));
    assert_eq!(pa["omnibox"], json!(true));
    assert_eq!(
        raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e1)], None).await.status,
        304
    );
    let sh1 = raw_http(ui.addr, "GET", "/", &[("Authorization", &alice_ro), ("If-None-Match", &se0)], None).await;
    assert_eq!(sh1.status, 200, "stale shell 304 after promote");
    assert_eq!(extract_inline_mvp_plugins(sh1.body())["enabled"], m1["enabled"]);

    // Bob attempting to spoof x-impromptu-principal: human:alice fails closed (403), and Bob's
    // own request never 304s on alice's ETag or sees v_alice.
    let rb = raw_http(
        ui.addr,
        "GET",
        "/api/mvp/plugins",
        &[("Authorization", &bob_own), ("x-impromptu-principal", "human:alice"), ("If-None-Match", &e1)],
        None,
    )
    .await;
    assert_eq!(rb.status, 403, "spoofed device principal must fail closed: {}", rb.body());
    let rb_clean = raw_http(
        ui.addr,
        "GET",
        "/api/mvp/plugins",
        &[("Authorization", &bob_own), ("If-None-Match", &e1)],
        None,
    )
    .await;
    assert_eq!(rb_clean.status, 200, "cross-viewer ETag must not 304");
    let mb_clean: Value = serde_json::from_str(rb_clean.body()).unwrap();
    assert_eq!(collect_page_map(&mb_clean)["views"], vec!["views", "v_bob", "v_shared"]);

    // Anonymous static bearer in multi_user leaks zero promoted pages and gets 403 on /api/views + /api/ui/construct.
    let ra = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", static_auth)], None).await;
    assert_eq!(ra.status, 200);
    let ma: Value = serde_json::from_str(ra.body()).unwrap();
    assert_eq!(collect_page_map(&ma)["views"], vec!["views"]);
    assert_eq!(raw_http(ui.addr, "GET", "/api/views/instances", &[("Authorization", static_auth)], None).await.status, 403);
    let construct_body = json!({ "session_id": "s-ro", "stage": "shell", "title": "No" }).to_string();
    assert_eq!(
        raw_http(ui.addr, "POST", "/api/ui/construct", &[("Authorization", static_auth), ("Content-Type", "application/json")], Some(&construct_body)).await.status,
        403
    );

    // DeviceScope::ReadOnly cannot mutate views or call POST /api/ui/construct (even non-live stage).
    let move_body = json!({ "surface": "grid" }).to_string();
    assert_eq!(
        raw_http(ui.addr, "POST", "/api/views/instances/vi_a/move", &[("Authorization", &alice_ro), ("Content-Type", "application/json")], Some(&move_body)).await.status,
        403
    );
    assert_eq!(
        raw_http(ui.addr, "POST", "/api/views/instances/vi_a/move", &[("Authorization", &alice_ro), ("x-impromptu-principal", "human:owner"), ("Content-Type", "application/json")], Some(&move_body)).await.status,
        403
    );
    assert_eq!(
        raw_http(ui.addr, "POST", "/api/ui/construct", &[("Authorization", &alice_ro), ("Content-Type", "application/json")], Some(&construct_body)).await.status,
        403
    );
    // Bob cannot render or move alice's or agent's personal instance in multi_user.
    let bob_ren = raw_http(ui.addr, "GET", "/api/views/render?instance_id=vi_a", &[("Authorization", &bob_own)], None).await;
    assert_eq!(bob_ren.status, 403, "bob render vi_a: {}", bob_ren.body());
    let bob_mv_a = raw_http(ui.addr, "POST", "/api/views/instances/vi_a/move", &[("Authorization", &bob_own), ("Content-Type", "application/json")], Some(&move_body)).await;
    assert_eq!(bob_mv_a.status, 403, "bob move vi_a: {}", bob_mv_a.body());
    let bob_mv_ag = raw_http(ui.addr, "POST", "/api/views/instances/vi_ag/move", &[("Authorization", &bob_own), ("Content-Type", "application/json")], Some(&move_body)).await;
    assert_eq!(bob_mv_ag.status, 403, "bob move vi_ag: {}", bob_mv_ag.body());

    // Soft-close -> ETag flips & v_alice disappears; restore -> ETag flips & returns.
    put("human:alice", "vi_a", &["view_instance", "view:surface:page", "status:soft_closed"], mk_inst("vi_a", "soft_closed", "v_alice", "primary", 1, None));
    let r2 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e1)], None).await;
    assert_eq!(r2.status, 200, "stale 304 after soft-close");
    let e2 = etag_of(&r2.headers);
    assert_eq!(collect_page_map(&serde_json::from_str(r2.body()).unwrap())["views"], vec!["views", "v_shared"]);

    put("human:alice", "vi_a", ptags, mk_inst("vi_a", "active", "v_alice", "primary", 1, None));
    let r3 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e2)], None).await;
    assert_eq!(r3.status, 200, "stale 304 after restore");
    let e3 = etag_of(&r3.headers);
    assert_eq!(collect_page_map(&serde_json::from_str(r3.body()).unwrap())["views"], vec!["views", "v_alice", "v_shared"]);

    // Exceeding MAX_PAGES_PER_PLUGIN (8) caps cleanly at 8 total pages (1 static + 7 promoted).
    for i in 0..8 {
        let id = format!("vi_x{i}");
        let slug = format!("v_extra{i}");
        put("human:alice", &id, ptags, mk_inst(&id, "active", &slug, "none", 10 + i, None));
    }
    let r4 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e3)], None).await;
    assert_eq!(r4.status, 200);
    let e4 = etag_of(&r4.headers);
    assert_eq!(collect_page_map(&serde_json::from_str(r4.body()).unwrap())["views"].len(), 8);

    // Trashing the backing class drops every promoted page and invalidates ETag.
    put("human:alice", "vc_ops", &["view_class", "status:trashed"], mk_cls("trashed"));
    let r5 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e4)], None).await;
    assert_eq!(r5.status, 200, "stale 304 after class trash");
    let e5 = etag_of(&r5.headers);
    assert_eq!(collect_page_map(&serde_json::from_str(r5.body()).unwrap())["views"], vec!["views"]);

    // Re-activating class then disabling plugins/views removes views and all v_<slug> routes.
    put("human:alice", "vc_ops", &["view_class", "status:active"], mk_cls("active"));
    std::fs::write(&cfg_path, format!("{mu_toml}\n[plugins.views]\nenabled = false\n")).expect("disable views");
    let r6 = raw_http(ui.addr, "GET", "/api/mvp/plugins", &[("Authorization", &alice_ro), ("If-None-Match", &e5)], None).await;
    assert_eq!(r6.status, 200, "stale 304 after disable");
    let m6: Value = serde_json::from_str(r6.body()).unwrap();
    assert!(!collect_page_map(&m6).contains_key("views"));
    assert_eq!(raw_http(ui.addr, "GET", "/api/views/classes", &[("Authorization", &alice_ro)], None).await.status, 404);

    ui.end().await;
}

#[tokio::test]
async fn mvp_pages_aux_views_first_party_ring_gates_taint_clamping_and_disable() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let empty_builtins = tmp.path().join("empty_builtins");
    let user_plugins = tmp.path().join("user_plugins");
    let repo_plugins = tmp.path().join("workspace/.impromptu/plugins");
    std::fs::create_dir_all(&empty_builtins).expect("mkdir");
    std::fs::create_dir_all(&user_plugins).expect("mkdir");
    std::fs::create_dir_all(&repo_plugins).expect("mkdir");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").expect("write empty cfg");

    // Ring 2 OOP plugin with frame page, valid `assets/` ViewSpec (tainted + write cap),
    // invalid ViewSpec (dropped), module page/aux (stripped), and paired block with write cap.
    let r2 = user_plugins.join("aux-oop");
    std::fs::create_dir_all(r2.join("ui/dist")).expect("mkdir");
    std::fs::create_dir_all(r2.join("assets")).expect("mkdir");
    std::fs::write(
        r2.join("plugin.toml"),
        r#"name = "aux-oop"
version = "0.1.0"
rpc_version = 1
description = "OOP aux views test"
cmd = ["true"]

[capabilities]
allow = ["widgets"]

[ui]
entry = "ui/dist/index.js"

[[ui.blocks]]
kind = "aux_oop.board"
title = "Aux Board"

[ui.blocks.capabilities]
capabilities = ["ui.read", "ui.navigate", "state.read:notes", "state.write:notes", "plugin.action:aux_oop"]
reads = ["notes"]
writes = ["notes"]

[[ui.blocks.representations]]
paradigm = "imp.frame@1"
min_version = 1
max_version = 1
display_modes = ["pane"]
offline = "online_only"
entry = "ui/dist/board.js"

[[ui.pages]]
id = "auxmod"
title = "Blocked Mod"
icon = "file-text"
widget = "aux_oop.board"

[[ui.pages.aux_views]]
id = "leak"
contexts = ["hover"]
paradigm = "imp.module@1"
block = "aux_oop.board"

[[ui.pages]]
id = "auxboard"
title = "Aux Board"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/board.js"

[[ui.pages.aux_views]]
id = "peek"
title = "Board Peek"
contexts = ["hover", "glance"]
paradigm = "imp.view@1"
block = "aux_oop.board"
spec_ref = "assets/peek.view.json"
max_rows = 4

[[ui.pages.aux_views]]
id = "broken"
contexts = ["inline"]
paradigm = "imp.view@1"
spec_ref = "ui/broken.view.json"
"#,
    )
    .expect("write r2 toml");
    std::fs::write(r2.join("ui/dist/index.js"), "export {};\n").expect("write idx");
    std::fs::write(r2.join("ui/dist/board.js"), "export const ok = true;\n").expect("write board");
    std::fs::write(
        r2.join("assets/peek.view.json"),
        r#"{
  "v": 1,
  "id": "aux-oop-peek",
  "title": "Board Peek",
  "layout": "stack",
  "tainted": true,
  "capabilities": ["ui.read", "state.read:notes", "state.read:*", "state.write:notes"],
  "atoms": [
    { "kind": "text", "id": "open", "variant": "body", "title": "Open notes", "template": "Open notes: —" }
  ]
}"#,
    )
    .expect("write peek json");
    std::fs::write(r2.join("ui/broken.view.json"), "{ not json").expect("write broken json");

    // Ring 2 untainted frame page with no paired block (must NOT leak ui.navigate into aux caps).
    let r2_plain = user_plugins.join("aux-plain");
    std::fs::create_dir_all(r2_plain.join("ui/dist")).expect("mkdir");
    std::fs::write(
        r2_plain.join("plugin.toml"),
        r#"name = "aux-plain"
version = "0.1.0"
rpc_version = 1
description = "Plain OOP aux"
cmd = ["true"]

[capabilities]
allow = ["widgets"]

[ui]
[[ui.pages]]
id = "plainboard"
title = "Plain"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/plain.js"

[[ui.pages.aux_views]]
id = "docpeek"
contexts = ["inline"]
paradigm = "imp.doc@1"
spec_ref = "ui/peek.doc.json"
"#,
    )
    .expect("write plain toml");
    std::fs::write(r2_plain.join("ui/dist/plain.js"), "export const ok = true;\n").expect("write plain js");
    std::fs::write(
        r2_plain.join("ui/peek.doc.json"),
        r#"{
  "schemaVersion": 1,
  "id": "plain-doc",
  "title": "Plain Doc",
  "capabilities": { "capabilities": ["ui.read"] },
  "root": { "id": "r", "tag": "imp-stack", "children": [
    { "id": "row1", "tag": "imp-row", "props": { "title": "Status", "subtitle": "Ready" } }
  ] }
}"#,
    )
    .expect("write plain doc");

    // Ring 3b repo-local plugin: frame page + aux_views stay stripped even when widgets granted.
    let r3b = repo_plugins.join("aux-r3b");
    std::fs::create_dir_all(r3b.join("ui/dist")).expect("mkdir");
    std::fs::write(
        r3b.join("plugin.toml"),
        r#"name = "aux-r3b"
version = "0.1.0"
rpc_version = 1
description = "Repo-local aux"
cmd = ["true"]

[capabilities]
allow = ["widgets"]

[ui]
[[ui.pages]]
id = "repoboard"
title = "Repo"
icon = "file-text"
mode = "frame"
frame_entry = "ui/dist/repo.js"

[[ui.pages.aux_views]]
id = "peek"
contexts = ["hover"]
spec_ref = "ui/peek.view.json"
"#,
    )
    .expect("write r3b toml");
    std::fs::write(r3b.join("ui/dist/repo.js"), "export {};\n").expect("write r3b js");
    std::fs::write(
        r3b.join("ui/peek.view.json"),
        r#"{"v":1,"id":"r3b","title":"Repo","layout":"stack","capabilities":["ui.read"],"atoms":[]}"#,
    )
    .expect("write r3b json");

    let packs = first_party_embedded_packs();
    let views_dir = empty_builtins.join("views");
    std::fs::create_dir_all(views_dir.join("ui/dist")).expect("mkdir views");
    let views_toml = std::fs::read_to_string(plugins_root_dir().join("views").join("plugin.toml"))
        .expect("read views/plugin.toml");
    let views_script = views_dir.join("plugin.sh");
    std::fs::write(
        &views_script,
        r#"#!/usr/bin/env sh
set -eu
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"views","version":"0.1.0"}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      exit 0
      ;;
    *'"method":"config/reload"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
    *'"method":"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"text":"{\"classes\":[],\"truncated\":false}"}}\n' "$id"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"classes":[],"truncated":false}}\n' "$id"
      ;;
  esac
done
"#,
    )
    .expect("write views stub");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&views_script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod views stub");
    }
    let views_cmd_line = format!("cmd = [\"/bin/sh\", {:?}]", views_script.to_string_lossy());
    let views_stub_toml: String = views_toml
        .lines()
        .filter(|line| !line.starts_with("distribution = "))
        .map(|line| if line.starts_with("cmd = [") { views_cmd_line.as_str() } else { line })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(views_dir.join("plugin.toml"), views_stub_toml).expect("write views toml");
    std::fs::copy(
        plugins_root_dir().join("views").join("ui").join("summary.view.json"),
        views_dir.join("ui").join("summary.view.json"),
    )
    .expect("copy views summary.view.json");
    std::fs::write(views_dir.join("ui/dist/index.js"), "export function registerWidgets() {}\n")
        .expect("write views js");
    let (ui, _, _) = Ui::start_seeded(
        "mvp_pages_aux_views_gates",
        |_, _| {},
        |mut cfg| {
            cfg.config_path = Some(cfg_path.clone());
            cfg.plugin_roots = vec![r2.clone(), r2_plain.clone(), r3b.clone()];
            cfg.hot_reload = false;
            cfg.with_builtin_plugin_roots([views_dir.clone()])
                .with_embedded_plugin_assets(packs.clone())
        },
    )
    .await;

    // 1. All 7 1P views publish read-only auxViews; ungranted Ring 2/3 plugins are absent.
    let snap0 = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    let find_page = |m: &Value, plugin: &str, pid: &str| -> Option<Value> {
        m["enabled"]
            .as_array()?
            .iter()
            .find(|e| e["name"] == plugin)?
            .get("pages")?
            .as_array()?
            .iter()
            .find(|p| p["id"] == pid)
            .cloned()
    };
    for (plug, pid, aid, pdm) in [
        ("swarm", "chat", "pulse", "imp.module@1"),
        ("tasks", "tasks", "pulse", "imp.module@1"),
        ("flywheel", "flywheel", "glance", "imp.view@1"),
        ("swarm", "agents", "roster", "imp.module@1"),
        ("views", "views", "summary", "imp.view@1"),
        ("models", "quota", "caps", "imp.module@1"),
        ("workbench", "settings", "summary", "imp.module@1"),
    ] {
        let pg = find_page(&snap0, plug, pid).unwrap_or_else(|| panic!("missing {plug}.{pid}"));
        let aux = pg["auxViews"].as_array().unwrap_or_else(|| panic!("missing auxViews on {plug}.{pid}"));
        assert_eq!(aux.len(), 1, "{plug}.{pid}");
        assert_eq!(aux[0]["id"], aid);
        assert_eq!(aux[0]["paradigm"], pdm);
        assert_eq!(aux[0]["contexts"], serde_json::json!(["hover", "glance", "inline"]));
        assert_eq!(aux[0]["maxRows"], 5);
        for c in aux[0]["capabilities"].as_array().unwrap() {
            let s = c.as_str().unwrap();
            assert!(
                s == "ui.read" || s == "state.read" || s.starts_with("state.read:"),
                "{plug}.{pid} non-read-only aux cap: {s}"
            );
        }
    }
    let fw_spec_url = find_page(&snap0, "flywheel", "flywheel").unwrap()["auxViews"][0]["specUrl"]
        .as_str()
        .expect("flywheel specUrl")
        .to_string();
    assert!(fw_spec_url.ends_with("/ui/glance.view.json"), "{fw_spec_url}");
    assert_eq!(raw_http(ui.addr, "GET", &fw_spec_url, &[], None).await.status, 200);
    assert!(find_page(&snap0, "workbench", "drafts").unwrap().get("auxViews").is_none());
    assert!(find_page(&snap0, "aux-oop", "auxboard").is_none(), "ungranted Ring 2 omitted");
    assert!(find_page(&snap0, "aux-plain", "plainboard").is_none(), "ungranted Ring 2 omitted");
    assert!(find_page(&snap0, "aux-r3b", "repoboard").is_none(), "ungranted Ring 3b omitted");

    // 2. Grant Capability::Widgets: assets/ spec binds & serves, tainted caps clamp read-only,
    //    broken spec & imp.module@1 & Ring 3b stay stripped, plain imp.doc@1 has only ui.read.
    std::fs::write(
        &cfg_path,
        "[plugins.views]\nenabled = true\nallow = [\"tools\"]\n[plugins.aux-oop]\nallow = [\"widgets\"]\n[plugins.aux-plain]\nallow = [\"widgets\"]\n[plugins.aux-r3b]\nallow = [\"widgets\"]\n",
    )
    .expect("grant widgets");
    let snap1 = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    assert!(find_page(&snap1, "aux-oop", "auxmod").is_none(), "Ring 2 imp.module@1 stripped");
    assert!(find_page(&snap1, "aux-r3b", "repoboard").is_none(), "Ring 3b stripped");
    let oop_pg = find_page(&snap1, "aux-oop", "auxboard").expect("auxboard");
    let oop_aux = oop_pg["auxViews"].as_array().expect("auxboard auxViews");
    assert_eq!(oop_aux.len(), 1, "broken inline aux dropped, valid peek kept: {oop_aux:?}");
    assert_eq!(oop_aux[0]["id"], "peek");
    assert_eq!(oop_aux[0]["tainted"], true);
    assert_eq!(oop_aux[0]["maxRows"], 4);
    assert_eq!(oop_aux[0]["capabilities"], serde_json::json!(["state.read:notes", "ui.read"]));
    let peek_url = oop_aux[0]["specUrl"].as_str().expect("peek specUrl");
    assert_eq!(raw_http(ui.addr, "GET", peek_url, &[], None).await.status, 200);

    let plain_pg = find_page(&snap1, "aux-plain", "plainboard").expect("plainboard");
    let plain_aux = plain_pg["auxViews"].as_array().expect("plainboard auxViews");
    assert_eq!(plain_aux.len(), 1, "{plain_aux:?}");
    assert_eq!(plain_aux[0]["paradigm"], "imp.doc@1");
    assert_eq!(plain_aux[0]["capabilities"], serde_json::json!(["ui.read"]));

    // 3. /api/views/classes projects aux_views with matching read-only clamping.
    let vc_resp = raw_http(ui.addr, "GET", "/api/views/classes?limit=200", &[], None).await;
    assert_eq!(vc_resp.status, 200, "{}", vc_resp.body());
    let vc_json: Value = serde_json::from_str(vc_resp.body()).unwrap();
    let oop_cls = vc_json["classes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["class"]["id"] == "aux-oop.auxboard")
        .expect("projected aux-oop.auxboard");
    assert_eq!(oop_cls["class"]["page"]["aux_views"][0]["id"], "peek");
    assert_eq!(oop_cls["class"]["page"]["aux_views"][0]["tainted"], true);

    // 4. Disabling flywheel & aux-oop immediately drops their pages, auxViews, and spec asset.
    std::fs::write(
        &cfg_path,
        "[plugins.flywheel]\nenabled = false\n[plugins.aux-oop]\nenabled = false\nallow = [\"widgets\"]\n",
    )
    .expect("disable");
    let snap2 = fetch_mvp_plugins_and_assert_inline_parity(ui.addr).await;
    assert!(find_page(&snap2, "flywheel", "flywheel").is_none());
    assert!(find_page(&snap2, "aux-oop", "auxboard").is_none());
    assert_eq!(raw_http(ui.addr, "GET", &fw_spec_url, &[], None).await.status, 404);
    assert_eq!(raw_http(ui.addr, "GET", peek_url, &[], None).await.status, 404);

    ui.end().await;
}
