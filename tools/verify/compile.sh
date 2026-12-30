#!/usr/bin/env bash
# Stage 1: Clippy lint (workspace, --full dual-toolchain, or --changed-only/-p scoped) + TypeScript check
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
# shellcheck source=_cargo_env.sh
source "${SCRIPT_DIR}/_cargo_env.sh"

MODE="default" # default | changed | full | targeted
EXPLICIT_FILES=()
EXPLICIT_PKGS=()
POSITIONAL_TARGETS=()

usage() {
  cat <<'EOF'
Usage: tools/verify/compile.sh [OPTIONS] [TARGET...]

Stage 1 compile/lint verification:
  (default)             Run `cargo clippy --workspace --all-targets -- -D warnings`
                        and `./clients/web/scripts/build_frontend.sh --check` (when tsc is present).
  --changed-only, --diff
                        Scope `cargo clippy` to affected `-p <crate>` packages on the primary
                        toolchain (conservatively falling back to `--workspace` when root
                        `Cargo.toml`/`Cargo.lock`, `core/`, `packages/store/`, or `tools/verify/`
                        change, or when diff metadata is unavailable).
  --files <LIST>        Explicit comma/semicolon/newline-separated paths (repeatable;
                        implies `--changed-only`).
  -p, --package <PKG>   Explicit Cargo package name to lint with `--all-targets` (repeatable).
  --full                Run full-workspace clippy across configured toolchains
                        (`IMP_CLIPPY_TOOLCHAINS`, default `1.93.0 1.101.0` when installed).
  -h, --help            Show this help message.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --changed-only|--diff)
      [[ "${MODE}" == "full" ]] || MODE="changed"
      shift
      ;;
    --files)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --files requires a path or list argument" >&2
        exit 2
      fi
      EXPLICIT_FILES+=("$2")
      [[ "${MODE}" == "full" ]] || MODE="changed"
      shift 2
      ;;
    --full)
      MODE="full"
      shift
      ;;
    -p|--package)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ $1 requires a package name" >&2
        exit 2
      fi
      EXPLICIT_PKGS+=("$2")
      [[ "${MODE}" == "default" ]] && MODE="targeted"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    -*)
      echo "  ✗ Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
    *)
      POSITIONAL_TARGETS+=("$1")
      [[ "${MODE}" == "default" ]] && MODE="targeted"
      shift
      ;;
  esac
done

if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
  echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
  exit 1
fi

CALLER_CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-}"

select_primary_toolchain() {
  if [[ -n "${RUSTUP_TOOLCHAIN:-}" ]]; then
    return 0
  fi
  if command -v rustup >/dev/null 2>&1; then
    local toolchains=""
    toolchains="$(rustup toolchain list 2>/dev/null || true)"
    if printf '%s\n' "${toolchains}" | grep -qE '^1\.101\.0(-|$)'; then
      export RUSTUP_TOOLCHAIN="1.101.0"
    fi
  fi
}

