//! Live `SKILL.md` validation, `ConfigWatch`-backed hot-reload, and last-known-good rollback.

use crate::{
    compose_loaded_skill, discover_skill_assets, load_raw_skills_with_origin_checked,
    parse_skill_markdown, LoadedSkill, Skill,
};
use impromptu_core::watch::{combine_stat_keys, ConfigWatch, FileStatKey, WatchEvent};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
            WatchEvent::Reloaded(_) => {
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
