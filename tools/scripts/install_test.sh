#!/usr/bin/env bash
# shellcheck disable=SC2002  # Intentional `cat | sh` pipes keep stdin non-seekable like `curl | sh`.
# Hermetic end-to-end tests for tools/scripts/install.sh and root install.sh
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
      if [[ -x "${cand}/tools/scripts/install.sh" && -x "${cand}/install.sh" ]]; then
        ROOT="${cand}"
        return 0
      fi
      local nested
      nested="$(find "${cand}" -maxdepth 7 -path '*/tools/scripts/install.sh' -print -quit 2>/dev/null || true)"
      if [[ -n "${nested}" ]]; then
        ROOT="$(cd "$(dirname "${nested}")/../.." && pwd)"
        return 0
      fi
    done
  fi
  local script_dir
  script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  ROOT="$(cd "${script_dir}/../.." && pwd)"
}

resolve_paths
SCRIPTS_INSTALL="${ROOT}/tools/scripts/install.sh"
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
  local rel_root="$1" tag="$2" bin_src="${3:-}" target="${4:-}"
  local pkg dl stage
  if [[ -z "${target}" ]]; then
    target="$(host_target)"
  fi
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

echo "=== [tools/scripts/install_test.sh] Testing tools/scripts/install.sh & install.sh ==="

# 1. Executable bits, POSIX + bash syntax, and truncated-pipe guard.
[[ -x "${SCRIPTS_INSTALL}" ]] || fail "tools/scripts/install.sh must be executable"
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
[[ "${rc}" -ne 0 ]] || fail "truncated tools/scripts/install.sh must fail"
[[ ! -e "${TMP_ROOT}/trunc" ]] || fail "truncated tools/scripts/install.sh must not create HOME"
pass "executable bits, sh/bash syntax, and truncated-pipe guard"

# 1b. Short install URL documented in README.md and installer headers; canonical raw upstream URL preserved.
root_header="$(head -n 10 "${ROOT_INSTALL}")"
scripts_header="$(head -n 20 "${SCRIPTS_INSTALL}")"
assert_contains "install.sh leads with short install URL" "curl -fsSL https://suo.is/imp | sh" "${root_header}"
assert_contains "install.sh preserves canonical raw URL" "curl -fsSL https://raw.githubusercontent.com/danielsuo/impromptu/main/install.sh | sh" "${root_header}"
assert_contains "tools/scripts/install.sh documents short install URL" "curl -fsSL https://suo.is/imp | sh -s --" "${scripts_header}"
assert_contains "tools/scripts/install.sh preserves canonical IMP_ENTRY_DEFAULT_URL" \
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
for flag in --release --head --channel --src-dir --dry-run --prefix --from-source --with-service --tailscale --with-tailscale --no-tailscale --tailscale-port --https-port --tailscale-authkey-file --pair --port --ui-port --yes; do
  assert_contains "help lists ${flag}" "${flag}" "${help_out}"
done
assert_contains "help lists IMP_NO_TAILSCALE" "IMP_NO_TAILSCALE" "${help_out}"
for bad_args in \
  "--port 0" \
  "--port 07700" \
  "--port 65536" \
  "--port nope" \
  "--ui-port 0" \
  "--https-port 0" \
  "--https-port 0443" \
  "--https-port 65536" \
  "--https-port nope" \
  "--tailscale-port 65536" \
  "--channel nightly" \
  "--channel=beta" \
  "--release --head" \
  "--release --from-source" \
  "--channel release --head" \
  "--tailscale --no-tailscale" \
  "--no-tailscale --tailscale" \
  "--with-tailscale --no-tailscale" \
  "--no-tailscale --tailscale-authkey-file ${TMP_ROOT}/k" \
  "--tailscale-authkey-file ${TMP_ROOT}/k" \
  "--tailscale --tailscale-authkey secret" \
  "--tailscale --tailscale-auth-key=secret" \
  "--prefix ${TMP_ROOT}/p --install-dir ${TMP_ROOT}/d" \
  "--unknown-flag"; do
  rc=0
  # shellcheck disable=SC2086
  env -i HOME="${TMP_ROOT}/bad_h" PATH="${PATH}" TMPDIR="${TMP_ROOT}" \
    "${SCRIPTS_INSTALL}" --dry-run ${bad_args} >/dev/null 2>&1 || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "expected failure for: ${bad_args}"
done
rc=0
out="$(env -i HOME="${TMP_ROOT}/bad_h" PATH="${PATH}" TMPDIR="${TMP_ROOT}" \
  IMP_TAILSCALE=1 "${SCRIPTS_INSTALL}" --dry-run --no-tailscale 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "expected conflict for IMP_TAILSCALE=1 with --no-tailscale"
assert_contains "conflict mentions mutually exclusive" "mutually exclusive" "${out}"
rc=0
out="$(env -i HOME="${TMP_ROOT}/bad_h" PATH="${PATH}" TMPDIR="${TMP_ROOT}" \
  IMP_NO_TAILSCALE=maybe "${SCRIPTS_INSTALL}" --dry-run 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "expected failure for IMP_NO_TAILSCALE=maybe"
assert_contains "invalid IMP_NO_TAILSCALE msg" "invalid boolean value 'maybe'" "${out}"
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

out="$(env -i HOME="${DRY_HOME}" PATH="${LINUX_SHIM}:${DRY_POISON}:${PATH}" TMPDIR="${TMP_ROOT}" \
  "${SCRIPTS_INSTALL}" --dry-run --yes 2>&1)"
assert_contains "plain dry-run describes tailscale auto-discovery" "auto-discover running node" "${out}"
[[ ! -e "${DRY_MARK}" ]] || fail "plain --dry-run must not invoke tailscale probe or host tools"
out="$(env -i HOME="${DRY_HOME}" PATH="${LINUX_SHIM}:${DRY_POISON}:${PATH}" TMPDIR="${TMP_ROOT}" \
  "${SCRIPTS_INSTALL}" --dry-run --no-tailscale --yes 2>&1)"
assert_contains "dry-run --no-tailscale skips" "skip auto-discovery (--no-tailscale)" "${out}"
[[ ! -e "${DRY_MARK}" ]] || fail "--dry-run --no-tailscale must not invoke host tools"
pass "--dry-run (Linux & macOS, local & piped) plans core + add-ons with zero side effects"

# 4. Core install (local & piped) with --prefix: initializes config/state, never clobbers on re-run,
#    never touches systemctl/launchctl, and only runs a read-only `tailscale status --json` probe
#    (skipping silently when unreachable).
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
if [[ -e "${CORE_MARK}" ]]; then
  assert_eq "core install only runs read-only tailscale status probe" \
    "tailscale status --json" "$(cat "${CORE_MARK}")"
  rm -f "${CORE_MARK}"
fi
assert_not_contains "unreachable tailscale probe emits no Tailscale output" "Tailscale" "${out}"
assert_not_contains "unreachable tailscale probe emits no warning" \
  "[imp-install] warning:" "$(printf '%s\n' "${out}" | grep -Ev 'Detected (glibc|musl)' || true)"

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
if [[ -e "${CORE_MARK}" ]]; then
  assert_eq "re-run core install only runs read-only tailscale status probe" \
    "tailscale status --json" "$(cat "${CORE_MARK}")"
  rm -f "${CORE_MARK}"
fi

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
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --from-source --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "--from-source without cc must fail"
assert_contains "linux missing cc hint" "build-essential" "${out}"
assert_eq "cargo not invoked when cc missing" "" "$(cat "${CARGO_LOG}")"

rc=0
out="$(env -i HOME="${TMP_ROOT}/nocc_mac" PATH="${MAC_SHIM}:${NOCC_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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
  IMP_SOURCE_DIR="${MAC_FB_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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
HAS_REAL_GIT=0
if command -v git >/dev/null 2>&1; then
  HAS_REAL_GIT=1
  GIT_WORK="${TMP_ROOT}/git_work"
  mkdir -p "${GIT_WORK}/imp"
  printf '/target/\nCargo.lock\n' > "${GIT_WORK}/.gitignore"
  printf '[workspace]\nmembers = ["imp"]\n' > "${GIT_WORK}/Cargo.toml"
  printf '[package]\nname = "impromptu"\nversion = "0.7.0"\n' > "${GIT_WORK}/imp/Cargo.toml"
  printf 'git-main' > "${GIT_WORK}/HEAD_MARKER"
  git -C "${GIT_WORK}" init -q
  git -C "${GIT_WORK}" checkout -q -b main
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com add .
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com commit -q -m "initial main"
  git clone -q --bare "${GIT_WORK}" "${TMP_ROOT}/remote_impromptu.git"
  git --git-dir="${TMP_ROOT}/remote_impromptu.git" symbolic-ref HEAD refs/heads/main
  git -C "${GIT_WORK}" remote add origin "${TMP_ROOT}/remote_impromptu.git"
else
  cat > "${HEAD_CARGO_BIN}/git" <<EOF
#!/bin/sh
set -eu
[ "\${1:-}" = "--version" ] && { echo "git version 2.40.0"; exit 0; }
if [ "\${1:-}" = "-C" ]; then
  shift 2
  case "\${1:-}" in
    rev-parse) echo "true"; exit 0 ;;
    remote) echo "${GIT_REMOTE_URL}"; exit 0 ;;
    status|fetch|show-ref|checkout|pull) exit 0 ;;
    ls-files) exit 1 ;;
  esac
fi
[ "\${1:-}" = "clone" ] || exit 1
shift
branch=""; dest=""
while [ \$# -gt 0 ]; do
  case "\$1" in
    --branch) branch="\$2"; shift 2 ;;
    --depth) shift 2 ;;
    --) shift ;;
    *) dest="\$1"; shift ;;
  esac
done
[ "\${branch}" = "main" ] && [ -n "\${dest}" ] || exit 1
mkdir -p "\${dest}/imp" "\${dest}/.git"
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
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh -s -- --head --yes 2>&1)"
assert_contains "installed from main-head" "main-head" "${out}"
assert_eq "head binary runs" "imp 0.7.0-dev (git-main)" "$("${HEAD_HOME}/.local/bin/imp" --version)"
assert_contains "cargo build release" "build --release --manifest-path " "$(cat "${HEAD_CARGO_LOG}")"
[[ -f "${HEAD_HOME}/.config/impromptu/config.toml" ]] || fail "expected config from piped --head"
assert_eq "head tmp cleaned" "" "$(ls -A "${HEAD_TMP}")"

