#!/usr/bin/env bash
# Tier 1 deterministic cloud template, cloud-init, systemd & workflow verifier
# (specs/cloud.md §7.1, INV-CLOUD-14, INV-CLOUD-15, T-CLOUD-14, T-CLOUD-15).
#
# Runs 100% offline with zero cloud credentials:
#   1. `tools/deploy/cloud/render.py --check` (with PYTHONDONTWRITEBYTECODE=1 so no
#      `__pycache__/*.pyc` pollutes `tools/deploy/cloud/`).
#   2. Deterministic Python/JSON/YAML policy & schema audit:
#      - `tools/deploy/cloud/manifest.json` SHA-256 parity (signing key, bundle,
#        stage0, cloudformation.yaml, azuredeploy.json) & zero `.rs`/`Cargo.toml`
#      - Zero secret parameters, placeholders, or values in deploy script commands
#      - AWS CloudFormation, GCP Terraform HCL, Azure Bicep/ARM
#        schema/policy & 1:1 parameter bijection (zero Cloud Shell / S3 / Portal)
#      - `postgresql-1gib.conf` invariants & `systemd/*.{service,timer}` lint
#      - All 12 rendered `(provider, postgres_mode, connect_mode)` cloud-init
#        configs + `bash -n` on all `launch.sh`/`lib.sh` and extracted shell scripts
#      - `.github/workflows/{cloud-canary,provider-auth-canary,release}.yml`
#        OIDC/teardown/sweeper/budget/SHA-pin/ustar hygiene
#   3. `tools/deploy/cloud/cloud_templates_test.py` (skipped only with `--fast`).
#   4. Optional external CLIs (`cfn-lint`, `terraform`, `az bicep`/`bicep`,
#      `cloud-init`, `shellcheck`) — executed when installed, skipped cleanly
#      with an explicit receipt when absent (or fail-closed with
#      `--require-external`).
#   5. Optional `--self-test`: injects T-CLOUD-15 mutations into an isolated
#      temp copy and asserts each fails closed with file/line diagnostics.
set -euo pipefail
export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
PYTHON_BIN="${PYTHON3_BIN:-python3}"
FAST=0
SKIP_EXTERNAL=0
REQUIRE_EXTERNAL=0
SELF_TEST=0

usage() {
  cat <<'EOF'
Usage: tools/verify/verify_cloud_templates.sh [OPTIONS]

Options:
  --root <dir>         Repository root containing tools/deploy/cloud/ (default: repo root)
  --fast               Skip tools/deploy/cloud/cloud_templates_test.py and external CLIs
                       (runs render.py --check + deterministic schema/SHA-256 audit)
  --skip-external      Skip optional external CLIs (cfn-lint, terraform, bicep,
                       cloud-init, shellcheck)
  --require-external   Fail if any optional external CLI is unavailable
  --self-test          Also run T-CLOUD-15 mutation self-tests in a temp copy
  -h, --help           Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      [[ $# -ge 2 ]] || { echo "error: --root requires a directory" >&2; exit 2; }
      ROOT="$(cd "$2" && pwd)"
      shift 2
      ;;
    --fast)
      FAST=1
      SKIP_EXTERNAL=1
      shift
      ;;
    --skip-external)
      SKIP_EXTERNAL=1
      shift
      ;;
    --require-external)
      REQUIRE_EXTERNAL=1
      shift
      ;;
    --self-test)
      SELF_TEST=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

CLOUD_DIR="${ROOT}/tools/deploy/cloud"
if [[ ! -d "${CLOUD_DIR}" ]]; then
  echo "error: missing ${CLOUD_DIR}" >&2
  exit 1
fi

TMP_BASE="${TEST_TMPDIR:-${SWARM_TMP_ROOT:-${TMPDIR:-/tmp}}}"
mkdir -p "${TMP_BASE}"
WORK_DIR="$(mktemp -d "${TMP_BASE%/}/imp-cloud-tpl.XXXXXX")"
trap 'rm -rf "${WORK_DIR}"' EXIT

