#!/usr/bin/env python3
"""Deterministic, zero-network scaffolder for Impromptu View Classes and specs.

Generates self-validated starter bundles across seven canonical archetypes
(`kpi-dashboard`, `worklist-detail`, `feed-pulse`, `table-explorer`,
`board-kanban`, `ops-console`, `markdown-brief`) and six data-modeling paths
(`read-only`, `single-table`, `multi-table`, `view-owned`, `markdown`,
`ingested`) using only the Python 3 standard library.
"""

from __future__ import annotations

import argparse
from collections.abc import Sequence
import importlib.util
import json
import os
import pathlib
import re
import sys
import tempfile
from typing import Any

SCRIPT_DIR = pathlib.Path(os.path.abspath(__file__)).parent
VALIDATE_PY = SCRIPT_DIR / "validate_view.py"

SLUG_RE = re.compile(r"^[a-z][a-z0-9_-]{0,47}$")
IDENT_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")

TEMPLATES: dict[str, dict[str, str]] = {
    "kpi-dashboard": {
        "icon": "activity",
        "default_data_path": "read-only",
        "default_surface": "grid",
        "default_size_slot": "lg",
        "description": (
            "Three-band KPI strip, zero-based trend chart, and bounded summary"
            " table."
        ),
    },
    "worklist-detail": {
        "icon": "list",
        "default_data_path": "read-only",
        "default_surface": "split",
        "default_size_slot": "lg",
        "description": (
            "Filterable master worklist with KPI counter and synchronized"
            " detail inspector."
        ),
    },
    "feed-pulse": {
        "icon": "message-square",
        "default_data_path": "read-only",
        "default_surface": "split",
        "default_size_slot": "md",
        "description": (
            "Keyed zero-flicker activity/message feed (<imp-feed>) with search"
            " and count KPI."
        ),
    },
    "table-explorer": {
        "icon": "table",
        "default_data_path": "single-table",
        "default_surface": "pane",
        "default_size_slot": "lg",
        "description": (
            "Virtualized tabular explorer with right-aligned tabular-nums"
            " metrics and detail pane."
        ),
    },
    "board-kanban": {
        "icon": "columns",
        "default_data_path": "read-only",
        "default_surface": "pane",
        "default_size_slot": "lg",
        "description": (
            "Status-grouped Kanban board with filter bar, headline count, and"
            " empty-lane cues."
        ),
    },
    "ops-console": {
        "icon": "activity",
        "default_data_path": "read-only",
        "default_surface": "page",
        "default_size_slot": "lg",
        "description": (
            "Multi-source operational imp.view@1 view with KPI section, tabbed"
            " tables, split-detail inspector, and door-gated action bar."
        ),
    },
    "markdown-brief": {
        "icon": "file-text",
        "default_data_path": "markdown",
        "default_surface": "pane",
        "default_size_slot": "md",
        "description": (
            "Sanitized prose/runbook/lab-note brief rendered via <imp-markdown>"
            " (imp.markdown@1)."
        ),
    },
}

DATA_PATHS = (
    "read-only",
    "single-table",
    "multi-table",
    "view-owned",
    "markdown",
    "ingested",
)
FORMATS = ("view-class", "view-spec", "view-bundle")


def _load_validator() -> Any:
  """Loads sibling validate_view.py without writing bytecode files."""
  cached = sys.modules.get("views_validate_view")
  if cached is not None:
    return cached
  spec = importlib.util.spec_from_file_location(
      "views_validate_view", str(VALIDATE_PY)
  )
  if spec is None or spec.loader is None:
    raise RuntimeError(f"cannot load validator at {VALIDATE_PY}")
  mod = importlib.util.module_from_spec(spec)
  sys.modules[spec.name] = mod
  prev = sys.dont_write_bytecode
  sys.dont_write_bytecode = True
  try:
    spec.loader.exec_module(mod)
  except BaseException:
    sys.modules.pop(spec.name, None)
    raise
  finally:
    sys.dont_write_bytecode = prev
  return mod


def _title_from_slug(slug: str) -> str:
  return " ".join(
      part.capitalize() for part in re.split(r"[-_]+", slug) if part
  )


def _collection_slug(slug: str) -> str:
  base = slug.replace("-", "_")
  cand = f"{base}_entries"
  return cand[:48].rstrip("_")


