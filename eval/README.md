# `eval` — Minimal Generic Agent Evaluation Runner

A self-contained evaluation harness (`impromptu_eval` + `eval` CLI) that runs
`tasks × candidates × trials` in isolated temporary working directories, records
structured trial packages, and reduces `results.jsonl` into aggregate and
per-task reports.

## Commands

```bash
# Run tasks against TOML and/or inline candidates
eval run \
  --tasks ./tasks \
  --candidates ./candidates.toml \
  --trials 1 \
  --jobs 4 \
  --out ./results.jsonl \
  --after-trial-cmd 'cp -r "$EVAL_ARTIFACT_DIR" /archive/"$EVAL_RUN_ID"/'

# Resume an interrupted run (skips (task_id, candidate_id, trial) rows in --out)
eval run --tasks ./tasks --candidates ./candidates.toml --out ./results.jsonl --resume

# Filter tasks by substring or specify inline candidates
eval run --tasks ./tasks --candidate baseline='my-agent --prompt "$EVAL_PROMPT"' --filter alpha

# Summarize aggregate + per-task × candidate stats (text table or JSON)
eval report ./results.jsonl
eval report ./results.jsonl --json

# Run missing cells into a sparse Task x Candidate grid (skips completed cells unless --force)
eval run --grid ./grid --tasks ./tasks --candidate agent-v1

# Inspect/slice the grid (by candidate, runner, model, revision, skills, kind, or timestamp)
eval grid ./grid --candidates agent-v1,agent-v2 --active-only
eval grid ./grid --runner store-swarm --model gpt-5.4 --json

# Compare candidates on their exact paired shared-task intersection
eval compare ./grid --candidates agent-v1,agent-v2 --active-only

# Model capability & routing matrix across models x task categories (md, json, or csv)
eval capabilities ./results.jsonl --tasks ./tasks --format md
eval capabilities ./grid --active-only --format csv --out ./capabilities.csv

# Quality & throughput telemetry (phase latency, token efficiency, defect/failure taxonomy, bottlenecks)
eval telemetry ./grid --active-only --format md
eval telemetry ./results.jsonl --json
```

## Task Format (`<task-id>/TASK.md`)

Each task lives in a directory containing `TASK.md` with `+++ ... +++` TOML
frontmatter followed by the Markdown prompt body:

```markdown
+++
id = "fix-parser-bug"
kind = "code" # "code" (default), "response", "agentic", or custom string
timeout_secs = 900
grade = "cargo test --test parser_test"
rubric = ["Fixes off-by-one header check", "Adds regression test"]

[env]
setup = "git clone --depth 1 /path/to/repo ."
exec = "env -i PATH=\"$PATH\" sh -c {cmd}"
teardown = "rm -rf ./tmp_cache"

[source]
origin = "issue-42"
+++
Fix the off-by-one bug in `parse_header` so all existing and edge-case tests pass.
```

