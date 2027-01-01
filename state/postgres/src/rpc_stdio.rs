//! Pure `impromptu_core::{rpc,state}` stdio client (for standalone SQLite mirror/migrate) and
//! fail-closed standalone `contract:store@1` JSON-RPC server (for out-of-process
//! `impromptu-postgres-store` hosting with zero `impromptu_store` dependency).
//!
//! When hosted in-process inside `imp` (`imp store` and builtin registration),
//! [`crate::PostgresStoreOpener`] plugs directly into `impromptu_store::rpc_server` via
//! [`impromptu_core::state::StoreServerBackendOpener`]. When launched standalone over stdio,
//! [`serve_postgres_store_io`] serves the `contract:store@1` surface with fail-closed
//! constant-time `IMP_STORE_ADMIN_TOKEN` auth (rejecting scoped non-admin tokens), per-session
//! `read_only`, `STORE_PRINCIPAL` spoof rejection, and `ProtectedWrites` enforcement (failing
//! closed if non-`protected_writes` declarative `policy:*` nodes are active on the store).

use crate::local_io::{
    arm_parent_death_signal, generate_store_secret_hex, resolve_path, resolve_store_plugin_cmd,
    ChildProcessGroup,
};
use crate::server::{PLUGIN_NAME, PLUGIN_VERSION, STORE_DEFAULT_ID};
use impromptu_core::lock_or_recover;
use impromptu_core::plugin::{
    validate_rpc_version, HelloParams, HelloReply, ShutdownParams, ToolsListParams,
    ToolsListResult, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO, METHOD_PLUGIN_SHUTDOWN,
    METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{MethodSpec, RpcChunkSink, RpcError, RpcErrorCode, RpcPeer, RpcRegistry};
use impromptu_core::state::{
    apply_json_merge_patch, can_act_in_owner_namespace, canonical_caller_principal,
    commit_error_to_rpc, event_matches_handles_isolated, has_create_if_absent_node_pre,
    has_registered_scratch_simulator, host_protected_writes_rules, is_actor_principal,
    is_agent_principal, is_authorized_self_target_caller, is_effective_multi_user_backend,
    is_human_principal, is_policy_node_id, is_remote_store_target, is_store_principal,
    node_has_visibility_marker, node_tag_entries_backend, node_visibility_markers, normalize_tag,
    normalize_tags,
    owned_agent_namespace_owner, parse_actor_state_node_id, parse_owned_agent_id, redact_store_uri,
    redact_uri_passwords_in_text, resolve_store_members_caller_auth, rpc_error_to_commit,
    self_pk_op_matches_caller, simulate_scratch_with_registered, stamp_ops_for_caller,
    validate_commit_inputs, validate_droppable_table, validate_edge_kind,
    validate_multi_user_commit, validate_multi_user_principal, validate_put_edge_kind,
    validate_sibling_filename, validate_store_relative_path, Caller, CommitError, CommitMeta,
    CommitOp, CommitPrivilege, CommitProvenance, CommitResult, EventsPageQuery,
    EventsPageResult, Handle, IncomingTreeQuery, IncomingTreeResult, Node, OpCompletion,
    OpReserveResult, OpStatusRecord, PolicyProtectedWritesDoc, Precondition,
    ProtectedWritesRules, StoreActiveNodesPageParams, StoreBackend, StoreBackendKind,
    StoreCloseParams, StoreCloseResult, StoreCommitParams, StoreCompleteOpParams,
    StoreDropTableParams, StoreDropTableResult, StoreEnsureTableParams, StoreEvent,
    StoreEventsPageParams, StoreExportParams, StoreExportRequest, StoreExportResult,
    StoreFailOpUnknownParams, StoreFileAction, StoreFileActionParams, StoreFileResult,
    StoreIncomingTreeParams, StoreOkResult, StoreOpStatusParams, StoreOpStatusResult,
    StoreOpenParams, StoreOpenResult, StoreOpenSiblingParams, StoreOpenSiblingResult,
    StorePruneEventsParams, StorePruneEventsResult, StoreRead, StoreReadParams, StoreReadResult,
    StoreRenewOpParams, StoreReserveOpParams, StoreServerBackendOpener, StoreSimulateScratchParams,
    StoreSubscription, StoreTableRevsParams, StoreTableRevsResult, StoreTaggedPageParams,
    StoreTryReadTableParams, StoreTryReadTableResult, StoreWatchEnded, StoreWatchParams,
    TableSchema, TableSpec, TaggedPageQuery, TaggedPageResult, WatchFilter, ALL_POLICY_NODE_IDS,
    DEFAULT_HUMAN_PRINCIPAL, EDGE_KIND_OWNED_BY, MAX_STORE_FILE_ACTION_BYTES,
    METHOD_STORE_ACTIVE_NODES_PAGE, METHOD_STORE_CLOSE, METHOD_STORE_COMMIT,
    METHOD_STORE_COMPLETE_OP, METHOD_STORE_DROP_TABLE, METHOD_STORE_ENSURE_TABLE,
    METHOD_STORE_EVENTS_PAGE, METHOD_STORE_EXPORT, METHOD_STORE_FAIL_OP_UNKNOWN,
    METHOD_STORE_FILE_ACTION, METHOD_STORE_INCOMING_TREE, METHOD_STORE_OPEN,
    METHOD_STORE_OPEN_SIBLING, METHOD_STORE_OP_STATUS, METHOD_STORE_PRUNE_EVENTS,
    METHOD_STORE_READ, METHOD_STORE_RENEW_OP, METHOD_STORE_RESERVE_OP,
    METHOD_STORE_SIMULATE_SCRATCH, METHOD_STORE_TABLE_REVS, METHOD_STORE_TAGGED_PAGE,
    METHOD_STORE_TRY_READ_TABLE, METHOD_STORE_WATCH, OMITTED_ACTOR, OPAQUE_PERMISSION_DENIED,
    POLICY_PROTECTED_WRITES, STORE_ADMIN_TOKEN_ENV, STORE_AUTH_SCOPE_ENV, STORE_AUTH_TOKEN_ENV,
    STORE_BACKEND_ENV_TARGET, STORE_LEASE_PREFIX, STORE_LEGACY_CONFIG_ENV, STORE_MEMBERS_TABLE,
    STORE_META_NODE_ID, STORE_PLUGIN_ROOTS_ENV, STORE_PRINCIPAL, STORE_SOCKET_BACKEND_ENV,
    STORE_SOCKET_ENV,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::runtime::Runtime;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const RPC_BUF_BYTES: usize = 64 * 1024;
const WATCH_PAGE_LIMIT: usize = 256;
const EVENT_KIND_NODE_DELETED: &str = "node.deleted";

fn run_on_local_rt<T, F>(rt: &Runtime, fut: F) -> Result<T, String>
where
    T: Send,
    F: std::future::Future<Output = T> + Send,
{
    match tokio::runtime::Handle::try_current() {
        Ok(_) => std::thread::scope(|s| s.spawn(|| rt.block_on(fut)).join())
            .map_err(|_| "store RPC thread panicked".to_string()),
        Err(_) => Ok(rt.block_on(fut)),
    }
}

// ── Out-of-process stdio `contract:store@1` client (for SQLite mirror/migrate) ───────────────

pub(crate) struct StdioStoreClient {
    rt: Option<Runtime>,
    peer: RpcPeer,
    _child: Mutex<Option<ChildProcessGroup>>,
    store_id: String,
    path: Option<PathBuf>,
    mutable_tag_prefixes: Vec<String>,
}

impl StdioStoreClient {
    pub(crate) fn connect_stdio(
        program: &Path,
        args: &[String],
        env: &[(String, String)],
        admin_token: String,
        open: StoreOpenParams,
    ) -> Result<Self, String> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("build sqlite store RPC runtime: {e}"))?;
        let (peer, child, opened) = match run_on_local_rt(&rt, async {
            let mut cmd = Command::new(program);
            cmd.args(args)
                .env("IMP_DIE_WITH_PARENT", "1")
                .env_remove(STORE_SOCKET_ENV)
                .env_remove(STORE_SOCKET_BACKEND_ENV)
                .env_remove(STORE_AUTH_TOKEN_ENV)
                .env_remove(STORE_AUTH_SCOPE_ENV)
                .env_remove(STORE_LEGACY_CONFIG_ENV)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit());
            for (k, v) in env {
                cmd.env(k, v);
            }
            let mut group = ChildProcessGroup::spawn(cmd, true)
                .map_err(|e| format!("spawn store plugin '{}': {e}", program.display()))?;
            let (stdin, stdout, _stderr) = group
                .take_tokio_pipes()
                .map_err(|e| format!("take store plugin pipes: {e}"))?;
            let stdin = stdin.ok_or_else(|| "missing store plugin stdin".to_string())?;
            let stdout = stdout.ok_or_else(|| "missing store plugin stdout".to_string())?;
            let peer = RpcPeer::spawn(
                BufReader::with_capacity(RPC_BUF_BYTES, stdout),
                stdin,
                RpcRegistry::new(),
            );
            let hello = HelloParams {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                auth_token: Some(admin_token),
                ..Default::default()
            };
            let reply: HelloReply = peer
                .call_typed(
                    METHOD_PLUGIN_HELLO,
                    &hello,
                    Some(Duration::from_secs(30)),
                    None,
                )
                .await
                .map_err(|e| format!("plugin/hello failed: {}", e.message))?;
            validate_rpc_version("store", reply.rpc_version)?;
            let opened: StoreOpenResult = peer
                .call_typed(
                    METHOD_STORE_OPEN,
                    &open,
                    Some(Duration::from_secs(60)),
                    None,
                )
                .await
                .map_err(|e| e.message)?;
            Ok::<_, String>((peer, group, opened))
            })
        {
            Ok(Ok(triple)) => triple,
            Ok(Err(e)) | Err(e) => {
                if tokio::runtime::Handle::try_current().is_ok() {
                    let _ = std::thread::scope(|s| s.spawn(move || drop(rt)).join());
                } else {
                    drop(rt);
                }
                return Err(e);
            }
        };
        let mutable_tag_prefixes = if opened.mutable_tag_prefixes.is_empty() {
            host_protected_writes_rules().mutable_tag_prefixes
        } else {
            opened.mutable_tag_prefixes
        };
        Ok(Self {
            rt: Some(rt),
            peer,
            _child: Mutex::new(Some(child)),
            store_id: opened.store_id,
            path: opened.path.map(PathBuf::from),
            mutable_tag_prefixes,
        })
    }

    fn call_rpc<In: Serialize + Sync, Out: DeserializeOwned + Send>(
        &self,
        method: &str,
        params: &In,
    ) -> Result<Out, RpcError> {
        let Some(ref rt) = self.rt else {
            return Err(RpcError::new(
                RpcErrorCode::InternalError,
                "store RPC runtime closed",
            ));
        };
        let fut = self.peer.call_typed(method, params, None, None);
        run_on_local_rt(rt, fut).map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?
    }

    fn call_str<In: Serialize + Sync, Out: DeserializeOwned + Send>(
        &self,
        method: &str,
        params: &In,
    ) -> Result<Out, String> {
        self.call_rpc(method, params).map_err(|e| e.message)
    }
}

