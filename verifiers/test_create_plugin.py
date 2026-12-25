#!/usr/bin/env python3
"""Deterministic self-test and drift suite for `skills/create-plugin/`.

Exercises every plugin flavor (`asset`, `oop` shell & Rust, `inproc`) across
`--with-ui` and `--with-skill` combinations, input/path safety, idempotency and
no-clobber guarantees, offline manifest validation, live `imp plugin`
(`check`, `compat`, `test`) and `core::rpc` v1 stdio round-trips, `SKILL.md`
size/frontmatter budgets, strict TypeScript checks, and Rust compile/test
checks (when the corresponding tools are present, or fail-closed when
`REQUIRE_IMP=1`, `REQUIRE_CARGO=1`, or `REQUIRE_TSC=1` is set).
"""

from __future__ import annotations

from collections.abc import Sequence
import contextlib
import importlib
import importlib.util
import io
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import Any
import unittest

tomllib: Any = (
    importlib.import_module("tomllib")
    if sys.version_info >= (3, 11)
    else None
)

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
REPO_ROOT = SCRIPT_DIR.parent
SKILL_DIR = REPO_ROOT / "skills" / "create-plugin"
SCAFFOLD_PY = SKILL_DIR / "scripts" / "scaffold.py"
TEMPLATES_DIR = SKILL_DIR / "templates"

SKILL_WARN_LINES = 250
SKILL_WARN_BYTES = 16 * 1024
SKILL_DESC_WARN_BYTES = 512
PLAIN_JS_SUFFIXES = frozenset({".js", ".mjs", ".cjs", ".jsx"})


