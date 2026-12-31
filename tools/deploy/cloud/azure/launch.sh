#!/usr/bin/env bash
# Azure Free Tier launcher for Impromptu (ARM, zero Portal/S3).
# Downloads and Ed25519-verifies azuredeploy.json from the signed GitHub
# release, then deploys directly via `az deployment group create --template-file`.
# Never passes secrets (TAILSCALE_AUTH_KEY, IMP_DB_PASSWORD) in argv.
set -euo pipefail
set +x
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export IMP_LOG_PREFIX="imp-azure"
# shellcheck source=../lib.sh disable=SC1091
source "${SCRIPT_DIR}/../lib.sh"

REGION="${IMP_AZURE_REGION:-eastus}"
RESOURCE_GROUP="${IMP_AZURE_RESOURCE_GROUP:-impromptu-rg}"
VM_NAME="${IMP_INSTANCE_NAME:-impromptu}"
INSTANCE_TYPE="${IMP_INSTANCE_TYPE:-Standard_B1s}"
POSTGRES_MODE="${IMP_POSTGRES_MODE:-local}"
FLEX_NET_MODE="${IMP_AZURE_FLEXIBLE_NETWORK_MODE:-vm-ip-only}"
CONNECT_MODE="${IMP_CONNECT_MODE:-}"
DB_PASS_FILE="${IMP_DB_PASSWORD_FILE:-}"
TS_KEY_FILE="${IMP_TAILSCALE_AUTH_KEY_FILE:-}"
TS_HOSTNAME="${IMP_TAILSCALE_HOSTNAME:-imp}"
TS_OWNER_LOGIN="${IMP_TAILSCALE_OWNER_LOGIN:-}"
DOMAIN_NAME="${IMP_DOMAIN_NAME:-}"
BUDGET_ALERT_EMAIL="${IMP_BUDGET_ALERT_EMAIL:-}"
RELEASE_TAG="${IMP_RELEASE_TAG:-}"
CLOUD_BUNDLE_SHA256="${IMP_CLOUD_BUNDLE_SHA256:-}"
RELEASE_BASE_URL="${IMP_RELEASE_BASE_URL:-https://github.com/danielsuo/impromptu/releases}"
SIGNING_PUBKEY="${IMP_SIGNING_PUBKEY:-${SCRIPT_DIR}/../release-signing-key.pub}"
RETAIN_STORAGE="${IMP_RETAIN_STORAGE:-true}"
AUTO_APPROVE=0
DESTROY=0
DRY_RUN=0

