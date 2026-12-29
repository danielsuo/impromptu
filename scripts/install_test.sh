#!/usr/bin/env bash
# Hermetic end-to-end tests for scripts/install.sh and root install.sh
# (core install, --dry-run, --prefix, --from-source, --port, --yes, zero-clobber
# idempotency, and opt-in --with-service / --with-tailscale with stubbed PATH tools).
#
# Never touches the host's real HOME, systemd, launchd, or Tailscale state.
set -euo pipefail

resolve_paths() {
  if [[ -n "${TEST_SRCDIR:-}" ]]; then
    local ws="${TEST_WORKSPACE:-_main}"
    local cand
    for cand in \
      "${TEST_SRCDIR}/${ws}" \
      "${TEST_SRCDIR}"/*; do
      if [[ -x "${cand}/scripts/install.sh" && -x "${cand}/install.sh" ]]; then
        ROOT="${cand}"
        return 0
      fi
      local nested
      nested="$(find "${cand}" -maxdepth 6 -path '*/scripts/install.sh' -print -quit 2>/dev/null || true)"
      if [[ -n "${nested}" ]]; then
        ROOT="$(cd "$(dirname "${nested}")/.." && pwd)"
        return 0
      fi
    done
  fi
  local script_dir
  script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  ROOT="$(cd "${script_dir}/.." && pwd)"
}

resolve_paths
SCRIPTS_INSTALL="${ROOT}/scripts/install.sh"
ROOT_INSTALL="${ROOT}/install.sh"

REAL_IMP="${IMP_TEST_BIN:-}"
if [[ -z "${REAL_IMP}" && -x "${ROOT}/imp/imp" ]]; then
  REAL_IMP="${ROOT}/imp/imp"
fi

TMP_BASE="${TEST_TMPDIR:-${TMPDIR:-/tmp}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/imp_scripts_install_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS_COUNT=0

fail() {
  printf '  FAIL: %s\n' "$1" >&2
  exit 1
}

pass() {
  PASS_COUNT=$((PASS_COUNT + 1))
  printf '  PASS: %s\n' "$1"
}

assert_eq() {
  local label="$1" want="$2" got="$3"
  if [[ "${want}" != "${got}" ]]; then
    fail "${label}: expected '${want}', got '${got}'"
  fi
}

assert_contains() {
  local label="$1" needle="$2" haystack="$3"
  if [[ "${haystack}" != *"${needle}"* ]]; then
    fail "${label}: expected '${needle}' in output:\n${haystack}"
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

host_target() {
  local os arch
  case "$(uname -s)" in
    Linux) os="unknown-linux-gnu" ;;
    Darwin) os="apple-darwin" ;;
    *) fail "unsupported host OS $(uname -s)" ;;
  esac
  case "$(uname -m)" in
    x86_64|amd64) arch="x86_64" ;;
    aarch64|arm64) arch="aarch64" ;;
    *) fail "unsupported host arch $(uname -m)" ;;
  esac
  printf '%s-%s\n' "${arch}" "${os}"
}

make_uname_shim() {
  local dir="$1" os="$2" arch="$3"
  mkdir -p "${dir}"
  cat > "${dir}/uname" <<EOF
#!/bin/sh
case "\${1:-}" in
  -s) printf '%s\n' '${os}' ;;
  -m) printf '%s\n' '${arch}' ;;
  *) printf '%s %s\n' '${os}' '${arch}' ;;
esac
EOF
  cat > "${dir}/sysctl" <<'EOF'
#!/bin/sh
printf '0\n'
EOF
  chmod 0755 "${dir}/uname" "${dir}/sysctl"
}

# Build a mock release archive containing either a real `imp` binary or a setup-capable stub.
make_release_fixture() {
  local rel_root="$1" tag="$2" bin_src="${3:-}"
  local target pkg dl stage
  target="$(host_target)"
  pkg="imp-${tag}-${target}"
  dl="${rel_root}/download/${tag}"
  stage="${TMP_ROOT}/stage_${tag}_$$"
  rm -rf "${dl}" "${stage}"
  mkdir -p "${dl}" "${rel_root}/latest/download" "${stage}/${pkg}/bin"
  if [[ -n "${bin_src}" ]]; then
    cp "${bin_src}" "${stage}/${pkg}/bin/imp"
    chmod 0755 "${stage}/${pkg}/bin/imp"
  else
    cat > "${stage}/${pkg}/bin/imp" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
  printf 'imp %s (%s)\n' '${tag#v}' '${target}'
  exit 0
fi
exit 0
EOF
    chmod 0755 "${stage}/${pkg}/bin/imp"
  fi
  (cd "${stage}" && tar -cf - "${pkg}" | gzip -1 > "${dl}/${pkg}.tar.gz")
  (cd "${dl}" && sha256_line "${pkg}.tar.gz" > SHA256SUMS)
  cp "${dl}/SHA256SUMS" "${rel_root}/latest/download/SHA256SUMS"
  rm -rf "${stage}"
}

# Install poison stubs that fail if core install ever invokes host service or Tailscale tools.
make_poison_addons() {
  local dir="$1" marker="$2"
  mkdir -p "${dir}"
  local tool
  for tool in systemctl launchctl tailscale; do
    cat > "${dir}/${tool}" <<EOF
#!/bin/sh
printf '%s %s\n' '${tool}' "\$*" >> '${marker}'
exit 99
EOF
    chmod 0755 "${dir}/${tool}"
  done
}

echo "=== [scripts/install_test.sh] Testing scripts/install.sh & install.sh ==="

# 1. Executable bits, POSIX + bash syntax, and truncated-pipe guard.
[[ -x "${SCRIPTS_INSTALL}" ]] || fail "scripts/install.sh must be executable"
[[ -x "${ROOT_INSTALL}" ]] || fail "install.sh must be executable"
sh -n "${SCRIPTS_INSTALL}"
sh -n "${ROOT_INSTALL}"
bash -n "${SCRIPTS_INSTALL}"
bash -n "${ROOT_INSTALL}"
bash --posix -n "${SCRIPTS_INSTALL}"
bash --posix -n "${ROOT_INSTALL}"
if command -v dash >/dev/null 2>&1; then
  dash -n "${SCRIPTS_INSTALL}"
  dash -n "${ROOT_INSTALL}"
