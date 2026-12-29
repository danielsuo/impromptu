//! Shared multi-backend conformance and Store API-surface parity tests.
//!
//! Runs under both `--no-default-features` (`MemoryBackend`, `NoopBackend`,
//! `RpcStoreBackend` over memory, and contract/manifest parity) and
//! `--features sqlite` (adding `SqliteBackend` file + `:memory:` and
//! `RpcStoreBackend` over SQLite). `SessionScopedBackend` runs the same harness
//! directly inside `rpc_server::auth::session_scoped_backend_tests`.

use impromptu_core::plugin::{plugin_spec_from_manifest_toml, Capability, PluginPolicyConfig};
use impromptu_store::conformance::{
    assert_snapshot_parity, run_conformance, run_conformance_with_clock,
    run_op_dedupe_limits_conformance, BackendCapabilities, CONFORMANCE_INITIAL_CLOCK_MS,
};
use impromptu_store::rpc::{store_host_methods, store_methods, StoreOpenParams};
use impromptu_store::rpc_server::{
    connect_in_process_authenticated_for_test, connect_in_process_for_test, store_method_auth_tier,
    MemoryStoreServerOpener, StoreMethodAuthTier, StoreServerAuth, StoreSessionAuth,
    STORE_METHOD_AUTH_TIERS,
};
use impromptu_store::{
    mint_store_auth_token, MemoryBackend, NoopBackend, StoreBackend, StoreExportRequest,
    StoreRouter,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

fn memory_caps() -> BackendCapabilities {
    BackendCapabilities {
        persistent: true,
        has_path: false,
        is_distributed: false,
        is_remote_rpc: false,
        dynamic_table_ddl: true,
        commit_dedupe: true,
        op_reservation: true,
        prune_events: true,
        deleted_node_tags: true,
        advance_after_cursor: true,
        simulate_scratch: true,
        file_action: true,
        open_sibling: true,
        drop_table: true,
        table_revs: true,
        export: true,
        isolate_edge_kind: true,
        push_watch_filter: true,
    }
}

fn rpc_caps(has_path: bool) -> BackendCapabilities {
    BackendCapabilities {
        persistent: true,
        has_path,
        is_distributed: false,
        is_remote_rpc: true,
        dynamic_table_ddl: true,
        commit_dedupe: true,
        op_reservation: true,
        prune_events: true,
        deleted_node_tags: false,
        advance_after_cursor: false,
        simulate_scratch: true,
        file_action: true,
        open_sibling: true,
        drop_table: true,
        table_revs: true,
        export: true,
        isolate_edge_kind: true,
        push_watch_filter: true,
    }
}

fn noop_caps() -> BackendCapabilities {
    BackendCapabilities {
        persistent: false,
        has_path: false,
        is_distributed: false,
        is_remote_rpc: false,
        dynamic_table_ddl: false,
        commit_dedupe: false,
        op_reservation: false,
        prune_events: false,
        deleted_node_tags: false,
        advance_after_cursor: false,
        simulate_scratch: false,
        file_action: false,
        open_sibling: false,
        drop_table: false,
        table_revs: false,
        export: false,
        isolate_edge_kind: false,
        push_watch_filter: false,
    }
}

fn run_memory_reference() -> impromptu_store::conformance::ConformanceReport {
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let backend: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    run_conformance_with_clock(backend, memory_caps(), Some(&clock))
        .expect("MemoryBackend conformance")
}

#[test]
fn memory_noop_and_rpc_memory_conformance_parity() {
    let mem = run_memory_reference();
    assert!(!mem.exercised_sections.is_empty());

    let noop_clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let nc = Arc::clone(&noop_clock);
    let noop: Arc<dyn StoreBackend> =
        Arc::new(NoopBackend::new().with_clock(Arc::new(move || nc.load(Ordering::SeqCst))));
    let noop_rep = run_conformance_with_clock(noop, noop_caps(), Some(&noop_clock))
        .expect("NoopBackend conformance");
    assert_eq!(noop_rep.snapshot.head_seq, 0);

    let rpc_mem: Arc<dyn StoreBackend> = Arc::new(
        connect_in_process_for_test(
            Arc::new(MemoryStoreServerOpener),
            StoreOpenParams {
                target: "memory".into(),
                ..Default::default()
            },
        )
        .expect("connect rpc memory"),
    );
    let rpc_rep = run_conformance(rpc_mem, rpc_caps(false)).expect("RpcStoreBackend(memory)");
    assert_snapshot_parity("memory", &mem.snapshot, "rpc(memory)", &rpc_rep.snapshot)
        .expect("memory vs rpc(memory) snapshot parity");
}

#[test]
fn memory_op_dedupe_limits_conformance() {
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let mem = MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    run_op_dedupe_limits_conformance(
        &mem,
        &clock,
        |lim| mem.set_dedupe_limits(lim),
        || Ok(mem.op_dedupe_len()),
    )
    .expect("MemoryBackend OpDedupeLimits conformance");
}

#[test]
fn false_capability_claims_fail_closed_instead_of_skipping() {
    // Claiming `open_sibling: false` or `export: false` on a backend that
    // actually implements them must fail so stale exclusions cannot hide.
    for (label, mutate) in [
        (
            "open_sibling",
            (|c: &mut BackendCapabilities| c.open_sibling = false) as fn(&mut _),
        ),
        (
            "export",
            (|c: &mut BackendCapabilities| c.export = false) as fn(&mut _),
        ),
        (
            "commit_dedupe",
            (|c: &mut BackendCapabilities| c.commit_dedupe = false) as fn(&mut _),
        ),
        (
            "drop_table",
            (|c: &mut BackendCapabilities| c.drop_table = false) as fn(&mut _),
        ),
        (
            "table_revs",
            (|c: &mut BackendCapabilities| c.table_revs = false) as fn(&mut _),
        ),
        (
            "prune_events",
            (|c: &mut BackendCapabilities| c.prune_events = false) as fn(&mut _),
        ),
    ] {
        let mut caps = memory_caps();
        mutate(&mut caps);
        let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
        let c = Arc::clone(&clock);
        let mem: Arc<dyn StoreBackend> =
            Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
        let err = run_conformance_with_clock(mem, caps, Some(&clock)).expect_err(&format!(
            "expected failure when {label}=false on MemoryBackend"
        ));
        assert!(err.contains(label), "unexpected error for {label}: {err}");
    }
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_and_rpc_sqlite_conformance_parity() {
    use impromptu_store::{SqliteBackend, SqliteStoreOpener};

    let mem = run_memory_reference();

    // File-backed SQLite reference backend.
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("store.db");
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let sq_file: Arc<dyn StoreBackend> = Arc::new(
        SqliteBackend::open(&db_path)
            .expect("open sqlite file")
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst))),
    );
    let mut sq_file_caps = memory_caps();
    sq_file_caps.has_path = true;
    let sq_file_rep = run_conformance_with_clock(sq_file, sq_file_caps, Some(&clock))
        .expect("SqliteBackend(file) conformance");
    assert_snapshot_parity(
        "memory",
        &mem.snapshot,
        "sqlite(file)",
        &sq_file_rep.snapshot,
    )
    .expect("memory vs sqlite(file) parity");

    // In-memory SQLite reference backend.
    let c2 = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c2c = Arc::clone(&c2);
    let sq_mem: Arc<dyn StoreBackend> = Arc::new(
        SqliteBackend::open_in_memory()
            .expect("open sqlite memory")
            .with_clock(Arc::new(move || c2c.load(Ordering::SeqCst))),
    );
    let sq_mem_rep = run_conformance_with_clock(sq_mem, memory_caps(), Some(&c2))
        .expect("SqliteBackend(memory) conformance");
    assert_snapshot_parity(
        "memory",
        &mem.snapshot,
        "sqlite(memory)",
        &sq_mem_rep.snapshot,
    )
    .expect("memory vs sqlite(memory) parity");

    // RpcStoreBackend over file-backed SQLite.
    let rpc_dir = tempfile::tempdir().expect("rpc tempdir");
    let rpc_db = rpc_dir.path().join("store.db");
    let rpc_sq: Arc<dyn StoreBackend> = Arc::new(
        connect_in_process_for_test(
            Arc::new(SqliteStoreOpener),
            StoreOpenParams {
                target: rpc_db.to_string_lossy().into_owned(),
                ..Default::default()
            },
        )
        .expect("connect rpc sqlite"),
    );
    let rpc_sq_rep = run_conformance(rpc_sq, rpc_caps(true)).expect("RpcStoreBackend(sqlite)");
    assert_snapshot_parity(
        "sqlite(file)",
        &sq_file_rep.snapshot,
        "rpc(sqlite)",
        &rpc_sq_rep.snapshot,
    )
    .expect("sqlite(file) vs rpc(sqlite) parity");

    // OpDedupeLimits parity on SQLite.
    let c3 = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c3c = Arc::clone(&c3);
    let sq_lim = SqliteBackend::open_in_memory()
        .expect("open sqlite lim")
        .with_clock(Arc::new(move || c3c.load(Ordering::SeqCst)));
    run_op_dedupe_limits_conformance(
        &sq_lim,
        &c3,
        |lim| sq_lim.set_dedupe_limits(lim),
        || sq_lim.op_dedupe_len(),
    )
    .expect("SqliteBackend OpDedupeLimits conformance");
}

