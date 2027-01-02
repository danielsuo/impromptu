//! Versioned, idempotent, advisory-locked PostgreSQL DDL migrations and identifier helpers.

use crate::config::validate_scope;
use crate::driver::{PgDriver, PgError, PgIsolation, PgTx, PgValue};
use crate::local_io::generate_store_uid;
use impromptu_core::state::{
    is_builtin_store_table, redact_uri_passwords_in_text, validate_sql_ident,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

/// Current core PostgreSQL store DDL version recorded in `store_migrations` and `store_meta`.
pub const POSTGRES_SCHEMA_VERSION: u64 = 1;

/// Default minimum binary `schema_version` able to read/write this PostgreSQL schema (`INV-CLOUD-12`).
pub const DEFAULT_MIN_READER_SCHEMA_VERSION: u64 = 1;

/// `store_meta` key storing the `N <-> N+1` minimum compatible reader schema version (`specs/cloud.md` §5.5).
pub const META_MIN_READER_SCHEMA_VERSION: &str = "min_reader_schema_version";

/// Structured error code emitted when `store_meta.min_reader_schema_version > binary_schema_version`.
pub const E_SCHEMA_TOO_NEW: &str = "E_SCHEMA_TOO_NEW";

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
    /// Minimum binary `schema_version` required to read/write after applying this migration.
    /// Additive `N -> N+1` migrations keep this `<= N` (`INV-CLOUD-12`).
    pub min_reader_schema_version: u64,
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
    is_builtin_store_table(name)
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
    let v2 = vec![format!(
        "ALTER TABLE {qs}.\"op_dedupe\" ADD COLUMN IF NOT EXISTS lease_expires_at_ms BIGINT"
    )];
    Ok(vec![
        Migration {
            version: POSTGRES_SCHEMA_VERSION,
            name: "0001_core_store_schema",
            min_reader_schema_version: DEFAULT_MIN_READER_SCHEMA_VERSION,
            statements: v1,
        },
        Migration {
            version: 2,
            name: "0002_op_dedupe_lease_expires_at_ms",
            min_reader_schema_version: DEFAULT_MIN_READER_SCHEMA_VERSION,
            statements: v2,
        },
    ])
}

/// Flattens all DDL statements across [`build_migrations`] for inspection or offline migration.
pub fn migration_statements(pg_schema: &str) -> Result<Vec<String>, String> {
    let migrations = build_migrations(pg_schema)?;
    Ok(migrations.into_iter().flat_map(|m| m.statements).collect())
}

/// Strips single-quoted literal contents (to `''`), rejects SQL comments and embedded
/// multi-statement semicolons, and collapses unquoted whitespace to single ASCII spaces
/// in uppercase so DDL structure can be inspected deterministically.
fn normalize_ddl_for_audit(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim().trim_end_matches(';').trim();
    if trimmed.is_empty() {
        return Err("empty DDL migration statement".into());
    }
    let bytes = trimmed.as_bytes();
    let mut out = String::with_capacity(trimmed.len());
    let mut i = 0;
    let mut pending_space = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'$' {
            return Err(
                "dollar-quoting is disallowed in additive DDL migration statements".into(),
            );
        }
        if b == b'\'' {
            let is_escape_str = i > 0
                && matches!(bytes[i - 1], b'E' | b'e')
                && (i == 1 || !(bytes[i - 2].is_ascii_alphanumeric() || bytes[i - 2] == b'_'));
            if pending_space && !out.is_empty() {
                out.push(' ');
                pending_space = false;
            }
            out.push_str("''");
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if is_escape_str && bytes[i] == b'\\' {
                    if i + 1 >= bytes.len() {
                        break;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err("unterminated string literal in DDL migration statement".into());
            }
            continue;
        }
        if b == b'"' {
            if pending_space && !out.is_empty() {
                out.push(' ');
                pending_space = false;
            }
            out.push('"');
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'"' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                        out.push_str("\"\"");
                        i += 2;
                        continue;
                    }
                    out.push('"');
                    i += 1;
                    closed = true;
                    break;
                }
                out.push((bytes[i] as char).to_ascii_uppercase());
                i += 1;
            }
            if !closed {
                return Err("unterminated quoted identifier in DDL migration statement".into());
            }
            continue;
        }
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            return Err("SQL comments are disallowed in additive DDL migration statements".into());
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            return Err("SQL comments are disallowed in additive DDL migration statements".into());
        }
        if b == b';' {
            return Err(
                "multi-statement SQL is disallowed in a single additive DDL migration entry".into(),
            );
        }
        if b.is_ascii_whitespace() {
            pending_space = true;
            i += 1;
            continue;
        }
        if pending_space && !out.is_empty() {
            out.push(' ');
            pending_space = false;
        }
        out.push((b as char).to_ascii_uppercase());
        i += 1;
    }
    Ok(out)
}

