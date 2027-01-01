#!/usr/bin/env python3
"""Unit and workflow-contract tests for tools/verify/visual_checks.sh."""

from __future__ import annotations

import datetime
import importlib.util
import json
import os
import pathlib
import re
import runpy
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import Any
import unittest

import yaml

# Allow hermetic embedded-Python test binaries (where sys.executable is None)
# to re-invoke themselves as a `python3 <script.py> ...` shim.
if (
    len(sys.argv) >= 2
    and sys.argv[1].endswith(".py")
    and os.path.isfile(sys.argv[1])
):
  _SHIM_TARGET = sys.argv[1]
  sys.argv = sys.argv[1:]
  runpy.run_path(_SHIM_TARGET, run_name="__main__")
  sys.exit(0)

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
REPO_ROOT = SCRIPT_DIR.parent.parent
RUNNER_SH = SCRIPT_DIR / "visual_checks.sh"
RUNNER_PY = SCRIPT_DIR / "_visual_checks.py"
SHA_PIN_RE = re.compile(r"^[^@\s]+@[0-9a-f]{40}$")
TINY_PNG = (
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01"
    b"\x08\x06\x00\x00\x00\x1f\x15c4\x00\x00\x00\x00IEND\xaeB`\x82"
)


def _load_module() -> Any:
  spec = importlib.util.spec_from_file_location(
      "_imp_visual_checks", str(RUNNER_PY)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {RUNNER_PY}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[spec.name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


VC = _load_module()


def _write(
    path: pathlib.Path, content: str, executable: bool = False
) -> pathlib.Path:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(content, encoding="utf-8")
  if executable:
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
  return path


def _tmp_base() -> str:
  base = (
      os.environ.get("TEST_TMPDIR")
      or os.environ.get("SWARM_TMP_ROOT")
      or os.environ.get("TMPDIR")
      or tempfile.gettempdir()
  )
  os.makedirs(base, exist_ok=True)
  return base


def _make_python_shim(bin_dir: pathlib.Path) -> pathlib.Path:
  """Create a python3 wrapper usable even when sys.executable is None."""
  argv0 = os.path.abspath(sys.argv[0])
  if os.access(argv0, os.X_OK) and not argv0.endswith(".py"):
    py_exec = shlex.quote(argv0)
  else:
    py_bin = sys.executable or shutil.which("python3") or "python3"
    py_exec = f"{shlex.quote(py_bin)} {shlex.quote(os.path.abspath(__file__))}"
  return _write(
      bin_dir / "python3",
      f'#!/usr/bin/env bash\nexec {py_exec} "$@"\n',
      executable=True,
  )


def _make_fake_node(
    bin_dir: pathlib.Path, py_shim: pathlib.Path
) -> pathlib.Path:
  """Create a fake Node executable driven by markers inside each suite file."""
  script = f"""
import json, os, pathlib, sys, time

suite = pathlib.Path(sys.argv[-1])
text = suite.read_text(encoding="utf-8")
png = {TINY_PNG!r}

if "MODE:RECORD_ENV" in text:
  out = os.environ.get("IMP_SHOTS_DIR", "")
  if out:
    p = pathlib.Path(out)
    p.mkdir(parents=True, exist_ok=True)
    (p / "env.json").write_text(json.dumps({{
        "IMP_REQUIRE_CDP": os.environ.get("IMP_REQUIRE_CDP"),
        "IMP_SHOTS_DIR": os.environ.get("IMP_SHOTS_DIR"),
        "IMP_RAIL_SHOTS_DIR": os.environ.get("IMP_RAIL_SHOTS_DIR"),
        "IMP_CHROME_BIN": os.environ.get("IMP_CHROME_BIN"),
        "CHROME_BIN": os.environ.get("CHROME_BIN"),
        "ARGV": sys.argv[1:-1],
    }}))
    (p / "baseline.png").write_bytes(png)
  print("ℹ tests 2\\nℹ pass 2\\nℹ fail 0\\nℹ skipped 0")
  sys.exit(0)

if "MODE:PARTIAL_SKIP" in text:
  print("ℹ tests 7\\nℹ pass 5\\nℹ fail 0\\nℹ skipped 2")
  sys.exit(0)

if "MODE:SILENT_SKIP" in text:
  print("ℹ tests 1\\nℹ pass 0\\nℹ fail 0\\nℹ skipped 1")
  sys.exit(0)

if "MODE:HANG" in text:
  time.sleep(30)
  sys.exit(0)

if "MODE:CRAWLER_FAIL" in text:
  out = pathlib.Path(os.environ["IMP_VISUAL_OUT_DIR"])
  out.mkdir(parents=True, exist_ok=True)
  (out / "1440x900__dark__chat.png").write_bytes(png)
  (out / "FAIL__844x390__dark__cos__default.png").write_bytes(png)
  (out / "surface-crawler-report.json").write_text(json.dumps({{
      "schema_version": 1,
      "viewports": [{{"name": "1440x900"}}, {{"name": "390x844"}}, {{"name": "844x390"}}],
      "schemes": ["dark", "light"],
      "views_total": 13,
      "views_walked": 13,
      "cells_checked": 141,
      "scrollers_checked": 28,
      "console_errors": ["console error: boom"],
      "page_errors": [],
      "http_errors": [],
      "failures": [
          "[844x390/dark/cos#default] occlusion: button occluded by omnibox (bottom=376, omniTop=334)"
      ],
      "cells": [
          {{
              "view": "chat",
              "subtab": "default",
              "viewport": "1440x900",
              "theme": "dark",
              "passed": True,
              "geometry": {{"docOverflowPx": 0}},
              "failures": [],
              "screenshot": "1440x900__dark__chat.png",
          }},
          {{
              "view": "cos",
              "subtab": "default",
              "viewport": "844x390",
              "theme": "dark",
              "passed": False,
              "geometry": {{"docOverflowPx": 0, "occlusions": ["bottom=376, omniTop=334"]}},
              "console_errors": ["console error: boom"],
              "page_errors": [],
              "http_errors": [],
              "failures": ["[844x390/dark/cos#default] occlusion: button occluded by omnibox (bottom=376, omniTop=334)"],
              "screenshot": "FAIL__844x390__dark__cos__default.png",
          }},
      ],
  }}))
  print("ℹ tests 1\\nℹ pass 0\\nℹ fail 1\\nℹ skipped 0")
  print("\\x1b[31m✖ failing tests:\\x1b[0m")
  print("test at clients/web/tests/surface_crawler_cdp.test.ts:1:1")
  print("✖ walks every registered view")
  print("  AssertionError [ERR_ASSERTION]: 1 !== 0")
  print("  [844x390/dark/cos#default] occlusion: button occluded by omnibox (bottom=376, omniTop=334)")
  sys.exit(1)

if "MODE:CANCELLED_PARENT_FAIL" in text:
  print("ℹ tests 2\\nℹ pass 0\\nℹ fail 0\\nℹ cancelled 2")
  print("✖ failing tests:")
  print("test at a.ts:10:1")
  print("✖ child one")
  print("  'test did not finish before its parent and was cancelled'")
  print("test at a.ts:1:1")
  print("✖ parent suite")
  print("  Error: TypeError: Failed to fetch /ui/components/omnibox.ts")
  sys.exit(1)

if "MODE:BIG_PASS" in text:
  out = pathlib.Path(os.environ["IMP_SHOTS_DIR"])
  out.mkdir(parents=True, exist_ok=True)
  (out / "big.png").write_bytes(png + b"0" * 4096)
  print("ℹ tests 1\\nℹ pass 1\\nℹ fail 0\\nℹ skipped 0")
  sys.exit(0)

if "MODE:BIG_FAIL" in text:
  out = pathlib.Path(os.environ["IMP_SHOTS_DIR"])
  out.mkdir(parents=True, exist_ok=True)
  (out / "FAIL__shot.png").write_bytes(png + b"1" * 1024)
  print("ℹ tests 1\\nℹ pass 0\\nℹ fail 1\\nℹ skipped 0")
  print("✖ failing tests:")
  print("✖ layout check")
  print("  AssertionError [ERR_ASSERTION]: doc horizontal overflow: 12px")
  sys.exit(1)

print("ℹ tests 1\\nℹ pass 1\\nℹ fail 0\\nℹ skipped 0")
sys.exit(0)
"""
  py_file = _write(bin_dir / "fake_node.py", script)
  return _write(
      bin_dir / "fake-node",
      f"#!/usr/bin/env bash\nexec {shlex.quote(str(py_shim))} "
      f'{shlex.quote(str(py_file))} "$@"\n',
      executable=True,
  )


def _run_cli(
    args: list[str],
    py_shim: pathlib.Path,
    extra_env: dict[str, str] | None = None,
) -> subprocess.CompletedProcess[str]:
  env = {
      "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
      "PYTHON3_BIN": str(py_shim),
      "PYTHONDONTWRITEBYTECODE": "1",
      "GITHUB_SHA": "deadbeef1234567890",
  }
  for key in (
      "LD_LIBRARY_PATH",
      "PYTHON_RUNFILES",
      "TEST_SRCDIR",
      "TEST_TMPDIR",
      "TEST_WORKSPACE",
  ):
    val = os.environ.get(key)
    if val:
      env[key] = val
  if extra_env:
    env.update(extra_env)
  return subprocess.run(
      ["bash", str(RUNNER_SH), *args],
      env=env,
      capture_output=True,
      text=True,
      timeout=30,
      check=False,
  )


class VisualChecksRunnerTest(unittest.TestCase):

  def setUp(self) -> None:
    super().setUp()
    self.tmp = pathlib.Path(
        tempfile.mkdtemp(prefix="imp_vis_test_", dir=_tmp_base())
    )
    self.addCleanup(shutil.rmtree, self.tmp, True)
    self.root = self.tmp / "repo"
    self.root.mkdir()
    self.out = self.tmp / "out"
    self.bin_dir = self.tmp / "bin"
    self.py_shim = _make_python_shim(self.bin_dir)
    self.fake_node = _make_fake_node(self.bin_dir, self.py_shim)
    self.fake_chrome = _write(
        self.bin_dir / "fake-chrome", "#!/bin/sh\nexit 0\n", executable=True
    )

  def _run_cli(self, args: list[str]) -> subprocess.CompletedProcess[str]:
    return _run_cli(args, self.py_shim)

  def test_discovery_classifies_tiers_and_skips_generated_dirs(self) -> None:
    _write(
        self.root / "agent/ui/tests/agents_cdp.test.ts",
        "const d = process.env['IMP_AGENTS_CAPTURE_DIR'];\n",
    )
    _write(
        self.root / "clients/web/tests/surface_crawler_cdp.test.ts",
        "const d = process.env['IMP_VISUAL_OUT_DIR'];\n",
    )
    _write(
        self.root / "clients/web/theme/tests/theme_chrome.test.ts", "// ok\n"
    )
    _write(
        self.root / "packages/workbench/ui/tests/nav_rail_cdp.test.ts",
        "const b = process.env['IMP_BIN'];\n"
        "const s = process.env['IMP_RAIL_SHOTS_DIR'];\n",
    )
    _write(
        self.root / "packages/views/ui/tests/views_cdp.test.ts",
        "const b = process.env['IMP_VIEWS_BIN'];\n",
    )
    _write(self.root / "clients/web/tests/unit_only.test.ts", "// ignored\n")
    _write(self.root / "clients/web/dist/stale_cdp.test.ts", "// ignored\n")
    _write(
        self.root / "packages/x/node_modules/bad_cdp.test.ts", "// ignored\n"
    )
    _write(self.root / "state/target/bad_cdp.test.ts", "// ignored\n")

    fe = [s.rel_path for s in VC.discover_suites(self.root, "frontend")]
    self.assertEqual(
        fe,
        [
            "clients/web/tests/surface_crawler_cdp.test.ts",
            "agent/ui/tests/agents_cdp.test.ts",
            "clients/web/theme/tests/theme_chrome.test.ts",
        ],
    )
    srv = [s.rel_path for s in VC.discover_suites(self.root, "server")]
    self.assertEqual(
        srv,
        [
            "packages/views/ui/tests/views_cdp.test.ts",
            "packages/workbench/ui/tests/nav_rail_cdp.test.ts",
        ],
    )

  def test_all_pass_injects_only_referenced_shot_env_and_allows_partial_skip(
      self,
  ) -> None:
    _write(
        self.root / "clients/web/tests/a_cdp.test.ts",
        "// MODE:RECORD_ENV\nconst d = process.env['IMP_SHOTS_DIR'];\n",
    )
    _write(
        self.root / "clients/mobile/tests/zone_a_viewport_cdp.test.ts",
        "// MODE:PARTIAL_SKIP\n",
    )
    summary_file = self.tmp / "step_summary.md"
    proc = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--summary-file",
        str(summary_file),
    ])
    self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
    report = json.loads((self.out / "visual-report.json").read_text())
    self.assertTrue(report["passed"])
    self.assertEqual(report["status"], "passed")
    self.assertEqual(report["summary"]["total"], 2)
    self.assertEqual(report["summary"]["passed"], 2)
    self.assertEqual(report["summary"]["screenshots"], 1)
    self.assertIn("(PASS)", summary_file.read_text())

    env_json = json.loads(
        (
            self.out / "screenshots/clients__web__tests__a_cdp/env.json"
        ).read_text()
    )
    self.assertEqual(env_json["IMP_REQUIRE_CDP"], "1")
    self.assertIsNotNone(env_json["IMP_SHOTS_DIR"])
    self.assertIsNone(env_json["IMP_RAIL_SHOTS_DIR"])
    self.assertEqual(
        env_json["ARGV"],
        [
            "--experimental-strip-types",
            "--no-warnings",
            "--test-reporter=spec",
        ],
    )

  def test_failure_does_not_abort_and_merges_crawler_and_parent_errors(
      self,
  ) -> None:
    _write(
        self.root / "clients/web/tests/surface_crawler_cdp.test.ts",
        "// MODE:CRAWLER_FAIL\nconst d = process.env['IMP_VISUAL_OUT_DIR'];\n",
    )
    _write(
        self.root / "clients/web/tests/m4b_chat_cdp.test.ts",
        "// MODE:CANCELLED_PARENT_FAIL\n",
    )
    _write(self.root / "clients/web/tests/z_ok_cdp.test.ts", "// ok\n")
    proc = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--jobs",
        "1",
    ])
    self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
    report = json.loads((self.out / "visual-report.json").read_text())
    self.assertFalse(report["passed"])
    self.assertEqual(report["summary"]["total"], 3)
    self.assertEqual(report["summary"]["passed"], 1)
    self.assertEqual(report["summary"]["failed"], 2)

    by_name = {s["name"]: s for s in report["suites"]}
    crawler = by_name["surface_crawler_cdp"]
    self.assertEqual(crawler["status"], "failed")
    self.assertTrue(
        crawler["screenshots"][0].endswith(
            "FAIL__844x390__dark__cos__default.png"
        )
    )
    self.assertEqual(len(crawler["cells"]), 1)
    self.assertEqual(crawler["cells"][0]["view"], "cos")
    self.assertEqual(crawler["cells"][0]["viewport"], "844x390")
    self.assertEqual(crawler["cells"][0]["theme"], "dark")
    self.assertIn("console error: boom", crawler["console_errors"])
    self.assertIn(
        "IMP_CRAWLER_VIEWPORTS=1440x900,390x844,844x390",
        crawler["repro_command"],
    )
    self.assertNotIn("\x1b[", json.dumps(crawler))
    self.assertEqual(crawler["crawler_summary"]["cells_checked"], 141)

    m4b = by_name["m4b_chat_cdp"]
    self.assertEqual(m4b["failures"], ["parent suite"])
    self.assertTrue(
        any(
            "Failed to fetch /ui/components/omnibox.ts" in e
            for e in m4b["errors"]
        )
    )
    self.assertTrue(by_name["z_ok_cdp"]["passed"])

  def test_timeout_and_silent_skip_fail_closed_without_aborting(self) -> None:
    _write(self.root / "clients/web/tests/a_hang_cdp.test.ts", "// MODE:HANG\n")
    _write(
        self.root / "clients/web/tests/b_skip_cdp.test.ts",
        "// MODE:SILENT_SKIP\n",
    )
    _write(self.root / "clients/web/tests/c_ok_cdp.test.ts", "// ok\n")
    proc = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--timeout-secs",
        "1",
        "--jobs",
        "2",
    ])
    self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
    report = json.loads((self.out / "visual-report.json").read_text())
    self.assertEqual(report["summary"]["passed"], 1)
    self.assertEqual(report["summary"]["failed"], 2)
    self.assertEqual(report["summary"]["timed_out"], 1)
    by_name = {s["name"]: s for s in report["suites"]}
    self.assertTrue(by_name["a_hang_cdp"]["timed_out"])
    self.assertEqual(by_name["a_hang_cdp"]["exit_code"], 124)
    self.assertFalse(by_name["b_skip_cdp"]["passed"])
    self.assertIn("0 passing tests", by_name["b_skip_cdp"]["errors"][0])

  def test_serial_suites_run_uncontended_after_parallel_pool(self) -> None:
    _write(self.root / "clients/web/tests/a_par_cdp.test.ts", "// ok\n")
    _write(self.root / "clients/web/tests/b_par_cdp.test.ts", "// ok\n")
    _write(
        self.root / "clients/web/tests/m3c_tabs_table_cdp.test.ts", "// ok\n"
    )
    _write(self.root / "clients/web/tests/m3d_plot_cdp.test.ts", "// ok\n")
    _write(self.root / "clients/web/tests/pillar3_fsl_cdp.test.ts", "// ok\n")
    _write(
        self.root / "packages/workbench/ui/tests/settings_lazy_cdp.test.ts",
        "// ok\n",
    )
    _write(
        self.root
        / "packages/workbench/ui/tests/workbench_attachments_cdp.test.ts",
        "// ok\n",
    )
    active_dir = self.tmp / "active"
    active_dir.mkdir()
    trace_file = self.tmp / "trace.log"
    probe_node = _write(
        self.tmp / "probe_node.sh",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'suite="${!#}"\n'
        'name="$(basename "$suite")"\n'
        f'active_dir={shlex.quote(str(active_dir))}\n'
        f'trace_file={shlex.quote(str(trace_file))}\n'
        'marker="$active_dir/$name.$$"\n'
        'touch "$marker"\n'
        'peers="$(ls -1 "$active_dir" | wc -l | tr -d " ")"\n'
        'printf "START %s %s\\n" "$name" "$peers" >> "$trace_file"\n'
        "sleep 0.08\n"
        'peers_end="$(ls -1 "$active_dir" | wc -l | tr -d " ")"\n'
        'rm -f "$marker"\n'
        'printf "END %s %s\\n" "$name" "$peers_end" >> "$trace_file"\n'
        'printf "ℹ tests 1\\nℹ pass 1\\nℹ fail 0\\n"\n',
        executable=True,
    )
    proc = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(probe_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--jobs",
        "3",
    ])
    self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
    events = [
        line.split()
        for line in trace_file.read_text(encoding="utf-8").splitlines()
        if line.strip()
    ]
    serial_names = {
        "m3c_tabs_table_cdp.test.ts",
        "m3d_plot_cdp.test.ts",
        "pillar3_fsl_cdp.test.ts",
        "settings_lazy_cdp.test.ts",
        "workbench_attachments_cdp.test.ts",
    }
    par_names = {"a_par_cdp.test.ts", "b_par_cdp.test.ts"}
    last_par_end = max(
        i for i, (kind, name, _) in enumerate(events)
        if kind == "END" and name in par_names
    )
    first_serial_start = min(
        i for i, (kind, name, _) in enumerate(events)
        if kind == "START" and name in serial_names
    )
    self.assertLess(last_par_end, first_serial_start, events)
    for kind, name, peers in events:
      if name in serial_names:
        self.assertEqual(peers, "1", f"{kind} {name} overlapped: {events}")

    # Also verify running only a serial suite with --jobs 3 succeeds cleanly.
    proc_only = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.tmp / "out-serial-only"),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--suite",
        "clients/web/tests/m3d_plot_cdp.test.ts",
        "--jobs",
        "3",
    ])
    self.assertEqual(
        proc_only.returncode, 0, proc_only.stdout + proc_only.stderr
    )
    self.assertEqual(
        VC.SERIAL_SUITES,
        frozenset({
            "clients/web/tests/m3c_tabs_table_cdp.test.ts",
            "clients/web/tests/m3d_plot_cdp.test.ts",
            "clients/web/tests/pillar3_fsl_cdp.test.ts",
            "clients/web/theme/tests/theme_chrome.test.ts",
            "packages/swarm/ui/tests/swarm_ui_cdp.test.ts",
            "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
            "packages/workbench/ui/tests/settings_instant_load_cdp.test.ts",
            "packages/workbench/ui/tests/settings_instant_theme_cdp.test.ts",
            "packages/workbench/ui/tests/settings_lazy_cdp.test.ts",
            "packages/workbench/ui/tests/workbench_attachments_cdp.test.ts",
            "packages/workbench/ui/tests/workbench_cdp.test.ts",
        }),
    )

  def test_preflight_missing_chrome_and_missing_imp_bin_write_report(
      self,
  ) -> None:
    _write(
        self.root / "packages/workbench/ui/tests/nav_rail_cdp.test.ts",
        "const b = process.env['IMP_BIN'];\n",
    )
    proc_chrome = self._run_cli([
        "--root",
        str(self.root),
        "--tier",
        "server",
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.tmp / "missing-chrome"),
    ])
    self.assertEqual(proc_chrome.returncode, 2)
    r1 = json.loads((self.out / "visual-report.json").read_text())
    self.assertIn("Chrome", r1["preflight_error"])

    proc_imp = self._run_cli([
        "--root",
        str(self.root),
        "--tier",
        "server",
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
    ])
    self.assertEqual(proc_imp.returncode, 2)
    r2 = json.loads((self.out / "visual-report.json").read_text())
    self.assertIn("imp binary", r2["preflight_error"])

  def test_artifact_budget_prunes_passing_pngs_before_fail_pngs(self) -> None:
    _write(
        self.root / "packages/a/ui/tests/pass_cdp.test.ts",
        "// MODE:BIG_PASS\nconst d = process.env['IMP_SHOTS_DIR'];\n",
    )
    _write(
        self.root / "packages/b/ui/tests/fail_cdp.test.ts",
        "// MODE:BIG_FAIL\nconst d = process.env['IMP_SHOTS_DIR'];\n",
    )
    proc = self._run_cli([
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--node-bin",
        str(self.fake_node),
        "--chrome-bin",
        str(self.fake_chrome),
        "--max-artifact-bytes",
        "2000",
    ])
    self.assertEqual(proc.returncode, 1)
    report = json.loads((self.out / "visual-report.json").read_text())
    self.assertEqual(report["summary"]["pruned_screenshots"], 1)
    self.assertEqual(report["summary"]["screenshots"], 1)
    by_name = {s["name"]: s for s in report["suites"]}
    self.assertEqual(by_name["pass_cdp"]["screenshots"], [])
    self.assertEqual(len(by_name["fail_cdp"]["screenshots"]), 1)
    self.assertTrue(
        (self.out / by_name["fail_cdp"]["screenshots"][0]).is_file()
    )

  def test_ios_report_pass_fail_skip_and_zero_pass_guard(self) -> None:
    shot_dir = self.out / "screenshots"
    shot_dir.mkdir(parents=True)
    (shot_dir / "ios-sim-zone-a-dark.png").write_bytes(TINY_PNG)
    xc_path = self.out / "xcresult-summary.json"
    log_path = self.out / "xcodebuild.log"

    # 1. Passing run.
    xc_path.write_text(
        json.dumps({
            "result": "Passed",
            "totalTestCount": 4,
            "passedTests": 4,
            "failedTests": 0,
            "skippedTests": 0,
            "testFailures": [],
        })
    )
    p_ok = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--simulator-name",
        "iPhone 16 Pro",
        "--simulator-version",
        "27.3.0",
        "--simulator-udid",
        "UDID-1",
        "--target-present",
        "true",
        "--exit-code",
        "0",
        "--duration-ms",
        "12345",
        "--xcresult-summary",
        str(xc_path),
    ])
    self.assertEqual(p_ok.returncode, 0, p_ok.stdout + p_ok.stderr)
    r_ok = json.loads((self.out / "visual-report.json").read_text())
    self.assertTrue(r_ok["passed"])
    self.assertEqual(r_ok["suites"][0]["counts"]["pass"], 4)
    self.assertEqual(
        r_ok["suites"][0]["screenshots"],
        ["screenshots/ios-sim-zone-a-dark.png"],
    )

    # 2. Failing run with geometry assertion.
    xc_path.write_text(
        json.dumps({
            "result": "Failed",
            "totalTestCount": 4,
            "passedTests": 3,
            "failedTests": 1,
            "skippedTests": 0,
            "testFailures": [{
                "testIdentifierString": (
                    "ImpromptuTests/WebViewKeyboardGeometryTests/testCanonical"
                ),
                "failureText": "XCTAssertEqual failed: topbar height 62 != 106",
            }],
        })
    )
    log_path.write_text(
        "error: XCTAssertEqual failed: bottombar bottom=520 > 478\n"
    )
    p_fail = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--simulator-name",
        "iPhone 16 Pro",
        "--target-present",
        "true",
        "--exit-code",
        "65",
        "--xcresult-summary",
        str(xc_path),
        "--log-file",
        str(log_path),
    ])
    self.assertEqual(p_fail.returncode, 1)
    r_fail = json.loads((self.out / "visual-report.json").read_text())
    self.assertFalse(r_fail["passed"])
    self.assertTrue(r_fail["suites"][0]["geometry"])
    self.assertIn(
        "-only-testing:ImpromptuTests", r_fail["suites"][0]["repro_command"]
    )

    # 3. Target absent -> skipped (exit 0) when build succeeded.
    p_skip = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--target-present",
        "false",
        "--exit-code",
        "0",
    ])
    self.assertEqual(p_skip.returncode, 0)
    r_skip = json.loads((self.out / "visual-report.json").read_text())
    self.assertEqual(r_skip["suites"][0]["status"], "skipped")

    # 4. Target present + exit 0 + 0 passing tests -> fails closed.
    xc_path.write_text(
        json.dumps({
            "result": "Passed",
            "totalTestCount": 0,
            "passedTests": 0,
            "failedTests": 0,
            "skippedTests": 0,
        })
    )
    p_zero = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(self.out),
        "--target-present",
        "true",
        "--exit-code",
        "0",
        "--xcresult-summary",
        str(xc_path),
    ])
    self.assertEqual(p_zero.returncode, 1)

  def test_ios_report_require_matrix_and_attachment_recovery(self) -> None:
    out_missing = self.root / "ios_no_matrix"
    p_miss = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(out_missing),
        "--target-present",
        "true",
        "--exit-code",
        "0",
        "--require-matrix",
    ])
    self.assertNotEqual(p_miss.returncode, 0)
    r_miss = json.loads((out_missing / "visual-report.json").read_text())
    self.assertFalse(r_miss["passed"])
    self.assertIn(
        "missing ios-visual-matrix.json",
        " ".join(r_miss["suites"][0]["errors"]),
    )

    out_rec = self.root / "ios_rec_matrix"
    att = out_rec / "screenshots" / "attachments"
    att.mkdir(parents=True, exist_ok=True)
    png_bytes = b"\x89PNG\r\n\x1a\n" + b"\x00" * 32
    (att / "sheet_0.png").write_bytes(png_bytes)
    (att / "cell_0.png").write_bytes(png_bytes)
    (att / "idx_0.json").write_text(
        json.dumps({
            "schema_version": 1,
            "platform": "ios-simulator",
            "pages_total": 1,
            "views_total": 1,
            "contact_sheets": [{
                "mode": "portrait-dark",
                "file": "contact-sheet-portrait-dark.png",
            }],
            "cells": [{
                "view": "chat",
                "mode": "portrait-dark",
                "file": "ios__portrait-dark__chat.png",
            }],
        })
    )
    uid = "11111111-2222-3333-4444-555555555555"
    (att / "manifest.json").write_text(
        json.dumps([{
            "attachments": [
                {
                    "exportedFileName": "sheet_0.png",
                    "suggestedHumanReadableName": (
                        f"contact-sheet-portrait-dark.png_0_{uid}.png"
                    ),
                },
                {
                    "exportedFileName": "cell_0.png",
                    "suggestedHumanReadableName": (
                        f"ios__portrait-dark__chat.png_0_{uid}.png"
                    ),
                },
                {
                    "exportedFileName": "idx_0.json",
                    "suggestedHumanReadableName": (
                        f"ios-visual-matrix.json_0_{uid}.json"
                    ),
                },
            ]
        }])
    )
    p_rec = self._run_cli([
        "ios-report",
        "--root",
        str(self.root),
        "--out-dir",
        str(out_rec),
        "--target-present",
        "true",
        "--exit-code",
        "0",
        "--require-matrix",
    ])
    self.assertEqual(p_rec.returncode, 0, p_rec.stderr + p_rec.stdout)
    promoted = json.loads((out_rec / "ios-visual-matrix.json").read_text())
    self.assertEqual(
        promoted["contact_sheets"][0]["file"],
        "screenshots/matrix/contact-sheet-portrait-dark.png",
    )
    self.assertTrue(
        (out_rec / "screenshots/matrix/ios__portrait-dark__chat.png").is_file()
    )

  def test_emit_plugins_discovers_ui_pages(self) -> None:
    pkg = self.root / "packages" / "demo"
    (pkg / "ui" / "dist").mkdir(parents=True, exist_ok=True)
    (pkg / "ui" / "dist" / "index.js").write_text("export {};\n")
    (pkg / "plugin.toml").write_text(
        'name = "demo"\n[ui]\nentry = "ui/dist/index.js"\n'
        'styles = ["ui/demo.css"]\n[[ui.pages]]\nid = "demo"\ntitle = "Demo"\n'
    )
    out_json = self.root / "plugins.json"
    sha = "0123456789abcdef"
    p = self._run_cli([
        "emit-plugins",
        "--root",
        str(self.root),
        "--sha",
        sha,
        "--omit-pkg-dir",
        "--out",
        str(out_json),
    ])
    self.assertEqual(p.returncode, 0, p.stderr + p.stdout)
    recs = json.loads(out_json.read_text())
    self.assertEqual(len(recs), 1)
    self.assertNotIn("pkgDir", recs[0])
    self.assertEqual(recs[0]["pages"][0]["id"], "demo")
    self.assertEqual(
        recs[0]["manifestEntry"]["entryUrl"],
        f"/plugin-assets/demo/{sha}/ui/dist/index.js",
    )

  def test_matrix_provenance_promotion_and_determinism_comparison(self) -> None:
    mod = _load_module()
    out_dir = self.root / "prov_out"
    shot_dir = out_dir / "screenshots" / "crawler"
    shot_dir.mkdir(parents=True, exist_ok=True)
    run_a = {
        "schema_version": 1,
        "platform": "web-pwa",
        "seed_epoch_ms": 1798740000000,
        "timezone": "UTC",
        "locale": "en-US",
        "pages_total": 1,
        "views_total": 1,
        "contact_sheets": [],
        "cells": [{
            "view_id": "chat",
            "view": "chat",
            "page": "chat",
            "plugin": "swarm",
            "route": "/?view=chat&channel=main",
            "settle_ms": 42,
            "timestamps": ["06:00:00 PM", "3 min. ago"],
            "viewport": "1440x900",
            "theme": "dark",
            "file": "1440x900__dark__chat.png",
        }],
    }
    src = shot_dir / "web-visual-matrix.json"
    src.write_text(json.dumps(run_a), encoding="utf-8")
    dst = out_dir / "web-visual-matrix.json"
    meta = mod._promote_matrix_index(src, shot_dir, out_dir, dst)
    self.assertIsNotNone(meta)
    self.assertEqual(meta["seed_epoch_ms"], 1798740000000)
    self.assertEqual(meta["timezone"], "UTC")
    self.assertEqual(meta["locale"], "en-US")
    promoted = json.loads(dst.read_text(encoding="utf-8"))
    self.assertEqual(promoted["cells"][0]["view_id"], "chat")
    self.assertEqual(promoted["cells"][0]["plugin"], "swarm")
    self.assertEqual(promoted["cells"][0]["route"], "/?view=chat&channel=main")
    self.assertEqual(promoted["cells"][0]["settle_ms"], 42)
    self.assertEqual(
        promoted["cells"][0]["timestamps"], ["06:00:00 PM", "3 min. ago"]
    )

    # Identical provenance/timestamps with different settle_ms must pass.
    run_b = json.loads(json.dumps(run_a))
    run_b["cells"][0]["settle_ms"] = 87
    self.assertEqual(mod.compare_matrix_determinism(run_a, run_b), [])

    # Drifted clock, timezone, locale, route, plugin, timestamps, or bad
    # settle_ms must all be reported.
    drifted = json.loads(json.dumps(run_a))
    drifted["seed_epoch_ms"] = 1798740001000
    drifted["timezone"] = "America/Los_Angeles"
    drifted["locale"] = "fr-FR"
    drifted["cells"][0]["plugin"] = "other"
    drifted["cells"][0]["route"] = "/?view=chat&channel=eng"
    drifted["cells"][0]["timestamps"] = ["06:00:01 PM", "3 min. ago"]
    drifted["cells"][0]["settle_ms"] = -1
    diffs = "\n".join(mod.compare_matrix_determinism(run_a, drifted))
    for needle in (
        "seed_epoch_ms drift",
        "timezone drift",
        "locale drift",
        "plugin drift",
        "route drift",
        "timestamps drift",
        "invalid settle_ms",
    ):
      self.assertIn(needle, diffs)

    missing = {"cells": [{"view": "chat"}]}
    missing_diffs = "\n".join(mod.compare_matrix_determinism(missing, run_a))
    self.assertIn("missing top-level seed_epoch_ms", missing_diffs)
    self.assertIn("missing view_id", missing_diffs)

  def test_visual_matrix_clock_manifest_and_seed_parity(self) -> None:
    manifest = json.loads(
        (SCRIPT_DIR / "visual_matrix.json").read_text(encoding="utf-8")
    )
    seed_src = (SCRIPT_DIR / "visual_matrix_seed.mjs").read_text(
        encoding="utf-8"
    )
    self.assertNotIn("Date.now()", seed_src)
    iso_m = re.search(
        r"export const VISUAL_MATRIX_EPOCH_ISO = '([^']+)';", seed_src
    )
    tz_m = re.search(
        r"export const VISUAL_MATRIX_TIMEZONE = '([^']+)';", seed_src
    )
    loc_m = re.search(
        r"export const VISUAL_MATRIX_LOCALE = '([^']+)';", seed_src
    )
    self.assertIsNotNone(iso_m)
    self.assertIsNotNone(tz_m)
    self.assertIsNotNone(loc_m)
    assert iso_m and tz_m and loc_m
    dt = datetime.datetime.fromisoformat(iso_m.group(1).replace("Z", "+00:00"))
    self.assertEqual(manifest["seed_epoch_ms"], int(dt.timestamp() * 1000))
    self.assertEqual(manifest["timezone"], tz_m.group(1))
    self.assertEqual(manifest["locale"], loc_m.group(1))
    self.assertEqual(manifest["timezone"], "UTC")
    self.assertEqual(manifest["locale"], "en-US")
    self.assertIn(
        "export const VISUAL_MATRIX_EPOCH_MS ="
        " Date.parse(VISUAL_MATRIX_EPOCH_ISO);",
        seed_src,
    )
    start_tag = "// BEGIN_VISUAL_MATRIX_CLOCK_SHIM"
    end_tag = "// END_VISUAL_MATRIX_CLOCK_SHIM"
    self.assertIn(start_tag, seed_src)
    self.assertIn(end_tag, seed_src)
    shim = seed_src.split(start_tag, 1)[1].split(end_tag, 1)[0].strip()
    self.assertTrue(shim.startswith("function installVisualMatrixClock("))
    self.assertTrue(shim.endswith("}"))


