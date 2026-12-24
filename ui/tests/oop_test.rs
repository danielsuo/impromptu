use super::common::*;

#[tokio::test] // allow_core_test
async fn oop_widgets_and_oop_layouts_confinement_and_routes() {
    use impromptu_store::orm::{ColDef, ColType, SqlVal, TableSchema};
    use impromptu_store::CommitOp;
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().unwrap();
    let plugin_root = tmp.path().join("ops");
    let outside_dir = tmp.path().join("outside");
    std::fs::create_dir_all(plugin_root.join("assets")).unwrap();
    std::fs::create_dir_all(plugin_root.join("layouts")).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(plugin_root.join("plugin.toml"), "name = \"ops\"\n").unwrap();

    let js_path = plugin_root.join("assets/ops_card.js");
    std::fs::write(&js_path, "window.TMUX_WIDGETS['ops-card'] = () => {};\n").unwrap();
    let html_path = plugin_root.join("assets/ops_frame.html");
    std::fs::write(&html_path, "<div>OOP Frame</div>").unwrap();
    let tmux_path = plugin_root.join("layouts/ops.tmux");
    std::fs::write(
        &tmux_path,
        "new-session -n ops\nset-pane -t p1 -k ops-card -T \"Ops Card\"\n",
    )
    .unwrap();
    let bad_tmux = plugin_root.join("layouts/bad.tmux");
    std::fs::write(&bad_tmux, "not-a-valid-tmux-verb\n").unwrap();

    // Outside files & escaping symlinks must never be served.
    let secret_js = outside_dir.join("secret.js");
    std::fs::write(&secret_js, "console.log('leak');\n").unwrap();
    let secret_tmux = outside_dir.join("secret.tmux");
    std::fs::write(&secret_tmux, "new-session -n leaked\n").unwrap();
    let sym_js = plugin_root.join("assets/escape.js");
    let sym_tmux = plugin_root.join("layouts/escape.tmux");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret_js, &sym_js).unwrap();
        std::os::unix::fs::symlink(&secret_tmux, &sym_tmux).unwrap();
    }

    // 1. Store without oop_widgets / oop_layouts returns empty lists cleanly.
    let u0 = Ui::start_cfg("oop_empty.db", |c| c).await;
    let st0 = u0.req("GET", "/api/state", None, 200).await;
    assert_eq!((st0["oop_widgets"].clone(), st0["oop_layouts"].clone()), (json!([]), json!([])));
    u0.end().await;

    // 1b. load_plugin_roots supports relative paths (resolved vs config.toml dir) and plugin.toml file paths.
    let cfg_dir = tmp.path().join("cfg_dir");
    let rel_plug = cfg_dir.join("plugins/rel_ops");
    std::fs::create_dir_all(&rel_plug).unwrap();
    std::fs::write(rel_plug.join("plugin.toml"), "name = \"rel_ops\"\n").unwrap();
    let cfg_toml = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_toml,
        format!(
            "[plugins]\npaths = [\"plugins/rel_ops\", \"{}\"]\n",
            plugin_root.join("plugin.toml").display()
        ),
    )
    .unwrap();
    let roots = impromptu_ui::load_plugin_roots(Some(&cfg_toml)).unwrap();
    assert_eq!(roots, vec![rel_plug, plugin_root.clone()]);

    // 1c. With empty plugin_roots, regular files without a plugin.toml ancestor are rejected (403).
    let u_no_roots = Ui::start_cfg("oop_no_roots.db", |c| c).await;
    let w_schema = TableSchema {
        name: "oop_widgets",
        primary_key: "id",
        columns: &[
            ColDef { name: "id", ty: ColType::Text, nullable: false },
            ColDef { name: "plugin", ty: ColType::Text, nullable: false },
            ColDef { name: "kind", ty: ColType::Text, nullable: false },
            ColDef { name: "title", ty: ColType::Text, nullable: false },
            ColDef { name: "mode", ty: ColType::Text, nullable: false },
            ColDef { name: "entry", ty: ColType::Text, nullable: true },
            ColDef { name: "url", ty: ColType::Text, nullable: true },
            ColDef { name: "subscribes", ty: ColType::Json, nullable: false },
        ],
        indexes: &[],
        versioned: false,
    };
    u_no_roots.store.ensure_table(&w_schema).unwrap();
    let mut vals = BTreeMap::new();
    for (k, v) in [
        ("id", SqlVal::Text("outside:leak".into())),
        ("plugin", SqlVal::Text("outside".into())),
        ("kind", SqlVal::Text("leak".into())),
        ("title", SqlVal::Text("Leak".into())),
        ("mode", SqlVal::Text("module".into())),
        ("entry", SqlVal::Text(secret_js.to_str().unwrap().into())),
        ("url", SqlVal::Null),
        ("subscribes", SqlVal::Json(json!([]))),
    ] {
        vals.insert(k.to_string(), v);
    }
    u_no_roots
        .store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "oop_widgets".into(),
                pk: SqlVal::Text("outside:leak".into()),
                values: vals,
                actor: "human:owner".into(),
                silent: true,
            }],
        )
        .unwrap();
    assert_eq!(u_no_roots.req("GET", "/api/state", None, 200).await["oop_widgets"], json!([]));
    assert_eq!(u_no_roots.http("GET", "/widgets/plugins/outside/leak.js", &[], None).await.status, 403);
    u_no_roots.end().await;

    // 2. Populate oop_widgets & oop_layouts tables and test routes, confinement, and auth.
    let widgets_schema = TableSchema {
        name: "oop_widgets",
        primary_key: "id",
        columns: &[
            ColDef { name: "id", ty: ColType::Text, nullable: false },
            ColDef { name: "plugin", ty: ColType::Text, nullable: false },
            ColDef { name: "kind", ty: ColType::Text, nullable: false },
            ColDef { name: "title", ty: ColType::Text, nullable: false },
            ColDef { name: "mode", ty: ColType::Text, nullable: false },
            ColDef { name: "entry", ty: ColType::Text, nullable: true },
            ColDef { name: "url", ty: ColType::Text, nullable: true },
            ColDef { name: "subscribes", ty: ColType::Json, nullable: false },
        ],
        indexes: &[],
        versioned: false,
    };
    let layouts_schema = TableSchema {
        name: "oop_layouts",
        primary_key: "id",
        columns: &[
            ColDef { name: "id", ty: ColType::Text, nullable: false },
            ColDef { name: "plugin", ty: ColType::Text, nullable: false },
            ColDef { name: "name", ty: ColType::Text, nullable: false },
            ColDef { name: "path", ty: ColType::Text, nullable: false },
        ],
        indexes: &[],
        versioned: false,
    };

    let put_w = |pk: &str, pairs: Vec<(&str, SqlVal)>| -> CommitOp {
        let mut values = BTreeMap::new();
        for (k, v) in pairs {
            values.insert(k.to_string(), v);
        }
        CommitOp::TablePut {
            table: "oop_widgets".into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: "human:owner".into(),
            silent: true,
        }
    };
    let put_l = |pk: &str, pairs: Vec<(&str, &str)>| -> CommitOp {
        let mut values = BTreeMap::new();
        for (k, v) in pairs {
            values.insert(k.to_string(), SqlVal::Text(v.to_string()));
        }
        CommitOp::TablePut {
            table: "oop_layouts".into(),
            pk: SqlVal::Text(pk.into()),
            values,
            actor: "human:owner".into(),
            silent: true,
        }
    };

    let tok = "oop-auth-tok";
    let u = Ui::start_cfg("oop_live.db", |mut c| {
        c.allow_remote = true;
        c.plugin_roots = vec![tmp.path().join("ops")];
        c.with_auth_token(tok)
    })
    .await;
    u.store.ensure_table(&widgets_schema).unwrap();
    u.store.ensure_table(&layouts_schema).unwrap();

    let dotdot_js = format!("{}/../outside/secret.js", plugin_root.display());
    u.store
        .commit(
            &[],
            &[
                put_w(
                    "ops:ops-card",
                    vec![
                        ("id", SqlVal::Text("ops:ops-card".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("ops-card".into())),
                        ("title", SqlVal::Text("Ops Card".into())),
                        ("mode", SqlVal::Text("module".into())),
                        ("entry", SqlVal::Text(js_path.to_str().unwrap().into())),
                        ("url", SqlVal::Null),
                        ("subscribes", SqlVal::Json(json!(["ops.tick"]))),
                    ],
                ),
                put_w(
                    "ops:ops-frame",
                    vec![
                        ("id", SqlVal::Text("ops:ops-frame".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("ops-frame".into())),
                        ("title", SqlVal::Text("Ops Frame".into())),
                        ("mode", SqlVal::Text("iframe".into())),
                        ("entry", SqlVal::Text(html_path.to_str().unwrap().into())),
                        ("url", SqlVal::Null),
                        ("subscribes", SqlVal::Json(json!([]))),
                    ],
                ),
                put_w(
                    "ops:ops-ext",
                    vec![
                        ("id", SqlVal::Text("ops:ops-ext".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("ops-ext".into())),
                        ("title", SqlVal::Text("External".into())),
                        ("mode", SqlVal::Text("iframe".into())),
                        ("entry", SqlVal::Null),
                        ("url", SqlVal::Text("https://example.invalid/widget".into())),
                        ("subscribes", SqlVal::Json(json!([]))),
                    ],
                ),
                put_w(
                    "ops:bad-js-url",
                    vec![
                        ("id", SqlVal::Text("ops:bad-js-url".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("bad-js-url".into())),
                        ("title", SqlVal::Text("Bad".into())),
                        ("mode", SqlVal::Text("iframe".into())),
                        ("entry", SqlVal::Null),
                        ("url", SqlVal::Text("javascript:alert(1)".into())),
                        ("subscribes", SqlVal::Json(json!([]))),
                    ],
                ),
                put_w(
                    "ops:escape-sym",
                    vec![
                        ("id", SqlVal::Text("ops:escape-sym".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("escape-sym".into())),
                        ("title", SqlVal::Text("Esc".into())),
                        ("mode", SqlVal::Text("module".into())),
                        ("entry", SqlVal::Text(sym_js.to_str().unwrap().into())),
                        ("url", SqlVal::Null),
                        ("subscribes", SqlVal::Json(json!([]))),
                    ],
                ),
                put_w(
                    "ops:escape-dotdot",
                    vec![
                        ("id", SqlVal::Text("ops:escape-dotdot".into())),
                        ("plugin", SqlVal::Text("ops".into())),
                        ("kind", SqlVal::Text("escape-dotdot".into())),
                        ("title", SqlVal::Text("DotDot".into())),
                        ("mode", SqlVal::Text("module".into())),
                        ("entry", SqlVal::Text(dotdot_js)),
                        ("url", SqlVal::Null),
                        ("subscribes", SqlVal::Json(json!([]))),
                    ],
                ),
                put_l(
                    "ops:ops",
                    vec![
                        ("id", "ops:ops"),
                        ("plugin", "ops"),
                        ("name", "ops"),
                        ("path", tmux_path.to_str().unwrap()),
                    ],
                ),
                put_l(
                    "ops:bad",
                    vec![
                        ("id", "ops:bad"),
                        ("plugin", "ops"),
                        ("name", "bad"),
                        ("path", bad_tmux.to_str().unwrap()),
                    ],
                ),
                put_l(
                    "ops:escape",
                    vec![
                        ("id", "ops:escape"),
                        ("plugin", "ops"),
                        ("name", "escape"),
                        ("path", sym_tmux.to_str().unwrap()),
                    ],
                ),
            ],
        )
        .unwrap();

    let auth = [("Authorization", "Bearer oop-auth-tok")];
    // Unauthenticated OOP endpoints must reject with 401.
    assert_eq!(u.http("GET", "/widgets/plugins/ops/ops-card.js", &[], None).await.status, 401);
    assert_eq!(
        u.http("POST", "/api/tmux/layout", &[], Some(r#"{"id":"ops:ops"}"#)).await.status,
        401
    );

    let state_reply = u.http("GET", "/api/state", &auth, None).await;
    assert_eq!(state_reply.status, 200);
    let st: Value = serde_json::from_slice(&state_reply.bytes).unwrap();
    let w_ids: Vec<&str> = st["oop_widgets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["id"].as_str())
        .collect();
    assert_eq!(w_ids, vec!["ops:ops-card", "ops:ops-ext", "ops:ops-frame"]);
    let l_ids: Vec<&str> = st["oop_layouts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["id"].as_str())
        .collect();
    assert_eq!(l_ids, vec!["ops:bad", "ops:ops"]);

    // Valid module & iframe HTML assets serve cleanly; escaping/unsafe routes return 403/404.
    let js_reply = u.http("GET", "/widgets/plugins/ops/ops-card.js", &auth, None).await;
    assert_eq!(js_reply.status, 200);
    assert!(js_reply.headers.to_ascii_lowercase().contains("application/javascript"));
    assert!(js_reply.body().contains("window.TMUX_WIDGETS['ops-card']"));

    let html_reply = u.http("GET", "/widgets/plugins/ops/ops-frame.json", &auth, None).await;
    assert_eq!(html_reply.status, 200);
    let html_json: Value = serde_json::from_slice(&html_reply.bytes).unwrap();
    assert_eq!(html_json["html"], json!("<div>OOP Frame</div>"));

    assert_eq!(u.http("GET", "/widgets/plugins/ops/escape-sym.js", &auth, None).await.status, 403);
    assert_eq!(u.http("GET", "/widgets/plugins/ops/escape-dotdot.js", &auth, None).await.status, 403);
    assert_eq!(u.http("GET", "/widgets/plugins/ops/ops-card.json", &auth, None).await.status, 400);
    assert_eq!(u.http("GET", "/widgets/plugins/ops/missing.js", &auth, None).await.status, 404);

    // Canonical /widgets/plugins/* routes serve confined plugin assets.
    assert_eq!(u.http("GET", "/widgets/plugins/ops/ops-card.js", &auth, None).await.status, 200);
    assert_eq!(u.http("GET", "/widgets/plugins/ops/ops-frame.json", &auth, None).await.status, 200);

    // Retired legacy /api/tmux/layout and /tmux/api/state routes return 404.
    assert_eq!(
        u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"ops:ops"}"#)).await.status,
        404
    );
    assert_eq!(u.http("GET", "/tmux/api/state", &auth, None).await.status, 404);

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn direct_ui_oop_discovery_tables_permissions_and_widget_action() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let plug_dir = cfg_dir.join("plugins/board");
    let disabled_dir = cfg_dir.join("plugins/off");
    std::fs::create_dir_all(plug_dir.join("assets")).unwrap();
    std::fs::create_dir_all(plug_dir.join("ui/dist")).unwrap();
    std::fs::create_dir_all(plug_dir.join("layouts")).unwrap();
    std::fs::create_dir_all(&disabled_dir).unwrap();

    std::fs::write(plug_dir.join("assets/board.html"), "<div>Board</div>").unwrap();
    std::fs::write(
        plug_dir.join("ui/dist/board.js"),
        "const b = await window.impFrame.ready; b.onSync(() => {}); b.notifyReady();\n",
    )
    .unwrap();
    std::fs::write(plug_dir.join("layouts/board.tmux"), "new-session -n board\n").unwrap();
    std::fs::write(disabled_dir.join("plugin.toml"), "name = \"off\"\n").unwrap();

    let script = plug_dir.join("plugin.sh");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env sh
set -eu
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"plugin/hello"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"board"}}\n' "$id"
      ;;
    *'"method":"widget/action"'*)
      printf '{"jsonrpc":"2.0","id":101,"method":"store/table_put","params":{"table":"board_items","row":{"id":"k1","label":"clicked"}}}\n'
      read -r _sr_ack || break
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true,"state":{"ran":true},"emit":[{"kind":"board.bumped","payload":{"id":"k1"}}]}}\n' "$id"
      ;;
    *'"method":"plugin/shutdown"'*)
      exit 0
      ;;
  esac
done
"#,
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    std::fs::write(
        plug_dir.join("plugin.toml"),
        format!(
            r#"
name = "board"
rpc_version = 1
handshake = true
cmd = ["sh", "{}"]

[[tables]]
name = "board_items"
primary_key = "id"
versioned = true
[[tables.columns]]
name = "id"
type = "text"
[[tables.columns]]
name = "label"
type = "text"

[[tables]]
name = "agents"
access = "read"

[[tables]]
name = "nodes"
access = "read"

[[widgets]]
kind = "board-panel"
title = "Board Panel"
mode = "iframe"
entry = "assets/board.html"
subscribes = ["board.*"]
tables = ["board_items", "agents", "nodes"]
"#,
            script.display()
        ),
    )
    .unwrap();

    let cfg_toml = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_toml,
        r#"
[plugins]
paths = ["plugins/board", "plugins/off"]

[plugins.board]
allow = ["widgets", "layouts", "tables", "events.emit"]
tables_allow = ["board_items", "agents"]
emit_allow = ["board.*"]

[plugins.off]
enabled = false
"#,
    )
    .unwrap();

    // Unified load_plugin_roots skips disabled plugins (`off`).
    let roots = impromptu_ui::load_plugin_roots(Some(&cfg_toml)).unwrap();
    assert_eq!(roots, vec![plug_dir.clone()]);

    let tok = "oop-direct-tok";
    let u = Ui::start_cfg("oop_direct.db", |mut c| {
        c.allow_remote = true;
        c.plugin_roots = roots.clone();
        c.with_config_path(cfg_toml.clone()).with_auth_token(tok)
    })
    .await;
    let bearer = format!("Bearer {tok}");
    let auth = [("Authorization", bearer.as_str())];

    // Seed an agent row in Store (third-party/core table) without running any Agent.
    upsert_agent(&u.store, "ag-1", "worker", Some("idle"), None, None);

    // 1. Direct ui/ discovery sees widgets, layouts, and permitted tables WITHOUT Agent -> Store detour.
    let st_reply = u.http("GET", "/api/state", &auth, None).await;
    assert_eq!(st_reply.status, 200);
    let st: Value = serde_json::from_slice(&st_reply.bytes).unwrap();
    let w_ids: Vec<&str> =
        st["oop_widgets"].as_array().unwrap().iter().filter_map(|w| w["id"].as_str()).collect();
    assert_eq!(w_ids, vec!["board:board-panel"]);
    assert_eq!(st["oop_widgets"][0]["tables"], json!(["board_items", "agents"]));
    let l_ids: Vec<&str> =
        st["oop_layouts"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str()).collect();
    assert_eq!(l_ids, vec!["board:board"]);

    // 2. Widget table bridge serves owned + allowed third-party tables and denies unpermitted `nodes`.
    let tbl_ok = u.http("GET", "/api/plugins/widgets/board/board-panel/tables", &auth, None).await;
    assert_eq!(tbl_ok.status, 200);
    let tbl_json: Value = serde_json::from_slice(&tbl_ok.bytes).unwrap();
    assert_eq!(tbl_json["tables"]["board_items"], json!([]));
    assert_eq!(tbl_json["tables"]["agents"][0]["id"], json!("ag-1"));

    let tbl_denied = u
        .http("GET", "/api/plugins/widgets/board/board-panel/tables?table=nodes", &auth, None)
        .await;
    assert_eq!(tbl_denied.status, 403);

    // 3. Retired `/widget_frame` fails closed (401 unauth, 404 authed); `<imp-frame>`
    //    (`POST /api/frame` -> single-use `GET /api/frame/{cap}`) exposes `window.impFrame`,
    //    versioned theme CSS, and cap-scoped CORS plugin assets under strict CSP.
    for retired_wf in ["/widget_frame", "/widget_frame/foo"] {
        assert_eq!(u.http("GET", retired_wf, &[], None).await.status, 401);
        let wf = u.http("GET", retired_wf, &auth, None).await;
        assert_eq!(wf.status, 404);
        assert!(!wf.body().contains("<!doctype html>"));
    }
    let board_sha = impromptu_ui::asset_pack::compute_plugin_assets_hash(&plug_dir)
        .expect("board plugin asset hash");
    let origin = format!("http://{}", u.addr);
    let mint_body = json!({
        "title": "Board Panel",
        "srcUrl": format!("/plugin-assets/board/{board_sha}/ui/dist/board.js"),
        "srcHtml": "<div>Board</div>",
    })
    .to_string();
    let mint = u
        .http(
            "POST",
            "/api/frame",
            &[
                ("Authorization", bearer.as_str()),
                ("Content-Type", "application/json"),
                ("Origin", origin.as_str()),
                ("Sec-Fetch-Site", "same-origin"),
            ],
            Some(&mint_body),
        )
        .await;
    assert_eq!(mint.status, 201, "POST /api/frame: {}", mint.body());
    let mint_json: Value = serde_json::from_slice(&mint.bytes).unwrap();
    let frame_url = mint_json["url"].as_str().expect("frame url");
    let frame_hdrs = [
        ("Sec-Fetch-Dest", "iframe"),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let fr = u.http("GET", frame_url, &frame_hdrs, None).await;
    assert_eq!(fr.status, 200, "GET {frame_url}: {}", fr.body());
    assert_eq!(u.http("GET", frame_url, &frame_hdrs, None).await.status, 404);
    let fr_csp = fr
        .headers
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim()
                .eq_ignore_ascii_case("content-security-policy")
                .then(|| v.trim())
        })
        .expect("frame CSP header");
    assert!(
        fr_csp.contains("default-src 'none'")
            && fr_csp.contains("connect-src 'none'")
            && fr_csp.contains("sandbox allow-scripts")
            && fr_csp.contains(&format!("frame-ancestors {origin}"))
            && !fr_csp.contains("blob:")
            && !fr_csp.contains("unsafe-inline"),
        "csp={fr_csp}"
    );
    let fr_body = fr.body();
    assert!(
        fr_body.contains("Object.defineProperty(win,'impFrame'")
            && fr_body.contains("frame.state")
            && fr_body.contains("frame.dispatch")
            && fr_body.contains("host.theme")
            && fr_body.contains("host.sync")
            && fr_body.contains("onTheme:")
            && fr_body.contains("onSync:"),
        "frame body missing impFrame bridge"
    );
    let mod_marker = "<script type=\"module\" src=\"";
    let mod_start = fr_body.find(mod_marker).expect("module src") + mod_marker.len();
    let mod_end = mod_start + fr_body[mod_start..].find('"').expect("module src end");
    let mod_src = &fr_body[mod_start..mod_end];
    let cap_prefix = mod_src
        .strip_suffix("ui/dist/board.js")
        .expect("cap-scoped board.js suffix");
    let asset_cap = cap_prefix
        .strip_prefix(&format!("{origin}/plugin-assets/board/{board_sha}/"))
        .expect("cap-scoped board prefix")
        .trim_end_matches('/');
    assert!(impromptu_ui::frame::is_hex128(asset_cap), "cap={asset_cap}");
    assert!(fr_csp.contains(cap_prefix), "csp={fr_csp}");
    let cap_asset = u
        .http(
            "GET",
            &format!("/plugin-assets/board/{board_sha}/{asset_cap}/ui/dist/board.js"),
            &[("Origin", "null")],
            None,
        )
        .await;
    assert_eq!(cap_asset.status, 200);
    assert!(cap_asset
        .headers
        .to_ascii_lowercase()
        .contains("access-control-allow-origin: *"));
    assert!(cap_asset.body().contains("window.impFrame.ready"));
    let css_marker = "<link rel=\"stylesheet\" href=\"";
    let css_start = fr_body.find(css_marker).expect("theme.css link") + css_marker.len();
    let css_end = css_start + fr_body[css_start..].find('"').expect("theme.css link end");
    let css_path = fr_body[css_start..css_end]
        .strip_prefix(&origin)
        .expect("same-origin theme.css");
    let theme_css = u.http("GET", css_path, &[("Origin", "null")], None).await;
    assert_eq!(theme_css.status, 200);
    assert!(theme_css.body().contains("--imp-accent"));

    // 3b. Direct widget Store RPC (`POST /api/plugins/widgets/{plugin}/{kind}/store`) enforces permissions.
    let st_put_ok = u
        .http(
            "POST",
            "/api/plugins/widgets/board/board-panel/store",
            &auth,
            Some(r#"{"req_id":"w1","action":"put","table":"board_items","row":{"id":"k0","label":"direct"}}"#),
        )
        .await;
    assert_eq!(st_put_ok.status, 200, "body={}", st_put_ok.body());

    let st_put_ro = u
        .http(
            "POST",
            "/api/plugins/widgets/board/board-panel/store",
            &auth,
            Some(r#"{"req_id":"w2","action":"put","table":"agents","row":{"id":"ag-2"}}"#),
        )
        .await;
    assert_eq!(st_put_ro.status, 403, "expected 403 on read-only agents");

    let st_query_denied = u
        .http(
            "POST",
            "/api/plugins/widgets/board/board-panel/store",
            &auth,
            Some(r#"{"req_id":"w3","action":"query","table":"nodes"}"#),
        )
        .await;
    assert_eq!(st_query_denied.status, 403, "expected 403 on unpermitted nodes");

    // 3c. Widget without `tables` capability in `allow` fails closed (403) on widget Store writes.
    let no_tbl_dir = cfg_dir.join("plugins/notbl");
    std::fs::create_dir_all(no_tbl_dir.join("assets")).unwrap();
    std::fs::write(no_tbl_dir.join("assets/w.html"), "<div>ro</div>").unwrap();
    std::fs::write(
        no_tbl_dir.join("plugin.toml"),
        "name = \"notbl\"\n[[tables]]\nname = \"notbl_items\"\nprimary_key = \"id\"\n[[tables.columns]]\nname = \"id\"\ntype = \"text\"\n[[widgets]]\nkind = \"ro-panel\"\ntitle = \"RO\"\nmode = \"iframe\"\nentry = \"assets/w.html\"\ntables = [\"notbl_items\"]\n",
    )
    .unwrap();
    let cfg_no_tbl = cfg_dir.join("config_notbl.toml");
    std::fs::write(&cfg_no_tbl, "[plugins]\npaths = [\"plugins/notbl\"]\n[plugins.notbl]\nallow = [\"widgets\"]\n").unwrap();
    let u_notbl = Ui::start_cfg("oop_notbl.db", |mut c| {
        c.allow_remote = true;
        c.with_config_path(cfg_no_tbl.clone()).with_auth_token(tok)
    })
    .await;
    let notbl_put = u_notbl
        .http(
            "POST",
            "/api/plugins/widgets/notbl/ro-panel/store",
            &auth,
            Some(r#"{"req_id":"w4","action":"put","table":"notbl_items","row":{"id":"x"}}"#),
        )
        .await;
    assert_eq!(notbl_put.status, 403, "expected 403 when Capability::Tables is omitted");

    // 3d. Plugin in config.toml omitting `widgets`/`layouts` is hidden from discovery & asset routes.
    let priv_dir = cfg_dir.join("plugins/priv");
    std::fs::create_dir_all(priv_dir.join("assets")).unwrap();
    std::fs::create_dir_all(priv_dir.join("layouts")).unwrap();
    std::fs::write(priv_dir.join("assets/hidden.html"), "<div>secret</div>").unwrap();
    std::fs::write(priv_dir.join("layouts/hidden.tmux"), "new-session -n hidden\n").unwrap();
    std::fs::write(
        priv_dir.join("plugin.toml"),
        "name = \"priv\"\n[[widgets]]\nkind = \"hidden-w\"\ntitle = \"Hidden\"\nmode = \"iframe\"\nentry = \"assets/hidden.html\"\n",
    )
    .unwrap();
    let cfg_priv = cfg_dir.join("config_priv.toml");
    std::fs::write(
        &cfg_priv,
        "[plugins]\npaths = [\"plugins/priv\"]\n[plugins.priv]\nallow = [\"tools\"]\n",
    )
    .unwrap();
    let u_priv = Ui::start_cfg("oop_priv.db", |mut c| {
        c.allow_remote = true;
        c.with_config_path(cfg_priv.clone()).with_auth_token(tok)
    })
    .await;
    let pst_r = u_priv.http("GET", "/api/state", &auth, None).await;
    let pst: Value = serde_json::from_slice(&pst_r.bytes).unwrap();
    assert_eq!(pst["oop_widgets"], json!([]));
    assert_eq!(pst["oop_layouts"], json!([]));
    assert_eq!(u_priv.http("GET", "/widgets/plugins/priv/hidden-w.json", &auth, None).await.status, 404);
    assert_eq!(
        u_priv.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"priv:hidden"}"#)).await.status,
        404
    );
    u_priv.end().await;
    u_notbl.end().await;

    // 4. `POST /api/plugins/widgets/board/board-panel/action` routes widget_action -> Store put -> emit.
    let act = u
        .http(
            "POST",
            "/api/plugins/widgets/board/board-panel/action",
            &auth,
            Some(r#"{"action":"bump","payload":{"n":1}}"#),
        )
        .await;
    assert_eq!(act.status, 200, "body={}", act.body());
    let act_json: Value = serde_json::from_slice(&act.bytes).unwrap();
    assert_eq!(act_json["ok"], json!(true));
    assert_eq!(act_json["state"]["ran"], json!(true));
    assert_eq!(act_json["emit"][0]["kind"], json!("board.bumped"));

    let tbl_after =
        u.http("GET", "/api/plugins/widgets/board/board-panel/tables?table=board_items", &auth, None).await;
    assert_eq!(tbl_after.status, 200);
    let after_json: Value = serde_json::from_slice(&tbl_after.bytes).unwrap();
    let rows = after_json["tables"]["board_items"].as_array().unwrap();
    assert!(rows.iter().any(|r| r["id"] == "k1" && r["label"] == "clicked"));
    assert!(rows.iter().any(|r| r["id"] == "k0" && r["label"] == "direct"));

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn standalone_panes_and_windows_configured_roots_only_and_symlink_escape_403() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let panes_dir = cfg_dir.join("panes");
    let windows_dir = cfg_dir.join("windows");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&panes_dir).unwrap();
    std::fs::create_dir_all(&windows_dir).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    // Standalone module JS, iframe HTML, pane.json manifest, malformed JSON, junk JSON, and excluded pane.
    std::fs::write(panes_dir.join("local_mod.js"), "window.TMUX_WIDGETS['local_mod'] = () => {};\n")
        .unwrap();
    std::fs::write(panes_dir.join("local_frame.html"), "<div>Local Frame</div>\n").unwrap();
    std::fs::write(panes_dir.join("skip_me.js"), "console.log('excluded');\n").unwrap();
    std::fs::write(panes_dir.join("broken.json"), "{not-valid-json").unwrap();
    std::fs::write(panes_dir.join("wrong_mode.json"), r#"{"mode":"foo","entry":"local_mod.js"}"#)
        .unwrap();
    std::fs::write(panes_dir.join("package.json"), r#"{"name":"junk","version":"1.0.0"}"#).unwrap();
    std::fs::write(
        panes_dir.join("bad kind.json"),
        r#"{"kind":"bad kind","entry":"local_mod.js"}"#,
    )
    .unwrap();
    std::fs::create_dir_all(panes_dir.join("custom")).unwrap();
    std::fs::write(
        panes_dir.join("custom/pane.json"),
        r#"{"title":"Custom Card","entry":"card.js","subscribes":["tick"]}"#,
    )
    .unwrap();
    std::fs::write(panes_dir.join("custom/card.js"), "window.TMUX_WIDGETS['custom'] = () => {};\n")
        .unwrap();

    // Escaping symlink inside configured panes/ and windows/ roots -> must be hidden and return 403.
    let secret_js = outside.join("secret.js");
    std::fs::write(&secret_js, "console.log('leak');\n").unwrap();
    let secret_win = outside.join("secret.json");
    std::fs::write(&secret_win, r#"{"title":"Leak","panes":[{"kind":"nodes"}]}"#).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&secret_js, panes_dir.join("escape.js")).unwrap();
        std::os::unix::fs::symlink(&secret_win, windows_dir.join("escape_win.json")).unwrap();
    }

    // Standalone .tmux and .json window specs (using existing WindowUpsertReq schema).
    std::fs::write(
        windows_dir.join("ops_tmux.tmux"),
        "new-session -n local-tmux\nset-pane -t p1 -k local_mod -T \"Local Mod\"\n",
    )
    .unwrap();
    std::fs::write(
        windows_dir.join("ops_json.json"),
        r#"{"title":"JSON Workspace","layout":"even-horizontal","panes":[{"kind":"local_mod","title":"Pane A"},{"kind":"custom","title":"Pane B"}],"floating":[{"kind":"toast","title":"T"}]}"#,
    )
    .unwrap();

    std::fs::write(
        cfg_dir.join("panes.json"),
        r#"{"entries":[{"path":"panes","exclude":["skip_me"]}]}"#,
    )
    .unwrap();
    let cfg_path = cfg_dir.join("config.toml");
    std::fs::write(
        &cfg_path,
        "[panes]\npaths = [\"panes.json\"]\n[windows]\npaths = [\"windows\"]\n",
    )
    .unwrap();

    // 1. Without [panes].paths / [windows].paths configured, zero standalone assets appear (no blind CWD scan).
    let u_empty = Ui::start_cfg("standalone_empty.db", |c| c).await;
    let st_empty = u_empty.req("GET", "/api/state", None, 200).await;
    assert_eq!(st_empty["oop_widgets"], json!([]));
    assert_eq!(u_empty.http("GET", "/widgets/plugins/local/local_mod.js", &[], None).await.status, 404);
    u_empty.end().await;

    // 2. With explicit [panes].paths & [windows].paths configured:
    let cfg_clone = cfg_path.clone();
    let u = Ui::start_cfg("standalone_cfg.db", move |c| c.with_config_path(&cfg_clone)).await;

    let st = u.req("GET", "/api/state", None, 200).await;
    let ids: Vec<&str> =
        st["oop_widgets"].as_array().unwrap().iter().filter_map(|w| w["id"].as_str()).collect();
    assert_eq!(ids, vec!["local:custom", "local:local_frame", "local:local_mod"], "ids={ids:?}");
    let win_ids: Vec<&str> =
        st["oop_layouts"].as_array().unwrap().iter().filter_map(|l| l["id"].as_str()).collect();
    assert_eq!(win_ids, vec!["local:ops_json", "local:ops_tmux"], "win_ids={win_ids:?}");

    // Valid module & iframe assets serve cleanly; excluded pane is 404; symlink escape returns 403.
    let js_res = u.http("GET", "/widgets/plugins/local/local_mod.js", &[], None).await;
    assert_eq!(js_res.status, 200);
    assert!(js_res.body().contains("TMUX_WIDGETS['local_mod']"));
    let html_res = u.req("GET", "/widgets/plugins/local/local_frame.json", None, 200).await;
    assert!(html_res["html"].as_str().unwrap().contains("Local Frame"));
    assert_eq!(u.http("GET", "/widgets/plugins/local/skip_me.js", &[], None).await.status, 404);
    assert_eq!(u.http("GET", "/widgets/plugins/local/escape.js", &[], None).await.status, 403);

    // Retired legacy /api/windows and /api/tmux/layout routes return 404.
    assert_eq!(u.http("GET", "/api/windows", &[], None).await.status, 404);
    assert_eq!(
        u.http(
            "POST",
            "/api/tmux/layout",
            &[("content-type", "application/json")],
            Some(r#"{"id":"local:ops_tmux"}"#),
        )
        .await
        .status,
        404
    );

    u.end().await;

    // 3. Single-file target ([panes].paths = ["single/card.json"]) must not widen root to `single/`.
    let single_dir = cfg_dir.join("single");
    std::fs::create_dir_all(&single_dir).unwrap();
    std::fs::write(single_dir.join("card.js"), "window.TMUX_WIDGETS['card'] = () => {};\n").unwrap();
    std::fs::write(single_dir.join("other.js"), "console.log('sibling-not-listed');\n").unwrap();
    std::fs::write(single_dir.join("card.json"), r#"{"kind":"card","entry":"card.js"}"#).unwrap();
    std::fs::write(
        single_dir.join("widen.json"),
        r#"{"kind":"widen","entry":"other.js"}"#,
    )
    .unwrap();
    let single_cfg = cfg_dir.join("single.toml");
    std::fs::write(&single_cfg, "[panes]\npaths = [\"single/card.json\"]\n").unwrap();
    let u_single = Ui::start_cfg("standalone_single.db", move |c| c.with_config_path(&single_cfg)).await;
    let st_single = u_single.req("GET", "/api/state", None, 200).await;
    let s_ids: Vec<&str> = st_single["oop_widgets"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|w| w["id"].as_str())
        .collect();
    assert_eq!(s_ids, vec!["local:card"]);
    assert_eq!(u_single.http("GET", "/widgets/plugins/local/card.js", &[], None).await.status, 200);
    assert_eq!(u_single.http("GET", "/widgets/plugins/local/other.js", &[], None).await.status, 404);
    assert_eq!(u_single.http("GET", "/widgets/plugins/local/widen.js", &[], None).await.status, 404);
    u_single.end().await;
}