usage() {
  cat <<'EOF'
Usage: ./launch.sh [OPTIONS]

Options:
  --region <LOCATION>       Azure region (default: eastus)
  --resource-group <RG>     Azure resource group name (default: impromptu-rg)
  --name <NAME>             VM name, 2-30 chars (default: impromptu)
  --instance-type <SKU>     Standard_B1s | Standard_B2pts_v2 | Standard_B2ats_v2
                            (default: Standard_B1s)
  --postgres-mode <MODE>    local | flexible (default: local)
  --flexible-network <M>    vm-ip-only | private-vnet (default: vm-ip-only)
  --connect-mode <MODE>     tailscale | pairing (default: auto from auth key)
  --tailscale-key-file <P>  0600/0400 file holding one-off Tailscale auth key
  --tailscale-hostname <H>  MagicDNS hostname label (default: imp)
  --tailscale-owner <LOGIN> Optional exact tailnet owner login pin
  --db-password-file <P>    Optional 0600/0400 file for initial Flexible PG
                            password (auto-generated CSPRNG; rotated on boot)
  --domain <HOST>           Optional custom domain for Mode B Auto-TLS
  --budget-email <EMAIL>    Optional email for $1.00/mo budget alert (80/100%)
  --release-tag <TAG>       Optional release tag override (default: latest signed)
  --cloud-bundle-sha256 <H> Optional cloud-init.bundle.json SHA-256 override
  --no-retain-storage       Set osDiskDeleteOption=Delete (when deleting VM only)
  --dry-run                 Verify signed release & inputs without mutating Azure
  --destroy                 Delete the Azure resource group and wait
  -y, --yes                 Skip interactive confirmation prompts
  -h, --help                Show this help

Secrets are NEVER accepted on argv. Supply TAILSCALE_AUTH_KEY / IMP_DB_PASSWORD
via a 0600 file, environment variable, or silent interactive TTY prompt.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --region) imp_require_arg $# "${2:-}" "$1"; REGION="$2"; shift 2 ;;
    --resource-group) imp_require_arg $# "${2:-}" "$1"; RESOURCE_GROUP="$2"; shift 2 ;;
    --name) imp_require_arg $# "${2:-}" "$1"; VM_NAME="$2"; shift 2 ;;
    --instance-type) imp_require_arg $# "${2:-}" "$1"; INSTANCE_TYPE="$2"; shift 2 ;;
    --postgres-mode) imp_require_arg $# "${2:-}" "$1"; POSTGRES_MODE="$2"; shift 2 ;;
    --flexible-network) imp_require_arg $# "${2:-}" "$1"; FLEX_NET_MODE="$2"; shift 2 ;;
    --connect-mode) imp_require_arg $# "${2:-}" "$1"; CONNECT_MODE="$2"; shift 2 ;;
    --tailscale-key-file) imp_require_arg $# "${2:-}" "$1"; TS_KEY_FILE="$2"; shift 2 ;;
    --tailscale-hostname) imp_require_arg $# "${2:-}" "$1"; TS_HOSTNAME="$2"; shift 2 ;;
    --tailscale-owner) imp_require_arg $# "${2:-}" "$1"; TS_OWNER_LOGIN="$2"; shift 2 ;;
    --db-password-file) imp_require_arg $# "${2:-}" "$1"; DB_PASS_FILE="$2"; shift 2 ;;
    --domain) imp_require_arg $# "${2:-}" "$1"; DOMAIN_NAME="$2"; shift 2 ;;
    --budget-email) imp_require_arg $# "${2:-}" "$1"; BUDGET_ALERT_EMAIL="$2"; shift 2 ;;
    --release-tag) imp_require_arg $# "${2:-}" "$1"; RELEASE_TAG="$2"; shift 2 ;;
    --cloud-bundle-sha256) imp_require_arg $# "${2:-}" "$1"; CLOUD_BUNDLE_SHA256="$2"; shift 2 ;;
    --no-retain-storage) RETAIN_STORAGE="false"; shift ;;
    --dry-run) DRY_RUN=1; shift ;;
    --destroy) DESTROY=1; shift ;;
    -y|--yes) AUTO_APPROVE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    --tailscale-auth-key|--tailscale-auth-key=*|--db-password|--db-password=*|--postgres-admin-password|--postgres-admin-password=*|--database-url|--database-url=*)
      imp_refuse_secret_arg "$1"
      ;;
    *) imp_die "unknown option: $1" ;;
  esac
done

command -v az >/dev/null 2>&1 || imp_die "az CLI is required (https://learn.microsoft.com/cli/azure/install-azure-cli)"
command -v python3 >/dev/null 2>&1 || imp_die "python3 is required"

[[ "${REGION}" =~ ^[a-z][a-z0-9]{1,31}$ ]] || imp_die "invalid Azure region: ${REGION}"
[[ "${RESOURCE_GROUP}" =~ ^[A-Za-z0-9._()-]{1,90}$ && "${RESOURCE_GROUP}" != *. ]] \
  || imp_die "invalid Azure resource group name: ${RESOURCE_GROUP}"
[[ "${VM_NAME}" =~ ^[a-z][a-z0-9-]{0,28}[a-z0-9]$ ]] \
  || imp_die "invalid Azure VM name (expected 2-30 lowercase letters, digits, hyphens): ${VM_NAME}"
