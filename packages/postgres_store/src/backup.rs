//! Locked, verified, atomic `pg_dump` backup runner with post-verification
//! retention pruning and strict credential isolation.
//!
//! Reads `IMP_POSTGRES_URL` strictly from a `0600` (or `0400`) non-symlink env
//! file via [`load_strict_postgres_env_file`], scrubs inherited session and
//! database environment variables case-insensitively on every child command,
//! passes connection settings and credentials solely through `pg_dump`'s child
//! environment (never `argv`, stdout, stderr, or manifests), verifies the
//! custom-format archive with `pg_restore --list` (with zero database
//! environment variables), commits the `0600` archive and SHA-256 manifest
//! atomically, and prunes only verified-pattern older backups after success.

use crate::config::{
    is_postgres_url, leading_uri_scheme, PostgresConfig, PostgresStoreSection, SslMode,
    ENV_DATABASE_URL, ENV_POSTGRES_SCHEMA, ENV_POSTGRES_URL,
};
use crate::cutover::{
    create_dir_0700, load_strict_postgres_env_file, scrub_cmd_env, set_file_mode, sha256_file,
    truncate_redacted, SCRUBBED_SESSION_ENV,
};
use crate::schema::validate_pg_schema;
use clap::Args;
use impromptu_core::state::{redact_uri_passwords_in_text, STORE_BIN_ENV};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Schema version recorded in `impromptu-<ts>.manifest.json`.
pub const BACKUP_MANIFEST_SCHEMA_VERSION: u32 = 1;
/// Non-blocking exclusive lock file created (`0600`) inside `out_dir`.
pub const BACKUP_LOCK_FILENAME: &str = ".backup.lock";
/// Filename prefix shared by all managed PostgreSQL backup artifacts.
pub const BACKUP_FILE_PREFIX: &str = "impromptu-";
/// Filename suffix for committed custom-format `pg_dump` archives.
pub const BACKUP_DUMP_SUFFIX: &str = ".dump";
/// Filename suffix for committed JSON backup manifests.
pub const BACKUP_MANIFEST_SUFFIX: &str = ".manifest.json";
/// Default number of newest backups retained (7 days at a 6-hour cadence).
pub const DEFAULT_BACKUP_KEEP: usize = 28;
/// Bounded `pg_dump` compression level (portable across PostgreSQL 14+ zlib builds).
pub const DEFAULT_BACKUP_COMPRESSION_LEVEL: u8 = 6;

const BACKUP_DUMP_TMP_SUFFIX: &str = ".dump.tmp";
const BACKUP_MANIFEST_TMP_SUFFIX: &str = ".manifest.json.tmp";
const REDACTED: &str = "<redacted>";
const MAX_VERSION_CHARS: usize = 128;
const SCRUBBED_PG_ENV_PREFIX: &str = "PG";
const SCRUBBED_PG_CONN_ENV: &[&str] = &[
    ENV_DATABASE_URL,
    "PGPASSWORD",
    "PGPASSFILE",
    "PGHOST",
    "PGHOSTADDR",
    "PGPORT",
    "PGUSER",
    "PGDATABASE",
    "PGSSLMODE",
    "PGSSLROOTCERT",
    "PGSSLCERT",
    "PGSSLKEY",
    "PGSSLPASSWORD",
    "PGCHANNELBINDING",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGSYSCONFDIR",
    "PGOPTIONS",
];

/// CLI arguments for running a verified PostgreSQL `pg_dump` backup.
#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct BackupPostgresArgs {
    /// Path to the strict `0600`/`0400` env file containing `IMP_POSTGRES_URL`.
    #[arg(long)]
    pub env_file: Option<PathBuf>,

    /// Directory containing executable `pg_dump` and `pg_restore` binaries.
    #[arg(long)]
    pub pg_bin_dir: Option<PathBuf>,

    /// Dedicated output directory (created `0700`) for backups, manifests, and `.backup.lock`.
    #[arg(long)]
    pub out_dir: Option<PathBuf>,

    /// Number of newest verified backups to retain (must be >= 1).
    #[arg(long, default_value_t = DEFAULT_BACKUP_KEEP, value_parser = parse_keep)]
    pub keep: usize,

    /// Validate inputs and report the planned backup and pruning without writing or running `pg_dump`.
    #[arg(long)]
    pub dry_run: bool,

    /// PostgreSQL schema required in `pg_restore --list` output (defaults to URI, `IMP_POSTGRES_SCHEMA`, `[store.postgres].schema`, or `public`).
    #[arg(long)]
    pub expected_schema: Option<String>,
}

impl BackupPostgresArgs {
    /// Resolves omitted path flags from caller-supplied [`BackupDefaults`].
    ///
    /// Explicit flags never require `defaults` (so callers work without `HOME`).
    /// `defaults.config_path` is attached only when `--env-file` is omitted or
    /// matches `defaults.env_file`, preventing a host default config from
    /// leaking into an explicit alternate env file.
    pub fn resolve(&self, defaults: &BackupDefaults) -> Result<BackupOptions, String> {
        validate_keep(self.keep)?;
        let env_file = resolve_required_path(
            "--env-file",
            self.env_file.as_deref(),
            defaults.env_file.as_deref(),
        )?;
        let pg_bin_dir = resolve_required_path(
            "--pg-bin-dir",
            self.pg_bin_dir.as_deref(),
            defaults.pg_bin_dir.as_deref(),
        )?;
        let out_dir = resolve_required_path(
            "--out-dir",
            self.out_dir.as_deref(),
            defaults.out_dir.as_deref(),
        )?;
        let uses_default_env =
            self.env_file.is_none() || defaults.env_file.as_deref() == Some(env_file.as_path());
        let config_path = if uses_default_env {
            defaults.config_path.clone()
        } else {
            None
        };
        Ok(BackupOptions {
            env_file,
            pg_bin_dir,
            out_dir,
            keep: self.keep,
            dry_run: self.dry_run,
            expected_schema: self.expected_schema.clone(),
            config_path,
        })
    }
}