impl Drop for StdioStoreClient {
    fn drop(&mut self) {
        let Some(rt) = self.rt.take() else {
            return;
        };
        let close = StoreCloseParams {
            store_id: self.store_id.clone(),
        };
        let peer = &self.peer;
        let shutdown_and_drop = move || {
            rt.block_on(async {
                let _ = peer
                    .call_typed::<_, StoreCloseResult>(
                        METHOD_STORE_CLOSE,
                        &close,
                        Some(Duration::from_secs(2)),
                        None,
                    )
                    .await;
                if let Ok(v) = serde_json::to_value(ShutdownParams::default()) {
                    let _ = peer.notify(METHOD_PLUGIN_SHUTDOWN, v).await;
                }
                peer.close();
            });
            drop(rt);
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::scope(|s| s.spawn(shutdown_and_drop).join());
        } else {
            shutdown_and_drop();
        }
    }
}

impl StoreBackend for StdioStoreClient {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        let _: StoreOkResult = self.call_str(
            METHOD_STORE_ENSURE_TABLE,
            &StoreEnsureTableParams {
                store_id: self.store_id.clone(),
                spec: spec.clone(),
            },
        )?;
        Ok(())
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let res: StoreDropTableResult = self.call_str(
            METHOD_STORE_DROP_TABLE,
            &StoreDropTableParams {
                store_id: self.store_id.clone(),
                table: table.to_string(),
            },
        )?;
        Ok(res.dropped)
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        self.call_str(
            METHOD_STORE_READ,
            &StoreReadParams {
                store_id: self.store_id.clone(),
                req,
            },
        )
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        self.call_str(
            METHOD_STORE_ACTIVE_NODES_PAGE,
            &StoreActiveNodesPageParams {
                store_id: self.store_id.clone(),
                after_id: after_id.map(str::to_string),
                limit,
            },
        )
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        self.call_str(
            METHOD_STORE_TAGGED_PAGE,
            &StoreTaggedPageParams {
                store_id: self.store_id.clone(),
                req: req.clone(),
            },
        )
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        self.call_str(
            METHOD_STORE_INCOMING_TREE,
            &StoreIncomingTreeParams {
                store_id: self.store_id.clone(),
                req: req.clone(),
            },
        )
    }

    fn query_events_page(&self, req: &EventsPageQuery) -> Result<EventsPageResult, String> {
        self.call_str(
            METHOD_STORE_EVENTS_PAGE,
            &StoreEventsPageParams {
                store_id: self.store_id.clone(),
                req: req.clone(),
            },
        )
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        let res: StoreTryReadTableResult = self.call_str(
            METHOD_STORE_TRY_READ_TABLE,
            &StoreTryReadTableParams {
                store_id: self.store_id.clone(),
                spec: spec.clone(),
                req,
            },
        )?;
        Ok(res.result)
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let res: StoreTableRevsResult = self.call_str(
            METHOD_STORE_TABLE_REVS,
            &StoreTableRevsParams {
                store_id: self.store_id.clone(),
                tables: tables.to_vec(),
            },
        )?;
        Ok(res.revs)
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            preconditions,
            ops,
            &CommitMeta::default(),
        )
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.call_rpc(
            METHOD_STORE_COMMIT,
            &StoreCommitParams {
                store_id: self.store_id.clone(),
                preconditions: preconditions.to_vec(),
                ops: ops.to_vec(),
                caller: Some(caller.to_string()),
                delegated_tags: meta.delegated_tags.clone(),
                isolated_edge_kinds: Vec::new(),
                client_op_id: meta.client_op_id.clone(),
                request_hash: meta.request_hash.clone(),
                initiating_principal: meta.initiating_principal.clone(),
                provenance: meta.provenance,
                wake_token: meta.wake_token.clone(),
                caller_privilege: meta.caller_privilege,
            },
        )
        .map_err(rpc_error_to_commit)
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        self.call_rpc(
            METHOD_STORE_RESERVE_OP,
            &StoreReserveOpParams {
                store_id: self.store_id.clone(),
                caller: caller.to_string(),
                client_op_id: client_op_id.to_string(),
                boot_id: boot_id.to_string(),
                request_hash: request_hash.to_string(),
            },
        )
        .map_err(rpc_error_to_commit)
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        self.call_rpc(
            METHOD_STORE_RENEW_OP,
            &StoreRenewOpParams {
                store_id: self.store_id.clone(),
                caller: caller.to_string(),
                client_op_id: client_op_id.to_string(),
                boot_id: boot_id.to_string(),
            },
        )
        .map_err(rpc_error_to_commit)
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        self.call_rpc(
            METHOD_STORE_COMPLETE_OP,
            &StoreCompleteOpParams {
                store_id: self.store_id.clone(),
                caller: caller.to_string(),
                client_op_id: client_op_id.to_string(),
                boot_id: boot_id.to_string(),
                completion,
            },
        )
        .map_err(rpc_error_to_commit)
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let res: StoreOpStatusResult = self
            .call_rpc(
                METHOD_STORE_FAIL_OP_UNKNOWN,
                &StoreFailOpUnknownParams {
                    store_id: self.store_id.clone(),
                    caller: caller.to_string(),
                    client_op_id: client_op_id.to_string(),
                    boot_id: boot_id.to_string(),
                },
            )
            .map_err(rpc_error_to_commit)?;
        Ok(res.record)
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let res: StoreOpStatusResult = self.call_str(
            METHOD_STORE_OP_STATUS,
            &StoreOpStatusParams {
                store_id: self.store_id.clone(),
                caller: caller.to_string(),
                client_op_id: client_op_id.to_string(),
                current_boot_id: current_boot_id.to_string(),
                expected_request_hash: None,
            },
        )?;
        Ok(res.record)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        expected_request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        let res: StoreOpStatusResult = self
            .call_rpc(
                METHOD_STORE_OP_STATUS,
                &StoreOpStatusParams {
                    store_id: self.store_id.clone(),
                    caller: caller.to_string(),
                    client_op_id: client_op_id.to_string(),
                    current_boot_id: String::new(),
                    expected_request_hash: Some(expected_request_hash.to_string()),
                },
            )
            .map_err(rpc_error_to_commit)?;
        Ok(res.commit)
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let res: StorePruneEventsResult = self.call_str(
            METHOD_STORE_PRUNE_EVENTS,
            &StorePruneEventsParams {
                store_id: self.store_id.clone(),
                through_seq,
            },
        )?;
        Ok(res.deleted)
    }

    fn subscribe(&self, _handles: &[Handle]) -> StoreSubscription {
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        StoreSubscription::from_receiver(rx)
    }

    fn subscribe_all(&self) -> StoreSubscription {
        let (_tx, rx) = tokio::sync::mpsc::channel(1);
        StoreSubscription::from_receiver(rx)
    }

    fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn is_remote_rpc(&self) -> bool {
        true
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        let rel = validate_store_relative_path(path)?;
        self.call_str(
            METHOD_STORE_FILE_ACTION,
            &StoreFileActionParams {
                store_id: self.store_id.clone(),
                path: rel,
                action,
            },
        )
    }

    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        self.call_str(
            METHOD_STORE_EXPORT,
            &StoreExportParams {
                store_id: self.store_id.clone(),
                req,
            },
        )
    }

    fn mutable_tag_prefixes(&self) -> Vec<String> {
        self.mutable_tag_prefixes.clone()
    }
}

/// Opens a local SQLite file (or `file:` URI) strictly read-only through an isolated
/// `impromptu-store` stdio RPC subprocess, bypassing any live `IMP_STORE_SOCKET` daemon.
pub(crate) fn open_read_only_sqlite_rpc(
    path: &Path,
    explicit_bin: Option<&Path>,
    cfg_path: Option<&Path>,
) -> Result<Arc<dyn StoreBackend>, String> {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("read-only SQLite source path must not be empty".into());
    }
    let target_str = trimmed.strip_prefix("sqlite://").unwrap_or(trimmed);
    if is_remote_store_target(target_str) {
        return Err(format!(
            "expected local SQLite source path, got remote URI '{}'",
            redact_store_uri(target_str)
        ));
    }
    let resolved_target = if target_str.starts_with("file:") {
        target_str.to_string()
    } else {
        let p = resolve_path(target_str).unwrap_or_else(|| PathBuf::from(target_str));
        if !p.is_file() {
            return Err(format!("SQLite source store does not exist: {}", p.display()));
        }
        p.to_string_lossy().into_owned()
    };
    let (program, args) =
        resolve_store_plugin_cmd(&StoreBackendKind::Sqlite, explicit_bin, cfg_path)?
            .ok_or_else(|| "no binary configured for sqlite store backend".to_string())?;
    let fresh_admin = generate_store_secret_hex()?;
    let owned_env = vec![
        (STORE_ADMIN_TOKEN_ENV.to_string(), fresh_admin.clone()),
        (STORE_AUTH_TOKEN_ENV.to_string(), String::new()),
        (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        (STORE_SOCKET_ENV.to_string(), String::new()),
        (STORE_BACKEND_ENV_TARGET.to_string(), String::new()),
        ("IMP_STORE_PATH".to_string(), String::new()),
        ("IMP_CONFIG_PATH".to_string(), String::new()),
        (STORE_LEGACY_CONFIG_ENV.to_string(), String::new()),
        (STORE_PLUGIN_ROOTS_ENV.to_string(), String::new()),
    ];
    let client = StdioStoreClient::connect_stdio(
        &program,
        &args,
        &owned_env,
        fresh_admin,
        StoreOpenParams {
            target: resolved_target,
            read_only: true,
            ..Default::default()
        },
    )
    .map_err(|e| {
        format!(
            "failed to open read-only SQLite source via '{}': {} (set IMP_STORE_BIN or install impromptu-store on PATH)",
            program.display(),
            redact_uri_passwords_in_text(&e)
        )
    })?;
    Ok(Arc::new(client))
}