case "${INSTANCE_TYPE}" in
  Standard_B1s|Standard_B2pts_v2|Standard_B2ats_v2) ;;
  *) imp_die "--instance-type must be Standard_B1s, Standard_B2pts_v2, or Standard_B2ats_v2 (got '${INSTANCE_TYPE}')" ;;
esac
case "${POSTGRES_MODE}" in
  local|flexible) ;;
  *) imp_die "--postgres-mode must be 'local' or 'flexible' (got '${POSTGRES_MODE}')" ;;
esac
case "${FLEX_NET_MODE}" in
  vm-ip-only|private-vnet) ;;
  *) imp_die "--flexible-network must be 'vm-ip-only' or 'private-vnet' (got '${FLEX_NET_MODE}')" ;;
esac
case "${RETAIN_STORAGE}" in
  true) OS_DISK_DELETE="Detach" ;;
  false) OS_DISK_DELETE="Delete" ;;
  *) imp_die "IMP_RETAIN_STORAGE must be 'true' or 'false' (got '${RETAIN_STORAGE}')" ;;
esac
imp_validate_connect_mode "${CONNECT_MODE}"
imp_validate_semver "${RELEASE_TAG}"
imp_validate_sha256 "${CLOUD_BUNDLE_SHA256}"

if [[ "${DESTROY}" -eq 1 ]]; then
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[imp-azure] dry-run: would delete resource group %s\n' "${RESOURCE_GROUP}"
    exit 0
  fi
  imp_confirm_destroy \
    "Azure resource group ${RESOURCE_GROUP} (ALL resources including OS disk and any Flexible Server)" \
    "${AUTO_APPROVE}"
  az group delete --name "${RESOURCE_GROUP}" --yes --output none
  printf '[imp-azure] Deleted resource group %s.\n' "${RESOURCE_GROUP}"
  exit 0
fi

imp_resolve_tailscale "${CONNECT_MODE}" "${TS_KEY_FILE}" 0 "${AUTO_APPROVE}" "${DRY_RUN}"
EFF_CONNECT_MODE="${IMP_RESOLVED_CONNECT_MODE}"
TS_KEY="${IMP_RESOLVED_TS_KEY}"
unset IMP_RESOLVED_TS_KEY

DB_PASS=""
DB_PASS_EXPLICIT=0
if [[ "${POSTGRES_MODE}" == "flexible" ]]; then
  if [[ -n "${DB_PASS_FILE}" ]]; then
    DB_PASS="$(imp_read_strict_secret_file "${DB_PASS_FILE}" | tr -d '\r\n')"
    DB_PASS_EXPLICIT=1
  elif [[ -n "${IMP_DB_PASSWORD:-}" ]]; then
    DB_PASS="${IMP_DB_PASSWORD}"
    DB_PASS_EXPLICIT=1
  else
    DB_PASS="$(imp_gen_db_password)"
  fi
  IMP_CHECK_PW="${DB_PASS}" python3 -B -c '
import os, re, sys
pw = os.environ["IMP_CHECK_PW"]
sys.exit(0 if re.fullmatch(r"[^ \t\r\n]{16,128}", pw) else 1)
' || imp_die "Flexible PG password must be 16-128 non-whitespace chars"
fi

WORK="$(mktemp -d)"
cleanup() {
  imp_shred_file "${WORK}/arm-params.json"
  imp_shred_file "${WORK}/az-url.raw"
  rm -rf "${WORK}"
}
trap cleanup EXIT

imp_preflight_signed_release \
  "${WORK}" "${RELEASE_BASE_URL}" "${SIGNING_PUBKEY}" \
  "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}" "azuredeploy.json"
RELEASE_TAG="${IMP_RESOLVED_RELEASE_TAG}"
CLOUD_BUNDLE_SHA256="${IMP_RESOLVED_BUNDLE_SHA256}"

