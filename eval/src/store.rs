//! Task, candidate, grid, and JSONL loading, validation, and atomic persistence.

use crate::{
    Candidate, CandidateSpec, EvalGrid, EvalRecord, GridCell, GridRunConfig, GridTaskEntry,
    GridTaskStatus, Task, TaskFrontmatter, TaskKind,
};
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

fn pe(op: &str, p: &Path, e: impl fmt::Display) -> String {
    format!("{op} {}: {e}", p.display())
}
fn read_str(p: &Path) -> Result<String, String> {
    fs::read_to_string(p).map_err(|e| pe("read", p, e))
}
fn read_toml<T: DeserializeOwned>(p: &Path) -> Result<T, String> {
    toml::from_str(&read_str(p)?).map_err(|e| pe("invalid TOML in", p, e))
}
fn dir_paths(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = fs::read_dir(dir)
        .map_err(|e| pe("read", dir, e))?
        .map(|e| e.map(|x| x.path()).map_err(|e| e.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    out.sort();
    Ok(out)
}

pub fn validate_safe_id(label: &str, id: &str) -> Result<(), String> {
    (!id.is_empty()
        && id.trim() == id
        && !matches!(id, "." | "..")
        && !id.contains(['/', '\\'])
        && !id.chars().any(char::is_control))
    .then_some(())
    .ok_or_else(|| format!("invalid {label} id '{id}'"))
}

pub fn split_toml_frontmatter(path: &Path, raw: &str) -> Result<(String, String), String> {
    let norm = raw.replace("\r\n", "\n");
    let rest = norm
        .trim_start()
        .strip_prefix("+++\n")
        .ok_or_else(|| format!("missing TOML frontmatter in {}", path.display()))?;
    rest.split_once("\n+++\n")
        .or_else(|| rest.split_once("\n+++"))
        .map(|(a, b)| (a.into(), b.into()))
        .ok_or_else(|| format!("unclosed TOML frontmatter in {}", path.display()))
}

pub fn parse_task_markdown(path: &Path, raw: &str) -> Result<Task, String> {
    let (fm_str, body) = split_toml_frontmatter(path, raw)?;
    let fm: TaskFrontmatter =
        toml::from_str(&fm_str).map_err(|e| pe("invalid TOML frontmatter in", path, e))?;
    validate_safe_id("task", &fm.id)?;
    if fm.kind.as_str().trim().is_empty() || fm.grade.trim().is_empty() {
        return Err(format!("task '{}' in {} has empty kind or grade", fm.id, path.display()));
    }
    Ok(Task {
        fm,
        prompt: body.trim().into(),
        task_dir: path.parent().unwrap_or(Path::new(".")).into(),
    })
}

#[derive(Debug, Clone, Default)]
pub struct TaskQuery<'a> {
    pub filter: Option<&'a str>,
    pub task_ids: &'a [String],
    pub tags: &'a [String],
    pub kind: Option<&'a TaskKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dataset {
    pub root: PathBuf,
    pub tasks: Vec<Task>,
}

impl Dataset {
    pub fn open(path: &Path) -> Result<Self, String> {
        let p = path
            .to_str()
            .and_then(|s| s.strip_prefix("taskmd://").or_else(|| s.strip_prefix("harbor://")))
            .map_or(path, Path::new);
        if p.is_file() && p.file_name().and_then(|s| s.to_str()) == Some("TASK.md") {
            return Ok(Self {
                root: p.parent().unwrap_or(Path::new(".")).into(),
                tasks: vec![parse_task_markdown(p, &read_str(p)?)?],
            });
        }
        if p.is_file() && p.file_name().and_then(|s| s.to_str()) == Some("task.toml") {
            let dir = p.parent().unwrap_or(Path::new("."));
            return Ok(Self {
                root: dir.into(),
                tasks: vec![crate::harbor::load_harbor_task(dir)?.to_task()],
            });
        }
        if !p.is_dir() {
            return Err(format!("dataset path does not exist: {}", p.display()));
        }
        if crate::harbor::is_harbor_corpus_root(p) {
            let corpus = crate::harbor::load_harbor_corpus(p)?;
            return Ok(Self { root: p.into(), tasks: corpus.all_tasks() });
        }
        let (mut tasks, mut seen, mut stack) = (Vec::new(), HashSet::new(), vec![p.to_path_buf()]);
        while let Some(dir) = stack.pop() {
            let md = dir.join("TASK.md");
            let harbor_toml = dir.join("task.toml");
            if md.is_file() {
                let t = parse_task_markdown(&md, &read_str(&md)?)?;
                if !seen.insert(t.id.clone()) {
                    return Err(format!("duplicate task id '{}'", t.id));
                }
                tasks.push(t);
            } else if harbor_toml.is_file() {
                let t = crate::harbor::load_harbor_task(&dir)?.to_task();
                if !seen.insert(t.id.clone()) {
                    return Err(format!("duplicate task id '{}'", t.id));
                }
                tasks.push(t);
            } else {
                stack.extend(dir_paths(&dir)?.into_iter().filter(|x| x.is_dir()));
            }
        }
        tasks.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self { root: p.into(), tasks })
    }
    pub fn filter(&self, q: &TaskQuery<'_>) -> Vec<Task> {
        self.tasks
            .iter()
            .filter(|t| {
                q.filter.is_none_or(|f| t.id.contains(f))
                    && (q.task_ids.is_empty() || q.task_ids.contains(&t.id))
                    && q.kind.is_none_or(|k| &t.kind == k)
                    && q.tags.iter().all(|req| t.tags.contains(req))
            })
            .cloned()
            .collect()
    }
}

