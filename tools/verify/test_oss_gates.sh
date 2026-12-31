#!/usr/bin/env bash
# Hermetic red-green regression tests for G1-OSS, G2-OSS, and G3 verifier gates
# in tools/verify/doctor.sh, tools/verify/test.sh, and tools/verify/pre_push_audit.sh.
set -euo pipefail
unset BASH_ENV
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
DOCTOR_SH="${ROOT}/tools/verify/doctor.sh"
TEST_SH="${ROOT}/tools/verify/test.sh"
AUDIT_SH="${ROOT}/tools/verify/pre_push_audit.sh"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/oss_gates_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0

assert_pass() {
  local desc="$1"
  shift
  local out=""
  if ! out="$("$@" 2>&1)"; then
    echo "  ✗ FAIL (expected pass): ${desc}" >&2
    echo "${out}" | sed 's/^/    /' >&2
    exit 1
  fi
  echo "  ✓ PASS: ${desc}"
  PASS_COUNT=$((PASS_COUNT + 1))
}

assert_fail_contains() {
  local desc="$1"
  local expected="$2"
  shift 2
  local out=""
  local rc=0
  out="$("$@" 2>&1)" || rc=$?
  if [[ "${rc}" -eq 0 ]]; then
    echo "  ✗ FAIL (expected non-zero exit): ${desc}" >&2
    echo "${out}" | sed 's/^/    /' >&2
    exit 1
  fi
  if [[ -n "${expected}" ]] && ! echo "${out}" | grep -qF -- "${expected}"; then
    echo "  ✗ FAIL (missing expected text '${expected}'): ${desc}" >&2
    echo "${out}" | sed 's/^/    /' >&2
    exit 1
  fi
  echo "  ✓ PASS (caught): ${desc}"
  PASS_COUNT=$((PASS_COUNT + 1))
}