/// Opens a local SQLite file read-write through an isolated `impromptu-store` stdio subprocess.
pub(crate) fn open_read_write_sqlite_rpc(
    bin: &Path,
    path: &Path,
) -> Result<Arc<dyn StoreBackend>, String> {
    let fresh_admin = generate_store_secret_hex()?;
    let owned_env = vec![
        (STORE_ADMIN_TOKEN_ENV.to_string(), fresh_admin.clone()),
        (STORE_AUTH_TOKEN_ENV.to_string(), String::new()),
        (STORE_AUTH_SCOPE_ENV.to_string(), String::new()),
        (STORE_SOCKET_ENV.to_string(), String::new()),
        (STORE_BACKEND_ENV_TARGET.to_string(), String::new()),
        ("IMP_STORE_PATH".to_string(), String::new()),
        ("IMP_CONFIG_PATH".to_string(), String::new()),
        (STORE_LEGACY_CONFIG_ENV.to_string(), String::new()),
        (STORE_PLUGIN_ROOTS_ENV.to_string(), String::new()),
    ];
    let client = StdioStoreClient::connect_stdio(
        bin,
        &[],
        &owned_env,
        fresh_admin,
        StoreOpenParams {
            target: path.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )?;
    Ok(Arc::new(client))
}

// ── Fail-closed standalone `contract:store@1` JSON-RPC server ────────────────────────────────

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

fn decode_hex_32(raw: &str) -> Option<[u8; 32]> {
    if raw.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    hex::decode_to_slice(raw.as_bytes(), &mut out).ok()?;
    Some(out)
}

#[derive(Clone)]
enum ServerAuthConfig {
    /// Armed with a valid 32-byte admin secret; requires constant-time match on `plugin/hello`.
    Armed([u8; 32]),
    /// Permanently fail-closed (malformed `IMP_STORE_ADMIN_TOKEN` or stray scoped
    /// `IMP_STORE_AUTH_TOKEN` without an admin secret).
    Locked(&'static str),
    /// Unarmed local session (neither token env var set); still enforces `ProtectedWrites`,
    /// per-session `read_only`, and external `STORE_PRINCIPAL` prohibition.
    Unarmed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionState {
    Unauthenticated,
    Admin,
    Unarmed,
}

#[derive(Clone)]
struct StandaloneAuth {
    cfg: ServerAuthConfig,
    state: Arc<Mutex<SessionState>>,
}

impl StandaloneAuth {
    fn from_env_map(env: &BTreeMap<String, String>) -> Self {
        let lookup = |k: &str| {
            env.get(k)
                .cloned()
                .or_else(|| std::env::var(k).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let cfg = match lookup(STORE_ADMIN_TOKEN_ENV) {
            Some(raw) => match decode_hex_32(&raw) {
                Some(secret) => ServerAuthConfig::Armed(secret),
                None => ServerAuthConfig::Locked(
                    "permission denied: malformed IMP_STORE_ADMIN_TOKEN (expected 64 hex chars)",
                ),
            },
            None if lookup(STORE_AUTH_TOKEN_ENV).is_some() => ServerAuthConfig::Locked(
                "permission denied: standalone impromptu-postgres-store rejects scoped \
                 IMP_STORE_AUTH_TOKEN sessions; connect via `imp store`",
            ),
            None => ServerAuthConfig::Unarmed,
        };
        let initial = match cfg {
            ServerAuthConfig::Armed(_) | ServerAuthConfig::Locked(_) => {
                SessionState::Unauthenticated
            }
            ServerAuthConfig::Unarmed => SessionState::Unarmed,
        };
        Self {
            cfg,
            state: Arc::new(Mutex::new(initial)),
        }
    }

    fn verify_hello(&self, auth_token: Option<&str>) -> Result<(), RpcError> {
        let token = auth_token.map(str::trim).filter(|s| !s.is_empty());
        match &self.cfg {
            ServerAuthConfig::Unarmed => {
                *lock_or_recover(&self.state) = SessionState::Unarmed;
                Ok(())
            }
            ServerAuthConfig::Locked(msg) => {
                *lock_or_recover(&self.state) = SessionState::Unauthenticated;
                Err(RpcError::new(RpcErrorCode::Forbidden, *msg))
            }
            ServerAuthConfig::Armed(secret) => {
                let Some(raw) = token else {
                    *lock_or_recover(&self.state) = SessionState::Unauthenticated;
                    return Err(RpcError::new(
                        RpcErrorCode::Unauthorized,
                        "authentication required: present admin auth_token in plugin/hello",
                    ));
                };
                if let Some(candidate) = decode_hex_32(raw) {
                    if ct_eq_32(&candidate, secret) {
                        *lock_or_recover(&self.state) = SessionState::Admin;
                        return Ok(());
                    }
                }
                *lock_or_recover(&self.state) = SessionState::Unauthenticated;
                Err(RpcError::new(
                    RpcErrorCode::Forbidden,
                    "permission denied: standalone impromptu-postgres-store requires a valid \
                     admin auth_token (route scoped sessions via `imp store`)",
                ))
            }
        }
    }

    fn require_auth(&self) -> Result<(), RpcError> {
        match *lock_or_recover(&self.state) {
            SessionState::Admin | SessionState::Unarmed => Ok(()),
            SessionState::Unauthenticated => match &self.cfg {
                ServerAuthConfig::Locked(msg) => Err(RpcError::new(RpcErrorCode::Forbidden, *msg)),
                _ => Err(RpcError::new(
                    RpcErrorCode::Unauthorized,
                    "authentication required: complete plugin/hello with a valid admin auth_token",
                )),
            },
        }
    }
}

#[derive(Clone)]
struct StoreSlot {
    backend: Arc<dyn StoreBackend>,
    read_only: bool,
    protected_writes: bool,
}

struct SessionStores {
    next_id: AtomicU64,
    slots: RwLock<HashMap<String, StoreSlot>>,
    /// Lazy post-auth default-store initializer: `default_backend()` is never opened before a
    /// client authenticates and explicitly addresses [`STORE_DEFAULT_ID`], and the async mutex
    /// serializes concurrent first requests so none observes a spurious missing-default race.
    default_opener: tokio::sync::Mutex<Option<Arc<dyn StoreServerBackendOpener>>>,
}

impl SessionStores {
    fn new(default_opener: Arc<dyn StoreServerBackendOpener>) -> Self {
        Self {
            next_id: AtomicU64::new(1),
            slots: RwLock::new(HashMap::new()),
            default_opener: tokio::sync::Mutex::new(Some(default_opener)),
        }
    }

    async fn ensure_default(&self) -> Result<(), RpcError> {
        if self.slots.read().await.contains_key(STORE_DEFAULT_ID) {
            return Ok(());
        }
        let mut init_guard = self.default_opener.lock().await;
        if self.slots.read().await.contains_key(STORE_DEFAULT_ID) {
            return Ok(());
        }
        let Some(op) = init_guard.as_ref().cloned() else {
            return Ok(());
        };
        let opened = run_blocking(move || {
            op.default_backend().map_err(|mut e| {
                e.message = redact_uri_passwords_in_text(&e.message);
                e
            })
        })
        .await?;
        // Consume the lazy initializer once `default_backend()` returns cleanly (keeping transient
        // open failures retryable while ensuring `None` does not re-probe on every call).
        *init_guard = None;
        if let Some((_, opened)) = opened {
            let mut guard = self.slots.write().await;
            guard.entry(STORE_DEFAULT_ID.to_string()).or_insert(StoreSlot {
                backend: opened.backend,
                read_only: false,
                protected_writes: opened.protected_writes,
            });
        }
        Ok(())
    }

    async fn insert(&self, slot: StoreSlot) -> String {
        let id = format!("s{}", self.next_id.fetch_add(1, Ordering::Relaxed));
        self.slots.write().await.insert(id.clone(), slot);
        id
    }

    async fn get(&self, store_id: &str) -> Result<StoreSlot, RpcError> {
        if store_id == STORE_DEFAULT_ID {
            self.ensure_default().await?;
        }
        self.slots.read().await.get(store_id).cloned().ok_or_else(|| {
            RpcError::new(
                RpcErrorCode::InvalidParams,
                format!("unknown store_id '{store_id}'"),
            )
        })
    }

    async fn get_writable(&self, store_id: &str) -> Result<StoreSlot, RpcError> {
        let slot = self.get(store_id).await?;
        if slot.read_only {
            return Err(RpcError::new(
                RpcErrorCode::Forbidden,
                format!("permission denied: store '{store_id}' is read-only"),
            ));
        }
        Ok(slot)
    }

    async fn remove(&self, store_id: &str) -> bool {
        self.slots.write().await.remove(store_id).is_some()
    }
}

async fn run_blocking<T, F>(f: F) -> Result<T, RpcError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, RpcError> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| RpcError::new(RpcErrorCode::InternalError, format!("blocking task failed: {e}")))?
}

fn internal_err(msg: String) -> RpcError {
    RpcError::new(
        RpcErrorCode::InternalError,
        redact_uri_passwords_in_text(&msg),
    )
}

fn commit_err_rpc(err: CommitError) -> RpcError {
    let mut rpc = commit_error_to_rpc(err);
    rpc.message = redact_uri_passwords_in_text(&rpc.message);
    rpc
}

fn head_seq_sync(backend: &dyn StoreBackend) -> Result<u64, RpcError> {
    match backend.read(StoreRead::HeadSeq).map_err(internal_err)? {
        StoreReadResult::HeadSeq(seq) => Ok(seq),
        _ => Err(RpcError::new(
            RpcErrorCode::InternalError,
            "unexpected HeadSeq response",
        )),
    }
}

// ── Standalone `ProtectedWrites` commit guard (parity with `host_protected_writes_rules`) ────

fn deny(msg: String) -> CommitError {
    CommitError::PermissionDenied(format!("permission denied: {msg}"))
}

fn merge_rules(base: &mut ProtectedWritesRules, ext: ProtectedWritesRules) {
    base.protected_node_tags.extend(ext.protected_node_tags);
    for p in ext.protected_node_id_prefixes {
        if !base.protected_node_id_prefixes.contains(&p) {
            base.protected_node_id_prefixes.push(p);
        }
    }
    for p in ext.protected_tag_prefixes {
        if !base.protected_tag_prefixes.contains(&p) {
            base.protected_tag_prefixes.push(p);
        }
    }
    base.human_only_tables.extend(ext.human_only_tables);
    base.self_pk_tables.extend(ext.self_pk_tables);
    base.caller_subject_edge_kinds
        .extend(ext.caller_subject_edge_kinds);
    base.non_delegable_tags.extend(ext.non_delegable_tags);
    for p in ext.delegable_tag_prefixes {
        if !base.delegable_tag_prefixes.contains(&p) {
            base.delegable_tag_prefixes.push(p);
        }
    }
    for p in ext.mutable_tag_prefixes {
        if !base.mutable_tag_prefixes.contains(&p) {
            base.mutable_tag_prefixes.push(p);
        }
    }
    for p in ext.store_mutable_tag_prefixes {
        if !base.store_mutable_tag_prefixes.contains(&p) {
            base.store_mutable_tag_prefixes.push(p);
        }
    }
    for p in ext.self_target_event_prefixes {
        if !base.self_target_event_prefixes.contains(&p) {
            base.self_target_event_prefixes.push(p);
        }
    }
}

fn is_protected_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    if clean.is_empty() {
        return false;
    }
    rules
        .protected_node_tags
        .iter()
        .any(|t| t.eq_ignore_ascii_case(&clean))
        || rules
            .protected_tag_prefixes
            .iter()
            .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
}

fn is_delegable_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && !rules
            .non_delegable_tags
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&clean))
        && rules
            .delegable_tag_prefixes
            .iter()
            .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
}

fn is_mutable_tag(rules: &ProtectedWritesRules, tag: &str) -> bool {
    let clean = tag.trim().to_ascii_lowercase();
    !clean.is_empty()
        && !is_protected_tag(rules, &clean)
        && !rules
            .store_mutable_tag_prefixes
            .iter()
            .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
        && rules
            .mutable_tag_prefixes
            .iter()
            .any(|p| !p.is_empty() && clean.starts_with(p.to_ascii_lowercase().as_str()))
}

const STORE_NODE_ID_PREFIX: &str = "store:";
/// Wire-compatible mirror of the host's volatile boot-scoped HPKE public-key node ID.
const HOST_SEAL_KEY_NODE_ID: &str = "system:host_seal_key";
/// Sole principal permitted to publish and CAS-rotate `system:host_seal_key`.
const HOST_SEAL_KEY_WRITER_PRINCIPAL: &str = "agent:lead";

