use crate::common::*;
use impromptu_ui::{is_loopback_host, resolve_frontend_dir, ServerConfig};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

#[tokio::test]
async fn pwa_shell_security_and_cli() {
    let u = Ui::start_cfg("pwa.db", |c| c).await;
    let png: &[u8] = b"\x89PNG\r\n\x1a\n";
    let routes = [
        ("/", "text/html; charset=utf-8", b"" as &[u8]),
        ("/tokens.css", "text/css; charset=utf-8", b""),
        ("/manifest.webmanifest", "application/manifest+json; charset=utf-8", b""),
        ("/manifest.json", "application/manifest+json; charset=utf-8", b""),
        ("/sw.js", "application/javascript; charset=utf-8", b""),
        ("/icon.svg", "image/svg+xml; charset=utf-8", b""),
        ("/icon-192.png", "image/png", png),
        ("/icon-512.png", "image/png", png),
        ("/icon-512-maskable.png", "image/png", png),
        ("/apple-touch-icon.png", "image/png", png),
        ("/favicon.ico", "image/x-icon", b"\x00\x00\x01\x00"),
    ];
    for (p, ct, magic) in routes {
        let g = u.http("GET", p, &[("Origin", "https://app.example")], None).await;
        let h = g.headers.to_ascii_lowercase();
        assert!(g.status == 200 && g.bytes.starts_with(magic), "{p}");
        assert!(h.contains(&format!("content-type: {ct}")), "{p}");
        assert!(
            !h.contains("access-control-allow-origin")
                && (!matches!(p, "/" | "/sw.js" | "/manifest.webmanifest" | "/tokens.css")
                    || h.contains("cache-control: no-store"))
        );
        if p == "/tokens.css" {
            check_html(
                g.body(),
                "oklch( ;; --accent-fg ;; --ok ;; --working ;; --warn ;; --waiting ;; --bad ;; --err ;; --surface2 ;; --panel2 ;; --imp-ease-out ;; prefers-reduced-motion ;; :focus-visible",
                "",
            );
        }
        let hd = u.http("HEAD", p, &[], None).await;
        assert!(hd.status == 200 && hd.bytes.is_empty());
        assert_eq!(u.http("POST", p, &[], Some("{}")).await.status, 405, "{p}");
    }
    let html = u.http("GET", "/", &[], None).await.body().to_string();
    assert!(
        html.trim_end().ends_with("</html>") && html.matches("</html>").count() == 1,
        "index.html must end cleanly with a single </html>"
    );
    check_html(
        &html,
        r#"rel="manifest" href="/manifest.webmanifest" ;; <title>Impromptu</title> ;; <meta id="theme-color-meta" name="theme-color" ;; <meta id="theme-color-meta-dark" name="theme-color" ;; <link id="imp-tokens-css" rel="stylesheet" href="/tokens.css"> ;; <meta name="store-ui-version" ;; id="hardRefreshBtn" ;; window.TMUX_WIDGETS ;; <script type="module" src="/components.js"></script> ;; <script src="/widgets.js"></script> ;; serviceWorker.register("/sw.js""#,
        r#"id="storeTabFeed" ;; id="settingsSheet" ;; <span>Impromptu Store</span>"#,
    );
    assert_in_order(
        &html,
        r#"rel="manifest" href="/manifest.webmanifest" ;; <title>Impromptu</title> ;; <link id="imp-tokens-css" rel="stylesheet" href="/tokens.css"> ;; id="cmdForm" ;; id="hardRefreshBtn" ;; </header> ;; <div id="stage" class="stage"> ;; <script type="module" src="/components.js"></script> ;; <script src="/widgets.js"></script> ;; serviceWorker.register("/sw.js""#,
    );
    let cjs = u.http("GET", "/components.js", &[], None).await;
    assert_eq!(cjs.status, 200);
    check_html(
        cjs.body(),
        "ImpComposer ;; ImpRow ;; ImpBadge ;; ImpStatusDot ;; ImpToolbar ;; ImpStreamLog ;; ImpDetailKV ;; ImpPopup ;; ImpToast ;; ImpFab ;; window.IMP_COMPONENTS",
        "",
    );
    let wjs = u.http("GET", "/widgets.js", &[], None).await;
    assert_eq!(wjs.status, 200);
    check_html(
        wjs.body(),
        r#"window.TMUX_BASE = '/tmux' ;; window.TMUX_HARD_REFRESH ;; fmtNumber ;; fmtDateTime ;; fmtRelTime ;; setTheme ;; widget.theme ;; caches.keys() ;; serviceWorker.getRegistrations() ;; unregister() ;; cache: 'reload' ;; /api/state ;; /api/events ;; 'refresh' ;; 'store_changed' ;; 'store_event' ;; 'frontend_reload'"#,
        "",
    );
    for w in ["nodes", "models", "skills", "trajectory"] {
        assert!(
            wjs.body().contains(&format!("W['{w}']"))
                || wjs.body().contains(&format!("kind: '{w}'")),
            "missing widget `{w}`"
        );
    }
    mj(
        &u.req("GET", "/manifest.webmanifest", None, 200).await,
        r#"{"name":"Impromptu","short_name":"Impromptu"}"#,
    );
    let sw = u.http("GET", "/sw.js", &[], None).await;
    assert!(sw.headers.to_ascii_lowercase().contains("service-worker-allowed: /"));
    check_html(
        sw.body(),
        "/api/ ;; /widgets/ ;; /sdk/ ;; /core/ ;; /presets/ ;; /widgets/plugins/ ;; !resp.redirected ;; credentials: 'include' ;; cache: 'no-store'",
        "",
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
    assert!(
        start_server(rcfg_missing)
            .await
            .err()
            .is_some_and(|e| e.contains("without an auth token"))
    );

    let mut rcfg = ServerConfig::new(&db2);
    rcfg.bind = "0.0.0.0".into();
    rcfg.port = 0;
    rcfg.allow_remote = true;
    rcfg.auth_token = Some("rem-secret-tok".into());
    let srv = start_server(rcfg).await.unwrap();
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
        ("Authorization", "Bearer rem-secret-tok"),
    ];
    let tok_css_pub = raw_http(addr, "GET", "/tokens.css", &[("Host", "remote.example")], None).await;
    assert_eq!(tok_css_pub.status, 200, "/tokens.css must be auth-exempt for login & sandboxed /widget_frame");
    assert!(tok_css_pub.body().contains("--accent-fg"));
    let unauth_login = raw_http(addr, "GET", "/", &[("Host", "remote.example")], None).await;
    assert_eq!(unauth_login.status, 401);
    assert!(unauth_login.body().contains("/tokens.css"));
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
        raw_http(addr, "POST", "/api/node", &he, Some(r#"{"kind":"note","body":{"text":"no"}}"#))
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
    assert!(
        start_server(conflict)
            .await
            .err()
            .is_some_and(|e| e.contains("conflicting auth_token"))
    );

    let mut no_auth_cfg = ServerConfig::new(&db2);
    no_auth_cfg.bind = "0.0.0.0".into();
    no_auth_cfg.port = 0;
    no_auth_cfg.allow_remote = true;
    no_auth_cfg.allow_unauthenticated = true;
    let no_auth_srv = start_server(no_auth_cfg).await.unwrap();
    let na_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), no_auth_srv.addr().port());
    assert_eq!(raw_http(na_addr, "GET", "/", &[("Host", "devbox.example:7700")], None).await.status, 200);
    assert_eq!(
        raw_http(
            na_addr,
            "POST",
            "/api/node",
            &[("Host", "devbox.example:7700"), ("Origin", "http://devbox.example:7700")],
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
            &[("Host", "devbox.example:7700"), ("Origin", "http://evil.example")],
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
    upsert_agent(&u.store, "worker3", "worker", None, Some(json!({"model": "fast/m"})), None);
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
    assert!(st_json["skills"].as_array().unwrap().iter().any(|s| s["name"] == "my skill"));
    assert!(st_json["role_skills"].as_array().unwrap().iter().any(|r| r["role"] == "worker"));
    assert!(st_json["agent_skills"].as_array().unwrap().iter().any(|a| a["agent"] == "worker3"));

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
    let huge = u.req("GET", "/api/skill_content?agent=worker3&name=huge-skill", None, 200).await;
    assert!(
        huge["truncated"] == true
            && huge["content"].as_str().unwrap().len() <= impromptu_ui::MAX_SKILL_CONTENT_BYTES
    );
    let tr_v =
        u.req("GET", "/api/skill_content?agent=worker-trace&name=trace-skill", None, 200).await;
    assert_eq!(tr_v["content"], "# Trace\n");
    let rm_v =
        u.req("GET", "/api/skill_content?agent=worker3&name=remote-content-skill", None, 200).await;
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
    u.req("POST", "/api/agents/worker3/skills", Some(&bad_b), 409).await;
    let ok_b =
        format!(r#"{{"skill":"my skill","override_state":"enabled","expected_version":{v1}}}"#);
    let ok_ov = u.req("POST", "/api/agents/worker3/skills", Some(&ok_b), 200).await;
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
    let rst = u.req("DELETE", "/api/agents/worker3/skills", None, 200).await;
    assert!(rst["agent_skills"].as_array().unwrap().iter().all(|r| r["override_state"].is_null()));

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
        .req("POST", "/api/agents/worker3/skills", Some(r#"{"enabled":[],"disabled":[]}"#), 200)
        .await;
    assert!(!dis_all["agent_skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["skill"] == "lead-only-skill"));
    let en_all = u
        .req("POST", "/api/agents/worker3/skills", Some(r#"{"enabled":null,"disabled":[]}"#), 200)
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
    let (fe, idx) = (tmp.path().join("assets"), tmp.path().join("assets/index.html"));
    std::fs::create_dir_all(&fe).unwrap();
    std::fs::write(&idx, "<!doctype html><title>Disk V1</title><div>hot-v1</div>").unwrap();
    let u2 = Ui::start_cfg("fe_srv.db", |mut c| {
        c.poll_ms = 20;
        c.frontend_dir = Some(fe.clone());
        c
    })
    .await;
    let mut sse = SseConn::ready(u2.addr).await.unwrap();
    let prev =
        u2.req("GET", "/api/state", None, 200).await["ui_version"].as_str().unwrap().to_string();
    std::fs::write(&idx, "<!doctype html><title>Disk V2</title><div>hot-v2</div>").unwrap();
    sse.until(
        2,
        |b| b.contains("event: frontend_reload") && b.contains("\"generation\":1"),
        "reload",
    )
    .await;
    assert_ne!(u2.req("GET", "/api/state", None, 200).await["ui_version"].as_str().unwrap(), prev);
    assert!(u2.http("GET", "/", &[], None).await.body().contains("hot-v2"));
    drop(sse);
    u2.end().await;
    assert!(resolve_frontend_dir("   ").is_err());
}

#[tokio::test] // allow_core_test
async fn hot_reload_opt_in_ready_sse_and_frontend_widget_overrides() {
    use impromptu_ui::{UiServeArgs, UiServeArgsExt};

    let (tmp, db, _s) = open_store("hr_opt.db");
    let fe = tmp.path().join("fe");
    std::fs::create_dir_all(fe.join("widgets")).unwrap();

    // 1. Default UiServeArgs enables hot_reload; --no-hot-reload disables binary + asset watch.
    let cli_default = UiServeArgs {
        port: 0,
        ..Default::default()
    };
    let (def_cfg, def_watch) = cli_default.clone().into_server_and_watch(db.clone()).unwrap();
    assert!(def_cfg.hot_reload && def_watch.is_some());

    let mut cli_no_hr = cli_default.clone();
    cli_no_hr.no_hot_reload = true;
    let (no_hr_cfg, no_hr_watch) = cli_no_hr.into_server_and_watch(db.clone()).unwrap();
    assert!(!no_hr_cfg.hot_reload && no_hr_watch.is_none());

    let cfg_off = tmp.path().join("off.toml");
    std::fs::write(&cfg_off, "[ui]\nhot_reload = false\n").unwrap();
    assert_eq!(impromptu_ui::ui_config_hot_reload(Some(&cfg_off)).unwrap(), Some(false));
    let cfg_on = tmp.path().join("on.toml");
    std::fs::write(
        &cfg_on,
        format!("[ui]\nhot_reload = true\nfrontend_dir = \"{}\"\n", fe.display()),
    )
    .unwrap();
    assert_eq!(impromptu_ui::ui_config_hot_reload(Some(&cfg_on)).unwrap(), Some(true));
    let cfg_default = tmp.path().join("default.toml");
    std::fs::write(&cfg_default, "[store]\npath = \"/tmp/x.db\"\n").unwrap();
    assert_eq!(impromptu_ui::ui_config_hot_reload(Some(&cfg_default)).unwrap(), None);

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
    assert_eq!(u_off.req("GET", "/api/state", None, 200).await["hot_reload"], json!(false));
    let sse_off = SseConn::ready(u_off.addr).await.unwrap();
    assert!(sse_off.buf.contains("\"hot_reload\":false") && sse_off.buf.contains("\"boot_id\":"));
    drop(sse_off);
    u_off.end().await;

    // 3. Embedded runtime.js wires ready (boot_id/ui_version) & frontend_reload gated on hotReload.
    let u_fe = Ui::start_cfg("hr_fe.db", |mut c| {
        c.poll_ms = 20;
        c.hot_reload = true;
        c.frontend_dir = Some(fe.clone());
        c.with_extra_widgets(
            "(() => { const W=(window.TMUX_WIDGETS=window.TMUX_WIDGETS||{}); W['agent-detail']=()=>{/*embedded-agent-stub*/}; })();",
        )
    })
    .await;
    assert_eq!(u_fe.req("GET", "/api/state", None, 200).await["hot_reload"], json!(true));
    let mut sse_fe = SseConn::ready(u_fe.addr).await.unwrap();
    assert!(sse_fe.buf.contains("\"hot_reload\":true"));
    let init_ver =
        u_fe.req("GET", "/api/state", None, 200).await["ui_version"].as_str().unwrap().to_string();
    let w_init = u_fe.http("GET", "/widgets.js", &[], None).await;
    assert!(w_init.body().contains("addEventListener('ready'"));
    assert!(w_init.body().contains("initialBootId") && w_init.body().contains("initialUiVersion"));
    assert!(w_init.body().contains("embedded-agent-stub"));

    // 4. Override runtime.js, widgets/store.js, and widgets/agent_manager.js in --frontend-dir.
    std::fs::write(fe.join("runtime.js"), "/* disk-runtime-v1 */\n").unwrap();
    std::fs::write(fe.join("widgets/store.js"), "/* disk-store-widget-v1 */\n").unwrap();
    std::fs::write(fe.join("widgets/agent_manager.js"), "/* disk-agent-widget-v1 */\n").unwrap();
    sse_fe
        .until(
            2,
            |b| b.contains("event: frontend_reload") && b.contains("\"hot_reload\":true"),
            "widget override reload",
        )
        .await;
    let next_ver =
        u_fe.req("GET", "/api/state", None, 200).await["ui_version"].as_str().unwrap().to_string();
    assert_ne!(init_ver, next_ver);
    let w_next = u_fe.http("GET", "/widgets.js", &[], None).await;
    let wb = w_next.body();
    assert!(
        wb.contains("disk-runtime-v1")
            && wb.contains("disk-store-widget-v1")
            && wb.contains("disk-agent-widget-v1"),
        "expected disk overrides to replace embedded runtime.js, store.js, and agent_manager.js"
    );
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
    u.req("POST", "/api/agents/missing-agent/interrupt", Some("{}"), 404).await;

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
        let r = raw_http(u.addr, method, path, &[], (method == "POST").then_some("{}")).await;
        assert_eq!(r.status, 404, "expected retired route {method} {path} to return 404");
    }
    u.end().await;
}

#[test] // allow_core_test
fn frontend_and_backend_route_coverage() {
    use std::collections::{BTreeMap, BTreeSet};

    fn normalize_route_segments(raw: &str) -> Vec<String> {
        let path = raw.split('?').next().unwrap_or(raw).split('#').next().unwrap_or(raw);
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
                if p.file_name().and_then(|n| n.to_str()) == Some("dist") {
                    continue;
                }
                collect_ts_sources(&p, out);
            } else if matches!(p.extension().and_then(|e| e.to_str()), Some("ts" | "tsx")) {
                out.push(p);
            }
        }
    }

    fn extract_frontend_paths(src: &str) -> Vec<String> {
        let mut out = Vec::new();
        let bytes = src.as_bytes();
        let prefixes = ["/api/", "/tmux/", "/widgets/", "/widget_frame", "/widget-frame"];
        let mut i = 0;
        while i < bytes.len() {
            let q = bytes[i];
            if (q == b'\'' || q == b'"' || q == b'`')
                && prefixes.iter().any(|p| src[i + 1..].starts_with(p))
            {
                let start = i + 1;
                let mut j = start;
                let mut depth = 0usize;
                while j < bytes.len() {
                    if bytes[j] == b'\\' {
                        j += 2;
                        continue;
                    }
                    if q == b'`' && bytes[j] == b'$' && j + 1 < bytes.len() && bytes[j + 1] == b'{' {
                        depth += 1;
                        j += 2;
                        continue;
                    }
                    if depth > 0 {
                        if bytes[j] == b'}' {
                            depth -= 1;
                        }
                        j += 1;
                        continue;
                    }
                    if bytes[j] == q {
                        break;
                    }
                    j += 1;
                }
                let lit = &src[start..j.min(src.len())];
                let clean = lit.split('?').next().unwrap_or(lit);
                // Normalize template expressions like `/${encodeURIComponent(id)}` -> `/{*}`,
                // while stripping trailing query-param interpolations like `/api/windows${q}`.
                let mut norm = String::new();
                let mut rest = clean;
                while let Some(pos) = rest.find("${") {
                    norm.push_str(&rest[..pos]);
                    let after = &rest[pos + 2..];
                    if let Some(end) = after.find('}') {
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
    let tmux_web_path = manifest.join("tmux/src/web.rs");
    if tmux_web_path.is_file() {
        let tmux_web_rs = std::fs::read_to_string(&tmux_web_path).unwrap();
        for r in extract_quoted_routes(&tmux_web_rs, "/tmux") {
            if r.starts_with("/tmux/api/") {
                backend_routes.insert(r);
            }
        }
    } else {
        for r in ["/tmux/api/state", "/tmux/api/cmd", "/tmux/api/event", "/tmux/api/events"] {
            backend_routes.insert(r.to_string());
        }
    }

    let mut ts_files = Vec::new();
    collect_ts_sources(&manifest.join("assets"), &mut ts_files);
    collect_ts_sources(&manifest.join("components"), &mut ts_files);
    collect_ts_sources(&manifest.join("widgets"), &mut ts_files);
    let plugins_dir = manifest.join("../plugins");
    let has_plugins_tree = manifest.join("assets/store_widgets.ts").is_file()
        && plugins_dir.join("skills/assets/widget.ts").is_file();
    if has_plugins_tree {
        for entry in std::fs::read_dir(&plugins_dir).unwrap() {
            let assets = entry.unwrap().path().join("assets");
            if assets.is_dir() {
                collect_ts_sources(&assets, &mut ts_files);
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

    // 1. Every frontend API/tmux/widget path must resolve to a registered backend route.
    let mut unmatched_calls = Vec::new();
    for (call, files) in &frontend_calls {
        let cseg = normalize_route_segments(call);
        if !backend_norm.iter().any(|(_, bseg)| route_matches(bseg, &cseg)) {
            unmatched_calls.push(format!("{call} (in {files:?})"));
        }
    }
    assert!(
        unmatched_calls.is_empty(),
        "Frontend calls to unregistered backend routes:\n{}",
        unmatched_calls.join("\n")
    );

    // 2. Every registered backend route must have a frontend caller or be in the explicit allowlist
    // (when the full workspace plugins tree is present alongside ui/).
    if has_plugins_tree {
        let external_or_canonical_allowlist: BTreeSet<&str> = BTreeSet::from([
            "/api/auth/login",
            "/api/auth/logout",
            "/api/commit",
            "/api/config/schema",
            "/api/event",
            "/api/events",
            "/api/nodes/{id}",
            "/api/read",
            "/api/skills/reload",
            "/api/stores",
            "/api/ui/construct",
            "/api/usage/history",
            "/tmux/api/cmd",
            "/tmux/api/events",
            "/themes/oop/{plugin}/{file}",
            "/widgets.js",
            "/widgets/plugins/{plugin}/{file}",
        ]);

        let frontend_norm: Vec<Vec<String>> =
            frontend_calls.keys().map(|c| normalize_route_segments(c)).collect();
        let mut orphan_routes = Vec::new();
        for (route, bseg) in &backend_norm {
            if external_or_canonical_allowlist.contains(route.as_str()) {
                continue;
            }
            if !frontend_norm.iter().any(|cseg| route_matches(bseg, cseg)) {
                orphan_routes.push(route.clone());
            }
        }
        assert!(
            orphan_routes.is_empty(),
            "Registered backend routes with zero frontend callers (prune or add to allowlist):\n{}",
            orphan_routes.join("\n")
        );

        for allowed in &external_or_canonical_allowlist {
            assert!(
                backend_routes.contains(*allowed),
                "Stale entry in route-coverage allowlist: {allowed}"
            );
        }
    }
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
    let widgets_body = u_def.http("GET", "/widgets.js", &[], None).await;
    let wb = widgets_body.body();
    let bar_update = u_def.http("GET", "/widgets/bar/update_dialog.js", &[], None).await;
    assert_eq!(bar_update.status, 200);
    assert!(
        bar_update.body().contains("impUpdatePill")
            && wb.contains("/widgets/bar/index.js")
            && wb.contains("update_available")
            && wb.contains("upgrade_failed")
            && wb.contains("body: {}")
            && wb.contains("!res || !res.ok")
            && wb.contains("res.data")
            && wb.contains("d.restarting")
            && wb.contains("pendingUpgradeReload = true")
            && wb.contains("/api/restart")
    );
    u_def.end().await;

    let u_dis = Ui::start_cfg("upg_dis.db", |mut c| {
        c.upgrade.enabled = false;
        c.allow_restart = false;
        c
    })
    .await;
    assert_eq!(u_dis.req("GET", "/api/state", None, 200).await["upgrade_enabled"], json!(false));
    assert_eq!(u_dis.req("GET", "/api/state", None, 200).await["allow_restart"], json!(false));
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
        .until(2, |b| b.contains("event: ready") && b.contains("\n\n"), "remote ready")
        .await;
    let ready_rem: Value = serde_json::from_str(
        sse_rem
            .buf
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
    std::fs::write(&fail_apply, "#!/bin/sh\necho 'step 1'\necho 'boom' >&2\nexit 2\n").unwrap();
    let ok_apply = tmp.path().join("ok_apply.sh");
    std::fs::write(&ok_apply, "#!/bin/sh\necho 'building'\necho 'installed'\nexit 0\n").unwrap();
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
    let ck_bad = u_bad.req("POST", "/api/update/check", Some("{}"), 200).await;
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
    let ck_ok = u_fail.req("POST", "/api/update/check", Some("{}"), 200).await;
    assert_eq!(
        (ck_ok["update_status"]["available"].clone(), ck_ok["update_status"]["can_apply"].clone()),
        (json!(true), json!(true))
    );
    sse_fail.until(2, |b| b.contains("event: update_available"), "update_available").await;
    let fail_resp = u_fail.req("POST", "/api/upgrade", Some("{}"), 500).await;
    assert_eq!(fail_resp["ok"], json!(false));
    sse_fail.until(2, |b| b.contains("event: upgrade_failed"), "upgrade_failed").await;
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
    u_fail.req("POST", "/api/update/check", Some("{}"), 200).await;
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
        raw_http(addr_ok, "GET", "/api/state", &[], None).await.body(),
    )
    .unwrap();
    assert_eq!(in_flight_state["update_status"]["status"], json!("updating"));
    assert_eq!(in_flight_state["update_status"]["stage"], json!("building"));
    assert!(in_flight_state["update_status"]["started_at_ms"].as_i64().is_some());
    let in_flight_logs = in_flight_state["update_status"]["logs"].as_array().unwrap();
    assert!(
        in_flight_logs.iter().any(|l| l.as_str().unwrap_or("").contains("building")),
        "expected buffered upgrade log in /api/state during in-flight upgrade: {in_flight_logs:?}"
    );
    let check_during_upgrade: Value = serde_json::from_str(
        raw_http(addr_ok, "POST", "/api/update/check", &[], Some("{}")).await.body(),
    )
    .unwrap();
    assert_eq!(check_during_upgrade["update_status"]["status"], json!("updating"));
    let second_resp = raw_http(addr_ok, "POST", "/api/upgrade", &[], Some("{}")).await;
    assert_eq!(second_resp.status, 409);
    let ok_resp: Value = serde_json::from_str(first_req.await.unwrap().body()).unwrap();
    assert_eq!((ok_resp["ok"].clone(), ok_resp["restarting"].clone()), (json!(true), json!(true)));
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
    assert_eq!((rst_resp["ok"].clone(), rst_resp["restarting"].clone()), (json!(true), json!(true)));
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
    let (bg, srv) =
        impromptu_ui::Ui::wire(Some(ui.clone()), true, None, None, Some(&db), true, &mut ctx)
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
        assert!(tokio::time::Instant::now() < deadline, "Ui source did not bind in time");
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
        assert!(tokio::time::Instant::now() < restart_deadline, "restarted UI did not emit new boot_id");
        tokio::time::sleep(Duration::from_millis(40)).await;
    };
    assert_ne!(boot1, boot2);
    assert_eq!(raw_http(addr, "GET", "/api/state", &[], None).await.status, 200);

    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("Ui source did not exit cleanly after cancel")
        .unwrap();
    assert_eq!(res, Err("cancelled".into()));
}

#[tokio::test] // allow_core_test
async fn external_schedule_process_restart_skips_in_process_rebind() {
    use impromptu_ui::upgrade::{
        ApplyOutcome, UpdateStatus, UpgradeFuture, UpstreamUpdateChecker,
    };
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
    let (bg, srv) =
        impromptu_ui::Ui::wire(Some(ui.clone()), true, None, None, Some(&db), true, &mut ctx)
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

    let boot_before = serde_json::from_str::<Value>(
        raw_http(addr, "GET", "/readyz", &[], None).await.body(),
    )
    .unwrap()["boot_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert_eq!(raw_http(addr, "POST", "/api/update/check", &[], Some("{}")).await.status, 200);
    let upg = raw_http(addr, "POST", "/api/upgrade", &[], Some("{}")).await;
    assert_eq!(upg.status, 200, "body={}", upg.body());
    let upg_json: Value = serde_json::from_str(upg.body()).unwrap();
    assert_eq!(upg_json["restarting"], json!(true));

    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let boot_after = serde_json::from_str::<Value>(
        raw_http(addr, "GET", "/readyz", &[], None).await.body(),
    )
    .unwrap()["boot_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(boot_before, boot_after, "external restart hook must not trigger in-process rebind");

    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(3), handle).await.unwrap().unwrap();
    assert_eq!(res, Err("cancelled".into()));
}

#[tokio::test] // allow_core_test
async fn auto_apply_poller_emits_upgrade_done_before_external_restart_and_falls_back_on_error() {
    use impromptu_ui::upgrade::{
        ApplyOutcome, UpdateStatus, UpgradeFuture, UpstreamUpdateChecker,
    };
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
    let _ = impromptu_ui::Ui::wire(Some(ui1.clone()), true, None, None, Some(&db1), true, &mut ctx1)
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
    sse1.until(4, |b| b.contains("event: upgrade_done"), "auto-apply upgrade_done").await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while calls1.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(calls1.load(Ordering::SeqCst), 1);
    cancel1.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), handle1).await.unwrap();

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
    let _ = impromptu_ui::Ui::wire(Some(ui2.clone()), true, None, None, Some(&db2), true, &mut ctx2)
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
    let boot1 = serde_json::from_str::<Value>(
        raw_http(addr2, "GET", "/readyz", &[], None).await.body(),
    )
    .unwrap()["boot_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(raw_http(addr2, "POST", "/api/update/check", &[], Some("{}")).await.status, 200);
    assert_eq!(raw_http(addr2, "POST", "/api/upgrade", &[], Some("{}")).await.status, 200);
    let dl2 = tokio::time::Instant::now() + Duration::from_secs(3);
    let boot2 = loop {
        if let Some(sse2) = SseConn::ready(addr2).await {
            if let Some(data_line) = sse2.buf.lines().find(|l| l.starts_with("data: ")) {
                if let Ok(v) = serde_json::from_str::<Value>(data_line.trim_start_matches("data: ")) {
                    if let Some(b) = v["boot_id"].as_str() {
                        if b != boot1 {
                            break b.to_string();
                        }
                    }
                }
            }
        }
        assert!(tokio::time::Instant::now() < dl2, "fallback restart did not bump boot_id");
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    assert_ne!(boot1, boot2);
    assert_eq!(calls2.load(Ordering::SeqCst), 1);
    cancel2.cancel();
    let _ = tokio::time::timeout(Duration::from_secs(3), handle2).await.unwrap();
}

#[tokio::test] // allow_core_test
async fn remote_auth_token_and_sandboxed_widget_csp_host() {
    use impromptu_ui::{resolve_ui_auth_token, UiServeArgs, UiServeArgsExt};

    let tmp = tempfile::tempdir().unwrap();
    let cfg_file = tmp.path().join("ui.toml");
    std::fs::write(&cfg_file, "[ui]\nauth_token = \"cfg-tok-123\"\n").unwrap();
    assert_eq!(resolve_ui_auth_token(Some("cli-tok"), Some(&cfg_file)).unwrap().as_deref(), Some("cli-tok"));
    if std::env::var_os("IMP_UI_TOKEN").is_none() && std::env::var_os("IMP_UI_AUTH_TOKEN").is_none()
    {
        assert_eq!(
            resolve_ui_auth_token(None, Some(&cfg_file)).unwrap().as_deref(),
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
        cli_args.clone().into_server_and_watch(db_cli.clone()).unwrap().0.auth_token.as_deref(),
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
    assert_eq!((st_json["auth_required"].clone(), st_json["authenticated"].clone()), (json!(true), json!(false)));

    for p in ["/", "/api/state", "/api/events", "/tmux/api/state", "/widgets.js", "/components.js"] {
        assert_eq!(u.http("GET", p, &[], None).await.status, 401, "expected 401 for {p}");
    }
    assert!(u.http("GET", "/", &[], None).await.body().contains("/api/auth/login"));

    // Wrong Bearer token -> 401; valid Bearer token -> 200.
    assert_eq!(
        u.http("GET", "/api/state", &[("Authorization", "Bearer wrong-token")], None).await.status,
        401
    );
    let bearer_ok = u.http("GET", "/api/state", &[("Authorization", &format!("Bearer {tok}"))], None).await;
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
        .http("POST", "/api/auth/login", &[("Origin", orig.as_str())], Some(r#"{"token":"nope"}"#))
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
    assert!(lh.contains("set-cookie: imp_ui_auth=") && lh.contains("httponly") && lh.contains("samesite=lax"));

    let cookie_hdr = format!("imp_ui_auth={tok}");
    for p in ["/", "/api/state", "/tmux/api/state", "/widgets.js", "/components.js"] {
        assert_eq!(
            u.http("GET", p, &[("Cookie", cookie_hdr.as_str())], None).await.status,
            200,
            "expected 200 with cookie for {p}"
        );
    }
    let w_body = u.http("GET", "/widgets.js", &[("Cookie", cookie_hdr.as_str())], None).await;
    assert!(
        w_body.body().contains("sandbox', 'allow-scripts'")
            && w_body.body().contains("/widget_frame")
            && w_body.body().contains("ev.origin !== 'null'")
            && w_body.body().contains("ALLOWED_SANDBOX_CMDS")
    );

    // 3. Sandboxed widget host (/widget_frame) enforces strict CSP & isolation headers.
    {
        let wf = u.http("GET", "/widget_frame", &[], None).await;
        assert_eq!(wf.status, 200);
        let wh = wf.headers.to_ascii_lowercase();
        assert!(
            wh.contains("content-security-policy:")
                && wh.contains("default-src 'none'")
                && wh.contains("connect-src 'none'")
                && wh.contains("frame-ancestors 'self'")
                && wh.contains("x-content-type-options: nosniff")
                && wh.contains("referrer-policy: no-referrer")
        );
        assert!(wf.body().contains("ev.source !== window.parent") && wf.body().contains("widget.ready"));
    }

    let logout = u.http("POST", "/api/auth/logout", &[("Origin", orig.as_str())], Some("{}")).await;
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
    assert!(schema_ep["schema"].as_array().is_some_and(|a| !a.is_empty()));
    assert_eq!(g["ok"], json!(true));
    assert_eq!(g["exists"], json!(true));
    assert_eq!(g["writable"], json!(true));
    assert_eq!(g["config"]["ui"]["auth_token"], json!("[REDACTED]"));
    assert_eq!(g["config"]["swarm"]["api_key"], json!("[REDACTED]"));
    assert_eq!(g["config"]["swarm"]["max_workers"], json!(4));
    assert!(g["config"]["store"]["path"].as_str().is_some());
    assert!(g["toml"].as_str().unwrap_or("").contains("[swarm]"));
    assert!(g["sources"].as_array().unwrap().iter().any(|s| s["id"] == "config_file" && s["loaded"] == json!(true)));

    // Invalid payloads are rejected with 400 without modifying config.toml.
    let bad_toml = u.req("POST", "/api/config", Some(r#"{"raw":"[ui\nbad","format":"toml"}"#), 400).await;
    assert!(bad_toml["error"].as_str().is_some());
    let bad_port = u.req("POST", "/api/config", Some(r#"{"config":{"ui":{"port":0}}}"#), 400).await;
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
    assert!(disk_after.contains("sk-swarm-secret-123"), "secret clobbered: {disk_after}");
    assert!(disk_after.contains("ui-secret-token"), "auth_token clobbered: {disk_after}");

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
    for sec in ["store", "stores", "ui", "upgrade", "plugins", "skills", "models", "swarm", "roles"] {
        assert!(g_all["config"].get(sec).is_some(), "missing section {sec} in /api/config: {g_all}");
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
        "roles",
    ] {
        assert!(schema_secs.contains(&expected), "missing schema section {expected}: {schema_secs:?}");
    }

    // preset:settings is listed by GET /api/windows and opens a Settings window inside the active
    // session WITHOUT wiping prior windows; killing its pane restores the exact previous window.
    let wins = u.req("GET", "/api/windows?include_presets=1", None, 200).await;
    assert!(wins["windows"].as_array().unwrap().iter().any(|w| w["id"] == "preset:settings"));
    let pre_state = u.req("GET", "/tmux/api/state", None, 200).await;
    let pre_wins = pre_state["state"]["sessions"][0]["windows"].as_array().unwrap();
    let pre_count = pre_wins.len();
    assert!(pre_count >= 2);
    let target_prev = pre_wins[1]["id"].as_str().unwrap().to_string();
    u.req(
        "POST",
        "/tmux/api/cmd",
        Some(&serde_json::to_string(&json!({"cmd": format!("select-window -t {target_prev}")})).unwrap()),
        200,
    )
    .await;

    let act = u.req("POST", "/api/windows/activate", Some(r#"{"id":"preset:settings"}"#), 200).await;
    let act_wins = act["state"]["sessions"][0]["windows"].as_array().unwrap();
    assert_eq!(act_wins.len(), pre_count + 1);
    let settings_win = act_wins.last().unwrap();
    assert_eq!(settings_win["name"], json!("Settings"));
    assert_eq!(settings_win["root"]["kind"], json!("settings"));
    assert_eq!(act["state"]["sessions"][0]["active_window"], settings_win["id"]);
    assert_eq!(act["return_to"], json!(target_prev));
    assert!(
        !act["state"]["floating"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["kind"] == "omni"),
        "preset:settings must not mount floating omni: {act}"
    );
    let settings_pane_id = settings_win["root"]["id"].as_str().unwrap().to_string();
    let closed = u
        .req(
            "POST",
            "/tmux/api/cmd",
            Some(&serde_json::to_string(&json!({"cmd": format!("kill-pane -t {settings_pane_id}")})).unwrap()),
            200,
        )
        .await;
    assert_eq!(closed["state"]["sessions"][0]["windows"].as_array().unwrap().len(), pre_count);
    assert_eq!(closed["state"]["sessions"][0]["active_window"], json!(target_prev));

    u.end().await;

    // Server without config_path exposes runtime view and rejects writes cleanly.
    let u_ro = Ui::start_cfg("cfg_ro.db", |c| c).await;
    let gro = u_ro.req("GET", "/api/config", None, 200).await;
    assert_eq!(gro["writable"], json!(false));
    u_ro.req("POST", "/api/config", Some(r#"{"config":{"ui":{"poll_ms":250}}}"#), 400).await;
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
            Some(r#"{"raw":"[ui]\nstale_after_secs = 333\n","format":"toml","validate_only":true}"#),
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

    // 1. Hermetic checks: served HTML & widgets.js include EventSource.CLOSED recovery,
    //    /api/auth/status 401 probe, and bounded backoff reconnect (never silently stalled).
    let html_resp = raw_http(addr, "GET", "/", &[("Cookie", cookie_hdr.as_str())], None).await;
    assert_eq!(html_resp.status, 200);
    check_html(
        html_resp.body(),
        "EventSource.CLOSED ;; /api/auth/status ;; location.reload() ;; visibilitychange",
        "",
    );
    let wjs_resp =
        raw_http(addr, "GET", "/widgets.js", &[("Cookie", cookie_hdr.as_str())], None).await;
    assert_eq!(wjs_resp.status, 200);
    check_html(
        wjs_resp.body(),
        "EventSource.CLOSED ;; /api/auth/status ;; location.reload() ;; visibilitychange",
        "",
    );

    // Capture initial boot_id over /api/events, restart server on same port, and verify new boot_id.
    let mut sse1 =
        SseConn::connect_with_headers(addr, "/api/events", &[("Cookie", cookie_hdr.as_str())])
            .await
            .unwrap();
    let ready1 = sse1.until(3, |b| b.contains("event: ready") && b.contains("\n\n"), "ready1").await;
    drop(sse1);
    let boot1 = ready1
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .and_then(|d| serde_json::from_str::<Value>(d.trim()).ok())
        .and_then(|v| v["boot_id"].as_str().map(str::to_string))
        .expect("missing boot_id on initial ready");

    srv1.shutdown().await;
    let mut cfg2 = ServerConfig::new(&db);
    cfg2.port = port;
    cfg2.allow_remote = true;
    cfg2.auth_token = Some(tok.into());
    cfg2.poll_ms = 20;
    let srv2 = start_server(cfg2).await.unwrap();
    let mut sse2 =
        SseConn::connect_with_headers(addr, "/api/events", &[("Cookie", cookie_hdr.as_str())])
            .await
            .unwrap();
    let ready2 = sse2.until(3, |b| b.contains("event: ready") && b.contains("\n\n"), "ready2").await;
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
    if cdp_chrome_bin().is_some() && _has_node_ws {
        let srv_slot = std::sync::Arc::new(tokio::sync::Mutex::new(Some(srv2)));
        let ctrl = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctrl_port = ctrl.local_addr().unwrap().port();
        let db_ctrl = db.clone();
        let srv_slot_c = srv_slot.clone();
        let ctrl_task = tokio::spawn(async move {
            for _ in 0..4 {
                let Ok((mut sock, _)) = ctrl.accept().await else { break };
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
                    let mut c = ServerConfig::new(&db_ctrl);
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
  const chrome = spawn('/usr/bin/google-chrome', [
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

      // A. Initial connection reaches "live".
      let st = '';
      for (let i = 0; i < 40; i++) { st = await evalJs("document.getElementById('statusText')?.textContent || ''"); if (st === 'live') break; await sleep(150); }
      if (st !== 'live') throw new Error(`initial status not live: ${st}`);

      // B. Stop server -> UI shows reconnecting..., then restart -> UI automatically recovers to "live".
      if ((await sendCtrl('stop')) !== 'stopped') throw new Error('stop failed');
      for (let i = 0; i < 30; i++) { st = await evalJs("document.getElementById('statusText')?.textContent || ''"); if (st === 'reconnecting...') break; await sleep(150); }
      if (st !== 'reconnecting...') throw new Error(`expected reconnecting... when down, got: ${st}`);

      if ((await sendCtrl('start')) !== 'started') throw new Error('start failed');
      for (let i = 0; i < 60; i++) { st = await evalJs("document.getElementById('statusText')?.textContent || ''"); if (st === 'live') break; await sleep(150); }
      if (st !== 'live') throw new Error(`did not recover to live after server restart: ${st}`);

      // C. Clear cookies (simulating auth loss) and bounce server so real EventSource hits 401 ->
      //    page must automatically reload to Sign-In (#tok) instead of wedging at "reconnecting...".
      await call('Network.clearBrowserCookies');
      if ((await sendCtrl('stop')) !== 'stopped') throw new Error('stop2 failed');
      if ((await sendCtrl('start')) !== 'started') throw new Error('start2 failed');
      let loginOk = false;
      for (let i = 0; i < 60; i++) { loginOk = Boolean(await evalJs("Boolean(document.getElementById('tok'))")); if (loginOk) break; await sleep(150); }
      if (!loginOk) throw new Error('expected automatic reload to Sign-In form (#tok) after EventSource 401');
    };
    const timeout = new Promise((_, rej) => {
      timer = setTimeout(() => rej(new Error('[cdp] internal 25s timeout')), 25000);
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
        let out = tokio::process::Command::new("node")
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
        let codes: Vec<&str> =
            diags.iter().filter_map(|d| d["code"].as_str()).collect();
        assert!(codes.contains(&"plugin_manifest_invalid"), "{ep} missing plugin_manifest_invalid: {codes:?}");
        assert!(codes.contains(&"skill_path_missing"), "{ep} missing skill_path_missing: {codes:?}");
        assert!(codes.contains(&"models_config_invalid"), "{ep} missing models_config_invalid: {codes:?}");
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

#[tokio::test] // allow_core_test
async fn wave0a_js_bundle_etag_304_and_catalog_cache_invalidation() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("wave0a_routes.db");
    let fe = dir.path().join("assets");
    let widgets_dir = fe.join("widgets");
    std::fs::create_dir_all(&widgets_dir).unwrap();
    std::fs::write(fe.join("index.html"), "<!doctype html><html><body>wave0a</body></html>").unwrap();
    std::fs::write(widgets_dir.join("store.js"), "window.TMUX_WIDGETS['store']=()=>'v1';").unwrap();

    let cfg_path = dir.path().join("config.toml");
    std::fs::write(&cfg_path, "[ui]\ndeveloper_mode = false\n").unwrap();

    let mut cfg = ServerConfig::new(&db).with_config_path(&cfg_path);
    cfg.hot_reload = true;
    cfg.frontend_dir = Some(fe.clone());
    cfg.port = 0;
    cfg.poll_ms = 20;
    let srv = start_server(cfg).await.unwrap();
    let addr = srv.addr();

    fn header_val(headers: &str, key: &str) -> Option<String> {
        let needle = format!("{}:", key.to_ascii_lowercase());
        headers.lines().find_map(|line| {
            let low = line.to_ascii_lowercase();
            low.starts_with(&needle).then(|| line[needle.len()..].trim().to_string())
        })
    }

    let st_init: serde_json::Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    let esm_cc = if st_init["hot_reload"] == true { "no-cache" } else { "private, max-age=60" };

    // 1. /widgets.js, /components.js, and ESM endpoints return ETag + Cache-Control and honor If-None-Match -> 304.
    for (path, want_cc) in [
        ("/widgets.js", "no-cache"),
        ("/components.js", "no-cache"),
        ("/sdk/components.js", esm_cc),
        ("/core/store_client.js", esm_cc),
        ("/components/button.js", esm_cc),
        ("/core/workspace/index.js", esm_cc),
    ] {
        let r1 = raw_http(addr, "GET", path, &[], None).await;
        assert_eq!(r1.status, 200, "GET {path}");
        let cc = header_val(&r1.headers, "cache-control").unwrap_or_default();
        assert_eq!(cc, want_cc, "{path} expected Cache-Control: {want_cc}, got {cc}");
        let etag = header_val(&r1.headers, "etag").expect("expected ETag header");
        assert!(etag.starts_with('"') && etag.ends_with('"'), "expected quoted ETag: {etag}");

        let r304 = raw_http(addr, "GET", path, &[("If-None-Match", etag.as_str())], None).await;
        assert_eq!(r304.status, 304, "{path} expected 304 Not Modified");
        assert!(r304.bytes.is_empty(), "{path} 304 response must have empty body");

        let weak = format!("W/{etag}");
        let r304_w = raw_http(addr, "GET", path, &[("If-None-Match", weak.as_str())], None).await;
        assert_eq!(r304_w.status, 304, "{path} weak ETag expected 304 Not Modified");
    }

    let w_before = raw_http(addr, "GET", "/widgets.js", &[], None).await;
    let w_etag_before = header_val(&w_before.headers, "etag").unwrap();
    let st_before: serde_json::Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    assert_eq!(st_before["feedback"]["developer_mode"], false);

    // 2. Warm /api/state hits RAM cache fast (< 40ms median even in debug builds).
    let mut warm_ms = Vec::new();
    for _ in 0..5 {
        let t0 = std::time::Instant::now();
        let r = raw_http(addr, "GET", "/api/state", &[], None).await;
        assert_eq!(r.status, 200);
        warm_ms.push(t0.elapsed().as_millis());
    }
    warm_ms.sort();
    let state_budget_ms = if cfg!(debug_assertions) { 100 } else { 40 };
    assert!(
        warm_ms[2] < state_budget_ms,
        "warm /api/state median {}ms ({warm_ms:?}, expected <{state_budget_ms}ms)",
        warm_ms[2]
    );

    // 3. /api/config mutation invalidates CatalogSnapshot immediately.
    let cfg_put = raw_http(
        addr,
        "POST",
        "/api/config",
        &[("Content-Type", "application/json")],
        Some(r#"{"raw":"[ui]\ndeveloper_mode = true\n"}"#),
    )
    .await;
    assert_eq!(cfg_put.status, 200, "POST /api/config: {}", cfg_put.body());
    let st_after_cfg: serde_json::Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    assert_eq!(st_after_cfg["feedback"]["developer_mode"], true);

    // 4. POST /api/skills/reload succeeds and clears CatalogSnapshot cleanly.
    let reload = raw_http(addr, "POST", "/api/skills/reload", &[], Some("{}")).await;
    assert_eq!(reload.status, 200);

    // 5. Frontend asset edit bumps frontend_gen -> rotates /widgets.js ETag & /api/state ui_version.
    let mut sse = SseConn::ready(addr).await.unwrap();
    std::fs::write(widgets_dir.join("store.js"), "window.TMUX_WIDGETS['store']=()=>'v2';").unwrap();
    sse.until(5, |b| b.contains("event: frontend_reload"), "reload").await;
    drop(sse);

    let r_stale =
        raw_http(addr, "GET", "/widgets.js", &[("If-None-Match", w_etag_before.as_str())], None)
            .await;
    assert_eq!(r_stale.status, 200, "old ETag must return 200 after frontend_reload");
    let w_etag_after = header_val(&r_stale.headers, "etag").unwrap();
    assert_ne!(w_etag_before, w_etag_after);
    assert!(r_stale.body().contains("'v2'"));
    let st_after_fe: serde_json::Value =
        serde_json::from_str(raw_http(addr, "GET", "/api/state", &[], None).await.body()).unwrap();
    assert_ne!(st_before["ui_version"], st_after_fe["ui_version"]);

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
        ("POST", "/api/event", Some(r#"{"kind":"agent.spawn","target":"supervisor:lead"}"#)),
        ("POST", "/api/commit", Some(commit_spawn_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_store, body).await;
        assert_eq!(r.status, 403, "{method} {path} store spoof: {}", r.body());
    }

    // Non-owner agent header is denied (403) on all Tier-3 roster/model/config/node/tag/elevation endpoints.
    for (method, path, body) in [
        ("POST", "/api/workers", Some(r#"{"role":"worker"}"#)),
        ("POST", "/api/agents/worker1/stop", Some("{}")),
        ("POST", "/api/agents/worker1/model", Some(r#"{"model":"m2"}"#)),
        ("DELETE", "/api/agents/worker1", None),
        ("POST", "/api/models/refresh", Some("{}")),
        ("POST", "/api/event", Some(r#"{"kind":"agent.spawn","target":"supervisor:lead"}"#)),
        ("POST", "/api/event", Some(r#"{"kind":"Agent.Spawn","target":"supervisor:lead"}"#)),
        ("POST", "/api/event", Some(r#"{"kind":"MODEL.SWAP","target":"*","payload":{"model":"m2"}}"#)),
        ("POST", "/api/node", Some(r#"{"id":"agent:evil","tags":["actor","agent"],"body":{"spec":{"model":"m2"}}}"#)),
        ("POST", "/api/node", Some(r#"{"id":"agent:worker1","tags":["actor","agent"],"body":{"spec":{"model":"m2"}}}"#)),
        ("DELETE", "/api/nodes/agent:worker1", None),
        ("POST", "/api/tags/apply", Some(r#"{"node_id":"agent:worker1","add":["model:m2"]}"#)),
        ("POST", "/api/tags/apply", Some(r#"{"node_ids":["agent:worker1"],"add":["model:m2"]}"#)),
        ("POST", "/api/tags/merge", Some(r#"{"from":"a","into":"b"}"#)),
        ("POST", "/api/config", Some(r#"{"raw":"[ui]\ndeveloper_mode = true\n"}"#)),
        ("POST", "/api/commit", Some(commit_put_actor_json.as_str())),
        ("POST", "/api/commit", Some(commit_forge_owner_json.as_str())),
        ("POST", "/api/commit", Some(commit_forge_elev_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_agent, body).await;
        assert_eq!(r.status, 403, "{method} {path} agent call must return 403: {}", r.body());
    }

    // UntrustedData provenance header is denied (403) across HTTP mutation endpoints even without agent principal.
    for (method, path, body) in [
        ("POST", "/api/workers", Some(r#"{"role":"worker"}"#)),
        ("POST", "/api/agents/worker1/model", Some(r#"{"model":"m2"}"#)),
        ("POST", "/api/node", Some(r#"{"tags":["note"],"body":{"message":"hi"}}"#)),
        ("DELETE", "/api/nodes/agent:worker1", None),
        ("POST", "/api/tags/apply", Some(r#"{"node_id":"agent:worker1","add":["x"]}"#)),
        ("POST", "/api/tags/merge", Some(r#"{"from":"a","into":"b"}"#)),
        ("POST", "/api/config", Some(r#"{"raw":"[ui]\ndeveloper_mode = true\n"}"#)),
        ("POST", "/api/event", Some(r#"{"kind":"note.created","target":"*"}"#)),
        ("POST", "/api/commit", Some(commit_spawn_json.as_str())),
    ] {
        let r = raw_http(addr, method, path, &hdr_untrusted, body).await;
        assert_eq!(r.status, 403, "{method} {path} untrusted_data call must return 403: {}", r.body());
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
    let ok_stop = raw_http(addr, "POST", "/api/agents/worker1/stop", &hdr_human, Some("{}")).await;
    assert_eq!(ok_stop.status, 202, "human /stop: {}", ok_stop.body());

    srv.shutdown().await;
}
