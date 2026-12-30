#!/usr/bin/env bash
# Hermetic automated positive & negative tests for tools/verify/pre_push_audit.sh.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AUDIT_SH="${SCRIPT_DIR}/pre_push_audit.sh"
REAL_HOME="${HOME:-}"
export RUSTUP_HOME="${RUSTUP_HOME:-${REAL_HOME}/.rustup}"
export CARGO_HOME="${CARGO_HOME:-${REAL_HOME}/.cargo}"

if [[ ! -x "${AUDIT_SH}" ]]; then
  echo "  ✗ pre_push_audit.sh is missing or not executable: ${AUDIT_SH}" >&2
  exit 1
fi

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/pre_push_audit_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

if ! command -v git >/dev/null 2>&1; then
  mkdir -p "${TMP_ROOT}/bin"
  cat > "${TMP_ROOT}/bin/git" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
dir="."
if [[ "${1:-}" == "-C" ]]; then
  dir="$2"
  shift 2
fi
cmd="${1:-}"
shift || true
case "${cmd}" in
  init)
    mkdir -p "${dir}/.git"
    ;;
  config|add)
    ;;
  commit)
    rm -rf "${dir}/.git/head_snap"
    mkdir -p "${dir}/.git/head_snap"
    (
      cd "${dir}"
      find . -path './.git' -prune -o -type f -print0 | while IFS= read -r -d '' f; do
        rel="${f#./}"
        mkdir -p ".git/head_snap/$(dirname "${rel}")"
        cp -p "${rel}" ".git/head_snap/${rel}"
      done
    )
    ;;
  diff)
    if [[ -d "${dir}/.git/head_snap" ]]; then
      (
        cd "${dir}"
        {
          (cd .git/head_snap && find . -type f -print) | while IFS= read -r f; do
            rel="${f#./}"
            if [[ ! -f "${rel}" ]] || ! cmp -s "${rel}" ".git/head_snap/${rel}"; then
              printf '%s\n' "${rel}"
            fi
          done
        } | LC_ALL=C sort -u
      )
    fi
    ;;
  checkout)
    [[ "${1:-}" == "--" ]] && shift
    for rel in "$@"; do
      if [[ -f "${dir}/.git/head_snap/${rel}" ]]; then
        mkdir -p "${dir}/$(dirname "${rel}")"
        cp -p "${dir}/.git/head_snap/${rel}" "${dir}/${rel}"
      fi
    done
    ;;
  mv)
    mv "${dir}/$1" "${dir}/$2"
    ;;
  rev-parse)
    if [[ "${1:-}" == "--show-toplevel" ]]; then
      if [[ -e "${PWD}/.git" ]]; then
        pwd
        exit 0
      fi
      exit 128
    fi
    if [[ "${1:-}" == "--verify" && "${2:-}" == "HEAD" ]]; then
      [[ -d "${dir}/.git/head_snap" ]] && { echo "0000000"; exit 0; }
      exit 128
    fi
    ;;
  ls-files)
    # Emulate `git ls-files` (`-z -co` and `--others`) for hermetic sandboxes without git.
    nul=0
    others_only=0
    for a in "$@"; do
      [[ "${a}" == "-z" ]] && nul=1
      [[ "${a}" == "--others" ]] && others_only=1
    done
    (
      cd "${dir}"
      ignores=()
      if [[ -f ".gitignore" ]]; then
        while IFS= read -r line; do
          line="${line%/}"
          [[ -n "${line}" ]] && ignores+=("${line}")
        done < ".gitignore"
      fi
      find . -path './.git' -prune -o -type f -print0 | while IFS= read -r -d '' f; do
        rel="${f#./}"
        if [[ "${others_only}" -eq 1 && -f ".git/head_snap/${rel}" ]]; then
          continue
        fi
        skip=0
        for ig in "${ignores[@]+${ignores[@]}}"; do
          if [[ "${rel}" == "${ig}" || "${rel}" == "${ig}/"* ]]; then
            skip=1
            break
          fi
        done
        if [[ "${skip}" -eq 0 ]]; then
          if [[ "${nul}" -eq 1 ]]; then
            printf '%s\0' "${rel}"
          else
            printf '%s\n' "${rel}"
          fi
        fi
      done
    )
    ;;
  *)
    exit 1
    ;;
esac
EOF
  chmod +x "${TMP_ROOT}/bin/git"
  export PATH="${TMP_ROOT}/bin:${PATH}"
fi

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

init_clean_git_repo() {
  local dir="$1"
  mkdir -p "${dir}/src" "${dir}/tools/verify"
  cp "${AUDIT_SH}" "${dir}/tools/verify/pre_push_audit.sh"
  chmod +x "${dir}/tools/verify/pre_push_audit.sh"
  printf '# Clean OSS Repo\n' > "${dir}/README.md"
  printf 'pub fn ok() -> i32 { 1 }\n' > "${dir}/src/lib.rs"
  git -C "${dir}" init -q
  git -C "${dir}" config user.email "test@example.com"
  git -C "${dir}" config user.name "Test User"
  git -C "${dir}" add .
  git -C "${dir}" commit -q -m "initial"
}

echo "=== [test_pre_push_audit] Running automated tests ==="

# 1. Clean git repo passes, prints exact count, and never installs .git/hooks/pre-push.
REPO_OK="${TMP_ROOT}/repo_ok"
init_clean_git_repo "${REPO_OK}"
OUT_OK="$(HOME="${TMP_ROOT}/empty_home" "${REPO_OK}/tools/verify/pre_push_audit.sh" --root "${REPO_OK}" --skip-tests)"
echo "${OUT_OK}" | grep -qF "Scanned 3 file(s)"
if [[ -e "${REPO_OK}/.git/hooks/pre-push" ]]; then
  echo "  ✗ FAIL: pre_push_audit.sh installed a git hook!" >&2
  exit 1
fi
echo "  ✓ PASS: clean git repo (3 files) and zero .git/hooks/pre-push installed"
PASS_COUNT=$((PASS_COUNT + 1))

# 2. Dynamic discovery of a brand-new untracked subdir + clean file increments exact count.
mkdir -p "${REPO_OK}/new_feature/sub"
printf 'pub fn added() -> bool { true }\n' > "${REPO_OK}/new_feature/sub/mod.rs"
OUT_ADDED="$(HOME="${TMP_ROOT}/empty_home" "${REPO_OK}/tools/verify/pre_push_audit.sh" --root "${REPO_OK}" --skip-tests)"
echo "${OUT_ADDED}" | grep -qF "Scanned 4 file(s)"
echo "  ✓ PASS: dynamic discovery incremented count to 4 file(s) for untracked subdir"
PASS_COUNT=$((PASS_COUNT + 1))

