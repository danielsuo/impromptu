#!/usr/bin/env bash
# shellcheck disable=SC2002  # Intentional `cat | sh` pipes keep stdin non-seekable like `curl | sh`.
# Hermetic end-to-end tests for root install.sh and .github/workflows/release.yml.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
INSTALL_SH="${ROOT}/install.sh"
RELEASE_YML="${ROOT}/.github/workflows/release.yml"
CACHE_WARM_YML="${ROOT}/.github/workflows/release-cache-warm.yml"

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/imp_test_install.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0
POSIX_SH="$(command -v dash || command -v sh)"
TARGETS=(
  aarch64-apple-darwin
  aarch64-unknown-linux-gnu
  x86_64-apple-darwin
  x86_64-unknown-linux-gnu
)

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf '  ✓ %s\n' "$1"
}

fail() {
  printf '  ✗ FAIL: %s\n' "$1" >&2
  exit 1
}

assert_eq() {
  local label="$1" expected="$2" actual="$3"
  if [[ "${actual}" != "${expected}" ]]; then
    fail "${label}: expected '${expected}', got '${actual}'"
  fi
}

assert_contains() {
  local label="$1" needle="$2" haystack="$3"
  if [[ "${haystack}" != *"${needle}"* ]]; then
    fail "${label}: missing '${needle}' in output:\n${haystack}"
  fi
}

assert_not_contains() {
  local label="$1" needle="$2" haystack="$3"
  if [[ "${haystack}" == *"${needle}"* ]]; then
    fail "${label}: unexpectedly found '${needle}' in output:\n${haystack}"
  fi
}

sha256_line() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file}"
  else
    shasum -a 256 "${file}"
  fi
}

make_release() {
  local rel_root="$1" tag="$2" mark_latest="${3:-0}" mode="${4:-ok}"
  local dl_dir="${rel_root}/download/${tag}"
  local stage="${TMP_ROOT}/stage_${tag}_${mode}_$$"
  rm -rf "${dl_dir}" "${stage}"
  mkdir -p "${dl_dir}" "${stage}"

  local target pkg
  for target in "${TARGETS[@]}"; do
    pkg="imp-${tag}-${target}"
    mkdir -p "${stage}/${pkg}/bin"
    if [[ "${mode}" == "symlink" ]]; then
      ln -s /bin/sh "${stage}/${pkg}/bin/imp"
    elif [[ "${mode}" == "broken" ]]; then
      printf '#!/bin/sh\necho "GLIBC_9.99 not found" >&2\nexit 127\n' > "${stage}/${pkg}/bin/imp"
      chmod 0755 "${stage}/${pkg}/bin/imp"
    elif [[ "${mode}" == "setup" || "${mode}" == "setup_legacy" ]]; then
      local guided_flag=""
      if [[ "${mode}" == "setup" ]]; then
        guided_flag="--setup"
      fi
      cat > "${stage}/${pkg}/bin/imp" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
  printf 'imp %s (%s)\n' '${tag#v}' '${target}'
  exit 0
fi
if [ "\${1:-}" = "up" ] && [ "\${2:-}" = "--help" ]; then
  printf 'Usage: imp up [OPTIONS]\n  --service\n  --tailscale\n  %s\n' '${guided_flag}'
  exit 0
fi
if [ "\${1:-}" = "up" ] && [ "\${2:-}" = "--init-only" ] && [ "\${3:-}" = "--dry-run" ]; then
  exit 0
fi
if [ "\${1:-}" = "up" ] && [ "\${2:-}" = "--init-only" ]; then
  [ -n "\${IMP_TEST_SETUP_LOG:-}" ] && printf '%s\n' "\$*" >> "\${IMP_TEST_SETUP_LOG}"
  if [ -n "\${XDG_CONFIG_HOME:-}" ]; then
    cfg_base="\${XDG_CONFIG_HOME}"
  elif [ "\$(uname -s)" = "Darwin" ]; then
    cfg_base="\${HOME}/Library/Application Support"
  else
    cfg_base="\${HOME}/.config"
  fi
  mkdir -p "\${cfg_base}/impromptu"
  if [ ! -e "\${cfg_base}/impromptu/config.toml" ] && [ ! -L "\${cfg_base}/impromptu/config.toml" ]; then
    printf '[ui]\nport = 7700\n' > "\${cfg_base}/impromptu/config.toml"
  fi
  exit 0
fi
if [ "\${1:-}" = "up" ] && [ "\${2:-}" = "--tailscale" ] && [ -n "\${IMP_TEST_TS_MODE:-}" ]; then
  [ -n "\${IMP_TEST_SETUP_LOG:-}" ] && printf '%s\n' "\$*" >> "\${IMP_TEST_SETUP_LOG}"
  if ! command -v tailscale >/dev/null 2>&1; then
    printf 'error: tailscale CLI not found in PATH\n' >&2
    exit 1
  fi
  ts_hp=443
  prev=""
  for arg in "\$@"; do
    if [ "\${prev}" = "--https-port" ]; then
      ts_hp="\${arg}"
    fi
    prev="\${arg}"
  done
  case "\${IMP_TEST_TS_MODE}" in
    ok)
      if [ -n "\${IMP_TEST_TS_SERVING:-}" ] && [ -f "\${IMP_TEST_TS_SERVING}" ]; then
        :
      else
        tailscale serve --bg "--https=\${ts_hp}" http://127.0.0.1:7700
        [ -n "\${IMP_TEST_TS_SERVING:-}" ] && printf '%s\n' "\${ts_hp}" > "\${IMP_TEST_TS_SERVING}"
      fi
      ts_url="https://dashbox.tail77.ts.net"
      [ "\${ts_hp}" != "443" ] && ts_url="\${ts_url}:\${ts_hp}"
      printf '[imp-setup] Tailscale HTTPS enabled: %s -> http://127.0.0.1:7700\n' "\${ts_url}"
      exit 0
      ;;
    conflict)
      printf "error: Tailscale Serve https:%s/ is already mapped to 'http://127.0.0.1:8080'.\n" "\${ts_hp}" >&2
      exit 1
      ;;
    no_https)
      printf 'error: MagicDNS is disabled on this tailnet. Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.\n' >&2
      exit 1
      ;;
    no_operator)
      printf 'error: tailscale serve failed (Access denied: serve config denied; operator required).\n' >&2
      exit 1
      ;;
  esac
fi
if [ "\${1:-}" = "up" ] && [ "\${2:-}" = "--setup" ] && [ "\$#" -eq 2 ]; then
  if [ -z '${guided_flag}' ]; then
    [ -n "\${IMP_TEST_SETUP_LOG:-}" ] && printf 'setup\n' >> "\${IMP_TEST_SETUP_LOG}"
    printf 'error: subcommand required\n' >&2
    exit 2
  fi
  stdin_tty=0
  [ -t 0 ] && stdin_tty=1
  tmp_empty=0
  [ -z "\$(ls -A "\${TMPDIR}")" ] && tmp_empty=1
  line=""
  if [ "\${IMP_TEST_SETUP_READ:-0}" = "1" ]; then
    printf 'SETUP_PROMPT\n'
    IFS= read -r line || true
  fi
  if [ "\${IMP_TEST_SETUP_WAIT_INT:-0}" = "1" ]; then
    printf 'SETUP_WAIT_INT\n'
    exec sleep 30
  fi
  [ -n "\${IMP_TEST_SETUP_LOG:-}" ] && printf 'setup stdin_tty=%s tmp_empty=%s input=%s\n' "\${stdin_tty}" "\${tmp_empty}" "\${line}" >> "\${IMP_TEST_SETUP_LOG}"
  exit "\${IMP_TEST_SETUP_RC:-0}"
fi
[ -n "\${IMP_TEST_SETUP_LOG:-}" ] && printf '%s\n' "\$*" >> "\${IMP_TEST_SETUP_LOG}"
exit 0
EOF
      chmod 0755 "${stage}/${pkg}/bin/imp"
    else
      cat > "${stage}/${pkg}/bin/imp" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
  printf 'imp %s (%s)\n' '${tag#v}' '${target}'
  exit 0
fi
if [ "\${1:-}" = "--sleep" ]; then
  exec sleep 30
fi
exit 0
EOF
      chmod 0755 "${stage}/${pkg}/bin/imp"
    fi
    printf '# README\n' > "${stage}/${pkg}/README.md"
    printf 'MIT\n' > "${stage}/${pkg}/LICENSE"
    printf 'version=%s\ntarget=%s\ncommit=deadbeef\n' "${tag}" "${target}" > "${stage}/${pkg}/BUILD_INFO"
    (cd "${stage}" && tar -czf "${dl_dir}/${pkg}.tar.gz" "${pkg}")
  done

  cp "${INSTALL_SH}" "${dl_dir}/install.sh"
  (
    cd "${dl_dir}"
    : > SHA256SUMS
    for target in "${TARGETS[@]}"; do
      sha256_line "imp-${tag}-${target}.tar.gz" >> SHA256SUMS
    done
    sha256_line "install.sh" >> SHA256SUMS
  )

  if [[ "${mark_latest}" == "1" ]]; then
    rm -rf "${rel_root}/latest/download"
    mkdir -p "${rel_root}/latest/download"
    cp "${dl_dir}/SHA256SUMS" "${dl_dir}/install.sh" "${rel_root}/latest/download/"
  fi
  rm -rf "${stage}"
}

make_uname_shim() {
  local dir="$1" os="$2" arch="$3" rosetta="${4:-0}"
  mkdir -p "${dir}"
  cat > "${dir}/uname" <<EOF
#!/bin/sh
case "\${1:-}" in
  -s) printf '%s\n' '${os}' ;;
  -m) printf '%s\n' '${arch}' ;;
  *) printf '%s\n' '${os}' ;;
esac
EOF
  cat > "${dir}/sysctl" <<EOF
#!/bin/sh
if [ "\${1:-}" = "-in" ] && [ "\${2:-}" = "sysctl.proc_translated" ]; then
  printf '%s\n' '${rosetta}'
  exit 0
fi
exit 1
EOF
  chmod 0755 "${dir}/uname" "${dir}/sysctl"
}

link_minimal_tools() {
  local dir="$1"
  shift
  mkdir -p "${dir}"
  local tool src
  for tool in "$@"; do
    src="$(command -v "${tool}" || true)"
    if [[ -n "${src}" ]]; then
      ln -sf "${src}" "${dir}/${tool}"
    fi
  done
}

echo "=== [test_install] Testing install.sh (shell=${POSIX_SH}) & release.yml ==="

# 1. Executable bit, POSIX syntax, and truncated-pipe safety.
[[ -x "${INSTALL_SH}" ]] || fail "install.sh must be executable"
sh -n "${INSTALL_SH}"
"${POSIX_SH}" -n "${INSTALL_SH}"
bash --posix -n "${INSTALL_SH}"
TRUNC_HOME="${TMP_ROOT}/trunc_home"
mkdir -p "${TRUNC_HOME}"
rc=0
head -n -1 "${INSTALL_SH}" | env -i HOME="${TRUNC_HOME}" PATH="${PATH}" TMPDIR="${TMP_ROOT}" "${POSIX_SH}" >/dev/null 2>&1 || rc=$?
[[ "${rc}" -ne 0 ]] || fail "truncated install.sh must fail with syntax error"
[[ ! -e "${TRUNC_HOME}/.local" ]] || fail "truncated install.sh must not touch HOME"
pass "POSIX syntax (sh/dash/bash --posix), executable bit, and truncated-pipe guard"

# 2. Build local mock release fixtures.
REL="${TMP_ROOT}/releases"
make_release "${REL}" "v0.4.0" 0 ok
make_release "${REL}" "v0.4.1" 1 ok
make_release "${REL}" "v0.5.0-rc.1" 0 ok

# 3. Piped latest install, SHA256SUMS pass, default ~/.local/bin, PATH setup, tmp cleanup.
H1="${TMP_ROOT}/h1"
T1="${TMP_ROOT}/t1"
mkdir -p "${H1}" "${T1}"
out="$(cat "${INSTALL_SH}" | env -i \
  HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" 2>&1)"
[[ -x "${H1}/.local/bin/imp" ]] || fail "expected installed binary at ${H1}/.local/bin/imp"
assert_contains "latest version installed" "imp 0.4.1" "$("${H1}/.local/bin/imp" --version)"
assert_contains "checksum log" "Verified SHA-256 checksum" "${out}"
assert_contains "next-step command" "imp up" "${out}"
assert_eq "no leftover temp dirs" "" "$(ls -A "${T1}")"
assert_eq "no leftover staged files" "imp" "$(ls -A "${H1}/.local/bin")"
# shellcheck disable=SC2016
assert_eq "bashrc PATH added once" "1" "$(grep -Fcx 'export PATH="$HOME/.local/bin:$PATH"' "${H1}/.bashrc")"
pass "piped latest install verifies SHA256SUMS, installs to ~/.local/bin, updates PATH, cleans tmp"

# 4. Idempotent re-install + version upgrade/downgrade + atomic replacement while running.
"${H1}/.local/bin/imp" --sleep >/dev/null 2>&1 &
RUN_PID=$!
sleep 0.1
old_inode="$(stat -c '%i' "${H1}/.local/bin/imp" 2>/dev/null || stat -f '%i' "${H1}/.local/bin/imp")"
out="$(env -i \
  HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_VERSION="0.5.0-rc.1" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
new_inode="$(stat -c '%i' "${H1}/.local/bin/imp" 2>/dev/null || stat -f '%i' "${H1}/.local/bin/imp")"
kill -0 "${RUN_PID}" 2>/dev/null || fail "running imp process died during atomic upgrade"
kill "${RUN_PID}" 2>/dev/null || true
wait "${RUN_PID}" 2>/dev/null || true
[[ "${old_inode}" != "${new_inode}" ]] || fail "expected atomic rename to replace inode"
assert_contains "prerelease installed" "imp 0.5.0-rc.1" "$("${H1}/.local/bin/imp" --version)"
assert_contains "idempotent PATH message" "PATH entry already present" "${out}"
# shellcheck disable=SC2016
assert_eq "bashrc PATH still once" "1" "$(grep -Fcx 'export PATH="$HOME/.local/bin:$PATH"' "${H1}/.bashrc")"
pass "idempotent re-install, bare-semver normalization, and atomic swap while running"

# 5. Custom (relative) IMP_INSTALL_DIR, IMP_NO_MODIFY_PATH, zsh & fish profiles, already-in-PATH.
H2="${TMP_ROOT}/h2"
mkdir -p "${H2}/work"
(
  cd "${H2}/work"
  env -i HOME="${H2}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/zsh" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_VERSION="v0.4.0" \
    IMP_INSTALL_DIR="./custom bin" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${POSIX_SH}" "${INSTALL_SH}" >/dev/null 2>&1
)
[[ ! -e "${H2}/.zshrc" ]] || fail "IMP_NO_MODIFY_PATH=1 must not create .zshrc"
assert_contains "custom dir version" "imp 0.4.0" "$("${H2}/work/custom bin/imp" --version)"
(
  cd "${H2}/work"
  env -i HOME="${H2}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/zsh" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
    "${POSIX_SH}" "${INSTALL_SH}" --version v0.4.0 --install-dir "./custom bin" >/dev/null 2>&1
)
assert_contains "zsh absolute quoted PATH" "export PATH='${H2}/work/custom bin':\"\$PATH\"" "$(cat "${H2}/.zshrc")"
env -i HOME="${H2}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/usr/bin/fish" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${H2}/fishbin" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" >/dev/null 2>&1
assert_contains "fish PATH" "fish_add_path -- '${H2}/fishbin'" "$(cat "${H2}/.config/fish/config.fish")"
H2B="${TMP_ROOT}/h2b"
mkdir -p "${H2B}/inpath"
env -i HOME="${H2B}" PATH="${H2B}/inpath:${PATH}" TMPDIR="${T1}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${H2B}/inpath" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" >/dev/null 2>&1
[[ ! -e "${H2B}/.bashrc" ]] || fail "must not touch profile when install dir is already in PATH"
pass "custom IMP_INSTALL_DIR (relative + spaces), CLI flags, IMP_NO_MODIFY_PATH, zsh/fish/in-PATH"

# 6. Tampered checksum, missing checksum entry, symlink member, and broken binary leave prior imp intact.
TAMPER="${TMP_ROOT}/tamper"
cp -a "${REL}" "${TAMPER}"
for f in "${TAMPER}/download/v0.4.1/"*.tar.gz; do
  printf 'x' >> "${f}"
done
rc=0
out="$(env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${TAMPER}" IMP_VERSION="v0.4.1" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "tampered archive must be rejected"
assert_contains "checksum mismatch error" "SHA-256 checksum mismatch" "${out}"
assert_contains "prior imp preserved after tamper" "imp 0.5.0-rc.1" "$("${H1}/.local/bin/imp" --version)"
assert_eq "tmp cleaned after tamper" "" "$(ls -A "${T1}")"

: > "${TAMPER}/download/v0.4.1/SHA256SUMS"
rc=0
out="$(env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${TAMPER}" IMP_VERSION="v0.4.1" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing SHA256SUMS entry must be rejected"
assert_contains "missing entry error" "SHA256SUMS has no entry" "${out}"

make_release "${TMP_ROOT}/sym_rel" "v0.4.2" 0 symlink
rc=0
out="$(env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${TMP_ROOT}/sym_rel" IMP_VERSION="v0.4.2" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "symlink imp binary must be rejected"
assert_contains "symlink rejected error" "symlinks rejected" "${out}"

make_release "${TMP_ROOT}/bad_rel" "v0.4.3" 0 broken
rc=0
out="$(env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${TMP_ROOT}/bad_rel" IMP_VERSION="v0.4.3" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "broken imp binary must be rejected before swap"
assert_contains "broken binary error" "existing installation left untouched" "${out}"
assert_contains "prior imp preserved after broken" "imp 0.5.0-rc.1" "$("${H1}/.local/bin/imp" --version)"
assert_eq "no staged file left after broken" "imp" "$(ls -A "${H1}/.local/bin")"
pass "rejects tampered archive, empty SHA256SUMS, symlink binary, and non-runnable binary"

# 7. Missing release (no published release yet) & invalid version tags.
EMPTY_REL="${TMP_ROOT}/empty_rel"
mkdir -p "${EMPTY_REL}"
rc=0
out="$(env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${EMPTY_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing latest release must fail"
assert_contains "actionable no-release msg" "no published Impromptu release was found" "${out}"
assert_contains "mentions release workflow" "releases are published on vX.Y.Z tags" "${out}"

for bad_ver in "v0.4" "v01.2.3" "v0.4.0;id" "../v0.4.0" "v0.4.0+meta" $'v0.4.0\nv0.4.1'; do
  rc=0
  env -i HOME="${H1}" PATH="${PATH}" TMPDIR="${T1}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_VERSION="${bad_ver}" IMP_SKIP_DEPS=1 \
    "${POSIX_SH}" "${INSTALL_SH}" >/dev/null 2>&1 || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "invalid version '${bad_ver}' must be rejected"
done
pass "actionable error when no release exists and strict semver tag validation"

# 8. OS/arch mapping (including amd64, arm64, macOS Rosetta 2, and unsupported).
CASES=(
  "Linux:x86_64:0:x86_64-unknown-linux-gnu"
  "Linux:amd64:0:x86_64-unknown-linux-gnu"
  "Linux:aarch64:0:aarch64-unknown-linux-gnu"
  "Linux:arm64:0:aarch64-unknown-linux-gnu"
  "Darwin:arm64:0:aarch64-apple-darwin"
  "Darwin:x86_64:0:x86_64-apple-darwin"
  "Darwin:x86_64:1:aarch64-apple-darwin"
)
idx=0
for spec in "${CASES[@]}"; do
  idx=$((idx + 1))
  IFS=':' read -r os arch ros want <<< "${spec}"
  shim="${TMP_ROOT}/shim_${idx}"
  dest="${TMP_ROOT}/plat_${idx}"
  make_uname_shim "${shim}" "${os}" "${arch}" "${ros}"
  out="$(env -i HOME="${TMP_ROOT}/ph_${idx}" PATH="${shim}:${PATH}" TMPDIR="${T1}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${dest}" \
    IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
  assert_eq "target ${spec}" "imp 0.4.1 (${want})" "$("${dest}/imp" --version)"
  if [[ "${ros}" == "1" ]]; then
    assert_contains "rosetta notice" "Rosetta 2" "${out}"
  fi
done
for bad_spec in "FreeBSD:x86_64" "Linux:armv7l"; do
  IFS=':' read -r os arch <<< "${bad_spec}"
  shim="${TMP_ROOT}/shim_bad_${os}_${arch}"
  make_uname_shim "${shim}" "${os}" "${arch}" 0
  rc=0
  out="$(env -i HOME="${H1}" PATH="${shim}:${PATH}" TMPDIR="${T1}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
    "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "unsupported ${bad_spec} must fail"
  assert_contains "unsupported msg ${bad_spec}" "unsupported" "${out}"
done
pass "OS/arch mapping (Linux/macOS, x86_64/amd64/aarch64/arm64, Rosetta 2, unsupported)"

# 9. shasum fallback (macOS without sha256sum) and prerequisite detection / non-root safety.
CORE_TOOLS=(sh awk basename cat chmod cp dirname env grep gzip head mkdir mktemp mv rm sed tail tar tr wc)
REAL_SHA256="$(command -v sha256sum || true)"
REAL_SHASUM="$(command -v shasum || true)"

# 9a. shasum-only verification + macOS missing optional git without brew skips cleanly.
MAC_BIN="${TMP_ROOT}/mac_bin"
link_minimal_tools "${MAC_BIN}" "${CORE_TOOLS[@]}" bash
make_uname_shim "${MAC_BIN}" "Darwin" "arm64" 0
printf '#!/bin/sh\necho 501\n' > "${MAC_BIN}/id"
chmod 0755 "${MAC_BIN}/id"
if [[ -n "${REAL_SHASUM}" ]]; then
  ln -sf "${REAL_SHASUM}" "${MAC_BIN}/shasum"
