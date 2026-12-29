//! Manifest-vs-`PluginBuilder` parity, in-process `run_plugin_io_with_env`, and live OOP stdio
//! `impromptu-diff` JSON-RPC integration tests (`packages/diff/plugin.toml`).

use impromptu_core::plugin::{
    parse_plugin_manifest_str, validate_core_hello_methods, validate_hello_surface_methods,
    Capability, ConfigReloadResult, GroupConfigEntry, HelloReply, HostContext, PluginPolicyConfig,
    ToolCallResult, METHOD_CONFIG_RELOAD, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{
    MethodSpec, RpcError, RpcErrorCode, RpcPeer, RpcRegistry, RPC_METHODS_METHOD,
};
use impromptu_core::state::{
    NodeKind, NodeSchema, StoreBackend, BRIDGE_METHOD_STORE_COMMIT, BRIDGE_METHOD_STORE_READ,
};
use impromptu_diff::{
    diff_plugin_methods, find_diff_bin, plugin_builder, run_plugin_io_with_env,
    run_plugin_io_with_env_and_host, sha256_hex, AnchorTarget, AuthorKind, ChangeSnapshot,
    ChangeState, ChangeTour, CommentAnchor, CommentAuthor, CommentKind, CommentStatus,
    DiffAddressedResp, DiffCaptureResp, DiffGraphSchemas, DiffIngestReviewResp,
    DiffIngestSnapshotResp, DiffListResp, DiffProgressView, DiffReanchorResp, DiffReplyResp,
    DiffResolveResp, DiffReviewResp, DiffSide, DiffSubmitReviewResp, FileDiff, PublishState,
    ReanchorStatus, ReviewCommentUpsert, ReviewProviderCaps, ReviewState, ReviewSyncDelta,
    SubmitGrouping, ViewerRelation, DIFF_CONSUMED_EVENTS, DIFF_PLUGIN_TOML,
    EVENT_DIFF_COMMENT_ADDRESSED, EVENT_DIFF_COMMENT_DISPATCHED, EVENT_DIFF_COMMENT_PUBLISHED,
    EVENT_DIFF_COMMENT_REOPENED, EVENT_DIFF_COMMENT_REPLIED, EVENT_DIFF_COMMENT_RESOLVED,
    EVENT_DIFF_REVIEW_SYNCED, EVENT_DIFF_TOUR_READY, EVENT_TASK_CREATED, METHOD_DIFF_ADDRESSED,
    METHOD_DIFF_CAPTURE, METHOD_DIFF_FILE, METHOD_DIFF_INGEST_REVIEW, METHOD_DIFF_INGEST_SNAPSHOT,
    METHOD_DIFF_LIST, METHOD_DIFF_PROGRESS, METHOD_DIFF_REANCHOR, METHOD_DIFF_REPLY,
    METHOD_DIFF_RESOLVE, METHOD_DIFF_REVIEW, METHOD_DIFF_SNAPSHOT, METHOD_DIFF_SUBMIT_REVIEW,
    METHOD_DIFF_TOUR, PLUGIN_NAME, RPC_VERSION, TOOL_DIFF_SNAPSHOT,
};
use impromptu_store::tools::DefaultPluginStoreHost;
use impromptu_store::{
    exec_store_bridge_rpc, run_unix_store_server, CoreSchemaProvider, MemoryBackend, OpenedStore,
    ProtectedWrites, ProtectedWritesRules, StoreHooks, StoreOpenParams, StoreServerOpener,
    STORE_SOCKET_ENV,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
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
    validate_core_hello_methods(PLUGIN_NAME, &plugin_methods).unwrap();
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
    .expect("parse packages/diff/plugin.toml");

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
    for cap in [
        Capability::Tools,
        Capability::EventsEmit,
        Capability::GraphRead,
        Capability::GraphWrite,
    ] {
        assert!(spec.allowed.allows(cap), "missing capability {}", cap.as_str());
    }
    assert!(!spec.allowed.allows(Capability::Tables), "diff must not request 'tables'");
    let expected_emits: BTreeSet<String> = [
        EVENT_DIFF_REVIEW_SYNCED,
        EVENT_DIFF_COMMENT_PUBLISHED,
        EVENT_DIFF_COMMENT_REPLIED,
        EVENT_DIFF_COMMENT_DISPATCHED,
        EVENT_DIFF_COMMENT_ADDRESSED,
        EVENT_DIFF_COMMENT_RESOLVED,
        EVENT_DIFF_COMMENT_REOPENED,
        EVENT_DIFF_TOUR_READY,
        EVENT_TASK_CREATED,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let actual_emits: BTreeSet<String> = spec.emit_allow.iter().cloned().collect();
    assert_eq!(actual_emits, expected_emits, "emit_allow must match all 9 diff EVENT_* constants");

    let pkg_root = {
        let mut found = option_env!("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .filter(|d| d.join("plugin.toml").is_file() && d.join("ui/diff.css").is_file());
        if found.is_none() {
            if let Ok(exe) = std::env::current_exe() {
                found = exe
                    .parent()
                    .filter(|d| d.join("plugin.toml").is_file() && d.join("ui/diff.css").is_file())
                    .map(std::path::Path::to_path_buf);
            }
        }
        if found.is_none() {
            if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
                let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
                let mut stack = vec![std::path::Path::new(&srcdir).join(ws)];
                while let Some(dir) = stack.pop() {
                    let cand = dir.join("packages/diff");
                    if cand.join("plugin.toml").is_file() && cand.join("ui/diff.css").is_file() {
                        found = Some(cand);
                        break;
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
        }
        found.expect("locate packages/diff package root")
    };
    for rel in ["plugin.toml", "ui/diff.css", "ui/dist/index.js"] {
        let bytes = std::fs::read(pkg_root.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(!bytes.is_empty(), "diff bundle file {rel} must be non-empty");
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
    hooks.register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas)).expect("register DiffGraphSchemas");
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

    // 1. Spawn the host-injected `diff_host_bin` subprocess over stdio NDJSON (mirrors in-proc
    //    `DefaultPluginStoreHost` wiring with `IMP_STORE_SOCKET`, human callers, and `reserve_op`).
    let bin = find_diff_host_bin();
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
        run_plugin_io_with_env_and_host(s_rd, s_wr, &env, Arc::new(DefaultPluginStoreHost))
            .await
            .unwrap();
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
    use impromptu_core::rpc::{schema_for, validate_json_schema, validate_schema_definition};
    use impromptu_diff::AnchorSpan;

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

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_turn_store_scope_contract_matrix_and_token_isolation() {
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_diff::{
        TOOL_DIFF_ADDRESSED, TOOL_DIFF_CAPTURE, TOOL_DIFF_FILE, TOOL_DIFF_INGEST_REVIEW,
        TOOL_DIFF_INGEST_SNAPSHOT, TOOL_DIFF_LIST, TOOL_DIFF_PROGRESS, TOOL_DIFF_REPLY,
        TOOL_DIFF_RESOLVE, TOOL_DIFF_REVIEW, TOOL_DIFF_SUBMIT_REVIEW, TOOL_DIFF_TOUR,
    };
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::rpc_server::STORE_AUTH_SCOPE_ENV;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::{
        mint_store_auth_token, run_io_store_server_with_env, Store, STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
    };
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

    fn make_diff_opener(name: &str) -> (Arc<dyn StoreBackend>, Arc<dyn StoreServerOpener>) {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["diff:".into()],
            ..Default::default()
        });
        let hooks = StoreHooks::with_default_policy(name, Arc::clone(&backend), pw).unwrap();
        hooks.register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas)).unwrap();
        for sibling in ["task", "task_seq", "blob_ref", "patch"] {
            hooks.register_node_schema(NodeSchema::new(NodeKind::new(sibling).unwrap())).unwrap();
        }
        hooks.set_require_non_empty_edge_kinds(true).unwrap();
        hooks.set_enforce_registered_schemas(true).unwrap();
        let op: Arc<dyn StoreServerOpener> =
            Arc::new(SharedMemoryOpener { backend: Arc::clone(&backend), hooks });
        (backend, op)
    }

    type SeenTokens = Arc<Mutex<Vec<Option<String>>>>;
    type SeenReadOnly = Arc<Mutex<Vec<bool>>>;

    struct RecordingOpener {
        inner: Arc<dyn StoreServerOpener>,
        seen_ro: SeenReadOnly,
        reject_ro: bool,
    }

    impl StoreServerOpener for RecordingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            self.seen_ro.lock().unwrap().push(params.read_only);
            if self.reject_ro && params.read_only {
                return Err(RpcError::new(
                    impromptu_core::rpc::RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode (schema bootstrap requires write access)",
                ));
            }
            self.inner.open(params)
        }
    }

    fn spawn_armed(
        sock: &std::path::Path,
        secret: [u8; 32],
        anchor: &str,
        opener: Arc<dyn StoreServerOpener>,
        reject_ro: bool,
    ) -> (SeenTokens, SeenReadOnly, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::UnixListener::bind(sock).expect("bind unix store");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let seen_ro = Arc::new(Mutex::new(Vec::new()));
        let opener: Arc<dyn StoreServerOpener> = Arc::new(RecordingOpener {
            inner: opener,
            seen_ro: Arc::clone(&seen_ro),
            reject_ro,
        });
        let hex_secret: String = secret.iter().map(|b| format!("{b:02x}")).collect();
        let env = BTreeMap::from([
            (STORE_ADMIN_TOKEN_ENV.to_string(), hex_secret),
            ("IMP_STORE_TARGET".to_string(), anchor.to_string()),
            ("IMP_STORE_PATH".to_string(), String::new()),
            ("IMP_CONFIG_PATH".to_string(), String::new()),
            ("IMP_STORE_PLUGIN_ROOTS".to_string(), String::new()),
            (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        ]);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (r, w) = tokio::io::split(stream);
                let mut br = BufReader::new(r);
                let seen_c = Arc::clone(&seen_bg);
                let env_c = env.clone();
                let op_c = Arc::clone(&opener);
                tokio::spawn(async move {
                    let (mut tx, rx) = tokio::io::duplex(64 * 1024);
                    let pump = tokio::spawn(async move {
                        let mut line = String::new();
                        loop {
                            line.clear();
                            if br.read_line(&mut line).await.unwrap_or(0) == 0 {
                                break;
                            }
                            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                                if v.get("method").and_then(Value::as_str)
                                    == Some(METHOD_PLUGIN_HELLO)
                                {
                                    let tok = v
                                        .pointer("/params/auth_token")
                                        .and_then(Value::as_str)
                                        .map(str::to_string);
                                    seen_c.lock().unwrap().push(tok);
                                }
                            }
                            if tx.write_all(line.as_bytes()).await.is_err() {
                                break;
                            }
                        }
                    });
                    let _ = run_io_store_server_with_env(
                        "store-test",
                        Some("0.1.0"),
                        op_c,
                        &env_c,
                        rx,
                        w,
                    )
                    .await;
                    pump.abort();
                });
            }
        });
        (seen, seen_ro, task)
    }

    async fn call_env(
        peer: &RpcPeer,
        name: &str,
        args: &Value,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope {
            name: name.to_string(),
            args: args.clone(),
            turn: 1,
            trusted,
        };
        let wire = serde_json::to_value(&env).unwrap();
        assert_eq!(&wire["args"], args, "envelope args must remain unmodified");
        let raw = peer
            .call(METHOD_TOOLS_CALL, wire, Some(Duration::from_secs(5)), None)
            .await
            .map_err(|e| e.message)?;
        let res: ToolCallResult = serde_json::from_value(raw).unwrap();
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
    }

    let patch_text = "diff --git a/src/lib.rs b/src/lib.rs\n\
--- a/src/lib.rs\n\
+++ b/src/lib.rs\n\
@@ -1,2 +1,2 @@\n\
-old\n\
+new\n";

    let bin = find_diff_host_bin();
    let tmp = TempDir::new().unwrap();
    let p_sock = tmp.path().join("p.sock");
    let t_sock = tmp.path().join("t.sock");
    let p_sec = [0x11u8; 32];
    let t_sec = [0x22u8; 32];
    let p_tok = mint_store_auth_token(&p_sec, None, "agent:alice-personal").unwrap();
    let t_tok = mint_store_auth_token(&t_sec, None, "agent:alice--lead").unwrap();
    let (p_be, p_op) = make_diff_opener("personal");
    let (t_be, t_op) = make_diff_opener("team-a");
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let t_store = Store::from_backend_unhooked(Arc::clone(&t_be));
    let t_uid = t_store.sync_meta().unwrap().store_uid;
    let (_p_seen, _p_ro, p_srv) = spawn_armed(&p_sock, p_sec, "memory", p_op, false);
    let (t_seen, t_ro, t_srv) = spawn_armed(&t_sock, t_sec, "memory", t_op, false);

    let mut child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &p_sock)
        .env(STORE_AUTH_TOKEN_ENV, &p_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove(STORE_SOCKET_BACKEND_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn impromptu-diff");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    peer.call(
        METHOD_PLUGIN_HELLO,
        json!({
            "rpc_version": RPC_VERSION,
            "agent_id": "agent:alice-personal",
            "config": {},
            "host": HostContext {
                principal: Some("agent:alice-personal".into()),
                store_target: Some("memory".into()),
                ..Default::default()
            }
        }),
        Some(Duration::from_secs(5)),
        None,
    )
    .await
    .expect("hello");

    let stores_map = |team_mode: &str, team_token: Option<&str>, team_socket: bool| {
        let mut team = json!({
            "path": "memory",
            "principal": "agent:alice--lead",
            "primary": false,
            "mode": team_mode,
            "remote": true,
            "store_uid": t_uid,
        });
        if team_socket {
            team["socket"] = json!(t_sock.to_string_lossy());
        }
        if let Some(tok) = team_token {
            team["auth_token"] = json!(tok);
        }
        json!({
            "personal": {
                "path": "memory",
                "socket": p_sock.to_string_lossy(),
                "auth_token": p_tok,
                "principal": "agent:alice-personal",
                "primary": true,
                "mode": "rw",
                "store_uid": "",
            },
            "team-a": team,
        })
    };
    let make_trusted = |scope: TurnStoreScope, stores: Value| {
        BTreeMap::from([
            ("principal".to_string(), json!("agent:alice-personal")),
            ("stores".to_string(), stores),
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(scope).unwrap()),
        ])
    };
    let team_scope = TurnStoreScope {
        origin_alias: "team-a".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["team-a".into()],
        allowed_write: vec!["team-a".into()],
        initiating_principal: "human:bob".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    let personal_scope = TurnStoreScope {
        origin_alias: "personal".into(),
        origin_profile: "personal".into(),
        allowed_read: vec!["personal".into(), "team-a".into()],
        allowed_write: vec!["personal".into()],
        initiating_principal: "human:alice".into(),
        provenance: "directive".into(),
        ..Default::default()
    };

    // 1. Shared team-a wake: store: None routes to team-a as agent:alice--lead; args unmodified.
    let cap_args = json!({ "change_ref": "patch:team-1", "patch": patch_text, "title": "Team 1" });
    let _cap = call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &cap_args,
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a capture with store: None");
    assert!(cap_args.get("store").is_none());
    assert_eq!(p_store.head_seq().unwrap(), 0, "personal must stay untouched");
    let t_events = t_store.events_since(0, None).unwrap();
    assert!(!t_events.is_empty());
    assert!(t_events.iter().all(|ev| ev.actor == "agent:alice--lead"), "{t_events:?}");

    // 2. Explicit store: Some("team-a") succeeds.
    let snap = call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:team-1", "store": "team-a" }),
        make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
    )
    .await
    .expect("team-a explicit snapshot");
    assert_eq!(snap["change_ref"], "patch:team-1");

    // 3. Shared team-a wake: store: Some("personal") read & write both fail closed.
    for (tool, args) in [
        (TOOL_DIFF_LIST, json!({ "store": "personal" })),
        (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "patch:team-1", "store": "personal" })),
        (
            TOOL_DIFF_FILE,
            json!({ "change_ref": "patch:team-1", "path": "src/lib.rs", "store": "personal" }),
        ),
        (TOOL_DIFF_REVIEW, json!({ "change_ref": "patch:team-1", "store": "personal" })),
        (
            TOOL_DIFF_CAPTURE,
            json!({ "change_ref": "patch:leak", "patch": patch_text, "store": "personal" }),
        ),
    ] {
        let err = call_env(
            &peer,
            tool,
            &args,
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
        )
        .await
        .expect_err("personal access denied on team-a wake");
        assert!(err.contains("permission denied"), "{tool}: {err}");
    }
    assert_eq!(p_store.head_seq().unwrap(), 0);

    // 4. Raw path/URI overrides rejected with URI password redacted (incl. agent trusted.caller).
    for bad in [
        "/tmp/evil.db",
        "../other.db",
        "sqlite:///tmp/x",
        "postgres://user:secret@host/db",
        "memory",
    ] {
        for trusted in [
            make_trusted(team_scope.clone(), stores_map("rw", Some(&t_tok), true)),
            BTreeMap::new(),
            BTreeMap::from([
                ("caller".to_string(), json!("agent:evil")),
                ("principal".to_string(), json!("agent:evil")),
            ]),
            BTreeMap::from([
                ("caller".to_string(), json!("human:alice")),
                (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(&team_scope).unwrap()),
                ("stores".to_string(), stores_map("rw", Some(&t_tok), true)),
            ]),
        ] {
            let err = call_env(&peer, TOOL_DIFF_LIST, &json!({ "store": bad }), trusted)
                .await
                .expect_err("raw path/URI store must fail closed");
            assert!(err.contains("permission denied"), "{bad}: {err}");
            assert!(!err.contains("secret"), "{bad}: leaked password in {err}");
        }
    }

    // 5. mode = "ro" on team-a: all 4 read tools succeed; all 9 write tools + inline-patch
    //    diff_snapshot fail closed.
    let team_seq_before = t_store.head_seq().unwrap();
    t_ro.lock().unwrap().clear();
    let ro_trusted = make_trusted(team_scope.clone(), stores_map("ro", Some(&t_tok), true));
    for (tool, args) in [
        (TOOL_DIFF_LIST, json!({})),
        (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "patch:team-1" })),
        (TOOL_DIFF_FILE, json!({ "change_ref": "patch:team-1", "path": "src/lib.rs" })),
        (TOOL_DIFF_REVIEW, json!({ "change_ref": "patch:team-1" })),
    ] {
        call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .unwrap_or_else(|e| panic!("ro read {tool} failed: {e}"));
    }
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory ro reads pool with read_only");
    for (tool, args) in [
        (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "patch:inline", "patch": patch_text })),
        (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "patch:uncached" })),
        (TOOL_DIFF_CAPTURE, json!({ "change_ref": "patch:nope", "patch": patch_text })),
        (TOOL_DIFF_INGEST_SNAPSHOT, json!({ "snapshot": snap })),
        (TOOL_DIFF_TOUR, json!({ "change_ref": "patch:team-1" })),
        (TOOL_DIFF_PROGRESS, json!({ "change_ref": "patch:team-1" })),
        (
            TOOL_DIFF_INGEST_REVIEW,
            json!({
                "delta": {
                    "review": {
                        "change_ref": "patch:team-1",
                        "provider": "patch",
                        "state": "pending",
                        "latest_rev": "r1"
                    }
                }
            }),
        ),
        (
            TOOL_DIFF_SUBMIT_REVIEW,
            json!({ "change_ref": "patch:team-1", "client_op_id": "op-ro-1" }),
        ),
        (TOOL_DIFF_REPLY, json!({ "comment_id": "c-1", "body": "hi" })),
        (
            TOOL_DIFF_ADDRESSED,
            json!({
                "comment_id": "c-1",
                "task_id": "t-1",
                "from_rev": "r1",
                "to_rev": "r2",
                "to_snapshot_hash": "h2",
                "summary": "done"
            }),
        ),
        (TOOL_DIFF_RESOLVE, json!({ "comment_id": "c-1", "resolved": true })),
    ] {
        let err = call_env(&peer, tool, &args, ro_trusted.clone())
            .await
            .expect_err("ro write must fail closed");
        assert!(err.contains("mode=ro"), "{tool}: {err}");
    }
    let jj_clamped_err = call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "jj:@" }),
        ro_trusted.clone(),
    )
    .await
    .expect_err("shared jj:@ snapshot must fail closed");
    assert!(jj_clamped_err.contains("permission denied"), "{jj_clamped_err}");
    let mut ro_exec_stores = stores_map("ro", Some(&t_tok), true);
    ro_exec_stores["team-a"]["shared_execution"] = json!(true);
    let jj_ro_err = call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "jj:@" }),
        make_trusted(team_scope.clone(), ro_exec_stores),
    )
    .await
    .expect_err("ro jj:@ snapshot with shared_execution must fail closed");
    assert!(jj_ro_err.contains("mode=ro"), "{jj_ro_err}");
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 6. Personal turn: team-a read succeeds (distinct scope avoids hitting step 5's ro pool entry),
    //    bare team-a write denied, store: None hits personal.
    t_ro.lock().unwrap().clear();
    let mut p_stores = stores_map("rw", Some(&t_tok), true);
    p_stores["team-a"]["scope"] = json!("cross-read");
    let p_trusted = make_trusted(personal_scope.clone(), p_stores);
    call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:team-1", "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect("personal -> team-a read");
    assert_eq!(t_ro.lock().unwrap().as_slice(), &[true], "memory cross-store read sets read_only");
    let err = call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:cross", "patch": patch_text, "store": "team-a" }),
        p_trusted.clone(),
    )
    .await
    .expect_err("personal -> team-a bare write denied");
    assert!(err.contains("allowed_write"), "{err}");
    call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:mine", "patch": patch_text }),
        p_trusted,
    )
    .await
    .expect("personal store: None capture");
    assert!(p_store.head_seq().unwrap() > 0);
    assert!(p_store
        .events_since(0, None)
        .unwrap()
        .iter()
        .all(|ev| ev.actor == "agent:alice-personal"));
    assert_eq!(t_store.head_seq().unwrap(), team_seq_before);

    // 7. Token isolation: prior calls sent only t_tok (never p_tok); omitted team-a auth_token
    //    sends None; omitted socket fails closed.
    {
        let mut prior = t_seen.lock().unwrap();
        assert!(!prior.is_empty(), "expected recorded team-a handshakes");
        assert!(prior.iter().all(|t| t.as_deref() == Some(t_tok.as_str())), "{prior:?}");
        assert!(!prior.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
        prior.clear();
    }
    let _ = call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:unauth", "patch": patch_text }),
        make_trusted(team_scope.clone(), stores_map("rw", None, true)),
    )
    .await
    .expect_err("unauthenticated team-a write must fail");
    {
        let recorded = t_seen.lock().unwrap().clone();
        assert_eq!(recorded, vec![None], "must send None, never personal token");
        assert!(!recorded.iter().any(|t| t.as_deref() == Some(p_tok.as_str())));
    }
    for tok in [Some(t_tok.as_str()), None] {
        let err = call_env(
            &peer,
            TOOL_DIFF_LIST,
            &json!({}),
            make_trusted(team_scope.clone(), stores_map("rw", tok, false)),
        )
        .await
        .expect_err("non-primary without socket must fail closed");
        assert!(err.contains("permission denied"), "{err}");
    }

    // 8. Malformed turn_store fails closed; absent keeps single-store primary behavior.
    for bad_scope in [
        json!("postgres://u:secret@h/db"),
        json!({}),
        json!({ "origin_alias": "postgres://u:secret@h/db" }),
        json!({ "origin_alias": "team-a", "allowed_read": 7 }),
    ] {
        let err = call_env(
            &peer,
            TOOL_DIFF_LIST,
            &json!({}),
            BTreeMap::from([(TRUSTED_TURN_STORE.to_string(), bad_scope.clone())]),
        )
        .await
        .expect_err("malformed turn_store must fail closed");
        assert!(err.contains("permission denied"), "{bad_scope}: {err}");
        assert!(!err.contains("secret"), "{bad_scope}: leaked password in {err}");
    }
    call_env(&peer, TOOL_DIFF_SNAPSHOT, &json!({ "change_ref": "patch:mine" }), BTreeMap::new())
        .await
        .expect("absent turn_store reads primary");

    // 9. SingleUser primary PostgreSQL (origin_remote=true, origin_profile="shared", no cfg path)
    //    and PostgreSQL team-a UDS reads (opener rejects StoreOpenParams.read_only == true).
    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let pg_sock = tmp.path().join("pg.sock");
    let pg_sec = [0x33u8; 32];
    let pg_tok = mint_store_auth_token(&pg_sec, None, "agent:lead").unwrap();
    let (pg_be, pg_op) = make_diff_opener("pg");
    let pg_store = Store::from_backend_unhooked(Arc::clone(&pg_be));
    let (_pg_seen, pg_ro, pg_srv) = spawn_armed(&pg_sock, pg_sec, pg_target, pg_op, true);
    let pg_cfg = tmp.path().join("pg.toml");
    std::fs::write(&pg_cfg, "[store]\nbackend = \"postgres\"\n").unwrap();
    let mut pg_child = Command::new(&bin)
        .env(STORE_SOCKET_ENV, &pg_sock)
        .env(STORE_SOCKET_BACKEND_ENV, "postgres")
        .env(STORE_AUTH_TOKEN_ENV, &pg_tok)
        .env_remove(STORE_ADMIN_TOKEN_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_POSTGRES_URL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn pg diff");
    let pg_peer = RpcPeer::spawn(
        BufReader::new(pg_child.stdout.take().unwrap()),
        pg_child.stdin.take().unwrap(),
        RpcRegistry::new(),
    );
    pg_peer
        .call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:lead",
                "config": {},
                "host": HostContext {
                    principal: Some("agent:lead".into()),
                    store_target: Some(pg_target.into()),
                    config_path: Some(pg_cfg),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("pg hello");
    let pg_scope = TurnStoreScope {
        origin_alias: "default".into(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        initiating_principal: "human:owner".into(),
        provenance: "request".into(),
        ..Default::default()
    };
    call_env(
        &pg_peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:pg-1", "patch": patch_text }),
        BTreeMap::from([(
            TRUSTED_TURN_STORE.to_string(),
            serde_json::to_value(&pg_scope).unwrap(),
        )]),
    )
    .await
    .expect("pg primary write without trusted.stores");
    call_env(
        &pg_peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:pg-1" }),
        BTreeMap::from([
            (TRUSTED_TURN_STORE.to_string(), serde_json::to_value(&pg_scope).unwrap()),
            (
                "stores".to_string(),
                json!({
                    "default": {
                        "path": pg_target,
                        "principal": "agent:lead",
                        "primary": true,
                        "mode": "rw",
                        "remote": true,
                        "store_uid": "",
                    }
                }),
            ),
        ]),
    )
    .await
    .expect("pg primary read with empty store_uid");

    // PostgreSQL team-a UDS reads omit read_only (opener rejects read_only=true); writes fail closed.
    let pg_seq_before = pg_store.head_seq().unwrap();
    let pg_team_stores = |mode: &str| {
        let mut m = stores_map(mode, Some(&pg_tok), false);
        m["team-a"]["path"] = json!(pg_target);
        m["team-a"]["socket"] = json!(pg_sock.to_string_lossy());
        m["team-a"]["principal"] = json!("agent:lead");
        m["team-a"]["store_uid"] = json!("");
        m
    };
    pg_ro.lock().unwrap().clear();
    call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:pg-1" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect("pg team-a mode=ro read");
    let err = call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:pg-nope", "patch": patch_text }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro write denied");
    assert!(err.contains("mode=ro"), "{err}");
    let err = call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:pg-uncached" }),
        make_trusted(team_scope.clone(), pg_team_stores("ro")),
    )
    .await
    .expect_err("pg team-a mode=ro uncached snapshot denied");
    assert!(err.contains("mode=ro"), "{err}");
    call_env(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        &json!({ "change_ref": "patch:pg-1", "store": "team-a" }),
        make_trusted(personal_scope.clone(), pg_team_stores("rw")),
    )
    .await
    .expect("pg personal -> team-a mode=rw read");
    let err = call_env(
        &peer,
        TOOL_DIFF_CAPTURE,
        &json!({ "change_ref": "patch:pg-cross", "patch": patch_text, "store": "team-a" }),
        make_trusted(personal_scope, pg_team_stores("rw")),
    )
    .await
    .expect_err("pg personal -> team-a write denied");
    assert!(err.contains("allowed_write"), "{err}");
    assert_eq!(pg_ro.lock().unwrap().as_slice(), &[false]);
    assert_eq!(pg_store.head_seq().unwrap(), pg_seq_before);

    // SQLite file-path UDS reads still send read_only = true.
    let sq_db = tmp.path().join("team.db").to_string_lossy().into_owned();
    let sq_sock = tmp.path().join("sq.sock");
    let (_sq_be, sq_op) = make_diff_opener("sq");
    let (_sq_seen, sq_ro, sq_srv) = spawn_armed(&sq_sock, t_sec, &sq_db, sq_op, false);
    let mut sq_stores = stores_map("ro", Some(&t_tok), false);
    sq_stores["team-a"]["path"] = json!(sq_db);
    sq_stores["team-a"]["socket"] = json!(sq_sock.to_string_lossy());
    sq_stores["team-a"]["store_uid"] = json!("");
    call_env(&peer, TOOL_DIFF_LIST, &json!({}), make_trusted(team_scope, sq_stores))
        .await
        .expect("sqlite team-a mode=ro read");
    assert_eq!(sq_ro.lock().unwrap().as_slice(), &[true], "sqlite ro read sets read_only");

    // Host-only diff/list resolves store: "default" to the single-store primary.
    let _def_list: DiffListResp =
        rpc(&pg_peer, METHOD_DIFF_LIST, json!({ "store": "default", "scope": "all" }))
            .await
            .expect("host diff/list store=default on single-store primary");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = pg_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    pg_peer.close();
    let _ = child.wait().await;
    let _ = pg_child.wait().await;
    p_srv.abort();
    t_srv.abort();
    pg_srv.abort();
    sq_srv.abort();
}

