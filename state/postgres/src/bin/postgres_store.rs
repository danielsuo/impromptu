//! Out-of-process `impromptu-postgres-store` `core::rpc` v1 stdio plugin and streaming
//! `mirror` CLI entrypoint.

use clap::{Args, Parser, Subcommand};
use impromptu_core::state::redact_uri_passwords_in_text;
use impromptu_postgres_store::backup::{
    format_backup_report, run_backup, BackupDefaults, BackupOptions, BackupPostgresArgs,
};
use impromptu_core::state::write_store_export_ndjson;
use impromptu_postgres_store::{
    mirror_sqlite_to_postgres_with_config, resolve_mirror_target_config, run_cutover, run_rollback,
    run_stdio_pg_driver_server, run_stdio_postgres_store_server_with_options, CutoverConfigPatch,
    CutoverOptions, MirrorOptions, MirrorReport, MirrorTargetArgs, PostgresBackend,
    PostgresStoreOptions, RollbackMode, RollbackOptions, ServiceLifecycle,
    DEFAULT_MIRROR_BATCH_SIZE, MAX_MIRROR_BATCH_SIZE,
};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;

fn parse_config_cli_arg<I: IntoIterator<Item = String>>(args: I) -> Option<PathBuf> {
    let mut take_next = false;
    for arg in args.into_iter().skip(1) {
        if take_next {
            return Some(PathBuf::from(arg));
        }
        if arg == "--config" {
            take_next = true;
        } else if let Some(rest) = arg.strip_prefix("--config=").filter(|s| !s.is_empty()) {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

#[derive(Debug, Parser)]
#[command(
    name = "impromptu-postgres-store",
    about = "PostgreSQL StoreBackend core::rpc v1 stdio plugin and streaming mirror CLI"
)]
struct Cli {
    /// Optional path to config.toml containing [store.postgres].
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Stream a read-only SQLite store into PostgreSQL with watermarked parity verification.
    Mirror(MirrorCliArgs),
    /// Stream a quiesced PostgreSQL store as lossless `store/export` NDJSON on stdout.
    ExportNdjson(ExportCliArgs),
    /// Serve the private pooled `PgDriver` stdio bridge for hosts built without `postgres-client`.
    Driver,
    /// Atomically cut over a primary SQLite store to PostgreSQL with auto-rollback on failure.
    Cutover(Box<CutoverCliArgs>),
    /// Roll a cut-over deployment back to SQLite (lossless `reverse` or verified `snapshot`).
    Rollback(Box<RollbackCliArgs>),
    /// Run a locked, verified `pg_dump` backup with post-verification retention pruning.
    Backup(BackupCliArgs),
}

#[derive(Debug, Args)]
struct ExportCliArgs {
    /// Source PostgreSQL URI without an embedded password (prefer IMP_POSTGRES_URL for secrets).
    #[arg(long)]
    target: Option<String>,
    /// Override logical tenant scope.
    #[arg(long)]
    scope: Option<String>,
    /// Override PostgreSQL schema.
    #[arg(long)]
    schema: Option<String>,
    /// Optional unpooled direct PostgreSQL URI without an embedded password.
    #[arg(long)]
    direct_url: Option<String>,
    /// Cursor page size (1..=5000).
    #[arg(long, default_value_t = DEFAULT_MIRROR_BATCH_SIZE, value_parser = parse_batch_size)]
    batch_size: usize,
    /// Also emit base64-encoded `blobs/` payloads verified by SHA-256.
    #[arg(long)]
    include_blobs: bool,
}

#[derive(Debug, Args)]
struct CutoverCliArgs {
    /// Primary SQLite database path to back up and mirror.
    #[arg(long)]
    source_store: PathBuf,
    /// Strict `0600` env file containing `IMP_POSTGRES_URL` (and optional `IMP_POSTGRES_*`).
    #[arg(long)]
    env_file: PathBuf,
    /// Fresh `0700` directory storing `store.db.bak`, `blobs.bak/`, `config.toml.bak`, and `manifest.json`.
    #[arg(long)]
    backup_dir: PathBuf,
    #[arg(long)]
    schema: Option<String>,
    #[arg(long)]
    scope: Option<String>,
    #[arg(long)]
    sslmode: Option<String>,
    #[arg(long)]
    sslrootcert: Option<String>,
    #[arg(long)]
    channel_binding: Option<String>,
    #[arg(long)]
    stmt_cache: Option<usize>,
    #[arg(long)]
    max_connections: Option<usize>,
    #[arg(long)]
    listen: Option<bool>,
    #[arg(long)]
    poll_ms: Option<u64>,
    /// Repeatable top-level TOML section whose stale local `store_path` should be removed.
    #[arg(long)]
    strip_store_path_section: Vec<String>,
    /// `systemd --user` unit managing the Impromptu service.
    #[arg(long)]
    service_unit: Option<String>,
    /// Optional `systemd --user` unit managing a local PostgreSQL server.
    #[arg(long)]
    pg_unit: Option<String>,
    /// Optional shell command executed before stopping the service (e.g. pause dispatch / drain).
    #[arg(long)]
    quiesce_cmd: Option<String>,
    /// Explicit shell command to stop the service.
    #[arg(long)]
    stop_cmd: Option<String>,
    /// Explicit shell command to start the service.
    #[arg(long)]
    start_cmd: Option<String>,
    /// Post-cutover smoke verification command (required unless `--offline`).
    #[arg(long)]
    smoke_cmd: Option<String>,
    /// Run without stopping/starting a service (caller guarantees quiescence).
    #[arg(long)]
    offline: bool,
    /// Leave the source SQLite file writable instead of freezing it to `0400` after cutover.
    #[arg(long)]
    no_freeze_sqlite: bool,
    #[arg(long, default_value_t = DEFAULT_MIRROR_BATCH_SIZE, value_parser = parse_batch_size)]
    batch_size: usize,
    #[arg(long)]
    pg_store_bin: Option<PathBuf>,
    #[arg(long)]
    sqlite_store_bin: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct RollbackCliArgs {
    /// Cutover backup directory containing `manifest.json`.
    #[arg(long)]
    backup_dir: PathBuf,
    /// Rollback mode: `reverse` (lossless Postgres -> SQLite) or `snapshot` (pre-cutover backup).
    #[arg(long, value_enum, default_value_t = RollbackMode::Reverse)]
    mode: RollbackMode,
    /// Optional override for the strict `0600` Postgres env file (defaults to manifest entry).
    #[arg(long)]
    env_file: Option<PathBuf>,
    #[arg(long)]
    service_unit: Option<String>,
    #[arg(long)]
    stop_cmd: Option<String>,
    #[arg(long)]
    start_cmd: Option<String>,
    #[arg(long)]
    smoke_cmd: Option<String>,
    #[arg(long)]
    offline: bool,
    #[arg(long, default_value_t = DEFAULT_MIRROR_BATCH_SIZE, value_parser = parse_batch_size)]
    batch_size: usize,
    #[arg(long)]
    pg_store_bin: Option<PathBuf>,
    #[arg(long)]
    sqlite_store_bin: Option<PathBuf>,
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct BackupCliArgs {
    #[command(flatten)]
    args: BackupPostgresArgs,
    /// Print the BackupReport as single-line JSON on stdout.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct MirrorCliArgs {
    /// Source SQLite database path (or sqlite:// path), opened strictly read-only via RPC.
    #[arg(long)]
    source_store: PathBuf,

    /// Target PostgreSQL URI without an embedded password (prefer IMP_POSTGRES_URL for secrets).
    #[arg(long)]
    target: Option<String>,

    /// Override logical tenant scope (defaults to URI / IMP_POSTGRES_SCOPE / [store.postgres]).
    #[arg(long)]
    scope: Option<String>,

    /// Override PostgreSQL schema (defaults to URI / IMP_POSTGRES_SCHEMA / [store.postgres]).
    #[arg(long)]
    schema: Option<String>,

    /// Optional unpooled direct PostgreSQL URI without an embedded password (prefer
    /// IMP_POSTGRES_DIRECT_URL for secrets).
    #[arg(long)]
    direct_url: Option<String>,

    /// Cursor page and write batch size (1..=5000).
    #[arg(long, default_value_t = DEFAULT_MIRROR_BATCH_SIZE, value_parser = parse_batch_size)]
    batch_size: usize,

    /// Compare source and target without writing rows or advancing the mirror watermark.
    #[arg(long)]
    dry_run: bool,

    /// Scrub secrets and URI passwords from node bodies, event payloads, and non-PK ORM text/JSON.
    #[arg(long)]
    redact_secrets: bool,

    /// Also mirror regular files under the source store's `blobs/` directory.
    #[arg(long)]
    include_blobs: bool,

    /// Print the MirrorReport as pure JSON on stdout (progress remains on stderr).
    #[arg(long)]
    json: bool,
}

fn parse_batch_size(raw: &str) -> Result<usize, String> {
    let n: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("invalid --batch-size '{raw}' (expected integer)"))?;
    if n == 0 || n > MAX_MIRROR_BATCH_SIZE {
        return Err(format!(
            "--batch-size must be in 1..={MAX_MIRROR_BATCH_SIZE} (got {n})"
        ));
    }
    Ok(n)
}

fn should_parse_cli(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--config" => i += 2,
            a if a.starts_with("--config=") => i += 1,
            "mirror" | "export-ndjson" | "driver" | "cutover" | "rollback" | "backup" | "-h"
            | "--help" | "help" => return true,
            _ => return false,
        }
    }
    false
}

