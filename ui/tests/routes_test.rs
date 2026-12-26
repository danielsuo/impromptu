use crate::common::*;
use impromptu_ui::{is_loopback_host, resolve_frontend_dir, ServerConfig, ServerHandle};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

async fn start_wildcard_server(mut cfg: ServerConfig) -> ServerHandle {
    cfg.port = 0;
    let mut last_err = match impromptu_ui::start_server(cfg.clone()).await {
        Ok(srv) => return srv,
        Err(e) if e.contains("Address already in use") => e,
        Err(e) => panic!("start_server({}:0) failed: {e}", cfg.bind),
    };
    // Wildcard 0.0.0.0:0 can hit EADDRINUSE when a shared host saturates
    // ip_local_port_range (32768..=60999) on a non-loopback interface; fall
    // back to an unbound port below the ephemeral range.
    let start = (std::process::id() % 4000) as u16;
    for offset in 0..256u16 {
        cfg.port = 24_000 + (start + offset) % 4000;
        match impromptu_ui::start_server(cfg.clone()).await {
            Ok(srv) => return srv,
            Err(e) if e.contains("Address already in use") => last_err = e,
            Err(e) => panic!("start_server({}:{}) failed: {e}", cfg.bind, cfg.port),
        }
    }
    panic!("start_server({}) exhausted fallback ports: {last_err}", cfg.bind);
}

