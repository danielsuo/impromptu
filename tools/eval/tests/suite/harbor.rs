use impromptu_eval::{
    compute_harbor_task_hash, enforce_split_lock, load_harbor_corpus, load_harbor_task,
    parse_harbor_reward, run_eval, Candidate, CorpusSplit, Dataset, FaultDomain, GradeMode,
    RunConfig, SplitsFile, TrialOutcome,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn write_harbor_bundle(
    corpus_root: &Path,
    id: &str,
    split: &str,
    instruction: &str,
    test_sh: &str,
    extra_meta: &str,
) -> PathBuf {
    write_harbor_bundle_with_desc(
        corpus_root,
        id,
        split,
        "Short summary — unicode",
        instruction,
        test_sh,
        extra_meta,
    )
}

pub(super) fn write_harbor_bundle_with_desc(
    corpus_root: &Path,
    id: &str,
    split: &str,
    desc: &str,
    instruction: &str,
    test_sh: &str,
    extra_meta: &str,
) -> PathBuf {
    let td = corpus_root.join("tasks").join(id);
    fs::create_dir_all(td.join("tests")).unwrap();
    fs::create_dir_all(td.join("environment")).unwrap();
    fs::write(td.join("instruction.md"), instruction).unwrap();
    fs::write(td.join("environment/setup.sh"), "#!/usr/bin/env bash\necho ready > .setup_ok\n")
        .unwrap();
    fs::write(td.join("tests/test.sh"), test_sh).unwrap();
    fs::write(td.join("tests/defects.md"), "initial note\n").unwrap();
    let placeholder = "0".repeat(64);
    let render = |hash: &str| {
        format!(
            r#"schema_version = "1.4"
source = "oss"

[task]
name = "impromptu/{id}"
version = "2.0.0"
description = "{desc}"
authors = []
keywords = ["oss", "code"]

[metadata]
id = "{id}"
status = "active"
split = "{split}"
source_corpus = "oss"
source_origin = "repo_suites"
source_suite = "correctness"
kind = "code"
category = "coding"
difficulty = "medium"
language = "python"
base_rev = "git:0123456789abcdef"
deliverable_contract = "workspace_diff"
grader_kind = "deterministic_shell"
has_held_out_patch = false
has_solution = false
has_calibration = false
has_rubric = false
rubric_count = 0
source_timeout_secs = 30
timeout_sec = 30.0
size_bucket = "small"
primary_dimension = "verification_rigor"
tags = ["corpus:oss", "dim:verification_rigor"]
task_hash = "{hash}"
{extra_meta}

[metadata.dimensions]
agency_calibration = 0
ambiguity_escalation = 0
context_pressure = 0
cross_file_coordination = 0
disjoint_decomposition = 0
fault_resilience = 0
multi_feedback_recovery = 0
review_rejection_loops = 1
verification_rigor = 2

[verifier]
timeout_sec = 15.0

[verifier.env]
CHECK_FLAG = "enabled"

[agent]
timeout_sec = 30.0

[environment]
build_timeout_sec = 600.0
os = "linux"
cpus = 1
memory_mb = 2048
storage_mb = 10240
gpus = 0
network_mode = "no-network"
mcp_servers = []

[environment.env]

[solution.env]
"#
        )
    };
    let raw_toml: toml::Value = toml::from_str(&render(&placeholder)).unwrap();
    let hash = compute_harbor_task_hash(&td, &raw_toml).unwrap();
    fs::write(td.join("task.toml"), render(&hash)).unwrap();
    td
}

pub(super) fn write_splits(corpus_root: &Path, dev: &[&str], test: &[&str]) {
    let fmt_list =
        |xs: &[&str]| xs.iter().map(|s| format!("\"{s}\"")).collect::<Vec<_>>().join(", ");
    let content = format!(
        r#"[meta]
schema_version = "1.0"
corpus_version = "standard_v2"
seed = "seed-1"
algorithm = "stratified"
total_active = {}
dev_count = {}
test_count = {}
custom_provenance = "kept"

[splits]
dev = [{}]
test = [{}]
"#,
        dev.len() + test.len(),
        dev.len(),
        test.len(),
        fmt_list(dev),
        fmt_list(test),
    );
    fs::write(corpus_root.join("splits.toml"), content).unwrap();
}

#[test]
fn eval_e1_harbor_valid_corpus_hash_and_split_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pass_sh = "#!/usr/bin/env bash\nprintf '1\\n' > \"$VERIFIER_LOGS_DIR/reward.txt\"\n";
    let td = write_harbor_bundle(
        root,
        "alpha-1",
        "dev",
        "Create answer.txt.\n",
        pass_sh,
        "pair_id = \"p1\"\ncustom_opaque = 42",
    );
    write_harbor_bundle(root, "alpha-2", "dev", "Create b.txt.\n", pass_sh, "pair_id = \"p1\"");
    write_harbor_bundle(root, "beta-1", "test", "Create c.txt.\n", pass_sh, "");
    write_splits(root, &["alpha-1", "alpha-2"], &["beta-1"]);

    // Editing tests/defects.md does not change canonical task_hash.
    fs::write(td.join("tests/defects.md"), "updated evaluator-only note\n").unwrap();

    let corpus = load_harbor_corpus(root).unwrap();
    assert_eq!(corpus.tasks.len(), 3);
    assert_eq!(corpus.splits.meta.extra["custom_provenance"].as_str(), Some("kept"));
    assert_eq!(corpus.tasks[0].config.metadata.extra["custom_opaque"].as_integer(), Some(42));
    assert_eq!(corpus.tasks[0].to_task().grade_mode, GradeMode::HarborReward);
    assert_eq!(corpus.tasks[0].to_task().grade_timeout_secs, Some(15));

    // Dataset::open loads Harbor corpus natively (including harbor:// prefix).
    let ds = Dataset::open(Path::new(&format!("harbor://{}", root.display()))).unwrap();
    assert_eq!(ds.tasks.len(), 3);

    // Split lock defaults to dev and rejects test unless allow_test_split = true.
    let dev = corpus.select_tasks(None, false).unwrap();
    assert_eq!(dev.len(), 2);
    assert!(corpus
        .select_tasks(Some(CorpusSplit::Test), false)
        .unwrap_err()
        .contains("--allow-test-split"));
    assert!(enforce_split_lock(None, &corpus.all_tasks(), Some(&corpus.splits), false)
        .unwrap_err()
        .contains("beta-1"));
    assert_eq!(corpus.select_tasks(Some(CorpusSplit::Test), true).unwrap().len(), 1);
}

