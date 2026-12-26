//! Versioned, idempotent, advisory-locked PostgreSQL DDL migrations and identifier helpers.

use crate::config::validate_scope;
use crate::driver::{PgDriver, PgError, PgIsolation, PgTx, PgValue};
use impromptu_store::{generate_store_uid, validate_sql_ident};
use sha2::{Digest, Sha256};

/// Current core PostgreSQL store DDL version recorded in `store_migrations` and `store_meta`.
pub const POSTGRES_SCHEMA_VERSION: u64 = 1;

/// Core table names owned by `impromptu_postgres_store` (forbidden for dynamic ORM tables).
pub const CORE_TABLES: &[&str] = &[
    "store_migrations",
    "store_meta",
    "nodes",
    "node_tag_index",
    "edges",
    "events",
    "blobs",
    "store_tables",
    "op_dedupe",
];

/// Single versioned DDL migration step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub version: u64,
    pub name: &'static str,
    pub statements: Vec<String>,
}

/// Validates a PostgreSQL schema identifier, rejecting system schemas (`pg_*`, `information_schema`).
pub fn validate_pg_schema(raw: &str) -> Result<&str, String> {
    let ident = validate_sql_ident("postgres schema", raw)?;
    if ident.starts_with("pg_") || ident == "information_schema" {
        return Err(format!(
            "postgres schema '{ident}' cannot reference a reserved PostgreSQL system schema"
        ));
    }
    Ok(ident)
}

/// Validates a dynamic ORM table name, rejecting reserved core tables and PostgreSQL's reserved
/// `pg_*` system catalog prefix.
pub fn validate_dynamic_table_name(raw: &str) -> Result<&str, String> {
    let ident = validate_sql_ident("table", raw)?;
    if ident.to_ascii_lowercase().starts_with("pg_") {
        return Err(format!(
            "table '{ident}' must not start with reserved PostgreSQL prefix 'pg_'"
        ));
    }
    if is_core_table(ident) {
        return Err(format!(
            "table '{ident}' is a reserved core postgres_store table"
        ));
    }
    Ok(ident)
}

