#!/usr/bin/env bash
# Hermetic deterministic RED->GREEN regression tests for tools/verify/coverage.sh
# and tools/verify/_coverage.py. Zero network calls; cleans up all temp files.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
COV_SH="${SCRIPT_DIR}/coverage.sh"
ENGINE_PY="${SCRIPT_DIR}/_coverage.py"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
PYTHON_BIN="${PYTHON3_BIN:-python3}"
if [[ "${PYTHON_BIN}" == */* && "${PYTHON_BIN}" != /* ]]; then
  PYTHON_BIN="$(pwd)/${PYTHON_BIN}"
  export PYTHON3_BIN="${PYTHON_BIN}"
fi

if [[ ! -f "${COV_SH}" || ! -f "${ENGINE_PY}" ]]; then
  echo "FAIL: missing ${COV_SH} or ${ENGINE_PY}" >&2
  exit 1
fi

TMP_ROOT="$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/coverage_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0
FAIL_COUNT=0
LAST_OUT=""
LAST_RC=0

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  echo "  ✓ $1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  echo "  ✗ $1" >&2
  if [[ $# -ge 2 ]]; then
    printf '%s\n' "$2" | sed 's/^/      /' >&2
  fi
}

run_cov() {
  local rc=0
  LAST_OUT="$(env -u IMPROMPTU_COVERAGE_RATCHET_CHANGE -u IMPROMPTU_COVERAGE_RATCHET_REASON \
    bash "${COV_SH}" "$@" 2>&1)" || rc=$?
  LAST_RC="${rc}"
}

expect_pass() {
  local label="$1"
  shift
  run_cov "$@"
  if [[ "${LAST_RC}" -eq 0 ]]; then
    pass "${label}"
  else
    fail "${label} (expected rc=0, got rc=${LAST_RC})" "${LAST_OUT}"
  fi
}

expect_fail_contains() {
  local label="$1"
  local needle="$2"
  shift 2
  run_cov "$@"
  if [[ "${LAST_RC}" -ne 0 && "${LAST_OUT}" == *"${needle}"* ]]; then
    pass "${label}"
  else
    fail "${label} (expected rc!=0 containing '${needle}', got rc=${LAST_RC})" "${LAST_OUT}"
  fi
}

# Build a synthetic workspace exercising dynamic Cargo.toml discovery across
# core/, state/*, agent/*, packages/*, clients/web/, and imp/ (plus excluded dir
# and test-support crate).
WS="${TMP_ROOT}/ws"
mkdir -p \
  "${WS}/core/src" \
  "${WS}/state/store/src" "${WS}/state/store/tests" \
  "${WS}/agent/runtime/src" "${WS}/agent/runtime/ui/tests" \
  "${WS}/packages/acp/src" "${WS}/packages/acp/tests" \
  "${WS}/packages/excluded_pkg/src" \
  "${WS}/imp/src/cli" "${WS}/imp/tests/common/src" \
  "${WS}/clients/web/core/dist" "${WS}/clients/web/dist" \
  "${WS}/clients/web/gallery/fixtures" "${WS}/clients/web/tests" \
  "${WS}/fuzz/fuzz_targets" \
  "${WS}/tools/verify"

cat > "${WS}/Cargo.toml" <<'EOF'
[workspace]
resolver = "2"
members = [
  "core",
  "imp",
  "imp/tests/common",
  "state/*",
  "agent/*",
  "packages/*",
]
exclude = ["packages/excluded_pkg"]
EOF

cat > "${WS}/core/Cargo.toml" <<'EOF'
[package]
name = "impromptu_core"
version = "0.0.1"
[dependencies]
toml = "1"
EOF
cat > "${WS}/core/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 { a + b }
EOF
cat > "${WS}/core/src/protocol.rs" <<'EOF'
pub fn proto() -> bool { true }
EOF
cat > "${WS}/core/src/types.rs" <<'EOF'
// fn comment_only() {}
pub use crate::add;
pub struct Wire { pub id: u64 }
pub const NOTE: &str = "fn in_string() {}";
pub trait Codec { fn encode(&self, buf: [u8; 4]); }
EOF
cat > "${WS}/core/src/tests.rs" <<'EOF'
#[test] fn ignored_test_file() {}
EOF

cat > "${WS}/state/store/Cargo.toml" <<'EOF'
[package]
name = "impromptu_store"
version = "0.0.1"
[features]
sqlite = []
[dependencies]
rusqlite = "0.40"
EOF
cat > "${WS}/state/store/src/lib.rs" <<'EOF'
pub fn open() -> bool { true }
EOF
cat > "${WS}/state/store/tests/store_property_test.rs" <<'EOF'
use proptest::prelude::*;
use stateright::Model;
#[test]
fn prop_one() {}
#[tokio::test]
async fn prop_two() {}
EOF

cat > "${WS}/agent/runtime/Cargo.toml" <<'EOF'
[package]
name = "impromptu_agents"
version = "0.0.1"
EOF
cat > "${WS}/agent/runtime/src/lib.rs" <<'EOF'
pub fn run() {}
EOF
cat > "${WS}/agent/runtime/plugin.toml" <<'EOF'
[ui]
entry = "ui/dist/index.js"
[[ui.pages]]
id = "runtimes"
widget = "agents.runtimes"
[[ui.blocks]]
kind = "agents.runtimes"
EOF
cat > "${WS}/agent/runtime/ui/panel.ts" <<'EOF'
// Comment mentioning '/api/comment_only' must be ignored.
/* Block comment mentioning '/api/block_only' must be ignored. */
export const GLOB_STR = '/api/v1/*';
export const OP_SECRET_SET = 'setup.secret_set_sealed' as const;
export async function load(client: any, ds: any, id: string) {
  await client.fetch('/api/agents');
  await client.fetch(`/api/agents/${encodeURIComponent(id)}/status?x=1`);
  await client.fetch('/api' + '/v1/events');
  await dispatchAgentCommand(client, ds, { op: 'setup.list', params: {} });
  await dispatchAgentsDirectCommand(client, ds, 'session.revert', 'two_way', {});
  return { op: 'read', glob: GLOB_STR, note: '*/' };
}
EOF
cat > "${WS}/agent/runtime/ui/unloaded.ts" <<'EOF'
// comment line
export function dead() {
  return 42;
}
EOF
cat > "${WS}/agent/runtime/ui/tests/panel.test.ts" <<'EOF'
// Comment mentioning 'session.revert' must NOT count as coverage.
const glob = '/api/v1/*';
const ok = ['agents.runtimes', 'imp-button', '/api/agents', '/api/agents/a1/status', '/api/v1/events', 'setup.list', 'read', OP_SECRET_SET, glob, '*/'];
EOF

cat > "${WS}/packages/acp/Cargo.toml" <<'EOF'
[package]
name = "impromptu_acp"
version = "0.0.1"
EOF
cat > "${WS}/packages/acp/src/lib.rs" <<'EOF'
pub fn acp() {}
EOF
cat > "${WS}/packages/acp/tests/fake_acp_server.rs" <<'EOF'
pub fn fake() {}
EOF
cat > "${WS}/packages/acp/tests/acp_test.rs" <<'EOF'
#[test] fn works() {}
EOF

cat > "${WS}/packages/excluded_pkg/Cargo.toml" <<'EOF'
[package]
name = "excluded_pkg"
version = "0.0.1"
EOF

cat > "${WS}/imp/Cargo.toml" <<'EOF'
[package]
name = "impromptu"
version = "0.0.1"
EOF
cat > "${WS}/imp/tests/common/Cargo.toml" <<'EOF'
[package]
name = "agent_test_common"
version = "0.0.1"
EOF
cat > "${WS}/imp/tests/common/src/lib.rs" <<'EOF'
pub fn helper() {}
EOF
cat > "${WS}/imp/src/cli/mod.rs" <<'EOF'
#[derive(Subcommand, Clone)]
pub enum EngineCommand {
    Up(UpArgs),
    #[cfg(feature = "state")]
    State(Box<ServeStateArgs>),
    #[cfg(not(feature = "state"))]
    State(DisabledCommandArgs),
    #[command(hide = true)]
    Run,
}
pub struct ServeStateArgs {
    #[command(flatten)]
    pub state: StateArgs,
}
pub struct StateArgs {
    #[command(subcommand)]
    pub command: Option<StateSubcommand>,
}
#[derive(Subcommand, Clone)]
pub enum StateSubcommand {
    Seed,
    #[command(name = "bump-epoch")]
    BumpEpoch,
}
EOF
cat > "${WS}/imp/tests/cli_test.rs" <<'EOF'
#[test]
fn cli_smoke() {
    let _ = ["imp", "up"];
    let _ = ["imp", "state", "seed"];
    let _ = StateSubcommand::BumpEpoch;
}
EOF

cat > "${WS}/clients/web/core/client.ts" <<'EOF'
export function hello() { return 'hi'; }
EOF
cat > "${WS}/clients/web/gallery/fixtures/demo.fixture.ts" <<'EOF'
export const demo = 1;
EOF
cat > "${WS}/clients/web/dist/custom-elements.json" <<'EOF'
{
  "modules": [
    {
      "path": "components/button.ts",
      "declarations": [
        { "tagName": "imp-button" },
        { "tagName": "imp-tab" },
        { "tagName": "imp-tabs" }
      ]
    }
  ]
}
EOF
cat > "${WS}/clients/web/tests/invariants.test.ts" <<'EOF'
// [INV-LAYOUT-01]
const tags = ['imp-tabs', '[INV-LAYOUT-01]', '[INV-FOCUS-02]'];
EOF
cat > "${WS}/clients/web/tests/shell_cdp.test.ts" <<'EOF'
const vp = [1440, 900];
const html = '<html data-scheme="dark"><imp-button></imp-button></html>';
const state = { view: 'runtimes', status: 500, mode: 'offline' };
EOF
cat > "${WS}/clients/web/tests/chrome_helper.test.ts" <<'EOF'
const args = ['--remote-debugging-port=0'];
EOF

cat > "${WS}/fuzz/Cargo.toml" <<'EOF'
[package]
name = "imp-fuzz"
version = "0.0.1"
[dependencies]
impromptu_core = { path = "../core" }
[[bin]]
name = "fuzz_core"
path = "fuzz_targets/fuzz_core.rs"
EOF
cat > "${WS}/fuzz/fuzz_targets/fuzz_core.rs" <<'EOF'
fuzz_target!(|_data: &[u8]| {});
EOF
: > "${WS}/tools/verify/mutants.sh"

# Synthetic llvm-cov summary JSON (tests.rs and imp/tests/common must be excluded).
LLVM_JSON="${TMP_ROOT}/llvm.json"
cat > "${LLVM_JSON}" <<EOF
{
  "data": [
    {
      "files": [
        {
          "filename": "${WS}/core/src/lib.rs",
          "summary": {
            "lines": {"covered": 8, "count": 10},
            "functions": {"covered": 2, "count": 2},
            "regions": {"covered": 15, "count": 20},
            "branches": {"covered": 0, "count": 0}
          }
        },
        {
          "filename": "${WS}/core/src/tests.rs",
          "summary": {
            "lines": {"covered": 100, "count": 100},
            "functions": {"covered": 10, "count": 10},
            "regions": {"covered": 100, "count": 100},
            "branches": {"covered": 0, "count": 0}
          }
        },
        {
          "filename": "${WS}/state/store/src/lib.rs",
          "summary": {
            "lines": {"covered": 6, "count": 10},
            "functions": {"covered": 1, "count": 2},
            "regions": {"covered": 5, "count": 10},
            "branches": {"covered": 0, "count": 0}
          }
        },
        {
          "filename": "${WS}/imp/tests/common/src/lib.rs",
          "summary": {
            "lines": {"covered": 0, "count": 50},
            "functions": {"covered": 0, "count": 5},
            "regions": {"covered": 0, "count": 50},
            "branches": {"covered": 0, "count": 0}
          }
        },
        {
          "filename": "${WS}/imp/src/cli/mod.rs",
          "summary": {
            "lines": {"covered": 9, "count": 10},
            "functions": {"covered": 3, "count": 4},
            "regions": {"covered": 8, "count": 10},
            "branches": {"covered": 0, "count": 0}
          }
        }
      ]
    }
  ]
}
EOF

# Synthetic Node V8 LCOV mapping dist/client.js -> client.ts without double-counting.
UI_LCOV="${TMP_ROOT}/ui.lcov"
cat > "${UI_LCOV}" <<'EOF'
SF:clients/web/core/dist/client.js
DA:1,1
DA:2,1
FNDA:1,hello
FNF:1
FNH:1
BRDA:1,0,0,1
BRDA:1,0,1,0
BRF:2
BRH:1
LF:2
LH:2
end_of_record
SF:agent/runtime/ui/panel.ts
DA:1,1
DA:2,1
DA:3,0
DA:4,0
FNDA:1,load
FNDA:0,unused
FNF:2
FNH:1
BRF:0
BRH:0
LF:4
LH:2
end_of_record
EOF

# Synthetic cargo-mutants outcomes.json (3 caught, 1 missed -> 75.00%).
MUT_JSON="${TMP_ROOT}/outcomes.json"
cat > "${MUT_JSON}" <<'EOF'
{
  "outcomes": [
    {"summary": "CaughtMutant", "scenario": {"Mutant": {"package": "impromptu_core", "file": "core/src/lib.rs"}}},
    {"summary": "CaughtMutant", "scenario": {"Mutant": {"package": "impromptu_core", "file": "core/src/lib.rs"}}},
    {"summary": "CaughtMutant", "scenario": {"Mutant": {"file": "state/store/src/lib.rs"}}},
    {"summary": "MissedMutant", "scenario": {"Mutant": {"package": "impromptu_core", "file": "core/src/lib.rs"}}},
    {"summary": "Unviable", "scenario": {"Mutant": {"package": "impromptu_core", "file": "core/src/lib.rs"}}}
  ]
}
EOF

echo "=== [test_coverage] Running hermetic coverage & ratchet tests ==="

# 1. --from-doctor skips minimal fixture root lacking coverage_ratchet.toml.
expect_pass "--from-doctor skips minimal fixture without ratchet" \
  --root "${WS}" --surface --assurance --check-ratchet --from-doctor

# 2. --check-ratchet without --from-doctor fails closed when ratchet is missing.
expect_fail_contains "--check-ratchet fails when ratchet missing" \
  "required coverage ratchet missing" \
  --root "${WS}" --surface --check-ratchet

# 3. Query helpers discover dynamic features, property targets, and exclude Chrome tests.
Q_FEATS="$(bash "${COV_SH}" --root "${WS}" --query workspace-features)"
if [[ "${Q_FEATS}" == "impromptu_store/sqlite" ]]; then
  pass "--query workspace-features discovers state/store sqlite feature"
else
  fail "--query workspace-features unexpected: ${Q_FEATS}"
fi

Q_PROP="$(bash "${COV_SH}" --root "${WS}" --query property-targets)"
if [[ "${Q_PROP}" == "impromptu_store:store_property_test" ]]; then
  pass "--query property-targets discovers proptest suite dynamically"
else
  fail "--query property-targets unexpected: ${Q_PROP}"
fi

Q_UI="$(bash "${COV_SH}" --root "${WS}" --query ui-unit-tests)"
if [[ "${Q_UI}" == *"panel.test.ts"* && "${Q_UI}" == *"invariants.test.ts"* \
   && "${Q_UI}" != *"shell_cdp.test.ts"* && "${Q_UI}" != *"chrome_helper.test.ts"* ]]; then
  pass "--query ui-unit-tests excludes *_cdp and --remote-debugging-port suites"
else
  fail "--query ui-unit-tests unexpected: ${Q_UI}"
fi

# 4. --all --json + --update-ratchet + --markdown-out schema & exact parser assertions.
REPORT_JSON="${TMP_ROOT}/report.json"
MD_OUT="${TMP_ROOT}/summary.md"
expect_pass "--all --update-ratchet --check-ratchet emits valid baseline" \
  --root "${WS}" --all \
  --llvm-cov-json "${LLVM_JSON}" \
  --ui-lcov "${UI_LCOV}" \
  --mutants-outcomes "${MUT_JSON}" \
  --update-ratchet --check-ratchet \
  --json-out "${REPORT_JSON}" \
  --markdown-out "${MD_OUT}"

if "${PYTHON_BIN}" - "${REPORT_JSON}" "${MD_OUT}" "${WS}/tools/verify/coverage_ratchet.toml" <<'PY'
import json, sys, tomllib
rep = json.load(open(sys.argv[1], encoding="utf-8"))
md = open(sys.argv[2], encoding="utf-8").read()
rat = tomllib.load(open(sys.argv[3], "rb"))

assert rep["schema_version"] == 1 and rep["ok"] is True and rep["target_pct"] == 100.0
assert rat["target"] == 100.0 and rat["schema_version"] == 1

# Library: 4 crates (core, state/store, agent/runtime, packages/acp); excluded_pkg & common skipped.
lib = rep["library"]
assert lib["crate_count"] == 4, lib["crate_count"]
assert lib["lines"] == {"covered": 14, "total": 20, "pct": 70.0}, lib["lines"]
assert lib["functions"] == {"covered": 3, "total": 4, "pct": 75.0}, lib["functions"]
assert lib["regions"] == {"covered": 20, "total": 30, "pct": 66.67}, lib["regions"]
assert lib["branches"]["pct"] is None and lib["branch_mode"] == "regions-only-stable"
assert "core/src/protocol.rs" in lib["uninstrumented_files"]
assert "core/src/types.rs" not in lib["uninstrumented_files"]
assert rep["ratchet"]["ok"] is True

# CLI: code + flattened StateSubcommand + DisabledCommandArgs dedup + hidden Run.
assert rep["cli"]["code"]["lines"] == {"covered": 9, "total": 10, "pct": 90.0}
sc = rep["cli"]["subcommands"]
assert sc["total"] == 4 and sc["covered"] == 4 and sc["uncovered_count"] == 0, sc
assert sc["hidden"]["total"] == 1 and sc["hidden"]["uncovered"] == ["imp run"], sc["hidden"]

# UI: 3 prod .ts files (demo.fixture.ts excluded), 2 loaded, 1 unloaded (3 code lines).
ui = rep["ui"]
assert ui["files"] == {"covered": 2, "loaded": 2, "total": 3, "pct": 66.67}, ui["files"]
assert ui["lines"] == {"covered": 4, "total": 6, "pct": 66.67}, ui["lines"]
assert ui["functions"] == {"covered": 2, "total": 3, "pct": 66.67}, ui["functions"]
assert ui["branches"] == {"covered": 1, "total": 2, "pct": 50.0}, ui["branches"]
assert ui["all_files_lines"] == {"covered": 4, "total": 9, "pct": 44.44}, ui["all_files_lines"]
assert ui["unloaded_files"] == ["agent/runtime/ui/unloaded.ts"], ui["unloaded_files"]

# Surface: views (page + block), components (imp-tab must NOT match imp-tabs), RPCs.
surf = rep["surface"]
assert surf["views"]["covered"] == 2 and surf["views"]["total"] == 2, surf["views"]
assert surf["components"]["uncovered"] == ["imp-tab"], surf["components"]
rpc = surf["rpc_actions"]
assert rpc["total"] == 7 and rpc["covered"] == 6, rpc
assert rpc["uncovered"] == ["cmd:session.revert"], rpc["uncovered"]

# Assurance: fuzz, mutants, proptest/stateright, UI invariants, variants, protocol.
ass = rep["assurance"]
assert ass["fuzz"]["target_count"] == 1
assert ass["fuzz"]["covered_boundary_crates"] == ["impromptu_core"]
assert ass["mutants"]["kill_rate_pct"] == 75.0
assert ass["mutants"]["covered_boundary_crates"] == ["impromptu_core", "impromptu_store"]
iv = ass["invariants_and_variants"]
assert iv["property_suite_count"] == 1 and iv["property_test_count"] == 2
assert iv["model_check_suite_count"] == 1
assert iv["ui_invariant_tag_count"] == 2
assert iv["ui_variant_matrix"]["covered"] == 2 and iv["ui_variant_matrix"]["total"] == 20
assert iv["protocol_variants"]["total"] == 1 and iv["protocol_variants"]["fake_harness_count"] == 1

assert "## Impromptu Coverage & Assurance Scoreboard" in md
assert "75.00% (3/4)" in md
PY
then
  pass "JSON schema, parsers, dist->ts mapping, glob-safe comments, and Markdown verified"
else
  fail "JSON schema / parser assertions failed"
fi

# 5. --check-ratchet PASSes at exact floor and FAILs on library % regression.
expect_pass "--check-ratchet passes at baseline floor" \
  --root "${WS}" --all \
  --llvm-cov-json "${LLVM_JSON}" \
  --ui-lcov "${UI_LCOV}" \
  --mutants-outcomes "${MUT_JSON}" \
  --check-ratchet

LLVM_BAD="${TMP_ROOT}/llvm_bad.json"
sed 's/"covered": 8, "count": 10/"covered": 5, "count": 10/' "${LLVM_JSON}" > "${LLVM_BAD}"
expect_fail_contains "--check-ratchet fails on library line % regression" \
  "library.min_line_pct" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_BAD}" --check-ratchet

# 6. --check-ratchet FAILs on mutants kill-rate regression.
MUT_BAD="${TMP_ROOT}/outcomes_bad.json"
sed 's/"CaughtMutant"/"MissedMutant"/' "${MUT_JSON}" > "${MUT_BAD}"
expect_fail_contains "--check-ratchet fails on mutant kill-rate regression" \
  "assurance.min_mutant_kill_rate_pct" \
  --root "${WS}" --assurance --mutants-outcomes "${MUT_BAD}" --check-ratchet

# 7. --update-ratchet refuses to relax without waiver, succeeds with valid waiver.
expect_fail_contains "--update-ratchet refuses relaxation without waiver" \
  "refusing to relax" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_BAD}" --update-ratchet