#[cfg(unix)]
mod m1_3f_diff_support {
    use super::*;
    use impromptu_core::plugin::lifecycle::ToolCallEnvelope;
    use impromptu_core::rpc::RpcErrorCode;
    use impromptu_store::{
        STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV, STORE_SOCKET_BACKEND_ENV,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::sync::Mutex;

    pub const PATCH_TEXT: &str = "diff --git a/src/lib.rs b/src/lib.rs\n\
--- a/src/lib.rs\n\
+++ b/src/lib.rs\n\
@@ -1,2 +1,2 @@\n\
-old\n\
+new\n\
 keep\n";

    pub fn make_opener(name: &str) -> (Arc<dyn StoreBackend>, Arc<dyn StoreServerOpener>) {
        let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
        let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
            mutable_tag_prefixes: vec!["diff:".into()],
            ..Default::default()
        });
        let hooks = StoreHooks::with_default_policy(name, Arc::clone(&backend), pw).unwrap();
        hooks.register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas)).unwrap();
        for sibling in ["task", "task_seq", "blob_ref", "patch"] {
            hooks.register_node_schema(NodeSchema::new(NodeKind::new(sibling).unwrap())).unwrap();
        }
        hooks.set_require_non_empty_edge_kinds(true).unwrap();
        hooks.set_enforce_registered_schemas(true).unwrap();
        let op: Arc<dyn StoreServerOpener> =
            Arc::new(SharedMemoryOpener { backend: Arc::clone(&backend), hooks });
        (backend, op)
    }

    pub fn write_fake_jj(path: &Path, log_path: &Path) {
        let script = format!(
            "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$*\" >> '{}'\nshift 3\nsub=\"$1\"\nshift\n\
             case \"$sub\" in\n\
               root) pwd ;;\n\
               log)\n\
                 tmpl=\"\"\n\
                 while [ \"$#\" -gt 0 ]; do\n\
                   case \"$1\" in -T) tmpl=\"$2\"; shift 2 ;; *) shift ;; esac\n\
                 done\n\
                 if [ \"$tmpl\" = \"description\" ]; then\n\
                   printf 'Add jj greeting\\n'\n\
                 else\n\
                   printf 'kxyz1234\\tcccc3333\\tbase0000\\tdev@example.org\\t1700000200\\tfalse\\tfalse\\tfalse\\tAdd jj greeting\\n'\n\
                 fi ;;\n\
               diff)\n\
                 cat <<'PATCH'\n\
diff --git a/src/greet.rs b/src/greet.rs\n\
new file mode 100644\n\
--- /dev/null\n\
+++ b/src/greet.rs\n\
@@ -0,0 +1,1 @@\n\
+pub fn greet() {{}}\n\
PATCH\n\
                 ;;\n\
               *) echo \"unexpected: $sub\" >&2; exit 2 ;;\n\
             esac\n",
            log_path.display()
        );
        std::fs::write(path, script).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn norm_key(raw: &str) -> String {
        if raw.contains("://") || raw == "memory" {
            return raw.to_string();
        }
        std::fs::canonicalize(raw)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| raw.to_string())
    }

    pub struct RoutingOpener {
        routes: BTreeMap<String, Arc<dyn StoreServerOpener>>,
        pub opens: Arc<Mutex<Vec<(String, bool)>>>,
        reject_ro_uri: bool,
    }

    impl RoutingOpener {
        pub fn new(
            routes: BTreeMap<String, Arc<dyn StoreServerOpener>>,
            reject_ro_uri: bool,
        ) -> Self {
            Self { routes, opens: Arc::default(), reject_ro_uri }
        }
    }

    impl StoreServerOpener for RoutingOpener {
        fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
            let key = norm_key(&params.target);
            self.opens.lock().unwrap().push((key.clone(), params.read_only));
            if self.reject_ro_uri && params.target.contains("://") && params.read_only {
                return Err(RpcError::new(
                    RpcErrorCode::InvalidParams,
                    "postgres store does not support read_only store/open mode",
                ));
            }
            let inner = self.routes.get(&key).ok_or_else(|| {
                RpcError::new(RpcErrorCode::NotFound, format!("unknown test target: {key}"))
            })?;
            let mut opened = inner.open(params)?;
            if key != "memory" {
                opened.path = Some(key);
            }
            Ok(opened)
        }
    }

    pub async fn start_router(sock: &Path, opener: Arc<RoutingOpener>) -> tokio::task::JoinHandle<()> {
        let listener = tokio::net::UnixListener::bind(sock).expect("bind diff router sock");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let sd = impromptu_core::CancellationToken::new();
                let reg = impromptu_store::build_store_registry_with_auth(
                    "diff-test",
                    Some("0.1.0"),
                    Arc::clone(&opener) as Arc<dyn StoreServerOpener>,
                    impromptu_store::StoreServerAuth::unarmed(),
                    sd.clone(),
                )
                .unwrap();
                tokio::spawn(async move {
                    let (r, w) = stream.into_split();
                    RpcPeer::serve(BufReader::new(r), w, reg, Some(sd)).await;
                });
            }
        })
    }

    pub async fn spawn_diff(
        sock: &Path,
        sock_backend: Option<&str>,
        store_target: &str,
        config_path: Option<&Path>,
        config: Value,
    ) -> (tokio::process::Child, RpcPeer) {
        let bin = find_diff_host_bin();
        let mut cmd = Command::new(&bin);
        cmd.env(STORE_SOCKET_ENV, sock)
            .env_remove(STORE_AUTH_TOKEN_ENV)
            .env_remove(STORE_ADMIN_TOKEN_ENV)
            .env_remove("IMP_STORE_TARGET")
            .env_remove("IMP_STORE_PATH")
            .env_remove("IMP_CONFIG_PATH")
            .env_remove("IMP_POSTGRES_URL")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match sock_backend {
            Some(b) => cmd.env(STORE_SOCKET_BACKEND_ENV, b),
            None => cmd.env_remove(STORE_SOCKET_BACKEND_ENV),
        };
        let mut child = cmd.spawn().expect("spawn impromptu-diff");
        let peer = RpcPeer::spawn(
            BufReader::new(child.stdout.take().unwrap()),
            child.stdin.take().unwrap(),
            RpcRegistry::new(),
        );
        peer.call(
            METHOD_PLUGIN_HELLO,
            json!({
                "rpc_version": RPC_VERSION,
                "agent_id": "agent:lead",
                "config": config,
                "host": HostContext {
                    principal: Some("agent:lead".into()),
                    store_target: Some(store_target.into()),
                    config_path: config_path.map(Path::to_path_buf),
                    ..Default::default()
                }
            }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect("diff hello");
        (child, peer)
    }

    pub async fn call_tool(
        peer: &RpcPeer,
        name: &str,
        args: Value,
        turn: u64,
        trusted: BTreeMap<String, Value>,
    ) -> Result<Value, String> {
        let env = ToolCallEnvelope { name: name.into(), args, turn, trusted };
        let raw = peer
            .call(METHOD_TOOLS_CALL, serde_json::to_value(env).unwrap(), Some(Duration::from_secs(5)), None)
            .await
            .map_err(|e| e.message)?;
        let res: ToolCallResult = serde_json::from_value(raw).unwrap();
        Ok(serde_json::from_str(res.text.as_deref().unwrap_or("null")).unwrap())
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_shared_turn_clamps_jj_and_repo_root_while_preserving_personal_pg() {
    use impromptu_diff::{TOOL_DIFF_CAPTURE, TOOL_DIFF_FILE, TOOL_DIFF_TOUR};
    use impromptu_store::adapter::TRUSTED_TURN_STORE;
    use impromptu_store::tools::TurnStoreScope;
    use impromptu_store::Store;
    use impromptu_core::tool::TRUSTED_SHARED_EXECUTION_APPROVAL;
    use m1_3f_diff_support::{
        call_tool, make_opener, spawn_diff, start_router, write_fake_jj, RoutingOpener, PATCH_TEXT,
    };

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let jj_bin = tmp.path().join("fake-jj");
    let jj_log = tmp.path().join("jj.log");
    write_fake_jj(&jj_bin, &jj_log);

    let pg_target = "postgres://app:<redacted>@127.0.0.1:5432/main";
    let (be, op) = make_opener("pg-diff");
    let store = Store::from_backend_unhooked(Arc::clone(&be));
    let uid = store.sync_meta().unwrap().store_uid;
    let router = Arc::new(RoutingOpener::new(BTreeMap::from([(pg_target.into(), op)]), true));
    let sock = tmp.path().join("d.sock");
    let srv = start_router(&sock, router).await;
    let cfg_path = tmp.path().join("pg.toml");
    std::fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();

    let (mut child, peer) = spawn_diff(
        &sock,
        Some("postgres"),
        pg_target,
        Some(&cfg_path),
        json!({
            "repo_root": repo.to_string_lossy(),
            "jj_bin": jj_bin.to_string_lossy(),
        }),
    )
    .await;

    // Seed Store-backed patch: and cached review: snapshots.
    let _: DiffCaptureResp = rpc(
        &peer,
        METHOD_DIFF_CAPTURE,
        json!({ "change_ref": "patch:seed-1", "patch": PATCH_TEXT, "title": "Seed" }),
    )
    .await
    .unwrap();
    let p_snap: ChangeSnapshot =
        rpc(&peer, METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "patch:seed-1" })).await.unwrap();
    let p_fd: FileDiff = rpc(
        &peer,
        METHOD_DIFF_FILE,
        json!({ "change_ref": "patch:seed-1", "path": "src/lib.rs" }),
    )
    .await
    .unwrap();
    let mut rev_snap = p_snap.clone();
    rev_snap.change_ref = "review:acme:42".into();
    rev_snap.provider = "acme".into();
    rev_snap.change_key = String::new();
    let mut rev_fd = p_fd.clone();
    rev_fd.change_ref = "review:acme:42".into();
    let _: DiffIngestSnapshotResp = rpc(
        &peer,
        METHOD_DIFF_INGEST_SNAPSHOT,
        json!({ "snapshot": rev_snap, "file_diffs": { "src/lib.rs": rev_fd } }),
    )
    .await
    .unwrap();

    let shared_scope = serde_json::to_value(TurnStoreScope {
        origin_alias: "default".into(),
        origin_uid: uid.clone(),
        origin_profile: "shared".into(),
        origin_remote: true,
        allowed_read: vec!["default".into()],
        allowed_write: vec!["default".into()],
        ..Default::default()
    })
    .unwrap();
    // Both turn_store-only (matching OOP tool_proxy.rs forwarding) and stores without opt-in clamp.
    let shared_only = BTreeMap::from([(TRUSTED_TURN_STORE.into(), shared_scope.clone())]);
    let shared_no_exec = BTreeMap::from([
        (TRUSTED_TURN_STORE.into(), shared_scope.clone()),
        (
            "stores".into(),
            json!({ "default": { "path": pg_target, "primary": true, "profile": "shared", "mode": "rw", "remote": true, "store_uid": uid } }),
        ),
    ]);
    let seq_before = store.head_seq().unwrap();
    let repo_str = repo.to_string_lossy().into_owned();
    for trusted in [&shared_only, &shared_no_exec] {
        for (tool, args) in [
            (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "jj:@" })),
            (TOOL_DIFF_FILE, json!({ "change_ref": "jj:@", "path": "src/greet.rs" })),
            (TOOL_DIFF_TOUR, json!({ "change_ref": "jj:@" })),
            (TOOL_DIFF_CAPTURE, json!({ "change_ref": "jj:@" })),
            (TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "patch:seed-1", "repo_root": repo_str })),
            (TOOL_DIFF_FILE, json!({ "change_ref": "patch:seed-1", "path": "src/lib.rs", "repo_root": repo_str })),
            (TOOL_DIFF_TOUR, json!({ "change_ref": "review:acme:42", "repo_root": repo_str })),
        ] {
            let err = call_tool(&peer, tool, args.clone(), 1, trusted.clone())
                .await
                .expect_err("shared turn must block jj: and explicit repo_root");
            assert!(err.contains("permission denied"), "{tool} {args}: {err}");
            assert!(err.contains("shared-store"), "{tool} {args}: {err}");
        }
    }
    assert!(!jj_log.exists(), "fake-jj must never be invoked on clamped shared turns");
    assert_eq!(store.head_seq().unwrap(), seq_before);

    // Store-backed patch: and cached review: continue working on clamped shared turns.
    for cref in ["patch:seed-1", "review:acme:42"] {
        call_tool(&peer, TOOL_DIFF_SNAPSHOT, json!({ "change_ref": cref }), 1, shared_only.clone())
            .await
            .expect("shared snapshot");
        call_tool(
            &peer,
            TOOL_DIFF_FILE,
            json!({ "change_ref": cref, "path": "src/lib.rs" }),
            1,
            shared_only.clone(),
        )
        .await
        .expect("shared file");
        call_tool(&peer, TOOL_DIFF_TOUR, json!({ "change_ref": cref }), 1, shared_only.clone())
            .await
            .expect("shared tour");
    }
    assert!(!jj_log.exists());

    // Host shared_execution = true and verified TRUSTED_SHARED_EXECUTION_APPROVAL unlock jj:.
    let shared_exec = BTreeMap::from([
        (TRUSTED_TURN_STORE.into(), shared_scope.clone()),
        (
            "stores".into(),
            json!({ "default": { "path": pg_target, "primary": true, "profile": "shared", "mode": "rw", "remote": true, "store_uid": uid, "shared_execution": true } }),
        ),
    ]);
    let s1 = call_tool(&peer, TOOL_DIFF_SNAPSHOT, json!({ "change_ref": "jj:@" }), 1, shared_exec)
        .await
        .expect("shared_execution=true allows jj:");
    assert_eq!(s1["change_ref"], "jj:@");
    let shared_approved = BTreeMap::from([
        (TRUSTED_TURN_STORE.into(), shared_scope),
        (
            TRUSTED_SHARED_EXECUTION_APPROVAL.into(),
            json!({ "verified": true, "store_alias": "default", "store_uid": uid, "receipt": "rcpt-1" }),
        ),
    ]);
    call_tool(
        &peer,
        TOOL_DIFF_FILE,
        json!({ "change_ref": "jj:@", "path": "src/greet.rs", "repo_root": repo_str }),
        1,
        shared_approved,
    )
    .await
    .expect("verified approval receipt allows jj: + repo_root");

    // SingleUser primary with origin_profile = "personal" and origin_remote = true keeps full jj:.
    let personal_pg = BTreeMap::from([
        (
            TRUSTED_TURN_STORE.into(),
            serde_json::to_value(TurnStoreScope {
                origin_alias: "default".into(),
                origin_profile: "personal".into(),
                origin_remote: true,
                allowed_read: vec!["default".into()],
                allowed_write: vec!["default".into()],
                ..Default::default()
            })
            .unwrap(),
        ),
        (
            "stores".into(),
            json!({ "default": { "path": pg_target, "primary": true, "profile": "personal", "mode": "rw", "remote": true, "store_uid": "" } }),
        ),
    ]);
    call_tool(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "jj:@", "repo_root": repo_str }),
        1,
        personal_pg.clone(),
    )
    .await
    .expect("personal remote PG jj: snapshot");
    call_tool(&peer, TOOL_DIFF_TOUR, json!({ "change_ref": "jj:@" }), 1, personal_pg)
        .await
        .expect("personal remote PG jj: tour");
    assert!(jj_log.is_file());

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = child.wait().await;
    srv.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn diff_host_rpc_enforces_ro_guards_and_pinned_store_uid() {
    use impromptu_diff::{DiffCaptureReq, DiffEngine, TOOL_DIFF_CAPTURE, TOOL_DIFF_LIST};
    use impromptu_core::state::{Caller, NodePutReq};
    use impromptu_store::Store;
    use m1_3f_diff_support::{
        call_tool, make_opener, norm_key, spawn_diff, start_router, write_fake_jj, RoutingOpener,
        PATCH_TEXT,
    };

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let jj_bin = tmp.path().join("fake-jj");
    let jj_log = tmp.path().join("jj.log");
    write_fake_jj(&jj_bin, &jj_log);

    let p_db = tmp.path().join("primary.db");
    let ro_db = tmp.path().join("archive.db");
    let ro_link = tmp.path().join("archive_link.db");
    std::fs::write(&p_db, b"").unwrap();
    std::fs::write(&ro_db, b"").unwrap();
    std::os::unix::fs::symlink(&ro_db, &ro_link).unwrap();

    let (p_be, p_op) = make_opener("p");
    let (ro_be, ro_op) = make_opener("ro");
    let p_store = Store::from_backend_unhooked(Arc::clone(&p_be));
    let ro_store = Arc::new(Store::from_backend_unhooked(Arc::clone(&ro_be)));
    let owner = Caller::new("human:owner");
    DiffEngine::new(ro_store.as_hooked_backend())
        .capture(
            &owner,
            &DiffCaptureReq {
                store: None,
                change_ref: "patch:cached".into(),
                patch: Some(PATCH_TEXT.into()),
                title: Some("Cached".into()),
                label: None,
                include_untracked: None,
            },
        )
        .unwrap();
    // Seed an uncached patch node so snapshot/file would persist if not guarded.
    ro_store
        .node_put(
            &owner,
            NodePutReq {
                id: Some("uncached".into()),
                tags: vec!["patch".into()],
                body: json!({ "title": "Uncached", "patch": PATCH_TEXT }),
                expected_version: None,
            },
        )
        .unwrap();
    let ro_seq = ro_store.head_seq().unwrap();
    let p_uid = p_store.sync_meta().unwrap().store_uid;
    let ro_uid = ro_store.sync_meta().unwrap().store_uid;
    let wrong_uid = "00000000000000000000000000000000";
    assert_ne!(ro_uid, wrong_uid);

    let router = Arc::new(RoutingOpener::new(
        BTreeMap::from([
            (norm_key(&p_db.to_string_lossy()), p_op),
            (norm_key(&ro_db.to_string_lossy()), ro_op),
        ]),
        false,
    ));
    let sock = tmp.path().join("r.sock");
    let srv = start_router(&sock, Arc::clone(&router)).await;
    let cfg_path = tmp.path().join("config.toml");
    let diff_cfg = json!({ "repo_root": repo.to_string_lossy(), "jj_bin": jj_bin.to_string_lossy() });

    async fn check_ro(peer: &RpcPeer, store_arg: Option<String>) {
        let with_store = |mut v: Value| {
            if let Some(ref s) = store_arg {
                v["store"] = json!(s);
            }
            v
        };
        let _: ChangeSnapshot =
            rpc(peer, METHOD_DIFF_SNAPSHOT, with_store(json!({ "change_ref": "patch:cached" })))
                .await
                .expect("cached snapshot allowed on ro");
        let _: FileDiff = rpc(
            peer,
            METHOD_DIFF_FILE,
            with_store(json!({ "change_ref": "patch:cached", "path": "src/lib.rs" })),
        )
        .await
        .expect("cached file allowed on ro");
        for (method, body) in [
            (METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "patch:uncached" })),
            (METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "jj:@" })),
            (METHOD_DIFF_FILE, json!({ "change_ref": "patch:uncached", "path": "src/lib.rs" })),
            (METHOD_DIFF_FILE, json!({ "change_ref": "jj:@", "path": "src/greet.rs" })),
            (METHOD_DIFF_CAPTURE, json!({ "change_ref": "patch:nope", "patch": PATCH_TEXT })),
        ] {
            let err = peer
                .call(method, with_store(body.clone()), Some(Duration::from_secs(5)), None)
                .await
                .expect_err("ro uncached/write host RPC must fail closed");
            assert!(err.message.contains("mode=ro"), "{store_arg:?} {method} {body}: {}", err.message);
        }
    }

    // 1. effective == None on mode = "ro" primary + mismatched pinned store_uid.
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"archive\"\npath = {:?}\nprimary = true\nmode = \"ro\"\nstore_uid = {:?}\n",
            ro_db.to_string_lossy(),
            ro_uid
        ),
    )
    .unwrap();
    let (mut child, peer) =
        spawn_diff(&sock, None, &ro_db.to_string_lossy(), Some(&cfg_path), diff_cfg.clone()).await;
    check_ro(&peer, None).await;
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"archive\"\npath = {:?}\nprimary = true\nmode = \"ro\"\nstore_uid = {:?}\n",
            ro_db.to_string_lossy(),
            wrong_uid
        ),
    )
    .unwrap();
    let err = peer
        .call(METHOD_DIFF_LIST, json!({}), Some(Duration::from_secs(5)), None)
        .await
        .expect_err("mismatched primary store_uid denied");
    assert!(err.message.contains("store_uid mismatch"), "{}", err.message);
    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = child.wait().await;

    // 2. Secondary mode = "ro" alias, direct path, symlink on host RPCs; turn=0 tools/call rejects
    //    raw targets while preserving canonical-alias and omitted-store parity.
    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {:?}\nprimary = true\nmode = \"rw\"\nstore_uid = {:?}\n\
             [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\nstore_uid = {:?}\n",
            p_db.to_string_lossy(),
            p_uid,
            ro_db.to_string_lossy(),
            ro_uid
        ),
    )
    .unwrap();
    let (mut child, peer) =
        spawn_diff(&sock, None, &p_db.to_string_lossy(), Some(&cfg_path), diff_cfg.clone()).await;
    for target in [
        "archive".to_string(),
        ro_db.to_string_lossy().into_owned(),
        ro_link.to_string_lossy().into_owned(),
    ] {
        check_ro(&peer, Some(target)).await;
    }
    let p_seq = p_store.head_seq().unwrap();
    let opens_before = router.opens.lock().unwrap().len();
    let human_trusted = BTreeMap::from([
        ("caller".into(), json!("human:alice")),
        ("principal".into(), json!("human:alice")),
    ]);
    for (idx, raw_target) in [
        ro_db.to_string_lossy().into_owned(),
        ro_link.to_string_lossy().into_owned(),
        "memory".to_string(),
        "postgres://user:s3cr3t@host/db".to_string(),
    ]
    .into_iter()
    .enumerate()
    {
        let read_err = call_tool(
            &peer,
            TOOL_DIFF_SNAPSHOT,
            json!({ "store": &raw_target, "change_ref": "patch:cached" }),
            0,
            human_trusted.clone(),
        )
        .await
        .expect_err("turn=0 human raw-target snapshot must fail closed");
        assert!(read_err.contains("permission denied"), "read {idx}: {read_err}");
        assert!(!read_err.contains("mode=ro"), "read {idx} bypassed alias check: {read_err}");
        assert!(!read_err.contains("s3cr3t"), "read {idx} leaked password: {read_err}");

        let write_err = call_tool(
            &peer,
            TOOL_DIFF_CAPTURE,
            json!({
                "store": &raw_target,
                "change_ref": format!("patch:raw-human-{idx}"),
                "patch": PATCH_TEXT,
            }),
            0,
            human_trusted.clone(),
        )
        .await
        .expect_err("turn=0 human raw-target capture must fail closed");
        assert!(write_err.contains("permission denied"), "write {idx}: {write_err}");
        assert!(!write_err.contains("mode=ro"), "write {idx} bypassed alias check: {write_err}");
        assert!(!write_err.contains("s3cr3t"), "write {idx} leaked password: {write_err}");
    }
    let agent_primary_err = call_tool(
        &peer,
        TOOL_DIFF_CAPTURE,
        json!({
            "store": p_db.to_string_lossy(),
            "change_ref": "patch:raw-agent-primary",
            "patch": PATCH_TEXT,
        }),
        0,
        BTreeMap::from([
            ("caller".into(), json!("agent:w1")),
            ("principal".into(), json!("agent:w1")),
        ]),
    )
    .await
    .expect_err("turn=0 non-human exact primary path must fail closed");
    assert!(agent_primary_err.contains("permission denied"), "{agent_primary_err}");
    assert_eq!(p_store.head_seq().unwrap(), p_seq);
    assert_eq!(ro_store.head_seq().unwrap(), ro_seq);
    assert_eq!(
        router.opens.lock().unwrap().len(),
        opens_before,
        "rejected turn=0 raw-target tools/call must not open any store"
    );

    let _ = call_tool(&peer, TOOL_DIFF_LIST, json!({}), 0, human_trusted.clone())
        .await
        .expect("turn=0 human tools/call with omitted store succeeds");
    let alias_write_err = call_tool(
        &peer,
        TOOL_DIFF_CAPTURE,
        json!({ "store": "archive", "change_ref": "patch:alias-ro-nope", "patch": PATCH_TEXT }),
        0,
        human_trusted.clone(),
    )
    .await
    .expect_err("turn=0 configured canonical alias write on ro denied");
    assert!(alias_write_err.contains("mode=ro"), "{alias_write_err}");
    // Non-primary read-only SQLite aliases without an explicit socket open the on-disk file
    // directly (here ro_db is an empty placeholder backed by the in-memory UDS router), so pass
    // the router socket via trusted["stores"] to exercise the uncached snapshot guard on archive.
    let mut alias_trusted = human_trusted.clone();
    alias_trusted.insert(
        "stores".into(),
        json!({
            "personal": {
                "path": p_db.to_string_lossy(),
                "primary": true,
                "mode": "rw",
                "store_uid": p_uid,
            },
            "archive": {
                "path": ro_db.to_string_lossy(),
                "socket": sock.to_string_lossy(),
                "primary": false,
                "mode": "ro",
                "store_uid": ro_uid,
                "principal": "human:alice",
            },
        }),
    );
    let alias_ro_err = call_tool(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "store": "archive", "change_ref": "patch:uncached" }),
        0,
        alias_trusted,
    )
    .await
    .expect_err("turn=0 canonical alias uncached snapshot on ro denied");
    assert!(alias_ro_err.contains("mode=ro"), "{alias_ro_err}");

    // 3. HostDirect ([plugins.diff].store_id = ro_db) still routes through host-direct guards.
    let mut hd_cfg = diff_cfg;
    hd_cfg["store_id"] = json!(ro_db.to_string_lossy());
    let (mut hd_child, hd_peer) =
        spawn_diff(&sock, None, &p_db.to_string_lossy(), Some(&cfg_path), hd_cfg).await;
    let hd_snap = call_tool(
        &hd_peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:cached" }),
        0,
        human_trusted.clone(),
    )
    .await
    .expect("HostDirect cached snapshot succeeds");
    assert_eq!(hd_snap["title"], "Cached");
    let hd_ro_err = call_tool(
        &hd_peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:uncached" }),
        0,
        human_trusted,
    )
    .await
    .expect_err("HostDirect uncached snapshot on ro denied");
    assert!(hd_ro_err.contains("mode=ro"), "{hd_ro_err}");
    let _ = hd_peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    hd_peer.close();
    let _ = hd_child.wait().await;

    std::fs::write(
        &cfg_path,
        format!(
            "[[stores]]\nalias = \"personal\"\npath = {:?}\nprimary = true\nmode = \"rw\"\n\
             [[stores]]\nalias = \"archive\"\npath = {:?}\nmode = \"ro\"\nstore_uid = {:?}\n",
            p_db.to_string_lossy(),
            ro_db.to_string_lossy(),
            wrong_uid
        ),
    )
    .unwrap();
    let uid_err = peer
        .call(
            METHOD_DIFF_LIST,
            json!({ "store": ro_link.to_string_lossy() }),
            Some(Duration::from_secs(5)),
            None,
        )
        .await
        .expect_err("direct path mismatched store_uid denied");
    assert!(uid_err.message.contains("store_uid mismatch"), "{}", uid_err.message);
    assert_eq!(ro_store.head_seq().unwrap(), ro_seq);
    assert!(!jj_log.exists(), "fake-jj must not run on guarded ro host RPCs");

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = child.wait().await;
    srv.abort();
}

