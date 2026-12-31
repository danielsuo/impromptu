//! Typed `core::rpc` contract (`store/*`) shared by `impromptu-store`, external store plugins,
//! and [`crate::rpc_backend::RpcStoreBackend`].

use crate::backend::{
    CommitError, CommitPrivilege, CommitProvenance, CommitResult, EventsPageResult,
    IncomingTreeResult, OpReserveResult, OpStatusRecord, StoreEvent, StoreFileResult,
    StoreReadResult, TaggedPageResult,
};
use impromptu_core::state::{ScratchCommitResponse, StoreExportResult};
pub use crate::pubsub::WatchFilter;
use impromptu_core::plugin::{
    core_contract_methods, TableDecl, CORE_PLUGIN_RPC_VERSION, METHOD_PLUGIN_HELLO,
    METHOD_PLUGIN_SHUTDOWN, METHOD_TOOLS_CALL, METHOD_TOOLS_LIST,
};
use impromptu_core::rpc::{find_contract_method, MethodSpec};
pub use impromptu_core::state::{
    commit_error_to_rpc, rpc_error_to_commit, StoreActiveNodesPageParams, StoreCloseParams,
    StoreCloseResult, StoreCommitParams, StoreCompleteOpParams, StoreDropTableParams,
    StoreDropTableResult, StoreEnsureTableParams, StoreEventsPageParams, StoreExportParams,
    StoreFailOpUnknownParams, StoreFileActionParams, StoreIncomingTreeParams, StoreOkResult,
    StoreOpStatusParams, StoreOpStatusResult, StoreOpenParams, StoreOpenResult,
    StoreOpenSiblingParams, StoreOpenSiblingResult, StorePruneEventsParams, StorePruneEventsResult,
    StoreReadParams, StoreRenewOpParams, StoreReserveOpParams, StoreSimulateScratchParams,
    StoreTableRevsParams, StoreTableRevsResult, StoreTaggedPageParams, StoreTryReadTableParams,
    StoreTryReadTableResult, StoreWatchEnded, StoreWatchParams,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const METHOD_STORE_OPEN: &str = "store/open";
pub const METHOD_STORE_OPEN_SIBLING: &str = "store/open_sibling";
pub const METHOD_STORE_CLOSE: &str = "store/close";
pub const METHOD_STORE_ENSURE_TABLE: &str = "store/ensure_table";
pub const METHOD_STORE_DROP_TABLE: &str = "store/drop_table";
pub const METHOD_STORE_READ: &str = "store/read";
pub const METHOD_STORE_ACTIVE_NODES_PAGE: &str = "store/active_nodes_page";
pub const METHOD_STORE_TAGGED_PAGE: &str = "store/tagged_page";
pub const METHOD_STORE_INCOMING_TREE: &str = "store/incoming_tree";
pub const METHOD_STORE_EVENTS_PAGE: &str = "store/events_page";
pub const METHOD_STORE_TRY_READ_TABLE: &str = "store/try_read_table";
pub const METHOD_STORE_TABLE_REVS: &str = "store/table_revs";
pub const METHOD_STORE_COMMIT: &str = "store/commit";
pub const METHOD_STORE_SIMULATE_SCRATCH: &str = "store/simulate_scratch";
pub const METHOD_STORE_FILE_ACTION: &str = "store/file_action";
pub const METHOD_STORE_RESERVE_OP: &str = "store/reserve_op";
pub const METHOD_STORE_RENEW_OP: &str = "store/renew_op";
pub const METHOD_STORE_COMPLETE_OP: &str = "store/complete_op";
pub const METHOD_STORE_FAIL_OP_UNKNOWN: &str = "store/fail_op_unknown";
pub const METHOD_STORE_OP_STATUS: &str = "store/op_status";
pub const METHOD_STORE_PRUNE_EVENTS: &str = "store/prune_events";
pub const METHOD_STORE_EXPORT: &str = "store/export";
pub const METHOD_STORE_WATCH: &str = "store/watch";
pub const METHOD_STORE_ENSURE_TABLES: &str = "store/ensure_tables";
pub const METHOD_STORE_TABLE_QUERY: &str = "store/table_query";
pub const METHOD_STORE_TABLE_GET: &str = "store/table_get";
pub const METHOD_STORE_TABLE_PUT: &str = "store/table_put";
pub const METHOD_STORE_TABLE_PATCH: &str = "store/table_patch";
pub const METHOD_STORE_TABLE_DELETE: &str = "store/table_delete";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum StoreTableFormat {
    #[default]
    Nested,
    Flat,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreEnsureTablesParams {
    pub tables: Vec<TableDecl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableQueryParams {
    pub table: String,
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableGetParams {
    pub table: String,
    pub pk: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTablePutParams {
    pub table: String,
    pub pk: Option<Value>,
    pub row: Value,
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTablePatchParams {
    pub table: String,
    pub pk: Value,
    pub fields: BTreeMap<String, Value>,
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreTableDeleteParams {
    pub table: String,
    pub pk: Value,
    pub expected_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<StoreTableFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreRowsResult {
    pub rows: Vec<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreRowResult {
    pub row: Option<Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
pub struct StoreDeletedResult {
    pub deleted: bool,
}

pub const RPC_VERSION: u32 = CORE_PLUGIN_RPC_VERSION;

/// Returns the `StoreBackend` `store/*` [`MethodSpec`] entries (1:1 with `impromptu_core::state::store_methods`).
pub fn store_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<StoreOpenParams, StoreOpenResult>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<StoreOpenSiblingParams, StoreOpenSiblingResult>(
            METHOD_STORE_OPEN_SIBLING,
        ),
        MethodSpec::rpc::<StoreCloseParams, StoreCloseResult>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<StoreEnsureTableParams, StoreOkResult>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<StoreDropTableParams, StoreDropTableResult>(METHOD_STORE_DROP_TABLE),
        MethodSpec::rpc::<StoreReadParams, StoreReadResult>(METHOD_STORE_READ),
        MethodSpec::rpc::<StoreActiveNodesPageParams, Vec<crate::backend::Node>>(
            METHOD_STORE_ACTIVE_NODES_PAGE,
        ),
        MethodSpec::rpc::<StoreTaggedPageParams, TaggedPageResult>(METHOD_STORE_TAGGED_PAGE),
        MethodSpec::rpc::<StoreIncomingTreeParams, IncomingTreeResult>(METHOD_STORE_INCOMING_TREE),
        MethodSpec::rpc::<StoreEventsPageParams, EventsPageResult>(METHOD_STORE_EVENTS_PAGE),
        MethodSpec::rpc::<StoreTryReadTableParams, StoreTryReadTableResult>(
            METHOD_STORE_TRY_READ_TABLE,
        ),
        MethodSpec::rpc::<StoreTableRevsParams, StoreTableRevsResult>(METHOD_STORE_TABLE_REVS),
        MethodSpec::rpc::<StoreCommitParams, CommitResult>(METHOD_STORE_COMMIT),
        MethodSpec::rpc::<StoreSimulateScratchParams, ScratchCommitResponse>(
            METHOD_STORE_SIMULATE_SCRATCH,
        ),
        MethodSpec::rpc::<StoreFileActionParams, StoreFileResult>(METHOD_STORE_FILE_ACTION),
        MethodSpec::rpc::<StoreReserveOpParams, OpReserveResult>(METHOD_STORE_RESERVE_OP),
        MethodSpec::rpc::<StoreRenewOpParams, OpStatusRecord>(METHOD_STORE_RENEW_OP),
        MethodSpec::rpc::<StoreCompleteOpParams, OpStatusRecord>(METHOD_STORE_COMPLETE_OP),
        MethodSpec::rpc::<StoreFailOpUnknownParams, StoreOpStatusResult>(
            METHOD_STORE_FAIL_OP_UNKNOWN,
        ),
        MethodSpec::rpc::<StoreOpStatusParams, StoreOpStatusResult>(METHOD_STORE_OP_STATUS),
        MethodSpec::rpc::<StorePruneEventsParams, StorePruneEventsResult>(
            METHOD_STORE_PRUNE_EVENTS,
        ),
        MethodSpec::rpc::<StoreExportParams, StoreExportResult>(METHOD_STORE_EXPORT),
        MethodSpec::stream::<StoreWatchParams, StoreEvent, StoreWatchEnded>(METHOD_STORE_WATCH),
    ]
}

/// Returns the host-side `store/*` table-bridge [`MethodSpec`] entries.
pub fn store_host_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<StoreEnsureTablesParams, StoreOkResult>(METHOD_STORE_ENSURE_TABLES),
        MethodSpec::rpc::<StoreTableQueryParams, StoreRowsResult>(METHOD_STORE_TABLE_QUERY),
        MethodSpec::rpc::<StoreTableGetParams, StoreRowResult>(METHOD_STORE_TABLE_GET),
        MethodSpec::rpc::<StoreTablePutParams, StoreRowResult>(METHOD_STORE_TABLE_PUT),
        MethodSpec::rpc::<StoreTablePatchParams, StoreRowResult>(METHOD_STORE_TABLE_PATCH),
        MethodSpec::rpc::<StoreTableDeleteParams, StoreDeletedResult>(METHOD_STORE_TABLE_DELETE),
    ]
}

/// Returns the untyped `StoreBackend` contract [`MethodSpec`] entries.
pub fn store_backend_methods() -> Vec<MethodSpec> {
    vec![
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_OPEN),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_CLOSE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_ENSURE_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_READ),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_TRY_READ_TABLE),
        MethodSpec::rpc::<Value, Value>(METHOD_STORE_COMMIT),
        MethodSpec::stream::<Value, Value, Value>(METHOD_STORE_WATCH),
    ]
}

/// Full [`MethodSpec`] catalog exposed by a standalone `store` `plugin.toml` binary.
pub fn methods() -> Vec<MethodSpec> {
    let contracts = core_contract_methods();
    let mut out: Vec<MethodSpec> = [
        METHOD_PLUGIN_HELLO,
        METHOD_PLUGIN_SHUTDOWN,
        METHOD_TOOLS_LIST,
        METHOD_TOOLS_CALL,
    ]
    .into_iter()
    .filter_map(|m| find_contract_method(&contracts, m).cloned())
    .collect();
    out.extend(store_methods());
    out
}

pub mod export {
    //! Bounded, cursor-paginated, read-only Store export contract (`store/export`).
    //!
    //! Used by pure-Rust store mirrors (such as `impromptu-postgres-store mirror`) to stream
    //! active and deleted `nodes`, `node_tag_index`, `edges`, compacted `events`, discovered
    //! non-builtin ORM tables, and optional `blobs/` metadata over `core::rpc` without pulling
    //! SQLite into downstream backend crates or buffering entire tables in memory.

    pub use impromptu_core::state::{
        approx_row_bytes, clamp_export_limit, table_spec_meta_key, write_store_export_ndjson,
        ExportBlobMeta, ExportEdgeCursor, ExportTableInfo, ExportTableKey, ExportTagCursor,
        StoreExportManifest, StoreExportRecord, StoreExportRequest, StoreExportResult,
        DEFAULT_EXPORT_LIMIT, EXPORT_BLOBS_PREFIX, MAX_EXPORT_LIMIT, MAX_EXPORT_PAGE_BYTES,
        STORE_META_TABLE_SPEC_PREFIX,
    };
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    /// Builds a bounded page of [`ExportBlobMeta`] from an in-memory `path -> bytes` map.
    pub(crate) fn export_memory_blobs(
        files: &BTreeMap<String, Vec<u8>>,
        after_path: Option<&str>,
        limit: Option<usize>,
    ) -> StoreExportResult {
        use std::ops::Bound;
        let cap = clamp_export_limit(limit);
        let start = match after_path {
            Some(p) => Bound::Excluded(p),
            None => Bound::Included(EXPORT_BLOBS_PREFIX),
        };
        let mut rows = Vec::new();
        let mut has_more = false;
        for (path, data) in files.range::<str, _>((start, Bound::Unbounded)) {
            if !path.starts_with(EXPORT_BLOBS_PREFIX) {
                if path.as_str() > EXPORT_BLOBS_PREFIX {
                    break;
                }
                continue;
            }
            if rows.len() == cap {
                has_more = true;
                break;
            }
            rows.push(ExportBlobMeta {
                path: path.clone(),
                sha256: hex::encode(Sha256::digest(data)),
                size_bytes: u64::try_from(data.len()).unwrap_or(u64::MAX),
            });
        }
        let next_cursor = has_more.then(|| rows.last().map(|r| r.path.clone())).flatten();
        StoreExportResult::Blobs { rows, next_cursor }
    }

    pub(crate) fn count_memory_blobs<'a>(paths: impl Iterator<Item = &'a String>) -> u64 {
        paths.filter(|p| p.starts_with(EXPORT_BLOBS_PREFIX)).count() as u64
    }

}

pub(crate) struct CommitStampCtx<'a> {
    pub secret: Option<&'a [u8; 32]>,
    pub scope: Option<&'a str>,
    pub server_multi_user: bool,
    pub resolver: Option<&'a crate::backend::CommitAuthResolver>,
}

fn resolve_rpc_principal_auth(
    ctx: &CommitStampCtx<'_>,
    store: &crate::store::Store,
    principal: &str,
    is_mu: bool,
) -> Result<(CommitPrivilege, CommitProvenance, bool), CommitError> {
    use crate::backend::{
        is_human_principal, node_has_tag_ci, node_is_active_owner, node_is_revoked,
        read_active_backend_node, resolve_store_members_caller_auth_with_revocation,
        CommitAuthResolver, DEFAULT_HUMAN_PRINCIPAL,
    };
    let p = principal.trim();
    let backend = store.backend();
    let hook_res = store
        .hooks_context_snapshot()
        .and_then(|c| c.extensions.get::<CommitAuthResolver>());
    if let Some(r) = ctx.resolver.or(hook_res.as_deref()) {
        if let Some(a) = r.resolve(backend.as_ref(), p).map_err(CommitError::Backend)? {
            if a.multi_user || !is_mu {
                let prov = a.provenance.unwrap_or(if a.multi_user {
                    CommitProvenance::UntrustedData
                } else {
                    CommitProvenance::Directive
                });
                return Ok((a.privilege, prov, true));
            }
        }
    }
    if let Some(a) = resolve_store_members_caller_auth_with_revocation(backend.as_ref(), p)
        .map_err(CommitError::Backend)?
    {
        return Ok((a.privilege, a.provenance.unwrap_or(CommitProvenance::UntrustedData), true));
    }
    if !is_mu {
        return Ok((CommitPrivilege::Owner, CommitProvenance::Directive, false));
    }
    if p.eq_ignore_ascii_case(DEFAULT_HUMAN_PRINCIPAL) || !is_human_principal(p) {
        return Ok((CommitPrivilege::None, CommitProvenance::UntrustedData, false));
    }
    let node = read_active_backend_node(backend.as_ref(), p).map_err(CommitError::Backend)?;
    if node.as_ref().is_some_and(node_is_active_owner) {
        Ok((CommitPrivilege::Owner, CommitProvenance::Directive, false))
    } else if node
        .as_ref()
        .is_some_and(|n| node_has_tag_ci(n, "role:guest") || node_is_revoked(n))
    {
        Ok((CommitPrivilege::None, CommitProvenance::UntrustedData, false))
    } else {
        Ok((CommitPrivilege::None, CommitProvenance::Request, false))
    }
}

fn clamp_revoked_rpc_agent(
    store: &crate::store::Store,
    agent: &str,
    is_mu: bool,
    ceil: CommitProvenance,
) -> Result<CommitProvenance, CommitError> {
    if is_mu
        && ceil != CommitProvenance::UntrustedData
        && crate::backend::backend_node_is_revoked(store.backend().as_ref(), agent.trim())
            .map_err(CommitError::Backend)?
    {
        return Ok(CommitProvenance::UntrustedData);
    }
    Ok(ceil)
}

fn verify_and_clamp_wake_token(
    ctx: &CommitStampCtx<'_>,
    store: &crate::store::Store,
    agent: &str,
    tok: &str,
    declared: Option<CommitProvenance>,
    is_mu: bool,
    clamp_against_store: bool,
) -> Result<(String, CommitProvenance), CommitError> {
    let secret = ctx.secret.ok_or_else(|| {
        CommitError::PermissionDenied("permission denied: wake token rejected on unarmed server".into())
    })?;
    let claims = crate::backend::verify_wake_token(secret, ctx.scope, agent, tok, store.now_ms())
        .map_err(CommitError::PermissionDenied)?;
    let mut ceil = claims.provenance;
    if clamp_against_store {
        let (_, init_prov, _) = resolve_rpc_principal_auth(ctx, store, &claims.initiating_principal, is_mu)?;
        ceil = ceil.min(init_prov);
        if let Some(ctrl) = crate::policy::owned_agent_namespace_owner(agent) {
            if resolve_rpc_principal_auth(ctx, store, &ctrl, is_mu)?.1 == CommitProvenance::UntrustedData {
                ceil = CommitProvenance::UntrustedData;
            }
        }
        ceil = clamp_revoked_rpc_agent(store, agent, is_mu, ceil)?;
    }
    let prov = declared.map_or(ceil, |d| d.min(ceil));
    Ok((claims.initiating_principal, prov))
}

/// Stamps server-verified provenance and privilege bounds on an authenticated `store/commit`
/// (`bound = None` for `Admin`/`Unarmed` sessions; `Some(principal)` for principal-bound tokens).
pub(crate) fn stamp_rpc_commit_meta(
    ctx: &CommitStampCtx<'_>,
    bound: Option<String>,
    caller: &crate::backend::Caller,
    store: &crate::store::Store,
    raw: crate::backend::CommitMeta,
) -> Result<crate::backend::CommitMeta, CommitError> {
    use crate::backend::{is_human_principal, store_members_is_populated, CommitMeta};
    let check_mu = || -> Result<bool, CommitError> {
        Ok(ctx.server_multi_user
            || store.is_multi_user().map_err(CommitError::Backend)?
            || store_members_is_populated(store.backend().as_ref()).map_err(CommitError::Backend)?)
    };
    let Some(bound) = bound else {
        if let Some(tok) = raw.wake_token.as_deref() {
            let is_mu = check_mu()?;
            let (init, prov) = verify_and_clamp_wake_token(
                ctx, store, caller.principal.trim(), tok, raw.provenance, is_mu, is_mu,
            )?;
            return Ok(CommitMeta {
                client_op_id: raw.client_op_id,
                request_hash: raw.request_hash,
                delegated_tags: raw.delegated_tags,
                initiating_principal: Some(init),
                provenance: Some(prov),
                wake_token: None,
                caller_privilege: Some(CommitPrivilege::None),
                wake_verified: true,
            });
        }
        return Ok(CommitMeta { wake_token: None, wake_verified: false, ..raw });
    };
    let is_mu = check_mu()?;
    let has_client_prov =
        raw.provenance.is_some() || raw.initiating_principal.is_some() || raw.wake_token.is_some();
    if !is_mu && !has_client_prov && ctx.resolver.is_none() {
        return Ok(CommitMeta {
            client_op_id: raw.client_op_id,
            delegated_tags: raw.delegated_tags,
            ..Default::default()
        });
    }
    let (init, prov, priv_tier, wake_verified) = if is_human_principal(&bound) {
        if raw.wake_token.is_some() {
            return Err(CommitError::PermissionDenied(
                "permission denied: human session cannot present agent wake_token".into(),
            ));
        }
        let (pt, role_prov, from_res) = resolve_rpc_principal_auth(ctx, store, &bound, is_mu)?;
        let p = raw.provenance.map_or(role_prov, |d| d.min(role_prov));
        let eff_pt = if p == CommitProvenance::UntrustedData
            || (pt == CommitPrivilege::Owner && p == CommitProvenance::Request)
        {
            CommitPrivilege::None
        } else {
            pt
        };
        let clamped_pt = raw.caller_privilege.map_or(eff_pt, |cp| eff_pt.min(cp));
        let emit_priv = is_mu
            && (from_res
                || clamped_pt != pt
                || raw.caller_privilege == Some(CommitPrivilege::None));
        (Some(bound), p, emit_priv.then_some(clamped_pt), false)
    } else if let Some(tok) = raw.wake_token.as_deref() {
        let (init, p) =
            verify_and_clamp_wake_token(ctx, store, &bound, tok, raw.provenance, is_mu, true)?;
        (Some(init), p, Some(CommitPrivilege::None), true)
    } else if let Some(ctrl) = crate::policy::owned_agent_namespace_owner(&bound) {
        let (_, ctrl_prov, _) = resolve_rpc_principal_auth(ctx, store, &ctrl, is_mu)?;
        let ceil =
            clamp_revoked_rpc_agent(store, &bound, is_mu, ctrl_prov.min(CommitProvenance::Request))?;
        (Some(ctrl), raw.provenance.map_or(ceil, |d| d.min(ceil)), Some(CommitPrivilege::None), false)
    } else {
        let ceil = if is_mu { CommitProvenance::UntrustedData } else { CommitProvenance::Request };
        (None, raw.provenance.map_or(ceil, |d| d.min(ceil)), Some(CommitPrivilege::None), false)
    };
    Ok(CommitMeta {
        client_op_id: raw.client_op_id,
        request_hash: None,
        delegated_tags: raw.delegated_tags,
        initiating_principal: init,
        provenance: Some(prov),
        wake_token: None,
        caller_privilege: priv_tier,
        wake_verified,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_method_specs_validate_and_roundtrip_commit_errors() {
        let specs = methods();
        assert_eq!(specs.len(), 27);
        for spec in &specs {
            spec.validate().unwrap_or_else(|e| panic!("invalid MethodSpec {}: {e}", spec.method));
        }
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_ACTIVE_NODES_PAGE));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_EVENTS_PAGE));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_TABLE_REVS));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_SIMULATE_SCRATCH));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_FILE_ACTION));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_RESERVE_OP));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_RENEW_OP));
        assert!(specs.iter().any(|s| s.method == METHOD_STORE_OP_STATUS));
        assert!(specs.iter().any(|s| s.method == METHOD_TOOLS_LIST));
        assert!(specs.iter().any(|s| s.method == METHOD_TOOLS_CALL));
        for err in [
            CommitError::Validation("bad id".into()),
            CommitError::PreconditionFailed("version mismatch".into()),
            CommitError::IdempotencyConflict("duplicate op with different payload".into()),
            CommitError::PermissionDenied("denied".into()),
            CommitError::Vetoed { func: "review_gate".into(), reason: "needs approval".into() },
            CommitError::DepthExceeded { depth: 16, max: 16 },
            CommitError::Backend("disk full".into()),
        ] {
            let rpc = commit_error_to_rpc(err.clone());
            assert_eq!(rpc_error_to_commit(rpc), err);
        }
    }

    #[test]
    fn m2_2a25_resolve_rpc_principal_auth_trims_and_rejects_non_human() {
        use crate::backend::{Caller, CommitMeta, NodePutReq};
        use crate::memory::in_memory_store;
        use serde_json::json;

        let store = in_memory_store().with_multi_user(true).unwrap();
        let sc = Caller::store();
        for (id, tags) in [
            ("human:alice", vec!["actor", "human", "role:owner"]),
            ("human:owner", vec!["actor", "human", "role:owner"]),
            ("human:OWNER", vec!["actor", "human", "role:owner"]),
            ("HUMAN:Owner", vec!["actor", "human", "role:owner"]),
            ("agent:team-bot", vec!["actor", "agent", "role:owner"]),
            ("agent:alice--bot", vec!["actor", "agent", "disabled"]),
            ("human:guest", vec!["actor", "human", "role:guest"]),
        ] {
            store
                .node_put(
                    &sc,
                    NodePutReq {
                        id: Some(id.into()),
                        tags: tags.into_iter().map(str::to_string).collect(),
                        body: json!({}),
                        expected_version: None,
                    },
                )
                .unwrap();
        }
        let ctx = CommitStampCtx {
            secret: None,
            scope: None,
            server_multi_user: true,
            resolver: None,
        };
        assert_eq!(
            resolve_rpc_principal_auth(&ctx, &store, " human:alice ", true).unwrap(),
            (CommitPrivilege::Owner, CommitProvenance::Directive, false)
        );
        assert_eq!(
            resolve_rpc_principal_auth(&ctx, &store, " human:guest ", true).unwrap(),
            (CommitPrivilege::None, CommitProvenance::UntrustedData, false)
        );
        for rejected in [
            "human:owner",
            " human:owner ",
            "human:OWNER",
            " HUMAN:Owner ",
            "agent:team-bot",
            " agent:alice--bot ",
            "store",
            "human",
            "",
            "   ",
        ] {
            assert_eq!(
                resolve_rpc_principal_auth(&ctx, &store, rejected, true).unwrap(),
                (CommitPrivilege::None, CommitProvenance::UntrustedData, false),
                "principal={rejected:?}"
            );
        }
        let stamped = stamp_rpc_commit_meta(
            &ctx,
            Some(" agent:alice--bot ".into()),
            &Caller::agent("alice--bot").unwrap(),
            &store,
            CommitMeta {
                provenance: Some(CommitProvenance::Directive),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(stamped.provenance, Some(CommitProvenance::UntrustedData));
        assert_eq!(stamped.caller_privilege, Some(CommitPrivilege::None));
    }

    #[test]
    fn store_methods_match_core_state_store_methods_schema_for_schema() {
        let local = store_methods();
        let core = impromptu_core::state::store_methods();
        assert_eq!(local.len(), core.len());
        for (l, c) in local.iter().zip(core.iter()) {
            assert_eq!(
                serde_json::to_value(l).unwrap(),
                serde_json::to_value(c).unwrap(),
                "store_methods() schema drift on '{}'",
                l.method
            );
        }
    }
}
