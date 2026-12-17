# Shared Cargo target-dir isolation helper for Impromptu verifiers.
# Prevents cross-workspace fingerprint collisions when a global Cargo
# build.target-dir (outside the workspace root) is shared across checkouts.
scope_cargo_target_dir() {
  local root="$1"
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

  local ws_hash=""
  if command -v sha256sum >/dev/null 2>&1; then
    ws_hash="$(printf '%s' "${root}" | sha256sum | awk '{print substr($1, 1, 12)}')"
  elif command -v shasum >/dev/null 2>&1; then
    ws_hash="$(printf '%s' "${root}" | shasum -a 256 | awk '{print substr($1, 1, 12)}')"
  elif command -v python3 >/dev/null 2>&1; then
    ws_hash="$(python3 -c 'import hashlib,sys; print(hashlib.sha256(sys.argv[1].encode()).hexdigest()[:12])' "${root}")"
  fi
  if [[ -n "${ws_hash}" ]]; then
    export CARGO_TARGET_DIR="${shared_target}/ws-${ws_hash}"
  fi
}
