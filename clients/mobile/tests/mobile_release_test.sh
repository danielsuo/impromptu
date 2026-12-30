#!/usr/bin/env bash
# Hermetic tests for clients/mobile/scripts/release_meta.py,
# clients/mobile/scripts/build_android.sh, and .github/workflows/{ios,android}.yml.
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash. Never modifies the
# workspace, host git config, or real GITHUB_OUTPUT / GITHUB_STEP_SUMMARY.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../../.." && pwd)"
RELEASE_META="${REPO_ROOT}/clients/mobile/scripts/release_meta.py"
BUILD_ANDROID="${REPO_ROOT}/clients/mobile/scripts/build_android.sh"
PYTHON_BIN="${PYTHON3_BIN:-python3}"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE}/imp-mobile-release-test.XXXXXX")"
WORK_DIR="$(cd -P -- "${WORK_DIR}" && pwd)"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

unset GITHUB_OUTPUT GITHUB_STEP_SUMMARY GITHUB_ENV GH_TOKEN
unset VERSION_NAME VERSION_CODE IMP_ANDROID_APPLICATION_ID OUTPUT_DIR
unset ANDROID_KEYSTORE_PATH ANDROID_KEYSTORE_BASE64 ANDROID_KEYSTORE_PASSWORD
unset ANDROID_KEY_ALIAS ANDROID_KEY_PASSWORD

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

json_get() {
  local payload="$1" expr="$2"
  "${PYTHON_BIN}" - "${payload}" "${expr}" <<'PY'
import json, sys
d = json.loads(sys.argv[1])
val = d[sys.argv[2]]
if isinstance(val, bool):
    print("true" if val else "false")
elif isinstance(val, list):
    print(",".join(str(x) for x in val))
elif val is None:
    print("")
else:
    print(val)
PY
}

init_git_repo() {
  local dir="$1"
  mkdir -p "${dir}"
  git -C "${dir}" init -q
  git -C "${dir}" symbolic-ref HEAD refs/heads/main
  git -C "${dir}" config user.name "Test User"
  git -C "${dir}" config user.email "test@example.com"
}

write_cargo() {
  local dir="$1" ver="$2"
  cat > "${dir}/Cargo.toml" <<EOF
[workspace]
resolver = "2"
members = ["core"]

[workspace.package]
version = "${ver}"
edition = "2021"

[workspace.dependencies]
serde = { version = "1" }
EOF
}

write_ios_cfg() {
  local dir="$1" ver="$2" extra="${3:-}"
  mkdir -p "${dir}/clients/mobile/ios/Config"
  cat > "${dir}/clients/mobile/ios/Config/Signing.xcconfig" <<EOF
IMP_BUNDLE_IDENTIFIER = is.suo.impromptu
MARKETING_VERSION = ${ver}
CURRENT_PROJECT_VERSION = 1
${extra}
EOF
}

write_gradle_props() {
  local dir="$1" ver="$2" extra="${3:-}"
  mkdir -p "${dir}/clients/mobile/android"
  cat > "${dir}/clients/mobile/android/gradle.properties" <<EOF
# Android release properties
VERSION_NAME=${ver}
org.gradle.jvmargs=-Xmx2g
${extra}
EOF
}

echo "=== [mobile_release_test] release_meta.py ==="

# 1. Live repo lockstep check.
live_ver="$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${REPO_ROOT}")"
assert_eq "live repo cargo == ios version" "${live_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${REPO_ROOT}" --source ios)"
assert_eq "live repo cargo == android version" "${live_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${REPO_ROOT}" --source android)"

# 2. Monotonic next-version rules and invalid semver rejection.
for spec in \
  "0.0.1||0.0.1" \
  "0.0.1|0.0.4|0.0.5" \
  "0.1.0|0.0.5|0.1.0" \
  "0.1.0|0.1.0|0.1.1" \
  "0.1.2|0.1.2|0.1.3" \
  "0.1.5|0.1.2|0.1.5" \
  "1.0.0|0.9.9|1.0.0" \
  "0.0.9|0.1.0|0.1.1"; do
  IFS='|' read -r src base want <<<"${spec}"
  got="$("${PYTHON_BIN}" "${RELEASE_META}" next-version --source "${src}" --base "${base}")"
  assert_eq "next-version src=${src} base=${base:-none}" "${want}" "${got}"
done

for bad in "01.0.0" "0.1" "0.1.0-rc.1" "v0.1.0" "0.1.0 " ""; do
  rc=0
  "${PYTHON_BIN}" "${RELEASE_META}" next-version --source "${bad}" >/dev/null 2>&1 || rc=$?
  assert_eq "next-version rejects '${bad}'" "1" "${rc}"
done

# 3. check-sync and read-version drift/duplicate/CRLF handling.
SYNC_DIR="${WORK_DIR}/sync_repo"
mkdir -p "${SYNC_DIR}"
write_cargo "${SYNC_DIR}" "0.2.3"
write_ios_cfg "${SYNC_DIR}" "0.2.3"
write_gradle_props "${SYNC_DIR}" "0.2.3"
assert_eq "check-sync matches all three files" "0.2.3" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${SYNC_DIR}")"

write_ios_cfg "${SYNC_DIR}" "0.2.4"
rc=0
out="$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${SYNC_DIR}" 2>&1)" || rc=$?
assert_eq "check-sync rejects iOS drift" "1" "${rc}"
assert_contains "check-sync names MARKETING_VERSION" "MARKETING_VERSION" "${out}"

write_ios_cfg "${SYNC_DIR}" "0.2.3"
write_gradle_props "${SYNC_DIR}" "0.2.0"
rc=0
out="$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${SYNC_DIR}" --source android 2>&1)" || rc=$?
assert_eq "read-version android rejects drift" "1" "${rc}"
assert_contains "read-version android names VERSION_NAME" "VERSION_NAME" "${out}"

printf 'VERSION_NAME=0.2.3\nVERSION_NAME=0.2.3\n' > "${SYNC_DIR}/clients/mobile/android/gradle.properties"
rc=0
"${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${SYNC_DIR}" >/dev/null 2>&1 || rc=$?
assert_eq "check-sync rejects duplicate VERSION_NAME" "1" "${rc}"

# 4. stamp-export: bootstrap, bump, CRLF preservation, zero-diff restore, higher-source preserve, mode change.
STAMP_DIR="${WORK_DIR}/stamp_repo"
init_git_repo "${STAMP_DIR}"
mkdir -p "${STAMP_DIR}/imp/src"
write_cargo "${STAMP_DIR}" "0.0.1"
write_ios_cfg "${STAMP_DIR}" "0.0.1"
mkdir -p "${STAMP_DIR}/clients/mobile/android"
printf 'VERSION_NAME=0.0.1\r\norg.gradle.parallel=true\r\n' > "${STAMP_DIR}/clients/mobile/android/gradle.properties"
printf 'pub fn a() {}\n' > "${STAMP_DIR}/imp/src/lib.rs"

res="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base-ref HEAD)"
assert_eq "bootstrap action" "bootstrap" "$(json_get "${res}" action)"
assert_eq "bootstrap version" "0.0.1" "$(json_get "${res}" version)"
assert_eq "bootstrap mobile_targets" "android,ios" "$(json_get "${res}" mobile_targets)"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "c1"
c1="$(git -C "${STAMP_DIR}" rev-parse HEAD)"

# Non-mobile edit bumps to 0.0.2, syncs all 3 files, preserves CRLF, reports empty mobile_targets.
printf 'pub fn b() {}\n' > "${STAMP_DIR}/imp/src/lib.rs"
res="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base-ref HEAD)"
assert_eq "non-mobile bump action" "bump" "$(json_get "${res}" action)"
assert_eq "non-mobile bump version" "0.0.2" "$(json_get "${res}" version)"
assert_eq "non-mobile bump mobile_targets empty" "" "$(json_get "${res}" mobile_targets)"
assert_eq "CRLF preserved in gradle.properties" "ok" \
  "$("${PYTHON_BIN}" -c 'import pathlib,sys; b=pathlib.Path(sys.argv[1]).read_bytes(); print("ok" if b==b"VERSION_NAME=0.0.2\r\norg.gradle.parallel=true\r\n" else repr(b))' "${STAMP_DIR}/clients/mobile/android/gradle.properties")"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "c2"
c2="$(git -C "${STAMP_DIR}" rev-parse HEAD)"

# Re-exporting unbumped 0.0.1 with no substantive diff restores 0.0.2 as strict noop.
write_cargo "${STAMP_DIR}" "0.0.1"
write_ios_cfg "${STAMP_DIR}" "0.0.1"
printf 'VERSION_NAME=0.0.1\r\norg.gradle.parallel=true\r\n' > "${STAMP_DIR}/clients/mobile/android/gradle.properties"
res="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base-ref HEAD)"
assert_eq "zero-diff action" "noop" "$(json_get "${res}" action)"
assert_eq "zero-diff version" "0.0.2" "$(json_get "${res}" version)"
assert_eq "zero-diff tree clean vs HEAD" "" "$(git -C "${STAMP_DIR}" status --porcelain)"

