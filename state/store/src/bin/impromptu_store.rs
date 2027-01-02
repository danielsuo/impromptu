//! Standalone `impromptu-store` NDJSON `core::rpc` server binary (SQLite WAL + memory),
//! plus WAL-safe `backup` and lossless `import-ndjson` offline migration helpers.

use impromptu_store::rpc_server::{
    run_stdio_store_server, run_unix_store_server, SharedStoreOpener, SqliteStoreOpener,
};
use impromptu_store::{
    backup_sqlite_store, import_export_ndjson_to_sqlite, redact_uri_passwords_in_text,
};
use std::io::BufReader;
use std::path::PathBuf;
use std::sync::Arc;

enum Mode {
    Serve(Option<PathBuf>),
    Backup { source: PathBuf, dest: PathBuf, json: bool },
    ImportNdjson { dest: PathBuf, include_blobs: bool, json: bool },
    SeedOwner { dest: PathBuf, owner: String },
}

fn print_usage() {
    println!(
        "Usage:\n  \
         impromptu-store [--listen <SOCKET_PATH>]\n  \
         impromptu-store backup --source <PATH> --dest <PATH> [--json]\n  \
         impromptu-store import-ndjson --dest <PATH> [--include-blobs] [--json]\n  \
         impromptu-store seed-owner --dest <PATH> --owner <PRINCIPAL>"
    );
}

fn take_nonempty(flag: &str, val: Option<String>) -> Result<PathBuf, String> {
    let p = val.ok_or_else(|| format!("{flag} requires a path"))?;
    if p.trim().is_empty() {
        return Err(format!("{flag} requires a non-empty path"));
    }
    Ok(PathBuf::from(p))
}

fn parse_mode() -> Result<Mode, String> {
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("backup") => {
            args.next();
            let (mut source, mut dest, mut json) = (None, None, false);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage();
                        std::process::exit(0);
                    }
                    "--source" => source = Some(take_nonempty("--source", args.next())?),
                    "--dest" => dest = Some(take_nonempty("--dest", args.next())?),
                    "--json" => json = true,
                    other => return Err(format!("unknown backup argument '{other}' (use --help)")),
                }
            }
            Ok(Mode::Backup {
                source: source.ok_or_else(|| "backup requires --source <PATH>".to_string())?,
                dest: dest.ok_or_else(|| "backup requires --dest <PATH>".to_string())?,
                json,
            })
        }
        Some("import-ndjson") => {
            args.next();
            let (mut dest, mut include_blobs, mut json) = (None, false, false);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage();
                        std::process::exit(0);
                    }
                    "--dest" => dest = Some(take_nonempty("--dest", args.next())?),
                    "--include-blobs" => include_blobs = true,
                    "--json" => json = true,
                    other => {
                        return Err(format!(
                            "unknown import-ndjson argument '{other}' (use --help)"
                        ));
                    }
                }
            }
            Ok(Mode::ImportNdjson {
                dest: dest.ok_or_else(|| "import-ndjson requires --dest <PATH>".to_string())?,
                include_blobs,
                json,
            })
        }
        Some("seed-owner") => {
            args.next();
            let (mut dest, mut owner) = (None, None);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage();
                        std::process::exit(0);
                    }
                    "--dest" => dest = Some(take_nonempty("--dest", args.next())?),
                    "--owner" => {
                        let v = args.next().ok_or_else(|| "--owner requires a principal".to_string())?;
                        if v.trim().is_empty() {
                            return Err("--owner requires a non-empty principal".to_string());
                        }
                        owner = Some(v);
                    }
                    other => {
                        return Err(format!("unknown seed-owner argument '{other}' (use --help)"));
                    }
                }
            }
            Ok(Mode::SeedOwner {
                dest: dest.ok_or_else(|| "seed-owner requires --dest <PATH>".to_string())?,
                owner: owner.ok_or_else(|| "seed-owner requires --owner <PRINCIPAL>".to_string())?,
            })
        }
        _ => {
            let mut listen: Option<PathBuf> = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_usage();
                        std::process::exit(0);
                    }
                    "--listen" => {
                        listen = Some(take_nonempty("--listen", args.next())?);
                    }
                    other if other.starts_with("--listen=") => {
                        let p = other["--listen=".len()..].to_string();
                        listen = Some(take_nonempty("--listen", Some(p))?);
                    }
                    other => return Err(format!("unknown argument '{other}' (use --help)")),
                }
            }
            Ok(Mode::Serve(listen))
        }
    }
}

fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    let mode = match parse_mode() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[store] {}", redact_uri_passwords_in_text(&e));
            std::process::exit(2);
        }
    };
    let listen = match mode {
        Mode::Serve(listen) => listen,
        Mode::Backup { source, dest, json } => match backup_sqlite_store(&source, &dest) {
            Ok(rep) => {
                if json {
                    println!("{}", serde_json::to_string(&rep).unwrap_or_else(|_| "{}".into()));
                } else {
                    println!(
                        "backup ok dest={} head_seq={} size_bytes={} sha256={}",
                        rep.dest, rep.head_seq, rep.size_bytes, rep.sha256
                    );
                }
                return;
            }
            Err(e) => {
                eprintln!("[store] backup failed: {}", redact_uri_passwords_in_text(&e));
                std::process::exit(1);
            }
        },
        Mode::ImportNdjson { dest, include_blobs, json } => {
            let stdin = std::io::stdin();
            let mut reader = BufReader::new(stdin.lock());
            match import_export_ndjson_to_sqlite(&mut reader, &dest, include_blobs) {
                Ok(rep) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string(&rep).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        println!(
                            "import parity_ok={} dest={} nodes={}/{} events={}/{} head_seq={}/{} blobs={}/{}",
                            rep.parity_ok,
                            rep.dest,
                            rep.imported_nodes,
                            rep.source_nodes,
                            rep.imported_events,
                            rep.source_events,
                            rep.head_seq,
                            rep.source_head_seq,
                            rep.imported_blobs,
                            rep.source_blobs
                        );
                    }
                    if !rep.parity_ok {
                        eprintln!("[store] import-ndjson: parity_ok=false");
                        std::process::exit(1);
                    }
                    return;
                }
                Err(e) => {
                    eprintln!(
                        "[store] import-ndjson failed: {}",
                        redact_uri_passwords_in_text(&e)
                    );
                    std::process::exit(1);
                }
            }
        }
        Mode::SeedOwner { dest, owner } => {
            let res = impromptu_store::SqliteBackend::open(&dest)
                .and_then(|b| impromptu_store::seed_store_owner(&b, &owner));
            if let Err(e) = res {
                eprintln!("[store] seed-owner failed: {}", redact_uri_passwords_in_text(&e));
                std::process::exit(1);
            }
            return;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(8)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("[store] failed to build runtime: {e}");
            std::process::exit(1);
        }
    };
    let res = rt.block_on(async {
        let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
        match listen.as_deref() {
            Some(sock) => {
                run_unix_store_server("store", Some(env!("CARGO_PKG_VERSION")), opener, sock).await
            }
            None => run_stdio_store_server("store", Some(env!("CARGO_PKG_VERSION")), opener).await,
        }
    });
    rt.shutdown_timeout(std::time::Duration::from_millis(400));
    if let Err(e) = res {
        eprintln!("[store] {e}");
        std::process::exit(1);
    }
}