else
  cat > "${MAC_BIN}/shasum" <<EOF
#!/bin/sh
[ "\$1" = "-a" ] && [ "\$2" = "256" ] || exit 2
exec '${REAL_SHA256}' "\$3"
EOF
  chmod 0755 "${MAC_BIN}/shasum"
fi
out="$(env -i HOME="${TMP_ROOT}/mac_h" PATH="${MAC_BIN}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/mac_out" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "shasum fallback install" "imp 0.4.1 (aarch64-apple-darwin)" "$("${TMP_ROOT}/mac_out/imp" --version)"
assert_contains "macOS optional git skip" "Skipping optional tools (git)" "${out}"

# 9b. Linux non-root without sudo: missing required `bash` fails with actionable apt-get hint.
FAKE_CERT="${TMP_ROOT}/ca.crt"
printf 'cert\n' > "${FAKE_CERT}"
DEP_BIN="${TMP_ROOT}/dep_nosudo"
link_minimal_tools "${DEP_BIN}" "${CORE_TOOLS[@]}" sha256sum
make_uname_shim "${DEP_BIN}" "Linux" "x86_64" 0
printf '#!/bin/sh\necho 1000\n' > "${DEP_BIN}/id"
printf '#!/bin/sh\necho "libgcc_s.so.1 => /lib/libgcc_s.so.1"\n' > "${DEP_BIN}/ldconfig"
printf '#!/bin/sh\necho "GNU libc 2.39"\n' > "${DEP_BIN}/getconf"
printf '#!/bin/sh\necho "CALLED $*" >> "%s/apt.log"\nexit 1\n' "${TMP_ROOT}" > "${DEP_BIN}/apt-get"
chmod 0755 "${DEP_BIN}/id" "${DEP_BIN}/ldconfig" "${DEP_BIN}/getconf" "${DEP_BIN}/apt-get"
rc=0
out="$(env -i HOME="${TMP_ROOT}/dh1" PATH="${DEP_BIN}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do1" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing required dep without sudo must fail"
assert_contains "non-root no-sudo msg" "running as non-root without sudo" "${out}"
assert_contains "apt-get hint" "apt-get install -y --no-install-recommends bash" "${out}"
[[ ! -e "${TMP_ROOT}/apt.log" ]] || fail "apt-get must not be invoked without root/sudo"

# 9c. Linux non-root with non-interactive sudo unavailable fails cleanly without running apt-get.
printf '#!/bin/sh\nexit 1\n' > "${DEP_BIN}/sudo"
chmod 0755 "${DEP_BIN}/sudo"
rc=0
out="$(env -i HOME="${TMP_ROOT}/dh1" PATH="${DEP_BIN}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do1" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing required dep with unavailable sudo must fail"
assert_contains "sudo-unavail msg" "non-interactive sudo is unavailable" "${out}"
[[ ! -e "${TMP_ROOT}/apt.log" ]] || fail "apt-get must not run when sudo -n fails"

# 9d. Linux non-root without sudo: all required present, missing optional tools skipped gracefully.
rm -f "${DEP_BIN}/sudo"
ln -sf "$(command -v bash)" "${DEP_BIN}/bash"
out="$(env -i HOME="${TMP_ROOT}/dh2" PATH="${DEP_BIN}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do2" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_contains "optional skip msg" "Skipping optional tools (git procps util-linux)" "${out}"
assert_eq "installed despite skipped optionals" "imp 0.4.1 (x86_64-unknown-linux-gnu)" "$("${TMP_ROOT}/do2/imp" --version)"

# 9e. Linux non-root with passwordless sudo: gated on --yes when non-interactive (prints exact 1-liner),
#     then installs missing required + optional deps via apt-get (single update) with --yes.
DEP_SUDO="${TMP_ROOT}/dep_sudo"
cp -a "${DEP_BIN}" "${DEP_SUDO}"
rm -f "${DEP_SUDO}/bash"
SUDO_LOG="${TMP_ROOT}/sudo_apt.log"
cat > "${DEP_SUDO}/sudo" <<'EOF'
#!/bin/sh
[ "$1" = "-n" ] || exit 9
shift
[ "$1" = "true" ] && exit 0
exec "$@"
EOF
cat > "${DEP_SUDO}/apt-get" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> '${SUDO_LOG}'
if [ "\$1" = "install" ]; then
  for arg in "\$@"; do
    case "\$arg" in
      bash) '$(command -v ln)' -sf '$(command -v bash)' '${DEP_SUDO}/bash' ;;
    esac
  done
fi
exit 0
EOF
chmod 0755 "${DEP_SUDO}/sudo" "${DEP_SUDO}/apt-get"
rc=0
out="$(env -i HOME="${TMP_ROOT}/dh3" PATH="${DEP_SUDO}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do3" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "non-interactive pkg install without --yes must fail"
assert_contains "non-interactive --yes gate" "without --yes" "${out}"
assert_contains "non-interactive exact 1-liner" "apt-get update && apt-get install -y --no-install-recommends bash" "${out}"
[[ ! -e "${SUDO_LOG}" ]] || fail "apt-get must not run non-interactively without --yes"

if ! out="$(env -i HOME="${TMP_ROOT}/dh3" PATH="${DEP_SUDO}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do3" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --yes 2>&1)"; then
  fail "passwordless sudo apt-get install failed: ${out}"
fi
assert_eq "apt-get update called once" "1" "$(grep -c '^update ' "${SUDO_LOG}")"
assert_contains "apt-get installed bash" "install -y --no-install-recommends bash" "$(cat "${SUDO_LOG}")"
assert_contains "apt-get installed optionals" "install -y --no-install-recommends git procps util-linux" "$(cat "${SUDO_LOG}")"

# 9f. Package manager mapping for dnf, pacman, apk (plus musl warning), and brew-as-root refusal.
for mgr_case in \
  "dnf:dnf install -y curl" \
  "pacman:pacman -Sy --noconfirm --needed curl" \
  "apk:apk add --no-cache curl"; do
  IFS=':' read -r mgr want_hint <<< "${mgr_case}"
  mb="${TMP_ROOT}/mgr_${mgr}"
  cp -a "${DEP_BIN}" "${mb}"
  rm -f "${mb}/apt-get"
  printf '#!/bin/sh\nexit 1\n' > "${mb}/${mgr}"
  chmod 0755 "${mb}/${mgr}"
  if [[ "${mgr}" == "apk" ]]; then
    printf '#!/bin/sh\necho "musl libc (x86_64)"\n' > "${mb}/ldd"
    chmod 0755 "${mb}/ldd"
  fi
  rc=0
  out="$(env -i HOME="${TMP_ROOT}/mh_${mgr}" PATH="${mb}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
    IMP_RELEASE_BASE_URL="https://example.invalid/releases" IMP_NO_MODIFY_PATH=1 \
    "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "${mgr} missing curl without sudo must fail"
  assert_contains "${mgr} hint" "${want_hint}" "${out}"
  if [[ "${mgr}" == "apk" ]]; then
    assert_contains "musl warning" "Detected musl-based Linux" "${out}"
  fi
done
BREW_BIN="${TMP_ROOT}/brew_root"
cp -a "${MAC_BIN}" "${BREW_BIN}"
rm -f "${BREW_BIN}/bash"
printf '#!/bin/sh\necho 0\n' > "${BREW_BIN}/id"
printf '#!/bin/sh\necho "BAD" > "%s/brew.log"\n' "${TMP_ROOT}" > "${BREW_BIN}/brew"
chmod 0755 "${BREW_BIN}/id" "${BREW_BIN}/brew"
rc=0
out="$(env -i HOME="${TMP_ROOT}/bh" PATH="${BREW_BIN}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "brew as root must fail"
assert_contains "brew-root refusal" "refusing to run Homebrew as root" "${out}"
[[ ! -e "${TMP_ROOT}/brew.log" ]] || fail "brew must never run as root"
pass "shasum fallback, prerequisite detection (apt/dnf/pacman/apk/brew), musl notice, non-root safety"

# 10. Authenticated GitHub API path: token stays out of argv and is not forwarded on 302 redirect.
API_BIN="${TMP_ROOT}/api_bin"
make_uname_shim "${API_BIN}" "Linux" "x86_64" 0
API_LOG="${TMP_ROOT}/api_curl.log"
API_TOK="test_tok_987654"
cat > "${API_BIN}/curl" <<EOF
#!/bin/sh
set -eu
printf 'ARGV: %s\n' "\$*" >> '${API_LOG}'
cfg=""
out=""
hdr=""
url=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --config) cfg="\$2"; shift 2 ;;
    -o) out="\$2"; shift 2 ;;
    -D) hdr="\$2"; shift 2 ;;
    -H|-w) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
case "\${url}" in
  https://api.github.com/repos/danielsuo/impromptu/releases/latest)
    [ -n "\${cfg}" ] || exit 11
    grep -Fq '${API_TOK}' "\${cfg}" || exit 12
    mode="\$(stat -c '%a' "\${cfg}" 2>/dev/null || stat -f '%Lp' "\${cfg}")"
    [ "\${mode}" = "600" ] || exit 13
    cat > "\${out}" <<'JSON'
{"tag_name":"v0.4.1","assets":[{"url":"https://api.github.com/repos/danielsuo/impromptu/releases/assets/1","uploader":{"login":"bot"},"name":"SHA256SUMS"},{"url":"https://api.github.com/repos/danielsuo/impromptu/releases/assets/2","name":"imp-v0.4.1-x86_64-unknown-linux-gnu.tar.gz"}],"body":"note \"tag_name\":\"v9.9.9\""}
JSON
    printf '200'
    ;;
  https://api.github.com/repos/danielsuo/impromptu/releases/assets/1)
    [ -n "\${cfg}" ] || exit 14
    cp '${REL}/download/v0.4.1/SHA256SUMS' "\${out}"
    printf '200'
    ;;
  https://api.github.com/repos/danielsuo/impromptu/releases/assets/2)
    [ -n "\${cfg}" ] || exit 15
    printf 'HTTP/1.1 302 Found\r\nLocation: https://objects.example.invalid/imp.tgz\r\n\r\n' > "\${hdr}"
    printf '302'
    ;;
  https://objects.example.invalid/imp.tgz)
    [ -z "\${cfg}" ] || exit 16
    cp '${REL}/download/v0.4.1/imp-v0.4.1-x86_64-unknown-linux-gnu.tar.gz' "\${out}"
    ;;
  *)
    echo "unexpected url: \${url}" >&2
    exit 17
    ;;
esac
EOF
chmod 0755 "${API_BIN}/curl"
if ! out="$(env -i HOME="${TMP_ROOT}/ah" PATH="${API_BIN}:${PATH}" TMPDIR="${T1}" \
  GH_TOKEN="${API_TOK}" IMP_INSTALL_DIR="${TMP_ROOT}/ao" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"; then
  fail "GitHub API install failed: ${out}"
fi
assert_eq "API install version" "imp 0.4.1 (x86_64-unknown-linux-gnu)" "$("${TMP_ROOT}/ao/imp" --version)"
assert_not_contains "token absent from curl argv" "${API_TOK}" "$(cat "${API_LOG}")"
assert_eq "auth config cleaned up" "" "$(ls -A "${T1}")"
pass "GitHub API private-repo download uses 0600 config (no token in argv or 302 redirect)"

# 11. Static & executable contract checks on release.yml and release-cache-warm.yml.
YAML_PY=""
for py_cand in python3 /usr/bin/python3; do
  if command -v "${py_cand}" >/dev/null 2>&1 && "${py_cand}" -c 'import yaml' >/dev/null 2>&1; then
    YAML_PY="${py_cand}"
    break
  fi
done
if [[ -n "${YAML_PY}" ]]; then
  "${YAML_PY}" - "${RELEASE_YML}" "${CACHE_WARM_YML}" "${INSTALL_SH}" "${TMP_ROOT}" <<'PY'
import hashlib, json, os, pathlib, posixpath, re, subprocess, sys, tempfile, time, yaml

path = pathlib.Path(sys.argv[1])
warm_path = pathlib.Path(sys.argv[2])
install_sh = pathlib.Path(sys.argv[3])
tmp_root = pathlib.Path(sys.argv[4])
doc = yaml.safe_load(path.read_text(encoding="utf-8"))
assert isinstance(doc, dict), "workflow must parse as mapping"
warm_doc = yaml.safe_load(warm_path.read_text(encoding="utf-8"))
assert isinstance(warm_doc, dict), "cache-warm workflow must parse as mapping"

# PyYAML 1.1 parses bare `on` as boolean True.
triggers = doc.get("on", doc.get(True))
assert isinstance(triggers, dict) and set(triggers.keys()) == {"push", "workflow_dispatch"}, (
    f"expected push + workflow_dispatch triggers, got {triggers!r}"
)
assert triggers["push"] == {"tags": ["v[0-9]+.[0-9]+.[0-9]+"]}, (
    f"expected strict semver push.tags trigger only, got {triggers['push']!r}"
)
# GitHub Actions filter-pattern semantics: '+' repeats the preceding [0-9], '.' is literal.
tag_pat = re.compile(r"^v[0-9]+\.[0-9]+\.[0-9]+$")
for ok_tag in ("v0.0.1", "v0.0.1577", "v0.1.0", "v1.2.3"):
    assert tag_pat.fullmatch(ok_tag), ok_tag
for bad_tag in ("mobile-v0.0.1", "ios-1.0.0", "mobile-ui-latest", "v0.0.1-rc.1", "0.0.1", "v1.2"):
    assert not tag_pat.fullmatch(bad_tag), bad_tag
rel_conc = doc.get("concurrency", {})
assert rel_conc.get("group") == "release-pipeline", f"unexpected release concurrency: {rel_conc!r}"
assert rel_conc.get("cancel-in-progress") is False, f"release must not cancel in progress: {rel_conc!r}"
inputs = triggers["workflow_dispatch"]["inputs"]
assert set(inputs.keys()) == {"tag", "draft", "prerelease", "include_intel_macos"}, (
    f"unexpected inputs: {inputs.keys()}"
)
assert inputs["tag"]["required"] is True and inputs["tag"]["type"] == "string"
assert inputs["draft"]["type"] == "boolean" and inputs["prerelease"]["type"] == "boolean"
assert inputs["include_intel_macos"]["type"] == "boolean"
assert inputs["include_intel_macos"]["required"] is False
assert inputs["include_intel_macos"]["default"] is False

assert doc.get("permissions") == {"contents": "read"}, f"top permissions: {doc.get('permissions')}"
jobs = doc["jobs"]
assert jobs["prepare"]["permissions"] == {"contents": "read"}
assert jobs["verify"]["permissions"] == {"contents": "read"}
assert jobs["verify"]["needs"] == ["prepare"]
assert jobs["verify"]["env"]["CARGO_PROFILE_DEV_DEBUG"] == "0"
assert jobs["build-server"]["permissions"] == {"contents": "read", "actions": "read"}
assert jobs["build-server"]["needs"] == ["prepare"], "build-server must run in parallel with verify"
assert jobs["publish"]["permissions"] == {"contents": "write"}
assert jobs["build-server"]["strategy"]["fail-fast"] is True
assert jobs["build-server"]["timeout-minutes"] >= 90, (
    "build-server timeout-minutes too low for cold macOS builds: "
    f"{jobs['build-server'].get('timeout-minutes')!r}"
)
for watcher in ("watch-macos-1", "watch-macos-2", "check-server-builds"):
    assert jobs[watcher]["permissions"] == {
        "contents": "read",
        "actions": "read",
        "checks": "read",
    }, f"{watcher} unexpected permissions: {jobs[watcher].get('permissions')!r}"

assert jobs["prepare"]["outputs"]["include_intel_macos"] == "${{ steps.validate.outputs.include_intel_macos }}"
assert jobs["verify"]["outputs"]["include_intel_macos"] == "${{ needs.prepare.outputs.include_intel_macos }}"

extra_build_expected = {
    "build-macos-x64": ("macos-26", "x86_64-apple-darwin", "x86_64", "release-x86_64-apple-darwin"),
    "build-macos-arm64-fb1": ("macos-15", "aarch64-apple-darwin", "arm64", "release-aarch64-apple-darwin-fb1"),
    "build-macos-arm64-fb2": ("xcode-27", "aarch64-apple-darwin", "arm64", "release-aarch64-apple-darwin-fb2"),
    "build-macos-x64-fb1": ("macos-15-intel", "x86_64-apple-darwin", "x86_64", "release-x86_64-apple-darwin-fb1"),
}
for fb_id, (fb_os, fb_target, fb_arch, fb_art) in extra_build_expected.items():
    fb = jobs[fb_id]
    assert fb["permissions"] == {"contents": "read", "actions": "read"}
    assert fb["timeout-minutes"] >= 90
    # Matrix job name must reference ${{ matrix.target }} so GitHub Actions does
    # not append all matrix keys to the Jobs API display name.
    assert "${{ matrix.target }}" in fb["name"], f"{fb_id} name missing matrix.target: {fb['name']!r}"
    inc = fb["strategy"]["matrix"]["include"]
    assert inc == [{
        "os": fb_os,
        "target": fb_target,
        "expected_arch": fb_arch,
        "artifact_name": fb_art,
    }], f"{fb_id} unexpected matrix: {inc!r}"
    assert fb["steps"] == jobs["build-server"]["steps"], f"{fb_id} must share build-server steps"

assert jobs["build-macos-x64"]["needs"] == ["prepare"]
assert jobs["build-macos-x64"]["if"] == "needs.prepare.outputs.include_intel_macos == 'true'"
assert jobs["build-macos-x64-fb1"]["if"] == (
    "needs.prepare.outputs.include_intel_macos == 'true' && "
    "needs.watch-macos-1.outputs.need_x64_fb1 == 'true'"
)

assert set(jobs["check-server-builds"]["needs"]) == {
    "prepare",
    "build-server",
    "build-macos-x64",
    "build-macos-arm64-fb1",
    "build-macos-arm64-fb2",
    "build-macos-x64-fb1",
}
assert set(jobs["publish"]["needs"]) == {
    "verify",
    "build-server",
    "check-server-builds",
    "cloud-canary-gate",
}
pub_if = jobs["publish"]["if"]
assert "always()" in pub_if and "!cancelled()" in pub_if
assert "needs.verify.result == 'success'" in pub_if
assert "needs.check-server-builds.result == 'success'" in pub_if
s3_if = jobs["publish-cloud-s3"]["if"]
assert "always()" in s3_if and "!cancelled()" in s3_if
assert "needs.verify.result == 'success'" in s3_if and "needs.publish.result == 'success'" in s3_if

pub_download_steps = [
    s for s in jobs["publish"]["steps"]
    if s.get("uses", "").startswith("actions/download-artifact@")
]
pub_downloads = [s["with"] for s in pub_download_steps]
assert len(pub_downloads) == 4 and all("pattern" not in w and "name" in w for w in pub_downloads), (
    f"publish must download exact selected artifacts (no wildcard merge): {pub_downloads!r}"
)
for s in pub_download_steps:
    if s["with"]["name"] == "${{ needs.check-server-builds.outputs.x64_artifact }}":
        assert s.get("if") == (
            "needs.verify.outputs.include_intel_macos == 'true' && "
            "needs.check-server-builds.outputs.x64_artifact != ''"
        ), f"unexpected Intel download guard: {s.get('if')!r}"
    else:
        assert "if" not in s, f"default target download must be unconditional: {s!r}"

matrix_inc = jobs["build-server"]["strategy"]["matrix"]["include"]
targets = {m["target"] for m in matrix_inc}
assert targets == {
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
}, f"unexpected default targets: {targets}"
os_by_target = {m["target"]: m["os"] for m in matrix_inc}
assert os_by_target == {
    "aarch64-apple-darwin": "macos-26",
    "x86_64-unknown-linux-gnu": "ubuntu-24.04",
    "aarch64-unknown-linux-gnu": "ubuntu-24.04-arm",
}, f"unexpected default target OS map: {os_by_target}"

all_artifacts = [m["artifact_name"] for m in matrix_inc] + [v[3] for v in extra_build_expected.values()]
assert len(all_artifacts) == len(set(all_artifacts)), f"duplicate artifact names: {all_artifacts}"

build_step = next(s for s in jobs["build-server"]["steps"] if s.get("name") == "Build standalone imp server binary")
assert build_step["id"] == "build"
assert build_step["env"]["CARGO_PROFILE_RELEASE_OPT_LEVEL"] == "1"
assert build_step["env"]["CARGO_PROFILE_RELEASE_LTO"] == "off"
assert build_step["env"]["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"] == "256"
assert build_step["env"]["CARGO_INCREMENTAL"] == "0"
assert build_step["env"]["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"] == "-C link-arg=-fuse-ld=lld"
assert build_step["env"]["CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS"] == "-C link-arg=-fuse-ld=lld"
assert "profile.release.package.\"*\".opt-level=2" in build_step["run"]
assert "-ld_classic" in build_step["run"] and "ld -v" in build_step["run"]
stage_step = next(s for s in jobs["build-server"]["steps"] if s.get("name") == "Stage server archive, verify linkage/codesign & checksum")
assert "Linker: (.* )?LLD" in stage_step["run"], "Linux stage step must verify LLD linkage"

# verify must run build_frontend.sh --check exactly once (via pre_push_audit.sh --skip-tests).
verify_runs = "\n".join(s.get("run", "") for s in jobs["verify"]["steps"])
assert re.search(r"(?m)^\s*\./tools/verify/doctor\.sh --strict --skip-build-fe\s*$", verify_runs)
assert re.search(r"(?m)^\s*\./tools/verify/pre_push_audit\.sh --skip-tests\s*$", verify_runs)
assert not re.search(r"(?m)^\s*\./clients/web/scripts/build_frontend\.sh\b", verify_runs), (
    "verify must not invoke build_frontend.sh a second time after pre_push_audit.sh --skip-tests"
)

