use super::*;
use crate::device_auth::DeviceAuthContext;
use crate::ui_construct::clamp_view_spec_value_read_only;

#[test]
fn confined_file_rejects_traversal_dotfiles_ext_and_symlinks() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("ui");
    std::fs::create_dir_all(root.join("notes")).expect("mkdir");
    std::fs::write(root.join("notes/brief.md"), "# Hello\n").expect("write md");
    std::fs::write(root.join("notes/secret.txt"), "nope").expect("write txt");
    std::fs::write(tmp.path().join("outside.md"), "escaped").expect("write outside");
    let (txt, ext) = read_confined_ui_file(Some(&root), "notes/brief.md", &["md"], 1024)
        .unwrap_or_else(|e| panic!("expected ok, got {}: {}", e.0, e.1));
    assert_eq!(txt, "# Hello\n");
    assert_eq!(ext, "md");

    for bad in ["../outside.md", "/etc/passwd", "notes\\brief.md", ".trash/a.md", "notes/.hid.md", "notes/secret.txt", "c:a.md"] {
        let err = read_confined_ui_file(Some(&root), bad, &["md"], 1024).expect_err(bad);
        assert_eq!(err.0, StatusCode::FORBIDDEN, "{bad}: {}", err.1);
    }
    let big = read_confined_ui_file(Some(&root), "notes/brief.md", &["md"], 4).expect_err("cap");
    assert_eq!(big.0, StatusCode::BAD_REQUEST);

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(tmp.path().join("outside.md"), root.join("notes/link.md")).expect("symlink");
        let err = read_confined_ui_file(Some(&root), "notes/link.md", &["md"], 1024).expect_err("symlink");
        assert_eq!(err.0, StatusCode::FORBIDDEN);
    }
}

#[test]
fn compile_render_enforces_taint_and_is_side_effect_free() {
    let store = Store::from_backend(Arc::new(impromptu_store::MemoryBackend::new()));
    let before = store.head_seq().expect("seq");
    let spec = json!({
        "v": 1,
        "title": "Pulse",
        "capabilities": ["store.read:node:task", "store.write:node:task"],
        "sources": { "items": { "read": { "Nodes": { "tags": ["task"], "limit": 50 } } } },
        "actions": {
            "save": {
                "label": "Save",
                "door": "two_way",
                "capability": "store.write:node:task",
                "target": "store.node.patch"
            }
        },
        "atoms": [
            { "kind": "metric_chip", "source": "items", "label": "Tasks", "agg": "count", "unit": "tasks", "explain": "Count", "empty_label": "0" }
        ]
    });
    let out = compile_render_payload(&store, RenderInput {
        doc_id: "pulse".into(),
        paradigm: "imp.view@1".into(),
        spec,
        spec_sha256: "abc".into(),
        version: 1,
        class_tainted: true,
        read_only: false,
        frozen: false,
        mode: MountMode::Widget,
        ui_dir: None,
    })
    .unwrap_or_else(|e| panic!("compile failed {}: {}", e.0, e.1));
    assert_eq!(out["tainted"], json!(true));
    assert_eq!(out.pointer("/ui_document/capabilities/tainted"), Some(&json!(true)));
    assert_eq!(store.head_seq().expect("seq"), before);

    let frame_err = compile_render_payload(&store, RenderInput {
        doc_id: "f".into(),
        paradigm: "imp.frame@1".into(),
        spec: json!({ "title": "F", "module_ts": "console.log(1);" }),
        spec_sha256: "def".into(),
        version: 1,
        class_tainted: true,
        read_only: false,
        frozen: false,
        mode: MountMode::Widget,
        ui_dir: None,
    })
    .expect_err("tainted frame must fail closed");
    assert_eq!(frame_err.0, StatusCode::FORBIDDEN);
    assert!(frame_err.1.contains("E_TAINT_BLOCKED"));
}

