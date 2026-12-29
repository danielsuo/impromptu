# Shared Cargo target-dir pooling helper for Impromptu verifiers.
# Maps a shared global Cargo build.target-dir (outside the workspace root) to a
# bounded per-toolchain pool (`pool-<major.minor>-<slot>`, or
# `pool-<major.minor>` when IMP_CARGO_POOL_SLOTS=1) with CARGO_INCREMENTAL=0.
# Separating toolchains avoids layout/artifact churn (e.g. 1.93 vs 1.101), while
# a small slot pool (default 4) reuses warm third-party dependency builds across
# checkouts and relies on Cargo's built-in file lock within each slot.

_cargo_pool_toolchain_tag() {
  local raw_tc="${RUSTUP_TOOLCHAIN:-}"
  if [[ "${raw_tc}" =~ ^([0-9]+\.[0-9]+)(\.[0-9]+)?-(nightly|beta) ]]; then
    printf '%s-%s\n' "${BASH_REMATCH[1]}" "${BASH_REMATCH[3]}"
    return 0
  elif [[ "${raw_tc}" =~ ^([0-9]+\.[0-9]+)(\.|-|$) ]]; then
    printf '%s\n' "${BASH_REMATCH[1]}"
    return 0
  fi
  # Probe rustc (never cargo, so callers/tests wrapping cargo are not triggered).
  if command -v rustc >/dev/null 2>&1; then
    local ver=""
    ver="$(RUSTUP_AUTO_INSTALL=0 rustc --version 2>/dev/null || true)"
    if [[ "${ver}" =~ ^rustc[[:space:]]+([0-9]+\.[0-9]+)\.[0-9]+-(nightly|beta) ]]; then
      printf '%s-%s\n' "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
      return 0
    elif [[ "${ver}" =~ ^rustc[[:space:]]+([0-9]+\.[0-9]+)\. ]]; then
      printf '%s\n' "${BASH_REMATCH[1]}"
      return 0
    fi
  fi
  if [[ -n "${raw_tc}" ]]; then
    local safe="${raw_tc//[^A-Za-z0-9._-]/-}"
    printf '%s\n' "${safe:0:32}"
    return 0
  fi
  printf 'default\n'
}