class VisualChecksWorkflowContractTest(unittest.TestCase):

  def test_workflow_yaml_contract_and_release_decoupling(self) -> None:
    wf_path = REPO_ROOT / ".github/workflows/visual-checks.yml"
    ios_path = REPO_ROOT / ".github/workflows/ios.yml"
    raw = wf_path.read_text(encoding="utf-8")
    doc = yaml.safe_load(raw)
    ios_doc = yaml.safe_load(ios_path.read_text(encoding="utf-8"))

    self.assertEqual(doc["name"], "Visual Checks")
    self.assertEqual(doc["permissions"], {"contents": "read"})
    self.assertEqual(
        doc["concurrency"],
        {
            "group": "visual-checks-${{ github.ref }}",
            "cancel-in-progress": False,
        },
    )
    triggers = doc.get("on", doc.get(True))
    self.assertEqual(triggers["push"], {"branches": ["main"]})
    self.assertEqual(triggers["pull_request"], {"branches": ["main"]})
    self.assertEqual(triggers["schedule"], [{"cron": "17 */2 * * *"}])
    self.assertIn("workflow_dispatch", triggers)
    self.assertIn("TEST_RUNNER_IMP_IOS_VISUAL_OUT=", raw)
    self.assertIn("--require-matrix", raw)

    # Strictly decoupled from releases, TestFlight, and signing secrets.
    for forbidden in (
        "release.yml",
        "testflight",
        "ASC_",
        "secrets.",
        "--locked",
    ):
      self.assertNotIn(
          forbidden, raw, f"unexpected {forbidden!r} in visual-checks.yml"
      )

    jobs = doc["jobs"]
    self.assertEqual(
        set(jobs.keys()),
        {"web-pwa-visual", "web-server-visual", "ios-simulator-visual"},
    )
    self.assertEqual(
        jobs["ios-simulator-visual"]["runs-on"],
        ios_doc["jobs"]["simulator-check"]["runs-on"],
    )
    expected_artifacts = {
        "web-pwa-visual": "visual-web-pwa",
        "web-server-visual": "visual-web-server",
        "ios-simulator-visual": "visual-ios-simulator",
    }
    bash_bin = shutil.which("bash") or "/bin/bash"
    for jname, artifact_name in expected_artifacts.items():
      job = jobs[jname]
      self.assertNotIn("needs", job, f"{jname} should run in parallel")
      self.assertEqual(job["permissions"], {"contents": "read"})
      uploads = []
      for idx, step in enumerate(job["steps"]):
        uses = step.get("uses")
        if uses:
          self.assertRegex(uses, SHA_PIN_RE, f"{jname}[{idx}] unpinned action")
          if uses.startswith("actions/upload-artifact@"):
            uploads.append(step)
        if "run" in step:
          self.assertNotIn("${{", step["run"], f"{jname}[{idx}] inline expr")
          chk = subprocess.run(
              [bash_bin, "-n"],
              input=step["run"],
              text=True,
              capture_output=True,
              check=False,
          )
          self.assertEqual(chk.returncode, 0, f"{jname}[{idx}]: {chk.stderr}")
      self.assertEqual(len(uploads), 1, f"{jname} expected 1 upload step")
      self.assertEqual(uploads[0].get("if"), "always()")
      self.assertEqual(uploads[0]["with"]["name"], artifact_name)
      self.assertEqual(uploads[0]["with"]["retention-days"], 14)


if __name__ == "__main__":
  unittest.main()
