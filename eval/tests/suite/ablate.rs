use super::harbor::{write_harbor_bundle, write_splits};
use crate::common::TestEnv;
use impromptu_core::state::wire::{Caller, CommitOp, NodeQuery};
use impromptu_eval::{
    export_ablation_to_store, extract_final_message_from_store, open_export_store, read_records,
    resolve_protocol, run_ablation, validate_confounds, AblateCliArgs, AblateRunConfig,
    AblationLevel, BudgetMode, ConfoundCode, CorpusSplit, ExperimentBudget, ModelMap, ProtocolSpec,
    ResolveContext, ResolvedArm, NODE_KIND_EVAL_COMPARISON, NODE_KIND_EVAL_RUN,
    NODE_KIND_EVAL_TRIAL,
};
use impromptu_store::in_memory_store;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

fn write_exec(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn write_solo_protocol(path: &Path, bin: &Path, rev: &str) {
    fs::write(
        path,
        format!(
            r#"schema_version = 1
class = "solo_plan_verify"

[version]
protocol_id = "imp.solo"
semver_or_tag = "1.0.0"
vcs_rev = "{rev}"

[driver]
kind = "imp_cli"
bin = "{}"

[topology]
kind = "solo"
[topology.role]
role = "solo"
count = 1
model = {{ kind = "inherit_experiment" }}
workspace_mode = "shared"

[knobs."advisor.enabled"]
scope = "harness"
domain = {{ kind = "bool" }}
default = false
binding = {{ kind = "config_path", path = "models.advisor.enabled" }}
exercises = ["verification_rigor"]

[knobs."review.quorum"]
scope = "orchestration"
domain = {{ kind = "int", min = 0, max = 3 }}
default = 1
binding = {{ kind = "config_path", path = "plugins.review_gate.default_required_approvals" }}
exercises = ["review_rejection_loops"]
"#,
            bin.display()
        ),
    )
    .unwrap();
}

#[test]
fn eval_e1_ablate_confound_guards_l1_l2_l3() {
    let tmp = tempfile::tempdir().unwrap();
    let bin_a = tmp.path().join("bin-a");
    let bin_b = tmp.path().join("bin-b");
    write_exec(&bin_a, "#!/bin/sh\necho a\n");
    write_exec(&bin_b, "#!/bin/sh\necho b\n");
    let p_path = tmp.path().join("solo.toml");
    write_solo_protocol(&p_path, &bin_a, "git:111");
    let spec = ProtocolSpec::load_from_path(&p_path).unwrap();

    let mk_arm = |id: &str, model: &str, bin: &Path, rev: &str, split: CorpusSplit, tsha: &str| {
        let rp = resolve_protocol(
            &spec,
            &BTreeMap::new(),
            &ResolveContext {
                base_dir: tmp.path().to_path_buf(),
                models: ModelMap::with_default(model),
                bin_override: Some(bin.to_path_buf()),
                vcs_rev_override: Some(rev.into()),
                ..Default::default()
            },
        )
        .unwrap();
        ResolvedArm {
            id: id.into(),
            protocol: rp,
            split: Some(split),
            task_set_sha256: tsha.into(),
            task_ids: vec!["t1".into()],
            seed: 42,
            budget: ExperimentBudget::default(),
        }
    };

    let base = mk_arm("base", "model-a", &bin_a, "git:111", CorpusSplit::Dev, "sha-1");
    let drifted = mk_arm("treat", "model-b", &bin_b, "git:222", CorpusSplit::Test, "sha-2");
    let l1 = validate_confounds(
        AblationLevel::WithinProtocol,
        &[base.clone(), drifted],
        &BTreeSet::from(["advisor.enabled".into()]),
        BudgetMode::IsoBudget,
    );
    let codes: BTreeSet<_> = l1.findings.iter().map(|f| f.code).collect();
    assert!(codes.contains(&ConfoundCode::ModelDrift));
    assert!(codes.contains(&ConfoundCode::ArtifactDigestDrift));
    assert!(codes.contains(&ConfoundCode::VcsRevDrift));
    assert!(codes.contains(&ConfoundCode::SplitDrift));
    assert!(codes.contains(&ConfoundCode::TaskSetDrift));
    assert!(codes.contains(&ConfoundCode::UnexpectedResolvedDigestDrift));

    // L2 allows binary & vcs_rev drift, flags identical resolved_digest as no-op.
    let v2 = mk_arm("v2", "model-a", &bin_b, "git:222", CorpusSplit::Dev, "sha-1");
    let l2_ok = validate_confounds(
        AblationLevel::AcrossVersion,
        &[base.clone(), v2],
        &BTreeSet::new(),
        BudgetMode::IsoBudget,
    );
    assert!(l2_ok.is_clean());
    let l2_noop = validate_confounds(
        AblationLevel::AcrossVersion,
        &[base.clone(), mk_arm("same", "model-a", &bin_a, "git:111", CorpusSplit::Dev, "sha-1")],
        &BTreeSet::new(),
        BudgetMode::IsoBudget,
    );
    assert_eq!(l2_noop.identical_digest_arms, vec!["same"]);

    // L3 flags differing models as ModelCoupled.
    let l3_other = mk_arm("other", "model-b", &bin_b, "git:222", CorpusSplit::Dev, "sha-1");
    let l3 = validate_confounds(
        AblationLevel::CrossClass,
        &[base, l3_other],
        &BTreeSet::new(),
        BudgetMode::UnconstrainedPareto,
    );
    assert_eq!(l3.findings.len(), 1);
    assert_eq!(l3.findings[0].code, ConfoundCode::ModelCoupled);
}

#[tokio::test]
async fn eval_e1_ablate_l1_imp_cli_split_lock_resume_and_store_export() {
    let env = TestEnv::new();
    let root = env.tmp.path();
    let corpus = root.join("corpus");
    let test_sh = r#"#!/usr/bin/env bash
set -euo pipefail
if [ -f "$EVAL_WORKDIR/solved" ]; then
  printf '1\n' > "$VERIFIER_LOGS_DIR/reward.txt"
  printf '{"reward": 1.0, "score": 1.0, "criteria_passed": 2, "criteria_total": 2}\n' > "$VERIFIER_LOGS_DIR/reward.json"
else
  printf '0\n' > "$VERIFIER_LOGS_DIR/reward.txt"
  printf '{"reward": 0.0, "score": 0.5, "criteria_passed": 1, "criteria_total": 2}\n' > "$VERIFIER_LOGS_DIR/reward.json"
fi
"#;
    write_harbor_bundle(&corpus, "dev-1", "dev", "Solve task 1.\n", test_sh, "");
    write_harbor_bundle(&corpus, "dev-2", "dev", "Solve task 2.\n", test_sh, "");
    write_harbor_bundle(&corpus, "test-1", "test", "Held out.\n", test_sh, "");
    write_splits(&corpus, &["dev-1", "dev-2"], &["test-1"]);

    let mock_imp = root.join("mock-imp");
    write_exec(
        &mock_imp,
        r#"#!/usr/bin/env bash
set -euo pipefail
cfg=""
while [ $# -gt 0 ]; do
  case "$1" in
    --config) cfg="$2"; shift 2 ;;
    *) shift ;;
  esac
done
if grep -q 'enabled = true' "$cfg"; then
  touch solved
fi
printf '{"event":"eval.telemetry","tokens_in":100000,"tokens_cached":50000,"tokens_out":10000,"tokens_thought":5000,"cost_usd":0.0,"turns":2}\n' > "$EVAL_TELEMETRY_FILE"
printf '{"event":"run.done","output":"done"}\n'
"#,
    );
    let proto = root.join("solo.toml");
    write_solo_protocol(&proto, &mock_imp, "git:aaa");
    let prices = root.join("prices.toml");
    fs::write(
        &prices,
        r#"schema_version = 1
[models."model-a"]
input_per_million_usd = 2.0
cached_input_per_million_usd = 1.0
output_per_million_usd = 10.0
thought_per_million_usd = 4.0
"#,
    )
    .unwrap();
    let exp = root.join("exp.toml");
    fs::write(
        &exp,
        r#"schema_version = 1
id = "exp-advisor"
level = "within_protocol"
hypothesis = "Enabling advisor improves pass@1"
seed = 99
trials = 1
price_schedule = "prices.toml"

[models]
default = "model-a"

[design]
kind = "ofat"
base = "solo.toml"
[design.factors]
"advisor.enabled" = [false, true]

[gate]
bootstrap_resamples = 200
"#,
    )
    .unwrap();

    // Test-split guard fails closed without --allow-test-split.
    let bad_split = env.cli(&[
        "ablate",
        "--spec",
        exp.to_str().unwrap(),
        "--tasks",
        corpus.to_str().unwrap(),
        "--out-dir",
        root.join("out_bad").to_str().unwrap(),
        "--split",
        "test",
        "--dry-run",
    ]);
    assert!(!bad_split.status.success());
    assert!(String::from_utf8_lossy(&bad_split.stderr).contains("--allow-test-split"));

    // Run L1 ablation on dev split (default).
    let out_dir = root.join("out");
    let args = AblateCliArgs {
        spec: exp.clone(),
        tasks: corpus.clone(),
        out_dir: out_dir.clone(),
        jobs: 2,
        export_store_principal: "eval-runner".into(),
        ..Default::default()
    };
    let rep = run_ablation(&AblateRunConfig::from_cli(&args).unwrap()).await.unwrap();
    assert_eq!(rep.split, Some(CorpusSplit::Dev));
    assert_eq!(rep.task_ids, vec!["dev-1", "dev-2"]);
    assert_eq!(rep.executed_trials, 4);
    assert!(!rep.confounded);
    let cmp = rep.comparison.as_ref().unwrap();
    assert_eq!(cmp.arms[0].pass_at_1, 0.0);
    assert_eq!(cmp.arms[1].pass_at_1, 1.0);
    // 50k*2 + 50k*1 + 10k*10 + 5k*4 = 270k / 1M = $0.27
    assert!((cmp.arms[0].mean_cost_usd.unwrap() - 0.27).abs() < 1e-9);
    assert_eq!(cmp.arms[0].dense_score_macro, Some(0.5));
    assert_eq!(cmp.arms[1].dense_score_macro, Some(1.0));

    // Resume reuses all 4 cells keyed by (task_id, task_hash, resolved_digest, trial).
    let mut resume_args = args.clone();
    resume_args.resume = true;
    let rep2 = run_ablation(&AblateRunConfig::from_cli(&resume_args).unwrap()).await.unwrap();
    assert_eq!((rep2.executed_trials, rep2.reused_trials), (0, 4));

    // `eval compare` CLI recomputes paired stats from raw results.jsonl.
    let cmp_json: Value = serde_json::from_str(&env.cli_ok(&[
        "compare",
        out_dir.join("results.jsonl").to_str().unwrap(),
        "--baseline",
        "baseline",
        "--price-schedule",
        prices.to_str().unwrap(),
        "--bootstrap-resamples",
        "200",
        "--json",
    ]))
    .unwrap();
    assert_eq!(cmp_json["comparisons"][0]["mcnemar"]["n01"], 2);
    assert_eq!(cmp_json["comparisons"][0]["mcnemar"]["n10"], 0);

    // Store export: idempotent, NUL-stripped, strict-schema compatible.
    let store = in_memory_store();
    let caller = Caller::agent("eval-runner").unwrap();
    let mut recs = read_records(&out_dir.join("results.jsonl")).unwrap();
    recs[0].error = Some("has\0nul\0byte".into());
    let ex1 = export_ablation_to_store(&store, &caller, &rep, &recs).await.unwrap();
    assert_eq!((ex1.runs_written, ex1.trials_written, ex1.comparisons_written), (1, 4, 1));
    let ex2 = export_ablation_to_store(&store, &caller, &rep, &recs).await.unwrap();
    assert_eq!((ex2.runs_written, ex2.trials_written, ex2.comparisons_written), (0, 0, 0));
    assert_eq!(ex2.skipped_existing, 6);

    let trial_node = store.node_get(&ex1.trial_node_ids[0]).unwrap().unwrap();
    assert_eq!(trial_node.body["error"].as_str(), Some("hasnulbyte"));
    assert_eq!(
        store
            .node_query(NodeQuery { tags: vec![NODE_KIND_EVAL_RUN.into()], ..Default::default() })
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .node_query(NodeQuery { tags: vec![NODE_KIND_EVAL_TRIAL.into()], ..Default::default() })
            .unwrap()
            .len(),
        4
    );
    assert_eq!(
        store
            .node_query(NodeQuery {
                tags: vec![NODE_KIND_EVAL_COMPARISON.into()],
                ..Default::default()
            })
            .unwrap()
            .len(),
        1
    );

    // Embedded credentials in --export-store argv rejected; secret URL file accepted.
    let cred_err =
        open_export_store(Some("postgres://u:s3cr3t@db.example.com/eval"), None, None).unwrap_err();
    assert!(cred_err.contains("embeds credentials") && !cred_err.contains("s3cr3t"), "{cred_err}");
    let url_file = root.join("store.url");
    fs::write(&url_file, "memory://\n").unwrap();
    assert!(open_export_store(None, Some(&url_file), None).is_ok());
}