cp "${WS}/tools/verify/coverage_ratchet.toml" "${TMP_ROOT}/ratchet_waiver.toml"
if IMPROMPTU_COVERAGE_RATCHET_CHANGE=1 \
   IMPROMPTU_COVERAGE_RATCHET_REASON="[ratchet-waiver] synthetic test" \
   bash "${COV_SH}" --root "${WS}" --ratchet "${TMP_ROOT}/ratchet_waiver.toml" \
     --lib --llvm-cov-json "${LLVM_BAD}" --update-ratchet >/dev/null 2>&1; then
  pass "--update-ratchet permits relaxation with valid [ratchet-waiver]"
else
  fail "--update-ratchet rejected valid [ratchet-waiver]"
fi

# 8. Changed-file gate passes covered files, rejects untested modified/new files.
expect_pass "--changed-files passes covered new/modified files" \
  --root "${WS}" --lib --ui \
  --llvm-cov-json "${LLVM_JSON}" --ui-lcov "${UI_LCOV}" \
  --changed-files "A:core/src/lib.rs,M:agent/runtime/ui/panel.ts" \
  --check-ratchet

expect_fail_contains "--changed-files rejects unloaded new UI file" \
  "changed_file (A) agent/runtime/ui/unloaded.ts" \
  --root "${WS}" --ui --ui-lcov "${UI_LCOV}" \
  --changed-files "A:agent/runtime/ui/unloaded.ts" \
  --check-ratchet