fn find_diff_host_bin() -> PathBuf {
    let name = "diff_host_bin";
    let absolutize = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    if let Ok(exe) = std::env::current_exe() {
        for dir in exe.ancestors().skip(1).take(6) {
            for cand in [dir.join(name), dir.join("examples").join(name)] {
                if cand.is_file() {
                    return absolutize(cand);
                }
            }
        }
    }
    if let Ok(td) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![PathBuf::from(td)];
        while let Some(dir) = stack.pop() {
            if let Ok(rd) = std::fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
                        return absolutize(p);
                    }
                }
            }
        }
    }
    panic!("could not locate {name} binary");
}

#[derive(Default)]
struct BridgeCounts {
    reads: AtomicUsize,
    commits: AtomicUsize,
}

fn make_bridged_diff_store() -> impromptu_store::Store {
    let backend: Arc<dyn StoreBackend> = Arc::new(MemoryBackend::new());
    let pw = ProtectedWrites::default().with_rules(ProtectedWritesRules {
        mutable_tag_prefixes: vec!["diff:".into()],
        ..Default::default()
    });
    let hooks = StoreHooks::with_default_policy("diff-bridge", Arc::clone(&backend), pw).unwrap();
    hooks.register_schema_provider(&CoreSchemaProvider(DiffGraphSchemas)).unwrap();
    for sibling in ["task", "task_seq", "blob_ref", "patch"] {
        hooks.register_node_schema(NodeSchema::new(NodeKind::new(sibling).unwrap())).unwrap();
    }
    hooks.set_require_non_empty_edge_kinds(true).unwrap();
    hooks.set_enforce_registered_schemas(true).unwrap();
    impromptu_store::Store::from_backend_unhooked(backend).with_hooks(hooks)
}