# 3. Negative content checks in dynamically discovered newly added subdirectories/files.
# Construct leak payloads dynamically so this test file itself remains 100% OSS-clean.
INT_CORP_HOST="app.$(printf '%s.%s.com' 'corp' 'goo''gle')"
INT_GPLEX_HOST="dash.$(printf '%s.com' 'google''plex')"
PAYLOADS=(
  "monorepo-depot|$(printf '//%s/project/foo.rs' 'de''pot')"
  "monorepo-proto|$(printf '//%s/team/foo:bar' 'proto''types')"
  "monorepo-exp|$(printf '//%s/team/bar' 'experi''mental')"
  "monorepo-3p|$(printf '//%s/rust/serde' 'third_''party')"
  "home-workstation|$(printf '/usr/local/%s/home/dev/bin' 'goo''gle')"
  "home-macos|$(printf '/%s/alice/work/key' 'Us''ers')"
  "home-linux|$(printf '/%s/alice/work/key' 'ho''me')"
  "domain-corp|https://${INT_CORP_HOST}/api"
  "domain-gplex|https://${INT_GPLEX_HOST}/ui"
  "secret-pem|$(printf '%s%s' '-----BEGIN RSA ' 'PRIVATE KEY-----')"
  "secret-gh|$(printf 'ghp_%s' 'ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789')"
  "secret-aiza|$(printf 'AIza%s' 'SyA1234567890abcdefghijklmnopqrstuv')"
  "secret-akia|$(printf 'AKIA%s' 'IOSFODNN7EXAMPLE')"
  "secret-sk|$(printf 'sk-proj-%s' 'AbCdEfGhIjKlMnOpQrStUvWxYz0123456789')"
  "secret-bearer|$(printf 'Authorization: Bearer %s' 'eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9_abcdef')"
)

for entry in "${PAYLOADS[@]}"; do
  label="${entry%%|*}"
  payload="${entry#*|}"
  repo_neg="${TMP_ROOT}/neg_${label}"
  init_clean_git_repo "${repo_neg}"
  mkdir -p "${repo_neg}/brand_new_dir/nested"
  printf '%s\n' "${payload}" > "${repo_neg}/brand_new_dir/nested/leak.txt"
  assert_fail_contains \
    "dynamic discovery catches ${label} in new untracked subdir" \
    "brand_new_dir/nested/leak.txt" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${repo_neg}" --skip-tests
done

# 4. Forbidden repo/build/VCS artifacts in git mode (including gitignored internal dirs).
FORBIDDEN_FILES=(
  "BUILD"
  "nested/BUILD.bazel"
  "METADATA"
  "impromptu.blueprint"
  "nested/sub.blueprint"
  "nested/OWNERS"
  "$(printf '%s.%s.%s' 'co''py' 'ba''ra' 'sky')"
  "$(printf '%s/internal.rs' 'goo''gle')"
)

for rel in "${FORBIDDEN_FILES[@]}"; do
  safe_name="$(echo "${rel}" | tr '/.' '__')"
  repo_art="${TMP_ROOT}/art_${safe_name}"
  init_clean_git_repo "${repo_art}"
  mkdir -p "${repo_art}/$(dirname "${rel}")"
  printf '# artifact\n' > "${repo_art}/${rel}"
  assert_fail_contains \
    "git mode rejects forbidden artifact ${rel}" \
    "${rel}" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${repo_art}" --skip-tests
done

REPO_VCS="${TMP_ROOT}/art_vcs_ignored"
init_clean_git_repo "${REPO_VCS}"
VCS_DIR=".c""itc"
mkdir -p "${REPO_VCS}/${VCS_DIR}"
printf 'state\n' > "${REPO_VCS}/${VCS_DIR}/manifest.pb"
printf '%s/\n' "${VCS_DIR}" > "${REPO_VCS}/.gitignore"
assert_fail_contains \
  "git mode rejects gitignored VCS state directory" \
  "Forbidden VCS state directory" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${REPO_VCS}" --skip-tests

# 5. Non-git directory fallback walk excludes target/ and catches leaks in new subdirs.
NONGIT_DIR="${TMP_ROOT}/nongit"
mkdir -p "${NONGIT_DIR}/src" "${NONGIT_DIR}/target/debug"
printf 'pub fn clean() {}\n' > "${NONGIT_DIR}/src/lib.rs"
printf '// %s/ignored\n' 'de''pot' > "${NONGIT_DIR}/target/debug/junk.txt"
OUT_NONGIT="$(HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${NONGIT_DIR}" --skip-tests)"
echo "${OUT_NONGIT}" | grep -qF "Scanned 1 file(s)"
echo "  ✓ PASS: non-git tree walk excludes target/ and scans 1 file"
PASS_COUNT=$((PASS_COUNT + 1))

mkdir -p "${NONGIT_DIR}/added_pkg"
printf 'let p = "%s";\n' "$(printf '//%s/foo' 'de''pot')" > "${NONGIT_DIR}/added_pkg/leak.rs"
assert_fail_contains \
  "non-git tree walk catches leak in newly added directory" \
  "added_pkg/leak.rs" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${NONGIT_DIR}" --skip-tests

# 6. Monorepo layout mode skips BUILD & internal dir while scanning OSS files and delegating.
MONO_DIR="${TMP_ROOT}/monorepo"
INT_SUB="goo""gle"
mkdir -p "${MONO_DIR}/${INT_SUB}" "${MONO_DIR}/imp/src" "${MONO_DIR}/new_oss_dir"
printf 'rust_library(name = "impromptu")\n' > "${MONO_DIR}/BUILD"
printf 'blueprint_file = { owned = "//%s/foo" };\n' 'de''pot' > "${MONO_DIR}/project.blueprint"
printf 'rust_library(name = "internal")\n' > "${MONO_DIR}/${INT_SUB}/BUILD"
printf '// internal\n' > "${MONO_DIR}/${INT_SUB}/internal.rs"
mkdir -p "${MONO_DIR}/core/src"
printf 'pub fn oss() {}\n' > "${MONO_DIR}/core/src/lib.rs"
printf 'pub fn clean_new() {}\n' > "${MONO_DIR}/new_oss_dir/mod.rs"

MOCK_HOME="${TMP_ROOT}/mock_home"
mkdir -p "${MOCK_HOME}/.config/impromptu/verifiers"
MARKER_FILE="${TMP_ROOT}/oss_delegated.txt"
cat > "${MOCK_HOME}/.config/impromptu/verifiers/oss_export_check.sh" <<EOF
#!/usr/bin/env bash
echo "\$*" > "${MARKER_FILE}"
exit 0
EOF
chmod +x "${MOCK_HOME}/.config/impromptu/verifiers/oss_export_check.sh"

assert_fail_contains \
  "monorepo mode fails closed when internal oss_denylist.txt is missing" \
  "oss_denylist.txt" \
  env HOME="${MOCK_HOME}" "${AUDIT_SH}" --root "${MONO_DIR}" --skip-tests

mkdir -p "${MONO_DIR}/${INT_SUB}/verifiers"
printf '# synthetic test denylist\nzxq-secret-codename\n' > "${MONO_DIR}/${INT_SUB}/verifiers/oss_denylist.txt"

assert_pass \
  "monorepo mode allows BUILD + internal dir, scans new OSS dir, and delegates" \
  env HOME="${MOCK_HOME}" "${AUDIT_SH}" --root "${MONO_DIR}" --skip-tests
