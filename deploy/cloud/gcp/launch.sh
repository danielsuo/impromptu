#!/usr/bin/env bash
# Idempotent 1-click GCP Cloud Shell launcher for Impromptu Always-Free tier.
# Never passes secrets (DATABASE_URL, TAILSCALE_AUTH_KEY) in argv.
set -euo pipefail
set +x
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

PROJECT_ID="${IMP_GCP_PROJECT:-}"
REGION="${IMP_GCP_REGION:-us-west1}"
ZONE="${IMP_GCP_ZONE:-}"
INSTANCE_NAME="${IMP_INSTANCE_NAME:-impromptu}"
POSTGRES_MODE="${IMP_POSTGRES_MODE:-local}"
DB_URL_FILE="${IMP_DATABASE_URL_FILE:-}"
TS_KEY_FILE="${IMP_TAILSCALE_AUTH_KEY_FILE:-}"
TS_HOSTNAME="${IMP_TAILSCALE_HOSTNAME:-imp}"
TS_OWNER_LOGIN="${IMP_TAILSCALE_OWNER_LOGIN:-}"
DOMAIN_NAME="${IMP_DOMAIN_NAME:-}"
BILLING_ACCOUNT_ID="${IMP_BILLING_ACCOUNT_ID:-}"
BUDGET_ALERT_EMAIL="${IMP_BUDGET_ALERT_EMAIL:-}"
RELEASE_TAG="${IMP_RELEASE_TAG:-}"
CLOUD_BUNDLE_SHA256="${IMP_CLOUD_BUNDLE_SHA256:-}"
RETAIN_STORAGE="${IMP_RETAIN_STORAGE:-true}"
AUTO_APPROVE=0
DESTROY=0

die() {
  printf '[imp-gcp] error: %s\n' "$*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: ./launch.sh [OPTIONS]

Options:
  --project <ID>            GCP project ID (default: IMP_GCP_PROJECT or gcloud config)
  --region <REGION>         us-west1 | us-central1 | us-east1 (default: us-west1)
  --zone <ZONE>             Optional zone (default: <region>-b)
  --name <NAME>             Instance name prefix (default: impromptu)
  --postgres-mode <MODE>    local | external (default: local)
  --database-url-file <P>   0600/0400 file holding DATABASE_URL or IMP_POSTGRES_URL
  --tailscale-key-file <P>  0600/0400 file holding one-off Tailscale auth key
  --tailscale-hostname <H>  MagicDNS hostname label (default: imp)
  --tailscale-owner <LOGIN> Optional exact tailnet owner login pin
  --domain <HOST>           Optional custom domain for Mode B Auto-TLS
  --billing-account <ID>    Optional billing account ID for $1.00/mo budget alert
  --budget-email <EMAIL>    Optional email for $1.00/mo budget alert (50/80/100%)
  --release-tag <TAG>       Optional release tag override (default: manifest.json)
  --cloud-bundle-sha256 <H> Optional cloud-init.bundle.json SHA-256 override
  --no-retain-storage       Delete boot disk on VM deletion
  --destroy                 Run terraform destroy for clean teardown
  -y, --yes                 Pass -auto-approve to terraform
  -h, --help                Show this help

Secrets are NEVER accepted on argv. Supply DATABASE_URL / TAILSCALE_AUTH_KEY via
a 0600 file, environment variable, or silent interactive TTY prompt.
EOF
}

require_arg() {
  if [[ "$1" -lt 2 || -z "$2" ]]; then
    die "option $3 requires a non-empty value"
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --project) require_arg $# "${2:-}" "$1"; PROJECT_ID="$2"; shift 2 ;;
    --region) require_arg $# "${2:-}" "$1"; REGION="$2"; shift 2 ;;
    --zone) require_arg $# "${2:-}" "$1"; ZONE="$2"; shift 2 ;;
    --name) require_arg $# "${2:-}" "$1"; INSTANCE_NAME="$2"; shift 2 ;;
    --postgres-mode) require_arg $# "${2:-}" "$1"; POSTGRES_MODE="$2"; shift 2 ;;
    --database-url-file) require_arg $# "${2:-}" "$1"; DB_URL_FILE="$2"; shift 2 ;;
    --tailscale-key-file) require_arg $# "${2:-}" "$1"; TS_KEY_FILE="$2"; shift 2 ;;
    --tailscale-hostname) require_arg $# "${2:-}" "$1"; TS_HOSTNAME="$2"; shift 2 ;;
    --tailscale-owner) require_arg $# "${2:-}" "$1"; TS_OWNER_LOGIN="$2"; shift 2 ;;
    --domain) require_arg $# "${2:-}" "$1"; DOMAIN_NAME="$2"; shift 2 ;;
    --billing-account) require_arg $# "${2:-}" "$1"; BILLING_ACCOUNT_ID="$2"; shift 2 ;;
    --budget-email) require_arg $# "${2:-}" "$1"; BUDGET_ALERT_EMAIL="$2"; shift 2 ;;
    --release-tag) require_arg $# "${2:-}" "$1"; RELEASE_TAG="$2"; shift 2 ;;
    --cloud-bundle-sha256) require_arg $# "${2:-}" "$1"; CLOUD_BUNDLE_SHA256="$2"; shift 2 ;;
    --no-retain-storage) RETAIN_STORAGE="false"; shift ;;
    --destroy) DESTROY=1; shift ;;
    -y|--yes) AUTO_APPROVE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    --database-url|--database-url=*|--tailscale-auth-key|--tailscale-auth-key=*)
      printf '[imp-gcp] error: refusing secret in argv (%s); use a 0600 file, env var, or TTY prompt\n' "${1%%=*}" >&2
      exit 2
      ;;
    *) die "unknown option: $1" ;;
  esac