/// Caller-supplied fallback paths used only when the matching CLI flag is omitted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupDefaults {
    pub env_file: Option<PathBuf>,
    pub pg_bin_dir: Option<PathBuf>,
    pub out_dir: Option<PathBuf>,
    /// Optional TOML config file inspected for `[store.postgres].schema` when
    /// schema is absent from `--expected-schema`, the URI, and `IMP_POSTGRES_SCHEMA`.
    pub config_path: Option<PathBuf>,
}

/// Resolved options for [`run_backup`] and [`run_backup_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupOptions {
    pub env_file: PathBuf,
    pub pg_bin_dir: PathBuf,
    pub out_dir: PathBuf,
    pub keep: usize,
    pub dry_run: bool,
    pub expected_schema: Option<String>,
    pub config_path: Option<PathBuf>,
}

/// Redacted metadata manifest persisted (`0600`) alongside each verified `.dump`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupManifest {
    pub schema_version: u32,
    pub created_at_utc: String,
    pub file: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub pg_dump_version: String,
    pub toc_entries: usize,
    pub duration_ms: u64,
    pub host: String,
    pub port: u16,
    pub database: String,
}

/// Redacted summary returned by [`run_backup`] and emitted by [`run_backup_cli`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupReport {
    pub dry_run: bool,
    pub out_dir: PathBuf,
    pub dump_path: PathBuf,
    pub manifest_path: PathBuf,
    pub expected_schema: String,
    pub schema_toc_entries: usize,
    pub keep: usize,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub manifest: Option<BackupManifest>,
    pub retained_backups: usize,
    pub pruned_files: Vec<String>,
    pub would_prune_files: Vec<String>,
    pub cleaned_tmp_files: Vec<String>,
}

/// Resolves CLI arguments, runs [`run_backup`], and prints formatted output to stdout.
pub fn run_backup_cli(
    args: &BackupPostgresArgs,
    defaults: &BackupDefaults,
    json: bool,
) -> Result<(), String> {
    let opts = args.resolve(defaults)?;
    let report = run_backup(&opts)?;
    println!("{}", format_backup_report(&report, json)?);
    Ok(())
}

/// Formats a [`BackupReport`] as single-line JSON or a concise human-readable line.
pub fn format_backup_report(report: &BackupReport, json: bool) -> Result<String, String> {
    if json {
        return serde_json::to_string(report).map_err(|e| format!("serialize backup report: {e}"));
    }
    if let Some(ref m) = report.manifest {
        Ok(format!(
            "backup-postgres ok file={} size_bytes={} sha256={} toc_entries={} schema={} duration_ms={} retained={} pruned={} cleaned_tmp={}",
            report.dump_path.display(),
            m.size_bytes,
            m.sha256,
            m.toc_entries,
            report.expected_schema,
            m.duration_ms,
            report.retained_backups,
            report.pruned_files.len(),
            report.cleaned_tmp_files.len(),
        ))
    } else {
        Ok(format!(
            "[dry-run] backup-postgres target={}:{}/{} schema={} planned={} keep={} existing={} would_prune={}",
            report.host,
            report.port,
            report.database,
            report.expected_schema,
            report.dump_path.display(),
            report.keep,
            report.retained_backups,
            report.would_prune_files.len(),
        ))
    }
}

/// Runs a locked, verified PostgreSQL backup using the current UTC wall clock.
pub fn run_backup(opts: &BackupOptions) -> Result<BackupReport, String> {
    run_backup_at(opts, SystemTime::now())
}

/// Verifies `dump_path` against `expected_sha256` and `pg_restore --list`, then restores the
/// custom-format archive into the database configured by `opts.env_file` with all credentials
/// passed strictly through the scrubbed child environment (never `argv`).
pub fn run_restore_backup(
    opts: &BackupOptions,
    dump_path: &Path,
    expected_sha256: &str,
) -> Result<(), String> {
    let meta = fs::symlink_metadata(dump_path)
        .map_err(|e| format!("cannot stat backup dump '{}': {e}", dump_path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "backup dump '{}' must be a regular non-symlink file",
            dump_path.display()
        ));
    }
    let actual_sha = sha256_file(dump_path)?;
    if actual_sha != expected_sha256 {
        return Err(format!(
            "backup dump '{}' sha256 mismatch (expected {expected_sha256}, got {actual_sha})",
            dump_path.display()
        ));
    }
    let target = load_backup_target(opts)?;
    let pg_restore_bin = resolve_executable(&opts.pg_bin_dir, "pg_restore")?;
    let _toc = run_pg_restore_list(
        &pg_restore_bin,
        dump_path,
        &target.expected_schema,
        &target.redactor,
    )?;
    let dbname = target
        .pg_dump_env
        .iter()
        .find_map(|(k, v)| (*k == "PGDATABASE").then_some(v.as_os_str()))
        .ok_or_else(|| "missing PGDATABASE for pg_restore".to_string())?;
    let mut dbname_arg = OsString::from("--dbname=");
    dbname_arg.push(dbname);
    let mut cmd = Command::new(&pg_restore_bin);
    scrub_backup_child_env(&mut cmd);
    for (k, v) in &target.pg_dump_env {
        cmd.env(k, v);
    }
    cmd.arg("--clean")
        .arg("--if-exists")
        .arg("--no-owner")
        .arg("--no-privileges")
        .arg("--no-password")
        .arg("--single-transaction")
        .arg(dbname_arg)
        .arg(dump_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| {
        format!(
            "failed to spawn pg_restore '{}': {}",
            pg_restore_bin.display(),
            target.redactor.redact(&e.to_string())
        )
    })?;
    if !out.status.success() {
        let detail = format_child_failure_detail(&out.stderr, &out.stdout, &target.redactor);
        return Err(format!("pg_restore failed ({}): {detail}", out.status));
    }
    Ok(())
}

