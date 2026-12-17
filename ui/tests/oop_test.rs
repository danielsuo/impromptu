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

    // Runtime JS exposes plugin dynamic loader, layout switcher, and widget opener.
    let wjs = u.http("GET", "/widgets.js", &auth, None).await;
    let bar_hdr = u.http("GET", "/widgets/bar/header_actions.js", &auth, None).await;
    assert_eq!(bar_hdr.status, 200);
    assert!(
        wjs.body().contains("syncPluginWidgetsAndLayouts")
            && wjs.body().contains("/widgets/bar/index.js")
            && bar_hdr.body().contains("impPluginLayoutSelect")
            && bar_hdr.body().contains("impPluginWidgetSelect")
            && wjs.body().contains("/api/tmux/layout")
            && wjs.body().contains("TMUX_APPLY_SNAPSHOT")
    );

    // Apply confined OOP layout, verify TmuxEngine state updates, reject bad/escaping layouts without breaking engine, then reset to default.
    let sw = u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"ops:ops"}"#)).await;
    assert_eq!(sw.status, 200);
    let sw_json: Value = serde_json::from_slice(&sw.bytes).unwrap();
    assert_eq!(sw_json["state"]["sessions"][0]["name"], json!("ops"));

    assert_eq!(
        u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"ops:escape"}"#)).await.status,
        403
    );
    assert_eq!(
        u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"ops:bad"}"#)).await.status,
        400
    );
    let tmux_after_bad = u.http("GET", "/tmux/api/state", &auth, None).await;
    assert_eq!(tmux_after_bad.status, 200);
    let t_json: Value = serde_json::from_slice(&tmux_after_bad.bytes).unwrap();
    assert_eq!(t_json["state"]["sessions"][0]["name"], json!("ops"));

    let rst = u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"default"}"#)).await;
    assert_eq!(rst.status, 200);
    let rst_json: Value = serde_json::from_slice(&rst.bytes).unwrap();
    assert_eq!(rst_json["state"]["sessions"][0]["name"], json!("impromptu"));

    u.end().await;
}

