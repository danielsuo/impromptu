//! Pure-Rust SQLite error-formatting, busy-retry, URI/path classification, and WAL pragma helpers
//! (0 `rusqlite`).

use std::path::{Path, PathBuf};
use std::time::Duration;

/// Default per-connection SQLite busy timeout (5 s) applied to both writer and pooled readers.
pub const SQLITE_BUSY_TIMEOUT_MS: u64 = 5_000;
/// Per-connection SQLite page-cache target in KiB (`-64000` = 64 MiB, allocated lazily).
pub const SQLITE_CACHE_SIZE_KIB: i64 = -64_000;
/// Per-connection memory-mapped I/O cap for file-backed SQLite stores (256 MiB).
pub const SQLITE_MMAP_SIZE_BYTES: u64 = 268_435_456;
/// Minimum WAL read-only connection pool capacity for file-backed WAL stores.
pub const SQLITE_READ_POOL_MIN_SIZE: usize = 4;
/// Maximum WAL read-only connection pool capacity for file-backed WAL stores.
pub const SQLITE_READ_POOL_MAX_SIZE: usize = 8;

/// Clamps host parallelism into the bounded WAL read-only pool range (`4..=8`).
pub fn sqlite_read_pool_size(parallelism: usize) -> usize {
    parallelism.clamp(SQLITE_READ_POOL_MIN_SIZE, SQLITE_READ_POOL_MAX_SIZE)
}

pub fn sq<E: std::fmt::Display>(op: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("sqlite {op}: {e}")
}

pub(crate) fn is_sqlite_busy(msg: &str) -> bool {
    let l = msg.to_ascii_lowercase();
    (l.contains("database") && (l.contains("is locked") || l.contains("is busy")))
        || l.contains("sqlite_busy")
        || l.contains("sqlite_locked")
}

pub(crate) fn retry_if<T, E>(
    mut op: impl FnMut() -> Result<T, E>,
    ok: impl Fn(&E) -> bool,
) -> Result<T, E> {
    for a in 0..39usize {
        match op() {
            Err(e) if ok(&e) => {
                std::thread::sleep(Duration::from_millis(10 + (((a + 1) as u64 * 7) % 25)));
            }
            r => return r,
        }
    }
    op()
}

pub fn retry_sqlite_busy<T>(op: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    retry_if(op, |e| is_sqlite_busy(e))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SqlitePathKind {
    Memory,
    File(PathBuf),
    MemoryUri(String),
    ReadOnlyUri {
        uri: String,
        db_path: Option<PathBuf>,
        immutable: bool,
    },
    ReadWriteUri {
        uri: String,
        db_path: Option<PathBuf>,
        create: bool,
    },
}

fn uri_param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name {
                return Some(v);
            }
        }
    }
    None
}

fn uri_bool(raw: &str) -> bool {
    let t = raw.trim();
    matches!(t.to_ascii_lowercase().as_str(), "yes" | "true" | "on")
        || t.as_bytes().first().is_some_and(|b| b.is_ascii_digit() && *b != b'0')
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_uri_path(hier: &str) -> Option<PathBuf> {
    let raw_path = if let Some(rest) = hier.strip_prefix("//") {
        if let Some(p) = rest.strip_prefix("localhost/") {
            format!("/{p}")
        } else if rest.starts_with('/') {
            rest.to_string()
        } else {
            return None;
        }
    } else {
        hier.to_string()
    };
    if raw_path.is_empty() {
        return None;
    }
    let bytes = raw_path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                let decoded = (hi << 4) | lo;
                if decoded == 0 {
                    return None;
                }
                out.push(decoded);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    #[cfg(unix)]
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(&out)))
    }
    #[cfg(not(unix))]
    {
        String::from_utf8(out).ok().map(PathBuf::from)
    }
}

