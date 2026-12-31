#!/usr/bin/env bash
# Idempotent AWS Free Tier launcher for Impromptu (CloudFormation, zero S3).
# Downloads and Ed25519-verifies cloudformation.yaml from the signed GitHub
# release, then deploys directly via `aws cloudformation deploy --template-file`.
# Never passes secrets (TAILSCALE_AUTH_KEY, IMP_DB_PASSWORD) in argv.
set -euo pipefail
set +x
umask 077

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
export IMP_LOG_PREFIX="imp-aws"
# shellcheck source=../lib.sh disable=SC1091
source "${SCRIPT_DIR}/../lib.sh"

REGION="${IMP_AWS_REGION:-${AWS_REGION:-${AWS_DEFAULT_REGION:-us-east-1}}}"
STACK_NAME="${IMP_STACK_NAME:-impromptu}"
INSTANCE_TYPE="${IMP_INSTANCE_TYPE:-t3.micro}"
POSTGRES_MODE="${IMP_POSTGRES_MODE:-local}"
RDS_INSTANCE_CLASS="${IMP_RDS_INSTANCE_CLASS:-db.t4g.micro}"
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
  --region <REGION>         AWS region (default: us-east-1)
  --name, --stack-name <N>  CloudFormation stack name (default: impromptu)
  --instance-type <SKU>     t3.micro | t2.micro | t4g.micro (default: t3.micro)
  --postgres-mode <MODE>    local | rds (default: local)
  --rds-class <SKU>         db.t4g.micro | db.t3.micro (default: db.t4g.micro)
  --connect-mode <MODE>     tailscale | pairing (default: auto from auth key)
  --tailscale-key-file <P>  0600/0400 file holding one-off Tailscale auth key
  --tailscale-hostname <H>  MagicDNS hostname label (default: imp)
  --tailscale-owner <LOGIN> Optional exact tailnet owner login pin
  --db-password-file <P>    Optional 0600/0400 file for initial RDS password
                            (auto-generated CSPRNG if omitted; rotated on boot)
  --domain <HOST>           Optional custom domain for Mode B Auto-TLS
  --budget-email <EMAIL>    Optional email for $1.00/mo budget alert (80/100%)
  --release-tag <TAG>       Optional release tag override (default: latest signed)
  --cloud-bundle-sha256 <H> Optional cloud-init.bundle.json SHA-256 override
  --no-retain-storage       Delete root EBS volume & skip final RDS snapshot
  --dry-run                 Verify signed release & inputs without mutating AWS
  --destroy                 Delete the CloudFormation stack and wait
  -y, --yes                 Skip interactive confirmation prompts
  -h, --help                Show this help

Requires AWS CLI v2 (for `--parameter-overrides file://` JSON input).
Secrets are NEVER accepted on argv. Supply TAILSCALE_AUTH_KEY / IMP_DB_PASSWORD
via a 0600 file, environment variable, or silent interactive TTY prompt.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --region) imp_require_arg $# "${2:-}" "$1"; REGION="$2"; shift 2 ;;
    --name|--stack-name) imp_require_arg $# "${2:-}" "$1"; STACK_NAME="$2"; shift 2 ;;
    --instance-type) imp_require_arg $# "${2:-}" "$1"; INSTANCE_TYPE="$2"; shift 2 ;;
    --postgres-mode) imp_require_arg $# "${2:-}" "$1"; POSTGRES_MODE="$2"; shift 2 ;;
    --rds-class) imp_require_arg $# "${2:-}" "$1"; RDS_INSTANCE_CLASS="$2"; shift 2 ;;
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
    --tailscale-auth-key|--tailscale-auth-key=*|--db-password|--db-password=*|--rds-master-password|--rds-master-password=*|--database-url|--database-url=*)
      imp_refuse_secret_arg "$1"
      ;;
    *) imp_die "unknown option: $1" ;;
  esac
done

command -v aws >/dev/null 2>&1 || imp_die "aws CLI v2 is required (https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html)"
command -v python3 >/dev/null 2>&1 || imp_die "python3 is required"

AWS_VER="$(aws --version 2>&1 || true)"
[[ "${AWS_VER}" == aws-cli/2.* ]] \
  || imp_die "AWS CLI v2 is required for secret-free --parameter-overrides file:// (got '${AWS_VER:-unknown}')"

