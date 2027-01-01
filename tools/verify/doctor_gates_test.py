"""Hermetic regression tests for tools/verify/doctor.sh R2, D5, and D6 gates.

Covers:
- .jj (non-colocated, ancestor-root, stacked commits, rename, missing/failing jj
  fail-closed, and IMPROMPTU_OWNER_APPROVED_CORE=1 unlock) and .git
  PROTECTED_ROOTS parity, plus non-protected edits without forced README churn.
- Deterministic OSS .md path allowlist (and retired docs/, todo/, TODO.md).
- D5 dependency budget (zero package.json/lockfile/node_modules in root, clients/web/,
  and packages/*/ui/; Cargo.toml external-crate ceiling, audit set, wildcard/git
  rejection, and direct non-workspace member dependency rejection).
- Structural drift checks: ARCHITECTURE.md & packages/README.md 1:1 workspace
  crate inventory, stale kernel claims, dead host/src/ & retired docs//todo/
  refs, broken specs/*.md/markdown-link/backticked in-repo paths, and D6
  generated-doc / skill / budget / SameSite parity.
"""

import base64
from collections.abc import Mapping
import contextlib
import datetime
import gzip
import hashlib
import importlib.util
import io
import json
import os
import pathlib
import re
import runpy
import shutil
import stat
import subprocess
import sys
import tempfile
import types
from typing import Any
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


def _run_stdin_script() -> None:
  """Executes a Python script supplied on stdin (emulates `python3 - ...`)."""
  fd, tmp_path = tempfile.mkstemp(
      prefix="py3_stdin_", suffix=".py", dir=_tmp_base()
  )
  try:
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
      fh.write(sys.stdin.read())
    sys.argv = sys.argv[1:]
    runpy.run_path(tmp_path, run_name="__main__")
  finally:
    try:
      os.unlink(tmp_path)
    except OSError:
      pass


if len(sys.argv) >= 2 and sys.argv[1] == "-":
  _run_stdin_script()
  sys.exit(0)


_AUDITED_42 = (
    "arc-swap",
    "async-trait",
    "axum",
    "base64",
    "boa_engine",
    "chrono",
    "clap",
    "dirs",
    "flate2",
    "globset",
    "grep-matcher",
    "grep-regex",
    "grep-searcher",
    "hex",
    "ignore",
    "infer",
    "json5",
    "nix",
    "notify",
    "process-wrap",
    "pulldown-cmark",
    "reqwest",
    "rusqlite",
    "rustls",
    "rustls-platform-verifier",
    "schemars",
    "serde",
    "serde_json",
    "serde_yaml",
    "sha2",
    "shellexpand",
    "shlex",
    "subtle",
    "tempfile",
    "tokio",
    "tokio-postgres",
    "tokio-postgres-rustls",
    "tokio-stream",
    "tokio-util",
    "toml",
    "toml_edit",
    "walkdir",
)

_PLUGIN_SYMS = (
    "Shell Fs Turn Cron NetEvents CompactionRuntime LoopBreaker "
    "Skills Console Telemetry Tracing Tape"
)


def _write(path: pathlib.Path, content: str) -> None:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(content, encoding="utf-8")


def _write_exec(path: pathlib.Path, content: str) -> None:
  _write(path, content)
  path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def _load_path_guards_module(path: pathlib.Path) -> Any:
  """Loads `_path_guards.py` from `path` without writing `__pycache__`."""
  spec = importlib.util.spec_from_file_location(
      "impromptu_path_guards", str(path)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {path}")
  mod = importlib.util.module_from_spec(spec)
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


class DoctorGatesTest(unittest.TestCase):

  @classmethod
  def setUpClass(cls) -> None:
    super().setUpClass()
    cls.script_dir = pathlib.Path(__file__).parent
    cls.doctor_sh = cls.script_dir / "doctor.sh"
    if not cls.doctor_sh.is_file():
      raise AssertionError(f"missing doctor.sh at {cls.doctor_sh}")
    cls.shared_tmp = pathlib.Path(
        tempfile.mkdtemp(prefix="doctor_gates_cls_", dir=_tmp_base())
    )
    cls.stub_bin = cls.shared_tmp / "bin"
    _write_exec(cls.stub_bin / "cargo", "#!/usr/bin/env bash\nexit 0\n")
    # Provide a standalone executable python3 shim that works both under
    # hermetic single-file test launchers and direct `python3 <file>` runs.
    argv0 = os.path.abspath(sys.argv[0])
    if os.access(argv0, os.X_OK) and not argv0.endswith(".py"):
      cls.python_bin = argv0
    else:
      cls.python_bin = sys.executable

    # Minimal verifier dir so doctor.sh finds all 5 required stage files and
    # _js_minify.py without depending on unrelated scripts.
    cls.vdir = cls.shared_tmp / "tools" / "verify"
    cls.vdir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(cls.doctor_sh, cls.vdir / "doctor.sh")
    shutil.copy2(cls.script_dir / "_js_minify.py", cls.vdir / "_js_minify.py")
    shutil.copy2(
        cls.script_dir / "_path_guards.py", cls.vdir / "_path_guards.py"
    )
    (cls.vdir / "doctor.sh").chmod(0o755)
    for name in ("README.md", "compile.sh", "test.sh", "mutants.sh"):
      _write(cls.vdir / name, "# stub\n")

  @classmethod
  def tearDownClass(cls) -> None:
    shutil.rmtree(cls.shared_tmp, ignore_errors=True)
    super().tearDownClass()

  def setUp(self) -> None:
    super().setUp()
    self.tmp = pathlib.Path(
        tempfile.mkdtemp(prefix="doctor_gates_", dir=_tmp_base())
    )
    self.ws = self.tmp / "ws"
    self._make_fixture(self.ws)

  def tearDown(self) -> None:
    shutil.rmtree(self.tmp, ignore_errors=True)
    super().tearDown()

  def _make_fixture(self, ws: pathlib.Path) -> None:
    deps = "\n".join(f'{c} = "1.0"' for c in _AUDITED_42)
    _write(
        ws / "Cargo.toml",
        (
            "[workspace]\n"
            'resolver = "2"\n'
            'members = ["core", "imp", "state/*", "packages/*"]\n\n'
            "[workspace.lints.rust]\n"
            'unsafe_op_in_unsafe_fn = "deny"\n\n'
            "[workspace.lints.clippy]\n"
            'todo = "deny"\n\n'
            "[workspace.dependencies]\n"
            'impromptu_core = { path = "core" }\n'
            f"{deps}\n"
        ),
    )
    _write(
        ws / "core/Cargo.toml",
        '[package]\nname = "impromptu_core"\nversion = "0.1.0"\nedition ='
        ' "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(ws / "core/src/lib.rs", "pub fn ok() {}\n")
    _write(
        ws / "core/src/plugin/protocol.rs",
        "pub struct ToolDecl;\npub struct EmitMsg;\n",
    )
    _write(
        ws / "core/README.md",
        "# core\nSee packages/README.md, imp/README.md, src/lib.rs\n",
    )
    _write(
        ws / "imp/Cargo.toml",
        '[package]\nname = "impromptu"\nversion = "0.1.0"\nedition = "2021"\n\n'
        "[lints]\nworkspace = true\n",
    )
    _write(ws / "imp/src/lib.rs", "pub fn run() {}\n")
    _write(
        ws / "imp/README.md",
        "# imp\ncore/README.md packages/README.md imp/src/lib.rs "
        "imp/src/lifecycle.rs imp/src/bin/imp.rs\n",
    )
    _write(
        ws / "state/store/Cargo.toml",
        (
            '[package]\nname = "impromptu_store"\nversion = "0.1.0"\n'
            'edition = "2021"\n\n'
            "[features]\ndefault = []\n\n"
            "[lints]\nworkspace = true\n\n"
            "[dependencies]\nserde = { workspace = true }\n"
        ),
    )
    _write(ws / "state/store/src/lib.rs", "pub fn store_ok() {}\n")
    _write(ws / "state/store/tests/smoke_test.rs", "#[test]\nfn ok() {}\n")
    _write(ws / "state/store/README.md", "# store\n")
    _write(ws / "state/README.md", "# state\n\n- `state/store/`\n")
    _write(
        ws / "packages/README.md",
        (
            "# plugins\n\n"
            "Context Event Func Source emit Plugin core::child\n"
            f"{_PLUGIN_SYMS}\n\n"
            "## 4. Current Plugin Catalog\n\n"
            "-   **`store`** (`state/store/`): Fixture store plugin.\n"
        ),
    )
    _write(
        ws / "ARCHITECTURE.md",
        (
            "# Architecture\n\n"
            "### Crate Inventory & Direct Workspace Dependencies\n\n"
            "-   `core/` (`impromptu_core`): Kernel.\n"
            "-   `imp/` (`impromptu`): CLI.\n"
            "-   `state/store/` (`impromptu_store`): Store.\n"
        ),
    )
    _write(ws / "README.md", "# Fixture\nSee `specs/README.md`.\n")
    _write(
        ws / "AGENTS.md",
        (
            "# AGENTS\n"
            "Context Event Func Source emit Plugin Node Edge StoreEvent\n"
            "`core/` `imp/` `state/store/` `tools/verify/`\n"
            "IMPROMPTU_OWNER_APPROVED_CORE impromptu_core impromptu_store "
            "*Plugin\n"
            "packages/flywheel/skills/flywheel/SKILL.md "
            "tools/verify/doctor.sh tools/verify/pre_push_audit.sh\n"
        ),
    )
    _write(
        ws / "packages/flywheel/skills/flywheel/SKILL.md",
        (
            "---\nname: flywheel\ndescription: Fixture skill.\n---\n"
            "Context Event Func Source emit Plugin Node Edge StoreEvent\n"
            "`core/` `imp/` `state/store/` `tools/verify/`\n"
        ),
    )
    _write(
        ws / "packages/flywheel/skills/flywheel/references/ui-architecture.md",
        "# UI Architecture\n",
    )
    _write(
        ws / "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/"
        " clients/web/skills/\n",
    )
    _write(
        ws / "specs/sample.md",
        (
            "---\ntitle: Sample\nstatus: draft\n"
            "summary: Minimal fixture spec.\nupdated: 2026-12-22\n---\n\n"
            "# Sample\n"
        ),
    )
    _write(
        ws / "specs/README.md",
        (
            "# Specs\n\n## Index\n\n### `draft`\n\n| Spec | Summary | Updated"
            " |\n|---|---|---|\n| [`sample.md`](sample.md) | Minimal fixture"
            " spec. | 2026-12-22 |\n\n### `review`\n\n*None.*\n\n###"
            " `active`\n\n*None.*\n\n### `landed`\n\n*None.*\n"
        ),
    )
    _write(
        ws / "clients/web/tests/common.rs",
        "// IMP_REQUIRE_CDP require_chrome_or_skip Some(77)\n",
    )
    _write(ws / "tools/verify/README.md", "# Verifiers\n")

  def _run_doctor(
      self,
      root: pathlib.Path | None = None,
      extra_args: tuple[str, ...] = (),
      extra_env: dict[str, str] | None = None,
      path_override: str | None = None,
      strict: bool = True,
  ) -> subprocess.CompletedProcess[str]:
    env = dict(os.environ)
    for key in (
        "IMPROMPTU_OWNER_APPROVED_CORE",
        "IMPROMPTU_OWNER_APPROVED_IMP",
        "IMPROMPTU_UI_INVARIANT_CHANGE",
        "IMPROMPTU_UI_INVARIANT_REASON",
        "IMP_CHANGED_FILES",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "NODE_BIN",
        "TSC_BIN",
    ):
      env.pop(key, None)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = (
        path_override
        if path_override is not None
        else f"{self.stub_bin}:{env.get('PATH', '')}"
    )
    if extra_env:
      env.update(extra_env)
    cmd = [
        "bash",
        str(self.vdir / "doctor.sh"),
        "--root",
        str(root or self.ws),
    ]
    if strict:
      cmd.append("--strict")
    cmd.extend(["--skip-build-fe", *extra_args])
    return subprocess.run(
        cmd,
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )

  def _assert_pass(self, res: subprocess.CompletedProcess[str]) -> None:
    self.assertEqual(
        res.returncode,
        0,
        f"expected doctor.sh pass, got rc={res.returncode}:\n"
        f"STDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}",
    )

  def _assert_fail(
      self, res: subprocess.CompletedProcess[str], needle: str
  ) -> None:
    out = f"{res.stdout}\n{res.stderr}"
    self.assertNotEqual(
        res.returncode, 0, f"expected failure containing {needle!r}:\n{out}"
    )
    self.assertIn(needle, out, f"missing {needle!r} in output:\n{out}")

  def _minimal_path_without(
      self, *excluded: str, extra_dir: pathlib.Path | None = None
  ) -> str:
    bdir = self.tmp / f"minbin_{'_'.join(excluded)}_{id(extra_dir)}"
    bdir.mkdir(parents=True, exist_ok=True)
    for tool in (
        "bash",
        "sh",
        "grep",
        "dirname",
        "pwd",
        "cat",
        "sed",
        "tr",
        "env",
    ):
      if tool in excluded:
        continue
      found = shutil.which(tool)
      if found:
        dst = bdir / tool
        if not dst.exists():
          os.symlink(found, dst)
    parts = []
    if extra_dir is not None:
      parts.append(str(extra_dir))
    parts.extend([str(self.stub_bin), str(bdir)])
    return ":".join(parts)

  def test_path_encoded_hot_and_render_guards(self) -> None:
    hot_rs = self.ws / "clients/web/src/sample_hot.rs"
    render_ts = self.ws / "clients/web/components/sample_render.ts"
    # Clean files: comments, literals, pure std::net::IpAddr, bounded queries,
    # and strictly test-only #[cfg(test)] / #[cfg(all(test, unix))] pass.
    _write(
        hot_rs,
        (
            "// std::process::Command::new std::fs::read"
            " events_since(0, None)\n"
            "/* std::thread::sleep /* nested std::net::TcpStream */ */\n"
            "use std::net::{IpAddr, SocketAddr};\n"
            "pub fn ok(ip: IpAddr, sa: SocketAddr, cur: u64)"
            " -> &'static str {\n"
            "    let _ = (ip, sa);\n"
            '    let _s = "std::fs::read_to_string Command::new";\n'
            '    let _r = r#"events_since(0, None) thread::sleep"#;\n'
            "    let _q = NodeQuery { tags: vec![], limit: Some(50),"
            " ..Default::default() };\n"
            "    let _e = StoreRead::EventsSince { since_seq: cur,"
            " limit: Some(100) };\n"
            "    let _t = TableQuery::new().limit(25);\n"
            '    "ok"\n'
            "}\n"
            "#[cfg(test)]\n"
            "use std::fs::{self, read_to_string};\n"
            "#[cfg(all(test, unix))]\n"
            "mod tests {\n"
            "    fn t() {\n"
            '        let _ = std::process::Command::new("echo");\n'
            '        let _ = std::fs::read("x");\n'
            "        std::thread::sleep(std::time::Duration::from_millis(1));\n"
            "        let _ = store.events_since(0, None);\n"
            "    }\n"
            "}\n"
        ),
    )
    _write(
        render_ts,
        (
            "// fetch('/x') localStorage innerHTML setInterval offsetWidth\n"
            "/* getBoundingClientRect() setTimeout(() => {}, 0) */\n"
            "export function render(el: HTMLElement): string {\n"
            "  const msg = \"fetch() el['innerHTML'] localStorage\";\n"
            "  const re = /fetch|innerHTML|offsetHeight/g;\n"
            "  el.textContent = `${msg} ${re.source}`;\n"
            "  return msg;\n"
            "}\n"
        ),
    )
    # Test-dir *_hot.rs and *_render.ts are exempt.
    _write(
        self.ws / "clients/web/tests/fixture_hot.rs",
        'fn t() { let _ = std::fs::read("x"); }\n',
    )
    _write(
        self.ws / "clients/web/tests/fixture_render.ts",
        "export const x = () => fetch('/x');\n",
    )
    self._assert_pass(self._run_doctor())

    # Load shared scanner directly from the staged verifier data file for a fast
    # exhaustive case matrix (keeping imports OSS-pure and compatible with
    # build-system static type checks), then verify end-to-end fail-closed
    # behavior through doctor.sh (full & ui-only).
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")

    bad_rust = [
        ("cmd", 'fn f() { std::process::Command::new("ls"); }\n'),
        ("tokio_cmd", "use tokio::process::Command as C;\n"),
        ("grouped_fs", "use std::{io, fs as f};\n"),
        ("std_alias", "use std as s;\n"),
        ("extern_alias", "extern crate std as s;\n"),
        ("walkdir", "use walkdir::WalkDir;\n"),
        ("path_probe", "fn f(p: &Path) { let _ = p.is_file(); }\n"),
        ("load_cfg", "fn f(p: &Path) { let _ = load_config_json(p); }\n"),
        ("std_net_tcp", "use std::net::TcpStream;\n"),
        ("std_net_mod", "use std::net as n;\n"),
        ("unix_net", "use std::os::unix::net::UnixStream;\n"),
        ("reqwest_blk", "use reqwest::blocking::Client;\n"),
        ("sleep", "fn f() { std::thread::sleep(d); }\n"),
        ("sleep_alias", "use std::thread as th;\nfn f() { th::sleep(d); }\n"),
        ("sleep_use", "use std::thread::sleep as nap;\n"),
        ("block_on", "fn f() { rt.block_on(fut); }\n"),
        ("nq_default", "fn f() { let _ = NodeQuery::default(); }\n"),
        ("nq_no_limit", "fn f() { NodeQuery { ..Default::default() }; }\n"),
        (
            "nq_none",
            "fn f() { NodeQuery { limit: None, ..Default::default() }; }\n",
        ),
        (
            "nq_alias",
            "use s::NodeQuery as NQ;\nfn f() { NQ { limit: None }; }\n",
        ),
        ("ev_zero", "fn f() { store.events_since(0, Some(10)); }\n"),
        ("ev_zero_u64", "fn f() { store.events_since(0u64, Some(10)); }\n"),
        ("ev_none", "fn f() { store.events_since(cur, None); }\n"),
        (
            "ev_struct_zero",
            (
                "fn f() { StoreRead::EventsSince"
                " { since_seq: 0, limit: Some(5) }; }\n"
            ),
        ),
        (
            "ev_loop",
            "fn f() { while c < h { store.events_since(c, Some(10)); } }\n",
        ),
        (
            "edges_all",
            (
                "fn f() { StoreRead::Edges"
                " { src: None, dst: None, kind: None }; }\n"
            ),
        ),
        ("table_unbounded", "fn f() { TableQuery::new(); }\n"),
        ("load_all", "fn f() { load_all_bindings(s); }\n"),
        (
            "cfg_not_test",
            '#[cfg(not(test))]\nfn f() { let _ = std::fs::read("x"); }\n',
        ),
        (
            "cfg_any_test",
            '#[cfg(any(test, unix))]\nfn f() { let _ = std::fs::read("x"); }\n',
        ),
        (
            "after_cfg_test",
            '#[cfg(test)] fn a() {} fn b() { let _ = std::fs::read("x"); }\n',
        ),
    ]
    for name, src in bad_rust:
      with self.subTest(rust=name):
        hits = pg.scan_rust_hot("clients/web/src/sample_hot.rs", src)
        self.assertTrue(hits, f"expected hot-path-guard hit for {name}: {src}")

    bad_ts = [
        ("fetch_call", "fetch('/x');\n"),
        ("client_fetch", "client.fetch('/x');\n"),
        ("fetch_alias", "const { fetch: f } = globalThis;\n"),
        ("fetch_bracket", "globalThis['fetch']('/x');\n"),
        ("fetch_tpl", "const s = `${fetch('/x')}`;\n"),
        ("sse", "new EventSource('/e');\n"),
        ("ws", "new WebSocket('ws://x');\n"),
        ("xhr", "new XMLHttpRequest();\n"),
        (
            "client_import",
            "import { getDefaultImpClient } from '@imp/core/client';\n",
        ),
        (
            "host_client_import",
            "import { getDefaultImpClient } from '@imp/core/host/client';\n",
        ),
        ("idb_import", "import '@imp/core/idb';\n"),
        ("local_storage", "localStorage.getItem('k');\n"),
        ("session_storage", "window['sessionStorage'].clear();\n"),
        ("indexed_db", "indexedDB.open('d');\n"),
        ("cookie", "const c = document.cookie;\n"),
        ("inner_html", "el.innerHTML = '';\n"),
        ("inner_html_bracket", "el['innerHTML'] = '';\n"),
        ("insert_adj", "el.insertAdjacentHTML('beforeend', 'x');\n"),
        ("set_interval", "setInterval(fn, 100);\n"),
        ("set_timeout", "setTimeout(fn, 0);\n"),
        ("raf", "requestAnimationFrame(fn);\n"),
        ("worker", "new Worker('/w.js');\n"),
        ("eval", "eval('1');\n"),
        ("bcr", "el.getBoundingClientRect();\n"),
        ("gcs", "getComputedStyle(el);\n"),
        ("offset_w", "const w = el.offsetWidth;\n"),
        ("client_h", "const h = el['clientHeight'];\n"),
        ("scroll_top", "const y = el.scrollTop;\n"),
        ("inner_text", "const t = el.innerText;\n"),
        ("unclosed_slash", "const x = a++ / el.offsetWidth;\n"),
    ]
    for name, src in bad_ts:
      with self.subTest(ts=name):
        hits = pg.scan_ts_render("clients/web/components/sample_render.ts", src)
        self.assertTrue(
            hits, f"expected sync-render-guard hit for {name}: {src}"
        )

    _write(
        hot_rs,
        '#[cfg(not(test))]\nfn f() { let _ = std::fs::read("x"); }\n',
    )
    self._assert_fail(self._run_doctor(), "[hot-path-guard]")
    # --ui-only skips Rust *_hot.rs but still fails closed on *_render.ts.
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )
    _write(
        render_ts,
        "export function bad(el: HTMLElement) { return el.offsetWidth; }\n",
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "[sync-render-guard]",
    )

  def test_clean_fixture_passes(self) -> None:
    self._assert_pass(self._run_doctor())

  def test_doctor_writes_zero_pycache_and_exports_no_bytecode(self) -> None:
    fresh_vdir = self.tmp / "fresh_verifiers"
    shutil.copytree(self.vdir, fresh_vdir)
    # Record the import-time env and sys.dont_write_bytecode flag inside the
    # copied _js_minify.py so we prove the module was actually imported cleanly.
    minify_copy = fresh_vdir / "_js_minify.py"
    minify_copy.chmod(0o644)
    with minify_copy.open("a", encoding="utf-8") as fh:
      fh.write(
          "\nimport os as _os, pathlib as _pl, sys as _sys\n"
          "_probe = _os.environ.get('DOCTOR_BYTECODE_PROBE')\n"
          "if _probe:\n"
          "  _pl.Path(_probe).write_text(\n"
          "      f\"{_os.environ.get('PYTHONDONTWRITEBYTECODE', '')}|"
          "{int(_sys.dont_write_bytecode)}\\n\",\n"
          "      encoding='utf-8',\n"
          "  )\n"
      )
    env_probe = self.tmp / "env_probe.txt"
    import_probe = self.tmp / "import_probe.txt"
    py_shim = self.tmp / "py_shim.sh"
    _write_exec(
        py_shim,
        "#!/usr/bin/env bash\n"
        'printf "%s\\n" "${PYTHONDONTWRITEBYTECODE-<unset>}"'
        ' > "${DOCTOR_ENV_PROBE}"\n'
        'exec "${DOCTOR_REAL_PYTHON}" "$@"\n',
    )

    for extra_args, caller_val in (
        ((), None),
        (("--ui-only",), None),
        (("--ui-only",), ""),
    ):
      with self.subTest(extra_args=extra_args, caller_val=caller_val):
        env_probe.unlink(missing_ok=True)
        import_probe.unlink(missing_ok=True)
        env = dict(os.environ)
        for key in (
            "IMPROMPTU_OWNER_APPROVED_CORE",
            "IMPROMPTU_OWNER_APPROVED_IMP",
            "IMPROMPTU_UI_INVARIANT_CHANGE",
            "IMPROMPTU_UI_INVARIANT_REASON",
            "IMP_CHANGED_FILES",
            "GIT_DIR",
            "GIT_WORK_TREE",
            "NODE_BIN",
            "TSC_BIN",
            "PYTHONDONTWRITEBYTECODE",
        ):
          env.pop(key, None)
        if caller_val is not None:
          env["PYTHONDONTWRITEBYTECODE"] = caller_val
        env["PYTHON3_BIN"] = str(py_shim)
        env["DOCTOR_REAL_PYTHON"] = self.python_bin
        env["DOCTOR_ENV_PROBE"] = str(env_probe)
        env["DOCTOR_BYTECODE_PROBE"] = str(import_probe)
        env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
        res = subprocess.run(
            [
                "bash",
                str(fresh_vdir / "doctor.sh"),
                "--root",
                str(self.ws),
                "--strict",
                "--skip-build-fe",
                *extra_args,
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self._assert_pass(res)
        self.assertEqual(env_probe.read_text(encoding="utf-8"), "1\n")
        self.assertEqual(import_probe.read_text(encoding="utf-8"), "1|1\n")
        for tree in (fresh_vdir, self.ws):
          self.assertEqual(list(tree.rglob("__pycache__")), [])
          self.assertEqual(list(tree.rglob("*.pyc")), [])

  def test_jj_protected_roots_stub_ancestor_rename_and_fail_closed(
      self,
  ) -> None:
    # Non-colocated ancestor .jj workspace (no .git anywhere).
    nested = self.tmp / "mono" / "sub" / "repo"
    self._make_fixture(nested)
    (self.tmp / "mono" / ".jj").mkdir(parents=True)

    # Missing jj binary fails closed for both protected roots and UI invariants
    # unless each gate's explicit override is set.
    no_jj_path = self._minimal_path_without("jj", "git")
    self._assert_fail(
        self._run_doctor(root=nested, path_override=no_jj_path),
        "Protected paths gate (fail-closed)",
    )
    # IMPROMPTU_OWNER_APPROVED_IMP=1 never skips a VCS-check error (core/
    # edits cannot be ruled out when VCS inspection fails).
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=no_jj_path,
            extra_env={
                "IMPROMPTU_OWNER_APPROVED_IMP": "1",
                "IMPROMPTU_UI_INVARIANT_CHANGE": "1",
                "IMPROMPTU_UI_INVARIANT_REASON": "hermetic no-jj test",
            },
        ),
        "Protected paths gate (fail-closed)",
    )
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=no_jj_path,
            extra_env={"IMPROMPTU_OWNER_APPROVED_CORE": "1"},
        ),
        "ui-invariant-protected",
    )
    self._assert_pass(
        self._run_doctor(
            root=nested,
            path_override=no_jj_path,
            extra_env={
                "IMPROMPTU_OWNER_APPROVED_CORE": "1",
                "IMPROMPTU_UI_INVARIANT_CHANGE": "1",
                "IMPROMPTU_UI_INVARIANT_REASON": "hermetic no-jj test",
            },
        )
    )

    # Fake jj exercising modified, repo-prefixed, rename, and failing exits.
    fake_bin = self.tmp / "fake_jj"
    _write_exec(
        fake_bin / "jj",
        (
            "#!/usr/bin/env bash\n"
            'if [[ "${FAKE_JJ_RC:-0}" != "0" ]]; then\n'
            '  echo "simulated jj failure" >&2\n'
            '  exit "${FAKE_JJ_RC}"\n'
            "fi\n"
            'printf "%b" "${FAKE_JJ_OUT:-}"\n'
        ),
    )
    jj_path = self._minimal_path_without("jj", "git", extra_dir=fake_bin)

    self._assert_pass(self._run_doctor(root=nested, path_override=jj_path))
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={"FAKE_JJ_OUT": "M core/src/lib.rs\\n"},
        ),
        "Protected paths gate: unapproved pending edits (jj) in core",
    )
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={
                "FAKE_JJ_OUT": (
                    "R sub/repo/{imp/src/old.rs => state/store/src/new.rs}\\n"
                )
            },
        ),
        "Protected paths gate: unapproved pending edits (jj) in imp",
    )
    # IMPROMPTU_OWNER_APPROVED_IMP=1 unlocks strictly imp/ (never core/,
    # mixed core/+imp/, non-"1" values, or failing jj exits).
    for imp_out in (
        "M imp/src/lib.rs\\n",
        "R sub/repo/{imp/src/old.rs => state/store/src/new.rs}\\n",
    ):
      imp_ok = self._run_doctor(
          root=nested,
          path_override=jj_path,
          extra_env={
              "FAKE_JJ_OUT": imp_out,
              "IMPROMPTU_OWNER_APPROVED_IMP": "1",
          },
      )
      self._assert_pass(imp_ok)
      self.assertIn(
          "unlocked via IMPROMPTU_OWNER_APPROVED_IMP=1 (imp)", imp_ok.stdout
      )
    for bad_val in ("0", "", "true"):
      self._assert_fail(
          self._run_doctor(
              root=nested,
              path_override=jj_path,
              extra_env={
                  "FAKE_JJ_OUT": "M imp/src/lib.rs\\n",
                  "IMPROMPTU_OWNER_APPROVED_IMP": bad_val,
              },
          ),
          "Protected paths gate: unapproved pending edits (jj) in imp",
      )
    for core_out in (
        "M core/src/lib.rs\\n",
        "M core/src/lib.rs\\nM imp/src/lib.rs\\n",
        "R sub/repo/{imp/src/old.rs => core/src/new.rs}\\n",
    ):
      self._assert_fail(
          self._run_doctor(
              root=nested,
              path_override=jj_path,
              extra_env={
                  "FAKE_JJ_OUT": core_out,
                  "IMPROMPTU_OWNER_APPROVED_IMP": "1",
              },
          ),
          "Protected paths gate: unapproved pending edits (jj) in core",
      )
    self._assert_pass(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={
                "FAKE_JJ_OUT": "M core/src/lib.rs\\nM imp/src/lib.rs\\n",
                "IMPROMPTU_OWNER_APPROVED_CORE": "1",
            },
        )
    )
    self._assert_pass(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={
                "FAKE_JJ_OUT": "M core/src/lib.rs\\n",
                "IMPROMPTU_OWNER_APPROVED_CORE": "1",
            },
        )
    )
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={"FAKE_JJ_RC": "1"},
        ),
        "simulated jj failure",
    )
    self._assert_fail(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={
                "FAKE_JJ_RC": "1",
                "IMPROMPTU_OWNER_APPROVED_IMP": "1",
                "IMPROMPTU_UI_INVARIANT_CHANGE": "1",
                "IMPROMPTU_UI_INVARIANT_REASON": "hermetic jj-err test",
            },
        ),
        "simulated jj failure",
    )
    # Non-protected plugin edit passes without forcing README.md edits.
    self._assert_pass(
        self._run_doctor(
            root=nested,
            path_override=jj_path,
            extra_env={"FAKE_JJ_OUT": "M state/store/src/lib.rs\\n"},
        )
    )

  def test_real_non_colocated_jj_protected_roots(self) -> None:
    jj = shutil.which("jj")
    if not jj:
      self.skipTest("jj not installed in sandbox")
    cfg = [
        "--config=user.name=Test",
        "--config=user.email=test@example.com",
        "--no-pager",
    ]
    init = subprocess.run(
        [jj, *cfg, "git", "init", "--no-colocate", str(self.ws)],
        capture_output=True,
        text=True,
        check=False,
    )
    if init.returncode != 0:
      self.skipTest(f"jj git init unavailable: {init.stderr.strip()}")
    self.assertTrue((self.ws / ".jj").is_dir())
    self.assertFalse((self.ws / ".git").exists())

    subprocess.run(
        [jj, *cfg, "commit", "-m", "base"],
        cwd=self.ws,
        check=True,
        capture_output=True,
    )
    base_id = subprocess.run(
        [jj, *cfg, "log", "-r", "@-", "--no-graph", "-T", "commit_id"],
        cwd=self.ws,
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    # Clean working copy passes even when only root() is immutable.
    self._assert_pass(self._run_doctor())

    # Plugin edit passes without touching plugins/ or state/store/ README.md.
    _write(
        self.ws / "state/store/src/lib.rs", "pub fn store_ok() -> u8 { 1 }\n"
    )
    self._assert_pass(self._run_doctor())

    # Unapproved imp/ edit fails closed; IMPROMPTU_OWNER_APPROVED_IMP=1 unlocks
    # it, but stops unlocking as soon as core/ is also edited.
    _write(self.ws / "imp/src/lib.rs", "pub fn run() -> u8 { 2 }\n")
    self._assert_fail(
        self._run_doctor(),
        "Protected paths gate: unapproved pending edits (jj) in imp",
    )
    self._assert_pass(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_IMP": "1"})
    )

    # Unapproved core/ edit fails closed (even with IMP=1); CORE=1 unlocks it.
    _write(self.ws / "core/src/lib.rs", "pub fn ok() -> u8 { 2 }\n")
    self._assert_fail(
        self._run_doctor(),
        "Protected paths gate: unapproved pending edits (jj) in core",
    )
    self._assert_fail(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_IMP": "1"}),
        "Protected paths gate: unapproved pending edits (jj) in core",
    )
    self._assert_pass(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_CORE": "1"})
    )

    # Stacked mutable commit (core/ edited in @-, empty @) above an immutable
    # base commit is still caught fail-closed.
    subprocess.run(
        [
            jj,
            *cfg,
            "config",
            "set",
            "--repo",
            'revset-aliases."immutable_heads()"',
            base_id,
        ],
        cwd=self.ws,
        check=True,
        capture_output=True,
    )
    subprocess.run(
        [jj, *cfg, "commit", "-m", "touch core"],
        cwd=self.ws,
        check=True,
        capture_output=True,
    )
    self._assert_fail(
        self._run_doctor(),
        "Protected paths gate: unapproved pending edits (jj) in core",
    )

  def test_real_git_protected_roots_and_no_readme_churn(self) -> None:
    git = shutil.which("git")
    if not git:
      self.skipTest("git not installed in sandbox")
    env = {
        **os.environ,
        "GIT_AUTHOR_NAME": "Test",
        "GIT_AUTHOR_EMAIL": "test@example.com",
        "GIT_COMMITTER_NAME": "Test",
        "GIT_COMMITTER_EMAIL": "test@example.com",
    }
    env.pop("GIT_DIR", None)
    env.pop("GIT_WORK_TREE", None)
    subprocess.run(
        [git, "init", str(self.ws)], env=env, check=True, capture_output=True
    )
    subprocess.run(
        [git, "-C", str(self.ws), "add", "."],
        env=env,
        check=True,
        capture_output=True,
    )
    subprocess.run(
        [git, "-C", str(self.ws), "commit", "-m", "base"],
        env=env,
        check=True,
        capture_output=True,
    )

    _write(
        self.ws / "state/store/src/lib.rs", "pub fn store_ok() -> u8 { 1 }\n"
    )
    self._assert_pass(self._run_doctor())

    _write(self.ws / "imp/src/lib.rs", "pub fn run() -> u8 { 2 }\n")
    self._assert_fail(
        self._run_doctor(),
        "Protected paths gate: unapproved pending edits (git) in imp",
    )
    self._assert_pass(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_IMP": "1"})
    )
    self._assert_pass(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_CORE": "1"})
    )
    _write(self.ws / "core/src/lib.rs", "pub fn ok() -> u8 { 2 }\n")
    self._assert_fail(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_IMP": "1"}),
        "Protected paths gate: unapproved pending edits (git) in core",
    )
    self._assert_pass(
        self._run_doctor(extra_env={"IMPROMPTU_OWNER_APPROVED_CORE": "1"})
    )

  def test_md_path_allowlist_and_retired_roots(self) -> None:
    _write(self.ws / "specs/adr/0001-init.md", "# ADR\n")
    _write(
        self.ws / "agent/profiles/cos/AGENT.md",
        "---\nname: cos\ndescription: Fixture agent.\n---\n# Agent\n",
    )
    _write(
        self.ws / "skills/demo/SKILL.md",
        "---\nname: demo\ndescription: Fixture skill.\n---\n# Skill\n",
    )
    _write(self.ws / "skills/demo/references/guide.md", "# Guide\n")
    _write(self.ws / "skills/README.md", "# Skills\n\n- `demo/`: Demo.\n")
    _write(self.ws / "state/store/SPEC.md", "# Store Spec\n")
    _write(
        self.ws / "clients/mobile/README.md",
        "# Mobile\n\nOutputs: `clients/mobile/dist/` and `clients/mobile/www/`.\n",
    )
    _write(self.ws / "clients/mobile/ios/README.md", "# Mobile iOS\n")
    _write(self.ws / "clients/mobile/push-relay/README.md", "# Push Relay\n")
    self._assert_pass(self._run_doctor())

    for bad in (
        "NOTES.md",
        "state/store/NOTES.md",
        "specs/Bad_Name.md",
        "clients/web/scratch.markdown",
        "clients/mobile/NOTES.md",
        "clients/mobile/ios/NOTES.md",
        "clients/mobile/push-relay/NOTES.md",
        "push-relay/README.md",
    ):
      p = self.ws / bad
      _write(p, "# Unsolicited\n")
      self._assert_fail(self._run_doctor(), "[md-path-allowlist]")
      p.unlink()

    _write(self.ws / "TODO.md", "# Retired\n")
    self._assert_fail(self._run_doctor(), "TODO.md")
    (self.ws / "TODO.md").unlink()

    (self.ws / "docs").mkdir()
    self._assert_fail(self._run_doctor(), "docs")
    (self.ws / "docs").rmdir()

  def test_dep_budget_npm_and_cargo(self) -> None:
    for npm_rel in (
        "package.json",
        "clients/web/package.json",
        "packages/demo/ui/package.json",
        "clients/web/pnpm-lock.yaml",
    ):
      p = self.ws / npm_rel
      _write(p, "{}\n")
      self._assert_fail(self._run_doctor(), "[dep-budget]")
      self._assert_fail(
          self._run_doctor(extra_args=("--ui-only",)), "[dep-budget]"
      )
      p.unlink()
    shutil.rmtree(self.ws / "packages/demo/ui", ignore_errors=True)

    nm = self.ws / "clients/web/node_modules"
    nm.mkdir(parents=True)
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)), "[dep-budget]"
    )
    nm.rmdir()

    orig_cargo = (self.ws / "Cargo.toml").read_text(encoding="utf-8")
    extra = "".join(
        f'{c} = "0.1"\n'
        for c in (
            "aes-gcm",
            "chacha20poly1305",
            "chrono-tz",
            "futures-util",
            "hkdf",
            "hmac",
            "image",
            "p256",
            "tokio-tungstenite",
            "zeroize",
            "leftpad",
        )
    )
    _write(self.ws / "Cargo.toml", orig_cargo + extra)
    res = self._run_doctor()
    self._assert_fail(res, "exceeds ceiling 52")
    self._assert_fail(res, "unaudited external crate(s)")

    _write(
        self.ws / "Cargo.toml",
        orig_cargo.replace('serde = "1.0"', 'serde = "*"'),
    )
    self._assert_fail(self._run_doctor(), "wildcard version")

    _write(
        self.ws / "Cargo.toml",
        orig_cargo.replace(
            'serde = "1.0"', 'serde = { git = "https://example.com/serde" }'
        ),
    )
    self._assert_fail(self._run_doctor(), "`git` source")
    _write(self.ws / "Cargo.toml", orig_cargo)

    orig_store = (self.ws / "state/store/Cargo.toml").read_text(
        encoding="utf-8"
    )
    _write(self.ws / "state/store/Cargo.toml", orig_store + 'rand = "0.8"\n')
    self._assert_fail(
        self._run_doctor(), "unaudited direct non-workspace dependency `rand`"
    )
    _write(self.ws / "state/store/Cargo.toml", orig_store)

  def test_raw_native_select_forbidden_outside_imp_select(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(fmap, fmap.read_text(encoding="utf-8") + "packages/demo/ui/\n")
    # Allowed: <imp-select>, comments mentioning <select>, and test files.
    _write(
        self.ws / "packages/demo/ui/ok.ts",
        "// never use <select>\n/* createElement('select') */\n"
        "export type Option = { value: string };\n"
        "export type Opts = Array<Option>;\n"
        "export const mk = (d: Document) => d.createElement('imp-select');\n",
    )
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const s = document.createElement('select');\n",
    )
    self._assert_pass(self._run_doctor())

    for rel, snippet in (
        (
            "packages/demo/ui/bad.ts",
            "export const s = doc.createElement('select');\n",
        ),
        (
            "packages/demo/ui/bad.ts",
            "export const o = doc.createElement('option');\n",
        ),
        (
            "packages/demo/ui/bad.ts",
            "export const s = el(doc, 'select', 'cls');\n",
        ),
        ("packages/demo/ui/bad.ts", "export const o = new Option('A', 'a');\n"),
        (
            "clients/web/components/bad.ts",
            'export const h = `<select name="x"></select>`;\n',
        ),
        (
            "packages/demo/ui/bad.html",
            "<div><select><option>A</option></select></div>\n",
        ),
    ):
      target = self.ws / rel
      _write(target, snippet)
      try:
        self._assert_fail(
            self._run_doctor(),
            "raw native `<select>`/`<option>`/`<optgroup>` forbidden",
        )
      finally:
        target.unlink()

  def test_retired_widget_frame_guard_and_frame_csp(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/demo/ui/\npackages/workbench/ui/\n",
    )
    good_frame = (
        'pub(crate) const HOST_CORE_PREFIX: &str = "ui/core/host/";\n'
        'pub(crate) const SW_CORE_ENTRY: &str = "ui/core/sw.js";\n'
        "pub(crate) const FRAME_EXCLUDED_CORE_SUFFIXES: &[&str] = "
        '&[".host", ".sw", ".worker"];\n'
        "fn build_frame_csp_with_base_path() -> Result<String, String> {\n"
        "    Ok(format!(\"default-src 'none'; connect-src 'none'; "
        'sandbox allow-scripts"))\n'
        "}\n"
    )
    _write(self.ws / "clients/web/src/frame.rs", good_frame)
    # Permitted: fail-closed deny-lists in clients/web/core/sw.ts & clients/mobile/, protected
    # imp/ CLI (separate §9.1(5) follow-up), and the two scoped rejection tests.
    _write(
        self.ws / "clients/web/core/tsconfig.sw.json",
        '{"compilerOptions":{"lib":["ES2022","WebWorker"]},'
        '"include":["./sw.ts","./**/*.sw.ts"]}\n',
    )
    _write(
        self.ws / "clients/web/core/sw.ts",
        "export const DENY_RE = /^\\/(?:api|widget_frame(?:\\/|$))/;\n",
    )
    _write(
        self.ws / "clients/mobile/ios/Sources/ImpromptuIOSCore/ServerURL.swift",
        'let blocked = lower == "/widget_frame"\n',
    )
    _write(
        self.ws / "imp/src/cli/ui.rs",
        'pub const R: &str = "/widget_frame";\n'
        'pub const G: &str = "window.IMP_WIDGET";\n',
    )
    _write(
        self.ws / "packages/workbench/ui/tests/ios_shell_warm.test.ts",
        "export const denied = ['/widget_frame'];\n",
    )
    _write(
        self.ws / "packages/workbench/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    _write(
        self.ws / "clients/web/src/surface_verify_test.rs",
        'const BAD: &str = "window.IMP_WIDGET.confirmOneWay({})";\n',
    )
    self._assert_pass(self._run_doctor())

    for rel, snippet, token in (
        (
            "clients/web/src/server.rs",
            'fn r() { let _ = ".route(\\"/widget_frame\\", get(h))"; }\n',
            "/widget_frame",
        ),
        (
            "clients/web/src/sse.rs",
            "pub(crate) async fn handle_widget_frame() {}\n",
            "handle_widget_frame",
        ),
        (
            "clients/web/src/sse.rs",
            'const WIDGET_FRAME_HTML: &str = "<html></html>";\n',
            "WIDGET_FRAME_HTML",
        ),
        (
            "clients/web/src/sse.rs",
            'const WIDGET_FRAME_CSP_TEMPLATE: &str = "default-src \'none\'";\n',
            "WIDGET_FRAME_CSP_TEMPLATE",
        ),
        (
            "clients/web/src/bridge.rs",
            'const JS: &str = "window.IMP_WIDGET = {};";\n',
            "window.IMP_WIDGET",
        ),
        (
            "state/store/src/bad.rs",
            'pub const P: &str = "/widget_frame/foo";\n',
            "/widget_frame",
        ),
        (
            "state/store/src/bad.rs",
            "pub fn handle_widget_frame() {}\n",
            "handle_widget_frame",
        ),
        (
            "packages/demo/ui/bad.ts",
            "export const w = (window as unknown) && 'window.IMP_WIDGET';\n",
            "window.IMP_WIDGET",
        ),
        (
            "packages/flywheel/skills/flywheel/references/ui-architecture.md",
            "# UI Architecture\nUses `WIDGET_FRAME_HTML`.\n",
            "WIDGET_FRAME_HTML",
        ),
        (
            "packages/workbench/ui/tests/ios_shell_warm.test.ts",
            "export const bad = 'WIDGET_FRAME_HTML';\n",
            "WIDGET_FRAME_HTML",
        ),
        (
            "clients/web/src/surface_verify_test.rs",
            'const BAD: &str = "/widget_frame";\n',
            "/widget_frame",
        ),
    ):
      with self.subTest(rel=rel, token=token):
        target = self.ws / rel
        prev = target.read_text(encoding="utf-8") if target.is_file() else None
        _write(target, snippet)
        try:
          self._assert_fail(
              self._run_doctor(),
              f"retired `{token}` is forbidden",
          )
        finally:
          if prev is None:
            target.unlink()
          else:
            _write(target, prev)

    # Also verify clients/web/src/frame.rs CSP stays sealed and blob:-free.
    for label, mutated in (
        ("missing connect-src", good_frame.replace("connect-src 'none'; ", "")),
        (
            "allows blob",
            good_frame.replace(
                "default-src 'none';", "default-src 'none'; script-src blob:;"
            ),
        ),
    ):
      with self.subTest(csp=label):
        _write(self.ws / "clients/web/src/frame.rs", mutated)
        self._assert_fail(
            self._run_doctor(),
            "build_frame_csp_with_base_path must enforce",
        )
    _write(self.ws / "clients/web/src/frame.rs", good_frame)
    self._assert_pass(self._run_doctor())

  def test_workbench_page_isolation_gate(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/demo/ui/\npackages/workbench/ui/\n",
    )
    _write(
        self.ws / "packages/workbench/ui/tests/ok_cdp.test.ts",
        "export const WORKBENCH_VIEW_IDS = ['chat'];\n"
        "export const W = 'swarm.feed';\n",
    )
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    _write(
        self.ws / "packages/workbench/ui/index.ts",
        "export function registerWidgets(): void {}\n",
    )
    _write(
        self.ws / "packages/workbench/ui/dist/index.js",
        "// Code generated by tsc from packages/workbench/ui/index.ts."
        " DO NOT EDIT.\n"
        "// @generated\n"
        "export function registerWidgets() {}\n",
    )
    _write(
        self.ws / "packages/workbench/plugin.toml",
        'name = "workbench"\n'
        'version = "0.1.0"\n'
        "rpc_version = 1\n"
        "[capabilities]\nallow = []\n"
        '[ui]\nentry = "ui/dist/index.js"\n'
        '[[ui.blocks]]\nkind = "workbench.settings"\ntitle = "Settings"\n'
        '[[ui.pages]]\nid = "settings"\ntitle = "Settings"\n'
        'icon = "settings"\nnav = "actions"\ndefault_priority = 1000\n'
        'widget = "workbench.settings"\n'
        '[[ui.chrome]]\nid = "back"\ncommand = "workbench.nav.back"\n',
    )
    _write(self.ws / "packages/workbench/src/lib.rs", "pub fn ok() {}\n")
    _write(
        self.ws / "packages/workbench/ui/layouts/default.layout.json",
        json.dumps({
            "document": {
                "params": {"view": {"default": ""}},
                "root": {
                    "id": "shell",
                    "children": [{
                        "id": "views",
                        "children": [{
                            "id": "settings",
                            "props": {"widget": "workbench.settings"},
                        }],
                    }],
                },
            }
        }),
    )
    _write(
        self.ws / "packages/workbench/ui/offline_cache.ts",
        "export const KEYS = ['swarm.read.v1', 'swarm.feed.activeChannel',"
        " 'swarm.activeChannel', 'swarm.feed.lastReadSeq'];\n",
    )
    _write(
        self.ws / "packages/workbench/ui/shell.ts",
        "const tasks: number[] = [];\n"
        "tasks.push(1);\n"
        "export const ok = (p: string, ev: string): boolean =>"
        " p.startsWith('models.') || ev === 'models.refresh' ||"
        " `workbench.view.${p}` === 'workbench.view.settings';\n",
    )
    _write(
        self.ws / "packages/demo/ui/page.ts",
        "export function mount(): void {}\n",
    )
    _write(
        self.ws / "packages/demo/ui/dist/page.js",
        "// Code generated by tsc from packages/demo/ui/page.ts. DO NOT EDIT.\n"
        "// @generated\n"
        "export function mount() {}\n",
    )
    store_ok = (
        'name = "demo"\n'
        'version = "0.1.0"\n'
        "rpc_version = 1\n"
        '[capabilities]\nallow = ["widgets"]\n'
        "[ui]\n"
        '[[ui.pages]]\nid = "ledger"\ntitle = "Ledger"\nicon = "file"\n'
        'mode = "frame"\nframe_entry = "ui/dist/page.js"\nparams = ["q"]\n'
        'filter_params = ["q"]\nslash = "ledger"\nslash_arg_param = "q"\n'
    )
    _write(self.ws / "packages/demo/plugin.toml", store_ok)
    self._assert_pass(self._run_doctor(extra_args=("--ui-only",)))

    cases = (
        (
            "packages/workbench/ui/bad.ts",
            "export const WORKBENCH_VIEW_IDS = ['settings'];\n",
            "WORKBENCH_VIEW_IDS",
        ),
        (
            "packages/workbench/src/lib.rs",
            "pub enum WorkbenchView { Settings }\n",
            "enum WorkbenchView",
        ),
        (
            "packages/workbench/src/lib.rs",
            'pub const W: &str = "swarm.feed";\n',
            "swarm.feed",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'swarm.feed';\n",
            "swarm.feed",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'tasks.board';\n",
            "tasks.board",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'flywheel.dashboard';\n",
            "flywheel.dashboard",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const W = 'models.quota';\n",
            "models.quota",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const f = (view: string): boolean => view === 'tasks';\n",
            "sibling view branch on `tasks`",
        ),
        (
            "packages/workbench/ui/bad.ts",
            "export const C = 'workbench.view.chat';\n",
            "workbench.view.chat",
        ),
        (
            "packages/workbench/ui/layouts/default.layout.json",
            json.dumps({
                "document": {
                    "params": {"view": {"default": "chat"}},
                    "root": {
                        "id": "shell",
                        "children": [{
                            "id": "views",
                            "children": [{
                                "id": "chat",
                                "props": {"widget": "swarm.feed"},
                            }],
                        }],
                    },
                }
            }),
            "sibling page node `chat`",
        ),
        (
            "packages/demo/plugin.toml",
            store_ok
            + '\n[[ui.layouts]]\nid = "x"\nrequires_plugin = "tasks"\n',
            'requires_plugin = "tasks"',
        ),
        (
            "packages/demo/plugin.toml",
            store_ok + 'requires_plugin = "tasks"\n',
            'requires_plugin = "tasks"',
        ),
        (
            "packages/demo/plugin.toml",
            store_ok.replace('id = "ledger"', 'id = "BadSlug"'),
            "invalid or missing `id`",
        ),
        (
            "packages/demo/plugin.toml",
            store_ok.replace('icon = "file"\n', ""),
            "requires valid `icon` slug",
        ),
        (
            "packages/demo/plugin.toml",
            store_ok.replace(
                'mode = "frame"\nframe_entry = "ui/dist/page.js"',
                'mode = "module"\nwidget = "swarm.feed"',
            ),
            "must use owning plugin prefix",
        ),
        (
            "packages/demo/plugin.toml",
            store_ok
            + '\n[[ui.pages]]\nid = "ledger"\ntitle = "Dup"\nicon = "file"\n'
            'mode = "frame"\nframe_entry = "ui/dist/page.js"\n',
            "duplicate [[ui.pages]] id `ledger`",
        ),
        (
            "downstream/plugins/ext/plugin.toml",
            (
                'name = "ext"\nversion = "0.1.0"\nrpc_version = 1\n'
                "[ui]\n"
                '[[ui.pages]]\nid = "ledger"\ntitle = "Ext"\nicon = "file"\n'
                'mode = "frame"\nframe_entry = "ui/dist/page.js"\n'
            ),
            "duplicate [[ui.pages]] id `ledger`",
        ),
    )
    for rel, snippet, needle in cases:
      with self.subTest(rel=rel, needle=needle):
        target = self.ws / rel
        prev = target.read_text(encoding="utf-8") if target.is_file() else None
        _write(target, snippet)
        try:
          res = self._run_doctor(extra_args=("--ui-only",))
          self._assert_fail(res, "[workbench-page-isolation]")
          self._assert_fail(res, needle)
        finally:
          if prev is None:
            target.unlink()
          else:
            _write(target, prev)
    shutil.rmtree(self.ws / "downstream", ignore_errors=True)
    self._assert_pass(self._run_doctor(extra_args=("--ui-only",)))

  def test_css_will_change_and_scope_linear_guard(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(fmap, fmap.read_text(encoding="utf-8") + "packages/demo/ui/\n")
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    css = self.ws / "packages/demo/ui/store.css"
    # Large selector + declaration block without will-change stays fast (no
    # O(selector * body) regex backtracking) and allows transient/auto rules.
    big_sel = ", ".join(f".tok-{i}" for i in range(400))
    big_body = "".join(f"--t-{i}: {i}px;\n" for i in range(4000))
    ok_css = (
        f"{big_sel} {{\n{big_body}}}\n"
        ".card { will-change: auto; }\n"
        ".card[data-dragging] { will-change: transform; }\n"
        "@scope (.card) { :root :scope { opacity: 1; } }\n"
    )
    _write(css, ok_css)
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )

    _write(css, ok_css + ".sticky { will-change: transform; }\n")
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "permanent unscoped `will-change: transform`",
    )

    _write(css, ok_css + "@scope (.card) { :root .x { opacity: 0; } }\n")
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "dead `@scope` ancestor selector `:root .x`",
    )
    css.unlink()

  def test_css_density_budget_gate(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(fmap, fmap.read_text(encoding="utf-8") + "packages/demo/ui/\n")
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    css = self.ws / "packages/demo/ui/store.css"
    ok_css = (
        ".st-row { min-block-size: var(--imp-control-md); font-size: 11px; }\n"
        ".st-badge { block-size: 22px; }\n"
        ".st-badge-btn { min-block-size: var(--imp-touch-min); }\n"
        ".st-card .st-card-title { font-size: 0.75rem; }\n"
        "@media (any-pointer: coarse) {\n"
        "  .st-row { min-block-size: var(--imp-touch-min); }\n"
        "  @media (forced-colors: none) {\n"
        "    .st-btn { border: 8px solid transparent;"
        " background-clip: padding-box; }\n"
        "  }\n"
        "}\n"
    )
    _write(css, ok_css)
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )

    bad_cases = (
        (".st-kicker { font-size: 11px; }\n", "decorative kicker/eyebrow"),
        (
            "[data-density='compact'] .st-row { gap: 0; }\n",
            "stale `[data-density]` selector",
        ),
        (".st-card > .st-sub-card { padding: 4px; }\n", "nested card selector"),
        (".st-micro { font-size: 10px; }\n", "below the 11px `--imp-fs-2xs`"),
        (
            ".st-badge { min-block-size: var(--imp-touch-min); }\n",
            "read-only badge `.st-badge`",
        ),
        (".st-badge { block-size: 28px; }\n", "read-only badge `.st-badge`"),
        (
            ".st-row { min-block-size: var(--imp-touch-min); }\n",
            "unconditional desktop `--imp-touch-min`",
        ),
        (
            (
                ".st-btn { border-block: 6px solid transparent;"
                " background-clip: padding-box; }\n"
            ),
            "must be gated inside `@media (forced-colors: none)`",
        ),
    )
    for snippet, needle in bad_cases:
      with self.subTest(needle=needle):
        _write(css, ok_css + snippet)
        self._assert_fail(
            self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
            needle,
        )
    css.unlink()

  def test_scroll_contract_gate(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(fmap, fmap.read_text(encoding="utf-8") + "packages/demo/ui/\n")
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    css = self.ws / "packages/demo/ui/store.css"
    ok_css = (
        "@layer widgets {\n"
        "  .st-scroll { overflow-y: auto; overflow-x: hidden;"
        " overscroll-behavior: contain; }\n"
        "  .st-h { overflow-x: auto; overflow-y: hidden;"
        " overscroll-behavior-x: contain; overscroll-behavior-y: auto;"
        " touch-action: pan-x pan-y; }\n"
        "  .st-sticky-wrap { overflow-x: clip; }\n"
        "}\n"
    )
    _write(css, ok_css)
    no_node_path = self._minimal_path_without("node")
    self._assert_pass(
        self._run_doctor(
            extra_args=("--ui-only", "--skip-build-fe"),
            path_override=no_node_path,
        )
    )

    bad_cases = (
        (
            ".st-bad { overflow-y: auto; overflow-x: clip; }\n",
            "mixed `clip` and `auto|scroll`",
        ),
        (
            ".st-bad { overflow-x: auto; overflow-y: clip; }\n",
            "mixed `clip` and `auto|scroll`",
        ),
        (
            ".st-bad { overflow: clip auto; }\n",
            "mixed `clip` and `auto|scroll`",
        ),
        (
            (
                ".st-bad { overflow-y: auto; min-block-size: 100%;"
                " max-block-size: 100dvb; }\n"
            ),
            "defeats `max-block-size`/`max-height`",
        ),
        (
            ".st-bad { overflow-x: auto; overscroll-behavior: contain; }\n",
            "horizontal-only scroller traps vertical scroll",
        ),
    )
    for snippet, needle in bad_cases:
      with self.subTest(needle=snippet.strip()):
        _write(css, f"@layer widgets {{\n{snippet}}}\n")
        self._assert_fail(
            self._run_doctor(
                extra_args=("--ui-only", "--skip-build-fe"),
                path_override=no_node_path,
            ),
            needle,
        )

    # Hard-fails even in non-strict AUDIT mode (STRICT_ARCH=0).
    env = dict(os.environ)
    env.pop("NODE_BIN", None)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = no_node_path
    env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "[ui-scroll-contract]")

    # v2 #10h: requires clients/web/tests/scroll_contract.test.ts, checks invalid
    # NODE_BIN, runs live suite with IMP_SCROLL_CONTRACT_ROOT, and falls back
    # to static drawer/layer checks when node is absent from PATH.
    _write(css, ".st-unlayered { color: var(--imp-fg); }\n")
    _write(self.ws / "clients/web/theme/tokens.css", "@layer tokens {}\n")
    drawer_css = self.ws / "clients/web/components/drawer.css"
    _write(
        drawer_css,
        "@layer components { @scope (imp-drawer) {"
        " :scope > :not(.imp-drawer-edge) { flex-shrink: 0; } } }\n",
    )
    missing_res = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe"),
        path_override=no_node_path,
    )
    self._assert_fail(
        missing_res,
        "required UI scrollability contract suite"
        " `clients/web/tests/scroll_contract.test.ts` is missing",
    )
    self.assertIn("blanket `flex-shrink: 0`", missing_res.stdout)
    self.assertIn("must live in `@layer widgets`", missing_res.stdout)

    _write(css, ok_css)
    _write(
        drawer_css,
        "@layer components { @scope (imp-drawer) {"
        " .imp-drawer-head { flex-shrink: 0; } } }\n",
    )
    sc_path = self.ws / "clients/web/tests/scroll_contract.test.ts"
    _write(sc_path, "// stub scroll contract\n")
    warn_res = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe"),
        path_override=no_node_path,
    )
    self.assertNotIn("[ui-scroll-contract]", warn_res.stdout)
    self.assertIn(
        "skipping live clients/web/tests/scroll_contract.test.ts", warn_res.stderr
    )

    bad_node_res = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe"),
        extra_env={"NODE_BIN": str(self.tmp / "no-such-node")},
        path_override=no_node_path,
    )
    self._assert_fail(bad_node_res, "[ui-scroll-contract]")
    self.assertIn("explicit NODE_BIN=", bad_node_res.stdout)

    log_path = self.tmp / "scroll_node.log"
    stub_node = self.tmp / "stub_node.sh"
    _write(
        stub_node,
        (
            "#!/usr/bin/env bash\n"
            f'printf "%s|%s\\n" "${{IMP_SCROLL_CONTRACT_ROOT:-}}" "$*"'
            f' >> "{log_path}"\n'
            'if [[ "${STUB_SCROLL_FAIL:-0}" == "1" ]]; then\n'
            '  echo "AssertionError [ERR_ASSERTION]: injected scroll trap"\n'
            '  echo "}"\n'
            "  exit 1\n"
            "fi\n"
            "exit 0\n"
        ),
    )
    stub_node.chmod(0o755)
    ok_node_res = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe"),
        extra_env={"NODE_BIN": str(stub_node)},
        path_override=no_node_path,
    )
    self.assertNotIn("[ui-scroll-contract]", ok_node_res.stdout)
    logged = log_path.read_text(encoding="utf-8")
    self.assertIn(
        f"{self.ws.resolve()}|--experimental-strip-types --no-warnings"
        f" {sc_path.resolve()}",
        logged,
    )

    fail_node_res = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe"),
        extra_env={"NODE_BIN": str(stub_node), "STUB_SCROLL_FAIL": "1"},
        path_override=no_node_path,
    )
    self._assert_fail(fail_node_res, "[ui-scroll-contract]")
    self.assertIn("injected scroll trap", fail_node_res.stdout)

  def test_ui_primitive_drift_gate_and_legacy_ratchet(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/demo/ui/\npackages/swarm/ui/\npackages/workbench/ui/\n",
    )
    for plug in ("demo", "swarm", "workbench"):
      _write(
          self.ws / f"packages/{plug}/ui/tests/ok_cdp.test.ts",
          "export const s = document.createElement('select');\n"
          "export const d = document.createElement('dialog');\n"
          "window.alert('test only');\n"
          "d.setAttribute('role', 'alertdialog');\n"
          "d.style.position = 'fixed';\n"
          "d.style.transition = 'opacity 400ms ease';\n",
      )
    # Legitimate clients/web/components internals, comments, selector queries, <imp-*>
    # overlay roles, 1x1 hidden input shims, <=250ms transitions, and ambient
    # non-pane keyframe pulses must produce zero false positives.
    _write(
        self.ws / "clients/web/components/dialog.ts",
        "export function mk(doc: Document): HTMLDialogElement {\n"
        "  const d = doc.createElement('dialog');\n"
        "  d.setAttribute('role', 'alertdialog');\n"
        "  d.style.position = 'fixed';\n"
        "  return d;\n"
        "}\n",
    )
    _write(
        self.ws / "clients/web/components/dialog.css",
        ".imp-dialog { position: fixed; inset: 0; }\n",
    )
    _write(
        self.ws / "packages/demo/ui/dist/ignored.js",
        "// Code generated by tsc from packages/demo/ui/ok.ts. DO NOT EDIT.\n"
        "// @generated\n"
        "export const ok = () => window.confirm('ignored dist');\n",
    )
    _write(
        self.ws / "packages/demo/ui/dist/ignored.css",
        ".ignored-dist { position: fixed; inset: 0; }\n",
    )
    ok_ts = (
        "// <dialog open> <select> window.alert('comment') role=\"dialog\"\n"
        "/* position: fixed; transition: opacity 600ms ease; prompt('x') */\n"
        "export type Option = { readonly value: string };\n"
        "export type Dialog = { readonly open: boolean };\n"
        "export type Pair = [Array<Option>, Readonly<Dialog>];\n"
        "export interface Gate { confirm(msg: string): Promise<boolean>; }\n"
        "export const OPEN_SEL = 'dialog[open], [role=\"dialog\"], "
        "[role=\"tooltip\"]';\n"
        "export function mount(doc: Document, gate: Gate): HTMLElement {\n"
        "  const quoteRe = /['\"]/g;\n"
        "  const price = `$100`;\n"
        "  void quoteRe; void price;\n"
        "  void gate.confirm('ok');\n"
        "  const pop = doc.createElement('imp-popover');\n"
        "  pop.setAttribute('role', 'dialog');\n"
        "  const pin = doc.createElement('span');\n"
        "  pin.setAttribute('aria-hidden', 'true');\n"
        "  pin.style.position = 'fixed';\n"
        "  pin.style.inlineSize = '1px';\n"
        "  pin.style.blockSize = '1px';\n"
        "  pin.style.pointerEvents = 'none';\n"
        "  pop.style.transition = 'opacity 180ms ease 320ms';\n"
        "  return pop;\n"
        "}\n"
    )
    ok_css = (
        ".st-pane { transition: transform var(--imp-duration-normal)"
        " var(--imp-ease-standard); }\n"
        ".st-drawer { transition: transform 180ms ease-out, opacity 140ms"
        " ease-out 300ms; }\n"
        ".st-file-input { position: fixed; inset: 0 auto auto 0;"
        " inline-size: 1px; block-size: 1px; opacity: 0;"
        " pointer-events: none; }\n"
        "@keyframes st-pulse { from { opacity: 0.5; } to { opacity: 1; } }\n"
        ".st-dot { animation: st-pulse 1.4s ease-in-out infinite; }\n"
    )
    ts_path = self.ws / "packages/demo/ui/ok.ts"
    css_path = self.ws / "packages/demo/ui/store.css"
    _write(ts_path, ok_ts)
    _write(css_path, ok_css)
    for args in (
        ("--ui-only", "--skip-build-fe"),
        ("--strict", "--skip-build-fe"),
    ):
      self._assert_pass(self._run_doctor(extra_args=args))

    ts_bad_cases = (
        (
            "export const bad = (d: Document) => d.createElement('select');\n",
            "raw native `<select>`",
        ),
        (
            "export const bad = (d: Document) => d.createElement('dialog');\n",
            "raw native `<dialog>`",
        ),
        (
            "export const bad = '<dialog open>hi</dialog>';\n",
            "raw native `<dialog>`",
        ),
        (
            "export const bad = () => window.confirm('sure?');\n",
            "blocking browser modal",
        ),
        (
            "export const bad = () => window?.confirm('sure?');\n",
            "blocking browser modal",
        ),
        (
            "export const bad = () => globalThis.alert('boom');\n",
            "blocking browser modal",
        ),
        (
            "export const bad = () => prompt('name');\n",
            "blocking browser modal",
        ),
        (
            (
                "export function bad(d: Document): void {\n"
                "  const box = d.createElement('div');\n"
                "  box.setAttribute('role', 'dialog');\n"
                "}\n"
            ),
            "ad-hoc non-`<imp-*>` `role=",
        ),
        (
            (
                "export function bad(d: Document): void {\n"
                "  const box = d.createElement('div');\n"
                "  box?.setAttribute('role', 'dialog');\n"
                "}\n"
            ),
            "ad-hoc non-`<imp-*>` `role=",
        ),
        (
            (
                "export function bad(d: Document): void {\n"
                "  const box = d.createElement('div');\n"
                "  box.setAttribute('role', 'alertdialog');\n"
                "}\n"
            ),
            "ad-hoc non-`<imp-*>` `role=",
        ),
        (
            (
                "export function bad(d: Document): void {\n"
                "  const tip = d.createElement('span');\n"
                "  tip.setAttribute('role', 'tooltip');\n"
                "}\n"
            ),
            "ad-hoc non-`<imp-*>` `role=",
        ),
        (
            "export const bad = '<div role=\"tooltip\">tip</div>';\n",
            "ad-hoc non-`<imp-*>` `role=",
        ),
        (
            (
                "export function bad(d: Document): void {\n"
                "  const toastEl = d.createElement('div');\n"
                "  toastEl.style.position = 'fixed';\n"
                "}\n"
            ),
            "bespoke `position: fixed`",
        ),
        (
            (
                "export function bad(el: HTMLElement): void {\n"
                "  el.style.transition = 'transform 320ms ease-out';\n"
                "}\n"
            ),
            "> 250ms",
        ),
        (
            (
                "export function bad(el: HTMLElement, s: unknown): void {\n"
                "  presence(el, s, { maxExitMs: 360 });\n"
                "}\n"
            ),
            "> 250ms",
        ),
    )
    bad_ts = self.ws / "packages/demo/ui/drift.ts"
    for snippet, needle in ts_bad_cases:
      with self.subTest(ts_needle=needle, snippet=snippet.splitlines()[0]):
        _write(bad_ts, snippet)
        res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
        self._assert_fail(res, "[ui-primitive-drift]")
        self._assert_fail(res, needle)
    # Also fails under full --strict and non-strict AUDIT mode (STRICT_ARCH=0,
    # omitting --strict so doctor.sh does not override STRICT_ARCH back to 1).
    _write(
        bad_ts,
        "export const bad = (d: Document) => d.createElement('dialog');\n",
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--strict", "--skip-build-fe")),
        "[ui-primitive-drift]",
    )
    audit_env = dict(os.environ)
    audit_env.pop("NODE_BIN", None)
    audit_env["PYTHON3_BIN"] = self.python_bin
    audit_env["PATH"] = f"{self.stub_bin}:{audit_env.get('PATH', '')}"
    audit_env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=audit_env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "[ui-primitive-drift]")
    self.assertIn("[AUDIT]", audit_res.stdout)
    bad_ts.unlink()

    css_bad_cases = (
        (
            (
                ".st-modal { position: fixed; inset: 0;"
                " z-index: var(--imp-z-modal); }\n"
            ),
            "bespoke `position: fixed`",
        ),
        (
            (
                ".st-toast { position: fixed;"
                " inset-block-end: var(--imp-space-3); }\n"
            ),
            "bespoke `position: fixed`",
        ),
        (
            ".st-drawer { transition: transform 320ms ease-out; }\n",
            "> 250ms",
        ),
        (
            ".st-sheet { transition-duration: 0.35s; }\n",
            "> 250ms",
        ),
        (
            (
                "@keyframes st-slide { from { opacity: 0; }"
                " to { opacity: 1; } }\n"
                ".st-pane-enter { animation: st-slide 400ms ease-out; }\n"
            ),
            "> 250ms",
        ),
        (
            (
                "@keyframes st-slide { from { opacity: 0; }"
                " to { opacity: 1; } }\n"
                "@scope (.st-drawer) { :scope { animation: st-slide 400ms"
                " ease-out; } }\n"
            ),
            "> 250ms",
        ),
    )
    for snippet, needle in css_bad_cases:
      with self.subTest(css_needle=needle, snippet=snippet.splitlines()[0]):
        _write(css_path, ok_css + snippet)
        res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
        self._assert_fail(res, "[ui-primitive-drift]")
        self._assert_fail(res, needle)
    _write(css_path, ok_css)

    # Strictly downward-only legacy allowlist + stale-file fail-closed check
    # (activated when specs/visual-style.md marks the canonical UI repo).
    rx_ts = self.ws / "packages/swarm/ui/reactions.ts"
    rx_css = self.ws / "packages/swarm/ui/reactions.css"
    fb_ts = self.ws / "packages/workbench/ui/feedback.ts"
    ob_ts = self.ws / "packages/workbench/ui/omnibox.ts"
    ob_css = self.ws / "packages/workbench/ui/omnibox.css"
    _write(
        self.ws / "specs/visual-style.md",
        "---\ntitle: Visual Style\nstatus: active\n"
        "summary: Fixture visual style.\nupdated: 2026-12-22\n---\n\n"
        "# Visual Style\n",
    )
    _write(
        self.ws / "specs/README.md",
        (self.ws / "specs/README.md")
        .read_text(encoding="utf-8")
        .replace(
            "### `active`\n\n*None.*\n",
            "### `active`\n\n| Spec | Summary | Updated |\n|---|---|---|\n"
            "| [`visual-style.md`](visual-style.md) | Fixture visual style."
            " | 2026-12-22 |\n",
        ),
    )
    _write(
        fb_ts,
        "export function f(d: Document): void {\n"
        "  const bd = d.createElement('div');\n"
        "  bd.style.position = 'fixed';\n"
        "  const copy = d.createElement('div');\n"
        "  copy.style.position = 'fixed';\n"
        "}\n",
    )
    # At frozen baseline (only off-DOM feedback.ts clone cap remains): pass.
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )
    # Drained reaction/attachment picker files now fail closed on any drift.
    _write(
        rx_ts,
        "export function f(d: Document): void {\n"
        "  const picker = d.createElement('div');\n"
        "  picker.setAttribute('role', 'dialog');\n"
        "}\n",
    )
    _write(rx_css, ".swarm-rx-scrim { position: fixed; inset: 0; }\n")
    _write(
        ob_ts,
        "export function f(d: Document): void {\n"
        "  const pickerEl = d.createElement('div');\n"
        "  pickerEl.setAttribute('role', 'dialog');\n"
        "}\n",
    )
    _write(ob_css, ".imp-wb-attach-picker { position: fixed; inset: auto; }\n")
    res_drained = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res_drained, "[ui-primitive-drift]")
    for rel in (
        "packages/swarm/ui/reactions.ts",
        "packages/swarm/ui/reactions.css",
        "packages/workbench/ui/omnibox.ts",
        "packages/workbench/ui/omnibox.css",
    ):
      self._assert_fail(res_drained, rel)
    for drained in (rx_ts, rx_css, ob_ts, ob_css):
      drained.unlink()
    # Downward reduction (removing legacy drift): pass.
    _write(fb_ts, "export function f(): void {}\n")
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )
    # Upward divergence above frozen count (3 > 2): fail closed.
    _write(
        fb_ts,
        "export function f(d: Document): void {\n"
        "  const a = d.createElement('div');\n"
        "  a.style.position = 'fixed';\n"
        "  const b = d.createElement('div');\n"
        "  b.style.position = 'fixed';\n"
        "  const c = d.createElement('div');\n"
        "  c.style.position = 'fixed';\n"
        "}\n",
    )
    res_up = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res_up, "[ui-primitive-drift]")
    self._assert_fail(res_up, "exceeds frozen legacy baseline")
    # Stale allowlist entry referencing a deleted file: fail closed.
    fb_ts.unlink()
    res_stale = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res_stale, "[ui-primitive-drift]")
    self._assert_fail(res_stale, "stale legacy allowlist entry")

  def test_ui_interaction_contract_gate(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/demo/ui/\npackages/swarm/ui/\n",
    )
    # Tests, dist, and clients/web/components internals are ignored.
    _write(
        self.ws / "packages/demo/ui/tests/ok_cdp.test.ts",
        "export function t(d: Document, a: HTMLElement): void {\n"
        "  const m = d.createElement('imp-menu');\n"
        "  (m as unknown as { show(x: HTMLElement): void }).show(a);\n"
        "  a.setAttribute('aria-expanded', 'true');\n"
        "}\n",
    )
    _write(
        self.ws / "packages/swarm/ui/tests/ok_cdp.test.ts",
        "export const ok = true;\n",
    )
    _write(
        self.ws / "packages/demo/ui/dist/ignored.js",
        "// Code generated by tsc from packages/demo/ui/ok.ts. DO NOT EDIT.\n"
        "// @generated\n"
        "export const f = (d, a) => { const m = d.createElement('imp-menu');"
        " m.show(a); };\n",
    )
    # Valid patterns: declarative anchor, anchorless showAt, manual menu/popover
    # with toggle guard (including alias), manual toggle(anchor), hover popover,
    # <imp-button> trigger bound to imp-action (+ optional stopPropagation
    # click), symmetric aria-expanded, and commented-out anti-patterns.
    ok_ts = (
        "// const bad = d.createElement('imp-menu'); bad.show(a);\n"
        "/* btn.setAttribute('aria-expanded', 'true'); */\n"
        "export function mount(d: Document, btn: HTMLElement): void {\n"
        "  const decl = d.createElement('imp-menu') as ImpMenu;\n"
        "  decl.anchor = btn;\n"
        "  const ctx = d.createElement('imp-menu') as ImpMenu;\n"
        "  ctx.showAt(10, 20);\n"
        "  const m = d.createElement('imp-menu') as ImpMenu;\n"
        "  m.trigger = 'manual';\n"
        "  const rowMenu = m;\n"
        "  const openRow = (anchor: HTMLElement): void => {\n"
        "    if (rowMenu.open && rowMenu.anchor === anchor) {\n"
        "      rowMenu.hide();\n"
        "      return;\n"
        "    }\n"
        "    rowMenu.show(anchor);\n"
        "  };\n"
        "  const pop = d.createElement('imp-popover') as ImpPopover;\n"
        "  pop.setAttribute('trigger', 'manual');\n"
        "  const ib = d.createElement('imp-button') as ImpButton;\n"
        "  ib.setAttribute('aria-haspopup', 'true');\n"
        "  ib.setAttribute('aria-expanded', 'false');\n"
        "  ib.addEventListener('imp-action', () => pop.toggle(ib));\n"
        "  ib.addEventListener('click', (e) => e.stopPropagation());\n"
        "  pop.addEventListener('imp-open-change', () => {\n"
        "    ib.setAttribute('aria-expanded', pop.open ? 'true' : 'false');\n"
        "  });\n"
        "  const hov = d.createElement('imp-popover') as ImpPopover;\n"
        "  hov.trigger = 'hover';\n"
        "  hov.show(btn);\n"
        "  btn.addEventListener('click', () => openRow(btn));\n"
        "  btn.setAttribute('aria-expanded', 'true');\n"
        "  btn.setAttribute('aria-expanded', 'false');\n"
        "}\n"
    )
    ts_path = self.ws / "packages/demo/ui/ok.ts"
    _write(ts_path, ok_ts)
    for args in (
        ("--ui-only", "--skip-build-fe"),
        ("--strict", "--skip-build-fe"),
    ):
      self._assert_pass(self._run_doctor(extra_args=args))

    bad_cases = (
        (
            (
                "export function f(d: Document, a: HTMLElement): void {\n"
                "  const menu = d.createElement('imp-menu') as ImpMenu;\n"
                "  const rowMenu = menu;\n"
                "  if (rowMenu.open && rowMenu.anchor === a) { rowMenu.hide();"
                " return; }\n"
                "  rowMenu.show(a);\n"
                "}\n"
            ),
            'without `trigger="manual"`',
        ),
        (
            (
                "export function f(d: Document, a: HTMLElement): void {\n"
                "  const pop = d.createElement('imp-popover') as ImpPopover;\n"
                "  pop.anchor = a;\n"
                "  pop.show();\n"
                "}\n"
            ),
            'without `trigger="manual"`',
        ),
        (
            (
                "export function f(d: Document, b: HTMLElement): void {\n"
                "  const pop = d.createElement('imp-popover') as ImpPopover;\n"
                "  pop.trigger = 'manual';\n"
                "  b.addEventListener('click', () => { pop.show(b); });\n"
                "}\n"
            ),
            "without an `.open`",
        ),
        (
            (
                "export function f(d: Document, a: HTMLElement): void {\n"
                "  const menu = d.createElement('imp-menu') as ImpMenu;\n"
                "  menu.trigger = 'manual';\n"
                "  const openMenu = (el: HTMLElement) => { menu.show(el); };\n"
                "  openMenu(a);\n"
                "}\n"
            ),
            "without an `.open`",
        ),
        (
            (
                "export function f(d: Document): void {\n"
                "  const pop = d.createElement('imp-popover') as ImpPopover;\n"
                "  pop.trigger = 'manual';\n"
                "  const btn = d.createElement('imp-button') as ImpButton;\n"
                "  btn.setAttribute('aria-haspopup', 'true');\n"
                "  btn.addEventListener('click', () => pop.toggle(btn));\n"
                "}\n"
            ),
            "imp-action",
        ),
        (
            (
                "export function f(b: HTMLElement): void {\n"
                "  b.setAttribute('aria-expanded', 'true');\n"
                "}\n"
            ),
            "aria-expanded",
        ),
    )
    for snippet, needle in bad_cases:
      _write(ts_path, snippet)
      res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
      self._assert_fail(res, "[ui-interaction-contract]")
      self._assert_fail(res, needle)
    # Also hard-fails in non-strict AUDIT mode (STRICT_ARCH=0, no --strict).
    _write(ts_path, bad_cases[0][0])
    audit_env = dict(os.environ)
    audit_env.pop("NODE_BIN", None)
    audit_env["PYTHON3_BIN"] = self.python_bin
    audit_env["PATH"] = f"{self.stub_bin}:{audit_env.get('PATH', '')}"
    audit_env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=audit_env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "[ui-interaction-contract]")
    self.assertIn("[AUDIT]", audit_res.stdout)
    _write(ts_path, ok_ts)

    # Zero legacy baseline: formerly allowlisted swarm row-menu modules fail
    # closed on even a single missing-manual-trigger call.
    for rel in (
        "packages/swarm/ui/agent_crud.ts",
        "packages/swarm/ui/channel_crud.ts",
    ):
      p = self.ws / rel
      _write(
          p,
          "export function f(d: Document, a: HTMLElement): void {\n"
          "  const rowMenu = d.createElement('imp-menu') as ImpMenu;\n"
          "  if (rowMenu.open) { rowMenu.hide(); return; }\n"
          "  rowMenu.show(a);\n"
          "}\n",
      )
      res_zero = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
      self._assert_fail(res_zero, "[ui-interaction-contract]")
      self._assert_fail(res_zero, 'without `trigger="manual"`')
      p.unlink()

  def test_ui_decision_card_contract_gate(self) -> None:
    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/demo/ui/\npackages/swarm/ui/\npackages/flywheel/ui/\npackages/tasks/ui/\n",
    )
    for plug in ("demo", "swarm", "flywheel", "tasks"):
      _write(
          self.ws / f"packages/{plug}/ui/tests/ok_cdp.test.ts",
          "export const ok = true;\n",
      )
    ok_brief = (
        "import { setDecisionLine } from '@imp/components/decision_card.js';\n"
        "export function render(doc: Document, host: HTMLElement): void {\n"
        "  const card = doc.createElement('imp-decision-card');\n"
        "  const ln = doc.createElement('span');\n"
        "  ln.className = 'imp-decision-card-line';\n"
        "  setDecisionLine(doc, ln, 'Why:', 'Needs review');\n"
        "  const acts = doc.createElement('div');\n"
        "  acts.className = 'imp-decision-card-actions';\n"
        "  const b = doc.createElement('imp-button');\n"
        "  b.textContent = 'Reply';\n"
        "  acts.append(b);\n"
        "  card.append(ln, acts);\n"
        "  host.append(card);\n"
        "}\n"
    )
    # Detail header close × iconOnly button and [hidden] empty-line toggling
    # plus unrelated compact list rows must produce zero false positives.
    ok_detail = (
        "import { renderDecisionPacket } from"
        " '@imp/components/decision_card.js';\n"
        "const CSS = `@layer widgets {\n"
        "  .sb-root [hidden] { display: none; }\n"
        "  .imp-decision-card-line[hidden] { display: none; }\n"
        "  @media (max-width: 768px) {\n"
        "    .unrelated-compact-row .aux-badge { display: none; }\n"
        "    .imp-decision-card-line[hidden] { display: none; }\n"
        "  }\n"
        "}`;\n"
        "export function mountDetail(\n"
        "  doc: Document, head: HTMLElement,\n"
        "): void {\n"
        "  void CSS;\n"
        "  const closeB = mkBtn(doc, 'ghost', 'close', { icon: 'x', iconOnly:"
        " true });\n"
        "  head.append(closeB.btn);\n"
        "  const pkt = renderDecisionPacket(doc, { why: 'Reason' });\n"
        "  head.append(pkt);\n"
        "}\n"
        "declare function mkBtn(d: Document, v: string, a: string, o:"
        " Record<string, unknown>): { btn: HTMLElement };\n"
    )
    # Flywheel and Tasks both adopt @imp/components/decision_card (zero legacy
    # exemptions); still-used imp-tasks-decision-question/meta,
    # imp-tasks-triage-key, and unrelated header rows in separate blocks with
    # iconOnly close buttons produce zero false positives.
    ok_fw = (
        "import { setDecisionLine } from '@imp/components/decision_card';\n"
        "export function renderFw(doc: Document, el: HTMLElement): void {\n"
        "  setDecisionLine(doc, el, 'Fix:', 'Apply patch');\n"
        "  const attActions = doc.createElement('div');\n"
        "  attActions.className = 'fw-row-actions';\n"
        "  const btn = doc.createElement('button');\n"
        "  btn.textContent = 'Accept';\n"
        "  attActions.append(btn);\n"
        "}\n"
        "export function renderDrawerHeader(doc: Document): HTMLElement {\n"
        "  const attActions = doc.createElement('div');\n"
        "  const closeBtn = mkBtn(doc, { icon: 'x', iconOnly: true });\n"
        "  attActions.append(closeBtn.btn);\n"
        "  return attActions;\n"
        "}\n"
        "declare function mkBtn(d: Document, o: Record<string, unknown>):"
        " { btn: HTMLElement };\n"
    )
    ok_tasks = (
        "import { renderDecisionPacket } from"
        " '@imp/components/decision_card';\n"
        "export function renderTasks(\n"
        "  doc: Document, host: HTMLElement,\n"
        "): void {\n"
        "  const q = doc.createElement('div');\n"
        "  q.className = 'imp-tasks-decision-question';\n"
        "  const m = doc.createElement('div');\n"
        "  m.className = 'imp-tasks-decision-meta';\n"
        "  const k = doc.createElement('span');\n"
        "  k.className = 'imp-tasks-triage-key';\n"
        "  const triageActions = doc.createElement('div');\n"
        "  triageActions.className = 'imp-tasks-triage-actions';\n"
        "  const b = doc.createElement('imp-button');\n"
        "  b.textContent = 'Accept';\n"
        "  triageActions.append(b);\n"
        "  host.append(renderDecisionPacket(doc, { why: 'Blocked' }), q, m, k,"
        " triageActions);\n"
        "}\n"
    )
    brief_p = self.ws / "packages/swarm/ui/brief.ts"
    detail_p = self.ws / "packages/swarm/ui/brief_detail.ts"
    fw_p = self.ws / "packages/flywheel/ui/flywheel_render.ts"
    tasks_p = self.ws / "packages/tasks/ui/index.ts"
    fw_css = self.ws / "packages/flywheel/ui/flywheel.css"
    tasks_css = self.ws / "packages/tasks/ui/tasks.css"
    other_css = self.ws / "packages/demo/ui/store.css"
    other_ts = self.ws / "packages/demo/ui/other.ts"
    _write(brief_p, ok_brief)
    _write(detail_p, ok_detail)
    _write(fw_p, ok_fw)
    _write(tasks_p, ok_tasks)
    _write(fw_css, "")
    _write(tasks_css, "")
    _write(
        other_css,
        "@media (max-width: 768px) {\n"
        "  .compact-list-meta { display: none; }\n"
        "  .imp-decision-card-line[hidden] { display: none; }\n"
        "  .fw-attention-detail[hidden] { display: none; }\n"
        "}\n",
    )
    _write(other_ts, "export const ok = 1;\n")
    for args in (
        ("--ui-only", "--skip-build-fe"),
        ("--strict", "--skip-build-fe"),
    ):
      self._assert_pass(self._run_doctor(extra_args=args))

    # 1. Mobile @media display:none on .imp-decision-card-line, Flywheel, and
    # Tasks context lines fails.
    _write(
        other_css,
        "@media (max-width: 768px) {\n"
        "  .imp-decision-card-line { display: none; }\n"
        "}\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, ".imp-decision-card-line")
    _write(other_css, "")

    _write(
        fw_css,
        "@media (max-width: 768px) {\n"
        "  .fw-attention-detail { display: none; }\n"
        "}\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, ".fw-attention-detail")
    _write(fw_css, "")

    _write(
        tasks_css,
        "@media (max-width: 768px) {\n"
        "  .imp-tasks-triage-why { display: none; }\n"
        "}\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, ".imp-tasks-triage-why")
    _write(tasks_css, "")

    # 2. Inline CSS template hiding .sb-main [data-part='subtitle'] on mobile.
    _write(
        detail_p,
        ok_detail.replace(
            ".unrelated-compact-row .aux-badge { display: none; }",
            ".sb-main [data-part='subtitle'] { display: none; }",
        ),
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "[data-part='subtitle']")
    _write(detail_p, ok_detail)

    # 3. Unlabeled iconOnly buttons in Brief, Flywheel, and Tasks
    # decision/triage action bars fail.
    _write(
        brief_p,
        ok_brief.replace(
            "  const b = doc.createElement('imp-button');\n"
            "  b.textContent = 'Reply';\n"
            "  acts.append(b);\n",
            "  const snz = mkBtn(doc, 'ghost', 'snooze', { icon: 'hourglass',"
            " iconOnly: true });\n"
            "  acts.append(snz.btn);\n",
        ),
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "iconOnly")
    _write(brief_p, ok_brief)

    _write(
        fw_p,
        ok_fw.replace(
            "  const btn = doc.createElement('button');\n"
            "  btn.textContent = 'Accept';\n"
            "  attActions.append(btn);\n",
            "  const snz = mkBtn(doc, { icon: 'hourglass', iconOnly: true });\n"
            "  attActions.append(snz.btn);\n",
        ),
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "iconOnly")
    _write(fw_p, ok_fw)

    _write(
        tasks_p,
        ok_tasks.replace(
            "  triageActions.append(b);\n",
            "  b.setAttribute('icon-only', '');\n"
            "  triageActions.append(b);\n",
        ),
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "iconOnly")
    _write(tasks_p, ok_tasks)

    # 4. Bespoke setLabeledLine and retired Brief/Flywheel/Tasks tokens fail.
    _write(
        other_ts,
        "function setLabeledLine(el: HTMLElement): void { el.hidden = true; }\n"
        "export const bad = setLabeledLine;\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "bespoke `setLabeledLine`")
    _write(other_ts, "export const ok = 1;\n")

    _write(
        brief_p,
        ok_brief + "export const legacy = '.sb-main';\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, ".sb-main")
    _write(brief_p, ok_brief)

    _write(
        fw_p,
        ok_fw + "export const legacyKey = 'fw-att-k';\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "fw-att-k")
    _write(fw_p, ok_fw)

    _write(
        tasks_p,
        ok_tasks + "export const legacyPkt = 'imp-tasks-decision-packet';\n",
    )
    res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    self._assert_fail(res, "[ui-decision-card-contract]")
    self._assert_fail(res, "imp-tasks-decision-packet")
    _write(tasks_p, ok_tasks)

  def test_crate_inventory_dead_paths_and_generated_parity(self) -> None:
    orig_arch = (self.ws / "ARCHITECTURE.md").read_text(encoding="utf-8")
    _write(
        self.ws / "ARCHITECTURE.md",
        orig_arch + "-   `packages/ghost/` (`impromptu_ghost`): Stale.\n",
    )
    self._assert_fail(
        self._run_doctor(), "stale crate inventory entry `packages/ghost/`"
    )
    _write(
        self.ws / "ARCHITECTURE.md",
        orig_arch.replace(
            "-   `state/store/` (`impromptu_store`): Store.\n", ""
        ),
    )
    self._assert_fail(
        self._run_doctor(), "missing workspace crate `state/store/`"
    )
    _write(self.ws / "ARCHITECTURE.md", orig_arch)

    orig_prm = (self.ws / "packages/README.md").read_text(encoding="utf-8")
    _write(
        self.ws / "packages/README.md",
        orig_prm + "-   **`ghost`** (`packages/ghost/`): Stale.\n",
    )
    self._assert_fail(self._run_doctor(), "stale plugin crate `packages/ghost/`")
    _write(
        self.ws / "packages/demo/Cargo.toml",
        '[package]\nname = "impromptu_demo"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(self.ws / "packages/demo/src/lib.rs", "pub fn demo() {}\n")
    _write(
        self.ws / "packages/demo/tests/d_test.rs",
        "#[test]\nfn demo_ok() {}\n",
    )
    _write(self.ws / "packages/demo/README.md", "# demo\n")
    _write(
        self.ws / "packages/README.md",
        orig_prm + "Mentions packages/demo/ in prose only.\n",
    )
    self._assert_fail(
        self._run_doctor(), "missing plugin crate `packages/demo/`"
    )
    shutil.rmtree(self.ws / "packages/demo")
    ratchet_p = self.ws / "tools/verify/arch_ratchet.toml"
    _write(ratchet_p, "[ratchet]\n")
    for old_name, new_rel in (
        ("store", "state/store"),
        ("store_http", "state/http"),
        ("postgres_store", "state/postgres"),
    ):
      old_dir = self.ws / f"packages/{old_name}"
      old_dir.mkdir(parents=True)
      self._assert_fail(
          self._run_doctor(),
          f"retired packages/{old_name}/ directory exists; relocate into"
          f" {new_rel}/",
      )
      old_dir.rmdir()
    ratchet_p.unlink()
    _write(self.ws / "packages/README.md", orig_prm + "\nUses 4 primitives.\n")
    self._assert_fail(self._run_doctor(), "stale kernel claim")
    _write(self.ws / "packages/README.md", orig_prm)

    _write(
        self.ws / "state/store/src/lib.rs",
        "// See host/src/plugin/manifest\npub fn store_ok() {}\n",
    )
    self._assert_fail(
        self._run_doctor(), "dead reference to deleted `host/src/`"
    )
    _write(
        self.ws / "state/store/src/lib.rs",
        "// See todo/OLD.md\npub fn store_ok() {}\n",
    )
    self._assert_fail(
        self._run_doctor(), "reference to retired path `todo/OLD.md`"
    )
    _write(
        self.ws / "state/store/src/lib.rs",
        "// See specs/nope.md\npub fn store_ok() {}\n",
    )
    self._assert_fail(
        self._run_doctor(), "broken spec reference `specs/nope.md`"
    )
    _write(self.ws / "state/store/src/lib.rs", "pub fn store_ok() {}\n")

    _write(
        self.ws / "README.md",
        "# Fixture\nSee `state/store/src/missing.rs`.\n",
    )
    self._assert_fail(self._run_doctor(), "does not exist on disk")
    _write(self.ws / "README.md", "# Fixture\nSee [bad](missing.md).\n")
    self._assert_fail(self._run_doctor(), "broken markdown link `missing.md`")
    _write(self.ws / "README.md", "# Fixture\nSee `specs/README.md`.\n")

    # D6: duplicate llms.txt, budget, SameSite, and UI skill count drift.
    _write(self.ws / "clients/web/llms.txt", "duplicate\n")
    self._assert_fail(
        self._run_doctor(), "duplicate `llms.txt` outside `clients/web/dist/`"
    )
    (self.ws / "clients/web/llms.txt").unlink()

    _write(
        self.ws / "specs/sample.md",
        (self.ws / "specs/sample.md").read_text()
        + "CORE_TOTAL_BUDGET_GZ = 104 KiB\n"
        + "CORE_MAIN_THREAD_BUDGET_GZ = 108 KiB\n",
    )
    budget_res = self._run_doctor()
    self._assert_fail(budget_res, "CORE_TOTAL_BUDGET_GZ = 104 KiB")
    self._assert_fail(budget_res, "CORE_MAIN_THREAD_BUDGET_GZ = 108 KiB")

    _write(
        self.ws / "clients/web/src/auth.rs",
        'pub const COOKIE: &str = "HttpOnly; SameSite=Lax";\n',
    )
    _write(self.ws / "clients/web/SPEC.md", "# UI Spec\n`SameSite=Strict; HttpOnly`\n")
    self._assert_fail(self._run_doctor(), "cookie SameSite=")

    _write(
        self.ws / "clients/web/skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: A.\n---\n",
    )
    _write(
        self.ws / "clients/web/skills/beta/SKILL.md",
        "---\nname: beta\ndescription: B.\n---\n",
    )
    _write(
        self.ws / "skills/README.md",
        "# Skills\nSee the 1 bundled UI skills (`alpha`).\n",
    )
    res = self._run_doctor()
    self._assert_fail(res, "claims 1 bundled UI skills, expected 2")
    self._assert_fail(res, "missing bundled UI skill `beta`")

  def test_bundled_ui_skill_utf8_byte_cap(self) -> None:
    """#11i enforces strict < 12,000 raw UTF-8 bytes on bundled UI skills."""
    fm = "---\nname: brand-new\ndescription: Newly added bundled skill.\n---\n"
    fm_len = len(fm.encode("utf-8"))
    skill_md = self.ws / "clients/web/skills/brand-new/SKILL.md"
    # Non-bundled references/*.md may exceed 12,000 B without tripping #11i.
    _write(self.ws / "clients/web/skills/brand-new/references/deep.md", "r" * 13_000)

    # 11,999 raw UTF-8 bytes (including YAML frontmatter) passes in --ui-only
    # and full modes.
    ok_body = "a" * (11_999 - fm_len - 1) + "\n"
    _write(skill_md, fm + ok_body)
    self.assertEqual(len(skill_md.read_bytes()), 11_999)
    self._assert_pass(self._run_doctor(extra_args=("--ui-only",)))
    self._assert_pass(self._run_doctor())

    # Exactly 12,000 raw bytes fails strictly even when post-frontmatter body
    # alone is < 12,000 B, in both --ui-only and full modes.
    exact_body = "a" * (12_000 - fm_len - 1) + "\n"
    self.assertLess(len(exact_body.encode("utf-8")), 12_000)
    _write(skill_md, fm + exact_body)
    self.assertEqual(len(skill_md.read_bytes()), 12_000)
    for extra in (("--ui-only",), ()):
      res = self._run_doctor(extra_args=extra)
      self._assert_fail(res, "[ui-skills-inventory-sync]")
      self._assert_fail(
          res,
          "clients/web/skills/brand-new/SKILL.md: bundled UI skill is 12000 UTF-8"
          " bytes",
      )
      self._assert_fail(res, "must be < 12000 B")

    # Hard-fails even in non-strict AUDIT mode (STRICT_ARCH=0, no --strict).
    env = dict(os.environ)
    env.pop("NODE_BIN", None)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "[ui-skills-inventory-sync]")
    self._assert_fail(audit_res, "12000 UTF-8 bytes")

    # Multibyte UTF-8: strictly < 12,000 code points, >= 12,000 raw bytes.
    dashes = "\u2014" * 4_000  # 4,000 chars, 12,000 UTF-8 bytes
    mb_text = fm + dashes
    self.assertLess(len(mb_text), 12_000)
    _write(skill_md, mb_text)
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        f"bundled UI skill is {fm_len + 12_000} UTF-8 bytes",
    )

    # Raw CRLF bytes are not normalized away (matches Rust include_str!).
    crlf_raw = (
        fm.encode("utf-8") + b"a" * (12_000 - fm_len - 20) + b"\r\n" * 10
    )
    self.assertEqual(len(crlf_raw), 12_000)
    self.assertLess(len(crlf_raw.replace(b"\r\n", b"\n")), 12_000)
    skill_md.write_bytes(crlf_raw)
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "bundled UI skill is 12000 UTF-8 bytes",
    )

    # Empty (0 B) and invalid UTF-8 fail cleanly under --ui-only.
    skill_md.write_bytes(b"")
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "bundled UI skill is empty (0 B)",
    )
    skill_md.write_bytes(b"---\nname: brand-new\n---\n\xff\xfe")
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "bundled UI skill is not valid UTF-8",
    )

    # Skills compiled in via include_str!("../skills/...") in api_skills.rs are
    # also discovered and capped even outside the flat */SKILL.md glob.
    _write(skill_md, fm + "ok\n")
    nested = self.ws / "clients/web/skills/nested/extra/SKILL.md"
    _write(nested, fm + exact_body)
    _write(
        self.ws / "clients/web/src/api_skills.rs",
        (
            "const EXTRA: &str ="
            ' include_str!("../skills/nested/extra/SKILL.md");\n'
        ),
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "clients/web/skills/nested/extra/SKILL.md: bundled UI skill is 12000 UTF-8"
        " bytes",
    )

  def test_disk_only_ui_skill_exempt_from_bundling(self) -> None:
    """#11i keeps DISK_ONLY_UI_SKILLS out of BUNDLED_UI_SKILLS but indexed."""
    _write(
        self.ws / "clients/web/skills/alpha/SKILL.md",
        "---\nname: alpha\ndescription: A.\n---\n",
    )
    _write(
        self.ws / "clients/web/skills/design-ui/SKILL.md",
        "---\nname: design-ui\ndescription: Design UI.\n---\n",
    )
    _write(
        self.ws / "clients/web/skills/design-ui/references/purposes/example.md",
        "# Example\n",
    )
    _write(
        self.ws / "clients/web/src/api_skills.rs",
        'const BUNDLED: &[&str] = &["clients/web/skills/alpha/SKILL.md"];\n',
    )
    _write(
        self.ws / "skills/README.md",
        "# Skills\nSee the 1 bundled UI skills (`alpha`).\n",
    )
    _write(self.ws / "clients/web/README.md", "# UI\n`alpha`\n")
    missing = self._run_doctor(extra_args=("--ui-only",))
    self._assert_fail(missing, "missing disk-only UI skill `design-ui`")
    self.assertNotIn(
        "claims 1 bundled UI skills", missing.stdout + missing.stderr
    )

    _write(
        self.ws / "skills/README.md",
        "# Skills\nSee the 1 bundled UI skill (`alpha`) plus `design-ui`.\n",
    )
    _write(self.ws / "clients/web/README.md", "# UI\n`alpha`, `design-ui`\n")
    # #[cfg(test)] refs to retired/disk-only paths must not false-positive.
    _write(
        self.ws / "clients/web/src/api_skills.rs",
        (
            'const BUNDLED: &[&str] = &["clients/web/skills/alpha/SKILL.md"];\n'
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    const OLD: &str = "clients/web/skills/ui-craft/SKILL.md";\n'
            "}\n"
        ),
    )
    self._assert_pass(self._run_doctor(extra_args=("--ui-only",)))

    # Ungated BUNDLED_UI_SKILLS check catches missing registration and
    # string-literal registration of disk-only skills without legacy files.
    _write(
        self.ws / "clients/web/src/api_skills.rs",
        'const BUNDLED: &[&str] = &["clients/web/skills/design-ui/SKILL.md"];\n',
    )
    reg_res = self._run_doctor(extra_args=("--ui-only",))
    self._assert_fail(
        reg_res,
        "shipped UI skill `clients/web/skills/alpha/SKILL.md` is not registered in"
        " BUNDLED_UI_SKILLS",
    )
    self._assert_fail(
        reg_res,
        "disk-only UI skill `clients/web/skills/design-ui/SKILL.md` must not be"
        " compiled into clients/web/src/api_skills.rs",
    )

    _write(
        self.ws / "clients/web/src/api_skills.rs",
        (
            'const BUNDLED: &[&str] = &["clients/web/skills/alpha/SKILL.md"];\n'
            'const BAD: &str = include_str!("../skills/design-ui/SKILL.md");\n'
        ),
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "disk-only UI skill `clients/web/skills/design-ui/SKILL.md` must not be"
        " compiled into clients/web/src/api_skills.rs",
    )

  def test_ui_skills_cem_parity_and_reverse_dead_token_gate(self) -> None:
    """#11i checks 1:1 CEM/helper parity, retired skills, and dead v1 tokens."""
    _write(
        self.ws / "clients/web/theme/tokens.css",
        (
            "@property --imp-radius-outer { syntax: '*'; inherits: false; }\n"
            ":root { --imp-bg: #fff; --imp-accent-fg: #000; }\n"
        ),
    )
    _write(
        self.ws / "clients/web/dist/custom-elements.json",
        json.dumps({
            "schemaVersion": "2.1.0",
            "modules": [
                {
                    "path": "ui/components/button.js",
                    "declarations": [{"tagName": "imp-button"}],
                },
                {
                    "path": "ui/components/badge.js",
                    "declarations": [{"tagName": "imp-badge"}],
                },
            ],
        }),
    )
    _write(self.ws / "clients/web/components/row_helpers.ts", "export const ok = 1;\n")
    _write(
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md",
        "# Feature Map\nclients/web/theme/ clients/web/core/ clients/web/components/ clients/web/static/ clients/web/skills/"
        " row_helpers.ts\n",
    )
    _write(
        self.ws / "clients/web/skills/design-ui/SKILL.md",
        "---\nname: design-ui\ndescription: Design UI.\n---\n"
        "Use `--imp-bg`, `--imp-radius-outer`, and `<imp-button>`.\n",
    )
    guide = self.ws / "clients/web/skills/design-ui/references/components/core.md"
    _write(
        guide,
        (
            "| Component | Use |\n| --- | --- |\n"
            "| `<imp-button>` | Actions |\n"
            "| `<imp-badge>` | Status |\n\n"
            "Helper: `row_helpers.ts`.\n\n"
            "<!-- legacy-token-examples -->\n"
            "| `--imp-on-accent` `createFeed` `data-theme=\"dark\"` |"
            " `--imp-accent-fg` |\n"
            "<!-- /legacy-token-examples -->\n"
        ),
    )
    clean = self._run_doctor(extra_args=("--ui-only",))
    self.assertNotIn(
        "[ui-skills-inventory-sync]", clean.stdout + clean.stderr
    )

    # Missing CEM tag, duplicate row, missing helper, dead tokens/tags/symbols,
    # internal linter directive, unclosed fence, and resurrected retired skill.
    lint_dir = "disable" + "Finding"
    _write(
        guide,
        (
            f"<!-- {lint_dir}(LINE_OVER_80) -->\n"
            "| Component | Use |\n| --- | --- |\n"
            "| `<imp-button>` | Actions |\n"
            "| `<imp-button>` | Dup |\n"
            "Bad `color:\nvar(--imp-on-accent)` and `--imp-{ok,bad}-soft`"
            " and `<imp-card>` and `createFeed` and `data-theme=\"dark\"`.\n"
            "<!-- legacy-token-examples -->\n"
            "| `--imp-hairline` | `--imp-bg` |\n"
        ),
    )
    _write(
        self.ws / "clients/web/skills/ui-craft/SKILL.md",
        "---\nname: ui-craft\ndescription: Retired.\n---\n",
    )
    bad = self._run_doctor(extra_args=("--ui-only", "--verbose"))
    for needle in (
        "CEM component `<imp-badge>` missing table row",
        "duplicate component guide table row for `<imp-button>`",
        "non-CEM helper module `clients/web/components/row_helpers.ts` missing",
        "unknown `--imp-*` token `--imp-on-accent`",
        "unknown `--imp-*` token `--imp-bad-soft`",
        "unknown `<imp-card>` tag absent from custom-elements.json",
        "dead v1 UI symbol `createFeed`",
        'dead v1 UI symbol `data-theme="dark"`',
        f"forbidden internal linter directive `{lint_dir}`",
        "unclosed `<!-- legacy-token-examples -->` fence",
        "retired UI skill consolidated",
    ):
      self._assert_fail(bad, needle)

  def test_mobile_boundary_no_npm_and_no_cdn(self) -> None:
    _write(self.ws / "clients/mobile/src/ok.ts", "export const ok = true;\n")
    self._assert_pass(self._run_doctor())

    _write(self.ws / "clients/mobile/package.json", "{}\n")
    self._assert_fail(self._run_doctor(), "[dep-budget]")
    (self.ws / "clients/mobile/package.json").unlink()

    _write(
        self.ws / "clients/mobile/src/cdn.ts",
        "import x from 'https://cdn.example.com/x.js';\nexport { x };\n",
    )
    self._assert_fail(self._run_doctor(), "[bundle-and-supply-chain]")
    (self.ws / "clients/mobile/src/cdn.ts").unlink()

    for rel, body in (
        (
            "clients/web/core/leak.ts",
            "import { ok } from '../../clients/mobile/src/ok';\nexport { ok };\n",
        ),
        (
            "packages/demo/ui/leak.ts",
            "import { ok } from '../../../clients/mobile/src/ok';\nexport { ok };\n",
        ),
        (
            "core/src/leak.rs",
            'pub const X: &str = include_str!("../../clients/mobile/src/ok.ts");\n',
        ),
        ("imp/src/leak.rs", "use impromptu_mobile::boot;\n"),
    ):
      p = self.ws / rel
      _write(p, body)
      self._assert_fail(self._run_doctor(), "[mobile-boundary]")
      p.unlink()

  def test_push_relay_boundary_and_standalone_workspace(self) -> None:
    _write(
        self.ws / "clients/mobile/push-relay/Cargo.toml",
        (
            "[package]\n"
            'name = "impromptu_push_relay"\n'
            'version = "0.0.1"\n'
            'edition = "2021"\n\n'
            "[lints]\n"
            "workspace = true\n\n"
            "[workspace]\n"
            'resolver = "2"\n\n'
            "[workspace.lints.rust]\n"
            'unsafe_op_in_unsafe_fn = "deny"\n\n'
            "[workspace.lints.clippy]\n"
            'todo = "deny"\n\n'
            "[workspace.dependencies]\n"
            'serde = "1"\n\n'
            "[dependencies]\n"
            "serde.workspace = true\n"
        ),
    )
    _write(
        self.ws / "clients/mobile/push-relay/src/lib.rs",
        "pub const OK: bool = true;\n",
    )
    _write(
        self.ws / "clients/mobile/push-relay/src/bin/ok.rs",
        'pub const DOC: &str = include_str!("../../README.md");\n',
    )
    _write(self.ws / "clients/mobile/push-relay/README.md", "# Push Relay\n")
    pr_build = self.ws / "clients/mobile/push-relay/BUILD"
    _write(
        pr_build,
        (
            "package(default_visibility ="
            ' ["//example/impromptu/clients/mobile/push-relay:__subpackages__"])\n'
        ),
    )
    self._assert_pass(self._run_doctor())
    pr_build.unlink()

    for rel, body in (
        (
            "clients/web/core/leak.ts",
            (
                "import { x } from '../../clients/mobile/push-relay/src/lib';\n"
                "export { x };\n"
            ),
        ),
        (
            "core/src/leak.rs",
            (
                "pub const X: &str ="
                ' include_str!("../../clients/mobile/push-relay/src/lib.rs");\n'
            ),
        ),
        ("imp/src/leak.rs", "use impromptu_push_relay::OK;\n"),
        (
            "state/store/src/leak.rs",
            "pub fn f() -> bool { impromptu_push_relay::OK }\n",
        ),
        (
            "clients/web/BUILD",
            (
                'deps = ["//example/impromptu/clients/mobile/push-relay:'
                'impromptu_push_relay"]\n'
            ),
        ),
        (
            "clients/web/BUILD",
            'deps = ["//example/impromptu/clients/mobile/push-relay"]\n',
        ),
        (
            "clients/mobile/push-relay/src/leak.rs",
            'pub const X: &str = include_str!("../../../../core/src/lib.rs");\n',
        ),
        (
            "clients/mobile/push-relay/src/leak.rs",
            '#[path = "../../../../core/src/lib.rs"]\nmod core_leak;\n',
        ),
        (
            "clients/mobile/push-relay/src/leak.rs",
            'pub const X: &str = include_str!("../../rust/src/lib.rs");\n',
        ),
    ):
      p = self.ws / rel
      _write(p, body)
      self._assert_fail(self._run_doctor(), "[push-relay-boundary]")
      p.unlink()

    root_cargo = self.ws / "Cargo.toml"
    orig_root = root_cargo.read_text(encoding="utf-8")
    for bad_member in ("clients/mobile/push-relay", "clients/mobile/*"):
      _write(
          root_cargo,
          orig_root.replace('"core",', f'"core",\n    "{bad_member}",', 1),
      )
      self._assert_fail(self._run_doctor(), "[push-relay-boundary]")
    _write(root_cargo, orig_root)

    store_cargo = self.ws / "state/store/Cargo.toml"
    orig_store = store_cargo.read_text(encoding="utf-8")
    _write(
        store_cargo,
        orig_store
        + '\nimpromptu_push_relay = { path = "../../clients/mobile/push-relay" }\n',
    )
    self._assert_fail(self._run_doctor(), "[push-relay-boundary]")
    _write(store_cargo, orig_store)

    for bad_dep in (
        "//example/impromptu/core:impromptu_core",
        "//example/impromptu/imp",
        "//example/impromptu/mobile",
        "//example/impromptu/clients/mobile/rust:impromptu_mobile",
        "//example/impromptu/clients/mobile/push-relay-other:x",
        "../rust/src/lib.rs",
    ):
      _write(pr_build, f'deps = ["{bad_dep}"]\n')
      self._assert_fail(self._run_doctor(), "[push-relay-boundary]")
      pr_build.unlink()

    # clients/mobile/push-relay must not depend back on workspace crates, use
    # git/wildcard sources, use target-scoped path deps, or omit its standalone
    # [workspace].
    _write(
        self.ws / "clients/mobile/push-relay/Cargo.toml",
        (
            "[package]\n"
            'name = "impromptu_push_relay"\n'
            'version = "0.0.1"\n'
            'edition = "2021"\n\n'
            "[workspace]\n"
            'resolver = "2"\n\n'
            "[workspace.dependencies]\n"
            'impromptu_core = { path = "../../../core" }\n'
            'serde = "*"\n'
            'tokio = { git = "https://example.com/tokio.git" }\n'
            'rogue = "1"\n\n'
            "[target.'cfg(unix)'.dependencies]\n"
            'unix_core = { path = "../../../core" }\n'
        ),
    )
    res_bad = self._run_doctor(extra_args=("--verbose",))
    self._assert_fail(res_bad, "[push-relay-boundary]")
    self._assert_fail(res_bad, "rogue")
    self._assert_fail(res_bad, "`git` source")
    self._assert_fail(res_bad, "unix_core")

    _write(
        self.ws / "clients/mobile/push-relay/Cargo.toml",
        (
            "[package]\n"
            'name = "impromptu_push_relay"\n'
            'version = "0.0.1"\n'
            'edition = "2021"\n'
        ),
    )
    self._assert_fail(self._run_doctor(), "[push-relay-boundary]")

  def test_coordination_axiom_commit_before_ratchet(self) -> None:
    # Subtraction is always rewarded: 0 hooks or a strict subset of approved
    # hooks (e.g. after removing goal_sync / channel_policy) passes cleanly.
    _write(
        self.ws / "state/store/src/policy.rs",
        (
            '// Func::on("comment", ["store.commit.before"], h)\n'
            "pub fn reg(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("protected_writes", '
            '["store.commit.before"], h));\n'
            "}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn ok(ctx: &mut Context) {\n"
            '        ctx.func(Func::on("t", [EVENT_STORE_COMMIT_BEFORE], h));\n'
            "    }\n"
            "}\n"
        ),
    )
    self._assert_pass(self._run_doctor())

    # Adding a second before-commit hook even in an approved file fails.
    _write(
        self.ws / "state/store/src/policy.rs",
        (
            "pub fn reg(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("protected_writes", '
            '["store.commit.before"], h));\n'
            '    ctx.func(Func::on("extra", [EVENT_STORE_COMMIT_BEFORE], h));\n'
            "}\n"
        ),
    )
    self._assert_fail(self._run_doctor(), "[commit-before-ratchet]")
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")
    cb_findings, cb_count = pg.scan_commit_before_hooks_with_stats(
        self.ws, [self.ws / "state", self.ws / "packages"]
    )
    self.assertEqual(cb_count, 2)
    self.assertEqual(
        cb_findings,
        pg.scan_commit_before_hooks(
            self.ws, [self.ws / "state", self.ws / "packages"]
        ),
    )
    self.assertEqual(
        cb_count,
        len(
            pg.collect_commit_before_hooks(
                self.ws, [self.ws / "state", self.ws / "packages"]
            )[0]
        ),
    )

    # Adding a subprocess inside a before-commit gate module fails (Axiom 2).
    _write(
        self.ws / "state/store/src/policy.rs",
        (
            "pub fn reg(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("protected_writes", '
            '["store.commit.before"], h));\n'
            '    let _ = std::process::Command::new("git");\n'
            "}\n"
        ),
    )
    self._assert_fail(self._run_doctor(), "[commit-before-ratchet]")
    (self.ws / "state/store/src/policy.rs").unlink()

    # Unapproved new before-commit hook (direct, const alias, wildcard) fails.
    for body in (
        (
            "pub fn bad(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("rogue", [EVENT_STORE_COMMIT_BEFORE], h));\n'
            "}\n"
        ),
        (
            'const HOOK_TOPIC: &str = "store.commit.before";\n'
            "pub fn bad(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("alias_rogue", [HOOK_TOPIC], h));\n'
            "}\n"
        ),
        (
            "pub fn bad(ctx: &mut Context) {\n"
            '    ctx.func(Func::on("wild_rogue", ["store.commit.*"], h));\n'
            "}\n"
        ),
        (
            "pub fn bad() -> CallbackSpec {\n"
            "    CallbackSpec { pattern: EVENT_STORE_COMMIT_BEFORE.into(), "
            "mode: Blocking }\n"
            "}\n"
        ),
    ):
      p = self.ws / "state/store/src/rogue_gate.rs"
      _write(p, body)
      self._assert_fail(self._run_doctor(), "[commit-before-ratchet]")
      p.unlink()

    # Observe-only wildcard callback in plugin.toml is allowed, while a new
    # blocking `store.commit.before` callback or group is rejected.
    _write(
        self.ws / "state/store/plugin.toml",
        (
            'name = "store"\nversion = "0.1.0"\nrpc_version = 1\n'
            '[[callbacks]]\npattern = "*"\nmode = "observe"\n'
            'delivery = "reliable"\n'
        ),
    )
    self._assert_pass(self._run_doctor())

    _write(
        self.ws / "state/store/plugin.toml",
        (
            'name = "store"\nversion = "0.1.0"\nrpc_version = 1\n'
            '[[callbacks]]\npattern = "store.commit.before"\n'
            'mode = "blocking"\nstate = "read"\n'
        ),
    )
    self._assert_fail(self._run_doctor(), "[commit-before-ratchet]")
    (self.ws / "state/store/plugin.toml").unlink()

  def test_coordination_axiom_typed_edge_writes_vs_read_compat(self) -> None:
    # Read-compat constants, match arms, DeleteEdge cleanups, message body
    # `"reply_to"` fields, canonical `"replies_to"` writes, and #[cfg(test)]
    # fixtures all pass with zero false positives.
    orig_store_lib = (self.ws / "state/store/src/lib.rs").read_text()
    _write(
        self.ws / "state/store/src/lib.rs",
        (
            'const LEGACY_READ_REPLY_TO: &str = "reply_to";\n'
            "const REPLY_READ_KINDS: &[&str] = "
            '&["", "reply_to", "replies_to"];\n'
            "pub fn is_reply(kind: &str) -> bool {\n"
            '    matches!(kind, "" | "reply_to" | "replies_to") '
            "|| kind == LEGACY_READ_REPLY_TO\n"
            "}\n"
            "pub fn write_ok(store: &Store, c: &Caller, h: &Handle) {\n"
            "    let _ = REPLY_READ_KINDS;\n"
            '    let _ = json!({ "reply_to": "m-1" });\n'
            '    let _ = CommitOp::DeleteEdge { actor: "a".into(), '
            'src: "s".into(), dst: h.clone(), '
            'kind: Some("reply_to".into()) };\n'
            '    let _ = CommitOp::PutEdge { actor: "a".into(), '
            'src: "s,1".into(), dst: h.clone(), '
            'kind: Some("replies_to".into()) };\n'
            '    let _ = store.edge_put_kind(c, "s", h, "depends_on");\n'
            "}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    fn legacy_fixture(store: &Store, c: &Caller, h: &Handle) {\n"
            '        let _ = CommitOp::PutEdge { actor: "a".into(), '
            'src: "s".into(), dst: h.clone(), kind: None };\n'
            '        let _ = CommitOp::PutEdge { actor: "a".into(), '
            'src: "s".into(), dst: h.clone(), '
            'kind: Some("reply_to".into()) };\n'
            '        let _ = store.edge_put(c, "s", h);\n'
            "    }\n"
            "}\n"
        ),
    )
    _write(
        self.ws / "clients/web/core/edges_ok.ts",
        (
            "const READ_COMPAT = new Set(['replies_to', 'reply_to', '']);\n"
            "export const okOp = { PutEdge: "
            "{ src: 'm2', dst: 'node:m1', kind: 'replies_to' } };\n"
            "export { READ_COMPAT };\n"
        ),
    )
    self._assert_pass(self._run_doctor())
    _write(self.ws / "state/store/src/lib.rs", orig_store_lib)
    (self.ws / "clients/web/core/edges_ok.ts").unlink()

    # Production untyped (`None` / `""`) and retired `"reply_to"` edge writes
    # across plugins/ and clients/web/ (Rust + TS) are all rejected.
    rs_bad_cases = (
        (
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, kind: None }; }\n'
        ),
        (
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, kind: Some("".into()) }; }\n'
        ),
        (
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, '
            "kind: Some(String::new()) }; }\n"
        ),
        (
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, '
            "kind: Some(Default::default()) }; }\n"
        ),
        (
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, '
            'kind: Some("reply_to".to_string()) }; }\n'
        ),
        (
            'const BAD_EDGE: &str = "reply_to";\n'
            "pub fn f(h: Handle) { let _ = CommitOp::PutEdge { actor: "
            '"a".into(), src: "s".into(), dst: h, '
            "kind: Some(BAD_EDGE.into()) }; }\n"
        ),
        (
            "pub fn f(s: &Store, c: &Caller, h: &Handle) "
            '{ let _ = s.edge_put(c, "a", h); }\n'
        ),
        (
            "pub fn f(s: &Store, c: &Caller, h: &Handle) "
            '{ let _ = s.edge_put_kind(c, "a", h, ""); }\n'
        ),
        (
            "pub fn f(s: &Store, c: &Caller, h: &Handle) "
            '{ let _ = s.edge_put_kind(c, "a", h, "reply_to"); }\n'
        ),
    )
    for rel, restore in (
        ("state/store/src/lib.rs", orig_store_lib),
        ("clients/web/src/bad_edge.rs", None),
    ):
      p = self.ws / rel
      for body in rs_bad_cases:
        _write(p, body)
        self._assert_fail(self._run_doctor(), "[typed-edge-writes]")
      if restore is None:
        p.unlink()
      else:
        _write(p, restore)

    ts_bad_cases = (
        (
            "export const op = { PutEdge: "
            "{ src: 'a', dst: 'node:b', kind: '' } };\n"
        ),
        (
            "export const op = { PutEdge: "
            "{ src: 'a', dst: 'node:b', kind: 'reply_to' } };\n"
        ),
        (
            "const K = 'reply_to';\n"
            "export const op = { PutEdge: "
            "{ src: 'a', dst: 'node:b', kind: K } };\n"
        ),
        (
            "export const run = () => fetch('/api/edges', { method: 'POST', "
            "body: JSON.stringify({ src: 'a', dst: 'node:b', "
            "kind: 'reply_to' }) });\n"
        ),
        (
            "export const run = () => fetch('/api/edges', { method: 'POST', "
            "body: JSON.stringify({ src: 'a', dst: 'node:b', "
            "kind: '' }) });\n"
        ),
    )
    p_ts = self.ws / "clients/web/core/bad_edge.ts"
    for body in ts_bad_cases:
      _write(p_ts, body)
      self._assert_fail(self._run_doctor(), "[typed-edge-writes]")
      self._assert_fail(
          self._run_doctor(extra_args=("--ui-only",)), "[typed-edge-writes]"
      )
    p_ts.unlink()
    # Zero grandfathered legacy `reply_to` PutEdge writes in swarm/ui/graph.ts.
    p_swarm_ts = self.ws / "packages/swarm/ui/graph.ts"
    _write(
        p_swarm_ts,
        "export const op = { PutEdge: { src: 'a', dst: 'node:b', kind:"
        " EDGE_REPLY_TO } };\n",
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)), "[typed-edge-writes]"
    )
    shutil.rmtree(self.ws / "packages/swarm")

    # Closed CanonicalWriteEdgeKind and Rust GraphSchemaRegistry 1:1 parity.
    idb_p = self.ws / "clients/web/core/idb.ts"
    idb_orig = (
        "export const CANONICAL_WRITE_EDGE_KINDS = Object.freeze(['about',"
        " 'replies_to'] as const);\nexport type CanonicalWriteEdgeKind ="
        " (typeof CANONICAL_WRITE_EDGE_KINDS)[number];\nexport type PutEdgeOp ="
        " { readonly PutEdge: { readonly src: string; readonly dst: Handle;"
        " readonly kind: CanonicalWriteEdgeKind } };\nexport type CommitOp = {"
        " readonly DeleteNode: { readonly id: string } } | PutEdgeOp;\n"
    )
    rs_schema_p = self.ws / "state/store/src/lib.rs"
    rs_schema_orig = orig_store_lib + (
        "\nimpl TypedEdge for RepliesToEdge { const KIND: &'static str ="
        ' "replies_to"; }\nimpl TypedEdge for AboutEdge { const KIND: &\'static'
        ' str = "about"; }\n'
    )
    _write(idb_p, idb_orig)
    _write(rs_schema_p, rs_schema_orig)
    self._assert_pass(self._run_doctor())
    # Widening PutEdgeOp.kind, adding 'reply_to', or Rust/TS schema drift must
    # fail [typed-edge-writes].
    for bad_idb, also_ui_only in (
        (
            idb_orig.replace("kind: CanonicalWriteEdgeKind", "kind?: string"),
            True,
        ),
        (
            idb_orig.replace("kind: CanonicalWriteEdgeKind", "kind: string"),
            True,
        ),
        (
            idb_orig.replace(
                "['about', 'replies_to']", "['about', 'replies_to', 'reply_to']"
            ),
            True,
        ),
        (
            idb_orig.replace(
                "['about', 'replies_to']",
                "['about', 'replies_to', 'unregistered_edge']",
            ),
            False,
        ),
        (idb_orig.replace("['about', 'replies_to']", "['about']"), False),
    ):
      _write(idb_p, bad_idb)
      self._assert_fail(self._run_doctor(), "[typed-edge-writes]")
      if also_ui_only:
        self._assert_fail(
            self._run_doctor(extra_args=("--ui-only",)), "[typed-edge-writes]"
        )
    idb_p.unlink()
    _write(rs_schema_p, orig_store_lib)

  def test_coordination_axiom_role_prompt_budget(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")
    self.assertEqual(pg.MAX_ROLE_PROMPT_TOKENS, 550)
    self.assertEqual(pg.OSS_ROLE_PROMPT_OVERRIDES, {"cos": (120, 1500)})

    worker_md = self.ws / "agent/profiles/worker/AGENT.md"
    cos_md = self.ws / "agent/profiles/cos/AGENT.md"
    try:
      # Exact 550-token swarm role prompt (2,200 B) and >550-token cos overlay
      # pass, while telemetry excludes cos.
      hdr = "---\nname: worker\ndescription: Scoped task executor.\n---\n"
      mid = ("a" * 58 + "\n") * 35
      last_len = 2200 - len(hdr.encode("utf-8")) - len(mid.encode("utf-8")) - 1
      exact_boundary = hdr + mid + ("a" * last_len) + "\n"
      self.assertEqual(len(exact_boundary.splitlines()), 40)
      self.assertEqual(len(exact_boundary.encode("utf-8")), 2200)
      self.assertEqual(pg.estimate_prompt_tokens(exact_boundary), 550)
      _write(worker_md, exact_boundary)

      cos_body = (
          "---\nname: cos\ndescription: Chief of Staff.\n---\n"
          + ("- concise persona bullet item\n" * 80)
      )
      self.assertGreater(len(cos_body.splitlines()), 80)
      self.assertGreater(pg.estimate_prompt_tokens(cos_body), 550)
      _write(cos_md, cos_body)

      findings, max_lines, max_tokens = pg.scan_role_prompt_budgets(self.ws)
      self.assertEqual(findings, [])
      self.assertEqual(max_lines, 40)
      self.assertEqual(max_tokens, 550)
      self._assert_pass(self._run_doctor())
      self._assert_pass(
          self._run_doctor(
              extra_args=(
                  "--changed-only",
                  "--files",
                  "agent/profiles/worker/AGENT.md",
              )
          )
      )

      # Exceeding 60 lines without exceeding 550 tokens passes (no LOC cap).
      many_short_lines = (
          "---\nname: worker\ndescription: Short.\n---\n" + ("- ok\n" * 70)
      )
      self.assertGreater(len(many_short_lines.splitlines()), 60)
      self.assertLessEqual(pg.estimate_prompt_tokens(many_short_lines), 550)
      _write(worker_md, many_short_lines)
      self._assert_pass(self._run_doctor())
      self._assert_pass(
          self._run_doctor(
              extra_args=(
                  "--changed-only",
                  "--files",
                  "agent/profiles/worker/AGENT.md",
              )
          )
      )

      # 551 estimated tokens via UTF-8 byte ceiling (2,201 B, < 800 tokens)
      # fails, including on a pure agent/profiles/*.md --changed-only run.
      over_ascii_tokens = exact_boundary[:-1] + "x\n"
      self.assertEqual(len(over_ascii_tokens.splitlines()), 40)
      self.assertEqual(len(over_ascii_tokens.encode("utf-8")), 2201)
      self.assertEqual(pg.estimate_prompt_tokens(over_ascii_tokens), 551)
      _write(worker_md, over_ascii_tokens)
      self._assert_fail(self._run_doctor(), "[role-prompt-budget]")
      self._assert_fail(
          self._run_doctor(
              extra_args=(
                  "--changed-only",
                  "--files",
                  "agent/profiles/worker/AGENT.md",
              )
          ),
          "[role-prompt-budget]",
      )

      # Multi-byte UTF-8 pushing ceil(bytes/4) to 551 (< 2,200 chars, < 800
      # tokens) also fails.
      utf8_hdr = "---\nname: worker\ndescription: UTF-8.\n---\n"
      pad_chars = (2201 - len(utf8_hdr.encode("utf-8")) - 1) // 2
      over_utf8_tokens = utf8_hdr + ("é" * pad_chars) + "\n"
      if len(over_utf8_tokens.encode("utf-8")) < 2201:
        over_utf8_tokens = over_utf8_tokens[:-1] + "a\n"
      self.assertLess(len(over_utf8_tokens), 2200)
      self.assertEqual(len(over_utf8_tokens.encode("utf-8")), 2201)
      self.assertEqual(pg.estimate_prompt_tokens(over_utf8_tokens), 551)
      _write(worker_md, over_utf8_tokens)
      self._assert_fail(
          self._run_doctor(
              extra_args=(
                  "--changed-only",
                  "--files",
                  "agent/profiles/worker/AGENT.md",
              )
          ),
          "[role-prompt-budget]",
      )

      # Word-count branch pushing estimate_prompt_tokens to 551 while
      # ceil(bytes/4) <= 550 also fails.
      word_hdr = "---\nname: worker\ndescription: Dense.\n---\n"
      extra_words = 413 - len(word_hdr.split())
      over_word_tokens = word_hdr + (" ".join(["a"] * extra_words)) + "\n"
      self.assertLessEqual(
          (len(over_word_tokens.encode("utf-8")) + 3) // 4, 550
      )
      self.assertEqual(pg.estimate_prompt_tokens(over_word_tokens), 551)
      _write(worker_md, over_word_tokens)
      findings, max_lines, max_tokens = pg.scan_role_prompt_budgets(self.ws)
      self.assertEqual(len(findings), 1)
      self.assertEqual(findings[0][0], "role-prompt-budget")
      self.assertGreater(max_lines, 0)
      self.assertEqual(max_tokens, 551)
      self._assert_fail(self._run_doctor(), "[role-prompt-budget]")
    finally:
      worker_md.unlink(missing_ok=True)
      cos_md.unlink(missing_ok=True)

  def test_typed_edge_writes_retired_reply_to_zero_allowlist_and_aliases(
      self,
  ) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")
    self.assertEqual(pg.OSS_ALLOWED_LEGACY_EDGE_PUT_KIND_RS, {})
    self.assertEqual(pg.OSS_ALLOWED_LEGACY_PUT_EDGE_TS, {})

    with tempfile.TemporaryDirectory(dir=_tmp_base()) as td:
      root = pathlib.Path(td)
      cases = (
          (
              "packages/github/src/store_sync.rs",
              'fn f() { store.edge_put_kind(c, "a", &d, "reply_to"); }\n',
          ),
          (
              "packages/swarm/ui/graph.ts",
              (
                  "export const o = { PutEdge: { src: 'a', dst: 'node:b', "
                  "kind: 'reply_to' } };\n"
              ),
          ),
          (
              "packages/demo/src/case_ws.rs",
              (
                  "fn f() { CommitOp::PutEdge { actor, src, dst, "
                  'kind: Some(" REPLY_TO ".to_string()) }; }\n'
              ),
          ),
          (
              "packages/demo/src/json_put.rs",
              (
                  'fn f() { json!({ "PutEdge": { "src": "a", "dst": "node:b", '
                  '"kind": "reply_to" } }); }\n'
              ),
          ),
          (
              "packages/demo/src/shorthand_let.rs",
              (
                  'fn f() { let kind = Some("reply_to".into()); '
                  "CommitOp::PutEdge { actor, src, dst, kind }; }\n"
              ),
          ),
          (
              "packages/demo/src/let_and_helper.rs",
              (
                  'fn f() { let k = "reply_to"; '
                  'edge_put_custom(c, "a", &d, k); }\n'
              ),
          ),
          (
              "packages/demo/ui/writes.ts",
              (
                  "export const c = { writes: "
                  "Object.freeze(['message', 'reply_to']) };\n"
              ),
          ),
          (
              "packages/demo/ui/ternary_bad.ts",
              (
                  "export const o = { PutEdge: { src: 'a', dst: 'node:b', "
                  "kind: x ? 'reply_to' : 'about' } };\n"
              ),
          ),
          (
              "packages/demo/ui/edge_put_obj.ts",
              "edge_put({ src: 'a', dst: 'node:b', kind: 'reply_to' });\n",
          ),
          (
              "packages/demo/ui/cross_writer.ts",
              (
                  "import { OLD_TS as RT } from './cross_const.js';\n"
                  "export const c = { writes: Object.freeze([RT]) };\n"
              ),
          ),
          (
              "clients/mobile/src/bad.ts",
              (
                  "export const o = { PutEdge: { src: 'a', dst: 'node:b', "
                  "kind: 'reply_to' } };\n"
              ),
          ),
      )
      for rel, src in cases:
        _write(root / rel, src)
      _write(
          root / "packages/demo/ui/cross_const.ts",
          "export const OLD_TS = 'reply_to' as const;\n",
      )
      _write(
          root / "packages/demo/src/cross_const.rs",
          'pub const OLD_RS: &str = "reply_to";\n',
      )
      _write(
          root / "packages/demo/src/shadow_ok.rs",
          (
              'const OLD_RS: &str = "replies_to";\n'
              "fn ok() { CommitOp::PutEdge { actor, src, dst, "
              "kind: Some(OLD_RS.into()) }; }\n"
          ),
      )
      _write(
          root / "packages/demo/ui/ok.ts",
          (
              "// { PutEdge: { kind: 'reply_to' } }\n"
              "const OLD_TS = 'replies_to';\n"
              "export const ok = (k: string) => ({\n"
              "  body: { reply_to: 'm1' },\n"
              "  del: { DeleteEdge: { src: 'a', dst: 'node:b', "
              "kind: 'reply_to' } },\n"
              "  put: { PutEdge: { src: 'a', dst: 'node:b', "
              "kind: k === 'reply_to' ? 'replies_to' : k } },\n"
              "  shadow: { PutEdge: { src: 'a', dst: 'node:b', "
              "kind: OLD_TS } },\n"
              "  writes: Object.freeze(['message', 'replies_to']),\n"
              "});\n"
          ),
      )
      _write(
          root / "packages/demo/tests/legacy_edge.rs",
          'fn t() { store.edge_put_kind(c, "a", &d, "reply_to"); }\n',
      )
      _write(
          root / "downstream/src/bad.rs",
          (
              "use demo::OLD_RS as R;\n"
              "fn w() { CommitOp::PutEdge { actor, src, dst, "
              "kind: Some(String::from(R)) }; }\n"
          ),
      )
      hits = pg.scan_typed_edge_writes(
          root, [root / "packages", root / "clients" / "web", root / "clients" / "mobile"]
      )
      hit_files = {loc.split(":", 1)[0] for _, loc, _ in hits}
      self.assertEqual(hit_files, {rel for rel, _ in cases}, hits)
      self.assertTrue(all(cat == "typed-edge-writes" for cat, _, _ in hits))
      ds_hits = pg.scan_typed_edge_writes(
          root,
          [root / "downstream"],
          extra_const_tops=[root / "packages"],
      )
      self.assertEqual(
          [loc for _, loc, _ in ds_hits], ["downstream/src/bad.rs:2"]
      )

    # Cross-file exported const alias hard-fails doctor.sh even with
    # STRICT_ARCH=0, and --ui-only scans clients/mobile/ production TS.
    _write(
        self.ws / "state/store/src/legacy_const.rs",
        'pub(crate) const OLD_REPLY: &str = "reply_to";\n',
    )
    _write(
        self.ws / "state/store/src/legacy_writer.rs",
        (
            "use crate::legacy_const::OLD_REPLY as R;\n"
            "fn w() { CommitOp::PutEdge { actor, src, dst, "
            "kind: Some(R.to_string()) }; }\n"
        ),
    )
    self._assert_fail(
        self._run_doctor(extra_env={"STRICT_ARCH": "0"}),
        "[typed-edge-writes]",
    )
    (self.ws / "state/store/src/legacy_writer.rs").unlink()
    (self.ws / "state/store/src/legacy_const.rs").unlink()

    _write(
        self.ws / "clients/mobile/src/bad_edge.ts",
        "export const c = { writes: Object.freeze(['reply_to']) };\n",
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only",)),
        "[typed-edge-writes]",
    )
    (self.ws / "clients/mobile/src/bad_edge.ts").unlink()

  def test_mobile_version_sync_and_workflow_contract(self) -> None:
    cargo_p = self.ws / "Cargo.toml"
    base_cargo = cargo_p.read_text(encoding="utf-8")
    ios_cfg = self.ws / "clients/mobile/ios/Config/Signing.xcconfig"

    # Mobile version file without [workspace.package].version fails closed.
    _write(ios_cfg, "MARKETING_VERSION = 0.0.3\n")
    self._assert_fail(self._run_doctor(), "[mobile-version-sync]")

    _write(
        cargo_p,
        base_cargo.replace(
            "[workspace.dependencies]",
            '[workspace.package]\nversion = "0.0.3"\nedition = "2021"\n\n'
            "[workspace.dependencies]",
        ),
    )
    self._assert_pass(self._run_doctor())

    # Drifted iOS version and invalid semver fail closed.
    _write(ios_cfg, "MARKETING_VERSION = 0.1.0\n")
    self._assert_fail(self._run_doctor(), "MARKETING_VERSION `0.1.0` drifts")
    _write(ios_cfg, "MARKETING_VERSION = 0.0.3-rc.1\n")
    self._assert_fail(self._run_doctor(), "invalid MARKETING_VERSION")
    _write(ios_cfg, "MARKETING_VERSION = 0.0.3\n")
    self._assert_pass(self._run_doctor())

    # Workflow contract: once .github/workflows exists alongside clients/mobile/ios,
    # ios.yml is required and strictly checked.
    _write_exec(
        self.ws / "clients/mobile/scripts/release_meta.py", "#!/usr/bin/env python3\n"
    )
    _write_exec(
        self.ws / "clients/mobile/ios/scripts/archive_testflight.sh", "#!/bin/sh\n"
    )
    sha = "a" * 40

    def mk_wf(
        name: str,
        rel_job: str,
        touched: str,
        num_key: str,
        ver_key: str,
        script: str,
    ) -> str:
      push_main = (
          "(github.event_name == 'push' && github.ref == 'refs/heads/main'"
          f" && needs.changes.outputs.{touched} == 'true')"
      )
      return (
          f"name: {name}\non:\n  push:\n    branches: [main]\n    tags:"
          " ['mobile-v*']\n  workflow_dispatch:\npermissions:\n  contents:"
          f" read\nconcurrency:\n  group: {name.lower()}-${{{{"
          " github.event_name == 'pull_request' && github.ref || github.run_id"
          " }}\n  cancel-in-progress: ${{ github.event_name =="
          " 'pull_request' }}\njobs:\n  changes:\n    runs-on:"
          " ubuntu-24.04\n    permissions:\n      contents: read\n    steps:\n"
          f"      - uses: actions/checkout@{sha}\n        with:\n         "
          " fetch-depth: 0\n          persist-credentials: false\n      -"
          " name: Detect\n        env:\n          BEFORE: ${{"
          " github.event.before }}\n          AFTER: ${{ github.sha }}\n"
          "          FORCED: ${{ github.event.forced }}\n        run: |\n "
          "         python3 ./clients/mobile/scripts/release_meta.py check-sync --root"
          " .\n          python3 ./clients/mobile/scripts/release_meta.py"
          ' detect-changes --after "$AFTER"\n  build-and-test:\n    needs:'
          " [changes]\n    if: github.event_name == 'workflow_dispatch' ||"
          f" startsWith(github.ref, 'refs/tags/mobile-v') || {push_main}\n   "
          " runs-on: ubuntu-24.04\n    permissions:\n      contents: read\n   "
          f" concurrency:\n      group: {name.lower()}-build\n     "
          " cancel-in-progress: false\n    steps:\n      - uses:"
          f" actions/checkout@{sha}\n        with:\n         "
          f" persist-credentials: false\n  {rel_job}:\n    needs: [changes,"
          " build-and-test]\n    if: (startsWith(github.ref,"
          " 'refs/tags/mobile-v') || github.event_name == 'workflow_dispatch'"
          f" || {push_main})\n    runs-on: ubuntu-24.04\n    permissions:\n    "
          "  contents: read\n    concurrency:\n      group:"
          f" {name.lower()}-release\n      cancel-in-progress: false\n   "
          f" steps:\n      - name: Release\n        env:\n          {num_key}:"
          f" ${{{{ github.run_number }}}}\n          {ver_key}: '0.0.3'\n      "
          f"  run: |\n          {script}\n"
      )

    ios_wf = self.ws / ".github/workflows/ios.yml"
    good_ios = mk_wf(
        "iOS",
        "testflight",
        "ios_touched",
        "CURRENT_PROJECT_VERSION",
        "MARKETING_VERSION",
        "./clients/mobile/ios/scripts/archive_testflight.sh",
    )
    ios_wf.parent.mkdir(parents=True, exist_ok=True)
    self._assert_fail(self._run_doctor(), "missing required mobile workflow")
    _write(ios_wf, good_ios)
    self._assert_pass(self._run_doctor())

    for label, mutated, needle in (
        (
            "unpinned action",
            good_ios.replace(f"@{sha}", "@v7", 1),
            "40-hex commit SHA",
        ),
        (
            "write perms",
            good_ios.replace("  contents: read", "  contents: write", 1),
            "strictly `contents: read`",
        ),
        (
            "release cancel true",
            good_ios.replace(
                "group: ios-release\n      cancel-in-progress: false",
                "group: ios-release\n      cancel-in-progress: true",
            ),
            "cancel-in-progress: false",
        ),
        (
            "top cancel push",
            good_ios.replace(
                "cancel-in-progress: ${{ github.event_name =="
                " 'pull_request' }}",
                "cancel-in-progress: true",
            ),
            "only cancel pull_request",
        ),
        (
            "push paths filter",
            good_ios.replace(
                "    tags: ['mobile-v*']\n",
                "    tags: ['mobile-v*']\n    paths: ['clients/mobile/**']\n",
            ),
            "omit paths/paths-ignore",
        ),
        (
            "inline expr in run",
            good_ios + "          echo ${{ github.ref }}\n",
            "inline `${{ ... }}`",
        ),
        (
            "missing script",
            good_ios + "          ./clients/mobile/scripts/missing.sh\n",
            "missing local path",
        ),
        (
            "missing fetch-depth",
            good_ios.replace("          fetch-depth: 0\n", ""),
            "fetch-depth: 0",
        ),
        (
            "persist creds",
            good_ios.replace(
                "persist-credentials: false", "persist-credentials: true", 1
            ),
            "persist-credentials: false",
        ),
        (
            "no run_id isolation",
            good_ios.replace("github.run_id", "github.ref"),
            "github.run_id",
        ),
    ):
      with self.subTest(label=label):
        _write(ios_wf, mutated)
        self._assert_fail(self._run_doctor(), needle)
    _write(ios_wf, good_ios)
    self._assert_pass(self._run_doctor())

  def test_r4_execution_zone_and_crate_boundaries(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")

    bad_cases = [
        (
            "bare_fetch",
            "packages/demo/ui/index.ts",
            "export const f = () => fetch('/api/x');\n",
        ),
        (
            "global_fetch_call",
            "packages/demo/ui/index.ts",
            "export const f = () => globalThis.fetch('/api/x');\n",
        ),
        (
            "global_fetch_bind",
            "packages/demo/ui/index.ts",
            "export const f = () => window.fetch.bind(window);\n",
        ),
        (
            "raw_local_storage",
            "packages/demo/ui/index.ts",
            "export const f = () => localStorage.getItem('k');\n",
        ),
        (
            "win_session_storage",
            "packages/demo/ui/index.ts",
            "export const f = (w: Window) => w.sessionStorage.clear();\n",
        ),
        (
            "raw_indexed_db",
            "clients/web/components/box.ts",
            "export const f = () => globalThis.indexedDB.open('d');\n",
        ),
        (
            "storage_bracket",
            "packages/demo/ui/index.ts",
            "export const f = () => window['localStorage'];\n",
        ),
        (
            "storage_destruct_window",
            "packages/demo/ui/index.ts",
            (
                "export const f = () => "
                "{ const { localStorage: s } = window; return s; };\n"
            ),
        ),
        (
            "storage_di_alias_bypass",
            "packages/demo/ui/index.ts",
            (
                "export const f = () => "
                "{ const opts = window; return opts.localStorage; };\n"
            ),
        ),
        (
            "new_event_source",
            "packages/demo/ui/index.ts",
            "export const f = () => new EventSource('/api/events');\n",
        ),
        (
            "top_level_timer",
            "packages/demo/ui/index.ts",
            "setInterval(() => {}, 1000);\n",
        ),
        (
            "top_level_iife_timer",
            "packages/demo/ui/index.ts",
            "(() => { setTimeout(() => {}, 10); })();\n",
        ),
        (
            "top_level_static_block_dom",
            "clients/web/components/box.ts",
            "export class Box { static { document.createElement('div'); } }\n",
        ),
        (
            "top_level_unguarded_dom",
            "packages/demo/ui/index.ts",
            "const el = document.querySelector('#app');\nexport { el };\n",
        ),
        (
            "top_level_unguarded_ce",
            "clients/web/components/box.ts",
            "customElements.define('imp-box', class extends HTMLElement {});\n",
        ),
        (
            "cross_plugin_static",
            "packages/alpha/ui/index.ts",
            "import { x } from '../../beta/ui/index';\nexport { x };\n",
        ),
        (
            "cross_plugin_dynamic",
            "packages/alpha/ui/index.ts",
            "export const load = () => import('../../beta/ui/index.js');\n",
        ),
        (
            "plugin_relative_ui_escape",
            "packages/alpha/ui/index.ts",
            "import { x } from '../../../clients/web/core/format';\nexport { x };\n",
        ),
        (
            "sw_outside_core",
            "packages/alpha/ui/cache.sw.ts",
            "export const ok = 1;\n",
        ),
        (
            "sw_imports_dom",
            "clients/web/core/cache.sw.ts",
            "import { focus } from './focus.js';\nexport { focus };\n",
        ),
        (
            "main_imports_sw_direct",
            "packages/alpha/ui/index.ts",
            (
                "import { registerServiceWorker } from '@imp/core/sw';\n"
                "export { registerServiceWorker };\n"
            ),
        ),
        (
            "main_imports_sse_worker",
            "packages/alpha/ui/index.ts",
            (
                "import { createSseMuxHub } from "
                "'@imp/core/host/sse_worker';\n"
                "export { createSseMuxHub };\n"
            ),
        ),
        (
            "frame_safe_core_imports_host",
            "clients/web/core/helper.ts",
            (
                "import type { ImpClient } from './host/client.js';\n"
                "export type C = ImpClient;\n"
            ),
        ),
        (
            "frame_safe_core_fetch",
            "clients/web/core/helper.ts",
            "export const f = () => fetch('/api/x');\n",
        ),
        (
            "frame_safe_core_imp_host",
            "clients/web/core/helper.ts",
            (
                "export const h = () => "
                "(window as { ImpHost?: unknown }).ImpHost;\n"
            ),
        ),
        (
            "core_too_deep",
            "clients/web/core/host/nested/secret.ts",
            "export const s = 1;\n",
        ),
        (
            "component_imports_host",
            "clients/web/components/badge.ts",
            (
                "import { getDefaultImpClient } from "
                "'../core/host/client';\n"
                "export { getDefaultImpClient };\n"
            ),
        ),
        (
            "sandbox_frame_imports_host",
            "packages/alpha/ui/frames/widget.ts",
            (
                "import { getDefaultImpClient } from "
                "'@imp/core/host/client';\n"
                "export { getDefaultImpClient };\n"
            ),
        ),
        (
            "sandbox_frame_suffix_imports_host",
            "packages/alpha/ui/card.frame.ts",
            (
                "import { getPlatformAdapter } from "
                "'@imp/core/host/platform';\n"
                "export { getPlatformAdapter };\n"
            ),
        ),
        (
            "zone_b_imports_zone_a",
            "packages/alpha/ui/index.ts",
            (
                "import { boot } from '../../../clients/mobile/zone-a/main';\n"
                "export { boot };\n"
            ),
        ),
        (
            "zone_b_capacitor_global",
            "packages/alpha/ui/index.ts",
            (
                "export const c = () => "
                "(window as { Capacitor?: unknown }).Capacitor;\n"
            ),
        ),
        (
            "zone_a_imports_host",
            "clients/mobile/zone-a/app.ts",
            (
                "import { getDefaultImpClient } from "
                "'@imp/core/host/client';\n"
                "export { getDefaultImpClient };\n"
            ),
        ),
        (
            "zone_a_imports_plugin",
            "clients/mobile/src/app.ts",
            (
                "import { x } from '../../../packages/swarm/ui/index';\n"
                "export { x };\n"
            ),
        ),
        (
            "theme_imports_core",
            "clients/web/theme/theme.ts",
            (
                "import { getWebStorage } from '../core/idb';\n"
                "export { getWebStorage };\n"
            ),
        ),
        (
            "theme_exceeds_storage_cap",
            "clients/web/theme/theme.ts",
            "export const f = () => [\n"
            + "  globalThis.localStorage,\n" * 6
            + "];\n",
        ),
    ]
    for label, rel, src in bad_cases:
      with self.subTest(bad=label):
        hits = pg.scan_ts_execution_zone(rel, src)
        self.assertTrue(hits, f"expected execution-zone finding for {label}")

    good_cases = [
        (
            "di_storage_and_client_fetch",
            "packages/demo/ui/index.ts",
            (
                "import { getWebStorage } from '@imp/core/idb';\n"
                "import { getDefaultImpClient } from "
                "'@imp/core/host/client';\n"
                "export interface O "
                "{ readonly localStorage?: Storage | null; }\n"
                "export function run(opts: O): { ok: boolean } | null {\n"
                "  const { localStorage: s } = opts;\n"
                "  const st = opts.localStorage ?? s ?? "
                "getWebStorage('local');\n"
                "  void getDefaultImpClient().fetch('/api/x');\n"
                "  return st ? { ok: true } : null;\n"
                "}\n"
            ),
        ),
        (
            "guarded_ce_and_obj_method",
            "clients/web/components/box.ts",
            (
                "export const fx = { render(el: HTMLElement) "
                "{ el.addEventListener('click', () => {}); } };\n"
                "if (typeof customElements !== 'undefined' && "
                "!customElements.get('imp-box')) "
                "customElements.define('imp-box', "
                "class extends HTMLElement {});\n"
            ),
        ),
        (
            "zone_a_capacitor",
            "clients/mobile/zone-a/bridge.ts",
            (
                "import { Capacitor } from '@capacitor/core';\n"
                "export const isNative = () => Boolean(Capacitor);\n"
            ),
        ),
        (
            "sw_imports_sibling_sw",
            "clients/web/core/sw.ts",
            "import { helper } from './cache.sw.js';\nexport { helper };\n",
        ),
        (
            "host_sw_facade",
            "clients/web/core/host/sw.ts",
            "export * from '../sw.js';\n",
        ),
        (
            "comments_and_strings_ignored",
            "packages/demo/ui/index.ts",
            (
                "// fetch('/x') localStorage new EventSource('/e')\n"
                "export const s = \"fetch('/x') sessionStorage indexedDB\";\n"
            ),
        ),
    ]
    for label, rel, src in good_cases:
      with self.subTest(good=label):
        self.assertEqual(pg.scan_ts_execution_zone(rel, src), [])

    # Contract checks: tsconfig.sw.json DOM lib & retired OMITTED_CORE_IMPORTS.
    sw_ts = self.ws / "clients/web/core/sw.ts"
    sw_cfg = self.ws / "clients/web/core/tsconfig.sw.json"
    _write(sw_ts, "export const ok = 1;\n")
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "missing `clients/web/core/tsconfig.sw.json`",
    )
    _write(
        sw_cfg,
        '{"compilerOptions":{"lib":["ES2022","WebWorker","DOM"]},"include":["./sw.ts","./**/*.sw.ts"]}\n',
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "must not include DOM libs",
    )
    _write(
        sw_cfg,
        '{"compilerOptions":{"lib":["ES2022","WebWorker"]},"include":["./sw.ts","./**/*.sw.ts"]}\n',
    )
    frame_rs = self.ws / "clients/web/src/frame.rs"
    _write(
        frame_rs,
        'const OMITTED_CORE_IMPORTS: &[&str] = &["ui/core/client.js"];\n',
    )
    self._assert_fail(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe")),
        "OMITTED_CORE_IMPORTS",
    )
    frame_rs.unlink()
    sw_ts.unlink()
    sw_cfg.unlink()

    # Rust crate DAG: renamed alias in [target.*.dependencies] & downstream.
    (self.ws / "acme/plugins").mkdir(parents=True, exist_ok=True)
    store_cargo = self.ws / "state/store/Cargo.toml"
    orig_store = store_cargo.read_text(encoding="utf-8")
    _write(
        store_cargo,
        orig_store
        + "\n[target.'cfg(unix)'.dependencies]\n"
        + 'sneaky = { package = "impromptu_acme_ext", '
        + 'path = "../../acme/ext" }\n',
    )
    self._assert_fail(self._run_doctor(), "[boundary-oss-downstream]")
    _write(
        store_cargo,
        orig_store
        + "\n[build-dependencies]\n"
        + 'fw = { package = "impromptu_flywheel", version = "0.1.0" }\n',
    )
    self._assert_fail(self._run_doctor(), "impromptu_flywheel")
    _write(store_cargo, orig_store)
    shutil.rmtree(self.ws / "acme")

  def test_gallery_and_frame_shell_and_package_import_guards(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")

    # Edge case 1: gallery & frame clients/web/shell/ (and gallery packages/) imports
    # are rejected while preserving existing host-core, frame, and plugin rules.
    exact_bad_cases = [
        (
            "gallery_shell_webmcp",
            "clients/web/gallery/harness.ts",
            "import { start } from '../shell/webmcp_server.js';\n",
            "`clients/web/gallery/` must not import `../shell/webmcp_server.js`",
        ),
        (
            "gallery_shell_direct_store_boot",
            "clients/web/gallery/harness.ts",
            "import { boot } from '../shell/direct_store_boot.js';\n",
            "`clients/web/gallery/` must not import `../shell/direct_store_boot.js`",
        ),
        (
            "gallery_shell_boot_side_effect",
            "clients/web/gallery/harness.ts",
            "import '../shell/shell_boot.js';\n",
            "`clients/web/gallery/` must not import `../shell/shell_boot.js`",
        ),
        (
            "gallery_fixture_shell_nested",
            "clients/web/gallery/fixtures/demo.fixture.ts",
            "import type { S } from '../../shell/webmcp_server.js';\n",
            "`clients/web/gallery/` must not import `../../shell/webmcp_server.js`",
        ),
        (
            "gallery_shell_dynamic",
            "clients/web/gallery/harness.ts",
            "export const load = () => import('../shell/webmcp_server.js');\n",
            "`clients/web/gallery/` must not import `../shell/webmcp_server.js`",
        ),
        (
            "gallery_shell_bare",
            "clients/web/gallery/harness.ts",
            "import { start } from 'clients/web/shell/webmcp_server.js';\n",
            "`clients/web/gallery/` must not import `clients/web/shell/webmcp_server.js`",
        ),
        (
            "gallery_shell_alias_traversal",
            "clients/web/gallery/harness.ts",
            "import { start } from '@imp/core/../shell/webmcp_server.js';\n",
            (
                "`clients/web/gallery/` must not import"
                " `@imp/core/../shell/webmcp_server.js`"
            ),
        ),
        (
            "gallery_packages_relative",
            "clients/web/gallery/harness.ts",
            "import { x } from '../../../packages/insights/ui/index.js';\n",
            (
                "`clients/web/gallery/` must not import"
                " `../../../packages/insights/ui/index.js`"
            ),
        ),
        (
            "gallery_packages_bare",
            "clients/web/gallery/harness.ts",
            "import { x } from 'packages/media/ui/index.js';\n",
            "`clients/web/gallery/` must not import `packages/media/ui/index.js`",
        ),
        (
            "gallery_packages_nested_stack",
            "clients/web/gallery/harness.ts",
            "import { x } from '../../acme/packages/imp/ui/index.js';\n",
            (
                "`clients/web/gallery/` must not import"
                " `../../acme/packages/imp/ui/index.js`"
            ),
        ),
        (
            "gallery_packages_dynamic",
            "clients/web/gallery/harness.ts",
            (
                "export const load = () =>"
                " import('../../../packages/insights/ui/index.js');\n"
            ),
            (
                "`clients/web/gallery/` must not import"
                " `../../../packages/insights/ui/index.js`"
            ),
        ),
        (
            "gallery_preserves_host_core",
            "clients/web/gallery/harness.ts",
            "import { getDefaultImpClient } from '@imp/core/host/client';\n",
            "`clients/web/gallery/` must not import `@imp/core/host/client`",
        ),
        (
            "gallery_preserves_plugins_relative",
            "clients/web/gallery/harness.ts",
            "import { x } from '../../../packages/alpha/ui/index.js';\n",
            "`clients/web/gallery/` must not import `../../../packages/alpha/ui/index.js`",
        ),
        (
            "gallery_preserves_plugins_bare",
            "clients/web/gallery/harness.ts",
            "import { x } from 'packages/alpha/ui/index.js';\n",
            "`clients/web/gallery/` must not import `packages/alpha/ui/index.js`",
        ),
        (
            "gallery_preserves_plugins_nested_stack",
            "clients/web/gallery/harness.ts",
            "import { x } from '../../acme/plugins/alpha/ui/index.js';\n",
            (
                "`clients/web/gallery/` must not import"
                " `../../acme/plugins/alpha/ui/index.js`"
            ),
        ),
        (
            "frame_non_plugin_shell_webmcp",
            "clients/web/frames/guest.ts",
            "import { start } from '../shell/webmcp_server.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `../shell/webmcp_server.js`"
            ),
        ),
        (
            "frame_non_plugin_shell_direct_store_boot",
            "clients/web/frames/guest.ts",
            "import { boot } from '../shell/direct_store_boot.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `../shell/direct_store_boot.js`"
            ),
        ),
        (
            "frame_non_plugin_shell_boot",
            "clients/web/frames/guest.ts",
            "import '../shell/shell_boot.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `../shell/shell_boot.js`"
            ),
        ),
        (
            "frame_non_plugin_shell_dynamic",
            "clients/web/frames/guest.ts",
            "export const load = () => import('../shell/webmcp_server.js');\n",
            (
                "sandboxed frame module must not import host-only"
                " `../shell/webmcp_server.js`"
            ),
        ),
        (
            "frame_non_plugin_suffix_shell",
            "clients/web/widget.frame.ts",
            "import { start } from './shell/webmcp_server.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `./shell/webmcp_server.js`"
            ),
        ),
        (
            "frame_downstream_dir_shell_dynamic",
            "acme/ui/frames/guest.ts",
            (
                "export const load = () =>"
                " import('../../../clients/web/shell/direct_store_boot.js');\n"
            ),
            (
                "sandboxed frame module must not import host-only"
                " `../../../clients/web/shell/direct_store_boot.js`"
            ),
        ),
        (
            "frame_downstream_suffix_shell",
            "acme/ui/card.frame.ts",
            "import '../../clients/web/shell/shell_boot.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `../../clients/web/shell/shell_boot.js`"
            ),
        ),
        (
            "frame_plugin_bare_shell",
            "packages/alpha/ui/frames/widget.ts",
            "import { start } from 'clients/web/shell/webmcp_server.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `clients/web/shell/webmcp_server.js`"
            ),
        ),
        (
            "frame_plugin_alias_traversal_shell",
            "packages/alpha/ui/card.frame.ts",
            "import { start } from '@imp/core/../shell/webmcp_server.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `@imp/core/../shell/webmcp_server.js`"
            ),
        ),
        (
            "frame_preserves_host_core",
            "clients/web/frames/guest.ts",
            "import { getDefaultImpClient } from '@imp/core/host/client';\n",
            (
                "sandboxed frame module must not import host-only"
                " `@imp/core/host/client`"
            ),
        ),
        (
            "frame_preserves_frame_component_relative",
            "clients/web/frames/guest.ts",
            "import { defineFrame } from '../components/frame.js';\n",
            (
                "sandboxed frame module must not import host-only"
                " `../components/frame.js`"
            ),
        ),
        (
            "frame_preserves_frame_component_alias",
            "packages/alpha/ui/frames/widget.ts",
            "import { defineFrame } from '@imp/components/frame';\n",
            (
                "sandboxed frame module must not import host-only"
                " `@imp/components/frame`"
            ),
        ),
        (
            "frame_transport_core_shell",
            "clients/web/core/transports/frame.ts",
            "import { start } from '../../shell/webmcp_server.js';\n",
            "`clients/web/core/` must not import `../../shell/webmcp_server.js`",
        ),
    ]
    for label, rel, src, expected_msg in exact_bad_cases:
      with self.subTest(bad=label):
        self.assertEqual(
            pg.scan_ts_execution_zone(rel, src),
            [("execution-zone", f"{rel}:1", expected_msg)],
        )

    # Plugin frame relative escape emits the frame diagnostic alongside
    # own_ui_prefix confinement.
    rel_plugin_frame = "packages/alpha/ui/frames/widget.ts"
    rel_plugin_hits = pg.scan_ts_execution_zone(
        rel_plugin_frame,
        "import { start } from '../../../../clients/web/shell/webmcp_server.js';\n",
    )
    self.assertIn(
        (
            "execution-zone",
            f"{rel_plugin_frame}:1",
            (
                "sandboxed frame module must not import host-only"
                " `../../../../clients/web/shell/webmcp_server.js`"
            ),
        ),
        rel_plugin_hits,
    )
    self.assertEqual(len(rel_plugin_hits), 2)

    # Edge case 2: prefix precision, allowed imports, unresolved bare specifiers
    # (target is None), and clients/web/shell/-internal / host-shell callers.
    good_cases = [
        (
            "gallery_allowed_and_unresolved",
            "clients/web/gallery/harness.ts",
            (
                "import { defineShell } from '../components/shell.js';\n"
                "import '@imp/components/shell.js';\n"
                "import '../shell.css';\n"
                "import 'clients/web/shell.css';\n"
                "import { signal } from '../core/reactive.js';\n"
                "import type { FrameChord } from"
                " '../core/transports/frame.js';\n"
                "import { register } from '../core/webmcp/registry.js';\n"
                "import { defineFrame } from '../components/frame.js';\n"
                "import '../components/packages.js';\n"
                "import '../my_packages/helper.js';\n"
                "import 'external-pkg';\n"
                "import 'packages-util/index';\n"
                "import 'node:assert';\n"
                "export { defineShell, signal, register, defineFrame };\n"
                "export type { FrameChord };\n"
            ),
        ),
        (
            "frame_non_plugin_allowed_and_unresolved",
            "clients/web/frames/guest.ts",
            (
                "import { defineShell } from '../components/shell.js';\n"
                "import '../shell.css';\n"
                "import 'clients/web/shell.css';\n"
                "import { signal } from '../core/reactive.js';\n"
                "import type { FrameChord } from"
                " '../core/transports/frame.js';\n"
                "import { register } from '../core/webmcp/registry.js';\n"
                "import 'external-pkg';\n"
                "import 'node:assert';\n"
                "export { defineShell, signal, register };\n"
                "export type { FrameChord };\n"
            ),
        ),
        (
            "frame_plugin_allowed_and_unresolved",
            "packages/alpha/ui/frames/widget.ts",
            (
                "import { defineShell } from '@imp/components/shell.js';\n"
                "import 'clients/web/shell.css';\n"
                "import { signal } from '@imp/core/reactive.js';\n"
                "import type { FrameChord } from"
                " '@imp/core/transports/frame.js';\n"
                "import { register } from '@imp/core/webmcp/registry.js';\n"
                "import { local } from './helper.js';\n"
                "import 'external-pkg';\n"
                "export { defineShell, signal, register, local };\n"
                "export type { FrameChord };\n"
            ),
        ),
        (
            "shell_internal_static",
            "clients/web/shell/direct_store_boot.ts",
            (
                "import { t } from './direct_store_transport.js';\n"
                "import { c } from './store_http_client.js';\n"
                "import { w } from './webmcp_server.js';\n"
                "export { t, c, w };\n"
            ),
        ),
        (
            "shell_boot_internal_dynamic",
            "clients/web/shell/shell_boot.ts",
            (
                "export const load = () =>"
                " import('./direct_store_boot.js');\n"
            ),
        ),
        (
            "host_shell_downstream_caller",
            "acme/ui/host.ts",
            "import { start } from '../../clients/web/shell/webmcp_server.js';\n",
        ),
    ]
    for label, rel, src in good_cases:
      with self.subTest(good=label):
        self.assertEqual(pg.scan_ts_execution_zone(rel, src), [])

    # Edge case 3: tree scan keeps clients/web/shell/-internal and test imports clean,
    # and doctor.sh --changed-only flags violating gallery imports.
    _write(
        self.ws / "clients/web/shell/direct_store_boot.ts",
        "import { c } from './store_http_client.js';\nexport { c };\n",
    )
    _write(
        self.ws / "clients/web/shell/store_http_client.test.ts",
        "import './shell_boot.js';\n",
    )
    _write(
        self.ws / "clients/web/shell/tests/static_shell_boot.test.ts",
        "import '../shell_boot.ts';\n",
    )
    _write(
        self.ws / "clients/web/tests/m2b_core.test.ts",
        "import '../shell/webmcp_server.js';\n",
    )
    _write(
        self.ws / "clients/web/gallery/harness.test.ts",
        "import '../shell/webmcp_server.js';\n",
    )
    _write(
        self.ws / "clients/web/gallery/tests/smoke.ts",
        "import '../../shell/webmcp_server.js';\n",
    )
    _write(
        self.ws / "clients/web/gallery/harness.ts",
        "import '../components/shell.js';\nimport '../shell.css';\n",
    )
    _write(
        self.ws / "clients/web/frames/guest.ts",
        "import '../core/reactive.js';\n",
    )
    _write(
        self.ws / "clients/web/frames/guest.test.ts",
        "import '../shell/webmcp_server.js';\n",
    )
    tops = [
        self.ws / "clients/web/shell",
        self.ws / "clients/web/gallery",
        self.ws / "clients/web/frames",
        self.ws / "clients/web/tests",
    ]
    self.assertEqual(pg.scan_execution_zone_boundaries(self.ws, tops), ([], 3))

    bad_gallery = self.ws / "clients/web/gallery/bad.ts"
    bad_frame = self.ws / "clients/web/frames/bad.ts"
    _write(bad_gallery, "import '../shell/webmcp_server.js';\n")
    _write(bad_frame, "import '../shell/webmcp_server.js';\n")
    findings, count = pg.scan_execution_zone_boundaries(self.ws, tops)
    self.assertEqual(count, 5)
    self.assertEqual(
        findings,
        [
            (
                "execution-zone",
                "clients/web/gallery/bad.ts:1",
                "`clients/web/gallery/` must not import `../shell/webmcp_server.js`",
            ),
            (
                "execution-zone",
                "clients/web/frames/bad.ts:1",
                (
                    "sandboxed frame module must not import host-only"
                    " `../shell/webmcp_server.js`"
                ),
            ),
        ],
    )
    self._assert_fail(
        self._run_doctor(
            extra_args=(
                "--changed-only",
                "--skip-build-fe",
                "--files",
                "clients/web/gallery/bad.ts",
            )
        ),
        "`clients/web/gallery/` must not import `../shell/webmcp_server.js`",
    )
    bad_gallery.unlink()
    bad_frame.unlink()
    bad_plugin_frame = self.ws / "packages/demo/ui/frames/bad.ts"
    _write(bad_plugin_frame, "import 'clients/web/shell/webmcp_server.js';\n")
    self._assert_fail(
        self._run_doctor(
            extra_args=(
                "--changed-only",
                "--skip-build-fe",
                "--files",
                "packages/demo/ui/frames/bad.ts",
            )
        ),
        (
            "sandboxed frame module must not import host-only"
            " `clients/web/shell/webmcp_server.js`"
        ),
    )
    shutil.rmtree(self.ws / "packages/demo/ui")
    self._assert_pass(
        self._run_doctor(
            extra_args=(
                "--changed-only",
                "--skip-build-fe",
                "--files",
                "clients/web/gallery/harness.ts",
            )
        )
    )

  def test_provider_onboarding_gate_rejects_url_and_duplicate_copy(
      self,
  ) -> None:
    leak_rs = self.ws / "clients/web/src/onboarding_leak.rs"
    # Even with zero provider manifests in the fixture, hardcoded console URLs
    # in production code are rejected.
    _write(
        leak_rs,
        (
            "pub const URL: &str = "
            '"https://console.anthropic.com/settings/keys";\n'
        ),
    )
    self._assert_fail(
        self._run_doctor(),
        "hardcoded provider API-key console URL",
    )

    today = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    copy_line = (
        "Rotate DEMO_KEY inside the Demo Console and re-run imp secret set."
    )
    prov_dir = self.ws / "packages/demo_prov"
    _write(
        prov_dir / "plugin.toml",
        (
            'name = "demo_prov"\n'
            'version = "0.1.0"\n'
            "default_enabled = false\n"
            "[contracts]\n"
            "model_provider = 1\n"
            "[setup]\n"
            'docs_url = "https://example.com/docs"\n'
            f'last_verified = "{today}"\n'
            f'update_instructions = "{copy_line}"\n'
            "[[setup.steps]]\n"
            'id = "detect"\n'
            'kind = "detect"\n'
            'title = "Detect"\n'
            'body = "Check key."\n'
            "[[setup.steps]]\n"
            'id = "secret"\n'
            'kind = "secret"\n'
            'secret_key = "DEMO_KEY"\n'
            'title = "Save"\n'
            'body = "Save key."\n'
            "[[setup.steps]]\n"
            'id = "verify"\n'
            'kind = "verify"\n'
            'title = "Verify"\n'
            'body = "Verify key."\n'
            "[[setup.secrets]]\n"
            'key = "DEMO_KEY"\n'
            'help_url = "https://example.com/api-keys"\n'
            'key_prefix = "dm-"\n'
            'format_hint = "Starts with dm-."\n'
            'find_instructions = "Click Create Key in Demo Console."\n'
            f'update_instructions = "{copy_line}"\n'
            'validate = { kind = "http_get", '
            'url = "https://api.example.com/v1/models", '
            'header = "x-api-key" }\n'
        ),
    )
    _write(leak_rs, f'pub const COPY: &str = "{copy_line}";\n')
    self._assert_fail(
        self._run_doctor(),
        "duplicated verbatim onboarding copy",
    )
    _write(
        leak_rs,
        'pub const URL: &str = "https://example.com/api-keys";\n',
    )
    self._assert_fail(
        self._run_doctor(),
        "hardcoded provider API-key console URL",
    )
    leak_rs.unlink()
    shutil.rmtree(prov_dir)

  def test_ui_connection_hygiene_gate(self) -> None:
    """Bans raw sync.lastSeq, direct /api/events EventSource, and setInterval polling."""
    # Allowlisted infrastructure, comments, string literals, tests, unrelated
    # `.lastSeq` fields, and pure timer `setInterval` must all pass GREEN.
    _write(
        self.ws / "clients/web/core/host/sse_worker.ts",
        "export const open = () =>"
        " new EventSource('/api/events?chrome_summary=1');\n"
        "export const read = (sync: { lastSeq: number }) => sync.lastSeq;\n",
    )
    for cdp_name in (
        "m2a_sync_cdp.test.ts",
        "m2b_core_cdp.test.ts",
        "m4d_frame_annotator_cdp.test.ts",
        "multitab_budget_cdp.test.ts",
        "offline_m3_cdp.test.ts",
    ):
      _write(self.ws / f"clients/web/tests/{cdp_name}", "// stub\n")
    _write(
        self.ws / "packages/workbench/ui/shell.ts",
        "export const seq = (sync: { value: { lastSeq: number } }) =>"
        " sync.value.lastSeq;\n",
    )
    _write(
        self.ws / "packages/workbench/ui/tests/shell_cdp.test.ts",
        "// stub\n",
    )
    _write(
        self.ws / "packages/demo/ui/clean.ts",
        "// sync.value.lastSeq and new EventSource('/api/events') in comment\n"
        "/* setInterval(() => fetch('/api/status'), 1000); */\n"
        "export const note = \"sync.lastSeq new EventSource('/api/events')\";\n"
        'export const note2 = "setInterval(() => fetch(\'/api/x\'), 1000)";\n'
        "export const epoch = (sync: { value: { storeEpoch?: number } }) =>"
        " sync.value.storeEpoch ?? 0;\n"
        "export const evSeq = (ev: { lastSeq: number }) => ev.lastSeq;\n"
        "export const otherEs = () => new EventSource('/api/other-stream');\n"
        "export function startClock(cb: (n: number) => void): number {\n"
        "  return setInterval(() => cb(Date.now()), 1000);\n"
        "}\n",
    )
    _write(
        self.ws / "packages/demo/ui/tests/demo_cdp.test.ts",
        "const s = (sync: { value: { lastSeq: number } }) =>"
        " sync.value.lastSeq;\n"
        "const es = () => new EventSource('/api/events');\n"
        "const t = () => setInterval(() => fetch('/api/status'), 1000);\n"
        "export { s, es, t };\n",
    )
    clean_res = self._run_doctor(extra_args=("--ui-only",))
    self.assertNotIn(
        "ui-connection-hygiene",
        f"{clean_res.stdout}\n{clean_res.stderr}",
    )

    bad_cases = (
        (
            "packages/demo/ui/bad_sync_dot.ts",
            "export const f = (ctx: any) =>\n  ctx.state.sync.value.lastSeq;\n",
            "packages/demo/ui/bad_sync_dot.ts:2",
        ),
        (
            "packages/demo/ui/bad_sync_peek.ts",
            "export const f = (sync: any) => sync?.peek?.()?.lastSeq ?? 0;\n",
            "packages/demo/ui/bad_sync_peek.ts:1",
        ),
        (
            "packages/demo/ui/bad_sync_bracket.ts",
            "export const f = (sync: any) => sync.value['lastSeq'];\n",
            "packages/demo/ui/bad_sync_bracket.ts:1",
        ),
        (
            "packages/demo/ui/bad_sync_sub.ts",
            (
                "export const f = (sync: any) =>"
                " sync.subscribe((s: any) => s.lastSeq);\n"
            ),
            "packages/demo/ui/bad_sync_sub.ts:1",
        ),
        (
            "packages/demo/ui/bad_sync_destruct.ts",
            (
                "export function f(sync: any) {"
                " const { lastSeq } = sync.value; return lastSeq; }\n"
            ),
            "packages/demo/ui/bad_sync_destruct.ts:1",
        ),
        (
            "packages/demo/ui/bad_sync_bind.ts",
            (
                "export function f(ctx: any) {\n"
                "  const st = ctx.state.sync.value;\n"
                "  return st.lastSeq;\n"
                "}\n"
            ),
            "packages/demo/ui/bad_sync_bind.ts:3",
        ),
        (
            "packages/demo/ui/bad_es_lit.ts",
            "export const open = () => new EventSource('/api/events');\n",
            "packages/demo/ui/bad_es_lit.ts:1",
        ),
        (
            "packages/workbench/ui/bad_es_tpl.ts",
            (
                "export const open = (b: string) =>"
                " new window.EventSource(`${b}/api/events?after_seq=1`);\n"
            ),
            "packages/workbench/ui/bad_es_tpl.ts:1",
        ),
        (
            "clients/web/core/bad_es_var.ts",
            (
                "const u = ['', 'api', 'events'].join('/');\n"
                "export const open = () => new EventSource(u);\n"
            ),
            "clients/web/core/bad_es_var.ts:2",
        ),
        (
            "packages/demo/ui/bad_poll_inline.ts",
            (
                "export const p = () => setInterval("
                "() => { void fetch('/api/status'); }, 5000);\n"
            ),
            "packages/demo/ui/bad_poll_inline.ts:1",
        ),
        (
            "packages/demo/ui/bad_poll_client.ts",
            (
                "export const p = (client: any) => setInterval("
                "() => client.json('/api/x'), 2000);\n"
            ),
            "packages/demo/ui/bad_poll_client.ts:1",
        ),
        (
            "packages/demo/ui/bad_poll_helper.ts",
            (
                "const leaf = async (): Promise<void> =>"
                " { await fetch('/api/x'); };\n"
                "function poll() { void leaf(); }\n"
                "export const p = () => setInterval(poll, 5000);\n"
            ),
            "packages/demo/ui/bad_poll_helper.ts:3",
        ),
    )

    def _conn_section(out: str) -> str:
      lines: list[str] = []
      capture = False
      for line in out.splitlines():
        if "[ui-connection-hygiene]" in line:
          capture = True
          lines.append(line)
        elif capture and line.startswith("      - "):
          lines.append(line)
        elif capture:
          break
      return "\n".join(lines)

    # doctor.sh prints up to 5 findings per category; run in 3 batches of 4 so
    # every single violation's exact file:line is asserted verbatim.
    for start in range(0, len(bad_cases), 4):
      batch = bad_cases[start : start + 4]
      for rel, body, _ in batch:
        _write(self.ws / rel, body)
      strict_res = self._run_doctor(extra_args=("--ui-only",))
      self._assert_fail(
          strict_res, f"[ui-connection-hygiene] {len(batch)} finding(s):"
      )
      section = _conn_section(f"{strict_res.stdout}\n{strict_res.stderr}")
      for _, _, loc in batch:
        self.assertIn(
            loc, section, f"missing expected violation at {loc}:\n{section}"
        )
      for clean_rel in (
          "packages/demo/ui/clean.ts:",
          "packages/demo/ui/tests/demo_cdp.test.ts:",
          "clients/web/core/host/sse_worker.ts:",
          "packages/workbench/ui/shell.ts:",
      ):
        self.assertNotIn(clean_rel, section)
      for rel, _, _ in batch:
        (self.ws / rel).unlink()

    # Verify ui-connection-hygiene alone hard-fails even in non-strict AUDIT
    # mode (STRICT_ARCH=0), with zero execution-zone / frontend-esm findings.
    (self.ws / "packages/demo/ui/clean.ts").unlink()
    _write(
        self.ws / "packages/demo/ui/only_sync.ts",
        "export const f = (sync: { value: { lastSeq: number } }) =>"
        " sync.value.lastSeq;\n",
    )
    env = dict(os.environ)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "packages/demo/ui/only_sync.ts:1")
    audit_out = f"{audit_res.stdout}\n{audit_res.stderr}"
    self.assertNotIn("[execution-zone]", audit_out)

  def _seed_store_contract_fixture(self) -> None:
    ws = self.ws
    _write(
        ws / "specs/store.md",
        (
            "---\ntitle: Store\nstatus: landed\n"
            "summary: Fixture store spec.\nupdated: 2026-12-22\n---\n\n"
            "# Store\n"
        ),
    )
    sreadme = ws / "specs/README.md"
    _write(
        sreadme,
        sreadme.read_text(encoding="utf-8").replace(
            "### `landed`\n\n*None.*\n",
            "### `landed`\n\n| Spec | Summary | Updated |\n|---|---|---|\n"
            "| [`store.md`](store.md) | Fixture store spec. | 2026-12-22 |\n",
        ),
    )
    _write(
        ws / "core/src/state/backend.rs",
        (
            "pub trait StoreBackend: Send + Sync {\n"
            "    fn read(&self);\n"
            "    fn open_sibling(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/backend.rs",
        "pub use impromptu_core::state::StoreBackend;\n",
    )
    _write(
        ws / "state/store/src/conformance.rs",
        (
            "#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n"
            "pub struct BackendCapabilities {\n"
            "    pub open_sibling: bool,\n"
            "}\n"
            "pub fn run_conformance(b: &dyn super::backend::StoreBackend) {\n"
            "    b.read();\n"
            "    b.open_sibling();\n"
            "}\n"
            "pub fn assert_snapshot_parity() {}\n"
        ),
    )
    _write(
        ws / "state/store/src/memory.rs",
        (
            "pub struct MemoryBackend;\n"
            "impl MemoryBackend { pub fn new() -> Self { Self } }\n"
            "impl StoreBackend for MemoryBackend {\n"
            "    fn read(&self) {}\n"
            "    fn open_sibling(&self) {}\n"
            "}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            "    struct TestOnlyBackend;\n"
            "    impl StoreBackend for TestOnlyBackend { fn read(&self) {} }\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/sqlite.rs",
        (
            "pub struct SqliteBackend;\n"
            "impl StoreBackend for SqliteBackend {\n"
            "    fn read(&self) {}\n"
            "    fn open_sibling(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/store.rs",
        (
            "pub struct NoopBackend;\n"
            "impl StoreBackend for NoopBackend {\n"
            "    fn read(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/rpc.rs",
        (
            'pub const METHOD_STORE_READ: &str = "store/read";\n'
            'pub const METHOD_STORE_TABLE_GET: &str = "store/table_get";\n'
            "pub fn store_methods() -> &'static [&'static str] {\n"
            "    &[METHOD_STORE_READ]\n"
            "}\n"
            "pub fn store_host_methods() -> &'static [&'static str] {\n"
            "    &[METHOD_STORE_TABLE_GET]\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/rpc_server.rs",
        (
            "pub fn register() {\n"
            "    reg.register_rpc(METHOD_STORE_READ, || {\n"
            "        s.require_method_auth(METHOD_STORE_READ)?;\n"
            "    });\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/rpc_backend.rs",
        (
            "use crate::rpc::METHOD_STORE_READ;\n"
            "pub struct RpcStoreBackend;\n"
            "impl StoreBackend for RpcStoreBackend {\n"
            "    fn read(&self) { call(METHOD_STORE_READ); }\n"
            "    fn open_sibling(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/rpc_server/auth.rs",
        (
            "pub const STORE_METHOD_AUTH_TIERS: &[(&str, StoreMethodAuthTier)]"
            " = &[\n"
            "    (METHOD_STORE_READ, StoreMethodAuthTier::ScopedRead),\n"
            "    (METHOD_STORE_TABLE_GET, StoreMethodAuthTier::HostBridge),\n"
            "];\n"
            "pub(super) struct SessionScopedBackend;\n"
            "impl StoreBackend for SessionScopedBackend {\n"
            "    fn read(&self) {}\n"
            "    fn open_sibling(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/src/tools.rs",
        (
            "fn store_tool_description(name: &'static str) -> &'static str {\n"
            "    match name {\n"
            '        "node_get" => "Fetch a node",\n'
            "        _ => name,\n"
            "    }\n"
            "}\n"
            "pub struct StoreRouter;\n"
            "impl StoreRouter {\n"
            "    pub fn register(&self, ctx: &mut ()) {\n"
            '        store_tool_routed(ctx, &self, "node_get");\n'
            "    }\n"
            "    pub fn tool_door(name: &str) -> Option<DoorClass> {\n"
            "        match name {\n"
            '            "node_get" => Some(DoorClass::Read),\n'
            "            _ => None,\n"
            "        }\n"
            "    }\n"
            "    pub fn tool_decls() {}\n"
            "    pub async fn invoke_tool(self, name: &str) {\n"
            '        match name { "node_get" => {} _ => {} }\n'
            "    }\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/store/plugin.toml",
        (
            'name = "store"\nversion = "0.1.0"\nrpc_version = 1\n'
            'cmd = ["impromptu-store"]\nhandshake = true\n'
            "[contracts]\nstore = 1\n"
            '[capabilities]\nallow = ["tools", "skills"]\n'
            '[[groups]]\nname = "store_client"\nscope = "agent"\n'
            'kind = "adapter"\ntools = ["node_get"]\n'
            '[[tools]]\nname = "node_get"\ndescription = "Fetch a node"\n'
            'door = "read"\n'
        ),
    )
    conf_test = (
        "use impromptu_store::conformance::{\n"
        "    assert_snapshot_parity, run_conformance, BackendCapabilities,\n"
        "};\n"
        "#[test]\nfn ok() {\n"
        "    let _ = BackendCapabilities { open_sibling: true };\n"
        "    run_conformance();\n"
        "    assert_snapshot_parity();\n"
        "}\n"
    )
    _write(
        ws / "state/store/tests/conformance_test.rs",
        conf_test.replace("fn ok()", "fn store_conf_ok()"),
    )
    _write(
        ws / "state/postgres/Cargo.toml",
        (
            '[package]\nname = "impromptu_postgres_store"\nversion = "0.1.0"\n'
            'edition = "2021"\n\n[lints]\nworkspace = true\n'
        ),
    )
    _write(ws / "state/postgres/README.md", "# postgres_store\n")
    sreadme = ws / "state/README.md"
    _write(
        sreadme,
        sreadme.read_text(encoding="utf-8") + "- `state/postgres/`\n",
    )
    preadme = ws / "packages/README.md"
    _write(
        preadme,
        preadme.read_text(encoding="utf-8")
        + "-   **`postgres_store`** (`state/postgres/`): Fixture PG.\n",
    )
    arch = ws / "ARCHITECTURE.md"
    _write(
        arch,
        arch.read_text(encoding="utf-8")
        + "-   `state/postgres/` (`impromptu_postgres_store`): PG.\n",
    )
    _write(
        ws / "state/postgres/plugin.toml",
        (
            'name = "postgres_store"\nversion = "0.1.0"\nrpc_version = 1\n'
            'cmd = ["impromptu-postgres-store"]\nhandshake = true\n'
            "[contracts]\nstore = 1\n[capabilities]\nallow = []\n"
        ),
    )
    _write(
        ws / "state/postgres/src/backend.rs",
        (
            "pub struct PostgresBackend;\n"
            "impl StoreBackend for PostgresBackend {\n"
            "    fn read(&self) {}\n"
            "}\n"
        ),
    )
    _write(
        ws / "state/postgres/tests/conformance_test.rs",
        conf_test.replace("fn ok()", "fn pg_conf_ok()"),
    )
    _write(
        ws / "state/store/verifiers/contract_matrix.toml",
        (
            "schema_version = 1\n\n"
            "[rpc_methods]\n"
            'METHOD_STORE_READ = { wire = "store/read", surface = "backend",'
            ' auth = "scoped_read", api = "StoreBackend::read" }\n'
            'METHOD_STORE_TABLE_GET = { wire = "store/table_get",'
            ' surface = "host_bridge", auth = "host_bridge",'
            ' api = "plugin_bridge::exec_store_table_rpc" }\n\n'
            "[backends.MemoryBackend]\n"
            'file = "state/store/src/memory.rs"\nrole = "reference"\n'
            "[backends.MemoryBackend.defaults]\n"
            "[backends.MemoryBackend.pub_fns]\n"
            'new = { category = "constructor",'
            ' reason = "Constructs empty in-memory reference backend." }\n\n'
            "[backends.SqliteBackend]\n"
            'file = "state/store/src/sqlite.rs"\nrole = "reference"\n'
            "[backends.SqliteBackend.defaults]\n"
            "[backends.SqliteBackend.pub_fns]\n\n"
            "[backends.RpcStoreBackend]\n"
            'file = "state/store/src/rpc_backend.rs"\nrole = "proxy"\n'
            "[backends.RpcStoreBackend.defaults]\n"
            "[backends.RpcStoreBackend.pub_fns]\n\n"
            "[backends.SessionScopedBackend]\n"
            'file = "state/store/src/rpc_server/auth.rs"\nrole = "wrapper"\n'
            "[backends.SessionScopedBackend.defaults]\n"
            "[backends.SessionScopedBackend.pub_fns]\n\n"
            "[backends.NoopBackend]\n"
            'file = "state/store/src/store.rs"\nrole = "sink"\n'
            "[backends.NoopBackend.defaults]\n"
            'open_sibling = { kind = "na",'
            ' reason = "Stateless sink has no sibling stores." }\n'
            "[backends.NoopBackend.pub_fns]\n\n"
            "[backends.PostgresBackend]\n"
            'file = "state/postgres/src/backend.rs"\nrole = "primary"\n'
            "[backends.PostgresBackend.defaults]\n"
            'open_sibling = { kind = "na",'
            ' reason = "Single-namespace SQL store returns Ok(None)." }\n'
            "[backends.PostgresBackend.pub_fns]\n"
        ),
    )
    _write(
        ws / "state/store/skills/store/SKILL.md",
        (
            "---\nname: store\ndescription: Fixture store skill.\n"
            "tags: [store, sqlite, postgres]\n---\n\n"
            "# Store\n\n"
            "StoreBackend StoreRead CommitOp Precondition CommitError\n"
            "FilterOp OrderBy SqlVal TableSpec WatchFilter\n"
            "BackendCapabilities run_conformance assert_snapshot_parity\n"
            "STORE_METHOD_AUTH_TIERS require_method_auth\n"
            "StoreRouter::tool_decls\n"
            "`MemoryBackend` `SqliteBackend` `RpcStoreBackend`\n"
            "`SessionScopedBackend` `NoopBackend` `PostgresBackend`\n"
            "`state/store/verifiers/contract_matrix.toml`\n"
            "`state/store/src/conformance.rs`\n"
            "`state/store/src/backend.rs` `state/store/src/rpc.rs`\n"
            "`state/store/src/rpc_server.rs`\n"
            "`state/store/src/rpc_backend.rs`\n"
            "`state/store/src/rpc_server/auth.rs`\n"
            "`state/store/src/tools.rs` `state/store/plugin.toml`\n"
            "`specs/store.md`\n"
        ),
    )
    _write(
        ws / "state/store/skills/store/references/contract-surface.md",
        (
            "# Surface\n\n"
            "`state/store/src/memory.rs` `state/store/src/sqlite.rs`\n"
            "`state/store/src/store.rs`\n"
            "`state/postgres/src/backend.rs`\n"
            "`read` `open_sibling`\n"
            "`METHOD_STORE_READ` `METHOD_STORE_TABLE_GET`\n"
        ),
    )

  def test_store_contract_parity_gate(self) -> None:
    self._seed_store_contract_fixture()
    self._assert_pass(self._run_doctor(extra_args=("--verbose",)))

    def _expect_batch(
        mutations: list[tuple[str, Any]],
        expected_substrings: tuple[str, ...],
    ) -> None:
      saved = {
          rel: (self.ws / rel).read_text(encoding="utf-8")
          for rel, _ in mutations
      }
      try:
        for rel, transform in mutations:
          _write(self.ws / rel, transform(saved[rel]))
        res = self._run_doctor(extra_args=("--verbose",))
        self._assert_fail(res, "[store-contract-parity]")
        out = f"{res.stdout}\n{res.stderr}"
        for needle in expected_substrings:
          self.assertIn(needle, out, f"missing {needle!r}:\n{out}")
      finally:
        for rel, orig in saved.items():
          _write(self.ws / rel, orig)

    # Batch (a): defaulted StoreBackend method, short rationale, wrapper `na`,
    # stale default, unclassified pub fn, rogue impl, and BackendCapabilities
    # Default (derive + impl) / #[non_exhaustive].
    _expect_batch(
        [
            (
                "core/src/state/backend.rs",
                lambda s: s.replace(
                    "}\n", "    fn snapshot_meta(&self) {}\n}\n"
                ),
            ),
            (
                "state/store/verifiers/contract_matrix.toml",
                lambda s: s.replace(
                    "Stateless sink has no sibling stores.", "short"
                ).replace(
                    "[backends.SessionScopedBackend.defaults]\n",
                    "[backends.SessionScopedBackend.defaults]\n"
                    'open_sibling = { kind = "na",'
                    ' reason = "Should never be allowed on wrapper." }\n',
                ),
            ),
            (
                "state/postgres/src/backend.rs",
                lambda s: s
                + "impl PostgresBackend { pub fn sneaky_scan(&self) {} }\n"
                + "pub struct Rogue;\n"
                + "impl StoreBackend for Rogue { fn read(&self) {} }\n",
            ),
            (
                "state/store/src/conformance.rs",
                lambda s: s.replace(
                    "#[derive(Debug, Clone, Copy, PartialEq, Eq)]",
                    "#[derive(\n    Debug,\n    Default,\n)]\n"
                    "#[non_exhaustive]",
                )
                + "impl Default for BackendCapabilities { fn default() -> Self"
                " { Self { open_sibling: false } } }\n",
            ),
        ],
        (
            "conformance harness never calls `StoreBackend::snapshot_meta`",
            "`MemoryBackend` neither overrides `StoreBackend::snapshot_meta`",
            "`SqliteBackend` neither overrides `StoreBackend::snapshot_meta`",
            "`RpcStoreBackend` neither overrides `StoreBackend::snapshot_meta`",
            (
                "`SessionScopedBackend` neither overrides"
                + " `StoreBackend::snapshot_meta`"
            ),
            "`NoopBackend` neither overrides `StoreBackend::snapshot_meta`",
            "`PostgresBackend` neither overrides `StoreBackend::snapshot_meta`",
            "skill corpus missing `StoreBackend::snapshot_meta`",
            "`[backends.NoopBackend.defaults.open_sibling]` requires",
            "wrapper `SessionScopedBackend` must explicitly forward/gate",
            "stale default `SessionScopedBackend.open_sibling`",
            "unclassified inherent `pub fn PostgresBackend::sneaky_scan`",
            "unregistered production `impl StoreBackend for Rogue`",
            "`BackendCapabilities` must not derive `Default`",
            "`BackendCapabilities` must not be `#[non_exhaustive]`",
            "`BackendCapabilities` must not implement `Default`",
        ),
    )

    # Batch (b)+(c)+(d): missing required backend, METHOD_STORE_* drift across
    # rpc/server/auth/client/matrix/skill, auth tier mismatch, import-only
    # rpc_backend.rs, StoreRouter tool/door/group/capability drift, missing
    # [contracts] store = 1 conformance + matrix entry, and skill drift.
    extra_dir = self.ws / "packages/custom_store"
    _write(
        extra_dir / "plugin.toml",
        'name = "custom_store"\nversion = "0.1.0"\n[contracts]\nstore = 1\n',
    )
    try:
      _expect_batch(
          [
              (
                  "state/store/verifiers/contract_matrix.toml",
                  lambda s: s.replace(
                      "[backends.SqliteBackend]\n"
                      'file = "state/store/src/sqlite.rs"\n'
                      'role = "reference"\n'
                      "[backends.SqliteBackend.defaults]\n"
                      "[backends.SqliteBackend.pub_fns]\n\n",
                      "",
                  ),
              ),
              (
                  "state/store/src/rpc.rs",
                  lambda s: (
                      'pub const METHOD_STORE_PING: &str = "store/ping";\n'
                      + s.replace(
                          "&[METHOD_STORE_READ]",
                          "&[METHOD_STORE_READ, METHOD_STORE_PING]",
                      )
                  ),
              ),
              (
                  "state/store/src/rpc_server/auth.rs",
                  lambda s: s.replace("ScopedRead", "AdminOnly"),
              ),
              (
                  "state/store/src/rpc_backend.rs",
                  lambda s: s.replace("call(METHOD_STORE_READ);", ""),
              ),
              (
                  "state/store/src/tools.rs",
                  lambda s: s.replace(
                      'store_tool_routed(ctx, &self, "node_get");',
                      'store_tool_routed(ctx, &self, "node_get");\n'
                      '        store_tool_routed(ctx, &self, "node_extra");',
                  ).replace("DoorClass::Read", "DoorClass::TwoWay"),
              ),
              (
                  "state/store/plugin.toml",
                  lambda s: s.replace(
                      'allow = ["tools", "skills"]', 'allow = ["tools"]'
                  ).replace('tools = ["node_get"]', "tools = []"),
              ),
              (
                  "state/postgres/tests/conformance_test.rs",
                  lambda _: "#[test]\nfn smoke_only() {}\n",
              ),
              (
                  "state/store/skills/store/SKILL.md",
                  lambda s: s.replace(
                      "`PostgresBackend`", "`METHOD_STORE_GONE`"
                  )
                  + ("x" * 81)
                  + "\n`state/store/src/does_not_exist.rs`\n",
              ),
          ],
          (
              "missing required backend entry `[backends.SqliteBackend]`",
              "`METHOD_STORE_PING` missing from `[rpc_methods]`",
              "`METHOD_STORE_PING` missing from `STORE_METHOD_AUTH_TIERS`",
              "`METHOD_STORE_PING` not registered via",
              (
                  "`METHOD_STORE_PING` missing"
                  + " `require_method_auth(METHOD_STORE_PING)`"
              ),
              (
                  "`METHOD_STORE_PING` is never called/forwarded in"
                  + " `rpc_backend.rs`"
              ),
              "skill corpus missing RPC constant `METHOD_STORE_PING`",
              (
                  "`METHOD_STORE_READ` auth tier `admin_only` != matrix"
                  + " `scoped_read`"
              ),
              (
                  "`METHOD_STORE_READ` is never called/forwarded in"
                  + " `rpc_backend.rs`"
              ),
              "`StoreRouter::register` drifts from plugin.toml `[[tools]]`",
              "tool `node_get` door `two_way` != plugin.toml `read`",
              "`[capabilities].allow` must include `skills`",
              "`store_client.tools` drifts from `[[tools]]`",
              "state/postgres/plugin.toml: `[contracts] store = 1`",
              "packages/custom_store/plugin.toml: `[contracts] store = 1`",
              "packages/custom_store` has no registered backend",
              "missing registered backend `PostgresBackend`",
              "skill corpus cites stale RPC constant `METHOD_STORE_GONE`",
              "line exceeds 80 columns (81)",
              "[docs-skill-paths]",
          ),
      )
    finally:
      shutil.rmtree(extra_dir)

    # Edge cases: singular `*_test.rs` alongside `*_tests.rs`, `tests.rs`, and
    # `tests/` subdirs are excluded from both `impl StoreBackend` and inherent
    # `pub fn` scans, while `foo.rs` and `*_test_helper.rs` still fail.
    test_only_files = (
        (
            "clients/web/src/foo_test.rs",
            "pub struct UiTestBackend;\n"
            + "impl StoreBackend for UiTestBackend { fn read(&self) {} }\n",
        ),
        (
            "clients/web/src/foo_tests.rs",
            "pub struct UiTestsBackend;\n"
            + "impl StoreBackend for UiTestsBackend { fn read(&self) {} }\n",
        ),
        (
            "clients/web/src/tests.rs",
            "pub struct UiModTestsBackend;\n"
            + "impl StoreBackend for UiModTestsBackend { fn read(&self) {} }\n",
        ),
        (
            "clients/web/src/tests/foo.rs",
            "pub struct UiSubTestsBackend;\n"
            + "impl StoreBackend for UiSubTestsBackend { fn read(&self) {} }\n",
        ),
        (
            "state/postgres/src/backend_test.rs",
            "pub struct PgTestBackend;\n"
            + "impl StoreBackend for PgTestBackend { fn read(&self) {} }\n"
            + "impl PostgresBackend { pub fn pg_test_fn(&self) {} }\n",
        ),
        (
            "state/postgres/src/backend_tests.rs",
            "pub struct PgTestsBackend;\n"
            + "impl StoreBackend for PgTestsBackend { fn read(&self) {} }\n"
            + "impl PostgresBackend { pub fn pg_tests_fn(&self) {} }\n",
        ),
        (
            "state/postgres/src/tests.rs",
            "pub struct PgModTestsBackend;\n"
            + "impl StoreBackend for PgModTestsBackend { fn read(&self) {} }\n"
            + "impl PostgresBackend { pub fn pg_mod_tests_fn(&self) {} }\n",
        ),
        (
            "state/postgres/src/tests/sub.rs",
            "pub struct PgSubTestsBackend;\n"
            + "impl StoreBackend for PgSubTestsBackend { fn read(&self) {} }\n"
            + "impl PostgresBackend { pub fn pg_sub_tests_fn(&self) {} }\n",
        ),
    )
    prod_rogue_files = (
        (
            "clients/web/src/foo.rs",
            "pub struct ProdUiBackend;\n"
            + "impl StoreBackend for ProdUiBackend { fn read(&self) {} }\n",
        ),
        (
            "clients/web/src/foo_test_helper.rs",
            "pub struct ProdHelperBackend;\n"
            + "impl StoreBackend for ProdHelperBackend { fn read(&self) {} }\n",
        ),
        (
            "state/postgres/src/backend_test_helper.rs",
            "impl PostgresBackend { pub fn helper_pub_fn(&self) {} }\n",
        ),
    )
    for rel, content in test_only_files:
      _write(self.ws / rel, content)
    try:
      self._assert_pass(self._run_doctor(extra_args=("--verbose",)))

      for rel, content in prod_rogue_files:
        _write(self.ws / rel, content)
      try:
        prod_res = self._run_doctor(extra_args=("--verbose",))
        self._assert_fail(prod_res, "[store-contract-parity]")
        prod_out = f"{prod_res.stdout}\n{prod_res.stderr}"
        for needle in (
            "unregistered production `impl StoreBackend for ProdUiBackend`",
            (
                "unregistered production `impl StoreBackend for"
                " ProdHelperBackend`"
            ),
            "unclassified inherent `pub fn PostgresBackend::helper_pub_fn`",
        ):
          self.assertIn(needle, prod_out, f"missing {needle!r}:\n{prod_out}")
      finally:
        for rel, _ in prod_rogue_files:
          (self.ws / rel).unlink(missing_ok=True)

      # `--changed-only` triggers on touched non-test `.rs` files containing
      # `StoreBackend` under `{packages/*,clients/web,imp,tools/eval}/src/`, stays skipped on
      # unrelated/test diffs, and handles deleted paths safely.
      sqlite_path = self.ws / "state/store/src/sqlite.rs"
      orig_sqlite = sqlite_path.read_text(encoding="utf-8")
      _write(
          sqlite_path,
          orig_sqlite
          + "impl SqliteBackend { pub fn untouched_bypass(&self) {} }\n",
      )
      _write(self.ws / "clients/web/src/other.rs", "pub fn other() {}\n")
      _write(
          self.ws / "clients/web/src/new_backend.rs",
          "pub struct NewUiBackend;\n"
          "impl StoreBackend for NewUiBackend { fn read(&self) {} }\n",
      )
      _write(
          self.ws / "tools/eval/src/eval_backend.rs",
          "pub struct EvalBackend;\n"
          "impl StoreBackend for EvalBackend { fn read(&self) {} }\n",
      )
      try:
        for skip_rel in (
            "clients/web/src/other.rs",
            "clients/web/src/foo_test.rs",
            "clients/web/src/foo_tests.rs",
            "clients/web/src/tests.rs",
            "clients/web/src/tests/foo.rs",
            "clients/web/src/deleted_backend.rs",
        ):
          self._assert_pass(
              self._run_doctor(
                  extra_args=("--changed-only", "--files", skip_rel)
              )
          )
        for trig_rel, expected_type in (
            ("clients/web/src/new_backend.rs", "NewUiBackend"),
            ("tools/eval/src/eval_backend.rs", "EvalBackend"),
        ):
          trig_res = self._run_doctor(
              extra_args=("--changed-only", "--files", trig_rel)
          )
          self._assert_fail(trig_res, "[store-contract-parity]")
          self.assertIn(
              f"unregistered production `impl StoreBackend for"
              f" {expected_type}`",
              f"{trig_res.stdout}\n{trig_res.stderr}",
          )
      finally:
        _write(sqlite_path, orig_sqlite)
        (self.ws / "clients/web/src/other.rs").unlink(missing_ok=True)
        (self.ws / "clients/web/src/new_backend.rs").unlink(missing_ok=True)
        (self.ws / "tools/eval/src/eval_backend.rs").unlink(missing_ok=True)
    finally:
      for rel, _ in test_only_files:
        (self.ws / rel).unlink(missing_ok=True)

    # Hard-fails even under STRICT_ARCH=0 (AUDIT mode).
    _write(
        self.ws / "state/store/src/sqlite.rs",
        (self.ws / "state/store/src/sqlite.rs").read_text(encoding="utf-8")
        + "impl SqliteBackend { pub fn bypass_api(&self) {} }\n",
    )
    env = dict(os.environ)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--skip-build-fe",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "SqliteBackend::bypass_api")

  def test_waiting_tag_literal_and_current_exe_parent_gates(self) -> None:
    # Register minimal fixture plugins so full-mode structural checks pass and
    # doctor.sh reaches the [arch-audit] phase (including under STRICT_ARCH=0).
    for pname in ("demo", "services", "swarm"):
      extra_toml = ""
      if pname == "swarm":
        extra_toml = "store = []\n"
      _write(
          self.ws / f"packages/{pname}/Cargo.toml",
          (
              f'[package]\nname = "impromptu_{pname}"\nversion = "0.1.0"\n'
              f'edition = "2021"\n\n[lints]\nworkspace = true\n\n'
              f"[features]\ndefault = []\n{extra_toml}"
          ),
      )
      _write(self.ws / f"packages/{pname}/src/lib.rs", "pub fn ok() {}\n")
      _write(
          self.ws / f"packages/{pname}/tests/smoke_test.rs",
          f"#[test]\nfn {pname}_ok() {{}}\n",
      )
      _write(self.ws / f"packages/{pname}/README.md", f"# {pname}\n")
    prm = self.ws / "packages/README.md"
    _write(
        prm,
        prm.read_text(encoding="utf-8")
        + "".join(
            f"-   **`{p}`** (`packages/{p}/`): Fixture {p} plugin.\n"
            for p in ("demo", "services", "swarm")
        ),
    )
    arch = self.ws / "ARCHITECTURE.md"
    _write(
        arch,
        arch.read_text(encoding="utf-8")
        + "".join(
            f"-   `packages/{p}/` (`impromptu_{p}`): Fixture {p}.\n"
            for p in ("demo", "services", "swarm")
        ),
    )
    # Negative (clean) cases for both shift-left gates in a single pass.
    _write(
        self.ws / "packages/swarm/src/waiting.rs",
        'pub const WAITING_TAG_PREFIX: &str = "waiting:";\n',
    )
    _write(
        self.ws / "packages/demo/src/clean_wait.rs",
        (
            "pub struct WaitSet { pub waiting: Vec<String> }\n"
            "pub struct TaskEnrich { pub descendant_waiting: u32 }\n"
            "use impromptu_swarm::waiting::WAITING_TAG_PREFIX;\n"
            "fn f() {\n"
            "    'waiting: loop { break 'waiting; }\n"
            "    // waiting:owner\n"
            "    /* waiting:role:reviewer /* nested */ waiting:human:alice */\n"
            "    let q = '\"'; let b = b'\"';\n"
            '    let _ = ("descendant_waiting: 0", "awaiting:owner");\n'
            '    let _ = ("GET /api/waiting: failed",'
            ' "crate::waiting::WaitTarget");\n'
            '    let _ = ("timed out waiting: retrying", "still waiting:");\n'
            "}\n"
        ),
    )
    _write(
        self.ws / "packages/demo/tests/clean_exe_test.rs",
        (
            "fn find_ok(name: &str) {\n"
            "    // std::env::current_exe().unwrap().parent()"
            ".unwrap().parent()\n"
            '    let _s = "current_exe().parent().parent()";\n'
            "    let exe = std::env::current_exe().ok();\n"
            "    let _ = exe.as_ref().and_then(|e|"
            " e.ancestors().skip(1).take(6).map(|d| d.join(name)).next());\n"
            '    let md = option_env!("CARGO_MANIFEST_DIR")'
            ".map(PathBuf::from);\n"
            "    let _ = md.as_deref().and_then(|p| p.parent()?.parent());\n"
            "    let _ = \"waiting:human:owner\";\n"
            "}\n"
            "fn current_exe() {}\n"
        ),
    )
    # Same-crate [[bin]] fallback backed by CARGO_BIN_EXE_<own-bin> is allowed.
    _write(
        self.ws / "packages/demo/Cargo.toml",
        (
            '[package]\nname = "impromptu_demo"\nversion = "0.1.0"\n'
            'edition = "2021"\n\n'
            "[lints]\nworkspace = true\n\n"
            '[[bin]]\nname = "impromptu-demo"\npath = "src/main.rs"\n'
        ),
    )
    _write(
        self.ws / "packages/demo/tests/own_bin_test.rs",
        (
            "fn demo_bin() {\n"
            '    let _ = option_env!("CARGO_BIN_EXE_impromptu-demo");\n'
            "    let exe = std::env::current_exe().ok();\n"
            "    let _ = exe.as_deref().and_then(Path::parent)"
            '.and_then(Path::parent).map(|d| d.join("impromptu-demo"));\n'
            "}\n"
        ),
    )
    clean_res = self._run_doctor(extra_args=("-v",))
    self._assert_pass(clean_res)
    clean_out = f"{clean_res.stdout}\n{clean_res.stderr}"
    self.assertNotIn("[boundary-waiting-tag-literal]", clean_out)
    self.assertNotIn("[test-current-exe-parent-lookup]", clean_out)

    # Positive (violation) cases for both gates, verified to hard-fail even
    # under STRICT_ARCH=0 (AUDIT mode).
    _write(
        self.ws / "packages/demo/src/bad_wait.rs",
        (
            'const P: &str = "waiting:";\n'
            'const T: &str = "waiting:human:";\n'
            'const R: &str = r#"waiting:owner"#;\n'
            'const B: &[u8] = br"waiting:role:reviewer";\n'
            'const C: &str = "line1\\nwaiting:owner";\n'
            'const A: &str = "^waiting:";\n'
            'fn g() { let _ = \'"\'; let _ = "waiting:owner"; }\n'
        ),
    )
    _write(
        self.ws / "packages/services/tests/bad_svc_wait_test.rs",
        'const S: &str = "waiting:owner";\n',
    )
    _write(
        self.ws / "packages/demo/tests/bad_exe_test.rs",
        (
            "fn cross_crate_helper(name: &str) {\n"
            "    let exe = std::env::current_exe().ok();\n"
            "    let _ = exe.as_ref().and_then(|e|"
            " Some(e.parent()?.parent()?.join(name)));\n"
            "}\n"
            "fn cross_crate_env() {\n"
            '    let _ = option_env!("CARGO_BIN_EXE_impromptu-other");\n'
            "    let _ = std::env::current_exe().ok().and_then(|p|"
            " p.parent().and_then(|d| d.parent()));\n"
            "}\n"
            "fn cross_crate_path_parent() {\n"
            "    if let Ok(exe) = std::env::current_exe() {\n"
            "        let _ = exe.parent().and_then(Path::parent)"
            '.map(|d| d.join("impromptu-other"));\n'
            "    }\n"
            "}\n"
            "fn two_step_dir() {\n"
            "    let exe = std::env::current_exe().unwrap();\n"
            "    let dir = exe.parent().unwrap();\n"
            '    let _ = dir.parent().map(|p| p.join("impromptu-other"));\n'
            "}\n"
            "fn own_env_wrong_join() {\n"
            '    let _ = option_env!("CARGO_BIN_EXE_impromptu-demo");\n'
            "    let _ = std::env::current_exe().unwrap().parent().unwrap()"
            '.parent().unwrap().join("impromptu-other");\n'
            "}\n"
        ),
    )
    env = dict(os.environ)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    bad_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--skip-build-fe",
            "-v",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    bad_out = f"{bad_res.stdout}\n{bad_res.stderr}"
    self._assert_fail(bad_res, "[boundary-waiting-tag-literal] 8 finding(s):")
    for ln in range(1, 8):
      self.assertIn(f"packages/demo/src/bad_wait.rs:{ln}:", bad_out)
    self.assertIn("packages/services/tests/bad_svc_wait_test.rs:1:", bad_out)
    self.assertIn("[test-current-exe-parent-lookup] 5 finding(s):", bad_out)
    for ln in (3, 7, 11, 17, 21):
      self.assertIn(f"packages/demo/tests/bad_exe_test.rs:{ln}:", bad_out)
    self.assertIn("ancestors().skip(1).take(6)", bad_out)
    self.assertNotIn("clean_wait.rs:", bad_out)
    self.assertNotIn("clean_exe_test.rs:", bad_out)
    self.assertNotIn("own_bin_test.rs:", bad_out)

  def test_comment_hygiene_gate_positive_and_negative(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")

    # Positive cases: ///, //!, /** */, // SAFETY:, tracked TODO/FIXME/HACK/XXX,
    # URLs, external-repo prefixed paths, single-number §N, strings, raw
    # strings, and regex literals must produce zero findings.
    clean_rs = (
        "//! Module doc citing §2.1, docs/note.md, and host/src/old.rs.\n"
        "/// Item doc citing §3.4 and TODO is preserved.\n"
        "/** Block/doc comment with §4.2, // TODO, and todo/x.md. */\n"
        "// SAFETY: pointer is non-null and uniquely owned.\n"
        "// TODO(task-123): follow up after migration.\n"
        "// FIXME(https://example.com/issues/42): upstream bug.\n"
        "// HACK(#99): temporary parser guard.\n"
        "// XXX: task-fw-0123abcd tracked item.\n"
        "// TODO(ENG-42): tracked external ticket.\n"
        "// See https://example.com/docs/guide and external_repo/docs/OLD.md.\n"
        "// See specs/sample.md and JSON-RPC 2.0 §5.\n"
        'pub const LIT: &str = "// TODO §1.2 host/src/foo.rs docs/bar.md";\n'
        'pub const RAW: &str = r#"// FIXME todo/x.md §3.4"#;\n'
        'pub const URL: &str = "https://example.com/docs/v1";\n'
    )
    self.assertEqual(
        pg.scan_comment_hygiene("state/store/src/ok.rs", clean_rs), []
    )

    clean_ts = (
        "/** JSDoc §1.2 with TODO and docs/a.md */\n"
        "// SAFETY: DOM node verified non-null.\n"
        "// TODO(task-486): tracked follow-up.\n"
        "export const s1 = '// TODO §1.2 docs/a.md';\n"
        'export const s2 = "// FIXME host/src/a.rs todo/b.md";\n'
        "export const tpl = `// HACK §3.4`;\n"
        "export const rx = /[//] TODO §1.2 docs\\//;\n"
        "export const url = 'https://example.com/docs/api'; // Clean note.\n"
    )
    self.assertEqual(pg.scan_comment_hygiene("clients/web/core/ok.ts", clean_ts), [])

    clean_swift = (
        'let s = """\n// TODO §1.2 docs/a.md\n"""\n'
        'let r = #"// FIXME host/src/x.rs §2.3"#\n'
        "/// Swift doc §2.3 TODO\n"
        "// See specs/sample.md.\n"
    )
    self.assertEqual(
        pg.scan_comment_hygiene("clients/mobile/ios/App/Ok.swift", clean_swift), []
    )

    clean_cpp = (
        "/** Block doc §1.2 TODO */\n"
        'const char* raw = R"delim(// TODO §2.1 docs/a.md)delim";\n'
        'const char* url = "https://example.com/docs/c";\n'
        "// SAFETY: mutex held by caller.\n"
    )
    self.assertEqual(
        pg.scan_comment_hygiene("clients/mobile/rust/include/ok.h", clean_cpp), []
    )

    # Negative cases: bare/untracked markers, trailing // outside strings,
    # dead paths, volatile §X.Y, and downstream-only b/<id> in OSS mode.
    for label, rel, snippet, needle in (
        ("bare_todo", "state/store/src/a.rs", "// TODO: clean up\n", "TODO"),
        (
            "spaceless_todo",
            "state/store/src/a.rs",
            "//TODO: clean up\n",
            "TODO",
        ),
        (
            "untracked_owner_todo",
            "state/store/src/a.rs",
            "// TODO(alice): clean up\n",
            "TODO",
        ),
        (
            "oss_rejects_unconfigured_prefix_ref",
            "state/store/src/a.rs",
            "// TODO(ext/123456): non-default ref prefix rejected in OSS\n",
            "TODO",
        ),
        (
            "trailing_after_url_string",
            "state/store/src/a.rs",
            'let u = "https://example.com"; // TODO fix\n',
            "TODO",
        ),
        (
            "bare_fixme",
            "clients/web/core/a.ts",
            "const x = 1; // FIXME later\n",
            "FIXME",
        ),
        ("bare_hack", "clients/web/core/a.ts", "// HACK workaround\n", "HACK"),
        ("bare_xxx", "clients/mobile/ios/App/A.swift", "// XXX revisit\n", "XXX"),
        ("four_slash", "state/store/src/a.rs", "//// TODO banner\n", "TODO"),
        (
            "dead_todo_dir",
            "state/store/src/a.rs",
            "// See todo/OLD.md\n",
            "todo/",
        ),
        ("dead_docs_dir", "clients/web/core/a.ts", "// See docs/OLD.md\n", "docs/"),
        (
            "dead_host_src",
            "state/store/src/a.rs",
            "// Moved from host/src/mod.rs\n",
            "host/src/",
        ),
        ("sec_xy", "clients/web/core/a.ts", "// Per specs/sample.md §3.2.\n", "§3.2"),
        (
            "sec_range",
            "clients/web/core/a.ts",
            "// Per specs/sample.md §§1–3.4.\n",
            "§§1–3.4",
        ),
        (
            "sec_list",
            "state/store/src/a.rs",
            "// Per specs/sample.md §§3, 7.2.\n",
            "§§3, 7.2",
        ),
        (
            "sec_swift",
            "clients/mobile/ios/App/A.swift",
            "// Cache entry (§2.4).\n",
            "§2.4",
        ),
        (
            "sec_cpp",
            "clients/mobile/rust/include/a.h",
            "// Header contract (specs/sample.md §2.1).\n",
            "§2.1",
        ),
    ):
      with self.subTest(comment=label):
        hits = pg.scan_comment_hygiene(rel, snippet)
        self.assertTrue(
            any(
                cat == "comment-hygiene" and needle in msg
                for cat, _, msg in hits
            ),
            (label, hits),
        )

    # End-to-end through doctor.sh: clean comments pass, violations hard-fail
    # even under STRICT_ARCH=0 and --ui-only, and the 1-entry frozen cap for
    # imp/src/cli/setup_tailscale.rs allows 1 preexisting hit but rejects any
    # additional violation in core/ or imp/.
    orig_store_lib = (self.ws / "state/store/src/lib.rs").read_text(
        encoding="utf-8"
    )
    _write(
        self.ws / "state/store/src/lib.rs",
        "//! Module doc §1.2\n"
        "/// Item doc §2.3 and TODO\n"
        "// SAFETY: invariant holds.\n"
        "// TODO(task-7): tracked note.\n"
        "// See https://example.com/docs/guide.\n"
        'pub const S: &str = "// TODO §1.2 https://example.com/docs/v1";\n'
        + orig_store_lib,
    )
    _write(
        self.ws / "imp/src/cli/setup_tailscale.rs",
        "// Preexisting protected-root citation (specs/sample.md §3.2.3)\n"
        "pub fn ok() {}\n",
    )
    self._assert_pass(self._run_doctor())

    # Violations hard-fail even in AUDIT mode (STRICT_ARCH=0) and --ui-only.
    _write(
        self.ws / "state/store/src/lib.rs",
        "pub fn bad() {} // TODO fix\n// See specs/sample.md §4.2\n",
    )
    _write(
        self.ws / "clients/mobile/src/bad_comment.ts",
        "export const v = 1; // FIXME later\n// See docs/OLD.md\n",
    )
    env = dict(os.environ)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    res_audit = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--skip-build-fe",
            "-v",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(res_audit, "[comment-hygiene]")
    self._assert_fail(res_audit, "state/store/src/lib.rs:1:")
    self._assert_fail(res_audit, "state/store/src/lib.rs:2:")
    self._assert_fail(res_audit, "clients/mobile/src/bad_comment.ts:1:")
    self._assert_fail(res_audit, "clients/mobile/src/bad_comment.ts:2:")

    res_ui = self._run_doctor(extra_args=("--ui-only", "-v"))
    self._assert_fail(res_ui, "[comment-hygiene]")
    self._assert_fail(res_ui, "clients/mobile/src/bad_comment.ts:1:")

    _write(self.ws / "state/store/src/lib.rs", orig_store_lib)
    (self.ws / "clients/mobile/src/bad_comment.ts").unlink()

    # Protected roots: a 2nd hit in setup_tailscale.rs or any core/ hit fails.
    orig_core_lib = (self.ws / "core/src/lib.rs").read_text(encoding="utf-8")
    _write(
        self.ws / "core/src/lib.rs",
        "pub fn ok() {} // TODO bare in core\n",
    )
    _write(
        self.ws / "imp/src/cli/setup_tailscale.rs",
        "// Preexisting (specs/sample.md §3.2.3)\n"
        "// Second hit (specs/sample.md §4.1)\n"
        "pub fn ok() {}\n",
    )
    res_prot = self._run_doctor(extra_args=("-v",))
    self._assert_fail(res_prot, "[comment-hygiene]")
    self._assert_fail(res_prot, "core/src/lib.rs:1:")
    self._assert_fail(res_prot, "imp/src/cli/setup_tailscale.rs:2:")
    _write(self.ws / "core/src/lib.rs", orig_core_lib)
    (self.ws / "imp/src/cli/setup_tailscale.rs").unlink()

  def test_ui_shortcut_ownership_gate(self) -> None:
    """Enforces single KeyEngine, Tier-2 doc/win keys, and [[ui.shortcuts]]."""
    _write(
        self.ws / "clients/web/core/key.ts",
        "export function createKeyEngine(opts: unknown) { return opts; }\n",
    )
    _write(
        self.ws / "packages/workbench/ui/shell.ts",
        "import { createKeyEngine } from '@imp/core/key';\n"
        "export function boot(\n"
        "  doc: Document, isImeComposing: (e: KeyboardEvent) => boolean,\n"
        ") {\n"
        "  const ke = createKeyEngine({});\n"
        "  doc.addEventListener('keydown', (ev: KeyboardEvent) => {\n"
        "    if (ev.key !== 'Escape' || isImeComposing(ev)) return;\n"
        "    ev.preventDefault();\n"
        "  });\n"
        "  return ke;\n"
        "}\n",
    )
    _write(
        self.ws / "packages/workbench/ui/settings.ts",
        "declare function scEventToPortable(\n"
        "  ev: KeyboardEvent,\n"
        "): string | null;\n"
        "export function rec(doc: Document) {\n"
        "  doc.addEventListener('keydown', (ev: Event) => {\n"
        "    const kev = ev as KeyboardEvent;\n"
        "    if (kev.key === 'Tab') void kev.shiftKey;\n"
        "  }, { capture: true });\n"
        "  const onKey = (ev: KeyboardEvent): void => {\n"
        "    if (ev.key === 'Backspace') return;\n"
        "    void scEventToPortable(ev);\n"
        "  };\n"
        "  doc.addEventListener('keydown', onKey, { capture: true });\n"
        "}\n",
    )
    _write(
        self.ws / "packages/demo/ui/clean.ts",
        "// createKeyEngine({}) and doc.addEventListener('keydown', ...)\n"
        'export const note = "createKeyEngine() '
        "window.addEventListener('keydown', fn)\";\n"
        "declare function isEsc(ev: KeyboardEvent): boolean;\n"
        "declare function isPlainEscape(ev: KeyboardEvent): boolean;\n"
        "export function wire(\n"
        "  doc: Document, win: Window | null, ta: HTMLTextAreaElement,\n"
        ") {\n"
        "  const seen = new WeakSet<Event>();\n"
        "  const ignoreKey = (ev: KeyboardEvent): boolean =>\n"
        "    ev.defaultPrevented || ev.isComposing ||\n"
        "    ev.keyCode === 229 || ev.ctrlKey;\n"
        "  const onEsc = (ev: KeyboardEvent): void => {\n"
        "    if (seen.has(ev) || ignoreKey(ev)) return;\n"
        "    seen.add(ev);\n"
        "    if (ev.key === 'Escape' || ev.key === 'Enter' || ev.key === ' ')"
        " ev.preventDefault();\n"
        "    if (ev.key === 'ArrowDown' || ev.key === 'ArrowUp' ||"
        " ev.key === 'Home' || ev.key === 'End') return;\n"
        "    if (ev.key === 'PageUp' || ev.key === 'PageDown' ||"
        " ev.key === 'Tab') return;\n"
        "  };\n"
        "  (win ?? doc).addEventListener(\n"
        "    'keydown', onEsc as EventListener, { capture: true },\n"
        "  );\n"
        "  doc.addEventListener('keydown', (ev) => {"
        " if (!isEsc(ev)) return; ev.preventDefault(); });\n"
        "  doc.addEventListener('keydown', (ev) => {"
        " if (!isPlainEscape(ev)) return; ev.preventDefault(); });\n"
        "  doc.addEventListener('keydown', (ev) => {\n"
        "    switch (ev.key) { case 'ArrowLeft': case 'ArrowRight':"
        " ev.preventDefault(); break; default: break; }\n"
        "  });\n"
        "  doc.addEventListener('keydown', () => { /* idle tick */ },"
        " { passive: true });\n"
        "  ta.addEventListener('keydown', (ev) => {\n"
        "    if ((ev.metaKey || ev.ctrlKey) && ev.key === 'Enter')"
        " ev.preventDefault();\n"
        "    if (ev.key === 'j') ev.preventDefault();\n"
        "  });\n"
        "}\n",
    )
    _write(
        self.ws / "packages/demo/ui/tests/demo_cdp.test.ts",
        "import { createKeyEngine } from '@imp/core/key';\n"
        "export const ke = createKeyEngine({});\n"
        "document.addEventListener('keydown', (ev) => {"
        " if (ev.key === 'j') ev.preventDefault(); });\n",
    )
    _write(
        self.ws / "packages/demo/plugin.toml",
        'name = "demo"\nversion = "0.1.0"\n[ui]\n'
        '[[ui.shortcuts]]\ncommand = "demo.next"\nchord = "j"\n'
        'when = "view.id == \'demo\'"\ndoor = "read"\n'
        '[[ui.shortcuts]]\ncommand = "demo.filter"\nchord = "g"\n'
        'when = "view.id == \'demo\'"\npresets = ["minimal"]\n'
        '[[ui.shortcuts]]\ncommand = "demo.filter"\nchord = ""\n'
        'when = "view.id == \'demo\'"\n'
        'presets = ["standard", "vim", "emacs"]\n'
        '[[ui.shortcuts]]\ncommand = "demo.purge"\n'
        'chord = "Mod+Shift+d"\ndoor = "one-way"\n',
    )
    _write(
        self.ws / "packages/other/plugin.toml",
        'name = "other"\nversion = "0.1.0"\n[ui]\n'
        '[[ui.shortcuts]]\ncommand = "other.next"\nchord = "j"\n'
        'when = "view.id == \'other\'"\ndoor = "read"\n',
    )

    clean_res = self._run_doctor(extra_args=("--ui-only",))
    self.assertNotIn(
        "ui-shortcut-ownership",
        f"{clean_res.stdout}\n{clean_res.stderr}",
    )

    bad_ts_cases = (
        (
            "packages/demo/ui/bad_engine.ts",
            (
                "import { createKeyEngine } from '@imp/core/key';\n"
                "export const e = createKeyEngine({});\n"
            ),
            "packages/demo/ui/bad_engine.ts:2:",
        ),
        (
            "packages/demo/ui/bad_alias.ts",
            (
                "import { createKeyEngine as mk } from '@imp/core/key';\n"
                "export const e = mk({});\n"
            ),
            "packages/demo/ui/bad_alias.ts:1:",
        ),
        (
            "packages/demo/ui/bad_doc_key.ts",
            (
                "export const f = (doc: Document) =>\n"
                "  doc.addEventListener('keydown', (ev) => {"
                " if (ev.key === 'j') ev.preventDefault(); });\n"
            ),
            "packages/demo/ui/bad_doc_key.ts:2:",
        ),
        (
            "packages/demo/ui/bad_win_map.ts",
            (
                "export function f(map: Record<string, () => void>) {\n"
                "  const onKey = (ev: KeyboardEvent) => { map[ev.key]?.(); };\n"
                "  window.addEventListener('keydown', onKey);\n"
                "}\n"
            ),
            "packages/demo/ui/bad_win_map.ts:3:",
        ),
        (
            "packages/demo/ui/bad_switch.ts",
            (
                "export function f(doc: Document) {\n"
                "  doc.defaultView?.addEventListener('keydown', (ev) => {\n"
                "    switch (ev.key) { case 'Escape': break;"
                " case 'r': ev.preventDefault(); break; }\n"
                "  });\n"
                "}\n"
            ),
            "packages/demo/ui/bad_switch.ts:2:",
        ),
        (
            "packages/demo/ui/bad_helper.ts",
            (
                "export function f(doc: Document) {\n"
                "  const sneak = (e: KeyboardEvent) => {"
                " if (e.key === '/') e.preventDefault(); };\n"
                "  doc.addEventListener('keydown', (ev) => {"
                " if (ev.key === 'Escape') return; sneak(ev); });\n"
                "}\n"
            ),
            "packages/demo/ui/bad_helper.ts:3:",
        ),
        (
            "packages/demo/ui/bad_opaque.ts",
            (
                "declare function ext(ev: KeyboardEvent): void;\n"
                "export const f = (doc: Document) =>"
                " doc.addEventListener('keydown', (ev) => ext(ev));\n"
            ),
            "packages/demo/ui/bad_opaque.ts:2:",
        ),
        (
            "packages/demo/ui/bad_onkeydown.ts",
            (
                "export const f = () => { document.onkeydown = (ev) => {"
                " if (ev.key === 'k') ev.preventDefault(); }; };\n"
            ),
            "packages/demo/ui/bad_onkeydown.ts:1:",
        ),
        (
            "packages/demo/ui/bad_code.ts",
            (
                "export const f = (doc: Document) =>\n"
                "  doc.addEventListener('keydown', (ev) => {"
                " if (ev.code === 'KeyK') ev.preventDefault(); });\n"
            ),
            "packages/demo/ui/bad_code.ts:2:",
        ),
        (
            "packages/demo/ui/bad_recorder_spoof.ts",
            (
                "declare function scEventToPortable(ev: KeyboardEvent):"
                " string | null;\n"
                "export const f = (doc: Document) =>"
                " doc.addEventListener('keydown', (ev) => {"
                " void scEventToPortable(ev); });\n"
            ),
            "packages/demo/ui/bad_recorder_spoof.ts:2:",
        ),
    )
    for rel, body, _ in bad_ts_cases:
      _write(self.ws / rel, body)
    bad_res = self._run_doctor(extra_args=("--ui-only", "-v"))
    bad_out = f"{bad_res.stdout}\n{bad_res.stderr}"
    self._assert_fail(bad_res, "[ui-shortcut-ownership]")
    self.assertIn("[[ui.shortcuts]]", bad_out)
    for _, _, loc in bad_ts_cases:
      self.assertIn(loc, bad_out, f"missing {loc}:\n{bad_out}")
    bad_sec = bad_out.split("[ui-shortcut-ownership]", 1)[1].split(
        "\n  ✗ ", 1
    )[0]
    for clean_rel in (
        "packages/demo/ui/clean.ts:",
        "packages/demo/ui/tests/demo_cdp.test.ts:",
        "packages/workbench/ui/shell.ts:",
        "packages/workbench/ui/settings.ts:",
        "clients/web/core/key.ts:",
    ):
      self.assertNotIn(clean_rel, bad_sec)
    # Also fails under full --strict mode.
    strict_res = self._run_doctor(extra_args=("--strict", "-v"))
    self._assert_fail(strict_res, "[ui-shortcut-ownership]")
    for rel, _, _ in bad_ts_cases:
      (self.ws / rel).unlink()

    # Negative [[ui.shortcuts]] manifest cases (namespace, sacred, bare
    # one-way, collision, prefix shadow).
    bad_manifests = (
        (
            '[[ui.shortcuts]]\ncommand = "demo.steal"\nchord = "Alt+x"\n',
            "namespace",
        ),
        ('[[ui.shortcuts]]\ncommand = "bad.zoom"\nchord = "Mod+0"\n', "sacred"),
        (
            (
                '[[ui.shortcuts]]\ncommand = "bad.del"\nchord = "d"\n'
                'door = "one-way"\n'
            ),
            "one-way",
        ),
        (
            (
                '[[ui.shortcuts]]\ncommand = "bad.dup"\nchord = "j"\n'
                'when = "view.id == \'demo\'"\n'
            ),
            "conflicts",
        ),
        (
            (
                '[[ui.shortcuts]]\ncommand = "bad.pfx"\nchord = "g x"\n'
                'when = "view.id == \'demo\'"\n'
            ),
            "conflicts",
        ),
        (
            (
                '[[ui.shortcuts]]\ncommand = "bad.ctx"\nchord = "Alt+y"\n'
                'when = "plugin.demo.open"\n'
            ),
            "namespace",
        ),
    )
    for snippet, needle in bad_manifests:
      _write(
          self.ws / "packages/bad/plugin.toml",
          f'name = "bad"\nversion = "0.1.0"\n[ui]\n{snippet}',
      )
      mres = self._run_doctor(extra_args=("--ui-only", "-v"))
      self._assert_fail(mres, "[ui-shortcut-ownership]")
      mout = f"{mres.stdout}\n{mres.stderr}"
      sec = mout.split("[ui-shortcut-ownership]", 1)[1].split("\n  ✗ ", 1)[0]
      self.assertIn(needle, sec.lower(), f"expected {needle!r} in:\n{sec}")
    (self.ws / "packages/bad/plugin.toml").unlink()

    # Hard-fails even under STRICT_ARCH=0 (AUDIT mode).
    _write(
        self.ws / "packages/demo/ui/only_sc.ts",
        "export const f = (doc: Document) => doc.addEventListener('keydown',"
        " (ev) => { if (ev.key === 'j') ev.preventDefault(); });\n",
    )
    env = dict(os.environ)
    env["PYTHON3_BIN"] = self.python_bin
    env["PATH"] = f"{self.stub_bin}:{env.get('PATH', '')}"
    env["STRICT_ARCH"] = "0"
    audit_res = subprocess.run(
        [
            "bash",
            str(self.vdir / "doctor.sh"),
            "--root",
            str(self.ws),
            "--ui-only",
            "--skip-build-fe",
        ],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    self._assert_fail(audit_res, "[ui-shortcut-ownership] 1 finding(s):")

  def test_changed_only_scoping_and_fail_closed_fallbacks(self) -> None:
    # Balanced UI section markers in doctor.sh.
    doc_lines = (
        (self.vdir / "doctor.sh").read_text(encoding="utf-8").splitlines()
    )
    depth = 0
    pairs = 0
    for line in doc_lines:
      stripped = line.strip()
      if stripped == "# @doctor-section:ui-begin":
        self.assertEqual(depth, 0, "nested @doctor-section:ui-begin")
        depth = 1
      elif stripped == "# @doctor-section:ui-end":
        self.assertEqual(depth, 1, "unmatched @doctor-section:ui-end")
        depth = 0
        pairs += 1
    self.assertEqual(depth, 0, "unclosed @doctor-section:ui-begin")
    self.assertGreaterEqual(pairs, 2)

    # Stub perf_ratchet.sh and arch-ratchet binary to observe gating directly.
    perf_log = self.tmp / "perf_ratchet.log"
    perf_stub = self.vdir / "perf_ratchet.sh"
    prev_perf = (
        perf_stub.read_text(encoding="utf-8") if perf_stub.exists() else None
    )
    def _restore_perf() -> None:
      if prev_perf is None:
        perf_stub.unlink(missing_ok=True)
      else:
        _write_exec(perf_stub, prev_perf)
    self.addCleanup(_restore_perf)
    _write_exec(
        perf_stub,
        f'#!/usr/bin/env bash\necho "perf" >> "{perf_log}"\nexit 0\n',
    )
    arch_log = self.tmp / "arch_ratchet.log"
    arch_bin = self.tmp / "fake_arch_imp"
    _write_exec(
        arch_bin,
        f'#!/usr/bin/env bash\necho "$*" >> "{arch_log}"\nexit 0\n',
    )
    _write(self.ws / "tools/verify/arch_ratchet.toml", "[ratchet]\n")
    for pname in ("alpha", "beta", "services"):
      _write(
          self.ws / f"packages/{pname}/Cargo.toml",
          f'[package]\nname = "impromptu_{pname}"\nversion = "0.1.0"\nedition ='
          ' "2021"\n\n[lints]\nworkspace = true\n\n'
          "[dependencies]\nserde = { workspace = true }\n",
      )
      _write(self.ws / f"packages/{pname}/README.md", f"# {pname}\n")
      _write(self.ws / f"packages/{pname}/tests/smoke.rs", "// smoke\n")
    _write(self.ws / "packages/services/src/lib.rs", "pub fn svc_ok() {}\n")
    _write(self.ws / "packages/services/src/contracts/arch_gates.rs", "// ok\n")
    _write(self.ws / "packages/alpha/src/lib.rs", "pub fn alpha_ok() {}\n")
    _write(
        self.ws / "packages/beta/src/lib.rs",
        "pub fn beta_ok() {}\n#[cfg(test)]\nmod tests {\n  #[test]\n"
        "  fn shared_dup_probe_test() {}\n}\n",
    )
    plugins_readme = self.ws / "packages/README.md"
    _write(
        plugins_readme,
        plugins_readme.read_text(encoding="utf-8")
        + "".join(
            f"-   **`{p}`** (`packages/{p}/`): Fixture {p} plugin.\n"
            for p in ("alpha", "beta", "services")
        ),
    )
    arch_md = self.ws / "ARCHITECTURE.md"
    _write(
        arch_md,
        arch_md.read_text(encoding="utf-8")
        + "".join(
            f"-   `packages/{p}/` (`impromptu_{p}`): Fixture {p}.\n"
            for p in ("alpha", "beta", "services")
        ),
    )
    # Touch arch_bin after fixture files so it is strictly newer.
    future = arch_bin.stat().st_mtime + 10
    os.utime(arch_bin, (future, future))
    base_env = {"IMP_ARCH_BIN": str(arch_bin)}

    # Plant an untouched UI violation (hand-authored JS under clients/web/core/).
    _write(self.ws / "clients/web/core/bad.js", "export const x = 1;\n")

    # 1. Single-plugin Rust diff skips UI + perf_ratchet, runs arch-ratchet.
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/alpha/src/lib.rs"),
        extra_env=base_env,
    )
    self._assert_pass(res)
    self.assertIn("ui=0 rust=1", res.stdout)
    self.assertIn("Skipping perf-ratchet", res.stdout)
    self.assertFalse(
        perf_log.exists(), "perf_ratchet must be skipped on Rust-only diff"
    )
    self.assertTrue(arch_log.exists(), "arch-ratchet must run on Rust diff")

    # 2. Docs-only diff skips UI, arch-ratchet, and perf-ratchet.
    arch_log.unlink()
    res = self._run_doctor(
        extra_args=("--diff", "--files", "AGENTS.md"),
        extra_env=base_env,
    )
    self._assert_pass(res)
    self.assertIn("Skipping arch-ratchet", res.stdout)
    self.assertIn("Skipping perf-ratchet", res.stdout)
    self.assertFalse(arch_log.exists())
    self.assertFalse(perf_log.exists())

    # 3. UI diff catches clients/web/core/bad.js; clean UI diff invokes perf_ratchet and
    #    skips an untouched Rust violation in packages/alpha.
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "clients/web/core/bad.js"),
        extra_env=base_env,
    )
    self._assert_fail(res, "clients/web/core/bad.js")
    (self.ws / "clients/web/core/bad.js").unlink()
    _write(self.ws / "clients/web/core/ok.css", ".imp-ok { color: inherit; }\n")
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        "#[allow(dead_code)]\npub struct MockAlpha;\n",
    )
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "clients/web/core/ok.css"),
        extra_env=base_env,
    )
    self._assert_pass(res)
    self.assertTrue(perf_log.exists(), "perf_ratchet must run on UI diff")

    # 4. Touched Rust diff catches Mock*, hygiene-rust-allow, cross-crate
    #    duplicate #[test], and L2 sibling edge.
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/alpha/src/lib.rs"),
        extra_env=base_env,
    )
    self._assert_fail(res, "MockAlpha")
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        "#[allow(dead_code)]\nfn unused() {}\n",
    )
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/alpha/src/lib.rs"),
        extra_env=base_env,
    )
    self._assert_fail(res, "hygiene-rust-allow")
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        "pub fn alpha_ok() {}\n#[cfg(test)]\nmod tests {\n  #[test]\n"
        "  fn shared_dup_probe_test() {}\n}\n",
    )
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/alpha/src/lib.rs"),
        extra_env=base_env,
    )
    self._assert_fail(res, "shared_dup_probe_test")
    _write(self.ws / "packages/alpha/src/lib.rs", "pub fn alpha_ok() {}\n")
    _write(
        self.ws / "packages/alpha/Cargo.toml",
        '[package]\nname = "impromptu_alpha"\nversion = "0.1.0"\nedition ='
        ' "2021"\n\n[lints]\nworkspace = true\n\n'
        '[dependencies]\nimpromptu_beta = { path = "../beta" }\n',
    )
    res = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/alpha/Cargo.toml"),
        extra_env=base_env,
    )
    self._assert_fail(res, "boundary-l2-sibling-edge")
    _write(
        self.ws / "packages/alpha/Cargo.toml",
        '[package]\nname = "impromptu_alpha"\nversion = "0.1.0"\nedition ='
        ' "2021"\n\n[lints]\nworkspace = true\n\n'
        "[dependencies]\nserde = { workspace = true }\n",
    )

    # 5. Fail-closed fallback to full --strict on tools/verify/, Cargo.toml,
    #    BUILD, core/, imp/, empty --files, and non-VCS (even STRICT_ARCH=0).
    _write(self.ws / "clients/web/core/bad.js", "export const x = 1;\n")
    for fb_path in (
        "tools/verify/README.md",
        "Cargo.toml",
        "BUILD",
        "core/src/lib.rs",
        "imp/src/lib.rs",
        "",
    ):
      res = self._run_doctor(
          extra_args=("--changed-only", "--files", fb_path),
          extra_env={**base_env, "STRICT_ARCH": "0"},
      )
      self._assert_fail(res, "clients/web/core/bad.js")
      self.assertIn("falling back to full --strict", res.stdout)
    res = self._run_doctor(
        extra_args=("--changed-only",),
        extra_env={**base_env, "STRICT_ARCH": "0"},
    )
    self._assert_fail(res, "clients/web/core/bad.js")
    self.assertIn("falling back to full --strict", res.stdout)

    # 6. Monorepo workspace manifest auto-detection (ignores pyc/annotations).
    vcs_dir = self.tmp / (".c" + "itc")
    depot_prefix = "//de" + "pot/" + self.ws.relative_to(self.tmp).as_posix()
    _write(
        vcs_dir / "manifest",
        (
            "ANNOTATION\tnote\n"
            f"FILE\t{depot_prefix}/tools/verify/__pycache__/x.pyc\n"
            f"FILE\t{depot_prefix}/plugins/alpha/src/lib.rs\n"
        ),
    )
    res = self._run_doctor(extra_args=("--changed-only",), extra_env=base_env)
    self._assert_pass(res)
    self.assertIn("--changed-only: 1 file(s)", res.stdout)
    _write(vcs_dir / "manifest", "ANNOTATION\tnote\n")
    res = self._run_doctor(extra_args=("--changed-only",), extra_env=base_env)
    self._assert_pass(res)
    self.assertIn("0 changed files detected", res.stdout)
    # Full --strict still catches untouched clients/web/core/bad.js.
    res = self._run_doctor(extra_env=base_env)
    self._assert_fail(res, "clients/web/core/bad.js")

  def test_collect_rust_typed_edge_kinds_resolves_cross_file_const(
      self,
  ) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")
    _write(
        self.ws / "state/store/src/consts.rs",
        'pub const EDGE_CUSTOM /* note */ : &str = "custom_link";\n',
    )
    _write(
        self.ws / "state/store/src/edge.rs",
        (
            "impl TypedEdge for CustomEdge {\n"
            "  const KIND: &'static str = EDGE_CUSTOM;\n"
            "}\n"
            "impl TypedEdge for LitEdge {\n"
            '  const KIND: &\'static str = "lit_link";\n'
            "}\n"
        ),
    )
    kinds = pg._collect_rust_registered_typed_edge_kinds(self.ws)
    self.assertIn("custom_link", kinds)
    self.assertIn("lit_link", kinds)

  def test_r8_rust_allow_and_compiler_lint_parity_gates(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")

    # Positive Rust cases: comments, strings, strictly test-only cfg/cfg_attr.
    clean_rs = (
        "// #[allow(dead_code)] in comment is fine\n"
        'pub const S: &str = "#[allow(unused)]";\n'
        'pub const R: &str = r#"#![allow(clippy::all)]"#;\n'
        "#[cfg_attr(test, allow(dead_code))]\n"
        "pub fn ok() {}\n"
        "#[cfg(test)]\n"
        "mod tests {\n"
        "    #[allow(dead_code)]\n"
        "    fn helper() {}\n"
        "}\n"
        "#[cfg(all(test, unix))]\n"
        "#[expect(unused_variables)]\n"
        "fn unix_test_only() {}\n"
    )
    self.assertEqual(
        pg.scan_rust_prod_allows("state/store/src/ok.rs", clean_rs), []
    )

    # Negative Rust cases: single/multi-line, inner, expect, non-test cfg.
    for label, snippet in (
        ("dead_code", "#[allow(dead_code)]\nfn f() {}\n"),
        ("unused", "#[allow(unused)]\nfn f() {}\n"),
        ("inner_clippy", "#![allow(clippy::too_many_arguments)]\n"),
        (
            "multiline",
            "#[\n  allow(\n    clippy::needless_return,\n  )\n]\nfn f() {}\n",
        ),
        ("comment_split", "#[allow /* c */ (unused)]\nfn f() {}\n"),
        ("comment_before", "#[/* c */ allow(unused)]\nfn f() {}\n"),
        ("expect", "#[expect(dead_code)]\nfn f() {}\n"),
        (
            "cfg_not_test",
            "#[cfg(not(test))]\n#[allow(dead_code)]\nfn f() {}\n",
        ),
        (
            "cfg_any_test",
            "#[cfg(any(test, unix))]\n#[allow(dead_code)]\nfn f() {}\n",
        ),
        (
            "cfg_attr_not_test",
            "#[cfg_attr(not(test), allow(unused))]\nfn f() {}\n",
        ),
        (
            "cfg_attr_nested",
            (
                "#[cfg_attr(unix, cfg_attr(not(test), expect(dead_code)))]\n"
                "fn f() {}\n"
            ),
        ),
    ):
      with self.subTest(rust_allow=label):
        hits = pg.scan_rust_prod_allows("state/store/src/bad.rs", snippet)
        self.assertEqual(len(hits), 1, (label, hits))
        self.assertEqual(hits[0][0], "hygiene-rust-allow")

    # End-to-end through doctor.sh: test files may keep #[allow], while prod
    # Rust suppressions hard-fail even under STRICT_ARCH=0.
    _write(
        self.ws / "state/store/tests/allow_ok_test.rs",
        "#[allow(dead_code)]\nfn unused_helper() {}\n#[test]\nfn t_ok() {}\n",
    )
    self._assert_pass(self._run_doctor())

    orig_store_lib = (self.ws / "state/store/src/lib.rs").read_text(
        encoding="utf-8"
    )
    _write(
        self.ws / "state/store/src/lib.rs",
        "#[\n  allow(unused)\n]\npub fn bad() {}\n",
    )
    res_audit = self._run_doctor(strict=False, extra_env={"STRICT_ARCH": "0"})
    self._assert_fail(res_audit, "hygiene-rust-allow")
    _write(self.ws / "state/store/src/lib.rs", orig_store_lib)

    # Compiler-lint parity: missing member [lints] fails closed even with
    # STRICT_ARCH=0.
    orig_store = (self.ws / "state/store/Cargo.toml").read_text(
        encoding="utf-8"
    )
    _write(
        self.ws / "state/store/Cargo.toml",
        orig_store.replace("[lints]\nworkspace = true\n\n", ""),
    )
    self._assert_fail(
        self._run_doctor(strict=False, extra_env={"STRICT_ARCH": "0"}),
        "compiler-lint-parity",
    )
    _write(self.ws / "state/store/Cargo.toml", orig_store)

    # Frozen protected-root manifests (core/Cargo.toml, imp/Cargo.toml, and
    # imp/tests/common/Cargo.toml) may temporarily omit `[lints] workspace =
    # true`, while hygiene-rust-allow still enforces 0 violations across
    # core/ and imp/, and every non-protected member (including newly added
    # packages/* crates and tools/eval/) must declare
    # `[lints] workspace = true`.
    orig_core_cargo = (self.ws / "core/Cargo.toml").read_text(encoding="utf-8")
    orig_imp_cargo = (self.ws / "imp/Cargo.toml").read_text(encoding="utf-8")
    orig_root = (self.ws / "Cargo.toml").read_text(encoding="utf-8")
    orig_arch = (self.ws / "ARCHITECTURE.md").read_text(encoding="utf-8")
    orig_plugins_md = (self.ws / "packages/README.md").read_text(
        encoding="utf-8"
    )
    _write(
        self.ws / "core/Cargo.toml",
        orig_core_cargo.replace("\n[lints]\nworkspace = true\n", ""),
    )
    _write(
        self.ws / "imp/Cargo.toml",
        orig_imp_cargo.replace(
            "[lints]\nworkspace = true\n",
            '[lints.rust]\nunexpected_cfgs = { level = "warn", '
            "check-cfg = ['cfg(split_store_sqlite)'] }\n",
        ),
    )
    _write(
        self.ws / "imp/tests/common/Cargo.toml",
        '[package]\nname = "imp_test_common"\nversion = "0.1.0"\n'
        'edition = "2021"\n',
    )
    _write(self.ws / "imp/tests/common/src/lib.rs", "pub fn helper() {}\n")
    _write(
        self.ws / "Cargo.toml",
        orig_root.replace(
            'members = ["core", "imp", "state/*", "packages/*"]',
            'members = ["core", "imp", "imp/tests/common", "state/*",'
            ' "packages/*"]',
        ),
    )
    _write(
        self.ws / "ARCHITECTURE.md",
        orig_arch
        + "-   `imp/tests/common/` (`imp_test_common`): Test helpers.\n",
    )
    self._assert_pass(self._run_doctor())

    orig_core_lib = (self.ws / "core/src/lib.rs").read_text(encoding="utf-8")
    orig_imp_lib = (self.ws / "imp/src/lib.rs").read_text(encoding="utf-8")
    _write(self.ws / "core/src/lib.rs", "#[allow(unused)]\npub fn ok() {}\n")
    _write(
        self.ws / "imp/src/lib.rs",
        "#[expect(dead_code)]\npub fn run() {}\n",
    )
    _write(
        self.ws / "clients/mobile/push-relay/src/bad.rs",
        "#[allow(dead_code)]\npub fn relay_bad() {}\n",
    )
    res_prot = self._run_doctor()
    self._assert_fail(res_prot, "hygiene-rust-allow")
    self._assert_fail(res_prot, "core/src/lib.rs:1")
    self._assert_fail(res_prot, "imp/src/lib.rs:1")
    self._assert_fail(res_prot, "clients/mobile/push-relay/src/bad.rs:1")
    _write(self.ws / "core/src/lib.rs", orig_core_lib)
    _write(self.ws / "imp/src/lib.rs", orig_imp_lib)
    shutil.rmtree(self.ws / "clients/mobile/push-relay")

    _write(
        self.ws / "packages/extra/Cargo.toml",
        '[package]\nname = "impromptu_extra"\nversion = "0.1.0"\n'
        'edition = "2021"\n',
    )
    _write(self.ws / "packages/extra/src/lib.rs", "pub fn extra_ok() {}\n")
    _write(
        self.ws / "packages/extra/tests/extra_test.rs",
        "#[test]\nfn extra_smoke() {}\n",
    )
    _write(self.ws / "packages/extra/README.md", "# extra\n")
    _write(
        self.ws / "ARCHITECTURE.md",
        orig_arch
        + "-   `imp/tests/common/` (`imp_test_common`): Test helpers.\n"
        + "-   `packages/extra/` (`impromptu_extra`): Extra.\n",
    )
    _write(
        self.ws / "packages/README.md",
        orig_plugins_md
        + "-   **`extra`** (`packages/extra/`): Fixture extra plugin.\n",
    )
    res_new_plugin = self._run_doctor()
    self._assert_fail(res_new_plugin, "compiler-lint-parity")
    self._assert_fail(res_new_plugin, "packages/extra/Cargo.toml")

    _write(
        self.ws / "packages/extra/Cargo.toml",
        '[package]\nname = "impromptu_extra"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints.rust]\nunused_lifetimes = "warn"\n',
    )
    res_override = self._run_doctor()
    self._assert_fail(res_override, "compiler-lint-parity")
    self._assert_fail(res_override, "packages/extra/Cargo.toml")

    _write(
        self.ws / "packages/extra/Cargo.toml",
        '[package]\nname = "impromptu_extra"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints]\nworkspace = true\n',
    )
    self._assert_pass(self._run_doctor())

    # Non-protected members (tools/eval/, imp/extra/) are never carved out.
    _write(
        self.ws / "tools/eval/Cargo.toml",
        '[package]\nname = "impromptu_eval"\nversion = "0.1.0"\n'
        'edition = "2021"\n',
    )
    _write(self.ws / "tools/eval/src/lib.rs", "pub fn eval_ok() {}\n")
    _write(
        self.ws / "imp/extra/Cargo.toml",
        '[package]\nname = "imp_extra"\nversion = "0.1.0"\nedition = "2021"\n',
    )
    _write(self.ws / "imp/extra/src/lib.rs", "pub fn extra() {}\n")
    _write(
        self.ws / "Cargo.toml",
        orig_root.replace(
            'members = ["core", "imp", "state/*", "packages/*"]',
            'members = ["core", "imp", "imp/tests/common", "imp/extra",'
            ' "tools/eval", "state/*", "packages/*"]',
        ),
    )
    _write(
        self.ws / "ARCHITECTURE.md",
        orig_arch
        + "-   `tools/eval/` (`impromptu_eval`): Eval.\n"
        + "-   `imp/extra/` (`imp_extra`): Extra.\n"
        + "-   `imp/tests/common/` (`imp_test_common`): Test helpers.\n"
        + "-   `packages/extra/` (`impromptu_extra`): Extra.\n",
    )
    res_other = self._run_doctor()
    self._assert_fail(res_other, "compiler-lint-parity")
    self._assert_fail(res_other, "tools/eval/Cargo.toml")
    self._assert_fail(res_other, "imp/extra/Cargo.toml")
    for carved in (
        "core/Cargo.toml",
        "imp/Cargo.toml",
        "imp/tests/common/Cargo.toml",
    ):
      self.assertNotIn(carved, res_other.stdout + res_other.stderr)

    shutil.rmtree(self.ws / "packages/extra")
    shutil.rmtree(self.ws / "imp/tests/common")
    shutil.rmtree(self.ws / "imp/extra")
    shutil.rmtree(self.ws / "tools/eval")
    _write(self.ws / "core/Cargo.toml", orig_core_cargo)
    _write(self.ws / "imp/Cargo.toml", orig_imp_cargo)
    _write(self.ws / "Cargo.toml", orig_root)
    _write(self.ws / "ARCHITECTURE.md", orig_arch)
    _write(self.ws / "packages/README.md", orig_plugins_md)

    # Standalone clients/mobile/rust/Cargo.toml and clients/mobile/push-relay/Cargo.toml parity,
    # plus clients/mobile/push-relay/ hygiene-rust-allow positive (tests/ & target/) and
    # negative (src/ #[allow] & #[expect]) cases.
    for sa_dir, sa_pkg in (
        ("clients/mobile/rust", "impromptu_mobile"),
        ("clients/mobile/push-relay", "impromptu_push_relay"),
    ):
      sa_cargo_rel = f"{sa_dir}/Cargo.toml"
      sa_ok = (
          f'[package]\nname = "{sa_pkg}"\nversion = "0.1.0"\n'
          'edition = "2021"\n\n'
          "[lints]\nworkspace = true\n\n"
          '[workspace]\nresolver = "2"\n\n'
          "[workspace.lints.rust]\n"
          'unsafe_op_in_unsafe_fn = "deny"\n\n'
          "[workspace.lints.clippy]\n"
          'todo = "deny"\n'
      )
      _write(self.ws / sa_cargo_rel, sa_ok)
      _write(self.ws / f"{sa_dir}/src/lib.rs", "pub fn ok() {}\n")
      _write(
          self.ws / f"{sa_dir}/tests/allow_ok_test.rs",
          f"#[allow(dead_code)]\nfn helper() {{}}\n"
          f"#[test]\nfn {sa_pkg}_allow_ok() {{}}\n",
      )
      _write(
          self.ws / f"{sa_dir}/target/generated.rs",
          "#[allow(dead_code)]\npub fn generated() {}\n",
      )
      self._assert_pass(self._run_doctor())

      _write(
          self.ws / f"{sa_dir}/src/bad_allow.rs",
          "#[allow(dead_code)]\npub fn bad_allow() {}\n",
      )
      _write(
          self.ws / f"{sa_dir}/src/bad_expect.rs",
          "#[expect(unused_variables)]\npub fn bad_expect() {}\n",
      )
      res_sa_allow = self._run_doctor()
      self._assert_fail(res_sa_allow, "hygiene-rust-allow")
      self._assert_fail(res_sa_allow, f"{sa_dir}/src/bad_allow.rs:1")
      self._assert_fail(res_sa_allow, f"{sa_dir}/src/bad_expect.rs:1")
      self.assertNotIn(
          f"{sa_dir}/tests/allow_ok_test.rs",
          res_sa_allow.stdout + res_sa_allow.stderr,
      )
      self.assertNotIn(
          f"{sa_dir}/target/generated.rs",
          res_sa_allow.stdout + res_sa_allow.stderr,
      )
      (self.ws / f"{sa_dir}/src/bad_allow.rs").unlink()
      (self.ws / f"{sa_dir}/src/bad_expect.rs").unlink()

      _write(
          self.ws / sa_cargo_rel,
          sa_ok.replace("[lints]\nworkspace = true\n\n", ""),
      )
      res_sa_no_lints = self._run_doctor()
      self._assert_fail(res_sa_no_lints, "compiler-lint-parity")
      self._assert_fail(res_sa_no_lints, sa_cargo_rel)
      _write(
          self.ws / sa_cargo_rel,
          sa_ok.replace('todo = "deny"\n', 'todo = "warn"\n'),
      )
      res_sa_drift = self._run_doctor()
      self._assert_fail(res_sa_drift, "compiler-lint-parity")
      self._assert_fail(res_sa_drift, sa_cargo_rel)
      self._assert_fail(res_sa_drift, "must match root Cargo.toml")
      shutil.rmtree(self.ws / "clients/mobile")

    # Root Cargo.toml forbidden `allow` level and missing clippy table.
    _write(
        self.ws / "Cargo.toml",
        orig_root.replace(
            'unsafe_op_in_unsafe_fn = "deny"',
            'unsafe_op_in_unsafe_fn = "allow"',
        ),
    )
    self._assert_fail(self._run_doctor(), "forbidden `allow` level")
    _write(
        self.ws / "Cargo.toml",
        orig_root.replace('[workspace.lints.clippy]\ntodo = "deny"\n\n', ""),
    )
    self._assert_fail(
        self._run_doctor(), "missing or empty `[workspace.lints.clippy]`"
    )
    _write(self.ws / "Cargo.toml", orig_root)

  def test_w0_unbundling_monotonic_ratchets(self) -> None:
    """Verifies W0 OSS plugin-edge, UI-macro, TS cross-import, and top-level dir ratchets."""
    arch_bin = self.tmp / "fake_arch_imp"
    _write_exec(arch_bin, "#!/usr/bin/env bash\nexit 0\n")
    base_env = {"IMP_ARCH_BIN": str(arch_bin)}
    _write(
        self.ws / "packages/turn/Cargo.toml",
        '[package]\nname = "impromptu_turn"\nversion = "0.1.0"\nedition ='
        ' "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(self.ws / "packages/turn/src/lib.rs", "pub fn turn_ok() {}\n")
    _write(
        self.ws / "packages/turn/plugin.toml",
        'name = "turn"\nversion = "0.1.0"\nrpc_version = 1\n',
    )
    _write(self.ws / "packages/turn/README.md", "# Turn\n")
    _write(
        self.ws / "packages/turn/tests/turn_test.rs",
        "#[test]\nfn w0_turn_smoke_test() {}\n",
    )
    _write(
        self.ws / "packages/alpha/Cargo.toml",
        '[package]\nname = "impromptu_alpha"\nversion = "0.1.0"\nedition ='
        ' "2021"\n\n[lints]\nworkspace = true\n\n'
        '[dependencies]\nimpromptu_turn = { path = "../turn" }\n',
    )
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        'const MANIFEST: &str = include_str!("../plugin.toml");\n'
        "pub fn alpha_ok() -> &'static str { MANIFEST }\n",
    )
    _write(
        self.ws / "packages/alpha/plugin.toml",
        'name = "alpha"\nversion = "0.1.0"\nrpc_version = 1\n',
    )
    _write(self.ws / "packages/alpha/README.md", "# Alpha\n")
    _write(
        self.ws / "packages/alpha/tests/alpha_test.rs",
        "#[test]\nfn w0_alpha_smoke_test() {}\n",
    )
    _write(
        self.ws / "ARCHITECTURE.md",
        (self.ws / "ARCHITECTURE.md").read_text(encoding="utf-8")
        + "- `packages/turn/` (`impromptu_turn`): Turn.\n"
        + "- `packages/alpha/` (`impromptu_alpha`): Alpha.\n",
    )
    _write(
        self.ws / "packages/README.md",
        (self.ws / "packages/README.md").read_text(encoding="utf-8")
        + "-   **`turn`** (`packages/turn/`): Fixture turn plugin.\n"
        + "-   **`alpha`** (`packages/alpha/`): Fixture alpha plugin.\n",
    )
    _write(
        self.ws / "tools/verify/arch_ratchet.toml",
        "schema_version = 1\n\n[unbundling_ratchets]\n"
        "oss_plugin_edges_total = 64\n"
        "oss_l2_sibling_dep_edges = 4\n"
        "oss_plugin_edges_to_turn = 26\n"
        "oss_plugin_edges_to_store = 21\n"
        "oss_plugin_edges_to_agents = 10\n"
        "oss_plugin_edges_to_models = 4\n"
        "oss_plugin_edges_to_shell = 2\n"
        "oss_plugin_edges_to_knowledge = 1\n"
        "oss_plugin_ui_include_macros = 147\n"
        "oss_cross_plugin_ts_imports = 0\n",
    )
    self._assert_pass(self._run_doctor(extra_env=base_env))

    # 0. Retired agents/ and packages/agents/ dirs plus stray top-level OSS dirs
    # fail closed under the canonical 9-dir OSS root invariant.
    for bad_rel, needle in (
        ("agents", "retired top-level agents/ directory exists"),
        ("packages/agents", "retired packages/agents/ directory exists"),
        ("stray_top", "unexpected top-level OSS directory"),
    ):
      bad_dir = self.ws / bad_rel
      bad_dir.mkdir(parents=True)
      try:
        self._assert_fail(self._run_doctor(extra_env=base_env), needle)
      finally:
        bad_dir.rmdir()

    # 1. Raising ceiling above locked W0 baseline fails closed.
    _write(
        self.ws / "tools/verify/arch_ratchet.toml",
        "schema_version = 1\n\n[unbundling_ratchets]\n"
        "oss_plugin_edges_total = 65\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env), "boundary-ratchet-ceiling"
    )

    # 2. Lowering edge ceiling below live edge count fails closed.
    _write(
        self.ws / "tools/verify/arch_ratchet.toml",
        "schema_version = 1\n\n[unbundling_ratchets]\n"
        "oss_plugin_edges_total = 0\n"
        "oss_plugin_edges_to_turn = 0\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env), "boundary-plugin-edge-ratchet"
    )

    # 3. UI include_bytes!/include_str! macro count fails past ratchet.
    _write(
        self.ws / "tools/verify/arch_ratchet.toml",
        "schema_version = 1\n\n[unbundling_ratchets]\n"
        "oss_plugin_ui_include_macros = 0\n",
    )
    # Non-UI include_str!("../plugin.toml") must not trigger UI-macro count.
    self._assert_pass(self._run_doctor(extra_env=base_env))
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        'const ASSET: &[u8] = include_bytes!("../ui/dist/index.js");\n'
        "pub fn alpha_ok() -> usize { ASSET.len() }\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env), "boundary-ui-include-ratchet"
    )
    _write(
        self.ws / "packages/alpha/src/lib.rs",
        "pub fn alpha_ok() {}\n",
    )
    _write(
        self.ws / "tools/verify/arch_ratchet.toml",
        "schema_version = 1\n\n[unbundling_ratchets]\n"
        "oss_plugin_ui_include_macros = 147\n",
    )

    # 4. Cross-plugin TS import fails closed even via side-effect import.
    _write(
        self.ws / "packages/alpha/ui/index.ts",
        "import '../../turn/ui/panel.js';\n",
    )
    res_ts = self._run_doctor(
        extra_args=("--ui-only", "--skip-build-fe", "--strict"),
        extra_env=base_env,
    )
    self._assert_fail(res_ts, "boundary-cross-plugin-ts-ratchet")
    (self.ws / "packages/alpha/ui/index.ts").unlink()

    # 5. Forbidden top-level junk drawer directory fails closed.
    (self.ws / "utils").mkdir(exist_ok=True)
    try:
      self._assert_fail(
          self._run_doctor(extra_env=base_env), "boundary-no-contracts-dir"
      )
    finally:
      shutil.rmtree(self.ws / "utils", ignore_errors=True)

  def test_w2_core_pure_traits_io_and_intra_isolation(self) -> None:
    arch_bin = self.tmp / "fake_arch_imp"
    _write_exec(arch_bin, "#!/usr/bin/env bash\nexit 0\n")
    base_env = {
        "IMPROMPTU_OWNER_APPROVED_CORE": "1",
        "IMP_ARCH_BIN": str(arch_bin),
    }
    _write(
        self.ws / "core/src/lib.rs",
        "pub mod agent;\n"
        "pub mod pkg;\n"
        "pub mod protocol;\n"
        "pub mod state;\n"
        "pub mod tool;\n"
        "pub mod types;\n",
    )
    _write(self.ws / "core/src/types.rs", "pub struct AgentId(String);\n")
    _write(self.ws / "core/src/tool/mod.rs", "pub struct ToolSpec;\n")
    _write(
        self.ws / "core/src/state/mod.rs",
        "use crate::tool::ToolSpec;\npub trait StoreBackend {}\n",
    )
    _write(
        self.ws / "core/src/agent/mod.rs",
        "pub enum CompactionTrigger { TurnDone }\n",
    )
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use crate::tool::ToolSpec;\npub trait Protocol {}\n",
    )
    _write(
        self.ws / "core/src/pkg/mod.rs",
        "use crate::agent::CompactionTrigger;\n"
        "use crate::tool::ToolSpec;\n"
        "pub struct PackageManifest;\n",
    )
    self._assert_pass(self._run_doctor(extra_env=base_env))

    # 1. Pure-traits I/O denylist catches direct and grouped std/tokio I/O.
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use std::{\n  collections::BTreeMap,\n  fs,\n};\npub trait"
        " Protocol {}\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env),
        "pure core::protocol must not use `std::fs`",
    )
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use tokio::{sync::Notify, net::TcpStream};\npub trait Protocol {}\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env),
        "pure core::protocol must not use `tokio::net`",
    )
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use crate::tool::ToolSpec;\npub trait Protocol {}\n",
    )

    # 2. Intra-core isolation blocks state<->agent<->protocol and
    # pkg->state/protocol.
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use crate::{types::AgentId, state::StoreBackend};\npub trait"
        " Protocol {}\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env),
        "forbidden intra-core import `core::protocol` -> `core::state`",
    )
    _write(
        self.ws / "core/src/pkg/mod.rs",
        "use crate::protocol::Protocol;\npub struct PackageManifest;\n",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env),
        "forbidden intra-core import `core::pkg` -> `core::protocol`",
    )
    _write(
        self.ws / "core/src/pkg/mod.rs",
        "use crate::agent::CompactionTrigger;\n"
        "use crate::tool::ToolSpec;\n"
        "pub struct PackageManifest;\n",
    )
    _write(
        self.ws / "core/src/protocol/mod.rs",
        "use crate::tool::ToolSpec;\npub trait Protocol {}\n",
    )

    # 3. core::ui and core::skill are strictly banned.
    _write(self.ws / "core/src/ui/mod.rs", "pub struct Bad;\n")
    self._assert_fail(
        self._run_doctor(extra_env=base_env),
        "Forbidden path in core/: core/src/ui",
    )
    shutil.rmtree(self.ws / "core/src/ui", ignore_errors=True)

  def test_w3_1b_ui_manifest_arch_freshness_and_view_safety_parity(
      self,
  ) -> None:
    """Verifies clients/web/manifest/src freshness, Mock* scan, and view-safety-parity."""
    fake_bin = self.tmp / "w3_1b_bin"
    cargo_log = self.tmp / "cargo_build.log"
    arch_log = self.tmp / "arch_prebuilt.log"
    arch_bin = self.tmp / "fake_arch_imp"
    built_imp = self.ws / "target/debug/imp"
    _write_exec(
        arch_bin,
        f'#!/usr/bin/env bash\necho "$*" >> "{arch_log}"\nexit 0\n',
    )
    # Shadow any host `imp` on PATH so _arch_is_fresh cannot fall back to it.
    _write_exec(fake_bin / "imp", "#!/usr/bin/env bash\nexit 1\n")
    _write_exec(
        fake_bin / "cargo",
        "#!/usr/bin/env bash\n"
        'if [[ "${1:-}" == "build" ]]; then\n'
        f'  echo "$*" >> "{cargo_log}"\n'
        f'  out="${{CARGO_TARGET_DIR:-{self.ws}/target}}/debug/imp"\n'
        '  mkdir -p "$(dirname "${out}")"\n'
        '  printf \'#!/usr/bin/env bash\\nexit 0\\n\' > "${out}"\n'
        '  chmod +x "${out}"\n'
        "fi\n"
        "exit 0\n",
    )
    path_override = f"{fake_bin}:{self.stub_bin}:{os.environ.get('PATH', '')}"
    base_env = {
        "BASH_ENV": "",
        "IMP_BIN": "",
        "CARGO_TARGET_DIR": "",
        "IMP_ARCH_SKIP_PATH": "0",
        "IMP_ARCH_BIN": str(arch_bin),
    }

    _write(self.ws / "tools/verify/arch_ratchet.toml", "[ratchet]\n")
    _write(
        self.ws / "clients/web/manifest/Cargo.toml",
        '[package]\nname = "impromptu_ui_manifest"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(self.ws / "clients/web/manifest/src/lib.rs", "pub mod arch_pages;\n")
    _write(self.ws / "clients/web/manifest/src/arch_pages.rs", "pub fn pages_ok() {}\n")
    _write(self.ws / "clients/web/manifest/src/blocks.rs", "pub fn blocks_ok() {}\n")
    _write(
        self.ws / "clients/web/manifest/src/shortcuts/manifest.rs",
        "pub fn shortcuts_ok() {}\n",
    )
    _write(
        self.ws / "clients/web/manifest/src/views_validate/spec.rs",
        "pub fn spec_ok() {}\n",
    )

    consts = {
        "PROTO_SEGMENTS": ("__proto__", "prototype", "constructor"),
        "DENIED_CAP_PREFIXES": ("shell", "fs"),
        "UI_BARE_CAPS": ("ui.read",),
        "FORBIDDEN_SANDBOX_CAPS": ("shell",),
        "DISALLOWED_CMD_CAPS": ("shell",),
        "SHELL_RESERVED_PAGES": ("home",),
        "PROTECTED_DOMAIN_KINDS": ("task",),
        "DISALLOWED_PROP_KEYS": ("dangerouslySetInnerHTML",),
    }
    py_lines = [
        f"{name} = frozenset({list(vals)!r})\n"
        for name, vals in consts.items()
    ]
    _write(
        self.ws / "clients/web/skills/construct-view/scripts/validate_view.py",
        "".join(py_lines),
    )

    def _rs_validator(
        denied: tuple[str, ...] = ("shell", "fs"),
        wildcard_guard: bool = True,
    ) -> str:
      lines = []
      for name, vals in consts.items():
        items = denied if name == "DENIED_CAP_PREFIXES" else vals
        joined = ", ".join(f'"{v}"' for v in items)
        lines.append(f"const {name}: &[&str] = &[{joined}];\n")
      wc = ' || cap.ends_with(":*")' if wildcard_guard else ""
      lines.append(
          "fn is_denied_surface_capability(cap: &str) -> bool {\n"
          '    cap == "plugin.action"'
          f"{wc}\n"
          '        || cap.starts_with("tools.call:")\n'
          "        || DENIED_CAP_PREFIXES.iter().any(|p| cap == *p)\n"
          "}\n"
      )
      return "".join(lines)

    _write(
        self.ws / "packages/views/Cargo.toml",
        '[package]\nname = "impromptu_views"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(self.ws / "packages/views/README.md", "# Views\n")
    _write(self.ws / "packages/views/tests/smoke.rs", "// smoke\n")
    _write(self.ws / "packages/views/src/validate.rs", _rs_validator())
    _write(self.ws / "clients/web/manifest/src/views_validate.rs", _rs_validator())
    _write(
        self.ws / "packages/README.md",
        (self.ws / "packages/README.md").read_text(encoding="utf-8")
        + "-   **`views`** (`packages/views/`): Fixture views plugin.\n",
    )
    _write(
        self.ws / "ARCHITECTURE.md",
        (self.ws / "ARCHITECTURE.md").read_text(encoding="utf-8")
        + "-   `packages/views/` (`impromptu_views`): Fixture views.\n",
    )

    def _reset_fresh(bin_mtime: float) -> None:
      cargo_log.unlink(missing_ok=True)
      arch_log.unlink(missing_ok=True)
      built_imp.unlink(missing_ok=True)
      os.utime(arch_bin, (bin_mtime, bin_mtime))

    # 1. Fresh IMP_ARCH_BIN is reused and matching validators pass.
    base_t = arch_bin.stat().st_mtime + 60
    _reset_fresh(base_t)
    self._assert_pass(
        self._run_doctor(extra_env=base_env, path_override=path_override)
    )
    self.assertFalse(cargo_log.exists(), "fresh IMP_ARCH_BIN must be reused")
    self.assertIn("--check", arch_log.read_text(encoding="utf-8"))

    # 2. _arch_is_fresh rejects IMP_ARCH_BIN older than clients/web/manifest files
    #    (top-level, nested, and Cargo.toml).
    for idx, rel in enumerate((
        "clients/web/manifest/src/arch_pages.rs",
        "clients/web/manifest/src/shortcuts/manifest.rs",
        "clients/web/manifest/Cargo.toml",
    )):
      bin_t = base_t + (idx + 1) * 100
      _reset_fresh(bin_t)
      os.utime(self.ws / rel, (bin_t + 20, bin_t + 20))
      self._assert_pass(
          self._run_doctor(extra_env=base_env, path_override=path_override)
      )
      self.assertTrue(
          cargo_log.exists(), f"newer {rel} must trigger cargo build"
      )
      if arch_log.exists():
        self.assertNotIn("--check", arch_log.read_text(encoding="utf-8"))

    # 3. DOCTOR_TOUCHED_ARCH_SRC bypasses even a strictly newer IMP_ARCH_BIN.
    for rel in (
        "clients/web/manifest/src/blocks.rs",
        "clients/web/manifest/src/shortcuts/manifest.rs",
        "clients/web/manifest/src/views_validate/spec.rs",
        "clients/web/manifest/Cargo.toml",
    ):
      _reset_fresh(base_t + 1000)
      self._assert_pass(
          self._run_doctor(
              extra_args=("--changed-only", "--files", rel),
              extra_env=base_env,
              path_override=path_override,
          )
      )
      self.assertTrue(
          cargo_log.exists(),
          f"--changed-only touching {rel} must bypass IMP_ARCH_BIN",
      )
      self.assertFalse(
          arch_log.exists(),
          f"IMP_ARCH_BIN must not run when {rel} is touched",
      )

    # 4. Constant drift in clients/web/manifest/src/views_validate.rs is not masked by
    #    a clean packages/views/src/validate.rs (including --changed-only).
    _write(
        self.ws / "clients/web/manifest/src/views_validate.rs",
        _rs_validator(denied=("shell",)),
    )
    res = self._run_doctor(
        extra_args=(
            "--changed-only",
            "--files",
            "clients/web/manifest/src/views_validate.rs",
        ),
        extra_env=base_env,
        path_override=path_override,
    )
    self._assert_fail(res, "[view-safety-parity]")
    self.assertIn("clients/web/manifest/src/views_validate.rs", res.stdout + res.stderr)
    self.assertIn("DENIED_CAP_PREFIXES", res.stdout + res.stderr)

    # 5. Predicate guard drop in clients/web/manifest/src/views_validate.rs is not
    #    masked by packages/views/src/validate.rs's clean definition.
    _write(
        self.ws / "clients/web/manifest/src/views_validate.rs",
        _rs_validator(wildcard_guard=False),
    )
    res = self._run_doctor(extra_env=base_env, path_override=path_override)
    self._assert_fail(res, "[view-safety-parity]")
    self.assertIn("clients/web/manifest/src/views_validate.rs", res.stdout + res.stderr)
    self.assertIn("is_denied_surface_capability", res.stdout + res.stderr)
    _write(self.ws / "clients/web/manifest/src/views_validate.rs", _rs_validator())

    # 6. --changed-only on clients/web/manifest/src/ pairs with packages/views/.
    _write(
        self.ws / "packages/views/src/validate.rs",
        _rs_validator(denied=("shell",)),
    )
    res = self._run_doctor(
        extra_args=(
            "--changed-only",
            "--files",
            "clients/web/manifest/src/views_validate.rs",
        ),
        extra_env=base_env,
        path_override=path_override,
    )
    self._assert_fail(res, "[view-safety-parity]")
    self.assertIn("packages/views/src/validate.rs", res.stdout + res.stderr)

    # 7. Missing Python constant is reported once when both copies exist.
    _write(self.ws / "packages/views/src/validate.rs", _rs_validator())
    _write(
        self.ws / "clients/web/skills/construct-view/scripts/validate_view.py",
        "".join(l for l in py_lines if not l.startswith("UI_BARE_CAPS =")),
    )
    res = self._run_doctor(extra_env=base_env, path_override=path_override)
    self._assert_fail(res, "missing security constant `UI_BARE_CAPS`")
    self.assertEqual(
        (res.stdout + res.stderr).count(
            "missing security constant `UI_BARE_CAPS`"
        ),
        1,
    )
    _write(
        self.ws / "clients/web/skills/construct-view/scripts/validate_view.py",
        "".join(py_lines),
    )

    # 8. Post-dedup: clients/web/manifest/src/views_validate.rs alone still enforces
    #    parity after packages/views/src/validate.rs is removed.
    (self.ws / "packages/views/src/validate.rs").unlink()
    _write(
        self.ws / "clients/web/manifest/src/views_validate.rs",
        _rs_validator(denied=("shell",)),
    )
    res = self._run_doctor(extra_env=base_env, path_override=path_override)
    self._assert_fail(res, "clients/web/manifest/src/views_validate.rs")
    _write(self.ws / "clients/web/manifest/src/views_validate.rs", _rs_validator())

    # 9. Production Mock*/MOCK_ scan covers clients/web/manifest/src/.
    _write(
        self.ws / "clients/web/manifest/src/blocks.rs",
        "pub struct MockManifestBlock;\n",
    )
    self._assert_fail(
        self._run_doctor(
            extra_args=(
                "--changed-only",
                "--files",
                "clients/web/manifest/src/blocks.rs",
            ),
            extra_env=base_env,
            path_override=path_override,
        ),
        "MockManifestBlock",
    )
    self._assert_fail(
        self._run_doctor(extra_env=base_env, path_override=path_override),
        "MockManifestBlock",
    )

  def test_plugin_ui_raw_gz_budget_and_assets_parity_gate(self) -> None:
    # Standard zlib sets gzip XFL=2 for compresslevel=9 (exact 12,288/12,289 B
    # boundary). Debug zlib builds that vary compresslevel across processes
    # (XFL != 2) use >1 KiB fixture margins while still verifying the exact
    # reported (actual - 12288) delta.
    exact_zlib = gzip.compress(b"x" * 64, compresslevel=9, mtime=0)[8] == 2
    budget_gz = 12288
    ok_target = budget_gz if exact_zlib else 10240
    over_target = budget_gz + 1 if exact_zlib else 14336
    ignored_target = budget_gz + 1 if exact_zlib else 14336
    uncapped_target = 12500 if exact_zlib else 14336
    entropy = b"".join(
        base64.b64encode(hashlib.sha256(idx.to_bytes(4, "big")).digest())
        for idx in range(700)
    )

    def _make_raw_gz(
        target_gz: int, header: str, *, at_least: bool = False
    ) -> str:
      body = header.encode("utf-8") + b"/* " + entropy
      suffix = b" */\n"
      lo = len(header) + 3
      hi = len(body)
      while lo < hi:
        mid = (lo + hi) // 2
        if (
            len(gzip.compress(body[:mid] + suffix, compresslevel=9, mtime=0))
            < target_gz
        ):
          lo = mid + 1
        else:
          hi = mid
      if exact_zlib:
        for cand in range(
            max(len(header) + 3, lo - 4), min(len(body), lo + 12)
        ):
          payload = body[:cand] + suffix
          if len(gzip.compress(payload, compresslevel=9, mtime=0)) == target_gz:
            return payload.decode("ascii")
        raise AssertionError(f"failed to synthesize exact {target_gz}B raw-gz")
      if at_least:
        payload = body[:lo] + suffix
        self.assertGreaterEqual(
            len(gzip.compress(payload, compresslevel=9, mtime=0)), target_gz
        )
        return payload.decode("ascii")
      cand = max(len(header) + 3, lo - 1)
      payload = body[:cand] + suffix
      self.assertLessEqual(
          len(gzip.compress(payload, compresslevel=9, mtime=0)), target_gz
      )
      return payload.decode("ascii")

    def _assert_over_cap(
        res: subprocess.CompletedProcess[str], rel: str
    ) -> None:
      self._assert_fail(res, "[bundle-and-supply-chain]")
      self.assertIn(rel, res.stdout)
      match = re.search(
          rf"plugin UI asset '{re.escape(rel)}' (\d+)B raw-gz exceeds 12KiB"
          rf" \({budget_gz}B\) per-module cap \(\+(\d+)B\)",
          res.stdout,
      )
      self.assertIsNotNone(
          match, f"missing over-cap finding for {rel}:\n{res.stdout}"
      )
      assert match is not None
      actual_gz = int(match.group(1))
      delta_gz = int(match.group(2))
      self.assertEqual(delta_gz, actual_gz - budget_gz)
      if exact_zlib:
        self.assertEqual(actual_gz, budget_gz + 1)
        self.assertEqual(delta_gz, 1)
      else:
        self.assertGreater(actual_gz, budget_gz + 1024)

    fmap = (
        self.ws
        / "packages/flywheel/skills/flywheel/references/ui-feature-map.md"
    )
    _write(
        fmap,
        fmap.read_text(encoding="utf-8")
        + "packages/swarm/ui/\npackages/diff/ui/\n"
        + "packages/views/ui/\npackages/flywheel/ui/\n",
    )
    for plug in ("swarm", "diff", "views", "flywheel"):
      _write(
          self.ws / f"packages/{plug}/ui/tests/ok_cdp.test.ts",
          "export const ok = true;\n",
      )
      _write(
          self.ws / f"packages/{plug}/ui/mod.ts",
          "export const ok = true;\n",
      )

    # Subdirectories inside ui/dist/ must be ignored by both raw-gz and
    # [ui].assets parity checks.
    (self.ws / "packages/swarm/ui/dist/nested_dir").mkdir(
        parents=True, exist_ok=True
    )
    _write(
        self.ws / "packages/swarm/ui/dist/nested_dir/ignored.js",
        _make_raw_gz(
            ignored_target,
            "// Code generated by tsc from packages/swarm/ui/mod.ts."
            " DO NOT EDIT.\n",
            at_least=True,
        ),
    )

    swarm_js_hdr = (
        "// Code generated by tsc from packages/swarm/ui/mod.ts. DO NOT EDIT.\n"
    )
    diff_js_hdr = (
        "// Code generated by tsc from packages/diff/ui/mod.ts. DO NOT EDIT.\n"
    )
    views_js_hdr = (
        "// Code generated by tsc from packages/views/ui/mod.ts. DO NOT EDIT.\n"
    )
    fw_js_hdr = (
        "// Code generated by tsc from packages/flywheel/ui/mod.ts."
        " DO NOT EDIT.\n"
    )
    css_hdr = "@layer widgets { .ok { color: inherit; } }\n"

    # Baseline at exact 12,288 B raw-gz (or <= 10 KiB on debug zlib) across
    # swarm (JS + CSS), diff (JS + diff.css), and views (JS); flywheel > 12 KiB
    # is intentionally uncapped; diff/views/flywheel omit [ui].assets and are
    # ignored by parity.
    _write(
        self.ws / "packages/swarm/ui/dist/mod.js",
        _make_raw_gz(ok_target, swarm_js_hdr),
    )
    _write(
        self.ws / "packages/swarm/ui/dist/mod.css",
        _make_raw_gz(ok_target, css_hdr),
    )
    _write(
        self.ws / "packages/diff/ui/dist/mod.js",
        _make_raw_gz(ok_target, diff_js_hdr),
    )
    _write(
        self.ws / "packages/diff/ui/diff.css",
        _make_raw_gz(ok_target, css_hdr),
    )
    _write(
        self.ws / "packages/views/ui/dist/mod.js",
        _make_raw_gz(ok_target, views_js_hdr),
    )
    _write(
        self.ws / "packages/flywheel/ui/dist/mod.js",
        _make_raw_gz(uncapped_target, fw_js_hdr, at_least=True),
    )
    swarm_toml = self.ws / "packages/swarm/plugin.toml"
    swarm_toml_ok = (
        'name = "swarm"\n'
        'version = "0.1.0"\n'
        "rpc_version = 1\n"
        "[ui]\n"
        'entry = "ui/dist/mod.js"\n'
        'assets = ["ui/dist/mod.css", "ui/dist/mod.js"]\n'
    )
    _write(swarm_toml, swarm_toml_ok)
    for plug in ("diff", "views", "flywheel"):
      _write(
          self.ws / f"packages/{plug}/plugin.toml",
          f'name = "{plug}"\nversion = "0.1.0"\nrpc_version = 1\n'
          '[ui]\nentry = "ui/dist/mod.js"\n',
      )

    # 1. Passing raw-gz baseline + 1:1 [ui].assets passes in --ui-only and full.
    self._assert_pass(
        self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
    )
    self._assert_pass(self._run_doctor())

    # 2. Over-cap fixture (exact 12,289 B / +1B on deterministic zlib; >1 KiB
    #    over cap on debug zlib) fails across every capped surface with matching
    #    delta.
    over_cases = (
        (
            "packages/swarm/ui/dist/mod.js",
            _make_raw_gz(over_target, swarm_js_hdr, at_least=True),
            _make_raw_gz(ok_target, swarm_js_hdr),
        ),
        (
            "packages/swarm/ui/dist/mod.css",
            _make_raw_gz(over_target, css_hdr, at_least=True),
            _make_raw_gz(ok_target, css_hdr),
        ),
        (
            "packages/diff/ui/dist/mod.js",
            _make_raw_gz(over_target, diff_js_hdr, at_least=True),
            _make_raw_gz(ok_target, diff_js_hdr),
        ),
        (
            "packages/diff/ui/diff.css",
            _make_raw_gz(over_target, css_hdr, at_least=True),
            _make_raw_gz(ok_target, css_hdr),
        ),
        (
            "packages/views/ui/dist/mod.js",
            _make_raw_gz(over_target, views_js_hdr, at_least=True),
            _make_raw_gz(ok_target, views_js_hdr),
        ),
    )
    for rel, over_body, ok_body in over_cases:
      with self.subTest(over_cap=rel):
        target = self.ws / rel
        _write(target, over_body)
        try:
          res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
          _assert_over_cap(res, rel)
        finally:
          _write(target, ok_body)

    # 3. [ui].assets parity: missing, extra/stale, wrong prefix, duplicate,
    #    and empty array with non-empty ui/dist/ all fail under
    #    bundle-and-supply-chain.
    parity_cases = (
        (
            'assets = ["ui/dist/mod.js"]',
            "missing 1 ui/dist file(s): ui/dist/mod.css",
        ),
        (
            (
                'assets = ["ui/dist/mod.css", "ui/dist/mod.js",'
                ' "ui/dist/stale.js"]'
            ),
            (
                "extra/stale or non-`ui/dist/<file>` entry/entries:"
                " ui/dist/stale.js"
            ),
        ),
        (
            'assets = ["ui/dist/mod.css", "dist/mod.js"]',
            "extra/stale or non-`ui/dist/<file>` entry/entries: dist/mod.js",
        ),
        (
            'assets = ["ui/dist/mod.css", "ui/dist/mod.js", "ui/dist/mod.js"]',
            "duplicate entry/entries: ui/dist/mod.js",
        ),
        (
            "assets = []",
            "missing 2 ui/dist file(s): ui/dist/mod.css, ui/dist/mod.js",
        ),
    )
    for assets_line, needle in parity_cases:
      with self.subTest(assets_parity=assets_line):
        _write(
            swarm_toml,
            swarm_toml_ok.replace(
                'assets = ["ui/dist/mod.css", "ui/dist/mod.js"]', assets_line
            ),
        )
        try:
          res = self._run_doctor(extra_args=("--ui-only", "--skip-build-fe"))
          self._assert_fail(res, "[bundle-and-supply-chain]")
          self.assertIn("packages/swarm/plugin.toml", res.stdout)
          self.assertIn(needle, res.stdout)
        finally:
          _write(swarm_toml, swarm_toml_ok)

    # 4. --changed-only runs the gate on plugin UI/manifest edits and skips it
    #    on unrelated Rust-only edits.
    _write(
        self.ws / "packages/diff/ui/diff.css",
        _make_raw_gz(over_target, css_hdr, at_least=True),
    )
    _write(
        swarm_toml,
        swarm_toml_ok.replace(
            'assets = ["ui/dist/mod.css", "ui/dist/mod.js"]',
            'assets = ["ui/dist/mod.js"]',
        ),
    )
    res_rust = self._run_doctor(
        extra_args=("--changed-only", "--files", "state/store/src/lib.rs")
    )
    self._assert_pass(res_rust)
    self.assertIn("ui=0 rust=1", res_rust.stdout)

    res_css = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/diff/ui/diff.css")
    )
    _assert_over_cap(res_css, "packages/diff/ui/diff.css")

    res_toml = self._run_doctor(
        extra_args=("--changed-only", "--files", "packages/swarm/plugin.toml")
    )
    self._assert_fail(res_toml, "[bundle-and-supply-chain]")
    self.assertIn("packages/swarm/plugin.toml", res_toml.stdout)
    self.assertIn("missing 1 ui/dist file(s): ui/dist/mod.css", res_toml.stdout)

  def test_platform_contract_parity_and_pwa_layout_locks(self) -> None:
    # 1. Formerly-exempt iOS frosted-chrome topbar rule fails both
    #    [token-and-primitive-purity] (backdrop-filter) and
    #    [platform-contract-parity] (data-imp-host).
    topbar = self.ws / "packages/workbench/ui/topbar.css"
    _write(
        topbar,
        "@supports (backdrop-filter: blur(1px)) {"
        " html[data-imp-host='ios'] #pane-topbar"
        " { backdrop-filter: blur(12px); } }\n"
        "@media (prefers-reduced-transparency: reduce) {"
        " html[data-imp-host='ios'] #pane-topbar"
        " { backdrop-filter: none; } }\n",
    )
    res_host = self._run_doctor()
    self._assert_fail(res_host, "[platform-contract-parity]")
    self.assertIn("data-imp-host", res_host.stdout)
    self.assertIn("backdrop-filter", res_host.stdout)
    topbar.unlink()

    # 2. dataset.impHost in dist/ fails; raw env(safe-area-inset-*) in package
    #    UI fails while clients/web/theme/tokens.css stays allowed.
    dist_js = self.ws / "packages/workbench/ui/dist/fork.js"
    _write(dist_js, "if(r.dataset['impHost']==='ios'){}\n")
    res_dist = self._run_doctor()
    self._assert_fail(res_dist, "[platform-contract-parity]")
    self.assertIn("dataset.impHost", res_dist.stdout)
    dist_js.unlink()

    safe_css = self.ws / "packages/workbench/ui/panel.css"
    _write(safe_css, ".p { padding-bottom: env(safe-area-inset-bottom); }\n")
    res_safe = self._run_doctor()
    self._assert_fail(res_safe, "[platform-contract-parity]")
    self.assertIn("env(safe-area-inset-*)", res_safe.stdout)
    safe_css.unlink()

    # 3. Synthetic Swift <-> TS <-> Rust ImpHost contract: clean passes,
    #    mismatched capability or forbidden auth key fails in doctor.sh.
    constants = (
        self.ws
        / "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
    )
    bridge = (
        self.ws
        / "clients/mobile/ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift"
    )
    platform = self.ws / "clients/web/core/host/platform.ts"
    registry = self.ws / "clients/mobile/src/registry.ts"
    push = self.ws / "packages/workbench/ui/push_client.ts"
    auth = self.ws / "state/http/src/auth.rs"
    _write(
        constants,
        'public static let impHostProtocol = "imp-host-v1"\n'
        "public static let impHostBridgeVersion = 1\n"
        "public static let impHostCapabilities: [String] = [\n"
        '    "push.relay_e2ee_v1",\n'
        '    "live_activity.v1",\n'
        "]\n"
        "public static let impHostDemoCapabilities: [String] = [\n"
        '    "live_activity.v1",\n'
        "]\n"
        'public static let forbiddenProtoKeys: Set<String> = ["__proto__"]\n'
        "public static let forbiddenTier1Keys: Set<String> = [\n"
        '    "imp_ui_session", "imp_ui_device",\n'
        '    "__Host-imp_ui_session", "__Host-imp_ui_device",\n'
        "]\n",
    )
    _write(
        bridge,
        "const FORBIDDEN = new Set(['__proto__']);\n"
        "if (capSet.has('live_activity.v1')) {}\n",
    )
    _write(
        platform,
        "export type ImpHostCapability =\n"
        "  | 'push.relay_e2ee_v1'\n"
        "  | 'live_activity.v1';\n"
        "const FORB = mkS('__proto__ imp_ui_session imp_ui_device"
        " __Host-imp_ui_session __Host-imp_ui_device');\n"
        "export const ok = (h: { protocol: string; bridgeVersion: number },"
        " has: (c: string) => boolean) =>\n"
        "  h.protocol === 'imp-host-v1' && h.bridgeVersion === 1"
        " && has('push.relay_e2ee_v1') && Boolean(FORB);\n",
    )
    _write(
        registry,
        "export const FORBIDDEN_PROTO_KEYS = new Set(['__proto__']);\n"
        "export const FORBIDDEN_TIER1_KEYS = new Set([\n"
        "  'imp_ui_session', 'imp_ui_device',\n"
        "  '__Host-imp_ui_session', '__Host-imp_ui_device',\n"
        "]);\n"
        "export const f = (inst: { handshake: { capabilities: string[] } })"
        " => inst.handshake.capabilities.includes('push.relay_e2ee_v1');\n",
    )
    _write(
        push,
        "const FORBIDDEN_BRIDGE_KEYS = new Set([\n"
        "  '__proto__', 'imp_ui_session', 'imp_ui_device',\n"
        "  '__Host-imp_ui_session', '__Host-imp_ui_device',\n"
        "]);\n"
        "export const g = (platform: { capabilities: Set<string> }) =>\n"
        "  platform.capabilities.has('push.relay_e2ee_v1')"
        " && FORBIDDEN_BRIDGE_KEYS.size > 0;\n",
    )
    _write(
        self.ws / "state/http/Cargo.toml",
        '[package]\nname = "impromptu_store_http"\nversion = "0.1.0"\n'
        'edition = "2021"\n\n[lints]\nworkspace = true\n',
    )
    _write(self.ws / "state/http/README.md", "# http\n")
    _write(
        self.ws / "state/http/tests/smoke_test.rs",
        "#[test]\nfn http_smoke_ok() {}\n",
    )
    sreadme = self.ws / "state/README.md"
    _write(
        sreadme,
        sreadme.read_text(encoding="utf-8") + "- `state/http/`\n",
    )
    _write(
        auth,
        'pub const SESSION_COOKIE_NAME: &str = "imp_ui_session";\n'
        'pub const HOST_SESSION_COOKIE_NAME: &str ='
        ' "__Host-imp_ui_session";\n'
        'pub const DEVICE_COOKIE_NAME: &str = "imp_ui_device";\n'
        'pub const HOST_DEVICE_COOKIE_NAME: &str = "__Host-imp_ui_device";\n',
    )
    res_ok = self._run_doctor()
    self.assertIn("=== [arch-audit]", res_ok.stdout)
    self.assertNotIn("[platform-contract-parity]", res_ok.stdout)

    _write(
        constants,
        constants.read_text(encoding="utf-8").replace(
            '"live_activity.v1",\n]',
            '"live_activity.v1",\n    "share.out_v1",\n]',
            1,
        ),
    )
    res_cap = self._run_doctor()
    self._assert_fail(res_cap, "[platform-contract-parity]")
    self.assertIn("share.out_v1", res_cap.stdout)

    _write(
        constants,
        constants.read_text(encoding="utf-8").replace(
            '    "share.out_v1",\n', ""
        ),
    )
    _write(
        auth,
        auth.read_text(encoding="utf-8")
        + 'pub const NEW_COOKIE_NAME: &str = "imp_ui_new";\n',
    )
    res_cookie = self._run_doctor(
        extra_args=("--changed-only", "--files", "state/http/src/auth.rs")
    )
    self._assert_fail(res_cookie, "[platform-contract-parity]")
    self.assertIn("imp_ui_new", res_cookie.stdout)

  def test_frontend_cdp_rmsync_ban(self) -> None:
    # 1. Negative fixtures: rmSync, fs.rmSync, bracket access, and rmdirSync in
    #    frontend *_cdp.test.ts, *chrome*.test.ts, and craft_tier_a.ts fail
    #    (even with a comment mentioning process.env.IMP_BIN).
    bad_cdp = self.ws / "clients/web/tests/bad_cdp.test.ts"
    bad_chrome = self.ws / "clients/web/theme/tests/bad_chrome.test.ts"
    bad_harness = self.ws / "clients/web/tests/craft_tier_a.ts"
    bad_pkg = self.ws / "packages/workbench/ui/tests/bad_pkg_cdp.test.ts"
    _write(
        bad_cdp,
        "// not a server suite: process.env.IMP_BIN\n"
        "import { rmSync } from 'node:fs';\n"
        "rmSync('/tmp/prof', { recursive: true, force: true });\n",
    )
    _write(
        bad_chrome,
        "import fs from 'node:fs';\n"
        "fs['rmSync']('/tmp/prof', { recursive: true, force: true });\n",
    )
    _write(
        bad_harness,
        "import fs from 'node:fs';\n"
        "export const clean = (d: string) => fs.rmdirSync(d);\n",
    )
    _write(
        bad_pkg,
        "import fs from 'node:fs';\n"
        "fs.rmSync('/tmp/prof', { recursive: true, force: true });\n",
    )
    res_bad = self._run_doctor()
    self._assert_fail(res_bad, "[cdp-async-cleanup] 5 finding(s):")
    self.assertIn("clients/web/tests/bad_cdp.test.ts:2", res_bad.stdout)
    self.assertIn("clients/web/tests/bad_cdp.test.ts:3", res_bad.stdout)
    self.assertIn(
        "clients/web/theme/tests/bad_chrome.test.ts:2", res_bad.stdout
    )
    self.assertIn("clients/web/tests/craft_tier_a.ts:2", res_bad.stdout)
    self.assertIn(
        "packages/workbench/ui/tests/bad_pkg_cdp.test.ts:2", res_bad.stdout
    )
    self.assertIn("stopChromeAndCleanProfile", res_bad.stdout)

    # 2. --changed-only on a single frontend CDP file still runs the gate.
    res_scoped = self._run_doctor(
        extra_args=(
            "--changed-only",
            "--files",
            "clients/web/tests/bad_cdp.test.ts",
        )
    )
    self._assert_fail(res_scoped, "[cdp-async-cleanup]")
    self.assertIn("clients/web/tests/bad_cdp.test.ts:3", res_scoped.stdout)

    # 3. Positive fixtures: comment-only mentions, stopChromeAndCleanProfile,
    #    non-CDP unit tests, and server-backed IMP_BIN suites pass cleanly.
    bad_chrome.unlink()
    bad_pkg.unlink()
    _write(
        bad_harness,
        "// Avoid Node 22 rmSync / rmdirSync ENOTEMPTY race.\n"
        "export async function stopChromeAndCleanProfile() {}\n",
    )
    _write(
        bad_cdp,
        "// Async rm avoids rmSync ENOTEMPTY.\n"
        "import { stopChromeAndCleanProfile } from './craft_tier_a.ts';\n"
        "await stopChromeAndCleanProfile();\n",
    )
    _write(
        self.ws / "clients/web/tests/unit_only.test.ts",
        "import { rmSync } from 'node:fs';\n"
        "rmSync('/tmp/unit', { recursive: true, force: true });\n",
    )
    _write(
        self.ws / "packages/workbench/ui/tests/server_cdp.test.ts",
        "import { rmSync } from 'node:fs';\n"
        "const bin = process.env['IMP_BIN'];\n"
        "if (bin) rmSync('/tmp/srv', { recursive: true, force: true });\n",
    )
    res_ok = self._run_doctor()
    self.assertIn("=== [arch-audit]", res_ok.stdout)
    self.assertNotIn("[cdp-async-cleanup]", res_ok.stdout)

  def test_visual_matrix_coverage_gate_red_to_green(self) -> None:
    _write(
        self.ws / "clients/web/tests/surface_crawler_cdp.test.ts",
        "// visual_matrix.json -> web-visual-matrix.json\n",
    )
    _write(
        self.ws
        / "clients/mobile/ios/Tests/ImpromptuTests/VisualMatrixTests.swift",
        "// visual_matrix -> ios-visual-matrix.json (IMP_IOS_VISUAL_OUT)\n",
    )
    _write(
        self.ws / "clients/mobile/ios/Impromptu.xcodeproj/project.pbxproj",
        "// VisualMatrixTests.swift stage_test_fixtures.sh\n",
    )
    _write(
        self.ws / "packages/alpha/plugin.toml",
        'name = "alpha"\n'
        "[[ui.pages]]\n"
        'id = "chat"\n'
        'title = "Chat"\n'
        "[[ui.pages]]\n"
        'id = "dummy_unregistered"\n'
        'title = "Dummy"\n',
    )
    _write(
        self.ws / "specs/feature-map.toml",
        "schema_version = 1\n"
        "[[feature]]\n"
        'id = "ui.page.fmap_only"\n',
    )
    matrix_path = self.ws / "tools/verify/visual_matrix.json"

    # 1. Missing visual_matrix.json fails closed when runners exist.
    res_missing = self._run_doctor()
    self._assert_fail(res_missing, "[visual-matrix-coverage]")
    self.assertIn("missing canonical visual_matrix.json", res_missing.stdout)

    # 2. Unregistered [[ui.pages]] view, web-only view, ios-only view, and
    #    stale view all fail closed.
    base = {
        "schema_version": 1,
        "ios_modes": [
            "portrait-dark",
            "portrait-light",
            "portrait-dark-kb",
            "landscape-dark",
        ],
        "web_required_viewports": ["1440x900", "390x844"],
        "web_schemes": ["dark", "light"],
        "views": [
            {
                "id": "chat",
                "page": "chat",
                "composer": True,
                "web": True,
                "ios": True,
            },
            {
                "id": "fmap_only",
                "page": "fmap_only",
                "composer": False,
                "web": True,
                "ios": False,
            },
            {
                "id": "ghost",
                "page": "ghost",
                "composer": False,
                "web": True,
                "ios": True,
            },
        ],
    }
    _write(matrix_path, json.dumps(base))
    res_red = self._run_doctor()
    self._assert_fail(res_red, "[visual-matrix-coverage]")
    self.assertIn(
        "registered view `dummy_unregistered` missing from Web CDP visual"
        " matrix",
        res_red.stdout,
    )
    self.assertIn(
        "registered view `dummy_unregistered` missing from iOS Simulator"
        " visual matrix",
        res_red.stdout,
    )
    self.assertIn(
        "registered view `fmap_only` missing from iOS Simulator visual matrix",
        res_red.stdout,
    )
    self.assertNotIn(
        "registered view `fmap_only` missing from Web CDP visual matrix",
        res_red.stdout,
    )
    self.assertIn("stale visual matrix page `ghost`", res_red.stdout)

    # 3. Registering every view (plus any baseline fixture pages) with
    #    web=True and ios=True and dropping the stale entry turns it green.
    missing_pages = set(
        re.findall(
            r"registered view `([^`]+)` missing from (?:Web CDP|iOS Simulator)",
            res_red.stdout,
        )
    )
    all_pages = sorted(
        {"chat", "dummy_unregistered", "fmap_only"} | missing_pages
    )
    base["views"] = [
        {
            "id": pid,
            "page": pid,
            "composer": pid == "chat",
            "web": True,
            "ios": True,
        }
        for pid in all_pages
    ]
    _write(matrix_path, json.dumps(base))
    res_green = self._run_doctor()
    self.assertIn("=== [arch-audit]", res_green.stdout)
    self.assertNotIn("[visual-matrix-coverage]", res_green.stdout)

  def test_ios_purity_gate_red_to_green(self) -> None:
    bad_web = self.ws / "clients/web/core/bad_ios.ts"
    bad_pkg = self.ws / "packages/workbench/ui/bad_ios.css"
    bad_swift = self.ws / "clients/mobile/ios/App/BadShell.swift"
    ok_test = self.ws / "packages/workbench/ui/tests/neg_assert.test.ts"
    _write(bad_web, "document.body.setAttribute('data-imp-host-kb', '1');\n")
    _write(bad_pkg, "html[data-imp-host-height='1'] { height: 100%; }\n")
    _write(
        bad_swift,
        "wv.obscuredContentInsets = .zero\n"
        "let n = UIResponder.keyboardWillShowNotification\n"
        'let js = "el.style.setProperty(\'--imp-inset-kb\', \'0px\')"\n',
    )
    _write(
        ok_test,
        "assert.equal(el.getAttribute('data-imp-host-kb'), null);\n",
    )

    res_bad = self._run_doctor()
    self._assert_fail(res_bad, "[ios-purity] 5 finding(s):")
    self.assertIn("clients/web/core/bad_ios.ts:1", res_bad.stdout)
    self.assertIn("packages/workbench/ui/bad_ios.css:1", res_bad.stdout)
    self.assertIn("clients/mobile/ios/App/BadShell.swift:1", res_bad.stdout)
    self.assertIn("clients/mobile/ios/App/BadShell.swift:2", res_bad.stdout)
    self.assertIn("clients/mobile/ios/App/BadShell.swift:3", res_bad.stdout)
    self.assertNotIn("neg_assert.test.ts", res_bad.stdout)

    bad_web.unlink()
    bad_pkg.unlink()
    bad_swift.unlink()
    res_ok = self._run_doctor()
    self.assertIn("=== [arch-audit]", res_ok.stdout)
    self.assertNotIn("[ios-purity]", res_ok.stdout)

  def test_plugin_manifest_tool_schema_forbidden_keywords(self) -> None:
    pg = _load_path_guards_module(self.vdir / "_path_guards.py")
    check = pg.find_forbidden_tool_schema_keywords

    # 1. Negative / allowed cases: parameter literally named `const`, `oneOf`,
    #    `default`, or `example`; `const`/`oneOf` inside `default`/`example`
    #    literals; single-value `enum` + `anyOf`; boolean schemas; missing or
    #    non-dict `parameters`.
    valid_schema = {
        "type": "object",
        "properties": {
            "const": {"type": "string"},
            "oneOf": {"type": "boolean"},
            "default": {"type": "string", "enum": ["a"]},
            "example": {"type": "integer"},
            "input": True,
            "payload": {
                "type": "object",
                "default": {"const": "x", "oneOf": []},
                "example": {"const": 1, "oneOf": [{"const": "y"}]},
                "anyOf": [
                    {
                        "type": "object",
                        "properties": {
                            "kind": {"type": "string", "enum": ["cron"]},
                        },
                    },
                    {"type": "null"},
                ],
            },
        },
    }
    self.assertEqual(check(valid_schema, "sample.ok"), [])
    self.assertEqual(check(None, "sample.none"), [])
    self.assertEqual(check(True, "sample.bool"), [])
    self.assertEqual(check("invalid", "sample.str"), [])
    self.assertEqual(check([{"const": "x"}], "sample.list"), [])

    # 2. Positive detections: top-level and nested `const`/`oneOf`, property
    #    named `const`/`default`/`example` whose schema value uses `const`,
    #    non-string `const`, nested `anyOf` + `oneOf` + `null`, `items`,
    #    `$defs`, and `additionalProperties`.
    bad_schema = {
        "type": "object",
        "const": "top",
        "oneOf": [{"type": "string"}],
        "properties": {
            "const": {"const": "x"},
            "kind": {"type": "string", "const": "cron"},
            "default": {"const": "x"},
            "example": {"oneOf": [{"type": "integer"}]},
            "num": {"const": 42},
            "flag": {"const": True},
            "source": {
                "anyOf": [
                    {
                        "oneOf": [
                            {
                                "type": "object",
                                "properties": {
                                    "kind": {
                                        "type": "string",
                                        "const": "cron",
                                    },
                                },
                            }
                        ]
                    },
                    {"type": "null"},
                ]
            },
            "arr": {"type": "array", "items": {"const": "item"}},
            "extra": {"type": "object", "additionalProperties": {"const": 0}},
        },
        "$defs": {
            "Shared": {
                "oneOf": [{"const": "def_val"}],
            }
        },
    }
    findings = check(bad_schema, "automation.create")
    got_pairs = [(p, kw) for p, kw, _ in findings]
    self.assertEqual(
        got_pairs,
        [
            ("automation.create", "const"),
            ("automation.create", "oneOf"),
            ("automation.create.properties.const", "const"),
            ("automation.create.properties.kind", "const"),
            ("automation.create.properties.default", "const"),
            ("automation.create.properties.example", "oneOf"),
            ("automation.create.properties.num", "const"),
            ("automation.create.properties.flag", "const"),
            ("automation.create.properties.source.anyOf[0]", "oneOf"),
            (
                (
                    "automation.create.properties.source.anyOf[0].oneOf[0]"
                    ".properties.kind"
                ),
                "const",
            ),
            ("automation.create.properties.arr.items", "const"),
            (
                "automation.create.properties.extra.additionalProperties",
                "const",
            ),
            ("automation.create.$defs.Shared", "oneOf"),
            ("automation.create.$defs.Shared.oneOf[0]", "const"),
        ],
    )
    for _, _, msg in findings:
      self.assertIn('type = "string"', msg)
      self.assertIn("enum", msg)
      self.assertIn("anyOf", msg)

    # 3. End-to-end doctor.sh + --changed-only red-to-green on
    #    state/store/plugin.toml.
    pt = self.ws / "state/store/plugin.toml"
    _write(
        pt,
        (
            'name = "store"\n'
            "rpc_version = 1\n"
            "handshake = true\n"
            'cmd = ["impromptu-store"]\n\n'
            "[capabilities]\n"
            'emit_allow = ["store.ready"]\n\n'
            "[[tools]]\n"
            'name = "automation.create"\n'
            'door = "two_way"\n'
            "[tools.parameters]\n"
            'type = "object"\n'
            "[tools.parameters.properties.source]\n"
            "oneOf = [\n"
            '  { type = "object", properties = { kind = { type = "string",'
            ' const = "cron" } } },\n'
            "]\n"
        ),
    )
    res_bad = self._run_doctor(
        extra_args=("--changed-only", "--files", "state/store/plugin.toml")
    )
    self._assert_fail(res_bad, "[plugin-manifest-sync]")
    self.assertIn(
        "automation.create.properties.source: raw `oneOf` keyword forbidden",
        res_bad.stdout,
    )
    self.assertIn(
        "automation.create.properties.source.oneOf[0].properties.kind:"
        " raw `const` keyword forbidden",
        res_bad.stdout,
    )

    _write(
        pt,
        (
            'name = "store"\n'
            "rpc_version = 1\n"
            "handshake = true\n"
            'cmd = ["impromptu-store"]\n\n'
            "[capabilities]\n"
            'emit_allow = ["store.ready"]\n\n'
            "[[tools]]\n"
            'name = "automation.create"\n'
            'door = "two_way"\n'
            "[tools.parameters]\n"
            'type = "object"\n'
            "[tools.parameters.properties]\n"
            'const = { type = "string" }\n'
            'oneOf = { type = "boolean" }\n'
            "input = true\n"
            "[tools.parameters.properties.source]\n"
            'default = { const = "x", oneOf = [] }\n'
            'example = { const = 1 }\n'
            "anyOf = [\n"
            '  { type = "object", properties = { kind = { type = "string",'
            ' enum = ["cron"] } } },\n'
            '  { type = "null" },\n'
            "]\n\n"
            "[[tools]]\n"
            'name = "automation.noparams"\n'
            'door = "read"\n'
        ),
    )
    res_ok = self._run_doctor(
        extra_args=("--changed-only", "--files", "state/store/plugin.toml")
    )
    self.assertIn("=== [arch-audit]", res_ok.stdout)
    self.assertNotIn("[plugin-manifest-sync]", res_ok.stdout)


def _parse_shard_env(
    env: Mapping[str, str],
) -> tuple[int, int] | None:
  """Parses and validates TEST_TOTAL_SHARDS / TEST_SHARD_INDEX fail-closed."""
  raw_total = env.get("TEST_TOTAL_SHARDS")
  raw_index = env.get("TEST_SHARD_INDEX")
  if raw_total is None and raw_index is None:
    return None
  if raw_total is None or raw_index is None:
    raise ValueError(
        "TEST_TOTAL_SHARDS and TEST_SHARD_INDEX must both be set together "
        f"(got TEST_TOTAL_SHARDS={raw_total!r}, TEST_SHARD_INDEX={raw_index!r})"
    )
  try:
    total_shards = int(raw_total)
    shard_index = int(raw_index)
  except ValueError as exc:
    raise ValueError(
        "TEST_TOTAL_SHARDS and TEST_SHARD_INDEX must be integers "
        f"(got TEST_TOTAL_SHARDS={raw_total!r}, TEST_SHARD_INDEX={raw_index!r})"
    ) from exc
  if total_shards < 1 or not (0 <= shard_index < total_shards):
    raise ValueError(
        "invalid sharding bounds: require total_shards >= 1 and "
        f"0 <= shard_index < total_shards (got index={shard_index}, "
        f"total={total_shards})"
    )
  return shard_index, total_shards


def _touch_shard_status_file(
    env: Mapping[str, str],
) -> None:
  """Creates the TEST_SHARD_STATUS_FILE marker when requested by the runner."""
  status_file = env.get("TEST_SHARD_STATUS_FILE")
  if status_file:
    pathlib.Path(status_file).write_text("", encoding="utf-8")


class _ShardedTestLoader(unittest.TestLoader):
  """Deterministic round-robin TestLoader for the test sharding protocol."""

  def __init__(self, shard_index: int, total_shards: int) -> None:
    super().__init__()
    if total_shards < 1 or not (0 <= shard_index < total_shards):
      raise ValueError(f"invalid shard ({shard_index}/{total_shards})")
    self.shard_index = shard_index
    self.total_shards = total_shards
    self.total_discovered = 0

  def getTestCaseNames(
      self, testCaseClass: type[unittest.TestCase]
  ) -> list[str]:
    names = list(super().getTestCaseNames(testCaseClass))
    selected: list[str] = []
    for name in names:
      if self.total_discovered % self.total_shards == self.shard_index:
        selected.append(name)
      self.total_discovered += 1
    return selected


def _collect_test_ids(suite: unittest.TestSuite) -> list[str]:
  ids: list[str] = []
  for item in suite:
    if isinstance(item, unittest.TestSuite):
      ids.extend(_collect_test_ids(item))
    else:
      ids.append(item.id())
  return ids


class DoctorGatesShardingTest(unittest.TestCase):
  """Verifies 1:1 disjoint/complete test sharding protocol compliance."""

  def test_sharding_partitions_all_module_tests_exactly_once(self) -> None:
    mod = sys.modules[__name__]
    baseline = _collect_test_ids(
        unittest.TestLoader().loadTestsFromModule(mod)
    )
    self.assertGreaterEqual(len(baseline), 29)
    self.assertEqual(len(baseline), len(set(baseline)))

    for total_shards in (1, 4, 6, len(baseline) + 2):
      combined: list[str] = []
      shard_sizes: list[int] = []
      for shard_index in range(total_shards):
        loader = _ShardedTestLoader(shard_index, total_shards)
        ids = _collect_test_ids(loader.loadTestsFromModule(mod))
        self.assertEqual(loader.total_discovered, len(baseline))
        shard_sizes.append(len(ids))
        combined.extend(ids)
      self.assertEqual(
          len(combined),
          len(baseline),
          f"shard_count={total_shards} changed executed test count",
      )
      self.assertEqual(
          len(combined),
          len(set(combined)),
          f"shard_count={total_shards} produced duplicate test runs",
      )
      self.assertEqual(set(combined), set(baseline))
      if total_shards == 6:
        self.assertTrue(all(0 < n < len(baseline) for n in shard_sizes))

  def test_parse_shard_env_validates_bounds_and_pairs(self) -> None:
    self.assertIsNone(_parse_shard_env({}))
    self.assertEqual(
        _parse_shard_env({"TEST_TOTAL_SHARDS": "6", "TEST_SHARD_INDEX": "0"}),
        (0, 6),
    )
    self.assertEqual(
        _parse_shard_env({"TEST_TOTAL_SHARDS": "6", "TEST_SHARD_INDEX": "5"}),
        (5, 6),
    )
    for bad_env in (
        {"TEST_TOTAL_SHARDS": "6"},
        {"TEST_SHARD_INDEX": "0"},
        {"TEST_TOTAL_SHARDS": "", "TEST_SHARD_INDEX": "0"},
        {"TEST_TOTAL_SHARDS": "abc", "TEST_SHARD_INDEX": "0"},
        {"TEST_TOTAL_SHARDS": "0", "TEST_SHARD_INDEX": "0"},
        {"TEST_TOTAL_SHARDS": "-2", "TEST_SHARD_INDEX": "0"},
        {"TEST_TOTAL_SHARDS": "6", "TEST_SHARD_INDEX": "-1"},
        {"TEST_TOTAL_SHARDS": "6", "TEST_SHARD_INDEX": "6"},
    ):
      with self.assertRaises(ValueError):
        _parse_shard_env(bad_env)

  def test_touch_shard_status_file_creates_marker(self) -> None:
    with tempfile.TemporaryDirectory(
        prefix="doctor_gates_shard_", dir=_tmp_base()
    ) as tmpdir:
      marker = pathlib.Path(tmpdir) / "shard_status"
      _touch_shard_status_file({"TEST_SHARD_STATUS_FILE": str(marker)})
      self.assertTrue(marker.is_file())
      self.assertEqual(marker.read_text(encoding="utf-8"), "")

  def test_main_fails_closed_on_setup_class_error_and_handles_empty_shards(
      self,
  ) -> None:
    broken_mod = types.ModuleType("synthetic_broken_setup_mod")

    class BrokenSetupTest(unittest.TestCase):

      @classmethod
      def setUpClass(cls) -> None:
        super().setUpClass()
        raise RuntimeError("missing data dep")

      def test_a(self) -> None:
        pass

      def test_b(self) -> None:
        pass

    broken_mod.BrokenSetupTest = BrokenSetupTest  # type: ignore[attr-defined]

    # Shard > 0 with only BrokenSetupTest must exit 1 (never 0).
    self.assertEqual(
        _main(
            argv=["doctor_gates_test.py"],
            env={"TEST_TOTAL_SHARDS": "2", "TEST_SHARD_INDEX": "1"},
            module=broken_mod,
            test_runner=unittest.TextTestRunner(stream=io.StringIO()),
        ),
        1,
    )
    # Unsharded setUpClass error must exit 1 (never 5).
    self.assertEqual(
        _main(
            argv=["doctor_gates_test.py"],
            env={},
            module=broken_mod,
            test_runner=unittest.TextTestRunner(stream=io.StringIO()),
        ),
        1,
    )

    tiny_mod = types.ModuleType("synthetic_tiny_mod")

    class TinyPassingTest(unittest.TestCase):

      def test_only(self) -> None:
        pass

    tiny_mod.TinyPassingTest = TinyPassingTest  # type: ignore[attr-defined]

    with tempfile.TemporaryDirectory(
        prefix="doctor_gates_main_", dir=_tmp_base()
    ) as tmpdir:
      marker = pathlib.Path(tmpdir) / "overflow_status"
      self.assertEqual(
          _main(
              argv=["doctor_gates_test.py"],
              env={
                  "TEST_TOTAL_SHARDS": "3",
                  "TEST_SHARD_INDEX": "2",
                  "TEST_SHARD_STATUS_FILE": str(marker),
              },
              module=tiny_mod,
              test_runner=unittest.TextTestRunner(stream=io.StringIO()),
          ),
          0,
      )
      self.assertTrue(marker.is_file())

      bad_marker = pathlib.Path(tmpdir) / "bad_env_status"
      err_buf = io.StringIO()
      with contextlib.redirect_stderr(err_buf):
        self.assertEqual(
            _main(
                argv=["doctor_gates_test.py"],
                env={
                    "TEST_TOTAL_SHARDS": "3",
                    "TEST_SHARD_INDEX": "9",
                    "TEST_SHARD_STATUS_FILE": str(bad_marker),
                },
                module=tiny_mod,
                test_runner=unittest.TextTestRunner(stream=io.StringIO()),
            ),
            1,
        )
      self.assertFalse(bad_marker.exists())
      self.assertIn("invalid sharding bounds", err_buf.getvalue())

    empty_mod = types.ModuleType("synthetic_empty_mod")
    self.assertEqual(
        _main(
            argv=["doctor_gates_test.py"],
            env={"TEST_TOTAL_SHARDS": "2", "TEST_SHARD_INDEX": "1"},
            module=empty_mod,
            test_runner=unittest.TextTestRunner(stream=io.StringIO()),
        ),
        5,
    )


def _main(
    argv: list[str] | None = None,
    *,
    env: Mapping[str, str] | None = None,
    module: Any = "__main__",
    test_runner: Any = None,
) -> int:
  effective_env = os.environ if env is None else env
  try:
    shard_spec = _parse_shard_env(effective_env)
    _touch_shard_status_file(effective_env)
  except (OSError, ValueError) as exc:
    sys.stderr.write(f"ERROR: {exc}\n")
    return 1

  if shard_spec is None:
    loader: unittest.TestLoader = unittest.TestLoader()
    shard_index: int | None = None
  else:
    shard_index, total_shards = shard_spec
    loader = _ShardedTestLoader(shard_index, total_shards)

  program = unittest.main(
      module=module,
      argv=argv if argv is not None else sys.argv,
      testLoader=loader,
      testRunner=test_runner,
      exit=False,
  )
  result = program.result
  if not result.wasSuccessful():
    return 1
  if result.testsRun == 0 and not result.skipped:
    if (
        isinstance(loader, _ShardedTestLoader)
        and shard_index is not None
        and shard_index > 0
        and loader.total_discovered > 0
    ):
      return 0
    return 5
  return 0


if __name__ == "__main__":
  sys.exit(_main())