TPL_FILE="${WORK}/azuredeploy.json"
PARAMS_FILE="${WORK}/arm-params.json"
IMP_P_LOC="${REGION}" \
IMP_P_VM="${VM_NAME}" \
IMP_P_SKU="${INSTANCE_TYPE}" \
IMP_P_DISK_DEL="${OS_DISK_DELETE}" \
IMP_P_PG="${POSTGRES_MODE}" \
IMP_P_NET="${FLEX_NET_MODE}" \
IMP_P_DB="${DB_PASS}" \
IMP_P_TS="${TS_KEY}" \
IMP_P_HOST="${TS_HOSTNAME}" \
IMP_P_OWNER="${TS_OWNER_LOGIN}" \
IMP_P_DOMAIN="${DOMAIN_NAME}" \
IMP_P_EMAIL="${BUDGET_ALERT_EMAIL}" \
python3 -B - "${PARAMS_FILE}" <<'PY'
import json, os, pathlib, sys
doc = {
    "$schema": "https://schema.management.azure.com/schemas/2019-04-01/deploymentParameters.json#",
    "contentVersion": "1.0.0.0",
    "parameters": {
        "location": {"value": os.environ["IMP_P_LOC"]},
        "vmName": {"value": os.environ["IMP_P_VM"]},
        "vmSize": {"value": os.environ["IMP_P_SKU"]},
        "osDiskSizeGB": {"value": 64},
        "osDiskStorageAccountType": {"value": "Premium_LRS"},
        "osDiskDeleteOption": {"value": os.environ["IMP_P_DISK_DEL"]},
        "postgresMode": {"value": os.environ["IMP_P_PG"]},
        "flexibleNetworkMode": {"value": os.environ["IMP_P_NET"]},
        "postgresAdminPassword": {"value": os.environ["IMP_P_DB"]},
        "tailscaleAuthKey": {"value": os.environ["IMP_P_TS"]},
        "tailscaleHostname": {"value": os.environ["IMP_P_HOST"]},
        "tailscaleOwnerLogin": {"value": os.environ["IMP_P_OWNER"]},
        "domainName": {"value": os.environ["IMP_P_DOMAIN"]},
        "budgetAlertEmail": {"value": os.environ["IMP_P_EMAIL"]},
    },
}
p = pathlib.Path(sys.argv[1])
p.write_text(json.dumps(doc), encoding="utf-8")
p.chmod(0o600)
PY
unset TS_KEY DB_PASS

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[imp-azure] dry-run OK: release=%s bundle_sha256=%s resource_group=%s vm=%s region=%s instance_type=%s postgres=%s connect=%s os_disk_delete=%s\n' \
    "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}" "${RESOURCE_GROUP}" \
    "${VM_NAME}" "${REGION}" "${INSTANCE_TYPE}" \
    "${POSTGRES_MODE}" "${EFF_CONNECT_MODE}" "${OS_DISK_DELETE}"
  exit 0
fi

# Guard against overwriting an existing deployment: Azure VM osProfile.customData
# is immutable (PropertyChangeNotAllowed), and in flexible mode pgServer is
# updated BEFORE the VM, so a fresh random password would lock out the live VM.
if [[ "$(az group exists --name "${RESOURCE_GROUP}" --output tsv 2>/dev/null || true)" == "true" ]]; then
  EXISTING_VM="$(az vm show \
    --resource-group "${RESOURCE_GROUP}" --name "${VM_NAME}" \
    --query name --output tsv 2>/dev/null || true)"
  if [[ -n "${EXISTING_VM}" ]]; then
    imp_die "VM '${VM_NAME}' already exists in resource group '${RESOURCE_GROUP}' (Azure osProfile.customData is immutable and re-deploying can overwrite managed Postgres credentials); upgrade in place with 'imp upgrade' or tear down first with --destroy"
  fi
  if [[ "${POSTGRES_MODE}" == "flexible" && "${DB_PASS_EXPLICIT}" -eq 0 ]]; then
    EXISTING_PG="$(az postgres flexible-server list \
      --resource-group "${RESOURCE_GROUP}" \
      --query "[?starts_with(name, 'imp-pg-')].name | [0]" \
      --output tsv 2>/dev/null || true)"
    if [[ -n "${EXISTING_PG}" ]]; then
      imp_die "Flexible Server '${EXISTING_PG}' already exists in resource group '${RESOURCE_GROUP}'; refusing to overwrite its password with a generated value (pass --db-password-file / IMP_DB_PASSWORD or tear down first with --destroy)"
    fi
  fi
