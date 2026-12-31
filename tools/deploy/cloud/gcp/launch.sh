#!/usr/bin/env bash
# Idempotent GCP Always-Free launcher for Impromptu (local gcloud + terraform).
# Never passes secrets (DATABASE_URL, TAILSCALE_AUTH_KEY) in argv.
set -euo pipefail
set +x
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export IMP_LOG_PREFIX="imp-gcp"
# shellcheck source=../lib.sh disable=SC1091
source "${SCRIPT_DIR}/../lib.sh"

PROJECT_ID="${IMP_GCP_PROJECT:-}"
REGION="${IMP_GCP_REGION:-us-west1}"
ZONE="${IMP_GCP_ZONE:-}"
INSTANCE_NAME="${IMP_INSTANCE_NAME:-impromptu}"
POSTGRES_MODE="${IMP_POSTGRES_MODE:-local}"
CONNECT_MODE="${IMP_CONNECT_MODE:-}"
DB_URL_FILE="${IMP_DATABASE_URL_FILE:-}"
TS_KEY_FILE="${IMP_TAILSCALE_AUTH_KEY_FILE:-}"
TS_HOSTNAME="${IMP_TAILSCALE_HOSTNAME:-imp}"
TS_OWNER_LOGIN="${IMP_TAILSCALE_OWNER_LOGIN:-}"
DOMAIN_NAME="${IMP_DOMAIN_NAME:-}"
BILLING_ACCOUNT_ID="${IMP_BILLING_ACCOUNT_ID:-}"
BUDGET_ALERT_EMAIL="${IMP_BUDGET_ALERT_EMAIL:-}"
RELEASE_TAG="${IMP_RELEASE_TAG:-}"
CLOUD_BUNDLE_SHA256="${IMP_CLOUD_BUNDLE_SHA256:-}"
RELEASE_BASE_URL="${IMP_RELEASE_BASE_URL:-https://github.com/danielsuo/impromptu/releases}"
SIGNING_PUBKEY="${IMP_SIGNING_PUBKEY:-${SCRIPT_DIR}/../release-signing-key.pub}"
STATE_DIR="${IMP_GCP_STATE_DIR:-}"
RETAIN_STORAGE="${IMP_RETAIN_STORAGE:-true}"
AUTO_APPROVE=0
DESTROY=0
DRY_RUN=0