fn print_human_report(r: &MirrorReport) {
    println!(
        "mirror parity_ok={} target={} source={} incremental={} dry_run={} redact_secrets={} \
         nodes={}/{} deleted_nodes={}/{} tag_entries={}/{} edges={}/{} events={}/{} \
         head_seq={}/{} floor_seq={}/{} after_cursor={}/{} blobs={}/{} tables={} nul_sanitized={}",
        r.parity_ok,
        r.target,
        r.source_kind,
        r.incremental,
        r.dry_run,
        r.redact_secrets,
        r.mirrored_nodes,
        r.source_nodes,
        r.mirrored_deleted_nodes,
        r.source_deleted_nodes,
        r.mirrored_node_tag_entries,
        r.source_node_tag_entries,
        r.edges,
        r.source_edges,
        r.mirrored_events,
        r.source_events,
        r.events_seq,
        r.source_events_seq,
        r.events_floor_seq,
        r.source_events_floor_seq,
        r.after_cursor,
        r.source_after_cursor,
        r.mirrored_blobs,
        r.source_blobs,
        r.tables.len(),
        r.nul_sanitized.total,
    );
}

fn run_mirror(config: Option<PathBuf>, args: MirrorCliArgs) -> Result<bool, String> {
    let cfg = resolve_mirror_target_config(
        PostgresStoreOptions::from_process_env(),
        &MirrorTargetArgs {
            target: args.target,
            config: config.clone(),
            scope: args.scope,
            schema: args.schema,
            direct_url: args.direct_url,
        },
    )?;
    let target = PostgresBackend::open(cfg.with_listen_enabled(false))?;
    let opts = MirrorOptions {
        dry_run: args.dry_run,
        redact_secrets: args.redact_secrets,
        include_blobs: args.include_blobs,
        batch_size: args.batch_size,
        extra_tables: Vec::new(),
        emit_progress: true,
        ..Default::default()
    };
    let report = mirror_sqlite_to_postgres_with_config(
        &args.source_store,
        None,
        config.as_deref(),
        &target,
        &opts,
    )?;
    emit_mirror_report(&report, args.json)
}