pub fn load_tasks_filtered(tasks_dir: &Path, query: &TaskQuery<'_>) -> Result<Vec<Task>, String> {
    let tasks = Dataset::open(tasks_dir)?.filter(query);
    (!tasks.is_empty())
        .then_some(tasks)
        .ok_or_else(|| format!("no matching tasks found under {}", tasks_dir.display()))
}

pub fn load_tasks(tasks_dir: &Path, filter: Option<&str>) -> Result<Vec<Task>, String> {
    load_tasks_filtered(tasks_dir, &TaskQuery { filter, ..TaskQuery::default() })
}

fn check_unique_cands(specs: &[CandidateSpec]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for s in specs {
        validate_safe_id("candidate", &s.id)?;
        if !seen.insert(s.id.as_str()) {
            return Err(format!("duplicate candidate id '{}'", s.id));
        }
    }
    Ok(())
}

fn parse_cand_flag(spec: &str) -> Result<CandidateSpec, String> {
    let (id, cmd) =
        spec.split_once('=').ok_or_else(|| format!("--candidate '{spec}' must be id=cmd"))?;
    (!cmd.trim().is_empty())
        .then(|| CandidateSpec { id: id.into(), cmd: Some(cmd.into()), ..Default::default() })
        .ok_or_else(|| format!("candidate '{id}' has empty command"))
}

pub fn load_candidates(file: Option<&Path>, cli: &[String]) -> Result<Vec<Candidate>, String> {
    let mut specs = file.map(load_candidate_specs).transpose()?.unwrap_or_default();
    for s in cli {
        specs.push(parse_cand_flag(s)?);
    }
    if specs.is_empty() {
        return Err("provide at least one candidate via --candidates or --candidate".into());
    }
    check_unique_cands(&specs)?;
    specs.iter().map(candidate_spec_to_candidate).collect()
}

pub fn read_records(path: &Path) -> Result<Vec<EvalRecord>, String> {
    read_str(path)?
        .lines()
        .enumerate()
        .filter(|(_, s)| !s.trim().is_empty())
        .map(|(i, s)| {
            serde_json::from_str(s)
                .map_err(|e| format!("invalid JSON at {}:{}: {e}", path.display(), i + 1))
        })
        .collect()
}

