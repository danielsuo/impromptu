#!/usr/bin/env bash
# Hermetic tests for mobile/ios/scripts/select_xcode.sh and the Xcode 27+ /
# iOS 27+ SDK gate in mobile/ios/scripts/archive_testflight.sh.
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash. Never modifies the host
# Xcode selection, real GITHUB_ENV, or workspace files.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
SELECT_XCODE="${REPO_ROOT}/mobile/ios/scripts/select_xcode.sh"
ARCHIVE_SCRIPT="${REPO_ROOT}/mobile/ios/scripts/archive_testflight.sh"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-ios-toolchain-test.XXXXXX")"
# Resolve symlinks (e.g. macOS /var -> /private/var) to match physical paths.
WORK_DIR="$(cd -P -- "${WORK_DIR}" && pwd)"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

# Isolate from any ambient CI or host developer environment.
unset DEVELOPER_DIR GITHUB_ENV GITHUB_OUTPUT
unset DEVELOPMENT_TEAM ASC_API_KEY_ID ASC_API_ISSUER_ID
unset ASC_API_KEY_PATH ASC_API_KEY_P8 ASC_API_KEY_P8_BASE64
unset IMP_BUNDLE_IDENTIFIER MARKETING_VERSION CURRENT_PROJECT_VERSION OUTPUT_DIR

PASS_COUNT=0
FAIL_COUNT=0

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf '  [PASS] %s\n' "$1"
}

fail() {
  FAIL_COUNT=$((FAIL_COUNT + 1))
  printf '  [FAIL] %s: %s\n' "$1" "$2" >&2
}

assert_eq() {
  local label="$1" expected="$2" actual="$3"
  if [[ "${actual}" == "${expected}" ]]; then
    pass "${label}"
  else
    fail "${label}" "expected '${expected}', got '${actual}'"
  fi
}

assert_contains() {
  local label="$1" needle="$2" haystack="$3"
  case "${haystack}" in
    *"${needle}"*) pass "${label}" ;;
    *) fail "${label}" "missing '${needle}' in output: ${haystack}" ;;
  esac
}

assert_not_contains() {
  local label="$1" needle="$2" haystack="$3"
  case "${haystack}" in
    *"${needle}"*) fail "${label}" "unexpected '${needle}' in output: ${haystack}" ;;
    *) pass "${label}" ;;
  esac
}

# Build a minimal PATH without /usr/bin/xcodebuild so missing-xcodebuild and
# --dry-run tests stay hermetic on both Linux and macOS.
NO_XCODE_BIN="${WORK_DIR}/no_xcode_bin"
mkdir -p "${NO_XCODE_BIN}"
for tool in bash python3 grep sed head tail tr cut sort mktemp mkdir rm cp chmod cat dirname basename env id ls readlink; do
  tool_path="$(command -v "${tool}" 2>/dev/null || true)"
  if [[ -n "${tool_path}" ]]; then
    ln -sf "${tool_path}" "${NO_XCODE_BIN}/${tool}"
  fi
done

# Synthetic PEM-shaped fixture (not a real key; contains no private-key header).
FIXTURE_KEY="${WORK_DIR}/fixture.p8"
printf -- '-----BEGIN %s-----\nZml4dHVyZQ==\n-----END %s-----\n' 'TEST FIXTURE' 'TEST FIXTURE' > "${FIXTURE_KEY}"
chmod 0600 "${FIXTURE_KEY}"

# Create a stub bin directory whose xcodebuild reads either per-bundle metadata
# files (under $DEVELOPER_DIR) or STUB_* environment variables.
STUB_BIN="${WORK_DIR}/stub_bin"
mkdir -p "${STUB_BIN}"

cat > "${STUB_BIN}/xcodebuild" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcodebuild %s\n' "$*" >> "${STUB_LOG}"
fi

read_meta() {
  local key="$1" fallback="$2"
  if [[ -n "${DEVELOPER_DIR:-}" && -f "${DEVELOPER_DIR}/.stub_${key}" ]]; then
    cat "${DEVELOPER_DIR}/.stub_${key}"
  else
    printf '%s' "${fallback}"
  fi
}