fn run_export(config: Option<PathBuf>, args: ExportCliArgs) -> Result<(), String> {
    let cfg = resolve_mirror_target_config(
        PostgresStoreOptions::from_process_env(),
        &MirrorTargetArgs {
            target: args.target,
            config,
            scope: args.scope,
            schema: args.schema,
            direct_url: args.direct_url,
        },
    )?;
    let backend = PostgresBackend::open(cfg.with_listen_enabled(false))?;
    let stdout = std::io::stdout();
    let mut writer = BufWriter::with_capacity(64 * 1024, stdout.lock());
    write_store_export_ndjson(&backend, args.batch_size, args.include_blobs, &mut writer)
        .map(|_| ())
}

fn run_cutover_cli(config: Option<PathBuf>, args: CutoverCliArgs) -> Result<bool, String> {
    let config_path = config.ok_or_else(|| "cutover requires --config <PATH>".to_string())?;
    let rep = run_cutover(&CutoverOptions {
        source_store: args.source_store,
        config_path,
        env_file: args.env_file,
        backup_dir: args.backup_dir,
        patch: CutoverConfigPatch {
            schema: args.schema,
            scope: args.scope,
            sslmode: args.sslmode,
            sslrootcert: args.sslrootcert,
            channel_binding: args.channel_binding,
            statement_cache_capacity: args.stmt_cache,
            max_connections: args.max_connections,
            listen: args.listen,
            poll_ms: args.poll_ms,
            strip_store_path_sections: args.strip_store_path_section,
        },
        lifecycle: ServiceLifecycle {
            service_unit: args.service_unit,
            pg_unit: args.pg_unit,
            quiesce_cmd: args.quiesce_cmd,
            stop_cmd: args.stop_cmd,
            start_cmd: args.start_cmd,
            smoke_cmd: args.smoke_cmd,
            offline: args.offline,
        },
        batch_size: args.batch_size,
        freeze_sqlite: !args.no_freeze_sqlite,
        pg_store_bin: args.pg_store_bin,
        sqlite_store_bin: args.sqlite_store_bin,
    })?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&rep).map_err(|e| format!("serialize cutover report: {e}"))?
        );
    } else {
        println!(
            "cutover ok={} status={} target={} backup_head_seq={} mirrored_head_seq={:?} parity_ok={} blobs={} rolled_back={} backup_dir={}",
            rep.ok,
            rep.status,
            rep.target,
            rep.backup_head_seq,
            rep.mirrored_head_seq,
            rep.parity_ok,
            rep.mirrored_blobs,
            rep.rolled_back,
            rep.backup_dir
        );
        if let Some(ref err) = rep.error {
            eprintln!("impromptu-postgres-store cutover: {err}");
        }
    }
    Ok(rep.ok)
}

