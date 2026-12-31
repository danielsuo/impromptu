#!/usr/bin/env bash
# Shared helpers for Impromptu script-based cloud launchers (AWS, GCP, Azure).
# Sourced by {aws,gcp,azure}/launch.sh. Never accepts or prints secrets in argv.
set -euo pipefail
set +x

IMP_LOG_PREFIX="${IMP_LOG_PREFIX:-imp-cloud}"

imp_die() {
  printf '[%s] error: %s\n' "${IMP_LOG_PREFIX}" "$*" >&2
  exit 1
}

imp_refuse_secret_arg() {
  printf '[%s] error: refusing secret in argv (%s); use a 0600 file, env var, or TTY prompt\n' \
    "${IMP_LOG_PREFIX}" "${1%%=*}" >&2
  exit 2
}

imp_require_arg() {
  if [[ "$1" -lt 2 || -z "$2" ]]; then
    imp_die "option $3 requires a non-empty value"
  fi
}

imp_shred_file() {
  local path="$1"
  [[ -e "${path}" ]] || return 0
  if command -v shred >/dev/null 2>&1; then
    shred -u "${path}" 2>/dev/null || rm -f "${path}"
  else
    rm -f "${path}"
  fi
}

imp_has_tty() {
  [[ "${IMP_NO_TTY:-0}" != "1" && ( -t 0 || -t 2 ) && -r /dev/tty && -w /dev/tty ]]
}

# Read a secret silently from /dev/tty (works under `curl ... | bash -s --`).
imp_prompt_secret() {
  local prompt="$1"
  local out_var="$2"
  local val=""
  printf '%s' "${prompt}" > /dev/tty
  IFS= read -r -s val < /dev/tty
  printf '\n' > /dev/tty
  printf -v "${out_var}" '%s' "${val}"
}

imp_confirm_destroy() {
  local target="$1"
  local auto_approve="$2"
  [[ "${auto_approve}" -eq 1 ]] && return 0
  if ! imp_has_tty; then
    imp_die "refusing non-interactive --destroy of ${target} without --yes"
  fi
  local reply=""
  printf "[%s] Type 'yes' to destroy %s: " "${IMP_LOG_PREFIX}" "${target}" > /dev/tty
  IFS= read -r reply < /dev/tty
  [[ "${reply}" == "yes" ]] || imp_die "destroy aborted"
}

# Portable (Linux + macOS) strict 0600/0400 non-symlink secret-file reader.
imp_read_strict_secret_file() {
  local path="$1"
  [[ -f "${path}" && ! -L "${path}" ]] \
    || imp_die "secret file must be a regular non-symlink file: ${path}"
  local mode
  mode="$(python3 -B -c 'import os, sys; print(format(os.lstat(sys.argv[1]).st_mode & 0o777, "o"))' "${path}")"
  [[ "${mode}" == "600" || "${mode}" == "400" ]] \
    || imp_die "secret file ${path} must have mode 0600 or 0400 (got ${mode})"
  cat "${path}"
}

imp_validate_semver() {
  local tag="$1"
  if [[ -n "${tag}" && ! "${tag}" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]]; then
    imp_die "release_tag must be a valid semver tag vX.Y.Z[-prerelease] (got '${tag}')"
  fi
}

imp_validate_sha256() {
  local digest="$1"
  if [[ -n "${digest}" && ! "${digest}" =~ ^[0-9a-f]{64}$ ]]; then
    imp_die "cloud_bundle_sha256 must be a 64-character lowercase hex SHA-256 digest"
  fi
}

imp_validate_connect_mode() {
  case "$1" in
    ""|tailscale|pairing) ;;
    *) imp_die "--connect-mode must be 'tailscale' or 'pairing' (got '$1')" ;;
  esac
}

# Resolve Tailscale auth key and effective connect mode.
# Sets IMP_RESOLVED_TS_KEY and IMP_RESOLVED_CONNECT_MODE in caller scope.
imp_resolve_tailscale() {
  local requested_mode="$1"
  local key_file="$2"
  local destroy="$3"
  local auto_approve="$4"
  local dry_run="$5"
  local key="${TAILSCALE_AUTH_KEY:-}"

  if [[ -n "${key_file}" ]]; then
    key="$(imp_read_strict_secret_file "${key_file}" | tr -d '\r\n')"
  fi

  if [[ "${requested_mode}" == "pairing" ]]; then
    if [[ -n "${key}" && "${destroy}" -eq 0 ]]; then
      imp_die "--connect-mode pairing cannot be combined with TAILSCALE_AUTH_KEY or --tailscale-key-file"
    fi
    IMP_RESOLVED_TS_KEY=""
    IMP_RESOLVED_CONNECT_MODE="pairing"
    return 0
  fi

  if [[ -z "${key}" && "${destroy}" -eq 0 && "${dry_run}" -eq 0 && "${auto_approve}" -eq 0 ]] && imp_has_tty; then
    if [[ "${requested_mode}" == "tailscale" ]]; then
      imp_prompt_secret 'Tailscale auth key (required for --connect-mode tailscale): ' key
    else
      imp_prompt_secret 'Optional Tailscale auth key (press Enter for Mode B one-time pairing link): ' key
    fi
  fi

  if [[ "${requested_mode}" == "tailscale" && -z "${key}" && "${destroy}" -eq 0 && "${dry_run}" -eq 0 ]]; then
    imp_die "--connect-mode tailscale requires TAILSCALE_AUTH_KEY, --tailscale-key-file, or an interactive TTY (pass --connect-mode pairing for Mode B)"
  fi

  # shellcheck disable=SC2034
  IMP_RESOLVED_TS_KEY="${key}"
  if [[ -n "${requested_mode}" ]]; then
    IMP_RESOLVED_CONNECT_MODE="${requested_mode}"
  elif [[ -n "${key}" ]]; then
    IMP_RESOLVED_CONNECT_MODE="tailscale"
  else
    IMP_RESOLVED_CONNECT_MODE="pairing"
  fi
  export IMP_RESOLVED_CONNECT_MODE
}