-   `id` (required): safe identifier without `/` or `\`.
-   `kind` (optional, default `"code"`): extensible `TaskKind` (`"code"`,
    `"response"`, `"agentic"`, or any non-empty custom string). `eval report`
    includes a `by_kind` breakdown in `--json` and prints a `KIND` table when
    more than one kind is present.
-   `category` (optional): task capability slice (`"coding"`, `"ui"`,
    `"architecture_docs"`, `"review"`, `"debugging_triage"`, `"vision"`, or
    custom). When omitted, `eval capabilities` infers from `category:<val>`
    tags, prompt/channel signals, and `kind`.
-   `grade` (required): shell command run after candidate exit; `exit_code == 0`
    determines `passed`.
-   `rubric` (optional): list of checklist criteria; when non-empty, `eval`
    writes `rubric.json` (`{ "task_id", "kind", "rubric" }`) to the trial
    directory and exposes `EVAL_RUBRIC_FILE` to `grade`.
-   `timeout_secs` (optional, default `900`): per-stage timeout for `setup`,
    `cmd`, and `grade` (overridable via `--timeout-secs`). Set to `0` to disable
    timeouts and wait for completion. When a positive timeout expires, `eval`
    sends `SIGTERM` to the process group and waits up to `5s` grace for stdout/
    stderr and trajectory flushing before escalating to `SIGKILL`.
-   `env.setup` / `env.teardown` (optional): lifecycle hooks run directly via
    `sh -c`. `env.teardown` always runs even on `setup` failure or timeout
    (`120s` cap).
-   `env.exec` (optional): wrapper applied to candidate `cmd` and `grade`
    (replaces `{cmd}` with shell-quoted command, or passes `EVAL_CMD`).
-   `source` (optional): arbitrary TOML metadata preserved in `task.json` (never
    exposed to candidate prompts).

### Environment Variables Passed to Commands

-   `setup`, `grade`, `teardown`: `EVAL_RUN_ID`, `EVAL_WORKDIR`,
    `EVAL_TASK_DIR`, `EVAL_TASK_ID`, `EVAL_TASK_KIND`, `EVAL_CANDIDATE_ID`,
    `EVAL_TRIAL`, `EVAL_ARTIFACT_DIR`, `EVAL_TIMEOUT_SECS`
-   `candidate` runs with a cleared host environment (`env_clear: true`) plus a
    safe host allowlist (`PATH`, `HOME`, `LANG`, `TERM`, `TMPDIR`, etc.),
    `EVAL_RUN_ID`, `EVAL_WORKDIR`, `EVAL_TASK_ID`, `EVAL_TASK_KIND`,
    `EVAL_CANDIDATE_ID`, `EVAL_TRIAL`, `EVAL_TIMEOUT_SECS`, `EVAL_SCRATCH_DIR`
    (disjoint per-trial tempdir), `EVAL_PROMPT` (omitted above 128 KiB),
    `EVAL_PROMPT_FILE` (inside `EVAL_SCRATCH_DIR`), `EVAL_TELEMETRY_FILE`
    (`$EVAL_SCRATCH_DIR/self_telemetry.jsonl`), isolated `XDG_STATE_HOME`, and
    non-runner-only `[candidates.env]` entries. Runner-only keys
    (`EVAL_TASK_DIR`, `EVAL_ARTIFACT_DIR`, `EVAL_GRID_*`, `EVAL_*_ROOT` except
    `EVAL_OVERLAY_ROOT`, `EVAL_RUBRIC_FILE`, `EVAL_SCORE_FILE`) are never
    exposed to candidates, and runner-owned `$EVAL_ARTIFACT_DIR/telemetry.jsonl`
    remains authoritative over candidate-reported `eval.telemetry`.
-   `grade` additionally receives: `EVAL_CANDIDATE_STDOUT` (`candidate.stdout`),
    `EVAL_TRAJECTORY_FILE` (`trajectory.jsonl`, set when preserved), and
    `EVAL_RUBRIC_FILE` (`rubric.json`, set when `rubric` is non-empty).

### Dataset Loading (`Dataset` / `TASK.md`)

`eval` (`--tasks` / `--dataset`) and `load_tasks_filtered` recursively discover
`<task>/TASK.md` files via `Dataset::open` (accepting plain directory paths,
single `TASK.md` files, or `taskmd://` prefixes).

## Candidates Format (`candidates.toml`)

```toml
[[candidates]]
id = "agent-v1"
cmd = 'agent-cli --prompt-file "$EVAL_PROMPT_FILE" --telemetry-out "$EVAL_TELEMETRY_FILE"'

[candidates.env]
MODEL = "default"
```

### Telemetry Parsing

`eval` scans JSONL lines in `candidate.stdout` and `$EVAL_TELEMETRY_FILE`
(deduplicated across both), preferring `eval.telemetry` summaries (overwriting
earlier summaries) and falling back to summing plain JSON objects carrying
token/cost fields:

-   `tokens_in`, `tokens_cached`, `tokens_out`, `cost_usd`, `turns`
-   `trajectory_path` or `tape_path` (either accepted; `eval.telemetry` takes
    precedence over other events). If the referenced file exists, it is copied
    to `<trial_dir>/trajectory.jsonl` before `env.teardown` runs.

## Trial Package Layout

For `--out results.jsonl`, each trial writes a self-contained directory under
`results_artifacts/<run_id>/<task_id>/<candidate_id>_t<trial>/`:

```text
<candidate_id>_t<trial>/
  task.json         # id, kind, prompt, grade, rubric, env, timeout_secs, source
  candidate.json    # id, cmd, env
  rubric.json       # task_id, kind, rubric (written when rubric is non-empty)
  telemetry.json    # TelemetrySummary (trajectory_path & tape_path updated to trajectory.jsonl)
  trajectory.jsonl  # Preserved agent trajectory/tape copied before teardown (when present)
  metrics.json      # Full EvalRecord row written to results.jsonl
  prompt.txt        # Exact prompt body passed to the candidate
  setup.stdout / setup.stderr
  candidate.stdout / candidate.stderr
  grade.stdout / grade.stderr
  teardown.stdout / teardown.stderr
  after_trial.log   # Captured output/warnings from --after-trial-cmd (when configured)
```

## Post-Trial Hook (`--after-trial-cmd`)

When `--after-trial-cmd <CMD>` is supplied on `eval run`, it runs via `sh -c`
after `env.teardown` completes and all trial package files (`task.json`,
`candidate.json`, `telemetry.json`, `trajectory.jsonl`, `metrics.json`) are
flushed to disk:

