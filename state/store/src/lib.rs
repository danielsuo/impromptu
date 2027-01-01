//! Pure domain-agnostic graph (`Node`, `Edge`, normalized `tags`), typed ORM (`store_table!`,
//! `TableSpec`), monotonic event-log [`Store`], `store.commit.before` / `store.commit.after`
//! hook substrate, `StateFn` / `StatePutFn` / `store://` adapters, `core::rpc` OOP client &
//! HMAC-authenticated server, `*scratch*` simulation, and feature-gated SQLite WAL backend
//! (`features = ["sqlite"]`; `default = []` is 0-`rusqlite`).

pub mod adapter;
pub mod backend;
pub mod command_approval;
pub mod command_loop;
pub mod conformance;
pub mod daemon;
pub use rpc::export;
pub mod hooks;
pub mod memory;
pub mod orm;
pub mod pipeline;
pub mod plugin_bridge;
pub mod policy;
pub mod pubsub;
pub mod rpc;
pub mod rpc_backend;
pub mod rpc_server;
pub mod scratch;
#[cfg(feature = "sqlite")]
pub mod sqlite;
#[cfg(feature = "sqlite")]
mod sqlite_orm;
#[cfg(feature = "sqlite")]
use sqlite_orm::export as sqlite_export;
pub mod sqlite_util;
pub mod store;
pub mod tags;
pub mod tools;
pub mod watcher;

