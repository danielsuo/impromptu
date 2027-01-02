//! ORM, deduplication/lease, pub/sub, cursor, scratch, file, sibling,
//! pruning, export, drop-table, and pagination sections for
//! [`super::run_conformance_with_clock`].

use super::*;

struct ItemSeed<'a> {
    id: &'a str,
    code: &'a str,
    count: i64,
    ratio: f64,
    active: bool,
    raw: &'a [u8],
    meta: Value,
    note: Option<&'a str>,
}

fn item_put(seed: ItemSeed<'_>, silent: bool) -> CommitOp {
    let mut values = BTreeMap::new();
    values.insert("id".into(), SqlVal::Text(seed.id.into()));
    values.insert("code".into(), SqlVal::Text(seed.code.into()));
    values.insert("count".into(), SqlVal::Int(seed.count));
    values.insert("ratio".into(), SqlVal::Real(seed.ratio));
    values.insert("active".into(), SqlVal::Bool(seed.active));
    values.insert("raw".into(), SqlVal::Blob(seed.raw.to_vec()));
    values.insert("meta".into(), SqlVal::Json(seed.meta));
    values.insert(
        "note".into(),
        seed.note.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
    );
    CommitOp::TablePut {
        table: "conf_items".into(),
        pk: SqlVal::Text(seed.id.into()),
        values,
        actor: ALICE.into(),
        silent,
    }
}

fn kv_put(seq_id: i64, label: &str, extra: Option<&str>, silent: bool) -> CommitOp {
    let mut values = BTreeMap::new();
    values.insert("seq_id".into(), SqlVal::Int(seq_id));
    values.insert("label".into(), SqlVal::Text(label.into()));
    values.insert(
        "extra".into(),
        extra.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
    );
    CommitOp::TablePut {
        table: "conf_kv".into(),
        pk: SqlVal::Int(seq_id),
        values,
        actor: ALICE.into(),
        silent,
    }
}

fn query_item_pks(r: &mut Runner<'_>, query: TableQuery) -> Result<Vec<String>, String> {
    match r.read(StoreRead::TableQuery {
        table: "conf_items".into(),
        query,
    })? {
        StoreReadResult::TableRows(rows) => rows
            .into_iter()
            .map(|row| match row.columns.get("id") {
                Some(SqlVal::Text(s)) => Ok(s.clone()),
                other => Err(format!("unexpected conf_items.id: {other:?}")),
            })
            .collect(),
        other => Err(format!("expected TableRows, got {other:?}")),
    }
}

pub(super) type OrmTablesOut = (BTreeMap<String, Vec<String>>, Vec<NormalizedRow>, i64);

