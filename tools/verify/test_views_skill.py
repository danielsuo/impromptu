#!/usr/bin/env python3
"""Hermetic test and drift suite for `clients/web/skills/construct-view/` helper scripts.

Exercises positive and negative fixtures across `imp.view@1` (`ViewSpec`),
`imp.doc@1` (`UiDocument`), `imp.markdown@1`, `imp.frame@1`, `ViewClass`,
`ViewBundle`, all 7 starter templates and 6 data-modeling paths (read-only,
single-table, multi-table/typed graph, view-owned state, Markdown, and
Store-first ingestion), dashboard UX lints, Ring 3b/tainted read-only clamping,
3-phase `ClassDeletionPlan` safety, CLI exit codes/determinism, and skill budget
& inventory parity — with zero network access and zero ambient Store mutation.
"""

from __future__ import annotations

import contextlib
import copy
import importlib.util
import io
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
from typing import Any
import unittest

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
REPO_ROOT = SCRIPT_DIR.parent.parent
VIEWS_SKILL_DIR = REPO_ROOT / "clients" / "web" / "skills" / "construct-view"
SKILL_MD = VIEWS_SKILL_DIR / "SKILL.md"
REFS_DIR = VIEWS_SKILL_DIR / "references"
VALIDATE_PY = VIEWS_SKILL_DIR / "scripts" / "validate_view.py"
SCAFFOLD_PY = VIEWS_SKILL_DIR / "scripts" / "scaffold_view.py"

SKILL_WARN_BYTES = 16_384
SKILL_DESC_WARN_BYTES = 512