fn run_rollback_cli(args: RollbackCliArgs) -> Result<bool, String> {
    let rep = run_rollback(&RollbackOptions {
        backup_dir: args.backup_dir,
        mode: args.mode,
        env_file: args.env_file,
        lifecycle: ServiceLifecycle {
            service_unit: args.service_unit,
            stop_cmd: args.stop_cmd,
            start_cmd: args.start_cmd,
            smoke_cmd: args.smoke_cmd,
            offline: args.offline,
            ..ServiceLifecycle::default()
        },
        batch_size: args.batch_size,
        pg_store_bin: args.pg_store_bin,
        sqlite_store_bin: args.sqlite_store_bin,
    })?;
    if args.json {
        println!(
            "{}",
            serde_json::to_string(&rep).map_err(|e| format!("serialize rollback report: {e}"))?
        );
    } else {
        println!(
            "rollback ok={} mode={:?} status={} store={} head_seq={} blobs={} parity_ok={}",
            rep.ok,
            rep.mode,
            rep.status,
            rep.restored_store,
            rep.restored_head_seq,
            rep.restored_blobs,
            rep.parity_ok
        );
        if let Some(ref err) = rep.error {
            eprintln!("impromptu-postgres-store rollback: {err}");
        }
    }
    Ok(rep.ok)
}

fn resolve_backup_cli_options(
    config: Option<PathBuf>,
    args: &BackupPostgresArgs,
) -> Result<BackupOptions, String> {
    let mut opts = args.resolve(&BackupDefaults::default())?;
    if let Some(config_path) = config {
        if config_path.as_os_str().is_empty() {
            return Err("--config must not be empty".to_string());
        }
        if !config_path.is_file() {
            return Err(format!("--config not found: '{}'", config_path.display()));
        }
        opts.config_path = Some(config_path);
    }
    Ok(opts)
}

fn run_backup_subcommand(config: Option<PathBuf>, args: BackupCliArgs) -> Result<(), String> {
    let opts = resolve_backup_cli_options(config, &args.args)?;
    let report = run_backup(&opts)?;
    println!("{}", format_backup_report(&report, args.json)?);
    Ok(())
}

fn emit_mirror_report(report: &MirrorReport, as_json: bool) -> Result<bool, String> {
    if as_json {
        let out = serde_json::to_string(report)
            .map_err(|e| format!("failed to serialize mirror report: {e}"))?;
        println!("{out}");
    } else {
        print_human_report(report);
    }
    Ok(report.parity_ok)
}

fn mirror_exit_code(res: Result<bool, String>, err_out: &mut impl std::io::Write) -> ExitCode {
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => {
            let _ = writeln!(err_out, "impromptu-postgres-store mirror: parity_ok=false");
            ExitCode::FAILURE
        }
        Err(err) => {
            let _ = writeln!(
                err_out,
                "impromptu-postgres-store mirror: {}",
                redact_uri_passwords_in_text(&err)
            );
            ExitCode::FAILURE
        }
    }
}

