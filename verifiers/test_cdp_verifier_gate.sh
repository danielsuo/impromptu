#!/usr/bin/env bash
# Hermetic red-green regression tests for #10h (doctor.sh) & fail-closed CDP enforcement (test.sh).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
DOCTOR_SH="${ROOT}/verifiers/doctor.sh"

TMP_BASE="${SWARM_TMP_ROOT:-/tmp}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/cdp_gate.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

# Copy minimal tree needed by doctor.sh so we can inject negative mutations hermetically.
make_fixture() {
  local dest="$1"
  mkdir -p "${dest}"
  cp -a "${ROOT}/Cargo.toml" "${dest}/"
  for d in core host imp plugins ui skills verifiers eval; do
    if [[ -d "${ROOT}/${d}" ]]; then
      cp -a "${ROOT}/${d}" "${dest}/"
    fi
  done
}

# 1. Baseline workspace passes doctor.sh --strict.
echo "[1/5] Positive baseline: verifiers/doctor.sh --strict"
"${DOCTOR_SH}" --root "${ROOT}" --strict >/dev/null

FIX="${TMP_ROOT}/ws"
make_fixture "${FIX}"

# 2. Negative: unguarded raw google-chrome exists() in ui/tests/*_test.rs must fail closed.
echo "[2/5] Negative: unguarded raw Chrome exists() check fails doctor.sh --strict"
cat > "${FIX}/ui/tests/fake_skip_test.rs" <<'EOF'
#[test]
fn fake_cdp() {
    if !std::path::Path::new("/usr/bin/google-chrome").exists() { return; }
}
EOF
if "${DOCTOR_SH}" --root "${FIX}" --strict >/dev/null 2>&1; then
  echo "  ✗ doctor.sh --strict failed to catch raw Chrome skip guard" >&2
  exit 1
fi
rm -f "${FIX}/ui/tests/fake_skip_test.rs"

# 3. Negative: silent sys.exit(0) on missing websockets must fail closed.
echo "[3/5] Negative: silent sys.exit(0) on missing websockets fails doctor.sh --strict"
cat > "${FIX}/ui/tests/fake_ws_skip_test.rs" <<'EOF'
const PY: &str = r#"
try:
    import websockets
except ImportError:
    sys.exit(0)
"#;
EOF
if "${DOCTOR_SH}" --root "${FIX}" --strict >/dev/null 2>&1; then
  echo "  ✗ doctor.sh --strict failed to catch silent sys.exit(0) websockets skip" >&2
  exit 1
fi
rm -f "${FIX}/ui/tests/fake_ws_skip_test.rs"

# 4. Negative: new ui/widgets/<slice>/ without mapped CDP test fails closed.
echo "[4/5] Negative: unmapped ui/widgets/<slice>/ fails doctor.sh --strict"
mkdir -p "${FIX}/ui/widgets/untested_slice"
touch "${FIX}/ui/widgets/untested_slice/index.ts"
if "${DOCTOR_SH}" --root "${FIX}" --strict >/dev/null 2>&1; then
  echo "  ✗ doctor.sh --strict failed to catch unmapped ui/widgets/untested_slice/" >&2
  exit 1
fi
rm -rf "${FIX}/ui/widgets/untested_slice"

# 5. Negative: IMP_REQUIRE_CDP=1 with missing Chrome fails closed on full_ui_cdp_sweep_test.
echo "[5/5] Negative: IMP_REQUIRE_CDP=1 + missing Chrome fails closed in cargo test"
if (
  cd "${ROOT}" && \
  IMP_REQUIRE_CDP=1 IMP_CHROME_BIN=/nonexistent/google-chrome \
  cargo test -q -p impromptu_ui --test full_ui_cdp_sweep_test >/dev/null 2>&1
); then
  echo "  ✗ full_ui_cdp_sweep_test silently passed with IMP_REQUIRE_CDP=1 and missing Chrome!" >&2
  exit 1
fi

echo "  ✓ All 5 red-green CDP verifier gate checks passed!"
