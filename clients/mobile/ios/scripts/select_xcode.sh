#!/usr/bin/env bash
# Select and/or verify an Xcode 27+ toolchain with the iOS 27+ SDK (required by
# App Store Connect starting April 2027; ITMS-90725).
#
# Compatible with stock macOS Bash 3.2+ and Linux Bash.
#
# Selection resolves symlinks before classifying bundles so runner aliases such
# as Xcode_27.3.app -> Xcode_27.3_Release_Candidate.app or Xcode_27.3_beta.app
# never outrank a stable Xcode 27+ release. Preference order (highest version
# first within each tier, sorted with sort -V):
#   1. Stable releases (Xcode_<major>[.<minor>[.<patch>]].app or Xcode.app,
#      excluding bundles whose LicenseInfo.plist reports a beta licenseType)
#   2. Release Candidates (only when no stable Xcode 27+ bundle exists)
#   3. Betas / other prereleases (only when no stable or RC 27+ bundle exists)
set -euo pipefail
set +x

readonly MIN_XCODE_MAJOR=27
readonly MIN_IOS_SDK_MAJOR=27

APPS_DIR="/Applications"
CHECK_ONLY=0
DO_XCODE_SELECT=0
GITHUB_ENV_FILE=""

usage() {
  cat <<EOF
Usage: clients/mobile/ios/scripts/select_xcode.sh [options]

Select the newest stable Xcode ${MIN_XCODE_MAJOR}+ bundle (falling back to RC, then beta,
only if no stable ${MIN_XCODE_MAJOR}+ bundle is installed) and verify fail-closed that
both Xcode and the iphoneos SDK are major version >= ${MIN_IOS_SDK_MAJOR}.

Options:
  --check-only         Verify the currently active toolchain without scanning or switching
  --apps-dir <DIR>     Directory containing Xcode*.app bundles (default: /Applications)
  --xcode-select       Switch the system developer dir via xcode-select -s after verification
  --github-env <FILE>  Append DEVELOPER_DIR=<path> to <FILE> after verification
  -h, --help           Show this help text
EOF
}

require_value() {
  local flag="$1" count="$2" val="${3:-}"
  if [[ "${count}" -lt 2 || -z "${val}" ]]; then
    printf 'error: %s requires a non-empty value.\n' "${flag}" >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --check-only)
      CHECK_ONLY=1
      shift
      ;;
    --apps-dir)
      require_value "$1" "$#" "${2:-}"
      APPS_DIR="$2"
      shift 2
      ;;
    --xcode-select)
      DO_XCODE_SELECT=1
      shift
      ;;
    --github-env)
      require_value "$1" "$#" "${2:-}"
      GITHUB_ENV_FILE="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      printf 'error: unknown option: %s (pass --help for usage).\n' "$1" >&2
      exit 2
      ;;
  esac
done

if [[ "${CHECK_ONLY}" == "1" && ( "${DO_XCODE_SELECT}" == "1" || -n "${GITHUB_ENV_FILE}" ) ]]; then
  echo "error: --check-only cannot be combined with --xcode-select or --github-env." >&2
  exit 2
fi

if ! command -v xcodebuild >/dev/null 2>&1; then
  printf 'error: xcodebuild is required (run on macOS with Xcode %d+ and the iOS %d+ SDK; App Store Connect ITMS-90725).\n' \
    "${MIN_XCODE_MAJOR}" "${MIN_IOS_SDK_MAJOR}" >&2
  exit 1
fi

TMP_BASE="${TMPDIR:-/tmp}"
TMP_BASE="${TMP_BASE%/}"
if [[ -z "${TMP_BASE}" ]]; then
  TMP_BASE="/tmp"
fi
WORK_DIR="$(mktemp -d "${TMP_BASE}/impromptu-xcode.XXXXXX")"
cleanup() {
  rm -rf "${WORK_DIR}"
}
trap cleanup EXIT INT TERM