run_deterministic_audit() {
  local repo_root="$1"
  local out_dir="$2"
  local cloud_dir="${repo_root}/tools/deploy/cloud"

  local render_rc=0
  "${PYTHON_BIN}" -B "${cloud_dir}/render.py" --cloud-dir "${cloud_dir}" --check || render_rc=$?

  local audit_rc=0
  "${PYTHON_BIN}" -B - "${repo_root}" "${out_dir}" <<'PY' || audit_rc=$?
from __future__ import annotations

import hashlib
import importlib
import importlib.util
import json
import pathlib
import re
import sys
from typing import Any
import urllib.parse

root = pathlib.Path(sys.argv[1]).resolve()
out_dir = pathlib.Path(sys.argv[2]).resolve()
cloud_dir = root / "tools" / "deploy" / "cloud"
wf_dir = root / ".github" / "workflows"
errors: list[str] = []

yaml_mod: Any = (
    importlib.import_module("yaml")
    if importlib.util.find_spec("yaml") is not None
    else None
)


def fail(rel: str, line: int, msg: str) -> None:
  errors.append(f"{rel}:{line}: {msg}")


def find_line(text: str, needle: str) -> int:
  for idx, ln in enumerate(text.splitlines(), 1):
    if needle in ln:
      return idx
  return 1


def sha256_bytes(data: bytes) -> str:
  return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
  return sha256_bytes(path.read_bytes())


# 1. INV-CLOUD-14: zero Rust crates or bytecode caches inside tools/deploy/cloud/.
for p in sorted(cloud_dir.rglob("*")):
  rel = p.relative_to(root).as_posix()
  if p.name == "__pycache__" or p.suffix == ".pyc":
    fail(rel, 1, "unexpected Python bytecode artifact (run with PYTHONDONTWRITEBYTECODE=1)")
  elif p.is_file() and (p.suffix == ".rs" or p.name in ("Cargo.toml", "Cargo.lock")):
    fail(rel, 1, "forbidden Rust source/manifest inside tools/deploy/cloud/ (INV-CLOUD-14)")

# Load render.py (pure stdlib) to obtain canonical bundle bytes & matrix renders.
render_path = cloud_dir / "render.py"
spec = importlib.util.spec_from_file_location("_imp_cloud_render", render_path)
if spec is None or spec.loader is None:
  fail("tools/deploy/cloud/render.py", 1, "unable to load render.py")
  for e in errors:
    print(f"FAIL: {e}", file=sys.stderr)
  sys.exit(1)
render = importlib.util.module_from_spec(spec)
spec.loader.exec_module(render)
outputs, bundle_bytes, max_ud = render.compute_outputs(cloud_dir, None)
if max_ud > render.MAX_AWS_USERDATA_BYTES:
  fail(
      "tools/deploy/cloud/aws/cloudformation.yaml",
      1,
      f"max AWS UserData {max_ud} exceeds {render.MAX_AWS_USERDATA_BYTES} bytes",
  )

# 2. manifest.json SHA-256 parity & secret-free launch URLs.
manifest_rel = "tools/deploy/cloud/manifest.json"
manifest_path = cloud_dir / "manifest.json"
manifest_text = manifest_path.read_text(encoding="utf-8")
manifest = json.loads(manifest_text)

if manifest.get("schema_version") != 1:
  fail(manifest_rel, find_line(manifest_text, "schema_version"), "schema_version must be 1")

signing = manifest.get("signing", {})
artifacts = manifest.get("artifacts", {})
expected_hashes = [
    ("public_key_sha256", signing.get("public_key_sha256"), sha256_file(cloud_dir / "release-signing-key.pub")),
    ("cloud_init_bundle_sha256", artifacts.get("cloud_init_bundle_sha256"), sha256_bytes(bundle_bytes)),
    ("cloud_init_stage0_sha256", artifacts.get("cloud_init_stage0_sha256"), sha256_file(cloud_dir / "cloud-init-stage0.yaml.tmpl")),
    ("cloudformation_sha256", artifacts.get("cloudformation_sha256"), sha256_file(cloud_dir / "aws" / "cloudformation.yaml")),
    ("azuredeploy_sha256", artifacts.get("azuredeploy_sha256"), sha256_file(cloud_dir / "azure" / "azuredeploy.json")),
]
for key, got, want in expected_hashes:
  if got != want:
    fail(manifest_rel, find_line(manifest_text, key), f"{key} mismatch: got {got!r}, expected {want}")

if signing.get("algorithm") != "ed25519" or signing.get("signature_bytes") != 64:
  fail(manifest_rel, find_line(manifest_text, '"signing"'), "signing must be ed25519 with 64-byte signature")

for forbidden_tok in (
    "s3.amazonaws.com",
    "s3_mirror_status",
    "s3_template_bucket",
    "templateURL=",
    "quickcreate",
    "cloudshell",
    "console.aws.amazon.com",
    "console.cloud.google.com",
    "portal.azure.com",
    "createUiDefinition",
):
  if forbidden_tok in manifest_text:
    fail(manifest_rel, find_line(manifest_text, forbidden_tok), f"manifest.json must not contain legacy console/S3 token {forbidden_tok!r} (script-only deploys)")

for removed_rel in ("gcp/cloudshell-tutorial.md", "azure/createUiDefinition.json"):
  if (cloud_dir / removed_rel).exists():
    fail(f"tools/deploy/cloud/{removed_rel}", 1, "legacy console-redirect artifact must stay removed (script-only deploys)")

for req_rel in ("lib.sh", "launch.sh", "aws/launch.sh", "gcp/launch.sh", "azure/launch.sh"):
  if not (cloud_dir / req_rel).is_file():
    fail(f"tools/deploy/cloud/{req_rel}", 1, "missing required cloud deploy script")

expected_script_url = "https://raw.githubusercontent.com/danielsuo/impromptu/main/tools/deploy/cloud/launch.sh"
allowed_placeholders = {"region", "postgres_mode", "instance_type", "connect_mode"}
secret_key_re = re.compile(
    r"(?:auth[_-]?key|api[_-]?key|secret|password|passwd|pwd|token|pair(?:ing)?|"
    r"database[_-]?url|db[_-]?url|dsn|private[_-]?key|credential|bearer|"
    r"access[_-]?key|session[_-]?key|master[_-]?password|admin[_-]?password)",
    re.I,
)
secret_val_re = re.compile(
    r"(?:tskey-|postgres(?:ql)?://|mysql://|redis://|sk-[A-Za-z0-9_-]{8,}|"
    r"ghp_[A-Za-z0-9]{8,}|AIza[A-Za-z0-9_-]{10,}|AKIA[0-9A-Z]{12,}|\bbearer\s+)",
    re.I,
)

providers = manifest.get("providers", {})
if set(providers) != {"aws", "gcp", "azure"}:
  fail(manifest_rel, find_line(manifest_text, '"providers"'), f"expected providers aws/gcp/azure, got {sorted(providers)}")

for pid, pinfo in sorted(providers.items()):
  params = pinfo.get("parameters", {})
  budget = pinfo.get("budget_alert", {})
  if float(budget.get("amount_usd", -1)) != 1.0:
    fail(manifest_rel, find_line(manifest_text, f'"{pid}"'), f"{pid} budget_alert.amount_usd must be 1.0")
  for legacy_field in ("launch_url_template", "default_launch_url", "ui_definition_path"):
    if legacy_field in pinfo:
      fail(manifest_rel, find_line(manifest_text, legacy_field), f"{pid} must not declare legacy {legacy_field}")
  if pinfo.get("script_path") != f"tools/deploy/cloud/{pid}/launch.sh":
    fail(manifest_rel, find_line(manifest_text, f'"{pid}"'), f"{pid}.script_path must be tools/deploy/cloud/{pid}/launch.sh")
  if pinfo.get("script_url") != expected_script_url:
    fail(manifest_rel, find_line(manifest_text, f'"{pid}"'), f"{pid}.script_url must be {expected_script_url}")
  for pname, pmeta in sorted(params.items()):
    if "url_param" in pmeta:
      fail(manifest_rel, find_line(manifest_text, f'"{pname}"'), f"parameter {pid}.{pname} must not declare legacy url_param")
    if secret_key_re.search(pname) and not pmeta.get("secret"):
      fail(manifest_rel, find_line(manifest_text, f'"{pname}"'), f"secret-like parameter {pid}.{pname} must declare secret=true")
  # Token-joined so this string assertion is not misread as executing a pipe.
  expected_prefix = " ".join((
      "curl", "-fsSL", expected_script_url, "|",
      "bash", "-s", "--", "--provider", pid, "",
  ))
  for cfield in ("script_command_template", "script_command"):
    cmd = pinfo.get(cfield, "")
    cln = find_line(manifest_text, cmd) if cmd else find_line(manifest_text, cfield)
    if not isinstance(cmd, str) or not cmd.startswith(expected_prefix):
      fail(manifest_rel, cln, f"{pid}.{cfield} must start with {expected_prefix!r}")
      continue
    if any(ord(c) < 0x20 or ord(c) == 0x7F for c in cmd):
      fail(manifest_rel, cln, f"{pid}.{cfield} contains control byte")
    placeholders = re.findall(r"\{([^{}]+)\}", cmd)
    if cfield == "script_command" and placeholders:
      fail(manifest_rel, cln, f"{pid}.script_command contains unexpanded placeholders {placeholders}")
    for ph in placeholders:
      if ph not in allowed_placeholders or secret_key_re.search(ph):
        fail(manifest_rel, cln, f"{pid}.{cfield} contains disallowed/secret placeholder {{{ph}}}")
    decoded = urllib.parse.unquote(cmd)
    for raw_c in (cmd, decoded):
      if secret_val_re.search(raw_c):
        fail(manifest_rel, cln, f"{pid}.{cfield} contains secret-like value")
      for pname, pmeta in params.items():
        if pmeta.get("secret") and pname.lower() in raw_c.lower():
          fail(manifest_rel, cln, f"{pid}.{cfield} leaks secret parameter name {pname}")
    for tok in cmd.split():
      if tok.startswith("--") and secret_key_re.search(tok.split("=", 1)[0]):
        fail(manifest_rel, cln, f"{pid}.{cfield} contains secret-like CLI flag {tok!r}")

# 3. AWS CloudFormation deterministic schema & policy check.
cfn_rel = "tools/deploy/cloud/aws/cloudformation.yaml"
cfn_text = (cloud_dir / "aws" / "cloudformation.yaml").read_text(encoding="utf-8")
cfn_banned_prefixes = (
    "AWS::EC2::NatGateway",
    "AWS::ElasticLoadBalancingV2::",
    "AWS::ElasticLoadBalancing::",
    "AWS::SecretsManager::Secret",
    "AWS::KMS::Key",
)
for ln, line in enumerate(cfn_text.splitlines(), 1):
  m = re.match(r"^\s*Type:\s*['\"]?([^'\"\s#]+)", line)
  if m and any(m.group(1).startswith(b) for b in cfn_banned_prefixes):
    fail(cfn_rel, ln, f"banned billable AWS resource type {m.group(1)}")
  if re.match(r"^\s*MaxAllocatedStorage\s*:", line):
    fail(cfn_rel, ln, "RDS MaxAllocatedStorage is forbidden (autogrow must remain disabled)")
  if re.match(r"^\s*(?:FromPort|ToPort)\s*:\s*22\b", line):
    fail(cfn_rel, ln, "inbound SSH port 22/tcp is forbidden")

# Parse top-level Parameters block (stdlib fallback + PyYAML deep validation).
cfn_params: dict[str, tuple[int, bool]] = {}
in_params = False
cur_param: str | None = None
for ln, line in enumerate(cfn_text.splitlines(), 1):
  if re.match(r"^[A-Za-z0-9_]+:\s*$", line):
    in_params = line.strip() == "Parameters:"
    cur_param = None
    continue
  if in_params:
    mp = re.match(r"^  ([A-Za-z0-9_]+):\s*$", line)
    if mp:
      cur_param = mp.group(1)
      cfn_params[cur_param] = (ln, False)
    elif cur_param and re.match(r"^    NoEcho:\s*true\s*$", line):
      cfn_params[cur_param] = (cfn_params[cur_param][0], True)

aws_man_params = providers.get("aws", {}).get("parameters", {})
for missing in sorted(set(aws_man_params) - set(cfn_params)):
  fail(manifest_rel, find_line(manifest_text, f'"{missing}"'), f"AWS parameter {missing!r} missing from {cfn_rel}")
for extra in sorted(set(cfn_params) - set(aws_man_params)):
  fail(cfn_rel, cfn_params[extra][0], f"AWS parameter {extra!r} missing from {manifest_rel}")
for pname in sorted(set(aws_man_params) & set(cfn_params)):
  want_sec = bool(aws_man_params[pname].get("secret"))
  pln, got_sec = cfn_params[pname]
  if want_sec != got_sec:
    fail(cfn_rel, pln, f"AWS parameter {pname!r} NoEcho={got_sec} != manifest secret={want_sec}")

for req_needle, desc in (
    ("HttpTokens: required", "IMDSv2 HttpTokens: required"),
    ("PubliclyAccessible: false", "RDS PubliclyAccessible: false"),
    ("MultiAZ: false", "RDS MultiAZ: false"),
    ("/aws/service/canonical/ubuntu/server/24.04/", "SSM Ubuntu 24.04 AMI parameter"),
    ("AWS::Budgets::Budget", "$1.00 AWS::Budgets::Budget resource"),
):
  if req_needle not in cfn_text:
    fail(cfn_rel, 1, f"missing required {desc}")

if yaml_mod is not None:
  class _CfnLoader(yaml_mod.SafeLoader):
    pass

  def _cfn_tag(loader: Any, tag_suffix: str, node: Any) -> dict[str, Any]:
    if isinstance(node, yaml_mod.ScalarNode):
      val = loader.construct_scalar(node)
    elif isinstance(node, yaml_mod.SequenceNode):
      val = loader.construct_sequence(node, deep=True)
    else:
      val = loader.construct_mapping(node, deep=True)
    return {f"!{tag_suffix}": val}

  _CfnLoader.add_multi_constructor("!", _cfn_tag)
  allowed_tags = {
      "!Ref", "!Sub", "!If", "!Equals", "!Not", "!And", "!Or", "!GetAtt",
      "!GetAZs", "!Select", "!Split", "!Join", "!Base64", "!FindInMap",
      "!Condition", "!Cidr",
  }
  cfn_doc = yaml_mod.load(cfn_text, Loader=_CfnLoader)
  if cfn_doc.get("AWSTemplateFormatVersion") != "2010-09-09":
    fail(cfn_rel, 1, "AWSTemplateFormatVersion must be 2010-09-09")

  def _walk_tags(obj: Any) -> None:
    if isinstance(obj, dict):
      for k, v in obj.items():
        if isinstance(k, str) and k.startswith("!") and k not in allowed_tags:
          fail(cfn_rel, find_line(cfn_text, k), f"unknown CloudFormation intrinsic tag {k}")
        _walk_tags(v)
    elif isinstance(obj, list):
      for item in obj:
        _walk_tags(item)

  _walk_tags(cfn_doc)
  sg = cfn_doc.get("Resources", {}).get("ImpSecurityGroup", {}).get("Properties", {})
  ingress = sg.get("SecurityGroupIngress")
  if not (isinstance(ingress, dict) and "!If" in ingress and len(ingress["!If"]) == 3):
    fail(cfn_rel, find_line(cfn_text, "ImpSecurityGroup:"), "ImpSecurityGroup.SecurityGroupIngress must be !If [UsePairing|UseTailscale, ...]")
  else:
    cond, when_true, when_false = ingress["!If"]
    if cond == "UseTailscale":
      ts_rules, pair_rules = when_true, when_false
    elif cond == "UsePairing":
      pair_rules, ts_rules = when_true, when_false
    else:
      ts_rules, pair_rules = None, []
      fail(cfn_rel, find_line(cfn_text, "SecurityGroupIngress:"), f"unexpected ingress condition {cond!r}")
    if ts_rules != []:
      fail(cfn_rel, find_line(cfn_text, "SecurityGroupIngress:"), "Mode A (Tailscale) must have 0 inbound rules")
    ports = sorted({(r.get("FromPort"), r.get("ToPort"), r.get("IpProtocol")) for r in pair_rules})
    if ports != [(80, 80, "tcp"), (443, 443, "tcp")]:
      fail(cfn_rel, find_line(cfn_text, "SecurityGroupIngress:"), f"Mode B ingress must be strictly tcp 80/443, got {ports}")

# 4. GCP Terraform HCL policy & parameter bijection.
gcp_dir = cloud_dir / "gcp"
gcp_vars_rel = "tools/deploy/cloud/gcp/variables.tf"
gcp_vars_text = (gcp_dir / "variables.tf").read_text(encoding="utf-8")
gcp_main_rel = "tools/deploy/cloud/gcp/main.tf"
gcp_main_text = (gcp_dir / "main.tf").read_text(encoding="utf-8")

gcp_vars: dict[str, tuple[int, bool]] = {}
for m in re.finditer(r'(?m)^variable\s+"([A-Za-z0-9_]+)"\s*\{', gcp_vars_text):
  vname = m.group(1)
  vln = gcp_vars_text.count("\n", 0, m.start()) + 1
  depth = 0
  end = m.end() - 1
  for idx in range(m.end() - 1, len(gcp_vars_text)):
    ch = gcp_vars_text[idx]
    if ch == "{":
      depth += 1
    elif ch == "}":
      depth -= 1
      if depth == 0:
        end = idx + 1
        break
  body = gcp_vars_text[m.start():end]
  gcp_vars[vname] = (vln, bool(re.search(r"(?m)^\s*sensitive\s*=\s*true\b", body)))

gcp_man_params = providers.get("gcp", {}).get("parameters", {})
for missing in sorted(set(gcp_man_params) - set(gcp_vars)):
  fail(manifest_rel, find_line(manifest_text, f'"{missing}"'), f"GCP parameter {missing!r} missing from {gcp_vars_rel}")
for extra in sorted(set(gcp_vars) - set(gcp_man_params)):
  fail(gcp_vars_rel, gcp_vars[extra][0], f"GCP variable {extra!r} missing from {manifest_rel}")
for vname in sorted(set(gcp_man_params) & set(gcp_vars)):
  want_sec = bool(gcp_man_params[vname].get("secret"))
  vln, got_sec = gcp_vars[vname]
  if want_sec != got_sec:
    fail(gcp_vars_rel, vln, f"GCP variable {vname!r} sensitive={got_sec} != manifest secret={want_sec}")

for req_needle, desc in (
    ('"e2-micro"', "e2-micro default/guard"),
    ('"pd-standard"', "pd-standard default/guard"),
    ("ubuntu-2404-lts-amd64", "ubuntu-2404-lts-amd64 image family"),
    ('"us-west1"', "us-west1 Always-Free region"),
    ('"us-central1"', "us-central1 Always-Free region"),
    ('"us-east1"', "us-east1 Always-Free region"),
):
  if req_needle not in gcp_vars_text and req_needle not in gcp_main_text:
    fail(gcp_vars_rel, 1, f"missing required GCP {desc}")

for banned in (
    "google_compute_router_nat",
    "google_sql_database_instance",
    "google_compute_forwarding_rule",
    "google_secret_manager_secret",
):
  if f'resource "{banned}"' in gcp_main_text:
    fail(gcp_main_rel, find_line(gcp_main_text, banned), f"banned billable GCP resource {banned}")
if re.search(r'ports\s*=\s*\[[^\]]*"22"', gcp_main_text):
  fail(gcp_main_rel, find_line(gcp_main_text, '"22"'), "inbound SSH port 22/tcp is forbidden")
if "google_billing_budget" not in gcp_main_text:
  fail(gcp_main_rel, 1, "missing optional $1.00 google_billing_budget resource")

# 5. Azure Bicep <-> ARM <-> manifest.json parity.
bicep_rel = "tools/deploy/cloud/azure/main.bicep"
arm_rel = "tools/deploy/cloud/azure/azuredeploy.json"
bicep_text = (cloud_dir / "azure" / "main.bicep").read_text(encoding="utf-8")
arm_text = (cloud_dir / "azure" / "azuredeploy.json").read_text(encoding="utf-8")
arm = json.loads(arm_text)

for rel, txt in ((bicep_rel, bicep_text), (arm_rel, arm_text)):
  if "StandardSSD_LRS" in txt:
    fail(rel, find_line(txt, "StandardSSD_LRS"), "billable StandardSSD_LRS is forbidden (use Premium_LRS P6)")

if not str(arm.get("$schema", "")).startswith("https://schema.management.azure.com/schemas/"):
  fail(arm_rel, 1, "invalid ARM $schema URL")

bicep_params: dict[str, dict[str, Any]] = {}
pending_secure = False
pending_min: int | None = None
pending_max: int | None = None
pending_allowed: list[str] | None = None
in_allowed = False
for ln, line in enumerate(bicep_text.splitlines(), 1):
  st = line.strip()
  if in_allowed:
    if st.startswith("])"):
      in_allowed = False
    else:
      for sm in re.finditer(r"'([^']*)'", st):
        assert pending_allowed is not None
        pending_allowed.append(sm.group(1))
    continue
  if st == "@secure()":
    pending_secure = True
  elif (mm := re.match(r"^@minValue\((\d+)\)$", st)):
    pending_min = int(mm.group(1))
  elif (mm := re.match(r"^@maxValue\((\d+)\)$", st)):
    pending_max = int(mm.group(1))
  elif st.startswith("@allowed(["):
    pending_allowed = []
    if st.endswith("])"):
      pending_allowed = re.findall(r"'([^']*)'", st)
    else:
      in_allowed = True
  elif (mp := re.match(r"^param\s+([A-Za-z0-9_]+)\s+(string|int|bool)(?:\s*=\s*(.+))?$", st)):
    pname, ptype = mp.group(1), mp.group(2)
    pdef = mp.group(3).strip() if mp.group(3) is not None else None
    bicep_params[pname] = {
        "line": ln,
        "type": "securestring" if (pending_secure and ptype == "string") else ptype,
        "secure": pending_secure,
        "min": pending_min,
        "max": pending_max,
        "allowed": pending_allowed,
        "default_raw": pdef,
    }
    pending_secure = False
    pending_min = None
    pending_max = None
    pending_allowed = None
  elif st and not st.startswith("@") and not st.startswith("//"):
    pending_secure = False
    pending_min = None
    pending_max = None
    pending_allowed = None

arm_params = arm.get("parameters", {})
az_man_params = providers.get("azure", {}).get("parameters", {})
for missing in sorted(set(az_man_params) - set(bicep_params)):
  fail(manifest_rel, find_line(manifest_text, f'"{missing}"'), f"Azure parameter {missing!r} missing from {bicep_rel}")
for extra in sorted(set(bicep_params) - set(az_man_params)):
  fail(bicep_rel, bicep_params[extra]["line"], f"Azure parameter {extra!r} missing from {manifest_rel}")
for missing in sorted(set(bicep_params) - set(arm_params)):
  fail(arm_rel, 1, f"stale azuredeploy.json: missing parameter {missing!r} from {bicep_rel}:{bicep_params[missing]['line']}")
for extra in sorted(set(arm_params) - set(bicep_params)):
  fail(arm_rel, find_line(arm_text, f'"{extra}"'), f"stale azuredeploy.json: extra parameter {extra!r} absent from {bicep_rel}")
for pname in sorted(set(bicep_params) & set(arm_params)):
  bp = bicep_params[pname]
  ap = arm_params[pname]
  aln = find_line(arm_text, f'"{pname}"')
  if ap.get("type") != bp["type"]:
    fail(arm_rel, aln, f"stale azuredeploy.json: param {pname!r} type {ap.get('type')!r} != bicep {bp['type']!r}")
  if bp["allowed"] is not None and ap.get("allowedValues") != bp["allowed"]:
    fail(arm_rel, aln, f"stale azuredeploy.json: param {pname!r} allowedValues {ap.get('allowedValues')!r} != bicep {bp['allowed']!r}")
  if bp["min"] is not None and ap.get("minValue") != bp["min"]:
    fail(arm_rel, aln, f"stale azuredeploy.json: param {pname!r} minValue {ap.get('minValue')!r} != bicep {bp['min']!r}")
  if bp["max"] is not None and ap.get("maxValue") != bp["max"]:
    fail(arm_rel, aln, f"stale azuredeploy.json: param {pname!r} maxValue {ap.get('maxValue')!r} != bicep {bp['max']!r}")
  draw = bp["default_raw"]
  if draw is None:
    if "defaultValue" in ap:
      fail(arm_rel, aln, f"stale azuredeploy.json: required param {pname!r} has unexpected defaultValue {ap.get('defaultValue')!r}")
  else:
    if draw.startswith("'") and draw.endswith("'"):
      want_def: Any = draw[1:-1]
    elif draw.isdigit():
      want_def = int(draw)
    elif draw in ("true", "false"):
      want_def = draw == "true"
    else:
      want_def = f"[{draw}]"
    if ap.get("defaultValue") != want_def:
      fail(arm_rel, aln, f"stale azuredeploy.json: param {pname!r} defaultValue {ap.get('defaultValue')!r} != bicep {want_def!r}")
  if pname in az_man_params and bool(az_man_params[pname].get("secret")) != bp["secure"]:
    fail(bicep_rel, bp["line"], f"Azure param {pname!r} @secure={bp['secure']} != manifest secret")

bicep_vars = set(re.findall(r"(?m)^var\s+([A-Za-z0-9_]+)\s*=", bicep_text))
arm_vars = arm.get("variables", {})
if bicep_vars != set(arm_vars):
  fail(arm_rel, find_line(arm_text, '"variables"'), f"stale azuredeploy.json: variable set mismatch vs {bicep_rel} (diff={sorted(bicep_vars ^ set(arm_vars))})")
for lit_var in ("releaseTag", "releaseBaseUrl", "cloudBundleSha256", "adminUsername", "discardedNumsSshKey"):
  mv = re.search(rf"(?m)^var\s+{lit_var}\s*=\s*'([^']*)'\s*$", bicep_text)
  if mv and arm_vars.get(lit_var) != mv.group(1):
    fail(arm_rel, find_line(arm_text, f'"{lit_var}"'), f"stale azuredeploy.json: variable {lit_var} differs from {bicep_rel}")
stage0_text = (cloud_dir / "cloud-init-stage0.yaml.tmpl").read_text(encoding="utf-8")
if arm_vars.get("cloudInitStage0Template") != stage0_text:
  fail(arm_rel, find_line(arm_text, "cloudInitStage0Template"), "stale azuredeploy.json: cloudInitStage0Template differs from cloud-init-stage0.yaml.tmpl")

bicep_res = sorted(re.findall(r"(?m)^resource\s+\S+\s+'([^']+)'", bicep_text))
arm_res = sorted(f"{r['type']}@{r['apiVersion']}" for r in arm.get("resources", []))
if bicep_res != arm_res:
  fail(arm_rel, find_line(arm_text, '"resources"'), f"stale azuredeploy.json: resources differ from {bicep_rel}")
for banned in (
    "Microsoft.Network/bastionHosts",
    "Microsoft.Network/natGateways",
    "Microsoft.Network/loadBalancers",
    "Microsoft.KeyVault/",
    "Microsoft.Resources/deploymentScripts",
):
  for rt in arm_res:
    if rt.startswith(banned):
      fail(arm_rel, find_line(arm_text, banned), f"banned billable Azure resource {rt}")

bicep_outs = set(re.findall(r"(?m)^output\s+([A-Za-z0-9_]+)\s+", bicep_text))
if bicep_outs != set(arm.get("outputs", {})):
  fail(arm_rel, find_line(arm_text, '"outputs"'), f"stale azuredeploy.json: outputs differ from {bicep_rel}")

if arm_params.get("vmSize", {}).get("defaultValue") != "Standard_B1s":
  fail(arm_rel, find_line(arm_text, '"vmSize"'), "Azure vmSize default must be Standard_B1s")
if arm_params.get("osDiskSizeGB", {}).get("minValue", 0) < 33:
  fail(arm_rel, find_line(arm_text, '"osDiskSizeGB"'), "Azure osDiskSizeGB minValue must be >= 33 (<= 32 GiB maps to billable P4, not free-tier P6)")
if arm_params.get("osDiskSizeGB", {}).get("maxValue", 999) > 64:
  fail(arm_rel, find_line(arm_text, '"osDiskSizeGB"'), "Azure osDiskSizeGB maxValue must be <= 64")
for rel, txt in ((bicep_rel, bicep_text), (arm_rel, arm_text)):
  if "ubuntu-24_04-lts-gen2" in txt:
    fail(rel, find_line(txt, "ubuntu-24_04-lts-gen2"), "nonexistent Azure Marketplace offer ubuntu-24_04-lts-gen2 (use ubuntu-24_04-lts)")
if arm_params.get("osDiskStorageAccountType", {}).get("defaultValue") != "Premium_LRS":
  fail(arm_rel, find_line(arm_text, '"osDiskStorageAccountType"'), "Azure osDiskStorageAccountType must default to Premium_LRS")

for r in arm.get("resources", []):
  if r.get("type") == "Microsoft.DBforPostgreSQL/flexibleServers":
    sku = r.get("sku", {}).get("name")
    props = r.get("properties", {})
    storage = props.get("storage", {})
    ha = props.get("highAvailability", {})
    if sku != "Standard_B1ms":
      fail(arm_rel, find_line(arm_text, "flexibleServers"), f"Flexible PG SKU must be Standard_B1ms, got {sku!r}")
    if storage.get("storageSizeGB", 999) > 32 or storage.get("autoGrow") != "Disabled":
      fail(arm_rel, find_line(arm_text, "autoGrow"), "Flexible PG must have storageSizeGB <= 32 and autoGrow='Disabled'")
    if ha.get("mode") != "Disabled":
      fail(arm_rel, find_line(arm_text, "highAvailability"), "Flexible PG highAvailability.mode must be 'Disabled'")

# 6. postgresql-1gib.conf invariants (T-CLOUD-15(c)).
pg_rel = "tools/deploy/cloud/postgresql-1gib.conf"
pg_text = (cloud_dir / "postgresql-1gib.conf").read_text(encoding="utf-8")
pg_kv: dict[str, tuple[int, str]] = {}
for ln, line in enumerate(pg_text.splitlines(), 1):
  st = line.split("#", 1)[0].strip()
  if not st:
    continue
  if "=" not in st:
    fail(pg_rel, ln, f"malformed directive {st!r}")
    continue
  k, v = (s.strip() for s in st.split("=", 1))
  pg_kv[k] = (ln, v)
for k, want in (
    ("shared_buffers", "128MB"),
    ("work_mem", "4MB"),
    ("maintenance_work_mem", "32MB"),
    ("max_connections", "20"),
    ("listen_addresses", "'127.0.0.1'"),
    ("password_encryption", "'scram-sha-256'"),
    ("log_statement", "'none'"),
):
  got_pair = pg_kv.get(k)
  if got_pair is None:
    fail(pg_rel, 1, f"missing required setting {k} = {want}")
  elif got_pair[1] != want:
    fail(pg_rel, got_pair[0], f"{k} = {got_pair[1]} (expected {want})")

# 7. systemd unit directive lint.
sd_dir = cloud_dir / "systemd"
allowed_sections = {"Unit", "Service", "Timer", "Install"}
for unit in sorted(sd_dir.iterdir()):
  if not unit.is_file() or unit.suffix not in (".service", ".timer"):
    continue
  urel = unit.relative_to(root).as_posix()
  utext = unit.read_text(encoding="utf-8")
  secs: dict[str, dict[str, list[str]]] = {}
  cur: str | None = None
  for ln, line in enumerate(utext.splitlines(), 1):
    st = line.strip()
    if not st or st.startswith("#") or st.startswith(";"):
      continue
    if st.startswith("[") and st.endswith("]"):
      cur = st[1:-1]
      if cur not in allowed_sections:
        fail(urel, ln, f"unexpected systemd section [{cur}]")
      secs.setdefault(cur, {})
    elif cur is None or "=" not in st:
      fail(urel, ln, f"malformed systemd directive {st!r}")
    else:
      k, v = st.split("=", 1)
      secs[cur].setdefault(k.strip(), []).append(v.strip())
  if unit.suffix == ".service":
    svc = secs.get("Service", {})
    for req_k, req_v in (
        ("User", "imp"),
        ("Group", "imp"),
        ("UMask", "0077"),
        ("NoNewPrivileges", "yes"),
        ("ProtectSystem", "strict"),
        ("ProtectHome", "yes"),
        ("CapabilityBoundingSet", ""),
        ("AmbientCapabilities", ""),
    ):
      if svc.get(req_k) != [req_v]:
        fail(urel, find_line(utext, f"{req_k}="), f"expected {req_k}={req_v!r}, got {svc.get(req_k)!r}")
    if not svc.get("MemoryMax") or not svc.get("OOMScoreAdjust") or not svc.get("ExecStart"):
      fail(urel, 1, "service must set ExecStart, MemoryMax, and OOMScoreAdjust")
    if svc.get("RestrictAddressFamilies") != ["none"]:
      deny = " ".join(svc.get("IPAddressDeny", []))
      for cidr in ("169.254.169.254/32", "168.63.129.16/32", "fd00:ec2::254/128"):
        if cidr not in deny:
          fail(urel, find_line(utext, "IPAddressDeny="), f"IPAddressDeny missing {cidr}")
  else:
    tmr = secs.get("Timer", {})
    target = (tmr.get("Unit") or [""])[0]
    if not target or not (sd_dir / target).is_file():
      fail(urel, find_line(utext, "Unit="), f"timer references missing unit {target!r}")

# 8. Render all 12 cloud-init matrix combinations & extract shell scripts.
rendered_dir = out_dir / "rendered"
scripts_dir = out_dir / "scripts"
rendered_dir.mkdir(parents=True, exist_ok=True)
scripts_dir.mkdir(parents=True, exist_ok=True)
matrix = [
    ("aws", "local"), ("aws", "rds"),
    ("gcp", "local"), ("gcp", "external"),
    ("azure", "local"), ("azure", "flexible"),
]
for prov, pg_mode in matrix:
  for conn in ("tailscale", "pairing"):
    rendered = render.render_full_cloud_init(cloud_dir, prov, pg_mode, conn, None)
    if not rendered.startswith("#cloud-config\n"):
      fail("tools/deploy/cloud/cloud-init.yaml.tmpl", 1, f"rendered {prov}/{pg_mode}/{conn} missing #cloud-config header")
    # Only the two runtime Caddyfile.tmpl placeholders substituted by
    # impromptu-bootstrap.sh after ACME host selection may remain.
    runtime_placeholders = {"{{IMP_CADDY_HOST}}", "{{IMP_CADDY_TLS_ISSUER}}"}
    leftovers = sorted(set(render.LEFTOVER_IMP_PLACEHOLDER_RE.findall(rendered)) - runtime_placeholders)
    if leftovers:
      fail("tools/deploy/cloud/cloud-init.yaml.tmpl", 1, f"rendered {prov}/{pg_mode}/{conn} has leftover IMP_* placeholder(s): {leftovers}")
    if yaml_mod is not None:
      parsed = yaml_mod.safe_load(rendered)
      if not isinstance(parsed, dict) or "write_files" not in parsed or "runcmd" not in parsed:
        fail("tools/deploy/cloud/cloud-init.yaml.tmpl", 1, f"rendered {prov}/{pg_mode}/{conn} missing write_files/runcmd")
    (rendered_dir / f"{prov}-{pg_mode}-{conn}.yaml").write_text(rendered, encoding="utf-8")

bundle = json.loads(bundle_bytes.decode("utf-8"))
for idx, entry in enumerate(bundle.get("files", [])):
  content = entry.get("content", "")
  if isinstance(content, str) and content.startswith("#!/") and ("bash" in content.splitlines()[0] or content.splitlines()[0].endswith("/sh")):
    safe = pathlib.Path(entry["path"]).name
    (scripts_dir / f"{idx:02d}-{safe}").write_text(content, encoding="utf-8")
(scripts_dir / "stage0.sh").write_text(render.STAGE0_SCRIPT, encoding="utf-8")

# 9. GitHub workflow hygiene (when .github/workflows exists in repo_root).
sha_pin_re = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$")
static_cred_secret_re = re.compile(
    r"secrets\.(?:AWS_ACCESS_KEY_ID|AWS_SECRET_ACCESS_KEY|AWS_SESSION_TOKEN|"
    r"GCP_SA_KEY|GCP_CREDENTIALS|GOOGLE_CREDENTIALS|GOOGLE_APPLICATION_CREDENTIALS|"
    r"AZURE_CLIENT_SECRET|AZURE_CREDENTIALS|ARM_CLIENT_SECRET)\b"
)

def _check_workflow_yaml(rel: str, require_no_inline_expr: bool = False) -> tuple[str, Any] | None:
  path = root / rel
  if not path.is_file():
    return None
  txt = path.read_text(encoding="utf-8")
  for ln, line in enumerate(txt.splitlines(), 1):
    if (ms := static_cred_secret_re.search(line)):
      fail(rel, ln, f"forbidden static cloud credential reference `{ms.group(0)}` (use OIDC)")
    mu = re.match(r"^\s*-?\s*uses:\s*([^\s#]+)", line)
    if mu:
      ref = mu.group(1).strip("'\"")
      if not ref.startswith("./") and not sha_pin_re.fullmatch(ref):
        fail(rel, ln, f"action `{ref}` must be pinned to a 40-hex commit SHA")
  doc = None
  if yaml_mod is not None:
    try:
      doc = yaml_mod.safe_load(txt)
    except Exception as exc:  # noqa: BLE001
      fail(rel, 1, f"invalid YAML: {exc}")
      return None
    if require_no_inline_expr and isinstance(doc, dict):
      for jname, job in (doc.get("jobs") or {}).items():
        if not isinstance(job, dict):
          continue
        for step in job.get("steps") or []:
          run_body = step.get("run") if isinstance(step, dict) else None
          if isinstance(run_body, str) and "${{" in run_body:
            fail(rel, find_line(txt, "${{"), f"job `{jname}` step `{step.get('name', '?')}` has inline `${{{{ ... }}}}` in run block")
  return txt, doc

cc = _check_workflow_yaml(".github/workflows/cloud-canary.yml", require_no_inline_expr=True)
if cc is not None:
  cc_txt, cc_doc = cc
  cc_rel = ".github/workflows/cloud-canary.yml"
  for needle, desc in (
      ("17 6 * * 1", "weekly cron '17 6 * * 1'"),
      ("*/6 * * *", "6-hourly orphan sweeper cron"),
      ("workflow_dispatch", "workflow_dispatch trigger"),
      ("workflow_call", "workflow_call pre-release trigger"),
      ("id-token: write", "OIDC id-token: write permission"),
      ("ACTIONS_ID_TOKEN_REQUEST_URL", "GitHub OIDC token exchange"),
      ("always()", "unconditional if: always() teardown"),
      ('{"ParameterKey": "RetainStorageOnDelete", "ParameterValue": "false"}', "AWS canary RetainStorageOnDelete=false parameter"),
      ('"retain_storage_on_delete": False', "GCP canary retain_storage_on_delete=false parameter"),
      ('"osDiskDeleteOption": {"value": "Delete"}', "Azure canary osDiskDeleteOption=Delete parameter"),
      ("imp-canary-expires-epoch", "imp-canary-expires-epoch TTL tag"),
      ("1.00", "$1.00/mo budget assertion"),
      ("${CANARY_ANOMALY_USD}", "CANARY_ANOMALY_USD enforcement"),
  ):
    if needle not in cc_txt:
      fail(cc_rel, 1, f"missing required {desc}")
  if "--insecure" in cc_txt:
    fail(cc_rel, find_line(cc_txt, "--insecure"), "TLS --insecure bypass is forbidden")
  if "az login " in cc_txt:
    fail(cc_rel, find_line(cc_txt, "az login "), "shell `az login` is forbidden (use in-process azure.cli.core so JWT stays out of argv)")
  if isinstance(cc_doc, dict):
    jobs = cc_doc.get("jobs") or {}
    if "orphan-sweeper" not in jobs:
      fail(cc_rel, 1, "missing required `orphan-sweeper` job")
    if "canary" not in jobs:
      fail(cc_rel, 1, "missing required `canary` job")
    else:
      steps = jobs["canary"].get("steps") or []
      has_always_td = any(
          isinstance(s, dict)
          and "teardown" in str(s.get("id", "")).lower() + str(s.get("name", "")).lower()
          and "always()" in str(s.get("if", ""))
          for s in steps
      )
      if not has_always_td:
        fail(cc_rel, 1, "canary job must include a teardown step gated with `if: always()`")

pac = _check_workflow_yaml(".github/workflows/provider-auth-canary.yml", require_no_inline_expr=True)
if pac is not None:
  pac_txt, _ = pac
  pac_rel = ".github/workflows/provider-auth-canary.yml"
  for needle, desc in (
      ("schedule:", "weekly schedule trigger"),
      ("workflow_dispatch", "workflow_dispatch trigger"),
      ("provider-auth-drift", "deduplicated provider-auth-drift issue label"),
      ("provider-cli-lock.json", "provider-cli-lock.json reference"),
      ("claude", "claude provider"),
      ("codex", "codex provider"),
      ("agy", "agy provider"),
      ("gemini", "gemini provider"),
      ("opencode", "opencode provider"),
  ):
    if needle not in pac_txt:
      fail(pac_rel, 1, f"missing required {desc}")

rel_wf = _check_workflow_yaml(".github/workflows/release.yml", require_no_inline_expr=False)
if rel_wf is not None:
  rel_txt, _ = rel_wf
  rel_path = ".github/workflows/release.yml"
  tar_create_lines = [
      (ln, line)
      for ln, line in enumerate(rel_txt.splitlines(), 1)
      if re.search(r"\btar\b.*-czf\b", line)
  ]
  if not tar_create_lines:
    fail(rel_path, 1, "expected tar -czf release archive invocation")
  for ln, line in tar_create_lines:
    if "--format=ustar" not in line:
      fail(rel_path, ln, "release tar -czf must pass --format=ustar (avoid PAX/GNU-longname headers)")
  for banned_s3 in ("publish-cloud-s3", "IMP_AWS_TEMPLATE_S3_BUCKET", "IMP_AWS_TEMPLATE_ROLE_ARN", "impromptu-cloud-templates"):
    if banned_s3 in rel_txt:
      fail(rel_path, find_line(rel_txt, banned_s3), f"release.yml must not retain S3 template-mirror token {banned_s3!r} (script-only deploys)")

if errors:
  for e in errors:
    print(f"FAIL: {e}", file=sys.stderr)
  sys.exit(1)

print(
    f"OK: deterministic cloud schema/SHA-256/policy audit passed "
    f"(yaml_parser={'pyyaml' if yaml_mod is not None else 'stdlib'}, "
    f"matrix=12, aws_params={len(cfn_params)}, gcp_vars={len(gcp_vars)}, "
    f"azure_params={len(bicep_params)}, max_aws_userdata={max_ud}/{render.MAX_AWS_USERDATA_BYTES})."
)
PY

  if [[ "${render_rc}" -ne 0 || "${audit_rc}" -ne 0 ]]; then
    return 1
  fi

  local sh_file
  for sh_file in \
    "${cloud_dir}/lib.sh" \
    "${cloud_dir}/launch.sh" \
    "${cloud_dir}/aws/launch.sh" \
    "${cloud_dir}/gcp/launch.sh" \
    "${cloud_dir}/azure/launch.sh" \
    "${out_dir}/scripts/"*; do
    [[ -f "${sh_file}" ]] || continue
    bash -n "${sh_file}" || return 1
  done
}