# release-cache-warm.yml schema & byte-for-byte cache-key/toolchain/profile parity.
warm_triggers = warm_doc.get("on", warm_doc.get(True))
assert isinstance(warm_triggers, dict) and set(warm_triggers.keys()) == {"push", "workflow_dispatch"}, (
    f"unexpected cache-warm triggers: {warm_triggers!r}"
)
assert warm_triggers["push"] == {
    "branches": ["main"],
    "paths": ["Cargo.toml", "**/Cargo.toml", "Cargo.lock", "!clients/mobile/**"],
}, f"unexpected cache-warm push trigger: {warm_triggers['push']!r}"
warm_inputs = warm_triggers["workflow_dispatch"]["inputs"]
assert set(warm_inputs.keys()) == {"include_intel_macos"}, f"unexpected cache-warm inputs: {warm_inputs.keys()}"
assert warm_inputs["include_intel_macos"]["type"] == "boolean"
assert warm_inputs["include_intel_macos"]["required"] is False
assert warm_inputs["include_intel_macos"]["default"] is False
assert warm_doc.get("permissions") == {"contents": "read"}
warm_conc = warm_doc.get("concurrency", {})
assert warm_conc.get("group") == "release-cache-warm-${{ github.ref }}", (
    f"unexpected cache-warm concurrency: {warm_conc!r}"
)
assert warm_conc.get("cancel-in-progress") is False
warm_jobs = warm_doc["jobs"]
assert set(warm_jobs.keys()) == {"prepare", "warm-server"}
wprep = warm_jobs["prepare"]
wsrv = warm_jobs["warm-server"]
assert wprep["if"] == "github.ref == 'refs/heads/main'"
assert wprep["permissions"] == {"contents": "read", "actions": "read"}
assert wprep["concurrency"]["cancel-in-progress"] is False
wprep_upload = next(s for s in wprep["steps"] if s.get("uses", "").startswith("actions/upload-artifact@"))
assert wprep_upload.get("if") == "steps.plan.outputs.has_missing == 'true'"
assert wsrv["needs"] == ["prepare"]
assert wsrv["if"] == "github.ref == 'refs/heads/main' && needs.prepare.outputs.has_missing == 'true'"
assert wsrv["permissions"] == {"contents": "read"}
assert wsrv["concurrency"]["cancel-in-progress"] is False
assert "${{ matrix.os }}" in wsrv["concurrency"]["group"]
assert "${{ matrix.target }}" in wsrv["concurrency"]["group"]
assert "${{ matrix.os }}" in wsrv["name"] and "${{ matrix.target }}" in wsrv["name"]
assert wsrv["strategy"]["fail-fast"] is False

def step_by_name(job, name):
    return next(s for s in job["steps"] if s.get("name") == name)

def step_by_id(job, sid):
    return next(s for s in job["steps"] if s.get("id") == sid)

rel_prep_rust = step_by_name(jobs["prepare"], "Install stable Rust toolchain")
warm_prep_rust = step_by_name(wprep, "Install stable Rust toolchain")
assert (warm_prep_rust["uses"], warm_prep_rust["with"]) == (rel_prep_rust["uses"], rel_prep_rust["with"])

rel_lock = step_by_id(jobs["prepare"], "lock")
warm_lock = step_by_id(wprep, "lock")
assert warm_lock["run"] == rel_lock["run"], "cache-warmer deps_hash script drifted from release.yml"

rel_rust = step_by_id(jobs["build-server"], "rust")
warm_rust = step_by_id(wsrv, "rust")
assert (warm_rust["uses"], warm_rust["with"]) == (rel_rust["uses"], rel_rust["with"])

rel_restore = step_by_id(jobs["build-server"], "cargo-cache")
warm_restore = step_by_id(wsrv, "cargo-cache")
assert warm_restore["uses"] == rel_restore["uses"]
assert warm_restore["with"]["path"] == rel_restore["with"]["path"]
assert warm_restore["with"]["key"] == rel_restore["with"]["key"]
assert warm_restore["with"].get("lookup-only") is True

rel_linux_tools = step_by_name(jobs["build-server"], "Ensure native C/CMake build tools (Linux)")
warm_linux_tools = step_by_name(wsrv, "Ensure native C/CMake build tools (Linux)")
assert warm_linux_tools["run"] == rel_linux_tools["run"], "cache-warmer Linux tools step drifted from release.yml"
assert "ld.lld" in rel_linux_tools["run"] and "PKGS+=(lld)" in rel_linux_tools["run"]

def extract_cargo_cmd(script):
    m = re.search(r"CARGO_CMD=\((.*?)\n\)", script, re.DOTALL)
    assert m is not None, f"missing CARGO_CMD=(...) in build step:\n{script}"
    return m.group(1)

warm_build = step_by_name(wsrv, "Build standalone imp server binary")
assert warm_build["if"] == "steps.cargo-cache.outputs.cache-hit != 'true'"
yield_only_env = {
    "GH_TOKEN",
    "GH_REPO",
    "RUN_ID",
    "RUN_ATTEMPT",
    "ARTIFACT_NAME",
    "YIELD_POLL_SECS",
    "YIELD_IN_PROGRESS_MAX_SECS",
}
rel_cargo_env = {k: v for k, v in build_step["env"].items() if k not in yield_only_env}
assert warm_build["env"] == rel_cargo_env, (
    f"cache-warmer Cargo build env drifted from release.yml: {warm_build['env']!r} vs {rel_cargo_env!r}"
)
assert "GH_TOKEN" not in warm_build["env"]
assert extract_cargo_cmd(warm_build["run"]) == extract_cargo_cmd(build_step["run"]), (
    "cache-warmer CARGO_CMD drifted from release.yml"
)
assert 'export MACOSX_DEPLOYMENT_TARGET="13.0"' in warm_build["run"]
assert 'export MACOSX_DEPLOYMENT_TARGET="13.0"' in build_step["run"]

yield_guard = "steps.claim.outputs.yielded != 'true' && steps.build.outputs.yielded != 'true'"
rel_prune = step_by_name(jobs["build-server"], "Prune workspace crates before saving 3P Cargo cache")
warm_prune = step_by_name(wsrv, "Prune workspace crates before saving 3P Cargo cache")
assert rel_prune["if"] == f"{warm_prune['if']} && {yield_guard}", (rel_prune["if"], warm_prune["if"])
assert (warm_prune["env"], warm_prune["run"]) == (
    rel_prune["env"], rel_prune["run"]
), "cache-warmer prune step drifted from release.yml"
assert "cargo clean --workspace" in warm_prune["run"]

rel_save = step_by_name(jobs["build-server"], "Save 3P Cargo cache (default branch only)")
warm_save = step_by_name(wsrv, "Save 3P Cargo cache (default branch only)")
assert rel_save["if"] == f"{warm_save['if']} && {yield_guard}", (rel_save["if"], warm_save["if"])
assert (warm_save["uses"], warm_save["with"]) == (
    rel_save["uses"], rel_save["with"]
), "cache-warmer save step drifted from release.yml"

# Cross-tag 1P sccache & cooperative macOS yield structural invariants.
bsrv = jobs["build-server"]
bsrv_steps = bsrv["steps"]
claim_step = step_by_id(bsrv, "claim")
assert bsrv_steps[0] is claim_step and claim_step["if"] == "runner.os == 'macOS'"
restore_manifests_step = step_by_id(bsrv, "restore-manifests")
assert restore_manifests_step["if"] == "always() && steps.prep-1p.outputs.normalized == 'true'"
sc_install = step_by_id(bsrv, "sccache-install")
assert sc_install["uses"].startswith("mozilla-actions/sccache-action@")
assert re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", sc_install["with"]["version"])
assert sc_install["with"]["disable_annotations"] == "true"
assert sc_install.get("continue-on-error") is True
sc_find = step_by_id(bsrv, "sccache-find")
sc_restore = step_by_id(bsrv, "sccache-restore")
sc_prune = step_by_id(bsrv, "sccache-prune")
sc_upload = step_by_name(bsrv, "Upload 1P sccache artifact")
for sc_step in (sc_find, sc_restore, sc_prune, sc_upload):
    assert sc_step.get("continue-on-error") is True, f"{sc_step['name']} must be continue-on-error"
sc_art_tpl = sc_find["env"]["SCCACHE_ARTIFACT_NAME"]
assert sc_art_tpl.startswith("sccache-1p-v1-")
assert sc_restore["with"]["name"] == sc_art_tpl
assert sc_upload["with"]["name"] == sc_art_tpl
assert sc_restore["with"]["digest-mismatch"] == "error"
assert sc_restore["with"]["run-id"] == "${{ steps.sccache-find.outputs.run_id }}"
assert sc_upload["with"]["compression-level"] == 0
assert sc_upload["with"]["overwrite"] is True
assert sc_upload["with"]["retention-days"] == 5
all_os_targets = [(m["os"], m["target"]) for m in matrix_inc] + [
    (v[0], v[1]) for v in extra_build_expected.values()
]
assert len(all_os_targets) == len(set(all_os_targets)), f"duplicate (os, target) for 1P sccache: {all_os_targets}"
for gha_var in ("SCCACHE_GHA_ENABLED", "SCCACHE_GHA_VERSION"):
    assert gha_var not in (doc.get("env") or {})
    assert gha_var not in (bsrv.get("env") or {})
    for s in bsrv_steps:
        assert gha_var not in (s.get("env") or {}), (
            f"{s.get('name')} must not enable tag-isolated {gha_var}"
        )
assert "github.ref == 'refs/heads/main' || startsWith(github.ref, 'refs/tags/v')" in sc_upload["if"]
bsrv_order = [
    bsrv_steps.index(claim_step),
    bsrv_steps.index(step_by_name(bsrv, "Checkout repository")),
    bsrv_steps.index(sc_install),
    bsrv_steps.index(sc_find),
    bsrv_steps.index(sc_restore),
    bsrv_steps.index(step_by_id(bsrv, "prep-1p")),
    bsrv_steps.index(build_step),
    bsrv_steps.index(restore_manifests_step),
    bsrv_steps.index(stage_step),
    bsrv_steps.index(step_by_name(bsrv, "Smoke-test install.sh & installed imp server")),
    bsrv_steps.index(step_by_name(bsrv, "Upload server archive artifact")),
    bsrv_steps.index(sc_prune),
    bsrv_steps.index(sc_upload),
]
assert bsrv_order == sorted(bsrv_order), f"unexpected build-server step order: {bsrv_order}"
restore_idx = bsrv_steps.index(restore_manifests_step)
for idx, s in enumerate(bsrv_steps[1:], start=1):
    if s is restore_manifests_step:
        continue
    cond = " ".join(str(s.get("if", "")).split())
    assert "steps.claim.outputs.yielded != 'true'" in cond, f"{s['name']} missing claim yield guard: {cond!r}"
    if idx > restore_idx:
        assert "steps.build.outputs.yielded != 'true'" in cond, f"{s['name']} missing build yield guard: {cond!r}"

wsrv_steps = wsrv["steps"]
wsrv_order = [
    wsrv_steps.index(step_by_id(wsrv, "stub")),
    wsrv_steps.index(warm_build),
    wsrv_steps.index(warm_prune),
    wsrv_steps.index(step_by_id(wsrv, "verify-pruned")),
    wsrv_steps.index(warm_save),
]
assert wsrv_order == sorted(wsrv_order), f"unexpected warm-server step order: {wsrv_order}"

sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
for wf_label, wf_jobs in (("release.yml", jobs), ("release-cache-warm.yml", warm_jobs)):
    for jname, job in wf_jobs.items():
        if "if" in job:
            assert "matrix." not in str(job["if"]), f"{wf_label}:{jname} jobs.<id>.if cannot reference matrix"
        for idx, step in enumerate(job.get("steps", [])):
            loc = f"{wf_label}:{jname}[{idx}]"
            if "uses" in step:
                uses = step["uses"]
                assert sha_re.match(uses), f"{loc} action not SHA-pinned: {uses}"
                assert not uses.startswith("Swatinem/rust-cache@"), (
                    f"{loc} must not use Swatinem/rust-cache (tag-scoped/version-bump snowball)"
                )
                if uses.startswith("actions/cache/restore@"):
                    assert "restore-keys" not in step.get("with", {}), (
                        f"{loc} must use exact cache key without restore-keys"
                    )
                if uses.startswith("actions/cache/save@"):
                    cond = str(step.get("if", ""))
                    assert "github.ref == 'refs/heads/main'" in cond, (
                        f"{loc} must save caches only on refs/heads/main, got {cond!r}"
                    )
                    assert "cache-hit != 'true'" in cond, f"{loc} missing cache-hit guard"
            if "run" in step:
                script = step["run"]
                assert "${{" not in script, f"{loc} inline expression in run block"
                proc = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
                assert proc.returncode == 0, f"{loc} bash -n failed: {proc.stderr}"
                # doctor.sh and pre_push_audit.sh invoke build_frontend.sh --check
                # via PATH `tsc` when TSC_BIN is unset, so the pinned compiler must
                # be installed and exported before either runs (ubuntu-24.04 ships
                # an unpinned global `tsc`).
                for gate in ("./tools/verify/doctor.sh", "./tools/verify/pre_push_audit.sh"):
                    m = re.search(rf"(?m)^[^#\n]*{re.escape(gate)}\b", script)
                    if m is None:
                        continue
                    prefix = script[: m.start()]
                    assert re.search(r"(?m)^[^#\n]*typescript@[0-9]+\.[0-9]+\.[0-9]+", prefix), (
                        f"{loc} must install pinned typescript@X.Y.Z before {gate}"
                    )
                    assert re.search(r"(?m)^\s*export\s+TSC_BIN=", prefix), (
                        f"{loc} must export TSC_BIN before {gate}"
                    )

# Validate YAML syntax and bash -n on every shell block across all workflows.
for wf_file in sorted(path.parent.glob("*.yml")):
    wf_doc = yaml.safe_load(wf_file.read_text(encoding="utf-8"))
    assert isinstance(wf_doc, dict), f"{wf_file.name} must parse as mapping"
    for jname, job in (wf_doc.get("jobs") or {}).items():
        for idx, step in enumerate(job.get("steps") or []):
            if "run" in step and step.get("shell", "bash") in ("bash", "sh"):
                proc = subprocess.run(["bash", "-n"], input=step["run"], text=True, capture_output=True)
                assert proc.returncode == 0, f"{wf_file.name}:{jname}[{idx}] bash -n failed: {proc.stderr}"

def parse_kv(text):
    out = {}
    for line in text.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            out[k] = v
    return out

