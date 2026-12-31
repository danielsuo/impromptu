#!/usr/bin/env python3
"""Deterministic renderer and drift verifier for tools/deploy/cloud/ (specs/cloud.md).

Pure Python standard library (Python 3.10+; zero third-party dependencies).
Expands `cloud-init.yaml.tmpl` with sibling drop-ins, builds the deterministic
`cloud-init.bundle.json` static payload, renders the compact Ed25519 + SHA-256
verified `cloud-init-stage0.yaml.tmpl` shared across AWS, GCP, and Azure, and
synchronizes embedded stage0 payloads and SHA-256 digests across templates and
`manifest.json`.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import pathlib
import re
import sys
from typing import Any

MAX_AWS_USERDATA_BYTES = 14 * 1024
# Direct `aws cloudformation deploy --template-file` limit without an S3 bucket.
MAX_AWS_TEMPLATE_BYTES = 51200
SEMVER_RE = re.compile(
    r"^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$"
)
INCLUDE_RE = re.compile(r"(?m)^([ ]*)\{\{INCLUDE:([^}]+)\}\}$")
LEFTOVER_IMP_PLACEHOLDER_RE = re.compile(r"(?<!\$)\{+IMP_[A-Z0-9_]+\}+")
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")

DYNAMIC_PATHS = frozenset({
    "/etc/impromptu/cloud-provider.env",
    "/run/impromptu-bootstrap/ts.key",
    "/run/impromptu-bootstrap/db.pass",
    "/run/impromptu-bootstrap/db.url",
    "/run/impromptu-bootstrap/cfn.url",
    "/run/impromptu-bootstrap/domain.txt",
    "/run/impromptu-bootstrap/ts-owner.txt",
})

ALLOWED_STATIC_PREFIXES = ("/etc/", "/usr/local/libexec/")
ALLOWED_STATIC_MODES = frozenset({"0600", "0644", "0755"})

STAGE0_PLACEHOLDERS = (
    "IMP_CLOUD_PROVIDER",
    "IMP_CONNECT_MODE",
    "IMP_POSTGRES_MODE",
    "IMP_EGRESS_CAP_MB",
    "IMP_EGRESS_CONSERVE",
    "IMP_FREE_TIER_EXPIRES_MONTHS",
    "IMP_RELEASE_TAG",
    "IMP_RELEASE_BASE_URL",
    "IMP_CLOUD_BUNDLE_SHA256",
    "IMP_TS_HOSTNAME",
    "IMP_DB_HOST",
    "IMP_DB_PORT",
    "IMP_DB_NAME",
    "IMP_DB_USER",
    "IMP_DISK_CLASS",
    "IMP_ADMIN_SSH_KEY_PROVIDED",
    "IMP_TS_AUTH_KEY_B64",
    "IMP_DB_PASSWORD_B64",
    "IMP_DATABASE_URL_B64",
    "IMP_CFN_SIGNAL_URL_B64",
    "IMP_PUBLIC_DOMAIN_B64",
    "IMP_TS_OWNER_LOGIN_B64",
)

CFN_BEGIN = "# BEGIN GENERATED STAGE0 USERDATA"
CFN_END = "# END GENERATED STAGE0 USERDATA"

STAGE0_SCRIPT = r"""#!/usr/bin/env bash
set -euo pipefail
set +x
umask 077

ROOT="${IMP_STAGE0_ROOT:-}"
BOOT="${ROOT}/run/impromptu-bootstrap"
ENV_F="${ROOT}/etc/impromptu/cloud-provider.env"
PUB="${ROOT}/etc/impromptu/release-signing-key.pub"
BUNDLE="cloud-init.bundle.json"

die() { printf '[imp-stage0] error: %s\n' "$*" >&2; exit 1; }

cfn_fail() {
  [[ -s "${BOOT}/cfn.url" ]] || return 0
  python3 - "${BOOT}/cfn.url" "${BOOT}/cfn-f.json" "${BOOT}/cfn-f.cfg" <<'PY' || return 0
import json, pathlib, sys
u = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").strip()
if not u.startswith("https://") or any(c in u for c in '\r\n"\\'):
  sys.exit(1)
p = {"Status": "FAILURE", "Reason": "Impromptu stage0 verification failed", "UniqueId": "workbench_url", "Data": ""}
pathlib.Path(sys.argv[2]).write_text(json.dumps(p, separators=(",", ":")), encoding="utf-8")
pathlib.Path(sys.argv[3]).write_text(f'url = "{u}"\n', encoding="utf-8")
PY
  curl --proto '=https' --proto-redir '=https' --tlsv1.2 -fsS -X PUT \
    -H 'Content-Type:' --data-binary "@${BOOT}/cfn-f.json" \
    -K "${BOOT}/cfn-f.cfg" >/dev/null 2>&1 || true
}