#[test]
fn backend_capabilities_does_not_implement_default_or_non_exhaustive() {
    // Compile-time autoref probe: `IsDefault::VALUE` flips to `true` if
    // `BackendCapabilities` ever implements `Default`.
    struct Probe<T>(std::marker::PhantomData<T>);
    trait Fallback {
        const IS_DEFAULT: bool = false;
    }
    impl<T> Fallback for Probe<T> {}
    impl<T: Default> Probe<T> {
        const IS_DEFAULT: bool = true;
    }
    const {
        assert!(Probe::<u8>::IS_DEFAULT, "probe must detect Default types");
        assert!(
            !Probe::<BackendCapabilities>::IS_DEFAULT,
            "BackendCapabilities must not implement Default"
        );
    }

    let src = include_str!("../src/conformance.rs");
    let idx = src
        .find("pub struct BackendCapabilities")
        .expect("BackendCapabilities definition");
    let header = &src[idx.saturating_sub(200)..idx];
    assert!(
        !header.contains("\n#[non_exhaustive]"),
        "BackendCapabilities must not be #[non_exhaustive]"
    );
}

#[test]
fn store_router_tool_decls_match_plugin_toml_and_group_manifest() {
    let manifest_raw = include_str!("../plugin.toml");
    let policy = PluginPolicyConfig {
        grant_manifest: true,
        ..Default::default()
    };
    let spec = plugin_spec_from_manifest_toml(
        "store",
        manifest_raw,
        Path::new(".").to_path_buf(),
        &policy,
    )
    .expect("parse packages/store/plugin.toml");
    assert!(spec.allowed.0.contains(&Capability::Tools));
    assert!(spec.allowed.0.contains(&Capability::Skills));
    assert_eq!(spec.contracts.get("store").copied(), Some(1));

    let decls = StoreRouter::tool_decls();
    let decl_map: BTreeMap<&str, _> = decls.iter().map(|t| (t.name.as_str(), t)).collect();
    let toml_map: BTreeMap<&str, _> = spec.tools.iter().map(|t| (t.name.as_str(), t)).collect();
    assert_eq!(
        decl_map.keys().collect::<Vec<_>>(),
        toml_map.keys().collect::<Vec<_>>(),
        "StoreRouter::tool_decls() must match plugin.toml [[tools]] 1:1"
    );
    for (name, toml_t) in &toml_map {
        let live_t = decl_map[name];
        assert_eq!(toml_t.door, live_t.door, "door drift for {name}");
        assert_eq!(
            StoreRouter::tool_door(name).map(|d| d.as_str()),
            toml_t.door.as_deref(),
            "StoreRouter::tool_door drift for {name}"
        );
        assert_eq!(
            toml_t.description, live_t.description,
            "description drift for {name}"
        );
        let mut norm_live = live_t.parameters.clone();
        if let Some(props) = norm_live
            .get_mut("properties")
            .and_then(|v| v.as_object_mut())
        {
            for prop in props.values_mut() {
                if let Some(obj) = prop.as_object_mut() {
                    if obj.get("default") == Some(&serde_json::Value::Null) {
                        obj.remove("default");
                    }
                }
            }
        }
        assert_eq!(
            toml_t.parameters, norm_live,
            "parameter schema drift for {name}"
        );
    }

    let client_group = spec
        .groups
        .iter()
        .find(|g| g.name == "store_client")
        .expect("store_client group in plugin.toml");
    let group_tools: BTreeSet<&str> = client_group.tools.iter().map(String::as_str).collect();
    let decl_names: BTreeSet<&str> = decl_map.keys().copied().collect();
    assert_eq!(
        group_tools, decl_names,
        "store_client group tools must match StoreRouter::tool_decls()"
    );
}