# Explicit higher source version (0.1.0) with only version fields edited preserves 0.1.0.
write_cargo "${STAMP_DIR}" "0.1.0"
write_ios_cfg "${STAMP_DIR}" "0.1.0"
printf 'VERSION_NAME=0.1.0\r\norg.gradle.parallel=true\r\n' > "${STAMP_DIR}/clients/mobile/android/gradle.properties"
res="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base-ref HEAD)"
assert_eq "higher source action" "preserve" "$(json_get "${res}" action)"
assert_eq "higher source version" "0.1.0" "$(json_get "${res}" version)"
assert_eq "higher source mobile_targets empty" "" "$(json_get "${res}" mobile_targets)"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "c3"
c3="$(git -C "${STAMP_DIR}" rev-parse HEAD)"

# File mode change on Signing.xcconfig is substantive.
chmod +x "${STAMP_DIR}/clients/mobile/ios/Config/Signing.xcconfig"
res="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base-ref HEAD)"
assert_eq "mode change bumps" "0.1.1" "$(json_get "${res}" version)"
assert_eq "mode change targets ios" "ios" "$(json_get "${res}" mobile_targets)"
git -C "${STAMP_DIR}" reset -q --hard HEAD

# 5. detect-changes: lockstep ignore, non-lockstep, paths, multi-commit, zero-SHA, force-push fetch & fallback.
gh_out="${WORK_DIR}/detect.out"
: > "${gh_out}"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c1}" --after "${c2}" --github-output "${gh_out}")"
assert_eq "detect ignores lockstep version bump on core change (ios)" "false" "$(json_get "${det}" ios_touched)"
assert_eq "detect ignores lockstep version bump on core change (android)" "false" "$(json_get "${det}" android_touched)"
assert_eq "detect mode range" "range" "$(json_get "${det}" mode)"
assert_contains "detect github_output ios_touched=false" "ios_touched=false" "$(cat "${gh_out}")"
assert_contains "detect github_output has_gradlew=false" "has_gradlew=false" "$(cat "${gh_out}")"

det_same="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c3}" --after "${c3}")"
assert_eq "detect before==after empty" "empty" "$(json_get "${det_same}" mode)"
assert_eq "detect before==after targets" "" "$(json_get "${det_same}" mobile_targets)"

# Non-lockstep Signing.xcconfig version edit counts as substantive iOS change.
write_ios_cfg "${STAMP_DIR}" "0.9.9"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "c_drift"
c_drift="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c3}" --after "${c_drift}")"
assert_eq "detect non-lockstep Signing.xcconfig edit" "ios" "$(json_get "${det}" mobile_targets)"
git -C "${STAMP_DIR}" reset -q --hard "${c3}"

# Substantive Signing.xcconfig edit (alongside lockstep version) counts as iOS.
write_ios_cfg "${STAMP_DIR}" "0.1.0" "IPHONEOS_DEPLOYMENT_TARGET = 18.0"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "c_xc"
c_xc="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c3}" --after "${c_xc}")"
assert_eq "detect substantive Signing.xcconfig edit" "ios" "$(json_get "${det}" mobile_targets)"
git -C "${STAMP_DIR}" reset -q --hard "${c3}"

# Path matrix: rel | ui_bundle_touched | ios_delivery | mobile_targets.
prev="${c3}"
for case_spec in \
  "imp/src/lib.rs|false|none|" \
  "packages/agents/src/lib.rs|false|none|" \
  "packages/agents/ui/index.ts|true|ui-only|" \
  "downstream/scripts/tool.sh|false|none|" \
  "docs/guide.md|false|none|" \
  "core/src/rpc.rs|true|native-ios|ios" \
  "core/Cargo.toml|true|native-ios|ios" \
  "core/src/bin/tool.rs|false|none|" \
  "core/BUILD|false|none|" \
  "core/tests/pkg_test.rs|false|none|" \
  "packages/insights/src/lib.rs|true|native-ios|ios" \
  "packages/insights/Cargo.toml|true|native-ios|ios" \
  "packages/insights/package.toml|false|none|" \
  "packages/insights/agent/insights/plugin.toml|false|none|" \
  "packages/insights/src/bin/insights.rs|false|none|" \
  "packages/insights/BUILD|false|none|" \
  "packages/insights/ui/index.ts|true|ui-only|" \
  "packages/insights/assets/icon.svg|true|ui-only|" \
  "packages/feed/src/lib.rs|false|none|" \
  "packages/store/src/lib.rs|true|native-ios|ios" \
  "packages/store/Cargo.toml|true|native-ios|ios" \
  "packages/store/plugin.toml|true|native-ios|ios" \
  "packages/store/src/bin/impromptu_store.rs|false|none|" \
  "packages/store/package.toml|false|none|" \
  "packages/store/BUILD|false|none|" \
  "packages/store/ui/dist/index.js|true|ui-only|" \
  "store/src/lib.rs|false|none|" \
  "packages/workbench/ui/topbar.ts|true|ui-only|" \
  "packages/workbench/plugin.toml|true|ui-only|" \
  "packages/workbench/ui/topbar.test.ts|false|none|" \
  "clients/web/src/server.rs|true|native-ios|ios" \
  "clients/web/src/bin/imp_ui.rs|false|none|" \
  "clients/web/src/device_auth_test.rs|false|none|" \
  "clients/web/Cargo.toml|true|native-ios|ios" \
  "clients/web/BUILD|false|none|" \
  "clients/web/SPEC.md|false|none|" \
  "clients/web/embedded_assets/src/lib.rs|true|native-ios|ios" \
  "clients/web/embedded_assets/src/plugins/mod.rs|true|native-ios|ios" \
  "clients/web/embedded_assets/Cargo.toml|true|native-ios|ios" \
  "clients/web/embedded_assets/src/plugins/swarm.rs|true|ui-only|" \
  "clients/web/shell/main.ts|true|ui-only|" \
  "clients/web/tools/build_ui.mjs|true|ui-only|" \
  "clients/web/index.html|true|ui-only|" \
  "clients/web/theme.css|true|ui-only|" \
  "clients/web/tests/invariants.test.ts|false|none|" \
  "clients/mobile/README.md|false|none|" \
  "clients/mobile/ios/README.md|false|none|" \
  "clients/mobile/rust/BUILD|false|none|" \
  "clients/mobile/push-relay/src/lib.rs|false|none|" \
  "clients/mobile/push-relay/Cargo.toml|false|none|" \
  "clients/mobile/scripts/BUILD|false|none|" \
  "clients/mobile/scripts/sync_theme_test.py|false|none|" \
  "clients/mobile/tests/zone_a.test.ts|false|none|" \
  "clients/mobile/tests/ota_bundle_publish_test.sh|false|none|" \
  ".github/workflows/ui-bundle.yml|true|ui-only|" \
  "clients/mobile/ios/App/Main.swift|true|native-ios|ios" \
  "clients/mobile/ios/Tests/ImpromptuIOSCoreTests/SampleTests.swift|true|native-ios|ios" \
  ".github/workflows/ios.yml|true|native-ios|ios" \
  "clients/mobile/android/app/Main.kt|false|none|android" \
  "clients/mobile/scripts/build_android.sh|false|none|android" \
  ".github/workflows/android.yml|false|none|android" \
  "clients/mobile/src/app.ts|true|native-ios|android,ios" \
  "clients/mobile/rust/src/lib.rs|true|native-ios|android,ios" \
  "clients/mobile/rust/tests/mobile_demo_test.rs|true|native-ios|android,ios" \
  "clients/mobile/scripts/sync_web.sh|true|native-ios|android,ios" \
  "clients/mobile/scripts/sync_bundle.sh|true|native-ios|android,ios" \
  "clients/mobile/scripts/publish_ota_bundle.sh|true|ui-only|" \
  "clients/mobile/scripts/sync_theme.py|true|native-ios|android,ios" \
  "clients/mobile/tsconfig.json|true|native-ios|android,ios" \
  "clients/web/theme/theme.ts|true|ui-only|android" \
  "clients/web/theme/themes/terminal-one-dark.css|true|ui-only|android" \
  "clients/web/components/button.ts|true|ui-only|android" \
  "clients/web/core/format.ts|true|ui-only|android" \
  "clients/web/scripts/build_frontend.sh|true|ui-only|android"; do
  IFS='|' read -r rel want_ui want_delivery want <<<"${case_spec}"
  mkdir -p "$(dirname "${STAMP_DIR}/${rel}")"
  printf 'touch %s\n' "${rel}" > "${STAMP_DIR}/${rel}"
  git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "touch ${rel}"
  cur="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
  det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${prev}" --after "${cur}")"
  assert_eq "detect path ${rel} mobile_targets" "${want}" "$(json_get "${det}" mobile_targets)"
  assert_eq "detect path ${rel} ui_bundle_touched" "${want_ui}" "$(json_get "${det}" ui_bundle_touched)"
  assert_eq "detect path ${rel} ios_delivery" "${want_delivery}" "$(json_get "${det}" ios_delivery)"
  case "${rel}" in
    ".github/workflows/ui-bundle.yml"|"clients/mobile/scripts/publish_ota_bundle.sh"|"clients/mobile/ios/App/Main.swift")
      assert_eq "detect path ${rel} ota_contract_touched" "true" "$(json_get "${det}" ota_contract_touched)"
      ;;
    "clients/web/components/button.ts"|"packages/workbench/ui/topbar.ts"|"packages/insights/ui/index.ts")
      assert_eq "detect path ${rel} ota_contract_touched" "false" "$(json_get "${det}" ota_contract_touched)"
      ;;
  esac
  prev="${cur}"