if [[ ! -f "${MARKER_FILE}" ]]; then
  echo "  ✗ FAIL: monorepo mode did not invoke oss_export_check.sh" >&2
  exit 1
fi
echo "  ✓ PASS: monorepo mode invoked oss_export_check.sh ($(cat "${MARKER_FILE}"))"
PASS_COUNT=$((PASS_COUNT + 1))

printf 'const BAD: &str = "%s";\n' "$(printf '//%s/foo' 'proto''types')" > "${MONO_DIR}/new_oss_dir/leak.rs"
assert_fail_contains \
  "monorepo mode still catches leaks in new OSS subdirs" \
  "new_oss_dir/leak.rs" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${MONO_DIR}" --skip-tests

# 7. Cargo workspace integration (if cargo is installed).
if command -v cargo >/dev/null 2>&1; then
  CARGO_REPO="${TMP_ROOT}/cargo_repo"
  init_clean_git_repo "${CARGO_REPO}"
  cat > "${CARGO_REPO}/Cargo.toml" <<'EOF'
[package]
name = "audit_smoke"
version = "0.1.0"
edition = "2021"
EOF
  cat > "${CARGO_REPO}/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 { a + b }
#[cfg(test)]
mod tests {
    #[test]
    fn works() { assert_eq!(super::add(2, 2), 4); }
}
EOF
  export CARGO_TARGET_DIR="${TMP_ROOT}/cargo_target"
  assert_pass \
    "cargo test --workspace passes on clean Cargo repo" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${CARGO_REPO}"

  cat > "${CARGO_REPO}/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 { a + b }
#[cfg(test)]
mod tests {
    #[test]
    fn fails() { assert_eq!(super::add(2, 2), 5); }
}
EOF
  assert_fail_contains \
    "failing cargo test fails pre_push_audit.sh" \
    "fails" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${CARGO_REPO}"
  assert_pass \
    "--skip-tests skips failing cargo test for fast static audit" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${CARGO_REPO}" --skip-tests

  if cargo clippy --version >/dev/null 2>&1; then
    cat > "${CARGO_REPO}/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 {
    let unused_val = 1;
    let _ = unused_val;
    if a == a { a + b } else { 0 }
}
#[cfg(test)]
mod tests {
    #[test]
    fn works() { assert_eq!(super::add(2, 2), 4); }
}
EOF
    assert_fail_contains \
      "clippy -D warnings catches bug in pre_push_audit.sh" \
      "eq_op" \
      env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${CARGO_REPO}"
    assert_pass \
      "--skip-clippy bypasses clippy while keeping cargo test active" \
      env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${CARGO_REPO}" --skip-clippy
  fi
else
  echo "  ~ SKIP: cargo not in PATH inside sandbox; cargo test integration skipped"
fi

# 8. Self-audit both scripts (dereferenced copy works even inside hermetic symlink runfiles)
# and, when running in a full checkout, audit the real parent repository too.
SELF_DIR="${TMP_ROOT}/self_audit/tools/verify"
mkdir -p "${SELF_DIR}"
cp -L "${AUDIT_SH}" "${SELF_DIR}/pre_push_audit.sh"
cp -L "${BASH_SOURCE[0]}" "${SELF_DIR}/test_pre_push_audit.sh"
chmod +x "${SELF_DIR}/pre_push_audit.sh" "${SELF_DIR}/test_pre_push_audit.sh"
assert_pass \
  "pre_push_audit.sh passes on clean copy of tools/verify/ (0 self-leaks)" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${TMP_ROOT}/self_audit" --skip-tests

REAL_IMP_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
if [[ -f "${REAL_IMP_ROOT}/core/src/lib.rs" && ! -L "${REAL_IMP_ROOT}/core/src/lib.rs" ]]; then
  assert_pass \
    "pre_push_audit.sh passes on real parent directory (${REAL_IMP_ROOT})" \
    env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${REAL_IMP_ROOT}" --allow-monorepo-layout --skip-tests
fi

# 9. Architectural invariant checks for `Agent = core + plugins`, thin `imp`, and `core` trims.
ARCH_OK="${TMP_ROOT}/arch_ok"
init_clean_git_repo "${ARCH_OK}"
mkdir -p "${ARCH_OK}/imp/src" "${ARCH_OK}/core/src" "${ARCH_OK}/imp/src/bin"
printf 'pub fn wire() {}\n' > "${ARCH_OK}/imp/src/lib.rs"
printf 'pub struct Context;\n' > "${ARCH_OK}/core/src/lib.rs"
printf 'fn main() {}\n' > "${ARCH_OK}/imp/src/bin/imp.rs"
assert_pass \
  "clean imp/src + core/src + imp/src passes architectural invariants" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${ARCH_OK}" --skip-tests

ARCH_BAD_AGENT_IMPL="${TMP_ROOT}/arch_bad_agent_impl"
init_clean_git_repo "${ARCH_BAD_AGENT_IMPL}"
mkdir -p "${ARCH_BAD_AGENT_IMPL}/imp/src" "${ARCH_BAD_AGENT_IMPL}/core/src"
printf 'struct Foo; impl Model for Foo {}\n' > "${ARCH_BAD_AGENT_IMPL}/imp/src/lib.rs"
printf 'pub struct Context;\n' > "${ARCH_BAD_AGENT_IMPL}/core/src/lib.rs"
assert_fail_contains \
  "pre_push_audit.sh rejects impl Model in imp/src/lib.rs" \
  "Agent = core + plugins" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${ARCH_BAD_AGENT_IMPL}" --skip-tests

ARCH_BAD_AGENT_HOOK="${TMP_ROOT}/arch_bad_agent_hook"
init_clean_git_repo "${ARCH_BAD_AGENT_HOOK}"
mkdir -p "${ARCH_BAD_AGENT_HOOK}/imp/src" "${ARCH_BAD_AGENT_HOOK}/core/src"
printf 'fn f(ctx: &mut Ctx) { ctx.observe("x", ["*"], |_, _| async { Ok(()) }); }\n' > "${ARCH_BAD_AGENT_HOOK}/imp/src/lib.rs"
printf 'pub struct Context;\n' > "${ARCH_BAD_AGENT_HOOK}/core/src/lib.rs"
assert_fail_contains \
  "pre_push_audit.sh rejects ctx.observe in imp/src/lib.rs" \
  "Agent = core + plugins" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${ARCH_BAD_AGENT_HOOK}" --skip-tests

ARCH_BAD_IMP="${TMP_ROOT}/arch_bad_imp"
init_clean_git_repo "${ARCH_BAD_IMP}"
mkdir -p "${ARCH_BAD_IMP}/imp/src" "${ARCH_BAD_IMP}/core/src"
printf 'pub fn wire() {}\n' > "${ARCH_BAD_IMP}/imp/src/lib.rs"
printf 'pub struct NoopModel;\n' > "${ARCH_BAD_IMP}/core/src/lib.rs"
assert_fail_contains \
  "pre_push_audit.sh rejects trimmed symbols in core/src" \
  "core trims" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${ARCH_BAD_IMP}" --skip-tests