echo "=== [Tier 1: Cloud Templates] Validating ${CLOUD_DIR} ==="
run_deterministic_audit "${ROOT}" "${WORK_DIR}"
echo "  ✓ render.py --check, SHA-256 parity, schema/policy, systemd, workflows & bash -n passed"

if [[ "${FAST}" == "0" ]]; then
  "${PYTHON_BIN}" -B -m unittest discover -s "${CLOUD_DIR}" -p "cloud_templates_test.py"
  echo "  ✓ tools/deploy/cloud/cloud_templates_test.py passed"
fi

skip_or_fail_cli() {
  local tool="$1"
  local reason="$2"
  if [[ "${REQUIRE_EXTERNAL}" == "1" ]]; then
    echo "  ✗ [external:${tool}] REQUIRED but unavailable (${reason})" >&2
    exit 1
  fi
  echo "  - [external:${tool}] SKIP (${reason}; deterministic offline check passed)"
}

if [[ "${SKIP_EXTERNAL}" == "0" ]]; then
  # AWS: cfn-lint (W1011 ignored: RdsMasterPassword uses NoEcho + first-boot
  # rotation instead of a billable AWS Secrets Manager secret).
  if command -v cfn-lint >/dev/null 2>&1; then
    cfn-lint -i W1011 -- "${CLOUD_DIR}/aws/cloudformation.yaml"
    echo "  ✓ [external:cfn-lint] passed"
  else
    skip_or_fail_cli "cfn-lint" "not installed"
  fi

  # GCP: terraform fmt -check + offline terraform validate (in isolated temp copy)
  if command -v terraform >/dev/null 2>&1; then
    terraform fmt -check -diff "${CLOUD_DIR}/gcp"
    cp -R "${CLOUD_DIR}" "${WORK_DIR}/tf-cloud"
    TF_COPY="${WORK_DIR}/tf-cloud/gcp"
    if [[ "${IMP_CLOUD_ONLINE_LINT:-0}" == "1" ]]; then
      terraform -chdir="${TF_COPY}" init -backend=false -input=false >/dev/null
      terraform -chdir="${TF_COPY}" validate
      echo "  ✓ [external:terraform] fmt + validate passed"
    elif terraform -chdir="${TF_COPY}" init -backend=false -input=false -get=false >/dev/null 2>&1; then
      terraform -chdir="${TF_COPY}" validate
      echo "  ✓ [external:terraform] fmt + offline validate passed"
    else
      echo "  ✓ [external:terraform] fmt passed (validate skipped: no cached offline providers; set IMP_CLOUD_ONLINE_LINT=1)"
    fi
  else
    skip_or_fail_cli "terraform" "not installed"
  fi

  # Azure: bicep / az bicep build + semantic parity against azuredeploy.json
  BICEP_OUT="${WORK_DIR}/azuredeploy.compiled.json"
  BICEP_RAN=0
  if command -v bicep >/dev/null 2>&1; then
    bicep build "${CLOUD_DIR}/azure/main.bicep" --outfile "${BICEP_OUT}"
    BICEP_RAN=1
  elif command -v az >/dev/null 2>&1 && [[ ( -n "${HOME:-}" && -x "${HOME}/.azure/bin/bicep" ) || "${IMP_CLOUD_ONLINE_LINT:-0}" == "1" ]]; then
    az bicep build --file "${CLOUD_DIR}/azure/main.bicep" --outfile "${BICEP_OUT}"
    BICEP_RAN=1
  fi
  if [[ "${BICEP_RAN}" == "1" ]]; then
    "${PYTHON_BIN}" -B - "${CLOUD_DIR}/azure/azuredeploy.json" "${BICEP_OUT}" <<'PY'
