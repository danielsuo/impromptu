//! Manifest-vs-`PluginBuilder` parity, in-process `run_plugin_io_with_env`, and live OOP stdio
//! `impromptu-diff` JSON-RPC integration tests (`plugins/diff/plugin.toml`).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_hello_surface_methods, ConfigReloadResult,
    GroupConfigEntry, HelloReply, HostContext, PluginPolicyConfig, ToolCallResult,
    METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcError, RpcPeer, RpcRegistry, RPC_METHODS_METHOD};
use impromptu_diff::{
    diff_plugin_methods, find_diff_bin, plugin_builder, run_plugin_io_with_env, AnchorTarget,
    AuthorKind, ChangeSnapshot, ChangeState, ChangeTour, CommentAnchor, CommentAuthor, CommentKind,
    CommentStatus, DiffAddressedResp, DiffCaptureResp, DiffGraphSchemas, DiffIngestReviewResp,
    DiffIngestSnapshotResp, DiffListResp, DiffProgressView, DiffReanchorResp, DiffReplyResp,
    DiffResolveResp, DiffReviewResp, DiffSide, DiffSubmitReviewResp, FileDiff, PublishState,
    ReanchorStatus, ReviewCommentUpsert, ReviewProviderCaps, ReviewState, ReviewSyncDelta,
    SubmitGrouping, ViewerRelation, DIFF_CONSUMED_EVENTS, DIFF_PLUGIN_TOML,
    METHOD_DIFF_ADDRESSED, METHOD_DIFF_CAPTURE, METHOD_DIFF_FILE, METHOD_DIFF_INGEST_REVIEW,
    METHOD_DIFF_INGEST_SNAPSHOT, METHOD_DIFF_LIST, METHOD_DIFF_PROGRESS, METHOD_DIFF_REANCHOR,
    METHOD_DIFF_REPLY, METHOD_DIFF_RESOLVE, METHOD_DIFF_REVIEW, METHOD_DIFF_SNAPSHOT,
    METHOD_DIFF_SUBMIT_REVIEW, METHOD_DIFF_TOUR, PLUGIN_NAME, RPC_VERSION, TOOL_DIFF_SNAPSHOT,
};
use impromptu_store::{
    run_unix_store_server, MemoryBackend, NodeKind, NodeSchema, OpenedStore, ProtectedWrites,
    ProtectedWritesRules, StoreBackend, StoreHooks, StoreOpenParams, StoreServerOpener,
    STORE_SOCKET_ENV,
};
use impromptu_turn::plugin::validate_hello_methods;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::BufReader;
use tokio::process::Command;

struct SharedMemoryOpener {
    backend: Arc<dyn StoreBackend>,
    hooks: Arc<StoreHooks>,
}

impl StoreServerOpener for SharedMemoryOpener {
    fn open(&self, _params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        Ok(OpenedStore {
            backend: Arc::clone(&self.backend),
            backend_name: "memory".into(),
            path: None,
            shared_hooks: Some(Arc::clone(&self.hooks)),
        })
    }
}

fn method_specs_by_name(specs: Vec<MethodSpec>) -> BTreeMap<String, MethodSpec> {
    specs.into_iter().map(|s| (s.method.clone(), s)).collect()
}