# Build a fast, minimal hermetic OSS fixture (~0.2s per doctor.sh invocation)
# so negative & positive mutations run quickly without copying hundreds of Rust crates.
make_fixture() {
  local dest="$1"
  mkdir -p "${dest}/core/src" "${dest}/core/tests" "${dest}/imp/src" \
    "${dest}/state/store/src" "${dest}/state/store/tests" \
    "${dest}/clients/web/dist" "${dest}/clients/web/components/dist" "${dest}/clients/web/core" \
    "${dest}/clients/web/theme" "${dest}/clients/web/static" "${dest}/clients/web/tests" \
    "${dest}/packages/flywheel/skills/flywheel/references" \
    "${dest}/clients/web/scripts" "${dest}/tools/verify" "${dest}/.github/workflows"

  for f in Cargo.toml LICENSE; do
    [[ -f "${ROOT}/${f}" ]] && cp -a "${ROOT}/${f}" "${dest}/"
  done
  printf '# Impromptu Fixture\nSee `ARCHITECTURE.md` and `specs/README.md`.\n' > "${dest}/README.md"
  cat > "${dest}/ARCHITECTURE.md" <<'EOF'
# Architecture

### Crate Inventory & Direct Workspace Dependencies

-   `state/store/` (`impromptu_store`): Minimal fixture store crate.
EOF
  mkdir -p "${dest}/specs"
  cat > "${dest}/specs/sample.md" <<'EOF'
---
title: Sample Spec
status: draft
summary: Minimal fixture specification.
updated: 2026-12-22
---

# Sample Spec
EOF
  # Referenced by copied clients/web/scripts/build_frontend.sh (docs-dead-paths).
  cat > "${dest}/specs/offline.md" <<'EOF'
---
title: Offline Spec
status: active
summary: Minimal offline fixture spec.
updated: 2026-12-22
---

# Offline Spec
EOF
  cat > "${dest}/specs/README.md" <<'EOF'
# Specs

## Index

### `draft`

| Spec | Summary | Updated |
|---|---|---|
| [`sample.md`](sample.md) | Minimal fixture specification. | 2026-12-22 |

### `review`

*None yet.*

### `active`

| Spec | Summary | Updated |
|---|---|---|
| [`offline.md`](offline.md) | Minimal offline fixture spec. | 2026-12-22 |

### `landed`

*None yet.*
EOF
  cp -a "${ROOT}/state/store/Cargo.toml" "${dest}/state/store/Cargo.toml"
  cp -a "${ROOT}/state/store/plugin.toml" "${dest}/state/store/plugin.toml"
  cp -a "${ROOT}/clients/web/theme/tokens.css" "${dest}/clients/web/theme/tokens.css"
  for f in theme.css boot.css boot.js index.html asset_manifest.json embedded_assets.in; do
    [[ -f "${ROOT}/clients/web/dist/${f}" ]] && cp -a "${ROOT}/clients/web/dist/${f}" "${dest}/clients/web/dist/${f}"
  done
  cp -a "${ROOT}/clients/web/tests/common.rs" "${ROOT}/clients/web/tests/impromptu_ui_common.rs" "${dest}/clients/web/tests/"
  cp -a "${ROOT}/tools/verify/doctor.sh" \
    "${ROOT}/tools/verify/_js_minify.py" \
    "${ROOT}/tools/verify/_path_guards.py" \
    "${ROOT}/tools/verify/compile.sh" "${ROOT}/tools/verify/test.sh" \
    "${ROOT}/tools/verify/mutants.sh" "${ROOT}/tools/verify/pre_push_audit.sh" "${dest}/tools/verify/"
  printf '# Verifiers Fixture\nRun `tools/verify/doctor.sh`.\n' > "${dest}/tools/verify/README.md"
  cp -a "${ROOT}/clients/web/scripts/build_frontend.sh" "${dest}/clients/web/scripts/"
  printf '# core\nSee packages/README.md, imp/README.md, src/lib.rs\n' > "${dest}/core/README.md"
  cat > "${dest}/packages/README.md" <<'EOF'
# plugins

Context Event Func Source emit Plugin core::child
Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker Skills Console Telemetry Tracing Tape

## 4. Current Plugin Catalog

-   **`store`** (`state/store/`): Minimal fixture store crate.
EOF
  printf '# store\n' > "${dest}/state/store/README.md"
  printf '# state\n\n- `state/store/`\n' > "${dest}/state/README.md"
  printf '# imp\ncore/README.md packages/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n' > "${dest}/imp/README.md"
  printf '#[test] fn store_smoke() {}\n' > "${dest}/state/store/tests/s_test.rs"
  printf 'pub fn ok() {}\n' > "${dest}/core/src/lib.rs"
  mkdir -p "${dest}/core/src/plugin"
  printf 'pub struct ToolDecl;\npub struct EmitMsg;\n' > "${dest}/core/src/plugin/protocol.rs"
  printf '# Minimal AGENTS\nContext Event Func Source emit Plugin Node Edge StoreEvent\n`core/` `imp/` `state/store/` `tools/verify/`\nIMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\npackages/flywheel/skills/flywheel/SKILL.md tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n' \
    > "${dest}/AGENTS.md"
  printf '# Minimal Flywheel Skill\nContext Event Func Source emit Plugin Node Edge StoreEvent\n`core/` `imp/` `state/store/` `tools/verify/`\n' \
    > "${dest}/packages/flywheel/skills/flywheel/SKILL.md"
  printf '# Minimal UI Architecture\n' > "${dest}/packages/flywheel/skills/flywheel/references/ui-architecture.md"
  printf '# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/\n' > "${dest}/packages/flywheel/skills/flywheel/references/ui-feature-map.md"
  cat > "${dest}/.github/workflows/release.yml" <<'EOF'
name: Release
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: |
          ./tools/verify/doctor.sh --strict
          ./tools/verify/pre_push_audit.sh --skip-tests
          for manifest in state/*/plugin.toml; do
            echo "${manifest}"
          done
          find clients/web/dist clients/web/components/dist clients/web/core packages -type f
          cp clients/web/theme/tokens.css "${RUNNER_TEMP}/tokens.css"
          cp README.md "${RUNNER_TEMP}/README.md"
          cp LICENSE "${RUNNER_TEMP}/LICENSE"
          cd "${RUNNER_TEMP}/dist"
          sha256sum ./*.tar.gz
EOF
}

echo "=== [test_oss_gates] Running G1-OSS, G2-OSS, and G3 red-green verifier tests ==="

# 1. Positive live repo HEAD baseline.
assert_pass \
  "live repo HEAD passes tools/verify/doctor.sh --strict" \
  "${DOCTOR_SH}" --root "${ROOT}" --strict

FIX="${TMP_ROOT}/ws"
make_fixture "${FIX}"

assert_pass \
  "clean fixture passes tools/verify/doctor.sh --strict" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# 2. G1-OSS: specs/**/*.md internal-symbol leak, specs-index-sync, & .github/workflows/release.yml local paths.
cp "${FIX}/specs/sample.md" "${TMP_ROOT}/sample.md.bak"
cp "${FIX}/specs/README.md" "${TMP_ROOT}/specs_README.md.bak"
printf '\n- Internal ref %s%s/foo\n' "goo" "gle3" >> "${FIX}/specs/sample.md"
assert_fail_contains \
  "G1-OSS doctor.sh catches internal-symbol leak in specs/sample.md" \
  "oss-leak-guard" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
cp "${TMP_ROOT}/sample.md.bak" "${FIX}/specs/sample.md"

mkdir -p "${FIX}/specs/adr"
printf '# ADR 1\n- Internal ref %s%s/foo\n' "goo" "gle3" > "${FIX}/specs/adr/0001-trust.md"
assert_fail_contains \
  "G1-OSS doctor.sh catches internal-symbol leak in specs/adr/0001-trust.md" \
  "oss-leak-guard" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
printf '# ADR 1\nClean nested ADR does not require top-level index row.\n' > "${FIX}/specs/adr/0001-trust.md"
assert_pass \
  "specs-index-sync allows clean nested specs/adr/*.md without index row" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -rf "${FIX}/specs/adr"

# 2b. specs-index-sync: frontmatter schema & 1:1 specs/README.md bijection.
printf '# Missing Frontmatter\n' > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects missing YAML frontmatter" \
  "specs-index-sync" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

sed 's/^status: draft$/status: wip/' "${TMP_ROOT}/sample.md.bak" > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects invalid status" \
  "invalid status" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

sed 's/^updated: 2026-12-22$/updated: 2026-02-30/' "${TMP_ROOT}/sample.md.bak" > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects invalid calendar date" \
  "invalid updated date" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

sed 's/^status: draft$/status: active/' "${TMP_ROOT}/sample.md.bak" > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects section/status mismatch" \
  "indexed under" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

sed 's/^summary: .*/summary: Drifted summary./' "${TMP_ROOT}/sample.md.bak" > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects summary drift" \
  "summary mismatch" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

sed 's/^updated: 2026-12-22$/updated: 2026-12-21/' "${TMP_ROOT}/sample.md.bak" > "${FIX}/specs/sample.md"
assert_fail_contains \
  "specs-index-sync rejects updated date drift" \
  "updated mismatch" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
cp "${TMP_ROOT}/sample.md.bak" "${FIX}/specs/sample.md"

cp "${TMP_ROOT}/sample.md.bak" "${FIX}/specs/unindexed.md"
assert_fail_contains \
  "specs-index-sync rejects unindexed specs/*.md" \
  "missing from specs/README.md" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/specs/unindexed.md"

printf '| [`ghost.md`](ghost.md) | Missing file. | 2026-12-22 |\n' >> "${FIX}/specs/README.md"
assert_fail_contains \
  "specs-index-sync rejects dangling specs/README.md row" \
  "does not exist" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cp "${TMP_ROOT}/specs_README.md.bak" "${FIX}/specs/README.md"
printf '| [`sample.md`](sample.md) | Minimal fixture specification. | 2026-12-22 |\n' >> "${FIX}/specs/README.md"
assert_fail_contains \
  "specs-index-sync rejects duplicate specs/README.md row" \
  "duplicate index entry" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
mv "${TMP_ROOT}/specs_README.md.bak" "${FIX}/specs/README.md"
rm -f "${TMP_ROOT}/sample.md.bak"

cp "${FIX}/.github/workflows/release.yml" "${TMP_ROOT}/release.yml.bak"
python3 - "${FIX}/.github/workflows/release.yml" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
p.write_text(p.read_text(encoding="utf-8").replace("clients/web/dist", "clients/web/deleted_features"), encoding="utf-8")
PY
assert_fail_contains \
  "G1-OSS doctor.sh catches missing find path in .github/workflows/release.yml" \
  "clients/web/deleted_features" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
assert_fail_contains \
  "G1-OSS pre_push_audit.sh catches missing find path in .github/workflows/release.yml" \
  "clients/web/deleted_features" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${FIX}" --skip-tests
cp "${TMP_ROOT}/release.yml.bak" "${FIX}/.github/workflows/release.yml"

python3 - "${FIX}/.github/workflows/release.yml" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
p.write_text(p.read_text(encoding="utf-8").replace("state/*/plugin.toml", "packages/*/missing.toml"), encoding="utf-8")
PY
assert_fail_contains \
  "G1-OSS doctor.sh catches unmatched glob in .github/workflows/release.yml" \
  "packages/*/missing.toml" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
mv "${TMP_ROOT}/release.yml.bak" "${FIX}/.github/workflows/release.yml"

# 3. G2-OSS: 0-byte docs, stray *.orig/*.rej, bare mkdtemp/tempdir, and post-run /tmp orphan check.
mkdir -p "${FIX}/specs/adr"
: > "${FIX}/specs/adr/empty_truncated.md"
assert_fail_contains \
  "G2-OSS doctor.sh catches 0-byte .md doc file" \
  "0-byte doc file" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/specs/adr/empty_truncated.md"

# Positive: 0-byte .gitkeep and __init__.py are allowed.
: > "${FIX}/specs/adr/.gitkeep"
: > "${FIX}/specs/adr/__init__.py"
assert_pass \
  "G2-OSS doctor.sh allows 0-byte .gitkeep and __init__.py" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -rf "${FIX}/specs/adr"

printf 'stray\n' > "${FIX}/core/src/lib.rs.orig"
assert_fail_contains \
  "G2-OSS doctor.sh catches stray *.orig merge artifact" \
  "stray merge/patch artifact" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/core/src/lib.rs.orig"

printf 'stray\n' > "${FIX}/core/src/lib.rs.rej"
assert_fail_contains \
  "G2-OSS doctor.sh catches stray *.rej patch artifact" \
  "stray merge/patch artifact" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/core/src/lib.rs.rej"

cat > "${FIX}/core/tests/fake_mkdtemp_test.rs" <<'EOF'
const PY: &str = r#"
import tempfile
p = tempfile.mkdtemp(prefix="imp_bare_")
"#;
EOF
assert_fail_contains \
  "G2-OSS doctor.sh catches bare Python tempfile.mkdtemp() missing dir=" \
  "bare \`tempfile.mkdtemp()\`" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# Positive: honoring SWARM_TMP_ROOT/TEST_TMPDIR via dir= or #[ignore] passes.
cat > "${FIX}/core/tests/fake_mkdtemp_test.rs" <<'EOF'
const PY: &str = r#"
import os, tempfile
tmp_base = os.environ.get("SWARM_TMP_ROOT") or os.environ.get("TEST_TMPDIR") or None
p = tempfile.mkdtemp(prefix="imp_ok_", dir=tmp_base)
"#;

#[test]
#[ignore]
fn manual_tmp_cleanup_test() {
    let _ = tempfile::tempdir_in("/tmp");
}
EOF
assert_pass \
  "G2-OSS doctor.sh allows dir=-scoped mkdtemp and #[ignore] test helpers" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/core/tests/fake_mkdtemp_test.rs" <<'EOF'
#[test]
fn hardcoded_tmp_rust() {
    let _ = tempfile::tempdir_in("/tmp/imp_hardcoded");
}
EOF
assert_fail_contains \
  "G2-OSS doctor.sh catches hardcoded Rust tempfile::tempdir_in(\"/tmp/...\")" \
  "hardcoded \`/tmp\` tempdir" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/core/tests/fake_mkdtemp_test.rs" <<'EOF'
const JS: &str = "const d = fs.mkdtempSync('/tmp/imp-hardcoded-');";
EOF
assert_fail_contains \
  "G2-OSS doctor.sh catches hardcoded JS fs.mkdtempSync('/tmp/...')" \
  "hardcoded \`/tmp\` JS mkdtemp" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/core/tests/fake_mkdtemp_test.rs"

cat > "${FIX}/tools/verify/fake_bare_mktemp_test.sh" <<'EOF'
#!/usr/bin/env bash
d="$(mktemp -d)"
EOF
assert_fail_contains \
  "G2-OSS doctor.sh catches bare mktemp -d in shell test script without SWARM_TMP_ROOT|TEST_TMPDIR|TMPDIR" \
  "bare \`mktemp -d\`" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/tools/verify/fake_bare_mktemp_test.sh"

# G2-OSS test.sh post-run /tmp orphan artifact detector (hermetic directory).
MOCK_TMP="${TMP_ROOT}/mock_tmp"
MOCK_SNAP="${TMP_ROOT}/mock_tmp.snap"
mkdir -p "${MOCK_TMP}"
mkdir -p "${MOCK_TMP}/imp_preexisting_ok"
"${TEST_SH}" --snapshot-tmp "${MOCK_TMP}" "${MOCK_SNAP}"
mkdir -p "${MOCK_TMP}/imp_ephemeral_cleaned"
rm -rf "${MOCK_TMP}/imp_ephemeral_cleaned"
assert_pass \
  "G2-OSS test.sh post-run /tmp check passes when no new orphan artifacts remain" \
  "${TEST_SH}" --check-tmp-orphans "${MOCK_SNAP}" "${MOCK_TMP}"

mkdir -p "${MOCK_TMP}/imp_leaked_orphan_999"
assert_fail_contains \
  "G2-OSS test.sh post-run /tmp check catches newly leaked orphan artifact" \
  "imp_leaked_orphan_999" \
  "${TEST_SH}" --check-tmp-orphans "${MOCK_SNAP}" "${MOCK_TMP}"
rm -rf "${MOCK_TMP}/imp_leaked_orphan_999"

# G2-OSS test.sh /tmp orphan check: empty snapshot, mixed-case/punctuation under
# non-C UTF-8 locale (LC_ALL / LC_COLLATE), and fail-closed comm error handling.
MOCK_EMPTY_TMP="${TMP_ROOT}/mock_tmp_empty"
MOCK_EMPTY_SNAP="${TMP_ROOT}/mock_tmp_empty.snap"
mkdir -p "${MOCK_EMPTY_TMP}"
"${TEST_SH}" --snapshot-tmp "${MOCK_EMPTY_TMP}" "${MOCK_EMPTY_SNAP}"
assert_pass \
  "G2-OSS test.sh post-run /tmp check passes on empty snapshot" \
  "${TEST_SH}" --check-tmp-orphans "${MOCK_EMPTY_SNAP}" "${MOCK_EMPTY_TMP}"

MOCK_MIXED_TMP="${TMP_ROOT}/mock_tmp_mixed"
MOCK_MIXED_SNAP="${TMP_ROOT}/mock_tmp_mixed.snap"
mkdir -p "${MOCK_MIXED_TMP}"
for name in imp-a imp_A imp_C imp_a imp_b; do
  mkdir -p "${MOCK_MIXED_TMP}/${name}"
done
"${TEST_SH}" --snapshot-tmp "${MOCK_MIXED_TMP}" "${MOCK_MIXED_SNAP}"

assert_tmp_check_clean_no_sort_err() {
  local out=""
  if ! out="$("$@" 2>&1)"; then
    echo "${out}" >&2
    return 1
  fi
  if printf '%s\n' "${out}" | grep -qiF "not in sorted order"; then
    echo "unexpected 'not in sorted order' output:" >&2
    echo "${out}" >&2
    return 1
  fi
  if ! printf '%s\n' "${out}" | grep -qF "0 leaked artifacts"; then
    echo "missing expected '0 leaked artifacts' output:" >&2
    echo "${out}" >&2
    return 1
  fi
}

assert_tmp_check_leak_no_sort_err() {
  local expected_leak="$1"
  local unexpected_entry="$2"
  shift 2
  local out=""
  local rc=0
  out="$("$@" 2>&1)" || rc=$?
  if [[ "${rc}" -eq 0 ]]; then
    echo "expected non-zero exit for leaked artifact '${expected_leak}'" >&2
    echo "${out}" >&2
    return 1
  fi
  if printf '%s\n' "${out}" | grep -qiF "not in sorted order"; then
    echo "unexpected 'not in sorted order' output:" >&2
    echo "${out}" >&2
    return 1
  fi
  if ! printf '%s\n' "${out}" | grep -qF "${expected_leak}"; then
    echo "missing expected leaked artifact '${expected_leak}':" >&2
    echo "${out}" >&2
    return 1
  fi
  if [[ -n "${unexpected_entry}" ]] && printf '%s\n' "${out}" | grep -qF "${unexpected_entry}"; then
    echo "unexpected false-positive entry '${unexpected_entry}' in leak report:" >&2
    echo "${out}" >&2
    return 1
  fi
}

NON_C_UTF8_LOCALE=""
if command -v locale >/dev/null 2>&1; then
  NON_C_UTF8_LOCALE="$(locale -a 2>/dev/null | grep -iE '^en_US\.(utf-?8)$' | head -n 1 || true)"
fi

if [[ -n "${NON_C_UTF8_LOCALE}" ]]; then
  assert_pass \
    "G2-OSS test.sh post-run /tmp check has 0 false positives on unchanged mixed-case entries under LC_ALL=${NON_C_UTF8_LOCALE}" \
    assert_tmp_check_clean_no_sort_err \
      env LC_ALL="${NON_C_UTF8_LOCALE}" "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check has 0 false positives on unchanged mixed-case entries under LC_COLLATE=${NON_C_UTF8_LOCALE}" \
    assert_tmp_check_clean_no_sort_err \
      env -u LC_ALL LC_COLLATE="${NON_C_UTF8_LOCALE}" "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"

  # Removing a pre-existing entry (imp_C) causes GNU comm to diverge and check sort
  # order; without LC_ALL=C, en_US collation emits 'not in sorted order' and
  # misreports pre-existing imp_a/imp_b as newly leaked orphans.
  rmdir "${MOCK_MIXED_TMP}/imp_C"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check has 0 false positives when pre-existing mixed-case entry disappears under LC_ALL=${NON_C_UTF8_LOCALE}" \
    assert_tmp_check_clean_no_sort_err \
      env LC_ALL="${NON_C_UTF8_LOCALE}" "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check has 0 false positives when pre-existing mixed-case entry disappears under LC_COLLATE=${NON_C_UTF8_LOCALE}" \
    assert_tmp_check_clean_no_sort_err \
      env -u LC_ALL LC_COLLATE="${NON_C_UTF8_LOCALE}" "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  mkdir -p "${MOCK_MIXED_TMP}/imp_C"

  mkdir -p "${MOCK_MIXED_TMP}/imp_Z_leaked"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check detects only newly leaked entry on mixed-case snapshot under LC_ALL=${NON_C_UTF8_LOCALE}" \
    assert_tmp_check_leak_no_sort_err "imp_Z_leaked" "/imp_a" \
      env LC_ALL="${NON_C_UTF8_LOCALE}" "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  rm -rf "${MOCK_MIXED_TMP}/imp_Z_leaked"
else
  echo "  - SKIP (en_US UTF-8 locale unavailable in locale -a): non-C locale collation check"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check has 0 false positives on mixed-case entries (default locale)" \
    assert_tmp_check_clean_no_sort_err \
      "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  mkdir -p "${MOCK_MIXED_TMP}/imp_Z_leaked"
  assert_pass \
    "G2-OSS test.sh post-run /tmp check detects only newly leaked entry on mixed-case snapshot (default locale)" \
    assert_tmp_check_leak_no_sort_err "imp_Z_leaked" "/imp_a" \
      "${TEST_SH}" --check-tmp-orphans "${MOCK_MIXED_SNAP}" "${MOCK_MIXED_TMP}"
  rm -rf "${MOCK_MIXED_TMP}/imp_Z_leaked"
fi

assert_tmp_check_fails_closed_and_cleans_up() {
  local snap_path="$1"
  local tmp_base="$2"
  rm -rf "${tmp_base}"
  mkdir -p "${tmp_base}"
  local out=""
  local rc=0
  out="$(SWARM_TMP_ROOT="${tmp_base}" "${TEST_SH}" --check-tmp-orphans "${snap_path}" "${MOCK_MIXED_TMP}" 2>&1)" || rc=$?
  if [[ "${rc}" -eq 0 ]]; then
    echo "expected non-zero exit when comm fails on ${snap_path}" >&2
    echo "${out}" >&2
    return 1
  fi
  if printf '%s\n' "${out}" | grep -qF "0 leaked artifacts"; then
    echo "unexpected '0 leaked artifacts' on comm failure:" >&2
    echo "${out}" >&2
    return 1
  fi
  if ! printf '%s\n' "${out}" | grep -qF "comm exited"; then
    echo "missing clear comm failure message on stderr:" >&2
    echo "${out}" >&2
    return 1
  fi
  local leftovers=""
  leftovers="$(find "${tmp_base}" -maxdepth 1 -name 'imp_tmp_after.*' 2>/dev/null || true)"
  if [[ -n "${leftovers}" ]]; then
    echo "after_file was not cleaned up on comm failure: ${leftovers}" >&2
    return 1
  fi
}

FAIL_CLOSED_TMP_BASE="${TMP_ROOT}/fail_closed_tmp_base"
assert_pass \
  "G2-OSS test.sh check_tmp_orphans fails closed and cleans up after_file when before_file is missing" \
  assert_tmp_check_fails_closed_and_cleans_up "${TMP_ROOT}/missing_before.snap" "${FAIL_CLOSED_TMP_BASE}"

UNSORTED_SNAP="${TMP_ROOT}/unsorted_before.snap"
printf 'imp_b\nimp_a\n' > "${UNSORTED_SNAP}"
assert_pass \
  "G2-OSS test.sh check_tmp_orphans fails closed and cleans up after_file when before_file is unsorted" \
  assert_tmp_check_fails_closed_and_cleans_up "${UNSORTED_SNAP}" "${FAIL_CLOSED_TMP_BASE}"

# G2-OSS test.sh passes --features bin-assets for impromptu_ui / health_probes_test
# (matches clients/web/Cargo.toml required-features = ["bin-assets"]) across Stage 2, --fast, and Tier 0.
UI_FEAT_WS="${TMP_ROOT}/ui_feat_ws"
UI_FEAT_BIN="${TMP_ROOT}/ui_feat_bin"
UI_FEAT_LOG="${TMP_ROOT}/ui_feat_cargo.log"
mkdir -p "${UI_FEAT_WS}/tools/verify" "${UI_FEAT_WS}/clients/web/tests" "${UI_FEAT_WS}/clients/web/src" "${UI_FEAT_BIN}"
cp -a "${ROOT}/Cargo.toml" "${UI_FEAT_WS}/Cargo.toml"
cp -a "${ROOT}/clients/web/Cargo.toml" "${UI_FEAT_WS}/clients/web/Cargo.toml"
cp -a "${ROOT}/tools/verify/_cargo_env.sh" "${ROOT}/tools/verify/test.sh" "${UI_FEAT_WS}/tools/verify/"
: > "${UI_FEAT_WS}/clients/web/tests/health_probes_test.rs"
: > "${UI_FEAT_WS}/clients/web/src/lib.rs"
cat > "${UI_FEAT_BIN}/node" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
cat > "${UI_FEAT_BIN}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${UI_FEAT_LOG}"
sub="${1:-}"
shift || true
if [[ "${sub}" == "metadata" ]]; then
  printf '{"packages":[{"name":"impromptu_ui"}]}\n'
  exit 0
fi
if [[ "${sub}" != "test" ]]; then
  exit 0
fi
is_ui=0
has_bin_assets=0
has_health_probes=0
prev=""
for arg in "$@"; do
  if [[ "${prev}" == "-p" && "${arg}" == "impromptu_ui" ]]; then
    is_ui=1
  elif [[ "${prev}" == "--features" && ",${arg}," == *",bin-assets,"* ]]; then
    has_bin_assets=1
  elif [[ "${arg}" == --features=* && ",${arg#--features=}," == *",bin-assets,"* ]]; then
    has_bin_assets=1
  elif [[ "${arg}" == "--all-features" ]]; then
    has_bin_assets=1
  elif [[ "${prev}" == "--test" && "${arg}" == "health_probes_test" ]]; then
    has_health_probes=1
  fi
  prev="${arg}"
done
if [[ "${is_ui}" == "1" ]]; then
  if [[ "${has_health_probes}" == "1" && "${has_bin_assets}" == "0" ]]; then
    echo "error: target \`health_probes_test\` in package \`impromptu_ui\` requires the features: \`bin-assets\`" >&2
    exit 101
  fi
  if [[ "${UI_FEAT_WAIT_FOR_HEALTH_PROBES:-0}" == "1" && "${has_health_probes}" == "0" ]]; then
    exit 0
  fi
  if [[ "${has_bin_assets}" == "0" ]]; then
    echo "error: expected --features bin-assets on impromptu_ui cargo test: $*" >&2
    exit 102
  fi
  # Sentinel exit stops test.sh before its host-global /tmp orphan scan and CLI smoke.
  exit 77
fi
exit 0
EOF
chmod +x "${UI_FEAT_BIN}/node" "${UI_FEAT_BIN}/cargo"

run_ui_feat_probe() {
  local wait_hp="$1"
  shift
  : > "${UI_FEAT_LOG}"
  local rc=0
  local out=""
  out="$(
    env -u IMP_REQUIRE_CDP -u IMP_CHANGED_FILES \
      PATH="${UI_FEAT_BIN}:${PATH}" \
      NODE_BIN="${UI_FEAT_BIN}/node" \
      SWARM_TMP_ROOT="${TMP_ROOT}" \
      UI_FEAT_LOG="${UI_FEAT_LOG}" \
      UI_FEAT_WAIT_FOR_HEALTH_PROBES="${wait_hp}" \
      "${UI_FEAT_WS}/tools/verify/test.sh" "$@" 2>&1
  )" || rc=$?
  if [[ "${rc}" -ne 77 ]]; then
    echo "rc=${rc}"
    echo "${out}"
    echo "cargo.log:"
    cat "${UI_FEAT_LOG}"
    return 1
  fi
  return 0
}