fi
rc=0
head -n -1 "${SCRIPTS_INSTALL}" | env -i HOME="${TMP_ROOT}/trunc" PATH="${PATH}" TMPDIR="${TMP_ROOT}" sh >/dev/null 2>&1 || rc=$?
[[ "${rc}" -ne 0 ]] || fail "truncated scripts/install.sh must fail"
[[ ! -e "${TMP_ROOT}/trunc" ]] || fail "truncated scripts/install.sh must not create HOME"
pass "executable bits, sh/bash syntax, and truncated-pipe guard"

# 1b. Short install URL documented in README.md and installer headers; canonical raw upstream URL preserved.
root_header="$(head -n 10 "${ROOT_INSTALL}")"
scripts_header="$(head -n 20 "${SCRIPTS_INSTALL}")"
assert_contains "install.sh leads with short install URL" "curl -fsSL https://suo.is/imp | sh" "${root_header}"
assert_contains "install.sh preserves canonical raw URL" "curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh | sh" "${root_header}"
assert_contains "scripts/install.sh documents short install URL" "curl -fsSL https://suo.is/imp | sh -s --" "${scripts_header}"
assert_contains "scripts/install.sh preserves canonical IMP_ENTRY_DEFAULT_URL" \
  'IMP_ENTRY_DEFAULT_URL="https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh"' \
  "${scripts_header}"
short_line="$(printf '%s\n' "${root_header}" | grep -n 'https://suo.is/imp' | head -n 1 | cut -d: -f1)"
raw_line="$(printf '%s\n' "${root_header}" | grep -n 'https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh' | head -n 1 | cut -d: -f1)"
[[ -n "${short_line}" && -n "${raw_line}" && "${short_line}" -lt "${raw_line}" ]] \
  || fail "install.sh usage must list https://suo.is/imp before raw.githubusercontent.com"
if [[ -f "${ROOT}/README.md" ]]; then
  assert_contains "README.md leads with short install URL" "curl -fsSL https://suo.is/imp | sh" "$(cat "${ROOT}/README.md")"
fi
pass "short install URL (https://suo.is/imp) and canonical upstream URL contract"

# 2. --help documents all required flags; invalid flags/ports and conflicting --prefix/--install-dir fail.
help_out="$("${SCRIPTS_INSTALL}" --help)"
for flag in --dry-run --prefix --from-source --with-service --with-tailscale --https-port --pair --port --yes; do
  assert_contains "help lists ${flag}" "${flag}" "${help_out}"
done
for bad_args in \
  "--port 0" \
  "--port 07700" \
  "--port 65536" \
  "--port nope" \
  "--https-port 0" \
  "--https-port 0443" \
  "--https-port 65536" \
  "--https-port nope" \
  "--prefix ${TMP_ROOT}/p --install-dir ${TMP_ROOT}/d" \
  "--unknown-flag"; do
  rc=0
  # shellcheck disable=SC2086
  env -i HOME="${TMP_ROOT}/bad_h" PATH="${PATH}" TMPDIR="${TMP_ROOT}" \
    "${SCRIPTS_INSTALL}" --dry-run ${bad_args} >/dev/null 2>&1 || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "expected failure for: ${bad_args}"
done
pass "--help coverage and strict CLI flag/port validation"

# 3. --dry-run (Linux + macOS, local + piped via bash -s --) prints plan and leaves HOME untouched.
DRY_HOME="${TMP_ROOT}/dry_home"
DRY_POISON="${TMP_ROOT}/dry_poison"
DRY_MARK="${TMP_ROOT}/dry_poison.log"
make_poison_addons "${DRY_POISON}" "${DRY_MARK}"

LINUX_SHIM="${TMP_ROOT}/shim_linux_arm64"
make_uname_shim "${LINUX_SHIM}" "Linux" "aarch64"
out="$(env -i HOME="${DRY_HOME}" PATH="${LINUX_SHIM}:${DRY_POISON}:${PATH}" TMPDIR="${TMP_ROOT}" \
  "${SCRIPTS_INSTALL}" --dry-run --prefix "${DRY_HOME}/custom" --port 8123 \
  --with-service --with-tailscale --https-port 8443 --pair --yes 2>&1)"
assert_contains "linux dry-run target" "aarch64-unknown-linux-gnu" "${out}"
assert_contains "linux dry-run prefix bin" "${DRY_HOME}/custom/bin/imp" "${out}"
assert_contains "linux dry-run systemd" "systemd/user/impromptu.service" "${out}"
assert_contains "linux dry-run tailscale" "tailscale serve --bg --https=8443 http://127.0.0.1:8123" "${out}"
assert_contains "linux dry-run tailscale https-port url" "https://<host>.<tailnet>.ts.net:8443" "${out}"
assert_contains "linux dry-run pair plan" "imp pair" "${out}"
[[ ! -e "${DRY_HOME}" ]] || fail "--dry-run must not create HOME or any files"
[[ ! -e "${DRY_MARK}" ]] || fail "--dry-run must not invoke systemctl/launchctl/tailscale"

MAC_SHIM="${TMP_ROOT}/shim_mac_arm64"
make_uname_shim "${MAC_SHIM}" "Darwin" "arm64"
out="$(cat "${SCRIPTS_INSTALL}" | env -i HOME="${DRY_HOME}" PATH="${MAC_SHIM}:${DRY_POISON}:${PATH}" \
  TMPDIR="${TMP_ROOT}" IMP_INSTALLER_URL="file://${ROOT_INSTALL}" \
  bash -s -- --dry-run --from-source --with-service --with-tailscale --port 7799 --yes 2>&1)"
