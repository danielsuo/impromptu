//! Shared fixtures and helpers for `eval` integration tests.

use impromptu_eval::{run_eval, Candidate, EvalRecord, RunConfig, TaskKind, TelemetrySummary};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

pub struct TestEnv {
    pub tmp: TempDir,
    pub tasks_dir: PathBuf,
    pub grid_dir: PathBuf,
    pub out_path: PathBuf,
}

impl TestEnv {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let tasks_dir = tmp.path().join("tasks");
        let grid_dir = tmp.path().join("grid");
        let out_path = tmp.path().join("results.jsonl");
        Self { tmp, tasks_dir, grid_dir, out_path }
    }
    pub fn mkdir(&self, name: &str) -> PathBuf {
        let p = self.tmp.path().join(name);
        fs::create_dir_all(&p).unwrap();
        p
    }
    pub fn task(&self, id: &str, content: &str) -> PathBuf {
        write_task(&self.tasks_dir, id, content)
    }
    pub fn grid_task(&self, id: &str, kind: &str, grade: &str) {
        let content =
            format!("+++\nid = \"{id}\"\nkind = \"{kind}\"\ngrade = \"{grade}\"\n+++\n{id}\n");
        write_task(&self.grid_dir.join("tasks"), id, &content);
    }
    pub fn run_cfg(&self, candidates: Vec<Candidate>) -> RunConfig {
        RunConfig {
            tasks_dir: self.tasks_dir.clone(),
            candidates,
            trials: 1,
            jobs: 1,
            out_path: self.out_path.clone(),
            ..RunConfig::default()
        }
    }
    pub async fn run(&self, candidates: Vec<Candidate>) -> Vec<EvalRecord> {
        run_eval(&self.run_cfg(candidates)).await.unwrap()
    }
    pub fn cli(&self, args: &[&str]) -> Output {
        Command::new(find_eval_binary()).args(args).output().unwrap()
    }
    pub fn cli_ok(&self, args: &[&str]) -> String {
        let out = self.cli(args);
        assert!(
            out.status.success(),
            "eval {:?} stderr: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }
}

pub fn cand(id: &str, cmd: &str) -> Candidate {
    Candidate { id: id.into(), cmd: cmd.into(), env: BTreeMap::new() }
}

pub fn find_eval_binary() -> PathBuf {
    if let Some(p) = option_env!("CARGO_BIN_EXE_eval") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    if let Some(p) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("eval")))
        .filter(|p| p.exists())
    {
        return p;
    }
    if let Ok(srcdir) = std::env::var("TEST_SRCDIR") {
        let mut stack = vec![(PathBuf::from(srcdir), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            if depth > 6 {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                for p in entries.flatten().map(|e| e.path()) {
                    if p.is_dir() {
                        stack.push((p, depth + 1));
                    } else if p.file_name().and_then(|s| s.to_str()) == Some("eval") {
                        return p;
                    }
                }
            }
        }
    }
    panic!("could not locate compiled `eval` binary");
}

pub fn write_task(root: &Path, dir_name: &str, content: &str) -> PathBuf {
    let dir = root.join(dir_name);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("TASK.md");
    fs::write(&path, content).unwrap();
    path
}

pub fn sample_record(
    task_id: &str,
    candidate_id: &str,
    passed: bool,
    wall_ms: u64,
    tokens: (u64, u64, u64, u64),
) -> EvalRecord {
    EvalRecord {
        run_id: "r1".into(),
        task_id: task_id.into(),
        kind: TaskKind::Code,
        candidate_id: candidate_id.into(),
        trial: 1,
        passed,
        setup_ok: true,
        candidate_exit_code: Some(0),
        grade_exit_code: Some(if passed { 0 } else { 1 }),
        timed_out: false,
        wall_ms,
        artifact_dir: format!("/tmp/art/{task_id}/{candidate_id}_t1"),
        error: None,
        telemetry: TelemetrySummary {
            tokens_in: Some(tokens.0),
            tokens_cached: Some(tokens.1),
            tokens_out: Some(tokens.2),
            cost_usd: Some(0.05),
            turns: Some(tokens.3),
            tape_path: None,
            trajectory_path: None,
            ..Default::default()
        },
        ..EvalRecord::default()
    }
}