fn resolve_stdio_options<I>(argv: I, base_opts: PostgresStoreOptions) -> PostgresStoreOptions
where
    I: IntoIterator<Item = String>,
{
    let config_path = parse_config_cli_arg(argv);
    base_opts.with_config_path(config_path)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().collect();
    let raw_args = argv.get(1..).unwrap_or(&[]);
    if should_parse_cli(raw_args) {
        let cli = match Cli::try_parse() {
            Ok(c) => c,
            Err(err) => {
                let code = err.exit_code();
                let rendered = redact_uri_passwords_in_text(&err.to_string());
                if err.use_stderr() {
                    eprint!("{rendered}");
                } else {
                    print!("{rendered}");
                }
                return if code == 0 {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(u8::try_from(code).unwrap_or(2))
                };
            }
        };
        match cli.command {
            Some(Command::Mirror(mirror_args)) => {
                let res = tokio::task::spawn_blocking(move || run_mirror(cli.config, mirror_args))
                    .await
                    .map_err(|e| format!("mirror worker panicked: {e}"))
                    .and_then(|r| r);
                return mirror_exit_code(res, &mut std::io::stderr());
            }
            Some(Command::ExportNdjson(exp_args)) => {
                let res = tokio::task::spawn_blocking(move || run_export(cli.config, exp_args))
                    .await
                    .map_err(|e| format!("export worker panicked: {e}"))
                    .and_then(|r| r);
                return match res {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!(
                            "impromptu-postgres-store export-ndjson: {}",
                            redact_uri_passwords_in_text(&err)
                        );
                        ExitCode::FAILURE
                    }
                };
            }
            Some(Command::Driver) => {
                let code = match run_stdio_pg_driver_server().await {
                    Ok(()) => 0,
                    Err(err) => {
                        eprintln!(
                            "impromptu-postgres-store driver: {}",
                            redact_uri_passwords_in_text(&err)
                        );
                        1
                    }
                };
                // Exit promptly without waiting on tokio::io::stdin()'s parked read thread.
                std::process::exit(code);
            }
            Some(Command::Cutover(args)) => {
                let res = tokio::task::spawn_blocking(move || run_cutover_cli(cli.config, *args))
                    .await
                    .map_err(|e| format!("cutover worker panicked: {e}"))
                    .and_then(|r| r);
                return match res {
                    Ok(true) => ExitCode::SUCCESS,
                    Ok(false) => ExitCode::FAILURE,
                    Err(err) => {
                        eprintln!(
                            "impromptu-postgres-store cutover: {}",
                            redact_uri_passwords_in_text(&err)
                        );
                        ExitCode::FAILURE
                    }
                };
            }
            Some(Command::Rollback(args)) => {
                let res = tokio::task::spawn_blocking(move || run_rollback_cli(*args))
                    .await
                    .map_err(|e| format!("rollback worker panicked: {e}"))
                    .and_then(|r| r);
                return match res {
                    Ok(true) => ExitCode::SUCCESS,
                    Ok(false) => ExitCode::FAILURE,
                    Err(err) => {
                        eprintln!(
                            "impromptu-postgres-store rollback: {}",
                            redact_uri_passwords_in_text(&err)
                        );
                        ExitCode::FAILURE
                    }
                };
            }
            Some(Command::Backup(args)) => {
                let res =
                    tokio::task::spawn_blocking(move || run_backup_subcommand(cli.config, args))
                        .await
                        .map_err(|e| format!("backup worker panicked: {e}"))
                        .and_then(|r| r);
                return match res {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(err) => {
                        eprintln!(
                            "impromptu-postgres-store backup: {}",
                            redact_uri_passwords_in_text(&err)
                        );
                        ExitCode::FAILURE
                    }
                };
            }
            None => {}
        }
    }

    let opts = resolve_stdio_options(argv, PostgresStoreOptions::from_process_env());
    match run_stdio_postgres_store_server_with_options(opts).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!(
                "impromptu-postgres-store: {}",
                redact_uri_passwords_in_text(&err)
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use impromptu_postgres_store::{run_io_postgres_store_server, PostgresStoreOpener};
    use impromptu_core::state::StoreOpenParams;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct TempConfigFile {
        path: PathBuf,
    }

    impl TempConfigFile {
        fn write(contents: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "impromptu_pg_store_bin_test_{}_{}.toml",
                std::process::id(),
                seq
            ));
            std::fs::write(&path, contents).expect("write temp config.toml");
            Self { path }
        }
    }

    impl Drop for TempConfigFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn cli_dispatch_parses_all_mirror_flags_and_maps_exit_codes() {
        assert!(!should_parse_cli(&[]));
        assert!(!should_parse_cli(&[
            "--config".into(),
            "/tmp/c.toml".into()
        ]));
        assert!(!should_parse_cli(&["--config=/tmp/c.toml".into()]));
        assert!(!should_parse_cli(&["--config=".into()]));
        for sub in [
            "mirror",
            "export-ndjson",
            "driver",
            "cutover",
            "rollback",
            "backup",
        ] {
            assert!(should_parse_cli(&[sub.into()]));
            assert!(should_parse_cli(&[
                "--config".into(),
                "/tmp/c.toml".into(),
                sub.into(),
            ]));
            assert!(should_parse_cli(&[
                "--config=/tmp/c.toml".into(),
                sub.into(),
            ]));
        }

        let eq_cli =
            Cli::try_parse_from(["impromptu-postgres-store", "--config=/tmp/c.toml", "driver"])
                .unwrap();
        assert_eq!(eq_cli.config, Some(PathBuf::from("/tmp/c.toml")));
        assert!(matches!(eq_cli.command, Some(Command::Driver)));

        let cli = Cli::try_parse_from([
            "impromptu-postgres-store",
            "mirror",
            "--source-store",
            "/tmp/store.db",
            "--target",
            "postgresql://pg@/app?host=/var/run/postgresql",
            "--config",
            "/tmp/c.toml",
            "--scope",
            "s1",
            "--schema",
            "app",
            "--direct-url",
            "postgresql://pg@/app?host=/var/run/postgresql",
            "--batch-size",
            "250",
            "--dry-run",
            "--redact-secrets",
            "--include-blobs",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("/tmp/c.toml")));
        let Some(Command::Mirror(m)) = cli.command else {
            panic!("expected mirror subcommand");
        };
        assert_eq!(m.batch_size, 250);
        assert!(m.dry_run && m.redact_secrets && m.include_blobs && m.json);

        let mut buf = Vec::new();
        assert_eq!(mirror_exit_code(Ok(true), &mut buf), ExitCode::SUCCESS);
        assert!(buf.is_empty());

        assert_eq!(mirror_exit_code(Ok(false), &mut buf), ExitCode::FAILURE);
        assert!(String::from_utf8_lossy(&buf).contains("parity_ok=false"));

        buf.clear();
        assert_eq!(
            mirror_exit_code(
                Err("failed postgres://u:s3cr3t@db.example.com/app".into()),
                &mut buf
            ),
            ExitCode::FAILURE
        );
        let msg = String::from_utf8_lossy(&buf);
        assert!(!msg.contains("s3cr3t") && msg.contains("u:<redacted>@"));
    }

    #[test]
    fn backup_cli_dispatch_honors_global_config_and_requires_explicit_paths() {
        let cfg = TempConfigFile::write("[store.postgres]\nschema = \"bin_cfg_schema\"\n");
        let cfg_s = cfg.path.to_str().expect("utf-8 temp config path");
        let cfg_eq = format!("--config={cfg_s}");

        for argv in [
            vec![
                "impromptu-postgres-store",
                "--config",
                cfg_s,
                "backup",
                "--env-file",
                "/tmp/pg.env",
                "--pg-bin-dir",
                "/tmp/pg/bin",
                "--out-dir",
                "/tmp/pg/out",
                "--keep",
                "5",
                "--dry-run",
                "--json",
            ],
            vec![
                "impromptu-postgres-store",
                cfg_eq.as_str(),
                "backup",
                "--env-file",
                "/tmp/pg.env",
                "--pg-bin-dir",
                "/tmp/pg/bin",
                "--out-dir",
                "/tmp/pg/out",
                "--keep",
                "5",
                "--dry-run",
                "--json",
            ],
            vec![
                "impromptu-postgres-store",
                "backup",
                "--env-file",
                "/tmp/pg.env",
                "--config",
                cfg_s,
                "--pg-bin-dir",
                "/tmp/pg/bin",
                "--out-dir",
                "/tmp/pg/out",
                "--keep",
                "5",
                "--dry-run",
                "--json",
            ],
        ] {
            let cli = Cli::try_parse_from(&argv).expect("parse backup CLI");
            let Some(Command::Backup(b)) = cli.command else {
                panic!("expected backup subcommand for {argv:?}");
            };
            assert!(b.json);
            let opts = resolve_backup_cli_options(cli.config, &b.args).expect("resolve opts");
            assert_eq!(opts.env_file, PathBuf::from("/tmp/pg.env"));
            assert_eq!(opts.pg_bin_dir, PathBuf::from("/tmp/pg/bin"));
            assert_eq!(opts.out_dir, PathBuf::from("/tmp/pg/out"));
            assert_eq!(opts.config_path, Some(cfg.path.clone()));
            assert_eq!(opts.keep, 5);
            assert!(opts.dry_run);
        }

        // Omitting --config leaves config_path unset with default keep = 28 and json = false.
        let no_cfg = Cli::try_parse_from([
            "impromptu-postgres-store",
            "backup",
            "--env-file",
            "/tmp/pg.env",
            "--pg-bin-dir",
            "/tmp/pg/bin",
            "--out-dir",
            "/tmp/pg/out",
        ])
        .expect("parse backup without --config");
        let Some(Command::Backup(b)) = no_cfg.command else {
            panic!("expected backup subcommand");
        };
        assert!(!b.json);
        let opts = resolve_backup_cli_options(no_cfg.config, &b.args).expect("resolve opts");
        assert_eq!(opts.config_path, None);
        assert_eq!(opts.keep, 28);

        // Explicit empty or missing --config fails closed.
        assert!(resolve_backup_cli_options(Some(PathBuf::new()), &b.args)
            .unwrap_err()
            .contains("--config must not be empty"));
        assert!(
            resolve_backup_cli_options(Some(cfg.path.with_extension("missing")), &b.args)
                .unwrap_err()
                .contains("--config not found")
        );

        // No hardcoded host/version defaults: omitted path flags fail closed.
        let bare = Cli::try_parse_from(["impromptu-postgres-store", "backup"]).unwrap();
        let Some(Command::Backup(bare_b)) = bare.command else {
            panic!("expected backup subcommand");
        };
        assert!(resolve_backup_cli_options(None, &bare_b.args)
            .unwrap_err()
            .contains("--env-file is required"));
        assert!(
            Cli::try_parse_from(["impromptu-postgres-store", "backup", "--keep", "0"])
                .unwrap_err()
                .to_string()
                .contains("--keep must be >= 1")
        );

        // End-to-end dry-run confirms explicit --config supplies [store.postgres].schema
        // alongside an explicit --env-file and emits redacted single-line JSON.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            struct TempDirGuard(PathBuf);
            impl Drop for TempDirGuard {
                fn drop(&mut self) {
                    let _ = std::fs::remove_dir_all(&self.0);
                }
            }
            let dir = TempDirGuard(std::env::temp_dir().join(format!(
                "impromptu_pg_store_bin_backup_{}",
                std::process::id()
            )));
            let _ = std::fs::remove_dir_all(&dir.0);
            let bin_dir = dir.0.join("bin");
            std::fs::create_dir_all(&bin_dir).unwrap();
            for tool in ["pg_dump", "pg_restore"] {
                let p = bin_dir.join(tool);
                std::fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            let env_file = dir.0.join("postgres.env");
            std::fs::write(
                &env_file,
                "IMP_POSTGRES_URL=postgres://bin_user:bin_s3cr3t@127.0.0.1:5432/appdb\n",
            )
            .unwrap();
            std::fs::set_permissions(&env_file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let out_dir = dir.0.join("out");
            let cli = Cli::try_parse_from([
                "impromptu-postgres-store",
                "--config",
                cfg_s,
                "backup",
                "--env-file",
                env_file.to_str().unwrap(),
                "--pg-bin-dir",
                bin_dir.to_str().unwrap(),
                "--out-dir",
                out_dir.to_str().unwrap(),
                "--dry-run",
                "--json",
            ])
            .unwrap();
            let Some(Command::Backup(b)) = cli.command else {
                panic!("expected backup subcommand");
            };
            let opts = resolve_backup_cli_options(cli.config, &b.args).unwrap();
            let report = run_backup(&opts).unwrap();
            assert_eq!(report.expected_schema, "bin_cfg_schema");
            let rendered = format_backup_report(&report, b.json).unwrap();
            assert_eq!(rendered.lines().count(), 1);
            assert!(!rendered.contains("bin_s3cr3t") && !rendered.contains("bin_user"));
            assert!(!out_dir.exists());
        }
    }

    #[test]
    fn stdio_config_cli_arg_resolves_config_and_falls_back_to_env() {
        let cli_cfg = TempConfigFile::write(
            "[store.postgres]\n\
             target = \"postgres://127.0.0.1:5432/imp_stdio_cfg\"\n\
             schema = \"stdio_custom_schema\"\n\
             scope = \"stdio_cfg_scope\"\n",
        );
        let env_cfg = TempConfigFile::write(
            "[store.postgres]\n\
             target = \"postgres://127.0.0.1:5432/imp_env_fallback\"\n\
             schema = \"env_fallback_schema\"\n",
        );
        let empty_env = BTreeMap::new();
        let mut fallback_env = BTreeMap::new();
        fallback_env.insert(
            "IMP_CONFIG_PATH".to_string(),
            env_cfg.path.to_string_lossy().into_owned(),
        );
        let open_default = StoreOpenParams {
            target: "default".to_string(),
            ..Default::default()
        };

        // `--config <path>` as first CLI arg resolves `[store.postgres]` with empty env.
        let split_argv = vec![
            "impromptu-postgres-store".to_string(),
            "--config".to_string(),
            cli_cfg.path.to_string_lossy().into_owned(),
        ];
        assert!(!should_parse_cli(&split_argv[1..]));
        let split_opts = resolve_stdio_options(
            split_argv.clone(),
            PostgresStoreOptions::from_env_map(&empty_env),
        );
        assert_eq!(
            split_opts.config_path.as_deref(),
            Some(cli_cfg.path.as_path())
        );
        let split_resolved = split_opts.resolve_open_params(&open_default).unwrap();
        assert_eq!(split_resolved.dbname.as_deref(), Some("imp_stdio_cfg"));
        assert_eq!(split_resolved.pg_schema, "stdio_custom_schema");
        assert_eq!(split_resolved.scope, "stdio_cfg_scope");

        // `--config=<path>` as first CLI arg resolves `[store.postgres]` with empty env.
        let eq_argv = vec![
            "impromptu-postgres-store".to_string(),
            format!("--config={}", cli_cfg.path.display()),
        ];
        assert!(!should_parse_cli(&eq_argv[1..]));
        let eq_opts = resolve_stdio_options(
            eq_argv.clone(),
            PostgresStoreOptions::from_env_map(&empty_env),
        );
        assert_eq!(eq_opts.config_path.as_deref(), Some(cli_cfg.path.as_path()));
        let eq_resolved = eq_opts.resolve_open_params(&open_default).unwrap();
        assert_eq!(eq_resolved.dbname.as_deref(), Some("imp_stdio_cfg"));
        assert_eq!(eq_resolved.pg_schema, "stdio_custom_schema");
        assert_eq!(eq_resolved.scope, "stdio_cfg_scope");

        // Explicit CLI `--config` overrides `IMP_CONFIG_PATH`.
        let override_opts = resolve_stdio_options(
            split_argv,
            PostgresStoreOptions::from_env_map(&fallback_env),
        );
        assert_eq!(
            override_opts.config_path.as_deref(),
            Some(cli_cfg.path.as_path())
        );
        assert_eq!(
            override_opts
                .resolve_open_params(&open_default)
                .unwrap()
                .pg_schema,
            "stdio_custom_schema"
        );

        // Empty `--config=` returns None and falls back to `IMP_CONFIG_PATH`.
        let empty_eq_argv = vec![
            "impromptu-postgres-store".to_string(),
            "--config=".to_string(),
        ];
        assert!(!should_parse_cli(&empty_eq_argv[1..]));
        assert_eq!(
            resolve_stdio_options(
                empty_eq_argv.clone(),
                PostgresStoreOptions::from_env_map(&empty_env),
            )
            .config_path,
            None
        );
        let empty_eq_fallback = resolve_stdio_options(
            empty_eq_argv,
            PostgresStoreOptions::from_env_map(&fallback_env),
        );
        assert_eq!(
            empty_eq_fallback.config_path.as_deref(),
            Some(env_cfg.path.as_path())
        );
        assert_eq!(
            empty_eq_fallback
                .resolve_open_params(&open_default)
                .unwrap()
                .pg_schema,
            "env_fallback_schema"
        );

        // Omitted `--config` returns None when unset and falls back to `IMP_CONFIG_PATH`.
        let bare_argv = vec!["impromptu-postgres-store".to_string()];
        assert!(!should_parse_cli(&bare_argv[1..]));
        assert_eq!(
            resolve_stdio_options(
                bare_argv.clone(),
                PostgresStoreOptions::from_env_map(&empty_env),
            )
            .config_path,
            None
        );
        let bare_fallback =
            resolve_stdio_options(bare_argv, PostgresStoreOptions::from_env_map(&fallback_env));
        assert_eq!(
            bare_fallback.config_path.as_deref(),
            Some(env_cfg.path.as_path())
        );
        assert_eq!(
            bare_fallback
                .resolve_open_params(&open_default)
                .unwrap()
                .pg_schema,
            "env_fallback_schema"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stdio_rpc_server_reads_cli_config_on_store_open() {
        // Without `--config` being parsed, `[store.postgres].schema` is ignored and `store/open`
        // falls back to `public` (failing with connection refused instead of rejecting the schema).
        let cfg = TempConfigFile::write(
            "[store.postgres]\n\
             schema = \"bad-stdio-schema!\"\n",
        );
        let cases = [
            vec![
                "impromptu-postgres-store".to_string(),
                "--config".to_string(),
                cfg.path.to_string_lossy().into_owned(),
            ],
            vec![
                "impromptu-postgres-store".to_string(),
                format!("--config={}", cfg.path.display()),
            ],
        ];
        let empty_env = BTreeMap::new();
        for argv in cases {
            assert!(!should_parse_cli(&argv[1..]));
            let opts =
                resolve_stdio_options(argv.clone(), PostgresStoreOptions::from_env_map(&empty_env));
            let (server_io, client_io) = tokio::io::duplex(64 * 1024);
            let (sr, sw) = tokio::io::split(server_io);
            let (cr, mut cw) = tokio::io::split(client_io);
            let srv = tokio::spawn(async move {
                let opener = Arc::new(PostgresStoreOpener::new(opts));
                let _ = run_io_postgres_store_server(opener, &BTreeMap::new(), sr, sw).await;
            });

            let req = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "store/open",
                "params": { "target": "postgres://127.0.0.1:1/imp_stdio_rpc" }
            });
            cw.write_all(format!("{req}\n").as_bytes()).await.unwrap();
            let mut lines = BufReader::new(cr).lines();
            let line = tokio::time::timeout(Duration::from_secs(5), lines.next_line())
                .await
                .expect("timed out waiting for store/open response")
                .unwrap()
                .expect("expected JSON-RPC response line");
            let resp: serde_json::Value = serde_json::from_str(&line).unwrap();
            let err_msg = resp["error"]["message"]
                .as_str()
                .expect("expected InvalidParams error proving config file was read");
            assert!(
                err_msg.contains("bad-stdio-schema!"),
                "expected [store.postgres].schema sentinel in store/open error for argv={argv:?}, got: {err_msg}"
            );

            let shutdown = serde_json::json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "plugin/shutdown",
                "params": {}
            });
            let _ = cw.write_all(format!("{shutdown}\n").as_bytes()).await;
            drop(cw);
            drop(lines);
            let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
        }
    }
}