# 10. Frontend TypeScript-only invariant checks (zero raw .js exemptions).
FE_OK="${TMP_ROOT}/fe_ok"
init_clean_git_repo "${FE_OK}"
mkdir -p "${FE_OK}/clients/web/components/dist" "${FE_OK}/packages/workbench/ui/dist"
printf 'console.log("ok");\n' > "${FE_OK}/clients/web/components/shell.ts"
printf '// Code generated by tsc from clients/web/components/shell.ts. DO NOT EDIT.\nconsole.log("ok");\n' > "${FE_OK}/clients/web/components/dist/shell.js"
printf 'console.log("ok");\n' > "${FE_OK}/packages/workbench/ui/index.ts"
printf '// Code generated by tsc from packages/workbench/ui/index.ts. DO NOT EDIT.\nconsole.log("ok");\n' > "${FE_OK}/packages/workbench/ui/dist/index.js"
assert_pass \
  "TypeScript sources + dist/ generated JS pass frontend TS check (zero exemptions)" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${FE_OK}" --skip-tests

FE_BAD_UI="${TMP_ROOT}/fe_bad_ui"
init_clean_git_repo "${FE_BAD_UI}"
mkdir -p "${FE_BAD_UI}/clients/web/components"
printf 'console.log("raw js");\n' > "${FE_BAD_UI}/clients/web/components/raw.js"
assert_fail_contains \
  "pre_push_audit.sh rejects raw .js in clients/web/" \
  "clients/web/components/raw.js" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${FE_BAD_UI}" --skip-tests

FE_BAD_PLUGIN="${TMP_ROOT}/fe_bad_plugin"
init_clean_git_repo "${FE_BAD_PLUGIN}"
mkdir -p "${FE_BAD_PLUGIN}/packages/workbench/ui"
printf 'console.log("raw js");\n' > "${FE_BAD_PLUGIN}/packages/workbench/ui/index.js"
assert_fail_contains \
  "pre_push_audit.sh rejects raw .js in packages/*/ui/" \
  "packages/workbench/ui/index.js" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${FE_BAD_PLUGIN}" --skip-tests

# 11. Cargo target-dir isolation across distinct workspaces and OSS export delegation.
CARGO_ENV_SRC="${SCRIPT_DIR}/_cargo_env.sh"
if [[ -f "${CARGO_ENV_SRC}" ]]; then
  SHARED_HOME="${TMP_ROOT}/cargo_home"
  mkdir -p "${SHARED_HOME}/.cargo" "${SHARED_HOME}/.config/impromptu/verifiers" "${TMP_ROOT}/stub_bin"
  cat > "${SHARED_HOME}/.cargo/config.toml" <<EOF
[build]
target-dir = "${TMP_ROOT}/shared_cargo_target"
EOF
  cat > "${TMP_ROOT}/stub_bin/cargo" <<'EOF'
#!/usr/bin/env bash
printf '%s|%s\n' "${CARGO_TARGET_DIR:-UNSET}" "${CARGO_INCREMENTAL:-UNSET}" >> "${STUB_CARGO_LOG:?}"
exit 0
EOF
  chmod +x "${TMP_ROOT}/stub_bin/cargo"
  cat > "${SHARED_HOME}/.config/impromptu/verifiers/oss_export_check.sh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "${CARGO_TARGET_DIR:-UNSET}" >> "${STUB_OSS_LOG:?}"
