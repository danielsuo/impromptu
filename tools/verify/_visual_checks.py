#!/usr/bin/env python3
"""Unified visual check runner and structured report generator.

Invoked by ``tools/verify/visual_checks.sh``. Uses only the Python 3.11+
standard library so Web/PWA visual checks and iOS Simulator report generation
start in <0.1s with zero Rust/Cargo compilation.

Subcommands:
  run         Discover and execute headless Chrome CDP/visual suites without
              aborting on the first failure, collect PNG screenshots, and emit
              ``visual-report.json`` plus a Markdown summary.
  ios-report    Convert an iOS Simulator ``xcodebuild`` / ``xcresulttool`` run
                and captured Simulator PNGs into the same ``visual-report.json``
                schema and Markdown summary (indexing
                ``ios-visual-matrix.json``).
  emit-plugins  Discover all OSS ``plugin.toml`` / ``ui/plugin.toml`` UI
                manifests and emit normalized JSON for Web CDP & iOS Simulator.
"""

from __future__ import annotations

import argparse
from concurrent import futures
import dataclasses
import datetime
import json
import os
import pathlib
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
from typing import Any

Path = pathlib.Path

SCHEMA_VERSION = 1
WORKFLOW_NAME = "Visual Checks"
DEFAULT_CRAWLER_VIEWPORTS = "1440x900,390x844,844x390"
DEFAULT_MOBILE_EXTRA_VIEWPORTS = "844x390"
DEFAULT_MAX_ARTIFACT_BYTES = 23_000_000  # ~22 MiB (<=25 MiB issue-filer cap)
DEFAULT_TIMEOUT_SECS = 180
MAX_ERRORS_PER_SUITE = 25
MAX_LINE_CHARS = 400
MAX_FAILING_CELLS = 100

DISCOVERY_ROOTS = ("agent", "clients", "packages", "state")
SKIP_DIRS = frozenset(
    {".git", ".jj", "__pycache__", "dist", "node_modules", "target"}
)
NON_STACK_DIRS = frozenset({
    "agent",
    "agents",
    "clients",
    "core",
    "docs",
    "eval",
    "imp",
    "node_modules",
    "packages",
    "scripts",
    "skills",
    "specs",
    "state",
    "target",
    "tools",
    "ui",
    "verifiers",
})

SURFACE_CRAWLER_REL = "clients/web/tests/surface_crawler_cdp.test.ts"
ZONE_A_REL = "clients/mobile/tests/zone_a_viewport_cdp.test.ts"
OMNIBOX_KB_REL = "packages/workbench/ui/tests/omnibox_keyboard_cdp.test.ts"
CORE_BASELINE_SUITES = frozenset({
    SURFACE_CRAWLER_REL,
    ZONE_A_REL,
    OMNIBOX_KB_REL,
})

# Schedule historically longest suites early to avoid tail stragglers.
PRIORITY_ORDER = (
    SURFACE_CRAWLER_REL,
    "packages/swarm/ui/tests/swarm_ui_cdp.test.ts",
    "packages/flywheel/ui/tests/flywheel_cdp.test.ts",
    "packages/swarm/ui/tests/flywheel_channel_cdp.test.ts",
    "packages/swarm/ui/tests/feed_reply_thread_cdp.test.ts",
    "packages/swarm/ui/tests/scroll_pin_cdp.test.ts",
    "clients/web/tests/m3b_overlays_cdp.test.ts",
    "packages/models/ui/tests/models_ui_cdp.test.ts",
    "packages/workbench/ui/tests/workbench_attachments_cdp.test.ts",
    "packages/workbench/ui/tests/provider_onboarding_cdp.test.ts",
    "clients/web/tests/interaction_roundtrip_cdp.test.ts",
)

# Suites enforcing tight wall-clock perf/LoAF/IDB-prime budgets run sequentially
# after the parallel pool so sibling headless Chrome instances do not contend
# for CPU or IndexedDB I/O (keeping every assertion threshold intact).
SERIAL_SUITES = frozenset({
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
})

# Audited directory-valued screenshot environment variables in existing suites.
SCREENSHOT_DIR_ENV_VARS = (
    "BRIEF_CDP_SHOT_DIR",
    "COS_CDP_SHOT_DIR",
    "IMP_AGENTS_CAPTURE_DIR",
    "IMP_AUX_SHOTS_DIR",
    "IMP_BRIEF_SHOT_DIR",
    "IMP_BRIEF_SWIPE_SHOT_DIR",
    "IMP_CAPTURE_DIR",
    "IMP_CRUD_SHOTS_DIR",
    "IMP_FB_SHOT_DIR",
    "IMP_FLOAT_SHOT_DIR",
    "IMP_FLYWHEEL_SCREENSHOT_DIR",
    "IMP_GO_SHOT_DIR",
    "IMP_M3_CAPTURE_DIR",
    "IMP_MENTION_SHOT_DIR",
    "IMP_MOBILE_SHOT_DIR",
    "IMP_NAV_DRAG_SHOTS_DIR",
    "IMP_NAV_SHOTS_DIR",
    "IMP_PAGES_SHOT_DIR",
    "IMP_PAIR_QR_SHOTS_DIR",
    "IMP_PS_SHOT_DIR",
    "IMP_RAIL_SHOTS_DIR",
    "IMP_SAVE_SCREENSHOTS",
    "IMP_SAVE_SHOTS_DIR",
    "IMP_SCREENSHOT_DIR",
    "IMP_SHOTS_DIR",
    "IMP_SHOT_DIR",
    "IMP_TAG_SHOT_DIR",
    "IMP_TASKS_CAPTURE_DIR",
    "IMP_TASKS_PIPELINE_SCREENSHOT_DIR",
    "IMP_TASKS_SCREENSHOT_DIR",
    "IMP_VIEWS_SHOT_DIR",
    "IMP_VISUAL_OUT_DIR",
    "QUOTA_SCREENSHOT_DIR",
    "S2T_SCREENSHOT_DIR",
)

_ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
_SERVER_BIN_RE = re.compile(
    r"""env(?:\[['"](?:IMP_BIN|IMP_VIEWS_BIN)['"]\]|\.(?:IMP_BIN|IMP_VIEWS_BIN)\b)"""
)
_COUNT_RE = re.compile(
    r"^\s*(?:ℹ|#)\s+(tests|suites|pass|fail|cancelled|skipped|todo)\s+(\d+)\s*$"
)
_ERROR_LINE_RE = re.compile(
    r"(?:AssertionError|TypeError|ReferenceError|SyntaxError|RangeError|"
    r"ModuleNotFoundError|Error:|ENOENT|ENOTEMPTY|"
    r"^\s*\[\d+x\d+/(?:dark|light)/[^\]]+\])"
)
_CONSOLE_LINE_RE = re.compile(
    r"(?:console error|page error|HTTP 4xx/5xx|CSP error|unhandled rejection|"
    r"runtime error)",
    re.IGNORECASE,
)
_GEOMETRY_LINE_RE = re.compile(
    r"(?:overflow|occlud|clipped|tab-clip|bleed|bottom=\d|omniTop=\d|"
    r"mainBottom=\d|header\.y|bottombar|tabular-nums|chip spacing|"
    r"contentOffset|safeArea|topbar|innerHeight|visualViewport)",
    re.IGNORECASE,
)
_CELL_TAG_RE = re.compile(
    r"\[(\d{2,5}x\d{2,5})/(dark|light)/([^\]#/\s]+)(?:#([^\]]+))?\]"
)
_IOS_ERROR_RE = re.compile(
    r"(?:XCTAssert|error:|Test Case .* failed|\*\* TEST FAILED \*\*|"
    r"\*\* BUILD FAILED \*\*)"
)
_CANCELLED_MSG = "test did not finish before its parent and was cancelled"


@dataclasses.dataclass(frozen=True)
class SuiteSpec:
  name: str
  rel_path: str
  abs_path: Path
  slug: str
  tier: str  # "frontend" | "server"
  shot_env_vars: tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class RunConfig:
  """Resolved runtime configuration for a Web/PWA visual check run."""

  root: Path
  out_dir: Path
  node_bin: str
  chrome_bin: str
  tsc_bin: str
  imp_bin: str
  mobile_www_dir: str
  crawler_viewports: str
  mobile_extra_viewports: str
  timeout_secs: int
  jobs: int
  max_artifact_bytes: int
  job_name: str
  tier: str


def strip_ansi(text: str) -> str:
  return _ANSI_RE.sub("", text)


def _clip(line: str, limit: int = MAX_LINE_CHARS) -> str:
  s = line.strip()
  if len(s) <= limit:
    return s
  return s[: limit - 3] + "..."