# (b) Piped `install.sh | sh -s -- --from-source` AND `IMP_FROM_SOURCE=1` with no local checkout,
#     plus local `./tools/scripts/install.sh --head` ignoring local checkout and fetching remote main HEAD.
PIPE_SRC_HOME="${TMP_ROOT}/pipe_src_home"
mkdir -p "${PIPE_SRC_HOME}"
(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${PIPE_SRC_HOME}" \
  PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh -s -- --from-source --yes >/dev/null 2>&1)
assert_eq "piped --from-source clones main" "imp 0.7.0-dev (git-main)" "$("${PIPE_SRC_HOME}/.local/bin/imp" --version)"

ENV_SRC_HOME="${TMP_ROOT}/env_src_home"
mkdir -p "${ENV_SRC_HOME}"
(cd "${EMPTY_CWD}" && cat "${ROOT_INSTALL}" | env -i HOME="${ENV_SRC_HOME}" \
  PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_FROM_SOURCE=1 IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh >/dev/null 2>&1)
assert_eq "piped IMP_FROM_SOURCE=1 clones main" "imp 0.7.0-dev (git-main)" "$("${ENV_SRC_HOME}/.local/bin/imp" --version)"

LOCAL_HEAD_HOME="${TMP_ROOT}/local_head_home"
mkdir -p "${LOCAL_HEAD_HOME}"
env -i HOME="${LOCAL_HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes >/dev/null 2>&1
assert_eq "local --head fetches remote main" "imp 0.7.0-dev (git-main)" "$("${LOCAL_HEAD_HOME}/.local/bin/imp" --version)"

# (c) Piped `tools/scripts/install.sh | bash -s -- --head` via IMP_SOURCE_ARCHIVE_URL with NO git in PATH,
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
  IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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
  GITHUB_TOKEN="${PRIV_TOK}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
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

# 5c. Managed --head checkout idempotency, git pull --ff-only, untracked Cargo.lock,
#     --head <-> --release switching, dirty/diverged/non-git/origin-mismatch safety,
#     and authenticated git clone via transient GIT_ASKPASS (zero token in argv).
HEAD_MANAGED_SRC="${HEAD_HOME}/.local/share/impromptu/src"
HEAD_META="${HEAD_HOME}/.config/impromptu/install.toml"
[[ -d "${HEAD_MANAGED_SRC}/.git" ]] || fail "expected persistent managed git checkout at ${HEAD_MANAGED_SRC}"
[[ -f "${HEAD_META}" ]] || fail "expected install.toml after --head"
assert_contains "head meta channel" 'channel = "head"' "$(cat "${HEAD_META}")"
assert_contains "head meta source_dir" "source_dir = \"${HEAD_MANAGED_SRC}\"" "$(cat "${HEAD_META}")"
assert_contains "head meta remote" 'remote = "origin"' "$(cat "${HEAD_META}")"
assert_contains "head meta branch" 'branch = "main"' "$(cat "${HEAD_META}")"
assert_contains "tarball head meta channel" 'channel = "head"' "$(cat "${TAR_HOME}/.config/impromptu/install.toml")"
assert_not_contains "tarball head meta omits tmp source_dir" "source_dir" "$(cat "${TAR_HOME}/.config/impromptu/install.toml")"

if [[ "${HAS_REAL_GIT}" == "1" ]]; then
  # Simulate gitignored Cargo.lock generated on first build and custom user config.toml.
  printf '# generated lock\n' > "${HEAD_MANAGED_SRC}/Cargo.lock"
  printf '# keep me\n[ui]\nport = 8441\n' > "${HEAD_HOME}/.config/impromptu/config.toml"
  cp "${HEAD_HOME}/.config/impromptu/config.toml" "${TMP_ROOT}/head_cfg.ref"
  cp "${HEAD_META}" "${TMP_ROOT}/head_meta.ref"

  # Push 2 commits to bare origin/main; verify real `imp upgrade check --json` sees 2-commit delta!
  printf 'git-main-2' > "${GIT_WORK}/HEAD_MARKER"
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com commit -q -am "feat: commit two"
  printf 'git-main-3' > "${GIT_WORK}/HEAD_MARKER"
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com commit -q -am "fix: commit three"
  git -C "${GIT_WORK}" push -q origin main

  if [[ -n "${REAL_IMP}" && -x "${REAL_IMP}" ]]; then
    chk_out="$(env -i HOME="${HEAD_HOME}" PATH="/usr/bin:/bin" "${REAL_IMP}" upgrade check --json 2>&1)"
    assert_contains "imp upgrade check sees available" '"available": true' "${chk_out}"
    assert_contains "imp upgrade check source git" '"source": "git"' "${chk_out}"
    assert_contains "imp upgrade check 2-commit delta" '"total_pending_count": 2' "${chk_out}"
  fi

  # Re-run --head: fast-forwards managed checkout, omits --locked for gitignored Cargo.lock,
  # preserves config.toml and install.toml byte-for-byte.
  : > "${HEAD_CARGO_LOG}"
  out="$(env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --yes 2>&1)"
  assert_contains "head re-run updates checkout" "Updating managed Impromptu checkout" "${out}"
  assert_eq "head binary fast-forwarded" "imp 0.7.0-dev (git-main-3)" "$("${HEAD_HOME}/.local/bin/imp" --version)"
  assert_not_contains "gitignored Cargo.lock skips --locked" "--locked" "$(cat "${HEAD_CARGO_LOG}")"
  cmp -s "${TMP_ROOT}/head_cfg.ref" "${HEAD_HOME}/.config/impromptu/config.toml" \
    || fail "config.toml modified on --head re-run"
  cmp -s "${TMP_ROOT}/head_meta.ref" "${HEAD_META}" \
    || fail "install.toml modified on --head re-run"

  # Switch --head -> --release -> --head cleanly (preserving config.toml and managed checkout).
  env -i HOME="${HEAD_HOME}" PATH="${PATH}" TMPDIR="${HEAD_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --release --no-tailscale --yes >/dev/null 2>&1
  assert_contains "switched to release channel" 'channel = "release"' "$(cat "${HEAD_META}")"
  assert_not_contains "release meta drops source_dir" "source_dir" "$(cat "${HEAD_META}")"
  [[ -d "${HEAD_MANAGED_SRC}/.git" ]] || fail "switching to --release must not delete managed checkout"
  cmp -s "${TMP_ROOT}/head_cfg.ref" "${HEAD_HOME}/.config/impromptu/config.toml" \
    || fail "config.toml modified on --head -> --release switch"

  env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --channel head --yes >/dev/null 2>&1
  assert_contains "switched back to head channel" 'channel = "head"' "$(cat "${HEAD_META}")"
  assert_contains "head meta restores source_dir" "source_dir = \"${HEAD_MANAGED_SRC}\"" "$(cat "${HEAD_META}")"
  assert_eq "head binary restored" "imp 0.7.0-dev (git-main-3)" "$("${HEAD_HOME}/.local/bin/imp" --version)"
  cmp -s "${TMP_ROOT}/head_cfg.ref" "${HEAD_HOME}/.config/impromptu/config.toml" \
    || fail "config.toml modified on --release -> --head switch"

  # Custom relative --src-dir resolves to absolute source_dir in install.toml.
  CUSTOM_SRC_HOME="${TMP_ROOT}/custom_src_home"
  mkdir -p "${CUSTOM_SRC_HOME}/wd"
  (cd "${CUSTOM_SRC_HOME}/wd" && env -i HOME="${CUSTOM_SRC_HOME}" \
    PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --src-dir "./my-imp-src" --yes >/dev/null 2>&1)
  assert_contains "custom --src-dir absolute in meta" \
    "source_dir = \"${CUSTOM_SRC_HOME}/wd/my-imp-src\"" \
    "$(cat "${CUSTOM_SRC_HOME}/.config/impromptu/install.toml")"

  # Dirty checkout (modified tracked file & untracked file) fails closed with zero data loss.
  printf 'local-edit' > "${HEAD_MANAGED_SRC}/HEAD_MARKER"
  printf 'untracked-note' > "${HEAD_MANAGED_SRC}/LOCAL_NOTE.txt"
  rc=0
  out="$(env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--head must fail on dirty checkout"
  assert_contains "dirty checkout error" "uncommitted or untracked" "${out}"
  assert_eq "dirty tracked file preserved" "local-edit" "$(cat "${HEAD_MANAGED_SRC}/HEAD_MARKER")"
  assert_eq "dirty untracked file preserved" "untracked-note" "$(cat "${HEAD_MANAGED_SRC}/LOCAL_NOTE.txt")"
  rm -f "${HEAD_MANAGED_SRC}/LOCAL_NOTE.txt"

  # Diverged checkout (local commit + different remote commit) fails closed without resetting.
  git -C "${HEAD_MANAGED_SRC}" -c user.name=test -c user.email=test@example.com commit -q -am "local: diverge"
  local_div_sha="$(git -C "${HEAD_MANAGED_SRC}" rev-parse HEAD)"
  printf 'git-main-4' > "${GIT_WORK}/HEAD_MARKER"
  git -C "${GIT_WORK}" -c user.name=test -c user.email=test@example.com commit -q -am "upstream: four"
  git -C "${GIT_WORK}" push -q origin main
  rc=0
  out="$(env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--head must fail on diverged checkout"
  assert_contains "diverged checkout error" "fast-forward" "${out}"
  assert_eq "diverged local commit preserved" "${local_div_sha}" "$(git -C "${HEAD_MANAGED_SRC}" rev-parse HEAD)"

  # Non-git non-empty --src-dir and mismatched origin fail closed without clobbering.
  NONGIT_DIR="${TMP_ROOT}/nongit_src"
  mkdir -p "${NONGIT_DIR}"
  printf 'precious' > "${NONGIT_DIR}/keep.txt"
  rc=0
  out="$(env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_SRC_DIR="${NONGIT_DIR}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--head must fail on non-git non-empty --src-dir"
  assert_contains "non-git src-dir error" "not a git checkout" "${out}"
  assert_eq "non-git file preserved" "precious" "$(cat "${NONGIT_DIR}/keep.txt")"

  rc=0
  out="$(env -i HOME="${HEAD_HOME}" PATH="${HEAD_CARGO_BIN}:/usr/bin:/bin" TMPDIR="${HEAD_TMP}" \
    IMP_GIT_URL="https://github.com/example/other.git" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--head must fail on mismatched origin URL"
  assert_contains "mismatched origin error" "has origin" "${out}"
fi

# Authenticated --head with git present uses transient GIT_ASKPASS (zero token in argv or tmp).
ASK_BIN="${TMP_ROOT}/ask_bin"
ASK_LOG="${TMP_ROOT}/ask_git.log"
ASK_HOME="${TMP_ROOT}/ask_home"
ASK_TOK="gh_askpass_secret_4242"
mkdir -p "${ASK_BIN}" "${ASK_HOME}"
ln -sf "${HEAD_CARGO_BIN}/cargo" "${ASK_BIN}/cargo"
ln -sf "${CARGO_BIN}/cc" "${ASK_BIN}/cc"
cat > "${ASK_BIN}/git" <<EOF
#!/bin/sh
set -eu
printf 'ARGV:%s\n' "\$*" >> '${ASK_LOG}'
[ -n "\${GIT_ASKPASS:-}" ] && [ -x "\${GIT_ASKPASS}" ] || exit 11
[ "\$("\${GIT_ASKPASS}" 'Username for https://github.com')" = "x-access-token" ] || exit 12
[ "\$("\${GIT_ASKPASS}" 'Password for https://github.com')" = "${ASK_TOK}" ] || exit 13
dest=""
for a in "\$@"; do dest="\${a}"; done
mkdir -p "\${dest}/imp" "\${dest}/.git"
cp '${TAR_STAGE}/danielsuo-impromptu-deadbeef/Cargo.toml' "\${dest}/Cargo.toml"
cp '${TAR_STAGE}/danielsuo-impromptu-deadbeef/imp/Cargo.toml' "\${dest}/imp/Cargo.toml"
printf 'askpass-main' > "\${dest}/HEAD_MARKER"
EOF
chmod 0755 "${ASK_BIN}/git"
env -i HOME="${ASK_HOME}" PATH="${ASK_BIN}:${NOGIT_BIN}" TMPDIR="${HEAD_TMP}" \
  GITHUB_TOKEN="${ASK_TOK}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes >/dev/null 2>&1
assert_eq "askpass --head built" "imp 0.7.0-dev (askpass-main)" "$("${ASK_HOME}/.local/bin/imp" --version)"
assert_not_contains "askpass token absent from git argv" "${ASK_TOK}" "$(cat "${ASK_LOG}")"
assert_eq "askpass tmp cleaned" "" "$(ls -A "${HEAD_TMP}")"
pass "managed --head idempotency, --head <-> --release switching, dirty/diverged safety, and GIT_ASKPASS"

# 5d. OS/distro detection (/etc/os-release + macOS) & idempotent build/run dependency installs
#     (apt-get, dnf, yum, pacman, apk, brew, Xcode CLT, rustup + $HOME/.cargo/env, MSRV >= 1.93).
DEP_CERT="${TMP_ROOT}/dep_ca.crt"
printf 'cert\n' > "${DEP_CERT}"
DEP_BASE="${TMP_ROOT}/dep_base_bin"
mkdir -p "${DEP_BASE}"
for t in sh bash awk basename cat chmod cp dirname env grep gzip head mkdir mktemp mv rm sed tail tar tr wc; do
  tp="$(command -v "${t}" || true)"
  [[ -n "${tp}" ]] && ln -sf "${tp}" "${DEP_BASE}/${t}"
done
make_uname_shim "${DEP_BASE}" "Linux" "x86_64"
printf '#!/bin/sh\necho 1000\n' > "${DEP_BASE}/id"
printf '#!/bin/sh\necho "libgcc_s.so.1 => /lib/libgcc_s.so.1"\n' > "${DEP_BASE}/ldconfig"
for t in ps unshare prlimit; do
  printf '#!/bin/sh\nexit 0\n' > "${DEP_BASE}/${t}"
done
cat > "${DEP_BASE}/sudo" <<'EOF'
#!/bin/sh
[ "$1" = "-n" ] || exit 9
shift
[ "$1" = "true" ] && exit 0
exec "$@"
EOF
chmod 0755 "${DEP_BASE}/id" "${DEP_BASE}/ldconfig" "${DEP_BASE}/ps" \
  "${DEP_BASE}/unshare" "${DEP_BASE}/prlimit" "${DEP_BASE}/sudo"

# Non-interactive without --yes gates system pkg installs and prints exact distro 1-liner.
# Also put a decoy apt-get on PATH for fedora/arch/alpine to verify /etc/os-release precedence,
# and include a shell-injection line in os-release to verify it is never sourced.
OSREL_PWN="${TMP_ROOT}/osrel_pwned"
for dcase in \
  "ubuntu:debian:apt-get:apt-get update && apt-get install -y --no-install-recommends curl git build-essential cmake pkg-config" \
  "fedora:rhel:dnf:dnf install -y curl git gcc gcc-c++ make cmake pkgconf-pkg-config" \
  "centos:rhel:yum:yum install -y curl git gcc gcc-c++ make cmake pkgconf-pkg-config" \
  "arch::pacman:pacman -Sy --noconfirm --needed curl git base-devel cmake pkgconf" \
  "alpine::apk:apk add --no-cache curl git build-base cmake pkgconf"; do
  IFS=':' read -r d_id d_like d_mgr d_want <<< "${dcase}"
  dbin="${TMP_ROOT}/dep_${d_id}_bin"
  dlog="${TMP_ROOT}/dep_${d_id}.log"
  dosrel="${TMP_ROOT}/osrel_${d_id}"
  cp -R "${DEP_BASE}" "${dbin}"
  # shellcheck disable=SC2016
  printf 'ID="%s"\nID_LIKE="%s"\nPRETTY_NAME="$(touch %s)"\n' "${d_id}" "${d_like}" "${OSREL_PWN}" > "${dosrel}"
  printf '#!/bin/sh\necho "DECOY" >> "%s"\nexit 1\n' "${dlog}" > "${dbin}/apt-get"
  printf '#!/bin/sh\necho "%s $*" >> "%s"\nexit 1\n' "${d_mgr}" "${dlog}" > "${dbin}/${d_mgr}"
  chmod 0755 "${dbin}/apt-get" "${dbin}/${d_mgr}"
  rc=0
  out="$(env -i HOME="${TMP_ROOT}/dep_${d_id}_h" PATH="${dbin}" TMPDIR="${HEAD_TMP}" \
    SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${dosrel}" \
    IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --head 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "${d_id} build deps without --yes must fail"
  assert_contains "${d_id} distro logged" "(${d_id})" "${out}"
  assert_contains "${d_id} --yes gate" "without --yes" "${out}"
  assert_contains "${d_id} exact 1-liner" "${d_want}" "${out}"
  [[ ! -e "${dlog}" ]] || fail "${d_id} must not invoke pkg manager without --yes"
  [[ ! -e "${OSREL_PWN}" ]] || fail "/etc/os-release must never be sourced"
done

# Ubuntu --head --yes installs missing build deps (apt-get, single update) + rustup (sources
# $HOME/.cargo/env), then re-run skips all already-present deps (zero apt-get / rustup calls).
UBU_BIN="${TMP_ROOT}/dep_ubu_run_bin"
UBU_HOME="${TMP_ROOT}/dep_ubu_home"
UBU_APT_LOG="${TMP_ROOT}/dep_ubu_apt.log"
UBU_RUSTUP_LOG="${TMP_ROOT}/dep_ubu_rustup.log"
cp -R "${DEP_BASE}" "${UBU_BIN}"
mkdir -p "${UBU_HOME}"
REAL_GIT_OR_STUB="$(command -v git || printf '%s/git' "${HEAD_CARGO_BIN}")"
cat > "${UBU_BIN}/curl" <<EOF
#!/bin/sh
set -eu
printf 'CURL:%s\n' "\$*" >> '${UBU_RUSTUP_LOG}'
out=""
prev=""
for a in "\$@"; do
  if [ "\${prev}" = "-o" ]; then out="\${a}"; fi
  prev="\${a}"
done
[ -n "\${out}" ] || exit 2
cat > "\${out}" <<'RSEOF'
#!/bin/sh
set -eu
printf 'RUSTUP_INIT:%s\n' "\$*" >> '${UBU_RUSTUP_LOG}'
mkdir -p "\${HOME}/.cargo/bin"
cp '${HEAD_CARGO_BIN}/cargo' "\${HOME}/.cargo/bin/cargo"
printf '#!/bin/sh\necho "rustc 1.93.0 (test)"\n' > "\${HOME}/.cargo/bin/rustc"
chmod 0755 "\${HOME}/.cargo/bin/cargo" "\${HOME}/.cargo/bin/rustc"
printf 'export PATH="%s/.cargo/bin:\$PATH"\n' "\${HOME}" > "\${HOME}/.cargo/env"
RSEOF
EOF
cat > "${UBU_BIN}/apt-get" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> '${UBU_APT_LOG}'
if [ "\$1" = "install" ]; then
  for arg in "\$@"; do
    case "\${arg}" in
      git) '$(command -v ln)' -sf '${REAL_GIT_OR_STUB}' '${UBU_BIN}/git' ;;
      build-essential) '$(command -v ln)' -sf '${CARGO_BIN}/cc' '${UBU_BIN}/cc' ;;
      cmake|pkg-config)
        printf '#!/bin/sh\nexit 0\n' > "${UBU_BIN}/\${arg}"
        chmod 0755 "${UBU_BIN}/\${arg}"
        ;;
    esac
  done
