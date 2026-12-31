#!/usr/bin/env bash
# Unified script-based cloud deploy entrypoint for Impromptu (AWS, GCP, Azure).
# Works both inside a repo checkout (`./tools/deploy/cloud/launch.sh`) and
# standalone via `curl -fsSL .../tools/deploy/cloud/launch.sh | bash -s -- ...`.
# Never passes secrets in argv.
set -euo pipefail
set +x
umask 077

RAW_BASE_URL="${IMP_CLOUD_RAW_BASE_URL:-}"
PROVIDER=""
PIN_RELEASE_TAG=""
FORWARD_ARGS=()

die() {
  printf '[imp-cloud] error: %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: launch.sh --provider <aws|gcp|azure> [PROVIDER_OPTIONS...]

Unified entrypoint for Impromptu free-tier cloud deployment scripts.
Every provider resolves and Ed25519-verifies the target GitHub release
(SHA256SUMS + SHA256SUMS.sig) before creating or mutating cloud resources.

Examples:
  ./tools/deploy/cloud/launch.sh --provider aws --region us-east-1 --postgres-mode local --connect-mode tailscale
  ./tools/deploy/cloud/launch.sh --provider gcp --region us-west1 --postgres-mode local --connect-mode pairing
  ./tools/deploy/cloud/launch.sh --provider azure --region eastus --postgres-mode local --dry-run
  ./tools/deploy/cloud/launch.sh --provider aws --destroy --yes

Pass `--provider <aws|gcp|azure> --help` for provider-specific options.
Secrets are NEVER accepted on argv; use a 0600 file, env var, or silent TTY prompt.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --provider)
      [[ $# -ge 2 && -n "${2:-}" ]] || die "option --provider requires aws, gcp, or azure"
      PROVIDER="$2"
      shift 2
      ;;
    --provider=*)
      PROVIDER="${1#--provider=}"
      shift
      ;;
    -h|--help)
      if [[ -z "${PROVIDER}" ]]; then
        usage
        exit 0
      fi
      FORWARD_ARGS+=("$1")
      shift
      ;;
    --tailscale-auth-key|--tailscale-auth-key=*|--database-url|--database-url=*|--db-password|--db-password=*|--rds-master-password|--rds-master-password=*|--postgres-admin-password|--postgres-admin-password=*)
      printf '[imp-cloud] error: refusing secret in argv (%s); use a 0600 file, env var, or TTY prompt\n' "${1%%=*}" >&2
      exit 2
      ;;
    --release-tag)
      if [[ $# -ge 2 ]]; then
        PIN_RELEASE_TAG="$2"
        FORWARD_ARGS+=("$1" "$2")
        shift 2
      else
        FORWARD_ARGS+=("$1")
        shift
      fi
      ;;
    --release-tag=*)
      PIN_RELEASE_TAG="${1#--release-tag=}"
      FORWARD_ARGS+=("$1")
      shift
      ;;
    *)
      FORWARD_ARGS+=("$1")
      shift
      ;;
  esac
done

if [[ -z "${RAW_BASE_URL}" ]]; then
  if [[ -n "${PIN_RELEASE_TAG}" && "${PIN_RELEASE_TAG}" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]]; then
    RAW_BASE_URL="https://raw.githubusercontent.com/danielsuo/impromptu/${PIN_RELEASE_TAG}/tools/deploy/cloud"
  else
    RAW_BASE_URL="https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud"
  fi
fi

case "${PROVIDER}" in
  aws|gcp|azure) ;;
  "") die "missing required --provider <aws|gcp|azure> (run with --help for usage)" ;;
  *) die "unknown --provider '${PROVIDER}' (expected aws, gcp, or azure)" ;;
esac

LOCAL_DIR=""
if [[ -n "${BASH_SOURCE[0]:-}" && -f "${BASH_SOURCE[0]}" ]]; then
  CAND_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  if [[ -f "${CAND_DIR}/lib.sh" && -f "${CAND_DIR}/${PROVIDER}/launch.sh" ]]; then
    LOCAL_DIR="${CAND_DIR}"
  fi
fi

if [[ -n "${LOCAL_DIR}" ]]; then
  exec bash "${LOCAL_DIR}/${PROVIDER}/launch.sh" ${FORWARD_ARGS[@]+"${FORWARD_ARGS[@]}"}
fi

# Standalone mode (e.g. `curl -fsSL ... | bash -s --`): fetch only the minimal
# launcher files into a 0700 temp dir over strict TLS 1.2+ HTTPS.
command -v curl >/dev/null 2>&1 || die "curl is required in standalone mode"
RAW_BASE="${RAW_BASE_URL%/}"
[[ "${RAW_BASE}" =~ ^https://[A-Za-z0-9._:-]+(/[A-Za-z0-9._~/-]*)?$ ]] \
  || die "IMP_CLOUD_RAW_BASE_URL must be a strict https:// URL"

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "${STAGE_DIR}"' EXIT

FILES=(
  "lib.sh"
  "release-signing-key.pub"
  "${PROVIDER}/launch.sh"
)
if [[ "${PROVIDER}" == "gcp" ]]; then
  FILES+=(
    "manifest.json"
    "cloud-init-stage0.yaml.tmpl"
    "gcp/main.tf"
    "gcp/variables.tf"
    "gcp/outputs.tf"
  )
  # Persist terraform.tfstate outside the ephemeral stage dir so a subsequent
  # `--destroy` can locate it cleanly.
  if [[ -z "${IMP_GCP_STATE_DIR:-}" ]]; then
    STATE_ROOT="${IMP_CLOUD_STATE_DIR:-${XDG_STATE_HOME:-${HOME}/.local/state}/impromptu/cloud}"
    export IMP_GCP_STATE_DIR="${STATE_ROOT}/gcp"
  fi
fi

CURL_OPTS=(--proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 --retry-delay 2 --max-time 60)
for rel in "${FILES[@]}"; do
  mkdir -p "${STAGE_DIR}/$(dirname "${rel}")"
  curl "${CURL_OPTS[@]}" -o "${STAGE_DIR}/${rel}" "${RAW_BASE}/${rel}" \
    || die "failed to fetch ${RAW_BASE}/${rel}"
done
chmod 0755 "${STAGE_DIR}/${PROVIDER}/launch.sh"

bash "${STAGE_DIR}/${PROVIDER}/launch.sh" ${FORWARD_ARGS[@]+"${FORWARD_ARGS[@]}"}