fn sorted_object_keys(schema: &Value, pointer: &str) -> Vec<String> {
    let mut keys: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_object)
        .map(|m| m.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn sorted_string_array(schema: &Value, pointer: &str) -> Vec<String> {
    let mut items: Vec<String> = schema
        .pointer(pointer)
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    items.sort();
    items
}

#[test]
fn diff_plugin_toml_matches_builder_tools_callbacks_and_rpc_schemas() {
    let plugin_methods = diff_plugin_methods();
    for spec in &plugin_methods {
        spec.validate().unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
    }
    validate_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
    validate_hello_surface_methods(PLUGIN_NAME, true, false, false, false, &plugin_methods).unwrap();

    let builder = plugin_builder();
    let builder_methods = builder.method_specs().unwrap();
    assert_eq!(
        method_specs_by_name(builder_methods),
        method_specs_by_name(plugin_methods.clone())
    );

    let (spec, _) = parse_plugin_manifest_str(
        PLUGIN_NAME,
        &std::env::temp_dir(),
        DIFF_PLUGIN_TOML,
        Some(&PluginPolicyConfig { grant_manifest: true, ..Default::default() }),
    )
    .expect("parse plugins/diff/plugin.toml");

    assert_eq!(spec.name, PLUGIN_NAME);
    assert_eq!(spec.rpc_version, RPC_VERSION);
    assert_eq!(spec.handshake, Some(true));
    assert_eq!(spec.groups.len(), 1);
    assert!(spec.groups.iter().any(|g| g.name == PLUGIN_NAME && g.scope.as_deref() == Some("agent")));
    assert!(spec.consumes.is_empty(), "Axiom 2: zero store.commit.before consumes");
    assert!(spec.callbacks.is_empty(), "Axiom 2: zero store.commit.before callbacks");
    assert!(!DIFF_PLUGIN_TOML.contains("store.commit.before"));
    assert!(DIFF_PLUGIN_TOML.contains("distribution = \"external-only\""));
    assert!(DIFF_PLUGIN_TOML.contains("owns_tags = [\"diff:\", \"change:\"]"));
    assert!(DIFF_PLUGIN_TOML.contains("\"x-section\" = \"plugins.diff\""));

    let asset_keys: Vec<&str> = impromptu_diff::EMBEDDED_UI_ASSETS.iter().map(|(k, _)| *k).collect();
    let mut sorted_keys = asset_keys.clone();
    sorted_keys.sort_unstable();
    assert_eq!(asset_keys, sorted_keys, "EMBEDDED_UI_ASSETS must remain sorted");
    assert!(asset_keys.contains(&"plugin.toml"));
    assert!(asset_keys.contains(&"ui/diff.css"));
    assert!(asset_keys.contains(&"ui/dist/index.js"));
    for (k, bytes) in impromptu_diff::EMBEDDED_UI_ASSETS {
        assert!(!bytes.is_empty(), "EMBEDDED_UI_ASSETS entry {k} must be non-empty");
    }

    let manifest_tools: Vec<String> = spec.tools.iter().map(|t| t.name.clone()).collect();
    let builder_decls = builder.tool_decls();
    let builder_tools: Vec<String> = builder_decls.iter().map(|t| t.name.clone()).collect();
    assert_eq!(manifest_tools, builder_tools);

    for (mt, bt) in spec.tools.iter().zip(builder_decls.iter()) {
        assert!(mt.door.is_some(), "missing explicit door for {}", mt.name);
        assert_eq!(mt.door, bt.door, "door mismatch for {}", mt.name);
        assert_eq!(
            sorted_object_keys(&mt.parameters, "/properties"),
            sorted_object_keys(&bt.parameters, "/properties"),
            "properties mismatch for {}",
            mt.name
        );
        assert_eq!(
            sorted_string_array(&mt.parameters, "/required"),
            sorted_string_array(&bt.parameters, "/required"),
            "required mismatch for {}",
            mt.name
        );
    }

    let cb_patterns: BTreeSet<String> = spec
        .callbacks
        .iter()
        .chain(spec.groups.iter().flat_map(|g| g.callbacks.iter()))
        .map(|c| c.pattern.clone())
        .collect();
    assert!(DIFF_CONSUMED_EVENTS.is_empty());
    let expected_patterns: BTreeSet<String> =
        DIFF_CONSUMED_EVENTS.iter().map(|s| (*s).to_string()).collect();
    assert_eq!(cb_patterns, expected_patterns);

    let specs = method_specs_by_name(plugin_methods);
    for method in [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_CONFIG_RELOAD,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
        RPC_METHODS_METHOD,
        METHOD_DIFF_LIST,
        METHOD_DIFF_SNAPSHOT,
        METHOD_DIFF_INGEST_SNAPSHOT,
        METHOD_DIFF_CAPTURE,
        METHOD_DIFF_FILE,
        METHOD_DIFF_TOUR,
        METHOD_DIFF_PROGRESS,
        METHOD_DIFF_REVIEW,
        METHOD_DIFF_REANCHOR,
        METHOD_DIFF_INGEST_REVIEW,
        METHOD_DIFF_SUBMIT_REVIEW,
        METHOD_DIFF_REPLY,
        METHOD_DIFF_ADDRESSED,
        METHOD_DIFF_RESOLVE,
    ] {
        assert!(specs.contains_key(method), "missing RPC MethodSpec '{method}'");
    }
}

async fn rpc<Out: DeserializeOwned>(peer: &RpcPeer, method: &str, params: Value) -> Result<Out, RpcError> {
    peer.call_typed(method, &params, Some(Duration::from_secs(10)), None).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_oop_stdio_and_inproc_io_roundtrip_all_diff_rpcs_tools_and_policy() {
    let tmp = TempDir::new().unwrap();
    let sock_path = tmp.path().join("store.sock");
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["diff:".into()],
        ..Default::default()
    });
    let hooks = StoreHooks::with_default_policy("store-test", Arc::clone(&backend), pw)
        .expect("StoreHooks::with_default_policy");
    hooks.register_schema_provider(&DiffGraphSchemas).expect("register DiffGraphSchemas");
    for sibling in ["task", "task_seq", "blob_ref", "patch"] {
        hooks
            .register_node_schema(NodeSchema::new(NodeKind::new(sibling).unwrap()))
            .expect("register sibling kind");
    }
    hooks.set_require_non_empty_edge_kinds(true).expect("require_non_empty_edge_kinds");
    hooks.set_enforce_registered_schemas(true).expect("enforce_registered_schemas");

    let sock_for_srv = sock_path.clone();
    let opener =
        Arc::new(SharedMemoryOpener { backend: Arc::clone(&backend), hooks: Arc::clone(&hooks) });
    let srv_handle = tokio::spawn(async move {
        let _ = run_unix_store_server("store-test", Some("0.1.0"), opener, &sock_for_srv).await;
    });
    for _ in 0..100 {
        if sock_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(sock_path.exists(), "unix store socket did not start");

    // 1. Spawn the real `impromptu-diff` OOP binary over stdio NDJSON.
    let bin = find_diff_bin().expect("locate impromptu-diff binary");
    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &sock_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn impromptu-diff");
    let child_stdin = child.stdin.take().unwrap();
    let child_stdout = child.stdout.take().unwrap();

    let peer = RpcPeer::spawn(BufReader::new(child_stdout), child_stdin, RpcRegistry::new());

    let host = HostContext {
        principal: Some("human:owner".into()),
        store_target: Some("memory".into()),
        ..Default::default()
    };
    let hello: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "human:owner",
            "config": {},
            "host": host,
        }),
    )
    .await
    .expect("plugin/hello");
    assert_eq!(hello.name.as_deref(), Some(PLUGIN_NAME));
    assert_eq!(hello.rpc_version, RPC_VERSION);
    assert_eq!(hello.tools.len(), 13);
    assert_eq!(hello.events.len(), 0);

    let patch_text = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@ pub fn add
 pub fn add(a: i32, b: i32) -> i32 {
-    a - b
+    a + b
+    // fixed sign
 }