assert_pass "test.sh Stage 2 passes --features bin-assets for health_probes_test" \
  run_ui_feat_probe 1 --changed-file README.md
assert_pass "test.sh --fast workspace fallback passes --features bin-assets for health_probes_test" \
  run_ui_feat_probe 1 --fast --changed-file Cargo.toml
assert_pass "test.sh --fast workspace feature:* passes --features bin-assets for health_probes_test" \
  run_ui_feat_probe 1 --fast --changed-file Cargo.toml --changed-file clients/web/src/lib.rs
assert_pass "test.sh --fast affected ui crate (feature:*) passes --features bin-assets for health_probes_test" \
  run_ui_feat_probe 1 --fast --changed-file clients/web/src/lib.rs
assert_pass "test.sh --fast affected ui crate (UI_CLASS=none) passes --features bin-assets for health_probes_test" \
  run_ui_feat_probe 1 --fast --changed-file clients/web
assert_pass "test.sh Tier 0 --fast clients/web passes --features bin-assets" \
  run_ui_feat_probe 1 --fast clients/web
assert_pass "test.sh Tier 0 --fast impromptu_ui passes --features bin-assets" \
  run_ui_feat_probe 1 --fast impromptu_ui
assert_pass "test.sh Tier 0 clients/web/tests/health_probes_test.rs passes --features bin-assets" \
  run_ui_feat_probe 1 clients/web/tests/health_probes_test.rs