expect_fail_contains "--changed-files rejects uninstrumented Rust file" \
  "changed_file (M) core/src/protocol.rs" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_JSON}" \
  --changed-files "M:core/src/protocol.rs" \
  --check-ratchet

expect_pass "--changed-files skips declaration-only Rust file" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_JSON}" \
  --changed-files "A:core/src/types.rs" \
  --check-ratchet

# Single existing unprefixed source path must NOT be parsed as a manifest.
if SINGLE_OUT="$(cd "${WS}" && PYTHON3_BIN="${PYTHON_BIN}" bash "${COV_SH}" \
    --root "${WS}" --lib --llvm-cov-json "${LLVM_JSON}" \
    --changed-files "core/src/protocol.rs" --check-ratchet 2>&1)"; then
  fail "single unprefixed existing source file unexpectedly passed"
elif [[ "${SINGLE_OUT}" == *"changed_file (M) core/src/protocol.rs"* ]]; then
  pass "--changed-files treats single existing source path as file, not manifest"
else
  fail "unexpected single-path output: ${SINGLE_OUT}"
fi

CF_MANIFEST="${TMP_ROOT}/changed.list"
printf 'A:core/src/types.rs\nM:core/src/protocol.rs\n' > "${CF_MANIFEST}"
expect_fail_contains "--changed-files @manifest reads file list" \
  "changed_file (M) core/src/protocol.rs" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_JSON}" \
  --changed-files "@${CF_MANIFEST}" \
  --check-ratchet

