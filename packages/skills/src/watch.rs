//! Live `SKILL.md` validation, `ConfigWatch`-backed hot-reload, and last-known-good rollback.

use crate::{
    compose_loaded_skill, discover_skill_assets, load_raw_skills_with_origin_checked,
    parse_skill_markdown, LoadedSkill, Skill,
};
use impromptu_core::lock_or_recover;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

const DEFAULT_WATCH_DEBOUNCE: Duration = Duration::from_secs(1);

/// Metadata fingerprint `(mtime_ns, byte_len, inode)` (`inode = 0` on non-Unix platforms).
pub type FileStatKey = (u128, u64, u64);

enum WatchEvent<'a> {
    Reloaded,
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

fn combine_stat_keys(paths: &[PathBuf]) -> Option<FileStatKey> {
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
type EventFn = Arc<dyn Fn(WatchEvent<'_>) + Send + Sync>;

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
    stat_fn: StatFn,
    load_fn: LoadFn<T>,
    on_event: Option<EventFn>,
}

struct ConfigWatch<T> {
    inner: Arc<WatchInner<T>>,
}

impl<T: Send + Sync + 'static> ConfigWatch<T> {
    fn new<S, L>(initial: T, stat_fn: S, load_fn: L) -> Self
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
                stat_fn: Arc::new(stat_fn),
                load_fn: Arc::new(load_fn),
                on_event: None,
            }),
        }
    }

    fn with_debounce(mut self, debounce: Duration) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.debounce_ms = debounce.as_millis().min(u64::MAX as u128) as u64;
        }
        self
    }

    fn with_on_event<F>(mut self, on_event: F) -> Self
    where
        F: Fn(WatchEvent<'_>) + Send + Sync + 'static,
    {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.on_event = Some(Arc::new(on_event));
        }
        self
    }

    fn current_cached(&self) -> Arc<T> {
        Arc::clone(&*read_or_recover(&self.inner.current))
    }

    fn get(&self) -> Arc<T> {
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

    fn refresh_now(&self) -> Arc<T> {
        self.poll_inner(true)
    }

    fn now_ms(&self) -> u64 {
        (self.inner.epoch.elapsed().as_millis().min((u64::MAX - 1) as u128) as u64) + 1
    }

    fn poll_inner(&self, force: bool) -> Arc<T> {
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

        let Some(stat_key) = (self.inner.stat_fn)() else {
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

        match (self.inner.load_fn)() {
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
                        cb(WatchEvent::Reloaded);
                    }
                }
                arc
            }
            Err(err) => {
                st.last_stat = Some(stat_key);
                if st.last_err_stat != Some(Some(stat_key)) {
                    if let Some(cb) = &self.inner.on_event {
                        cb(WatchEvent::Error(&err));
                    }
                    st.last_err_stat = Some(Some(stat_key));
                }
                self.inner.last_check_ms.store(now, Ordering::Relaxed);
                self.current_cached()
            }
        }
    }
}

pub const MAX_SKILL_MD_BYTES: usize = 256 * 1024;

pub fn validate_skill_name(name: &str) -> Result<(), String> {
    let t = name.trim();
    if t.is_empty()
        || t == "."
        || t == ".."
        || t.contains('/')
        || t.contains('\\')
        || t.contains('\0')
    {
        return Err(format!(
            "invalid skill name '{name}': must be non-empty without path separators or traversal"
        ));
    }
    Ok(())
}

pub fn validate_skill_markdown(path: impl AsRef<Path>, raw: &str) -> Result<Skill, String> {
    let p = path.as_ref();
    if raw.len() > MAX_SKILL_MD_BYTES {
        return Err(format!(
            "{}: SKILL.md exceeds {MAX_SKILL_MD_BYTES} byte limit ({} bytes)",
            p.display(),
            raw.len()
        ));
    }
    let skill = parse_skill_markdown(p, raw)?;
    validate_skill_name(&skill.name)?;
    Ok(skill)
}