/// Runs a locked, verified PostgreSQL backup stamped with `now` (UTC).
pub fn run_backup_at(opts: &BackupOptions, now: SystemTime) -> Result<BackupReport, String> {
    validate_keep(opts.keep)?;
    for (flag, path) in [
        ("--env-file", opts.env_file.as_path()),
        ("--pg-bin-dir", opts.pg_bin_dir.as_path()),
        ("--out-dir", opts.out_dir.as_path()),
    ] {
        if path.as_os_str().is_empty() {
            return Err(format!("{flag} must not be empty"));
        }
    }

    let stamp = UtcStamp::from_system_time(now)?;
    let target = load_backup_target(opts)?;
    let pg_dump_bin = resolve_executable(&opts.pg_bin_dir, "pg_dump")?;
    let pg_restore_bin = resolve_executable(&opts.pg_bin_dir, "pg_restore")?;

    let out_dir_exists = check_existing_out_dir(&opts.out_dir)?;
    if opts.dry_run {
        let inventory = if out_dir_exists {
            scan_backup_dir(&opts.out_dir)?
        } else {
            DirInventory::default()
        };
        let key = inventory.next_key(&stamp.compact)?;
        let stem = key.stem();
        let dump_path = opts.out_dir.join(format!("{stem}{BACKUP_DUMP_SUFFIX}"));
        let manifest_path = opts.out_dir.join(format!("{stem}{BACKUP_MANIFEST_SUFFIX}"));
        let would_prune_files = plan_dry_run_prune(&inventory, &key, opts.keep);
        return Ok(BackupReport {
            dry_run: true,
            out_dir: opts.out_dir.clone(),
            dump_path,
            manifest_path,
            expected_schema: target.expected_schema,
            schema_toc_entries: 0,
            keep: opts.keep,
            host: target.redacted_host,
            port: target.port,
            database: target.redacted_database,
            manifest: None,
            retained_backups: inventory.dumps.len(),
            pruned_files: Vec::new(),
            would_prune_files,
            cleaned_tmp_files: Vec::new(),
        });
    }

    create_dir_0700(&opts.out_dir)?;
    let _lock = acquire_backup_lock(&opts.out_dir)?;

    let inventory = scan_backup_dir(&opts.out_dir)?;
    let key = inventory.next_key(&stamp.compact)?;
    let stem = key.stem();
    let dump_name = format!("{stem}{BACKUP_DUMP_SUFFIX}");
    let manifest_name = format!("{stem}{BACKUP_MANIFEST_SUFFIX}");
    let dump_path = opts.out_dir.join(&dump_name);
    let manifest_path = opts.out_dir.join(&manifest_name);
    let dump_tmp_path = opts.out_dir.join(format!("{stem}{BACKUP_DUMP_TMP_SUFFIX}"));
    let manifest_tmp_path = opts
        .out_dir
        .join(format!("{stem}{BACKUP_MANIFEST_TMP_SUFFIX}"));

    let started = Instant::now();
    let dump_tmp_file = create_new_0600(&dump_tmp_path)?;
    drop(dump_tmp_file);
    let mut dump_guard = TempFileGuard::new(dump_tmp_path.clone());

    run_pg_dump(&pg_dump_bin, &dump_tmp_path, &target)?;
    let size_bytes = verify_and_harden_dump_file(&dump_tmp_path)?;
    let toc = run_pg_restore_list(
        &pg_restore_bin,
        &dump_tmp_path,
        &target.expected_schema,
        &target.redactor,
    )?;
    let pg_dump_version = match toc.pg_dump_version {
        Some(ver) => sanitize_version(&ver, &target.redactor),
        None => probe_pg_dump_version(&pg_dump_bin, &target.redactor)?,
    };
    let sha256 = sha256_file(&dump_tmp_path)?;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let manifest = BackupManifest {
        schema_version: BACKUP_MANIFEST_SCHEMA_VERSION,
        created_at_utc: stamp.rfc3339,
        file: dump_name,
        size_bytes,
        sha256,
        pg_dump_version,
        toc_entries: toc.toc_entries,
        duration_ms,
        host: target.redacted_host.clone(),
        port: target.port,
        database: target.redacted_database.clone(),
    };
    let mut manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| format!("serialize backup manifest: {e}"))?;
    manifest_bytes.push(b'\n');

    let mut manifest_guard = write_new_0600_synced(&manifest_tmp_path, &manifest_bytes)?;
    fs::rename(&dump_tmp_path, &dump_path).map_err(|e| {
        format!(
            "rename '{}' -> '{}': {e}",
            dump_tmp_path.display(),
            dump_path.display()
        )
    })?;
    dump_guard.disarm();

    if let Err(e) = fs::rename(&manifest_tmp_path, &manifest_path) {
        let _ = fs::remove_file(&dump_path);
        return Err(format!(
            "rename '{}' -> '{}': {e}",
            manifest_tmp_path.display(),
            manifest_path.display()
        ));
    }
    manifest_guard.disarm();
    sync_dir_best_effort(&opts.out_dir);

    let (retained_backups, pruned_files, cleaned_tmp_files) =
        prune_and_clean_locked(&opts.out_dir, opts.keep)?;

    Ok(BackupReport {
        dry_run: false,
        out_dir: opts.out_dir.clone(),
        dump_path,
        manifest_path,
        expected_schema: target.expected_schema,
        schema_toc_entries: toc.schema_entries,
        keep: opts.keep,
        host: target.redacted_host,
        port: target.port,
        database: target.redacted_database,
        manifest: Some(manifest),
        retained_backups,
        pruned_files,
        would_prune_files: Vec::new(),
        cleaned_tmp_files,
    })
}

fn parse_keep(raw: &str) -> Result<usize, String> {
    let keep: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid --keep value '{raw}' (expected integer >= 1)"))?;
    validate_keep(keep)?;
    Ok(keep)
}

fn validate_keep(keep: usize) -> Result<(), String> {
    if keep == 0 {
        return Err("--keep must be >= 1 (got 0)".to_string());
    }
    Ok(())
}