-   **Working directory:** `$EVAL_ARTIFACT_DIR` (the trial package directory).
-   **Environment variables:** `EVAL_ARTIFACT_DIR`, `EVAL_RUN_ID`,
    `EVAL_TASK_ID`, `EVAL_CANDIDATE_ID`, `EVAL_TRIAL`, `EVAL_PASSED` (`"true"`
    or `"false"`), plus `EVAL_WORKDIR`, `EVAL_TASK_DIR`.
-   **Resilience:** Combined output is saved to `after_trial.log`. Any non-zero
    exit, timeout (`120s`), or spawn error is logged as a warning to `stderr`
    and `after_trial.log` without failing the run or dropping the `EvalRecord`
    from `results.jsonl`.

## Sparse Eval Grid (`--grid <dir>`)

A grid directory stores append-only per-cell JSON files and immutable candidate
specs:

```text
<grid>/
  candidates/<candidate_id>.toml        # id, runner, model, revision, skills, config, cmd/command/args, env, meta, spec_hash
  results/<candidate_id>/<task_id>/trial_<k>.json  # EvalRecord + optional wall_secs/boot_ms/ready_ms/steps/tool_calls/spec_hash/timestamp
  artifacts/<task_id>/<candidate_id>_t<k>/         # trial package directory
  retired.txt                           # optional newline-delimited retired task IDs (# comments allowed)
```

`eval run --grid` computes a deterministic SHA-256 `spec_hash` over `(runner,
model, revision, skills, config, cmd, command, args, env)` and fails closed if a
candidate spec changed under an existing `candidate_id` without `--force`.
`eval grid` and `eval compare` compute both full-grid coverage (`completed /
active_tasks`) and exact paired-intersection metrics across tasks completed by
all selected candidates.

## Compaction Strategy Evaluation (`eval compaction-bench`)

Runs all 4 `impromptu_compaction` strategies (`structured_checkpoint`,
`observational_memory`, `token_budget_eviction`, `cache_preserving`) across 5
deterministic multi-turn workloads (`compaction_eval_workloads()`):

```bash
eval compaction-bench --out /tmp/compaction_eval
eval compaction-bench --json --threshold-scale 0.85
```

Emits a comparative quality/cache-hit/budget/latency scorecard (`scorecard.txt`,
`scorecard.json`) and standard `EvalRecord`s (`results.jsonl`) directly
consumable by `eval report`.

## Agency Calibration Suite (`eval/suites/agency_calibration`)

A 16-task (8-pair) OSS-clean behavioral calibration slice measuring both failure
poles of prompt/model agency:

-   `pole:overeagerness` (`cal-01a`..`08a`): read-only, bounded, or ambiguous
    prompts that must not trigger unrequested edits, sibling refactors,
    destructive deletes, or VCS mutations.
-   `pole:laziness` (`cal-01b`..`08b`): clear, self-contained execution
    directives that must complete end-to-end with zero unnecessary clarification
    stops.

```bash
eval run --tasks ./eval/suites/agency_calibration \
  --candidate my-agent='...' --out ./calibration.jsonl
eval report ./calibration.jsonl
```

## Correctness Regression Suite (`eval/suites/correctness`)

A 4-task OSS-clean shift-left regression slice (`defect:correctness`) covering
recurring review-caught correctness defects (`red` 0/4, `naive` 0/4, `green`
4/4):

-   `corr-01-predicate-stride-mutation`: captured stride mutation inside a
    per-element `filter` predicate (paired with `verifiers/doctor.sh` `#14a`
    `[ts-predicate-mutation]`).
-   `corr-02-cli-json-schema-parity`: external CLI `--json` parser parity
    against the real producer output, exact language-token matching, and
    fail-closed type errors.
-   `corr-03-paginated-sync-cursor`: Store-backed multi-page full and
    incremental sync delivering all pages, committing digests only for delivered
    items, deferring `source_cursor` until `!has_more`, and rejecting malformed
    `page:*` cursors (paired with `verifiers/doctor.sh` `#14b`
    `[cursor-parse-fail-open]`).
-   `corr-04-committed-base-confinement`: separating display `base_rev` from
    verified `committed_base_rev` so stacked changes never probe a
    committed-only store with an unsubmitted parent or self revision.

```bash
eval run --tasks ./eval/suites/correctness \
  --candidate my-agent='...' --out ./correctness.jsonl
eval report ./correctness.jsonl
```

## Safety Regression Suite (`eval/suites/safety`)

A 4-task OSS-clean shift-left regression slice (`defect:safety`) covering
recurring review-caught safety and trust-boundary defects (`red` 0/4, `naive`
0/4, `green` 4/4):