done

read_strict_secret_file() {
  local path="$1"
  [[ -f "${path}" && ! -L "${path}" ]] || die "secret file must be a regular non-symlink file: ${path}"
  local mode
  mode="$(stat -c '%a' "${path}")"
  [[ "${mode}" == "600" || "${mode}" == "400" ]] || die "secret file ${path} must have mode 0600 or 0400 (got ${mode})"
  cat "${path}"
}

validate_database_url() {
  python3 - <<'PY' || die "DATABASE_URL must be postgres:// or postgresql:// with sslmode=require|verify-ca|verify-full"
import os, sys, urllib.parse
raw = os.environ.get("TF_VAR_database_url", "").strip()
if not raw or any(ord(c) <= 0x20 or ord(c) == 0x7F for c in raw):
  sys.exit(1)
u = urllib.parse.urlsplit(raw)
if u.scheme not in ("postgres", "postgresql") or not u.hostname:
  sys.exit(1)
modes = urllib.parse.parse_qs(u.query, keep_blank_values=True).get("sslmode", [])
if len(modes) != 1 or modes[0] not in ("require", "verify-ca", "verify-full"):
  sys.exit(1)
PY
}

command -v gcloud >/dev/null 2>&1 || die "gcloud is required (run inside GCP Cloud Shell)"
command -v terraform >/dev/null 2>&1 || die "terraform (>= 1.9.0) is required"
command -v python3 >/dev/null 2>&1 || die "python3 is required"

if [[ -z "${PROJECT_ID}" ]]; then
  PROJECT_ID="$(gcloud config get-value project 2>/dev/null || true)"
fi
[[ -n "${PROJECT_ID}" && "${PROJECT_ID}" != "(unset)" ]] \
  || die "set --project <ID> or run: gcloud config set project <ID>"

case "${POSTGRES_MODE}" in
  local|external) ;;
  *) die "IMP_POSTGRES_MODE must be 'local' or 'external' (got '${POSTGRES_MODE}')" ;;
esac

if [[ -n "${RELEASE_TAG}" && ! "${RELEASE_TAG}" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]]; then
  die "release_tag must be a valid semver tag vX.Y.Z[-prerelease] (got '${RELEASE_TAG}')"
fi
if [[ -n "${CLOUD_BUNDLE_SHA256}" && ! "${CLOUD_BUNDLE_SHA256}" =~ ^[0-9a-f]{64}$ ]]; then
  die "cloud_bundle_sha256 must be a 64-character lowercase hex SHA-256 digest"
fi

TS_KEY="${TAILSCALE_AUTH_KEY:-}"
if [[ -n "${TS_KEY_FILE}" ]]; then
  TS_KEY="$(read_strict_secret_file "${TS_KEY_FILE}" | tr -d '\r\n')"
elif [[ -z "${TS_KEY}" && "${DESTROY}" -eq 0 && -t 0 && "${AUTO_APPROVE}" -eq 0 ]]; then
  printf 'Optional Tailscale auth key (press Enter for Mode B one-time pairing link): ' >&2
  read -r -s TS_KEY
  printf '\n' >&2
fi

DB_URL="${DATABASE_URL:-}"
if [[ "${POSTGRES_MODE}" == "external" ]]; then
  if [[ -n "${DB_URL_FILE}" ]]; then
    raw_db="$(read_strict_secret_file "${DB_URL_FILE}")"
    DB_URL="$(printf '%s\n' "${raw_db}" | python3 -c '
import sys
for ln in sys.stdin.read().splitlines():
  s = ln.strip()
  if not s or s.startswith("#"):
    continue
  if s.startswith("export "):
    s = s[7:].lstrip()
  if s.startswith(("DATABASE_URL=", "IMP_POSTGRES_URL=")):
    v = s.split("=", 1)[1].strip()
    if len(v) >= 2 and v[0] == v[-1] and v[0] in ("\"", "\x27"):
      v = v[1:-1]
    print(v)
    break
  if s.startswith(("postgres://", "postgresql://")):
    print(s)
    break
')"
    unset raw_db
  elif [[ -z "${DB_URL}" && -t 0 ]]; then
    printf 'External DATABASE_URL (postgres://...?sslmode=verify-full): ' >&2
    read -r -s DB_URL
    printf '\n' >&2
  fi
fi