fn parse_matrix_rpc_methods(raw: &str) -> BTreeMap<String, (String, String)> {
    let mut in_section = false;
    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            in_section = t == "[rpc_methods]";
            continue;
        }
        if !in_section {
            continue;
        }
        let field = |key: &str| -> String {
            let needle = format!("{key} = \"");
            let start = t
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {key} in: {t}"))
                + needle.len();
            let end = t[start..].find('"').expect("closing quote") + start;
            t[start..end].to_string()
        };
        let wire = field("wire");
        let surface = field("surface");
        let auth = field("auth");
        assert!(
            out.insert(wire.clone(), (surface, auth)).is_none(),
            "duplicate wire {wire}"
        );
    }
    out
}

#[test]
fn rpc_method_catalog_auth_tiers_and_contract_matrix_match() {
    let backend_methods: BTreeSet<String> = store_methods().into_iter().map(|m| m.method).collect();
    let host_methods: BTreeSet<String> =
        store_host_methods().into_iter().map(|m| m.method).collect();
    assert!(
        backend_methods.is_disjoint(&host_methods),
        "store_methods and store_host_methods must be disjoint"
    );

    let mut auth_map = BTreeMap::new();
    for (wire, tier) in STORE_METHOD_AUTH_TIERS {
        assert!(
            auth_map.insert((*wire).to_string(), *tier).is_none(),
            "duplicate STORE_METHOD_AUTH_TIERS entry for {wire}"
        );
        assert_eq!(store_method_auth_tier(wire), Some(*tier));
    }

    let matrix = parse_matrix_rpc_methods(include_str!("../verifiers/contract_matrix.toml"));
    let all_live: BTreeSet<String> = backend_methods.union(&host_methods).cloned().collect();
    assert_eq!(
        auth_map.keys().cloned().collect::<BTreeSet<_>>(),
        all_live,
        "STORE_METHOD_AUTH_TIERS must cover store_methods + store_host_methods 1:1"
    );
    assert_eq!(
        matrix.keys().cloned().collect::<BTreeSet<_>>(),
        all_live,
        "contract_matrix.toml [rpc_methods] must cover all live store/* RPCs 1:1"
    );
    for (wire, (surface, auth)) in &matrix {
        let tier = auth_map[wire];
        assert_eq!(tier.as_str(), auth.as_str(), "auth tier drift for {wire}");
        match surface.as_str() {
            "backend" => {
                assert!(
                    backend_methods.contains(wire),
                    "{wire} missing from store_methods()"
                );
                assert_ne!(tier, StoreMethodAuthTier::HostBridge);
            }
            "host_bridge" => {
                assert!(
                    host_methods.contains(wire),
                    "{wire} missing from store_host_methods()"
                );
                assert_eq!(tier, StoreMethodAuthTier::HostBridge);
            }
            other => panic!("unknown surface '{other}' for {wire}"),
        }
    }

    // Fail-closed baseline enforcement on unknown and host-bridge methods, plus
    // scoped-principal rejection of admin-only store/export over RPC.
    let secret = [7u8; 32];
    let server_auth = StoreServerAuth::with_secret(secret, None).with_primary_target("memory");
    let unauth = StoreSessionAuth::new(server_auth.clone());
    assert!(unauth.require_method_auth("store/does_not_exist").is_err());
    assert!(unauth.require_method_auth("store/table_get").is_err());
    assert!(unauth.require_method_auth("store/export").is_err());
    assert!(unauth.require_method_auth("store/events_page").is_err());
    assert!(unauth.require_method_auth("store/table_revs").is_err());
    assert!(unauth.require_method_auth("store/watch").is_err());
    assert!(unauth.require_method_auth("store/commit").is_err());

    let unarmed = StoreSessionAuth::new(StoreServerAuth::unarmed());
    assert!(unarmed.require_method_auth("store/does_not_exist").is_err());
    assert!(unarmed.require_method_auth("store/table_get").is_err());
    assert!(unarmed.require_method_auth("store/export").is_ok());

    let tok = mint_store_auth_token(&secret, None, "agent:alpha").expect("mint token");
    let scoped_rpc = connect_in_process_authenticated_for_test(
        Arc::new(MemoryStoreServerOpener),
        server_auth,
        Some(tok),
        StoreOpenParams {
            target: "memory".into(),
            ..Default::default()
        },
    )
    .expect("connect scoped rpc");
    let err = scoped_rpc
        .export(StoreExportRequest::Manifest {
            include_blobs: false,
        })
        .expect_err("scoped principal must not call store/export");
    assert!(err.contains("permission denied"), "unexpected err: {err}");
}