#[tokio::test]
async fn eval_e1_ablate_l3_store_topology_and_confounded_cli_flag() {
    let env = TestEnv::new();
    let root = env.tmp.path();
    let corpus = root.join("corpus");
    let test_sh = r#"#!/usr/bin/env bash
set -euo pipefail
if [ -f "$EVAL_WORKDIR/worker.ok" ] && [ -f "$EVAL_WORKDIR/reviewer.ok" ]; then
  printf '1\n' > "$VERIFIER_LOGS_DIR/reward.txt"
else
  printf '0\n' > "$VERIFIER_LOGS_DIR/reward.txt"
fi
"#;
    write_harbor_bundle(&corpus, "dev-1", "dev", "Collaborate.\n", test_sh, "");
    write_splits(&corpus, &["dev-1"], &[]);

    let mock_bin = root.join("mock-actor");
    write_exec(
        &mock_bin,
        r#"#!/usr/bin/env bash
set -euo pipefail
role="${EVAL_ACTOR_ROLE:-solo}"
touch "${role}.ok"
printf '{"event":"eval.telemetry","tokens_in":100,"tokens_out":25,"turns":1}\n' > "$EVAL_TELEMETRY_FILE"
if [ "$role" = "lead" ]; then
  # Simulate a dynamically spawned ephemeral worker directory under actors/.
  dyn="$(dirname "$(dirname "$EVAL_TELEMETRY_FILE")")/dyn-worker-9"
  mkdir -p "$dyn"
  printf '{"event":"eval.telemetry","tokens_in":50,"tokens_out":10,"turns":1}\n' > "$dyn/telemetry.jsonl"
  printf 'lead final answer\n'
fi
"#,
    );
    write_solo_protocol(&root.join("solo.toml"), &mock_bin, "git:1");
    fs::write(
        root.join("triad.toml"),
        format!(
            r#"schema_version = 1
class = "lead_worker_reviewer"

[version]
protocol_id = "imp.triad"
semver_or_tag = "1.0.0"
vcs_rev = "git:1"

[driver]
kind = "store_topology"
bin = "{}"
store_backend = "sqlite"
keep_alive = false

[topology]
kind = "static_graph"
entry_role = "lead"

[[topology.roles]]
role = "lead"
count = 1
model = {{ kind = "inherit_experiment" }}

[[topology.roles]]
role = "worker"
count = 1
harness = "solo.toml"
model = {{ kind = "inherit_experiment" }}

[[topology.roles]]
role = "reviewer"
count = 1
model = {{ kind = "inherit_experiment" }}
"#,
            mock_bin.display()
        ),
    )
    .unwrap();
    let exp = root.join("l3.toml");
    fs::write(
        &exp,
        r#"schema_version = 1
id = "exp-l3"
level = "cross_class"
trials = 1
[models]
default = "model-a"
[design]
kind = "arms"
[[design.arms]]
id = "solo"
protocol = "solo.toml"
[[design.arms]]
id = "triad"
protocol = "triad.toml"
[gate]
bootstrap_resamples = 100
"#,
    )
    .unwrap();

    let out_dir = root.join("out_l3");
    let rep = run_ablation(
        &AblateRunConfig::from_cli(&AblateCliArgs {
            spec: exp,
            tasks: corpus.clone(),
            out_dir: out_dir.clone(),
            jobs: 1,
            export_store_principal: "eval-runner".into(),
            ..Default::default()
        })
        .unwrap(),
    )
    .await
    .unwrap();
    let recs: BTreeMap<_, _> = read_records(&out_dir.join("results.jsonl"))
        .unwrap()
        .into_iter()
        .map(|r| (r.candidate_id.clone(), r))
        .collect();
    assert!(!recs["solo"].passed);
    assert!(recs["triad"].passed);
    // 3 standing actors (100 in, 25 out) + 1 dynamic worker (50 in, 10 out) = 350 in, 85 out.
    assert_eq!(recs["triad"].telemetry.tokens_in, Some(350));
    assert_eq!(recs["triad"].telemetry.tokens_out, Some(85));
    assert_eq!(recs["triad"].telemetry.turns, Some(4));
    assert!(!rep.confounded);

    // Confounded L1 CLI fails closed, then succeeds with --allow-confounded and stamps report.
    let conf_exp = root.join("conf.toml");
    fs::write(
        &conf_exp,
        r#"schema_version = 1
id = "exp-conf"
level = "within_protocol"
trials = 1
[models]
default = "model-a"
[design]
kind = "arms"
declared_factors = ["advisor.enabled"]
[[design.arms]]
id = "base"
protocol = "solo.toml"
[[design.arms]]
id = "treat"
protocol = "solo.toml"
model_override = "model-b"
[design.arms.overrides]
"advisor.enabled" = true
"#,
    )
    .unwrap();
    let fail = env.cli(&[
        "ablate",
        "--spec",
        conf_exp.to_str().unwrap(),
        "--tasks",
        corpus.to_str().unwrap(),
        "--out-dir",
        root.join("out_conf").to_str().unwrap(),
        "--dry-run",
    ]);
    assert!(!fail.status.success());
    assert!(String::from_utf8_lossy(&fail.stderr).contains("ModelDrift"));

    let stamped: Value = serde_json::from_str(&env.cli_ok(&[
        "ablate",
        "--spec",
        conf_exp.to_str().unwrap(),
        "--tasks",
        corpus.to_str().unwrap(),
        "--out-dir",
        root.join("out_conf").to_str().unwrap(),
        "--dry-run",
        "--allow-confounded",
        "--confound-reason",
        "intentional-smoke",
        "--json",
    ]))
    .unwrap();
    assert_eq!(stamped["confounded"], true);
    assert_eq!(stamped["allow_confounded"], true);
    assert_eq!(stamped["confound_reason"], "intentional-smoke");

    // Store-based FinalMessage extraction (zero raw SQL).
    let store = in_memory_store();
    let caller = Caller::agent("lead").unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[CommitOp::PutNode {
                id: Some("final-response".into()),
                tags: vec!["response".into()],
                owner: caller.principal.clone(),
                body: json!({"content": "verified report"}),
            }],
        )
        .unwrap();
    assert_eq!(extract_final_message_from_store(&store).as_deref(), Some("verified report"));
}