pub fn is_core_table(name: &str) -> bool {
    impromptu_store::is_builtin_store_table(name)
        || CORE_TABLES.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// Quotes a pre-validated SQL identifier (`[a-z_][a-z0-9_]*`) for PostgreSQL.
pub fn quote_ident(label: &str, raw: &str) -> Result<String, String> {
    let ident = validate_sql_ident(label, raw)?;
    Ok(format!("\"{ident}\""))
}

/// Formats `"<pg_schema>"."<table>"` after validating both identifiers.
pub fn qualify_table(pg_schema: &str, table: &str) -> Result<String, String> {
    let s = validate_pg_schema(pg_schema)?;
    let t = validate_sql_ident("table", table)?;
    Ok(format!("\"{s}\".\"{t}\""))
}

/// Computes a deterministic domain-separated 64-bit key for `pg_advisory_xact_lock(BIGINT)`.
pub fn advisory_lock_key(parts: &[&str]) -> i64 {
    let mut hasher = Sha256::new();
    hasher.update(b"impromptu_postgres_store:v1");
    for part in parts {
        hasher.update(b"\x1f");
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut buf = [0u8; 8];
    buf.copy_from_slice(&digest[..8]);
    i64::from_be_bytes(buf)
}

/// Builds the ordered, idempotent DDL migrations for `pg_schema`.
pub fn build_migrations(pg_schema: &str) -> Result<Vec<Migration>, String> {
    let s = validate_pg_schema(pg_schema)?;
    let qs = format!("\"{s}\"");
    let mut v1 = Vec::new();
    if s != "public" {
        v1.push(format!("CREATE SCHEMA IF NOT EXISTS {qs}"));
    }
    v1.extend([
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"store_migrations\" (\
                version BIGINT PRIMARY KEY CHECK (version >= 1), \
                name TEXT NOT NULL, \
                applied_at BIGINT NOT NULL\
            )"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"store_meta\" (\
                scope TEXT NOT NULL, \
                key TEXT NOT NULL, \
                value TEXT NOT NULL, \
                PRIMARY KEY (scope, key)\
            )"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"nodes\" (\
                scope TEXT NOT NULL, \
                id TEXT NOT NULL, \
                tags TEXT[] NOT NULL DEFAULT '{{}}'::TEXT[], \
                owner TEXT NOT NULL, \
                body JSONB NOT NULL, \
                version BIGINT NOT NULL CHECK (version >= 1), \
                updated_at BIGINT NOT NULL, \
                deleted BOOLEAN NOT NULL DEFAULT FALSE, \
                PRIMARY KEY (scope, id)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_nodes_tags_gin\" \
                ON {qs}.\"nodes\" USING GIN (tags) WHERE NOT deleted"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_nodes_body_gin\" \
                ON {qs}.\"nodes\" USING GIN (body jsonb_path_ops) WHERE NOT deleted"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_nodes_active_updated\" \
                ON {qs}.\"nodes\" (scope, updated_at DESC, id ASC) WHERE NOT deleted"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_nodes_owner_updated\" \
                ON {qs}.\"nodes\" (scope, owner, deleted, updated_at DESC, id ASC)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"node_tag_index\" (\
                scope TEXT NOT NULL, \
                tag TEXT NOT NULL, \
                node_id TEXT NOT NULL, \
                source TEXT NOT NULL DEFAULT '', \
                created_at BIGINT NOT NULL DEFAULT 0, \
                PRIMARY KEY (scope, tag, node_id)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_node_tag_index_node\" \
                ON {qs}.\"node_tag_index\" (scope, node_id, tag)"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_node_tag_index_feed\" \
                ON {qs}.\"node_tag_index\" (scope, tag, created_at DESC, node_id DESC)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"edges\" (\
                scope TEXT NOT NULL, \
                src TEXT NOT NULL, \
                dst TEXT NOT NULL, \
                kind TEXT NOT NULL DEFAULT '', \
                created_at BIGINT NOT NULL, \
                PRIMARY KEY (scope, src, dst, kind)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_edges_dst\" \
                ON {qs}.\"edges\" (scope, dst, kind, src)"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_edges_kind_typed\" \
                ON {qs}.\"edges\" (scope, kind, src, dst) WHERE kind <> ''"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_edges_incoming_chrono\" \
                ON {qs}.\"edges\" (scope, dst, created_at ASC, src ASC)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"events\" (\
                scope TEXT NOT NULL, \
                seq BIGINT NOT NULL CHECK (seq >= 1), \
                kind TEXT NOT NULL, \
                actor TEXT NOT NULL, \
                target TEXT NOT NULL, \
                payload JSONB NOT NULL, \
                created_at BIGINT NOT NULL, \
                client_op_id TEXT, \
                PRIMARY KEY (scope, seq)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_events_client_op_id\" \
                ON {qs}.\"events\" (scope, client_op_id) WHERE client_op_id IS NOT NULL"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_events_payload_gin\" \
                ON {qs}.\"events\" USING GIN (payload jsonb_path_ops)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"blobs\" (\
                scope TEXT NOT NULL, \
                path TEXT NOT NULL, \
                sha256 TEXT NOT NULL, \
                data BYTEA NOT NULL, \
                size_bytes BIGINT NOT NULL CHECK (size_bytes >= 0), \
                created_at BIGINT NOT NULL, \
                updated_at BIGINT NOT NULL, \
                PRIMARY KEY (scope, path)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_blobs_sha256\" \
                ON {qs}.\"blobs\" (scope, sha256)"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"store_tables\" (\
                scope TEXT NOT NULL, \
                name TEXT NOT NULL, \
                spec_json JSONB NOT NULL, \
                version BIGINT NOT NULL DEFAULT 1 CHECK (version >= 1), \
                updated_at BIGINT NOT NULL, \
                PRIMARY KEY (scope, name)\
            )"
        ),
        format!(
            "CREATE TABLE IF NOT EXISTS {qs}.\"op_dedupe\" (\
                scope TEXT NOT NULL, \
                caller TEXT NOT NULL, \
                client_op_id TEXT NOT NULL, \
                request_hash TEXT NOT NULL, \
                status TEXT NOT NULL CHECK (status IN ('pending', 'committed', 'rejected', 'unknown')), \
                seq BIGINT, \
                outcome_json JSONB, \
                error TEXT, \
                boot_id TEXT NOT NULL DEFAULT '', \
                created_at BIGINT NOT NULL, \
                updated_at BIGINT NOT NULL, \
                PRIMARY KEY (scope, caller, client_op_id)\
            )"
        ),
        format!(
            "CREATE INDEX IF NOT EXISTS \"idx_op_dedupe_created_at\" \
                ON {qs}.\"op_dedupe\" (scope, created_at ASC, caller ASC, client_op_id ASC)"
        ),
    ]);
    Ok(vec![Migration {
        version: POSTGRES_SCHEMA_VERSION,
        name: "0001_core_store_schema",
        statements: v1,
    }])
}

/// Flattens all DDL statements across [`build_migrations`] for inspection or offline migration.
pub fn migration_statements(pg_schema: &str) -> Result<Vec<String>, String> {
    let migrations = build_migrations(pg_schema)?;
    Ok(migrations.into_iter().flat_map(|m| m.statements).collect())
}

/// Runs all core DDL migrations and seeds per-scope `store_meta` rows atomically and idempotently.
pub async fn run_migrations(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    now_ms: i64,
) -> Result<u64, String> {
    let pg_schema = validate_pg_schema(pg_schema)?;
    let scope = validate_scope(scope)?;
    let migrations = build_migrations(pg_schema)?;
    let migrations_tbl = qualify_table(pg_schema, "store_migrations")?;
    let lock_key = advisory_lock_key(&["migrate", pg_schema]);

    let mut tx = driver
        .begin_tx(PgIsolation::ReadCommitted)
        .await
        .map_err(|e| format!("postgres migration begin_tx: {e}"))?;
    tx.query(
        "SELECT pg_advisory_xact_lock($1)",
        &[PgValue::int64(lock_key)],
    )
    .await
    .map_err(|e| format!("postgres migration advisory lock: {e}"))?;

    for m in &migrations {
        for stmt in &m.statements {
            tx.batch_execute(stmt).await.map_err(|e| {
                format!("postgres migration v{} ({}) failed: {e}", m.version, m.name)
            })?;
        }
        let ver_i64 = i64::try_from(m.version)
            .map_err(|_| format!("migration version {} overflows i64", m.version))?;
        let rec_sql = format!(
            "INSERT INTO {migrations_tbl} (version, name, applied_at) \
             VALUES ($1, $2, $3) ON CONFLICT (version) DO NOTHING"
        );
        tx.execute(
            &rec_sql,
            &[
                PgValue::int64(ver_i64),
                PgValue::text(m.name),
                PgValue::int64(now_ms),
            ],
        )
        .await
        .map_err(|e| format!("postgres record migration v{}: {e}", m.version))?;
    }

    let head_seq = seed_scope_meta_tx(tx.as_mut(), pg_schema, &scope)
        .await
        .map_err(|e| format!("postgres seed store_meta for scope '{scope}': {e}"))?;

    tx.commit()
        .await
        .map_err(|e| format!("postgres migration commit: {e}"))?;
    Ok(head_seq)
}

/// Idempotently seeds `store_meta` defaults for `scope` and returns its current `head_seq`.
pub async fn seed_scope_meta_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, PgError> {
    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(PgError::Query)?;
    let store_uid = generate_store_uid().map_err(PgError::Query)?;
    let schema_ver = POSTGRES_SCHEMA_VERSION.to_string();
    let defaults = [
        ("store_uid", store_uid.as_str()),
        ("schema_version", schema_ver.as_str()),
        ("head_seq", "0"),
        ("after_cursor", "0"),
        ("events_floor_seq", "0"),
    ];
    let ins_sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (scope, key) DO NOTHING"
    );
    for (k, v) in defaults {
        tx.execute(
            &ins_sql,
            &[PgValue::text(scope), PgValue::text(k), PgValue::text(v)],
        )
        .await?;
    }
    let sel_sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = 'head_seq'");
    let rows = tx.query(&sel_sql, &[PgValue::text(scope)]).await?;
    match rows.first() {
        Some(r) => {
            let s = r.get_text(0).map_err(PgError::Query)?;
            s.parse::<u64>()
                .map_err(|_| PgError::Query(format!("corrupt store_meta.head_seq '{s}'")))
        }
        None => Ok(0),
    }
}