def _load_module(name: str, path: pathlib.Path) -> Any:
  """Imports a script file by path without leaving __pycache__ artifacts."""
  spec = importlib.util.spec_from_file_location(name, str(path))
  if spec is None or spec.loader is None:
    raise RuntimeError(f"failed to load {path}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  finally:
    sys.dont_write_bytecode = prev
  return mod


VALIDATE = _load_module("views_skill_validate", VALIDATE_PY)
SCAFFOLD = _load_module("views_skill_scaffold", SCAFFOLD_PY)


def _run_cli(
    script: pathlib.Path,
    args: list[str],
    *,
    stdin_text: str | None = None,
) -> subprocess.CompletedProcess[str]:
  """Runs a skill script CLI via subprocess or in-process fallback."""
  py_bin = sys.executable or shutil.which("python3")
  if py_bin:
    env = dict(os.environ)
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return subprocess.run(
        [py_bin, "-B", str(script), *args],
        input=stdin_text,
        capture_output=True,
        text=True,
        env=env,
        check=False,
    )
  # Hermetic embedded-interpreter runners where `sys.executable` is None and no
  # external `python3` is on PATH: invoke `main(argv)` directly.
  mod = SCAFFOLD if script == SCAFFOLD_PY else VALIDATE
  out_buf, err_buf = io.StringIO(), io.StringIO()
  prev_stdin = sys.stdin
  if stdin_text is not None:
    sys.stdin = io.StringIO(stdin_text)
  try:
    with (
        contextlib.redirect_stdout(out_buf),
        contextlib.redirect_stderr(err_buf),
    ):
      try:
        rc = int(mod.main(args))
      except SystemExit as exc:
        rc = (
            exc.code
            if isinstance(exc.code, int)
            else (0 if exc.code is None else 1)
        )
  finally:
    sys.stdin = prev_stdin
  return subprocess.CompletedProcess(
      args=[str(script), *args],
      returncode=rc,
      stdout=out_buf.getvalue(),
      stderr=err_buf.getvalue(),
  )


def _codes(result: Any) -> set[str]:
  """Extracts diagnostic error codes from a ValidationResult."""
  return {d.code for d in result.diagnostics}


def _base_delete_plan() -> dict[str, Any]:
  """Returns a valid baseline 3-phase ClassDeletionPlan fixture."""
  return {
      "kind": "class_deletion_plan",
      "class_id": "vc_workout-log",
      "slug": "workout-log",
      "origin": "user",
      "ring": "ring3a",
      "door": "one_way",
      "plan_hash": "a" * 64,
      "expected_plan_hash": "a" * 64,
      "instance_policy": "block_if_active",
      "data_policy": "retain",
      "caller_principal": "human:alice",
      "caller_role": "owner",
      "offline": False,
      "tainted": False,
      "live_instances": [],
      "owned_triggers": ["trig_workout_sync"],
      "owned_data_summary": {
          "view_records": 42,
          "view_annotations": 3,
          "markdown_paths": ["notes/workout-summary.md"],
      },
      "shared_reads_untouched": [{"kind": "nodes", "tags": ["task"]}],
      "registered_surfaces": ["block:vc_workout-log", "page:v_workout-log"],
      "confirm": {
          "title": "Delete Workout Log view class?",
          "summary": (
              "Removes vc_workout-log and deregisters its catalog and page"
              " routes."
          ),
          "blast_radius": (
              "0 live instances; 42 view-owned records retained; shared task"
              " nodes untouched."
          ),
          "confirm_label": "Delete Class",
          "tone": "danger",
      },
  }


class ViewsSkillPositiveTests(unittest.TestCase):
  """Positive fixtures across starter templates and data-modeling paths."""

  def test_all_templates_and_formats_validate_cleanly(self) -> None:
    """Checks all 7 templates across view-spec, view-class, and view-bundle."""
    expected_templates = {
        "kpi-dashboard",
        "worklist-detail",
        "feed-pulse",
        "table-explorer",
        "board-kanban",
        "ops-console",
        "markdown-brief",
    }
    self.assertEqual(set(SCAFFOLD.TEMPLATES), expected_templates)
    for tmpl in sorted(expected_templates):
      for fmt in ("view-spec", "view-class", "view-bundle"):
        with self.subTest(template=tmpl, format=fmt):
          payload = SCAFFOLD.scaffold(
              template=tmpl,
              slug=f"demo-{tmpl}",
              output_format=fmt,
          )
          res = VALIDATE.validate_payload(payload)
          self.assertTrue(res.is_ok(strict_warnings=True), res.to_dict())
          self.assertEqual(res.kind, fmt)

  def test_canonical_six_data_modeling_paths_pass(self) -> None:
    # Path A: Read-only Store projection (nodes & plugin table).
    """Checks Paths A-F positive data-modeling fixtures."""
    path_a = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="blocked-tasks",
        data_path="read-only",
        source_tag="task",
        output_format="view-bundle",
    )
    self.assertTrue(
        VALIDATE.validate_payload(path_a).is_ok(strict_warnings=True)
    )

    path_a_tbl = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="quota-ledger",
        data_path="read-only",
        source_table="quota_snapshots",
        output_format="view-bundle",
    )
    self.assertTrue(
        VALIDATE.validate_payload(path_a_tbl).is_ok(strict_warnings=True)
    )

    # Path B: Single view-owned collection (`view_record`, <= 5,000 rows).
    path_b = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="workout-log",
        data_path="single-table",
        output_format="view-bundle",
    )
    self.assertTrue(
        VALIDATE.validate_payload(path_b).is_ok(strict_warnings=True)
    )

    # Path C: Multi-table + typed graph (`imp.doc@1`) + Markdown ref.
    path_c = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="experiment-tracker",
        data_path="multi-table",
        source_tag="experiment",
        source_table="metric_samples",
        output_format="view-bundle",
    )
    path_c["view_class"]["data_ownership"]["shared_reads"].append(
        {"kind": "markdown", "path": "notes/experiments"}
    )
    self.assertEqual(path_c["view_class"]["paradigm"], "imp.doc@1")
    self.assertTrue(
        VALIDATE.validate_payload(path_c).is_ok(strict_warnings=True)
    )

    # Path D: View-owned overlays (annotations + saved filters).
    path_d = SCAFFOLD.scaffold(
        template="feed-pulse",
        slug="weekly-triage",
        data_path="view-owned",
        source_tag="message",
        output_format="view-bundle",
    )
    self.assertTrue(
        VALIDATE.validate_payload(path_d).is_ok(strict_warnings=True)
    )

    # Path E: Markdown brief (shared repo doc and view-private owned doc).
    path_e = SCAFFOLD.scaffold(
        template="markdown-brief",
        slug="ops-runbook",
        data_path="markdown",
        markdown_path="runbooks/incident-triage.md",
        output_format="view-bundle",
    )
    self.assertEqual(path_e["view_class"]["paradigm"], "imp.markdown@1")
    self.assertTrue(
        VALIDATE.validate_payload(path_e).is_ok(strict_warnings=True)
    )

    path_e_owned = copy.deepcopy(path_e)
    path_e_owned["view_class"]["data_ownership"] = {
        "shared_reads": [],
        "owned_data": {"markdown_paths": ["notes/private-brief.md"]},
    }
    path_e_owned["view_class"]["spec"]["path"] = "notes/private-brief.md"
    path_e_owned["view_class"]["spec_sha256"] = VALIDATE.canonical_spec_sha256(
        path_e_owned["view_class"]["spec"]
    )
    self.assertTrue(
        VALIDATE.validate_payload(path_e_owned).is_ok(strict_warnings=True)
    )

    # Path F: Store-first ingestion with budgeted auto-sleeping trigger.
    path_f = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="ci-health",
        data_path="ingested",
        output_format="view-bundle",
    )
    self.assertEqual(len(path_f["triggers"]), 1)
    self.assertTrue(
        VALIDATE.validate_payload(path_f).is_ok(strict_warnings=True)
    )

  def test_confirmed_one_way_ring3b_readonly_page_and_delete_plans_pass(
      self,
  ) -> None:
    # Confirmed one_way action with matching confirm_gate.
    """Checks confirmed one_way, Ring 3b, imp.frame@1, and deletion plans."""
    spec = SCAFFOLD.scaffold(
        template="worklist-detail", slug="run-admin", output_format="view-spec"
    )
    spec["capabilities"].append("plugin.action:runs.delete")
    spec["actions"]["delete_run"] = {
        "label": "Delete Run",
        "door": "one_way",
        "capability": "plugin.action:runs.delete",
        "target": "rpc:runs:run_admin:delete",
        "confirm": {
            "title": "Delete run?",
            "summary": "Removes the selected run record permanently.",
            "blast_radius": "1 run record; shared benchmark nodes untouched.",
            "confirm_label": "Delete Run",
            "tone": "danger",
        },
    }
    spec["atoms"].append({
        "kind": "confirm_gate",
        "id": "delete_gate",
        "region": "detail",
        "action_id": "delete_run",
        "trigger_label": "Delete Run",
        "title": "Delete run?",
        "summary": "Removes the selected run record permanently.",
        "blast_radius": "1 run record; shared benchmark nodes untouched.",
        "confirm_label": "Delete Run",
        "tone": "danger",
    })
    self.assertTrue(VALIDATE.validate_payload(spec).is_ok(strict_warnings=True))

    # Ring 3b read-only bundle + promoted `v_<page_key>` (<= 32 chars).
    long_slug = "a" * 40
    ring3b = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug=long_slug,
        ring="ring3b",
        surface="page",
        output_format="view-bundle",
    )
    pslug = ring3b["instances"][0]["placement"]["page_slug"]
    self.assertLessEqual(len(pslug), 32)
    self.assertTrue(
        VALIDATE.validate_payload(ring3b).is_ok(strict_warnings=True)
    )

    # Valid untainted Ring 3a `imp.frame@1` class.
    frame_spec = {
        "entry": "ui/custom_plot.js",
        "title": "Custom Plot",
        "protocol": "imp",
    }
    frame_vc = {
        "kind": "view_class",
        "id": "vc_custom-plot",
        "slug": "custom-plot",
        "title": "Custom Plot",
        "description": "Sandboxed <imp-frame> plot.",
        "icon": "activity",
        "origin": "user",
        "paradigm": "imp.frame@1",
        "class_version": 1,
        "lkg_version": 1,
        "spec": frame_spec,
        "spec_sha256": VALIDATE.canonical_spec_sha256(frame_spec),
        "params_schema": {},
        "capabilities": {"capabilities": ["ui.read", "state.read:nodes"]},
        "data_ownership": {
            "shared_reads": [{"kind": "nodes", "tags": ["metric"]}]
        },
        "supported_surfaces": ["pane", "split"],
        "default_size_slot": "lg",
        "ring": "ring3a",
        "trust": "sandboxed",
        "tainted": False,
        "lifecycle": "active",
    }
    self.assertTrue(
        VALIDATE.validate_payload(frame_vc).is_ok(strict_warnings=True)
    )

    # Valid deletion plans: detach/trash, export_then_purge, and purge_now.
    plan = _base_delete_plan()
    self.assertTrue(VALIDATE.validate_payload(plan).is_ok(strict_warnings=True))

    trash_plan = copy.deepcopy(plan)
    trash_plan["live_instances"] = [
        {"id": "vi_1", "owner": "human:bob", "pinned": True}
    ]
    trash_plan["instance_policy"] = "detach_snapshot"
    trash_plan["data_policy"] = "trash_then_purge"
    trash_plan["trash_path"] = ".trash/workout-log-1700000000"
    trash_plan["trash_expires_ms"] = 604_800_000
    trash_plan["purge_targets"] = ["collection:workout_log_entries"]
    self.assertTrue(
        VALIDATE.validate_payload(trash_plan).is_ok(strict_warnings=True)
    )

    export_plan = copy.deepcopy(trash_plan)
    export_plan["data_policy"] = "export_then_purge"
    export_plan["export_path"] = "exports/workout-log-1700000000"
    self.assertTrue(
        VALIDATE.validate_payload(export_plan).is_ok(strict_warnings=True)
    )

    purge_plan = copy.deepcopy(plan)
    purge_plan["data_policy"] = "purge_now"
    purge_plan["purge_targets"] = ["collection:workout_log_entries"]
    purge_plan["confirm"]["require_match"] = "workout-log"
    self.assertTrue(
        VALIDATE.validate_payload(purge_plan).is_ok(strict_warnings=True)
    )