on_exit() {
  local rc=$?
  if [[ "${rc}" -ne 0 ]]; then
    cfn_fail
    if [[ -d "${BOOT}" ]]; then
      find "${BOOT}" -type f -exec shred -u {} + 2>/dev/null || true
      rm -rf "${BOOT}"
    fi
    chmod 0600 "${ROOT}"/var/log/cloud-init*.log 2>/dev/null || true
  fi
}
trap on_exit EXIT

if ! command -v curl >/dev/null 2>&1 || ! command -v openssl >/dev/null 2>&1; then
  (umask 022 && apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ca-certificates curl openssl)
fi

read_env() {
  python3 - "${ENV_F}" "$1" <<'PY'
import pathlib, sys
for ln in pathlib.Path(sys.argv[1]).read_text(encoding="utf-8").splitlines():
  if ln.startswith(sys.argv[2] + "="):
    print(ln.split("=", 1)[1].strip())
    break
PY
}

BASE="$(read_env IMP_RELEASE_BASE_URL)"
BASE="${BASE%/}"
TAG="$(read_env IMP_RELEASE_TAG)"
PIN_SHA="$(read_env IMP_CLOUD_BUNDLE_SHA256)"

[[ "${BASE}" =~ ^https://[A-Za-z0-9._:-]+(/[A-Za-z0-9._~/-]*)?$ ]] || die "invalid release base URL"
[[ "${TAG}" =~ ^v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$ ]] || die "invalid release tag"
[[ "${PIN_SHA}" =~ ^[0-9a-f]{64}$ ]] || die "invalid pinned bundle sha256"
[[ -f "${PUB}" && ! -L "${PUB}" ]] || die "missing signing public key"
grep -qxF -- '-----BEGIN PUBLIC KEY-----' "${PUB}" || die "signing public key is unprovisioned"

openssl pkey -pubin -in "${PUB}" -outform DER -out "${BOOT}/pub.der" >/dev/null 2>&1 || die "invalid SPKI key"
python3 - "${BOOT}/pub.der" <<'PY' || die "signing key is not Ed25519 SPKI"
import pathlib, sys
d = pathlib.Path(sys.argv[1]).read_bytes()
sys.exit(0 if len(d) == 44 and d.startswith(bytes.fromhex("302a300506032b6570032100")) else 1)
PY

DL="${BASE}/download/${TAG}"
C=(--proto '=https' --proto-redir '=https' --tlsv1.2 -fsSL --retry 2 --retry-delay 2 --max-time 120)
curl "${C[@]}" -o "${BOOT}/SHA256SUMS" "${DL}/SHA256SUMS"
curl "${C[@]}" -o "${BOOT}/SHA256SUMS.sig" "${DL}/SHA256SUMS.sig"
[[ "$(wc -c < "${BOOT}/SHA256SUMS.sig" | tr -d '[:space:]')" == "64" ]] || die "invalid signature length"
openssl pkeyutl -verify -pubin -inkey "${PUB}" -rawin -in "${BOOT}/SHA256SUMS" -sigfile "${BOOT}/SHA256SUMS.sig" >/dev/null || die "SHA256SUMS.sig verification failed"

grep -qE "^${PIN_SHA} [ *]cloud-init\.bundle\.json$" "${BOOT}/SHA256SUMS" || die "bundle hash missing or mismatched in signed SHA256SUMS"
curl "${C[@]}" -o "${BOOT}/${BUNDLE}" "${DL}/${BUNDLE}"
printf '%s  %s\n' "${PIN_SHA}" "${BUNDLE}" > "${BOOT}/bundle.sha256"
(cd "${BOOT}" && sha256sum -c --strict bundle.sha256 >/dev/null) || die "bundle sha256 mismatch"

python3 - "${BOOT}/${BUNDLE}" "${ROOT:-/}" <<'PY' || die "bundle unpack rejected"
import json, os, pathlib, sys
doc = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
root = pathlib.Path(sys.argv[2])
if doc.get("schema_version") != 1 or not isinstance(doc.get("files"), list) or not doc["files"]:
  sys.exit(1)
os.umask(0o022)
validated = []
for item in doc["files"]:
  p, mode, content = item.get("path", ""), item.get("permissions", ""), item.get("content")
  if not isinstance(p, str) or not p.startswith(("/etc/", "/usr/local/libexec/")):
    sys.exit(1)
  if ".." in p.split("/") or "\\" in p or any(ord(c) < 0x20 for c in p):
    sys.exit(1)
  if mode not in ("0600", "0644", "0755") or not isinstance(content, str):
    sys.exit(1)
  if p == "/etc/impromptu/release-signing-key.pub":
    continue
  validated.append((root / p.lstrip("/"), int(mode, 8), content))
for dst, m, content in validated:
  if dst.is_symlink():
    sys.exit(1)
  dst.parent.mkdir(parents=True, exist_ok=True)
  tmp = dst.parent / f".{dst.name}.imp.{os.getpid()}"
  tmp.write_text(content, encoding="utf-8")
  os.chmod(tmp, m)
  os.replace(tmp, dst)
PY

if [[ "${IMP_STAGE0_NO_EXEC:-0}" == "1" ]]; then
  exit 0
fi
exec "${ROOT}/usr/local/libexec/impromptu-bootstrap.sh"
"""

STAGE0_HEADER = """#cloud-config
# Generated by tools/deploy/cloud/render.py from cloud-init.yaml.tmpl (do not edit).
disable_root: true
ssh_pwauth: false
package_update: false
package_upgrade: false
write_files:
  - path: /etc/impromptu/cloud-provider.env
    owner: root:root
    permissions: '0644'
    content: |
      IMP_CLOUD_PROVIDER={{IMP_CLOUD_PROVIDER}}
      IMP_CONNECT_MODE={{IMP_CONNECT_MODE}}
      IMP_POSTGRES_MODE={{IMP_POSTGRES_MODE}}
      IMP_PUBLIC_DOMAIN=
      IMP_EGRESS_CAP_MB={{IMP_EGRESS_CAP_MB}}
      IMP_EGRESS_CONSERVE={{IMP_EGRESS_CONSERVE}}
      IMP_FREE_TIER_EXPIRES_MONTHS={{IMP_FREE_TIER_EXPIRES_MONTHS}}
      IMP_RELEASE_TAG={{IMP_RELEASE_TAG}}
      IMP_RELEASE_BASE_URL={{IMP_RELEASE_BASE_URL}}
      IMP_CLOUD_BUNDLE_SHA256={{IMP_CLOUD_BUNDLE_SHA256}}
      IMP_TS_HOSTNAME={{IMP_TS_HOSTNAME}}
      IMP_TAILSCALE_OWNER_LOGIN=
      IMP_DB_HOST={{IMP_DB_HOST}}
      IMP_DB_PORT={{IMP_DB_PORT}}
      IMP_DB_NAME={{IMP_DB_NAME}}
      IMP_DB_USER={{IMP_DB_USER}}
      IMP_DISK_CLASS={{IMP_DISK_CLASS}}
      IMP_ADMIN_SSH_KEY_PROVIDED={{IMP_ADMIN_SSH_KEY_PROVIDED}}
  - path: /run/impromptu-bootstrap/ts.key
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_TS_AUTH_KEY_B64}}"
  - path: /run/impromptu-bootstrap/db.pass
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_DB_PASSWORD_B64}}"
  - path: /run/impromptu-bootstrap/db.url
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_DATABASE_URL_B64}}"
  - path: /run/impromptu-bootstrap/cfn.url
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_CFN_SIGNAL_URL_B64}}"
  - path: /run/impromptu-bootstrap/domain.txt
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_PUBLIC_DOMAIN_B64}}"
  - path: /run/impromptu-bootstrap/ts-owner.txt
    owner: root:root
    permissions: '0600'
    encoding: b64
    content: "{{IMP_TS_OWNER_LOGIN_B64}}"
  - path: /etc/impromptu/release-signing-key.pub
    owner: root:root
    permissions: '0644'
    content: |