def _dedup_cap(
    items: list[str], limit: int = MAX_ERRORS_PER_SUITE
) -> list[str]:
  """Clip, deduplicate, and cap non-empty diagnostic lines."""
  out: list[str] = []
  seen: set[str] = set()
  for raw in items:
    val = _clip(raw)
    if not val or val in seen:
      continue
    seen.add(val)
    out.append(val)
    if len(out) >= limit:
      break
  return out


def _utc_now_iso() -> str:
  return (
      datetime.datetime.now(datetime.timezone.utc)
      .replace(microsecond=0)
      .isoformat()
      .replace("+00:00", "Z")
  )


def _resolve_commit_sha(root: Path) -> str:
  """Return GITHUB_SHA or local git HEAD SHA when available."""
  env_sha = os.environ.get("GITHUB_SHA", "").strip()
  if env_sha:
    return env_sha
  if (root / ".git").exists():
    try:
      proc = subprocess.run(
          ["git", "rev-parse", "HEAD"],
          cwd=root,
          capture_output=True,
          text=True,
          timeout=5,
          check=False,
      )
      if proc.returncode == 0 and proc.stdout.strip():
        return proc.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
      pass
  return ""


def _suite_slug(rel_path: str) -> str:
  stem = rel_path
  if stem.endswith(".test.ts"):
    stem = stem[: -len(".test.ts")]
  elif stem.endswith(".ts"):
    stem = stem[: -len(".ts")]
  slug = re.sub(r"[^A-Za-z0-9._-]+", "__", stem.strip("/"))
  return slug.strip("_") or "suite"


def inspect_suite(path: Path, root: Path) -> SuiteSpec:
  """Classify a single TypeScript CDP/Chrome test file."""
  abs_path = path.resolve()
  try:
    rel_path = abs_path.relative_to(root.resolve()).as_posix()
  except ValueError:
    rel_path = abs_path.as_posix()
  text = abs_path.read_text(encoding="utf-8", errors="replace")
  tier = "server" if _SERVER_BIN_RE.search(text) else "frontend"
  shot_vars = tuple(v for v in SCREENSHOT_DIR_ENV_VARS if v in text)
  base = abs_path.name
  name = (
      base[: -len(".test.ts")] if base.endswith(".test.ts") else abs_path.stem
  )
  return SuiteSpec(
      name=name,
      rel_path=rel_path,
      abs_path=abs_path,
      slug=_suite_slug(rel_path),
      tier=tier,
      shot_env_vars=shot_vars,
  )


def discover_suites(root: Path, tier: str = "all") -> list[SuiteSpec]:
  """Discover all ``*cdp*.test.ts`` and ``*chrome*.test.ts`` suites."""
  found: list[Path] = []
  for top in DISCOVERY_ROOTS:
    base = root / top
    if not base.is_dir():
      continue
    for dirpath, dirnames, filenames in os.walk(base):
      dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
      for fn in sorted(filenames):
        if fn.endswith(".test.ts") and ("cdp" in fn or "chrome" in fn):
          found.append(Path(dirpath) / fn)
  specs = [inspect_suite(p, root) for p in sorted(found)]
  if tier != "all":
    specs = [s for s in specs if s.tier == tier]
  prio = {rel: idx for idx, rel in enumerate(PRIORITY_ORDER)}
  specs.sort(key=lambda s: (prio.get(s.rel_path, len(prio)), s.rel_path))
  return specs


def _discover_stack_toolchain(root: Path) -> tuple[str, str]:
  """Mirror build_frontend.sh optional ``<stack>/deploy/frontend_toolchain.sh``."""
  node_bin = ""
  tsc_bin = ""
  if not root.is_dir():
    return node_bin, tsc_bin
  for entry in sorted(root.iterdir()):
    if entry.name in NON_STACK_DIRS or entry.is_symlink() or not entry.is_dir():
      continue
    if not (
        (entry / "plugins").is_dir()
        or (entry / "verifiers" / "arch_ratchet.toml").is_file()
    ):
      continue
    helper = entry / "deploy" / "frontend_toolchain.sh"
    if not helper.is_file() or helper.is_symlink():
      continue
    try:
      proc = subprocess.run(
          ["bash", str(helper), "--root", str(root)],
          capture_output=True,
          text=True,
          timeout=10,
          check=False,
      )
    except (OSError, subprocess.TimeoutExpired):
      continue
    if proc.returncode != 0:
      continue
    for raw in proc.stdout.splitlines():
      line = raw.strip()
      if line.startswith("NODE_BIN=") and not node_bin:
        val = line.split("=", 1)[1]
        if val.startswith("/") and os.access(val, os.X_OK):
          node_bin = val
      elif line.startswith("TSC_BIN=") and not tsc_bin:
        val = line.split("=", 1)[1]
        if val.startswith("/") and Path(val).is_file():
          tsc_bin = val
    if node_bin and tsc_bin:
      break
  return node_bin, tsc_bin


def resolve_toolchain(
    root: Path,
    node_arg: str,
    chrome_arg: str,
    tsc_arg: str,
) -> tuple[str, str, str]:
  """Resolve executable Node.js, headless Chrome, and optional tsc paths."""
  node_bin = node_arg.strip() or os.environ.get("NODE_BIN", "").strip()
  if node_bin:
    if not (Path(node_bin).is_file() and os.access(node_bin, os.X_OK)):
      node_bin = ""
  else:
    node_bin = shutil.which("node") or ""

  tsc_bin = tsc_arg.strip() or os.environ.get("TSC_BIN", "").strip()
  if not tsc_bin:
    tsc_bin = shutil.which("tsc") or ""

  if not node_bin or not tsc_bin:
    stack_node, stack_tsc = _discover_stack_toolchain(root)
    if not node_bin and not (
        node_arg.strip() or os.environ.get("NODE_BIN", "").strip()
    ):
      node_bin = stack_node
    if not tsc_bin and not (
        tsc_arg.strip() or os.environ.get("TSC_BIN", "").strip()
    ):
      tsc_bin = stack_tsc

  explicit_chrome = (
      chrome_arg.strip()
      or os.environ.get("IMP_CHROME_BIN", "").strip()
      or os.environ.get("CHROME_BIN", "").strip()
  )
  chrome_bin = ""
  if explicit_chrome:
    if Path(explicit_chrome).is_file() and os.access(explicit_chrome, os.X_OK):
      chrome_bin = explicit_chrome
  else:
    for cand in (
        "google-chrome",
        "google-chrome-stable",
        "chromium",
        "chromium-browser",
    ):
      found = shutil.which(cand)
      if found:
        chrome_bin = found
        break

  return node_bin, chrome_bin, tsc_bin


def build_repro_command(suite: SuiteSpec, cfg: RunConfig) -> str:
  """Return a concise, portable single-suite repro command."""
  env_parts = ["IMP_REQUIRE_CDP=1"]
  if suite.rel_path == SURFACE_CRAWLER_REL:
    if cfg.crawler_viewports:
      env_parts.append(
          f"IMP_CRAWLER_VIEWPORTS={shlex.quote(cfg.crawler_viewports)}"
      )
    env_parts.append("IMP_VISUAL_OUT_DIR=/tmp/imp-visual-repro")
  elif suite.rel_path == ZONE_A_REL:
    env_parts.append("IMP_MOBILE_WWW_DIR=clients/mobile/www")
    if cfg.mobile_extra_viewports:
      env_parts.append(
          f"IMP_MOBILE_EXTRA_VIEWPORTS={shlex.quote(cfg.mobile_extra_viewports)}"
      )
    env_parts.append("IMP_MOBILE_SHOT_DIR=/tmp/imp-visual-repro")
  elif suite.shot_env_vars:
    env_parts.append(f"{suite.shot_env_vars[0]}=/tmp/imp-visual-repro")
  if suite.tier == "server":
    env_parts.append("IMP_BIN=target/debug/imp")
  return (
      f"{' '.join(env_parts)} node --experimental-strip-types --no-warnings "
      f"{shlex.quote(suite.rel_path)}"
  )