fn graph_bridge_registry(store: impromptu_store::Store, counts: Arc<BridgeCounts>) -> RpcRegistry {
    let mut reg = RpcRegistry::new();
    for method in [BRIDGE_METHOD_STORE_READ, BRIDGE_METHOD_STORE_COMMIT] {
        let st = store.clone();
        let counts_c = Arc::clone(&counts);
        reg.register_rpc(method, move |params: Value| {
            let st = st.clone();
            let counts_c = Arc::clone(&counts_c);
            async move {
                if method == BRIDGE_METHOD_STORE_READ {
                    counts_c.reads.fetch_add(1, Ordering::SeqCst);
                } else {
                    counts_c.commits.fetch_add(1, Ordering::SeqCst);
                }
                tokio::task::spawn_blocking(move || {
                    exec_store_bridge_rpc(&st, PLUGIN_NAME, None, method, params)
                })
                .await
                .map_err(|e| {
                    RpcError::new(RpcErrorCode::InternalError, format!("bridge join: {e}"))
                })?
            }
        })
        .unwrap();
    }
    reg
}

const BRIDGE_PATCH: &str = "\
diff --git a/src/lib.rs b/src/lib.rs
index 1111111..2222222 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,3 +1,4 @@ pub fn add
 pub fn add(a: i32, b: i32) -> i32 {
-    a + b
+    // safe
+    a.saturating_add(b)
 }
