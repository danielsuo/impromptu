//! Server-clock leased 2-phase `op_dedupe` and fenced `after_cursor` helpers for
//! [`super::PostgresBackend`].

use super::queries::{
    advance_meta_u64_tx, load_dedupe_tx, load_node_for_update_tx, lock_dedupe_key,
    parse_bounded_json, prune_op_dedupe_tx, query_dedupe_driver,
};
use super::{retry_commit_tx, DedupeRow};
use crate::driver::{CommitTxFailure, PgDriver, PgIsolation, PgTx, PgValue};
use crate::schema::{advisory_lock_key, qualify_table};
use impromptu_core::state::{
    encode_bounded_op_outcome, op_lease_expires_at, resolve_op_status, verify_lease_fence,
    CommitError, OpCompletion, OpDedupeLimits, OpReserveResult, OpStatusKind, OpStatusRecord,
};

pub(super) struct OpCtx<'a> {
    pub driver: &'a dyn PgDriver,
    pub pg_schema: &'a str,
    pub scope: &'a str,
    pub now_ms: i64,
}

async fn seal_pending_unknown_tx(
    tx: &mut dyn PgTx,
    tbl: &str,
    scope: &str,
    caller: &str,
    op_id: &str,
    boot_id: Option<&str>,
    now_ms: i64,
) -> Result<(), CommitTxFailure> {
    match boot_id {
        Some(bid) => {
            let upd = format!(
                "UPDATE {tbl} SET status = 'unknown', updated_at = $5 \
                 WHERE scope = $1 AND caller = $2 AND client_op_id = $3 AND status = 'pending' AND boot_id = $4"
            );
            tx.execute(
                &upd,
                &[
                    PgValue::text(scope),
                    PgValue::text(caller),
                    PgValue::text(op_id),
                    PgValue::text(bid),
                    PgValue::int64(now_ms),
                ],
            )
            .await?;
        }
        None => {
            let upd = format!(
                "UPDATE {tbl} SET status = 'unknown', updated_at = $4 \
                 WHERE scope = $1 AND caller = $2 AND client_op_id = $3 AND status = 'pending'"
            );
            tx.execute(
                &upd,
                &[
                    PgValue::text(scope),
                    PgValue::text(caller),
                    PgValue::text(op_id),
                    PgValue::int64(now_ms),
                ],
            )
            .await?;
        }
    }
    Ok(())
}

pub(super) async fn reserve_op(
    ctx: OpCtx<'_>,
    caller: &str,
    op_id: &str,
    boot_id: &str,
    req_hash: &str,
    limits: OpDedupeLimits,
) -> Result<OpReserveResult, CommitError> {
    let tbl = qualify_table(ctx.pg_schema, "op_dedupe").map_err(CommitError::Validation)?;
    let lease_expires_at = op_lease_expires_at(ctx.now_ms);
    retry_commit_tx("reserve_op", || async {
        let mut tx = ctx.driver.begin_tx(PgIsolation::ReadCommitted).await?;
        lock_dedupe_key(tx.as_mut(), ctx.pg_schema, ctx.scope, caller, op_id).await?;
        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, None)
            .await?;
        if let Some(mut existing) =
            load_dedupe_tx(tx.as_mut(), &tbl, ctx.scope, caller, op_id).await?
        {
            if existing.boot_id.is_empty() {
                return Err(CommitError::IdempotencyConflict(format!(
                    "client_op_id '{op_id}' was already used for a store commit"
                ))
                .into());
            }
            if existing.request_hash != req_hash {
                return Err(CommitError::IdempotencyConflict(format!(
                    "client_op_id '{op_id}' was already used with a different request payload"
                ))
                .into());
            }
            let resolved =
                resolve_op_status(existing.status, existing.lease_expires_at_ms, ctx.now_ms);
            if existing.status == OpStatusKind::Pending && resolved == OpStatusKind::Unknown {
                seal_pending_unknown_tx(
                    tx.as_mut(),
                    &tbl,
                    ctx.scope,
                    caller,
                    op_id,
                    None,
                    ctx.now_ms,
                )
                .await?;
                existing.status = OpStatusKind::Unknown;
                existing.updated_at = ctx.now_ms;
            }
            tx.commit().await?;
            return Ok(OpReserveResult::Existing {
                record: existing.to_status_record(op_id, ctx.now_ms),
            });
        }

        prune_op_dedupe_tx(tx.as_mut(), &tbl, ctx.scope, limits, ctx.now_ms).await?;
        let ins = format!(
            "INSERT INTO {tbl} \
             (scope, caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms) \
             VALUES ($1, $2, $3, $4, 'pending', NULL, NULL, NULL, $5, $6, $6, $7)"
        );
        tx.execute(
            &ins,
            &[
                PgValue::text(ctx.scope),
                PgValue::text(caller),
                PgValue::text(op_id),
                PgValue::text(req_hash),
                PgValue::text(boot_id),
                PgValue::int64(ctx.now_ms),
                PgValue::int64(lease_expires_at),
            ],
        )
        .await?;
        tx.commit().await?;
        Ok(OpReserveResult::Reserved)
    })
    .await
}

