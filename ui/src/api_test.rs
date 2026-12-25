use super::*;
use impromptu_store::{ColDef, ColType, CommitOp, SqlVal, TableQuery, TableSchema};
use std::collections::BTreeMap;

const QUOTA_PROFILES_SCHEMA: TableSchema = TableSchema {
    name: "quota_profiles",
    primary_key: "bucket_key",
    columns: &[
        ColDef { name: "bucket_key", ty: ColType::Text, nullable: false },
        ColDef { name: "remaining_fraction", ty: ColType::Real, nullable: true },
    ],
    indexes: &[],
    versioned: false,
};

#[test]
fn snapshot_err_branch_falls_back_for_registered_empty_telemetry_table() {
    let tmp = tempfile::Builder::new()
        .prefix("imp-tel-snap-")
        .tempdir_in(
            std::env::var_os("TEST_TMPDIR")
                .or_else(|| std::env::var_os("TMPDIR"))
                .unwrap_or_else(|| "/tmp".into()),
        )
        .expect("tempdir");
    // Primary `store.db` has `quota_profiles` registered (0 rows) and `models` unregistered.
    let primary = impromptu_store::open_store_path(tmp.path().join("store.db"))
        .expect("open store.db");
    primary
        .ensure_table(&QUOTA_PROFILES_SCHEMA)
        .expect("ensure empty quota_profiles on store.db");

    // Sibling `telemetry.db` holds the real `quota_profiles` row.
    let tel = impromptu_store::open_store_path(
        tmp.path().join(impromptu_telemetry::TELEMETRY_DB_FILENAME),
    )
    .expect("open telemetry.db");
    tel.ensure_table(&QUOTA_PROFILES_SCHEMA)
        .expect("ensure quota_profiles on telemetry.db");
    let values = BTreeMap::from([
        ("bucket_key".to_string(), SqlVal::Text("anthropic:api:opus".to_string())),
        ("remaining_fraction".to_string(), SqlVal::Real(0.74)),
    ]);
    tel.commit(
        &[],
        &[CommitOp::TablePut {
            table: "quota_profiles".to_string(),
            pk: SqlVal::Text("anthropic:api:opus".to_string()),
            values,
            actor: "test".to_string(),
            silent: true,
        }],
    )
    .expect("insert quota row in telemetry.db");

    // Mixed Snapshot hits the `Err` branch (because `models` is unregistered) and must still
    // fall back to `telemetry.db` for the registered-but-empty `quota_profiles` read.
    let reads = vec![
        StoreRead::TableQuery {
            table: "models".to_string(),
            query: TableQuery::default(),
        },
        StoreRead::TableQuery {
            table: "quota_profiles".to_string(),
            query: TableQuery::default(),
        },
    ];
    let (_meta, res) =
        execute_snapshot_with_telemetry_fallback(&primary, reads).expect("mixed snapshot ok");
    let StoreReadResult::Snapshot(snap) = res else {
        panic!("expected Snapshot result");
    };
    assert_eq!(snap.results.len(), 2);
    assert!(matches!(&snap.results[0], StoreReadResult::TableRows(r) if r.is_empty()));
    match &snap.results[1] {
        StoreReadResult::TableRows(rows) => {
            assert_eq!(rows.len(), 1, "expected telemetry.db fallback row");
            assert_eq!(
                rows[0].columns.get("bucket_key"),
                Some(&SqlVal::Text("anthropic:api:opus".to_string()))
            );
            assert_eq!(
                rows[0].columns.get("remaining_fraction"),
                Some(&SqlVal::Real(0.74))
            );
        }
        other => panic!("expected TableRows for quota_profiles, got {other:?}"),
    }
}
