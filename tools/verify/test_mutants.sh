#!/usr/bin/env bash
# Hermetic unit tests for tools/verify/mutants.sh git and jj diff-scoped change detection.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MUTANTS_SH="${SCRIPT_DIR}/mutants.sh"
CARGO_ENV_SH="${SCRIPT_DIR}/_cargo_env.sh"

if [[ ! -x "${MUTANTS_SH}" ]]; then
  echo "  ✗ mutants.sh is missing or not executable: ${MUTANTS_SH}" >&2
  exit 1
fi

TMP_BASE="${SWARM_TMP_ROOT:-${TEST_TMPDIR:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
TMP_ROOT="$(mktemp -d "${TMP_BASE}/mutants_test.XXXXXX")"
trap 'rm -rf "${TMP_ROOT}"' EXIT

PASS=0
FAIL=0

pass() {
  echo "  ✓ $1"
  PASS=$((PASS + 1))
}

fail() {
  echo "  ✗ $1" >&2
  FAIL=$((FAIL + 1))
}

# Build a minimal fixture workspace with stubbed doctor.sh, test.sh, and cargo.
setup_case() {
  local name="$1"
  local rel_repo="${2:-repo}"
  local base="${TMP_ROOT}/${name}"
  local repo="${base}/${rel_repo}"
  local bin="${base}/bin"
  mkdir -p "${repo}/tools/verify" "${bin}"

  cp "${MUTANTS_SH}" "${repo}/tools/verify/mutants.sh"
  chmod +x "${repo}/tools/verify/mutants.sh"
  cp "${CARGO_ENV_SH}" "${repo}/tools/verify/_cargo_env.sh"
  cat > "${repo}/Cargo.toml" <<'EOF'
[workspace]
members = []
EOF
  cat > "${repo}/tools/verify/doctor.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
  cat > "${repo}/tools/verify/test.sh" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF
  chmod +x "${repo}/tools/verify/doctor.sh" "${repo}/tools/verify/test.sh"

  cat > "${bin}/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "${1:-}" == "mutants" && "${2:-}" == "--version" ]]; then
  echo "cargo-mutants 25.0.0"
  exit 0
fi
if [[ "${1:-}" == "build" ]]; then
  printf '%s\n' "$*" >> "${TEST_LOG_DIR}/build.log"
  printf '%s\n' "${CARGO_TARGET_DIR:-}" > "${TEST_LOG_DIR}/build_target"
  if [[ "${TEST_FAIL_BUILD:-0}" == "1" ]]; then exit 101; fi
  mkdir -p "${CARGO_TARGET_DIR}/debug"
  : > "${CARGO_TARGET_DIR}/debug/impromptu-fs"
  exit 0
fi
printf '%s\n' "$*" >> "${TEST_LOG_DIR}/cargo.log"
printf '%s\n' "${CARGO_TARGET_DIR:-}" > "${TEST_LOG_DIR}/mutants_target"
if [[ -f "${CARGO_TARGET_DIR:-}/debug/impromptu-fs" ]]; then
  : > "${TEST_LOG_DIR}/saw_prebuilt_bin"
fi
prev=""
for arg in "$@"; do
  if [[ "${prev}" == "--in-diff" ]]; then
    printf '%s\n' "${arg}" > "${TEST_LOG_DIR}/diff_path"
    cp "${arg}" "${TEST_LOG_DIR}/captured.diff"
  fi
  prev="${arg}"
done
exit 0
EOF
  chmod +x "${bin}/cargo"
}