die() {
  imp_die "$@"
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
  --connect-mode <MODE>     tailscale | pairing (default: auto from auth key)
  --database-url-file <P>   0600/0400 file holding DATABASE_URL or IMP_POSTGRES_URL
  --tailscale-key-file <P>  0600/0400 file holding one-off Tailscale auth key
  --tailscale-hostname <H>  MagicDNS hostname label (default: imp)
  --tailscale-owner <LOGIN> Optional exact tailnet owner login pin
  --domain <HOST>           Optional custom domain for Mode B Auto-TLS
  --billing-account <ID>    Optional billing account ID for $1.00/mo budget alert
  --budget-email <EMAIL>    Optional email for $1.00/mo budget alert (50/80/100%)
  --release-tag <TAG>       Optional release tag override (default: latest signed release)
  --cloud-bundle-sha256 <H> Optional cloud-init.bundle.json SHA-256 override
  --state-dir <DIR>         Optional persistent dir for terraform.tfstate (0700)
  --no-retain-storage       Delete boot disk on VM deletion
  --dry-run                 Verify signed release & inputs without mutating GCP
  --destroy                 Run terraform destroy for clean teardown
  -y, --yes                 Pass -auto-approve to terraform
  -h, --help                Show this help

Secrets are NEVER accepted on argv. Supply DATABASE_URL / TAILSCALE_AUTH_KEY via
a 0600 file, environment variable, or silent interactive TTY prompt.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --project) imp_require_arg $# "${2:-}" "$1"; PROJECT_ID="$2"; shift 2 ;;
    --region) imp_require_arg $# "${2:-}" "$1"; REGION="$2"; shift 2 ;;
    --zone) imp_require_arg $# "${2:-}" "$1"; ZONE="$2"; shift 2 ;;
    --name) imp_require_arg $# "${2:-}" "$1"; INSTANCE_NAME="$2"; shift 2 ;;
    --postgres-mode) imp_require_arg $# "${2:-}" "$1"; POSTGRES_MODE="$2"; shift 2 ;;
    --connect-mode) imp_require_arg $# "${2:-}" "$1"; CONNECT_MODE="$2"; shift 2 ;;
    --database-url-file) imp_require_arg $# "${2:-}" "$1"; DB_URL_FILE="$2"; shift 2 ;;
    --tailscale-key-file) imp_require_arg $# "${2:-}" "$1"; TS_KEY_FILE="$2"; shift 2 ;;
    --tailscale-hostname) imp_require_arg $# "${2:-}" "$1"; TS_HOSTNAME="$2"; shift 2 ;;
    --tailscale-owner) imp_require_arg $# "${2:-}" "$1"; TS_OWNER_LOGIN="$2"; shift 2 ;;
    --domain) imp_require_arg $# "${2:-}" "$1"; DOMAIN_NAME="$2"; shift 2 ;;
    --billing-account) imp_require_arg $# "${2:-}" "$1"; BILLING_ACCOUNT_ID="$2"; shift 2 ;;
    --budget-email) imp_require_arg $# "${2:-}" "$1"; BUDGET_ALERT_EMAIL="$2"; shift 2 ;;
    --release-tag) imp_require_arg $# "${2:-}" "$1"; RELEASE_TAG="$2"; shift 2 ;;
    --cloud-bundle-sha256) imp_require_arg $# "${2:-}" "$1"; CLOUD_BUNDLE_SHA256="$2"; shift 2 ;;
    --state-dir) imp_require_arg $# "${2:-}" "$1"; STATE_DIR="$2"; shift 2 ;;
    --no-retain-storage) RETAIN_STORAGE="false"; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --destroy) DESTROY=1; shift ;;
    -y|--yes) AUTO_APPROVE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    --database-url|--database-url=*|--tailscale-auth-key|--tailscale-auth-key=*)
      imp_refuse_secret_arg "$1"
      ;;
    *) die "unknown option: $1" ;;
  esac
done

validate_database_url() {
  python3 -B - <<'PY' || die "DATABASE_URL must be postgres:// or postgresql:// with sslmode=require|verify-ca|verify-full"
import os, sys, urllib.parse
raw = os.environ.get("TF_VAR_database_url", "").strip()
if not raw or any(ord(c) <= 0x20 or ord(c) == 0x7F or c in "\"'\\" for c in raw):
  sys.exit(1)
u = urllib.parse.urlsplit(raw)
if u.scheme not in ("postgres", "postgresql") or not u.hostname:
  sys.exit(1)
modes = urllib.parse.parse_qs(u.query, keep_blank_values=True).get("sslmode", [])
if len(modes) != 1 or modes[0] not in ("require", "verify-ca", "verify-full"):
  sys.exit(1)
PY
}

command -v gcloud >/dev/null 2>&1 || die "gcloud is required (https://cloud.google.com/sdk/docs/install)"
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
case "${RETAIN_STORAGE}" in
  true|false) ;;
  *) die "IMP_RETAIN_STORAGE must be 'true' or 'false' (got '${RETAIN_STORAGE}')" ;;
esac
if [[ "${TF_VAR_allow_paid_sku:-false}" != "true" ]]; then
  case "${REGION}" in
    us-west1|us-central1|us-east1) ;;
    *) die "region must be us-west1, us-central1, or us-east1 for GCP Always-Free (got '${REGION}'; set TF_VAR_allow_paid_sku=true to override)" ;;
  esac
fi

imp_validate_connect_mode "${CONNECT_MODE}"
imp_validate_semver "${RELEASE_TAG}"
imp_validate_sha256 "${CLOUD_BUNDLE_SHA256}"

imp_resolve_tailscale "${CONNECT_MODE}" "${TS_KEY_FILE}" "${DESTROY}" "${AUTO_APPROVE}" "${DRY_RUN}"
EFF_CONNECT_MODE="${IMP_RESOLVED_CONNECT_MODE}"
TS_KEY="${IMP_RESOLVED_TS_KEY}"
unset IMP_RESOLVED_TS_KEY

