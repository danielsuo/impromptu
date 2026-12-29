#!/usr/bin/env bash
# Hermetic end-to-end tests for root install.sh and .github/workflows/release.yml.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
INSTALL_SH="${ROOT}/install.sh"
RELEASE_YML="${ROOT}/.github/workflows/release.yml"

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
assert_contains "next-step command" "imp ui" "${out}"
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

# 9e. Linux non-root with passwordless sudo installs missing required + optional deps via apt-get (single update).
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
if ! out="$(env -i HOME="${TMP_ROOT}/dh3" PATH="${DEP_SUDO}" TMPDIR="${T1}" SSL_CERT_FILE="${FAKE_CERT}" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_INSTALL_DIR="${TMP_ROOT}/do3" IMP_NO_MODIFY_PATH=1 \
  "${POSIX_SH}" "${INSTALL_SH}" 2>&1)"; then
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

# 11. Static contract checks on .github/workflows/release.yml.
YAML_PY=""
for py_cand in python3 /usr/bin/python3; do
  if command -v "${py_cand}" >/dev/null 2>&1 && "${py_cand}" -c 'import yaml' >/dev/null 2>&1; then
    YAML_PY="${py_cand}"
    break
  fi
done
if [[ -n "${YAML_PY}" ]]; then
  "${YAML_PY}" - "${RELEASE_YML}" <<'PY'
import pathlib, re, subprocess, sys, yaml

path = pathlib.Path(sys.argv[1])
doc = yaml.safe_load(path.read_text(encoding="utf-8"))
assert isinstance(doc, dict), "workflow must parse as mapping"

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
assert "github.ref_name" in str(doc.get("concurrency", {}).get("group", ""))
inputs = triggers["workflow_dispatch"]["inputs"]
assert set(inputs.keys()) == {"tag", "draft", "prerelease"}, f"unexpected inputs: {inputs.keys()}"
assert inputs["tag"]["required"] is True and inputs["tag"]["type"] == "string"
assert inputs["draft"]["type"] == "boolean" and inputs["prerelease"]["type"] == "boolean"

assert doc.get("permissions") == {"contents": "read"}, f"top permissions: {doc.get('permissions')}"
jobs = doc["jobs"]
assert jobs["verify"]["permissions"] == {"contents": "read"}
assert jobs["build-server"]["permissions"] == {"contents": "read"}
assert jobs["publish"]["permissions"] == {"contents": "write"}
assert jobs["build-server"]["strategy"]["fail-fast"] is True
assert set(jobs["publish"]["needs"]) == {"verify", "build-server", "cloud-canary-gate"}

targets = {m["target"] for m in jobs["build-server"]["strategy"]["matrix"]["include"]}
assert targets == {
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
}, f"unexpected targets: {targets}"

sha_re = re.compile(r"^[^@]+@[0-9a-f]{40}$")
for jname, job in jobs.items():
    for idx, step in enumerate(job.get("steps", [])):
        if "uses" in step:
            assert sha_re.match(step["uses"]), f"{jname}[{idx}] action not SHA-pinned: {step['uses']}"
        if "run" in step:
            script = step["run"]
            assert "${{" not in script, f"{jname}[{idx}] inline expression in run block"
            proc = subprocess.run(["bash", "-n"], input=script, text=True, capture_output=True)
            assert proc.returncode == 0, f"{jname}[{idx}] bash -n failed: {proc.stderr}"
            # doctor.sh and pre_push_audit.sh invoke build_frontend.sh --check
            # via PATH `tsc` when TSC_BIN is unset, so the pinned compiler must
            # be installed and exported before either runs (ubuntu-24.04 ships
            # an unpinned global `tsc`).
            for gate in ("./verifiers/doctor.sh", "./verifiers/pre_push_audit.sh"):
                m = re.search(rf"(?m)^[^#\n]*{re.escape(gate)}\b", script)
                if m is None:
                    continue
                prefix = script[: m.start()]
                assert re.search(r"(?m)^[^#\n]*typescript@[0-9]+\.[0-9]+\.[0-9]+", prefix), (
                    f"{jname}[{idx}] must install pinned typescript@X.Y.Z before {gate}"
                )
                assert re.search(r"(?m)^\s*export\s+TSC_BIN=", prefix), (
                    f"{jname}[{idx}] must export TSC_BIN before {gate}"
                )
PY
  pass "release.yml YAML schema, vX.Y.Z tag + manual triggers, permissions, 4 targets, SHA pins, zero inline \${{}}, bash -n"
else
  python3 - "${RELEASE_YML}" <<'PY'
import pathlib, re, sys
lines = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines()
in_run, run_indent = False, 0
for ln, raw in enumerate(lines, 1):
    s = raw.strip()
    ind = len(raw) - len(raw.lstrip(" "))
    if in_run:
        if s and ind <= run_indent:
            in_run = False
        elif "${{" in raw:
            raise SystemExit(f"line {ln}: inline expression in run block")
    m = re.match(r"^\s*(?:-\s+)?run:\s*(.*)$", raw)
    if m:
        rest = m.group(1).strip()
        if rest in ("|", "|-", "|+", ">", ">-", ">+"):
            in_run, run_indent = True, ind
        elif "${{" in rest:
            raise SystemExit(f"line {ln}: inline expression in run block")
PY
  pass "release.yml zero inline \${{}} in run blocks (PyYAML unavailable)"
fi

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

echo "=== [test_install] ALL ${PASS_COUNT} TESTS PASSED ==="