assert_pass "test.sh Tier 0 clients/web defaults to --features bin-assets" \
  run_ui_feat_probe 0 clients/web
assert_pass "test.sh Tier 0 impromptu_ui defaults to --features bin-assets" \
  run_ui_feat_probe 0 impromptu_ui
assert_fail_contains \
  "test.sh Tier 0 respects explicit --no-default-features override (and probe catches missing bin-assets)" \
  "requires the features: \`bin-assets\`" \
  run_ui_feat_probe 1 clients/web/tests/health_probes_test.rs --no-default-features

# 4. G3: .imp-* CSS/token class & state-variant coverage in clients/web/.
cat > "${FIX}/clients/web/static/fake_g3_check.ts" <<'EOF'
export function badClass(el: HTMLElement): void {
  el.className = 'imp-unmapped-ghost-class';
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches unstyled concrete .imp-* DOM class in clients/web/" \
  ".imp-unmapped-ghost-class" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/clients/web/static/fake_g3_check.ts" <<'EOF'
declare function createBadge(text: string, opts?: { variant?: string; state?: string }): HTMLElement;
export function badBadge(): HTMLElement {
  return createBadge('oops', { variant: 'state', state: 'nonexistent_tone' });
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-state-pill.<state> variant in createBadge()" \
  ".imp-state-pill.nonexistent_tone" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/clients/web/static/fake_g3_check.ts" <<'EOF'
declare function createStatusDot(state: string): HTMLElement;
export function badDot(): HTMLElement {
  return createStatusDot('phantom_dot_state');
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-dot.<state> variant in createStatusDot()" \
  ".imp-dot.phantom_dot_state" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/clients/web/static/fake_g3_check.ts" <<'EOF'
export function badClassList(el: HTMLElement): void {
  el.classList.add('imp-state-pill', 'unmapped_variant');
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-state-pill.<variant> in classList.add()" \
  ".imp-state-pill.unmapped_variant" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# Positive: CSS defined in clients/web/styles/extra.css (not only tokens.css), dynamic template prefix,
# and ternary condition literals (before `?`) must NOT false-fail.
mkdir -p "${FIX}/clients/web/styles"
cat > "${FIX}/clients/web/styles/extra.css" <<'EOF'
.imp-custom-styled { color: var(--fg); }
.imp-state-pill.custom_ok { color: var(--working); }
.imp-state-pill.idle { color: var(--muted); }
EOF
cat > "${FIX}/clients/web/static/fake_g3_check.ts" <<'EOF'
declare function createBadge(text: string, opts?: { variant?: string; state?: string }): HTMLElement;
export function goodDynamic(el: HTMLElement, kind: string, status: string): HTMLElement {
  el.className = `imp-custom-styled imp-${kind}`;
  return createBadge('ok', { variant: 'state', state: status === 'loading' ? 'custom_ok' : 'idle' });
}
EOF
assert_pass \
  "G3 doctor.sh scans all clients/web/**/*.css and allows dynamic imp-\${kind} prefixes + ternary conditions" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# ---------------------------------------------------------------------------
# doctor.sh [arch-ratchet] preserves explicit caller CARGO_TARGET_DIR for its
# own repo root, and re-scopes to pool-<tc>-<slot> for foreign --root or unset env.
# ---------------------------------------------------------------------------
ARCH_FIX="${TMP_ROOT}/arch_fix"
ARCH_OTHER="${TMP_ROOT}/arch_other"
ARCH_BIN="${TMP_ROOT}/arch_fake_bin"
ARCH_SHARED="${TMP_ROOT}/arch_shared_target"
ARCH_EXPLICIT="${TMP_ROOT}/arch_explicit_target"
ARCH_LOG="${TMP_ROOT}/arch_cargo_td.log"
make_fixture "${ARCH_FIX}"
make_fixture "${ARCH_OTHER}"
mkdir -p "${ARCH_BIN}"
cp "${DOCTOR_SH}" "${TEST_SH}" "${ROOT}/tools/verify/_cargo_env.sh" "${ARCH_FIX}/tools/verify/"
chmod +x "${ARCH_FIX}/tools/verify/doctor.sh" "${ARCH_FIX}/tools/verify/test.sh"
for req in README.md compile.sh mutants.sh; do
  printf '# fixture\n' > "${ARCH_FIX}/tools/verify/${req}"
done
for d in "${ARCH_FIX}" "${ARCH_OTHER}"; do
  printf '[package]\nname = "impromptu"\nversion = "0.0.1"\nedition = "2021"\n' > "${d}/imp/Cargo.toml"
  printf -- '-   `imp/` (`impromptu`): Minimal fixture CLI crate.\n' >> "${d}/ARCHITECTURE.md"
  cp "${ROOT}/tools/verify/arch_ratchet.toml" "${d}/tools/verify/arch_ratchet.toml"
done
cat > "${ARCH_BIN}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
td="${CARGO_TARGET_DIR:-UNSET}"
printf '%s\n' "${td}" > "${ARCH_CARGO_LOG}"
mkdir -p "${td}/debug"
cat > "${td}/debug/imp" <<'IMP'
#!/usr/bin/env bash
exit 0
IMP
chmod +x "${td}/debug/imp"
EOF
chmod +x "${ARCH_BIN}/cargo"

check_arch_target_dir() {
  local mode="$1"
  local target_root="$2"
  rm -rf "${ARCH_EXPLICIT}" "${ARCH_SHARED}" "${ARCH_LOG}"
  local -a env_args=(
    -u IMP_BIN -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE
    "PATH=${ARCH_BIN}:${PATH}"
    "IMP_ARCH_SKIP_PATH=1"
    "CARGO_BUILD_TARGET_DIR=${ARCH_SHARED}"
    "ARCH_CARGO_LOG=${ARCH_LOG}"
  )
  if [[ "${mode}" == "unset" ]]; then
    env_args=(-u CARGO_TARGET_DIR "${env_args[@]}")
  else
    env_args+=("CARGO_TARGET_DIR=${ARCH_EXPLICIT}")
  fi
  env "${env_args[@]}" "${ARCH_FIX}/tools/verify/doctor.sh" --root "${target_root}" --strict || return 1
  [[ -s "${ARCH_LOG}" ]] || { echo "expected fake cargo invocation" >&2; return 1; }
  local got
  got="$(cat "${ARCH_LOG}")"
  if [[ "${mode}" == "preserve" ]]; then
    [[ "${got}" == "${ARCH_EXPLICIT}" ]] || { echo "expected ${ARCH_EXPLICIT}, got ${got}" >&2; return 1; }
  else
    [[ "${got}" == "${ARCH_SHARED}/pool-"* ]] || { echo "expected ${ARCH_SHARED}/pool-*, got ${got}" >&2; return 1; }
  fi
}

assert_pass "doctor.sh arch-ratchet preserves explicit CARGO_TARGET_DIR for own root" \
  check_arch_target_dir preserve "${ARCH_FIX}"
assert_pass "doctor.sh arch-ratchet re-scopes CARGO_TARGET_DIR for foreign --root" \
  check_arch_target_dir rescope "${ARCH_OTHER}"
assert_pass "doctor.sh arch-ratchet scopes CARGO_TARGET_DIR when unset" \
  check_arch_target_dir unset "${ARCH_FIX}"

ARCH_PREBUILT="${TMP_ROOT}/arch_prebuilt_imp"
ARCH_PREBUILT_LOG="${TMP_ROOT}/arch_prebuilt.log"
cat > "${ARCH_PREBUILT}" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${ARCH_PREBUILT_LOG:?}"
exit 0
EOF
chmod +x "${ARCH_PREBUILT}"
check_arch_prebuilt_bin() {
  local skip_path="$1"
  local extra_file="${2:-}"
  rm -rf "${ARCH_SHARED}" "${ARCH_LOG}" "${ARCH_PREBUILT_LOG}"
  local -a args=(--root "${ARCH_FIX}" --strict)
  if [[ -n "${extra_file}" ]]; then
    args+=(--changed-only --files "${extra_file}")
  fi
  env -u IMP_BIN -u CARGO_TARGET_DIR -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE \
    "PATH=${ARCH_BIN}:${PATH}" \
    "IMP_ARCH_SKIP_PATH=${skip_path}" \
    "IMP_ARCH_BIN=${ARCH_PREBUILT}" \
    "ARCH_PREBUILT_LOG=${ARCH_PREBUILT_LOG}" \
    "CARGO_BUILD_TARGET_DIR=${ARCH_SHARED}" \
    "ARCH_CARGO_LOG=${ARCH_LOG}" \
    "${ARCH_FIX}/tools/verify/doctor.sh" "${args[@]}" || return 1
  if [[ "${skip_path}" == "0" && -z "${extra_file}" ]]; then
    [[ ! -s "${ARCH_LOG}" ]] || { echo "expected no cargo build when IMP_ARCH_BIN is fresh" >&2; return 1; }
    grep -q -- '--check' "${ARCH_PREBUILT_LOG}" || { echo "expected IMP_ARCH_BIN --check call" >&2; return 1; }
  else
    [[ -s "${ARCH_LOG}" ]] || { echo "expected cargo rebuild when IMP_ARCH_BIN is bypassed" >&2; return 1; }
    [[ ! -s "${ARCH_PREBUILT_LOG}" ]] || { echo "expected IMP_ARCH_BIN not to run" >&2; return 1; }
  fi
}
assert_pass "doctor.sh arch-ratchet reuses fresh IMP_ARCH_BIN without cargo build" \
  check_arch_prebuilt_bin 0
assert_pass "doctor.sh arch-ratchet ignores IMP_ARCH_BIN when IMP_ARCH_SKIP_PATH=1" \
  check_arch_prebuilt_bin 1
assert_pass "doctor.sh arch-ratchet bypasses IMP_ARCH_BIN when arch source is touched" \
  check_arch_prebuilt_bin 0 "packages/services/src/contracts/arch_gates.rs"
assert_pass "doctor.sh arch-ratchet bypasses IMP_ARCH_BIN when fallback precedes arch source" \
  check_arch_prebuilt_bin 0 "Cargo.toml,packages/services/src/contracts/arch_gates.rs"

ARCH_FOREIGN_LOG="${TMP_ROOT}/arch_foreign.log"
check_arch_foreign_pool_imp() {
  local mode="$1"
  rm -rf "${ARCH_SHARED}" "${ARCH_EXPLICIT}" "${ARCH_LOG}" "${ARCH_PREBUILT_LOG}" "${ARCH_FOREIGN_LOG}"
  local pool_td
  pool_td="$(
    env -u CARGO_TARGET_DIR "CARGO_BUILD_TARGET_DIR=${ARCH_SHARED}" \
      bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s\n" "${CARGO_TARGET_DIR}"' \
      _ "${ARCH_FIX}/tools/verify/_cargo_env.sh" "${ARCH_FIX}"
  )"
  mkdir -p "${pool_td}/debug"
  cat > "${pool_td}/debug/imp" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${ARCH_FOREIGN_LOG:?}"
exit 0
EOF
  chmod +x "${pool_td}/debug/imp"
  local -a env_args=(
    -u IMP_BIN -u IMP_ARCH_BIN -u CARGO_TARGET_DIR
    -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE
    "PATH=${ARCH_BIN}:${PATH}"
    "CARGO_BUILD_TARGET_DIR=${ARCH_SHARED}"
    "ARCH_CARGO_LOG=${ARCH_LOG}"
    "ARCH_PREBUILT_LOG=${ARCH_PREBUILT_LOG}"
    "ARCH_FOREIGN_LOG=${ARCH_FOREIGN_LOG}"
  )
  case "${mode}" in
    skip_path)
      env_args+=("IMP_ARCH_SKIP_PATH=1")
      ;;
    no_shadow)
      env_args+=("IMP_ARCH_SKIP_PATH=0" "IMP_ARCH_BIN=${ARCH_PREBUILT}")
      ;;
    explicit_own)
      mkdir -p "${ARCH_EXPLICIT}/debug"
      cp "${pool_td}/debug/imp" "${ARCH_EXPLICIT}/debug/imp"
      env_args+=("CARGO_TARGET_DIR=${ARCH_EXPLICIT}" "IMP_ARCH_SKIP_PATH=1")
      ;;
  esac
  env "${env_args[@]}" "${ARCH_FIX}/tools/verify/doctor.sh" --root "${ARCH_FIX}" --strict || return 1
  case "${mode}" in
    skip_path)
      [[ ! -s "${ARCH_FOREIGN_LOG}" ]] || { echo "foreign pooled imp must not run under IMP_ARCH_SKIP_PATH=1" >&2; return 1; }
      [[ -s "${ARCH_LOG}" ]] || { echo "expected cargo rebuild instead of foreign pooled imp" >&2; return 1; }
      ;;
    no_shadow)
      [[ ! -s "${ARCH_FOREIGN_LOG}" ]] || { echo "foreign pooled imp must not shadow IMP_ARCH_BIN" >&2; return 1; }
      [[ ! -s "${ARCH_LOG}" ]] || { echo "expected no cargo build when IMP_ARCH_BIN is fresh" >&2; return 1; }
      grep -q -- '--check' "${ARCH_PREBUILT_LOG}" || { echo "expected IMP_ARCH_BIN --check call" >&2; return 1; }
      ;;
    explicit_own)
      [[ ! -s "${ARCH_LOG}" ]] || { echo "expected explicit own-root CARGO_TARGET_DIR/debug/imp reuse" >&2; return 1; }
      grep -q -- '--check' "${ARCH_FOREIGN_LOG}" || { echo "expected explicit own-root imp --check call" >&2; return 1; }
      ;;
  esac
}
assert_pass "doctor.sh arch-ratchet skips foreign pooled imp under IMP_ARCH_SKIP_PATH=1" \
  check_arch_foreign_pool_imp skip_path