def _build_source_and_ownership(
    *,
    slug: str,
    data_path: str,
    source_tag: str,
    source_table: str | None,
    markdown_path: str | None,
    store_id: str | None,
    limit: int,
    tainted: bool,
) -> tuple[
    dict[str, Any], dict[str, Any], list[str], list[str], list[dict[str, Any]]
]:
  """Returns (source_filter, data_ownership, view_caps, ui_caps, triggers)."""
  sid_extra: dict[str, Any] = {"store_id": store_id} if store_id else {}
  triggers: list[dict[str, Any]] = []

  if data_path == "read-only":
    if source_table:
      src = {
          **sid_extra,
          "read": {
              "TableQuery": {
                  "table": source_table,
                  "query": {
                      "filters": [],
                      "order_by": [{"column": "updated_at", "desc": True}],
                      "limit": limit,
                  },
              }
          },
      }
      ownership: dict[str, Any] = {
          "shared_reads": [{
              **sid_extra,
              "kind": "table",
              "table": source_table,
              "description": (
                  f"Read-only projection over table '{source_table}'"
              ),
          }],
          "ephemeral_keys": ["sort", "selected_row"],
      }
      return (
          src,
          ownership,
          [f"store.read:{source_table}"],
          ["ui.read", f"state.read:{source_table}"],
          triggers,
      )

    src = {
        **sid_extra,
        "read": {"Nodes": {"tags": [source_tag], "limit": limit}},
        "sort": {"path": "$row.updated_at", "dir": "desc"},
    }
    ownership = {
        "shared_reads": [{
            **sid_extra,
            "kind": "nodes",
            "tags": [source_tag],
            "description": (
                f"Read-only projection over '{source_tag}' Store nodes"
            ),
        }],
        "ephemeral_keys": ["sort", "selected_row"],
    }
    return (
        src,
        ownership,
        ["store.read:nodes"],
        ["ui.read", "state.read:nodes"],
        triggers,
    )

  if data_path == "single-table":
    if source_table:
      src = {
          **sid_extra,
          "read": {
              "TableQuery": {
                  "table": source_table,
                  "query": {"filters": [], "limit": limit},
              }
          },
      }
      ownership = {
          "shared_reads": [{
              **sid_extra,
              "kind": "table",
              "table": source_table,
              "description": (
                  f"Single-table projection over plugin table '{source_table}'"
              ),
          }],
          "ephemeral_keys": ["sort", "selected_row"],
      }
      return (
          src,
          ownership,
          [f"store.read:{source_table}"],
          ["ui.read", f"state.read:{source_table}"],
          triggers,
      )

    cname = _collection_slug(slug)
    src = {
        **sid_extra,
        "read": {
            "Nodes": {
                "tags": ["view_record", f"collection:{cname}"],
                "limit": limit,
            }
        },
        "sort": {"path": "$row.updated_at", "dir": "desc"},
    }
    ownership = {
        "shared_reads": [],
        "owned_data": {
            **sid_extra,
            "record_collections": [{
                "name": cname,
                "schema_version": 1,
                "max_rows": 5000,
                "description": f"Homogeneous view-owned records for '{slug}'",
                "fields": {
                    "title": {"type": "string", "required": True},
                    "status": {"type": "string", "required": True},
                    "value": {"type": "number"},
                    "notes": {"type": "string"},
                },
            }],
        },
        "ephemeral_keys": ["sort", "selected_row"],
    }
    ui_caps = ["ui.read", "state.read:view_record"]
    if not tainted:
      ui_caps.append("state.write:view_record")
    return src, ownership, ["store.read:nodes"], ui_caps, triggers

  if data_path == "view-owned":
    src = {
        **sid_extra,
        "read": {"Nodes": {"tags": [source_tag], "limit": limit}},
        "sort": {"path": "$row.updated_at", "dir": "desc"},
    }
    ownership = {
        "shared_reads": [{
            **sid_extra,
            "kind": "nodes",
            "tags": [source_tag],
            "description": (
                f"Shared '{source_tag}' nodes (never mutated by view deletion)"
            ),
        }],
        "owned_data": {
            **sid_extra,
            "annotations_enabled": True,
            "saved_filters_enabled": True,
        },
        "ephemeral_keys": ["active_filter", "selected_row"],
    }
    ui_caps = ["ui.read", "state.read:nodes"]
    if not tainted:
      ui_caps.append("state.write:view_annotation")
    return src, ownership, ["store.read:nodes"], ui_caps, triggers

  if data_path == "ingested":
    cname = _collection_slug(slug)
    src = {
        **sid_extra,
        "read": {
            "Nodes": {
                "tags": ["view_record", f"collection:{cname}"],
                "limit": limit,
            }
        },
        "sort": {"path": "$row.body.as_of_ms", "dir": "desc"},
    }
    ownership = {
        "shared_reads": [],
        "owned_data": {
            **sid_extra,
            "record_collections": [{
                "name": cname,
                "schema_version": 1,
                "max_rows": 2000,
                "description": (
                    f"Store-first ingested snapshot rows for '{slug}'"
                ),
                "fields": {
                    "title": {"type": "string", "required": True},
                    "status": {"type": "string", "required": True},
                    "value": {"type": "number"},
                    "as_of_ms": {"type": "number", "required": True},
                    "source_uri": {"type": "string", "required": True},
                },
            }],
        },
        "ephemeral_keys": ["sort", "selected_row"],
    }
    triggers.append({
        "id": f"trig_{slug.replace('-', '_')[:40]}_sync",
        "min_interval_ms": 60_000,
        "max_runs_per_day": 720,
        "max_tokens_per_run": 0,
        "keep_alive_detached": False,
    })
    return (
        src,
        ownership,
        ["store.read:nodes"],
        ["ui.read", "state.read:view_record"],
        triggers,
    )

  if data_path == "markdown":
    mpath = markdown_path or f"notes/{slug}.md"
    ownership = {
        "shared_reads": [{
            **sid_extra,
            "kind": "markdown",
            "path": mpath,
            "description": (
                f"Workspace Markdown artifact '{mpath}' (shared, never deleted"
                " by view)"
            ),
        }],
        "ephemeral_keys": ["scroll_anchor"],
    }
    src = {
        **sid_extra,
        "read": {"Nodes": {"tags": [source_tag], "limit": limit}},
    }
    return src, ownership, ["store.read:nodes"], ["ui.read"], triggers

  # multi-table / typed graph (`imp.doc@1` multi-query projection)
  tbl = source_table or "metric_samples"
  ownership = {
      "shared_reads": [
          {**sid_extra, "kind": "nodes", "tags": [source_tag]},
          {**sid_extra, "kind": "edges", "edge_kind": "derived_from"},
          {**sid_extra, "kind": "table", "table": tbl},
      ],
      "ephemeral_keys": ["sort", "selected_row"],
  }
  src = {
      **sid_extra,
      "read": {"Nodes": {"tags": [source_tag], "limit": limit}},
  }
  return (
      src,
      ownership,
      ["store.read:nodes"],
      list(
          dict.fromkeys(
              ["ui.read", f"state.read:{source_tag}", f"state.read:{tbl}"]
          )
      ),
      triggers,
  )