def _load_scaffold_module() -> Any:
  """Loads `scaffold.py` without writing `__pycache__` into the repo tree."""
  spec = importlib.util.spec_from_file_location(
      "create_plugin_scaffold", str(SCAFFOLD_PY)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {SCAFFOLD_PY}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[spec.name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


SCAFFOLD = _load_scaffold_module()


def _resolve_env_path(var: str) -> pathlib.Path | None:
  """Resolves an optional path env var against cwd or test runfiles."""
  raw = os.environ.get(var, "").strip()
  if not raw:
    return None
  cand = pathlib.Path(raw)
  if cand.is_absolute():
    return cand
  if cand.exists():
    return pathlib.Path(os.path.abspath(cand))
  srcdir = os.environ.get("TEST_SRCDIR", "")
  workspace = os.environ.get("TEST_WORKSPACE", "")
  if srcdir and workspace:
    ws_cand = pathlib.Path(srcdir) / workspace / raw
    if ws_cand.exists():
      return ws_cand
  return pathlib.Path(os.path.abspath(cand))


def _find_imp_bin() -> str | None:
  env_path = _resolve_env_path("IMP_BIN")
  if env_path is not None:
    if env_path.is_file() and os.access(env_path, os.X_OK):
      return str(env_path)
    raise AssertionError(f"IMP_BIN is not executable: {env_path}")
  return shutil.which("imp")


def _find_baseline_schema() -> pathlib.Path | None:
  env_path = _resolve_env_path("RPC_BASELINE_SCHEMA")
  if env_path is not None and env_path.is_file():
    return env_path
  local = REPO_ROOT / "core" / "tests" / "rpc_schema_v1.json"
  return local if local.is_file() else None


def _parse_frontmatter(path: pathlib.Path) -> tuple[dict[str, str], int, int]:
  """Parses YAML frontmatter fields plus total line and byte counts."""
  raw = path.read_bytes()
  lines = raw.decode("utf-8").splitlines()
  if not lines or lines[0] != "---":
    raise AssertionError(f"{path}: missing opening '---'")
  end = lines.index("---", 1)
  fm_lines = lines[1:end]
  fields: dict[str, str] = {}
  i = 0
  while i < len(fm_lines):
    line = fm_lines[i]
    match = re.match(r"^([a-zA-Z0-9_-]+):\s*(.*)$", line)
    if not match:
      i += 1
      continue
    key, val = match.group(1), match.group(2).strip()
    if val in (">-", ">", "|-", "|"):
      parts: list[str] = []
      i += 1
      while i < len(fm_lines) and (
          fm_lines[i].startswith("  ") or not fm_lines[i].strip()
      ):
        if fm_lines[i].strip():
          parts.append(fm_lines[i].strip())
        i += 1
      fields[key] = " ".join(parts)
      continue
    fields[key] = val
    i += 1
  return fields, len(lines), len(raw)


def _run_cli(
    args: Sequence[str],
    *,
    env_overrides: dict[str, str | None] | None = None,
) -> tuple[int, str, str]:
  """Invokes `scaffold.main()` in-process with isolated argv/stdio/env."""
  old_argv = sys.argv
  old_env = dict(os.environ)
  out_buf = io.StringIO()
  err_buf = io.StringIO()
  try:
    sys.argv = [str(SCAFFOLD_PY), *args]
    if env_overrides:
      for key, val in env_overrides.items():
        if val is None:
          os.environ.pop(key, None)
        else:
          os.environ[key] = val
    with contextlib.redirect_stdout(out_buf), contextlib.redirect_stderr(
        err_buf
    ):
      try:
        rc = SCAFFOLD.main()
      except SystemExit as exc:
        rc = int(exc.code) if isinstance(exc.code, int) else 1
  finally:
    sys.argv = old_argv
    os.environ.clear()
    os.environ.update(old_env)
  return rc, out_buf.getvalue(), err_buf.getvalue()


def _rpc_round_trip(
    cmd: Sequence[str], cwd: pathlib.Path, plugin_name: str, tool_name: str
) -> None:
  """Verifies a live OOP plugin against core::rpc v1 NDJSON messages."""
  requests = [
      {
          "jsonrpc": "2.0",
          "id": 1,
          "method": "plugin/hello",
          "params": {"rpc_version": 1, "agent_id": "smoke"},
      },
      {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
      {
          "jsonrpc": "2.0",
          "id": 3,
          "method": "tools/call",
          "params": {"name": tool_name, "args": {"name": 'Ada "L" * \\'}},
      },
      {
          "jsonrpc": "2.0",
          "id": 4,
          "method": "tools/call",
          "params": {"name": tool_name, "args": {}},
      },
      {
          "jsonrpc": "2.0",
          "id": 5,
          "method": "tools/call",
          "params": {"name": tool_name, "args": {"extra": "nope"}},
      },
      {
          "jsonrpc": "2.0",
          "id": 6,
          "method": "tools/call",
          "params": {"name": "no_such_tool", "args": {}},
      },
      {
          "jsonrpc": "2.0",
          "id": 7,
          "method": "event/handle",
          "params": {"kind": "app.start", "turn": 0, "payload": {}},
      },
      # Notification (no id): must not emit a response line.
      {
          "jsonrpc": "2.0",
          "method": "event/observe",
          "params": {"kind": "app.start", "turn": 0, "payload": {}},
      },
      {"jsonrpc": "2.0", "id": 8, "method": "config/reload", "params": {}},
      {"jsonrpc": "2.0", "id": 9, "method": "rpc/methods", "params": None},
      {"jsonrpc": "2.0", "id": 10, "method": "unknown/method", "params": {}},
      {
          "jsonrpc": "2.0",
          "id": 11,
          "method": "plugin/hello",
          "params": {"rpc_version": 99},
      },
      {"jsonrpc": "2.0", "id": "req-str", "method": "rpc/methods"},
      {"jsonrpc": "2.0", "id": 1.5, "method": "rpc/methods"},
      # Non-string/number id (boolean): must not emit a response line.
      {"jsonrpc": "2.0", "id": True, "method": "tools/list", "params": {}},
  ]
  malformed_lines = [
      '{"id":bogus,"method":"tools/list"}',
      '{"id":1x5,"method":"tools/list"}',
      '{"id":01,"method":"tools/list"}',
      '{"id":"unterminated',
  ]
  shutdown = {
      "jsonrpc": "2.0",
      "method": "plugin/shutdown",
      "params": {"reason": "test"},
  }
  payload = "".join(
      [json.dumps(req) + "\n" for req in requests]
      + [raw + "\n" for raw in malformed_lines]
      + [json.dumps(shutdown) + "\n"]
  )
  res = subprocess.run(
      list(cmd),
      cwd=str(cwd),
      input=payload,
      capture_output=True,
      text=True,
      timeout=15,
      check=False,
  )
  if res.returncode != 0:
    raise AssertionError(
        f"OOP {cmd} exited {res.returncode}: stderr={res.stderr}"
    )
  lines = [ln for ln in res.stdout.splitlines() if ln.strip()]
  replies = [json.loads(ln) for ln in lines]
  assert all(not isinstance(r["id"], bool) for r in replies), replies
  null_replies = [r for r in replies if r["id"] is None]
  if len(null_replies) != len(malformed_lines):
    raise AssertionError(f"unexpected parse-error replies: {replies}")
  for err_reply in null_replies:
    assert err_reply["error"]["code"] == -32700, err_reply
  keyed = [r for r in replies if r["id"] is not None]
  by_id = {r["id"]: r for r in keyed}
  expected_ids: set[Any] = {*range(1, 12), "req-str", 1.5}
  if len(keyed) != len(expected_ids) or set(by_id) != expected_ids:
    raise AssertionError(f"unexpected RPC replies: {replies}")

  hello = by_id[1]["result"]
  assert hello["rpc_version"] == 1, hello
  assert hello["name"] == plugin_name, hello
  assert hello["tools"] == by_id[2]["result"]["tools"], (hello, by_id[2])
  assert hello["tools"][0]["name"] == tool_name, hello
  assert hello["tools"][0]["door"] == "read", hello
  assert by_id[3]["result"]["text"] == (
      f'Hello, Ada "L" * \\ (from {plugin_name})!'
  ), by_id[3]
  assert by_id[4]["result"]["text"] == (
      f"Hello, world (from {plugin_name})!"
  ), by_id[4]
  assert by_id[5]["error"]["code"] == -32602, by_id[5]
  assert by_id[6]["error"]["code"] == -32601, by_id[6]
  assert isinstance(by_id[7]["result"], dict) and not by_id[7]["result"], (
      by_id[7]
  )
  reload_ok = by_id[8]["result"]["ok"]
  assert isinstance(reload_ok, bool) and reload_ok, by_id[8]
  assert isinstance(by_id[9]["result"], list) and not by_id[9]["result"], (
      by_id[9]
  )
  assert by_id[10]["error"]["code"] == -32601, by_id[10]
  assert by_id[11]["error"]["code"] == -32602, by_id[11]


class CreatePluginSkillTest(unittest.TestCase):
  """End-to-end scaffold, contract-drift, and hygiene checks."""

  def setUp(self) -> None:
    super().setUp()
    base = (
        os.environ.get("SWARM_TMP_ROOT")
        or os.environ.get("TEST_TMPDIR")
        or os.environ.get("TMPDIR")
        or tempfile.gettempdir()
    )
    pathlib.Path(base).mkdir(parents=True, exist_ok=True)
    self._tmp = tempfile.TemporaryDirectory(
        prefix="create_plugin_test_", dir=base
    )
    self.tmp = pathlib.Path(self._tmp.name)
    self.iso_home = self.tmp / "home"
    self.iso_home.mkdir()
    self.imp_env = dict(os.environ)
    self.imp_env.update({
        "HOME": str(self.iso_home),
        "XDG_CONFIG_HOME": str(self.iso_home / "config"),
        "XDG_STATE_HOME": str(self.iso_home / "state"),
        "XDG_CACHE_HOME": str(self.iso_home / "cache"),
    })
    self.imp_bin = _find_imp_bin()
    self.baseline_schema = _find_baseline_schema()

  def tearDown(self) -> None:
    self._tmp.cleanup()
    super().tearDown()

  def _scaffold_env(self) -> dict[str, str | None]:
    return {
        "HOME": str(self.iso_home),
        "XDG_CONFIG_HOME": str(self.iso_home / "config"),
        "XDG_STATE_HOME": str(self.iso_home / "state"),
        "XDG_CACHE_HOME": str(self.iso_home / "cache"),
        "IMP_BIN": self.imp_bin,
    }

  def _run_imp(
      self, args: Sequence[str], cwd: pathlib.Path
  ) -> subprocess.CompletedProcess[str]:
    """Runs `imp` with isolated home/XDG dirs and asserts exit code 0."""
    assert self.imp_bin is not None
    res = subprocess.run(
        [self.imp_bin, *args],
        cwd=str(cwd),
        env=self.imp_env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )
    self.assertEqual(
        res.returncode,
        0,
        f"imp {' '.join(args)} failed (rc={res.returncode}):\n"
        f"STDOUT:\n{res.stdout}\nSTDERR:\n{res.stderr}",
    )
    return res

  def test_skill_layout_budgets_and_registration(self) -> None:
    """Checks executable bit, SKILL.md budgets, registration, and templates."""
    self.assertTrue(SCAFFOLD_PY.is_file())
    self.assertTrue(
        os.access(SCAFFOLD_PY, os.X_OK),
        f"scaffold script must be executable: {SCAFFOLD_PY}",
    )
    first_line = SCAFFOLD_PY.read_text(encoding="utf-8").splitlines()[0]
    self.assertEqual(first_line, "#!/usr/bin/env python3")

    for path in (
        SKILL_DIR / "SKILL.md",
        REPO_ROOT / "skills" / "hacking-impromptu" / "SKILL.md",
    ):
      fm, line_count, byte_count = _parse_frontmatter(path)
      self.assertTrue(fm.get("name"), f"{path}: missing frontmatter name")
      desc = fm.get("description", "")
      self.assertTrue(desc, f"{path}: missing frontmatter description")
      self.assertLessEqual(
          line_count, SKILL_WARN_LINES, f"{path}: {line_count} lines"
      )
      self.assertLessEqual(
          byte_count, SKILL_WARN_BYTES, f"{path}: {byte_count} bytes"
      )
      self.assertLessEqual(
          len(desc.encode("utf-8")),
          SKILL_DESC_WARN_BYTES,
          f"{path}: description {len(desc.encode('utf-8'))} bytes",
      )

    skill_txt = (SKILL_DIR / "SKILL.md").read_text(encoding="utf-8")
    for ref in (
        "skills/hacking-impromptu/SKILL.md",
        "ui/skills/create-layout/SKILL.md",
        "plugins/flywheel/skills/flywheel/SKILL.md",
        "skills/create-plugin/scripts/scaffold.py",
        "MECE Boundary",
        "Capability != policy",
        "default = []",
    ):
      self.assertIn(ref, skill_txt)

    readme_txt = (REPO_ROOT / "skills" / "README.md").read_text(
        encoding="utf-8"
    )
    self.assertIn("`create-plugin/`", readme_txt)

    hacking_txt = (
        REPO_ROOT / "skills" / "hacking-impromptu" / "SKILL.md"
    ).read_text(encoding="utf-8")
    self.assertIn("skills/create-plugin/SKILL.md", hacking_txt)
    self.assertIn("skills/create-plugin/scripts/scaffold.py", hacking_txt)

    tmpl_files = [p for p in TEMPLATES_DIR.rglob("*") if p.is_file()]
    self.assertTrue(tmpl_files)
    for tf in tmpl_files:
      self.assertEqual(tf.suffix, ".tmpl", f"use .tmpl suffix: {tf}")
      self.assertNotIn(tf.suffix.lower(), PLAIN_JS_SUFFIXES)
      self.assertNotEqual(tf.name, "Cargo.toml")
      self.assertFalse(tf.name.endswith(".js.tmpl"))

    # Direct executable invocation when a system python3 is on PATH.
    if shutil.which("python3"):
      res = subprocess.run(
          [str(SCAFFOLD_PY), "--help"],
          capture_output=True,
          text=True,
          timeout=10,
          check=False,
      )
      self.assertEqual(res.returncode, 0, res.stderr)
      self.assertIn("--flavor", res.stdout)

  def test_constants_match_repo_sources(self) -> None:
    """Ensures offline schema allowlists and CSS tokens match repo sources."""
    proto = REPO_ROOT / "core" / "src" / "plugin" / "protocol.rs"
    self.assertTrue(proto.is_file(), f"missing {proto}")
    block = re.search(
        r"pub enum Capability \{(.*?)\n\}",
        proto.read_text(encoding="utf-8"),
        re.S,
    )
    self.assertIsNotNone(block)
    assert block is not None
    caps = set(re.findall(r'rename = "([^"]+)"', block.group(1)))
    self.assertEqual(set(SCAFFOLD.VALID_CAPABILITIES), caps)

    manifest_rs = REPO_ROOT / "core" / "src" / "plugin" / "manifest.rs"
    self.assertTrue(manifest_rs.is_file(), f"missing {manifest_rs}")
    manifest_txt = manifest_rs.read_text(encoding="utf-8")
    for struct_name, expected in (
        ("ManifestCapabilities", SCAFFOLD.VALID_CAPABILITY_KEYS),
        ("PluginGroupDecl", SCAFFOLD.VALID_GROUP_KEYS),
    ):
      sblock = re.search(
          rf"pub struct {struct_name} \{{(.*?)\n\}}", manifest_txt, re.S
      )
      self.assertIsNotNone(sblock, f"missing {struct_name}")
      assert sblock is not None
      fields = set(re.findall(r"^\s*pub ([a-z_]+):", sblock.group(1), re.M))
      self.assertEqual(set(expected), fields, struct_name)

    validate_rs = REPO_ROOT / "core" / "src" / "plugin" / "validate.rs"
    self.assertTrue(validate_rs.is_file(), f"missing {validate_rs}")
    validate_txt = validate_rs.read_text(encoding="utf-8")
    block = re.search(
        r"pub fn is_reserved_core_table.*?matches!\(\s*low\.as_str\(\),"
        r"(.*?)\n\s*\)",
        validate_txt,
        re.S,
    )
    self.assertIsNotNone(block)
    assert block is not None
    tables = set(re.findall(r'"([^"]+)"', block.group(1)))
    self.assertEqual(set(SCAFFOLD.RESERVED_CORE_TABLES), tables)
    ident_fn = re.search(
        r"pub fn is_valid_plugin_ident\(s: &str\) -> bool \{(.*?)\n\}",
        validate_txt,
        re.S,
    )
    self.assertIsNotNone(ident_fn)
    assert ident_fn is not None
    self.assertIn("s.len() <= 128", ident_fn.group(1))
    self.assertIn(
        "b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')",
        ident_fn.group(1),
    )
    self.assertEqual(SCAFFOLD.PLUGIN_IDENT_RE.pattern, r"[A-Za-z0-9_-]{1,128}")

    tokens_css = REPO_ROOT / "ui" / "theme" / "tokens.css"
    self.assertTrue(tokens_css.is_file(), f"missing {tokens_css}")
    defined = set(
        re.findall(
            r"(--imp-[a-z0-9-]+)\s*:", tokens_css.read_text(encoding="utf-8")
        )
    )
    widget_tmpl = (TEMPLATES_DIR / "shared" / "widget.ts.tmpl").read_text(
        encoding="utf-8"
    )
    used = set(re.findall(r"var\((--imp-[a-z0-9-]+)\)", widget_tmpl))
    self.assertTrue(used)
    self.assertEqual(
        used - defined, set(), f"unknown tokens: {used - defined}"
    )
    self.assertIn("destroy(): void", widget_tmpl)
    self.assertNotIn("dispose(", widget_tmpl)

    for tmpl_name in (
        "page_module.ts.tmpl",
        "page_module.css.tmpl",
        "page_frame.ts.tmpl",
    ):
      ptxt = (TEMPLATES_DIR / "shared" / tmpl_name).read_text(encoding="utf-8")
      pused = set(re.findall(r"var\((--imp-[a-z0-9-]+)\)", ptxt))
      self.assertTrue(pused, f"{tmpl_name} should reference --imp-* tokens")
      self.assertEqual(
          pused - defined,
          set(),
          f"{tmpl_name} unknown tokens: {pused - defined}",
      )

    icon_ts = REPO_ROOT / "ui" / "components" / "icon.ts"
    self.assertTrue(icon_ts.is_file(), f"missing {icon_ts}")
    icon_txt = icon_ts.read_text(encoding="utf-8")
    self.assertRegex(
        icon_txt,
        rf"(?:^|\s)['\"]?{re.escape(SCAFFOLD.DEFAULT_PAGE_ICON)}['\"]?\s*:\s*\[",
    )

    pages_rs = (
        REPO_ROOT
        / "plugins"
        / "services"
        / "src"
        / "contracts"
        / "arch_pages.rs"
    )
    self.assertTrue(pages_rs.is_file(), f"missing {pages_rs}")
    pages_txt = pages_rs.read_text(encoding="utf-8")
    for const_name, expected in (
        ("SHELL_RESERVED_PAGE_IDS", SCAFFOLD.SHELL_RESERVED_PAGE_IDS),
        (
            "SHELL_RESERVED_SLASH_TRIGGERS",
            SCAFFOLD.SHELL_RESERVED_SLASH_TRIGGERS,
        ),
        ("RESERVED_PARAM_KEYS", SCAFFOLD.RESERVED_PAGE_PARAM_KEYS),
    ):
      cblock = re.search(
          rf"pub const {const_name}: &\[&str\] = &\[(.*?)\];", pages_txt, re.S
      )
      self.assertIsNotNone(cblock, f"missing {const_name}")
      assert cblock is not None
      self.assertEqual(
          set(expected), set(re.findall(r'"([^"]+)"', cblock.group(1)))
      )
    for struct_name, expected in (
        ("TomlPluginPage", SCAFFOLD.VALID_PAGE_KEYS),
        ("TomlPluginPageSplit", SCAFFOLD.VALID_PAGE_SPLIT_KEYS),
        ("TomlPluginPageAlias", SCAFFOLD.VALID_PAGE_ALIAS_KEYS),
        ("TomlPluginPageAuxView", SCAFFOLD.VALID_PAGE_AUX_VIEW_KEYS),
        ("TomlPluginPageSearch", SCAFFOLD.VALID_PAGE_SEARCH_KEYS),
        ("TomlPluginPageOffline", SCAFFOLD.VALID_PAGE_OFFLINE_KEYS),
    ):
      sblock = re.search(
          rf"struct {struct_name} \{{(.*?)\n\}}", pages_txt, re.S
      )
      self.assertIsNotNone(sblock, f"missing {struct_name}")
      assert sblock is not None
      fields = set(re.findall(r"^\s*([a-z_]+):", sblock.group(1), re.M))
      self.assertEqual(set(expected), fields, struct_name)

  def test_offline_validator_rejects_bad_contracts(self) -> None:
    """Confirms offline validation rejects drifted manifests and UI sources."""
    opts = SCAFFOLD.parse_options([
        "my-notes",
        "--flavor",
        "oop",
        "--lang",
        "sh",
        "--with-ui",
        "--out",
        str(self.tmp / "offline"),
        "--no-imp-check",
    ])
    base = SCAFFOLD.render_scaffold(opts)

    def mutate(rel: str, old: str, new: str) -> list[Any]:
      out = []
      changed = False
      for item in base:
        if item.rel_path == rel:
          orig = item.content.decode("utf-8")
          txt = orig.replace(old, new)
          changed = txt != orig
          out.append(
              SCAFFOLD.RenderedFile(rel, txt.encode("utf-8"), item.executable)
          )
        else:
          out.append(item)
      self.assertTrue(changed, f"mutation did not match {old!r} in {rel}")
      return out

    bad_cases = [
        ("missing door", mutate("plugin.toml", 'door = "read"\n', "")),
        (
            "wildcard emit_allow",
            mutate(
                "plugin.toml",
                "allow_in_subagent = false",
                'allow_in_subagent = false\nemit_allow = ["*"]',
            ),
        ),
        (
            "reserved table",
            mutate(
                "plugin.toml",
                "[[tools]]",
                '[[tables]]\nname = "nodes"\n\n[[tools]]',
            ),
        ),
        (
            "dotted table name",
            mutate(
                "plugin.toml",
                "[[tools]]",
                '[[tables]]\nname = "my.notes"\n\n[[tools]]',
            ),
        ),
        (
            "dotted widget kind",
            mutate(
                "plugin.toml",
                'kind = "my-notes-panel"',
                'kind = "my-notes.panel"',
            ),
        ),
        (
            "overlong widget kind",
            mutate(
                "plugin.toml",
                'kind = "my-notes-panel"',
                f'kind = "{"a" * 129}"',
            ),
        ),
        (
            "dotted widget table",
            mutate("plugin.toml", "tables = []", 'tables = ["my.notes"]'),
        ),
        (
            "uncompiled ts widget entry",
            mutate(
                "plugin.toml",
                'entry = "ui/dist/widget.js"',
                'entry = "ui/widget.ts"',
            ),
        ),
        (
            "missing widget ts source",
            mutate(
                "plugin.toml",
                'entry = "ui/dist/widget.js"',
                'entry = "ui/dist/missing.js"',
            ),
        ),
        (
            "widget dispose instead of destroy",
            mutate("ui/widget.ts", "destroy()", "dispose()"),
        ),
        (
            "raw hex in widget",
            mutate("ui/widget.ts", "var(--imp-fg)", "#ffffff"),
        ),
        (
            "plain js file",
            [*base, SCAFFOLD.RenderedFile("ui/extra.js", b"export {};\n")],
        ),
    ]
    for label, files in bad_cases:
      with self.subTest(case=label):
        with self.assertRaises(SCAFFOLD.ValidationError):
          SCAFFOLD.validate_offline(opts, files)

  def test_name_validation_and_derivation(self) -> None:
    """Checks canonical ID derivation and rejects unsafe/reserved names."""
    names = SCAFFOLD.validate_name("my-notes")
    self.assertEqual(names.snake, "my_notes")
    self.assertEqual(names.pascal, "MyNotes")
    self.assertEqual(names.crate_name, "impromptu_my_notes")
    self.assertEqual(names.bin_name, "impromptu-my-notes")
    self.assertEqual(names.tool_name, "my_notes_ping")

    snake_names = SCAFFOLD.validate_name("log_v2")
    self.assertEqual(snake_names.snake, "log_v2")
    self.assertEqual(snake_names.kebab, "log-v2")
    self.assertEqual(snake_names.pascal, "LogV2")
    self.assertEqual(snake_names.crate_name, "impromptu_log_v2")

    invalid = [
        "",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "a\x00b",
        "my notes",
        " my-notes",
        "my-notes\n",
        "1notes",
        "-notes",
        "_notes",
        "notes-",
        "notes_",
        "my--notes",
        "my__notes",
        "my-_notes",
        "MyNotes",
        "NotesPlugin",
        "notes-plugin",
        "notes_plugin",
        "notesplugin",
        "plugin",
        "plugins",
        "core",
        "imp",
        "ui",
        "ui-assets",
        "local",
        "impromptu",
        "host",
        "eval",
        "src",
        "tests",
        "target",
        "self",
        "type",
        "match",
        "async",
        "a" * 64,
        "notes.v1",
    ]
    for bad in invalid:
      with self.subTest(name=bad):
        out_dir = self.tmp / "should_not_exist"
        rc, _, err = _run_cli(
            [bad, "--flavor", "asset", "--out", str(out_dir), "--no-imp-check"],
            env_overrides=self._scaffold_env(),
        )
        self.assertNotEqual(rc, 0, f"expected rejection for {bad!r}")
        self.assertTrue(err.strip())
        self.assertFalse(out_dir.exists())

    # --lang rejected outside oop.
    for flavor in ("asset", "inproc"):
      rc, _, err = _run_cli(
          [
              "my-notes",
              "--flavor",
              flavor,
              "--lang",
              "rust",
              "--out",
              str(self.tmp / "bad_lang"),
              "--no-imp-check",
          ],
          env_overrides=self._scaffold_env(),
      )
      self.assertNotEqual(rc, 0)
      self.assertIn("--lang is only valid with --flavor oop", err)

    # Rejects multiline/empty descriptions and protected roots.
    rc, _, _ = _run_cli(
        [
            "my-notes",
            "--flavor",
            "asset",
            "--description",
            "line1\nline2",
            "--out",
            str(self.tmp / "bad_desc"),
            "--no-imp-check",
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertNotEqual(rc, 0)

    fake_repo = self.tmp / "fake_repo"
    (fake_repo / "core" / "src").mkdir(parents=True)
    (fake_repo / "core" / "src" / "lib.rs").write_text("", encoding="utf-8")
    (fake_repo / "imp" / "src" / "bin").mkdir(parents=True)
    (fake_repo / "imp" / "src" / "bin" / "imp.rs").write_text(
        "", encoding="utf-8"
    )
    for protected in ("core", "imp"):
      target = fake_repo / protected / "my-notes"
      rc, _, err = _run_cli(
          [
              "my-notes",
              "--flavor",
              "asset",
              "--out",
              str(target),
              "--no-imp-check",
          ],
          env_overrides=self._scaffold_env(),
      )
      self.assertNotEqual(rc, 0)
      self.assertIn("protected root", err)
      self.assertFalse(target.exists())

  def test_idempotency_no_clobber_dry_run_and_force(self) -> None:
    """Checks dry-run, idempotent re-run, no-clobber, and --force behavior."""
    target = self.tmp / "notes"
    base_args = [
        "my-notes",
        "--flavor",
        "oop",
        "--lang",
        "sh",
        "--with-ui",
        "--with-skill",
        "--description",
        'Notes with "quotes", \\slash, and {{TOKEN}}.',
        "--out",
        str(target),
        "--no-imp-check",
        "--json",
    ]

    # Dry-run writes nothing.
    rc, out, err = _run_cli(
        [*base_args, "--dry-run"], env_overrides=self._scaffold_env()
    )
    self.assertEqual(rc, 0, err)
    self.assertEqual(json.loads(out)["status"], "dry_run")
    self.assertFalse(target.exists())

    # Empty existing directory succeeds.
    target.mkdir()
    rc, out, err = _run_cli(base_args, env_overrides=self._scaffold_env())
    self.assertEqual(rc, 0, err)
    self.assertEqual(json.loads(out)["status"], "created")
    manifest = target / "plugin.toml"
    orig_bytes = manifest.read_bytes()
    orig_mtime = manifest.stat().st_mtime_ns
    self.assertTrue((target / "run.sh").stat().st_mode & stat.S_IXUSR)

    # Identical re-run is idempotent and does not rewrite files.
    rc, out, err = _run_cli(base_args, env_overrides=self._scaffold_env())
    self.assertEqual(rc, 0, err)
    self.assertEqual(json.loads(out)["status"], "unchanged")
    self.assertEqual(manifest.stat().st_mtime_ns, orig_mtime)

    # Extra file triggers refusal without modifying anything.
    extra = target / "keep.txt"
    extra.write_text("keep me\n", encoding="utf-8")
    rc, _, err = _run_cli(base_args, env_overrides=self._scaffold_env())
    self.assertNotEqual(rc, 0)
    self.assertIn("refusing to overwrite", err)
    self.assertEqual(extra.read_text(encoding="utf-8"), "keep me\n")

    # Modified file triggers refusal; --dry-run succeeds and leaves untouched.
    manifest.write_text("custom\n", encoding="utf-8")
    rc, out, err = _run_cli(
        [*base_args, "--dry-run"], env_overrides=self._scaffold_env()
    )
    self.assertEqual(rc, 0, err)
    dry = json.loads(out)
    self.assertEqual(dry["status"], "dry_run")
    self.assertTrue(dry["conflicts"])
    self.assertEqual(manifest.read_text(encoding="utf-8"), "custom\n")

    # --force overwrites scaffolded files and preserves unrelated extra file.
    rc, out, err = _run_cli(
        [*base_args, "--force"], env_overrides=self._scaffold_env()
    )
    self.assertEqual(rc, 0, err)
    self.assertEqual(json.loads(out)["status"], "overwritten")
    self.assertEqual(manifest.read_bytes(), orig_bytes)
    self.assertEqual(extra.read_text(encoding="utf-8"), "keep me\n")

    # Unrelated non-empty dir fails with zero partial writes.
    dirty = self.tmp / "dirty"
    dirty.mkdir()
    (dirty / "sentinel.txt").write_text("x", encoding="utf-8")
    rc, _, _ = _run_cli(
        [
            "my-notes",
            "--flavor",
            "asset",
            "--out",
            str(dirty),
            "--no-imp-check",
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertNotEqual(rc, 0)
    self.assertEqual([p.name for p in dirty.iterdir()], ["sentinel.txt"])

    # Failing explicit --imp leaves zero partial writes.
    no_write = self.tmp / "nested" / "no_write"
    rc, _, err = _run_cli(
        [
            "my-notes",
            "--flavor",
            "asset",
            "--out",
            str(no_write),
            "--imp",
            str(self.tmp / "missing-imp"),
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertNotEqual(rc, 0)
    self.assertIn("imp binary not found", err)
    self.assertFalse(no_write.parent.exists())

    # Symlink target, regular file target, and non-dir ancestors are rejected.
    link = self.tmp / "link_target"
    link.symlink_to(target)
    rc, _, err = _run_cli(
        ["my-notes", "--flavor", "asset", "--out", str(link), "--no-imp-check"],
        env_overrides=self._scaffold_env(),
    )
    self.assertNotEqual(rc, 0)
    self.assertIn("symlink", err)

    reg_file = self.tmp / "plain_file"
    reg_file.write_text("keep\n", encoding="utf-8")
    broken_link = self.tmp / "broken_parent"
    broken_link.symlink_to(self.tmp / "does_not_exist")
    for bad_out, needle in (
        (reg_file, "not a directory"),
        (reg_file / "sub", "ancestor exists and is not a directory"),
        (reg_file / "a" / "b", "ancestor exists and is not a directory"),
        (broken_link / "sub", "broken symlink"),
    ):
      with self.subTest(bad_out=str(bad_out)):
        rc, _, err = _run_cli(
            [
                "my-notes",
                "--flavor",
                "asset",
                "--out",
                str(bad_out),
                "--no-imp-check",
            ],
            env_overrides=self._scaffold_env(),
        )
        self.assertEqual(rc, 1, err)
        self.assertIn(needle, err)
    self.assertEqual(reg_file.read_text(encoding="utf-8"), "keep\n")

    # --force refuses to overwrite a directory with a file (no partial writes).
    collide = self.tmp / "collide"
    (collide / "plugin.toml").mkdir(parents=True)
    rc, _, err = _run_cli(
        [
            "my-notes",
            "--flavor",
            "asset",
            "--out",
            str(collide),
            "--force",
            "--no-imp-check",
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertNotEqual(rc, 0)
    self.assertIn("cannot overwrite directory", err)
    self.assertFalse((collide / "README.md").exists())

  def test_all_flavors_matrix_and_imp_validation(self) -> None:
    """Scaffolds all 16 flavor/option combos and validates with `imp`."""
    if os.environ.get("REQUIRE_IMP") == "1":
      self.assertIsNotNone(self.imp_bin, "REQUIRE_IMP=1 but imp not found")

    matrix = [
        ("asset", None),
        ("oop", "sh"),
        ("oop", "rust"),
        ("inproc", None),
    ]
    for flavor, lang in matrix:
      for with_ui in (False, True):
        for with_skill in (False, True):
          label = (
              f"{flavor}_{lang or 'na'}_ui{int(with_ui)}_sk{int(with_skill)}"
          )
          with self.subTest(case=label):
            out_dir = self.tmp / label
            args = [
                "my-notes",
                "--flavor",
                flavor,
                "--out",
                str(out_dir),
                "--json",
            ]
            if lang:
              args.extend(["--lang", lang])
            if with_ui:
              args.append("--with-ui")
            if with_skill:
              args.append("--with-skill")
            rc, out, err = _run_cli(args, env_overrides=self._scaffold_env())
            self.assertEqual(rc, 0, f"{label}: {err}")
            summary = json.loads(out)
            self.assertEqual(summary["status"], "created")
            self.assertEqual(summary["offline_check"], "passed")

            # Verify zero plain JS files and subset TOML parser parity.
            for p in out_dir.rglob("*"):
              if not p.is_file():
                continue
              self.assertNotIn(p.suffix.lower(), PLAIN_JS_SUFFIXES)
              if p.suffix == ".toml" and tomllib is not None:
                raw = p.read_text(encoding="utf-8")
                self.assertEqual(
                    SCAFFOLD._parse_toml_subset(raw),  # pylint: disable=protected-access
                    tomllib.loads(raw),
                    f"TOML fallback drift in {label}/{p.name}",
                )

            self.assertEqual(
                (out_dir / "ui" / "widget.ts").is_file(), with_ui
            )
            if with_ui:
              manifest_txt = (out_dir / "plugin.toml").read_text(
                  encoding="utf-8"
              )
              self.assertIn('kind = "my-notes-panel"', manifest_txt)
              self.assertIn('entry = "ui/dist/widget.js"', manifest_txt)
              widget_txt = (out_dir / "ui" / "widget.ts").read_text(
                  encoding="utf-8"
              )
              self.assertIn("WIDGET_KIND = 'my-notes-panel'", widget_txt)
              self.assertIn("destroy(): void", widget_txt)
              self.assertNotIn("dispose(", widget_txt)
            self.assertEqual(
                (out_dir / "skills" / "my-notes" / "SKILL.md").is_file(),
                with_skill,
            )
            if flavor == "inproc":
              lib_txt = (out_dir / "src" / "lib.rs").read_text(encoding="utf-8")
              self.assertIn("pub struct MyNotes {", lib_txt)
              self.assertIn("impl Plugin for MyNotes {", lib_txt)
              self.assertNotIn("MyNotesPlugin", lib_txt)
              self.assertTrue(
                  (out_dir / "tests" / "my_notes_test.rs").is_file()
              )

            if flavor == "oop" and lang == "sh" and with_ui and with_skill:
              _rpc_round_trip(
                  ["sh", "run.sh"], out_dir, "my-notes", "my_notes_ping"
              )

            if self.imp_bin is not None:
              self.assertEqual(summary["imp_check"]["status"], "passed")
              is_live = flavor == "oop" and lang == "sh"
              self.assertEqual(summary["imp_check"]["live"], is_live)
              compat_args = ["plugin", "compat", str(out_dir), "--json"]
              if is_live:
                compat_args.append("--live")
              if self.baseline_schema is not None:
                compat_args.extend(
                    ["--baseline-schema", str(self.baseline_schema)]
                )
              compat = self._run_imp(compat_args, out_dir)
              compat_data = json.loads(compat.stdout)
              self.assertTrue(compat_data.get("ok"), compat.stdout)
              if is_live and with_ui and with_skill:
                tested = self._run_imp(
                    [
                        "plugin",
                        "test",
                        str(out_dir),
                        "my_notes_ping",
                        '{"name":"Ada"}',
                    ],
                    out_dir,
                )
                self.assertIn(
                    "Hello, Ada (from my-notes)!", tested.stdout.strip()
                )

  def test_widget_typescript_strict_check(self) -> None:
    """Typechecks the generated widget stub with strict tsc and Node strip."""
    tsc_bin = os.environ.get("TSC_BIN", "").strip() or shutil.which("tsc")
    node_bin = os.environ.get("NODE_BIN", "").strip() or shutil.which("node")
    if not tsc_bin and not node_bin:
      if os.environ.get("REQUIRE_TSC") == "1":
        self.fail("REQUIRE_TSC=1 but neither tsc nor node is available")
      self.skipTest("tsc/node not available")
    if os.environ.get("REQUIRE_TSC") == "1" and not tsc_bin:
      self.fail("REQUIRE_TSC=1 but tsc (or TSC_BIN) is not available")

    out_dir = self.tmp / "ui_check"
    rc, _, err = _run_cli(
        [
            "my-notes",
            "--flavor",
            "asset",
            "--with-ui",
            "--out",
            str(out_dir),
            "--no-imp-check",
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertEqual(rc, 0, err)

    if tsc_bin:
      tsc_env = dict(os.environ)
      if node_bin:
        node_dir = str(pathlib.Path(node_bin).parent)
        tsc_env["PATH"] = f"{node_dir}{os.pathsep}{tsc_env.get('PATH', '')}"
      needs_node = tsc_bin.endswith(".js") or not os.access(tsc_bin, os.X_OK)
      tsc_cmd = [node_bin, tsc_bin] if node_bin and needs_node else [tsc_bin]
      res = subprocess.run(
          [*tsc_cmd, "-p", str(out_dir / "ui" / "tsconfig.json"), "--noEmit"],
          env=tsc_env,
          capture_output=True,
          text=True,
          timeout=60,
          check=False,
      )
      self.assertEqual(res.returncode, 0, f"{res.stdout}\n{res.stderr}")

      # Verify structural compatibility with the `widget_sandbox.d.ts` ambient
      # `window.impFrame` contract (no legacy `@imp/sdk`, `IMP_WIDGET`, or
      # guest-initiated `confirmOneWay`).
      sandbox_dts = REPO_ROOT / "ui" / "src" / "widget_sandbox.d.ts"
      if os.environ.get("REQUIRE_TSC") == "1":
        self.assertTrue(sandbox_dts.is_file(), f"missing {sandbox_dts}")
      if sandbox_dts.is_file():
        dts_text = sandbox_dts.read_text(encoding="utf-8")
        self.assertNotIn("'@imp/sdk'", dts_text)
        self.assertNotIn("IMP_WIDGET", dts_text)
        self.assertNotIn("confirmOneWay", dts_text)
        self.assertIn("impFrame", dts_text)
        probe_dir = self.tmp / "ui_contract_probe"
        probe_dir.mkdir()
        shutil.copy2(sandbox_dts, probe_dir / "widget_sandbox.d.ts")
        shutil.copy2(out_dir / "ui" / "widget.ts", probe_dir / "widget.ts")
        (probe_dir / "probe.ts").write_text(
            "import type { DoorClass } from '@imp/core/doors';\n"
            "import type { ResolvedTheme } from '@imp/theme';\n"
            "import { mount, type MyNotesWidgetHandle } from './widget.ts';\n"
            "type MountHandle = { update?: (data: unknown) => void;"
            " destroy?: () => void };\n"
            "type MountFn = (root: HTMLElement, env?: unknown) =>"
            " void | (() => void) | MountHandle;\n"
            "export const checkedMount: MountFn = mount;\n"
            "export type CheckedHandle = MyNotesWidgetHandle extends"
            " MountHandle ? true : never;\n"
            "export const handleOk: CheckedHandle = true;\n"
            "export const frameBridge: ImpFrameBridge | undefined ="
            " window.impFrame;\n"
            "export const noLegacyBridge: 'IMP_WIDGET' extends keyof Window"
            " ? never : true = true;\n"
            "export const noGuestConfirm: 'confirmOneWay' extends keyof"
            " ImpFrameBridge ? never : true = true;\n"
            "export const doorOk: DoorClass = 'two-way';\n"
            "export type ThemeOk = ResolvedTheme['scheme'];\n",
            encoding="utf-8",
        )
        (probe_dir / "tsconfig.json").write_text(
            json.dumps({
                "compilerOptions": {
                    "target": "ES2022",
                    "module": "ES2022",
                    "moduleResolution": "bundler",
                    "lib": ["ES2022", "DOM", "DOM.Iterable"],
                    "strict": True,
                    "exactOptionalPropertyTypes": True,
                    "allowImportingTsExtensions": True,
                    "skipLibCheck": True,
                    "types": [],
                    "noEmit": True,
                },
                "files": ["./widget_sandbox.d.ts", "./widget.ts", "./probe.ts"],
            }),
            encoding="utf-8",
        )
        probe_res = subprocess.run(
            [*tsc_cmd, "-p", str(probe_dir / "tsconfig.json")],
            env=tsc_env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
        self.assertEqual(
            probe_res.returncode,
            0,
            f"{probe_res.stdout}\n{probe_res.stderr}",
        )

      # Emit compiled `ui/dist/widget.js` and verify `imp ui check --strict`.
      emit_res = subprocess.run(
          [
              *tsc_cmd,
              "-p",
              str(out_dir / "ui" / "tsconfig.json"),
              "--noEmit",
              "false",
              "--outDir",
              str(out_dir / "ui" / "dist"),
          ],
          env=tsc_env,
          capture_output=True,
          text=True,
          timeout=60,
          check=False,
      )
      self.assertEqual(
          emit_res.returncode, 0, f"{emit_res.stdout}\n{emit_res.stderr}"
      )
      self.assertTrue((out_dir / "ui" / "dist" / "widget.js").is_file())
      if self.imp_bin is not None:
        self._run_imp(["ui", "check", str(out_dir), "--strict"], out_dir)

    if node_bin:
      # Confirm erasable TypeScript syntax and mount/update/destroy lifecycle.
      check_js = (
          "const assert = require('node:assert/strict');"
          "const fs = require('node:fs');"
          "const mod = require('node:module');"
          "(async () => {"
          "  if (typeof mod.stripTypeScriptTypes !== 'function') return;"
          "  const src = fs.readFileSync(process.argv[1], 'utf8');"
          "  const out = mod.stripTypeScriptTypes(src, { mode: 'strip' });"
          "  assert.ok(out.includes('export function mount'));"
          "  assert.ok(out.includes('destroy()'));"
          "  assert.ok(!out.includes('dispose('));"
          "  const mk = (tag) => {"
          "    const el = { tag, dataset: {}, style: {}, textContent: '',"
          "      children: [], parent: null,"
          "      append(...xs) { for (const x of xs) { x.parent = el;"
          "        el.children.push(x); } },"
          "      remove() { if (el.parent) el.parent.children ="
          "        el.parent.children.filter((c) => c !== el); } };"
          "    return el;"
          "  };"
          "  globalThis.document = { createElement: mk };"
          "  const url = 'data:text/javascript;base64,' +"
          "    Buffer.from(out).toString('base64');"
          "  const w = await import(url);"
          "  assert.equal(w.WIDGET_KIND, 'my-notes-panel');"
          "  const host = mk('div');"
          "  const h = w.mount(host, { surfaceId: 's1', theme: 'dark',"
          "    capabilities: [] });"
          "  assert.equal(host.children.length, 1);"
          "  assert.equal(host.children[0].dataset.widgetKind,"
          "    'my-notes-panel');"
          "  h.update({ status: 'ok', detail: 'synced' });"
          "  assert.equal(host.children[0].children[1].textContent, 'synced');"
          "  h.update(null);"
          "  assert.equal(host.children[0].children[1].textContent,"
          "    'No data connected yet.');"
          "  h.destroy();"
          "  assert.equal(host.children.length, 0);"
          "})().catch((e) => { console.error(e); process.exit(1); });"
      )
      res = subprocess.run(
          [node_bin, "-e", check_js, str(out_dir / "ui" / "widget.ts")],
          capture_output=True,
          text=True,
          timeout=30,
          check=False,
      )
      self.assertEqual(res.returncode, 0, f"{res.stdout}\n{res.stderr}")

  def test_with_page_matrix_idempotency_validation_and_ts(self) -> None:
    """Exercises --with-page across flavors/modes, offline errors, and tsc."""
    if os.environ.get("REQUIRE_IMP") == "1":
      self.assertIsNotNone(self.imp_bin, "REQUIRE_IMP=1 but imp not found")

    # Default mode follows trust ring: frame for asset/oop, module for inproc.
    for flavor, expected_mode in (
        ("asset", "frame"),
        ("oop", "frame"),
        ("inproc", "module"),
    ):
      opts = SCAFFOLD.parse_options([
          "my-notes",
          "--flavor",
          flavor,
          "--with-page",
          "--out",
          str(self.tmp / f"def_{flavor}"),
          "--no-imp-check",
      ])
      self.assertEqual(opts.page_mode, expected_mode)

    # Reject invalid --with-page CLI combinations.
    for bad_args in (
        ["my-notes", "--page-mode", "frame"],
        ["settings", "--with-page"],
        ["workbench", "--with-page"],
        ["prototype", "--with-page"],
        ["a" * 33, "--with-page"],
    ):
      with self.subTest(bad_args=bad_args):
        with self.assertRaises(SCAFFOLD.ValidationError):
          SCAFFOLD.parse_options([
              *bad_args,
              "--out",
              str(self.tmp / "bad_cli"),
              "--no-imp-check",
          ])

    # Reserved slash verb ("theme") emits `slash = ""` with no slash_arg_param.
    theme_dir = self.tmp / "theme_page"
    rc, _, err = _run_cli(
        [
            "theme",
            "--flavor",
            "asset",
            "--with-page",
            "--out",
            str(theme_dir),
            "--no-imp-check",
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertEqual(rc, 0, err)
    theme_toml = (theme_dir / "plugin.toml").read_text(encoding="utf-8")
    self.assertIn('slash = ""', theme_toml)
    self.assertNotIn("slash_arg_param", theme_toml)

    # Full flavor x page-mode matrix (+ combined --with-ui --with-page).
    tsc_bin = os.environ.get("TSC_BIN", "").strip() or shutil.which("tsc")
    node_bin = os.environ.get("NODE_BIN", "").strip() or shutil.which("node")
    tsc_env = dict(os.environ)
    if node_bin:
      tsc_env["PATH"] = (
          f"{pathlib.Path(node_bin).parent}{os.pathsep}{tsc_env.get('PATH', '')}"
      )
    tsc_cmd: list[str] | None = None
    if tsc_bin:
      if node_bin and (
          tsc_bin.endswith(".js") or not os.access(tsc_bin, os.X_OK)
      ):
        tsc_cmd = [node_bin, tsc_bin]
      else:
        tsc_cmd = [tsc_bin]

    combos = [
        ("asset", None, "frame", False),
        ("asset", None, "module", False),
        ("oop", "sh", "frame", False),
        ("oop", "sh", "module", False),
        ("oop", "sh", "frame", True),
        ("oop", "rust", "frame", False),
        ("inproc", None, "module", False),
        ("inproc", None, "frame", False),
    ]
    for flavor, lang, mode, with_ui in combos:
      label = f"pg_{flavor}_{lang or 'na'}_{mode}_ui{int(with_ui)}"
      with self.subTest(case=label):
        out_dir = self.tmp / label
        args = [
            "my-notes",
            "--flavor",
            flavor,
            "--with-page",
            "--page-mode",
            mode,
            "--out",
            str(out_dir),
            "--json",
        ]
        if lang:
          args.extend(["--lang", lang])
        if with_ui:
          args.append("--with-ui")
        rc, out, err = _run_cli(args, env_overrides=self._scaffold_env())
        self.assertEqual(rc, 0, f"{label}: {err}")
        summary = json.loads(out)
        self.assertEqual(summary["status"], "created")
        self.assertEqual(summary["page_mode"], mode)
        # Idempotent re-run reports unchanged.
        rc2, out2, err2 = _run_cli(args, env_overrides=self._scaffold_env())
        self.assertEqual(rc2, 0, f"{label} rerun: {err2}")
        self.assertEqual(json.loads(out2)["status"], "unchanged")

        raw = (out_dir / "plugin.toml").read_text(encoding="utf-8")
        if tomllib is not None:
          parsed = tomllib.loads(raw)
          self.assertEqual(
              SCAFFOLD._parse_toml_subset(raw),  # pylint: disable=protected-access
              parsed,
              f"TOML fallback drift in {label}",
          )
          self.assertIn("widgets", parsed["capabilities"]["allow"])
          self.assertNotIn("widgets", parsed["ui"])
          self.assertEqual(parsed["ui"]["blocks"][0]["kind"], "my_notes.page")
          self.assertEqual(parsed["ui"]["pages"][0]["id"], "my-notes")
          self.assertEqual(parsed["ui"]["pages"][0]["mode"], mode)
          self.assertEqual(
              parsed["ui"]["pages"][0]["icon"], SCAFFOLD.DEFAULT_PAGE_ICON
          )
        for p in out_dir.rglob("*"):
          if p.is_file():
            self.assertNotIn(p.suffix.lower(), PLAIN_JS_SUFFIXES)
        if mode == "module":
          self.assertTrue((out_dir / "ui" / "index.ts").is_file())
          self.assertTrue((out_dir / "ui" / "my-notes.css").is_file())
        else:
          self.assertTrue((out_dir / "ui" / "page.ts").is_file())
        if self.imp_bin is not None:
          check_args = ["plugin", "check", str(out_dir), "--strict"]
          if flavor == "oop" and lang == "sh":
            check_args.append("--live")
          self._run_imp(check_args, out_dir)
          self._run_imp(["plugin", "compat", str(out_dir)], out_dir)
        if tsc_cmd is not None and label in (
            "pg_oop_sh_frame_ui0",
            "pg_oop_sh_frame_ui1",
            "pg_inproc_na_module_ui0",
            "pg_asset_na_frame_ui0",
        ):
          emit = subprocess.run(
              [
                  *tsc_cmd,
                  "-p",
                  str(out_dir / "ui" / "tsconfig.json"),
                  "--noEmit",
                  "false",
                  "--outDir",
                  str(out_dir / "ui" / "dist"),
              ],
              env=tsc_env,
              capture_output=True,
              text=True,
              timeout=60,
              check=False,
          )
          self.assertEqual(emit.returncode, 0, f"{emit.stdout}\n{emit.stderr}")
          if flavor == "asset" or (flavor == "oop" and lang == "sh"):
            venv = dict(tsc_env)
            if self.imp_bin is not None:
              venv["IMP_BIN"] = self.imp_bin
            vcmd = subprocess.run(
                [str(out_dir / "verifiers" / "verify.sh")],
                env=venv,
                capture_output=True,
                text=True,
                timeout=60,
                check=False,
            )
            self.assertEqual(
                vcmd.returncode, 0, f"{vcmd.stdout}\n{vcmd.stderr}"
            )

    # Offline validator rejects malformed [[ui.pages]] and legacy [ui] keys.
    mod_opts = SCAFFOLD.parse_options([
        "my-notes",
        "--flavor",
        "inproc",
        "--with-page",
        "--page-mode",
        "module",
        "--out",
        str(self.tmp / "off_mod"),
        "--no-imp-check",
    ])
    mod_files = SCAFFOLD.render_scaffold(mod_opts)
    frm_opts = SCAFFOLD.parse_options([
        "my-notes",
        "--flavor",
        "oop",
        "--with-page",
        "--page-mode",
        "frame",
        "--out",
        str(self.tmp / "off_frm"),
        "--no-imp-check",
    ])
    frm_files = SCAFFOLD.render_scaffold(frm_opts)

    def mut(files: list[Any], rel: str, old: str, new: str) -> list[Any]:
      out = []
      hit = False
      for item in files:
        if item.rel_path == rel:
          txt = item.content.decode("utf-8")
          nxt = txt.replace(old, new, 1)
          hit = nxt != txt
          out.append(
              SCAFFOLD.RenderedFile(rel, nxt.encode("utf-8"), item.executable)
          )
        else:
          out.append(item)
      self.assertTrue(hit, f"{old!r} not found in {rel}")
      return out

    dup_page_toml = (
        'focus = true\n\n[[ui.pages]]\nid = "my-notes"\ntitle = "Dup"\n'
        'icon = "file"\nmode = "frame"\nframe_entry = "ui/dist/page.js"'
    )
    bad_offline_toml = (
        "focus = true\n[ui.pages.offline]\n"
        "row_budget_pct = 80\nedge_budget_pct = 20"
    )
    bad_page_cases = [
        (
            mod_opts,
            "bad id",
            mut(mod_files, "plugin.toml", 'id = "my-notes"', 'id = "MyNotes"'),
        ),
        (
            mod_opts,
            "reserved id",
            mut(mod_files, "plugin.toml", 'id = "my-notes"', 'id = "settings"'),
        ),
        (
            mod_opts,
            "unknown field",
            mut(mod_files, "plugin.toml", "focus = true",
                "focus = true\nextra = 1"),
        ),
        (
            mod_opts,
            "requires_plugin",
            mut(mod_files, "plugin.toml", "focus = true",
                'focus = true\nrequires_plugin = "swarm"'),
        ),
        (
            mod_opts,
            "unowned widget",
            mut(mod_files, "plugin.toml", 'widget = "my_notes.page"',
                'widget = "workbench.settings"'),
        ),
        (
            mod_opts,
            "legacy widgets",
            mut(mod_files, "plugin.toml", 'entry = "ui/dist/index.js"',
                'entry = "ui/dist/index.js"\nwidgets = ["my_notes.page"]'),
        ),
        (
            mod_opts,
            "reserved slash",
            mut(mod_files, "plugin.toml", 'slash = "my-notes"',
                'slash = "theme"'),
        ),
        (
            mod_opts,
            "reserved param",
            mut(mod_files, "plugin.toml", 'params = ["q"]',
                'params = ["q", "token"]'),
        ),
        (
            mod_opts,
            "unlisted filter",
            mut(mod_files, "plugin.toml", 'filter_params = ["q"]',
                'filter_params = ["tab"]'),
        ),
        (
            mod_opts,
            "priority 1000",
            mut(mod_files, "plugin.toml", "nav_order = 60",
                "nav_order = 60\ndefault_priority = 1000"),
        ),
        (
            mod_opts,
            "css hex",
            mut(mod_files, "ui/my-notes.css", "var(--imp-fg)", "#ffffff"),
        ),
        (
            mod_opts,
            "cross-plugin import",
            mut(mod_files, "ui/index.ts", "export const PAGE_ID",
                "import '../../swarm/ui/index';\nexport const PAGE_ID"),
        ),
        (
            frm_opts,
            "missing widgets cap",
            mut(frm_files, "plugin.toml", ', "widgets"', ""),
        ),
        (
            frm_opts,
            "frame traversal",
            mut(frm_files, "plugin.toml", 'frame_entry = "ui/dist/page.js"',
                'frame_entry = "ui/dist/../page.js"'),
        ),
        (
            frm_opts,
            "frame nav_widget",
            mut(frm_files, "plugin.toml", "focus = true",
                'focus = true\nnav_widget = "my_notes.page"'),
        ),
        (
            frm_opts,
            "dup page id",
            mut(frm_files, "plugin.toml", "focus = true", dup_page_toml),
        ),
        (
            frm_opts,
            "bad offline budget",
            mut(frm_files, "plugin.toml", "focus = true", bad_offline_toml),
        ),
    ]
    for opts, label, files in bad_page_cases:
      with self.subTest(bad=label):
        with self.assertRaises(SCAFFOLD.ValidationError):
          SCAFFOLD.validate_offline(opts, files)

  def test_rust_oop_and_inproc_compile_and_run(self) -> None:
    """Compiles, tests, and probes generated Rust OOP and inproc scaffolds."""
    cargo_bin = shutil.which("cargo")
    root_cargo = REPO_ROOT / "Cargo.toml"
    core_dir = REPO_ROOT / "core"
    if not cargo_bin or not root_cargo.is_file() or not core_dir.is_dir():
      if os.environ.get("REQUIRE_CARGO") == "1":
        self.fail("REQUIRE_CARGO=1 but cargo or workspace core/ is unavailable")
      self.skipTest("cargo or workspace core/ not available in this runner")

    offline = (
        ["--offline"] if os.environ.get("CARGO_NET_ONLINE") != "1" else []
    )
    cargo_env = dict(os.environ)
    cargo_env.setdefault("RUSTFLAGS", "-D warnings")

    # 1. Standalone OOP Rust plugin: build, unit test, RPC smoke, live imp.
    oop_dir = self.tmp / "oop_rust"
    rc, _, err = _run_cli(
        [
            "my-notes",
            "--flavor",
            "oop",
            "--lang",
            "rust",
            "--with-ui",
            "--with-skill",
            "--out",
            str(oop_dir),
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertEqual(rc, 0, err)
    for subcmd in ("build", "test"):
      res = subprocess.run(
          [
              cargo_bin,
              subcmd,
              *offline,
              "--target-dir",
              str(oop_dir / "target"),
          ],
          cwd=str(oop_dir),
          env=cargo_env,
          capture_output=True,
          text=True,
          timeout=180,
          check=False,
      )
      self.assertEqual(
          res.returncode,
          0,
          f"oop rust cargo {subcmd} failed:\n{res.stdout}\n{res.stderr}",
      )
    _rpc_round_trip(
        ["./target/debug/impromptu-my-notes"],
        oop_dir,
        "my-notes",
        "my_notes_ping",
    )
    if self.imp_bin is not None:
      self._run_imp(
          ["plugin", "check", str(oop_dir), "--strict", "--live"], oop_dir
      )
      compat_args = ["plugin", "compat", str(oop_dir), "--live", "--json"]
      if self.baseline_schema is not None:
        compat_args.extend(["--baseline-schema", str(self.baseline_schema)])
      compat = self._run_imp(compat_args, oop_dir)
      self.assertTrue(json.loads(compat.stdout).get("ok"), compat.stdout)
      tested = self._run_imp(
          ["plugin", "test", str(oop_dir), "my_notes_ping", '{"name":"Ada"}'],
          oop_dir,
      )
      self.assertIn("Hello, Ada (from my-notes)!", tested.stdout.strip())

    # 2. In-process Rust plugin crate inside an isolated copy of the workspace
    #    manifest + core/ (never touches the repo's plugins/ or Cargo.lock).
    ws_dir = self.tmp / "ws"
    (ws_dir / "plugins").mkdir(parents=True)
    shutil.copytree(core_dir, ws_dir / "core")
    raw_ws = root_cargo.read_text(encoding="utf-8")
    patched_ws, count = re.subn(
        r"(?ms)^members\s*=\s*\[.*?\]",
        'members = ["core", "plugins/*"]',
        raw_ws,
        count=1,
    )
    self.assertEqual(count, 1, "failed to narrow workspace members")
    (ws_dir / "Cargo.toml").write_text(patched_ws, encoding="utf-8")
    root_lock = REPO_ROOT / "Cargo.lock"
    if root_lock.is_file():
      shutil.copy2(root_lock, ws_dir / "Cargo.lock")

    inproc_dir = ws_dir / "plugins" / "my-notes"
    rc, _, err = _run_cli(
        [
            "my-notes",
            "--flavor",
            "inproc",
            "--with-ui",
            "--with-skill",
            "--out",
            str(inproc_dir),
        ],
        env_overrides=self._scaffold_env(),
    )
    self.assertEqual(rc, 0, err)
    inproc_env = dict(os.environ)
    res = subprocess.run(
        [
            cargo_bin,
            "test",
            *offline,
            "-p",
            "impromptu_my_notes",
            "--target-dir",
            str(self.tmp / "ws_target"),
        ],
        cwd=str(ws_dir),
        env=inproc_env,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    self.assertEqual(
        res.returncode,
        0,
        f"inproc cargo test failed:\n{res.stdout}\n{res.stderr}",
    )
    clippy_check = subprocess.run(
        [cargo_bin, "clippy", "--version"],
        capture_output=True,
        text=True,
        check=False,
    )
    if clippy_check.returncode == 0:
      res = subprocess.run(
          [
              cargo_bin,
              "clippy",
              *offline,
              "--no-deps",
              "-p",
              "impromptu_my_notes",
              "--all-targets",
              "--target-dir",
              str(self.tmp / "ws_target"),
              "--",
              "-D",
              "warnings",
          ],
          cwd=str(ws_dir),
          env=inproc_env,
          capture_output=True,
          text=True,
          timeout=300,
          check=False,
      )
      self.assertEqual(
          res.returncode,
          0,
          f"inproc cargo clippy failed:\n{res.stdout}\n{res.stderr}",
      )


if __name__ == "__main__":
  unittest.main(verbosity=2)