assert_contains "mac piped dry-run target" "aarch64-apple-darwin" "${out}"
assert_contains "mac piped dry-run source" "cargo build --release" "${out}"
assert_contains "mac piped dry-run config" "Library/Application Support/impromptu/config.toml" "${out}"
assert_contains "mac piped dry-run launchd" "Library/LaunchAgents/dev.impromptu.server.plist" "${out}"
assert_contains "mac piped dry-run tailscale" "tailscale serve --bg --https=443 http://127.0.0.1:7799" "${out}"
[[ ! -e "${DRY_HOME}" ]] || fail "piped --dry-run must not touch HOME"
[[ ! -e "${DRY_MARK}" ]] || fail "piped --dry-run must not invoke host tools"
pass "--dry-run (Linux & macOS, local & piped) plans core + add-ons with zero side effects"

# 4. Core install (local & piped) with --prefix: initializes config/state, never clobbers on re-run,
#    and never touches systemctl/launchctl/tailscale when opt-in flags are omitted.
REL="${TMP_ROOT}/rel"
make_release_fixture "${REL}" "v0.6.0" "${REAL_IMP}"
CORE_HOME="${TMP_ROOT}/core_home"
CORE_TMP="${TMP_ROOT}/core_tmp"
CORE_MARK="${TMP_ROOT}/core_poison.log"
CORE_POISON="${TMP_ROOT}/core_poison"
mkdir -p "${CORE_HOME}" "${CORE_TMP}"
make_poison_addons "${CORE_POISON}" "${CORE_MARK}"

out="$(env -i HOME="${CORE_HOME}" PATH="${CORE_POISON}:${PATH}" TMPDIR="${CORE_TMP}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${SCRIPTS_INSTALL}" --prefix "${CORE_HOME}/pfx" --port 7744 --yes 2>&1)"
[[ -x "${CORE_HOME}/pfx/bin/imp" ]] || fail "expected binary at ${CORE_HOME}/pfx/bin/imp"
"${CORE_HOME}/pfx/bin/imp" --version >/dev/null
[[ -f "${CORE_HOME}/.config/impromptu/config.toml" ]] || fail "expected starter config.toml"
[[ -d "${CORE_HOME}/.local/state/impromptu" ]] || fail "expected state dir"
cfg_mode="$(stat -c '%a' "${CORE_HOME}/.config/impromptu/config.toml" 2>/dev/null || stat -f '%Lp' "${CORE_HOME}/.config/impromptu/config.toml")"
assert_eq "starter config permissions" "600" "${cfg_mode}"
assert_contains "starter config port" "port = 7744" "$(cat "${CORE_HOME}/.config/impromptu/config.toml")"
assert_eq "temp dir cleaned" "" "$(ls -A "${CORE_TMP}")"
[[ ! -e "${CORE_MARK}" ]] || fail "core install must never call systemctl/launchctl/tailscale"

# Customize config.toml + store.db and re-run piped install via bash -s --: zero clobber!
CUSTOM_CFG_REF="${TMP_ROOT}/custom_cfg.ref"
printf '# my custom settings\n[models]\ndefault = "echo"\n[ui]\nport = 8111\n' > "${CUSTOM_CFG_REF}"
cp "${CUSTOM_CFG_REF}" "${CORE_HOME}/.config/impromptu/config.toml"
printf 'existing-sqlite-bytes' > "${CORE_HOME}/.local/state/impromptu/store.db"

cat "${SCRIPTS_INSTALL}" | env -i HOME="${CORE_HOME}" PATH="${CORE_POISON}:${PATH}" \
  TMPDIR="${CORE_TMP}" SHELL="/bin/bash" \
  IMP_INSTALLER_URL="file://${ROOT_INSTALL}" IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  bash -s -- --prefix "${CORE_HOME}/pfx" --port 9999 --yes >/dev/null 2>&1

cmp -s "${CUSTOM_CFG_REF}" "${CORE_HOME}/.config/impromptu/config.toml" \
  || fail "config.toml was modified on re-run"
assert_eq "store.db never clobbered" "existing-sqlite-bytes" "$(cat "${CORE_HOME}/.local/state/impromptu/store.db")"
assert_eq "PATH entry still once" "1" "$(grep -Fcx "export PATH='${CORE_HOME}/pfx/bin':\"\$PATH\"" "${CORE_HOME}/.bashrc")"
[[ ! -e "${CORE_MARK}" ]] || fail "re-run core install must never call opt-in tools"

# Re-run WITHOUT --port prints the actual configured [ui].port (8111), not default 7700.
rerun_out="$(env -i HOME="${CORE_HOME}" PATH="${CORE_POISON}:${PATH}" TMPDIR="${CORE_TMP}" SHELL="/bin/bash" \
  IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 \
  "${SCRIPTS_INSTALL}" --prefix "${CORE_HOME}/pfx" --yes 2>&1)"
assert_contains "banner uses configured port 8111" "http://127.0.0.1:8111" "${rerun_out}"
assert_not_contains "banner omits misleading 7700" "http://127.0.0.1:7700" "${rerun_out}"
pass "core install (local & piped, --prefix, --port, --yes) and zero-clobber idempotent re-run"

# 5. --from-source: builds via stubbed cargo (and fails gracefully when cargo is missing).
FAKE_SRC="${TMP_ROOT}/fake_src"
mkdir -p "${FAKE_SRC}/imp"
printf '[workspace]\nmembers = ["imp"]\n' > "${FAKE_SRC}/Cargo.toml"
printf 'lock\n' > "${FAKE_SRC}/Cargo.lock"
printf '[package]\nname = "impromptu"\nversion = "0.6.0"\n' > "${FAKE_SRC}/imp/Cargo.toml"

CARGO_BIN="${TMP_ROOT}/cargo_bin"
CARGO_LOG="${TMP_ROOT}/cargo.log"
mkdir -p "${CARGO_BIN}"
cat > "${CARGO_BIN}/cargo" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> '${CARGO_LOG}'
mkdir -p '${FAKE_SRC}/target/release'
if [ -n '${REAL_IMP}' ] && [ -x '${REAL_IMP}' ]; then
  cp '${REAL_IMP}' '${FAKE_SRC}/target/release/imp'