expect_fail_contains "--changed-files @missing fails loudly" \
  "changed-files manifest not found" \
  --root "${WS}" --lib --llvm-cov-json "${LLVM_JSON}" \
  --changed-files "@${TMP_ROOT}/does_not_exist.list" \
  --check-ratchet

# 9. Exact max_uncovered_* ceilings fail immediately on new untested features.
cat >> "${WS}/agent/runtime/plugin.toml" <<'EOF'
[[ui.pages]]
id = "brandnew"
EOF
expect_fail_contains "new untested UI view trips max_uncovered_views" \
  "surface.max_uncovered_views: 1 > ceiling 0" \
  --root "${WS}" --surface --check-ratchet

cat >> "${WS}/agent/runtime/ui/panel.ts" <<'EOF'
export async function untested(c: any) { return c.fetch('/api/brandnew'); }
EOF
expect_fail_contains "new untested RPC action trips max_uncovered_rpc_actions" \
  "surface.max_uncovered_rpc_actions: 2 > ceiling 1" \
  --root "${WS}" --surface --check-ratchet

sed -i 's/Seed,/Seed,\n    UntestedCmd,/' "${WS}/imp/src/cli/mod.rs"
expect_fail_contains "new untested CLI subcommand trips max_uncovered_cli_subcommands" \
  "cli.max_uncovered_cli_subcommands: 1 > ceiling 0" \
  --root "${WS}" --surface --check-ratchet

