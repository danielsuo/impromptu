#!/usr/bin/env python3
"""Hermetic regression tests for tools/verify/test.sh IMP_UI_ASSETS_ROOT isolation.

Verifies that an inherited stale (empty or incompatible) IMP_UI_ASSETS_ROOT
never leaks into tools/verify/test.sh runs:
- Node UI/CDP suites (run_ui_invariant_gate, run_node_ui_suites) and the Stage 2
  pre_push_audit.sh --skip-tests call bind IMP_UI_ASSETS_ROOT to the candidate
  workspace root.
- Rust cargo invocations run with IMP_UI_ASSETS_ROOT unset so neither a stale
  live overlay nor the workspace root shadows per-test frontend_dir fixtures.
"""

from __future__ import annotations

import os
import pathlib
import runpy
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest


def _tmp_base() -> str:
  base = (
      os.environ.get("TEST_TMPDIR")
      or os.environ.get("SWARM_TMP_ROOT")
      or os.environ.get("TMPDIR")
      or tempfile.gettempdir()
  )
  os.makedirs(base, exist_ok=True)
  return base


def _run_code_snippet(code: str, argv: list[str]) -> None:
  """Executes a Python snippet via runpy (emulates `python3 -` / `-c`)."""
  fd, tmp_path = tempfile.mkstemp(
      prefix="py3_shim_", suffix=".py", dir=_tmp_base()
  )
  try:
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
      fh.write(code)
    sys.argv = argv
    runpy.run_path(tmp_path, run_name="__main__")
  finally:
    try:
      os.unlink(tmp_path)
    except OSError:
      pass


if len(sys.argv) >= 2 and sys.argv[1] == "-":
  _shim_args = list(sys.argv[1:])
  _scan_override = os.environ.get("TEST_SH_SCAN_DIR")
  # Redirect test.sh's host-global snapshot_tmp_artifacts scan to a private
  # directory so parallel processes on the same host cannot cause flaky diffs.
  if (
      _scan_override
      and len(_shim_args) == 5
      and _shim_args[1] == os.path.join(os.sep, "tmp")
  ):
    _shim_args[1] = _scan_override
  _run_code_snippet(sys.stdin.read(), _shim_args)
  sys.exit(0)

if len(sys.argv) >= 3 and sys.argv[1] == "-c":
  _run_code_snippet(sys.argv[2], ["-c", *sys.argv[3:]])
  sys.exit(0)


_CANDIDATE_CORE = "CANDIDATE_ASSET_V2\n"
_CANDIDATE_PLUGIN = "CANDIDATE_PLUGIN_V2\n"
_STALE_CORE = "STALE_LIVE_V1\n"
_STALE_PLUGIN = "STALE_PLUGIN_V1\n"
_UNSET = "<unset>"


def _write(path: pathlib.Path, content: str, mode: int = 0o644) -> None:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(content, encoding="utf-8")
  path.chmod(mode)