#[test]
fn caller_gate_and_private_headers() {
    let mut h = HeaderMap::new();
    h.insert("x-impromptu-principal", HeaderValue::from_static("human:alice"));
    let ro_dev = AuthContext::Device(DeviceAuthContext {
        device_id: "d1".into(),
        principal: "human:alice".into(),
        scopes: vec![DeviceScope::ReadOnly],
        via: crate::auth::AuthTransport::Bearer,
        expires_at_ms: i64::MAX,
        store_revocation_gen: 0,
        device_revocation_gen: 0,
        session_hash: None,
        cancel: tokio_util::sync::CancellationToken::new(),
        session_cancel: None,
    });
    let ro = resolve_views_caller_with_cfg(None, &h, Some(&ro_dev), false)
        .unwrap_or_else(|e| panic!("ro read failed: {}", e.1));
    assert!(ro.read_only);
    assert_eq!(ro.caller.principal, "human:alice");
    assert_eq!(resolve_views_caller_with_cfg(None, &h, Some(&ro_dev), true).err().unwrap().0, StatusCode::FORBIDDEN);
    assert_eq!(resolve_ui_construct_caller(None, &h, Some(&ro_dev)).err().unwrap().0, StatusCode::FORBIDDEN);

    let mut spoof = HeaderMap::new();
    spoof.insert("x-impromptu-principal", HeaderValue::from_static("human:bob"));
    assert_eq!(resolve_views_caller_with_cfg(None, &spoof, Some(&ro_dev), false).err().unwrap().0, StatusCode::FORBIDDEN);

    let mut ah = HeaderMap::new();
    ah.insert("x-impromptu-principal", HeaderValue::from_static("agent:bot"));
    assert_eq!(resolve_views_caller_with_cfg(None, &ah, None, true).err().unwrap().0, StatusCode::FORBIDDEN);

    let resp = disabled_resp();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "private, no-store");
    assert_eq!(resp.headers().get(header::VARY).unwrap(), "Cookie, Authorization");

    let mut doc_spec = json!({
        "schemaVersion": 1,
        "id": "d1",
        "capabilities": { "capabilities": ["ui.read", "state.write:task", "plugin.action:svc.k"], "writes": ["task"] },
        "commands": [
            { "id": "ok_r", "title": "R", "description": "R", "door": "read", "capabilities": ["ui.read"], "op": { "set": { "scope": "form", "key": "x", "value": "1" } } },
            { "id": "bad_w", "title": "W", "description": "W", "door": "two-way", "capabilities": ["state.write:task"], "op": { "commit": [] } },
            { "id": "bad_c", "title": "C", "description": "C", "door": "read", "capabilities": ["plugin.action:svc.k"], "op": { "call": { "method": "svc.k.ping" } } }
        ],
        "root": {
            "id": "root",
            "tag": "imp-stack",
            "on": { "imp-action": { "command": "bad_w" }, "imp-change": { "command": "ok_r" } },
            "children": [{ "id": "b", "tag": "imp-button", "on": { "imp-action": { "command": "bad_c" } } }]
        }
    });
    let mut parsed: UiDocument = serde_json::from_value(doc_spec.take()).expect("doc");
    clamp_doc_read_only(&mut parsed);
    assert_eq!(parsed.commands.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), vec!["ok_r"]);
    assert_eq!(parsed.capabilities.as_ref().and_then(|c| c.tainted), Some(true));
    if let UiRoot::Node(r) = &parsed.root {
        assert_eq!(r.on.keys().map(String::as_str).collect::<Vec<_>>(), vec!["imp-change"]);
        assert!(r.children.as_ref().unwrap()[0].on.is_empty());
    } else {
        panic!("expected inline root");
    }

    assert_eq!(map_rpc_err("rpc error -32603: E_OFFLINE_ONE_WAY".into(), true).0, StatusCode::FORBIDDEN);
    assert_eq!(map_rpc_err("rpc error -32603: E_PLAN_STALE".into(), true).0, StatusCode::CONFLICT);
    assert_eq!(map_rpc_err("rpc error -32603: E_CONFIRM_REQUIRED".into(), true).0, StatusCode::BAD_REQUEST);
    assert_eq!(map_rpc_err("rpc error -32006: E_VIEW_CLASS_IN_USE".into(), false).0, StatusCode::CONFLICT);
    assert_eq!(map_rpc_err("rpc error -32603: page_slug 'v_x' is already claimed by live view_instance 'vi_1'".into(), true).0, StatusCode::CONFLICT);
    assert_eq!(map_rpc_err("rpc error -32603: view_class 'vc_x' is 'trashed' (restore before saving new revisions)".into(), true).0, StatusCode::CONFLICT);
    assert_eq!(map_rpc_err("rpc error -32603: unsupported_surface: surface 'page'".into(), true).0, StatusCode::BAD_REQUEST);
}