sed -i 's/{ "tagName": "imp-tabs" }/{ "tagName": "imp-tabs" }, { "tagName": "imp-new" }/' \
  "${WS}/clients/web/dist/custom-elements.json"
expect_fail_contains "new untested component trips max_uncovered_components" \
  "surface.max_uncovered_components: 2 > ceiling 1" \
  --root "${WS}" --surface --check-ratchet

# 10. Validate .github/workflows/coverage.yml structure & SHA-pinned actions when present.
WF="${REPO_ROOT}/.github/workflows/coverage.yml"
if [[ -f "${WF}" ]]; then
  if "${PYTHON_BIN}" - "${WF}" <<'PY'
import re, sys
txt = open(sys.argv[1], encoding="utf-8").read()
uses = re.findall(r"^\s*uses:\s*(\S+)", txt, re.MULTILINE)
assert uses, "expected at least one uses: directive"
for u in uses:
    if u.startswith("./"):
        continue
    assert re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}", u), f"unpinned action: {u}"
for req in ("coverage:", "invariants-and-variants:", "mutants:", "--check-ratchet", "--in-diff", "--all-features", "--diff-base", "GITHUB_STEP_SUMMARY", "coverage-gaps.json", "PROPTEST_CASES"):
    assert req in txt, f"missing {req} in coverage.yml"