def _source_read_scopes(src: dict[str, Any]) -> list[str]:
  """Extracts concrete state.read scopes referenced by a StoreReadFilter."""
  read = src.get("read")
  if isinstance(read, dict):
    nodes = read.get("Nodes")
    if isinstance(nodes, dict):
      out: list[str] = []
      for k in ("tags", "any_tags"):
        for t in nodes.get(k) or []:
          if isinstance(t, str) and t.strip():
            out.append(t.strip())
      return out
    for tk in ("TableQuery", "TableGet"):
      tbl = read.get(tk)
      if isinstance(tbl, dict) and isinstance(tbl.get("table"), str):
        return [tbl["table"].strip()]
  return []


def _build_view_spec(
    *,
    template: str,
    slug: str,
    title: str,
    source_filter: dict[str, Any],
    view_caps: list[str],
    tainted: bool,
    limit: int,
    secondary_tag: str = "actor",
) -> dict[str, Any]:
  """Builds a starter imp.view@1 ViewSpec for the requested template."""
  params: dict[str, Any] = {"q": {"type": "string", "default": ""}}
  src = dict(source_filter)
  extra_sources: dict[str, Any] = {}
  actions: dict[str, Any] = {}
  extra_caps: list[str] = []
  layout = "stack"
  atoms: list[dict[str, Any]]

  if template == "kpi-dashboard":
    layout = "stack"
    src["where"] = [
        {"path": "$row.body.title", "op": "contains", "value": "$params.q"}
    ]
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "search_param": "q",
            "placeholder": f"Filter {title.lower()}",
        },
        {
            "kind": "metric_chip",
            "id": "total_kpi",
            "label": "Total Records",
            "source": "items",
            "agg": "count",
            "unit": "items",
            "explain": (
                f"Matching records in source 'items' (bounded to {limit} rows)"
            ),
            "tone": "accent",
            "empty_label": "0 items",
        },
        {
            "kind": "metric_chip",
            "id": "avg_value_kpi",
            "label": "Average Value",
            "source": "items",
            "agg": "avg",
            "value_path": "$row.body.value",
            "unit": "units",
            "explain": (
                "Arithmetic mean of body.value across non-null matching rows"
            ),
            "empty_label": "—",
        },
        {
            "kind": "chart",
            "id": "trend_chart",
            "source": "items",
            "label": f"{title} Trend",
            "unit": "units",
            "explain": (
                "Observed body.value ordered by updated_at (missing samples"
                " omitted)"
            ),
            "chart_type": "line",
            "x_path": "$row.updated_at",
            "y_path": "$row.body.value",
            "y_scale": "linear",
            "empty_label": "No observations in current window",
        },
        {
            "kind": "table",
            "id": "summary_table",
            "source": "items",
            "row_key": "$row.id",
            "columns": [
                {
                    "key": "title",
                    "label": "Item",
                    "path": "$row.body.title",
                    "empty_label": "—",
                },
                {
                    "key": "status",
                    "label": "Status",
                    "path": "$row.body.status",
                    "empty_label": "—",
                },
                {
                    "key": "value",
                    "label": "Value (units)",
                    "path": "$row.body.value",
                    "format": "compact",
                    "numeric": True,
                    "empty_label": "—",
                },
                {
                    "key": "updated",
                    "label": "Updated",
                    "path": "$row.updated_at",
                    "format": "time_pt",
                    "empty_label": "—",
                },
            ],
            "empty_label": "No matching records — adjust or clear the filter",
        },
    ]

  elif template == "worklist-detail":
    layout = "split"
    src["where"] = [
        {"path": "$row.body.title", "op": "contains", "value": "$params.q"}
    ]
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "region": "main",
            "search_param": "q",
            "placeholder": f"Filter {title.lower()}",
        },
        {
            "kind": "metric_chip",
            "id": "open_kpi",
            "region": "main",
            "label": "Matching Items",
            "source": "items",
            "agg": "count",
            "unit": "items",
            "explain": (
                "Records matching active filter in source 'items' (limit"
                f" {limit})"
            ),
            "empty_label": "0 items",
        },
        {
            "kind": "list",
            "id": "worklist",
            "region": "main",
            "source": "items",
            "row_key": "$row.id",
            "primary": "$row.body.title",
            "secondary": "$row.owner",
            "badge": "$row.body.status",
            "select_as": "selected",
            "empty_label": "No items match the current filter",
        },
        {
            "kind": "kv",
            "id": "inspector",
            "region": "detail",
            "bind": "$selected",
            "title": "Selected Item",
            "empty_label": "Select an item to inspect details",
            "fields": [
                {"label": "ID", "path": "$selected.id", "empty_label": "—"},
                {
                    "label": "Status",
                    "path": "$selected.body.status",
                    "empty_label": "—",
                },
                {
                    "label": "Owner",
                    "path": "$selected.owner",
                    "empty_label": "—",
                },
                {
                    "label": "Updated",
                    "path": "$selected.updated_at",
                    "format": "time_pt",
                    "empty_label": "—",
                },
            ],
        },
    ]

  elif template == "feed-pulse":
    layout = "stack"
    src["where"] = [
        {"path": "$row.body.body", "op": "contains", "value": "$params.q"}
    ]
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "search_param": "q",
            "placeholder": f"Filter {title.lower()}",
        },
        {
            "kind": "metric_chip",
            "id": "feed_count",
            "label": "Visible Posts",
            "source": "items",
            "agg": "count",
            "unit": "messages",
            "explain": (
                "Most recent matching entries in source 'items' (limit"
                f" {limit})"
            ),
            "tone": "accent",
            "empty_label": "0 messages",
        },
        {
            "kind": "feed",
            "id": "stream",
            "source": "items",
            "row_key": "$row.id",
            "author": "$row.owner",
            "timestamp": "$row.updated_at",
            "body": "$row.body.body",
            "empty_label": "No activity yet",
        },
    ]

  elif template == "table-explorer":
    layout = "split"
    src["where"] = [
        {"path": "$row.body.title", "op": "contains", "value": "$params.q"}
    ]
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "region": "main",
            "search_param": "q",
            "placeholder": f"Search {title.lower()}",
        },
        {
            "kind": "metric_chip",
            "id": "row_count",
            "region": "main",
            "label": "Rows",
            "source": "items",
            "agg": "count",
            "unit": "rows",
            "explain": (
                f"Loaded rows matching filter in source 'items' (limit {limit})"
            ),
            "empty_label": "0 rows",
        },
        {
            "kind": "table",
            "id": "grid_table",
            "region": "main",
            "source": "items",
            "row_key": "$row.id",
            "select_as": "selected",
            "columns": [
                {
                    "key": "title",
                    "label": "Title",
                    "path": "$row.body.title",
                    "empty_label": "—",
                },
                {
                    "key": "status",
                    "label": "Status",
                    "path": "$row.body.status",
                    "empty_label": "—",
                },
                {
                    "key": "value",
                    "label": "Value (units)",
                    "path": "$row.body.value",
                    "format": "compact",
                    "numeric": True,
                    "empty_label": "—",
                },
                {
                    "key": "updated",
                    "label": "Updated",
                    "path": "$row.updated_at",
                    "format": "time_pt",
                    "empty_label": "—",
                },
            ],
            "empty_label": "No records found",
        },
        {
            "kind": "kv",
            "id": "row_detail",
            "region": "detail",
            "bind": "$selected",
            "title": "Record Inspector",
            "empty_label": "Select a row to inspect details",
            "fields": [
                {"label": "ID", "path": "$selected.id", "empty_label": "—"},
                {
                    "label": "Title",
                    "path": "$selected.body.title",
                    "empty_label": "—",
                },
                {
                    "label": "Notes",
                    "path": "$selected.body.notes",
                    "empty_label": "—",
                },
            ],
        },
    ]

  elif template == "board-kanban":
    layout = "stack"
    src["where"] = [
        {"path": "$row.body.title", "op": "contains", "value": "$params.q"}
    ]
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "search_param": "q",
            "placeholder": f"Filter {title.lower()}",
        },
        {
            "kind": "metric_chip",
            "id": "card_count",
            "label": "Board Items",
            "source": "items",
            "agg": "count",
            "unit": "cards",
            "explain": (
                f"Cards across all lanes from source 'items' (limit {limit})"
            ),
            "empty_label": "0 cards",
        },
        {
            "kind": "board",
            "id": "lanes",
            "source": "items",
            "row_key": "$row.id",
            "lane_path": "$row.body.status",
            "lanes": [
                {"id": "todo", "label": "To Do"},
                {"id": "in_progress", "label": "In Progress", "tone": "accent"},
                {"id": "in_review", "label": "In Review", "tone": "warn"},
                {"id": "done", "label": "Done", "tone": "ok"},
            ],
            "card_title": "$row.body.title",
            "card_meta": "$row.owner",
            "empty_lane_label": "No cards in lane",
        },
    ]

  elif template == "ops-console":
    layout = "split"
    params = {
        "q": {"type": "string", "default": "", "url": True},
        "tab": {"type": "string", "default": "items", "url": True},
    }
    src["where"] = [
        {"path": "$row.body.title", "op": "contains", "value": "$params.q"}
    ]
    primary_scopes = _source_read_scopes(src)
    if primary_scopes:
      src["capability"] = f"state.read:{primary_scopes[0]}"
    sec_src: dict[str, Any] = {
        "capability": f"state.read:{secondary_tag}",
        "read": {"Nodes": {"tags": [secondary_tag], "limit": limit}},
    }
    if "store_id" in src:
      sec_src["store_id"] = src["store_id"]
    extra_sources["secondary"] = sec_src
    extra_caps = [
        f"state.read:{sc}" for sc in (*primary_scopes, secondary_tag)
    ]
    actions = {
        "inspect": {
            "label": "Inspect",
            "door": "read",
            "capability": "ui.read",
            "target": "ui.inspect",
            "args": {"id": "$selected.id"},
        }
    }
    atoms = [
        {
            "kind": "filter_bar",
            "id": "filters",
            "region": "main",
            "search_param": "q",
            "placeholder": f"Filter {title.lower()}",
        },
        {
            "kind": "section",
            "id": "overview",
            "region": "main",
            "title": "Overview",
            "open": True,
            "layout": "grid",
            "atoms": [
                {
                    "kind": "metric_chip",
                    "id": "items_kpi",
                    "label": "Primary",
                    "source": "items",
                    "agg": "count",
                    "unit": "items",
                    "explain": (
                        f"Matching primary records (bounded to {limit} rows)"
                    ),
                    "empty_label": "0",
                },
                {
                    "kind": "metric_chip",
                    "id": "secondary_kpi",
                    "label": secondary_tag.replace("_", " ").title(),
                    "source": "secondary",
                    "agg": "count",
                    "unit": "records",
                    "explain": (
                        f"Records tagged '{secondary_tag}' (bounded to {limit}"
                        " rows)"
                    ),
                    "empty_label": "0",
                },
            ],
        },
        {
            "kind": "tabs",
            "id": "bands",
            "region": "main",
            "param": "tab",
            "default_tab": "items",
            "tabs": [
                {
                    "id": "items",
                    "label": "Items",
                    "atoms": [
                        {
                            "kind": "table",
                            "id": "items_table",
                            "source": "items",
                            "row_key": "$row.id",
                            "select_as": "selected",
                            "empty_label": "No matching items",
                            "columns": [
                                {
                                    "key": "title",
                                    "label": "Title",
                                    "path": "$row.body.title",
                                    "empty_label": "—",
                                },
                                {
                                    "key": "owner",
                                    "label": "Owner",
                                    "path": "$row.owner",
                                    "empty_label": "—",
                                },
                            ],
                        }
                    ],
                },
                {
                    "id": "secondary",
                    "label": secondary_tag.replace("_", " ").title(),
                    "atoms": [
                        {
                            "kind": "table",
                            "id": "secondary_table",
                            "source": "secondary",
                            "row_key": "$row.id",
                            "select_as": "selected",
                            "empty_label": f"No {secondary_tag} records",
                            "columns": [
                                {
                                    "key": "id",
                                    "label": "ID",
                                    "path": "$row.id",
                                    "empty_label": "—",
                                },
                                {
                                    "key": "owner",
                                    "label": "Owner",
                                    "path": "$row.owner",
                                    "empty_label": "—",
                                },
                            ],
                        }
                    ],
                },
            ],
        },
        {
            "kind": "kv",
            "id": "detail",
            "region": "detail",
            "bind": "$selected",
            "title": "Selected",
            "empty_label": "Select a row to inspect",
            "fields": [
                {"label": "ID", "path": "$selected.id", "empty_label": "—"},
                {
                    "label": "Owner",
                    "path": "$selected.owner",
                    "empty_label": "—",
                },
            ],
        },
        {
            "kind": "action_bar",
            "id": "controls",
            "region": "detail",
            "label": "Controls",
            "items": [{"action_id": "inspect", "variant": "secondary"}],
        },
    ]

  else:
    # Fallback ViewSpec for `markdown-brief` when `--format view-spec` is used.
    params = {}
    atoms = [
        {
            "kind": "text",
            "id": "brief_heading",
            "variant": "heading",
            "template": title,
        },
        {
            "kind": "text",
            "id": "brief_body",
            "variant": "body",
            "template": "Concise operational summary backed by Store state.",
        },
    ]

  eff_caps = (
      ["ui.read"]
      if template == "markdown-brief"
      else list(dict.fromkeys([*view_caps, *extra_caps]))
  )
  out: dict[str, Any] = {
      "v": 1,
      "id": slug,
      "title": title,
      "layout": layout,
      "params": params,
      "actions": actions,
      "capabilities": eff_caps,
      "atoms": atoms,
  }
  if template != "markdown-brief":
    out["sources"] = {"items": src, **extra_sources}
  if tainted:
    out["tainted"] = True
  return out


