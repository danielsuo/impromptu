use super::*;
use crate::device_auth::DeviceAuthContext;
use crate::ui_construct::clamp_view_spec_value_read_only;
use crate::view_compiler::UiRoot;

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
        rpc_payloads: BTreeMap::new(),
        param_overrides: BTreeMap::new(),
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
        rpc_payloads: BTreeMap::new(),
        param_overrides: BTreeMap::new(),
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
    for code in ["E_UNSAFE_URL", "E_DISALLOWED_TAG", "E_CYCLE", "E_DANGLING_CHILD", "E_DUPLICATE_ID", "E_PROTO_KEY", "E_INVALID_BINDING"] {
        assert_eq!(map_rpc_err(format!("rpc error -32603: {code}: bad doc"), true).0, StatusCode::BAD_REQUEST, "{code}");
    }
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
    put("human:bob", "vi_sh", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "workbench_scope": "shared", "page_slug": "v_shared", "page_nav": "none", "order": 3 } }));
    put("human:bob", "vi_leg_sh", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "workspace_scope": "shared", "page_slug": "v_leg_shared", "page_nav": "none", "order": 5 } }));
    put("human:bob", "vi_leg_priv", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "workbench_scope": "personal", "workspace_scope": "shared", "page_slug": "v_leg_priv", "page_nav": "none", "order": 6 } }));
    put("human:bob", "vi_leg_bad", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "workbench_scope": 42, "workspace_scope": "shared", "page_slug": "v_leg_bad", "page_nav": "none", "order": 7 } }));
    put("agent:bot", "vi_ag", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_agent", "page_nav": "none", "order": 4 } }));
    put("human:alice", "vi_det", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "detached_snapshot": { "badge": "frozen" }, "placement": { "page_slug": "v_det" } }));
    put("human:alice", "vi_dead", ptags, json!({ "class_id": "vc_dead", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_dead" } }));
    put("human:alice", "vi_bad", ptags, json!({ "class_id": "vc_ops", "lifecycle": "active", "surface": "page", "placement": { "page_slug": "v_settings" } }));
    let s1 = read_promoted_view_pages_stamp(&store);
    assert_ne!(s0, s1);

    let ids = |cp: Option<&Path>, who: &str| -> Vec<String> {
        collect_promoted_view_pages(&store, cp, who).into_iter().map(|p| p.id).collect()
    };
    assert_eq!(ids(None, "human:alice"), vec!["v_alice", "v_shared", "v_agent", "v_leg_shared"]);
    assert_eq!(ids(Some(&mu_cfg), "human:alice"), vec!["v_alice", "v_shared", "v_leg_shared"]);
    assert_eq!(ids(Some(&mu_cfg), "human:bob"), vec!["v_bob", "v_shared", "v_leg_shared", "v_leg_priv", "v_leg_bad"]);
    assert!(ids(Some(&mu_cfg), "").is_empty());

    // Cached projection is fenced by domain_revs.views, VIEWS_WRITE_EPOCH, and mvp_epoch while
    // filtering per viewer with zero cross-principal leakage.
    let cache_db = tmp.path().join("promoted_cache.db");
    let rev_hub = crate::rev_table::DomainRevHub::new();
    let rev_tbl = rev_hub.get_or_register("default", &cache_db);
    let scope0 = PromotedViewsCacheScope {
        store_path: &cache_db,
        store_uid: "uid-promoted-1",
        rev_table: &rev_tbl,
        mvp_epoch: 1,
    };
    let (a0, a0_sig, a0_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice");
    assert!(!a0_hit && a0_sig != 0);
    assert_eq!(a0.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["v_alice", "v_shared", "v_leg_shared"]);
    let (a1, a1_sig, a1_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice");
    assert!(a1_hit && a1_sig == a0_sig && a1.len() == a0.len());
    let (b0, b0_sig, b0_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:bob");
    assert!(b0_hit && b0_sig != a0_sig, "shared candidate snapshot must still isolate viewer sigs");
    assert_eq!(b0.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), vec!["v_bob", "v_shared", "v_leg_shared", "v_leg_priv", "v_leg_bad"]);
    assert_eq!(collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "").1, 0);

    // Trashing backing class flips stamp and immediately drops all its promoted pages.
    put("human:alice", "vc_ops", &["view_class"], json!({ "title": "Ops", "lifecycle": "trashed" }));
    assert_ne!(s1, read_promoted_view_pages_stamp(&store));
    assert!(ids(None, "human:alice").is_empty());
    // Unwrapped store mutation proves cached lookup skips Store until views_rev advances.
    let (a_stale, _, stale_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice");
    assert!(stale_hit && a_stale.len() == 3);
    rev_tbl.bump_core_domains(&[crate::rev_table::CoreDomain::Views]);
    let (a_fresh, a_fresh_sig, fresh_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice");
    assert!(!fresh_hit && a_fresh.is_empty() && a_fresh_sig == 0);
    let (a_empty_hit, empty_sig, empty_hit) = collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice");
    assert!(empty_hit && a_empty_hit.is_empty() && empty_sig == 0);
    // Both invalidate_views_list_cache (VIEWS_WRITE_EPOCH) and mvp_epoch also bust the cache.
    invalidate_views_list_cache(&cache_db);
    assert!(!collect_promoted_view_pages_cached(&store, &scope0, Some(&mu_cfg), "human:alice").2);
    let scope1 = PromotedViewsCacheScope { mvp_epoch: 2, ..scope0 };
    assert!(!collect_promoted_view_pages_cached(&store, &scope1, Some(&mu_cfg), "human:alice").2);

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
        rev_fence: None,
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
                projected_digest: "0".into(),
                query: canonical_params_key(params),
            },
            params: params.clone(),
            projected: pages::ProjectedViewsSnapshot::default(),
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
        ViewsListEntry { store_uid: uid.clone(), db_stamp: *tdb, node_sig: sig, write_epoch: ep, payload: cached.clone(), cached_at: Instant::now() },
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
    let views_resp = |hdrs: &HeaderMap, sid: &str, suid: &str, vscope: &str, body: EncodedPayload| {
        let et = crate::rev_table::format_domain_rev_etag("views", suid, vscope, 1, 0, sid);
        crate::server::build_private_weak_etag_response(&Method::GET, hdrs, et, body.raw, body.gzip)
    };
    let r1 = views_resp(&ha, "default", &uid, &sa, cached.clone());
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get(header::CACHE_CONTROL).unwrap(), "private, no-cache");
    let etag = r1.headers().get(header::ETAG).unwrap().clone();
    assert!(etag.to_str().unwrap().starts_with("W/\"views:"));
    for h in [&mut ha, &mut hb, &mut hc] {
        h.insert(header::IF_NONE_MATCH, etag.clone());
    }
    assert_eq!(views_resp(&ha, "default", &uid, &sa, cached.clone()).status(), StatusCode::NOT_MODIFIED);
    assert_eq!(views_resp(&hb, "default", &uid, &sb, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_resp(&hc, "default", &uid, &sc, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_resp(&ha, "other", &uid, &sa, cached.clone()).status(), StatusCode::OK);
    assert_eq!(views_resp(&ha, "default", "uid-2", &sa, cached).status(), StatusCode::OK);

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

#[test]
fn projected_page_views_merge_is_host_authoritative_and_validates_get_query() {
    let proj_cls = json!({
        "node_version": 1,
        "owner": "plugin:alpha",
        "updated_at_ms": 0,
        "class": {
            "id": "alpha.board",
            "slug": "board",
            "origin": "builtin",
            "plugin": "alpha",
            "paradigm": "imp.module@1",
            "spec": { "v": 1, "page_id": "board" },
            "spec_sha256": "deadbeef",
            "page": { "page_id": "board", "nav": "primary", "nav_order": 20 },
            "lifecycle": "active",
        }
    });
    let proj_inst = json!({
        "node_version": 1,
        "owner": "plugin:alpha",
        "updated_at_ms": 0,
        "instance": {
            "id": "vp_alpha_board",
            "class_id": "alpha.board",
            "surface": "page",
            "placement": { "workbench_id": "default", "page_slug": "board", "page_nav": "primary", "order": 20 },
            "lifecycle": "active",
        }
    });
    let snap = pages::ProjectedViewsSnapshot {
        classes: vec![proj_cls.clone()],
        instances: vec![proj_inst],
        digest: "abc123".into(),
    };
    // Stale/disabled OOP-projected `builtin`/`plugin` records are dropped while user `vc_board`
    // coexists without colliding with `alpha.board`.
    let base_classes = json!({
        "classes": [
            { "owner": "plugin:disabled", "class": { "id": "disabled.old", "slug": "old", "origin": "plugin", "page": { "page_id": "old" } } },
            { "owner": "human:owner", "class": { "id": "vc_board", "slug": "board", "origin": "user", "lifecycle": "active" } },
        ],
        "truncated": false,
    });
    let merged = pages::merge_projected_classes(Some(base_classes), &snap, &Map::new());
    let ids: Vec<&str> = merged["classes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r.pointer("/class/id").and_then(Value::as_str))
        .collect();
    assert_eq!(ids, vec!["alpha.board", "vc_board"]);

    let mut only_user = Map::new();
    only_user.insert("origin".into(), json!("user"));
    assert_eq!(pages::merge_projected_classes(None, &snap, &only_user)["classes"], json!([]));

    let base_insts = json!({
        "instances": [
            { "owner": "plugin:disabled", "instance": { "id": "vp_disabled_old", "class_id": "disabled.old", "surface": "page", "placement": { "order": 1 } } },
            { "owner": "human:owner", "instance": { "id": "vi_user_1", "class_id": "vc_board", "surface": "grid", "placement": { "order": 5 } } },
        ],
        "truncated": false,
    });
    let merged_i = pages::merge_projected_instances(Some(base_insts), &snap, &Map::new());
    let iids: Vec<&str> = merged_i["instances"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r.pointer("/instance/id").and_then(Value::as_str))
        .collect();
    assert_eq!(iids, vec!["vi_user_1", "vp_alpha_board"]);

    let mut only_grid = Map::new();
    only_grid.insert("surface".into(), json!("grid"));
    assert_eq!(pages::merge_projected_instances(None, &snap, &only_grid)["instances"], json!([]));

    let wb_params = build_list_params(
        ViewsListKind::Instances,
        &HashMap::from([("workbench_id".into(), "ops".into()), ("workspace_id".into(), "default".into())]),
    )
    .unwrap_or_else(|e| panic!("build_list_params failed: {}: {}", e.0, e.1));
    assert_eq!(wb_params.get("workbench_id"), Some(&json!("ops")));
    assert!(!wb_params.contains_key("workspace_id"));
    assert_eq!(pages::merge_projected_instances(None, &snap, &wb_params)["instances"], json!([]));
    let mut def_wb = Map::new();
    def_wb.insert("workbench_id".into(), json!("default"));
    assert_eq!(pages::merge_projected_instances(None, &snap, &def_wb)["instances"].as_array().unwrap().len(), 1);

    let ok_get = pages::projected_class_get_response(
        &proj_cls,
        &HashMap::from([("version".into(), "1".into()), ("include_revisions".into(), "true".into())]),
    )
    .unwrap_or_else(|e| panic!("projected get failed: {}: {}", e.0, e.1));
    assert_eq!(ok_get["active_version"], 1);
    assert_eq!(ok_get["mirror_state"], "disabled");
    assert_eq!(pages::projected_class_get_response(&proj_cls, &HashMap::from([("version".into(), "2".into())])).unwrap_err().0, StatusCode::NOT_FOUND);
    assert_eq!(pages::projected_class_get_response(&proj_cls, &HashMap::from([("version".into(), "nope".into())])).unwrap_err().0, StatusCode::BAD_REQUEST);
    assert_eq!(pages::projected_class_get_response(&proj_cls, &HashMap::from([("include_revisions".into(), "maybe".into())])).unwrap_err().0, StatusCode::BAD_REQUEST);
}

#[test]
fn project_enabled_page_views_discovers_prebuilt_specs_widgets_and_dedupes_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("store.db");
    let store = impromptu_store::open_store_path(&db_path).expect("open store");
    let caller = Caller::new("human:owner");
    let ui_dir = tmp.path().join("ui");
    let ext_dir = tmp.path().join("ext_view_only");
    let repo_dir = tmp.path().join("repo/.impromptu/plugins/r3b");
    let cfg_path = tmp.path().join("config.toml");

    let mk_spec = |id: &str, title: &str| {
        serde_json::to_string(&json!({
            "v": 1, "id": id, "title": title, "layout": "stack",
            "capabilities": ["ui.read"],
            "atoms": [{ "kind": "text", "id": "t", "variant": "body", "title": title, "template": title }]
        }))
        .unwrap()
    };
    let outside = tmp.path().join("outside.view.json");
    std::fs::write(&outside, mk_spec("outside", "Outside")).unwrap();

    for sub in ["ui/views", "widgets/.trash", "widgets/exports", "assets"] {
        std::fs::create_dir_all(ext_dir.join(sub)).unwrap();
    }
    std::fs::write(ext_dir.join("ui/views/pulse.view.json"), mk_spec("pulse", "Pulse")).unwrap();
    std::fs::write(ext_dir.join("ui/views/bad.view.json"), "{broken").unwrap();
    std::fs::write(
        ext_dir.join("ui/views/oversized.view.json"),
        mk_spec("oversized", &"a".repeat(crate::surface_verify::MAX_VIEW_SPEC_BYTES + 64)),
    )
    .unwrap();
    std::fs::write(ext_dir.join("widgets/board.view.json"), mk_spec("board", "Board")).unwrap();
    std::fs::write(ext_dir.join("widgets/.trash/t.view.json"), mk_spec("t", "T")).unwrap();
    std::fs::write(ext_dir.join("widgets/exports/e.view.json"), mk_spec("e", "E")).unwrap();
    std::fs::write(ext_dir.join("assets/w.js"), "export const w = 1;\n").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, ext_dir.join("ui/views/sym.view.json")).unwrap();
    std::fs::write(
        ext_dir.join("plugin.toml"),
        "name = \"ext_view_only\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n\
         [capabilities]\nallow = [\"widgets\"]\n\
         [[widgets]]\nkind = \"panel\"\ntitle = \"Panel\"\nmode = \"iframe\"\nentry = \"w.js\"\n\
         [[widgets]]\nkind = \"inline_s\"\ntitle = \"Inline\"\nmode = \"spec\"\n\
         spec = { v = 1, id = \"inline-s\", title = \"Inline S\", layout = \"stack\", capabilities = [\"ui.read\"], atoms = [{ kind = \"text\", id = \"t\", variant = \"body\", title = \"S\", template = \"S\" }] }\n",
    )
    .unwrap();

    std::fs::create_dir_all(repo_dir.join("ui/views")).unwrap();
    std::fs::write(
        repo_dir.join("ui/views/card.view.json"),
        serde_json::to_string(&json!({
            "v": 1, "id": "card", "title": "R3b Card", "layout": "stack",
            "capabilities": ["ui.read", "state.read:*", "state.write:task"],
            "atoms": [{ "kind": "text", "id": "t", "variant": "body", "title": "C", "template": "C" }]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        repo_dir.join("plugin.toml"),
        "name = \"r3b\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"/bin/true\"]\n[capabilities]\nallow = [\"widgets\"]\n",
    )
    .unwrap();

    for sub in ["widgets/.trash", "widgets/exports"] {
        std::fs::create_dir_all(ui_dir.join(sub)).unwrap();
    }
    std::fs::write(ui_dir.join("widgets/free.view.json"), mk_spec("free", "Free")).unwrap();
    std::fs::write(ui_dir.join("widgets/dep.view.json"), mk_spec("dep", "Dep")).unwrap();
    std::fs::write(ui_dir.join("widgets/.trash/gone.view.json"), mk_spec("gone", "Gone")).unwrap();
    std::fs::write(ui_dir.join("widgets/exports/out.view.json"), mk_spec("out", "Out")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, ui_dir.join("widgets/link.view.json")).unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[impromptu_store::CommitOp::PutNode {
                id: Some("vc_dep".into()),
                tags: vec!["view_class".into()],
                owner: caller.principal.clone(),
                body: json!({ "id": "vc_dep", "slug": "dep", "lifecycle": "deprecated" }),
            }],
        )
        .expect("seed deprecated vc_dep");

    std::fs::write(
        &cfg_path,
        format!(
            "[plugins]\npaths = [{:?}, {:?}]\n[plugins.ext_view_only]\ngrant_manifest = true\n[plugins.r3b]\ngrant_manifest = true\n",
            ext_dir.display().to_string(),
            repo_dir.display().to_string(),
        ),
    )
    .unwrap();

    static VIEWS_ASSETS: &[(&str, &[u8])] = &[
        (
            "plugin.toml",
            b"name = \"views\"\nversion = \"0.1.0\"\nrpc_version = 1\ndistribution = \"external-only\"\ncmd = [\"impromptu-views\"]\n\
              [ui]\nentry = \"ui/dist/index.js\"\n\
              [[ui.blocks]]\nkind = \"views.catalog\"\ntitle = \"Views\"\n\
              [[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\ndisplay_modes = [\"pane\"]\nentry = \"ui/dist/index.js\"\n\
              [[ui.blocks]]\nkind = \"views.dashboard\"\ntitle = \"Dash\"\n\
              [[ui.blocks.representations]]\nparadigm = \"imp.module@1\"\nmin_version = 1\nmax_version = 1\noffline = \"snapshot\"\ndisplay_modes = [\"pane\"]\nentry = \"ui/dist/index.js\"\n\
              [[ui.pages]]\nid = \"views\"\ntitle = \"Views\"\ndescription = \"Views\"\nicon = \"eye\"\nnav = \"primary\"\nnav_order = 45\ndefault_priority = 910\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"views.catalog\"\n",
        ),
        ("ui/dist/index.js", b"export {};\n"),
    ];
    let mut scfg = ServerConfig::new(&db_path).with_embedded_plugin_assets([
        crate::EmbeddedPluginAssetPack { plugin: "views", assets: VIEWS_ASSETS },
    ]);
    scfg.config_path = Some(cfg_path);
    let rc = crate::services::UiReadCache::new();
    let ov = crate::asset_pack::UiAssetOverlay::default();
    let snap = pages::project_enabled_page_views(&store, &db_path, &rc, &scfg, &ov, Some(&ui_dir));
    let by_id: BTreeMap<String, &Value> = snap
        .classes
        .iter()
        .filter_map(|r| r.pointer("/class/id").and_then(Value::as_str).map(|s| (s.to_string(), r)))
        .collect();
    for want in [
        "views.views",
        "ext_view_only.pulse",
        "ext_view_only.board",
        "ext_view_only.panel",
        "ext_view_only.inline_s",
        "r3b.card",
        "vc_free",
    ] {
        assert!(by_id.contains_key(want), "missing {want}; got {:?}", by_id.keys().collect::<Vec<_>>());
    }
    for skip in [
        "views.catalog", "views.dashboard",
        "ext_view_only.bad", "ext_view_only.oversized", "ext_view_only.sym",
        "ext_view_only.t", "ext_view_only.e",
        "vc_dep", "vc_gone", "vc_out", "vc_link",
    ] {
        assert!(!by_id.contains_key(skip), "unexpected {skip}");
    }
    assert_eq!(by_id["views.views"].pointer("/class/origin"), Some(&json!("builtin")));
    assert_eq!(by_id["views.views"].pointer("/class/paradigm"), Some(&json!("imp.module@1")));
    assert_eq!(by_id["r3b.card"].pointer("/class/tainted"), Some(&json!(true)));
    assert_eq!(by_id["r3b.card"].pointer("/class/capabilities/capabilities"), Some(&json!(["ui.read"])));
    assert_eq!(by_id["r3b.card"].pointer("/class/spec/capabilities"), Some(&json!(["ui.read"])));
    assert_eq!(by_id["ext_view_only.panel"].pointer("/class/spec/entry"), Some(&json!("assets/w.js")));
    let frame_src = pages::read_projected_plugin_frame_asset(
        &store, &db_path, &rc, &scfg, &ov, "ext_view_only", "assets/w.js",
    );
    assert_eq!(frame_src.as_deref(), Some("export const w = 1;\n"));
    let free_get = pages::projected_class_get_response(by_id["vc_free"], &HashMap::new())
        .unwrap_or_else(|e| panic!("vc_free get failed: {}: {}", e.0, e.1));
    assert_eq!(free_get["mirror_state"], "in_sync");
    // Host-authoritative merge drops stale `local:widgets` and lets Store `vc_free` supersede disk.
    let merged = pages::merge_projected_classes(
        Some(json!({
            "classes": [
                { "owner": "local:widgets", "class": { "id": "vc_stale", "slug": "stale", "origin": "user", "lifecycle": "active" } },
                { "owner": "human:owner", "class": { "id": "vc_free", "slug": "free", "origin": "user", "lifecycle": "active" } },
            ],
            "truncated": false
        })),
        &snap,
        &Map::new(),
    );
    let m_arr = merged["classes"].as_array().unwrap();
    assert!(!m_arr.iter().any(|r| r.pointer("/class/id") == Some(&json!("vc_stale"))));
    let m_free = m_arr.iter().find(|r| r.pointer("/class/id") == Some(&json!("vc_free"))).unwrap();
    assert_eq!(m_free["owner"], "human:owner");
    // Digest invalidates when a view file is added.
    std::fs::write(ui_dir.join("widgets/second.view.json"), mk_spec("second", "Second")).unwrap();
    let snap2 = pages::project_enabled_page_views(&store, &db_path, &rc, &scfg, &ov, Some(&ui_dir));
    assert_ne!(snap.digest, snap2.digest);
    assert!(snap2.find_class("vc_second").is_some());
}

#[test]
fn manifest_ui_views_compiles_multi_source_containers_and_clamps_taint() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("store.db");
    let store = impromptu_store::open_store_path(&db_path).expect("open store");
    let spec = json!({
        "v": 1,
        "id": "ops",
        "title": "Ops",
        "layout": "split",
        "params": {
            "tab": { "type": "string", "default": "triage", "url": true },
            "scope": { "type": "string", "default": "", "url": true }
        },
        "capabilities": [
            "ui.read",
            "ui.select",
            "state.read:flywheel",
            "plugin.action:flywheel.control.pause_dispatch",
            "plugin.action:flywheel.control.reset_breaker"
        ],
        "sources": {
            "verdict": {
                "capability": "state.read:flywheel",
                "rpc": { "endpoint": "/api/flywheel/dashboard", "rows_path": "verdict", "limit": 1 }
            },
            "attention": {
                "capability": "state.read:flywheel",
                "rpc": { "endpoint": "/api/flywheel/dashboard", "rows_path": "attention_items", "limit": 2 },
                "where": [{ "path": "$row.title", "op": "contains", "value": "$params.scope" }]
            }
        },
        "actions": {
            "pause": {
                "label": "Pause",
                "door": "two_way",
                "capability": "plugin.action:flywheel.control.pause_dispatch",
                "target": "rpc:flywheel:control:pause_dispatch"
            },
            "reset": {
                "label": "Reset",
                "door": "one_way",
                "capability": "plugin.action:flywheel.control.reset_breaker",
                "target": "rpc:flywheel:control:reset_breaker",
                "confirm": {
                    "title": "Reset?",
                    "summary": "Clear breaker.",
                    "blast_radius": "Active store.",
                    "confirm_label": "Reset",
                    "tone": "danger"
                }
            }
        },
        "atoms": [
            { "kind": "text", "id": "banner", "region": "main", "variant": "banner", "source": "verdict", "value_path": "$row.headline", "template": "Idle" },
            { "kind": "section", "id": "kpis", "region": "main", "title": "Overview", "layout": "grid", "atoms": [
                { "kind": "metric_chip", "id": "k1", "label": "Needs you", "source": "verdict", "agg": "sum", "value_path": "$row.needs_you_count", "unit": "items", "explain": "Open", "empty_label": "—" }
            ] },
            { "kind": "tabs", "id": "bands", "region": "main", "param": "tab", "default_tab": "triage", "tabs": [
                { "id": "triage", "label": "Triage", "atoms": [
                    { "kind": "table", "id": "tbl", "source": "attention", "row_key": "$row.subject", "select_as": "selected", "empty_label": "None", "columns": [
                        { "key": "title", "label": "Item", "path": "$row.title" }
                    ] }
                ] },
                { "id": "ops", "label": "Ops", "atoms": [
                    { "kind": "action_bar", "id": "bar", "label": "Controls", "items": [
                        { "action_id": "pause", "variant": "primary" },
                        { "action_id": "reset", "variant": "danger" }
                    ] }
                ] }
            ] },
            { "kind": "kv", "id": "detail", "region": "detail", "bind": "$selected", "title": "Detail", "fields": [
                { "label": "Title", "path": "$selected.title", "empty_label": "—" }
            ] }
        ]
    });
    let rpc_payloads = BTreeMap::from([
        ("verdict".into(), json!({ "verdict": { "headline": "1 item needs you", "needs_you_count": 1 } })),
        ("attention".into(), json!({ "attention_items": [
            { "subject": "a", "title": "Alpha bug" },
            { "subject": "b", "title": "Beta bug" },
            { "subject": "c", "title": "Alpha two" },
            { "subject": "d", "title": "Alpha three" }
        ] })),
    ]);
    let overrides = render::parse_render_param_overrides(
        Some(r#"{"scope":"alpha","tab":"ops","__proto__":"x","unknown":"y"}"#),
        &spec,
    )
    .unwrap_or_else(|e| panic!("{}", e.1));
    assert_eq!(overrides.len(), 2);
    let out = compile_render_payload(&store, RenderInput {
        doc_id: "ops".into(),
        paradigm: "imp.view@1".into(),
        spec: spec.clone(),
        spec_sha256: "0".repeat(64),
        version: 1,
        class_tainted: false,
        read_only: false,
        frozen: false,
        mode: MountMode::Widget,
        ui_dir: None,
        rpc_payloads: rpc_payloads.clone(),
        param_overrides: overrides,
    })
    .unwrap_or_else(|e| panic!("{}", e.1));
    let rows = out.pointer("/ui_document/form/src_attention/default").and_then(Value::as_array).unwrap();
    assert_eq!(rows.len(), 2, "filtered + capped by rpc.limit=2: {rows:?}");
    let cmds = out.pointer("/ui_document/commands").and_then(Value::as_array).unwrap();
    assert_eq!(cmds.len(), 2);
    assert!(
        cmds.iter().any(|c| c["id"] == "act.reset" && c["door"] == "one-way" && c["confirm"]["title"] == "Reset?"),
        "expected act.reset one-way command with confirm: {cmds:?}"
    );
    let doc_txt = out["ui_document"].to_string();
    assert!(!doc_txt.contains("\"imp-confirm-gate\""), "never emit raw imp-confirm-gate");
    assert!(doc_txt.contains("\"imp-tabs\"") && doc_txt.contains("\"imp-section\"") && doc_txt.contains("\"action-bar\""));

    let tainted = compile_render_payload(&store, RenderInput {
        doc_id: "ops".into(),
        paradigm: "imp.view@1".into(),
        spec,
        spec_sha256: "0".repeat(64),
        version: 1,
        class_tainted: true,
        read_only: false,
        frozen: false,
        mode: MountMode::Widget,
        ui_dir: None,
        rpc_payloads,
        param_overrides: BTreeMap::new(),
    })
    .unwrap_or_else(|e| panic!("{}", e.1));
    assert_eq!(tainted["tainted"], json!(true));
    assert!(tainted.pointer("/ui_document/commands").and_then(Value::as_array).is_none_or(Vec::is_empty));
    assert_eq!(
        tainted.pointer("/ui_document/capabilities/capabilities"),
        Some(&json!(["state.read:flywheel", "ui.read"]))
    );

    assert!(render::reject_duplicate_save_keys(br#"{"spec":{"sources":{"a":{},"a":{}}}}"#).is_err());

    // Embedded `[[ui.views]]` upgrades page to `origin = "plugin"` + `imp.view@1` and omits when disabled.
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(&cfg_path, "").unwrap();
    static DEMO_ASSETS: &[(&str, &[u8])] = &[
        ("plugin.toml", b"name = \"demo\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-demo\"]\n[ui]\nentry = \"ui/dist/index.js\"\n[[ui.pages]]\nid = \"demo\"\ntitle = \"Demo\"\ndescription = \"Demo\"\nicon = \"box\"\nnav = \"primary\"\nnav_order = 60\ndefault_priority = 60\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"demo.main\"\nparams = [\"window\"]\n[[ui.views]]\nid = \"demo\"\npage = \"demo\"\nparadigm = \"imp.view@1\"\nspec_ref = \"ui/views/demo.view.json\"\n"),
        ("ui/dist/index.js", b"export {};\n"),
        ("ui/views/demo.view.json", br#"{"v":1,"id":"demo","title":"Demo","capabilities":["ui.read"],"atoms":[{"kind":"text","variant":"body","template":"Hello"}]}"#),
    ];
    let mut scfg = ServerConfig::new(&db_path).with_embedded_plugin_assets([
        crate::EmbeddedPluginAssetPack { plugin: "demo", assets: DEMO_ASSETS },
    ]);
    scfg.config_path = Some(cfg_path.clone());
    let rc = crate::services::UiReadCache::new();
    let ov = crate::asset_pack::UiAssetOverlay::default();
    let p_snap = pages::project_enabled_page_views(&store, &db_path, &rc, &scfg, &ov, None);
    let demo = p_snap.find_class("demo.demo").expect("demo.demo projected");
    assert_eq!(demo.pointer("/class/origin"), Some(&json!("plugin")));
    assert_eq!(demo.pointer("/class/paradigm"), Some(&json!("imp.view@1")));
    assert_eq!(demo.pointer("/class/page/page_id"), Some(&json!("demo")));
    assert!(demo.pointer("/class/params_schema/window").is_some());
    assert!(p_snap.find_class("demo.demo_view").is_none());
    std::fs::write(&cfg_path, "[plugins.demo]\nenabled = false\n").unwrap();
    rc.invalidate_mvp_plugins();
    let p_off = pages::project_enabled_page_views(&store, &db_path, &rc, &scfg, &ov, None);
    assert!(p_off.find_class("demo.demo").is_none());
}

#[tokio::test]
async fn views_rpc_multistore_render_and_triage_action_guards() {
    use agent_test_common::http::raw_http;

    let tmp = tempfile::tempdir().expect("tempdir");
    let p_dir = tmp.path().join("primary");
    let s_dir = tmp.path().join("secondary");
    let views_dir = tmp.path().join("plugins/views");
    std::fs::create_dir_all(&p_dir).unwrap();
    std::fs::create_dir_all(&s_dir).unwrap();
    write_views_manifest(&views_dir, "[\"impromptu-views\"]", "scope = \"store\"\n");
    let p_db = p_dir.join("store.db");
    let s_db = s_dir.join("store.db");
    let cfg_path = tmp.path().join("config.toml");
    let user_cfg_path = tmp.path().join("user.toml");
    std::fs::write(
        &cfg_path,
        r#"
[plugins.views]
enabled = true

[plugins.flywheel]
enabled = true

[[plugins.flywheel.executors]]
id = "impromptu"
kind = "impromptu"

[[plugins.flywheel.executors]]
id = "ExternalRunner"
kind = "external"

[[plugins.flywheel.sources]]
id = "ext_src"
kind = "external"
executor = "ExternalRunner"
"#,
    )
    .unwrap();
    std::fs::write(
        &user_cfg_path,
        r#"
[[plugins.flywheel.executors]]
id = "OverlayExt"
kind = "external"
"#,
    )
    .unwrap();

    let now = impromptu_store::epoch_now_ms();
    let seed_b = |st: &Store, id: &str, rev: &str, src: &str, state: &str, exec: Option<&str>, exec_id: Option<&str>| {
        let ts = if state == "accepted" {
            json!({ "state": "accepted", "accepted_by": "human:owner", "accepted_at": now, "accepted_revision": rev })
        } else {
            json!({ "state": "pending" })
        };
        let mut body = json!({
            "binding_id": id,
            "source_name": src,
            "source_item_id": id,
            "dedup_key": format!("{src}:{id}"),
            "item_kind": "issue",
            "author": "reporter",
            "trusted_author": false,
            "title": format!("Item {id}"),
            "body": "Details",
            "priority": 1,
            "revision_fingerprint": rev,
            "triage_state": ts,
            "execution_phase": if state == "accepted" { "queued" } else { "awaiting_triage" },
            "progress_comment_key": format!("k:{id}"),
            "metadata": {},
            "created_at_ms": now,
            "updated_at_ms": now,
        });
        if let Some(e) = exec { body["executor_name"] = json!(e); }
        if let Some(eid) = exec_id { body["execution_id"] = json!(eid); }
        let t_tag = format!("triage:{state}");
        let s_tag = format!("source:{src}");
        put_node(st, id, &["flywheel_binding", &t_tag, &s_tag], body);
    };

    let caller = impromptu_store::human_caller();
    let primary = impromptu_store::open_store_path(&p_db).unwrap();
    let secondary = impromptu_store::open_store_path(&s_db).unwrap();
    primary.table_put(&caller, &make_views_record(&views_dir, true), None, false).unwrap();
    secondary.table_put(&caller, &make_views_record(&views_dir, true), None, false).unwrap();
    seed_b(&primary, "flywheel_binding:p-local", "fp-p-local", "health:arch", "pending", Some("impromptu"), None);
    seed_b(&primary, "flywheel_binding:p-fixing", "fp-p-fix", "health:arch", "accepted", Some("impromptu"), Some("task-p1"));
    seed_b(&secondary, "flywheel_binding:s-local", "fp-s-local", "health:arch", "pending", Some("impromptu"), None);
    seed_b(&secondary, "flywheel_binding:s-ext-pending", "fp-s-ext-p", "health:arch", "pending", Some("ExternalRunner"), None);
    seed_b(&secondary, "flywheel_binding:s-ext-active", "fp-s-ext-a", "health:arch", "accepted", Some("ExternalRunner"), Some("ext-99"));
    seed_b(&secondary, "flywheel_binding:s-src-ext", "fp-s-src", "ext_src", "pending", None, None);
    drop((primary, secondary));

    static FW_ASSETS: &[(&str, &[u8])] = &[
        ("plugin.toml", b"name = \"flywheel\"\nversion = \"0.1.0\"\nrpc_version = 1\ncmd = [\"impromptu-flywheel\"]\n[ui]\nentry = \"ui/dist/index.js\"\n[[ui.pages]]\nid = \"flywheel\"\ntitle = \"Flywheel\"\ndescription = \"FW\"\nicon = \"pinwheel\"\nnav = \"primary\"\nnav_order = 50\ndefault_priority = 50\nmode = \"module\"\nlayout = \"pane\"\nwidget = \"flywheel.main\"\n[[ui.views]]\nid = \"flywheel\"\npage = \"flywheel\"\nparadigm = \"imp.view@1\"\nspec_ref = \"ui/views/flywheel.view.json\"\n"),
        ("ui/dist/index.js", b"export {};\n"),
        ("ui/views/flywheel.view.json", br#"{"v":1,"id":"flywheel","title":"Flywheel","layout":"split","capabilities":["ui.read","ui.select","state.read:flywheel","plugin.action:flywheel.triage.accept","plugin.action:flywheel.triage.defer","plugin.action:flywheel.triage.reject","plugin.action:flywheel.triage.reopen"],"sources":{"attention":{"capability":"state.read:flywheel","rpc":{"endpoint":"/api/flywheel/dashboard","rows_path":"attention_items","limit":50}},"auto_fixing":{"capability":"state.read:flywheel","rpc":{"endpoint":"/api/flywheel/dashboard","rows_path":"auto_fixing","limit":50}}},"actions":{"triage_accept":{"label":"Accept","door":"two_way","capability":"plugin.action:flywheel.triage.accept","target":"rpc:flywheel:triage:accept","args":{"binding_id":"$selected.binding_id","expected_revision":"$selected.expected_revision"}},"triage_reject":{"label":"Dismiss","door":"two_way","capability":"plugin.action:flywheel.triage.reject","target":"rpc:flywheel:triage:reject","args":{"binding_id":"$selected.binding_id","expected_revision":"$selected.expected_revision"}}},"atoms":[{"kind":"list","id":"triage_list","region":"main","source":"attention","row_key":"$row.subject","primary":"$row.title","select_as":"selected","empty_label":"None"},{"kind":"list","id":"fix_list","region":"main","source":"auto_fixing","row_key":"$row.subject","primary":"$row.title","select_as":"selected","empty_label":"None"},{"kind":"kv","id":"detail","region":"detail","bind":"$selected","title":"Detail","fields":[{"label":"Binding","path":"$selected.binding_id","empty_label":"-"}]}]}"#),
    ];

    let tok = "views-ms-test-secret";
    let auth = format!("Bearer {tok}");
    let mut cfg = ServerConfig::new(&p_db)
        .with_store("secondary", &s_db)
        .with_embedded_plugin_assets([crate::EmbeddedPluginAssetPack { plugin: "flywheel", assets: FW_ASSETS }]);
    cfg.port = 0;
    cfg.poll_ms = 25;
    cfg.auth_token = Some(tok.into());
    cfg.config_path = Some(cfg_path.clone());
    cfg.user_config_path = Some(user_cfg_path.clone());
    let srv = crate::start_server(cfg).await.expect("start_server");
    let addr = srv.addr();
    let origin = format!("http://127.0.0.1:{}", addr.port());
    let get_hdrs = [("Authorization", auth.as_str())];
    let post_hdrs = [
        ("Authorization", auth.as_str()),
        ("Origin", origin.as_str()),
        ("Content-Type", "application/json"),
    ];

    let render_json = |path: &'static str| async move {
        let r = raw_http(addr, "GET", path, &get_hdrs, None).await;
        assert_eq!(r.status, 200, "GET {path}: {}", r.body());
        serde_json::from_str::<Value>(r.body()).unwrap()
    };

    // Primary render projects expected_revision on attention_items & auto_fixing, and data-row-key on imp-list.
    let p_ren = render_json("/api/views/render?class_id=flywheel.flywheel").await;
    let p_doc_str = p_ren["ui_document"].to_string();
    assert!(p_doc_str.contains("\"data-row-key\":\"subject\""), "imp-list must emit data-row-key: {p_doc_str}");
    let p_attn = p_ren.pointer("/ui_document/form/src_attention/default").and_then(Value::as_array).unwrap();
    assert_eq!(p_attn.len(), 1, "primary attention: {p_attn:?}");
    assert_eq!(p_attn[0]["binding_id"], "flywheel_binding:p-local");
    assert_eq!(p_attn[0]["expected_revision"], "fp-p-local");
    let p_fix = p_ren.pointer("/ui_document/form/src_auto_fixing/default").and_then(Value::as_array).unwrap();
    assert_eq!(p_fix.len(), 1, "primary auto_fixing: {p_fix:?}");
    assert_eq!(p_fix[0]["expected_revision"], "fp-p-fix");

    // Non-primary mounted store hydrates secondary's RPC snapshot (not dropped via store_path as store_id).
    let s_ren = render_json("/api/views/render?class_id=flywheel.flywheel&store_id=secondary").await;
    let s_attn = s_ren.pointer("/ui_document/form/src_attention/default").and_then(Value::as_array).unwrap();
    assert_eq!(s_attn.len(), 3, "secondary attention: {s_attn:?}");
    let s_loc = s_attn.iter().find(|r| r["binding_id"] == "flywheel_binding:s-local").expect("s-local");
    assert_eq!(s_loc["expected_revision"], "fp-s-local");

    let post_act = |path: &'static str, body: Value| async move {
        let raw = body.to_string();
        raw_http(addr, "POST", path, &post_hdrs, Some(&raw)).await
    };

    // Non-primary POST /api/views/action forwards store_id="secondary" (never filesystem path).
    let no_rev = post_act("/api/views/action?store_id=secondary", json!({
        "class_id": "flywheel.flywheel", "method": "flywheel.triage.accept", "door": "two-way",
        "args": { "binding_id": "flywheel_binding:s-local" },
    })).await;
    assert_eq!(no_rev.status, 400, "{}", no_rev.body());
    assert!(no_rev.body().contains("expected_revision"), "expected CAS error, got: {}", no_rev.body());

    let local_ok = post_act("/api/views/action?store_id=secondary", json!({
        "class_id": "flywheel.flywheel", "method": "flywheel.triage.accept", "door": "two-way",
        "args": { "binding_id": "flywheel_binding:s-local", "expected_revision": "fp-s-local" },
    })).await;
    assert_eq!(local_ok.status, 503, "local accept should reach flywheel RPC (not 400/403): {}", local_ok.body());

    // External-executor triage accept/reject enforce E_OFFLINE_ONE_WAY and confirmed one-way.
    for (label, method, args) in [
        ("bound external accept", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-ext-pending", "expected_revision": "fp-s-ext-p" })),
        ("requested external accept", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-local", "expected_revision": "fp-s-local", "executor": "externalrunner" })),
        ("overlay external accept", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-local", "expected_revision": "fp-s-local", "executor": "OverlayExt" })),
        ("source-default external accept", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-src-ext", "expected_revision": "fp-s-src" })),
        ("active external accept w/ local override", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-ext-active", "expected_revision": "fp-s-ext-a", "executor": "impromptu" })),
        ("active external reject", "flywheel.triage.reject", json!({ "binding_id": "flywheel_binding:s-ext-active", "expected_revision": "fp-s-ext-a" })),
    ] {
        let off = post_act("/api/views/action?store_id=secondary", json!({
            "class_id": "flywheel.flywheel", "method": method, "door": "two-way", "offline": true, "args": args,
        })).await;
        assert_eq!(off.status, 403, "{label} offline: {}", off.body());
        assert!(off.body().contains("E_OFFLINE_ONE_WAY"), "{label} offline: {}", off.body());

        let tw = post_act("/api/views/action?store_id=secondary", json!({
            "class_id": "flywheel.flywheel", "method": method, "door": "two-way", "confirmed": true, "args": args,
        })).await;
        assert_eq!(tw.status, 403, "{label} two-way: {}", tw.body());
        assert!(tw.body().contains("E_CAPABILITY_DENIED"), "{label} two-way: {}", tw.body());

        let conf = post_act("/api/views/action?store_id=secondary", json!({
            "class_id": "flywheel.flywheel", "method": method, "door": "one-way", "confirmed": true, "args": args,
        })).await;
        assert_eq!(conf.status, 503, "{label} confirmed one-way should reach RPC: {}", conf.body());
    }

    // Re-targeting undispatched external binding to local, or rejecting undispatched external binding, stays two-way.
    for (label, method, args) in [
        ("retarget pending to local", "flywheel.triage.accept", json!({ "binding_id": "flywheel_binding:s-ext-pending", "expected_revision": "fp-s-ext-p", "executor": "impromptu" })),
        ("reject undispatched external", "flywheel.triage.reject", json!({ "binding_id": "flywheel_binding:s-ext-pending", "expected_revision": "fp-s-ext-p" })),
    ] {
        let r = post_act("/api/views/action?store_id=secondary", json!({
            "class_id": "flywheel.flywheel", "method": method, "door": "two-way", "args": args,
        })).await;
        assert_eq!(r.status, 503, "{label} should pass as two-way: {}", r.body());
    }

    // Switching active store to secondary still routes explicit ?store_id=default to primary.
    let sw = post_act("/api/store", json!({ "path": s_db.to_string_lossy() })).await;
    assert_eq!(sw.status, 200, "switch store: {}", sw.body());
    let p_after = render_json("/api/views/render?class_id=flywheel.flywheel&store_id=default").await;
    let p_after_attn = p_after.pointer("/ui_document/form/src_attention/default").and_then(Value::as_array).unwrap();
    assert_eq!(p_after_attn.len(), 1, "explicit default after switch: {p_after_attn:?}");
    assert_eq!(p_after_attn[0]["binding_id"], "flywheel_binding:p-local");

    // Corrupt user overlay config fails closed instead of silently treating external executors as two-way.
    std::fs::write(&user_cfg_path, "[[plugins.flywheel.executors\nbroken =").unwrap();
    let bad_cfg = post_act("/api/views/action?store_id=secondary", json!({
        "class_id": "flywheel.flywheel", "method": "flywheel.triage.accept", "door": "two-way",
        "args": { "binding_id": "flywheel_binding:s-local", "expected_revision": "fp-s-local", "executor": "OverlayExt" },
    })).await;
    assert_eq!(bad_cfg.status, 500, "corrupt overlay must fail closed: {}", bad_cfg.body());
}