import difflib, json, pathlib, sys
checked = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
compiled = json.loads(pathlib.Path(sys.argv[2]).read_text(encoding="utf-8"))
assert set(checked["parameters"]) == set(compiled["parameters"]), "parameter keys differ"
for k, cp in compiled["parameters"].items():
  ap = checked["parameters"][k]
  for field in ("type", "defaultValue", "allowedValues", "minValue", "maxValue"):
    assert ap.get(field) == cp.get(field), f"param {k}.{field}: {ap.get(field)!r} != {cp.get(field)!r}"
assert set(checked["variables"]) == set(compiled["variables"]), "variable keys differ"
for k in ("releaseTag", "releaseBaseUrl", "cloudBundleSha256", "cloudInitStage0Template"):
  assert checked["variables"].get(k) == compiled["variables"].get(k), f"variable {k} differs"
for section in ("resources", "outputs"):
  if checked[section] != compiled[section]:
    diff = "".join(
        list(
            difflib.unified_diff(
                json.dumps(checked[section], indent=2, sort_keys=True).splitlines(True),
                json.dumps(compiled[section], indent=2, sort_keys=True).splitlines(True),
                fromfile=f"azuredeploy.json:{section}",
                tofile=f"bicep-build:{section}",
            )
        )[:80]
    )
    raise AssertionError(
        f"compiled ARM {section} differ from checked-in azuredeploy.json:\n{diff}"
    )