done

# OTA min_app_version tracks the most recent native-iOS lockstep version across ui-only patch bumps
# and advances fail-closed on native/store/ui-server commits (plus clients/mobile/rust/Cargo.toml lockstep).
mkdir -p "${STAMP_DIR}/clients/mobile/rust"
cur_lock_ver="$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${STAMP_DIR}" --source cargo)"
cat > "${STAMP_DIR}/clients/mobile/rust/Cargo.toml" <<TOML
[package]
name = "impromptu_mobile"
version.workspace = true

[workspace]
resolver = "2"

[workspace.package]
version = "${cur_lock_ver}"
edition = "2021"
TOML
printf 'native anchor\n' > "${STAMP_DIR}/clients/mobile/ios/App/Main.swift"
res_nat1="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base HEAD)"
nat1_ver="$(json_get "${res_nat1}" version)"
assert_eq "native stamp ios_delivery=native-ios" "native-ios" "$(json_get "${res_nat1}" ios_delivery)"
assert_eq "native stamp syncs clients/mobile/rust/Cargo.toml" "${nat1_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${STAMP_DIR}")"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "native ${nat1_ver}"
c_nat1="$(git -C "${STAMP_DIR}" rev-parse HEAD)"

printf 'ui only 1\n' > "${STAMP_DIR}/clients/web/shell/main.ts"
res_ui1="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base HEAD)"
assert_eq "ui-only 1 skips ios TestFlight rebuild" "" "$(json_get "${res_ui1}" mobile_targets)"
assert_eq "ui-only 1 flags ui_bundle_touched=true" "true" "$(json_get "${res_ui1}" ui_bundle_touched)"
assert_eq "ui-only 1 sets ios_delivery=ui-only" "ui-only" "$(json_get "${res_ui1}" ios_delivery)"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "ui only 1"
c_ui1="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det_ui1="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c_nat1}" --after "${c_ui1}")"
assert_eq "ui-only 1 keeps ota_min_app_version at last native version" "${nat1_ver}" "$(json_get "${det_ui1}" ota_min_app_version)"
assert_eq "ota-min-version CLI matches detect-changes" "${nat1_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" ota-min-version --root "${STAMP_DIR}" --rev "${c_ui1}")"

printf 'store schema change\n' > "${STAMP_DIR}/packages/store/src/lib.rs"
res_nat2="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base HEAD)"
nat2_ver="$(json_get "${res_nat2}" version)"
assert_eq "store change triggers both ios TestFlight + OTA" "ios" "$(json_get "${res_nat2}" mobile_targets)"
assert_eq "store change sets ios_delivery=native-ios" "native-ios" "$(json_get "${res_nat2}" ios_delivery)"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "store ${nat2_ver}"
c_nat2="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det_nat2="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c_ui1}" --after "${c_nat2}")"
assert_eq "store change advances ota_min_app_version fail-closed" "${nat2_ver}" "$(json_get "${det_nat2}" ota_min_app_version)"

printf 'plugin ui only 2\n' > "${STAMP_DIR}/packages/workbench/ui/topbar.ts"
"${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base HEAD >/dev/null
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "plugin ui only 2"
c_ui2="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
assert_eq "subsequent plugin ui-only keeps ota_min_app_version at store native version" "${nat2_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" ota-min-version --root "${STAMP_DIR}" --rev "${c_ui2}")"
prev="${c_ui2}"

# Multi-commit: iOS commit followed by core-only commit still reports ios.
printf 'ios2\n' > "${STAMP_DIR}/clients/mobile/ios/App/Main.swift"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "ios2"
printf 'imp2\n' > "${STAMP_DIR}/imp/src/lib.rs"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "core2"
c_multi="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${prev}" --after "${c_multi}")"
assert_eq "detect multi-commit ios+core" "ios" "$(json_get "${det}" mobile_targets)"

# Lockstep APP_VERSION (discovery.ts) + defaultAppVersion (Constants.swift): stamped on export,
# ignored when version-only, and caught on drift.
mkdir -p "${STAMP_DIR}/clients/mobile/src" "${STAMP_DIR}/clients/mobile/ios/Sources/ImpromptuIOSCore"
cur_cargo_ver="$("${PYTHON_BIN}" "${RELEASE_META}" read-version --root "${STAMP_DIR}" --source cargo)"
printf "export const APP_VERSION = '%s';\nexport const APP_MIN_PROTO = 1;\n" "${cur_cargo_ver}" \
  > "${STAMP_DIR}/clients/mobile/src/discovery.ts"
printf 'public enum ImpromptuConstants {\n    public static let defaultAppVersion = "%s"\n}\n' "${cur_cargo_ver}" \
  > "${STAMP_DIR}/clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
assert_eq "check-sync passes with discovery.ts + Constants.swift" "${cur_cargo_ver}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${STAMP_DIR}")"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "seed discovery + Constants"
c_appv_base="$(git -C "${STAMP_DIR}" rev-parse HEAD)"

# Non-mobile commit stamps APP_VERSION + defaultAppVersion in lockstep without firing mobile CI.
printf 'imp3\n' > "${STAMP_DIR}/imp/src/lib.rs"
res_appv="$("${PYTHON_BIN}" "${RELEASE_META}" stamp-export --root "${STAMP_DIR}" --base HEAD)"
next_appv="$(json_get "${res_appv}" version)"
assert_eq "non-mobile stamp skips mobile_targets with discovery+Constants" "" "$(json_get "${res_appv}" mobile_targets)"
assert_contains "discovery.ts stamped to next version" "APP_VERSION = '${next_appv}'" "$(cat "${STAMP_DIR}/clients/mobile/src/discovery.ts")"
assert_contains "Constants.swift stamped to next version" "defaultAppVersion = \"${next_appv}\"" "$(cat "${STAMP_DIR}/clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift")"
assert_eq "post-stamp check-sync matches all 5 version files" "${next_appv}" \
  "$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${STAMP_DIR}")"
git -C "${STAMP_DIR}" add -A && git -C "${STAMP_DIR}" commit -q -m "bump ${next_appv}"
c_appv_next="$(git -C "${STAMP_DIR}" rev-parse HEAD)"
det_appv="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${c_appv_base}" --after "${c_appv_next}")"
assert_eq "detect ignores lockstep discovery.ts + Constants.swift bump" "" "$(json_get "${det_appv}" mobile_targets)"

# Drift in discovery.ts fails check-sync cleanly.
printf "export const APP_VERSION = '9.9.9';\n" > "${STAMP_DIR}/clients/mobile/src/discovery.ts"
rc=0
err="$("${PYTHON_BIN}" "${RELEASE_META}" check-sync --root "${STAMP_DIR}" 2>&1)" || rc=$?
assert_eq "check-sync rejects APP_VERSION drift" "1" "${rc}"
assert_contains "check-sync names APP_VERSION" "APP_VERSION" "${err}"
git -C "${STAMP_DIR}" reset -q --hard "${c_multi}"

# Verify bootstrap_testflight.sh --dry-run uses repo lockstep version by default (no stale 0.0.1 override)
# and forwards explicit --version when requested.
if command -v openssl >/dev/null 2>&1; then
  BOOT_KEY="${STAMP_DIR}/../AuthKey_AB12CD34EF.p8"
  openssl ecparam -name prime256v1 -genkey -noout 2>/dev/null | openssl pkcs8 -topk8 -nocrypt -out "${BOOT_KEY}" 2>/dev/null
  chmod 600 "${BOOT_KEY}"
  boot_default="$(bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
    --team A1B2C3D4E5 --key-id AB12CD34EF --issuer-id 11111111-2222-3333-4444-555555555555 \
    --key-path "${BOOT_KEY}" --dry-run)"
  assert_contains "bootstrap default uses lockstep version" "gh workflow run ios.yml --repo danielsuo/impromptu -f upload_testflight=true" "${boot_default}"
  if [[ "${boot_default}" == *"marketing_version="* ]]; then
    fail "bootstrap default must omit -f marketing_version= override so bumped main version wins"
  else
    pass "bootstrap default omits stale marketing_version override"
  fi
  boot_explicit="$(bash "${REPO_ROOT}/clients/mobile/ios/scripts/bootstrap_testflight.sh" \
    --team A1B2C3D4E5 --key-id AB12CD34EF --issuer-id 11111111-2222-3333-4444-555555555555 \
    --key-path "${BOOT_KEY}" --version 0.2.0 --dry-run)"
  assert_contains "bootstrap explicit --version forwards marketing_version" "-f marketing_version=0.2.0" "${boot_explicit}"
  rm -f "${BOOT_KEY}"
fi

# Zero-SHA and missing-before fallbacks.
zero_sha="0000000000000000000000000000000000000000"
dead_sha="deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${zero_sha}" --after "${c_multi}")"
assert_eq "detect zero-sha mode" "fallback-zero-sha" "$(json_get "${det}" mode)"
assert_eq "detect zero-sha targets" "android,ios" "$(json_get "${det}" mobile_targets)"