#[tokio::test]
async fn pwa_shell_security_and_cli() {
    let u = Ui::start_cfg("pwa.db", |c| c).await;
    let png: &[u8] = b"\x89PNG\r\n\x1a\n";
    let routes = [
        ("/", "text/html; charset=utf-8", b"" as &[u8]),
        (
            "/manifest.webmanifest",
            "application/manifest+json; charset=utf-8",
            b"",
        ),
        (
            "/manifest.json",
            "application/manifest+json; charset=utf-8",
            b"",
        ),
        ("/sw.js", "text/javascript; charset=utf-8", b""),
        ("/favicon.svg", "image/svg+xml; charset=utf-8", b"<svg "),
        ("/icon.svg", "image/svg+xml; charset=utf-8", b"<svg "),
        ("/icon-192.png", "image/png", png),
        ("/icon-512.png", "image/png", png),
        ("/icon-512-maskable.png", "image/png", png),
        ("/apple-touch-icon.png", "image/png", png),
        ("/favicon.ico", "image/x-icon", b"\x00\x00\x01\x00"),
    ];
    for (p, ct, magic) in routes {
        let g = u
            .http("GET", p, &[("Origin", "https://app.example")], None)
            .await;
        let h = g.headers.to_ascii_lowercase();
        assert!(
            g.status == 200 && g.bytes.starts_with(magic),
            "{p}: status={}",
            g.status
        );
        assert!(
            h.contains(&format!("content-type: {ct}")),
            "{p}: headers={h}"
        );
        assert!(
            !h.contains("access-control-allow-origin")
                && (p != "/" || h.contains("cache-control: private, max-age=0, must-revalidate"))
                && (!matches!(p, "/manifest.webmanifest" | "/sw.js")
                    || h.contains("cache-control: no-store")),
            "{p}: headers={h}"
        );
        let hd = u.http("HEAD", p, &[], None).await;
        assert!(hd.status == 200 && hd.bytes.is_empty(), "{p}");
        assert_eq!(u.http("POST", p, &[], Some("{}")).await.status, 405, "{p}");
    }
    let root_resp = u.http("GET", "/", &[], None).await;
    assert_eq!(root_resp.status, 200);
    assert!(
        root_resp
            .headers
            .to_ascii_lowercase()
            .contains("content-security-policy:")
            && root_resp.headers.contains("'nonce-"),
        "GET / must send strict per-request nonced CSP: {}",
        root_resp.headers
    );
    let html = root_resp.body().to_string();
    assert!(
        html.trim_end().ends_with("</html>") && html.matches("</html>").count() == 1,
        "canonical / HTML shell must end cleanly with a single </html>"
    );
    check_html(
        &html,
        r#"<!doctype html> ;; <meta name="imp-asset-manifest" ;; <title>Impromptu</title> ;; <script type="importmap" nonce=" ;; data-imp-ui-bundle="1" ;; rel="manifest" href="/manifest.webmanifest" ;; <div id="imp-root" data-imp-shell="mvp"></div> ;; id="imp-mvp-plugins" ;; <script type="module" src=""#,
        r#"window.TMUX_WIDGETS ;; id="hardRefreshBtn" ;; id="storeTabFeed" ;; id="settingsSheet" ;; <span>Impromptu Store</span>"#,
    );
    assert_in_order(
        &html,
        r#"<meta name="imp-asset-manifest" ;; <title>Impromptu</title> ;; <script type="importmap" nonce=" ;; data-imp-ui-bundle="1" ;; rel="manifest" href="/manifest.webmanifest" ;; </head> ;; <div id="imp-root" data-imp-shell="mvp"></div> ;; id="imp-mvp-plugins" ;; <script type="module" src=""#,
    );
    // Single canonical shell: no ?layout=legacy dual-UI fallback; stale ?layout=mvp serves same shell.
    for q in [
        "/?layout=mvp",
        "/?layout=legacy",
        "/?layout=unknown",
        "/?view=guardrails",
        "/index.html",
    ] {
        let qr = u.http("GET", q, &[], None).await;
        assert_eq!(qr.status, 200, "{q}");
        assert!(
            qr.body()
                .contains(r#"<div id="imp-root" data-imp-shell="mvp"></div>"#)
                && !qr.body().contains("window.TMUX_WIDGETS"),
            "{q} must serve canonical Workbench shell without legacy fallback"
        );
    }
    // Canonical `/guardrails` redirects cleanly to `/?view=guardrails` (never carrying `layout=mvp`).
    for (req_path, expected_loc) in [
        ("/guardrails", "/?view=guardrails"),
        ("/guardrails?layout=mvp", "/?view=guardrails"),
        (
            "/guardrails?window=5m&focus=slot%3Aalpha",
            "/?view=guardrails&window=5m&focus=slot%3Aalpha",
        ),
        (
            "/guardrails?layout=mvp&window=5m&focus=slot%3Aalpha",
            "/?view=guardrails&window=5m&focus=slot%3Aalpha",
        ),
    ] {
        let gr = u.http("GET", req_path, &[], None).await;
        assert_eq!(gr.status, 303, "{req_path}");
        assert_eq!(
            find_header(&gr.headers, "location"),
            Some(expected_loc),
            "{req_path}"
        );
        assert!(!expected_loc.contains("layout=mvp"));
    }
    let gr_head = u.http("HEAD", "/guardrails", &[], None).await;
    assert!(gr_head.status == 303 && gr_head.bytes.is_empty());
    assert_eq!(
        find_header(&gr_head.headers, "location"),
        Some("/?view=guardrails")
    );
    assert_eq!(
        u.http("POST", "/guardrails", &[], Some("{}")).await.status,
        405
    );
    // All retired legacy asset, SDK, preset, window, v2, and tmux endpoints return 404.
    for (m, p) in [
        ("GET", "/v2"),
        ("HEAD", "/v2"),
        ("POST", "/v2"),
        ("GET", "/widgets.js"),
        ("GET", "/widgets/store.js"),
        ("GET", "/components.js"),
        ("GET", "/components/badge.js"),
        ("GET", "/components"),
        ("GET", "/tokens.css"),
        ("GET", "/login.css"),
        ("GET", "/sdk/ui.js"),
        ("GET", "/core/store_client.js"),
        ("GET", "/sse_mux_worker.js"),
        ("GET", "/presets/default.tmux"),
        ("GET", "/api/windows"),
        ("POST", "/api/windows/activate"),
        ("POST", "/api/tmux/layout"),
        ("GET", "/tmux/api/state"),
        ("POST", "/tmux/api/cmd"),
        ("GET", "/tmux/api/events"),
        ("POST", "/tmux/api/event"),
    ] {
        let body = if m == "POST" { Some("{}") } else { None };
        let hdrs: &[(&str, &str)] = if m == "POST" {
            &[("content-type", "application/json")]
        } else {
            &[]
        };
        assert_eq!(
            u.http(m, p, hdrs, body).await.status,
            404,
            "{m} {p} must return 404"
        );
    }
    mj(
        &u.req("GET", "/manifest.webmanifest", None, 200).await,
        r##"{"name":"Impromptu","short_name":"Impromptu","start_url":"/","theme_color":"#282c34","background_color":"#282c34"}"##,
    );
    // Cookie-driven SSR parity for / and /manifest.webmanifest (for Chrome WebAPK fetcher & first-paint SSR).
    let ssr_root = u
        .http(
            "GET",
            "/",
            &[("Cookie", "foo=1; imp_theme=terminal.dark.more.d")],
            None,
        )
        .await;
    assert_eq!(ssr_root.status, 200);
    assert_eq!(
        find_header(&ssr_root.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    check_html(
        ssr_root.body(),
        r##"data-theme="terminal" ;; data-scheme="dark" ;; data-contrast="more" ;; <meta name="color-scheme" content="dark"> ;; <meta name="theme-color" content="#050607"> ;; href="/manifest.webmanifest?theme=terminal&scheme=dark&contrast=more""##,
        r#"media="(prefers-color-scheme:"#,
    );
    let ssr_mf = u
        .http(
            "GET",
            "/manifest.webmanifest",
            &[("Cookie", "imp_theme=terminal.dark.more.d")],
            None,
        )
        .await;
    assert_eq!(ssr_mf.status, 200);
    assert!(ssr_mf.headers.to_ascii_lowercase().contains("vary: cookie"));
    let ssr_mf_val: serde_json::Value = serde_json::from_str(ssr_mf.body()).unwrap();
    mj(
        &ssr_mf_val,
        r##"{"theme_color":"#050607","background_color":"#050607"}"##,
    );
    // Malformed / prototype-like cookie safely falls back to default terminal-one-dark #282c34.
    let bad_root = u
        .http(
            "GET",
            "/",
            &[("Cookie", "imp_theme=constructor.dark.normal.d")],
            None,
        )
        .await;
    assert_eq!(bad_root.status, 200);
    check_html(
        bad_root.body(),
        r##"data-theme="terminal-one-dark" ;; data-scheme="dark" ;; <meta name="color-scheme" content="dark"> ;; <meta name="theme-color" content="#282c34">"##,
        r#"data-theme="constructor""#,
    );
    let sw = u.http("GET", "/sw.js", &[], None).await;
    assert!(sw
        .headers
        .to_ascii_lowercase()
        .contains("service-worker-allowed: /"));
    assert!(
        sw.body().contains("imp-sw-v2:")
            && sw.body().contains("imp-sw-v1:")
            && sw.body().contains("createSwController")
            && !sw.body().contains("__IMP_ASSET_MANIFEST_HASH__")
            && !sw.body().contains("__IMP_INSTANCE_ID__")
            && !sw.body().contains("__IMP_BASE_PATH__"),
        "sw.js must serve v2 controller without raw placeholder: {}",
        sw.body()
    );
    u.end().await;

    for h in ["127.0.0.1", "::1", "[::1]", "localhost"] {
        assert!(is_loopback_host(h));
    }
    let (_tmp, db, _s) = open_store("bind.db");
    for bad in ["0.0.0.0", "192.168.1.10", "::", "example.com"] {
        assert!(!is_loopback_host(bad));
        let mut cfg = ServerConfig::new(&db);
        cfg.bind = bad.into();
        cfg.port = 0;
        assert!(start_server(cfg).await.is_err());
    }

    let (_t, db2, _) = open_store("rem.db");
    let mut rcfg_missing = ServerConfig::new(&db2);
    rcfg_missing.bind = "0.0.0.0".into();
    rcfg_missing.port = 0;
    rcfg_missing.allow_remote = true;
    assert!(start_server(rcfg_missing)
        .await
        .err()
        .is_some_and(|e| e.contains("without an auth token")));

    let mut rcfg = ServerConfig::new(&db2);
    rcfg.bind = "0.0.0.0".into();
    rcfg.port = 0;
    rcfg.allow_remote = true;
    rcfg.auth_token = Some("rem-secret-tok".into());
    rcfg.trusted_proxies = vec!["127.0.0.1/32".parse().unwrap()];
    let srv = start_wildcard_server(rcfg).await;
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), srv.addr().port());
    let hr = [
        ("Host", "remote.example"),
        ("Origin", "https://remote.example"),
        ("Authorization", "Bearer rem-secret-tok"),
    ];
    let hf = [
        ("Host", "127.0.0.1:7700"),
        ("X-Forwarded-Host", "remote.example"),
        ("Origin", "https://remote.example"),
        ("Authorization", "Bearer rem-secret-tok"),
    ];
    let he = [
        ("Host", "remote.example"),
        ("Origin", "http://evil.example"),
        ("Cookie", "imp_ui_auth=rem-secret-tok"),
    ];
    let he_bearer_and_cookie = [
        ("Host", "remote.example"),
        ("Origin", "http://evil.example"),
        ("Authorization", "Bearer rem-secret-tok"),
        ("Cookie", "imp_ui_auth=rem-secret-tok"),
    ];
    let he_remote_localhost = [
        ("Host", "remote.example"),
        ("Origin", "https://localhost"),
        ("Cookie", "imp_ui_auth=rem-secret-tok"),
    ];
    let unauth_login = raw_http(addr, "GET", "/", &[("Host", "remote.example")], None).await;
    assert_eq!(unauth_login.status, 401);
    let login_body = unauth_login.body();
    assert!(
        login_body.contains("id=\"imp-tokens-css\"")
            && login_body.contains("--imp-bg:")
            && login_body.contains("color-scheme: light dark")
            && login_body.contains("localStorage.getItem('imp:theme')")
            && !login_body.contains("localStorage.getItem('imp_theme')")
            && !login_body.contains("/tokens.css")
            && !login_body.contains("/login.css"),
        "login gate must self-style with inlined v2 theme tokens and no legacy CSS: {login_body}"
    );
    // Every `var(--imp-*)` referenced by LOGIN_HTML styles must exist in `ui/dist/theme.css`.
    let theme_css = include_str!("../dist/theme.css");
    let custom_styles = login_body
        .split("<style>")
        .nth(1)
        .and_then(|s| s.split("</style>").next())
        .expect("inline login <style>");
    let mut rest = custom_styles;
    while let Some(idx) = rest.find("var(--imp-") {
        let after = &rest[idx + 4..];
        let end = after
            .find([',', ')'])
            .expect("var(--imp-...) terminator");
        let token = &after[..end];
        assert!(
            theme_css.contains(&format!("{token}:")),
            "LOGIN_HTML references undefined theme token {token}"
        );
        rest = &after[end..];
    }
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/node",
            &hr,
            Some(r#"{"id":"n1","kind":"note","body":{"text":"hi"}}"#)
        )
        .await
        .status,
        201
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/steer",
            &hf,
            Some(r#"{"target":"lead","message":"fwd","task_id":"n1"}"#)
        )
        .await
        .status,
        200
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/node",
            &he,
            Some(r#"{"kind":"note","body":{"text":"no"}}"#)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/node",
            &he_bearer_and_cookie,
            Some(r#"{"kind":"note","body":{"text":"no"}}"#)
        )
        .await
        .status,
        403
    );
    assert_eq!(
        raw_http(
            addr,
            "POST",
            "/api/node",
            &he_remote_localhost,
            Some(r#"{"kind":"note","body":{"text":"no"}}"#)
        )
        .await
        .status,
        403
    );
    srv.shutdown().await;

    // Explicit allow_unauthenticated + allow_remote permits non-loopback bind without auth_token
    // while keeping same-origin CSRF checks intact and rejecting conflicting auth_token.
    let mut conflict = ServerConfig::new(&db2);
    conflict.bind = "0.0.0.0".into();
    conflict.port = 0;
    conflict.allow_remote = true;
    conflict.allow_unauthenticated = true;
    conflict.auth_token = Some("tok".into());
    assert!(start_server(conflict)
        .await
        .err()
        .is_some_and(|e| e.contains("conflicting auth_token")));

    let mut no_auth_cfg = ServerConfig::new(&db2);
    no_auth_cfg.bind = "0.0.0.0".into();
    no_auth_cfg.port = 0;
    no_auth_cfg.allow_remote = true;
    no_auth_cfg.allow_unauthenticated = true;
    let no_auth_srv = start_wildcard_server(no_auth_cfg).await;
    let na_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), no_auth_srv.addr().port());
    assert_eq!(
        raw_http(
            na_addr,
            "GET",
            "/",
            &[("Host", "devbox.example:7700")],
            None
        )
        .await
        .status,
        200
    );
    assert_eq!(
        raw_http(
            na_addr,
            "POST",
            "/api/node",
            &[
                ("Host", "devbox.example:7700"),
                ("Origin", "http://devbox.example:7700")
            ],
            Some(r#"{"id":"n2","kind":"note","body":{"text":"same-origin"}}"#),
        )
        .await
        .status,
        201
    );
    assert_eq!(
        raw_http(
            na_addr,
            "POST",
            "/api/node",
            &[
                ("Host", "devbox.example:7700"),
                ("Origin", "http://evil.example")
            ],
            Some(r#"{"kind":"note","body":{"text":"csrf"}}"#),
        )
        .await
        .status,
        403
    );
    no_auth_srv.shutdown().await;
}

#[tokio::test]
async fn skills_content_override_and_hot_reload() {
    let u = Ui::start_cfg("skills.db", with_tape_plugin).await;
    let dir = u._tmp.path();
    let ws = |d: &str, b: &str| {
        let p = dir.join(d).join("SKILL.md");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b).unwrap();
        p.display().to_string()
    };
    let normal_md = "---\nname: my skill\ndescription: Read docs\n---\n# My Skill\n";
    let huge_md = format!("# Huge\n{}", "é".repeat(1024 * 140));
    let (p_ok, p_huge, p_tr, p_remote) = (
        ws("my_skill", normal_md),
        ws("huge_skill", &huge_md),
        ws("trace_skill", "# Trace\n"),
        ws("remote_skill", "# Remote\n"),
    );
    let p_miss = dir.join("missing/SKILL.md").display().to_string();
    let entries = vec![
        impromptu_skills::SkillEntry {
            name: "my skill".into(),
            description: "Read docs".into(),
            source: p_ok.clone(),
            path: Some(p_ok.clone()),
            enabled: true,
            model_invocable: true,
            user_invocable: true,
        },
        impromptu_skills::SkillEntry {
            name: "huge-skill".into(),
            description: "Large".into(),
            source: p_huge.clone(),
            path: Some(p_huge.clone()),
            enabled: true,
            model_invocable: false,
            user_invocable: true,
        },
        impromptu_skills::SkillEntry {
            name: "inline-skill".into(),
            description: "Inline".into(),
            source: "inline".into(),
            path: None,
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        },
        impromptu_skills::SkillEntry {
            name: "override-skill".into(),
            description: "Ov".into(),
            source: "override".into(),
            path: None,
            enabled: false,
            model_invocable: true,
            user_invocable: false,
        },
        impromptu_skills::SkillEntry {
            name: "missing-file-skill".into(),
            description: "Miss".into(),
            source: p_miss.clone(),
            path: Some(p_miss.clone()),
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        },
        impromptu_skills::SkillEntry {
            name: "remote-content-skill".into(),
            description: "Remote".into(),
            source: p_remote.clone(),
            path: Some(p_remote.clone()),
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        },
    ];
    upsert_agent(
        &u.store,
        "worker3",
        "worker",
        None,
        Some(json!({"model": "fast/m"})),
        None,
    );
    let sk_state = impromptu_skills::SkillsState {
        loaded_count: 5,
        invocable: vec!["my skill".into()],
        available: entries,
        ..Default::default()
    };
    impromptu_skills::sync_skills_state_to_store(
        &u.store,
        &impromptu_store::Caller::new("worker3"),
        "worker3",
        Some("worker"),
        &sk_state,
    )
    .unwrap();
    std::fs::remove_file(&p_remote).unwrap();
    {
        let tdb =
            impromptu_tape::TraceDb::open(impromptu_tape::traces_db_path_for_store(&u.db)).unwrap();
        upsert_agent(&u.store, "worker-trace", "worker", None, None, None);
        let te = json!({"plugin_state": {"skills": {"available": [skill_entry("trace-skill", "T", &p_tr, true, true, false)]}}});
        tdb.append("worker-trace", 1, 0, "turn.start", te).unwrap();
    }

    let st_json = u.req("GET", "/api/state", None, 200).await;
    assert!(st_json["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "my skill"));
    assert!(st_json["role_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["role"] == "worker"));
    assert!(st_json["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["agent"] == "worker3"));

    let ok = u
        .req(
            "GET",
            "/api/skill_content?agent=worker3&name=my%20skill&path=%2Fetc%2Fpasswd",
            None,
            200,
        )
        .await;
    assert_match(
        &ok,
        json!({"ok": true, "agent": "worker3", "source": p_ok, "truncated": false, "content": normal_md}),
    );
    let huge = u
        .req(
            "GET",
            "/api/skill_content?agent=worker3&name=huge-skill",
            None,
            200,
        )
        .await;
    assert!(
        huge["truncated"] == true
            && huge["content"].as_str().unwrap().len() <= impromptu_ui::MAX_SKILL_CONTENT_BYTES
    );
    let tr_v = u
        .req(
            "GET",
            "/api/skill_content?agent=worker-trace&name=trace-skill",
            None,
            200,
        )
        .await;
    assert_eq!(tr_v["content"], "# Trace\n");
    let rm_v = u
        .req(
            "GET",
            "/api/skill_content?agent=worker3&name=remote-content-skill",
            None,
            200,
        )
        .await;
    assert_eq!(rm_v["content"], "# Remote\n");
    u.chk("GET /api/skill_content?agent=worker3&name=nope -> 404 ;; GET /api/skill_content?agent=ghost&name=my%20skill -> 404 ;; GET /api/skill_content?agent=worker3&name=inline-skill -> 400 ;; GET /api/skill_content?agent=worker3&name=override-skill -> 400 ;; GET /api/skill_content?agent=worker3&name=missing-file-skill -> 404 ;; GET /api/skill_content?agent=worker3 -> 400 ;; POST /api/skill_content {} -> 405").await;

    u.req(
        "POST",
        "/api/agents/worker3/skills",
        Some(r#"{"skill":"my skill","override_state":"bogus"}"#),
        400,
    )
    .await;
    u.req(
        "POST",
        "/api/agents/ghost/skills",
        Some(r#"{"skill":"my skill","override_state":"disabled"}"#),
        404,
    )
    .await;
    let ov_r = u
        .req(
            "POST",
            "/api/agents/worker3/skills",
            Some(r#"{"skill":"my skill","override_state":"disabled"}"#),
            200,
        )
        .await;
    assert_eq!(ov_r["skill"]["override_state"], "disabled");
    let v1 = ov_r["skill"]["version"].as_u64().unwrap();
    let bad_b = format!(
        r#"{{"skill":"my skill","override_state":"enabled","expected_version":{}}}"#,
        v1 + 9
    );
    u.req("POST", "/api/agents/worker3/skills", Some(&bad_b), 409)
        .await;
    let ok_b =
        format!(r#"{{"skill":"my skill","override_state":"enabled","expected_version":{v1}}}"#);
    let ok_ov = u
        .req("POST", "/api/agents/worker3/skills", Some(&ok_b), 200)
        .await;
    assert_eq!(ok_ov["skill"]["override_state"], "enabled");
    let sel_r = u
        .req(
            "POST",
            "/api/agents/worker3/skills",
            Some(r#"{"enabled":["my skill"],"disabled":[]}"#),
            200,
        )
        .await;
    assert!(sel_r["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["skill"] == "huge-skill" && r["override_state"] == "disabled"));
    let rst = u
        .req("DELETE", "/api/agents/worker3/skills", None, 200)
        .await;
    assert!(rst["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| r["override_state"].is_null()));

    // Disjoint global skills across roles/agents must not leak into worker3 on Enable/Disable All.
    upsert_agent(&u.store, "lead-disjoint", "lead", None, None, None);
    let lead_sk = impromptu_skills::SkillsState {
        loaded_count: 1,
        invocable: vec!["lead-only-skill".into()],
        available: vec![impromptu_skills::SkillEntry {
            name: "lead-only-skill".into(),
            description: "Lead only".into(),
            source: "inline".into(),
            path: None,
            enabled: true,
            model_invocable: true,
            user_invocable: false,
        }],
        ..Default::default()
    };
    impromptu_skills::sync_skills_state_to_store(
        &u.store,
        &impromptu_store::Caller::new("lead-disjoint"),
        "lead-disjoint",
        Some("lead"),
        &lead_sk,
    )
    .unwrap();
    let dis_all = u
        .req(
            "POST",
            "/api/agents/worker3/skills",
            Some(r#"{"enabled":[],"disabled":[]}"#),
            200,
        )
        .await;
    assert!(!dis_all["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["skill"] == "lead-only-skill"));
    let en_all = u
        .req(
            "POST",
            "/api/agents/worker3/skills",
            Some(r#"{"enabled":null,"disabled":[]}"#),
            200,
        )
        .await;
    assert!(!en_all["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["skill"] == "lead-only-skill"));
    u.end().await;

    let (tmp, db, _s) = open_store("fe.db");
    let bad = tmp.path().join("no_such_dir");
    let mut bcfg = ServerConfig::new(&db);
    bcfg.port = 0;
    bcfg.frontend_dir = Some(bad.clone());
    let ferr = start_server(bcfg).await.err().unwrap();
    assert!(
        ferr.contains("frontend directory not found")
            && resolve_frontend_dir(&bad.display().to_string()).is_err()
    );
    let (fe, sw_override) = (tmp.path().join("ui"), tmp.path().join("ui/core/dist/sw.js"));
    std::fs::create_dir_all(sw_override.parent().unwrap()).unwrap();
    std::fs::write(&sw_override, "/* hot-v1 __IMP_ASSET_MANIFEST_HASH__ */\n").unwrap();
    let u2 = Ui::start_cfg("fe_srv.db", |mut c| {
        c.poll_ms = 20;
        c.frontend_dir = Some(fe.clone());
        c
    })
    .await;
    let mut sse = SseConn::ready(u2.addr).await.unwrap();
    let prev = u2.req("GET", "/api/state", None, 200).await["ui_version"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(&sw_override, "/* hot-v2 __IMP_ASSET_MANIFEST_HASH__ */\n").unwrap();
    sse.until(
        2,
        |b| b.contains("event: frontend_reload") && b.contains("\"generation\":1"),
        "reload",
    )
    .await;
    assert_ne!(
        u2.req("GET", "/api/state", None, 200).await["ui_version"]
            .as_str()
            .unwrap(),
        prev
    );
    assert!(u2
        .http("GET", "/sw.js", &[], None)
        .await
        .body()
        .contains("hot-v2"));
    assert!(u2
        .http("GET", "/", &[], None)
        .await
        .body()
        .contains(r#"data-imp-shell="mvp""#));
    drop(sse);
    u2.end().await;
    assert!(resolve_frontend_dir("   ").is_err());
}

#[tokio::test] // allow_core_test
async fn hot_reload_opt_in_ready_sse_and_frontend_widget_overrides() {
    use impromptu_ui::{UiServeArgs, UiServeArgsExt};

    let (tmp, db, _s) = open_store("hr_opt.db");
    let fe = tmp.path().join("fe");
    std::fs::create_dir_all(fe.join("core/dist")).unwrap();

    // 1. Default UiServeArgs enables hot_reload; --no-hot-reload disables binary + asset watch.
    let cli_default = UiServeArgs {
        port: 0,
        ..Default::default()
    };
    let (def_cfg, def_watch) = cli_default
        .clone()
        .into_server_and_watch(db.clone())
        .unwrap();
    assert!(def_cfg.hot_reload && def_watch.is_some());

    let mut cli_no_hr = cli_default.clone();
    cli_no_hr.no_hot_reload = true;
    let (no_hr_cfg, no_hr_watch) = cli_no_hr.into_server_and_watch(db.clone()).unwrap();
    assert!(!no_hr_cfg.hot_reload && no_hr_watch.is_none());

    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[ui]\nhot_reload = false\n").unwrap();
    assert_eq!(
        impromptu_ui::ui_config_hot_reload(Some(&cfg_off)).unwrap(),
        Some(false)
    );
    let cfg_on = tmp.path().join("on.toml");
    std::fs::write(
        &cfg_on,
        format!(
            "[ui]\nhot_reload = true\nfrontend_dir = \"{}\"\n",
            fe.display()
        ),
    )
    .unwrap();
    assert_eq!(
        impromptu_ui::ui_config_hot_reload(Some(&cfg_on)).unwrap(),
        Some(true)
    );
    let cfg_default = tmp.path().join("default.toml");
    std::fs::write(&cfg_default, "[store]\npath = \"/tmp/x.db\"\n").unwrap();
    assert_eq!(
        impromptu_ui::ui_config_hot_reload(Some(&cfg_default)).unwrap(),
        None
    );

    // 2. Default live server reports hot_reload: true & allow_restart: true; explicit hot_reload=false opts out.
    let u_def = Ui::start_cfg("hr_def.db", |c| c).await;
    let def_st = u_def.req("GET", "/api/state", None, 200).await;
    assert_eq!(def_st["hot_reload"], json!(true));
    assert_eq!(def_st["allow_restart"], json!(true));
    let sse_def = SseConn::ready(u_def.addr).await.unwrap();
    assert!(
        sse_def.buf.contains("\"hot_reload\":true")
            && sse_def.buf.contains("\"allow_restart\":true")
            && sse_def.buf.contains("\"boot_id\":")
    );
    drop(sse_def);
    u_def.end().await;

    let u_off = Ui::start_cfg("hr_off.db", |mut c| {
        c.hot_reload = false;
        c
    })
    .await;
    assert_eq!(
        u_off.req("GET", "/api/state", None, 200).await["hot_reload"],
        json!(false)
    );
    let sse_off = SseConn::ready(u_off.addr).await.unwrap();
    assert!(sse_off.buf.contains("\"hot_reload\":false") && sse_off.buf.contains("\"boot_id\":"));
    drop(sse_off);
    u_off.end().await;

    // 3. Hot-reload watcher detects `--frontend-dir` changes, emits `frontend_reload`, and serves updated sw.js.
    let u_fe = Ui::start_cfg("hr_fe.db", |mut c| {
        c.poll_ms = 20;
        c.hot_reload = true;
        c.frontend_dir = Some(fe.clone());
        c
    })
    .await;
    assert_eq!(
        u_fe.req("GET", "/api/state", None, 200).await["hot_reload"],
        json!(true)
    );
    let mut sse_fe = SseConn::ready(u_fe.addr).await.unwrap();
    assert!(sse_fe.buf.contains("\"hot_reload\":true"));
    let init_ver = u_fe.req("GET", "/api/state", None, 200).await["ui_version"]
        .as_str()
        .unwrap()
        .to_string();
    std::fs::write(
        fe.join("core/dist/sw.js"),
        "/* disk-sw-v1 __IMP_UI_VERSION__ */\n",
    )
    .unwrap();
    sse_fe
        .until(
            2,
            |b| b.contains("event: frontend_reload") && b.contains("\"hot_reload\":true"),
            "frontend dir override reload",
        )
        .await;
    let next_ver = u_fe.req("GET", "/api/state", None, 200).await["ui_version"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(init_ver, next_ver);
    assert!(u_fe
        .http("GET", "/sw.js", &[], None)
        .await
        .body()
        .contains("disk-sw-v1"));
    drop(sse_fe);
    u_fe.end().await;
}

#[tokio::test] // allow_core_test
async fn agent_interrupt_endpoint_emits_interrupt_event_and_retired_routes_return_404() {
    let u = Ui::start_cfg("agent_interrupt.db", |c| c).await;
    upsert_agent(&u.store, "worker-1", "worker", None, None, None);

    let res = u
        .req(
            "POST",
            "/api/agents/worker-1/interrupt",
            Some(r#"{"reason":"user_stop"}"#),
            202,
        )
        .await;
    assert_eq!(res["ok"], json!(true));
    assert_eq!(res["principal"], json!("worker-1"));
    assert_eq!(res["action"], json!("interrupt"));
    assert_eq!(res["event"]["kind"], json!("interrupt"));
    assert_eq!(res["event"]["target"], json!("agent:worker-1"));
    assert_eq!(res["event"]["payload"]["principal"], json!("worker-1"));
    assert_eq!(res["event"]["payload"]["reason"], json!("user_stop"));

    // Unknown agent still returns 404.
    u.req(
        "POST",
        "/api/agents/missing-agent/interrupt",
        Some("{}"),
        404,
    )
    .await;

    // Retired legacy/duplicate routes must return 404.
    for (method, path) in [
        ("POST", "/api/interrupt"),
        ("GET", "/api/stores/state"),
        ("GET", "/api/conversation"),
        ("GET", "/api/skill_usage"),
        ("GET", "/widgets/oop/ops/ops-card.js"),
        ("GET", "/api/oop/widgets/ops/ops-card/tables"),
        ("GET", "/widget-frame"),
    ] {
        let r = raw_http(
            u.addr,
            method,
            path,
            &[],
            (method == "POST").then_some("{}"),
        )
        .await;
        assert_eq!(
            r.status, 404,
            "expected retired route {method} {path} to return 404"
        );
    }
    u.end().await;
}

#[test] // allow_core_test
fn frontend_and_backend_route_coverage() {
    use std::collections::{BTreeMap, BTreeSet};

    fn normalize_route_segments(raw: &str) -> Vec<String> {
        let path = raw
            .split('?')
            .next()
            .unwrap_or(raw)
            .split('#')
            .next()
            .unwrap_or(raw);
        path.split('/')
            .filter(|s| !s.is_empty())
            .map(|seg| {
                if (seg.starts_with('{') && seg.ends_with('}'))
                    || (seg.starts_with("${") && seg.ends_with('}'))
                {
                    "{*}".to_string()
                } else {
                    seg.to_string()
                }
            })
            .collect()
    }

    fn extract_quoted_routes(src: &str, prefix: &str) -> Vec<String> {
        let mut out = Vec::new();
        let needle = ".route(";
        let mut rest = src;
        while let Some(pos) = rest.find(needle) {
            let after = rest[pos + needle.len()..].trim_start();
            if let Some(after_q) = after.strip_prefix('"') {
                if let Some(end) = after_q.find('"') {
                    let r = &after_q[..end];
                    if r.starts_with('/') {
                        let full = if prefix.is_empty() || r.starts_with(prefix) {
                            r.to_string()
                        } else {
                            format!("{prefix}{r}")
                        };
                        out.push(full);
                    }
                    rest = &after_q[end + 1..];
                    continue;
                }
            }
            rest = after;
        }
        out
    }

    fn collect_ts_sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                if matches!(p.file_name().and_then(|n| n.to_str()), Some("dist" | "tests")) {
                    continue;
                }
                collect_ts_sources(&p, out);
            } else if matches!(p.extension().and_then(|e| e.to_str()), Some("ts" | "tsx")) {
                let is_test = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".test.ts") || n.ends_with(".test.tsx"));
                if !is_test {
                    out.push(p);
                }
            }
        }
    }

    fn find_template_interp_end(s: &str) -> Option<usize> {
        let b = s.as_bytes();
        let mut k = 0usize;
        let mut depth = 1usize;
        let mut in_quote: Option<u8> = None;
        while k < b.len() {
            if b[k] == b'\\' {
                k += 2;
                continue;
            }
            if let Some(sq) = in_quote {
                if b[k] == sq {
                    in_quote = None;
                }
                k += 1;
                continue;
            }
            match b[k] {
                b'\'' | b'"' => in_quote = Some(b[k]),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(k);
                    }
                }
                _ => {}
            }
            k += 1;
        }
        None
    }

    fn extract_frontend_paths(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        let bytes = src.as_bytes();
        // Keep retired `/widget_frame` scanned so any stale frontend reference fails as unregistered.
        let prefixes = ["/api/", "/widgets/", "/widget_frame"];
        let mut i = 0;
        while i < bytes.len() {
            let q = bytes[i];
            // Skip line/block comments so JSDoc references like `` `/api/agents*` `` are ignored.
            // Require a comment-starting delimiter before `/` so `http://` and regex `\-/*` stay intact.
            let comment_start = i == 0
                || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r' | b'{' | b'}' | b';' | b')');
            if q == b'/' && comment_start && i + 1 < bytes.len() {
                if bytes[i + 1] == b'/' {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                    continue;
                }
                if bytes[i + 1] == b'*' {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                    continue;
                }
            }
            if (q == b'\'' || q == b'"')
                && !prefixes.iter().any(|p| src[i + 1..].starts_with(p))
            {
                i += 1;
                while i < bytes.len() && bytes[i] != q && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                i = (i + 1).min(bytes.len());
                continue;
            }
            if (q == b'\'' || q == b'"' || q == b'`')
                && prefixes.iter().any(|p| src[i + 1..].starts_with(p))
            {
                let start = i + 1;
                let mut j = start;
                let mut query_start: Option<usize> = None;
                while j < bytes.len() {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if q == b'`' && bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'{'
                    {
                        if let Some(end) = find_template_interp_end(&src[j + 2..]) {
                            j += 2 + end + 1;
                            continue;
                        }
                        j = bytes.len();
                        break;
                    }
                    if bytes[j] == b'?' && query_start.is_none() {
                        query_start = Some(j);
                    }
                    if bytes[j] == q {
                        break;
                    }
                    j += 1;
                }
                let lit_end = j.min(src.len());
                let clean = &src[start..query_start.unwrap_or(lit_end).min(lit_end)];
                // Normalize template expressions like `/${encodeURIComponent(id)}` -> `/{*}`,
                // while stripping trailing query-param interpolations like `/api/windows${q}`
                // (including optional chaining, ternaries, and nested `${...}` inside them).
                let mut norm = String::new();
                let mut rest = clean;
                if q == b'`' {
                    while let Some(pos) = rest.find("${") {
                        norm.push_str(&rest[..pos]);
                        let after = &rest[pos + 2..];
                        if let Some(end) = find_template_interp_end(after) {
                            let preceded_by_slash = norm.ends_with('/');
                            let followed_by_slash = after[end + 1..].starts_with('/');
                            if preceded_by_slash || followed_by_slash {
                                norm.push_str("{*}");
                            }
                            rest = &after[end + 1..];
                        } else {
                            norm.push_str("${");
                            rest = after;
                        }
                    }
                }
                norm.push_str(rest);
                if !norm.ends_with('/') {
                    out.push(norm);
                }
                i = j + 1;
                continue;
            }
            i += 1;
        }
        out
    }

    fn route_matches(pattern: &[String], call: &[String]) -> bool {
        if pattern.len() != call.len() {
            return false;
        }
        pattern
            .iter()
            .zip(call.iter())
            .all(|(p, c)| p == "{*}" || c == "{*}" || p == c)
    }

    assert_eq!(
        extract_frontend_paths("send(`/api/plugins/setup${o?.refresh ? '?refresh=1' : ''}`)"),
        vec!["/api/plugins/setup"]
    );
    assert_eq!(
        extract_frontend_paths(
            "cls(`/api/${rel}${sid === def ? '' : `${rel.includes('?') ? '&' : '?'}store_id=${encodeURIComponent(sid)}`}`)"
        ),
        vec!["/api/{*}"]
    );
    assert_eq!(
        extract_frontend_paths("fetch(`/api/foo/${cond ? 'a' : 'b'}/bar?x=${y}`)"),
        vec!["/api/foo/{*}/bar"]
    );
    assert_eq!(
        extract_frontend_paths("fetch(`/api/missing${cond ? '?a=1' : ''}`)"),
        vec!["/api/missing"]
    );
    assert_eq!(
        extract_frontend_paths("fetch(`/api/foo?a=${x}`)"),
        vec!["/api/foo"]
    );

    let manifest = std::env::var("CARGO_MANIFEST_DIR")
        .ok()
        .map(std::path::PathBuf::from)
        .filter(|p| p.join("src/api.rs").is_file())
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let api_rs = std::fs::read_to_string(manifest.join("src/api.rs")).unwrap();
    let server_rs = std::fs::read_to_string(manifest.join("src/server.rs")).unwrap();

    let mut backend_routes = BTreeSet::new();
    for r in extract_quoted_routes(&api_rs, "") {
        backend_routes.insert(r);
    }
    for r in extract_quoted_routes(&server_rs, "") {
        if r.starts_with("/api/") || r.starts_with("/widget") {
            backend_routes.insert(r);
        }
    }
    let frame_rs_path = manifest.join("src/frame.rs");
    if frame_rs_path.is_file() {
        let frame_rs = std::fs::read_to_string(&frame_rs_path).unwrap();
        for r in extract_quoted_routes(&frame_rs, "") {
            if r.starts_with("/api/") {
                backend_routes.insert(r);
            }
        }
    }
    for extra in [
        "src/agents_rpc.rs",
        "src/api_config.rs",
        "src/api_ops.rs",
        "src/api_ui_drive.rs",
        "src/auth.rs",
        "src/device_auth.rs",
        "src/diff_rpc.rs",
        "src/flywheel_rpc.rs",
        "src/sse.rs",
        "src/tailscale.rs",
        "src/views_overlays.rs",
        "src/views_rpc.rs",
    ] {
        let ep = manifest.join(extra);
        if ep.is_file() {
            for r in extract_quoted_routes(&std::fs::read_to_string(&ep).unwrap(), "") {
                if r.starts_with("/api/") {
                    backend_routes.insert(r);
                }
            }
        }
    }

    assert!(
        !backend_routes.contains("/widget_frame"),
        "retired /widget_frame must not be registered in backend routes"
    );

    let mut ts_files = Vec::new();
    for subdir in ["components", "core", "theme"] {
        let p = manifest.join(subdir);
        if p.is_dir() {
            collect_ts_sources(&p, &mut ts_files);
        }
    }
    let plugins_dir = manifest.join("../plugins");
    if plugins_dir.is_dir() {
        for entry in std::fs::read_dir(&plugins_dir).unwrap() {
            let plug = entry.unwrap().path();
            let d = plug.join("ui");
            if d.is_dir() {
                collect_ts_sources(&d, &mut ts_files);
            }
        }
    }

    let mut frontend_calls: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in ts_files {
        let content = std::fs::read_to_string(&f).unwrap();
        let rel = f
            .strip_prefix(manifest.parent().unwrap_or(&manifest))
            .unwrap_or(&f)
            .display()
            .to_string();
        for p in extract_frontend_paths(&content) {
            frontend_calls.entry(p).or_default().push(rel.clone());
        }
    }

    let backend_norm: Vec<(String, Vec<String>)> = backend_routes
        .iter()
        .map(|r| (r.clone(), normalize_route_segments(r)))
        .collect();

    // Every frontend API/widget path must resolve to a registered backend route.
    let mut unmatched_calls = Vec::new();
    for (call, files) in &frontend_calls {
        let cseg = normalize_route_segments(call);
        if !backend_norm
            .iter()
            .any(|(_, bseg)| route_matches(bseg, &cseg))
        {
            unmatched_calls.push(format!("{call} (in {files:?})"));
        }
    }
    assert!(
        unmatched_calls.is_empty(),
        "Frontend calls to unregistered backend routes:\n{}",
        unmatched_calls.join("\n")
    );
}

#[tokio::test] // allow_core_test
async fn upgrade_config_endpoints_security_and_sse_lifecycle() {
    use impromptu_ui::upgrade::{ui_upgrade_config, UpgradeConfig};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("upgrade.toml");
    std::fs::write(
        &cfg_path,
        "[upgrade]\npoll_secs = 0\ncheck_cmd = [\"/bin/true\"]\napply_cmd = [\"/bin/true\"]\n",
    )
    .unwrap();
    let parsed = ui_upgrade_config(Some(&cfg_path)).unwrap();
    assert!(parsed.enabled && !parsed.allow_remote && parsed.poll_secs == 0);
    assert!(UpgradeConfig::default().enabled && !UpgradeConfig::default().allow_remote);

    let cfg_off_path = tmp.path().join("upgrade_off.toml");
    std::fs::write(&cfg_off_path, "[upgrade]\nenabled = false\n").unwrap();
    assert!(!ui_upgrade_config(Some(&cfg_off_path)).unwrap().enabled);

    // 1. Default server enables upgrade_enabled=true and allow_restart=true; explicit opt-out rejects with 403.
    let u_def = Ui::start_cfg("upg_def.db", |c| c).await;
    let st_def = u_def.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_def["upgrade_enabled"], json!(true));
    assert_eq!(st_def["allow_restart"], json!(true));
    assert!(
        st_def["boot_id"].as_str().is_some_and(|s| !s.is_empty()),
        "/api/state should expose non-empty boot_id: {st_def}"
    );
    assert!(
        st_def["ui_version"].as_str().is_some_and(|s| !s.is_empty()),
        "/api/state should expose non-empty ui_version: {st_def}"
    );
    u_def.end().await;

    let u_dis = Ui::start_cfg("upg_dis.db", |mut c| {
        c.upgrade.enabled = false;
        c.allow_restart = false;
        c
    })
    .await;
    assert_eq!(
        u_dis.req("GET", "/api/state", None, 200).await["upgrade_enabled"],
        json!(false)
    );
    assert_eq!(
        u_dis.req("GET", "/api/state", None, 200).await["allow_restart"],
        json!(false)
    );
    u_dis.req("POST", "/api/upgrade", Some("{}"), 403).await;
    u_dis.req("POST", "/api/restart", Some("{}"), 403).await;
    u_dis.end().await;

    // 2. allow_remote without upgrade.allow_remote rejects POST /api/upgrade and POST /api/restart with 403.
    let u_rem = Ui::start_cfg("upg_rem.db", |mut c| {
        c.allow_remote = true;
        c.auth_token = Some("upg-rem-tok".into());
        c.upgrade.enabled = true;
        c.upgrade.poll_secs = 0;
        c
    })
    .await;
    let st_rem: Value = serde_json::from_str(
        raw_http(
            u_rem.addr,
            "GET",
            "/api/state",
            &[("Authorization", "Bearer upg-rem-tok")],
            None,
        )
        .await
        .body(),
    )
    .unwrap();
    assert_eq!(st_rem["update_status"]["can_apply"], json!(false));
    assert!(st_rem["update_status"]["disabled_reason"]
        .as_str()
        .is_some_and(|s| s.contains("[upgrade].allow_remote")));
    let mut sse_rem = SseConn::connect_with_headers(
        u_rem.addr,
        "/api/events",
        &[("Authorization", "Bearer upg-rem-tok")],
    )
    .await
    .unwrap();
    sse_rem
        .until(
            2,
            |b| {
                b.split_once("event: ready")
                    .is_some_and(|(_, rest)| rest.contains("\n\n"))
            },
            "remote ready",
        )
        .await;
    let ready_rem: Value = serde_json::from_str(
        sse_rem
            .buf
            .split_once("event: ready")
            .unwrap()
            .1
            .lines()
            .find(|l| l.starts_with("data: "))
            .unwrap()
            .trim_start_matches("data: "),
    )
    .unwrap();
    assert_eq!(ready_rem["update_status"]["can_apply"], json!(false));
    assert!(ready_rem["update_status"]["disabled_reason"]
        .as_str()
        .is_some_and(|s| s.contains("[upgrade].allow_remote")));
    drop(sse_rem);
    assert_eq!(
        raw_http(
            u_rem.addr,
            "POST",
            "/api/upgrade",
            &[("Authorization", "Bearer upg-rem-tok")],
            Some("{}")
        )
        .await
        .status,
        403
    );
    assert_eq!(
        raw_http(
            u_rem.addr,
            "POST",
            "/api/restart",
            &[("Authorization", "Bearer upg-rem-tok")],
            Some("{}")
        )
        .await
        .status,
        403
    );
    u_rem.end().await;

    // 3. Failing check_cmd fails open to status="unknown"; failing apply_cmd aborts with 500 +
    //    upgrade_failed SSE.
    let bad_check = tmp.path().join("bad_check.sh");
    std::fs::write(&bad_check, "#!/bin/sh\nexit 1\n").unwrap();
    let ok_check = tmp.path().join("ok_check.sh");
    std::fs::write(
        &ok_check,
        "#!/bin/sh\necho '{\"available\":true,\"current\":\"v1\",\"latest\":\"v2\",\"summary\":\"new bits\",\"channel\":\"git\"}'\n",
    )
    .unwrap();
    let fail_apply = tmp.path().join("fail_apply.sh");
    std::fs::write(
        &fail_apply,
        "#!/bin/sh\necho 'step 1'\necho 'boom' >&2\nexit 2\n",
    )
    .unwrap();
    let ok_apply = tmp.path().join("ok_apply.sh");
    std::fs::write(
        &ok_apply,
        "#!/bin/sh\necho 'building'\necho 'installed'\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for p in [&bad_check, &ok_check, &fail_apply, &ok_apply] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    let u_bad = Ui::start_cfg("upg_bad.db", |mut c| {
        c.upgrade.enabled = true;
        c.upgrade.poll_secs = 0;
        c.upgrade.check_cmd = Some(vec![bad_check.display().to_string()]);
        c
    })
    .await;
    let ck_bad = u_bad
        .req("POST", "/api/update/check", Some("{}"), 200)
        .await;
    assert_eq!(ck_bad["update_status"]["status"], json!("unknown"));
    assert_eq!(ck_bad["update_status"]["available"], json!(false));
    u_bad.end().await;

    let u_fail = Ui::start_cfg("upg_fail.db", |mut c| {
        c.upgrade.enabled = true;
        c.upgrade.poll_secs = 0;
        c.upgrade.check_cmd = Some(vec![ok_check.display().to_string()]);
        c.upgrade.apply_cmd = Some(vec![fail_apply.display().to_string()]);
        c
    })
    .await;
    let mut sse_fail = SseConn::ready(u_fail.addr).await.unwrap();
    let ck_ok = u_fail
        .req("POST", "/api/update/check", Some("{}"), 200)
        .await;
    assert_eq!(
        (
            ck_ok["update_status"]["available"].clone(),
            ck_ok["update_status"]["can_apply"].clone()
        ),
        (json!(true), json!(true))
    );
    sse_fail
        .until(
            2,
            |b| b.contains("event: update_available"),
            "update_available",
        )
        .await;
    let fail_resp = u_fail.req("POST", "/api/upgrade", Some("{}"), 500).await;
    assert_eq!(fail_resp["ok"], json!(false));
    sse_fail
        .until(2, |b| b.contains("event: upgrade_failed"), "upgrade_failed")
        .await;
    let after_fail = u_fail.req("GET", "/api/state", None, 200).await;
    assert_eq!(after_fail["update_status"]["summary"], json!("new bits"));
    assert_eq!(after_fail["update_status"]["can_apply"], json!(true));
    // Transitioning back to up_to_date emits update_available with available=false to clear
    // #impUpdatePill.
    std::fs::write(
        &ok_check,
        "#!/bin/sh\necho '{\"available\":false,\"current\":\"v2\",\"latest\":\"v2\",\"channel\":\"git\"}'\n",
    )
    .unwrap();
    u_fail
        .req("POST", "/api/update/check", Some("{}"), 200)
        .await;
    sse_fail
        .until(
            2,
            |b| b.contains("event: update_available") && b.contains("\"available\":false"),
            "update_cleared",
        )
        .await;
    std::fs::write(
        &ok_check,
        "#!/bin/sh\necho '{\"available\":true,\"current\":\"v1\",\"latest\":\"v2\",\"summary\":\"new bits\",\"channel\":\"git\"}'\n",
    )
    .unwrap();
    drop(sse_fail);
    u_fail.end().await;

    // 4. Concurrent POST /api/upgrade returns 409 Conflict; successful apply_cmd streams logs and
    //    restarts.
    let slow_apply = tmp.path().join("slow_apply.sh");
    std::fs::write(
        &slow_apply,
        "#!/bin/sh\necho 'building'\nsleep 1.0\necho 'installed'\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&slow_apply, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let u_ok = Ui::start_cfg("upg_ok.db", |mut c| {
        c.upgrade.enabled = true;
        c.upgrade.poll_secs = 0;
        c.upgrade.check_cmd = Some(vec![ok_check.display().to_string()]);
        c.upgrade.apply_cmd = Some(vec![slow_apply.display().to_string()]);
        c
    })
    .await;
    let mut sse_ok = SseConn::ready(u_ok.addr).await.unwrap();
    u_ok.req("POST", "/api/update/check", Some("{}"), 200).await;
    let addr_ok = u_ok.addr;
    let first_req =
        tokio::spawn(
            async move { raw_http(addr_ok, "POST", "/api/upgrade", &[], Some("{}")).await },
        );
    tokio::time::sleep(Duration::from_millis(80)).await;
    let in_flight_state: Value = serde_json::from_str(
        raw_http(addr_ok, "GET", "/api/state", &[], None)
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(
        in_flight_state["update_status"]["status"],
        json!("updating")
    );
    assert_eq!(in_flight_state["update_status"]["stage"], json!("building"));
    assert!(in_flight_state["update_status"]["started_at_ms"]
        .as_i64()
        .is_some());
    let in_flight_logs = in_flight_state["update_status"]["logs"].as_array().unwrap();
    assert!(
        in_flight_logs
            .iter()
            .any(|l| l.as_str().unwrap_or("").contains("building")),
        "expected buffered upgrade log in /api/state during in-flight upgrade: {in_flight_logs:?}"
    );
    let check_during_upgrade: Value = serde_json::from_str(
        raw_http(addr_ok, "POST", "/api/update/check", &[], Some("{}"))
            .await
            .body(),
    )
    .unwrap();
    assert_eq!(
        check_during_upgrade["update_status"]["status"],
        json!("updating")
    );
    let second_resp = raw_http(addr_ok, "POST", "/api/upgrade", &[], Some("{}")).await;
    assert_eq!(second_resp.status, 409);
    let ok_resp: Value = serde_json::from_str(first_req.await.unwrap().body()).unwrap();
    assert_eq!(
        (ok_resp["ok"].clone(), ok_resp["restarting"].clone()),
        (json!(true), json!(true))
    );
    sse_ok
        .until(
            2,
            |b| b.contains("event: upgrade_log") && b.contains("event: upgrade_done"),
            "upgrade_done",
        )
        .await;
    drop(sse_ok);
    u_ok.end().await;

    // 5. Enabled POST /api/restart emits upgrade_log + upgrade_done{restarting:true} and triggers shutdown.
    let u_rst = Ui::start_cfg("upg_rst.db", |mut c| {
        c.upgrade.enabled = true;
        c.upgrade.poll_secs = 0;
        c
    })
    .await;
    let mut sse_rst = SseConn::ready(u_rst.addr).await.unwrap();
    let rst_resp = u_rst.req("POST", "/api/restart", Some("{}"), 200).await;
    assert_eq!(
        (rst_resp["ok"].clone(), rst_resp["restarting"].clone()),
        (json!(true), json!(true))
    );
    sse_rst
        .until(
            2,
            |b| b.contains("event: upgrade_log") && b.contains("event: upgrade_done"),
            "restart_done",
        )
        .await;
    drop(sse_rst);
    u_rst.end().await;
}

#[tokio::test] // allow_core_test
async fn attach_source_hot_restart_rebinds_and_bumps_boot_id() {
    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("attach_restart.db");
    let _store = impromptu_store::open_store_path(&db).unwrap();
    let cfg_path = tmp.path().join("impromptu.toml");
    std::fs::write(&cfg_path, "[upgrade]\nenabled = true\npoll_secs = 0\n").unwrap();

    let mut ucfg = ServerConfig::new(&db);
    ucfg.port = 0;
    ucfg.upgrade.enabled = true;
    ucfg.upgrade.poll_secs = 0;
    let ui = impromptu_ui::Ui::new(ucfg).with_config_path(&cfg_path);

    let mut ctx = impromptu_core::Context::default();
    let (bg, srv) = impromptu_ui::Ui::wire(
        Some(ui.clone()),
        true,
        None,
        None,
        Some(&db),
        true,
        &mut ctx,
    )
    .await
    .unwrap();
    assert!(bg && srv.is_none());
    let cancel = ctx.cancel.clone();
    let handle = tokio::spawn(async move { ctx.run().await.map(|_| ()) });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let addr = loop {
        if let Some(a) = ui.addr() {
            break a;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "Ui source did not bind in time"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let sse1 = SseConn::ready(addr).await.unwrap();
    let boot1 = serde_json::from_str::<Value>(
        sse1.buf
            .lines()
            .find(|l| l.starts_with("data: "))
            .unwrap()
            .trim_start_matches("data: "),
    )
    .unwrap()["boot_id"]
        .as_str()
        .unwrap()
        .to_string();
    drop(sse1);

    let rst = raw_http(addr, "POST", "/api/restart", &[], Some("{}")).await;
    assert_eq!(rst.status, 200);
    let rst_json: Value = serde_json::from_str(rst.body()).unwrap();
    assert_eq!(rst_json["restarting"], json!(true));

    // Embedded UI restarts in-place on the same port without cancelling parent Context.
    assert!(!cancel.is_cancelled());
    let restart_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let boot2 = loop {
        if let Some(sse2) = SseConn::ready(addr).await {
            if let Some(line) = sse2.buf.lines().find(|l| l.starts_with("data: ")) {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim_start_matches("data: ")) {
                    if let Some(b) = v["boot_id"].as_str() {
                        if b != boot1 {
                            break b.to_string();
                        }
                    }
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < restart_deadline,
            "restarted UI did not emit new boot_id"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    };
    assert_ne!(boot1, boot2);
    assert_eq!(
        raw_http(addr, "GET", "/api/state", &[], None).await.status,
        200
    );

    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("Ui source did not exit cleanly after cancel")
        .unwrap();
    assert_eq!(res, Err("cancelled".into()));
}

#[tokio::test] // allow_core_test
async fn external_schedule_process_restart_skips_in_process_rebind() {
    use impromptu_ui::upgrade::{ApplyOutcome, UpdateStatus, UpgradeFuture, UpstreamUpdateChecker};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    struct ExternalRestartChecker {
        calls: Arc<AtomicUsize>,
    }

    impl UpstreamUpdateChecker for ExternalRestartChecker {
        fn check(&self) -> UpgradeFuture<'_, UpdateStatus> {
            Box::pin(async {
                UpdateStatus {
                    available: true,
                    status: "available".into(),
                    current: Some("cl/100".into()),
                    latest: Some("cl/101".into()),
                    summary: Some("Full summary".into()),
                    channel: "head".into(),
                    can_apply: true,
                    disabled_reason: None,
                    ..UpdateStatus::default()
                }
            })
        }

        fn apply(
            &self,
            log_tx: mpsc::UnboundedSender<String>,
        ) -> UpgradeFuture<'_, Result<ApplyOutcome, String>> {
            Box::pin(async move {
                let _ = log_tx.send("syncing head".into());
                Ok(ApplyOutcome::RestartRequired { exec_path: None })
            })
        }

        fn schedule_process_restart(&self, _exec_path: Option<&Path>) -> Result<bool, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let db = tmp.path().join("ext_restart.db");
    let _store = impromptu_store::open_store_path(&db).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));

    let mut ucfg = ServerConfig::new(&db);
    ucfg.port = 0;
    ucfg.upgrade.enabled = true;
    ucfg.upgrade.poll_secs = 0;
    let ui = impromptu_ui::Ui::new(ucfg).with_update_checker(Arc::new(ExternalRestartChecker {
        calls: Arc::clone(&calls),
    }));

    let mut ctx = impromptu_core::Context::default();
    let (bg, srv) = impromptu_ui::Ui::wire(
        Some(ui.clone()),
        true,
        None,
        None,
        Some(&db),
        true,
        &mut ctx,
    )
    .await
    .unwrap();
    assert!(bg && srv.is_none());
    let cancel = ctx.cancel.clone();
    let handle = tokio::spawn(async move { ctx.run().await.map(|_| ()) });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let addr = loop {
        if let Some(a) = ui.addr() {
            break a;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    };

    let boot_before =
        serde_json::from_str::<Value>(raw_http(addr, "GET", "/readyz", &[], None).await.body())
            .unwrap()["boot_id"]
            .as_str()
            .unwrap()
            .to_string();

    assert_eq!(
        raw_http(addr, "POST", "/api/update/check", &[], Some("{}"))
            .await
            .status,
        200
    );
    let upg = raw_http(addr, "POST", "/api/upgrade", &[], Some("{}")).await;
    assert_eq!(upg.status, 200, "body={}", upg.body());
    let upg_json: Value = serde_json::from_str(upg.body()).unwrap();
    assert_eq!(upg_json["restarting"], json!(true));

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let boot_after =
        serde_json::from_str::<Value>(raw_http(addr, "GET", "/readyz", &[], None).await.body())
            .unwrap()["boot_id"]
            .as_str()
            .unwrap()
            .to_string();
    assert_eq!(
        boot_before, boot_after,
        "external restart hook must not trigger in-process rebind"
    );

    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res, Err("cancelled".into()));
}

#[tokio::test] // allow_core_test
async fn auto_apply_poller_emits_upgrade_done_before_external_restart_and_falls_back_on_error() {
    use impromptu_ui::upgrade::{ApplyOutcome, UpdateStatus, UpgradeFuture, UpstreamUpdateChecker};
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::sync::mpsc;

    struct AutoApplyHookChecker {
        calls: Arc<AtomicUsize>,
        fail_restart: bool,
        apply_gate: Option<Arc<tokio::sync::Notify>>,
    }

    impl UpstreamUpdateChecker for AutoApplyHookChecker {
        fn check(&self) -> UpgradeFuture<'_, UpdateStatus> {
            Box::pin(async {
                UpdateStatus {
                    available: true,
                    status: "available".into(),
                    current: Some("cl/100".into()),
                    latest: Some("cl/101".into()),
                    summary: Some("Full summary".into()),
                    channel: "head".into(),
                    can_apply: true,
                    disabled_reason: None,
                    ..UpdateStatus::default()
                }
            })
        }

        fn apply(
            &self,
            log_tx: mpsc::UnboundedSender<String>,
        ) -> UpgradeFuture<'_, Result<ApplyOutcome, String>> {
            let gate = self.apply_gate.clone();
            Box::pin(async move {
                if let Some(g) = gate {
                    g.notified().await;
                }
                let _ = log_tx.send("auto applying cl/101".into());
                Ok(ApplyOutcome::RestartRequired { exec_path: None })
            })
        }

        fn schedule_process_restart(&self, _exec_path: Option<&Path>) -> Result<bool, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_restart {
                Err("simulated systemctl failure".into())
            } else {
                Ok(true)
            }
        }
    }

    // 1. auto_apply=true emits upgrade_done SSE before external restart hook runs.
    let tmp = tempfile::tempdir().unwrap();
    let db1 = tmp.path().join("poller_ext.db");
    let _store1 = impromptu_store::open_store_path(&db1).unwrap();
    let calls1 = Arc::new(AtomicUsize::new(0));
    let gate1 = Arc::new(tokio::sync::Notify::new());
    let mut cfg1 = ServerConfig::new(&db1);
    cfg1.port = 0;
    cfg1.upgrade.enabled = true;
    cfg1.upgrade.poll_secs = 1;
    cfg1.upgrade.auto_apply = true;
    cfg1.upgrade.defer_when_busy = false;
    let ui1 = impromptu_ui::Ui::new(cfg1).with_update_checker(Arc::new(AutoApplyHookChecker {
        calls: Arc::clone(&calls1),
        fail_restart: false,
        apply_gate: Some(Arc::clone(&gate1)),
    }));
    let mut ctx1 = impromptu_core::Context::default();
    let _ = impromptu_ui::Ui::wire(
        Some(ui1.clone()),
        true,
        None,
        None,
        Some(&db1),
        true,
        &mut ctx1,
    )
    .await
    .unwrap();
    let cancel1 = ctx1.cancel.clone();
    let handle1 = tokio::spawn(async move { ctx1.run().await.map(|_| ()) });
    let addr1 = loop {
        if let Some(a) = ui1.addr() {
            break a;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let mut sse1 = SseConn::ready(addr1).await.unwrap();
    gate1.notify_one();
    sse1.until(
        4,
        |b| b.contains("event: upgrade_done"),
        "auto-apply upgrade_done",
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while calls1.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(calls1.load(Ordering::SeqCst), 1);
    cancel1.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), handle1)
        .await
        .unwrap();

    // 2. When schedule_process_restart returns Err, fallback triggers in-process rebind (new boot_id).
    let db2 = tmp.path().join("poller_fallback.db");
    let _store2 = impromptu_store::open_store_path(&db2).unwrap();
    let calls2 = Arc::new(AtomicUsize::new(0));
    let mut cfg2 = ServerConfig::new(&db2);
    cfg2.port = 0;
    cfg2.upgrade.enabled = true;
    cfg2.upgrade.poll_secs = 0;
    let ui2 = impromptu_ui::Ui::new(cfg2).with_update_checker(Arc::new(AutoApplyHookChecker {
        calls: Arc::clone(&calls2),
        fail_restart: true,
        apply_gate: None,
    }));
    let mut ctx2 = impromptu_core::Context::default();
    let _ = impromptu_ui::Ui::wire(
        Some(ui2.clone()),
        true,
        None,
        None,
        Some(&db2),
        true,
        &mut ctx2,
    )
    .await
    .unwrap();
    let cancel2 = ctx2.cancel.clone();
    let handle2 = tokio::spawn(async move { ctx2.run().await.map(|_| ()) });
    let addr2 = loop {
        if let Some(a) = ui2.addr() {
            break a;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let boot1 =
        serde_json::from_str::<Value>(raw_http(addr2, "GET", "/readyz", &[], None).await.body())
            .unwrap()["boot_id"]
            .as_str()
            .unwrap()
            .to_string();
    assert_eq!(
        raw_http(addr2, "POST", "/api/update/check", &[], Some("{}"))
            .await
            .status,
        200
    );
    assert_eq!(
        raw_http(addr2, "POST", "/api/upgrade", &[], Some("{}"))
            .await
            .status,
        200
    );
    let dl2 = tokio::time::Instant::now() + Duration::from_secs(3);
    let boot2 = loop {
        if let Some(sse2) = SseConn::ready(addr2).await {
            if let Some(data_line) = sse2.buf.lines().find(|l| l.starts_with("data: ")) {
                if let Ok(v) = serde_json::from_str::<Value>(data_line.trim_start_matches("data: "))
                {
                    if let Some(b) = v["boot_id"].as_str() {
                        if b != boot1 {
                            break b.to_string();
                        }
                    }
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < dl2,
            "fallback restart did not bump boot_id"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_ne!(boot1, boot2);
    assert_eq!(calls2.load(Ordering::SeqCst), 1);
    cancel2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), handle2)
        .await
        .unwrap();
}

#[tokio::test] // allow_core_test
async fn remote_auth_token_and_sandboxed_widget_csp_host() {
    use impromptu_ui::{resolve_ui_auth_token, UiServeArgs, UiServeArgsExt};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_file = tmp.path().join("ui.toml");
    std::fs::write(&cfg_file, "[ui]\nauth_token = \"cfg-tok-123\"\n").unwrap();
    assert_eq!(
        resolve_ui_auth_token(Some("cli-tok"), Some(&cfg_file))
            .unwrap()
            .as_deref(),
        Some("cli-tok")
    );
    if std::env::var_os("IMP_UI_TOKEN").is_none() && std::env::var_os("IMP_UI_AUTH_TOKEN").is_none()
    {
        assert_eq!(
            resolve_ui_auth_token(None, Some(&cfg_file))
                .unwrap()
                .as_deref(),
            Some("cfg-tok-123")
        );
    }

    // 1. CLI --allow-remote without token fails closed at startup (see imp/tests/cli_test.rs for binary check).
    let db_cli = tmp.path().join("cli_rem.db");

    let mut cli_args = UiServeArgs {
        bind: "0.0.0.0".into(),
        port: 0,
        allow_remote: true,
        auth_token: Some("cli-secret-xyz".into()),
        ..Default::default()
    };
    assert_eq!(
        cli_args
            .clone()
            .into_server_and_watch(db_cli.clone())
            .unwrap()
            .0
            .auth_token
            .as_deref(),
        Some("cli-secret-xyz")
    );
    let no_auth_cli = UiServeArgs {
        bind: "0.0.0.0".into(),
        port: 0,
        allow_remote: true,
        no_auth: true,
        ..Default::default()
    };
    let no_auth_cfg = no_auth_cli.into_server_and_watch(db_cli.clone()).unwrap().0;
    assert!(no_auth_cfg.allow_remote && no_auth_cfg.allow_unauthenticated);
    cli_args.auth_token = Some("bad;semi".into());
    let mut bad_tok_cfg = cli_args.into_server_and_watch(db_cli).unwrap().0;
    bad_tok_cfg.port = 0;
    assert!(start_server(bad_tok_cfg).await.is_err());

    // 2. Auth-protected server enforces Bearer / HttpOnly cookie on /, /api/*, /tmux/api/*, /widgets.js, /components.js, /api/events.
    let tok = "super-secret-remote-token";
    let u = Ui::start_cfg("auth_srv.db", |mut c| {
        c.allow_remote = true;
        c.with_auth_token(tok)
    })
    .await;

    let st_pub = u.http("GET", "/api/auth/status", &[], None).await;
    assert_eq!(st_pub.status, 200);
    let st_json: Value = serde_json::from_slice(&st_pub.bytes).unwrap();
    assert_eq!(
        (
            st_json["auth_required"].clone(),
            st_json["authenticated"].clone()
        ),
        (json!(true), json!(false))
    );

    for p in ["/", "/api/state", "/api/events", "/api/version"] {
        assert_eq!(
            u.http("GET", p, &[], None).await.status,
            401,
            "expected 401 for {p}"
        );
    }
    assert!(u
        .http("GET", "/", &[], None)
        .await
        .body()
        .contains("/api/auth/login"));

    // Wrong Bearer token -> 401; valid Bearer token -> 200.
    assert_eq!(
        u.http(
            "GET",
            "/api/state",
            &[("Authorization", "Bearer wrong-token")],
            None
        )
        .await
        .status,
        401
    );
    let bearer_ok = u
        .http(
            "GET",
            "/api/state",
            &[("Authorization", &format!("Bearer {tok}"))],
            None,
        )
        .await;
    assert_eq!(bearer_ok.status, 200);

    // Bootstrap ?token= redirects to / stripping token from URL and sets HttpOnly; SameSite=Lax cookie.
    let boot_bad = u.http("GET", "/?token=nope", &[], None).await;
    assert_eq!(boot_bad.status, 401);
    let boot_ok = u.http("GET", &format!("/?token={tok}"), &[], None).await;
    assert_eq!(boot_ok.status, 303);
    let bh = boot_ok.headers.to_ascii_lowercase();
    assert!(
        bh.contains("location: /")
            && bh.contains("set-cookie: imp_ui_auth=")
            && bh.contains("httponly")
            && bh.contains("samesite=lax")
    );

    // POST /api/auth/login rejects bad token (401) and sets HttpOnly cookie on valid token (200).
    let orig = format!("http://127.0.0.1:{}", u.addr.port());
    let bad_login = u
        .http(
            "POST",
            "/api/auth/login",
            &[("Origin", orig.as_str())],
            Some(r#"{"token":"nope"}"#),
        )
        .await;
    assert_eq!(bad_login.status, 401);
    let login = u
        .http(
            "POST",
            "/api/auth/login",
            &[("Origin", orig.as_str())],
            Some(&format!(r#"{{"token":"{tok}"}}"#)),
        )
        .await;
    assert_eq!(login.status, 200);
    let lh = login.headers.to_ascii_lowercase();
    assert!(
        lh.contains("set-cookie: imp_ui_auth=")
            && lh.contains("httponly")
            && lh.contains("samesite=lax")
    );

    let cookie_hdr = format!("imp_ui_auth={tok}");
    for p in ["/", "/api/state", "/api/version"] {
        assert_eq!(
            u.http("GET", p, &[("Cookie", cookie_hdr.as_str())], None)
                .await
                .status,
            200,
            "expected 200 with cookie for {p}"
        );
    }
    // 3. Retired `/widget_frame` has no auth exemption (401 unauth, 404 authed);
    //    `<imp-frame>` (`POST /api/frame` -> single-use `GET /api/frame/{cap}`)
    //    enforces strict CSP & isolation headers.
    {
        for retired_wf in ["/widget_frame", "/widget_frame/foo"] {
            assert_eq!(u.http("GET", retired_wf, &[], None).await.status, 401);
            let authed_wf = u
                .http("GET", retired_wf, &[("Cookie", cookie_hdr.as_str())], None)
                .await;
            assert_eq!(authed_wf.status, 404);
            assert!(!authed_wf.body().contains("<!doctype html>"));
        }
        assert_eq!(
            u.http(
                "POST",
                "/api/frame",
                &[
                    ("Content-Type", "application/json"),
                    ("Origin", orig.as_str()),
                    ("Sec-Fetch-Site", "same-origin"),
                ],
                Some(r#"{"title":"unauth","srcHtml":"<p>no</p>"}"#),
            )
            .await
            .status,
            401
        );
        let mint = u
            .http(
                "POST",
                "/api/frame",
                &[
                    ("Cookie", cookie_hdr.as_str()),
                    ("Content-Type", "application/json"),
                    ("Origin", orig.as_str()),
                    ("Sec-Fetch-Site", "same-origin"),
                ],
                Some(r#"{"title":"auth-frame","srcHtml":"<p>hi</p>"}"#),
            )
            .await;
        assert_eq!(mint.status, 201, "POST /api/frame: {}", mint.body());
        let mint_json: Value = serde_json::from_str(mint.body()).unwrap();
        let frame_url = mint_json["url"].as_str().expect("frame url");
        let frame_hdrs = [
            ("Sec-Fetch-Dest", "iframe"),
            ("Sec-Fetch-Site", "same-origin"),
        ];
        let fr = u.http("GET", frame_url, &frame_hdrs, None).await;
        assert_eq!(fr.status, 200, "GET {frame_url}: {}", fr.body());
        let fh = fr.headers.to_ascii_lowercase();
        let expected_fa = format!("frame-ancestors {}", orig.to_ascii_lowercase());
        assert!(
            fh.contains("content-security-policy:")
                && fh.contains("default-src 'none'")
                && fh.contains("connect-src 'none'")
                && fh.contains("sandbox allow-scripts")
                && fh.contains(&expected_fa)
                && !fh.contains("blob:")
                && !fh.contains("unsafe-inline")
                && !fh.contains("unsafe-eval")
                && fh.contains("x-content-type-options: nosniff")
                && fh.contains("referrer-policy: no-referrer")
                && fh.contains("cache-control: no-store")
                && fh.contains("permissions-policy:"),
            "headers={}",
            fr.headers
        );
        assert!(
            fr.body().contains("ev.source!==parentWin")
                && fr.body().contains("frame.hello")
                && fr.body().contains("frame.ready")
                && fr.body().contains("Object.defineProperty(win,'impFrame'")
        );
        assert_eq!(
            u.http("GET", frame_url, &frame_hdrs, None).await.status,
            404,
            "second GET /api/frame/{{cap}} must return 404"
        );
    }

    let logout = u
        .http(
            "POST",
            "/api/auth/logout",
            &[("Origin", orig.as_str())],
            Some("{}"),
        )
        .await;
    assert_eq!(logout.status, 200);
    assert!(logout.headers.to_ascii_lowercase().contains("max-age=0"));

    u.end().await;
}

#[tokio::test]
async fn config_endpoints_redaction_validation_and_settings_preset() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"[ui]
stale_after_secs = 45
auth_token = "ui-secret-token"

[swarm]
api_key = "sk-swarm-secret-123"
max_workers = 4
"#,
    )
    .unwrap();

    // Server with explicit config_path returns combined redacted config and supports validated saves.
    let u = Ui::start_cfg("cfg_api.db", |mut c| {
        c.config_path = Some(cfg_path.clone());
        c
    })
    .await;

    let g = u.req("GET", "/api/config", None, 200).await;
    let schema_ep = u.req("GET", "/api/config/schema", None, 200).await;
    assert_eq!(schema_ep["schema"], g["schema"]);
    assert!(schema_ep["schema"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));
    assert_eq!(g["ok"], json!(true));
    assert_eq!(g["exists"], json!(true));
    assert_eq!(g["writable"], json!(true));
    assert_eq!(g["config"]["ui"]["auth_token"], json!("[REDACTED]"));
    assert_eq!(g["config"]["swarm"]["api_key"], json!("[REDACTED]"));
    assert_eq!(g["config"]["swarm"]["max_workers"], json!(4));
    assert!(g["config"]["store"]["path"].as_str().is_some());
    assert!(g["toml"].as_str().unwrap_or("").contains("[swarm]"));
    assert!(g["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == "config_file" && s["loaded"] == json!(true)));

    // Invalid payloads are rejected with 400 without modifying config.toml.
    let bad_toml = u
        .req(
            "POST",
            "/api/config",
            Some(r#"{"raw":"[ui\nbad","format":"toml"}"#),
            400,
        )
        .await;
    assert!(bad_toml["error"].as_str().is_some());
    let bad_port = u
        .req(
            "POST",
            "/api/config",
            Some(r#"{"config":{"ui":{"port":0}}}"#),
            400,
        )
        .await;
    assert!(bad_port["error"].as_str().unwrap().contains("port"));

    // Valid structured save updates fields and preserves [REDACTED] secrets on disk.
    let mut next_cfg = g["config"].clone();
    next_cfg["swarm"]["max_workers"] = json!(8);
    next_cfg["ui"]["stale_after_secs"] = json!(90);
    let saved = u
        .req(
            "POST",
            "/api/config",
            Some(&serde_json::to_string(&json!({ "config": next_cfg })).unwrap()),
            200,
        )
        .await;
    assert_eq!(saved["ok"], json!(true));
    assert_eq!(saved["config"]["swarm"]["max_workers"], json!(8));
    assert_eq!(saved["config"]["swarm"]["api_key"], json!("[REDACTED]"));

    let disk_after = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(disk_after.contains("max_workers = 8"));
    assert!(
        disk_after.contains("sk-swarm-secret-123"),
        "secret clobbered: {disk_after}"
    );
    assert!(
        disk_after.contains("ui-secret-token"),
        "auth_token clobbered: {disk_after}"
    );

    // PUT /api/config with raw TOML also works.
    let raw_put = u
        .req(
            "PUT",
            "/api/config",
            Some(&serde_json::to_string(&json!({
                "raw": "[ui]\nauth_token = \"[REDACTED]\"\nstale_after_secs = 120\n\n[swarm]\napi_key = \"[REDACTED]\"\nmax_workers = 6\n",
                "format": "toml"
            })).unwrap()),
            200,
        )
        .await;
    assert_eq!(raw_put["config"]["swarm"]["max_workers"], json!(6));
    assert_eq!(raw_put["config"]["ui"]["stale_after_secs"], json!(120));
    let disk_after_put = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(disk_after_put.contains("sk-swarm-secret-123"));

    // GET /api/config exposes ALL supported sections & schema fields even when unset/default.
    let g_all = u.req("GET", "/api/config", None, 200).await;
    for sec in [
        "store", "stores", "ui", "upgrade", "plugins", "skills", "models", "swarm", "agents",
        "deploy", "roles",
    ] {
        assert!(
            g_all["config"].get(sec).is_some(),
            "missing section {sec} in /api/config: {g_all}"
        );
    }
    assert!(g_all["config"]["ui"].get("shortcuts").is_some());
    assert!(g_all["config"]["ui"].get("feedback").is_some());
    assert!(g_all["config"]["ui"].get("developer_mode").is_some());
    let schema_secs: Vec<&str> = g_all["schema"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["section"].as_str())
        .collect();
    for expected in [
        "store",
        "stores",
        "ui",
        "ui.shortcuts",
        "ui.feedback",
        "upgrade",
        "plugins",
        "skills",
        "models",
        "models.policy",
        "models.retry",
        "models.entries",
        "swarm",
        "agents",
        "deploy",
        "roles",
    ] {
        assert!(
            schema_secs.contains(&expected),
            "missing schema section {expected}: {schema_secs:?}"
        );
    }

    u.end().await;

    // Server without config_path exposes runtime view and rejects writes cleanly.
    let u_ro = Ui::start_cfg("cfg_ro.db", |c| c).await;
    let gro = u_ro.req("GET", "/api/config", None, 200).await;
    assert_eq!(gro["writable"], json!(false));
    u_ro.req(
        "POST",
        "/api/config",
        Some(r#"{"config":{"ui":{"poll_ms":250}}}"#),
        400,
    )
    .await;
    u_ro.end().await;

    // Regression: runtime-only auth_token does NOT fabricate ui.auth_token="[REDACTED]" in config.toml.
    let empty_cfg = tmp.path().join("runtime_auth_config.toml");
    let u_auth = Ui::start_cfg("cfg_runtime_auth.db", |mut c| {
        c.config_path = Some(empty_cfg.clone());
        c.auth_token = Some("env-secret".into());
        c
    })
    .await;
    let auth_hdr = [("Authorization", "Bearer env-secret")];
    let g_auth_res = u_auth.http("GET", "/api/config", &auth_hdr, None).await;
    assert_eq!(g_auth_res.status, 200);
    let g_auth: serde_json::Value = serde_json::from_str(g_auth_res.body()).unwrap();
    assert_eq!(g_auth["runtime_summary"]["auth_configured"], json!(true));
    assert!(g_auth["config"]["ui"].get("auth_token").is_none());

    let save_auth_res = u_auth
        .http(
            "POST",
            "/api/config",
            &auth_hdr,
            Some(&serde_json::to_string(&json!({ "config": g_auth["config"] })).unwrap()),
        )
        .await;
    assert_eq!(save_auth_res.status, 200);
    let disk_empty = std::fs::read_to_string(&empty_cfg).unwrap();
    assert!(
        !disk_empty.contains("auth_token") && !disk_empty.contains("[REDACTED]"),
        "runtime-only auth_token leaked into config.toml: {disk_empty}"
    );

    // Unresolved [REDACTED] placeholder when no secret exists on disk is rejected with 400.
    let bad_redact = u_auth
        .http(
            "POST",
            "/api/config",
            &auth_hdr,
            Some(r#"{"config":{"ui":{"auth_token":"[REDACTED]"}}}"#),
        )
        .await;
    assert_eq!(bad_redact.status, 400);

    // validate_only parses TOML cleanly without mutating config.toml on disk.
    let dry_res = u_auth
        .http(
            "POST",
            "/api/config",
            &auth_hdr,
            Some(
                r#"{"raw":"[ui]\nstale_after_secs = 333\n","format":"toml","validate_only":true}"#,
            ),
        )
        .await;
    assert_eq!(dry_res.status, 200);
    let dry_json: serde_json::Value = serde_json::from_str(dry_res.body()).unwrap();
    assert_eq!(dry_json["validated"], json!(true));
    assert_eq!(dry_json["config"]["ui"]["stale_after_secs"], json!(333));
    assert!(!std::fs::read_to_string(&empty_cfg).unwrap().contains("333"));

    u_auth.end().await;
}

#[tokio::test]
async fn sse_reconnect_and_401_auth_recovery() {
    let tok = "reconnect-secret-tok";
    let (_tmp, db, _store) = open_store("reconnect.db");
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.allow_remote = true;
    cfg.auth_token = Some(tok.into());
    cfg.poll_ms = 20;
    let srv1 = start_server(cfg).await.unwrap();
    let addr = srv1.addr();
    let port = addr.port();
    let cookie_hdr = format!("imp_ui_auth={tok}");

    // 1. Hermetic checks: canonical `/` serves nonced Workbench shell behind auth cookie (and
    //    `/guardrails` requires auth then redirects `303 -> /?view=guardrails`), while
    //    `@imp/core/host/sse_worker.js` probes `/api/auth/status` on SSE close.
    let unauth_gr = raw_http(addr, "GET", "/guardrails", &[], None).await;
    assert_eq!(unauth_gr.status, 401);
    assert!(unauth_gr.body().contains("/api/auth/login"));
    let auth_gr = raw_http(
        addr,
        "GET",
        "/guardrails",
        &[("Cookie", cookie_hdr.as_str())],
        None,
    )
    .await;
    assert_eq!(auth_gr.status, 303);
    assert_eq!(
        find_header(&auth_gr.headers, "location"),
        Some("/?view=guardrails")
    );
    let html_resp = raw_http(addr, "GET", "/", &[("Cookie", cookie_hdr.as_str())], None).await;
    assert_eq!(html_resp.status, 200);
    check_html(
        html_resp.body(),
        r#"<meta name="imp-asset-manifest" ;; <script type="importmap" nonce=" ;; <div id="imp-root" data-imp-shell="mvp"></div> ;; id="imp-mvp-plugins""#,
        "",
    );
    let mhash = &impromptu_ui::asset_pack::embedded_asset_manifest().asset_manifest_hash;
    let sse_worker_resp = raw_http(
        addr,
        "GET",
        &format!("/assets/{mhash}/ui/core/host/sse_worker.js"),
        &[],
        None,
    )
    .await;
    assert_eq!(sse_worker_resp.status, 200);
    assert_eq!(
        find_header(&sse_worker_resp.headers, "access-control-allow-origin"),
        None,
        "host-only core module must withhold wildcard CORS from opaque-origin frames"
    );
    assert_eq!(
        find_header(&sse_worker_resp.headers, "cross-origin-resource-policy"),
        Some("same-origin"),
    );
    for host_asset in ["ui/core/host/client.js", "ui/core/sw.js"] {
        let opt = raw_http(
            addr,
            "OPTIONS",
            &format!("/assets/{mhash}/{host_asset}"),
            &[("Origin", "null")],
            None,
        )
        .await;
        assert_eq!(opt.status, 204, "OPTIONS {host_asset}");
        assert_eq!(find_header(&opt.headers, "access-control-allow-origin"), None, "{host_asset}");
        assert_eq!(
            find_header(&opt.headers, "cross-origin-resource-policy"),
            Some("same-origin"),
            "{host_asset}"
        );
    }
    check_html(
        sse_worker_resp.body(),
        "/api/events ;; /api/auth/status ;; auth_required",
        "",
    );

    // Capture initial boot_id over /api/events, restart server on same port, and verify new boot_id.
    let mut sse1 =
        SseConn::connect_with_headers(addr, "/api/events", &[("Cookie", cookie_hdr.as_str())])
            .await
            .unwrap();
    let ready1 = sse1
        .until(
            3,
            |b| {
                b.split_once("event: ready")
                    .is_some_and(|(_, rest)| rest.contains("\n\n"))
            },
            "ready1",
        )
        .await;
    drop(sse1);
    let boot1 = ready1
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .and_then(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .and_then(|v| v["boot_id"].as_str().map(str::to_string))
        .expect("missing boot_id on initial ready");

    srv1.shutdown().await;
    let mut cfg2 = ServerConfig::new(&db).with_embedded_plugin_assets([
        impromptu_ui::EmbeddedPluginAssetPack {
            plugin: "workbench",
            assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
        },
    ]);
    cfg2.port = port;
    cfg2.allow_remote = true;
    cfg2.auth_token = Some(tok.into());
    cfg2.poll_ms = 20;
    let srv2 = start_server(cfg2).await.unwrap();
    let mut sse2 =
        SseConn::connect_with_headers(addr, "/api/events", &[("Cookie", cookie_hdr.as_str())])
            .await
            .unwrap();
    let ready2 = sse2
        .until(
            3,
            |b| {
                b.split_once("event: ready")
                    .is_some_and(|(_, rest)| rest.contains("\n\n"))
            },
            "ready2",
        )
        .await;
    drop(sse2);
    let boot2 = ready2
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .and_then(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .and_then(|v| v["boot_id"].as_str().map(str::to_string))
        .expect("missing boot_id on restarted ready");
    assert_ne!(boot1, boot2, "restarted server should emit a fresh boot_id");

    // 2. Real headless Chrome CDP test (when Chrome + Node >=22 WebSocket are available):
    //    proves live EventSource reconnect across server downtime/restart AND clean Sign-In reload on 401.
    let _has_node_ws = cdp_node_has_websocket();
    if let Some(chrome_path) = cdp_chrome_bin() {
        if _has_node_ws {
            let srv_slot = std::sync::Arc::new(tokio::sync::Mutex::new(Some(srv2)));
            let ctrl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ctrl_port = ctrl.local_addr().unwrap().port();
            let db_ctrl = db.clone();
            let srv_slot_c = srv_slot.clone();
            let ctrl_task = tokio::spawn(async move {
                for _ in 0..4 {
                    let Ok((mut sock, _)) = ctrl.accept().await else {
                        break;
                    };
                    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
                    let mut line = String::new();
                    let mut r = BufReader::new(&mut sock);
                    let _ = r.read_line(&mut line).await;
                    let cmd = line.trim().to_string();
                    if cmd == "stop" {
                        let s = srv_slot_c.lock().await.take();
                        if let Some(s) = s {
                            s.shutdown().await;
                        }
                        let _ = sock.write_all(b"stopped\n").await;
                    } else if cmd == "start" {
                        let mut c = ServerConfig::new(&db_ctrl).with_embedded_plugin_assets([
                            impromptu_ui::EmbeddedPluginAssetPack {
                                plugin: "workbench",
                                assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
                            },
                        ]);
                        c.port = port;
                        c.allow_remote = true;
                        c.auth_token = Some(tok.into());
                        c.poll_ms = 20;
                        let s = start_server(c).await.unwrap();
                        *srv_slot_c.lock().await = Some(s);
                        let _ = sock.write_all(b"started\n").await;
                    }
                }
            });

            let js = r#"
const fs = require('fs');
const net = require('net');
const os = require('os');
const path = require('path');
const { spawn } = require('child_process');

const [url, ctrlPortStr] = process.argv.slice(1);
const ctrlPort = Number(ctrlPortStr);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const sendCtrl = (cmd) => new Promise((resolve, reject) => {
  const s = net.createConnection(ctrlPort, '127.0.0.1', () => s.write(cmd + '\n'));
  let buf = '';
  s.on('data', (d) => { buf += d.toString(); if (buf.includes('\n')) { s.end(); resolve(buf.trim()); } });
  s.on('error', reject);
});

(async () => {
  const tmpRoot = process.env.SWARM_TMP_ROOT || (process.env.TEST_TMPDIR ? os.tmpdir() : '/tmp/swarm-' + process.getuid());
  fs.mkdirSync(tmpRoot, { recursive: true });
  const udir = fs.mkdtempSync(path.join(tmpRoot, 'imp-cdp-'));
  const chromeBin = process.env.IMP_CHROME_BIN || process.env.CHROME_BIN || '/usr/bin/google-chrome';
  const chrome = spawn(chromeBin, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--window-size=1280,800',
    `--user-data-dir=${udir}`, '--remote-debugging-port=0', url,
  ], { stdio: 'ignore' });
  let ws = null;
  let timer = null;
  try {
    const run = async () => {
      let wsUrl = null;
      for (let i = 0; i < 40; i++) {
        await sleep(150);
        try {
          const portCdp = fs.readFileSync(path.join(udir, 'DevToolsActivePort'), 'utf8').split(/\r?\n/)[0].trim();
          const targets = await (await fetch(`http://127.0.0.1:${portCdp}/json`)).json();
          const page = targets.find((t) => t.type === 'page' && (t.url || '').includes('127.0.0.1')) || targets.find((t) => t.type === 'page');
          if (page) { wsUrl = page.webSocketDebuggerUrl; break; }
        } catch {}
      }
      if (!wsUrl) throw new Error('Chrome DevToolsActivePort not ready');

      ws = new WebSocket(wsUrl);
      await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
      let mid = 0;
      const pending = new Map();
      ws.onmessage = (ev) => {
        const m = JSON.parse(String(ev.data));
        if (m.id && pending.has(m.id)) {
          const p = pending.get(m.id);
          pending.delete(m.id);
          m.error ? p.rej(new Error(JSON.stringify(m.error))) : p.res(m.result || {});
        }
      };
      const call = (method, params = {}) => new Promise((res, rej) => {
        const id = ++mid;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
      const evalJs = async (expression) => (await call('Runtime.evaluate', { expression, returnByValue: true }))?.result?.value;

      await call('Page.enable');
      await call('Runtime.enable');
      await call('Network.enable');
      const curHref = await evalJs('location.href');
      if (!String(curHref || '').includes('127.0.0.1')) {
        await call('Page.navigate', { url });
      }

      // A. Initial connection mounts canonical Workbench at `/` and reaches "live".
      const phaseExpr = "window.__impWorkbench?.state?.sync?.value?.phase || ''";
      let st = '';
      for (let i = 0; i < 40; i++) { st = await evalJs(phaseExpr); if (st === 'live') break; await sleep(150); }
      if (st !== 'live') throw new Error(`initial status not live: ${st}`);

      // B. Stop server -> UI shows reconnecting, then restart -> UI automatically recovers to "live".
      if ((await sendCtrl('stop')) !== 'stopped') throw new Error('stop failed');
      for (let i = 0; i < 40; i++) { st = await evalJs(phaseExpr); if (st === 'reconnecting') break; await sleep(150); }
      if (st !== 'reconnecting') throw new Error(`expected reconnecting when down, got: ${st}`);

      if ((await sendCtrl('start')) !== 'started') throw new Error('start failed');
      for (let i = 0; i < 110; i++) { st = await evalJs(phaseExpr); if (st === 'live') break; await sleep(150); }
      if (st !== 'live') throw new Error(`did not recover to live after server restart: ${st}`);

      // C. Clear cookies (simulating auth loss) and bounce server so real EventSource hits 401 ->
      //    page must automatically reload to Sign-In (#tok) instead of wedging at "reconnecting".
      await call('Network.clearBrowserCookies');
      if ((await sendCtrl('stop')) !== 'stopped') throw new Error('stop2 failed');
      if ((await sendCtrl('start')) !== 'started') throw new Error('start2 failed');
      let loginOk = false;
      for (let i = 0; i < 80; i++) { loginOk = Boolean(await evalJs("Boolean(document.getElementById('tok'))")); if (loginOk) break; await sleep(150); }
      if (!loginOk) throw new Error('expected automatic reload to Sign-In form (#tok) after EventSource 401');
    };
    const timeout = new Promise((_, rej) => {
      timer = setTimeout(() => rej(new Error('[cdp] internal 35s timeout')), 35000);
      timer.unref();
    });
    await Promise.race([run(), timeout]);
  } finally {
    if (timer) clearTimeout(timer);
    if (ws) try { ws.close(); } catch {}
    chrome.kill('SIGKILL');
    await new Promise((r) => chrome.once('exit', r));
    try { fs.rmSync(udir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch {}
  }
})().catch((e) => { console.error(e); process.exit(1); });
"#;
            let out = tokio::process::Command::new(cdp_node_bin())
                .env("IMP_CHROME_BIN", &chrome_path)
                .env("CHROME_BIN", &chrome_path)
                .arg("-e")
                .arg(js)
                .arg(format!("http://127.0.0.1:{port}/?token={tok}"))
                .arg(ctrl_port.to_string())
                .output()
                .await
                .expect("spawn node CDP runner");
            assert!(
                out.status.success(),
                "CDP reconnect test failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            ctrl_task.abort();
            let rem = srv_slot.lock().await.take();
            if let Some(s) = rem {
                s.shutdown().await;
            }
        } else {
            srv2.shutdown().await;
        }
    } else {
        srv2.shutdown().await;
    }
}

#[tokio::test] // allow_core_test
async fn ui_services_init_surfaces_non_fatal_diagnostics_in_state_and_config() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("store.db");
    let valid_plug = dir.path().join("valid_ui_ops");
    std::fs::create_dir_all(&valid_plug).unwrap();
    std::fs::write(valid_plug.join("plugin.toml"), "name = \"valid_ui_ops\"\n").unwrap();

    let broken_plug = dir.path().join("broken_ui_ops");
    std::fs::create_dir_all(&broken_plug).unwrap();
    std::fs::write(broken_plug.join("plugin.toml"), "invalid = [toml\n").unwrap();

    let missing_skills = dir.path().join("missing_skills_dir");
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        format!(
            "[skills]\npaths = [\"{}\"]\n\n[plugins]\npaths = [\"{}\", \"{}\"]\n\n[models]\nretry = \"not_a_number\"\n",
            missing_skills.display(),
            valid_plug.display(),
            broken_plug.display(),
        ),
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db).with_config_path(&cfg_path);
    cfg.port = 0;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    for ep in ["/api/state", "/api/state?stores=all", "/api/config"] {
        let res = raw_http(addr, "GET", ep, &[], None).await;
        assert_eq!(res.status, 200, "expected 200 on {ep}: {}", res.body());
        let body: serde_json::Value = serde_json::from_str(res.body()).unwrap();
        let diags = body["diagnostics"]
            .as_array()
            .unwrap_or_else(|| panic!("expected diagnostics[] in {ep}: {body}"));
        let codes: Vec<&str> = diags.iter().filter_map(|d| d["code"].as_str()).collect();
        assert!(
            codes.contains(&"plugin_manifest_invalid"),
            "{ep} missing plugin_manifest_invalid: {codes:?}"
        );
        assert!(
            codes.contains(&"skill_path_missing"),
            "{ep} missing skill_path_missing: {codes:?}"
        );
        assert!(
            codes.contains(&"models_config_invalid"),
            "{ep} missing models_config_invalid: {codes:?}"
        );
        if ep != "/api/config" {
            let plugins = body["plugins"].as_array().unwrap();
            assert!(
                plugins.iter().any(|p| p["name"] == "valid_ui_ops"),
                "valid sibling plugin should still seed in {ep}: {plugins:?}"
            );
        }
    }

    srv.shutdown().await;
}

#[tokio::test]
async fn http_api_enforces_roster_admin_and_rejects_agent_or_store_principal_spoofing() {
    let (_tmp, db, store) = open_store("rbac_http.db");
    let human = impromptu_store::human_caller();
    impromptu_swarm::actor_upsert(
        &store,
        &human,
        impromptu_swarm::ActorUpsertReq {
            id: Some("agent:lead".into()),
            tags: vec!["actor".into(), "agent".into(), "role:lead".into()],
            spec: Some(json!({"model": "m1"})),
            ..Default::default()
        },
    )
    .unwrap();
    impromptu_swarm::actor_upsert(
        &store,
        &human,
        impromptu_swarm::ActorUpsertReq {
            id: Some("agent:worker1".into()),
            tags: vec!["actor".into(), "agent".into(), "role:worker".into()],
            spec: Some(json!({"model": "m1"})),
            ..Default::default()
        },
    )
    .unwrap();

    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.poll_ms = 20;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let hdr_store = [
        ("Content-Type", "application/json"),
        ("X-Impromptu-Principal", "store"),
    ];
    let hdr_agent = [
        ("Content-Type", "application/json"),
        ("X-Impromptu-Principal", "agent:worker1"),
    ];
    let hdr_untrusted = [
        ("Content-Type", "application/json"),
        ("X-Impromptu-Provenance", "untrusted_data"),
    ];
    let hdr_human = [("Content-Type", "application/json")];

    let commit_spawn_json = serde_json::to_string(&json!({
        "ops": [impromptu_store::CommitOp::EmitEvent {
            kind: "agent.spawn".into(),
            actor: "human".into(),
            target: "supervisor:lead".into(),
            payload: json!({}),
        }]
    }))
    .unwrap();
    let commit_put_actor_json = serde_json::to_string(&json!({
        "ops": [impromptu_store::CommitOp::PutNode {
            id: Some("agent:worker1".into()),
            tags: vec!["actor".into(), "agent".into()],
            owner: "agent:worker1".into(),
            body: json!({"spec": {"model": "m2"}}),
        }]
    }))
    .unwrap();
    let commit_forge_owner_json = serde_json::to_string(&json!({
        "ops": [impromptu_store::CommitOp::PutNode {
            id: Some("note:forged".into()),
            tags: vec!["note".into()],
            owner: "human:owner".into(),
            body: json!({"text": "forged"}),
        }]
    }))
    .unwrap();
    let commit_forge_elev_json = serde_json::to_string(&json!({
        "ops": [impromptu_store::CommitOp::TablePut {
            table: "elevations".into(),
            pk: impromptu_store::SqlVal::Text("elev-1".into()),
            actor: "agent:worker1".into(),
            values: std::collections::BTreeMap::from([
                ("id".into(), impromptu_store::SqlVal::Text("elev-1".into())),
                ("principal".into(), impromptu_store::SqlVal::Text("agent:worker1".into())),
                ("initiating_principal".into(), impromptu_store::SqlVal::Text("human:owner".into())),
                ("power_group".into(), impromptu_store::SqlVal::Text("roster_admin".into())),
                ("scopes".into(), impromptu_store::SqlVal::Json(json!([]))),
                ("reason".into(), impromptu_store::SqlVal::Text("x".into())),
                ("status".into(), impromptu_store::SqlVal::Text("active".into())),
                ("ttl_ms".into(), impromptu_store::SqlVal::Int(60_000)),
                ("requested_by".into(), impromptu_store::SqlVal::Text("agent:worker1".into())),
                ("approved_by".into(), impromptu_store::SqlVal::Text("human:owner".into())),
                ("created_at".into(), impromptu_store::SqlVal::Int(1)),
                ("approved_at".into(), impromptu_store::SqlVal::Int(1)),
                ("expires_at".into(), impromptu_store::SqlVal::Int(i64::MAX / 2)),
            ]),
            silent: false,
        }]
    }))
    .unwrap();

    // Spoofing reserved `store` principal fails with 403 across endpoints.
    for (method, path, body) in [
        ("POST", "/api/workers", Some(r#"{"role":"worker"}"#)),
        ("POST", "/api/agents/worker1/stop", Some("{}")),
        ("POST", "/api/agents/worker1/resume", Some("{}")),
        (
            "POST",
            "/api/event",
            Some(r#"{"kind":"agent.spawn","target":"supervisor:lead"}"#),
        ),
        ("POST", "/api/commit", Some(commit_spawn_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_store, body).await;
        assert_eq!(r.status, 403, "{method} {path} store spoof: {}", r.body());
    }

    // Non-owner agent header is denied (403) on all Tier-3 roster/model/config/node/tag/elevation endpoints.
    for (method, path, body) in [
        ("POST", "/api/workers", Some(r#"{"role":"worker"}"#)),
        ("POST", "/api/agents/worker1/stop", Some("{}")),
        ("POST", "/api/agents/worker1/resume", Some("{}")),
        (
            "POST",
            "/api/agents/worker1/model",
            Some(r#"{"model":"m2"}"#),
        ),
        ("DELETE", "/api/agents/worker1", None),
        ("POST", "/api/models/refresh", Some("{}")),
        (
            "POST",
            "/api/event",
            Some(r#"{"kind":"agent.spawn","target":"supervisor:lead"}"#),
        ),
        (
            "POST",
            "/api/event",
            Some(r#"{"kind":"Agent.Spawn","target":"supervisor:lead"}"#),
        ),
        (
            "POST",
            "/api/event",
            Some(r#"{"kind":"MODEL.SWAP","target":"*","payload":{"model":"m2"}}"#),
        ),
        (
            "POST",
            "/api/node",
            Some(r#"{"id":"agent:evil","tags":["actor","agent"],"body":{"spec":{"model":"m2"}}}"#),
        ),
        (
            "POST",
            "/api/node",
            Some(
                r#"{"id":"agent:worker1","tags":["actor","agent"],"body":{"spec":{"model":"m2"}}}"#,
            ),
        ),
        ("DELETE", "/api/nodes/agent:worker1", None),
        (
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_id":"agent:worker1","add":["model:m2"]}"#),
        ),
        (
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_ids":["agent:worker1"],"add":["model:m2"]}"#),
        ),
        (
            "POST",
            "/api/tags/merge",
            Some(r#"{"from":"a","into":"b"}"#),
        ),
        (
            "POST",
            "/api/config",
            Some(r#"{"raw":"[ui]\ndeveloper_mode = true\n"}"#),
        ),
        ("POST", "/api/commit", Some(commit_put_actor_json.as_str())),
        (
            "POST",
            "/api/commit",
            Some(commit_forge_owner_json.as_str()),
        ),
        ("POST", "/api/commit", Some(commit_forge_elev_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_agent, body).await;
        assert_eq!(
            r.status,
            403,
            "{method} {path} agent call must return 403: {}",
            r.body()
        );
    }

    // UntrustedData provenance header is denied (403) across HTTP mutation endpoints even without agent principal.
    for (method, path, body) in [
        ("POST", "/api/workers", Some(r#"{"role":"worker"}"#)),
        (
            "POST",
            "/api/agents/worker1/model",
            Some(r#"{"model":"m2"}"#),
        ),
        (
            "POST",
            "/api/node",
            Some(r#"{"tags":["note"],"body":{"message":"hi"}}"#),
        ),
        ("DELETE", "/api/nodes/agent:worker1", None),
        (
            "POST",
            "/api/tags/apply",
            Some(r#"{"node_id":"agent:worker1","add":["x"]}"#),
        ),
        (
            "POST",
            "/api/tags/merge",
            Some(r#"{"from":"a","into":"b"}"#),
        ),
        (
            "POST",
            "/api/config",
            Some(r#"{"raw":"[ui]\ndeveloper_mode = true\n"}"#),
        ),
        (
            "POST",
            "/api/event",
            Some(r#"{"kind":"note.created","target":"*"}"#),
        ),
        ("POST", "/api/commit", Some(commit_spawn_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_untrusted, body).await;
        assert_eq!(
            r.status,
            403,
            "{method} {path} untrusted_data call must return 403: {}",
            r.body()
        );
    }

    // Bulk action returns failed=1 with 403 per-item when invoked by non-owner agent.
    let bulk_agent = raw_http(
        addr,
        "POST",
        "/api/agents/bulk",
        &hdr_agent,
        Some(r#"{"action":"stop","targets":[{"agent_id":"worker1"}]}"#),
    )
    .await;
    assert_eq!(bulk_agent.status, 200, "{}", bulk_agent.body());
    let bulk_v: serde_json::Value = serde_json::from_str(bulk_agent.body()).unwrap();
    assert_eq!(bulk_v["ok"], false);
    assert_eq!(bulk_v["failed"], 1);
    assert_eq!(bulk_v["results"][0]["status"], 403);

    // Authenticated human UI session (no X-Impromptu-Principal narrowing) succeeds.
    let ok_model = raw_http(
        addr,
        "POST",
        "/api/agents/worker1/model",
        &hdr_human,
        Some(r#"{"model":"m2"}"#),
    )
    .await;
    assert_eq!(ok_model.status, 200, "human /model: {}", ok_model.body());
    let ok_stop = raw_http(
        addr,
        "POST",
        "/api/agents/worker1/stop",
        &hdr_human,
        Some("{}"),
    )
    .await;
    assert_eq!(ok_stop.status, 202, "human /stop: {}", ok_stop.body());
    let ok_resume = raw_http(
        addr,
        "POST",
        "/api/agents/worker1/resume",
        &hdr_human,
        Some("{}"),
    )
    .await;
    assert_eq!(ok_resume.status, 202, "human /resume: {}", ok_resume.body());
    let resume_json: serde_json::Value = serde_json::from_str(ok_resume.body()).unwrap();
    assert_eq!(resume_json["event"]["kind"], "agent.start");
    assert_eq!(resume_json["event"]["payload"]["resume"], true);

    srv.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_first_sync_sse_hello_resync_commit_dedupe_patch_snapshot_and_ops_status() {
    use impromptu_store::{human_caller, sha256_hex_json, Caller, OpCompletion, OpReserveResult};

    fn parse_sse_events(raw: &str) -> Vec<(String, serde_json::Value)> {
        let mut out = Vec::new();
        for block in raw.split("\n\n") {
            let mut ev = String::new();
            let mut data = String::new();
            for line in block.lines() {
                if let Some(rest) = line.strip_prefix("event:") {
                    ev = rest.trim().to_string();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(rest.trim());
                }
            }
            if !ev.is_empty() && !data.is_empty() {
                if let Ok(v) = serde_json::from_str(&data) {
                    out.push((ev, v));
                }
            }
        }
        out
    }

    let u = Ui::start_cfg("local_first_sync", |c| c).await;

    // 1. SSE opens with `event: hello` (store_uid, schema_version, head_seq, events_floor_seq,
    //    max_gap=2000, boot_id, ui_version) before `event: ready`.
    let mut live_sse = SseConn::connect(u.addr, "/api/events?store_id=default")
        .await
        .unwrap();
    let open_buf = live_sse
        .until(
            3,
            |b| {
                b.split_once("event: ready")
                    .is_some_and(|(_, rest)| rest.contains("\n\n"))
            },
            "hello+ready",
        )
        .await;
    let frames = parse_sse_events(&open_buf);
    assert!(
        frames.len() >= 2,
        "expected hello + ready frames, got: {open_buf}"
    );
    assert_eq!(frames[0].0, "hello");
    assert_eq!(frames[1].0, "ready");
    let hello = &frames[0].1;
    let store_uid = hello["store_uid"].as_str().unwrap().to_string();
    let boot_id = hello["boot_id"].as_str().unwrap().to_string();
    let schema_version = hello["schema_version"].as_u64().unwrap();
    assert_eq!(store_uid.len(), 32);
    assert_eq!(hello["store_id"], "default");
    assert!(schema_version >= 1);
    assert!(u.store.sync_meta().unwrap().schema_version >= schema_version);
    assert_eq!(hello["events_floor_seq"], 0);
    assert_eq!(hello["max_gap"], 2_000);
    assert!(!boot_id.is_empty());
    assert!(!hello["ui_version"].as_str().unwrap_or("").is_empty());

    // 2. POST /api/commit with client_op_id + create-if-absent PatchNode: single commit, echoed
    //    client_op_id on SSE delta, exact idempotent retry, 409 mismatch, cross-caller isolation.
    let create_body = serde_json::json!({
        "client_op_id": "op-0194-create",
        "preconditions": [{ "NodeVersion": { "id": "sync-card-1", "expected": 0 } }],
        "ops": [{
            "PatchNode": {
                "id": "sync-card-1",
                "patch": {
                    "title": "v1",
                    "keep": "untouched",
                    "obsolete": true,
                    "nested": { "a": 1, "b": 2 }
                }
            }
        }]
    })
    .to_string();
    let c1: serde_json::Value = u.req("POST", "/api/commit", Some(&create_body), 200).await;
    let seq1 = c1["head_seq"].as_u64().unwrap();
    assert_eq!(c1["client_op_id"], "op-0194-create");
    assert_eq!(c1["nodes"][0]["version"], 1);
    assert_eq!(c1["events"][0]["client_op_id"], "op-0194-create");

    // Live SSE delta echoes client_op_id.
    let delta_buf = live_sse
        .until(
            3,
            |b| b.contains("op-0194-create") && b.ends_with("\n\n"),
            "sse client_op_id echo",
        )
        .await;
    let delta_ev = parse_sse_events(&delta_buf)
        .into_iter()
        .find(|(k, v)| k == "store_event" && v["target"] == "sync-card-1")
        .expect("store_event for sync-card-1")
        .1;
    assert_eq!(delta_ev["seq"], seq1);
    assert_eq!(delta_ev["client_op_id"], "op-0194-create");

    // Exact retry returns original seq with deduped=true and appends zero events.
    let c1_dup: serde_json::Value = u.req("POST", "/api/commit", Some(&create_body), 200).await;
    assert_eq!(c1_dup["head_seq"], seq1);
    assert_eq!(c1_dup["deduped"], true);
    assert_eq!(u.store.head_seq().unwrap(), seq1);

    // Same client_op_id with mutated payload -> 409 E_IDEMPOTENCY_MISMATCH.
    let mismatch_body = serde_json::json!({
        "client_op_id": "op-0194-create",
        "ops": [{ "PatchNode": { "id": "sync-card-1", "patch": { "title": "other" } } }]
    })
    .to_string();
    let mm: serde_json::Value = u
        .req("POST", "/api/commit", Some(&mismatch_body), 409)
        .await;
    assert_eq!(mm["code"], "E_IDEMPOTENCY_MISMATCH");

    // Different caller principal reusing "op-0194-create" is isolated and cannot see human's op.
    let peer_hdr = [("X-Impromptu-Principal", "agent:peer1")];
    let peer_probe_before =
        raw_http(u.addr, "GET", "/api/ops/op-0194-create", &peer_hdr, None).await;
    assert_eq!(
        peer_probe_before.status,
        404,
        "{}",
        peer_probe_before.body()
    );
    let peer_commit = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &peer_hdr,
        Some(
            &serde_json::json!({
                "client_op_id": "op-0194-create",
                "preconditions": [{ "NodeVersion": { "id": "peer-doc", "expected": 0 } }],
                "ops": [{ "PutNode": { "id": "peer-doc", "tags": ["note"], "body": { "by": "peer1" } } }]
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(peer_commit.status, 200, "{}", peer_commit.body());
    let peer_c: serde_json::Value = serde_json::from_str(peer_commit.body()).unwrap();
    let seq2 = peer_c["head_seq"].as_u64().unwrap();
    assert_eq!(seq2, seq1 + 1);

    let owner_op: serde_json::Value = u.req("GET", "/api/ops/op-0194-create", None, 200).await;
    assert_eq!(
        (owner_op["status"].as_str(), owner_op["seq"].as_u64()),
        (Some("committed"), Some(seq1))
    );
    let peer_op_resp = raw_http(u.addr, "GET", "/api/ops/op-0194-create", &peer_hdr, None).await;
    assert_eq!(peer_op_resp.status, 200);
    let peer_op: serde_json::Value = serde_json::from_str(peer_op_resp.body()).unwrap();
    assert_eq!(
        (peer_op["status"].as_str(), peer_op["seq"].as_u64()),
        (Some("committed"), Some(seq2))
    );

    // Untrusted provenance is rejected 403 on PatchNode.
    let untrusted = raw_http(
        u.addr,
        "POST",
        "/api/commit",
        &[("X-Impromptu-Provenance", "untrusted_data")],
        Some(r#"{"ops":[{"PatchNode":{"id":"sync-card-1","patch":{"title":"pwn"}}}]}"#),
    )
    .await;
    assert_eq!(untrusted.status, 403);

    // 3. PatchNode merge + explicit null delete + structured 409 E_CAS_CONFLICT with server record.
    let patch_body = serde_json::json!({
        "client_op_id": "op-0194-patch",
        "preconditions": [{ "NodeVersion": { "id": "sync-card-1", "expected": 1 } }],
        "ops": [{
            "PatchNode": {
                "id": "sync-card-1",
                "patch": {
                    "title": "v2",
                    "obsolete": null,
                    "nested": { "b": null, "c": 3 }
                }
            }
        }]
    })
    .to_string();
    let patched: serde_json::Value = u.req("POST", "/api/commit", Some(&patch_body), 200).await;
    assert_eq!(patched["nodes"][0]["version"], 2);
    assert_eq!(
        patched["nodes"][0]["body"],
        serde_json::json!({
            "title": "v2",
            "keep": "untouched",
            "nested": { "a": 1, "c": 3 }
        })
    );

    let stale_body = serde_json::json!({
        "client_op_id": "op-0194-stale",
        "preconditions": [{ "NodeVersion": { "id": "sync-card-1", "expected": 1 } }],
        "ops": [{ "PatchNode": { "id": "sync-card-1", "patch": { "keep": "rebased" } } }]
    })
    .to_string();
    let conflict: serde_json::Value = u.req("POST", "/api/commit", Some(&stale_body), 409).await;
    assert_eq!(conflict["code"], "E_CAS_CONFLICT");
    assert_eq!(conflict["store_uid"], store_uid);
    assert_eq!(conflict["server_version"], 2);
    assert_eq!(conflict["server_record"]["id"], "sync-card-1");
    assert_eq!(conflict["server_record"]["version"], 2);
    assert_eq!(conflict["server_record"]["body"]["title"], "v2");

    // 4. Atomic POST /api/read single-read watermark headers & multi-read Snapshot consistency.
    let single_read = raw_http(
        u.addr,
        "POST",
        "/api/read",
        &[],
        Some(r#"{"Node":{"id":"sync-card-1"}}"#),
    )
    .await;
    assert_eq!(single_read.status, 200);
    let hdr_val = |headers: &str, name: &str| -> Option<String> {
        headers.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case(name)
                .then(|| v.trim().to_string())
        })
    };
    assert_eq!(
        hdr_val(&single_read.headers, "x-imp-store-uid").as_deref(),
        Some(store_uid.as_str())
    );
    assert_eq!(
        hdr_val(&single_read.headers, "x-imp-store-seq").and_then(|s| s.parse::<u64>().ok()),
        Some(u.store.head_seq().unwrap())
    );
    assert_eq!(
        hdr_val(&single_read.headers, "x-imp-store-floor-seq").as_deref(),
        Some("0")
    );

    // Concurrent commits while hammering POST /api/read Snapshot: zero torn (node, seq) pairs.
    let writer_addr = u.addr;
    let writer = tokio::spawn(async move {
        for k in 1..=25u64 {
            let body = serde_json::json!({
                "ops": [
                    { "PatchNode": { "id": "sync-card-1", "patch": { "counter": k } } },
                    { "PatchNode": { "id": "peer-doc", "patch": { "counter": k } } }
                ]
            })
            .to_string();
            let resp = raw_http(writer_addr, "POST", "/api/commit", &[], Some(&body)).await;
            assert_eq!(resp.status, 200, "{}", resp.body());
        }
    });
    let snap_req = serde_json::json!({
        "Snapshot": {
            "reads": [
                { "Node": { "id": "sync-card-1" } },
                { "Node": { "id": "peer-doc" } },
                { "HeadSeq": null }
            ]
        }
    })
    .to_string();
    for _ in 0..30 {
        let sr = raw_http(u.addr, "POST", "/api/read", &[], Some(&snap_req)).await;
        assert_eq!(sr.status, 200, "{}", sr.body());
        let sv: serde_json::Value = serde_json::from_str(sr.body()).unwrap();
        let snap = &sv["Snapshot"];
        let seq = snap["seq"].as_u64().unwrap();
        assert_eq!(snap["store_uid"], store_uid);
        assert_eq!(snap["results"][2]["HeadSeq"].as_u64(), Some(seq));
        assert_eq!(
            snap["results"][0]["Node"]["body"]["counter"],
            snap["results"][1]["Node"]["body"]["counter"],
            "torn /api/read snapshot at seq={seq}"
        );
        assert_eq!(
            hdr_val(&sr.headers, "x-imp-store-seq").and_then(|s| s.parse::<u64>().ok()),
            Some(seq)
        );
    }
    writer.await.unwrap();

    // 5. SSE compaction floor `gap_exceeded` vs contiguous replay, `cursor_ahead`, `store_changed`,
    //    and `schema_changed`.
    let head = u.store.head_seq().unwrap();
    let floor = head - 2;
    u.store.prune_events_through(floor).unwrap();

    // since == floor -> contiguous delta replay of (floor+1, floor+2), ZERO resync.
    let mut replay_sse = SseConn::connect(
        u.addr,
        &format!("/api/events?store_id=default&store_uid={store_uid}&since={floor}"),
    )
    .await
    .unwrap();
    let replay_buf = replay_sse
        .until(
            3,
            |b| b.contains(&format!("\"seq\":{head}")) && b.ends_with("\n\n"),
            "delta replay",
        )
        .await;
    let replay_frames = parse_sse_events(&replay_buf);
    assert!(
        !replay_frames.iter().any(|(k, _)| k == "resync"),
        "unexpected resync: {replay_buf}"
    );
    let replayed_seqs: Vec<u64> = replay_frames
        .iter()
        .filter(|(k, _)| k == "store_event")
        .filter_map(|(_, v)| v["seq"].as_u64())
        .collect();
    assert_eq!(replayed_seqs, vec![floor + 1, head]);
    assert_eq!(replay_frames[0].1["events_floor_seq"], floor);

    // Check all four resync reasons deterministically.
    for (query, expected_reason) in [
        (
            format!("/api/events?store_id=default&store_uid={store_uid}&since={}", floor - 1),
            "gap_exceeded",
        ),
        (
            format!("/api/events?store_id=default&store_uid={store_uid}&since={}", head + 50),
            "cursor_ahead",
        ),
        (
            format!("/api/events?store_id=default&store_uid=00000000000000000000000000000000&since={head}"),
            "store_changed",
        ),
        (
            format!(
                "/api/events?store_id=default&store_uid={store_uid}&schema_version={}&since={head}",
                u.store.sync_meta().unwrap().schema_version + 99
            ),
            "schema_changed",
        ),
    ] {
        let mut s = SseConn::connect(u.addr, &query).await.unwrap();
        let buf = s
            .until(
                3,
                |b| b.split_once("event: resync").is_some_and(|(_, r)| r.contains("\n\n")),
                expected_reason,
            )
            .await;
        let resync = parse_sse_events(&buf)
            .into_iter()
            .find(|(k, _)| k == "resync")
            .expect("resync frame")
            .1;
        assert_eq!(resync["reason"], expected_reason, "query={query} frame={resync}");
        assert_eq!(resync["head_seq"], head);
        assert_eq!(resync["events_floor_seq"], floor);
        assert_eq!(resync["store_uid"], store_uid);
    }

    // 5b. Selective mid-range compaction (deletes `sel_base + 2` while retaining `sel_base + 1`
    //     and `sel_base + 3`, advancing `events_floor_seq = sel_base + 2`) must still emit
    //     `resync(reason = "gap_exceeded")` for `since = sel_base` and replay contiguously for
    //     `since = sel_base + 2`.
    let sel_base = u.store.head_seq().unwrap();
    for (kind, idx) in [("sync.keep", 1), ("sync.drop", 2), ("sync.keep", 3)] {
        u.store
            .commit_as(
                &human_caller(),
                &[],
                &[impromptu_store::CommitOp::EmitEvent {
                    kind: kind.into(),
                    target: "node:sync:patch-1".into(),
                    actor: human_caller().principal,
                    payload: serde_json::json!({ "idx": idx }),
                }],
            )
            .unwrap();
    }
    #[cfg(not(split_store_sqlite))]
    let events_deleted = impromptu_store::SqliteBackend::open(&u.db)
        .unwrap()
        .compact(&impromptu_store::sqlite::CompactOptions {
            event_kind: Some("sync.drop".into()),
            ..Default::default()
        })
        .unwrap()
        .events_deleted;
    #[cfg(split_store_sqlite)]
    let events_deleted = {
        let out =
            std::process::Command::new(std::env::var("IMP_STORE_CLI").expect("IMP_STORE_CLI"))
                .args(["--json", "--store"])
                .arg(&u.db)
                .args(["compact", "--event-kind", "sync.drop"])
                .output()
                .unwrap();
        assert!(out.status.success(), "store_cli compact failed: {:?}", out);
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        v["compact"]["events_deleted"].as_u64().unwrap() as usize
    };
    assert_eq!(events_deleted, 1);
    assert_eq!(u.store.sync_meta().unwrap().events_floor_seq, sel_base + 2);
    let mut s_sel = SseConn::connect(
        u.addr,
        &format!("/api/events?store_id=default&store_uid={store_uid}&since={sel_base}"),
    )
    .await
    .unwrap();
    let sel_buf = s_sel
        .until(
            3,
            |b| {
                b.split_once("event: resync")
                    .is_some_and(|(_, r)| r.contains("\n\n"))
            },
            "selective compaction gap_exceeded",
        )
        .await;
    let sel_resync = parse_sse_events(&sel_buf)
        .into_iter()
        .find(|(k, _)| k == "resync")
        .expect("selective resync")
        .1;
    assert_eq!(sel_resync["reason"], "gap_exceeded");
    assert_eq!(sel_resync["events_floor_seq"], sel_base + 2);
    assert_eq!(sel_resync["head_seq"], sel_base + 3);

    // 6. GET /api/ops/{client_op_id}: pending (same boot_id), rejected, and unknown (prior boot_id
    //    crashed mid-one-way-action; widget action endpoint refuses to silently re-execute).
    let owner = human_caller();
    let p_hash = sha256_hex_json(&serde_json::json!({ "kind": "test_pending" }));
    assert_eq!(
        u.store
            .reserve_op(&owner, "op-same-boot-pending", &boot_id, &p_hash)
            .unwrap(),
        OpReserveResult::Reserved
    );
    let pend: serde_json::Value = u
        .req("GET", "/api/ops/op-same-boot-pending", None, 200)
        .await;
    assert_eq!(pend["status"], "pending");

    assert_eq!(
        u.store
            .reserve_op(&owner, "op-rejected-1", &boot_id, &p_hash)
            .unwrap(),
        OpReserveResult::Reserved
    );
    u.store
        .complete_op(
            &owner,
            "op-rejected-1",
            &boot_id,
            OpCompletion::Rejected {
                error: "denied by gate".into(),
                outcome: None,
            },
        )
        .unwrap();
    let rej: serde_json::Value = u.req("GET", "/api/ops/op-rejected-1", None, 200).await;
    assert_eq!(rej["status"], "rejected");
    assert_eq!(rej["error"], "denied by gate");

    let action_hash = sha256_hex_json(&serde_json::json!({
        "op": "widget_action",
        "plugin": "demo",
        "kind": "panel",
        "action": "fire_missile",
        "payload": { "target": "prod" },
    }));
    assert_eq!(
        u.store
            .reserve_op(
                &owner,
                "op-prior-boot-crash",
                "prior-crashed-boot-id",
                &action_hash
            )
            .unwrap(),
        OpReserveResult::Reserved
    );
    // Different caller cannot see owner's crashed one-way reservation.
    let other_caller = Caller::new("agent:peer1");
    assert!(u
        .store
        .op_status(&other_caller, "op-prior-boot-crash", &boot_id)
        .unwrap()
        .is_none());
    let unk: serde_json::Value = u
        .req("GET", "/api/ops/op-prior-boot-crash", None, 200)
        .await;
    assert_eq!(unk["status"], "unknown");

    // Retrying the non-idempotent widget action with the crashed client_op_id returns 409
    // E_OP_UNKNOWN instead of re-executing.
    let retry_crashed: serde_json::Value = u
        .req(
            "POST",
            "/api/plugins/widgets/demo/panel/action",
            Some(
                &serde_json::json!({
                    "client_op_id": "op-prior-boot-crash",
                    "action": "fire_missile",
                    "payload": { "target": "prod" }
                })
                .to_string(),
            ),
            409,
        )
        .await;
    assert_eq!(retry_crashed["code"], "E_OP_UNKNOWN");
    assert_eq!(retry_crashed["status"], "unknown");
}

fn find_header<'a>(raw_headers: &'a str, name: &str) -> Option<&'a str> {
    raw_headers.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
    })
}

fn sha256_hex_test(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

#[tokio::test]
async fn m0b_immutable_assets_plugin_isolation_cors_and_symlink_confinement() {
    let manifest = impromptu_ui::asset_pack::embedded_asset_manifest();
    assert!(impromptu_ui::asset_pack::is_sha16(
        &manifest.asset_manifest_hash
    ));

    // Set up isolated plugin root with enabled `alpha`, disabled `muted`, plus symlink escape attempts.
    let tmp = tempfile::tempdir().expect("tempdir");
    let plugins_root = tmp.path().join("plugins");
    let alpha_assets = plugins_root.join("alpha/assets");
    std::fs::create_dir_all(alpha_assets.join("sub")).unwrap();
    std::fs::write(
        plugins_root.join("alpha/plugin.toml"),
        "name = \"alpha\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"alpha test plugin\"\n",
    )
    .unwrap();
    let alpha_js =
        b"import { HELPER } from './helper.js';\nexport const ALPHA = `plugin-only-${HELPER}`;\n";
    std::fs::write(alpha_assets.join("widget.js"), alpha_js).unwrap();
    let alpha_helper = b"export const HELPER = 42;\n";
    std::fs::write(alpha_assets.join("helper.js"), alpha_helper).unwrap();
    let alpha_css = b"@layer widgets { [data-widget=\"alpha.card\"] { opacity: 1; } }\n";
    std::fs::write(alpha_assets.join("sub/card.css"), alpha_css).unwrap();
    let alpha_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>\n";
    std::fs::write(alpha_assets.join("evil.svg"), alpha_svg).unwrap();
    std::fs::write(alpha_assets.join("notes.txt"), b"disallowed extension").unwrap();
    let alpha_js_file_sha16 = sha256_hex_test(alpha_js)[..16].to_string();
    let alpha_sha16 =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&plugins_root.join("alpha"))
            .expect("alpha tree hash");

    // Outside-root secret + symlink file + symlink dir inside `alpha/assets/`.
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(&outside_dir).unwrap();
    let secret_js = b"export const SECRET = 'must-never-leak';\n";
    let secret_sha16 = &sha256_hex_test(secret_js)[..16];
    std::fs::write(outside_dir.join("leak.js"), secret_js).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside_dir.join("leak.js"), alpha_assets.join("escape.js"))
            .unwrap();
        std::os::unix::fs::symlink(&outside_dir, alpha_assets.join("symdir")).unwrap();
    }

    // Disabled plugin (`muted`), directory-alias targeting a disabled plugin (`alias_dir` with
    // `name = "muted_real"`), directory-alias targeting an enabled plugin (`renamed_dir` with
    // `name = "canonical"`), malformed/broken manifests (`broken` and `wrong_section`), and
    // symlinked `plugin.toml` (`sym_manifest`) must all enforce strict manifest gating.
    let muted_assets = plugins_root.join("muted/assets");
    std::fs::create_dir_all(&muted_assets).unwrap();
    std::fs::write(
        plugins_root.join("muted/plugin.toml"),
        "name = \"muted\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"disabled plugin\"\n",
    )
    .unwrap();
    let muted_js = b"export const MUTED = 1;\n";
    let muted_sha16 = &sha256_hex_test(muted_js)[..16];
    std::fs::write(muted_assets.join("widget.js"), muted_js).unwrap();

    let alias_assets = plugins_root.join("alias_dir/assets");
    std::fs::create_dir_all(&alias_assets).unwrap();
    std::fs::write(
        plugins_root.join("alias_dir/plugin.toml"),
        "name = \"muted_real\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"aliased disabled\"\n",
    )
    .unwrap();
    std::fs::write(alias_assets.join("widget.js"), muted_js).unwrap();

    let renamed_assets = plugins_root.join("renamed_dir/assets");
    std::fs::create_dir_all(&renamed_assets).unwrap();
    std::fs::write(
        plugins_root.join("renamed_dir/plugin.toml"),
        "name = \"canonical\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"canonical name\"\n",
    )
    .unwrap();
    let canon_js = b"export const CANON = 7;\n";
    std::fs::write(renamed_assets.join("widget.js"), canon_js).unwrap();
    let canon_sha16 =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&plugins_root.join("renamed_dir"))
            .expect("canonical tree hash");
    let muted_tree_sha16 =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&plugins_root.join("muted"))
            .expect("muted tree hash");

    let broken_assets = plugins_root.join("broken/assets");
    std::fs::create_dir_all(&broken_assets).unwrap();
    std::fs::write(
        plugins_root.join("broken/plugin.toml"),
        "name = {{not valid toml\n",
    )
    .unwrap();
    std::fs::write(broken_assets.join("widget.js"), muted_js).unwrap();

    let wrong_sec_assets = plugins_root.join("wrong_section/assets");
    std::fs::create_dir_all(&wrong_sec_assets).unwrap();
    std::fs::write(
        plugins_root.join("wrong_section/plugin.toml"),
        "name = \"wrong_section\"\nversion = \"0.1.0\"\nscope = \"invalid_scope\"\n",
    )
    .unwrap();
    std::fs::write(wrong_sec_assets.join("widget.js"), muted_js).unwrap();

    #[cfg(unix)]
    {
        let sym_m_assets = plugins_root.join("sym_manifest/assets");
        std::fs::create_dir_all(&sym_m_assets).unwrap();
        let ext_toml = outside_dir.join("sym_manifest.toml");
        std::fs::write(
            &ext_toml,
            "name = \"sym_manifest\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"sym\"\n",
        )
        .unwrap();
        std::os::unix::fs::symlink(&ext_toml, plugins_root.join("sym_manifest/plugin.toml"))
            .unwrap();
        std::fs::write(sym_m_assets.join("widget.js"), muted_js).unwrap();
    }

    let cfg_toml = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_toml,
        "[plugins.alpha]\nallow = [\"widgets\"]\n[plugins.canonical]\nallow = [\"widgets\"]\n[plugins.muted]\nenabled = false\n[plugins.muted_real]\nenabled = false\n",
    )
    .unwrap();

    let all_plugin_roots = vec![
        plugins_root.join("alpha"),
        plugins_root.join("muted"),
        plugins_root.join("alias_dir"),
        plugins_root.join("renamed_dir"),
        plugins_root.join("broken"),
        plugins_root.join("wrong_section"),
        plugins_root.join("sym_manifest"),
    ];
    let pr = all_plugin_roots.clone();
    let cp = cfg_toml.clone();
    let u = Ui::start_cfg("m0b_assets.db", move |mut c| {
        c.plugin_roots = pr;
        c.config_path = Some(cp);
        c
    })
    .await;

    // 1. Valid core `/assets/<asset_manifest_hash>/ui/*` requests (including multi-file M1b
    // modules with relative `./` imports) return immutable + CORS + exact MIME + verified SHA-256.
    let mhash = &manifest.asset_manifest_hash;
    for (logical, want_ct) in [
        ("ui/boot.js", "text/javascript; charset=utf-8"),
        ("ui/theme.css", "text/css; charset=utf-8"),
        ("ui/boot.css", "text/css; charset=utf-8"),
        ("ui/theme/index.js", "text/javascript; charset=utf-8"),
        ("ui/theme/theme.js", "text/javascript; charset=utf-8"),
        ("ui/core/format.js", "text/javascript; charset=utf-8"),
        ("ui/core/dispatch.js", "text/javascript; charset=utf-8"),
        ("ui/core/doors.js", "text/javascript; charset=utf-8"),
    ] {
        let entry = manifest
            .assets
            .get(logical)
            .unwrap_or_else(|| panic!("missing {logical}"));
        let url = format!("/assets/{mhash}/{logical}");
        assert_eq!(manifest.asset_url(logical).as_deref(), Some(url.as_str()));
        let res = u.http("GET", &url, &[("Origin", "null")], None).await;
        assert_eq!(res.status, 200, "GET {url}");
        assert_eq!(
            find_header(&res.headers, "content-type"),
            Some(want_ct),
            "{url}"
        );
        assert_eq!(
            find_header(&res.headers, "cache-control"),
            Some("public, max-age=31536000, immutable"),
            "{url}"
        );
        assert_eq!(
            find_header(&res.headers, "access-control-allow-origin"),
            Some("*"),
            "{url}"
        );
        assert_eq!(
            find_header(&res.headers, "cross-origin-resource-policy"),
            Some("cross-origin"),
            "{url}"
        );
        assert_eq!(
            find_header(&res.headers, "x-content-type-options"),
            Some("nosniff"),
            "{url}"
        );
        assert_eq!(
            find_header(&res.headers, "referrer-policy"),
            Some("same-origin"),
            "{url}"
        );
        let want_etag = format!("\"{}\"", entry.sha16);
        assert_eq!(
            find_header(&res.headers, "etag"),
            Some(want_etag.as_str()),
            "{url}"
        );
        assert_eq!(
            &sha256_hex_test(&res.bytes)[..16],
            entry.sha16,
            "sha16 mismatch on {url}"
        );

        let head = u.http("HEAD", &url, &[("Origin", "null")], None).await;
        assert_eq!(head.status, 200, "HEAD {url}");
        assert!(
            head.bytes.is_empty(),
            "HEAD {url} must not carry a response body"
        );
        assert_eq!(
            find_header(&head.headers, "content-length"),
            Some(res.bytes.len().to_string().as_str()),
            "HEAD {url} Content-Length must match GET payload size"
        );
        assert_eq!(
            find_header(&head.headers, "content-type"),
            Some(want_ct),
            "HEAD {url}"
        );
        assert_eq!(
            find_header(&head.headers, "etag"),
            Some(want_etag.as_str()),
            "HEAD {url}"
        );
        assert_eq!(
            find_header(&head.headers, "access-control-allow-origin"),
            Some("*"),
            "HEAD {url}"
        );

        let nm = u
            .http("GET", &url, &[("If-None-Match", want_etag.as_str())], None)
            .await;
        assert_eq!(nm.status, 304, "304 {url}");
        assert!(nm.bytes.is_empty());
        assert_eq!(
            find_header(&nm.headers, "access-control-allow-origin"),
            Some("*")
        );

        let head_nm = u
            .http("HEAD", &url, &[("If-None-Match", want_etag.as_str())], None)
            .await;
        assert_eq!(head_nm.status, 304, "HEAD 304 {url}");
        assert!(head_nm.bytes.is_empty());
    }

    // Null-origin `<imp-frame>` CORS preflight + method enforcement on `/assets/<sha16>/ui/*`.
    let boot_entry = &manifest.assets["ui/boot.js"];
    let boot_url = format!("/assets/{mhash}/ui/boot.js");
    let opt = u
        .http(
            "OPTIONS",
            &boot_url,
            &[("Origin", "null"), ("Access-Control-Request-Method", "GET")],
            None,
        )
        .await;
    assert_eq!(opt.status, 204);
    assert_eq!(
        find_header(&opt.headers, "access-control-allow-origin"),
        Some("*")
    );
    assert_eq!(
        find_header(&opt.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert!(find_header(&opt.headers, "access-control-allow-methods")
        .unwrap_or("")
        .contains("GET"));
    let post_res = u.http("POST", &boot_url, &[], Some("")).await;
    assert_eq!(post_res.status, 405);

    // 2. Hash mismatch (incl. raw per-file sha16 instead of manifest hash), traversal, encoding
    // tricks, gallery, and cross-namespace plugin requests -> 404.
    let wrong_sha = if mhash.starts_with('0') {
        "1111111111111111"
    } else {
        "0000000000000000"
    };
    let upper_sha = {
        let cand = mhash.to_ascii_uppercase();
        if cand == *mhash {
            "ABCDEF0123456789".to_string()
        } else {
            cand
        }
    };
    let mut bad_ui_urls = vec![
        "/assets".to_string(),
        "/assets/".to_string(),
        "/assets/ui/boot.js".to_string(),
        format!("/assets/{wrong_sha}/ui/boot.js"),
        format!("/assets/{upper_sha}/ui/boot.js"),
        format!("/assets/{}/ui/boot.js", &mhash[..15]),
        format!("/assets/{mhash}/ui/../Cargo.toml"),
        format!("/assets/{mhash}/ui/%2e%2e/Cargo.toml"),
        format!("/assets/{mhash}/ui/%2E%2E%2fCargo.toml"),
        format!("/assets/{mhash}/ui/theme%5c..%5cboot.js"),
        format!("/assets/{mhash}/ui/theme\\..\\boot.js"),
        format!("/assets/{mhash}/ui/boot.js%00.css"),
        format!("/assets/{mhash}/ui/.hidden.js"),
        format!("/assets/{mhash}/ui/gallery/index.js"),
        format!("/assets/{alpha_sha16}/alpha/widget.js"),
        format!("/assets/{alpha_sha16}/plugin-assets/alpha/widget.js"),
        format!("/assets/{alpha_sha16}/ui/widget.js"),
        format!("/assets/{alpha_sha16}/ui/alpha/widget.js"),
        format!("/assets/{mhash}/ui/alpha/widget.js"),
    ];
    if boot_entry.sha16 != *mhash {
        bad_ui_urls.push(format!("/assets/{}/ui/boot.js", boot_entry.sha16));
    }
    for bad in &bad_ui_urls {
        let r = u.http("GET", bad, &[], None).await;
        assert_eq!(r.status, 404, "expected 404 for {bad}");
        assert!(
            !find_header(&r.headers, "cache-control")
                .unwrap_or("")
                .contains("immutable"),
            "404 on {bad} must never carry immutable Cache-Control"
        );
        assert_eq!(
            find_header(&r.headers, "x-content-type-options"),
            Some("nosniff"),
            "{bad}"
        );
    }
    let bad_opt = u
        .http(
            "OPTIONS",
            &format!("/assets/{wrong_sha}/ui/boot.js"),
            &[("Origin", "null")],
            None,
        )
        .await;
    assert_eq!(bad_opt.status, 404);

    // 3. `/plugin-assets/<plugin>/<tree_sha16>/*` valid multi-file serve + sandboxed SVG CSP +
    // strict isolation + manifest/disable gating + symlink rejection.
    let p_js_url = format!("/plugin-assets/alpha/{alpha_sha16}/widget.js");
    let p_js = u.http("GET", &p_js_url, &[("Origin", "null")], None).await;
    assert_eq!(p_js.status, 200);
    assert_eq!(p_js.bytes, alpha_js);
    assert_eq!(
        find_header(&p_js.headers, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        find_header(&p_js.headers, "cache-control"),
        Some("private, max-age=31536000, immutable")
    );
    assert_eq!(
        find_header(&p_js.headers, "cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(
        find_header(&p_js.headers, "content-security-policy"),
        Some("default-src 'none'; sandbox"),
        "/plugin-assets responses must enforce sandbox CSP"
    );
    assert_eq!(
        find_header(&p_js.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        find_header(&p_js.headers, "referrer-policy"),
        Some("same-origin")
    );
    assert_eq!(
        find_header(&p_js.headers, "access-control-allow-origin"),
        None,
        "/plugin-assets must never send wildcard CORS"
    );
    // Relative sibling `./helper.js` resolves under the exact same `<alpha_sha16>` tree prefix.
    let p_helper = u
        .http(
            "GET",
            &format!("/plugin-assets/alpha/{alpha_sha16}/helper.js"),
            &[],
            None,
        )
        .await;
    assert_eq!(p_helper.status, 200);
    assert_eq!(p_helper.bytes, alpha_helper);

    // Untrusted plugin SVG carries strict `Content-Security-Policy: default-src 'none'; sandbox`
    // preventing same-origin script execution on direct navigation.
    let p_svg = u
        .http(
            "GET",
            &format!("/plugin-assets/alpha/{alpha_sha16}/evil.svg"),
            &[],
            None,
        )
        .await;
    assert_eq!(p_svg.status, 200);
    assert_eq!(
        find_header(&p_svg.headers, "content-type"),
        Some("image/svg+xml")
    );
    assert_eq!(
        find_header(&p_svg.headers, "content-security-policy"),
        Some("default-src 'none'; sandbox")
    );
    assert_eq!(
        find_header(&p_svg.headers, "cross-origin-resource-policy"),
        Some("same-origin")
    );
    assert_eq!(
        find_header(&p_svg.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        find_header(&p_svg.headers, "access-control-allow-origin"),
        None
    );

    // `HEAD` and conditional `304` on `/plugin-assets/*` mirror exact RFC 9110 headers with empty body.
    let p_js_head = u.http("HEAD", &p_js_url, &[("Origin", "null")], None).await;
    assert_eq!(p_js_head.status, 200);
    assert!(p_js_head.bytes.is_empty());
    assert_eq!(
        find_header(&p_js_head.headers, "content-length"),
        Some(alpha_js.len().to_string().as_str())
    );
    assert_eq!(
        find_header(&p_js_head.headers, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        find_header(&p_js_head.headers, "access-control-allow-origin"),
        None
    );
    let p_etag = format!("\"{alpha_js_file_sha16}\"");
    assert_eq!(
        u.http(
            "HEAD",
            &p_js_url,
            &[("If-None-Match", p_etag.as_str())],
            None
        )
        .await
        .status,
        304
    );

    // Enabled plugin in renamed directory serves ONLY under canonical manifest `name = "canonical"`.
    let canon_ok = u
        .http(
            "GET",
            &format!("/plugin-assets/canonical/{canon_sha16}/widget.js"),
            &[],
            None,
        )
        .await;
    assert_eq!(canon_ok.status, 200);
    assert_eq!(canon_ok.bytes, canon_js);

    let p_css = u
        .http(
            "GET",
            &format!("/plugin-assets/alpha/{alpha_sha16}/sub/card.css"),
            &[],
            None,
        )
        .await;
    assert_eq!(p_css.status, 200);
    assert_eq!(
        find_header(&p_css.headers, "content-type"),
        Some("text/css; charset=utf-8")
    );
    assert_eq!(p_css.bytes, alpha_css);

    let bad_plugin_urls = [
        "/plugin-assets".to_string(),
        "/plugin-assets/".to_string(),
        format!("/plugin-assets/alpha/{wrong_sha}/widget.js"),
        format!("/plugin-assets/alpha/{alpha_js_file_sha16}/widget.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/../plugin.toml"),
        format!("/plugin-assets/alpha/{alpha_sha16}/%2e%2e/plugin.toml"),
        format!("/plugin-assets/alpha/{alpha_sha16}/sub/%2e%2e/widget.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/sub%5c..%5cwidget.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/sub\\..\\widget.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/widget.js%00.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/notes.txt"),
        format!("/plugin-assets/alpha/{alpha_sha16}/escape.js"),
        format!("/plugin-assets/alpha/{alpha_sha16}/symdir/leak.js"),
        format!("/plugin-assets/alpha/{secret_sha16}/escape.js"),
        format!("/plugin-assets/other/{alpha_sha16}/widget.js"),
        format!("/plugin-assets/muted/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/muted/{muted_sha16}/widget.js"),
        format!("/plugin-assets/alias_dir/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/muted_real/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/renamed_dir/{canon_sha16}/widget.js"),
        format!("/plugin-assets/broken/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/wrong_section/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/sym_manifest/{muted_tree_sha16}/widget.js"),
        format!("/plugin-assets/..%2falpha/{alpha_sha16}/widget.js"),
        format!("/plugin-assets/ui/{mhash}/boot.js"),
        format!("/plugin-assets/alpha/{mhash}/boot.js"),
    ];
    for bad in &bad_plugin_urls {
        let r = u.http("GET", bad, &[], None).await;
        assert_eq!(r.status, 404, "expected 404 for {bad}");
        assert!(
            !r.body().contains("must-never-leak"),
            "leaked symlink target on {bad}"
        );
    }

    // Disabling an enabled plugin via Store (`POST /api/plugins/alpha/toggle`) immediately revokes asset serving (404),
    // and re-enabling restores `200 OK`.
    u.req(
        "POST",
        "/api/plugins/alpha/toggle",
        Some("{\"enabled\":false}"),
        200,
    )
    .await;
    assert_eq!(
        u.http("GET", &p_js_url, &[], None).await.status,
        404,
        "Store-disabled plugin must return 404"
    );
    u.req(
        "POST",
        "/api/plugins/alpha/toggle",
        Some("{\"enabled\":true}"),
        200,
    )
    .await;
    assert_eq!(
        u.http("GET", &p_js_url, &[], None).await.status,
        200,
        "re-enabled plugin must return 200"
    );

    // Corrupting an already-seeded enabled plugin's on-disk `plugin.toml` immediately fails closed (404).
    std::fs::write(
        plugins_root.join("renamed_dir/plugin.toml"),
        "name = {{corrupted\n",
    )
    .unwrap();
    let canon_after_corrupt = u
        .http(
            "GET",
            &format!("/plugin-assets/canonical/{canon_sha16}/widget.js"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        canon_after_corrupt.status, 404,
        "post-seed corrupted plugin.toml must return 404"
    );
    u.end().await;

    // 3b. Symlink inside `frontend_dir` under `/assets/<sha16>/ui/*` is also rejected with 404
    // even when `asset_manifest.json` carries a valid canonical manifest hash for the symlinked file.
    #[cfg(unix)]
    {
        use impromptu_ui::asset_pack::{compute_asset_manifest_hash, AssetManifestEntry};
        use std::collections::BTreeMap;

        let sym_fe = tmp.path().join("sym_fe");
        std::fs::create_dir_all(sym_fe.join("dist")).unwrap();
        std::fs::create_dir_all(sym_fe.join("core/dist")).unwrap();
        let sym_full_sha = sha256_hex_test(secret_js);
        let sym_sha16 = &sym_full_sha[..16];
        std::os::unix::fs::symlink(outside_dir.join("leak.js"), sym_fe.join("core/dist/sym.js"))
            .unwrap();
        let mut sym_assets = BTreeMap::new();
        sym_assets.insert(
            "ui/core/sym.js".to_string(),
            AssetManifestEntry {
                sha256: sym_full_sha.clone(),
                sha16: sym_sha16.to_string(),
                bytes: secret_js.len() as u64,
                gzip_bytes: secret_js.len() as u64,
                mime: "text/javascript; charset=utf-8".into(),
            },
        );
        let sym_mhash = compute_asset_manifest_hash(&sym_assets);
        let tampered_manifest = serde_json::json!({
            "schema_version": 1,
            "asset_manifest_hash": sym_mhash,
            "ui_version": sym_mhash,
            "theme_bootstrap": "",
            "assets": sym_assets,
        });
        std::fs::write(
            sym_fe.join("dist/asset_manifest.json"),
            tampered_manifest.to_string(),
        )
        .unwrap();
        let u_sym = Ui::start_cfg("m0b_sym_fe.db", move |mut c| {
            c.frontend_dir = Some(sym_fe);
            c
        })
        .await;
        let sym_r = u_sym
            .http(
                "GET",
                &format!("/assets/{sym_mhash}/ui/core/sym.js"),
                &[],
                None,
            )
            .await;
        assert_eq!(
            sym_r.status, 404,
            "symlinked frontend_dir asset must return 404"
        );
        assert!(!sym_r.body().contains("must-never-leak"));
        u_sym.end().await;
    }

    // 3c. `frontend_dir = <tmp>/hotreload/ui` (exact shape returned by `discover_frontend_dir()`)
    // resolves live `ui/dist/{asset_manifest.json,boot.js,theme.css}`, `ui/dist/icon.svg` (sandboxed),
    // and `ui/core/dist/sw.js`; corrupt on-disk `dist/asset_manifest.json` fails loudly with 500
    // (never silently falling back to stale embedded assets).
    {
        use impromptu_ui::asset_pack::{compute_asset_manifest_hash, AssetManifestEntry};
        use std::collections::BTreeMap;

        let hr_ui = tmp.path().join("hotreload/ui");
        std::fs::create_dir_all(hr_ui.join("dist")).unwrap();
        std::fs::create_dir_all(hr_ui.join("theme")).unwrap();
        std::fs::create_dir_all(hr_ui.join("core/dist")).unwrap();
        let live_boot = b"export const LIVE_BOOT = true;\n";
        let live_css = b"@layer tokens{:root{--imp-live:1}}\n";
        let live_svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n";
        std::fs::write(hr_ui.join("dist/boot.js"), live_boot).unwrap();
        std::fs::write(hr_ui.join("dist/theme.css"), live_css).unwrap();
        std::fs::write(hr_ui.join("theme/icon.svg"), live_svg).unwrap();
        std::fs::write(
            hr_ui.join("core/dist/sw.js"),
            "const V = '__IMP_UI_VERSION__'; const M = '__IMP_ASSET_MANIFEST_HASH__';\n",
        )
        .unwrap();
        let mk_entry = |raw: &[u8], mime: &str| {
            let full = sha256_hex_test(raw);
            let s16 = full[..16].to_string();
            AssetManifestEntry {
                sha256: full,
                sha16: s16,
                bytes: raw.len() as u64,
                gzip_bytes: raw.len() as u64,
                mime: mime.into(),
            }
        };
        let mut live_map = BTreeMap::new();
        live_map.insert(
            "ui/boot.js".into(),
            mk_entry(live_boot, "text/javascript; charset=utf-8"),
        );
        live_map.insert(
            "ui/theme.css".into(),
            mk_entry(live_css, "text/css; charset=utf-8"),
        );
        live_map.insert(
            "ui/theme/icon.svg".into(),
            mk_entry(live_svg, "image/svg+xml"),
        );
        let live_mhash = compute_asset_manifest_hash(&live_map);
        let live_manifest = serde_json::json!({
            "schema_version": 1,
            "asset_manifest_hash": live_mhash,
            "ui_version": live_mhash,
            "theme_bootstrap": "document.documentElement.dataset.live='1';",
            "assets": live_map,
        });
        let manifest_file = hr_ui.join("dist/asset_manifest.json");
        std::fs::write(&manifest_file, live_manifest.to_string()).unwrap();

        let fe_assets = hr_ui.clone();
        let u_hr = Ui::start_cfg("m0b_hr_fe.db", move |mut c| {
            c.frontend_dir = Some(fe_assets);
            c
        })
        .await;

        let hr_ver: serde_json::Value = u_hr.req("GET", "/api/version", None, 200).await;
        assert_eq!(
            hr_ver["asset_manifest_hash"].as_str(),
            Some(live_mhash.as_str())
        );

        let hr_v2 = u_hr.http("GET", "/", &[], None).await;
        assert_eq!(hr_v2.status, 200);
        assert!(hr_v2
            .body()
            .contains(&format!("/assets/{live_mhash}/ui/boot.js")));

        let hr_boot = u_hr
            .http(
                "GET",
                &format!("/assets/{live_mhash}/ui/boot.js"),
                &[],
                None,
            )
            .await;
        assert_eq!(hr_boot.status, 200);
        assert_eq!(hr_boot.bytes, live_boot);
        // Stale embedded manifest hash returns 404 when live manifest is active.
        assert_eq!(u_hr.http("GET", &boot_url, &[], None).await.status, 404);

        // Public UI SVG also carries `default-src 'none'; sandbox` for defense in depth.
        let hr_svg = u_hr
            .http(
                "GET",
                &format!("/assets/{live_mhash}/ui/theme/icon.svg"),
                &[],
                None,
            )
            .await;
        assert_eq!(hr_svg.status, 200);
        assert_eq!(
            find_header(&hr_svg.headers, "content-type"),
            Some("image/svg+xml")
        );
        assert_eq!(
            find_header(&hr_svg.headers, "content-security-policy"),
            Some("default-src 'none'; sandbox")
        );

        let hr_sw = u_hr.http("GET", "/sw.js", &[], None).await;
        assert_eq!(hr_sw.status, 200);
        assert_eq!(
            find_header(&hr_sw.headers, "service-worker-allowed"),
            Some("/")
        );
        assert!(
            find_header(&hr_sw.headers, "cache-control")
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("no-store")
        );
        let hr_ver = u_hr.req("GET", "/api/version", None, 200).await;
        let live_uiver = hr_ver["ui_build_id"].as_str().unwrap().to_string();
        assert_eq!(
            hr_sw.body(),
            format!("const V = '{live_uiver}'; const M = '{live_mhash}';\n")
        );

        // Corrupt on-disk manifest (invalid JSON, bad schema_version, tampered hash, invalid UTF-8) fails loudly (500).
        for bad_raw in [
            b"{not valid json".as_slice(),
            br#"{"schema_version":2,"asset_manifest_hash":"0000000000000000","ui_version":"0000000000000000","theme_bootstrap":"","assets":{}}"#.as_slice(),
            br#"{"schema_version":1,"asset_manifest_hash":"0000000000000000","ui_version":"0000000000000000","theme_bootstrap":"","assets":{}}"#.as_slice(),
            &[0xff_u8, 0xfe, 0xfd],
        ] {
            std::fs::write(&manifest_file, bad_raw).unwrap();
            assert_eq!(u_hr.http("GET", "/", &[], None).await.status, 500);
            assert_eq!(u_hr.http("GET", "/api/version", &[], None).await.status, 500);
            assert_eq!(u_hr.http("GET", "/sw.js", &[], None).await.status, 500);
            let bad_asset = u_hr.http("GET", &boot_url, &[], None).await;
            assert_eq!(bad_asset.status, 500, "corrupt manifest must not silently serve embedded asset");
            assert_eq!(find_header(&bad_asset.headers, "cache-control"), Some("no-store"));
        }
        u_hr.end().await;
    }

    // 4. Remote `auth_token` server: public `/assets/<sha16>/ui/*` works for null-origin `<imp-frame>`
    // without credentials, while `/plugin-assets/*`, `/v2`, and `/api/version` enforce auth.
    let (_rt, rdb, _) = open_store("m0b_rem.db");
    let mut rcfg = ServerConfig::new(&rdb);
    rcfg.bind = "0.0.0.0".into();
    rcfg.port = 0;
    rcfg.allow_remote = true;
    rcfg.auth_token = Some("m0b-remote-token".into());
    rcfg.plugin_roots = all_plugin_roots;
    rcfg.config_path = Some(cfg_toml);
    let srv = start_wildcard_server(rcfg).await;
    let raddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), srv.addr().port());
    let pub_boot = raw_http(
        raddr,
        "GET",
        &boot_url,
        &[("Host", "remote.example"), ("Origin", "null")],
        None,
    )
    .await;
    assert_eq!(pub_boot.status, 200);
    assert_eq!(
        find_header(&pub_boot.headers, "access-control-allow-origin"),
        Some("*")
    );

    let unauth_plug = raw_http(raddr, "GET", &p_js_url, &[("Host", "remote.example")], None).await;
    assert_eq!(unauth_plug.status, 401);
    let unauth_v2 = raw_http(raddr, "GET", "/", &[("Host", "remote.example")], None).await;
    assert_eq!(unauth_v2.status, 401);
    let unauth_ver = raw_http(
        raddr,
        "GET",
        "/api/version",
        &[("Host", "remote.example")],
        None,
    )
    .await;
    assert_eq!(unauth_ver.status, 401);

    let auth_hdr = [
        ("Host", "remote.example"),
        ("Authorization", "Bearer m0b-remote-token"),
    ];
    assert_eq!(
        raw_http(raddr, "GET", &p_js_url, &auth_hdr, None)
            .await
            .status,
        200
    );
    assert_eq!(
        raw_http(raddr, "GET", "/", &auth_hdr, None).await.status,
        200
    );
    assert_eq!(
        raw_http(raddr, "GET", "/v2", &auth_hdr, None).await.status,
        404
    );
    assert_eq!(
        raw_http(raddr, "GET", "/api/version", &auth_hdr, None)
            .await
            .status,
        200
    );
    srv.shutdown().await;
}

fn extract_csp_nonce(csp: &str, directive: &str) -> Option<String> {
    let dir = csp
        .split(';')
        .map(str::trim)
        .find(|d| d.starts_with(directive))?;
    let tok = dir
        .split_whitespace()
        .find_map(|t| t.strip_prefix("'nonce-")?.strip_suffix('\''))?;
    Some(tok.to_string())
}

#[tokio::test]
async fn m0b_v2_shell_nonced_csp_version_and_sw_headers() {
    use base64::Engine as _;
    use impromptu_store::{ColDef, ColType, TableSchema};

    let u = Ui::start_cfg("m0b_csp.db", |c| c).await;

    // 1. Two consecutive `GET /` responses mint distinct 128-bit cryptographic nonces with strict CSP.
    let r1 = u.http("GET", "/", &[], None).await;
    let r2 = u.http("GET", "/", &[], None).await;
    assert_eq!(r1.status, 200);
    assert_eq!(r2.status, 200);

    let mut nonces = Vec::new();
    for res in [&r1, &r2] {
        assert_eq!(
            find_header(&res.headers, "content-type"),
            Some("text/html; charset=utf-8")
        );
        let cc = find_header(&res.headers, "cache-control").expect("Cache-Control");
        assert_eq!(
            cc, "private, max-age=0, must-revalidate",
            "expected auth-fenced bfcache Cache-Control on /: {cc}"
        );
        assert!(!cc.contains("immutable") && !cc.contains("no-store"));
        assert_eq!(
            find_header(&res.headers, "x-content-type-options"),
            Some("nosniff")
        );
        assert_eq!(
            find_header(&res.headers, "referrer-policy"),
            Some("same-origin")
        );
        assert!(find_header(&res.headers, "permissions-policy")
            .unwrap_or("")
            .contains("camera=()"));

        let csp = find_header(&res.headers, "content-security-policy").expect("CSP header");
        assert!(
            !csp.contains("unsafe-inline"),
            "CSP must not contain unsafe-inline: {csp}"
        );
        assert!(
            !csp.contains("unsafe-eval"),
            "CSP must not contain unsafe-eval: {csp}"
        );
        for req in [
            "default-src 'self'",
            "object-src 'none'",
            "base-uri 'none'",
            "frame-ancestors 'none'",
            "form-action 'self'",
            "connect-src 'self'",
            "worker-src 'self'",
        ] {
            assert!(csp.contains(req), "CSP missing `{req}`: {csp}");
        }
        let s_nonce = extract_csp_nonce(csp, "script-src ").expect("script-src nonce");
        let st_nonce = extract_csp_nonce(csp, "style-src ").expect("style-src nonce");
        assert_eq!(s_nonce, st_nonce);
        let raw_nonce = base64::engine::general_purpose::STANDARD
            .decode(&s_nonce)
            .expect("valid base64 nonce");
        assert_eq!(raw_nonce.len(), 16, "nonce must be 128 bits");

        let html = res.body();
        let script_open = format!("<script nonce=\"{s_nonce}\">");
        let script_pos = html
            .find(&script_open)
            .expect("matching nonced zero-FOUC theme bootstrap");
        let css_pos = html
            .find("<link rel=\"stylesheet\"")
            .expect("theme stylesheet link");
        assert!(
            script_pos < css_pos,
            "zero-FOUC theme script must precede first stylesheet"
        );
        for needle in [
            "localStorage.getItem(\"imp:theme\")",
            "data-theme",
            "data-scheme",
            "data-contrast",
            "--imp-density",
            "--imp-text-scale",
            "data-motion",
            "viewport-fit=cover, interactive-widget=resizes-content",
            "<meta name=\"color-scheme\" content=\"dark\">",
            "<meta name=\"theme-color\" content=\"#282c34\">",
            "<link rel=\"icon\" href=\"/icon-192.png?v=fafaf9-18181b-fafaf9-r3\" type=\"image/png\" sizes=\"192x192\">",
            "<link rel=\"icon\" href=\"/icon-512.png?v=fafaf9-18181b-fafaf9-r3\" type=\"image/png\" sizes=\"512x512\">",
            "<link rel=\"icon\" href=\"/favicon.svg?v=f1f3f8-21252b-f1f3f8-r3\" type=\"image/svg+xml\" sizes=\"any\">",
            "<link rel=\"apple-touch-icon\" href=\"/apple-touch-icon.png?v=fafaf9-18181b-fafaf9-r3\" sizes=\"180x180\">",
            "<meta name=\"mobile-web-app-capable\" content=\"yes\">",
            "<meta name=\"apple-mobile-web-app-capable\" content=\"yes\">",
            "<meta name=\"apple-mobile-web-app-status-bar-style\" content=\"black-translucent\">",
            "<meta name=\"apple-mobile-web-app-title\" content=\"Impromptu\">",
        ] {
            assert!(html.contains(needle), "v2 shell HTML missing `{needle}`");
        }
        assert!(
            !html.contains("name=\"theme-color\" media="),
            "v2 shell HTML must not emit dual media-qualified theme-color tags"
        );
        assert!(!html.contains("maximum-scale=1") && !html.contains("user-scalable=no"));
        nonces.push(s_nonce);
    }
    assert_ne!(
        nonces[0], nonces[1],
        "consecutive v2 shell responses must carry distinct nonces"
    );

    let head_v2 = u.http("HEAD", "/", &[], None).await;
    assert_eq!(head_v2.status, 200);
    assert!(head_v2.bytes.is_empty(), "HEAD /v2 must return empty body");
    assert_eq!(
        find_header(&head_v2.headers, "content-length"),
        Some(r1.bytes.len().to_string().as_str()),
        "HEAD /v2 Content-Length must match GET /v2 HTML length"
    );
    assert_eq!(u.http("POST", "/", &[], Some("")).await.status, 405);
    assert_eq!(u.http("GET", "/v2", &[], None).await.status, 404);
    assert_eq!(u.http("POST", "/v2", &[], Some("")).await.status, 404);

    // Every concrete `/assets/<sha16>/ui/*` file referenced in `/` resolves with `200 OK` immutable.
    let mut fetched = 0usize;
    for chunk in r1.body().split("\"/assets/").skip(1) {
        let rest = chunk.split('"').next().unwrap();
        if rest.ends_with('/') {
            continue;
        }
        let path = format!("/assets/{rest}");
        let ar = u.http("GET", &path, &[], None).await;
        assert_eq!(ar.status, 200, "referenced shell asset {path} failed");
        fetched += 1;
    }
    assert!(
        fetched >= 3,
        "expected at least theme.css, boot.css, and boot.js in /v2"
    );

    // Canonical `/` serves the nonced Workbench shell with top-level hardening headers.
    let root = u.http("GET", "/", &[], None).await;
    assert_eq!(root.status, 200);
    assert_eq!(
        find_header(&root.headers, "cache-control"),
        Some("private, max-age=0, must-revalidate")
    );
    assert_eq!(
        find_header(&root.headers, "vary"),
        Some("Accept-Encoding, Cookie, Authorization")
    );
    assert_eq!(
        find_header(&root.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        find_header(&root.headers, "referrer-policy"),
        Some("same-origin")
    );
    assert!(find_header(&root.headers, "content-security-policy")
        .unwrap_or("")
        .contains("'nonce-"));
    assert!(root
        .body()
        .contains(r#"<div id="imp-root" data-imp-shell="mvp"></div>"#));

    // 2. `GET /api/version` returns build_id, 16-hex asset_manifest_hash, live schema_version, min_client_schema.
    let expected_meta = u.store.sync_meta().expect("sync_meta");
    let manifest = impromptu_ui::asset_pack::embedded_asset_manifest();
    let ver_http = u.http("GET", "/api/version", &[], None).await;
    assert_eq!(ver_http.status, 200);
    assert_eq!(
        find_header(&ver_http.headers, "cache-control"),
        Some("no-store")
    );
    assert_eq!(
        find_header(&ver_http.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        find_header(&ver_http.headers, "referrer-policy"),
        Some("same-origin")
    );
    let ver_json: serde_json::Value = serde_json::from_str(ver_http.body()).expect("version JSON");
    assert!(!ver_json["build_id"].as_str().unwrap_or("").is_empty());
    assert_eq!(
        ver_json["asset_manifest_hash"].as_str(),
        Some(manifest.asset_manifest_hash.as_str())
    );
    assert_eq!(
        ver_json["schema_version"].as_u64(),
        Some(expected_meta.schema_version)
    );
    assert_eq!(ver_json["min_client_schema"].as_u64(), Some(1));
    assert!(r1.body().contains(&format!(
        "<meta name=\"imp-asset-manifest\" content=\"{}\">",
        manifest.asset_manifest_hash
    )));

    // Bumping Store schema_version updates `GET /api/version` live.
    u.store
        .ensure_table(&TableSchema {
            name: "m0b_version_probe",
            primary_key: "id",
            columns: &[ColDef {
                name: "id",
                ty: ColType::Text,
                nullable: false,
            }],
            indexes: &[],
            versioned: false,
        })
        .expect("ensure_table");
    let ver_after: serde_json::Value = u.req("GET", "/api/version", None, 200).await;
    assert_eq!(
        ver_after["schema_version"].as_u64(),
        Some(expected_meta.schema_version + 1)
    );
    u.end().await;

    // 3. When v2 `core/dist/sw.js` is present, `GET /sw.js` returns `Service-Worker-Allowed: /` and `Cache-Control: no-cache`.
    let sw_tmp = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir_all(sw_tmp.path().join("core/dist")).unwrap();
    std::fs::write(
        sw_tmp.path().join("core/dist/sw.js"),
        "// Code generated by tsc from ui/core/sw.ts. DO NOT EDIT.\nconst MANIFEST = '__IMP_ASSET_MANIFEST_HASH__';\n",
    )
    .unwrap();
    let fe_path = sw_tmp.path().to_path_buf();
    let u_sw = Ui::start_cfg("m0b_sw.db", move |mut c| {
        c.frontend_dir = Some(fe_path);
        c
    })
    .await;
    let sw_res = u_sw.http("GET", "/sw.js", &[], None).await;
    assert_eq!(sw_res.status, 200);
    assert_eq!(
        find_header(&sw_res.headers, "content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        find_header(&sw_res.headers, "service-worker-allowed"),
        Some("/")
    );
    assert!(
        find_header(&sw_res.headers, "cache-control")
            .unwrap_or("")
            .contains("no-store")
    );
    assert_eq!(
        find_header(&sw_res.headers, "x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        find_header(&sw_res.headers, "referrer-policy"),
        Some("same-origin")
    );
    assert!(sw_res.body().contains(&manifest.asset_manifest_hash));
    assert!(!sw_res.body().contains("__IMP_ASSET_MANIFEST_HASH__"));
    u_sw.end().await;
}

#[tokio::test]
async fn m0b_v2_shell_live_chrome_cdp_csp_and_opaque_cors() {
    let plug_tmp = tempfile::tempdir().expect("tempdir");
    let plugins_root = plug_tmp.path().join("plugins");
    let alpha_assets = plugins_root.join("alpha/assets");
    std::fs::create_dir_all(&alpha_assets).unwrap();
    let pjs = b"import { SUB } from './sub.js';\nexport const SECRET_PLUGIN = SUB;\n";
    let psub = b"export const SUB = 42;\n";
    let psvg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>parent.__IMP_SVG_XSS = 1;</script></svg>\n";
    std::fs::write(
        plugins_root.join("alpha/plugin.toml"),
        "name = \"alpha\"\nversion = \"0.1.0\"\nrpc_version = 1\ndescription = \"test plugin\"\n",
    )
    .unwrap();
    std::fs::write(alpha_assets.join("widget.js"), pjs).unwrap();
    std::fs::write(alpha_assets.join("sub.js"), psub).unwrap();
    std::fs::write(alpha_assets.join("evil.svg"), psvg).unwrap();
    let pjs_sha16 =
        impromptu_ui::asset_pack::compute_plugin_assets_hash(&plugins_root.join("alpha"))
            .expect("plugin tree hash");
    let pr = plugins_root.join("alpha");
    let cdp_cfg = plug_tmp.path().join("config.toml");
    std::fs::write(&cdp_cfg, "[plugins.alpha]\nallow = [\"widgets\"]\n").unwrap();

    let u = Ui::start_cfg("m0b_cdp.db", move |mut c| {
        c.plugin_roots = vec![pr];
        c.config_path = Some(cdp_cfg);
        c
    })
    .await;

    let manifest = impromptu_ui::asset_pack::embedded_asset_manifest();
    let mhash = &manifest.asset_manifest_hash;
    let boot_url = format!("http://{}/assets/{mhash}/ui/boot.js", u.addr);
    let theme_idx_url = format!("http://{}/assets/{mhash}/ui/theme/index.js", u.addr);
    let dispatch_url = format!("http://{}/assets/{mhash}/ui/core/dispatch.js", u.addr);
    let plugin_url = format!(
        "http://{}/plugin-assets/alpha/{pjs_sha16}/widget.js",
        u.addr
    );
    let plugin_svg_url = format!("http://{}/plugin-assets/alpha/{pjs_sha16}/evil.svg", u.addr);
    let v2_url = format!("http://{}/", u.addr);
    let expected_ver = manifest.asset_manifest_hash.clone();

    // Confirm same-origin plugin asset itself is reachable (200) so iframe rejection proves CORS/CORP.
    let direct_plug = u
        .http(
            "GET",
            &format!("/plugin-assets/alpha/{pjs_sha16}/widget.js"),
            &[],
            None,
        )
        .await;
    assert_eq!(direct_plug.status, 200);

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

v2_url, boot_url, theme_idx_url, dispatch_url, plugin_url, plugin_svg_url, expected_ver = sys.argv[1:8]
chrome = os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    proc = subprocess.Popen(
        [
            chrome,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1280,900",
            "about:blank",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        ws_url = None
        for line in proc.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        base_dbg = ws_url.replace("ws://", "http://").split("/devtools/")[0]
        for _ in range(40):
            targets = json.loads(urllib.request.urlopen(base_dbg + "/json/list").read())
            pages = [t for t in targets if t.get("type") == "page"]
            if pages:
                break
            time.sleep(0.05)
        page_ws = pages[0]["webSocketDebuggerUrl"]

        async def run():
            async with websockets.connect(page_ws, max_size=4_000_000) as ws:
                seq = 0
                bad_http = []
                def record_event(msg):
                    if msg.get("method") == "Network.responseReceived":
                        r = msg.get("params", {}).get("response", {})
                        status = r.get("status", 0)
                        url = r.get("url", "")
                        if status >= 400 and not url.endswith("/favicon.ico"):
                            bad_http.append((status, url))

                async def call(method, params=None):
                    nonlocal seq
                    seq += 1
                    req_id = seq
                    await ws.send(json.dumps({"id": req_id, "method": method, "params": params or {}}))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        record_event(msg)
                        if msg.get("id") == req_id:
                            assert "error" not in msg, msg
                            return msg["result"]

                await call("Page.enable")
                await call("Network.enable")
                await call("Runtime.enable")
                await call("Page.navigate", {"url": v2_url})
                while True:
                    ev = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                    record_event(ev)
                    if ev.get("method") == "Page.loadEventFired":
                        break
                expr = f"""(async () => {{
                    // Seed stored theme pref and verify synchronous zero-FOUC nonced bootstrap runs on reload.
                    if (!localStorage.getItem('imp:theme')) {{
                        localStorage.setItem('imp:theme', JSON.stringify({{ theme: 'warm-paper', scheme: 'dark', contrast: 'more' }}));
                        return {{ needsReload: true }};
                    }}
                    const root = document.documentElement;
                    const cs = getComputedStyle(root);
                    const bg = cs.getPropertyValue('--imp-bg').trim();
                    const accent = cs.getPropertyValue('--imp-accent').trim();
                    const theme = root.dataset.theme || '';
                    const scheme = root.dataset.scheme || '';
                    const contrast = root.dataset.contrast || '';
                    const ver = await (await fetch('/api/version')).json();

                    // Verify nonced CSP blocks un-nonced script, un-nonced style, and eval().
                    const violations = [];
                    const onVio = (e) => violations.push(e.effectiveDirective);
                    document.addEventListener('securitypolicyviolation', onVio);
                    const badScript = document.createElement('script');
                    badScript.textContent = 'window.__IMP_UNNONCED_RAN = 1;';
                    document.head.appendChild(badScript);
                    const badStyle = document.createElement('style');
                    badStyle.textContent = 'body {{ opacity: 0.5; }}';
                    document.head.appendChild(badStyle);
                    let evalBlocked = false;
                    try {{ (0, eval)('1 + 1'); }} catch (e) {{ evalBlocked = true; }}
                    await new Promise(r => setTimeout(r, 60));
                    document.removeEventListener('securitypolicyviolation', onVio);

                    // Verify relative `./` ESM imports succeed on `/assets/<manifest_hash>/ui/*`
                    // (both `ui/theme/index.js` -> `./theme.js` and M1b `ui/core/dispatch.js` -> `./*.js`)
                    // and on same-origin `/plugin-assets/alpha/<tree_hash>/widget.js` -> `./sub.js`.
                    const themeMod = await import({json.dumps(theme_idx_url)});
                    const dispatchMod = await import({json.dumps(dispatch_url)});
                    const pluginMod = await import({json.dumps(plugin_url)});

                    // Verify navigating an unsandboxed iframe directly to untrusted plugin SVG
                    // enforces `Content-Security-Policy: default-src 'none'; sandbox` (0 script exec).
                    await new Promise((resolve) => {{
                        const sf = document.createElement('iframe');
                        sf.onload = () => resolve(true);
                        sf.onerror = () => resolve(true);
                        sf.src = {json.dumps(plugin_svg_url)};
                        document.body.appendChild(sf);
                    }});

                    // Verify opaque-origin <iframe sandbox="allow-scripts"> can import public
                    // /assets/<manifest_hash>/ui/* (boot.js, theme/index.js, core/dispatch.js incl.
                    // relative `./` imports!) via CORS while /plugin-assets/* fails closed.
                    const frameRes = await new Promise((resolve, reject) => {{
                        const timer = setTimeout(() => reject(new Error('sandbox frame timeout')), 5000);
                        window.addEventListener('message', function onMsg(ev) {{
                            if (ev.data && ev.data.tag === 'm0b-sandbox') {{
                                clearTimeout(timer);
                                window.removeEventListener('message', onMsg);
                                resolve(ev.data);
                            }}
                        }});
                        const pageNonce = document.querySelector('script[nonce]')?.nonce || '';
                        const f = document.createElement('iframe');
                        f.setAttribute('sandbox', 'allow-scripts');
                        f.srcdoc = `<script type="module" nonce="${{pageNonce}}">
                            const out = {{ tag: 'm0b-sandbox', origin: window.origin, bootTokens: 0, relThemeTokens: 0, dispatchKeys: 0, pluginBlocked: false }};
                            try {{
                                const m = await import(${{JSON.stringify({json.dumps(boot_url)})}});
                                const tm = await import(${{JSON.stringify({json.dumps(theme_idx_url)})}});
                                const dm = await import(${{JSON.stringify({json.dumps(dispatch_url)})}});
                                out.bootTokens = Array.isArray(m.theme?.THEME_TOKEN_NAMES) ? m.theme.THEME_TOKEN_NAMES.length : -1;
                                out.relThemeTokens = Array.isArray(tm.THEME_TOKEN_NAMES) ? tm.THEME_TOKEN_NAMES.length : -1;
                                out.dispatchKeys = Object.keys(dm).length;
                            }} catch (e) {{
                                out.bootErr = String(e);
                            }}
                            try {{
                                const r = await fetch(${{JSON.stringify({json.dumps(plugin_url)})}});
                                out.pluginStatus = r.status;
                            }} catch (_e) {{
                                out.pluginBlocked = true;
                            }}
                            parent.postMessage(out, '*');
                        <\\/script>`;
                        document.body.appendChild(f);
                    }});

                    return {{
                        theme, scheme, contrast, bg, accent, ver,
                        topThemeTokens: Array.isArray(themeMod.THEME_TOKEN_NAMES) ? themeMod.THEME_TOKEN_NAMES.length : -1,
                        topDispatchKeys: Object.keys(dispatchMod).length,
                        pluginSecret: pluginMod.SECRET_PLUGIN,
                        svgXssRan: Boolean(window.__IMP_SVG_XSS),
                        unnoncedRan: Boolean(window.__IMP_UNNONCED_RAN),
                        evalBlocked, violations, frameRes,
                    }};
                }})()"""
                res = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                assert "exceptionDetails" not in res, res
                if res["result"]["value"].get("needsReload"):
                    await call("Page.reload")
                    while True:
                        ev = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        record_event(ev)
                        if ev.get("method") == "Page.loadEventFired":
                            break
                    res = await call("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    assert "exceptionDetails" not in res, res
                v = res["result"]["value"]
                assert not bad_http, f"unexpected >=400 subresource responses on /v2: {bad_http}"
                assert v["theme"] == "warm-paper", v
                assert v["scheme"] == "dark", v
                assert v["contrast"] == "more", v
                assert v["bg"] and v["accent"], v
                assert v["topThemeTokens"] == 44, v
                assert v["topDispatchKeys"] > 0, v
                assert v["pluginSecret"] == 42, v
                assert v["svgXssRan"] is False, v
                assert v["ver"]["asset_manifest_hash"] == expected_ver, v
                assert v["ver"]["build_id"].endswith(expected_ver), v
                assert isinstance(v["ver"]["schema_version"], int) and v["ver"]["schema_version"] >= 1, v
                assert isinstance(v["ver"]["min_client_schema"], int) and v["ver"]["min_client_schema"] >= 1, v
                assert v["unnoncedRan"] is False, v
                assert v["evalBlocked"] is True, v
                assert "script-src-elem" in v["violations"], v
                assert "style-src-elem" in v["violations"], v
                fr = v["frameRes"]
                assert fr["origin"] == "null", fr
                assert fr["bootTokens"] == 44, fr
                assert fr["relThemeTokens"] == 44, fr
                assert fr["dispatchKeys"] > 0, fr
                assert fr["pluginBlocked"] is True, fr

        asyncio.run(run())
    finally:
        proc.kill()
        proc.wait(timeout=5)
"#;

    let out = crate::common::run_cdp_python_script(
        py,
        &[
            &v2_url,
            &boot_url,
            &theme_idx_url,
            &dispatch_url,
            &plugin_url,
            &plugin_svg_url,
            &expected_ver,
        ],
    )
    .await;
    u.end().await;
    if let Some(out) = out {
        assert!(
            out.status.success(),
            "m0b_v2_shell_live_chrome_cdp failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn m0b_doctor_10g_budget_gate_precision() {
    use std::path::Path;
    use std::process::Command;

    let ui_manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = ui_manifest_dir.parent().expect("repo root");
    let doctor = std::env::var_os("IMP_DOCTOR_SH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| repo_root.join("verifiers/doctor.sh"));
    assert!(
        doctor.is_file(),
        "doctor.sh must exist at {}",
        doctor.display()
    );
    let verifiers_dir = doctor.parent().expect("verifiers dir");
    let in_runfiles = !repo_root.join("Cargo.toml").is_file();
    if in_runfiles
        && !Command::new("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    {
        eprintln!("skipping doctor.sh #10g subprocess check: python3 unavailable in sandbox");
        return;
    }

    // 0. Regression lock for `verifiers/_js_minify.py`: regex literals opening `${...}` template
    // interpolations (spaces, `/*...*/`, escaped slashes, nested templates), property-access
    // keywords (`obj.default / 2`), and CSS quoted string literals (`content: " > "`, `'a, b; }'`).
    let minifier_check = Command::new("python3")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .arg("-c")
        .arg(
            r#"
import sys
sys.path.insert(0, sys.argv[1])
from _js_minify import minify_css, minify_js

js_cases = [
    ("const s = `${/[ ]/.test(u)}`;", "const s=`${/[ ]/.test(u)}`;"),
    ("const s = `${/a  b/.test(x)}`;", "const s=`${/a  b/.test(x)}`;"),
    (r"const s = `${/a\/b/.test(x)}`;", r"const s=`${/a\/b/.test(x)}`;"),
    ("const s = `${/a/ /*b*/.test(u)}`;", "const s=`${/a/.test(u)}`;"),
    ("const s = `${/a/*b*/.test(u)}`;", "const s=`${/a/ *b*/.test(u)}`;"),
    ("const s = `${/a/*b}`;", "const s=`${/a/ *b}`;"),
    (r"const s = `${/a\/\*b\*\//.test(u)}`;", r"const s=`${/a\/\*b\*\//.test(u)}`;"),
    ("const s = `${x}${/[  / ]/gi.test(y)}`;", "const s=`${x}${/[  / ]/gi.test(y)}`;"),
    ("const s = `${`${/  /.test(z)}`}`;", "const s=`${`${/  /.test(z)}`}`;"),
    ("const n = obj.default / 2 + obj.in / 3;", "const n=obj.default/2+obj.in/3;"),
    ("if (a) /x  y/.test(b);", "if(a)/x  y/.test(b);"),
]
for raw, want in js_cases:
    got = minify_js(raw)
    assert got == want, f"{raw!r} -> {got!r} != {want!r}"

css_raw = "a::after { content: \" > \"; --sep: 'a, b; }'; margin: 0 /* comment */ 4px; width: calc(100% - 2px); }"
css_want = "a::after{content:\" > \";--sep:'a, b; }';margin:0 4px;width:calc(100% - 2px)}\n"
got_css = minify_css(css_raw)
assert got_css == css_want, f"{got_css!r} != {css_want!r}"
"#,
        )
        .arg(verifiers_dir)
        .output()
        .expect("run _js_minify.py check");
    assert!(
        minifier_check.status.success(),
        "_js_minify.py regression check failed:\n{}",
        String::from_utf8_lossy(&minifier_check.stderr)
    );

    if in_runfiles {
        // Under sandboxed runfiles, `_js_minify.py` ran above; stage a self-contained scratch
        // `verifiers/` + hermetic `cargo` stub (matching `parallel_litmus_test.rs`) and run `#10g`.
        let fix = tempfile::tempdir().expect("tempdir");
        let root = fix.path();
        std::fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"core\", \"imp\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("AGENTS.md"), "# Agents\n").unwrap();
        for dir in [
            "core/src/plugin",
            "imp/src",
            "plugins",
            "verifiers",
            "bin",
            "ui/dist",
            "ui/theme",
            "ui/src",
        ] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let vdir = root.join("verifiers");
        let scratch_doctor = vdir.join("doctor.sh");
        std::fs::copy(&doctor, &scratch_doctor).unwrap();
        std::fs::copy(
            doctor.with_file_name("_js_minify.py"),
            vdir.join("_js_minify.py"),
        )
        .unwrap();
        std::fs::copy(
            doctor.with_file_name("_path_guards.py"),
            vdir.join("_path_guards.py"),
        )
        .unwrap();
        for name in ["compile.sh", "test.sh", "mutants.sh", "README.md"] {
            std::fs::write(vdir.join(name), "#!/usr/bin/env bash\nexit 0\n").unwrap();
        }
        let cargo_stub = root.join("bin/cargo");
        std::fs::write(&cargo_stub, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cargo_stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&scratch_doctor, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        for (pkg, name) in [
            ("core", "impromptu-core"),
            ("imp", "impromptu"),
        ] {
            std::fs::write(
                root.join(format!("{pkg}/Cargo.toml")),
                format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            )
            .unwrap();
        }
        std::fs::write(
            root.join("core/src/plugin/protocol.rs"),
            "pub struct ToolDecl;\npub struct EmitMsg;\n",
        )
        .unwrap();
        std::fs::write(root.join("README.md"), "# Fixture\n").unwrap();
        std::fs::write(
            root.join("core/README.md"),
            "# Core\nSee plugins/README.md, imp/README.md, and src/lib.rs.\n",
        )
        .unwrap();
        std::fs::write(root.join("imp/README.md"), "# Imp\nSee core/README.md, plugins/README.md, imp/src/lib.rs, imp/src/lifecycle.rs, and imp/src/bin/imp.rs.\n").unwrap();
        std::fs::write(root.join("plugins/README.md"), "# Plugins\n").unwrap();
        std::fs::write(root.join("ui/theme/tokens.css"), "@layer tokens{}\n").unwrap();
        std::fs::write(
            root.join("ui/src/frame.rs"),
            "fn build_frame_csp_with_base_path() -> Result<String, String> { Ok(format!(\"default-src 'none'; connect-src 'none'; sandbox allow-scripts\")) }\n",
        )
        .unwrap();
        let path_with_stub = {
            let mut paths = vec![root.join("bin")];
            if let Some(existing) = std::env::var_os("PATH") {
                paths.extend(std::env::split_paths(&existing));
            }
            std::env::join_paths(paths).unwrap()
        };
        let out = Command::new("bash")
            .arg(&scratch_doctor)
            .arg("--strict")
            .arg("--root")
            .arg(root)
            .env("PATH", path_with_stub)
            .output()
            .expect("run doctor.sh under runfiles");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success() && combined.contains("missing packed ui/dist/theme.css"),
            "{combined}"
        );
        return;
    }

    let fix = tempfile::tempdir().expect("tempdir");
    let root = fix.path();
    for f in ["Cargo.toml", "AGENTS.md"] {
        std::fs::copy(repo_root.join(f), root.join(f)).unwrap();
    }
    for dir in ["core/src/plugin", "imp/src", "plugins"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    for rel in ["core/Cargo.toml", "imp/Cargo.toml"] {
        std::fs::copy(repo_root.join(rel), root.join(rel)).unwrap();
    }
    std::fs::write(
        root.join("core/src/plugin/protocol.rs"),
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    )
    .unwrap();
    std::fs::write(root.join("README.md"), "# Fixture\n").unwrap();
    std::fs::write(
        root.join("core/README.md"),
        "# Core\nSee plugins/README.md, imp/README.md, and src/lib.rs.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("imp/README.md"),
        "# Imp\nSee core/README.md, plugins/README.md, imp/src/lib.rs, imp/src/lifecycle.rs, and imp/src/bin/imp.rs.\n",
    )
    .unwrap();
    std::fs::write(
        root.join("plugins/README.md"),
        "# Plugins\nShell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker Skills Console Telemetry Tracing Tape\n",
    )
    .unwrap();
    std::fs::create_dir_all(root.join("verifiers")).unwrap();
    for entry in std::fs::read_dir(repo_root.join("verifiers")).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, root.join("verifiers").join(p.file_name().unwrap())).unwrap();
        }
    }
    std::fs::create_dir_all(root.join("ui/dist")).unwrap();
    for entry in std::fs::read_dir(ui_manifest_dir.join("dist")).unwrap() {
        let p = entry.unwrap().path();
        if p.is_file() {
            std::fs::copy(&p, root.join("ui/dist").join(p.file_name().unwrap())).unwrap();
        }
    }
    std::fs::create_dir_all(root.join("ui/theme")).unwrap();
    std::fs::copy(
        ui_manifest_dir.join("theme/tokens.css"),
        root.join("ui/theme/tokens.css"),
    )
    .unwrap();
    std::fs::create_dir_all(root.join("ui/src")).unwrap();
    std::fs::copy(
        ui_manifest_dir.join("src/sse.rs"),
        root.join("ui/src/sse.rs"),
    )
    .unwrap();
    std::fs::copy(
        ui_manifest_dir.join("src/frame.rs"),
        root.join("ui/src/frame.rs"),
    )
    .unwrap();

    // Deterministic high-entropy pseudo-random base62 payload (~52 KiB after gzip -9).
    let make_blob = |seed: u64, len: usize| -> String {
        const ALPHA: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
        let mut s = seed;
        let mut out = String::with_capacity(len);
        for _ in 0..len {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            out.push(ALPHA[(s as usize) % ALPHA.len()] as char);
        }
        out
    };
    let put_js = |ts_rel: &str, js_rel: &str, body: &str| {
        let tp = root.join(ts_rel);
        let jp = root.join(js_rel);
        std::fs::create_dir_all(tp.parent().unwrap()).unwrap();
        std::fs::create_dir_all(jp.parent().unwrap()).unwrap();
        std::fs::write(&tp, "export const X = 1;\n").unwrap();
        std::fs::write(
            &jp,
            format!(
                "// Code generated by tsc from {ts_rel}. DO NOT EDIT.\n// @generated\n{body}\n"
            ),
        )
        .unwrap();
    };
    let run_doctor = || -> (bool, String) {
        let out = Command::new("bash")
            .arg(&doctor)
            .arg("--strict")
            .arg("--root")
            .arg(root)
            .output()
            .expect("run doctor.sh");
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), combined)
    };

    // 1. Excluded files (`transports/memory.js`, `sw.js`, `plot_math.js`) and
    // stripped JSDoc/line comments/whitespace must NOT trip either the `<= 12 KiB` per-module or
    // `<= 118 KiB` cumulative unmangled-stripped `@imp/core` budget.
    let blob = make_blob(0x9e37_79b9_7f4a_7c15, 100_000);
    let huge = format!("export const PAYLOAD = '{blob}';");
    put_js(
        "ui/core/transports/memory.ts",
        "ui/core/dist/transports/memory.js",
        &huge,
    );
    put_js(
        "ui/core/transports/memory.ts",
        "ui/core/transports/dist/memory.js",
        &huge,
    );
    put_js("ui/core/sw.ts", "ui/core/dist/sw.js", &huge);
    put_js("ui/core/plot_math.ts", "ui/core/dist/plot_math.js", &huge);
    put_js(
        "ui/core/tiny.ts",
        "ui/core/dist/tiny.js",
        &format!("/* {blob} */\n// {blob}\nexport const ok = `${{/[ ]/.test(' ')}}`;"),
    );
    let (_, out1) = run_doctor();
    assert!(
        out1.contains("=== [arch-audit]"),
        "doctor.sh must reach [arch-audit]:\n{out1}"
    );
    assert!(
        !out1.contains("bundle-and-supply-chain"),
        "excluded core files or comments tripped #10g:\n{out1}"
    );

    // 2. Per-module gate: a single `ui/core/dist/foo.js` > 12 KiB stripped-gz (well under 118 KiB
    // cumulative) fails closed with exit 1.
    let single_bloat = make_blob(0x517c_c1b7_2722_0a95, 20_000);
    put_js(
        "ui/core/foo.ts",
        "ui/core/dist/foo.js",
        &format!("export const F = '{single_bloat}';"),
    );
    let (ok2, out2) = run_doctor();
    assert!(
        !ok2 && out2.contains("exceeds 12KiB (12288B) per-module budget"),
        "expected 12KiB per-module failure:\n{out2}"
    );
    assert!(
        !out2.contains("exceeds 118KiB (120832B) budget"),
        "single ~15KiB module must not trip 118KiB cumulative gate:\n{out2}"
    );
    std::fs::remove_file(root.join("ui/core/foo.ts")).unwrap();
    std::fs::remove_file(root.join("ui/core/dist/foo.js")).unwrap();

    // 3. Main-thread (`<= 114 KiB`, excl. `host/sse_worker.js`) & cumulative (`<= 118 KiB`) gates:
    // 11 main-thread modules (~10.6 KiB each, ~116.1 KiB joint) pass the per-module and 118 KiB
    // cumulative gates while failing the 114 KiB main-thread gate; adding a 12th (~126.7 KiB joint)
    // also fails 118 KiB; putting the 11th module in `ui/core/host/dist/sse_worker.js` (~105.6 KiB
    // main-thread, ~116.1 KiB cumulative) passes both.
    for idx in 0..11_u64 {
        let chunk = make_blob(
            0x94d0_49bb_1331_11eb ^ (idx + 1).wrapping_mul(0x1000_0003),
            14_350,
        );
        put_js(
            &format!("ui/core/mod{idx}.ts"),
            &format!("ui/core/dist/mod{idx}.js"),
            &format!("export const M{idx} = '{chunk}';"),
        );
    }
    let (ok2a, out2a) = run_doctor();
    assert!(
        !ok2a && out2a.contains("exceeds 114KiB (116736B) budget"),
        "expected 114KiB main-thread failure:\n{out2a}"
    );
    assert!(
        !out2a.contains("exceeds 118KiB (120832B) budget"),
        "~116.1KiB must not trip 118KiB cumulative gate:\n{out2a}"
    );
    {
        let idx = 11_u64;
        let chunk = make_blob(
            0x94d0_49bb_1331_11eb ^ (idx + 1).wrapping_mul(0x1000_0003),
            14_350,
        );
        put_js(
            &format!("ui/core/mod{idx}.ts"),
            &format!("ui/core/dist/mod{idx}.js"),
            &format!("export const M{idx} = '{chunk}';"),
        );
    }
    let (ok2b, out2b) = run_doctor();
    assert!(
        !ok2b
            && out2b.contains("exceeds 114KiB (116736B) budget")
            && out2b.contains("exceeds 118KiB (120832B) budget"),
        "expected 114KiB + 118KiB cumulative failure:\n{out2b}"
    );
    assert!(
        !out2b.contains("exceeds 12KiB (12288B) per-module budget"),
        "sub-12KiB modules must not trip per-module gate:\n{out2b}"
    );
    for idx in 10..12_u64 {
        std::fs::remove_file(root.join(format!("ui/core/mod{idx}.ts"))).unwrap();
        std::fs::remove_file(root.join(format!("ui/core/dist/mod{idx}.js"))).unwrap();
    }
    let worker_chunk = make_blob(0x94d0_49bb_1331_11eb ^ 99_u64.wrapping_mul(0x1000_0003), 14_350);
    put_js(
        "ui/core/host/sse_worker.ts",
        "ui/core/host/dist/sse_worker.js",
        &format!("export const W = '{worker_chunk}';"),
    );
    let (_, out2c) = run_doctor();
    assert!(
        !out2c.contains("bundle-and-supply-chain"),
        "off-main-thread host/sse_worker.js must count only toward 118KiB cumulative cap:\n{out2c}"
    );
    std::fs::remove_file(root.join("ui/core/host/sse_worker.ts")).unwrap();
    std::fs::remove_file(root.join("ui/core/host/dist/sse_worker.js")).unwrap();
    for idx in 0..10_u64 {
        std::fs::remove_file(root.join(format!("ui/core/mod{idx}.ts"))).unwrap();
        std::fs::remove_file(root.join(format!("ui/core/dist/mod{idx}.js"))).unwrap();
    }

    // 3b. Tampered `asset_manifest_hash` and drifted `embedded_assets.in` both fail closed.
    let saved_manifest = std::fs::read_to_string(root.join("ui/dist/asset_manifest.json")).unwrap();
    let mut mval: serde_json::Value = serde_json::from_str(&saved_manifest).unwrap();
    let fake_hash = if mval["asset_manifest_hash"]
        .as_str()
        .unwrap_or("")
        .starts_with('0')
    {
        "1111111111111111"
    } else {
        "0000000000000000"
    };
    mval["asset_manifest_hash"] = serde_json::json!(fake_hash);
    mval["ui_version"] = serde_json::json!(fake_hash);
    std::fs::write(root.join("ui/dist/asset_manifest.json"), mval.to_string()).unwrap();
    let (ok_mh, out_mh) = run_doctor();
    assert!(
        !ok_mh && out_mh.contains("does not match canonical hash of assets table"),
        "expected tampered asset_manifest_hash failure:\n{out_mh}"
    );
    std::fs::write(root.join("ui/dist/asset_manifest.json"), &saved_manifest).unwrap();

    let saved_emb = std::fs::read_to_string(root.join("ui/dist/embedded_assets.in")).unwrap();
    std::fs::write(root.join("ui/dist/embedded_assets.in"), "&[]\n").unwrap();
    let (ok_emb, out_emb) = run_doctor();
    assert!(
        !ok_emb && out_emb.contains("embedded_assets.in keys drifted from asset_manifest.json"),
        "expected drifted embedded_assets.in failure:\n{out_emb}"
    );
    std::fs::write(root.join("ui/dist/embedded_assets.in"), &saved_emb).unwrap();

    // 4. boot.css (> 8 KiB gz), critical boot pack (> 30 KiB gz), theme.css (> 4 KiB gz), and
    // missing theme.css all fail closed with exit 1.
    let saved_boot_css = std::fs::read(root.join("ui/dist/boot.css")).unwrap();
    let blob_boot_css = make_blob(0x6c62_272e_07bb_0142, 14_000);
    std::fs::write(
        root.join("ui/dist/boot.css"),
        format!("@layer base{{:root{{--b:'{blob_boot_css}'}}}}\n"),
    )
    .unwrap();
    let (ok_bcss, out_bcss) = run_doctor();
    assert!(
        !ok_bcss && out_bcss.contains("exceeds 8KiB (8192B) budget"),
        "expected 8KiB boot.css failure:\n{out_bcss}"
    );
    std::fs::write(root.join("ui/dist/boot.css"), &saved_boot_css).unwrap();

    let saved_boot_js = std::fs::read(root.join("ui/dist/boot.js")).unwrap();
    let blob_boot_js = make_blob(0xd6e8_feb8_6659_fd93, 45_000);
    std::fs::write(
        root.join("ui/dist/boot.js"),
        format!(
            "// Code generated by tsc from ui/theme/index.ts (packed by build_frontend.sh). DO NOT EDIT.\nexport const B = '{blob_boot_js}';\n"
        ),
    )
    .unwrap();
    let (ok_bjs, out_bjs) = run_doctor();
    assert!(
        !ok_bjs && out_bjs.contains("exceeds 30KiB (30720B) budget"),
        "expected 30KiB critical boot failure:\n{out_bjs}"
    );
    std::fs::write(root.join("ui/dist/boot.js"), &saved_boot_js).unwrap();

    let blob3 = make_blob(0x2545_f491_4f6c_dd1d, 8_000);
    std::fs::write(
        root.join("ui/dist/theme.css"),
        format!(":root{{--imp-extra:'{blob3}'}}\n"),
    )
    .unwrap();
    let (ok3, out3) = run_doctor();
    assert!(
        !ok3 && out3.contains("exceeds 4KiB (4096B) budget"),
        "expected 4KiB theme.css failure:\n{out3}"
    );

    std::fs::remove_file(root.join("ui/dist/theme.css")).unwrap();
    let (ok4, out4) = run_doctor();
    assert!(
        !ok4 && out4.contains("missing packed ui/dist/theme.css"),
        "expected missing theme.css failure:\n{out4}"
    );
}

async fn ui_drive_http(
    addr: std::net::SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let rep = raw_http(
        addr,
        method,
        path,
        headers,
        if body.is_empty() && method == "GET" {
            None
        } else {
            Some(body)
        },
    )
    .await;
    let text = rep.body();
    let json = serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({ "raw": text }));
    (rep.status, json)
}

async fn recv_drive_req(sse: &mut SseConn, label: &str) -> Value {
    sse.buf.clear();
    let buf = sse
        .until(
            3,
            |b| {
                b.split_once("event: ui_drive_req")
                    .is_some_and(|(_, r)| r.contains("\n\n"))
            },
            label,
        )
        .await;
    for block in buf.split("\n\n") {
        let mut is_req = false;
        let mut data = None;
        for line in block.lines() {
            if let Some(rest) = line.strip_prefix("event:") {
                is_req = rest.trim() == "ui_drive_req";
            } else if let Some(rest) = line.strip_prefix("data:") {
                data = Some(rest.trim());
            }
        }
        if is_req {
            if let Some(raw) = data {
                return serde_json::from_str::<Value>(raw)
                    .unwrap_or_else(|e| panic!("bad ui_drive_req json for {label}: {e}: {raw}"));
            }
        }
    }
    panic!("missing ui_drive_req for {label}: {buf}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2c_ui_drive_constant_time_nonce_replay_and_spoof_rejection() {
    use impromptu_ui::api_ui_drive::{TurnTokenSpec, TURN_TOKEN_HEADER};

    let u = Ui::start_cfg("m2c_nonce.db", |c| c).await;
    let tok = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-nonce", "agent:driver"))
        .unwrap();
    assert!(tok.starts_with("impt_") && tok.len() == 69);

    let mut sse_a = SseConn::connect(u.addr, "/api/events?tab_id=tab_a")
        .await
        .unwrap();
    let mut sse_b = SseConn::connect(u.addr, "/api/events?tab_id=tab_b")
        .await
        .unwrap();
    sse_a
        .until(3, |b| b.contains("event: hello"), "hello a")
        .await;
    sse_b
        .until(3, |b| b.contains("event: hello"), "hello b")
        .await;

    let (addr, ta, tb) = (u.addr, tok.clone(), tok.clone());
    let call_a = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &ta)],
            r#"{"tab_id":"tab_a","tool":"swarm__post","args":{"text":"hi"},"expect_epoch":7}"#,
        )
        .await
    });
    let call_b = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &tb)],
            r#"{"tab_id":"tab_b","tool":"ui__inspect","args":{}}"#,
        )
        .await
    });

    let req_a = recv_drive_req(&mut sse_a, "req_a").await;
    let req_b = recv_drive_req(&mut sse_b, "req_b").await;
    let (id_a, nonce_a) = (
        req_a["req_id"].as_str().unwrap(),
        req_a["reply_nonce"].as_str().unwrap(),
    );
    let (id_b, nonce_b) = (
        req_b["req_id"].as_str().unwrap(),
        req_b["reply_nonce"].as_str().unwrap(),
    );
    assert_eq!(nonce_a.len(), 32);
    assert_eq!(nonce_b.len(), 32);
    assert_ne!(
        nonce_a, nonce_b,
        "per-call 128-bit nonces must never repeat"
    );
    assert_eq!(req_a["expect_epoch"], 7);
    assert_eq!(u.srv.pending_ui_drive_calls(), 2);

    // 1-bit flip in first byte and last byte.
    let mut bytes_a = hex::decode(nonce_a).unwrap();
    bytes_a[0] ^= 0x01;
    let flip_first = hex::encode(&bytes_a);
    bytes_a[0] ^= 0x01;
    bytes_a[15] ^= 0x01;
    let flip_last = hex::encode(&bytes_a);

    for (case, payload, exp_status, exp_code) in [
        (
            "missing nonce",
            json!({"req_id": id_a, "tab_id": "tab_a", "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "short nonce",
            json!({"req_id": id_a, "tab_id": "tab_a", "reply_nonce": &nonce_a[..31], "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "long nonce",
            json!({"req_id": id_a, "tab_id": "tab_a", "reply_nonce": format!("{nonce_a}a"), "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "non-hex nonce",
            json!({"req_id": id_a, "tab_id": "tab_a", "reply_nonce": "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz", "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "1-bit flip msb",
            json!({"req_id": id_a, "tab_id": "tab_a", "reply_nonce": flip_first, "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "1-bit flip lsb",
            json!({"req_id": id_a, "tab_id": "tab_a", "reply_nonce": flip_last, "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "unknown req_id",
            json!({"req_id": "dr_999999_deadbeef", "tab_id": "tab_a", "reply_nonce": nonce_a, "ok": true}),
            404,
            "E_UNKNOWN_REQ",
        ),
        (
            "cross-call req_id",
            json!({"req_id": id_b, "tab_id": "tab_b", "reply_nonce": nonce_a, "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
        (
            "wrong tab_id",
            json!({"req_id": id_a, "tab_id": "tab_b", "reply_nonce": nonce_a, "ok": true}),
            403,
            "E_BAD_NONCE",
        ),
    ] {
        let (st, body) = ui_drive_http(
            u.addr,
            "POST",
            "/api/ui/drive_reply",
            &[],
            &payload.to_string(),
        )
        .await;
        assert_eq!(
            (st, body["code"].as_str()),
            (exp_status, Some(exp_code)),
            "case '{case}': {body}"
        );
    }
    // Wrong browser principal with exact (req_id, tab_id, reply_nonce) must fail 403 E_BAD_NONCE.
    let valid_a = json!({
        "req_id": id_a, "tab_id": "tab_a", "reply_nonce": nonce_a,
        "ok": true, "surface_tainted": false, "result": {"posted": 1}, "client_op_id": "op_1", "outcome": "applied"
    });
    let (st_princ, body_princ) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("x-impromptu-principal", "agent:spoof")],
        &valid_a.to_string(),
    )
    .await;
    assert_eq!(
        (st_princ, body_princ["code"].as_str()),
        (403, Some("E_BAD_NONCE"))
    );
    assert_eq!(
        u.srv.pending_ui_drive_calls(),
        2,
        "spoofed replies must never resolve either pending call"
    );
    assert!(!call_a.is_finished() && !call_b.is_finished());

    // Legitimate reply resolves strictly call_a; call_b remains pending.
    let (st_ok_a, _) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[],
        &valid_a.to_string(),
    )
    .await;
    assert_eq!(st_ok_a, 200);
    let (res_a_st, res_a) = call_a.await.unwrap();
    assert_eq!(res_a_st, 200);
    assert_eq!(res_a["result"]["posted"], 1);
    assert_eq!(res_a["client_op_id"], "op_1");
    assert_eq!(res_a["outcome"], "applied");
    assert_eq!(u.srv.pending_ui_drive_calls(), 1);
    assert!(!call_b.is_finished());

    // Replaying the already-consumed nonce fails 404 E_UNKNOWN_REQ and leaves call_b untouched.
    let (st_replay, body_replay) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[],
        &valid_a.to_string(),
    )
    .await;
    assert_eq!(
        (st_replay, body_replay["code"].as_str()),
        (404, Some("E_UNKNOWN_REQ"))
    );
    assert!(!call_b.is_finished());

    // Resolve call_b cleanly and assert zero pending entries.
    let valid_b = json!({"req_id": id_b, "tab_id": "tab_b", "reply_nonce": nonce_b, "ok": true, "result": {"ok": 2}});
    assert_eq!(
        ui_drive_http(
            u.addr,
            "POST",
            "/api/ui/drive_reply",
            &[],
            &valid_b.to_string()
        )
        .await
        .0,
        200
    );
    assert_eq!(call_b.await.unwrap().0, 200);
    assert_eq!(u.srv.pending_ui_drive_calls(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2c_ui_drive_turn_token_auth_isolation_and_body_cap() {
    use impromptu_ui::api_ui_drive::{TurnTokenSpec, MAX_UI_DRIVE_BODY_BYTES, TURN_TOKEN_HEADER};
    use std::time::Duration;

    let session_tok = "sess_secret_not_a_turn_token";
    let u = Ui::start_cfg("m2c_auth.db", |mut c| {
        c.auth_token = Some(session_tok.into());
        c
    })
    .await;
    let turn_tok = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-auth", "agent:a"))
        .unwrap();
    let mut short_spec = TurnTokenSpec::new("turn-exp", "agent:a");
    short_spec.ttl = Some(Duration::from_millis(25));
    let exp_tok = u.srv.mint_turn_token(short_spec).unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 1. Unauthenticated, wrong token, duplicate header, and browser session token all fail 401.
    for path in ["/api/ui/state", "/api/ui/tools", "/api/ui/call"] {
        assert_eq!(ui_drive_http(u.addr, "POST", path, &[], "{}").await.0, 401);
        assert_eq!(
            ui_drive_http(
                u.addr,
                "POST",
                path,
                &[(TURN_TOKEN_HEADER, "impt_wrong")],
                "{}"
            )
            .await
            .0,
            401
        );
        assert_eq!(
            ui_drive_http(
                u.addr,
                "POST",
                path,
                &[
                    (TURN_TOKEN_HEADER, &turn_tok),
                    (TURN_TOKEN_HEADER, &turn_tok)
                ],
                "{}"
            )
            .await
            .0,
            401
        );
        assert_eq!(
            ui_drive_http(
                u.addr,
                "POST",
                path,
                &[("Authorization", &format!("Bearer {session_tok}"))],
                "{}"
            )
            .await
            .0,
            401,
            "browser session bearer must not authorize {path}"
        );
    }
    assert_eq!(
        ui_drive_http(u.addr, "GET", "/api/ui/clients", &[], "")
            .await
            .0,
        401
    );
    // Turn token cannot access general session API, while both Authorization Bearer and x-imp-turn-token work on drive endpoints.
    assert_eq!(
        ui_drive_http(
            u.addr,
            "GET",
            "/api/state",
            &[("Authorization", &format!("Bearer {turn_tok}"))],
            ""
        )
        .await
        .0,
        401
    );
    assert_eq!(
        ui_drive_http(
            u.addr,
            "POST",
            "/api/ui/state",
            &[("Authorization", &format!("Bearer {turn_tok}"))],
            "{}"
        )
        .await,
        (
            503,
            json!({"ok": false, "code": "E_NO_UI_CLIENT", "error": "no live UI client connected"})
        )
    );
    assert_eq!(
        ui_drive_http(
            u.addr,
            "GET",
            "/api/ui/clients",
            &[(TURN_TOKEN_HEADER, &turn_tok)],
            ""
        )
        .await
        .0,
        200
    );

    // 2. Expired and revoked turn tokens fail 403 E_FORBIDDEN.
    let (st_exp, b_exp) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &exp_tok)],
        "{}",
    )
    .await;
    assert_eq!((st_exp, b_exp["code"].as_str()), (403, Some("E_FORBIDDEN")));
    assert_eq!(
        ui_drive_http(
            u.addr,
            "GET",
            "/api/ui/clients",
            &[(TURN_TOKEN_HEADER, &exp_tok)],
            ""
        )
        .await
        .0,
        403
    );

    let fresh_tok = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-big", "agent:a"))
        .unwrap();
    assert!(u.srv.revoke_turn_token(&turn_tok));
    let (st_rev, b_rev) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &turn_tok)],
        "{}",
    )
    .await;
    assert_eq!((st_rev, b_rev["code"].as_str()), (403, Some("E_FORBIDDEN")));

    // 3. Oversized > 64 KiB args and replies fail 413 E_TOO_LARGE (and prototype keys fail 400).
    let oversized = format!(
        r#"{{"tool":"x","args":{{"blob":"{}"}}}}"#,
        "a".repeat(MAX_UI_DRIVE_BODY_BYTES)
    );
    let (st_413, b_413) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/call",
        &[(TURN_TOKEN_HEADER, &fresh_tok)],
        &oversized,
    )
    .await;
    assert_eq!((st_413, b_413["code"].as_str()), (413, Some("E_TOO_LARGE")));
    let (st_413_rep, b_413_rep) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("Authorization", &format!("Bearer {session_tok}"))],
        &oversized,
    )
    .await;
    assert_eq!(
        (st_413_rep, b_413_rep["code"].as_str()),
        (413, Some("E_TOO_LARGE"))
    );
    let (st_proto, b_proto) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/call",
        &[(TURN_TOKEN_HEADER, &fresh_tok)],
        r#"{"tool":"x","args":{"__proto__":{"polluted":1}}}"#,
    )
    .await;
    assert_eq!(
        (st_proto, b_proto["code"].as_str()),
        (400, Some("E_INVALID_ARGS"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2c_ui_drive_multitab_routing_passthrough_disconnect_timeout_and_taint() {
    use impromptu_ui::api_ui_drive::{TurnTokenSpec, MAX_INFLIGHT_PER_TAB, TURN_TOKEN_HEADER};

    let u = Ui::start_cfg("m2c_tabs.db", |c| c).await;
    let tok = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-tabs", "agent:driver"))
        .unwrap();

    // 0 tabs -> 503 E_NO_UI_CLIENT.
    let (s0, b0) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &tok)],
        "{}",
    )
    .await;
    assert_eq!((s0, b0["code"].as_str()), (503, Some("E_NO_UI_CLIENT")));

    // 1 tab + omitted tab_id -> routes to sole tab.
    let mut sse_a = SseConn::connect(u.addr, "/api/events?tab_id=tab_a")
        .await
        .unwrap();
    sse_a
        .until(3, |b| b.contains("event: hello"), "hello a")
        .await;
    let (addr, t1) = (u.addr, tok.clone());
    let sole = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/state",
            &[(TURN_TOKEN_HEADER, &t1)],
            "{}",
        )
        .await
    });
    let r1 = recv_drive_req(&mut sse_a, "sole state").await;
    assert_eq!(r1["tab_id"], "tab_a");
    assert_eq!(
        ui_drive_http(
            u.addr, "POST", "/api/ui/drive_reply", &[],
            &json!({"req_id": r1["req_id"], "tab_id": "tab_a", "reply_nonce": r1["reply_nonce"], "ok": true, "result": {"epoch": 3, "surfaceTainted": false}}).to_string(),
        ).await.0,
        200
    );
    let (sole_st, sole_b) = sole.await.unwrap();
    assert_eq!(
        (
            sole_st,
            sole_b["tab_id"].as_str(),
            sole_b["state"]["epoch"].as_u64()
        ),
        (200, Some("tab_a"), Some(3))
    );

    // 2 visible tabs + omitted tab_id -> 409 E_AMBIGUOUS_CLIENT listing both tab_a and tab_b.
    let mut sse_b = SseConn::connect(u.addr, "/api/events?tab_id=tab_b")
        .await
        .unwrap();
    sse_b
        .until(3, |b| b.contains("event: hello"), "hello b")
        .await;
    let (sa, ba) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &tok)],
        "{}",
    )
    .await;
    assert_eq!((sa, ba["code"].as_str()), (409, Some("E_AMBIGUOUS_CLIENT")));
    let tab_ids: Vec<&str> = ba["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["tab_id"].as_str())
        .collect();
    assert_eq!(tab_ids, vec!["tab_a", "tab_b"]);

    // Unknown explicit tab_id -> 404 E_NO_UI_CLIENT; explicit tab_b routes strictly to tab_b + passes through E_STALE_TARGET/E_HUMAN_ACTIVE.
    let (sm, bm) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &tok)],
        r#"{"tab_id":"tab_missing"}"#,
    )
    .await;
    assert_eq!((sm, bm["code"].as_str()), (404, Some("E_NO_UI_CLIENT")));

    for (err_code, snap) in [
        ("E_STALE_TARGET", json!({"epoch": 9})),
        ("E_HUMAN_ACTIVE", Value::Null),
        ("E_ABORTED", Value::Null),
    ] {
        let (addr, tk) = (u.addr, tok.clone());
        let h = tokio::spawn(async move {
            ui_drive_http(
                addr,
                "POST",
                "/api/ui/call",
                &[(TURN_TOKEN_HEADER, &tk)],
                r#"{"tab_id":"tab_b","tool":"ui__act","expect_epoch":8}"#,
            )
            .await
        });
        let rq = recv_drive_req(&mut sse_b, err_code).await;
        assert_eq!(rq["tab_id"], "tab_b");
        assert_eq!(rq["expect_epoch"], 8);
        let mut rep = json!({"req_id": rq["req_id"], "tab_id": "tab_b", "reply_nonce": rq["reply_nonce"], "ok": false, "code": err_code, "message": err_code});
        if !snap.is_null() {
            rep["snapshot"] = snap.clone();
        }
        assert_eq!(
            ui_drive_http(u.addr, "POST", "/api/ui/drive_reply", &[], &rep.to_string())
                .await
                .0,
            200
        );
        let (cst, cb) = h.await.unwrap();
        assert_eq!((cst, cb["code"].as_str()), (409, Some(err_code)));
        if !snap.is_null() {
            assert_eq!(cb["snapshot"]["epoch"], 9);
        }
    }

    // Bounded in-flight cap (8/tab -> 9th rejected 429 E_TOO_MANY_INFLIGHT) + SSE disconnect immediately aborts all 8 with 0 leak!
    let mut inflight = Vec::new();
    for _ in 0..MAX_INFLIGHT_PER_TAB {
        let (addr, tk) = (u.addr, tok.clone());
        inflight.push(tokio::spawn(async move {
            ui_drive_http(
                addr,
                "POST",
                "/api/ui/state",
                &[(TURN_TOKEN_HEADER, &tk)],
                r#"{"tab_id":"tab_b","timeout_ms":5000}"#,
            )
            .await
        }));
    }
    for _ in 0..50 {
        if u.srv.pending_ui_drive_calls() == MAX_INFLIGHT_PER_TAB {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(u.srv.pending_ui_drive_calls(), MAX_INFLIGHT_PER_TAB);
    let (s429, b429) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &tok)],
        r#"{"tab_id":"tab_b"}"#,
    )
    .await;
    assert_eq!(
        (s429, b429["code"].as_str()),
        (429, Some("E_TOO_MANY_INFLIGHT"))
    );
    drop(sse_b);
    for h in inflight {
        let (dst, db) = h.await.unwrap();
        assert_eq!((dst, db["code"].as_str()), (409, Some("E_ABORTED")));
    }
    assert_eq!(
        u.srv.pending_ui_drive_calls(),
        0,
        "disconnect must evict all pending entries"
    );

    // Hard timeout resolves 504 E_TIMEOUT, evicts pending call (0 leak), and rejects late reply 404.
    let (addr, tt) = (u.addr, tok.clone());
    let timed = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/state",
            &[(TURN_TOKEN_HEADER, &tt)],
            r#"{"timeout_ms":60}"#,
        )
        .await
    });
    let rto = recv_drive_req(&mut sse_a, "timeout req").await;
    let (tst, tb) = timed.await.unwrap();
    assert_eq!((tst, tb["code"].as_str()), (504, Some("E_TIMEOUT")));
    assert_eq!(u.srv.pending_ui_drive_calls(), 0);
    let (late_st, late_b) = ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rto["req_id"], "tab_id": "tab_a", "reply_nonce": rto["reply_nonce"], "ok": true, "result": {}}).to_string(),
    ).await;
    assert_eq!(
        (late_st, late_b["code"].as_str()),
        (404, Some("E_UNKNOWN_REQ"))
    );

    // Edge Case 4: surfaceTainted enforces read-only clamping on tools & 403 E_TAINTED on two-way/one-way calls while read/state/tools work.
    let (addr, t_state) = (u.addr, tok.clone());
    let st_task = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/state",
            &[(TURN_TOKEN_HEADER, &t_state)],
            "{}",
        )
        .await
    });
    let rs = recv_drive_req(&mut sse_a, "tainted state").await;
    ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rs["req_id"], "tab_id": "tab_a", "reply_nonce": rs["reply_nonce"], "ok": true, "result": {"surfaceTainted": true, "epoch": 11}}).to_string(),
    ).await;
    let (ts_code, ts_body) = st_task.await.unwrap();
    assert_eq!(
        (ts_code, ts_body["surface_tainted"].as_bool()),
        (200, Some(true))
    );
    assert!(
        u.srv.is_turn_tainted("turn-tabs"),
        "observing surfaceTainted must latch turn taint"
    );

    // Populate mixed read / two-way / one-way tools -> server clamps response to pure read-only!
    let (addr, t_tools) = (u.addr, tok.clone());
    let tools_task = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/tools",
            &[(TURN_TOKEN_HEADER, &t_tools)],
            "{}",
        )
        .await
    });
    let rt = recv_drive_req(&mut sse_a, "tainted tools").await;
    assert_eq!(rt["tainted"], true);
    assert!(
        rt.get("manifest").is_none(),
        "manifest: None must omit frame manifest so webmcp/server.ts preserves ceil.reads & scoped state.read:*: {rt}"
    );
    let mixed_tools = json!([
        {"name": "ui__inspect", "annotations": {"door": "read", "capabilities": ["ui.read"]}},
        {"name": "swarm__list", "annotations": {"door": "read", "capabilities": ["state.read:swarm"]}},
        {"name": "swarm__post", "annotations": {"door": "two-way", "capabilities": ["state.write:swarm"]}},
        {"name": "swarm__nuke", "annotations": {"door": "one-way", "capabilities": ["plugin.action:swarm.nuke"]}}
    ]);
    ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rt["req_id"], "tab_id": "tab_a", "reply_nonce": rt["reply_nonce"], "ok": true, "surface_tainted": true, "result": mixed_tools}).to_string(),
    ).await;
    let (tt_code, tt_body) = tools_task.await.unwrap();
    assert_eq!(tt_code, 200);
    assert_eq!(tt_body["surface_tainted"], true);
    let names: Vec<&str> = tt_body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, vec!["ui__inspect", "swarm__list"]);

    // Non-read calls (two-way & one-way) fail closed immediately with 403 E_TAINTED (even on a brand-new untainted turn token!).
    let fresh_turn = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-clean", "agent:driver"))
        .unwrap();
    for blocked in ["swarm__post", "swarm__nuke", "unknown__mut"] {
        for tk in [&tok, &fresh_turn] {
            let (code, body) = ui_drive_http(
                u.addr,
                "POST",
                "/api/ui/call",
                &[(TURN_TOKEN_HEADER, tk)],
                &json!({"tool": blocked, "args": {}}).to_string(),
            )
            .await;
            assert_eq!(
                (
                    code,
                    body["code"].as_str(),
                    body["surface_tainted"].as_bool()
                ),
                (403, Some("E_TAINTED"), Some(true)),
                "tool {blocked}"
            );
        }
    }
    // Read tool continues to succeed under taint, receiving tainted=true in its frame.
    let (addr, tr) = (u.addr, tok.clone());
    let ro_call = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &tr)],
            r#"{"tool":"swarm__list","args":{}}"#,
        )
        .await
    });
    let rro = recv_drive_req(&mut sse_a, "read call under taint").await;
    assert_eq!(rro["tainted"], true);
    ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rro["req_id"], "tab_id": "tab_a", "reply_nonce": rro["reply_nonce"], "ok": true, "surface_tainted": true, "result": {"rows": 2}}).to_string(),
    ).await;
    let (roc, rob) = ro_call.await.unwrap();
    assert_eq!(
        (
            roc,
            rob["result"]["rows"].as_u64(),
            rob["surface_tainted"].as_bool()
        ),
        (200, Some(2), Some(true))
    );

    // Clean sibling tab_clean is NOT cross-contaminated by tainted turn-tabs when accessed by a fresh clean turn.
    let mut sse_clean = SseConn::connect(u.addr, "/api/events?tab_id=tab_clean")
        .await
        .unwrap();
    sse_clean
        .until(3, |b| b.contains("event: hello"), "hello clean")
        .await;
    let (addr, tc1) = (u.addr, tok.clone());
    let s_tainted_turn = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/state",
            &[(TURN_TOKEN_HEADER, &tc1)],
            r#"{"tab_id":"tab_clean"}"#,
        )
        .await
    });
    let rc1 = recv_drive_req(&mut sse_clean, "tainted turn on clean tab").await;
    ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rc1["req_id"], "tab_id": "tab_clean", "reply_nonce": rc1["reply_nonce"], "ok": true, "surface_tainted": true, "result": {"surfaceTainted": false}}).to_string(),
    ).await;
    assert_eq!(s_tainted_turn.await.unwrap().1["surface_tainted"], true);

    let turn3 = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-3", "agent:driver"))
        .unwrap();
    let (addr, tc3) = (u.addr, turn3.clone());
    let clean_mut = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &tc3)],
            r#"{"tab_id":"tab_clean","tool":"swarm__post","args":{}}"#,
        )
        .await
    });
    let rc3 = recv_drive_req(&mut sse_clean, "clean turn on clean tab").await;
    assert!(rc3.get("tainted").is_none());
    ui_drive_http(
        u.addr, "POST", "/api/ui/drive_reply", &[],
        &json!({"req_id": rc3["req_id"], "tab_id": "tab_clean", "reply_nonce": rc3["reply_nonce"], "ok": true, "surface_tainted": false, "result": {"sent": true}}).to_string(),
    ).await;
    let (c3_st, c3_b) = clean_mut.await.unwrap();
    assert_eq!(
        (
            c3_st,
            c3_b["surface_tainted"].as_bool(),
            c3_b["result"]["sent"].as_bool()
        ),
        (200, Some(false), Some(true))
    );
    assert_eq!(u.srv.pending_ui_drive_calls(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn m2c_ui_drive_scoped_manifest_sse_tab_isolation_and_door_merge() {
    use impromptu_ui::api_ui_drive::{TurnTokenSpec, MAX_DRIVE_TIMEOUT_MS, TURN_TOKEN_HEADER};
    use impromptu_ui::surface_verify::CapabilityManifest;

    let u = Ui::start_cfg("m2c_r2.db", |c| c).await;

    // 1. Rejected or empty `?tab_id=` never degrades into an unbound SharedWorker sink,
    // and taking over a dead prior-principal SharedWorker tab resets all tab metadata/taint.
    assert_eq!(
        ui_drive_http(u.addr, "GET", "/api/events?tab_id=", &[], "")
            .await
            .0,
        400
    );
    assert_eq!(
        ui_drive_http(u.addr, "GET", "/api/events?tab_id=../bad", &[], "")
            .await
            .0,
        400
    );

    let (sw_a_st, _) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/clients",
        &[("x-impromptu-principal", "agent:alice")],
        r#"{"tab_id":"sw_alice","visible":true,"view":"board","title":"Alice SW"}"#,
    )
    .await;
    assert_eq!(sw_a_st, 200);
    let mut sse_bob = SseConn::connect_with_headers(
        u.addr,
        "/api/events?tab_id=tab_bob",
        &[("x-impromptu-principal", "agent:bob")],
    )
    .await
    .unwrap();
    sse_bob
        .until(3, |b| b.contains("event: hello"), "hello bob")
        .await;

    // Alice tries to connect to Bob's live `tab_bob`: must fail 403 and must NOT make `sw_alice` live.
    let (rej_st, _) = ui_drive_http(
        u.addr,
        "GET",
        "/api/events?tab_id=tab_bob",
        &[("x-impromptu-principal", "agent:alice")],
        "",
    )
    .await;
    assert_eq!(rej_st, 403);
    let tok = u
        .srv
        .mint_turn_token(TurnTokenSpec::new("turn-r2", "agent:driver"))
        .unwrap();
    let (no_sw, no_sw_b) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/state",
        &[(TURN_TOKEN_HEADER, &tok)],
        r#"{"tab_id":"sw_alice"}"#,
    )
    .await;
    assert_eq!(
        (no_sw, no_sw_b["code"].as_str()),
        (404, Some("E_NO_UI_CLIENT"))
    );

    // Bob registers an offline (no SharedWorker SSE) tainted tab with private title/view;
    // Alice takes over `dead_bob` via dedicated SSE and sees clean reset state (zero Bob leak).
    let (dead_st, _) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/clients",
        &[("x-impromptu-principal", "agent:bob")],
        r#"{"tab_id":"dead_bob","visible":true,"view":"secret_view","title":"Bob Secret","surfaceTainted":true}"#,
    )
    .await;
    assert_eq!(dead_st, 200);
    drop(sse_bob);
    let mut sse_take = SseConn::connect_with_headers(
        u.addr,
        "/api/events?tab_id=dead_bob",
        &[("x-impromptu-principal", "agent:alice")],
    )
    .await
    .unwrap();
    sse_take
        .until(3, |b| b.contains("event: hello"), "hello takeover")
        .await;
    // Ensure `sw_alice` was NOT evicted by `sse_bob`'s disconnect and becomes live only on a real unbound SSE.
    let (_, clients) = ui_drive_http(
        u.addr,
        "GET",
        "/api/ui/clients",
        &[(TURN_TOKEN_HEADER, &tok)],
        "",
    )
    .await;
    let taken = clients["tabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["tab_id"] == "dead_bob")
        .unwrap();
    assert_eq!(
        (
            taken["view"].as_str(),
            taken["title"].as_str(),
            taken["surface_tainted"].as_bool()
        ),
        (Some(""), Some(""), Some(false)),
        "dead-tab takeover must reset prior-principal view/title/taint: {taken}"
    );
    let mut sse_sw_alice = SseConn::connect_with_headers(
        u.addr,
        "/api/events",
        &[("x-impromptu-principal", "agent:alice")],
    )
    .await
    .unwrap();
    sse_sw_alice
        .until(3, |b| b.contains("event: hello"), "hello sw alice")
        .await;
    assert!(u.srv.live_ui_tabs().iter().any(|t| t.tab_id == "sw_alice"));
    drop(sse_sw_alice);

    // 2. Duplicate normalized tool names (`dup.op` one-way vs `dup__op` read) merge conservatively to OneWay
    // (getting the 125s default timeout when omitted, and failing E_TAINTED once tainted), and pane-scoped
    // `tools` queries preserve previously cached read tools from other panes.
    let (addr, tk1) = (u.addr, tok.clone());
    let t_all = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/tools",
            &[(TURN_TOKEN_HEADER, &tk1)],
            r#"{"tab_id":"dead_bob"}"#,
        )
        .await
    });
    let rq1 = recv_drive_req(&mut sse_take, "tools merge").await;
    ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("x-impromptu-principal", "agent:alice")],
        &json!({
            "req_id": rq1["req_id"], "tab_id": "dead_bob", "reply_nonce": rq1["reply_nonce"], "ok": true,
            "result": [
                {"name": "paneA__read", "annotations": {"door": "read", "capabilities": ["state.read:swarm"]}},
                {"name": "dup.op", "annotations": {"door": "one-way", "capabilities": ["plugin.action:swarm.del"]}},
                {"name": "dup__op", "annotations": {"door": "read", "capabilities": ["ui.read"]}}
            ]
        })
        .to_string(),
    )
    .await;
    assert_eq!(t_all.await.unwrap().0, 200);

    // Pane-scoped tools call retains `paneA__read` and cannot downgrade `dup__op` to read.
    let (addr, tk2) = (u.addr, tok.clone());
    let t_pane = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/tools",
            &[(TURN_TOKEN_HEADER, &tk2)],
            r#"{"tab_id":"dead_bob","pane_id":"pane_b"}"#,
        )
        .await
    });
    let rq2 = recv_drive_req(&mut sse_take, "pane tools").await;
    ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("x-impromptu-principal", "agent:alice")],
        &json!({
            "req_id": rq2["req_id"], "tab_id": "dead_bob", "reply_nonce": rq2["reply_nonce"], "ok": true,
            "result": [{"name": "dup__op", "annotations": {"door": "read", "capabilities": ["ui.read"]}}]
        })
        .to_string(),
    )
    .await;
    assert_eq!(t_pane.await.unwrap().0, 200);

    // Untainted `dup__op` call with omitted `timeout_ms` dispatches 125_000 ms one-way budget;
    // reply snapshot with top-level `{"tainted": true}` latches surface taint.
    let (addr, tk3) = (u.addr, tok.clone());
    let c_1w = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &tk3)],
            r#"{"tab_id":"dead_bob","tool":"dup__op","args":{}}"#,
        )
        .await
    });
    let rq3 = recv_drive_req(&mut sse_take, "one-way call").await;
    assert_eq!(rq3["timeout_ms"].as_u64(), Some(MAX_DRIVE_TIMEOUT_MS));
    ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("x-impromptu-principal", "agent:alice")],
        &json!({
            "req_id": rq3["req_id"], "tab_id": "dead_bob", "reply_nonce": rq3["reply_nonce"],
            "ok": false, "code": "E_STALE_TARGET", "message": "stale", "snapshot": {"tainted": true, "epoch": 9}
        })
        .to_string(),
    )
    .await;
    let (c1w_st, c1w_b) = c_1w.await.unwrap();
    assert_eq!(
        (c1w_st, c1w_b["surface_tainted"].as_bool()),
        (409, Some(true))
    );

    // Now tainted: `dup__op` is blocked 403 E_TAINTED, while `paneA__read` still dispatches;
    // a token with `manifest: Some(...)` preserves `reads` and scoped `state.read:swarm` while stripping `writes`.
    let (dup_st, dup_b) = ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/call",
        &[(TURN_TOKEN_HEADER, &tok)],
        r#"{"tab_id":"dead_bob","tool":"dup__op","args":{}}"#,
    )
    .await;
    assert_eq!((dup_st, dup_b["code"].as_str()), (403, Some("E_TAINTED")));

    let mut scoped_spec = TurnTokenSpec::new("turn-scoped", "agent:driver");
    scoped_spec.manifest = Some(CapabilityManifest {
        capabilities: vec![
            "ui.read".into(),
            "state.read:swarm".into(),
            "state.write:swarm".into(),
            "ui.navigate".into(),
        ],
        reads: Some(vec!["swarm".into()]),
        writes: Some(vec!["swarm".into()]),
        tainted: None,
    });
    let scoped_tok = u.srv.mint_turn_token(scoped_spec).unwrap();
    let (addr, tks) = (u.addr, scoped_tok);
    let c_ro = tokio::spawn(async move {
        ui_drive_http(
            addr,
            "POST",
            "/api/ui/call",
            &[(TURN_TOKEN_HEADER, &tks)],
            r#"{"tab_id":"dead_bob","tool":"paneA__read","args":{}}"#,
        )
        .await
    });
    let rq4 = recv_drive_req(&mut sse_take, "scoped tainted read").await;
    assert_eq!(
        rq4["manifest"],
        json!({"capabilities": ["ui.read", "state.read:swarm"], "reads": ["swarm"], "tainted": true})
    );
    ui_drive_http(
        u.addr,
        "POST",
        "/api/ui/drive_reply",
        &[("x-impromptu-principal", "agent:alice")],
        &json!({"req_id": rq4["req_id"], "tab_id": "dead_bob", "reply_nonce": rq4["reply_nonce"], "ok": true, "result": {"ok": 1}}).to_string(),
    )
    .await;
    assert_eq!(c_ro.await.unwrap().0, 200);
}

