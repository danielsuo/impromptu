//! Hermetic unit & contract tests for PostgreSQL DSN parsing, Neon/Supabase pooler & TLS
//! configuration, statement-cache LRU behavior, advisory-lock migration DDL, ORM `TableSpec`
//! DDL, NUL-byte fail-closed guards, and `NOTIFY` wire framing.

use impromptu_postgres_store::orm::{reject_nul_json, reject_nul_text};
use impromptu_postgres_store::{
    advisory_lock_key, build_migrations, build_table_ddl, is_core_table, is_postgres_url,
    migration_statements, parse_poll_interval, pg_col_type, pg_default_literal, qualify_table,
    quote_ident, reconnect_backoff_delay, sql_val_to_pg, validate_dynamic_table_name,
    validate_pg_schema, validate_scope, ChannelBindingMode, LruStatementCache, NotifyPayload,
    PgValue, PoolerMode, PostgresConfig, PostgresStoreOptions, SslMode, CORE_TABLES,
    DEFAULT_APPLICATION_NAME, DEFAULT_LISTEN_CATCHUP_POLL_MS, DEFAULT_MAX_CONNECTIONS,
    DEFAULT_NOTIFY_CHANNEL, DEFAULT_PG_PORT, DEFAULT_PG_SCHEMA, DEFAULT_SCOPE,
    DEFAULT_STATEMENT_CACHE_CAPACITY, DEFAULT_TX_POOLER_POLL_MS, MAX_STATEMENT_CACHE_CAPACITY,
    PLUGIN_CMD, PLUGIN_NAME, POSTGRES_SCHEMA_VERSION, POSTGRES_STORE_PLUGIN_TOML,
    SUPABASE_TX_POOLER_PORT,
};
use impromptu_store::{
    ColSpec, ColType, IndexSpec, SqlVal, StoreBackendKind, StoreConfig, TableSpec,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

#[test]
fn parses_standard_postgres_and_postgresql_urls_and_redacts_secrets() {
    assert!(is_postgres_url(
        "postgres://alice:s3cr3t@db.example.com:5433/app"
    ));
    assert!(is_postgres_url("POSTGRESQL://alice@localhost/app"));
    assert!(!is_postgres_url("sqlite:///tmp/store.db"));
    assert!(!is_postgres_url("mysql://user:pass@localhost:3306/app"));

    let cfg = PostgresConfig::parse(
        "postgresql://app_user:p%40ss%3Aw0rd!@db.internal:5433/impromptu\
         ?sslmode=verify-full&sslrootcert=/etc/ssl/pg-ca.pem&channel_binding=require\
         &application_name=imp-prod&connect_timeout=15&keepalives_idle=45\
         &statement_cache_capacity=256&max_connections=24\
         &schema=imp_v1&scope=tenant-a&notify_channel=imp_events_v1\
         &options=-c%20synchronous_commit%3Don",
    )
    .expect("parse full postgresql:// URL");

    assert_eq!(cfg.host, "db.internal");
    assert_eq!(cfg.port, 5433);
    assert_eq!(cfg.user.as_deref(), Some("app_user"));
    assert_eq!(cfg.password(), Some("p@ss:w0rd!"));
    assert_eq!(cfg.dbname.as_deref(), Some("impromptu"));
    assert_eq!(cfg.ssl_mode, SslMode::VerifyFull);
    assert!(cfg.ssl_mode.requires_tls());
    assert_eq!(
        cfg.ssl_root_cert.as_deref(),
        Some(Path::new("/etc/ssl/pg-ca.pem"))
    );
    assert_eq!(cfg.channel_binding, ChannelBindingMode::Require);
    assert_eq!(cfg.application_name, "imp-prod");
    assert_eq!(cfg.connect_timeout, Duration::from_secs(15));
    assert_eq!(cfg.keepalive_idle, Duration::from_secs(45));
    assert_eq!(cfg.statement_cache_capacity, 256);
    assert_eq!(cfg.max_connections, 24);
    assert_eq!(cfg.pg_schema, "imp_v1");
    assert_eq!(cfg.scope, "tenant-a");
    assert_eq!(cfg.notify_channel, "imp_events_v1");
    assert_eq!(cfg.options.as_deref(), Some("-c synchronous_commit=on"));
    assert_eq!(cfg.pooler_mode, PoolerMode::Direct);
    assert!(cfg.listen_enabled);

    // Secrets must never leak in Debug formatting, redacted_url(), or canonical_target_key().
    let dbg = format!("{cfg:?}");
    let redacted = cfg.redacted_url();
    let key = cfg.canonical_target_key();
    for surface in [&dbg, &redacted, &key] {
        assert!(
            !surface.contains("p@ss:w0rd!"),
            "password leaked in: {surface}"
        );
        assert!(
            !surface.contains("p%40ss"),
            "encoded password leaked in: {surface}"
        );
    }
    assert!(
        redacted.contains("app_user"),
        "redacted URL preserves user: {redacted}"
    );
    assert!(
        redacted.contains("db.internal:5433/impromptu"),
        "redacted URL: {redacted}"
    );
}

#[test]
fn parses_minimal_ipv6_and_unix_socket_urls_with_safe_defaults() {
    let minimal = PostgresConfig::parse("postgres://localhost/mydb").unwrap();
    assert_eq!(minimal.host, "localhost");
    assert_eq!(minimal.port, DEFAULT_PG_PORT);
    assert_eq!(minimal.dbname.as_deref(), Some("mydb"));
    assert_eq!(minimal.pg_schema, DEFAULT_PG_SCHEMA);
    assert_eq!(minimal.scope, DEFAULT_SCOPE);
    assert_eq!(minimal.notify_channel, DEFAULT_NOTIFY_CHANNEL);
    assert_eq!(minimal.application_name, DEFAULT_APPLICATION_NAME);
    assert_eq!(
        minimal.statement_cache_capacity,
        DEFAULT_STATEMENT_CACHE_CAPACITY
    );
    assert_eq!(minimal.max_connections, DEFAULT_MAX_CONNECTIONS);
    assert_eq!(minimal.ssl_mode, SslMode::Prefer);
    assert_eq!(
        minimal.catchup_poll_interval,
        Some(Duration::from_millis(DEFAULT_LISTEN_CATCHUP_POLL_MS))
    );

    let ipv6 = PostgresConfig::parse("postgres://u@[::1]:15432/testdb?sslmode=disable").unwrap();
    assert_eq!(ipv6.host, "::1");
    assert_eq!(ipv6.port, 15432);
    assert_eq!(ipv6.ssl_mode, SslMode::Disable);
    assert!(!ipv6.ssl_mode.requires_tls());

    let sock =
        PostgresConfig::parse("postgresql:///localdb?host=%2Fvar%2Frun%2Fpostgresql&user=pg")
            .unwrap();
    assert_eq!(sock.host, "/var/run/postgresql");
    assert_eq!(sock.user.as_deref(), Some("pg"));
    assert_eq!(sock.dbname.as_deref(), Some("localdb"));
}

#[test]
fn neon_and_supabase_pooler_detection_and_direct_listen_override() {
    // 1. Neon direct scale-to-zero endpoint: requires TLS, supports native LISTEN + PREPARE cache.
    let neon_direct = PostgresConfig::parse(
        "postgresql://neondb_owner:secret@ep-cool-darkness-123456.us-east-2.aws.neon.tech/neondb",
    )
    .unwrap();
    assert_eq!(neon_direct.pooler_mode, PoolerMode::NeonDirect);
    assert_eq!(neon_direct.ssl_mode, SslMode::Require);
    assert!(neon_direct.listen_enabled);
    assert_eq!(
        neon_direct.statement_cache_capacity,
        DEFAULT_STATEMENT_CACHE_CAPACITY
    );

    // 2. Neon `-pooler` PgBouncer endpoint: requires TLS, auto-disables statement cache (0) and
    //    falls back to fast catch-up polling unless a direct LISTEN URL is provided.
    let neon_pooler = PostgresConfig::parse(
        "postgresql://neondb_owner:secret@ep-cool-darkness-123456-pooler.us-east-2.aws.neon.tech/neondb\
         ?sslmode=require&channel_binding=require",
    )
    .unwrap();
    assert_eq!(neon_pooler.pooler_mode, PoolerMode::NeonPooler);
    assert!(neon_pooler.pooler_mode.is_transaction_pooled());
    assert_eq!(neon_pooler.ssl_mode, SslMode::Require);
    assert_eq!(neon_pooler.channel_binding, ChannelBindingMode::Require);
    assert_eq!(neon_pooler.statement_cache_capacity, 0);
    assert!(!neon_pooler.listen_enabled);
    assert_eq!(
        neon_pooler.catchup_poll_interval,
        Some(Duration::from_millis(DEFAULT_TX_POOLER_POLL_MS))
    );

    // Attaching a non-pooled direct URL re-enables LISTEN/NOTIFY while keeping pooled writes at
    // statement_cache_capacity = 0.
    let neon_hybrid = neon_pooler
        .with_listen_direct_url(
            "postgresql://neondb_owner:secret@ep-cool-darkness-123456.us-east-2.aws.neon.tech/neondb?sslmode=require",
        )
        .unwrap();
    assert!(neon_hybrid.listen_enabled);
    assert_eq!(neon_hybrid.statement_cache_capacity, 0);
    let listen_cfg = neon_hybrid.effective_listen_config().unwrap();
    assert_eq!(listen_cfg.pooler_mode, PoolerMode::NeonDirect);
    assert!(!listen_cfg.host.contains("-pooler."));
    assert_eq!(listen_cfg.notify_channel, neon_hybrid.notify_channel);

    // 3. Supabase Session Pooler (:5432): session-stateful, TLS required, LISTEN + PREPARE enabled,
    //    statement_cache_capacity tunable via URL or builder.
    let supa_session = PostgresConfig::parse(
        "postgres://postgres.projref:secret@aws-0-us-west-1.pooler.supabase.com:5432/postgres\
         ?statement_cache_capacity=64",
    )
    .unwrap();
    assert_eq!(supa_session.pooler_mode, PoolerMode::SupabaseSession);
    assert_eq!(supa_session.ssl_mode, SslMode::Require);
    assert!(supa_session.listen_enabled);
    assert_eq!(supa_session.statement_cache_capacity, 64);

    // 4. Supabase Transaction Pooler (:6543): transaction-pooled, statement cache 0, no LISTEN.
    let supa_tx = PostgresConfig::parse(&format!(
        "postgres://postgres.projref:secret@aws-0-us-west-1.pooler.supabase.com:{SUPABASE_TX_POOLER_PORT}/postgres"
    ))
    .unwrap();
    assert_eq!(supa_tx.pooler_mode, PoolerMode::TransactionPooler);
    assert_eq!(supa_tx.ssl_mode, SslMode::Require);
    assert_eq!(supa_tx.statement_cache_capacity, 0);
    assert!(!supa_tx.listen_enabled);

    // 5. Generic PgBouncer (`?pgbouncer=true`) forces TransactionPooler with statement cache 0.
    let pgb =
        PostgresConfig::parse("postgres://u:p@pgbouncer.local:5432/app?pgbouncer=true").unwrap();
    assert_eq!(pgb.pooler_mode, PoolerMode::TransactionPooler);
    assert_eq!(pgb.statement_cache_capacity, 0);
    assert!(!pgb.listen_enabled);
}

#[test]
fn rejects_malformed_configs_scopes_and_identifiers_fail_closed() {
    for bad in [
        "",
        "http://localhost:5432/db",
        "postgres://",
        "postgres://localhost:0/db",
        "postgres://localhost:99999/db",
        "postgres://localhost/db?sslmode=bogus",
        "postgres://localhost/db?channel_binding=bogus",
        "postgres://localhost/db?statement_cache_capacity=999999",
        "postgres://localhost/db?max_connections=0",
        "postgres://localhost/db?max_connections=9999",
        "postgres://localhost/db?connect_timeout=0",
        "postgres://localhost/db?schema=1bad;drop",
        "postgres://localhost/db?notify_channel=bad-channel!",
        "postgres://localhost/db?scope=bad%00scope",
    ] {
        assert!(
            PostgresConfig::parse(bad).is_err(),
            "expected error for bad DSN: {bad}"
        );
    }

    let base = PostgresConfig::parse("postgres://localhost/db").unwrap();
    assert!(base
        .clone()
        .with_statement_cache_capacity(MAX_STATEMENT_CACHE_CAPACITY + 1)
        .is_err());
    assert!(base.clone().with_max_connections(0).is_err());
    assert!(base
        .clone()
        .with_listen_reconnect_backoff(Duration::from_millis(500), Duration::from_millis(100))
        .is_err());
    assert!(parse_poll_interval(0).unwrap().is_none());
    assert!(parse_poll_interval(u64::MAX).is_err());

    assert_eq!(
        validate_scope("prod/team_1:alpha.2").unwrap(),
        "prod/team_1:alpha.2"
    );
    for bad_scope in ["", "   ", "a\0b", "a\nb", &"x".repeat(300)] {
        assert!(
            validate_scope(bad_scope).is_err(),
            "expected scope error for {bad_scope:?}"
        );
    }

    assert_eq!(
        validate_pg_schema("impromptu_prod").unwrap(),
        "impromptu_prod"
    );
    for bad_ident in [
        "",
        "1abc",
        "public; DROP TABLE nodes;--",
        "pg-bad",
        "a.b",
        "a\"b",
    ] {
        assert!(
            validate_pg_schema(bad_ident).is_err(),
            "expected ident error for {bad_ident:?}"
        );
        assert!(quote_ident("col", bad_ident).is_err());
    }
    assert_eq!(qualify_table("imp", "nodes").unwrap(), "\"imp\".\"nodes\"");

    for core in CORE_TABLES {
        assert!(is_core_table(core));
        assert!(
            validate_dynamic_table_name(core).is_err(),
            "dynamic ORM table must not collide with core table {core}"
        );
    }
    assert!(validate_dynamic_table_name("pg_catalog_shadow").is_err());
    assert_eq!(
        validate_dynamic_table_name("quota_buckets").unwrap(),
        "quota_buckets"
    );
}

#[test]
fn store_config_and_env_options_resolve_postgres_and_postgresql_targets() {
    assert_eq!(
        StoreBackendKind::parse("postgres").unwrap(),
        StoreBackendKind::Plugin("postgres".into())
    );
    assert_eq!(
        StoreBackendKind::parse("postgresql").unwrap(),
        StoreBackendKind::Plugin("postgres".into())
    );
    assert_eq!(
        StoreBackendKind::parse("postgres_store").unwrap(),
        StoreBackendKind::Plugin("postgres_store".into())
    );

    let cfg: StoreConfig = serde_json::from_value(json!({
        "backend": "postgres",
        "path": "postgresql://u:p@db.example.com:5432/imp",
        "postgres": { "scope": "team-x" }
    }))
    .unwrap();
    let resolved = cfg.resolve_primary_target(None).unwrap();
    assert_eq!(resolved.kind, StoreBackendKind::Plugin("postgres".into()));
    assert_eq!(
        resolved.target.as_deref(),
        Some("postgresql://u:p@db.example.com:5432/imp")
    );
    assert_eq!(resolved.scope.as_deref(), Some("team-x"));

    // Explicit `postgresql://` override normalizes to canonical `postgres` plugin backend.
    let default_cfg = StoreConfig::default();
    let ov = default_cfg
        .resolve_primary_target(Some("postgresql://u@ep-1.us-east-2.aws.neon.tech/neondb"))
        .unwrap();
    assert_eq!(ov.kind, StoreBackendKind::Plugin("postgres".into()));
    assert_eq!(ov.scope, None);

    // `PostgresStoreOptions::from_env_map` honors IMP_POSTGRES_* overrides cleanly.
    let mut env = BTreeMap::new();
    env.insert(
        "IMP_POSTGRES_URL".into(),
        "postgres://u:p@aws-0-us-east-1.pooler.supabase.com:6543/postgres".into(),
    );
    env.insert(
        "IMP_POSTGRES_DIRECT_URL".into(),
        "postgres://u:p@aws-0-us-east-1.pooler.supabase.com:5432/postgres".into(),
    );
    env.insert("IMP_POSTGRES_SCOPE".into(), "workspace_42".into());
    env.insert("IMP_POSTGRES_SCHEMA".into(), "imp_store".into());
    let opts = PostgresStoreOptions::from_env_map(&env);
    let pg = opts.resolve_config("").unwrap();
    assert_eq!(pg.pooler_mode, PoolerMode::TransactionPooler);
    assert_eq!(pg.statement_cache_capacity, 0);
    assert!(
        pg.listen_enabled,
        "direct URL enables LISTEN on :6543 tx pooler"
    );
    assert_eq!(pg.scope, "workspace_42");
    assert_eq!(pg.pg_schema, "imp_store");
}

#[test]
fn lru_statement_cache_and_backoff_behave_deterministically() {
    let mut disabled: LruStatementCache<u32> = LruStatementCache::new(0);
    assert_eq!(disabled.capacity(), 0);
    assert!(disabled.is_empty());
    assert!(disabled.get("SELECT 1").is_none());
    assert_eq!(disabled.record_miss_and_insert("SELECT 1".into(), 1), None);
    assert_eq!(disabled.len(), 0);
    assert_eq!(disabled.stats().misses, 1);
    assert_eq!(disabled.stats().evictions, 0);

    let mut cache: LruStatementCache<u32> = LruStatementCache::new(2);
    assert_eq!(cache.record_miss_and_insert("q1".into(), 10), None);
    assert_eq!(cache.record_miss_and_insert("q2".into(), 20), None);
    assert_eq!(cache.get("q1"), Some(10)); // touch q1 -> q2 is LRU
    assert_eq!(
        cache.record_miss_and_insert("q3".into(), 30),
        Some(("q2".into(), 20))
    );
    assert_eq!(cache.get("q2"), None);
    assert_eq!(cache.get("q1"), Some(10));
    assert_eq!(cache.get("q3"), Some(30));
    let stats = cache.stats();
    assert_eq!(stats.capacity, 2);
    assert_eq!(cache.len(), 2);
    assert_eq!(stats.hits, 3);
    assert_eq!(stats.misses, 3);
    assert_eq!(stats.evictions, 1);

    // Reconnect backoff grows exponentially (with deterministic jitter) and clamps to max without
    // overflowing on large attempt counts.
    let base = Duration::from_millis(200);
    let max = Duration::from_secs(10);
    let d0 = reconnect_backoff_delay(base, max, 0, 0);
    let d1 = reconnect_backoff_delay(base, max, 1, 0);
    let d2 = reconnect_backoff_delay(base, max, 2, 0);
    let d99 = reconnect_backoff_delay(base, max, 99, 0);
    assert!(d0 >= base && d1 > d0 && d2 > d1);
    assert_eq!(d99, max);
}

#[test]
fn core_migrations_and_orm_table_ddl_are_idempotent_indexed_and_schema_qualified() {
    assert_eq!(POSTGRES_SCHEMA_VERSION, 1);
    let migrations = build_migrations("custom_schema").unwrap();
    assert_eq!(migrations.len(), 2);
    assert_eq!(migrations[0].version, POSTGRES_SCHEMA_VERSION);
    assert_eq!(migrations[1].version, 2);
    assert_eq!(migrations[1].name, "0002_op_dedupe_lease_expires_at_ms");

    let stmts = migration_statements("custom_schema").unwrap();
    let joined = stmts.join("\n");
    assert!(joined.contains("CREATE SCHEMA IF NOT EXISTS \"custom_schema\""));
    for table in CORE_TABLES {
        assert!(
            joined.contains(&format!(
                "CREATE TABLE IF NOT EXISTS \"custom_schema\".\"{table}\""
            )),
            "missing idempotent CREATE TABLE for {table}"
        );
    }
    // Verify per-scope row-locked monotonic sequence (`events.seq` + `store_meta`), JSONB columns,
    // GIN indexes (including jsonb_path_ops), and partial/keyset indexes.
    assert!(
        joined.contains("PRIMARY KEY (scope, seq)"),
        "events must be keyed by (scope, seq)"
    );
    assert!(
        joined.contains("CHECK (seq >= 1)"),
        "events.seq must be positive monotonic BIGINT"
    );
    assert!(
        joined.contains("JSONB NOT NULL"),
        "graph bodies/payloads must use JSONB"
    );
    assert!(joined.contains("BYTEA NOT NULL"), "blobs must use BYTEA");
    assert!(
        joined.contains(
            "ALTER TABLE \"custom_schema\".\"op_dedupe\" ADD COLUMN IF NOT EXISTS lease_expires_at_ms BIGINT"
        ),
        "missing idempotent op_dedupe.lease_expires_at_ms migration"
    );
    assert!(
        joined.contains("USING GIN"),
        "nodes tags/body must have GIN indexes"
    );
    assert!(
        joined.contains("jsonb_path_ops"),
        "nodes.body must use jsonb_path_ops GIN"
    );
    assert!(
        joined.contains("WHERE "),
        "expected partial indexes for sparse fields"
    );

    // Advisory lock keys must be deterministic and domain-separated across schemas and tables.
    let k1 = advisory_lock_key(&["migrations", "public"]);
    let k2 = advisory_lock_key(&["migrations", "custom_schema"]);
    let k3 = advisory_lock_key(&["orm", "public", "models"]);
    assert_eq!(k1, advisory_lock_key(&["migrations", "public"]));
    assert_ne!(k1, k2);
    assert_ne!(k1, k3);

    // Dynamic ORM table DDL maps all 6 column types, scopes primary keys, and adds GIN + unique indexes.
    let spec = TableSpec {
        name: "model_catalog".into(),
        primary_key: "model_id".into(),
        columns: vec![
            ColSpec {
                name: "model_id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "provider".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "context_tokens".into(),
                ty: ColType::Int,
                nullable: false,
            },
            ColSpec {
                name: "cost_per_m".into(),
                ty: ColType::Real,
                nullable: true,
            },
            ColSpec {
                name: "enabled".into(),
                ty: ColType::Bool,
                nullable: false,
            },
            ColSpec {
                name: "fingerprint".into(),
                ty: ColType::Blob,
                nullable: true,
            },
            ColSpec {
                name: "capabilities".into(),
                ty: ColType::Json,
                nullable: false,
            },
        ],
        indexes: vec![
            IndexSpec {
                name: "idx_provider_model".into(),
                columns: vec!["provider".into(), "model_id".into()],
                unique: true,
            },
            IndexSpec {
                name: "idx_enabled".into(),
                columns: vec!["enabled".into()],
                unique: false,
            },
            IndexSpec {
                name: "idx_capabilities".into(),
                columns: vec!["capabilities".into()],
                unique: false,
            },
        ],
        versioned: true,
    };
    let orm_ddl = build_table_ddl("custom_schema", &spec).unwrap().join("\n");
    assert!(orm_ddl.contains("CREATE TABLE IF NOT EXISTS \"custom_schema\".\"model_catalog\""));
    assert!(orm_ddl.contains("PRIMARY KEY (\"scope\", \"model_id\")"));
    assert!(orm_ddl.contains("\"version\" BIGINT NOT NULL"));
    assert!(orm_ddl.contains("CREATE UNIQUE INDEX IF NOT EXISTS"));
    assert!(orm_ddl.contains("USING GIN (\"capabilities\" jsonb_path_ops)"));

    assert_eq!(pg_col_type(ColType::Text), "TEXT");
    assert_eq!(pg_col_type(ColType::Int), "BIGINT");
    assert_eq!(pg_col_type(ColType::Real), "DOUBLE PRECISION");
    assert_eq!(pg_col_type(ColType::Bool), "BOOLEAN");
    assert_eq!(pg_col_type(ColType::Blob), "BYTEA");
    assert_eq!(pg_col_type(ColType::Json), "JSONB");
    assert_eq!(pg_default_literal(ColType::Json), "'null'::JSONB");

    // Strict SqlVal -> PgValue validation (including non-finite float and NUL-byte rejection).
    assert_eq!(
        sql_val_to_pg(&SqlVal::Int(42), ColType::Int).unwrap(),
        PgValue::int64(42)
    );
    assert!(sql_val_to_pg(&SqlVal::Real(f64::NAN), ColType::Real).is_err());
    assert!(sql_val_to_pg(&SqlVal::Real(f64::INFINITY), ColType::Real).is_err());
    assert!(sql_val_to_pg(&SqlVal::Text("bad\0str".into()), ColType::Text).is_err());
    assert!(reject_nul_text("embedded\0nul").is_err());
    assert!(reject_nul_json(&json!({"nested": ["ok", "bad\0val"]})).is_err());
    assert!(reject_nul_json(&json!({"bad\0key": 1})).is_err());
    assert!(reject_nul_json(&json!({"ok": [1, true, "clean"]})).is_ok());
}

#[test]
fn notify_payload_roundtrips_and_manifest_matches_plugin_constants() {
    let encoded = NotifyPayload::encode("scope:alpha", 12345).unwrap();
    assert!(encoded.len() < 7900);
    let decoded = NotifyPayload::decode(&encoded).expect("decode NOTIFY payload");
    assert_eq!(decoded.scope, "scope:alpha");
    assert_eq!(decoded.seq, 12345);
    assert!(NotifyPayload::decode("not-json").is_none());

    assert!(POSTGRES_STORE_PLUGIN_TOML.contains(&format!("name = \"{PLUGIN_NAME}\"")));
    assert!(POSTGRES_STORE_PLUGIN_TOML.contains(&format!("cmd = [\"{PLUGIN_CMD}\"]")));
    assert!(POSTGRES_STORE_PLUGIN_TOML.contains("store = 1"));
    assert!(POSTGRES_STORE_PLUGIN_TOML.contains("default_enabled = false"));
}

#[test]
fn store_open_params_layers_config_toml_env_uri_scope_poll_ms_and_allows_read_only() {
    use impromptu_postgres_store::{
        PostgresStoreSection, DEFAULT_APPLICATION_NAME, DEFAULT_CONNECT_TIMEOUT_MS,
        DEFAULT_LISTEN_CATCHUP_POLL_MS, DEFAULT_MAX_CONNECTIONS, DEFAULT_NOTIFY_CHANNEL,
        DEFAULT_PG_SCHEMA, DEFAULT_SCOPE, DEFAULT_STATEMENT_CACHE_CAPACITY,
        DEFAULT_TX_POOLER_POLL_MS, MAX_CONNECT_TIMEOUT_MS, MAX_POLL_MS, MAX_POOL_CONNECTIONS,
        MAX_SCOPE_LEN, MAX_STATEMENT_CACHE_CAPACITY,
    };
    use impromptu_store::StoreOpenParams;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[store]
backend = "postgres_store"

[store.postgres]
database = "postgres://app:s3cr3t@db.internal:5433/appdb"
direct_url = "postgres://app:s3cr3t@direct.internal:5432/appdb?sslmode=verify-full"
scope = "cfg-tenant"
schema = "cfg_schema"
sslmode = "verify-full"
sslrootcert = "/etc/ssl/pg-ca.pem"
channel_binding = "require"
statement_cache_capacity = 0
max_connections = 24
listen = false
poll_ms = 180
connect_timeout_ms = 4500
notify_channel = "cfg_events"
application_name = "imp-cfg-test"
"#,
    )
    .unwrap();

    // 1. Opening `"default"` with `params.config_path` honors every `[store.postgres]` key.
    let opts = PostgresStoreOptions::default();
    let cfg = opts
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            config_path: Some(cfg_path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .expect("resolve full [store.postgres]");
    assert_eq!(cfg.host, "db.internal");
    assert_eq!(cfg.port, 5433);
    assert_eq!(cfg.dbname.as_deref(), Some("appdb"));
    assert_eq!(cfg.scope, "cfg-tenant");
    assert_eq!(cfg.pg_schema, "cfg_schema");
    assert_eq!(cfg.ssl_mode, SslMode::VerifyFull);
    assert_eq!(
        cfg.ssl_root_cert.as_deref(),
        Some(std::path::Path::new("/etc/ssl/pg-ca.pem"))
    );
    assert_eq!(cfg.channel_binding, ChannelBindingMode::Require);
    assert_eq!(cfg.statement_cache_capacity, 0);
    assert_eq!(cfg.max_connections, 24);
    assert!(!cfg.listen_enabled);
    assert!(cfg.listen_direct_url.is_some());
    assert_eq!(cfg.catchup_poll_interval, Some(Duration::from_millis(180)));
    assert_eq!(cfg.connect_timeout, Duration::from_millis(4500));
    assert_eq!(cfg.notify_channel, "cfg_events");
    assert_eq!(cfg.application_name, "imp-cfg-test");
    assert!(!cfg.redacted_url().contains("s3cr3t"));

    // 2. Explicit `params.scope` and `params.poll_ms` win over URI, env, and `[store.postgres]`,
    //    while explicit URI query keys win over `[store.postgres]` defaults. Non-loopback
    //    `sslmode=disable` is rejected fail-closed unless `IMP_POSTGRES_ALLOW_INSECURE_TLS=1`.
    let env_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        ("IMP_POSTGRES_SCOPE".into(), "env-tenant".into()),
        ("IMP_POSTGRES_SCHEMA".into(), "env_schema".into()),
    ]))
    .with_config_path(Some(cfg_path.clone()));
    let insecure_params = StoreOpenParams {
        target: "postgres://app@db.internal:5433/appdb?scope=uri-tenant&sslmode=disable&statement_cache_capacity=32&poll_ms=900".into(),
        scope: Some("rpc-tenant".into()),
        poll_ms: Some(75),
        read_only: false,
        config_path: None,
    };
    let tls_err = env_opts.resolve_open_params(&insecure_params).unwrap_err();
    assert!(tls_err.contains("allow_insecure_tls"), "got: {tls_err}");

    let verify_ca_overridden = env_opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://app@db.internal:5433/appdb?scope=uri-tenant&sslmode=verify-ca&statement_cache_capacity=32&poll_ms=900".into(),
            ..insecure_params.clone()
        })
        .unwrap();
    assert_eq!(verify_ca_overridden.ssl_mode, SslMode::VerifyCa);

    let insecure_env_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        ("IMP_POSTGRES_SCOPE".into(), "env-tenant".into()),
        ("IMP_POSTGRES_SCHEMA".into(), "env_schema".into()),
        ("IMP_POSTGRES_ALLOW_INSECURE_TLS".into(), "1".into()),
    ]))
    .with_config_path(Some(cfg_path.clone()));
    let overridden = insecure_env_opts.resolve_open_params(&insecure_params).unwrap();
    assert_eq!(overridden.scope, "rpc-tenant");
    assert_eq!(
        overridden.catchup_poll_interval,
        Some(Duration::from_millis(75))
    );
    assert_eq!(overridden.ssl_mode, SslMode::Disable);
    assert_eq!(overridden.statement_cache_capacity, 32);
    assert_eq!(overridden.pg_schema, "env_schema");
    assert_eq!(overridden.max_connections, 24);
    assert!(!overridden.listen_enabled);

    // `poll_ms = Some(0)` disables periodic polling; out-of-range `poll_ms` and empty `scope` fail closed.
    let no_poll = opts
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            poll_ms: Some(0),
            config_path: Some(cfg_path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(no_poll.catchup_poll_interval, None);
    assert!(opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://localhost/imp".into(),
            scope: Some("   ".into()),
            ..Default::default()
        })
        .is_err());
    assert!(opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://localhost/imp".into(),
            poll_ms: Some(MAX_POLL_MS + 1),
            ..Default::default()
        })
        .is_err());

    // `listen = false` without explicit `poll_ms` recomputes topology default to `DEFAULT_TX_POOLER_POLL_MS`.
    let listen_off_cfg = tmp.path().join("listen_off.toml");
    std::fs::write(
        &listen_off_cfg,
        "[store.postgres]\ntarget = \"postgres://localhost/imp\"\nlisten = false\n",
    )
    .unwrap();
    let listen_off = opts
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            config_path: Some(listen_off_cfg.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    assert!(!listen_off.listen_enabled);
    assert_eq!(
        listen_off.catchup_poll_interval,
        Some(Duration::from_millis(DEFAULT_TX_POOLER_POLL_MS))
    );

    // 3. `read_only = true` resolves the identical `PostgresConfig` (sharing the opener cache key
    //    while `PostgresStoreOpener::open` enforces no-DDL verification and `rpc_server` enforces
    //    per-session read-only access); unknown `[store.postgres]` keys, empty target, and dual
    //    sections still fail closed.
    let ro_cfg = opts
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            read_only: true,
            config_path: Some(cfg_path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .expect("resolve read_only [store.postgres]");
    assert_eq!(ro_cfg, cfg);
    let ro_overridden = insecure_env_opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://app@db.internal:5433/appdb?scope=uri-tenant&sslmode=disable&statement_cache_capacity=32&poll_ms=900".into(),
            scope: Some("rpc-tenant".into()),
            poll_ms: Some(75),
            read_only: true,
            config_path: None,
        })
        .expect("resolve overridden read_only params");
    assert_eq!(ro_overridden, overridden);

    let unknown_cfg = tmp.path().join("unknown.toml");
    std::fs::write(
        &unknown_cfg,
        "[store.postgres]\ntarget = \"postgres://localhost/imp\"\nunexpected_knob = 42\n",
    )
    .unwrap();
    assert!(PostgresStoreSection::load_from_path(&unknown_cfg).is_err());

    let dual_cfg = tmp.path().join("dual.toml");
    std::fs::write(
        &dual_cfg,
        "[store.postgres]\ntarget = \"postgres://localhost/a\"\n[store.postgres_store]\ntarget = \"postgres://localhost/b\"\n",
    )
    .unwrap();
    assert!(PostgresStoreSection::load_from_path(&dual_cfg).is_err());

    let blank_target_cfg = tmp.path().join("blank.toml");
    std::fs::write(&blank_target_cfg, "[store.postgres]\ntarget = \"   \"\n").unwrap();
    assert!(PostgresStoreSection::load_from_path(&blank_target_cfg).is_err());

    // 4. Mechanical parity gate: `plugin.toml` `[config_schema.properties]` keys, defaults, and
    //    bounds match `PostgresStoreSection` and `config.rs` constants 1:1.
    let manifest: serde_json::Value =
        impromptu_core::pkg::runtime::parse_toml_str(POSTGRES_STORE_PLUGIN_TOML).unwrap();
    let props = manifest["config_schema"]["properties"]
        .as_object()
        .expect("config_schema.properties object");
    let roundtrip_sample = serde_json::Map::from_iter(
        props
            .iter()
            .filter_map(|(k, v)| v.get("default").map(|d| (k.clone(), d.clone()))),
    );
    let parsed_defaults: PostgresStoreSection =
        serde_json::from_value(serde_json::Value::Object(roundtrip_sample))
            .expect("all plugin.toml defaults must deserialize into PostgresStoreSection");
    assert_eq!(parsed_defaults.scope.as_deref(), Some(DEFAULT_SCOPE));
    assert_eq!(parsed_defaults.schema.as_deref(), Some(DEFAULT_PG_SCHEMA));
    assert_eq!(parsed_defaults.sslmode.as_deref(), Some("prefer"));
    assert_eq!(parsed_defaults.channel_binding.as_deref(), Some("prefer"));
    assert_eq!(
        parsed_defaults.statement_cache_capacity,
        Some(DEFAULT_STATEMENT_CACHE_CAPACITY)
    );
    assert_eq!(
        parsed_defaults.max_connections,
        Some(DEFAULT_MAX_CONNECTIONS)
    );
    assert_eq!(parsed_defaults.listen, Some(true));
    assert_eq!(
        parsed_defaults.poll_ms,
        Some(DEFAULT_LISTEN_CATCHUP_POLL_MS)
    );
    assert_eq!(
        parsed_defaults.connect_timeout_ms,
        Some(DEFAULT_CONNECT_TIMEOUT_MS)
    );
    assert_eq!(
        parsed_defaults.notify_channel.as_deref(),
        Some(DEFAULT_NOTIFY_CHANNEL)
    );
    assert_eq!(
        parsed_defaults.application_name.as_deref(),
        Some(DEFAULT_APPLICATION_NAME)
    );
    assert_eq!(
        props["scope"]["maxLength"].as_u64(),
        Some(MAX_SCOPE_LEN as u64)
    );
    assert_eq!(
        props["statement_cache_capacity"]["maximum"].as_u64(),
        Some(MAX_STATEMENT_CACHE_CAPACITY as u64)
    );
    assert_eq!(
        props["max_connections"]["maximum"].as_u64(),
        Some(MAX_POOL_CONNECTIONS as u64)
    );
    assert_eq!(props["poll_ms"]["maximum"].as_u64(), Some(MAX_POLL_MS));
    assert_eq!(
        props["connect_timeout_ms"]["maximum"].as_u64(),
        Some(MAX_CONNECT_TIMEOUT_MS)
    );
    for nullable_key in ["target", "database", "uri", "direct_url", "sslrootcert"] {
        assert!(
            props.contains_key(nullable_key),
            "plugin.toml missing property '{nullable_key}'"
        );
    }
}