run_case() {
  local name="$1"
  local rel_repo="$2"
  shift 2
  local base="${TMP_ROOT}/${name}"
  local repo="${base}/${rel_repo}"
  local log_dir="${base}/logs"
  mkdir -p "${log_dir}"
  # Isolate PATH to fixture stubs + core POSIX utilities so host git/jj cannot leak in.
  local sys_path="/usr/bin:/bin"
  local clean_bin="${base}/sysbin"
  mkdir -p "${clean_bin}"
  local tool
  for tool in bash sh awk cat cp dirname grep mkdir mktemp printf pwd rm sed tr; do
    local found=""
    found="$(PATH="${sys_path}:${PATH}" command -v "${tool}" 2>/dev/null || true)"
    if [[ -n "${found}" && ! -e "${clean_bin}/${tool}" ]]; then
      ln -s "${found}" "${clean_bin}/${tool}"
    fi
  done
  local rc=0
  env -i \
    PATH="${base}/bin:${clean_bin}" \
    HOME="${base}/home" \
    TMPDIR="${base}/tmp" \
    TEST_LOG_DIR="${log_dir}" \
    CARGO_TARGET_DIR="${base}/target" \
    RUN_CARGO_MUTANTS=1 \
    TEST_FAIL_BUILD="${TEST_FAIL_BUILD:-0}" \
    bash "${repo}/tools/verify/mutants.sh" "$@" >"${log_dir}/stdout" 2>"${log_dir}/stderr" || rc=$?
  return "${rc}"
}

assert_eq() {
  local label="$1"
  local got="$2"
  local want="$3"
  if [[ "${got}" == "${want}" ]]; then
    pass "${label}"
  else
    fail "${label}: got [${got}], want [${want}]"
  fi
}

# 1. git workspace with dirty Rust diff -> --in-diff, temp diff removed, jj untouched.
setup_case "git_dirty" "repo"
mkdir -p "${TMP_ROOT}/git_dirty/repo/.git"
cat > "${TMP_ROOT}/git_dirty/bin/git" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${TEST_LOG_DIR}/git.log"
if [[ "$*" == *"rev-parse --verify HEAD"* ]]; then
  echo "deadbeef"
  exit 0
fi
if [[ "$*" == *"diff --relative HEAD -- *.rs"* ]]; then
  cat <<'DIFF'
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn f() -> u8 { 1 }
+pub fn f() -> u8 { 2 }
DIFF
  exit 0
fi
exit 99
EOF
cat > "${TMP_ROOT}/git_dirty/bin/jj" <<'EOF'
#!/usr/bin/env bash
echo "unexpected jj call" >> "${TEST_LOG_DIR}/jj.log"
exit 98
EOF
chmod +x "${TMP_ROOT}/git_dirty/bin/git" "${TMP_ROOT}/git_dirty/bin/jj"
if run_case "git_dirty" "repo"; then
  cargo_line="$(cat "${TMP_ROOT}/git_dirty/logs/cargo.log")"
  diff_path="$(cat "${TMP_ROOT}/git_dirty/logs/diff_path")"
  if [[ "${cargo_line}" == "mutants --in-diff ${diff_path}" ]] \
    && [[ ! -e "${diff_path}" ]] \
    && [[ ! -e "${TMP_ROOT}/git_dirty/logs/jj.log" ]] \
    && grep -q '+pub fn f() -> u8 { 2 }' "${TMP_ROOT}/git_dirty/logs/captured.diff"; then
    pass "git dirty runs --in-diff, cleans temp file, skips jj"
  else
    fail "git dirty unexpected result: cargo=[${cargo_line}]"
  fi
else
  fail "git dirty exited non-zero: $(cat "${TMP_ROOT}/git_dirty/logs/stderr")"
fi

# 2. git workspace clean -> --list.
setup_case "git_clean" "repo"
mkdir -p "${TMP_ROOT}/git_clean/repo/.git"
cat > "${TMP_ROOT}/git_clean/bin/git" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" == *"rev-parse --verify HEAD"* ]]; then echo "deadbeef"; exit 0; fi
exit 0
EOF
chmod +x "${TMP_ROOT}/git_clean/bin/git"
if run_case "git_clean" "repo"; then
  assert_eq "git clean runs --list" "$(cat "${TMP_ROOT}/git_clean/logs/cargo.log")" "mutants --list"
else
  fail "git clean exited non-zero: $(cat "${TMP_ROOT}/git_clean/logs/stderr")"
fi

# 3. standalone jj workspace (no .git) dirty -> --in-diff, git never invoked.
setup_case "jj_dirty" "repo"
mkdir -p "${TMP_ROOT}/jj_dirty/repo/.jj"
cat > "${TMP_ROOT}/jj_dirty/bin/git" <<'EOF'
#!/usr/bin/env bash
echo "unexpected git call" >> "${TEST_LOG_DIR}/git.log"
exit 98
EOF
cat > "${TMP_ROOT}/jj_dirty/bin/jj" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${TEST_LOG_DIR}/jj.log"
if [[ "$*" == *" root" ]]; then
  pwd -P
  exit 0