try:
    import yaml  # type: ignore[import-not-found]
except ImportError:
    yaml = None
if yaml is not None:
    doc = yaml.safe_load(txt)
    assert isinstance(doc, dict)
    jobs = doc.get("jobs", {})
    assert set(jobs.keys()) == {"coverage", "invariants-and-variants", "mutants"}
    cov_out = set((jobs["coverage"].get("outputs") or {}).keys())
    for k in ("has_gaps", "below_target", "changed_rust", "changed_ui", "low_coverage_changed"):
        assert k in cov_out, f"missing coverage output: {k}"
    assert "coverage" in (jobs["invariants-and-variants"].get("needs") or [])
    assert "coverage" in (jobs["mutants"].get("needs") or [])
PY
  then
    pass ".github/workflows/coverage.yml YAML & SHA-pinned actions verified"
  else
    fail ".github/workflows/coverage.yml validation failed"
  fi
fi

# 11. Validate --rustc-cov-wrapper injects -C instrument-coverage only for workspace crates.
FAKE_RUSTC="${TMP_ROOT}/fake_rustc.sh"
printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*"\n' > "${FAKE_RUSTC}"
chmod +x "${FAKE_RUSTC}"
W_IN="$(IMP_COV_WS_ROOT="${WS}" CARGO_MANIFEST_DIR="${WS}/core" IMP_COV_OUTER_RUSTC_WRAPPER="" \
  bash "${COV_SH}" --rustc-cov-wrapper "${FAKE_RUSTC}" --crate-name impromptu_core src/lib.rs)"
W_OUT="$(IMP_COV_WS_ROOT="${WS}" CARGO_MANIFEST_DIR="/tmp/registry/serde" IMP_COV_OUTER_RUSTC_WRAPPER="" \
  bash "${COV_SH}" --rustc-cov-wrapper "${FAKE_RUSTC}" --crate-name serde src/lib.rs)"
W_BS="$(IMP_COV_WS_ROOT="${WS}" CARGO_MANIFEST_DIR="${WS}/core" IMP_COV_OUTER_RUSTC_WRAPPER="" \
  bash "${COV_SH}" --rustc-cov-wrapper "${FAKE_RUSTC}" --crate-name build_script_build build.rs)"
if [[ "${W_IN}" == *"-C instrument-coverage"* \
   && "${W_OUT}" != *"-C instrument-coverage"* \
   && "${W_BS}" != *"-C instrument-coverage"* ]]; then
  pass "--rustc-cov-wrapper instruments only non-build-script workspace crates"
else
  fail "--rustc-cov-wrapper mismatch: in='${W_IN}' out='${W_OUT}' bs='${W_BS}'"
fi

# 12. Reject boolean/non-finite ratchet bounds and verify crash-safe profdata merge.
BOOL_RATCHET="${TMP_ROOT}/bool_ratchet.toml"
sed 's/^min_view_pct = .*/min_view_pct = true/' "${WS}/tools/verify/coverage_ratchet.toml" > "${BOOL_RATCHET}"
if BOOL_OUT="$(PYTHON3_BIN="${PYTHON_BIN}" bash "${COV_SH}" --root "${WS}" \
    --ratchet "${BOOL_RATCHET}" --surface --check-ratchet 2>&1)"; then
  fail "boolean ratchet bound unexpectedly passed"