fn is_protected_node_id(rules: &ProtectedWritesRules, id: &str) -> bool {
    let clean = id.trim();
    !clean.is_empty()
        && (clean.starts_with(STORE_NODE_ID_PREFIX)
            || clean == crate::migrate::SYSTEM_MAINTENANCE_NODE_ID
            || is_policy_node_id(clean)
            || rules
                .protected_node_id_prefixes
                .iter()
                .any(|p| !p.is_empty() && clean.starts_with(p.as_str())))
}

fn is_protected_node(rules: &ProtectedWritesRules, id: Option<&str>, tags: &[String]) -> bool {
    id.is_some_and(|nid| is_protected_node_id(rules, nid))
        || tags.iter().any(|t| {
            let clean = t.trim().to_ascii_lowercase();
            !clean.is_empty()
                && rules
                    .protected_node_tags
                    .iter()
                    .any(|pt| pt.eq_ignore_ascii_case(&clean))
        })
}

fn reject_non_human_privileged_tag_removal(
    backend: &dyn StoreBackend,
    rules: &ProtectedWritesRules,
    caller: &str,
    nid: &str,
    removed: &[&String],
) -> Result<(), CommitError> {
    if removed.is_empty() {
        return Ok(());
    }
    let entries =
        node_tag_entries_backend(backend, Some(nid), None, None).map_err(CommitError::Backend)?;
    for tag in removed {
        if is_mutable_tag(rules, tag) {
            continue;
        }
        if entries
            .iter()
            .any(|e| &e.tag == *tag && (is_human_principal(&e.source) || is_store_principal(&e.source)))
        {
            return Err(deny(format!(
                "caller '{caller}' cannot remove privileged tag '{tag}' on '{nid}'"
            )));
        }
    }
    Ok(())
}

fn check_state_namespace(id: &str, caller: &str) -> Result<(), CommitError> {
    let clean = id.trim();
    if clean.starts_with(STORE_NODE_ID_PREFIX) && clean != STORE_META_NODE_ID {
        return Err(deny(format!(
            "caller '{caller}' cannot modify reserved store node '{clean}'"
        )));
    }
    if clean.starts_with(STORE_LEASE_PREFIX) {
        return Err(deny(format!(
            "caller '{caller}' cannot modify reserved store lease node '{clean}'"
        )));
    }
    if clean.starts_with("state:") {
        match parse_actor_state_node_id(clean) {
            Some((owner_actor, _)) if owner_actor == caller => return Ok(()),
            Some((owner_actor, _)) => {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify state node '{clean}' owned by '{owner_actor}'"
                )));
            }
            None => {
                return Err(deny(format!(
                    "caller '{caller}' cannot modify reserved store state node '{clean}'"
                )));
            }
        }
    }
    Ok(())
}

fn is_self_or_owned_actor_node(caller: &str, nid: &str) -> bool {
    nid == caller
        || (is_human_principal(caller)
            && owned_agent_namespace_owner(nid).is_some_and(|o| o.eq_ignore_ascii_case(caller)))
}

fn is_host_seal_key_self_access(principal: &str, node_id: &str, node_owner: &str) -> bool {
    principal.trim() == HOST_SEAL_KEY_WRITER_PRINCIPAL
        && node_id.trim() == HOST_SEAL_KEY_NODE_ID
        && node_owner.trim() == HOST_SEAL_KEY_WRITER_PRINCIPAL
}

fn tags_have_owner_only(tags: &[String]) -> bool {
    node_visibility_markers(tags, &Value::Null)
        .iter()
        .any(|m| m == "owner_only")
}

/// Requires an exact single-prefix `visibility:owner_only` or `visibility:owner-only` tag so
/// malformed double-prefixed tags cannot satisfy the write gate while bypassing `Node::has_tag`.
fn has_canonical_owner_only_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        normalize_tag(t)
            .is_ok_and(|n| matches!(n.as_str(), "visibility:owner_only" | "visibility:owner-only"))
    })
}

/// Denies any node mutation on `system:host_seal_key` from callers other than `agent:lead`,
/// returning `OPAQUE_PERMISSION_DENIED` for unprivileged callers so absent and present denials
/// match.
fn check_host_seal_key_callers(
    caller: &str,
    is_privileged: bool,
    ops: &[CommitOp],
) -> Result<(), CommitError> {
    if caller == HOST_SEAL_KEY_WRITER_PRINCIPAL {
        return Ok(());
    }
    let touches = ops.iter().any(|op| {
        let target = match op {
            CommitOp::PutNode { id, .. } => id.as_deref().map(str::trim),
            CommitOp::PatchNode { id, .. }
            | CommitOp::DeleteNode { id, .. }
            | CommitOp::AddTags { id, .. }
            | CommitOp::RemoveTags { id, .. } => Some(id.trim()),
            _ => None,
        };
        target == Some(HOST_SEAL_KEY_NODE_ID)
    });
    if !touches {
        return Ok(());
    }
    if !is_privileged {
        return Err(CommitError::PermissionDenied(
            OPAQUE_PERMISSION_DENIED.to_string(),
        ));
    }
    Err(deny(format!(
        "caller '{caller}' cannot modify '{HOST_SEAL_KEY_NODE_ID}' (writable solely by {HOST_SEAL_KEY_WRITER_PRINCIPAL})"
    )))
}

fn check_table_write_access(
    rules: &ProtectedWritesRules,
    table: &str,
    silent: bool,
    caller: &str,
    is_privileged: bool,
    multi_user: bool,
) -> Result<String, CommitError> {
    let t = table.trim().to_ascii_lowercase();
    if silent && t == STORE_MEMBERS_TABLE {
        return Err(deny(
            "silent writes to 'store_members' are forbidden (table events are required for membership and ACL invalidation)"
                .into(),
        ));
    }
    if (t == STORE_MEMBERS_TABLE
        || rules
            .human_only_tables
            .iter()
            .any(|ht| ht.eq_ignore_ascii_case(&t)))
        && !is_privileged
    {
        let req = if multi_user { "owner" } else { "human" };
        return Err(deny(format!(
            "table '{table}' requires {req} or store caller, got '{caller}'"
        )));
    }
    Ok(t)
}

fn check_node_vis(caller: &str, node: &Node, is_privileged: bool) -> Result<(), CommitError> {
    if (node_has_visibility_marker(node, "owner_only")
        || node_has_visibility_marker(node, "owner-only"))
        && !is_privileged
        && !is_host_seal_key_self_access(caller, &node.id, &node.owner)
    {
        return Err(deny(format!(
            "caller '{caller}' cannot modify owner-only node '{}'",
            node.id
        )));
    }
    if (node_has_visibility_marker(node, "private") || node_has_visibility_marker(node, "self"))
        && node.owner != caller
    {
        return Err(deny(format!(
            "caller '{caller}' cannot modify private node '{}'",
            node.id
        )));
    }
    Ok(())
}

fn check_tag_grant(
    rules: &ProtectedWritesRules,
    caller: &str,
    node_id: Option<&str>,
    tag: &str,
    is_privileged: bool,
    delegated: &BTreeSet<String>,
) -> Result<(), CommitError> {
    if !is_protected_tag(rules, tag) || is_privileged {
        return Ok(());
    }
    if is_delegable_tag(rules, tag)
        && node_id.is_some_and(|nid| is_agent_principal(nid) && nid == caller)
        && delegated.contains(tag)
    {
        return Ok(());
    }
    Err(deny(format!(
        "caller '{caller}' cannot modify protected tag '{tag}'"
    )))
}

fn read_active_node(backend: &dyn StoreBackend, id: &str) -> Result<Option<Node>, CommitError> {
    match backend
        .read(StoreRead::Node { id: id.to_string() })
        .map_err(CommitError::Backend)?
    {
        StoreReadResult::Node(n) => Ok(n.filter(|x| !x.deleted)),
        _ => Ok(None),
    }
}

fn lookup_node(
    backend: &dyn StoreBackend,
    staged: &BTreeMap<String, Option<Node>>,
    id: &str,
) -> Result<Option<Node>, CommitError> {
    if let Some(entry) = staged.get(id) {
        return Ok(entry.clone());
    }
    read_active_node(backend, id)
}

fn load_effective_rules(backend: &dyn StoreBackend) -> Result<ProtectedWritesRules, CommitError> {
    let mut rules = host_protected_writes_rules();
    for &pid in &ALL_POLICY_NODE_IDS {
        let Some(node) = read_active_node(backend, pid)? else {
            continue;
        };
        if pid == POLICY_PROTECTED_WRITES {
            let doc: PolicyProtectedWritesDoc =
                serde_json::from_value(node.body).map_err(|e| {
                    deny(format!("invalid '{POLICY_PROTECTED_WRITES}' document: {e}"))
                })?;
            if doc.enforce_leases {
                return Err(deny(
                    "standalone impromptu-postgres-store refuses commit while \
                     policy:protected_writes.enforce_leases is active; route via `imp store`"
                        .into(),
                ));
            }
            for kind in &doc.isolated_edge_kinds {
                backend.isolate_edge_kind(kind);
            }
            if doc.replace_defaults {
                rules = doc.into_rules();
            } else {
                merge_rules(&mut rules, doc.into_rules());
            }
        } else {
            let explicitly_disabled = node
                .body
                .as_object()
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                == Some(false);
            if !explicitly_disabled {
                return Err(deny(format!(
                    "standalone impromptu-postgres-store refuses commit while declarative \
                     policy '{pid}' is active; route via `imp store`"
                )));
            }
        }
    }
    Ok(rules)
}

fn check_op_actor(caller: &str, raw: &str) -> Result<(), CommitError> {
    let trimmed = raw.trim();
    if trimmed == STORE_PRINCIPAL {
        return Err(deny(
            "external caller cannot impersonate reserved principal 'store'".into(),
        ));
    }
    if trimmed != caller {
        return Err(deny(format!(
            "op actor '{trimmed}' does not match authenticated caller '{caller}'"
        )));
    }
    Ok(())
}

fn validate_owned_by_put(
    backend: &dyn StoreBackend,
    caller: &str,
    src: &str,
    dst: &Handle,
    staged: &mut BTreeMap<String, String>,
) -> Result<(), CommitError> {
    let bare = src.strip_prefix("agent:").ok_or_else(|| {
        deny(format!(
            "edge '{EDGE_KIND_OWNED_BY}' source '{src}' must be a user-owned 'agent:<owner>--<name>' principal"
        ))
    })?;
    let (owner, _) = parse_owned_agent_id(bare, true)
        .map_err(|e| deny(format!("edge '{EDGE_KIND_OWNED_BY}' forbidden on '{src}': {e}")))?;
    let expected_dst = format!("human:{owner}");
    let actual_dst = dst.as_str();
    if actual_dst != expected_dst {
        return Err(deny(format!(
            "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and must target '{expected_dst}', got '{actual_dst}'"
        )));
    }
    if !can_act_in_owner_namespace(caller, owner) {
        return Err(deny(format!(
            "caller '{caller}' cannot bind '{EDGE_KIND_OWNED_BY}' for '{src}' (requires '{expected_dst}' or delegated 'agent:{owner}--*')"
        )));
    }
    if let Some(prev) = staged.get(src) {
        if prev != &expected_dst {
            return Err(deny(format!(
                "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and cannot be repointed from '{prev}' to '{expected_dst}'"
            )));
        }
    }
    if let StoreReadResult::Edges(existing) = backend
        .read(StoreRead::Edges {
            src: Some(src.to_string()),
            dst: None,
            kind: Some(EDGE_KIND_OWNED_BY.to_string()),
        })
        .map_err(CommitError::Backend)?
    {
        for edge in existing {
            if edge.dst.trim() != expected_dst {
                return Err(deny(format!(
                    "edge '{EDGE_KIND_OWNED_BY}' on '{src}' is immutable and cannot be repointed from '{}' to '{expected_dst}'",
                    edge.dst.as_str()
                )));
            }
        }
    }
    staged.insert(src.to_string(), expected_dst);
    Ok(())
}

