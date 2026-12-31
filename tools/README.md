# Impromptu Tools

Repository tooling consolidated under `tools/`, mirroring the `imp` CLI `Tools:`
group 1-to-1. The canonical user-facing installer stays at the repository root
(`install.sh`).

| Directory | CLI counterpart | Purpose |
| --- | --- | --- |
| `tools/verify/` | `imp verify` | Deterministic verification gates (`doctor.sh`, `compile.sh`, `test.sh`, `mutants.sh`, `pre_push_audit.sh`, `perf_ratchet.sh`, `verify_cloud_templates.sh`, `verify_ui_fast.sh`), shared helpers, ratchets, and their hermetic tests. See `tools/verify/README.md`. |
| `tools/eval/` | `imp eval` | Minimal generic evaluation runner crate (`impromptu_eval`, `eval` binary), reducers, and benchmark/regression suites (`agency_calibration`, `correctness`, `safety`, `spec_gap`). See `tools/eval/README.md`. |
| `tools/fuzz/` | — | Standalone `cargo-fuzz`-compatible boundary fuzz workspace (`impromptu_fuzz`), per-crate `fuzz_targets/fuzz_*.rs` binaries, `corpus/fuzz_*/*.seed` seed corpora, and deterministic PRNG smoke tests (`cargo test --manifest-path tools/fuzz/Cargo.toml --lib`; optional `--features libfuzzer` for `cargo fuzz run --fuzz-dir tools/fuzz`). |
| `tools/deploy/` | `imp deploy` | Cloud deployment templates (`tools/deploy/cloud/` for AWS, GCP, and Azure), deterministic `render.py`, `manifest.json`, systemd units, and `cloud_templates_test.py`. See `tools/deploy/cloud/README.md`. |
| `tools/ci/` | — | Release-decoupled GitHub Actions automation (`file_failure_issue.py` and `file_failure_issue_test.py`), invoked by `.github/workflows/ci-failure-issue.yml` to file, deduplicate, and auto-close CI and visual check failure issues on `main`. |
| `tools/scripts/` | — | Repository helper scripts, including the `tools/scripts/install.sh` forwarding entrypoint (delegating to root `install.sh`) and `tools/scripts/install_test.sh`. |

## Common commands

```sh
# Fast verification gates
./tools/verify/doctor.sh --strict
./tools/verify/pre_push_audit.sh --changed-only
./tools/verify/perf_ratchet.sh
./tools/verify/test_install.sh

# Evaluation runner
cargo run -p impromptu_eval --bin eval -- --help

# Cloud template drift check and self-test
./tools/verify/verify_cloud_templates.sh --self-test
```