def _build_multi_table_doc(
    *,
    slug: str,
    title: str,
    source_tag: str,
    source_table: str,
    store_id: str | None,
    ui_caps: list[str],
    tainted: bool,
    limit: int,
) -> dict[str, Any]:
  """Builds a multi-query imp.doc@1 UiDocument for multi-table views."""
  sid_extra: dict[str, Any] = {"storeId": store_id} if store_id else {}
  mf: dict[str, Any] = {
      "capabilities": ui_caps,
      "reads": list(dict.fromkeys([source_tag, source_table])),
  }
  if tainted:
    mf["tainted"] = True
  return {
      "schemaVersion": 1,
      "id": f"views.{slug}",
      "title": title,
      "capabilities": mf,
      "queries": {
          "entities": {
              "kind": "nodes",
              "tags": [source_tag],
              "limit": limit,
              **sid_extra,
          },
          "samples": {
              "kind": "table",
              "table": source_table,
              "orderBy": [{"col": "updated_at", "dir": "desc"}],
              "limit": limit,
              **sid_extra,
          },
      },
      "params": {"q": {"default": "", "url": True}},
      "root": {
          "id": "root",
          "tag": "imp-stack",
          "props": {"gap": "md"},
          "children": [
              {
                  "id": "filter",
                  "tag": "imp-filter-box",
                  "props": {"placeholder": f"Filter {title.lower()}"},
                  "bind": {"scope": "param", "key": "q", "debounceMs": 120},
              },
              {
                  "id": "kpi_entities",
                  "tag": "imp-kpi",
                  "props": {
                      "label": "Entities",
                      "unit": "nodes",
                      "value": {
                          "$fn": "count",
                          "args": [{"$ref": "query.entities"}],
                      },
                  },
              },
              {
                  "id": "samples_table",
                  "tag": "imp-table",
                  "props": {
                      "row-key": "id",
                      "empty-label": f"No rows in {source_table}",
                      "rows": {"$ref": "query.samples"},
                  },
              },
          ],
      },
  }