fn check_node_vis_opaque(
    caller: &str,
    node: &Node,
    is_privileged: bool,
) -> Result<(), CommitError> {
    check_node_vis(caller, node, is_privileged)
        .map_err(|_| CommitError::PermissionDenied(OPAQUE_PERMISSION_DENIED.to_string()))
}

fn validate_mu_or_rostered_default(
    backend: &dyn StoreBackend,
    raw: &str,
) -> Result<String, CommitError> {
    if raw.trim() == DEFAULT_HUMAN_PRINCIPAL
        && resolve_store_members_caller_auth(backend, DEFAULT_HUMAN_PRINCIPAL)
            .map_err(CommitError::Backend)?
            .is_some_and(|a| {
                a.provenance
                    .is_some_and(|p| p != CommitProvenance::UntrustedData)
            })
    {
        return Ok(DEFAULT_HUMAN_PRINCIPAL.to_string());
    }
    validate_multi_user_principal("caller", raw)
}

fn canonicalize_op_caller(backend: &dyn StoreBackend, raw: &str) -> Result<String, RpcError> {
    let trimmed = raw.trim();
    if trimmed == STORE_PRINCIPAL {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            "permission denied: external caller cannot use reserved principal 'store'",
        ));
    }
    let multi_user = is_effective_multi_user_backend(backend).map_err(internal_err)?;
    let canon = if multi_user {
        validate_mu_or_rostered_default(backend, trimmed).map_err(commit_err_rpc)?
    } else {
        canonical_caller_principal(trimmed)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?
    };
    if is_store_principal(&canon) || !is_actor_principal(&canon) {
        return Err(RpcError::new(
            RpcErrorCode::Forbidden,
            format!("permission denied: invalid op caller '{canon}'"),
        ));
    }
    Ok(canon)
}

fn infer_ops_actor(ops: &[CommitOp]) -> Option<String> {
    let mut seen: Option<String> = None;
    for op in ops {
        let raw = match op {
            CommitOp::PutNode { owner, .. } => owner.as_str(),
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => actor.as_str(),
        };
        let t = raw.trim();
        if t.is_empty() || t == OMITTED_ACTOR || t == STORE_PRINCIPAL || t == "human" {
            return None;
        }
        let canon = canonical_caller_principal(t).ok()?;
        if !is_actor_principal(&canon) {
            return None;
        }
        match &seen {
            None => seen = Some(canon),
            Some(prev) if prev == &canon => {}
            Some(_) => return None,
        }
    }
    seen
}