pub fn quote_arg(s: &str) -> String {
    shlex::try_quote(s)
        .unwrap_or_else(|_| shlex::Quoter::new().allow_nul(true).quote(s).unwrap_or_default())
        .into_owned()
}

pub fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| format!("invalid path {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| pe("mkdir", parent, e))?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| pe("temp in", parent, e))?;
    tmp.write_all(bytes).map_err(|e| pe("write", path, e))?;
    tmp.persist(path).map_err(|e| pe("persist", path, e.error)).map(|_| ())
}

fn load_specs_map(source: &Path) -> Result<BTreeMap<String, CandidateSpec>, String> {
    if !source.exists() {
        return Ok(BTreeMap::new());
    }
    Ok(load_candidate_specs(source)?.into_iter().map(|s| (s.id.clone(), s)).collect())
}

pub fn candidate_spec_to_candidate(spec: &CandidateSpec) -> Result<Candidate, String> {
    fn fld(o: &Option<String>) -> Option<&str> {
        o.as_deref().filter(|s| !s.trim().is_empty())
    }
    validate_safe_id("candidate", &spec.id)?;
    let cmd = match (fld(&spec.cmd), fld(&spec.command).or_else(|| fld(&spec.runner))) {
        (Some(c), _) => c.into(),
        (None, Some(b)) if spec.args.is_empty() => b.into(),
        (None, Some(b)) => {
            shlex::try_join(std::iter::once(b).chain(spec.args.iter().map(String::as_str)))
                .map_err(|e| format!("candidate '{}': {e}", spec.id))?
        }
        _ => return Err(format!("candidate '{}' has no cmd, command, or runner", spec.id)),
    };
    Ok(Candidate { id: spec.id.clone(), cmd, env: spec.env.clone() })
}

fn parse_single_cand(path: &Path) -> Result<CandidateSpec, String> {
    let mut spec: CandidateSpec = read_toml(path)?;
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if spec.id.is_empty() {
        spec.id = stem.into();
    } else if !stem.is_empty() && spec.id != stem {
        return Err(format!("candidate id '{}' mismatches {}", spec.id, path.display()));
    }
    validate_safe_id("candidate", &spec.id).map(|()| spec)
}

pub fn load_candidate_specs(source: &Path) -> Result<Vec<CandidateSpec>, String> {
    let out = if source.is_dir() {
        dir_paths(source)?
            .into_iter()
            .filter(|p| p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("toml"))
            .map(|p| parse_single_cand(&p))
            .collect::<Result<Vec<_>, _>>()?
    } else if let Some(arr) = read_toml::<toml::Value>(source)?.get("candidates") {
        arr.clone()
            .try_into::<Vec<CandidateSpec>>()
            .map_err(|e| pe("invalid TOML in", source, e))?
    } else {
        vec![parse_single_cand(source)?]
    };
    check_unique_cands(&out).map(|()| out)
}

pub fn save_candidate_spec(grid_dir: &Path, spec: &CandidateSpec) -> Result<PathBuf, String> {
    validate_safe_id("candidate", &spec.id)?;
    let path = grid_dir.join("candidates").join(format!("{}.toml", spec.id));
    let raw = toml::to_string_pretty(&spec.clone().with_computed_hash())
        .map_err(|e| format!("serialize candidate '{}': {e}", spec.id))?;
    write_atomic_file(&path, raw.as_bytes()).map(|()| path)
}

pub fn grid_cell_path(grid_dir: &Path, candidate_id: &str, task_id: &str, trial: u32) -> PathBuf {
    grid_dir.join("results").join(candidate_id).join(task_id).join(format!("trial_{trial}.json"))
}