def scaffold(
    *,
    template: str,
    slug: str,
    title: str | None = None,
    description: str | None = None,
    data_path: str | None = None,
    output_format: str = "view-class",
    surface: str | None = None,
    ring: str = "ring3a",
    source_tag: str = "task",
    source_table: str | None = None,
    markdown_path: str | None = None,
    store_id: str | None = None,
    limit: int = 100,
    workbench_id: str = "default",
) -> dict[str, Any]:
  """Builds and self-validates a ViewSpec, ViewClass, or ViewBundle payload."""
  if template not in TEMPLATES:
    raise ValueError(
        f"unknown template '{template}'; choose from {sorted(TEMPLATES)}"
    )
  if not SLUG_RE.fullmatch(slug):
    raise ValueError(
        f"invalid slug '{slug}'; must match ^[a-z][a-z0-9_-]{{0,47}}$"
    )
  if output_format not in FORMATS:
    raise ValueError(f"invalid format '{output_format}'; choose from {FORMATS}")
  if ring not in ("ring3a", "ring3b"):
    raise ValueError(f"invalid ring '{ring}'; choose 'ring3a' or 'ring3b'")
  if not IDENT_RE.fullmatch(source_tag):
    raise ValueError(f"invalid source_tag '{source_tag}'")
  if source_table is not None and not IDENT_RE.fullmatch(source_table):
    raise ValueError(f"invalid source_table '{source_table}'")
  if store_id is not None and not IDENT_RE.fullmatch(store_id):
    raise ValueError(f"invalid store_id '{store_id}'")
  if not (1 <= limit <= 500):
    raise ValueError(f"limit {limit} must be between 1 and 500")

  meta = TEMPLATES[template]
  resolved_title = (title or _title_from_slug(slug)).strip()
  resolved_desc = (description or meta["description"]).strip()
  resolved_dp = data_path or meta["default_data_path"]
  if resolved_dp not in DATA_PATHS:
    raise ValueError(
        f"invalid data_path '{resolved_dp}'; choose from {DATA_PATHS}"
    )
  if (
      ring == "ring3b"
      and resolved_dp in ("single-table", "view-owned", "ingested")
      and not source_table
  ):
    raise ValueError(
        "ring3b views are strictly read-only and cannot use view-owned"
        f" data_path '{resolved_dp}'"
    )
  if output_format == "view-spec" and resolved_dp == "multi-table":
    raise ValueError(
        "data_path 'multi-table' generates an imp.doc@1 ViewClass; use --format"
        " view-class or view-bundle"
    )

  validator = _load_validator()
  tainted = ring == "ring3b"
  resolved_surface = surface or meta["default_surface"]
  if resolved_surface not in validator.VIEW_SURFACES:
    raise ValueError(f"invalid surface '{resolved_surface}'")

  src_filter, ownership, view_caps, ui_caps, triggers = (
      _build_source_and_ownership(
          slug=slug,
          data_path=resolved_dp,
          source_tag=source_tag,
          source_table=source_table,
          markdown_path=markdown_path,
          store_id=store_id,
          limit=limit,
          tainted=tainted,
      )
  )

  secondary_tag = "actor" if source_tag != "actor" else "task"
  if template == "ops-console" and resolved_dp not in (
      "markdown",
      "multi-table",
  ):
    sec_cap = f"state.read:{secondary_tag}"
    if sec_cap not in ui_caps:
      ui_caps = [*ui_caps, sec_cap]
    sec_ref: dict[str, Any] = {"kind": "nodes", "tags": [secondary_tag]}
    if store_id:
      sec_ref["store_id"] = store_id
    ownership["shared_reads"] = [*ownership["shared_reads"], sec_ref]

  if output_format == "view-spec":
    payload = _build_view_spec(
        template=template,
        slug=slug,
        title=resolved_title,
        source_filter=src_filter,
        view_caps=view_caps,
        tainted=tainted,
        limit=limit,
        secondary_tag=secondary_tag,
    )
    res = validator.validate_payload(payload, kind="view-spec", tainted=tainted)
    if not res.is_ok(strict_warnings=True):
      msgs = "; ".join(
          d.format_line() for d in (*res.diagnostics, *res.warnings)
      )
      raise RuntimeError(f"scaffolded ViewSpec failed self-validation: {msgs}")
    return payload

  if template == "markdown-brief" or resolved_dp == "markdown":
    paradigm = "imp.markdown@1"
    mpath = markdown_path or f"notes/{slug}.md"
    spec: dict[str, Any] = {
        "v": 1,
        "path": mpath,
        "title": resolved_title,
        "empty_label": "Document is empty",
    }
    params_schema: dict[str, Any] = {}
  elif resolved_dp == "multi-table":
    paradigm = "imp.doc@1"
    spec = _build_multi_table_doc(
        slug=slug,
        title=resolved_title,
        source_tag=source_tag,
        source_table=source_table or "metric_samples",
        store_id=store_id,
        ui_caps=ui_caps,
        tainted=tainted,
        limit=limit,
    )
    params_schema = {"q": {"type": "string", "default": "", "url": True}}
  else:
    paradigm = "imp.view@1"
    spec = _build_view_spec(
        template=template,
        slug=slug,
        title=resolved_title,
        source_filter=src_filter,
        view_caps=view_caps,
        tainted=tainted,
        limit=limit,
        secondary_tag=secondary_tag,
    )
    params_schema = {"q": {"type": "string", "default": "", "url": True}}
    if template == "ops-console":
      params_schema["tab"] = {"type": "string", "default": "items", "url": True}

  supported = ["inline", "split", "pane", "grid", "page"]
  if resolved_surface not in supported:
    supported.append(resolved_surface)

  cap_manifest: dict[str, Any] = {"capabilities": ui_caps}
  if resolved_dp == "multi-table":
    cap_manifest["reads"] = list(
        dict.fromkeys([source_tag, source_table or "metric_samples"])
    )
  if tainted:
    cap_manifest["tainted"] = True

  view_class: dict[str, Any] = {
      "kind": "view_class",
      "id": f"vc_{slug}",
      "slug": slug,
      "title": resolved_title,
      "description": resolved_desc,
      "icon": meta["icon"],
      "origin": "workspace_repo" if ring == "ring3b" else "user",
      "paradigm": paradigm,
      "class_version": 1,
      "lkg_version": 1,
      "spec": spec,
      "spec_sha256": validator.canonical_spec_sha256(spec),
      "params_schema": params_schema,
      "capabilities": cap_manifest,
      "data_ownership": ownership,
      "supported_surfaces": supported,
      "default_size_slot": meta["default_size_slot"],
      "ring": ring,
      "trust": "sandboxed",
      "tainted": tainted,
      "lifecycle": "active",
  }
  if paradigm == "imp.view@1" and ring == "ring3a":
    view_class["disk_mirror_path"] = f"widgets/{slug}.view.json"

  if output_format == "view-class":
    res = validator.validate_payload(
        view_class, kind="view-class", tainted=tainted
    )
    if not res.is_ok(strict_warnings=True):
      msgs = "; ".join(
          d.format_line() for d in (*res.diagnostics, *res.warnings)
      )
      raise RuntimeError(f"scaffolded ViewClass failed self-validation: {msgs}")
    return view_class

  placement: dict[str, Any] = {
      "workbench_id": workbench_id,
      "order": 0,
      "size_slot": meta["default_size_slot"],
      "pinned": False,
  }
  if resolved_surface == "grid":
    placement["grid"] = {"col_span": 2, "row_span": 1}
  elif resolved_surface == "split":
    placement["split_ratio"] = 0.6
  elif resolved_surface == "page":
    page_key = slug[:30].rstrip("_-") or "view"
    placement["page_slug"] = f"v_{page_key}"
    placement["page_nav"] = "none"

  instance: dict[str, Any] = {
      "kind": "view_instance",
      "id": f"vi_{slug.replace('-', '_')}_1",
      "class_id": view_class["id"],
      "upgrade_policy": "follow_latest",
      "surface": resolved_surface,
      "placement": placement,
      "param_values": {"q": ""} if "q" in params_schema else {},
      "filter_state": {},
      "lifecycle": "active",
  }
  bundle: dict[str, Any] = {
      "v": 1,
      "view_class": view_class,
      "instances": [instance],
  }
  if triggers:
    bundle["triggers"] = triggers
  res = validator.validate_payload(bundle, kind="view-bundle", tainted=tainted)
  if not res.is_ok(strict_warnings=True):
    msgs = "; ".join(d.format_line() for d in (*res.diagnostics, *res.warnings))
    raise RuntimeError(f"scaffolded ViewBundle failed self-validation: {msgs}")
  return bundle