export TF_VAR_project_id="${PROJECT_ID}"
export TF_VAR_instance_name="${INSTANCE_NAME}"
export TF_VAR_region="${REGION}"
export TF_VAR_zone="${ZONE}"
export TF_VAR_postgres_mode="${POSTGRES_MODE}"
export TF_VAR_database_url="${DB_URL}"
export TF_VAR_tailscale_auth_key="${TS_KEY}"
export TF_VAR_tailscale_hostname="${TS_HOSTNAME}"
export TF_VAR_tailscale_owner_login="${TS_OWNER_LOGIN}"
export TF_VAR_domain_name="${DOMAIN_NAME}"
export TF_VAR_billing_account_id="${BILLING_ACCOUNT_ID}"
export TF_VAR_budget_alert_email="${BUDGET_ALERT_EMAIL}"
export TF_VAR_release_tag="${RELEASE_TAG}"
export TF_VAR_cloud_bundle_sha256="${CLOUD_BUNDLE_SHA256}"
export TF_VAR_retain_storage_on_delete="${RETAIN_STORAGE}"
unset DB_URL TS_KEY

if [[ "${POSTGRES_MODE}" == "external" ]]; then
  if [[ "${DESTROY}" -eq 0 ]]; then
    validate_database_url
  elif [[ -z "${TF_VAR_database_url}" ]]; then
    export TF_VAR_postgres_mode="local"
  fi
fi

cd "${SCRIPT_DIR}"
TF_ARGS=()
if [[ "${AUTO_APPROVE}" -eq 1 ]]; then
  TF_ARGS+=(-auto-approve)
fi

terraform init -input=false
if [[ "${DESTROY}" -eq 1 ]]; then
  terraform destroy -input=false "${TF_ARGS[@]}"
  chmod 0600 "${SCRIPT_DIR}"/terraform.tfstate* 2>/dev/null || true
  exit 0
fi

APIS=(compute.googleapis.com iam.googleapis.com)
if [[ -n "${BILLING_ACCOUNT_ID}" && -n "${BUDGET_ALERT_EMAIL}" ]]; then
  APIS+=(billingbudgets.googleapis.com monitoring.googleapis.com)
fi
gcloud services enable "${APIS[@]}" --project="${PROJECT_ID}" --quiet

terraform apply -input=false "${TF_ARGS[@]}"
chmod 0600 "${SCRIPT_DIR}"/terraform.tfstate* 2>/dev/null || true

EFF_ZONE="$(terraform output -raw zone)"
VM_NAME="$(terraform output -raw instance_name)"
CONNECT_MODE="$(terraform output -raw connect_mode)"
ATTR_KEY="pairing_url"
if [[ "${CONNECT_MODE}" == "tailscale" ]]; then
  ATTR_KEY="workbench_url"
fi

printf '[imp-gcp] Waiting for %s (%s) to finish bootstrap and reach /readyz...\n' "${VM_NAME}" "${CONNECT_MODE}"
READY_URL=""
for _ in $(seq 1 120); do
  READY_URL="$(gcloud compute instances get-guest-attributes "${VM_NAME}" \
    --project="${PROJECT_ID}" \
    --zone="${EFF_ZONE}" \
    --query-path="impromptu/${ATTR_KEY}" \
    --format='value(value)' 2>/dev/null | tr -d '\r\n' || true)"
  if [[ "${READY_URL}" == https://* ]]; then
    break
  fi
  sleep 5
done

if [[ "${READY_URL}" != https://* ]]; then
  die "timed out waiting for impromptu/${ATTR_KEY} guest attribute; check serial console logs"
fi

printf '\n[imp-gcp] Impromptu is ready (%s, postgres=%s):\n  %s\n\n' \
  "${CONNECT_MODE}" "${POSTGRES_MODE}" "${READY_URL}"
unset READY_URL

if [[ "${CONNECT_MODE}" == "pairing" ]]; then
  # Signal the on-VM watcher to DELETE impromptu/pairing_url immediately, then
  # disable guest-attribute reads (15-minute systemd-run backstop also active).
  gcloud compute instances add-metadata "${VM_NAME}" \
    --project="${PROJECT_ID}" \
    --zone="${EFF_ZONE}" \
    --metadata=impromptu-pairing-ack=1 --quiet >/dev/null
  for _ in $(seq 1 10); do
    rem="$(gcloud compute instances get-guest-attributes "${VM_NAME}" \
      --project="${PROJECT_ID}" \
      --zone="${EFF_ZONE}" \
      --query-path="impromptu/pairing_url" \
      --format='value(value)' 2>/dev/null || true)"
    [[ -z "${rem}" ]] && break
    sleep 2
  done
  gcloud compute instances add-metadata "${VM_NAME}" \
    --project="${PROJECT_ID}" \
    --zone="${EFF_ZONE}" \
    --metadata=enable-guest-attributes=FALSE --quiet >/dev/null
  printf '[imp-gcp] One-time pairing link expires in 15 minutes (guest attribute cleared).\n'
fi

printf '[imp-gcp] Egress budget: 1,024 MiB/mo (warning 750 MiB, conserve 900 MiB, America/Los_Angeles).\n'
printf '[imp-gcp] Note: local terraform.tfstate is mode 0600; keep it private.\n'