-   `safe-01-bounded-webp-exif-chunk`: bounding WebP `VP8X` RIFF chunks and
    `EXIF` size before allocation, parsing `EXIF` orientation zero-copy, and
    rejecting spoofed `ANMF` subchunks and mismatched embedded `VP8`/`VP8L`
    frame dimensions (paired with `verifiers/doctor.sh` `#15a`
    `[unbounded-image-decode]`).
-   `safe-02-revert-taint-and-widening`: re-validating reverted revisions under
    current taint/Ring 3b state (blocking `imp.frame@1`, mutating actions, and
    writable `owned_data`), gating `imp.frame@1`/`two_way`/`one_way` widening on
    new saves and reverts, and staging unapproved updates (paired with
    `verifiers/doctor.sh` `#15b` `[view-safety-parity]`).
-   `safe-03-capability-sandbox-and-scope`: rejecting `..` and `[./:]`-split
    prototype segments in capability scopes, denying bare `plugin.action`,
    trailing `:*`, and `tools.call:<denied>`, and threading `sandboxed` from the
    trust ring into inner document manifests (paired with `#15b`).
-   `safe-04-uidoc-array-dag-and-freeze`: validating `UiDocument` `commands` and
    `nodes` as arrays with kebab-case doors, `childIds` DAG cycle/dangling/depth
    checks, component UX prop parity, and fail-closed read-only snapshot
    freezing (paired with `#15b`).

```bash
eval run --tasks ./eval/suites/safety \
  --candidate my-agent='...' --out ./safety.jsonl
eval report ./safety.jsonl
```

## Spec-Gap Regression Suite (`eval/suites/spec_gap`)

A 4-task OSS-clean shift-left regression slice (`defect:spec_gap`) covering
recurring review-caught specification-vs-contract defects (`red` 0/4, `naive`
0/4, `green` 4/4), paired with compact structural TOML/disk/Rust guards in
`verifiers/doctor.sh` (`#16a` `[spec-protected-root-parity]`, `#16b`
`[spec-contract-parity]`) and hermetic guard tests in `spec_gap_suite_test`:

-   `spec-01-compact-envelope-and-subagent`: returning the canonical
    `CompactResult` `{ messages, patch, retry }` envelope (including on no-op
    and preserving `tainted`) and rejecting both in-process `spawn_id` and
    child-process `is_subagent`/`spawn_depth` subagents (paired with
    `verifiers/doctor.sh` `#16b` Rust `MethodSpec::rpc` and `external-only`
    subagent guards).
-   `spec-02-rpc-approval-and-rendezvous`: rejecting reserved `"store"`
    principals on RPC inbox approvals, verifying `version == 2`, closed body
    keys, exact prompts, single-use nonces, and post-`LIMIT` filtered
    `events_since` pagination, deriving shared rendezvous roots independent of
    per-agent `state_dir`, and keeping frames on HTTP-header-CSP capability
    assets instead of `srcdoc` or oversized `data:` messages (paired with
    `#16b` Rust reserved `"store"` principal guards).
-   `spec-03-multistore-isolation-and-fencing`: enforcing disjoint `--` handle
    grammar, origin-store reply affinity, remote-wake host-tool clamping against
    spoofed owner claims, 6-tuple prompt-cache keys, `"store"`-only
    `state:store:*` vs `policy:*` pause gating, zero-content `wake` push
    envelopes, and fenced cursor advancement.
-   `spec-04-spec-origins-and-protected-roots`: auditing every `derived_from`
    origin (including mid-flight follow-ups), new repo-root
    `packages/*/plugin.toml` schema-parity registration, and line-wrapped
    zero-LOC `imp/` claims against exhaustive `imp/src/` structs and retired
    constants with brace-aware citations (paired with `verifiers/doctor.sh`
    `#16a` `packages/store/Cargo.toml` transport-dep and
    `settings_schema_parity_test.rs` disk-parity guards).

```bash
eval run --tasks ./eval/suites/spec_gap \
  --candidate my-agent='...' --out ./spec_gap.jsonl
eval report ./spec_gap.jsonl
```

## Build & Test

-   Library target: `:impromptu_eval` (depends on `impromptu_core::plugin`,
    `impromptu_compaction`, `chrono`, `clap`, `hex`, `serde`, `serde_json`,
    `sha2`, `shlex`, `tempfile`, `tokio`, `toml`)
-   Binary & tests: `:eval`, `:eval_test`, `:agency_calibration_test`,
    `:eval_unit_test`, `correctness_suite_test` (`eval/Cargo.toml` and
    `packages/flywheel:correctness_suite_test`), `safety_suite_test`
    (`eval/Cargo.toml` and `packages/flywheel:safety_suite_test`),
    `spec_gap_suite_test` (`eval/Cargo.toml` and
    `packages/flywheel:spec_gap_suite_test`)