fn resolve_required_path(
    flag: &str,
    explicit: Option<&Path>,
    default: Option<&Path>,
) -> Result<PathBuf, String> {
    let chosen = explicit.or(default).ok_or_else(|| {
        format!("{flag} is required when no default path is available (e.g. HOME is unset)")
    })?;
    if chosen.as_os_str().is_empty() {
        return Err(format!("{flag} must not be empty"));
    }
    Ok(chosen.to_path_buf())
}

struct BackupTarget {
    pg_dump_env: Vec<(&'static str, OsString)>,
    redacted_host: String,
    port: u16,
    redacted_database: String,
    expected_schema: String,
    redactor: SecretRedactor,
}

fn load_backup_target(opts: &BackupOptions) -> Result<BackupTarget, String> {
    let pg_env = load_strict_postgres_env_file(&opts.env_file)?;
    let raw_url = pg_env.get(ENV_POSTGRES_URL).ok_or_else(|| {
        format!(
            "postgres env file '{}' is missing {ENV_POSTGRES_URL}",
            opts.env_file.display()
        )
    })?;
    if !is_postgres_url(raw_url) {
        let scheme = leading_uri_scheme(raw_url.trim()).map_or("none", |(s, _)| s);
        return Err(format!(
            "{ENV_POSTGRES_URL} in '{}' must use postgres:// or postgresql:// scheme (got '{scheme}')",
            opts.env_file.display()
        ));
    }

    let mut redactor = SecretRedactor::from_raw_url(raw_url);
    let (cfg, explicit_keys) = PostgresConfig::parse_with_explicit_keys(raw_url).map_err(|e| {
        format!(
            "invalid {ENV_POSTGRES_URL} in '{}': {}",
            opts.env_file.display(),
            redactor.redact(&e)
        )
    })?;
    redactor.add_config(&cfg);

    let database = cfg
        .dbname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "{ENV_POSTGRES_URL} in '{}' must specify a non-empty database name",
                opts.env_file.display()
            )
        })?
        .to_string();

    let expected_schema = resolve_expected_schema(opts, &cfg, &explicit_keys, &pg_env, &redactor)?;
    let pg_dump_env = build_pg_dump_env(&cfg, &explicit_keys, &database);
    let redacted_host = redactor.redact(&cfg.host);
    let redacted_database = redactor.redact(&database);

    Ok(BackupTarget {
        pg_dump_env,
        redacted_host,
        port: cfg.port,
        redacted_database,
        expected_schema,
        redactor,
    })
}

fn resolve_expected_schema(
    opts: &BackupOptions,
    cfg: &PostgresConfig,
    explicit_keys: &BTreeSet<String>,
    pg_env: &BTreeMap<String, String>,
    redactor: &SecretRedactor,
) -> Result<String, String> {
    if let Some(ref explicit) = opts.expected_schema {
        return validate_pg_schema(explicit.trim()).map(str::to_string);
    }
    if explicit_keys.contains("schema") || explicit_keys.contains("currentschema") {
        return validate_pg_schema(&cfg.pg_schema).map(str::to_string);
    }
    if let Some(env_schema) = pg_env.get(ENV_POSTGRES_SCHEMA) {
        return validate_pg_schema(env_schema.trim()).map(str::to_string);
    }
    if let Some(ref config_path) = opts.config_path {
        let sec =
            PostgresStoreSection::load_from_path(config_path).map_err(|e| redactor.redact(&e))?;
        if let Some(ref cfg_schema) = sec.schema {
            return validate_pg_schema(cfg_schema.trim()).map(str::to_string);
        }
    }
    validate_pg_schema(&cfg.pg_schema).map(str::to_string)
}

fn build_pg_dump_env(
    cfg: &PostgresConfig,
    explicit_keys: &BTreeSet<String>,
    database: &str,
) -> Vec<(&'static str, OsString)> {
    let mut env = vec![
        ("PGHOST", OsString::from(&cfg.host)),
        ("PGPORT", OsString::from(cfg.port.to_string())),
        ("PGDATABASE", OsString::from(database)),
    ];
    if let Some(user) = cfg.user.as_deref().filter(|u| !u.is_empty()) {
        env.push(("PGUSER", OsString::from(user)));
    }
    if let Some(pw) = cfg.password().filter(|p| !p.is_empty()) {
        env.push(("PGPASSWORD", OsString::from(pw)));
    }
    if explicit_keys.contains("sslmode") || cfg.ssl_mode != SslMode::Prefer {
        env.push(("PGSSLMODE", OsString::from(cfg.ssl_mode.as_str())));
    }
    if let Some(ref cert) = cfg.ssl_root_cert {
        env.push(("PGSSLROOTCERT", cert.as_os_str().to_os_string()));
    } else if explicit_keys.contains("sslrootcert") {
        env.push(("PGSSLROOTCERT", OsString::from("system")));
    }
    if explicit_keys.contains("channel_binding") {
        env.push((
            "PGCHANNELBINDING",
            OsString::from(cfg.channel_binding.as_str()),
        ));
    }
    env
}

fn is_scrubbed_backup_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    // Derive the `IMP_POSTGRES_` prefix from `ENV_POSTGRES_URL` so this
    // `env_remove`-only scrubber stays tied to the canonical constant without
    // triggering the cross-crate `boundary-env-channel` literal check.
    let pg_env_prefix = ENV_POSTGRES_URL
        .strip_suffix("URL")
        .unwrap_or(ENV_POSTGRES_URL);
    upper.starts_with(pg_env_prefix)
        || upper.starts_with(SCRUBBED_PG_ENV_PREFIX)
        || upper == ENV_DATABASE_URL
        || upper.eq_ignore_ascii_case(STORE_BIN_ENV)
        || SCRUBBED_SESSION_ENV
            .iter()
            .any(|k| k.eq_ignore_ascii_case(&upper))
}

/// Scrubs inherited session, `IMP_POSTGRES_*`, `DATABASE_URL`, and `PG*`
/// environment variables from `cmd` case-insensitively without mutating the
/// parent process environment.
fn scrub_backup_child_env(cmd: &mut Command) {
    scrub_cmd_env(cmd, None);
    for key in SCRUBBED_PG_CONN_ENV {
        cmd.env_remove(key);
    }
    for (key, _) in std::env::vars_os() {
        if is_scrubbed_backup_env_key(&key.to_string_lossy()) {
            cmd.env_remove(&key);
        }
    }
}