# Execute prepare.lock deps_hash script: invariant to workspace version bumps,
# sensitive to 3P version/checksum and member feature changes.
lock_script = next(s["run"] for s in jobs["prepare"]["steps"] if s.get("id") == "lock")
with tempfile.TemporaryDirectory(dir=tmp_root) as td:
    tmp = pathlib.Path(td)

    def run_lock(ws_ver, serde_ver="1.0.200", extra_feat="", script=lock_script):
        ws = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        gh_out = rt / "out"
        gh_out.write_text("", encoding="utf-8")
        (ws / "packages" / "a").mkdir(parents=True)
        (ws / "packages" / "skip").mkdir(parents=True)
        (ws / "Cargo.toml").write_text(
            f'[workspace]\nresolver = "2"\nmembers = ["packages/*"]\nexclude = ["packages/skip"]\n'
            f'[workspace.package]\nversion = "{ws_ver}"\nedition = "2021"\n'
            f'[workspace.dependencies]\nserde = "1"\n'
            f'pkg_a = {{ path = "packages/a", version = "{ws_ver}" }}\n',
            encoding="utf-8",
        )
        (ws / "packages" / "a" / "Cargo.toml").write_text(
            f'[package]\nname = "pkg_a"\nversion = "{ws_ver}"\n'
            f'[dependencies]\nserde = {{ workspace = true, features = ["derive"{extra_feat}] }}\n',
            encoding="utf-8",
        )
        (ws / "packages" / "skip" / "Cargo.toml").write_text(
            f'[package]\nname = "skip"\nversion = "{ws_ver}"\n',
            encoding="utf-8",
        )
        (ws / "Cargo.lock").write_text(
            f'version = 4\n'
            f'[[package]]\nname = "pkg_a"\nversion = "{ws_ver}"\ndependencies = ["serde"]\n'
            f'[[package]]\nname = "serde"\nversion = "{serde_ver}"\n'
            f'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "deadbeef"\n',
            encoding="utf-8",
        )
        env = dict(os.environ, GITHUB_WORKSPACE=str(ws), RUNNER_TEMP=str(rt), GITHUB_OUTPUT=str(gh_out))
        res = subprocess.run(["bash", "-c", script], cwd=ws, env=env, text=True, capture_output=True)
        assert res.returncode == 0, f"lock_script failed: {res.stderr}"
        return parse_kv(gh_out.read_text(encoding="utf-8"))["deps_hash"]

    h1 = run_lock("0.0.2547")
    h2 = run_lock("0.0.2552")
    assert re.fullmatch(r"[0-9a-f]{24}", h1) and h1 == h2, f"version bump changed deps_hash: {h1} vs {h2}"
    assert run_lock("0.0.2552", script=warm_lock["run"]) == h1, "cache-warmer deps_hash mismatch"
    assert run_lock("0.0.2552", serde_ver="1.0.201") != h1, "3P bump must change deps_hash"
    assert run_lock("0.0.2552", extra_feat=', "rc"') != h1, "member feature change must change deps_hash"

    smoke_script = next(
        s["run"] for s in jobs["build-server"]["steps"]
        if s.get("name") == "Smoke-test install.sh & installed imp server"
    )

    # Release smoke test must enforce the 11-command CLI grammar, grouped headings,
    # hidden `serve` compat shim, and launch top-level `imp ui` (not `imp serve ui`).
    subcmds_m = re.search(r"SUBCMDS=\(([^)]+)\)", smoke_script)
    assert subcmds_m is not None, "release.yml smoke step missing SUBCMDS=(...)"
    assert subcmds_m.group(1).split() == [
        "up", "down", "status", "upgrade", "version",
        "state", "ui", "agent",
        "pair", "secret", "pkg",
    ], f"unexpected release.yml smoke SUBCMDS: {subcmds_m.group(1)!r}"
    for heading in ("Lifecycle:", "Services:", "Configure:"):
        assert f'"{heading}"' in smoke_script, f"smoke step missing heading check {heading}"
    assert "Workspace" in smoke_script and "for hidden_subcmd in plugin serve;" in smoke_script, (
        "smoke step must reject retired Workspace: heading and visible serve subcommand"
    )
    assert '"${IMP_BIN}" serve state --help' in smoke_script, (
        "smoke step must probe hidden 1-release `imp serve state --help` compat shim"
    )
    assert '"${IMP_BIN}" ui \\' in smoke_script and '"${IMP_BIN}" serve ui' not in smoke_script, (
        "smoke step must launch top-level `imp ui`, not `imp serve ui`"
    )
    assert '[[ "${VER_OUT}" != "imp ${EXPECTED_VERSION}" ]]' in smoke_script, (
        "smoke step must assert exact imp --version to prevent stale-version bleed"
    )
    assert "/api/version" in smoke_script and 'data.get("server_version")' in smoke_script and 'data.get("build_id")' in smoke_script, (
        "smoke step must assert /api/version server_version and build_id match EXPECTED_VERSION"
    )

    # Under default [ui].device_auth = true, validate_auth_dir_outside_stores
    # rejects any --state store whose parent directory contains auth_dir
    # (${XDG_CONFIG_HOME:-$HOME/.config}/impromptu/auth).
    def check_state_outside_auth_dir(script, label):
        env_vars = {
            "RUNNER_TEMP": "/runner_temp",
            "GITHUB_WORKSPACE": "/workspace",
        }
        cwd = "/workspace"
        var_re = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*)\}|\$([A-Za-z_][A-Za-z0-9_]*)")
        assign_re = re.compile(
            r"^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)=(?:\"([^\"]*)\"|'([^']*)'|([^\s#]+))$"
        )
        inline_env_re = re.compile(
            r"\b(XDG_CONFIG_HOME|HOME)=(?:\"([^\"]*)\"|'([^']*)'|(\S+))"
        )
        cd_re = re.compile(r"^cd\s+(?:\"([^\"]*)\"|'([^']*)'|([^\s#;&|]+))$")
        state_re = re.compile(
            r"(?:^|\s)--state(?:=|\s+)(?:\"([^\"]+)\"|'([^']+)'|([^\s;&|]+))"
        )

        def expand(val, mapping):
            return var_re.sub(
                lambda m: mapping.get(m.group(1) or m.group(2), m.group(0)),
                val,
            )

        def unquote_expand(groups, mapping):
            dq, sq, bare = groups
            if sq is not None:
                return sq
            return expand(dq if dq is not None else (bare or ""), mapping)

        checked = 0
        errors = []
        joined = re.sub(r"\\\n[ \t]*", " ", script)
        for raw_line in joined.splitlines():
            line = raw_line.strip()
            if not line or line.startswith("#"):
                continue
            am = assign_re.match(line)
            if am:
                env_vars[am.group(1)] = unquote_expand(am.groups()[1:], env_vars)
                continue
            cm = cd_re.match(line)
            if cm:
                target = unquote_expand(cm.groups(), env_vars)
                if "$" not in target:
                    cwd = posixpath.normpath(posixpath.join(cwd, target))
                continue
            if re.search(r"\bgh\s+(?:issue|pr)\s+list\b", line):
                continue
            matches = list(state_re.finditer(line))
            if not matches:
                continue
            cmd_env = dict(env_vars)
            for im in inline_env_re.finditer(line):
                cmd_env[im.group(1)] = unquote_expand(im.groups()[1:], env_vars)
            for sm in matches:
                raw_state = unquote_expand(sm.groups(), cmd_env)
                if raw_state == ":memory:" or "://" in raw_state:
                    continue
                if "$" in raw_state:
                    errors.append(f"{label}: unresolved variable in --state {raw_state!r}")
                    continue
                auth_candidates = []
                if "XDG_CONFIG_HOME" in cmd_env:
                    auth_candidates.append((
                        "XDG_CONFIG_HOME",
                        posixpath.join(cmd_env["XDG_CONFIG_HOME"], "impromptu", "auth"),
                    ))
                if "HOME" in cmd_env:
                    auth_candidates.append((
                        "HOME",
                        posixpath.join(cmd_env["HOME"], ".config", "impromptu", "auth"),
                    ))
                if not auth_candidates:
                    continue
                checked += 1
                store_parent = pathlib.PurePosixPath(
                    posixpath.normpath(posixpath.join(cwd, raw_state))
                ).parent
                for src, raw_auth in auth_candidates:
                    if "$" in raw_auth:
                        errors.append(f"{label}: unresolved variable in {src} ({raw_auth!r})")
                        continue
                    auth_dir = pathlib.PurePosixPath(
                        posixpath.normpath(posixpath.join(cwd, raw_auth))
                    )
                    if auth_dir.is_relative_to(store_parent) or store_parent.is_relative_to(auth_dir):
                        errors.append(
                            f"{label}: {src} auth_dir '{auth_dir}' overlaps --state parent '{store_parent}'"
                        )
        return checked, errors

    smoke_checked = 0
    state_errors = []
    for wf_path in sorted(path.parent.glob("*.yml")):
        wf_doc = yaml.safe_load(wf_path.read_text(encoding="utf-8"))
        for job_id, job in (wf_doc.get("jobs") or {}).items():
            for step in job.get("steps") or []:
                run_body = step.get("run")
                if not isinstance(run_body, str):
                    continue
                step_name = step.get("name", "<unnamed>")
                cnt, errs = check_state_outside_auth_dir(
                    run_body, f"{wf_path.name}:{job_id}:{step_name}"
                )
                if wf_path == path and step_name == "Smoke-test install.sh & installed imp server":
                    smoke_checked += cnt
                state_errors.extend(errs)
    assert not state_errors, "workflow --state/auth_dir overlap:\n" + "\n".join(state_errors)
    assert smoke_checked >= 1 + len(extra_build_expected), (
        f"expected --state check in build-server and all fallback smoke steps, got {smoke_checked}"
    )
    for bad_state in (
        '"${SMOKE_DIR}/store.db"',
        '"store.db"',
        '"${SMOKE_STATE}/../store.db"',
        '"${SMOKE_CFG}/impromptu/auth/store.db"',
    ):
        bad_script = re.sub(r'--state\s+"[^"]+"', f"--state {bad_state}", smoke_script)
        _, bad_errs = check_state_outside_auth_dir(bad_script, "negative")
        assert bad_errs, f"expected overlap error for --state {bad_state}"

    # Verify the extracted Rosetta sysctl shim makes install.sh select x86_64-apple-darwin.
    shim_m = re.search(r"<<'SHIM'\n(.*?)\nSHIM", smoke_script, re.S)
    assert shim_m is not None, "missing Rosetta sysctl shim in smoke-test step"
    shim_dir = tmp / "rosetta_shim"
    shim_dir.mkdir()
    (shim_dir / "sysctl").write_text(shim_m.group(1) + "\n", encoding="utf-8")
    (shim_dir / "sysctl").chmod(0o755)
    (shim_dir / "uname").write_text(
        '#!/bin/sh\ncase "$1" in -s) echo Darwin ;; -m) echo x86_64 ;; *) echo Darwin ;; esac\n',
        encoding="utf-8",
    )
    (shim_dir / "uname").chmod(0o755)
    dry_env = dict(
        os.environ,
        PATH=f"{shim_dir}:{os.environ['PATH']}",
        HOME=str(tmp / "rh"),
        IMP_SKIP_DEPS="1",
        IMP_NO_MODIFY_PATH="1",
        IMP_NO_SETUP="1",
    )
    dry = subprocess.run(
        ["sh", str(install_sh), "--dry-run", "--version", "v0.9.0"],
        env=dry_env,
        text=True,
        capture_output=True,
    )
    assert dry.returncode == 0, f"install.sh --dry-run with sysctl shim failed: {dry.stderr}"
    assert "x86_64-apple-darwin" in dry.stdout and "aarch64-apple-darwin" not in dry.stdout, dry.stdout

    # Execute watch-macos-{1,2} and check-server-builds scripts against a stubbed `gh`.
    fbin = tmp / "gh_bin"
    fbin.mkdir()
    gh_stub = fbin / "gh"
    gh_stub.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os, pathlib, sys\n"
        "state_path = pathlib.Path(os.environ['GH_STUB_STATE'])\n"
        "state = json.loads(state_path.read_text(encoding='utf-8'))\n"
        "log_path = os.environ.get('GH_STUB_LOG')\n"
        "if log_path:\n"
        "    with open(log_path, 'a', encoding='utf-8') as fh:\n"
        "        fh.write(json.dumps(sys.argv[1:]) + '\\n')\n"
        "if len(sys.argv) >= 2 and sys.argv[1] == 'release':\n"
        "    sys.exit(0)\n"
        "ep = sys.argv[-1]\n"
        "if '/git/ref/tags/' in ep:\n"
        "    print('gh: Not Found (HTTP 404)', file=sys.stderr)\n"
        "    sys.exit(1)\n"
        "elif '/releases?' in ep:\n"
        "    print(json.dumps([state.get('releases', [])]))\n"
        "elif '/actions/caches?' in ep:\n"
        "    caches = state.get('caches', [])\n"
        "    print(json.dumps([{'total_count': len(caches), 'actions_caches': caches}]))\n"
        "elif '/actions/artifacts?' in ep:\n"
        "    if state.get('fail_artifacts'):\n"
        "        print('boom', file=sys.stderr)\n"
        "        sys.exit(1)\n"
        "    print(json.dumps({'artifacts': state.get('artifacts', [])}))\n"
        "elif '/actions/workflows/' in ep and '/runs?' in ep:\n"
        "    st = ep.split('status=')[1].split('&')[0]\n"
        "    runs = state.get('runs_by_status', {}).get(st, [])\n"
        "    print(json.dumps([{'total_count': len(runs), 'workflow_runs': runs}]))\n"
        "elif '/jobs?' in ep:\n"
        "    if state.get('fail_jobs'):\n"
        "        print('boom', file=sys.stderr)\n"
        "        sys.exit(1)\n"
        "    rid = ep.split('/actions/runs/')[1].split('/')[0]\n"
        "    if 'jobs_by_run' in state and rid in state['jobs_by_run']:\n"
        "        jobs = state['jobs_by_run'][rid]\n"
        "    elif state.get('jobs_seq'):\n"
        "        seq = state['jobs_seq']\n"
        "        jobs = seq.pop(0) if len(seq) > 1 else seq[0]\n"
        "        state_path.write_text(json.dumps(state), encoding='utf-8')\n"
        "    else:\n"
        "        jobs = state['jobs']\n"
        "    print(json.dumps([{'total_count': len(jobs), 'jobs': jobs}]))\n"
        "elif '/actions/runs/' in ep and '/attempts/' not in ep:\n"
        "    rid = ep.split('/actions/runs/')[1].split('?')[0]\n"
        "    run_obj = state.get('runs_by_id', {}).get(rid)\n"
        "    if run_obj is None:\n"
        "        sys.exit(1)\n"
        "    print(json.dumps(run_obj))\n"
        "elif '/annotations?' in ep:\n"
        "    jid = ep.split('/check-runs/')[1].split('/')[0]\n"
        "    aseq = state.get('ann_seq', {}).get(jid)\n"
        "    if aseq:\n"
        "        anns = aseq.pop(0) if len(aseq) > 1 else aseq[0]\n"
        "        state_path.write_text(json.dumps(state), encoding='utf-8')\n"
        "    else:\n"
        "        anns = state.get('annotations', {}).get(jid, [])\n"
        "    print(json.dumps([anns]))\n"
        "else:\n"
        "    sys.exit(2)\n",
        encoding="utf-8",
    )
    gh_stub.chmod(0o755)

    unacq_msg = "The job was not acquired by Runner of type hosted even after multiple attempts"
    cap_msg = "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times."
    n_lx = "Build & Smoke-Test imp (x86_64-unknown-linux-gnu)"
    n_la = "Build & Smoke-Test imp (aarch64-unknown-linux-gnu)"
    n_ma = "Build & Smoke-Test imp (aarch64-apple-darwin)"
    n_ma1 = "Build & Smoke-Test imp (aarch64-apple-darwin, fallback 1)"
    n_ma2 = "Build & Smoke-Test imp (aarch64-apple-darwin, fallback 2)"
    n_mx = "Build & Smoke-Test imp (x86_64-apple-darwin)"
    n_mx1 = "Build & Smoke-Test imp (x86_64-apple-darwin, fallback 1)"

    s_claim = "Claim macOS build slot"
    s_checkout = "Checkout repository"
    s_build = "Build standalone imp server binary"
    s_stage = "Stage server archive, verify linkage/codesign & checksum"
    s_smoke = "Smoke-test install.sh & installed imp server"
    s_upload = "Upload server archive artifact"
    def mk_verified_steps():
        return [
            {"name": n, "status": "completed", "conclusion": "success"}
            for n in ("Set up job", s_checkout, s_build, s_stage, s_smoke, s_upload)
        ]
    def mk_yielded_steps(mid_build=False):
        return [
            {"name": "Set up job", "status": "completed", "conclusion": "success"},
            {"name": s_claim, "status": "completed", "conclusion": "success"},
            {"name": s_checkout, "status": "completed", "conclusion": "success" if mid_build else "skipped"},
            {"name": s_build, "status": "completed", "conclusion": "success" if mid_build else "skipped"},
            {"name": s_stage, "status": "completed", "conclusion": "skipped"},
            {"name": s_smoke, "status": "completed", "conclusion": "skipped"},
            {"name": s_upload, "status": "completed", "conclusion": "skipped"},
        ]
    def mk_job(jid, name, status="completed", concl="success", rid=100, rname="runner", steps=None):
        if steps is None:
            steps = mk_verified_steps() if status == "completed" and concl == "success" else []
        return {"id": jid, "name": name, "status": status, "conclusion": concl, "runner_id": rid, "runner_name": rname, "steps": steps}

    def run_step(script, state, extra_env):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        sp = rt / "state.json"
        sp.write_text(json.dumps(state), encoding="utf-8")
        gh_out = rt / "out"
        gh_out.write_text("", encoding="utf-8")
        env = dict(
            os.environ,
            PATH=f"{fbin}:{os.environ['PATH']}",
            GH_STUB_STATE=str(sp),
            GH_REPO="danielsuo/impromptu",
            RUN_ID="42",
            RUN_ATTEMPT="1",
            RUNNER_TEMP=str(rt),
            GITHUB_OUTPUT=str(gh_out),
        )
        env.update(extra_env)
        res = subprocess.run(["bash", "-c", script], cwd=rt, env=env, text=True, capture_output=True)
        return res, parse_kv(gh_out.read_text(encoding="utf-8"))

    # Execute prepare.validate for include_intel_macos=false/true/invalid.
    validate_script = step_by_id(jobs["prepare"], "validate")["run"]
    for raw_intel, ok in (("false", True), ("true", True), ("maybe", False), ("", False)):
        res, kv = run_step(validate_script, {"releases": []}, {
            "RAW_TAG": "v0.9.0",
            "RAW_DRAFT": "false",
            "RAW_PRERELEASE": "false",
            "RAW_INCLUDE_INTEL_MACOS": raw_intel,
            "TARGET_SHA": "a" * 40,
        })
        if ok:
            assert res.returncode == 0 and kv["include_intel_macos"] == raw_intel, (raw_intel, res.stderr, kv)
        else:
            assert res.returncode != 0, f"prepare.validate must reject include_intel_macos={raw_intel!r}"

    watch_script = next(s["run"] for s in jobs["watch-macos-1"]["steps"] if s.get("id") == "watch")
    w1_env = {
        "WATCH_GROUPS_JSON": jobs["watch-macos-1"]["env"]["WATCH_GROUPS_JSON"],
        "INCLUDE_INTEL_MACOS": "true",
        "WATCH_TIMEOUT_SECS": "0.05",
        "WATCH_POLL_SECS": "0.01",
    }
    # Both started Set up job -> no fallbacks.
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "in_progress", None, 10, "r1", [{"name": "Set up job", "status": "in_progress"}]),
        mk_job(2, n_mx, "in_progress", None, 11, "r2", [{"name": "Set up job", "status": "completed"}]),
    ]}, w1_env)
    assert res.returncode == 0 and kv == {"need_arm64_fb1": "false", "need_x64_fb1": "false"}, (res, kv)
    # Transient runner_id assigned with 0 steps still counts as waiting; real failure does not trigger fallback.
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "queued", None, 99, "r-ghost", []),
        mk_job(2, n_mx, "completed", "failure", 11, "r2", [{"name": "Build", "status": "completed"}]),
    ]}, w1_env)
    assert res.returncode == 0 and kv == {"need_arm64_fb1": "true", "need_x64_fb1": "false"}, (res, kv)
    # 0-step cancel with annotation triggers fallback; without annotation (manual cancel) does not.
    res, kv = run_step(watch_script, {
        "jobs": [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(2, n_mx, "completed", "cancelled", 0, "", []),
        ],
        "annotations": {"1": [{"message": unacq_msg}], "2": [{"message": cap_msg}]},
    }, w1_env)
    assert res.returncode == 0 and kv == {"need_arm64_fb1": "true", "need_x64_fb1": "false"}, (res, kv)
    # 3-target default (INCLUDE_INTEL_MACOS=false): skips Intel immediately without
    # waiting for timeout when n_mx is absent, and still watches arm64 normally.
    t0 = time.monotonic()
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "in_progress", None, 10, "r1", [{"name": "Set up job", "status": "in_progress"}]),
    ]}, dict(w1_env, INCLUDE_INTEL_MACOS="false", WATCH_TIMEOUT_SECS="5", WATCH_POLL_SECS="1"))
    assert time.monotonic() - t0 < 2.0, "3-target watcher must not block waiting for skipped Intel job"
    assert res.returncode == 0 and kv == {"need_arm64_fb1": "false", "need_x64_fb1": "false"}, (res, kv)
    assert "never appeared" not in res.stdout, res.stdout
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "queued", None, 0, "", []),
        mk_job(2, n_mx, "queued", None, 0, "", []),
    ]}, dict(w1_env, INCLUDE_INTEL_MACOS="false"))
    assert res.returncode == 0 and kv == {"need_arm64_fb1": "true", "need_x64_fb1": "false"}, (res, kv)
    res, _ = run_step(watch_script, {"jobs": []}, dict(w1_env, INCLUDE_INTEL_MACOS="maybe"))
    assert res.returncode != 0, "watcher must fail closed on invalid INCLUDE_INTEL_MACOS"
    # Stage 2: primary stalled + fb1 started -> no fb2; both stalled -> fb2 (no INCLUDE_INTEL_MACOS env).
    w2_env = {k: v for k, v in w1_env.items() if k != "INCLUDE_INTEL_MACOS"}
    w2_env["WATCH_GROUPS_JSON"] = jobs["watch-macos-2"]["env"]["WATCH_GROUPS_JSON"]
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "queued", None, None, "", []),
        mk_job(2, n_ma1, "in_progress", None, 12, "r3", [{"name": "Set up job", "status": "in_progress"}]),
    ]}, w2_env)
    assert res.returncode == 0 and kv == {"need_arm64_fb2": "false"}, (res, kv)
    res, kv = run_step(watch_script, {"jobs": [
        mk_job(1, n_ma, "queued", None, None, "", []),
        mk_job(2, n_ma1, "queued", None, 0, "", []),
    ]}, w2_env)
    assert res.returncode == 0 and kv == {"need_arm64_fb2": "true"}, (res, kv)

    check_script = next(s["run"] for s in jobs["check-server-builds"]["steps"] if s.get("id") == "check")
    def run_check(state, a1="skipped", a2="skipped", x0=None, x1="skipped", intel="true"):
        if x0 is None:
            x0 = "success" if intel == "true" else "skipped"
        return run_step(check_script, state, {
            "INCLUDE_INTEL_MACOS": intel,
            "X64_RESULT": x0,
            "FB_ARM64_1_RESULT": a1,
            "FB_ARM64_2_RESULT": a2,
            "FB_X64_1_RESULT": x1,
            "ANNOTATION_RETRIES": "2",
            "ANNOTATION_RETRY_SECS": "0",
        })

    base_linux = [mk_job(10, n_lx), mk_job(11, n_la)]
    # 3-target default (include_intel_macos=false): exact 3/3, Intel strictly skipped.
    res, kv = run_check({"jobs": base_linux + [mk_job(1, n_ma)]}, intel="false")
    assert res.returncode == 0 and kv == {
        "arm64_artifact": "release-aarch64-apple-darwin",
        "x64_artifact": "",
    }, (res.stderr, kv)
    assert "Verified 3/3 targets" in res.stdout, res.stdout
    # 3-target arm64 fallback 2 rescue with Intel skipped.
    res, kv = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(3, n_ma1, "completed", "cancelled", None, "", []),
            mk_job(4, n_ma2),
        ],
        "annotations": {"1": [{"message": unacq_msg}], "3": [{"message": unacq_msg}]},
    }, a1="cancelled", a2="success", intel="false")
    assert res.returncode == 0 and kv == {
        "arm64_artifact": "release-aarch64-apple-darwin-fb2",
        "x64_artifact": "",
    }, (res.stderr, kv)
    # 3-target fail-closed cases: missing Linux, all arm64 dropped, non-skipped Intel, stray Intel, bad bool.
    res, _ = run_check({"jobs": [mk_job(10, n_lx), mk_job(1, n_ma)]}, intel="false")
    assert res.returncode != 0, "3-target must fail closed when a Linux target is missing"
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(3, n_ma1, "completed", "cancelled", 0, "", []),
            mk_job(4, n_ma2, "completed", "cancelled", 0, "", []),
        ],
        "annotations": {"1": [{"message": unacq_msg}], "3": [{"message": unacq_msg}], "4": [{"message": unacq_msg}]},
    }, a1="cancelled", a2="cancelled", intel="false")
    assert res.returncode != 0, "3-target must fail closed when all arm64 candidates drop"
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(2, n_mx)]}, x0="success", intel="false")
    assert res.returncode != 0, "3-target must reject non-skipped X64_RESULT"
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma)]}, x1="success", intel="false")
    assert res.returncode != 0, "3-target must reject non-skipped FB_X64_1_RESULT"
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(2, n_mx)]}, intel="false")
    assert res.returncode != 0, "3-target must reject stray non-skipped Intel job in Jobs API"
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma)]}, intel="invalid")
    assert res.returncode != 0, "check-server-builds must reject invalid INCLUDE_INTEL_MACOS"

    # 4-target opt-in (include_intel_macos=true): all 4 primaries succeed, fallbacks skipped.
    res, kv = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(2, n_mx)]})
    assert res.returncode == 0 and kv == {
        "arm64_artifact": "release-aarch64-apple-darwin",
        "x64_artifact": "release-x86_64-apple-darwin",
    }, (res.stderr, kv)
    assert "Verified 4/4 targets" in res.stdout, res.stdout
    # 4-target fail-closed when Intel primary is skipped, missing, or both Intel candidates drop.
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(5, n_mx1)]}, x0="skipped", x1="success")
    assert res.returncode != 0, "4-target must fail closed when primary Intel job is skipped"
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma)]}, x0="success")
    assert res.returncode != 0, "4-target must fail closed when Intel job is missing"
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma),
            mk_job(2, n_mx, "completed", "cancelled", 0, "", []),
            mk_job(5, n_mx1, "completed", "cancelled", 0, "", []),
        ],
        "annotations": {"2": [{"message": unacq_msg}], "5": [{"message": unacq_msg}]},
    }, x0="cancelled", x1="cancelled")
    assert res.returncode != 0, "4-target must fail closed when all Intel candidates drop"
    # Primary + fb1 dropped unacquired (with delayed annotation & delayed jobs API completion) -> fb2 + x64 fb1.
    final_jobs = base_linux + [
        mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
        mk_job(3, n_ma1, "completed", "cancelled", None, "", []),
        mk_job(4, n_ma2),
        mk_job(2, n_mx, "completed", "cancelled", 0, "", []),
        mk_job(5, n_mx1),
    ]
    res, kv = run_check({
        "jobs_seq": [base_linux + [mk_job(1, n_ma, "in_progress", None, 0, "", [])], final_jobs],
        "ann_seq": {"1": [[{"message": cap_msg}], [{"message": unacq_msg}]]},
        "annotations": {"3": [{"message": unacq_msg}], "2": [{"message": unacq_msg}]},
    }, a1="cancelled", a2="success", x0="cancelled", x1="success")
    assert res.returncode == 0 and kv == {
        "arm64_artifact": "release-aarch64-apple-darwin-fb2",
        "x64_artifact": "release-x86_64-apple-darwin-fb1",
    }, (res.stderr, kv)
    # Primary wins when both primary and fallback succeed.
    res, kv = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(3, n_ma1), mk_job(2, n_mx)]}, a1="success")
    assert res.returncode == 0 and kv["arm64_artifact"] == "release-aarch64-apple-darwin", (res.stderr, kv)
    # Fail closed: primary failed even though fb1 succeeded.
    res, _ = run_check({"jobs": base_linux + [
        mk_job(1, n_ma, "completed", "failure", 10, "r1", [{"name": "Build", "status": "completed"}]),
        mk_job(3, n_ma1),
        mk_job(2, n_mx),
    ]}, a1="success")
    assert res.returncode != 0, "must fail closed on real primary failure"
    # Fail closed: fb1 failed even though primary succeeded.
    res, _ = run_check({"jobs": base_linux + [
        mk_job(1, n_ma),
        mk_job(3, n_ma1, "completed", "failure", 12, "r3", [{"name": "Smoke", "status": "completed"}]),
        mk_job(2, n_mx),
    ]}, a1="failure")
    assert res.returncode != 0, "must fail closed on real fallback failure"
    # Fail closed: cancelled with steps (timeout) or missing unacquired annotation or Linux failure or all dropped.
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 10, "r1", [{"name": "Build", "status": "completed"}]),
            mk_job(3, n_ma1),
            mk_job(2, n_mx),
        ],
        "annotations": {"1": [{"message": unacq_msg}]},
    }, a1="success")
    assert res.returncode != 0, "must fail closed on cancelled job with assigned runner/steps"
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(3, n_ma1),
            mk_job(2, n_mx),
        ],
        "annotations": {"1": [{"message": cap_msg}]},
    }, a1="success")
    assert res.returncode != 0, "must fail closed when unacquired annotation is missing"
    res, _ = run_check({
        "jobs": [mk_job(10, n_lx, "completed", "failure"), mk_job(11, n_la), mk_job(1, n_ma), mk_job(2, n_mx)],
    })
    assert res.returncode != 0, "must fail closed on Linux build failure"
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(3, n_ma1, "completed", "cancelled", 0, "", []),
            mk_job(4, n_ma2, "completed", "cancelled", 0, "", []),
            mk_job(2, n_mx),
        ],
        "annotations": {"1": [{"message": unacq_msg}], "3": [{"message": unacq_msg}], "4": [{"message": unacq_msg}]},
    }, a1="cancelled", a2="cancelled")
    assert res.returncode != 0, "must fail closed when all arm64 candidates drop"
    # Fail closed: fallback needs result disagrees with Jobs API.
    res, _ = run_check({
        "jobs": base_linux + [
            mk_job(1, n_ma, "completed", "cancelled", 0, "", []),
            mk_job(3, n_ma1),
            mk_job(2, n_mx),
        ],
        "annotations": {"1": [{"message": unacq_msg}]},
    }, a1="failure")
    assert res.returncode != 0, "must fail closed on needs/API mismatch"
    # Cooperative yield: primary verified + fb1 yielded (pre-checkout & mid-build) -> primary.
    for mid in (False, True):
        res, kv = run_check({"jobs": base_linux + [
            mk_job(1, n_ma),
            mk_job(3, n_ma1, steps=mk_yielded_steps(mid_build=mid)),
        ]}, a1="success", intel="false")
        assert res.returncode == 0 and kv["arm64_artifact"] == "release-aarch64-apple-darwin", (mid, res.stderr, kv)
    # Primary yielded after fb1 completed verified upload -> selects fb1.
    res, kv = run_check({"jobs": base_linux + [
        mk_job(1, n_ma, steps=mk_yielded_steps(mid_build=False)),
        mk_job(3, n_ma1),
    ]}, a1="success", intel="false")
    assert res.returncode == 0 and kv["arm64_artifact"] == "release-aarch64-apple-darwin-fb1", (res.stderr, kv)
    # Step-state lag on a completed/success job retries before classifying.
    lag_steps = [dict(s, status="in_progress", conclusion=None) if s["name"] == s_upload else s for s in mk_verified_steps()]
    res, kv = run_check({
        "jobs_seq": [base_linux + [mk_job(1, n_ma, steps=lag_steps)], base_linux + [mk_job(1, n_ma)]],
    }, intel="false")
    assert res.returncode == 0 and kv["arm64_artifact"] == "release-aarch64-apple-darwin", (res.stderr, kv)
    # Fail closed: all yielded, partial/skipped smoke with upload, or Linux yielded.
    res, _ = run_check({"jobs": base_linux + [
        mk_job(1, n_ma, steps=mk_yielded_steps(False)),
        mk_job(3, n_ma1, steps=mk_yielded_steps(True)),
    ]}, a1="success", intel="false")
    assert res.returncode != 0, "must fail closed when all macOS candidates yielded"
    bad_steps = [dict(s, conclusion="skipped") if s["name"] == s_smoke else s for s in mk_verified_steps()]
    res, _ = run_check({"jobs": base_linux + [mk_job(1, n_ma), mk_job(3, n_ma1, steps=bad_steps)]}, a1="success", intel="false")
    assert res.returncode != 0, "must fail closed when smoke step skipped alongside upload"
    res, _ = run_check({"jobs": [mk_job(10, n_lx, steps=mk_yielded_steps(False)), mk_job(11, n_la), mk_job(1, n_ma)]}, intel="false")
    assert res.returncode != 0, "must fail closed when Linux job did not complete build/stage/smoke/upload"

    # Execute Claim macOS build slot + macos_yield_check.py (strict acyclic yield).
    claim_script = claim_step["run"]
    def run_claim(state, art, target="aarch64-apple-darwin"):
        return run_step(claim_script, state, {"TARGET": target, "ARTIFACT_NAME": art, "YIELD_IN_PROGRESS_MAX_SECS": "600"})
    def run_yield_phase(state, art, phase, elapsed, target="aarch64-apple-darwin"):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        sp = rt / "state.json"
        sp.write_text(json.dumps({"jobs": []}), encoding="utf-8")
        gh_out = rt / "out"
        gh_out.write_text("", encoding="utf-8")
        env = dict(os.environ, PATH=f"{fbin}:{os.environ['PATH']}", GH_STUB_STATE=str(sp),
                   GH_REPO="danielsuo/impromptu", RUN_ID="42", RUN_ATTEMPT="1",
                   RUNNER_TEMP=str(rt), GITHUB_OUTPUT=str(gh_out),
                   TARGET=target, ARTIFACT_NAME=art, YIELD_IN_PROGRESS_MAX_SECS="600")
        assert subprocess.run(["bash", "-c", claim_script], cwd=rt, env=env, capture_output=True).returncode == 0
        sp.write_text(json.dumps(state), encoding="utf-8")
        r = subprocess.run(["python3", str(rt / "macos_yield_check.py"), "--phase", phase, "--elapsed", str(elapsed)],
                           cwd=rt, env=env, text=True, capture_output=True)
        assert r.returncode == 0, r.stderr
        return r.stdout.strip()

    fb1_building = mk_job(3, n_ma1, "in_progress", None, 12, "r2", [
        {"name": s_checkout, "status": "completed", "conclusion": "success"},
        {"name": s_build, "status": "in_progress", "conclusion": None},
    ])
    pri_setup = mk_job(1, n_ma, "in_progress", None, 10, "r1", [{"name": "Set up job", "status": "in_progress"}])
    pri_checkout = mk_job(1, n_ma, "in_progress", None, 10, "r1", [{"name": s_checkout, "status": "in_progress"}])
    pri_building = mk_job(1, n_ma, "in_progress", None, 10, "r1", [
        {"name": s_checkout, "status": "completed", "conclusion": "success"},
        {"name": s_build, "status": "in_progress", "conclusion": None},
    ])
    pri_yielding = mk_job(1, n_ma, "in_progress", None, 10, "r1", [
        {"name": s_checkout, "status": "completed", "conclusion": "skipped"},
    ])
    # Primary never yields to in-progress or yielded fallback, only to verified winner.
    assert run_claim({"jobs": [fb1_building]}, "release-aarch64-apple-darwin")[1] == {"yielded": "false"}
    assert run_yield_phase({"jobs": [fb1_building]}, "release-aarch64-apple-darwin", "build", 10) == "KEEP"
    assert run_claim({"jobs": [mk_job(3, n_ma1, steps=mk_yielded_steps(False))]}, "release-aarch64-apple-darwin")[1] == {"yielded": "false"}
    assert run_claim({"jobs": [mk_job(3, n_ma1)]}, "release-aarch64-apple-darwin")[1] == {"yielded": "true"}
    # Fallback yields at claim to active primary, keeps going on queued/yielding/API error.
    assert run_claim({"jobs": [pri_setup]}, "release-aarch64-apple-darwin-fb1")[1] == {"yielded": "true"}
    assert run_claim({"jobs": [mk_job(1, n_ma, "queued", None, 0, "", [])]}, "release-aarch64-apple-darwin-fb1")[1] == {"yielded": "false"}
    assert run_claim({"jobs": [pri_yielding]}, "release-aarch64-apple-darwin-fb1")[1] == {"yielded": "false"}
    assert run_claim({"fail_jobs": True}, "release-aarch64-apple-darwin-fb1")[1] == {"yielded": "false"}
    # Fallback mid-build waits until primary enters Build, honors 600s cutoff, always yields to verified winner.
    assert run_yield_phase({"jobs": [pri_checkout]}, "release-aarch64-apple-darwin-fb1", "build", 30) == "KEEP"
    assert run_yield_phase({"jobs": [pri_building]}, "release-aarch64-apple-darwin-fb1", "build", 599).startswith("YIELD: ")
    assert run_yield_phase({"jobs": [pri_building]}, "release-aarch64-apple-darwin-fb1", "build", 600) == "KEEP"
    assert run_yield_phase({"jobs": [mk_job(1, n_ma)]}, "release-aarch64-apple-darwin-fb1", "build", 900).startswith("YIELD: ")
    assert run_yield_phase({"jobs": [fb1_building]}, "release-aarch64-apple-darwin-fb2", "build", 15).startswith("YIELD: ")
    x_pri_setup = mk_job(2, n_mx, "in_progress", None, 11, "rx", [{"name": "Set up job", "status": "in_progress"}])
    assert run_claim({"jobs": [x_pri_setup]}, "release-x86_64-apple-darwin-fb1", "x86_64-apple-darwin")[1] == {"yielded": "true"}

    # Execute build step supervisor: mid-build yield kills cargo, strips tokens, preserves real failure, rejects -ld_classic.
    ybin = tmp / "yield_bin"
    ybin.mkdir()
    (ybin / "ld").write_text("#!/bin/sh\necho 'PROJECT:dyld-1200'\n", encoding="utf-8")
    (ybin / "ld").chmod(0o755)
    (ybin / "cargo").write_text(
        "#!/bin/sh\n"
        "printf 'GH=%s GITHUB=%s ART=%s\\n' \"${GH_TOKEN-unset}\" \"${GITHUB_TOKEN-unset}\" \"${ACTIONS_RUNTIME_TOKEN-unset}\" > \"$CARGO_ENV_OUT\"\n"
        "if [ \"${CARGO_MODE:-sleep}\" = fail ]; then exit 101; fi\n"
        "if [ \"${CARGO_MODE:-sleep}\" = ok ]; then exit 0; fi\n"
        "sleep 30\n",
        encoding="utf-8",
    )
    (ybin / "cargo").chmod(0o755)
    def run_build_sup(jobs_seq, mode="sleep", extra=None):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        sp = rt / "state.json"
        sp.write_text(json.dumps({"jobs": []}), encoding="utf-8")
        gh_out = rt / "out"
        gh_out.write_text("", encoding="utf-8")
        env_out = rt / "cargo_env"
        env = dict(os.environ, PATH=f"{ybin}:{fbin}:{os.environ['PATH']}", GH_STUB_STATE=str(sp),
                   GH_REPO="danielsuo/impromptu", RUN_ID="42", RUN_ATTEMPT="1",
                   RUNNER_TEMP=str(rt), GITHUB_OUTPUT=str(gh_out),
                   TARGET="aarch64-apple-darwin", ARTIFACT_NAME="release-aarch64-apple-darwin-fb1",
                   YIELD_POLL_SECS="0.2", YIELD_IN_PROGRESS_MAX_SECS="600",
                   GH_TOKEN="secret-gh", GITHUB_TOKEN="secret-github",
                   ACTIONS_RUNTIME_TOKEN="secret-art",
                   CARGO_ENV_OUT=str(env_out), CARGO_MODE=mode)
        env.pop("BASH_ENV", None)
        env.pop("ENV", None)
        if extra:
            env.update(extra)
        assert subprocess.run(["bash", "-c", claim_script], cwd=rt, env=env, capture_output=True).returncode == 0
        gh_out.write_text("", encoding="utf-8")
        sp.write_text(json.dumps({"jobs_seq": jobs_seq}), encoding="utf-8")
        r = subprocess.run(["bash", "-c", build_step["run"]], cwd=rt, env=env, text=True, capture_output=True, timeout=10)
        return r, parse_kv(gh_out.read_text(encoding="utf-8")), (env_out.read_text(encoding="utf-8").strip() if env_out.is_file() else "")

    t0 = time.monotonic()
    r, kv, cenv = run_build_sup([[], [pri_building]], mode="sleep")
    assert r.returncode == 0 and kv == {"yielded": "true"} and time.monotonic() - t0 < 5.0, (r.returncode, r.stderr, kv)
    assert cenv == "GH=unset GITHUB=unset ART=unset", f"tokens leaked to cargo: {cenv!r}"
    r, kv, _ = run_build_sup([[], []], mode="fail")
    assert r.returncode == 101 and kv == {"yielded": "false"}, (r.returncode, kv)
    r, kv, _ = run_build_sup([[], []], mode="ok", extra={"RUSTFLAGS": "-C link-arg=-ld_classic"})
    assert r.returncode != 0 and "ld_classic" in r.stderr, (r.returncode, r.stderr)

    # Execute sccache-find: selects newest valid release.yml artifact (even if run conclusion=failure),
    # rejects expired/oversized/current-run/fork/wrong-workflow/PR/in-progress, degrades on API error.
    sc_name = "sccache-1p-v1-macos-26-aarch64-apple-darwin-202612224fe8-943369759a657bdc174278aa"
    def mk_art(aid, rid, ts, expired=False, sz=1024, repo_id=7, head_repo_id=7):
        return {"id": aid, "name": sc_name, "expired": expired, "size_in_bytes": sz, "created_at": ts,
                "workflow_run": {"id": rid, "repository_id": repo_id, "head_repository_id": head_repo_id}}
    def mk_run(path=".github/workflows/release.yml", status="completed", event="push",
               concl="success", head_repo="danielsuo/impromptu", head_branch="v0.0.2606"):
        return {"path": path, "status": status, "event": event, "conclusion": concl,
                "head_branch": head_branch,
                "repository": {"full_name": "danielsuo/impromptu"}, "head_repository": {"full_name": head_repo}}
    res, kv = run_step(sc_find["run"], {
        "artifacts": [
            mk_art(1, 42, "2026-12-30T10:09:00Z"),
            mk_art(2, 50, "2026-12-30T10:08:00Z", expired=True),
            mk_art(3, 51, "2026-12-30T10:07:00Z", sz=3 * 1024**3),
            mk_art(4, 52, "2026-12-30T10:06:00Z", head_repo_id=8),
            mk_art(5, 53, "2026-12-30T10:05:00Z"),
            mk_art(6, 54, "2026-12-30T10:04:00Z"),
            mk_art(7, 55, "2026-12-30T10:03:00Z"),
            mk_art(8, 56, "2026-12-30T10:02:00Z"),
            mk_art(9, 57, "2026-12-30T10:01:00Z"),
        ],
        "runs_by_id": {
            "53": mk_run(path=".github/workflows/ci.yml"),
            "54": mk_run(event="pull_request"),
            "55": mk_run(status="in_progress"),
            "56": mk_run(head_repo="fork/impromptu"),
            "57": mk_run(concl="failure"),
        },
    }, {"SCCACHE_ARTIFACT_NAME": sc_name, "SCCACHE_MAX_ARTIFACT_BYTES": str(2 * 1024**3)})
    assert res.returncode == 0 and kv["found"] == "true" and kv["run_id"] == "57", (res.stderr, kv)
    res, kv = run_step(sc_find["run"], {
        "artifacts": [mk_art(10, 60, "2026-12-30T10:10:00Z"), mk_art(11, 61, "2026-12-30T10:09:00Z")],
        "runs_by_id": {
            "60": mk_run(event="workflow_dispatch", head_branch="scratch/test"),
            "61": mk_run(event="workflow_dispatch", head_branch="main"),
        },
    }, {"SCCACHE_ARTIFACT_NAME": sc_name})
    assert res.returncode == 0 and kv["found"] == "true" and kv["run_id"] == "61", (res.stderr, kv)
    res, kv = run_step(sc_find["run"], {"fail_artifacts": True}, {"SCCACHE_ARTIFACT_NAME": sc_name})
    assert res.returncode == 0 and kv == {"found": "false"}, (res.stderr, kv)
    res, _ = run_step(sc_find["run"], {"artifacts": []}, {"SCCACHE_ARTIFACT_NAME": "bad/name"})
    assert res.returncode != 0, "sccache-find must reject invalid artifact name"

    # Execute prep-1p, sccache-1p-wrap.sh, restore-manifests, and sccache-prune.
    import tomllib
    prep_script = step_by_id(bsrv, "prep-1p")["run"]
    restore_script = restore_manifests_step["run"]
    prune_script = sc_prune["run"]
    scbin = tmp / "sc_bin"
    scbin.mkdir()
    (scbin / "sccache").write_text(
        "#!/bin/sh\n"
        "case \"${1:-}\" in\n"
        "  --stop-server|--start-server) exit 0 ;;\n"
        "  --show-stats)\n"
        "    if [ \"${2:-}\" = '--stats-format=json' ]; then\n"
        "      if [ \"${SC_BAD_JSON:-0}\" = 1 ]; then echo '{}'; exit 0; fi\n"
        "      printf '{\"stats\":{\"cache_hits\":{\"counts\":{\"Rust\":%s}},\"cache_misses\":{\"counts\":{\"Rust\":%s}}}}\\n' \"${SC_HITS:-0}\" \"${SC_MISSES:-0}\"\n"
        "    else echo 'stats ok'; fi; exit 0 ;;\n"
        "  *) echo \"SCCACHE $*\" ;;\n"
        "esac\n",
        encoding="utf-8",
    )
    (scbin / "sccache").chmod(0o755)
    (scbin / "fake-rustc").write_text("#!/bin/sh\necho \"DIRECT $*\"\n", encoding="utf-8")
    (scbin / "fake-rustc").chmod(0o755)

    def make_norm_ws(ver, versioned_path_dep=False):
        ws = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        for d in ("core", "packages/a", "clients/web", "imp"):
            (ws / d).mkdir(parents=True)
        vdep = f', version = "{ver}"' if versioned_path_dep else ""
        (ws / "Cargo.toml").write_text(
            '[workspace]\nresolver = "2"\nmembers = ["core", "packages/*", "clients/web", "imp"]\n'
            f'[workspace.package]\nversion = "{ver}"\nedition = "2021"\n'
            f'[workspace.dependencies]\nimpromptu_core = {{ path = "core"{vdep} }}\n',
            encoding="utf-8",
        )
        for rel, nm in (("core", "impromptu_core"), ("packages/a", "impromptu_a"), ("clients/web", "impromptu_ui"), ("imp", "impromptu")):
            (ws / rel / "Cargo.toml").write_text(
                f'[package]\nname = "{nm}"\nversion.workspace = true\nedition.workspace = true\n',
                encoding="utf-8",
            )
        (ws / "Cargo.lock").write_text(
            'version = 4\n\n'
            + "".join(f'[[package]]\nname = "{nm}"\nversion = "{ver}"\n\n' for nm in ("impromptu", "impromptu_a", "impromptu_core", "impromptu_ui"))
            + f'[[package]]\nname = "serde"\nversion = "{ver}"\nsource = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "cafe"\n',
            encoding="utf-8",
        )
        return ws

    def run_prep(ws, install_ok="success", restore_ok="success", skip="false", seed_cache=False, github_sha=None):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        if seed_cache:
            (rt / "sccache" / "a" / "b").mkdir(parents=True)
            (rt / "sccache" / "a" / "b" / "old").write_bytes(b"x" * 100)
            (rt / "sccache" / "CACHEDIR.TAG").write_text("tag\n", encoding="ascii")
            (rt / "sccache" / "badlink").symlink_to(ws / "Cargo.toml")
        gh_out, gh_env = rt / "out", rt / "env"
        gh_out.write_text("", encoding="utf-8")
        gh_env.write_text("", encoding="utf-8")
        env = dict(os.environ, PATH=f"{scbin}:{os.environ['PATH']}", GITHUB_WORKSPACE=str(ws),
                   RUNNER_TEMP=str(rt), GITHUB_OUTPUT=str(gh_out), GITHUB_ENV=str(gh_env),
                   SCCACHE_INSTALL_OUTCOME=install_ok, RESTORE_OUTCOME=restore_ok, SKIP_NORMALIZE=skip)
        env.pop("BASH_ENV", None)
        env.pop("ENV", None)
        if github_sha is None:
            env.pop("GITHUB_SHA", None)
        else:
            env["GITHUB_SHA"] = github_sha
        r = subprocess.run(["bash", "-c", prep_script], cwd=ws, env=env, text=True, capture_output=True)
        assert r.returncode == 0, (r.stdout, r.stderr)
        return rt, env, parse_kv(gh_out.read_text(encoding="utf-8")), parse_kv(gh_env.read_text(encoding="utf-8"))

    ws = make_norm_ws("0.0.2606")
    snap = {rel: (ws / rel).read_bytes() for rel in ("Cargo.toml", "Cargo.lock", "imp/Cargo.toml", "clients/web/Cargo.toml")}
    sample_sha = "0123456789abcdef0123456789abcdef01234567"
    rt, penv, out_kv, env_kv = run_prep(ws, seed_cache=True, github_sha=sample_sha)
    assert out_kv == {"sccache_ready": "true", "orig_version": "0.0.2606", "normalized": "true", "cacheable_versions": "true"}, out_kv
    assert env_kv["IMP_BUILD_VERSION"] == "0.0.2606" and "SCCACHE_GHA_ENABLED" not in env_kv
    assert env_kv["IMP_BUILD_COMMIT"] == sample_sha and "IMP_GIT_SHA" not in env_kv
    assert not (rt / "sccache" / "badlink").exists() and not (rt / "sccache" / "badlink").is_symlink()
    cutoff = float((rt / "sccache.cutoff").read_text(encoding="ascii").strip())
    assert (rt / "sccache" / "a" / "b" / "old").stat().st_mtime < cutoff
    assert tomllib.loads((ws / "Cargo.toml").read_text())["workspace"]["package"]["version"] == "0.0.1"
    assert tomllib.loads((ws / "imp/Cargo.toml").read_text())["package"]["version"] == "0.0.2606"
    assert tomllib.loads((ws / "clients/web/Cargo.toml").read_text())["package"]["version"] == "0.0.2606"
    lock_pkgs = {p["name"]: p["version"] for p in tomllib.loads((ws / "Cargo.lock").read_text())["package"]}
    assert lock_pkgs == {
        "impromptu": "0.0.2606", "impromptu_ui": "0.0.2606",
        "impromptu_core": "0.0.1", "impromptu_a": "0.0.1",
        "serde": "0.0.2606",
    }, lock_pkgs
    # Wrapper bypasses version-pinned leaf crates and routes shared 1P libs through sccache.
    wrap = env_kv["RUSTC_WORKSPACE_WRAPPER"]
    for args, prefix in (
        (["--crate-name", "imp"], "DIRECT "),
        (["--crate-name", "impromptu"], "DIRECT "),
        (["--crate-name=impromptu_ui"], "DIRECT "),
        (["--crate-name", "impromptu_core"], "SCCACHE "),
        (["--crate-name=impromptu_a"], "SCCACHE "),
    ):
        wr = subprocess.run([wrap, "fake-rustc"] + args, env=penv, text=True, capture_output=True, check=True)
        assert wr.stdout.startswith(prefix), (args, wr.stdout)
    # Restore manifests byte-for-byte.
    rr = subprocess.run(["bash", "-c", restore_script], cwd=ws, env=dict(penv, ORIG_VERSION="0.0.2606"), text=True, capture_output=True)
    assert rr.returncode == 0, rr.stderr
    for rel, raw in snap.items():
        assert (ws / rel).read_bytes() == raw, f"{rel} not restored byte-for-byte"
    # Failed restore wipes partial cache; failed install ignores PATH sccache.
    rt_bad, _, out_bad, _ = run_prep(make_norm_ws("0.0.1"), install_ok="failure", restore_ok="failure", seed_cache=True)
    assert out_bad == {"sccache_ready": "false", "orig_version": "0.0.1", "normalized": "false", "cacheable_versions": "true"}, out_bad
    assert not (rt_bad / "sccache" / "a" / "b" / "old").exists()
    # Non-canonical prerelease, SKIP_NORMALIZE, and versioned path dep leave manifests untouched.
    ws_rc = make_norm_ws("0.0.2606-rc.1")
    rc_before = (ws_rc / "Cargo.toml").read_bytes()
    _, _, out_rc, env_rc = run_prep(ws_rc, install_ok="failure", github_sha="not-a-sha\nBAD=1")
    assert out_rc["normalized"] == "false" and out_rc["cacheable_versions"] == "false" and "IMP_BUILD_VERSION" not in env_rc
    assert "IMP_BUILD_COMMIT" not in env_rc and "BAD" not in env_rc
    assert (ws_rc / "Cargo.toml").read_bytes() == rc_before
    _, _, out_sk, env_sk = run_prep(make_norm_ws("0.0.2606"), install_ok="failure", skip="true")
    assert out_sk["normalized"] == "false" and out_sk["cacheable_versions"] == "false" and env_sk["IMP_BUILD_VERSION"] == "0.0.2606"
    _, _, out_vp, _ = run_prep(make_norm_ws("0.0.2606", versioned_path_dep=True), install_ok="failure")
    assert out_vp["normalized"] == "false" and out_vp["cacheable_versions"] == "false"

    # sccache-prune: drops stale entries, enforces byte cap (oldest first), preserves CACHEDIR.TAG, gates upload.
    def run_prune(hits, misses, restore_ok="success", age="100", cacheable="true", max_bytes="150", fresh=True, bad_json=False):
        prt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        sd = prt / "sccache"
        (sd / "s" / "1").mkdir(parents=True)
        (sd / "CACHEDIR.TAG").write_text("tag\n", encoding="ascii")
        now = time.time()
        (prt / "sccache.cutoff").write_text(f"{now - 60}\n", encoding="ascii")
        stale = sd / "s" / "1" / "stale"
        stale.write_bytes(b"z" * 50)
        os.utime(stale, (now - 120, now - 120))
        if fresh:
            (sd / "f" / "1").mkdir(parents=True)
            f1 = sd / "f" / "1" / "older"
            f2 = sd / "f" / "1" / "newer"
            f1.write_bytes(b"a" * 100)
            f2.write_bytes(b"b" * 100)
            os.utime(f1, (now - 10, now - 10))
            os.utime(f2, (now - 1, now - 1))
        gh_out = prt / "out"
        gh_out.write_text("", encoding="utf-8")
        env = dict(os.environ, PATH=f"{scbin}:{os.environ['PATH']}", RUNNER_TEMP=str(prt),
                   GITHUB_OUTPUT=str(gh_out), SC_HITS=str(hits), SC_MISSES=str(misses),
                   SC_BAD_JSON="1" if bad_json else "0",
                   RESTORE_OUTCOME=restore_ok, RESTORED_AGE_SECS=age, CACHEABLE_VERSIONS=cacheable,
                   SCCACHE_MAX_PRUNED_BYTES=max_bytes, SCCACHE_REFRESH_AGE_SECS="172800")
        env.pop("BASH_ENV", None)
        env.pop("ENV", None)
        pr = subprocess.run(["bash", "-c", prune_script], cwd=prt, env=env, text=True, capture_output=True)
        assert pr.returncode == 0, pr.stderr
        return sd, parse_kv(gh_out.read_text(encoding="utf-8"))["should_upload"]

    sd, up = run_prune(35, 1, max_bytes="150")
    assert up == "true" and (sd / "CACHEDIR.TAG").is_file()
    assert not (sd / "s").exists() and not (sd / "f" / "1" / "older").exists() and (sd / "f" / "1" / "newer").is_file()
    assert run_prune(36, 0, age="100")[1] == "false"
    assert run_prune(36, 0, age="100", bad_json=True)[1] == "true"
    assert run_prune(36, 0, age="172800")[1] == "true"
    assert run_prune(36, 0, restore_ok="skipped", age="0")[1] == "true"
    assert run_prune(0, 36, cacheable="false")[1] == "false"
    assert run_prune(0, 1, fresh=False)[1] == "false"

    # Execute publish.assemble (SHA256SUMS) for 3-target and 4-target modes.
    assemble_script = step_by_id(jobs["publish"], "assemble")["run"]
    pub_ws = tmp / "pub_ws"
    (pub_ws / "tools" / "deploy" / "cloud").mkdir(parents=True)
    (pub_ws / "install.sh").write_text("#!/bin/sh\n", encoding="utf-8")
    (pub_ws / "tools" / "deploy" / "cloud" / "render.py").write_text(
        "import pathlib, sys\n"
        "out = pathlib.Path(sys.argv[sys.argv.index('--out-dir') + 1])\n"
        "for n in ('azuredeploy.json', 'cloud-init.bundle.json', 'cloudformation.yaml', 'manifest.json'):\n"
        "    (out / n).write_text('{}\\n', encoding='utf-8')\n",
        encoding="utf-8",
    )
    t3 = ["aarch64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"]
    t4 = ["aarch64-apple-darwin", "aarch64-unknown-linux-gnu", "x86_64-apple-darwin", "x86_64-unknown-linux-gnu"]
    cloud_tail = ["install.sh", "azuredeploy.json", "cloud-init.bundle.json", "cloudformation.yaml", "manifest.json"]

    def run_assemble(present_targets, intel, x64_art):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        dist = rt / "dist"
        dist.mkdir()
        for tgt in present_targets:
            name = f"imp-v0.9.0-{tgt}.tar.gz"
            data = f"payload-{tgt}\n".encode("utf-8")
            (dist / name).write_bytes(data)
            (dist / f"{name}.sha256").write_text(f"{hashlib.sha256(data).hexdigest()}  {name}\n", encoding="ascii")
        env = dict(os.environ, RUNNER_TEMP=str(rt), RELEASE_TAG="v0.9.0", INCLUDE_INTEL_MACOS=intel, X64_ARTIFACT=x64_art)
        res = subprocess.run(["bash", "-c", assemble_script], cwd=pub_ws, env=env, text=True, capture_output=True)
        sums = dist / "SHA256SUMS"
        names = [ln.split()[1] for ln in sums.read_text(encoding="utf-8").splitlines()] if sums.is_file() else []
        return res, names

    res, names = run_assemble(t3, "false", "")
    assert res.returncode == 0 and names == [f"imp-v0.9.0-{t}.tar.gz" for t in t3] + cloud_tail, (res.stderr, names)
    res, names = run_assemble(t4, "true", "release-x86_64-apple-darwin")
    assert res.returncode == 0 and names == [f"imp-v0.9.0-{t}.tar.gz" for t in t4] + cloud_tail, (res.stderr, names)
    assert run_assemble(t4, "false", "")[0].returncode != 0, "3-target assemble must reject stray 4th archive"
    assert run_assemble(t3, "false", "release-x86_64-apple-darwin")[0].returncode != 0, "3-target must reject x64_artifact"
    assert run_assemble(t3, "true", "release-x86_64-apple-darwin")[0].returncode != 0, "4-target must reject missing Intel archive"
    assert run_assemble(t4, "true", "")[0].returncode != 0, "4-target must reject empty x64_artifact"
    assert run_assemble(t3, "maybe", "")[0].returncode != 0, "assemble must reject invalid INCLUDE_INTEL_MACOS"

    # Execute publish release creation/update for 3-target, 4-target, and stale Intel draft cleanup.
    pub_script = step_by_name(jobs["publish"], "Create or update GitHub Release")["run"]
    intel_asset = "imp-v0.9.0-x86_64-apple-darwin.tar.gz"

    def run_publish(releases, intel):
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        (rt / "dist").mkdir()
        sp = rt / "state.json"
        sp.write_text(json.dumps({"releases": releases}), encoding="utf-8")
        lp = rt / "gh.log"
        env = dict(
            os.environ,
            PATH=f"{fbin}:{os.environ['PATH']}",
            GH_STUB_STATE=str(sp),
            GH_STUB_LOG=str(lp),
            GH_REPO="danielsuo/impromptu",
            RUNNER_TEMP=str(rt),
            RELEASE_TAG="v0.9.0",
            IS_DRAFT="false",
            IS_PRERELEASE="false",
            INCLUDE_INTEL_MACOS=intel,
            IS_SIGNED="false",
            TARGET_SHA="b" * 40,
        )
        res = subprocess.run(["bash", "-c", pub_script], cwd=rt, env=env, text=True, capture_output=True)
        calls = [json.loads(ln) for ln in lp.read_text(encoding="utf-8").splitlines()] if lp.is_file() else []
        return res, [c for c in calls if c[0] == "release"]

    res, rcalls = run_publish([], "false")
    assert res.returncode == 0 and len(rcalls) == 1 and rcalls[0][1] == "create", (res.stderr, rcalls)
    assert intel_asset not in rcalls[0] and all(f"imp-v0.9.0-{t}.tar.gz" in rcalls[0] for t in t3), rcalls
    res, rcalls = run_publish([], "true")
    assert res.returncode == 0 and len(rcalls) == 1 and intel_asset in rcalls[0], (res.stderr, rcalls)
    res, rcalls = run_publish([{"tag_name": "v0.9.0", "draft": True, "assets": [{"name": intel_asset}]}], "false")
    assert res.returncode == 0 and [c[1] for c in rcalls] == ["upload", "delete-asset", "edit"], (res.stderr, rcalls)
    assert intel_asset not in rcalls[0] and rcalls[1] == ["release", "delete-asset", "v0.9.0", intel_asset, "--yes"]
    res, rcalls = run_publish([{"tag_name": "v0.9.0", "draft": True, "assets": [{"name": "SHA256SUMS"}]}], "false")
    assert res.returncode == 0 and [c[1] for c in rcalls] == ["upload", "edit"], (res.stderr, rcalls)

    # Execute release-cache-warm.yml prepare.plan against stubbed `gh`, rendering
    # keys directly from release.yml and job names directly from warm-server.name.
    plan_script = step_by_id(wprep, "plan")["run"]
    rk = "202612224fe8"
    dh = "943369759a657bdc174278aa"
    def render_rel_key(os_name, tgt, rust_key=rk, deps_hash=dh):
        lld_suffix = "-lld" if tgt.endswith("-unknown-linux-gnu") else ""
        return (
            rel_restore["with"]["key"]
            .replace("${{ runner.os == 'Linux' && '-lld' || '' }}", lld_suffix)
            .replace("${{ matrix.os }}", os_name)
            .replace("${{ matrix.target }}", tgt)
            .replace("${{ steps.rust.outputs.cachekey }}", rust_key)
            .replace("${{ needs.prepare.outputs.deps_hash }}", deps_hash)
        )
    assert "-o1p2-lld-" in render_rel_key("ubuntu-24.04", "x86_64-unknown-linux-gnu")
    assert "-o1p2-lld-" in render_rel_key("ubuntu-24.04-arm", "aarch64-unknown-linux-gnu")
    assert "-o1p2-macos-26-" in render_rel_key("macos-26", "aarch64-apple-darwin")
    def render_warm_name(os_name, tgt, rust_key=rk, deps_hash=dh):
        return (
            wsrv["name"]
            .replace("${{ matrix.os }}", os_name)
            .replace("${{ matrix.target }}", tgt)
            .replace("${{ needs.prepare.outputs.rust_cachekey }}", rust_key)
            .replace("${{ needs.prepare.outputs.deps_hash }}", deps_hash)
        )
    def run_plan(state, event="push", intel="false", deps_hash=dh):
        lp = pathlib.Path(tempfile.mkdtemp(dir=tmp)) / "gh.log"
        res, kv = run_step(plan_script, state, {
            "GH_STUB_LOG": str(lp),
            "EVENT_NAME": event,
            "DEPS_HASH": deps_hash,
            "RUST_CACHEKEY": rk,
            "INCLUDE_INTEL_MACOS": intel,
        })
        calls = [json.loads(ln) for ln in lp.read_text(encoding="utf-8").splitlines()] if lp.is_file() else []
        return res, kv, calls

    exp_3 = [{"os": m["os"], "target": m["target"]} for m in matrix_inc]
    x64_m = jobs["build-macos-x64"]["strategy"]["matrix"]["include"][0]
    exp_4 = exp_3 + [{"os": x64_m["os"], "target": x64_m["target"]}]
    res, kv, _ = run_plan({"caches": []})
    assert res.returncode == 0 and kv["has_missing"] == "true" and json.loads(kv["warm_matrix"]) == exp_3, (res.stderr, kv)
    res, kv, _ = run_plan({"caches": []}, event="workflow_dispatch", intel="true")
    assert res.returncode == 0 and kv["has_missing"] == "true" and json.loads(kv["warm_matrix"]) == exp_4, (res.stderr, kv)
    all_warm = [{"ref": "refs/heads/main", "key": render_rel_key(c["os"], c["target"])} for c in exp_3]
    res, kv, calls = run_plan({"caches": all_warm})
    assert res.returncode == 0 and kv == {"has_missing": "false", "warm_matrix": "[]"}, (res.stderr, kv)
    assert not any("/runs?" in c[-1] for c in calls), f"all-warm plan must not poll active runs: {calls}"
    # Non-main cache ref is ignored; 2 warm + 1 missing emits only the missing target.
    two_warm = all_warm[:2] + [{"ref": "refs/tags/v0.9.0", "key": render_rel_key(exp_3[2]["os"], exp_3[2]["target"])}]
    res, kv, _ = run_plan({"caches": two_warm})
    assert res.returncode == 0 and json.loads(kv["warm_matrix"]) == [exp_3[2]], (res.stderr, kv)
    # Same-key in-flight warmer on push is NOT duplicated across any active status;
    # stale-key remains planned (queued behind active run); workflow_dispatch overrides.
    mac = exp_3[2]
    for active_st in ("in_progress", "queued", "waiting", "pending", "requested"):
        same_active = {
            "caches": all_warm[:2],
            "runs_by_status": {active_st: [{"id": 42}, {"id": 99}]},
            "jobs_by_run": {"99": [{"name": render_warm_name(mac["os"], mac["target"]), "status": active_st}]},
        }
        res, kv, _ = run_plan(same_active, event="push")
        assert res.returncode == 0 and kv == {"has_missing": "false", "warm_matrix": "[]"}, (active_st, res.stderr, kv)
    res, kv, _ = run_plan(same_active, event="workflow_dispatch")
    assert res.returncode == 0 and json.loads(kv["warm_matrix"]) == [mac], (res.stderr, kv)
    stale_active = {
        "caches": all_warm[:2],
        "runs_by_status": {"queued": [{"id": 98}]},
        "jobs_by_run": {"98": [{"name": render_warm_name(mac["os"], mac["target"], deps_hash="0" * 24), "status": "queued"}]},
    }
    res, kv, _ = run_plan(stale_active, event="push")
    assert res.returncode == 0 and json.loads(kv["warm_matrix"]) == [mac], (res.stderr, kv)
    assert run_plan({"caches": []}, intel="maybe")[0].returncode != 0
    assert run_plan({"caches": []}, deps_hash="not-a-hash")[0].returncode != 0

    # Execute release-cache-warm.yml stub & verify-pruned scripts against a synthetic workspace.
    stub_script = step_by_id(wsrv, "stub")["run"]
    verify_pruned_script = step_by_id(wsrv, "verify-pruned")["run"]
    sws = tmp / "stub_ws"
    (sws / "src").mkdir(parents=True)
    (sws / "tests").mkdir()
    (sws / "src" / "lib.rs").write_text("pub fn real() {}\n", encoding="utf-8")
    (sws / "src" / "main.rs").write_text("fn main() { real(); }\n", encoding="utf-8")
    (sws / "build.rs").write_text("fn main() { panic!(); }\n", encoding="utf-8")
    (sws / "tests" / "it.rs").write_text("#[test] fn keep() {}\n", encoding="utf-8")
    srt = tmp / "stub_rt"
    srt.mkdir()
    meta_file = srt / "meta_in.json"
    meta_payload = {"packages": [{"name": "impromptu", "targets": [
        {"name": "impromptu", "kind": ["lib"], "src_path": str(sws / "src" / "lib.rs")},
        {"name": "imp", "kind": ["bin"], "src_path": str(sws / "src" / "main.rs")},
        {"name": "build-script-build", "kind": ["custom-build"], "src_path": str(sws / "build.rs")},
        {"name": "it", "kind": ["test"], "src_path": str(sws / "tests" / "it.rs")},
    ]}]}
    meta_file.write_text(json.dumps(meta_payload), encoding="utf-8")
    cargo_stub = fbin / "cargo"
    cargo_stub.write_text('#!/bin/sh\ncat "$CARGO_STUB_META"\n', encoding="utf-8")
    cargo_stub.chmod(0o755)
    senv = dict(os.environ, PATH=f"{fbin}:{os.environ['PATH']}", CARGO_STUB_META=str(meta_file),
                GITHUB_WORKSPACE=str(sws), RUNNER_TEMP=str(srt), TARGET="x86_64-unknown-linux-gnu")
    # Prevent a caller's BASH_ENV from prepending ~/.cargo/bin ahead of the cargo stub.
    senv.pop("BASH_ENV", None)
    senv.pop("ENV", None)
    res = subprocess.run(["bash", "-c", stub_script], cwd=sws, env=senv, text=True, capture_output=True)
    assert res.returncode == 0, res.stderr
    assert (sws / "src" / "lib.rs").read_text(encoding="utf-8") == ""
    assert (sws / "src" / "main.rs").read_text(encoding="utf-8") == "fn main() {}\n"
    assert (sws / "build.rs").read_text(encoding="utf-8") == "fn main() {}\n"
    assert (sws / "tests" / "it.rs").read_text(encoding="utf-8") == "#[test] fn keep() {}\n"
    bad_meta = srt / "meta_bad.json"
    bad_meta.write_text(json.dumps({"packages": [{"name": "impromptu", "targets": [
        {"name": "impromptu", "kind": ["lib"], "src_path": str(tmp / "outside.rs")},
    ]}]}), encoding="utf-8")
    res = subprocess.run(["bash", "-c", stub_script], cwd=sws, env=dict(senv, CARGO_STUB_META=str(bad_meta)),
                         text=True, capture_output=True)
    assert res.returncode != 0 and not (tmp / "outside.rs").exists(), "stub must reject outside-workspace path"
    # Restore valid ws_meta.json and test verify-pruned (Cargo 1.101+ build/<pkg>/<hash>
    # layout as well as classic .fingerprint/<pkg>-<hash> and deps/ leftovers).
    (srt / "ws_meta.json").write_text(json.dumps(meta_payload), encoding="utf-8")
    trel = sws / "target" / "x86_64-unknown-linux-gnu" / "release"
    (trel / "build").mkdir(parents=True)
    assert subprocess.run(["bash", "-c", verify_pruned_script], cwd=sws, env=senv, capture_output=True).returncode != 0
    (trel / "build" / "serde" / "0123456789abcdef").mkdir(parents=True)
    res = subprocess.run(["bash", "-c", verify_pruned_script], cwd=sws, env=senv, text=True, capture_output=True)
    assert res.returncode == 0, res.stderr
    (trel / ".fingerprint").mkdir()
    (trel / "deps").mkdir()
    for bad_path, is_dir in (
        (trel / "build" / "impromptu", True),
        (trel / ".fingerprint" / "impromptu-0123456789abcdef", True),
        (trel / "deps" / "libimpromptu-0123456789abcdef.rlib", False),
        (trel / "imp", False),
    ):
        bad_path.mkdir() if is_dir else bad_path.write_bytes(b"x")
        res = subprocess.run(["bash", "-c", verify_pruned_script], cwd=sws, env=senv, capture_output=True)
        assert res.returncode != 0, f"verify-pruned must reject leftover {bad_path}"
        bad_path.rmdir() if is_dir else bad_path.unlink()