det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${dead_sha}" --after "${c_multi}" --forced true)"
assert_eq "detect missing force-push mode" "fallback-force-push" "$(json_get "${det}" mode)"
assert_eq "detect missing force-push targets" "android,ios" "$(json_get "${det}" mobile_targets)"

det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${STAMP_DIR}" --before "${dead_sha}" --after "${c_multi}" --forced false)"
assert_eq "detect missing before mode" "fallback-missing-before" "$(json_get "${det}" mode)"

# Force-push with --fetch-missing-before against a bare origin allowing SHA fetch.
FP_REMOTE="${WORK_DIR}/fp.git"
git init -q --bare "${FP_REMOTE}"
git --git-dir="${FP_REMOTE}" config uploadpack.allowAnySHA1InWant true
git -C "${STAMP_DIR}" remote add origin "${FP_REMOTE}"
git -C "${STAMP_DIR}" push -q origin "${c_multi}:refs/heads/main"
printf 'imp-only-force\n' > "${STAMP_DIR}/imp/src/lib.rs"
git -C "${STAMP_DIR}" add -A
fp_tree="$(git -C "${STAMP_DIR}" write-tree)"
fp_root="$(git -C "${STAMP_DIR}" commit-tree "${fp_tree}" -m "clean-slate")"
git -C "${STAMP_DIR}" push -q --force origin "${fp_root}:refs/heads/main"
FP_CLONE="${WORK_DIR}/fp_clone"
git clone -q --branch main "${FP_REMOTE}" "${FP_CLONE}"
det="$("${PYTHON_BIN}" "${RELEASE_META}" detect-changes --root "${FP_CLONE}" --before "${c_multi}" --after "${fp_root}" --forced true --fetch-missing-before)"
assert_eq "detect force-push fetched before mode" "force-range" "$(json_get "${det}" mode)"
assert_eq "detect force-push core-only targets empty" "" "$(json_get "${det}" mobile_targets)"

echo "=== [mobile_release_test] build_android.sh ==="

AND_ROOT="${WORK_DIR}/android_repo"
mkdir -p "${AND_ROOT}/clients/mobile/www"
write_cargo "${AND_ROOT}" "0.0.7"

# 6. Missing index.html and symlink inside clients/mobile/www fail closed.
rc=0
out="$(bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync 2>&1)" || rc=$?
assert_eq "missing clients/mobile/www/index.html fails" "1" "${rc}"
assert_contains "missing index diagnostic" "clients/mobile/www/index.html" "${out}"

printf '<!doctype html><title>Zone A</title>\n' > "${AND_ROOT}/clients/mobile/www/index.html"
ln -s "${AND_ROOT}/Cargo.toml" "${AND_ROOT}/clients/mobile/www/leak.link"
rc=0
out="$(bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync 2>&1)" || rc=$?
assert_eq "symlink in clients/mobile/www fails" "1" "${rc}"
assert_contains "symlink diagnostic" "symbolic links" "${out}"
rm -f "${AND_ROOT}/clients/mobile/www/leak.link"

# 7. Pre-project (no gradlew): clean skip with summary and outputs.
and_out="${WORK_DIR}/and_pre.out"
and_sum="${WORK_DIR}/and_pre.summary"
: > "${and_out}"
: > "${and_sum}"
out="$(VERSION_CODE=42 GITHUB_STEP_SUMMARY="${and_sum}" bash "${BUILD_ANDROID}" \
  --root "${AND_ROOT}" --skip-web-sync --github-output "${and_out}" 2>&1)"
assert_contains "pre-project notice" "clients/mobile/android/gradlew has not landed yet" "${out}"
assert_contains "pre-project has_gradlew=false" "has_gradlew=false" "$(cat "${and_out}")"
assert_contains "pre-project built=false" "built=false" "$(cat "${and_out}")"
assert_contains "pre-project version_name=0.0.7" "version_name=0.0.7" "$(cat "${and_out}")"
assert_contains "pre-project version_code=42" "version_code=42" "$(cat "${and_out}")"
assert_contains "pre-project summary skipped" "**skipped**" "$(cat "${and_sum}")"

# 8. Invalid VERSION_NAME, VERSION_CODE, IMP_ANDROID_APPLICATION_ID fail closed.
for bad_env in "VERSION_NAME=0.1" "VERSION_CODE=0" "VERSION_CODE=2100000001" "VERSION_CODE=abc" "IMP_ANDROID_APPLICATION_ID=bad"; do
  rc=0
  env "${bad_env}" bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync >/dev/null 2>&1 || rc=$?
  assert_eq "build_android rejects ${bad_env}" "1" "${rc}"
done

# 9. Broken symlink and non-executable gradlew fail closed.
mkdir -p "${AND_ROOT}/clients/mobile/android"
ln -s "${AND_ROOT}/nonexistent" "${AND_ROOT}/clients/mobile/android/gradlew"
rc=0
bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync >/dev/null 2>&1 || rc=$?
assert_eq "broken symlink gradlew fails" "1" "${rc}"
rm -f "${AND_ROOT}/clients/mobile/android/gradlew"

printf '#!/usr/bin/env bash\nexit 0\n' > "${AND_ROOT}/clients/mobile/android/gradlew"
chmod 0644 "${AND_ROOT}/clients/mobile/android/gradlew"
rc=0
bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync >/dev/null 2>&1 || rc=$?
assert_eq "non-executable gradlew fails" "1" "${rc}"

# 10. Post-project executable gradlew stub: unsigned, --dry-run, signed (zero secrets in argv), failure modes.
write_gradle_props "${AND_ROOT}" "0.0.7"
cat > "${AND_ROOT}/clients/mobile/android/gradlew" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" > "${STUB_GRADLE_ARGV}"
{
  printf 'VERSION_NAME=%s\n' "${VERSION_NAME:-}"
  printf 'VERSION_CODE=%s\n' "${VERSION_CODE:-}"
  printf 'IMP_MOBILE_WWW_DIR=%s\n' "${IMP_MOBILE_WWW_DIR:-}"
  printf 'IMP_SKIP_WEB_SYNC=%s\n' "${IMP_SKIP_WEB_SYNC:-}"
  printf 'KS_B64_SET=%s\n' "${ANDROID_KEYSTORE_BASE64+yes}"
  printf 'KS_PATH=%s\n' "${ANDROID_KEYSTORE_PATH:-}"
  printf 'KS_PASS=%s\n' "${ANDROID_KEYSTORE_PASSWORD:-}"
  printf 'KEY_ALIAS=%s\n' "${ANDROID_KEY_ALIAS:-}"
  printf 'KEY_PASS=%s\n' "${ANDROID_KEY_PASSWORD:-}"
  if [[ -n "${ANDROID_KEYSTORE_PATH:-}" ]]; then
    python3 -c 'import os,stat,sys; p=sys.argv[1]; print("KS_MODE=%o" % stat.S_IMODE(os.stat(p).st_mode)); print("KS_DATA=" + open(p).read().strip())' "${ANDROID_KEYSTORE_PATH}"
  fi
} > "${STUB_GRADLE_ENV}"
rm -rf app/build/outputs
case "${STUB_ARTIFACT_MODE:-unsigned}" in
  unsigned)
    mkdir -p app/build/outputs/apk/release app/build/outputs/bundle/release
    printf 'apk\n' > app/build/outputs/apk/release/app-release-unsigned.apk
    printf 'aab\n' > app/build/outputs/bundle/release/app-release.aab
    ;;
  signed)
    mkdir -p app/build/outputs/apk/prodRelease app/build/outputs/bundle/prodRelease
    printf 'apk\n' > app/build/outputs/apk/prodRelease/app-prod-release.apk
    printf 'aab\n' > app/build/outputs/bundle/prodRelease/app-prod-release.aab
    ;;
  multi_aab)
    mkdir -p app/build/outputs/apk/release app/build/outputs/bundle/release
    printf 'apk\n' > app/build/outputs/apk/release/app-release.apk
    printf 'aab1\n' > app/build/outputs/bundle/release/a.aab
    printf 'aab2\n' > app/build/outputs/bundle/release/b.aab
    ;;
  missing_aab)
    mkdir -p app/build/outputs/apk/release
    printf 'apk\n' > app/build/outputs/apk/release/app-release.apk
    ;;
esac
EOF
chmod 0755 "${AND_ROOT}/clients/mobile/android/gradlew"

g_argv="${WORK_DIR}/gradle.argv"
g_env="${WORK_DIR}/gradle.env"
rm -f "${g_argv}" "${g_env}"
out="$(STUB_GRADLE_ARGV="${g_argv}" STUB_GRADLE_ENV="${g_env}" VERSION_CODE=15 \
  bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --dry-run 2>&1)"
assert_contains "dry-run message" "Dry-run validation passed" "${out}"
if [[ ! -e "${g_argv}" ]]; then
  pass "dry-run does not invoke gradlew"
else
  fail "dry-run does not invoke gradlew" "gradlew was invoked"
fi

and_post="${WORK_DIR}/and_post.out"
: > "${and_post}"
STUB_GRADLE_ARGV="${g_argv}" STUB_GRADLE_ENV="${g_env}" STUB_ARTIFACT_MODE=unsigned \
  VERSION_CODE=15 IMP_ANDROID_APPLICATION_ID=is.suo.impromptu \
  bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync \
  --output-dir "${WORK_DIR}/out_unsigned" --github-output "${and_post}" >/dev/null