if [[ "$*" == "-version" ]]; then
  rc="$(read_meta xcode_rc "${STUB_XCODE_RC:-0}")"
  err="$(read_meta xcode_err "${STUB_XCODE_ERR:-}")"
  out="$(read_meta xcode_ver "${STUB_XCODE_VER:-}")"
  if [[ -n "${err}" ]]; then
    printf '%s\n' "${err}" >&2
  fi
  if [[ -n "${out}" ]]; then
    printf '%s\n' "${out}"
  fi
  exit "${rc}"
fi

if [[ "$*" == "-sdk iphoneos -version SDKVersion" ]]; then
  rc="$(read_meta sdk_rc "${STUB_SDK_RC:-0}")"
  err="$(read_meta sdk_err "${STUB_SDK_ERR:-}")"
  out="$(read_meta sdk_ver "${STUB_SDK_VER:-}")"
  if [[ -n "${err}" ]]; then
    printf '%s\n' "${err}" >&2
  fi
  if [[ -n "${out}" ]]; then
    printf '%s\n' "${out}"
  fi
  exit "${rc}"
fi

if [[ "${1:-}" == "archive" || "${1:-}" == "-exportArchive" ]]; then
  exit 0
fi

printf 'unexpected xcodebuild invocation: %s\n' "$*" >&2
exit 99
EOF

cat > "${STUB_BIN}/xcode-select" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "-p" ]]; then
  # Mirror macOS xcode-select -p, which honors DEVELOPER_DIR when set.
  if [[ -n "${DEVELOPER_DIR:-}" ]]; then
    printf '%s\n' "${DEVELOPER_DIR}"
  elif [[ -n "${STUB_CURRENT_DEV_DIR:-}" ]]; then
    printf '%s\n' "${STUB_CURRENT_DEV_DIR}"
  fi
  exit 0
fi
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'xcode-select %s\n' "$*" >> "${STUB_LOG}"
fi
exit 0
EOF

cat > "${STUB_BIN}/sudo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -n "${STUB_LOG:-}" ]]; then
  printf 'sudo %s\n' "$*" >> "${STUB_LOG}"
fi
exit 0
EOF

chmod +x "${STUB_BIN}/xcodebuild" "${STUB_BIN}/xcode-select" "${STUB_BIN}/sudo"
STUB_PATH="${STUB_BIN}:${NO_XCODE_BIN}"

make_xcode_app() {
  local apps_dir="$1" name="$2" xcode_ver="$3" sdk_ver="$4" license_type="${5:-}"
  local dev_dir="${apps_dir}/${name}/Contents/Developer"
  mkdir -p "${dev_dir}"
  printf '%s\n' "${xcode_ver}" > "${dev_dir}/.stub_xcode_ver"
  printf '%s\n' "${sdk_ver}" > "${dev_dir}/.stub_sdk_ver"
  if [[ -n "${license_type}" ]]; then
    mkdir -p "${apps_dir}/${name}/Contents/Resources"
    cat > "${apps_dir}/${name}/Contents/Resources/LicenseInfo.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>licenseType</key>
  <string>${license_type}</string>
</dict>
</plist>
PLIST
  fi
}

run_archive() {
  local path_val="$1" out_dir="$2"
  shift 2
  env \
    PATH="${path_val}" \
    TMPDIR="${WORK_DIR}" \
    DEVELOPMENT_TEAM="ABCDE12345" \
    ASC_API_KEY_ID="KEYID12345" \
    ASC_API_ISSUER_ID="00000000-0000-4000-8000-000000000000" \
    ASC_API_KEY_PATH="${FIXTURE_KEY}" \
    bash "${ARCHIVE_SCRIPT}" --skip-web-sync --output-dir "${out_dir}" ${1+"$@"} 2>&1
}

echo "=== [ios_toolchain_test] archive_testflight.sh ==="