__PUBKEY_INDENTED__
  - path: /run/impromptu-bootstrap/stage0.sh
    owner: root:root
    permissions: '0700'
    content: |
__STAGE0_INDENTED__
runcmd:
  - ["/run/impromptu-bootstrap/stage0.sh"]
"""


class TemplateError(RuntimeError):
  """Raised when template rendering or validation fails."""


def sha256_hex(data: bytes) -> str:
  return hashlib.sha256(data).hexdigest()


def _indent_block(text: str, spaces: int) -> str:
  pad = " " * spaces
  body = text.rstrip("\n")
  return "\n".join((pad + ln if ln else "") for ln in body.split("\n"))


def inspect_signing_key(pub_text: str) -> tuple[str, str]:
  """Return (status, sha256_hex) for release-signing-key.pub."""
  digest = sha256_hex(pub_text.encode("utf-8"))
  lines = [ln.strip() for ln in pub_text.splitlines()]
  if "-----BEGIN PUBLIC KEY-----" not in lines:
    if "# STATUS: UNPROVISIONED" not in lines:
      raise TemplateError(
          "release-signing-key.pub must either contain a pinned Ed25519 SPKI "
          "PEM or '# STATUS: UNPROVISIONED'"
      )
    return "unprovisioned", digest
  start = lines.index("-----BEGIN PUBLIC KEY-----")
  if "-----END PUBLIC KEY-----" not in lines[start + 1 :]:
    raise TemplateError("release-signing-key.pub missing END PUBLIC KEY footer")
  end = lines.index("-----END PUBLIC KEY-----", start + 1)
  b64 = "".join(lines[start + 1 : end])
  try:
    der = base64.b64decode(b64, validate=True)
  except ValueError as exc:
    raise TemplateError(
        f"invalid base64 in release-signing-key.pub: {exc}"
    ) from exc
  if len(der) != 44 or not der.startswith(ED25519_SPKI_PREFIX):
    raise TemplateError(
        "release-signing-key.pub must be a 44-byte RFC 8410 Ed25519 SPKI key"
    )
  return "pinned", digest


def expand_cloud_init_template(cloud_dir: pathlib.Path) -> str:
  """Expand all {{INCLUDE:<relpath>}} directives in cloud-init.yaml.tmpl."""
  tmpl = (cloud_dir / "cloud-init.yaml.tmpl").read_text(encoding="utf-8")

  def _repl(match: re.Match[str]) -> str:
    indent, rel = match.group(1), match.group(2)
    if rel.startswith("/") or ".." in rel.split("/"):
      raise TemplateError(f"disallowed include path: {rel}")
    target = cloud_dir / rel
    if not target.is_file():
      raise TemplateError(f"missing included file: {rel}")
    return _indent_block(target.read_text(encoding="utf-8"), len(indent))

  expanded = INCLUDE_RE.sub(_repl, tmpl)
  if "{{INCLUDE:" in expanded:
    raise TemplateError("unexpanded {{INCLUDE:...}} directive remained")
  return expanded


def parse_write_files(expanded_yaml: str) -> list[dict[str, str]]:
  """Parse the canonical write_files section using pure stdlib Python."""
  lines = expanded_yaml.splitlines()
  try:
    idx = lines.index("write_files:") + 1
  except ValueError as exc:
    raise TemplateError("cloud-init.yaml.tmpl missing write_files:") from exc

  entries: list[dict[str, str]] = []
  n = len(lines)
  while idx < n:
    line = lines[idx]
    if not line.strip():
      idx += 1
      continue
    if not line.startswith("  "):
      break
    if not line.startswith("  - path: "):
      raise TemplateError(f"unexpected write_files line {idx + 1}: {line!r}")
    entry: dict[str, str] = {"path": line[len("  - path: ") :].strip()}
    idx += 1
    while idx < n:
      cur = lines[idx]
      if not cur.strip():
        idx += 1
        continue
      if not cur.startswith("    "):
        break
      if cur == "    content: |":
        idx += 1
        block: list[str] = []
        while idx < n:
          bl = lines[idx]
          if not bl:
            block.append("")
            idx += 1
          elif bl.startswith("      "):
            block.append(bl[6:])
            idx += 1
          else:
            break
        while block and not block[-1]:
          block.pop()
        entry["content"] = "\n".join(block) + "\n"
      else:
        key, sep, val = cur[4:].partition(":")
        if not sep:
          raise TemplateError(f"malformed write_files field at line {idx + 1}")
        val = val.strip()
        if len(val) >= 2 and val[0] == val[-1] and val[0] in ("'", '"'):
          val = val[1:-1]
        entry[key.strip()] = val
        idx += 1
    entries.append(entry)
  return entries


def build_static_bundle(cloud_dir: pathlib.Path) -> tuple[bytes, str]:
  """Build deterministic cloud-init.bundle.json bytes and its SHA-256 hex."""
  expanded = expand_cloud_init_template(cloud_dir)
  files: list[dict[str, str]] = []
  for entry in parse_write_files(expanded):
    path = entry["path"]
    if path in DYNAMIC_PATHS:
      continue
    if not path.startswith(ALLOWED_STATIC_PREFIXES) or ".." in path.split("/"):
      raise TemplateError(f"disallowed static write_files path: {path}")
    mode = entry.get("permissions", "")
    if mode not in ALLOWED_STATIC_MODES:
      raise TemplateError(f"disallowed mode {mode!r} for {path}")
    if entry.get("owner") != "root:root":
      raise TemplateError(f"static file {path} must be owned by root:root")
    files.append({
        "content": entry["content"],
        "owner": "root:root",
        "path": path,
        "permissions": mode,
    })
  files.sort(key=lambda item: item["path"])
  payload = {
      "files": files,
      "schema_version": 1,
      "source": "tools/deploy/cloud/cloud-init.yaml.tmpl",
  }
  raw = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
  return raw, sha256_hex(raw)


def render_stage0_template(cloud_dir: pathlib.Path) -> str:
  """Render the shared cloud-init-stage0.yaml.tmpl with pinned public key."""
  pub_text = (cloud_dir / "release-signing-key.pub").read_text(encoding="utf-8")
  inspect_signing_key(pub_text)
  # Use literal sentinel replacement (never str.format) so {{IMP_*}} stays
  # double-braced for AWS, GCP, and Azure template substitution.
  out = STAGE0_HEADER.replace(
      "__PUBKEY_INDENTED__", _indent_block(pub_text, 6)
  ).replace("__STAGE0_INDENTED__", _indent_block(STAGE0_SCRIPT, 6))
  for key in STAGE0_PLACEHOLDERS:
    token = "{{" + key + "}}"
    if out.count(token) != 1:
      raise TemplateError(
          f"stage0 template expected exactly one {token}, got"
          f" {out.count(token)}"
      )
  return out


def render_cfn_userdata_sub(
    stage0_tmpl: str,
    release_tag: str,
    release_base_url: str,
    bundle_sha256: str,
) -> str:
  """Convert stage0 template into a CloudFormation Fn::Sub string body."""
  # Escape literal shell ${...} expansions for CloudFormation Fn::Sub first.
  escaped = stage0_tmpl.replace("${", "${!")
  mapping = {
      "IMP_CLOUD_PROVIDER": "aws",
      "IMP_CONNECT_MODE": "${ConnectMode}",
      "IMP_POSTGRES_MODE": "${PostgresMode}",
      "IMP_EGRESS_CAP_MB": "0",
      "IMP_EGRESS_CONSERVE": "false",
      "IMP_FREE_TIER_EXPIRES_MONTHS": "12",
      "IMP_RELEASE_TAG": release_tag,
      "IMP_RELEASE_BASE_URL": release_base_url,
      "IMP_CLOUD_BUNDLE_SHA256": bundle_sha256,
      "IMP_TS_HOSTNAME": "${TailscaleHostname}",
      "IMP_DB_HOST": "${DbHost}",
      "IMP_DB_PORT": "5432",
      "IMP_DB_NAME": "impromptu",
      "IMP_DB_USER": "impromptu",
      "IMP_DISK_CLASS": "ssd",
      "IMP_ADMIN_SSH_KEY_PROVIDED": "false",
      "IMP_TS_AUTH_KEY_B64": "${TailscaleAuthKeyB64}",
      "IMP_DB_PASSWORD_B64": "${RdsPasswordB64}",
      "IMP_DATABASE_URL_B64": "",
      "IMP_CFN_SIGNAL_URL_B64": "${CfnSignalUrlB64}",
      "IMP_PUBLIC_DOMAIN_B64": "${DomainNameB64}",
      "IMP_TS_OWNER_LOGIN_B64": "${TailscaleOwnerLoginB64}",
  }
  out = escaped
  for key, val in mapping.items():
    token = "{{" + key + "}}"
    if token not in out:
      raise TemplateError(f"missing placeholder {token} in stage0 template")
    out = out.replace(token, val)
  leftovers = sorted(set(LEFTOVER_IMP_PLACEHOLDER_RE.findall(out)))
  if leftovers or "{{" in out or "}}" in out:
    raise TemplateError(
        f"unreplaced placeholder in rendered AWS UserData: {leftovers}"
    )
  return out


def worst_case_cfn_userdata_bytes(cfn_sub_body: str) -> int:
  """Compute raw (pre-Fn::Base64) AWS UserData bytes at max parameter lengths."""

  def _b64_len(n: int) -> str:
    return "A" * (4 * ((n + 2) // 3))

  sample = {
      "ConnectMode": "tailscale",
      "PostgresMode": "local",
      "TailscaleHostname": "a" * 32,
      "DbHost": "d" * 253,
      "TailscaleAuthKeyB64": _b64_len(256),
      "RdsPasswordB64": _b64_len(128),
      "CfnSignalUrlB64": _b64_len(1024),
      "DomainNameB64": _b64_len(253),
      "TailscaleOwnerLoginB64": _b64_len(254),
  }
  rendered = cfn_sub_body
  for key, val in sample.items():
    token = "${" + key + "}"
    if token not in rendered:
      raise TemplateError(
          f"missing Fn::Sub variable {token} in rendered AWS UserData"
      )
    rendered = rendered.replace(token, val)
  unresolved = sorted(set(re.findall(r"\$\{([^!}]+)\}", rendered)))
  if unresolved:
    raise TemplateError(
        f"unresolved Fn::Sub variables in AWS UserData: {unresolved}"
    )
  rendered = rendered.replace("${!", "${")
  return len(rendered.encode("utf-8"))


def update_cfn_text(cfn_text: str, cfn_sub_body: str) -> str:
  """Replace the generated UserData block inside aws/cloudformation.yaml."""
  pat = re.compile(
      r"(?ms)^([ ]*)"
      + re.escape(CFN_BEGIN)
      + r"\n.*?^[ ]*"
      + re.escape(CFN_END)
      + r"$"
  )
  match = pat.search(cfn_text)
  if not match:
    raise TemplateError("cloudformation.yaml missing GENERATED STAGE0 markers")
  indent = match.group(1)
  block = (
      f"{indent}{CFN_BEGIN}\n"
      f"{indent}- |\n"
      f"{_indent_block(cfn_sub_body, len(indent) + 2)}\n"
      f"{indent}{CFN_END}"
  )
  return cfn_text[: match.start()] + block + cfn_text[match.end() :]


def update_bicep_text(
    bicep_text: str,
    release_tag: str,
    release_base_url: str,
    bundle_sha256: str,
) -> str:
  """Sync pinned releaseTag, releaseBaseUrl, and cloudBundleSha256 in Bicep."""
  out = bicep_text
  for name, val in (
      ("releaseTag", release_tag),
      ("releaseBaseUrl", release_base_url),
      ("cloudBundleSha256", bundle_sha256),
  ):
    pat = re.compile(rf"(?m)^var {name} = '[^']*'$")
    out, count = pat.subn(f"var {name} = '{val}'", out)
    if count != 1:
      raise TemplateError(f"main.bicep expected exactly one `var {name}` line")
  return out


def update_arm_text(
    arm_text: str,
    stage0_tmpl: str,
    release_tag: str,
    release_base_url: str,
    bundle_sha256: str,
) -> str:
  """Sync pinned variables and inlined stage0 template in azuredeploy.json."""
  doc = json.loads(arm_text)
  variables = doc["variables"]
  variables["releaseTag"] = release_tag
  variables["releaseBaseUrl"] = release_base_url
  variables["cloudBundleSha256"] = bundle_sha256
  variables["cloudInitStage0Template"] = stage0_tmpl
  return json.dumps(doc, indent=2) + "\n"


# All three providers deploy strictly via local/standalone scripts fetching
# Ed25519-signed GitHub release assets (no S3 mirror or console redirect URLs).
def update_manifest_doc(
    manifest: dict[str, Any],
    release_tag: str,
    pub_status: str,
    pub_sha256: str,
    bundle_sha256: str,
    stage0_sha256: str,
    cfn_sha256: str,
    arm_sha256: str,
    *,
    stage_release: bool = False,
) -> str:
  """Return canonical JSON for manifest.json with updated tag and digests."""
  doc = json.loads(json.dumps(manifest))
  doc["release_tag"] = release_tag
  doc["signing"]["public_key_status"] = pub_status
  doc["signing"]["public_key_sha256"] = pub_sha256
  doc["artifacts"]["cloud_init_bundle_sha256"] = bundle_sha256
  doc["artifacts"]["cloud_init_stage0_sha256"] = stage0_sha256
  doc["artifacts"]["cloudformation_sha256"] = cfn_sha256
  doc["artifacts"]["azuredeploy_sha256"] = arm_sha256

  base_url = doc["release_base_url"].rstrip("/")
  dl_prefix = (
      f"{base_url}/download/{release_tag}"
      if stage_release
      else f"{base_url}/latest/download"
  )
  doc["providers"]["aws"]["template_url"] = f"{dl_prefix}/cloudformation.yaml"
  doc["providers"]["azure"]["template_url"] = f"{dl_prefix}/azuredeploy.json"
  return json.dumps(doc, indent=2, ensure_ascii=False) + "\n"


def render_full_cloud_init(
    cloud_dir: pathlib.Path,
    provider: str,
    postgres_mode: str,
    connect_mode: str,
    release_tag: str | None = None,
) -> str:
  """Render a complete expanded #cloud-config for schema checks and E2E."""
  manifest = json.loads(
      (cloud_dir / "manifest.json").read_text(encoding="utf-8")
  )
  if provider not in manifest["providers"]:
    raise TemplateError(f"unknown provider: {provider}")
  pinfo = manifest["providers"][provider]
  allowed_pg = {m["id"] for m in pinfo["postgres_modes"]}
  if postgres_mode not in allowed_pg:
    raise TemplateError(
        f"invalid postgres_mode {postgres_mode!r} for {provider}: "
        f"expected one of {sorted(allowed_pg)}"
    )
  if connect_mode not in ("tailscale", "pairing"):
    raise TemplateError(f"invalid connect_mode: {connect_mode}")
  tag = release_tag or manifest["release_tag"]
  if not SEMVER_RE.fullmatch(tag):
    raise TemplateError(f"invalid release tag: {tag}")

  expanded = expand_cloud_init_template(cloud_dir)
  values = {
      "IMP_CLOUD_PROVIDER": provider,
      "IMP_CONNECT_MODE": connect_mode,
      "IMP_POSTGRES_MODE": postgres_mode,
      "IMP_EGRESS_CAP_MB": str(pinfo["egress_cap_mb"]),
      "IMP_EGRESS_CONSERVE": (
          "true" if pinfo["egress_conserve_default"] else "false"
      ),
      "IMP_FREE_TIER_EXPIRES_MONTHS": str(pinfo["free_tier_expires_months"]),
      "IMP_RELEASE_TAG": tag,
      "IMP_RELEASE_BASE_URL": manifest["release_base_url"],
      "IMP_TS_HOSTNAME": "imp",
      "IMP_DB_HOST": "",
      "IMP_DB_PORT": "5432",
      "IMP_DB_NAME": "impromptu",
      "IMP_DB_USER": "impromptu",
      "IMP_DISK_CLASS": pinfo["compute"]["disk_class"],
      "IMP_ADMIN_SSH_KEY_PROVIDED": "false",
      "IMP_TS_AUTH_KEY_B64": "",
      "IMP_DB_PASSWORD_B64": "",
      "IMP_DATABASE_URL_B64": "",
      "IMP_CFN_SIGNAL_URL_B64": "",
      "IMP_PUBLIC_DOMAIN_B64": "",
      "IMP_TS_OWNER_LOGIN_B64": "",
  }
  for key, val in values.items():
    token = "{{" + key + "}}"
    if token not in expanded:
      raise TemplateError(f"missing placeholder {token} in cloud-init template")
    expanded = expanded.replace(token, val)
  # Only Caddyfile runtime placeholders may remain inside the rendered YAML.
  leftovers = (
      set(re.findall(r"\{\{[A-Z0-9_]+\}\}", expanded))
      | set(LEFTOVER_IMP_PLACEHOLDER_RE.findall(expanded))
  ) - {
      "{{IMP_CADDY_HOST}}",
      "{{IMP_CADDY_TLS_ISSUER}}",
  }
  if leftovers:
    raise TemplateError(f"unreplaced placeholders: {sorted(leftovers)}")
  return expanded