assert_eq "unsigned gradlew argv" \
  "--no-daemon test assembleRelease bundleRelease -PVERSION_NAME=0.0.7 -PVERSION_CODE=15 -PIMP_ANDROID_APPLICATION_ID=is.suo.impromptu" \
  "$(cat "${g_argv}")"
assert_contains "unsigned built=true" "built=true" "$(cat "${and_post}")"
assert_contains "unsigned signed=false" "signed=false" "$(cat "${and_post}")"
assert_contains "unsigned IMP_MOBILE_WWW_DIR" "IMP_MOBILE_WWW_DIR=${AND_ROOT}/clients/mobile/www" "$(cat "${g_env}")"

rc=0
STUB_GRADLE_ARGV="${g_argv}" STUB_GRADLE_ENV="${g_env}" STUB_ARTIFACT_MODE=missing_aab \
  bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --output-dir "${WORK_DIR}/out_miss" >/dev/null 2>&1 || rc=$?
assert_eq "missing AAB fails closed" "1" "${rc}"

rc=0
bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --require-signing >/dev/null 2>&1 || rc=$?
assert_eq "--require-signing rejects missing secrets" "1" "${rc}"

rc=0
ANDROID_KEY_ALIAS="upload" bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync >/dev/null 2>&1 || rc=$?
assert_eq "partial signing config fails closed" "1" "${rc}"

rc=0
ANDROID_KEYSTORE_BASE64="not!valid!b64" ANDROID_KEYSTORE_PASSWORD="pw1" \
  ANDROID_KEY_ALIAS="upload" ANDROID_KEY_PASSWORD="pw2" \
  bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --require-signing >/dev/null 2>&1 || rc=$?
assert_eq "invalid keystore base64 fails closed" "1" "${rc}"

KS_B64="$("${PYTHON_BIN}" -c 'import base64; print(base64.b64encode(b"fixture-keystore").decode())')"
and_signed="${WORK_DIR}/and_signed.out"
: > "${and_signed}"
SWARM_TMP_ROOT="${WORK_DIR}" STUB_GRADLE_ARGV="${g_argv}" STUB_GRADLE_ENV="${g_env}" \
  STUB_ARTIFACT_MODE=signed VERSION_CODE=16 \
  ANDROID_KEYSTORE_BASE64="${KS_B64}" ANDROID_KEYSTORE_PASSWORD="ks-secret-value" \
  ANDROID_KEY_ALIAS="upload-alias" ANDROID_KEY_PASSWORD="key-secret-value" \
  bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --skip-tests --require-signing \
  --output-dir "${WORK_DIR}/out_signed" --github-output "${and_signed}" >/dev/null
assert_eq "signed --skip-tests argv" \
  "--no-daemon assembleRelease bundleRelease -PVERSION_NAME=0.0.7 -PVERSION_CODE=16" \
  "$(cat "${g_argv}")"
assert_not_contains "keystore password not in argv" "ks-secret-value" "$(cat "${g_argv}")"
assert_not_contains "key password not in argv" "key-secret-value" "$(cat "${g_argv}")"
assert_contains "keystore mode 0600" "KS_MODE=600" "$(cat "${g_env}")"
assert_contains "keystore decoded" "KS_DATA=fixture-keystore" "$(cat "${g_env}")"
assert_contains "keystore base64 unset in child" "KS_B64_SET=" "$(cat "${g_env}")"
assert_not_contains "keystore base64 not yes" "KS_B64_SET=yes" "$(cat "${g_env}")"
assert_contains "signed output true" "signed=true" "$(cat "${and_signed}")"
assert_contains "signed aab_path" "aab_path=${WORK_DIR}/out_signed/app-prod-release.aab" "$(cat "${and_signed}")"

for bad_mode in unsigned multi_aab; do
  rc=0
  SWARM_TMP_ROOT="${WORK_DIR}" STUB_GRADLE_ARGV="${g_argv}" STUB_GRADLE_ENV="${g_env}" \
    STUB_ARTIFACT_MODE="${bad_mode}" VERSION_CODE=16 \
    ANDROID_KEYSTORE_BASE64="${KS_B64}" ANDROID_KEYSTORE_PASSWORD="pw1" \
    ANDROID_KEY_ALIAS="upload" ANDROID_KEY_PASSWORD="pw2" \
    bash "${BUILD_ANDROID}" --root "${AND_ROOT}" --skip-web-sync --require-signing \
    --output-dir "${WORK_DIR}/out_${bad_mode}" >/dev/null 2>&1 || rc=$?
  assert_eq "signed build rejects ${bad_mode}" "1" "${rc}"
done

stray="$(ls -d "${WORK_DIR}"/impromptu-android-sign.* 2>/dev/null || true)"
assert_eq "no stray signing temp dirs" "" "${stray}"

echo "=== [mobile_release_test] .github/workflows/{ios,android}.yml ==="

YAML_PY=""
for py_cand in "${PYTHON_BIN}" /usr/bin/python3; do
  if command -v "${py_cand}" >/dev/null 2>&1 && "${py_cand}" -c 'import yaml' >/dev/null 2>&1; then
    YAML_PY="${py_cand}"
    break
  fi
done
if [[ -n "${YAML_PY}" ]]; then
  "${YAML_PY}" - \
    "${REPO_ROOT}/.github/workflows/ios.yml" \
    "${REPO_ROOT}/.github/workflows/android.yml" \
    "${REPO_ROOT}/.github/workflows/ui-bundle.yml" <<'PY'
import pathlib, re, subprocess, sys, yaml