fi
EOF
chmod 0755 "${UBU_BIN}/curl" "${UBU_BIN}/apt-get"
out="$(env -i HOME="${UBU_HOME}" PATH="${UBU_BIN}" TMPDIR="${HEAD_TMP}" \
  SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${TMP_ROOT}/osrel_ubuntu" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes 2>&1)"
assert_eq "ubuntu apt-get update once" "1" "$(grep -c '^update ' "${UBU_APT_LOG}")"
assert_contains "ubuntu installed build deps" \
  "install -y --no-install-recommends git build-essential cmake pkg-config" "$(cat "${UBU_APT_LOG}")"
assert_contains "rustup fetched over tls1.2" "--proto =https --tlsv1.2 -sSf" "$(cat "${UBU_RUSTUP_LOG}")"
assert_contains "rustup url" "https://sh.rustup.rs" "$(cat "${UBU_RUSTUP_LOG}")"
assert_contains "rustup args" "RUSTUP_INIT:-y --no-modify-path --default-toolchain stable" "$(cat "${UBU_RUSTUP_LOG}")"
[[ -x "${UBU_HOME}/.local/bin/imp" ]] || fail "expected imp built after auto-installing deps + rustup"

# Second run: all deps + cargo already present -> zero apt-get or rustup calls.
: > "${UBU_APT_LOG}"
: > "${UBU_RUSTUP_LOG}"
out2="$(env -i HOME="${UBU_HOME}" PATH="${UBU_BIN}" TMPDIR="${HEAD_TMP}" \
  SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${TMP_ROOT}/osrel_ubuntu" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes 2>&1)"
assert_contains "all build deps present log" "All host build & runtime prerequisites are present" "${out2}"
assert_eq "idempotent zero apt-get calls" "" "$(cat "${UBU_APT_LOG}")"
assert_eq "idempotent zero rustup calls" "" "$(cat "${UBU_RUSTUP_LOG}")"

# Missing cargo alone, non-interactive without --yes: prints exact rustup 1-liner without calling curl.
rc=0
out="$(env -i HOME="${TMP_ROOT}/dep_nocargo_h" PATH="${UBU_BIN}" TMPDIR="${HEAD_TMP}" \
  SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${TMP_ROOT}/osrel_ubuntu" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "missing cargo without --yes must fail"
assert_contains "rustup exact 1-liner" \
  "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --no-modify-path" "${out}"
assert_eq "curl not called without --yes" "" "$(cat "${UBU_RUSTUP_LOG}")"