fn authorize_and_validate_commit(
    backend: &dyn StoreBackend,
    protected_writes: bool,
    params: &StoreCommitParams,
) -> Result<(Caller, Vec<String>, Option<CommitPrivilege>), CommitError> {
    let requested_caller = params.caller.as_deref();
    let preconditions = params.preconditions.as_slice();
    let ops = params.ops.as_slice();
    let raw_delegated_tags = params.delegated_tags.as_slice();
    let raw_privilege = params.caller_privilege;
    let raw_provenance = params.provenance;
    let multi_user = is_effective_multi_user_backend(backend).map_err(CommitError::Backend)?;
    let explicit = requested_caller
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != OMITTED_ACTOR);
    if explicit == Some(STORE_PRINCIPAL) {
        return Err(deny(
            "external caller cannot commit as reserved principal 'store'".into(),
        ));
    }
    let caller = match explicit {
        Some(raw) if multi_user => validate_mu_or_rostered_default(backend, raw)?,
        Some(raw) => canonical_caller_principal(raw).map_err(CommitError::Validation)?,
        None => match infer_ops_actor(ops) {
            Some(p) if multi_user => validate_mu_or_rostered_default(backend, &p)?,
            Some(p) => p,
            None if multi_user => {
                return Err(deny(
                    "explicit canonical caller is required on multi-user store".into(),
                ));
            }
            None => DEFAULT_HUMAN_PRINCIPAL.to_string(),
        },
    };
    if is_store_principal(&caller) || !is_actor_principal(&caller) {
        return Err(deny(format!(
            "caller '{caller}' must be canonical 'human:<id>' or 'agent:<id>'"
        )));
    }
    let pre_stamped = stamp_ops_for_caller(&caller, ops);
    for op in &pre_stamped {
        match op {
            CommitOp::PutNode { owner, .. } => {
                if owner.trim() == STORE_PRINCIPAL {
                    return Err(deny(
                        "external caller cannot impersonate reserved principal 'store'".into(),
                    ));
                }
            }
            CommitOp::PatchNode { actor, .. }
            | CommitOp::DeleteNode { actor, .. }
            | CommitOp::AddTags { actor, .. }
            | CommitOp::RemoveTags { actor, .. }
            | CommitOp::PutEdge { actor, .. }
            | CommitOp::DeleteEdge { actor, .. }
            | CommitOp::EmitEvent { actor, .. }
            | CommitOp::TablePut { actor, .. }
            | CommitOp::TablePatch { actor, .. }
            | CommitOp::TableDelete { actor, .. } => {
                check_op_actor(&caller, actor)?;
            }
        }
    }

    let is_human = is_human_principal(&caller);
    let resolved_priv = if multi_user {
        let member = resolve_store_members_caller_auth(backend, &caller)
            .map_err(CommitError::Backend)?;
        match member {
            Some(auth) => auth.privilege,
            None => CommitPrivilege::None,
        }
    } else if is_human {
        raw_privilege.unwrap_or(CommitPrivilege::Owner)
    } else {
        CommitPrivilege::None
    };
    let effective_priv = match raw_privilege {
        Some(req_p) if req_p < resolved_priv => req_p,
        _ => resolved_priv,
    };
    // Match `policy/engine.rs` privilege resolution: `UntrustedData` and multi-user
    // `Owner + Request` both revoke privilege, and multi-user `is_privileged` requires strictly
    // `CommitPrivilege::Owner` (never elevating `Admin` to owner-only `store:meta`, `policy:*`,
    // `store_members`, or `human_only_tables`).
    let is_privileged = if !is_human
        || raw_provenance == Some(CommitProvenance::UntrustedData)
        || (multi_user
            && effective_priv == CommitPrivilege::Owner
            && raw_provenance == Some(CommitProvenance::Request))
    {
        false
    } else if multi_user {
        effective_priv == CommitPrivilege::Owner
    } else {
        true
    };

    if !protected_writes {
        if multi_user {
            validate_multi_user_commit(Some(&caller), &pre_stamped)?;
        }
        return Ok((
            Caller::raw(caller),
            Vec::new(),
            multi_user.then_some(effective_priv),
        ));
    }

    let rules = load_effective_rules(backend)?;
    let mut delegated = BTreeSet::new();
    for raw_tag in raw_delegated_tags {
        let norm = normalize_tag(raw_tag).map_err(CommitError::Validation)?;
        if is_delegable_tag(&rules, &norm) {
            delegated.insert(norm);
        }
    }

    // Reject silent or unprivileged `store_members` mutations before `validate_commit_inputs`
    // (zero backend reads) so padded/mixed-case variants like `" STORE_MEMBERS "` fail with
    // `PermissionDenied` instead of `Validation` (privileged non-silent variants still fail
    // `validate_sql_ident` below).
    for op in ops {
        if let CommitOp::TablePut { table, silent, .. }
        | CommitOp::TablePatch { table, silent, .. }
        | CommitOp::TableDelete { table, silent, .. } = op
        {
            if table.trim().eq_ignore_ascii_case(STORE_MEMBERS_TABLE) {
                check_table_write_access(
                    &rules,
                    table,
                    *silent,
                    &caller,
                    is_privileged,
                    multi_user,
                )?;
            }
        }
    }

    // Validate structural precondition/op syntax (and multi-user principal rules) before probing
    // `backend` so invalid IDs (e.g. `NodeVersion { id: "a b" }`) return `Validation`, not `Backend`.
    validate_commit_inputs(preconditions, &pre_stamped)?;
    if multi_user {
        validate_multi_user_commit(Some(&caller), &pre_stamped)?;
    }
    check_host_seal_key_callers(&caller, is_privileged, ops)?;

    // Reject visibility probes in preconditions with opaque denial.
    for p in preconditions {
        let probes = match p {
            Precondition::NodeVersion { id, .. } => [Some(id.as_str()), None],
            Precondition::EdgeExists {
                src,
                dst: Handle::Node(id),
                ..
            } => [Some(src.as_str()), Some(id.as_str())],
            Precondition::EdgeExists { src, .. } => [Some(src.as_str()), None],
            Precondition::TableVersion { .. } => [None, None],
        };
        for pid in probes.into_iter().flatten() {
            let nid = pid.trim();
            if !nid.is_empty() {
                if let Some(cur) = read_active_node(backend, nid)? {
                    if check_node_vis(&caller, &cur, is_privileged).is_err() {
                        return Err(CommitError::PermissionDenied(
                            OPAQUE_PERMISSION_DENIED.to_string(),
                        ));
                    }
                }
            }
        }
    }

    let mut staged: BTreeMap<String, Option<Node>> = BTreeMap::new();
    let mut staged_owned_by: BTreeMap<String, String> = BTreeMap::new();
    for op in ops {
        match op {
            CommitOp::PutNode {
                id,
                tags,
                owner,
                body,
            } => {
                let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
                let clean_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
                if let Some(nid) = clean_id {
                    check_state_namespace(nid, &caller)?;
                    if nid == HOST_SEAL_KEY_NODE_ID && !has_canonical_owner_only_tag(&norm_tags) {
                        return Err(deny(format!("'{nid}' must carry visibility:owner_only")));
                    }
                    if (nid.starts_with("human:") || nid.starts_with("agent:"))
                        && !is_privileged
                        && !is_self_or_owned_actor_node(&caller, nid)
                    {
                        return Err(deny(format!(
                            "caller '{caller}' cannot modify actor node '{nid}'"
                        )));
                    }
                }
                if !(is_privileged || (is_human && clean_id == Some(caller.as_str())))
                    && norm_tags.iter().any(|t| t == "human")
                {
                    return Err(deny(format!("caller '{caller}' cannot assign 'human' tag")));
                }
                let create_only = clean_id.is_some_and(|nid| {
                    preconditions.iter().any(|p| {
                        matches!(p, Precondition::NodeVersion { id: pid, expected: 0 } if pid.trim() == nid)
                    })
                });
                // Check `staged` before honoring `create_only` so a second `PutNode` targeting
                // the same ID in a `NodeVersion { expected: 0 }` batch enforces `Some(cur)` rules.
                let existing = match clean_id {
                    Some(nid) => match staged.get(nid) {
                        Some(st) => st.clone(),
                        None if create_only => None,
                        None => read_active_node(backend, nid)?,
                    },
                    None => None,
                };
                match existing {
                    None => {
                        let eff_owner = if owner.trim().is_empty() || owner == OMITTED_ACTOR {
                            caller.as_str()
                        } else {
                            owner.trim()
                        };
                        if eff_owner != caller {
                            return Err(deny(format!(
                                "caller '{caller}' cannot insert node owned by '{eff_owner}'"
                            )));
                        }
                        if let Some(nid) = clean_id {
                            if is_protected_node_id(&rules, nid) && !is_privileged {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot create protected node '{nid}'"
                                )));
                            }
                        }
                        for tag in &norm_tags {
                            check_tag_grant(
                                &rules,
                                &caller,
                                clean_id,
                                tag,
                                is_privileged,
                                &delegated,
                            )?;
                        }
                        if let Some(nid) = clean_id {
                            staged.insert(
                                nid.to_string(),
                                Some(Node {
                                    id: nid.to_string(),
                                    version: 1,
                                    tags: norm_tags,
                                    owner: caller.clone(),
                                    updated_at: 0,
                                    deleted: false,
                                    body: body.clone(),
                                }),
                            );
                        }
                    }
                    Some(cur) => {
                        check_node_vis_opaque(&caller, &cur, is_privileged)?;
                        let eff_owner = if owner.trim().is_empty() || owner == OMITTED_ACTOR {
                            cur.owner.as_str()
                        } else {
                            owner.trim()
                        };
                        if !is_privileged && eff_owner != cur.owner {
                            return Err(deny(format!(
                                "caller '{caller}' cannot take over owner of node '{}' ('{}' -> '{eff_owner}')",
                                cur.id, cur.owner
                            )));
                        }
                        if eff_owner != caller && eff_owner != cur.owner {
                            return Err(deny(format!(
                                "caller '{caller}' cannot spoof owner '{eff_owner}' on node '{}'",
                                cur.id
                            )));
                        }
                        if is_protected_node(&rules, Some(cur.id.as_str()), &cur.tags)
                            && !is_privileged
                        {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{}'",
                                cur.id
                            )));
                        }
                        let final_tags = if norm_tags.is_empty() {
                            cur.tags.clone()
                        } else {
                            for tag in &norm_tags {
                                if !cur.has_tag(tag) {
                                    check_tag_grant(
                                        &rules,
                                        &caller,
                                        Some(cur.id.as_str()),
                                        tag,
                                        is_privileged,
                                        &delegated,
                                    )?;
                                }
                            }
                            let removed: Vec<&String> =
                                cur.tags.iter().filter(|t| !norm_tags.contains(t)).collect();
                            for tag in &removed {
                                if is_protected_tag(&rules, tag) && !is_privileged {
                                    return Err(deny(format!(
                                        "caller '{caller}' cannot remove protected tag '{tag}' on '{}'",
                                        cur.id
                                    )));
                                }
                            }
                            if !is_human {
                                reject_non_human_privileged_tag_removal(
                                    backend,
                                    &rules,
                                    &caller,
                                    &cur.id,
                                    &removed,
                                )?;
                            }
                            norm_tags
                        };
                        let next_owner = eff_owner.to_string();
                        let mut next = cur;
                        next.owner = next_owner;
                        next.tags = final_tags;
                        next.body = body.clone();
                        next.version += 1;
                        staged.insert(next.id.clone(), Some(next));
                    }
                }
            }
            CommitOp::PatchNode { id, patch, .. } => {
                let nid = id.trim();
                check_state_namespace(nid, &caller)?;
                if (nid.starts_with("human:") || nid.starts_with("agent:"))
                    && !is_privileged
                    && !is_self_or_owned_actor_node(&caller, nid)
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify actor node '{nid}'"
                    )));
                }
                let create_only = has_create_if_absent_node_pre(preconditions, nid);
                let existing = if let Some(s) = staged.get(nid) {
                    s.clone()
                } else if create_only {
                    None
                } else {
                    read_active_node(backend, nid)?
                };
                if nid == HOST_SEAL_KEY_NODE_ID
                    && !existing
                        .as_ref()
                        .is_some_and(|cur| has_canonical_owner_only_tag(&cur.tags))
                {
                    return Err(deny(format!(
                        "'{nid}' must exist and carry visibility:owner_only before patch"
                    )));
                }
                match existing {
                    Some(mut cur) => {
                        check_node_vis_opaque(&caller, &cur, is_privileged)?;
                        if is_protected_node(&rules, Some(nid), &cur.tags) && !is_privileged {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                        apply_json_merge_patch(&mut cur.body, patch)
                            .map_err(CommitError::Validation)?;
                        cur.version += 1;
                        staged.insert(cur.id.clone(), Some(cur));
                    }
                    None => {
                        if is_protected_node_id(&rules, nid) && !is_privileged {
                            return Err(deny(format!(
                                "caller '{caller}' cannot modify protected node '{nid}'"
                            )));
                        }
                        if create_only {
                            let mut body = serde_json::json!({});
                            apply_json_merge_patch(&mut body, patch)
                                .map_err(CommitError::Validation)?;
                            staged.insert(
                                nid.to_string(),
                                Some(Node {
                                    id: nid.to_string(),
                                    tags: Vec::new(),
                                    owner: caller.clone(),
                                    body,
                                    version: 1,
                                    updated_at: 0,
                                    deleted: false,
                                }),
                            );
                        }
                    }
                }
            }
            CommitOp::DeleteNode { id, .. } => {
                let nid = id.trim();
                check_state_namespace(nid, &caller)?;
                if is_protected_node_id(&rules, nid) && !is_privileged {
                    return Err(deny(format!(
                        "caller '{caller}' cannot delete protected node '{nid}'"
                    )));
                }
                if (nid.starts_with("human:") || nid.starts_with("agent:"))
                    && !is_privileged
                    && !is_self_or_owned_actor_node(&caller, nid)
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot delete actor node '{nid}'"
                    )));
                }
                if let Some(cur) = lookup_node(backend, &staged, nid)? {
                    check_node_vis_opaque(&caller, &cur, is_privileged)?;
                    if is_protected_node(&rules, Some(nid), &cur.tags) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete protected node '{nid}'"
                        )));
                    }
                    if !is_privileged && cur.owner != caller {
                        return Err(deny(format!(
                            "caller '{caller}' cannot delete node '{nid}' owned by '{}'",
                            cur.owner
                        )));
                    }
                    for t in &cur.tags {
                        if is_protected_tag(&rules, t) && !is_privileged {
                            return Err(deny(format!(
                                "caller '{caller}' cannot delete node '{}' carrying protected tag '{t}'",
                                cur.id
                            )));
                        }
                    }
                    if !is_human {
                        let all_tags: Vec<&String> = cur.tags.iter().collect();
                        reject_non_human_privileged_tag_removal(
                            backend, &rules, &caller, nid, &all_tags,
                        )?;
                    }
                    staged.insert(nid.to_string(), None);
                }
            }
            CommitOp::AddTags { id, tags, .. } => {
                let nid = id.trim();
                check_state_namespace(nid, &caller)?;
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if (nid.starts_with("human:") || nid.starts_with("agent:"))
                    && !is_privileged
                    && !is_self_or_owned_actor_node(&caller, nid)
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify tags on actor node '{nid}'"
                    )));
                }
                if !(is_privileged || (is_human && nid == caller))
                    && norm.iter().any(|t| t == "human")
                {
                    return Err(deny(format!("caller '{caller}' cannot assign 'human' tag")));
                }
                let existing = lookup_node(backend, &staged, nid)?;
                if let Some(ref cur) = existing {
                    check_node_vis_opaque(&caller, cur, is_privileged)?;
                }
                let cur_tags = existing.as_ref().map_or(&[][..], |n| n.tags.as_slice());
                if is_protected_node(&rules, Some(nid), cur_tags) && !is_privileged {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify tags on protected node '{nid}'"
                    )));
                }
                for tag in &norm {
                    if !cur_tags.contains(tag) {
                        check_tag_grant(
                            &rules,
                            &caller,
                            Some(nid),
                            tag,
                            is_privileged,
                            &delegated,
                        )?;
                    }
                }
                if let Some(mut cur) = existing {
                    let mut merged: BTreeSet<String> = cur.tags.into_iter().collect();
                    merged.extend(norm);
                    cur.tags = merged.into_iter().collect();
                    cur.version += 1;
                    staged.insert(cur.id.clone(), Some(cur));
                }
            }
            CommitOp::RemoveTags { id, tags, .. } => {
                let nid = id.trim();
                check_state_namespace(nid, &caller)?;
                let norm = normalize_tags(tags).map_err(CommitError::Validation)?;
                if nid == HOST_SEAL_KEY_NODE_ID
                    && (tags_have_owner_only(&norm) || tags_have_owner_only(tags))
                {
                    return Err(deny(format!(
                        "cannot strip visibility:owner_only from '{nid}'"
                    )));
                }
                if (nid.starts_with("human:") || nid.starts_with("agent:"))
                    && !is_privileged
                    && !is_self_or_owned_actor_node(&caller, nid)
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot modify tags on actor node '{nid}'"
                    )));
                }
                let existing = lookup_node(backend, &staged, nid)?;
                if let Some(ref cur) = existing {
                    check_node_vis_opaque(&caller, cur, is_privileged)?;
                }
                let cur_tags = existing.as_ref().map_or(&[][..], |n| n.tags.as_slice());
                if is_protected_node(&rules, Some(nid), cur_tags) && !is_privileged {
                    return Err(deny(format!(
                        "caller '{caller}' cannot remove tags on protected node '{nid}'"
                    )));
                }
                for tag in &norm {
                    if is_protected_tag(&rules, tag) && !is_privileged {
                        return Err(deny(format!(
                            "caller '{caller}' cannot remove protected tag '{tag}' on '{nid}'"
                        )));
                    }
                }
                if !is_human {
                    let refs: Vec<&String> = norm.iter().collect();
                    reject_non_human_privileged_tag_removal(backend, &rules, &caller, nid, &refs)?;
                }
                if let Some(mut cur) = existing {
                    cur.tags.retain(|t| !norm.contains(t));
                    cur.version += 1;
                    staged.insert(cur.id.clone(), Some(cur));
                }
            }
            CommitOp::PutEdge { src, dst, kind, .. } => {
                let k = validate_put_edge_kind(kind.as_deref())
                    .map_err(CommitError::Validation)?;
                let s = src.trim();
                if k == EDGE_KIND_OWNED_BY {
                    validate_owned_by_put(backend, &caller, s, dst, &mut staged_owned_by)?;
                } else if (is_actor_principal(s)
                    || rules
                        .caller_subject_edge_kinds
                        .iter()
                        .any(|ek| ek.eq_ignore_ascii_case(&k)))
                    && s != caller
                {
                    return Err(deny(format!(
                        "actor-subject edge '{k}' requires src == caller '{caller}', got '{s}'"
                    )));
                }
                if let Some(cur) = lookup_node(backend, &staged, s)? {
                    check_node_vis_opaque(&caller, &cur, is_privileged)?;
                }
            }
            CommitOp::DeleteEdge { src, kind, .. } => {
                let k = validate_edge_kind(kind.as_deref())
                    .map_err(CommitError::Validation)?;
                let s = src.trim();
                if k == EDGE_KIND_OWNED_BY {
                    return Err(deny(format!(
                        "edge '{EDGE_KIND_OWNED_BY}' on '{s}' is immutable and cannot be deleted"
                    )));
                }
                if (is_actor_principal(s)
                    || rules
                        .caller_subject_edge_kinds
                        .iter()
                        .any(|ek| ek.eq_ignore_ascii_case(&k)))
                    && s != caller
                {
                    return Err(deny(format!(
                        "actor-subject edge '{k}' delete requires src == caller '{caller}', got '{s}'"
                    )));
                }
                if let Some(cur) = lookup_node(backend, &staged, s)? {
                    check_node_vis_opaque(&caller, &cur, is_privileged)?;
                }
            }
            CommitOp::EmitEvent { kind, target, .. } => {
                let low = kind.trim().to_ascii_lowercase();
                if low.starts_with("node.") || low.starts_with("table.") || low.starts_with("edge.")
                {
                    return Err(deny(format!(
                        "caller '{caller}' cannot emit reserved structural event kind '{kind}'"
                    )));
                }
                if !is_privileged {
                    let tgt = target.trim();
                    for pfx in &rules.self_target_event_prefixes {
                        if !pfx.is_empty() && low.starts_with(pfx.to_ascii_lowercase().as_str()) {
                            let suffix = tgt.strip_prefix("agent:").unwrap_or(tgt);
                            if !is_authorized_self_target_caller(&caller, suffix) && tgt != caller {
                                return Err(deny(format!(
                                    "caller '{caller}' cannot emit '{kind}' targeting '{tgt}'"
                                )));
                            }
                        }
                    }
                }
            }
            CommitOp::TablePut {
                table, pk, silent, ..
            }
            | CommitOp::TablePatch {
                table, pk, silent, ..
            }
            | CommitOp::TableDelete {
                table, pk, silent, ..
            } => {
                let t = check_table_write_access(
                    &rules,
                    table,
                    *silent,
                    &caller,
                    is_privileged,
                    multi_user,
                )?;
                let enforce_self_pk = multi_user || !is_privileged;
                if enforce_self_pk
                    && rules
                        .self_pk_tables
                        .iter()
                        .any(|st| st.eq_ignore_ascii_case(&t))
                {
                    let pk_str = pk.display_key();
                    if !self_pk_op_matches_caller(&t, &pk_str, &caller, op) {
                        return Err(deny(format!(
                            "caller '{caller}' cannot write row '{pk_str}' in self-keyed table '{table}'"
                        )));
                    }
                }
            }
        }
    }

    // Also reject malformed `policy:protected_writes` documents before commit so an invalid doc
    // cannot be persisted and block subsequent writes.
    if let Some(Some(pw_node)) = staged.get(POLICY_PROTECTED_WRITES) {
        let doc = serde_json::from_value::<PolicyProtectedWritesDoc>(pw_node.body.clone())
            .map_err(|e| CommitError::Validation(format!("invalid '{POLICY_PROTECTED_WRITES}': {e}")))?;
        if doc.enforce_leases {
            return Err(deny(
                "standalone impromptu-postgres-store cannot enable policy:protected_writes.enforce_leases; route via `imp store`"
                    .into(),
            ));
        }
    }

    Ok((
        Caller::raw(caller),
        delegated.into_iter().collect(),
        multi_user.then_some(effective_priv),
    ))
}