else
  printf '#!/bin/sh\necho "imp 0.6.0 (source)"\n' > '${FAKE_SRC}/target/release/imp'
fi
chmod 0755 '${FAKE_SRC}/target/release/imp'
EOF
chmod 0755 "${CARGO_BIN}/cargo"
printf '#!/bin/sh\nexit 0\n' > "${CARGO_BIN}/cc"
chmod 0755 "${CARGO_BIN}/cc"

SRC_HOME="${TMP_ROOT}/src_home"
mkdir -p "${SRC_HOME}"
env -i HOME="${SRC_HOME}" PATH="${CARGO_BIN}:/usr/bin:/bin" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --prefix "${SRC_HOME}/.local" --yes >/dev/null 2>&1
[[ -x "${SRC_HOME}/.local/bin/imp" ]] || fail "expected --from-source installed imp"
assert_contains "cargo build --release --locked" "build --release --locked --manifest-path ${FAKE_SRC}/Cargo.toml -p impromptu --features ui --bin imp" "$(cat "${CARGO_LOG}")"
[[ -f "${SRC_HOME}/.config/impromptu/config.toml" ]] || fail "expected config from --from-source"

# Missing cargo gives clear rustup.rs hint without downloading anything.
NOCARGO_BIN="${TMP_ROOT}/nocargo_bin"
mkdir -p "${NOCARGO_BIN}"
for t in sh basename cat chmod cp dirname grep head mkdir mktemp mv rm sed tail tr uname wc; do
  tp="$(command -v "${t}" || true)"
  [[ -n "${tp}" ]] && ln -sf "${tp}" "${NOCARGO_BIN}/${t}"