DB_URL=""
if [[ "${POSTGRES_MODE}" == "external" ]]; then
  DB_URL="${DATABASE_URL:-}"
  if [[ -n "${DB_URL_FILE}" ]]; then
    raw_db="$(imp_read_strict_secret_file "${DB_URL_FILE}")"
    DB_URL="$(printf '%s\n' "${raw_db}" | python3 -B -c '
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
  elif [[ -z "${DB_URL}" && "${DESTROY}" -eq 0 && "${DRY_RUN}" -eq 0 ]] && imp_has_tty; then
    imp_prompt_secret 'External DATABASE_URL (postgres://...?sslmode=verify-full): ' DB_URL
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
    if [[ "${DRY_RUN}" -eq 0 || -n "${TF_VAR_database_url}" ]]; then
      validate_database_url
    fi
  elif [[ -z "${TF_VAR_database_url}" ]]; then
    export TF_VAR_postgres_mode="local"
  fi
fi

if [[ "${DESTROY}" -eq 0 ]]; then
  if [[ ( -n "${BILLING_ACCOUNT_ID}" && -z "${BUDGET_ALERT_EMAIL}" ) || ( -z "${BILLING_ACCOUNT_ID}" && -n "${BUDGET_ALERT_EMAIL}" ) ]]; then
    die "--billing-account and --budget-email must be provided together"
  fi
fi

STATE_HOME="${SCRIPT_DIR}"
TF_STATE_ARGS=()
if [[ -n "${STATE_DIR}" ]]; then
  [[ "${PROJECT_ID}" =~ ^[a-z][a-z0-9-]{4,28}[a-z0-9]$ ]] \
    || die "invalid GCP project ID for --state-dir: ${PROJECT_ID}"
  [[ "${INSTANCE_NAME}" =~ ^[a-z]([a-z0-9-]{0,61}[a-z0-9])?$ ]] \
    || die "invalid GCP instance name for --state-dir: ${INSTANCE_NAME}"
  STATE_HOME="${STATE_DIR}/${PROJECT_ID}-${INSTANCE_NAME}"
  mkdir -p "${STATE_HOME}"
  chmod 0700 "${STATE_HOME}"
  TF_STATE_ARGS=("-state=${STATE_HOME}/terraform.tfstate")
fi

if [[ "${DESTROY}" -eq 1 && "${DRY_RUN}" -eq 1 ]]; then
  printf '[imp-gcp] dry-run: would destroy %s in project=%s region=%s (retain_storage=%s, state=%s/terraform.tfstate)\n' \
    "${INSTANCE_NAME}" "${PROJECT_ID}" "${REGION}" "${RETAIN_STORAGE}" "${STATE_HOME}"
  exit 0
fi

# Resolve and Ed25519-verify the target release BEFORE enabling APIs or running
# terraform apply so an unprovisioned key or missing/unsigned release fails fast
# instead of creating a VM that dies in stage0 and timing out after 10 minutes.
if [[ "${DESTROY}" -eq 0 ]]; then
  PREFLIGHT_WORK="$(mktemp -d)"
  trap '[[ -n "${PREFLIGHT_WORK:-}" ]] && rm -rf "${PREFLIGHT_WORK}"' EXIT
  imp_preflight_signed_release \
    "${PREFLIGHT_WORK}" "${RELEASE_BASE_URL}" "${SIGNING_PUBKEY}" \
    "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}"
  RELEASE_TAG="${IMP_RESOLVED_RELEASE_TAG}"
  CLOUD_BUNDLE_SHA256="${IMP_RESOLVED_BUNDLE_SHA256}"
  export TF_VAR_release_tag="${RELEASE_TAG}"
  export TF_VAR_cloud_bundle_sha256="${CLOUD_BUNDLE_SHA256}"