collect_changed_files() {
  if [[ "${#EXPLICIT_FILES[@]}" -gt 0 ]]; then
    local entry
    for entry in "${EXPLICIT_FILES[@]}"; do
      printf '%s\n' "${entry}" | tr ',;' '\n\n'
    done | sed -e 's|^[[:space:]]*||' -e 's|[[:space:]]*$||' -e 's|^\./||' -e '/^$/d' | LC_ALL=C sort -u
    return 0
  fi
  if [[ -n "${IMP_CHANGED_FILES:-}" ]]; then
    printf '%s\n' "${IMP_CHANGED_FILES}" | tr ',;' '\n\n' | sed -e 's|^[[:space:]]*||' -e 's|[[:space:]]*$||' -e 's|^\./||' -e '/^$/d' | LC_ALL=C sort -u
    return 0
  fi
  local probe="${ROOT}"
  while true; do
    if [[ -e "${probe}/.jj" ]] && command -v jj >/dev/null 2>&1; then
      local jj_out=""
      if ! jj_out="$(cd "${ROOT}" && jj --no-pager diff --name-only --from 'heads(::@ & immutable())' --to @ . 2>/dev/null)"; then
        return 1
      fi
      printf '%s\n' "${jj_out}" | sed -e 's|^\./||' -e '/^[[:space:]]*$/d' | LC_ALL=C sort -u
      return 0
    fi
    if [[ -e "${probe}/.git" ]] && command -v git >/dev/null 2>&1; then
      if ! git -C "${ROOT}" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
        return 1
      fi
      local git_diff="" git_cached="" git_untracked=""
      if ! git_diff="$(git -C "${ROOT}" diff --no-renames --name-only HEAD 2>/dev/null)" \
        || ! git_cached="$(git -C "${ROOT}" diff --no-renames --cached --name-only 2>/dev/null)" \
        || ! git_untracked="$(git -C "${ROOT}" ls-files --others --exclude-standard 2>/dev/null)"; then
        return 1
      fi
      {
        printf '%s\n' "${git_diff}"
        printf '%s\n' "${git_cached}"
        printf '%s\n' "${git_untracked}"
      } | sed -e 's|^\./||' -e '/^[[:space:]]*$/d' | LC_ALL=C sort -u
      return 0
    fi
    [[ "${probe}" == "/" ]] && break
    probe="$(dirname "${probe}")"
  done
  return 1
}