done
rc=0
out="$(env -i HOME="${TMP_ROOT}/nc_home" PATH="${NOCARGO_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "--from-source without cargo must fail"
assert_contains "rustup hint" "https://rustup.rs" "${out}"

# Missing C compiler fails fast with OS-specific toolchain guidance before invoking cargo.
NOCC_BIN="${TMP_ROOT}/nocc_bin"
cp -R "${NOCARGO_BIN}" "${NOCC_BIN}"
ln -sf "${CARGO_BIN}/cargo" "${NOCC_BIN}/cargo"
: > "${CARGO_LOG}"
rc=0
out="$(env -i HOME="${TMP_ROOT}/nocc_home" PATH="${LINUX_SHIM}:${NOCC_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "--from-source without cc must fail"
assert_contains "linux missing cc hint" "build-essential" "${out}"
assert_eq "cargo not invoked when cc missing" "" "$(cat "${CARGO_LOG}")"

rc=0
out="$(env -i HOME="${TMP_ROOT}/nocc_mac" PATH="${MAC_SHIM}:${NOCC_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "mac --from-source without cc must fail"
assert_contains "macos missing cc hint" "xcode-select --install" "${out}"

# macOS fallback config init writes ~/Library/Application Support/impromptu/config.toml (matching core).
MAC_FB_SRC="${TMP_ROOT}/mac_fb_src"
cp -R "${FAKE_SRC}" "${MAC_FB_SRC}"
MAC_FB_CARGO="${TMP_ROOT}/mac_fb_cargo"
mkdir -p "${MAC_FB_CARGO}"
cat > "${MAC_FB_CARGO}/cargo" <<EOF
#!/bin/sh
set -eu
mkdir -p '${MAC_FB_SRC}/target/release'
printf '#!/bin/sh\necho "imp 0.5.0 (legacy)"\n' > '${MAC_FB_SRC}/target/release/imp'
chmod 0755 '${MAC_FB_SRC}/target/release/imp'
EOF
ln -sf "${CARGO_BIN}/cc" "${MAC_FB_CARGO}/cc"
chmod 0755 "${MAC_FB_CARGO}/cargo"
MAC_FB_HOME="${TMP_ROOT}/mac_fb_home"
mkdir -p "${MAC_FB_HOME}"
env -i HOME="${MAC_FB_HOME}" PATH="${MAC_SHIM}:${MAC_FB_CARGO}:/usr/bin:/bin" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${MAC_FB_SRC}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --prefix "${MAC_FB_HOME}/.local" --yes >/dev/null 2>&1
[[ -f "${MAC_FB_HOME}/Library/Application Support/impromptu/config.toml" ]] \
  || fail "expected macOS config at ~/Library/Application Support/impromptu/config.toml"
[[ ! -e "${MAC_FB_HOME}/.config/impromptu/config.toml" ]] \
  || fail "macOS default install must not write ~/.config/impromptu/config.toml"
pass "--from-source build/install, missing-cargo/missing-cc errors, and macOS config path parity"

# 5b. Remote main HEAD install (--head & piped --from-source / IMP_FROM_SOURCE=1 with NO local checkout):
#     bare git repo clone, tarball (IMP_SOURCE_ARCHIVE_URL, zero git), and private-repo GITHUB_TOKEN
#     tarball API (0600 curl config + 302 redirect without token leak, zero token in argv).
HEAD_CARGO_BIN="${TMP_ROOT}/head_cargo_bin"
HEAD_CARGO_LOG="${TMP_ROOT}/head_cargo.log"
mkdir -p "${HEAD_CARGO_BIN}"
ln -sf "${CARGO_BIN}/cc" "${HEAD_CARGO_BIN}/cc"
cat > "${HEAD_CARGO_BIN}/cargo" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> '${HEAD_CARGO_LOG}'
manifest=""
prev=""
for a in "\$@"; do
  if [ "\${prev}" = "--manifest-path" ]; then manifest="\${a}"; fi
  prev="\${a}"
done
src_dir="\$(dirname "\${manifest}")"
rev="\$(cat "\${src_dir}/HEAD_MARKER" 2>/dev/null || printf 'unknown')"
mkdir -p "\${src_dir}/target/release"
printf '#!/bin/sh\necho "imp 0.7.0-dev (%s)"\n' "\${rev}" > "\${src_dir}/target/release/imp"
chmod 0755 "\${src_dir}/target/release/imp"
EOF
chmod 0755 "${HEAD_CARGO_BIN}/cargo"

# GitHub-style single-top-dir source tarball (no Cargo.lock, matching OSS export).
TAR_STAGE="${TMP_ROOT}/tar_stage"
mkdir -p "${TAR_STAGE}/danielsuo-impromptu-deadbeef/imp"
printf '[workspace]\nmembers = ["imp"]\n' > "${TAR_STAGE}/danielsuo-impromptu-deadbeef/Cargo.toml"
printf '[package]\nname = "impromptu"\nversion = "0.7.0"\n' > "${TAR_STAGE}/danielsuo-impromptu-deadbeef/imp/Cargo.toml"
printf 'tarball-main' > "${TAR_STAGE}/danielsuo-impromptu-deadbeef/HEAD_MARKER"
HEAD_TARBALL="${TMP_ROOT}/impromptu-main.tar.gz"
(cd "${TAR_STAGE}" && tar -czf "${HEAD_TARBALL}" danielsuo-impromptu-deadbeef)

# Real bare git repo with a `main` branch if git is present; else stubbed git verifying --branch main.
GIT_REMOTE_URL="file://${TMP_ROOT}/remote_impromptu.git"
if command -v git >/dev/null 2>&1; then
  GIT_WORK="${TMP_ROOT}/git_work"
  mkdir -p "${GIT_WORK}/imp"
  printf '[workspace]\nmembers = ["imp"]\n' > "${GIT_WORK}/Cargo.toml"
  printf '[package]\nname = "impromptu"\nversion = "0.7.0"\n' > "${GIT_WORK}/imp/Cargo.toml"
  printf 'git-main' > "${GIT_WORK}/HEAD_MARKER"
  git -C "${GIT_WORK}" init -q
  git -C "${GIT_WORK}" checkout -q -b main
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com add .
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com commit -q -m "initial main"
  git clone -q --bare "${GIT_WORK}" "${TMP_ROOT}/remote_impromptu.git"
  git --git-dir="${TMP_ROOT}/remote_impromptu.git" symbolic-ref HEAD refs/heads/main
else
  cat > "${HEAD_CARGO_BIN}/git" <<EOF
#!/bin/sh
set -eu
[ "\${1:-}" = "--version" ] && { echo "git version 2.40.0"; exit 0; }
[ "\${1:-}" = "clone" ] && [ "\${4:-}" = "--branch" ] && [ "\${5:-}" = "main" ] || exit 1
dest="\${7}"
mkdir -p "\${dest}/imp"
cp '${TAR_STAGE}/danielsuo-impromptu-deadbeef/Cargo.toml' "\${dest}/Cargo.toml"
cp '${TAR_STAGE}/danielsuo-impromptu-deadbeef/imp/Cargo.toml' "\${dest}/imp/Cargo.toml"
printf 'git-main' > "\${dest}/HEAD_MARKER"
EOF
  chmod 0755 "${HEAD_CARGO_BIN}/git"
fi

# (a) Piped `install.sh | sh -s -- --head` from an empty working directory (no local checkout, no release).
EMPTY_CWD="${TMP_ROOT}/empty_cwd"
HEAD_HOME="${TMP_ROOT}/head_home"
HEAD_TMP="${TMP_ROOT}/head_tmp"
mkdir -p "${EMPTY_CWD}" "${HEAD_HOME}" "${HEAD_TMP}"
out="$(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${HEAD_HOME}" \
  PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  sh -s -- --head --yes 2>&1)"
assert_contains "installed from main-head" "main-head" "${out}"
assert_eq "head binary runs" "imp 0.7.0-dev (git-main)" "$("${HEAD_HOME}/.local/bin/imp" --version)"
assert_contains "cargo build release" "build --release --manifest-path " "$(cat "${HEAD_CARGO_LOG}")"
[[ -f "${HEAD_HOME}/.config/impromptu/config.toml" ]] || fail "expected config from piped --head"
assert_eq "head tmp cleaned" "" "$(ls -A "${HEAD_TMP}")"

# (b) Piped `install.sh | sh -s -- --from-source` AND `IMP_FROM_SOURCE=1` with no local checkout,
#     plus local `./scripts/install.sh --head` ignoring local checkout and fetching remote main HEAD.
PIPE_SRC_HOME="${TMP_ROOT}/pipe_src_home"
mkdir -p "${PIPE_SRC_HOME}"
(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${PIPE_SRC_HOME}" \
  PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  sh -s -- --from-source --yes >/dev/null 2>&1)
assert_eq "piped --from-source clones main" "imp 0.7.0-dev (git-main)" "$("${PIPE_SRC_HOME}/.local/bin/imp" --version)"

ENV_SRC_HOME="${TMP_ROOT}/env_src_home"
mkdir -p "${ENV_SRC_HOME}"
(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${ENV_SRC_HOME}" \
  PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_FROM_SOURCE=1 IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  sh >/dev/null 2>&1)
assert_eq "piped IMP_FROM_SOURCE=1 clones main" "imp 0.7.0-dev (git-main)" "$("${ENV_SRC_HOME}/.local/bin/imp" --version)"

LOCAL_HEAD_HOME="${TMP_ROOT}/local_head_home"
mkdir -p "${LOCAL_HEAD_HOME}"
env -i HOME="${LOCAL_HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes >/dev/null 2>&1
assert_eq "local --head fetches remote main" "imp 0.7.0-dev (git-main)" "$("${LOCAL_HEAD_HOME}/.local/bin/imp" --version)"

# (c) Piped `scripts/install.sh | bash -s -- --head` via IMP_SOURCE_ARCHIVE_URL with NO git in PATH,
#     and private-repo GITHUB_TOKEN tarball API (0600 curl config + 302 redirect without token leak).
TAR_HOME="${TMP_ROOT}/tar_home"
NOGIT_BIN="${TMP_ROOT}/nogit_bin"
mkdir -p "${TAR_HOME}" "${NOGIT_BIN}"
ln -sf "${HEAD_CARGO_BIN}/cargo" "${NOGIT_BIN}/cargo"
ln -sf "${CARGO_BIN}/cc" "${NOGIT_BIN}/cc"
for t in sh bash awk basename cat chmod cp dirname grep gzip head id mkdir mktemp mv rm sed tail tar tr uname wc; do
  tp="$(command -v "${t}" || true)"
  [[ -n "${tp}" ]] && ln -sf "${tp}" "${NOGIT_BIN}/${t}"
done
(cd "${EMPTY_CWD}" && cat "${SCRIPTS_INSTALL}" | env -i HOME="${TAR_HOME}" \
  PATH="${NOGIT_BIN}" TMPDIR="${HEAD_TMP}" \
  IMP_INSTALLER_URL="file://${ROOT_INSTALL}" IMP_SOURCE_ARCHIVE_URL="file://${HEAD_TARBALL}" \
  IMP_NO_MODIFY_PATH=1 \
  bash -s -- --head --yes >/dev/null 2>&1)
assert_eq "tarball --head without git" "imp 0.7.0-dev (tarball-main)" "$("${TAR_HOME}/.local/bin/imp" --version)"

PRIV_HEAD_HOME="${TMP_ROOT}/priv_head_home"
PRIV_CURL_LOG="${TMP_ROOT}/priv_curl.log"
PRIV_TOK="gh_head_secret_98765"
mkdir -p "${PRIV_HEAD_HOME}"
cat > "${NOGIT_BIN}/curl" <<EOF
#!/bin/sh
set -eu
printf 'ARGV:%s\n' "\$*" >> '${PRIV_CURL_LOG}'
cfg=""; hdr=""; out=""; url=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --config) cfg="\$2"; shift 2 ;;
    -D) hdr="\$2"; shift 2 ;;
    -o) out="\$2"; shift 2 ;;
    -H|-w) shift 2 ;;
    -*) shift ;;
    *) url="\$1"; shift ;;
  esac