def parse_node_test_output(raw_output: str) -> dict[str, Any]:
  """Extract counts, failing tests, errors, console/geometry hints, and cells."""
  clean = strip_ansi(raw_output)
  lines = clean.splitlines()
  counts: dict[str, int] = {}
  for line in lines:
    m = _COUNT_RE.match(line)
    if m:
      counts[m.group(1)] = int(m.group(2))

  fail_idx = -1
  for i, line in enumerate(lines):
    if line.strip().startswith("✖ failing tests:"):
      fail_idx = i
      break

  failures: list[str] = []
  errors: list[str] = []
  console_errors: list[str] = []
  geometry: list[str] = []
  affected: list[dict[str, str]] = []
  seen_affected: set[tuple[str, str, str, str]] = set()

  scan_lines = lines[fail_idx + 1 :] if fail_idx >= 0 else lines
  # Split failing blocks so cancelled child subtests do not bury root errors.
  blocks: list[list[str]] = []
  cur: list[str] = []
  for line in scan_lines:
    if line.startswith("test at ") and cur:
      blocks.append(cur)
      cur = [line]
    else:
      cur.append(line)
  if cur:
    blocks.append(cur)

  real_blocks = [b for b in blocks if not any(_CANCELLED_MSG in ln for ln in b)]
  target_blocks = real_blocks if real_blocks else blocks
  for block in target_blocks:
    for line in block:
      stripped = line.strip()
      if stripped.startswith("✖ "):
        failures.append(stripped[2:])
      if _ERROR_LINE_RE.search(line):
        errors.append(stripped)
      if _CONSOLE_LINE_RE.search(line):
        console_errors.append(stripped)
      if _GEOMETRY_LINE_RE.search(line):
        geometry.append(stripped)
      for tm in _CELL_TAG_RE.finditer(line):
        key = (tm.group(1), tm.group(2), tm.group(3), tm.group(4) or "default")
        if key not in seen_affected:
          seen_affected.add(key)
          affected.append({
              "viewport": key[0],
              "theme": key[1],
              "view": key[2],
              "subtab": key[3],
          })

  # Also catch stderr errors emitted before the `✖ failing tests:` footer.
  if fail_idx > 0:
    for line in lines[:fail_idx]:
      if _ERROR_LINE_RE.search(line):
        errors.append(line.strip())

  return {
      "counts": counts,
      "failures": _dedup_cap(failures),
      "errors": _dedup_cap(errors),
      "console_errors": _dedup_cap(console_errors),
      "geometry": _dedup_cap(geometry),
      "affected": affected[:MAX_FAILING_CELLS],
      "tail": [_clip(ln) for ln in lines[-20:] if ln.strip()],
  }


def _collect_pngs(base_dir: Path, out_dir: Path) -> list[str]:
  if not base_dir.is_dir():
    return []
  rels = [
      p.relative_to(out_dir).as_posix()
      for p in base_dir.rglob("*.png")
      if p.is_file()
  ]
  rels.sort(key=lambda r: (0 if Path(r).name.startswith("FAIL__") else 1, r))
  return rels


def _merge_crawler_report(
    shot_dir: Path,
    out_dir: Path,
    result: dict[str, Any],
) -> None:
  """Merge structured surface-crawler-report.json diagnostics into result."""
  report_path = shot_dir / "surface-crawler-report.json"
  if not report_path.is_file():
    return
  try:
    data = json.loads(report_path.read_text(encoding="utf-8"))
  except (OSError, json.JSONDecodeError) as exc:
    result["errors"] = _dedup_cap(
        list(result["errors"]) + [f"invalid surface-crawler-report.json: {exc}"]
    )
    return
  if not isinstance(data, dict):
    return

  shot_rel_prefix = shot_dir.relative_to(out_dir).as_posix()
  raw_cells = data.get("cells")
  failing_cells: list[dict[str, Any]] = []
  affected = list(result.get("affected", []))
  seen = {(a["viewport"], a["theme"], a["view"], a["subtab"]) for a in affected}
  if isinstance(raw_cells, list):
    for cell in raw_cells:
      if not isinstance(cell, dict) or cell.get("passed"):
        continue
      shot = cell.get("screenshot")
      shot_rel = (
          f"{shot_rel_prefix}/{shot}"
          if isinstance(shot, str) and shot
          else None
      )
      entry = {
          "view": str(cell.get("view", "")),
          "subtab": str(cell.get("subtab", "default")),
          "viewport": str(cell.get("viewport", "")),
          "theme": str(cell.get("theme", "")),
          "passed": False,
          "geometry": cell.get("geometry"),
          "console_errors": list(cell.get("console_errors") or [])[:10],
          "page_errors": list(cell.get("page_errors") or [])[:10],
          "http_errors": list(cell.get("http_errors") or [])[:10],
          "failures": list(cell.get("failures") or [])[:10],
          "screenshot": shot_rel,
      }
      for prov_key in ("view_id", "plugin", "route", "settle_ms"):
        if prov_key in cell:
          entry[prov_key] = cell[prov_key]
      failing_cells.append(entry)
      key = (entry["viewport"], entry["theme"], entry["view"], entry["subtab"])
      if key not in seen:
        seen.add(key)
        affected.append({
            "viewport": key[0],
            "theme": key[1],
            "view": key[2],
            "subtab": key[3],
        })

  result["cells"] = failing_cells[:MAX_FAILING_CELLS]
  result["affected"] = affected[:MAX_FAILING_CELLS]
  result["crawler_summary"] = {
      "views_walked": data.get("views_walked"),
      "views_total": data.get("views_total"),
      "cells_checked": data.get("cells_checked"),
      "scrollers_checked": data.get("scrollers_checked"),
      "viewports": [
          v.get("name")
          for v in data.get("viewports") or []
          if isinstance(v, dict) and v.get("name")
      ],
      "schemes": list(data.get("schemes") or []),
      "report_path": report_path.relative_to(out_dir).as_posix(),
  }
  extra_console = (
      [str(x) for x in data.get("console_errors") or []]
      + [str(x) for x in data.get("page_errors") or []]
      + [str(x) for x in data.get("http_errors") or []]
  )
  if extra_console:
    result["console_errors"] = _dedup_cap(
        extra_console + list(result["console_errors"])
    )
  extra_failures = [str(x) for x in data.get("failures") or []]
  if extra_failures:
    result["errors"] = _dedup_cap(extra_failures + list(result["errors"]))
    result["geometry"] = _dedup_cap(extra_failures + list(result["geometry"]))

  matrix_src = shot_dir / "web-visual-matrix.json"
  if matrix_src.is_file():
    meta = _promote_matrix_index(
        matrix_src, shot_dir, out_dir, out_dir / "web-visual-matrix.json"
    )
    if meta is not None:
      result["visual_matrix"] = meta


def _rel_under_out(raw: Any, base_dir: Path, out_dir: Path) -> str | None:
  if not isinstance(raw, str) or not raw:
    return None
  cand = (base_dir / raw).resolve()
  try:
    return cand.relative_to(out_dir.resolve()).as_posix()
  except ValueError:
    return raw


def _promote_matrix_index(
    src_path: Path,
    base_dir: Path,
    out_dir: Path,
    dst_path: Path,
) -> dict[str, Any] | None:
  """Copy a visual-matrix JSON index to ``dst_path`` with out_dir-relative paths."""
  try:
    data = json.loads(src_path.read_text(encoding="utf-8"))
  except (OSError, json.JSONDecodeError):
    return None
  if not isinstance(data, dict):
    return None
  sheets_out: list[dict[str, Any]] = []
  sheet_paths: list[str] = []
  for sh in data.get("contact_sheets") or []:
    if isinstance(sh, dict):
      item = dict(sh)
      rel = _rel_under_out(item.get("file"), base_dir, out_dir)
      if rel:
        item["file"] = rel
        sheet_paths.append(rel)
      sheets_out.append(item)
  if sheets_out:
    data["contact_sheets"] = sheets_out
  cells_out: list[dict[str, Any]] = []
  for cell in data.get("cells") or []:
    if isinstance(cell, dict):
      item = dict(cell)
      for key in ("file", "screenshot"):
        if key in item and item[key]:
          item[key] = _rel_under_out(item[key], base_dir, out_dir)
      cells_out.append(item)
  if isinstance(data.get("cells"), list):
    data["cells"] = cells_out
  dst_path.parent.mkdir(parents=True, exist_ok=True)
  dst_path.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
  meta: dict[str, Any] = {
      "index_path": (
          dst_path.resolve().relative_to(out_dir.resolve()).as_posix()
      ),
      "platform": str(data.get("platform", "")),
      "pages_total": int(data.get("pages_total", 0) or 0),
      "views_total": int(data.get("views_total", 0) or 0),
      "cells_total": len(cells_out),
      "contact_sheets": sheet_paths,
  }
  for key in ("seed_epoch_ms", "timezone", "locale"):
    if key in data and data[key] is not None:
      meta[key] = data[key]
  return meta


