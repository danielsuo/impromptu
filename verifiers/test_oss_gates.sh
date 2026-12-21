#!/usr/bin/env bash
# Hermetic red-green regression tests for G1-OSS, G2-OSS, and G3 verifier gates
# in verifiers/doctor.sh, verifiers/test.sh, and verifiers/pre_push_audit.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DOCTOR_SH="${ROOT}/verifiers/doctor.sh"
TEST_SH="${ROOT}/verifiers/test.sh"
AUDIT_SH="${ROOT}/verifiers/pre_push_audit.sh"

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
    "${dest}/plugins/store/src" "${dest}/plugins/store/tests" \
    "${dest}/ui/dist" "${dest}/ui/components/dist" "${dest}/ui/core" \
    "${dest}/ui/theme" "${dest}/ui/static" "${dest}/ui/tests" \
    "${dest}/plugins/flywheel/skills/flywheel/references" \
    "${dest}/ui/scripts" "${dest}/verifiers" "${dest}/.github/workflows"

  for f in Cargo.toml LICENSE README.md TODO.md; do
    [[ -f "${ROOT}/${f}" ]] && cp -a "${ROOT}/${f}" "${dest}/"
  done
  cp -a "${ROOT}/plugins/store/Cargo.toml" "${dest}/plugins/store/Cargo.toml"
  cp -a "${ROOT}/plugins/store/plugin.toml" "${dest}/plugins/store/plugin.toml"
  cp -a "${ROOT}/ui/theme/tokens.css" "${dest}/ui/theme/tokens.css"
  for f in theme.css boot.css boot.js index.html asset_manifest.json embedded_assets.in; do
    [[ -f "${ROOT}/ui/dist/${f}" ]] && cp -a "${ROOT}/ui/dist/${f}" "${dest}/ui/dist/${f}"
  done
  cp -a "${ROOT}/ui/tests/common.rs" "${ROOT}/ui/tests/impromptu_ui_common.rs" "${dest}/ui/tests/"
  cp -a "${ROOT}/verifiers/README.md" "${ROOT}/verifiers/doctor.sh" \
    "${ROOT}/verifiers/_js_minify.py" \
    "${ROOT}/verifiers/compile.sh" "${ROOT}/verifiers/test.sh" \
    "${ROOT}/verifiers/mutants.sh" "${ROOT}/verifiers/pre_push_audit.sh" "${dest}/verifiers/"
  cp -a "${ROOT}/ui/scripts/build_frontend.sh" "${dest}/ui/scripts/"
  printf '# core\nSee plugins/README.md, imp/README.md, src/lib.rs\n' > "${dest}/core/README.md"
  printf '# plugins\nplugins/store/ Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker Skills Console Telemetry Tracing Tape\n' > "${dest}/plugins/README.md"
  printf '# store\n' > "${dest}/plugins/store/README.md"
  printf '# imp\ncore/README.md plugins/README.md imp/src/lib.rs imp/src/lifecycle.rs imp/src/bin/imp.rs\n' > "${dest}/imp/README.md"
  printf '#[test] fn store_smoke() {}\n' > "${dest}/plugins/store/tests/s_test.rs"
  printf 'pub fn ok() {}\n' > "${dest}/core/src/lib.rs"
  mkdir -p "${dest}/core/src/plugin"
  printf 'pub struct ToolDecl;\npub struct EmitMsg;\n' > "${dest}/core/src/plugin/protocol.rs"
  printf '# Minimal AGENTS\nContext Event Func Source emit Plugin Node Edge StoreEvent\n`core/` `imp/` `plugins/store/` `verifiers/`\nIMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store *Plugin\nplugins/flywheel/skills/flywheel/SKILL.md verifiers/doctor.sh verifiers/pre_push_audit.sh\n' \
    > "${dest}/AGENTS.md"
  printf '# Minimal Flywheel Skill\nContext Event Func Source emit Plugin Node Edge StoreEvent\n`core/` `imp/` `plugins/store/` `verifiers/`\n' \
    > "${dest}/plugins/flywheel/skills/flywheel/SKILL.md"
  printf '# Minimal UI Architecture\n' > "${dest}/plugins/flywheel/skills/flywheel/references/ui-architecture.md"
  printf '# Feature Map\nui/theme/ ui/core/ ui/components/ ui/static/ ui/skills/\n' > "${dest}/plugins/flywheel/skills/flywheel/references/ui-feature-map.md"
  cat > "${dest}/.github/workflows/release.yml" <<'EOF'