# Generate a 32-char CSPRNG initial DB password meeting AWS RDS and Azure
# Flexible Server rules (rotated on first boot by impromptu-bootstrap.sh).
imp_gen_db_password() {
  python3 -B -c '
import secrets, string
rng = secrets.SystemRandom()
chars = [
    secrets.choice(string.ascii_uppercase),
    secrets.choice(string.ascii_lowercase),
    secrets.choice(string.digits),
    secrets.choice("!#%-_"),
] + [secrets.choice(string.ascii_letters + string.digits) for _ in range(28)]
rng.shuffle(chars)
print("".join(chars))
'
}

# Locate an OpenSSL >= 1.1.1 binary supporting Ed25519 `pkeyutl -rawin`.
# Stock macOS /usr/bin/openssl is LibreSSL (no `-rawin`), and Homebrew
# openssl@3 is keg-only, so probe Homebrew paths when PATH lacks OpenSSL.
imp_find_openssl() {
  local -a cands=()
  if [[ -n "${IMP_OPENSSL_BIN:-}" ]]; then
    cands=("${IMP_OPENSSL_BIN}")
  else
    local path_bin
    path_bin="$(command -v openssl 2>/dev/null || true)"
    [[ -n "${path_bin}" ]] && cands+=("${path_bin}")
    cands+=(
      /opt/homebrew/opt/openssl@3/bin/openssl
      /opt/homebrew/opt/openssl/bin/openssl
      /usr/local/opt/openssl@3/bin/openssl
      /usr/local/opt/openssl/bin/openssl
    )
  fi
  local cand ver help_out
  for cand in ${cands[@]+"${cands[@]}"}; do
    [[ -x "${cand}" ]] || continue
    ver="$("${cand}" version 2>/dev/null || true)"
    [[ "${ver}" == OpenSSL\ * ]] || continue
    help_out="$("${cand}" pkeyutl -help 2>&1 || true)"
    if [[ "${help_out}" == *"-rawin"* ]]; then
      printf '%s\n' "${cand}"
      return 0
    fi
  done
  imp_die "OpenSSL >= 1.1.1 with Ed25519 pkeyutl -rawin is required (stock macOS LibreSSL is unsupported; run 'brew install openssl@3' or set IMP_OPENSSL_BIN)"
}