async fn drain_watch(
    backend: &Arc<dyn StoreBackend>,
    last_seq: &mut u64,
    handles: Option<&[Handle]>,
    filter: Option<&WatchFilter>,
    sink: &RpcChunkSink<StoreEvent>,
) -> Result<bool, RpcError> {
    loop {
        let b = Arc::clone(backend);
        let since = *last_seq;
        let handles_owned = handles.map(<[Handle]>::to_vec);
        let filter_owned = filter.cloned();
        let (matched, next_since, has_more) = run_blocking(move || {
            let page = b
                .query_events_page(&EventsPageQuery {
                    since_seq: since,
                    limit: Some(WATCH_PAGE_LIMIT),
                    ..Default::default()
                })
                .map_err(internal_err)?;
            let isolated = b.isolated_edge_kinds();
            let mut out = Vec::new();
            let mut max_seq = since;
            for ev in page.events {
                if ev.seq > max_seq {
                    max_seq = ev.seq;
                }
                if let Some(ref hs) = handles_owned {
                    if !event_matches_handles_isolated(&ev, hs, &isolated) {
                        continue;
                    }
                }
                if let Some(ref wf) = filter_owned {
                    let del_tags = (!ev.target.is_empty()
                        && ev.kind == EVENT_KIND_NODE_DELETED
                        && ev.payload.get("tags").is_none())
                    .then(|| b.deleted_node_tags(&ev.target))
                    .flatten()
                    .unwrap_or_default();
                    if !wf.matches_event_with_context(&ev, &del_tags, &isolated) {
                        continue;
                    }
                }
                out.push(ev);
            }
            let adv = page.next_seq.unwrap_or(max_seq).max(max_seq);
            Ok((out, adv, page.has_more && adv > since))
        })
        .await?;
        for ev in matched {
            let seq = ev.seq;
            if sink.send(ev).await.is_err() {
                return Ok(false);
            }
            if seq > *last_seq {
                *last_seq = seq;
            }
        }
        if next_since > *last_seq {
            *last_seq = next_since;
        }
        if !has_more {
            return Ok(true);
        }
    }
}