class ViewsSkillNegativeTests(unittest.TestCase):
  """Negative fixtures: schema, bounds, UX, doors, taint, and deletion."""

  def _spec(self) -> dict[str, Any]:
    return SCAFFOLD.scaffold(
        template="kpi-dashboard", slug="neg-test", output_format="view-spec"
    )

  def test_malformed_json_unknown_fields_and_proto_keys_rejected(self) -> None:
    """Rejects invalid/duplicate/NaN JSON, unknown keys, and proto keys."""
    for raw in ("{bad json", '{"a": 1, "a": 2}', '{"v": NaN}'):
      res = VALIDATE.validate_json_text(raw)
      self.assertFalse(res.is_ok())
      self.assertIn("invalid_json", _codes(res))

    bad = self._spec()
    bad["unexpected_key"] = True
    self.assertIn("unknown_field", _codes(VALIDATE.validate_payload(bad)))

    proto = self._spec()
    proto["params"]["__proto__"] = {"type": "string"}
    self.assertIn("E_PROTO_KEY", _codes(VALIDATE.validate_payload(proto)))

    bad_atom = self._spec()
    bad_atom["atoms"].append({"kind": "marquee", "text": "blink"})
    self.assertIn("schema_error", _codes(VALIDATE.validate_payload(bad_atom)))

  def test_unbounded_sources_and_multi_source_view_spec_rejected(self) -> None:
    """Rejects bad limits, unbounded edges, and empty/unscoped/>8 sources."""
    no_limit = self._spec()
    del no_limit["sources"]["items"]["read"]["Nodes"]["limit"]
    self.assertIn(
        "unbounded_query", _codes(VALIDATE.validate_payload(no_limit))
    )

    huge_limit = self._spec()
    huge_limit["sources"]["items"]["read"]["Nodes"]["limit"] = 5000
    self.assertIn(
        "limit_out_of_range", _codes(VALIDATE.validate_payload(huge_limit))
    )

    unbounded_edges = self._spec()
    unbounded_edges["sources"]["items"] = {"read": {"Edges": {}}}
    self.assertIn(
        "unbounded_query", _codes(VALIDATE.validate_payload(unbounded_edges))
    )

    unbounded_tbl = self._spec()
    unbounded_tbl["sources"]["items"] = {
        "read": {"TableQuery": {"table": "models", "query": {"filters": []}}}
    }
    self.assertIn(
        "unbounded_query", _codes(VALIDATE.validate_payload(unbounded_tbl))
    )

    empty_src = {
        "v": 1,
        "title": "Empty",
        "sources": {},
        "atoms": [{"kind": "text", "variant": "body", "template": "hi"}],
    }
    self.assertIn(
        "empty_sources", _codes(VALIDATE.validate_payload(empty_src))
    )

    two_src = self._spec()
    two_src["sources"]["extra"] = {
        "read": {"Nodes": {"tags": ["actor"], "limit": 20}}
    }
    self.assertIn(
        "missing_source_capability", _codes(VALIDATE.validate_payload(two_src))
    )
    two_src["capabilities"] = ["ui.read", "state.read:task", "state.read:actor"]
    self.assertTrue(VALIDATE.validate_payload(two_src).is_ok())

    eight_src = {
        "v": 1,
        "title": "Eight",
        "capabilities": ["ui.read", "state.read:task"],
        "sources": {
            f"s{i}": {
                "capability": "state.read:task",
                "read": {"Nodes": {"tags": ["task"], "limit": 500}},
            }
            for i in range(8)
        },
        "atoms": [{"kind": "text", "variant": "body", "template": "ok"}],
    }
    self.assertTrue(VALIDATE.validate_payload(eight_src).is_ok())
    eight_src["sources"]["s8"] = {
        "capability": "state.read:task",
        "read": {"Nodes": {"tags": ["task"], "limit": 501}},
    }
    nine_codes = _codes(VALIDATE.validate_payload(eight_src))
    self.assertIn("too_many_sources", nine_codes)
    self.assertIn("limit_out_of_range", nine_codes)

    with self.assertRaises(ValueError):
      VALIDATE.parse_strict_json(
          '{"v":1,"title":"Dup","sources":{"a":{},"a":{}},"atoms":[]}'
      )

  def test_composite_atoms_and_tainted_action_bar(self) -> None:
    """Validates section, tabs, action_bar, text binding, and taint clamping."""
    spec = {
        "v": 1,
        "id": "ops",
        "title": "Ops",
        "layout": "split",
        "params": {"tab": {"type": "string", "default": "a", "url": True}},
        "capabilities": [
            "ui.read",
            "state.read:flywheel",
            "plugin.action:flywheel.control.pause_dispatch",
            "plugin.action:flywheel.control.reset_breaker",
        ],
        "sources": {
            "verdict": {
                "capability": "state.read:flywheel",
                "rpc": {
                    "endpoint": "/api/flywheel/dashboard",
                    "rows_path": "verdict",
                    "limit": 1,
                },
            },
            "suites": {
                "capability": "state.read:flywheel",
                "rpc": {
                    "endpoint": "/api/flywheel/health",
                    "rows_path": "suites",
                    "limit": 100,
                },
            },
        },
        "actions": {
            "pause": {
                "label": "Pause",
                "door": "two_way",
                "capability": "plugin.action:flywheel.control.pause_dispatch",
                "target": "rpc:flywheel:control:pause_dispatch",
            },
            "reset": {
                "label": "Reset",
                "door": "one_way",
                "capability": "plugin.action:flywheel.control.reset_breaker",
                "target": "rpc:flywheel:control:reset_breaker",
                "confirm": {
                    "title": "Reset?",
                    "summary": "Resets breaker.",
                    "blast_radius": "Active store.",
                    "confirm_label": "Reset",
                },
            },
        },
        "atoms": [
            {
                "kind": "text",
                "variant": "banner",
                "source": "verdict",
                "value_path": "$row.headline",
                "template": "Ready",
            },
            {
                "kind": "tabs",
                "param": "tab",
                "default_tab": "a",
                "tabs": [{
                    "id": "a",
                    "label": "Main",
                    "atoms": [{
                        "kind": "section",
                        "title": "Controls",
                        "layout": "grid",
                        "columns": 2,
                        "atoms": [{
                            "kind": "action_bar",
                            "label": "Ops",
                            "items": [
                                {"action_id": "pause", "variant": "primary"},
                                {"action_id": "reset", "variant": "danger"},
                            ],
                        }],
                    }],
                }],
            },
        ],
    }
    res = VALIDATE.validate_payload(spec)
    self.assertTrue(res.is_ok(strict_warnings=True), res.to_dict())
    self.assertEqual(res.summary["atoms"], 4)
    self.assertIn(
        "E_TAINT_BLOCKED",
        _codes(VALIDATE.validate_payload(spec, tainted=True)),
    )
    del spec["sources"]["suites"]["rpc"]["limit"]
    self.assertIn("unbounded_query", _codes(VALIDATE.validate_payload(spec)))

  def test_dashboard_ux_violations_rejected(self) -> None:
    # Missing KPI unit, explain, empty_label.
    """Rejects missing KPI fields, raw colors, XSS, pies, and KPI walls."""
    for field, code in (
        ("unit", "missing_unit"),
        ("explain", "missing_explain"),
        ("empty_label", "missing_empty_label"),
    ):
      bad = self._spec()
      bad["atoms"][1][field] = "   "
      self.assertIn(code, _codes(VALIDATE.validate_payload(bad)), field)

    # Raw hex, oklch(), external URL, script injection, and !important.
    hex_spec = self._spec()
    hex_spec["atoms"][1]["tone"] = "#ff3366"
    self.assertIn("raw_hex_color", _codes(VALIDATE.validate_payload(hex_spec)))

    oklch_spec = self._spec()
    oklch_spec["title"] = "oklch(0.7 0.2 30) banner"
    self.assertIn(
        "raw_color_literal", _codes(VALIDATE.validate_payload(oklch_spec))
    )

    xss = self._spec()
    xss["title"] = "<script>alert(1)</script>"
    self.assertIn("forbidden_html", _codes(VALIDATE.validate_payload(xss)))

    # Rejected pie chart anti-pattern & >7 chart series.
    pie = self._spec()
    pie["atoms"][3]["chart_type"] = "pie"
    self.assertIn("chart_antipattern", _codes(VALIDATE.validate_payload(pie)))

    spaghetti = self._spec()
    del spaghetti["atoms"][3]["y_path"]
    spaghetti["atoms"][3]["series"] = [
        {"key": f"s{i}", "label": f"S{i}", "value_path": f"$row.body.v{i}"}
        for i in range(8)
    ]
    self.assertIn(
        "too_many_chart_series", _codes(VALIDATE.validate_payload(spaghetti))
    )

    # >6 KPIs in one strip & >1 primary CTA in one region.
    kpi_wall = self._spec()
    for i in range(6):
      kpi_wall["atoms"].append({
          "kind": "metric_chip",
          "id": f"extra_kpi_{i}",
          "label": f"K{i}",
          "source": "items",
          "agg": "count",
          "unit": "items",
          "explain": "Count of items",
          "empty_label": "0",
      })
    self.assertIn(
        "kpi_strip_overflow", _codes(VALIDATE.validate_payload(kpi_wall))
    )

    two_cta = self._spec()
    two_cta["actions"]["refresh"] = {
        "label": "Refresh",
        "door": "read",
        "capability": "ui.read",
        "target": "ui.refresh",
    }
    for i in range(2):
      two_cta["atoms"].append({
          "kind": "button",
          "id": f"cta_{i}",
          "label": f"Go {i}",
          "action_id": "refresh",
          "variant": "primary",
      })
    self.assertIn(
        "multiple_primary_ctas", _codes(VALIDATE.validate_payload(two_cta))
    )

  def test_high_density_budget_lints(self) -> None:
    """Enforces row, badge, toolbar/filter, kicker, nesting, and font caps."""
    # ViewSpec: stacked filter_bars, >4 filters warning, >2 list row_actions.
    wl = SCAFFOLD.scaffold(
        template="worklist-detail", slug="dense-wl", output_format="view-spec"
    )
    for i in range(3):
      wl["actions"][f"act_{i}"] = {
          "label": f"Act {i}",
          "door": "read",
          "capability": "ui.read",
          "target": "ui.refresh",
      }
    fb = next(a for a in wl["atoms"] if a["kind"] == "filter_bar")
    for i in range(5):
      wl["params"][f"f{i}"] = {"type": "string", "default": ""}
    fb["filters"] = [{"param": f"f{i}", "label": f"F{i}"} for i in range(5)]
    fb2 = {"kind": "filter_bar", "id": "fb_dup"}
    if "region" in fb:
      fb2["region"] = fb["region"]
    wl["atoms"].append(fb2)
    lst = next(a for a in wl["atoms"] if a["kind"] == "list")
    lst["row_actions"] = ["act_0", "act_1", "act_2"]
    wl_res = VALIDATE.validate_payload(wl)
    wl_codes = _codes(wl_res)
    wl_warns = {w.code for w in wl_res.warnings}
    self.assertIn("stacked_filter_bars", wl_codes)
    self.assertIn("filter_bar_sprawl", wl_warns)
    self.assertIn("row_actions_overflow", wl_codes)

    # ViewSpec feed: >3 chips warns.
    fp = SCAFFOLD.scaffold(
        template="feed-pulse", slug="dense-feed", output_format="view-spec"
    )
    feed = next(a for a in fp["atoms"] if a["kind"] == "feed")
    feed["chips"] = ["body.a", "body.b", "body.c", "body.d"]
    fp_res = VALIDATE.validate_payload(fp)
    self.assertIn("row_chip_sprawl", {w.code for w in fp_res.warnings})

    # UiDocument: row-height > 40, stacked toolbars, kicker, lg row badge,
    # nested state-card, and >2-deep imp-section.
    doc_bundle = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="dense-doc",
        data_path="multi-table",
        output_format="view-class",
    )
    doc = copy.deepcopy(doc_bundle["spec"])
    doc["root"] = {
        "id": "r",
        "tag": "imp-stack",
        "children": [
            {"id": "tb1", "tag": "imp-toolbar"},
            {"id": "tb2", "tag": "imp-toolbar"},
            {
                "id": "tbl",
                "tag": "imp-table",
                "props": {
                    "emptyLabel": "None",
                    "row-height": 48,
                    "class": "card-kicker",
                },
            },
            {
                "id": "row1",
                "tag": "imp-row",
                "children": [{
                    "id": "b1",
                    "tag": "imp-badge",
                    "props": {"size": "lg"},
                }],
            },
            {
                "id": "sc1",
                "tag": "imp-state-card",
                "children": [{"id": "sc2", "tag": "imp-state-card"}],
            },
            {
                "id": "s1",
                "tag": "imp-section",
                "children": [{
                    "id": "s2",
                    "tag": "imp-section",
                    "children": [{"id": "s3", "tag": "imp-section"}],
                }],
            },
        ],
    }
    doc.pop("nodes", None)
    doc_codes = _codes(VALIDATE.validate_payload(doc))
    for expected in (
        "stacked_toolbars",
        "row_height_overflow",
        "decorative_kicker",
        "oversized_row_badge",
        "nested_card",
        "nested_section_depth",
    ):
      self.assertIn(expected, doc_codes)

    # Boundary: row-height == 40 and default/sm badge inside row are accepted.
    doc_ok = copy.deepcopy(doc)
    doc_ok["root"]["children"] = [
        {"id": "tb1", "tag": "imp-toolbar"},
        {
            "id": "tbl",
            "tag": "imp-table",
            "props": {"emptyLabel": "None", "row-height": 40},
        },
        {
            "id": "row1",
            "tag": "imp-row",
            "children": [
                {"id": "b1", "tag": "imp-badge", "props": {"size": "sm"}}
            ],
        },
    ]
    ok_codes = _codes(VALIDATE.validate_payload(doc_ok))
    self.assertEqual(
        ok_codes
        & {
            "stacked_toolbars",
            "row_height_overflow",
            "decorative_kicker",
            "oversized_row_badge",
            "nested_card",
            "nested_section_depth",
        },
        set(),
    )

    # imp.frame@1: sub-11px font-size fails; [data-density] warns.
    frame_vc = copy.deepcopy(doc_bundle)
    frame_vc["paradigm"] = "imp.frame@1"
    frame_vc["spec"] = {
        "title": "Tiny",
        "module_ts": (
            "const css = `.x { font-size: 9px; } [data-density='compact'] {}`;"
        ),
    }
    frame_vc["spec_sha256"] = VALIDATE.canonical_spec_sha256(frame_vc["spec"])
    fres = VALIDATE.validate_payload(frame_vc)
    self.assertIn("font_below_floor", _codes(fres))
    self.assertIn(
        "legacy_data_density_selector", {w.code for w in fres.warnings}
    )

  def test_unconfirmed_one_way_and_tainted_write_escalation_rejected(
      self,
  ) -> None:
    # one_way without confirm metadata AND bound to plain button.
    """Rejects unconfirmed one_way actions, denied caps, and tainted writes."""
    unconfirmed = self._spec()
    unconfirmed["actions"]["nuke"] = {
        "label": "Nuke",
        "door": "one_way",
        "capability": "plugin.action:tasks.delete",
        "target": "rpc:tasks:tasks_view:delete",
    }
    unconfirmed["atoms"].append({
        "kind": "button",
        "id": "bad_btn",
        "label": "Nuke",
        "action_id": "nuke",
    })
    codes = _codes(VALIDATE.validate_payload(unconfirmed))
    self.assertIn("missing_confirm", codes)
    self.assertIn("unconfirmed_one_way", codes)

    # Denied shell/wildcard capability.
    shell_cap = self._spec()
    shell_cap["capabilities"].append("shell.exec")
    self.assertIn(
        "capability_denied", _codes(VALIDATE.validate_payload(shell_cap))
    )

    # Tainted write escalation on ViewSpec (cap + two_way action).
    tainted_write = self._spec()
    tainted_write["tainted"] = True
    tainted_write["capabilities"].append("state.write:nodes")
    tainted_write["actions"]["edit"] = {
        "label": "Edit",
        "door": "two_way",
        "capability": "state.write:nodes",
        "target": "rpc:tasks:tasks_view:edit",
    }
    self.assertIn(
        "E_TAINT_BLOCKED", _codes(VALIDATE.validate_payload(tainted_write))
    )

    # Ring 3b ViewClass attempting imp.frame@1 or view-owned writes.
    frame_3b = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="repo-view",
        ring="ring3b",
        output_format="view-class",
    )
    frame_3b["paradigm"] = "imp.frame@1"
    frame_3b["spec"] = {"entry": "ui/evil.js"}
    frame_3b["spec_sha256"] = VALIDATE.canonical_spec_sha256(frame_3b["spec"])
    self.assertIn(
        "E_TAINT_BLOCKED", _codes(VALIDATE.validate_payload(frame_3b))
    )

    owned_3b = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="owned-view",
        data_path="single-table",
        output_format="view-class",
    )
    self.assertIn(
        "E_TAINT_BLOCKED",
        _codes(VALIDATE.validate_payload(owned_3b, tainted=True)),
    )

    # Unstaged capability widening past granted_manifest.
    widened = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="widen-view",
        data_path="single-table",
        output_format="view-class",
    )
    widened["granted_manifest"] = {
        "capabilities": ["ui.read", "state.read:view_record"]
    }
    self.assertIn(
        "unstaged_capability_widening",
        _codes(VALIDATE.validate_payload(widened)),
    )

  def test_ui_document_ownership_multistore_and_link_cycle_rejected(
      self,
  ) -> None:
    """Rejects bad UiDocuments, domain hijacks, badge gaps, and link cycles."""
    bundle = SCAFFOLD.scaffold(
        template="kpi-dashboard",
        slug="multi-doc",
        data_path="multi-table",
        output_format="view-bundle",
    )
    # Disallowed raw <imp-confirm-gate> in inline mode + unconfirmed one-way.
    doc = copy.deepcopy(bundle["view_class"]["spec"])
    doc["root"]["children"].append(
        {"id": "raw_gate", "tag": "imp-confirm-gate"}
    )
    doc["commands"] = [{
        "id": "demo.purge",
        "title": "Purge",
        "description": "Delete everything",
        "door": "one-way",
        "capabilities": ["state.write:nodes"],
        "op": {"delete": "n1"},
    }]
    del doc["queries"]["entities"]["limit"]
    doc_codes = _codes(
        VALIDATE.validate_payload(doc, kind="ui-doc", mode="inline")
    )
    self.assertIn("E_DISALLOWED_TAG", doc_codes)
    self.assertIn("missing_confirm", doc_codes)
    self.assertIn("unbounded_query", doc_codes)

    # Protected domain kind hijack + path traversal in markdown_paths.
    bad_own = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="bad-own",
        data_path="single-table",
        output_format="view-class",
    )
    bad_own["data_ownership"]["owned_data"]["record_collections"][0][
        "name"
    ] = "task"
    bad_own["data_ownership"]["owned_data"]["markdown_paths"] = ["../escape.md"]
    own_codes = _codes(VALIDATE.validate_payload(bad_own))
    self.assertIn("E_SHARED_DATA_PROTECTED", own_codes)
    self.assertIn("unsafe_path", own_codes)

    # Multi-store federation without federated_store_badge.
    fed = copy.deepcopy(bundle["view_class"])
    fed["data_ownership"]["shared_reads"].append(
        {"kind": "nodes", "tags": ["experiment"], "store_id": "staging"}
    )
    self.assertIn("missing_store_badge", _codes(VALIDATE.validate_payload(fed)))
    fed["federated_store_badge"] = True
    self.assertTrue(VALIDATE.validate_payload(fed).is_ok(strict_warnings=True))

    # Cyclic link_bindings (`vi_a -> vi_b -> vi_a`) & oversized page_slug.
    cyc = copy.deepcopy(bundle)
    inst_b = copy.deepcopy(cyc["instances"][0])
    cyc["instances"][0]["id"] = "vi_a"
    inst_b["id"] = "vi_b"
    inst_b["surface"] = "page"
    inst_b["placement"]["page_slug"] = "v_" + ("x" * 35)
    cyc["instances"][0]["link_bindings"] = [{
        "from_instance": "vi_a",
        "source_key": "q",
        "target_instance": "vi_b",
        "target_param": "q",
    }]
    inst_b["link_bindings"] = [{
        "from_instance": "vi_b",
        "source_key": "q",
        "target_instance": "vi_a",
        "target_param": "q",
    }]
    cyc["instances"].append(inst_b)
    cyc_codes = _codes(VALIDATE.validate_payload(cyc))
    self.assertIn("E_VIEW_LINK_CYCLE", cyc_codes)
    self.assertIn("invalid_page_slug", cyc_codes)

  def test_workbench_placement_and_protected_kinds(self) -> None:
    """Enforces canonical workbench placement keys and protected kinds."""
    default_bundle = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="wb-default",
        data_path="single-table",
        output_format="view-bundle",
    )
    pl = default_bundle["instances"][0]["placement"]
    self.assertEqual(pl["workbench_id"], "default")
    self.assertNotIn("workspace_id", pl)

    custom_bundle = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="wb-ops",
        data_path="single-table",
        output_format="view-bundle",
        workbench_id="ops",
    )
    self.assertEqual(
        custom_bundle["instances"][0]["placement"]["workbench_id"], "ops"
    )
    for scope in ("personal", "shared"):
      scoped = copy.deepcopy(custom_bundle)
      scoped["instances"][0]["placement"]["workbench_scope"] = scope
      self.assertTrue(
          VALIDATE.validate_payload(scoped).is_ok(strict_warnings=True), scope
      )

    for invalid_scope in ("public", ["shared"], 42):
      bad_scope = copy.deepcopy(custom_bundle)
      bad_scope["instances"][0]["placement"]["workbench_scope"] = invalid_scope
      self.assertIn(
          "invalid_workbench_scope",
          _codes(VALIDATE.validate_payload(bad_scope)),
          invalid_scope,
      )

    legacy = copy.deepcopy(custom_bundle)
    del legacy["instances"][0]["placement"]["workbench_id"]
    legacy["instances"][0]["placement"]["workspace_id"] = "ops"
    legacy["instances"][0]["placement"]["workspace_scope"] = "shared"
    legacy_codes = _codes(VALIDATE.validate_payload(legacy))
    self.assertIn("missing_field", legacy_codes)
    self.assertIn("unknown_field", legacy_codes)

    for kind in ("workbench", "workspace"):
      bad_own = copy.deepcopy(default_bundle["view_class"])
      bad_own["data_ownership"]["owned_data"]["record_collections"][0][
          "name"
      ] = kind
      self.assertIn(
          "E_SHARED_DATA_PROTECTED",
          _codes(VALIDATE.validate_payload(bad_own)),
          kind,
      )

  def test_unsafe_class_deletion_plans_rejected(self) -> None:
    # 1. Active instance with block_if_active -> E_VIEW_CLASS_IN_USE.
    """Rejects unsafe builtin, active, shared-purge, offline, or stale plans."""
    in_use = _base_delete_plan()
    in_use["live_instances"] = [
        {"id": "vi_1", "owner": "human:alice", "pinned": False}
    ]
    self.assertIn(
        "E_VIEW_CLASS_IN_USE", _codes(VALIDATE.validate_payload(in_use))
    )

    # 2. Builtin/Ring 1 class deletion -> E_VIEW_CLASS_BUILTIN.
    builtin = _base_delete_plan()
    builtin["origin"] = "builtin"
    builtin["ring"] = "ring1a"
    self.assertIn(
        "E_VIEW_CLASS_BUILTIN", _codes(VALIDATE.validate_payload(builtin))
    )

    # 3. Attempting to purge shared domain data -> E_SHARED_DATA_PROTECTED.
    shared_purge = _base_delete_plan()
    shared_purge["data_policy"] = "purge_now"
    shared_purge["confirm"]["require_match"] = "workout-log"
    shared_purge["purge_targets"] = ["nodes:task"]
    self.assertIn(
        "E_SHARED_DATA_PROTECTED",
        _codes(VALIDATE.validate_payload(shared_purge)),
    )

    # 4. purge_now without typed require_match -> missing_typed_slug_confirm.
    no_match = _base_delete_plan()
    no_match["data_policy"] = "purge_now"
    self.assertIn(
        "missing_typed_slug_confirm",
        _codes(VALIDATE.validate_payload(no_match)),
    )

    # 5. Offline deletion -> E_OFFLINE_ONE_WAY; stale plan_hash -> E_PLAN_STALE.
    offline = _base_delete_plan()
    offline["offline"] = True
    offline["expected_plan_hash"] = "b" * 64
    off_codes = _codes(VALIDATE.validate_payload(offline))
    self.assertIn("E_OFFLINE_ONE_WAY", off_codes)
    self.assertIn("E_PLAN_STALE", off_codes)

    # 6. Non-admin cross-principal cascade + unsafe trash_path.
    cascade = _base_delete_plan()
    cascade["caller_role"] = "member"
    cascade["instance_policy"] = "cascade_remove"
    cascade["live_instances"] = [
        {"id": "vi_bob", "owner": "human:bob", "pinned": True}
    ]
    cascade["data_policy"] = "trash_then_purge"
    cascade["trash_path"] = "../outside"
    cas_codes = _codes(VALIDATE.validate_payload(cascade))
    self.assertIn("cross_principal_cascade_blocked", cas_codes)
    self.assertIn("unsafe_path", cas_codes)
    self.assertIn("missing_field", cas_codes)