diff --git a/Cargo.lock b/Cargo.lock
index 3333333..4444444 100644
--- a/Cargo.lock
+++ b/Cargo.lock
@@ -1,2 +1,3 @@
 name = \"demo\"
+version = \"1.0.0\"
";

    // `diff/capture` -> `diff/snapshot` -> `tools/call(diff_snapshot)` -> `diff/file` -> `diff/tour`
    let cap: DiffCaptureResp = rpc(&peer, METHOD_DIFF_CAPTURE,
            json!({
                "change_ref": "patch:oop-1",
                "patch": patch_text,
                "title": "Fix add sign",
                "label": "v1",
            }),
        )
        .await
        .expect("diff/capture");
    assert!(cap.created);

    let snap: ChangeSnapshot = rpc(&peer, METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "patch:oop-1" }))
        .await
        .expect("diff/snapshot");
    assert_eq!(snap.title, "Fix add sign");
    assert_eq!(snap.stats.files, 2);

    let tool_res: ToolCallResult = rpc(&peer, METHOD_TOOLS_CALL,
            json!({
                "name": TOOL_DIFF_SNAPSHOT,
                "args": { "change_ref": "patch:oop-1" },
            }),
        )
        .await
        .expect("tools/call diff_snapshot");
    let tool_snap: ChangeSnapshot =
        serde_json::from_str(tool_res.text.as_deref().expect("tool text")).unwrap();
    assert_eq!(tool_snap.rev.snapshot_hash, snap.rev.snapshot_hash);

    let fd: FileDiff = rpc(&peer, METHOD_DIFF_FILE,
            json!({
                "change_ref": "patch:oop-1",
                "path": "src/lib.rs",
            }),
        )
        .await
        .expect("diff/file");
    assert_eq!(fd.hunks.len(), 1);

    let tour: ChangeTour = rpc(&peer, METHOD_DIFF_TOUR, json!({ "change_ref": "patch:oop-1" }))
        .await
        .expect("diff/tour");
    assert!(tour.coverage.verified);
    assert_eq!(tour.coverage.covered_hunks, 2);
    assert_eq!(tour.coverage.generated_hunks, 1);

    // `diff/ingest_snapshot` for an external mutable change (`git:main...feat`).
    let mut ext_snap = snap.clone();
    ext_snap.change_ref = "git:main...feat".into();
    ext_snap.provider = "git".into();
    ext_snap.change_key = String::new();
    ext_snap.state = ChangeState::Draft;
    ext_snap.mutable = true;
    let mut ext_fd = fd.clone();
    ext_fd.change_ref = ext_snap.change_ref.clone();
    let ingested: DiffIngestSnapshotResp = rpc(&peer, METHOD_DIFF_INGEST_SNAPSHOT,
            json!({
                "snapshot": ext_snap,
                "file_diffs": { "src/lib.rs": ext_fd },
            }),
        )
        .await
        .expect("diff/ingest_snapshot");
    assert_eq!(ingested.cached_files, 1);

    // `diff/progress`
    let prog: DiffProgressView = rpc(&peer, METHOD_DIFF_PROGRESS,
            json!({
                "change_ref": "git:main...feat",
                "last_seen_rev": "r1",
                "add_reviewed_hashes": ["hash-a"],
            }),
        )
        .await
        .expect("diff/progress");
    assert!(prog.reviewed_hashes.contains("hash-a"));

    // `diff/ingest_review` -> `diff/review` -> `diff/reanchor` -> `diff/submit_review` ->
    // `diff/reply` -> `diff/addressed` -> `diff/resolve` -> `diff/list`.
    let anchor = CommentAnchor {
        target: AnchorTarget::Line {
            path: "src/lib.rs".into(),
            side: DiffSide::New,
            line: 2,
            hunk_id: Some(fd.hunks[0].hunk_id.clone()),
        },
        rev_id: snap.rev.rev_id.clone(),
        snapshot_hash: snap.rev.snapshot_hash.clone(),
        base_rev: None,
        slice_id: None,
        symbol: None,
        quote: Some("    a + b".into()),
        quote_sha256: None,
        context_before: Vec::new(),
        context_after: Vec::new(),
    };
    let delta = ReviewSyncDelta {
        schema_version: 1,
        review: ReviewState {
            schema_version: 1,
            change_ref: "git:main...feat".into(),
            provider: "git".into(),
            state: ChangeState::Draft,
            status: None,
            viewer_relation: ViewerRelation::Incoming,
            latest_rev: snap.rev.rev_id.clone(),
            participants: Vec::new(),
            requirements: Vec::new(),
            checks: Vec::new(),
            attention_set: Vec::new(),
            unresolved_count: 1,
            external_url: None,
            caps: ReviewProviderCaps::default(),
            provider_meta: None,
        },
        upserts: vec![ReviewCommentUpsert {
            external_id: "pr-c1".into(),
            external_thread_id: "pr-t1".into(),
            parent_external_id: None,
            anchor: anchor.clone(),
            body: "Use checked_add to prevent overflow.".into(),
            kind: CommentKind::Action,
            author: CommentAuthor {
                id: "carol".into(),
                display_name: "Carol".into(),
                principal: None,
                kind: AuthorKind::Human,
                is_self: false,
                trusted: false,
            },
            finding: None,
            external_url: None,
            remote_resolved: Some(false),
            remote_etag: None,
            created_at_ms: Some(100),
            updated_at_ms: Some(100),
            publish_state: None,
            suggested_fix: None,
            start_column: None,
            end_column: None,
            reply_action: None,
            resolved_reason: None,
            provider_meta: None,
            status: None,
        }],
        deleted_ids: Vec::new(),
        await_targets: vec!["human:owner".into()],
        await_reason: None,
        clear_awaits: false,
        attention_truncated: false,
        comments_truncated: false,
        findings_truncated: false,
        next_cursor: Some("c1".into()),
        etag: None,
        has_more: false,
        rate_limit: None,
    };
    let ing_rev: DiffIngestReviewResp = rpc(&peer, METHOD_DIFF_INGEST_REVIEW, json!({ "delta": delta }))
        .await
        .expect("diff/ingest_review");
    assert_eq!(ing_rev.upserted_ids.len(), 1);
    let ext_cid = ing_rev.upserted_ids[0].clone();

    let rev_resp: DiffReviewResp = rpc(&peer, METHOD_DIFF_REVIEW, json!({ "change_ref": "git:main...feat" }))
        .await
        .expect("diff/review");
    assert_eq!(rev_resp.unresolved_count, 1);
    assert_eq!(
        rev_resp.comments[0].resolved_anchor.as_ref().map(|r| r.status),
        Some(ReanchorStatus::Exact)
    );

    let reanch: DiffReanchorResp = rpc(&peer, METHOD_DIFF_REANCHOR,
            json!({
                "change_ref": "git:main...feat",
                "comment_ids": [ext_cid],
            }),
        )
        .await
        .expect("diff/reanchor");
    assert_eq!(reanch.resolved[0].status, ReanchorStatus::Exact);

    let sub: DiffSubmitReviewResp = rpc(&peer, METHOD_DIFF_SUBMIT_REVIEW,
            json!({
                "change_ref": "git:main...feat",
                "client_op_id": "oop-op-1",
                "selected_comments": [{ "comment_id": ext_cid }],
                "grouping": SubmitGrouping::Smart,
            }),
        )
        .await
        .expect("diff/submit_review");
    assert!(!sub.deduplicated);
    assert_eq!(sub.tasks.len(), 1);

    let sub_dup: DiffSubmitReviewResp = rpc(&peer, METHOD_DIFF_SUBMIT_REVIEW,
            json!({
                "change_ref": "git:main...feat",
                "client_op_id": "oop-op-1",
                "selected_comments": [{ "comment_id": ext_cid }],
                "grouping": SubmitGrouping::Smart,
            }),
        )
        .await
        .expect("diff/submit_review retry");
    assert!(sub_dup.deduplicated);
    assert_eq!(sub_dup.tasks[0].task_id, sub.tasks[0].task_id);

    let rep: DiffReplyResp = rpc(&peer, METHOD_DIFF_REPLY,
            json!({
                "comment_id": ext_cid,
                "body": "Switching to checked_add.",
            }),
        )
        .await
        .expect("diff/reply");
    assert_eq!(rep.reply.publish_state, PublishState::LocalDraft);

    let addr: DiffAddressedResp = rpc(&peer, METHOD_DIFF_ADDRESSED,
            json!({
                "comment_id": ext_cid,
                "task_id": sub.tasks[0].task_id,
                "from_rev": snap.rev.rev_id,
                "to_rev": "r2",
                "to_snapshot_hash": "snap_r2_distinct",
                "summary": "Used checked_add.",
            }),
        )
        .await
        .expect("diff/addressed");
    assert_eq!(addr.comment.status, CommentStatus::Addressed);
    assert!(addr.staged_reply.is_some());

    let resolved: DiffResolveResp = rpc(&peer, METHOD_DIFF_RESOLVE,
            json!({
                "comment_id": ext_cid,
                "resolved": true,
            }),
        )
        .await
        .expect("diff/resolve as human:owner");
    assert_eq!(resolved.comment.status, CommentStatus::Resolved);

    // Reopen so the `agent:bot` OOP client below can also verify the non-human self-resolve veto.
    let reopened: DiffResolveResp = rpc(&peer, METHOD_DIFF_RESOLVE,
            json!({
                "comment_id": ext_cid,
                "resolved": false,
            }),
        )
        .await
        .expect("diff/resolve reopen as human:owner");
    assert_eq!(reopened.comment.status, CommentStatus::Open);

    let list: DiffListResp = rpc(&peer, METHOD_DIFF_LIST, json!({ "scope": "all" }))
        .await
        .expect("diff/list");
    assert_eq!(list.page.items.len(), 2);

    // `config/reload` toggles `diff` tools cleanly with zero `store.commit.before` callbacks.
    let mut group_cfgs: BTreeMap<String, GroupConfigEntry> = BTreeMap::new();
    group_cfgs.insert(
        PLUGIN_NAME.into(),
        GroupConfigEntry { enabled: false, config: json!({}) },
    );
    let reloaded: ConfigReloadResult = rpc(&peer, METHOD_CONFIG_RELOAD,
            json!({
                "config": {},
                "group_configs": group_cfgs,
            }),
        )
        .await
        .expect("config/reload");
    assert!(reloaded.ok);
    assert!(reloaded.active_groups.is_empty());
    assert_eq!(reloaded.tools.len(), 0);
    assert_eq!(reloaded.events.len(), 0);

    peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.expect("plugin/shutdown");
    peer.close();
    drop(peer);
    let status = child.wait().await.unwrap();
    assert!(status.success());

    // 2. Also verify `run_plugin_io_with_env` enforces non-human trust gate over duplex transport.
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (s_rd, s_wr) = tokio::io::split(s_io);
    let (c_rd, c_wr) = tokio::io::split(c_io);
    let mut env = BTreeMap::new();
    env.insert(STORE_SOCKET_ENV.into(), sock_path.to_string_lossy().into_owned());
    env.insert("IMP_STORE_TARGET".into(), "memory".into());
    env.insert("IMP_PRINCIPAL".into(), "agent:bot".into());
    let io_srv = tokio::spawn(async move {
        run_plugin_io_with_env(s_rd, s_wr, &env).await.unwrap();
    });
    let io_peer = RpcPeer::spawn(BufReader::new(c_rd), c_wr, RpcRegistry::new());
    let _: HelloReply = rpc(&io_peer, METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:bot",
                "config": {},
                "host": {},
            }),
        )
        .await
        .unwrap();
    let bot_err = rpc::<DiffSubmitReviewResp>(&io_peer, METHOD_DIFF_SUBMIT_REVIEW,
            json!({
                "change_ref": "git:main...feat",
                "client_op_id": "bot-op-1",
                "selected_comments": [{ "comment_id": ext_cid }],
            }),
        )
        .await
        .expect_err("agent:bot must be rejected on external comment task spawn");
    assert_eq!(bot_err.code, impromptu_core::rpc::RpcErrorCode::Forbidden.code());

    let bot_resolve_err = rpc::<DiffResolveResp>(
        &io_peer,
        METHOD_DIFF_RESOLVE,
        json!({
            "comment_id": ext_cid,
            "resolved": true,
        }),
    )
    .await
    .expect_err("agent:bot must be rejected on resolving human action thread");
    assert_eq!(bot_resolve_err.code, impromptu_core::rpc::RpcErrorCode::Forbidden.code());

    io_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await.unwrap();
    io_peer.close();
    drop(io_peer);
    io_srv.await.unwrap();

    srv_handle.abort();
}

