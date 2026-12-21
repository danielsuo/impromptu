//! Unit, HTTP path-confinement, and headless Chrome CDP E2E tests for `[[themes]]` OOP plugins
//! and instant runtime theme switching in UI Settings (`TODO.md #18`).

#![allow(dead_code)]

mod common;

use impromptu_core::plugin::{parse_plugin_manifest_str, PluginPolicyConfig};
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
async fn theme_api_discovery_and_confinement() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("theme.db");
    let plugins_dir = tmp.path().join("plugins");
    std::fs::create_dir_all(&plugins_dir).unwrap();
    write_theme_plugin(&plugins_dir, "demo_theme", "solar-moss", "rgb(241, 248, 232)");

    // Symlink escape attempt outside plugin root must be rejected cleanly.
    let outside_css = tmp.path().join("outside.css");
    std::fs::write(&outside_css, ":root { --imp-bg: red; }").unwrap();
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
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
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

    srv.shutdown().await;
}

#[tokio::test]
async fn tokens_css_purity_and_accent_derivation() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("purity.db");
    let mut cfg = ServerConfig::new(&db_path);
    cfg.bind = "127.0.0.1:0".into();
    cfg.hot_reload = false;
    impromptu_ui::register_ui_assets!(impromptu_ui_assets);
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let (ver_code, ver_body) = http_get(addr, "/api/version").await;
    assert_eq!(ver_code, 200);
    let ver_json: serde_json::Value = serde_json::from_str(&ver_body).unwrap();
    let hash = ver_json["asset_manifest_hash"].as_str().expect("asset_manifest_hash");
    let (shell_code, shell) = http_get(addr, "/").await;
    assert_eq!(shell_code, 200);
    let bundle_url = format!("/assets/{hash}/ui/bundle.css");
    let theme_url = format!("/assets/{hash}/ui/theme.css");
    assert!(
        shell.contains(&bundle_url) || shell.contains(&theme_url),
        "shell must link immutable UI stylesheet ({bundle_url} or {theme_url}): {shell}"
    );
    let (code, css) = http_get(addr, &theme_url).await;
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
            "ui/theme.css must stay modular and free of feature-owned selector `{leaked}`"
        );
    }
    for tok in ["--imp-bg:", "--imp-surface-1:", "--imp-fg:", "--imp-accent:"] {
        assert!(css.contains(tok), "ui/theme.css missing canonical v2 token {tok}");
    }
    let (legacy_code, _) = http_get(addr, "/tokens.css").await;
    assert_eq!(legacy_code, 404, "retired /tokens.css must return 404");
    srv.shutdown().await;
}