classify_changed_paths() {
  local changed_list="$1"
  "${PYTHON3_BIN:-python3}" - "${ROOT}" "${changed_list}" <<'PY'
import pathlib, re, sys

try:
    import tomllib
except ImportError:
    tomllib = None

root = pathlib.Path(sys.argv[1]).resolve()
files = [l.strip().removeprefix("./") for l in sys.argv[2].splitlines() if l.strip()]

def read_pkg_name(toml_path: pathlib.Path) -> str:
    text = toml_path.read_text(encoding="utf-8", errors="ignore")
    if tomllib is not None:
        try:
            data = tomllib.loads(text)
            pkg = data.get("package", {})
            if isinstance(pkg, dict) and pkg.get("name"):
                return str(pkg["name"])
        except Exception:
            pass
    m = re.search(r'(?ms)^\[package\]\s.*?^name\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""

workspace_fallback = False
fallback_reason = ""
need_frontend = False
need_mobile_rust = False
need_push_relay = False
pkgs = []
seen = set()

for rel in files:
    if rel.startswith("/") or rel == ".." or rel.startswith("../") or "/../" in rel or rel.endswith("/.."):
        workspace_fallback = True
        fallback_reason = f"path outside root ({rel})"
        break
    if (
        rel in (
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            "rust-toolchain",
            "rust-toolchain.toml",
            "clippy.toml",
            ".clippy.toml",
        )
        or rel == ".cargo" or rel.startswith(".cargo/")
        or rel == "core" or rel.startswith("core/")
        or rel == "packages/store" or rel.startswith("packages/store/")
        or rel == "tools/verify" or rel.startswith("tools/verify/")
    ):
        workspace_fallback = True
        fallback_reason = f"shared root/boundary change ({rel})"
        break
    if (
        rel.startswith(("clients/web/", "clients/mobile/"))
        or "/ui/" in rel
        or rel.endswith((".ts", ".tsx", ".mts", ".cts"))
        or rel in ("tsconfig.json", "tsconfig.base.json", "package.json")
    ):
        need_frontend = True
    if rel.startswith("clients/mobile/rust/"):
        need_mobile_rust = True
        continue
    if rel.startswith("clients/mobile/push-relay/"):
        need_push_relay = True
        continue

    is_rust_trigger = (
        rel.endswith(".rs")
        or rel.endswith("/Cargo.toml")
        or rel.endswith("/build.rs")
        or rel.endswith("/plugin.toml")
        or rel.endswith("/BUILD")
    )
    if not is_rust_trigger:
        continue

    p = root / rel
    cur = p if p.is_dir() else p.parent
    found_pkg = ""
    while True:
        toml_path = cur / "Cargo.toml"
        if toml_path.is_file():
            if cur == root:
                break
            name = read_pkg_name(toml_path)
            if name:
                found_pkg = name
                break
        if cur == root or cur.parent == cur:
            break
        cur = cur.parent

    if not found_pkg:
        workspace_fallback = True
        fallback_reason = f"unmapped rust path ({rel})"
        break
    if found_pkg not in seen:
        seen.add(found_pkg)
        pkgs.append(found_pkg)

print(
    f"{1 if workspace_fallback else 0}|"
    f"{1 if need_frontend else 0}|"
    f"{1 if need_mobile_rust else 0}|"
    f"{1 if need_push_relay else 0}|"
    f"{fallback_reason}|"
    f"{' '.join(pkgs)}"
)
PY
}

resolve_target_pkgs() {
  "${PYTHON3_BIN:-python3}" - "${ROOT}" "$@" <<'PY'
import pathlib, re, sys

try:
    import tomllib
except ImportError:
    tomllib = None

root = pathlib.Path(sys.argv[1]).resolve()

def read_pkg_name(toml_path: pathlib.Path) -> str:
    text = toml_path.read_text(encoding="utf-8", errors="ignore")
    if tomllib is not None:
        try:
            data = tomllib.loads(text)
            pkg = data.get("package", {})
            if isinstance(pkg, dict) and pkg.get("name"):
                return str(pkg["name"])
        except Exception:
            pass
    m = re.search(r'(?ms)^\[package\]\s.*?^name\s*=\s*"([^"]+)"', text)
    return m.group(1) if m else ""

pkgs = []
seen = set()
for raw in sys.argv[2:]:
    cand = root / raw.removeprefix("./")
    resolved = ""
    if cand.exists():
        cur = cand if cand.is_dir() else cand.parent
        while True:
            toml_path = cur / "Cargo.toml"
            if toml_path.is_file() and cur != root:
                resolved = read_pkg_name(toml_path)
                break
            if cur == root or cur.parent == cur:
                break
            cur = cur.parent
    if not resolved:
        resolved = raw
    if resolved and resolved not in seen:
        seen.add(resolved)
        pkgs.append(resolved)
print(" ".join(pkgs))
PY
}

run_clippy_pkgs() {
  local offline_args=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    offline_args=(--offline)
  fi
  local pkg
  local pkg_args=()
  local feat_pkgs=()
  for pkg in "$@"; do
    case "${pkg}" in
      impromptu_store|impromptu_swarm|impromptu_ui)
        feat_pkgs+=("${pkg}")
        ;;
      *)
        pkg_args+=(-p "${pkg}")
        ;;
    esac
  done
  if [[ "${#pkg_args[@]}" -gt 0 ]]; then
    (
      cd "${ROOT}"
      cargo clippy "${offline_args[@]}" "${pkg_args[@]}" --all-targets -- -D warnings
    )
    echo "  ✓ cargo clippy ${pkg_args[*]} --all-targets -- -D warnings passed"
  fi
  for pkg in "${feat_pkgs[@]+"${feat_pkgs[@]}"}"; do
    local feat=""
    case "${pkg}" in
      impromptu_store) feat="sqlite" ;;
      impromptu_swarm) feat="store" ;;
      impromptu_ui) feat="bin-assets" ;;
    esac
    (
      cd "${ROOT}"
      cargo clippy "${offline_args[@]}" -p "${pkg}" --features "${feat}" --all-targets -- -D warnings
    )
    echo "  ✓ cargo clippy -p ${pkg} --features ${feat} --all-targets -- -D warnings passed"
  done
}

run_clippy_workspace() {
  local offline_args=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    offline_args=(--offline)
  fi
  (
    cd "${ROOT}"
    cargo clippy "${offline_args[@]}" --workspace --all-targets -- -D warnings
  )
  echo "  ✓ cargo clippy --workspace --all-targets -- -D warnings passed (${RUSTUP_TOOLCHAIN:-default})"
}