class ViewsSkillCliAndParityTests(unittest.TestCase):
  """CLI determinism, filesystem safety, and skill/CEM parity."""

  def test_cli_roundtrip_determinism_and_no_clobber(self) -> None:
    """Verifies CLI determinism, no-clobber, symlink refusal, and JSON errors."""
    listing = _run_cli(SCAFFOLD_PY, ["--list-templates", "--json"])
    self.assertEqual(listing.returncode, 0, listing.stderr)
    self.assertIn("kpi-dashboard", json.loads(listing.stdout))

    with tempfile.TemporaryDirectory(prefix="views_skill_test_") as tmp:
      out_path = pathlib.Path(tmp) / "task-pulse.bundle.json"
      r1 = _run_cli(
          SCAFFOLD_PY,
          [
              "--template",
              "kpi-dashboard",
              "--slug",
              "task-pulse",
              "--title",
              "Task Pulse",
              "--format",
              "view-bundle",
              "--out",
              str(out_path),
          ],
      )
      self.assertEqual(r1.returncode, 0, r1.stderr)
      first_bytes = out_path.read_bytes()

      # Refuses clobber without --force; byte-identical with --force.
      clobber = _run_cli(
          SCAFFOLD_PY,
          [
              "--template",
              "kpi-dashboard",
              "--slug",
              "task-pulse",
              "--out",
              str(out_path),
          ],
      )
      self.assertNotEqual(clobber.returncode, 0)
      self.assertIn("--force", clobber.stderr)

      r2 = _run_cli(
          SCAFFOLD_PY,
          [
              "--template",
              "kpi-dashboard",
              "--slug",
              "task-pulse",
              "--title",
              "Task Pulse",
              "--format",
              "view-bundle",
              "--force",
              "--out",
              str(out_path),
          ],
      )
      self.assertEqual(r2.returncode, 0, r2.stderr)
      self.assertEqual(first_bytes, out_path.read_bytes())

      # Refuses symlink target.
      sym = pathlib.Path(tmp) / "link.json"
      sym.symlink_to(out_path)
      sym_res = _run_cli(
          SCAFFOLD_PY,
          [
              "--template",
              "feed-pulse",
              "--slug",
              "feed-x",
              "--force",
              "--out",
              str(sym),
          ],
      )
      self.assertNotEqual(sym_res.returncode, 0)

      # Validate file (exit 0) and malformed stdin (exit 1 + code/hint).
      ok_res = _run_cli(
          VALIDATE_PY, ["--strict-warnings", "--json", str(out_path)]
      )
      self.assertEqual(ok_res.returncode, 0, ok_res.stderr)
      self.assertTrue(json.loads(ok_res.stdout)["ok"])

      bad_payload = json.loads(first_bytes.decode("utf-8"))
      bad_payload["view_class"]["spec"]["atoms"][1]["unit"] = ""
      bad_res = _run_cli(
          VALIDATE_PY, ["--json", "-"], stdin_text=json.dumps(bad_payload)
      )
      self.assertEqual(bad_res.returncode, 1)
      rep = json.loads(bad_res.stdout)
      self.assertFalse(rep["ok"])
      self.assertEqual(rep["diagnostics"][0]["code"], "missing_unit")
      self.assertTrue(rep["diagnostics"][0].get("hint"))

  def test_ui_document_rejects_unrenderable_authoring_mistakes(self) -> None:
    """Rejects broken imp.doc@1 wire shapes and accepts the canonical fix."""
    tags = [
        "view_record",
        "view:class:vc_review-queue",
        "view:collection:reviews",
    ]
    caps: dict[str, Any] = {
        "capabilities": ["ui.read", *(f"state.read:{t}" for t in tags)],
        "reads": list(tags),
        "writes": [],
    }
    broken_spec: dict[str, Any] = {
        "schemaVersion": 1,
        "id": "review-queue",
        "title": "Review Queue",
        "params": {"relation": "all"},
        "queries": {
            "items": {
                "kind": "nodes",
                "tags": list(tags),
                "limit": 100,
                "orderBy": {"field": "updated_at", "dir": "desc"},
            }
        },
        "capabilities": copy.deepcopy(caps),
        "root": {
            "id": "root",
            "tag": "imp-stack",
            "props": {"direction": "column", "gap": "3"},
            "children": [
                {
                    "id": "toolbar",
                    "tag": "imp-stack",
                    "props": {"direction": "row", "gap": "2"},
                    "children": [
                        {
                            "id": "scope-filter",
                            "tag": "imp-select",
                            "bind": {"scope": "param", "key": "relation"},
                            "props": {
                                "ariaLabel": "Filter reviews",
                                "size": "sm",
                                "options": [
                                    {"value": "all", "label": "All"},
                                    {"value": "incoming", "label": "Incoming"},
                                    {"value": "authored", "label": "Authored"},
                                ],
                            },
                        },
                        {
                            "id": "total-badge",
                            "tag": "imp-badge",
                            "props": {
                                "tone": "warn",
                                "text": {
                                    "$op": "len",
                                    "args": [{"$query": "items"}],
                                },
                            },
                        },
                    ],
                },
                {
                    "id": "empty-state",
                    "tag": "imp-state-card",
                    "when": {
                        "$op": "eq",
                        "args": [
                            {"$op": "len", "args": [{"$query": "items"}]},
                            0,
                        ],
                    },
                    "props": {
                        "kind": "empty",
                        "heading": "Queue clear",
                        "description": "No pending reviews need attention.",
                    },
                },
                {
                    "id": "item-list",
                    "tag": "imp-stack",
                    "each": {
                        "source": {"$query": "items"},
                        "as": "row",
                        "key": {"$item": "row.id"},
                        "template": {
                            "id": "item-row",
                            "tag": "imp-stack",
                            "when": {
                                "$op": "or",
                                "args": [
                                    {
                                        "$op": "eq",
                                        "args": [{"$param": "relation"}, "all"],
                                    },
                                    {
                                        "$op": "eq",
                                        "args": [
                                            {"$param": "relation"},
                                            {"$item": "row.body.data.relation"},
                                        ],
                                    },
                                ],
                            },
                            "children": [
                                {
                                    "id": "item-link",
                                    "tag": "imp-markdown",
                                    "props": {
                                        "markdown": {
                                            "$item": "row.body.data.link_md"
                                        }
                                    },
                                },
                                {
                                    "id": "item-status",
                                    "tag": "imp-badge",
                                    "props": {
                                        "tone": {
                                            "$item": "row.body.data.status_tone"
                                        },
                                        "text": {
                                            "$item": (
                                                "row.body.data.status_label"
                                            )
                                        },
                                    },
                                },
                            ],
                        },
                    },
                },
            ],
        },
    }

    def _wrap_vc(spec: dict[str, Any]) -> dict[str, Any]:
      return {
          "kind": "view_class",
          "id": "vc_review-queue",
          "slug": "review-queue",
          "title": "Review Queue",
          "description": "Pending reviews requiring attention.",
          "icon": "code",
          "origin": "user",
          "paradigm": "imp.doc@1",
          "class_version": 1,
          "lkg_version": 1,
          "spec": spec,
          "spec_sha256": VALIDATE.canonical_spec_sha256(spec),
          "params_schema": {
              "relation": {
                  "type": "string",
                  "default": "all",
                  "enum": ["all", "incoming", "authored"],
                  "url": True,
                  "label": "Scope",
                  "description": "Filter by review relation.",
              }
          },
          "capabilities": copy.deepcopy(caps),
          "data_ownership": {
              "shared_reads": [],
              "owned_data": {
                  "record_collections": [{
                      "name": "reviews",
                      "schema_version": 1,
                      "max_rows": 200,
                      "fields": {
                          "relation": {"type": "string", "required": True},
                          "link_md": {"type": "string", "required": True},
                          "status_label": {"type": "string", "required": True},
                          "status_tone": {"type": "string", "required": True},
                      },
                  }]
              },
              "ephemeral_keys": ["filter_relation"],
          },
          "supported_surfaces": ["inline", "split", "pane", "grid", "page"],
          "default_size_slot": "lg",
          "ring": "ring3a",
          "trust": "sandboxed",
          "tainted": False,
          "lifecycle": "active",
      }

    bad = VALIDATE.validate_payload(_wrap_vc(broken_spec))
    self.assertFalse(bad.is_ok())
    bad_paths = {d.path for d in bad.diagnostics}
    self.assertNotIn("$.params_schema.relation.label", bad_paths)
    for expected in (
        "$.spec.params.relation",
        "$.spec.root.children[0].children[0].props.ariaLabel",
        "$.spec.root.children[0].children[1].props.text",
        "$.spec.root.children[1].when",
        "$.spec.root.children[1].props.heading",
        "$.spec.root.children[2].each.as",
        "$.spec.root.children[2].each.key",
        "$.spec.root.children[2].each.source",
        "$.spec.root.children[2].each.template.when",
        "$.spec.root.children[2].each.template.children[0].props.markdown",
        "$.spec.root.children[2].each.template.children[1].props.tone",
        "$.spec.root.children[2].each.template.children[1].props.text",
    ):
      self.assertIn(expected, bad_paths, f"missing diagnostic for {expected}")

    fixed_spec = copy.deepcopy(broken_spec)
    fixed_spec["params"] = {"relation": {"default": "all", "url": True}}
    sel_props = fixed_spec["root"]["children"][0]["children"][0]["props"]
    sel_props["aria-label"] = sel_props.pop("ariaLabel")
    fixed_spec["root"]["children"][0]["children"][1]["props"]["text"] = {
        "$fn": "count",
        "args": [{"$ref": "query.items"}],
    }
    empty = fixed_spec["root"]["children"][1]
    empty["when"] = {
        "$fn": "eq",
        "args": [{"$fn": "count", "args": [{"$ref": "query.items"}]}, 0],
    }
    empty["props"]["title"] = empty["props"].pop("heading")
    each = fixed_spec["root"]["children"][2]["each"]
    each.pop("as")
    each["key"] = "id"
    each["source"] = {"$ref": "query.items"}
    tmpl = each["template"]
    tmpl["when"] = {
        "$fn": "or",
        "args": [
            {"$fn": "eq", "args": [{"$ref": "param.relation"}, "all"]},
            {
                "$fn": "eq",
                "args": [
                    {"$ref": "param.relation"},
                    {"$ref": "item.body.data.relation"},
                ],
            },
        ],
    }
    tmpl["children"][0]["props"]["markdown"] = {
        "$ref": "item.body.data.link_md"
    }
    tmpl["children"][1]["props"] = {
        "tone": {"$ref": "item.body.data.status_tone"},
        "text": {"$ref": "item.body.data.status_label"},
    }
    ok = VALIDATE.validate_payload(_wrap_vc(fixed_spec))
    self.assertTrue(ok.is_ok(), [d.format_line() for d in ok.diagnostics])

    # Numeric index into query array is valid.
    indexed = copy.deepcopy(fixed_spec)
    indexed["root"]["children"][0]["children"][1]["props"]["text"] = {
        "$ref": "query.items.0.id"
    }
    self.assertTrue(VALIDATE.validate_payload(indexed).is_ok())

    # Targeted single-defect mutations must each fail closed.
    def _mutate(fn: Any) -> dict[str, Any]:
      d = copy.deepcopy(fixed_spec)
      fn(d)
      return d

    mutations: list[tuple[str, Any]] = [
        ("bare_form", lambda d: d.__setitem__("form", {"draft": "hi"})),
        (
            "non_str_param_default",
            lambda d: d["params"].__setitem__("relation", {"default": 5}),
        ),
        (
            "bad_param_url",
            lambda d: d["params"].__setitem__(
                "relation", {"default": "all", "url": "yes"}
            ),
        ),
        (
            "extra_param_key",
            lambda d: d["params"].__setitem__(
                "relation", {"default": "all", "type": "string"}
            ),
        ),
        (
            "literal_when",
            lambda d: d["root"]["children"][1].__setitem__("when", True),
        ),
        (
            "literal_each_source",
            lambda d: d["root"]["children"][2]["each"].__setitem__(
                "source", []
            ),
        ),
        (
            "undeclared_query",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__("text", {"$ref": "query.missing"}),
        ),
        (
            "query_rows_subpath",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__("text", {"$ref": "query.items.rows"}),
        ),
        (
            "undeclared_param",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__("text", {"$ref": "param.missing"}),
        ),
        (
            "item_outside_each",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__("text", {"$ref": "item.id"}),
        ),
        (
            "extra_ref_key",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__("text", {"$ref": "query.items", "extra": 1}),
        ),
        (
            "extra_fn_key",
            lambda d: d["root"]["children"][0]["children"][1][
                "props"
            ].__setitem__(
                "text",
                {"$fn": "count", "args": [{"$ref": "query.items"}], "x": 1},
            ),
        ),
        (
            "markdown_content_prop",
            lambda d: d["root"]["children"][2]["each"]["template"]["children"][
                0
            ].__setitem__("props", {"content": "hello"}),
        ),
        (
            "button_imp_click",
            lambda d: d["root"]["children"].append({
                "id": "btn",
                "tag": "imp-button",
                "props": {"label": "Sync"},
                "on": {"imp-click": {"command": "queue.sync"}},
            }),
        ),
        (
            "non_imp_event",
            lambda d: d["root"]["children"].append({
                "id": "btn",
                "tag": "imp-button",
                "props": {"label": "Sync"},
                "on": {"click": {"command": "queue.sync"}},
            }),
        ),
        (
            "bad_bind_debounce",
            lambda d: d["root"]["children"][0]["children"][0][
                "bind"
            ].__setitem__("debounceMs", -1),
        ),
        (
            "bad_bind_extra",
            lambda d: d["root"]["children"][0]["children"][0][
                "bind"
            ].__setitem__("mode", "live"),
        ),
        (
            "bad_skeleton",
            lambda d: d["root"].__setitem__("skeleton", "yes"),
        ),
        (
            "bad_order_by_field",
            lambda d: d["queries"]["items"].__setitem__(
                "orderBy", {"field": "created_at", "dir": "desc"}
            ),
        ),
        (
            "bad_tags_type",
            lambda d: d["queries"]["items"].__setitem__("tags", "view_record"),
        ),
        (
            "bad_url_prop_type",
            lambda d: d["root"]["children"].append(
                {"id": "lnk", "tag": "imp-button", "props": {"href": 123}}
            ),
        ),
        (
            "missing_reads_scope",
            lambda d: d["capabilities"].__setitem__("reads", ["view_record"]),
        ),
        (
            "bad_table_filters",
            lambda d: (
                d["capabilities"]["capabilities"].append("state.read:runs"),
                d["capabilities"]["reads"].append("runs"),
                d["queries"].__setitem__(
                    "runs",
                    {
                        "kind": "table",
                        "table": "runs",
                        "limit": 10,
                        "filters": [{"op": "eq", "col": "id"}],
                    },
                ),
            ),
        ),
        (
            "bad_table_order_by",
            lambda d: (
                d["capabilities"]["capabilities"].append("state.read:runs"),
                d["capabilities"]["reads"].append("runs"),
                d["queries"].__setitem__(
                    "runs",
                    {
                        "kind": "table",
                        "table": "runs",
                        "limit": 10,
                        "orderBy": {"col": "id", "dir": "asc"},
                    },
                ),
            ),
        ),
        (
            "bad_confirm_extra",
            lambda d: (
                d["capabilities"]["capabilities"].append(
                    "plugin.action:queue.purge"
                ),
                d.__setitem__(
                    "commands",
                    [{
                        "id": "queue.purge",
                        "title": "Purge",
                        "description": "Purge item",
                        "door": "one-way",
                        "capabilities": ["plugin.action:queue.purge"],
                        "op": {"call": {"method": "queue.purge"}},
                        "confirm": {
                            "title": "Purge?",
                            "summary": "Removes item.",
                            "blast_radius": "1 item",
                        },
                    }],
                ),
            ),
        ),
        (
            "bad_call_args_binding",
            lambda d: (
                d["capabilities"]["capabilities"].append(
                    "plugin.action:queue.sync"
                ),
                d.__setitem__(
                    "commands",
                    [{
                        "id": "queue.sync",
                        "title": "Sync",
                        "description": "Sync items",
                        "door": "read",
                        "capabilities": ["plugin.action:queue.sync"],
                        "op": {
                            "call": {
                                "method": "queue.sync",
                                "args": {"rel": {"$param": "relation"}},
                            }
                        },
                    }],
                ),
            ),
        ),
        (
            "bad_call_method",
            lambda d: (
                d["capabilities"]["capabilities"].append("plugin.action:sync"),
                d.__setitem__(
                    "commands",
                    [{
                        "id": "queue.sync",
                        "title": "Sync",
                        "description": "Sync items",
                        "door": "read",
                        "capabilities": ["plugin.action:sync"],
                        "op": {"call": {"method": "sync"}},
                    }],
                ),
            ),
        ),
        (
            "template_child_disallowed_tag",
            lambda d: d["root"]["children"][2]["each"]["template"][
                "children"
            ].append({"id": "bad-f", "tag": "imp-frame"}),
        ),
    ]
    for name, fn in mutations:
      res = VALIDATE.validate_payload(_mutate(fn))
      self.assertFalse(res.is_ok(), f"expected mutation {name!r} to fail")

    # Multi-table scaffold emits direct query array refs and matching reads.
    mt = SCAFFOLD.scaffold(
        template="table-explorer",
        slug="mt-check",
        data_path="multi-table",
        source_tag="task",
        source_table="metric_samples",
    )
    mt_res = VALIDATE.validate_payload(mt)
    self.assertTrue(
        mt_res.is_ok(), [d.format_line() for d in mt_res.diagnostics]
    )
    mt_json = json.dumps(mt["spec"])
    self.assertNotIn("query.entities.rows", mt_json)
    self.assertNotIn("query.samples.rows", mt_json)
    self.assertEqual(
        set(mt["spec"]["capabilities"].get("reads", [])),
        {"task", "metric_samples"},
    )
    self.assertEqual(
        set(mt["capabilities"].get("reads", [])),
        {"task", "metric_samples"},
    )

  def test_skill_budgets_zero_network_and_cem_tag_parity(self) -> None:
    """Verifies SKILL.md budgets, references, zero network imports, and CEM tags."""
    self.assertTrue(SKILL_MD.is_file())
    raw = SKILL_MD.read_bytes()
    text = raw.decode("utf-8")
    lines = text.splitlines()
    self.assertLessEqual(len(raw), SKILL_WARN_BYTES)
    self.assertEqual(lines[0], "---")
    close_idx = lines.index("---", 1)
    fm = "\n".join(lines[1:close_idx]) + "\n"
    self.assertIn("name: construct-view\n", fm)
    m_desc = re.search(r"description:\s*>-\n((?:  .+\n)+)", fm)
    self.assertIsNotNone(m_desc)
    desc = " ".join(ln.strip() for ln in m_desc.group(1).splitlines())
    self.assertLessEqual(len(desc.encode("utf-8")), SKILL_DESC_WARN_BYTES)
    self.assertLess(len(raw), 12_000)
    self.assertIn("shell -> skeleton -> controls -> live", text)

    for ref_name in (
        "data-modeling.md",
        "grammar-and-lifecycle.md",
    ):
      ref_path = REFS_DIR / ref_name
      self.assertTrue(ref_path.is_file(), f"missing {ref_path}")
      self.assertGreater(ref_path.stat().st_size, 500)
      self.assertIn(f"references/{ref_name}", text)

    # Zero network imports and zero retired widget-route references.
    retired_route = "/" + "widget_frame"
    retired_global = "window." + "IMP_WIDGET"
    for py_file in (VALIDATE_PY, SCAFFOLD_PY):
      src = py_file.read_text(encoding="utf-8")
      for banned_mod in (
          "urllib",
          "http.client",
          "socket",
          "requests",
          "subprocess",
      ):
        self.assertIsNone(
            re.search(
                rf"(?m)^\s*(?:import|from)\s+{re.escape(banned_mod)}\b", src
            ),
            f"{py_file.name} must not import {banned_mod}",
        )
    for bundle_file in sorted(VIEWS_SKILL_DIR.rglob("*")):
      if bundle_file.is_file():
        btxt = bundle_file.read_text(encoding="utf-8")
        self.assertNotIn(retired_route, btxt, str(bundle_file))
        self.assertNotIn(retired_global, btxt, str(bundle_file))

    # KNOWN_IMP_TAGS stays in 1:1 parity with `clients/web/dist/llms.txt` when present.
    llms_txt = REPO_ROOT / "clients" / "web" / "dist" / "llms.txt"
    if llms_txt.is_file():
      cem_tags = set(
          re.findall(
              r"(?m)^-\s+`<(imp-[a-z0-9-]+)>`",
              llms_txt.read_text(encoding="utf-8"),
          )
      )
      self.assertEqual(set(VALIDATE.KNOWN_IMP_TAGS), cem_tags)


if __name__ == "__main__":
  unittest.main()