print_toolchain_diagnostics() {
  local xc_rc="$1" xc_out="$2" xc_err="$3" sdk_rc="$4" sdk_out="$5" sdk_err="$6"
  local active_dir="${DEVELOPER_DIR:-}"
  if [[ -z "${active_dir}" ]] && command -v xcode-select >/dev/null 2>&1; then
    active_dir="$(xcode-select -p 2>/dev/null || true)"
  fi
  printf '  developer dir: %s\n' "${active_dir:-<unset>}" >&2
  printf '  xcodebuild -version (exit %d):\n' "${xc_rc}" >&2
  if [[ -s "${xc_out}" ]]; then
    head -n 10 "${xc_out}" | tr -d '\r' | sed 's/^/    /' >&2
  else
    echo "    <empty>" >&2
  fi
  if [[ -s "${xc_err}" ]]; then
    head -n 10 "${xc_err}" | tr -d '\r' | sed 's/^/    [stderr] /' >&2
  fi
  printf '  xcodebuild -sdk iphoneos -version SDKVersion (exit %d):\n' "${sdk_rc}" >&2
  if [[ -s "${sdk_out}" ]]; then
    head -n 5 "${sdk_out}" | tr -d '\r' | sed 's/^/    /' >&2
  else
    echo "    <empty>" >&2
  fi
  if [[ -s "${sdk_err}" ]]; then
    head -n 10 "${sdk_err}" | tr -d '\r' | sed 's/^/    [stderr] /' >&2
  fi
}