#[cfg(feature = "postgres-client")]
#[test]
fn tokio_postgres_client_config_maps_host_port_auth_and_keepalives() {
    let cfg = PostgresConfig::parse(
        "postgresql://alice:secret@ep-demo.us-east-2.aws.neon.tech:5432/neondb\
         ?sslmode=require&channel_binding=require&connect_timeout=12&keepalives_idle=20\
         &application_name=imp-neon",
    )
    .unwrap();
    let pg_cfg = impromptu_postgres_store::build_pg_client_config(&cfg);
    assert_eq!(pg_cfg.get_user(), Some("alice"));
    assert_eq!(pg_cfg.get_dbname(), Some("neondb"));
    assert_eq!(pg_cfg.get_ports(), &[5432]);
    assert_eq!(pg_cfg.get_application_name(), Some("imp-neon"));
    assert_eq!(pg_cfg.get_connect_timeout(), Some(&Duration::from_secs(12)));
    assert!(pg_cfg.get_keepalives());
    assert_eq!(pg_cfg.get_keepalives_idle(), Duration::from_secs(20));

    // Unix socket maps to Host::Unix with TLS disabled when sslmode is omitted/prefer,
    // and keepalives_idle=0 disables TCP keepalives instead of passing 0s.
    let sock = PostgresConfig::parse(
        "postgresql://pg@/localdb?host=%2Fvar%2Frun%2Fpostgresql&port=5439&options=-c%20timezone%3DUTC&keepalives_idle=0",
    )
    .unwrap();
    let sock_pg = impromptu_postgres_store::build_pg_client_config(&sock);
    assert_eq!(sock_pg.get_ports(), &[5439]);
    assert_eq!(sock_pg.get_options(), Some("-c timezone=UTC"));
    assert!(!sock_pg.get_keepalives());
    assert_eq!(
        sock_pg.get_ssl_mode(),
        tokio_postgres::config::SslMode::Disable
    );
    #[cfg(unix)]
    assert_eq!(
        sock_pg.get_hosts(),
        &[tokio_postgres::config::Host::Unix(
            std::path::PathBuf::from("/var/run/postgresql")
        )]
    );
    // Unix socket with sslmode=prefer downgrades cleanly; sslmode=require fails closed.
    let sock_prefer =
        PostgresConfig::parse("postgresql://pg@/localdb?host=/var/run/postgresql&sslmode=prefer")
            .unwrap();
    assert_eq!(
        impromptu_postgres_store::build_pg_client_config(&sock_prefer).get_ssl_mode(),
        tokio_postgres::config::SslMode::Disable
    );
    assert!(impromptu_postgres_store::TokioPostgresDriver::new(sock_prefer).is_ok());
    let sock_req =
        PostgresConfig::parse("postgresql://pg@/localdb?host=/var/run/postgresql&sslmode=require")
            .unwrap();
    let sock_err = impromptu_postgres_store::TokioPostgresDriver::new(sock_req)
        .err()
        .expect("unix socket sslmode=require must fail closed");
    assert!(sock_err.contains("does not support TLS"), "{sock_err}");

    // Missing custom CA bundle fails closed for verify-ca / verify-full / require.
    for mode in ["require", "verify-ca", "verify-full"] {
        let bad_ca = PostgresConfig::parse(&format!(
            "postgres://u:pw@db.example.com:5432/app?sslmode={mode}&sslrootcert=/nonexistent/ca.pem"
        ))
        .unwrap();
        let err = impromptu_postgres_store::TokioPostgresDriver::new(bad_ca)
            .err()
            .expect("missing sslrootcert must fail closed");
        assert!(
            err.contains("sslrootcert") && !err.contains(":pw@"),
            "{err}"
        );
    }
}