pub(super) fn check_orm_tables(r: &mut Runner<'_>) -> Result<OrmTablesOut, String> {
    for col in CONFORMANCE_ITEMS_SCHEMA.columns {
        r.cov.col_types.insert(tag_col_type(col.ty));
    }
    let kv = conformance_kv_spec();
    let unprov = conformance_unprovisioned_spec();
    eq(
        &r.backend.try_read_table_spec(
            &unprov,
            StoreRead::TableGet {
                table: "conf_unprovisioned".into(),
                pk: SqlVal::Text("x".into()),
            },
        )?,
        &None,
        "try_read_table_spec absent returns Ok(None)",
    )?;
    if r.caps.dynamic_table_ddl {
        eq(
            &r.backend.try_read_table(
                &CONFORMANCE_ITEMS_SCHEMA,
                StoreRead::TableGet {
                    table: "conf_items".into(),
                    pk: SqlVal::Text("x".into()),
                },
            )?,
            &None,
            "try_read_table before ensure_table returns Ok(None)",
        )?;
        let sv0 = r.sync_meta()?.schema_version;
        r.backend.ensure_table(&CONFORMANCE_ITEMS_SCHEMA)?;
        r.backend.ensure_table_spec(&kv)?;
        ensure(
            r.sync_meta()?.schema_version > sv0,
            "ensure_table bumps schema_version",
        )?;
    } else {
        let h0 = r.head_seq()?;
        ensure(
            r.backend.ensure_table_spec(&unprov).is_err(),
            "dynamic_table_ddl=false must reject unprovisioned table",
        )?;
        eq(
            &r.head_seq()?,
            &h0,
            "head_seq unchanged after rejected ensure_table_spec",
        )?;
        r.backend.ensure_table(&CONFORMANCE_ITEMS_SCHEMA)?;
        r.backend.ensure_table_spec(&kv)?;
    }
    // Idempotent re-ensure + try_read_table mismatch rejection.
    r.backend.ensure_table(&CONFORMANCE_ITEMS_SCHEMA)?;
    if r.caps.table_revs {
        eq(
            &r.backend.table_revs(&[
                "conf_items".into(),
                "conf_kv".into(),
                "conf_unprovisioned".into(),
            ])?,
            &Some(BTreeMap::from([
                ("conf_items".into(), 0),
                ("conf_kv".into(), 0),
            ])),
            "table_revs fresh tables start at 0 and omit absent",
        )?;
    }
    ensure(
        r.backend
            .try_read_table(
                &CONFORMANCE_ITEMS_SCHEMA,
                StoreRead::TableGet {
                    table: "conf_kv".into(),
                    pk: SqlVal::Int(1),
                },
            )
            .is_err(),
        "try_read_table rejects table mismatch",
    )?;

    // Insert out of PK order with tied count=20 (r3 before r2) to verify PK ASC tie-breaker.
    r.tick();
    let ins = r.commit_as(
        ALICE,
        &[Precondition::TableVersion {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            expected: 0,
        }],
        &[
            item_put(
                ItemSeed {
                    id: "r3",
                    code: "c3",
                    count: 20,
                    ratio: 2.5,
                    active: true,
                    raw: &[0, 1, 2, 255],
                    meta: json!({"k": "three"}),
                    note: None,
                },
                false,
            ),
            item_put(
                ItemSeed {
                    id: "r1",
                    code: "c1",
                    count: 10,
                    ratio: 1.25,
                    active: true,
                    raw: &[10, 20],
                    meta: json!({"k": "one", "arr": [1, 2]}),
                    note: Some("alpha"),
                },
                false,
            ),
            item_put(
                ItemSeed {
                    id: "r2",
                    code: "c2",
                    count: 20,
                    ratio: -0.5,
                    active: false,
                    raw: &[],
                    meta: json!({"k": "two"}),
                    note: Some("beta"),
                },
                false,
            ),
            item_put(
                ItemSeed {
                    id: "r4",
                    code: "c4",
                    count: 30,
                    ratio: 0.0,
                    active: false,
                    raw: &[9],
                    meta: json!(null),
                    note: Some("gamma"),
                },
                true,
            ),
            kv_put(10, "ten", Some("x"), false),
            kv_put(2, "two", None, true),
        ],
    )?;
    eq(&ins.table_rows.len(), &6, "TablePut rows returned")?;
    eq(&ins.events.len(), &4, "silent TablePut suppresses events")?;
    if r.caps.table_revs {
        eq(
            &r.backend.table_revs(&["conf_items".into(), "conf_kv".into()])?,
            &Some(BTreeMap::from([("conf_items".into(), 1), ("conf_kv".into(), 1)])),
            "table_revs bumps once per table on initial multi-row commit",
        )?;
    }

    // TableVersion CAS failure & UNIQUE index CommitError::Backend + atomic rollback.
    let h_pre = r.head_seq()?;
    let tv_err = r.commit_as(
        ALICE,
        &[Precondition::TableVersion {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            expected: 99,
        }],
        &[CommitOp::TableDelete {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            actor: ALICE.into(),
            silent: false,
        }],
    );
    ensure(
        matches!(tv_err, Err(CommitError::PreconditionFailed(_))),
        "TableVersion CAS fails",
    )?;

    let uniq_err = r.commit_as(
        ALICE,
        &[],
        &[
            put_node(Some("conf-uniq-ghost"), &["item"], ALICE, json!({})),
            item_put(
                ItemSeed {
                    id: "r9",
                    code: "c1",
                    count: 99,
                    ratio: 9.0,
                    active: false,
                    raw: &[],
                    meta: json!({}),
                    note: None,
                },
                false,
            ),
        ],
    );
    ensure(
        matches!(uniq_err, Err(CommitError::Backend(_))),
        format!("expected CommitError::Backend on UNIQUE violation, got {uniq_err:?}"),
    )?;
    eq(
        &r.head_seq()?,
        &h_pre,
        "head_seq unchanged after UNIQUE rollback",
    )?;
    eq(
        &r.get_node("conf-uniq-ghost")?,
        &None,
        "node rolled back on UNIQUE violation",
    )?;
    if r.caps.table_revs {
        eq(
            &r.backend.table_revs(&["conf_items".into(), "conf_kv".into()])?,
            &Some(BTreeMap::from([("conf_items".into(), 1), ("conf_kv".into(), 1)])),
            "table_revs unchanged after CAS failure and UNIQUE rollback",
        )?;
    }

    // TablePatch (noisy + silent) and TableDelete.
    r.tick();
    let pat = r.commit_as(
        ALICE,
        &[Precondition::TableVersion {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            expected: 1,
        }],
        &[
            CommitOp::TablePatch {
                table: "conf_items".into(),
                pk: SqlVal::Text("r1".into()),
                fields: BTreeMap::from([("ratio".into(), SqlVal::Real(1.5))]),
                actor: ALICE.into(),
                silent: false,
            },
            CommitOp::TableDelete {
                table: "conf_items".into(),
                pk: SqlVal::Text("r4".into()),
                actor: ALICE.into(),
                silent: false,
            },
        ],
    )?;
    eq(
        &pat.table_rows[0].row.version,
        &Some(2),
        "TablePatch bumps version",
    )?;
    eq(
        &pat.deleted_rows.len(),
        &1,
        "TableDelete reports deleted_rows",
    )?;
    eq(
        &pat.events.len(),
        &2,
        "TablePatch + TableDelete emit 2 events",
    )?;
    let late_row_ts = pat.table_rows[0]
        .row
        .updated_at
        .ok_or_else(|| "versioned row missing updated_at".to_string())?;

    // Silent TablePatch increments version without emitting an event.
    let h_sil = r.head_seq()?;
    let sil = r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TablePatch {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            fields: BTreeMap::from([("active".into(), SqlVal::Bool(true))]),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    eq(&r.head_seq()?, &h_sil, "silent TablePatch keeps head_seq")?;
    eq(
        &sil.table_rows[0].row.version,
        &Some(3),
        "silent TablePatch bumps version",
    )?;

    // Additive nullable column evolution when dynamic_table_ddl is enabled.
    if r.caps.dynamic_table_ddl {
        let kv2 = conformance_kv_v2_spec();
        r.backend.ensure_table_spec(&kv2)?;
        let got = r.backend.try_read_table_spec(
            &kv2,
            StoreRead::TableGet {
                table: "conf_kv".into(),
                pk: SqlVal::Int(2),
            },
        )?;
        match got {
            Some(StoreReadResult::TableRow(Some(row))) => {
                eq(
                    &row.columns.get("facet"),
                    &Some(&SqlVal::Null),
                    "evolved col defaults NULL",
                )?;
                eq(&row.version, &None, "unversioned row version is None")?;
            }
            other => return Err(format!("unexpected evolved conf_kv row: {other:?}")),
        }
    }

    // TableGet + try_read_table on existing table.
    if r.caps.table_revs {
        eq(
            &r.backend.table_revs(&["conf_items".into(), "conf_kv".into()])?,
            &Some(BTreeMap::from([("conf_items".into(), 3), ("conf_kv".into(), 1)])),
            "table_revs after patch/delete, silent patch, and additive DDL",
        )?;
    }
    let r3 = match r.read(StoreRead::TableGet {
        table: "conf_items".into(),
        pk: SqlVal::Text("r3".into()),
    })? {
        StoreReadResult::TableRow(Some(row)) => row,
        other => return Err(format!("expected r3 row, got {other:?}")),
    };
    eq(
        &r3.columns.get("raw"),
        &Some(&SqlVal::Blob(vec![0, 1, 2, 255])),
        "Blob round-trip",
    )?;
    ensure(
        r.backend
            .try_read_table(
                &CONFORMANCE_ITEMS_SCHEMA,
                StoreRead::TableGet {
                    table: "conf_items".into(),
                    pk: SqlVal::Text("r3".into()),
                },
            )?
            .is_some(),
        "try_read_table returns Some when present",
    )?;

    // All 9 FilterOp variants + OrderBy (ASC/DESC, NULLs, PK tie-breaker, limit).
    let cases: Vec<(&str, TableQuery, Vec<&str>)> = vec![
        (
            "eq",
            TableQuery::where_eq("count", SqlVal::Int(20)),
            vec!["r2", "r3"],
        ),
        (
            "ne_excludes_null",
            TableQuery::new().filter(Filter::ne("note", "alpha")),
            vec!["r2"],
        ),
        (
            "gt",
            TableQuery::new().filter(Filter::gt("count", SqlVal::Int(10))),
            vec!["r2", "r3"],
        ),
        (
            "gte",
            TableQuery::new().filter(Filter::gte("count", SqlVal::Int(10))),
            vec!["r1", "r2", "r3"],
        ),
        (
            "lt",
            TableQuery::new().filter(Filter::lt("count", SqlVal::Int(20))),
            vec!["r1"],
        ),
        (
            "lte",
            TableQuery::new().filter(Filter::lte("count", SqlVal::Int(20))),
            vec!["r1", "r2", "r3"],
        ),
        (
            "in",
            TableQuery::new().filter(Filter::is_in("id", ["r3", "r1", "missing"])),
            vec!["r1", "r3"],
        ),
        (
            "in_empty",
            TableQuery::new().filter(Filter::is_in("id", Vec::<&str>::new())),
            vec![],
        ),
        (
            "is_null",
            TableQuery::new().filter(Filter::is_null("note")),
            vec!["r3"],
        ),
        (
            "is_not_null",
            TableQuery::new().filter(Filter::is_not_null("note")),
            vec!["r1", "r2"],
        ),
        (
            "order_note_asc_nulls_first",
            TableQuery::new().order_by(OrderBy::asc("note")),
            vec!["r3", "r1", "r2"],
        ),
        (
            "order_note_desc_nulls_last",
            TableQuery::new().order_by(OrderBy::desc("note")),
            vec!["r2", "r1", "r3"],
        ),
        (
            "order_count_desc_pk_tie",
            TableQuery::new().order_by(OrderBy::desc("count")),
            vec!["r2", "r3", "r1"],
        ),
        (
            "order_count_asc_limit",
            TableQuery::new().order_by(OrderBy::asc("count")).limit(2),
            vec!["r1", "r2"],
        ),
    ];
    let mut filter_results = BTreeMap::new();
    for (name, q, want) in cases {
        let got = query_item_pks(r, q)?;
        let want_s: Vec<String> = want.into_iter().map(str::to_string).collect();
        eq(&got, &want_s, &format!("TableQuery {name}"))?;
        filter_results.insert(name.to_string(), got);
    }

    let item_rows: Vec<NormalizedRow> = match r.read(StoreRead::TableQuery {
        table: "conf_items".into(),
        query: TableQuery::new(),
    })? {
        StoreReadResult::TableRows(rows) => rows
            .into_iter()
            .map(|row| NormalizedRow {
                columns: row.columns,
                version: row.version,
            })
            .collect(),
        other => return Err(format!("expected TableRows, got {other:?}")),
    };

    check_ensure_table_additive(r, &item_rows)?;
    r.sections.push("orm_tables");
    Ok((filter_results, item_rows, late_row_ts))
}

fn check_ensure_table_additive(
    r: &mut Runner<'_>,
    expected_items: &[NormalizedRow],
) -> Result<(), String> {
    let sv_pre = r.sync_meta()?.schema_version;
    let r1_req = StoreRead::TableGet { table: "conf_items".into(), pk: SqlVal::Text("r1".into()) };
    let kv2_req = StoreRead::TableGet { table: "conf_kv".into(), pk: SqlVal::Int(2) };
    let r1_pre = r.read(r1_req.clone())?;
    let kv2_pre = r.read(kv2_req.clone())?;
    let items_spec = |pk: &str, cols: Vec<ColSpec>| {
        TableSpec::new("conf_items", pk, cols).with_versioned(true)
    };
    let id_col = || ColSpec::new("id", ColType::Text);
    // Re-ensuring a column subset (no DDL, safe for fixed-schema backends) must not narrow.
    r.backend
        .ensure_table_spec(&items_spec("id", vec![id_col(), ColSpec::new("code", ColType::Text)]))?;
    r.backend.ensure_table_spec(&TableSpec::new(
        "conf_kv",
        "seq_id",
        vec![ColSpec::new("seq_id", ColType::Int), ColSpec::new("label", ColType::Text)],
    ))?;
    for (label, bad) in [
        ("pk mismatch", items_spec("code", vec![id_col(), ColSpec::new("code", ColType::Text)])),
        ("Json->Text", items_spec("id", vec![id_col(), ColSpec::new("meta", ColType::Text)])),
        ("Bool->Int", items_spec("id", vec![id_col(), ColSpec::new("active", ColType::Int)])),
        ("Int->Text", items_spec("id", vec![id_col(), ColSpec::new("count", ColType::Text)])),
    ] {
        ensure(r.backend.ensure_table_spec(&bad).is_err(), format!("reject {label}"))?;
    }
    eq(&r.sync_meta()?.schema_version, &sv_pre, "subset/rejected ensure keeps schema_version")?;
    eq(&r.read(r1_req)?, &r1_pre, "subset ensure keeps conf_items TableGet row")?;
    let got_items: Vec<NormalizedRow> = match r.read(StoreRead::TableQuery {
        table: "conf_items".into(),
        query: TableQuery::new(),
    })? {
        StoreReadResult::TableRows(rows) => rows
            .into_iter()
            .map(|row| NormalizedRow { columns: row.columns, version: row.version })
            .collect(),
        other => return Err(format!("expected TableRows, got {other:?}")),
    };
    eq(&got_items.as_slice(), &expected_items, "subset ensure keeps conf_items TableQuery rows")?;
    eq(&r.read(kv2_req)?, &kv2_pre, "subset ensure keeps conf_kv TableGet row")?;
    let want_kv_cols = if r.caps.dynamic_table_ddl { 4 } else { 3 };
    match r.read(StoreRead::TableQuery { table: "conf_kv".into(), query: TableQuery::new() })? {
        StoreReadResult::TableRows(rows) => {
            eq(&rows.len(), &2, "subset ensure keeps conf_kv row count")?;
            for row in &rows {
                eq(&row.columns.len(), &want_kv_cols, "subset ensure keeps conf_kv columns")?;
            }
        }
        other => return Err(format!("expected TableRows, got {other:?}")),
    }
    Ok(())
}

pub(super) fn check_dedupe_and_op_leases(r: &mut Runner<'_>) -> Result<(), String> {
    let ops = vec![put_node(
        Some("conf-dedupe"),
        &["dedupe"],
        ALICE,
        json!({"v": 1}),
    )];
    let req_hash = compute_commit_request_hash(&[], &ops, None);
    let other_hash = sha256_hex_json(&json!({"other": true}));

    // Invalid client_op_id must always fail with Validation.
    let bad_id = r.commit_meta(
        ALICE,
        &[],
        &ops,
        &CommitMeta::with_client_op_id("bad op id"),
    );
    ensure(
        matches!(bad_id, Err(CommitError::Validation(_))),
        "bad client_op_id -> Validation",
    )?;

    if r.caps.commit_dedupe {
        r.tick();
        let meta = CommitMeta::with_client_op_id("conf-op-1");
        ensure(
            r.backend
                .lookup_commit_dedupe(ALICE, "conf-op-1", &req_hash)?
                .is_none(),
            "lookup_commit_dedupe misses before commit",
        )?;
        let first = r.commit_meta(ALICE, &[], &ops, &meta)?;
        ensure(!first.deduped, "first commit not deduped")?;
        eq(
            &first.client_op_id.as_deref(),
            &Some("conf-op-1"),
            "result echoes client_op_id",
        )?;
        eq(
            &first.events[0].client_op_id.as_deref(),
            &Some("conf-op-1"),
            "event echoes op_id",
        )?;

        let replay = r.commit_meta(ALICE, &[], &ops, &meta)?;
        ensure(replay.deduped, "replay commit marked deduped")?;
        eq(&replay.head_seq, &first.head_seq, "replay keeps head_seq")?;
        let cached = r
            .backend
            .lookup_commit_dedupe(ALICE, "conf-op-1", &req_hash)?
            .ok_or_else(|| "lookup_commit_dedupe should hit".to_string())?;
        ensure(cached.deduped, "lookup_commit_dedupe hit marked deduped")?;

        let conflict = r.commit_meta(
            ALICE,
            &[],
            &[put_node(
                Some("conf-dedupe"),
                &["dedupe"],
                ALICE,
                json!({"v": 2}),
            )],
            &meta,
        );
        ensure(
            matches!(conflict, Err(CommitError::IdempotencyConflict(_))),
            "reused client_op_id with different payload -> IdempotencyConflict",
        )?;
        ensure(
            matches!(
                r.backend
                    .lookup_commit_dedupe(ALICE, "conf-op-1", &other_hash),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "lookup_commit_dedupe hash mismatch -> IdempotencyConflict",
        )?;

        // Caller isolation: ALPHA may reuse the same client_op_id independently.
        let alpha_ops = vec![put_node(
            Some("conf-dedupe-2"),
            &["dedupe"],
            ALPHA,
            json!({"v": 1}),
        )];
        let alpha_res = r.commit_meta(ALPHA, &[], &alpha_ops, &meta)?;
        ensure(!alpha_res.deduped, "client_op_id is scoped per caller")?;
    } else {
        let h0 = r.head_seq()?;
        let err = r.commit_meta(
            ALICE,
            &[],
            &ops,
            &CommitMeta::with_client_op_id("conf-op-1"),
        );
        ensure(
            matches!(err, Err(CommitError::Backend(_))),
            format!("commit_dedupe=false must return CommitError::Backend, got {err:?}"),
        )?;
        ensure(
            r.backend
                .lookup_commit_dedupe(ALICE, "conf-op-1", &req_hash)?
                .is_none(),
            "commit_dedupe=false lookup returns Ok(None)",
        )?;
        eq(
            &r.head_seq()?,
            &h0,
            "head_seq unchanged when commit_dedupe=false",
        )?;
        eq(
            &r.get_node("conf-dedupe")?,
            &None,
            "zero partial write when commit_dedupe=false",
        )?;
    }

    let h1 = sha256_hex_json(&json!({"lease": 1}));
    if r.caps.op_reservation {
        let h0 = r.head_seq()?;
        eq(
            &r.backend
                .reserve_op(ALICE, "conf-lease-ok", "boot-a", &h1)?,
            &OpReserveResult::Reserved,
            "reserve_op fresh",
        )?;
        match r
            .backend
            .reserve_op(ALICE, "conf-lease-ok", "boot-a", &h1)?
        {
            OpReserveResult::Existing { record } => {
                eq(
                    &record.status,
                    &OpStatusKind::Pending,
                    "same-boot reserve stays Pending",
                )?;
            }
            other => return Err(format!("expected Existing Pending, got {other:?}")),
        }
        ensure(
            matches!(
                r.backend
                    .reserve_op(ALICE, "conf-lease-ok", "boot-a", &other_hash),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "reserve_op hash mismatch -> IdempotencyConflict",
        )?;
        if r.caps.commit_dedupe {
            ensure(
                matches!(
                    r.backend.reserve_op(ALICE, "conf-op-1", "boot-a", &h1),
                    Err(CommitError::IdempotencyConflict(_))
                ),
                "reserve_op conflicts with prior commit client_op_id",
            )?;
        }
        ensure(
            matches!(
                r.backend.complete_op(
                    ALICE,
                    "conf-lease-missing",
                    "boot-a",
                    OpCompletion::Committed {
                        seq: None,
                        outcome: json!({})
                    },
                ),
                Err(CommitError::PreconditionFailed(_))
            ),
            "complete_op unreserved -> PreconditionFailed",
        )?;
        let done = r.backend.complete_op(
            ALICE,
            "conf-lease-ok",
            "boot-a",
            OpCompletion::Committed {
                seq: Some(h0),
                outcome: json!({"done": true}),
            },
        )?;
        eq(
            &done.status,
            &OpStatusKind::Committed,
            "complete_op Committed",
        )?;
        eq(&done.seq, &Some(h0), "complete_op seq")?;
        ensure(
            matches!(
                r.backend.complete_op(
                    ALICE,
                    "conf-lease-ok",
                    "boot-a",
                    OpCompletion::Committed {
                        seq: None,
                        outcome: json!({})
                    },
                ),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "double complete_op -> IdempotencyConflict",
        )?;

        r.backend
            .reserve_op(ALICE, "conf-lease-rej", "boot-a", &h1)?;
        let rej = r.backend.complete_op(
            ALICE,
            "conf-lease-rej",
            "boot-a",
            OpCompletion::Rejected {
                error: "nope".into(),
                outcome: Some(json!({"code": 4})),
            },
        )?;
        eq(&rej.status, &OpStatusKind::Rejected, "complete_op Rejected")?;
        eq(
            &rej.error.as_deref(),
            &Some("nope"),
            "complete_op Rejected error",
        )?;

        ensure(
            matches!(
                r.backend.renew_op(ALICE, "conf-lease-missing", "boot-a"),
                Err(CommitError::PreconditionFailed(_))
            ),
            "renew_op unreserved -> PreconditionFailed",
        )?;
        ensure(
            matches!(
                r.backend.renew_op(ALICE, "conf-lease-ok", "boot-a"),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "renew_op committed -> IdempotencyConflict",
        )?;
        r.backend
            .reserve_op(ALICE, "conf-lease-unk", "boot-a", &h1)?;
        eq(
            &r.backend
                .op_status(ALICE, "conf-lease-unk", "boot-b")?
                .map(|x| x.status),
            &Some(OpStatusKind::Pending),
            "unexpired cross-boot op_status stays Pending",
        )?;
        ensure(
            matches!(
                r.backend.reserve_op(ALICE, "conf-lease-unk", "boot-b", &h1)?,
                OpReserveResult::Existing { ref record } if record.status == OpStatusKind::Pending
            ),
            "unexpired cross-boot reserve_op stays Pending",
        )?;
        ensure(
            matches!(
                r.backend.renew_op(ALICE, "conf-lease-unk", "boot-b"),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "wrong-boot renew_op -> IdempotencyConflict",
        )?;
        ensure(
            matches!(
                r.backend.complete_op(
                    ALICE,
                    "conf-lease-unk",
                    "boot-b",
                    OpCompletion::Committed { seq: None, outcome: json!({}) },
                ),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "wrong-boot complete_op -> IdempotencyConflict",
        )?;
        eq(
            &r.backend
                .fail_op_unknown(ALICE, "conf-lease-unk", "boot-b")?,
            &None,
            "wrong-boot fail_op_unknown returns None",
        )?;
        eq(
            &r.backend.renew_op(ALICE, "conf-lease-unk", "boot-a")?.status,
            &OpStatusKind::Pending,
            "same-boot renew_op keeps Pending",
        )?;
        eq(
            &r.backend
                .fail_op_unknown(ALICE, "conf-lease-unk", "boot-a")?
                .map(|x| x.status),
            &Some(OpStatusKind::Unknown),
            "same-boot fail_op_unknown marks Unknown",
        )?;
        eq(
            &r.backend
                .op_status(ALICE, "conf-lease-unk", "boot-a")?
                .map(|x| x.status),
            &Some(OpStatusKind::Unknown),
            "fail_op_unknown persists Unknown",
        )?;
        ensure(
            matches!(
                r.backend.renew_op(ALICE, "conf-lease-unk", "boot-a"),
                Err(CommitError::IdempotencyConflict(_))
            ),
            "renew_op unknown -> IdempotencyConflict",
        )?;
        if let Some(clock) = r.clock {
            check_op_lease_expiry_with_clock(r.backend.as_ref(), clock, &h1)?;
        }
        eq(
            &r.backend.op_status(ALPHA, "conf-lease-ok", "boot-a")?,
            &None,
            "op_status scoped",
        )?;
        eq(&r.head_seq()?, &h0, "op leases emit zero StoreEvents")?;
    } else {
        let h0 = r.head_seq()?;
        ensure(
            matches!(
                r.backend.reserve_op(ALICE, "conf-lease-ok", "boot-a", &h1),
                Err(CommitError::Backend(_))
            ),
            "op_reservation=false reserve_op -> CommitError::Backend",
        )?;
        ensure(
            matches!(
                r.backend.renew_op(ALICE, "conf-lease-ok", "boot-a"),
                Err(CommitError::Backend(_))
            ),
            "op_reservation=false renew_op -> CommitError::Backend",
        )?;
        ensure(
            matches!(
                r.backend.complete_op(
                    ALICE,
                    "conf-lease-ok",
                    "boot-a",
                    OpCompletion::Committed {
                        seq: None,
                        outcome: json!({})
                    },
                ),
                Err(CommitError::Backend(_))
            ),
            "op_reservation=false complete_op -> CommitError::Backend",
        )?;
        ensure(
            matches!(
                r.backend.fail_op_unknown(ALICE, "conf-lease-ok", "boot-a"),
                Err(CommitError::Backend(_))
            ),
            "op_reservation=false fail_op_unknown -> CommitError::Backend",
        )?;
        ensure(
            r.backend
                .op_status(ALICE, "conf-lease-ok", "boot-a")
                .is_err(),
            "op_reservation=false op_status -> Err",
        )?;
        eq(
            &r.head_seq()?,
            &h0,
            "head_seq unchanged when op_reservation=false",
        )?;
    }

    r.sections.push("dedupe_and_op_leases");
    Ok(())
}

pub(super) fn check_pubsub_and_isolation(r: &mut Runner<'_>) -> Result<(), String> {
    r.backend.isolate_edge_kind(EDGE_ISO);
    let iso = r.backend.isolated_edge_kinds();
    if r.caps.isolate_edge_kind {
        ensure(
            iso.iter().any(|k| k == EDGE_ISO),
            "isolated_edge_kinds records conf_iso",
        )?;
    } else {
        ensure(
            iso.is_empty(),
            "isolate_edge_kind=false keeps isolated_edge_kinds empty",
        )?;
    }

    let filter = WatchFilter {
        include_prefixes: vec!["conf-w-".into()],
        exclude_prefixes: vec!["conf-w-skip".into()],
        include_tags: vec!["watch:".into()],
        exclude_tags: vec!["watch:mute".into()],
    }
    .normalized()?;

    let mut sub_all = r.backend.subscribe_all();
    let mut sub_src = r.backend.subscribe(&[Handle::Node("conf-a".into())]);
    let mut sub_dst = r.backend.subscribe(&[Handle::Node("conf-b".into())]);
    let mut sub_flt = r.backend.subscribe_filtered(None, &filter);

    // 1. Isolated edge mutation: src wakes; dst wakes iff !isolate_edge_kind.
    let s0 = r.head_seq()?;
    r.tick();
    let e_iso = r.commit_as(
        ALICE,
        &[],
        &[put_edge(
            ALICE,
            "conf-a",
            Handle::Node("conf-b".into()),
            EDGE_ISO,
        )],
    )?;
    wait_for_seq(&mut sub_all, s0, e_iso.head_seq, "sub_all(iso)")?;
    wait_for_seq(&mut sub_src, s0, e_iso.head_seq, "sub_src(iso)")?;
    let dst_hits = drain_in_range(&mut sub_dst, s0, e_iso.head_seq);
    if r.caps.isolate_edge_kind {
        ensure(
            dst_hits.is_empty(),
            format!("isolated edge woke dst: {dst_hits:?}"),
        )?;
    } else {
        ensure(!dst_hits.is_empty(), "non-isolated edge must wake dst")?;
    }

    // 2. Muted node: excluded by WatchFilter when push_watch_filter is true.
    let s1 = e_iso.head_seq;
    r.tick();
    let e_mute = r.commit_as(
        ALICE,
        &[],
        &[put_node(
            Some("conf-w-mute"),
            &["watch:hit", "watch:mute"],
            ALICE,
            json!({}),
        )],
    )?;
    wait_for_seq(&mut sub_all, s1, e_mute.head_seq, "sub_all(mute)")?;
    let mute_hits = drain_in_range(&mut sub_flt, s1, e_mute.head_seq);
    if r.caps.push_watch_filter {
        ensure(
            mute_hits.is_empty(),
            format!("WatchFilter let muted event wake: {mute_hits:?}"),
        )?;
    } else {
        ensure(
            !mute_hits.is_empty(),
            "push_watch_filter=false must still deliver event",
        )?;
    }

    // 3. Matching node: always wakes sub_flt.
    let s2 = e_mute.head_seq;
    r.tick();
    let e_hit = r.commit_as(
        ALICE,
        &[],
        &[put_node(
            Some("conf-w-hit"),
            &["watch:hit"],
            ALICE,
            json!({}),
        )],
    )?;
    wait_for_seq(&mut sub_all, s2, e_hit.head_seq, "sub_all(hit)")?;
    wait_for_seq(&mut sub_flt, s2, e_hit.head_seq, "sub_flt(hit)")?;

    // 4. Legacy tagless node.deleted evaluation via matches_event_with_backend.
    let tag_only = WatchFilter {
        include_tags: vec!["watch:hit".into()],
        ..Default::default()
    }
    .normalized()?;
    let legacy_del = StoreEvent {
        seq: 1,
        kind: StoreEventKind::NodeDeleted.as_str().into(),
        actor: ALICE.into(),
        target: "conf-del".into(),
        payload: json!({"id": "conf-del"}),
        created_at: 0,
        client_op_id: None,
    };
    eq(
        &tag_only.matches_event_with_backend(r.backend.as_ref(), &legacy_del, &iso),
        &r.caps.deleted_node_tags,
        "matches_event_with_backend on legacy tagless node.deleted",
    )?;

    r.sections.push("pubsub_and_isolation");
    Ok(())
}

pub(super) fn check_deleted_node_visibility(
    r: &mut Runner<'_>,
    pub_del_ev: &StoreEvent,
) -> Result<(), String> {
    use crate::rpc_server::{StoreServerAuth, StoreSessionAuth};
    use std::collections::HashMap;

    // Non-CAS delete of a private node (body visibility + body.tags + body.channel)
    // and CAS delete of an owner-only node (tag + hyphenated body visibility).
    r.tick();
    r.commit_as(
        ALPHA,
        &[],
        &[put_node(
            Some("conf-del-priv"),
            &["priv-tmp"],
            ALPHA,
            json!({
                "visibility": " Private ",
                "tags": ["visibility:SELF", "visibility:private"],
                "channel": "conf-sec",
            }),
        )],
    )?;
    let cd_priv = r.commit_as(
        ALPHA,
        &[],
        &[CommitOp::DeleteNode {
            id: "conf-del-priv".into(),
            actor: ALPHA.into(),
        }],
    )?;
    eq(&cd_priv.events.len(), &1, "conf-del-priv emits 1 event")?;
    let priv_ev = &cd_priv.events[0];
    eq(&priv_ev.payload["owner"], &json!(ALPHA), "conf-del-priv owner")?;
    eq(&priv_ev.payload["tags"], &json!(["priv-tmp"]), "conf-del-priv tags")?;
    eq(
        &priv_ev.payload["visibility"],
        &json!(["private", "self"]),
        "conf-del-priv normalized visibility",
    )?;
    eq(&priv_ev.payload["channel"], &json!("conf-sec"), "conf-del-priv channel")?;

    let own_ev_synth = StoreEvent {
        seq: 0,
        kind: "node.deleted".into(),
        actor: ALICE.into(),
        target: "conf-del-own".into(),
        payload: json!({
            "id": "conf-del-own",
            "owner": ALICE,
            "visibility": ["owner_only"],
            "channel": "conf-own",
            "tags": ["visibility:owner_only", "channel:conf-own"],
        }),
        created_at: 0,
        client_op_id: None,
    };
    let own_ev = &own_ev_synth;

    let legacy_missing = StoreEvent {
        seq: r.head_seq()? + 1,
        kind: StoreEventKind::NodeDeleted.as_str().into(),
        actor: ALICE.into(),
        target: "conf-del".into(),
        payload: json!({"id": "conf-del", "tags": ["item"]}),
        created_at: 0,
        client_op_id: None,
    };
    let pol = |p: &str| -> Result<crate::SessionReadPolicy, String> {
        Ok(StoreSessionAuth::for_principal(StoreServerAuth::unarmed(), p)
            .map_err(|e| e.to_string())?
            .read_policy())
    };
    let be = r.backend.as_ref();
    // ADR 0001: on an unrostered (`S = 0`) Store without a `ReadAuthorizer`,
    // `visibility:owner_only` fails closed for every `Principal` (including
    // `human:alice` and `human:owner`), while `AllowAll` still sees it.
    for (who, want_pub, want_priv, want_own) in [
        (ALPHA, true, true, false),
        ("agent:beta", true, false, false),
        (ALICE, true, false, false),
        (crate::backend::DEFAULT_HUMAN_PRINCIPAL, true, false, false),
    ] {
        let p = pol(who)?;
        let mut cache = HashMap::new();
        eq(
            &p.is_event_visible(be, pub_del_ev, &mut cache).map_err(|e| e.message)?,
            &want_pub,
            &format!("{who} sees conf-del"),
        )?;
        eq(
            &p.is_event_visible(be, priv_ev, &mut cache).map_err(|e| e.message)?,
            &want_priv,
            &format!("{who} sees conf-del-priv"),
        )?;
        let got_own = match p.is_event_visible(be, own_ev, &mut cache) {
            Ok(v) => v,
            Err(e) if be.is_remote_rpc() && !want_own && e.message.contains("permission denied") => {
                false
            }
            Err(e) => return Err(e.message),
        };
        eq(&got_own, &want_own, &format!("{who} sees conf-del-own"))?;
        eq(
            &p.is_event_visible(be, &legacy_missing, &mut cache).map_err(|e| e.message)?,
            &false,
            &format!("{who} fails closed on missing-metadata Node(None)"),
        )?;
    }
    let mut allow_cache = HashMap::new();
    eq(
        &crate::SessionReadPolicy::AllowAll
            .is_event_visible(be, own_ev, &mut allow_cache)
            .map_err(|e| e.message)?,
        &true,
        "AllowAll sees conf-del-own",
    )?;
    Ok(())
}

pub(super) fn check_after_cursor(r: &mut Runner<'_>) -> Result<(), String> {
    let h0 = r.head_seq()?;
    let before = r.backend.after_cursor()?;
    eq(
        &r.read(StoreRead::AfterCursor)?,
        &StoreReadResult::AfterCursor(before),
        "AfterCursor",
    )?;
    if r.caps.advance_after_cursor {
        let target = before.max(5);
        eq(
            &r.backend.advance_after_cursor(target)?,
            &target,
            "advance_after_cursor up",
        )?;
        eq(
            &r.backend.advance_after_cursor(1)?,
            &target,
            "advance_after_cursor monotonic",
        )?;
        eq(
            &r.backend.after_cursor()?,
            &target,
            "after_cursor persisted",
        )?;
        eq(
            &r.head_seq()?,
            &h0,
            "advance_after_cursor emits zero events",
        )?;
        ensure(
            matches!(
                r.backend.advance_after_cursor_fenced(target + 1, "not-a-lease", 1),
                Err(CommitError::Validation(_))
            ),
            "advance_after_cursor_fenced rejects non-lease key",
        )?;
        ensure(
            matches!(
                r.backend.advance_after_cursor_fenced(target + 1, "lease:store:conf_missing", 0),
                Err(CommitError::Validation(_))
            ),
            "advance_after_cursor_fenced rejects zero fencing_token",
        )?;
        ensure(
            matches!(
                r.backend.advance_after_cursor_fenced(target + 1, "lease:store:conf_missing", 1),
                Err(CommitError::PreconditionFailed(_))
            ),
            "advance_after_cursor_fenced rejects missing lease",
        )?;
        eq(&r.backend.after_cursor()?, &target, "cursor unchanged on rejected fence")?;
    } else {
        eq(
            &r.backend.advance_after_cursor(before.saturating_add(10))?,
            &0,
            "advance_after_cursor=false returns Ok(0)",
        )?;
        ensure(
            matches!(
                r.backend.advance_after_cursor_fenced(
                    before.saturating_add(10),
                    "lease:store:conf_missing",
                    1,
                ),
                Err(CommitError::Backend(_))
            ),
            "advance_after_cursor=false advance_after_cursor_fenced -> CommitError::Backend",
        )?;
        eq(
            &r.backend.after_cursor()?,
            &before,
            "after_cursor unchanged when unsupported",
        )?;
        eq(
            &r.head_seq()?,
            &h0,
            "head_seq unchanged when advance_after_cursor=false",
        )?;
    }
    r.sections.push("after_cursor");
    Ok(())
}

pub(super) fn check_scratch(r: &mut Runner<'_>) -> Result<(), String> {
    let h0 = r.head_seq()?;
    let items_spec = TableSpec::from(&CONFORMANCE_ITEMS_SCHEMA);
    let req = ScratchCommitRequest {
        preconditions: vec![Precondition::NodeVersion {
            id: "conf-a".into(),
            expected: 4,
        }],
        ops: vec![put_node(
            Some("conf-scratch"),
            &["dry"],
            ALICE,
            json!({"s": 1}),
        )],
        reads: vec![
            StoreRead::Node {
                id: "conf-scratch".into(),
            },
            StoreRead::TableGet {
                table: "conf_items".into(),
                pk: SqlVal::Text("r1".into()),
            },
        ],
        tables: Vec::new(),
        max_rows: Some(500),
    };
    let empty_req = ScratchCommitRequest {
        preconditions: vec![Precondition::NodeVersion {
            id: "conf-a".into(),
            expected: 0,
        }],
        ops: vec![put_node(
            Some("conf-scratch"),
            &["dry"],
            ALICE,
            json!({"s": 2}),
        )],
        reads: vec![StoreRead::Node {
            id: "conf-a".into(),
        }],
        tables: Vec::new(),
        max_rows: Some(100),
    };
    if r.caps.simulate_scratch {
        let resp = r
            .backend
            .simulate_scratch(std::slice::from_ref(&items_spec), &req)?;
        ensure(
            resp.ok && resp.rolled_back,
            format!("scratch ok+rolled_back: {resp:?}"),
        )?;
        ensure(resp.fork.seeded_from_store, "scratch seeded_from_store")?;
        eq(
            &resp.diff.nodes_created.len(),
            &1,
            "scratch diff nodes_created",
        )?;
        eq(&resp.reads.len(), &2, "scratch reads len")?;

        let fail_resp = r.backend.simulate_scratch(&[], &empty_req)?;
        ensure(!fail_resp.ok, "scratch detects existing conf-a CAS failure")?;
        eq(
            &fail_resp.error_kind,
            &Some(ScratchErrorKind::PreconditionFailed),
            "scratch error_kind",
        )?;

        let empty_resp = r.backend.simulate_scratch_empty(&[], &empty_req)?;
        ensure(
            empty_resp.ok && !empty_resp.fork.seeded_from_store,
            "scratch_empty unseeded",
        )?;
        eq(
            &empty_resp.diff.nodes_created.len(),
            &1,
            "scratch_empty creates node",
        )?;
    } else {
        ensure(
            r.backend.simulate_scratch(&[items_spec], &req).is_err(),
            "simulate_scratch=false must return Err",
        )?;
        ensure(
            r.backend.simulate_scratch_empty(&[], &empty_req).is_err(),
            "simulate_scratch_empty=false must return Err",
        )?;
    }
    eq(&r.head_seq()?, &h0, "scratch never mutates head_seq")?;
    eq(
        &r.get_node("conf-scratch")?,
        &None,
        "scratch never persists node",
    )?;
    r.sections.push("scratch");
    Ok(())
}

pub(super) fn check_file_action(r: &mut Runner<'_>) -> Result<Vec<ExportBlobMeta>, String> {
    let h0 = r.head_seq()?;
    if !r.caps.file_action {
        for act in [
            StoreFileAction::Write {
                data: b"x".to_vec(),
                overwrite: false,
            },
            StoreFileAction::Read,
            StoreFileAction::Exists,
            StoreFileAction::Delete,
        ] {
            ensure(
                r.file_action("blobs/conf-a.bin", act).is_err(),
                "file_action=false must return Err",
            )?;
        }
        eq(
            &r.head_seq()?,
            &h0,
            "head_seq unchanged when file_action=false",
        )?;
        r.sections.push("file_action");
        return Ok(Vec::new());
    }

    ensure(
        r.file_action("../escape.bin", StoreFileAction::Exists)
            .is_err(),
        "file_action rejects path traversal",
    )?;
    eq(
        &r.file_action("blobs/conf-a.bin", StoreFileAction::Exists)?,
        &StoreFileResult::Exists { exists: false },
        "file_action missing Exists",
    )?;
    eq(
        &r.file_action(
            "blobs/conf-a.bin",
            StoreFileAction::Write {
                data: b"hello".to_vec(),
                overwrite: false,
            },
        )?,
        &StoreFileResult::Written {
            wrote: true,
            size_bytes: 5,
        },
        "file_action initial write",
    )?;
    eq(
        &r.file_action(
            "blobs/conf-a.bin",
            StoreFileAction::Write {
                data: b"ignored!".to_vec(),
                overwrite: false,
            },
        )?,
        &StoreFileResult::Written {
            wrote: false,
            size_bytes: 5,
        },
        "file_action no-clobber write",
    )?;
    eq(
        &r.file_action(
            "blobs/conf-a.bin",
            StoreFileAction::Write {
                data: b"updated!".to_vec(),
                overwrite: true,
            },
        )?,
        &StoreFileResult::Written {
            wrote: true,
            size_bytes: 8,
        },
        "file_action overwrite",
    )?;
    eq(
        &r.file_action("blobs/conf-a.bin", StoreFileAction::Read)?,
        &StoreFileResult::Bytes {
            data: Some(b"updated!".to_vec()),
        },
        "file_action Read",
    )?;
    r.file_action(
        "blobs/conf-b.bin",
        StoreFileAction::Write {
            data: b"second".to_vec(),
            overwrite: false,
        },
    )?;
    r.file_action(
        "blobs/conf-tmp.bin",
        StoreFileAction::Write {
            data: b"tmp".to_vec(),
            overwrite: false,
        },
    )?;
    r.file_action(
        "artifacts/conf-outside.txt",
        StoreFileAction::Write {
            data: b"outside".to_vec(),
            overwrite: false,
        },
    )?;
    eq(
        &r.file_action("blobs/conf-tmp.bin", StoreFileAction::Delete)?,
        &StoreFileResult::Deleted { deleted: true },
        "file_action Delete existing",
    )?;
    eq(
        &r.file_action("blobs/conf-tmp.bin", StoreFileAction::Delete)?,
        &StoreFileResult::Deleted { deleted: false },
        "file_action Delete missing",
    )?;
    eq(&r.head_seq()?, &h0, "file_action emits zero StoreEvents")?;
    r.sections.push("file_action");
    Ok(vec![
        ExportBlobMeta {
            path: "blobs/conf-a.bin".into(),
            sha256: hex::encode(Sha256::digest(b"updated!")),
            size_bytes: 8,
        },
        ExportBlobMeta {
            path: "blobs/conf-b.bin".into(),
            sha256: hex::encode(Sha256::digest(b"second")),
            size_bytes: 6,
        },
    ])
}

pub(super) fn check_open_sibling(r: &mut Runner<'_>) -> Result<(), String> {
    let h0 = r.head_seq()?;
    if r.caps.open_sibling {
        ensure(
            r.backend.open_sibling("../escape.db").is_err(),
            "open_sibling rejects traversal filename",
        )?;
        let sib1 = r
            .backend
            .open_sibling("conf_sibling.db")?
            .ok_or_else(|| "open_sibling=true returned Ok(None)".to_string())?;
        sib1.commit_as_caller(
            ALICE,
            &[],
            &[put_node(
                Some("sib-only"),
                &["sib"],
                ALICE,
                json!({"ok": true}),
            )],
            &[],
        )?;
        eq(
            &r.get_node("sib-only")?,
            &None,
            "sibling write isolated from primary",
        )?;
        let sib2 = r
            .backend
            .open_sibling("conf_sibling.db")?
            .ok_or_else(|| "open_sibling reopen returned Ok(None)".to_string())?;
        match sib2.read(StoreRead::Node {
            id: "sib-only".into(),
        })? {
            StoreReadResult::Node(Some(n)) => eq(&n.id.as_str(), &"sib-only", "sibling reopen")?,
            other => return Err(format!("expected sib-only on reopen, got {other:?}")),
        }
    } else {
        ensure(
            r.backend.open_sibling("conf_sibling.db")?.is_none(),
            "open_sibling=false must return Ok(None)",
        )?;
    }
    eq(
        &r.head_seq()?,
        &h0,
        "open_sibling leaves primary head_seq unchanged",
    )?;
    r.sections.push("open_sibling");
    Ok(())
}

pub(super) fn check_prune_events(r: &mut Runner<'_>, before: &[StoreEvent]) -> Result<(), String> {
    let meta0 = r.sync_meta()?;
    if !r.caps.prune_events {
        ensure(
            r.backend.prune_events_through(2).is_err(),
            "prune_events=false must return Err",
        )?;
        let meta1 = r.sync_meta()?;
        eq(
            &meta1.head_seq,
            &meta0.head_seq,
            "head_seq unchanged when prune unsupported",
        )?;
        eq(
            &meta1.events_floor_seq,
            &meta0.events_floor_seq,
            "events_floor_seq unchanged when prune unsupported",
        )?;
        eq(
            &r.all_events()?.len(),
            &before.len(),
            "event count unchanged when prune unsupported",
        )?;
        r.sections.push("prune_events");
        return Ok(());
    }

    ensure(meta0.head_seq >= 4, "expected >= 4 events before prune")?;
    let deleted = r.backend.prune_events_through(3)?;
    eq(&deleted, &3, "prune_events_through(3) deleted count")?;
    eq(
        &r.backend.prune_events_through(1)?,
        &0,
        "prune_events_through(1) is monotonic no-op",
    )?;
    let meta1 = r.sync_meta()?;
    eq(
        &meta1.events_floor_seq,
        &3,
        "events_floor_seq advanced to 3",
    )?;
    eq(&meta1.head_seq, &meta0.head_seq, "prune preserves head_seq")?;
    let rem = r.all_events()?;
    eq(
        &rem.first().map(|e| e.seq),
        &Some(4),
        "first surviving event seq is 4",
    )?;
    eq(&rem.len(), &(before.len() - 3), "surviving event count")?;
    r.sections.push("prune_events");
    Ok(())
}

fn export_all_table_rows(r: &mut Runner<'_>, table: &str) -> Result<Vec<NormalizedRow>, String> {
    let mut out = Vec::new();
    let mut cur: Option<SqlVal> = None;
    loop {
        match r.export(StoreExportRequest::TableRows {
            table: table.into(),
            after_pk: cur,
            min_updated_at: None,
            limit: Some(1),
        })? {
            StoreExportResult::TableRows { rows, next_cursor } => {
                ensure(rows.len() <= 1, "export TableRows honors limit=1")?;
                out.extend(rows.into_iter().map(|row| NormalizedRow {
                    columns: row.columns,
                    version: row.version,
                }));
                match next_cursor {
                    Some(c) => cur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export TableRows, got {other:?}")),
        }
    }
    Ok(out)
}

fn export_all_table_keys(
    r: &mut Runner<'_>,
    table: &str,
) -> Result<Vec<(SqlVal, Option<u64>)>, String> {
    let mut out = Vec::new();
    let mut cur: Option<SqlVal> = None;
    loop {
        match r.export(StoreExportRequest::TableKeys {
            table: table.into(),
            after_pk: cur,
            limit: Some(1),
        })? {
            StoreExportResult::TableKeys { rows, next_cursor } => {
                ensure(rows.len() <= 1, "export TableKeys honors limit=1")?;
                out.extend(rows.into_iter().map(|k: ExportTableKey| (k.pk, k.version)));
                match next_cursor {
                    Some(c) => cur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export TableKeys, got {other:?}")),
        }
    }
    Ok(out)
}

pub(super) fn check_export(
    r: &mut Runner<'_>,
    late_node_ts: i64,
    late_row_ts: i64,
    expected_blobs: &[ExportBlobMeta],
) -> Result<Option<NormalizedExport>, String> {
    let h0 = r.head_seq()?;
    if !r.caps.export {
        ensure(
            r.export(StoreExportRequest::Manifest {
                include_blobs: false,
            })
            .is_err(),
            "export=false Manifest must return Err",
        )?;
        ensure(
            r.export(StoreExportRequest::Nodes {
                after_id: None,
                min_updated_at: None,
                limit: Some(10),
            })
            .is_err(),
            "export=false Nodes must return Err",
        )?;
        eq(&r.head_seq()?, &h0, "head_seq unchanged when export=false")?;
        r.sections.push("export");
        return Ok(None);
    }

    let m_no_blobs = match r.export(StoreExportRequest::Manifest {
        include_blobs: false,
    })? {
        StoreExportResult::Manifest(m) => m,
        other => return Err(format!("expected Manifest, got {other:?}")),
    };
    eq(
        &m_no_blobs.blobs,
        &None,
        "Manifest include_blobs=false omits blobs count",
    )?;
    let m = match r.export(StoreExportRequest::Manifest {
        include_blobs: true,
    })? {
        StoreExportResult::Manifest(m) => m,
        other => return Err(format!("expected Manifest, got {other:?}")),
    };
    ensure(
        !m.source_kind.trim().is_empty(),
        "Manifest source_kind non-empty",
    )?;
    eq(
        &m.sync_meta,
        &r.sync_meta()?,
        "Manifest sync_meta matches SyncMeta",
    )?;
    eq(
        &m.after_cursor,
        &r.backend.after_cursor()?,
        "Manifest after_cursor matches",
    )?;
    eq(&m.deleted_nodes, &2, "Manifest counts deleted node tombstones")?;
    eq(
        &m.blobs,
        &Some(expected_blobs.len() as u64),
        "Manifest blobs count",
    )?;

    // Paginate Nodes (active + deleted) and verify strict binary ASC order + min_updated_at.
    let mut raw_nodes = Vec::new();
    let mut ncur: Option<String> = None;
    loop {
        match r.export(StoreExportRequest::Nodes {
            after_id: ncur,
            min_updated_at: None,
            limit: Some(2),
        })? {
            StoreExportResult::Nodes { rows, next_cursor } => {
                ensure(rows.len() <= 2, "export Nodes honors limit=2")?;
                raw_nodes.extend(rows);
                match next_cursor {
                    Some(c) => ncur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export Nodes, got {other:?}")),
        }
    }
    ensure(
        raw_nodes.windows(2).all(|w| w[0].id < w[1].id),
        "export Nodes strictly id ASC",
    )?;
    eq(
        &(raw_nodes.len() as u64),
        &(m.active_nodes + m.deleted_nodes),
        "export Nodes total",
    )?;
    ensure(
        raw_nodes.iter().any(|n| n.id == "conf-del" && n.deleted),
        "export Nodes includes deleted tombstone",
    )?;
    let late_nodes = match r.export(StoreExportRequest::Nodes {
        after_id: None,
        min_updated_at: Some(late_node_ts),
        limit: Some(100),
    })? {
        StoreExportResult::Nodes { rows, .. } => rows,
        other => return Err(format!("expected export Nodes, got {other:?}")),
    };
    ensure(
        late_nodes.iter().all(|n| n.updated_at >= late_node_ts)
            && !late_nodes.iter().any(|n| n.id == "conf-b")
            && late_nodes.iter().any(|n| n.id == "conf-c"),
        "export Nodes honors min_updated_at",
    )?;

    // Paginate NodeTagEntries.
    let mut raw_tags = Vec::new();
    let mut tcur: Option<ExportTagCursor> = None;
    loop {
        match r.export(StoreExportRequest::NodeTagEntries {
            after: tcur,
            limit: Some(3),
        })? {
            StoreExportResult::NodeTagEntries { rows, next_cursor } => {
                ensure(rows.len() <= 3, "export NodeTagEntries honors limit=3")?;
                raw_tags.extend(rows);
                match next_cursor {
                    Some(c) => tcur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export NodeTagEntries, got {other:?}")),
        }
    }
    ensure(
        raw_tags
            .windows(2)
            .all(|w| (&w[0].tag, &w[0].node_id) < (&w[1].tag, &w[1].node_id)),
        "export NodeTagEntries strictly (tag, node_id) ASC",
    )?;
    eq(
        &(raw_tags.len() as u64),
        &m.node_tag_entries,
        "export NodeTagEntries total",
    )?;

    // Paginate Edges.
    let mut raw_edges = Vec::new();
    let mut ecur: Option<ExportEdgeCursor> = None;
    loop {
        match r.export(StoreExportRequest::Edges {
            after: ecur,
            limit: Some(2),
        })? {
            StoreExportResult::Edges { rows, next_cursor } => {
                ensure(rows.len() <= 2, "export Edges honors limit=2")?;
                raw_edges.extend(rows);
                match next_cursor {
                    Some(c) => ecur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export Edges, got {other:?}")),
        }
    }
    ensure(
        raw_edges
            .windows(2)
            .all(|w| (&w[0].src, &w[0].dst, &w[0].kind) < (&w[1].src, &w[1].dst, &w[1].kind)),
        "export Edges strictly (src, dst, kind) ASC",
    )?;
    eq(&(raw_edges.len() as u64), &m.edges, "export Edges total")?;

    // Paginate Events + bounded through_seq.
    let mut raw_events = Vec::new();
    let mut ev_cur = 0u64;
    loop {
        match r.export(StoreExportRequest::Events {
            after_seq: ev_cur,
            through_seq: None,
            limit: Some(5),
        })? {
            StoreExportResult::Events { rows, next_cursor } => {
                ensure(rows.len() <= 5, "export Events honors limit=5")?;
                raw_events.extend(rows);
                match next_cursor {
                    Some(c) => ev_cur = c,
                    None => break,
                }
            }
            other => return Err(format!("expected export Events, got {other:?}")),
        }
    }
    eq(&(raw_events.len() as u64), &m.events, "export Events total")?;
    eq(
        &raw_events.first().map(|e| e.seq),
        &m.min_event_seq,
        "export min_event_seq",
    )?;
    eq(
        &raw_events.last().map(|e| e.seq),
        &m.max_event_seq,
        "export max_event_seq",
    )?;
    let bounded_ev = match r.export(StoreExportRequest::Events {
        after_seq: 4,
        through_seq: Some(6),
        limit: Some(10),
    })? {
        StoreExportResult::Events { rows, next_cursor } => {
            eq(&next_cursor, &None, "bounded export Events next_cursor")?;
            rows
        }
        other => return Err(format!("expected export Events, got {other:?}")),
    };
    eq(
        &bounded_ev.iter().map(|e| e.seq).collect::<Vec<_>>(),
        &vec![5, 6],
        "export Events through_seq",
    )?;

    // TableRows & TableKeys (versioned + unversioned) + min_updated_at + error cases.
    let item_rows = export_all_table_rows(r, "conf_items")?;
    let item_keys = export_all_table_keys(r, "conf_items")?;
    let kv_rows = export_all_table_rows(r, "conf_kv")?;
    let kv_keys = export_all_table_keys(r, "conf_kv")?;
    eq(
        &kv_keys,
        &vec![(SqlVal::Int(2), None), (SqlVal::Int(10), None)],
        "export TableKeys numeric Int PK ASC",
    )?;
    let late_items = match r.export(StoreExportRequest::TableRows {
        table: "conf_items".into(),
        after_pk: None,
        min_updated_at: Some(late_row_ts),
        limit: Some(10),
    })? {
        StoreExportResult::TableRows { rows, .. } => rows,
        other => return Err(format!("expected export TableRows, got {other:?}")),
    };
    eq(
        &late_items.len(),
        &1,
        "export TableRows min_updated_at filters to patched r1",
    )?;
    eq(
        &late_items[0].columns.get("id"),
        &Some(&SqlVal::Text("r1".into())),
        "late item is r1",
    )?;
    ensure(
        r.export(StoreExportRequest::TableRows {
            table: "nodes".into(),
            after_pk: None,
            min_updated_at: None,
            limit: Some(1),
        })
        .is_err(),
        "export TableRows rejects builtin table",
    )?;
    ensure(
        r.export(StoreExportRequest::TableKeys {
            table: "conf_missing".into(),
            after_pk: None,
            limit: Some(1),
        })
        .is_err(),
        "export TableKeys rejects missing table",
    )?;

    // Paginate Blobs (must exclude artifacts/conf-outside.txt).
    let mut blobs = Vec::new();
    let mut bcur: Option<String> = None;
    loop {
        match r.export(StoreExportRequest::Blobs {
            after_path: bcur,
            limit: Some(1),
        })? {
            StoreExportResult::Blobs { rows, next_cursor } => {
                ensure(rows.len() <= 1, "export Blobs honors limit=1")?;
                blobs.extend(rows);
                match next_cursor {
                    Some(c) => bcur = Some(c),
                    None => break,
                }
            }
            other => return Err(format!("expected export Blobs, got {other:?}")),
        }
    }
    eq(&blobs.as_slice(), &expected_blobs, "export Blobs metadata")?;
    eq(&r.head_seq()?, &h0, "export is strictly read-only")?;

    let mut nodes: Vec<NormalizedNode> = raw_nodes.iter().map(|n| r.norm_node(n)).collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut tag_entries: Vec<(String, String, String)> = raw_tags
        .into_iter()
        .map(|e| (e.tag, r.norm_id(&e.node_id), e.source))
        .collect();
    tag_entries.sort();
    let edges = raw_edges
        .into_iter()
        .map(|e| (e.src, e.dst, e.kind))
        .collect();
    let events = raw_events.iter().map(|e| r.norm_event(e)).collect();
    let tables = m
        .tables
        .into_iter()
        .map(|t| NormalizedExportTable {
            spec: t.spec,
            row_count: t.row_count,
            version_sum: t.version_sum,
            affinity_inferred: t.affinity_inferred,
        })
        .collect();

    r.sections.push("export");
    Ok(Some(NormalizedExport {
        head_seq: m.sync_meta.head_seq,
        events_floor_seq: m.sync_meta.events_floor_seq,
        after_cursor: m.after_cursor,
        active_nodes: m.active_nodes,
        deleted_nodes: m.deleted_nodes,
        node_tag_entries_count: m.node_tag_entries,
        edges_count: m.edges,
        events_count: m.events,
        min_event_seq: m.min_event_seq,
        max_event_seq: m.max_event_seq,
        tables,
        nodes,
        tag_entries,
        edges,
        events,
        item_rows,
        item_keys,
        kv_rows,
        kv_keys,
        blobs,
    }))
}

fn check_table_revs_validation(r: &Runner<'_>) -> Result<Vec<String>, String> {
    for bad in [
        "",
        "   ",
        "BadCase",
        "bad-name",
        "1abc",
        "a;b",
        "sqlite_master",
        "nodes",
        "edges",
        "events",
        "node_tag_index",
        "store_meta",
        "op_dedupe",
        "_orm_tables",
    ] {
        ensure(
            r.backend.table_revs(&[bad.to_string()]).is_err(),
            format!("table_revs must reject invalid/builtin table '{bad}'"),
        )?;
    }
    let mut max_batch = vec!["conf_items".to_string(), "conf_kv".to_string()];
    for i in 2..MAX_SNAPSHOT_READS {
        max_batch.push(format!("conf_absent_{i}"));
    }
    let mut over_batch = max_batch.clone();
    over_batch.push("conf_absent_over".into());
    ensure(
        r.backend.table_revs(&over_batch).is_err(),
        format!("table_revs must reject > {MAX_SNAPSHOT_READS} tables"),
    )?;
    Ok(max_batch)
}

pub(super) fn check_table_revs(
    r: &mut Runner<'_>,
    head_after_orm: u64,
) -> Result<Option<BTreeMap<String, u64>>, String> {
    let max_batch = check_table_revs_validation(r)?;
    let probe = vec![
        "conf_kv".to_string(),
        "conf_items".to_string(),
        "conf_kv".to_string(),
        "conf_unprovisioned".to_string(),
    ];
    let unprov = conformance_unprovisioned_spec();
    if !r.caps.table_revs {
        eq(&r.backend.table_revs(&[])?, &None, "table_revs=false empty returns Ok(None)")?;
        eq(&r.backend.table_revs(&probe)?, &None, "table_revs=false returns Ok(None)")?;
        eq(&r.backend.table_revs(&max_batch)?, &None, "table_revs=false max batch returns Ok(None)")?;
        r.sections.push("table_revs");
        return Ok(None);
    }

    eq(&r.backend.table_revs(&[])?, &Some(BTreeMap::new()), "table_revs empty returns empty map")?;
    if !r.caps.persistent {
        eq(&r.backend.table_revs(&probe)?, &Some(BTreeMap::new()), "noop table_revs empty")?;
        r.sections.push("table_revs");
        return Ok(Some(BTreeMap::new()));
    }

    // Node/edge-only commits, scratch simulation, and pruning ran after check_orm_tables.
    let h0 = r.head_seq()?;
    ensure(h0 > head_after_orm, "expected node/edge commits between orm_tables and table_revs")?;
    let mut items_rev = 3u64;
    let mut kv_rev = 1u64;
    let expect_revs = |r: &Runner<'_>, items: u64, kv: u64, ctx: &str| -> Result<(), String> {
        eq(
            &r.backend.table_revs(&probe)?,
            &Some(BTreeMap::from([("conf_items".into(), items), ("conf_kv".into(), kv)])),
            ctx,
        )?;
        eq(&r.backend.read(StoreRead::HeadSeq)?, &StoreReadResult::HeadSeq(h0), ctx)
    };
    expect_revs(r, items_rev, kv_rev, "table_revs unchanged across node/edge-only commits")?;
    eq(
        &r.backend.table_revs(&max_batch)?,
        &Some(BTreeMap::from([("conf_items".into(), items_rev), ("conf_kv".into(), kv_rev)])),
        "table_revs accepts MAX_SNAPSHOT_READS batch and omits absent tables",
    )?;
    eq(
        &r.backend.try_read_table_spec(
            &unprov,
            StoreRead::TableGet { table: "conf_unprovisioned".into(), pk: SqlVal::Text("x".into()) },
        )?,
        &None,
        "table_revs executes zero DDL for absent tables",
    )?;

    // Unversioned silent TablePut / TablePatch / TableDelete + no-op delete + 20-op batches.
    r.commit_as(ALICE, &[], &[kv_put(900, "v1", None, true)])?;
    kv_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs unversioned silent TablePut")?;
    r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TablePatch {
            table: "conf_kv".into(),
            pk: SqlVal::Int(900),
            fields: BTreeMap::from([("label".into(), SqlVal::Text("v2".into()))]),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    kv_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs unversioned silent TablePatch")?;
    r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TableDelete {
            table: "conf_kv".into(),
            pk: SqlVal::Int(900),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    kv_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs unversioned silent TableDelete")?;
    r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TableDelete {
            table: "conf_kv".into(),
            pk: SqlVal::Int(999_999),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    expect_revs(r, items_rev, kv_rev, "table_revs absent-row TableDelete is a no-op")?;

    let batch_puts: Vec<CommitOp> = (1000..1020).map(|i| kv_put(i, "b", None, true)).collect();
    r.commit_as(ALICE, &[], &batch_puts)?;
    kv_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs 20-op TablePut batch bumps once")?;
    let batch_dels: Vec<CommitOp> = (1000..1020)
        .map(|i| CommitOp::TableDelete {
            table: "conf_kv".into(),
            pk: SqlVal::Int(i),
            actor: ALICE.into(),
            silent: true,
        })
        .collect();
    r.commit_as(ALICE, &[], &batch_dels)?;
    kv_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs 20-op TableDelete batch bumps once")?;

    // Versioned silent TablePut / TablePatch / TableDelete (cleaned up so conf_items stays intact).
    let tmp_item = |id, code| {
        item_put(
            ItemSeed {
                id,
                code,
                count: 1,
                ratio: 0.0,
                active: true,
                raw: &[],
                meta: json!({}),
                note: None,
            },
            true,
        )
    };
    r.commit_as(ALICE, &[], &[tmp_item("rev-tmp", "c-rev-tmp")])?;
    items_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs versioned silent TablePut")?;
    r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TablePatch {
            table: "conf_items".into(),
            pk: SqlVal::Text("rev-tmp".into()),
            fields: BTreeMap::from([("count".into(), SqlVal::Int(2))]),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    items_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs versioned silent TablePatch")?;
    r.commit_as(
        ALICE,
        &[],
        &[CommitOp::TableDelete {
            table: "conf_items".into(),
            pk: SqlVal::Text("rev-tmp".into()),
            actor: ALICE.into(),
            silent: true,
        }],
    )?;
    items_rev += 1;
    expect_revs(r, items_rev, kv_rev, "table_revs versioned silent TableDelete")?;

    // Multi-table rollback (valid kv_put followed by UNIQUE conflict) and CAS conflict.
    let rb = r.commit_as(ALICE, &[], &[kv_put(901, "ghost", None, true), tmp_item("rev-dup", "c1")]);
    ensure(matches!(rb, Err(CommitError::Backend(_))), format!("expected UNIQUE error, got {rb:?}"))?;
    expect_revs(r, items_rev, kv_rev, "table_revs unchanged after multi-table rollback")?;
    let cas = r.commit_as(
        ALICE,
        &[Precondition::TableVersion {
            table: "conf_items".into(),
            pk: SqlVal::Text("r1".into()),
            expected: 99,
        }],
        &[kv_put(901, "ghost", None, true)],
    );
    ensure(
        matches!(cas, Err(CommitError::PreconditionFailed(_))),
        format!("expected CAS error, got {cas:?}"),
    )?;
    expect_revs(r, items_rev, kv_rev, "table_revs unchanged after CAS conflict")?;

    // Deduplicated client_op_id replay must not advance table_rev.
    if r.caps.commit_dedupe {
        let meta = CommitMeta::with_client_op_id("conf-trev-op-1");
        let ops = [kv_put(902, "ded", None, true)];
        let first = r.commit_meta(ALICE, &[], &ops, &meta)?;
        ensure(!first.deduped, "table_revs dedupe first commit not deduped")?;
        kv_rev += 1;
        expect_revs(r, items_rev, kv_rev, "table_revs dedupe first commit bumps once")?;
        let replay = r.commit_meta(ALICE, &[], &ops, &meta)?;
        ensure(replay.deduped, "table_revs dedupe replay marked deduped")?;
        expect_revs(r, items_rev, kv_rev, "table_revs unchanged on deduped replay")?;
        r.commit_as(
            ALICE,
            &[],
            &[CommitOp::TableDelete {
                table: "conf_kv".into(),
                pk: SqlVal::Int(902),
                actor: ALICE.into(),
                silent: true,
            }],
        )?;
        kv_rev += 1;
        expect_revs(r, items_rev, kv_rev, "table_revs dedupe cleanup delete")?;
    }

    r.sections.push("table_revs");
    Ok(Some(BTreeMap::from([("conf_items".into(), items_rev), ("conf_kv".into(), kv_rev)])))
}

pub(super) fn check_drop_table(
    r: &mut Runner<'_>,
    table_revs: &mut Option<BTreeMap<String, u64>>,
) -> Result<(), String> {
    let meta0 = r.sync_meta()?;
    for builtin in [
        "nodes",
        "edges",
        "events",
        "node_tag_index",
        "store_meta",
        "_orm_tables",
    ] {
        ensure(
            r.backend.drop_table(builtin).is_err(),
            format!("drop_table must reject builtin table '{builtin}'"),
        )?;
    }
    let kv = conformance_kv_spec();
    if r.caps.drop_table {
        eq(
            &r.backend.drop_table("conf_kv")?,
            &true,
            "drop_table existing returns true",
        )?;
        eq(
            &r.backend.drop_table("conf_kv")?,
            &false,
            "drop_table missing returns false",
        )?;
        eq(
            &r.backend.try_read_table_spec(
                &kv,
                StoreRead::TableGet {
                    table: "conf_kv".into(),
                    pk: SqlVal::Int(2),
                },
            )?,
            &None,
            "dropped table absent from try_read_table_spec",
        )?;
        let meta1 = r.sync_meta()?;
        ensure(
            meta1.schema_version > meta0.schema_version,
            "drop_table bumps schema_version",
        )?;
        eq(
            &meta1.head_seq,
            &meta0.head_seq,
            "drop_table emits zero StoreEvents",
        )?;
        if let Some(revs) = table_revs.as_mut() {
            let pre_kv = *revs.get("conf_kv").ok_or("missing pre-drop conf_kv rev")?;
            let items_rev = *revs.get("conf_items").ok_or("missing conf_items rev")?;
            eq(
                &r.backend.table_revs(&["conf_items".into(), "conf_kv".into()])?,
                &Some(BTreeMap::from([("conf_items".into(), items_rev)])),
                "table_revs omits dropped table",
            )?;
            if r.caps.dynamic_table_ddl {
                r.backend.ensure_table_spec(&kv)?;
                let after = r
                    .backend
                    .table_revs(&["conf_kv".into()])?
                    .ok_or("table_revs returned None after recreate")?;
                let recreated = *after.get("conf_kv").ok_or("recreated conf_kv missing rev")?;
                ensure(
                    recreated > pre_kv,
                    format!("table_revs after drop+recreate ({recreated}) must exceed {pre_kv}"),
                )?;
                eq(&recreated, &(pre_kv + 1), "table_revs bumps once on existing drop_table")?;
                revs.insert("conf_kv".into(), recreated);
                eq(&r.backend.drop_table("conf_kv")?, &true, "cleanup drop recreated conf_kv")?;
                eq(
                    &r.backend.table_revs(&["conf_kv".into()])?,
                    &Some(BTreeMap::new()),
                    "table_revs omits re-dropped table",
                )?;
                eq(&r.head_seq()?, &meta0.head_seq, "drop+recreate emits zero StoreEvents")?;
            }
        }
    } else {
        eq(
            &r.backend.drop_table("conf_kv")?,
            &false,
            "drop_table=false returns Ok(false)",
        )?;
        let still = r.backend.try_read_table_spec(
            &kv,
            StoreRead::TableGet {
                table: "conf_kv".into(),
                pk: SqlVal::Int(2),
            },
        )?;
        ensure(
            matches!(still, Some(StoreReadResult::TableRow(Some(_)))),
            "drop_table=false leaves existing table rows intact",
        )?;
        eq(
            &r.head_seq()?,
            &meta0.head_seq,
            "drop_table=false keeps head_seq",
        )?;
        if let Some(revs) = table_revs.as_ref() {
            eq(
                &r.backend.table_revs(&["conf_items".into(), "conf_kv".into()])?,
                &Some(revs.clone()),
                "drop_table=false keeps table_revs unchanged",
            )?;
        }
    }
    r.sections.push("drop_table");
    Ok(())
}

pub(super) fn check_active_nodes_page_and_shutdown(
    r: &mut Runner<'_>,
) -> Result<Vec<NormalizedNode>, String> {
    let mut raw = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = r.backend.active_nodes_page(after.as_deref(), 3)?;
        ensure(page.len() <= 3, "active_nodes_page honors limit=3")?;
        if page.is_empty() {
            break;
        }
        after = page.last().map(|n| n.id.clone());
        let done = page.len() < 3;
        raw.extend(page);
        if done {
            break;
        }
    }
    ensure(
        raw.windows(2).all(|w| w[0].id < w[1].id),
        "active_nodes_page strictly id ASC",
    )?;
    ensure(
        raw.iter().all(|n| !n.deleted),
        "active_nodes_page excludes deleted nodes",
    )?;
    ensure(
        raw.iter().any(|n| n.id == "conf-untagged"),
        "active_nodes_page includes zero-tag node",
    )?;
    ensure(
        !raw.iter().any(|n| n.id == "conf-del"),
        "active_nodes_page omits conf-del",
    )?;

    // Metadata defaults: mutable_tag_prefixes is non-empty (includes `status:`),
    // and raw backends carry no handle-bound explicit_caller.
    let prefixes = r.backend.mutable_tag_prefixes();
    ensure(
        prefixes.iter().any(|p| p == "status:"),
        "mutable_tag_prefixes includes status:",
    )?;
    ensure(
        r.backend.explicit_caller().is_none(),
        "raw backend has no explicit_caller",
    )?;

    // cancel_reconnect must leave an already-open backend usable for reads.
    let h_before = r.head_seq()?;
    r.backend.cancel_reconnect();
    eq(
        &r.head_seq()?,
        &h_before,
        "open backend remains readable after cancel_reconnect",
    )?;

    let mut out: Vec<NormalizedNode> = raw.iter().map(|n| r.norm_node(n)).collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    r.sections.push("active_nodes_page_and_shutdown");
    Ok(out)
}

pub(super) fn check_events_page(r: &mut Runner<'_>, max_seq: u64) -> Result<(), String> {
    let empty = r.backend.query_events_page(&EventsPageQuery {
        since_seq: max_seq,
        max_seq: Some(max_seq),
        ..Default::default()
    })?;
    ensure(
        empty.events.is_empty() && empty.next_seq.is_none() && !empty.has_more,
        "query_events_page empty range returns empty",
    )?;
    ensure(
        r.backend
            .query_events_page(&EventsPageQuery {
                any_of: vec![EventFilter::default(); crate::backend::MAX_EVENT_QUERY_CLAUSES + 1],
                ..Default::default()
            })
            .is_err(),
        "query_events_page rejects > MAX_EVENT_QUERY_CLAUSES",
    )?;

    let clamped = r.backend.query_events_page(&EventsPageQuery {
        since_seq: 0,
        max_seq: Some(max_seq),
        limit: Some(0),
        ..Default::default()
    })?;
    eq(&clamped.events.len(), &1, "query_events_page clamps limit=0 to 1")?;
    eq(&clamped.next_seq, &Some(clamped.events[0].seq), "query_events_page limit=0 next_seq")?;

    let mut asc_seqs = Vec::new();
    let mut cur_since = 0u64;
    for _ in 0..64 {
        let p = r.backend.query_events_page(&EventsPageQuery {
            since_seq: cur_since,
            max_seq: Some(max_seq),
            omit_payload_body: true,
            limit: Some(2),
            ..Default::default()
        })?;
        ensure(p.events.len() <= 2, "query_events_page ASC respects limit=2")?;
        ensure(
            p.events.iter().all(|e| e.payload.get("body").is_none()),
            "query_events_page omit_payload_body strips body",
        )?;
        asc_seqs.extend(p.events.iter().map(|e| e.seq));
        if !p.has_more {
            break;
        }
        let next = p.next_seq.ok_or("query_events_page ASC has_more without next_seq")?;
        ensure(next > cur_since && next < max_seq, "query_events_page ASC monotonic next_seq")?;
        cur_since = next;
    }
    ensure(asc_seqs.len() >= 3, "query_events_page ASC collects multiple events")?;
    ensure(asc_seqs.windows(2).all(|w| w[0] < w[1]), "query_events_page ASC strictly increasing")?;
    eq(&asc_seqs.last().copied(), &Some(max_seq), "query_events_page ASC reaches max_seq")?;

    let mut desc_seqs = Vec::new();
    let mut cur_max = Some(max_seq);
    for _ in 0..64 {
        let p = r.backend.query_events_page(&EventsPageQuery {
            since_seq: 0,
            max_seq: cur_max,
            descending: true,
            limit: Some(2),
            ..Default::default()
        })?;
        ensure(p.events.len() <= 2, "query_events_page DESC respects limit=2")?;
        desc_seqs.extend(p.events.iter().map(|e| e.seq));
        if !p.has_more {
            break;
        }
        let next = p.next_seq.ok_or("query_events_page DESC has_more without next_seq")?;
        ensure(
            next > 0 && cur_max.is_none_or(|prev| next < prev),
            "query_events_page DESC strictly decreasing next_seq",
        )?;
        cur_max = Some(next);
    }
    let expected_desc: Vec<u64> = asc_seqs.iter().copied().rev().collect();
    eq(&desc_seqs, &expected_desc, "query_events_page DESC matches reversed ASC")?;
    Ok(())
}