#[tokio::test]
async fn manifest_webmanifest_tracks_configured_theme_and_query() {
    let (tmp, db, _store) = open_store("manifest_theme.db");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        "[ui]\ntheme = \"warm-paper\"\ncolor_scheme = \"dark\"\n",
    )
    .unwrap();
    let mut cfg = ServerConfig::new(&db);
    cfg.port = 0;
    cfg.config_path = Some(cfg_path.clone());
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    let (st, body) = ui_drive_http(addr, "GET", "/manifest.webmanifest", &[], "").await;
    assert_eq!(st, 200);
    assert_eq!(body["background_color"], "#17130f");
    assert_eq!(body["theme_color"], "#17130f");

    // Explicit query overrides resolve canonical sRGB --imp-surface-1 across presets & schemes.
    for (q, expected) in [
        ("theme=default&scheme=light", "#fbfbfa"),
        ("theme=default&scheme=dark", "#101012"),
        ("theme=warm-paper&scheme=light", "#f7f3ed"),
        ("theme=warm-paper&scheme=dark", "#17130f"),
        ("theme=terminal&scheme=light", "#f2f5f4"),
        ("theme=terminal&scheme=dark", "#0c1110"),
        ("theme=terminal-one-dark&scheme=light", "#f3f4f6"),
        ("theme=terminal-one-dark&scheme=dark", "#282c34"),
        ("theme=terminal&scheme=light&contrast=more", "#ffffff"),
        ("theme=terminal&scheme=dark&contrast=more", "#050607"),
    ] {
        let (qst, qbody) =
            ui_drive_http(addr, "GET", &format!("/manifest.webmanifest?{q}"), &[], "").await;
        assert_eq!(qst, 200, "query {q}");
        assert_eq!(qbody["background_color"], expected, "bg for {q}");
        assert_eq!(qbody["theme_color"], expected, "theme_color for {q}");
    }
    srv.shutdown().await;
}