def compute_outputs(
    cloud_dir: pathlib.Path,
    tag_override: str | None = None,
    *,
    stage_release: bool = False,
) -> tuple[dict[str, str], bytes, int]:
  """Compute expected rendered file contents, bundle bytes, and max UserData."""
  manifest_path = cloud_dir / "manifest.json"
  manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
  tag = tag_override or manifest["release_tag"]
  if not SEMVER_RE.fullmatch(tag):
    raise TemplateError(f"invalid release tag: {tag}")
  base_url = manifest["release_base_url"]

  pub_text = (cloud_dir / "release-signing-key.pub").read_text(encoding="utf-8")
  pub_status, pub_sha = inspect_signing_key(pub_text)
  bundle_bytes, bundle_sha = build_static_bundle(cloud_dir)
  stage0_tmpl = render_stage0_template(cloud_dir)
  stage0_sha = sha256_hex(stage0_tmpl.encode("utf-8"))

  cfn_sub = render_cfn_userdata_sub(stage0_tmpl, tag, base_url, bundle_sha)
  max_ud = worst_case_cfn_userdata_bytes(cfn_sub)
  if max_ud > MAX_AWS_USERDATA_BYTES:
    raise TemplateError(
        f"worst-case AWS UserData {max_ud} bytes exceeds "
        f"{MAX_AWS_USERDATA_BYTES} byte (14 KiB) cap"
    )

  cfn_text = update_cfn_text(
      (cloud_dir / "aws" / "cloudformation.yaml").read_text(encoding="utf-8"),
      cfn_sub,
  )
  cfn_bytes = len(cfn_text.encode("utf-8"))
  if cfn_bytes > MAX_AWS_TEMPLATE_BYTES:
    raise TemplateError(
        f"rendered cloudformation.yaml ({cfn_bytes} bytes) exceeds "
        f"{MAX_AWS_TEMPLATE_BYTES} byte direct --template-file cap"
    )
  bicep_text = update_bicep_text(
      (cloud_dir / "azure" / "main.bicep").read_text(encoding="utf-8"),
      tag,
      base_url,
      bundle_sha,
  )
  arm_text = update_arm_text(
      (cloud_dir / "azure" / "azuredeploy.json").read_text(encoding="utf-8"),
      stage0_tmpl,
      tag,
      base_url,
      bundle_sha,
  )
  manifest_text = update_manifest_doc(
      manifest,
      tag,
      pub_status,
      pub_sha,
      bundle_sha,
      stage0_sha,
      sha256_hex(cfn_text.encode("utf-8")),
      sha256_hex(arm_text.encode("utf-8")),
      stage_release=stage_release,
  )
  outputs = {
      "cloud-init-stage0.yaml.tmpl": stage0_tmpl,
      "aws/cloudformation.yaml": cfn_text,
      "azure/main.bicep": bicep_text,
      "azure/azuredeploy.json": arm_text,
      "manifest.json": manifest_text,
  }
  return outputs, bundle_bytes, max_ud