";

fn sample_bridge_review_delta(
    change_ref: &str,
    provider: &str,
    snap: &ChangeSnapshot,
    anchor: CommentAnchor,
) -> ReviewSyncDelta {
    ReviewSyncDelta {
        schema_version: 1,
        review: ReviewState {
            schema_version: 1,
            change_ref: change_ref.into(),
            provider: provider.into(),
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
            external_id: "br-c1".into(),
            external_thread_id: "br-t1".into(),
            parent_external_id: None,
            anchor,
            body: "Check overflow behavior.".into(),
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
        await_targets: Vec::new(),
        await_reason: None,
        clear_awaits: false,
        attention_truncated: false,
        comments_truncated: false,
        findings_truncated: false,
        next_cursor: None,
        etag: None,
        has_more: false,
        rate_limit: None,
    }
}

fn bridge_hello(
    granted: &[&str],
    target: &str,
    principal: &str,
    cfg: Value,
    config_path: Option<PathBuf>,
) -> Value {
    json!({
        "rpc_version": RPC_VERSION,
        "agent_id": "StOrE",
        "granted": granted,
        "config": cfg,
        "host": HostContext {
            store_target: Some(target.into()),
            principal: Some(principal.into()),
            config_path,
            ..Default::default()
        },
    })
}

async fn assert_bridge_roundtrip_and_unsupported_ops(
    peer: &RpcPeer,
    store: &impromptu_store::Store,
) {
    use impromptu_diff::progress_node_id;

    let snap: ChangeSnapshot = rpc(
        peer,
        METHOD_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:bridge-1", "patch": BRIDGE_PATCH }),
    )
    .await
    .expect("bridged diff/snapshot");
    let fd: FileDiff = rpc(
        peer,
        METHOD_DIFF_FILE,
        json!({ "change_ref": "patch:bridge-1", "path": "src/lib.rs" }),
    )
    .await
    .expect("bridged diff/file");
    assert_eq!(fd.hunks.len(), 1);

    let tour: ChangeTour = rpc(peer, METHOD_DIFF_TOUR, json!({ "change_ref": "patch:bridge-1" }))
        .await
        .expect("bridged diff/tour");
    assert!(tour.coverage.verified);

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
        quote: None,
        quote_sha256: None,
        context_before: Vec::new(),
        context_after: Vec::new(),
    };
    let delta = sample_bridge_review_delta("patch:bridge-1", "patch", &snap, anchor.clone());
    let ing: DiffIngestReviewResp =
        rpc(peer, METHOD_DIFF_INGEST_REVIEW, json!({ "delta": delta }))
            .await
            .expect("bridged diff/ingest_review");
    let cid = ing.upserted_ids[0].clone();

    let rev: DiffReviewResp =
        rpc(peer, METHOD_DIFF_REVIEW, json!({ "change_ref": "patch:bridge-1" }))
            .await
            .expect("bridged diff/review");
    assert_eq!(rev.unresolved_count, 1);

    let re: DiffReanchorResp = rpc(
        peer,
        METHOD_DIFF_REANCHOR,
        json!({ "change_ref": "patch:bridge-1", "comment_ids": [&cid] }),
    )
    .await
    .expect("bridged diff/reanchor");
    assert_eq!(re.resolved.len(), 1);

    let prog: DiffProgressView = rpc(
        peer,
        METHOD_DIFF_PROGRESS,
        json!({
            "change_ref": "patch:bridge-1",
            "last_seen_rev": snap.rev.rev_id,
            "add_reviewed_hashes": [fd.hunks[0].hunk_id],
        }),
    )
    .await
    .expect("bridged diff/progress");
    assert_eq!(prog.principal, "agent:plugin.diff");
    let prog_id = progress_node_id(&snap.change_key, "agent:plugin.diff");
    assert_eq!(store.node_get(&prog_id).unwrap().unwrap().owner, "agent:plugin.diff");

    let _: DiffReplyResp = rpc(
        peer,
        METHOD_DIFF_REPLY,
        json!({ "comment_id": &cid, "body": "Switched to saturating_add." }),
    )
    .await
    .expect("bridged diff/reply");
    let _: DiffAddressedResp = rpc(
        peer,
        METHOD_DIFF_ADDRESSED,
        json!({
            "comment_id": &cid,
            "task_id": "task-1",
            "from_rev": snap.rev.rev_id,
            "to_rev": "r2",
            "to_snapshot_hash": "snap_r2_distinct",
            "summary": "Handled in patch.",
        }),
    )
    .await
    .expect("bridged diff/addressed");

    let list: DiffListResp =
        rpc(peer, METHOD_DIFF_LIST, json!({})).await.expect("bridged diff/list");
    assert!(!list.page.items.is_empty());

    // Human-only resolve of human-authored action comment fails closed under agent:plugin.diff.
    let res_err = rpc::<DiffResolveResp>(
        peer,
        METHOD_DIFF_RESOLVE,
        json!({ "comment_id": &cid, "resolved": true }),
    )
    .await
    .expect_err("non-human bridged resolve must fail closed");
    assert_eq!(res_err.code, RpcErrorCode::Forbidden.code(), "{res_err:?}");

    // submit_review on external comment is Forbidden; note-only draft fails closed on reserve_op.
    let sub_ext_err = rpc::<DiffSubmitReviewResp>(
        peer,
        METHOD_DIFF_SUBMIT_REVIEW,
        json!({
            "change_ref": "patch:bridge-1",
            "client_op_id": "op-br-ext",
            "selected_comments": [{ "comment_id": &cid, "user_intent": "Fix" }],
        }),
    )
    .await
    .expect_err("bridged submit_review on external comment must be Forbidden");
    assert_eq!(sub_ext_err.code, RpcErrorCode::Forbidden.code(), "{sub_ext_err:?}");

    let sub_note_err = rpc::<DiffSubmitReviewResp>(
        peer,
        METHOD_DIFF_SUBMIT_REVIEW,
        json!({
            "change_ref": "patch:bridge-1",
            "client_op_id": "op-br-note",
            "drafts": [{
                "anchor": anchor,
                "body": "FYI note",
                "kind": "note",
                "spawn_task": false,
            }],
        }),
    )
    .await
    .expect_err("bridged submit_review must fail closed without reserve_op");
    assert!(
        sub_note_err.message.contains("op reservation is not supported"),
        "{}",
        sub_note_err.message
    );

    // patch:blob:<sha256> capture fails closed without file_action on BridgeStoreBackend.
    let sha = sha256_hex(BRIDGE_PATCH.as_bytes());
    let blob_err = rpc::<DiffCaptureResp>(
        peer,
        METHOD_DIFF_CAPTURE,
        json!({ "change_ref": format!("patch:blob:{sha}"), "patch": BRIDGE_PATCH }),
    )
    .await
    .expect_err("bridged patch:blob capture must fail closed without file_action");
    assert!(blob_err.message.contains("file_action is not supported"), "{}", blob_err.message);
}