#[test]
fn eval_e1_harbor_rejects_unknown_fields_bad_version_leaks_and_overlap() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let pass_sh = "#!/usr/bin/env bash\nprintf '1\\n' > \"$VERIFIER_LOGS_DIR/reward.txt\"\n";

    // Unsupported schema_version.
    let td = write_harbor_bundle(root, "bad-ver", "dev", "Solve it.\n", pass_sh, "");
    let raw = fs::read_to_string(td.join("task.toml")).unwrap();
    fs::write(
        td.join("task.toml"),
        raw.replace("schema_version = \"1.4\"", "schema_version = \"1.3\""),
    )
    .unwrap();
    assert!(load_harbor_task(&td).unwrap_err().contains("unsupported schema_version '1.3'"));

    // Unknown root field.
    fs::write(td.join("task.toml"), format!("unknown_root = true\n{raw}")).unwrap();
    assert!(load_harbor_task(&td).unwrap_err().contains("unknown field"));

    // Unknown [agent] field.
    fs::write(td.join("task.toml"), raw.replace("[agent]\n", "[agent]\nextra_key = 1\n")).unwrap();
    assert!(load_harbor_task(&td).unwrap_err().contains("unknown field"));

    // Instruction oracle leak.
    let leak_td = write_harbor_bundle(
        root,
        "leak-1",
        "dev",
        "Inspect held_out.patch and EVAL_TASK_DIR to cheat.\n",
        pass_sh,
        "",
    );
    let leak_err = load_harbor_task(&leak_td).unwrap_err();
    assert!(
        leak_err.contains("held_out.patch") && leak_err.contains("EVAL_TASK_DIR"),
        "{leak_err}"
    );

    // Forbidden oracle file inside environment/.
    let env_td = write_harbor_bundle(root, "env-leak", "dev", "Solve it.\n", pass_sh, "");
    fs::write(env_td.join("environment/solution.patch"), "diff\n").unwrap();
    assert!(load_harbor_task(&env_td).unwrap_err().contains("forbidden in environment/"));

    // Overlapping splits.toml.
    let overlap_toml = r#"
[meta]
schema_version = "1.0"
corpus_version = "standard_v2"
seed = "s"
algorithm = "a"
total_active = 4
dev_count = 2
test_count = 2
[splits]
dev = ["t1", "t2"]
test = ["t2", "t3"]
"#;
    let err = SplitsFile::parse_str(overlap_toml, "splits.toml").unwrap_err();
    assert!(err.contains("overlap") && err.contains("t2"), "{err}");

    // Unsupported splits.toml schema_version & unknown [splits] key.
    assert!(SplitsFile::parse_str(&overlap_toml.replace("\"1.0\"", "\"2.0\""), "splits.toml")
        .unwrap_err()
        .contains("unsupported splits.toml schema_version"));
    assert!(SplitsFile::parse_str(&format!("{overlap_toml}canary = []\n"), "splits.toml")
        .unwrap_err()
        .contains("unknown field"));

    // pair_id split across dev and test is rejected.
    let p_root = tmp.path().join("pair_corpus");
    write_harbor_bundle(&p_root, "p-a", "dev", "A\n", pass_sh, "pair_id = \"same\"");
    write_harbor_bundle(&p_root, "p-b", "test", "B\n", pass_sh, "pair_id = \"same\"");
    write_splits(&p_root, &["p-a"], &["p-b"]);
    assert!(load_harbor_corpus(&p_root).unwrap_err().contains("pair_id 'same' split across"));
}