sha_re = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
specs = [
    (pathlib.Path(sys.argv[1]), "build-and-test", "testflight", "ios_touched"),
    (pathlib.Path(sys.argv[2]), "build-and-test", "play-internal", "android_touched"),
    (pathlib.Path(sys.argv[3]), "build-and-verify", "deploy-pages", "ui_bundle_touched"),
]
for path, build_job, rel_job, touched in specs:
    raw_text = path.read_text(encoding="utf-8")
    doc = yaml.safe_load(raw_text)
    assert isinstance(doc, dict), f"{path}: root must be mapping"
    triggers = doc.get("on", doc.get(True))
    assert set(triggers.keys()) == {"push", "pull_request", "workflow_dispatch"}, triggers.keys()
    assert triggers["push"] == {"branches": ["main"], "tags": ["mobile-v*"]}, triggers["push"]
    assert doc["permissions"] == {"contents": "read"}, doc["permissions"]
    assert doc["concurrency"]["cancel-in-progress"] == "${{ github.event_name == 'pull_request' }}"
    assert "github.run_id" in doc["concurrency"]["group"]
    jobs = doc["jobs"]
    assert {"changes", build_job, rel_job} <= set(jobs.keys())
    for jname, job in jobs.items():
        if rel_job == "deploy-pages" and jname == "deploy-pages":
            assert job["permissions"] == {"pages": "write", "id-token": "write"}, f"{path}:{jname}"
            assert job["environment"]["name"] == "github-pages"
            assert "github.event_name != 'pull_request'" in job["if"]
            assert "needs.build-and-verify.outputs.signed == 'true'" in job["if"]
        else:
            assert job["permissions"] == {"contents": "read"}, f"{path}:{jname}"
        if jname in (build_job, rel_job):
            expected_cancel = (
                "${{ github.event_name == 'pull_request' }}"
                if (rel_job == "deploy-pages" and jname == build_job)
                else False
            )
            assert job["concurrency"]["cancel-in-progress"] == expected_cancel, f"{path}:{jname}"
            if jname == build_job or rel_job != "deploy-pages":
                assert f"needs.changes.outputs.{touched} == 'true'" in job["if"], f"{path}:{jname}"
        for idx, step in enumerate(job.get("steps", [])):
            if "uses" in step:
                assert sha_re.fullmatch(step["uses"]), f"{path}:{jname}[{idx}] {step['uses']}"
                if step["uses"].startswith("actions/checkout@"):
                    assert step.get("with", {}).get("persist-credentials") is False
            if "run" in step:
                script = step["run"]
                assert "${{" not in script, f"{path}:{jname}[{idx}] inline expression"
                proc = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
                assert proc.returncode == 0, f"{path}:{jname}[{idx}] bash -n: {proc.stderr}"
    if rel_job == "testflight":
        assert "aarch64-apple-ios-sim" in raw_text, "ios.yml must install simulator Rust target"
        assert "aarch64-apple-ios" in raw_text, "ios.yml must install device Rust target"
        assert "IMP_UI_BUNDLE_MANIFEST_URL" in raw_text
        assert "IMP_UI_BUNDLE_PUBLIC_KEY_HEX" in raw_text
        assert "IMP_REQUIRE_BUNDLE_SIGNATURE=1" in raw_text
        assert "verify-bundle" in raw_text
        assert "demo.sqlite" in raw_text and "ui-bundle-manifest.json" in raw_text
        # Single-build pipeline: build frontend/Zone A/ui-bundle/demo.sqlite ONCE
        # on Linux and never re-install Node/tsc or run --force-build on xcode-27.
        assert raw_text.count("sync_web_phase.sh --sync-only --force-build") == 1
        assert raw_text.count("actions/setup-node@") == 1
        assert "Swatinem/rust-cache" not in raw_text, "use version-normalized actions/cache"
        assert "store/**" not in triggers["pull_request"]["paths"]
        assert jobs["build-and-test"]["runs-on"] == "ubuntu-24.04"
        assert jobs["build-and-test"]["env"]["CARGO_PROFILE_DEV_DEBUG"] == "0"
        assert jobs["simulator-check"]["runs-on"] == "xcode-27"
        assert jobs["testflight"]["runs-on"] == "xcode-27"
        assert "startsWith(github.ref, 'refs/tags/mobile-v')" in jobs["testflight"]["if"]
        assert "github.event_name == 'workflow_dispatch' && inputs.upload_testflight" in jobs["testflight"]["if"]
        assert "pull_request" not in jobs["testflight"]["if"]
        assert "needs.build-and-test.outputs.superseded != 'true'" in jobs["testflight"]["if"]
        sim_dump = yaml.safe_dump(jobs["simulator-check"])
        assert "secrets." not in sim_dump and "archive_testflight.sh" not in sim_dump
        assert "setup-node" not in sim_dump and "--force-build" not in sim_dump
        tf_dump = yaml.safe_dump(jobs["testflight"])
        assert "setup-node" not in tf_dump and "--force-build" not in tf_dump
        assert "bundle_sha256" in tf_dump and "bundle_public_key_hex" in tf_dump
        assert "github.run_attempt" not in raw_text, "artifact name must survive partial job re-runs"
        tf_runs = [s.get("run", "") for s in jobs["testflight"]["steps"]]
        swift_idx = next(i for i, r in enumerate(tf_runs) if "swift test " in r)
        sim_idx = next(i for i, r in enumerate(tf_runs) if "xcodebuild build " in r)
        arch_idx = next(i for i, r in enumerate(tf_runs) if "archive_testflight.sh" in r)
        assert swift_idx < sim_idx < arch_idx, (swift_idx, sim_idx, arch_idx)
        for jn in ("simulator-check", "testflight"):
            xb = next(s["run"] for s in jobs[jn]["steps"] if "xcodebuild build " in s.get("run", ""))
            assert "IMP_SKIP_BUNDLE_SYNC=1" in xb and "ARCHS=arm64" in xb, jn
        save_step = next(
            s for s in jobs["testflight"]["steps"]
            if s.get("uses", "").startswith("actions/cache/save@")
        )
        assert "pre_archive_supersede.outputs.superseded != 'true'" in save_step["if"]
        for needle in (
            "v1-tsc-6.0.3-",
            "v1-mobile-rust-deps-",
            "v1-ios-rust-deps-",
            "v1-ios-xcode-",
            "ModuleCache.noindex",
            "swiftpm-build",
            "check-superseded",
            "github.event_name != 'pull_request' && secrets.IMP_UI_BUNDLE_ED25519_PRIVATE_KEY",
        ):
            assert needle in raw_text, f"ios.yml missing {needle}"
    elif rel_job == "deploy-pages":
        # Single-origin GitHub Pages only (never GitHub Releases 302 redirects).
        assert "releases/download" not in raw_text and "gh release upload" not in raw_text
        assert "publish_ota_bundle.sh" in raw_text
        assert "IMP_UI_BUNDLE_ED25519_PRIVATE_KEY" in raw_text
        assert "IMP_UI_BUNDLE_PUBLIC_KEY_HEX" in raw_text
        assert "--max-redirs 0" in raw_text
        assert "variable IMP_UI_BUNDLE_PUBLIC_KEY_HEX is missing" in raw_text
        assert "secret IMP_UI_BUNDLE_ED25519_PRIVATE_KEY is missing" in raw_text
        assert "Swatinem/rust-cache" not in raw_text, "use version-normalized actions/cache"
        assert jobs["build-and-verify"]["env"]["CARGO_PROFILE_DEV_DEBUG"] == "0"
        assert "ota_contract_touched" in jobs["changes"]["outputs"]
        bv_steps = jobs["build-and-verify"]["steps"]
        demo_cache = next(s for s in bv_steps if s.get("id") == "demo_bin_cache")
        assert demo_cache["uses"].startswith("actions/cache@")
        assert "restore-keys" not in demo_cache["with"], "demo_bin_cache must be exact-key only"
        for s in bv_steps:
            if (
                s.get("uses", "").startswith("dtolnay/rust-toolchain@")
                or s.get("id") in ("rustc_key", "rust_cache")
                or "cargo build" in s.get("run", "")
            ):
                assert "steps.demo_bin_cache.outputs.cache-hit != 'true'" in s.get("if", ""), s.get("name")
        for needle in (
            "v1-tsc-6.0.3-",
            "v1-mobile-rust-deps-",
            "v1-imp-mobile-demo-",
            "build_frontend.sh --no-check",
            "--skip-store",
            "github.event_name != 'pull_request' && secrets.IMP_UI_BUNDLE_ED25519_PRIVATE_KEY",
        ):
            assert needle in raw_text, f"ui-bundle.yml missing {needle}"
    else:
        assert "has_gradlew == 'true'" in jobs[rel_job]["if"]
PY
  pass "ios.yml, android.yml, and ui-bundle.yml YAML schema, SHA pins, permissions, concurrency, and bash -n"
else
  "${PYTHON_BIN}" - \
    "${REPO_ROOT}/.github/workflows/ios.yml" \
    "${REPO_ROOT}/.github/workflows/android.yml" \
    "${REPO_ROOT}/.github/workflows/ui-bundle.yml" <<'PY'
import pathlib, re, subprocess, sys
sha_re = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
for raw_p in sys.argv[1:]:
    p = pathlib.Path(raw_p)
    lines = p.read_text(encoding="utf-8").splitlines()
    in_run, run_ind, buf = False, 0, []
    def flush():
        if not buf:
            return
        non_empty = [len(x) - len(x.lstrip(" ")) for x in buf if x.strip()]
        base = min(non_empty) if non_empty else 0
        script = "\n".join(x[base:] if len(x) >= base else "" for x in buf) + "\n"
        assert "${{" not in script, f"{p}: inline expression in run block"
        proc = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
        assert proc.returncode == 0, f"{p}: bash -n failed: {proc.stderr}"
        buf.clear()
    for ln, raw in enumerate(lines, 1):
        s = raw.strip()
        ind = len(raw) - len(raw.lstrip(" "))
        if in_run:
            if s and ind <= run_ind:
                flush()
                in_run = False
            else:
                buf.append(raw)
                continue
        mu = re.match(r"^\s*(?:-\s+)?uses:\s*([^\s#]+)", raw)
        if mu:
            assert sha_re.fullmatch(mu.group(1)), f"{p}:{ln}: unpinned {mu.group(1)}"
        mr = re.match(r"^\s*(?:-\s+)?run:\s*(\|[+-]?|>[+-]?)\s*$", raw)
        if mr:
            in_run, run_ind = True, ind
    flush()
PY
  pass "ios.yml, android.yml, and ui-bundle.yml SHA pins, zero inline \${{}}, and bash -n (PyYAML unavailable)"
fi

"${PYTHON_BIN}" - "${REPO_ROOT}" <<'PY'
import pathlib, re, sys
root = pathlib.Path(sys.argv[1])
expected = "https://www.danielsuo.com/impromptu/ui-bundle/ui-bundle-manifest.json"
xcconfig = (root / "clients/mobile/ios/Config/Signing.xcconfig").read_text(encoding="utf-8")
m_xc = re.search(r"^IMP_UI_BUNDLE_MANIFEST_URL\s*=\s*(\S+)\s*$", xcconfig, re.M)
assert m_xc, "missing IMP_UI_BUNDLE_MANIFEST_URL in Signing.xcconfig"
assert m_xc.group(1).replace("$(IMP_URL_SCHEME_SEP)", ":/") == expected, m_xc.group(1)
swift = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift").read_text(encoding="utf-8")
m_sw = re.search(r'defaultUIBundleManifestURL\s*=\s*"([^"]+)"', swift)
assert m_sw and m_sw.group(1) == expected, m_sw
ts = (root / "clients/mobile/src/ui_bundle.ts").read_text(encoding="utf-8")
m_ts = re.search(r"DEFAULT_UI_BUNDLE_MANIFEST_URL\s*=\s*'([^']+)'", ts)
assert m_ts and m_ts.group(1) == expected, m_ts
PY
pass "default OTA manifest URL matches across Signing.xcconfig, Constants.swift, and ui_bundle.ts (no 301 github.io origin)"

# Zone A OTA workflow contract + cross-language asset_manifest_hash & www/ allowlist parity.
"${PYTHON_BIN}" - "${REPO_ROOT}" <<'PY'
import hashlib, json, pathlib, sys

root = pathlib.Path(sys.argv[1])
wf = (root / ".github/workflows/ui-bundle.yml").read_text(encoding="utf-8")
assert "--skip-zone-a" not in wf, "ui-bundle.yml must build and package Zone A www/**"
assert "'clients/mobile/src/**'" in wf, "ui-bundle.yml PR paths must include clients/mobile/src/**"
assert "'clients/mobile/tsconfig.json'" in wf, "ui-bundle.yml PR paths must include clients/mobile/tsconfig.json"
assert "/www/index.html" in wf and 'ZONE_A_URL' in wf, "ui-bundle.yml must probe deployed www/index.html"