assert_pass "doctor.sh arch-ratchet does not let foreign pooled imp shadow IMP_ARCH_BIN" \
  check_arch_foreign_pool_imp no_shadow
assert_pass "doctor.sh arch-ratchet still reuses explicit own-root CARGO_TARGET_DIR/debug/imp" \
  check_arch_foreign_pool_imp explicit_own

# ── ui-connection-hygiene (raw sync.lastSeq, /api/events EventSource, setInterval poll) ──
CONN_FIX="${TMP_ROOT}/conn_hygiene"
mkdir -p "${CONN_FIX}/packages/demo/ui/tests" "${CONN_FIX}/clients/web/tests"
printf '// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n' > "${CONN_FIX}/clients/web/tests/common.rs"
printf '// stub\n' > "${CONN_FIX}/packages/demo/ui/tests/demo_cdp.test.ts"
cat > "${CONN_FIX}/packages/demo/ui/clean.ts" <<'TS'
// sync.value.lastSeq and new EventSource('/api/events') in comments are allowed.
export const tick = (fn: () => void) => setInterval(fn, 1000);
TS
check_conn_hygiene_clean() {
  local out
  out="$("${SCRIPT_DIR}/doctor.sh" --root "${CONN_FIX}" --ui-only --skip-build-fe --strict 2>&1 || true)"
  if printf '%s\n' "${out}" | grep -q 'ui-connection-hygiene'; then
    printf '%s\n' "${out}" >&2
    return 1
  fi
}
assert_pass "doctor.sh ui-connection-hygiene ignores comments and pure timers" \
  check_conn_hygiene_clean
cat > "${CONN_FIX}/packages/demo/ui/bad.ts" <<'TS'
export const a = (sync: { value: { lastSeq: number } }) => sync.value.lastSeq;
export const b = () => new EventSource('/api/events');
export const c = () => setInterval(() => { void fetch('/api/status'); }, 5000);
TS
assert_fail_contains "doctor.sh --strict rejects raw sync.lastSeq in plugin UI" \
  "packages/demo/ui/bad.ts:1" \
  "${SCRIPT_DIR}/doctor.sh" --root "${CONN_FIX}" --ui-only --skip-build-fe --strict
assert_fail_contains "doctor.sh --strict rejects direct new EventSource('/api/events') in plugin UI" \
  "packages/demo/ui/bad.ts:2" \
  "${SCRIPT_DIR}/doctor.sh" --root "${CONN_FIX}" --ui-only --skip-build-fe --strict
assert_fail_contains "doctor.sh --strict rejects setInterval fetch polling in plugin UI" \
  "packages/demo/ui/bad.ts:3" \
  "${SCRIPT_DIR}/doctor.sh" --root "${CONN_FIX}" --ui-only --skip-build-fe --strict

echo "=== [test_oss_gates] ALL ${PASS_COUNT} ASSERTIONS PASSED ==="