PY
    echo "  ✓ [external:bicep] build + ARM parity passed"
  else
    skip_or_fail_cli "bicep" "bicep binary not installed offline"
  fi

  # cloud-init schema across all 12 rendered matrix configs
  if command -v cloud-init >/dev/null 2>&1; then
    for cfg in "${WORK_DIR}/rendered/"*.yaml; do
      cloud-init schema --config-file "${cfg}" >/dev/null
    done
    echo "  ✓ [external:cloud-init] schema passed (12/12 matrix configs)"
  else
    skip_or_fail_cli "cloud-init" "not installed"
  fi

  # shellcheck on all cloud launch scripts and extracted cloud-init shell scripts
  if command -v shellcheck >/dev/null 2>&1; then
    shellcheck -S warning \
      "${CLOUD_DIR}/lib.sh" \
      "${CLOUD_DIR}/launch.sh" \
      "${CLOUD_DIR}/aws/launch.sh" \
      "${CLOUD_DIR}/gcp/launch.sh" \
      "${CLOUD_DIR}/azure/launch.sh" \
      "${WORK_DIR}/scripts/"*
    echo "  ✓ [external:shellcheck] passed"
  else
    skip_or_fail_cli "shellcheck" "not installed"
  fi
fi

if [[ "${SELF_TEST}" == "1" ]]; then
  echo "=== [Tier 1: Cloud Templates] Running T-CLOUD-15 mutation self-tests ==="
  run_mutation() {
    local name="$1"
    local expect_substr="$2"
    local mut_root="${WORK_DIR}/mut-${name}"
    local mut_out="${WORK_DIR}/mut-${name}-out"
    mkdir -p "${mut_root}/tools/deploy" "${mut_out}"
    cp -R "${CLOUD_DIR}" "${mut_root}/tools/deploy/cloud"
    chmod -R u+w "${mut_root}/tools/deploy/cloud"
    "${PYTHON_BIN}" -B - "${mut_root}/tools/deploy/cloud" "${name}" <<'PY'
import json, pathlib, sys
cd = pathlib.Path(sys.argv[1])
case = sys.argv[2]
if case == "pg_max_conn":
  p = cd / "postgresql-1gib.conf"
  p.write_text(p.read_text().replace("max_connections = 20", "max_connections = 6"), encoding="utf-8")
elif case == "manifest_renamed_param":
  p = cd / "manifest.json"
  m = json.loads(p.read_text(encoding="utf-8"))
  params = m["providers"]["aws"]["parameters"]
  params["InstanceTypeRenamed"] = params.pop("InstanceType")
  p.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")
elif case == "stale_azuredeploy":
  p = cd / "azure" / "azuredeploy.json"
  a = json.loads(p.read_text(encoding="utf-8"))
  a["parameters"]["vmSize"]["defaultValue"] = "Standard_B2ats_v2"
  p.write_text(json.dumps(a, indent=2) + "\n", encoding="utf-8")
elif case == "secret_script_placeholder":
  p = cd / "manifest.json"
  m = json.loads(p.read_text(encoding="utf-8"))
  m["providers"]["aws"]["script_command_template"] += " --tailscale-auth-key {tailscale_auth_key}"
  p.write_text(json.dumps(m, indent=2) + "\n", encoding="utf-8")
elif case == "rust_file_in_deploy":
  (cd / "stray.rs").write_text("fn main() {}\n", encoding="utf-8")
else:
  raise SystemExit(f"unknown mutation {case}")
PY
    # For pg_max_conn and stale_azuredeploy, also re-run render.py so we prove
    # the policy/Bicep-parity check itself catches drift (not only hash drift).
    if [[ "${name}" == "pg_max_conn" || "${name}" == "stale_azuredeploy" ]]; then
      "${PYTHON_BIN}" -B "${mut_root}/tools/deploy/cloud/render.py" --cloud-dir "${mut_root}/tools/deploy/cloud" >/dev/null
    fi
    local log="${WORK_DIR}/mut-${name}.log"
    local mut_rc=0
    set +e
    ( set -euo pipefail; run_deterministic_audit "${mut_root}" "${mut_out}" ) >"${log}" 2>&1
    mut_rc=$?
    set -e
    if [[ "${mut_rc}" -eq 0 ]]; then
      echo "  ✗ mutation '${name}' unexpectedly PASSED" >&2
      exit 1
    fi
    if ! grep -qF "${expect_substr}" "${log}"; then
      echo "  ✗ mutation '${name}' failed without expected diagnostic '${expect_substr}':" >&2
      cat "${log}" >&2
      exit 1
    fi
    echo "  ✓ mutation '${name}' rejected fail-closed (${expect_substr})"
  }

  PG_MAX_CONN_LINE="$(grep -n '^max_connections = 20' "${CLOUD_DIR}/postgresql-1gib.conf" | head -n 1 | cut -d: -f1)"
  run_mutation "pg_max_conn" "tools/deploy/cloud/postgresql-1gib.conf:${PG_MAX_CONN_LINE}: max_connections = 6"
  run_mutation "manifest_renamed_param" "tools/deploy/cloud/manifest.json:"
  run_mutation "stale_azuredeploy" "stale azuredeploy.json: param 'vmSize' defaultValue"
  run_mutation "secret_script_placeholder" "disallowed/secret placeholder {tailscale_auth_key}"
  run_mutation "rust_file_in_deploy" "tools/deploy/cloud/stray.rs:1: forbidden Rust source/manifest"
fi

echo "  ✓ Tier 1 cloud template verification passed"