def _write_atomic(dest: pathlib.Path, content: str, *, force: bool) -> None:
  """Atomically writes UTF-8 text to dest, refusing symlinks and clobbers."""
  if dest.is_symlink():
    raise ValueError(f"refusing to write through symlink: {dest}")
  if dest.exists() and not force:
    raise FileExistsError(
        f"output file already exists (pass --force to overwrite): {dest}"
    )
  dest.parent.mkdir(parents=True, exist_ok=True)
  fd, tmp_name = tempfile.mkstemp(prefix=f".{dest.name}.", dir=str(dest.parent))
  try:
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
      fh.write(content)
    os.replace(tmp_name, dest)
  except BaseException:
    try:
      os.unlink(tmp_name)
    except OSError:
      pass
    raise


def main(argv: Sequence[str] | None = None) -> int:
  """CLI entry point; returns 0 on success and non-zero on failure."""
  parser = argparse.ArgumentParser(
      description=(
          "Deterministically scaffold validated Impromptu View Classes,"
          " ViewSpecs, and ViewBundles."
      )
  )
  parser.add_argument(
      "--list-templates",
      action="store_true",
      help="List available starter templates and exit.",
  )
  parser.add_argument(
      "--template", choices=tuple(TEMPLATES), help="Starter template name."
  )
  parser.add_argument(
      "--slug", help="View Class slug (^[a-z][a-z0-9_-]{0,47}$)."
  )
  parser.add_argument(
      "--title", help="Human-readable view title (defaults from --slug)."
  )
  parser.add_argument("--description", help="One-line View Class description.")
  parser.add_argument(
      "--data-path",
      choices=DATA_PATHS,
      help="Data-modeling path (defaults to template's recommended path).",
  )
  parser.add_argument(
      "--format",
      dest="output_format",
      choices=FORMATS,
      default="view-class",
      help="Output artifact shape (default: view-class).",
  )
  parser.add_argument(
      "--surface",
      choices=("inline", "split", "pane", "grid", "page", "glance"),
      help="Initial ViewInstance surface (for --format view-bundle).",
  )
  parser.add_argument(
      "--ring",
      choices=("ring3a", "ring3b"),
      default="ring3a",
      help="Target trust ring (ring3a user/config or ring3b strict read-only).",
  )
  parser.add_argument(
      "--source-tag",
      default="task",
      help="Store node tag for node projections (default: task).",
  )
  parser.add_argument(
      "--source-table", help="Optional Store table name for table projections."
  )
  parser.add_argument(
      "--markdown-path",
      help="Confined relative '*.md' path for markdown views.",
  )
  parser.add_argument(
      "--store-id", help="Optional multi-store target identifier."
  )
  parser.add_argument(
      "--limit",
      type=int,
      default=100,
      help="Bounded query row limit (1..=500, default: 100).",
  )
  parser.add_argument(
      "--out",
      default="-",
      help="Destination JSON file path or '-' for stdout (default: -).",
  )
  parser.add_argument(
      "--force", action="store_true", help="Overwrite existing --out file."
  )
  parser.add_argument(
      "--json",
      action="store_true",
      dest="json_out",
      help="Emit JSON metadata when listing templates.",
  )
  args = parser.parse_args(list(argv) if argv is not None else None)

  if args.list_templates:
    if args.json_out:
      print(json.dumps(TEMPLATES, indent=2))
    else:
      for name, meta in TEMPLATES.items():
        print(
            f"{name:16s}  data={meta['default_data_path']:12s} "
            f" surface={meta['default_surface']:6s}  {meta['description']}"
        )
    return 0

  if not args.template or not args.slug:
    parser.error(
        "--template and --slug are required unless --list-templates is passed"
    )

  try:
    payload = scaffold(
        template=args.template,
        slug=args.slug,
        title=args.title,
        description=args.description,
        data_path=args.data_path,
        output_format=args.output_format,
        surface=args.surface,
        ring=args.ring,
        source_tag=args.source_tag,
        source_table=args.source_table,
        markdown_path=args.markdown_path,
        store_id=args.store_id,
        limit=args.limit,
    )
    rendered = json.dumps(payload, indent=2, ensure_ascii=False) + "\n"
    if args.out == "-":
      sys.stdout.write(rendered)
    else:
      _write_atomic(pathlib.Path(args.out), rendered, force=args.force)
      if args.json_out:
        print(
            json.dumps({
                "ok": True,
                "out": args.out,
                "format": args.output_format,
                "slug": args.slug,
            })
        )
  except (ValueError, FileExistsError, OSError, RuntimeError) as exc:
    print(f"error: {exc}", file=sys.stderr)
    return 1
  return 0


if __name__ == "__main__":
  sys.exit(main())