[[ "${REGION}" =~ ^[a-z]{2}-[a-z]+-[0-9]+$ ]] || imp_die "invalid AWS region: ${REGION}"
[[ "${STACK_NAME}" =~ ^[A-Za-z][A-Za-z0-9-]{0,127}$ ]] || imp_die "invalid CloudFormation stack name: ${STACK_NAME}"
case "${INSTANCE_TYPE}" in
  t3.micro|t2.micro|t4g.micro) ;;
  *) imp_die "--instance-type must be t3.micro, t2.micro, or t4g.micro (got '${INSTANCE_TYPE}')" ;;
esac
case "${POSTGRES_MODE}" in
  local|rds) ;;
  *) imp_die "--postgres-mode must be 'local' or 'rds' (got '${POSTGRES_MODE}')" ;;
esac
case "${RDS_INSTANCE_CLASS}" in
  db.t4g.micro|db.t3.micro) ;;
  *) imp_die "--rds-class must be db.t4g.micro or db.t3.micro (got '${RDS_INSTANCE_CLASS}')" ;;
esac
case "${RETAIN_STORAGE}" in
  true|false) ;;
  *) imp_die "IMP_RETAIN_STORAGE must be 'true' or 'false' (got '${RETAIN_STORAGE}')" ;;
esac
imp_validate_connect_mode "${CONNECT_MODE}"
imp_validate_semver "${RELEASE_TAG}"
imp_validate_sha256 "${CLOUD_BUNDLE_SHA256}"

if [[ "${DESTROY}" -eq 1 ]]; then
  if [[ "${DRY_RUN}" -eq 1 ]]; then
    printf '[imp-aws] dry-run: would delete stack %s in %s (retain_storage=%s)\n' \
      "${STACK_NAME}" "${REGION}" "${RETAIN_STORAGE}"
    exit 0
  fi
  imp_confirm_destroy "AWS CloudFormation stack ${STACK_NAME} (${REGION})" "${AUTO_APPROVE}"
  if [[ "${RETAIN_STORAGE}" == "false" ]]; then
    # Flip root EBS DeleteOnTermination=true and drop any retained RDS instance
    # without a final snapshot before delete-stack (avoids orphaned storage and
    # avoids spinning up a replacement RDS resource via update-stack).
    INST_ID="$(aws cloudformation describe-stack-resource \
      --region "${REGION}" --stack-name "${STACK_NAME}" \
      --logical-resource-id ImpInstance \
      --query 'StackResourceDetail.PhysicalResourceId' \
      --output text 2>/dev/null || true)"
    if [[ -n "${INST_ID}" && "${INST_ID}" != "None" ]]; then
      INST_STATE="$(aws ec2 describe-instances \
        --region "${REGION}" --instance-ids "${INST_ID}" \
        --query 'Reservations[0].Instances[0].State.Name' \
        --output text 2>/dev/null || true)"
      case "${INST_STATE}" in
        ""|None|terminated|shutting-down) ;;
        *)
          aws ec2 modify-instance-attribute \
            --region "${REGION}" --instance-id "${INST_ID}" \
            --block-device-mappings '[{"DeviceName":"/dev/sda1","Ebs":{"DeleteOnTermination":true}}]'
          ;;
      esac
    fi
    RDS_ID="$(aws cloudformation describe-stack-resource \
      --region "${REGION}" --stack-name "${STACK_NAME}" \
      --logical-resource-id ImpRdsInstanceRetain \
      --query 'StackResourceDetail.PhysicalResourceId' \
      --output text 2>/dev/null || true)"
    if [[ -n "${RDS_ID}" && "${RDS_ID}" != "None" ]]; then
      RDS_STATE="$(aws rds describe-db-instances \
        --region "${REGION}" --db-instance-identifier "${RDS_ID}" \
        --query 'DBInstances[0].DBInstanceStatus' \
        --output text 2>/dev/null || true)"
      case "${RDS_STATE}" in
        ""|None) ;;
        deleting)
          aws rds wait db-instance-deleted \
            --region "${REGION}" --db-instance-identifier "${RDS_ID}"
          ;;
        *)
          aws rds delete-db-instance \
            --region "${REGION}" --db-instance-identifier "${RDS_ID}" \
            --skip-final-snapshot --delete-automated-backups >/dev/null
          aws rds wait db-instance-deleted \
            --region "${REGION}" --db-instance-identifier "${RDS_ID}"
          ;;
      esac
    fi
  fi
  aws cloudformation delete-stack --region "${REGION}" --stack-name "${STACK_NAME}"
  aws cloudformation wait stack-delete-complete --region "${REGION}" --stack-name "${STACK_NAME}"
  printf '[imp-aws] Deleted stack %s (%s).\n' "${STACK_NAME}" "${REGION}"
  exit 0
