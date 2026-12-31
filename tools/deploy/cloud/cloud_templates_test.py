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
import runpy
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


def _maybe_exec_python3_shim() -> None:
  """Allow a single-file test launcher to serve as `python3` for subshells."""
  if os.environ.get("IMP_CLOUD_TEST_PY_SHIM") != "1":
    return
  os.environ.pop("IMP_CLOUD_TEST_PY_SHIM", None)
  args = sys.argv[1:]
  while args and args[0] == "-B":
    args = args[1:]
  if not args:
    sys.exit(0)
  if args[0] in ("-", "-c"):
    if args[0] == "-":
      code = sys.stdin.read()
      sys.argv = args
    else:
      code = args[1]
      sys.argv = ["-c", *args[2:]]
    fd, tmp_path = tempfile.mkstemp(prefix="imp_py3_", suffix=".py")
    try:
      with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(code)
      runpy.run_path(tmp_path, run_name="__main__")
    finally:
      if os.path.exists(tmp_path):
        os.unlink(tmp_path)
    sys.exit(0)
  sys.argv = args
  runpy.run_path(args[0], run_name="__main__")
  sys.exit(0)


_maybe_exec_python3_shim()

yaml: Any = (
    importlib.import_module("yaml")
    if importlib.util.find_spec("yaml") is not None
    else None
)