fi

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[imp-gcp] dry-run OK: release=%s bundle_sha256=%s project=%s name=%s region=%s postgres=%s connect=%s retain_storage=%s state=%s/terraform.tfstate\n' \
    "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}" "${PROJECT_ID}" "${INSTANCE_NAME}" \
    "${REGION}" "${POSTGRES_MODE}" "${EFF_CONNECT_MODE}" "${RETAIN_STORAGE}" "${STATE_HOME}"
  exit 0
fi

if [[ "${DESTROY}" -eq 1 ]]; then
  imp_confirm_destroy \
    "GCP Impromptu deployment ${INSTANCE_NAME} (project=${PROJECT_ID}, region=${REGION}, retain_storage=${RETAIN_STORAGE})" \
    "${AUTO_APPROVE}"
elif [[ "${AUTO_APPROVE}" -eq 0 ]] && ! imp_has_tty; then
  die "refusing non-interactive deploy without --yes (pass --yes or run from an interactive terminal)"
fi

cd "${SCRIPT_DIR}"
TF_ARGS=()
if [[ "${AUTO_APPROVE}" -eq 1 ]]; then
  TF_ARGS+=(-auto-approve)
fi

terraform init -input=false
if [[ "${DESTROY}" -eq 1 ]]; then
  if [[ "${RETAIN_STORAGE}" == "false" ]]; then
    # `terraform destroy` does not update boot_disk.auto_delete on an existing
    # VM before deleting it; flip auto-delete first so the 30 GB disk is not
    # left orphaned when the VM was originally created with retention enabled.
    DESTROY_VM="$(terraform output ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} -raw instance_name 2>/dev/null || true)"
    DESTROY_ZONE="$(terraform output ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} -raw zone 2>/dev/null || true)"
    DISKS_JSON=""
    if [[ -n "${DESTROY_VM}" && -n "${DESTROY_ZONE}" ]] \
      && DISKS_JSON="$(gcloud compute instances describe "${DESTROY_VM}" \
           --project="${PROJECT_ID}" --zone="${DESTROY_ZONE}" \
           --format='json(disks)' 2>/dev/null)"; then
      BOOT_DEV="$(printf '%s' "${DISKS_JSON}" | python3 -B -c '
import json, sys
raw = sys.stdin.read().strip()
if raw:
  for d in json.loads(raw).get("disks") or []:
    if d.get("boot") and d.get("deviceName"):
      print(d["deviceName"])
      break
' 2>/dev/null || true)"
      if [[ -n "${BOOT_DEV}" ]]; then
        DISK_FLAG=(--device-name="${BOOT_DEV}")
      else
        DISK_FLAG=(--disk="${DESTROY_VM}")
      fi
      gcloud compute instances set-disk-auto-delete "${DESTROY_VM}" \
        --auto-delete "${DISK_FLAG[@]}" \
        --project="${PROJECT_ID}" --zone="${DESTROY_ZONE}" --quiet
    fi
  fi
  terraform destroy -input=false -auto-approve ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"}
  chmod 0600 "${STATE_HOME}"/terraform.tfstate* 2>/dev/null || true
  exit 0
fi

APIS=(compute.googleapis.com iam.googleapis.com)
if [[ -n "${BILLING_ACCOUNT_ID}" && -n "${BUDGET_ALERT_EMAIL}" ]]; then
  APIS+=(billingbudgets.googleapis.com monitoring.googleapis.com cloudresourcemanager.googleapis.com)
fi
gcloud services enable "${APIS[@]}" --project="${PROJECT_ID}" --quiet

if [[ "${AUTO_APPROVE}" -eq 0 && ! -t 0 ]]; then
  terraform apply -input=false ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} < /dev/tty
else
  terraform apply -input=false ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} ${TF_ARGS[@]+"${TF_ARGS[@]}"}
fi
chmod 0600 "${STATE_HOME}"/terraform.tfstate* 2>/dev/null || true

EFF_ZONE="$(terraform output ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} -raw zone)"
VM_NAME="$(terraform output ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} -raw instance_name)"
CONNECT_MODE="$(terraform output ${TF_STATE_ARGS[@]+"${TF_STATE_ARGS[@]}"} -raw connect_mode)"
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