run_clippy_subworkspaces() {
  local offline_args=()
  if [[ "${CARGO_OFFLINE:-0}" == "1" ]]; then
    offline_args=(--offline)
  fi
  local check_mobile="${1:-0}"
  local check_relay="${2:-0}"
  if [[ "${check_mobile}" == "1" && -f "${ROOT}/clients/mobile/rust/Cargo.toml" ]]; then
    local mob_td="${CARGO_TARGET_DIR:-${ROOT}/target}/mobile-rust"
    (cd "${ROOT}" && cargo clippy "${offline_args[@]}" --manifest-path clients/mobile/rust/Cargo.toml --target-dir "${mob_td}" --all-targets -- -D warnings)
    echo "  ✓ cargo clippy clients/mobile/rust passed"
  fi
  if [[ "${check_relay}" == "1" && -f "${ROOT}/clients/mobile/push-relay/Cargo.toml" ]]; then
    local relay_td="${CARGO_TARGET_DIR:-${ROOT}/target}/push-relay"
    (cd "${ROOT}" && cargo clippy "${offline_args[@]}" --manifest-path clients/mobile/push-relay/Cargo.toml --target-dir "${relay_td}" --all-targets -- -D warnings)
    echo "  ✓ cargo clippy clients/mobile/push-relay passed"
  fi
}

run_frontend_check() {
  local build_fe="${ROOT}/clients/web/scripts/build_frontend.sh"
  if [[ -x "${build_fe}" && -f "${ROOT}/tsconfig.json" ]]; then
    local has_tsc=0
    if [[ -n "${TSC_BIN:-}" ]] || command -v tsc >/dev/null 2>&1; then
      has_tsc=1
    elif command -v npx >/dev/null 2>&1 && npx --no-install tsc --version >/dev/null 2>&1; then
      has_tsc=1
    fi

    if [[ "${has_tsc}" == "1" ]]; then
      "${build_fe}" --check --root "${ROOT}"
    elif [[ "${REQUIRE_TSC:-0}" == "1" ]]; then
      echo "  ✗ TypeScript compiler (tsc) not found and REQUIRE_TSC=1" >&2
      exit 1
    else
      echo "  ⚠ tsc not found in PATH; skipping ./clients/web/scripts/build_frontend.sh --check (set TSC_BIN or REQUIRE_TSC=1 to enforce)"
    fi
  fi
}

if [[ "${MODE}" == "full" ]]; then
  echo "=== [Stage 1: Compile (--full)] Running dual-toolchain workspace clippy & frontend TS check ==="
  RAW_TOOLCHAINS="${IMP_CLIPPY_TOOLCHAINS:-1.93.0 1.101.0}"
  INSTALLED_TCS=""
  if command -v rustup >/dev/null 2>&1; then
    INSTALLED_TCS="$(rustup toolchain list 2>/dev/null || true)"
  fi
  RAN_TCS=0
  for tc in ${RAW_TOOLCHAINS}; do
    if [[ -z "${INSTALLED_TCS}" ]] || ! printf '%s\n' "${INSTALLED_TCS}" | grep -qE "^${tc//./\\.}(-| |$)"; then
      if [[ "${REQUIRE_DUAL_CLIPPY:-0}" == "1" ]]; then
        echo "  ✗ Required toolchain '${tc}' not installed and REQUIRE_DUAL_CLIPPY=1" >&2
        exit 1
      fi
      echo "  ⚠ Toolchain '${tc}' not installed; skipping"
      continue
    fi
    (
      export RUSTUP_TOOLCHAIN="${tc}"
      if [[ -n "${CALLER_CARGO_TARGET_DIR}" ]]; then
        export CARGO_TARGET_DIR="${CALLER_CARGO_TARGET_DIR}-${tc}"
      else
        unset CARGO_TARGET_DIR
      fi
      scope_cargo_target_dir "${ROOT}"
      echo "  [compile] Toolchain ${tc} (CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-default}, RUSTC_WRAPPER=${RUSTC_WRAPPER:-none})"
      run_clippy_workspace
    )
    RAN_TCS=$((RAN_TCS + 1))
  done
  if [[ "${RAN_TCS}" -eq 0 ]]; then
    if [[ "${REQUIRE_DUAL_CLIPPY:-0}" == "1" ]]; then
      echo "  ✗ No requested clippy toolchains installed" >&2
      exit 1
    fi
    select_primary_toolchain
    scope_cargo_target_dir "${ROOT}"
    run_clippy_workspace
  fi
  scope_cargo_target_dir "${ROOT}"
  run_clippy_subworkspaces 1 1
  run_frontend_check
