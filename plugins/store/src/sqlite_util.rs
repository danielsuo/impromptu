//! Pure-Rust SQLite error-formatting, busy-retry, and WAL pragma helpers (0 `rusqlite`).

use std::path::Path;
use std::time::Duration;

pub fn sq<E: std::fmt::Display>(op: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("sqlite {op}: {e}")
}

pub(crate) fn is_sqlite_busy(msg: &str) -> bool {
    let l = msg.to_ascii_lowercase();
    l.contains("database") && (l.contains("is locked") || l.contains("is busy"))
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

pub fn ensure_sqlite_parent_dir(path: Option<&Path>) -> Result<(), String> {
    if let Some(d) = path.and_then(Path::parent).filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).map_err(sq("create_dir"))?;
    }
    Ok(())
}

pub fn sqlite_wal_init_sql(has_file: bool, schema_sql: &str) -> String {
    let wal = if has_file { "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; " } else { "" };
    format!("PRAGMA busy_timeout=5000; {wal}{schema_sql}")
}