#[test]
fn store_wire_orm_and_backend_share_canonical_core_state_type_ids() {
    use impromptu_core::state as cs;
    use impromptu_store as st;
    use std::any::TypeId;

    macro_rules! assert_same_type {
        ($($ty:ident),+ $(,)?) => {
            $(
                assert_eq!(
                    TypeId::of::<st::$ty>(),
                    TypeId::of::<cs::$ty>(),
                    "TypeId mismatch for {}",
                    stringify!($ty),
                );
            )+
        };
    }

    assert_same_type!(
        // 6-primitive & backend wire types
        BlobLocator,
        BlobRef,
        Caller,
        CommitAuthResolver,
        CommitCallerAuth,
        CommitError,
        CommitMeta,
        CommitOp,
        CommitPrivilege,
        CommitProvenance,
        CommitResult,
        Edge,
        EventFilter,
        EventQuery,
        EventsPageQuery,
        EventsPageResult,
        Handle,
        IncomingSummary,
        IncomingSummarySpec,
        IncomingTreeItem,
        IncomingTreeQuery,
        IncomingTreeResult,
        Lease,
        Node,
        NodeOrderBy,
        NodePutReq,
        NodeQuery,
        NodeTagEntry,
        OpCompletion,
        OpDedupeLimits,
        OpReserveResult,
        OpStatusKind,
        OpStatusRecord,
        OutEdgeTargetFilter,
        Precondition,
        StoreEvent,
        StoreEventKind,
        StoreFileAction,
        StoreFileResult,
        StoreRead,
        StoreReadResult,
        StoreSnapshot,
        StoreSyncMeta,
        TagCount,
        TagExclusion,
        TaggedPageItem,
        TaggedPageQuery,
        TaggedPageResult,
        WakeTokenClaims,
        // Pubsub, scratch, and export DTOs referenced by StoreBackend
        StoreNotification,
        StoreSubscription,
        WatchFilter,
        NodeUpdateDiff,
        ScratchCommitRequest,
        ScratchCommitResponse,
        ScratchDiff,
        ScratchErrorKind,
        ScratchForkStats,
        ScratchReadOutcome,
        TableRowDeleteDiff,
        TableRowUpsertDiff,
        ExportBlobMeta,
        ExportEdgeCursor,
        ExportTableInfo,
        ExportTableKey,
        ExportTagCursor,
        StoreExportManifest,
        StoreExportRequest,
        StoreExportResult,
        // Pure ORM & typed-graph wire types
        ActorHandleKind,
        ColDef,
        ColSpec,
        ColType,
        DeletedRowRef,
        EdgeBackfillReport,
        EdgeBackfillRule,
        EdgeKind,
        EdgeSchema,
        FieldType,
        Filter,
        FilterOp,
        GraphValidationIssue,
        GraphValidationReport,
        IndexDef,
        IndexSpec,
        NodeKind,
        NodeSchema,
        OrderBy,
        RowData,
        SqlVal,
        TableQuery,
        TableRowResult,
        TableSchema,
        TableSpec,
    );

    assert_eq!(
        TypeId::of::<st::VersionedNode<String>>(),
        TypeId::of::<cs::VersionedNode<String>>(),
    );
    assert_eq!(
        TypeId::of::<st::VersionedRow<String>>(),
        TypeId::of::<cs::VersionedRow<String>>(),
    );
    assert_eq!(
        TypeId::of::<Arc<dyn st::StoreBackend>>(),
        TypeId::of::<Arc<dyn cs::StoreBackend>>(),
    );
    assert_eq!(
        TypeId::of::<dyn st::StoreBackend>(),
        TypeId::of::<dyn cs::StoreBackend>(),
    );

    // Direct zero-adapter trait-object and StoreRecord/TypedEdge assignment.
    let store_backend: Arc<dyn st::StoreBackend> = Arc::new(MemoryBackend::new());
    let core_backend: Arc<dyn cs::StoreBackend> = store_backend;
    let _client = cs::StoreBackendClient::new(Arc::clone(&core_backend));

    struct ParityEdge;
    impl st::TypedEdge for ParityEdge {
        const KIND: &'static str = "parity_link";
        fn schema() -> cs::EdgeSchema {
            st::EdgeSchema::any(st::EdgeKind::new(Self::KIND).expect("valid edge kind"))
        }
    }
    assert_eq!(
        TypeId::of::<st::TypedEdgeRecord<ParityEdge>>(),
        TypeId::of::<cs::TypedEdgeRecord<ParityEdge>>(),
    );

    st::store_table! {
        struct ParityRow {
            table: "parity_rows",
            pk: id,
            versioned: true,
            columns: {
                id: Text,
                note: Option<Text>,
            },
        }
    }
    fn accepts_core_record<R: cs::StoreRecord>() -> &'static str {
        R::SCHEMA.name
    }
    assert_eq!(accepts_core_record::<ParityRow>(), "parity_rows");
    let spec = st::TableSpec::from(&<ParityRow as st::StoreRecord>::SCHEMA);
    assert_eq!(spec.pk_col().ty, cs::ColType::Text);
}