pub use adapter::{
    caller_for_store_ctx, format_store_uri, is_memory_target, is_remote_store_target,
    parse_store_override, parse_store_uri_scheme, parse_stores_value, read_identity_principal,
    redact_json_uri_passwords_in_place, redact_store_path, redact_store_uri,
    redact_store_url_secrets, redact_uri_passwords_in_text, read_store_secret_file,
    resolve_configured_store_path, resolve_configured_store_target,
    resolve_store_url_from_env_lookup, AttachedBackend,
    AttachedBackendWatch, AttachedStore, CoreStoreSection,
    ResolvedStoreTarget, StoreAdapter, StoreAttachment, StoreAttachmentInfo, StoreBackendKind,
    GraphSchemaMode, StoreConfig, StoreHandle, StorePluginSection, resolve_store_schema_mode,
    DEFAULT_STORE_ALIAS, DRIVERLESS_BACKEND_ERR_MARKER, MAX_STORE_SECRET_FILE_BYTES,
    REDACTED_URI_PASSWORD, STORE_BACKEND_ENV_SCOPE, STORE_BACKEND_ENV_TARGET,
    STORE_ENV_PASSWORD_FILE, STORE_ENV_TOKEN, STORE_ENV_TOKEN_FILE, STORE_ENV_URL,
    STORE_ENV_URL_FILE,
};
pub use backend::{
    advance_events_page_cursor, apply_json_merge_patch, build_event, build_event_with_op_id,
    build_node,
    canonical_agent_principal, canonical_caller_principal, canonical_human_principal, cas_conflict,
    compute_commit_request_hash, decode_scope_segment, default_query_events_page,
    edge_event_payload, encode_scope_segment,
    epoch_now_ms, generate_store_uid, has_create_if_absent_node_pre, id_event_payload,
    node_deleted_payload,
    is_actor_principal, is_agent_principal, is_human_principal, is_store_principal,
    is_valid_store_uid, next_node_id, node_put_event_payload, node_tags_delta_payload,
    normalize_filter_tags, normalize_fingerprint, normalize_tag, normalize_tags,
    op_lease_expires_at, opt_trimmed,
    opt_trimmed_str, resolve_op_status, resolve_put_node_owner, sha256_hex_json,
    stamp_ops_for_caller, table_event_payload, table_event_target, table_rev_meta_key,
    tags_match_query,
    validate_boot_id, validate_caller_principal, validate_canonical_principal,
    validate_client_op_id, validate_commit_inputs,
    validate_edge_kind, validate_id, validate_lease_fence_args, validate_multi_user_commit,
    validate_multi_user_principal,
    validate_non_empty, validate_put_edge_kind,
    validate_request_hash,
    validate_snapshot_reads, validate_store_relative_path, validate_table_revs_request,
    verify_lease_fence,
    mint_wake_token,
    parse_self_read_marker_pk, self_pk_op_matches_caller, verify_wake_token, BlobLocator, BlobRef,
    Caller, ClockFn,
    CommitAuthResolver, CommitCallerAuth, CommitError, CommitMeta, CommitOp, CommitPrivilege,
    CommitProvenance, CommitResult, Edge, EventFilter, EventQuery, EventsPageQuery,
    EventsPageResult, Handle, IncomingSummary,
    IncomingSummarySpec, WakeTokenClaims, MAX_WAKE_TOKEN_TTL_MS,
    IncomingTreeItem, IncomingTreeQuery, IncomingTreeResult, Lease, Node, NodeOrderBy, NodePutReq,
    NodeQuery,
    NodeTagEntry, OpCompletion, OpDedupeLimits, OpReserveResult, OpStatusKind, OpStatusRecord,
    OutEdgeTargetFilter, Precondition, StoreBackend, StoreEvent, StoreEventKind, StoreFileAction,
    StoreFileResult, StoreRead, StoreReadResult, StoreSnapshot, StoreSyncMeta, TagCount,
    TagExclusion, TaggedPageItem, TaggedPageQuery, TaggedPageResult, DEFAULT_AGENT_PRINCIPAL,
    DEFAULT_HUMAN_ID, DEFAULT_HUMAN_PRINCIPAL, DEFAULT_STORE_POLL_MS, MAX_CLIENT_OP_ID_LEN,
    MAX_EVENT_QUERY_CLAUSES, MAX_EVENT_QUERY_KINDS, MAX_EVENT_QUERY_TARGETS,
    MAX_NODE_PUT_INLINE_BODY_BYTES, MAX_SNAPSHOT_READS, MAX_STORE_FILE_ACTION_BYTES, MAX_TAG_LEN,
    AFTER_LOOP_LEASE_KEY, LEASE_NODE_TAG, OMITTED_ACTOR, OP_DEDUPE_LEASE_TTL_MS,
    OP_DEDUPE_MAX_OUTCOME_BYTES, OP_DEDUPE_MAX_ROWS, OP_DEDUPE_PRUNE_BATCH, OP_DEDUPE_TTL_MS,
    STORE_LEASE_PREFIX, STORE_META_TABLE_REV_PREFIX, STORE_PRINCIPAL,
};
pub use daemon::{
    canonical_store_path_str, ensure_store_daemon, ensure_store_daemon_for_target,
    ensure_store_daemon_with_roots, is_noop_target, register_store_daemon_command,
    open_store_path, open_store_target, resolve_shared_store_lock_path,
    resolve_shared_store_pid_path, resolve_shared_store_socket_path,
    resolve_shared_store_socket_path_with, resolve_store_sidecar_path,
    resolve_store_sidecar_path_with, resolve_ui_discovery_path, sibling_store_file_path,
    SharedStoreServer, StorePeerEndpoint, STORE_LEGACY_CONFIG_ENV,
    STORE_PLUGIN_ROOTS_ENV,
};
pub use command_approval::{
    verify_one_way_approval_backend, BackendOneWayApprovalVerifier, StoreOneWayApprovalVerifier,
};
pub use command_loop::{
    bind_command_backend, bind_command_store, is_store_maintenance_draining,
    register_agent_command_graph_schema, resolve_command_backend, store_for_command_backend,
    verify_one_way_approval, CommandBackendBindingGuard, CommandExecutor, CommandExecutorConfig,
    CommandProcessOutcome, CommandStoreBindingGuard, StoreCommandLeaseBackend,
    TtlSweepAfterCommitHandler,
};
pub use export::{
    approx_row_bytes, clamp_export_limit, table_spec_meta_key, write_store_export_ndjson,
    ExportBlobMeta,
    ExportEdgeCursor, ExportTableInfo, ExportTableKey, ExportTagCursor, StoreExportManifest,
    StoreExportRecord, StoreExportRequest, StoreExportResult, DEFAULT_EXPORT_LIMIT,
    EXPORT_BLOBS_PREFIX, MAX_EXPORT_LIMIT, MAX_EXPORT_PAGE_BYTES, STORE_META_TABLE_SPEC_PREFIX,
};
pub use hooks::{
    store_read_state_fn, store_write_state_fn, StoreAfterCommit, StoreHooks,
    DEFAULT_AFTER_LOOP_LEASE_TTL_MS, DEFAULT_AFTER_LOOP_POLL_INTERVAL, DEFAULT_MAX_COMMIT_DEPTH,
    EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_APPLY, EVENT_STORE_COMMIT_BEFORE,
    MAX_DISTRIBUTED_BEFORE_RETRIES,
};
pub use memory::{in_memory_store, MemoryBackend, MemoryStoreOpener};
pub use impromptu_core::store_table;
#[doc(hidden)]
pub use impromptu_core::{__orm_col_def, __orm_idx_acc, __orm_rust_ty};
pub use orm::{
    is_builtin_store_table, is_known_node_kind_tag, namespace_sibling_kind_tag,
    register_known_node_kinds, validate_node_kind, validate_non_empty_edge_kind,
    validate_sql_ident, ActorHandleKind, ColDef, ColSpec, ColType, DeletedRowRef,
    EdgeBackfillReport, EdgeBackfillRule, EdgeKind, EdgeSchema, FieldType, Filter, FilterOp,
    FromSqlVal, GRAPH_KIND_PATTERN, CoreSchemaProvider, GraphSchemaProvider, GraphSchemaRegistry,
    GraphSchemaSink,
    GraphValidationIssue, GraphValidationReport, IndexDef, IndexSpec, MAX_GRAPH_KIND_LEN,
    NodeKind, NodeSchema, OrderBy, RowData, SqlVal, StoreRecord, TOPIC_TAG_PREFIX, TableQuery,
    TableRowResult, TableSchema, TableSpec, TypedEdge, TypedEdgeRecord, TypedNode, VersionedNode,
    VersionedRow,
};
pub use pipeline::{
    CommitNormalizeContext, CommitNormalizer, CommitValidateContext, CommitValidator, PipelineFut,
    ReadAuthContext, ReadAuthorizer, ReadAuthorizerHandle, StoreReadFn,
};
pub use plugin_bridge::{
    ensure_plugin_tables, exec_store_bridge_rpc, exec_store_table_rpc,
    extract_store_table_and_write, is_store_bridge_method, register_store_bridge_rpcs, row_to_json,
    system_table_decl_to_spec, table_decl_to_spec, RowFormat,
};
pub use policy::{
    clamp_lease_ttl_ms, format_state_node_id, generate_store_secret, hmac_sha256,
    host_protected_writes_rules, is_authorized_self_target_caller, is_lease_node_id,
    is_policy_node_id, is_store_secret_env, lease_commit_normalizer, lease_commit_validator,
    lease_node_kind, mint_delegated_tag_token, mint_delegated_tag_token_with_rules,
    mint_store_auth_token, node_has_visibility_marker, node_visibility_markers,
    normalize_auth_scope, parse_actor_state_node_id, parse_lease_node_id, read_admin_token_env,
    read_admin_token_file, register_declarative_policy_pipeline, register_lease_commit_pipeline,
    socket_admin_token_path, validate_lock_globs, verify_delegated_tag_token,
    verify_delegated_tag_token_with_rules, verify_store_auth_token, write_admin_token_file,
    AclScopeColRule, AcyclicEdgeRule, AtomicTableOpCheck, BlobRefAclRule,
    BlockTagsWhileOpenEdgesRule, BodyFieldPrefixRoleRule, CompiledGraphNodeSchema,
    CompiledNodeRule, CompiledPolicyBundle, CompiledTagRule, DeclarativeNodeSchema,
    DeclarativePolicyEngine, DeclarativePolicyNormalizer, DeclarativePolicyReadAuthorizer,
    DeclarativePolicyValidator, EdgePolicyRule, FieldIdSuffixRule, ForbidRegexFieldsRule,
    ForbidSelfExemptRule, LeaseGraphNode, LeaseNormalizer, LeaseValidator, NodePolicyRule,
    NodeSelector, PkPartKind, PolicyEdgeRulesDoc, PolicyGraphSchemaDoc, PolicyNodeRulesDoc,
    PolicyProtectedWritesDoc, PolicyProvenance, PolicyRbacDoc, PolicyRole, PolicyStateMachineDoc,
    PolicyTableRulesDoc, PolicyTagRulesDoc, PolicyTenancyMode, ProtectedWrites,
    ProtectedWritesRules, RbacEventRule, RbacNodeRule, RbacTableRule, RequireFieldIfTagRule,
    RequireIncomingEdgesRule, RequireLinkedNodeOrFieldRule, RoleGatedKindsRule,
    SchemaFromFieldRule, StateMachineRule, StoreRoster, TableFkLookup, TableOpKind, TablePkFormat,
    TablePkPart,
    TablePolicyRule, TagNamespaceRule, UniqueActiveLockRule, ALL_POLICY_NODE_IDS,
    DECLARATIVE_POLICY_NORMALIZER_NAME, DECLARATIVE_POLICY_READ_AUTHORIZER_NAME,
    DECLARATIVE_POLICY_VALIDATOR_NAME, DEFAULT_AUTH_SCOPE, DEFAULT_LEASE_TTL_MS,
    LEASE_COMPLETED_TAG, LEASE_ID_PREFIX, LEASE_NODE_KIND, LEASE_NORMALIZER_NAME,
    LEASE_RESERVED_NAMESPACE, LEASE_VALIDATOR_NAME, MAX_LEASE_TTL_MS, MIN_LEASE_TTL_MS,
    PERMISSION_DENIED_PREFIX, POLICY_EDGE_RULES, POLICY_GRAPH_SCHEMA, POLICY_ID_PREFIX,
    POLICY_NODE_RULES, POLICY_PROTECTED_WRITES, POLICY_RBAC, POLICY_STATE_MACHINE,
    POLICY_TABLE_RULES, POLICY_TAG_RULES, PRIVILEGED_ROLE_TAGS, PROTECTED_WRITES_PLUGIN,
    PROTECTED_WRITES_PRIORITY, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_TOKEN_ENV,
    STORE_DELEGATED_TAG_SCOPE_PREFIX,
    edge_scope_id, event_scope_id, is_scope_policy_node_id, is_strict_child_scope,
    mint_child_scope_token, mint_scope_token, node_scope_id, parse_scope_descriptor,
    parse_scope_policy_node_id, scope_descriptor_node_id, scope_id_tag, scope_policy_node_id,
    validate_scope_id, verify_scope_token, verify_scope_token_live, ScopeDescriptor, ScopeError,
    ScopePolicyNodeRef, ScopeReadAuthorizer, ScopeToken, ScopeTokenClaims, DEFAULT_SCOPE_ID,
    INITIAL_SCOPE_EPOCH, MAX_SCOPE_ID_LEN, MAX_SCOPE_POLICY_KEY_LEN, MAX_SCOPE_TOKEN_ID_LEN,
    POLICY_SCOPE_PREFIX, SCOPE_ID_FIELD, SCOPE_ID_TAG_PREFIX, SCOPE_READ_AUTHORIZER_NAME,
    SCOPE_TOKEN_PREFIX,
};
pub use pubsub::{
    event_matches_handles, event_matches_handles_isolated, notify_events, PublishHub,
    StoreNotification, StoreSubscription, WatchFilter, MAX_WATCH_FILTER_ENTRIES,
    MAX_WATCH_FILTER_ENTRY_LEN,
};
pub use rpc::{
    commit_error_to_rpc, methods as store_rpc_methods, rpc_error_to_commit, store_methods,
    StoreCloseParams, StoreCloseResult, StoreCommitParams, StoreEnsureTableParams,
    StoreEventsPageParams, StoreExportParams, StoreFileActionParams, StoreOpenParams,
    StoreOpenResult, StoreReadParams, StoreRenewOpParams, StoreSimulateScratchParams,
    StoreTableRevsParams, StoreTableRevsResult, StoreTryReadTableParams, StoreTryReadTableResult,
    StoreWatchEnded, StoreWatchParams, METHOD_STORE_EVENTS_PAGE, METHOD_STORE_EXPORT,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_RENEW_OP,
    METHOD_STORE_SIMULATE_SCRATCH, METHOD_STORE_TABLE_REVS,
};
pub use rpc_backend::{
    mint_principal_token_for_socket, resolve_unix_client_auth_token, RpcStoreBackend,
    RpcStoreClient, RpcStoreOpener, STORE_BIN_ENV, STORE_SOCKET_BACKEND_ENV, STORE_SOCKET_ENV,
};
#[cfg(feature = "sqlite")]
pub use rpc_server::SqliteStoreOpener;
pub use rpc_server::{
    build_authoritative_store, build_authoritative_store_for_session, build_store_registry,
    build_store_registry_with_auth, connect_in_process_authenticated_for_test,
    connect_in_process_for_test, run_io_store_server_with_auth, run_io_store_server_with_env,
    run_io_store_server_with_env_and_init, run_stdio_store_server,
    run_stdio_store_server_with_auth, run_stdio_store_server_with_init,
    run_unix_store_server, run_unix_store_server_with_auth, run_unix_store_server_with_init,
    run_unix_store_server_with_opts, run_unix_store_server_with_opts_and_auth,
    run_unix_store_server_with_opts_and_init,
    BackendStoreServerOpener, MemoryStoreServerOpener, OpenedStore, SessionReadPolicy,
    SharedStoreOpener, StoreInitFn, StoreServerAuth, StoreServerOpener, StoreSessionAuth,
    UnixStoreServerOpts,
    MAX_EVENT_PAGE_SCAN_EVENTS, STORE_AUTH_SCOPE_ENV,
};
pub use scratch::{
    simulate_scratch_commit, NodeUpdateDiff, ScratchCommitRequest, ScratchCommitResponse,
    ScratchDiff, ScratchErrorKind, ScratchForkStats, ScratchReadOutcome, TableRowDeleteDiff,
    TableRowUpsertDiff, DEFAULT_SCRATCH_MAX_ROWS,
};
#[cfg(feature = "sqlite")]
pub use sqlite::{
    compact_sqlite_store, open_sqlite_in_memory, open_sqlite_store, CompactOptions, CompactReport,
    DefaultStoreOpener, SqliteBackend,
};
#[cfg(feature = "sqlite")]
pub use sqlite_orm::export::{
    backup_sqlite_store, import_export_ndjson_to_sqlite, SqliteBackupReport, SqliteImportReport,
    SqliteImportTableParity,
};
pub use sqlite_util::{ensure_sqlite_parent_dir, retry_sqlite_busy, sq, sqlite_wal_init_sql};
pub use store::{
    backfill_typed_edges, commit_fresh_numbered, commit_fresh_numbered_backend,
    commit_fresh_numbered_result, human_caller, next_numbered_id,
    query_recent_nodes, resolve_store_db_path, store_caller, store_emit_func, validate_identifier,
    is_ephemeral_temp_target, EphemeralStore, EphemeralStoreDir, EphemeralStoreMode,
    HookedStoreBackend, NoopBackend, RedactedStoreUrl, Store, StoreError, StoreOpener,
    StoreTarget,
    DEFAULT_STORE_DB_NAME,
};
pub use tags::{
    apply_tags, format_edge_id, list_tag_summaries, list_tag_summaries_backend, list_tags_snapshot,
    list_tags_snapshot_backend, node_tag_entries, node_tag_entries_backend, parse_edge_id,
    query_tags, store_tag_lookup, ApplyTagsReq, ApplyTagsResult, QueryTagsReq, QueryTagsResult,
    TagOpError, TagSummary, TagsSnapshot, EVENT_TAGS_APPLIED,
};
pub use tools::{store_tool_routed, store_tool_routed_meta, StoreRouter, StoreSlot};
pub use watcher::{
    event_inline_tags, event_node_ids, has_matching_event_between_backend, matches_urgent_kind,
    urgent_targets_principal, watch_since, watch_since_backend, watch_since_with_tags,
    watch_since_with_tags_backend, BackendNodeTagLookup, BackendWatchScan, ControlEventPredicate,
    NodeTagLookup, StoreWatchFilter, StoreWatcher, StoreWatcherConfig, StoreWatcherHooks,
    TagPredicate, UrgentEventPredicate, DEFAULT_STORE_EVENT_KIND,
};
pub use impromptu_core::state::StoreBackendExt;

pub fn plugin_caller() -> Caller {
    Caller::store()
}