# Resolve and Ed25519-verify a release BEFORE creating or mutating any cloud
# resource. Downloads SHA256SUMS + SHA256SUMS.sig (plus manifest.json when tag
# is empty, plus any extra assets such as cloudformation.yaml/azuredeploy.json)
# into <work_dir> and verifies every SHA-256 against the signed SHA256SUMS.
# Sets IMP_RESOLVED_RELEASE_TAG and IMP_RESOLVED_BUNDLE_SHA256.
imp_preflight_signed_release() {
  local work="$1"
  local base="${2%/}"
  local pubkey="$3"
  local tag="$4"
  local pin_sha="$5"
  shift 5
  local -a extra_assets=("$@")

  command -v curl >/dev/null 2>&1 || imp_die "curl is required to verify signed release assets"
  command -v python3 >/dev/null 2>&1 || imp_die "python3 is required to verify signed release assets"
  local openssl_bin
  openssl_bin="$(imp_find_openssl)"

  [[ "${base}" =~ ^https://[A-Za-z0-9._:-]+(/[A-Za-z0-9._~/-]*)?$ ]] \
    || imp_die "IMP_RELEASE_BASE_URL must be a strict https:// URL"
  [[ -f "${pubkey}" && ! -L "${pubkey}" ]] \
    || imp_die "release signing public key missing or symlink: ${pubkey}"
  grep -qxF -- '-----BEGIN PUBLIC KEY-----' "${pubkey}" \
    || imp_die "release signing public key is unprovisioned (${pubkey}); refusing to deploy a VM that will fail closed in stage0 (see tools/deploy/cloud/README.md)"

  "${openssl_bin}" pkey -pubin -in "${pubkey}" -outform DER -out "${work}/pub.der" >/dev/null 2>&1 \
    || imp_die "invalid SPKI public key: ${pubkey}"
  python3 -B - "${work}/pub.der" <<'PY' || imp_die "signing key is not a 44-byte RFC 8410 Ed25519 SPKI key"
import pathlib, sys
d = pathlib.Path(sys.argv[1]).read_bytes()
sys.exit(0 if len(d) == 44 and d.hex().startswith("302a300506032b6570032100") else 1)
PY

  local dl
  if [[ -n "${tag}" ]]; then
    dl="${base}/download/${tag}"
  else
    dl="${base}/latest/download"
  fi
  local -a c_opts=(--proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 --retry-delay 2 --max-time 60)
  curl "${c_opts[@]}" -o "${work}/SHA256SUMS" "${dl}/SHA256SUMS" \
    || imp_die "failed to download ${dl}/SHA256SUMS"
  curl "${c_opts[@]}" -o "${work}/SHA256SUMS.sig" "${dl}/SHA256SUMS.sig" \
    || imp_die "failed to download ${dl}/SHA256SUMS.sig (release is unsigned or missing)"

  local sig_len
  sig_len="$(wc -c < "${work}/SHA256SUMS.sig" | tr -d '[:space:]')"
  [[ "${sig_len}" == "64" ]] || imp_die "SHA256SUMS.sig must be 64 raw Ed25519 bytes (got ${sig_len})"
  "${openssl_bin}" pkeyutl -verify -pubin -inkey "${pubkey}" \
    -rawin -in "${work}/SHA256SUMS" -sigfile "${work}/SHA256SUMS.sig" >/dev/null 2>&1 \
    || imp_die "Ed25519 signature verification failed for ${dl}/SHA256SUMS"

  if [[ -z "${tag}" ]]; then
    curl "${c_opts[@]}" -o "${work}/manifest.json" "${dl}/manifest.json" \
      || imp_die "failed to download ${dl}/manifest.json"
  fi

  local asset
  for asset in ${extra_assets[@]+"${extra_assets[@]}"}; do
    [[ "${asset}" =~ ^[A-Za-z0-9._-]+$ ]] || imp_die "invalid release asset name: ${asset}"
    curl "${c_opts[@]}" -o "${work}/${asset}" "${dl}/${asset}" \
      || imp_die "failed to download ${dl}/${asset}"
  done

  local resolved
  resolved="$(python3 -B - "${work}" "${tag}" "${pin_sha}" ${extra_assets[@]+"${extra_assets[@]}"} <<'PY'
import hashlib, json, pathlib, re, sys
work = pathlib.Path(sys.argv[1])
tag, pin_sha = sys.argv[2], sys.argv[3]
extras = sys.argv[4:]
lines = (work / "SHA256SUMS").read_text(encoding="utf-8").splitlines()
semver = re.compile(r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$")

def unique_hash(name: str) -> str:
  pat = re.compile(r"^([0-9a-f]{64}) [ *]" + re.escape(name) + r"$")
  hits = [m.group(1) for ln in lines if (m := pat.fullmatch(ln))]
  if len(hits) != 1:
    sys.exit(f"missing, malformed, or duplicate {name} in signed SHA256SUMS")
  return hits[0]

bundle_sha = unique_hash("cloud-init.bundle.json")
if not tag:
  man_bytes = (work / "manifest.json").read_bytes()
  if hashlib.sha256(man_bytes).hexdigest() != unique_hash("manifest.json"):
    sys.exit("manifest.json SHA-256 mismatch against signed SHA256SUMS")
  doc = json.loads(man_bytes.decode("utf-8"))
  tag = str(doc.get("release_tag", ""))
  if not semver.fullmatch(tag):
    sys.exit(f"invalid release_tag in signed manifest.json: {tag!r}")
  man_bundle = doc.get("artifacts", {}).get("cloud_init_bundle_sha256", "")
  if man_bundle != bundle_sha:
    sys.exit("manifest.json cloud_init_bundle_sha256 disagrees with signed SHA256SUMS")
if pin_sha and pin_sha != bundle_sha:
  sys.exit("pinned --cloud-bundle-sha256 does not match signed SHA256SUMS")
for name in extras:
  data = (work / name).read_bytes()
  if hashlib.sha256(data).hexdigest() != unique_hash(name):
    sys.exit(f"{name} SHA-256 mismatch against signed SHA256SUMS")
print(f"{tag} {bundle_sha}")
PY
  )" || imp_die "signed release preflight rejected ${dl}"

  IMP_RESOLVED_RELEASE_TAG="${resolved%% *}"
  IMP_RESOLVED_BUNDLE_SHA256="${resolved#* }"
  export IMP_RESOLVED_RELEASE_TAG IMP_RESOLVED_BUNDLE_SHA256
}