elif [[ "${BOOL_OUT}" == *"invalid non-numeric surface.min_view_pct"* ]]; then
  pass "--check-ratchet rejects boolean ratchet bounds"
else
  fail "unexpected boolean ratchet error: ${BOOL_OUT}"
fi
if grep -q -- '--failure-mode=all' "${COV_SH}" \
   && ! grep -q -- '-prune.*-delete' "${COV_SH}" \
   && ! grep -q -- "default_\*\.profraw' -delete" "${COV_SH}"; then
  pass "coverage.sh uses --failure-mode=all and -prune-safe profraw cleanup"
else
  fail "coverage.sh missing --failure-mode=all or uses unsafe -prune/-delete"
fi

# 13. Duplicate FN/FNDA names, dotfile normalization, and #[cfg(test)] scoping.
DUP_LCOV="${TMP_ROOT}/dup_fn.lcov"
cat > "${DUP_LCOV}" <<'EOF'
SF:clients/web/core/client.ts
DA:1,1
FN:10,run
FN:20,run
FN:30,cb
FN:30,cb
FNDA:1,run
FNDA:0,run
FNDA:2,cb
FNDA:1,cb
FNF:4
FNH:3
end_of_record
SF:clients/web/core/client.ts
DA:1,1
FN:10,run
FN:20,run
FN:30,cb
FN:30,cb
FNDA:0,run
FNDA:3,run
FNDA:0,cb
FNDA:0,cb
FNF:4
FNH:1
end_of_record
SF:agent/runtime/ui/panel.ts
DA:1,1
FNDA:1,dup
FNDA:1,dup
FNF:2
FNH:2
end_of_record
EOF
if "${PYTHON_BIN}" - "${SCRIPT_DIR}" "${WS}" "${DUP_LCOV}" <<'PY'
import pathlib, sys
sys.path.insert(0, sys.argv[1])
import _coverage
ws = pathlib.Path(sys.argv[2])
pkg_dirs = _coverage.discover_package_dirs(ws, _coverage.discover_workspace_crates(ws))
ui_roots = _coverage.discover_ui_roots(ws, pkg_dirs)
rep, files = _coverage.parse_ui_lcov(pathlib.Path(sys.argv[3]), ws, ui_roots)
assert files["clients/web/core/client.ts"]["functions"] == {"covered": 4, "total": 4, "pct": 100.0}, files
assert files["agent/runtime/ui/panel.ts"]["functions"] == {"covered": 2, "total": 2, "pct": 100.0}, files
assert rep["functions"] == {"covered": 6, "total": 6, "pct": 100.0}, rep["functions"]
# Dotfile normalization preserves leading dot.
entries = _coverage._collect_changed_entries(ws, "", "./.github/workflows/coverage.yml,./core/src/lib.rs")
assert entries == [("M", ".github/workflows/coverage.yml"), ("M", "core/src/lib.rs")], entries
# #[cfg(test)] extraction does not swallow trailing production items.
sample = "#[cfg(test)]\nmod tests;\npub fn prod_only() { let _ = 1; }\n#[cfg(test)]\nfn t_helper() { let _ = 2; }\npub fn after() {}\n"
blk = _coverage._extract_cfg_test_blocks(sample)
assert "mod tests;" in blk and "t_helper" in blk, blk
assert "prod_only" not in blk and "after" not in blk, blk
PY
then
  pass "duplicate FN/FNDA merging (100%), dotfile paths, and #[cfg(test)] scoping verified"
else
  fail "duplicate FN/FNDA / dotfile / #[cfg(test)] regression check failed"
fi

# Multi-crate tools/fuzz/ discovery attributes targets strictly (no blanket dep credit).
TF_WS="${TMP_ROOT}/tf_ws"
cp -R "${WS}" "${TF_WS}"
rm -rf "${TF_WS}/fuzz"
mkdir -p "${TF_WS}/tools/fuzz/fuzz_targets"
cat > "${TF_WS}/tools/fuzz/Cargo.toml" <<'EOF'
[package]
name = "impromptu_fuzz"
version = "0.0.1"
[dependencies]
impromptu_core = { path = "../../core" }
impromptu_store = { path = "../../state/store" }
impromptu_acp = { path = "../../packages/acp" }
[[bin]]
name = "fuzz_core_custom"
path = "fuzz_targets/fuzz_core_custom.rs"
[[bin]]
name = "fuzz_store"
path = "fuzz_targets/fuzz_store.rs"
EOF
cat > "${TF_WS}/tools/fuzz/fuzz_targets/fuzz_core_custom.rs" <<'EOF'
// fuzz-crate: impromptu_core
fn main() {}
EOF
cat > "${TF_WS}/tools/fuzz/fuzz_targets/fuzz_store.rs" <<'EOF'
fn main() {}
EOF
TF_JSON="${TMP_ROOT}/tf_report.json"
expect_pass "tools/fuzz multi-crate assurance scan" \
  --root "${TF_WS}" --assurance --json-out "${TF_JSON}"