#[test]
fn arbitrary_endpoint_hardening_redaction_and_scope_column_ddl() {
    // 1. Unix-socket URLs default to sslmode=disable and emit round-trippable redacted URLs.
    let sock = PostgresConfig::parse(
        "postgresql://pg:topsecret@/localdb?host=/var/run/postgresql&port=5439&schema=app&scope=s1",
    )
    .unwrap();
    assert_eq!(sock.ssl_mode, SslMode::Disable);
    let redacted = sock.redacted_url();
    assert!(
        !redacted.contains("topsecret"),
        "leaked password: {redacted}"
    );
    assert!(
        redacted.contains("pg:<redacted>@"),
        "missing <redacted>: {redacted}"
    );
    assert!(
        redacted.contains("host=%2Fvar%2Frun%2Fpostgresql"),
        "unix socket host should stay in ?host= query: {redacted}"
    );
    let reparsed = PostgresConfig::parse(&redacted).expect("redacted unix socket URL reparses");
    assert_eq!(reparsed.host, "/var/run/postgresql");
    assert_eq!(reparsed.port, 5439);
    assert_eq!(reparsed.dbname.as_deref(), Some("localdb"));

    // 2. effective_listen_config inherits TLS/CA/channel_binding/timeout/app_name from primary
    //    when direct_url omits those query keys, while explicit direct_url keys still win.
    let pooled = PostgresConfig::parse(
        "postgres://u:pw@127.0.0.1:6543/app?pgbouncer=true&sslmode=verify-full\
         &sslrootcert=/etc/ssl/custom-ca.pem&channel_binding=require&connect_timeout=7\
         &application_name=imp-custom",
    )
    .unwrap()
    .with_listen_direct_url("postgres://u:dpw@127.0.0.1:5432/app")
    .unwrap();
    let listen = pooled.effective_listen_config().unwrap();
    assert_eq!(listen.ssl_mode, SslMode::VerifyFull);
    assert_eq!(
        listen.ssl_root_cert.as_deref(),
        Some(std::path::Path::new("/etc/ssl/custom-ca.pem"))
    );
    assert_eq!(listen.channel_binding, ChannelBindingMode::Require);
    assert_eq!(listen.connect_timeout, Duration::from_secs(7));
    assert_eq!(listen.application_name, "imp-custom");

    let override_listen = pooled
        .clone()
        .with_listen_direct_url(
            "postgres://u:dpw@127.0.0.1:5432/app?sslmode=require&sslrootcert=system&channel_binding=disable",
        )
        .unwrap()
        .effective_listen_config()
        .unwrap();
    assert_eq!(override_listen.ssl_mode, SslMode::Require);
    assert_eq!(override_listen.ssl_root_cert, None);
    assert_eq!(override_listen.channel_binding, ChannelBindingMode::Disable);

    // 3. PostgresStoreOptions Debug and canonical_store_path_str never leak passwords.
    let opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        (
            "IMP_POSTGRES_URL".into(),
            "postgres://alice:hunter2@db.example.com:5432/app?sslmode=require".into(),
        ),
        (
            "IMP_POSTGRES_DIRECT_URL".into(),
            "postgres://alice:directpw@direct.example.com:5432/app".into(),
        ),
    ]));
    let opts_dbg = format!("{opts:?}");
    assert!(
        !opts_dbg.contains("hunter2"),
        "leaked target pw: {opts_dbg}"
    );
    assert!(
        !opts_dbg.contains("directpw"),
        "leaked direct pw: {opts_dbg}"
    );
    assert!(opts_dbg.contains("<redacted>"));

    let canon = impromptu_store::canonical_store_path_str(std::path::Path::new(
        "postgres://alice:hunter2@db.example.com:5432/app?sslmode=require",
    ));
    assert_eq!(
        canon,
        "postgres://alice:<redacted>@db.example.com:5432/app?sslmode=require"
    );

    // 4. KV DSN containing `://` inside password parses cleanly without leaking the password.
    let kv = PostgresConfig::parse("host=db.example.com user=u password='p://secret' dbname=app")
        .expect("kv dsn with :// in password");
    assert_eq!(kv.password(), Some("p://secret"));
    assert!(!kv.redacted_url().contains("secret"));

    // 5. Dynamic ORM tables declaring a logical `scope` column (e.g. `tool_grants`) build valid
    //    DDL without colliding with the physical tenant partition column `"scope"`.
    let tool_grants = TableSpec {
        name: "tool_grants".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec {
                name: "id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "scope".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "revoked".into(),
                ty: ColType::Bool,
                nullable: false,
            },
        ],
        indexes: vec![IndexSpec {
            name: "idx_tg_scope".into(),
            columns: vec!["scope".into()],
            unique: false,
        }],
        versioned: true,
    };
    let ddl = build_table_ddl("public", &tool_grants)
        .expect("logical scope column must not collide with partition column")
        .join("\n");
    assert!(ddl.contains("PRIMARY KEY (\"scope\", \"id\")"));
    assert!(ddl.contains("\"__imp_col_scope\" TEXT NOT NULL"));
    assert!(ddl.contains("(\"scope\", \"__imp_col_scope\")"));
}