exit 0
EOF
  chmod +x "${SHARED_HOME}/.config/impromptu/verifiers/oss_export_check.sh"

  setup_cargo_monorepo_fixture() {
    local dir="$1"
    local int_sub="goo""gle"
    local export_cfg="copy"".bara.sky"
    mkdir -p "${dir}/tools/verify" "${dir}/${int_sub}/verifiers"
    cp "${AUDIT_SH}" "${dir}/tools/verify/pre_push_audit.sh"
    chmod +x "${dir}/tools/verify/pre_push_audit.sh"
    cp "${CARGO_ENV_SRC}" "${dir}/tools/verify/_cargo_env.sh"
    printf '# Clean\n' > "${dir}/README.md"
    printf '[workspace]\n' > "${dir}/Cargo.toml"
    printf '# build\n' > "${dir}/BUILD"
    printf '# internal build\n' > "${dir}/${int_sub}/BUILD"
    printf 'zxq-secret-codename\n' > "${dir}/${int_sub}/verifiers/oss_denylist.txt"
    printf '# export cfg\n' > "${dir}/${export_cfg}"
  }

  REPO_CARGO_A="${TMP_ROOT}/cargo_ws_a"
  REPO_CARGO_B="${TMP_ROOT}/cargo_ws_b"
  setup_cargo_monorepo_fixture "${REPO_CARGO_A}"
  setup_cargo_monorepo_fixture "${REPO_CARGO_B}"
  STUB_LOG="${TMP_ROOT}/stub_cargo.log"
  OSS_LOG="${TMP_ROOT}/stub_oss.log"
  rm -f "${STUB_LOG}" "${OSS_LOG}"

  assert_pass \
    "pre_push_audit.sh pools CARGO_TARGET_DIR for workspace A (1.93.0 slot 0)" \
    env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
      RUSTUP_TOOLCHAIN="1.93.0" IMP_CARGO_POOL_SLOTS="4" IMP_CARGO_POOL_SLOT="0" \
      STUB_CARGO_LOG="${STUB_LOG}" STUB_OSS_LOG="${OSS_LOG}" \
      PATH="${TMP_ROOT}/stub_bin:${PATH}" \
      "${REPO_CARGO_A}/tools/verify/pre_push_audit.sh" --root "${REPO_CARGO_A}" --skip-clippy
  assert_pass \
    "pre_push_audit.sh pools CARGO_TARGET_DIR for workspace B (1.101.0 slot 1)" \
    env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
      RUSTUP_TOOLCHAIN="1.101.0" IMP_CARGO_POOL_SLOTS="4" IMP_CARGO_POOL_SLOT="1" \
      STUB_CARGO_LOG="${STUB_LOG}" STUB_OSS_LOG="${OSS_LOG}" \
      PATH="${TMP_ROOT}/stub_bin:${PATH}" \
      "${REPO_CARGO_B}/tools/verify/pre_push_audit.sh" --root "${REPO_CARGO_B}" --skip-clippy

  LINE_A="$(sed -n '1p' "${STUB_LOG}")"
  LINE_B="$(sed -n '2p' "${STUB_LOG}")"
  TD_A="${LINE_A%%|*}"
  INC_A="${LINE_A#*|}"
  TD_B="${LINE_B%%|*}"
  INC_B="${LINE_B#*|}"
  OSS_A="$(sed -n '1p' "${OSS_LOG}")"
  OSS_B="$(sed -n '2p' "${OSS_LOG}")"
  if [[ "${TD_A}" != "${TMP_ROOT}/shared_cargo_target/pool-1.93-0" || "${TD_B}" != "${TMP_ROOT}/shared_cargo_target/pool-1.101-1" ]]; then
    echo "  ✗ FAIL: expected pooled CARGO_TARGET_DIR values, got A='${TD_A}' B='${TD_B}'" >&2
    exit 1
  fi
  if [[ "${INC_A}" != "0" || "${INC_B}" != "0" ]]; then
    echo "  ✗ FAIL: expected CARGO_INCREMENTAL=0, got A='${INC_A}' B='${INC_B}'" >&2
    exit 1
  fi
  if [[ "${OSS_A}" != "${TD_A}-oss" || "${OSS_B}" != "${TD_B}-oss" || "${OSS_A}" == "${OSS_B}" ]]; then
    echo "  ✗ FAIL: expected isolated *-oss CARGO_TARGET_DIR for oss_export_check.sh, got A='${OSS_A}' B='${OSS_B}'" >&2
    exit 1
  fi
  # Verify 12 distinct workspaces stay bounded within <= 4 pool-1.101-* slots (never ws-*),
  # IMP_CARGO_POOL_SLOTS=1 yields pool-1.101, and explicit CARGO_TARGET_DIR is preserved.
  POOL_SAMPLE="$(
    for i in $(seq 1 12); do
      env -u CARGO_TARGET_DIR -u CARGO_INCREMENTAL -u IMP_CARGO_POOL_SLOT \
        HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
        RUSTUP_TOOLCHAIN="1.101.0" IMP_CARGO_POOL_SLOTS="4" \
        bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s\n" "${CARGO_TARGET_DIR}"' \
        _ "${CARGO_ENV_SRC}" "${TMP_ROOT}/ws_sample_${i}"
    done | LC_ALL=C sort -u
  )"
  POOL_UNIQ="$(printf '%s\n' "${POOL_SAMPLE}" | wc -l | tr -d ' ')"
  if [[ "${POOL_UNIQ}" -lt 2 || "${POOL_UNIQ}" -gt 4 ]] || printf '%s\n' "${POOL_SAMPLE}" | grep -qvE "/pool-1\.101-[0-3]$"; then
    echo "  ✗ FAIL: expected 2..4 bounded pool-1.101-[0-3] dirs, got (${POOL_UNIQ}): ${POOL_SAMPLE}" >&2
    exit 1
  fi
  POOL_SINGLE="$(
    env -u CARGO_TARGET_DIR -u IMP_CARGO_POOL_SLOT \
      HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
      RUSTUP_TOOLCHAIN="1.93.0" IMP_CARGO_POOL_SLOTS="1" \
      bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s\n" "${CARGO_TARGET_DIR}"' \
      _ "${CARGO_ENV_SRC}" "${REPO_CARGO_A}"
  )"
  POOL_EXPLICIT="$(
    env CARGO_TARGET_DIR="${TMP_ROOT}/custom_td" \
      HOME="${SHARED_HOME}" CARGO_HOME="${SHARED_HOME}/.cargo" \
      bash -c 'source "$1"; scope_cargo_target_dir "$2"; printf "%s\n" "${CARGO_TARGET_DIR}"' \
      _ "${CARGO_ENV_SRC}" "${REPO_CARGO_A}"
  )"
  if [[ "${POOL_SINGLE}" != "${TMP_ROOT}/shared_cargo_target/pool-1.93" || "${POOL_EXPLICIT}" != "${TMP_ROOT}/custom_td" ]]; then
    echo "  ✗ FAIL: unexpected single/explicit pool dirs: single='${POOL_SINGLE}' explicit='${POOL_EXPLICIT}'" >&2
    exit 1
  fi
  echo "  ✓ PASS: _cargo_env.sh pools CARGO_TARGET_DIR per toolchain (A=${TD_A##*/}, B=${TD_B##*/}, bounded=${POOL_UNIQ}/4, inc=0) and isolates *-oss"
  PASS_COUNT=$((PASS_COUNT + 1))
fi

# 12. G1-OSS: internal-symbol leaks in specs/**/*.md & OSS tests + .github/workflows/release.yml path checks.
G1_SPEC_LEAK="${TMP_ROOT}/g1_spec_leak"
init_clean_git_repo "${G1_SPEC_LEAK}"
mkdir -p "${G1_SPEC_LEAK}/specs"
printf '# Roadmap\n- Track %s%s/foo\n' "goo" "gle3" > "${G1_SPEC_LEAK}/specs/roadmap.md"
assert_fail_contains \
  "pre_push_audit.sh catches internal-symbol leak in specs/roadmap.md" \
  "specs/roadmap.md:2" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_SPEC_LEAK}" --skip-tests

G1_SPEC_EXTRA_LEAK="${TMP_ROOT}/g1_spec_extra_leak"
init_clean_git_repo "${G1_SPEC_EXTRA_LEAK}"
mkdir -p "${G1_SPEC_EXTRA_LEAK}/specs/adr"
printf '# ADR\n- See %s/999999999\n' "cl" > "${G1_SPEC_EXTRA_LEAK}/specs/adr/0001-leak.md"
assert_fail_contains \
  "pre_push_audit.sh catches scoped CL leak in specs/adr/*.md" \
  "specs/adr/0001-leak.md:2" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_SPEC_EXTRA_LEAK}" --skip-tests

G1_TEST_LEAK="${TMP_ROOT}/g1_test_leak"
init_clean_git_repo "${G1_TEST_LEAK}"
mkdir -p "${G1_TEST_LEAK}/core/tests"
printf '// regression from %s/999999999\n' "cl" > "${G1_TEST_LEAK}/core/tests/leak_test.rs"
assert_fail_contains \
  "pre_push_audit.sh catches internal symbol / CL leak in OSS tests" \
  "core/tests/leak_test.rs:1" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_TEST_LEAK}" --skip-tests

G1_REL_BAD="${TMP_ROOT}/g1_rel_bad"
init_clean_git_repo "${G1_REL_BAD}"
mkdir -p "${G1_REL_BAD}/.github/workflows" "${G1_REL_BAD}/clients/web/components/dist"
cat > "${G1_REL_BAD}/.github/workflows/release.yml" <<'EOF'
name: Release
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: |
          ./tools/verify/pre_push_audit.sh --skip-tests
          find clients/web/components/dist clients/web/deleted_features -type f
EOF
assert_fail_contains \
  "pre_push_audit.sh catches missing local path in .github/workflows/release.yml" \
  "clients/web/deleted_features" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_REL_BAD}" --skip-tests