PY
  pass "release.yml & release-cache-warm.yml schema, 3/4-target modes, cache-key parity, fallbacks, SHA pins, bash -n"
else
  python3 - "${RELEASE_YML}" "${CACHE_WARM_YML}" <<'PY'
import pathlib, re, sys
for wf in sys.argv[1:]:
    lines = pathlib.Path(wf).read_text(encoding="utf-8").splitlines()
    in_run, run_indent = False, 0
    for ln, raw in enumerate(lines, 1):
        s = raw.strip()
        ind = len(raw) - len(raw.lstrip(" "))
        if in_run:
            if s and ind <= run_indent:
                in_run = False
            elif "${{" in raw:
                raise SystemExit(f"{wf}:{ln}: inline expression in run block")
        m = re.match(r"^\s*(?:-\s+)?run:\s*(.*)$", raw)
        if m:
            rest = m.group(1).strip()
            if rest in ("|", "|-", "|+", ">", ">-", ">+"):
                in_run, run_indent = True, ind
            elif "${{" in rest:
                raise SystemExit(f"{wf}:{ln}: inline expression in run block")
PY
  pass "release.yml & release-cache-warm.yml zero inline \${{}} in run blocks (PyYAML unavailable)"
fi

# 11b. install.sh against a 3-target default release (no x86_64-apple-darwin archive).
REL3="${TMP_ROOT}/rel3"
make_release "${REL3}" "v0.5.0" 1 "ok"
rm -f "${REL3}/download/v0.5.0/imp-v0.5.0-x86_64-apple-darwin.tar.gz"
grep -v 'x86_64-apple-darwin' "${REL3}/download/v0.5.0/SHA256SUMS" > "${REL3}/download/v0.5.0/SHA256SUMS.new"
mv "${REL3}/download/v0.5.0/SHA256SUMS.new" "${REL3}/download/v0.5.0/SHA256SUMS"
cp "${REL3}/download/v0.5.0/SHA256SUMS" "${REL3}/latest/download/SHA256SUMS"
R3_ARM_BIN="${TMP_ROOT}/r3_arm_bin"
make_uname_shim "${R3_ARM_BIN}" "Darwin" "arm64" 0
env -i HOME="${TMP_ROOT}/r3_h1" PATH="${R3_ARM_BIN}:${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${REL3}" IMP_INSTALL_DIR="${TMP_ROOT}/r3_out1" \
  IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 IMP_NO_SETUP=1 \
  "${POSIX_SH}" "${INSTALL_SH}" >/dev/null 2>&1