verify_toolchain() {
  local xc_out="${WORK_DIR}/xc.out"
  local xc_err="${WORK_DIR}/xc.err"
  local sdk_out="${WORK_DIR}/sdk.out"
  local sdk_err="${WORK_DIR}/sdk.err"
  local xc_rc=0 sdk_rc=0

  xcodebuild -version >"${xc_out}" 2>"${xc_err}" || xc_rc=$?
  xcodebuild -sdk iphoneos -version SDKVersion >"${sdk_out}" 2>"${sdk_err}" || sdk_rc=$?

  local xc_line xc_build sdk_line
  xc_line="$(head -n 1 "${xc_out}" | tr -d '\r')"
  xc_build="$(sed -n '2p' "${xc_out}" | tr -d '\r')"
  sdk_line="$(head -n 1 "${sdk_out}" | tr -d '\r' | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"

  local xc_re='^Xcode[[:space:]]+([0-9]{1,6})(\.[0-9]{1,6})*([[:space:]]|$)'
  local sdk_re='^([0-9]{1,6})(\.[0-9]{1,6})*$'
  local xc_major="" sdk_major=""
  local reason=""

  if [[ "${xc_rc}" -ne 0 || ! "${xc_line}" =~ ${xc_re} ]]; then
    reason="could not determine Xcode version from 'xcodebuild -version'"
  else
    xc_major="${BASH_REMATCH[1]}"
    if (( 10#${xc_major} < MIN_XCODE_MAJOR )); then
      reason="found ${xc_line}, iphoneos SDK ${sdk_line:-<unknown>}"
    fi
  fi

  if [[ -z "${reason}" ]]; then
    if [[ "${sdk_rc}" -ne 0 || ! "${sdk_line}" =~ ${sdk_re} ]]; then
      reason="could not determine iphoneos SDK version (got '${sdk_line:-<empty>}')"
    else
      sdk_major="${BASH_REMATCH[1]}"
      if (( 10#${sdk_major} < MIN_IOS_SDK_MAJOR )); then
        reason="found ${xc_line}, iphoneos SDK ${sdk_line}"
      fi
    fi
  fi

  if [[ -n "${reason}" ]]; then
    printf 'error: App Store Connect requires Xcode %d or later and the iOS %d SDK or later (ITMS-90725); %s.\n' \
      "${MIN_XCODE_MAJOR}" "${MIN_IOS_SDK_MAJOR}" "${reason}" >&2
    print_toolchain_diagnostics "${xc_rc}" "${xc_out}" "${xc_err}" "${sdk_rc}" "${sdk_out}" "${sdk_err}"
    return 1
  fi

  if [[ -n "${xc_build}" ]]; then
    printf '[xcode] Verified %s (%s), iphoneos SDK %s (minimum: Xcode %d / iOS %d SDK).\n' \
      "${xc_line}" "${xc_build}" "${sdk_line}" "${MIN_XCODE_MAJOR}" "${MIN_IOS_SDK_MAJOR}"
  else
    printf '[xcode] Verified %s, iphoneos SDK %s (minimum: Xcode %d / iOS %d SDK).\n' \
      "${xc_line}" "${sdk_line}" "${MIN_XCODE_MAJOR}" "${MIN_IOS_SDK_MAJOR}"
  fi
}

if [[ "${CHECK_ONLY}" == "1" ]]; then
  verify_toolchain
  exit 0
fi

is_beta_license() {
  local plist="$1/Contents/Resources/LicenseInfo.plist"
  [[ -f "${plist}" ]] || return 1
  local license_type=""
  if command -v python3 >/dev/null 2>&1; then
    license_type="$(python3 -c 'import pathlib, plistlib, sys; d = plistlib.loads(pathlib.Path(sys.argv[1]).read_bytes()); print(str(d.get("licenseType", "")).strip().lower())' "${plist}" 2>/dev/null || true)"
  elif command -v defaults >/dev/null 2>&1; then
    license_type="$(defaults read "${plist}" licenseType 2>/dev/null | tr '[:upper:]' '[:lower:]' || true)"
  fi
  case "${license_type}" in
    *beta*) return 0 ;;
    *) return 1 ;;
  esac
}

list_installed_bundles() {
  printf '  installed Xcode bundles in %s:\n' "${APPS_DIR}" >&2
  local found=0 cand target
  if [[ -d "${APPS_DIR}" ]]; then
    for cand in "${APPS_DIR}"/Xcode*.app; do
      [[ -e "${cand}" || -L "${cand}" ]] || continue
      found=1
      if [[ -L "${cand}" ]]; then
        target="$(readlink "${cand}" 2>/dev/null || echo '<unreadable>')"
        printf '    %s -> %s\n' "${cand}" "${target}" >&2
      else
        printf '    %s\n' "${cand}" >&2
      fi
    done
  fi
  if [[ "${found}" == "0" ]]; then
    echo "    <none>" >&2
  fi
}

SEEN_FILE="${WORK_DIR}/seen.txt"
STABLE_FILE="${WORK_DIR}/stable.txt"
RC_FILE="${WORK_DIR}/rc.txt"
BETA_FILE="${WORK_DIR}/beta.txt"
: > "${SEEN_FILE}"
: > "${STABLE_FILE}"
: > "${RC_FILE}"
: > "${BETA_FILE}"

stable_re='^Xcode_([0-9]{1,6})(\.([0-9]{1,6}))?(\.([0-9]{1,6}))?\.app$'
pre_re='^Xcode_([0-9]{1,6})(\.([0-9]{1,6}))?(\.([0-9]{1,6}))?[-_](.+)\.app$'
rc_re='^(rc|release[-_]?candidate)([-_.]?([0-9]{1,6}))?$'
num_re='([0-9]{1,6})$'
probe_re='^Xcode[[:space:]]+([0-9]{1,6})(\.([0-9]{1,6}))?(\.([0-9]{1,6}))?([[:space:]]|$)'

if [[ -d "${APPS_DIR}" ]]; then
  for cand in "${APPS_DIR}"/Xcode*.app; do
    [[ -d "${cand}/Contents/Developer" ]] || continue
    real_app="$(cd -P -- "${cand}" 2>/dev/null && pwd)" || continue
    case "${real_app}" in
      *$'\n'*|*$'\r'*|*$'\t'*) continue ;;
    esac
    if grep -Fxq -- "${real_app}" "${SEEN_FILE}"; then
      continue
    fi
    printf '%s\n' "${real_app}" >> "${SEEN_FILE}"

    real_base="$(basename "${real_app}")"
    if [[ "${real_base}" =~ ${stable_re} ]]; then
      maj=$((10#${BASH_REMATCH[1]}))
      min=$((10#${BASH_REMATCH[3]:-0}))
      pat=$((10#${BASH_REMATCH[5]:-0}))
      if (( maj < MIN_XCODE_MAJOR )); then
        continue
      fi
      if is_beta_license "${real_app}"; then
        printf '%d.%d.%d.0\t%s\n' "${maj}" "${min}" "${pat}" "${real_app}" >> "${BETA_FILE}"
      else
        printf '%d.%d.%d\t%s\n' "${maj}" "${min}" "${pat}" "${real_app}" >> "${STABLE_FILE}"
      fi
    elif [[ "${real_base}" =~ ${pre_re} ]]; then
      maj=$((10#${BASH_REMATCH[1]}))
      min=$((10#${BASH_REMATCH[3]:-0}))
      pat=$((10#${BASH_REMATCH[5]:-0}))
      suffix_lc="$(printf '%s' "${BASH_REMATCH[6]}" | tr '[:upper:]' '[:lower:]')"
      if (( maj < MIN_XCODE_MAJOR )); then
        continue
      fi
      if [[ "${suffix_lc}" =~ ${rc_re} ]] && ! is_beta_license "${real_app}"; then
        num=$((10#${BASH_REMATCH[3]:-0}))
        printf '%d.%d.%d.%d\t%s\n' "${maj}" "${min}" "${pat}" "${num}" "${real_app}" >> "${RC_FILE}"
      else
        num=0
        if [[ "${suffix_lc}" =~ ${num_re} ]]; then
          num=$((10#${BASH_REMATCH[1]}))
        fi
        printf '%d.%d.%d.%d\t%s\n' "${maj}" "${min}" "${pat}" "${num}" "${real_app}" >> "${BETA_FILE}"
      fi
    elif [[ "${real_base}" == "Xcode.app" || "${real_base}" == "Xcode-beta.app" ]]; then
      probe_out="${WORK_DIR}/probe.out"
      if ! DEVELOPER_DIR="${real_app}/Contents/Developer" xcodebuild -version >"${probe_out}" 2>/dev/null; then
        continue
      fi
      probe_line="$(head -n 1 "${probe_out}" | tr -d '\r')"
      if [[ ! "${probe_line}" =~ ${probe_re} ]]; then
        continue
      fi
      maj=$((10#${BASH_REMATCH[1]}))
      min=$((10#${BASH_REMATCH[3]:-0}))
      pat=$((10#${BASH_REMATCH[5]:-0}))
      if (( maj < MIN_XCODE_MAJOR )); then
        continue
      fi
      if [[ "${real_base}" == "Xcode-beta.app" ]] || is_beta_license "${real_app}"; then
        printf '%d.%d.%d.0\t%s\n' "${maj}" "${min}" "${pat}" "${real_app}" >> "${BETA_FILE}"
      else
        printf '%d.%d.%d\t%s\n' "${maj}" "${min}" "${pat}" "${real_app}" >> "${STABLE_FILE}"
      fi
    fi
  done
fi

selected_app=""
selected_tier=""
if [[ -s "${STABLE_FILE}" ]]; then
  selected_app="$(LC_ALL=C sort -V "${STABLE_FILE}" | tail -n 1 | cut -f2-)"
  selected_tier="stable"
elif [[ -s "${RC_FILE}" ]]; then
  selected_app="$(LC_ALL=C sort -V "${RC_FILE}" | tail -n 1 | cut -f2-)"
  selected_tier="release-candidate"
elif [[ -s "${BETA_FILE}" ]]; then
  selected_app="$(LC_ALL=C sort -V "${BETA_FILE}" | tail -n 1 | cut -f2-)"
  selected_tier="prerelease"
fi

if [[ -z "${selected_app}" ]]; then
  printf 'error: no Xcode %d+ bundle found in %s (App Store Connect requires Xcode %d+ and the iOS %d SDK or later; ITMS-90725).\n' \
    "${MIN_XCODE_MAJOR}" "${APPS_DIR}" "${MIN_XCODE_MAJOR}" "${MIN_IOS_SDK_MAJOR}" >&2
  list_installed_bundles
  diag_xc_rc=0
  diag_sdk_rc=0
  xcodebuild -version >"${WORK_DIR}/xc.out" 2>"${WORK_DIR}/xc.err" || diag_xc_rc=$?
  xcodebuild -sdk iphoneos -version SDKVersion >"${WORK_DIR}/sdk.out" 2>"${WORK_DIR}/sdk.err" || diag_sdk_rc=$?
  print_toolchain_diagnostics "${diag_xc_rc}" "${WORK_DIR}/xc.out" "${WORK_DIR}/xc.err" \
    "${diag_sdk_rc}" "${WORK_DIR}/sdk.out" "${WORK_DIR}/sdk.err"
  exit 1
fi

if [[ "${selected_tier}" != "stable" ]]; then
  printf 'warning: no stable Xcode %d+ bundle found in %s; falling back to %s bundle %s.\n' \
    "${MIN_XCODE_MAJOR}" "${APPS_DIR}" "${selected_tier}" "${selected_app}" >&2
fi

dev_dir="${selected_app}/Contents/Developer"
export DEVELOPER_DIR="${dev_dir}"
printf '[xcode] Selected %s (%s).\n' "${selected_app}" "${selected_tier}"
verify_toolchain

if [[ "${DO_XCODE_SELECT}" == "1" ]]; then
  current_dir=""
  if command -v xcode-select >/dev/null 2>&1; then
    # Unset DEVELOPER_DIR so xcode-select -p reports the system selection, not our export above.
    raw_current="$(env -u DEVELOPER_DIR xcode-select -p 2>/dev/null || true)"
    if [[ -n "${raw_current}" && -d "${raw_current}" ]]; then
      current_dir="$(cd -P -- "${raw_current}" 2>/dev/null && pwd || true)"
    fi
  fi
  if [[ "${current_dir}" != "${dev_dir}" ]]; then
    if [[ "$(id -u)" == "0" ]]; then
      xcode-select -s "${dev_dir}"
    else
      sudo -n xcode-select -s "${dev_dir}"
    fi
  fi
fi

if [[ -n "${GITHUB_ENV_FILE}" ]]; then
  printf 'DEVELOPER_DIR=%s\n' "${dev_dir}" >> "${GITHUB_ENV_FILE}"
fi