pub fn load_skills_checked(
    target: &Path,
    roots: &[(&str, &Path)],
    origin: &str,
) -> Result<Vec<LoadedSkill>, Vec<String>> {
    crate::load_skills_with_origin_checked(target, roots, origin)
}

pub fn compute_skills_stat_key(
    roots: &[PathBuf],
    config_path: Option<&Path>,
) -> Option<FileStatKey> {
    let mut paths: Vec<PathBuf> = Vec::new();
    let mut seen = BTreeSet::new();
    if let Some(cfg) = config_path {
        if seen.insert(cfg.to_path_buf()) {
            paths.push(cfg.to_path_buf());
        }
    }
    for root in roots {
        if seen.insert(root.clone()) {
            paths.push(root.clone());
        }
        for asset in discover_skill_assets(root, &[]) {
            if seen.insert(asset.path.clone()) {
                paths.push(asset.path);
            }
        }
    }
    combine_stat_keys(&paths)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillCatalogSnapshot {
    pub generation: u64,
    pub skills: Vec<LoadedSkill>,
}

pub struct SkillCatalogWatch {
    watch: ConfigWatch<SkillCatalogSnapshot>,
    generation: Arc<AtomicU64>,
    last_error: Arc<Mutex<Option<String>>>,
    rolled_back: Arc<Mutex<bool>>,
}

impl SkillCatalogWatch {
    pub fn new(roots: Vec<PathBuf>, config_path: Option<PathBuf>, debounce: Duration) -> Self {
        let generation = Arc::new(AtomicU64::new(0));
        let last_error = Arc::new(Mutex::new(None));
        let rolled_back = Arc::new(Mutex::new(false));

        let roots_stat = roots.clone();
        let cfg_stat = config_path;
        let gen_ref = Arc::clone(&generation);
        let gen_ev = Arc::clone(&generation);
        let err_ev = Arc::clone(&last_error);
        let rb_ev = Arc::clone(&rolled_back);

        let watch = ConfigWatch::new(
            SkillCatalogSnapshot::default(),
            move || compute_skills_stat_key(&roots_stat, cfg_stat.as_deref()),
            move || {
                let mut by_name: BTreeMap<String, LoadedSkill> = BTreeMap::new();
                let mut all_errors = Vec::new();
                for root in &roots {
                    match load_raw_skills_with_origin_checked(root, &[], "watch") {
                        Ok(items) => {
                            for ls in items {
                                compose_loaded_skill(&mut by_name, ls, true, &mut all_errors);
                            }
                        }
                        Err(errs) => all_errors.extend(errs),
                    }
                }
                if !all_errors.is_empty() {
                    return Err(all_errors.join("; "));
                }
                let next_gen = gen_ref.fetch_add(1, Ordering::AcqRel) + 1;
                Ok(SkillCatalogSnapshot {
                    generation: next_gen,
                    skills: by_name.into_values().collect(),
                })
            },
        )
        .with_debounce(debounce)
        .with_on_event(move |ev| match ev {
            WatchEvent::Reloaded => {
                *err_ev.lock().unwrap_or_else(|e| e.into_inner()) = None;
                *rb_ev.lock().unwrap_or_else(|e| e.into_inner()) = false;
            }
            WatchEvent::Error(err) => {
                *err_ev.lock().unwrap_or_else(|e| e.into_inner()) = Some(err.to_string());
                *rb_ev.lock().unwrap_or_else(|e| e.into_inner()) =
                    gen_ev.load(Ordering::Acquire) > 0;
            }
            WatchEvent::Missing => {}
        });

        Self {
            watch,
            generation,
            last_error,
            rolled_back,
        }
    }

    pub fn poll(&self) -> Arc<SkillCatalogSnapshot> {
        self.watch.get()
    }

    pub fn refresh_now(&self) -> Arc<SkillCatalogSnapshot> {
        self.watch.refresh_now()
    }

    pub fn snapshot(&self) -> Arc<SkillCatalogSnapshot> {
        self.watch.current_cached()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn rolled_back(&self) -> bool {
        *self.rolled_back.lock().unwrap_or_else(|e| e.into_inner())
    }
}