#[test]
fn promoted_pages_isolation_stamp_and_graduation_clamping() {
    use impromptu_store::{MemoryBackend, NodePutReq};
    let tmp = tempfile::tempdir().unwrap();
    let mu_cfg = tmp.path().join("mu.toml");
    std::fs::write(
        &mu_cfg,
        "[plugins.rbac]\nenabled = true\n[plugins.rbac.tenancy]\nmode = \"multi_user\"\nowners = [\"human:owner\"]\n[plugins.rbac.tenancy.members]\n\"human:alice\" = \"member\"\n\"human:bob\" = \"member\"\n",
    )
    .unwrap();

    // Single-user viewer principal matches write caller (`human:owner`) even with custom `human_user`.
    let mut su_srv = crate::ServerConfig::new(tmp.path().join("s.db"));
    su_srv.human_user = Some("tester".into());
    assert_eq!(resolve_views_viewer_principal(&su_srv, &HeaderMap::new(), None), "human:owner");

    // Multi-user rejects anonymous/generic callers and blocks device spoofing of non-human principals.
    let mut mu_srv = crate::ServerConfig::new(tmp.path().join("s.db"));
    mu_srv.config_path = Some(mu_cfg.clone());
    assert_eq!(resolve_views_viewer_principal(&mu_srv, &HeaderMap::new(), None), "");
    assert_eq!(resolve_views_caller_with_cfg(Some(&mu_cfg), &HeaderMap::new(), None, false).err().unwrap().0, StatusCode::FORBIDDEN);
    let mut gen_h = HeaderMap::new();
    gen_h.insert("x-impromptu-principal", HeaderValue::from_static("human"));
    assert_eq!(resolve_ui_construct_caller(Some(&mu_cfg), &gen_h, None).err().unwrap().0, StatusCode::FORBIDDEN);
    let alice_dev = AuthContext::Device(DeviceAuthContext {
        device_id: "da".into(),
        principal: "human:alice".into(),
        scopes: vec![DeviceScope::ReadOnly],
        via: crate::auth::AuthTransport::Bearer,
        expires_at_ms: i64::MAX,
        store_revocation_gen: 0,
        device_revocation_gen: 0,
        session_hash: None,
        cancel: tokio_util::sync::CancellationToken::new(),
        session_cancel: None,
    });
    assert_eq!(resolve_views_viewer_principal(&mu_srv, &HeaderMap::new(), Some(&alice_dev)), "human:alice");
    let mut bot_h = HeaderMap::new();
    bot_h.insert("x-impromptu-principal", HeaderValue::from_static("agent:bot"));
    assert_eq!(resolve_views_caller_with_cfg(Some(&mu_cfg), &bot_h, Some(&alice_dev), false).err().unwrap().0, StatusCode::FORBIDDEN);

    // Seed classes + promoted instances and verify visibility + stamp invalidation.
    let store = Store::from_backend(Arc::new(MemoryBackend::new()));
    let put = |actor: &str, id: &str, tags: &[&str], body: Value| {
        store.node_put(&Caller::new(actor), NodePutReq {
            id: Some(id.into()),
            tags: tags.iter().map(|s| (*s).into()).collect(),
            body,
            expected_version: None,
        }).unwrap();
    };
    let s0 = read_promoted_view_pages_stamp(&store);
    put("human:alice", "vc_ops", &["view_class"], json!({ "title": "Ops", "description": "Ops view", "icon": "bar_chart", "lifecycle": "active" }));
    put("human:alice", "vc_dead", &["view_class"], json!({ "title": "Dead", "lifecycle": "trashed" }));
    let ptags = &["view_instance", "view:surface:page", "status:active"];
    put("human:alice", "vi_a", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_alice", "page_nav": "primary", "order": 1 } }));
    put("human:bob", "vi_b", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_bob", "page_nav": "none", "order": 2 } }));
    put("human:bob", "vi_sh", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "workspace_scope": "shared", "page_slug": "v_shared", "page_nav": "none", "order": 3 } }));
    put("agent:bot", "vi_ag", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_agent", "page_nav": "none", "order": 4 } }));
    put("human:alice", "vi_det", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "detached_snapshot": { "badge": "frozen" }, "placement": { "page_slug": "v_det" } }));
    put("human:alice", "vi_dead", ptags, json!({ "class_id": "vc_dead", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_dead" } }));
    put("human:alice", "vi_bad", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_settings" } }));
    let s1 = read_promoted_view_pages_stamp(&store);
    assert_ne!(s0, s1);

    let ids = |cp: Option<&Path>, who: &str| -> Vec<String> {
        collect_promoted_view_pages(&store, cp, who).into_iter().map(|p| p.id).collect()
    };
    assert_eq!(ids(None, "human:alice"), vec!["v_alice", "v_shared", "v_agent"]);
    assert_eq!(ids(Some(&mu_cfg), "human:alice"), vec!["v_alice", "v_shared"]);
    assert_eq!(ids(Some(&mu_cfg), "human:bob"), vec!["v_bob", "v_shared"]);
    assert!(ids(Some(&mu_cfg), "").is_empty());

    // Trashing backing class flips stamp and immediately drops all its promoted pages.
    put("human:alice", "vc_ops", &["view_class"], json!({ "title": "Ops", "lifecycle": "trashed" }));
    assert_ne!(s1, read_promoted_view_pages_stamp(&store));
    assert!(ids(None, "human:alice").is_empty());

    // Tainted/read-only clamping strips wildcards, write caps, and mutating actions, keeping >= 1 atom.
    let raw = json!({
        "v": 1, "id": "t1", "title": "T",
        "capabilities": ["store.read:nodes", "store.read:*", "store.write:task"],
        "sources": { "s": { "store_id": "aux", "read": { "Nodes": { "tags": [], "any_tags": ["task"], "limit": 10 } } } },
        "actions": { "w": { "label": "W", "door": "two_way", "capability": "store.write:task", "target": "store.commit" } },
        "atoms": [{ "kind": "button", "id": "b1", "label": "W", "action_id": "w" }]
    });
    let clamped = clamp_view_spec_value_read_only(&raw, true);
    assert_eq!(clamped["tainted"], json!(true));
    assert_eq!(clamped["capabilities"], json!(["store.read:nodes"]));
    assert_eq!(clamped["actions"], json!({}));
    assert_eq!(clamped["atoms"][0]["kind"], json!("text"));
    let (caps, own, _) = infer_graduation_metadata(&clamped, true);
    assert_eq!(caps["tainted"], json!(true));
    assert!(caps.get("reads").is_none());
    assert!(caps.get("writes").is_none());
    assert!(caps["capabilities"].as_array().unwrap().contains(&json!("state.read:task")));
    assert_eq!(own["shared_reads"], json!([{ "kind": "nodes", "tags": ["task"], "store_id": "aux" }]));
}

fn cfg_parses(boot_id: &str) -> u64 {
    VIEWS_CFG_PARSES
        .get()
        .and_then(|m| lock_or_recover(m).get(boot_id).copied())
        .unwrap_or(0)
}

fn write_views_manifest(dir: &Path, cmd: &str, extra: &str) -> PathBuf {
    std::fs::create_dir_all(dir).expect("mkdir views");
    let mp = dir.join("plugin.toml");
    let body = format!("name = \"views\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = {cmd}\n{extra}");
    std::fs::write(&mp, body).expect("write plugin.toml");
    mp
}

fn make_views_record(path: &Path, enabled: bool) -> PluginRecord {
    PluginRecord {
        name: VIEWS_PLUGIN.into(), path: path.display().to_string(), enabled, removed: false,
        source: "config".into(), plugin_version: Some("0.1.0".into()),
        description: String::new(), capabilities: json!([]), widgets_count: 0,
        layouts_count: 0, tools_count: 0, skills_count: 0, manifest_error: None,
    }
}

fn put_node(store: &Store, id: &str, tags: &[&str], body: Value) {
    let caller = impromptu_store::human_caller();
    let op = impromptu_store::CommitOp::PutNode {
        id: Some(id.into()), tags: tags.iter().map(|t| (*t).to_string()).collect(),
        owner: caller.principal.clone(), body,
    };
    store.commit_as(&caller, &[], &[op]).expect("put node");
}

#[test]
fn views_config_and_list_cache_isolation_and_invalidation() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let boot_id = format!("vw-cache-test-{}", tmp.path().display());
    let plug_dir = tmp.path().join("plugins/views");
    write_views_manifest(&plug_dir, "[\"impromptu-views\"]", "");
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "[plugins.views]\nenabled = true\n").expect("write cfg");
    let db_path = tmp.path().join("store.db");
    let store = impromptu_store::open_store_path(&db_path).expect("open store");
    let caller = impromptu_store::human_caller();
    let mut scfg = ServerConfig::new(&db_path);
    scfg.config_path = Some(cfg_path.clone());
    scfg.user_config_path = Some(tmp.path().join("no-user.toml"));

    let mk_inp = |st: &Store, path: &Path, cold: bool| ViewsCfgInput {
        boot_id: boot_id.clone(),
        server_cfg: scfg.clone(),
        active_store: st.clone(),
        active_path: path.to_path_buf(),
        target_store: st.clone(),
        target_path: path.to_path_buf(),
        cold,
    };
    let mk_req = |st: &Store, path: &Path, kind: ViewsListKind, viewer: &str, params: &Map<String, Value>, fast_ok: bool| {
        ListPrepReq {
            cfg_inp: mk_inp(st, path, false),
            list_key: ViewsListKey {
                boot_id: boot_id.clone(),
                store_path: path.to_path_buf(),
                store_id: "default".into(),
                kind,
                multi_user: false,
                viewer_scope: viewer.into(),
                principal: format!("human:{viewer}"),
                query: canonical_params_key(params),
            },
            has_class_id: kind == ViewsListKind::Instances && params.contains_key("class_id"),
            empty_ok: is_valid_empty_list_query(kind, params),
            fast_ok,
        }
    };

    // Missing `plugins` table returns Disabled without failing; seed a single `views` row.
    assert!(matches!(
        prepare_views_list_sync(&mk_req(&store, &db_path, ViewsListKind::Classes, "a", &Map::new(), true)),
        Ok(ListPrep::Disabled)
    ));
    let mut rec = make_views_record(&plug_dir, true);
    store.table_put(&caller, &rec, None, false).expect("insert views row");

    // Empty valid query hits fast path; invalid enum / limit / stopped plugin delegates (Miss).
    let empty = Map::new();
    let req_a = mk_req(&store, &db_path, ViewsListKind::Classes, "a", &empty, true);
    match prepare_views_list_sync(&req_a).unwrap_or_else(|e| panic!("{}", e.1)) {
        ListPrep::Hit { payload, .. } => {
            assert_eq!(payload.raw.as_ref(), br#"{"classes":[],"truncated":false}"#);
        }
        _ => panic!("expected empty fast-path hit"),
    }
    let parses_after_open = cfg_parses(&boot_id);
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Hit { .. })));
    assert_eq!(cfg_parses(&boot_id), parses_after_open, "tier-1 must not re-parse config");

    for (kind, bad) in [
        (ViewsListKind::Classes, json!({ "lifecycle": "bogus" })),
        (ViewsListKind::Classes, json!({ "origin": "bogus" })),
        (ViewsListKind::Classes, json!({ "limit": 0 })),
        (ViewsListKind::Classes, json!({ "limit": 501 })),
        (ViewsListKind::Instances, json!({ "surface": "bogus" })),
        (ViewsListKind::Instances, json!({ "lifecycle": "bogus" })),
        (ViewsListKind::Instances, json!({ "class_id": "   " })),
    ] {
        let m = bad.as_object().unwrap();
        assert!(!is_valid_empty_list_query(kind, m), "{bad}");
        assert!(matches!(
            prepare_views_list_sync(&mk_req(&store, &db_path, kind, "a", m, true)),
            Ok(ListPrep::Miss { .. })
        ));
    }
    assert!(!plugin_state_allows_fast_read(Some(PluginRunState::Error)));
    assert!(!plugin_state_allows_fast_read(Some(PluginRunState::Stopped)));
    assert!(matches!(
        prepare_views_list_sync(&mk_req(&store, &db_path, ViewsListKind::Classes, "a", &empty, false)),
        Ok(ListPrep::Miss { .. })
    ));

    // Custom or cmd-overridden OOP plugins bypass the empty fast path and existing list cache
    // (both cold and tier-1 cached config), including user-overlay overrides and spoofed TOML.
    let assert_uncached = |label: &str| {
        let before = cfg_parses(&boot_id);
        for pass in 0..2 {
            match prepare_views_list_sync(&req_a).unwrap_or_else(|e| panic!("{label}: {}", e.1)) {
                ListPrep::Miss { resolved, .. } => assert!(!resolved.cfg.store_backed, "{label} #{pass}"),
                _ => panic!("{label} #{pass}: expected uncached Miss"),
            }
        }
        assert_eq!(cfg_parses(&boot_id), before + 1, "{label}: re-parse once, then tier-1");
    };
    for cmd in ["[\"/bin/sh\", \"plugin.sh\"]", "[\"/tmp/fake/impromptu-views\"]", "[\"true\"]"] {
        write_views_manifest(&plug_dir, cmd, "");
        assert_uncached(cmd);
    }
    write_views_manifest(&plug_dir, "[\"impromptu-views\"]", "");
    std::fs::write(&cfg_path, "[plugins.views]\nenabled = true\ncmd = [\"impromptu-views\"]\nstore_backed = true\n").expect("override cfg");
    assert_uncached("config cmd override");
    std::fs::write(&cfg_path, "[plugins.views]\nenabled = true\n").expect("restore cfg");
    let user_cfg = scfg.user_config_path.clone().unwrap();
    std::fs::write(&user_cfg, "[plugins.views]\ncmd = [\"/bin/sh\", \"ov.sh\"]\n").expect("override user cfg");
    assert_uncached("user overlay cmd override");
    std::fs::remove_file(&user_cfg).expect("remove user cfg");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Hit { .. })));
    let parses_after_open = cfg_parses(&boot_id);

    // Adding a view_class invalidates empty hit; populate cache for viewer "a".
    put_node(&store, "vc_one", &["view_class"], json!({ "slug": "one" }));
    let (uid, sig, tdb, ep) = match prepare_views_list_sync(&req_a).unwrap_or_else(|e| panic!("{}", e.1)) {
        ListPrep::Miss { probe, target_db, pre_epoch, .. } => (probe.store_uid, probe.node_sig, target_db, pre_epoch),
        _ => panic!("expected miss after view_class insert"),
    };
    assert!(sig.is_some());
    let cached = encode_json_payload(&json!({ "classes": [{ "id": "vc_one" }], "truncated": false }))
        .unwrap_or_else(|e| panic!("{}", e.1));
    store_list_cache_entry(
        req_a.list_key.clone(),
        ViewsListEntry { store_uid: uid.clone(), db_stamp: tdb, node_sig: sig, write_epoch: ep, payload: cached.clone(), cached_at: Instant::now() },
    );

    // Unrelated commit keeps tier-2 list hit and skips config re-parse; viewer "b" misses.
    put_node(&store, "agent:hb", &["actor", "agent", "views"], json!({ "beat": 1 }));
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Hit { .. })));
    assert_eq!(cfg_parses(&boot_id), parses_after_open, "tier-2 must not re-parse config");
    assert!(matches!(
        prepare_views_list_sync(&mk_req(&store, &db_path, ViewsListKind::Classes, "b", &empty, true)),
        Ok(ListPrep::Miss { .. })
    ));

    // Pending deletion journal forces Miss (never masks recovery).
    put_node(&store, "vdel_1", &["view_deletion_journal"], json!({ "phase": "journal_written" }));
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Miss { .. })));
    put_node(&store, "vdel_1", &["view_deletion_journal", "status:completed"], json!({ "phase": "completed" }));
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Hit { .. })));

    // Explicit write invalidation clears store entries immediately.
    invalidate_views_list_cache(&db_path);
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Miss { .. })));

    // Silent `plugins` row toggle, config.toml edit, and plugin.toml edit invalidate immediately.
    rec.enabled = false;
    store.table_put(&caller, &rec, None, true).expect("silent disable");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Disabled)));
    rec.enabled = true;
    store.table_put(&caller, &rec, None, true).expect("silent enable");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Miss { .. })));

    std::fs::write(&cfg_path, "[plugins.views]\nenabled = false\n").expect("disable cfg");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Disabled)));
    std::fs::write(&cfg_path, "[plugins.views]\nenabled = true\n").expect("enable cfg");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Miss { .. })));
    let before_manifest = cfg_parses(&boot_id);
    write_views_manifest(&plug_dir, "[\"impromptu-views\"]", "description = \"updated manifest\"\n");
    assert!(matches!(prepare_views_list_sync(&req_a), Ok(ListPrep::Miss { .. })));
    assert_eq!(cfg_parses(&boot_id), before_manifest + 1, "manifest edit must re-parse");

    // ETag/304 isolation across cookie, bearer, principal, and store_id/store_uid.
    let mut ha = HeaderMap::new();
    ha.insert(header::COOKIE, HeaderValue::from_static("sid=alpha"));
    let mut hb = HeaderMap::new();
    hb.insert(header::COOKIE, HeaderValue::from_static("sid=beta"));
    let mut hc = HeaderMap::new();
    hc.insert(header::AUTHORIZATION, HeaderValue::from_static("Bearer tok-c"));
    let sa = compute_viewer_etag_scope(&scfg, &ha, None);
    let sb = compute_viewer_etag_scope(&scfg, &hb, None);
    let sc = compute_viewer_etag_scope(&scfg, &hc, None);
    let r1 = views_etag_response(&Method::GET, &ha, "default", &uid, &sa, cached.clone());
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get(header::CACHE_CONTROL).unwrap(), "private, no-cache");
    let etag = r1.headers().get(header::ETAG).unwrap().clone();
    assert!(etag.to_str().unwrap().starts_with("W/\"views:"));
    for h in [&mut ha, &mut hb, &mut hc] {
        h.insert(header::IF_NONE_MATCH, etag.clone());
    }
    assert_eq!(views_etag_response(&Method::GET, &ha, "default", &uid, &sa, cached.clone()).status(), StatusCode::NOT_MODIFIED);
    assert_eq!(views_etag_response(&Method::GET, &hb, "default", &uid, &sb, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_etag_response(&Method::GET, &hc, "default", &uid, &sc, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_etag_response(&Method::GET, &ha, "other", &uid, &sa, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_etag_response(&Method::GET, &ha, "default", "uid-2", &sa, cached).status(), StatusCode::OK);

    // Fresh SQLite handles (no prior ensure_table on backend): introspected Bool(Int) and
    // Json(Text) decode cleanly for primary and secondary (same_store == false) stores,
    // enabled and disabled, and pre-migration schemas fall back non-DDL.
    let read_raw = |st: &Store| {
        let req = StoreRead::TableGet { table: PluginRecord::SCHEMA.name.into(), pk: SqlVal::Text(VIEWS_PLUGIN.into()) };
        match st.read_snapshot(vec![req]).expect("raw plugins snap").results.into_iter().next() {
            Some(StoreReadResult::TableRow(Some(raw))) => raw,
            _ => panic!("expected persisted views row"),
        }
    };
    let check_introspected = |st: &Store, want_enabled: bool| {
        let raw = read_raw(st);
        assert!(matches!(raw.columns.get("enabled"), Some(SqlVal::Int(_))), "expected introspected Int");
        assert!(matches!(raw.columns.get("capabilities"), Some(SqlVal::Text(_))), "expected introspected Text");
        let dec = decode_plugin_row(&raw).expect("normalize introspected views row");
        assert_eq!((dec.enabled, dec.removed, &dec.capabilities), (want_enabled, false, &json!(["tools"])));
    };
    let mk_fresh_req = |tag: &str, act: (&Store, &Path), tgt: (&Store, &Path), sid: &str, kind: ViewsListKind| {
        let bid = format!("{boot_id}-{tag}");
        let mut r = mk_req(tgt.0, tgt.1, kind, "a", &empty, true);
        (r.cfg_inp.boot_id, r.list_key.boot_id, r.list_key.store_id) = (bid.clone(), bid, sid.into());
        (r.cfg_inp.active_store, r.cfg_inp.active_path) = (act.0.clone(), act.1.to_path_buf());
        r
    };
    rec.capabilities = json!(["tools"]);
    for enabled in [true, false] {
        rec.enabled = enabled;
        store.table_put(&caller, &rec, None, true).expect("update primary");
        let fp = impromptu_store::open_store_path(&db_path).expect("reopen primary");
        let got = prepare_views_list_sync(&mk_fresh_req(&format!("fp-{enabled}"), (&fp, &db_path), (&fp, &db_path), "default", ViewsListKind::Classes))
            .unwrap_or_else(|e| panic!("fresh primary enabled={enabled}: {}: {}", e.0, e.1));
        assert_eq!((matches!(got, ListPrep::Miss { .. }), matches!(got, ListPrep::Disabled)), (enabled, !enabled));
        check_introspected(&fp, enabled);
    }
    rec.enabled = true;
    store.table_put(&caller, &rec, None, true).expect("re-enable primary");
    let fresh_p = impromptu_store::open_store_path(&db_path).expect("reopen primary");
    let sec_path = tmp.path().join("secondary.db");
    let sec_w = impromptu_store::open_store_path(&sec_path).expect("open sec writer");
    for enabled in [true, false] {
        rec.enabled = enabled;
        sec_w.table_put(&caller, &rec, None, true).expect("update secondary");
        let fs = impromptu_store::open_store_path(&sec_path).expect("reopen secondary");
        for kind in [ViewsListKind::Classes, ViewsListKind::Instances] {
            let got = prepare_views_list_sync(&mk_fresh_req(&format!("fs-{enabled}-{kind:?}"), (&fresh_p, &db_path), (&fs, &sec_path), "secondary", kind))
                .unwrap_or_else(|e| panic!("fresh secondary enabled={enabled} {kind:?}: {}: {}", e.0, e.1));
            assert_eq!((matches!(got, ListPrep::Hit { .. }), matches!(got, ListPrep::Disabled)), (enabled, !enabled));
        }
        check_introspected(&fs, enabled);
    }
    let leg_path = tmp.path().join("legacy.db");
    let leg_w = impromptu_store::open_store_path(&leg_path).expect("open legacy writer");
    let mut leg_spec = impromptu_store::TableSpec::from(&PluginRecord::SCHEMA);
    leg_spec.columns.retain(|c| !matches!(c.name.as_str(), "skills_count" | "manifest_error"));
    leg_w.ensure_table_spec(&leg_spec).expect("ensure legacy plugins");
    let mut leg_vals = make_views_record(&plug_dir, true).to_columns().expect("legacy cols");
    leg_vals.retain(|k, _| !matches!(k.as_str(), "skills_count" | "manifest_error"));
    leg_w.commit_as(&caller, &[], &[impromptu_store::CommitOp::TablePut {
        table: PluginRecord::SCHEMA.name.into(), pk: SqlVal::Text(VIEWS_PLUGIN.into()),
        values: leg_vals, actor: caller.principal.clone(), silent: true,
    }]).expect("insert legacy row");
    drop(leg_w);
    let fresh_l = impromptu_store::open_store_path(&leg_path).expect("reopen legacy");
    assert!(decode_plugin_row(&read_raw(&fresh_l)).is_err(), "missing cols trigger fallback");
    let lrow = read_views_snapshot(&fresh_l, true, ViewsListKind::Classes, false)
        .unwrap_or_else(|e| panic!("legacy snapshot: {}: {}", e.0, e.1)).0.expect("legacy row");
    assert!(lrow.enabled && lrow.skills_count == 0 && lrow.manifest_error.is_none());
    let fresh_l2 = impromptu_store::open_store_path(&leg_path).expect("reopen legacy after read");
    assert!(!read_raw(&fresh_l2).columns.contains_key("skills_count"), "fallback must stay non-DDL");
    assert!(matches!(prepare_views_list_sync(&mk_fresh_req("fl", (&fresh_p, &db_path), (&fresh_l, &leg_path), "legacy", ViewsListKind::Classes)), Ok(ListPrep::Hit { .. })));
}