done
case "\${url}" in
  https://api.github.com/repos/danielsuo/impromptu/tarball/main)
    [ -n "\${cfg}" ] && grep -Fq 'Authorization: Bearer ${PRIV_TOK}' "\${cfg}" || exit 22
    printf 'HTTP/1.1 302 Found\r\nLocation: https://codeload.github.com/danielsuo/impromptu/legacy.tar.gz/main\r\n\r\n' > "\${hdr}"
    printf '302'
    ;;
  https://codeload.github.com/*)
    [ -z "\${cfg}" ] || { echo "LEAKED_CFG_ON_REDIRECT" >> '${PRIV_CURL_LOG}'; exit 1; }
    cp '${HEAD_TARBALL}' "\${out}"
    ;;
  *) exit 22 ;;
esac
EOF
chmod 0755 "${NOGIT_BIN}/curl"
(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${PRIV_HEAD_HOME}" \
  PATH="${NOGIT_BIN}" TMPDIR="${HEAD_TMP}" \
  GITHUB_TOKEN="${PRIV_TOK}" IMP_NO_MODIFY_PATH=1 \
  sh -s -- --head --yes >/dev/null 2>&1)
assert_eq "private GITHUB_TOKEN --head" "imp 0.7.0-dev (tarball-main)" "$("${PRIV_HEAD_HOME}/.local/bin/imp" --version)"
assert_not_contains "private --head token not in argv" "${PRIV_TOK}" "$(cat "${PRIV_CURL_LOG}")"
assert_not_contains "private --head no token on 302" "LEAKED_CFG_ON_REDIRECT" "$(cat "${PRIV_CURL_LOG}")"

# (d) --head rejects --version v0.4.0, --dry-run --head has zero side effects, and missing release hints --head.
rc=0
out="$("${SCRIPTS_INSTALL}" --head --version v0.4.0 --dry-run 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "--head --version v0.4.0 must fail"
assert_contains "--head vs --version msg" "mutually exclusive" "${out}"

out="$(env -i HOME="${TMP_ROOT}/dry_head" PATH="/usr/bin:/bin" "${SCRIPTS_INSTALL}" --head --dry-run 2>&1)"
assert_contains "--head --dry-run plans main HEAD" "main HEAD" "${out}"
[[ ! -e "${TMP_ROOT}/dry_head" ]] || fail "--head --dry-run must not touch HOME"

rc=0
out="$(env -i HOME="${TMP_ROOT}/norel_home" PATH="/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_RELEASE_BASE_URL="file://${TMP_ROOT}/no_releases_yet" IMP_SKIP_DEPS=1 \
  "${SCRIPTS_INSTALL}" --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing release must fail"
assert_contains "no-release hints --head" "--head" "${out}"
pass "remote main HEAD install (--head & piped --from-source/IMP_FROM_SOURCE=1: git, tarball, private token, flags)"

# 6. Piped scripts/install.sh HTTPS token handling: token never in argv, never sent to custom URL.
TOK_BIN="${TMP_ROOT}/tok_bin"
TOK_LOG="${TMP_ROOT}/tok.log"
SECRET_TOK="gh_secret_token_12345"
mkdir -p "${TOK_BIN}"
cat > "${TOK_BIN}/curl" <<EOF
#!/bin/sh
set -eu
printf 'ARGV:%s\n' "\$*" >> '${TOK_LOG}'
cfg=""
out=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --config) cfg="\$2"; shift 2 ;;
    -o) out="\$2"; shift 2 ;;
    -*) shift ;;
    *) shift ;;
  esac
done
[ -n "\${cfg}" ] || exit 21
grep -Fq '${SECRET_TOK}' "\${cfg}" || exit 22
cp '${ROOT_INSTALL}' "\${out}"
EOF
chmod 0755 "${TOK_BIN}/curl"
cat "${SCRIPTS_INSTALL}" | env -i HOME="${TMP_ROOT}/tok_home" PATH="${TOK_BIN}:${PATH}" \
  TMPDIR="${CORE_TMP}" GH_TOKEN="${SECRET_TOK}" \
  bash -s -- --dry-run >/dev/null 2>&1