# 1. --dry-run passes without xcodebuild in PATH (upload and --export-only).
rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_dry_upload" --dry-run)" || rc=$?
assert_eq "archive --dry-run without xcodebuild exits 0" "0" "${rc}"
assert_contains "archive --dry-run prints upload destination" "destination=upload" "${out}"

rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_dry_export" --dry-run --export-only)" || rc=$?
assert_eq "archive --dry-run --export-only exits 0" "0" "${rc}"
assert_contains "archive --dry-run prints export destination" "destination=export" "${out}"

# 2. Missing xcodebuild fails closed mentioning Xcode 27+ and iOS 27+ SDK.
rc=0
out="$(run_archive "${NO_XCODE_BIN}" "${WORK_DIR}/out_missing")" || rc=$?
assert_eq "archive missing xcodebuild exits 1" "1" "${rc}"
assert_contains "archive missing xcodebuild mentions Xcode 27" "Xcode 27" "${out}"
assert_contains "archive missing xcodebuild mentions iOS 27" "iOS 27" "${out}"

# 3. Negative: Xcode 26.6 / iOS 26.5 SDK rejected before archive or mkdir.
log="${WORK_DIR}/log_26_6"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_26_6")" || rc=$?
assert_eq "archive rejects Xcode 26.6 / SDK 26.5" "1" "${rc}"
assert_contains "archive 26.6 mentions App Store Connect" "App Store Connect" "${out}"
assert_contains "archive 26.6 mentions iOS 27 SDK" "iOS 27 SDK" "${out}"
assert_contains "archive 26.6 mentions ITMS-90725" "ITMS-90725" "${out}"
assert_contains "archive 26.6 prints Xcode 26.6" "Xcode 26.6" "${out}"
assert_contains "archive 26.6 prints SDK 26.5" "26.5" "${out}"
assert_not_contains "archive 26.6 never invokes archive" "xcodebuild archive" "$(cat "${log}")"
if [[ ! -e "${WORK_DIR}/out_26_6" ]]; then
  pass "archive 26.6 does not create output dir"
else
  fail "archive 26.6 does not create output dir" "${WORK_DIR}/out_26_6 exists"
fi

# 4. Negative: Xcode 27.0 with stale iOS 26.5 SDK rejected fail-closed.
log="${WORK_DIR}/log_27_sdk26"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.0\nBuild version 27A266a' STUB_SDK_VER="26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_27_sdk26")" || rc=$?
assert_eq "archive rejects Xcode 27.0 / SDK 26.5" "1" "${rc}"
assert_contains "archive 27/26.5 prints Xcode 27.0" "Xcode 27.0" "${out}"
assert_contains "archive 27/26.5 prints SDK 26.5" "26.5" "${out}"
assert_not_contains "archive 27/26.5 never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 5. Negative: Xcode 26.6 with iOS 27.0 SDK rejected fail-closed.
log="${WORK_DIR}/log_26_sdk27"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="27.0" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_26_sdk27")" || rc=$?
assert_eq "archive rejects Xcode 26.6 / SDK 27.0" "1" "${rc}"
assert_not_contains "archive 26/27.0 never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 6. Negative: unparseable/failing xcodebuild -version or SDKVersion rejected fail-closed.
log="${WORK_DIR}/log_clt"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_RC="1" STUB_XCODE_VER="" \
  STUB_XCODE_ERR="xcode-select: error: tool 'xcodebuild' requires Xcode" \
  STUB_SDK_RC="1" STUB_SDK_VER="" STUB_SDK_ERR="SDK not found" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_clt")" || rc=$?
assert_eq "archive rejects failing xcodebuild -version" "1" "${rc}"
assert_contains "archive CLT surfaces stderr diagnostic" "requires Xcode" "${out}"
assert_not_contains "archive CLT never invokes archive" "xcodebuild archive" "$(cat "${log}")"

log="${WORK_DIR}/log_bad_sdk"
: > "${log}"
rc=0
out="$(STUB_LOG="${log}" STUB_XCODE_VER=$'Xcode 27.2\nBuild version 27B52' STUB_SDK_VER="iphoneos26.5" \
  run_archive "${STUB_PATH}" "${WORK_DIR}/out_bad_sdk")" || rc=$?