rust_bundle = (root / "clients/mobile/rust/src/bundle.rs").read_text(encoding="utf-8")
swift_mgr = (root / "clients/mobile/ios/Sources/ImpromptuIOSCore/UIBundleManager.swift").read_text(encoding="utf-8")
assert '["ui" | "www", ..]' in rust_bundle, "Rust bundle.rs must allow www/** interpreted assets"
assert 'segs[0] == "ui" || segs[0] == "www"' in swift_mgr, "Swift UIBundleManager must allow www/** interpreted assets"

# Guard against Rust <-> Swift compute_asset_manifest_hash drift (6-field NUL-delimited + LF record).
assert r'"{key}\0{}\0{}\0{}\0{}\0{}\n"' in rust_bundle
assert r'"\(key)\0\(entry.sha256)\0\(entry.sha16)\0\(entry.bytes)\0\(entry.gzipBytes)\0\(entry.mime)\n"' in swift_mgr
expected_vec = "d611ba00b69c0092"
vec_entries = {
    "ui/boot.css": (b"body{margin:0}\n", 31, "text/css; charset=utf-8"),
    "ui/theme.css": (b":root{--imp-v:1}\n", 37, "text/css; charset=utf-8"),
}
vh = hashlib.sha256()
for k in sorted(vec_entries):
    data, gz, mime = vec_entries[k]
    sha = hashlib.sha256(data).hexdigest()
    vh.update(f"{k}\0{sha}\0{sha[:16]}\0{len(data)}\0{gz}\0{mime}\n".encode("utf-8"))
assert vh.hexdigest()[:16] == expected_vec
assert expected_vec in (root / "clients/mobile/rust/tests/mobile_demo_test.rs").read_text(encoding="utf-8")
assert expected_vec in (root / "clients/mobile/ios/Tests/ImpromptuIOSCoreTests/ImpromptuIOSCoreTests.swift").read_text(encoding="utf-8")

real_am_path = root / "clients/web/dist/asset_manifest.json"
if real_am_path.is_file():
    am = json.loads(real_am_path.read_text(encoding="utf-8"))
    rh = hashlib.sha256()
    for k in sorted(am["assets"]):
        e = am["assets"][k]
        rh.update(f"{k}\0{e['sha256']}\0{e['sha16']}\0{e['bytes']}\0{e['gzip_bytes']}\0{e['mime']}\n".encode("utf-8"))
    assert rh.hexdigest()[:16] == am["asset_manifest_hash"], "real clients/web/dist/asset_manifest.json hash mismatch"
PY
pass "ui-bundle.yml packages/probes Zone A www/** and Rust/Swift/real asset_manifest_hash + www/ allowlist match"

# Explicit --version mode for stamp-export (unified versioning + mobile bounds).
"${PYTHON_BIN}" - "${RELEASE_META}" "${WORK_DIR}/explicit_ver" <<'PY'
import json, pathlib, subprocess, sys

meta = sys.argv[1]
repo = pathlib.Path(sys.argv[2])
repo.mkdir(parents=True)

def git(*args: str) -> str:
    return subprocess.check_output(["git", "-C", str(repo), *args], text=True).strip()

def stamp(ver: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, meta, "stamp-export", "--root", str(repo), "--base-ref", "HEAD", "--version", ver],
        text=True,
        capture_output=True,
    )

def write_source(readme: str, ver: str = "0.0.1") -> None:
    (repo / "Cargo.toml").write_text(f'[workspace.package]\nversion = "{ver}"\n', encoding="utf-8")
    (repo / "clients/mobile/rust").mkdir(parents=True, exist_ok=True)
    (repo / "clients/mobile/rust/Cargo.toml").write_text(f'[workspace.package]\nversion = "{ver}"\n', encoding="utf-8")
    (repo / "clients/mobile/ios/Config").mkdir(parents=True, exist_ok=True)
    (repo / "clients/mobile/ios/Config/Signing.xcconfig").write_text(f"MARKETING_VERSION = {ver}\n", encoding="utf-8")
    (repo / "clients/mobile/ios/Sources/ImpromptuIOSCore").mkdir(parents=True, exist_ok=True)
    (repo / "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift").write_text(
        f'public static let defaultAppVersion = "{ver}"\n', encoding="utf-8"
    )
    (repo / "clients/mobile/src").mkdir(parents=True, exist_ok=True)
    (repo / "clients/mobile/src/discovery.ts").write_text(f"export const APP_VERSION = '{ver}';\n", encoding="utf-8")
    (repo / "clients/mobile/android").mkdir(parents=True, exist_ok=True)
    (repo / "clients/mobile/android/gradle.properties").write_text(f"VERSION_NAME={ver}\n", encoding="utf-8")
    (repo / "README.md").write_text(readme, encoding="utf-8")

git("init", "-q", "-b", "main")
git("config", "user.name", "Test")
git("config", "user.email", "test@example.com")

# Bootstrap at 0.0.4.
write_source("r1\n")
res = stamp("0.0.4")
assert res.returncode == 0, res.stderr
d = json.loads(res.stdout)
assert d["action"] == "bootstrap" and d["version"] == "0.0.4", d
assert len(d["stamped_files"]) == 6, d
git("add", "-A")
git("commit", "-q", "-m", "bootstrap")

# Substantive jump 0.0.4 -> 0.0.1578 (skipping intermediate IDs) across all 6 files.
write_source("r2\n")
res = stamp("0.0.1578")
assert res.returncode == 0, res.stderr
d = json.loads(res.stdout)
assert d["action"] == "bump" and d["version"] == "0.0.1578", d
assert 'version = "0.0.1578"' in (repo / "Cargo.toml").read_text(encoding="utf-8")
assert "MARKETING_VERSION = 0.0.1578" in (repo / "clients/mobile/ios/Config/Signing.xcconfig").read_text(encoding="utf-8")
assert "VERSION_NAME=0.0.1578" in (repo / "clients/mobile/android/gradle.properties").read_text(encoding="utf-8")
assert "APP_VERSION = '0.0.1578'" in (repo / "clients/mobile/src/discovery.ts").read_text(encoding="utf-8")
assert 'defaultAppVersion = "0.0.1578"' in (
    repo / "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
).read_text(encoding="utf-8")
git("add", "-A")
git("commit", "-q", "-m", "jump")

# Zero-diff with higher patch in same major.minor stays noop and restores 0.0.1578.
write_source("r2\n")
res = stamp("0.0.1585")
assert res.returncode == 0, res.stderr
d = json.loads(res.stdout)
assert d["action"] == "noop" and d["version"] == "0.0.1578", d
assert git("status", "--porcelain") == ""

# Rollback fails closed even on zero-diff.
res = stamp("0.0.1577")
assert res.returncode != 0 and "behind base version" in res.stderr, res.stderr

# Equal version on substantive diff fails closed.
write_source("r3\n")
res = stamp("0.0.1578")
assert res.returncode != 0 and "non-monotonic" in res.stderr, res.stderr

# Zero-diff manual minor bump (0.0.1578 -> 0.1.0) stamps with action=preserve.
write_source("r2\n")
res = stamp("0.1.0")
assert res.returncode == 0, res.stderr
d = json.loads(res.stdout)
assert d["action"] == "preserve" and d["version"] == "0.1.0", d

# Mobile bounds: >9 digits/part and >18 chars rejected.
for bad in ("0.0.1000000000", "123456.123456.12345", " 0.1.1"):
    res = stamp(bad)
    assert res.returncode != 0, f"expected failure for {bad!r}"
PY
pass "stamp-export --version: unified jump, zero-diff noop, minor preserve, rollback/equal reject, mobile bounds"

# check-superseded: fail-open coalescing on main (including shallow --depth=1 fetch).
"${PYTHON_BIN}" - "${RELEASE_META}" "${WORK_DIR}/superseded" <<'PY'
import json, pathlib, subprocess, sys

meta = sys.argv[1]
base = pathlib.Path(sys.argv[2])
repo = base / "repo"
remote = base / "origin.git"
repo.mkdir(parents=True)

def git(cwd: pathlib.Path, *args: str) -> str:
    return subprocess.check_output(["git", "-C", str(cwd), *args], text=True).strip()

def commit(msg: str) -> str:
    git(repo, "add", "-A")
    git(repo, "commit", "-q", "-m", msg)
    return git(repo, "rev-parse", "HEAD")

def check(cwd: pathlib.Path, sha: str, *extra: str) -> dict[str, object]:
    proc = subprocess.run(
        [sys.executable, meta, "check-superseded", "--root", str(cwd), "--sha", sha, *extra],
        text=True,
        capture_output=True,
    )
    assert proc.returncode == 0, proc.stderr
    return json.loads(proc.stdout)

git(repo, "init", "-q", "-b", "main")
git(repo, "config", "user.name", "Test")
git(repo, "config", "user.email", "test@example.com")
(repo / "Cargo.toml").write_text('[workspace.package]\nversion = "0.0.1"\n', encoding="utf-8")
(repo / "clients/mobile/ios/Config").mkdir(parents=True)
(repo / "clients/mobile/ios/Config/Signing.xcconfig").write_text("MARKETING_VERSION = 0.0.1\n", encoding="utf-8")
(repo / "clients/mobile/ios/App").mkdir(parents=True)
(repo / "clients/mobile/ios/App/Main.swift").write_text("let v = 1\n", encoding="utf-8")
c0 = commit("native 1")