fi

imp_resolve_tailscale "${CONNECT_MODE}" "${TS_KEY_FILE}" 0 "${AUTO_APPROVE}" "${DRY_RUN}"
EFF_CONNECT_MODE="${IMP_RESOLVED_CONNECT_MODE}"
TS_KEY="${IMP_RESOLVED_TS_KEY}"
unset IMP_RESOLVED_TS_KEY

DB_PASS=""
OMIT_DB_PASS=0
if [[ "${POSTGRES_MODE}" == "rds" ]]; then
  if [[ -n "${DB_PASS_FILE}" ]]; then
    DB_PASS="$(imp_read_strict_secret_file "${DB_PASS_FILE}" | tr -d '\r\n')"
  elif [[ -n "${IMP_DB_PASSWORD:-}" ]]; then
    DB_PASS="${IMP_DB_PASSWORD}"
  else
    # On re-runs against an existing RDS stack, omit RdsMasterPassword so AWS
    # CLI v2 sends UsePreviousValue: True instead of overwriting the live
    # boot-rotated password (and churning EC2 UserData) with a random value.
    if [[ "${DRY_RUN}" -eq 0 ]]; then
      STACK_INFO="$(aws cloudformation describe-stacks \
        --region "${REGION}" --stack-name "${STACK_NAME}" \
        --query "[Stacks[0].StackStatus, Stacks[0].Parameters[?ParameterKey=='PostgresMode'].ParameterValue | [0]]" \
        --output text 2>/dev/null || true)"
      STACK_STATUS=""
      STACK_PG_MODE=""
      IFS=$'\t ' read -r STACK_STATUS STACK_PG_MODE <<< "${STACK_INFO}"
      if [[ -n "${STACK_STATUS}" && "${STACK_STATUS}" != "None" \
            && "${STACK_STATUS}" != "REVIEW_IN_PROGRESS" \
            && "${STACK_STATUS}" != "DELETE_COMPLETE" \
            && "${STACK_PG_MODE}" == "rds" ]]; then
        OMIT_DB_PASS=1
      fi
    fi
    if [[ "${OMIT_DB_PASS}" -eq 0 ]]; then
      DB_PASS="$(imp_gen_db_password)"
    fi
  fi
  if [[ "${OMIT_DB_PASS}" -eq 0 ]]; then
    IMP_CHECK_PW="${DB_PASS}" python3 -B -c '
import os, re, sys
pw = os.environ["IMP_CHECK_PW"]
sys.exit(0 if re.fullmatch(r"[^/@\" \t\r\n]{16,128}", pw) else 1)
' || imp_die "RDS password must be 16-128 chars with no '/', '@', '\"', or whitespace"
  fi
fi

WORK="$(mktemp -d)"
cleanup() {
  imp_shred_file "${WORK}/cfn-params.json"
  rm -rf "${WORK}"
}
trap cleanup EXIT

imp_preflight_signed_release \
  "${WORK}" "${RELEASE_BASE_URL}" "${SIGNING_PUBKEY}" \
  "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}" "cloudformation.yaml"
RELEASE_TAG="${IMP_RESOLVED_RELEASE_TAG}"
CLOUD_BUNDLE_SHA256="${IMP_RESOLVED_BUNDLE_SHA256}"

TPL_FILE="${WORK}/cloudformation.yaml"
TPL_BYTES="$(wc -c < "${TPL_FILE}" | tr -d '[:space:]')"
[[ "${TPL_BYTES}" -le 51200 ]] \
  || imp_die "verified cloudformation.yaml is ${TPL_BYTES} bytes (exceeds 51200-byte direct --template-file limit)"