#[cfg(unix)]
#[tokio::test]
async fn standalone_oop_diff_bridge_roundtrip_and_fail_closed_matrix() {
    use impromptu_core::state::{Caller, NodePutReq, TRUSTED_TURN_STORE};
    use impromptu_core::tool::trust::TRUSTED_STORES_KEY;
    use impromptu_diff::{snapshot_node_id, DiffCaptureReq, DiffEngine, TOOL_DIFF_PROGRESS};
    use m1_3f_diff_support::{call_tool, write_fake_jj};

    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let jj_bin = tmp.path().join("fake-jj");
    let jj_log = tmp.path().join("jj.log");
    write_fake_jj(&jj_bin, &jj_log);
    let diff_cfg = json!({ "repo_root": repo.to_string_lossy(), "jj_bin": jj_bin.to_string_lossy() });

    let store = make_bridged_diff_store();
    let alice = Caller::human("alice").unwrap();
    let seeded = DiffEngine::new(store.as_hooked_backend())
        .capture(
            &alice,
            &DiffCaptureReq {
                store: None,
                change_ref: "patch:cached".into(),
                patch: Some(BRIDGE_PATCH.into()),
                title: Some("Alice cached".into()),
                label: None,
                include_untracked: None,
            },
        )
        .unwrap();
    let cached_snap_id = snapshot_node_id(&seeded.change_key);
    assert_eq!(store.node_get(&cached_snap_id).unwrap().unwrap().owner, "human:alice");
    store
        .node_put(
            &alice,
            NodePutReq {
                id: Some("uncached".into()),
                tags: vec!["patch".into()],
                body: json!({ "title": "Uncached", "patch": BRIDGE_PATCH }),
                expected_version: None,
            },
        )
        .unwrap();

    let counts = Arc::new(BridgeCounts::default());
    let bin = find_diff_bin().expect("locate standalone impromptu-diff binary");
    let mut child = Command::new(&bin)
        .env_remove(STORE_SOCKET_ENV)
        .env_remove("IMP_STORE_TARGET")
        .env_remove("IMP_STORE_PATH")
        .env_remove("IMP_CONFIG_PATH")
        .env_remove("IMP_PRINCIPAL")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn standalone impromptu-diff");
    let peer = RpcPeer::spawn(
        BufReader::new(child.stdout.take().unwrap()),
        child.stdin.take().unwrap(),
        graph_bridge_registry(store.clone(), Arc::clone(&counts)),
    );

    // 1. Invalid principal fails hello; noop target stays storeless with zero bridge RPCs.
    let bad_hello = rpc::<HelloReply>(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools", "graph.read"], "memory", "bogus:id", json!({}), None),
    )
    .await
    .expect_err("invalid principal must fail hello");
    assert_eq!(bad_hello.code, RpcErrorCode::InvalidParams.code(), "{bad_hello:?}");

    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools", "graph.read", "graph.write"], "noop", "StOrE", json!({}), None),
    )
    .await
    .expect("noop hello filters case-insensitive store principal");
    let noop_err = rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({}))
        .await
        .expect_err("noop target stays storeless");
    assert!(noop_err.message.contains("requires a Store target"), "{}", noop_err.message);
    assert_eq!(counts.reads.load(Ordering::SeqCst), 0);
    assert_eq!(counts.commits.load(Ordering::SeqCst), 0);

    // 2. Withheld graph.read denies reads; write-only denies writes needing graph.read (0 RPCs).
    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools"], "memory", "human:owner", diff_cfg.clone(), None),
    )
    .await
    .unwrap();
    let no_read = rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({})).await.unwrap_err();
    assert_eq!(no_read.code, RpcErrorCode::Forbidden.code());
    assert!(no_read.message.contains("graph.read"), "{}", no_read.message);

    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools", "graph.write"], "memory", "human:owner", diff_cfg.clone(), None),
    )
    .await
    .unwrap();
    let wo_err = rpc::<DiffCaptureResp>(
        &peer,
        METHOD_DIFF_CAPTURE,
        json!({ "change_ref": "patch:nope", "patch": BRIDGE_PATCH }),
    )
    .await
    .unwrap_err();
    assert_eq!(wo_err.code, RpcErrorCode::Forbidden.code());
    assert!(wo_err.message.contains("graph.read"), "{}", wo_err.message);
    assert_eq!(counts.reads.load(Ordering::SeqCst), 0);
    assert_eq!(counts.commits.load(Ordering::SeqCst), 0);

    // 3. Read-only grant (graph.read without graph.write): cached reads pass, uncached/jj/writes
    //    fail closed with Forbidden before spawning fake-jj.
    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools", "graph.read"], "memory", "human:owner", diff_cfg.clone(), None),
    )
    .await
    .unwrap();
    assert_eq!(counts.reads.load(Ordering::SeqCst), 0, "hello must do zero Store I/O");
    let _: ChangeSnapshot =
        rpc(&peer, METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "patch:cached" }))
            .await
            .expect("cached snapshot allowed with graph.read only");
    let _: FileDiff = rpc(
        &peer,
        METHOD_DIFF_FILE,
        json!({ "change_ref": "patch:cached", "path": "src/lib.rs" }),
    )
    .await
    .expect("cached file allowed with graph.read only");
    for (method, body) in [
        (METHOD_DIFF_CAPTURE, json!({ "change_ref": "patch:nope", "patch": BRIDGE_PATCH })),
        (METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "patch:uncached" })),
        (METHOD_DIFF_SNAPSHOT, json!({ "change_ref": "jj:@" })),
        (METHOD_DIFF_FILE, json!({ "change_ref": "patch:uncached", "path": "src/lib.rs" })),
        (METHOD_DIFF_FILE, json!({ "change_ref": "jj:@", "path": "src/greet.rs" })),
    ] {
        let err = peer
            .call(method, body.clone(), Some(Duration::from_secs(5)), None)
            .await
            .expect_err("write or cache-miss without graph.write must fail closed");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{method} {body}: {err:?}");
        assert!(err.message.contains("graph.write"), "{method} {body}: {}", err.message);
    }
    assert!(!jj_log.exists(), "fake-jj must not run when graph.write is withheld");
    assert_eq!(counts.commits.load(Ordering::SeqCst), 0);

    // 4. Full grants: round-trip RPCs, preserve cross-owner snapshot owner, and fail closed on
    //    explicit store, turn_store/stores, and delegated caller.
    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(
            &["tools", "events.emit", "graph.read", "graph.write"],
            "memory",
            "human:owner",
            diff_cfg,
            None,
        ),
    )
    .await
    .unwrap();
    assert_bridge_roundtrip_and_unsupported_ops(&peer, &store).await;

    // Cross-owner snapshot update over the bridge preserves human:alice via OMITTED_ACTOR.
    let updated_cap: DiffCaptureResp = rpc(
        &peer,
        METHOD_DIFF_CAPTURE,
        json!({
            "change_ref": "patch:cached",
            "patch": BRIDGE_PATCH.replace("// safe", "// safe v2"),
            "title": "Updated title",
            "label": "v2",
        }),
    )
    .await
    .expect("cross-owner snapshot capture");
    assert!(updated_cap.created, "distinct patch must commit a new snapshot revision");
    let updated_node = store.node_get(&cached_snap_id).unwrap().unwrap();
    assert!(updated_node.version > 1);
    assert_eq!(updated_node.owner, "human:alice");

    let secret_uri = "postgres://alice:s3cr3t@db.example/app";
    for bad_store in ["archive", secret_uri] {
        let err = rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({ "store": bad_store }))
            .await
            .expect_err("explicit store must fail closed in bridged mode");
        assert_eq!(err.code, RpcErrorCode::Forbidden.code(), "{err:?}");
        assert!(!err.message.contains("s3cr3t"), "leaked password: {}", err.message);
    }

    let seq_before = store.head_seq().unwrap();
    let ts_err = call_tool(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:cached" }),
        1,
        BTreeMap::from([(TRUSTED_TURN_STORE.into(), json!({ "origin_alias": "team" }))]),
    )
    .await
    .expect_err("trusted turn_store must fail closed in bridged mode");
    assert!(ts_err.contains("permission denied:"), "{ts_err}");
    let stores_err = call_tool(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:cached" }),
        1,
        BTreeMap::from([(TRUSTED_STORES_KEY.into(), json!({ "default": {} }))]),
    )
    .await
    .expect_err("trusted stores must fail closed in bridged mode");
    assert!(stores_err.contains("permission denied:"), "{stores_err}");
    for (args, turn) in [
        (json!({ "change_ref": "patch:cached", "last_seen_rev": "r1" }), 0),
        (json!({ "store": "memory", "change_ref": "patch:cached", "last_seen_rev": "r1" }), 0),
    ] {
        let del_err = call_tool(
            &peer,
            TOOL_DIFF_PROGRESS,
            args,
            turn,
            BTreeMap::from([("caller".into(), json!("human:alice"))]),
        )
        .await
        .expect_err("delegated caller must fail closed in bridged mode");
        assert!(del_err.contains("permission denied:"), "{del_err}");
    }
    assert_eq!(store.head_seq().unwrap(), seq_before);
    let _ = call_tool(
        &peer,
        TOOL_DIFF_SNAPSHOT,
        json!({ "change_ref": "patch:cached" }),
        1,
        BTreeMap::new(),
    )
    .await
    .expect("unscoped bridged tools/call succeeds");

    // 5. config/reload changing store_id fails closed; re-hello to noop clears cached engine.
    let _: ConfigReloadResult = rpc(
        &peer,
        METHOD_CONFIG_RELOAD,
        json!({ "config": { "store_id": secret_uri } }),
    )
    .await
    .unwrap();
    let reload_err = rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({})).await.unwrap_err();
    assert_eq!(reload_err.code, RpcErrorCode::Forbidden.code(), "{reload_err:?}");
    assert!(!reload_err.message.contains("s3cr3t"), "{}", reload_err.message);

    let reads_before = counts.reads.load(Ordering::SeqCst);
    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(&["tools", "graph.read", "graph.write"], "noop", "agent:bot", json!({}), None),
    )
    .await
    .unwrap();
    assert!(rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({})).await.is_err());
    assert_eq!(counts.reads.load(Ordering::SeqCst), reads_before);

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = child.wait().await;
}