assert_eq "archive rejects unparseable SDKVersion" "1" "${rc}"
assert_not_contains "archive bad SDK never invokes archive" "xcodebuild archive" "$(cat "${log}")"

# 7. Positive: Xcode 27.0 / 27.0, 27.2 / 27.2 (with harmless stderr warning), and 28.0 / 28.0.
for case_spec in "27.0:27A266a:27.0" "27.2:27B52:27.2" "28.0:28A100:28.0"; do
  xc_v="${case_spec%%:*}"
  rest="${case_spec#*:}"
  xc_b="${rest%%:*}"
  sdk_v="${rest#*:}"
  log="${WORK_DIR}/log_ok_${xc_v}"
  : > "${log}"
  rc=0
  out="$(STUB_LOG="${log}" \
    STUB_XCODE_VER="Xcode ${xc_v}"$'\n'"Build version ${xc_b}" \
    STUB_XCODE_ERR="note: benign stderr line" \
    STUB_SDK_VER="${sdk_v}" \
    IMP_BUNDLE_IDENTIFIER="org.example.fork" \
    MARKETING_VERSION="0.0.2" \
    CURRENT_PROJECT_VERSION="11" \
    run_archive "${STUB_PATH}" "${WORK_DIR}/out_ok_${xc_v}" --export-only)" || rc=$?
  assert_eq "archive accepts Xcode ${xc_v} / SDK ${sdk_v}" "0" "${rc}"
  log_txt="$(cat "${log}")"
  assert_contains "archive ${xc_v} invokes archive" "xcodebuild archive" "${log_txt}"
  assert_contains "archive ${xc_v} preserves bundle override" "IMP_BUNDLE_IDENTIFIER=org.example.fork" "${log_txt}"
  assert_contains "archive ${xc_v} invokes exportArchive" "xcodebuild -exportArchive" "${log_txt}"
done

echo "=== [ios_toolchain_test] select_xcode.sh ==="

if [[ ! -f "${SELECT_XCODE}" ]]; then
  fail "select_xcode.sh exists" "missing ${SELECT_XCODE}"