cargo_pool_dir_name() {
  local root="$1"
  local tc_tag
  tc_tag="$(_cargo_pool_toolchain_tag)"
  local pool_slots="${IMP_CARGO_POOL_SLOTS:-4}"
  if [[ ! "${pool_slots}" =~ ^[1-9][0-9]*$ ]]; then
    pool_slots=4
  fi
  if (( 10#${pool_slots} == 1 )); then
    printf 'pool-%s\n' "${tc_tag}"
    return 0
  fi
  local slot=0
  if [[ -n "${IMP_CARGO_POOL_SLOT:-}" && "${IMP_CARGO_POOL_SLOT}" =~ ^[0-9]+$ ]]; then
    slot=$(( 10#${IMP_CARGO_POOL_SLOT} % 10#${pool_slots} ))
  else
    local ws_hash=""
    if command -v sha256sum >/dev/null 2>&1; then
      ws_hash="$(printf '%s' "${root}" | sha256sum | awk '{print substr($1, 1, 8)}')"
    elif command -v shasum >/dev/null 2>&1; then
      ws_hash="$(printf '%s' "${root}" | shasum -a 256 | awk '{print substr($1, 1, 8)}')"
    elif command -v python3 >/dev/null 2>&1; then
      ws_hash="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(sys.argv[1].encode()).hexdigest()[:8])' "${root}")"
    fi
    if [[ "${ws_hash}" =~ ^[0-9a-fA-F]{8}$ ]]; then
      slot=$(( 16#${ws_hash} % 10#${pool_slots} ))
    fi
  fi
  printf 'pool-%s-%d\n' "${tc_tag}" "${slot}"
}

configure_sccache_wrapper() {
  # Never override an explicit caller-set RUSTC_WRAPPER (including empty "").
  if [[ -n "${RUSTC_WRAPPER+x}" ]]; then
    return 0
  fi
  local sccache_bin=""
  sccache_bin="$(command -v sccache 2>/dev/null || true)"
  [[ -n "${sccache_bin}" ]] || return 0
  if "${sccache_bin}" --version >/dev/null 2>&1; then
    local stats_ok=0
    if command -v timeout >/dev/null 2>&1; then
      timeout 3 "${sccache_bin}" --show-stats >/dev/null 2>&1 && stats_ok=1
    else
      "${sccache_bin}" --show-stats >/dev/null 2>&1 && stats_ok=1
    fi
    if [[ "${stats_ok}" == "1" ]]; then
      export RUSTC_WRAPPER="${sccache_bin}"
    fi
  fi
  return 0
}

scope_cargo_target_dir() {
  local root="$1"
  configure_sccache_wrapper
  [[ -z "${CARGO_TARGET_DIR:-}" ]] || return 0

  local shared_target=""
  if command -v python3 >/dev/null 2>&1; then
    shared_target="$(python3 - "${root}" <<'PY' 2>/dev/null || true
import os, re, sys
try:
    import tomllib
except ImportError:
    tomllib = None

root = os.path.abspath(sys.argv[1])

def read_target_dir(path):
    if tomllib is not None:
        try:
            with open(path, "rb") as f:
                raw = tomllib.load(f).get("build", {}).get("target-dir", "")
            return raw.strip() if isinstance(raw, str) else ""
        except Exception:
            return ""
    in_build = False
    try:
        with open(path, "r", encoding="utf-8", errors="ignore") as f:
            for line in f:
                s = line.split("#", 1)[0].strip()
                if s.startswith("["):
                    in_build = s == "[build]"
                elif in_build:
                    m = re.match(r'^target-dir\s*=\s*"([^"]+)"', s)
                    if m:
                        return m.group(1).strip()
    except Exception:
        pass
    return ""

env_td = os.environ.get("CARGO_BUILD_TARGET_DIR", "").strip()
if env_td:
    env_td = os.path.expanduser(env_td)
    val = os.path.abspath(os.path.join(root, env_td)) if not os.path.isabs(env_td) else os.path.abspath(env_td)
    if os.path.commonpath([root, val]) != root:
        print(val)
    sys.exit(0)

cargo_home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
candidates = [
    os.path.join(root, ".cargo", "config.toml"),
    os.path.join(root, ".cargo", "config"),
    os.path.join(cargo_home, "config.toml"),
    os.path.join(cargo_home, "config"),
]
for path in candidates:
    if not os.path.isfile(path):
        continue
    val = read_target_dir(path)
    if val:
        val = os.path.expanduser(val)
        if not os.path.isabs(val):
            val = os.path.abspath(os.path.join(os.path.dirname(path), "..", val))
        else:
            val = os.path.abspath(val)
        if os.path.commonpath([root, val]) != root:
            print(val)
        break
PY
)"
  fi

  [[ -n "${shared_target}" ]] || {
    if ! command -v python3 >/dev/null 2>&1; then
      _norm_abs_path() {
        local p="$1"
        local base="$2"
        if [[ "${p}" == "~" ]]; then
          p="${HOME:-~}"
        elif [[ "${p}" == "~/"* ]]; then
          p="${HOME:-~}/${p#~/}"
        fi
        [[ "${p}" == /* ]] || p="${base%/}/${p}"
        local IFS='/'
        local -a parts=()
        local seg
        for seg in ${p}; do
          case "${seg}" in
            ""|".") ;;
            "..")
              if [[ "${#parts[@]}" -gt 0 ]]; then
                unset 'parts[${#parts[@]}-1]'
              fi
              ;;
            *) parts+=("${seg}") ;;
          esac
        done
        local joined=""
        for seg in "${parts[@]+"${parts[@]}"}"; do
          joined="${joined}/${seg}"
        done
        printf '%s\n' "${joined:-/}"
      }

      local norm_root
      norm_root="$(cd "${root}" 2>/dev/null && pwd -P || _norm_abs_path "${root}" "/")"
      local env_td="${CARGO_BUILD_TARGET_DIR:-}"
      env_td="${env_td#"${env_td%%[![:space:]]*}"}"
      env_td="${env_td%"${env_td##*[![:space:]]}"}"
      if [[ -n "${env_td}" ]]; then
        local val
        val="$(_norm_abs_path "${env_td}" "${norm_root}")"
        if [[ "${val}" != "${norm_root}" && "${val}" != "${norm_root}/"* ]]; then
          shared_target="${val}"
        fi
      else
        local cargo_home="${CARGO_HOME:-${HOME:-}/.cargo}"
        local cfg_path
        for cfg_path in \
          "${norm_root}/.cargo/config.toml" \
          "${norm_root}/.cargo/config" \
          "${cargo_home}/config.toml" \
          "${cargo_home}/config"; do
          [[ -f "${cfg_path}" ]] || continue
          local raw_td
          raw_td="$(awk '
            {
              sub(/#.*/, "", $0)
              gsub(/^[ \t]+|[ \t]+$/, "", $0)
              if ($0 ~ /^\[/) {
                in_build = ($0 == "[build]")
                next
              }
              if (in_build && $0 ~ /^target-dir[ \t]*=[ \t]*"[^"]+"/) {
                sub(/^target-dir[ \t]*=[ \t]*"/, "", $0)
                sub(/".*$/, "", $0)
                print $0
                exit
              }
            }
          ' "${cfg_path}")"
          if [[ -n "${raw_td}" ]]; then
            local cfg_base
            cfg_base="$(cd "$(dirname "${cfg_path}")/.." 2>/dev/null && pwd -P || _norm_abs_path "$(dirname "${cfg_path}")/.." "/")"
            local val
            val="$(_norm_abs_path "${raw_td}" "${cfg_base}")"
            if [[ "${val}" != "${norm_root}" && "${val}" != "${norm_root}/"* ]]; then
              shared_target="${val}"
            fi
            break
          fi
        done
      fi
      unset -f _norm_abs_path
    fi
  }

  [[ -n "${shared_target}" ]] || return 0

  local pool_name
  pool_name="$(cargo_pool_dir_name "${root}")"
  if [[ -n "${pool_name}" ]]; then
    export CARGO_TARGET_DIR="${shared_target}/${pool_name}"
    export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
  fi
}