r = check(repo, c0, "--no-fetch", "--ref", c0)
assert r["superseded"] is False and r["reason"] == "at-head", r

# Newer non-mobile + lockstep version bump does NOT supersede.
(repo / "Cargo.toml").write_text('[workspace.package]\nversion = "0.0.2"\n', encoding="utf-8")
(repo / "clients/mobile/ios/Config/Signing.xcconfig").write_text("MARKETING_VERSION = 0.0.2\n", encoding="utf-8")
(repo / "imp/src").mkdir(parents=True)
(repo / "imp/src/lib.rs").write_text("pub fn x() {}\n", encoding="utf-8")
c_imp = commit("imp only")
r = check(repo, c0, "--no-fetch", "--ref", c_imp)
assert r["superseded"] is False and r["reason"] == "no-newer-ios-change", r

# Newer ui-only + packages/insights/package.toml do NOT supersede.
(repo / "clients/web/components").mkdir(parents=True)
(repo / "clients/web/components/button.ts").write_text("export const b = 1;\n", encoding="utf-8")
(repo / "packages/insights").mkdir(parents=True)
(repo / "packages/insights/package.toml").write_text('name = "insights"\n', encoding="utf-8")
c_ui = commit("ui + insights metadata")
r = check(repo, c0, "--no-fetch", "--ref", c_ui)
assert r["superseded"] is False and r["reason"] == "no-newer-ios-change", r

# Seed bare remote + shallow --depth=1 clone at c_ui before pushing native 2.
subprocess.check_call(["git", "init", "-q", "--bare", str(remote)])
git(repo, "remote", "add", "origin", remote.as_uri())
git(repo, "push", "-q", "origin", "main")
shallow = base / "shallow"
subprocess.check_call(["git", "clone", "-q", "--depth=1", "--branch", "main", remote.as_uri(), str(shallow)])

# Newer native-iOS commit DOES supersede (and writes --github-output).
(repo / "clients/mobile/ios/App/Main.swift").write_text("let v = 2\n", encoding="utf-8")
c_ios2 = commit("native 2")
gh_out = base / "sup.out"
r = check(repo, c0, "--no-fetch", "--ref", c_ios2, "--github-output", str(gh_out))
assert r["superseded"] is True and r["reason"] == "newer-ios-commit" and r["matched_ios_count"] == 1, r
out_txt = gh_out.read_text(encoding="utf-8")
assert "superseded=true\n" in out_txt and f"head_sha={c_ios2}\n" in out_txt, out_txt

# Shallow clone fetches origin refs/heads/main and detects superseding commit.
git(repo, "push", "-q", "origin", "main")
r = check(shallow, c_ui, "--ref", "refs/heads/main")
assert r["superseded"] is True and r["reason"] == "newer-ios-commit", r

# Missing remote fails open.
r = check(shallow, c_ui, "--remote", "nonexistent", "--ref", "refs/heads/main")
assert r["superseded"] is False and r["reason"] == "fetch-failed", r

# Reverted native-iOS change does NOT supersede.
(repo / "clients/mobile/ios/App/Main.swift").write_text("let v = 1\n", encoding="utf-8")
c_rev = commit("revert native 2")
r = check(repo, c0, "--no-fetch", "--ref", c_rev)
assert r["superseded"] is False and r["reason"] == "no-newer-ios-change", r

# Skip-CI markers fail open so a skipped push never drops the prior native build.
for idx, marker in enumerate(("[skip ci]", "skip-checks: true")):
    git(repo, "reset", "-q", "--hard", c_ui)
    (repo / "clients/mobile/ios/App/Main.swift").write_text(f"let v = {10 + idx}\n", encoding="utf-8")
    c_skip = commit(f"native skip {marker}")
    r = check(repo, c_ui, "--no-fetch", "--ref", c_skip)
    assert r["superseded"] is False and r["reason"] == "skip-ci-in-range", (marker, r)

# Non-ancestor (force-push / orphan) fails open.
tree = git(repo, "write-tree")
orphan = git(repo, "commit-tree", tree, "-m", "orphan native")
r = check(repo, c_ui, "--no-fetch", "--ref", orphan)
assert r["superseded"] is False and r["reason"] == "not-ancestor", r
PY
pass "check-superseded: at-head, non-mobile/ui-only, native-ios, shallow fetch, revert, skip-ci, non-ancestor, fetch-failed"

# rust-cache-key: version-normalized scoping + bundle.rs self-containment guard.
"${PYTHON_BIN}" - "${RELEASE_META}" "${WORK_DIR}/cache_key" "${REPO_ROOT}" <<'PY'
import pathlib, re, subprocess, sys

meta = sys.argv[1]
fx = pathlib.Path(sys.argv[2])
live_root = pathlib.Path(sys.argv[3])
scopes = ("ios-lib-deps", "deps", "bundle-tool", "demo-tool")
hex64 = re.compile(r"^[0-9a-f]{64}$")

def keys(root: pathlib.Path) -> dict[str, str]:
    out = {}
    for sc in scopes:
        val = subprocess.check_output(
            [sys.executable, meta, "rust-cache-key", "--root", str(root), "--scope", sc],
            text=True,
        ).strip()
        assert hex64.fullmatch(val), (sc, val)
        out[sc] = val
    return out

def write(rel: str, content: str) -> None:
    p = fx / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(content, encoding="utf-8")

write("Cargo.toml", '[workspace.package]\nversion = "0.0.10"\n')
write("clients/mobile/rust/Cargo.toml", '[workspace.package]\nversion = "0.0.10"\n[dependencies]\nsha2 = "0.10"\n')
write("core/Cargo.toml", '[package]\nname = "impromptu_core"\n')
write("core/src/lib.rs", "pub fn c() {}\n")
write("clients/mobile/rust/src/bundle.rs", "pub fn verify() {}\n")
write("clients/mobile/rust/src/lib.rs", "pub mod bundle;\n")
write("clients/mobile/rust/src/bin/imp_mobile_demo.rs", "fn main() {}\n")
write("packages/agents/Cargo.toml", '[package]\nname = "impromptu_agents"\n')
write("packages/agents/src/lib.rs", "pub fn a() {}\n")
write("clients/web/components/button.ts", "export const b = 1;\n")

k0 = keys(fx)
assert len(set(k0.values())) == 4, k0

# Lockstep version bump + pure UI edits preserve every single cache key.
write("Cargo.toml", '[workspace.package]\nversion = "0.0.11"\n')
write("clients/mobile/rust/Cargo.toml", '[workspace.package]\nversion = "0.0.11"\n[dependencies]\nsha2 = "0.10"\n')
write("clients/web/components/button.ts", "export const b = 2;\n")
write("packages/workbench/ui/shell.ts", "export const s = 2;\n")
k1 = keys(fx)
assert k1 == k0, (k0, k1)

# Package Rust source edit changes only demo-tool.
write("packages/agents/src/lib.rs", "pub fn a() -> u8 { 2 }\n")
k2 = keys(fx)
assert {s for s in scopes if k2[s] != k1[s]} == {"demo-tool"}, (k1, k2)

# Package Cargo.toml edit changes deps + demo-tool only.
write("packages/agents/Cargo.toml", '[package]\nname = "impromptu_agents"\n[dependencies]\nhex = "0.4"\n')
k3 = keys(fx)
assert {s for s in scopes if k3[s] != k2[s]} == {"deps", "demo-tool"}, (k2, k3)

# bundle.rs edit changes bundle-tool + demo-tool only.
write("clients/mobile/rust/src/bundle.rs", "pub fn verify() -> bool { true }\n")
k4 = keys(fx)
assert {s for s in scopes if k4[s] != k3[s]} == {"bundle-tool", "demo-tool"}, (k3, k4)

# clients/mobile/rust/Cargo.toml dependency edit invalidates all 4 scopes.
write("clients/mobile/rust/Cargo.toml", '[workspace.package]\nversion = "0.0.11"\n[dependencies]\nsha2 = "0.11"\n')
k5 = keys(fx)
assert {s for s in scopes if k5[s] != k4[s]} == set(scopes), (k4, k5)

# Live repo keys succeed, and bundle.rs stays free of internal crate/env/include
# deps so the bundle-tool cache key cannot silently go stale.
live_keys = keys(live_root)
assert len(set(live_keys.values())) == 4, live_keys
bundle_rs = (live_root / "clients/mobile/rust/src/bundle.rs").read_text(encoding="utf-8")
for forbidden in ("crate::", "super::", "impromptu_", "include_str!", "include_bytes!", "env!"):
    assert forbidden not in bundle_rs, f"clients/mobile/rust/src/bundle.rs references {forbidden}; widen bundle-tool scope"
PY
pass "rust-cache-key: version-normalized across all 4 scopes + live bundle.rs isolation guard"

echo "=== [mobile_release_test] ${PASS_COUNT} passed, ${FAIL_COUNT} failed ==="
if (( FAIL_COUNT > 0 )); then
  exit 1
fi