else
  # 8. Exact GitHub Actions xcode-27-arm64 layout (27.3 & 27.3.0 symlink to RC!).
  apps="${WORK_DIR}/apps_gha"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.app" $'Xcode 27.0\nBuild version 27A266a' "27.0" "GM"
  make_xcode_app "${apps}" "Xcode_27.1.app" $'Xcode 27.1\nBuild version 27A9275' "27.1" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.3_Release_Candidate.app" $'Xcode 27.3\nBuild version 27C47' "27.3" "GM"
  ln -s "${apps}/Xcode_27.app" "${apps}/Xcode_27.0.app"
  ln -s "${apps}/Xcode_27.app" "${apps}/Xcode_27.0.0.app"
  ln -s "${apps}/Xcode_27.1.app" "${apps}/Xcode_27.1.0.app"
  ln -s "${apps}/Xcode_27.1.app" "${apps}/Xcode.app"
  ln -s "${apps}/Xcode_27.2.app" "${apps}/Xcode_27.2.0.app"
  ln -s "${apps}/Xcode_27.3_Release_Candidate.app" "${apps}/Xcode_27.3.app"
  ln -s "${apps}/Xcode_27.3_Release_Candidate.app" "${apps}/Xcode_27.3.0.app"
  # Also include a dangling symlink and an incomplete bundle without Contents/Developer.
  ln -s "${apps}/Xcode_27.9_missing.app" "${apps}/Xcode_27.9.app"
  mkdir -p "${apps}/Xcode_27.8.app"

  gh_env="${WORK_DIR}/gh_env_gha"
  log="${WORK_DIR}/log_gha"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_CURRENT_DEV_DIR="${apps}/Xcode_27.1.app/Contents/Developer" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode GHA layout exits 0" "0" "${rc}"
  assert_eq "select_xcode skips symlinked 27.3 RC and picks 27.2" \
    "DEVELOPER_DIR=${apps}/Xcode_27.2.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode switches xcode-select to 27.2" \
    "xcode-select -s ${apps}/Xcode_27.2.app/Contents/Developer" "$(cat "${log}")"
  assert_contains "select_xcode prints verified SDK 27.2" "27.2" "${out}"

  # 9. Version sorting: 27.10 > 27.2.1 > 27.2, and symlinked beta + beta-licensed bundle skipped.
  apps="${WORK_DIR}/apps_sort"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.2.1.app" $'Xcode 27.2.1\nBuild version 27B60' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.10.app" $'Xcode 27.10\nBuild version 27J10' "27.10" "GM"
  make_xcode_app "${apps}" "Xcode_27.11_beta_2.app" $'Xcode 27.11\nBuild version 27K1a' "27.11" "Beta"
  ln -s "${apps}/Xcode_27.11_beta_2.app" "${apps}/Xcode_27.11.app"
  make_xcode_app "${apps}" "Xcode_27.12.app" $'Xcode 27.12\nBuild version 27L1a' "27.12" "Beta"

  gh_env="${WORK_DIR}/gh_env_sort"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode sort layout exits 0" "0" "${rc}"
  assert_eq "select_xcode picks 27.10 over 27.2.1, symlinked beta, and Beta license" \
    "DEVELOPER_DIR=${apps}/Xcode_27.10.app/Contents/Developer" "$(cat "${gh_env}")"

  # 10. Future major Xcode 28.0 is selected over 27.2; idempotent xcode-select skips sudo.
  make_xcode_app "${apps}" "Xcode_28.0.app" $'Xcode 28.0\nBuild version 28A100' "28.0" "GM"
  gh_env="${WORK_DIR}/gh_env_28"
  log="${WORK_DIR}/log_28"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_CURRENT_DEV_DIR="${apps}/Xcode_28.0.app/Contents/Developer" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode picks 28.0 exits 0" "0" "${rc}"
  assert_eq "select_xcode picks 28.0 over 27.10" \
    "DEVELOPER_DIR=${apps}/Xcode_28.0.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode skips sudo when already selected" "sudo " "$(cat "${log}")"

  # 11. Prerelease fallback when no stable 27+ exists: prefers RC over beta, newer RC over older.
  apps="${WORK_DIR}/apps_pre"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  make_xcode_app "${apps}" "Xcode_27.0_beta_2.app" $'Xcode 27.0\nBuild version 27A1b' "27.0" "Beta"
  make_xcode_app "${apps}" "Xcode_27.1_beta.app" $'Xcode 27.1\nBuild version 27B1a' "27.1" "Beta"
  make_xcode_app "${apps}" "Xcode_27.0_Release_Candidate.app" $'Xcode 27.0\nBuild version 27A10' "27.0" "GM"
  make_xcode_app "${apps}" "Xcode_27.0_Release_Candidate_2.app" $'Xcode 27.0\nBuild version 27A11' "27.0" "GM"

  gh_env="${WORK_DIR}/gh_env_pre"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode prerelease fallback exits 0" "0" "${rc}"
  assert_eq "select_xcode prefers RC 2 over RC 1 and beta" \
    "DEVELOPER_DIR=${apps}/Xcode_27.0_Release_Candidate_2.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode warns on prerelease fallback" "warning:" "${out}"

  # 12. Unversioned local /Applications/Xcode.app (27.2) beats Xcode_27.3_beta.app.
  apps="${WORK_DIR}/apps_local"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode.app" $'Xcode 27.2\nBuild version 27B52' "27.2" "GM"
  make_xcode_app "${apps}" "Xcode_27.3_beta.app" $'Xcode 27.3\nBuild version 27C1a' "27.3" "Beta"
  gh_env="${WORK_DIR}/gh_env_local"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode local Xcode.app exits 0" "0" "${rc}"
  assert_eq "select_xcode prefers stable Xcode.app over beta" \
    "DEVELOPER_DIR=${apps}/Xcode.app/Contents/Developer" "$(cat "${gh_env}")"

  # 13. macOS 26-only layout fails fast, prints active Xcode + SDK, leaves GITHUB_ENV empty.
  apps="${WORK_DIR}/apps_26"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_26.6.app" $'Xcode 26.6\nBuild version 17F113' "26.5" "GM"
  ln -s "${apps}/Xcode_26.6.app" "${apps}/Xcode.app"
  gh_env="${WORK_DIR}/gh_env_26"
  log="${WORK_DIR}/log_26"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    STUB_XCODE_VER=$'Xcode 26.6\nBuild version 17F113' STUB_SDK_VER="26.5" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode rejects 26-only runner" "1" "${rc}"
  assert_contains "select_xcode 26-only prints Xcode 26.6" "Xcode 26.6" "${out}"
  assert_contains "select_xcode 26-only prints SDK 26.5" "26.5" "${out}"
  assert_contains "select_xcode 26-only lists installed bundle" "Xcode_26.6.app" "${out}"
  assert_eq "select_xcode 26-only leaves GITHUB_ENV empty" "" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode 26-only never calls xcode-select -s" "xcode-select -s" "$(cat "${log}")"

  # 14. Candidate named Xcode_27.0.app with iOS 26.5 SDK fails before xcode-select / GITHUB_ENV.
  apps="${WORK_DIR}/apps_stale_sdk"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.0.app" $'Xcode 27.0\nBuild version 27A1' "26.5" "GM"
  gh_env="${WORK_DIR}/gh_env_stale"
  log="${WORK_DIR}/log_stale"
  : > "${gh_env}"
  : > "${log}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" STUB_LOG="${log}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --xcode-select --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode rejects Xcode 27.0 with SDK 26.5" "1" "${rc}"
  assert_contains "select_xcode stale SDK prints Xcode 27.0" "Xcode 27.0" "${out}"
  assert_contains "select_xcode stale SDK prints SDK 26.5" "26.5" "${out}"
  assert_eq "select_xcode stale SDK leaves GITHUB_ENV empty" "" "$(cat "${gh_env}")"
  assert_not_contains "select_xcode stale SDK never calls xcode-select -s" "xcode-select -s" "$(cat "${log}")"

  # 15. Beta-only fallback sorts beta_10 above beta_2; conflicting flags fail with exit 2.
  apps="${WORK_DIR}/apps_beta"
  mkdir -p "${apps}"
  make_xcode_app "${apps}" "Xcode_27.0_beta_2.app" $'Xcode 27.0\nBuild version 27A1b' "27.0" "Beta"
  make_xcode_app "${apps}" "Xcode_27.0_beta_10.app" $'Xcode 27.0\nBuild version 27A9b' "27.0" "Beta"
  gh_env="${WORK_DIR}/gh_env_beta"
  : > "${gh_env}"
  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --apps-dir "${apps}" --github-env "${gh_env}" 2>&1)" || rc=$?
  assert_eq "select_xcode beta-only fallback exits 0" "0" "${rc}"
  assert_eq "select_xcode sorts beta_10 above beta_2" \
    "DEVELOPER_DIR=${apps}/Xcode_27.0_beta_10.app/Contents/Developer" "$(cat "${gh_env}")"
  assert_contains "select_xcode warns on beta fallback" "warning:" "${out}"

  rc=0
  out="$(env PATH="${STUB_PATH}" TMPDIR="${WORK_DIR}" \
    bash "${SELECT_XCODE}" --check-only --xcode-select 2>&1)" || rc=$?
  assert_eq "select_xcode rejects --check-only with --xcode-select" "2" "${rc}"
fi

# 16. Ensure archive_testflight.sh and select_xcode.sh left no stray temp directories behind.
stray="$(ls -d "${WORK_DIR}"/impromptu-asc.* "${WORK_DIR}"/impromptu-xcode.* 2>/dev/null || true)"
assert_eq "scripts leave no stray temp directories" "" "${stray}"

echo "=== [ios_toolchain_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if (( FAIL_COUNT > 0 )); then
  exit 1
fi