fn build_standalone_registry(
    opener: Arc<dyn StoreServerBackendOpener>,
    env: &BTreeMap<String, String>,
    shutdown: CancellationToken,
) -> Result<RpcRegistry, String> {
    let stores = Arc::new(SessionStores::new(Arc::clone(&opener)));
    let auth = StandaloneAuth::from_env_map(env);
    let advertised: Arc<OnceLock<Vec<MethodSpec>>> = Arc::new(OnceLock::new());

    let mut reg = RpcRegistry::new();
    let (auth_hello, adv_hello) = (auth.clone(), Arc::clone(&advertised));
    reg.register_rpc(METHOD_PLUGIN_HELLO, move |params: HelloParams| {
        let (a, adv) = (auth_hello.clone(), Arc::clone(&adv_hello));
        async move {
            validate_rpc_version(PLUGIN_NAME, params.rpc_version)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            a.verify_hello(params.auth_token.as_deref())?;
            Ok(HelloReply {
                rpc_version: CORE_PLUGIN_RPC_VERSION,
                name: Some(PLUGIN_NAME.to_string()),
                version: Some(PLUGIN_VERSION.to_string()),
                methods: adv.get().cloned().unwrap_or_default(),
                ..Default::default()
            })
        }
    })?;
    let sd_notify = shutdown.clone();
    reg.register_notify(METHOD_PLUGIN_SHUTDOWN, move |_: ShutdownParams| {
        let sd = sd_notify.clone();
        async move {
            sd.cancel();
            Ok(())
        }
    })?;
    let auth_tools = auth.clone();
    reg.register_rpc(METHOD_TOOLS_LIST, move |_: ToolsListParams| {
        let a = auth_tools.clone();
        async move {
            a.require_auth()?;
            Ok(ToolsListResult::default())
        }
    })?;

    let (st, op, a) = (Arc::clone(&stores), Arc::clone(&opener), auth.clone());
    reg.register_rpc(METHOD_STORE_OPEN, move |p: StoreOpenParams| {
        let (st, op, a) = (Arc::clone(&st), Arc::clone(&op), a.clone());
        async move {
            a.require_auth()?;
            let read_only = p.read_only;
            let (opened, head_seq, isolated, mutable) = run_blocking(move || {
                let opened = op.open_backend(&p)?;
                let seq = head_seq_sync(opened.backend.as_ref())?;
                let isolated = opened.backend.isolated_edge_kinds();
                let mutable = if opened.protected_writes {
                    load_effective_rules(opened.backend.as_ref())
                        .map(|r| r.mutable_tag_prefixes)
                        .unwrap_or_else(|_| opened.backend.mutable_tag_prefixes())
                } else {
                    opened.backend.mutable_tag_prefixes()
                };
                Ok((opened, seq, isolated, mutable))
            })
            .await?;
            let path = opened.path.as_deref().map(redact_store_uri);
            let backend_name = opened.backend_name;
            let store_id = st
                .insert(StoreSlot {
                    backend: opened.backend,
                    read_only,
                    protected_writes: opened.protected_writes,
                })
                .await;
            Ok(StoreOpenResult {
                store_id,
                backend: backend_name,
                path,
                head_seq,
                isolated_edge_kinds: isolated,
                mutable_tag_prefixes: mutable,
            })
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_OPEN_SIBLING, move |p: StoreOpenSiblingParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let parent = st.get(&p.store_id).await?;
            let primary_base = parent
                .backend
                .path()
                .and_then(|x| x.file_name())
                .and_then(|n| n.to_str());
            let filename = validate_sibling_filename(&p.filename, primary_base)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            let parent_be = Arc::clone(&parent.backend);
            let maybe = run_blocking(move || {
                let Some(sib) = parent_be.open_sibling(&filename).map_err(internal_err)? else {
                    return Ok(None);
                };
                let seq = head_seq_sync(sib.as_ref())?;
                let path = sib.path().map(|x| redact_store_uri(&x.to_string_lossy()));
                let isolated = sib.isolated_edge_kinds();
                let mutable = sib.mutable_tag_prefixes();
                Ok(Some((sib, seq, path, isolated, mutable)))
            })
            .await?;
            let opened = match maybe {
                None => None,
                Some((sib, head_seq, path, isolated_edge_kinds, mutable_tag_prefixes)) => {
                    let store_id = st
                        .insert(StoreSlot {
                            backend: sib,
                            read_only: parent.read_only,
                            protected_writes: parent.protected_writes,
                        })
                        .await;
                    Some(StoreOpenResult {
                        store_id,
                        backend: crate::server::STORE_BACKEND_POSTGRES.to_string(),
                        path,
                        head_seq,
                        isolated_edge_kinds,
                        mutable_tag_prefixes,
                    })
                }
            };
            Ok(StoreOpenSiblingResult { opened })
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_CLOSE, move |p: StoreCloseParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            Ok(StoreCloseResult {
                closed: st.remove(&p.store_id).await,
            })
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_ENSURE_TABLE, move |p: StoreEnsureTableParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                slot.backend
                    .ensure_table_spec(&p.spec)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_uri_passwords_in_text(&e)))?;
                Ok(StoreOkResult { ok: true })
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_DROP_TABLE, move |p: StoreDropTableParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let table = validate_droppable_table(&p.table).map_err(|e| {
                RpcError::new(RpcErrorCode::InvalidParams, redact_uri_passwords_in_text(&e))
            })?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let dropped = slot
                    .backend
                    .drop_table(&table)
                    .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, redact_uri_passwords_in_text(&e)))?;
                Ok(StoreDropTableResult { dropped })
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_READ, move |p: StoreReadParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || slot.backend.read(p.req).map_err(internal_err)).await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(
        METHOD_STORE_ACTIVE_NODES_PAGE,
        move |p: StoreActiveNodesPageParams| {
            let (st, a) = (Arc::clone(&st), a.clone());
            async move {
                a.require_auth()?;
                let slot = st.get(&p.store_id).await?;
                run_blocking(move || {
                    slot.backend
                        .active_nodes_page(p.after_id.as_deref(), p.limit)
                        .map_err(internal_err)
                })
                .await
            }
        },
    )?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_TAGGED_PAGE, move |p: StoreTaggedPageParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || slot.backend.query_tagged_page(&p.req).map_err(internal_err)).await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_INCOMING_TREE, move |p: StoreIncomingTreeParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || slot.backend.query_incoming_tree(&p.req).map_err(internal_err))
                .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_EVENTS_PAGE, move |p: StoreEventsPageParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || slot.backend.query_events_page(&p.req).map_err(internal_err)).await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(
        METHOD_STORE_TRY_READ_TABLE,
        move |p: StoreTryReadTableParams| {
            let (st, a) = (Arc::clone(&st), a.clone());
            async move {
                a.require_auth()?;
                let slot = st.get(&p.store_id).await?;
                run_blocking(move || {
                    let result = slot
                        .backend
                        .try_read_table_spec(&p.spec, p.req)
                        .map_err(internal_err)?;
                    Ok(StoreTryReadTableResult { result })
                })
                .await
            }
        },
    )?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_TABLE_REVS, move |p: StoreTableRevsParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || {
                let revs = slot.backend.table_revs(&p.tables).map_err(internal_err)?;
                Ok(StoreTableRevsResult { revs })
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_COMMIT, move |p: StoreCommitParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let (caller, delegated_tags, caller_privilege) =
                    authorize_and_validate_commit(slot.backend.as_ref(), slot.protected_writes, &p)
                        .map_err(commit_err_rpc)?;
                for k in p.isolated_edge_kinds.iter().take(32) {
                    if let Ok(valid) = validate_edge_kind(Some(k)) {
                        slot.backend.isolate_edge_kind(&valid);
                    }
                }
                let stamped_ops = stamp_ops_for_caller(&caller.principal, &p.ops);
                let meta = CommitMeta {
                    client_op_id: p.client_op_id,
                    request_hash: p.request_hash,
                    delegated_tags,
                    initiating_principal: p.initiating_principal,
                    provenance: p.provenance,
                    wake_token: None,
                    caller_privilege,
                    wake_verified: false,
                };
                slot.backend
                    .commit_with_meta(&caller.principal, &p.preconditions, &stamped_ops, &meta)
                    .map_err(commit_err_rpc)
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_RESERVE_OP, move |p: StoreReserveOpParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let caller = canonicalize_op_caller(slot.backend.as_ref(), &p.caller)?;
                slot.backend
                    .reserve_op(&caller, &p.client_op_id, &p.boot_id, &p.request_hash)
                    .map_err(commit_err_rpc)
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_RENEW_OP, move |p: StoreRenewOpParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let caller = canonicalize_op_caller(slot.backend.as_ref(), &p.caller)?;
                slot.backend
                    .renew_op(&caller, &p.client_op_id, &p.boot_id)
                    .map_err(commit_err_rpc)
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_COMPLETE_OP, move |p: StoreCompleteOpParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let caller = canonicalize_op_caller(slot.backend.as_ref(), &p.caller)?;
                slot.backend
                    .complete_op(&caller, &p.client_op_id, &p.boot_id, p.completion)
                    .map_err(commit_err_rpc)
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(
        METHOD_STORE_FAIL_OP_UNKNOWN,
        move |p: StoreFailOpUnknownParams| {
            let (st, a) = (Arc::clone(&st), a.clone());
            async move {
                a.require_auth()?;
                let slot = st.get_writable(&p.store_id).await?;
                run_blocking(move || {
                    let caller = canonicalize_op_caller(slot.backend.as_ref(), &p.caller)?;
                    let record = slot
                        .backend
                        .fail_op_unknown(&caller, &p.client_op_id, &p.boot_id)
                        .map_err(commit_err_rpc)?;
                    Ok(StoreOpStatusResult {
                        record,
                        commit: None,
                    })
                })
                .await
            }
        },
    )?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_OP_STATUS, move |p: StoreOpStatusParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || {
                let caller = canonicalize_op_caller(slot.backend.as_ref(), &p.caller)?;
                match p.expected_request_hash {
                    Some(req_hash) => slot
                        .backend
                        .lookup_commit_dedupe(&caller, &p.client_op_id, &req_hash)
                        .map(|commit| StoreOpStatusResult {
                            record: None,
                            commit,
                        })
                        .map_err(commit_err_rpc),
                    None => slot
                        .backend
                        .op_status(&caller, &p.client_op_id, &p.current_boot_id)
                        .map(|record| StoreOpStatusResult {
                            record,
                            commit: None,
                        })
                        .map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InvalidParams,
                                redact_uri_passwords_in_text(&e),
                            )
                        }),
                }
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_PRUNE_EVENTS, move |p: StorePruneEventsParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get_writable(&p.store_id).await?;
            run_blocking(move || {
                let deleted = slot
                    .backend
                    .prune_events_through(p.through_seq)
                    .map_err(internal_err)?;
                Ok(StorePruneEventsResult { deleted })
            })
            .await
        }
    })?;

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_EXPORT, move |p: StoreExportParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let slot = st.get(&p.store_id).await?;
            run_blocking(move || slot.backend.export(p.req).map_err(internal_err)).await
        }
    })?;

    if has_registered_scratch_simulator() {
        let (st, a) = (Arc::clone(&stores), auth.clone());
        reg.register_rpc(
            METHOD_STORE_SIMULATE_SCRATCH,
            move |p: StoreSimulateScratchParams| {
                let (st, a) = (Arc::clone(&st), a.clone());
                async move {
                    a.require_auth()?;
                    let maybe_be = match p.store_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        Some(id) => Some(st.get(id).await?.backend),
                        None => None,
                    };
                    run_blocking(move || {
                        simulate_scratch_with_registered(
                            maybe_be.as_deref(),
                            &p.known_tables,
                            &p.req,
                        )
                        .map_err(|e| {
                            RpcError::new(
                                RpcErrorCode::InvalidParams,
                                redact_uri_passwords_in_text(&e),
                            )
                        })
                    })
                    .await
                }
            },
        )?;
    }

    let (st, a) = (Arc::clone(&stores), auth.clone());
    reg.register_rpc(METHOD_STORE_FILE_ACTION, move |p: StoreFileActionParams| {
        let (st, a) = (Arc::clone(&st), a.clone());
        async move {
            a.require_auth()?;
            let rel = validate_store_relative_path(&p.path)
                .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
            if let StoreFileAction::Write { ref data, .. } = p.action {
                if data.len() > MAX_STORE_FILE_ACTION_BYTES {
                    return Err(RpcError::new(
                        RpcErrorCode::InvalidParams,
                        format!(
                            "store file_action write exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes limit (got {})",
                            data.len()
                        ),
                    ));
                }
            }
            let is_write = matches!(
                p.action,
                StoreFileAction::Write { .. } | StoreFileAction::Delete
            );
            let slot = if is_write {
                st.get_writable(&p.store_id).await?
            } else {
                st.get(&p.store_id).await?
            };
            run_blocking(move || slot.backend.file_action(&rel, p.action).map_err(internal_err))
                .await
        }
    })?;

    let (st, a, sd_watch) = (Arc::clone(&stores), auth, shutdown);
    reg.register_stream(
        METHOD_STORE_WATCH,
        move |p: StoreWatchParams, sink, cancel| {
            let (st, a, sd) = (Arc::clone(&st), a.clone(), sd_watch.clone());
            async move {
                a.require_auth()?;
                let filter = match p.filter.as_ref() {
                    Some(raw) => {
                        let norm = raw
                            .normalized()
                            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
                        (!norm.is_empty()).then_some(norm)
                    }
                    None => None,
                };
                let backend = st.get(&p.store_id).await?.backend;
                let mut sub = match (&p.handles, filter.as_ref()) {
                    (hs, Some(wf)) => backend.subscribe_filtered(hs.as_deref(), wf),
                    (Some(hs), None) => backend.subscribe(hs),
                    (None, None) => backend.subscribe_all(),
                };
                let mut last_seq = p.since_seq.unwrap_or(0);
                if !drain_watch(
                    &backend,
                    &mut last_seq,
                    p.handles.as_deref(),
                    filter.as_ref(),
                    &sink,
                )
                .await?
                {
                    return Ok(StoreWatchEnded {
                        stopped: "closed".into(),
                        last_seq,
                    });
                }
                let mut poll = p.poll_ms.filter(|&ms| ms > 0).map(|ms| {
                    let mut iv = tokio::time::interval(Duration::from_millis(ms));
                    iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                    iv
                });
                let stopped = loop {
                    tokio::select! {
                        _ = cancel.cancelled() => break "cancelled",
                        _ = sd.cancelled() => break "shutdown",
                        maybe = sub.recv() => {
                            if maybe.is_none() {
                                break "closed";
                            }
                            while sub.try_recv().is_some() {}
                            if !drain_watch(
                                &backend,
                                &mut last_seq,
                                p.handles.as_deref(),
                                filter.as_ref(),
                                &sink,
                            )
                            .await?
                            {
                                break "closed";
                            }
                        }
                        _ = async {
                            match poll.as_mut() {
                                Some(iv) => { iv.tick().await; }
                                None => std::future::pending::<()>().await,
                            }
                        } => {
                            if !drain_watch(
                                &backend,
                                &mut last_seq,
                                p.handles.as_deref(),
                                filter.as_ref(),
                                &sink,
                            )
                            .await?
                            {
                                break "closed";
                            }
                        }
                    }
                };
                Ok(StoreWatchEnded {
                    stopped: stopped.into(),
                    last_seq,
                })
            }
        },
    )?;

    let _ = advertised.set(reg.specs());
    Ok(reg)
}

pub(crate) async fn serve_postgres_store_io<R, W>(
    opener: Arc<dyn StoreServerBackendOpener>,
    env: &BTreeMap<String, String>,
    reader: R,
    writer: W,
) -> Result<(), String>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let shutdown = CancellationToken::new();
    let reg = build_standalone_registry(opener, env, shutdown.clone())?;
    RpcPeer::serve(
        BufReader::with_capacity(RPC_BUF_BYTES, reader),
        writer,
        reg,
        Some(shutdown),
    )
    .await;
    Ok(())
}

pub(crate) async fn serve_postgres_store_stdio(
    opener: Arc<dyn StoreServerBackendOpener>,
) -> Result<(), String> {
    if !arm_parent_death_signal() {
        return Ok(());
    }
    let shutdown = CancellationToken::new();
    let sig_shutdown = shutdown.clone();
    let sig_task = tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{signal, SignalKind};
            let mut sigterm = signal(SignalKind::terminate()).ok();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = async {
                    match sigterm.as_mut() {
                        Some(s) => { s.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
        sig_shutdown.cancel();
    });
    let reg = build_standalone_registry(opener, &BTreeMap::new(), shutdown.clone())?;
    RpcPeer::serve_stdio(reg, Some(shutdown)).await;
    sig_task.abort();
    Ok(())
}