if "${PYTHON_BIN}" - "${TF_JSON}" <<'PY'
import json, pathlib, sys
fz = json.loads(pathlib.Path(sys.argv[1]).read_text())["assurance"]["fuzz"]
assert fz["target_count"] == 2, fz
assert fz["covered_boundary_crates"] == ["impromptu_core", "impromptu_store"], fz
assert "impromptu_acp" in fz["uncovered_boundary_crates"], fz
by_name = {t["name"]: t["crate"] for t in fz["targets"]}
assert by_name == {"fuzz_core_custom": "impromptu_core", "fuzz_store": "impromptu_store"}, by_name
PY
then
  pass "tools/fuzz multi-crate strict attribution ignores unused deps"
else
  fail "tools/fuzz multi-crate strict attribution failed"
fi

# Regression: stdin launcher clears synthetic __file__ ('<stdin>') so Python 3.14
# forkserver/spawn ProcessPoolExecutor workers never attempt run_path('<stdin>').
FS_WS="${TMP_ROOT}/fs_ws"
cp -R "${TF_WS}" "${FS_WS}"
mkdir -p "${FS_WS}/clients/web/tests"
for i in $(seq 1 32); do
  printf '// stub %d\n' "${i}" > "${FS_WS}/clients/web/tests/fs_${i}.test.ts"
done
FS_PY="${TMP_ROOT}/py_forkserver.sh"
cat > "${FS_PY}" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ "\${1:-}" == "-" ]]; then
  {
    printf '%s\n' "import multiprocessing as _mp, sys as _sys"
    printf '%s\n' "if _sys.executable and 'forkserver' in _mp.get_all_start_methods(): _mp.set_start_method('forkserver', force=True)"
    cat
  } | exec "${PYTHON_BIN}" "\$@"
fi
exec "${PYTHON_BIN}" "\$@"
EOF
chmod +x "${FS_PY}"
FS_ERR="${TMP_ROOT}/forkserver.err"
if PYTHON3_BIN="${FS_PY}" "${COV_SH}" --root "${FS_WS}" --surface --json >/dev/null 2>"${FS_ERR}"; then
  if grep -q '<stdin>' "${FS_ERR}"; then
    fail "stdin forkserver launcher emitted <stdin> error: $(cat "${FS_ERR}")"
  else
    pass "stdin forkserver launcher avoids <stdin> FileNotFoundError"
  fi
else
  fail "stdin forkserver launcher failed: $(cat "${FS_ERR}")"
fi

# Visual matrix coverage gate in --surface --check-ratchet (red -> green).
VM_WS="${TMP_ROOT}/vm_ws"
mkdir -p "${VM_WS}/packages/demo" "${VM_WS}/clients/web/tests" \
  "${VM_WS}/clients/mobile/ios/Tests/ImpromptuTests" "${VM_WS}/tools/verify"
cat > "${VM_WS}/Cargo.toml" <<'EOF'
[workspace]
members = []
EOF
cat > "${VM_WS}/packages/demo/plugin.toml" <<'EOF'
name = "demo"
[[ui.pages]]
id = "chat"
title = "Chat"
[[ui.pages]]
id = "dummy_new"
title = "Dummy New"
EOF
cat > "${VM_WS}/clients/web/tests/surface_crawler_cdp.test.ts" <<'EOF'
// visual_matrix.json -> web-visual-matrix.json
EOF
cat > "${VM_WS}/clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift" <<'EOF'
// visual_matrix -> ios-visual-matrix.json IMP_IOS_VISUAL_OUT
EOF
cat > "${VM_WS}/tools/verify/visual_matrix.json" <<'EOF'
{
  "schema_version": 1,
  "ios_modes": ["portrait-dark", "portrait-light", "portrait-dark-kb", "landscape-dark"],
  "web_required_viewports": ["1440x900", "390x844"],
  "web_schemes": ["dark", "light"],
  "views": [
    {"id": "chat", "page": "chat", "composer": true, "web": true, "ios": true}
  ]
}
EOF
bash "${COV_SH}" --root "${VM_WS}" --surface --update-ratchet >/dev/null 2>&1 || true
expect_fail_contains "visual matrix gate fails --check-ratchet on unregistered view" \
  "surface.visual_matrix:" \
  --root "${VM_WS}" --surface --check-ratchet
cat > "${VM_WS}/tools/verify/visual_matrix.json" <<'EOF'
{
  "schema_version": 1,
  "ios_modes": ["portrait-dark", "portrait-light", "portrait-dark-kb", "landscape-dark"],
  "web_required_viewports": ["1440x900", "390x844"],
  "web_schemes": ["dark", "light"],
  "views": [
    {"id": "chat", "page": "chat", "composer": true, "web": true, "ios": true},
    {"id": "dummy_new", "page": "dummy_new", "composer": false, "web": true, "ios": true}
  ]
}
EOF
expect_pass "visual matrix gate passes --check-ratchet once registered in Web + iOS" \
  --root "${VM_WS}" --surface --check-ratchet

echo "=== [test_coverage] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if [[ "${FAIL_COUNT}" -ne 0 ]]; then
  exit 1
fi