#[tokio::test]
async fn duplex_bridge_single_thread_roundtrip_and_standalone_config_guards() {
    let tmp = TempDir::new().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    let store = make_bridged_diff_store();
    let uid = store.sync_meta().unwrap().store_uid;
    let counts = Arc::new(BridgeCounts::default());

    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (s_rd, s_wr) = tokio::io::split(s_io);
    let (c_rd, c_wr) = tokio::io::split(c_io);
    let srv = tokio::spawn(async move {
        run_plugin_io_with_env(s_rd, s_wr, &BTreeMap::new()).await.unwrap();
    });
    let peer = RpcPeer::spawn(
        BufReader::new(c_rd),
        c_wr,
        graph_bridge_registry(store.clone(), Arc::clone(&counts)),
    );

    let _: HelloReply = rpc(
        &peer,
        METHOD_PLUGIN_HELLO,
        bridge_hello(
            &["tools", "events.emit", "graph.read", "graph.write"],
            "memory",
            "agent:worker",
            json!({}),
            Some(cfg_path.clone()),
        ),
    )
    .await
    .unwrap();
    assert_eq!(counts.reads.load(Ordering::SeqCst), 0);
    assert_bridge_roundtrip_and_unsupported_ops(&peer, &store).await;

    // Standalone config parsing enforces mode=ro and pinned store_uid on [stores.<alias>].
    std::fs::write(
        &cfg_path,
        format!(
            "[stores.primary]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\nstore_uid = {uid:?}\n"
        ),
    )
    .unwrap();
    let _: DiffListResp = rpc(&peer, METHOD_DIFF_LIST, json!({})).await.expect("ro read ok");
    let ro_err = rpc::<DiffCaptureResp>(
        &peer,
        METHOD_DIFF_CAPTURE,
        json!({ "change_ref": "patch:ro-nope", "patch": BRIDGE_PATCH }),
    )
    .await
    .unwrap_err();
    assert_eq!(ro_err.code, RpcErrorCode::Forbidden.code());
    assert!(ro_err.message.contains("mode=ro"), "{}", ro_err.message);

    std::fs::write(
        &cfg_path,
        "[stores.primary]\npath = \"memory\"\nprimary = true\nmode = \"ro\"\nstore_uid = \"00000000000000000000000000000000\"\n",
    )
    .unwrap();
    let uid_err = rpc::<DiffListResp>(&peer, METHOD_DIFF_LIST, json!({})).await.unwrap_err();
    assert!(uid_err.message.contains("store_uid mismatch"), "{}", uid_err.message);

    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, json!({})).await;
    peer.close();
    let _ = srv.await;
}