pub(super) async fn renew_op(
    ctx: OpCtx<'_>,
    caller: &str,
    op_id: &str,
    boot_id: &str,
) -> Result<OpStatusRecord, CommitError> {
    let tbl = qualify_table(ctx.pg_schema, "op_dedupe").map_err(CommitError::Validation)?;
    let lease_expires_at = op_lease_expires_at(ctx.now_ms);
    retry_commit_tx("renew_op", || async {
        let mut tx = ctx.driver.begin_tx(PgIsolation::ReadCommitted).await?;
        lock_dedupe_key(tx.as_mut(), ctx.pg_schema, ctx.scope, caller, op_id).await?;
        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, None)
            .await?;
        let mut existing = load_dedupe_tx(tx.as_mut(), &tbl, ctx.scope, caller, op_id)
            .await?
            .ok_or_else(|| {
                CommitError::PreconditionFailed(format!("operation '{op_id}' is not reserved"))
            })?;
        let resolved =
            resolve_op_status(existing.status, existing.lease_expires_at_ms, ctx.now_ms);
        let boot_mismatch = existing.boot_id != boot_id;
        if resolved != OpStatusKind::Pending || boot_mismatch {
            if !boot_mismatch
                && existing.status == OpStatusKind::Pending
                && resolved == OpStatusKind::Unknown
            {
                seal_pending_unknown_tx(
                    tx.as_mut(),
                    &tbl,
                    ctx.scope,
                    caller,
                    op_id,
                    Some(boot_id),
                    ctx.now_ms,
                )
                .await?;
                tx.commit().await?;
            }
            return Err(CommitError::IdempotencyConflict(format!(
                "operation '{op_id}' cannot be renewed (status={}, boot mismatch={boot_mismatch})",
                resolved.as_str(),
            ))
            .into());
        }
        let upd = format!(
            "UPDATE {tbl} SET lease_expires_at_ms = $5, updated_at = $6 \
             WHERE scope = $1 AND caller = $2 AND client_op_id = $3 AND status = 'pending' AND boot_id = $4"
        );
        tx.execute(
            &upd,
            &[
                PgValue::text(ctx.scope),
                PgValue::text(caller),
                PgValue::text(op_id),
                PgValue::text(boot_id),
                PgValue::int64(lease_expires_at),
                PgValue::int64(ctx.now_ms),
            ],
        )
        .await?;
        tx.commit().await?;
        existing.lease_expires_at_ms = Some(lease_expires_at);
        existing.updated_at = ctx.now_ms;
        Ok(existing.to_status_record(op_id, ctx.now_ms))
    })
    .await
}

pub(super) async fn complete_op(
    ctx: OpCtx<'_>,
    caller: &str,
    op_id: &str,
    boot_id: &str,
    completion: OpCompletion,
) -> Result<OpStatusRecord, CommitError> {
    let tbl = qualify_table(ctx.pg_schema, "op_dedupe").map_err(CommitError::Validation)?;
    let (new_status, new_seq, new_outcome, new_error) = match completion {
        OpCompletion::Committed { seq, outcome } => {
            let bounded = parse_bounded_json(&encode_bounded_op_outcome(&outcome));
            (OpStatusKind::Committed, seq, Some(bounded), None)
        }
        OpCompletion::Rejected { error, outcome } => {
            let bounded = outcome
                .as_ref()
                .map(|v| parse_bounded_json(&encode_bounded_op_outcome(v)));
            let mut trunc_err: String = error.chars().take(2048).collect();
            if trunc_err.contains('\0') {
                trunc_err = trunc_err.replace('\0', "");
            }
            (OpStatusKind::Rejected, None, bounded, Some(trunc_err))
        }
    };
    let tbl_ref = tbl.as_str();
    let outcome_ref = &new_outcome;
    let error_ref = &new_error;
    retry_commit_tx("complete_op", || async {
        let mut tx = ctx.driver.begin_tx(PgIsolation::ReadCommitted).await?;
        lock_dedupe_key(tx.as_mut(), ctx.pg_schema, ctx.scope, caller, op_id).await?;
        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, None)
            .await?;
        let mut existing: DedupeRow = load_dedupe_tx(tx.as_mut(), tbl_ref, ctx.scope, caller, op_id)
            .await?
            .ok_or_else(|| {
                CommitError::PreconditionFailed(format!("operation '{op_id}' is not reserved"))
            })?;
        let resolved =
            resolve_op_status(existing.status, existing.lease_expires_at_ms, ctx.now_ms);
        let boot_mismatch = existing.boot_id != boot_id;
        if resolved != OpStatusKind::Pending || boot_mismatch {
            if !boot_mismatch
                && existing.status == OpStatusKind::Pending
                && resolved == OpStatusKind::Unknown
            {
                seal_pending_unknown_tx(
                    tx.as_mut(),
                    tbl_ref,
                    ctx.scope,
                    caller,
                    op_id,
                    Some(boot_id),
                    ctx.now_ms,
                )
                .await?;
                tx.commit().await?;
            }
            return Err(CommitError::IdempotencyConflict(format!(
                "operation '{op_id}' cannot be finalized (status={}, boot mismatch={boot_mismatch})",
                resolved.as_str(),
            ))
            .into());
        }
        let upd = format!(
            "UPDATE {tbl_ref} SET status = $5, seq = $6, outcome_json = $7, error = $8, updated_at = $9 \
             WHERE scope = $1 AND caller = $2 AND client_op_id = $3 AND status = 'pending' AND boot_id = $4"
        );
        let seq_pg = PgValue::Int64(new_seq.map(|s| i64::try_from(s).unwrap_or(i64::MAX)));
        tx.execute(
            &upd,
            &[
                PgValue::text(ctx.scope),
                PgValue::text(caller),
                PgValue::text(op_id),
                PgValue::text(boot_id),
                PgValue::text(new_status.as_str()),
                seq_pg,
                PgValue::Jsonb(outcome_ref.clone()),
                PgValue::Text(error_ref.clone()),
                PgValue::int64(ctx.now_ms),
            ],
        )
        .await?;
        tx.commit().await?;
        existing.status = new_status;
        existing.seq = new_seq;
        existing.outcome = outcome_ref.clone();
        existing.error = error_ref.clone();
        existing.updated_at = ctx.now_ms;
        Ok(existing.to_status_record(op_id, ctx.now_ms))
    })
    .await
}

