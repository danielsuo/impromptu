//! Out-of-process `impromptu-postgres-store` `core::rpc` v1 stdio plugin and streaming
//! `mirror` CLI entrypoint.

use clap::{Args, Parser, Subcommand};
use impromptu_core::plugin::parse_config_cli_arg;
use impromptu_postgres_store::{
    mirror_sqlite_to_postgres_with_opener, resolve_mirror_target_config, run_cutover, run_rollback,
    run_stdio_pg_driver_server, run_stdio_postgres_store_server_with_options, CutoverConfigPatch,
    CutoverOptions, MirrorOptions, MirrorReport, MirrorTargetArgs, PostgresBackend,
    PostgresStoreOptions, RollbackMode, RollbackOptions, ServiceLifecycle,
    DEFAULT_MIRROR_BATCH_SIZE, MAX_MIRROR_BATCH_SIZE,
};
use impromptu_store::{redact_uri_passwords_in_text, write_store_export_ndjson, RpcStoreOpener};
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::ExitCode;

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
            "mirror" | "export-ndjson" | "driver" | "cutover" | "rollback" | "-h" | "--help"
            | "help" => return true,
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
    let opener = RpcStoreOpener::from_config_path(config.as_deref())?;
    let target = PostgresBackend::open(cfg.with_listen_enabled(false))?;
    let opts = MirrorOptions {
        dry_run: args.dry_run,
        redact_secrets: args.redact_secrets,
        include_blobs: args.include_blobs,
        batch_size: args.batch_size,
        extra_tables: Vec::new(),
        emit_progress: true,
    };
    let report =
        mirror_sqlite_to_postgres_with_opener(&args.source_store, &opener, &target, &opts)?;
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

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> ExitCode {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if should_parse_cli(&raw_args) {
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
            None => {}
        }
    }

    let config_path = parse_config_cli_arg(raw_args);
    let opts = PostgresStoreOptions::from_process_env().with_config_path(config_path);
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

    #[test]
    fn cli_dispatch_parses_all_mirror_flags_and_maps_exit_codes() {
        assert!(!should_parse_cli(&[]));
        assert!(!should_parse_cli(&[
            "--config".into(),
            "/tmp/c.toml".into()
        ]));
        assert!(!should_parse_cli(&["--config=/tmp/c.toml".into()]));
        assert!(should_parse_cli(&["mirror".into()]));
        assert!(should_parse_cli(&["export-ndjson".into()]));
        assert!(should_parse_cli(&["driver".into()]));
        assert!(should_parse_cli(&["cutover".into()]));
        assert!(should_parse_cli(&["rollback".into()]));
        assert!(should_parse_cli(&[
            "--config".into(),
            "/tmp/c.toml".into(),
            "mirror".into(),
        ]));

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
}