#[test]
fn transient_turn_ro_open_is_not_cached_across_turns() {
    use impromptu_core::plugin::HelloParams;
    use impromptu_core::state::{
        Caller, PluginStoreHost, PrimaryStoreConfigMeta, ResolvedTurnChoice, StoreAccessKind,
        StoreTarget, TurnRouteRequest,
    };
    use impromptu_core::{Context, Input};
    use impromptu_diff::DiffStoreSlot;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    struct RecordingHost {
        ro_opens: AtomicUsize,
        rw_opens: AtomicUsize,
        next_ro: AtomicBool,
    }

    impl PluginStoreHost for RecordingHost {
        fn in_memory_backend(&self) -> Arc<dyn StoreBackend> {
            Arc::new(MemoryBackend::new())
        }
        fn open_from_config(
            &self,
            _target: &StoreTarget,
            _cfg_path: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.rw_opens.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(MemoryBackend::new()))
        }
        fn open_from_config_with_socket(
            &self,
            target: &StoreTarget,
            cfg_path: Option<&Path>,
            _store_socket: Option<&Path>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.open_from_config(target, cfg_path)
        }
        fn open_primary_read_only(
            &self,
            _alias: &str,
            _target: &StoreTarget,
            _opts: &TurnRouteRequest<'_>,
        ) -> Result<Arc<dyn StoreBackend>, String> {
            self.ro_opens.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(MemoryBackend::new()))
        }
        fn load_primary_store_config(
            &self,
            _cfg_path: Option<&Path>,
            _primary_target: Option<&StoreTarget>,
        ) -> Result<PrimaryStoreConfigMeta, String> {
            Ok(PrimaryStoreConfigMeta::default())
        }
        fn has_scoped_router(&self, _ctx: &Context) -> bool {
            false
        }
        fn resolve_turn_store(
            &self,
            _requested_store: Option<&str>,
            _inp: Option<&Input>,
            _access: StoreAccessKind,
            opts: &TurnRouteRequest<'_>,
        ) -> Result<ResolvedTurnChoice, String> {
            let write_deny = self
                .next_ro
                .load(Ordering::SeqCst)
                .then(|| "permission denied: ro turn".to_string());
            Ok(ResolvedTurnChoice::Primary {
                alias: "default".into(),
                caller: opts.fallback_caller.clone(),
                pinned_uid: None,
                role: None,
                write_deny,
            })
        }
    }

    let host = Arc::new(RecordingHost {
        ro_opens: AtomicUsize::new(0),
        rw_opens: AtomicUsize::new(0),
        next_ro: AtomicBool::new(true),
    });
    let slot =
        DiffStoreSlot::default().with_store_host(Arc::clone(&host) as Arc<dyn PluginStoreHost>);
    let hello: HelloParams = serde_json::from_value(bridge_hello(
        &["tools"],
        "memory",
        "agent:worker",
        json!({}),
        None,
    ))
    .unwrap();
    slot.configure_from_hello(&hello, true).unwrap();

    // Two transient RO turns must each open fresh (never cached).
    let (ro1, c1) = slot.engine_for_turn(None, None, StoreAccessKind::Read).unwrap();
    let (ro2, _) = slot.engine_for_turn(None, None, StoreAccessKind::Read).unwrap();
    assert_eq!(c1, Caller::agent("worker").unwrap());
    assert!(!Arc::ptr_eq(&ro1, &ro2));
    assert_eq!(host.ro_opens.load(Ordering::SeqCst), 2);
    assert_eq!(host.rw_opens.load(Ordering::SeqCst), 0);

    // Subsequent RW turn opens once and is cached until store_id reload or re-hello.
    host.next_ro.store(false, Ordering::SeqCst);
    let (rw1, _) = slot.engine_for_turn(None, None, StoreAccessKind::Write).unwrap();
    let (rw2, _) = slot.engine_for_turn(None, None, StoreAccessKind::Write).unwrap();
    assert!(Arc::ptr_eq(&rw1, &rw2));
    assert_eq!(host.rw_opens.load(Ordering::SeqCst), 1);

    slot.reload_config(&json!({ "store_id": "default" }), None, true).unwrap();
    let (rw3, _) = slot.engine_for_turn(None, None, StoreAccessKind::Write).unwrap();
    assert!(!Arc::ptr_eq(&rw1, &rw3));
    assert_eq!(host.rw_opens.load(Ordering::SeqCst), 2);

    slot.configure_from_hello(&hello, true).unwrap();
    let (rw4, _) = slot.engine_for_turn(None, None, StoreAccessKind::Write).unwrap();
    assert!(!Arc::ptr_eq(&rw3, &rw4));
    assert_eq!(host.rw_opens.load(Ordering::SeqCst), 3);
}