fn has_top_level_comma(norm: &str) -> bool {
    let mut depth = 0usize;
    let mut in_dq = false;
    for b in norm.bytes() {
        match b {
            b'"' => in_dq = !in_dq,
            b'(' if !in_dq => depth += 1,
            b')' if !in_dq => depth = depth.saturating_sub(1),
            b',' if !in_dq && depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn contains_sql_keyword(norm: &str, kw: &str) -> bool {
    let padded = format!(" {norm} ");
    let mut start = 0;
    while let Some(rel) = padded[start..].find(kw) {
        let idx = start + rel;
        let end = idx + kw.len();
        let before = padded.as_bytes()[idx - 1];
        let after = padded.as_bytes()[end];
        let is_word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'"';
        if !is_word(before) && !is_word(after) {
            return true;
        }
        start = idx + 1;
    }
    false
}

const VOLATILE_DEFAULT_TOKENS: &[&str] = &[
    "NOW(",
    "CLOCK_TIMESTAMP(",
    "STATEMENT_TIMESTAMP(",
    "TRANSACTION_TIMESTAMP(",
    "TIMEOFDAY(",
    "RANDOM(",
    "GEN_RANDOM_UUID(",
    "UUID_GENERATE_",
    "NEXTVAL(",
    "CURRENT_TIMESTAMP",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "LOCALTIMESTAMP",
    "LOCALTIME",
];

/// Validates that a single DDL statement obeys the strictly additive, expand-only
/// `N <-> N+1` PostgreSQL migration contract (`specs/cloud.md` §5.5, `INV-CLOUD-12`).
pub fn validate_expand_only_statement(sql: &str) -> Result<(), String> {
    let norm = normalize_ddl_for_audit(sql)?;
    if norm.starts_with("CREATE SCHEMA IF NOT EXISTS ")
        || norm.starts_with("CREATE TABLE IF NOT EXISTS ")
        || norm.starts_with("CREATE INDEX IF NOT EXISTS ")
        || norm.starts_with("CREATE INDEX CONCURRENTLY IF NOT EXISTS ")
    {
        return Ok(());
    }
    if let Some(rest) = norm.strip_prefix("ALTER TABLE ") {
        let rest = rest.strip_prefix("IF EXISTS ").unwrap_or(rest);
        let Some((_table, action)) = rest.split_once(' ') else {
            return Err(format!("non-additive ALTER TABLE statement rejected: {sql}"));
        };
        let action = action.trim();
        if has_top_level_comma(action) {
            return Err(format!(
                "non-additive multi-action ALTER TABLE statement rejected: {sql}"
            ));
        }
        let Some(col_def) = action.strip_prefix("ADD COLUMN IF NOT EXISTS ") else {
            return Err(format!(
                "non-additive ALTER TABLE rejected (only ADD COLUMN IF NOT EXISTS is permitted): {sql}"
            ));
        };
        let Some((_col_name, col_spec)) = col_def.trim().split_once(' ') else {
            return Err(format!("incomplete ADD COLUMN IF NOT EXISTS statement: {sql}"));
        };
        for forbidden in ["PRIMARY KEY", "UNIQUE", "CHECK", "REFERENCES", "EXCLUDE"] {
            if contains_sql_keyword(col_spec, forbidden) {
                return Err(format!(
                    "non-additive ADD COLUMN rejected (tightening constraint {forbidden}): {sql}"
                ));
            }
        }
        if contains_sql_keyword(col_spec, "NOT NULL") && !contains_sql_keyword(col_spec, "DEFAULT")
        {
            return Err(format!(
                "non-additive ADD COLUMN rejected (NOT NULL requires a constant DEFAULT): {sql}"
            ));
        }
        let def_start = col_spec
            .match_indices("DEFAULT")
            .find_map(|(idx, _)| {
                let prev_ok = idx == 0
                    || !matches!(col_spec.as_bytes()[idx - 1], b'A'..=b'Z' | b'0'..=b'9' | b'_');
                let end = idx + "DEFAULT".len();
                let next_ok = end < col_spec.len()
                    && !matches!(col_spec.as_bytes()[end], b'A'..=b'Z' | b'0'..=b'9' | b'_');
                (prev_ok && next_ok).then_some(end)
            });
        if let Some(def_idx) = def_start {
            let def_expr = col_spec[def_idx..].replace(' ', "");
            for tok in VOLATILE_DEFAULT_TOKENS {
                if def_expr.contains(tok) {
                    return Err(format!(
                        "non-additive ADD COLUMN rejected (volatile DEFAULT '{tok}'): {sql}"
                    ));
                }
            }
        }
        return Ok(());
    }
    if let Some(rest) = norm.strip_prefix("INSERT INTO ") {
        let target = rest.split_whitespace().next().unwrap_or("");
        let is_store_meta = target == "STORE_META"
            || target == "\"STORE_META\""
            || target.ends_with(".\"STORE_META\"")
            || target.ends_with(".STORE_META");
        if is_store_meta && norm.contains(" ON CONFLICT ") && norm.ends_with(" DO NOTHING") {
            return Ok(());
        }
    }
    Err(format!(
        "non-additive PostgreSQL migration statement rejected (INV-CLOUD-12): {sql}"
    ))
}

/// Validates that `migration` is expand-only and keeps `min_reader_schema_version <= max_reader_schema_version`.
pub fn validate_additive_migration(
    migration: &Migration,
    max_reader_schema_version: u64,
) -> Result<(), String> {
    if migration.version == 0 {
        return Err(format!("migration '{}' version must be >= 1", migration.name));
    }
    if migration.min_reader_schema_version == 0 {
        return Err(format!(
            "migration v{} ({}) min_reader_schema_version must be >= 1",
            migration.version, migration.name
        ));
    }
    if migration.min_reader_schema_version > max_reader_schema_version {
        return Err(format!(
            "{E_SCHEMA_TOO_NEW}: migration v{} ({}) declares min_reader_schema_version {} > allowed reader floor {max_reader_schema_version}",
            migration.version, migration.name, migration.min_reader_schema_version
        ));
    }
    for stmt in &migration.statements {
        validate_expand_only_statement(stmt).map_err(|e| {
            format!("migration v{} ({}): {e}", migration.version, migration.name)
        })?;
    }
    Ok(())
}

/// Parses and enforces `store_meta['min_reader_schema_version'] <= binary_schema_version`
/// (defaulting absent pre-C5 rows to [`DEFAULT_MIN_READER_SCHEMA_VERSION`]).
pub fn check_min_reader_schema_version(
    raw: Option<&str>,
    binary_schema_version: u64,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, String> {
    let min_reader = match raw {
        None => DEFAULT_MIN_READER_SCHEMA_VERSION,
        Some(s) => {
            let parsed = s.parse::<u64>().map_err(|_| {
                redact_uri_passwords_in_text(&format!(
                    "corrupt store_meta.{META_MIN_READER_SCHEMA_VERSION} '{s}'"
                ))
            })?;
            if parsed == 0 {
                return Err(redact_uri_passwords_in_text(&format!(
                    "corrupt store_meta.{META_MIN_READER_SCHEMA_VERSION} '{s}' (must be >= 1)"
                )));
            }
            parsed
        }
    };
    if min_reader > binary_schema_version {
        return Err(redact_uri_passwords_in_text(&format!(
            "{E_SCHEMA_TOO_NEW}: scope '{scope}' in schema '{pg_schema}' requires {META_MIN_READER_SCHEMA_VERSION} {min_reader} (> binary schema_version {binary_schema_version})"
        )));
    }
    Ok(min_reader)
}

fn is_missing_schema_or_table(pg_schema: &str, err: &PgError) -> bool {
    matches!(err, PgError::UndefinedTable(_))
        || matches!(err, PgError::Query(msg) if msg.contains(&format!("schema \"{pg_schema}\" does not exist")))
}

/// Reads the persisted `store_meta['min_reader_schema_version']` for `(pg_schema, scope)` via
/// a single autocommit `SELECT`, returning `Ok(None)` when the schema, table, or key is absent.
pub async fn read_min_reader_schema_version(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
) -> Result<Option<u64>, String> {
    let pg_schema = validate_pg_schema(pg_schema)?;
    let scope = validate_scope(scope)?;
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sql =
        format!("SELECT key, value FROM {meta_tbl} WHERE scope = $1 AND key = ANY($2::TEXT[])");
    let rows = match driver
        .query(
            &sql,
            &[
                PgValue::text(&scope),
                PgValue::text_array(vec![META_MIN_READER_SCHEMA_VERSION.to_string()]),
            ],
        )
        .await
    {
        Ok(rows) => rows,
        Err(e) if is_missing_schema_or_table(pg_schema, &e) => return Ok(None),
        Err(e) => {
            return Err(redact_uri_passwords_in_text(&format!(
                "postgres read store_meta.{META_MIN_READER_SCHEMA_VERSION} in schema '{pg_schema}': {e}"
            )));
        }
    };
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let raw = row.get_text(1).map_err(|e| {
        redact_uri_passwords_in_text(&format!(
            "corrupt store_meta.{META_MIN_READER_SCHEMA_VERSION} in schema '{pg_schema}': {e}"
        ))
    })?;
    check_min_reader_schema_version(Some(&raw), u64::MAX, pg_schema, &scope).map(Some)
}

/// Reads all applied migration versions from `store_migrations` (empty set if uninitialized).
pub async fn read_applied_migration_versions(
    driver: &dyn PgDriver,
    pg_schema: &str,
) -> Result<BTreeSet<u64>, String> {
    let pg_schema = validate_pg_schema(pg_schema)?;
    let migrations_tbl = qualify_table(pg_schema, "store_migrations")?;
    let sql = format!("SELECT version FROM {migrations_tbl} ORDER BY version ASC");
    let rows = match driver.query(&sql, &[]).await {
        Ok(rows) => rows,
        Err(e) if is_missing_schema_or_table(pg_schema, &e) => return Ok(BTreeSet::new()),
        Err(e) => {
            return Err(redact_uri_passwords_in_text(&format!(
                "postgres read store_migrations in schema '{pg_schema}': {e}"
            )));
        }
    };
    let mut out = BTreeSet::new();
    for row in rows {
        let ver = row.get_u64(0).map_err(|e| {
            redact_uri_passwords_in_text(&format!(
                "corrupt store_migrations.version in schema '{pg_schema}': {e}"
            ))
        })?;
        out.insert(ver);
    }
    Ok(out)
}

/// Returns `true` when `migrations` contains at least one version not yet recorded in
/// `store_migrations` (i.e. a DDL version bump requiring a pre-migrate backup under `INV-CLOUD-12`).
pub async fn has_pending_migrations(
    driver: &dyn PgDriver,
    pg_schema: &str,
    migrations: &[Migration],
) -> Result<bool, String> {
    let applied = read_applied_migration_versions(driver, pg_schema).await?;
    Ok(migrations.iter().any(|m| !applied.contains(&m.version)))
}

/// Runs all core DDL migrations and seeds per-scope `store_meta` rows atomically and idempotently,
/// failing closed with [`E_SCHEMA_TOO_NEW`] when `store_meta.min_reader_schema_version` exceeds
/// [`POSTGRES_SCHEMA_VERSION`].
pub async fn run_migrations(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    now_ms: i64,
) -> Result<u64, String> {
    let migrations = build_migrations(pg_schema)?;
    apply_additive_migrations(
        driver,
        pg_schema,
        scope,
        &migrations,
        POSTGRES_SCHEMA_VERSION,
        now_ms,
    )
    .await
}

/// Validates and applies an ordered slice of strictly additive migrations under
/// `pg_advisory_xact_lock`, enforcing `min_reader_schema_version <= binary_schema_version`
/// both before opening the DDL transaction and again under the lock before commit.
pub async fn apply_additive_migrations(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
    migrations: &[Migration],
    binary_schema_version: u64,
    now_ms: i64,
) -> Result<u64, String> {
    let pg_schema = validate_pg_schema(pg_schema)?;
    let scope = validate_scope(scope)?;
    let mut target_min_reader = DEFAULT_MIN_READER_SCHEMA_VERSION;
    for m in migrations {
        validate_additive_migration(m, binary_schema_version)?;
        for stmt in &m.statements {
            if normalize_ddl_for_audit(stmt)?.starts_with("CREATE INDEX CONCURRENTLY ") {
                return Err(format!(
                    "migration v{} ({}): CREATE INDEX CONCURRENTLY cannot execute inside a transactional migration",
                    m.version, m.name
                ));
            }
        }
        target_min_reader = target_min_reader.max(m.min_reader_schema_version);
    }

    // Fail closed before touching DDL when an existing scope already requires a newer binary.
    if let Some(existing_floor) = read_min_reader_schema_version(driver, pg_schema, &scope).await? {
        let raw = existing_floor.to_string();
        check_min_reader_schema_version(Some(&raw), binary_schema_version, pg_schema, &scope)?;
    }

    let migrations_tbl = qualify_table(pg_schema, "store_migrations")?;
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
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

    for m in migrations {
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

    let existing_uid_sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let existing_uid_rows = tx
        .query(
            &existing_uid_sql,
            &[PgValue::text(&scope), PgValue::text(META_STORE_UID)],
        )
        .await
        .map_err(|e| format!("postgres read store_meta.{META_STORE_UID} for scope '{scope}': {e}"))?;
    let had_existing_uid = match existing_uid_rows.first() {
        Some(r) => !r
            .get_text(0)
            .map_err(|e| format!("corrupt store_meta.{META_STORE_UID}: {e}"))?
            .trim()
            .is_empty(),
        None => false,
    };

    let head_seq = seed_scope_meta_tx(tx.as_mut(), pg_schema, &scope)
        .await
        .map_err(|e| format!("postgres seed store_meta for scope '{scope}': {e}"))?;

    // Re-check under the advisory lock before commit to close any concurrent N+2 TOCTOU window.
    let floor_sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let floor_rows = tx
        .query(
            &floor_sql,
            &[
                PgValue::text(&scope),
                PgValue::text(META_MIN_READER_SCHEMA_VERSION),
            ],
        )
        .await
        .map_err(|e| {
            format!("postgres read store_meta.{META_MIN_READER_SCHEMA_VERSION} for scope '{scope}': {e}")
        })?;
    let floor_raw = match floor_rows.first() {
        Some(r) => Some(r.get_text(0).map_err(|e| {
            format!("corrupt store_meta.{META_MIN_READER_SCHEMA_VERSION}: {e}")
        })?),
        None => None,
    };
    let stored_floor = match check_min_reader_schema_version(
        floor_raw.as_deref(),
        binary_schema_version,
        pg_schema,
        &scope,
    ) {
        Ok(v) => v,
        Err(err) => {
            let _ = tx.rollback().await;
            return Err(err);
        }
    };
    if target_min_reader > stored_floor {
        let upsert_sql = format!(
            "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
             ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
        );
        let next_str = target_min_reader.to_string();
        tx.execute(
            &upsert_sql,
            &[
                PgValue::text(&scope),
                PgValue::text(META_MIN_READER_SCHEMA_VERSION),
                PgValue::text(&next_str),
            ],
        )
        .await
        .map_err(|e| {
            format!(
                "postgres update store_meta.{META_MIN_READER_SCHEMA_VERSION} for scope '{scope}': {e}"
            )
        })?;
    }

    if let Err(err) =
        migrate_tenancy_v1_tx(tx.as_mut(), pg_schema, &scope, had_existing_uid, now_ms).await
    {
        let _ = tx.rollback().await;
        return Err(err);
    }
    if let Err(err) =
        migrate_store_wide_state_v1_tx(tx.as_mut(), pg_schema, &scope, had_existing_uid, now_ms)
            .await
    {
        let _ = tx.rollback().await;
        return Err(err);
    }

    tx.commit()
        .await
        .map_err(|e| format!("postgres migration commit: {e}"))?;
    Ok(head_seq)
}

async fn upsert_migrated_node_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    node: &impromptu_core::state::Node,
    now_ms: i64,
) -> Result<(), String> {
    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let sql = format!(
        "INSERT INTO {nodes_tbl} (scope, id, tags, owner, body, version, updated_at, deleted) \
         VALUES ($1, $2, $3, $4, $5, 1, $6, FALSE) \
         ON CONFLICT (scope, id) DO UPDATE SET \
           tags = EXCLUDED.tags, \
           owner = EXCLUDED.owner, \
           body = EXCLUDED.body, \
           version = {nodes_tbl}.version + 1, \
           updated_at = EXCLUDED.updated_at, \
           deleted = FALSE \
         RETURNING version"
    );
    tx.query(
        &sql,
        &[
            PgValue::text(scope),
            PgValue::text(&node.id),
            PgValue::text_array(node.tags.clone()),
            PgValue::text(&node.owner),
            PgValue::jsonb(node.body.clone()),
            PgValue::int64(now_ms),
        ],
    )
    .await
    .map_err(|e| format!("postgres tenancy migration update node '{}': {e}", node.id))?;
    Ok(())
}

async fn strip_legacy_tenancy_nodes_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    now_ms: i64,
) -> Result<(bool, Option<String>), String> {
    use crate::backend::queries::read_single_tx;
    use crate::driver::ReadTxFailure;
    use impromptu_core::state::{
        has_legacy_shared_store_meta, normalize_policy_rbac_body,
        resolve_solo_seed_owner_from_rbac, strip_legacy_store_meta_tenancy, StoreRead,
        StoreReadResult, POLICY_RBAC, STORE_META_NODE_ID,
    };
    let fmt_read = |e: ReadTxFailure| match e {
        ReadTxFailure::Retryable(pe) => pe.to_string(),
        ReadTxFailure::Fatal(s) => s,
    };
    let mut was_shared = false;
    let meta_node = match read_single_tx(
        tx,
        pg_schema,
        scope,
        StoreRead::Node { id: STORE_META_NODE_ID.to_string() },
    )
    .await
    .map_err(fmt_read)?
    {
        StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
        other => return Err(format!("unexpected {STORE_META_NODE_ID} read result: {other:?}")),
    };
    if let Some(mut node) = meta_node {
        was_shared = has_legacy_shared_store_meta(&node.body, &node.tags);
        if strip_legacy_store_meta_tenancy(&mut node.body, &mut node.tags) {
            upsert_migrated_node_tx(tx, pg_schema, scope, &node, now_ms).await?;
        }
        // Always prune stray `node_tag_index` entries on `store:meta` (matching SQLite).
        let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
        if node.tags.is_empty() {
            let del = format!("DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2");
            tx.execute(&del, &[PgValue::text(scope), PgValue::text(&node.id)])
                .await
                .map_err(|e| format!("postgres tenancy migration purge tags: {e}"))?;
        } else {
            let del = format!(
                "DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2 AND NOT (tag = ANY($3))"
            );
            tx.execute(
                &del,
                &[
                    PgValue::text(scope),
                    PgValue::text(&node.id),
                    PgValue::text_array(node.tags.clone()),
                ],
            )
            .await
            .map_err(|e| format!("postgres tenancy migration prune tags: {e}"))?;
        }
    }

    let rbac_node = match read_single_tx(
        tx,
        pg_schema,
        scope,
        StoreRead::Node { id: POLICY_RBAC.to_string() },
    )
    .await
    .map_err(fmt_read)?
    {
        StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
        other => return Err(format!("unexpected {POLICY_RBAC} read result: {other:?}")),
    };
    let seed_owner = if let Some(mut node) = rbac_node {
        let owner = resolve_solo_seed_owner_from_rbac(Some(&node.body));
        if normalize_policy_rbac_body(&mut node.body)? {
            upsert_migrated_node_tx(tx, pg_schema, scope, &node, now_ms).await?;
        }
        owner
    } else {
        resolve_solo_seed_owner_from_rbac(None)
    };
    Ok((was_shared, seed_owner))
}

/// One-shot, idempotent ADR 0001 Phase 1 tenancy migration executed inside the
/// advisory-locked `apply_additive_migrations` transaction (mirroring SQLite's
/// `migrate_tenancy_v1_tx`).
async fn migrate_tenancy_v1_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    had_existing_uid: bool,
    now_ms: i64,
) -> Result<(), String> {
    use crate::driver::{CommitTxFailure, ReadTxFailure};
    use crate::orm::{
        apply_table_put_tx, bump_table_revs_tx, ensure_table_tx, load_table_spec_tx, TableScope,
    };
    use crate::backend::queries::read_single_tx;
    use impromptu_core::state::{
        canonical_store_members_table_spec, SqlVal, StoreRead, StoreReadResult, TableQuery,
        STORE_MEMBERS_TABLE, TENANCY_MIGRATION_VERSION_KEY, TENANCY_MIGRATION_VERSION_V1,
    };

    let fmt_read = |e: ReadTxFailure| match e {
        ReadTxFailure::Retryable(pe) => pe.to_string(),
        ReadTxFailure::Fatal(s) => s,
    };
    let fmt_commit = |e: CommitTxFailure| match e {
        CommitTxFailure::Retryable(pe) => pe.to_string(),
        CommitTxFailure::Fatal(ce) => ce.to_string(),
    };

    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sel_sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let marker_rows = tx
        .query(
            &sel_sql,
            &[
                PgValue::text(scope),
                PgValue::text(TENANCY_MIGRATION_VERSION_KEY),
            ],
        )
        .await
        .map_err(|e| {
            format!(
                "postgres read store_meta.{TENANCY_MIGRATION_VERSION_KEY} for scope '{scope}': {e}"
            )
        })?;
    if let Some(row) = marker_rows.first() {
        let ver = row
            .get_text(0)
            .map_err(|e| format!("corrupt store_meta.{TENANCY_MIGRATION_VERSION_KEY}: {e}"))?;
        if ver.trim() == TENANCY_MIGRATION_VERSION_V1 {
            return Ok(());
        }
        return Err(format!(
            "unsupported store_meta.{TENANCY_MIGRATION_VERSION_KEY} '{ver}'"
        ));
    }

    let has_store_members = load_table_spec_tx(tx, pg_schema, scope, STORE_MEMBERS_TABLE)
        .await
        .map_err(|e| format!("postgres tenancy migration probe {STORE_MEMBERS_TABLE}: {e}"))?
        .is_some();
    let mut is_existing = had_existing_uid || has_store_members;
    if !is_existing {
        let nodes_tbl = qualify_table(pg_schema, "nodes")?;
        let edges_tbl = qualify_table(pg_schema, "edges")?;
        let events_tbl = qualify_table(pg_schema, "events")?;
        for sql in [
            format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1"),
            format!("SELECT COUNT(*) FROM {edges_tbl} WHERE scope = $1"),
            format!("SELECT COUNT(*), MIN(seq), MAX(seq) FROM {events_tbl} WHERE scope = $1"),
        ] {
            let rows = tx
                .query(&sql, &[PgValue::text(scope)])
                .await
                .map_err(|e| format!("postgres tenancy migration probe scope '{scope}': {e}"))?;
            let cnt = rows.first().map(|r| r.get_i64(0)).transpose()?.unwrap_or(0);
            if cnt > 0 {
                is_existing = true;
                break;
            }
        }
    }

    if is_existing {
        let (was_shared, seed_owner) =
            strip_legacy_tenancy_nodes_tx(tx, pg_schema, scope, now_ms).await?;

        let members_populated = if has_store_members {
            match read_single_tx(
                tx,
                pg_schema,
                scope,
                StoreRead::TableQuery {
                    table: STORE_MEMBERS_TABLE.to_string(),
                    query: TableQuery::new().limit(1),
                },
            )
            .await
            .map_err(fmt_read)?
            {
                StoreReadResult::TableRows(rows) => !rows.is_empty(),
                other => {
                    return Err(format!(
                        "unexpected {STORE_MEMBERS_TABLE} read result: {other:?}"
                    ));
                }
            }
        } else {
            false
        };

        if !members_populated && !was_shared {
            if let Some(owner) = seed_owner {
                let (spec, _) = ensure_table_tx(
                    tx,
                    pg_schema,
                    scope,
                    &canonical_store_members_table_spec(),
                    now_ms,
                )
                .await
                .map_err(fmt_read)?;
                let mut values = BTreeMap::new();
                values.insert("principal".into(), SqlVal::Text(owner.clone()));
                values.insert("external_iss".into(), SqlVal::Null);
                values.insert("external_sub".into(), SqlVal::Null);
                values.insert("role".into(), SqlVal::Text("owner".into()));
                values.insert("status".into(), SqlVal::Text("active".into()));
                values.insert("invited_by".into(), SqlVal::Null);
                values.insert("joined_at_ms".into(), SqlVal::Int(now_ms));
                values.insert("updated_at_ms".into(), SqlVal::Int(now_ms));
                apply_table_put_tx(
                    tx,
                    TableScope { pg_schema, scope },
                    &spec,
                    &SqlVal::Text(owner),
                    &values,
                    Some(0),
                    now_ms,
                )
                .await
                .map_err(fmt_commit)?;
                bump_table_revs_tx(tx, pg_schema, scope, &BTreeSet::from([STORE_MEMBERS_TABLE]))
                    .await
                    .map_err(|e| format!("postgres tenancy migration bump table_rev: {e}"))?;
            }
        }
    }

    let upsert_sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
    );
    tx.execute(
        &upsert_sql,
        &[
            PgValue::text(scope),
            PgValue::text(TENANCY_MIGRATION_VERSION_KEY),
            PgValue::text(TENANCY_MIGRATION_VERSION_V1),
        ],
    )
    .await
    .map_err(|e| {
        format!(
            "postgres record store_meta.{TENANCY_MIGRATION_VERSION_KEY} for scope '{scope}': {e}"
        )
    })?;
    Ok(())
}

/// One-shot, idempotent ADR 0001 §5.4 migration moving the six store-wide
/// `state:human:owner:*` operational keys (plus a final `store:meta`/`policy:rbac`
/// strip for Phase 1a stores), mirroring SQLite's `migrate_store_wide_state_v1_tx`.
async fn migrate_store_wide_state_v1_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    had_existing_uid: bool,
    now_ms: i64,
) -> Result<(), String> {
    use crate::backend::queries::read_single_tx;
    use crate::driver::ReadTxFailure;
    use impromptu_core::state::{
        merge_legacy_store_wide_state, LegacyStateKeyMerge, Node, StoreRead, StoreReadResult,
        LEGACY_STORE_WIDE_STATE_KEYS, STORE_PRINCIPAL, STORE_WIDE_STATE_MIGRATION_VERSION_KEY,
        STORE_WIDE_STATE_MIGRATION_VERSION_V1,
    };

    let fmt_read = |e: ReadTxFailure| match e {
        ReadTxFailure::Retryable(pe) => pe.to_string(),
        ReadTxFailure::Fatal(s) => s,
    };
    let meta_tbl = qualify_table(pg_schema, "store_meta")?;
    let sel_sql = format!("SELECT value FROM {meta_tbl} WHERE scope = $1 AND key = $2");
    let marker_rows = tx
        .query(
            &sel_sql,
            &[
                PgValue::text(scope),
                PgValue::text(STORE_WIDE_STATE_MIGRATION_VERSION_KEY),
            ],
        )
        .await
        .map_err(|e| {
            format!(
                "postgres read store_meta.{STORE_WIDE_STATE_MIGRATION_VERSION_KEY} for scope '{scope}': {e}"
            )
        })?;
    if let Some(row) = marker_rows.first() {
        let ver = row.get_text(0).map_err(|e| {
            format!("corrupt store_meta.{STORE_WIDE_STATE_MIGRATION_VERSION_KEY}: {e}")
        })?;
        if ver.trim() == STORE_WIDE_STATE_MIGRATION_VERSION_V1 {
            return Ok(());
        }
        return Err(format!(
            "unsupported store_meta.{STORE_WIDE_STATE_MIGRATION_VERSION_KEY} '{ver}'"
        ));
    }

    let nodes_tbl = qualify_table(pg_schema, "nodes")?;
    let has_nodes = if had_existing_uid {
        true
    } else {
        let sql = format!("SELECT COUNT(*) FROM {nodes_tbl} WHERE scope = $1");
        let rows = tx
            .query(&sql, &[PgValue::text(scope)])
            .await
            .map_err(|e| format!("postgres state migration probe scope '{scope}': {e}"))?;
        rows.first().map(|r| r.get_i64(0)).transpose()?.unwrap_or(0) > 0
    };
    if has_nodes {
        let _ = strip_legacy_tenancy_nodes_tx(tx, pg_schema, scope, now_ms).await?;
        let idx_tbl = qualify_table(pg_schema, "node_tag_index")?;
        let purge_tags_sql = format!("DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2");
        let ins_tag_sql = format!(
            "INSERT INTO {idx_tbl} (scope, tag, node_id, source, created_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT (scope, tag, node_id) DO NOTHING"
        );
        let del_node_sql = format!(
            "UPDATE {nodes_tbl} SET deleted = TRUE, version = version + 1, updated_at = $3 \
             WHERE scope = $1 AND id = $2 AND NOT deleted \
             RETURNING version, tags, owner, body"
        );
        for entry in LEGACY_STORE_WIDE_STATE_KEYS {
            let legacy = match read_single_tx(
                tx,
                pg_schema,
                scope,
                StoreRead::Node { id: entry.legacy_id.to_string() },
            )
            .await
            .map_err(fmt_read)?
            {
                StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
                other => return Err(format!("unexpected {} read result: {other:?}", entry.legacy_id)),
            };
            let Some(legacy) = legacy else { continue };
            let target = match read_single_tx(
                tx,
                pg_schema,
                scope,
                StoreRead::Node { id: entry.target_id.to_string() },
            )
            .await
            .map_err(fmt_read)?
            {
                StoreReadResult::Node(n) => n.filter(|n| !n.deleted),
                other => return Err(format!("unexpected {} read result: {other:?}", entry.target_id)),
            };
            if let Some(new_body) = merge_legacy_store_wide_state(
                entry.merge,
                &legacy.body,
                legacy.updated_at,
                target.as_ref().map(|t| (&t.body, t.updated_at)),
            )? {
                let target_ts = now_ms.max(legacy.updated_at);
                if let Some(mut existing) = target {
                    existing.body = new_body;
                    upsert_migrated_node_tx(tx, pg_schema, scope, &existing, target_ts).await?;
                } else {
                    let tags = if entry.merge == LegacyStateKeyMerge::NewerNonEmpty
                        && !legacy.tags.is_empty()
                    {
                        legacy.tags.clone()
                    } else {
                        vec![entry.target_tag.to_string()]
                    };
                    let node = Node {
                        id: entry.target_id.to_string(),
                        tags: tags.clone(),
                        owner: STORE_PRINCIPAL.to_string(),
                        body: new_body,
                        version: 1,
                        updated_at: target_ts,
                        deleted: false,
                    };
                    upsert_migrated_node_tx(tx, pg_schema, scope, &node, target_ts).await?;
                    tx.execute(
                        &purge_tags_sql,
                        &[PgValue::text(scope), PgValue::text(entry.target_id)],
                    )
                    .await
                    .map_err(|e| format!("postgres state migration purge target tags: {e}"))?;
                    for tag in &tags {
                        tx.execute(
                            &ins_tag_sql,
                            &[
                                PgValue::text(scope),
                                PgValue::text(tag),
                                PgValue::text(entry.target_id),
                                PgValue::text(STORE_PRINCIPAL),
                                PgValue::int64(target_ts),
                            ],
                        )
                        .await
                        .map_err(|e| format!("postgres state migration insert tag: {e}"))?;
                    }
                }
            }
            tx.query(
                &del_node_sql,
                &[
                    PgValue::text(scope),
                    PgValue::text(entry.legacy_id),
                    PgValue::int64(now_ms),
                ],
            )
            .await
            .map_err(|e| format!("postgres state migration delete '{}': {e}", entry.legacy_id))?;
            tx.execute(
                &purge_tags_sql,
                &[PgValue::text(scope), PgValue::text(entry.legacy_id)],
            )
            .await
            .map_err(|e| format!("postgres state migration purge legacy tags: {e}"))?;
        }
    }

    let upsert_sql = format!(
        "INSERT INTO {meta_tbl} (scope, key, value) VALUES ($1, $2, $3) \
         ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
    );
    tx.execute(
        &upsert_sql,
        &[
            PgValue::text(scope),
            PgValue::text(STORE_WIDE_STATE_MIGRATION_VERSION_KEY),
            PgValue::text(STORE_WIDE_STATE_MIGRATION_VERSION_V1),
        ],
    )
    .await
    .map_err(|e| {
        format!(
            "postgres record store_meta.{STORE_WIDE_STATE_MIGRATION_VERSION_KEY} for scope '{scope}': {e}"
        )
    })?;
    Ok(())
}