def compare_matrix_determinism(
    first: dict[str, Any], second: dict[str, Any]
) -> list[str]:
  """Return drift errors between two visual-matrix JSON indexes.

  Compares pinned clock/timezone/locale metadata and per-cell ``view_id``,
  ``plugin``, ``route``, and rendered ``timestamps``. Validates that each cell
  carries a non-negative numeric ``settle_ms`` while allowing timing to vary.

  Args:
    first: Decoded visual-matrix JSON index from the baseline run.
    second: Decoded visual-matrix JSON index from the comparison run.

  Returns:
    Human-readable drift descriptions (empty when both runs match).
  """
  diffs: list[str] = []
  for key in ("seed_epoch_ms", "timezone", "locale"):
    a_val = first.get(key)
    b_val = second.get(key)
    if a_val in (None, "") or b_val in (None, ""):
      diffs.append(f"missing top-level {key}: {a_val!r} vs {b_val!r}")
    elif a_val != b_val:
      diffs.append(f"top-level {key} drift: {a_val!r} != {b_val!r}")

  def _index_cells(
      doc: dict[str, Any], label: str
  ) -> dict[tuple[str, str, str], dict[str, Any]]:
    raw = doc.get("cells")
    if not isinstance(raw, list):
      diffs.append(f"{label}: cells must be a list")
      return {}
    out: dict[tuple[str, str, str], dict[str, Any]] = {}
    for idx, cell in enumerate(raw):
      if not isinstance(cell, dict):
        diffs.append(f"{label}: cells[{idx}] must be an object")
        continue
      view_id = cell.get("view_id")
      if not isinstance(view_id, str) or not view_id:
        diffs.append(f"{label}: cells[{idx}] missing view_id")
        continue
      settle_ms = cell.get("settle_ms")
      if (
          isinstance(settle_ms, bool)
          or not isinstance(settle_ms, (int, float))
          or settle_ms < 0
      ):
        diffs.append(
            f"{label}: cell {view_id} invalid settle_ms: {settle_ms!r}"
        )
      bucket = str(cell.get("viewport") or cell.get("mode") or "")
      theme = str(cell.get("theme") or "")
      ckey = (bucket, theme, view_id)
      if ckey in out:
        diffs.append(f"{label}: duplicate cell key {ckey!r}")
      out[ckey] = cell
    return out

  a_cells = _index_cells(first, "first")
  b_cells = _index_cells(second, "second")
  if set(a_cells) != set(b_cells):
    only_a = sorted(set(a_cells) - set(b_cells))
    only_b = sorted(set(b_cells) - set(a_cells))
    diffs.append(f"cell key mismatch: only_first={only_a} only_second={only_b}")
  for ckey in sorted(set(a_cells) & set(b_cells)):
    ac, bc = a_cells[ckey], b_cells[ckey]
    for field in ("view_id", "plugin", "route", "timestamps"):
      if field not in ac or field not in bc:
        diffs.append(f"cell {ckey!r} missing {field}")
      elif ac[field] != bc[field]:
        diffs.append(
            f"cell {ckey!r} {field} drift: {ac[field]!r} != {bc[field]!r}"
        )
  return diffs


def _recover_ios_matrix_from_attachments(
    attachments_dir: Path, matrix_dir: Path
) -> None:
  """Recover deterministically named XCTAttachments via xcresulttool manifest."""
  mf_path = attachments_dir / "manifest.json"
  if not mf_path.is_file():
    return
  try:
    entries = json.loads(mf_path.read_text(encoding="utf-8"))
  except (OSError, json.JSONDecodeError):
    return
  if not isinstance(entries, list):
    return
  # xcresulttool appends `_<idx>_<UUID>.<ext>` to suggestedHumanReadableName.
  suffix_re = re.compile(
      r"_\d+_[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-"
      r"[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}(\.[A-Za-z0-9]+)$"
  )
  att_root = attachments_dir.resolve()
  matrix_dir.mkdir(parents=True, exist_ok=True)
  for test_entry in entries:
    if not isinstance(test_entry, dict):
      continue
    for att in test_entry.get("attachments") or []:
      if not isinstance(att, dict):
        continue
      exported = att.get("exportedFileName")
      human = att.get("suggestedHumanReadableName") or exported
      if not isinstance(exported, str) or not isinstance(human, str):
        continue
      src = (attachments_dir / exported).resolve()
      if not src.is_file() or not src.is_relative_to(att_root):
        continue
      clean = Path(suffix_re.sub(r"\1", human)).name
      # Handle attachment names that already included `.png` / `.json` before
      # xcresulttool appended a duplicate extension.
      for ext in (".png", ".json"):
        if clean.endswith(ext + ext):
          clean = clean[: -len(ext)]
      if not (
          clean == "ios-visual-matrix.json"
          or clean.startswith("contact-sheet-")
          or clean.startswith("ios__")
      ):
        continue
      dst = matrix_dir / clean
      if not dst.exists():
        shutil.copy2(src, dst)


def _terminate_process_group(proc: subprocess.Popen[bytes]) -> None:
  """Terminate a timed-out suite's process group with SIGTERM then SIGKILL."""
  try:
    os.killpg(proc.pid, signal.SIGTERM)
  except ProcessLookupError:
    return
  try:
    proc.wait(timeout=2)
  except subprocess.TimeoutExpired:
    pass
  try:
    os.killpg(proc.pid, signal.SIGKILL)
  except ProcessLookupError:
    return
  try:
    proc.wait(timeout=5)
  except subprocess.TimeoutExpired:
    pass