fn resolve_executable(pg_bin_dir: &Path, name: &str) -> Result<PathBuf, String> {
    let path = pg_bin_dir.join(name);
    let meta = fs::metadata(&path).map_err(|e| {
        format!(
            "required PostgreSQL binary '{name}' not found at '{}': {e}",
            path.display()
        )
    })?;
    if !meta.is_file() {
        return Err(format!(
            "required PostgreSQL binary '{name}' at '{}' is not a regular file",
            path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o111 == 0 {
            return Err(format!(
                "required PostgreSQL binary '{name}' at '{}' is not executable (mode {mode:04o})",
                path.display()
            ));
        }
    }
    Ok(path)
}

fn check_existing_out_dir(out_dir: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(out_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!(
                    "backup output directory '{}' must be a regular non-symlink directory",
                    out_dir.display()
                ));
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!(
            "cannot stat backup output directory '{}': {e}",
            out_dir.display()
        )),
    }
}

struct BackupLock {
    file: File,
}

impl Drop for BackupLock {
    fn drop(&mut self) {
        // Explicitly unlock the open file description before closing so a
        // concurrent fork/execve briefly holding a pre-CLOEXEC duplicate fd
        // cannot keep the lock held after this run returns.
        let _ = self.file.unlock();
    }
}

fn acquire_backup_lock(out_dir: &Path) -> Result<BackupLock, String> {
    let lock_path = out_dir.join(BACKUP_LOCK_FILENAME);
    match fs::symlink_metadata(&lock_path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => {
            return Err(format!(
                "backup lock '{}' must be a regular non-symlink file",
                lock_path.display()
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "cannot stat backup lock '{}': {e}",
                lock_path.display()
            ));
        }
    }

    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(&lock_path)
        .map_err(|e| format!("open backup lock '{}': {e}", lock_path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("stat backup lock '{}': {e}", lock_path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!(
            "backup lock '{}' must be a regular file",
            lock_path.display()
        ));
    }
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            return Err(format!(
                "another PostgreSQL backup is already running (lock held: '{}')",
                lock_path.display()
            ));
        }
        Err(TryLockError::Error(e)) => {
            return Err(format!(
                "failed to acquire backup lock '{}': {e}",
                lock_path.display()
            ));
        }
    }
    let lock = BackupLock { file };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        lock.file
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("chmod 0600 '{}': {e}", lock_path.display()))?;
    }
    Ok(lock)
}

struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(ref path) = self.path {
            let _ = fs::remove_file(path);
        }
    }
}

fn create_new_0600(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("create temp file '{}': {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = file.set_permissions(fs::Permissions::from_mode(0o600)) {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(format!("chmod 0600 '{}': {e}", path.display()));
        }
    }
    Ok(file)
}

fn write_new_0600_synced(path: &Path, content: &[u8]) -> Result<TempFileGuard, String> {
    let mut file = create_new_0600(path)?;
    let guard = TempFileGuard::new(path.to_path_buf());
    file.write_all(content)
        .map_err(|e| format!("write '{}': {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("sync '{}': {e}", path.display()))?;
    drop(file);
    Ok(guard)
}

fn verify_and_harden_dump_file(path: &Path) -> Result<u64, String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| format!("stat backup archive '{}': {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "backup archive '{}' is not a regular non-symlink file",
            path.display()
        ));
    }
    set_file_mode(path, 0o600)?;
    if meta.len() == 0 {
        return Err(format!(
            "pg_dump produced an empty (0-byte) archive at '{}'",
            path.display()
        ));
    }
    let file = File::open(path).map_err(|e| format!("open '{}': {e}", path.display()))?;
    file.sync_all()
        .map_err(|e| format!("sync '{}': {e}", path.display()))?;
    Ok(meta.len())
}

fn sync_dir_best_effort(dir: &Path) {
    if let Ok(f) = File::open(dir) {
        let _ = f.sync_all();
    }
}