const META_STORE_UID: &str = "store_uid";
const META_SCHEMA_VERSION: &str = "schema_version";
const META_HEAD_SEQ: &str = "head_seq";
const META_AFTER_CURSOR: &str = "after_cursor";
const META_EVENTS_FLOOR_SEQ: &str = "events_floor_seq";

const REQUIRED_SCOPE_META_KEYS: [&str; 5] = [
    META_STORE_UID,
    META_SCHEMA_VERSION,
    META_HEAD_SEQ,
    META_AFTER_CURSOR,
    META_EVENTS_FLOOR_SEQ,
];

/// Schema initialization mode selected when opening a [`crate::PostgresBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SchemaBootstrap {
    /// Run advisory-locked idempotent DDL migrations and seed per-scope `store_meta`.
    Migrate,
    /// Verify required migrations and seeded per-scope `store_meta` with read-only `SELECT`s.
    VerifyReadOnly,
}

/// Typed open error separating uninitialized/unmigrated/invalid targets (`InvalidParams`) from
/// transport, runtime, corruption, or driver failures (`InternalError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SchemaOpenError {
    InvalidTarget(String),
    Backend(String),
}

impl SchemaOpenError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::InvalidTarget(msg) | Self::Backend(msg) => msg,
        }
    }
}

/// Verifies that every migration in [`build_migrations`] is recorded in `store_migrations` and
/// that `scope` has all required `store_meta` keys seeded, returning its current `head_seq`.
///
/// Issues strictly two bounded autocommit `SELECT` queries with zero DDL, zero writes, zero
/// explicit transactions, and zero advisory locks.
pub(crate) async fn verify_schema_read_only(
    driver: &dyn PgDriver,
    pg_schema: &str,
    scope: &str,
) -> Result<u64, SchemaOpenError> {
    let pg_schema = validate_pg_schema(pg_schema).map_err(SchemaOpenError::InvalidTarget)?;
    let scope = validate_scope(scope).map_err(SchemaOpenError::InvalidTarget)?;
    let migrations = build_migrations(pg_schema).map_err(SchemaOpenError::InvalidTarget)?;
    let migrations_tbl =
        qualify_table(pg_schema, "store_migrations").map_err(SchemaOpenError::InvalidTarget)?;
    let meta_tbl =
        qualify_table(pg_schema, "store_meta").map_err(SchemaOpenError::InvalidTarget)?;

    let mut ver_params = Vec::with_capacity(migrations.len());
    let mut placeholders = Vec::with_capacity(migrations.len());
    for (idx, m) in migrations.iter().enumerate() {
        let ver_i64 = i64::try_from(m.version).map_err(|_| {
            SchemaOpenError::Backend(format!("migration version {} overflows i64", m.version))
        })?;
        ver_params.push(PgValue::int64(ver_i64));
        placeholders.push(format!("${}", idx + 1));
    }
    let mig_sql = format!(
        "SELECT version FROM {migrations_tbl} WHERE version IN ({}) ORDER BY version ASC",
        placeholders.join(", ")
    );
    let mig_rows = driver
        .query(&mig_sql, &ver_params)
        .await
        .map_err(|e| map_read_only_query_err(pg_schema, "store_migrations", e))?;

    let mut applied = BTreeSet::new();
    for row in mig_rows {
        let ver = row.get_u64(0).map_err(|e| {
            SchemaOpenError::Backend(redact_uri_passwords_in_text(&format!(
                "postgres read_only store/open: corrupt store_migrations.version in schema '{pg_schema}': {e}"
            )))
        })?;
        applied.insert(ver);
    }
    let missing_migrations: Vec<String> = migrations
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .map(|m| format!("v{} ({})", m.version, m.name))
        .collect();
    if !missing_migrations.is_empty() {
        return Err(SchemaOpenError::InvalidTarget(format!(
            "postgres read_only store/open failed: schema '{pg_schema}' is missing required migration(s): {}",
            missing_migrations.join(", ")
        )));
    }

    let meta_sql =
        format!("SELECT key, value FROM {meta_tbl} WHERE scope = $1 AND key = ANY($2::TEXT[])");
    let meta_keys = REQUIRED_SCOPE_META_KEYS
        .iter()
        .copied()
        .chain(std::iter::once(META_MIN_READER_SCHEMA_VERSION))
        .map(str::to_string)
        .collect();
    let meta_rows = driver
        .query(
            &meta_sql,
            &[PgValue::text(&scope), PgValue::text_array(meta_keys)],
        )
        .await
        .map_err(|e| map_read_only_query_err(pg_schema, "store_meta", e))?;

    let mut meta = BTreeMap::new();
    for row in meta_rows {
        let key = row.get_text(0).map_err(|e| {
            SchemaOpenError::Backend(redact_uri_passwords_in_text(&format!(
                "postgres read_only store/open: corrupt store_meta.key in schema '{pg_schema}': {e}"
            )))
        })?;
        let val = row.get_text(1).map_err(|e| {
            SchemaOpenError::Backend(redact_uri_passwords_in_text(&format!(
                "postgres read_only store/open: corrupt store_meta.{key} in schema '{pg_schema}': {e}"
            )))
        })?;
        meta.insert(key, val);
    }

    let missing_keys: Vec<&str> = REQUIRED_SCOPE_META_KEYS
        .into_iter()
        .filter(|k| !meta.contains_key(*k))
        .collect();
    if !missing_keys.is_empty() {
        return Err(SchemaOpenError::InvalidTarget(redact_uri_passwords_in_text(
            &format!(
                "postgres read_only store/open failed: scope '{scope}' in schema '{pg_schema}' is not initialized (missing store_meta key(s): {})",
                missing_keys.join(", ")
            ),
        )));
    }

    if meta[META_STORE_UID].trim().is_empty() {
        return Err(SchemaOpenError::InvalidTarget(redact_uri_passwords_in_text(
            &format!(
                "postgres read_only store/open failed: scope '{scope}' in schema '{pg_schema}' is not initialized (empty store_meta.store_uid)"
            ),
        )));
    }
    let parse_u64 = |key: &str| -> Result<u64, SchemaOpenError> {
        let raw = &meta[key];
        raw.parse::<u64>().map_err(|_| {
            SchemaOpenError::Backend(redact_uri_passwords_in_text(&format!(
                "corrupt store_meta.{key} '{raw}'"
            )))
        })
    };
    // `ensure_table` and `drop_table` monotonically bump `store_meta.schema_version` above 1.
    let schema_version = parse_u64(META_SCHEMA_VERSION)?;
    if schema_version < POSTGRES_SCHEMA_VERSION {
        return Err(SchemaOpenError::InvalidTarget(redact_uri_passwords_in_text(
            &format!(
                "postgres read_only store/open failed: scope '{scope}' in schema '{pg_schema}' has store_meta.schema_version {schema_version} (< {POSTGRES_SCHEMA_VERSION})"
            ),
        )));
    }
    // Pre-C5 scopes omit `min_reader_schema_version` and default to 1; tolerate
    // `store_migrations.MAX(version) > POSTGRES_SCHEMA_VERSION` whenever the floor is satisfied.
    if let Err(err) = check_min_reader_schema_version(
        meta.get(META_MIN_READER_SCHEMA_VERSION).map(String::as_str),
        POSTGRES_SCHEMA_VERSION,
        pg_schema,
        &scope,
    ) {
        return Err(if err.starts_with(E_SCHEMA_TOO_NEW) {
            SchemaOpenError::InvalidTarget(err)
        } else {
            SchemaOpenError::Backend(err)
        });
    }
    let head_seq = parse_u64(META_HEAD_SEQ)?;
    let _ = parse_u64(META_AFTER_CURSOR)?;
    let _ = parse_u64(META_EVENTS_FLOOR_SEQ)?;
    Ok(head_seq)
}

