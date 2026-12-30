#!/usr/bin/env bash
# Hermetic tests for tools/verify/_cargo_env.sh (sccache auto-detect + fallback) and tools/verify/compile.sh
# (scoped -p clippy, conservative --workspace fallback, non-Rust skip, and --full dual-toolchain).
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CARGO_ENV_SH="${SCRIPT_DIR}/_cargo_env.sh"
COMPILE_SH="${SCRIPT_DIR}/compile.sh"

TMP_BASE="${TEST_TMPDIR:-${SWARM_TMP_ROOT:-/tmp}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/test_compile.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0

assert_eq() {
  local label="$1"
  local expected="$2"
  local actual="$3"
  if [[ "${expected}" != "${actual}" ]]; then
    echo "  ✗ FAIL [${label}]: expected='${expected}' actual='${actual}'" >&2
    exit 1
  fi
  echo "  ✓ PASS: ${label}"
  PASS_COUNT=$((PASS_COUNT + 1))
}

assert_contains() {
  local label="$1"
  local needle="$2"
  local haystack="$3"
  if [[ "${haystack}" != *"${needle}"* ]]; then
    echo "  ✗ FAIL [${label}]: missing '${needle}' in:" >&2
    printf '%s\n' "${haystack}" >&2
    exit 1
  fi
  echo "  ✓ PASS: ${label}"
  PASS_COUNT=$((PASS_COUNT + 1))
}

assert_not_contains() {
  local label="$1"
  local needle="$2"
  local haystack="$3"
  if [[ "${haystack}" == *"${needle}"* ]]; then
    echo "  ✗ FAIL [${label}]: unexpected '${needle}' in:" >&2
    printf '%s\n' "${haystack}" >&2
    exit 1
  fi
  echo "  ✓ PASS: ${label}"
  PASS_COUNT=$((PASS_COUNT + 1))
}

# Build isolated stub toolchain + fake workspace.
WS="${TMP_ROOT}/ws"
mkdir -p "${WS}/tools/verify" "${WS}/core/src" "${WS}/packages/store/src" "${WS}/packages/alpha/src" "${WS}/packages/beta/src"
cp "${CARGO_ENV_SH}" "${WS}/tools/verify/_cargo_env.sh"
cp "${COMPILE_SH}" "${WS}/tools/verify/compile.sh"
chmod +x "${WS}/tools/verify/compile.sh"

cat > "${WS}/Cargo.toml" <<'EOF'
[workspace]
resolver = "2"
members = ["core", "packages/store", "packages/alpha", "packages/beta"]
EOF
touch "${WS}/Cargo.lock"
cat > "${WS}/core/Cargo.toml" <<'EOF'
[package]
name = "impromptu_core"
version = "0.0.1"
edition = "2021"
EOF
cat > "${WS}/packages/store/Cargo.toml" <<'EOF'
[package]
name = "impromptu_store"
version = "0.0.1"
edition = "2021"
EOF
cat > "${WS}/packages/alpha/Cargo.toml" <<'EOF'
[package]
name = "impromptu_alpha"
version = "0.0.1"
edition = "2021"
EOF
cat > "${WS}/packages/beta/Cargo.toml" <<'EOF'
[package]
name = "impromptu_beta"
version = "0.0.1"
edition = "2021"
EOF
printf 'pub fn a() {}\n' > "${WS}/packages/alpha/src/lib.rs"
printf 'pub fn b() {}\n' > "${WS}/packages/beta/src/lib.rs"
printf 'pub fn c() {}\n' > "${WS}/core/src/lib.rs"
printf 'pub fn s() {}\n' > "${WS}/packages/store/src/lib.rs"
printf '# Readme\n' > "${WS}/README.md"

SHARED_HOME="${TMP_ROOT}/home"
mkdir -p "${SHARED_HOME}/.cargo"
cat > "${SHARED_HOME}/.cargo/config.toml" <<EOF
[build]
target-dir = "${TMP_ROOT}/shared_target"
EOF

STUB_BIN_OK="${TMP_ROOT}/bin_ok"
STUB_BIN_NOSCC="${TMP_ROOT}/bin_nosc"
STUB_BIN_BADSCC="${TMP_ROOT}/bin_badsc"
mkdir -p "${STUB_BIN_OK}" "${STUB_BIN_NOSCC}" "${STUB_BIN_BADSCC}"