# Stale rustc (< 1.93.0) fails without --yes, upgrades via rustup stable with --yes.
MSRV_LOG="${TMP_ROOT}/dep_msrv.log"
cat > "${UBU_HOME}/.cargo/bin/rustc" <<'EOF'
#!/bin/sh
if [ "${RUSTUP_TOOLCHAIN:-}" = "stable" ]; then
  echo "rustc 1.95.0 (stable)"
else
  echo "rustc 1.85.0 (old)"
fi
EOF
printf '#!/bin/sh\necho "$*" >> "%s"\nexit 0\n' "${MSRV_LOG}" > "${UBU_HOME}/.cargo/bin/rustup"
chmod 0755 "${UBU_HOME}/.cargo/bin/rustc" "${UBU_HOME}/.cargo/bin/rustup"
rc=0
out="$(env -i HOME="${UBU_HOME}" PATH="${UBU_BIN}" TMPDIR="${HEAD_TMP}" \
  SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${TMP_ROOT}/osrel_ubuntu" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "stale rustc without --yes must fail"
assert_contains "stale rustc mentions 1.93.0" "1.93.0" "${out}"
[[ ! -e "${MSRV_LOG}" ]] || fail "rustup must not run without --yes"
env -i HOME="${UBU_HOME}" PATH="${UBU_BIN}" TMPDIR="${HEAD_TMP}" \
  SSL_CERT_FILE="${DEP_CERT}" IMP_OS_RELEASE_PATH="${TMP_ROOT}/osrel_ubuntu" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes >/dev/null 2>&1
assert_contains "rustup installs stable" "toolchain install stable --no-self-update" "$(cat "${MSRV_LOG}")"

# macOS: missing cc reports Xcode CLT; with cc + brew + --yes installs cmake & pkg-config via brew.
MAC_DEP_BIN="${TMP_ROOT}/dep_mac_bin"
MAC_BREW_LOG="${TMP_ROOT}/dep_mac_brew.log"
cp -R "${DEP_BASE}" "${MAC_DEP_BIN}"
make_uname_shim "${MAC_DEP_BIN}" "Darwin" "arm64"
ln -sf "${HEAD_CARGO_BIN}/cargo" "${MAC_DEP_BIN}/cargo"
ln -sf "${REAL_GIT_OR_STUB}" "${MAC_DEP_BIN}/git"
printf '#!/bin/sh\necho "$*" >> "%s"\nexit 0\n' "${MAC_BREW_LOG}" > "${MAC_DEP_BIN}/brew"
chmod 0755 "${MAC_DEP_BIN}/brew"
rc=0
out="$(env -i HOME="${TMP_ROOT}/dep_mac_h" PATH="${MAC_DEP_BIN}" TMPDIR="${HEAD_TMP}" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes 2>&1)" || rc=$?
[[ "${rc}" -ne 0 ]] || fail "macOS without Xcode CLT/cc must fail"
assert_contains "macOS CLT hint" "xcode-select --install" "${out}"
ln -sf "${CARGO_BIN}/cc" "${MAC_DEP_BIN}/cc"
env -i HOME="${TMP_ROOT}/dep_mac_h" PATH="${MAC_DEP_BIN}" TMPDIR="${HEAD_TMP}" \
  IMP_GIT_URL="${GIT_REMOTE_URL}" IMP_NO_MODIFY_PATH=1 \
  "${SCRIPTS_INSTALL}" --head --yes >/dev/null 2>&1
assert_contains "macOS brew installs cmake pkg-config" "install cmake pkg-config" "$(cat "${MAC_BREW_LOG}")"
pass "OS/distro detection (/etc/os-release + macOS) and idempotent build/run dep + rustup/MSRV installs"

# 6. Piped tools/scripts/install.sh HTTPS token handling: token never in argv, never sent to custom URL.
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
pass "piped tools/scripts/install.sh keeps GH_TOKEN in 0600 curl config (never in argv)"