class TestShUiAssetsRootTest(unittest.TestCase):

  def setUp(self) -> None:
    super().setUp()
    script_dir = pathlib.Path(os.path.abspath(__file__)).parent
    self.test_sh_src = script_dir / "test.sh"
    self.cargo_env_src = script_dir / "_cargo_env.sh"
    self.assertTrue(self.test_sh_src.is_file(), f"missing {self.test_sh_src}")
    self.assertTrue(
        self.cargo_env_src.is_file(), f"missing {self.cargo_env_src}"
    )

    raw_tmp = tempfile.mkdtemp(prefix="test_sh_assets_", dir=_tmp_base())
    self.tmp_root = pathlib.Path(os.path.realpath(raw_tmp))
    self.addCleanup(shutil.rmtree, self.tmp_root, True)

    self.ws = self.tmp_root / "candidate_ws"
    self.stub_bin = self.tmp_root / "bin"
    self.scan_dir = self.tmp_root / "scan_tmp"
    self.empty_home = self.tmp_root / "home"
    self.empty_stale = self.tmp_root / "stale_empty"
    self.incompat_stale = self.tmp_root / "stale_incompat"
    self.staged_dir = self.tmp_root / "staged_canary"
    self.log_path = self.tmp_root / "calls.log"

    for d in (
        self.ws / "tools/verify",
        self.stub_bin,
        self.scan_dir,
        self.empty_home,
        self.empty_stale,
    ):
      d.mkdir(parents=True, exist_ok=True)

    _write(
        self.incompat_stale / "clients/web/core/host/dist/client.js", _STALE_CORE
    )
    _write(
        self.incompat_stale / "packages/demo/ui/dist/index.js", _STALE_PLUGIN
    )
    _write(self.staged_dir / "clients/web/core/host/dist/client.js", _CANDIDATE_CORE)

    shutil.copy2(self.test_sh_src, self.ws / "tools/verify/test.sh")
    (self.ws / "tools/verify/test.sh").chmod(0o755)
    shutil.copy2(self.cargo_env_src, self.ws / "tools/verify/_cargo_env.sh")

    _write(self.ws / "Cargo.toml", '[workspace]\nmembers = ["ui"]\n')
    _write(
        self.ws / "clients/web/Cargo.toml",
        '[package]\nname = "impromptu_ui"\nversion = "0.1.0"\n',
    )
    _write(self.ws / "clients/web/src/lib.rs", "")
    _write(self.ws / "clients/web/core/host/dist/client.js", _CANDIDATE_CORE)
    _write(self.ws / "packages/demo/ui/dist/index.js", _CANDIDATE_PLUGIN)
    _write(self.ws / "clients/web/tests/invariants.test.ts", "// stub\n")
    _write(self.ws / "clients/web/tests/invariants_cdp.test.ts", "// stub\n")
    _write(self.ws / "clients/web/tests/s2a_state_perf.test.ts", "// stub\n")
    _write(self.ws / "clients/web/tests/multitab_budget_cdp.test.ts", "// stub\n")
    _write(
        self.ws
        / "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
        "// stub\n",
    )
    _write(self.ws / "packages/demo/ui/tests/demo_cdp.test.ts", "// stub\n")

    _write(
        self.ws / "tools/verify/doctor.sh",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'doctor\\t%s\\t%s\\n\' "${IMP_UI_ASSETS_ROOT-<unset>}" "$*"'
        ' >> "${TEST_SH_LOG}"\n',
        0o755,
    )
    _write(
        self.ws / "tools/verify/pre_push_audit.sh",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'audit\\t%s\\t%s\\n\' "${IMP_UI_ASSETS_ROOT-<unset>}" "$*"'
        ' >> "${TEST_SH_LOG}"\n',
        0o755,
    )

    argv0 = os.path.abspath(sys.argv[0])
    if os.access(argv0, os.X_OK) and not argv0.endswith(".py"):
      py_exec = shlex.quote(argv0)
    else:
      py_exec = (
          f"{shlex.quote(sys.executable)}"
          f" {shlex.quote(os.path.abspath(__file__))}"
      )
    _write(
        self.stub_bin / "python3",
        f'#!/usr/bin/env bash\nexec {py_exec} "$@"\n',
        0o755,
    )

    _write(
        self.stub_bin / "node",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'node\\t%s\\t%s\\t%s\\n\' "${IMP_UI_ASSETS_ROOT-<unset>}"'
        ' "${IMP_REQUIRE_CDP-<unset>}" "$*" >> "${TEST_SH_LOG}"\n'
        'target="${!#}"\n'
        'assets_root="${IMP_UI_ASSETS_ROOT:-${PWD}}"\n'
        'check_asset() {\n'
        '  local file="$1" want="$2"\n'
        '  if [[ ! -f "${file}" ]]; then\n'
        '    echo "missing asset: ${file}" >&2\n'
        "    exit 1\n"
        "  fi\n"
        '  local got\n'
        '  got="$(cat "${file}")"\n'
        '  if [[ "${got}" != "${want}" ]]; then\n'
        '    echo "incompatible asset ${file}: got ${got}" >&2\n'
        "    exit 1\n"
        "  fi\n"
        "}\n"
        'case "${target}" in\n'
        "  clients/web/tests/invariants.test.ts|clients/web/tests/multitab_budget_cdp.test.ts"
        "|clients/web/tests/s2a_state_perf.test.ts"
        "|packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts)\n"
        '    check_asset "${assets_root}/clients/web/core/host/dist/client.js"'
        ' "CANDIDATE_ASSET_V2"\n'
        "    ;;\n"
        "  packages/demo/ui/tests/demo_cdp.test.ts)\n"
        '    check_asset "${assets_root}/clients/web/core/host/dist/client.js"'
        ' "CANDIDATE_ASSET_V2"\n'
        '    check_asset "${assets_root}/packages/demo/ui/dist/index.js"'
        ' "CANDIDATE_PLUGIN_V2"\n'
        "    ;;\n"
        "esac\n",
        0o755,
    )

    _write(
        self.stub_bin / "cargo",
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'cargo\\t%s\\t%s\\n\' "${IMP_UI_ASSETS_ROOT-<unset>}" "$*"'
        ' >> "${TEST_SH_LOG}"\n'
        'sub="${1:-}"\n'
        'if [[ "${sub}" == "metadata" ]]; then\n'
        '  printf \'{"packages":[{"name":"impromptu_ui"}]}\\n\'\n'
        'elif [[ "${sub}" == "run" ]]; then\n'
        '  case "$*" in\n'
        '    *"--help"*)\n'
        "      printf '  %s\\n' up down status upgrade state ui agent"
        " pair secret pkg\n"
        "      ;;\n"
        '    *"pkg schema"*)\n'
        '      printf \'{"ok":true}\\n\'\n'
        "      ;;\n"
        '    *"pkg compat"*)\n'
        '      printf \'{"ok":true,"schema_compatible":true}\\n\'\n'
        "      ;;\n"
        "  esac\n"
        "fi\n",
        0o755,
    )

  def _base_env(self, assets_root: pathlib.Path | None) -> dict[str, str]:
    env = {
        "HOME": str(self.empty_home),
        "PATH": f"{self.stub_bin}:/usr/bin:/bin",
        "NODE_BIN": str(self.stub_bin / "node"),
        "CARGO_TARGET_DIR": str(self.tmp_root / "target"),
        "SWARM_TMP_ROOT": str(self.tmp_root),
        "TMPDIR": str(self.tmp_root),
        "TEST_SH_LOG": str(self.log_path),
        "TEST_SH_SCAN_DIR": str(self.scan_dir),
    }
    if assets_root is not None:
      env["IMP_UI_ASSETS_ROOT"] = str(assets_root)
    return env

  def _run_test_sh(
      self,
      args: list[str],
      assets_root: pathlib.Path | None,
  ) -> tuple[subprocess.CompletedProcess[str], list[list[str]]]:
    self.log_path.write_text("", encoding="utf-8")
    res = subprocess.run(
        [str(self.ws / "tools/verify/test.sh"), *args],
        cwd=self.tmp_root,
        env=self._base_env(assets_root),
        capture_output=True,
        text=True,
        check=False,
    )
    rows = [
        line.split("\t")
        for line in self.log_path.read_text(encoding="utf-8").splitlines()
        if line
    ]
    return res, rows

  def _assert_ok(self, res: subprocess.CompletedProcess[str]) -> None:
    self.assertEqual(
        res.returncode,
        0,
        f"test.sh failed (rc={res.returncode}):\n"
        f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
    )

  def _assert_cargo_unset(self, rows: list[list[str]]) -> None:
    cargo_rows = [r for r in rows if r[0] == "cargo"]
    self.assertTrue(cargo_rows, f"expected cargo invocations, got {rows}")
    for row in cargo_rows:
      self.assertEqual(
          row[1],
          _UNSET,
          f"cargo must not inherit IMP_UI_ASSETS_ROOT: {row}",
      )

  def _assert_node_pinned(
      self, rows: list[list[str]], expected_targets: set[str]
  ) -> None:
    node_rows = [r for r in rows if r[0] == "node"]
    seen = set()
    for row in node_rows:
      self.assertEqual(
          row[1],
          str(self.ws),
          f"node must see IMP_UI_ASSETS_ROOT pinned to workspace: {row}",
      )
      self.assertEqual(row[2], "1", f"expected IMP_REQUIRE_CDP=1: {row}")
      seen.add(row[3].split()[-1])
    self.assertEqual(seen, expected_targets)

  def test_direct_node_probe_honors_explicit_assets_root(self) -> None:
    for label, root, want_rc in (
        ("empty", self.empty_stale, 1),
        ("incompatible", self.incompat_stale, 1),
        ("staged", self.staged_dir, 0),
    ):
      with self.subTest(case=label):
        self.log_path.write_text("", encoding="utf-8")
        res = subprocess.run(
            [
                str(self.stub_bin / "node"),
                "--experimental-strip-types",
                "--no-warnings",
                "clients/web/tests/multitab_budget_cdp.test.ts",
            ],
            cwd=self.ws,
            env=self._base_env(root),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res.returncode, want_rc, res.stderr)
        logged = self.log_path.read_text(encoding="utf-8").strip().split("\t")
        self.assertEqual(logged[1], str(root))

  def test_ui_mode_pins_node_and_strips_cargo(self) -> None:
    expected_targets = {
        "clients/web/tests/invariants.test.ts",
        "clients/web/tests/invariants_cdp.test.ts",
        "clients/web/tests/s2a_state_perf.test.ts",
        "clients/web/tests/multitab_budget_cdp.test.ts",
        "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
        "packages/demo/ui/tests/demo_cdp.test.ts",
    }
    for label, ambient in (
        ("empty_stale", self.empty_stale),
        ("incompat_stale", self.incompat_stale),
        ("unset", None),
    ):
      with self.subTest(ambient=label):
        res, rows = self._run_test_sh(
            [
                "--ui",
                "--changed-file",
                "packages/demo/ui/index.ts",
                "--changed-file",
                "clients/web/tests/invariants_cdp.test.ts",
            ],
            ambient,
        )
        self._assert_ok(res)
        self._assert_node_pinned(rows, expected_targets)
        self.assertTrue(
            any(
                r[0] == "node" and "--test-name-pattern=" in r[3]
                for r in rows
            ),
            f"expected targeted invariants_cdp invocation, got {rows}",
        )
        self._assert_cargo_unset(rows)
        doctor_rows = [r for r in rows if r[0] == "doctor"]
        self.assertEqual([r[1] for r in doctor_rows], [str(self.ws)])

  def test_full_ui_mode_pins_all_node_suites_and_strips_cargo(self) -> None:
    res, rows = self._run_test_sh(["--full-ui"], self.empty_stale)
    self._assert_ok(res)
    self._assert_node_pinned(
        rows,
        {
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/invariants_cdp.test.ts",
            "clients/web/tests/s2a_state_perf.test.ts",
            "clients/web/tests/multitab_budget_cdp.test.ts",
            "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
            "packages/demo/ui/tests/demo_cdp.test.ts",
        },
    )
    self._assert_cargo_unset(rows)

  def test_full_ui_mode_includes_agent_ui_tests_when_present(self) -> None:
    _write(self.ws / "agent/ui/tests/agents_ui.test.ts", "// stub\n")
    _write(self.ws / "agent/ui/tests/agents_cdp.test.ts", "// stub\n")
    res, rows = self._run_test_sh(["--full-ui"], self.empty_stale)
    self._assert_ok(res)
    self._assert_node_pinned(
        rows,
        {
            "agent/ui/tests/agents_cdp.test.ts",
            "agent/ui/tests/agents_ui.test.ts",
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/invariants_cdp.test.ts",
            "clients/web/tests/s2a_state_perf.test.ts",
            "clients/web/tests/multitab_budget_cdp.test.ts",
            "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
            "packages/demo/ui/tests/demo_cdp.test.ts",
        },
    )
    self._assert_cargo_unset(rows)

  def test_fast_mode_pins_node_and_strips_cargo(self) -> None:
    res, rows = self._run_test_sh(
        ["--fast", "--changed-file", "clients/web/src/lib.rs"], self.incompat_stale
    )
    self._assert_ok(res)
    self._assert_node_pinned(
        rows,
        {
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/s2a_state_perf.test.ts",
            "clients/web/tests/multitab_budget_cdp.test.ts",
            "packages/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts",
        },
    )
    self._assert_cargo_unset(rows)

  def test_stage2_pins_invariants_and_audit_and_strips_cargo(self) -> None:
    res, rows = self._run_test_sh(
        ["--changed-file", "clients/web/src/lib.rs"], self.incompat_stale
    )
    self._assert_ok(res)
    self._assert_node_pinned(
        rows,
        {
            "clients/web/tests/invariants.test.ts",
            "clients/web/tests/s2a_state_perf.test.ts",
        },
    )
    self._assert_cargo_unset(rows)
    self.assertEqual(
        [r[1] for r in rows if r[0] == "doctor"], [str(self.ws)]
    )
    audit_rows = [r for r in rows if r[0] == "audit"]
    self.assertEqual(len(audit_rows), 1, audit_rows)
    self.assertEqual(audit_rows[0][1], str(self.ws))
    self.assertIn("--skip-tests", audit_rows[0][2])

  def test_stage2_unifies_workspace_features_and_reuses_built_imp(self) -> None:
    built_imp = self.tmp_root / "target/debug/imp"
    _write(
        built_imp,
        "#!/usr/bin/env bash\n"
        "set -euo pipefail\n"
        'printf \'imp\\t%s\\t%s\\n\' "${IMP_UI_ASSETS_ROOT-<unset>}" "$*"'
        ' >> "${TEST_SH_LOG}"\n'
        'case "$*" in\n'
        '  *"--help"*)\n'
        "    printf '  %s\\n' up down status upgrade state ui agent"
        " pair secret pkg\n"
        "    ;;\n"
        '  "pkg schema")\n'
        '    printf \'{"ok":true}\\n\'\n'
        "    ;;\n"
        '  "pkg compat --all --json")\n'
        '    printf \'{"ok":true,"schema_compatible":true}\\n\'\n'
        "    ;;\n"
        "esac\n",
        0o755,
    )
    res, rows = self._run_test_sh(
        ["--changed-file", "README.md"], self.incompat_stale
    )
    self._assert_ok(res)
    self._assert_cargo_unset(rows)
    cargo_cmds = [r[2] for r in rows if r[0] == "cargo"]
    features = "impromptu_store/sqlite,impromptu_swarm/store"
    self.assertIn(f"build --workspace --bins --features {features}", cargo_cmds)
    self.assertIn(
        f"test --workspace --exclude impromptu_ui --features {features}",
        cargo_cmds,
    )
    self.assertFalse(
        any(
            "-p impromptu_store" in cmd or "-p impromptu_swarm" in cmd
            for cmd in cargo_cmds
        ),
        f"unexpected redundant per-crate store/swarm cargo call: {cargo_cmds}",
    )
    self.assertTrue(
        any(
            cmd.startswith("test -p impromptu_ui --features bin-assets ")
            for cmd in cargo_cmds
        ),
        f"expected impromptu_ui --features bin-assets test pass: {cargo_cmds}",
    )
    self.assertFalse(
        any(cmd.startswith("run ") for cmd in cargo_cmds),
        f"expected prebuilt imp reuse instead of cargo run: {cargo_cmds}",
    )
    imp_rows = [r for r in rows if r[0] == "imp"]
    self.assertEqual(
        [r[2] for r in imp_rows],
        [
            "--help",
            "-v --help",
            "--verbose --help",
            "pkg schema",
            "pkg compat --all --json",
        ],
    )
    self.assertEqual([r[1] for r in imp_rows], [_UNSET] * len(imp_rows))

  def test_docs_only_fast_strips_ambient_assets_root(self) -> None:
    res, rows = self._run_test_sh(
        ["--fast", "--changed-file", "README.md"], self.incompat_stale
    )
    self._assert_ok(res)
    self.assertEqual([r[1] for r in rows if r[0] == "doctor"], [_UNSET])


if __name__ == "__main__":
  unittest.main()