pub(super) async fn fail_op_unknown(
    ctx: OpCtx<'_>,
    caller: &str,
    op_id: &str,
    boot_id: &str,
) -> Result<Option<OpStatusRecord>, CommitError> {
    let tbl = qualify_table(ctx.pg_schema, "op_dedupe").map_err(CommitError::Validation)?;
    retry_commit_tx("fail_op_unknown", || async {
        let mut tx = ctx.driver.begin_tx(PgIsolation::ReadCommitted).await?;
        lock_dedupe_key(tx.as_mut(), ctx.pg_schema, ctx.scope, caller, op_id).await?;
        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, None)
            .await?;
        let Some(mut existing) =
            load_dedupe_tx(tx.as_mut(), &tbl, ctx.scope, caller, op_id).await?
        else {
            return Ok(None);
        };
        if existing.status != OpStatusKind::Pending || existing.boot_id != boot_id {
            return Ok(None);
        }
        let resolved = resolve_op_status(existing.status, existing.lease_expires_at_ms, ctx.now_ms);
        seal_pending_unknown_tx(
            tx.as_mut(),
            &tbl,
            ctx.scope,
            caller,
            op_id,
            Some(boot_id),
            ctx.now_ms,
        )
        .await?;
        tx.commit().await?;
        if resolved == OpStatusKind::Unknown {
            return Ok(None);
        }
        existing.status = OpStatusKind::Unknown;
        existing.updated_at = ctx.now_ms;
        Ok(Some(existing.to_status_record(op_id, ctx.now_ms)))
    })
    .await
}

pub(super) async fn op_status(
    ctx: OpCtx<'_>,
    caller: &str,
    op_id: &str,
) -> Result<Option<OpStatusRecord>, String> {
    let row = query_dedupe_driver(ctx.driver, ctx.pg_schema, ctx.scope, caller, op_id)
        .await
        .map_err(String::from)?;
    Ok(row.map(|r| r.to_status_record(op_id, ctx.now_ms)))
}

pub(super) async fn advance_after_cursor_fenced(
    ctx: OpCtx<'_>,
    seq: u64,
    lease_key: &str,
    fencing_token: u64,
) -> Result<u64, CommitError> {
    let meta_tbl = qualify_table(ctx.pg_schema, "store_meta").map_err(CommitError::Validation)?;
    let lock_key = advisory_lock_key(&["node", ctx.pg_schema, ctx.scope, lease_key]);
    retry_commit_tx("advance_after_cursor_fenced", || async {
        let mut tx = ctx.driver.begin_tx(PgIsolation::ReadCommitted).await?;
        tx.query(
            "SELECT pg_advisory_xact_lock($1)",
            &[PgValue::int64(lock_key)],
        )
        .await?;
        let lease_node =
            load_node_for_update_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, lease_key).await?;
        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), ctx.pg_schema, ctx.scope, None)
            .await?;
        let active = lease_node
            .as_ref()
            .filter(|n| !n.deleted)
            .map(|n| (n.tags.as_slice(), &n.body));
        verify_lease_fence(lease_key, fencing_token, active, ctx.now_ms)?;
        let next =
            advance_meta_u64_tx(tx.as_mut(), &meta_tbl, ctx.scope, "after_cursor", seq).await?;
        tx.commit().await?;
        Ok(next)
    })
    .await
}
