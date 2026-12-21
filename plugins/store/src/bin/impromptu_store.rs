//! Standalone `impromptu-store` NDJSON `core::rpc` server binary (SQLite WAL + memory).

use impromptu_store::rpc_server::{
    run_stdio_store_server, run_unix_store_server, SharedStoreOpener, SqliteStoreOpener,
};
use std::path::PathBuf;
use std::sync::Arc;

fn parse_listen_arg() -> Result<Option<PathBuf>, String> {
    let mut args = std::env::args().skip(1);
    let mut listen: Option<PathBuf> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("Usage: impromptu-store [--listen <SOCKET_PATH>]");
                std::process::exit(0);
            }
            "--listen" => {
                let p = args.next().ok_or_else(|| "--listen requires a socket path".to_string())?;
                if p.trim().is_empty() {
                    return Err("--listen requires a non-empty socket path".into());
                }
                listen = Some(PathBuf::from(p));
            }
            other if other.starts_with("--listen=") => {
                let p = &other["--listen=".len()..];
                if p.trim().is_empty() {
                    return Err("--listen requires a non-empty socket path".into());
                }
                listen = Some(PathBuf::from(p));
            }
            other => return Err(format!("unknown argument '{other}' (use --help)")),
        }
    }
    Ok(listen)
}

fn main() {
    if impromptu_core::plugin::maybe_handle_build_info_flag(
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION"),
    ) {
        return;
    }
    let listen = match parse_listen_arg() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[store] {e}");
            std::process::exit(2);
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
    rt.block_on(async {
        let opener = Arc::new(SharedStoreOpener::new(SqliteStoreOpener));
        let res = match listen.as_deref() {
            Some(sock) => {
                run_unix_store_server("store", Some(env!("CARGO_PKG_VERSION")), opener, sock).await
            }
            None => run_stdio_store_server("store", Some(env!("CARGO_PKG_VERSION")), opener).await,
        };
        if let Err(e) = res {
            eprintln!("[store] {e}");
            std::process::exit(1);
        }
    });
}