# 6b. Fast Cargo source-build flags, OS-safe linker, sccache fallback, and ANSI color precedence.
FAST_BASE_BIN="${TMP_ROOT}/fast_base_bin"
FAST_TOOLS_BIN="${TMP_ROOT}/fast_tools_bin"
FAST_LOG="${TMP_ROOT}/fast_cargo.log"
mkdir -p "${FAST_BASE_BIN}" "${FAST_TOOLS_BIN}"
for t in sh bash basename cat chmod cp dirname env grep head ln mkdir mktemp mv rm sed tail timeout tr uname wc; do
  tp="$(command -v "${t}" || true)"
  [[ "${tp}" == /* ]] && ln -sf "${tp}" "${FAST_BASE_BIN}/${t}"
done
cat > "${FAST_BASE_BIN}/cargo" <<EOF
#!/bin/sh
set -eu
{
  printf 'ARGS=%s\n' "\$*"
  printf 'TARGET=%s\n' "\${CARGO_TARGET_DIR-}"
  printf 'COLOR=%s\n' "\${CARGO_TERM_COLOR-}"
  printf 'OPT=%s\n' "\${CARGO_PROFILE_RELEASE_OPT_LEVEL-}"
  printf 'LTO=%s\n' "\${CARGO_PROFILE_RELEASE_LTO-}"
  printf 'CGU=%s\n' "\${CARGO_PROFILE_RELEASE_CODEGEN_UNITS-}"
  printf 'SPLIT=%s\n' "\${CARGO_PROFILE_RELEASE_SPLIT_DEBUGINFO-}"
  printf 'INC=%s\n' "\${CARGO_INCREMENTAL-}"
  printf 'WRAP=%s\n' "\${RUSTC_WRAPPER-<unset>}"
  printf 'RF=%s\n' "\${RUSTFLAGS-<unset>}"
} > '${FAST_LOG}'
mkdir -p "\${CARGO_TARGET_DIR}/release"
printf '#!/bin/sh\necho "imp 0.6.0 (fast)"\n' > "\${CARGO_TARGET_DIR}/release/imp"
chmod 0755 "\${CARGO_TARGET_DIR}/release/imp"
EOF
chmod 0755 "${FAST_BASE_BIN}/cargo"
printf '#!/bin/sh\nexit 0\n' > "${FAST_BASE_BIN}/cc"
chmod 0755 "${FAST_BASE_BIN}/cc"

run_fast_install() {
  local tag="$1" shim="$2"
  shift 2
  local h="${TMP_ROOT}/fast_home_${tag}"
  mkdir -p "${h}"
  env -i HOME="${h}" PATH="${shim}:${FAST_TOOLS_BIN}:${FAST_BASE_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 "$@" \
    sh "${ROOT_INSTALL}" --from-source --install-dir "${h}/.local/bin" --no-setup --yes >/dev/null 2>&1
}

# (a) Linux fallback (no mold/lld/sccache), non-TTY -> default linker, incremental=1, color=never.
run_fast_install "lin_plain" "${LINUX_SHIM}"
fast_out="$(cat "${FAST_LOG}")"
assert_contains "fast deps opt-level=2" '--config profile.release.package."*".opt-level=2' "${fast_out}"
assert_contains "fast color never arg" "--color never" "${fast_out}"
assert_contains "fast opt=1" "OPT=1" "${fast_out}"
assert_contains "fast lto=off" "LTO=off" "${fast_out}"
assert_contains "fast cgu=256" "CGU=256" "${fast_out}"
assert_contains "fast split empty on linux" "SPLIT=" "${fast_out}"
assert_not_contains "fast no unpacked on linux" "SPLIT=unpacked" "${fast_out}"
assert_contains "fast inc=1 without sccache" "INC=1" "${fast_out}"
assert_contains "fast wrap unset" "WRAP=<unset>" "${fast_out}"
assert_contains "fast rf unset" "RF=<unset>" "${fast_out}"
assert_contains "fast persistent target" "TARGET=${FAKE_SRC}/target" "${fast_out}"

# (b) Linux with lld + unhealthy sccache + FORCE_COLOR=1 -> lld, no sccache, inc=1, color=always.
printf '#!/bin/sh\nexit 0\n' > "${FAST_TOOLS_BIN}/ld.lld"
printf '#!/bin/sh\nexit 1\n' > "${FAST_TOOLS_BIN}/sccache"
chmod 0755 "${FAST_TOOLS_BIN}/ld.lld" "${FAST_TOOLS_BIN}/sccache"
run_fast_install "lin_lld" "${LINUX_SHIM}" FORCE_COLOR=1
fast_out="$(cat "${FAST_LOG}")"
assert_contains "fast lld selected" "RF=-C link-arg=-fuse-ld=lld" "${fast_out}"
assert_contains "fast unhealthy sccache skipped" "WRAP=<unset>" "${fast_out}"
assert_contains "fast unhealthy sccache inc=1" "INC=1" "${fast_out}"
assert_contains "fast force color always" "COLOR=always" "${fast_out}"
assert_contains "fast force color arg" "--color always" "${fast_out}"

# (c) Linux with mold + healthy sccache + NO_COLOR=1 -> mold wins, sccache, inc=0, color=never.
printf '#!/bin/sh\nexit 0\n' > "${FAST_TOOLS_BIN}/mold"
printf '#!/bin/sh\n[ "$1" = "--show-stats" ]\n' > "${FAST_TOOLS_BIN}/sccache"
chmod 0755 "${FAST_TOOLS_BIN}/mold" "${FAST_TOOLS_BIN}/sccache"
run_fast_install "lin_mold" "${LINUX_SHIM}" FORCE_COLOR=1 NO_COLOR=1
fast_out="$(cat "${FAST_LOG}")"
assert_contains "fast mold beats lld" "RF=-C link-arg=-fuse-ld=mold" "${fast_out}"
assert_contains "fast healthy sccache" "WRAP=${FAST_TOOLS_BIN}/sccache" "${fast_out}"
assert_contains "fast sccache inc=0" "INC=0" "${fast_out}"
assert_contains "fast NO_COLOR beats FORCE_COLOR" "COLOR=never" "${fast_out}"

# (d) macOS with mold + lld + healthy sccache on PATH -> NEVER -fuse-ld=mold, split-debuginfo=unpacked.
run_fast_install "mac_fast" "${MAC_SHIM}" FORCE_COLOR=1 IMP_AGENT=1
fast_out="$(cat "${FAST_LOG}")"
assert_contains "fast mac split-debuginfo" "SPLIT=unpacked" "${fast_out}"
assert_contains "fast mac keeps native linker" "RF=<unset>" "${fast_out}"
assert_not_contains "fast mac never mold" "fuse-ld=mold" "${fast_out}"
assert_contains "fast mac sccache" "WRAP=${FAST_TOOLS_BIN}/sccache" "${fast_out}"
assert_contains "fast IMP_AGENT disables color" "COLOR=never" "${fast_out}"

# (e) Explicit RUSTC_WRAPPER="" and CARGO_TARGET_DIR are respected.
FAST_CUSTOM_TARGET="${TMP_ROOT}/fast_custom_target"
run_fast_install "lin_override" "${LINUX_SHIM}" RUSTC_WRAPPER="" CARGO_TARGET_DIR="${FAST_CUSTOM_TARGET}" CARGO_TERM_COLOR=always
fast_out="$(cat "${FAST_LOG}")"
assert_not_contains "fast empty RUSTC_WRAPPER preserved" "WRAP=${FAST_TOOLS_BIN}/sccache" "${fast_out}"
assert_contains "fast custom target respected" "TARGET=${FAST_CUSTOM_TARGET}" "${fast_out}"
assert_contains "fast inherited CARGO_TERM_COLOR" "COLOR=always" "${fast_out}"
run_fast_install "lin_nocolor_wins" "${LINUX_SHIM}" CARGO_TERM_COLOR=always NO_COLOR=1
assert_contains "fast NO_COLOR beats CARGO_TERM_COLOR" "COLOR=never" "$(cat "${FAST_LOG}")"
pass "fast Cargo source-build flags, OS-safe linker (Linux mold/lld, macOS native), sccache fallback, and color precedence"

# 6c. POSIX source-build per-step elapsed timers & summary (missing date, GNU +%s.%N, BSD .N).
TIMER_NO_DATE_HOME="${TMP_ROOT}/timer_nodate_home"
mkdir -p "${TIMER_NO_DATE_HOME}"
timer_out="$(env -i HOME="${TIMER_NO_DATE_HOME}" PATH="${LINUX_SHIM}:${FAST_BASE_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh "${ROOT_INSTALL}" --from-source --install-dir "${TIMER_NO_DATE_HOME}/.local/bin" --no-setup --yes 2>&1)"
assert_contains "timer missing-date logs install step" "[imp-install] Installing imp to " "${timer_out}"
assert_not_contains "timer missing-date omits fabricated summary" "Build summary:" "${timer_out}"
assert_not_contains "timer missing-date omits fabricated 0.0s" "(0.0s)" "${timer_out}"

TIMER_DATE_BIN="${TMP_ROOT}/timer_date_bin"
TIMER_DATE_SEQ="${TMP_ROOT}/timer_date.seq"
mkdir -p "${TIMER_DATE_BIN}"
cat > "${TIMER_DATE_BIN}/date" <<EOF
#!/bin/sh
set -eu
line="\$(head -n 1 '${TIMER_DATE_SEQ}')"
tail -n +2 '${TIMER_DATE_SEQ}' > '${TIMER_DATE_SEQ}.next'
mv '${TIMER_DATE_SEQ}.next' '${TIMER_DATE_SEQ}'
printf '%s\n' "\${line}"
EOF
chmod 0755 "${TIMER_DATE_BIN}/date"

printf '1000.01\n1000.20\n1074.49\n1074.50\n1075.40\n1075.60\n' > "${TIMER_DATE_SEQ}"
TIMER_GNU_HOME="${TMP_ROOT}/timer_gnu_home"
mkdir -p "${TIMER_GNU_HOME}"
timer_out="$(env -i HOME="${TIMER_GNU_HOME}" PATH="${TIMER_DATE_BIN}:${LINUX_SHIM}:${FAST_BASE_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh "${ROOT_INSTALL}" --from-source --install-dir "${TIMER_GNU_HOME}/.local/bin" --no-setup --yes 2>&1)"
timer_bin_bytes="$(wc -c < "${TIMER_GNU_HOME}/.local/bin/imp" | tr -d '[:space:]')"
assert_contains "timer GNU cargo elapsed" "[imp-install] Compiled imp (1m 14.2s)" "${timer_out}"
assert_contains "timer GNU install elapsed" "[imp-install] Installed binary (0.9s)" "${timer_out}"
assert_contains "timer GNU summary" \
  "[imp-install] Build summary: cargo 1m 14.2s · install 0.9s | total 1m 15.6s | binary ${timer_bin_bytes} B | profile release (opt=1, lto=off, cgu=256)" \
  "${timer_out}"
assert_not_contains "timer GNU no CR" $'\r' "${timer_out}"

printf '2000.N\n2001.N\n2005.N\n2005.N\n2006.N\n2006.N\n' > "${TIMER_DATE_SEQ}"
TIMER_BSD_HOME="${TMP_ROOT}/timer_bsd_home"
mkdir -p "${TIMER_BSD_HOME}"
timer_out="$(env -i HOME="${TIMER_BSD_HOME}" PATH="${TIMER_DATE_BIN}:${MAC_SHIM}:${FAST_BASE_BIN}" TMPDIR="${CORE_TMP}" \
  IMP_SOURCE_DIR="${FAKE_SRC}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
  sh "${ROOT_INSTALL}" --from-source --install-dir "${TIMER_BSD_HOME}/.local/bin" --no-setup --yes 2>&1)"
assert_contains "timer BSD cargo elapsed" "[imp-install] Compiled imp (4.0s)" "${timer_out}"
assert_contains "timer BSD install elapsed" "[imp-install] Installed binary (1.0s)" "${timer_out}"
assert_contains "timer BSD total" "total 6.0s" "${timer_out}"
pass "POSIX source-build per-step elapsed timers and summary (missing date, GNU, BSD)"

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
  for t in sh awk basename cat chmod cp dirname env grep gzip head id ln mkdir mktemp mv rm sed sha256sum shasum sleep tail tar timeout tr uname wc; do
    tp="$(command -v "${t}" || true)"
    [[ -n "${tp}" ]] && ln -sf "${tp}" "${MIN_BIN}/${t}"
  done

  # Pick an unused ephemeral port free on both 0.0.0.0 and 127.0.0.1 so `imp up --service`
  # (which probes the default 0.0.0.0 bind when device_auth = true) and `imp up --tailscale`
  # do not collide with host sockets bound on non-loopback interfaces.
  ADDON_PORT="8787"
  if command -v python3 >/dev/null 2>&1; then
    ADDON_PORT="$(python3 -c 'import socket; s=socket.socket(); s.bind(("0.0.0.0",0)); print(s.getsockname()[1]); s.close()')"
  fi

  # 7a. --with-tailscale with tailscale missing fails with actionable download + tailscale up hint.
  rc=0
  out="$(env -i HOME="${ADDON_HOME}" PATH="${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-tailscale --port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--with-tailscale must fail when tailscale is missing"
  assert_contains "missing tailscale url" "https://tailscale.com/download/" "${out}"
  assert_contains "missing tailscale up" "tailscale up" "${out}"

  # 7b. --with-tailscale with logged-out tailscale fails gracefully without calling up or serve.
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
  [[ ! -e "${TS_LOG}" ]] || fail "must not call tailscale up or serve when logged out (got: $(cat "${TS_LOG}"))"

  # 7c. Combined --with-service --with-tailscale --port <free> --yes hardens config.toml (0600,
  #     auth_token, device_auth, public_url, trusted_proxies) BEFORE starting the daemon, never
  #     prints auth_token, and is idempotent without rotating auth_token on re-run.
  printf '{"BackendState":"Running","Self":{"DNSName":"homebox.tail42.ts.net."}}\n' > "${TS_STATE}"
  out="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "prints tailscale https url" "https://homebox.tail42.ts.net" "${out}"
  assert_eq "tailscale serve invoked once" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
  ADDON_CFG="${ADDON_HOME}/.config/impromptu/config.toml"
  addon_cfg_body="$(cat "${ADDON_CFG}")"
  addon_mode="$(stat -c '%a' "${ADDON_CFG}" 2>/dev/null || stat -f '%Lp' "${ADDON_CFG}")"
  assert_eq "hardened config mode" "600" "${addon_mode}"
  assert_eq "starter config omits explicit bind key" "" "$(grep -E '^[[:space:]]*bind[[:space:]]*=' "${ADDON_CFG}" || true)"
  assert_contains "hardened device_auth" "device_auth = true" "${addon_cfg_body}"
  assert_contains "hardened public_url" 'public_url = "https://homebox.tail42.ts.net"' "${addon_cfg_body}"
  assert_contains "hardened trusted_proxies" 'trusted_proxies = ["127.0.0.1/32", "::1/128"]' "${addon_cfg_body}"
  addon_tok="$(sed -n 's/^auth_token = "\([0-9a-f]\{64\}\)"$/\1/p' "${ADDON_CFG}")"
  [[ "${#addon_tok}" -eq 64 ]] || fail "expected 64-hex-char auth_token in ${ADDON_CFG}"
  assert_not_contains "installer output never leaks auth_token" "${addon_tok}" "${out}"
  expected_exec_start="ExecStart=${ADDON_HOME}/.local/bin/imp up --supervised --config ${ADDON_CFG} --state ${ADDON_HOME}/.local/state/impromptu/store.db --data-dir ${ADDON_HOME}/.local/state/impromptu --port ${ADDON_PORT}"
  if [[ "$(uname -s)" == "Linux" ]]; then
    UNIT="${ADDON_HOME}/.config/systemd/user/impromptu.service"
    [[ -f "${UNIT}" ]] || fail "expected systemd unit at ${UNIT}"
    unit_body="$(cat "${UNIT}")"
    assert_eq "unit ExecStart runs supervised triad on configured port" "${expected_exec_start}" "$(grep '^ExecStart=' "${UNIT}" || true)"
    assert_not_contains "unit omits legacy ui subcommand" " ui --config " "${unit_body}"
    assert_not_contains "unit omits removed --bind flag" "--bind " "${unit_body}"
    assert_not_contains "unit omits transient IMP_NO_TAILSCALE" "IMP_NO_TAILSCALE" "${unit_body}"
    assert_contains "systemctl enable --now" "--user enable --now impromptu.service" "$(cat "${SYS_LOG}")"
    first_call="$(head -n 1 "${ORDER_LOG}")"
    assert_contains "tailscale hardening runs before systemctl enable" "tailscale:serve" "${first_call}"
    cp "${UNIT}" "${TMP_ROOT}/addon_unit.ref"
  fi

  # Re-run WITHOUT --port restarts the active unchanged service while preserving
  # existing config.toml [ui].port, unit contents, and auth_token.
  : > "${TS_LOG}"
  out2="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --yes 2>&1)"
  assert_contains "active service re-run restarts" "restarted" "${out2}"
  assert_not_contains "unchanged unit not marked installed/updated" "installed/updated" "${out2}"
  assert_contains "idempotent tailscale url" "https://homebox.tail42.ts.net" "${out2}"
  assert_eq "inherits configured port once" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
  assert_eq "auth_token preserved on re-run" "${addon_tok}" "$(sed -n 's/^auth_token = "\([0-9a-f]\{64\}\)"$/\1/p' "${ADDON_CFG}")"
  assert_not_contains "re-run output never leaks auth_token" "${addon_tok}" "${out2}"
  if [[ "$(uname -s)" == "Linux" ]]; then
    assert_eq "unit ExecStart preserved on re-run" "${expected_exec_start}" "$(grep '^ExecStart=' "${UNIT}" || true)"
    cmp -s "${TMP_ROOT}/addon_unit.ref" "${UNIT}" || fail "service unit must remain byte-identical on unchanged re-run"
  fi

  # 7d. --https-port 8443 + --pair --yes forwards --https-port 8443 once (without
  #     `imp up --service` re-running auto-discovery on :443) and never blocks non-TTY/--yes.
  : > "${TS_LOG}"
  out3="$(env -i HOME="${ADDON_HOME}" PATH="${ADDON_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --with-service --with-tailscale --https-port 8443 --pair --yes 2>&1)"
  assert_eq "forwards --https-port 8443 without :443 override" \
    "serve --bg --https=8443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS_LOG}")"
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
if [ "\$1" = "up" ] && [ "\$2" = "--help" ]; then
  printf -- '--service --tailscale --setup\n'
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
    "IMP_TAILSCALE_APP_CLI": f"{tmpdir}/no-tailscale-app",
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
    svc_line="$(grep -n '^up --service' "${TTY_ORDER}" | head -n 1 | cut -d: -f1)"
    pair_line="$(grep -n '^pair$' "${TTY_ORDER}" | head -n 1 | cut -d: -f1)"
    [[ -n "${svc_line}" && -n "${pair_line}" && "${svc_line}" -lt "${pair_line}" ]] \
      || fail "expected up --service before pair on TTY; got:\n${tty_calls}"
  fi
  pass "opt-in --with-service + --with-tailscale + --https-port + --pair E2E (missing, logged-out, active, idempotent, TTY ordering)"

  # 8. First-class --tailscale 5-state matrix (fresh, already-serving idempotent, :443 conflict,
  #    logged-out with authkey-file/env/interactive TTY, not-installed + HTTPS-disabled hint).
  TS5_HOME="${TMP_ROOT}/ts5_home"
  TS5_BIN="${TMP_ROOT}/ts5_bin"
  TS5_LOG="${TMP_ROOT}/ts5.log"
  TS5_STATE="${TMP_ROOT}/ts5_state.json"
  TS5_SERVE="${TMP_ROOT}/ts5_serve.json"
  TS5_KEY_SEEN="${TMP_ROOT}/ts5_key_seen"
  TS5_WRAP="${TMP_ROOT}/ts5_imp_wrap"
  TS5_REL="${TMP_ROOT}/ts5_rel"
  mkdir -p "${TS5_HOME}" "${TS5_BIN}"
  # Thin exec wrapper around REAL_IMP so the 10-case matrix avoids re-extracting
  # a multi-hundred-MB unstripped binary tarball on every state (tests 4 & 7 use REL).
  # shellcheck disable=SC2016
  printf '#!/bin/sh\nexec '\''%s'\'' "$@"\n' "${REAL_IMP}" > "${TS5_WRAP}"
  chmod 0755 "${TS5_WRAP}"
  make_release_fixture "${TS5_REL}" "v0.6.0" "${TS5_WRAP}"
  printf '{}\n' > "${TS5_SERVE}"
  cat > "${TS5_BIN}/tailscale" <<EOF
#!/bin/sh
set -eu
if [ "\${1:-}" = "status" ] && [ "\${2:-}" = "--json" ]; then
  cat '${TS5_STATE}'
  exit 0
fi
if [ "\${1:-}" = "serve" ] && [ "\${2:-}" = "status" ]; then
  cat '${TS5_SERVE}'
  exit 0
fi
if [ "\${1:-}" = "lock" ] && [ "\${2:-}" = "status" ]; then
  printf '{"Enabled":false}\n'
  exit 0
fi
printf '%s\n' "\$*" >> '${TS5_LOG}'
if [ "\${1:-}" = "up" ]; then
  case "\${2:-}" in
    --auth-key=file:*)
      kf="\${2#--auth-key=file:}"
      [ -f "\${kf}" ] || exit 19
      cp "\${kf}" '${TS5_KEY_SEEN}'
      ;;
  esac
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."}}\n' > '${TS5_STATE}'
fi
exit 0
EOF
  chmod 0755 "${TS5_BIN}/tailscale"

  # 8a. Not installed (non-interactive): actionable 1-liner + download URL + idempotent resume.
  rc=0
  out="$(env -i HOME="${TS5_HOME}" PATH="${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--tailscale must fail cleanly when tailscale is not installed"
  assert_contains "not-installed download url" "https://tailscale.com/download/" "${out}"
  assert_contains "not-installed tailscale up" "tailscale up" "${out}"
  assert_contains "not-installed resume hint" "--tailscale" "${out}"

  # 8b. Already running fresh (even with TAILSCALE_AUTHKEY set): zero re-auth, configures serve.
  : > "${TS5_LOG}"
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."}}\n' > "${TS5_STATE}"
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    TAILSCALE_AUTHKEY="tskey-must-not-reauth" \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "fresh prints https url" "https://box.tail99.ts.net" "${out}"
  assert_eq "fresh calls serve only (zero up)" \
    "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS5_LOG}")"
  assert_not_contains "fresh never leaks env key" "tskey-must-not-reauth" "${out}"

  # 8c. Already serving Impromptu on :443: strict idempotent no-op (zero serve --bg calls).
  : > "${TS5_LOG}"
  printf '{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:%s"}}}}}\n' \
    "${ADDON_PORT}" > "${TS5_SERVE}"
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "already-serving prints url" "https://box.tail99.ts.net" "${out}"
  assert_eq "already-serving makes zero serve calls" "" "$(cat "${TS5_LOG}")"

  # 8d. :443 occupied by another app (127.0.0.1:8080): refuses to clobber, suggests --tailscale-port 8443;
  #     re-running with --tailscale-port 8443 succeeds.
  : > "${TS5_LOG}"
  printf '{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}\n' \
    > "${TS5_SERVE}"
  rc=0
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--tailscale must refuse to clobber :443 occupied by another app"
  assert_contains "conflict names existing target" "http://127.0.0.1:8080" "${out}"
  assert_contains "conflict suggests --tailscale-port 8443" "--tailscale-port 8443" "${out}"
  assert_eq "conflict makes zero serve calls" "" "$(cat "${TS5_LOG}")"

  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --tailscale-port 8443 --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "fallback :8443 url" "https://box.tail99.ts.net:8443" "${out}"
  assert_eq "fallback :8443 serve call" \
    "serve --bg --https=8443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS5_LOG}")"

  # 8e. HTTPS certificates disabled on tailnet prints admin DNS link.
  printf '{}\n' > "${TS5_SERVE}"
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."},"CertDomains":[]}\n' > "${TS5_STATE}"
  rc=0
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "--tailscale must fail when HTTPS certs are disabled"
  assert_contains "https disabled admin link" "https://login.tailscale.com/admin/dns" "${out}"

  # 8f. Logged-out/stopped (NeedsLogin, NoState, Stopped): non-interactive hint (with safe AuthURL
  #     only and zero up/serve calls), --tailscale-authkey-file, and TAILSCALE_AUTHKEY env.
  expected_up_cmd="tailscale up"
  if [[ "$(uname -s)" == "Linux" ]]; then
    expected_up_cmd="sudo tailscale up"
  fi
  for ts_lo_state in NeedsLogin NoState Stopped; do
    : > "${TS5_LOG}"
    printf '{"BackendState":"%s","AuthURL":"https://login.tailscale.com/a/abc123"}\n' "${ts_lo_state}" > "${TS5_STATE}"
    rc=0
    out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
      IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
      "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
    [[ "${rc}" -ne 0 ]] || fail "--tailscale must fail when ${ts_lo_state} non-interactively"
    assert_contains "${ts_lo_state} hints OS tailscale up" "${expected_up_cmd}" "${out}"
    assert_contains "${ts_lo_state} surfaces https AuthURL" "AuthURL: https://login.tailscale.com/a/abc123" "${out}"
    assert_contains "${ts_lo_state} hints authkey file" "--tailscale-authkey-file" "${out}"
    assert_contains "${ts_lo_state} hints TAILSCALE_AUTHKEY" "TAILSCALE_AUTHKEY" "${out}"
    assert_eq "${ts_lo_state} makes zero up/serve calls" "" "$(cat "${TS5_LOG}")"
  done
  for bad_auth_url in "http://login.example.invalid/a/1" "https://login.example.invalid/a bad" $'https://login.example.invalid/a\033[31m'; do
    : > "${TS5_LOG}"
    printf '{"BackendState":"NeedsLogin","AuthURL":"%s"}\n' "${bad_auth_url}" > "${TS5_STATE}"
    rc=0
    out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
      IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
      "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
    [[ "${rc}" -ne 0 ]] || fail "--tailscale must fail when NeedsLogin with unsafe AuthURL"
    assert_not_contains "unsafe AuthURL omitted" "AuthURL:" "${out}"
    assert_not_contains "unsafe AuthURL host omitted" "login.example.invalid" "${out}"
    assert_eq "unsafe AuthURL makes zero up/serve calls" "" "$(cat "${TS5_LOG}")"
  done
  assert_eq "logged-out non-interactive tmp cleaned" "" "$(ls -A "${CORE_TMP}")"
  printf '{"BackendState":"NeedsLogin"}\n' > "${TS5_STATE}"

  TS5_KEY_FILE="${TMP_ROOT}/ts5.key"
  TS5_SECRET_FILE="tskey-auth-file-secret-111"
  (umask 077 && printf '%s\n' "${TS5_SECRET_FILE}" > "${TS5_KEY_FILE}")
  : > "${TS5_LOG}"
  rm -f "${TS5_KEY_SEEN}"
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale --tailscale-authkey-file "${TS5_KEY_FILE}" \
    --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "authkey-file uses file: flag" "up --auth-key=file:${TS5_KEY_FILE}" "$(cat "${TS5_LOG}")"
  assert_contains "authkey-file then serves" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS5_LOG}")"
  assert_eq "authkey-file content delivered" "${TS5_SECRET_FILE}" "$(cat "${TS5_KEY_SEEN}")"
  assert_not_contains "authkey-file secret absent from argv" "${TS5_SECRET_FILE}" "$(cat "${TS5_LOG}")"
  assert_not_contains "authkey-file secret absent from output" "${TS5_SECRET_FILE}" "${out}"

  TS5_SECRET_ENV="tskey-auth-env-secret-222"
  printf '{"BackendState":"Stopped"}\n' > "${TS5_STATE}"
  : > "${TS5_LOG}"
  rm -f "${TS5_KEY_SEEN}"
  out="$(env -i HOME="${TS5_HOME}" PATH="${TS5_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    TAILSCALE_AUTHKEY="${TS5_SECRET_ENV}" \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_contains "env authkey uses file: flag" "up --auth-key=file:" "$(cat "${TS5_LOG}")"
  assert_eq "env authkey content delivered" "${TS5_SECRET_ENV}" "$(cat "${TS5_KEY_SEEN}")"
  assert_not_contains "env authkey absent from argv" "${TS5_SECRET_ENV}" "$(cat "${TS5_LOG}")"
  assert_not_contains "env authkey absent from output" "${TS5_SECRET_ENV}" "${out}"
  assert_eq "env authkey tmp cleaned" "" "$(ls -A "${CORE_TMP}")"

  # 8g. Interactive PTY: logged-out runs `tailscale up` then serves; missing prompts [y/N] and respects 'n'.
  if command -v python3 >/dev/null 2>&1; then
    printf '{"BackendState":"NeedsLogin"}\n' > "${TS5_STATE}"
    : > "${TS5_LOG}"
    TS5_CURL_BIN="${TMP_ROOT}/ts5_curl_bin"
    TS5_CURL_MARK="${TMP_ROOT}/ts5_curl.called"
    mkdir -p "${TS5_CURL_BIN}"
    printf '#!/bin/sh\necho called > "%s"\nexit 1\n' "${TS5_CURL_MARK}" > "${TS5_CURL_BIN}/curl"
    cp "${TS5_CURL_BIN}/curl" "${TS5_CURL_BIN}/brew"
    chmod 0755 "${TS5_CURL_BIN}/curl" "${TS5_CURL_BIN}/brew"
    python3 - "${SCRIPTS_INSTALL}" "${TS5_HOME}" "${TS5_BIN}:${MIN_BIN}" \
      "${TS5_CURL_BIN}:${MIN_BIN}" "${CORE_TMP}" "${TS5_REL}" "${ADDON_PORT}" <<'PY'
import fcntl, os, pty, select, subprocess, sys, termios, time
script, home, path_ts, path_nots, tmpdir, rel, port = sys.argv[1:8]

def run_pty(path_val, reply=None):
    master, slave = pty.openpty()
    def make_ctty():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    env = {
        "HOME": home, "PATH": path_val, "TMPDIR": tmpdir,
        "IMP_RELEASE_BASE_URL": f"file://{rel}",
        "IMP_SKIP_DEPS": "1", "IMP_NO_MODIFY_PATH": "1",
    }
    proc = subprocess.Popen(
        [script, "--tailscale", "--ui-port", port],
        stdin=slave, stdout=slave, stderr=slave, env=env,
        close_fds=True, preexec_fn=make_ctty,
    )
    os.close(slave)
    chunks, sent = [], False
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        r, _, _ = select.select([master], [], [], 0.2)
        if r:
            try:
                data = os.read(master, 4096)
            except OSError:
                break
            if not data:
                break
            chunks.append(data)
            if reply and not sent and b"[y/N]" in b"".join(chunks):
                os.write(master, reply)
                sent = True
        elif proc.poll() is not None:
            break
    os.close(master)
    return proc.wait(timeout=10), b"".join(chunks).decode("utf-8", "replace")

rc, out = run_pty(path_ts)
assert rc == 0 and "https://box.tail99.ts.net" in out, f"interactive up failed rc={rc}:\n{out}"
rc2, out2 = run_pty(path_nots, reply=b"n\n")
assert rc2 != 0 and "[y/N]" in out2 and "https://tailscale.com/download/" in out2, f"decline failed rc={rc2}:\n{out2}"
PY
    assert_eq "interactive PTY ran tailscale up first" "up" "$(head -n 1 "${TS5_LOG}")"
    assert_contains "interactive PTY then served" "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TS5_LOG}")"
    [[ ! -e "${TS5_CURL_MARK}" ]] || fail "declining Tailscale install prompt must not invoke curl"
  fi
  pass "--tailscale 5-state matrix (not-installed, fresh, already-serving, :443 conflict, logged-out + secret hygiene)"

  # 9. Default Tailscale auto-discovery in plain install.sh (no --tailscale flag).
  TSA_HOME="${TMP_ROOT}/tsa_home"
  TSA_BIN="${TMP_ROOT}/tsa_bin"
  TSA_LOG="${TMP_ROOT}/tsa.log"
  TSA_ALL_LOG="${TMP_ROOT}/tsa_all.log"
  TSA_STATE="${TMP_ROOT}/tsa_state.json"
  TSA_SERVE="${TMP_ROOT}/tsa_serve.json"
  TSA_MODE="${TMP_ROOT}/tsa_mode"
  TSA_NO_APP="${TMP_ROOT}/no-tailscale-app"
  mkdir -p "${TSA_HOME}" "${TSA_BIN}"
  printf 'ok\n' > "${TSA_MODE}"
  printf '{}\n' > "${TSA_SERVE}"
  cat > "${TSA_BIN}/tailscale" <<EOF
#!/bin/sh
set -eu
printf '%s\n' "\$*" >> '${TSA_ALL_LOG}'
if [ "\${1:-}" = "status" ] && [ "\${2:-}" = "--json" ]; then
  mode="\$(cat '${TSA_MODE}')"
  case "\${mode}" in
    fail) exit 1 ;;
    hang) exec sleep 30 ;;
  esac
  cat '${TSA_STATE}'
  exit 0
fi
if [ "\${1:-}" = "serve" ] && [ "\${2:-}" = "status" ]; then
  cat '${TSA_SERVE}'
  exit 0
fi
if [ "\${1:-}" = "lock" ] && [ "\${2:-}" = "status" ]; then
  printf '{"Enabled":false}\n'
  exit 0
fi
printf '%s\n' "\$*" >> '${TSA_LOG}'
exit 0
EOF
  chmod 0755 "${TSA_BIN}/tailscale"

  # 9a. --no-tailscale, IMP_NO_TAILSCALE=1, and --no-setup skip Running Tailscale completely (0 calls),
  #     including when paired with --with-service (where `imp up --service` must not re-probe).
  printf '#!/bin/sh\nexit 0\n' > "${TSA_BIN}/systemctl"
  printf '#!/bin/sh\nexit 0\n' > "${TSA_BIN}/launchctl"
  chmod 0755 "${TSA_BIN}/systemctl" "${TSA_BIN}/launchctl"
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."}}\n' > "${TSA_STATE}"
  for opt_case in "flag" "env" "no_setup" "svc_no_tailscale" "svc_no_setup"; do
    : > "${TSA_ALL_LOG}"
    : > "${TSA_LOG}"
    case "${opt_case}" in
      flag)
        out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
          IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
          "${SCRIPTS_INSTALL}" --no-tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)"
        ;;
      env)
        out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
          IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
          IMP_NO_TAILSCALE=1 \
          "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
        ;;
      no_setup)
        out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
          IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
          "${SCRIPTS_INSTALL}" --no-setup --ui-port "${ADDON_PORT}" --yes 2>&1)"
        ;;
      svc_no_tailscale)
        out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
          IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
          "${SCRIPTS_INSTALL}" --with-service --no-tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)"
        ;;
      svc_no_setup)
        out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
          IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
          "${SCRIPTS_INSTALL}" --with-service --no-setup --ui-port "${ADDON_PORT}" --yes 2>&1)"
        ;;
    esac
    assert_eq "auto skip (${opt_case}) makes zero tailscale calls" "" "$(cat "${TSA_ALL_LOG}")"
    assert_not_contains "auto skip (${opt_case}) emits no Tailscale output" "Tailscale" "${out}"
    assert_not_contains "auto skip (${opt_case}) leaves config without public_url" \
      "box.tail99.ts.net" "$(cat "${TSA_HOME}/.config/impromptu/config.toml")"
  done

  # 9b. NeedsLogin (even with TAILSCALE_AUTHKEY set), Stopped, NoState, unreachable, and missing skip silently.
  for ts_state in NeedsLogin Stopped NoState; do
    : > "${TSA_ALL_LOG}"
    : > "${TSA_LOG}"
    printf '{"BackendState":"%s"}\n' "${ts_state}" > "${TSA_STATE}"
    out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
      IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
      TAILSCALE_AUTHKEY="tskey-auto-must-ignore" \
      "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
    assert_eq "auto ${ts_state} only probes status --json" "status --json" "$(cat "${TSA_ALL_LOG}")"
    assert_eq "auto ${ts_state} makes zero mutating calls" "" "$(cat "${TSA_LOG}")"
    assert_not_contains "auto ${ts_state} silent (no Tailscale)" "Tailscale" "${out}"
    assert_not_contains "auto ${ts_state} silent (no warning)" "[imp-install] warning:" "${out}"
    assert_not_contains "auto ${ts_state} silent (no error)" "[imp-install] error:" "${out}"
    assert_not_contains "auto ${ts_state} never leaks key" "tskey-auto-must-ignore" "${out}"
  done

  : > "${TSA_ALL_LOG}"
  : > "${TSA_LOG}"
  printf 'fail\n' > "${TSA_MODE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto unreachable only probes status --json" "status --json" "$(cat "${TSA_ALL_LOG}")"
  assert_eq "auto unreachable makes zero mutating calls" "" "$(cat "${TSA_LOG}")"
  assert_not_contains "auto unreachable silent" "Tailscale" "${out}"
  assert_not_contains "auto unreachable no warning" "[imp-install] warning:" "${out}"

  out="$(env -i HOME="${TSA_HOME}" PATH="${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    IMP_TAILSCALE_APP_CLI="${TSA_NO_APP}" \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_not_contains "auto missing silent (no Tailscale)" "Tailscale" "${out}"
  assert_not_contains "auto missing silent (no warning)" "[imp-install] warning:" "${out}"
  assert_not_contains "auto missing silent (no prompt)" "[y/N]" "${out}"

  # 9c. Hung `tailscale status --json` is bounded (<= 2s probe) and skipped silently.
  : > "${TSA_ALL_LOG}"
  : > "${TSA_LOG}"
  printf 'hang\n' > "${TSA_MODE}"
  tsa_t0="${SECONDS}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  tsa_elapsed=$((SECONDS - tsa_t0))
  [[ "${tsa_elapsed}" -lt 10 ]] || fail "hung tailscale probe exceeded bound (${tsa_elapsed}s)"
  assert_eq "auto hung makes zero mutating calls" "" "$(cat "${TSA_LOG}")"
  assert_not_contains "auto hung silent (no Tailscale)" "Tailscale" "${out}"
  assert_not_contains "auto hung silent (no warning)" "[imp-install] warning:" "${out}"
  assert_not_contains "auto hung silent (no Terminated)" "Terminated" "${out}"
  printf 'ok\n' > "${TSA_MODE}"

  # 9d. Interactive PTY (existing config): NeedsLogin and missing never prompt or run `tailscale up`.
  if command -v python3 >/dev/null 2>&1; then
    printf '{"BackendState":"NeedsLogin"}\n' > "${TSA_STATE}"
    : > "${TSA_LOG}"
    rm -f "${TS5_CURL_MARK}"
    python3 - "${SCRIPTS_INSTALL}" "${TSA_HOME}" "${TSA_BIN}:${MIN_BIN}" \
      "${TS5_CURL_BIN}:${MIN_BIN}" "${CORE_TMP}" "${TS5_REL}" "${ADDON_PORT}" "${TSA_NO_APP}" <<'PY'
import fcntl, os, pty, select, subprocess, sys, termios, time
script, home, path_ts, path_nots, tmpdir, rel, port, no_app = sys.argv[1:9]

def run_pty(path_val):
    master, slave = pty.openpty()
    def make_ctty():
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    env = {
        "HOME": home, "PATH": path_val, "TMPDIR": tmpdir,
        "IMP_RELEASE_BASE_URL": f"file://{rel}",
        "IMP_SKIP_DEPS": "1", "IMP_NO_MODIFY_PATH": "1",
        "IMP_TAILSCALE_APP_CLI": no_app,
    }
    proc = subprocess.Popen(
        [script, "--ui-port", port],
        stdin=slave, stdout=slave, stderr=slave, env=env,
        close_fds=True, preexec_fn=make_ctty,
    )
    os.close(slave)
    chunks = []
    deadline = time.monotonic() + 20.0
    while time.monotonic() < deadline:
        r, _, _ = select.select([master], [], [], 0.2)
        if r:
            try:
                data = os.read(master, 4096)
            except OSError:
                break
            if not data:
                break
            chunks.append(data)
        elif proc.poll() is not None:
            break
    os.close(master)
    return proc.wait(timeout=10), b"".join(chunks).decode("utf-8", "replace")

for label, p in (("NeedsLogin", path_ts), ("missing", path_nots)):
    rc, out = run_pty(p)
    assert rc == 0, f"auto PTY {label} failed rc={rc}:\n{out}"
    for bad in ("[y/N]", "Tailscale", "tailscale up", "[imp-install] warning:"):
        assert bad not in out, f"auto PTY {label} unexpectedly printed {bad!r}:\n{out}"
PY
    assert_eq "auto PTY NeedsLogin made zero up/serve calls" "" "$(cat "${TSA_LOG}")"
    [[ ! -e "${TS5_CURL_MARK}" ]] || fail "auto PTY missing must never invoke curl/brew"
  fi

  # 9e. Running + busy :443, HTTPS certs disabled, MagicDNS disabled, and active Funnel:
  #     all non-fatal (exit 0), zero clobber, config.toml untouched, actionable 1-line warning.
  cp "${TSA_HOME}/.config/impromptu/config.toml" "${TMP_ROOT}/tsa_cfg_before.ref"
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."}}\n' > "${TSA_STATE}"
  printf '{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}\n' \
    > "${TSA_SERVE}"
  : > "${TSA_LOG}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto busy :443 makes zero serve calls" "" "$(cat "${TSA_LOG}")"
  assert_contains "auto busy :443 warns" "[imp-install] warning: Tailscale" "${out}"
  assert_contains "auto busy :443 hints --tailscale-port 8443" "--tailscale-port 8443" "${out}"
  assert_contains "auto busy :443 hints imp up --tailscale" "imp up --tailscale --https-port 8443" "${out}"
  cmp -s "${TMP_ROOT}/tsa_cfg_before.ref" "${TSA_HOME}/.config/impromptu/config.toml" \
    || fail "auto busy :443 must not modify config.toml"
  "${TSA_HOME}/.local/bin/imp" --version >/dev/null

  printf '{}\n' > "${TSA_SERVE}"
  for dns_json in \
    '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."},"CertDomains":[]}' \
    '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."},"CurrentTailnet":{"MagicDNSEnabled":false}}'; do
    : > "${TSA_LOG}"
    printf '%s\n' "${dns_json}" > "${TSA_STATE}"
    out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
      IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
      "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
    assert_eq "auto dns/https disabled makes zero serve calls" "" "$(cat "${TSA_LOG}")"
    assert_contains "auto dns/https disabled warns" "[imp-install] warning: Tailscale" "${out}"
    assert_contains "auto dns/https disabled prints admin link" "https://login.tailscale.com/admin/dns" "${out}"
    cmp -s "${TMP_ROOT}/tsa_cfg_before.ref" "${TSA_HOME}/.config/impromptu/config.toml" \
      || fail "auto dns/https disabled must not modify config.toml"
  done

  : > "${TSA_LOG}"
  printf '{"BackendState":"Running","Self":{"DNSName":"box.tail99.ts.net."}}\n' > "${TSA_STATE}"
  printf '{"AllowFunnel":{"box.tail99.ts.net:443":true}}\n' > "${TSA_SERVE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto active funnel makes zero mutating calls" "" "$(cat "${TSA_LOG}")"
  assert_contains "auto active funnel warns" "Tailscale Funnel is active" "${out}"
  cmp -s "${TMP_ROOT}/tsa_cfg_before.ref" "${TSA_HOME}/.config/impromptu/config.toml" \
    || fail "auto active funnel must not modify config.toml"

  # 9f. Running fresh -> auto-configures private HTTPS (zero re-auth, zero funnel), prints URL + QR hint;
  #     re-run when already serving is a strict idempotent no-op.
  : > "${TSA_LOG}"
  printf '{}\n' > "${TSA_SERVE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    TAILSCALE_AUTHKEY="tskey-auto-no-reauth" \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto fresh calls serve only (zero up/funnel)" \
    "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TSA_LOG}")"
  assert_not_contains "auto fresh never invokes funnel" "funnel" "$(cat "${TSA_ALL_LOG}")"
  assert_contains "auto fresh prints https url" "https://box.tail99.ts.net" "${out}"
  assert_contains "auto fresh prints imp pair QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
  assert_not_contains "auto fresh never leaks env key" "tskey-auto-no-reauth" "${out}"
  cp "${TSA_HOME}/.config/impromptu/config.toml" "${TMP_ROOT}/tsa_cfg_after.ref"

  : > "${TSA_LOG}"
  printf '{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:%s"}}}}}\n' \
    "${ADDON_PORT}" > "${TSA_SERVE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto already-serving makes zero serve calls" "" "$(cat "${TSA_LOG}")"
  assert_contains "auto already-serving prints https url" "https://box.tail99.ts.net" "${out}"
  assert_contains "auto already-serving prints imp pair QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
  cmp -s "${TMP_ROOT}/tsa_cfg_after.ref" "${TSA_HOME}/.config/impromptu/config.toml" \
    || fail "auto already-serving re-run must keep config.toml byte-identical"

  # 9g. Re-running plain install.sh with --tailscale-port 8443 while :443 is busy succeeds.
  : > "${TSA_LOG}"
  printf '{"TCP":{"443":{"HTTPS":true}},"Web":{"box.tail99.ts.net:443":{"Handlers":{"/":{"Proxy":"http://127.0.0.1:8080"}}}}}\n' \
    > "${TSA_SERVE}"
  out="$(env -i HOME="${TSA_HOME}" PATH="${TSA_BIN}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TS5_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    "${SCRIPTS_INSTALL}" --tailscale-port 8443 --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto --tailscale-port 8443 serve call" \
    "serve --bg --https=8443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TSA_LOG}")"
  assert_contains "auto --tailscale-port 8443 prints url" "https://box.tail99.ts.net:8443" "${out}"

  # 9h. macOS Tailscale.app/Contents/MacOS/Tailscale CLI fallback (no `tailscale` in PATH).
  TSA_MAC_HOME="${TMP_ROOT}/tsa_mac_home"
  TSA_MAC_APP_DIR="${TMP_ROOT}/fake_apps/Tailscale.app/Contents/MacOS"
  TSA_MAC_REL="${TMP_ROOT}/tsa_mac_rel"
  mkdir -p "${TSA_MAC_HOME}" "${TSA_MAC_APP_DIR}"
  cp "${TSA_BIN}/tailscale" "${TSA_MAC_APP_DIR}/Tailscale"
  chmod 0755 "${TSA_MAC_APP_DIR}/Tailscale"
  make_release_fixture "${TSA_MAC_REL}" "v0.6.0" "${TS5_WRAP}" "aarch64-apple-darwin"
  : > "${TSA_LOG}"
  printf '{}\n' > "${TSA_SERVE}"
  out="$(env -i HOME="${TSA_MAC_HOME}" XDG_CONFIG_HOME="${TSA_MAC_HOME}/.config" \
    PATH="${MAC_SHIM}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TSA_MAC_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    IMP_TAILSCALE_APP_CLI="${TSA_MAC_APP_DIR}/Tailscale" \
    "${SCRIPTS_INSTALL}" --ui-port "${ADDON_PORT}" --yes 2>&1)"
  assert_eq "auto macOS app fallback calls serve via transient shim" \
    "serve --bg --https=443 http://127.0.0.1:${ADDON_PORT}" "$(cat "${TSA_LOG}")"
  assert_contains "auto macOS app fallback prints url" "https://box.tail99.ts.net" "${out}"
  assert_contains "auto macOS app fallback prints QR hint" "run 'imp pair' to show a pairing QR code" "${out}"
  assert_eq "auto macOS app fallback cleans temp dir" "" "$(ls -A "${CORE_TMP}")"
  # Non-interactive explicit --tailscale via macOS Tailscale.app shim fails fast without sudo
  # and removes the transient shim/temp dir.
  : > "${TSA_LOG}"
  printf '{"BackendState":"NeedsLogin"}\n' > "${TSA_STATE}"
  rc=0
  out="$(env -i HOME="${TSA_MAC_HOME}" XDG_CONFIG_HOME="${TSA_MAC_HOME}/.config" \
    PATH="${MAC_SHIM}:${MIN_BIN}" TMPDIR="${CORE_TMP}" \
    IMP_RELEASE_BASE_URL="file://${TSA_MAC_REL}" IMP_SKIP_DEPS=1 IMP_NO_MODIFY_PATH=1 \
    IMP_TAILSCALE_APP_CLI="${TSA_MAC_APP_DIR}/Tailscale" \
    "${SCRIPTS_INSTALL}" --tailscale --ui-port "${ADDON_PORT}" --yes 2>&1)" || rc=$?
  [[ "${rc}" -ne 0 ]] || fail "macOS app fallback --tailscale must fail when NeedsLogin non-interactively"
  assert_contains "macOS NeedsLogin hints tailscale up" "tailscale up" "${out}"
  assert_not_contains "macOS NeedsLogin omits sudo" "sudo tailscale up" "${out}"
  assert_contains "macOS NeedsLogin hints authkey file" "--tailscale-authkey-file" "${out}"
  assert_eq "macOS NeedsLogin makes zero up/serve calls" "" "$(cat "${TSA_LOG}")"
  assert_eq "macOS NeedsLogin cleans temp dir" "" "$(ls -A "${CORE_TMP}")"
  pass "default Tailscale auto-discovery (Running/idempotent, busy :443, DNS/HTTPS, Funnel, --no-tailscale, silent skip, timeout, macOS app CLI)"
elif [[ -n "${TEST_SRCDIR:-}" ]]; then
  fail "expected compiled imp binary at ${ROOT}/imp/imp inside hermetic test runfiles"
fi

echo "=== [tools/scripts/install_test.sh] ALL ${PASS_COUNT} TESTS PASSED ==="