#[tokio::test] // allow_core_test
async fn direct_ui_oop_discovery_tables_permissions_and_widget_action() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let plug_dir = cfg_dir.join("plugins/board");
    let disabled_dir = cfg_dir.join("plugins/off");
    std::fs::create_dir_all(plug_dir.join("assets")).unwrap();
    std::fs::create_dir_all(plug_dir.join("layouts")).unwrap();
    std::fs::create_dir_all(&disabled_dir).unwrap();

    std::fs::write(
        plug_dir.join("assets/board.html"),
        "<div>Board</div><script>window.IMP_WIDGET.onUpdate(()=>{});</script>",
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

    // 3. `/widget_frame` exposes Store/SSE/action bridge + inlined tokens + widget.theme while keeping connect-src 'none' CSP.
    let wf = u.http("GET", "/widget_frame", &auth, None).await;
    assert_eq!(wf.status, 200);
    assert!(wf.headers.to_ascii_lowercase().contains("connect-src 'none'"));
    assert!(
        wf.body().contains("store(action, params)")
            && wf.body().contains("onUpdate(")
            && wf.body().contains("widget.store_rpc")
            && wf.body().contains("imp-tokens-css")
            && wf.body().contains("widget.theme")
            && wf.body().contains("--accent-fg")
    );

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

    // Layout activation works directly from disk too.
    let sw = u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"board:board"}"#)).await;
    assert_eq!(sw.status, 200);

    // 5. Real Chrome CDP check (runs when Chrome + websockets are available on host).
    if require_chrome_or_skip("oop_widgets_and_oop_layouts_confinement_and_routes") {
        std::fs::write(
            plug_dir.join("layouts/board.tmux"),
            "new-session -n board\nset-pane -t p1 -k board-panel -T \"Board Panel\"\n",
        )
        .unwrap();
        std::fs::write(
            plug_dir.join("assets/board.html"),
            r#"<div id="out">loading</div><button id="bump-btn" type="button">Bump</button>
<script>
const out = document.getElementById('out');
const render = () => {
  const ag = window.IMP_WIDGET.table('agents').map(r => r.id).join(',');
  const bi = window.IMP_WIDGET.table('board_items').map(r => r.id + ':' + r.label).join(',');
  out.textContent = 'ag=' + ag + ';bi=' + bi;
};
window.IMP_WIDGET.onUpdate(render);
document.getElementById('bump-btn').addEventListener('click', () => {
  window.IMP_WIDGET.action('bump', { from: 'cdp' });
});
</script>"#,
        )
        .unwrap();
        let _ = u.http("POST", "/api/tmux/layout", &auth, Some(r#"{"id":"board:board"}"#)).await;
        let py = r#"
import asyncio, json, subprocess, sys, tempfile, urllib.request, websockets
base_url, tok = sys.argv[1], sys.argv[2]
with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as prof:
    p = subprocess.Popen(
        ["/usr/bin/google-chrome", "--headless=new", "--no-sandbox", "--disable-gpu",
         "--remote-debugging-port=0", f"--user-data-dir={prof}", "--window-size=1280,800",
         f"{base_url}/?token={tok}"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    ws_url = None
    try:
        for line in p.stdout:
            if "DevTools listening on " in line:
                ws_url = line.strip().split("DevTools listening on ", 1)[1]
                break
        assert ws_url, "Chrome did not emit DevTools WS URL"
        targets = json.loads(urllib.request.urlopen(ws_url.replace("ws://", "http://").split("/devtools/")[0] + "/json/list").read())
        page_ws = next(t["webSocketDebuggerUrl"] for t in targets if t.get("type") == "page")
        async def run():
            async with websockets.connect(page_ws, max_size=8_000_000) as ws:
                mid = 0
                contexts = {}
                attached_sessions = []
                async def call(method, params=None, session_id=None):
                    nonlocal mid
                    mid += 1
                    cid = mid
                    req = {"id": cid, "method": method, "params": params or {}}
                    if session_id:
                        req["sessionId"] = session_id
                    await ws.send(json.dumps(req))
                    while True:
                        msg = json.loads(await asyncio.wait_for(ws.recv(), timeout=15))
                        if msg.get("method") == "Runtime.executionContextCreated":
                            ctx = msg["params"]["context"]
                            aux = ctx.get("auxData") or {}
                            if aux.get("isDefault") and aux.get("frameId"):
                                contexts[(msg.get("sessionId"), aux["frameId"])] = ctx["id"]
                        elif msg.get("method") == "Target.attachedToTarget":
                            attached_sessions.append((msg["params"]["sessionId"], msg["params"]["targetInfo"]))
                        if msg.get("id") == cid:
                            assert "error" not in msg, msg
                            return msg["result"]
                await call("Runtime.enable")
                await call("Page.enable")
                await call("Target.setDiscoverTargets", {"discover": True})
                await call("Target.setAutoAttach", {"autoAttach": True, "waitForDebuggerOnStart": False, "flatten": True})
                for _ in range(40):
                    await asyncio.sleep(0.15)
                    res = await call("Runtime.evaluate", {"expression": """(() => {
                        const f = document.querySelector('iframe.imp-sandbox-frame');
                        return f ? f.outerHTML : null;
                    })()""", "returnByValue": True})
                    if res["result"].get("value"):
                        break
                else:
                    raise AssertionError("sandbox iframe never mounted")
                wf_session = None
                for _ in range(30):
                    targets = await call("Target.getTargets")
                    wf_tid = next(
                        (t["targetId"] for t in targets.get("targetInfos", [])
                         if "/widget_frame" in t.get("url", "")),
                        None,
                    )
                    if wf_tid:
                        for sid, tinfo in attached_sessions:
                            if tinfo.get("targetId") == wf_tid:
                                wf_session = sid
                                break
                    if wf_session:
                        break
                    await asyncio.sleep(0.15)
                assert wf_session, f"no /widget_frame target; attached={attached_sessions} targets={targets}"
                await call("Runtime.enable", session_id=wf_session)
                last_txt = None
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.getElementById('out') ? document.getElementById('out').textContent : ''",
                        "returnByValue": True,
                    }, session_id=wf_session)
                    last_txt = r["result"].get("value", "")
                    if "ag=ag-1" in last_txt and "k1:clicked" in last_txt:
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError(f"widget_frame did not render Store rows; last_txt={last_txt!r}")
                wr = await call("Runtime.evaluate", {
                    "expression": "window.IMP_WIDGET.store('put', { table: 'board_items', row: { id: 'k2', label: 'cdp' } })",
                    "awaitPromise": True,
                    "returnByValue": True,
                }, session_id=wf_session)
                assert wr["result"]["value"]["ok"] is True, wr
                # Verify `@imp/store` widgetAction works end-to-end inside /widget_frame (via IMP_WIDGET.action)
                # and rejects empty action names.
                wf_wa = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const mod = await import('@imp/store');
                        const res = await mod.widgetAction('bump', { from: 'sdk-sandbox' });
                        let emptyErr = '';
                        try { await mod.widgetAction('   '); } catch (e) { emptyErr = String(e.message || e); }
                        return { res, emptyErr };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                }, session_id=wf_session)
                wf_wa_val = wf_wa["result"]["value"]
                assert wf_wa_val["res"]["ok"] is True, wf_wa_val
                assert wf_wa_val["res"]["door"] == "two-way", wf_wa_val
                assert wf_wa_val["res"]["data"]["state"]["ran"] is True, wf_wa_val
                assert "non-empty action name" in wf_wa_val["emptyErr"], wf_wa_val

                # Verify 1P shell `@imp/store` widgetAction posts to /api/plugins/widgets/{plugin}/{kind}/action
                # and validates target segments at the SDK boundary.
                fp_wa = await call("Runtime.evaluate", {
                    "expression": """(async () => {
                        const mod = await import('@imp/store');
                        const res = await mod.widgetAction('bump', { from: 'sdk-1p' }, { target: { plugin: 'board', kind: 'board-panel' } });
                        let missingErr = '';
                        try { await mod.widgetAction('bump', {}); } catch (e) { missingErr = String(e.message || e); }
                        let travErr = '';
                        try { await mod.widgetAction('bump', {}, { target: { plugin: '../evil', kind: 'board-panel' } }); } catch (e) { travErr = String(e.message || e); }
                        return { res, missingErr, travErr };
                    })()""",
                    "awaitPromise": True,
                    "returnByValue": True,
                })
                fp_wa_val = fp_wa["result"]["value"]
                assert fp_wa_val["res"]["ok"] is True, fp_wa_val
                assert fp_wa_val["res"]["door"] == "two-way", fp_wa_val
                assert fp_wa_val["res"]["data"]["state"]["ran"] is True, fp_wa_val
                assert "valid plugin identifier" in fp_wa_val["missingErr"], fp_wa_val
                assert "valid plugin identifier" in fp_wa_val["travErr"], fp_wa_val
                for _ in range(30):
                    r = await call("Runtime.evaluate", {
                        "expression": "document.getElementById('out').textContent",
                        "returnByValue": True,
                    }, session_id=wf_session)
                    last_txt = r["result"].get("value", "")
                    if "k2:cdp" in last_txt:
                        break
                    await asyncio.sleep(0.15)
                else:
                    raise AssertionError(f"widget_frame did not update via widget.store after put; last_txt={last_txt!r}")

                # Verify /widget_frame embeds tokens.css and synchronizes live theme via widget.theme postMessage.
                for target_theme in ("dark", "light"):
                    await call("Runtime.evaluate", {
                        "expression": f"window.IMP.setTheme('{target_theme}')",
                        "returnByValue": True,
                    })
                    wf_theme = None
                    for _ in range(30):
                        r = await call("Runtime.evaluate", {
                            "expression": "({ attr: document.documentElement.getAttribute('data-theme'), hasStyle: !!document.getElementById('imp-tokens-css'), accentFg: getComputedStyle(document.documentElement).getPropertyValue('--accent-fg').trim() })",
                            "returnByValue": True,
                        }, session_id=wf_session)
                        wf_theme = r["result"].get("value")
                        if wf_theme and wf_theme.get("attr") == target_theme and wf_theme.get("hasStyle") and wf_theme.get("accentFg"):
                            break
                        await asyncio.sleep(0.1)
                    else:
                        raise AssertionError(f"widget_frame failed theme sync to {target_theme}: {wf_theme}")
        asyncio.run(run())
    finally:
        p.terminate()
        p.wait(timeout=5)
"#;
        let base_url = format!("http://{}", u.addr);
        if let Some(out) = run_cdp_python_script(py, &[&base_url, tok]).await {
            assert!(
                out.status.success(),
                "Chrome CDP OOP widget check failed:\nstdout={}\nstderr={}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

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

    // GET /api/windows lists standalone local: windows with parsed panes; symlink escape blocked (403).
    let wins = u.req("GET", "/api/windows", None, 200).await;
    let json_win = wins["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["id"] == "local:ops_json")
        .expect("local:ops_json present");
    assert_eq!(json_win["source"], "local");
    assert_eq!(json_win["title"], "JSON Workspace");
    assert_eq!(json_win["panes"].as_array().unwrap().len(), 2);

    // Activate standalone .json window via POST /api/windows/activate and .tmux via POST /api/tmux/layout.
    let act_json = u
        .req("POST", "/api/windows/activate", Some(r#"{"id":"local:ops_json"}"#), 200)
        .await;
    assert_eq!(act_json["state"]["sessions"][0]["windows"][0]["name"], "JSON Workspace");
    assert_eq!(act_json["state"]["floating"].as_array().unwrap().len(), 1);

    let act_tmux = u
        .req("POST", "/api/tmux/layout", Some(r#"{"id":"local:ops_tmux"}"#), 200)
        .await;
    assert_eq!(act_tmux["state"]["sessions"][0]["name"], "local-tmux");

    assert_eq!(
        u.http(
            "POST",
            "/api/windows/activate",
            &[("content-type", "application/json")],
            Some(r#"{"id":"local:escape_win"}"#),
        )
        .await
        .status,
        403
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
