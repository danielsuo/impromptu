#!/usr/bin/env python3
"""Deterministic T-CLOUD-01..03 verification suite for tools/deploy/cloud/ & release.

Exercises static policy/schema invariants across AWS, GCP, and Azure templates,
1:1 manifest.json parameter bijection, 3-way stage0 cloud-init parity, AWS raw
UserData <= 14 KiB, IMDS/WireServer nftables DNS/NTP exemptions, egress meter
thresholds/reboot/month rollover, gcp/launch.sh secret hygiene, and live
OpenSSL Ed25519 + local mock HTTPS adversarial release/stage0/signing flows.
"""

from __future__ import annotations

import base64
import functools
import hashlib
import http.server
import importlib
import importlib.util
import io
import json
import os
import pathlib
import platform
import re
import shutil
import ssl
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import tomllib
from typing import Any
import unittest

yaml: Any = (
    importlib.import_module("yaml")
    if importlib.util.find_spec("yaml") is not None
    else None
)

CLOUD_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = CLOUD_DIR.parent.parent.parent
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
MIB = 1024 * 1024

_SPEC = importlib.util.spec_from_file_location(
    "cloud_render", CLOUD_DIR / "render.py"
)
assert _SPEC is not None and _SPEC.loader is not None
render = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(render)


def _load_cfn_yaml(text: str) -> dict[str, Any]:
  """Parse CloudFormation YAML preserving short-form intrinsic function tags."""
  assert yaml is not None

  class _CfnLoader(yaml.SafeLoader):
    pass

  def _construct_tag(
      loader: yaml.SafeLoader, tag_suffix: str, node: yaml.Node
  ) -> dict[str, Any]:
    key = (
        tag_suffix
        if tag_suffix in ("Ref", "Condition")
        else f"Fn::{tag_suffix}"
    )
    if isinstance(node, yaml.ScalarNode):
      val: Any = loader.construct_scalar(node)
    elif isinstance(node, yaml.SequenceNode):
      val = loader.construct_sequence(node, deep=True)
    elif isinstance(node, yaml.MappingNode):
      val = loader.construct_mapping(node, deep=True)
    else:
      raise TypeError(f"unexpected YAML node: {node!r}")
    return {key: val}

  _CfnLoader.add_multi_constructor("!", _construct_tag)
  return yaml.load(text, Loader=_CfnLoader)


def _parse_kv_conf(text: str) -> dict[str, str]:
  out: dict[str, str] = {}
  for raw in text.splitlines():
    line = raw.strip()
    if not line or line.startswith("#"):
      continue
    k, v = line.split("=", 1)
    out[k.strip()] = v.strip()
  return out


def _parse_systemd_unit(text: str) -> dict[str, dict[str, list[str]]]:
  """Parse a systemd unit file into section -> directive -> list of values."""
  sections: dict[str, dict[str, list[str]]] = {}
  cur = ""
  for raw in text.splitlines():
    line = raw.strip()
    if not line or line.startswith(("#", ";")):
      continue
    if line.startswith("[") and line.endswith("]"):
      cur = line[1:-1]
      sections.setdefault(cur, {})
      continue
    if not cur or "=" not in line:
      raise AssertionError(f"malformed systemd line: {raw!r}")
    k, v = line.split("=", 1)
    sections[cur].setdefault(k.strip(), []).append(v.strip())
  return sections


def _static_files_map() -> dict[str, dict[str, str]]:
  bundle_bytes, _ = render.build_static_bundle(CLOUD_DIR)
  doc = json.loads(bundle_bytes.decode("utf-8"))
  return {item["path"]: item for item in doc["files"]}