/// Live headless Chrome CDP regression test for task-6314:
/// (1) `ui_build_id` change on live SSE event auto-reloads cleanly when idle (1x, zero loop)
///     while preserving URL (`/?view=settings`).
/// (2) `ui_build_id` change while typing in an input does NOT interrupt/drop user input and
///     surfaces the one-tap Reload indicator (`data-update-available="true"`).
/// (3) Settings topbar `Reload` button at `443x862` and `1440x900` has `>=36px` touch target,
///     `0px` horizontal overflow/clip, and triggers a clean reload to the latest build.
#[tokio::test]
async fn hot_reload_live_chrome_cdp_auto_reload_busy_defer_and_settings_button() {
    let plug_tmp = tempfile::tempdir().expect("tempdir");
    let ext_ui = plug_tmp.path().join("ext_hr/ui");
    std::fs::create_dir_all(&ext_ui).unwrap();
    let js_path = ext_ui.join("panel.js");
    std::fs::write(&js_path, "export const rev = 1;\n").unwrap();
    let pr = plug_tmp.path().to_path_buf();

    let u = Ui::start_cfg("hot_reload_cdp.db", move |c| {
        // Include `models` (`quota`, default_priority 50) so `settings` (1000) is
        // non-default and `/?view=settings` is retained rather than elided to `/`
        // (specs/workbench.md).
        let mut c = c.with_embedded_plugin_assets([
            impromptu_ui::EmbeddedPluginAssetPack {
                plugin: "workbench",
                assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
            },
            impromptu_ui::EmbeddedPluginAssetPack {
                plugin: "models",
                assets: impromptu_models::EMBEDDED_UI_ASSETS,
            },
        ]);
        c.hot_reload = true;
        c.poll_ms = 25;
        c.plugin_roots.push(pr);
        c
    })
    .await;

    let settings_url = format!("http://{}/?view=settings", u.addr);
    let js_path_str = js_path.to_string_lossy().to_string();

    let py = r#"
import asyncio, json, os, subprocess, sys, tempfile, time, urllib.request, websockets

settings_url, js_path = sys.argv[1:3]
chrome = os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    proc = subprocess.Popen(
        [
            chrome,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=443,862",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        port = None
        deadline = time.time() + 15
        while time.time() < deadline:
            pf = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(pf):
                with open(pf) as f:
                    first = f.readline().strip()
                if first.isdigit():
                    port = int(first)
                    break
            time.sleep(0.05)
        assert port, "Chrome DevToolsActivePort did not appear"

        targets = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json/list").read())
        ws_url = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")

        async def run():
            async with websockets.connect(ws_url, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                pending = {}
                load_events = 0

                async def reader():
                    nonlocal load_events
                    async for raw in ws:
                        msg = json.loads(raw)
                        if "id" in msg and msg["id"] in pending:
                            pending.pop(msg["id"]).set_result(msg)
                        elif msg.get("method") == "Page.loadEventFired":
                            load_events += 1

                reader_task = asyncio.create_task(reader())

                async def cdp(method, params=None):
                    nonlocal seq
                    seq += 1
                    fut = asyncio.get_running_loop().create_future()
                    pending[seq] = fut
                    await ws.send(json.dumps({"id": seq, "method": method, "params": params or {}}))
                    res = await asyncio.wait_for(fut, timeout=15)
                    if "error" in res:
                        raise RuntimeError(f"CDP {method} error: {res['error']}")
                    return res.get("result", {})

                async def ev(expr):
                    r = await cdp("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True})
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                async def wait_ready():
                    for _ in range(120):
                        ok = await ev(
                            "Boolean(document.querySelector('[data-action=\"reload-ui\"]') && "
                            "document.querySelector('meta[name=\"imp-ui-build-id\"]')?.content)"
                        )
                        if ok:
                            return
                        await asyncio.sleep(0.05)
                    diag = await ev("({ html: document.body.innerHTML.slice(0, 800), meta: document.querySelector('meta[name=\"imp-ui-build-id\"]')?.content ?? null })")
                    raise AssertionError(f"Workbench Settings topbar reload button did not mount: {diag}")

                await cdp("Page.enable")
                await cdp("Runtime.enable")
                await cdp("Emulation.setDeviceMetricsOverride", {
                    "width": 443, "height": 862, "deviceScaleFactor": 1, "mobile": True
                })
                await cdp("Page.navigate", {"url": settings_url})
                await wait_ready()
                # Let SSE hello settle.
                await asyncio.sleep(0.35)

                # (3a) Verify 443x862 Settings topbar Refresh button is always visible, icon-only, and up to date.
                m443 = await ev("""(() => {
                    const btn = document.querySelector('[data-action="reload-ui"]');
                    const pip = btn.querySelector('[data-part="update-indicator"]');
                    const fb = document.querySelector('#imp-wb-feedback-btn');
                    const r = btn.getBoundingClientRect();
                    const fbr = fb ? fb.getBoundingClientRect() : null;
                    return {
                        id: document.querySelector('meta[name="imp-ui-build-id"]').content,
                        hidden: btn.hidden,
                        display: getComputedStyle(btn).display,
                        text: (btn.innerText || btn.textContent || '').trim(),
                        label: btn.getAttribute('aria-label') || '',
                        upd: btn.dataset.updateReady || '',
                        pipHidden: Boolean(pip && pip.hidden),
                        beforeFb: !fb || (btn.nextElementSibling === fb && r.right <= fbr.left + 0.5),
                        w: r.width, h: r.height, left: r.left, right: r.right,
                        scrollW: document.documentElement.scrollWidth,
                        innerW: window.innerWidth,
                        href: location.search,
                    };
                })()""")
                assert not m443["hidden"] and m443["display"] != "none", m443
                assert m443["text"] == "" and m443["label"] == "Refresh", m443
                assert m443["upd"] == "" and m443["pipHidden"] and m443["beforeFb"], m443
                assert m443["w"] >= 44 and m443["h"] >= 44, f"touch target < 44px: {m443}"
                assert m443["right"] <= 443.5, f"button clipped right: {m443}"
                assert m443["scrollW"] <= 443, f"horizontal overflow at 443px: {m443}"
                id1 = m443["id"]
                shot_path = os.environ.get("IMP_CAPTURE_SETTINGS_PNG")
                if shot_path:
                    import base64
                    await ev("document.documentElement.dataset.theme='terminal';document.documentElement.dataset.scheme='dark';")
                    await asyncio.sleep(0.15)
                    png_res = await cdp("Page.captureScreenshot", {"format": "png"})
                    with open(shot_path, "wb") as sf:
                        sf.write(base64.b64decode(png_res["data"]))

                # (1) Idle auto-reload: edit watched plugin JS -> reloads ONCE, preserves ?view=settings, updates build id.
                await ev("window.__IMP_IDLE_MARKER = 'before';")
                loads_before = load_events
                with open(js_path, "w") as f:
                    f.write("export const rev = 2;\n")

                deadline_r1 = time.time() + 8.0
                id2 = id1
                while time.time() < deadline_r1:
                    if load_events > loads_before:
                        await wait_ready()
                        id2 = await ev("document.querySelector('meta[name=\"imp-ui-build-id\"]')?.content || ''")
                        if id2 and id2 != id1:
                            break
                    await asyncio.sleep(0.08)
                assert id2 != id1, f"expected auto-reload from {id1}, loads {loads_before}->{load_events}"
                loads_after_r1 = load_events
                # Verify zero infinite loop over 650ms idle dwell + URL preserved + real reload cleared marker.
                await asyncio.sleep(0.65)
                assert load_events == loads_after_r1, f"reload looped: {loads_after_r1} -> {load_events}"
                state_r1 = await ev("({ marker: window.__IMP_IDLE_MARKER ?? null, search: location.search })")
                assert state_r1["marker"] is None, state_r1
                assert "view=settings" in state_r1["search"], state_r1

                # (2) Busy deferral: focus & type in Settings search input, trigger another JS build change.
                await ev("""(() => {
                    const inp = document.querySelector('input[type="search"], input[type="text"], input:not([type])');
                    if (!inp) throw new Error('no settings input found');
                    inp.focus();
                    inp.value = 'keep-my-draft-6314';
                    inp.dispatchEvent(new Event('input', { bubbles: true }));
                    window.__IMP_BUSY_MARKER = 'alive';
                })()""")
                loads_busy = load_events
                with open(js_path, "w") as f:
                    f.write("export const rev = 3;\n")

                # Wait for updateAvailable indicator without reloading.
                busy_ok = False
                deadline_busy = time.time() + 5.0
                while time.time() < deadline_busy:
                    st = await ev("""(() => {
                        const btn = document.querySelector('[data-action="reload-ui"]');
                        const inp = document.querySelector('input[type="search"], input[type="text"], input:not([type])');
                        return {
                            marker: window.__IMP_BUSY_MARKER ?? null,
                            val: inp ? inp.value : '',
                            upd: btn ? (btn.dataset.updateReady || '') : '',
                            hidden: btn ? btn.hidden : true,
                        };
                    })()""")
                    if st.get("upd") == "true":
                        busy_ok = True
                        assert st["marker"] == "alive", st
                        assert st["val"] == "keep-my-draft-6314", st
                        assert not st["hidden"], st
                        break
                    await asyncio.sleep(0.08)
                assert busy_ok, "expected data-update-ready='true' while typing"
                assert load_events == loads_busy, f"must not auto-reload while typing: {loads_busy}->{load_events}"

                # (3b) Verify visible icon-only update-ready geometry at 443x862 and 1440x900, then click to reload.
                u443 = await ev("""(() => {
                    const btn = document.querySelector('[data-action="reload-ui"]');
                    const r = btn.getBoundingClientRect();
                    return {
                        hidden: btn.hidden,
                        text: (btn.innerText || btn.textContent || '').trim(),
                        label: btn.getAttribute('aria-label') || '',
                        w: r.width, h: r.height, right: r.right,
                        scrollW: document.documentElement.scrollWidth,
                    };
                })()""")
                assert not u443["hidden"] and u443["text"] == "" and u443["label"] == "Reload to update", u443
                assert u443["w"] >= 44 and u443["h"] >= 44, f"touch target < 44px: {u443}"
                assert u443["right"] <= 443.5, f"button clipped right: {u443}"
                assert u443["scrollW"] <= 443, f"horizontal overflow at 443px: {u443}"

                await cdp("Emulation.setDeviceMetricsOverride", {
                    "width": 1440, "height": 900, "deviceScaleFactor": 1, "mobile": False
                })
                await asyncio.sleep(0.15)
                u1440 = await ev("""(() => {
                    const btn = document.querySelector('[data-action="reload-ui"]');
                    const r = btn.getBoundingClientRect();
                    return {
                        hidden: btn.hidden,
                        text: (btn.innerText || btn.textContent || '').trim(),
                        w: r.width, h: r.height, right: r.right,
                        scrollW: document.documentElement.scrollWidth,
                    };
                })()""")
                assert not u1440["hidden"] and u1440["text"] == "", u1440
                assert u1440["w"] >= 32 and u1440["h"] >= 32, u1440
                assert u1440["right"] <= 1440.5, u1440
                assert u1440["scrollW"] <= 1440, u1440

                await ev("document.querySelector('[data-action=\"reload-ui\"]').click();")
                deadline_click = time.time() + 8.0
                id3 = id2
                while time.time() < deadline_click:
                    if load_events > loads_busy:
                        await wait_ready()
                        id3 = await ev("document.querySelector('meta[name=\"imp-ui-build-id\"]')?.content || ''")
                        if id3 and id3 != id2:
                            break
                    await asyncio.sleep(0.08)
                assert id3 != id2, f"manual Reload button did not advance build id from {id2}"

                # (3c) After reloading into rev 3, Refresh button stays visible and clears update-ready state at 1440x900 with 0 overflow.
                await asyncio.sleep(0.15)
                m1440 = await ev("""(() => {
                    const btn = document.querySelector('[data-action="reload-ui"]');
                    const pip = btn.querySelector('[data-part="update-indicator"]');
                    const r = btn.getBoundingClientRect();
                    return {
                        hidden: btn.hidden,
                        display: getComputedStyle(btn).display,
                        text: (btn.innerText || btn.textContent || '').trim(),
                        label: btn.getAttribute('aria-label') || '',
                        upd: btn.dataset.updateReady || '',
                        pipHidden: Boolean(pip && pip.hidden),
                        w: r.width, h: r.height, right: r.right,
                        scrollW: document.documentElement.scrollWidth,
                    };
                })()""")
                assert not m1440["hidden"] and m1440["display"] != "none", m1440
                assert m1440["text"] == "" and m1440["label"] == "Refresh", m1440
                assert m1440["upd"] == "" and m1440["pipHidden"], m1440
                assert m1440["w"] >= 32 and m1440["h"] >= 32, m1440
                assert m1440["right"] <= 1440.5, m1440
                assert m1440["scrollW"] <= 1440, m1440

                reader_task.cancel()

        asyncio.run(run())
    finally:
        proc.kill()
        proc.wait(timeout=5)
"#;

    let out = crate::common::run_cdp_python_script(py, &[&settings_url, &js_path_str]).await;
    u.end().await;
    if let Some(out) = out {
        assert!(
            out.status.success(),
            "hot_reload_live_chrome_cdp failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Real Chromium 5-tab HTTP/1.1 connection-budget & heartbeat-storm oracle (`task-6730`):
/// 1. 5 simultaneous tabs (`chat`, `tasks`, `agents`, `models`, `settings`) on the same HTTP/1.1
///    origin share 1 `SharedWorker('imp-sse-v2')` `/api/events` SSE connection and open 0
///    per-tab `/api/events` streams (leaving 5/6 HTTP/1.1 slots free instead of deadlocking at
///    `1 + 5 = 6/6`).
/// 2. 12 agent heartbeat writes + 5 plain chat messages across the live store trigger 0
///    `/api/events`, 0 `/api/waiting`, 0 `/api/quota/summary`, 0 `/api/tasks`, 0
///    `/api/tasks/summary`, and 0 `/api/roles/pools` refetch storms across all 5 tabs.
/// 3. 6 parallel interactive API fetches + live `waiting:human:owner` mutation succeed promptly
///    with 0 stalled/failed requests and 0 uncaught JS errors.
#[tokio::test]
async fn sse_five_tabs_single_shared_stream_zero_api_events_and_no_heartbeat_storm_cdp() {
    let u = Ui::start_seeded(
        "five_tabs_conn_budget_cdp.db",
        |store, _| {
            // Pre-create Swarm's typed tables (reactions, ui_read_markers) as a
            // live Swarm-enabled store does, so the first post-seed read-marker
            // write does not trigger a one-time schema_changed SSE resync.
            impromptu_swarm::configure_swarm_store(store);
            let owner = impromptu_store::Caller::new("human:owner");
            for i in 1..=3 {
                store
                    .node_put(
                        &owner,
                        impromptu_store::NodePutReq {
                            id: Some(format!("agent:w{i}")),
                            tags: vec!["actor".into(), "agent".into()],
                            body: json!({"name": format!("w{i}"), "role": "worker", "model": "gemini-pro", "heartbeat_ms": 1_000}),
                            expected_version: None,
                        },
                    )
                    .unwrap();
            }
            store
                .node_put(
                    &owner,
                    impromptu_store::NodePutReq {
                        id: Some("task-seed-1".into()),
                        tags: vec!["task".into(), "status:in_progress".into()],
                        body: json!({"title": "Seed task", "priority": 1}),
                        expected_version: None,
                    },
                )
                .unwrap();
        },
        |c| {
            let mut c = c.with_embedded_plugin_assets([
                impromptu_ui::EmbeddedPluginAssetPack {
                    plugin: "workbench",
                    assets: impromptu_workbench::EMBEDDED_UI_ASSETS,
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
                    plugin: "models",
                    assets: impromptu_models::EMBEDDED_UI_ASSETS,
                },
            ]);
            c.poll_ms = 25;
            c
        },
    )
    .await;

    let base_url = format!("http://{}", u.addr);
    let py = r#"
import asyncio, collections, json, os, subprocess, sys, tempfile, time, urllib.parse, urllib.request, websockets

base_url = sys.argv[1]
chrome = os.environ.get("CHROME_BIN") or "/usr/bin/google-chrome"
swarm_tmp = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or f"/tmp/swarm-{os.getuid()}"
os.makedirs(swarm_tmp, exist_ok=True)

def post_commit(ops):
    body = json.dumps({"store_id": "default", "ops": ops}).encode()
    req = urllib.request.Request(
        f"{base_url}/api/commit",
        data=body,
        headers={"Content-Type": "application/json", "Origin": base_url},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=5) as r:
        assert r.status == 200, r.status
        return json.loads(r.read())

with tempfile.TemporaryDirectory(dir=swarm_tmp, ignore_cleanup_errors=True) as prof:
    proc = subprocess.Popen(
        [
            chrome,
            "--headless=new",
            "--no-sandbox",
            "--disable-gpu",
            "--remote-debugging-port=0",
            f"--user-data-dir={prof}",
            "--window-size=1280,800",
            "about:blank",
        ],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        port = None
        deadline = time.time() + 15
        while time.time() < deadline:
            pf = os.path.join(prof, "DevToolsActivePort")
            if os.path.exists(pf):
                lines = open(pf).read().splitlines()
                if len(lines) >= 2 and lines[0].strip().isdigit():
                    port = int(lines[0].strip())
                    browser_ws = f"ws://127.0.0.1:{port}{lines[1].strip()}"
                    break
            time.sleep(0.05)
        assert port, "Chrome DevToolsActivePort did not appear"

        async def run():
            async with websockets.connect(browser_ws, max_size=16 * 1024 * 1024) as ws:
                seq = 0
                pending = {}
                counts = collections.Counter()
                sw_streams = 0
                page_streams = 0
                net_failures = []
                js_errors = []
                session_types = {}
                seen_req_ids = set()
                req_log = []

                async def cdp(method, params=None, session_id=None):
                    nonlocal seq
                    seq += 1
                    fut = asyncio.get_running_loop().create_future()
                    pending[seq] = fut
                    msg = {"id": seq, "method": method, "params": params or {}}
                    if session_id:
                        msg["sessionId"] = session_id
                    await ws.send(json.dumps(msg))
                    res = await asyncio.wait_for(fut, timeout=15)
                    if "error" in res:
                        raise RuntimeError(f"CDP {method} error: {res['error']}")
                    return res.get("result", {})

                async def attach_session(sid, ttype):
                    session_types[sid] = ttype
                    try:
                        await cdp("Network.enable", {}, sid)
                    except Exception:
                        pass
                    if ttype in ("page", "shared_worker"):
                        try:
                            await cdp("Runtime.enable", {}, sid)
                            await cdp("Runtime.runIfWaitingForDebugger", {}, sid)
                        except Exception:
                            pass

                async def reader():
                    nonlocal sw_streams, page_streams
                    async for raw in ws:
                        msg = json.loads(raw)
                        if "id" in msg and msg["id"] in pending:
                            f = pending.pop(msg["id"])
                            if not f.done():
                                f.set_result(msg)
                            continue
                        m = msg.get("method")
                        p = msg.get("params", {})
                        sid = msg.get("sessionId")
                        if m == "Target.attachedToTarget":
                            new_sid = p.get("sessionId")
                            ttype = p.get("targetInfo", {}).get("type", "")
                            if new_sid and new_sid not in session_types:
                                asyncio.create_task(attach_session(new_sid, ttype))
                        elif m == "Network.requestWillBeSent":
                            url = p.get("request", {}).get("url", "")
                            if not url.startswith(base_url):
                                continue
                            rid = p.get("requestId")
                            if rid and rid in seen_req_ids:
                                continue
                            if rid:
                                seen_req_ids.add(rid)
                            path = urllib.parse.urlsplit(url).path
                            counts[path] += 1
                            if path.startswith("/api/"):
                                req_log.append((round(time.time(), 2), sid[:6] if sid else "", path))
                            if path == "/api/events":
                                if session_types.get(sid) == "shared_worker":
                                    sw_streams += 1
                                else:
                                    page_streams += 1
                        elif m == "Network.eventSourceMessageReceived":
                            en = p.get("eventName", "")
                            if en in ("resync", "hello", "store_event"):
                                req_log.append((round(time.time(), 2), "SSE", f"{en}:{str(p.get('data',''))[:90]}"))
                        elif m == "Network.loadingFailed":
                            if not p.get("canceled"):
                                err = p.get("errorText", "")
                                if "ABORTED" not in err:
                                    net_failures.append(p)
                        elif m == "Runtime.exceptionThrown":
                            js_errors.append(p.get("exceptionDetails", {}))

                reader_task = asyncio.create_task(reader())
                await cdp("Target.setDiscoverTargets", {"discover": True})
                await cdp("Target.setAutoAttach", {"autoAttach": True, "waitForDebuggerOnStart": False, "flatten": True})

                # Open 5 simultaneous tabs on the same HTTP/1.1 origin across all major views.
                views = ["chat", "tasks", "agents", "models", "settings"]
                page_sids = []
                for v in views:
                    t = await cdp("Target.createTarget", {"url": f"{base_url}/?view={v}"})
                    a = await cdp("Target.attachToTarget", {"targetId": t["targetId"], "flatten": True})
                    sid = a["sessionId"]
                    await attach_session(sid, "page")
                    page_sids.append((v, sid))

                async def ev(sid, expr):
                    r = await cdp("Runtime.evaluate", {"expression": expr, "awaitPromise": True, "returnByValue": True}, sid)
                    if "exceptionDetails" in r:
                        raise RuntimeError(f"JS error: {r['exceptionDetails']}")
                    return r.get("result", {}).get("value")

                # Wait for all 5 tabs to finish mounting the workbench shell + live store sync.
                for v, sid in page_sids:
                    for _ in range(160):
                        ok = await ev(sid, "Boolean(document.querySelector('imp-shell[data-widget=\"workbench.shell\"]') || document.querySelector('[data-surface=\"workbench.shell\"]') || document.querySelector('imp-topbar'))")
                        if ok:
                            break
                        await asyncio.sleep(0.05)
                    else:
                        diag = await ev(sid, "document.body?.innerHTML?.slice(0, 400) || ''")
                        raise AssertionError(f"tab {v} failed to mount shell: {diag}")

                # Wait for the SharedWorker target to appear and confirm exactly 1 across all 5 tabs.
                sw_targets = []
                for _ in range(100):
                    all_targets = (await cdp("Target.getTargets")).get("targetInfos", [])
                    sw_targets = [t for t in all_targets if t.get("type") == "shared_worker" and "sse_worker" in t.get("url", "")]
                    if sw_targets:
                        break
                    await asyncio.sleep(0.05)
                assert len(sw_targets) == 1, f"expected 1 shared sse_worker across 5 tabs, got {sw_targets}"
                # Also keep a non-duplicate attach (don't double-attach an already-attached SharedWorker)
                # and verify via Target.getTargets + a live Python SSE stream.
                for swt in sw_targets:
                    if not swt.get("attached"):
                        try:
                            a = await cdp("Target.attachToTarget", {"targetId": swt["targetId"], "flatten": True})
                            await attach_session(a["sessionId"], "shared_worker")
                        except Exception:
                            pass

                # Let initial mount requests settle cleanly.
                await asyncio.sleep(1.5)
                assert page_streams == 0, f"per-tab /api/events must be 0 when SharedWorker is active (got {page_streams})"
                assert sw_streams <= 1, f"SharedWorker must hold <=1 /api/events across 5 tabs (got {sw_streams})"

                # Record steady-state post-boot request counters, then emit 12 agent heartbeats + 5 messages.
                watched = [
                    "/api/events",
                    "/api/waiting",
                    "/api/quota/summary",
                    "/api/tasks",
                    "/api/tasks/summary",
                    "/api/roles/pools",
                ]
                # Foreground `chat` (and verify visible) so the heartbeat storm exercises an active
                # foreground tab with all chrome/waiting/quota/tasks watchers live, not just hidden tabs.
                await cdp("Page.bringToFront", {}, page_sids[0][1])
                # Warm one message commit so lazy first-message client/server table init (e.g.
                # read-marker schema_version bump on a fresh empty DB) completes before baseline.
                post_commit([{
                    "PutNode": {
                        "id": "msg-warmup-0",
                        "tags": ["message", "channel:general"],
                        "owner": "human:owner",
                        "body": {"text": "warmup", "author": "agent:w1"},
                    },
                }])
                # Wait until ALL initial/boot API requests (incl. server catalog sync resync) settle for 1.5s.
                for _ in range(12):
                    snap0 = sum(v for k, v in counts.items() if k.startswith("/api/"))
                    await asyncio.sleep(1.5)
                    if sum(v for k, v in counts.items() if k.startswith("/api/")) == snap0:
                        break
                await ev(page_sids[0][1], "(() => { window.__wbEvs = []; window.__impWorkbench?.subscribeStoreDelta?.((e) => window.__wbEvs.push(e.kind === 'delta' ? [e.lastSeq, e.ops.map(o => [o.kind, o.node?.id || o.id || o.eventKind, o.node?.tags])] : [e.kind, e.reason])); })()")
                baseline = {p: counts[p] for p in watched}
                for i in range(12):
                    aid = f"agent:w{(i % 3) + 1}"
                    post_commit([{
                        "PutNode": {
                            "id": aid,
                            "tags": ["actor", "agent"],
                            "owner": "human:owner",
                            "body": {"name": aid.split(":")[1], "role": "worker", "model": "gemini-pro", "heartbeat_ms": 5_000 + i},
                        },
                    }])
                for i in range(5):
                    post_commit([{
                        "PutNode": {
                            "id": f"msg-noise-{i}",
                            "tags": ["message", "channel:general"],
                            "owner": "human:owner",
                            "body": {"text": f"heartbeat chatter {i}", "author": "agent:w1"},
                        },
                    }])

                # Wait past all debounce/min-interval windows (1.8s), confirm all 17 deltas were
                # delivered live over subscribeStoreDelta, and assert ZERO refetch storm across all 5 tabs.
                await asyncio.sleep(1.8)
                wb_evs = await ev(page_sids[0][1], "window.__wbEvs")
                assert len(wb_evs) >= 17, f"expected >=17 live SSE deltas delivered to chat tab, got {wb_evs}"
                deltas = {p: counts[p] - baseline[p] for p in watched}
                assert all(v == 0 for v in deltas.values()), (
                    f"heartbeat/message churn triggered background API refetches across 5 tabs: {deltas} (baseline={baseline}, sse={[x for x in req_log if x[1]=='SSE'][-25:]}, wb_evs={wb_evs})"
                )

                # With 5 tabs open + live SSE, 6 parallel interactive fetches in tab #5 must return 200 promptly (no 6-conn deadlock).
                probe = await ev(page_sids[-1][1], """(async () => {
                    const paths = ['/readyz', '/api/tasks', '/api/tasks/summary', '/api/waiting', '/api/models/catalog', '/api/quota/summary', '/api/roles/pools'];
                    const t0 = performance.now();
                    const res = await Promise.all(paths.map(async (p) => {
                        const r = await fetch(p, { credentials: 'include' });
                        return { p, status: r.status };
                    }));
                    return { elapsedMs: performance.now() - t0, res };
                })()""")
                assert all(r["status"] == 200 for r in probe["res"]), f"parallel fetch failed under 5-tab load: {probe}"
                assert probe["elapsedMs"] < 3000, f"parallel fetches stalled under 5-tab HTTP/1.1 budget: {probe}"

                # Positive control: foreground the `chat` tab (which mounts the waiting watcher;
                # background tabs intentionally defer while `visibilityState === 'hidden'`), then
                # verify a real `waiting:human:owner` commit refreshes `/api/waiting` promptly.
                await cdp("Page.bringToFront", {}, page_sids[0][1])
                await asyncio.sleep(0.3)
                wait_before = counts["/api/waiting"]
                post_commit([{
                    "PutNode": {
                        "id": "msg-need-owner",
                        "tags": ["message", "channel:general", "waiting:human:owner"],
                        "owner": "human:owner",
                        "body": {"text": "Need sign-off", "author": "agent:w1"},
                    },
                }])
                deadline_w = time.time() + 4.0
                while time.time() < deadline_w and counts["/api/waiting"] == wait_before:
                    await asyncio.sleep(0.05)
                if counts["/api/waiting"] == wait_before:
                    vis = await ev(page_sids[0][1], "document.visibilityState")
                    all_sync = {v: await ev(s, "window.__impWorkbench?.state?.sync?.peek?.()?.lastSeq") for v, s in page_sids}
                    raise AssertionError(
                        f"real waiting:human:owner delta must promptly refresh /api/waiting (vis={vis}, all_sync={all_sync}, net_fail={net_failures}, sse_req={[x for x in req_log if 'events' in x[2] or x[1]=='SSE'][-10:]})"
                    )
                with urllib.request.urlopen(f"{base_url}/api/waiting", timeout=5) as wr:
                    wbody = wr.read().decode()
                    assert "msg-need-owner" in wbody, f"GET /api/waiting missing msg-need-owner: {wbody}"
                assert page_streams == 0, f"per-tab /api/events must remain 0 (got {page_streams})"
                assert not js_errors, f"uncaught JS errors: {js_errors}"
                assert not net_failures, f"network failures: {net_failures}"
                print(json.dumps({"sw_targets": len(sw_targets), "sw_streams": sw_streams, "page_streams": page_streams, "deltas": deltas, "probe_ms": round(probe["elapsedMs"], 1), "wait_refreshed": counts["/api/waiting"] - wait_before}))

                reader_task.cancel()

        asyncio.run(run())
    finally:
        proc.kill()
        proc.wait(timeout=5)
"#;

    let out = crate::common::run_cdp_python_script(py, &[&base_url]).await;
    u.end().await;
    if let Some(out) = out {
        assert!(
            out.status.success(),
            "sse_five_tabs_single_shared_stream failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        eprintln!("[five_tabs_cdp] {}", String::from_utf8_lossy(&out.stdout).trim());
    }
}
