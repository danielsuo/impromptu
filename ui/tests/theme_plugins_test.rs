//! Unit, HTTP path-confinement, and headless Chrome CDP E2E tests for `[[themes]]` OOP plugins
//! and instant runtime theme switching in UI Settings (`TODO.md #18`).

#![allow(dead_code)]

mod common;

use impromptu_host::plugin::{parse_plugin_manifest_str, PluginPolicyConfig};
use impromptu_ui::{start_server, ServerConfig};
use serde_json::Value;
use std::path::Path;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn http_get(addr: std::net::SocketAddr, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.expect("connect ui");
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).await.unwrap();
    let text = String::from_utf8(buf).unwrap();
    let (hdr, body) = text.split_once("\r\n\r\n").expect("http framing");
    let code: u16 = hdr
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (code, body.to_string())
}

fn write_theme_plugin(root: &Path, plugin_name: &str, theme_id: &str, bg_css: &str) {
    let dir = root.join(plugin_name);
    let themes_dir = dir.join("themes");
    std::fs::create_dir_all(&themes_dir).unwrap();
    std::fs::write(
        dir.join("plugin.toml"),
        format!(
            r#"name = "{plugin_name}"
version = "0.1.0"
rpc_version = 1

[capabilities]
allow = ["themes"]

[[themes]]
id = "{theme_id}"
title = "Solar Moss"
description = "Test theme plugin with unmistakable background token."
entry = "themes/{theme_id}.css"
mode = "both"
"#
        ),
    )
    .unwrap();
    std::fs::write(
        themes_dir.join(format!("{theme_id}.css")),
        format!(
            r#"@layer overrides {{
  :root,
  html[data-theme="light"],
  html[data-theme="dark"] {{
    --bg: {bg_css};
    --accent: rgb(18, 148, 92);
    --sd-bg: {bg_css};
    --sd-accent: rgb(18, 148, 92);
  }}
}}
"#
        ),
    )
    .unwrap();
}

#[test]
fn manifest_rejects_theme_path_traversal_and_non_css_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let policy = PluginPolicyConfig { grant_manifest: true, ..Default::default() };

    let escape_toml = r#"
name = "evil_theme"
version = "0.1.0"
rpc_version = 1

[capabilities]
allow = ["themes"]

[[themes]]
id = "escape"
entry = "../secret.css"
"#;
    assert!(
        parse_plugin_manifest_str("evil_theme", tmp.path(), escape_toml, Some(&policy)).is_err(),
        "theme entry escaping plugin root must be rejected"
    );

    let non_css_toml = r#"
name = "js_theme"
version = "0.1.0"
rpc_version = 1

[capabilities]
allow = ["themes"]

[[themes]]
id = "bad_ext"
entry = "themes/evil.js"
"#;
    assert!(
        parse_plugin_manifest_str("js_theme", tmp.path(), non_css_toml, Some(&policy)).is_err(),
        "non-.css theme entry must be rejected"
    );
}

#[tokio::test]
async fn theme_api_discovery_confinement_and_cdp_instant_switch() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("theme.db");
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    write_theme_plugin(&plugins_dir, "demo_theme", "solar-moss", "rgb(241, 248, 232)");

    // Symlink escape attempt outside plugin root must be rejected cleanly.
    let outside_css = tmp.path().join("outside.css");
    std::fs::write(&outside_css, ":root { --bg: red; }").unwrap();
    let evil_dir = plugins_dir.join("evil_symlink");
    std::fs::create_dir_all(evil_dir.join("themes")).unwrap();
    std::fs::write(
        evil_dir.join("plugin.toml"),
        r#"name = "evil_symlink"
version = "0.1.0"
rpc_version = 1

[capabilities]
allow = ["themes"]

[[themes]]
id = "escaped"
entry = "themes/link.css"
"#,
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_css, evil_dir.join("themes/link.css")).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            r#"[store]
path = "{db}"

[ui]
hot_reload = false

[plugins]
paths = ["{pdir}/demo_theme", "{pdir}/evil_symlink"]

[plugins.demo_theme]
enabled = true
grant_manifest = true