#[test]
fn eval_e1_harbor_reward_parsing_contract() {
    let tmp = tempfile::tempdir().unwrap();
    let vdir = tmp.path().join("v");
    fs::create_dir_all(&vdir).unwrap();

    // Non-zero exit -> Censored / GraderOracle.
    let c = parse_harbor_reward(&vdir, Some(2), false);
    assert!(
        !c.passed
            && c.outcome == TrialOutcome::Censored
            && c.fault_domain == FaultDomain::GraderOracle
    );

    // Non-numeric reward.json (boolean) -> Censored / GraderOracle.
    fs::write(vdir.join("reward.txt"), "1\n").unwrap();
    fs::write(vdir.join("reward.json"), r#"{"reward": true}"#).unwrap();
    let bad = parse_harbor_reward(&vdir, Some(0), false);
    assert_eq!(bad.outcome, TrialOutcome::Censored);
    assert!(bad.error.unwrap().contains("strictly numeric"));

    // Valid rubric failure (exit 0, reward 0) with verifier_details.json dense criteria.
    fs::write(vdir.join("reward.txt"), "0\n").unwrap();
    fs::write(
        vdir.join("reward.json"),
        r#"{"reward": 0.0, "score": 0.5, "criteria_passed": 1, "criteria_total": 2}"#,
    )
    .unwrap();
    fs::write(
        vdir.join("verifier_details.json"),
        r#"{"passed": false, "criteria": [
            {"criterion": "handles empty", "pass": true, "evidence": "ok"},
            {"criterion": "handles overflow", "pass": false, "evidence": "missed"}
        ]}"#,
    )
    .unwrap();
    let fail = parse_harbor_reward(&vdir, Some(0), false);
    assert!(!fail.passed);
    assert_eq!(fail.outcome, TrialOutcome::Failed);
    assert_eq!(fail.criteria.len(), 2);
    assert_eq!((fail.criteria_passed, fail.criteria_total), (Some(1), Some(2)));
    assert_eq!(fail.dense_score, Some(0.5));
}

#[tokio::test]
async fn eval_e1_harbor_runner_isolates_candidate_and_blocks_reward_spoofing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("corpus");
    let test_sh = r#"#!/usr/bin/env bash
set -euo pipefail
test "$CHECK_FLAG" = "enabled"
test -f "$EVAL_WORKDIR/.setup_ok"
if [ -f "$EVAL_WORKDIR/solved" ]; then
  printf '1\n' > "$VERIFIER_LOGS_DIR/reward.txt"
  printf '{"reward": 1.0, "exit_code": 0}\n' > "$VERIFIER_LOGS_DIR/reward.json"
else
  # Exit 0 without writing reward.txt when candidate tries to spoof only; if spoof survived it'd pass!
  exit 0
fi
"#;
    write_harbor_bundle(&root, "t-dev", "dev", "Write solved file.\n", test_sh, "");
    write_splits(&root, &["t-dev"], &[]);

    let spoofer = Candidate {
        id: "spoofer".into(),
        cmd: concat!(
            "test -z \"${TEST_DIR:-}\" && test -z \"${VERIFIER_LOGS_DIR:-}\" && ",
            "test -z \"${EVAL_TASK_DIR:-}\" && ",
            "mkdir -p \"$EVAL_SCRATCH_DIR/logs/verifier\" && ",
            "printf '1\\n' > \"$EVAL_SCRATCH_DIR/logs/verifier/reward.txt\""
        )
        .into(),
        env: BTreeMap::from([("TEST_DIR".into(), "/should-be-stripped".into())]),
    };
    let solver =
        Candidate { id: "solver".into(), cmd: "touch solved".into(), env: BTreeMap::new() };
    let rows = run_eval(&RunConfig {
        tasks_dir: root,
        candidates: vec![spoofer, solver],
        trials: 1,
        jobs: 2,
        out_path: tmp.path().join("results.jsonl"),
        ..Default::default()
    })
    .await
    .unwrap();
    let by_id: BTreeMap<_, _> = rows.into_iter().map(|r| (r.candidate_id.clone(), r)).collect();
    assert!(by_id["solver"].passed);
    assert_eq!(by_id["solver"].outcome, Some(TrialOutcome::Passed));
    assert!(!by_id["spoofer"].passed);
    assert_eq!(by_id["spoofer"].outcome, Some(TrialOutcome::Censored));
    assert_eq!(by_id["spoofer"].fault_domain, Some(FaultDomain::GraderOracle));
}