fi

printf '[imp-azure] Deploying %s in %s (%s, %s, postgres=%s, connect=%s, %s)...\n' \
  "${VM_NAME}" "${RESOURCE_GROUP}" "${RELEASE_TAG}" "${INSTANCE_TYPE}" \
  "${POSTGRES_MODE}" "${EFF_CONNECT_MODE}" "${REGION}"

az group create --name "${RESOURCE_GROUP}" --location "${REGION}" --output none
az deployment group create \
  --resource-group "${RESOURCE_GROUP}" \
  --name "${VM_NAME}" \
  --template-file "${TPL_FILE}" \
  --parameters "@${PARAMS_FILE}" \
  --output none

printf '[imp-azure] Waiting for %s (%s) to finish bootstrap and reach /readyz...\n' \
  "${VM_NAME}" "${EFF_CONNECT_MODE}"
READY_URL=""
if [[ "${EFF_CONNECT_MODE}" == "pairing" ]]; then
  for _ in $(seq 1 60); do
    az vm run-command invoke \
      --resource-group "${RESOURCE_GROUP}" --name "${VM_NAME}" \
      --command-id RunShellScript \
      --scripts 'if [ -s /run/impromptu-pairing/pairing_url ]; then cat /run/impromptu-pairing/pairing_url && shred -u /run/impromptu-pairing/pairing_url; fi' \
      --query 'value[0].message' --output tsv > "${WORK}/az-url.raw" 2>/dev/null || true
    READY_URL="$(grep -oE 'https://[^[:space:]]+\?pair=[A-Za-z0-9_-]{43}' "${WORK}/az-url.raw" | head -n 1 || true)"
    [[ -n "${READY_URL}" ]] && break
    sleep 10
  done
else
  for _ in $(seq 1 60); do
    az vm run-command invoke \
      --resource-group "${RESOURCE_GROUP}" --name "${VM_NAME}" \
      --command-id RunShellScript \
      --scripts 'curl -fsS --max-time 3 http://127.0.0.1:7700/readyz >/dev/null && tailscale serve status --json | python3 -c "import json,sys; sys.exit(0 if (json.load(sys.stdin).get(\"Web\") or {}) else 1)" && tailscale status --json | python3 -c "import json,sys; d=json.load(sys.stdin); n=(d.get(\"Self\",{}).get(\"DNSName\") or \"\").rstrip(\".\"); print(\"https://\"+n) if d.get(\"BackendState\")==\"Running\" and n.endswith(\".ts.net\") else None"' \
      --query 'value[0].message' --output tsv > "${WORK}/az-url.raw" 2>/dev/null || true
    READY_URL="$(grep -oE 'https://[a-z0-9][a-z0-9.-]*\.ts\.net' "${WORK}/az-url.raw" | head -n 1 || true)"
    [[ -n "${READY_URL}" ]] && break
    sleep 10
  done
fi

if [[ "${READY_URL}" != https://* ]]; then
  imp_die "timed out waiting for ${VM_NAME} (${EFF_CONNECT_MODE}) ready URL; inspect VM boot diagnostics in ${RESOURCE_GROUP}"
fi

printf '\n[imp-azure] Impromptu is ready (%s, postgres=%s):\n  %s\n\n' \
  "${EFF_CONNECT_MODE}" "${POSTGRES_MODE}" "${READY_URL}"
unset READY_URL

if [[ "${EFF_CONNECT_MODE}" == "pairing" ]]; then
  printf '[imp-azure] One-time pairing link expires in 15 minutes (on-VM tmpfs copy shredded).\n'
fi
