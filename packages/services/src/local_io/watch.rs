//! Crate-private debounced, `(mtime_ns, len, ino)` stat-cached config file watcher.

use impromptu_core::lock_or_recover;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

const DEFAULT_WATCH_DEBOUNCE: Duration = Duration::from_secs(1);

pub(crate) type FileStatKey = (u128, u64, u64);

#[derive(Debug)]
pub(crate) enum WatchEvent<'a, T> {
    Reloaded(&'a T),
    Error(&'a str),
    Missing,
}

fn file_stat_key(path: &Path) -> Option<FileStatKey> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    #[cfg(unix)]
    let ino = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let ino = 0;
    Some((mtime_ns, meta.len(), ino))
}

pub(crate) fn combine_stat_keys(paths: &[PathBuf]) -> Option<FileStatKey> {
    let mut acc: Option<FileStatKey> = None;
    for (idx, path) in paths.iter().enumerate() {
        let Some((m, s, i)) = file_stat_key(path) else {
            continue;
        };
        let shift = ((idx as u32).wrapping_mul(17)) % 64;
        let part = if idx == 0 {
            (m, s, i)
        } else {
            (
                m.rotate_left(shift),
                s.rotate_left(shift.min(63)) ^ (idx as u64),
                i.rotate_left(((idx as u32).wrapping_mul(7)) % 64),
            )
        };
        acc = Some(match acc {
            None => part,
            Some((am, asz, ai)) => (am ^ part.0, asz.wrapping_add(part.1), ai ^ part.2),
        });
    }
    acc
}

fn read_or_recover<T>(rw: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(|e| e.into_inner())
}

fn write_or_recover<T>(rw: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(|e| e.into_inner())
}