cat > "${STUB_BIN_OK}/cargo" <<'EOF'
#!/usr/bin/env bash
if [[ -n "${STUB_CARGO_LOG:-}" ]]; then
  printf 'tc=%s|td=%s|wrapper=%s|args=%s\n' \
    "${RUSTUP_TOOLCHAIN:-default}" \
    "${CARGO_TARGET_DIR:-}" \
    "${RUSTC_WRAPPER-<unset>}" \
    "$*" >> "${STUB_CARGO_LOG}"
fi
exit 0
EOF

cat > "${STUB_BIN_OK}/rustup" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "toolchain" && "${2:-}" == "list" ]]; then
  printf '1.93.0-x86_64-unknown-linux-gnu\n1.101.0-x86_64-unknown-linux-gnu (default)\n'
  exit 0
fi
exit 0
EOF

cat > "${STUB_BIN_OK}/rustc" <<'EOF'
#!/usr/bin/env bash
echo "rustc ${RUSTUP_TOOLCHAIN:-1.101.0} (deadbeef 2026-01-01)"
EOF

cat > "${STUB_BIN_OK}/sccache" <<'EOF'
#!/usr/bin/env bash
if [[ "${1:-}" == "--version" ]]; then
  echo "sccache 0.10.0"
  exit 0
fi
if [[ "${1:-}" == "--show-stats" ]]; then
  echo "Compile requests 0"
  exit 0
fi
exit 0
EOF

chmod +x "${STUB_BIN_OK}/cargo" "${STUB_BIN_OK}/rustup" "${STUB_BIN_OK}/rustc" "${STUB_BIN_OK}/sccache"
cp "${STUB_BIN_OK}/cargo" "${STUB_BIN_OK}/rustup" "${STUB_BIN_OK}/rustc" "${STUB_BIN_NOSCC}/"
cp "${STUB_BIN_OK}/cargo" "${STUB_BIN_OK}/rustup" "${STUB_BIN_OK}/rustc" "${STUB_BIN_BADSCC}/"

cat > "${STUB_BIN_BADSCC}/sccache" <<'EOF'
#!/usr/bin/env bash
exit 42
EOF
chmod +x "${STUB_BIN_BADSCC}/sccache"