elif [[ "${MODE}" == "targeted" ]]; then
  select_primary_toolchain
  scope_cargo_target_dir "${ROOT}"
  TARGET_PKGS=("${EXPLICIT_PKGS[@]+"${EXPLICIT_PKGS[@]}"}")
  if [[ "${#POSITIONAL_TARGETS[@]}" -gt 0 ]]; then
    RESOLVED_STR="$(resolve_target_pkgs "${POSITIONAL_TARGETS[@]}")"
    read -r -a RESOLVED_ARR <<< "${RESOLVED_STR}"
    TARGET_PKGS+=("${RESOLVED_ARR[@]+"${RESOLVED_ARR[@]}"}")
  fi
  echo "=== [Stage 1: Compile (targeted)] Running scoped cargo clippy (RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-default}, RUSTC_WRAPPER=${RUSTC_WRAPPER:-none}) ==="
  if [[ "${#TARGET_PKGS[@]}" -gt 0 ]]; then
    run_clippy_pkgs "${TARGET_PKGS[@]}"
  else
    run_clippy_workspace
  fi
  run_frontend_check
elif [[ "${MODE}" == "changed" ]]; then
  select_primary_toolchain
  scope_cargo_target_dir "${ROOT}"
  CHANGED_OK=1
  CHANGED_LIST="$(collect_changed_files)" || CHANGED_OK=0
  if [[ "${CHANGED_OK}" -eq 0 ]]; then
    echo "=== [Stage 1: Compile (--changed-only)] No diff metadata; falling back to --workspace ==="
    run_clippy_workspace
    run_frontend_check
  elif [[ -z "${CHANGED_LIST}" ]]; then
    echo "=== [Stage 1: Compile (--changed-only)] 0 changed files; skipping cargo clippy ==="
  else
    CLASSIFICATION="$(classify_changed_paths "${CHANGED_LIST}")"
    IFS='|' read -r WS_FALLBACK NEED_FE NEED_MOBILE NEED_RELAY FALLBACK_REASON PKG_STR <<< "${CLASSIFICATION}"
    if [[ "${WS_FALLBACK}" == "1" ]]; then
      echo "=== [Stage 1: Compile (--changed-only)] Conservative --workspace fallback (${FALLBACK_REASON}) ==="
      run_clippy_workspace
      run_clippy_subworkspaces 1 1
      run_frontend_check
    else
      if [[ -n "${PKG_STR}" ]]; then
        read -r -a SCOPED_PKGS <<< "${PKG_STR}"
        echo "=== [Stage 1: Compile (--changed-only)] Scoped clippy -p ${SCOPED_PKGS[*]} (RUSTUP_TOOLCHAIN=${RUSTUP_TOOLCHAIN:-default}, RUSTC_WRAPPER=${RUSTC_WRAPPER:-none}) ==="
        run_clippy_pkgs "${SCOPED_PKGS[@]}"
      else
        echo "=== [Stage 1: Compile (--changed-only)] No workspace Rust crate changes; skipping workspace clippy ==="
      fi
      run_clippy_subworkspaces "${NEED_MOBILE}" "${NEED_RELAY}"
      if [[ "${NEED_FE}" == "1" ]]; then
        run_frontend_check
      fi
    fi
  fi
else
  scope_cargo_target_dir "${ROOT}"
  echo "=== [Stage 1: Compile] Running cargo clippy & frontend TS check ==="
  run_clippy_workspace
  run_frontend_check
fi

echo "  ✓ Stage 1 compile checks passed"