#[test]
fn default_active_nodes_page_discovers_zero_tag_nodes_past_500_cap() {
    use impromptu_core::state::{default_active_nodes_page, CommitOp};
    use serde_json::json;

    let clock = Arc::new(AtomicI64::new(1_000));
    let c = Arc::clone(&clock);
    let backend = MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst)));

    // Insert zero-tag nodes FIRST (older updated_at) so the initial 500-node
    // updated_at-DESC page excludes them and only the EventsSince scan finds them.
    backend
        .commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("aaa-untagged-live".into()),
                    tags: Vec::new(),
                    owner: "human:alice".into(),
                    body: json!({"v": 1}),
                },
                CommitOp::PutNode {
                    id: Some("aaa-untagged-deleted".into()),
                    tags: Vec::new(),
                    owner: "human:alice".into(),
                    body: json!({"v": 2}),
                },
            ],
        )
        .expect("seed untagged");
    clock.store(1_500, Ordering::SeqCst);
    backend
        .commit(
            &[],
            &[CommitOp::DeleteNode {
                id: "aaa-untagged-deleted".into(),
                actor: "human:alice".into(),
            }],
        )
        .expect("delete untagged");

    clock.store(2_000, Ordering::SeqCst);
    let tagged_ops: Vec<CommitOp> = (0..500)
        .map(|i| CommitOp::PutNode {
            id: Some(format!("zzz-tagged-{i:04}")),
            tags: vec!["item".into()],
            owner: "human:alice".into(),
            body: json!({"i": i}),
        })
        .collect();
    backend.commit(&[], &tagged_ops).expect("seed 500 tagged");

    let page = default_active_nodes_page(&backend, None, 10).expect("page");
    let ids: Vec<&str> = page.iter().map(|n| n.id.as_str()).collect();
    assert_eq!(ids[0], "aaa-untagged-live", "got {ids:?}");
    assert!(!ids.contains(&"aaa-untagged-deleted"), "got {ids:?}");
    assert_eq!(ids[1], "zzz-tagged-0000", "got {ids:?}");
}