fn map_read_only_query_err(pg_schema: &str, table: &str, err: PgError) -> SchemaOpenError {
    match err {
        PgError::UndefinedTable(_) => SchemaOpenError::InvalidTarget(format!(
            "postgres read_only store/open failed: schema '{pg_schema}' is not initialized (missing table '{table}')"
        )),
        PgError::Query(ref msg)
            if msg.contains(&format!("schema \"{pg_schema}\" does not exist")) =>
        {
            SchemaOpenError::InvalidTarget(format!(
                "postgres read_only store/open failed: schema '{pg_schema}' is not initialized (schema does not exist)"
            ))
        }
        other => SchemaOpenError::Backend(redact_uri_passwords_in_text(&format!(
            "postgres read_only store/open failed reading {table} in schema '{pg_schema}': {other}"
        ))),
    }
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
    let min_reader_ver = DEFAULT_MIN_READER_SCHEMA_VERSION.to_string();
    let defaults = [
        (META_STORE_UID, store_uid.as_str()),
        (META_SCHEMA_VERSION, schema_ver.as_str()),
        (META_MIN_READER_SCHEMA_VERSION, min_reader_ver.as_str()),
        (META_HEAD_SEQ, "0"),
        (META_AFTER_CURSOR, "0"),
        (META_EVENTS_FLOOR_SEQ, "0"),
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
