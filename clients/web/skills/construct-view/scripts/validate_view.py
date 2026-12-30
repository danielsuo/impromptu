#!/usr/bin/env python3
"""Deterministic, zero-network validator for Impromptu Views specs and plans.

Audits `imp.view@1` (`ViewSpec`), `imp.doc@1` (`UiDocument`), `imp.markdown@1`,
`imp.frame@1`, `ViewClass` / `ViewBundle` definitions (including 3-class
`data_ownership`, trust-ring/taint read-only clamping, multi-store scoping,
instance placements, and cyclic `link_bindings`), dashboard UX lint rules, and
3-phase `ClassDeletionPlan` / deletion requests using only the Python 3
standard library, without network access or ambient Store/filesystem mutation.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping, Sequence
import dataclasses
import hashlib
import json
import math
import pathlib
import re
import sys
from typing import Any

# Canonical limits (`clients/web/src/{surface_verify,view_compiler,mvp_pages}.rs`).

MAX_VIEW_SPEC_BYTES = 32 * 1024
MAX_VIEW_ATOMS = 64
MAX_VIEW_DEPTH = 5
MAX_VIEW_SOURCES = 8
MAX_VIEW_TABS = 8
MAX_ACTION_BAR_ITEMS = 12
MAX_SECTION_COLUMNS = 6
MAX_WIDGET_SOURCE_BYTES = 64 * 1024
MAX_QUERY_LIMIT = 500
MAX_SNAPSHOT_READS = 16
MIN_RPC_POLL_MS = 1_000
MAX_RPC_POLL_MS = 3_600_000
MAX_OWNED_COLLECTION_ROWS = 5_000

MAX_KPIS_PER_STRIP = 6
MAX_CHART_SERIES = 7
MAX_BOARD_LANES = 8
MAX_PRIMARY_REGIONS_WARN = 5
MAX_DESKTOP_ROW_HEIGHT_PX = 40
MAX_MOBILE_ROW_HEIGHT_PX = 56
MAX_BADGE_HEIGHT_PX = 24
MIN_MOBILE_CONTENT_RATIO = 0.65
MIN_DESKTOP_CONTENT_RATIO = 0.75
MIN_FONT_SIZE_PX = 11
MAX_FILTER_BARS_PER_REGION = 1
MAX_FILTERS_PER_BAR_WARN = 4
MAX_LIST_ROW_ACTIONS = 2
MAX_FEED_CHIPS_WARN = 3
MAX_TOOLBARS_PER_CONTAINER = 1
MAX_SECTION_NESTING_DEPTH = 2
KICKER_CLASS_RE = re.compile(
    r"(?:^|[\s_-])(?:kicker|eyebrow)(?:$|[\s_-])", re.IGNORECASE
)
RAW_FONT_SIZE_RE = re.compile(
    r"(?<![-\w])font-size\s*:\s*([0-9]*\.?[0-9]+)(px|rem|pt)\b", re.IGNORECASE
)

UI_DOCUMENT_SCHEMA_VERSION = 1
MAX_DOC_ID_LEN = 96
MAX_NODE_ID_LEN = 64
MAX_BINDING_DEPTH = 3
MAX_BINDING_ARGS = 16
MAX_BINDING_SEGMENTS = 8
MAX_KEY_SEGMENTS = 4
MAX_PAGE_ID_LEN = 32

MOUNT_MODES: dict[str, dict[str, Any]] = {
    "inline": {
        "max_bytes": 32_768,
        "max_nodes": 64,
        "max_depth": 8,
        "max_queries": 4,
        "denied_tags": frozenset({
            "imp-shell",
            "imp-pane",
            "imp-split",
            "imp-grid",
            "imp-frame",
            "imp-confirm-gate",
        }),
    },
    "widget": {
        "max_bytes": 98_304,
        "max_nodes": 256,
        "max_depth": 12,
        "max_queries": 12,
        "denied_tags": frozenset({
            "imp-shell",
            "imp-pane",
            "imp-frame",
            "imp-confirm-gate",
        }),
    },
    "layout": {
        "max_bytes": 262_144,
        "max_nodes": 1024,
        "max_depth": 16,
        "max_queries": 24,
        "denied_tags": frozenset({"imp-frame", "imp-confirm-gate"}),
    },
}

# Canonical 56 Light-DOM `<imp-*>` custom elements (`clients/web/dist/llms.txt`).
KNOWN_IMP_TAGS = frozenset({
    "imp-avatar",
    "imp-badge",
    "imp-button",
    "imp-callout",
    "imp-canvas-annotator",
    "imp-checkbox",
    "imp-chip",
    "imp-code-block",
    "imp-composer",
    "imp-confirm-gate",
    "imp-decision-card",
    "imp-dialog",
    "imp-diff-view",
    "imp-drawer",
    "imp-error-boundary",
    "imp-feed",
    "imp-field",
    "imp-filter-box",
    "imp-form",
    "imp-frame",
    "imp-grid",
    "imp-icon",
    "imp-input",
    "imp-kbd",
    "imp-kpi",
    "imp-list",
    "imp-markdown",
    "imp-menu",
    "imp-message",
    "imp-meter",
    "imp-nav-stack",
    "imp-omnibox",
    "imp-pane",
    "imp-plot",
    "imp-popover",
    "imp-progress",
    "imp-row",
    "imp-scroll",
    "imp-section",
    "imp-select",
    "imp-sheet",
    "imp-shell",
    "imp-skeleton",
    "imp-sparkline",
    "imp-spinner",
    "imp-split",
    "imp-stack",
    "imp-state-card",
    "imp-statusbar",
    "imp-switch",
    "imp-table",
    "imp-tabs",
    "imp-textarea",
    "imp-toast",
    "imp-toolbar",
    "imp-tooltip",
})

PROTO_SEGMENTS = frozenset({"__proto__", "prototype", "constructor"})
IDENT_RE = re.compile(r"^[A-Za-z0-9_-]{1,64}$")
PLUGIN_IDENT_RE = re.compile(r"^[A-Za-z0-9_-]{1,128}$")
SLUG_RE = re.compile(r"^[a-z][a-z0-9_-]{0,47}$")
PAGE_ID_RE = re.compile(r"^[a-z][a-z0-9_-]{0,31}$")
NODE_ID_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_-]{0,63}$")
PROP_KEY_RE = re.compile(r"^[A-Za-z][A-Za-z0-9_-]*$")
IMP_TAG_RE = re.compile(r"^imp-[a-z][a-z0-9-]*$")
CAP_SCOPE_RE = re.compile(r"^[A-Za-z0-9_.:/-]{1,128}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
HEX_COLOR_RE = re.compile(
    r"(?<![A-Za-z0-9_])#(?:[0-9A-Fa-f]{3}|[0-9A-Fa-f]{4}"
    r"|[0-9A-Fa-f]{6}|[0-9A-Fa-f]{8})(?![A-Za-z0-9_])"
)
CSS_COLOR_FN_RE = re.compile(
    r"(?<![A-Za-z0-9_-])(?:rgba?|hsla?|oklch|oklab)\s*\(", re.IGNORECASE
)

DENIED_CAP_PREFIXES = (
    "shell",
    "agent.spawn",
    "bash",
    "sh",
    "exec",
    "fs.write",
    "web.fetch",
)
UI_BARE_CAPS = frozenset({
    "ui.read",
    "ui.navigate",
    "ui.select",
    "ui.layout",
    "ui.clipboard",
    "state.read",
    "state.write",
    "plugin.action",
    "agent.spawn",
    "shell",
})
FORBIDDEN_SANDBOX_CAPS = frozenset({"agent.spawn", "shell", "plugin.action"})
DISALLOWED_CMD_CAPS = frozenset({
    "ui.layout",
    "ui.clipboard",
    "plugin.action",
    "agent.spawn",
    "shell",
})
BINDING_SCOPES = frozenset({
    "query",
    "node",
    "item",
    "form",
    "param",
    "local",
    "args",
    "event",
    "sync",
})
BINDING_FNS = frozenset({
    "eq",
    "ne",
    "gt",
    "gte",
    "lt",
    "lte",
    "in",
    "and",
    "or",
    "not",
    "if",
    "coalesce",
    "count",
    "get",
})
DISALLOWED_PROP_KEYS = frozenset({
    "innerhtml",
    "outerhtml",
    "srcdoc",
    "srcset",
    "style",
    "sandbox",
    "is",
    "dataset",
    "classlist",
    "attributes",
    "children",
    "childnodes",
    "part",
    "shadowroot",
    "ownerdocument",
    "parentnode",
    "parentelement",
    "data-pane-id",
    "data-tainted",
    "data-node-id",
    "data-slot",
    "data-skeleton",
    "data-safe-work-rect",
    "data-focus-layer",
})

SHELL_RESERVED_PAGES = frozenset({
    "settings",
    "default",
    "omnibox",
    "feedback",
    "back",
    "thread",
    "empty",
})
PROTECTED_DOMAIN_KINDS = frozenset({
    "task",
    "message",
    "actor",
    "knowledge",
    "review",
    "feedback",
    "workbench",
    "workspace",
    "view_class",
    "view_revision",
    "view_instance",
    "view_deletion_journal",
    "ui_construction",
})

VIEW_LAYOUTS = frozenset({"stack", "grid", "split"})
VIEW_REGIONS = frozenset({"nav", "main", "detail"})
FILTER_OPS = frozenset({"eq", "neq", "in", "contains"})
SORT_DIRS = frozenset({"asc", "desc"})
PARAM_TYPES = frozenset({"string", "number", "boolean", "string_list"})
VIEW_DOORS = frozenset({"read", "two_way", "one_way"})
DOC_DOORS = frozenset({"read", "two-way", "one-way"})
VALUE_FORMATS = frozenset({"compact", "duration", "time_pt", "pct"})
NUMERIC_FORMATS = frozenset({"compact", "duration", "pct"})
METRIC_AGGS = frozenset({"count", "sum", "avg", "min", "max", "pct"})
TEXT_VARIANTS = frozenset({"heading", "body", "muted", "banner"})
CHART_TYPES = frozenset({"line", "area", "bar"})
ANTIPATTERN_CHART_TYPES = frozenset({
    "pie",
    "donut",
    "doughnut",
    "radar",
    "spider",
    "gauge",
    "speedometer",
    "3d",
})
CHART_Y_SCALES = frozenset({"linear", "log"})
PARADIGMS = frozenset(
    {"imp.view@1", "imp.doc@1", "imp.frame@1", "imp.markdown@1"}
)
CLASS_ORIGINS = frozenset({"builtin", "plugin", "user", "workspace_repo"})
TRUST_RINGS = frozenset({"ring1a", "ring1b", "ring2", "ring3a", "ring3b"})
FIRST_PARTY_RINGS = frozenset({"ring1a", "ring1b"})
VIEW_SURFACES = frozenset({"inline", "split", "pane", "grid", "page", "glance"})
SIZE_SLOTS = frozenset({"sm", "md", "lg"})
WORKBENCH_SCOPES = frozenset({"personal", "shared"})
CLASS_LIFECYCLES = frozenset({"active", "deprecated", "trashed", "deleted"})
INSTANCE_LIFECYCLES = frozenset(
    {"constructing", "active", "soft_closed", "closed"}
)
INSTANCE_POLICIES = frozenset(
    {"block_if_active", "detach_snapshot", "cascade_remove"}
)
DATA_POLICIES = frozenset(
    {"retain", "export_then_purge", "trash_then_purge", "purge_now"}
)
UI_TABLE_FILTER_OPS = frozenset({
    "eq",
    "ne",
    "lt",
    "lte",
    "gt",
    "gte",
    "like",
    "in",
    "is_null",
    "is_not_null",
})


@dataclasses.dataclass(frozen=True)
class Diagnostic:
  """Single actionable validation diagnostic or warning."""

  path: str
  code: str
  message: str
  hint: str | None = None
  severity: str = "error"

  def to_dict(self) -> dict[str, Any]:
    """Serializes this object into a JSON-compatible dictionary."""
    out: dict[str, Any] = {
        "path": self.path,
        "code": self.code,
        "message": self.message,
        "severity": self.severity,
    }
    if self.hint:
      out["hint"] = self.hint
    return out

  def format_line(self) -> str:
    """Formats this diagnostic as a concise human-readable line."""
    tag = "ERROR" if self.severity == "error" else "WARN"
    base = f"[{tag}] {self.path} ({self.code}): {self.message}"
    return f"{base} [hint: {self.hint}]" if self.hint else base


@dataclasses.dataclass(frozen=True)
class ValidationResult:
  """Aggregated validation errors, warnings, and summary metadata."""

  kind: str
  diagnostics: tuple[Diagnostic, ...]
  warnings: tuple[Diagnostic, ...]
  summary: dict[str, Any]

  def is_ok(self, *, strict_warnings: bool = False) -> bool:
    """Returns True when validation produced zero blocking findings."""
    if self.diagnostics:
      return False
    return not (strict_warnings and self.warnings)

  def to_dict(self, *, strict_warnings: bool = False) -> dict[str, Any]:
    """Serializes this object into a JSON-compatible dictionary."""
    return {
        "ok": self.is_ok(strict_warnings=strict_warnings),
        "kind": self.kind,
        "diagnostics": [d.to_dict() for d in self.diagnostics],
        "warnings": [w.to_dict() for w in self.warnings],
        "summary": self.summary,
    }


class _Collector:
  """Accumulates error and warning diagnostics during a validation pass."""

  def __init__(self) -> None:
    self.errors: list[Diagnostic] = []
    self.warnings: list[Diagnostic] = []

  def err(
      self, path: str, code: str, message: str, hint: str | None = None
  ) -> None:
    self.errors.append(Diagnostic(path, code, message, hint, "error"))

  def warn(
      self, path: str, code: str, message: str, hint: str | None = None
  ) -> None:
    self.warnings.append(Diagnostic(path, code, message, hint, "warning"))


# --- Shared helper predicates ---


def canonical_spec_sha256(spec: Mapping[str, Any]) -> str:
  """Computes deterministic SHA-256 hex digest of a spec mapping."""
  encoded = json.dumps(
      spec, sort_keys=True, separators=(",", ":"), ensure_ascii=False
  ).encode("utf-8")
  return hashlib.sha256(encoded).hexdigest()


def _is_bool(val: Any) -> bool:
  return isinstance(val, bool)


def _is_true(val: Any) -> bool:
  return isinstance(val, bool) and val


def _is_int(val: Any) -> bool:
  return isinstance(val, int) and not isinstance(val, bool)


def _is_finite_num(val: Any) -> bool:
  return (
      isinstance(val, (int, float))
      and not isinstance(val, bool)
      and math.isfinite(val)
  )


def _is_non_empty_str(val: Any) -> bool:
  return isinstance(val, str) and bool(val.strip())


def _is_ident(val: Any) -> bool:
  return (
      isinstance(val, str)
      and val not in PROTO_SEGMENTS
      and bool(IDENT_RE.fullmatch(val))
  )


def _is_plugin_ident(val: Any) -> bool:
  return (
      isinstance(val, str)
      and val not in PROTO_SEGMENTS
      and bool(PLUGIN_IDENT_RE.fullmatch(val))
  )


def _is_confined_rel_path(
    raw: Any, *, suffix: str | None = None, allow_dir: bool = False
) -> bool:
  """Checks that a path is a clean, confined relative POSIX path."""
  if not isinstance(raw, str):
    return False
  s = raw.strip()
  if not s or s.startswith(("/", "\\", "~")) or "\\" in s or ":" in s:
    return False
  if suffix and not s.endswith(suffix):
    return False
  if not allow_dir and s.endswith("/"):
    return False
  parts = [p for p in s.split("/") if p]
  if not parts:
    return False
  return all(
      p not in (".", "..")
      and p not in PROTO_SEGMENTS
      and all(0x20 < ord(ch) < 0x7F for ch in p)
      for p in parts
  )


def _check_exact_keys(
    obj: Mapping[str, Any],
    allowed: frozenset[str],
    path: str,
    col: _Collector,
    *,
    required: frozenset[str] = frozenset(),
) -> None:
  """Checks required fields, rejects prototype keys, and flags unknown keys."""
  for req in sorted(required):
    if req not in obj:
      col.err(
          f"{path}.{req}", "missing_field", f"required field '{req}' is missing"
      )
  for key in obj:
    if key in PROTO_SEGMENTS:
      col.err(
          f"{path}.{key}", "E_PROTO_KEY", f"prototype key '{key}' is forbidden"
      )
    elif key not in allowed:
      col.err(
          f"{path}.{key}",
          "unknown_field",
          f"unknown field '{key}'",
          f"Allowed fields: {', '.join(sorted(allowed))}.",
      )


def _require_str(
    obj: Mapping[str, Any],
    key: str,
    path: str,
    col: _Collector,
    *,
    code: str = "empty_field",
    hint: str | None = None,
) -> str:
  """Requires a non-empty string field and records a diagnostic otherwise."""
  val = obj.get(key)
  if not isinstance(val, str) or not val.strip():
    col.err(f"{path}.{key}", code, f"'{key}' must be a non-empty string", hint)
    return ""
  return val


def _is_valid_ui_capability(cap: str) -> bool:
  """Validates a canonical v2 UI capability string."""
  if cap in UI_BARE_CAPS:
    return True
  if ":" not in cap:
    return False
  base, scope = cap.split(":", 1)
  if base not in ("state.read", "state.write", "plugin.action"):
    return False
  return (
      bool(CAP_SCOPE_RE.fullmatch(scope))
      and ".." not in scope
      and not any(seg in PROTO_SEGMENTS for seg in re.split(r"[./:]", scope))
  )


def _is_taint_safe_ui_capability(cap: str) -> bool:
  return cap in ("ui.read", "state.read") or (
      cap.startswith("state.read:")
      and not cap.endswith(":*")
      and _is_valid_ui_capability(cap)
  )


def _is_read_only_view_capability(cap: str) -> bool:
  c = cap.strip()
  if c.endswith(":*"):
    return False
  return (
      _is_taint_safe_ui_capability(c)
      or c in ("store.read", "api.read", "ui.select", "ui.filter")
      or c.startswith(("store.read:", "api.read:"))
  )


def _matches_denied_prefix(raw: str) -> bool:
  return any(
      raw == p or raw.startswith((f"{p}.", f"{p}:", f"{p}/"))
      for p in DENIED_CAP_PREFIXES
  )


def _is_denied_surface_capability(cap: str) -> bool:
  """Returns True when a capability is forbidden on View surfaces."""
  c = cap.strip().lower()
  if (
      not c
      or _matches_denied_prefix(c)
      or c == "plugin.action"
      or c.endswith(":*")
  ):
    return True
  if c.startswith("tools.call:"):
    return _matches_denied_prefix(c.split(":", 1)[1])
  return False


def _is_safe_binding_path(raw: str) -> bool:
  """Validates a safe dotted ViewSpec binding path."""
  s = raw.strip()
  if s == "$selected":
    return True
  if not s.startswith(
      ("$row.", "$overlay.", "$params.", "$selected.", "$arg.", "$prev.")
  ):
    return False
  body = s[1:]
  if not body or body.endswith(".") or ".." in body:
    return False
  if any(seg in PROTO_SEGMENTS for seg in body.split(".")):
    return False
  return all(ch.isalnum() or ch in "_.-" for ch in body)


def _check_binding_path(
    raw: Any,
    path: str,
    col: _Collector,
    *,
    params: Mapping[str, Any] | None = None,
) -> None:
  """Validates a binding path and checks referenced param existence."""
  if not isinstance(raw, str) or not _is_safe_binding_path(raw):
    col.err(
        path,
        "invalid_binding_path",
        f"binding path {raw!r} must be a safe dotted"
        " $row/$params/$selected/$arg/$prev path",
        "Example: '$row.body.status' or '$selected.id' (no prototype keys or JS"
        " expressions).",
    )
    return
  if params is not None and raw.startswith("$params."):
    pkey = raw.split(".", 2)[1]
    if pkey not in params:
      col.err(
          path,
          "unknown_param",
          f"binding references undeclared param '{pkey}'",
          "Declare the parameter in $.params first.",
      )


def _scan_text_safety(
    text: str,
    path: str,
    col: _Collector,
    *,
    forbid_external_urls: bool,
    check_colors: bool = True,
) -> None:
  """Scans strings for forbidden URLs, markup, !important, and raw colors."""
  low = text.lower()
  checks: list[tuple[str, str, str]] = [
      ("javascript:", "forbidden_url", "javascript: URLs are forbidden"),
      ("data:text/html", "forbidden_url", "data:text/html URLs are forbidden"),
      ("<script", "forbidden_html", "raw <script> markup is forbidden"),
      ("onerror=", "forbidden_html", "inline event handlers are forbidden"),
      ("onload=", "forbidden_html", "inline event handlers are forbidden"),
      ("onclick=", "forbidden_html", "inline event handlers are forbidden"),
      ("!important", "forbidden_css", "!important overrides are forbidden"),
  ]
  if forbid_external_urls:
    checks.extend([
        (
            "http://",
            "forbidden_url",
            "external http:// URLs are forbidden in ViewSpec",
        ),
        (
            "https://",
            "forbidden_url",
            "external https:// URLs are forbidden in ViewSpec",
        ),
    ])
  for needle, code, msg in checks:
    if needle in low:
      col.err(path, code, msg)
  if check_colors:
    if HEX_COLOR_RE.search(text):
      col.err(
          path,
          "raw_hex_color",
          "raw #hex color literals are forbidden; use semantic tones or --imp-*"
          " tokens",
          "Use tone: 'accent' | 'ok' | 'warn' | 'danger' | 'info' instead of"
          " #hex.",
      )
    if CSS_COLOR_FN_RE.search(text):
      col.err(
          path,
          "raw_color_literal",
          "raw rgb()/hsl()/oklch() color literals are forbidden; use --imp-*"
          " semantic tokens",
      )


def _scan_tree(
    val: Any,
    path: str,
    depth: int,
    max_depth: int,
    col: _Collector,
    *,
    forbid_external_urls: bool,
    skip_color_keys: frozenset[str] = frozenset(),
) -> None:
  """Recursively audits JSON depth, prototype keys, and text safety."""
  if depth > max_depth:
    col.err(
        path,
        "depth_exceeded",
        f"JSON exceeds maximum nesting depth ({max_depth})",
    )
    return
  if isinstance(val, float) and not math.isfinite(val):
    col.err(path, "non_finite_number", "NaN and Infinity are forbidden")
  elif isinstance(val, str):
    leaf = path.rsplit(".", 1)[-1]
    _scan_text_safety(
        val,
        path,
        col,
        forbid_external_urls=forbid_external_urls,
        check_colors=leaf not in skip_color_keys,
    )
  elif isinstance(val, list):
    for i, item in enumerate(val):
      _scan_tree(
          item,
          f"{path}[{i}]",
          depth + 1,
          max_depth,
          col,
          forbid_external_urls=forbid_external_urls,
          skip_color_keys=skip_color_keys,
      )
  elif isinstance(val, dict):
    for k, item in val.items():
      if k in PROTO_SEGMENTS:
        col.err(
            f"{path}.{k}", "E_PROTO_KEY", f"prototype key '{k}' is forbidden"
        )
        continue
      _scan_tree(
          item,
          f"{path}.{k}",
          depth + 1,
          max_depth,
          col,
          forbid_external_urls=forbid_external_urls,
          skip_color_keys=skip_color_keys,
      )


def _check_bounded_limit(
    limit: Any, path: str, col: _Collector, *, max_limit: int = MAX_QUERY_LIMIT
) -> None:
  """Requires an explicit integer row limit within 1..=max_limit."""
  if limit is None:
    col.err(
        path,
        "unbounded_query",
        f"query must declare an explicit integer limit (1..={max_limit},"
        " default 100)",
        "Add '\"limit\": 100' and use cursor pagination instead of unbounded"
        " scans.",
    )
  elif not _is_int(limit) or limit < 1 or limit > max_limit:
    col.err(
        path,
        "limit_out_of_range",
        f"query limit {limit!r} must be an integer between 1 and {max_limit}",
        f"Set limit within 1..={max_limit} (recommended default: 100).",
    )


# --- 1. `ViewSpec` (`imp.view@1`) validator ---


def _validate_store_read(
    read: Any, path: str, col: _Collector, *, in_snapshot: bool = False
) -> None:
  """Validates a StoreRead variant and its query bounds."""
  if isinstance(read, str):
    if read not in ("HeadSeq", "AfterCursor", "SyncMeta"):
      col.err(
          path, "invalid_store_read", f"unknown unit StoreRead variant '{read}'"
      )
    return
  if not isinstance(read, dict) or len(read) != 1:
    col.err(
        path,
        "invalid_store_read",
        "StoreRead must be a single-variant object (e.g. {'Nodes': {'tags':"
        " ['task'], 'limit': 100}})",
    )
    return
  variant, body = next(iter(read.items()))
  vp = f"{path}.{variant}"
  if not isinstance(body, dict):
    col.err(
        vp,
        "invalid_store_read",
        f"StoreRead::{variant} payload must be an object",
    )
    return

  if variant == "Node":
    _check_exact_keys(
        body, frozenset({"id"}), vp, col, required=frozenset({"id"})
    )
    _require_str(body, "id", vp, col)
  elif variant == "Nodes":
    _check_exact_keys(
        body,
        frozenset({"owner", "tags", "any_tags", "exclude_tags", "limit"}),
        vp,
        col,
    )
    for tkey in ("tags", "any_tags", "exclude_tags"):
      if tkey in body and (
          not isinstance(body[tkey], list)
          or not all(_is_non_empty_str(x) for x in body[tkey])
      ):
        col.err(
            f"{vp}.{tkey}",
            "invalid_type",
            f"'{tkey}' must be an array of non-empty strings",
        )
    if (
        "owner" in body
        and body["owner"] is not None
        and not _is_non_empty_str(body["owner"])
    ):
      col.err(
          f"{vp}.owner",
          "invalid_type",
          "'owner' must be a non-empty string or null",
      )
    _check_bounded_limit(body.get("limit"), f"{vp}.limit", col)
  elif variant == "NodeTagEntries":
    _check_exact_keys(
        body,
        frozenset({"id", "tag", "before_ts", "before_id", "limit"}),
        vp,
        col,
    )
    _check_bounded_limit(body.get("limit"), f"{vp}.limit", col)
  elif variant == "EventsSince":
    _check_exact_keys(
        body,
        frozenset({"since_seq", "limit"}),
        vp,
        col,
        required=frozenset({"since_seq"}),
    )
    if "since_seq" in body and (
        not _is_int(body["since_seq"]) or body["since_seq"] < 0
    ):
      col.err(
          f"{vp}.since_seq",
          "invalid_type",
          "'since_seq' must be a non-negative integer",
      )
    _check_bounded_limit(body.get("limit"), f"{vp}.limit", col)
  elif variant == "TagCounts":
    _check_exact_keys(body, frozenset({"prefix"}), vp, col)
    if (
        "prefix" in body
        and body["prefix"] is not None
        and not isinstance(body["prefix"], str)
    ):
      col.err(
          f"{vp}.prefix", "invalid_type", "'prefix' must be a string or null"
      )
  elif variant == "Edges":
    _check_exact_keys(body, frozenset({"src", "dst", "kind"}), vp, col)
    if not any(_is_non_empty_str(body.get(k)) for k in ("src", "dst", "kind")):
      col.err(
          vp,
          "unbounded_query",
          "StoreRead::Edges must constrain at least one of 'src', 'dst', or"
          " 'kind'",
          "Specify kind (e.g. 'depends_on'), src, or dst to avoid a full edge"
          " scan.",
      )
  elif variant == "TableGet":
    _check_exact_keys(
        body,
        frozenset({"table", "pk"}),
        vp,
        col,
        required=frozenset({"table", "pk"}),
    )
    if not _is_ident(body.get("table")):
      col.err(
          f"{vp}.table",
          "invalid_identifier",
          "table must match [A-Za-z0-9_-]{1,64}",
      )
  elif variant == "TableQuery":
    _check_exact_keys(
        body,
        frozenset({"table", "query"}),
        vp,
        col,
        required=frozenset({"table", "query"}),
    )
    if not _is_ident(body.get("table")):
      col.err(
          f"{vp}.table",
          "invalid_identifier",
          "table must match [A-Za-z0-9_-]{1,64}",
      )
    q = body.get("query")
    if not isinstance(q, dict):
      col.err(
          f"{vp}.query", "invalid_type", "TableQuery.query must be an object"
      )
    else:
      _check_exact_keys(
          q, frozenset({"filters", "order_by", "limit"}), f"{vp}.query", col
      )
      _check_bounded_limit(q.get("limit"), f"{vp}.query.limit", col)
      if "filters" in q:
        if not isinstance(q["filters"], list):
          col.err(
              f"{vp}.query.filters",
              "invalid_type",
              "'filters' must be an array",
          )
        else:
          for fi, flt in enumerate(q["filters"]):
            fp = f"{vp}.query.filters[{fi}]"
            if (
                not isinstance(flt, dict)
                or not _is_ident(flt.get("column"))
                or "op" not in flt
            ):
              col.err(
                  fp,
                  "invalid_filter",
                  "table filter requires valid 'column' and 'op'",
              )
      if "order_by" in q:
        if not isinstance(q["order_by"], list):
          col.err(
              f"{vp}.query.order_by",
              "invalid_type",
              "'order_by' must be an array",
          )
        else:
          for oi, ob in enumerate(q["order_by"]):
            op = f"{vp}.query.order_by[{oi}]"
            if (
                not isinstance(ob, dict)
                or not _is_ident(ob.get("column"))
                or not _is_bool(ob.get("desc"))
            ):
              col.err(
                  op,
                  "invalid_order_by",
                  "order_by item requires 'column' and boolean 'desc'",
              )
  elif variant == "Snapshot":
    if in_snapshot:
      col.err(vp, "nested_snapshot", "nested StoreRead::Snapshot is forbidden")
      return
    _check_exact_keys(
        body, frozenset({"reads"}), vp, col, required=frozenset({"reads"})
    )
    reads = body.get("reads")
    if not isinstance(reads, list) or not reads:
      col.err(
          f"{vp}.reads",
          "empty_field",
          "Snapshot.reads must be a non-empty array",
      )
    elif len(reads) > MAX_SNAPSHOT_READS:
      col.err(
          f"{vp}.reads",
          "limit_out_of_range",
          f"Snapshot.reads count {len(reads)} exceeds {MAX_SNAPSHOT_READS}",
      )
    else:
      for ri, sub in enumerate(reads):
        _validate_store_read(sub, f"{vp}.reads[{ri}]", col, in_snapshot=True)
  else:
    col.err(vp, "invalid_store_read", f"unknown StoreRead variant '{variant}'")


def _validate_rpc_source(
    rpc: Any,
    path: str,
    tainted: bool,
    col: _Collector,
    *,
    require_limit: bool = False,
) -> None:
  """Validates a read-only RpcSourceSpec and taint restrictions."""
  if not isinstance(rpc, dict):
    col.err(path, "invalid_type", "rpc source must be an object")
    return
  _check_exact_keys(
      rpc,
      frozenset({
          "endpoint",
          "query",
          "plugin",
          "kind",
          "action",
          "payload",
          "rows_path",
          "limit",
          "poll_ms",
      }),
      path,
      col,
  )
  has_ep = _is_non_empty_str(rpc.get("endpoint"))
  has_pl = any(
      _is_non_empty_str(rpc.get(k)) for k in ("plugin", "kind", "action")
  )
  if has_ep and has_pl:
    col.err(
        path,
        "ambiguous_rpc_source",
        "rpc source must declare either 'endpoint' OR 'plugin'+'kind'+'action',"
        " not both",
    )
  elif not has_ep and not has_pl:
    col.err(
        path,
        "missing_rpc_target",
        "rpc source requires either 'endpoint' ('/api/...') or"
        " 'plugin'+'kind'+'action'",
    )
  elif has_ep:
    ep = str(rpc["endpoint"]).strip()
    safe = (
        ep.startswith("/api/")
        and ".." not in ep
        and "//" not in ep
        and "?" not in ep
        and "#" not in ep
        and all(0x20 < ord(c) < 0x7F for c in ep)
    )
    if not safe:
      col.err(
          f"{path}.endpoint",
          "invalid_endpoint",
          f"rpc endpoint '{ep}' must be a clean same-origin '/api/...' path",
          "Pass query parameters in rpc.query instead of '?' in endpoint.",
      )
  else:
    if tainted:
      col.err(
          path,
          "E_TAINT_BLOCKED",
          "plugin POST RPC sources are blocked on tainted / Ring 3b ViewSpec"
          " surfaces",
          "Use a bounded StoreRead source or read-only GET '/api/...'"
          " endpoint.",
      )
    if not _is_plugin_ident(rpc.get("plugin")):
      col.err(
          f"{path}.plugin",
          "invalid_identifier",
          "invalid rpc plugin identifier",
      )
    if not _is_plugin_ident(rpc.get("kind")):
      col.err(
          f"{path}.kind", "invalid_identifier", "invalid rpc kind identifier"
      )
    _require_str(rpc, "action", path, col)

  if "query" in rpc:
    q = rpc["query"]
    if not isinstance(q, dict) or not all(
        isinstance(k, str) and isinstance(v, str) for k, v in q.items()
    ):
      col.err(
          f"{path}.query",
          "invalid_type",
          "rpc.query must map string keys to string values",
      )
  if "rows_path" in rpc and rpc["rows_path"] is not None:
    rp = rpc["rows_path"]
    if (
        not isinstance(rp, str)
        or not rp.strip()
        or rp.startswith(".")
        or rp.endswith(".")
        or ".." in rp
        or not all(
            seg
            and seg not in PROTO_SEGMENTS
            and all(ch.isalnum() or ch in "_-" for ch in seg)
            for seg in rp.strip().split(".")
        )
    ):
      col.err(
          f"{path}.rows_path", "invalid_rows_path", f"invalid rows_path {rp!r}"
      )
  lim = rpc.get("limit")
  if require_limit or lim is not None:
    _check_bounded_limit(lim, f"{path}.limit", col)
  if "poll_ms" in rpc and rpc["poll_ms"] is not None:
    ms = rpc["poll_ms"]
    if not _is_int(ms) or not (MIN_RPC_POLL_MS <= ms <= MAX_RPC_POLL_MS):
      col.err(
          f"{path}.poll_ms",
          "invalid_poll_ms",
          f"rpc poll_ms {ms!r} must be an integer in"
          f" {MIN_RPC_POLL_MS}..={MAX_RPC_POLL_MS}",
      )


def _is_scoped_state_read_cap(raw: Any) -> bool:
  """Returns True for a concrete, non-wildcard state.read:<scope> capability."""
  if not isinstance(raw, str):
    return False
  cap = raw.strip()
  if not cap.startswith("state.read:") or cap.endswith(":*"):
    return False
  scope = cap[len("state.read:") :]
  return bool(scope) and scope != "*" and _is_valid_ui_capability(cap)


def _collect_read_scopes(read: Any, out: set[str]) -> None:
  """Collects required state.read scopes from a StoreRead object."""
  if not isinstance(read, dict):
    return
  nodes = read.get("Nodes")
  if isinstance(nodes, dict):
    for key in ("tags", "any_tags"):
      arr = nodes.get(key)
      if isinstance(arr, list):
        for tag in arr:
          if isinstance(tag, str) and tag.strip():
            out.add(tag.strip())
    return
  nte = read.get("NodeTagEntries")
  if isinstance(nte, dict):
    tag = nte.get("tag")
    if isinstance(tag, str) and tag.strip():
      out.add(tag.strip())
    return
  for tkey in ("TableQuery", "TableGet"):
    tbl_obj = read.get(tkey)
    if isinstance(tbl_obj, dict):
      tbl = tbl_obj.get("table")
      if isinstance(tbl, str) and tbl.strip():
        out.add(tbl.strip())
      return
  if "EventsSince" in read:
    out.add("events")
  elif "Edges" in read:
    out.add("edges")
  elif isinstance(read.get("Snapshot"), dict):
    reads = read["Snapshot"].get("reads")
    if isinstance(reads, list):
      for sub in reads:
        if isinstance(sub, dict) and "Snapshot" not in sub:
          _collect_read_scopes(sub, out)


def _validate_source_capability(
    sname: str,
    sdef: dict[str, Any],
    declared_caps: set[str],
    multi_source: bool,
    sp: str,
    col: _Collector,
) -> None:
  """Enforces per-source concrete state.read:<scope> capability declarations."""
  cap_val = sdef.get("capability")
  if cap_val is not None:
    if not _is_scoped_state_read_cap(cap_val):
      col.err(
          f"{sp}.capability",
          "invalid_source_capability",
          f"source '{sname}' capability must be a concrete"
          " 'state.read:<scope>'",
      )
    elif cap_val.strip() not in declared_caps:
      col.err(
          f"{sp}.capability",
          "missing_source_capability",
          f"source '{sname}' capability '{cap_val.strip()}' must also be"
          " listed in $.capabilities",
      )
  if not multi_source:
    return
  scopes: set[str] = set()
  if sdef.get("read") is not None:
    _collect_read_scopes(sdef["read"], scopes)
  elif isinstance(sdef.get("rpc"), dict):
    rpc = sdef["rpc"]
    ep = rpc.get("endpoint")
    pl = rpc.get("plugin")
    if isinstance(ep, str) and ep.strip().startswith("/api/"):
      seg = ep.strip()[len("/api/") :].split("/", 1)[0]
      if seg:
        scopes.add(seg)
    elif isinstance(pl, str) and pl.strip():
      scopes.add(pl.strip())
  if not scopes:
    if cap_val is None:
      col.err(
          f"{sp}.capability",
          "missing_source_capability",
          f"multi-source '{sname}' requires an explicit 'state.read:<scope>'"
          " capability",
      )
    return
  for scope in sorted(scopes):
    req = f"state.read:{scope}"
    if not _is_scoped_state_read_cap(req) or req not in declared_caps:
      col.err(
          f"{sp}.capability",
          "missing_source_capability",
          f"multi-source '{sname}' requires '{req}' in $.capabilities",
      )


def _validate_confirm_spec(
    cfm: Any, path: str, label: str, col: _Collector
) -> None:
  """Validates a ConfirmSpec object for one_way actions and action_bar items."""
  if not isinstance(cfm, dict):
    col.err(
        path,
        "missing_confirm",
        f"one_way action '{label}' must declare confirm metadata",
        "Add confirm: { title, summary, blast_radius, confirm_label } and a"
        " confirm_gate or action_bar item.",
    )
    return
  _check_exact_keys(
      cfm,
      frozenset({
          "title",
          "summary",
          "blast_radius",
          "confirm_label",
          "cancel_label",
          "tone",
      }),
      path,
      col,
      required=frozenset({"title", "summary", "blast_radius", "confirm_label"}),
  )
  for ck in ("title", "summary", "blast_radius", "confirm_label"):
    _require_str(cfm, ck, path, col)
  for ck in (
      "title",
      "summary",
      "blast_radius",
      "confirm_label",
      "cancel_label",
  ):
    if isinstance(cfm.get(ck), str) and "$overlay" in cfm[ck]:
      col.err(
          f"{path}.{ck}",
          "forbidden_overlay_confirm",
          "one_way confirm text must use literal canonical fields, never"
          " $overlay",
      )


FORBIDDEN_OVERLAY_KEYS = frozenset({
    "status",
    "decision",
    "decision_status",
    "decision_packet",
    "triage_state",
    "execution_phase",
    "phase",
    "waiting",
    "waiting_on",
    "attention",
    "verdict",
    "approval_decision",
    "blocked_kind",
    "snoozed",
    "snoozed_until",
    "snoozed_until_ms",
    "deferred_until_ms",
    "dismissed",
    "dismissed_at",
    "dismissed_at_ms",
    "dismissed_rev",
    "resolved_at_ms",
})
FORBIDDEN_OVERLAY_TAGS = frozenset({
    "inbox",
    "decision:v1",
    "task",
    "flywheel_binding",
    "message",
    "post",
})
FORBIDDEN_OVERLAY_TAG_PREFIXES = (
    "waiting:",
    "attention:",
    "triage:",
    "phase:",
    "inbox_kind:",
    "cos.",
)
DECLARED_PROTOCOL_VERBS = frozenset({
    "decision.resolve",
    "decision.clarify",
    "decision.snooze",
    "decision.cancel",
    "wait.clear",
    "task.transition",
    "task.review",
    "task.snooze",
    "flywheel.triage",
    "flywheel.control",
    "cos.control",
    "cos.commitment.update",
})
_OVERLAY_DISPLAY_KEYS = frozenset(
    {"title_override", "summary", "bullets", "group_key", "sort_rank", "visual"}
)
_OVERLAY_VISUAL_KEYS = frozenset({"icon", "tone", "density", "slot"})


def _find_forbidden_overlay_key(
    val: Any, path: str
) -> tuple[str, str] | None:
  """Returns the first forbidden lifecycle key path and name inside val."""
  if isinstance(val, dict):
    for k, v in val.items():
      kp = f"{path}.{k}"
      if k in FORBIDDEN_OVERLAY_KEYS:
        return (kp, k)
      found = _find_forbidden_overlay_key(v, kp)
      if found is not None:
        return found
  elif isinstance(val, list):
    for i, v in enumerate(val):
      found = _find_forbidden_overlay_key(v, f"{path}[{i}]")
      if found is not None:
        return found
  return None


def _is_forbidden_overlay_tag(tag: str) -> bool:
  t = tag.strip().lower()
  if t in FORBIDDEN_OVERLAY_TAGS or t.startswith(
      FORBIDDEN_OVERLAY_TAG_PREFIXES
  ):
    return True
  return t.startswith("status:") and t not in (
      "status:active",
      "status:trashed",
  )


def _is_forbidden_canonical_target_ref(raw: str) -> bool:
  s = raw.strip()
  bare = s[5:].strip() if s.startswith("node:") else s
  if bare.startswith("view_overlay:"):
    return True
  return bare.startswith("state:") and ":swarm.brief." in bare


def _has_control_char(s: str) -> bool:
  return any(ord(ch) < 0x20 or 0x7F <= ord(ch) <= 0x9F for ch in s)


def _validate_overlay_display(val: Any, path: str, col: _Collector) -> None:
  """Validates an overlay display object against the allowlisted fields."""
  if not isinstance(val, dict):
    col.err(path, "invalid_type", "'display' must be an object")
    return
  _check_exact_keys(val, _OVERLAY_DISPLAY_KEYS, path, col)
  for field, max_chars in (
      ("title_override", 160),
      ("summary", 1000),
      ("group_key", 64),
  ):
    fv = val.get(field)
    if fv is None:
      continue
    if not isinstance(fv, str):
      col.err(f"{path}.{field}", "invalid_type", f"'{field}' must be a string")
    elif len(fv) > max_chars:
      col.err(
          f"{path}.{field}",
          "limit_out_of_range",
          f"'{field}' length {len(fv)} exceeds {max_chars} chars",
      )
  bullets = val.get("bullets")
  if bullets is not None:
    if not isinstance(bullets, list):
      col.err(
          f"{path}.bullets",
          "invalid_type",
          "'bullets' must be an array of strings",
      )
    else:
      if len(bullets) > 8:
        col.err(
            f"{path}.bullets",
            "limit_out_of_range",
            f"'bullets' has {len(bullets)} items; max is 8",
        )
      for i, item in enumerate(bullets):
        if not isinstance(item, str):
          col.err(
              f"{path}.bullets[{i}]", "invalid_type", "bullet must be a string"
          )
        elif len(item) > 240:
          col.err(
              f"{path}.bullets[{i}]",
              "limit_out_of_range",
              f"bullet length {len(item)} exceeds 240 chars",
          )
  sr = val.get("sort_rank")
  if sr is not None and (not isinstance(sr, int) or _is_bool(sr)):
    col.err(
        f"{path}.sort_rank",
        "invalid_type",
        "'sort_rank' must be a finite integer",
    )
  vis = val.get("visual")
  if vis is not None:
    vp = f"{path}.visual"
    if not isinstance(vis, dict):
      col.err(vp, "invalid_type", "'visual' must be an object")
    else:
      _check_exact_keys(vis, _OVERLAY_VISUAL_KEYS, vp, col)
      for k in _OVERLAY_VISUAL_KEYS:
        vv = vis.get(k)
        if vv is None:
          continue
        if not isinstance(vv, str):
          col.err(f"{vp}.{k}", "invalid_type", f"visual.{k} must be a string")
        elif len(vv) > 64:
          col.err(
              f"{vp}.{k}",
              "limit_out_of_range",
              f"visual.{k} length {len(vv)} exceeds 64 chars",
          )


def _validate_presents_object(
    val: Any, path: str, sources: dict[str, Any], col: _Collector
) -> None:
  """Validates a ViewSpec presents overlay binding and its inline items."""
  found = _find_forbidden_overlay_key(val, path)
  if found is not None:
    kp, key = found
    col.err(
        kp,
        "forbidden_overlay_state",
        f"presents overlay must not carry competing lifecycle key '{key}'",
    )
  if not isinstance(val, dict):
    col.err(path, "invalid_type", "'presents' must be an object")
    return
  _check_exact_keys(
      val,
      frozenset({"source", "view_id", "overlay_source", "items"}),
      path,
      col,
      required=frozenset({"source", "view_id"}),
  )
  src = _require_str(val, "source", path, col).strip()
  if src and src not in sources:
    col.err(
        f"{path}.source", "unknown_source", f"unknown presents source '{src}'"
    )
  view_id = _require_str(val, "view_id", path, col).strip()
  if view_id and not _is_ident(view_id):
    col.err(
        f"{path}.view_id",
        "invalid_identifier",
        "presents.view_id must match [A-Za-z0-9_-]{1,64}",
    )
  ov_src = val.get("overlay_source")
  items = val.get("items")
  if ov_src is None and items is None:
    col.err(
        path,
        "missing_field",
        "presents must declare 'overlay_source' and/or 'items'",
    )
  if ov_src is not None:
    op = f"{path}.overlay_source"
    if not isinstance(ov_src, str) or not ov_src.strip():
      col.err(op, "empty_field", "'overlay_source' must be a non-empty string")
    else:
      os_name = ov_src.strip()
      if os_name not in sources:
        col.err(op, "unknown_source", f"unknown overlay_source '{os_name}'")
      elif os_name == src:
        col.err(
            op,
            "invalid_overlay_source",
            "presents.overlay_source must differ from presents.source",
        )
      else:
        sdef = sources.get(os_name)
        read = sdef.get("read") if isinstance(sdef, dict) else None
        nodes = read.get("Nodes") if isinstance(read, dict) else None
        tags = nodes.get("tags") if isinstance(nodes, dict) else None
        if not isinstance(tags, list):
          col.err(
              op,
              "invalid_overlay_source",
              f"overlay_source '{os_name}' must be a bounded read.Nodes source",
          )
        else:
          tstrs = [t.strip() for t in tags if isinstance(t, str)]
          for t in tstrs:
            if _is_forbidden_overlay_tag(t):
              col.err(
                  op,
                  "forbidden_overlay_tag",
                  f"overlay_source '{os_name}' carries forbidden overlay tag"
                  f" '{t}'",
              )
          want_class = f"view:class:{view_id}" if view_id else None
          if (
              "view_overlay" not in tstrs
              or "status:active" not in tstrs
              or (want_class is not None and want_class not in tstrs)
          ):
            col.err(
                op,
                "invalid_overlay_source",
                f"overlay_source '{os_name}' must query tags ['view_overlay',"
                " 'view:class:<view_id>', 'status:active']",
            )
  if items is not None:
    ip = f"{path}.items"
    if not isinstance(items, list):
      col.err(ip, "invalid_type", "'presents.items' must be an array")
    else:
      seen_refs: set[str] = set()
      for i, item in enumerate(items):
        ep = f"{ip}[{i}]"
        if not isinstance(item, dict):
          col.err(ep, "invalid_type", "presents item must be an object")
          continue
        itags = item.get("tags")
        if isinstance(itags, list):
          for t in itags:
            if isinstance(t, str) and _is_forbidden_overlay_tag(t):
              col.err(
                  f"{ep}.tags",
                  "forbidden_overlay_tag",
                  f"presents item carries forbidden overlay tag '{t}'",
              )
        _check_exact_keys(
            item,
            frozenset({"ref", "source_rev", "display"}),
            ep,
            col,
            required=frozenset({"ref", "source_rev", "display"}),
        )
        rt = _require_str(item, "ref", ep, col).strip()
        if rt:
          if (
              len(rt.encode("utf-8")) > 256
              or rt in PROTO_SEGMENTS
              or _has_control_char(rt)
              or _is_forbidden_canonical_target_ref(rt)
          ):
            col.err(
                f"{ep}.ref",
                "invalid_overlay_ref",
                f"presents item ref '{rt}' must target a canonical node (never"
                " view_overlay:* or state:*:swarm.brief.*)",
            )
          elif rt in seen_refs:
            col.err(
                f"{ep}.ref",
                "duplicate_overlay_ref",
                f"duplicate presents item ref '{rt}'",
            )
          else:
            seen_refs.add(rt)
        if "source_rev" in item:
          sr = item["source_rev"]
          if not isinstance(sr, int) or _is_bool(sr) or sr < 1:
            col.err(
                f"{ep}.source_rev",
                "invalid_source_rev",
                "presents item source_rev must be an integer >= 1",
            )
        if "display" in item:
          _validate_overlay_display(item["display"], f"{ep}.display", col)


def _validate_action_binding(
    val: Any,
    path: str,
    door: Any,
    acap: Any,
    tainted: bool,
    params: Any,
    col: _Collector,
) -> None:
  """Validates an entity-bound ViewActionSpec protocol-verb binding."""
  if not isinstance(val, dict):
    col.err(path, "invalid_type", "action 'binding' must be an object")
    return
  _check_exact_keys(
      val,
      frozenset({"target_ref", "verb", "params", "expected_rev"}),
      path,
      col,
      required=frozenset({"target_ref", "verb", "expected_rev"}),
  )
  if tainted:
    col.err(
        path,
        "E_TAINT_BLOCKED",
        "mutating protocol verb bindings are forbidden on tainted / Ring 3b"
        " views",
    )
  if door == "read":
    col.err(
        path,
        "door_mismatch",
        "protocol verb bindings are mutating and require door 'two_way' or"
        " 'one_way'",
    )
  verb = _require_str(val, "verb", path, col).strip()
  if verb:
    if verb not in DECLARED_PROTOCOL_VERBS:
      col.err(
          f"{path}.verb",
          "unknown_protocol_verb",
          f"unknown protocol verb '{verb}'",
      )
    elif isinstance(acap, str) and acap.strip():
      want = f"plugin.action:{verb}"
      if acap.strip() != want:
        col.err(
            f"{path}.verb",
            "capability_mismatch",
            f"binding verb '{verb}' requires capability '{want}', got '{acap}'",
        )
  tr = _require_str(val, "target_ref", path, col).strip()
  if tr:
    tp = f"{path}.target_ref"
    if tr.startswith("$"):
      if tr.startswith("$overlay"):
        col.err(
            tp,
            "invalid_target_ref",
            "binding.target_ref must resolve to a canonical node, never"
            " $overlay",
        )
      else:
        _check_binding_path(tr, tp, col, params=params)
    elif (
        len(tr.encode("utf-8")) > 256
        or tr in PROTO_SEGMENTS
        or _has_control_char(tr)
        or _is_forbidden_canonical_target_ref(tr)
    ):
      col.err(
          tp,
          "invalid_target_ref",
          f"binding.target_ref '{tr}' must target a canonical node (never"
          " view_overlay:* or state:*:swarm.brief.*)",
      )
  if "expected_rev" in val:
    er = val["expected_rev"]
    ep = f"{path}.expected_rev"
    if isinstance(er, str):
      st = er.strip()
      if st.startswith("$overlay") or not st.startswith(
          ("$row.", "$selected.", "$params.", "$arg.")
      ):
        col.err(
            ep,
            "invalid_expected_rev",
            "binding.expected_rev must be a positive integer or canonical"
            " $row/$selected/$params/$arg path (never $overlay.source_rev)",
        )
      else:
        _check_binding_path(st, ep, col, params=params)
    elif not isinstance(er, int) or _is_bool(er) or er < 1:
      col.err(
          ep,
          "invalid_expected_rev",
          "binding.expected_rev must be an integer >= 1 or canonical binding"
          " path",
      )
  pv = val.get("params")
  if pv is not None:
    if not isinstance(pv, dict):
      col.err(
          f"{path}.params", "invalid_type", "binding.params must be an object"
      )
    elif (
        verb == "cos.control"
        and isinstance(pv.get("action"), str)
        and pv["action"].strip() in ("approve_draft", "cancel_run")
        and door != "one_way"
    ):
      col.err(
          path,
          "door_mismatch",
          "cos.control approve_draft/cancel_run requires door 'one_way'",
      )


def _validate_view_spec(
    spec: Any,
    col: _Collector,
    *,
    path: str = "$",
    tainted_override: bool = False,
    raw_size: int | None = None,
) -> dict[str, Any]:
  """Validates an imp.view@1 ViewSpec and dashboard UX rules."""
  if not isinstance(spec, dict):
    col.err(path, "schema_error", "ViewSpec must be a JSON object")
    return {}
  byte_len = (
      raw_size
      if raw_size is not None
      else len(json.dumps(spec, ensure_ascii=False).encode("utf-8"))
  )
  if byte_len > MAX_VIEW_SPEC_BYTES:
    col.err(
        path,
        "size_exceeded",
        f"ViewSpec size {byte_len} B exceeds {MAX_VIEW_SPEC_BYTES} B (32"
        " KiB) cap",
        "Split into focused View Classes or escalate to imp.doc@1.",
    )
  _scan_tree(
      spec,
      path,
      0,
      MAX_VIEW_DEPTH * 3,
      col,
      forbid_external_urls=True,
  )
  _check_exact_keys(
      spec,
      frozenset({
          "v",
          "id",
          "title",
          "layout",
          "sources",
          "params",
          "actions",
          "capabilities",
          "tainted",
          "surfaceTainted",
          "surface_tainted",
          "presents",
          "atoms",
      }),
      path,
      col,
      required=frozenset({"v", "title", "atoms"}),
  )
  if spec.get("v") != 1 or _is_bool(spec.get("v")):
    col.err(
        f"{path}.v",
        "unsupported_version",
        f"expected ViewSpec v == 1, got {spec.get('v')!r}",
    )
  if "id" in spec and spec["id"] is not None and not _is_ident(spec["id"]):
    col.err(
        f"{path}.id",
        "invalid_identifier",
        "ViewSpec id must match [A-Za-z0-9_-]{1,64}",
    )
  _require_str(spec, "title", path, col)
  layout = spec.get("layout", "stack")
  if layout not in VIEW_LAYOUTS:
    col.err(
        f"{path}.layout",
        "invalid_layout",
        f"layout {layout!r} must be one of {sorted(VIEW_LAYOUTS)}",
    )

  for tflag in ("tainted", "surfaceTainted", "surface_tainted"):
    if tflag in spec and not _is_bool(spec[tflag]):
      col.err(f"{path}.{tflag}", "invalid_type", f"'{tflag}' must be a boolean")
  tainted = bool(
      tainted_override
      or _is_true(spec.get("tainted"))
      or _is_true(spec.get("surfaceTainted"))
      or _is_true(spec.get("surface_tainted"))
  )

  # Params
  params = spec.get("params", {})
  if not isinstance(params, dict):
    col.err(f"{path}.params", "invalid_type", "'params' must be an object")
    params = {}
  else:
    for pname, pdef in params.items():
      pp = f"{path}.params.{pname}"
      if not _is_ident(pname):
        col.err(pp, "invalid_identifier", f"invalid param name '{pname}'")
      if not isinstance(pdef, dict):
        col.err(pp, "invalid_type", "param definition must be an object")
        continue
      _check_exact_keys(
          pdef,
          frozenset({"type", "default", "url"}),
          pp,
          col,
          required=frozenset({"type"}),
      )
      if (
          "url" in pdef
          and pdef["url"] is not None
          and not _is_bool(pdef["url"])
      ):
        col.err(f"{pp}.url", "invalid_type", "'url' must be a boolean")
      ptype = pdef.get("type")
      if ptype not in PARAM_TYPES:
        col.err(
            f"{pp}.type",
            "invalid_param_type",
            f"param type {ptype!r} must be in {sorted(PARAM_TYPES)}",
        )
      elif "default" in pdef and pdef["default"] is not None:
        if not _param_value_matches(ptype, pdef["default"]):
          col.err(
              f"{pp}.default",
              "invalid_param_default",
              f"default does not match type '{ptype}'",
          )

  # Capabilities
  caps = spec.get("capabilities", [])
  if not isinstance(caps, list) or not all(isinstance(c, str) for c in caps):
    col.err(
        f"{path}.capabilities",
        "invalid_type",
        "'capabilities' must be an array of strings",
    )
    caps = []
  else:
    for idx, cap in enumerate(caps):
      cp = f"{path}.capabilities[{idx}]"
      if _is_denied_surface_capability(cap):
        col.err(
            cp,
            "capability_denied",
            f"capability '{cap}' is forbidden on View surfaces",
            "Use scoped store.read:<scope>, state.read:<scope>,"
            " state.write:<scope>, or plugin.action:<method>.",
        )
      elif tainted and not _is_read_only_view_capability(cap):
        col.err(
            cp,
            "E_TAINT_BLOCKED",
            f"non-read-only capability '{cap}' is forbidden on tainted / Ring"
            " 3b views",
            "Remove mutating capabilities or run in an untainted Ring 1/2/3a"
            " class with human approval.",
        )

  # Sources (bounded 1..=MAX_VIEW_SOURCES when declared; omit for static views)
  declared_caps = {c.strip() for c in caps}
  has_explicit_sources = "sources" in spec
  sources = spec.get("sources", {})
  store_ids: set[str] = set()
  if not isinstance(sources, dict):
    col.err(f"{path}.sources", "invalid_type", "'sources' must be an object")
    sources = {}
  else:
    if has_explicit_sources and not sources:
      col.err(
          f"{path}.sources",
          "empty_sources",
          f"explicit ViewSpec 'sources' must declare 1..={MAX_VIEW_SOURCES}"
          " sources",
          "Omit 'sources' for static text/glance views, or declare at least 1"
          " source.",
      )
    elif len(sources) > MAX_VIEW_SOURCES:
      col.err(
          f"{path}.sources",
          "too_many_sources",
          f"ViewSpec declares {len(sources)} sources; maximum is"
          f" {MAX_VIEW_SOURCES}",
          "Keep at most 8 bounded sources per ViewSpec, or use an aggregator"
          " block / imp.doc@1.",
      )
    multi_source = len(sources) > 1
    for sname, sdef in sources.items():
      sp = f"{path}.sources.{sname}"
      if not _is_ident(sname):
        col.err(sp, "invalid_identifier", f"invalid source name '{sname}'")
      if not isinstance(sdef, dict):
        col.err(sp, "invalid_type", "source definition must be an object")
        continue
      _check_exact_keys(
          sdef,
          frozenset({"read", "rpc", "capability", "store_id", "where", "sort"}),
          sp,
          col,
      )
      sid = sdef.get("store_id")
      if sid is not None:
        if not _is_ident(sid):
          col.err(
              f"{sp}.store_id",
              "invalid_identifier",
              f"invalid store_id {sid!r}",
          )
        else:
          store_ids.add(sid)
      else:
        store_ids.add("primary")
      has_read = sdef.get("read") is not None
      has_rpc = sdef.get("rpc") is not None
      if has_read and has_rpc:
        col.err(
            sp,
            "ambiguous_source",
            f"source '{sname}' must specify 'read' XOR 'rpc', not both",
        )
      elif not has_read and not has_rpc:
        col.err(
            sp,
            "missing_source_backend",
            f"source '{sname}' requires 'read' (StoreRead) or 'rpc'",
        )
      elif has_read:
        _validate_store_read(sdef["read"], f"{sp}.read", col)
      else:
        _validate_rpc_source(
            sdef["rpc"], f"{sp}.rpc", tainted, col, require_limit=multi_source
        )
      _validate_source_capability(
          sname, sdef, declared_caps, multi_source, sp, col
      )

      where = sdef.get("where", [])
      if not isinstance(where, list):
        col.err(f"{sp}.where", "invalid_type", "'where' must be an array")
      else:
        for wi, clause in enumerate(where):
          wp = f"{sp}.where[{wi}]"
          if not isinstance(clause, dict):
            col.err(wp, "invalid_type", "FilterClause must be an object")
            continue
          _check_exact_keys(
              clause,
              frozenset({"path", "op", "value"}),
              wp,
              col,
              required=frozenset({"path", "op", "value"}),
          )
          _check_binding_path(
              clause.get("path"), f"{wp}.path", col, params=params
          )
          if isinstance(clause.get("path"), str) and clause[
              "path"
          ].strip().startswith("$overlay"):
            col.err(
                f"{wp}.path",
                "invalid_binding_path",
                "source where filters must target canonical fields, never"
                " $overlay",
            )
          if clause.get("op") not in FILTER_OPS:
            col.err(
                f"{wp}.op",
                "invalid_filter_op",
                f"op must be one of {sorted(FILTER_OPS)}",
            )
          wval = clause.get("value")
          if isinstance(wval, str) and wval.startswith("$params."):
            _check_binding_path(wval, f"{wp}.value", col, params=params)
      if "sort" in sdef and sdef["sort"] is not None:
        srt = sdef["sort"]
        if not isinstance(srt, dict):
          col.err(f"{sp}.sort", "invalid_type", "'sort' must be an object")
        else:
          _check_exact_keys(
              srt,
              frozenset({"path", "dir"}),
              f"{sp}.sort",
              col,
              required=frozenset({"path", "dir"}),
          )
          _check_binding_path(
              srt.get("path"), f"{sp}.sort.path", col, params=params
          )
          srt_path = srt.get("path")
          if isinstance(srt_path, str) and srt_path.strip().startswith(
              "$overlay"
          ):
            col.err(
                f"{sp}.sort.path",
                "invalid_binding_path",
                "source sort must target canonical fields, never $overlay",
            )
          if srt.get("dir") not in SORT_DIRS:
            col.err(
                f"{sp}.sort.dir",
                "invalid_sort_dir",
                "sort.dir must be 'asc' or 'desc'",
            )

  # Optional Case 1 `presents` binding (specs/canonical-view-state.md §2.3).
  has_presents = spec.get("presents") is not None
  if has_presents:
    _validate_presents_object(
        spec["presents"], f"{path}.presents", sources, col
    )

  # Actions
  actions = spec.get("actions", {})
  one_way_actions: set[str] = set()
  if not isinstance(actions, dict):
    col.err(f"{path}.actions", "invalid_type", "'actions' must be an object")
    actions = {}
  else:
    for aname, adef in actions.items():
      ap = f"{path}.actions.{aname}"
      if not _is_ident(aname):
        col.err(ap, "invalid_identifier", f"invalid action name '{aname}'")
      if not isinstance(adef, dict):
        col.err(ap, "invalid_type", "action definition must be an object")
        continue
      _check_exact_keys(
          adef,
          frozenset({
              "label",
              "door",
              "capability",
              "target",
              "args",
              "binding",
              "undo",
              "confirm",
          }),
          ap,
          col,
          required=frozenset({"label", "door", "capability"}),
      )
      _require_str(adef, "label", ap, col)
      door = adef.get("door")
      if door not in VIEW_DOORS:
        col.err(
            f"{ap}.door",
            "invalid_door",
            f"action door {door!r} must be 'read', 'two_way', or 'one_way'",
        )
      elif tainted and door != "read":
        col.err(
            f"{ap}.door",
            "E_TAINT_BLOCKED",
            f"action '{aname}' with door '{door}' is forbidden on tainted /"
            " Ring 3b views",
            "Tainted and Ring 3b views are strictly read-only (0"
            " two_way/one_way actions).",
        )
      acap = adef.get("capability")
      if not isinstance(acap, str) or not acap.strip():
        col.err(
            f"{ap}.capability", "empty_field", "action capability is required"
        )
      elif _is_denied_surface_capability(acap):
        col.err(
            f"{ap}.capability",
            "capability_denied",
            f"forbidden capability '{acap}'",
        )
      elif door == "read" and acap.startswith(("store.write", "state.write")):
        col.err(
            f"{ap}.capability",
            "door_mismatch",
            f"read action '{aname}' cannot request write capability '{acap}'",
        )
      elif tainted and not _is_read_only_view_capability(acap):
        col.err(
            f"{ap}.capability",
            "E_TAINT_BLOCKED",
            f"action '{aname}' capability '{acap}' is blocked on tainted / Ring"
            " 3b views",
        )
      if adef.get("binding") is not None:
        if "target" in adef or "args" in adef:
          col.err(
              f"{ap}.binding",
              "conflicting_action_target",
              "action 'binding' is mutually exclusive with legacy 'target' and"
              " 'args'",
          )
        _validate_action_binding(
            adef["binding"], f"{ap}.binding", door, acap, tainted, params, col
        )
      else:
        if has_presents and door in ("two_way", "one_way"):
          col.err(
              f"{ap}.binding",
              "missing_binding",
              f"mutating action '{aname}' in a presents-backed ViewSpec must"
              " declare 'binding'",
          )
        if "target" not in adef:
          col.err(
              f"{ap}.target",
              "missing_field",
              "missing required field 'target' (or 'binding')",
          )
        else:
          target = _require_str(adef, "target", ap, col)
          if target.startswith("rpc:"):
            parts = target[4:].split(":")
            if (
                len(parts) != 3
                or not _is_plugin_ident(parts[0])
                or not _is_plugin_ident(parts[1])
                or not parts[2].strip()
            ):
              col.err(
                  f"{ap}.target",
                  "invalid_rpc_target",
                  f"rpc target '{target}' must match"
                  " 'rpc:<plugin>:<kind>:<action>'",
              )
      if door == "one_way":
        one_way_actions.add(aname)
        cfm = adef.get("confirm")
        if not isinstance(cfm, dict):
          col.err(
              f"{ap}.confirm",
              "missing_confirm",
              f"one_way action '{aname}' must declare confirm metadata",
              "Add confirm: { title, summary, blast_radius, confirm_label } and"
              " a confirm_gate atom.",
          )
        else:
          _check_exact_keys(
              cfm,
              frozenset({
                  "title",
                  "summary",
                  "blast_radius",
                  "confirm_label",
                  "cancel_label",
                  "tone",
              }),
              f"{ap}.confirm",
              col,
              required=frozenset(
                  {"title", "summary", "blast_radius", "confirm_label"}
              ),
          )
          for ck in ("title", "summary", "blast_radius", "confirm_label"):
            _require_str(cfm, ck, f"{ap}.confirm", col)
          for ck in (
              "title",
              "summary",
              "blast_radius",
              "confirm_label",
              "cancel_label",
          ):
            if isinstance(cfm.get(ck), str) and "$overlay" in cfm[ck]:
              col.err(
                  f"{ap}.confirm.{ck}",
                  "forbidden_overlay_confirm",
                  "one_way confirm text must use literal canonical fields,"
                  " never $overlay",
              )

  # Atoms + dashboard UX checks
  atoms = spec.get("atoms")
  gated_one_way: set[str] = set()
  kpis_by_region: dict[str, int] = {}
  primary_btns_by_region: dict[str, int] = {}
  filter_bars_by_region: dict[str, int] = {}
  primary_focal_count = 0
  seen_atom_ids: set[str] = set()
  total_atoms = 0

  def _walk_atoms(
      atom_list: list[Any],
      prefix: str,
      depth: int,
      section_depth: int,
      region_scope: str,
  ) -> None:
    nonlocal primary_focal_count, total_atoms
    if depth > MAX_VIEW_DEPTH:
      col.err(
          prefix,
          "depth_exceeded",
          f"ViewSpec atom nesting depth {depth} exceeds maximum"
          f" {MAX_VIEW_DEPTH}",
      )
      return
    for idx, atom in enumerate(atom_list):
      ap = f"{prefix}[{idx}]"
      total_atoms += 1
      if not isinstance(atom, dict):
        col.err(ap, "invalid_type", "atom must be an object")
        continue
      kind = atom.get("kind")
      region = atom.get("region")
      if region is not None and region not in VIEW_REGIONS:
        col.err(
            f"{ap}.region",
            "invalid_region",
            f"region {region!r} must be in {sorted(VIEW_REGIONS)}",
        )
      reg_key = region_scope or str(region or "main")
      aid = atom.get("id")
      if aid is not None:
        if not _is_ident(aid):
          col.err(
              f"{ap}.id",
              "invalid_identifier",
              f"atom id {aid!r} must match [A-Za-z0-9_-]{{1,64}}",
          )
        elif aid in seen_atom_ids:
          col.err(f"{ap}.id", "E_DUPLICATE_ID", f"duplicate atom id '{aid}'")
        else:
          seen_atom_ids.add(aid)

      def _req_src(
          field: str = "source",
          cur_atom: dict[str, Any] = atom,
          atom_path: str = ap,
      ) -> None:
        """Verifies that an atom references a declared source."""
        s = cur_atom.get(field)
        if not isinstance(s, str) or s not in sources:
          col.err(
              f"{atom_path}.{field}",
              "unknown_source",
              f"unknown source {s!r}",
              "Declare the source in $.sources first.",
          )

      if kind == "metric_chip":
        kpis_by_region[reg_key] = kpis_by_region.get(reg_key, 0) + 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "label",
                "source",
                "agg",
                "value_path",
                "unit",
                "explain",
                "tone",
                "empty_label",
            }),
            ap,
            col,
            required=frozenset({
                "kind",
                "label",
                "source",
                "agg",
                "unit",
                "explain",
                "empty_label",
            }),
        )
        _req_src()
        _require_str(atom, "label", ap, col)
        agg = atom.get("agg")
        if agg not in METRIC_AGGS:
          col.err(
              f"{ap}.agg",
              "invalid_agg",
              f"agg {agg!r} must be in {sorted(METRIC_AGGS)}",
          )
        elif agg != "count":
          if atom.get("value_path") is None:
            col.err(
                f"{ap}.value_path",
                "missing_value_path",
                f"agg '{agg}' requires value_path",
            )
          else:
            _check_binding_path(
                atom.get("value_path"), f"{ap}.value_path", col, params=params
            )
        elif atom.get("value_path") is not None:
          _check_binding_path(
              atom.get("value_path"), f"{ap}.value_path", col, params=params
          )
        _require_str(
            atom,
            "unit",
            ap,
            col,
            code="missing_unit",
            hint="State the exact unit (e.g. 'tasks', 'ms', '%').",
        )
        _require_str(
            atom,
            "explain",
            ap,
            col,
            code="missing_explain",
            hint="State the formula, filter, and window (explain-the-number).",
        )
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")

      elif kind == "sparkline":
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "value_path",
                "label",
                "unit",
                "explain",
                "tone",
                "fill",
                "show_min_max",
                "empty_label",
            }),
            ap,
            col,
            required=frozenset({
                "kind",
                "source",
                "value_path",
                "label",
                "unit",
                "explain",
                "empty_label",
            }),
        )
        _req_src()
        _check_binding_path(
            atom.get("value_path"), f"{ap}.value_path", col, params=params
        )
        _require_str(atom, "label", ap, col)
        _require_str(atom, "unit", ap, col, code="missing_unit")
        _require_str(atom, "explain", ap, col, code="missing_explain")
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")

      elif kind == "chart":
        primary_focal_count += 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "label",
                "unit",
                "explain",
                "chart_type",
                "x_path",
                "y_path",
                "series_path",
                "series",
                "y_scale",
                "empty_label",
            }),
            ap,
            col,
            required=frozenset({
                "kind",
                "source",
                "label",
                "unit",
                "explain",
                "x_path",
                "empty_label",
            }),
        )
        _req_src()
        _require_str(atom, "label", ap, col)
        _require_str(atom, "unit", ap, col, code="missing_unit")
        _require_str(atom, "explain", ap, col, code="missing_explain")
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")
        _check_binding_path(
            atom.get("x_path"), f"{ap}.x_path", col, params=params
        )
        ctype = atom.get("chart_type", "line")
        if isinstance(ctype, str) and ctype.lower() in ANTIPATTERN_CHART_TYPES:
          col.err(
              f"{ap}.chart_type",
              "chart_antipattern",
              f"chart_type '{ctype}' is a rejected perceptual encoding"
              " (Cleveland"
              " & McGill / Few)",
              "Use 'bar' (zero baseline), 'line', or 'area' on a common aligned"
              " scale.",
          )
        elif ctype not in CHART_TYPES:
          col.err(
              f"{ap}.chart_type",
              "invalid_chart_type",
              f"chart_type must be in {sorted(CHART_TYPES)}",
          )
        yscale = atom.get("y_scale", "linear")
        if yscale not in CHART_Y_SCALES:
          col.err(
              f"{ap}.y_scale",
              "invalid_y_scale",
              "y_scale must be 'linear' or 'log'",
          )
        if atom.get("series_path") is not None:
          _check_binding_path(
              atom.get("series_path"), f"{ap}.series_path", col, params=params
          )
        series = atom.get("series", [])
        if not isinstance(series, list):
          col.err(f"{ap}.series", "invalid_type", "'series' must be an array")
          series = []
        if atom.get("y_path") is not None:
          _check_binding_path(
              atom.get("y_path"), f"{ap}.y_path", col, params=params
          )
        elif not series:
          col.err(
              ap,
              "missing_chart_series",
              "chart requires either 'y_path' or non-empty 'series'",
          )
        if len(series) > MAX_CHART_SERIES:
          col.err(
              f"{ap}.series",
              "too_many_chart_series",
              f"chart declares {len(series)} series; maximum is"
              f" {MAX_CHART_SERIES}",
              "Collapse tail categories into 'Other' (--imp-chart-8) or facet"
              " into small multiples.",
          )
        for si, sitem in enumerate(series):
          sp = f"{ap}.series[{si}]"
          if not isinstance(sitem, dict):
            col.err(sp, "invalid_type", "series entry must be an object")
            continue
          _check_exact_keys(
              sitem,
              frozenset({"key", "label", "value_path", "tone"}),
              sp,
              col,
              required=frozenset({"key", "label", "value_path"}),
          )
          _require_str(sitem, "key", sp, col)
          _require_str(sitem, "label", sp, col)
          _check_binding_path(
              sitem.get("value_path"), f"{sp}.value_path", col, params=params
          )

      elif kind == "table":
        primary_focal_count += 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "row_key",
                "columns",
                "select_as",
                "empty_label",
            }),
            ap,
            col,
            required=frozenset(
                {"kind", "source", "row_key", "columns", "empty_label"}
            ),
        )
        _req_src()
        _check_binding_path(
            atom.get("row_key"), f"{ap}.row_key", col, params=params
        )
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")
        cols = atom.get("columns")
        if not isinstance(cols, list) or not cols:
          col.err(
              f"{ap}.columns",
              "empty_columns",
              "table must declare at least 1 column",
          )
        else:
          for ci, cdef in enumerate(cols):
            cp = f"{ap}.columns[{ci}]"
            if not isinstance(cdef, dict):
              col.err(cp, "invalid_type", "column must be an object")
              continue
            _check_exact_keys(
                cdef,
                frozenset(
                    {"key", "label", "path", "format", "numeric", "empty_label"}
                ),
                cp,
                col,
                required=frozenset({"key", "label", "path"}),
            )
            _require_str(cdef, "key", cp, col)
            _require_str(cdef, "label", cp, col)
            _check_binding_path(
                cdef.get("path"), f"{cp}.path", col, params=params
            )
            fmt = cdef.get("format")
            if fmt is not None and fmt not in VALUE_FORMATS:
              col.err(
                  f"{cp}.format",
                  "invalid_format",
                  f"format must be in {sorted(VALUE_FORMATS)}",
              )
            elif fmt in NUMERIC_FORMATS and not _is_true(cdef.get("numeric")):
              col.warn(
                  f"{cp}.numeric",
                  "numeric_alignment",
                  f"column with numeric format '{fmt}' should set numeric: true"
                  " for right-aligned tabular-nums",
              )

      elif kind == "feed":
        primary_focal_count += 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "row_key",
                "author",
                "avatar_text",
                "timestamp",
                "body",
                "role",
                "chips",
                "unread",
                "empty_label",
                "select_as",
            }),
            ap,
            col,
            required=frozenset(
                {"kind", "source", "row_key", "author", "body", "empty_label"}
            ),
        )
        _req_src()
        for pk in ("row_key", "author", "body"):
          _check_binding_path(atom.get(pk), f"{ap}.{pk}", col, params=params)
        for optk in ("avatar_text", "timestamp", "role", "unread"):
          if atom.get(optk) is not None:
            _check_binding_path(
                atom.get(optk), f"{ap}.{optk}", col, params=params
            )
        feed_chips = atom.get("chips", [])
        if (
            isinstance(feed_chips, list)
            and len(feed_chips) > MAX_FEED_CHIPS_WARN
        ):
          col.warn(
              f"{ap}.chips",
              "row_chip_sprawl",
              f"feed declares {len(feed_chips)} chips per row; recommended"
              f" ceiling is {MAX_FEED_CHIPS_WARN} (move extra metadata to"
              " detail/disclosure)",
          )
        for ci, chip in enumerate(feed_chips):
          _check_binding_path(chip, f"{ap}.chips[{ci}]", col, params=params)
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")

      elif kind == "list":
        primary_focal_count += 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "row_key",
                "primary",
                "secondary",
                "badge",
                "empty_label",
                "select_as",
                "row_actions",
            }),
            ap,
            col,
            required=frozenset(
                {"kind", "source", "row_key", "primary", "empty_label"}
            ),
        )
        _req_src()
        _check_binding_path(
            atom.get("row_key"), f"{ap}.row_key", col, params=params
        )
        _check_binding_path(
            atom.get("primary"), f"{ap}.primary", col, params=params
        )
        for optk in ("secondary", "badge"):
          if atom.get(optk) is not None:
            _check_binding_path(
                atom.get(optk), f"{ap}.{optk}", col, params=params
            )
        _require_str(atom, "empty_label", ap, col, code="missing_empty_label")
        row_actions = atom.get("row_actions", [])
        if (
            isinstance(row_actions, list)
            and len(row_actions) > MAX_LIST_ROW_ACTIONS
        ):
          col.err(
              f"{ap}.row_actions",
              "row_actions_overflow",
              f"list declares {len(row_actions)} inline row_actions; maximum is"
              f" {MAX_LIST_ROW_ACTIONS} to keep rows <="
              f" {MAX_DESKTOP_ROW_HEIGHT_PX}px desktop / <="
              f" {MAX_MOBILE_ROW_HEIGHT_PX}px mobile",
              "Keep <= 2 primary inline row actions (<= 1 on mobile) and move"
              " secondary actions into the detail drawer/sheet.",
          )
        for ri, raid in enumerate(row_actions):
          if raid not in actions:
            col.err(
                f"{ap}.row_actions[{ri}]",
                "unknown_action",
                f"unknown action {raid!r}",
            )
          elif raid in one_way_actions:
            col.err(
                f"{ap}.row_actions[{ri}]",
                "unconfirmed_one_way",
                f"one_way action '{raid}' must be invoked via confirm_gate, not"
                " bare list row_actions",
            )

      elif kind == "board":
        primary_focal_count += 1
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "row_key",
                "lane_path",
                "lanes",
                "card_title",
                "card_meta",
                "move_action",
                "select_as",
                "empty_lane_label",
            }),
            ap,
            col,
            required=frozenset(
                {
                    "kind",
                    "source",
                    "row_key",
                    "lane_path",
                    "lanes",
                    "card_title",
                }
            ),
        )
        _req_src()
        for pk in ("row_key", "lane_path", "card_title"):
          _check_binding_path(atom.get(pk), f"{ap}.{pk}", col, params=params)
        if atom.get("card_meta") is not None:
          _check_binding_path(
              atom.get("card_meta"), f"{ap}.card_meta", col, params=params
          )
        lanes = atom.get("lanes")
        if not isinstance(lanes, list) or not lanes:
          col.err(
              f"{ap}.lanes", "empty_lanes", "board must declare at least 1 lane"
          )
        else:
          if len(lanes) > MAX_BOARD_LANES:
            col.warn(
                f"{ap}.lanes",
                "too_many_lanes",
                f"board has {len(lanes)} lanes; keep <= {MAX_BOARD_LANES}",
            )
          for li, lane in enumerate(lanes):
            lp = f"{ap}.lanes[{li}]"
            if not isinstance(lane, dict):
              col.err(lp, "invalid_type", "lane must be an object")
              continue
            _check_exact_keys(
                lane,
                frozenset({"id", "label", "tone"}),
                lp,
                col,
                required=frozenset({"id", "label"}),
            )
            _require_str(lane, "id", lp, col)
            _require_str(lane, "label", lp, col)
        if not _is_non_empty_str(atom.get("empty_lane_label")):
          col.warn(
              f"{ap}.empty_lane_label",
              "missing_empty_label",
              "set empty_lane_label for empty board lanes",
          )
        maid = atom.get("move_action")
        if maid is not None:
          if maid not in actions:
            col.err(
                f"{ap}.move_action",
                "unknown_action",
                f"unknown move_action {maid!r}",
            )
          elif actions[maid].get("door") != "two_way":
            col.err(
                f"{ap}.move_action",
                "door_mismatch",
                f"board move_action '{maid}' must be two_way",
            )

      elif kind == "kv":
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "bind",
                "title",
                "fields",
                "empty_label",
            }),
            ap,
            col,
            required=frozenset({"kind", "fields"}),
        )
        if atom.get("source") is not None:
          _req_src()
        elif atom.get("bind") is not None:
          _check_binding_path(
              atom.get("bind"), f"{ap}.bind", col, params=params
          )
        else:
          col.err(
              ap,
              "missing_binding",
              "kv atom requires either 'source' or 'bind'",
          )
        fields = atom.get("fields")
        if not isinstance(fields, list) or not fields:
          col.err(
              f"{ap}.fields",
              "empty_field",
              "kv atom requires non-empty 'fields'",
          )
        else:
          for fi, fld in enumerate(fields):
            fp = f"{ap}.fields[{fi}]"
            if not isinstance(fld, dict):
              col.err(fp, "invalid_type", "kv field must be an object")
              continue
            _check_exact_keys(
                fld,
                frozenset({"label", "path", "format", "empty_label"}),
                fp,
                col,
                required=frozenset({"label", "path"}),
            )
            _require_str(fld, "label", fp, col)
            _check_binding_path(
                fld.get("path"), f"{fp}.path", col, params=params
            )
            if (
                fld.get("format") is not None
                and fld.get("format") not in VALUE_FORMATS
            ):
              col.err(
                  f"{fp}.format",
                  "invalid_format",
                  f"format must be in {sorted(VALUE_FORMATS)}",
              )
        if not _is_non_empty_str(atom.get("empty_label")):
          col.warn(
              f"{ap}.empty_label",
              "missing_empty_label",
              "set empty_label for unselected/empty kv state",
          )

      elif kind == "filter_bar":
        filter_bars_by_region[reg_key] = (
            filter_bars_by_region.get(reg_key, 0) + 1
        )
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "source",
                "search_param",
                "placeholder",
                "filters",
                "sort_param",
                "sort_options",
            }),
            ap,
            col,
        )
        if atom.get("source") is not None:
          _req_src()
        for pkey in ("search_param", "sort_param"):
          pv = atom.get(pkey)
          if pv is not None and pv not in params:
            col.err(f"{ap}.{pkey}", "unknown_param", f"unknown {pkey} {pv!r}")
        bar_filters = atom.get("filters", [])
        if (
            isinstance(bar_filters, list)
            and len(bar_filters) > MAX_FILTERS_PER_BAR_WARN
        ):
          col.warn(
              f"{ap}.filters",
              "filter_bar_sprawl",
              f"filter_bar declares {len(bar_filters)} filters; recommended"
              f" ceiling is {MAX_FILTERS_PER_BAR_WARN} to stay on a single row",
          )
        for fi, fitem in enumerate(bar_filters):
          fp = f"{ap}.filters[{fi}]"
          if not isinstance(fitem, dict):
            col.err(fp, "invalid_type", "filter item must be an object")
            continue
          _check_exact_keys(
              fitem,
              frozenset(
                  {"param", "label", "options", "source", "from_source_field"}
              ),
              fp,
              col,
              required=frozenset({"param", "label"}),
          )
          if fitem.get("param") not in params:
            col.err(
                f"{fp}.param",
                "unknown_param",
                f"unknown filter param {fitem.get('param')!r}",
            )
          _require_str(fitem, "label", fp, col)
          if fitem.get("source") is not None:
            _req_src("source", fitem, fp)
          if fitem.get("from_source_field") is not None:
            _check_binding_path(
                fitem.get("from_source_field"),
                f"{fp}.from_source_field",
                col,
                params=params,
            )

      elif kind == "text":
        _check_exact_keys(
            atom,
            frozenset(
                {
                    "kind",
                    "id",
                    "region",
                    "variant",
                    "template",
                    "title",
                    "tone",
                    "source",
                    "value_path",
                }
            ),
            ap,
            col,
            required=frozenset({"kind", "variant", "template"}),
        )
        if atom.get("variant") not in TEXT_VARIANTS:
          col.err(
              f"{ap}.variant",
              "invalid_variant",
              f"text variant must be in {sorted(TEXT_VARIANTS)}",
          )
        _require_str(atom, "template", ap, col)
        t_src, t_vp = atom.get("source"), atom.get("value_path")
        if t_src is not None and t_vp is not None:
          _req_src()
          _check_binding_path(t_vp, f"{ap}.value_path", col, params=params)
        elif t_src is not None or t_vp is not None:
          col.err(
              ap,
              "missing_binding",
              "text atom must specify both 'source' and 'value_path' together",
          )

      elif kind == "button":
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "label",
                "action_id",
                "args",
                "variant",
                "icon",
            }),
            ap,
            col,
            required=frozenset({"kind", "label", "action_id"}),
        )
        _require_str(atom, "label", ap, col)
        baid = atom.get("action_id")
        if baid not in actions:
          col.err(
              f"{ap}.action_id", "unknown_action", f"unknown action_id {baid!r}"
          )
        elif baid in one_way_actions:
          col.err(
              f"{ap}.action_id",
              "unconfirmed_one_way",
              f"one_way action '{baid}' cannot bind to a plain button; use"
              " confirm_gate",
              "Replace kind: 'button' with kind: 'confirm_gate' for"
              " irreversible"
              " actions.",
          )
        if str(atom.get("variant", "")).strip().lower() == "primary":
          primary_btns_by_region[reg_key] = (
              primary_btns_by_region.get(reg_key, 0) + 1
          )

      elif kind == "confirm_gate":
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "action_id",
                "trigger_label",
                "title",
                "summary",
                "blast_radius",
                "confirm_label",
                "cancel_label",
                "tone",
            }),
            ap,
            col,
            required=frozenset({
                "kind",
                "action_id",
                "trigger_label",
                "title",
                "summary",
                "blast_radius",
                "confirm_label",
            }),
        )
        for ck in (
            "trigger_label",
            "title",
            "summary",
            "blast_radius",
            "confirm_label",
        ):
          _require_str(atom, ck, ap, col)
        for ck in (
            "trigger_label",
            "title",
            "summary",
            "blast_radius",
            "confirm_label",
            "cancel_label",
        ):
          if isinstance(atom.get(ck), str) and "$overlay" in atom[ck]:
            col.err(
                f"{ap}.{ck}",
                "forbidden_overlay_confirm",
                "confirm_gate text must use literal canonical fields, never"
                " $overlay",
            )
        caid = atom.get("action_id")
        if caid not in actions:
          col.err(
              f"{ap}.action_id",
              "unknown_action",
              f"unknown confirm_gate action_id {caid!r}",
          )
        elif actions[caid].get("door") != "one_way":
          col.err(
              f"{ap}.action_id",
              "door_mismatch",
              f"confirm_gate action '{caid}' must be one_way",
          )
        else:
          gated_one_way.add(caid)

      elif kind == "section":
        _check_exact_keys(
            atom,
            frozenset({
                "kind",
                "id",
                "region",
                "title",
                "open",
                "layout",
                "columns",
                "atoms",
            }),
            ap,
            col,
            required=frozenset({"kind", "title", "atoms"}),
        )
        _require_str(atom, "title", ap, col)
        if "open" in atom and not _is_bool(atom["open"]):
          col.err(f"{ap}.open", "invalid_type", "'open' must be a boolean")
        if "layout" in atom and atom["layout"] not in ("stack", "grid"):
          col.err(
              f"{ap}.layout",
              "invalid_layout",
              "section layout must be 'stack' or 'grid'",
          )
        cols = atom.get("columns")
        if cols is not None and (
            not _is_int(cols) or not (1 <= cols <= MAX_SECTION_COLUMNS)
        ):
          col.err(
              f"{ap}.columns",
              "invalid_columns",
              f"section columns must be in 1..={MAX_SECTION_COLUMNS}",
          )
        next_sec = section_depth + 1
        if next_sec > MAX_SECTION_NESTING_DEPTH:
          col.err(
              ap,
              "nested_section_depth",
              f"section nesting depth {next_sec} exceeds maximum"
              f" {MAX_SECTION_NESTING_DEPTH}",
          )
        kids = atom.get("atoms")
        if not isinstance(kids, list) or not kids:
          col.err(
              f"{ap}.atoms",
              "empty_atoms",
              "section must contain at least 1 atom",
          )
        else:
          _walk_atoms(kids, f"{ap}.atoms", depth + 1, next_sec, region_scope)

      elif kind == "tabs":
        _check_exact_keys(
            atom,
            frozenset({"kind", "id", "region", "param", "default_tab", "tabs"}),
            ap,
            col,
            required=frozenset({"kind", "tabs"}),
        )
        tparam = atom.get("param")
        if tparam is not None and (
            not isinstance(tparam, str) or tparam not in params
        ):
          col.err(
              f"{ap}.param", "unknown_param", f"unknown tabs param {tparam!r}"
          )
        tab_list = atom.get("tabs")
        seen_tabs: set[str] = set()
        if not isinstance(tab_list, list) or not tab_list:
          col.err(
              f"{ap}.tabs",
              "empty_tabs",
              "tabs atom must declare at least 1 tab",
          )
        else:
          if len(tab_list) > MAX_VIEW_TABS:
            col.err(
                f"{ap}.tabs",
                "too_many_tabs",
                f"tabs atom declares {len(tab_list)} tabs; maximum is"
                f" {MAX_VIEW_TABS}",
            )
          base_focal = primary_focal_count
          max_tab_focal = 0
          for ti, tab in enumerate(tab_list):
            tp = f"{ap}.tabs[{ti}]"
            if not isinstance(tab, dict):
              col.err(tp, "invalid_type", "tab must be an object")
              continue
            _check_exact_keys(
                tab,
                frozenset({"id", "label", "atoms"}),
                tp,
                col,
                required=frozenset({"id", "label", "atoms"}),
            )
            tid_raw = tab.get("id")
            if not _is_ident(tid_raw):
              col.err(f"{tp}.id", "invalid_identifier", "invalid tab id")
              tid = f"tab_{ti}"
            else:
              tid = str(tid_raw)
              if tid in seen_tabs:
                col.err(
                    f"{tp}.id", "duplicate_tab", f"duplicate tab id '{tid}'"
                )
              else:
                seen_tabs.add(tid)
            _require_str(tab, "label", tp, col)
            tkids = tab.get("atoms")
            if not isinstance(tkids, list) or not tkids:
              col.err(
                  f"{tp}.atoms",
                  "empty_atoms",
                  "tab must contain at least 1 atom",
              )
            else:
              primary_focal_count = 0
              _walk_atoms(
                  tkids,
                  f"{tp}.atoms",
                  depth + 1,
                  section_depth,
                  f"{reg_key}:tab:{tid}",
              )
              max_tab_focal = max(max_tab_focal, primary_focal_count)
          primary_focal_count = base_focal + max_tab_focal
        dtab = atom.get("default_tab")
        if dtab is not None and (
            not isinstance(dtab, str) or dtab not in seen_tabs
        ):
          col.err(
              f"{ap}.default_tab",
              "unknown_tab",
              f"default_tab {dtab!r} does not match any tab id",
          )

      elif kind == "action_bar":
        _check_exact_keys(
            atom,
            frozenset({"kind", "id", "region", "label", "items"}),
            ap,
            col,
            required=frozenset({"kind", "items"}),
        )
        if atom.get("label") is not None and not isinstance(atom["label"], str):
          col.err(f"{ap}.label", "invalid_type", "'label' must be a string")
        ab_items = atom.get("items")
        if not isinstance(ab_items, list) or not ab_items:
          col.err(
              f"{ap}.items",
              "empty_actions",
              "action_bar must declare at least 1 item",
          )
        else:
          if len(ab_items) > MAX_ACTION_BAR_ITEMS:
            col.err(
                f"{ap}.items",
                "too_many_actions",
                f"action_bar declares {len(ab_items)} items; maximum is"
                f" {MAX_ACTION_BAR_ITEMS}",
            )
          for ii, item in enumerate(ab_items):
            ip = f"{ap}.items[{ii}]"
            if not isinstance(item, dict):
              col.err(ip, "invalid_type", "action_bar item must be an object")
              continue
            _check_exact_keys(
                item,
                frozenset({
                    "action_id",
                    "label",
                    "args",
                    "variant",
                    "icon",
                    "confirm",
                }),
                ip,
                col,
                required=frozenset({"action_id"}),
            )
            if item.get("label") is not None:
              _require_str(item, "label", ip, col)
            if item.get("args") is not None and not isinstance(
                item["args"], dict
            ):
              col.err(f"{ip}.args", "invalid_type", "'args' must be an object")
            iaid = item.get("action_id")
            if not isinstance(iaid, str) or iaid not in actions:
              col.err(
                  f"{ip}.action_id",
                  "unknown_action",
                  f"unknown action_id {iaid!r}",
              )
            elif actions[iaid].get("door") == "one_way":
              if item.get("confirm") is not None:
                _validate_confirm_spec(
                    item["confirm"], f"{ip}.confirm", iaid, col
                )
              gated_one_way.add(iaid)
            elif item.get("confirm") is not None:
              col.err(
                  f"{ip}.confirm",
                  "door_mismatch",
                  f"confirm override is only valid on one_way actions"
                  f" ('{iaid}')",
              )
            if str(item.get("variant", "")).strip().lower() == "primary":
              primary_btns_by_region[reg_key] = (
                  primary_btns_by_region.get(reg_key, 0) + 1
              )

      else:
        col.err(
            f"{ap}.kind",
            "schema_error",
            f"unknown ViewAtom kind {kind!r}",
            "Allowed kinds: list, feed, table, board, kv, sparkline, chart,"
            " filter_bar, metric_chip, text, button, confirm_gate, section,"
            " tabs, action_bar.",
        )

  if not isinstance(atoms, list) or not atoms:
    col.err(
        f"{path}.atoms", "empty_atoms", "ViewSpec must contain at least 1 atom"
    )
  else:
    _walk_atoms(atoms, f"{path}.atoms", 1, 0, "")
    if total_atoms > MAX_VIEW_ATOMS:
      col.err(
          f"{path}.atoms",
          "too_many_atoms",
          f"ViewSpec declares {total_atoms} atoms; maximum is {MAX_VIEW_ATOMS}",
      )

  for reg_key, count in sorted(kpis_by_region.items()):
    if count > MAX_KPIS_PER_STRIP:
      col.err(
          f"{path}.atoms",
          "kpi_strip_overflow",
          f"region '{reg_key}' declares {count} metric_chip tiles; maximum is"
          f" {MAX_KPIS_PER_STRIP}",
          "Keep <= 6 headline KPIs per strip and move secondary metrics to"
          " table/detail.",
      )
  for reg_key, count in sorted(primary_btns_by_region.items()):
    if count > 1:
      col.err(
          f"{path}.atoms",
          "multiple_primary_ctas",
          f"region '{reg_key}' declares {count} primary buttons; at most 1"
          " primary CTA is allowed",
          "Demote secondary triggers to 'secondary', 'outline', or 'ghost'.",
      )
  for reg_key, count in sorted(filter_bars_by_region.items()):
    if count > MAX_FILTER_BARS_PER_REGION:
      col.err(
          f"{path}.atoms",
          "stacked_filter_bars",
          f"region '{reg_key}' declares {count} filter_bar atoms; maximum is"
          f" {MAX_FILTER_BARS_PER_REGION} (keep >="
          f" {int(MIN_MOBILE_CONTENT_RATIO * 100)}% mobile / >="
          f" {int(MIN_DESKTOP_CONTENT_RATIO * 100)}% desktop content height)",
          "Merge narrowing controls into one single-row filter_bar.",
      )
  if primary_focal_count > MAX_PRIMARY_REGIONS_WARN:
    col.warn(
        f"{path}.atoms",
        "cognitive_density",
        f"ViewSpec declares {primary_focal_count} primary focal regions;"
        f" recommended ceiling is {MAX_PRIMARY_REGIONS_WARN}",
    )
  for aname in sorted(one_way_actions - gated_one_way):
    col.err(
        f"{path}.actions.{aname}",
        "unconfirmed_one_way",
        f"one_way action '{aname}' has no matching confirm_gate atom",
        "Add a kind: 'confirm_gate' atom referencing this action_id or remove"
        " the unused action.",
    )

  has_write_actions = any(
      isinstance(a, dict) and a.get("door") in ("two_way", "one_way")
      for a in actions.values()
  )
  return {
      "bytes": byte_len,
      "atoms": total_atoms,
      "sources": len(sources),
      "actions": len(actions),
      "tainted": tainted,
      "store_ids": sorted(store_ids),
      "has_write_actions": has_write_actions,
  }


# --- 2. `UiDocument` (`imp.doc@1`) validator ---


def _is_valid_node_id(raw: Any) -> bool:
  return (
      isinstance(raw, str)
      and len(raw) <= MAX_NODE_ID_LEN
      and raw not in PROTO_SEGMENTS
      and bool(NODE_ID_RE.fullmatch(raw))
  )


def _is_valid_doc_id(raw: Any) -> bool:
  return (
      isinstance(raw, str)
      and 1 <= len(raw) <= MAX_DOC_ID_LEN
      and raw not in PROTO_SEGMENTS
      and all(_is_valid_node_id(seg) for seg in raw.split("."))
  )


def _is_valid_command_id(raw: Any) -> bool:
  """Validates a dotted lowercase DeclarativeCommand identifier."""
  if not isinstance(raw, str) or raw in PROTO_SEGMENTS:
    return False
  if raw in ("ui.inspect", "ui.act", "ui.call"):
    return False
  segs = raw.split(".")
  if len(segs) < 2:
    return False
  for seg in segs:
    if (
        not seg
        or seg in PROTO_SEGMENTS
        or not ("a" <= seg[0] <= "z")
        or not all(
            ("a" <= c <= "z") or c.isdigit() or c in "_-" for c in seg[1:]
        )
    ):
      return False
  tool_len = len(raw.replace(".", "__"))
  return 2 <= tool_len <= 64


def _is_valid_prop_key(key: str) -> bool:
  if key in PROTO_SEGMENTS or not PROP_KEY_RE.fullmatch(key):
    return False
  low = key.lower()
  if len(low) > 2 and low.startswith("on") and low[2:].isalpha():
    return False
  return low not in DISALLOWED_PROP_KEYS


def _is_url_prop_key(key: str) -> bool:
  low = key.lower()
  for suf in ("href", "src", "url", "action", "formaction", "poster"):
    if low.endswith(suf):
      idx = len(key) - len(suf)
      if idx == 0 or key[idx - 1].isalpha() or key[idx - 1] in "_-":
        return True
  return False


def _is_safe_url(raw: str) -> bool:
  """Validates a URL property against safe relative and http(s)/mailto rules."""
  t = raw.strip()
  if (
      not t
      or any(ord(c) <= 0x1F or ord(c) == 0x7F for c in t)
      or t.startswith("\\")
  ):
    return False
  if t.startswith("/"):
    return len(t) == 1 or t[1] not in ("/", "\\")
  if t in (".", "..") or t.startswith(("./", "../", "?", "#")):
    return True
  if ":" in t:
    colon = t.index(":")
    scheme = t[:colon]
    if (
        scheme
        and scheme[0].isalpha()
        and all(c.isalnum() or c in "+.-" for c in scheme[1:])
    ):
      low = scheme.lower()
      rest = t[colon + 1 :]
      if low in ("http", "https"):
        return (
            rest.startswith("//")
            and len(rest) > 2
            and rest[2] not in ("/", "\\", "?", "#")
        )
      return low == "mailto" and bool(rest)
    delims = [t.index(d) for d in ("/", "?", "#") if d in t]
    return bool(delims) and min(delims) < colon
  return True


BINDING_HINT = (
    'Use {"$ref": "<scope>.<path>"}'
    " (query|node|item|form|param|local|args|event|sync) or"
    ' {"$fn": "eq|ne|gt|gte|lt|lte|in|and|or|not|if|coalesce|count|get",'
    ' "args": [...]}.'
)
CALL_METHOD_RE = re.compile(
    r"^[A-Za-z][A-Za-z0-9_-]*(?:\.[A-Za-z][A-Za-z0-9_-]*)+$"
)
REF_KEYS = frozenset({"$ref", "fallback", "format", "unit", "tz"})
FN_KEYS = frozenset({"$fn", "args"})
SCALAR_FILTER_OPS = frozenset({"eq", "ne", "lt", "lte", "gt", "gte", "like"})


def _is_valid_call_method(method: Any) -> bool:
  return (
      isinstance(method, str)
      and len(method) <= 128
      and bool(CALL_METHOD_RE.fullmatch(method))
      and all(seg not in PROTO_SEGMENTS for seg in method.split("."))
  )


def _ok_dotted_path(raw: Any, max_segs: int, *, require_scope: bool) -> bool:
  if not isinstance(raw, str) or not raw:
    return False
  segs = raw.split(".")
  return (
      (2 if require_scope else 1) <= len(segs) <= max_segs
      and (not require_scope or segs[0] in BINDING_SCOPES)
      and all(bool(s) and s not in PROTO_SEGMENTS for s in segs)
  )


def _is_valid_node_order_field(field: Any) -> bool:
  if not isinstance(field, str):
    return False
  if field in ("updated_at", "id"):
    return True
  return field.startswith("body.") and all(
      bool(s) and s not in PROTO_SEGMENTS for s in field.split(".")
  )


def _is_sql_scalar(val: Any) -> bool:
  if val is None or isinstance(val, (bool, str, int)):
    return True
  return isinstance(val, float) and math.isfinite(val)


def _is_camel_aria_prop(key: str) -> bool:
  return len(key) > 4 and key.startswith("aria") and "A" <= key[4] <= "Z"


def _is_binding_expr(val: Any) -> bool:
  return isinstance(val, dict) and ("$ref" in val or "$fn" in val)


def _check_doc_literal(
    val: Any,
    depth: int,
    *,
    queries: set[str],
    params: set[str],
    in_each: bool,
    allow_nested: bool,
) -> tuple[str, str] | None:
  """Validates a literal JSON value inside a UiDocument prop or arg map."""
  if depth > 8:
    return ("literal exceeds max nesting depth 8", BINDING_HINT)
  if isinstance(val, float) and not math.isfinite(val):
    return ("non-finite number in binding or prop", BINDING_HINT)
  def _step(child: Any) -> tuple[str, str] | None:
    if allow_nested and _is_binding_expr(child):
      return _check_binding_or_lit(
          child,
          0,
          queries=queries,
          params=params,
          in_each=in_each,
          allow_nested=allow_nested,
      )
    return _check_doc_literal(
        child,
        depth + 1,
        queries=queries,
        params=params,
        in_each=in_each,
        allow_nested=allow_nested,
    )

  if isinstance(val, list):
    for item in val:
      err = _step(item)
      if err is not None:
        return err
    return None
  if isinstance(val, dict):
    for k, v in val.items():
      if k in PROTO_SEGMENTS:
        return (f"prototype key '{k}' is forbidden", BINDING_HINT)
      if isinstance(k, str) and k.startswith("$"):
        msg = (
            f"nested binding key '{k}' is not evaluated inside literal props"
            if k in ("$ref", "$fn")
            else f"unknown binding operator '{k}'"
        )
        return (msg, BINDING_HINT)
      err = _step(v)
      if err is not None:
        return err
  return None


def _check_binding_or_lit(
    val: Any,
    depth: int,
    *,
    queries: set[str],
    params: set[str],
    in_each: bool,
    allow_nested: bool = False,
) -> tuple[str, str] | None:
  """Returns (message, hint) if a UiDocument BindingExpr or literal is bad."""
  if not _is_binding_expr(val):
    return _check_doc_literal(
        val,
        0,
        queries=queries,
        params=params,
        in_each=in_each,
        allow_nested=allow_nested,
    )
  has_ref = "$ref" in val
  has_fn = "$fn" in val
  if has_ref and has_fn:
    return ("binding cannot combine '$ref' and '$fn'", BINDING_HINT)
  if has_ref:
    if depth > MAX_BINDING_DEPTH:
      return ("binding exceeds max depth 3", BINDING_HINT)
    extra = [k for k in val if k not in REF_KEYS]
    if extra:
      return (
          f"unknown '$ref' field '{extra[0]}'",
          "Allowed '$ref' keys: $ref, fallback, format, unit, tz.",
      )
    ref = val.get("$ref")
    if not _ok_dotted_path(ref, MAX_BINDING_SEGMENTS, require_scope=True):
      return ("invalid '$ref' path", BINDING_HINT)
    segs = ref.split(".")
    if segs[0] == "query":
      qname = segs[1]
      if qname not in queries:
        return (
            f"binding references undeclared query '{qname}'",
            f"Declare 'queries.{qname}' or fix the '$ref' name.",
        )
      if len(segs) > 2 and not (segs[2].isascii() and segs[2].isdigit()):
        return (
            f"'query.{qname}' is an array of items, not an object"
            f" (got '.{segs[2]}')",
            f"Use 'query.{qname}' directly (or a numeric index like"
            f" 'query.{qname}.0').",
        )
    elif segs[0] == "param":
      rest = ref[len("param.") :]
      if segs[1] not in params and rest not in params:
        return (
            f"binding references undeclared param '{segs[1]}'",
            f'Declare \'params.{segs[1]}\': {{"default": ""}}.',
        )
    elif segs[0] == "item" and not in_each:
      return (
          f"'item.*' binding '{ref}' is only valid inside each.template",
          (
              "Move the binding inside 'each.template' or bind"
              " 'query.<name>.0.*'."
          ),
      )
    if "fallback" in val:
      fb_err = _check_doc_literal(
          val["fallback"],
          0,
          queries=queries,
          params=params,
          in_each=in_each,
          allow_nested=False,
      )
      if fb_err is not None:
        return fb_err
    for k in ("format", "unit", "tz"):
      if k in val and not isinstance(val[k], str):
        return (f"'$ref' field '{k}' must be a string", BINDING_HINT)
    return None
  extra = [k for k in val if k not in FN_KEYS]
  if extra:
    return (
        f"unknown '$fn' field '{extra[0]}'",
        "Allowed '$fn' keys: $fn, args.",
    )
  fn_name = val.get("$fn")
  args = val.get("args")
  if not isinstance(fn_name, str) or not isinstance(args, list):
    return ("'$fn' requires string '$fn' and array 'args'", BINDING_HINT)
  if depth >= MAX_BINDING_DEPTH:
    return ("binding exceeds max depth 3", BINDING_HINT)
  if fn_name not in BINDING_FNS:
    return (f"unknown binding function '{fn_name}'", BINDING_HINT)
  if len(args) > MAX_BINDING_ARGS:
    return (
        f"'$fn' args length {len(args)} exceeds {MAX_BINDING_ARGS}",
        BINDING_HINT,
    )
  for arg in args:
    err = _check_binding_or_lit(
        arg,
        depth + 1,
        queries=queries,
        params=params,
        in_each=in_each,
        allow_nested=False,
    )
    if err is not None:
      return err
  return None


def _scope_matches(pat: str, scope: str) -> bool:
  return (
      pat == "*"
      or pat == scope
      or (pat.endswith(":*") and scope.startswith(pat[:-1]))
  )


def _validate_query_read_scopes(
    mf: Any,
    scopes: set[str],
    path: str,
    col: _Collector,
    *,
    derive_missing_reads: bool,
) -> None:
  """Ensures a CapabilityManifest grants read access to every query scope."""
  if not isinstance(mf, dict) or not scopes:
    return
  raw_caps = mf.get("capabilities")
  caps = (
      [c for c in raw_caps if isinstance(c, str)]
      if isinstance(raw_caps, list)
      else []
  )
  raw_reads = mf.get("reads")
  reads = (
      [r for r in raw_reads if isinstance(r, str)]
      if isinstance(raw_reads, list)
      else None
  )
  for scope in sorted(scopes):
    cap_ok = any(
        c == "state.read"
        or (
            c.startswith("state.read:")
            and _scope_matches(c[len("state.read:") :], scope)
        )
        for c in caps
    )
    reads_ok = (
        any(_scope_matches(p, scope) for p in reads)
        if reads is not None
        else (derive_missing_reads and cap_ok)
    )
    if not cap_ok or not reads_ok:
      cap_hint = "state.read" if scope == "*" else f"state.read:{scope}"
      col.err(
          f"{path}.reads",
          "E_CAPABILITY_DENIED",
          f"capabilities do not grant read scope '{scope}' required by queries",
          f"Add '{cap_hint}' to capabilities and '{scope}' to"
          " capabilities.reads.",
      )


def _validate_confirm_intent(
    cfm: dict[str, Any], cpath: str, col: _Collector
) -> None:
  """Validates a UiDocument command UiConfirmIntent object."""
  _check_exact_keys(
      cfm,
      frozenset({"title", "summary", "target", "actionLabel", "tone"}),
      cpath,
      col,
      required=frozenset({"title", "summary"}),
  )
  _require_str(cfm, "title", cpath, col)
  _require_str(cfm, "summary", cpath, col)
  for opt in ("target", "actionLabel", "tone"):
    if cfm.get(opt) is not None and not isinstance(cfm[opt], str):
      col.err(
          f"{cpath}.{opt}", "E_INVALID_DOC", f"confirm '{opt}' must be a string"
      )


def _validate_capability_manifest(
    mf: Any,
    path: str,
    col: _Collector,
    *,
    tainted_override: bool = False,
    sandboxed: bool = False,
) -> bool:
  """Validates a CapabilityManifest under sandbox and taint rules."""
  if not isinstance(mf, dict):
    col.err(path, "invalid_type", "CapabilityManifest must be an object")
    return tainted_override
  _check_exact_keys(
      mf, frozenset({"capabilities", "reads", "writes", "tainted"}), path, col
  )
  tainted = tainted_override or _is_true(mf.get("tainted"))
  if (
      "tainted" in mf
      and mf["tainted"] is not None
      and not _is_bool(mf["tainted"])
  ):
    col.err(f"{path}.tainted", "invalid_type", "'tainted' must be a boolean")
  caps = mf.get("capabilities", [])
  if not isinstance(caps, list) or not all(isinstance(c, str) for c in caps):
    col.err(
        f"{path}.capabilities",
        "invalid_type",
        "'capabilities' must be a string array",
    )
  else:
    for idx, cap in enumerate(caps):
      cp = f"{path}.capabilities[{idx}]"
      if cap in PROTO_SEGMENTS:
        col.err(cp, "E_PROTO_KEY", f"prototype capability '{cap}'")
      elif not _is_valid_ui_capability(cap):
        col.err(
            cp,
            "E_CAPABILITY_DENIED",
            f"invalid UI capability '{cap}'",
            "Use canonical capabilities: ui.read, ui.navigate, ui.select,"
            " state.read[:scope], state.write[:scope], plugin.action:<method>.",
        )
      elif sandboxed and (cap in FORBIDDEN_SANDBOX_CAPS or cap.endswith(":*")):
        col.err(
            cp,
            "E_CAPABILITY_DENIED",
            f"capability '{cap}' is forbidden on sandboxed (Ring 2/3) views",
        )
      elif tainted and not _is_taint_safe_ui_capability(cap):
        col.err(
            cp,
            "E_TAINT_BLOCKED",
            "tainted / Ring 3b manifest cannot grant non-read-only capability"
            f" '{cap}'",
            "Only 'ui.read' and 'state.read[:<scope>]' survive taint clamping.",
        )
  for skey in ("reads", "writes"):
    sval = mf.get(skey)
    if sval is not None:
      if not isinstance(sval, list) or not all(
          _is_non_empty_str(s) and s not in PROTO_SEGMENTS for s in sval
      ):
        col.err(
            f"{path}.{skey}",
            "invalid_type",
            f"'{skey}' must be an array of non-empty scopes",
        )
      elif skey == "writes" and sval and tainted:
        col.err(
            f"{path}.writes",
            "E_TAINT_BLOCKED",
            "tainted / Ring 3b manifest cannot declare non-empty 'writes'",
        )
  return tainted


def _validate_ui_document(
    doc: Any,
    col: _Collector,
    *,
    path: str = "$",
    mode: str = "widget",
    tainted_override: bool = False,
    raw_size: int | None = None,
) -> dict[str, Any]:
  """Validates an imp.doc@1 UiDocument against MountMode and UX rules."""
  if not isinstance(doc, dict):
    col.err(path, "E_INVALID_DOC", "UiDocument must be a JSON object")
    return {}
  limits = MOUNT_MODES[mode]
  byte_len = (
      raw_size
      if raw_size is not None
      else len(json.dumps(doc, ensure_ascii=False).encode("utf-8"))
  )
  if byte_len > limits["max_bytes"]:
    col.err(
        path,
        "E_SIZE_LIMIT",
        f"UiDocument {byte_len} B exceeds '{mode}' mode cap"
        f" {limits['max_bytes']} B",
    )
  _scan_tree(doc, path, 0, 48, col, forbid_external_urls=False)
  _check_exact_keys(
      doc,
      frozenset({
          "schemaVersion",
          "id",
          "title",
          "capabilities",
          "queries",
          "form",
          "params",
          "commands",
          "root",
          "nodes",
      }),
      path,
      col,
      required=frozenset({"schemaVersion", "id", "root"}),
  )
  if doc.get("schemaVersion") != UI_DOCUMENT_SCHEMA_VERSION or _is_bool(
      doc.get("schemaVersion")
  ):
    col.err(
        f"{path}.schemaVersion",
        "E_INVALID_DOC",
        f"schemaVersion must be {UI_DOCUMENT_SCHEMA_VERSION}",
    )
  if not _is_valid_doc_id(doc.get("id")):
    col.err(
        f"{path}.id",
        "E_INVALID_DOC",
        f"invalid UiDocument id {doc.get('id')!r}",
    )
  if doc.get("title") is not None and not isinstance(doc["title"], str):
    col.err(f"{path}.title", "E_INVALID_DOC", "'title' must be a string")

  tainted = tainted_override
  if doc.get("capabilities") is not None:
    tainted = _validate_capability_manifest(
        doc["capabilities"],
        f"{path}.capabilities",
        col,
        tainted_override=tainted_override,
    )

  # Queries
  queries = doc.get("queries", {})
  query_names: set[str] = set()
  query_scopes: set[str] = set()
  store_ids: set[str] = set()

  def _check_tag_list(qspec: dict[str, Any], key: str, qp: str) -> list[str]:
    if key not in qspec:
      return []
    raw = qspec[key]
    if not isinstance(raw, list):
      col.err(f"{qp}.{key}", "E_INVALID_DOC", f"'{key}' must be a string array")
      return []
    out: list[str] = []
    for ti, item in enumerate(raw):
      if isinstance(item, str) and item and item not in PROTO_SEGMENTS:
        out.append(item)
      else:
        col.err(
            f"{qp}.{key}[{ti}]",
            "E_INVALID_DOC",
            f"'{key}' entries must be non-empty non-prototype strings",
        )
    return out

  if not isinstance(queries, dict):
    col.err(f"{path}.queries", "E_INVALID_DOC", "'queries' must be an object")
    queries = {}
  else:
    if len(queries) > limits["max_queries"]:
      col.err(
          f"{path}.queries",
          "E_MAX_QUERIES",
          f"{len(queries)} queries exceeds '{mode}' mode cap"
          f" {limits['max_queries']}",
      )
    for qname, qspec in queries.items():
      qp = f"{path}.queries.{qname}"
      if not qname or qname in PROTO_SEGMENTS or not _is_ident(qname):
        col.err(qp, "E_INVALID_DOC", f"invalid query name {qname!r}")
      else:
        query_names.add(qname)
      if not isinstance(qspec, dict):
        col.err(qp, "E_INVALID_DOC", "query spec must be an object")
        continue
      qkind = qspec.get("kind")
      if qkind == "nodes":
        _check_exact_keys(
            qspec,
            frozenset({
                "kind",
                "owner",
                "tags",
                "anyTags",
                "excludeTags",
                "orderBy",
                "limit",
                "storeId",
            }),
            qp,
            col,
        )
        if qspec.get("owner") is not None and not isinstance(
            qspec["owner"], str
        ):
          col.err(f"{qp}.owner", "E_INVALID_DOC", "'owner' must be a string")
        qtags = _check_tag_list(qspec, "tags", qp)
        qany = _check_tag_list(qspec, "anyTags", qp)
        _check_tag_list(qspec, "excludeTags", qp)
        if qtags or qany:
          query_scopes.update(qtags)
          query_scopes.update(qany)
        elif all(
            k not in qspec or (isinstance(qspec[k], list) and not qspec[k])
            for k in ("tags", "anyTags")
        ):
          query_scopes.add("*")
        ob = qspec.get("orderBy")
        if ob is not None:
          if not isinstance(ob, dict):
            col.err(
                f"{qp}.orderBy",
                "E_INVALID_DOC",
                "nodes orderBy must be {field, dir}",
            )
          else:
            _check_exact_keys(
                ob,
                frozenset({"field", "dir"}),
                f"{qp}.orderBy",
                col,
                required=frozenset({"field", "dir"}),
            )
            if not _is_valid_node_order_field(ob.get("field")):
              col.err(
                  f"{qp}.orderBy.field",
                  "E_INVALID_DOC",
                  "nodes orderBy.field must be 'updated_at', 'id', or"
                  " 'body.<path>'",
              )
            if ob.get("dir") not in SORT_DIRS:
              col.err(
                  f"{qp}.orderBy.dir",
                  "E_INVALID_DOC",
                  "orderBy.dir must be 'asc' or 'desc'",
              )
        _check_bounded_limit(qspec.get("limit"), f"{qp}.limit", col)
      elif qkind == "table":
        _check_exact_keys(
            qspec,
            frozenset(
                {"kind", "table", "filters", "orderBy", "limit", "storeId"}
            ),
            qp,
            col,
            required=frozenset({"kind", "table"}),
        )
        if not _is_ident(qspec.get("table")):
          col.err(
              f"{qp}.table",
              "E_INVALID_DOC",
              f"invalid query table {qspec.get('table')!r}",
          )
        else:
          query_scopes.add(qspec["table"])
        _check_bounded_limit(qspec.get("limit"), f"{qp}.limit", col)
        if "filters" in qspec:
          flts = qspec["filters"]
          if not isinstance(flts, list):
            col.err(
                f"{qp}.filters", "E_INVALID_DOC", "'filters' must be an array"
            )
          else:
            for fi, flt in enumerate(flts):
              fp = f"{qp}.filters[{fi}]"
              if (
                  not isinstance(flt, dict)
                  or flt.get("op") not in UI_TABLE_FILTER_OPS
              ):
                col.err(fp, "E_INVALID_DOC", "invalid UiTableFilter op")
                continue
              fop = flt["op"]
              if fop in SCALAR_FILTER_OPS:
                req = frozenset({"op", "col", "val"})
                _check_exact_keys(flt, req, fp, col, required=req)
                if "val" in flt and not _is_sql_scalar(flt["val"]):
                  col.err(
                      f"{fp}.val",
                      "E_INVALID_DOC",
                      "filter 'val' must be a scalar",
                  )
              elif fop == "in":
                req = frozenset({"op", "col", "vals"})
                _check_exact_keys(flt, req, fp, col, required=req)
                vals = flt.get("vals")
                if not isinstance(vals, list) or not all(
                    _is_sql_scalar(v) for v in vals
                ):
                  col.err(
                      f"{fp}.vals",
                      "E_INVALID_DOC",
                      "filter 'vals' must be an array of scalars",
                  )
              else:
                req = frozenset({"op", "col"})
                _check_exact_keys(flt, req, fp, col, required=req)
              fc = flt.get("col")
              if not isinstance(fc, str) or not fc or fc in PROTO_SEGMENTS:
                col.err(
                    f"{fp}.col",
                    "E_INVALID_DOC",
                    "filter 'col' must be a non-empty string",
                )
        if "orderBy" in qspec:
          tob = qspec["orderBy"]
          if not isinstance(tob, list):
            col.err(
                f"{qp}.orderBy",
                "E_INVALID_DOC",
                "table orderBy must be an array of {col, dir}",
            )
          else:
            for oi, item in enumerate(tob):
              ip = f"{qp}.orderBy[{oi}]"
              if not isinstance(item, dict):
                col.err(
                    ip,
                    "E_INVALID_DOC",
                    "table orderBy entry must be {col, dir}",
                )
                continue
              _check_exact_keys(
                  item,
                  frozenset({"col", "dir"}),
                  ip,
                  col,
                  required=frozenset({"col", "dir"}),
              )
              oc = item.get("col")
              if not isinstance(oc, str) or not oc or oc in PROTO_SEGMENTS:
                col.err(
                    f"{ip}.col",
                    "E_INVALID_DOC",
                    "orderBy.col must be a non-empty string",
                )
              if item.get("dir") not in SORT_DIRS:
                col.err(
                    f"{ip}.dir",
                    "E_INVALID_DOC",
                    "orderBy.dir must be 'asc' or 'desc'",
                )
      else:
        col.err(
            f"{qp}.kind",
            "E_INVALID_DOC",
            f"query kind {qkind!r} must be 'nodes' or 'table'",
        )
      sid = qspec.get("storeId")
      if sid is not None:
        if not _is_ident(sid):
          col.err(
              f"{qp}.storeId", "invalid_identifier", f"invalid storeId {sid!r}"
          )
        else:
          store_ids.add(sid)
      else:
        store_ids.add("primary")

  if doc.get("capabilities") is not None:
    _validate_query_read_scopes(
        doc["capabilities"],
        query_scopes,
        f"{path}.capabilities",
        col,
        derive_missing_reads=False,
    )

  param_names: set[str] = set()
  for mkey in ("form", "params"):
    mval = doc.get(mkey, {})
    if not isinstance(mval, dict):
      col.err(f"{path}.{mkey}", "E_INVALID_DOC", f"'{mkey}' must be an object")
      continue
    for k, fval in mval.items():
      fp = f"{path}.{mkey}.{k}"
      if not _ok_dotted_path(k, MAX_KEY_SEGMENTS, require_scope=False):
        col.err(fp, "E_INVALID_BINDING", f"invalid {mkey} key '{k}'")
      elif mkey == "params":
        param_names.add(k)
      if mkey == "form":
        if not isinstance(fval, dict):
          col.err(
              fp,
              "E_INVALID_DOC",
              "UiDocument form field must be an object"
              ' {"default": <value>, "schema"?: {...}}',
              'Wrap bare values as {"default": <value>}.',
          )
          continue
        _check_exact_keys(
            fval,
            frozenset({"default", "schema"}),
            fp,
            col,
            required=frozenset({"default"}),
        )
        if fval.get("schema") is not None and not isinstance(
            fval["schema"], dict
        ):
          col.err(
              f"{fp}.schema", "E_INVALID_DOC", "form 'schema' must be an object"
          )
      else:
        if not isinstance(fval, dict):
          col.err(
              fp,
              "E_INVALID_DOC",
              "UiDocument param must be a UiParamField object"
              ' {"default": "<string>", "url"?: bool}',
              'Replace bare scalar with {"default": "...", "url": true}'
              " (keep 'type'/'enum' in ViewClass.params_schema).",
          )
          continue
        _check_exact_keys(
            fval,
            frozenset({"default", "url"}),
            fp,
            col,
            required=frozenset({"default"}),
        )
        if "default" in fval and not isinstance(fval["default"], str):
          col.err(
              f"{fp}.default",
              "E_INVALID_DOC",
              "UiParamField 'default' must be a string",
              'Encode UiDocument param defaults as strings (e.g. "all").',
          )
        if fval.get("url") is not None and not _is_bool(fval["url"]):
          col.err(
              f"{fp}.url",
              "E_INVALID_DOC",
              "UiParamField 'url' must be a boolean",
          )

  def _require_binding(
      val: Any, bpath: str, label: str, *, in_each: bool
  ) -> None:
    if not _is_binding_expr(val):
      lerr = _check_doc_literal(
          val,
          0,
          queries=query_names,
          params=param_names,
          in_each=in_each,
          allow_nested=False,
      )
      if lerr is not None:
        msg = f"invalid {label} binding: {lerr[0]}"
      else:
        msg = (
            f"{label} must be a BindingExpr object ('$ref' or '$fn'),"
            " not a literal"
        )
      col.err(bpath, "E_INVALID_BINDING", msg, BINDING_HINT)
      return
    berr = _check_binding_or_lit(
        val, 0, queries=query_names, params=param_names, in_each=in_each
    )
    if berr is not None:
      col.err(
          bpath,
          "E_INVALID_BINDING",
          f"invalid {label} binding: {berr[0]}",
          berr[1],
      )

  # Commands
  commands = doc.get("commands", [])
  write_cmd_count = 0
  if not isinstance(commands, list):
    col.err(f"{path}.commands", "E_INVALID_DOC", "'commands' must be an array")
    commands = []
  else:
    seen_cmds: set[str] = set()
    for ci, cmd in enumerate(commands):
      cp = f"{path}.commands[{ci}]"
      if not isinstance(cmd, dict):
        col.err(cp, "E_INVALID_DOC", "command must be an object")
        continue
      _check_exact_keys(
          cmd,
          frozenset({
              "id",
              "title",
              "description",
              "door",
              "capabilities",
              "argsSchema",
              "op",
              "confirm",
          }),
          cp,
          col,
          required=frozenset(
              {"id", "title", "description", "door", "capabilities", "op"}
          ),
      )
      cid = cmd.get("id")
      if not _is_valid_command_id(cid):
        col.err(f"{cp}.id", "E_INVALID_DOC", f"invalid command id {cid!r}")
      elif cid in seen_cmds:
        col.err(f"{cp}.id", "E_DUPLICATE_ID", f"duplicate command id '{cid}'")
      else:
        seen_cmds.add(cid)
      _require_str(cmd, "title", cp, col)
      desc = cmd.get("description")
      if not isinstance(desc, str) or not desc.strip():
        col.err(
            f"{cp}.description",
            "empty_field",
            "command description is required",
        )
      elif len(desc.encode("utf-16-le")) // 2 > 200 or any(
          ord(c) <= 0x1F or ord(c) == 0x7F for c in desc
      ):
        col.err(
            f"{cp}.description",
            "E_INVALID_DOC",
            "description exceeds 200 UTF-16 units or has control chars",
        )
      if "argsSchema" in cmd and not isinstance(cmd["argsSchema"], dict):
        col.err(
            f"{cp}.argsSchema",
            "E_INVALID_DOC",
            "command argsSchema must be an object",
        )
      door = cmd.get("door")
      if door not in DOC_DOORS:
        col.err(
            f"{cp}.door",
            "E_INVALID_DOC",
            f"UiDocument command door {door!r} must be kebab-case: 'read',"
            " 'two-way', or 'one-way'",
        )
      elif door != "read":
        write_cmd_count += 1
        if tainted:
          col.err(
              f"{cp}.door",
              "E_TAINT_BLOCKED",
              f"command '{cid}' with door '{door}' is blocked on tainted / Ring"
              " 3b UiDocument",
          )
      ccaps = cmd.get("capabilities", [])
      if not isinstance(ccaps, list) or not all(
          isinstance(c, str) for c in ccaps
      ):
        col.err(
            f"{cp}.capabilities",
            "E_INVALID_DOC",
            "command capabilities must be a string array",
        )
        ccaps = []
      else:
        for cap in ccaps:
          if (
              not _is_valid_ui_capability(cap)
              or cap in DISALLOWED_CMD_CAPS
              or cap.endswith(":*")
              or (
                  door == "read"
                  and not _is_taint_safe_ui_capability(cap)
                  and not cap.startswith("plugin.action:")
              )
          ):
            col.err(
                f"{cp}.capabilities",
                "E_CAPABILITY_DENIED",
                f"disallowed capability '{cap}' on '{cid}'",
            )
          elif tainted and not _is_taint_safe_ui_capability(cap):
            col.err(
                f"{cp}.capabilities",
                "E_TAINT_BLOCKED",
                f"capability '{cap}' blocked on tainted command '{cid}'",
            )
      op = cmd.get("op")
      if not isinstance(op, dict) or not op:
        col.err(
            f"{cp}.op", "E_INVALID_DOC", "command op must be a non-empty object"
        )
      elif "call" in op:
        call = op.get("call")
        method = call.get("method") if isinstance(call, dict) else None
        if (
            len(op) != 1
            or not isinstance(call, dict)
            or not _is_non_empty_str(method)
        ):
          col.err(
              f"{cp}.op.call",
              "E_INVALID_DOC",
              "op.call must be sole key with non-empty 'method'",
          )
        else:
          _check_exact_keys(
              call,
              frozenset({"method", "args"}),
              f"{cp}.op.call",
              col,
              required=frozenset({"method"}),
          )
          if not _is_valid_call_method(method):
            col.err(
                f"{cp}.op.call.method",
                "E_INVALID_DOC",
                f"invalid op.call method {method!r}",
                "Use dotted alpha-leading segments like 'plugin.kind.action'.",
            )
          if "args" in call:
            cargs = call["args"]
            if not isinstance(cargs, dict) or _is_binding_expr(cargs):
              col.err(
                  f"{cp}.op.call.args",
                  "E_INVALID_DOC",
                  "op.call.args must be a plain object",
              )
            else:
              aerr = _check_doc_literal(
                  cargs,
                  0,
                  queries=query_names,
                  params=param_names,
                  in_each=False,
                  allow_nested=True,
              )
              if aerr is not None:
                col.err(
                    f"{cp}.op.call.args",
                    "E_INVALID_BINDING",
                    f"invalid call.args: {aerr[0]}",
                    aerr[1],
                )
          want = f"plugin.action:{method}"
          if (
              not _is_valid_ui_capability(want)
              or want.endswith(":*")
              or want not in ccaps
          ):
            col.err(
                f"{cp}.capabilities",
                "E_CAPABILITY_DENIED",
                f"command '{cid}' missing '{want}'",
            )
      if door == "one-way":
        cfm = cmd.get("confirm")
        if not isinstance(cfm, dict):
          col.err(
              f"{cp}.confirm",
              "missing_confirm",
              f"one-way command '{cid}' must declare confirm intent ({{ title,"
              " summary })",
          )
        else:
          _validate_confirm_intent(cfm, f"{cp}.confirm", col)
      elif cmd.get("confirm") is not None:
        if not isinstance(cmd["confirm"], dict):
          col.err(
              f"{cp}.confirm",
              "E_INVALID_DOC",
              "command confirm must be an object",
          )
        else:
          _validate_confirm_intent(cmd["confirm"], f"{cp}.confirm", col)

  # Nodes & DAG
  nodes_map: dict[str, dict[str, Any]] = {}
  tmpl_depths: dict[str, int] = {}

  def _validate_node_common(
      node: dict[str, Any], npath: str, *, in_each: bool = False
  ) -> int:
    """Validates one UiNode and returns any extra each-template depth."""
    _check_exact_keys(
        node,
        frozenset({
            "id",
            "tag",
            "slot",
            "props",
            "bind",
            "on",
            "when",
            "skeleton",
            "each",
            "children",
            "childIds",
        }),
        npath,
        col,
        required=frozenset({"id", "tag"}),
    )
    nid = node.get("id")
    if not _is_valid_node_id(nid):
      col.err(f"{npath}.id", "E_INVALID_DOC", f"invalid node id {nid!r}")
    if node.get("children") is not None and node.get("childIds") is not None:
      col.err(
          npath,
          "E_INVALID_DOC",
          "node cannot specify both 'children' and 'childIds'",
      )
    tag = node.get("tag")
    if (
        not isinstance(tag, str)
        or not IMP_TAG_RE.fullmatch(tag)
        or tag in limits["denied_tags"]
        or tag not in KNOWN_IMP_TAGS
    ):
      col.err(
          f"{npath}.tag",
          "E_DISALLOWED_TAG",
          f"tag {tag!r} is disallowed or unknown in '{mode}' mode",
      )
    props = node.get("props", {})
    if not isinstance(props, dict):
      col.err(f"{npath}.props", "E_INVALID_DOC", "props must be an object")
      props = {}
    else:
      for pk, pv in props.items():
        if not _is_valid_prop_key(pk):
          col.err(
              f"{npath}.props.{pk}",
              "E_INVALID_DOC",
              f"disallowed prop key '{pk}'",
          )
        elif _is_camel_aria_prop(pk):
          col.err(
              f"{npath}.props.{pk}",
              "E_INVALID_DOC",
              f"camelCase ARIA prop '{pk}' is ignored as an HTML attribute",
              f"Use kebab-case 'aria-{pk[4:].lower()}' (mountDocument writes"
              " scalar props via setAttribute).",
          )
        else:
          berr = _check_binding_or_lit(
              pv, 0, queries=query_names, params=param_names, in_each=in_each
          )
          if berr is not None:
            col.err(
                f"{npath}.props.{pk}",
                "E_INVALID_BINDING",
                f"invalid binding on '{pk}': {berr[0]}",
                berr[1],
            )
          elif (
              not _is_binding_expr(pv)
              and _is_url_prop_key(pk)
              and pv is not None
              and (not isinstance(pv, str) or not _is_safe_url(pv))
          ):
            col.err(
                f"{npath}.props.{pk}", "E_UNSAFE_URL", f"unsafe URL on '{pk}'"
            )

    # Dashboard UX checks on data-viz components
    if tag == "imp-kpi":
      if "label" not in props or (
          isinstance(props["label"], str) and not props["label"].strip()
      ):
        col.err(
            f"{npath}.props.label",
            "empty_field",
            "<imp-kpi> requires non-empty label",
        )
      if "unit" not in props or (
          isinstance(props["unit"], str) and not props["unit"].strip()
      ):
        col.err(
            f"{npath}.props.unit",
            "missing_unit",
            "<imp-kpi> requires explicit unit",
        )
    elif tag == "imp-plot":
      if "title" not in props or (
          isinstance(props["title"], str) and not props["title"].strip()
      ):
        col.err(
            f"{npath}.props.title",
            "empty_field",
            "<imp-plot> requires non-empty title",
        )
    elif tag == "imp-table":
      if "empty-label" not in props and "emptyLabel" not in props:
        col.err(
            f"{npath}.props.emptyLabel",
            "missing_empty_label",
            "<imp-table> requires empty-label/emptyLabel",
        )
      for rh_key in ("row-height", "rowHeight"):
        if rh_key not in props:
          continue
        rh_raw = props[rh_key]
        rh_val: float | None = None
        if isinstance(rh_raw, (int, float)) and not isinstance(rh_raw, bool):
          rh_val = float(rh_raw)
        elif isinstance(rh_raw, str):
          try:
            rh_val = float(rh_raw.strip())
          except ValueError:
            rh_val = None
        if rh_val is not None and rh_val > MAX_DESKTOP_ROW_HEIGHT_PX:
          col.err(
              f"{npath}.props.{rh_key}",
              "row_height_overflow",
              f"<imp-table> {rh_key}={rh_raw!r} exceeds desktop"
              f" {MAX_DESKTOP_ROW_HEIGHT_PX}px row-height ceiling",
              f"Set {rh_key} <= {MAX_DESKTOP_ROW_HEIGHT_PX} or omit it for the"
              " adaptive 34px desktop / 44px coarse-pointer default.",
          )
    elif tag == "imp-state-card" and "heading" in props:
      col.err(
          f"{npath}.props.heading",
          "E_INVALID_DOC",
          "<imp-state-card> does not support prop 'heading'",
          "Rename 'heading' to 'title'.",
      )
    elif tag == "imp-markdown" and "content" in props:
      col.err(
          f"{npath}.props.content",
          "E_INVALID_DOC",
          "<imp-markdown> in imp.doc@1 does not support prop 'content'",
          "Rename 'content' to 'markdown' (avoid 'src', which is URL-checked).",
      )
    for cls_key in ("class", "className"):
      cls_val = props.get(cls_key)
      if isinstance(cls_val, str) and KICKER_CLASS_RE.search(cls_val):
        col.err(
            f"{npath}.props.{cls_key}",
            "decorative_kicker",
            f"decorative kicker/eyebrow class {cls_val!r} is banned",
            "Place metadata inline in the title/status strip instead of"
            " stacking a kicker line above headings.",
        )

    if node.get("when") is not None:
      _require_binding(node["when"], f"{npath}.when", "'when'", in_each=in_each)
    if node.get("skeleton") is not None and not _is_bool(node["skeleton"]):
      col.err(
          f"{npath}.skeleton", "E_INVALID_DOC", "'skeleton' must be a boolean"
      )
    if node.get("bind") is not None:
      b = node["bind"]
      bp = f"{npath}.bind"
      if not isinstance(b, dict):
        col.err(
            bp,
            "E_INVALID_BINDING",
            "bind requires scope in form|param|local and non-empty key",
        )
      else:
        _check_exact_keys(
            b,
            frozenset({"scope", "key", "default", "debounceMs"}),
            bp,
            col,
            required=frozenset({"scope", "key"}),
        )
        if b.get("scope") not in (
            "form",
            "param",
            "local",
        ) or not _ok_dotted_path(
            b.get("key"), MAX_KEY_SEGMENTS, require_scope=False
        ):
          col.err(
              bp,
              "E_INVALID_BINDING",
              "bind requires scope in form|param|local and valid dotted key",
          )
        dm = b.get("debounceMs")
        if dm is not None and (not _is_int(dm) or dm < 0):
          col.err(
              f"{bp}.debounceMs",
              "E_INVALID_BINDING",
              "bind.debounceMs must be a non-negative integer",
          )
    if node.get("on") is not None:
      on_map = node["on"]
      if not isinstance(on_map, dict):
        col.err(f"{npath}.on", "E_INVALID_BINDING", "on must be an object")
      else:
        for ev_name, act in on_map.items():
          ep = f"{npath}.on.{ev_name}"
          if (
              not isinstance(ev_name, str)
              or not ev_name.startswith("imp-")
              or len(ev_name) <= 4
          ):
            col.err(
                ep,
                "E_INVALID_BINDING",
                f"event '{ev_name}' must start with 'imp-'",
                "Use component events such as 'imp-action' or 'imp-change'.",
            )
          elif tag == "imp-button" and ev_name == "imp-click":
            col.err(
                ep,
                "E_INVALID_BINDING",
                "<imp-button> emits 'imp-action', not 'imp-click'",
                "Rename 'on.imp-click' to 'on.imp-action'.",
            )
          if not isinstance(act, dict):
            col.err(
                ep,
                "E_INVALID_BINDING",
                'action binding must be {"command": "...", "args"?: {...}}',
            )
            continue
          _check_exact_keys(
              act,
              frozenset({"command", "args"}),
              ep,
              col,
              required=frozenset({"command"}),
          )
          acmd = act.get("command")
          if not isinstance(acmd, str) or not acmd or acmd in PROTO_SEGMENTS:
            col.err(
                f"{ep}.command",
                "E_INVALID_BINDING",
                "action 'command' must be a non-empty string",
            )
          if "args" in act:
            aargs = act["args"]
            if not isinstance(aargs, dict) or _is_binding_expr(aargs):
              col.err(
                  f"{ep}.args",
                  "E_INVALID_BINDING",
                  "action 'args' must be a plain object",
              )
            else:
              aerr = _check_doc_literal(
                  aargs,
                  0,
                  queries=query_names,
                  params=param_names,
                  in_each=in_each,
                  allow_nested=True,
              )
              if aerr is not None:
                col.err(
                    f"{ep}.args",
                    "E_INVALID_BINDING",
                    f"invalid action args: {aerr[0]}",
                    aerr[1],
                )
    extra_depth = 0
    if node.get("each") is not None:
      each = node["each"]
      ep = f"{npath}.each"
      if not isinstance(each, dict):
        col.err(
            ep, "E_INVALID_BINDING", "each requires source and template node"
        )
      else:
        _check_exact_keys(
            each,
            frozenset({"source", "key", "template"}),
            ep,
            col,
            required=frozenset({"source", "template"}),
        )
        if "as" in each:
          for i in range(len(col.errors) - 1, -1, -1):
            if col.errors[i].path == f"{ep}.as":
              col.errors[i] = dataclasses.replace(
                  col.errors[i],
                  hint=(
                      "Remove 'each.as'; each.template always binds the current"
                      ' element under \'item.*\' (e.g. {"$ref": "item.id"}).'
                  ),
              )
              break
        if "source" in each:
          _require_binding(
              each["source"],
              f"{ep}.source",
              "'each.source'",
              in_each=in_each,
          )
        if each.get("key") is not None and not _ok_dotted_path(
            each["key"], MAX_BINDING_SEGMENTS, require_scope=False
        ):
          col.err(
              f"{ep}.key",
              "E_INVALID_BINDING",
              "each.key must be a plain dotted field-path string (not a"
              " binding object)",
              'Use e.g. "key": "id" or "key": "body.id".',
          )
        tmpl = each.get("template")
        if isinstance(tmpl, dict):
          extra_depth = _measure_template(
              tmpl,
              f"{ep}.template",
              1,
              in_row=tag in ("imp-row", "imp-list"),
              in_card=tag == "imp-state-card",
              sec_depth=1 if tag == "imp-section" else 0,
          )
        elif "template" in each:
          col.err(
              f"{ep}.template",
              "E_INVALID_BINDING",
              "each.template must be a UiNode object",
          )
    return extra_depth

  def _check_density_context(
      node: dict[str, Any],
      npath: str,
      *,
      in_row: bool,
      in_card: bool,
      sec_depth: int,
  ) -> tuple[bool, bool, int]:
    """Checks nested cards, deep sections, and oversized badges inside rows."""
    ntag = node.get("tag")
    nprops = node.get("props") if isinstance(node.get("props"), dict) else {}
    if ntag == "imp-badge" and in_row and nprops.get("size") == "lg":
      col.err(
          f"{npath}.props.size",
          "oversized_row_badge",
          "<imp-badge size='lg'> inside a repeating row exceeds the"
          f" {MAX_BADGE_HEIGHT_PX}px compact badge ceiling",
          "Use default or size='sm' (20-24px painted height) inside rows.",
      )
    if ntag == "imp-state-card" and in_card:
      col.err(
          npath,
          "nested_card",
          "nested <imp-state-card> is banned",
          "Separate sub-groups with 1px hairlines instead of nested cards.",
      )
    next_sec = sec_depth + (1 if ntag == "imp-section" else 0)
    if ntag == "imp-section" and next_sec > MAX_SECTION_NESTING_DEPTH:
      col.err(
          npath,
          "nested_section_depth",
          f"<imp-section> nesting depth {next_sec} exceeds maximum"
          f" {MAX_SECTION_NESTING_DEPTH}",
          "Flatten nested sections into hairline rows or a detail pane.",
      )
    return (
        in_row or ntag in ("imp-row", "imp-list"),
        in_card or ntag == "imp-state-card",
        next_sec,
    )

  def _measure_template(
      tmpl: dict[str, Any],
      tpath: str,
      d: int,
      *,
      in_row: bool = False,
      in_card: bool = False,
      sec_depth: int = 0,
  ) -> int:
    """Recursively validates and measures the depth of an each.template tree."""
    if d > limits["max_depth"]:
      col.err(
          tpath,
          "E_MAX_DEPTH",
          f"template exceeds '{mode}' max depth {limits['max_depth']}",
      )
      return d
    sub_extra = _validate_node_common(tmpl, tpath, in_each=True)
    nr, nc, ns = _check_density_context(
        tmpl, tpath, in_row=in_row, in_card=in_card, sec_depth=sec_depth
    )
    best = d + sub_extra
    tkids = tmpl.get("children")
    if tkids is not None and not isinstance(tkids, list):
      col.err(f"{tpath}.children", "E_INVALID_DOC", "children must be an array")
      tkids = []
    for ci, ch in enumerate(tkids or []):
      if isinstance(ch, dict):
        best = max(
            best,
            _measure_template(
                ch,
                f"{tpath}.children[{ci}]",
                d + 1,
                in_row=nr,
                in_card=nc,
                sec_depth=ns,
            ),
        )
      else:
        col.err(
            f"{tpath}.children[{ci}]", "E_INVALID_DOC", "node must be an object"
        )
    return best

  def _register_node(node: Any, npath: str) -> None:
    """Registers a UiNode and its inline children into the document node map."""
    if not isinstance(node, dict):
      col.err(npath, "E_INVALID_DOC", "node must be an object")
      return
    extra = _validate_node_common(node, npath)
    nid = node.get("id")
    if isinstance(nid, str):
      if nid in nodes_map:
        col.err(f"{npath}.id", "E_DUPLICATE_ID", f"duplicate node id '{nid}'")
        return
      if len(nodes_map) + 1 > limits["max_nodes"]:
        col.err(
            npath,
            "E_MAX_NODES",
            f"node count exceeds '{mode}' cap {limits['max_nodes']}",
        )
        return
      nodes_map[nid] = node
      tmpl_depths[nid] = extra
    children = node.get("children")
    if isinstance(children, list):
      kpi_children = sum(
          1
          for ch in children
          if isinstance(ch, dict) and ch.get("tag") == "imp-kpi"
      )
      if kpi_children > MAX_KPIS_PER_STRIP:
        col.err(
            f"{npath}.children",
            "kpi_strip_overflow",
            f"container '{nid}' has {kpi_children} <imp-kpi> children; maximum"
            f" is {MAX_KPIS_PER_STRIP}",
        )
      tb_children = sum(
          1
          for ch in children
          if isinstance(ch, dict) and ch.get("tag") == "imp-toolbar"
      )
      if tb_children > MAX_TOOLBARS_PER_CONTAINER:
        col.err(
            f"{npath}.children",
            "stacked_toolbars",
            f"container '{nid}' has {tb_children} <imp-toolbar> children;"
            f" maximum is {MAX_TOOLBARS_PER_CONTAINER}",
            "Keep pinned chrome to a single toolbar row.",
        )
      for ci, ch in enumerate(children):
        _register_node(ch, f"{npath}.children[{ci}]")

  for ni, n in enumerate(doc.get("nodes", []) or []):
    _register_node(n, f"{path}.nodes[{ni}]")
  root = doc.get("root")
  root_id: str | None = None
  if isinstance(root, str):
    root_id = root
  elif isinstance(root, dict):
    _register_node(root, f"{path}.root")
    root_id = root.get("id") if isinstance(root.get("id"), str) else None
  else:
    col.err(
        f"{path}.root",
        "E_INVALID_DOC",
        "root must be a node object or root node id string",
    )

  if root_id is not None:
    if root_id not in nodes_map:
      col.err(
          f"{path}.root", "E_DANGLING_CHILD", f"missing root node '{root_id}'"
      )
    else:
      visiting: set[str] = set()
      memo: dict[tuple[str, bool, bool, int], int] = {}

      def _walk(
          nid: str,
          depth: int,
          in_row: bool = False,
          in_card: bool = False,
          sec_depth: int = 0,
      ) -> None:
        """Walks the node DAG to reject cycles, missing IDs, and depth."""
        if depth + tmpl_depths.get(nid, 0) > limits["max_depth"]:
          col.err(
              f"{path}.root",
              "E_MAX_DEPTH",
              f"node '{nid}' exceeds '{mode}' max depth {limits['max_depth']}",
          )
          return
        if nid in visiting:
          col.err(f"{path}.root", "E_CYCLE", f"cycle detected at node '{nid}'")
          return
        mkey = (
            nid,
            in_row,
            in_card,
            min(sec_depth, MAX_SECTION_NESTING_DEPTH + 1),
        )
        if memo.get(mkey, 0) >= depth:
          return
        memo[mkey] = depth
        node = nodes_map[nid]
        nr, nc, ns = _check_density_context(
            node,
            f"{path}.nodes[{nid}]",
            in_row=in_row,
            in_card=in_card,
            sec_depth=sec_depth,
        )
        cids: list[str] = []
        if isinstance(node.get("childIds"), list):
          cids = [c for c in node["childIds"] if isinstance(c, str)]
          kpi_c = sum(
              1 for c in cids if nodes_map.get(c, {}).get("tag") == "imp-kpi"
          )
          if kpi_c > MAX_KPIS_PER_STRIP:
            col.err(
                path,
                "kpi_strip_overflow",
                f"container '{nid}' has {kpi_c} <imp-kpi> children; maximum is"
                f" {MAX_KPIS_PER_STRIP}",
            )
          tb_c = sum(
              1
              for c in cids
              if nodes_map.get(c, {}).get("tag") == "imp-toolbar"
          )
          if tb_c > MAX_TOOLBARS_PER_CONTAINER:
            col.err(
                path,
                "stacked_toolbars",
                f"container '{nid}' has {tb_c} <imp-toolbar> children; maximum"
                f" is {MAX_TOOLBARS_PER_CONTAINER}",
                "Keep pinned chrome to a single toolbar row.",
            )
        elif isinstance(node.get("children"), list):
          cids = [
              ch["id"]
              for ch in node["children"]
              if isinstance(ch, dict) and isinstance(ch.get("id"), str)
          ]
        visiting.add(nid)
        for cid in cids:
          if cid not in nodes_map:
            col.err(
                path,
                "E_DANGLING_CHILD",
                f"node '{nid}' references missing child '{cid}'",
            )
          else:
            _walk(cid, depth + 1, nr, nc, ns)
        visiting.remove(nid)

      _walk(root_id, 1)

  return {
      "bytes": byte_len,
      "mode": mode,
      "nodes": len(nodes_map),
      "queries": len(queries),
      "commands": len(commands),
      "write_commands": write_cmd_count,
      "tainted": tainted,
      "store_ids": sorted(store_ids),
      "query_scopes": sorted(query_scopes),
      "has_write_actions": write_cmd_count > 0,
  }


# --- 3. `ViewClass`, `DataOwnershipSpec`, `ViewInstance` & `ViewBundle` ---


def _param_value_matches(ptype: Any, val: Any) -> bool:
  if ptype == "string":
    return isinstance(val, str)
  if ptype == "number":
    return _is_finite_num(val)
  if ptype == "boolean":
    return _is_bool(val)
  if ptype == "string_list":
    return isinstance(val, list) and all(isinstance(x, str) for x in val)
  return False


def _validate_data_ownership(
    ownership: Any,
    path: str,
    col: _Collector,
    *,
    origin: str,
    tainted: bool,
) -> set[str]:
  """Validates 3-class DataOwnershipSpec disjointness and path safety."""
  store_ids: set[str] = set()
  if not isinstance(ownership, dict):
    col.err(path, "missing_data_ownership", "data_ownership must be an object")
    return store_ids
  _check_exact_keys(
      ownership,
      frozenset({"shared_reads", "owned_data", "ephemeral_keys"}),
      path,
      col,
      required=frozenset({"shared_reads"}),
  )
  shared_tags: set[str] = set()
  shared_tables: set[str] = set()
  shared_md: set[str] = set()

  sreads = ownership.get("shared_reads")
  if not isinstance(sreads, list):
    col.err(
        f"{path}.shared_reads",
        "invalid_type",
        "'shared_reads' must be an array",
    )
  else:
    for idx, sr in enumerate(sreads):
      sp = f"{path}.shared_reads[{idx}]"
      if not isinstance(sr, dict):
        col.err(sp, "invalid_type", "SharedSourceRef must be an object")
        continue
      _check_exact_keys(
          sr,
          frozenset({
              "kind",
              "tags",
              "table",
              "edge_kind",
              "path",
              "endpoint",
              "store_id",
              "description",
          }),
          sp,
          col,
          required=frozenset({"kind"}),
      )
      skind = sr.get("kind")
      sid = sr.get("store_id")
      if sid is not None:
        if not _is_ident(sid):
          col.err(
              f"{sp}.store_id",
              "invalid_identifier",
              f"invalid store_id {sid!r}",
          )
        else:
          store_ids.add(sid)
      else:
        store_ids.add("primary")
      if skind == "nodes":
        tags = sr.get("tags")
        if (
            not isinstance(tags, list)
            or not tags
            or not all(_is_non_empty_str(t) for t in tags)
        ):
          col.err(
              f"{sp}.tags",
              "empty_field",
              "shared_reads 'nodes' entry requires non-empty tags[]",
          )
        else:
          shared_tags.update(tags)
      elif skind == "table":
        tbl = sr.get("table")
        if not _is_ident(tbl):
          col.err(
              f"{sp}.table",
              "invalid_identifier",
              "shared_reads 'table' requires valid table name",
          )
        else:
          shared_tables.add(str(tbl))
      elif skind == "edges":
        if not _is_non_empty_str(sr.get("edge_kind")):
          col.err(
              f"{sp}.edge_kind",
              "empty_field",
              "shared_reads 'edges' requires edge_kind",
          )
      elif skind == "markdown":
        mp = sr.get("path")
        if not _is_confined_rel_path(mp, allow_dir=True):
          col.err(
              f"{sp}.path",
              "unsafe_path",
              f"shared markdown path {mp!r} must be a clean relative path",
          )
        else:
          shared_md.add(str(mp).rstrip("/"))
      elif skind == "rpc":
        ep = sr.get("endpoint")
        if not isinstance(ep, str) or not ep.startswith("/api/"):
          col.err(
              f"{sp}.endpoint",
              "invalid_endpoint",
              "shared_reads 'rpc' requires '/api/...' endpoint",
          )
      elif skind == "events":
        pass
      else:
        col.err(
            f"{sp}.kind",
            "invalid_shared_read_kind",
            f"shared_reads kind {skind!r} must be"
            " nodes|table|edges|markdown|rpc|events",
        )

  owned = ownership.get("owned_data")
  if owned is not None:
    op = f"{path}.owned_data"
    if not isinstance(owned, dict):
      col.err(op, "invalid_type", "'owned_data' must be an object")
    else:
      _check_exact_keys(
          owned,
          frozenset({
              "store_id",
              "record_collections",
              "owned_tables",
              "markdown_paths",
              "annotations_enabled",
              "saved_filters_enabled",
          }),
          op,
          col,
      )
      has_any_owned = bool(
          owned.get("record_collections")
          or owned.get("owned_tables")
          or owned.get("markdown_paths")
          or owned.get("annotations_enabled")
          or owned.get("saved_filters_enabled")
      )
      if tainted and has_any_owned:
        col.err(
            op,
            "E_TAINT_BLOCKED",
            "tainted / Ring 3b ViewClass cannot declare view-owned writable"
            " storage",
        )
      osid = owned.get("store_id")
      if osid is not None:
        if not _is_ident(osid):
          col.err(
              f"{op}.store_id",
              "invalid_identifier",
              f"invalid owned_data.store_id {osid!r}",
          )
        elif has_any_owned:
          store_ids.add(osid)
      elif has_any_owned:
        store_ids.add("primary")

      for ci, coll in enumerate(owned.get("record_collections") or []):
        cp = f"{op}.record_collections[{ci}]"
        if not isinstance(coll, dict):
          col.err(cp, "invalid_type", "OwnedCollectionSpec must be an object")
          continue
        _check_exact_keys(
            coll,
            frozenset({
                "name",
                "schema_version",
                "max_rows",
                "fields",
                "read_lens",
                "description",
            }),
            cp,
            col,
            required=frozenset({"name", "schema_version", "fields"}),
        )
        cname = coll.get("name")
        if not isinstance(cname, str) or not SLUG_RE.fullmatch(cname):
          col.err(
              f"{cp}.name",
              "invalid_identifier",
              f"collection name {cname!r} must match ^[a-z][a-z0-9_-]{{0,47}}$",
          )
        elif cname in PROTECTED_DOMAIN_KINDS:
          col.err(
              f"{cp}.name",
              "E_SHARED_DATA_PROTECTED",
              f"domain kind '{cname}' cannot be claimed as a view-owned"
              " record_collection",
          )
        elif cname in shared_tags or f"collection:{cname}" in shared_tags:
          col.err(
              f"{cp}.name",
              "ownership_overlap",
              f"collection '{cname}' cannot appear in both shared_reads and"
              " owned_data",
          )
        sv = coll.get("schema_version")
        if not _is_int(sv) or sv < 1:
          col.err(
              f"{cp}.schema_version",
              "invalid_version",
              "schema_version must be an integer >= 1",
          )
        mr = coll.get("max_rows", MAX_OWNED_COLLECTION_ROWS)
        if not _is_int(mr) or not (1 <= mr <= MAX_OWNED_COLLECTION_ROWS):
          col.err(
              f"{cp}.max_rows",
              "limit_out_of_range",
              f"view_record max_rows {mr!r} must be in"
              f" 1..={MAX_OWNED_COLLECTION_ROWS} (use plugin [[tables]] above"
              " 5,000 rows)",
          )
        flds = coll.get("fields")
        if not isinstance(flds, dict) or not flds:
          col.err(
              f"{cp}.fields",
              "empty_field",
              "record_collection requires non-empty fields schema",
          )
        else:
          for fname, fspec in flds.items():
            if (
                not _is_ident(fname)
                or not isinstance(fspec, dict)
                or fspec.get("type") not in PARAM_TYPES
            ):
              col.err(
                  f"{cp}.fields.{fname}",
                  "invalid_field_schema",
                  f"field '{fname}' requires type in {sorted(PARAM_TYPES)}",
              )

      otables = owned.get("owned_tables") or []
      if otables and origin not in ("builtin", "plugin"):
        col.err(
            f"{op}.owned_tables",
            "unowned_sql_table",
            "owned_tables requires origin 'plugin' or 'builtin' (use"
            " record_collections for user ViewClasses)",
        )
      for ti, tbl in enumerate(otables):
        if not _is_ident(tbl):
          col.err(
              f"{op}.owned_tables[{ti}]",
              "invalid_identifier",
              f"invalid table name {tbl!r}",
          )
        elif tbl in shared_tables:
          col.err(
              f"{op}.owned_tables[{ti}]",
              "ownership_overlap",
              f"table '{tbl}' overlaps shared_reads",
          )

      for mi, mitem in enumerate(owned.get("markdown_paths") or []):
        mp = f"{op}.markdown_paths[{mi}]"
        mpath = mitem.get("path") if isinstance(mitem, dict) else mitem
        if not _is_confined_rel_path(mpath, suffix=".md"):
          col.err(
              mp,
              "unsafe_path",
              f"owned markdown path {mpath!r} must be a confined relative"
              " '*.md' path (no '..' or leading '/')",
          )
        elif str(mpath) in shared_md or any(
            str(mpath).startswith(f"{d}/") for d in shared_md
        ):
          col.err(
              mp,
              "ownership_overlap",
              f"markdown path '{mpath}' overlaps shared_reads",
          )

  ephem = ownership.get("ephemeral_keys")
  if ephem is not None and (
      not isinstance(ephem, list) or not all(_is_ident(k) for k in ephem)
  ):
    col.err(
        f"{path}.ephemeral_keys",
        "invalid_type",
        "'ephemeral_keys' must be an array of identifiers",
    )
  return store_ids


def _validate_view_class(
    vc: Any,
    col: _Collector,
    *,
    path: str = "$",
    mode: str = "widget",
    tainted_override: bool = False,
) -> dict[str, Any]:
  """Validates a ViewClass definition, spec, trust ring, and ownership."""
  if not isinstance(vc, dict):
    col.err(path, "schema_error", "ViewClass must be a JSON object")
    return {}
  _scan_tree(
      vc,
      path,
      0,
      48,
      col,
      forbid_external_urls=False,
      skip_color_keys=frozenset({"spec_sha256"}),
  )
  _check_exact_keys(
      vc,
      frozenset({
          "kind",
          "id",
          "slug",
          "title",
          "description",
          "icon",
          "origin",
          "plugin",
          "paradigm",
          "class_version",
          "lkg_version",
          "prev_version",
          "staged_version",
          "spec",
          "spec_sha256",
          "disk_mirror_path",
          "params_schema",
          "param_migrations",
          "capabilities",
          "granted_manifest",
          "data_ownership",
          "federated_store_badge",
          "supported_surfaces",
          "default_size_slot",
          "ring",
          "trust",
          "tainted",
          "lifecycle",
          "trash_expires_ms",
          "deletion_journal_id",
      }),
      path,
      col,
      required=frozenset({
          "id",
          "slug",
          "title",
          "description",
          "icon",
          "origin",
          "paradigm",
          "class_version",
          "lkg_version",
          "spec",
          "params_schema",
          "capabilities",
          "data_ownership",
          "supported_surfaces",
          "default_size_slot",
          "ring",
          "trust",
          "tainted",
          "lifecycle",
      }),
  )
  if "kind" in vc and vc["kind"] != "view_class":
    col.err(
        f"{path}.kind", "invalid_kind", "ViewClass kind must be 'view_class'"
    )
  slug = vc.get("slug")
  if not isinstance(slug, str) or not SLUG_RE.fullmatch(slug):
    col.err(
        f"{path}.slug",
        "invalid_slug",
        f"slug {slug!r} must match ^[a-z][a-z0-9_-]{{0,47}}$",
    )
    slug = ""
  origin = vc.get("origin")
  if origin not in CLASS_ORIGINS:
    col.err(
        f"{path}.origin",
        "invalid_origin",
        f"origin {origin!r} must be in {sorted(CLASS_ORIGINS)}",
    )
    origin = "user"
  plugin = vc.get("plugin")
  if origin in ("builtin", "plugin") and not _is_plugin_ident(plugin):
    col.err(
        f"{path}.plugin",
        "missing_field",
        f"origin '{origin}' requires valid 'plugin' name",
    )
  vc_id = vc.get("id")
  if slug:
    valid_ids = {f"vc_{slug}"}
    if isinstance(plugin, str) and plugin:
      valid_ids.add(f"{plugin}.{slug}")
    if vc_id not in valid_ids:
      col.err(
          f"{path}.id",
          "invalid_class_id",
          f"ViewClass id {vc_id!r} must match {' or '.join(sorted(valid_ids))}",
      )
  for sk in ("title", "description", "icon"):
    _require_str(vc, sk, path, col)

  cver = vc.get("class_version")
  lkg = vc.get("lkg_version")
  if not _is_int(cver) or cver < 1:
    col.err(
        f"{path}.class_version",
        "invalid_version",
        "class_version must be an integer >= 1",
    )
  if not _is_int(lkg) or lkg < 1 or (_is_int(cver) and lkg > cver):
    col.err(
        f"{path}.lkg_version",
        "invalid_version",
        "lkg_version must satisfy 1 <= lkg_version <= class_version",
    )
  if vc.get("prev_version") is not None and (
      not _is_int(vc["prev_version"])
      or not (1 <= vc["prev_version"] < (cver if _is_int(cver) else 1))
  ):
    col.err(
        f"{path}.prev_version",
        "invalid_version",
        "prev_version must satisfy 1 <= prev_version < class_version",
    )

  ring = vc.get("ring")
  if ring not in TRUST_RINGS:
    col.err(
        f"{path}.ring",
        "invalid_ring",
        f"ring {ring!r} must be in {sorted(TRUST_RINGS)}",
    )
    ring = "ring3a"
  trust = vc.get("trust")
  want_trust = "first-party" if ring in FIRST_PARTY_RINGS else "sandboxed"
  if trust != want_trust:
    col.err(
        f"{path}.trust",
        "trust_ring_mismatch",
        f"ring '{ring}' requires trust == '{want_trust}', got {trust!r}",
    )
  if origin == "workspace_repo" and ring != "ring3b":
    col.err(
        f"{path}.ring",
        "trust_ring_mismatch",
        "origin 'workspace_repo' must run in 'ring3b'",
    )
  if origin in ("user", "workspace_repo") and ring in FIRST_PARTY_RINGS:
    col.err(
        f"{path}.ring",
        "trust_ring_mismatch",
        f"origin '{origin}' cannot claim first-party ring '{ring}'",
    )
  if not _is_bool(vc.get("tainted")):
    col.err(f"{path}.tainted", "invalid_type", "'tainted' must be a boolean")
  if ring == "ring3b" and not _is_true(vc.get("tainted")):
    col.err(
        f"{path}.tainted",
        "E_TAINT_BLOCKED",
        "ring3b ViewClasses must set tainted: true",
    )
  tainted = bool(
      tainted_override or ring == "ring3b" or _is_true(vc.get("tainted"))
  )
  sandboxed = ring not in FIRST_PARTY_RINGS

  caps_mf = vc.get("capabilities")
  tainted = _validate_capability_manifest(
      caps_mf,
      f"{path}.capabilities",
      col,
      tainted_override=tainted,
      sandboxed=sandboxed,
  )
  granted = vc.get("granted_manifest")
  if granted is not None:
    _validate_capability_manifest(
        granted,
        f"{path}.granted_manifest",
        col,
        tainted_override=tainted,
        sandboxed=sandboxed,
    )
    if isinstance(caps_mf, dict) and isinstance(granted, dict):
      decl_caps = set(caps_mf.get("capabilities") or [])
      grant_caps = set(granted.get("capabilities") or [])
      widened = sorted(
          c
          for c in decl_caps - grant_caps
          if c.startswith(("state.write", "plugin.action"))
      )
      if widened and vc.get("staged_version") is None:
        col.err(
            f"{path}.staged_version",
            "unstaged_capability_widening",
            f"declared capabilities widen past granted_manifest ({widened})"
            " without staged_version",
            "Hold widening updates in staged_version until human"
            " <imp-confirm-gate> approval.",
        )

  paradigm = vc.get("paradigm")
  spec = vc.get("spec")
  spec_summary: dict[str, Any] = {}
  if paradigm not in PARADIGMS:
    col.err(
        f"{path}.paradigm",
        "invalid_paradigm",
        f"paradigm {paradigm!r} must be in {sorted(PARADIGMS)}",
    )
  elif paradigm == "imp.view@1":
    spec_summary = _validate_view_spec(
        spec, col, path=f"{path}.spec", tainted_override=tainted
    )
  elif paradigm == "imp.doc@1":
    doc_mode = mode
    if mode == "widget" and vc.get("supported_surfaces") == ["page"]:
      doc_mode = "layout"
    elif mode == "widget" and vc.get("supported_surfaces") == ["inline"]:
      doc_mode = "inline"
    spec_summary = _validate_ui_document(
        spec, col, path=f"{path}.spec", mode=doc_mode, tainted_override=tainted
    )
    _validate_query_read_scopes(
        vc.get("capabilities"),
        set(spec_summary.get("query_scopes", ())),
        f"{path}.capabilities",
        col,
        derive_missing_reads=True,
    )
  elif paradigm == "imp.markdown@1":
    if not isinstance(spec, dict):
      col.err(
          f"{path}.spec",
          "schema_error",
          "imp.markdown@1 spec must be an object",
      )
    else:
      _check_exact_keys(
          spec,
          frozenset({"v", "path", "content", "title", "empty_label"}),
          f"{path}.spec",
          col,
      )
      has_p = spec.get("path") is not None
      has_c = spec.get("content") is not None
      if has_p == has_c:
        col.err(
            f"{path}.spec",
            "schema_error",
            "imp.markdown@1 spec requires 'path' XOR 'content'",
        )
      elif has_p and not _is_confined_rel_path(spec.get("path"), suffix=".md"):
        col.err(
            f"{path}.spec.path",
            "unsafe_path",
            "markdown spec.path must be a confined relative '*.md' path",
        )
      elif has_c and not _is_non_empty_str(spec.get("content")):
        col.err(
            f"{path}.spec.content",
            "empty_field",
            "markdown spec.content must be non-empty",
        )
      if "empty_label" in spec and not _is_non_empty_str(
          spec.get("empty_label")
      ):
        col.err(
            f"{path}.spec.empty_label",
            "missing_empty_label",
            "empty_label must be non-empty",
        )
  elif paradigm == "imp.frame@1":
    if tainted or ring == "ring3b":
      col.err(
          f"{path}.paradigm",
          "E_TAINT_BLOCKED",
          "imp.frame@1 is forbidden on Ring 3b and tainted ViewClasses (0 JS"
          " allowed)",
          "Use declarative imp.view@1, imp.doc@1, or imp.markdown@1.",
      )
    if not isinstance(spec, dict):
      col.err(
          f"{path}.spec", "schema_error", "imp.frame@1 spec must be an object"
      )
    else:
      _check_exact_keys(
          spec,
          frozenset({"entry", "module_ts", "title", "protocol"}),
          f"{path}.spec",
          col,
      )
      has_e = spec.get("entry") is not None
      has_m = spec.get("module_ts") is not None
      if has_e == has_m:
        col.err(
            f"{path}.spec",
            "schema_error",
            "imp.frame@1 spec requires 'entry' XOR 'module_ts'",
        )
      elif has_e and not _is_confined_rel_path(spec.get("entry")):
        col.err(
            f"{path}.spec.entry",
            "unsafe_path",
            "imp.frame@1 entry must be a confined relative path",
        )
      elif has_m:
        mts = spec.get("module_ts")
        if not _is_non_empty_str(mts):
          col.err(
              f"{path}.spec.module_ts",
              "empty_field",
              "module_ts must be non-empty",
          )
        elif len(str(mts).encode("utf-8")) > MAX_WIDGET_SOURCE_BYTES:
          col.err(
              f"{path}.spec.module_ts",
              "size_exceeded",
              "module_ts exceeds 64 KiB cap",
          )
        else:
          mts_str = str(mts)
          for m_fs in RAW_FONT_SIZE_RE.finditer(mts_str):
            fv, fu = float(m_fs.group(1)), m_fs.group(2).lower()
            if fu == "px":
              fpx = fv
            elif fu == "rem":
              fpx = fv * 16.0
            else:
              fpx = fv * 4.0 / 3.0
            if 0 < fpx < MIN_FONT_SIZE_PX:
              col.err(
                  f"{path}.spec.module_ts",
                  "font_below_floor",
                  f"module_ts sets `{m_fs.group(0)}` ({fpx:.2f}px) below the"
                  f" {MIN_FONT_SIZE_PX}px (--imp-fs-2xs) floor",
                  "Use var(--imp-fs-2xs) or larger.",
              )
          if "[data-density" in mts_str:
            col.warn(
                f"{path}.spec.module_ts",
                "legacy_data_density_selector",
                "module_ts references [data-density]; scale with numeric"
                " var(--imp-density) instead",
            )
      if spec.get("protocol", "imp") not in ("imp", "mcp-apps"):
        col.err(
            f"{path}.spec.protocol",
            "invalid_protocol",
            "protocol must be 'imp' or 'mcp-apps'",
        )

  if vc.get("spec_sha256") is not None:
    sha = vc["spec_sha256"]
    if not isinstance(sha, str) or not SHA256_RE.fullmatch(sha):
      col.err(
          f"{path}.spec_sha256",
          "invalid_sha256",
          "spec_sha256 must be a 64-char lowercase hex SHA-256",
      )
    elif isinstance(spec, dict) and sha != canonical_spec_sha256(spec):
      col.err(
          f"{path}.spec_sha256",
          "sha256_mismatch",
          "spec_sha256 does not match canonical SHA-256"
          f" ({canonical_spec_sha256(spec)})",
      )

  if vc.get("disk_mirror_path") is not None:
    dmp = vc["disk_mirror_path"]
    if not _is_confined_rel_path(dmp, suffix=".view.json") or not str(
        dmp
    ).startswith("widgets/"):
      col.err(
          f"{path}.disk_mirror_path",
          "unsafe_path",
          "disk_mirror_path must be a confined 'widgets/<slug>.view.json' path",
      )

  pschema = vc.get("params_schema")
  if not isinstance(pschema, dict):
    col.err(
        f"{path}.params_schema",
        "invalid_type",
        "'params_schema' must be an object",
    )
    pschema = {}
  else:
    for pname, pdef in pschema.items():
      pp = f"{path}.params_schema.{pname}"
      if not _is_ident(pname) or not isinstance(pdef, dict):
        col.err(pp, "invalid_param_schema", f"invalid param schema '{pname}'")
        continue
      _check_exact_keys(
          pdef,
          frozenset({
              "type",
              "default",
              "enum",
              "min",
              "max",
              "required",
              "url",
              "label",
              "description",
          }),
          pp,
          col,
          required=frozenset({"type"}),
      )
      if pdef.get("label") is not None and not isinstance(pdef["label"], str):
        col.err(f"{pp}.label", "invalid_type", "param 'label' must be a string")
      ptype = pdef.get("type")
      if ptype not in PARAM_TYPES:
        col.err(
            f"{pp}.type",
            "invalid_param_type",
            f"param type must be in {sorted(PARAM_TYPES)}",
        )
      elif (
          "default" in pdef
          and pdef["default"] is not None
          and not _param_value_matches(ptype, pdef["default"])
      ):
        col.err(
            f"{pp}.default",
            "invalid_param_default",
            f"default does not match type '{ptype}'",
        )

  own_stores = _validate_data_ownership(
      vc.get("data_ownership"),
      f"{path}.data_ownership",
      col,
      origin=origin,
      tainted=tainted,
  )
  all_stores = own_stores | set(spec_summary.get("store_ids") or [])
  if len(all_stores) > 1:
    if not _is_true(vc.get("federated_store_badge")):
      col.err(
          f"{path}.federated_store_badge",
          "missing_store_badge",
          f"multi-store ViewClass ({sorted(all_stores)}) must set"
          " federated_store_badge: true",
          "Display a source-store badge on federated tiles/rows so staging and"
          " primary data never blur.",
      )
    if spec_summary.get("has_write_actions"):
      col.err(
          f"{path}.data_ownership",
          "cross_store_write",
          "federated multi-store ViewClass cannot declare write actions across"
          " multiple stores",
      )

  surfaces = vc.get("supported_surfaces")
  if (
      not isinstance(surfaces, list)
      or not surfaces
      or not all(s in VIEW_SURFACES for s in surfaces)
  ):
    col.err(
        f"{path}.supported_surfaces",
        "invalid_surfaces",
        "supported_surfaces must be a non-empty subset of"
        f" {sorted(VIEW_SURFACES)}",
    )
    surfaces = []
  if vc.get("default_size_slot") not in SIZE_SLOTS:
    col.err(
        f"{path}.default_size_slot",
        "invalid_size_slot",
        "default_size_slot must be sm|md|lg",
    )
  lifecycle = vc.get("lifecycle")
  if lifecycle not in CLASS_LIFECYCLES:
    col.err(
        f"{path}.lifecycle",
        "invalid_lifecycle",
        f"lifecycle must be in {sorted(CLASS_LIFECYCLES)}",
    )
  elif lifecycle == "trashed" and (
      not _is_int(vc.get("trash_expires_ms")) or vc["trash_expires_ms"] <= 0
  ):
    col.err(
        f"{path}.trash_expires_ms",
        "missing_field",
        "trashed ViewClass requires positive trash_expires_ms",
    )

  return {
      "id": vc_id,
      "slug": slug,
      "paradigm": paradigm,
      "ring": ring,
      "tainted": tainted,
      "supported_surfaces": surfaces,
      "params_schema": pschema,
      "spec": spec_summary,
  }


def _validate_view_instance(
    inst: Any,
    path: str,
    col: _Collector,
    *,
    class_info: Mapping[str, Any],
) -> tuple[str | None, list[tuple[str, str]]]:
  """Validates a ViewInstance binding and returns its link edges."""
  edges: list[tuple[str, str]] = []
  if not isinstance(inst, dict):
    col.err(path, "invalid_type", "ViewInstance must be an object")
    return None, edges
  _check_exact_keys(
      inst,
      frozenset({
          "kind",
          "id",
          "class_id",
          "block_id",
          "title_override",
          "upgrade_policy",
          "pinned_class_version",
          "surface",
          "placement",
          "param_values",
          "filter_state",
          "link_bindings",
          "detached_snapshot",
          "lifecycle",
          "soft_close_expires_ms",
      }),
      path,
      col,
      required=frozenset({
          "id",
          "class_id",
          "upgrade_policy",
          "surface",
          "placement",
          "param_values",
          "filter_state",
          "lifecycle",
      }),
  )
  iid = inst.get("id")
  if not _is_ident(iid) or not str(iid).startswith("vi_"):
    col.err(
        f"{path}.id",
        "invalid_instance_id",
        "ViewInstance id must match 'vi_<id>'",
    )
    iid = None
  if class_info.get("id") and inst.get("class_id") != class_info["id"]:
    col.err(
        f"{path}.class_id",
        "class_id_mismatch",
        f"instance class_id {inst.get('class_id')!r} does not match"
        f" '{class_info['id']}'",
    )
  upol = inst.get("upgrade_policy")
  if upol not in ("follow_latest", "pin_version"):
    col.err(
        f"{path}.upgrade_policy",
        "invalid_upgrade_policy",
        "upgrade_policy must be follow_latest|pin_version",
    )
  elif upol == "pin_version" and (
      not _is_int(inst.get("pinned_class_version"))
      or inst["pinned_class_version"] < 1
  ):
    col.err(
        f"{path}.pinned_class_version",
        "missing_field",
        "pin_version requires pinned_class_version >= 1",
    )

  surface = inst.get("surface")
  allowed_surfaces = class_info.get("supported_surfaces") or []
  if surface not in VIEW_SURFACES:
    col.err(
        f"{path}.surface",
        "invalid_surface",
        f"surface must be in {sorted(VIEW_SURFACES)}",
    )
  elif allowed_surfaces and surface not in allowed_surfaces:
    col.err(
        f"{path}.surface",
        "unsupported_surface",
        f"surface '{surface}' is not in class supported_surfaces"
        f" {allowed_surfaces}",
    )

  pl = inst.get("placement")
  if not isinstance(pl, dict):
    col.err(f"{path}.placement", "invalid_type", "placement must be an object")
  else:
    _check_exact_keys(
        pl,
        frozenset({
            "workbench_id",
            "workbench_scope",
            "container_id",
            "page_slug",
            "page_nav",
            "order",
            "grid",
            "split_ratio",
            "size_slot",
            "pinned",
        }),
        f"{path}.placement",
        col,
        required=frozenset({"workbench_id", "order", "size_slot", "pinned"}),
    )
    _require_str(pl, "workbench_id", f"{path}.placement", col)
    wb_scope = pl.get("workbench_scope")
    if wb_scope is not None and (
        not isinstance(wb_scope, str) or wb_scope not in WORKBENCH_SCOPES
    ):
      col.err(
          f"{path}.placement.workbench_scope",
          "invalid_workbench_scope",
          "workbench_scope must be personal|shared",
      )
    if not _is_int(pl.get("order")) or pl["order"] < 0:
      col.err(
          f"{path}.placement.order",
          "invalid_type",
          "placement.order must be an integer >= 0",
      )
    if pl.get("size_slot") not in SIZE_SLOTS:
      col.err(
          f"{path}.placement.size_slot",
          "invalid_size_slot",
          "size_slot must be sm|md|lg",
      )
    if not _is_bool(pl.get("pinned")):
      col.err(
          f"{path}.placement.pinned", "invalid_type", "pinned must be a boolean"
      )
    if pl.get("split_ratio") is not None:
      sr = pl["split_ratio"]
      if not _is_finite_num(sr) or not (0.20 <= float(sr) <= 0.80):
        col.err(
            f"{path}.placement.split_ratio",
            "out_of_range",
            "split_ratio must be within 0.20..=0.80",
        )
    if pl.get("grid") is not None:
      gr = pl["grid"]
      if (
          not isinstance(gr, dict)
          or not _is_int(gr.get("col_span"))
          or gr["col_span"] < 1
          or not _is_int(gr.get("row_span"))
          or gr["row_span"] < 1
      ):
        col.err(
            f"{path}.placement.grid",
            "invalid_grid",
            "grid requires integer col_span >= 1 and row_span >= 1",
        )
    pslug = pl.get("page_slug")
    if surface == "page" or pslug is not None:
      if (
          not isinstance(pslug, str)
          or not pslug.startswith("v_")
          or len(pslug) > MAX_PAGE_ID_LEN
          or not PAGE_ID_RE.fullmatch(pslug)
          or pslug in SHELL_RESERVED_PAGES
          or pslug[2:] in SHELL_RESERVED_PAGES
      ):
        col.err(
            f"{path}.placement.page_slug",
            "invalid_page_slug",
            f"page_slug {pslug!r} must be 'v_<page_key>' (<= {MAX_PAGE_ID_LEN}"
            " chars, lowercase, non-reserved)",
        )
    if pl.get("page_nav") is not None and pl.get("page_nav") not in (
        "primary",
        "none",
    ):
      col.err(
          f"{path}.placement.page_nav",
          "invalid_page_nav",
          "page_nav must be 'primary' or 'none'",
      )

  # Param value validation
  pvals = inst.get("param_values")
  pschema = class_info.get("params_schema") or {}
  if not isinstance(pvals, dict):
    col.err(
        f"{path}.param_values", "invalid_type", "param_values must be an object"
    )
  else:
    for pname, pdef in pschema.items():
      if (
          isinstance(pdef, dict)
          and _is_true(pdef.get("required"))
          and pname not in pvals
      ):
        col.err(
            f"{path}.param_values.{pname}",
            "missing_param",
            f"missing required param '{pname}'",
        )
    for pname, pval in pvals.items():
      if pname not in pschema:
        col.err(
            f"{path}.param_values.{pname}",
            "unknown_param",
            f"unknown instance param '{pname}'",
        )
        continue
      pdef = pschema[pname]
      ptype = pdef.get("type")
      if not _param_value_matches(ptype, pval):
        col.err(
            f"{path}.param_values.{pname}",
            "invalid_param_value",
            f"value does not match type '{ptype}'",
        )
      elif (
          "enum" in pdef
          and isinstance(pdef["enum"], list)
          and pval not in pdef["enum"]
      ):
        col.err(
            f"{path}.param_values.{pname}",
            "invalid_param_value",
            f"value {pval!r} not in enum {pdef['enum']}",
        )
      elif ptype == "number":
        if _is_finite_num(pdef.get("min")) and float(pval) < float(pdef["min"]):
          col.err(
              f"{path}.param_values.{pname}",
              "out_of_range",
              f"value {pval} < min {pdef['min']}",
          )
        if _is_finite_num(pdef.get("max")) and float(pval) > float(pdef["max"]):
          col.err(
              f"{path}.param_values.{pname}",
              "out_of_range",
              f"value {pval} > max {pdef['max']}",
          )

  if not isinstance(inst.get("filter_state"), dict):
    col.err(
        f"{path}.filter_state", "invalid_type", "filter_state must be an object"
    )

  for li, lb in enumerate(inst.get("link_bindings") or []):
    lp = f"{path}.link_bindings[{li}]"
    if not isinstance(lb, dict):
      col.err(lp, "invalid_type", "ParamLinkBinding must be an object")
      continue
    _check_exact_keys(
        lb,
        frozenset(
            {"from_instance", "source_key", "target_instance", "target_param"}
        ),
        lp,
        col,
        required=frozenset(
            {"from_instance", "source_key", "target_instance", "target_param"}
        ),
    )
    src_i = _require_str(lb, "from_instance", lp, col)
    _require_str(lb, "source_key", lp, col)
    dst_i = _require_str(lb, "target_instance", lp, col)
    _require_str(lb, "target_param", lp, col)
    if src_i and dst_i:
      edges.append((src_i, dst_i))

  snap = inst.get("detached_snapshot")
  if snap is not None:
    sp = f"{path}.detached_snapshot"
    if not isinstance(snap, dict) or not isinstance(
        snap.get("frozen_document"), dict
    ):
      col.err(
          sp,
          "invalid_snapshot",
          "detached_snapshot requires frozen_document UiDocument",
      )
    else:
      snap_sum = _validate_ui_document(
          snap["frozen_document"],
          col,
          path=f"{sp}.frozen_document",
          mode="widget",
          tainted_override=True,
      )
      if snap_sum.get("write_commands", 0) > 0:
        col.err(
            sp,
            "mutable_snapshot",
            "detached_snapshot.frozen_document must have 0 mutating commands",
        )

  lc = inst.get("lifecycle")
  if lc not in INSTANCE_LIFECYCLES:
    col.err(
        f"{path}.lifecycle",
        "invalid_lifecycle",
        f"lifecycle must be in {sorted(INSTANCE_LIFECYCLES)}",
    )
  elif lc == "soft_closed" and (
      not _is_int(inst.get("soft_close_expires_ms"))
      or inst["soft_close_expires_ms"] <= 0
  ):
    col.err(
        f"{path}.soft_close_expires_ms",
        "missing_field",
        "soft_closed instance requires soft_close_expires_ms",
    )
  return iid, edges


def _check_link_cycles(
    edges: Sequence[tuple[str, str]], path: str, col: _Collector
) -> None:
  """Rejects cyclic inter-view parameter link bindings."""
  adj: dict[str, list[str]] = {}
  for src, dst in edges:
    adj.setdefault(src, []).append(dst)
  state: dict[str, int] = {}

  def _dfs(node: str) -> bool:
    state[node] = 1
    for nxt in adj.get(node, ()):
      st = state.get(nxt, 0)
      if st == 1 or (st == 0 and _dfs(nxt)):
        return True
    state[node] = 2
    return False

  for node in sorted(adj):
    if state.get(node, 0) == 0 and _dfs(node):
      col.err(
          path,
          "E_VIEW_LINK_CYCLE",
          "cyclic inter-view link_param binding detected across instances",
          "Break the cycle so parameter links form a strict DAG.",
      )
      return


def _validate_view_bundle(
    bundle: Any,
    col: _Collector,
    *,
    mode: str = "widget",
    tainted_override: bool = False,
) -> dict[str, Any]:
  """Validates a ViewBundle (ViewClass, instances, triggers, delete_plan)."""
  if not isinstance(bundle, dict):
    col.err("$", "schema_error", "ViewBundle must be a JSON object")
    return {}
  _check_exact_keys(
      bundle,
      frozenset({"v", "view_class", "instances", "triggers", "delete_plan"}),
      "$",
      col,
      required=frozenset({"view_class"}),
  )
  if "v" in bundle and (bundle["v"] != 1 or _is_bool(bundle["v"])):
    col.err("$.v", "unsupported_version", "ViewBundle v must be 1")
  cinfo = _validate_view_class(
      bundle.get("view_class"),
      col,
      path="$.view_class",
      mode=mode,
      tainted_override=tainted_override,
  )
  instances = bundle.get("instances") or []
  seen_iids: set[str] = set()
  all_edges: list[tuple[str, str]] = []
  if not isinstance(instances, list):
    col.err("$.instances", "invalid_type", "'instances' must be an array")
    instances = []
  else:
    for idx, inst in enumerate(instances):
      iid, edges = _validate_view_instance(
          inst, f"$.instances[{idx}]", col, class_info=cinfo
      )
      if iid:
        if iid in seen_iids:
          col.err(
              f"$.instances[{idx}].id",
              "E_DUPLICATE_ID",
              f"duplicate ViewInstance id '{iid}'",
          )
        seen_iids.add(iid)
      all_edges.extend(edges)
  _check_link_cycles(all_edges, "$.instances", col)

  triggers = bundle.get("triggers") or []
  if not isinstance(triggers, list):
    col.err("$.triggers", "invalid_type", "'triggers' must be an array")
    triggers = []
  else:
    for ti, trig in enumerate(triggers):
      tp = f"$.triggers[{ti}]"
      if not isinstance(trig, dict):
        col.err(tp, "invalid_type", "trigger must be an object")
        continue
      _check_exact_keys(
          trig,
          frozenset({
              "id",
              "min_interval_ms",
              "max_runs_per_day",
              "max_tokens_per_run",
              "keep_alive_detached",
          }),
          tp,
          col,
          required=frozenset({
              "id",
              "min_interval_ms",
              "max_runs_per_day",
              "max_tokens_per_run",
          }),
      )
      if not _is_ident(trig.get("id")):
        col.err(f"{tp}.id", "invalid_identifier", "invalid trigger id")
      if (
          not _is_int(trig.get("min_interval_ms"))
          or trig["min_interval_ms"] < 1_000
      ):
        col.err(
            f"{tp}.min_interval_ms",
            "out_of_range",
            "min_interval_ms must be >= 1000",
        )
      if (
          not _is_int(trig.get("max_runs_per_day"))
          or trig["max_runs_per_day"] < 1
      ):
        col.err(
            f"{tp}.max_runs_per_day",
            "out_of_range",
            "max_runs_per_day must be >= 1",
        )
      if (
          not _is_int(trig.get("max_tokens_per_run"))
          or trig["max_tokens_per_run"] < 0
      ):
        col.err(
            f"{tp}.max_tokens_per_run",
            "out_of_range",
            "max_tokens_per_run must be >= 0",
        )

  if bundle.get("delete_plan") is not None:
    _validate_delete_plan(bundle["delete_plan"], col, path="$.delete_plan")

  return {
      "class_id": cinfo.get("id"),
      "paradigm": cinfo.get("paradigm"),
      "instances": len(instances),
      "triggers": len(triggers),
      "tainted": cinfo.get("tainted", False),
  }


# --- 4. Three-phase `ClassDeletionPlan` / deletion-request validator ---


def _validate_delete_plan(
    plan: Any,
    col: _Collector,
    *,
    path: str = "$",
    tainted_override: bool = False,
) -> dict[str, Any]:
  """Validates a 3-phase ClassDeletionPlan and policy safety invariants."""
  if not isinstance(plan, dict):
    col.err(path, "schema_error", "ClassDeletionPlan must be a JSON object")
    return {}
  _scan_tree(
      plan,
      path,
      0,
      24,
      col,
      forbid_external_urls=True,
      skip_color_keys=frozenset({"plan_hash", "expected_plan_hash"}),
  )
  _check_exact_keys(
      plan,
      frozenset({
          "kind",
          "class_id",
          "slug",
          "origin",
          "ring",
          "door",
          "plan_hash",
          "expected_plan_hash",
          "instance_policy",
          "data_policy",
          "caller_principal",
          "caller_role",
          "include_other_principals",
          "offline",
          "tainted",
          "live_instances",
          "owned_triggers",
          "owned_data_summary",
          "cross_app_impact",
          "purge_targets",
          "shared_reads_untouched",
          "registered_surfaces",
          "trash_path",
          "trash_expires_ms",
          "export_path",
          "confirm",
      }),
      path,
      col,
      required=frozenset({
          "class_id",
          "slug",
          "origin",
          "door",
          "plan_hash",
          "instance_policy",
          "data_policy",
          "live_instances",
          "owned_data_summary",
          "shared_reads_untouched",
          "registered_surfaces",
          "confirm",
      }),
  )
  if tainted_override or _is_true(plan.get("tainted")):
    col.err(
        path,
        "E_TAINT_BLOCKED",
        "view_class_delete is blocked from tainted contexts",
    )
  if _is_true(plan.get("offline")):
    col.err(
        f"{path}.offline",
        "E_OFFLINE_ONE_WAY",
        "one_way view_class_delete must fail closed while offline",
    )
  origin = plan.get("origin")
  ring = plan.get("ring")
  if origin in ("builtin", "plugin") or ring in FIRST_PARTY_RINGS:
    col.err(
        f"{path}.origin",
        "E_VIEW_CLASS_BUILTIN",
        "compiled builtin/plugin ViewClasses cannot be deleted (disable via"
        " config.toml instead)",
    )
  elif origin not in CLASS_ORIGINS:
    col.err(
        f"{path}.origin",
        "invalid_origin",
        f"origin must be in {sorted(CLASS_ORIGINS)}",
    )

  slug = plan.get("slug")
  if not isinstance(slug, str) or not SLUG_RE.fullmatch(slug):
    col.err(f"{path}.slug", "invalid_slug", f"invalid slug {slug!r}")
    slug = ""
  cid = _require_str(plan, "class_id", path, col)
  if slug and cid and cid != f"vc_{slug}" and not cid.endswith(f".{slug}"):
    col.err(
        f"{path}.class_id",
        "invalid_class_id",
        f"class_id '{cid}' must match slug '{slug}'",
    )

  if plan.get("door") not in ("one_way", "one-way"):
    col.err(
        f"{path}.door",
        "door_mismatch",
        "view_class_delete must declare door 'one_way'",
    )

  phash = _require_str(plan, "plan_hash", path, col)
  ehash = plan.get("expected_plan_hash")
  if ehash is not None and ehash != phash:
    col.err(
        f"{path}.plan_hash",
        "E_PLAN_STALE",
        "plan_hash does not match expected_plan_hash; re-run"
        " view_class_delete_plan",
    )

  ipol = plan.get("instance_policy")
  if ipol not in INSTANCE_POLICIES:
    col.err(
        f"{path}.instance_policy",
        "invalid_instance_policy",
        f"instance_policy {ipol!r} must be in {sorted(INSTANCE_POLICIES)}",
    )
  dpol = plan.get("data_policy")
  if dpol not in DATA_POLICIES:
    col.err(
        f"{path}.data_policy",
        "invalid_data_policy",
        f"data_policy {dpol!r} must be in {sorted(DATA_POLICIES)}",
    )

  live = plan.get("live_instances")
  if not isinstance(live, list):
    col.err(
        f"{path}.live_instances",
        "invalid_type",
        "live_instances must be an array",
    )
    live = []
  else:
    if ipol == "block_if_active" and live:
      col.err(
          f"{path}.instance_policy",
          "E_VIEW_CLASS_IN_USE",
          f"cannot delete ViewClass with {len(live)} live instance(s) under"
          " block_if_active",
          "Choose 'detach_snapshot' (read-only freeze) or 'cascade_remove'"
          " after human confirmation.",
      )
    caller = plan.get("caller_principal")
    role = plan.get("caller_role", "member")
    inc_others = _is_true(plan.get("include_other_principals"))
    for li, item in enumerate(live):
      if not isinstance(item, dict) or not _is_non_empty_str(item.get("id")):
        col.err(
            f"{path}.live_instances[{li}]",
            "invalid_type",
            "live_instance entry requires 'id'",
        )
        continue
      owner = item.get("owner")
      if (
          ipol == "cascade_remove"
          and _is_non_empty_str(caller)
          and _is_non_empty_str(owner)
          and owner != caller
          and _is_true(item.get("pinned"))
          and (role not in ("owner", "admin") or not inc_others)
      ):
        col.err(
            f"{path}.live_instances[{li}]",
            "cross_principal_cascade_blocked",
            "cannot cascade another principal's pinned instance"
            f" ('{item['id']}', owner '{owner}')",
            "Requires owner/admin role and include_other_principals: true, or"
            " use detach_snapshot.",
        )

  shared = plan.get("shared_reads_untouched")
  shared_names: set[str] = set()
  if not isinstance(shared, list):
    col.err(
        f"{path}.shared_reads_untouched",
        "invalid_type",
        "shared_reads_untouched must be an array",
    )
  else:
    for item in shared:
      if isinstance(item, str):
        shared_names.add(item)
      elif isinstance(item, dict):
        for k in ("table", "path", "edge_kind"):
          if isinstance(item.get(k), str):
            shared_names.add(item[k])
        for t in item.get("tags") or []:
          if isinstance(t, str):
            shared_names.add(t)

  ods = plan.get("owned_data_summary")
  if not isinstance(ods, dict):
    col.err(
        f"{path}.owned_data_summary",
        "invalid_type",
        "owned_data_summary must be an object",
    )
  else:
    for mp in ods.get("markdown_paths") or []:
      if not _is_confined_rel_path(mp, suffix=".md"):
        col.err(
            f"{path}.owned_data_summary.markdown_paths",
            "unsafe_path",
            f"unsafe markdown path {mp!r}",
        )
      elif mp in shared_names:
        col.err(
            f"{path}.owned_data_summary.markdown_paths",
            "E_SHARED_DATA_PROTECTED",
            f"shared markdown path '{mp}' cannot be included in owned deletion"
            " summary",
        )

  for pi, target in enumerate(plan.get("purge_targets") or []):
    tstr = str(target)
    base = tstr.split(":", 1)[-1]
    if (
        tstr in shared_names
        or base in shared_names
        or base in PROTECTED_DOMAIN_KINDS
    ):
      col.err(
          f"{path}.purge_targets[{pi}]",
          "E_SHARED_DATA_PROTECTED",
          f"purge target '{tstr}' touches protected shared/domain data;"
          " shared_reads must never be purged",
      )
    if dpol == "retain":
      col.err(
          f"{path}.purge_targets[{pi}]",
          "policy_mismatch",
          "data_policy 'retain' must not list destructive purge_targets",
      )

  if dpol in ("trash_then_purge", "export_then_purge"):
    tpath = plan.get("trash_path")
    if tpath is not None and (
        not _is_confined_rel_path(tpath, allow_dir=True)
        or not str(tpath).startswith(".trash/")
    ):
      col.err(
          f"{path}.trash_path",
          "unsafe_path",
          "trash_path must be confined under '.trash/<slug>-<ts>'",
      )
    if (
        not _is_int(plan.get("trash_expires_ms"))
        or plan["trash_expires_ms"] <= 0
    ):
      col.err(
          f"{path}.trash_expires_ms",
          "missing_field",
          f"data_policy '{dpol}' requires positive trash_expires_ms",
      )
  if dpol == "export_then_purge":
    epath = plan.get("export_path")
    if not _is_confined_rel_path(epath, allow_dir=True) or not str(
        epath
    ).startswith("exports/"):
      col.err(
          f"{path}.export_path",
          "unsafe_path",
          "export_then_purge requires confined 'exports/<slug>-<ts>'"
          " export_path",
      )

  if "cross_app_impact" in plan and not isinstance(
      plan.get("cross_app_impact"), dict
  ):
    col.err(
        f"{path}.cross_app_impact",
        "invalid_type",
        "cross_app_impact must be an object",
    )

  if not isinstance(plan.get("registered_surfaces"), list):
    col.err(
        f"{path}.registered_surfaces",
        "invalid_type",
        "registered_surfaces must be an array",
    )

  cfm = plan.get("confirm")
  if not isinstance(cfm, dict):
    col.err(
        f"{path}.confirm",
        "missing_confirm",
        "class deletion requires human confirm metadata",
    )
  else:
    _check_exact_keys(
        cfm,
        frozenset({
            "title",
            "summary",
            "blast_radius",
            "confirm_label",
            "cancel_label",
            "tone",
            "require_match",
        }),
        f"{path}.confirm",
        col,
        required=frozenset(
            {"title", "summary", "blast_radius", "confirm_label"}
        ),
    )
    for ck in ("title", "summary", "blast_radius", "confirm_label"):
      _require_str(cfm, ck, f"{path}.confirm", col)
    if dpol == "purge_now" and slug and cfm.get("require_match") != slug:
      col.err(
          f"{path}.confirm.require_match",
          "missing_typed_slug_confirm",
          f"data_policy 'purge_now' requires confirm.require_match == '{slug}'",
      )

  return {
      "class_id": cid,
      "instance_policy": ipol,
      "data_policy": dpol,
      "live_instances": len(live),
  }


# --- Public entry points & CLI ---


def detect_kind(payload: Any) -> str:
  """Infers the canonical validation kind from a parsed JSON payload."""
  if not isinstance(payload, dict):
    return "view-spec"
  if "view_class" in payload:
    return "view-bundle"
  if (
      "instance_policy" in payload
      or "data_policy" in payload
      or payload.get("kind") == "class_deletion_plan"
  ):
    return "delete-plan"
  if (
      "paradigm" in payload
      or "data_ownership" in payload
      or payload.get("kind") == "view_class"
  ):
    return "view-class"
  if "schemaVersion" in payload or "root" in payload:
    return "ui-doc"
  return "view-spec"


def parse_strict_json(raw_text: str) -> Any:
  """Parses JSON rejecting duplicate keys and NaN/Infinity constants."""

  def _no_dupes(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for k, v in pairs:
      if k in out:
        raise ValueError(f"duplicate JSON key '{k}'")
      out[k] = v
    return out

  def _no_const(token: str) -> Any:
    raise ValueError(f"non-finite JSON constant '{token}' is forbidden")

  return json.loads(
      raw_text, object_pairs_hook=_no_dupes, parse_constant=_no_const
  )


def validate_payload(
    payload: Any,
    *,
    kind: str = "auto",
    mode: str = "widget",
    tainted: bool = False,
    raw_size: int | None = None,
) -> ValidationResult:
  """Validates an in-memory JSON payload and returns a ValidationResult."""
  if mode not in MOUNT_MODES:
    raise ValueError(
        f"invalid mount mode '{mode}'; expected inline|widget|layout"
    )
  resolved = detect_kind(payload) if kind == "auto" else kind
  col = _Collector()
  if resolved == "view-spec":
    summary = _validate_view_spec(
        payload, col, tainted_override=tainted, raw_size=raw_size
    )
  elif resolved == "ui-doc":
    summary = _validate_ui_document(
        payload, col, mode=mode, tainted_override=tainted, raw_size=raw_size
    )
  elif resolved == "view-class":
    summary = _validate_view_class(
        payload, col, mode=mode, tainted_override=tainted
    )
  elif resolved == "view-bundle":
    summary = _validate_view_bundle(
        payload, col, mode=mode, tainted_override=tainted
    )
  elif resolved == "delete-plan":
    summary = _validate_delete_plan(payload, col, tainted_override=tainted)
  else:
    raise ValueError(f"unknown validation kind '{resolved}'")
  return ValidationResult(
      kind=resolved,
      diagnostics=tuple(col.errors),
      warnings=tuple(col.warnings),
      summary=summary,
  )


def validate_json_text(
    raw_text: str,
    *,
    kind: str = "auto",
    mode: str = "widget",
    tainted: bool = False,
) -> ValidationResult:
  """Parses strict JSON text and validates the resulting payload."""
  raw_size = len(raw_text.encode("utf-8"))
  try:
    payload = parse_strict_json(raw_text)
  except ValueError as exc:
    diag = Diagnostic("$", "invalid_json", f"malformed JSON: {exc}")
    return ValidationResult(
        kind="unknown" if kind == "auto" else kind,
        diagnostics=(diag,),
        warnings=(),
        summary={"bytes": raw_size},
    )
  return validate_payload(
      payload, kind=kind, mode=mode, tainted=tainted, raw_size=raw_size
  )


def validate_file(
    file_path: str | pathlib.Path,
    *,
    kind: str = "auto",
    mode: str = "widget",
    tainted: bool = False,
) -> ValidationResult:
  """Reads a UTF-8 JSON file from disk and validates its contents."""
  p = pathlib.Path(file_path)
  try:
    raw_text = p.read_text(encoding="utf-8")
  except (OSError, UnicodeDecodeError) as exc:
    diag = Diagnostic(str(p), "io_error", f"cannot read UTF-8 JSON file: {exc}")
    return ValidationResult(
        kind="unknown" if kind == "auto" else kind,
        diagnostics=(diag,),
        warnings=(),
        summary={},
    )
  return validate_json_text(raw_text, kind=kind, mode=mode, tainted=tainted)


def main(argv: Sequence[str] | None = None) -> int:
  """CLI entry point; returns 0 on success and non-zero on failure."""
  parser = argparse.ArgumentParser(
      description=(
          "Deterministically validate Impromptu View specs, classes, bundles,"
          " and deletion plans."
      )
  )
  parser.add_argument(
      "paths",
      nargs="+",
      help="JSON file path(s) to validate, or '-' to read from stdin.",
  )
  parser.add_argument(
      "--kind",
      choices=(
          "auto",
          "view-spec",
          "ui-doc",
          "view-class",
          "view-bundle",
          "delete-plan",
      ),
      default="auto",
      help="Expected document kind (default: auto-detect).",
  )
  parser.add_argument(
      "--mode",
      choices=("inline", "widget", "layout"),
      default="widget",
      help=(
          "MountMode budget profile for imp.doc@1 UiDocument validation"
          " (default: widget)."
      ),
  )
  parser.add_argument(
      "--tainted",
      action="store_true",
      help="Enforce strict Ring 3b / surfaceTainted read-only clamping.",
  )
  parser.add_argument(
      "--strict-warnings",
      action="store_true",
      help="Exit non-zero if any UX/data-modeling warnings are emitted.",
  )
  parser.add_argument(
      "--json",
      action="store_true",
      dest="json_out",
      help="Emit machine-readable JSON validation report.",
  )
  args = parser.parse_args(list(argv) if argv is not None else None)
  if "-" in args.paths and len(args.paths) > 1:
    parser.error("'-' (stdin) cannot be combined with file paths")

  reports: list[dict[str, Any]] = []
  all_ok = True
  for target in args.paths:
    if target == "-":
      res = validate_json_text(
          sys.stdin.read(), kind=args.kind, mode=args.mode, tainted=args.tainted
      )
    else:
      res = validate_file(
          target, kind=args.kind, mode=args.mode, tainted=args.tainted
      )
    ok = res.is_ok(strict_warnings=args.strict_warnings)
    all_ok = all_ok and ok
    rep = res.to_dict(strict_warnings=args.strict_warnings)
    rep["target"] = target
    reports.append(rep)
    if not args.json_out:
      if ok:
        print(f"OK {target} ({res.kind}, {len(res.warnings)} warning(s))")
        for w in res.warnings:
          print(f"  {w.format_line()}")
      else:
        print(
            f"FAIL {target} ({res.kind}: {len(res.diagnostics)} error(s),"
            f" {len(res.warnings)} warning(s))",
            file=sys.stderr,
        )
        for d in res.diagnostics:
          print(f"  {d.format_line()}", file=sys.stderr)
        for w in res.warnings:
          print(f"  {w.format_line()}", file=sys.stderr)

  if args.json_out:
    out = (
        reports[0] if len(reports) == 1 else {"ok": all_ok, "results": reports}
    )
    print(json.dumps(out, indent=2, sort_keys=False))
  return 0 if all_ok else 1


if __name__ == "__main__":
  sys.exit(main())