fi
if [[ "$*" == *"diff --git --from heads(::@ & immutable()) --to @ -- glob:**/*.rs"* ]]; then
  cat <<'DIFF'
diff --git a/plugins/store/src/lib.rs b/plugins/store/src/lib.rs
--- a/plugins/store/src/lib.rs
+++ b/plugins/store/src/lib.rs
@@ -1 +1 @@
-pub fn a() -> bool { false }
+pub fn a() -> bool { true }
DIFF
  exit 0
fi
exit 99
EOF
chmod +x "${TMP_ROOT}/jj_dirty/bin/git" "${TMP_ROOT}/jj_dirty/bin/jj"
if run_case "jj_dirty" "repo"; then
  cargo_line="$(cat "${TMP_ROOT}/jj_dirty/logs/cargo.log")"
  diff_path="$(cat "${TMP_ROOT}/jj_dirty/logs/diff_path")"
  if [[ "${cargo_line}" == "mutants --in-diff ${diff_path}" ]] \
    && [[ ! -e "${diff_path}" ]] \
    && [[ ! -e "${TMP_ROOT}/jj_dirty/logs/git.log" ]] \
    && grep -q '^+++ b/plugins/store/src/lib.rs$' "${TMP_ROOT}/jj_dirty/logs/captured.diff"; then
    pass "jj dirty runs --in-diff, cleans temp file, skips git"
  else
    fail "jj dirty unexpected result: cargo=[${cargo_line}]"
  fi
else
  fail "jj dirty exited non-zero: $(cat "${TMP_ROOT}/jj_dirty/logs/stderr")"
fi

# 4. ancestor .jj workspace (subdirectory repo) strips prefix from headers only.
setup_case "jj_subdir" "ws/sub/pkg"
mkdir -p "${TMP_ROOT}/jj_subdir/ws/.jj"
JJ_WS_ROOT="$(cd "${TMP_ROOT}/jj_subdir/ws" && pwd -P)"
cat > "${TMP_ROOT}/jj_subdir/bin/jj" <<EOF
#!/usr/bin/env bash
set -euo pipefail
if [[ "\$*" == *" root" ]]; then
  printf '%s\n' "${JJ_WS_ROOT}"
  exit 0
fi
cat <<'DIFF'
diff --git a/sub/pkg/src/old.rs b/sub/pkg/src/new.rs
rename from sub/pkg/src/old.rs
rename to sub/pkg/src/new.rs
--- a/sub/pkg/src/old.rs
+++ b/sub/pkg/src/new.rs
@@ -1,2 +1,2 @@
-let x = 1;
+++ b/sub/pkg/keep_in_hunk.rs
diff --git a/sub/pkg/src/added.rs b/sub/pkg/src/added.rs
new file mode 100644
--- /dev/null
+++ b/sub/pkg/src/added.rs
@@ -0,0 +1 @@
+pub const V: u8 = 7;
DIFF
EOF
chmod +x "${TMP_ROOT}/jj_subdir/bin/jj"
if run_case "jj_subdir" "ws/sub/pkg"; then
  cap="${TMP_ROOT}/jj_subdir/logs/captured.diff"
  if grep -q '^diff --git a/src/old.rs b/src/new.rs$' "${cap}" \
    && grep -q '^rename from src/old.rs$' "${cap}" \
    && grep -q '^rename to src/new.rs$' "${cap}" \
    && grep -q '^--- a/src/old.rs$' "${cap}" \
    && grep -q '^+++ b/src/new.rs$' "${cap}" \
    && grep -q '^+++ b/sub/pkg/keep_in_hunk.rs$' "${cap}" \
    && grep -q '^--- /dev/null$' "${cap}" \
    && grep -q '^+++ b/src/added.rs$' "${cap}"; then
    pass "jj ancestor workspace strips subdir prefix from headers only"
  else
    fail "jj ancestor workspace header stripping mismatch: $(cat "${cap}")"
  fi
else
  fail "jj subdir exited non-zero: $(cat "${TMP_ROOT}/jj_subdir/logs/stderr")"