fn assert_no_const_or_one_of_schema_keys(schema: &Value, path: &str) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    for (k, v) in obj {
        assert!(
            !matches!(k.as_str(), "const" | "oneOf"),
            "{path}: unexpected `{k}` keyword in schema (breaks strict OpenAPI/Gemini tools): {v}"
        );
        match k.as_str() {
            "properties" => {
                if let Some(props) = v.as_object() {
                    for (pk, pv) in props {
                        assert_no_const_or_one_of_schema_keys(
                            pv,
                            &format!("{path}.properties.{pk}"),
                        );
                    }
                }
            }
            "default" | "example" => {}
            _ => match v {
                Value::Object(_) => {
                    assert_no_const_or_one_of_schema_keys(v, &format!("{path}.{k}"));
                }
                Value::Array(arr) => {
                    for (i, item) in arr.iter().enumerate() {
                        assert_no_const_or_one_of_schema_keys(item, &format!("{path}.{k}[{i}]"));
                    }
                }
                _ => {}
            },
        }
    }
}

#[test]
fn diff_tool_and_rpc_schemas_avoid_const_and_validate_all_anchor_variants() {
    use impromptu_core::rpc::{validate_json_schema, validate_schema_definition};
    use impromptu_diff::AnchorSpan;
    use impromptu_turn::schema_for;

    let builder = plugin_builder();
    for decl in builder.tool_decls() {
        validate_schema_definition(&decl.parameters)
            .unwrap_or_else(|e| panic!("invalid tool schema {}: {e}", decl.name));
        assert_no_const_or_one_of_schema_keys(&decl.parameters, &format!("tool:{}", decl.name));
    }
    for spec in diff_plugin_methods() {
        assert_no_const_or_one_of_schema_keys(
            &spec.input_schema,
            &format!("rpc:{}:input", spec.method),
        );
        if let Some(ref out) = spec.output_schema {
            assert_no_const_or_one_of_schema_keys(out, &format!("rpc:{}:output", spec.method));
        }
    }

    let target_schema = schema_for::<AnchorTarget>();
    let anchor_schema = schema_for::<CommentAnchor>();
    assert_no_const_or_one_of_schema_keys(&target_schema, "AnchorTarget");
    assert_no_const_or_one_of_schema_keys(&anchor_schema, "CommentAnchor");

    let all_targets = [
        AnchorTarget::Line {
            path: "src/lib.rs".into(),
            side: DiffSide::New,
            line: 42,
            hunk_id: Some("h1".into()),
        },
        AnchorTarget::Range {
            path: "src/lib.rs".into(),
            side: DiffSide::Old,
            start_line: 10,
            end_line: 20,
            hunk_id: None,
        },
        AnchorTarget::Hunk {
            path: "src/lib.rs".into(),
            hunk_id: "h2".into(),
        },
        AnchorTarget::MultiHunk {
            spans: vec![AnchorSpan {
                path: "src/lib.rs".into(),
                side: DiffSide::New,
                start_line: 1,
                end_line: 3,
                hunk_id: Some("h1".into()),
                quote: None,
                quote_sha256: None,
            }],
        },
        AnchorTarget::File {
            path: "src/new.rs".into(),
            old_path: Some("src/old.rs".into()),
        },
        AnchorTarget::Slice {
            slice_id: "s1".into(),
            tour_id: "t1".into(),
            slice_title: "Core fix".into(),
            member_hunk_ids: vec!["h1".into()],
        },
        AnchorTarget::Change,
    ];
    for target in all_targets {
        let tv = serde_json::to_value(&target).unwrap();
        validate_json_schema(&target_schema, &tv)
            .unwrap_or_else(|e| panic!("AnchorTarget variant rejected: {tv} -> {e}"));
        let anchor = CommentAnchor {
            target,
            rev_id: "r1".into(),
            snapshot_hash: "sha256:abc".into(),
            base_rev: None,
            slice_id: None,
            symbol: None,
            quote: None,
            quote_sha256: None,
            context_before: Vec::new(),
            context_after: Vec::new(),
        };
        let av = serde_json::to_value(&anchor).unwrap();
        validate_json_schema(&anchor_schema, &av)
            .unwrap_or_else(|e| panic!("CommentAnchor variant rejected: {av} -> {e}"));
    }

    assert!(validate_json_schema(&target_schema, &json!({"kind": "unknown"})).is_err());
    assert!(validate_json_schema(&target_schema, &json!({"kind": "line", "path": "a.rs"})).is_err());
    assert!(validate_json_schema(
        &anchor_schema,
        &json!({"kind": "line", "rev_id": "r1", "snapshot_hash": "sha256:abc"}),
    )
    .is_err());
}