pub fn write_grid_cell(grid_dir: &Path, cell: &GridCell) -> Result<PathBuf, String> {
    validate_safe_id("candidate", &cell.candidate_id)?;
    validate_safe_id("task", &cell.task_id)?;
    if cell.trial == 0 {
        return Err(format!("trial must be >= 1 for {}/{}", cell.candidate_id, cell.task_id));
    }
    let path = grid_cell_path(grid_dir, &cell.candidate_id, &cell.task_id, cell.trial);
    let body = serde_json::to_string_pretty(cell).map_err(|e| format!("serialize cell: {e}"))?;
    write_atomic_file(&path, format!("{body}\n").as_bytes()).map(|()| path)
}

fn read_cell_dir(grid_dir: &Path, cand: &str, task: &str) -> Result<Vec<GridCell>, String> {
    let dir = grid_dir.join("results").join(cand).join(task);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for p in dir_paths(&dir)?.into_iter().filter(|p| p.is_file()) {
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let Some(t) = name
            .strip_prefix("trial_")
            .and_then(|s| s.strip_suffix(".json")?.parse().ok())
            .filter(|&n| n >= 1)
        else {
            continue;
        };
        let mut cell: GridCell = serde_json::from_str(&read_str(&p)?)
            .map_err(|e| pe("invalid grid cell JSON in", &p, e))?;
        if cell.candidate_id != cand || cell.task_id != task {
            return Err(format!("cell id mismatch in {} (expected {cand}/{task})", p.display()));
        }
        cell.trial = cell.trial.max(t);
        out.push(cell);
    }
    out.sort_by_key(|c| c.trial);
    out.dedup_by_key(|c| c.trial);
    Ok(out)
}

pub fn load_retired_tasks(grid_dir: &Path) -> Result<HashSet<String>, String> {
    let p = grid_dir.join("retired.txt");
    if !p.exists() {
        return Ok(HashSet::new());
    }
    read_str(&p)?
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .map(|s| validate_safe_id("retired task", s).map(|()| s.into()))
        .collect()
}

fn named_subdirs(dir: &Path, label: &str) -> Result<Vec<String>, String> {
    dir_paths(dir)?
        .into_iter()
        .filter(|p| p.is_dir())
        .filter_map(|p| {
            let n = p.file_name().and_then(|s| s.to_str()).unwrap_or("").to_owned();
            (!n.starts_with('.')).then(|| validate_safe_id(label, &n).map(|()| n))
        })
        .collect()
}

pub fn load_eval_grid(grid_dir: &Path, tasks_dir: Option<&Path>) -> Result<EvalGrid, String> {
    let (mut candidates, res_dir, mut cells) =
        (load_specs_map(&grid_dir.join("candidates"))?, grid_dir.join("results"), Vec::new());
    if res_dir.exists() {
        for cid in named_subdirs(&res_dir, "candidate")? {
            candidates
                .entry(cid.clone())
                .or_insert_with(|| CandidateSpec { id: cid.clone(), ..Default::default() });
            for tid in named_subdirs(&res_dir.join(&cid), "task")? {
                cells.extend(read_cell_dir(grid_dir, &cid, &tid)?);
            }
        }
        cells.sort_by(|a, b| {
            (&a.candidate_id, &a.task_id, a.trial).cmp(&(&b.candidate_id, &b.task_id, b.trial))
        });
    }
    let retired = load_retired_tasks(grid_dir)?;
    let eff = tasks_dir
        .map(Path::to_path_buf)
        .or_else(|| Some(grid_dir.join("tasks")).filter(|d| d.is_dir()));
    let st = |ret| {
        if ret {
            GridTaskStatus::Retired
        } else {
            GridTaskStatus::Active
        }
    };
    let mut tasks = BTreeMap::new();
    if let Some(dir) = &eff {
        for t in Dataset::open(dir)?.tasks {
            let status = st(retired.contains(&t.fm.id));
            tasks.insert(
                t.fm.id.clone(),
                GridTaskEntry { task_id: t.fm.id, kind: t.fm.kind, status, tags: t.fm.tags },
            );
        }
    }
    for (id, kind) in cells
        .iter()
        .map(|c| (&c.task_id, &c.kind))
        .chain(retired.iter().map(|id| (id, &TaskKind::Code)))
    {
        tasks.entry(id.clone()).or_insert_with(|| GridTaskEntry {
            task_id: id.clone(),
            kind: kind.clone(),
            status: st(eff.is_some() || retired.contains(id)),
            tags: Vec::new(),
        });
    }
    Ok(EvalGrid { grid_dir: grid_dir.to_path_buf(), candidates, tasks, cells })
}