#[cfg(unix)]
#[test]
fn postgres_store_ctl_remote_init_switch_mirror_and_isolation_keep_secrets_out_of_argv() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let resolve_runfile = |raw: &std::ffi::OsStr| -> std::path::PathBuf {
        let p = std::path::PathBuf::from(raw);
        if p.is_file() {
            return if p.is_relative() {
                std::env::current_dir().unwrap().join(p)
            } else {
                p
            };
        }
        if let Some(srcdir) = std::env::var_os("TEST_SRCDIR") {
            let ws = std::env::var("TEST_WORKSPACE").unwrap_or_else(|_| "_main".into());
            let cand = std::path::PathBuf::from(srcdir).join(ws).join(&p);
            if cand.is_file() {
                return cand;
            }
        }
        p
    };
    let script = std::env::var_os("IMP_POSTGRES_STORE_CTL")
        .filter(|v| !v.is_empty())
        .map(|v| resolve_runfile(&v))
        .unwrap_or_else(|| {
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("scripts/postgres_store_ctl.sh")
        });
    assert!(script.is_file(), "missing {}", script.display());

    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("pg-state");
    let bin_dir = tmp.path().join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    // Wrap python3 to prove `redact_uri` / `extract_env_url_password` never put
    // credentials on `python3` argv.
    let real_py = std::env::var_os("PYTHON3_BIN")
        .filter(|v| !v.is_empty())
        .map(|v| resolve_runfile(&v))
        .or_else(|| {
            std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|d| d.join("python3"))
                    .find(|p| p.is_file())
            })
        })
        .expect("python3 on PATH or PYTHON3_BIN");
    let py_argv_log = tmp.path().join("py_argv.log");
    let py_wrap = bin_dir.join("python3");
    std::fs::write(
        &py_wrap,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            py_argv_log.display(),
            real_py.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&py_wrap, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mirror_log = tmp.path().join("mirror.log");
    let fake_pg_store = bin_dir.join("impromptu-postgres-store");
    std::fs::write(
        &fake_pg_store,
        format!(
            "#!/bin/sh\nprintf 'ARGV=%s\\n' \"$*\" > '{}'\n",
            mirror_log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_pg_store, std::fs::Permissions::from_mode(0o755)).unwrap();

    let host_log = tmp.path().join("host.log");
    let fake_host = bin_dir.join("fake-imp");
    std::fs::write(
        &fake_host,
        format!(
            "#!/bin/sh\nprintf 'ARGV=%s\\nXDG=%s\\nSTATE=%s\\nCFG=%s\\nSOCK=%s\\nTOK=%s\\nURL_SET=%s\\nDIRECT=%s\\n' \
             \"$*\" \"${{XDG_STATE_HOME:-}}\" \"${{IMP_STATE_DIR:-}}\" \"${{IMP_CONFIG_PATH:-}}\" \
             \"${{IMP_STORE_SOCKET:-}}\" \"${{IMP_STORE_AUTH_TOKEN:-}}\" \
             \"${{IMP_POSTGRES_URL:+yes}}\" \"${{IMP_POSTGRES_DIRECT_URL:-}}\" > '{}'\n",
            host_log.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_host, std::fs::Permissions::from_mode(0o755)).unwrap();

    let orig_path = std::env::var("PATH").unwrap_or_default();
    let wrapped_path = format!("{}:{orig_path}", bin_dir.display());
    let pw1 = "ctl_s3cr3t_one_991";
    let dpw1 = "ctl_direct_pw_882";
    let pw2 = "ctl_s3cr3t_two_773";
    let url1 = format!(
        "postgres://app:{pw1}@pooler.example.com:6543/appdb?sslmode=require&direct_url=postgres%3A%2F%2Fapp%3A{dpw1}%40direct.example.com%3A5432%2Fappdb"
    );
    let direct1 = format!("postgres://app:{dpw1}@direct.example.com:5432/appdb?sslmode=require");
    let url2 =
        format!("postgres://app:{pw2}@other.example.com:5433/altdb?sslmode=require&schema=alt");

    let run_ctl = |args: &[&str], url: Option<&str>, direct: Option<&str>| {
        let mut cmd = Command::new("bash");
        cmd.arg(&script)
            .args(args)
            .env("PATH", &wrapped_path)
            .env("IMP_POSTGRES_STORE_BIN", &fake_pg_store)
            .env("IMP_STORE_SOCKET", "/tmp/parent-7700.sock")
            .env("IMP_STORE_AUTH_TOKEN", "parent-token-must-clear")
            .env_remove("IMP_POSTGRES_URL")
            .env_remove("IMP_POSTGRES_DIRECT_URL");
        if let Some(u) = url {
            cmd.env("IMP_POSTGRES_URL", u);
        }
        if let Some(d) = direct {
            cmd.env("IMP_POSTGRES_DIRECT_URL", d);
        }
        let out = cmd.output().expect("run postgres_store_ctl.sh");
        assert!(
            out.status.success(),
            "ctl {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let sd = state_dir.to_string_lossy().into_owned();
    // 1. Idempotent remote/pooled init.
    for _ in 0..2 {
        let out = run_ctl(
            &[
                "init",
                "--state-dir",
                &sd,
                "--schema",
                "custom_sch",
                "--scope",
                "tenant_a",
                "--stmt-cache",
                "0",
                "--ui-port",
                "17703",
            ],
            Some(&url1),
            Some(&direct1),
        );
        assert!(
            out.contains("app:<redacted>@pooler.example.com:6543"),
            "{out}"
        );
        assert!(!out.contains(pw1) && !out.contains(dpw1), "{out}");
    }
    let env_file = state_dir.join("postgres.env");
    let cfg_file = state_dir.join("config.toml");
    assert_eq!(
        std::fs::metadata(&state_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(state_dir.join("auth"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&env_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::metadata(&cfg_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let cfg_txt = std::fs::read_to_string(&cfg_file).unwrap();
    assert!(
        !cfg_txt.contains(pw1) && !cfg_txt.contains(dpw1),
        "{cfg_txt}"
    );
    assert!(
        cfg_txt.contains("statement_cache_capacity = 0"),
        "{cfg_txt}"
    );
    assert!(cfg_txt.contains("auth_dir = "), "{cfg_txt}");
    assert!(
        cfg_txt.contains("[swarm.task_dispatch]\nenabled = false"),
        "{cfg_txt}"
    );
    for group in [
        "flywheel",
        "landing_gate",
        "cleanup",
        "flywheel_channel",
        "shift_left",
        "cron",
        "feedback",
        "spare_quota",
        "task_organize",
    ] {
        assert!(
            cfg_txt.contains(&format!("[plugins.{group}]\nenabled = false")),
            "missing disabled fence for {group}: {cfg_txt}"
        );
    }
    assert!(cfg_txt.contains("can_spawn = false"), "{cfg_txt}");

    // 2. `mirror` without --schema/--scope preserves config.toml/URI instead of forcing `public`.
    let src_db = tmp.path().join("src.db");
    std::fs::write(&src_db, b"").unwrap();
    let src_s = src_db.to_string_lossy().into_owned();
    run_ctl(
        &[
            "mirror",
            "--state-dir",
            &sd,
            "--source-store",
            &src_s,
            "--json",
        ],
        None,
        None,
    );
    let mlog = std::fs::read_to_string(&mirror_log).unwrap();
    assert!(
        mlog.contains("--config") && mlog.contains("--json"),
        "{mlog}"
    );
    assert!(
        !mlog.contains("--schema") && !mlog.contains("--scope"),
        "{mlog}"
    );
    assert!(!mlog.contains(pw1) && !mlog.contains(dpw1), "{mlog}");

    // 3. `switch-endpoint` leaves config.toml untouched and drops stale IMP_POSTGRES_DIRECT_URL.
    let sw_out = run_ctl(&["switch-endpoint", "--state-dir", &sd], Some(&url2), None);
    assert!(
        sw_out.contains("app:<redacted>@other.example.com:5433/altdb"),
        "{sw_out}"
    );
    assert!(!sw_out.contains(pw2) && !sw_out.contains(pw1), "{sw_out}");
    assert_eq!(std::fs::read_to_string(&cfg_file).unwrap(), cfg_txt);
    let env_after = std::fs::read_to_string(&env_file).unwrap();
    assert!(
        !env_after.contains("IMP_POSTGRES_DIRECT_URL"),
        "{env_after}"
    );
    assert!(!env_after.contains(pw1) && !env_after.contains(dpw1));

    // 4. `status` and `start --foreground` isolate XDG_STATE_HOME/IMP_STATE_DIR/IMP_CONFIG_PATH
    //    and scrub inherited parent store socket & auth token.
    let st_out = run_ctl(&["status", "--state-dir", &sd], None, None);
    assert!(
        st_out.contains("local_pg=external") && !st_out.contains(pw2),
        "{st_out}"
    );
    let fh = fake_host.to_string_lossy().into_owned();
    run_ctl(
        &[
            "start",
            "--state-dir",
            &sd,
            "--bin",
            &fh,
            "--ui-port",
            "17703",
            "--foreground",
        ],
        None,
        None,
    );
    let hlog = std::fs::read_to_string(&host_log).unwrap();
    assert!(hlog.contains(&format!("XDG={}/xdg_state\n", sd)), "{hlog}");
    assert!(
        hlog.contains(&format!("STATE={}/xdg_state/impromptu\n", sd)),
        "{hlog}"
    );
    assert!(
        hlog.contains(&format!("CFG={}\n", cfg_file.display())),
        "{hlog}"
    );
    assert!(
        hlog.contains("SOCK=\nTOK=\nURL_SET=yes\nDIRECT=\n"),
        "{hlog}"
    );
    assert!(!hlog.contains(pw2) && !hlog.contains(pw1), "{hlog}");

    // 5. Zero secrets ever appeared in python3 argv, and postgres.env is systemd
    // EnvironmentFile=-compatible (no leading `export ` prefix).
    let env_text = std::fs::read_to_string(&env_file).unwrap();
    for line in env_text.lines() {
        assert!(
            !line.trim_start().starts_with("export "),
            "postgres.env must omit `export ` for systemd EnvironmentFile= compatibility"
        );
    }
    let py_log = std::fs::read_to_string(&py_argv_log).unwrap();
    for secret in [pw1, dpw1, pw2] {
        assert!(
            !py_log.contains(secret),
            "secret leaked into python3 argv: {py_log}"
        );
    }
}

#[test]
fn resolve_open_params_rehydrates_matching_redacted_default_target_only() {
    use impromptu_postgres_store::PostgresStoreOptions;
    use impromptu_store::StoreOpenParams;

    let opts = PostgresStoreOptions {
        default_target: Some(
            "postgres://imp:real_pw_452@127.0.0.1:55440/app?sslmode=verify-full&sslrootcert=/etc/ssl/ca.crt&schema=impromptu&scope=default&statement_cache_capacity=0"
                .into(),
        ),
        ..Default::default()
    };
    let def = opts
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            ..Default::default()
        })
        .unwrap();
    let redacted = def.redacted_url();
    assert!(redacted.contains("<redacted>") && !redacted.contains("real_pw_452"));

    let rehydrated = opts
        .resolve_open_params(&StoreOpenParams {
            target: redacted.clone(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rehydrated, def);
    assert_eq!(rehydrated.password(), Some("real_pw_452"));
    let rehydrated_ro = opts
        .resolve_open_params(&StoreOpenParams {
            target: redacted,
            read_only: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(rehydrated_ro, def);

    // A redacted URI pointing at a different host or database must NEVER inherit default creds.
    for read_only in [false, true] {
        let foreign = opts
            .resolve_open_params(&StoreOpenParams {
                target: "postgres://imp:<redacted>@other.example.com:55440/app?sslmode=verify-full&schema=impromptu&scope=default".into(),
                read_only,
                ..Default::default()
            })
            .unwrap();
        assert_ne!(foreign.password(), Some("real_pw_452"));
    }
}

#[test]
fn remote_tls_policy_secret_refs_and_redaction_fail_closed() {
    use impromptu_postgres_store::{
        read_password_secret_file, PostgresBackend, ENV_POSTGRES_ALLOW_INSECURE_TLS,
        ENV_POSTGRES_PASSWORD_FILE, ENV_POSTGRES_URL, ENV_POSTGRES_URL_FILE,
    };
    use impromptu_store::StoreOpenParams;

    let secret = "supersecret_pg_7487";

    // 1. Non-loopback TCP hosts default to verified TLS (verify-full).
    for uri in [
        format!("postgres://user:{secret}@10.0.0.5:5432/imp"),
        format!("postgresql://user:{secret}@db.example.com:5432/imp"),
        format!("postgres://user:{secret}@[2001:db8::1]:5432/imp"),
    ] {
        let cfg = PostgresConfig::parse(&uri).expect("parse remote pg");
        assert!(!cfg.is_loopback(), "{uri}");
        assert_eq!(cfg.ssl_mode, SslMode::VerifyFull, "{}", cfg.redacted_url());
        cfg.validate_tls_policy().expect("verify-full passes policy");
        assert!(!format!("{cfg:?}").contains(secret));
        assert!(!cfg.redacted_url().contains(secret));
        assert!(cfg.redacted_url().contains("<redacted>"));
        assert!(!cfg
            .redact_text(&format!("boom {secret} at {uri}"))
            .contains(secret));
    }

    // 2. Non-loopback sslmode=disable and sslmode=prefer fail closed across validate,
    //    resolve_open_params, and PostgresBackend::open, with zero password leakage.
    for mode in ["disable", "prefer"] {
        let uri = format!("postgres://user:{secret}@10.0.0.5:5432/imp?sslmode={mode}");
        let cfg = PostgresConfig::parse(&uri).expect("parse");
        let v_err = cfg.validate_tls_policy().unwrap_err();
        assert!(v_err.contains("postgres://user:<redacted>@10.0.0.5:5432/imp"), "{v_err}");
        assert!(!v_err.contains(secret), "{v_err}");

        let r_err = PostgresStoreOptions::default()
            .resolve_open_params(&StoreOpenParams { target: uri, ..Default::default() })
            .unwrap_err();
        assert!(r_err.contains("allow_insecure_tls") && !r_err.contains(secret), "{r_err}");

        let o_err = PostgresBackend::open(cfg.clone()).err().expect("open must fail closed");
        assert!(o_err.contains("<redacted>") && !o_err.contains(secret), "{o_err}");

        // Explicit opt-in permits dev/test.
        cfg.with_allow_insecure_tls(true)
            .validate_tls_policy()
            .expect("explicit opt-in passes");
    }

    // 3. Non-loopback direct_url cannot silently downgrade TLS either.
    let direct_bad = PostgresConfig::parse(&format!(
        "postgres://user:{secret}@db.example.com:5432/imp?sslmode=verify-full"
    ))
    .unwrap();
    let mut with_bad_direct = direct_bad.clone();
    with_bad_direct.listen_direct_url =
        Some(format!("postgres://user:{secret}@10.0.0.9:5432/imp?sslmode=disable"));
    let d_err = with_bad_direct.validate_tls_policy().unwrap_err();
    assert!(d_err.contains("10.0.0.9") && !d_err.contains(secret), "{d_err}");
    with_bad_direct
        .with_allow_insecure_tls(true)
        .validate_tls_policy()
        .expect("opt-in propagates to direct_url");

    // 4. Loopback TCP and Unix sockets remain backward-compatible.
    for uri in [
        "postgres://imp@127.0.0.1:5432/imp",
        "postgres://imp@localhost:5432/imp",
        "postgres://imp@[::1]:5432/imp",
    ] {
        let cfg = PostgresConfig::parse(uri).unwrap();
        assert!(cfg.is_loopback(), "{uri}");
        assert_eq!(cfg.ssl_mode, SslMode::Prefer, "{uri}");
        cfg.validate_tls_policy().unwrap();
        PostgresConfig::parse(&format!("{uri}?sslmode=disable"))
            .unwrap()
            .validate_tls_policy()
            .unwrap();
    }
    for uri in [
        "postgres:///imp?host=/tmp/pg.sock",
        "postgres://imp@%2Ftmp%2Fpg.sock:55430/imp",
    ] {
        let cfg = PostgresConfig::parse(uri).unwrap();
        assert!(cfg.is_unix_socket() && !cfg.is_loopback(), "{uri}");
        assert_eq!(cfg.ssl_mode, SslMode::Disable, "{uri}");
        cfg.validate_tls_policy().unwrap();
    }

    // 5. Malformed IMP_POSTGRES_ALLOW_INSECURE_TLS and conflicting URL + URL_FILE fail closed.
    let tmp = tempfile::tempdir().unwrap();
    let bad_bool = PostgresStoreOptions::from_env_map(&BTreeMap::from([(
        ENV_POSTGRES_ALLOW_INSECURE_TLS.into(),
        "maybe".into(),
    )]));
    assert!(bad_bool
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://imp@127.0.0.1:5432/imp".into(),
            ..Default::default()
        })
        .is_err());

    let url_file = tmp.path().join("pg.url");
    std::fs::write(
        &url_file,
        format!("postgres://user:{secret}@db.example.com:5432/imp?sslmode=verify-full\n"),
    )
    .unwrap();
    let conflict_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        (ENV_POSTGRES_URL.into(), "postgres://user@db.example.com/imp".into()),
        (ENV_POSTGRES_URL_FILE.into(), url_file.to_string_lossy().into_owned()),
    ]));
    assert!(conflict_opts
        .resolve_open_params(&StoreOpenParams { target: "default".into(), ..Default::default() })
        .unwrap_err()
        .contains("mutually exclusive"));

    // 6. IMP_POSTGRES_URL_FILE and IMP_POSTGRES_PASSWORD_FILE load cleanly and never leak
    //    password_file to a different host/db endpoint.
    let uf_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([(
        ENV_POSTGRES_URL_FILE.into(),
        url_file.to_string_lossy().into_owned(),
    )]));
    let uf_cfg = uf_opts
        .resolve_open_params(&StoreOpenParams { target: "default".into(), ..Default::default() })
        .unwrap();
    assert_eq!(uf_cfg.password(), Some(secret));
    assert_eq!(uf_cfg.ssl_mode, SslMode::VerifyFull);

    let pw_file = tmp.path().join("pg.pw");
    std::fs::write(&pw_file, format!("{secret}\n")).unwrap();
    let pf_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        (ENV_POSTGRES_URL.into(), "postgres://user@db.example.com:5432/imp".into()),
        (ENV_POSTGRES_PASSWORD_FILE.into(), pw_file.to_string_lossy().into_owned()),
    ]));
    let same = pf_opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://user@db.example.com:5432/imp".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(same.password(), Some(secret));
    let foreign = pf_opts
        .resolve_open_params(&StoreOpenParams {
            target: "postgres://user@other.example.com:5432/imp".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(foreign.password(), None, "password_file must not leak to foreign host");

    // P1-1(1): password_file must also not leak when the default target comes from
    // IMP_POSTGRES_URL_FILE, shared_target_file, or [store.postgres].target.
    let pwless_url_file = tmp.path().join("pg_pwless.url");
    std::fs::write(&pwless_url_file, "postgres://user@db.example.com:5432/imp\n").unwrap();
    let uf_pf_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
        (ENV_POSTGRES_URL_FILE.into(), pwless_url_file.to_string_lossy().into_owned()),
        (ENV_POSTGRES_PASSWORD_FILE.into(), pw_file.to_string_lossy().into_owned()),
    ]));
    assert_eq!(
        uf_pf_opts
            .resolve_open_params(&StoreOpenParams {
                target: "postgres://user@db.example.com:5432/imp".into(),
                ..Default::default()
            })
            .unwrap()
            .password(),
        Some(secret)
    );
    assert_eq!(
        uf_pf_opts
            .resolve_open_params(&StoreOpenParams {
                target: "postgres://user@other.example.com:5432/imp".into(),
                ..Default::default()
            })
            .unwrap()
            .password(),
        None,
        "password_file must not leak when default target comes from IMP_POSTGRES_URL_FILE"
    );
    let shared_pf_opts = PostgresStoreOptions {
        shared_target_file: Some(pwless_url_file.clone()),
        password_file: Some(pw_file.clone()),
        ..Default::default()
    };
    assert_eq!(
        shared_pf_opts
            .resolve_open_params(&StoreOpenParams {
                target: "postgres://user@other.example.com:5432/imp".into(),
                ..Default::default()
            })
            .unwrap()
            .password(),
        None,
        "password_file must not leak when default target comes from shared_target_file"
    );
    let cfg_target_only = tmp.path().join("target_only.toml");
    std::fs::write(
        &cfg_target_only,
        "[store.postgres]\ntarget = \"postgres://user@db.example.com:5432/imp\"\n",
    )
    .unwrap();
    let cfg_pf_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([(
        ENV_POSTGRES_PASSWORD_FILE.into(),
        pw_file.to_string_lossy().into_owned(),
    )]))
    .with_config_path(Some(cfg_target_only));
    assert_eq!(
        cfg_pf_opts
            .resolve_open_params(&StoreOpenParams {
                target: "postgres://user@other.example.com:5432/imp".into(),
                ..Default::default()
            })
            .unwrap()
            .password(),
        None,
        "password_file must not leak when default target comes from [store.postgres].target"
    );

    // P1-1(2): [store.postgres].{password_file, password_env} must not leak when
    // target = "default" resolves from an env override pointing at a different host.
    let other_url_file = tmp.path().join("pg_other.url");
    std::fs::write(&other_url_file, "postgres://user@other.example.com:5432/imp\n").unwrap();
    let cfg_prod_pf = tmp.path().join("prod_pf.toml");
    std::fs::write(
        &cfg_prod_pf,
        format!(
            "[store.postgres]\ntarget = \"postgres://user@prod.example.com:5432/imp\"\npassword_file = {:?}\n",
            pw_file.to_string_lossy()
        ),
    )
    .unwrap();
    let cfg_prod_pe = tmp.path().join("prod_pe.toml");
    std::fs::write(
        &cfg_prod_pe,
        "[store.postgres]\ntarget = \"postgres://user@prod.example.com:5432/imp\"\npassword_env = \"PROD_PW\"\n",
    )
    .unwrap();
    for cfg_p in [&cfg_prod_pf, &cfg_prod_pe] {
        for (k, v) in [
            (ENV_POSTGRES_URL, "postgres://user@other.example.com:5432/imp".to_string()),
            (ENV_POSTGRES_URL_FILE, other_url_file.to_string_lossy().into_owned()),
        ] {
            let ov_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([
                (k.into(), v),
                ("PROD_PW".into(), secret.into()),
            ]))
            .with_config_path(Some(cfg_p.clone()));
            let resolved = ov_opts
                .resolve_open_params(&StoreOpenParams {
                    target: "default".into(),
                    ..Default::default()
                })
                .unwrap();
            assert_eq!(
                resolved.password(),
                None,
                "[store.postgres] password must not leak to env-overridden default host ({k})"
            );
        }
    }
    let skip_opts = PostgresStoreOptions {
        config_path: Some(cfg_prod_pf),
        skip_config_password: true,
        ..Default::default()
    };
    assert_eq!(
        skip_opts
            .resolve_open_params(&StoreOpenParams { target: "default".into(), ..Default::default() })
            .unwrap()
            .password(),
        None
    );

    // 7. [store.postgres] url_file, password_file, password_env, allow_insecure_tls, and
    //    mutual-exclusion / invalid-secret-file guards.
    let cfg_pw_env = tmp.path().join("pw_env.toml");
    std::fs::write(
        &cfg_pw_env,
        r#"[store.postgres]
target = "postgres://user@10.0.0.5:5432/imp"
sslmode = "disable"
allow_insecure_tls = true
password_env = "MY_PG_SECRET"
"#,
    )
    .unwrap();
    let pe_opts = PostgresStoreOptions::from_env_map(&BTreeMap::from([(
        "MY_PG_SECRET".into(),
        secret.into(),
    )]))
    .with_config_path(Some(cfg_pw_env.clone()));
    assert!(!format!("{pe_opts:?}").contains(secret));
    let pe_cfg = pe_opts
        .resolve_open_params(&StoreOpenParams { target: "default".into(), ..Default::default() })
        .unwrap();
    assert_eq!(pe_cfg.password(), Some(secret));
    assert_eq!(pe_cfg.ssl_mode, SslMode::Disable);

    let cfg_bad_var = tmp.path().join("bad_var.toml");
    std::fs::write(
        &cfg_bad_var,
        format!(
            "[store.postgres]\ntarget = \"postgres://user@db.example.com/imp\"\npassword_env = \"{secret}!\"\n"
        ),
    )
    .unwrap();
    let bv_err = PostgresStoreOptions::default()
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            config_path: Some(cfg_bad_var.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap_err();
    assert!(!bv_err.contains(secret), "{bv_err}");

    let cfg_both_pw = tmp.path().join("both_pw.toml");
    std::fs::write(
        &cfg_both_pw,
        format!(
            "[store.postgres]\ntarget = \"postgres://user@db.example.com/imp\"\npassword_file = {:?}\npassword_env = \"MY_PG_SECRET\"\n",
            pw_file.to_string_lossy()
        ),
    )
    .unwrap();
    assert!(PostgresStoreOptions::default()
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            config_path: Some(cfg_both_pw.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .is_err());

    let cfg_both_url = tmp.path().join("both_url.toml");
    std::fs::write(
        &cfg_both_url,
        format!(
            "[store.postgres]\ntarget = \"postgres://user@db.example.com/imp\"\nurl_file = {:?}\n",
            url_file.to_string_lossy()
        ),
    )
    .unwrap();
    assert!(PostgresStoreOptions::default()
        .resolve_open_params(&StoreOpenParams {
            target: "default".into(),
            config_path: Some(cfg_both_url.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .is_err());

    let empty_pw = tmp.path().join("empty.pw");
    std::fs::write(&empty_pw, "\n").unwrap();
    let nl_pw = tmp.path().join("nl.pw");
    std::fs::write(&nl_pw, format!("{secret}\nsecond")).unwrap();
    assert!(read_password_secret_file("pw", &tmp.path().join("missing.pw")).is_err());
    assert!(read_password_secret_file("pw", tmp.path()).is_err());
    assert!(read_password_secret_file("pw", &empty_pw).is_err());
    let nl_err = read_password_secret_file("pw", &nl_pw).unwrap_err();
    assert!(!nl_err.contains(secret), "{nl_err}");

    // 8. Failed connect redacts embedded password in the returned error (hermetic closed port).
    let closed_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let closed_cfg = PostgresConfig::parse(&format!(
        "postgres://user:{secret}@127.0.0.1:{closed_port}/imp?sslmode=verify-full&connect_timeout=1"
    ))
    .unwrap();
    let conn_err = PostgresBackend::open(closed_cfg).err().expect("closed port must fail");
    assert!(!conn_err.contains(secret), "leaked secret: {conn_err}");
    assert!(conn_err.contains("<redacted>"), "expected redacted target: {conn_err}");

    let missing_ca_cfg = PostgresConfig::parse(&format!(
        "postgres://user:{secret}@db.example.com:5432/imp?sslmode=verify-full&sslrootcert={}",
        tmp.path().join("no-such-ca.pem").display()
    ))
    .unwrap();
    let ca_err = PostgresBackend::open(missing_ca_cfg).err().expect("missing CA must fail");
    assert!(!ca_err.contains(secret), "leaked secret: {ca_err}");
}