assert_not_contains "token absent from piped curl argv" "${SECRET_TOK}" "$(cat "${TOK_LOG}")"
pass "piped scripts/install.sh keeps GH_TOKEN in 0600 curl config (never in argv)"

# 7. Opt-in --with-service and --with-tailscale E2E with real `imp` binary + stubbed PATH binaries.
if [[ -n "${REAL_IMP}" && -x "${REAL_IMP}" ]]; then
  ADDON_HOME="${TMP_ROOT}/addon_home"
  ADDON_BIN="${TMP_ROOT}/addon_bin"
  SYS_LOG="${TMP_ROOT}/systemctl.log"
  TS_LOG="${TMP_ROOT}/tailscale.log"
  TS_STATE="${TMP_ROOT}/ts_state.json"
  mkdir -p "${ADDON_HOME}" "${ADDON_BIN}"

  # Build minimal tool dir without host tailscale/systemctl so missing-tailscale is deterministic.
  MIN_BIN="${TMP_ROOT}/min_bin"
  mkdir -p "${MIN_BIN}"
  for t in sh awk basename cat chmod cp dirname env grep gzip head id mkdir mktemp mv rm sed sha256sum shasum tail tar tr uname wc; do
    tp="$(command -v "${t}" || true)"
    [[ -n "${tp}" ]] && ln -sf "${tp}" "${MIN_BIN}/${t}"
  done

  # Pick an unused ephemeral loopback port so `imp setup tailscale` never collides with any host service.
  ADDON_PORT="8787"
  if command -v python3 >/dev/null 2>&1; then
    ADDON_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1]); s.close()')"
  fi

  # 7a. --with-tailscale with tailscale missing fails with actionable download + tailscale up hint.
  rc=0
  out="$(env -i HOME="${ADDON_HOME}" PATH="${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-tailscale --port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--with-tailscale must fail when tailscale is missing"
  assert_contains "missing tailscale url" "https://tailscale.com/download/" "${out}"
  assert_contains "missing tailscale up" "tailscale up" "${out}"

  # 7b. --with-tailscale with logged-out tailscale fails gracefully without calling serve.
  ORDER_LOG="${TMP_ROOT}/addon_order.log"
  cat > "${ADDON_BIN}/tailscale" <<EOF
#!/bin/sh
if [ "\$1" = "status" ] && [ "\$2" = "--json" ]; then
  cat '${TS_STATE}'
  exit 0
fi
if [ "\$1" = "serve" ] && [ "\$2" = "status" ]; then
  printf '{}\n'
  exit 0
fi
if [ "\$1" = "lock" ] && [ "\$2" = "status" ]; then
  printf '{"Enabled":false}\n'
  exit 0
fi
printf 'tailscale:%s\n' "\$*" >> '${ORDER_LOG}'
printf '%s\n' "\$*" >> '${TS_LOG}'
exit 0
EOF
  cat > "${ADDON_BIN}/systemctl" <<EOF
#!/bin/sh
printf 'systemctl:%s\n' "\$*" >> '${ORDER_LOG}'
printf '%s\n' "\$*" >> '${SYS_LOG}'
exit 0
EOF
  chmod 0755 "${ADDON_BIN}/tailscale" "${ADDON_BIN}/systemctl"

  printf '{"BackendState":"NeedsLogin"}\n' > "${TS_STATE}"
  rc=0
  out="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-tailscale --port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--with-tailscale must fail when logged out"
  assert_contains "logged out hint" "tailscale up" "${out}"
  [[ ! -e "${TS_LOG}" ]] || fail "must not call tailscale serve when logged out"

  # 7c. Combined --with-service --with-tailscale --port <free> --yes hardens config.toml (0600,
  #     auth_token, device_auth, public_url, trusted_proxies) BEFORE starting the daemon, never
  #     prints auth_token, and is idempotent without rotating auth_token on re-run.
  printf '{"BackendState":"Running","Self":{"DNSName":"homebox.tail42.ts.net."}}\n' > "${TS_STATE}"
  out="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "prints tailscale https url" "https://homebox.tail42.ts.net" "${out}"
  assert_contains "tailscale serve invoked" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
  ADDON_CFG="${ADDON_HOME}/.config/impromptu/config.toml"
  addon_cfg_body="$(cat "${ADDON_CFG}")"
  addon_mode="$(stat -c '%a' "${ADDON_CFG}" 2>/dev/null || stat -f '%Lp' "${ADDON_CFG}")"
  assert_eq "hardened config mode" "600" "${addon_mode}"
  assert_contains "hardened bind loopback" 'bind = "127.0.0.1"' "${addon_cfg_body}"
  assert_contains "hardened device_auth" "device_auth = true" "${addon_cfg_body}"
  assert_contains "hardened public_url" 'public_url = "https://homebox.tail42.ts.net"' "${addon_cfg_body}"
  assert_contains "hardened trusted_proxies" 'trusted_proxies = ["127.0.0.1/32", "::1/128"]' "${addon_cfg_body}"
  addon_tok="$(sed -n 's/^auth_token = "\([0-9a-f]\{64\}\)"$/\1/p' "${ADDON_CFG}")"
  [[ "${#addon_tok}" -eq 64 ]] || fail "expected 64-hex-char auth_token in ${ADDON_CFG}"
  assert_not_contains "installer output never leaks auth_token" "${addon_tok}" "${out}"
  expected_exec_start="ExecStart=${ADDON_HOME}/.local/bin/imp up --supervised --config ${ADDON_CFG} --store ${ADDON_HOME}/.local/state/impromptu/store.db --data-dir ${ADDON_HOME}/.local/state/impromptu --port ${ADDON_PORT}"
  if [[ "$(uname -s)" == "Linux" ]]; then
    UNIT="${ADDON_HOME}/.config/systemd/user/impromptu.service"
    [[ -f "${UNIT}" ]] || fail "expected systemd unit at ${UNIT}"
    unit_body="$(cat "${UNIT}")"
    assert_eq "unit ExecStart runs supervised triad on configured port" "${expected_exec_start}" "$(grep '^ExecStart=' "${UNIT}" || true)"
    assert_not_contains "unit omits legacy ui subcommand" " ui --config " "${unit_body}"
    assert_not_contains "unit omits removed --bind flag" "--bind " "${unit_body}"
    assert_contains "systemctl enable --now" "--user enable --now impromptu.service" "$(cat "${SYS_LOG}")"
    first_call="$(head -n 1 "${ORDER_LOG}")"
    assert_contains "tailscale hardening runs before systemctl enable" "tailscale:serve" "${first_call}"
  fi

  # Re-run WITHOUT --port preserves existing config.toml [ui].port and auth_token.
  : > "${TS_LOG}"
  out2="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --yes 2>&1)"
  assert_contains "idempotent service re-run" "already up-to-date" "${out2}"
  assert_contains "idempotent tailscale url" "https://homebox.tail42.ts.net" "${out2}"
  assert_contains "inherits configured port" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
  assert_eq "auth_token preserved on re-run" "${addon_tok}" "$(sed -n 's/^auth_token = "\([0-9a-f]\{64\}\)"$/\1/p' "${ADDON_CFG}")"
  assert_not_contains "re-run output never leaks auth_token" "${addon_tok}" "${out2}"
  if [[ "$(uname -s)" == "Linux" ]]; then
    assert_eq "unit ExecStart preserved on re-run" "${expected_exec_start}" "$(grep '^ExecStart=' "${UNIT}" || true)"
  fi

  # 7d. --https-port 8443 + --pair --yes forwards --https-port 8443 and never blocks non-TTY/--yes.
  : > "${TS_LOG}"
  out3="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --https-port 8443 --pair --yes 2>&1)"
  assert_contains "forwards --https-port 8443" "serve --bg --https=8443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
  assert_contains "prints :8443 url" "https://homebox.tail42.ts.net:8443" "${out3}"
  assert_contains "skips interactive pair on --yes" "Skipping interactive 'imp pair'" "${out3}"
  assert_contains "converges public_url to :8443" 'public_url = "https://homebox.tail42.ts.net:8443"' "$(cat "${ADDON_CFG}")"

  # 7e. Interactive TTY --with-service --pair starts the service BEFORE invoking `imp pair`.
  if command -v python3 >/dev/null 2>&1; then
    TTY_REL="${TMP_ROOT}/tty_rel"
    TTY_HOME="${TMP_ROOT}/tty_home"
    TTY_ORDER="${TMP_ROOT}/tty_order.log"
    TTY_STUB="${TMP_ROOT}/tty_imp_stub"
    mkdir -p "${TTY_HOME}"
    cat > "${TTY_STUB}" <<EOF
#!/bin/sh
if [ "\$1" = "--version" ]; then
  printf 'imp 0.6.0 (test)\n'
  exit 0
fi
if [ "\$1" = "setup" ] && [ "\$2" = "--help" ]; then
  printf 'init service tailscale\n'
  exit 0
fi
if [ "\$1" = "pair" ] && [ "\$2" = "--help" ]; then
  printf 'pair help\n'
  exit 0
fi
printf '%s\n' "\$*" >> '${TTY_ORDER}'
exit 0
EOF
    chmod 0755 "${TTY_STUB}"
    make_release_fixture "${TTY_REL}" "v0.6.0" "${TTY_STUB}"
    python3 - "${SCRIPTS_INSTALL}" "${TTY_HOME}" "${MIN_BIN}" "${CORE_TMP}" "${TTY_REL}" <<'PY'
import os, pty, select, subprocess, sys, time
script, home, path_val, tmpdir, rel = sys.argv[1:6]
master, slave = pty.openpty()
env = {
    "HOME": home,
    "PATH": path_val,
    "TMPDIR": tmpdir,
    "IMP_RELEASE_BASE_URL": f"file://{rel}",
    "IMP_SKIP_DEPS": "1",
    "IMP_NO_MODIFY_PATH": "1",
}
proc = subprocess.Popen(
    [script, "--with-service", "--pair"],
    stdin=slave, stdout=slave, stderr=slave, env=env, close_fds=True,
)
os.close(slave)
chunks = []
deadline = time.monotonic() + 30.0
while True:
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        proc.kill()
        os.close(master)
        sys.stderr.write("PTY install test exceeded 30s deadline\n")
        sys.exit(124)
    r, _, _ = select.select([master], [], [], min(5.0, remaining))
    if r:
        try:
            data = os.read(master, 4096)
            if not data:
                break
            chunks.append(data)
        except OSError:
            break
    elif proc.poll() is not None:
        break
os.close(master)
rc = proc.wait(timeout=10)
if rc != 0:
    sys.stderr.write(b"".join(chunks).decode("utf-8", "replace"))
    sys.exit(rc)
PY
    tty_calls="$(cat "${TTY_ORDER}")"
    svc_line="$(grep -n '^setup service ' "${TTY_ORDER}" | head -n 1 | cut -d: -f1)"
    pair_line="$(grep -n '^pair$' "${TTY_ORDER}" | head -n 1 | cut -d: -f1)"
    [[ -n "${svc_line}" && -n "${pair_line}" && "${svc_line}" -lt "${pair_line}" ]] \
      || fail "expected setup service before pair on TTY; got:\n${tty_calls}"
  fi
  pass "opt-in --with-service + --with-tailscale + --https-port + --pair E2E (missing, logged-out, active, idempotent, TTY ordering)"
elif [[ -n "${TEST_SRCDIR:-}" ]]; then
  fail "expected compiled imp binary at ${ROOT}/imp/imp inside hermetic test runfiles"
fi

echo "=== [scripts/install_test.sh] ALL ${PASS_COUNT} TESTS PASSED ==="