pub(crate) type GridRunPrep =
    (Vec<Candidate>, BTreeMap<String, String>, HashSet<(String, String, u32)>);

pub(crate) fn prepare_grid_run(cfg: &GridRunConfig, tasks: &[Task]) -> Result<GridRunPrep, String> {
    let (trials, prev_specs) =
        (cfg.trials.max(1), load_specs_map(&cfg.grid_dir.join("candidates"))?);
    let (mut candidates, mut hashes) = (Vec::with_capacity(cfg.candidates.len()), BTreeMap::new());
    for spec in &cfg.candidates {
        let cur = spec.fingerprint();
        if !cfg.force {
            let prev = prev_specs
                .get(&spec.id)
                .map(|p| p.spec_hash.clone().unwrap_or_else(|| p.fingerprint()));
            if let Some(s) =
                spec.spec_hash.as_deref().into_iter().chain(prev.as_deref()).find(|&s| s != cur)
            {
                return Err(format!("candidate '{}' spec_hash mismatch ({s} vs {cur}); use a new candidate_id or --force", spec.id));
            }
        }
        candidates.push(candidate_spec_to_candidate(spec)?);
        hashes.insert(spec.id.clone(), cur);
        if cfg.force || !prev_specs.contains_key(&spec.id) || spec.spec_hash.is_none() {
            save_candidate_spec(&cfg.grid_dir, spec)?;
        }
    }
    let mut skip_set = HashSet::new();
    for task in tasks.iter().filter(|_| !cfg.force) {
        for cand in &candidates {
            let (exp, cid, tid) = (&hashes[&cand.id], &cand.id, &task.id);
            let mut seen: BTreeMap<_, _> = read_cell_dir(&cfg.grid_dir, cid, tid)?
                .into_iter()
                .map(|c| (c.trial, c.spec_hash))
                .collect();
            for ((ti, ci, t), h) in &cfg.external_completed {
                if ti == tid && ci == cid {
                    seen.entry(*t).or_insert_with(|| h.clone());
                }
            }
            if let Some((t, h)) =
                seen.iter().find_map(|(t, h)| h.as_deref().filter(|&h| h != exp).map(|h| (t, h)))
            {
                return Err(format!(
                    "cell {cid}/{tid}/trial_{t}.json spec_hash={h} != {exp}; pass --force"
                ));
            }
            let full = seen.len() >= trials as usize;
            skip_set.extend(
                (1..=trials)
                    .filter(|t| full || seen.contains_key(t))
                    .map(|t| (task.id.clone(), cand.id.clone(), t)),
            );
        }
    }
    Ok((candidates, hashes, skip_set))
}

pub fn resolve_grid_candidates(
    grid_dir: &Path,
    candidates_path: Option<&Path>,
    cli_specs: &[String],
) -> Result<Vec<CandidateSpec>, String> {
    let pool = load_specs_map(candidates_path.unwrap_or(&grid_dir.join("candidates")))?;
    if cli_specs.is_empty() {
        return (!pool.is_empty())
            .then(|| pool.into_values().collect())
            .ok_or_else(|| "no candidates found in --candidates or <grid>/candidates/".into());
    }
    let out = cli_specs
        .iter()
        .map(|s| {
            if s.contains('=') {
                parse_cand_flag(s)
            } else {
                pool.get(s).cloned().ok_or_else(|| format!("candidate '{s}' not found"))
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    check_unique_cands(&out).map(|()| out)
}