# Minimal PATH containing system coreutils + python3 (no external sccache) for negative tests.
if [[ -n "${PYTHON3_BIN:-}" && "${PYTHON3_BIN}" == */* && "${PYTHON3_BIN}" != /* ]]; then
  PYTHON3_BIN="$(pwd)/${PYTHON3_BIN}"
  export PYTHON3_BIN
fi
SYS_PATH="${TMP_ROOT}/sys_bin"
mkdir -p "${SYS_PATH}"
for cmd in awk bash cat chmod cp dirname env grep head mkdir mktemp printf python3 rm sed sort tr; do
  if p="$(command -v "${cmd}" 2>/dev/null)"; then
    ln -sf "${p}" "${SYS_PATH}/${cmd}"
  fi
done

# 1. _cargo_env.sh auto-enables RUSTC_WRAPPER when sccache is on PATH and healthy.
GOT_WRAPPER_OK="$(
  env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    PATH="${STUB_BIN_OK}:${SYS_PATH}" \
    bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s" "${RUSTC_WRAPPER-<unset>}"' \
    _ "${WS}/tools/verify/_cargo_env.sh" "${WS}"
)"
assert_eq "sccache auto-detected when RUSTC_WRAPPER unset" "${STUB_BIN_OK}/sccache" "${GOT_WRAPPER_OK}"

# 2. Explicit empty RUSTC_WRAPPER="" and custom RUSTC_WRAPPER are preserved.
GOT_WRAPPER_EMPTY="$(
  env RUSTC_WRAPPER="" HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    PATH="${STUB_BIN_OK}:${SYS_PATH}" \
    bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s" "${RUSTC_WRAPPER-<unset>}"' \
    _ "${WS}/tools/verify/_cargo_env.sh" "${WS}"
)"
assert_eq "explicit empty RUSTC_WRAPPER preserved" "" "${GOT_WRAPPER_EMPTY}"

GOT_WRAPPER_CUSTOM="$(
  env RUSTC_WRAPPER="/custom/wrapper" HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    PATH="${STUB_BIN_OK}:${SYS_PATH}" \
    bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s" "${RUSTC_WRAPPER-<unset>}"' \
    _ "${WS}/tools/verify/_cargo_env.sh" "${WS}"
)"
assert_eq "explicit custom RUSTC_WRAPPER preserved" "/custom/wrapper" "${GOT_WRAPPER_CUSTOM}"

# 3. Missing or failing sccache falls back cleanly without error.
GOT_WRAPPER_MISSING="$(
  env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    PATH="${STUB_BIN_NOSCC}:${SYS_PATH}" \
    bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s" "${RUSTC_WRAPPER-<unset>}"' \
    _ "${WS}/tools/verify/_cargo_env.sh" "${WS}"
)"
assert_eq "missing sccache leaves RUSTC_WRAPPER unset" "<unset>" "${GOT_WRAPPER_MISSING}"

GOT_WRAPPER_BAD="$(
  env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    PATH="${STUB_BIN_BADSCC}:${SYS_PATH}" \
    bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s" "${RUSTC_WRAPPER-<unset>}"' \
    _ "${WS}/tools/verify/_cargo_env.sh" "${WS}"
)"
assert_eq "unhealthy sccache falls back cleanly" "<unset>" "${GOT_WRAPPER_BAD}"

# 4. compile.sh --changed-only scopes to affected -p <crate> on primary toolchain.
LOG_SCOPED="${TMP_ROOT}/cargo_scoped.log"
rm -f "${LOG_SCOPED}"
env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  STUB_CARGO_LOG="${LOG_SCOPED}" PATH="${STUB_BIN_OK}:${SYS_PATH}" \
  "${WS}/tools/verify/compile.sh" --changed-only --files "packages/alpha/src/lib.rs"
SCOPED_OUT="$(cat "${LOG_SCOPED}")"
assert_contains "scoped clippy targets -p impromptu_alpha" "-p impromptu_alpha --all-targets -- -D warnings" "${SCOPED_OUT}"
assert_contains "scoped clippy selects primary 1.101.0" "tc=1.101.0|" "${SCOPED_OUT}"
assert_contains "scoped clippy uses sccache wrapper" "wrapper=${STUB_BIN_OK}/sccache|" "${SCOPED_OUT}"
assert_not_contains "scoped clippy does not pass --workspace" "--workspace" "${SCOPED_OUT}"

# 5. Conservative --workspace fallback when Cargo.toml, Cargo.lock, core/, or packages/store/ change.
for shared_path in "Cargo.toml" "Cargo.lock" "core/src/lib.rs" "packages/store/src/lib.rs"; do
  LOG_FB="${TMP_ROOT}/cargo_fb.log"
  rm -f "${LOG_FB}"
  env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
    HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    STUB_CARGO_LOG="${LOG_FB}" PATH="${STUB_BIN_OK}:${SYS_PATH}" \
    "${WS}/tools/verify/compile.sh" --changed-only --files "packages/alpha/src/lib.rs,${shared_path}"
  FB_OUT="$(cat "${LOG_FB}")"
  assert_contains "conservative --workspace fallback for ${shared_path}" "--workspace --all-targets -- -D warnings" "${FB_OUT}"
done

# 6. Non-Rust docs-only change skips cargo clippy cleanly.
LOG_DOCS="${TMP_ROOT}/cargo_docs.log"
rm -f "${LOG_DOCS}"
env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  STUB_CARGO_LOG="${LOG_DOCS}" PATH="${STUB_BIN_OK}:${SYS_PATH}" \
  "${WS}/tools/verify/compile.sh" --changed-only --files "README.md"
if [[ -f "${LOG_DOCS}" ]]; then
  echo "  ✗ FAIL: docs-only --changed-only should not invoke cargo clippy" >&2
  exit 1
fi
echo "  ✓ PASS: docs-only --changed-only skips cargo clippy"
PASS_COUNT=$((PASS_COUNT + 1))

# 7. --full runs dual-toolchain (1.93.0 & 1.101.0) --workspace with separated target dirs.
LOG_FULL="${TMP_ROOT}/cargo_full.log"
rm -f "${LOG_FULL}"
env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  STUB_CARGO_LOG="${LOG_FULL}" PATH="${STUB_BIN_OK}:${SYS_PATH}" \
  "${WS}/tools/verify/compile.sh" --full
FULL_OUT="$(cat "${LOG_FULL}")"
assert_contains "--full runs 1.93.0" "tc=1.93.0|" "${FULL_OUT}"
assert_contains "--full runs 1.101.0" "tc=1.101.0|" "${FULL_OUT}"
assert_contains "--full pools 1.93 separately" "/pool-1.93-" "${FULL_OUT}"
assert_contains "--full pools 1.101 separately" "/pool-1.101-" "${FULL_OUT}"
assert_contains "--full uses --workspace" "--workspace --all-targets -- -D warnings" "${FULL_OUT}"

# 8. Failing jj diff fails closed to conservative --workspace fallback (never false-green skip).
WS_JJ="${TMP_ROOT}/ws_jj_fail"
mkdir -p "${WS_JJ}/.jj" "${WS_JJ}/tools/verify" "${TMP_ROOT}/bin_jj_fail"
cp "${WS}/Cargo.toml" "${WS_JJ}/Cargo.toml"
cp "${WS}/tools/verify/_cargo_env.sh" "${WS_JJ}/tools/verify/_cargo_env.sh"
cp "${WS}/tools/verify/compile.sh" "${WS_JJ}/tools/verify/compile.sh"
cp "${STUB_BIN_OK}/cargo" "${STUB_BIN_OK}/rustup" "${STUB_BIN_OK}/rustc" "${TMP_ROOT}/bin_jj_fail/"
cat > "${TMP_ROOT}/bin_jj_fail/jj" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
chmod +x "${TMP_ROOT}/bin_jj_fail/jj"
LOG_JJ_FAIL="${TMP_ROOT}/cargo_jj_fail.log"
rm -f "${LOG_JJ_FAIL}"
env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN -u IMP_CHANGED_FILES \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  STUB_CARGO_LOG="${LOG_JJ_FAIL}" PATH="${TMP_ROOT}/bin_jj_fail:${SYS_PATH}" \
  "${WS_JJ}/tools/verify/compile.sh" --changed-only
assert_contains "failing jj falls back to --workspace" "--workspace --all-targets -- -D warnings" "$(cat "${LOG_JJ_FAIL}")"

# 9. --full fails closed under REQUIRE_DUAL_CLIPPY=1 when rustup is missing; falls back to 1 pass otherwise.
NO_RUSTUP_BIN="${TMP_ROOT}/bin_norustup"
mkdir -p "${NO_RUSTUP_BIN}"
cp "${STUB_BIN_OK}/cargo" "${STUB_BIN_OK}/rustc" "${NO_RUSTUP_BIN}/"
LOG_REQ_DUAL="${TMP_ROOT}/req_dual.log"
rm -f "${LOG_REQ_DUAL}"
if env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN REQUIRE_DUAL_CLIPPY=1 \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  PATH="${NO_RUSTUP_BIN}:${SYS_PATH}" \
  "${WS}/tools/verify/compile.sh" --full >"${LOG_REQ_DUAL}" 2>&1; then
  echo "  ✗ FAIL: --full with REQUIRE_DUAL_CLIPPY=1 should fail when rustup missing" >&2
  exit 1
fi
assert_contains "--full with REQUIRE_DUAL_CLIPPY=1 reports missing toolchain" "not installed and REQUIRE_DUAL_CLIPPY=1" "$(cat "${LOG_REQ_DUAL}")"

LOG_NO_RUSTUP="${TMP_ROOT}/cargo_norustup.log"
rm -f "${LOG_NO_RUSTUP}"
env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
  HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
  STUB_CARGO_LOG="${LOG_NO_RUSTUP}" PATH="${NO_RUSTUP_BIN}:${SYS_PATH}" \
  "${WS}/tools/verify/compile.sh" --full
assert_eq "--full without rustup runs clippy once (not twice)" "1" "$(wc -l < "${LOG_NO_RUSTUP}" | tr -d ' ')"

# 10. Root toolchain/lint config edits fall back conservatively to --workspace.
for root_cfg in "rust-toolchain.toml" "clippy.toml" ".cargo/config.toml"; do
  LOG_RC="${TMP_ROOT}/cargo_rc.log"
  rm -f "${LOG_RC}"
  env -u RUSTC_WRAPPER -u CARGO_TARGET_DIR -u RUSTUP_TOOLCHAIN \
    HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
    STUB_CARGO_LOG="${LOG_RC}" PATH="${STUB_BIN_OK}:${SYS_PATH}" \
    "${WS}/tools/verify/compile.sh" --changed-only --files "packages/alpha/src/lib.rs,${root_cfg}"
  assert_contains "root config ${root_cfg} falls back to --workspace" "--workspace --all-targets -- -D warnings" "$(cat "${LOG_RC}")"
done

echo "=== All ${PASS_COUNT} compile/sccache tests PASSED ==="