PARAMS_FILE="${WORK}/cfn-params.json"
IMP_P_TS="${TS_KEY}" \
IMP_P_DB="${DB_PASS}" \
IMP_P_INST="${INSTANCE_TYPE}" \
IMP_P_PG="${POSTGRES_MODE}" \
IMP_P_RDS="${RDS_INSTANCE_CLASS}" \
IMP_P_HOST="${TS_HOSTNAME}" \
IMP_P_OWNER="${TS_OWNER_LOGIN}" \
IMP_P_DOMAIN="${DOMAIN_NAME}" \
IMP_P_EMAIL="${BUDGET_ALERT_EMAIL}" \
IMP_P_OMIT_DB="${OMIT_DB_PASS}" \
IMP_P_RETAIN="${RETAIN_STORAGE}" \
python3 -B - "${PARAMS_FILE}" <<'PY'
import json, os, pathlib, sys
params = [
    {"ParameterKey": "InstanceType", "ParameterValue": os.environ["IMP_P_INST"]},
    {"ParameterKey": "PostgresMode", "ParameterValue": os.environ["IMP_P_PG"]},
    {"ParameterKey": "RdsInstanceClass", "ParameterValue": os.environ["IMP_P_RDS"]},
    {"ParameterKey": "TailscaleAuthKey", "ParameterValue": os.environ["IMP_P_TS"]},
    {"ParameterKey": "TailscaleHostname", "ParameterValue": os.environ["IMP_P_HOST"]},
    {"ParameterKey": "TailscaleOwnerLogin", "ParameterValue": os.environ["IMP_P_OWNER"]},
    {"ParameterKey": "DomainName", "ParameterValue": os.environ["IMP_P_DOMAIN"]},
    {"ParameterKey": "BudgetAlertEmail", "ParameterValue": os.environ["IMP_P_EMAIL"]},
    {"ParameterKey": "RetainStorageOnDelete", "ParameterValue": os.environ["IMP_P_RETAIN"]},
]
if os.environ["IMP_P_OMIT_DB"] != "1":
  params.insert(3, {"ParameterKey": "RdsMasterPassword", "ParameterValue": os.environ["IMP_P_DB"]})
p = pathlib.Path(sys.argv[1])
p.write_text(json.dumps(params), encoding="utf-8")
p.chmod(0o600)
PY
unset TS_KEY DB_PASS

if [[ "${DRY_RUN}" -eq 1 ]]; then
  printf '[imp-aws] dry-run OK: release=%s bundle_sha256=%s template_bytes=%s stack=%s region=%s instance_type=%s postgres=%s connect=%s retain_storage=%s\n' \
    "${RELEASE_TAG}" "${CLOUD_BUNDLE_SHA256}" "${TPL_BYTES}" \
    "${STACK_NAME}" "${REGION}" "${INSTANCE_TYPE}" \
    "${POSTGRES_MODE}" "${EFF_CONNECT_MODE}" "${RETAIN_STORAGE}"
  exit 0
fi

printf '[imp-aws] Deploying %s (%s, %s, postgres=%s, connect=%s) to %s...\n' \
  "${STACK_NAME}" "${RELEASE_TAG}" "${INSTANCE_TYPE}" \
  "${POSTGRES_MODE}" "${EFF_CONNECT_MODE}" "${REGION}"

aws cloudformation deploy \
  --region "${REGION}" \
  --stack-name "${STACK_NAME}" \
  --template-file "${TPL_FILE}" \
  --parameter-overrides "file://${PARAMS_FILE}" \
  --no-fail-on-empty-changeset

READY_URL="$(aws cloudformation describe-stacks \
  --region "${REGION}" \
  --stack-name "${STACK_NAME}" \
  --query "Stacks[0].Outputs[?OutputKey=='WorkbenchUrl'].OutputValue | [0]" \
  --output text | tr -d '\r\n')"

if [[ "${READY_URL}" != https://* ]]; then
  imp_die "stack deployed but WorkbenchUrl output is missing or non-HTTPS; inspect stack events for ${STACK_NAME}"
fi

printf '\n[imp-aws] Impromptu is ready (%s, postgres=%s):\n  %s\n\n' \
  "${EFF_CONNECT_MODE}" "${POSTGRES_MODE}" "${READY_URL}"
unset READY_URL

if [[ "${EFF_CONNECT_MODE}" == "pairing" ]]; then
  printf '[imp-aws] One-time pairing link expires in 15 minutes.\n'
fi