fi

# 5. jj workspace clean -> --list.
setup_case "jj_clean" "repo"
mkdir -p "${TMP_ROOT}/jj_clean/repo/.jj"
cat > "${TMP_ROOT}/jj_clean/bin/jj" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" == *" root" ]]; then pwd -P; exit 0; fi
exit 0
EOF
chmod +x "${TMP_ROOT}/jj_clean/bin/jj"
if run_case "jj_clean" "repo"; then
  assert_eq "jj clean runs --list" "$(cat "${TMP_ROOT}/jj_clean/logs/cargo.log")" "mutants --list"
else
  fail "jj clean exited non-zero: $(cat "${TMP_ROOT}/jj_clean/logs/stderr")"
fi

# 6. jj multi-head immutable revset failure falls back to default jj diff --git.
setup_case "jj_merge_fallback" "repo"
mkdir -p "${TMP_ROOT}/jj_merge_fallback/repo/.jj"
cat > "${TMP_ROOT}/jj_merge_fallback/bin/jj" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${TEST_LOG_DIR}/jj.log"
if [[ "$*" == *" root" ]]; then pwd -P; exit 0; fi
if [[ "$*" == *"--from"* ]]; then
  echo "Error: Revset resolved to more than one revision" >&2
  exit 1
fi
cat <<'DIFF'
diff --git a/src/m.rs b/src/m.rs
--- a/src/m.rs
+++ b/src/m.rs
@@ -1 +1 @@
-pub fn m() {}
+pub fn m() { let _ = 1; }
DIFF
EOF
chmod +x "${TMP_ROOT}/jj_merge_fallback/bin/jj"
if run_case "jj_merge_fallback" "repo" \
  && grep -q '+pub fn m()' "${TMP_ROOT}/jj_merge_fallback/logs/captured.diff"; then
  pass "jj falls back to default diff when immutable-heads revset fails"
else
  fail "jj merge fallback failed: $(cat "${TMP_ROOT}/jj_merge_fallback/logs/stderr")"
fi

# 7. jj diff total failure exits non-zero (fails closed, does not run --list).
setup_case "jj_fail_closed" "repo"
mkdir -p "${TMP_ROOT}/jj_fail_closed/repo/.jj"
cat > "${TMP_ROOT}/jj_fail_closed/bin/jj" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" == *" root" ]]; then pwd -P; exit 0; fi
echo "boom" >&2
exit 1
EOF
chmod +x "${TMP_ROOT}/jj_fail_closed/bin/jj"
if run_case "jj_fail_closed" "repo"; then
  fail "jj fail-closed unexpectedly succeeded"
elif [[ ! -e "${TMP_ROOT}/jj_fail_closed/logs/cargo.log" ]]; then
  pass "jj diff failure fails closed without invoking cargo mutants"
else
  fail "jj fail-closed invoked cargo: $(cat "${TMP_ROOT}/jj_fail_closed/logs/cargo.log")"
fi

# 8. colocated .git with unborn HEAD falls back to .jj.
setup_case "colocated_unborn" "repo"
mkdir -p "${TMP_ROOT}/colocated_unborn/repo/.git" "${TMP_ROOT}/colocated_unborn/repo/.jj"
cat > "${TMP_ROOT}/colocated_unborn/bin/git" <<'EOF'
#!/usr/bin/env bash
exit 128
EOF
cat > "${TMP_ROOT}/colocated_unborn/bin/jj" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ "$*" == *" root" ]]; then pwd -P; exit 0; fi
cat <<'DIFF'
diff --git a/src/c.rs b/src/c.rs
--- /dev/null
+++ b/src/c.rs
@@ -0,0 +1 @@
+pub fn c() -> i32 { 3 }
DIFF
EOF
chmod +x "${TMP_ROOT}/colocated_unborn/bin/git" "${TMP_ROOT}/colocated_unborn/bin/jj"
if run_case "colocated_unborn" "repo" \
  && grep -q '+pub fn c()' "${TMP_ROOT}/colocated_unborn/logs/captured.diff"; then
  pass "colocated unborn git HEAD falls back to jj"