[plugins.evil_symlink]
enabled = true
grant_manifest = true
"#,
            db = db_path.display(),
            pdir = plugins_dir.display(),
        ),
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    cfg.config_path = Some(cfg_path.clone());
    cfg.plugin_roots = vec![plugins_dir.clone()];
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    // 1. GET /api/themes lists default + demo_theme:solar-moss (and excludes symlink-escaped theme).
    let (code, body) = http_get(addr, "/api/themes").await;
    assert_eq!(code, 200);
    let data: Value = serde_json::from_str(&body).unwrap();
    let themes = data["themes"].as_array().expect("themes array");
    assert!(themes.iter().any(|t| t["id"] == "default"));
    assert!(themes.iter().any(|t| {
        t["id"] == "demo_theme:solar-moss"
            && t["href"] == "/themes/oop/demo_theme/solar-moss.css"
            && t["title"] == "Solar Moss"
    }));
    assert!(
        !themes.iter().any(|t| t["plugin"] == "evil_symlink"),
        "symlink-escaped theme must not be advertised"
    );

    // 2. GET /themes/oop/demo_theme/solar-moss.css returns CSS; missing .css, traversal & symlink escape fail closed.
    let (css_code, css_body) = http_get(addr, "/themes/oop/demo_theme/solar-moss.css").await;
    assert_eq!(css_code, 200);
    assert!(css_body.contains("rgb(241, 248, 232)"));

    let (no_ext_code, _) = http_get(addr, "/themes/oop/demo_theme/solar-moss").await;
    assert_eq!(no_ext_code, 404, "missing .css suffix must return 404");

    let (esc_code, _) = http_get(addr, "/themes/oop/evil_symlink/escaped.css").await;
    assert!(
        esc_code == 403 || esc_code == 404,
        "symlink escape must return 403 or 404, got {esc_code}"
    );

    let (trav_code, _) = http_get(addr, "/themes/oop/demo_theme/..%2Foutside.css").await;
    assert!(
        trav_code == 400 || trav_code == 403 || trav_code == 404,
        "path traversal must be rejected, got {trav_code}"
    );

    // 3. Headless Chrome CDP E2E (pure Python stdlib RFC6455 client — zero external Python deps):
    //    open Settings, switch theme live with zero reload, verify computed `--bg` / `--accent` on
    //    host documentElement AND inside a `/widget_frame` iframe, then reset back to default!
    if common::require_chrome_or_skip("theme_api_discovery_confinement_and_cdp_instant_switch") {
        let chrome_bin = common::cdp_chrome_bin()
            .expect("require_chrome_or_skip returned true")
            .display()
            .to_string();
        let url = format!("http://{addr}/");
        let py = r#"
import base64, json, os, socket, struct, subprocess, sys, tempfile, time, urllib.parse, urllib.request

URL = sys.argv[1]
CHROME_BIN = sys.argv[2]

class MiniWs:
    def __init__(self, ws_url):
        u = urllib.parse.urlparse(ws_url)
        self.s = socket.create_connection((u.hostname, u.port), timeout=15)
        key = base64.b64encode(os.urandom(16)).decode()
        path = u.path + (("?" + u.query) if u.query else "")
        req = (
            f"GET {path} HTTP/1.1\r\nHost: {u.hostname}:{u.port}\r\n"
            f"Upgrade: websocket\r\nConnection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        )
        self.s.sendall(req.encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            buf += self.s.recv(4096)
        assert b"101 " in buf.splitlines()[0], f"ws handshake failed: {buf[:120]!r}"
        self.buf = buf.split(b"\r\n\r\n", 1)[1]

    def _read_exact(self, n):
        while len(self.buf) < n:
            chunk = self.s.recv(65536)
            if not chunk:
                raise EOFError("ws eof")
            self.buf += chunk
        out, self.buf = self.buf[:n], self.buf[n:]
        return out

    def send_text(self, text):
        data = text.encode()
        mask = os.urandom(4)
        hdr = bytearray([0x81])
        n = len(data)
        if n < 126:
            hdr.append(0x80 | n)
        elif n < 65536:
            hdr.append(0x80 | 126)
            hdr.extend(struct.pack("!H", n))
        else:
            hdr.append(0x80 | 127)
            hdr.extend(struct.pack("!Q", n))
        hdr.extend(mask)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(data))
        self.s.sendall(bytes(hdr) + masked)

    def recv_text(self):
        while True:
            b1, b2 = self._read_exact(2)
            op = b1 & 0x0F
            n = b2 & 0x7F
            if n == 126:
                n = struct.unpack("!H", self._read_exact(2))[0]
            elif n == 127:
                n = struct.unpack("!Q", self._read_exact(8))[0]
            payload = self._read_exact(n)
            if op == 1:
                return payload.decode()
            elif op == 8:
                raise EOFError("ws close")

    def close(self):
        try:
            self.s.close()
        except Exception:
            pass

tmp_root = os.environ.get("SWARM_TMP_ROOT") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(tmp_root, exist_ok=True)
with tempfile.TemporaryDirectory(dir=tmp_root, ignore_cleanup_errors=True) as udir:
    proc = subprocess.Popen([
        CHROME_BIN, "--headless=new", "--no-sandbox", "--disable-gpu",
        "--remote-debugging-port=0", f"--user-data-dir={udir}", "--window-size=1440,960", URL,
    ], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        targets = None
        for _ in range(80):
            try:
                with open(f"{udir}/DevToolsActivePort") as f:
                    port = f.read().splitlines()[0].strip()
                targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json").read())
                if any(t.get("type") == "page" for t in targets):
                    break
            except Exception:
                pass
            time.sleep(0.1)
        page = next(t for t in targets if t.get("type") == "page")
        ws = MiniWs(page["webSocketDebuggerUrl"])
        try:
            cid = [0]
            def send(method, params=None):
                cid[0] += 1
                rid = cid[0]
                ws.send_text(json.dumps({"id": rid, "method": method, "params": params or {}}))
                while True:
                    msg = json.loads(ws.recv_text())
                    if msg.get("id") == rid:
                        return msg.get("result", {})

            def ev(expr):
                r = send("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                assert "exceptionDetails" not in r, f"JS exception: {r}"
                return r.get("result", {}).get("value")

            for _ in range(120):
                if ev("Boolean(window.IMP?.state?.() && window.IMP?.theme?.setPlugin && document.getElementById('settingsBtn'))"):
                    break
                time.sleep(0.1)

            # Mount a real /widget_frame sandbox iframe so we verify live token propagation!
            ev("""(async () => {
              const f = document.createElement('iframe');
              f.className = 'imp-sandbox-frame';
              f.id = 'theme-e2e-frame';
              f.src = '/widget_frame?theme=light';
              document.body.appendChild(f);
              await new Promise((res) => { f.onload = res; setTimeout(res, 1500); });
            })()""")

            # Open Settings window & wait for Theme selector with demo_theme:solar-moss.
            ev("document.getElementById('settingsBtn')?.click()")
            found = False
            for _ in range(80):
                found = ev("""(() => {
                  const sel = document.querySelector('[data-settings-theme-select="1"]');
                  return Boolean(sel && Array.from(sel.options).some(o => o.value === 'demo_theme:solar-moss'));
                })()""")
                if found:
                    break
                time.sleep(0.1)
            assert found, "Settings theme selector missing demo_theme:solar-moss: " + json.dumps(ev("""(() => {
              const sel = document.querySelector('[data-settings-theme-select="1"]');
              const pane = document.querySelector('#stage [data-pane-kind="settings"]');
              return {
                hasBtn: Boolean(document.getElementById('settingsBtn')),
                hasPane: Boolean(pane),
                hasSel: Boolean(sel),
                opts: sel ? Array.from(sel.options).map(o => o.value) : [],
                paneText: pane ? pane.textContent.slice(0, 200) : ''
              };
            })()"""))

            # Switch theme live with ZERO page reload!
            ev("""(() => {
              const sel = document.querySelector('[data-settings-theme-select="1"]');
              sel.value = 'demo_theme:solar-moss';
              sel.dispatchEvent(new Event('change', { bubbles: true }));
            })()""")

            applied = None
            for _ in range(60):
                applied = ev("""(() => {
                  const hostBg = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim();
                  const hostAccent = getComputedStyle(document.documentElement).getPropertyValue('--accent').trim();
                  const f = document.getElementById('theme-e2e-frame');
                  let frameBg = '';
                  try {
                    frameBg = getComputedStyle(f.contentDocument.documentElement).getPropertyValue('--bg').trim();
                  } catch {}
                  return {
                    plugin: document.documentElement.getAttribute('data-theme-plugin'),
                    hostBg,
                    hostAccent,
                    frameBg,
                  };
                })()""")
                if applied and applied.get("hostBg") == "rgb(241, 248, 232)" and applied.get("frameBg") == "rgb(241, 248, 232)":
                    break
                time.sleep(0.1)

            assert applied["plugin"] == "demo_theme:solar-moss", f"bad plugin attr: {applied}"
            assert applied["hostBg"] == "rgb(241, 248, 232)", f"host --bg did not switch: {applied}"
            assert applied["hostAccent"] == "rgb(18, 148, 92)", f"host --accent did not switch: {applied}"
            assert applied["frameBg"] == "rgb(241, 248, 232)", f"/widget_frame --bg did not sync: {applied}"

            # Switch back to default live -> clears <link id="imp-theme-css"> immediately!
            ev("""(() => {
              const sel = document.querySelector('[data-settings-theme-select="1"]');
              sel.value = 'default';
              sel.dispatchEvent(new Event('change', { bubbles: true }));
            })()""")
            time.sleep(0.15)
            cleared = ev("document.getElementById('imp-theme-css') === null && !document.documentElement.hasAttribute('data-theme-plugin')")
            assert cleared, "resetting to default theme did not clear imp-theme-css"
            # Reject traversal-shaped href in setPlugin (must not inject <link>).
            ev("window.IMP.theme.setPlugin('evil', '/themes/oop/../../etc/passwd.css')")
            assert ev("document.getElementById('imp-theme-css') === null && document.documentElement.getAttribute('data-theme-plugin') === null"), "traversal href was not rejected by setPlugin"

            # Verify stale/removed localStorage theme is cleared back to default on boot reconcile!
            ev("window.__preReloadStaleMarker = 1; localStorage.setItem('imp_theme_plugin', JSON.stringify({id:'removed:ghost',href:'/themes/oop/removed/ghost.css'}))")
            send("Page.reload")
            for _ in range(80):
                if ev("!window.__preReloadStaleMarker && Boolean(window.IMP?.state?.() && window.IMP?.theme?.set && document.getElementById('settingsBtn'))"):
                    break
                time.sleep(0.1)
            stale_cleared = False
            for _ in range(50):
                stale_cleared = ev("!window.__preReloadStaleMarker && document.getElementById('imp-theme-css') === null && !document.documentElement.hasAttribute('data-theme-plugin') && localStorage.getItem('imp_theme_plugin') === null")
                if stale_cleared:
                    break
                time.sleep(0.1)
            assert stale_cleared, "stale removed localStorage theme was not cleared on boot reconcile"

            # Persist [ui].theme = demo_theme:solar-moss via /api/config, clear localStorage, reload,
            # and verify fresh-browser boot applies server-configured theme WITHOUT opening Settings!
            ev("""(async () => {
              const cur = await fetch('/api/config').then(r => r.json());
              const cfg = cur.config || {};
              cfg.ui = Object.assign({}, cfg.ui || {}, { theme: 'demo_theme:solar-moss' });
              await fetch('/api/config', {
                method: 'POST',
                headers: { 'Content-Type': 'application/json' },
                body: JSON.stringify({ config: cfg }),
              });
              localStorage.removeItem('imp_theme_plugin');
              window.__preReloadBootMarker = 1;
            })()""")
            send("Page.reload")
            boot_applied = False
            for _ in range(80):
                boot_applied = ev("""(() => {
                  if (window.__preReloadBootMarker || !window.IMP?.theme?.set) return false;
                  const bg = getComputedStyle(document.documentElement).getPropertyValue('--bg').trim();
                  return document.documentElement.getAttribute('data-theme-plugin') === 'demo_theme:solar-moss' && bg === 'rgb(241, 248, 232)';
                })()""")
                if boot_applied:
                    break
                time.sleep(0.1)
            assert boot_applied, "server [ui].theme did not auto-apply on fresh boot without opening Settings"

            # Verify Phase 1 density + chart token sync into /widget_frame and reload persistence,
            # PLUS P0 regression: density-only widget.init in dark mode with active plugin theme must NOT
            # wipe appliedTokenKeys, clobber env.theme to 'light', or emit spurious imp-widget-theme events.
            ev("""(async () => {
              window.IMP.theme.set('dark');
              if (!document.getElementById('theme-e2e-frame')) {
                const f = document.createElement('iframe');
                f.className = 'imp-sandbox-frame';
                f.id = 'theme-e2e-frame';
                f.src = '/widget_frame?theme=dark';
                document.body.appendChild(f);
                await new Promise((res) => { f.onload = res; setTimeout(res, 1500); });
              }
            })()""")
            dark_ready = False
            for _ in range(40):
                dark_ready = ev("""(() => {
                  const f = document.getElementById('theme-e2e-frame');
                  const d = f?.contentDocument?.documentElement;
                  return Boolean(d && d.getAttribute('data-theme') === 'dark' && d.style.getPropertyValue('--bg').trim());
                })()""")
                if dark_ready:
                    break
                time.sleep(0.05)
            assert dark_ready, "dark plugin tokens did not sync into /widget_frame before widget.init test"

            ev("""(() => {
              const f = document.getElementById('theme-e2e-frame');
              const cw = f.contentWindow;
              cw.__spuriousThemeEvents = 0;
              cw.addEventListener('imp-widget-theme', () => { cw.__spuriousThemeEvents += 1; });
              cw.postMessage({
                type: 'widget.init',
                id: 'w-dark-density-reg',
                density: 'compact',
                moduleJs: 'export function mount(root, env) { const el = document.createElement("div"); el.id = "env-probe"; el.dataset.envTheme = env.theme; el.dataset.envDensity = env.density; root.appendChild(el); }',
              }, '*');
            })()""")
            init_preserved = False
            for _ in range(40):
                init_preserved = ev("""(() => {
                  const f = document.getElementById('theme-e2e-frame');
                  const d = f?.contentDocument?.documentElement;
                  const probe = f?.contentDocument?.getElementById('env-probe');
                  return Boolean(
                    probe &&
                    d?.getAttribute('data-theme') === 'dark' &&
                    d?.getAttribute('data-density') === 'compact' &&
                    d?.style?.getPropertyValue('--bg').trim() &&
                    probe.dataset.envTheme === 'dark' &&
                    probe.dataset.envDensity === 'compact' &&
                    f.contentWindow.__spuriousThemeEvents === 0
                  );
                })()""")
                if init_preserved:
                    break
                time.sleep(0.05)
            assert init_preserved, "density-only widget.init clobbered dark mode / plugin tokens: " + json.dumps(ev("""(() => {
              const f = document.getElementById('theme-e2e-frame');
              const d = f?.contentDocument?.documentElement;
              const probe = f?.contentDocument?.getElementById('env-probe');
              return {
                dataTheme: d?.getAttribute('data-theme'),
                dataDensity: d?.getAttribute('data-density'),
                inlineBg: d?.style?.getPropertyValue('--bg'),
                envTheme: probe?.dataset?.envTheme,
                envDensity: probe?.dataset?.envDensity,
                spuriousEvents: f?.contentWindow?.__spuriousThemeEvents,
              };
            })()"""))

            ev("window.IMP.theme.setDensity('compact')")
            dens_ok = False
            for _ in range(40):
                dens_ok = ev("""(() => {
                  const f = document.getElementById('theme-e2e-frame');
                  const hd = document.documentElement.getAttribute('data-density');
                  const fd = f?.contentDocument?.documentElement?.getAttribute('data-density');
                  const fc1 = f?.contentDocument ? getComputedStyle(f.contentDocument.documentElement).getPropertyValue('--imp-chart-1').trim() : '';
                  const fdens = f?.contentDocument ? getComputedStyle(f.contentDocument.documentElement).getPropertyValue('--imp-density').trim() : '';
                  return hd === 'compact' && fd === 'compact' && Boolean(fc1) && fdens === '0.82';
                })()""")
                if dens_ok:
                    break
                time.sleep(0.05)
            assert dens_ok, "IMP.theme.setDensity('compact') did not sync into /widget_frame: " + json.dumps(ev("""(() => {
              const f = document.getElementById('theme-e2e-frame');
              return {
                hasFrame: Boolean(f),
                hd: document.documentElement.getAttribute('data-density'),
                fd: f?.contentDocument?.documentElement?.getAttribute('data-density'),
                fc1: f?.contentDocument ? getComputedStyle(f.contentDocument.documentElement).getPropertyValue('--imp-chart-1').trim() : '',
                fdens: f?.contentDocument ? getComputedStyle(f.contentDocument.documentElement).getPropertyValue('--imp-density').trim() : '',
              };
            })()"""))

            ev("window.__preReloadDensityMarker = 1")
            send("Page.reload")
            dens_reloaded = False
            for _ in range(80):
                dens_reloaded = ev("!window.__preReloadDensityMarker && document.documentElement.getAttribute('data-density') === 'compact' && window.IMP?.theme?.getDensity?.() === 'compact'")
                if dens_reloaded:
                    break
                time.sleep(0.05)
            assert dens_reloaded, "imp_density=compact did not persist across reload"
            ev("window.IMP.theme.setDensity('default')")
            assert ev("!document.documentElement.hasAttribute('data-density') && localStorage.getItem('imp_density') === null"), "resetting density to default did not clear data-density"

            print("CDP_THEME_E2E_OK", json.dumps(applied))
        finally:
            ws.close()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except Exception:
            proc.kill()
"#;
        let out = tokio::process::Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(&url)
            .arg(&chrome_bin)
            .output()
            .await
            .expect("run chrome cdp theme test");
        assert!(
            out.status.success(),
            "Chrome CDP theme E2E failed:\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("CDP_THEME_E2E_OK"), "missing CDP proof: {stdout}");
        eprintln!("{stdout}");
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn tokens_css_purity_and_accent_derivation() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("purity.db");
    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let (code, css) = http_get(addr, "/tokens.css").await;
    assert_eq!(code, 200);
    for leaked in [
        ".mobs-",
        ".mdet-",
        ".w-usage-",
        ".pg-",
        ".mp-chip",
        ".w-slack-",
        ".w-settings-",
        ".w-fb-",
    ] {
        assert!(
            !css.contains(leaked),
            "tokens.css must stay modular and free of feature-owned selector `{leaked}`"
        );
    }
    for i in 1..=8 {
        assert!(
            css.contains(&format!("--imp-chart-{i}:")),
            "tokens.css missing --imp-chart-{i}"
        );
    }
    for derived_block in [
        "--imp-accent-container:",
        "--imp-on-accent-container:",
        "--imp-state-selected:",
        "--imp-ring-active:",
        "--shadow-pane-active:",
    ] {
        let start = css.find(derived_block).expect(derived_block);
        let end = css[start..].find(';').map(|o| start + o).unwrap_or(css.len());
        assert!(
            css[start..end].contains("var(--accent)"),
            "{derived_block} must derive from var(--accent): {}",
            &css[start..end]
        );
    }
    let (rt_code, widgets_js) = http_get(addr, "/widgets.js").await;
    assert_eq!(rt_code, 200);
    assert!(
        widgets_js.contains("'#f3f5f8'") && widgets_js.contains("'#0c1219'"),
        "tokens_runtime.js in /widgets.js theme-color hexes must match tmux_ui.rs / manifest.webmanifest"
    );
    srv.shutdown().await;
}