assert_eq "3-target release installs arm64 macOS" "imp 0.5.0 (aarch64-apple-darwin)" "$("${TMP_ROOT}/r3_out1/imp" --version)"
R3_X64_BIN="${TMP_ROOT}/r3_x64_bin"
make_uname_shim "${R3_X64_BIN}" "Darwin" "x86_64" 0
rc=0
out="$(env -i HOME="${TMP_ROOT}/r3_h2" PATH="${R3_X64_BIN}:${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${REL3}" IMP_INSTALL_DIR="${TMP_ROOT}/r3_out2" \
  IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 IMP_NO_SETUP=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "3-target release must fail closed on native x86_64-apple-darwin"
assert_contains "3-target missing Intel msg" "SHA256SUMS does not list an archive for target x86_64-apple-darwin" "${out}"
pass "install.sh handles 3-target release (arm64 installs, native Intel macOS fails closed)"

# 12. Tailscale M1 installer flags (--https-port, --pair) dry-run and non-TTY/--yes safety.
out="$(env -i HOME="${TMP_ROOT}/ts_dry_h" PATH="${PATH}" TMPDIR="${T1}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run --with-service --with-tailscale --https-port 8443 --pair --yes 2>&1)"
assert_contains "dry-run --https-port" "--https=8443" "${out}"
assert_contains "dry-run --pair" "imp pair" "${out}"
[[ ! -e "${TMP_ROOT}/ts_dry_h" ]] || fail "--dry-run --pair must not create HOME"
rc=0
env -i HOME="${TMP_ROOT}/ts_bad_h" PATH="${PATH}" TMPDIR="${T1}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run --https-port 0 >/dev/null 2>&1 || rc=$?
[[ "${rc}" -ne 0 ]] || fail "--https-port 0 must fail"
pass "install.sh --https-port and --pair dry-run & validation"