type StatFn = Arc<dyn Fn() -> Option<FileStatKey> + Send + Sync>;
type LoadFn<T> = Arc<dyn Fn() -> Result<T, String> + Send + Sync>;
type EventFn<T> = Arc<dyn Fn(WatchEvent<'_, T>) + Send + Sync>;

struct WatchState {
    last_stat: Option<FileStatKey>,
    loaded_once: bool,
    last_err_stat: Option<Option<FileStatKey>>,
}

struct WatchInner<T> {
    epoch: Instant,
    debounce_ms: u64,
    last_check_ms: AtomicU64,
    current: RwLock<Arc<T>>,
    gate: Mutex<WatchState>,
    stat_fn: Option<StatFn>,
    load_fn: Option<LoadFn<T>>,
    on_event: Option<EventFn<T>>,
}

pub(crate) struct ConfigWatch<T> {
    inner: Arc<WatchInner<T>>,
}

impl<T> Clone for ConfigWatch<T> {
    fn clone(&self) -> Self {
        Self { inner: Arc::clone(&self.inner) }
    }
}

impl<T: Send + Sync + 'static> ConfigWatch<T> {
    pub(crate) fn new<S, L>(initial: T, stat_fn: S, load_fn: L) -> Self
    where
        S: Fn() -> Option<FileStatKey> + Send + Sync + 'static,
        L: Fn() -> Result<T, String> + Send + Sync + 'static,
    {
        Self {
            inner: Arc::new(WatchInner {
                epoch: Instant::now(),
                debounce_ms: DEFAULT_WATCH_DEBOUNCE.as_millis() as u64,
                last_check_ms: AtomicU64::new(0),
                current: RwLock::new(Arc::new(initial)),
                gate: Mutex::new(WatchState {
                    last_stat: None,
                    loaded_once: false,
                    last_err_stat: None,
                }),
                stat_fn: Some(Arc::new(stat_fn)),
                load_fn: Some(Arc::new(load_fn)),
                on_event: None,
            }),
        }
    }

    pub(crate) fn with_debounce(mut self, debounce: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.debounce_ms = debounce.as_millis().min(u64::MAX as u128) as u64;
        }
        self
    }

    pub(crate) fn with_on_event<F>(mut self, on_event: F) -> Self
    where
        F: Fn(WatchEvent<'_, T>) + Send + Sync + 'static,
    {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.on_event = Some(Arc::new(on_event));
        }
        self
    }

    pub(crate) fn current_cached(&self) -> Arc<T> {
        Arc::clone(&*read_or_recover(&self.inner.current))
    }

    pub(crate) fn get(&self) -> Arc<T> {
        if self.inner.stat_fn.is_none() {
            return self.current_cached();
        }
        let now = self.now_ms();
        let last = self.inner.last_check_ms.load(Ordering::Relaxed);
        if last != 0
            && self.inner.debounce_ms > 0
            && now.saturating_sub(last) < self.inner.debounce_ms
        {
            return self.current_cached();
        }
        self.poll_inner(false)
    }

    #[cfg(test)]
    pub(crate) fn from_file<F>(path: PathBuf, initial: T, parse_fn: F) -> Self
    where
        F: Fn(&Path) -> Result<T, String> + Send + Sync + 'static,
    {
        let stat_path = path.clone();
        Self::new(initial, move || file_stat_key(&stat_path), move || parse_fn(&path))
    }

    pub(crate) fn refresh_now(&self) -> Arc<T> {
        if self.inner.stat_fn.is_none() {
            return self.current_cached();
        }
        self.poll_inner(true)
    }

    #[cfg(test)]
    pub(crate) fn static_value(value: T) -> Self {
        Self {
            inner: Arc::new(WatchInner {
                epoch: Instant::now(),
                debounce_ms: u64::MAX,
                last_check_ms: AtomicU64::new(1),
                current: RwLock::new(Arc::new(value)),
                gate: Mutex::new(WatchState {
                    last_stat: None,
                    loaded_once: true,
                    last_err_stat: None,
                }),
                stat_fn: None,
                load_fn: None,
                on_event: None,
            }),
        }
    }

    fn now_ms(&self) -> u64 {
        (self.inner.epoch.elapsed().as_millis().min((u64::MAX - 1) as u128) as u64) + 1
    }

    fn poll_inner(&self, force: bool) -> Arc<T> {
        let (Some(stat_fn), Some(load_fn)) = (&self.inner.stat_fn, &self.inner.load_fn) else {
            return self.current_cached();
        };
        let mut st = lock_or_recover(&self.inner.gate);
        let now = self.now_ms();
        if !force {
            let last = self.inner.last_check_ms.load(Ordering::Relaxed);
            if last != 0
                && self.inner.debounce_ms > 0
                && now.saturating_sub(last) < self.inner.debounce_ms
            {
                return self.current_cached();
            }
        }

        let Some(stat_key) = stat_fn() else {
            if st.loaded_once && st.last_err_stat != Some(None) {
                if let Some(cb) = &self.inner.on_event {
                    cb(WatchEvent::Missing);
                }
                st.last_err_stat = Some(None);
            }
            st.last_stat = None;
            self.inner.last_check_ms.store(now, Ordering::Relaxed);
            return self.current_cached();
        };

        if st.last_stat == Some(stat_key) {
            self.inner.last_check_ms.store(now, Ordering::Relaxed);
            return self.current_cached();
        }

        match load_fn() {
            Ok(val) => {
                let arc = Arc::new(val);
                let was_loaded = st.loaded_once;
                *write_or_recover(&self.inner.current) = Arc::clone(&arc);
                st.last_stat = Some(stat_key);
                st.loaded_once = true;
                st.last_err_stat = None;
                self.inner.last_check_ms.store(now, Ordering::Relaxed);
                if was_loaded {
                    if let Some(cb) = &self.inner.on_event {
                        cb(WatchEvent::Reloaded(&arc));
                    }
                }
                arc
            }
            Err(err) => {
                if st.last_err_stat != Some(Some(stat_key)) {
                    if let Some(cb) = &self.inner.on_event {
                        cb(WatchEvent::Error(&err));
                    }
                    st.last_err_stat = Some(Some(stat_key));
                }
                st.last_stat = Some(stat_key);
                self.inner.last_check_ms.store(now, Ordering::Relaxed);
                self.current_cached()
            }
        }
    }
}