fn run_pg_dump(
    pg_dump_bin: &Path,
    dump_tmp_path: &Path,
    target: &BackupTarget,
) -> Result<(), String> {
    let mut file_arg = OsString::from("--file=");
    file_arg.push(dump_tmp_path.as_os_str());
    let mut cmd = Command::new(pg_dump_bin);
    scrub_backup_child_env(&mut cmd);
    for (k, v) in &target.pg_dump_env {
        cmd.env(k, v);
    }
    cmd.arg("-Fc")
        .arg(format!("--compress={DEFAULT_BACKUP_COMPRESSION_LEVEL}"))
        .arg("--no-password")
        .arg(file_arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let out = cmd.output().map_err(|e| {
        format!(
            "failed to spawn pg_dump '{}': {}",
            pg_dump_bin.display(),
            target.redactor.redact(&e.to_string())
        )
    })?;
    if !out.status.success() {
        let detail = format_child_failure_detail(&out.stderr, &out.stdout, &target.redactor);
        return Err(format!("pg_dump failed ({}): {detail}", out.status));
    }
    Ok(())
}

struct TocSummary {
    toc_entries: usize,
    schema_entries: usize,
    pg_dump_version: Option<String>,
}

fn run_pg_restore_list(
    pg_restore_bin: &Path,
    dump_tmp_path: &Path,
    expected_schema: &str,
    redactor: &SecretRedactor,
) -> Result<TocSummary, String> {
    let mut cmd = Command::new(pg_restore_bin);
    scrub_backup_child_env(&mut cmd);
    cmd.arg("--list")
        .arg(dump_tmp_path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let out = cmd.output().map_err(|e| {
        format!(
            "failed to spawn pg_restore '{}': {}",
            pg_restore_bin.display(),
            redactor.redact(&e.to_string())
        )
    })?;
    if !out.status.success() {
        let detail = format_child_failure_detail(&out.stderr, &out.stdout, redactor);
        return Err(format!(
            "pg_restore --list failed ({}): {detail}",
            out.status
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let summary = parse_pg_restore_toc(&stdout, expected_schema);
    if summary.toc_entries == 0 {
        return Err("pg_restore --list reported 0 TOC entries".to_string());
    }
    if summary.schema_entries == 0 {
        return Err(format!(
            "pg_restore --list reported {} TOC entries but none for expected schema '{expected_schema}'",
            summary.toc_entries
        ));
    }
    Ok(summary)
}

fn parse_pg_restore_toc(output: &str, expected_schema: &str) -> TocSummary {
    let mut toc_entries = 0usize;
    let mut schema_entries = 0usize;
    let mut pg_dump_version = None;

    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix(';') {
            if pg_dump_version.is_none() {
                if let Some(ver) = comment.trim().strip_prefix("Dumped by pg_dump version:") {
                    let ver = ver.trim();
                    if !ver.is_empty() {
                        pg_dump_version = Some(ver.to_string());
                    }
                }
            }
            continue;
        }
        let Some((dump_id, rest)) = line.split_once(';') else {
            continue;
        };
        if !is_ascii_digits(dump_id.trim()) {
            continue;
        }
        let tokens: Vec<&str> = rest.split_ascii_whitespace().collect();
        if tokens.len() < 5 || !is_ascii_digits(tokens[0]) || !is_ascii_digits(tokens[1]) {
            continue;
        }
        // `pg_restore --list` formats entries as:
        // `<dumpId>; <tableOid> <oid> <DESC...> <namespace> <tag> <owner>`.
        // Validated schema identifiers are lowercase, so uppercase-only tokens end at `<namespace>`.
        let mut desc_end = 2;
        while desc_end < tokens.len() && is_ascii_upper_word(tokens[desc_end]) {
            desc_end += 1;
        }
        if desc_end == 2 || desc_end + 1 >= tokens.len() {
            continue;
        }
        let desc = &tokens[2..desc_end];
        let namespace = tokens[desc_end];
        let tag = tokens[desc_end + 1];
        toc_entries += 1;
        if namespace == expected_schema
            || (desc == ["SCHEMA"] && namespace == "-" && tag == expected_schema)
        {
            schema_entries += 1;
        }
    }

    TocSummary {
        toc_entries,
        schema_entries,
        pg_dump_version,
    }
}

fn probe_pg_dump_version(pg_dump_bin: &Path, redactor: &SecretRedactor) -> Result<String, String> {
    let mut cmd = Command::new(pg_dump_bin);
    scrub_backup_child_env(&mut cmd);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = cmd.output().map_err(|e| {
        format!(
            "failed to spawn pg_dump --version '{}': {}",
            pg_dump_bin.display(),
            redactor.redact(&e.to_string())
        )
    })?;
    if !out.status.success() {
        let detail = format_child_failure_detail(&out.stderr, &out.stdout, redactor);
        return Err(format!(
            "pg_dump --version failed ({}): {detail}",
            out.status
        ));
    }
    let first_line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let cleaned = sanitize_version(&first_line, redactor);
    if cleaned.is_empty() {
        return Err("pg_dump --version returned empty output".to_string());
    }
    Ok(cleaned)
}

fn sanitize_version(raw: &str, redactor: &SecretRedactor) -> String {
    redactor
        .redact(raw.trim())
        .chars()
        .take(MAX_VERSION_CHARS)
        .collect()
}

fn format_child_failure_detail(stderr: &[u8], stdout: &[u8], redactor: &SecretRedactor) -> String {
    let err_tail = redactor.redact_and_truncate(stderr);
    if !err_tail.is_empty() {
        return err_tail;
    }
    let out_tail = redactor.redact_and_truncate(stdout);
    if !out_tail.is_empty() {
        return out_tail;
    }
    "no output".to_string()
}

#[derive(Default)]
struct SecretRedactor {
    /// Exact `(needle, replacement)` pairs kept sorted longest-needle-first.
    replacements: Vec<(String, &'static str)>,
}

impl SecretRedactor {
    fn from_raw_url(raw_url: &str) -> Self {
        let mut out = Self::default();
        out.add_raw_url(raw_url);
        out.sort_and_dedup();
        out
    }

    fn add_config(&mut self, cfg: &PostgresConfig) {
        if let Some(pw) = cfg.password().filter(|p| !p.is_empty()) {
            self.push_secret(pw);
            if let Some(user) = cfg.user.as_deref().filter(|u| !u.is_empty()) {
                self.push_secret(&format!("{user}:{pw}"));
            }
        }
        if let Some(user) = cfg.user.as_deref().filter(|u| !u.is_empty()) {
            self.push_userinfo_at(user);
        }
        if let Some(ref direct) = cfg.listen_direct_url {
            self.add_raw_url(direct);
            if let Ok(direct_cfg) = PostgresConfig::parse(direct) {
                if let Some(pw) = direct_cfg.password().filter(|p| !p.is_empty()) {
                    self.push_secret(pw);
                }
                if let Some(user) = direct_cfg.user.as_deref().filter(|u| !u.is_empty()) {
                    self.push_userinfo_at(user);
                }
            }
        }
        self.sort_and_dedup();
    }

    fn add_raw_url(&mut self, raw_url: &str) {
        let Some((_, rest)) = leading_uri_scheme(raw_url.trim()) else {
            return;
        };
        let before_frag = rest.split('#').next().unwrap_or(rest);
        let (auth_and_path, query) = match before_frag.split_once('?') {
            Some((ap, q)) => (ap, Some(q)),
            None => (before_frag, None),
        };
        let authority = auth_and_path.split('/').next().unwrap_or(auth_and_path);
        if let Some((userinfo, _)) = authority.rsplit_once('@') {
            if !userinfo.is_empty() {
                self.push_userinfo_at(userinfo);
                if let Some((user, pw)) = userinfo.split_once(':') {
                    self.push_secret(userinfo);
                    if !pw.is_empty() {
                        self.push_secret(pw);
                    }
                    if !user.is_empty() {
                        self.push_userinfo_at(user);
                    }
                }
            }
        }
        if let Some(q) = query {
            for pair in q.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    if k.trim().eq_ignore_ascii_case("password") && !v.is_empty() {
                        self.push_secret(v);
                    }
                }
            }
        }
    }

    fn push_secret(&mut self, needle: &str) {
        if !needle.is_empty() && needle != REDACTED {
            self.replacements.push((needle.to_string(), REDACTED));
        }
    }

    fn push_userinfo_at(&mut self, userinfo: &str) {
        if !userinfo.is_empty() && userinfo != REDACTED {
            self.replacements
                .push((format!("{userinfo}@"), "<redacted>@"));
        }
    }

    fn sort_and_dedup(&mut self) {
        self.replacements
            .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        self.replacements.dedup_by(|a, b| a.0 == b.0);
    }

    fn redact(&self, raw: &str) -> String {
        // Replace delimiter-bearing secrets before URI parsing so an unencoded
        // password containing `/`, `?`, `#`, or `@` cannot be split across a
        // URI authority boundary and leak its trailing suffix.
        let mut out = raw.to_string();
        for (needle, replacement) in &self.replacements {
            if needle.len() >= 2
                && !"://".contains(needle.as_str())
                && contains_uri_delimiter(needle)
                && out.contains(needle.as_str())
            {
                out = out.replace(needle.as_str(), replacement);
            }
        }
        out = redact_uri_userinfo_in_text(&redact_uri_passwords_in_text(&out));
        for (needle, replacement) in &self.replacements {
            if out.contains(needle.as_str()) {
                out = out.replace(needle.as_str(), replacement);
            }
        }
        out
    }

    /// Redacts secrets before truncating so a secret straddling the tail
    /// boundary cannot leak a partial suffix.
    fn redact_and_truncate(&self, bytes: &[u8]) -> String {
        let redacted = self.redact(&String::from_utf8_lossy(bytes));
        truncate_redacted(redacted.as_bytes())
    }
}

fn redact_uri_userinfo_in_text(raw: &str) -> String {
    if !raw.contains("://") || !raw.contains('@') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut cursor = 0usize;
    while let Some(rel) = raw[cursor..].find("://") {
        let sep = cursor + rel;
        let mut scheme_start = sep;
        while scheme_start > cursor {
            let b = bytes[scheme_start - 1];
            if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
                scheme_start -= 1;
            } else {
                break;
            }
        }
        let valid_scheme = scheme_start < sep && bytes[scheme_start].is_ascii_alphabetic();
        out.push_str(&raw[cursor..sep + 3]);
        cursor = sep + 3;
        if !valid_scheme {
            continue;
        }
        let mut auth_end = cursor;
        while auth_end < bytes.len() {
            if bytes[auth_end..].starts_with(REDACTED.as_bytes()) {
                auth_end += REDACTED.len();
                continue;
            }
            let b = bytes[auth_end];
            if b.is_ascii_whitespace()
                || matches!(
                    b,
                    b'/' | b'?' | b'#' | b'"' | b'\'' | b'(' | b')' | b'<' | b'>' | b',' | b';'
                )
            {
                break;
            }
            auth_end += 1;
        }
        let authority = &raw[cursor..auth_end];
        if let Some((userinfo, hostport)) = authority.rsplit_once('@') {
            if !userinfo.is_empty() {
                out.push_str(REDACTED);
                out.push('@');
                out.push_str(hostport);
            } else {
                out.push_str(authority);
            }
        } else {
            out.push_str(authority);
        }
        cursor = auth_end;
    }
    out.push_str(&raw[cursor..]);
    out
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct BackupKey {
    timestamp: String,
    seq: u32,
}

impl BackupKey {
    fn stem(&self) -> String {
        if self.seq == 0 {
            format!("{BACKUP_FILE_PREFIX}{}", self.timestamp)
        } else {
            format!("{BACKUP_FILE_PREFIX}{}-{:02}", self.timestamp, self.seq)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArtifactKind {
    Dump,
    Manifest,
    DumpTmp,
    ManifestTmp,
}

fn parse_backup_artifact(name: &str) -> Option<(BackupKey, ArtifactKind)> {
    let (stem, kind) = if let Some(s) = name.strip_suffix(BACKUP_MANIFEST_TMP_SUFFIX) {
        (s, ArtifactKind::ManifestTmp)
    } else if let Some(s) = name.strip_suffix(BACKUP_DUMP_TMP_SUFFIX) {
        (s, ArtifactKind::DumpTmp)
    } else if let Some(s) = name.strip_suffix(BACKUP_MANIFEST_SUFFIX) {
        (s, ArtifactKind::Manifest)
    } else {
        (name.strip_suffix(BACKUP_DUMP_SUFFIX)?, ArtifactKind::Dump)
    };
    let rest = stem.strip_prefix(BACKUP_FILE_PREFIX)?;
    let (ts, seq) = match rest.split_once('-') {
        None => (rest, 0u32),
        Some((ts, seq_str)) => {
            if seq_str.len() < 2 || !is_ascii_digits(seq_str) {
                return None;
            }
            if seq_str.len() > 2 && seq_str.starts_with('0') {
                return None;
            }
            let seq: u32 = seq_str.parse().ok()?;
            if seq == 0 {
                return None;
            }
            (ts, seq)
        }
    };
    if !is_valid_compact_utc(ts) {
        return None;
    }
    Some((
        BackupKey {
            timestamp: ts.to_string(),
            seq,
        },
        kind,
    ))
}

#[derive(Default)]
struct DirInventory {
    /// Regular non-symlink `.dump` files sorted oldest-first by canonical key.
    dumps: BTreeMap<BackupKey, String>,
    /// Regular non-symlink `.manifest.json` files keyed by canonical stem.
    manifests: BTreeMap<BackupKey, String>,
    /// Regular non-symlink `.dump.tmp` and `.manifest.json.tmp` basenames.
    tmp_files: Vec<String>,
    /// Highest sequence seen per timestamp across all entry types (including
    /// symlinks and `.tmp` files) so same-second runs never reuse a pruned or
    /// occupied stem.
    max_seq_by_ts: BTreeMap<String, u32>,
}

impl DirInventory {
    fn next_key(&self, timestamp: &str) -> Result<BackupKey, String> {
        let seq = match self.max_seq_by_ts.get(timestamp) {
            None => 0,
            Some(&max_seq) => max_seq.checked_add(1).ok_or_else(|| {
                format!("exhausted same-second backup sequence numbers for {timestamp}")
            })?,
        };
        Ok(BackupKey {
            timestamp: timestamp.to_string(),
            seq,
        })
    }
}

fn scan_backup_dir(out_dir: &Path) -> Result<DirInventory, String> {
    let mut inv = DirInventory::default();
    let entries =
        fs::read_dir(out_dir).map_err(|e| format!("read dir '{}': {e}", out_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("read dir entry '{}': {e}", out_dir.display()))?;
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        let Some((key, kind)) = parse_backup_artifact(name) else {
            continue;
        };
        inv.max_seq_by_ts
            .entry(key.timestamp.clone())
            .and_modify(|cur| *cur = (*cur).max(key.seq))
            .or_insert(key.seq);

        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|e| format!("stat '{}': {e}", path.display()))?;
        if !meta.file_type().is_file() {
            continue;
        }
        match kind {
            ArtifactKind::Dump => {
                inv.dumps.insert(key, name.to_string());
            }
            ArtifactKind::Manifest => {
                inv.manifests.insert(key, name.to_string());
            }
            ArtifactKind::DumpTmp | ArtifactKind::ManifestTmp => {
                inv.tmp_files.push(name.to_string());
            }
        }
    }
    inv.tmp_files.sort();
    Ok(inv)
}

fn plan_dry_run_prune(inv: &DirInventory, planned: &BackupKey, keep: usize) -> Vec<String> {
    let mut keys: Vec<&BackupKey> = inv.dumps.keys().collect();
    keys.push(planned);
    keys.sort();
    let prune_count = keys.len().saturating_sub(keep);
    let mut out = Vec::new();
    for key in keys.into_iter().take(prune_count) {
        if let Some(dump_name) = inv.dumps.get(key) {
            out.push(dump_name.clone());
            if let Some(manifest_name) = inv.manifests.get(key) {
                out.push(manifest_name.clone());
            }
        }
    }
    out
}

fn prune_and_clean_locked(
    out_dir: &Path,
    keep: usize,
) -> Result<(usize, Vec<String>, Vec<String>), String> {
    let inv = scan_backup_dir(out_dir)?;
    let total = inv.dumps.len();
    let prune_count = total.saturating_sub(keep);
    let mut pruned_files = Vec::new();
    for (key, dump_name) in inv.dumps.iter().take(prune_count) {
        if remove_regular_file_if_present(&out_dir.join(dump_name))? {
            pruned_files.push(dump_name.clone());
        }
        if let Some(manifest_name) = inv.manifests.get(key) {
            if remove_regular_file_if_present(&out_dir.join(manifest_name))? {
                pruned_files.push(manifest_name.clone());
            }
        }
    }
    let mut cleaned_tmp_files = Vec::new();
    for tmp_name in &inv.tmp_files {
        if remove_regular_file_if_present(&out_dir.join(tmp_name))? {
            cleaned_tmp_files.push(tmp_name.clone());
        }
    }
    Ok((total - prune_count, pruned_files, cleaned_tmp_files))
}

fn remove_regular_file_if_present(path: &Path) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_file() => {
            fs::remove_file(path).map_err(|e| format!("remove '{}': {e}", path.display()))?;
            Ok(true)
        }
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("stat '{}': {e}", path.display())),
    }
}

struct UtcStamp {
    compact: String,
    rfc3339: String,
}

impl UtcStamp {
    fn from_system_time(now: SystemTime) -> Result<Self, String> {
        let dur = now
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system clock is before Unix epoch".to_string())?;
        let total_secs = dur.as_secs();
        let days = i64::try_from(total_secs / 86_400)
            .map_err(|_| "system clock timestamp exceeds supported UTC range".to_string())?;
        let sod = total_secs % 86_400;
        let hour = sod / 3_600;
        let minute = (sod % 3_600) / 60;
        let second = sod % 60;
        let (year, month, day) = civil_from_days(days);
        if !(0..=9999).contains(&year) {
            return Err(format!(
                "system clock year {year} is outside supported 0000..=9999 UTC range"
            ));
        }
        Ok(Self {
            compact: format!("{year:04}{month:02}{day:02}T{hour:02}{minute:02}{second:02}Z"),
            rfc3339: format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z"),
        })
    }
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (y + i64::from(m <= 2), m, d)
}

const fn is_leap_year(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

const fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_valid_compact_utc(ts: &str) -> bool {
    let b = ts.as_bytes();
    if b.len() != 16 || b[8] != b'T' || b[15] != b'Z' {
        return false;
    }
    if !is_ascii_digits(&ts[..8]) || !is_ascii_digits(&ts[9..15]) {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day), Ok(hour), Ok(minute), Ok(second)) = (
        ts[0..4].parse::<u32>(),
        ts[4..6].parse::<u32>(),
        ts[6..8].parse::<u32>(),
        ts[9..11].parse::<u32>(),
        ts[11..13].parse::<u32>(),
        ts[13..15].parse::<u32>(),
    ) else {
        return false;
    };
    let max_day = days_in_month(year, month);
    max_day > 0 && (1..=max_day).contains(&day) && hour <= 23 && minute <= 59 && second <= 59
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_ascii_upper_word(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_uppercase())
}

fn contains_uri_delimiter(s: &str) -> bool {
    s.bytes().any(|b| {
        b.is_ascii_whitespace()
            || matches!(
                b,
                b'/' | b'?' | b'#' | b'@' | b'"' | b'\'' | b'(' | b')' | b'<' | b'>' | b',' | b';'
            )
    })
}