name: Release
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: |
          ./verifiers/doctor.sh --strict
          ./verifiers/pre_push_audit.sh --skip-tests
          for manifest in plugins/*/plugin.toml; do
            echo "${manifest}"
          done
          find ui/dist ui/components/dist ui/core plugins -type f
          cp ui/theme/tokens.css "${RUNNER_TEMP}/tokens.css"
          cp README.md "${RUNNER_TEMP}/README.md"
          cp LICENSE "${RUNNER_TEMP}/LICENSE"
          cd "${RUNNER_TEMP}/dist"
          sha256sum ./*.tar.gz
EOF
}

echo "=== [test_oss_gates] Running G1-OSS, G2-OSS, and G3 red-green verifier tests ==="

# 1. Positive live repo HEAD baseline.
assert_pass \
  "live repo HEAD passes verifiers/doctor.sh --strict" \
  "${DOCTOR_SH}" --root "${ROOT}" --strict

FIX="${TMP_ROOT}/ws"
make_fixture "${FIX}"

assert_pass \
  "clean fixture passes verifiers/doctor.sh --strict" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# 2. G1-OSS: TODO.md internal-symbol leak & .github/workflows/release.yml local paths.
cp "${FIX}/TODO.md" "${TMP_ROOT}/TODO.md.bak"
printf '\n- Internal ref %s%s/foo\n' "goo" "gle3" >> "${FIX}/TODO.md"
assert_fail_contains \
  "G1-OSS doctor.sh catches internal-symbol leak in TODO.md" \
  "oss-leak-guard" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
mv "${TMP_ROOT}/TODO.md.bak" "${FIX}/TODO.md"

mkdir -p "${FIX}/todo"
printf '# Trust\n- Internal ref %s%s/foo\n' "goo" "gle3" > "${FIX}/todo/TRUST.md"
assert_fail_contains \
  "G1-OSS doctor.sh catches internal-symbol leak in todo/TRUST.md" \
  "oss-leak-guard" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -rf "${FIX}/todo"

cp "${FIX}/.github/workflows/release.yml" "${TMP_ROOT}/release.yml.bak"
python3 - "${FIX}/.github/workflows/release.yml" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
p.write_text(p.read_text(encoding="utf-8").replace("ui/dist", "ui/deleted_features"), encoding="utf-8")
PY
assert_fail_contains \
  "G1-OSS doctor.sh catches missing find path in .github/workflows/release.yml" \
  "ui/deleted_features" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
assert_fail_contains \
  "G1-OSS pre_push_audit.sh catches missing find path in .github/workflows/release.yml" \
  "ui/deleted_features" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${FIX}" --skip-tests
cp "${TMP_ROOT}/release.yml.bak" "${FIX}/.github/workflows/release.yml"

python3 - "${FIX}/.github/workflows/release.yml" <<'PY'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
p.write_text(p.read_text(encoding="utf-8").replace("plugins/*/plugin.toml", "plugins/*/missing.toml"), encoding="utf-8")
PY
assert_fail_contains \
  "G1-OSS doctor.sh catches unmatched glob in .github/workflows/release.yml" \
  "plugins/*/missing.toml" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
mv "${TMP_ROOT}/release.yml.bak" "${FIX}/.github/workflows/release.yml"