def run_suite(suite: SuiteSpec, cfg: RunConfig) -> dict[str, Any]:
  """Execute one CDP suite in its own process group and collect diagnostics."""
  shot_dir = cfg.out_dir / "screenshots" / suite.slug
  shot_dir.mkdir(parents=True, exist_ok=True)
  log_dir = cfg.out_dir / "logs"
  log_dir.mkdir(parents=True, exist_ok=True)
  log_path = log_dir / f"{suite.slug}.log"

  env = os.environ.copy()
  env.update({
      "IMP_REQUIRE_CDP": "1",
      "IMP_CHROME_BIN": cfg.chrome_bin,
      "CHROME_BIN": cfg.chrome_bin,
      "IMP_UI_ASSETS_ROOT": str(cfg.root),
      "NODE_BIN": cfg.node_bin,
      "PYTHONDONTWRITEBYTECODE": "1",
  })
  if cfg.tsc_bin:
    env["TSC_BIN"] = cfg.tsc_bin
  if cfg.imp_bin:
    env["IMP_BIN"] = cfg.imp_bin
  if cfg.mobile_www_dir:
    env["IMP_MOBILE_WWW_DIR"] = cfg.mobile_www_dir
  if suite.rel_path == SURFACE_CRAWLER_REL:
    env["IMP_CRAWLER_VIEWPORTS"] = cfg.crawler_viewports
    env["IMP_VISUAL_OUT_DIR"] = str(shot_dir)
  elif suite.rel_path == ZONE_A_REL:
    env["IMP_MOBILE_EXTRA_VIEWPORTS"] = cfg.mobile_extra_viewports
  for var in suite.shot_env_vars:
    env[var] = str(shot_dir)

  cmd = [
      cfg.node_bin,
      "--experimental-strip-types",
      "--no-warnings",
  ]
  if "--test-reporter" not in env.get("NODE_OPTIONS", ""):
    cmd.append("--test-reporter=spec")
  cmd.append(str(suite.abs_path))
  t0 = time.monotonic()
  timed_out = False
  exit_code = 1
  with log_path.open("wb") as log_fh:
    proc = subprocess.Popen(
        cmd,
        cwd=cfg.root,
        env=env,
        stdout=log_fh,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
      exit_code = proc.wait(timeout=cfg.timeout_secs)
    except subprocess.TimeoutExpired:
      timed_out = True
      exit_code = 124
      _terminate_process_group(proc)
      log_fh.write(
          f"\n[visual-checks] TIMEOUT after {cfg.timeout_secs}s\n".encode(
              "utf-8"
          )
      )
  duration_ms = int(round((time.monotonic() - t0) * 1000))

  raw_output = log_path.read_text(encoding="utf-8", errors="replace")
  parsed = parse_node_test_output(raw_output)
  counts = parsed["counts"]
  errors = list(parsed["errors"])
  failures = list(parsed["failures"])

  passed = exit_code == 0 and not timed_out
  if passed and "pass" in counts and counts["pass"] == 0:
    passed = False
    errors.insert(
        0,
        f"suite exited 0 with 0 passing tests (tests={counts.get('tests', 0)},"
        f" skipped={counts.get('skipped', 0)}; silent skip under"
        " IMP_REQUIRE_CDP=1)",
    )
  if timed_out:
    errors.insert(0, f"suite timed out after {cfg.timeout_secs}s")
  if not passed and not errors:
    errors = parsed["tail"][-5:] or [f"suite exited with code {exit_code}"]
  if not passed and not failures:
    failures = [errors[0]]

  screenshots = _collect_pngs(shot_dir, cfg.out_dir)
  result: dict[str, Any] = {
      "name": suite.name,
      "path": suite.rel_path,
      "tier": suite.tier,
      "status": "passed" if passed else "failed",
      "passed": passed,
      "exit_code": exit_code,
      "timed_out": timed_out,
      "duration_ms": duration_ms,
      "counts": counts,
      "errors": [] if passed else _dedup_cap(errors),
      "failures": [] if passed else _dedup_cap(failures),
      "console_errors": [] if passed else parsed["console_errors"],
      "geometry": [] if passed else parsed["geometry"],
      "affected": [] if passed else parsed["affected"],
      "cells": [],
      "screenshots": screenshots,
      "log": log_path.relative_to(cfg.out_dir).as_posix(),
      "repro_command": build_repro_command(suite, cfg),
  }
  _merge_crawler_report(shot_dir, cfg.out_dir, result)
  if passed:
    result["errors"] = []
    result["failures"] = []
    result["console_errors"] = []
    result["geometry"] = []
    result["affected"] = []
    result["cells"] = []

  if shot_dir.is_dir() and not any(shot_dir.iterdir()):
    shot_dir.rmdir()
  return result


def prune_screenshots_to_budget(
    out_dir: Path,
    suites: list[dict[str, Any]],
    max_bytes: int,
) -> tuple[int, int, int]:
  """Prune lowest-priority PNGs so total screenshot bytes stay <= max_bytes."""
  entries: list[tuple[int, int, str, dict[str, Any]]] = []
  total_bytes = 0
  for suite in suites:
    is_failed = not suite.get("passed", False)
    is_core = suite.get("path") in CORE_BASELINE_SUITES
    for rel in list(suite.get("screenshots") or []):
      p = out_dir / rel
      if not p.is_file():
        continue
      size = p.stat().st_size
      total_bytes += size
      if p.name.startswith("FAIL__"):
        prio = 0
      elif is_failed:
        prio = 1
      elif is_core and p.name.startswith("contact-sheet-"):
        prio = 2
      elif is_core:
        prio = 3
      else:
        prio = 4
      entries.append((prio, size, rel, suite))

  pruned = 0
  if max_bytes > 0 and total_bytes > max_bytes:
    # Drop lowest-priority (highest prio number), largest files first.
    entries.sort(key=lambda e: (-e[0], -e[1], e[2]))
    removed: set[str] = set()
    for prio, size, rel, _ in entries:
      if total_bytes <= max_bytes:
        break
      if prio == 0:
        # Never discard explicit FAIL__ screenshots.
        continue
      try:
        (out_dir / rel).unlink()
      except OSError:
        continue
      removed.add(rel)
      total_bytes -= size
      pruned += 1
    if removed:
      for suite in suites:
        suite["screenshots"] = [
            r for r in suite.get("screenshots", []) if r not in removed
        ]

  kept = sum(len(s.get("screenshots") or []) for s in suites)
  return kept, total_bytes, pruned


def render_markdown_summary(report: dict[str, Any]) -> str:
  """Render a concise Markdown report suitable for ``$GITHUB_STEP_SUMMARY``."""
  s = report["summary"]
  badge = "PASS" if report["passed"] else "FAIL"
  dur_s = report["duration_ms"] / 1000.0
  mb = s["screenshot_bytes"] / (1024 * 1024)
  lines = [
      f"## Visual Checks — `{report['job']}` ({badge})",
      "",
      (
          f"- **Suites:** {s['passed']}/{s['total']} passed, "
          f"{s['failed']} failed, {s['skipped']} skipped, "
          f"{s['timed_out']} timed out ({dur_s:.1f}s)"
      ),
      (
          f"- **Screenshots:** {s['screenshots']} PNG(s) ({mb:.2f} MiB"
          + (
              f", {s['pruned_screenshots']} pruned for artifact budget"
              if s.get("pruned_screenshots")
              else ""
          )
          + ")"
      ),
  ]
  if report.get("commit_sha"):
    lines.append(f"- **Commit:** `{report['commit_sha']}`")
  sim = report.get("simulator")
  if isinstance(sim, dict) and sim.get("name"):
    lines.append(
        f"- **Simulator:** {sim['name']} (iOS {sim.get('version', '?')}, "
        f"`{sim.get('udid', '?')}`)"
    )
  if report.get("preflight_error"):
    lines.extend(["", f"> **Preflight error:** {report['preflight_error']}"])

  for suite in report["suites"]:
    cs = suite.get("crawler_summary")
    if isinstance(cs, dict):
      vps = ", ".join(cs.get("viewports") or [])
      schemes = ", ".join(cs.get("schemes") or [])
      lines.append(
          "- **Surface crawler:**"
          f" {cs.get('views_walked')}/{cs.get('views_total')} views,"
          f" {cs.get('cells_checked')} cells ({vps} × {schemes},"
          f" {cs.get('scrollers_checked')} scrollers probed)"
      )
    vm = suite.get("visual_matrix")
    if isinstance(vm, dict):
      sheets = vm.get("contact_sheets") or []
      prov_parts = []
      if vm.get("seed_epoch_ms") is not None:
        prov_parts.append(f"epoch={vm['seed_epoch_ms']}")
      if vm.get("timezone"):
        prov_parts.append(f"tz={vm['timezone']}")
      if vm.get("locale"):
        prov_parts.append(f"locale={vm['locale']}")
      prov_suffix = f" ({', '.join(prov_parts)})" if prov_parts else ""
      lines.append(
          f"- **Visual matrix:** `{vm.get('index_path')}` — "
          f"{vm.get('pages_total')} pages, {vm.get('views_total')} views, "
          f"{vm.get('cells_total')} screenshots, "
          f"{len(sheets)} contact sheet(s){prov_suffix}"
      )

  failed = [x for x in report["suites"] if x["status"] == "failed"]
  if failed:
    lines.extend([
        "",
        "### Failing Suites",
        "",
        "| Suite | Duration | First Error | Screenshots |",
        "| --- | ---: | --- | ---: |",
    ])
    for suite in failed:
      first = (suite.get("errors") or suite.get("failures") or ["failed"])[0]
      first_cell = _clip(first, 140).replace("|", "\\|").replace("\n", " ")
      lines.append(
          f"| `{suite['path']}` | {suite['duration_ms'] / 1000.0:.1f}s | "
          f"{first_cell} | {len(suite.get('screenshots') or [])} |"
      )
    lines.extend(["", "### Failure Details & Repro Commands", ""])
    for suite in failed:
      lines.append(f"#### `{suite['path']}`")
      if suite.get("affected"):
        tags = ", ".join(
            f"`{a['viewport']}/{a['theme']}/{a['view']}#{a['subtab']}`"
            for a in suite["affected"][:12]
        )
        lines.append(f"- **Affected cells:** {tags}")
      for err in (suite.get("errors") or [])[:8]:
        lines.append(f"- {err}")
      fail_shots = [
          r
          for r in suite.get("screenshots") or []
          if Path(r).name.startswith("FAIL__")
      ] or (suite.get("screenshots") or [])[:4]
      if fail_shots:
        lines.append(
            "- **Screenshots:** " + ", ".join(f"`{r}`" for r in fail_shots[:6])
        )
      lines.append(f"- **Repro:** `{suite['repro_command']}`")
      lines.append("")

  skipped = [x for x in report["suites"] if x["status"] == "skipped"]
  if skipped:
    lines.extend(["", "### Skipped Suites", ""])
    for suite in skipped:
      reason = suite.get("skip_reason") or "skipped"
      lines.append(f"- `{suite['name']}`: {reason}")

  return "\n".join(lines).rstrip() + "\n"


def _write_report(
    out_dir: Path,
    report: dict[str, Any],
    summary_file: str,
) -> None:
  """Write visual-report.json, summary.md, and optional step summary."""
  out_dir.mkdir(parents=True, exist_ok=True)
  report_path = out_dir / "visual-report.json"
  report_path.write_text(
      json.dumps(report, indent=2, sort_keys=False) + "\n", encoding="utf-8"
  )
  md = render_markdown_summary(report)
  (out_dir / "summary.md").write_text(md, encoding="utf-8")
  if summary_file.strip():
    sp = Path(summary_file.strip())
    sp.parent.mkdir(parents=True, exist_ok=True)
    with sp.open("a", encoding="utf-8") as fh:
      fh.write(md + "\n")


def _build_report(
    *,
    job: str,
    platform: str,
    tier: str,
    commit_sha: str,
    duration_ms: int,
    suites: list[dict[str, Any]],
    screenshot_count: int,
    screenshot_bytes: int,
    pruned_screenshots: int = 0,
    config: dict[str, Any] | None = None,
    simulator: dict[str, str] | None = None,
    preflight_error: str = "",
) -> dict[str, Any]:
  """Assemble the canonical visual-report.json payload."""
  passed_n = sum(1 for s in suites if s["status"] == "passed")
  failed_n = sum(1 for s in suites if s["status"] == "failed")
  skipped_n = sum(1 for s in suites if s["status"] == "skipped")
  timed_out_n = sum(1 for s in suites if s.get("timed_out"))
  ok = not preflight_error and failed_n == 0 and (len(suites) > 0)
  report: dict[str, Any] = {
      "schema_version": SCHEMA_VERSION,
      "workflow": WORKFLOW_NAME,
      "job": job,
      "platform": platform,
      "tier": tier,
      "generated_at": _utc_now_iso(),
      "commit_sha": commit_sha,
      "status": "passed" if ok else "failed",
      "passed": ok,
      "ok": ok,
      "duration_ms": duration_ms,
      "summary": {
          "total": len(suites),
          "passed": passed_n,
          "failed": failed_n,
          "skipped": skipped_n,
          "timed_out": timed_out_n,
          "screenshots": screenshot_count,
          "screenshot_bytes": screenshot_bytes,
          "pruned_screenshots": pruned_screenshots,
      },
      "suites": suites,
  }
  if config is not None:
    report["config"] = config
  if simulator is not None:
    report["simulator"] = simulator
  if preflight_error:
    report["preflight_error"] = preflight_error
  return report


def _prepare_out_dir(out_dir: Path, root: Path) -> None:
  if out_dir.resolve() == root.resolve():
    raise ValueError(f"--out-dir must not equal repository root: {out_dir}")
  out_dir.mkdir(parents=True, exist_ok=True)
  for sub in ("screenshots", "logs"):
    target = out_dir / sub
    if target.exists():
      shutil.rmtree(target)
  for fn in ("visual-report.json", "summary.md", "web-visual-matrix.json"):
    target = out_dir / fn
    if target.exists():
      target.unlink()


def _default_job_name(tier: str) -> str:
  if tier == "server":
    return "web-server-visual"
  if tier == "all":
    return "web-all-visual"
  return "web-pwa-visual"


def cmd_run(args: argparse.Namespace) -> int:
  """Execute the ``run`` subcommand for headless Chrome CDP suites."""
  root = Path(args.root).resolve()
  if args.jobs < 1:
    print("error: --jobs must be >= 1", file=sys.stderr)
    return 2
  if args.timeout_secs < 1:
    print("error: --timeout-secs must be >= 1", file=sys.stderr)
    return 2

  if args.suite:
    suites: list[SuiteSpec] = []
    for raw in args.suite:
      p = Path(raw)
      if not p.is_absolute():
        p = root / p
      if not p.is_file():
        print(f"error: suite file not found: {raw}", file=sys.stderr)
        return 2
      suites.append(inspect_suite(p, root))
  else:
    suites = discover_suites(root, tier=args.tier)

  if args.list:
    for s in suites:
      print(f"{s.tier}\t{s.rel_path}")
    return 0

  out_raw = (
      args.out_dir.strip()
      or os.environ.get("IMP_VISUAL_OUT_DIR", "").strip()
      or str(Path(tempfile.gettempdir()) / "imp-visual-checks")
  )
  out_dir = Path(out_raw).resolve()
  try:
    _prepare_out_dir(out_dir, root)
  except ValueError as exc:
    print(f"error: {exc}", file=sys.stderr)
    return 2

  job_name = args.job_name.strip() or _default_job_name(args.tier)
  commit_sha = _resolve_commit_sha(root)
  node_bin, chrome_bin, tsc_bin = resolve_toolchain(
      root, args.node_bin, args.chrome_bin, args.tsc_bin
  )
  imp_bin = args.imp_bin.strip() or os.environ.get("IMP_BIN", "").strip()
  if not imp_bin:
    for cand in (
        root / "target" / "debug" / "imp",
        root / "target" / "release" / "imp",
    ):
      if cand.is_file() and os.access(cand, os.X_OK):
        imp_bin = str(cand)
        break
  mobile_www = (
      args.mobile_www_dir.strip()
      or os.environ.get("IMP_MOBILE_WWW_DIR", "").strip()
      or str(root / "clients" / "mobile" / "www")
  )

  config_meta = {
      "crawler_viewports": args.crawler_viewports,
      "mobile_extra_viewports": args.mobile_extra_viewports,
      "jobs": args.jobs,
      "timeout_secs": args.timeout_secs,
      "max_artifact_bytes": args.max_artifact_bytes,
  }

  def fail_preflight(msg: str) -> int:
    print(f"[visual-checks] error: {msg}", file=sys.stderr)
    report = _build_report(
        job=job_name,
        platform="web-pwa",
        tier=args.tier,
        commit_sha=commit_sha,
        duration_ms=0,
        suites=[],
        screenshot_count=0,
        screenshot_bytes=0,
        config=config_meta,
        preflight_error=msg,
    )
    _write_report(out_dir, report, args.summary_file)
    return 2

  if not suites:
    return fail_preflight(f"no CDP/visual suites matched (tier={args.tier})")
  if not node_bin:
    return fail_preflight(
        "Node.js executable unavailable (set NODE_BIN or --node-bin)"
    )
  if not chrome_bin:
    return fail_preflight(
        "headless Chrome/Chromium unavailable (set IMP_CHROME_BIN or"
        " --chrome-bin)"
    )
  if any(s.tier == "server" for s in suites):
    if not imp_bin or not (
        Path(imp_bin).is_file() and os.access(imp_bin, os.X_OK)
    ):
      return fail_preflight(
          "server-backed CDP suites require an executable imp binary "
          "(set IMP_BIN or --imp-bin, or build target/debug/imp)"
      )

  cfg = RunConfig(
      root=root,
      out_dir=out_dir,
      node_bin=node_bin,
      chrome_bin=chrome_bin,
      tsc_bin=tsc_bin,
      imp_bin=imp_bin,
      mobile_www_dir=mobile_www,
      crawler_viewports=args.crawler_viewports,
      mobile_extra_viewports=args.mobile_extra_viewports,
      timeout_secs=args.timeout_secs,
      jobs=args.jobs,
      max_artifact_bytes=args.max_artifact_bytes,
      job_name=job_name,
      tier=args.tier,
  )

  print(
      f"[visual-checks] Running {len(suites)} suite(s) "
      f"(job={job_name}, tier={args.tier}, jobs={args.jobs}, "
      f"timeout={args.timeout_secs}s, out={out_dir})",
      flush=True,
  )
  t_start = time.monotonic()
  results: list[dict[str, Any]] = []
  def _record(res: dict[str, Any]) -> None:
    results.append(res)
    tag = (
        "PASS"
        if res["passed"]
        else ("TIMEOUT" if res["timed_out"] else f"FAIL({res['exit_code']})")
    )
    print(
        f"  {tag:9s} {res['duration_ms'] / 1000.0:6.2f}s  "
        f"{res['path']}  ({len(res['screenshots'])} png)",
        flush=True,
    )

  parallel_suites = [s for s in suites if s.rel_path not in SERIAL_SUITES]
  serial_suites = [s for s in suites if s.rel_path in SERIAL_SUITES]
  if parallel_suites:
    with futures.ThreadPoolExecutor(
        max_workers=min(args.jobs, len(parallel_suites))
    ) as ex:
      fut_map = {ex.submit(run_suite, s, cfg): s for s in parallel_suites}
      for fut in futures.as_completed(fut_map):
        _record(fut.result())
  for s in serial_suites:
    _record(run_suite(s, cfg))

  results.sort(key=lambda r: (0 if not r["passed"] else 1, r["path"]))
  kept, shot_bytes, pruned = prune_screenshots_to_budget(
      out_dir, results, args.max_artifact_bytes
  )
  duration_ms = int(round((time.monotonic() - t_start) * 1000))
  report = _build_report(
      job=job_name,
      platform="web-pwa",
      tier=args.tier,
      commit_sha=commit_sha,
      duration_ms=duration_ms,
      suites=results,
      screenshot_count=kept,
      screenshot_bytes=shot_bytes,
      pruned_screenshots=pruned,
      config=config_meta,
  )
  _write_report(out_dir, report, args.summary_file)

  s = report["summary"]
  print(
      f"\n[visual-checks] {report['status'].upper()}: "
      f"{s['passed']}/{s['total']} passed, {s['failed']} failed, "
      f"{s['timed_out']} timed out in {duration_ms / 1000.0:.1f}s "
      f"({kept} PNGs, {shot_bytes / (1024 * 1024):.2f} MiB, {pruned} pruned)",
      flush=True,
  )
  print(f"[visual-checks] Report: {out_dir / 'visual-report.json'}", flush=True)
  for res in results:
    if res["passed"]:
      continue
    first = (res["errors"] or res["failures"] or ["failed"])[0]
    print(f"  FAIL {res['path']}: {_clip(first, 200)}", flush=True)
    print(f"    repro: {res['repro_command']}", flush=True)
  return 0 if report["passed"] else 1


def cmd_ios_report(args: argparse.Namespace) -> int:
  """Execute the ``ios-report`` subcommand for iOS Simulator runs."""
  root = Path(args.root).resolve()
  out_dir = Path(args.out_dir).resolve()
  out_dir.mkdir(parents=True, exist_ok=True)
  target_present = args.target_present == "true"
  exit_code = int(args.exit_code)
  duration_ms = max(0, int(args.duration_ms))

  counts: dict[str, int] = {}
  failures: list[str] = []
  errors: list[str] = []
  geometry: list[str] = []
  xc_summary_rel = ""

  if args.xcresult_summary.strip():
    xp = Path(args.xcresult_summary.strip())
    if xp.is_file() and xp.stat().st_size > 0:
      try:
        xc_summary_rel = xp.resolve().relative_to(out_dir).as_posix()
      except ValueError:
        xc_summary_rel = xp.name
      try:
        xc = json.loads(xp.read_text(encoding="utf-8"))
      except (OSError, json.JSONDecodeError) as exc:
        errors.append(f"invalid xcresult summary JSON: {exc}")
      else:
        if isinstance(xc, dict):
          for src_k, dst_k in (
              ("totalTestCount", "tests"),
              ("passedTests", "pass"),
              ("failedTests", "fail"),
              ("skippedTests", "skipped"),
          ):
            if isinstance(xc.get(src_k), int):
              counts[dst_k] = xc[src_k]
          for tf in xc.get("testFailures") or []:
            if not isinstance(tf, dict):
              continue
            tname = str(
                tf.get("testIdentifierString")
                or tf.get("testName")
                or "ImpromptuTests"
            )
            ftext = str(tf.get("failureText") or "test failed")
            failures.append(tname)
            errors.append(f"{tname}: {ftext}")
            if _GEOMETRY_LINE_RE.search(ftext):
              geometry.append(f"{tname}: {ftext}")

  log_rel = ""
  if args.log_file.strip():
    lp = Path(args.log_file.strip())
    if lp.is_file():
      try:
        log_rel = lp.resolve().relative_to(out_dir).as_posix()
      except ValueError:
        log_rel = lp.name
      log_text = strip_ansi(lp.read_text(encoding="utf-8", errors="replace"))
      for line in log_text.splitlines():
        if _IOS_ERROR_RE.search(line):
          errors.append(line.strip())
          if _GEOMETRY_LINE_RE.search(line):
            geometry.append(line.strip())

  matrix_dir = (
      Path(args.matrix_dir.strip()).resolve()
      if args.matrix_dir.strip()
      else (out_dir / "screenshots" / "matrix")
  )
  matrix_src = matrix_dir / "ios-visual-matrix.json"
  if not matrix_src.is_file():
    _recover_ios_matrix_from_attachments(
        out_dir / "screenshots" / "attachments", matrix_dir
    )
  ios_matrix_meta: dict[str, Any] | None = None
  if matrix_src.is_file():
    ios_matrix_meta = _promote_matrix_index(
        matrix_src, matrix_dir, out_dir, out_dir / "ios-visual-matrix.json"
    )
    if ios_matrix_meta is None:
      errors.append(f"invalid ios-visual-matrix.json at {matrix_src}")

  screenshots = _collect_pngs(out_dir / "screenshots", out_dir)
  shot_bytes = sum(
      (out_dir / r).stat().st_size
      for r in screenshots
      if (out_dir / r).is_file()
  )
  dest = shlex.quote(
      f"platform=iOS Simulator,name={args.simulator_name or 'iPhone 16 Pro'}"
  )
  repro = (
      "xcodebuild test -project clients/mobile/ios/Impromptu.xcodeproj "
      "-scheme Impromptu -configuration Debug -sdk iphonesimulator "
      f"-destination {dest} "
      "-only-testing:ImpromptuTests ARCHS=arm64 "
      "IMP_SKIP_WEB_SYNC=1 IMP_SKIP_BUNDLE_SYNC=1 "
      "CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO"
  )

  skip_reason = ""
  if not target_present:
    if exit_code == 0:
      status = "skipped"
      passed = True
      skip_reason = (
          "ImpromptuTests target not yet present in Impromptu.xcodeproj;"
          " verified unsigned Simulator app build and captured Zone A"
          " screenshots."
      )
    else:
      status = "failed"
      passed = False
      if not errors:
        errors.append(
            f"unsigned iOS Simulator build exited with code {exit_code}"
        )
  else:
    passed = exit_code == 0
    if (
        passed
        and counts.get("tests") is not None
        and counts.get("pass", 0) == 0
    ):
      passed = False
      errors.insert(
          0,
          "ImpromptuTests exited 0 with 0 passing tests"
          f" (tests={counts.get('tests', 0)},"
          f" skipped={counts.get('skipped', 0)})",
      )
    if passed and counts.get("fail", 0) > 0:
      passed = False
      errors.insert(
          0, f"ImpromptuTests reported {counts['fail']} failed test(s)"
      )
    if passed and args.require_matrix:
      if ios_matrix_meta is None:
        passed = False
        errors.insert(
            0,
            "missing ios-visual-matrix.json (expected in"
            f" {matrix_dir} or xcresult attachments)",
        )
      elif not ios_matrix_meta.get("contact_sheets") or (
          ios_matrix_meta.get("cells_total", 0) <= 0
      ):
        passed = False
        errors.insert(
            0,
            "ios-visual-matrix.json missing screenshots or contact sheets",
        )
    status = "passed" if passed else "failed"
    if not passed and not errors:
      errors.append(f"xcodebuild test exited with code {exit_code}")

  if not passed and not failures:
    failures = [errors[0]]

  suite_entry: dict[str, Any] = {
      "name": "ImpromptuTests",
      "path": "clients/mobile/ios/Tests/ImpromptuTests",
      "tier": "ios-simulator",
      "status": status,
      "passed": passed,
      "exit_code": exit_code,
      "timed_out": False,
      "duration_ms": duration_ms,
      "counts": counts,
      "errors": [] if passed else _dedup_cap(errors),
      "failures": [] if passed else _dedup_cap(failures),
      "console_errors": [],
      "geometry": [] if passed else _dedup_cap(geometry),
      "affected": [],
      "cells": [],
      "screenshots": screenshots,
      "log": log_rel,
      "repro_command": repro,
  }
  if skip_reason:
    suite_entry["skip_reason"] = skip_reason
  if xc_summary_rel:
    suite_entry["xcresult_summary"] = xc_summary_rel
  if ios_matrix_meta is not None:
    suite_entry["visual_matrix"] = ios_matrix_meta

  report = _build_report(
      job=args.job_name,
      platform="ios-simulator",
      tier="ios-simulator",
      commit_sha=_resolve_commit_sha(root),
      duration_ms=duration_ms,
      suites=[suite_entry],
      screenshot_count=len(screenshots),
      screenshot_bytes=shot_bytes,
      simulator={
          "name": args.simulator_name,
          "version": args.simulator_version,
          "udid": args.simulator_udid,
      },
  )
  _write_report(out_dir, report, args.summary_file)
  print(
      f"[visual-checks] iOS Simulator {status.upper()} "
      f"({len(screenshots)} PNGs, report={out_dir / 'visual-report.json'})",
      flush=True,
  )
  if not passed:
    for err in suite_entry["errors"][:10]:
      print(f"  FAIL ImpromptuTests: {_clip(err, 200)}", flush=True)
    print(f"    repro: {repro}", flush=True)
  return 0 if report["passed"] else 1


def _camel(key: str) -> str:
  parts = key.split("_")
  return parts[0] + "".join(p[:1].upper() + p[1:] for p in parts[1:])


def _camel_deep(val: Any, pbase: str) -> Any:
  """Convert plugin.toml page keys to camelCase and rewrite asset URL fields."""
  if isinstance(val, list):
    return [_camel_deep(x, pbase) for x in val]
  if isinstance(val, dict):
    out: dict[str, Any] = {}
    for k, v in val.items():
      if k == "spec_ref" and isinstance(v, str):
        out["specUrl"] = f"{pbase}/{v}"
      elif k == "frame_entry" and isinstance(v, str):
        out["frameUrl"] = f"{pbase}/{v}"
      elif k == "detail_frame_entry" and isinstance(v, str):
        out["detailFrameUrl"] = f"{pbase}/{v}"
      elif k == "param_defaults" and isinstance(v, dict):
        out["paramDefaults"] = v
      else:
        out[_camel(k)] = _camel_deep(v, pbase)
    return out
  return val


def discover_ui_plugins(
    root: Path,
    sha: str,
    plugin_url_template: str = "/plugin-assets/{name}/{sha}",
    *,
    include_pkg_dir: bool = True,
) -> list[dict[str, Any]]:
  """Discover every OSS plugin.toml / ui/plugin.toml declaring UI assets."""
  root_res = root.resolve()
  cands: list[tuple[Path, Path]] = []
  for top in ("agent", "packages", "state"):
    tdir = root_res / top
    if not tdir.is_dir():
      continue
    dirs: list[Path] = []
    if (tdir / "plugin.toml").is_file() or (
        tdir / "ui" / "plugin.toml"
    ).is_file():
      dirs.append(tdir)
    for ch in sorted(tdir.iterdir()):
      if ch.is_dir() and ch.name not in (
          "target",
          "dist",
          "tests",
          "node_modules",
      ):
        dirs.append(ch)
    for d in dirs:
      seen_mfs: set[Path] = set()
      for mf in (d / "plugin.toml", d / "ui" / "plugin.toml"):
        if mf.is_file():
          seen_mfs.add(mf.resolve())
          cands.append((d, mf))
      pkgt = d / "package.toml"
      if pkgt.is_file():
        try:
          pdata = tomllib.loads(pkgt.read_text(encoding="utf-8"))
        except (OSError, tomllib.TOMLDecodeError):
          continue
        slots = pdata.get("slots")
        if isinstance(slots, dict) and isinstance(slots.get("ui"), dict):
          mrel = slots["ui"].get("manifest")
          if isinstance(mrel, str) and mrel:
            mp = (d / mrel).resolve()
            if (
                mp.is_file()
                and mp.is_relative_to(root_res)
                and mp not in seen_mfs
            ):
              cands.append((d, mp))

  seen: dict[str, dict[str, Any]] = {}
  for pkg_dir, mf in cands:
    data = tomllib.loads(mf.read_text(encoding="utf-8"))
    ui = data.get("ui")
    if not isinstance(ui, dict):
      continue
    name = str(data.get("name") or pkg_dir.name)
    if not (ui.get("entry") or ui.get("pages") or ui.get("blocks")):
      continue
    pbase = plugin_url_template.format(name=name, sha=sha)
    entry_rel = ui.get("entry")
    styles = [
        f"{pbase}/{s}"
        for s in (ui.get("styles") or [])
        if isinstance(s, str)
    ]
    pages: list[dict[str, Any]] = []
    for pg in ui.get("pages") or []:
      if not isinstance(pg, dict) or not pg.get("id"):
        continue
      out_pg = {"plugin": name, **_camel_deep(pg, pbase)}
      out_pg.setdefault("mode", "module")
      out_pg.setdefault("layout", "pane")
      out_pg.setdefault("nav", "none")
      pages.append(out_pg)
    blocks: list[dict[str, Any]] = []
    for blk in ui.get("blocks") or []:
      if not isinstance(blk, dict) or not blk.get("kind"):
        continue
      reps: list[dict[str, Any]] = []
      for r in blk.get("representations") or []:
        if isinstance(r, dict):
          ro = {_camel(k): v for k, v in r.items()}
          if isinstance(r.get("entry"), str):
            ro["entryUrl"] = f"{pbase}/{r['entry']}"
          if isinstance(r.get("spec_ref"), str):
            ro["specUrl"] = f"{pbase}/{r['spec_ref']}"
          reps.append(ro)
      bo: dict[str, Any] = {
          "kind": blk["kind"],
          "title": blk.get("title", blk["kind"]),
          "description": blk.get("description", ""),
          "representations": reps,
      }
      if isinstance(blk.get("capabilities"), dict):
        bo["capabilities"] = blk["capabilities"]
      blocks.append(bo)
    me: dict[str, Any] = {
        "name": name,
        "sha16": sha,
        "trust": "first-party",
        "ring": "ring1a",
        "styleUrls": styles,
        "omnibox": {"enabled": True},
        "blocks": blocks,
    }
    if isinstance(entry_rel, str) and (pkg_dir / entry_rel).is_file():
      me["entryUrl"] = f"{pbase}/{entry_rel}"
    if (pkg_dir / "ui" / "dist" / "boot.js").is_file():
      me["bootUrl"] = f"{pbase}/ui/dist/boot.js"
    if pages:
      me["pages"] = pages
    caps = (ui.get("capabilities") or {}).get("capabilities")
    if isinstance(caps, list) and caps:
      me["capabilities"] = caps
    prev = seen.get(name)
    if prev is None or (pages and not prev["pages"]):
      rec: dict[str, Any] = {
          "name": name,
          "manifestEntry": me,
          "pages": pages,
      }
      if include_pkg_dir:
        rec["pkgDir"] = str(pkg_dir)
      seen[name] = rec
  return [seen[k] for k in sorted(seen)]


def cmd_emit_plugins(args: argparse.Namespace) -> int:
  """Emit normalized OSS UI plugin manifest JSON for Web CDP & iOS tests."""
  root = Path(args.root).resolve()
  sha = args.sha.strip()
  if not sha:
    mf_path = root / "clients" / "web" / "dist" / "asset_manifest.json"
    if mf_path.is_file():
      mf = json.loads(mf_path.read_text(encoding="utf-8"))
      cand = str(mf.get("asset_manifest_hash", ""))
      if re.fullmatch(r"[0-9a-f]{16}", cand):
        sha = cand
    if not sha:
      sha = "0123456789abcdef"
  plugins = discover_ui_plugins(
      root,
      sha,
      args.plugin_url_template,
      include_pkg_dir=not args.omit_pkg_dir,
  )
  text = json.dumps(plugins, indent=2 if args.out else None) + "\n"
  if args.out.strip():
    out_path = Path(args.out.strip())
    out_path.parent.mkdir(parents=True, exist_ok=True)
    out_path.write_text(text, encoding="utf-8")
  else:
    sys.stdout.write(text)
  return 0


def build_parser() -> argparse.ArgumentParser:
  """Construct the CLI argument parser for ``visual_checks.sh``."""
  default_root = str(Path(os.path.abspath(__file__)).resolve().parents[2])
  parser = argparse.ArgumentParser(
      prog="visual_checks.sh",
      description="Unified Web/PWA and iOS Simulator visual check runner.",
  )
  sub = parser.add_subparsers(dest="command", required=True)

  p_run = sub.add_parser("run", help="Run headless Chrome CDP visual suites.")
  p_run.add_argument("--root", default=default_root)
  p_run.add_argument(
      "--tier", choices=("frontend", "server", "all"), default="frontend"
  )
  p_run.add_argument(
      "--suite",
      action="append",
      default=[],
      help="Run a specific suite path (repeatable; overrides --tier).",
  )
  p_run.add_argument("--out-dir", default="")
  p_run.add_argument("--jobs", type=int, default=2)
  p_run.add_argument("--timeout-secs", type=int, default=DEFAULT_TIMEOUT_SECS)
  p_run.add_argument("--crawler-viewports", default=DEFAULT_CRAWLER_VIEWPORTS)
  p_run.add_argument(
      "--mobile-extra-viewports", default=DEFAULT_MOBILE_EXTRA_VIEWPORTS
  )
  p_run.add_argument("--mobile-www-dir", default="")
  p_run.add_argument("--imp-bin", default="")
  p_run.add_argument("--node-bin", default="")
  p_run.add_argument("--chrome-bin", default="")
  p_run.add_argument("--tsc-bin", default="")
  p_run.add_argument("--job-name", default="")
  p_run.add_argument(
      "--max-artifact-bytes", type=int, default=DEFAULT_MAX_ARTIFACT_BYTES
  )
  p_run.add_argument("--summary-file", default="")
  p_run.add_argument(
      "--list",
      action="store_true",
      help="List discovered suites (tier<TAB>path) and exit 0.",
  )
  p_run.set_defaults(func=cmd_run)

  p_ios = sub.add_parser(
      "ios-report",
      help="Emit visual-report.json and Markdown summary for iOS Simulator.",
  )
  p_ios.add_argument("--root", default=default_root)
  p_ios.add_argument("--out-dir", required=True)
  p_ios.add_argument("--job-name", default="ios-simulator-visual")
  p_ios.add_argument("--simulator-name", default="")
  p_ios.add_argument("--simulator-version", default="")
  p_ios.add_argument("--simulator-udid", default="")
  p_ios.add_argument(
      "--target-present", choices=("true", "false"), required=True
  )
  p_ios.add_argument("--exit-code", type=int, required=True)
  p_ios.add_argument("--duration-ms", type=int, default=0)
  p_ios.add_argument("--xcresult-summary", default="")
  p_ios.add_argument("--log-file", default="")
  p_ios.add_argument("--matrix-dir", default="")
  p_ios.add_argument(
      "--require-matrix",
      action="store_true",
      help="Fail if ios-visual-matrix.json or its contact sheets are missing.",
  )
  p_ios.add_argument("--summary-file", default="")
  p_ios.set_defaults(func=cmd_ios_report)

  p_emit = sub.add_parser(
      "emit-plugins",
      help="Emit normalized OSS UI plugin manifests as JSON.",
  )
  p_emit.add_argument("--root", default=default_root)
  p_emit.add_argument("--sha", default="")
  p_emit.add_argument(
      "--plugin-url-template", default="/plugin-assets/{name}/{sha}"
  )
  p_emit.add_argument("--omit-pkg-dir", action="store_true")
  p_emit.add_argument("--out", default="")
  p_emit.set_defaults(func=cmd_emit_plugins)

  return parser


def main(argv: list[str] | None = None) -> int:
  parser = build_parser()
  args = parser.parse_args(argv)
  return int(args.func(args))


if __name__ == "__main__":
  raise SystemExit(main())