def main(argv: list[str] | None = None) -> int:
  ap = argparse.ArgumentParser(description=__doc__)
  ap.add_argument(
      "--cloud-dir",
      default=str(pathlib.Path(__file__).resolve().parent),
      help="Path to tools/deploy/cloud directory",
  )
  ap.add_argument(
      "--check",
      action="store_true",
      help="Verify rendered templates and manifest hashes are up to date",
  )
  ap.add_argument(
      "--tag",
      default=None,
      help="Optional release semver tag override (vX.Y.Z[-prerelease])",
  )
  ap.add_argument(
      "--stage-release",
      action="store_true",
      help=(
          "Write tag-pinned release assets into --out-dir without editing repo"
      ),
  )
  ap.add_argument(
      "--out-dir", default=None, help="Output dir for --stage-release"
  )
  ap.add_argument(
      "--render",
      action="store_true",
      help="Print expanded full cloud-init YAML for one matrix combination",
  )
  ap.add_argument("--provider", choices=("aws", "gcp", "azure"), default="aws")
  ap.add_argument("--postgres-mode", default="local")
  ap.add_argument(
      "--connect-mode", choices=("tailscale", "pairing"), default="tailscale"
  )
  args = ap.parse_args(argv)
  cloud_dir = pathlib.Path(args.cloud_dir).resolve()

  try:
    if args.render:
      sys.stdout.write(
          render_full_cloud_init(
              cloud_dir,
              args.provider,
              args.postgres_mode,
              args.connect_mode,
              args.tag,
          )
      )
      return 0

    outputs, bundle_bytes, max_ud = compute_outputs(
        cloud_dir,
        args.tag,
        stage_release=args.stage_release,
    )

    if args.stage_release:
      if not args.out_dir or not args.tag:
        raise TemplateError("--stage-release requires both --tag and --out-dir")
      out_dir = pathlib.Path(args.out_dir)
      out_dir.mkdir(parents=True, exist_ok=True)
      (out_dir / "azuredeploy.json").write_text(
          outputs["azure/azuredeploy.json"], encoding="utf-8"
      )
      (out_dir / "cloud-init.bundle.json").write_bytes(bundle_bytes)
      (out_dir / "cloudformation.yaml").write_text(
          outputs["aws/cloudformation.yaml"], encoding="utf-8"
      )
      (out_dir / "manifest.json").write_text(
          outputs["manifest.json"], encoding="utf-8"
      )
      print(
          f"Staged cloud release assets for {args.tag} into {out_dir} "
          f"(bundle_sha256={sha256_hex(bundle_bytes)}, "
          f"max_aws_userdata_bytes={max_ud})."
      )
      return 0

    if args.check:
      drifted = []
      for rel, expected in outputs.items():
        path = cloud_dir / rel
        if not path.is_file() or path.read_text(encoding="utf-8") != expected:
          drifted.append(rel)
      if drifted:
        print(
            "tools/deploy/cloud/ drift detected (run `python3"
            " tools/deploy/cloud/render.py`): "
            + ", ".join(drifted),
            file=sys.stderr,
        )
        return 1
      print(
          "OK: tools/deploy/cloud/ rendered artifacts match "
          f"(bundle_sha256={sha256_hex(bundle_bytes)}, "
          f"max_aws_userdata_bytes={max_ud}/{MAX_AWS_USERDATA_BYTES})."
      )
      return 0

    for rel, content in outputs.items():
      path = cloud_dir / rel
      path.parent.mkdir(parents=True, exist_ok=True)
      path.write_text(content, encoding="utf-8")
    print(
        f"Rendered {len(outputs)} tools/deploy/cloud/ artifacts "
        f"(bundle_sha256={sha256_hex(bundle_bytes)}, "
        f"max_aws_userdata_bytes={max_ud}/{MAX_AWS_USERDATA_BYTES})."
    )
    return 0
  except TemplateError as exc:
    print(f"render.py error: {exc}", file=sys.stderr)
    return 1


if __name__ == "__main__":
  sys.exit(main())