# 13. Automatic first-time interactive `imp up --setup </dev/tty` guards & regression tests.
help_out="$("${POSIX_SH}" "${INSTALL_SH}" --help)"
assert_contains "help lists --no-setup" "--no-setup" "${help_out}"
assert_contains "help lists IMP_NO_SETUP" "IMP_NO_SETUP" "${help_out}"
rc=0
out="$(env -i HOME="${TMP_ROOT}/bad_nosetup_h" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_NO_SETUP=maybe "${POSIX_SH}" "${INSTALL_SH}" --dry-run 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "IMP_NO_SETUP=maybe must fail"
assert_contains "invalid IMP_NO_SETUP msg" "invalid boolean value 'maybe'" "${out}"

SETUP_REL="${TMP_ROOT}/setup_rel"
LEGACY_REL="${TMP_ROOT}/setup_legacy_rel"
make_release "${SETUP_REL}" "v0.7.0" 1 setup
make_release "${LEGACY_REL}" "v0.6.0" 1 setup_legacy
SETUP_LINUX_SHIM="${TMP_ROOT}/setup_shim_linux"
SETUP_MAC_SHIM="${TMP_ROOT}/setup_shim_mac"
make_uname_shim "${SETUP_LINUX_SHIM}" "Linux" "x86_64" 0
make_uname_shim "${SETUP_MAC_SHIM}" "Darwin" "arm64" 0
# Keep section 13 hermetic on hosts with a real running Tailscale or Tailscale.app.
for shim_dir in "${SETUP_LINUX_SHIM}" "${SETUP_MAC_SHIM}"; do
  printf '#!/bin/sh\nprintf '\''{"BackendState":"Stopped"}\\n'\''\n' > "${shim_dir}/tailscale"
  chmod 0755 "${shim_dir}/tailscale"
done

# Non-TTY piped install skips auto-setup cleanly and prints configure hint.
NT_HOME="${TMP_ROOT}/setup_nontty"
NT_LOG="${TMP_ROOT}/setup_nontty.log"
mkdir -p "${NT_HOME}"
out="$(cat "${INSTALL_SH}" | env -i HOME="${NT_HOME}" PATH="${SETUP_LINUX_SHIM}:${PATH}" \
  TMPDIR="${T1}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 \
  IMP_NO_MODIFY_PATH=1 IMP_TEST_SETUP_LOG="${NT_LOG}" IMP_TEST_SETUP_READ=1 \
  "${POSIX_SH}" 2>&1)"
assert_contains "non-TTY configure hint" "Run 'imp up --setup' to configure Impromptu." "${out}"
assert_not_contains "non-TTY skips bare setup" "setup stdin_tty=" "$(cat "${NT_LOG}")"

# Real-PTY piped `install.sh | sh` matrix (stdin is a pipe, stdout/stderr are a PTY).
python3 - "${POSIX_SH}" "${INSTALL_SH}" "${TMP_ROOT}" "${PATH}" \
  "${SETUP_LINUX_SHIM}" "${SETUP_MAC_SHIM}" "${SETUP_REL}" "${LEGACY_REL}" <<'PY'
import fcntl
import os
import pathlib
import pty
import select
import subprocess
import sys
import termios
import threading
import time

(
    posix_sh,
    install_sh,
    tmp_root_s,
    base_path,
    linux_shim,
    mac_shim,
    setup_rel,
    legacy_rel,
) = sys.argv[1:9]

tmp_root = pathlib.Path(tmp_root_s)
script_bytes = pathlib.Path(install_sh).read_bytes()
UPGRADE_HINT = "Updated imp — run 'imp up --setup' to reconfigure."
CONFIGURE_HINT = "Run 'imp up --setup' to configure Impromptu."


def run_piped_pty(
    name,
    *,
    args=(),
    extra_env=None,
    rel=setup_rel,
    shim=linux_shim,
    ctty=True,
    create_home=True,
    tty_input=None,
    send_ctrl_c=False,
    modify_path=False,
    setup_fn=None,
):
    home = tmp_root / f"pty_{name}_home"
    tdir = tmp_root / f"pty_{name}_tmp"
    log_path = tmp_root / f"pty_{name}.log"
    tdir.mkdir(parents=True, exist_ok=True)
    if create_home:
        home.mkdir(parents=True, exist_ok=True)
    if setup_fn is not None:
        setup_fn(home)

    env = {
        "HOME": str(home),
        "PATH": f"{shim}:{base_path}",
        "TMPDIR": str(tdir),
        "SHELL": "/bin/bash",
        "IMP_RELEASE_BASE_URL": f"file://{rel}",
        "IMP_SKIP_DEPS": "1",
        "IMP_TEST_SETUP_LOG": str(log_path),
    }
    if not modify_path:
        env["IMP_NO_MODIFY_PATH"] = "1"
    if extra_env:
        env.update(extra_env)

    def _preexec():
        os.setsid()
        if ctty:
            fcntl.ioctl(1, termios.TIOCSCTTY, 0)

    master, slave = pty.openpty()
    cmd = [posix_sh, "-s", "--", *args] if args else [posix_sh]
    proc = subprocess.Popen(
        cmd,
        stdin=subprocess.PIPE,
        stdout=slave,
        stderr=slave,
        env=env,
        close_fds=True,
        preexec_fn=_preexec,
    )
    os.close(slave)

    # Feed install.sh (>64 KiB) from a thread so stdin stays a real pipe without deadlock.
    def _feed():
        try:
            assert proc.stdin is not None
            proc.stdin.write(script_bytes)
            proc.stdin.close()
        except BrokenPipeError:
            pass

    feeder = threading.Thread(target=_feed, daemon=True)
    feeder.start()

    buf = bytearray()
    sent_input = False
    sent_int = False
    deadline = time.monotonic() + 20.0
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            proc.kill()
            os.close(master)
            raise AssertionError(
                f"{name}: timed out after 20s; output:\n{buf.decode('utf-8', 'replace')}"
            )
        r, _, _ = select.select([master], [], [], min(1.0, remaining))
        if r:
            try:
                chunk = os.read(master, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf.extend(chunk)
            if tty_input is not None and not sent_input and b"SETUP_PROMPT" in buf:
                os.write(master, tty_input)
                sent_input = True
            if send_ctrl_c and not sent_int and b"SETUP_WAIT_INT" in buf:
                os.write(master, b"\x03")
                sent_int = True
        elif proc.poll() is not None:
            break

    os.close(master)
    rc = proc.wait(timeout=10)
    feeder.join(timeout=5)
    out = buf.decode("utf-8", "replace")
    log_lines = log_path.read_text(encoding="utf-8").splitlines() if log_path.exists() else []
    assert list(tdir.iterdir()) == [], f"{name}: leftover tmp entries: {list(tdir.iterdir())}"
    return rc, out, log_lines, home


def write_cfg(path, text="# existing\n[ui]\nport = 8123\n"):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


# Fresh interactive piped install runs `imp up --setup </dev/tty` even after `up --init-only`
# creates the starter config.toml, reads from /dev/tty, and cleans tmp beforehand.
rc, out, calls, home = run_piped_pty(
    "fresh",
    extra_env={"IMP_TEST_SETUP_READ": "1"},
    tty_input=b"hello-from-tty\n",
    modify_path=True,
)
assert rc == 0, f"fresh rc={rc}:\n{out}"
assert calls == ["up --init-only", "setup stdin_tty=1 tmp_empty=1 input=hello-from-tty"], calls
assert (home / ".local/bin/imp").is_file()
assert 'export PATH="$HOME/.local/bin:$PATH"' in (home / ".bashrc").read_text(encoding="utf-8")
assert UPGRADE_HINT not in out and CONFIGURE_HINT not in out, out

# IMP_NO_SETUP=0 explicitly keeps auto-setup enabled (matches is_truthy convention).
rc, out, calls, _ = run_piped_pty("no_setup_zero", extra_env={"IMP_NO_SETUP": "0"})
assert rc == 0, f"no_setup_zero rc={rc}:\n{out}"
assert calls == ["up --init-only", "setup stdin_tty=1 tmp_empty=1 input="], calls

# Upgrade with existing Linux ~/.config/impromptu/config.toml skips auto-setup.
rc, out, calls, home = run_piped_pty(
    "upgrade_linux",
    setup_fn=lambda h: write_cfg(h / ".config/impromptu/config.toml"),
)
assert rc == 0, f"upgrade_linux rc={rc}:\n{out}"
assert calls == ["up --init-only"], calls
assert UPGRADE_HINT in out, out
assert "port = 8123" in (home / ".config/impromptu/config.toml").read_text(encoding="utf-8")

# Upgrade with existing macOS ~/Library/Application Support/impromptu/config.toml skips.
rc, out, calls, _ = run_piped_pty(
    "upgrade_macos",
    shim=mac_shim,
    setup_fn=lambda h: write_cfg(h / "Library/Application Support/impromptu/config.toml"),
)
assert rc == 0, f"upgrade_macos rc={rc}:\n{out}"
assert calls == ["up --init-only"], calls
assert UPGRADE_HINT in out, out

# XDG_CONFIG_HOME is respected (both existing XDG config -> skip, and empty XDG -> run).
xdg_existing = tmp_root / "pty_xdg_existing"
write_cfg(xdg_existing / "impromptu/config.toml")
rc, out, calls, _ = run_piped_pty(
    "upgrade_xdg",
    extra_env={"XDG_CONFIG_HOME": str(xdg_existing)},
)
assert rc == 0, f"upgrade_xdg rc={rc}:\n{out}"
assert calls == ["up --init-only"], calls
assert UPGRADE_HINT in out, out

xdg_empty = tmp_root / "pty_xdg_empty"
xdg_empty.mkdir(parents=True, exist_ok=True)
rc, out, calls, _ = run_piped_pty(
    "fresh_xdg_overrides_home",
    extra_env={"XDG_CONFIG_HOME": str(xdg_empty)},
    setup_fn=lambda h: write_cfg(h / ".config/impromptu/config.toml"),
)
assert rc == 0, f"fresh_xdg_overrides_home rc={rc}:\n{out}"
assert calls == ["up --init-only", "setup stdin_tty=1 tmp_empty=1 input="], calls

# CI, IMP_NO_SETUP=1, --no-setup, --yes, and PTY without controlling TTY all skip cleanly.
for case_name, kwargs in (
    ("ci_true", {"extra_env": {"CI": "true"}}),
    ("env_no_setup", {"extra_env": {"IMP_NO_SETUP": "1"}}),
    ("flag_no_setup", {"args": ("--no-setup",)}),
    ("flag_yes", {"args": ("--yes",)}),
    ("pty_no_ctty", {"ctty": False}),
):
    rc, out, calls, _ = run_piped_pty(case_name, **kwargs)
    assert rc == 0, f"{case_name} rc={rc}:\n{out}"
    assert calls == ["up --init-only"], f"{case_name}: {calls}"
    assert CONFIGURE_HINT in out, f"{case_name}:\n{out}"

# Explicit add-on flag skips bare guided setup so users are not prompted twice.
rc, out, calls, _ = run_piped_pty("with_service", args=("--with-service",))
assert rc == 0, f"with_service rc={rc}:\n{out}"
assert len(calls) == 2 and calls[0] == "up --init-only" and calls[1].startswith("up --service"), calls
assert CONFIGURE_HINT in out, out

# --dry-run on an interactive PTY reports planned setup without touching HOME or running imp.
rc, out, calls, home = run_piped_pty("dry_run", args=("--dry-run",), create_home=False)
assert rc == 0, f"dry_run rc={rc}:\n{out}"
assert calls == [], calls
assert not home.exists(), "dry-run must not create HOME"
assert "imp up --setup </dev/tty" in out, out

# Older pinned release without guided bare `imp up --setup` skips with warning and exits 0.
rc, out, calls, home = run_piped_pty("legacy_bin", rel=legacy_rel)
assert rc == 0, f"legacy_bin rc={rc}:\n{out}"
assert calls == ["up --init-only"], calls
assert "does not include guided 'imp up --setup'" in out, out
assert (home / ".local/bin/imp").is_file()

# Non-zero setup exit and real Ctrl-C propagate status while preserving binary and PATH.
for case_name, kwargs, want_rc in (
    ("setup_rc_130", {"extra_env": {"IMP_TEST_SETUP_RC": "130"}}, 130),
    ("setup_ctrl_c", {"extra_env": {"IMP_TEST_SETUP_WAIT_INT": "1"}, "send_ctrl_c": True}, 130),
):
    rc, out, calls, home = run_piped_pty(case_name, modify_path=True, **kwargs)
    assert rc == want_rc, f"{case_name}: expected rc={want_rc}, got {rc}:\n{out}"
    assert "imp remains installed at" in out, f"{case_name}:\n{out}"
    imp_bin = home / ".local/bin/imp"
    ver = subprocess.check_output([str(imp_bin), "--version"], text=True).strip()
    assert ver == "imp 0.7.0 (x86_64-unknown-linux-gnu)", ver
    assert 'export PATH="$HOME/.local/bin:$PATH"' in (home / ".bashrc").read_text(encoding="utf-8")
PY
pass "automatic first-time interactive imp up --setup </dev/tty guards, XDG/macOS, and Ctrl-C safety"

# 14. Sentinel-fenced PATH idempotency, --release install.toml receipt, and flag validation.
FENCE_HOME="${TMP_ROOT}/fence_home"
mkdir -p "${FENCE_HOME}"
printf '# user header\nalias ll="ls -la"\n' > "${FENCE_HOME}/.zshrc"
env -i HOME="${FENCE_HOME}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/zsh" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --release --yes >/dev/null 2>&1
FENCE_META="${FENCE_HOME}/.config/impromptu/install.toml"
FENCE_CFG="${FENCE_HOME}/.config/impromptu/config.toml"
[[ -f "${FENCE_META}" ]] || fail "expected install.toml after --release"
assert_eq "install.toml mode 600" "600" "$(stat -c '%a' "${FENCE_META}" 2>/dev/null || stat -f '%Lp' "${FENCE_META}")"
assert_contains "install.toml release channel" 'channel = "release"' "$(cat "${FENCE_META}")"
assert_contains "install.toml release version" 'version = "v0.4.1"' "$(cat "${FENCE_META}")"
assert_not_contains "install.toml omits file:// base url" "file://" "$(cat "${FENCE_META}")"
assert_eq "zshrc begin sentinel once" "1" "$(grep -Fcx '# >>> impromptu >>>' "${FENCE_HOME}/.zshrc")"
assert_eq "zshrc end sentinel once" "1" "$(grep -Fcx '# <<< impromptu <<<' "${FENCE_HOME}/.zshrc")"
# shellcheck disable=SC2016
assert_eq "zshrc PATH line once" "1" "$(grep -Fcx 'export PATH="$HOME/.local/bin:$PATH"' "${FENCE_HOME}/.zshrc")"

printf '# custom user config\n[ui]\nport = 8321\n' > "${FENCE_CFG}"
cp "${FENCE_CFG}" "${TMP_ROOT}/fence_cfg.ref"
cp "${FENCE_META}" "${TMP_ROOT}/fence_meta.ref"
cp "${FENCE_HOME}/.zshrc" "${TMP_ROOT}/fence_zshrc.ref"
out="$(env -i HOME="${FENCE_HOME}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/zsh" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --channel release --yes 2>&1)"
assert_contains "fenced re-run PATH already present" "PATH entry already present" "${out}"
cmp -s "${TMP_ROOT}/fence_cfg.ref" "${FENCE_CFG}" || fail "config.toml changed on --release re-run"
cmp -s "${TMP_ROOT}/fence_meta.ref" "${FENCE_META}" || fail "install.toml changed on --release re-run"
cmp -s "${TMP_ROOT}/fence_zshrc.ref" "${FENCE_HOME}/.zshrc" || fail ".zshrc changed on --release re-run"

# Changing --install-dir updates the fenced block in place without duplicating sentinels or losing user lines.
printf '# user footer\n' >> "${FENCE_HOME}/.zshrc"
env -i HOME="${FENCE_HOME}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/zsh" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --release --install-dir "${FENCE_HOME}/alt bin" --yes >/dev/null 2>&1
assert_eq "zshrc begin sentinel still once" "1" "$(grep -Fcx '# >>> impromptu >>>' "${FENCE_HOME}/.zshrc")"
assert_eq "zshrc end sentinel still once" "1" "$(grep -Fcx '# <<< impromptu <<<' "${FENCE_HOME}/.zshrc")"
assert_eq "zshrc updated PATH line once" "1" "$(grep -Fcx "export PATH='${FENCE_HOME}/alt bin':\"\$PATH\"" "${FENCE_HOME}/.zshrc")"
# shellcheck disable=SC2016
assert_eq "zshrc old PATH line removed" "0" "$(grep -Fcx 'export PATH="$HOME/.local/bin:$PATH"' "${FENCE_HOME}/.zshrc" || true)"
assert_contains "zshrc keeps header" 'alias ll="ls -la"' "$(cat "${FENCE_HOME}/.zshrc")"
assert_contains "zshrc keeps footer" '# user footer' "$(cat "${FENCE_HOME}/.zshrc")"