_HERE = pathlib.Path(__file__).absolute().parent
CLOUD_DIR = (
    _HERE
    if (_HERE / "render.py").is_file()
    else pathlib.Path(__file__).resolve().parent
)
REPO_ROOT = CLOUD_DIR.parent.parent.parent
RELEASE_YML = REPO_ROOT / ".github" / "workflows" / "release.yml"
MIB = 1024 * 1024
UNPROVISIONED_PUBKEY_STUB = (
    "# Impromptu Ed25519 release-signing SPKI public key\n"
    "# STATUS: UNPROVISIONED\n"
)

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
    cnf = cert_dir / "openssl.cnf"
    cnf.write_text("[req]\ndistinguished_name = dn\n[dn]\n", encoding="ascii")
    res = _run([
        "openssl",
        "req",
        "-config",
        str(cnf),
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
    cls._orig_path = os.environ.get("PATH", "")
    cls._shim_dir = pathlib.Path(tempfile.mkdtemp(prefix="imp-cloud-shim-"))
    need_prepend = False
    if sys.executable and shutil.which("python3"):
      cls.python_bin = sys.executable
    else:
      argv0 = os.path.abspath(sys.argv[0])
      py_shim = cls._shim_dir / "python3"
      py_shim.write_text(
          f'#!/bin/sh\nexec env IMP_CLOUD_TEST_PY_SHIM=1 "{argv0}" "$@"\n',
          encoding="utf-8",
      )
      py_shim.chmod(0o755)
      cls.python_bin = str(py_shim)
      need_prepend = True
    curl_bin = os.environ.get("CURL_BIN", "")
    if curl_bin and not shutil.which("curl"):
      curl_abs = pathlib.Path(curl_bin).resolve()
      if curl_abs.is_file():
        (cls._shim_dir / "curl").symlink_to(curl_abs)
        need_prepend = True
    if need_prepend:
      os.environ["PATH"] = f"{cls._shim_dir}:{cls._orig_path}"
    cls.manifest = json.loads(
        (CLOUD_DIR / "manifest.json").read_text(encoding="utf-8")
    )
    cls.static_files = _static_files_map()

  @classmethod
  def tearDownClass(cls) -> None:
    os.environ["PATH"] = cls._orig_path
    shutil.rmtree(cls._shim_dir, ignore_errors=True)
    super().tearDownClass()

  def test_render_check_and_zero_rust_crates(self) -> None:
    self.assertEqual(render.main(["--cloud-dir", str(CLOUD_DIR), "--check"]), 0)
    for path in CLOUD_DIR.rglob("*"):
      if path.is_file():
        if "__pycache__" in path.parts or path.suffix == ".pyc":
          continue
        self.assertNotEqual(path.name, "Cargo.toml")
        self.assertNotEqual(path.suffix, ".rs")
        raw = path.read_bytes()
        if (
            path.name == "__init__.py"
            and not raw
            and os.environ.get("TEST_SRCDIR")
        ):
          continue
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
      self.assertNotIn("s3_mirror_status", m["artifacts"])
      self.assertNotIn("s3_template_bucket", m["artifacts"])
      self.assertEqual(
          m["providers"]["aws"]["template_url"],
          "https://github.com/danielsuo/impromptu/releases/download/v1.2.3-rc.1/cloudformation.yaml",
      )
      self.assertEqual(
          m["providers"]["azure"]["template_url"],
          "https://github.com/danielsuo/impromptu/releases/download/v1.2.3-rc.1/azuredeploy.json",
      )
      staged_man_txt = (out1 / "manifest.json").read_text(encoding="utf-8")
      for banned in (
          "s3.amazonaws.com",
          "cloudshell",
          "portal.azure.com",
          "console.aws.amazon.com",
          "launch_url_template",
          "default_launch_url",
      ):
        self.assertNotIn(banned, staged_man_txt)
      self.assertLessEqual(
          len((out1 / "cloudformation.yaml").read_bytes()),
          render.MAX_AWS_TEMPLATE_BYTES,
      )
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
                self.python_bin,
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
        rel: (CLOUD_DIR / rel).read_text(encoding="utf-8")
        for rel in (
            "lib.sh",
            "launch.sh",
            "aws/launch.sh",
            "gcp/launch.sh",
            "azure/launch.sh",
        )
    }
    scripts["stage0.sh"] = render.STAGE0_SCRIPT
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
      unprov_pub = tmp / "unprovisioned.pub"
      unprov_pub.write_text(UNPROVISIONED_PUBKEY_STUB, encoding="utf-8")
      self.assertEqual(
          render.inspect_signing_key(UNPROVISIONED_PUBKEY_STUB)[0],
          "unprovisioned",
      )
      self.assertEqual(
          render.inspect_signing_key(
              (CLOUD_DIR / "release-signing-key.pub").read_text(
                  encoding="utf-8"
              )
          )[0],
          "pinned",
      )
      self.assertEqual(self.manifest["signing"]["public_key_status"], "pinned")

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

        # (0) Unprovisioned release-signing-key.pub fails closed.
        _publish({archive_name: good_tar})
        env_unprov = dict(
            base_env,
            IMP_SIGNING_PUBKEY=str(unprov_pub),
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
    self.assertNotIn("publish-cloud-s3", doc["jobs"])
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
      unprov = UNPROVISIONED_PUBKEY_STUB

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

      # Verify publish hashes/uploads azuredeploy.json and cloudformation.yaml,
      # and build-server stamps embedded manifest.json before cargo build.
      pub_runs = "\n".join(
          s.get("run", "") for s in doc["jobs"]["publish"]["steps"]
      )
      self.assertGreaterEqual(pub_runs.count("azuredeploy.json"), 2)
      self.assertGreaterEqual(pub_runs.count("cloudformation.yaml"), 2)
      bs_steps = doc["jobs"]["build-server"]["steps"]
      step_ids = [s.get("id") for s in bs_steps]
      stamp_idx = step_ids.index("stamp-cloud-manifest")
      build_idx = step_ids.index("build")
      self.assertLess(stamp_idx, build_idx)
      self.assertIn("tools/deploy/cloud/render.py", bs_steps[stamp_idx]["run"])
      self.assertNotIn("S3_BUCKET", bs_steps[stamp_idx].get("env", {}))
      self.assertNotIn("S3_BUCKET", bs_steps[build_idx].get("env", {}))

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
                self.python_bin,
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
    self.assertEqual(
        set(resources["ImpInstance"]["DependsOn"]),
        {"ImpPublicDefaultRoute", "ImpPublicSubnetRouteAssoc"},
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
      # W1011 ignored: RdsMasterPassword uses NoEcho + first-boot rotation
      # instead of a billable AWS Secrets Manager secret.
      res = _run([cfn_lint, "-i", "W1011", "--", str(cfn_path)])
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
          ' *json\\(disks\\)*) printf "%s\\n" "${FAKE_GCP_DISKS_JSON:-}" ;;\n '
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

      # Unprovisioned signing key fails closed BEFORE terraform/gcloud run.
      unprov_pub = tmp / "unprov.pub"
      unprov_pub.write_text(UNPROVISIONED_PUBKEY_STUB, encoding="utf-8")
      res_unprov = _run(
          [str(launch), "--project", "p1", "--yes"],
          env=dict(env, IMP_SIGNING_PUBKEY=str(unprov_pub)),
      )
      self.assertNotEqual(res_unprov.returncode, 0)
      self.assertIn("unprovisioned", res_unprov.stderr)
      self.assertFalse(log_p.exists())

      # Unpaired budget flags fail closed before terraform/gcloud run.
      res_half_budget = _run(
          [
              str(launch),
              "--project",
              "p1",
              "--billing-account",
              "012345-ABCDEF-012345",
              "--yes",
          ],
          env=dict(env, IMP_SIGNING_PUBKEY=str(unprov_pub)),
      )
      self.assertNotEqual(res_half_budget.returncode, 0)
      self.assertIn("provided together", res_half_budget.stderr)
      self.assertFalse(log_p.exists())

      # Set up local mock HTTPS server serving Ed25519-signed releases.
      priv = tmp / "gcp-ed.key"
      pub = tmp / "gcp-ed.pub"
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
      srv_root = tmp / "gcp-srv"
      latest_sha = "a" * 64
      pin_sha = "b" * 64

      def _write_signed_rel(
          rel_dir: pathlib.Path, tag: str, b_sha: str, *, sign: bool = True
      ) -> None:
        rel_dir.mkdir(parents=True, exist_ok=True)
        man_bytes = json.dumps({
            "release_tag": tag,
            "artifacts": {"cloud_init_bundle_sha256": b_sha},
        }).encode("utf-8")
        (rel_dir / "manifest.json").write_bytes(man_bytes)
        man_sha = hashlib.sha256(man_bytes).hexdigest()
        sums = rel_dir / "SHA256SUMS"
        sums.write_text(
            f"{b_sha}  cloud-init.bundle.json\n{man_sha}  manifest.json\n",
            encoding="ascii",
        )
        sig = rel_dir / "SHA256SUMS.sig"
        if sign:
          self.assertEqual(
              _run([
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
              ]).returncode,
              0,
          )
        elif sig.exists():
          sig.unlink()

      _write_signed_rel(
          srv_root / "latest" / "download", "v1.9.0", latest_sha, sign=False
      )
      _write_signed_rel(
          srv_root / "download" / "v2.0.0-rc.1",
          "v2.0.0-rc.1",
          pin_sha,
          sign=True,
      )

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

      with _LocalHttpsServer(srv_root, tmp) as srv:
        signed_env = dict(
            env,
            IMP_RELEASE_BASE_URL=srv.base_url,
            IMP_SIGNING_PUBKEY=str(pub),
            CURL_CA_BUNDLE=str(srv.cert),
        )
        # Missing SHA256SUMS.sig fails closed before terraform/gcloud run.
        res_nosig = _run(
            [str(launch), "--project", "p1", "--yes"],
            env=signed_env,
        )
        self.assertNotEqual(res_nosig.returncode, 0)
        self.assertIn("SHA256SUMS.sig", res_nosig.stderr)
        self.assertFalse(log_p.exists())

        # Tampered manifest.json fails closed against signed SHA256SUMS.
        _write_signed_rel(
            srv_root / "latest" / "download", "v1.9.0", latest_sha, sign=True
        )
        (srv_root / "latest" / "download" / "manifest.json").write_text(
            '{"release_tag":"v9.9.9","artifacts":{"cloud_init_bundle_sha256":"'
            + latest_sha
            + '"}}',
            encoding="utf-8",
        )
        res_tamper = _run(
            [str(launch), "--project", "p1", "--yes"],
            env=signed_env,
        )
        self.assertNotEqual(res_tamper.returncode, 0)
        self.assertFalse(log_p.exists())

        # Valid signed latest release resolves v1.9.0 and latest_sha.
        _write_signed_rel(
            srv_root / "latest" / "download", "v1.9.0", latest_sha, sign=True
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
                "--billing-account",
                "012345-ABCDEF-012345",
                "--budget-email",
                "alerts@example.com",
                "--yes",
            ],
            env=signed_env,
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("https://203-0-113-5.sslip.io/?pair=", res.stdout)
        self.assertEqual(
            env_log.read_text(encoding="utf-8").strip(),
            f"v1.9.0|{latest_sha}",
        )
        calls = log_p.read_text(encoding="utf-8")
        self.assertNotIn(secret_pw, calls)
        self.assertIn("impromptu-pairing-ack=1", calls)
        self.assertIn("cloudresourcemanager.googleapis.com", calls)

        # Release tag / bundle SHA-256 overrides and post-apply tfstate chmod.
        launch_dir = tmp / "gcp-copy"
        launch_dir.mkdir()
        shutil.copy2(CLOUD_DIR / "lib.sh", tmp / "lib.sh")
        launch_copy = launch_dir / "launch.sh"
        shutil.copy2(launch, launch_copy)
        tfstate = launch_dir / "terraform.tfstate"
        tfstate.write_text("{}\n", encoding="utf-8")
        tfstate.chmod(0o644)
        self.assertNotEqual(
            _run(
                [str(launch_copy), "--project", "p1", "--release-tag", "bad"],
                env=signed_env,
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
                env=signed_env,
            ).returncode,
            0,
        )
        # Mismatched pinned --cloud-bundle-sha256 fails closed.
        self.assertNotEqual(
            _run(
                [
                    str(launch_copy),
                    "--project",
                    "p1",
                    "--release-tag",
                    "v2.0.0-rc.1",
                    "--cloud-bundle-sha256",
                    "c" * 64,
                    "--yes",
                ],
                env=signed_env,
            ).returncode,
            0,
        )
        ack_p.unlink()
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
            env=signed_env,
        )
        self.assertEqual(res_ov.returncode, 0, res_ov.stderr)
        self.assertEqual(
            env_log.read_text(encoding="utf-8").strip(),
            f"v2.0.0-rc.1|{pin_sha}",
        )
        self.assertEqual(stat.S_IMODE(tfstate.stat().st_mode), 0o600)
        self.assertIn("enable-guest-attributes=FALSE", calls)

        # P2.2: external --dry-run skips missing DATABASE_URL, validates set.
        r_ext_dry = _run(
            [
                str(launch_copy),
                "--project",
                "p1",
                "--postgres-mode",
                "external",
                "--dry-run",
            ],
            env=signed_env,
        )
        self.assertEqual(r_ext_dry.returncode, 0, r_ext_dry.stderr)
        r_ext_bad = _run(
            [
                str(launch_copy),
                "--project",
                "p1",
                "--postgres-mode",
                "external",
                "--dry-run",
            ],
            env=dict(
                signed_env,
                DATABASE_URL=(
                    "postgres://u:pw@db.example.com/app?sslmode=disable"
                ),
            ),
        )
        self.assertNotEqual(r_ext_bad.returncode, 0)

        # P2.3: reject non-Always-Free region & invalid IMP_RETAIN_STORAGE.
        r_bad_reg = _run(
            [
                str(launch_copy),
                "--project",
                "p1",
                "--region",
                "europe-west1",
                "--dry-run",
            ],
            env=signed_env,
        )
        self.assertNotEqual(r_bad_reg.returncode, 0)
        self.assertIn("Always-Free", r_bad_reg.stderr)
        r_bad_ret = _run(
            [str(launch_copy), "--project", "p1", "--dry-run"],
            env=dict(signed_env, IMP_RETAIN_STORAGE="maybe"),
        )
        self.assertNotEqual(r_bad_ret.returncode, 0)

        # P1.1: non-TTY/piped deploy without --yes fails before init/APIs.
        log_p.write_text("", encoding="utf-8")
        r_notty_apply = subprocess.run(
            [str(launch_copy), "--project", "p1", "--connect-mode", "pairing"],
            env=signed_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            start_new_session=True,
            check=False,
            timeout=30,
        )
        self.assertNotEqual(r_notty_apply.returncode, 0)
        self.assertIn("--yes", r_notty_apply.stderr)
        self.assertEqual(log_p.read_text(encoding="utf-8"), "")

        # P3.1: ambient DATABASE_URL is not leaked into TF_VAR in local mode.
        db_leak = tmp / "db-leak.txt"
        orig_tf = (fbin / "terraform").read_text(encoding="utf-8")
        (fbin / "terraform").write_text(
            orig_tf.replace(
                "#!/bin/sh\n",
                f'#!/bin/sh\nprintf "%s" "${{TF_VAR_database_url:-}}" >'
                f" '{db_leak}'\n",
                1,
            ),
            encoding="utf-8",
        )
        ack_p.unlink(missing_ok=True)
        r_loc_amb = _run(
            [
                str(launch_copy),
                "--project",
                "p1",
                "--postgres-mode",
                "local",
                "--yes",
            ],
            env=dict(
                signed_env,
                DATABASE_URL="postgres://ambient:secret@other.invalid/db",
            ),
        )
        self.assertEqual(r_loc_amb.returncode, 0, r_loc_amb.stderr)
        self.assertEqual(db_leak.read_text(encoding="utf-8"), "")
        (fbin / "terraform").write_text(orig_tf, encoding="utf-8")

      # P1.2: non-TTY --destroy --no-retain-storage without --yes fails before
      # flipping boot-disk auto-delete or calling terraform.
      log_p.write_text("", encoding="utf-8")
      r_notty_del = subprocess.run(
          [
              str(launch_copy),
              "--project",
              "p1",
              "--destroy",
              "--no-retain-storage",
          ],
          env=dict(env, IMP_SIGNING_PUBKEY=str(unprov_pub)),
          stdin=subprocess.DEVNULL,
          capture_output=True,
          text=True,
          start_new_session=True,
          check=False,
          timeout=30,
      )
      self.assertNotEqual(r_notty_del.returncode, 0)
      self.assertIn("--yes", r_notty_del.stderr)
      self.assertEqual(log_p.read_text(encoding="utf-8"), "")

      # --destroy --no-retain-storage works offline (even unprovisioned) and
      # flips boot-disk auto-delete BEFORE terraform destroy.
      log_p.write_text("", encoding="utf-8")
      res_destroy = _run(
          [
              str(launch_copy),
              "--project",
              "p1",
              "--postgres-mode",
              "external",
              "--destroy",
              "--no-retain-storage",
              "--yes",
          ],
          env=dict(env, IMP_SIGNING_PUBKEY=str(unprov_pub)),
      )
      self.assertEqual(res_destroy.returncode, 0, res_destroy.stderr)
      d_calls = log_p.read_text(encoding="utf-8")
      self.assertIn(
          "set-disk-auto-delete impromptu --auto-delete --disk=impromptu",
          d_calls,
      )
      self.assertLess(
          d_calls.index("set-disk-auto-delete"),
          d_calls.index("tf destroy"),
      )
      # P3.3: uses boot disk deviceName from describe when present.
      log_p.write_text("", encoding="utf-8")
      res_destroy_dev = _run(
          [
              str(launch_copy),
              "--project",
              "p1",
              "--destroy",
              "--no-retain-storage",
              "--yes",
          ],
          env=dict(
              env,
              IMP_SIGNING_PUBKEY=str(unprov_pub),
              FAKE_GCP_DISKS_JSON=json.dumps({
                  "disks": [
                      {"boot": False, "deviceName": "data-0"},
                      {"boot": True, "deviceName": "persistent-disk-0"},
                  ]
              }),
          ),
      )
      self.assertEqual(res_destroy_dev.returncode, 0, res_destroy_dev.stderr)
      self.assertIn(
          "--auto-delete --device-name=persistent-disk-0",
          log_p.read_text(encoding="utf-8"),
      )

  def test_t_cloud_03_azure_bicep_and_arm(self) -> None:
    az_dir = CLOUD_DIR / "azure"
    bicep = (az_dir / "main.bicep").read_text(encoding="utf-8")
    arm_text = (az_dir / "azuredeploy.json").read_text(encoding="utf-8")
    self.assertFalse((az_dir / "createUiDefinition.json").exists())
    arm = json.loads(arm_text)

    # Zero StandardSSD_LRS anywhere in Azure templates.
    for name, txt in (
        ("main.bicep", bicep),
        ("azuredeploy.json", arm_text),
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
    self.assertEqual(ap["osDiskSizeGB"]["minValue"], 33)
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
        "ubuntu-24_04-lts",
    )
    pg_db = next(
        r
        for r in arm["resources"]
        if r["type"] == "Microsoft.DBforPostgreSQL/flexibleServers/databases"
    )
    self.assertEqual(pg_db["properties"]["collation"], "C.utf8")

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

  def test_manifest_scripts_secret_free_and_provider_cli_lock_valid(
      self,
  ) -> None:
    expected_url = (
        "https://raw.githubusercontent.com/danielsuo/impromptu/main/"
        "tools/deploy/cloud/launch.sh"
    )
    for pid, pinfo in self.manifest["providers"].items():
      for legacy in (
          "launch_url_template",
          "default_launch_url",
          "ui_definition_path",
      ):
        self.assertNotIn(legacy, pinfo, f"{pid}.{legacy}")
      self.assertEqual(
          pinfo["script_path"], f"tools/deploy/cloud/{pid}/launch.sh"
      )
      self.assertTrue((REPO_ROOT / pinfo["script_path"]).is_file())
      self.assertEqual(pinfo["script_url"], expected_url)
      cmds = [pinfo["script_command_template"], pinfo["script_command"]]
      for pname, pmeta in pinfo["parameters"].items():
        self.assertNotIn("url_param", pmeta, f"{pid}.{pname}")
        if pmeta.get("secret"):
          for c in cmds:
            self.assertNotIn(
                pname.lower(), c.lower(), f"secret {pname} in {pid} command"
            )
      for c in cmds:
        self.assertTrue(
            c.startswith(
                f"curl -fsSL {expected_url} | bash -s -- --provider {pid} "
            )
        )

    lock = json.loads(
        (CLOUD_DIR / "provider-cli-lock.json").read_text(encoding="utf-8")
    )
    self.assertEqual(
        set(lock["providers"]), {"claude", "codex", "agy", "gemini", "opencode"}
    )

  def test_script_command_matrix_and_no_console_or_s3_redirects(self) -> None:
    """Expand all 204 UI script-command combos and forbid S3/console URLs."""
    self.assertFalse((CLOUD_DIR / "gcp" / "cloudshell-tutorial.md").exists())
    self.assertFalse((CLOUD_DIR / "azure" / "createUiDefinition.json").exists())
    self.assertLessEqual(
        len((CLOUD_DIR / "aws" / "cloudformation.yaml").read_bytes()),
        render.MAX_AWS_TEMPLATE_BYTES,
    )
    banned_tokens = (
        "impromptu-cloud-templates",
        "s3.amazonaws.com",
        "templateURL=",
        "quickcreate",
        "cloudshell",
        "console.aws.amazon.com",
        "console.cloud.google.com",
        "portal.azure.com",
        "createUiDefinition",
        "IMP_AWS_TEMPLATE_S3_BUCKET",
        "IMP_AWS_TEMPLATE_ROLE_ARN",
        "publish-cloud-s3",
    )
    for rel in (
        "manifest.json",
        "render.py",
        "README.md",
        "lib.sh",
        "launch.sh",
        "aws/launch.sh",
        "aws/cloudformation.yaml",
        "gcp/launch.sh",
        "azure/launch.sh",
        "azure/main.bicep",
        "azure/azuredeploy.json",
    ):
      txt = (CLOUD_DIR / rel).read_text(encoding="utf-8")
      for tok in banned_tokens:
        self.assertNotIn(tok, txt, f"{rel} contains {tok}")
    rel_yml_txt = RELEASE_YML.read_text(encoding="utf-8")
    for tok in banned_tokens:
      self.assertNotIn(tok, rel_yml_txt, f"release.yml contains {tok}")

    combos = 0
    for pid, pinfo in self.manifest["providers"].items():
      tpl_url = pinfo.get("template_url", "")
      if tpl_url:
        self.assertTrue(
            tpl_url.startswith(
                "https://github.com/danielsuo/impromptu/releases/"
            ),
            tpl_url,
        )
      default_pg = next(
          m["id"] for m in pinfo["postgres_modes"] if m["default"]
      )
      self.assertEqual(
          pinfo["script_command"],
          pinfo["script_command_template"].format(
              region=pinfo["default_region"],
              postgres_mode=default_pg,
              instance_type=pinfo["compute"]["default_sku"],
              connect_mode="tailscale",
          ),
      )
      for region in pinfo["regions"]:
        for pg in pinfo["postgres_modes"]:
          for sku in pinfo["compute"]["allowed_skus"]:
            for mode in ("tailscale", "pairing"):
              cmd = pinfo["script_command_template"].format(
                  region=region,
                  postgres_mode=pg["id"],
                  instance_type=sku,
                  connect_mode=mode,
              )
              self.assertNotIn("{", cmd)
              self.assertNotIn("}", cmd)
              self.assertIn(f"--provider {pid}", cmd)
              self.assertIn(f"--region {region}", cmd)
              self.assertIn(f"--postgres-mode {pg['id']}", cmd)
              self.assertIn(f"--connect-mode {mode}", cmd)
              if pid in ("aws", "azure"):
                self.assertIn(f"--instance-type {sku}", cmd)
              combos += 1
    self.assertEqual(combos, 204)

  def test_aws_azure_and_unified_launch_scripts(self) -> None:
    """Hermetically test aws/azure/gcp launch.sh and unified launch.sh."""
    aws_sh = CLOUD_DIR / "aws" / "launch.sh"
    az_sh = CLOUD_DIR / "azure" / "launch.sh"
    gcp_sh = CLOUD_DIR / "gcp" / "launch.sh"
    uni_sh = CLOUD_DIR / "launch.sh"

    for sh in (aws_sh, az_sh, gcp_sh, uni_sh):
      self.assertEqual(_run([str(sh), "--help"]).returncode, 0, sh.name)
      self.assertEqual(
          _run([str(sh), "--tailscale-auth-key=secret"]).returncode, 2, sh.name
      )
    self.assertEqual(_run([str(aws_sh), "--db-password", "x"]).returncode, 2)
    self.assertEqual(
        _run([str(az_sh), "--postgres-admin-password=x"]).returncode, 2
    )
    self.assertNotEqual(_run([str(uni_sh)]).returncode, 0)
    self.assertNotEqual(_run([str(uni_sh), "--provider", "oci"]).returncode, 0)

    with tempfile.TemporaryDirectory() as td:
      tmp = pathlib.Path(td)
      fbin = tmp / "bin"
      fbin.mkdir()
      log_p = tmp / "cli.log"
      cap_params = tmp / "captured-params.json"
      cap_meta = tmp / "captured-meta.txt"
      pair_tok = "A" * 43

      (fbin / "aws").write_text(
          "#!/usr/bin/env bash\n"
          "set -euo pipefail\n"
          f'printf "aws %s\\n" "$*" >> "{log_p}"\n'
          'if [[ "${1:-}" == "--version" ]]; then echo'
          ' "${FAKE_AWS_VER:-aws-cli/2.22.0 Python/3.12}"; exit 0; fi\n'
          'if [[ "${1:-}" == "cloudformation" && "${2:-}" == "deploy" ]];'
          " then\n"
          "  while [[ $# -gt 0 ]]; do\n"
          '    if [[ "$1" == "--parameter-overrides" ]]; then\n'
          '      pf="${2#file://}"\n'
          f'      cp "$pf" "{cap_params}"\n'
          '      printf "%s|%s\\n" "$pf" "$(stat -c %a "$pf")" >'
          f' "{cap_meta}"\n'
          "    fi\n"
          "    shift\n"
          "  done\n"
          "  exit 0\n"
          "fi\n"
          'if [[ "${1:-}" == "cloudformation" && "${2:-}" == "describe-stacks"'
          " ]]; then\n"
          '  if [[ "$*" == *StackStatus* ]]; then\n'
          '    if [[ -n "${FAKE_AWS_STACK_INFO:-}" ]]; then\n'
          '      printf "%s\\n" "${FAKE_AWS_STACK_INFO}"; exit 0\n'
          "    fi\n"
          "    exit 254\n"
          "  fi\n"
          "  echo 'https://imp.tailtest.ts.net'\n"
          "  exit 0\n"
          "fi\n"
          'if [[ "${1:-}" == "ec2" && "${2:-}" == "describe-instances" ]];'
          ' then echo "${FAKE_AWS_INST_STATE-running}"; exit 0; fi\n'
          'if [[ "${1:-}" == "rds" && "${2:-}" == "describe-db-instances" ]];'
          ' then echo "${FAKE_AWS_RDS_STATE-available}"; exit 0; fi\n'
          'if [[ "${1:-}" == "cloudformation" && "${2:-}" =='
          ' "describe-stack-resource" ]]; then\n'
          '  case "$*" in\n'
          "    *ImpInstance*) echo 'i-0123456789abcdef0' ;;\n"
          "    *ImpRdsInstanceRetain*) echo 'imp-rds-retain-1' ;;\n"
          "  esac\n"
          "  exit 0\n"
          "fi\n"
          "exit 0\n",
          encoding="utf-8",
      )
      (fbin / "az").write_text(
          "#!/usr/bin/env bash\n"
          "set -euo pipefail\n"
          f'printf "az %s\\n" "$*" >> "{log_p}"\n'
          'if [[ "${1:-}" == "group" && "${2:-}" == "exists" ]]; then'
          ' echo "${FAKE_AZ_RG_EXISTS:-false}"; exit 0; fi\n'
          'if [[ "${1:-}" == "vm" && "${2:-}" == "show" ]]; then'
          ' printf "%s\\n" "${FAKE_AZ_EXISTING_VM:-}"; exit 0; fi\n'
          'if [[ "${1:-}" == "postgres" && "${2:-}" == "flexible-server" ]];'
          ' then printf "%s\\n" "${FAKE_AZ_EXISTING_PG:-}"; exit 0; fi\n'
          'if [[ "${1:-}" == "deployment" && "${2:-}" == "group" && "${3:-}" =='
          ' "create" ]]; then\n'
          "  while [[ $# -gt 0 ]]; do\n"
          '    if [[ "$1" == "--parameters" ]]; then\n'
          '      pf="${2#@}"\n'
          f'      cp "$pf" "{cap_params}"\n'
          '      printf "%s|%s\\n" "$pf" "$(stat -c %a "$pf")" >'
          f' "{cap_meta}"\n'
          "    fi\n"
          "    shift\n"
          "  done\n"
          "  exit 0\n"
          "fi\n"
          'if [[ "${1:-}" == "vm" && "${2:-}" == "run-command" ]]; then\n'
          '  if [[ "$*" == *pairing_url* ]]; then\n'
          f"    echo 'https://203-0-113-9.sslip.io/?pair={pair_tok}'\n"
          "  else\n"
          "    echo 'https://imp.tailtest.ts.net'\n"
          "  fi\n"
          "  exit 0\n"
          "fi\n"
          "exit 0\n",
          encoding="utf-8",
      )
      for name in ("gcloud", "terraform"):
        (fbin / name).write_text(
            f'#!/bin/sh\necho "{name} $*" >> "{log_p}"\nexit 0\n',
            encoding="utf-8",
        )
      for p in fbin.iterdir():
        p.chmod(0o755)

      priv = tmp / "ed.key"
      pub = tmp / "ed.pub"
      unprov = tmp / "unprov.pub"
      unprov.write_text(UNPROVISIONED_PUBKEY_STUB, encoding="utf-8")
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

      srv_root = tmp / "srv"
      rel_dir = srv_root / "releases" / "latest" / "download"
      rel_dir.mkdir(parents=True)
      self.assertEqual(
          render.main([
              "--cloud-dir",
              str(CLOUD_DIR),
              "--stage-release",
              "--tag",
              "v3.1.0",
              "--out-dir",
              str(rel_dir),
          ]),
          0,
      )
      sum_lines = []
      for fname in (
          "azuredeploy.json",
          "cloud-init.bundle.json",
          "cloudformation.yaml",
          "manifest.json",
      ):
        digest = hashlib.sha256((rel_dir / fname).read_bytes()).hexdigest()
        sum_lines.append(f"{digest}  {fname}")
      sums = rel_dir / "SHA256SUMS"
      sums.write_text("\n".join(sum_lines) + "\n", encoding="ascii")
      sig = rel_dir / "SHA256SUMS.sig"
      self.assertEqual(
          _run([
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
          ]).returncode,
          0,
      )

      # Tampered release (valid signature, modified templates).
      bad_dir = srv_root / "releases" / "download" / "v3.1.1"
      shutil.copytree(rel_dir, bad_dir)
      (bad_dir / "cloudformation.yaml").write_text(
          "# tampered\n", encoding="utf-8"
      )
      (bad_dir / "azuredeploy.json").write_text("{}\n", encoding="utf-8")

      # Unsigned release.
      unsig_dir = srv_root / "releases" / "download" / "v3.1.2"
      shutil.copytree(rel_dir, unsig_dir)
      (unsig_dir / "SHA256SUMS.sig").unlink()

      # Mirror minimal raw cloud files for standalone `bash -s --` test.
      raw_dir = srv_root / "raw"
      for rel in (
          "lib.sh",
          "manifest.json",
          "cloud-init-stage0.yaml.tmpl",
          "aws/launch.sh",
          "azure/launch.sh",
          "gcp/launch.sh",
          "gcp/main.tf",
          "gcp/variables.tf",
          "gcp/outputs.tf",
      ):
        dst = raw_dir / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(CLOUD_DIR / rel, dst)
      shutil.copy2(pub, raw_dir / "release-signing-key.pub")

      ts_secret = "tskey-auth-FakeSecretToken9999"
      ts_file = tmp / "ts.key"
      ts_file.write_text(ts_secret + "\n", encoding="ascii")
      ts_file.chmod(0o600)

      with _LocalHttpsServer(srv_root, tmp) as srv:
        base_env = dict(
            os.environ,
            PATH=f"{fbin}:{os.environ['PATH']}",
            CURL_CA_BUNDLE=str(srv.cert),
            IMP_RELEASE_BASE_URL=f"{srv.base_url}/releases",
            IMP_SIGNING_PUBKEY=str(pub),
            IMP_NO_TTY="1",
        )
        for k in (
            "TAILSCALE_AUTH_KEY",
            "IMP_DB_PASSWORD",
            "DATABASE_URL",
            "IMP_GCP_STATE_DIR",
        ):
          base_env.pop(k, None)

        # AWS CLI v1 rejected; unprovisioned/unsigned/tampered fail closed.
        r_v1 = _run(
            [str(aws_sh), "--dry-run"],
            env=dict(base_env, FAKE_AWS_VER="aws-cli/1.32.0"),
        )
        self.assertNotEqual(r_v1.returncode, 0)
        self.assertIn("AWS CLI v2", r_v1.stderr)

        r_unp = _run(
            [str(aws_sh), "--dry-run"],
            env=dict(base_env, IMP_SIGNING_PUBKEY=str(unprov)),
        )
        self.assertNotEqual(r_unp.returncode, 0)
        self.assertIn("unprovisioned", r_unp.stderr)

        r_unsig = _run(
            [str(aws_sh), "--release-tag", "v3.1.2", "--dry-run"], env=base_env
        )
        self.assertNotEqual(r_unsig.returncode, 0)
        self.assertIn("unsigned", r_unsig.stderr)

        for sh, asset in (
            (aws_sh, "cloudformation.yaml"),
            (az_sh, "azuredeploy.json"),
        ):
          r_bad = _run(
              [str(sh), "--release-tag", "v3.1.1", "--dry-run"], env=base_env
          )
          self.assertNotEqual(r_bad.returncode, 0)
          self.assertIn(f"{asset} SHA-256 mismatch", r_bad.stderr)

        # --connect-mode enforcement (never silently falls back to pairing).
        for sh, extra in (
            (aws_sh, []),
            (az_sh, []),
            (gcp_sh, ["--project", "demo-proj-1"]),
        ):
          r_nokey = _run(
              [str(sh), *extra, "--connect-mode", "tailscale", "--yes"],
              env=base_env,
          )
          self.assertNotEqual(r_nokey.returncode, 0)
          self.assertIn("TAILSCALE_AUTH_KEY", r_nokey.stderr)
          r_conflict = _run(
              [
                  str(sh),
                  *extra,
                  "--connect-mode",
                  "pairing",
                  "--tailscale-key-file",
                  str(ts_file),
                  "--yes",
              ],
              env=base_env,
          )
          self.assertNotEqual(r_conflict.returncode, 0)

        # Dry-run across all 3 providers makes zero mutating CLI calls.
        log_p.write_text("", encoding="utf-8")
        r_aws_dry = _run(
            [
                str(uni_sh),
                "--provider",
                "aws",
                "--region",
                "us-west-2",
                "--postgres-mode",
                "rds",
                "--connect-mode",
                "tailscale",
                "--dry-run",
            ],
            env=base_env,
        )
        self.assertEqual(r_aws_dry.returncode, 0, r_aws_dry.stderr)
        self.assertIn("dry-run OK: release=v3.1.0", r_aws_dry.stdout)
        r_az_dry = _run(
            [
                str(uni_sh),
                "--provider",
                "azure",
                "--region",
                "westus2",
                "--postgres-mode",
                "flexible",
                "--connect-mode",
                "tailscale",
                "--dry-run",
            ],
            env=base_env,
        )
        self.assertEqual(r_az_dry.returncode, 0, r_az_dry.stderr)
        self.assertIn("dry-run OK: release=v3.1.0", r_az_dry.stdout)
        r_gcp_dry = _run(
            [
                str(uni_sh),
                "--provider",
                "gcp",
                "--project",
                "demo-proj-1",
                "--region",
                "us-central1",
                "--connect-mode",
                "tailscale",
                "--dry-run",
            ],
            env=base_env,
        )
        self.assertEqual(r_gcp_dry.returncode, 0, r_gcp_dry.stderr)
        self.assertIn("dry-run OK: release=v3.1.0", r_gcp_dry.stdout)
        self.assertEqual(
            log_p.read_text(encoding="utf-8").strip(), "aws --version"
        )

        # AWS full deploy (rds + tailscale): 0600 params file, shredded on exit.
        log_p.write_text("", encoding="utf-8")
        r_aws = _run(
            [
                str(aws_sh),
                "--region",
                "us-east-2",
                "--instance-type",
                "t4g.micro",
                "--postgres-mode",
                "rds",
                "--connect-mode",
                "tailscale",
                "--tailscale-key-file",
                str(ts_file),
                "--yes",
            ],
            env=base_env,
        )
        self.assertEqual(r_aws.returncode, 0, r_aws.stderr)
        self.assertIn("https://imp.tailtest.ts.net", r_aws.stdout)
        pf_path, pf_mode = (
            cap_meta.read_text(encoding="utf-8").strip().split("|")
        )
        self.assertEqual(pf_mode, "600")
        self.assertFalse(pathlib.Path(pf_path).exists())
        aws_params = {
            item["ParameterKey"]: item["ParameterValue"]
            for item in json.loads(cap_params.read_text(encoding="utf-8"))
        }
        self.assertEqual(aws_params["InstanceType"], "t4g.micro")
        self.assertEqual(aws_params["PostgresMode"], "rds")
        self.assertEqual(aws_params["TailscaleAuthKey"], ts_secret)
        self.assertRegex(
            aws_params["RdsMasterPassword"], r'^[^/@" \t\r\n]{32}$'
        )
        aws_log = log_p.read_text(encoding="utf-8")
        self.assertIn("aws cloudformation deploy", aws_log)
        self.assertIn("--template-file", aws_log)
        self.assertNotIn(ts_secret, aws_log)
        self.assertNotIn(aws_params["RdsMasterPassword"], aws_log)

        # P1.3 (AWS): re-run on existing RDS stack omits RdsMasterPassword
        # (UsePreviousValue); REVIEW_IN_PROGRESS still generates one.
        for stack_info, expect_present in (
            ("CREATE_COMPLETE\trds", False),
            ("UPDATE_COMPLETE\trds", False),
            ("REVIEW_IN_PROGRESS\trds", True),
            ("CREATE_COMPLETE\tlocal", True),
        ):
          r_aws_re = _run(
              [
                  str(aws_sh),
                  "--postgres-mode",
                  "rds",
                  "--connect-mode",
                  "pairing",
                  "--yes",
              ],
              env=dict(base_env, FAKE_AWS_STACK_INFO=stack_info),
          )
          self.assertEqual(r_aws_re.returncode, 0, r_aws_re.stderr)
          re_keys = {
              item["ParameterKey"]
              for item in json.loads(cap_params.read_text(encoding="utf-8"))
          }
          self.assertEqual(
              "RdsMasterPassword" in re_keys, expect_present, stack_info
          )

        # AWS destroy requires --yes; --no-retain-storage drops EBS & snapshot.
        self.assertNotEqual(
            _run([str(aws_sh), "--destroy"], env=base_env).returncode, 0
        )
        self.assertEqual(
            _run(
                [str(aws_sh), "--destroy", "--dry-run"], env=base_env
            ).returncode,
            0,
        )
        log_p.write_text("", encoding="utf-8")
        r_aws_del = _run(
            [str(aws_sh), "--destroy", "--no-retain-storage", "--yes"],
            env=base_env,
        )
        self.assertEqual(r_aws_del.returncode, 0, r_aws_del.stderr)
        del_log = log_p.read_text(encoding="utf-8")
        self.assertLess(
            del_log.index("modify-instance-attribute"),
            del_log.index("delete-stack"),
        )
        self.assertLess(
            del_log.index("--skip-final-snapshot"),
            del_log.index("delete-stack"),
        )
        # P2.4: retrying destroy skips terminated EC2 and deleting/gone RDS.
        log_p.write_text("", encoding="utf-8")
        r_aws_retry = _run(
            [str(aws_sh), "--destroy", "--no-retain-storage", "--yes"],
            env=dict(
                base_env,
                FAKE_AWS_INST_STATE="terminated",
                FAKE_AWS_RDS_STATE="deleting",
            ),
        )
        self.assertEqual(r_aws_retry.returncode, 0, r_aws_retry.stderr)
        retry_log = log_p.read_text(encoding="utf-8")
        self.assertNotIn("modify-instance-attribute", retry_log)
        self.assertNotIn("delete-db-instance", retry_log)
        self.assertIn("wait db-instance-deleted", retry_log)
        log_p.write_text("", encoding="utf-8")
        r_aws_gone = _run(
            [str(aws_sh), "--destroy", "--no-retain-storage", "--yes"],
            env=dict(
                base_env,
                FAKE_AWS_INST_STATE="",
                FAKE_AWS_RDS_STATE="",
            ),
        )
        self.assertEqual(r_aws_gone.returncode, 0, r_aws_gone.stderr)
        self.assertNotIn(
            "wait db-instance-deleted", log_p.read_text(encoding="utf-8")
        )

        # Azure full deploy (flexible+pairing, local+tailscale) and destroy.
        log_p.write_text("", encoding="utf-8")
        r_az_pair = _run(
            [
                str(az_sh),
                "--resource-group",
                "imp-test-rg",
                "--postgres-mode",
                "flexible",
                "--connect-mode",
                "pairing",
                "--no-retain-storage",
                "--yes",
            ],
            env=base_env,
        )
        self.assertEqual(r_az_pair.returncode, 0, r_az_pair.stderr)
        self.assertIn(
            f"https://203-0-113-9.sslip.io/?pair={pair_tok}", r_az_pair.stdout
        )
        pf_path, pf_mode = (
            cap_meta.read_text(encoding="utf-8").strip().split("|")
        )
        self.assertEqual(pf_mode, "600")
        self.assertFalse(pathlib.Path(pf_path).exists())
        az_params = json.loads(cap_params.read_text(encoding="utf-8"))[
            "parameters"
        ]
        self.assertEqual(az_params["osDiskDeleteOption"]["value"], "Delete")
        self.assertEqual(az_params["postgresMode"]["value"], "flexible")
        self.assertEqual(len(az_params["postgresAdminPassword"]["value"]), 32)
        az_log = log_p.read_text(encoding="utf-8")
        self.assertIn("az deployment group create", az_log)
        self.assertNotIn(az_params["postgresAdminPassword"]["value"], az_log)

        log_p.write_text("", encoding="utf-8")
        r_az_ts = _run(
            [
                str(az_sh),
                "--connect-mode",
                "tailscale",
                "--tailscale-key-file",
                str(ts_file),
                "--yes",
            ],
            env=base_env,
        )
        self.assertEqual(r_az_ts.returncode, 0, r_az_ts.stderr)
        self.assertIn("https://imp.tailtest.ts.net", r_az_ts.stdout)
        az_ts_log = log_p.read_text(encoding="utf-8")
        self.assertNotIn(ts_secret, az_ts_log)
        # P2.1: Tailscale readiness checks /readyz and active tailscale serve.
        self.assertIn("http://127.0.0.1:7700/readyz", az_ts_log)
        self.assertIn("tailscale serve status --json", az_ts_log)

        # P1.3 (Azure): refuse re-deploy over existing VM or generated-password
        # overwrite of an existing imp-pg-* Flexible Server.
        log_p.write_text("", encoding="utf-8")
        r_az_vm_exists = _run(
            [
                str(az_sh),
                "--resource-group",
                "imp-test-rg",
                "--postgres-mode",
                "flexible",
                "--connect-mode",
                "pairing",
                "--yes",
            ],
            env=dict(
                base_env,
                FAKE_AZ_RG_EXISTS="true",
                FAKE_AZ_EXISTING_VM="impromptu",
            ),
        )
        self.assertNotEqual(r_az_vm_exists.returncode, 0)
        self.assertIn("already exists", r_az_vm_exists.stderr)
        self.assertNotIn(
            "az deployment group create", log_p.read_text(encoding="utf-8")
        )
        log_p.write_text("", encoding="utf-8")
        r_az_pg_exists = _run(
            [
                str(az_sh),
                "--resource-group",
                "imp-test-rg",
                "--postgres-mode",
                "flexible",
                "--connect-mode",
                "pairing",
                "--yes",
            ],
            env=dict(
                base_env,
                FAKE_AZ_RG_EXISTS="true",
                FAKE_AZ_EXISTING_PG="imp-pg-abc123",
            ),
        )
        self.assertNotEqual(r_az_pg_exists.returncode, 0)
        self.assertIn("imp-pg-abc123", r_az_pg_exists.stderr)
        self.assertNotIn(
            "az deployment group create", log_p.read_text(encoding="utf-8")
        )
        r_az_pg_explicit = _run(
            [
                str(az_sh),
                "--resource-group",
                "imp-test-rg",
                "--postgres-mode",
                "flexible",
                "--connect-mode",
                "pairing",
                "--yes",
            ],
            env=dict(
                base_env,
                FAKE_AZ_RG_EXISTS="true",
                FAKE_AZ_EXISTING_PG="imp-pg-abc123",
                IMP_DB_PASSWORD="Explicit!Pass1234567890",
            ),
        )
        self.assertEqual(
            r_az_pg_explicit.returncode, 0, r_az_pg_explicit.stderr
        )

        # P2.5: Azure --destroy warning names OS disk and Flexible Server.
        r_az_del_no = subprocess.run(
            [str(az_sh), "--destroy"],
            env=base_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            start_new_session=True,
            check=False,
            timeout=30,
        )
        self.assertNotEqual(r_az_del_no.returncode, 0)
        self.assertIn("OS disk and any Flexible Server", r_az_del_no.stderr)
        log_p.write_text("", encoding="utf-8")
        r_az_del = _run(
            [
                str(az_sh),
                "--resource-group",
                "imp-test-rg",
                "--destroy",
                "--yes",
            ],
            env=base_env,
        )
        self.assertEqual(r_az_del.returncode, 0, r_az_del.stderr)
        self.assertIn(
            "az group delete --name imp-test-rg --yes",
            log_p.read_text(encoding="utf-8"),
        )

        # Standalone piped `bash -s --` mode outside a repo checkout.
        state_root = tmp / "persist-state"
        pipe_env = dict(
            base_env,
            IMP_CLOUD_RAW_BASE_URL=f"{srv.base_url}/raw",
            IMP_CLOUD_STATE_DIR=str(state_root),
        )
        pipe_env.pop("IMP_SIGNING_PUBKEY", None)
        uni_body = uni_sh.read_text(encoding="utf-8")
        r_pipe_aws = _run(
            ["bash", "-s", "--", "--provider", "aws", "--dry-run"],
            env=pipe_env,
            input_text=uni_body,
        )
        self.assertEqual(r_pipe_aws.returncode, 0, r_pipe_aws.stderr)
        self.assertIn("dry-run OK: release=v3.1.0", r_pipe_aws.stdout)
        r_pipe_gcp = _run(
            [
                "bash",
                "-s",
                "--",
                "--provider",
                "gcp",
                "--project",
                "demo-proj-1",
                "--dry-run",
            ],
            env=pipe_env,
            input_text=uni_body,
        )
        self.assertEqual(r_pipe_gcp.returncode, 0, r_pipe_gcp.stderr)
        exp_state_dir = state_root / "gcp" / "demo-proj-1-impromptu"
        self.assertIn(
            f"state={exp_state_dir}/terraform.tfstate", r_pipe_gcp.stdout
        )
        self.assertEqual(stat.S_IMODE(exp_state_dir.stat().st_mode), 0o700)

        # P1.1: piped standalone GCP deploy without --yes fails before any
        # terraform init or gcloud services enable.
        log_p.write_text("", encoding="utf-8")
        r_pipe_gcp_notty = subprocess.run(
            [
                "bash",
                "-s",
                "--",
                "--provider",
                "gcp",
                "--project",
                "demo-proj-1",
                "--connect-mode",
                "pairing",
            ],
            env=pipe_env,
            input=uni_body,
            capture_output=True,
            text=True,
            start_new_session=True,
            check=False,
            timeout=30,
        )
        self.assertNotEqual(r_pipe_gcp_notty.returncode, 0)
        self.assertIn("--yes", r_pipe_gcp_notty.stderr)
        self.assertEqual(log_p.read_text(encoding="utf-8"), "")

        # P1.4: LibreSSL without `-rawin` fails with actionable OpenSSL hint;
        # IMP_OPENSSL_BIN overrides PATH cleanly.
        real_openssl = shutil.which("openssl")
        self.assertIsNotNone(real_openssl)
        fake_libre_dir = tmp / "libre-bin"
        fake_libre_dir.mkdir()
        fake_libre = fake_libre_dir / "openssl"
        fake_libre.write_text(
            "#!/bin/sh\n"
            'if [ "${1:-}" = "version" ]; then echo "LibreSSL 3.3.6"; exit 0;'
            " fi\n"
            'echo "usage: pkeyutl [-verify]" >&2; exit 1\n',
            encoding="utf-8",
        )
        fake_libre.chmod(0o755)
        r_libre = _run(
            [str(aws_sh), "--dry-run"],
            env=dict(base_env, IMP_OPENSSL_BIN=str(fake_libre)),
        )
        self.assertNotEqual(r_libre.returncode, 0)
        self.assertIn("brew install openssl@3", r_libre.stderr)
        self.assertNotIn("invalid SPKI", r_libre.stderr)
        r_libre_path = _run(
            [str(aws_sh), "--dry-run"],
            env=dict(
                base_env,
                PATH=f"{fake_libre_dir}:{base_env['PATH']}",
                IMP_OPENSSL_BIN=str(real_openssl),
            ),
        )
        self.assertEqual(r_libre_path.returncode, 0, r_libre_path.stderr)

        # P3.2: piped launch.sh pins default RAW_BASE_URL to --release-tag.
        curl_spy_dir = tmp / "curl-spy"
        curl_spy_dir.mkdir()
        curl_spy_log = tmp / "curl-spy.log"
        curl_spy = curl_spy_dir / "curl"
        curl_spy.write_text(
            f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{curl_spy_log}"\nexit 22\n',
            encoding="utf-8",
        )
        curl_spy.chmod(0o755)
        pin_env = dict(pipe_env, PATH=f"{curl_spy_dir}:{pipe_env['PATH']}")
        pin_env.pop("IMP_CLOUD_RAW_BASE_URL", None)
        _run(
            [
                "bash",
                "-s",
                "--",
                "--provider",
                "gcp",
                "--release-tag",
                "v3.1.0",
                "--dry-run",
            ],
            env=pin_env,
            input_text=uni_body,
        )
        self.assertIn(
            "https://raw.githubusercontent.com/danielsuo/impromptu/v3.1.0/tools/deploy/cloud/lib.sh",
            curl_spy_log.read_text(encoding="utf-8"),
        )

  def test_hermetic_stage0_and_bootstrap_all_12_matrix_combos(self) -> None:
    """Execute real stage0.sh -> impromptu-bootstrap.sh across all 12 combos."""
    arch = platform.machine()
    if arch not in ("x86_64", "aarch64"):
      self.skipTest(f"unsupported test arch: {arch}")
    real_curl = shutil.which("curl")
    real_install = shutil.which("install")
    self.assertIsNotNone(real_curl, "curl required")
    self.assertIsNotNone(real_install, "install required")
    assert real_curl is not None and real_install is not None

    triple = f"{arch}-unknown-linux-gnu"
    tag = "v0.9.42"
    pkg = f"imp-{tag}-{triple}"
    archive_name = f"{pkg}.tar.gz"
    pair_tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcde"
    self.assertEqual(len(pair_tok), 43)
    ts_secret = "tskey-auth-HERMETIC-SECRET-999"
    init_db_pw = "InitBootstrapPw!12345678"
    ext_dsn = "postgres://extuser:ExtSecretPw99@pg.example.invalid:5432/imp?sslmode=verify-full"

    bundle_bytes, bundle_sha = render.build_static_bundle(CLOUD_DIR)

    # Use a short /tmp prefix so AF_UNIX tailscale-ui.sock stays < 108 bytes.
    with tempfile.TemporaryDirectory(prefix="icb-", dir="/tmp") as td:
      tmp = pathlib.Path(td)
      priv, pub = tmp / "k.pem", tmp / "p.pub"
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

      srv_root = tmp / "srv"
      dl = srv_root / "download" / tag
      dl.mkdir(parents=True)
      imp_stub = (
          "#!/bin/sh\n"
          'if [ "$1" = "--version" ]; then echo "imp 0.9.42"; exit 0; fi\n'
          'if [ "$1" = "pair" ]; then\n'
          f'  echo "https://placeholder.invalid/?pair={pair_tok}"\n'
          "  exit 0\n"
          "fi\n"
          "exit 2\n"
      ).encode("ascii")
      tbuf = io.BytesIO()
      with tarfile.open(
          fileobj=tbuf, mode="w:gz", format=tarfile.USTAR_FORMAT
      ) as tf:
        ti = tarfile.TarInfo(f"{pkg}/bin/imp")
        ti.size = len(imp_stub)
        ti.mode = 0o755
        tf.addfile(ti, io.BytesIO(imp_stub))
      tar_bytes = tbuf.getvalue()
      (dl / archive_name).write_bytes(tar_bytes)
      (dl / "cloud-init.bundle.json").write_bytes(bundle_bytes)
      sums = dl / "SHA256SUMS"
      sums.write_text(
          f"{hashlib.sha256(tar_bytes).hexdigest()}  {archive_name}\n"
          f"{bundle_sha}  cloud-init.bundle.json\n",
          encoding="ascii",
      )
      self.assertEqual(
          _run([
              "openssl",
              "pkeyutl",
              "-sign",
              "-inkey",
              str(priv),
              "-rawin",
              "-in",
              str(sums),
              "-out",
              str(dl / "SHA256SUMS.sig"),
          ]).returncode,
          0,
      )

      fbin = tmp / "bin"
      fbin.mkdir()

      def _stub(name: str, body: str) -> None:
        p = fbin / name
        p.write_text(body, encoding="utf-8")
        p.chmod(0o755)

      for noop in (
          "apt-get",
          "sysctl",
          "mkswap",
          "swapon",
          "ufw",
          "useradd",
          "chown",
          "passwd",
          "systemd-run",
          "pg_isready",
          "mount",
          "mkfs.ext4",
          "caddy",
      ):
        _stub(
            noop,
            f'#!/bin/sh\nprintf "%s %s\\n" "{noop}" "$*" >>'
            ' "$ICB_LOG"\nexit 0\n',
        )
      _stub("sleep", "#!/bin/sh\nexit 0\n")
      _stub("modprobe", "#!/bin/sh\nexit 1\n")
      _stub("mountpoint", "#!/bin/sh\nexit 1\n")
      _stub("blkid", "#!/bin/sh\nexit 1\n")
      _stub("lsblk", "#!/bin/sh\nexit 0\n")
      _stub("findmnt", "#!/bin/sh\necho /dev/sda1\n")
      _stub("getconf", "#!/bin/sh\necho 'glibc 2.39'\n")
      _stub(
          "getent",
          "#!/bin/sh\necho"
          ' "impadmin:x:1000:1000::${IMP_STAGE0_ROOT}/home/impadmin:/bin/bash"\n',
      )
      _stub(
          "id",
          "#!/bin/sh\n"
          'if [ "$1" = "-u" ] && [ "$2" = "imp" ]; then exit 1; fi\n'
          'exec /usr/bin/id "$@"\n',
      )
      # Use bash array so -o/-g stripping preserves spaces cleanly.
      _stub(
          "install",
          "#!/usr/bin/env bash\n"
          "out=()\n"
          "while [[ $# -gt 0 ]]; do\n"
          '  case "$1" in -o|-g) shift 2 ;; *) out+=("$1"); shift ;; esac\n'
          "done\n"
          f'exec "{real_install}" "${{out[@]}}"\n',
      )
      _stub(
          "dd",
          "#!/bin/sh\n"
          'printf "dd %s\\n" "$*" >> "$ICB_LOG"\n'
          'for a in "$@"; do case "$a" in of=*) : > "${a#of=}" ;; esac; done\n',
      )
      _stub(
          "gpg",
          '#!/bin/sh\nout=""\nwhile [ $# -gt 0 ]; do if [ "$1" = "-o" ]; then'
          ' out="$2"; shift 2; else shift; fi; done\ncat > "$out"\n',
      )
      _stub(
          "psql",
          "#!/bin/sh\n"
          'printf "psql %s\\n" "$*" >> "$ICB_LOG"\n'
          "cat > /dev/null\n",
      )
      _stub(
          "runuser",
          "#!/usr/bin/env bash\n"
          'printf "runuser %s\\n" "$*" >> "$ICB_LOG"\n'
          'user="$2"; shift 3\n'
          'if [[ "$1" == */initdb ]]; then\n'
          '  mkdir -p "$3" && echo 16 > "$3/PG_VERSION"; exit 0\n'
          "fi\n"
          'exec "$@"\n',
      )
      _stub(
          "systemctl",
          "#!/usr/bin/env bash\n"
          'printf "systemctl %s\\n" "$*" >> "$ICB_LOG"\n'
          'if [[ "${ICB_CREATE_TS_SOCK:-0}" == "1" && "$*" =='
          " *impromptu.service* ]]; then\n"
          '  python3 -c "import os,socket,sys; p=sys.argv[1]; os.path.exists(p)'
          ' or (s:=socket.socket(socket.AF_UNIX), s.bind(p), s.close())"'
          ' "${IMP_STAGE0_ROOT}/var/lib/impromptu/run/tailscale-ui.sock"\n'
          "fi\n"
          "exit 0\n",
      )
      _stub(
          "tailscale",
          "#!/usr/bin/env bash\n"
          'printf "tailscale %s\\n" "$*" >> "$ICB_LOG"\n'
          'if [[ "$1" == "status" ]]; then\n'
          "  echo"
          ' \'{"BackendState":"Running","Self":{"DNSName":"imp.tailtest.ts.net."}}\'\n'
          "fi\n"
          "exit 0\n",
      )
      _stub(
          "curl",
          "#!/usr/bin/env bash\n"
          "set -euo pipefail\n"
          'orig=("$@")\n'
          'out=""; data_file=""; cfg=""; method="GET"; url=""\n'
          "while [[ $# -gt 0 ]]; do\n"
          '  case "$1" in\n'
          '    -o) out="$2"; shift 2 ;;\n'
          '    --data-binary) data_file="${2#@}"; shift 2 ;;\n'
          '    -K) cfg="$2"; shift 2 ;;\n'
          '    -X) method="$2"; shift 2 ;;\n'
          "    --proto|--proto-redir|--retry|--retry-delay|--max-time|-H|--resolve)"
          " shift 2 ;;\n"
          "    -*) shift ;;\n"
          '    *) url="$1"; shift ;;\n'
          "  esac\n"
          "done\n"
          'if [[ -n "$cfg" ]]; then\n'
          "  while IFS= read -r ln; do\n"
          '    if [[ "$ln" == \'url = "\'* ]]; then url="${ln#url = \\"}";'
          ' url="${url%\\"}"; fi\n'
          '  done < "$cfg"\n'
          "fi\n"
          'if [[ "$url" == "${ICB_REL_BASE}/"* ]]; then\n'
          f'  exec "{real_curl}" "${{orig[@]}}"\n'
          "fi\n"
          'printf "curl %s %s\\n" "$method" "$url" >> "$ICB_LOG"\n'
          'emit() { if [[ -n "$out" ]]; then printf "%s" "$1" > "$out"; else'
          ' printf "%s" "$1"; fi; }\n'
          'case "$url" in\n'
          '  "https://cfn.example.invalid/signal") cp "$data_file" "$ICB_CFN"'
          " ;;\n"
          '  *"/guest-attributes/impromptu/"*) cp "$data_file"'
          ' "${ICB_GA_DIR}/${url##*/}" ;;\n'
          '  *"/latest/api/token") emit "imds-tok" ;;\n'
          '  *public-ipv4*|*external-ip*|*publicIpAddress*) emit "203.0.113.9"'
          " ;;\n"
          "  *\"/global-bundle.pem\") emit $'FAKE-AWS-RDS-CA\\n' ;;\n"
          "  *.gpg|*.key) emit $'FAKE-GPG\\n' ;;\n"
          '  "https://203.0.113.9/readyz")\n'
          '    [[ "${ICB_FAIL_IP_ACME:-0}" == "1" ]] && exit 22\n'
          "    emit '{\"ok\":true}' ;;\n"
          '  *"/readyz") emit \'{"ok":true}\' ;;\n'
          '  *) echo "unexpected curl URL: $url" >&2; exit 1 ;;\n'
          "esac\n",
      )

      def _run_case(
          idx: int,
          base_url: str,
          cert: pathlib.Path,
          provider: str,
          pg_mode: str,
          conn_mode: str,
          *,
          create_ts_sock: bool = True,
          fail_ip_acme: bool = False,
          db_url_override: str | None = None,
      ) -> tuple[subprocess.CompletedProcess[str], pathlib.Path, pathlib.Path]:
        pinfo = self.manifest["providers"][provider]
        case_dir = tmp / f"c{idx}"
        root = case_dir / "r"
        boot = root / "run" / "impromptu-bootstrap"
        etc_imp = root / "etc" / "impromptu"
        certs = root / "etc" / "ssl" / "certs"
        ga_dir = case_dir / "ga"
        for d in (
            boot,
            etc_imp,
            certs,
            ga_dir,
            root / "proc",
            root / "var" / "log",
            root / "var" / "lib" / "cloud" / "instances" / "i-1",
            root / "home" / "impadmin" / ".ssh",
        ):
          d.mkdir(parents=True, exist_ok=True)
        (root / "proc" / "swaps").write_text(
            "Filename Type Size Used Priority\n", encoding="utf-8"
        )
        (root / "etc" / "fstab").write_text("# fstab\n", encoding="utf-8")
        (root / "var" / "log" / "cloud-init.log").write_text(
            "log\n", encoding="utf-8"
        )
        (
            root
            / "var"
            / "lib"
            / "cloud"
            / "instances"
            / "i-1"
            / "user-data.txt"
        ).write_text("secret\n", encoding="utf-8")
        (root / "home" / "impadmin" / ".ssh" / "authorized_keys").write_text(
            "placeholder\n", encoding="utf-8"
        )
        (certs / "DigiCert_Global_Root_G2.pem").write_text(
            "FAKE-DIGICERT-G2\n", encoding="utf-8"
        )
        (
            certs / "Microsoft_RSA_Root_Certificate_Authority_2017.pem"
        ).write_text("FAKE-MS-RSA-2017\n", encoding="utf-8")
        (etc_imp / "release-signing-key.pub").write_text(
            pub.read_text(encoding="utf-8"), encoding="utf-8"
        )

        db_host = "db.example.invalid" if pg_mode in ("rds", "flexible") else ""
        (etc_imp / "cloud-provider.env").write_text(
            "\n".join([
                f"IMP_CLOUD_PROVIDER={provider}",
                f"IMP_CONNECT_MODE={conn_mode}",
                f"IMP_POSTGRES_MODE={pg_mode}",
                "IMP_PUBLIC_DOMAIN=",
                f"IMP_EGRESS_CAP_MB={pinfo['egress_cap_mb']}",
                (
                    f"IMP_EGRESS_CONSERVE={'true' if pinfo['egress_conserve_default'] else 'false'}"
                ),
                f"IMP_FREE_TIER_EXPIRES_MONTHS={pinfo['free_tier_expires_months']}",
                f"IMP_RELEASE_TAG={tag}",
                f"IMP_RELEASE_BASE_URL={base_url}",
                f"IMP_CLOUD_BUNDLE_SHA256={bundle_sha}",
                "IMP_TS_HOSTNAME=imp",
                "IMP_TAILSCALE_OWNER_LOGIN=",
                f"IMP_DB_HOST={db_host}",
                "IMP_DB_PORT=5432",
                "IMP_DB_NAME=impromptu",
                "IMP_DB_USER=impromptu",
                f"IMP_DISK_CLASS={pinfo['compute']['disk_class']}",
                "IMP_ADMIN_SSH_KEY_PROVIDED=false",
                "",
            ]),
            encoding="utf-8",
        )
        (boot / "ts.key").write_text(
            ts_secret if conn_mode == "tailscale" else "", encoding="utf-8"
        )
        (boot / "db.pass").write_text(
            init_db_pw if pg_mode in ("rds", "flexible") else "",
            encoding="utf-8",
        )
        (boot / "db.url").write_text(
            (db_url_override if db_url_override is not None else ext_dsn)
            if pg_mode == "external"
            else "",
            encoding="utf-8",
        )
        (boot / "cfn.url").write_text(
            "https://cfn.example.invalid/signal" if provider == "aws" else "",
            encoding="utf-8",
        )
        (boot / "domain.txt").write_text("", encoding="utf-8")
        (boot / "ts-owner.txt").write_text(
            "Alice@Example.com" if conn_mode == "tailscale" else "",
            encoding="utf-8",
        )
        stage0 = boot / "stage0.sh"
        stage0.write_text(render.STAGE0_SCRIPT, encoding="utf-8")
        stage0.chmod(0o700)

        env = {
            "PATH": f"{fbin}:{os.environ['PATH']}",
            "HOME": str(case_dir),
            "IMP_STAGE0_ROOT": str(root),
            "CURL_CA_BUNDLE": str(cert),
            "ICB_REL_BASE": base_url,
            "ICB_LOG": str(case_dir / "calls.log"),
            "ICB_CFN": str(case_dir / "cfn.json"),
            "ICB_GA_DIR": str(ga_dir),
            "ICB_CREATE_TS_SOCK": (
                "1" if (conn_mode == "tailscale" and create_ts_sock) else "0"
            ),
            "ICB_FAIL_IP_ACME": "1" if fail_ip_acme else "0",
        }
        res = _run([str(stage0)], env=env)
        return res, root, case_dir

      with _LocalHttpsServer(srv_root, tmp) as srv:
        idx = 0
        for provider, pinfo in self.manifest["providers"].items():
          for pg in pinfo["postgres_modes"]:
            pg_mode = pg["id"]
            for conn_mode in ("tailscale", "pairing"):
              idx += 1
              fail_ip = provider == "gcp" and conn_mode == "pairing"
              label = f"{provider}/{pg_mode}/{conn_mode}"
              res, root, case_dir = _run_case(
                  idx,
                  srv.base_url,
                  srv.cert,
                  provider,
                  pg_mode,
                  conn_mode,
                  fail_ip_acme=fail_ip,
              )
              self.assertEqual(
                  res.returncode, 0, f"{label}: {res.stdout}\n{res.stderr}"
              )
              self.assertIn(
                  f"Bootstrap complete ({provider}, {conn_mode}, {pg_mode}).",
                  res.stdout,
              )
              # Secrets & bootstrap dir shredded; logs & swap locked down.
              self.assertFalse(
                  (root / "run" / "impromptu-bootstrap").exists(), label
              )
              self.assertFalse(
                  (
                      root
                      / "var"
                      / "lib"
                      / "cloud"
                      / "instances"
                      / "i-1"
                      / "user-data.txt"
                  ).exists(),
                  label,
              )
              self.assertEqual(
                  stat.S_IMODE(
                      (root / "var" / "log" / "cloud-init.log").stat().st_mode
                  ),
                  0o600,
              )
              swap = root / "var" / "swap" / "impromptu.swap"
              self.assertEqual(stat.S_IMODE(swap.stat().st_mode), 0o600)
              self.assertIn(
                  f"{swap} none swap sw,pri=10 0 0",
                  (root / "etc" / "fstab").read_text(encoding="utf-8"),
              )

              # Systemd units & verified imp slot installed.
              for unit in (
                  "impromptu.service",
                  "impromptu-backup.service",
                  "impromptu-backup.timer",
                  "impromptu-health.service",
                  "impromptu-health.timer",
                  "impromptu-imds-guard.service",
              ):
                self.assertTrue(
                    (root / "etc" / "systemd" / "system" / unit).is_file(),
                    f"{label}:{unit}",
                )
              state = root / "var" / "lib" / "impromptu"
              self.assertTrue(
                  (state / "slots" / "current" / "bin" / "imp").is_file(), label
              )
              self.assertTrue(
                  (state / "slots" / "lkg" / "bin" / "imp").is_file(), label
              )

              calls = (case_dir / "calls.log").read_text(encoding="utf-8")
              self.assertNotIn(ts_secret, calls, label)
              self.assertNotIn(init_db_pw, calls, label)
              self.assertNotIn("ExtSecretPw99", calls, label)
              self.assertNotIn("ufw allow 22", calls, label)

              if provider == "azure":
                self.assertFalse(
                    (
                        root / "home" / "impadmin" / ".ssh" / "authorized_keys"
                    ).exists(),
                    label,
                )
                self.assertIn(
                    "systemctl mask ssh.socket ssh.service", calls, label
                )

              # PostgreSQL 16 mode assertions.
              pg_env = state / "config" / "postgres.env"
              self.assertEqual(
                  stat.S_IMODE(pg_env.stat().st_mode), 0o600, label
              )
              pg_env_txt = pg_env.read_text(encoding="utf-8").strip()
              dropin = (
                  root
                  / "etc"
                  / "systemd"
                  / "system"
                  / "impromptu.service.d"
                  / "10-local-postgres.conf"
              )
              if pg_mode == "local":
                self.assertTrue(dropin.is_file(), label)
                pg_conf = (
                    root
                    / "etc"
                    / "postgresql"
                    / "16"
                    / "main"
                    / "conf.d"
                    / "99-impromptu-1gib.conf"
                ).read_text(encoding="utf-8")
                self.assertIn("shared_buffers = 128MB", pg_conf)
                self.assertIn("max_connections = 20", pg_conf)
                if pinfo["compute"]["disk_class"] == "ssd":
                  self.assertIn("random_page_cost = 1.1", pg_conf)
                  self.assertIn("effective_io_concurrency = 200", pg_conf)
                else:
                  self.assertIn("random_page_cost = 2.0", pg_conf)
                  self.assertIn("effective_io_concurrency = 2", pg_conf)
                pg_hba = (
                    root / "etc" / "postgresql" / "16" / "main" / "pg_hba.conf"
                )
                self.assertEqual(stat.S_IMODE(pg_hba.stat().st_mode), 0o640)
                self.assertIn(
                    "scram-sha-256", pg_hba.read_text(encoding="utf-8")
                )
                self.assertTrue(
                    pg_env_txt.endswith(
                        "@127.0.0.1:5432/impromptu?sslmode=disable"
                    )
                )
              elif pg_mode == "rds":
                self.assertFalse(dropin.exists(), label)
                self.assertEqual(
                    (
                        root / "etc" / "impromptu" / "aws-rds-global-bundle.pem"
                    ).read_text(encoding="utf-8"),
                    "FAKE-AWS-RDS-CA\n",
                )
                self.assertNotIn(init_db_pw, pg_env_txt)
                self.assertIn(
                    "sslmode=verify-full&sslrootcert=/etc/impromptu/aws-rds-global-bundle.pem",
                    pg_env_txt,
                )
              elif pg_mode == "flexible":
                self.assertFalse(dropin.exists(), label)
                ca_txt = (
                    root / "etc" / "impromptu" / "azure-pg-ca-bundle.pem"
                ).read_text(encoding="utf-8")
                self.assertIn("FAKE-DIGICERT-G2", ca_txt)
                self.assertIn("FAKE-MS-RSA-2017", ca_txt)
                self.assertNotIn(init_db_pw, pg_env_txt)
                self.assertIn(
                    "sslmode=verify-full&sslrootcert=/etc/impromptu/azure-pg-ca-bundle.pem",
                    pg_env_txt,
                )
              else:
                self.assertFalse(dropin.exists(), label)
                self.assertEqual(pg_env_txt, f"IMP_POSTGRES_URL={ext_dsn}")

              # config.toml & ingress assertions.
              cfg_p = state / "config" / "config.toml"
              self.assertEqual(stat.S_IMODE(cfg_p.stat().st_mode), 0o600, label)
              cfg = tomllib.loads(cfg_p.read_text(encoding="utf-8"))
              self.assertEqual(cfg["store"]["backend"], "postgres")
              if conn_mode == "tailscale":
                self.assertNotIn("ufw allow 80/tcp", calls, label)
                self.assertNotIn("ufw allow 443/tcp", calls, label)
                self.assertIn("tailscale up --auth-key=file:", calls, label)
                self.assertIn("tailscale funnel --https=443 off", calls, label)
                self.assertIn(
                    f"unix:{state}/run/tailscale-ui.sock", calls, label
                )
                self.assertEqual(
                    cfg["ui"]["public_url"], "https://imp.tailtest.ts.net"
                )
                self.assertEqual(
                    cfg["store"]["http"]["auth"]["tailscale"]["owner_login"],
                    "alice@example.com",
                )
                if provider == "aws":
                  sig = json.loads(
                      (case_dir / "cfn.json").read_text(encoding="utf-8")
                  )
                  self.assertEqual(sig["Status"], "SUCCESS")
                  self.assertEqual(sig["Data"], "https://imp.tailtest.ts.net")
                elif provider == "gcp":
                  self.assertEqual(
                      (case_dir / "ga" / "workbench_url")
                      .read_text(encoding="utf-8")
                      .strip(),
                      "https://imp.tailtest.ts.net",
                  )
              else:
                want_host = "203-0-113-9.sslip.io" if fail_ip else "203.0.113.9"
                want_url = f"https://{want_host}/?pair={pair_tok}"
                self.assertIn("ufw allow 80/tcp", calls, label)
                self.assertIn("ufw allow 443/tcp", calls, label)
                self.assertIn("caddy validate --config", calls, label)
                self.assertIn("--adapter caddyfile", calls, label)
                caddy_txt = (root / "etc" / "caddy" / "Caddyfile").read_text(
                    encoding="utf-8"
                )
                self.assertIn(f"https://{want_host} {{", caddy_txt)
                self.assertNotIn("{{IMP_CADDY_", caddy_txt)
                self.assertEqual(
                    cfg["ui"]["public_url"], f"https://{want_host}"
                )
                self.assertIn(
                    "pair --cloud-bootstrap --ttl 900 --config", calls, label
                )
                if provider == "aws":
                  sig = json.loads(
                      (case_dir / "cfn.json").read_text(encoding="utf-8")
                  )
                  self.assertEqual(sig["Status"], "SUCCESS")
                  self.assertEqual(sig["Data"], want_url)
                elif provider == "gcp":
                  self.assertEqual(
                      (case_dir / "ga" / "pairing_url")
                      .read_text(encoding="utf-8")
                      .strip(),
                      want_url,
                  )
                else:
                  pf = root / "run" / "impromptu-pairing" / "pairing_url"
                  self.assertEqual(stat.S_IMODE(pf.stat().st_mode), 0o600)
                  self.assertEqual(
                      pf.read_text(encoding="utf-8").strip(), want_url
                  )
        self.assertEqual(idx, 12)

        # Negative 1: missing tailscale-ui.sock signals CFN FAILURE.
        res_ns, root_ns, cd_ns = _run_case(
            90,
            srv.base_url,
            srv.cert,
            "aws",
            "local",
            "tailscale",
            create_ts_sock=False,
        )
        self.assertNotEqual(res_ns.returncode, 0)
        self.assertIn("Tailscale Serve Unix socket missing", res_ns.stderr)
        self.assertEqual(
            json.loads((cd_ns / "cfn.json").read_text(encoding="utf-8"))[
                "Status"
            ],
            "FAILURE",
        )
        self.assertFalse((root_ns / "run" / "impromptu-bootstrap").exists())

        # Negative 2: external DATABASE_URL with sslmode=disable/quote fails.
        for n_idx, bad_dsn in (
            (91, "postgres://u:pw@pg.example.invalid/imp?sslmode=disable"),
            (92, 'postgres://u:p"w@pg.example.invalid/imp?sslmode=verify-full'),
        ):
          res_bd, root_bd, _ = _run_case(
              n_idx,
              srv.base_url,
              srv.cert,
              "gcp",
              "external",
              "pairing",
              db_url_override=bad_dsn,
          )
          self.assertNotEqual(res_bd.returncode, 0, bad_dsn)
          self.assertFalse(
              (
                  root_bd
                  / "var"
                  / "lib"
                  / "impromptu"
                  / "config"
                  / "postgres.env"
              ).exists()
          )


if __name__ == "__main__":
  unittest.main()
