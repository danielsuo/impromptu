//! Shared-Store Observatory visibility & attribution helpers (`specs/multi-user.md` §4.4.5, `M4.3`).

use crate::events::{BillingScope, UsageAttribution};
use crate::rollups_store::UsageRollupRow;
use crate::usage_events_store::UsageEventRecord;
use impromptu_core::pkg::runtime::opt_trimmed;
use impromptu_core::state::{
    redact_uri_passwords_in_text, try_resolve_store_profile_backend, StoreBackend, StoreBackendExt,
    StoreProfile,
};
use serde_json::Value;

/// Resolved Observatory visibility policy for a Store handle.
///
/// On [`StoreProfile::Shared`] Stores, personal telemetry (`billing_scope = "personal"`),
/// unattributed legacy rows (`billing_scope = None`), and rows with a missing, blank, or
/// mismatched `store_uid` (including when the Store's own `store_uid` is unavailable or blank)
/// are hidden fail-closed so private personal usage never leaks onto a Shared Store's
/// Observatory rollups or raw event queries. On [`StoreProfile::Personal`] Stores, all local
/// rows remain visible and [`Self::from_store`] leaves `store_uid` as `None` without calling
/// [`Store::sync_meta`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObservatoryVisibility {
    pub is_shared: bool,
    /// Trimmed non-empty Store UID for shared Stores; `None` when [`Self::from_store`] resolves
    /// a personal Store or when [`Store::sync_meta`] errors or returns a blank `store_uid`.
    pub store_uid: Option<String>,
}

impl ObservatoryVisibility {
    /// Resolves visibility for `store`, calling [`StoreBackendExt::sync_meta`] only when
    /// `is_shared` is `true` (leaving `store_uid` as `None` on personal Stores, and failing closed
    /// to `None` if `sync_meta()` errors or returns a blank `store_uid`).
    pub fn from_store(store: &dyn StoreBackend) -> Self {
        let profile = match try_resolve_store_profile_backend(store, true, false, None, None) {
            Ok(profile) => profile,
            Err(err) => {
                let scrubbed = redact_uri_passwords_in_text(&err);
                eprintln!(
                    "[telemetry] failed to resolve store profile (defaulting to shared): {scrubbed}"
                );
                StoreProfile::Shared
            }
        };
        let is_shared = profile == StoreProfile::Shared;
        let store_uid = if is_shared {
            store.sync_meta().ok().and_then(|m| opt_trimmed(Some(&m.store_uid)))
        } else {
            None
        };
        Self { is_shared, store_uid }
    }

    pub fn allows_fields(
        &self,
        row_store_uid: Option<&str>,
        row_billing_scope: Option<&str>,
    ) -> bool {
        if !self.is_shared {
            return true;
        }
        let is_team = row_billing_scope
            .and_then(|s| BillingScope::parse(s).ok())
            == Some(BillingScope::Team);
        if !is_team {
            return false;
        }
        let row_uid = row_store_uid.map(str::trim).filter(|s| !s.is_empty());
        let cur_uid = self.store_uid.as_deref().map(str::trim).filter(|s| !s.is_empty());
        matches!((row_uid, cur_uid), (Some(r), Some(cur)) if r == cur)
    }

    pub fn allows_usage_record(&self, rec: &UsageEventRecord) -> bool {
        self.allows_fields(rec.store_uid.as_deref(), rec.billing_scope.as_deref())
    }

    pub fn allows_rollup_row(&self, row: &UsageRollupRow) -> bool {
        self.allows_fields(row.store_uid.as_deref(), row.billing_scope.as_deref())
    }
}

/// Probes the earliest visible `usage_rollup_1d.bucket_ts_ms` in `[since_ms, end_ms]`
/// honoring Shared-Store Observatory visibility (`billing_scope = "team"` & matching `store_uid`).
pub fn earliest_visible_d1_ts(
    ev_store: &dyn StoreBackend,
    vis: &ObservatoryVisibility,
    since_ms: i64,
    end_ms: i64,
) -> Result<Option<i64>, String> {
    use crate::rollups_store::UsageRollup1dRecord;
    use impromptu_core::state::{Filter, OrderBy, TableQuery};

    if !vis.is_shared {
        return Ok(ev_store
            .table_query::<UsageRollup1dRecord>(
                TableQuery::new()
                    .filter(Filter::gte("bucket_ts_ms", since_ms.max(0)))
                    .filter(Filter::lte("bucket_ts_ms", end_ms))
                    .order_by(OrderBy::asc("bucket_ts_ms"))
                    .order_by(OrderBy::asc("row_key"))
                    .limit(1),
            )?
            .into_iter()
            .next()
            .map(|r| r.bucket_ts_ms));
    }
    let rows = crate::rollups_store::query_rollup_tier_rows(
        ev_store,
        crate::rollups_store::RollupTier::D1,
        since_ms.max(0),
        Some(end_ms),
    )?;
    Ok(rows
        .into_iter()
        .find(|r| vis.allows_rollup_row(r))
        .map(|r| r.bucket_ts_ms))
}

fn get_non_null<'a>(obj: &'a Value, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null())
}

fn opt_trimmed_str(v: Option<&Value>) -> Option<String> {
    opt_trimmed(v.and_then(Value::as_str))
}

/// Extracts [`UsageAttribution`] strictly from host-owned out-of-band `trusted` metadata
/// (`trusted` and `trusted.turn_store`), ignoring explicit `null` values and returning
/// [`UsageAttribution::default`] when `trusted` is absent/non-object or `trusted["turn_store"]`
/// is a non-null non-object.
pub fn extract_attribution_from_json(trusted: Option<&Value>) -> UsageAttribution {
    let Some(trusted_obj) = trusted.filter(|v| v.is_object()) else {
        return UsageAttribution::default();
    };
    let turn_store = match get_non_null(trusted_obj, "turn_store") {
        None => None,
        Some(ts) if ts.is_object() => Some(ts),
        Some(_) => return UsageAttribution::default(),
    };
    let store_uid = opt_trimmed_str(
        turn_store
            .and_then(|ts| get_non_null(ts, "origin_uid").or_else(|| get_non_null(ts, "store_uid")))
            .or_else(|| {
                get_non_null(trusted_obj, "store_uid")
                    .or_else(|| get_non_null(trusted_obj, "origin_uid"))
            }),
    );
    let initiating_principal = opt_trimmed_str(
        turn_store
            .and_then(|ts| get_non_null(ts, "initiating_principal"))
            .or_else(|| get_non_null(trusted_obj, "initiating_principal")),
    );
    let controller_principal = opt_trimmed_str(
        get_non_null(trusted_obj, "controller_principal")
            .or_else(|| turn_store.and_then(|ts| get_non_null(ts, "controller_principal"))),
    );
    let billing_scope = opt_trimmed_str(
        get_non_null(trusted_obj, "billing_scope")
            .or_else(|| turn_store.and_then(|ts| get_non_null(ts, "billing_scope"))),
    )
    .and_then(|s| BillingScope::parse(&s).ok());
    UsageAttribution {
        store_uid,
        initiating_principal,
        controller_principal,
        billing_scope,
    }
    .normalized()
}