# Legacy unfenced exact PATH line is preserved without duplication; malformed sentinel is left untouched.
LEG_HOME="${TMP_ROOT}/legacy_path_home"
mkdir -p "${LEG_HOME}"
# shellcheck disable=SC2016
printf '# Added by Impromptu installer\nexport PATH="$HOME/.local/bin:$PATH"\n' > "${LEG_HOME}/.bashrc"
cp "${LEG_HOME}/.bashrc" "${TMP_ROOT}/legacy_bashrc.ref"
env -i HOME="${LEG_HOME}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --release --yes >/dev/null 2>&1
cmp -s "${TMP_ROOT}/legacy_bashrc.ref" "${LEG_HOME}/.bashrc" || fail "legacy PATH line was duplicated"

MAL_HOME="${TMP_ROOT}/malformed_path_home"
mkdir -p "${MAL_HOME}"
printf '# >>> impromptu >>>\nexport KEEP_ME=1\n' > "${MAL_HOME}/.bashrc"
cp "${MAL_HOME}/.bashrc" "${TMP_ROOT}/mal_bashrc.ref"
out="$(env -i HOME="${MAL_HOME}" PATH="${PATH}" TMPDIR="${T1}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --release --yes 2>&1)"
assert_contains "malformed sentinel warns" "unmatched" "${out}"
cmp -s "${TMP_ROOT}/mal_bashrc.ref" "${MAL_HOME}/.bashrc" || fail "malformed sentinel rc was modified"

# Symlinked install.toml is refused without overwriting target.
SYM_HOME="${TMP_ROOT}/sym_meta_home"
mkdir -p "${SYM_HOME}/.config/impromptu"
printf 'keep-target\n' > "${TMP_ROOT}/sym_target.toml"
ln -s "${TMP_ROOT}/sym_target.toml" "${SYM_HOME}/.config/impromptu/install.toml"
rc=0
env -i HOME="${SYM_HOME}" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" --release --yes >/dev/null 2>&1 || rc=$?
[[ "${rc}" -ne 0 ]] || fail "symlinked install.toml must be rejected"
assert_eq "symlink target untouched" "keep-target" "$(cat "${TMP_ROOT}/sym_target.toml")"

# --tailscale / --tailscale-port / --ui-port / --channel dry-run and raw authkey rejection.
out="$(env -i HOME="${TMP_ROOT}/ts_alias_h" PATH="${PATH}" TMPDIR="${T1}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run --channel=head --src-dir "${TMP_ROOT}/my-src" \
  --tailscale --tailscale-port 8443 --ui-port 7788 --yes 2>&1)"
assert_contains "dry-run --channel=head meta" 'channel = "head"' "${out}"
assert_contains "dry-run --src-dir" "${TMP_ROOT}/my-src" "${out}"
assert_contains "dry-run --tailscale-port/--ui-port" "tailscale serve --bg --https=8443 http://127.0.0.1:7788" "${out}"
[[ ! -e "${TMP_ROOT}/ts_alias_h" ]] || fail "--dry-run must not touch HOME"
rc=0
out="$(env -i HOME="${TMP_ROOT}/ts_raw_h" PATH="${PATH}" TMPDIR="${T1}" \
  "${POSIX_SH}" "${INSTALL_SH}" --tailscale --tailscale-authkey=tskey-secret-123 --dry-run 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "raw --tailscale-authkey must be rejected"
assert_contains "raw authkey hints file" "--tailscale-authkey-file" "${out}"
assert_not_contains "raw authkey not echoed" "tskey-secret-123" "${out}"
pass "sentinel-fenced PATH idempotency, install.toml release receipt, and new flag validation"

# 15. Default Tailscale auto-discovery, --no-tailscale opt-out, non-fatal :443/DNS handling,
#     bounded <=2s probe (incl. portable no-timeout watchdog), and macOS Tailscale.app fallback.
assert_contains "help lists --no-tailscale" "--no-tailscale" "${help_out}"
assert_contains "help lists IMP_NO_TAILSCALE" "IMP_NO_TAILSCALE" "${help_out}"
for bad_pair in "--tailscale --no-tailscale" "--with-tailscale --no-tailscale" "--no-tailscale --tailscale"; do
  rc=0
  # shellcheck disable=SC2086
  out="$(env -i HOME="${TMP_ROOT}/tsa_bad" PATH="${PATH}" TMPDIR="${T1}" \
    "${POSIX_SH}" "${INSTALL_SH}" --dry-run ${bad_pair} 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "expected conflict for ${bad_pair}"
  assert_contains "conflict msg (${bad_pair})" "mutually exclusive" "${out}"
done
rc=0
out="$(env -i HOME="${TMP_ROOT}/tsa_bad" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_TAILSCALE=1 "${POSIX_SH}" "${INSTALL_SH}" --dry-run --no-tailscale 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "expected conflict for IMP_TAILSCALE=1 + --no-tailscale"
assert_contains "env conflict msg" "mutually exclusive" "${out}"
rc=0
out="$(env -i HOME="${TMP_ROOT}/tsa_bad" PATH="${PATH}" TMPDIR="${T1}" \
  IMP_NO_TAILSCALE=maybe "${POSIX_SH}" "${INSTALL_SH}" --dry-run 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "IMP_NO_TAILSCALE=maybe must fail"
assert_contains "invalid IMP_NO_TAILSCALE msg" "invalid boolean value 'maybe'" "${out}"

TSA_MIN_NOTO="${TMP_ROOT}/tsa_min_noto"
TSA_MIN="${TMP_ROOT}/tsa_min"
mkdir -p "${TSA_MIN_NOTO}" "${TSA_MIN}"
for t in sh awk basename cat chmod cp dirname env grep gzip head id ln mkdir mktemp mv rm sed sha256sum shasum sleep tail tar tr uname wc; do
  tp="$(command -v "${t}" || true)"
  if [[ -n "${tp}" ]]; then
    ln -sf "${tp}" "${TSA_MIN_NOTO}/${t}"
    ln -sf "${tp}" "${TSA_MIN}/${t}"
  fi
done
tp_timeout="$(command -v timeout || true)"
[[ -n "${tp_timeout}" ]] && ln -sf "${tp_timeout}" "${TSA_MIN}/timeout"

TSA_LINUX_SHIM="${TMP_ROOT}/tsa_linux_shim"
TSA_MAC_SHIM="${TMP_ROOT}/tsa_mac_shim"
make_uname_shim "${TSA_LINUX_SHIM}" "Linux" "x86_64" 0
make_uname_shim "${TSA_MAC_SHIM}" "Darwin" "arm64" 0

TSA_BIN="${TMP_ROOT}/tsa_bin"
TSA_ALL_LOG="${TMP_ROOT}/tsa_all.log"
TSA_MUT_LOG="${TMP_ROOT}/tsa_mut.log"
TSA_SETUP_LOG="${TMP_ROOT}/tsa_setup.log"
TSA_STATE="${TMP_ROOT}/tsa_state.json"
TSA_PROBE_MODE="${TMP_ROOT}/tsa_probe_mode"
TSA_SERVING="${TMP_ROOT}/tsa_serving"
TSA_HOME="${TMP_ROOT}/tsa_home"
TSA_TMP="${TMP_ROOT}/tsa_tmp"
TSA_NO_APP="${TMP_ROOT}/tsa_no_app"
mkdir -p "${TSA_BIN}" "${TSA_HOME}" "${TSA_TMP}"
printf 'ok\n' > "${TSA_PROBE_MODE}"
cat > "${TSA_BIN}/tailscale" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> '${TSA_ALL_LOG}'
if [ "\${1:-}" = "status" ] && [ "\${2:-}" = "--json" ]; then
  case "\$(cat '${TSA_PROBE_MODE}')" in
    fail) exit 1 ;;
    hang) exec sleep 30 ;;
  esac
  cat '${TSA_STATE}'
  exit 0
fi
printf '%s\n' "\$*" >> '${TSA_MUT_LOG}'
exit 0
EOF
chmod 0755 "${TSA_BIN}/tailscale"

# 15a. --dry-run describes auto-discovery / opt-out without invoking tailscale.
: > "${TSA_ALL_LOG}"
out="$(env -i HOME="${TMP_ROOT}/tsa_dry" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" TMPDIR="${TSA_TMP}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run 2>&1)"
assert_contains "dash dry-run auto-discover" "auto-discover running node" "${out}"
out="$(env -i HOME="${TMP_ROOT}/tsa_dry" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" TMPDIR="${TSA_TMP}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run --no-tailscale 2>&1)"
assert_contains "dash dry-run --no-tailscale" "skip auto-discovery (--no-tailscale)" "${out}"
out="$(env -i HOME="${TMP_ROOT}/tsa_dry" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" TMPDIR="${TSA_TMP}" \
  "${POSIX_SH}" "${INSTALL_SH}" --dry-run --no-setup 2>&1)"
assert_contains "dash dry-run --no-setup" "skip auto-discovery (--no-setup)" "${out}"
assert_eq "dash dry-run zero tailscale calls" "" "$(cat "${TSA_ALL_LOG}")"

# 15b. Plain install.sh + Running Tailscale auto-discovers and configures idempotently (piped, dash).
printf '{"BackendState":"Running","Self":{"DNSName":"dashbox.tail77.ts.net."}}\n' > "${TSA_STATE}"
rm -f "${TSA_SERVING}"
: > "${TSA_ALL_LOG}"; : > "${TSA_MUT_LOG}"; : > "${TSA_SETUP_LOG}"
out="$(cat "${INSTALL_SH}" | env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=ok IMP_TEST_TS_SERVING="${TSA_SERVING}" IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" \
  TAILSCALE_AUTHKEY="tskey-dash-ignore" "${POSIX_SH}" 2>&1)"
assert_eq "dash auto fresh invokes serve once" "serve --bg --https=443 http://127.0.0.1:7700" "$(cat "${TSA_MUT_LOG}")"
assert_contains "dash auto fresh logs up --tailscale" "up --tailscale" "$(cat "${TSA_SETUP_LOG}")"
assert_contains "dash auto fresh prints https url" "https://dashbox.tail77.ts.net" "${out}"
assert_contains "dash auto fresh prints QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
assert_not_contains "dash auto fresh never calls funnel" "funnel" "$(cat "${TSA_ALL_LOG}")"
assert_not_contains "dash auto fresh never leaks key" "tskey-dash-ignore" "${out}"

: > "${TSA_MUT_LOG}"; : > "${TSA_SETUP_LOG}"
out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN_NOTO}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=ok IMP_TEST_TS_SERVING="${TSA_SERVING}" IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "dash auto re-run idempotent (zero serve)" "" "$(cat "${TSA_MUT_LOG}")"
assert_contains "dash auto re-run prints url" "https://dashbox.tail77.ts.net" "${out}"
assert_contains "dash auto re-run prints QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
assert_not_contains "dash auto re-run no Terminated" "Terminated" "${out}"

# 15c. Running + busy :443, busy :8443, MagicDNS/HTTPS disabled, and Linux operator error are non-fatal.
: > "${TSA_MUT_LOG}"
out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=conflict "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "dash auto busy :443 zero serve" "" "$(cat "${TSA_MUT_LOG}")"
assert_contains "dash auto busy :443 warns --tailscale-port 8443" "--tailscale-port 8443" "${out}"
assert_contains "dash auto busy :443 warns imp up --tailscale" "imp up --tailscale --https-port 8443" "${out}"
assert_not_contains "dash auto busy :443 suppresses raw error" "error: Tailscale Serve" "${out}"
"${TSA_HOME}/.local/bin/imp" --version >/dev/null

out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=conflict "${POSIX_SH}" "${INSTALL_SH}" --tailscale-port 8443 2>&1)"
assert_contains "dash auto busy :8443 suggests 10000" "--tailscale-port 10000" "${out}"

out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=no_https "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_contains "dash auto no_https warns admin link" "https://login.tailscale.com/admin/dns" "${out}"

out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=no_operator "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_contains "dash auto no_operator warns --operator" "sudo tailscale set --operator=" "${out}"

# 15d. --no-tailscale, IMP_NO_TAILSCALE=1, --no-setup, and legacy imp skip Running Tailscale completely.
for skip_case in flag env no_setup legacy; do
  : > "${TSA_ALL_LOG}"; : > "${TSA_SETUP_LOG}"
  case "${skip_case}" in
    flag)
      out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
        TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
        IMP_TEST_TS_MODE=ok IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" \
        "${POSIX_SH}" "${INSTALL_SH}" --no-tailscale 2>&1)"
      ;;
    env)
      out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
        TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
        IMP_NO_TAILSCALE=1 IMP_TEST_TS_MODE=ok IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" \
        "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
      ;;
    no_setup)
      out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
        TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
        IMP_TEST_TS_MODE=ok IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" \
        "${POSIX_SH}" "${INSTALL_SH}" --no-setup 2>&1)"
      ;;
    legacy)
      out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
        TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
        "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
      ;;
  esac
  assert_eq "dash skip (${skip_case}) zero tailscale calls" "" "$(cat "${TSA_ALL_LOG}")"
  assert_not_contains "dash skip (${skip_case}) no up --tailscale" "up --tailscale" "$(cat "${TSA_SETUP_LOG}")"
  assert_not_contains "dash skip (${skip_case}) silent" "Tailscale" "${out}"
done

# 15e. NeedsLogin, Stopped, NoState, unreachable, and missing skip silently without prompting.
for ts_state in NeedsLogin Stopped NoState; do
  : > "${TSA_ALL_LOG}"; : > "${TSA_MUT_LOG}"; : > "${TSA_SETUP_LOG}"
  printf '{"BackendState":"%s"}\n' "${ts_state}" > "${TSA_STATE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
    TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    IMP_TEST_TS_MODE=ok IMP_TEST_SETUP_LOG="${TSA_SETUP_LOG}" TAILSCALE_AUTHKEY="tskey-dash-ignore" \
    "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
  assert_eq "dash ${ts_state} only probes status --json" "status --json" "$(cat "${TSA_ALL_LOG}")"
  assert_eq "dash ${ts_state} zero mutating calls" "" "$(cat "${TSA_MUT_LOG}")"
  assert_not_contains "dash ${ts_state} no up --tailscale" "up --tailscale" "$(cat "${TSA_SETUP_LOG}")"
  assert_not_contains "dash ${ts_state} silent" "Tailscale" "${out}"
  assert_not_contains "dash ${ts_state} no warning" "[imp-install] warning:" "${out}"
  assert_not_contains "dash ${ts_state} no prompt" "[y/N]" "${out}"
done

: > "${TSA_ALL_LOG}"; : > "${TSA_MUT_LOG}"
printf 'fail\n' > "${TSA_PROBE_MODE}"
out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=ok "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "dash unreachable only probes" "status --json" "$(cat "${TSA_ALL_LOG}")"
assert_not_contains "dash unreachable silent" "Tailscale" "${out}"
assert_not_contains "dash unreachable no warning" "[imp-install] warning:" "${out}"

out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TAILSCALE_APP_CLI="${TSA_NO_APP}" IMP_TEST_TS_MODE=ok "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_not_contains "dash missing silent" "Tailscale" "${out}"
assert_not_contains "dash missing no warning" "[imp-install] warning:" "${out}"
assert_not_contains "dash missing no prompt" "[y/N]" "${out}"

# 15f. Hung probe is bounded (<= 2s) and silent under both timeout and portable sleep watchdog.
printf 'hang\n' > "${TSA_PROBE_MODE}"
for min_dir in "${TSA_MIN}" "${TSA_MIN_NOTO}"; do
  : > "${TSA_MUT_LOG}"
  tsa_t0="${SECONDS}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${min_dir}" \
    TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    IMP_TEST_TS_MODE=ok "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
  tsa_elapsed=$((SECONDS - tsa_t0))
  [[ "${tsa_elapsed}" -lt 8 ]] || fail "dash hung probe (${min_dir}) took ${tsa_elapsed}s"
  assert_eq "dash hung zero mutating calls" "" "$(cat "${TSA_MUT_LOG}")"
  assert_not_contains "dash hung silent" "Tailscale" "${out}"
  assert_not_contains "dash hung no warning" "[imp-install] warning:" "${out}"
  assert_not_contains "dash hung no Terminated" "Terminated" "${out}"
done
printf 'ok\n' > "${TSA_PROBE_MODE}"

# 15g. macOS Tailscale.app/Contents/MacOS/Tailscale CLI fallback (no tailscale in PATH).
TSA_MAC_HOME="${TMP_ROOT}/tsa_mac_home"
TSA_MAC_APP="${TMP_ROOT}/fake_apps/Tailscale.app/Contents/MacOS/Tailscale"
mkdir -p "${TSA_MAC_HOME}" "$(dirname "${TSA_MAC_APP}")"
cp "${TSA_BIN}/tailscale" "${TSA_MAC_APP}"
chmod 0755 "${TSA_MAC_APP}"
printf '{"BackendState":"Running","Self":{"DNSName":"dashbox.tail77.ts.net."}}\n' > "${TSA_STATE}"
rm -f "${TSA_SERVING}"
: > "${TSA_MUT_LOG}"
out="$(env -i HOME="${TSA_MAC_HOME}" PATH="${TSA_MAC_SHIM}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TAILSCALE_APP_CLI="${TSA_MAC_APP}" IMP_TEST_TS_MODE=ok IMP_TEST_TS_SERVING="${TSA_SERVING}" \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "dash macOS app fallback invokes serve" "serve --bg --https=443 http://127.0.0.1:7700" "$(cat "${TSA_MUT_LOG}")"
assert_contains "dash macOS app fallback prints url" "https://dashbox.tail77.ts.net" "${out}"
assert_contains "dash macOS app fallback prints QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
assert_eq "dash macOS app fallback cleans tmp" "" "$(ls -A "${TSA_TMP}")"

# 15g2. macOS split-brain: stopped Homebrew `tailscale` on PATH + running Tailscale.app CLI.
TSA_BREW_BIN="${TMP_ROOT}/tsa_brew_bin"
TSA_BREW_LOG="${TMP_ROOT}/tsa_brew.log"
mkdir -p "${TSA_BREW_BIN}"
cat > "${TSA_BREW_BIN}/tailscale" <<EOF
#!/bin/sh
printf '%s\n' "\$*" >> "${TSA_BREW_LOG}"
printf '%s\n' "failed to connect to local Tailscale service; is Tailscale running?" >&2
exit 1
EOF
chmod 0755 "${TSA_BREW_BIN}/tailscale"
rm -f "${TSA_SERVING}"
: > "${TSA_MUT_LOG}"; : > "${TSA_BREW_LOG}"
out="$(env -i HOME="${TSA_MAC_HOME}" PATH="${TSA_MAC_SHIM}:${TSA_BREW_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TAILSCALE_APP_CLI="${TSA_MAC_APP}" IMP_TEST_TS_MODE=ok IMP_TEST_TS_SERVING="${TSA_SERVING}" \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"
assert_eq "dash macOS split-brain probes brew only" "status --json" "$(cat "${TSA_BREW_LOG}")"
assert_eq "dash macOS split-brain serves via app CLI" "serve --bg --https=443 http://127.0.0.1:7700" "$(cat "${TSA_MUT_LOG}")"
assert_contains "dash macOS split-brain prints url" "https://dashbox.tail77.ts.net" "${out}"
assert_eq "dash macOS split-brain cleans tmp" "" "$(ls -A "${TSA_TMP}")"

# Explicit --tailscale also falls back to running Tailscale.app when PATH tailscale is stopped.
rm -f "${TSA_SERVING}"
: > "${TSA_MUT_LOG}"; : > "${TSA_BREW_LOG}"
out="$(env -i HOME="${TSA_MAC_HOME}" PATH="${TSA_MAC_SHIM}:${TSA_BREW_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TAILSCALE_APP_CLI="${TSA_MAC_APP}" IMP_TEST_TS_MODE=ok IMP_TEST_TS_SERVING="${TSA_SERVING}" \
  "${POSIX_SH}" "${INSTALL_SH}" --tailscale --yes 2>&1)"
assert_eq "dash macOS explicit split-brain probes brew only" "status --json" "$(cat "${TSA_BREW_LOG}")"
assert_eq "dash macOS explicit split-brain serves via app CLI" "serve --bg --https=443 http://127.0.0.1:7700" "$(cat "${TSA_MUT_LOG}")"
assert_eq "dash macOS explicit split-brain cleans tmp" "" "$(ls -A "${TSA_TMP}")"

# 15h. Explicit --tailscale remains strictly fail-closed on busy :443 and missing CLI.
rc=0
out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_BIN}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=conflict "${POSIX_SH}" "${INSTALL_SH}" --tailscale --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "explicit --tailscale must fail closed on busy :443"
assert_contains "explicit --tailscale busy :443 shows target" "http://127.0.0.1:8080" "${out}"
assert_contains "explicit --tailscale busy :443 hints port" "--tailscale-port 8443" "${out}"

rc=0
out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_LINUX_SHIM}:${TSA_MIN}" \
  TMPDIR="${TSA_TMP}" IMP_RELEASE_BASE_URL="file://${SETUP_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  IMP_TEST_TS_MODE=ok "${POSIX_SH}" "${INSTALL_SH}" --tailscale --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "explicit --tailscale must fail closed when missing"
assert_contains "explicit --tailscale missing url" "https://tailscale.com/download/" "${out}"
assert_contains "explicit --tailscale missing up" "tailscale up" "${out}"
pass "Tailscale auto-discovery, --no-tailscale, non-fatal :443/DNS, <=2s watchdog, macOS app CLI, and strict --tailscale"

echo "=== [test_install] ALL ${PASS_COUNT} TESTS PASSED ==="