G1_REL_GOOD="${TMP_ROOT}/g1_rel_good"
init_clean_git_repo "${G1_REL_GOOD}"
mkdir -p "${G1_REL_GOOD}/.github/workflows" "${G1_REL_GOOD}/clients/web/components/dist" "${G1_REL_GOOD}/packages/demo"
printf 'name = "demo"\n' > "${G1_REL_GOOD}/packages/demo/plugin.toml"
printf 'MIT\n' > "${G1_REL_GOOD}/LICENSE.md"
cat > "${G1_REL_GOOD}/.github/workflows/release.yml" <<'EOF'
name: Release
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - run: |
          ./tools/verify/pre_push_audit.sh --skip-tests
          for manifest in packages/*/plugin.toml; do
            echo "${manifest}"
          done
          find clients/web/components/dist -type f
          cp README.md "${RUNNER_TEMP}/README.md"
          if [[ -f LICENSE ]]; then
            cp LICENSE "${RUNNER_TEMP}/LICENSE"
          elif [[ -f LICENSE.md ]]; then
            cp LICENSE.md "${RUNNER_TEMP}/LICENSE"
          fi
          cd "${RUNNER_TEMP}/dist"
          sha256sum ./*.tar.gz
EOF
assert_pass \
  "pre_push_audit.sh passes valid .github/workflows/release.yml with actions/*, globs, if/elif fallback, and external cd" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_REL_GOOD}" --skip-tests

rm -f "${G1_REL_GOOD}/LICENSE.md"
assert_fail_contains \
  "pre_push_audit.sh catches if/elif fallback when neither LICENSE nor LICENSE.md exists" \
  "none of fallback paths exist" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${G1_REL_GOOD}" --skip-tests

# 13. External --denylist (case-insensitive content + path scan, fail-closed on missing/empty/invalid).
DENY_REPO="${TMP_ROOT}/deny_repo"
init_clean_git_repo "${DENY_REPO}"
DENY_FILE="${TMP_ROOT}/synthetic_denylist.txt"
printf '# comment line\n\n  zxq-codename-[0-9]+  \n(^|[^A-Za-z])qvx([^A-Za-z]|$)\n' > "${DENY_FILE}"
assert_pass \
  "--denylist passes on clean repo without false positives" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${DENY_FILE}" --skip-tests
assert_fail_contains \
  "--denylist fails closed when file is missing" \
  "missing or unreadable" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${TMP_ROOT}/nope.txt" --skip-tests
EMPTY_DENY="${TMP_ROOT}/empty_denylist.txt"
printf '# only comments\n   \n' > "${EMPTY_DENY}"
assert_fail_contains \
  "--denylist fails closed when file has zero active patterns" \
  "zero active patterns" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${EMPTY_DENY}" --skip-tests
BAD_DENY="${TMP_ROOT}/bad_denylist.txt"
printf '([unclosed\n' > "${BAD_DENY}"
assert_fail_contains \
  "--denylist fails closed on invalid POSIX ERE" \
  "Invalid POSIX ERE" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${BAD_DENY}" --skip-tests
mkdir -p "${DENY_REPO}/packages/demo/ui/dist"
printf 'export const x = "ZXQ-CODENAME-42";\n' > "${DENY_REPO}/packages/demo/ui/dist/index.js"
assert_fail_contains \
  "--denylist catches case-insensitive content leak inside dist/" \
  "packages/demo/ui/dist/index.js:1" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${DENY_FILE}" --skip-tests
rm -f "${DENY_REPO}/packages/demo/ui/dist/index.js"
mkdir -p "${DENY_REPO}/src"
: > "${DENY_REPO}/src/ZXQ-CODENAME-7_test.rs"
assert_fail_contains \
  "--denylist catches case-insensitive filename leak even in empty file" \
  "src/ZXQ-CODENAME-7_test.rs" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${DENY_REPO}" --denylist "${DENY_FILE}" --skip-tests
rm -f "${DENY_REPO}/src/ZXQ-CODENAME-7_test.rs"
rm -f "${MONO_DIR}/new_oss_dir/leak.rs"
printf 'See ZXQ-SECRET-CODENAME in docs.\n' > "${MONO_DIR}/new_oss_dir/notes.md"
assert_fail_contains \
  "monorepo mode auto-loads oss_denylist.txt and catches leaks in .md" \
  "new_oss_dir/notes.md:1" \
  env HOME="${TMP_ROOT}/empty_home" "${AUDIT_SH}" --root "${MONO_DIR}" --skip-tests

# 14. Write-protected UI invariant guard & unbypassable UI/plugin-only/mixed-diff gate.
INV_REPO="${TMP_ROOT}/inv_repo"
init_clean_git_repo "${INV_REPO}"
mkdir -p "${INV_REPO}/clients/web/tests" "${INV_REPO}/packages/swarm/ui" "${INV_REPO}/packages/workbench/src" "${INV_REPO}/tools/verify"
printf '// static invariant baseline\n' > "${INV_REPO}/clients/web/tests/invariants.test.ts"
printf '// cdp invariant baseline\n' > "${INV_REPO}/clients/web/tests/invariants_cdp.test.ts"
printf '.feed { min-width: 0; }\n' > "${INV_REPO}/packages/swarm/ui/feed.css"
printf 'pub fn ok() {}\n' > "${INV_REPO}/packages/workbench/src/lib.rs"
INV_LOG="${TMP_ROOT}/inv_calls.log"
FAKE_NODE="${TMP_ROOT}/fake_node.sh"
cat > "${FAKE_NODE}" <<'EOF'
#!/usr/bin/env bash
printf 'node %s\n' "$*" >> "${INV_TEST_LOG}"
printf 'node_py_no_bytecode=%s\n' "${PYTHONDONTWRITEBYTECODE-<unset>}" >> "${INV_TEST_LOG}"
if [[ "${INV_FAIL_STATIC:-0}" == "1" && "$*" == *"clients/web/tests/invariants.test.ts"* ]]; then
  exit 1
fi
exit 0
EOF
chmod +x "${FAKE_NODE}"
cat > "${INV_REPO}/tools/verify/doctor.sh" <<'EOF'
#!/usr/bin/env bash
printf 'doctor %s\n' "$*" >> "${INV_TEST_LOG}"
printf 'doctor_py_no_bytecode=%s\n' "${PYTHONDONTWRITEBYTECODE-<unset>}" >> "${INV_TEST_LOG}"
exit "${INV_FAIL_DOCTOR:-0}"
EOF
chmod +x "${INV_REPO}/tools/verify/doctor.sh"
git -C "${INV_REPO}" add -A
git -C "${INV_REPO}" commit -qm "seed ui invariants"

run_inv_audit() {
  env -u IMPROMPTU_UI_INVARIANT_CHANGE -u IMPROMPTU_UI_INVARIANT_REASON -u IMP_CHANGED_FILES \
    -u PYTHONDONTWRITEBYTECODE \
    HOME="${TMP_ROOT}/empty_home" NODE_BIN="${FAKE_NODE}" INV_TEST_LOG="${INV_LOG}" \
    "$@" "${AUDIT_SH}" --root "${INV_REPO}" --fast
}

# 14a. Backend-only diff does not run UI invariants or UI doctor.
: > "${INV_LOG}"
printf 'pub fn ok() -> u8 { 1 }\n' > "${INV_REPO}/packages/workbench/src/lib.rs"
assert_pass "backend-only diff passes without invoking UI invariant gate" run_inv_audit
if [[ -s "${INV_LOG}" ]]; then
  echo "  ✗ FAIL: backend-only diff unexpectedly invoked UI gate: $(cat "${INV_LOG}")" >&2
  exit 1
fi

# 14b. Mixed Rust + plugin-only CSS diff triggers invariants.test.ts + doctor --ui-only --strict.
: > "${INV_LOG}"
printf '.feed { min-width: 1px; }\n' > "${INV_REPO}/packages/swarm/ui/feed.css"
assert_pass "mixed Rust+plugin-UI diff runs invariants + ui doctor" run_inv_audit
if ! grep -q "clients/web/tests/invariants.test.ts" "${INV_LOG}" || ! grep -q -- "--ui-only --skip-build-fe --strict" "${INV_LOG}"; then
  echo "  ✗ FAIL: mixed Rust+UI diff missed invariants or doctor: $(cat "${INV_LOG}")" >&2
  exit 1
fi
if ! grep -q '^node_py_no_bytecode=1$' "${INV_LOG}" || ! grep -q '^doctor_py_no_bytecode=1$' "${INV_LOG}"; then
  echo "  ✗ FAIL: pre_push_audit.sh did not export PYTHONDONTWRITEBYTECODE=1 to child checks: $(cat "${INV_LOG}")" >&2
  exit 1
fi

# 14c. Plugin-only CSS diff fails closed when invariants.test.ts fails or NODE_BIN is invalid,
# and triggers targeted CDP invariant pattern in non-fast mode.
git -C "${INV_REPO}" checkout -- packages/workbench/src/lib.rs
assert_fail_contains \
  "plugin-only CSS diff fails closed on failing invariants.test.ts" \
  "UI static invariant suite failed" \
  run_inv_audit INV_FAIL_STATIC=1
assert_fail_contains \
  "plugin-only CSS diff fails closed on invalid NODE_BIN" \
  "node runtime not found" \
  run_inv_audit NODE_BIN="${TMP_ROOT}/missing_node"
: > "${INV_LOG}"
assert_pass \
  "plugin-only CSS diff runs targeted CDP invariants in full --skip-tests mode" \
  env -u IMPROMPTU_UI_INVARIANT_CHANGE -u IMPROMPTU_UI_INVARIANT_REASON -u IMP_CHANGED_FILES \
    HOME="${TMP_ROOT}/empty_home" NODE_BIN="${FAKE_NODE}" INV_TEST_LOG="${INV_LOG}" \
    "${AUDIT_SH}" --root "${INV_REPO}" --skip-tests
if ! grep -q -- "--test-name-pattern=INV-SCROLL-01|INV-FOCUS-02|INV-FEED-04|INV-LAYOUT-05 clients/web/tests/invariants_cdp.test.ts" "${INV_LOG}"; then
  echo "  ✗ FAIL: plugin-only CSS diff missed targeted CDP invariant run: $(cat "${INV_LOG}")" >&2
  exit 1
fi
git -C "${INV_REPO}" checkout -- packages/swarm/ui/feed.css

# 14d. Modifying, deleting, or renaming clients/web/tests/invariants*.test.ts fails closed without
# BOTH IMPROMPTU_UI_INVARIANT_CHANGE=1 and non-empty IMPROMPTU_UI_INVARIANT_REASON;
# IMP_CHANGED_FILES cannot mask a real VCS edit.
printf '// weakened\n' >> "${INV_REPO}/clients/web/tests/invariants.test.ts"
assert_fail_contains \
  "unapproved invariant edit fails closed" \
  "IMPROMPTU_UI_INVARIANT_CHANGE=1" \
  run_inv_audit
assert_fail_contains \
  "IMP_CHANGED_FILES cannot mask unapproved invariant edit" \
  "IMPROMPTU_UI_INVARIANT_CHANGE=1" \
  run_inv_audit IMP_CHANGED_FILES="README.md"
assert_fail_contains \
  "invariant edit without reason fails closed" \
  "empty IMPROMPTU_UI_INVARIANT_REASON" \
  run_inv_audit IMPROMPTU_UI_INVARIANT_CHANGE=1 IMPROMPTU_UI_INVARIANT_REASON="   "
assert_pass \
  "invariant edit with explicit opt-in and reason passes" \
  run_inv_audit IMPROMPTU_UI_INVARIANT_CHANGE=1 IMPROMPTU_UI_INVARIANT_REASON="append new invariant"
git -C "${INV_REPO}" checkout -- clients/web/tests/invariants.test.ts

rm -f "${INV_REPO}/clients/web/tests/invariants_cdp.test.ts"
assert_fail_contains \
  "unapproved invariant deletion fails closed" \
  "clients/web/tests/invariants_cdp.test.ts" \
  run_inv_audit
git -C "${INV_REPO}" checkout -- clients/web/tests/invariants_cdp.test.ts

git -C "${INV_REPO}" mv clients/web/tests/invariants_cdp.test.ts clients/web/tests/renamed_cdp.test.ts
assert_fail_contains \
  "unapproved invariant rename fails closed" \
  "clients/web/tests/invariants_cdp.test.ts" \
  run_inv_audit

# 15. Diff-scoped --changed-only / --diff / --files mode and fail-closed fallbacks.
DIFF_REPO="${TMP_ROOT}/diff_audit_repo"
init_clean_git_repo "${DIFF_REPO}"
mkdir -p "${DIFF_REPO}/packages/alpha/src" "${DIFF_REPO}/packages/beta/src" "${DIFF_REPO}/specs" "${DIFF_REPO}/tools/verify" "${DIFF_REPO}/clients/web/dist" "${DIFF_REPO}/clients/web/tests"
printf 'pub fn clean() {}\n' > "${DIFF_REPO}/packages/alpha/src/lib.rs"
printf '// legacy leak: %s%s/secret\n' "goo" "gle3" > "${DIFF_REPO}/packages/beta/src/leak.rs"
printf '# Untouched\n- See %s/999999999\n' "cl" > "${DIFF_REPO}/specs/old.md"
printf '# Clean spec\n' > "${DIFF_REPO}/specs/new.md"
printf '[workspace]\n' > "${DIFF_REPO}/Cargo.toml"
printf '# verifier\n' > "${DIFF_REPO}/tools/verify/README.md"
printf '// Code generated by tsc from clients/web/app.ts. DO NOT EDIT.\n' > "${DIFF_REPO}/clients/web/dist/app.js"
printf '// inv\n' > "${DIFF_REPO}/clients/web/tests/invariants.test.ts"
DIFF_DOC_LOG="${TMP_ROOT}/diff_doctor.log"
cat > "${DIFF_REPO}/tools/verify/doctor.sh" <<'EOF'
#!/usr/bin/env bash
echo "doctor-ran $*" >> "${DIFF_DOC_LOG:?}"
exit 0
EOF
chmod +x "${DIFF_REPO}/tools/verify/doctor.sh"
DIFF_DENY="${TMP_ROOT}/diff_denylist.txt"
printf 'zxq-forbidden-token\n' > "${DIFF_DENY}"
git -C "${DIFF_REPO}" add -A
git -C "${DIFF_REPO}" commit -q -m "seed"

# Clean checkout -> 0 changed files passes; full --fast still catches committed leak.
assert_pass \
  "pre_push_audit.sh --changed-only passes on clean git repo (0 changed files)" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --changed-only
assert_fail_contains \
  "pre_push_audit.sh --fast still catches untouched committed leak" \
  "packages/beta/src/leak.rs:1" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --fast

# Touch clean file -> --changed-only, --diff, and --files skip untouched beta/leak.rs & specs/old.md.
printf 'pub fn clean2() {}\n' >> "${DIFF_REPO}/packages/alpha/src/lib.rs"
assert_pass \
  "pre_push_audit.sh --changed-only skips untouched leaks via git auto-detect" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --changed-only
assert_pass \
  "pre_push_audit.sh --diff alias skips untouched leaks" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --diff
assert_pass \
  "pre_push_audit.sh --files audits only specified clean file" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --files "packages/alpha/src/lib.rs"

# Touched denylist, spec CL leak, and missing dist/ header are all caught.
printf '// hit zxq-forbidden-token\n' >> "${DIFF_REPO}/packages/alpha/src/lib.rs"
assert_fail_contains \
  "pre_push_audit.sh --changed-only catches denylist leak on touched file" \
  "packages/alpha/src/lib.rs" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --denylist "${DIFF_DENY}" --changed-only
git -C "${DIFF_REPO}" checkout -- packages/alpha/src/lib.rs

printf -- '- See %s/888888888\n' "cl" >> "${DIFF_REPO}/specs/new.md"
assert_fail_contains \
  "pre_push_audit.sh --changed-only catches CL leak in touched spec" \
  "specs/new.md:2" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --changed-only
git -C "${DIFF_REPO}" checkout -- specs/new.md

printf 'console.log(1);\n' > "${DIFF_REPO}/clients/web/dist/app.js"
assert_fail_contains \
  "pre_push_audit.sh --changed-only catches missing tsc header on touched dist JS" \
  "lacks tsc generated header" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --changed-only
git -C "${DIFF_REPO}" checkout -- clients/web/dist/app.js

# UI diff skips nested doctor.sh in --changed-only, but invariant write-protection stays fail-closed.
: > "${DIFF_DOC_LOG}"
printf '// ok\n' >> "${DIFF_REPO}/clients/web/dist/app.js"
assert_pass \
  "pre_push_audit.sh --changed-only skips nested UI doctor on clean UI diff" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" DIFF_DOC_LOG="${DIFF_DOC_LOG}" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --changed-only
if [[ -s "${DIFF_DOC_LOG}" ]]; then
  echo "  ✗ FAIL: expected nested doctor.sh skipped in --changed-only, got: $(cat "${DIFF_DOC_LOG}")" >&2
  exit 1
fi
git -C "${DIFF_REPO}" checkout -- clients/web/dist/app.js

printf '// edit\n' >> "${DIFF_REPO}/clients/web/tests/invariants.test.ts"
assert_fail_contains \
  "pre_push_audit.sh --changed-only keeps UI invariant write-protection fail-closed" \
  "IMPROMPTU_UI_INVARIANT_CHANGE=1" \
  env -u IMP_CHANGED_FILES -u IMPROMPTU_UI_INVARIANT_CHANGE -u IMPROMPTU_UI_INVARIANT_REASON \
    HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --changed-only
assert_fail_contains \
  "pre_push_audit.sh --files cannot mask unapproved UI invariant VCS edit" \
  "IMPROMPTU_UI_INVARIANT_CHANGE=1" \
  env -u IMP_CHANGED_FILES -u IMPROMPTU_UI_INVARIANT_CHANGE -u IMPROMPTU_UI_INVARIANT_REASON \
    HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${DIFF_REPO}" --files "packages/alpha/src/lib.rs"
git -C "${DIFF_REPO}" checkout -- clients/web/tests/invariants.test.ts

# Fail-closed fallback to full --fast scan on tools/verify/, Cargo.toml, BUILD, denylist, empty --files, and no-VCS.
for fb_path in "tools/verify/README.md" "Cargo.toml" "BUILD" "sub/oss_denylist.txt" ""; do
  assert_fail_contains \
    "pre_push_audit.sh --changed-only falls back to full scan on '${fb_path}'" \
    "packages/beta/src/leak.rs:1" \
    env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
      "${AUDIT_SH}" --root "${DIFF_REPO}" --files "${fb_path}"
done

NOVCS_REPO="${TMP_ROOT}/diff_novcs_repo"
mkdir -p "${NOVCS_REPO}"
printf '// leak %s%s/x\n' "goo" "gle3" > "${NOVCS_REPO}/leak.rs"
assert_fail_contains \
  "pre_push_audit.sh --changed-only falls back to full scan without VCS" \
  "leak.rs:1" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${NOVCS_REPO}" --changed-only

# Monorepo workspace manifest auto-detection (ignores ANNOTATION/DIRECTORY/__pycache__/*.pyc).
MONO_WS="${TMP_ROOT}/diff_mono_ws"
MONO_VCS=".c""itc"
MONO_INT="goo""gle"
MONO_DEPOT="//de""pot"
MONO_REPO="${MONO_WS}/tree/repo"
mkdir -p "${MONO_WS}/${MONO_VCS}" "${MONO_REPO}/${MONO_INT}/verifiers"
printf '# build\n' > "${MONO_REPO}/BUILD"
printf '# build\n' > "${MONO_REPO}/${MONO_INT}/BUILD"
printf 'zxq-mono-secret\n' > "${MONO_REPO}/${MONO_INT}/verifiers/oss_denylist.txt"
printf 'pub fn ok() {}\n' > "${MONO_REPO}/clean.rs"
printf '// zxq-mono-secret\n' > "${MONO_REPO}/untouched_leak.rs"
printf 'ANNOTATION\tfoo\nDIRECTORY\t%s/tree/repo/tools/verify/__pycache__\nFILE\t%s/tree/repo/tools/verify/__pycache__/x.pyc\nFILE\t%s/tree/repo/clean.rs\n' \
  "${MONO_DEPOT}" "${MONO_DEPOT}" "${MONO_DEPOT}" > "${MONO_WS}/${MONO_VCS}/manifest"
assert_pass \
  "pre_push_audit.sh --changed-only reads monorepo manifest and ignores pyc/annotations" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${MONO_REPO}" --changed-only
printf 'FILE\t%s/tree/repo/untouched_leak.rs\n' "${MONO_DEPOT}" >> "${MONO_WS}/${MONO_VCS}/manifest"
assert_fail_contains \
  "pre_push_audit.sh --changed-only catches leak listed in monorepo manifest" \
  "untouched_leak.rs:1" \
  env -u IMP_CHANGED_FILES HOME="${TMP_ROOT}/empty_home" \
    "${AUDIT_SH}" --root "${MONO_REPO}" --changed-only

echo "=== [test_pre_push_audit] ALL ${PASS_COUNT} ASSERTIONS PASSED ==="