else
  fail "colocated unborn fallback failed: $(cat "${TMP_ROOT}/colocated_unborn/logs/stderr")"
fi

# 9. explicit args bypass VCS diff detection; no VCS falls back to --workspace.
setup_case "explicit_args" "repo"
mkdir -p "${TMP_ROOT}/explicit_args/repo/.jj"
cat > "${TMP_ROOT}/explicit_args/bin/jj" <<'EOF'
#!/usr/bin/env bash
echo "unexpected jj call" >> "${TEST_LOG_DIR}/jj.log"
exit 98
EOF
chmod +x "${TMP_ROOT}/explicit_args/bin/jj"
if run_case "explicit_args" "repo" -p impromptu_store \
  && [[ ! -e "${TMP_ROOT}/explicit_args/logs/jj.log" ]]; then
  assert_eq "explicit args forwarded verbatim" "$(cat "${TMP_ROOT}/explicit_args/logs/cargo.log")" "mutants -p impromptu_store"
else
  fail "explicit args case failed: $(cat "${TMP_ROOT}/explicit_args/logs/stderr")"
fi

setup_case "no_vcs" "repo"
if run_case "no_vcs" "repo"; then
  assert_eq "no VCS falls back to --workspace" "$(cat "${TMP_ROOT}/no_vcs/logs/cargo.log")" "mutants --workspace"
else
  fail "no VCS case failed: $(cat "${TMP_ROOT}/no_vcs/logs/stderr")"
fi

# 10. mutation runs prebuild workspace binaries into a private target dir that
#     cargo-mutants reuses and that is removed afterwards (never the caller's).
setup_case "prebuild" "repo"
if run_case "prebuild" "repo" --all-features --profile mutants -p impromptu --timeout 120; then
  logs="${TMP_ROOT}/prebuild/logs"
  target="$(cat "${logs}/build_target")"
  assert_eq "prebuild builds every workspace bin with caller features/profile" \
    "$(cat "${logs}/build.log")" "build --workspace --bins --all-features --profile mutants"
  assert_eq "cargo mutants shares the prebuilt target dir" "$(cat "${logs}/mutants_target")" "${target}"
  if [[ -e "${logs}/saw_prebuilt_bin" && -n "${target}" && ! -e "${target}" \
    && "${target}" != "${TMP_ROOT}/prebuild/target" ]]; then
    pass "prebuilt bins visible to cargo mutants; private target dir removed"
  else
    fail "prebuilt target dir mishandled: [${target}]"
  fi
else
  fail "prebuild case failed: $(cat "${TMP_ROOT}/prebuild/logs/stderr")"
fi

# 11. --list skips the prebuild; failed prebuilds and parallel jobs fail closed.
setup_case "list_only" "repo"
if run_case "list_only" "repo" --list --all-features && [[ ! -e "${TMP_ROOT}/list_only/logs/build.log" ]]; then
  pass "--list skips the prebuild"
else
  fail "--list ran a prebuild or failed"
fi
setup_case "build_fail" "repo"
if TEST_FAIL_BUILD=1 run_case "build_fail" "repo" -p impromptu; then
  fail "failed prebuild unexpectedly succeeded"
elif [[ -s "${TMP_ROOT}/build_fail/logs/build.log" && ! -e "${TMP_ROOT}/build_fail/logs/cargo.log" ]]; then
  pass "failed prebuild fails closed before cargo mutants"
else
  fail "failed prebuild did not stop cargo mutants"
fi
jobs_case=0
for spec in "-j 4" "-j4" "--jobs 4" "--jobs=4"; do
  jobs_case=$((jobs_case + 1))
  name="jobs_${jobs_case}"
  setup_case "${name}" "repo"
  # shellcheck disable=SC2086
  if run_case "${name}" "repo" ${spec} -p impromptu; then
    fail "parallel jobs (${spec}) unexpectedly accepted"
  elif [[ ! -e "${TMP_ROOT}/${name}/logs/cargo.log" ]]; then
    pass "parallel jobs (${spec}) rejected before running"
  else
    fail "parallel jobs (${spec}) reached cargo mutants"
  fi
done

echo "=== [test_mutants] ${PASS} passed, ${FAIL} failed ==="
[[ "${FAIL}" -eq 0 ]]
