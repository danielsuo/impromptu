//! Out-of-process `impromptu-postgres-store` `core::rpc` v1 stdio plugin and streaming
//! `mirror` CLI entrypoint.

use clap::{Args, Parser, Subcommand};
use impromptu_core::plugin::parse_config_cli_arg;
use impromptu_postgres_store::{
    mirror_sqlite_to_postgres_with_opener, resolve_mirror_target_config,
    run_stdio_postgres_store_server_with_options, MirrorOptions, MirrorReport, MirrorTargetArgs,
    PostgresBackend, PostgresStoreOptions, DEFAULT_MIRROR_BATCH_SIZE, MAX_MIRROR_BATCH_SIZE,
};
use impromptu_store::{redact_uri_passwords_in_text, RpcStoreOpener};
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
            "mirror" | "-h" | "--help" | "help" => return true,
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
        if let Some(Command::Mirror(mirror_args)) = cli.command {
            let res = tokio::task::spawn_blocking(move || run_mirror(cli.config, mirror_args))
                .await
                .map_err(|e| format!("mirror worker panicked: {e}"))
                .and_then(|r| r);
            return mirror_exit_code(res, &mut std::io::stderr());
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