def _run(
    cmd: list[str],
    *,
    env: dict[str, str] | None = None,
    cwd: pathlib.Path | None = None,
    input_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
  return subprocess.run(
      cmd,
      env=env,
      cwd=str(cwd) if cwd else None,
      input=input_text,
      text=True,
      capture_output=True,
      check=False,
  )


def _is_prime_order_ed25519(raw: bytes) -> bool:
  """Verify RFC 8032 canonical encoding, 8*P != O, and L*P == O."""
  if len(raw) != 32:
    return False
  p = (1 << 255) - 19
  d = (-121665 * pow(121666, p - 2, p)) % p
  order = (1 << 252) + 27742317777372353535851937790883648493
  y = int.from_bytes(raw, "little")
  sign = (y >> 255) & 1
  y &= (1 << 255) - 1
  if y >= p:
    return False
  u = (y * y - 1) % p
  v = (d * y * y + 1) % p
  x2 = (u * pow(v, p - 2, p)) % p
  if x2 == 0:
    return False
  x = pow(x2, (p + 3) // 8, p)
  if (x * x - x2) % p != 0:
    x = (x * pow(2, (p - 1) // 4, p)) % p
    if (x * x - x2) % p != 0:
      return False
  if (x & 1) != sign:
    x = p - x

  def _add(
      pt1: tuple[int, int, int, int], pt2: tuple[int, int, int, int]
  ) -> tuple[int, int, int, int]:
    x1, y1, z1, t1 = pt1
    x2_, y2, z2, t2 = pt2
    a = ((y1 - x1) * (y2 - x2_)) % p
    b = ((y1 + x1) * (y2 + x2_)) % p
    c = (2 * d * t1 * t2) % p
    dd = (2 * z1 * z2) % p
    e, f, g, h = (b - a) % p, (dd - c) % p, (dd + c) % p, (b + a) % p
    return ((e * f) % p, (g * h) % p, (f * g) % p, (e * h) % p)

  def _mul(scalar: int, pt: tuple[int, int, int, int]):
    acc = (0, 1, 1, 0)
    cur = pt
    while scalar > 0:
      if scalar & 1:
        acc = _add(acc, cur)
      cur = _add(cur, cur)
      scalar >>= 1
    return acc

  def _is_id(pt: tuple[int, int, int, int]) -> bool:
    return pt[0] % p == 0 and (pt[1] - pt[2]) % p == 0

  point = (x, y, 1, (x * y) % p)
  return (not _is_id(_mul(8, point))) and _is_id(_mul(order, point))


class _QuietHandler(http.server.SimpleHTTPRequestHandler):

  def log_message(self, format: str, *args: Any) -> None:  # pylint: disable=redefined-builtin
    pass


class _LocalHttpsServer:
  """Ephemeral TLS 1.2+ HTTPS server over 127.0.0.1 for T-CLOUD-02."""

  def __init__(self, root: pathlib.Path, cert_dir: pathlib.Path) -> None:
    self.root = root
    self.cert = cert_dir / "srv.crt"
    self.key = cert_dir / "srv.key"
    self.requests: list[str] = []
    res = _run([
        "openssl",
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-keyout",
        str(self.key),
        "-out",
        str(self.cert),
        "-days",
        "1",
        "-subj",
        "/CN=127.0.0.1",
        "-addext",
        "subjectAltName=IP:127.0.0.1",
    ])
    if res.returncode != 0:
      raise RuntimeError(f"openssl req failed: {res.stderr}")

    requests = self.requests

    class _RecordingHandler(_QuietHandler):

      def do_GET(self) -> None:  # pylint: disable=invalid-name
        requests.append(self.path)
        super().do_GET()

    handler = functools.partial(_RecordingHandler, directory=str(root))
    self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.load_cert_chain(certfile=str(self.cert), keyfile=str(self.key))
    self.httpd.socket = ctx.wrap_socket(self.httpd.socket, server_side=True)
    self.port = self.httpd.server_address[1]
    self.base_url = f"https://127.0.0.1:{self.port}"
    self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)

  def __enter__(self) -> "_LocalHttpsServer":
    self.thread.start()
    return self

  def __exit__(self, *_: Any) -> None:
    self.httpd.shutdown()
    self.httpd.server_close()
    self.thread.join(timeout=5)


class CloudTemplatesTest(unittest.TestCase):

  @classmethod
  def setUpClass(cls) -> None:
    super().setUpClass()
    cls.manifest = json.loads(
        (CLOUD_DIR / "manifest.json").read_text(encoding="utf-8")
    )
    cls.static_files = _static_files_map()

  def test_render_check_and_zero_rust_crates(self) -> None:
    self.assertEqual(render.main(["--cloud-dir", str(CLOUD_DIR), "--check"]), 0)
    for path in CLOUD_DIR.rglob("*"):
      if path.is_file():
        self.assertNotEqual(path.name, "Cargo.toml")
        self.assertNotEqual(path.suffix, ".rs")
        raw = path.read_bytes()
        self.assertNotIn(b"\t", raw, f"literal tab in {path}")
        self.assertTrue(
            raw.endswith(b"\n"), f"missing trailing newline: {path}"
        )

  def test_render_stage_release_deterministic(self) -> None:
    with tempfile.TemporaryDirectory() as td:
      out1 = pathlib.Path(td) / "a"
      out2 = pathlib.Path(td) / "b"
      for out in (out1, out2):
        rc = render.main([
            "--cloud-dir",
            str(CLOUD_DIR),
            "--stage-release",
            "--tag",
            "v1.2.3-rc.1",
            "--out-dir",
            str(out),
        ])
        self.assertEqual(rc, 0)
      expected = {
          "azuredeploy.json",
          "cloud-init.bundle.json",
          "cloudformation.yaml",
          "manifest.json",
      }
      self.assertEqual({p.name for p in out1.iterdir()}, expected)
      for name in expected:
        self.assertEqual((out1 / name).read_bytes(), (out2 / name).read_bytes())
      m = json.loads((out1 / "manifest.json").read_text(encoding="utf-8"))
      self.assertEqual(m["release_tag"], "v1.2.3-rc.1")
      self.assertEqual(m["artifacts"]["azuredeploy_asset"], "azuredeploy.json")
      self.assertIn("v1.2.3-rc.1", m["providers"]["aws"]["template_url"])
      self.assertIn("v1.2.3-rc.1", m["providers"]["aws"]["default_launch_url"])
      self.assertIn("v1.2.3-rc.1", m["providers"]["azure"]["template_url"])
      bundle_sha = render.sha256_hex(
          (out1 / "cloud-init.bundle.json").read_bytes()
      )
      self.assertEqual(
          m["artifacts"]["cloudformation_sha256"],
          render.sha256_hex((out1 / "cloudformation.yaml").read_bytes()),
      )
      self.assertEqual(
          m["artifacts"]["azuredeploy_sha256"],
          render.sha256_hex((out1 / "azuredeploy.json").read_bytes()),
      )
      self.assertEqual(m["artifacts"]["cloud_init_bundle_sha256"], bundle_sha)
      staged_cfn = (out1 / "cloudformation.yaml").read_text(encoding="utf-8")
      self.assertIn("IMP_RELEASE_TAG=v1.2.3-rc.1\n", staged_cfn)
      self.assertIn(f"IMP_CLOUD_BUNDLE_SHA256={bundle_sha}\n", staged_cfn)
      staged_arm = json.loads(
          (out1 / "azuredeploy.json").read_text(encoding="utf-8")
      )
      self.assertEqual(staged_arm["variables"]["releaseTag"], "v1.2.3-rc.1")
      self.assertEqual(staged_arm["variables"]["cloudBundleSha256"], bundle_sha)

  @unittest.skipUnless(yaml is not None, "PyYAML required")
  def test_stdlib_parser_matches_pyyaml_and_full_matrix(self) -> None:
    expanded = render.expand_cloud_init_template(CLOUD_DIR)
    parsed_std = render.parse_write_files(expanded)
    parsed_yaml = yaml.safe_load(expanded)["write_files"]
    self.assertEqual(parsed_std, parsed_yaml)

    matrix = [
        ("aws", "local"),
        ("aws", "rds"),
        ("gcp", "local"),
        ("gcp", "external"),
        ("azure", "local"),
        ("azure", "flexible"),
    ]
    ci_bin = shutil.which("cloud-init")
    for provider, pg_mode in matrix:
      for conn in ("tailscale", "pairing"):
        txt = render.render_full_cloud_init(CLOUD_DIR, provider, pg_mode, conn)
        self.assertTrue(txt.startswith("#cloud-config\n"))
        doc = yaml.safe_load(txt)
        self.assertIs(doc["disable_root"], True)
        self.assertIs(doc["ssh_pwauth"], False)
        self.assertEqual(
            doc["runcmd"], [["/usr/local/libexec/impromptu-bootstrap.sh"]]
        )
        if ci_bin:
          with tempfile.NamedTemporaryFile(
              "w", suffix=".yaml", delete=False
          ) as tf:
            tf.write(txt)
            tpath = tf.name
          try:
            res = _run([ci_bin, "schema", "--config-file", tpath])
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
          finally:
            os.unlink(tpath)

  def test_t_cloud_01_1gib_profile_pg_systemd_and_zero_compile(self) -> None:
    pg = _parse_kv_conf(
        (CLOUD_DIR / "postgresql-1gib.conf").read_text(encoding="utf-8")
    )
    self.assertEqual(pg["listen_addresses"], "'127.0.0.1'")
    self.assertEqual(pg["port"], "5432")
    self.assertEqual(pg["password_encryption"], "'scram-sha-256'")
    self.assertEqual(pg["shared_buffers"], "128MB")
    self.assertEqual(pg["work_mem"], "4MB")
    self.assertEqual(pg["maintenance_work_mem"], "32MB")
    self.assertEqual(pg["autovacuum_work_mem"], "16MB")
    self.assertEqual(pg["effective_cache_size"], "384MB")
    self.assertEqual(pg["max_connections"], "20")
    self.assertEqual(pg["superuser_reserved_connections"], "2")
    self.assertEqual(pg["wal_compression"], "zstd")
    self.assertEqual(pg["fsync"], "on")
    self.assertEqual(pg["synchronous_commit"], "on")
    self.assertEqual(pg["full_page_writes"], "on")
    self.assertEqual(pg["log_statement"], "'none'")

    sysctl = _parse_kv_conf(
        self.static_files["/etc/sysctl.d/99-impromptu-1gib.conf"]["content"]
    )
    self.assertEqual(sysctl["vm.swappiness"], "20")
    self.assertEqual(sysctl["vm.vfs_cache_pressure"], "100")
    self.assertEqual(sysctl["vm.dirty_background_bytes"], "16777216")
    self.assertEqual(sysctl["vm.dirty_bytes"], "67108864")

    zram = _parse_kv_conf(self.static_files["/etc/default/zramswap"]["content"])
    self.assertEqual(zram, {"ALGO": "zstd", "SIZE": "256", "PRIORITY": "100"})

    pg_drop = _parse_systemd_unit(
        self.static_files[
            "/etc/systemd/system/postgresql@16-main.service.d/99-impromptu-1gib.conf"
        ]["content"]
    )["Service"]
    self.assertEqual(pg_drop["MemoryHigh"], ["288M"])
    self.assertEqual(pg_drop["MemoryMax"], ["352M"])
    self.assertEqual(pg_drop["OOMScoreAdjust"], ["-500"])

    for daemon in ("tailscaled", "caddy"):
      drop = _parse_systemd_unit(
          self.static_files[
              f"/etc/systemd/system/{daemon}.service.d/99-impromptu-1gib.conf"
          ]["content"]
      )["Service"]
      self.assertEqual(drop["MemoryMax"], ["128M"])
      self.assertEqual(drop["OOMScoreAdjust"], ["-100"])

    journald = _parse_systemd_unit(
        self.static_files[
            "/etc/systemd/journald.conf.d/99-impromptu-1gib.conf"
        ]["content"]
    )["Journal"]
    self.assertEqual(journald["SystemMaxUse"], ["128M"])
    self.assertEqual(journald["RuntimeMaxUse"], ["16M"])

    ua = self.static_files[
        "/etc/apt/apt.conf.d/51impromptu-unattended-upgrades"
    ]["content"]
    self.assertIn("${distro_id}:${distro_codename}-security", ua)
    self.assertIn('Unattended-Upgrade::Automatic-Reboot "false";', ua)

    svc = _parse_systemd_unit(
        (CLOUD_DIR / "systemd" / "impromptu.service").read_text(
            encoding="utf-8"
        )
    )["Service"]
    required_directives = {
        "User": "imp",
        "Group": "imp",
        "UMask": "0077",
        "NoNewPrivileges": "yes",
        "ProtectSystem": "strict",
        "ProtectHome": "yes",
        "ReadWritePaths": "/var/lib/impromptu",
        "PrivateTmp": "yes",
        "PrivateDevices": "yes",
        "ProtectKernelTunables": "yes",
        "ProtectKernelModules": "yes",
        "ProtectKernelLogs": "yes",
        "ProtectControlGroups": "yes",
        "ProtectClock": "yes",
        "ProtectHostname": "yes",
        "RestrictSUIDSGID": "yes",
        "RestrictRealtime": "yes",
        "RestrictNamespaces": "yes",
        "LockPersonality": "yes",
        "CapabilityBoundingSet": "",
        "AmbientCapabilities": "",
        "RestrictAddressFamilies": "AF_UNIX AF_INET AF_INET6",
        "SystemCallArchitectures": "native",
        "MemoryHigh": "576M",
        "MemoryMax": "704M",
        "OOMScoreAdjust": "-200",
        "LimitNOFILE": "16384",
        "TimeoutStopSec": "25s",
        "Restart": "on-failure",
        "RestartSec": "3s",
    }
    for k, v in required_directives.items():
      self.assertEqual(svc[k], [v], f"impromptu.service {k}")
    # systemd.exec(5) only treats '~' as negation at the start of a line.
    self.assertEqual(
        svc["SystemCallFilter"],
        [
            "@system-service",
            "~@privileged @resources @mount @swap @reboot @module",
        ],
    )
    for unit_name in ("impromptu.service", "impromptu-backup.service"):
      unit_sec = _parse_systemd_unit(
          (CLOUD_DIR / "systemd" / unit_name).read_text(encoding="utf-8")
      )["Unit"]
      self.assertIn(
          "impromptu-imds-guard.service",
          " ".join(unit_sec.get("Requires", [])).split(),
          f"{unit_name} must Require impromptu-imds-guard.service",
      )
      self.assertNotIn(
          "impromptu-imds-guard.service",
          " ".join(unit_sec.get("Wants", [])).split(),
          f"{unit_name} must not downgrade IMDS guard to Wants=",
      )
      self.assertIn(
          "impromptu-imds-guard.service",
          " ".join(unit_sec.get("After", [])).split(),
          f"{unit_name} must order After impromptu-imds-guard.service",
      )
    health_svc = _parse_systemd_unit(
        (CLOUD_DIR / "systemd" / "impromptu-health.service").read_text(
            encoding="utf-8"
        )
    )["Service"]
    self.assertIn(
        "-/var/lib/impromptu/backups",
        " ".join(health_svc["ReadOnlyPaths"]).split(),
    )
    sa_bin = shutil.which("systemd-analyze")
    if sa_bin:
      with tempfile.TemporaryDirectory() as td:
        udir = pathlib.Path(td)
        for p in (CLOUD_DIR / "systemd").iterdir():
          if p.is_file():
            shutil.copy2(p, udir / p.name)
        (udir / "impromptu-imds-guard.service").write_text(
            self.static_files[
                "/etc/systemd/system/impromptu-imds-guard.service"
            ]["content"],
            encoding="utf-8",
        )
        unit_paths = sorted(str(p) for p in udir.iterdir() if p.is_file())
        sa = _run([sa_bin, "verify", "--man=no", *unit_paths])
        bad_lines = [
            ln
            for ln in (sa.stdout + sa.stderr).splitlines()
            if "impromptu" in ln
            and "is not executable: No such file or directory" not in ln
        ]
        self.assertEqual(bad_lines, [], "\n".join(bad_lines))
    self.assertIn(
        "/var/lib/impromptu/config/postgres.env", svc["EnvironmentFile"]
    )
    self.assertIn("IMP_TOKIO_WORKER_THREADS=2", svc["Environment"])
    self.assertIn("NODE_OPTIONS=--max-old-space-size=384", svc["Environment"])
    self.assertIn("IMP_CHILD_OOM_SCORE_ADJUST=300", svc["Environment"])

    bt = _parse_systemd_unit(
        (CLOUD_DIR / "systemd" / "impromptu-backup.timer").read_text(
            encoding="utf-8"
        )
    )["Timer"]
    self.assertEqual(bt["OnCalendar"], ["*-*-* 03:17:00 UTC"])
    self.assertEqual(bt["RandomizedDelaySec"], ["900"])
    ht = _parse_systemd_unit(
        (CLOUD_DIR / "systemd" / "impromptu-health.timer").read_text(
            encoding="utf-8"
        )
    )["Timer"]
    self.assertEqual(ht["OnBootSec"], ["2m"])
    self.assertEqual(ht["OnUnitActiveSec"], ["5m"])

    bs = _parse_systemd_unit(
        (CLOUD_DIR / "systemd" / "impromptu-backup.service").read_text(
            encoding="utf-8"
        )
    )["Service"]
    self.assertIn("imp serve state backup", bs["ExecStart"][0])
    self.assertIn("--keep 5", bs["ExecStart"][0])

    boot = self.static_files["/usr/local/libexec/impromptu-bootstrap.sh"][
        "content"
    ]
    # Swap and zram MUST be configured before apt-get install.
    self.assertLess(
        boot.index("swapon --priority 100 /dev/zram0"),
        boot.index("apt-get install"),
    )
    self.assertLess(
        boot.index("swapon --priority 10"), boot.index("apt-get install")
    )
    self.assertIn("bs=1M count=2048 status=none", boot)
    self.assertIn("268435456", boot)
    self.assertIn('chmod 0751 "${STATE_DIR}"', boot)
    self.assertIn("local all postgres peer", boot)
    self.assertIn("host impromptu impromptu 127.0.0.1/32 scram-sha-256", boot)
    self.assertNotIn(" trust", boot)
    self.assertNotIn(" md5", boot)
    self.assertIn("random_page_cost = 1.1", boot)
    self.assertIn("effective_io_concurrency = 200", boot)
    self.assertIn("random_page_cost = 2.0", boot)
    self.assertIn("effective_io_concurrency = 2", boot)
    self.assertIn('--auth-key="file:${BOOT_DIR}/ts.key"', boot)
    self.assertIn('shred -u "${BOOT_DIR}/ts.key"', boot)
    self.assertIn("unix:${STATE_DIR}/run/tailscale-ui.sock", boot)
    self.assertIn("tailscale funnel --https=443 off", boot)
    self.assertIn("https://login.tailscale.com/admin/dns", boot)
    self.assertIn("pair --cloud-bootstrap --ttl 900", boot)
    self.assertIn("--on-active=15m", boot)
    self.assertIn("shred -u", boot)
    self.assertNotIn("set -x", boot)
    self.assertNotIn("--insecure", boot)
    self.assertNotIn("ufw allow 22", boot)
    self.assertNotIn("PGPASSWORD=", boot)

    # Zero on-box compilation anywhere in cloud-init scripts or stage0.
    forbidden_re = re.compile(
        r"\b(cargo|rustc|gcc|g\+\+|build-essential|npm|nodejs|install\.sh)\b"
        r"|--from-source|--head"
    )
    for spath in (
        "/usr/local/libexec/impromptu-bootstrap.sh",
        "/usr/local/libexec/impromptu-install-release.sh",
        "/usr/local/libexec/impromptu-imds-guard.sh",
    ):
      self.assertIsNone(
          forbidden_re.search(self.static_files[spath]["content"]),
          f"forbidden build tool reference in {spath}",
      )
    self.assertIsNone(forbidden_re.search(render.STAGE0_SCRIPT))

    caddy = (CLOUD_DIR / "caddy" / "Caddyfile.tmpl").read_text(encoding="utf-8")
    self.assertIn("admin off", caddy)
    self.assertIn("protocols tls1.2 tls1.3", caddy)
    self.assertIn("trusted_proxies static 127.0.0.1/32", caddy)
    self.assertIn("encode zstd gzip", caddy)
    self.assertIn('request>uri regexp "\\?.*$" ""', caddy)
    self.assertIn("Strict-Transport-Security", caddy)
    self.assertIn('Referrer-Policy "no-referrer"', caddy)
    self.assertIn("respond @funnel 403", caddy)
    self.assertIn("reverse_proxy 127.0.0.1:7700", caddy)
    self.assertNotIn("http://{{", caddy)

  def test_rendered_config_toml_matches_head_strict_schemas(self) -> None:
    boot = self.static_files["/usr/local/libexec/impromptu-bootstrap.sh"][
        "content"
    ]
    m = re.search(
        r'python3 - "\$\{CFG_FILE\}".*?<<\'PY\'\n(.*?)\nPY', boot, re.DOTALL
    )
    self.assertIsNotNone(m)
    assert m is not None
    script = m.group(1)

    allowed_pg = {
        "target",
        "database",
        "uri",
        "direct_url",
        "scope",
        "schema",
        "sslmode",
        "sslrootcert",
        "channel_binding",
        "statement_cache_capacity",
        "max_connections",
        "listen",
        "poll_ms",
        "connect_timeout_ms",
        "notify_channel",
        "application_name",
    }
    allowed_http = {
        "bind",
        "base_path",
        "cors_origins",
        "trusted_proxies",
        "allow_remote",
        "public_url",
        "enable_tailscale_probe",
        "allow_funnel",
        "funnel_allow_paths",
        "max_blob_bytes",
        "max_request_body_bytes",
        "sse_ring_capacity",
        "sse_max_gap",
        "sse_heartbeat_ms",
        "sse_revocation_poll_ms",
        "sse_catchup_poll_ms",
        "read_only",
        "auth",
        "traces",
        "push",
    }
    allowed_ts = {
        "identity_auth",
        "serve_socket",
        "tailscaled_socket",
        "expected_daemon_uid",
        "owner_login",
        "auto_claim_owner",
        "allow_users",
        "read_only_users",
    }
    with tempfile.TemporaryDirectory() as td:
      for mode, owner, pub_url in (
          ("tailscale", "alice@github", "https://imp.example.ts.net"),
          ("tailscale", "", ""),
          ("pairing", "", "https://203-0-113-10.sslip.io"),
      ):
        cfg_p = pathlib.Path(td) / f"{mode}-{bool(owner)}.toml"
        res = _run(
            [
                sys.executable,
                "-",
                str(cfg_p),
                mode,
                owner,
                "https://github.com/danielsuo/impromptu/releases",
                pub_url,
            ],
            input_text=script,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(stat.S_IMODE(cfg_p.stat().st_mode), 0o600)
        doc = tomllib.loads(cfg_p.read_text(encoding="utf-8"))
        self.assertEqual(doc["store"]["backend"], "postgres")
        self.assertTrue(set(doc["store"]["postgres"]).issubset(allowed_pg))
        self.assertEqual(doc["store"]["postgres"]["max_connections"], 8)
        self.assertGreaterEqual(
            20, doc["store"]["postgres"]["max_connections"] + 4
        )
        self.assertTrue(set(doc["store"]["http"]).issubset(allowed_http))
        self.assertEqual(doc["store"]["http"]["bind"], "127.0.0.1:7710")
        self.assertIs(doc["store"]["http"]["allow_funnel"], False)
        if mode == "tailscale":
          ts = doc["store"]["http"]["auth"]["tailscale"]
          self.assertTrue(set(ts).issubset(allowed_ts))
          self.assertEqual(ts["expected_daemon_uid"], 0)
          self.assertEqual(
              ts["serve_socket"], "/var/lib/impromptu/run/tailscale-ui.sock"
          )
          self.assertEqual(ts["owner_login"], owner)
          self.assertIs(ts["auto_claim_owner"], True)
          self.assertEqual(ts["allow_users"], [owner] if owner else [])
        self.assertEqual(doc["ui"]["bind"], "127.0.0.1")
        self.assertEqual(doc["ui"]["port"], 7700)
        self.assertIs(doc["ui"]["allow_funnel"], False)
        self.assertIs(doc["ui"]["device_auth"], True)
        self.assertIs(doc["upgrade"]["allow_source_build"], False)
        self.assertEqual(doc["upgrade"]["retain_slots"], 3)
        self.assertEqual(doc["upgrade"]["mode"], "release_artifact")

  def test_shell_and_python_syntax_and_optional_shellcheck(self) -> None:
    scripts = {
        "gcp/launch.sh": (
            (CLOUD_DIR / "gcp" / "launch.sh").read_text(encoding="utf-8")
        ),
        "stage0.sh": render.STAGE0_SCRIPT,
    }
    for path, item in self.static_files.items():
      if path.endswith(".sh"):
        scripts[path] = item["content"]
      elif path.endswith(".py"):
        compile(item["content"], path, "exec")

    sc_bin = shutil.which("shellcheck")
    for name, body in scripts.items():
      res = _run(["bash", "-n"], input_text=body)
      self.assertEqual(
          res.returncode, 0, f"bash -n failed for {name}: {res.stderr}"
      )
      self.assertIn("set -euo pipefail", body, name)
      self.assertIn("set +x", body, name)
      self.assertNotIn("set -x", body, name)
      if sc_bin:
        sc = _run([sc_bin, "-s", "bash", "-S", "warning", "-"], input_text=body)
        self.assertEqual(
            sc.returncode, 0, f"shellcheck {name}:\n{sc.stdout}{sc.stderr}"
        )

  def test_t_cloud_02_signed_release_installer_and_stage0(self) -> None:
    arch = platform.machine()
    if arch not in ("x86_64", "aarch64"):
      self.skipTest(f"unsupported test arch: {arch}")
    triple = f"{arch}-unknown-linux-gnu"
    tag = "v0.9.1"
    pkg = f"imp-{tag}-{triple}"
    archive_name = f"{pkg}.tar.gz"

    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      priv = tmp / "ed.key"
      pub = tmp / "ed.pub"
      self.assertEqual(
          _run(
              ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)]
          ).returncode,
          0,
      )
      self.assertEqual(
          _run(
              ["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)]
          ).returncode,
          0,
      )
      self.assertEqual(
          render.inspect_signing_key(pub.read_text(encoding="utf-8"))[0],
          "pinned",
      )
      self.assertEqual(
          render.inspect_signing_key(
              (CLOUD_DIR / "release-signing-key.pub").read_text(
                  encoding="utf-8"
              )
          )[0],
          "unprovisioned",
      )

      installer = tmp / "install-release.sh"
      installer.write_text(
          self.static_files["/usr/local/libexec/impromptu-install-release.sh"][
              "content"
          ],
          encoding="utf-8",
      )
      installer.chmod(0o755)

      srv_root = tmp / "srv"
      dl = srv_root / "download" / tag
      dl.mkdir(parents=True)

      def _make_tar(extra_fn=None, pkg_name: str = pkg) -> bytes:
        buf = io.BytesIO()
        with tarfile.open(fileobj=buf, mode="w:gz") as tf:
          imp_bytes = f"#!/bin/sh\necho '{pkg_name}'\n".encode("ascii")
          ti = tarfile.TarInfo(f"{pkg_name}/bin/imp")
          ti.size = len(imp_bytes)
          ti.mode = 0o755
          tf.addfile(ti, io.BytesIO(imp_bytes))
          if extra_fn:
            extra_fn(tf)
        return buf.getvalue()

      def _publish(
          files: dict[str, bytes],
          flip_sig: bool = False,
          bad_hash: bool = False,
          rel_tag: str = tag,
      ):
        target_dl = srv_root / "download" / rel_tag
        target_dl.mkdir(parents=True, exist_ok=True)
        for f in target_dl.iterdir():
          f.unlink()
        lines = []
        for fname, content in sorted(files.items()):
          (target_dl / fname).write_bytes(content)
          h = render.sha256_hex(content)
          if bad_hash and fname == archive_name:
            h = ("0" if h[0] != "0" else "1") + h[1:]
          lines.append(f"{h}  {fname}\n")
        sums = target_dl / "SHA256SUMS"
        sums.write_text("".join(lines), encoding="ascii")
        sig = target_dl / "SHA256SUMS.sig"
        r = _run([
            "openssl",
            "pkeyutl",
            "-sign",
            "-inkey",
            str(priv),
            "-rawin",
            "-in",
            str(sums),
            "-out",
            str(sig),
        ])
        self.assertEqual(r.returncode, 0, r.stderr)
        raw_sig = bytearray(sig.read_bytes())
        self.assertEqual(len(raw_sig), 64)
        if flip_sig:
          raw_sig[0] ^= 0x01
          sig.write_bytes(bytes(raw_sig))

      slots = tmp / "slots"
      slots.mkdir()
      (slots / "v0.0.0").mkdir()
      (slots / "current").symlink_to("v0.0.0")

      def _assert_untouched() -> None:
        self.assertEqual(os.readlink(slots / "current"), "v0.0.0")
        self.assertFalse((slots / tag).exists())
        self.assertEqual(
            sorted(p.name for p in slots.iterdir()), ["current", "v0.0.0"]
        )

      with _LocalHttpsServer(srv_root, tmp) as srv:
        base_env = os.environ.copy()
        base_env.update({
            "CURL_CA_BUNDLE": str(srv.cert),
            "IMP_RELEASE_BASE_URL": srv.base_url,
            "IMP_RELEASE_TAG": tag,
            "IMP_SIGNING_PUBKEY": str(pub),
            "IMP_SLOTS_DIR": str(slots),
        })
        for proxy_var in (
            "http_proxy",
            "https_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ):
          base_env.pop(proxy_var, None)

        good_tar = _make_tar()
        bundle_bytes, bundle_sha = render.build_static_bundle(CLOUD_DIR)

        # (0) Unprovisioned repo release-signing-key.pub fails closed.
        _publish({archive_name: good_tar})
        env_unprov = dict(
            base_env,
            IMP_SIGNING_PUBKEY=str(CLOUD_DIR / "release-signing-key.pub"),
        )
        self.assertNotEqual(
            _run([str(installer)], env=env_unprov).returncode, 0
        )
        _assert_untouched()

        # (a) 1-bit flipped SHA256SUMS.sig aborts BEFORE fetching tarball.
        srv.requests.clear()
        _publish({archive_name: good_tar}, flip_sig=True)
        res_a = _run([str(installer)], env=base_env)
        self.assertNotEqual(res_a.returncode, 0)
        self.assertIn("signature verification failed", res_a.stderr)
        self.assertNotIn(f"/download/{tag}/{archive_name}", srv.requests)
        _assert_untouched()

        # (b) Valid signature over mismatched tarball SHA-256 fails closed.
        _publish({archive_name: good_tar}, bad_hash=True)
        res_b = _run([str(installer)], env=base_env)
        self.assertNotEqual(res_b.returncode, 0)
        self.assertIn("SHA-256 checksum mismatch", res_b.stderr)
        _assert_untouched()

        # (c) Adversarial tar entries: traversal, links, abs, setuid, fifo.
        def _add_traversal(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo(f"{pkg}/../../etc/cron.d/pwn")
          ti.size = 1
          tf.addfile(ti, io.BytesIO(b"x"))

        def _add_symlink(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo(f"{pkg}/bin/evil")
          ti.type = tarfile.SYMTYPE
          ti.linkname = "/etc/shadow"
          tf.addfile(ti)

        def _add_hardlink(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo(f"{pkg}/bin/hl")
          ti.type = tarfile.LNKTYPE
          ti.linkname = f"{pkg}/bin/imp"
          tf.addfile(ti)

        def _add_abs(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo("/etc/pwn")
          ti.size = 1
          tf.addfile(ti, io.BytesIO(b"x"))

        def _add_setuid(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo(f"{pkg}/bin/suid")
          ti.mode = 0o4755
          ti.size = 1
          tf.addfile(ti, io.BytesIO(b"x"))

        def _add_fifo(tf: tarfile.TarFile) -> None:
          ti = tarfile.TarInfo(f"{pkg}/bin/pipe")
          ti.type = tarfile.FIFOTYPE
          tf.addfile(ti)

        for fn in (
            _add_traversal,
            _add_symlink,
            _add_hardlink,
            _add_abs,
            _add_setuid,
            _add_fifo,
        ):
          _publish({archive_name: _make_tar(fn)})
          res = _run([str(installer)], env=base_env)
          self.assertNotEqual(res.returncode, 0, fn.__name__)
          self.assertIn("entry safety audit", res.stderr, fn.__name__)
          _assert_untouched()

        # (d) Plain http:// release_base_url rejected.
        env_http = dict(
            base_env, IMP_RELEASE_BASE_URL="http://example.invalid/releases"
        )
        self.assertNotEqual(_run([str(installer)], env=env_http).returncode, 0)
        _assert_untouched()

        # (e) Fresh install seeds lkg; upgrade rotates & preserves prior lkg.
        _publish(
            {archive_name: good_tar, "cloud-init.bundle.json": bundle_bytes}
        )
        fresh_slots = tmp / "fresh-slots"
        fresh_slots.mkdir()
        fresh_env = dict(base_env, IMP_SLOTS_DIR=str(fresh_slots))
        for _ in range(2):
          res = _run([str(installer)], env=fresh_env)
          self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(os.readlink(fresh_slots / "current"), tag)
        self.assertEqual(os.readlink(fresh_slots / "lkg"), tag)

        # Upgrade from existing v0.0.0 -> v0.9.1; re-run keeps lkg=v0.0.0.
        for _ in range(2):
          res = _run([str(installer)], env=base_env)
          self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(os.readlink(slots / "current"), tag)
        self.assertEqual(os.readlink(slots / "lkg"), "v0.0.0")
        imp_bin = slots / tag / "bin" / "imp"
        self.assertEqual(stat.S_IMODE(imp_bin.stat().st_mode), 0o755)

        # Second upgrade v0.9.1 -> v0.9.2 rotates lkg -> v0.9.1.
        tag2 = "v0.9.2"
        pkg2 = f"imp-{tag2}-{triple}"
        _publish(
            {f"{pkg2}.tar.gz": _make_tar(pkg_name=pkg2)},
            rel_tag=tag2,
        )
        res2 = _run([str(installer)], env=dict(base_env, IMP_RELEASE_TAG=tag2))
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertEqual(os.readlink(slots / "current"), tag2)
        self.assertEqual(os.readlink(slots / "lkg"), tag)

        # (f) stage0.sh: bad pinned sha fails & shreds BOOT; valid unpacks.
        stage0 = tmp / "stage0.sh"
        stage0.write_text(render.STAGE0_SCRIPT, encoding="utf-8")
        stage0.chmod(0o700)

        def _prep_stage0_root(name: str, pin_sha: str) -> pathlib.Path:
          r = tmp / name
          (r / "etc" / "impromptu").mkdir(parents=True)
          (r / "run" / "impromptu-bootstrap").mkdir(parents=True)
          (r / "run" / "impromptu-bootstrap" / "ts.key").write_text(
              "secret", encoding="utf-8"
          )
          (r / "etc" / "impromptu" / "release-signing-key.pub").write_text(
              pub.read_text(encoding="utf-8"), encoding="utf-8"
          )
          (r / "etc" / "impromptu" / "cloud-provider.env").write_text(
              f"IMP_RELEASE_BASE_URL={srv.base_url}\n"
              f"IMP_RELEASE_TAG={tag}\n"
              f"IMP_CLOUD_BUNDLE_SHA256={pin_sha}\n",
              encoding="utf-8",
          )
          return r

        bad_root = _prep_stage0_root("s0_bad", "0" * 64)
        s0_env = dict(
            base_env, IMP_STAGE0_ROOT=str(bad_root), IMP_STAGE0_NO_EXEC="1"
        )
        self.assertNotEqual(_run([str(stage0)], env=s0_env).returncode, 0)
        self.assertFalse((bad_root / "run" / "impromptu-bootstrap").exists())
        self.assertFalse((bad_root / "usr" / "local" / "libexec").exists())

        ok_root = _prep_stage0_root("s0_ok", bundle_sha)
        s0_env["IMP_STAGE0_ROOT"] = str(ok_root)
        res = _run([str(stage0)], env=s0_env)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertTrue(
            (
                ok_root / "usr" / "local" / "libexec" / "impromptu-bootstrap.sh"
            ).is_file()
        )
        # Pinned signing key is never overwritten by the fetched bundle.
        self.assertEqual(
            (
                ok_root / "etc" / "impromptu" / "release-signing-key.pub"
            ).read_text(encoding="utf-8"),
            pub.read_text(encoding="utf-8"),
        )

        # (g) stage0.sh rejects traversal path even inside a signed bundle.
        evil_bundle = json.dumps({
            "schema_version": 1,
            "files": [{
                "path": "/etc/../tmp/pwn",
                "permissions": "0644",
                "content": "x",
            }],
        }).encode("utf-8")
        evil_sha = render.sha256_hex(evil_bundle)
        _publish(
            {archive_name: good_tar, "cloud-init.bundle.json": evil_bundle}
        )
        evil_root = _prep_stage0_root("s0_evil", evil_sha)
        s0_env["IMP_STAGE0_ROOT"] = str(evil_root)
        self.assertNotEqual(_run([str(stage0)], env=s0_env).returncode, 0)
        self.assertFalse((evil_root / "tmp" / "pwn").exists())

  @unittest.skipUnless(yaml is not None, "PyYAML required")
  def test_release_yml_ed25519_signing_step_parity(self) -> None:
    doc = yaml.safe_load(RELEASE_YML.read_text(encoding="utf-8"))
    self.assertEqual(
        doc["jobs"]["publish"]["permissions"], {"contents": "write"}
    )
    self.assertEqual(
        doc["jobs"]["publish-cloud-s3"]["permissions"],
        {"contents": "read", "id-token": "write"},
    )
    targets = set()
    for jname in ("build-server", "build-macos-x64"):
      for m in doc["jobs"][jname]["strategy"]["matrix"]["include"]:
        targets.add(m["target"])
    self.assertEqual(
        targets, set(self.manifest["artifacts"]["release_targets"])
    )

    sign_steps = [
        s for s in doc["jobs"]["publish"]["steps"] if s.get("id") == "sign"
    ]
    self.assertEqual(len(sign_steps), 1)
    sign_script = sign_steps[0]["run"]

    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      k1, p1 = tmp / "k1.pem", tmp / "p1.pub"
      k2 = tmp / "k2.pem"
      _run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(k1)])
      _run(["openssl", "pkey", "-in", str(k1), "-pubout", "-out", str(p1)])
      _run(["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(k2)])
      unprov = (CLOUD_DIR / "release-signing-key.pub").read_text(
          encoding="utf-8"
      )

      def _exec_sign(
          pub_txt: str, priv_txt: str
      ) -> tuple[int, str, pathlib.Path]:
        ws = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        (ws / "tools" / "deploy" / "cloud").mkdir(parents=True)
        (
            ws / "tools" / "deploy" / "cloud" / "release-signing-key.pub"
        ).write_text(pub_txt, encoding="utf-8")
        dist = rt / "dist"
        dist.mkdir()
        (dist / "SHA256SUMS").write_text(
            "0" * 64 + "  manifest.json\n", encoding="ascii"
        )
        gh_out = rt / "gh_out"
        gh_out.write_text("", encoding="utf-8")
        env = os.environ.copy()
        env.update({
            "GITHUB_WORKSPACE": str(ws),
            "RUNNER_TEMP": str(rt),
            "GITHUB_OUTPUT": str(gh_out),
            "IMP_RELEASE_ED25519_PRIVATE_KEY": priv_txt,
        })
        r = _run(["bash", "-c", sign_script], env=env)
        self.assertFalse((rt / "imp-release-ed25519.key").exists())
        return r.returncode, gh_out.read_text(encoding="utf-8"), dist

      # Both unprovisioned -> exit 0, signed=false, no .sig
      rc, out, dist = _exec_sign(unprov, "")
      self.assertEqual(rc, 0)
      self.assertIn("signed=false", out)
      self.assertFalse((dist / "SHA256SUMS.sig").exists())

      # Secret set without pinned pubkey -> fail closed
      rc, _, _ = _exec_sign(unprov, k1.read_text(encoding="utf-8"))
      self.assertNotEqual(rc, 0)

      # Pinned pubkey without secret -> fail closed
      rc, _, _ = _exec_sign(p1.read_text(encoding="utf-8"), "")
      self.assertNotEqual(rc, 0)

      # Mismatched keypair -> fail closed
      rc, _, dist = _exec_sign(
          p1.read_text(encoding="utf-8"), k2.read_text(encoding="utf-8")
      )
      self.assertNotEqual(rc, 0)
      self.assertFalse((dist / "SHA256SUMS.sig").exists())

      # Matching keypair -> exit 0, signed=true, valid 64-byte raw Ed25519 sig
      rc, out, dist = _exec_sign(
          p1.read_text(encoding="utf-8"), k1.read_text(encoding="utf-8")
      )
      self.assertEqual(rc, 0)
      self.assertIn("signed=true", out)
      self.assertEqual(len((dist / "SHA256SUMS.sig").read_bytes()), 64)

      # Verify publish hashes/uploads azuredeploy.json and publish-cloud-s3
      # verifies SHA256SUMS.sig, uses ?/& OIDC separator, and clamps session.
      pub_runs = "\n".join(
          s.get("run", "") for s in doc["jobs"]["publish"]["steps"]
      )
      self.assertGreaterEqual(pub_runs.count("azuredeploy.json"), 2)
      s3_steps = doc["jobs"]["publish-cloud-s3"]["steps"]
      self.assertEqual(
          s3_steps[0]["with"]["sparse-checkout"],
          "tools/deploy/cloud/release-signing-key.pub",
      )
      self.assertIs(s3_steps[0]["with"]["persist-credentials"], False)
      mirror_script = [s for s in s3_steps if s.get("id") == "mirror"][0]["run"]

      def _exec_mirror(
          pub_txt: str,
          oidc_url: str,
          rel_tag: str,
          sig_mode: str = "valid",
      ) -> tuple[int, str, str]:
        ws = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        rt = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        src = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        fbin = pathlib.Path(tempfile.mkdtemp(dir=tmp))
        (ws / "tools" / "deploy" / "cloud").mkdir(parents=True)
        (
            ws / "tools" / "deploy" / "cloud" / "release-signing-key.pub"
        ).write_text(pub_txt, encoding="utf-8")
        assets = {
            "azuredeploy.json": b'{"ok":true}\n',
            "cloudformation.yaml": b"AWSTemplateFormatVersion: '2010-09-09'\n",
            "manifest.json": b'{"release_tag":"x"}\n',
        }
        sum_lines = []
        for fname, data in sorted(assets.items()):
          (src / fname).write_bytes(data)
          sum_lines.append(f"{render.sha256_hex(data)}  {fname}\n")
        sums = src / "SHA256SUMS"
        sums.write_text("".join(sum_lines), encoding="ascii")
        if sig_mode in ("valid", "tampered"):
          sig_p = src / "SHA256SUMS.sig"
          _run([
              "openssl",
              "pkeyutl",
              "-sign",
              "-inkey",
              str(k1),
              "-rawin",
              "-in",
              str(sums),
              "-out",
              str(sig_p),
          ])
          if sig_mode == "tampered":
            raw = bytearray(sig_p.read_bytes())
            raw[0] ^= 0x01
            sig_p.write_bytes(bytes(raw))
        aws_log = rt / "aws.log"
        curl_log = rt / "curl.log"
        (fbin / "gh").write_text(
            "#!/bin/sh\nset -e\ndir=''\n"
            "while [ $# -gt 0 ]; do\n"
            '  case "$1" in\n'
            '    --dir) dir="$2"; shift 2 ;;\n'
            f'    --pattern) cp "{src}/$2" "$dir/$2"; shift 2 ;;\n'
            "    *) shift ;;\n"
            "  esac\ndone\n",
            encoding="utf-8",
        )
        (fbin / "curl").write_text(
            "#!/bin/sh\nset -e\ncfg=''; out=''\n"
            "while [ $# -gt 0 ]; do\n"
            '  case "$1" in\n'
            '    -K) cfg="$2"; shift 2 ;;\n'
            '    -o) out="$2"; shift 2 ;;\n'
            "    *) shift ;;\n"
            "  esac\ndone\n"
            f'cp "$cfg" "{curl_log}"\n'
            'printf \'{"value":"tok.jwt"}\\n\' > "$out"\n',
            encoding="utf-8",
        )
        (fbin / "aws").write_text(
            "#!/bin/sh\n"
            'printf "%s | %s\\n" "$AWS_ROLE_SESSION_NAME" "$*" >>'
            f' "{aws_log}"\n',
            encoding="utf-8",
        )
        for tool in ("gh", "curl", "aws"):
          (fbin / tool).chmod(0o755)
        env = dict(
            os.environ,
            PATH=f"{fbin}:{os.environ['PATH']}",
            GITHUB_WORKSPACE=str(ws),
            RUNNER_TEMP=str(rt),
            RELEASE_TAG=rel_tag,
            S3_BUCKET="test-bucket",
            ACTIONS_ID_TOKEN_REQUEST_URL=oidc_url,
            ACTIONS_ID_TOKEN_REQUEST_TOKEN="oidc-secret",
        )
        res = _run(["bash", "-c", mirror_script], env=env)
        self.assertFalse((rt / "cloud-s3").exists())
        a_txt = aws_log.read_text(encoding="utf-8") if aws_log.exists() else ""
        c_txt = (
            curl_log.read_text(encoding="utf-8") if curl_log.exists() else ""
        )
        return res.returncode, a_txt, c_txt

      long_tag = "v1.2.3-prerelease." + "a" * 60
      rc, a_txt, c_txt = _exec_mirror(
          p1.read_text(encoding="utf-8"),
          "https://token.example.invalid/oidc",
          long_tag,
      )
      self.assertEqual(rc, 0)
      self.assertIn(
          "url ="
          ' "https://token.example.invalid/oidc?audience=sts.amazonaws.com"',
          c_txt,
      )
      for fname in ("cloudformation.yaml", "azuredeploy.json", "manifest.json"):
        self.assertIn(f"s3://test-bucket/{long_tag}/{fname}", a_txt)
      for ln in a_txt.splitlines():
        sess = ln.split(" | ", 1)[0]
        self.assertEqual(len(sess), 64)
        self.assertEqual(sess, f"impromptu-release-{long_tag}"[:64])

      rc, _, c_txt = _exec_mirror(
          p1.read_text(encoding="utf-8"),
          "https://token.example.invalid/oidc?api-version=2.0",
          "v1.2.3",
      )
      self.assertEqual(rc, 0)
      self.assertIn(
          "?api-version=2.0&audience=sts.amazonaws.com",
          c_txt,
      )

      for bad_mode in ("tampered", "missing"):
        rc, a_txt, _ = _exec_mirror(
            p1.read_text(encoding="utf-8"),
            "https://token.example.invalid/oidc",
            "v1.2.3",
            sig_mode=bad_mode,
        )
        self.assertNotEqual(rc, 0, bad_mode)
        self.assertEqual(a_txt, "", bad_mode)

      rc, a_txt, _ = _exec_mirror(
          unprov,
          "https://token.example.invalid/oidc",
          "v1.2.3",
          sig_mode="missing",
      )
      self.assertEqual(rc, 0)
      self.assertIn("s3://test-bucket/v1.2.3/azuredeploy.json", a_txt)

  def test_t_cloud_03_imds_wireserver_nftables_rules(self) -> None:
    guard_src = self.static_files["/usr/local/libexec/impromptu-imds-guard.sh"][
        "content"
    ]
    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      guard = tmp / "guard.sh"
      guard.write_text(guard_src, encoding="utf-8")
      guard.chmod(0o755)
      fake_bin = tmp / "bin"
      fake_bin.mkdir()
      fake_id = fake_bin / "id"

      # Case 1: systemd-resolve (101) + _chrony (112); timesync absent.
      fake_id.write_text(
          '#!/bin/sh\ncase "$2" in\n'
          "  systemd-resolve) echo 101 ;;\n"
          "  _chrony) echo 112 ;;\n"
          "  *) exit 1 ;;\nesac\n",
          encoding="utf-8",
      )
      fake_id.chmod(0o755)
      env = dict(os.environ, PATH=f"{fake_bin}:{os.environ['PATH']}")
      res = _run([str(guard), "--print-only"], env=env)
      self.assertEqual(res.returncode, 0, res.stderr)
      out = res.stdout
      self.assertNotIn("flush ruleset", out)
      self.assertIn(
          "ip daddr { 169.254.169.254/32, 168.63.129.16/32 } udp dport 53 meta"
          " skuid 101 accept",
          out,
      )
      self.assertIn(
          "ip daddr { 169.254.169.254/32, 168.63.129.16/32 } tcp dport 53 meta"
          " skuid 101 accept",
          out,
      )
      self.assertIn(
          "ip daddr 169.254.169.254/32 udp dport 123 meta skuid 112 accept", out
      )
      self.assertNotIn("systemd-timesync", out)
      drop_v4 = (
          "ip daddr { 169.254.169.254/32, 169.254.170.2/32, 168.63.129.16/32 }"
          " meta skuid != 0 drop"
      )
      drop_v6 = "ip6 daddr fd00:ec2::254/128 meta skuid != 0 drop"
      self.assertIn(drop_v4, out)
      self.assertIn(drop_v6, out)
      self.assertLess(out.index("meta skuid 101 accept"), out.index(drop_v4))
      self.assertLess(out.index("meta skuid 112 accept"), out.index(drop_v4))
      # No exemption for port 80, 443, or 32526.
      for port in ("80", "443", "32526"):
        self.assertNotIn(f"dport {port}", out)

      # Case 2: systemd-timesync (102) present, _chrony absent.
      fake_id.write_text(
          '#!/bin/sh\ncase "$2" in\n'
          "  systemd-resolve) echo 101 ;;\n"
          "  systemd-timesync) echo 102 ;;\n"
          "  *) exit 1 ;;\nesac\n",
          encoding="utf-8",
      )
      out2 = _run([str(guard), "--print-only"], env=env).stdout
      self.assertIn(
          "ip daddr 169.254.169.254/32 udp dport 123 meta skuid 102 accept",
          out2,
      )
      self.assertNotIn("_chrony", out2)

  def test_t_cloud_03_egress_meter_thresholds_reboot_and_rollover(self) -> None:
    health_src = self.static_files["/usr/local/libexec/impromptu-health.py"][
        "content"
    ]
    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      script = tmp / "health.py"
      script.write_text(health_src, encoding="utf-8")
      state = tmp / "state"
      (state / "run").mkdir(parents=True)
      (state / "backups").mkdir()
      proc = tmp / "proc"
      (proc / "sys" / "kernel" / "random").mkdir(parents=True)
      (proc / "net").mkdir()
      (proc / "meminfo").write_text(
          "MemTotal: 1048576 kB\nMemAvailable: 524288 kB\n"
          "SwapTotal: 2359296 kB\nSwapFree: 2359296 kB\n",
          encoding="utf-8",
      )
      (proc / "swaps").write_text(
          "Filename Type Size Used Priority\n"
          "/dev/zram0 partition 262140 0 100\n"
          "/var/swap/impromptu.swap file 2097148 0 10\n",
          encoding="utf-8",
      )
      (proc / "net" / "route").write_text(
          "Iface Destination Gateway\nens4 00000000 01002A0A\n",
          encoding="utf-8",
      )
      tx_file = tmp / "sys_net" / "ens4" / "statistics" / "tx_bytes"
      tx_file.parent.mkdir(parents=True)
      boot_file = proc / "sys" / "kernel" / "random" / "boot_id"
      reboot_flag = tmp / "reboot-required"

      env = dict(
          os.environ,
          IMP_CLOUD_PROVIDER="gcp",
          IMP_CONNECT_MODE="tailscale",
          IMP_POSTGRES_MODE="local",
          IMP_EGRESS_CAP_MB="1024",
          IMP_EGRESS_CONSERVE="true",
          IMP_FREE_TIER_EXPIRES_MONTHS="0",
      )

      def _sample(boot_id: str, tx_bytes: int, now_iso: str) -> dict[str, Any]:
        boot_file.write_text(boot_id + "\n", encoding="utf-8")
        tx_file.write_text(str(tx_bytes) + "\n", encoding="utf-8")
        res = _run(
            [
                sys.executable,
                str(script),
                "--state-dir",
                str(state),
                "--proc-root",
                str(proc),
                "--sys-net",
                str(tmp / "sys_net"),
                "--reboot-flag",
                str(reboot_flag),
                "--now-iso",
                now_iso,
            ],
            env=env,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        hp = state / "run" / "cloud_health.json"
        self.assertEqual(stat.S_IMODE(hp.stat().st_mode), 0o600)
        return json.loads(hp.read_text(encoding="utf-8"))

      h1 = _sample("boot-1", 100 * MIB, "2026-12-15T12:00:00Z")
      self.assertEqual(h1["egress_cap_bytes"], 1_073_741_824)
      self.assertEqual(h1["egress_state"], "normal")
      self.assertIs(h1["zram_active"], True)
      self.assertIs(h1["swapfile_active"], True)
      self.assertIs(h1["egress_conserve_enabled"], True)

      h2 = _sample("boot-1", 760 * MIB, "2026-12-20T12:00:00Z")
      self.assertEqual(h2["egress_used_bytes"], 760 * MIB)
      self.assertEqual(h2["egress_state"], "warning")

      # Reboot resets NIC counter; 160 MiB on boot-2 -> 920 MiB (conserve).
      # 2027-01-01T07:30:00Z is still 2026-12-31 23:30 PST (Los Angeles).
      h3 = _sample("boot-2", 160 * MIB, "2027-01-01T07:30:00Z")
      self.assertEqual(h3["egress_used_bytes"], 920 * MIB)
      self.assertEqual(h3["egress_state"], "conserve")

      # 2027-01-01T08:05:00Z is 2027-01-01 00:05 PST -> rolls over to 0.
      reboot_flag.write_text("", encoding="utf-8")
      h4 = _sample("boot-2", 165 * MIB, "2027-01-01T08:05:00Z")
      self.assertEqual(h4["egress_used_bytes"], 0)
      self.assertEqual(h4["egress_state"], "normal")
      self.assertIs(h4["reboot_required"], True)

      h5 = _sample("boot-2", 180 * MIB, "2027-01-01T08:10:00Z")
      self.assertEqual(h5["egress_used_bytes"], 15 * MIB)

  @unittest.skipUnless(yaml is not None, "PyYAML required")
  def test_t_cloud_03_aws_cloudformation_policy_and_userdata(self) -> None:
    cfn_path = CLOUD_DIR / "aws" / "cloudformation.yaml"
    cfn_text = cfn_path.read_text(encoding="utf-8")
    doc = _load_cfn_yaml(cfn_text)

    params = doc["Parameters"]
    self.assertEqual(
        set(params), set(self.manifest["providers"]["aws"]["parameters"])
    )
    self.assertEqual(params["InstanceType"]["Default"], "t3.micro")
    self.assertEqual(
        params["InstanceType"]["AllowedValues"],
        ["t3.micro", "t2.micro", "t4g.micro"],
    )
    self.assertIn(
        "24.04/stable/current/amd64", params["UbuntuAmiId"]["Default"]
    )
    self.assertIn(
        "24.04/stable/current/arm64", params["UbuntuArm64AmiId"]["Default"]
    )
    self.assertIs(params["TailscaleAuthKey"]["NoEcho"], True)
    self.assertIs(params["RdsMasterPassword"]["NoEcho"], True)
    self.assertEqual(
        params["RdsInstanceClass"]["AllowedValues"],
        ["db.t4g.micro", "db.t3.micro"],
    )

    resources = doc["Resources"]
    banned_prefixes = (
        "AWS::EC2::NatGateway",
        "AWS::EC2::EIP",
        "AWS::ElasticLoadBalancing",
        "AWS::SecretsManager::Secret",
        "AWS::KMS::Key",
    )
    for rname, res in resources.items():
      rtype = res["Type"]
      self.assertFalse(
          rtype.startswith(banned_prefixes), f"banned {rname}: {rtype}"
      )

    sg_in = resources["ImpSecurityGroup"]["Properties"]["SecurityGroupIngress"][
        "Fn::If"
    ]
    self.assertEqual(sg_in[0], "UsePairing")
    self.assertEqual(sg_in[2], [])  # 0 inbound ports in Mode A
    ports = {(r["IpProtocol"], r["FromPort"], r["ToPort"]) for r in sg_in[1]}
    self.assertEqual(ports, {("tcp", 80, 80), ("tcp", 443, 443)})

    rds_sg = resources["ImpRdsSecurityGroup"]["Properties"][
        "SecurityGroupIngress"
    ]
    self.assertEqual(len(rds_sg), 1)
    self.assertEqual(rds_sg[0]["FromPort"], 5432)
    self.assertEqual(
        rds_sg[0]["SourceSecurityGroupId"], {"Ref": "ImpSecurityGroup"}
    )
    self.assertNotIn("CidrIp", rds_sg[0])

    for rname, expected_dp in (
        ("ImpRdsInstanceRetain", "Snapshot"),
        ("ImpRdsInstanceDelete", "Delete"),
    ):
      rds = resources[rname]
      self.assertEqual(rds["DeletionPolicy"], expected_dp)
      p = rds["Properties"]
      self.assertEqual(p["Engine"], "postgres")
      self.assertEqual(p["EngineVersion"], "16")
      self.assertEqual(p["AllocatedStorage"], "20")
      self.assertEqual(p["StorageType"], "gp3")
      self.assertNotIn("MaxAllocatedStorage", p)
      self.assertIs(p["MultiAZ"], False)
      self.assertIs(p["PubliclyAccessible"], False)
      self.assertIs(p["StorageEncrypted"], True)
      self.assertEqual(p["BackupRetentionPeriod"], 7)

    inst = resources["ImpInstance"]["Properties"]
    self.assertEqual(
        inst["MetadataOptions"],
        {
            "HttpEndpoint": "enabled",
            "HttpTokens": "required",
            "HttpPutResponseHopLimit": 1,
        },
    )
    self.assertIs(inst["Monitoring"], False)
    self.assertEqual(inst["CreditSpecification"], {"CPUCredits": "standard"})
    ebs = inst["BlockDeviceMappings"][0]["Ebs"]
    self.assertEqual(ebs["VolumeSize"], 30)
    self.assertEqual(ebs["VolumeType"], "gp3")
    self.assertIs(ebs["Encrypted"], True)

    # Verify Fn::Base64 arguments are never lists and UserData <= 14 KiB.
    sub_body, sub_map = inst["UserData"]["Fn::Base64"]["Fn::Sub"]
    for key in (
        "TailscaleAuthKeyB64",
        "CfnSignalUrlB64",
        "DomainNameB64",
        "TailscaleOwnerLoginB64",
    ):
      self.assertIsInstance(sub_map[key]["Fn::Base64"], dict)
    max_ud = render.worst_case_cfn_userdata_bytes(sub_body)
    self.assertLessEqual(max_ud, 14 * 1024, f"UserData {max_ud} > 14 KiB")

    # Every unescaped ${Var} in Fn::Sub resolves to sub_map or Parameters.
    refs = set(re.findall(r"\$\{([^!}]+)\}", sub_body))
    self.assertEqual(refs, set(sub_map) | {"PostgresMode", "TailscaleHostname"})
    self.assertTrue(
        refs.issubset(set(sub_map) | set(params)), f"unresolved: {refs}"
    )
    simulated = sub_body
    for ref in refs:
      simulated = simulated.replace("${" + ref + "}", "imp")
    simulated = simulated.replace("${!", "${")
    sim_wfs = {w["path"]: w for w in yaml.safe_load(simulated)["write_files"]}
    self.assertEqual(
        sim_wfs["/run/impromptu-bootstrap/stage0.sh"]["content"],
        render.STAGE0_SCRIPT,
    )

    # Verify $1.00/mo budget alert (80% actual, 100% forecasted).
    budget = resources["ImpMonthlyBudget"]
    self.assertEqual(budget["Condition"], "HasBudgetAlertEmail")
    self.assertEqual(
        budget["Properties"]["Budget"]["BudgetLimit"],
        {"Amount": 1, "Unit": "USD"},
    )
    notifs = {
        (n["Notification"]["NotificationType"], n["Notification"]["Threshold"])
        for n in budget["Properties"]["NotificationsWithSubscribers"]
    }
    self.assertEqual(notifs, {("ACTUAL", 80), ("FORECASTED", 100)})

    self.assertEqual(
        set(doc["Outputs"]),
        {"WorkbenchUrl", "ConnectMode", "PostgresMode", "FreeTierNotice"},
    )

    cfn_lint = shutil.which("cfn-lint")
    if cfn_lint:
      res = _run([cfn_lint, str(cfn_path)])
      self.assertEqual(res.returncode, 0, res.stdout + res.stderr)

  def test_t_cloud_03_gcp_terraform_and_launch_sh(self) -> None:
    gcp_dir = CLOUD_DIR / "gcp"
    vars_tf = (gcp_dir / "variables.tf").read_text(encoding="utf-8")
    main_tf = (gcp_dir / "main.tf").read_text(encoding="utf-8")
    out_tf = (gcp_dir / "outputs.tf").read_text(encoding="utf-8")

    tf_vars = set(re.findall(r'(?m)^variable "([^"]+)" \{', vars_tf))
    self.assertEqual(
        tf_vars, set(self.manifest["providers"]["gcp"]["parameters"])
    )

    self.assertIn(
        'contains(["us-west1", "us-central1", "us-east1"], var.region)', vars_tf
    )
    self.assertIn(
        'var.allow_paid_sku || var.machine_type == "e2-micro"', vars_tf
    )
    self.assertIn(
        'var.allow_paid_sku || var.boot_disk_type == "pd-standard"', vars_tf
    )
    self.assertIn("var.allow_paid_sku || var.boot_disk_size_gb <= 30", vars_tf)
    self.assertIn(
        "projects/ubuntu-os-cloud/global/images/family/ubuntu-2404-lts-amd64",
        vars_tf,
    )
    self.assertIn('default     = "STANDARD"', vars_tf)
    self.assertIn("sslmode=(require|verify-ca|verify-full)", vars_tf)

    for secret_var in ("database_url", "tailscale_auth_key"):
      m = re.search(
          rf'variable "{secret_var}" \{{(.*?)\n\}}', vars_tf, re.DOTALL
      )
      self.assertIsNotNone(m)
      assert m is not None
      self.assertIn("sensitive   = true", m.group(1))
      self.assertNotIn(f"var.{secret_var}", out_tf)

    for banned in (
        "google_compute_router_nat",
        "google_compute_address",
        "google_sql_database_instance",
        "google_compute_forwarding_rule",
        "google_secret_manager_secret",
        "google_kms_crypto_key",
    ):
      self.assertNotIn(banned, main_tf)

    self.assertIn('nonsensitive(var.tailscale_auth_key != "")', main_tf)
    self.assertIn("auto_create_subnetworks = false", main_tf)
    self.assertIn('count = local.connect_mode == "pairing" ? 1 : 0', main_tf)
    self.assertIn('ports    = ["80", "443"]', main_tf)
    self.assertNotIn('"22"', main_tf)
    self.assertIn("enable_secure_boot          = true", main_tf)
    self.assertIn("enable_vtpm                 = true", main_tf)
    self.assertIn("enable_integrity_monitoring = true", main_tf)
    self.assertIn('enable-oslogin          = "TRUE"', main_tf)
    self.assertIn('block-project-ssh-keys  = "TRUE"', main_tf)
    self.assertIn("scopes = []", main_tf)
    self.assertIn('units         = "1"', main_tf)
    for pct in ("0.5", "0.8", "1.0"):
      self.assertIn(f"threshold_percent = {pct}", main_tf)

    for ph in render.STAGE0_PLACEHOLDERS:
      self.assertIn("{{" + ph + "}}", main_tf, f"GCP missing placeholder {ph}")

    tf_bin = shutil.which("terraform")
    if tf_bin:
      res = _run([tf_bin, "fmt", "-check", str(gcp_dir)])
      self.assertEqual(res.returncode, 0, res.stdout + res.stderr)

    # launch.sh: reject secrets in argv, 0644 files, and non-TLS URLs.
    launch = gcp_dir / "launch.sh"
    self.assertEqual(_run([str(launch), "--help"]).returncode, 0)
    self.assertEqual(
        _run([str(launch), "--database-url=postgres://x"]).returncode, 2
    )
    self.assertEqual(
        _run([str(launch), "--tailscale-auth-key", "x"]).returncode, 2
    )

    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      fbin = tmp / "bin"
      fbin.mkdir()
      log_p = tmp / "calls.log"
      ack_p = tmp / "acked"
      (fbin / "terraform").write_text(
          "#!/bin/sh\n"
          f"echo \"tf $*\" >> '{log_p}'\n"
          'if [ "$1" = output ]; then\n'
          '  case "$3" in\n'
          "    zone) echo us-west1-b ;;\n"
          "    instance_name) echo impromptu ;;\n"
          "    connect_mode) echo pairing ;;\n"
          "  esac\n"
          "fi\n",
          encoding="utf-8",
      )
      (fbin / "gcloud").write_text(
          f'#!/bin/sh\necho "gc $*" >> \'{log_p}\'\ncase "$*" in\n '
          f" *impromptu-pairing-ack=1*) touch '{ack_p}' ;;\n "
          f" *get-guest-attributes*)\n    if [ ! -f '{ack_p}' ]; then echo"
          " 'https://203-0-113-5.sslip.io/?pair=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';"
          " fi ;;\nesac\n",
          encoding="utf-8",
      )
      (fbin / "terraform").chmod(0o755)
      (fbin / "gcloud").chmod(0o755)
      env = dict(os.environ, PATH=f"{fbin}:{os.environ['PATH']}")
      env.pop("DATABASE_URL", None)
      env.pop("TAILSCALE_AUTH_KEY", None)

      bad_db = tmp / "db.env"
      bad_db.write_text(
          "DATABASE_URL=postgres://u:pw@db.example.com/app?sslmode=disable\n",
          encoding="utf-8",
      )
      bad_db.chmod(0o644)
      self.assertNotEqual(
          _run(
              [
                  str(launch),
                  "--project",
                  "p1",
                  "--postgres-mode",
                  "external",
                  "--database-url-file",
                  str(bad_db),
                  "--yes",
              ],
              env=env,
          ).returncode,
          0,
      )
      bad_db.chmod(0o600)
      self.assertNotEqual(
          _run(
              [
                  str(launch),
                  "--project",
                  "p1",
                  "--postgres-mode",
                  "external",
                  "--database-url-file",
                  str(bad_db),
                  "--yes",
              ],
              env=env,
          ).returncode,
          0,
      )
      secret_pw = "SuperSecretDbPw98765"
      bad_db.write_text(
          f"DATABASE_URL=postgres://u:{secret_pw}@db.example.com/app?sslmode=verify-full\n",
          encoding="utf-8",
      )
      res = _run(
          [
              str(launch),
              "--project",
              "p1",
              "--postgres-mode",
              "external",
              "--database-url-file",
              str(bad_db),
              "--yes",
          ],
          env=env,
      )
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("https://203-0-113-5.sslip.io/?pair=", res.stdout)
      calls = log_p.read_text(encoding="utf-8")
      self.assertNotIn(secret_pw, calls)
      self.assertIn("impromptu-pairing-ack=1", calls)

      # Release tag / bundle SHA-256 overrides and post-apply tfstate chmod.
      launch_dir = tmp / "gcp-copy"
      launch_dir.mkdir()
      launch_copy = launch_dir / "launch.sh"
      shutil.copy2(launch, launch_copy)
      tfstate = launch_dir / "terraform.tfstate"
      tfstate.write_text("{}\n", encoding="utf-8")
      tfstate.chmod(0o644)
      env_log = tmp / "tf_env.log"
      (fbin / "terraform").write_text(
          "#!/bin/sh\n"
          f"echo \"tf $*\" >> '{log_p}'\n"
          'if [ "$1" = apply ]; then\n'
          f'  printf "%s|%s\\n" "$TF_VAR_release_tag"'
          f' "$TF_VAR_cloud_bundle_sha256" > "{env_log}"\n'
          "fi\n"
          'if [ "$1" = output ]; then\n'
          '  case "$3" in\n'
          "    zone) echo us-west1-b ;;\n"
          "    instance_name) echo impromptu ;;\n"
          "    connect_mode) echo pairing ;;\n"
          "  esac\n"
          "fi\n",
          encoding="utf-8",
      )
      (fbin / "terraform").chmod(0o755)
      self.assertNotEqual(
          _run(
              [str(launch_copy), "--project", "p1", "--release-tag", "bad"],
              env=env,
          ).returncode,
          0,
      )
      self.assertNotEqual(
          _run(
              [
                  str(launch_copy),
                  "--project",
                  "p1",
                  "--cloud-bundle-sha256",
                  "deadbeef",
              ],
              env=env,
          ).returncode,
          0,
      )
      ack_p.unlink()
      pin_sha = "b" * 64
      res_ov = _run(
          [
              str(launch_copy),
              "--project",
              "p1",
              "--release-tag",
              "v2.0.0-rc.1",
              "--cloud-bundle-sha256",
              pin_sha,
              "--yes",
          ],
          env=env,
      )
      self.assertEqual(res_ov.returncode, 0, res_ov.stderr)
      self.assertEqual(
          env_log.read_text(encoding="utf-8").strip(),
          f"v2.0.0-rc.1|{pin_sha}",
      )
      self.assertEqual(stat.S_IMODE(tfstate.stat().st_mode), 0o600)
      self.assertIn("enable-guest-attributes=FALSE", calls)

  def test_t_cloud_03_azure_bicep_arm_and_ui_definition(self) -> None:
    az_dir = CLOUD_DIR / "azure"
    bicep = (az_dir / "main.bicep").read_text(encoding="utf-8")
    arm_text = (az_dir / "azuredeploy.json").read_text(encoding="utf-8")
    ui_text = (az_dir / "createUiDefinition.json").read_text(encoding="utf-8")
    arm = json.loads(arm_text)
    ui = json.loads(ui_text)

    # Zero StandardSSD_LRS anywhere in Azure templates.
    for name, txt in (
        ("main.bicep", bicep),
        ("azuredeploy.json", arm_text),
        ("createUiDefinition.json", ui_text),
    ):
      self.assertNotIn("StandardSSD_LRS", txt, name)

    bicep_params = set(re.findall(r"(?m)^param ([A-Za-z0-9_]+) ", bicep))
    arm_params = set(arm["parameters"])
    self.assertEqual(bicep_params, arm_params)
    self.assertEqual(
        arm_params, set(self.manifest["providers"]["azure"]["parameters"])
    )

    bicep_vars = set(re.findall(r"(?m)^var ([A-Za-z0-9_]+) =", bicep))
    self.assertEqual(bicep_vars, set(arm["variables"]))

    bicep_outputs = set(re.findall(r"(?m)^output ([A-Za-z0-9_]+) ", bicep))
    self.assertEqual(bicep_outputs, set(arm["outputs"]))
    self.assertEqual(
        bicep_outputs,
        {"workbenchUrl", "connectMode", "postgresMode", "freeTierNotice"},
    )

    bicep_res = sorted(re.findall(r"(?m)^resource \S+ '([^']+)'", bicep))
    arm_res = sorted(f"{r['type']}@{r['apiVersion']}" for r in arm["resources"])
    self.assertEqual(bicep_res, arm_res)

    for banned in (
        "Microsoft.Network/bastionHosts",
        "Microsoft.Network/natGateways",
        "Microsoft.Network/loadBalancers",
        "Microsoft.KeyVault/",
        "Microsoft.Resources/deploymentScripts",
    ):
      self.assertFalse(any(r.startswith(banned) for r in arm_res), banned)

    ap = arm["parameters"]
    self.assertEqual(ap["vmSize"]["defaultValue"], "Standard_B1s")
    self.assertEqual(
        ap["vmSize"]["allowedValues"],
        ["Standard_B1s", "Standard_B2pts_v2", "Standard_B2ats_v2"],
    )
    self.assertEqual(ap["osDiskSizeGB"]["defaultValue"], 64)
    self.assertEqual(ap["osDiskSizeGB"]["maxValue"], 64)
    self.assertEqual(
        ap["osDiskStorageAccountType"]["defaultValue"], "Premium_LRS"
    )
    self.assertEqual(
        ap["osDiskStorageAccountType"]["allowedValues"], ["Premium_LRS"]
    )
    self.assertEqual(ap["osDiskDeleteOption"]["defaultValue"], "Detach")
    self.assertEqual(ap["tailscaleAuthKey"]["type"], "securestring")
    self.assertEqual(ap["postgresAdminPassword"]["type"], "securestring")

    # Verify NUMS SSH fallback key is literally SHA-256 of its stated preimage
    # and a valid canonical prime-order Ed25519 point.
    nums = arm["variables"]["discardedNumsSshKey"].split()
    self.assertEqual(nums[0], "ssh-ed25519")
    expected_pub = hashlib.sha256(
        b"impromptu-azure-discarded-ssh-key-v1:4"
    ).digest()
    expected_blob = (
        struct.pack(">I", 11)
        + b"ssh-ed25519"
        + struct.pack(">I", 32)
        + expected_pub
    )
    self.assertEqual(base64.b64decode(nums[1]), expected_blob)
    self.assertTrue(_is_prime_order_ed25519(expected_pub))

    # NSG: 0 custom rules in Mode A, strictly 80/443 in Mode B.
    nsg = next(
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.Network/networkSecurityGroups"
    )
    self.assertEqual(
        nsg["properties"]["securityRules"],
        "[if(variables('useTailscale'), createArray(),"
        " variables('pairingSecurityRules'))]",
    )
    rule_ports = {
        (r["properties"]["protocol"], r["properties"]["destinationPortRange"])
        for r in arm["variables"]["pairingSecurityRules"]
    }
    self.assertEqual(rule_ports, {("Tcp", "80"), ("Tcp", "443")})

    # Flexible Server: Standard_B1ms, 32 GiB, autoGrow Disabled, HA Disabled.
    pg = next(
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.DBforPostgreSQL/flexibleServers"
    )
    self.assertEqual(pg["sku"], {"name": "Standard_B1ms", "tier": "Burstable"})
    self.assertEqual(pg["properties"]["version"], "16")
    self.assertEqual(
        pg["properties"]["storage"],
        {"storageSizeGB": 32, "autoGrow": "Disabled"},
    )
    self.assertEqual(pg["properties"]["highAvailability"], {"mode": "Disabled"})
    self.assertEqual(
        pg["properties"]["backup"]["geoRedundantBackup"], "Disabled"
    )

    # VM: P6 tag, disablePasswordAuthentication=true, Ubuntu 24.04 Gen2.
    vm = next(
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.Compute/virtualMachines"
    )
    self.assertEqual(vm["tags"]["impromptu-disk-tier"], "P6")
    self.assertIs(
        vm["properties"]["osProfile"]["linuxConfiguration"][
            "disablePasswordAuthentication"
        ],
        True,
    )
    self.assertEqual(
        vm["properties"]["storageProfile"]["imageReference"]["offer"],
        "ubuntu-24_04-lts-gen2",
    )

    # Single public IPv4 only.
    pips = [
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.Network/publicIPAddresses"
    ]
    self.assertEqual(len(pips), 1)

    # $1.00/mo budget alert (80% Actual, 100% Forecasted).
    budget = next(
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.Consumption/budgets"
    )
    self.assertEqual(budget["properties"]["amount"], 1)
    self.assertEqual(
        budget["properties"]["notifications"]["actual_80"]["threshold"], 80
    )
    self.assertEqual(
        budget["properties"]["notifications"]["forecasted_100"]["threshold"],
        100,
    )

    # Stage0 template parity and all placeholders replaced.
    stage0_tmpl = (CLOUD_DIR / "cloud-init-stage0.yaml.tmpl").read_text(
        encoding="utf-8"
    )
    self.assertEqual(arm["variables"]["cloudInitStage0Template"], stage0_tmpl)
    for ph in render.STAGE0_PLACEHOLDERS:
      self.assertIn("{{" + ph + "}}", bicep)
      self.assertIn("{{" + ph + "}}", arm_text)

    # createUiDefinition outputs must be a subset of ARM parameters.
    self.assertTrue(set(ui["parameters"]["outputs"]).issubset(arm_params))
    self.assertEqual(
        ui["parameters"]["outputs"]["osDiskStorageAccountType"], "Premium_LRS"
    )
    self.assertEqual(ui["parameters"]["outputs"]["osDiskSizeGB"], 64)

  @unittest.skipUnless(yaml is not None, "PyYAML required")
  def test_stage0_placeholder_substitution_all_three_clouds(self) -> None:
    stage0_tmpl = (CLOUD_DIR / "cloud-init-stage0.yaml.tmpl").read_text(
        encoding="utf-8"
    )
    pub_text = (CLOUD_DIR / "release-signing-key.pub").read_text(
        encoding="utf-8"
    )
    rel_tag = self.manifest["release_tag"]
    rel_base = self.manifest["release_base_url"]
    bundle_sha = self.manifest["artifacts"]["cloud_init_bundle_sha256"]

    # All 22 placeholders must appear literally double-braced in stage0.
    self.assertEqual(len(render.STAGE0_PLACEHOLDERS), 22)
    for ph in render.STAGE0_PLACEHOLDERS:
      self.assertEqual(stage0_tmpl.count("{{" + ph + "}}"), 1, ph)
    self.assertEqual(
        set(render.LEFTOVER_IMP_PLACEHOLDER_RE.findall(stage0_tmpl)),
        {"{{" + ph + "}}" for ph in render.STAGE0_PLACEHOLDERS},
    )

    # Negative guards: collapsed single-brace tokens and missing Fn::Sub vars.
    collapsed = stage0_tmpl.replace("{{", "{").replace("}}", "}")
    with self.assertRaises(render.TemplateError):
      render.render_cfn_userdata_sub(collapsed, rel_tag, rel_base, bundle_sha)
    with self.assertRaises(render.TemplateError):
      render.worst_case_cfn_userdata_bytes("#cloud-config\n")

    def _b64(val: str) -> str:
      return base64.b64encode(val.encode("utf-8")).decode("ascii")

    def _assert_rendered(
        label: str,
        rendered: str,
        expected_env: dict[str, str],
        expected_boot: dict[str, str],
    ) -> None:
      self.assertEqual(
          render.LEFTOVER_IMP_PLACEHOLDER_RE.findall(rendered), [], label
      )
      self.assertNotIn("{{", rendered, label)
      self.assertNotIn("}}", rendered, label)
      doc = yaml.safe_load(rendered)
      wfs = {w["path"]: w for w in doc["write_files"]}
      env_lines = wfs["/etc/impromptu/cloud-provider.env"][
          "content"
      ].splitlines()
      parsed_env = dict(ln.split("=", 1) for ln in env_lines)
      self.assertEqual(parsed_env, expected_env, label)
      for rel, expected_plain in expected_boot.items():
        entry = wfs[f"/run/impromptu-bootstrap/{rel}"]
        self.assertEqual(entry["encoding"], "b64", f"{label}:{rel}")
        self.assertEqual(entry["permissions"], "0600", f"{label}:{rel}")
        decoded = base64.b64decode(entry["content"], validate=True).decode(
            "utf-8"
        )
        self.assertEqual(decoded, expected_plain, f"{label}:{rel}")
      self.assertEqual(
          wfs["/run/impromptu-bootstrap/stage0.sh"]["content"],
          render.STAGE0_SCRIPT,
          label,
      )
      self.assertEqual(
          wfs["/etc/impromptu/release-signing-key.pub"]["content"],
          pub_text,
          label,
      )

    # 1. AWS CloudFormation Fn::Sub simulation.
    cfn = _load_cfn_yaml(
        (CLOUD_DIR / "aws" / "cloudformation.yaml").read_text(encoding="utf-8")
    )
    sub_body, sub_map = cfn["Resources"]["ImpInstance"]["Properties"][
        "UserData"
    ]["Fn::Base64"]["Fn::Sub"]
    aws_vals = {
        "ConnectMode": "tailscale",
        "PostgresMode": "rds",
        "TailscaleHostname": "imp-aws",
        "DbHost": "imp.abc.us-east-1.rds.amazonaws.com",
        "TailscaleAuthKeyB64": _b64("ts-key-aws"),
        "RdsPasswordB64": _b64("rds-pw-aws!@#"),
        "CfnSignalUrlB64": _b64("https://cfn.example.invalid/sig?a=1&b=2"),
        "DomainNameB64": _b64("aws.example.invalid"),
        "TailscaleOwnerLoginB64": _b64("alice@example.invalid"),
    }
    self.assertEqual(
        set(aws_vals), set(sub_map) | {"PostgresMode", "TailscaleHostname"}
    )
    aws_rendered = sub_body
    for k, v in aws_vals.items():
      tok = "${" + k + "}"
      self.assertIn(tok, aws_rendered)
      aws_rendered = aws_rendered.replace(tok, v)
    self.assertEqual(re.findall(r"\$\{([^!}]+)\}", aws_rendered), [])
    aws_rendered = aws_rendered.replace("${!", "${")
    _assert_rendered(
        "aws",
        aws_rendered,
        {
            "IMP_CLOUD_PROVIDER": "aws",
            "IMP_CONNECT_MODE": "tailscale",
            "IMP_POSTGRES_MODE": "rds",
            "IMP_PUBLIC_DOMAIN": "",
            "IMP_EGRESS_CAP_MB": "0",
            "IMP_EGRESS_CONSERVE": "false",
            "IMP_FREE_TIER_EXPIRES_MONTHS": "12",
            "IMP_RELEASE_TAG": rel_tag,
            "IMP_RELEASE_BASE_URL": rel_base,
            "IMP_CLOUD_BUNDLE_SHA256": bundle_sha,
            "IMP_TS_HOSTNAME": "imp-aws",
            "IMP_TAILSCALE_OWNER_LOGIN": "",
            "IMP_DB_HOST": "imp.abc.us-east-1.rds.amazonaws.com",
            "IMP_DB_PORT": "5432",
            "IMP_DB_NAME": "impromptu",
            "IMP_DB_USER": "impromptu",
            "IMP_DISK_CLASS": "ssd",
            "IMP_ADMIN_SSH_KEY_PROVIDED": "false",
        },
        {
            "ts.key": "ts-key-aws",
            "db.pass": "rds-pw-aws!@#",
            "db.url": "",
            "cfn.url": "https://cfn.example.invalid/sig?a=1&b=2",
            "domain.txt": "aws.example.invalid",
            "ts-owner.txt": "alice@example.invalid",
        },
    )

    # 2. GCP Terraform main.tf replace() chain (default + override).
    main_tf = (CLOUD_DIR / "gcp" / "main.tf").read_text(encoding="utf-8")
    tf_steps = re.findall(
        r"(?m)^\s*([a-z0-9_]+)\s*=\s*replace\(local\.([a-z0-9_]+),\s*"
        r'"([^"]+)",\s*(.+)\)\s*$',
        main_tf,
    )
    self.assertEqual(len(tf_steps), 22)
    for label, eff_tag, eff_sha in (
        ("gcp-default", rel_tag, bundle_sha),
        ("gcp-override", "v2.3.4-rc.1", "c" * 64),
    ):
      tf_exprs = {
          "local.connect_mode": "pairing",
          "var.postgres_mode": "external",
          "local.effective_release_tag": eff_tag,
          "local.manifest.release_base_url": rel_base,
          "local.effective_bundle_sha256": eff_sha,
          "var.tailscale_hostname": "imp-gcp",
          "local.disk_class": "hdd",
          "base64encode(var.tailscale_auth_key)": _b64("ts-key-gcp"),
          "local.db_url_b64": _b64(
              "postgres://u:p@db.example.invalid/imp?sslmode=verify-full"
          ),
          "base64encode(var.domain_name)": _b64("gcp.example.invalid"),
          "base64encode(var.tailscale_owner_login)": _b64(
              "bob@example.invalid"
          ),
      }
      tf_state = {"stage0_00": stage0_tmpl}
      prev = "stage0_00"
      for dst, src, needle, expr in tf_steps:
        self.assertEqual(src, prev, f"{label}: broken chain at {dst}")
        self.assertIn(needle, tf_state[src], f"{label}: missing {needle}")
        if expr.startswith('"') and expr.endswith('"'):
          val = expr[1:-1]
        else:
          self.assertIn(expr, tf_exprs, f"{label}: unknown expr {expr}")
          val = tf_exprs[expr]
        tf_state[dst] = tf_state[src].replace(needle, val)
        prev = dst
      self.assertEqual(prev, "user_data")
      _assert_rendered(
          label,
          tf_state["user_data"],
          {
              "IMP_CLOUD_PROVIDER": "gcp",
              "IMP_CONNECT_MODE": "pairing",
              "IMP_POSTGRES_MODE": "external",
              "IMP_PUBLIC_DOMAIN": "",
              "IMP_EGRESS_CAP_MB": "1024",
              "IMP_EGRESS_CONSERVE": "true",
              "IMP_FREE_TIER_EXPIRES_MONTHS": "0",
              "IMP_RELEASE_TAG": eff_tag,
              "IMP_RELEASE_BASE_URL": rel_base,
              "IMP_CLOUD_BUNDLE_SHA256": eff_sha,
              "IMP_TS_HOSTNAME": "imp-gcp",
              "IMP_TAILSCALE_OWNER_LOGIN": "",
              "IMP_DB_HOST": "",
              "IMP_DB_PORT": "5432",
              "IMP_DB_NAME": "impromptu",
              "IMP_DB_USER": "impromptu",
              "IMP_DISK_CLASS": "hdd",
              "IMP_ADMIN_SSH_KEY_PROVIDED": "false",
          },
          {
              "ts.key": "ts-key-gcp",
              "db.pass": "",
              "db.url": (
                  "postgres://u:p@db.example.invalid/imp?sslmode=verify-full"
              ),
              "cfn.url": "",
              "domain.txt": "gcp.example.invalid",
              "ts-owner.txt": "bob@example.invalid",
          },
      )

    # 3. Azure main.bicep and azuredeploy.json replace() chains.
    az_expected_env = {
        "IMP_CLOUD_PROVIDER": "azure",
        "IMP_CONNECT_MODE": "tailscale",
        "IMP_POSTGRES_MODE": "flexible",
        "IMP_PUBLIC_DOMAIN": "",
        "IMP_EGRESS_CAP_MB": "15360",
        "IMP_EGRESS_CONSERVE": "false",
        "IMP_FREE_TIER_EXPIRES_MONTHS": "12",
        "IMP_RELEASE_TAG": rel_tag,
        "IMP_RELEASE_BASE_URL": rel_base,
        "IMP_CLOUD_BUNDLE_SHA256": bundle_sha,
        "IMP_TS_HOSTNAME": "imp-az",
        "IMP_TAILSCALE_OWNER_LOGIN": "",
        "IMP_DB_HOST": "imp-pg-xyz.postgres.database.azure.com",
        "IMP_DB_PORT": "5432",
        "IMP_DB_NAME": "impromptu",
        "IMP_DB_USER": "impromptu",
        "IMP_DISK_CLASS": "ssd",
        "IMP_ADMIN_SSH_KEY_PROVIDED": "true",
    }
    az_expected_boot = {
        "ts.key": "ts-key-az",
        "db.pass": "az-pg-pw!@#",
        "db.url": "",
        "cfn.url": "",
        "domain.txt": "az.example.invalid",
        "ts-owner.txt": "carol@example.invalid",
    }

    bicep = (CLOUD_DIR / "azure" / "main.bicep").read_text(encoding="utf-8")
    bicep_steps = re.findall(
        r"(?m)^var ([A-Za-z0-9_]+) = replace\(([A-Za-z0-9_]+), "
        r"'([^']+)', (.+)\)$",
        bicep,
    )
    self.assertEqual(len(bicep_steps), 22)
    bicep_exprs = {
        "connectMode": "tailscale",
        "postgresMode": "flexible",
        "releaseTag": rel_tag,
        "releaseBaseUrl": rel_base,
        "cloudBundleSha256": bundle_sha,
        "tailscaleHostname": "imp-az",
        "dbHost": "imp-pg-xyz.postgres.database.azure.com",
        "hasAdminSshKey ? 'true' : 'false'": "true",
        "base64(tailscaleAuthKey)": _b64("ts-key-az"),
        "dbPasswordB64": _b64("az-pg-pw!@#"),
        "base64(domainName)": _b64("az.example.invalid"),
        "base64(tailscaleOwnerLogin)": _b64("carol@example.invalid"),
    }
    b_state = {"cloudInitStage0Template": stage0_tmpl}
    prev = "cloudInitStage0Template"
    for dst, src, needle, expr in bicep_steps:
      self.assertEqual(src, prev, f"bicep: broken chain at {dst}")
      self.assertIn(needle, b_state[src], f"bicep: missing {needle}")
      if expr.startswith("'") and expr.endswith("'"):
        val = expr[1:-1]
      else:
        self.assertIn(expr, bicep_exprs, f"bicep: unknown expr {expr}")
        val = bicep_exprs[expr]
      b_state[dst] = b_state[src].replace(needle, val)
      prev = dst
    self.assertEqual(prev, "renderedCloudInit")
    _assert_rendered(
        "azure-bicep",
        b_state["renderedCloudInit"],
        az_expected_env,
        az_expected_boot,
    )

    arm_vars = json.loads(
        (CLOUD_DIR / "azure" / "azuredeploy.json").read_text(encoding="utf-8")
    )["variables"]
    arm_exprs = {
        "variables('connectMode')": "tailscale",
        "parameters('postgresMode')": "flexible",
        "variables('releaseTag')": arm_vars["releaseTag"],
        "variables('releaseBaseUrl')": arm_vars["releaseBaseUrl"],
        "variables('cloudBundleSha256')": arm_vars["cloudBundleSha256"],
        "parameters('tailscaleHostname')": "imp-az",
        "variables('dbHost')": "imp-pg-xyz.postgres.database.azure.com",
        "if(variables('hasAdminSshKey'), 'true', 'false')": "true",
        "base64(parameters('tailscaleAuthKey'))": _b64("ts-key-az"),
        "variables('dbPasswordB64')": _b64("az-pg-pw!@#"),
        "base64(parameters('domainName'))": _b64("az.example.invalid"),
        "base64(parameters('tailscaleOwnerLogin'))": _b64(
            "carol@example.invalid"
        ),
    }
    arm_names = [f"stage0_{i:02d}" for i in range(1, 22)] + [
        "renderedCloudInit"
    ]
    a_state = {"cloudInitStage0Template": arm_vars["cloudInitStage0Template"]}
    prev = "cloudInitStage0Template"
    for dst in arm_names:
      m = re.fullmatch(
          r"\[replace\(variables\('([A-Za-z0-9_]+)'\), '([^']+)', (.+)\)\]",
          arm_vars[dst],
      )
      self.assertIsNotNone(m, f"arm: unexpected expression for {dst}")
      assert m is not None
      src, needle, expr = m.groups()
      self.assertEqual(src, prev, f"arm: broken chain at {dst}")
      self.assertIn(needle, a_state[src], f"arm: missing {needle}")
      if expr.startswith("'") and expr.endswith("'"):
        val = expr[1:-1]
      else:
        self.assertIn(expr, arm_exprs, f"arm: unknown expr {expr}")
        val = arm_exprs[expr]
      a_state[dst] = a_state[src].replace(needle, val)
      prev = dst
    _assert_rendered(
        "azure-arm",
        a_state["renderedCloudInit"],
        az_expected_env,
        az_expected_boot,
    )
    self.assertEqual(b_state["renderedCloudInit"], a_state["renderedCloudInit"])

  def test_manifest_urls_secret_free_and_provider_cli_lock_valid(self) -> None:
    for pid, pinfo in self.manifest["providers"].items():
      urls = [pinfo["launch_url_template"], pinfo["default_launch_url"]]
      for pname, pmeta in pinfo["parameters"].items():
        if pmeta.get("secret"):
          self.assertIsNone(pmeta.get("url_param"), f"{pid}.{pname}")
          for u in urls:
            self.assertNotIn(
                pname.lower(), u.lower(), f"secret {pname} in {pid} URL"
            )
      for u in urls:
        self.assertTrue(u.startswith("https://"))

    lock = json.loads(
        (CLOUD_DIR / "provider-cli-lock.json").read_text(encoding="utf-8")
    )
    self.assertEqual(
        set(lock["providers"]), {"claude", "codex", "agy", "gemini", "opencode"}
    )


if __name__ == "__main__":
  unittest.main()