pub(crate) fn classify_sqlite_path(path: Option<&Path>) -> SqlitePathKind {
    let Some(p) = path else {
        return SqlitePathKind::Memory;
    };
    if p.as_os_str().is_empty() || p == Path::new(":memory:") {
        return SqlitePathKind::Memory;
    }
    if let Some(s) = p.to_str() {
        if let Some(after_scheme) = s.strip_prefix("file:") {
            let no_frag = after_scheme.split('#').next().unwrap_or(after_scheme);
            let (hier, query) = match no_frag.split_once('?') {
                Some((h, q)) => (h, q),
                None => (no_frag, ""),
            };
            let mode = uri_param(query, "mode");
            let immutable = uri_param(query, "immutable").is_some_and(uri_bool);
            if hier == ":memory:" || mode == Some("memory") {
                return SqlitePathKind::MemoryUri(s.to_string());
            }
            let db_path = decode_uri_path(hier);
            if mode == Some("ro") || immutable {
                return SqlitePathKind::ReadOnlyUri { uri: s.to_string(), db_path, immutable };
            }
            let create = mode != Some("rw");
            return SqlitePathKind::ReadWriteUri { uri: s.to_string(), db_path, create };
        }
    }
    SqlitePathKind::File(p.to_path_buf())
}

pub fn ensure_sqlite_parent_dir(path: Option<&Path>) -> Result<(), String> {
    if let Some(p) = path {
        let raw = p.to_string_lossy();
        if crate::adapter::is_remote_store_target(&raw) {
            return Err(format!(
                "refusing to create SQLite parent directory for remote store URI '{}'",
                crate::adapter::redact_store_uri(&raw)
            ));
        }
    }
    let create_for = match classify_sqlite_path(path) {
        SqlitePathKind::File(p) => Some(p),
        SqlitePathKind::ReadWriteUri { db_path, create: true, .. } => db_path,
        SqlitePathKind::Memory
        | SqlitePathKind::MemoryUri(_)
        | SqlitePathKind::ReadOnlyUri { .. }
        | SqlitePathKind::ReadWriteUri { create: false, .. } => None,
    };
    if let Some(d) = create_for.as_deref().and_then(Path::parent).filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).map_err(sq("create_dir"))?;
    }
    Ok(())
}

/// Builds tuned per-connection writer initialization SQL (`busy_timeout`, WAL on file-backed
/// databases, `synchronous = NORMAL`, 64 MiB page cache, 256 MiB mmap on file-backed databases,
/// `temp_store = MEMORY`) followed by `schema_sql`.
pub fn sqlite_wal_init_sql(has_file: bool, schema_sql: &str) -> String {
    let wal = if has_file { "PRAGMA journal_mode=WAL; " } else { "" };
    let mmap =
        if has_file { format!("PRAGMA mmap_size={SQLITE_MMAP_SIZE_BYTES}; ") } else { String::new() };
    format!(
        "PRAGMA busy_timeout={SQLITE_BUSY_TIMEOUT_MS}; {wal}PRAGMA synchronous=NORMAL; \
         PRAGMA cache_size={SQLITE_CACHE_SIZE_KIB}; {mmap}PRAGMA temp_store=MEMORY; {schema_sql}"
    )
}

/// Builds tuned per-connection read-only initialization SQL (`busy_timeout`, `query_only = ON`,
/// 64 MiB page cache, 256 MiB mmap on file-backed databases, `temp_store = MEMORY`).
pub fn sqlite_reader_pragma_sql(has_file: bool) -> String {
    let mmap =
        if has_file { format!("PRAGMA mmap_size={SQLITE_MMAP_SIZE_BYTES}; ") } else { String::new() };
    format!(
        "PRAGMA busy_timeout={SQLITE_BUSY_TIMEOUT_MS}; PRAGMA query_only=ON; \
         PRAGMA cache_size={SQLITE_CACHE_SIZE_KIB}; {mmap}PRAGMA temp_store=MEMORY;"
    )
}