# 3. G2-OSS: 0-byte docs, stray *.orig/*.rej, bare mkdtemp/tempdir, and post-run /tmp orphan check.
mkdir -p "${FIX}/docs"
: > "${FIX}/docs/empty_truncated.md"
assert_fail_contains \
  "G2-OSS doctor.sh catches 0-byte .md doc file" \
  "0-byte doc file" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/docs/empty_truncated.md"

# Positive: 0-byte .gitkeep and __init__.py are allowed.
: > "${FIX}/docs/.gitkeep"
: > "${FIX}/docs/__init__.py"
assert_pass \
  "G2-OSS doctor.sh allows 0-byte .gitkeep and __init__.py" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -rf "${FIX}/docs"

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

cat > "${FIX}/verifiers/fake_bare_mktemp_test.sh" <<'EOF'
#!/usr/bin/env bash
d="$(mktemp -d)"
EOF
assert_fail_contains \
  "G2-OSS doctor.sh catches bare mktemp -d in shell test script without SWARM_TMP_ROOT|TEST_TMPDIR|TMPDIR" \
  "bare \`mktemp -d\`" \
  "${DOCTOR_SH}" --root "${FIX}" --strict
rm -f "${FIX}/verifiers/fake_bare_mktemp_test.sh"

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

# 4. G3: .imp-* CSS/token class & state-variant coverage in ui/.
cat > "${FIX}/ui/static/fake_g3_check.ts" <<'EOF'
export function badClass(el: HTMLElement): void {
  el.className = 'imp-unmapped-ghost-class';
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches unstyled concrete .imp-* DOM class in ui/" \
  ".imp-unmapped-ghost-class" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/ui/static/fake_g3_check.ts" <<'EOF'
declare function createBadge(text: string, opts?: { variant?: string; state?: string }): HTMLElement;
export function badBadge(): HTMLElement {
  return createBadge('oops', { variant: 'state', state: 'nonexistent_tone' });
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-state-pill.<state> variant in createBadge()" \
  ".imp-state-pill.nonexistent_tone" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/ui/static/fake_g3_check.ts" <<'EOF'
declare function createStatusDot(state: string): HTMLElement;
export function badDot(): HTMLElement {
  return createStatusDot('phantom_dot_state');
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-dot.<state> variant in createStatusDot()" \
  ".imp-dot.phantom_dot_state" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

cat > "${FIX}/ui/static/fake_g3_check.ts" <<'EOF'
export function badClassList(el: HTMLElement): void {
  el.classList.add('imp-state-pill', 'unmapped_variant');
}
EOF
assert_fail_contains \
  "G3 doctor.sh catches missing .imp-state-pill.<variant> in classList.add()" \
  ".imp-state-pill.unmapped_variant" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

# Positive: CSS defined in ui/styles/extra.css (not only tokens.css), dynamic template prefix,
# and ternary condition literals (before `?`) must NOT false-fail.
mkdir -p "${FIX}/ui/styles"
cat > "${FIX}/ui/styles/extra.css" <<'EOF'
.imp-custom-styled { color: var(--fg); }
.imp-state-pill.custom_ok { color: var(--working); }
.imp-state-pill.idle { color: var(--muted); }
EOF
cat > "${FIX}/ui/static/fake_g3_check.ts" <<'EOF'
declare function createBadge(text: string, opts?: { variant?: string; state?: string }): HTMLElement;
export function goodDynamic(el: HTMLElement, kind: string, status: string): HTMLElement {
  el.className = `imp-custom-styled imp-${kind}`;
  return createBadge('ok', { variant: 'state', state: status === 'loading' ? 'custom_ok' : 'idle' });
}
EOF
assert_pass \
  "G3 doctor.sh scans all ui/**/*.css and allows dynamic imp-\${kind} prefixes + ternary conditions" \
  "${DOCTOR_SH}" --root "${FIX}" --strict

echo "=== [test_oss_gates] ALL ${PASS_COUNT} ASSERTIONS PASSED ==="
