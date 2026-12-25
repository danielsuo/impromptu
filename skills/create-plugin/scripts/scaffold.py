#!/usr/bin/env python3
"""Idempotent, zero-dependency scaffolder for Impromptu plugins.

Generates `asset`, `oop` (POSIX shell or Rust `core::rpc` v1), and `inproc`
(Rust `core::Plugin` crate) plugin directories from `../templates/*.tmpl`,
validates the rendered manifest and wiring offline, and runs `imp plugin check`
against a staged copy before writing to the target directory.
"""

from __future__ import annotations

import argparse
from collections.abc import Mapping, Sequence
import dataclasses
import importlib
import json
import math
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile
from typing import Any

tomllib: Any = (
    importlib.import_module("tomllib") if sys.version_info >= (3, 11) else None
)

Path = pathlib.Path
PurePosixPath = pathlib.PurePosixPath
dataclass = dataclasses.dataclass

SCRIPT_DIR = Path(os.path.abspath(__file__)).parent
TEMPLATES_DIR = SCRIPT_DIR.parent / "templates"

CORE_PLUGIN_RPC_VERSION = 1
MAX_DESCRIPTION_CHARS = 240
SKILL_MAX_LINES = 250
SKILL_MAX_BYTES = 16 * 1024
SKILL_DESC_MAX_BYTES = 512

NAME_RE = re.compile(r"[a-z][a-z0-9_-]{0,62}")
CONTRACT_NAME_RE = re.compile(r"[a-z][a-z0-9_]{0,62}")
SETUP_BINARY_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,62}")
SETUP_SECRET_KEY_RE = re.compile(r"[A-Z][A-Z0-9_]{1,63}")
SETUP_RECIPE_ID_RE = re.compile(r"[a-z][a-z0-9_-]{0,31}")
# Matches `core::plugin::is_valid_plugin_ident` (core/src/plugin/validate.rs).
PLUGIN_IDENT_RE = re.compile(r"[A-Za-z0-9_-]{1,128}")
PLACEHOLDER_RE = re.compile(r"\{\{([A-Z0-9_]+)\}\}")
PLAIN_JS_SUFFIXES = frozenset({".js", ".mjs", ".cjs", ".jsx"})
COMPILED_WIDGET_EXT_TO_SRC = {".js": ".ts", ".mjs": ".mts"}
HEX_COLOR_RE = re.compile(r"#[0-9a-fA-F]{3,8}\b")
ANY_ESCAPE_RE = re.compile(r":\s*any\b|\bas\s+any\b")
LEGACY_WINDOW_RE = re.compile(r"window\.(?:__IMP_|IMP_|TMUX_)")
TABLIST_RE = re.compile(r"""role\s*[:=]\s*['"]tablist['"]""")

RESERVED_NAMES = frozenset({
    # Kernel, workspace, and manifest-reserved identifiers.
    "core",
    "imp",
    "ui",
    "ui_assets",
    "local",
    "impromptu",
    "host",
    "eval",
    "agent",
    "config",
    "plugin",
    "plugins",
    "src",
    "tests",
    "verifiers",
    "target",
    # Rust strict and reserved keywords (prevents invalid module/type names).
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "gen",
    "macro",
    "override",
    "priv",
    "try",
    "typeof",
    "unsized",
    "virtual",
    "yield",
})

# Mirrors core/src/plugin/protocol.rs::Capability.
VALID_CAPABILITIES = frozenset({
    "tools",
    "events.blocking",
    "events.async",
    "events.observe",
    "events.emit",
    "skills",
    "widgets",
    "layouts",
    "themes",
    "tables",
    "models",
    "tools.invoke",
})

# Mirrors core/src/plugin/manifest.rs::ManifestCapabilities.
VALID_CAPABILITY_KEYS = frozenset({
    "allow",
    "emit_allow",
    "tables_allow",
    "read_tables",
    "write_tables",
    "allow_in_subagent",
})

# Mirrors core/src/plugin/manifest.rs::PluginGroupDecl.
VALID_GROUP_KEYS = frozenset({
    "name",
    "description",
    "scope",
    "kind",
    "default_enabled",
    "pinned",
    "requires",
    "emit_schemes",
    "callbacks",
    "on",
    "emits",
    "lifecycle_emits",
    "event_schemas",
    "state_reads",
    "state_writes",
    "tools",
    "config_schema",
})

VALID_GROUP_SCOPES = frozenset({"agent", "store"})
VALID_GROUP_KINDS = frozenset({"capability", "policy", "adapter", "observer"})
VALID_DOORS = frozenset({"read", "two_way", "one_way"})
VALID_CALLBACK_MODES = frozenset({"blocking", "async", "observe"})

# Mirrors specs/plugin-setup.md §2 (`plugin.toml [setup]` static rules).
VALID_SETUP_KEYS = frozenset({
    "require_any_binary",
    "docs_url",
    "requires_binaries",
    "auth",
    "secrets",
})
VALID_SETUP_BINARY_KEYS = frozenset({
    "name",
    "binary",
    "config_key",
    "version_args",
    "version_regex",
    "identity_match",
    "min_version",
    "optional",
    "any_of",
    "docs_url",
    "install",
    "uninstall",
    "manual_uninstall_instructions",
})
VALID_SETUP_OS_KEYS = frozenset({"macos", "linux", "windows"})
VALID_SETUP_RECIPE_KEYS = frozenset({
    "id",
    "label",
    "manager",
    "cmd",
    "shell",
    "requires_bin",
    "docs_url",
})
VALID_SETUP_AUTH_KEYS = frozenset({
    "label",
    "probe_cmd",
    "probe_rpc",
    "probe_format",
    "ok_json_path",
    "login_cmd",
    "device_login_cmd",
    "logout_cmd",
    "satisfies_secrets",
    "docs_url",
    "help",
})
VALID_SETUP_AUTH_FORMATS = frozenset({"exit_code", "json"})
VALID_SETUP_SECRET_KEYS = frozenset({
    "key",
    "label",
    "required",
    "inject_env",
    "help",
    "console_url",
    "placeholder",
    "shared",
    "validate",
})
VALID_SETUP_VALIDATE_KINDS = frozenset({"http_get", "rpc", "auth_probe"})
SHELL_INTERPRETERS = frozenset({
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
    "pwsh",
    "pwsh.exe",
    "powershell",
    "powershell.exe",
    "cmd",
    "cmd.exe",
})
SHELL_CMD_FLAGS_LOWER = frozenset({
    "-c",
    "/c",
    "-command",
    "-enc",
    "-encodedcommand",
})
POSIX_SHELL_SHORT_C_RE = re.compile(r"^-[A-Za-z]*c[A-Za-z]*$")

# Mirrors core/src/plugin/validate.rs::is_reserved_core_table.
RESERVED_CORE_TABLES = frozenset({
    "nodes",
    "node_tags",
    "node_tag_index",
    "store_meta",
    "op_dedupe",
    "_orm_tables",
    "edges",
    "events",
    "skills",
    "role_skills",
    "agent_skills",
    "windows",
    "panes",
    "models",
    "quota_buckets",
    "quota_samples",
    "blobs",
    "oop_widgets",
    "oop_layouts",
    "plugins",
    "skill_paths",
})

# Mirrors plugins/services/src/contracts/arch_pages.rs ([[ui.pages]] schema).
MAX_PAGE_ID_LEN = 32
MAX_PAGES_PER_PLUGIN = 8
MAX_ALIASES_PER_PAGE = 8
MAX_PARAMS_PER_PAGE = 16
MAX_PAGE_TITLE_CHARS = 48
MAX_PAGE_DESCRIPTION_CHARS = 160
MAX_PAGE_ARIA_LABEL_CHARS = 64
MAX_PAGE_PARAM_DEFAULT_CHARS = 64
MAX_PAGE_SEARCH_PLACEHOLDER_CHARS = 160
MAX_PAGE_NODE_TAG_TIERS = 6
MAX_PAGE_ROW_TABLE_TIERS = 4
MAX_PAGE_OFFLINE_TIER_ITEMS = 8
MAX_PAGE_OFFLINE_TAG_CHARS = 64
MAX_PAGE_NAV_ORDER = 999
SETTINGS_FALLBACK_PRIORITY = 1000
DEFAULT_PAGE_ICON = "file"

PAGE_ID_RE = re.compile(r"[a-z][a-z0-9_-]{0,31}")
PAGE_ICON_RE = re.compile(r"[a-z][a-z0-9-]{0,31}")
PAGE_PARAM_RE = re.compile(r"[a-z][a-z0-9_]{0,31}")
PAGE_PERSIST_KEY_RE = re.compile(r"[a-z][a-z0-9._-]{0,63}")
PAGE_TABLE_IDENT_RE = re.compile(r"[a-z][a-z0-9_]{0,63}")
PAGE_WIDGET_RE = re.compile(r"([a-z][a-z0-9_-]{0,62})\.([a-z][a-z0-9_-]{0,62})")
BLOCK_KIND_RE = re.compile(r"([a-z][a-z0-9_-]{0,31})\.([a-z][a-z0-9_-]{0,47})")
FRAME_PATH_SEG_RE = re.compile(r"[A-Za-z0-9._-]+")
CROSS_PLUGIN_IMPORT_RE = re.compile(
    r"""(?:from|import)\s*\(?\s*['"](?:[^'"]*plugins/|\.\./\.\./)"""
)

PROTO_SEGMENTS = frozenset({
    "__proto__",
    "prototype",
    "constructor",
    "toString",
    "valueOf",
    "hasOwnProperty",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toLocaleString",
    "__defineGetter__",
    "__defineSetter__",
    "__lookupGetter__",
    "__lookupSetter__",
})

SHELL_RESERVED_PAGE_IDS = frozenset({
    "settings",
    "default",
    "omnibox",
    "feedback",
    "back",
    "thread",
    "empty",
})

SHELL_RESERVED_SLASH_TRIGGERS = frozenset({
    "back",
    "settings",
    "feedback",
    "theme",
    "focus",
    "contrast",
    "density",
    "motion",
    "layout",
    "swap",
    "float",
    "refresh",
    "reload",
})

RESERVED_PAGE_PARAM_KEYS = frozenset({"view", "layout", "token"})
LEGACY_UI_KEYS = frozenset(
    {"widgets", "stylesheets", "omnibox_providers", "route"}
)

VALID_PAGE_KEYS = frozenset({
    "id",
    "title",
    "description",
    "icon",
    "aria_label",
    "nav",
    "nav_order",
    "nav_widget",
    "default_priority",
    "mode",
    "layout",
    "widget",
    "detail_widget",
    "frame_entry",
    "detail_frame_entry",
    "detail_title",
    "detail_param",
    "split",
    "params",
    "param_defaults",
    "scope_param",
    "filter_params",
    "keep_inactive_filters",
    "unwind_params",
    "aliases",
    "aux_views",
    "slash",
    "slash_arg_param",
    "omnibox",
    "focus",
    "search",
    "offline",
})
VALID_PAGE_SPLIT_KEYS = frozenset({
    "ratios",
    "min_sizes_px",
    "persist_key",
    "allow_swap_float",
    "drawer_below_px",
    "stack_below_px",
})
VALID_PAGE_ALIAS_KEYS = frozenset({
    "id",
    "params",
    "title",
    "description",
    "icon",
    "slash",
    "slash_arg_param",
    "omnibox",
})
VALID_PAGE_AUX_VIEW_KEYS = frozenset({
    "id",
    "title",
    "description",
    "contexts",
    "paradigm",
    "block",
    "spec_ref",
    "size_slot",
    "max_rows",
})
VALID_PAGE_SEARCH_KEYS = frozenset({
    "enabled",
    "label",
    "placeholder",
    "icon",
    "detail_label",
    "detail_placeholder",
    "detail_action_id",
})
VALID_PAGE_OFFLINE_KEYS = frozenset({
    "node_tag_tiers",
    "row_table_tiers",
    "row_budget_pct",
    "edge_budget_pct",
})
VALID_PAGE_NAVS = frozenset({"primary", "actions", "none"})
VALID_PAGE_LAYOUTS = frozenset({"pane", "split"})
PAGE_MODES = ("module", "frame")

FLAVORS = ("asset", "oop", "inproc")
OOP_LANGS = ("sh", "rust")


class ValidationError(ValueError):
  """Raised on invalid input, validation failure, or unsafe target state."""


@dataclass(frozen=True)
class PluginNames:
  """Canonical identifiers derived from a validated plugin name."""

  name: str
  snake: str
  kebab: str
  pascal: str
  title: str
  crate_name: str
  bin_name: str
  tool_name: str


@dataclass(frozen=True)
class RenderedFile:
  """Single in-memory scaffold file prior to staging and atomic install."""

  rel_path: str
  content: bytes
  executable: bool = False


@dataclass(frozen=True)
class ScaffoldOptions:
  """Validated CLI configuration for a single scaffold invocation."""

  names: PluginNames
  flavor: str
  lang: str | None
  out_dir: Path
  description: str
  with_ui: bool
  with_skill: bool
  dry_run: bool
  force: bool
  imp_bin: str | None
  no_imp_check: bool
  json_out: bool
  contracts: tuple[str, ...] = ()
  requires_bins: tuple[str, ...] = ()
  require_any_binary: bool = False
  secrets: tuple[str, ...] = ()
  with_auth_probe: bool = False
  with_config_schema: bool = False
  with_page: bool = False
  page_mode: str | None = None


def validate_name(raw: str) -> PluginNames:
  """Validates a canonical plugin ID and derives Rust/manifest identifiers."""
  if not raw:
    raise ValidationError("plugin name must not be empty")
  if "\x00" in raw or "/" in raw or "\\" in raw or ".." in raw:
    raise ValidationError(
        f"invalid plugin name {raw!r}: path separators and '..' are forbidden"
    )
  if any(ch.isspace() for ch in raw):
    raise ValidationError(
        f"invalid plugin name {raw!r}: whitespace is forbidden"
    )
  if raw.lower().endswith("plugin") and raw.lower() != "plugin":
    raise ValidationError(
        f"invalid plugin name {raw!r}: use a bare domain noun without a "
        "'*Plugin' / 'plugin' suffix (e.g. 'my-notes' -> `pub struct MyNotes`)"
    )
  if not NAME_RE.fullmatch(raw):
    raise ValidationError(
        f"invalid plugin name {raw!r}: must match ^[a-z][a-z0-9_-]{{0,62}}$"
    )
  if raw[-1] in ("-", "_") or re.search(r"[-_]{2,}", raw):
    raise ValidationError(
        f"invalid plugin name {raw!r}: must not end with or repeat '-' or '_'"
    )

  parts = re.split(r"[-_]", raw)
  snake = "_".join(parts)
  kebab = "-".join(parts)
  pascal = "".join(part[0].upper() + part[1:] for part in parts)
  title = " ".join(part[0].upper() + part[1:] for part in parts)

  if raw in RESERVED_NAMES or snake in RESERVED_NAMES:
    raise ValidationError(f"invalid plugin name {raw!r}: reserved identifier")
  if pascal.endswith("Plugin"):
    raise ValidationError(
        f"invalid plugin name {raw!r}: derived struct {pascal!r} must not end "
        "with 'Plugin'"
    )

  return PluginNames(
      name=raw,
      snake=snake,
      kebab=kebab,
      pascal=pascal,
      title=title,
      crate_name=f"impromptu_{snake}",
      bin_name=f"impromptu-{kebab}",
      tool_name=f"{snake}_ping",
  )


def validate_description(raw: str) -> str:
  """Validates a single-line plugin description safe for TOML/YAML/Markdown."""
  desc = raw.strip()
  if not desc:
    raise ValidationError("description must not be empty")
  if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in desc):
    raise ValidationError(
        "description must be a single line without control characters"
    )
  if len(desc) > MAX_DESCRIPTION_CHARS:
    raise ValidationError(
        f"description exceeds {MAX_DESCRIPTION_CHARS} characters ({len(desc)})"
    )
  return desc


def _escape_basic_string(value: str) -> str:
  """Escapes a single-line string body for TOML and Rust double quotes."""
  return json.dumps(value, ensure_ascii=False)[1:-1]


def _is_confined_rel(rel: str) -> bool:
  if not rel or "\x00" in rel or "\\" in rel:
    return False
  p = PurePosixPath(rel)
  return not p.is_absolute() and ".." not in p.parts and rel != "."


def _check_not_protected_root(out_dir: Path) -> None:
  """Refuses to write inside protected `core/` or `imp/` roots of a repo."""
  resolved = out_dir.resolve(strict=False)
  for ancestor in (resolved, *resolved.parents):
    if (ancestor / "core" / "src" / "lib.rs").is_file() and (
        ancestor / "imp" / "src" / "bin" / "imp.rs"
    ).is_file():
      for protected in ("core", "imp"):
        proot = (ancestor / protected).resolve(strict=False)
        if resolved == proot or proot in resolved.parents:
          raise ValidationError(
              f"refusing to write inside protected root '{protected}/': "
              f"{out_dir}"
          )


def _is_true(value: Any) -> bool:
  return isinstance(value, bool) and value


def _render_template(rel_template: str, values: Mapping[str, str]) -> str:
  """Loads a `.tmpl` file and substitutes all `{{KEY}}` placeholders."""
  path = TEMPLATES_DIR / rel_template
  if not path.is_file():
    raise ValidationError(f"missing template file: {path}")
  raw = path.read_text(encoding="utf-8")

  def replace(match: re.Match[str]) -> str:
    key = match.group(1)
    if key not in values:
      raise ValidationError(
          f"template {rel_template} references unknown placeholder "
          f"{{{{{key}}}}}"
      )
    return values[key]

  rendered = PLACEHOLDER_RE.sub(replace, raw)
  return rendered.rstrip("\n") + "\n"


def _dedup_validated(
    raw_items: Sequence[str],
    pattern: re.Pattern[str],
    flag: str,
    expectation: str,
) -> tuple[str, ...]:
  """Validates repeatable CLI tokens and preserves first-seen order."""
  seen: set[str] = set()
  ordered: list[str] = []
  for raw in raw_items:
    if not pattern.fullmatch(raw) or ".." in raw:
      raise ValidationError(
          f"invalid {flag} value {raw!r}: must match {expectation}"
      )
    if raw not in seen:
      seen.add(raw)
      ordered.append(raw)
  return tuple(ordered)


def _humanize_secret_key(key: str) -> str:
  """Turns `DEMO_API_KEY` into `Demo API Key`."""
  acronyms = {"API", "URL", "URI", "ID", "OAUTH", "JWT", "SSH", "TLS", "HTTP"}
  return " ".join(
      part if part in acronyms else part.capitalize() for part in key.split("_")
  )


def _is_shell_wrapper_cmd(argv: Sequence[str]) -> bool:
  """Returns True when an `argv` invokes a shell interpreter with `-c`."""
  if not argv:
    return False
  idx = 0
  prog = PurePosixPath(argv[0].replace("\\", "/")).name
  if prog == "env":
    idx = 1
    while idx < len(argv) and (
        argv[idx].startswith("-") or "=" in argv[idx]
    ):
      idx += 1
    if idx >= len(argv):
      return False
    prog = PurePosixPath(argv[idx].replace("\\", "/")).name
  if prog.lower() not in SHELL_INTERPRETERS:
    return False
  return any(
      arg.lower() in SHELL_CMD_FLAGS_LOWER
      or bool(POSIX_SHELL_SHORT_C_RE.fullmatch(arg))
      for arg in argv[idx + 1 :]
  )


def _render_contracts_block(contracts: Sequence[str]) -> str:
  if not contracts:
    return ""
  lines = ["", "[contracts]"]
  for cname in contracts:
    lines.append(f"{cname} = {CORE_PLUGIN_RPC_VERSION}")
  return "\n".join(lines) + "\n"


def _render_setup_block(opts: ScaffoldOptions) -> str:
  """Renders declarative `[setup]` stanzas (`specs/plugin-setup.md` §2)."""
  if (
      not opts.requires_bins
      and not opts.secrets
      and not opts.with_auth_probe
  ):
    return ""

  use_config_key = opts.with_config_schema and opts.flavor != "inproc"
  multi_optional = opts.require_any_binary and len(opts.requires_bins) >= 1
  blocks: list[str] = []

  if multi_optional:
    blocks.append("[setup]\nrequire_any_binary = true")

  for idx, binary in enumerate(opts.requires_bins):
    entry = [
        "[[setup.requires_binaries]]",
        f"name = {json.dumps(f'{binary} CLI')}",
        f"binary = {json.dumps(binary)}",
    ]
    if use_config_key and idx == 0 and not multi_optional:
      entry.append('config_key = "binary_path"')
    if multi_optional:
      entry.append("optional = true")
      entry.append(f"any_of = {json.dumps(f'{opts.names.snake}_cli')}")
    entry.append('version_args = ["--version"]')
    entry.append('version_regex = "(\\\\d+\\\\.\\\\d+\\\\.\\\\d+)"')
    blocks.append("\n".join(entry))

  if opts.with_auth_probe:
    auth_lines = [
        "[setup.auth]",
        f"label = {json.dumps(f'{opts.names.title} account')}",
    ]
    if opts.requires_bins and not multi_optional:
      first_bin = opts.requires_bins[0]
      auth_lines.extend([
          f'probe_cmd = [{json.dumps(first_bin)}, "auth", "status"]',
          'probe_format = "exit_code"',
          f'login_cmd = [{json.dumps(first_bin)}, "auth", "login"]',
          f'logout_cmd = [{json.dumps(first_bin)}, "auth", "logout"]',
      ])
    else:
      rpc_prefix = (
          opts.contracts[0] if opts.contracts else opts.names.snake
      )
      auth_lines.extend([
          f'probe_rpc = {json.dumps(f"{rpc_prefix}/auth_status")}',
          'probe_format = "json"',
          'ok_json_path = "authenticated"',
      ])
    if opts.secrets:
      auth_lines.append(
          f"satisfies_secrets = {json.dumps(list(opts.secrets))}"
      )
      joined = ", ".join(opts.secrets)
      help_msg = (
          f"Sign in with {opts.names.title}, or store {joined} via "
          "`imp secret set`."
      )
    else:
      help_msg = (
          f"Authenticate {opts.names.title} via"
          f" `imp plugin setup {opts.names.name}`."
      )
    auth_lines.append(f"help = {json.dumps(help_msg)}")
    blocks.append("\n".join(auth_lines))

  for key in opts.secrets:
    req_toml = '"unless_auth"' if opts.with_auth_probe else "true"
    help_msg = (
        f"Stored in OS keychain or 0600 AEAD vault (`imp secret set {key}`); "
        "never placed in config.toml or CLI argv."
    )
    sec_lines = [
        "[[setup.secrets]]",
        f"key = {json.dumps(key)}",
        f"label = {json.dumps(_humanize_secret_key(key))}",
        f"required = {req_toml}",
        "shared = true",
        f"help = {json.dumps(help_msg)}",
    ]
    blocks.append("\n".join(sec_lines))

  return "\n" + "\n\n".join(blocks) + "\n"


def _render_setup_readme_section(opts: ScaffoldOptions) -> str:
  """Renders the optional README setup and secret-onboarding instructions."""
  if (
      not opts.requires_bins
      and not opts.secrets
      and not opts.with_auth_probe
  ):
    return ""
  lines = ["", "", "## Setup & Secrets", ""]
  if opts.requires_bins:
    bins = ", ".join(f"`{b}`" for b in opts.requires_bins)
    qualifier = (
        " (at least one required via `require_any_binary = true`)"
        if opts.require_any_binary
        else ""
    )
    lines.append(
        f"-   **Required CLI binaries**: {bins}{qualifier}. Pair any"
        " `install.<os>` recipe with a matching `uninstall.<os>` recipe"
        " (`DoorClass::OneWay`; never auto-run on `plugin enable`)."
    )
  if opts.with_auth_probe:
    lines.append(
        "-   **Authentication**: declared in `[setup.auth]` (non-interactive"
        ' probe; satisfies `required = "unless_auth"` secrets when signed'
        " in)."
    )
  if opts.secrets:
    keys = ", ".join(f"`{k}`" for k in opts.secrets)
    lines.append(
        f"-   **Secrets**: {keys} — stored in OS keychain or the `0600` AEAD"
        " vault and injected only into this plugin's scrubbed child environment"
        " (never persisted in `config.toml`, `Store`, logs, or `--value` argv)."
    )
  lines.extend(["", "```bash"])
  for key in opts.secrets:
    lines.append(
        f"imp secret set {key}            # silent TTY prompt (or --stdin)"
    )
  lines.extend([
      f"imp plugin setup {opts.names.name}",
      f"imp plugin status {opts.names.name}",
      "```",
  ])
  return "\n".join(lines)


def _tool_schema(names: PluginNames, tool_desc: str) -> list[dict[str, Any]]:
  return [{
      "name": names.tool_name,
      "description": tool_desc,
      "door": "read",
      "parameters": {
          "type": "object",
          "additionalProperties": False,
          "properties": {
              "name": {
                  "type": "string",
                  "description": "Name to greet.",
              }
          },
      },
  }]


def _event_schema() -> list[dict[str, str]]:
  return [{"pattern": "app.start", "mode": "observe", "state": "none"}]


def render_scaffold(opts: ScaffoldOptions) -> list[RenderedFile]:
  """Renders all files for the requested plugin flavor in memory."""
  n = opts.names
  caps: list[str] = []
  if opts.flavor == "oop":
    caps.extend(["tools", "events.observe"])
  elif opts.flavor == "inproc":
    caps.append("events.observe")
  if opts.with_skill:
    caps.append("skills")
  if opts.with_ui or opts.with_page:
    caps.append("widgets")

  tool_desc = f"Return a greeting from the {n.name} plugin."
  tools_json = json.dumps(
      _tool_schema(n, tool_desc), separators=(",", ":"), ensure_ascii=True
  )
  events_json = json.dumps(
      _event_schema(), separators=(",", ":"), ensure_ascii=True
  )
  if "'" in tools_json or "'" in events_json:
    raise ValidationError("internal error: unexpected single quote in RPC JSON")

  optional_bullets: list[str] = []
  if opts.with_skill:
    optional_bullets.append(
        f"-   `skills/{n.name}/SKILL.md` — bundled skill loaded with the"
        " plugin.\n"
    )
  if opts.with_ui:
    optional_bullets.append(
        "-   `ui/widget.ts` & `ui/tsconfig.json` — strict TypeScript module"
        " widget stub styled with `--imp-*` tokens (compiles to"
        " `ui/dist/widget.js`).\n"
    )
  if opts.with_page:
    if opts.page_mode == "module":
      optional_bullets.append(
          f"-   `ui/index.ts`, `ui/{n.name}.css` & `ui/tsconfig.json` —"
          f" declarative `[[ui.pages]]` (`mode = \"module\"`, `{n.snake}.page`)"
          " Workbench page stub (compiles to `ui/dist/index.js`; requires"
          " first-party Ring 1 trust).\n"
      )
    elif opts.page_mode == "frame":
      optional_bullets.append(
          "-   `ui/page.ts` & `ui/tsconfig.json` — sandboxed `[[ui.pages]]`"
          f" (`mode = \"frame\"`, `{n.snake}.page`) `<imp-frame>` guest page"
          " stub using `window.impFrame` (compiles to `ui/dist/page.js`).\n"
      )
    else:
      raise ValidationError(f"unsupported page mode: {opts.page_mode!r}")

  skills_line = (
      f'skills = ["skills/{n.name}/SKILL.md"]\n' if opts.with_skill else ""
  )
  skill_desc = f"Use the {n.name} plugin: {opts.description}"
  if (
      len(json.dumps(skill_desc, ensure_ascii=False).encode("utf-8"))
      > SKILL_DESC_MAX_BYTES
  ):
    skill_desc = f"Guidance for working with the {n.name} plugin."

  if opts.flavor == "oop":
    skill_usage = (
        f"Call `{n.tool_name}` (read-only) to verify the plugin responds "
        "before adding domain-specific tools."
    )
  elif opts.flavor == "inproc":
    skill_usage = (
        f"Configure `{n.pascal}` under `[plugins.{n.name}]` and keep its "
        "events and config schema aligned with `plugin.toml`."
    )
  else:
    skill_usage = (
        "Add domain procedures and references here; keep this file concise "
        "and free of secrets or machine-specific paths."
    )

  cmd_toml = ""
  oop_bullets = ""
  if opts.flavor == "oop":
    if opts.lang == "sh":
      cmd_toml = '["sh", "run.sh"]'
      oop_bullets = (
          "-   `run.sh` — executable POSIX shell `core::rpc` v1 stdio server.\n"
          f"-   `tests/{n.snake}_test.sh` — live stdio handshake, tool-call,"
          " and error-contract tests.\n"
      )
    elif opts.lang == "rust":
      cmd_toml = f'["./target/debug/{n.bin_name}"]'
      oop_bullets = (
          f"-   `Cargo.toml` & `src/main.rs` — standalone Rust `{n.bin_name}`"
          " `core::rpc` v1 stdio server (switch `cmd` to"
          f" `./target/release/{n.bin_name}` or a `PATH` binary for release"
          " builds).\n"
          f"-   `tests/{n.snake}_test.rs` — integration tests exercising the"
          " compiled binary over `core::rpc` v1 stdio.\n"
      )
    else:
      raise ValidationError(f"unsupported OOP language: {opts.lang!r}")

  base_values = {
      "NAME": n.name,
      "SNAKE": n.snake,
      "KEBAB": n.kebab,
      "PASCAL": n.pascal,
      "TITLE": n.title,
      "CRATE_NAME": n.crate_name,
      "BIN_NAME": n.bin_name,
      "TOOL_NAME": n.tool_name,
      "DESCRIPTION": opts.description,
      "DESCRIPTION_TOML": _escape_basic_string(opts.description),
      "TOOL_DESCRIPTION_TOML": _escape_basic_string(tool_desc),
      "CAPABILITIES_TOML": json.dumps(caps),
      "SKILLS_LINE": skills_line,
      "CMD_TOML": cmd_toml,
      "TOOLS_JSON": tools_json,
      "EVENTS_JSON": events_json,
      "OOP_LAYOUT_BULLETS": oop_bullets,
      "OPTIONAL_LAYOUT_BULLETS": "".join(optional_bullets),
      "SKILL_DESCRIPTION_YAML": json.dumps(skill_desc, ensure_ascii=False),
      "SKILL_USAGE_NOTE": skill_usage,
      "CONTRACTS_BLOCK": _render_contracts_block(opts.contracts),
      "SETUP_BLOCK": _render_setup_block(opts),
      "CONFIG_SCHEMA_BLOCK": "",
      "CONFIG_SCHEMA_EXTRA_PROPS": "",
      "SETUP_SECTION": _render_setup_readme_section(opts),
      "WIDGET_BLOCK": "",
      "PAGE_BLOCK": "",
      "PAGE_ID": n.name,
      "PAGE_SLASH_LINES": (
          'slash = ""'
          if n.name in SHELL_RESERVED_SLASH_TRIGGERS
          else f'slash = "{n.name}"\nslash_arg_param = "q"'
      ),
  }
  if opts.with_config_schema and opts.flavor != "inproc":
    if opts.requires_bins and not opts.require_any_binary:
      first_bin = opts.requires_bins[0]
      base_values["CONFIG_SCHEMA_EXTRA_PROPS"] = (
          "\n\n[config_schema.properties.binary_path]\n"
          'type = ["string", "null"]\n'
          f'title = {json.dumps(f"{first_bin} binary override")}\n'
          "description ="
          f' {json.dumps(f"Optional path override for the {first_bin} executable.")}\n'
          '"x-reload" = "hot"\n'
      )
    base_values["CONFIG_SCHEMA_BLOCK"] = (
        "\n"
        + _render_template(
            "shared/config_schema.toml.tmpl", base_values
        ).rstrip("\n")
        + "\n"
    )
  if opts.with_ui:
    base_values["WIDGET_BLOCK"] = _render_template(
        "shared/widget.toml.tmpl", base_values
    ).rstrip("\n")
  if opts.with_page:
    page_tmpl = (
        "shared/page_module.toml.tmpl"
        if opts.page_mode == "module"
        else "shared/page_frame.toml.tmpl"
    )
    rendered_page = _render_template(page_tmpl, base_values).rstrip("\n")
    if opts.with_ui:
      rendered_page = "\n" + rendered_page
    base_values["PAGE_BLOCK"] = rendered_page

  specs: list[tuple[str, str, bool]] = []
  if opts.flavor == "asset":
    specs.extend([
        ("plugin.toml", "asset/plugin.toml.tmpl", False),
        (f"tests/{n.snake}_test.sh", "asset/test.sh.tmpl", True),
        ("verifiers/verify.sh", "asset/verify.sh.tmpl", True),
        ("README.md", "asset/README.md.tmpl", False),
    ])
  elif opts.flavor == "oop":
    specs.extend([
        ("plugin.toml", "oop/plugin.toml.tmpl", False),
        ("README.md", "oop/README.md.tmpl", False),
    ])
    if opts.lang == "sh":
      specs.extend([
          ("run.sh", "oop/run.sh.tmpl", True),
          (f"tests/{n.snake}_test.sh", "oop/test.sh.tmpl", True),
          ("verifiers/verify.sh", "oop/verify_sh.sh.tmpl", True),
      ])
    else:
      specs.extend([
          ("Cargo.toml", "oop/Cargo.toml.tmpl", False),
          ("src/main.rs", "oop/main.rs.tmpl", False),
          (
              f"tests/{n.snake}_test.rs",
              "oop/integration_test.rs.tmpl",
              False,
          ),
          ("verifiers/verify.sh", "oop/verify_rust.sh.tmpl", True),
      ])
  elif opts.flavor == "inproc":
    specs.extend([
        ("plugin.toml", "inproc/plugin.toml.tmpl", False),
        ("Cargo.toml", "inproc/Cargo.toml.tmpl", False),
        ("src/lib.rs", "inproc/lib.rs.tmpl", False),
        (
            f"tests/{n.snake}_test.rs",
            "inproc/integration_test.rs.tmpl",
            False,
        ),
        ("verifiers/verify.sh", "inproc/verify.sh.tmpl", True),
        ("README.md", "inproc/README.md.tmpl", False),
    ])
  else:
    raise ValidationError(f"unsupported flavor: {opts.flavor!r}")

  if opts.with_skill:
    specs.append((f"skills/{n.name}/SKILL.md", "shared/SKILL.md.tmpl", False))
  if opts.with_ui:
    specs.append(("ui/widget.ts", "shared/widget.ts.tmpl", False))
  if opts.with_page:
    if opts.page_mode == "module":
      specs.extend([
          ("ui/index.ts", "shared/page_module.ts.tmpl", False),
          (f"ui/{n.name}.css", "shared/page_module.css.tmpl", False),
      ])
    else:
      specs.append(("ui/page.ts", "shared/page_frame.ts.tmpl", False))
  if opts.with_ui or opts.with_page:
    specs.append(("ui/tsconfig.json", "shared/tsconfig.json.tmpl", False))

  rendered: list[RenderedFile] = []
  for rel_path, tmpl, executable in sorted(specs, key=lambda item: item[0]):
    text = _render_template(tmpl, base_values)
    # Reject accidental leftover template tokens outside user description text.
    scrubbed = text.replace(base_values["DESCRIPTION_TOML"], "").replace(
        opts.description, ""
    )
    if PLACEHOLDER_RE.search(scrubbed):
      raise ValidationError(f"unreplaced placeholder in rendered {rel_path}")
    rendered.append(
        RenderedFile(
            rel_path=rel_path,
            content=text.encode("utf-8"),
            executable=executable,
        )
    )
  return rendered


def _parse_toml_key(raw: str) -> str:
  raw = raw.strip()
  if raw.startswith('"') and raw.endswith('"'):
    return str(json.loads(raw))
  if not re.fullmatch(r"[A-Za-z0-9_-]+", raw):
    raise ValidationError(f"invalid TOML key: {raw!r}")
  return raw


def _split_toml_path(header: str) -> list[str]:
  """Splits a dotted TOML key or table header while respecting quotes."""
  parts: list[str] = []
  buf: list[str] = []
  in_quote = False
  escaped = False
  for ch in header:
    if escaped:
      buf.append(ch)
      escaped = False
    elif ch == "\\" and in_quote:
      buf.append(ch)
      escaped = True
    elif ch == '"':
      buf.append(ch)
      in_quote = not in_quote
    elif ch == "." and not in_quote:
      parts.append(_parse_toml_key("".join(buf)))
      buf.clear()
    else:
      buf.append(ch)
  if in_quote:
    raise ValidationError(f"unterminated quote in TOML header: {header!r}")
  parts.append(_parse_toml_key("".join(buf)))
  return parts


def _parse_toml_subset(text: str) -> dict[str, Any]:
  """Minimal TOML parser for Python < 3.11 covering scaffolded manifests."""
  root: dict[str, Any] = {}
  cur: dict[str, Any] = root
  for lineno, raw_line in enumerate(text.splitlines(), 1):
    line = raw_line.strip()
    if not line or line.startswith("#"):
      continue
    if line.startswith("[[") and line.endswith("]]"):
      keys = _split_toml_path(line[2:-2])
      node = root
      for key in keys[:-1]:
        nxt = node.setdefault(key, {})
        node = nxt[-1] if isinstance(nxt, list) else nxt
      arr = node.setdefault(keys[-1], [])
      if not isinstance(arr, list):
        raise ValidationError(f"line {lineno}: expected array of tables")
      cur = {}
      arr.append(cur)
      continue
    if line.startswith("[") and line.endswith("]"):
      keys = _split_toml_path(line[1:-1])
      node = root
      for key in keys:
        nxt = node.setdefault(key, {})
        node = nxt[-1] if isinstance(nxt, list) else nxt
        if not isinstance(node, dict):
          raise ValidationError(f"line {lineno}: expected table at {key!r}")
      cur = node
      continue
    if "=" not in line:
      raise ValidationError(f"line {lineno}: expected key = value")
    lhs, rhs = line.split("=", 1)
    keys = _split_toml_path(lhs)
    node = cur
    for key in keys[:-1]:
      node = node.setdefault(key, {})
    try:
      node[keys[-1]] = json.loads(rhs.strip())
    except json.JSONDecodeError as exc:
      raise ValidationError(
          f"line {lineno}: invalid TOML value: {exc}"
      ) from exc
  return root


def parse_toml(text: str, label: str) -> dict[str, Any]:
  """Parses TOML using stdlib `tomllib` (3.11+) or the subset fallback."""
  if tomllib is not None:
    try:
      data = tomllib.loads(text)
    except Exception as exc:  # pylint: disable=broad-exception-caught
      raise ValidationError(f"invalid TOML in {label}: {exc}") from exc
  else:
    data = _parse_toml_subset(text)
  if not isinstance(data, dict):
    raise ValidationError(f"{label} must parse to a TOML table")
  return data


def _validate_skill_doc(rel_path: str, raw: bytes) -> None:
  """Checks bundled `SKILL.md` YAML frontmatter and line/byte budgets."""
  if len(raw) > SKILL_MAX_BYTES:
    raise ValidationError(
        f"{rel_path}: exceeds {SKILL_MAX_BYTES} bytes ({len(raw)})"
    )
  text = raw.decode("utf-8")
  lines = text.splitlines()
  if len(lines) > SKILL_MAX_LINES:
    raise ValidationError(
        f"{rel_path}: exceeds {SKILL_MAX_LINES} lines ({len(lines)})"
    )
  if not lines or lines[0] != "---":
    raise ValidationError(f"{rel_path}: missing opening '---' YAML frontmatter")
  try:
    end = lines.index("---", 1)
  except ValueError as exc:
    raise ValidationError(
        f"{rel_path}: missing closing '---' YAML frontmatter"
    ) from exc
  fm = lines[1:end]
  has_name = any(re.match(r"^name:\s*\S+", line) for line in fm)
  desc_line = next(
      (line for line in fm if line.startswith("description:")), None
  )
  if not has_name or desc_line is None:
    raise ValidationError(
        f"{rel_path}: frontmatter must define 'name' and 'description'"
    )
  desc_val = desc_line.split(":", 1)[1].strip()
  if not desc_val:
    raise ValidationError(f"{rel_path}: frontmatter description is empty")
  if len(desc_val.encode("utf-8")) > SKILL_DESC_MAX_BYTES:
    raise ValidationError(
        f"{rel_path}: frontmatter description exceeds "
        f"{SKILL_DESC_MAX_BYTES} bytes"
    )


def _widget_ts_source_for_entry(entry: str) -> str | None:
  """Maps a compiled `<dir>/dist/<name>.{js,mjs}` entry to its TS source."""
  if not _is_confined_rel(entry):
    return None
  entry_path = PurePosixPath(entry)
  src_ext = COMPILED_WIDGET_EXT_TO_SRC.get(entry_path.suffix)
  if src_ext is None or entry_path.parent.name != "dist" or not entry_path.stem:
    return None
  return (entry_path.parent.parent / f"{entry_path.stem}{src_ext}").as_posix()


def _validate_widget_ts(rel_path: str, text: str) -> None:
  """Checks strict TypeScript widget stub token, lifecycle, and hygiene."""
  if "--imp-" not in text:
    raise ValidationError(
        f"{rel_path}: widget must use `--imp-*` design tokens"
    )
  if "export function mount" not in text:
    raise ValidationError(f"{rel_path}: widget must export `mount(root, env)`")
  if not re.search(r"\bdestroy\s*\(", text):
    raise ValidationError(
        f"{rel_path}: widget handle must define `destroy()` (WidgetMountHandle)"
    )
  for lineno, line in enumerate(text.splitlines(), 1):
    code = line.split("//", 1)[0]
    if ANY_ESCAPE_RE.search(code):
      raise ValidationError(f"{rel_path}:{lineno}: forbidden `any` escape")
    if LEGACY_WINDOW_RE.search(code):
      raise ValidationError(
          f"{rel_path}:{lineno}: forbidden legacy window global"
      )
    if TABLIST_RE.search(code):
      raise ValidationError(f'{rel_path}:{lineno}: forbidden role="tablist"')
    if "!important" in code:
      raise ValidationError(f"{rel_path}:{lineno}: forbidden `!important`")
    if HEX_COLOR_RE.search(code):
      raise ValidationError(f"{rel_path}:{lineno}: forbidden raw `#hex` color")


def _validate_https_url(url: Any, field: str) -> None:
  """Requires a non-empty `https://` URL string."""
  if (
      not isinstance(url, str)
      or not url.startswith("https://")
      or len(url) <= 8
  ):
    raise ValidationError(f"{field} must be a non-empty https:// URL: {url!r}")


def _validate_direct_argv(
    argv: Any, field: str, *, forbid_shell_hint: str
) -> list[str]:
  """Validates a direct argv array and rejects shell-wrapper invocations."""
  if (
      not isinstance(argv, list)
      or not argv
      or not all(isinstance(part, str) and part.strip() for part in argv)
  ):
    raise ValidationError(f"{field} must be a non-empty string list")
  if _is_shell_wrapper_cmd(argv):
    raise ValidationError(
        f"{field} invokes a shell interpreter with -c; {forbid_shell_hint}"
    )
  return list(argv)


def _contains_secret_interpolation(text: str, keys: set[str]) -> str | None:
  for key in sorted(keys):
    if f"${key}" in text or f"${{{key}}}" in text or f"{{{{{key}}}}}" in text:
      return key
  return None


def _validate_setup_and_schema(
    data: Mapping[str, Any], plugin_name: str, flavor: str
) -> None:
  """Validates `[contracts]`, `[setup]`, and `[config_schema]` fail-closed."""
  contracts = data.get("contracts")
  if contracts is not None:
    if flavor == "asset":
      raise ValidationError("asset plugin.toml must not declare `[contracts]`")
    if not isinstance(contracts, dict) or not contracts:
      raise ValidationError("`[contracts]` must be a non-empty table")
    for cname, cver in contracts.items():
      if not isinstance(cname, str) or not CONTRACT_NAME_RE.fullmatch(cname):
        raise ValidationError(f"invalid [contracts] name: {cname!r}")
      if isinstance(cver, bool) or cver != CORE_PLUGIN_RPC_VERSION:
        raise ValidationError(
            f"[contracts].{cname} must equal {CORE_PLUGIN_RPC_VERSION}"
            f" (got {cver!r})"
        )

  secret_keys: set[str] = set()
  inject_envs: set[str] = set()
  shell_strings_to_scan: list[tuple[str, str]] = []

  setup = data.get("setup")
  if setup is not None:
    if not isinstance(setup, dict):
      raise ValidationError("`[setup]` must be a table")
    unknown_setup = set(setup) - VALID_SETUP_KEYS
    if unknown_setup:
      raise ValidationError(
          f"unknown [setup] keys: {sorted(unknown_setup)}"
      )
    req_any = setup.get("require_any_binary", False)
    if not isinstance(req_any, bool):
      raise ValidationError("[setup].require_any_binary must be a boolean")
    if "docs_url" in setup:
      _validate_https_url(setup["docs_url"], "[setup].docs_url")

    raw_secrets = setup.get("secrets", [])
    if not isinstance(raw_secrets, list):
      raise ValidationError("`[[setup.secrets]]` must be an array of tables")
    unless_auth_keys: list[str] = []
    for sec in raw_secrets:
      if not isinstance(sec, dict):
        raise ValidationError("each [[setup.secrets]] entry must be a table")
      unknown_sec = set(sec) - VALID_SETUP_SECRET_KEYS
      if unknown_sec:
        raise ValidationError(
            f"unknown [[setup.secrets]] keys: {sorted(unknown_sec)}"
        )
      key = sec.get("key")
      if not isinstance(key, str) or not SETUP_SECRET_KEY_RE.fullmatch(key):
        raise ValidationError(
            f"invalid [[setup.secrets]].key {key!r}: must match"
            " ^[A-Z][A-Z0-9_]{1,63}$"
        )
      if key in secret_keys:
        raise ValidationError(f"duplicate [[setup.secrets]].key: {key!r}")
      secret_keys.add(key)
      inject = sec.get("inject_env", key)
      if not isinstance(inject, str) or not SETUP_SECRET_KEY_RE.fullmatch(
          inject
      ):
        raise ValidationError(
            f"invalid [[setup.secrets]].inject_env {inject!r}"
        )
      if inject in inject_envs:
        raise ValidationError(
            f"duplicate [[setup.secrets]].inject_env: {inject!r}"
        )
      inject_envs.add(inject)
      if not isinstance(sec.get("label"), str) or not sec["label"].strip():
        raise ValidationError(
            f"[[setup.secrets]] {key} requires non-empty label"
        )
      req = sec.get("required", True)
      if req == "unless_auth":
        unless_auth_keys.append(key)
      elif not isinstance(req, bool):
        raise ValidationError(
            f'[[setup.secrets]] {key} required must be bool or "unless_auth"'
        )
      if "console_url" in sec:
        _validate_https_url(
            sec["console_url"], f"[[setup.secrets]] ({key}).console_url"
        )
      if "shared" in sec and not isinstance(sec["shared"], bool):
        raise ValidationError(f"[[setup.secrets]] {key} shared must be boolean")
      val = sec.get("validate")
      if val is not None:
        if (
            not isinstance(val, dict)
            or val.get("kind") not in VALID_SETUP_VALIDATE_KINDS
        ):
          raise ValidationError(
              f"[[setup.secrets]] {key} validate.kind must be in"
              f" {sorted(VALID_SETUP_VALIDATE_KINDS)}"
          )
        if "url" in val:
          _validate_https_url(
              val["url"], f"[[setup.secrets]] ({key}).validate.url"
          )
          shell_strings_to_scan.append(
              (f"[[setup.secrets]] ({key}).validate.url", val["url"])
          )

    auth = setup.get("auth")
    satisfies: set[str] = set()
    if auth is not None:
      if not isinstance(auth, dict):
        raise ValidationError("`[setup.auth]` must be a table")
      unknown_auth = set(auth) - VALID_SETUP_AUTH_KEYS
      if unknown_auth:
        raise ValidationError(
            f"unknown [setup.auth] keys: {sorted(unknown_auth)}"
        )
      if not isinstance(auth.get("label"), str) or not auth["label"].strip():
        raise ValidationError("[setup.auth] requires non-empty label")
      has_cmd = "probe_cmd" in auth
      has_rpc = "probe_rpc" in auth
      if has_cmd == has_rpc:
        raise ValidationError(
            "[setup.auth] must declare exactly one of `probe_cmd` or"
            " `probe_rpc`"
        )
      if has_rpc:
        if flavor == "asset":
          raise ValidationError(
              "asset [setup.auth] cannot use `probe_rpc` without a runtime"
          )
        if (
            not isinstance(auth["probe_rpc"], str)
            or not auth["probe_rpc"].strip()
        ):
          raise ValidationError("[setup.auth].probe_rpc must be non-empty")
      for cmd_field in (
          "probe_cmd",
          "login_cmd",
          "device_login_cmd",
          "logout_cmd",
      ):
        if cmd_field in auth:
          argv = _validate_direct_argv(
              auth[cmd_field],
              f"[setup.auth].{cmd_field}",
              forbid_shell_hint="auth commands must be direct argv",
          )
          for part in argv:
            shell_strings_to_scan.append((f"[setup.auth].{cmd_field}", part))
      pfmt = auth.get("probe_format", "exit_code")
      if pfmt not in VALID_SETUP_AUTH_FORMATS:
        raise ValidationError(f"invalid [setup.auth].probe_format: {pfmt!r}")
      if "docs_url" in auth:
        _validate_https_url(auth["docs_url"], "[setup.auth].docs_url")
      raw_sat = auth.get("satisfies_secrets", [])
      if not isinstance(raw_sat, list) or not all(
          isinstance(item, str) for item in raw_sat
      ):
        raise ValidationError(
            "[setup.auth].satisfies_secrets must be a string list"
        )
      unknown_sat = sorted(set(raw_sat) - secret_keys)
      if unknown_sat:
        raise ValidationError(
            "[setup.auth].satisfies_secrets references undeclared secret(s):"
            f" {unknown_sat}"
        )
      satisfies = set(raw_sat)

    for key in unless_auth_keys:
      if key not in satisfies:
        raise ValidationError(
            f'[[setup.secrets]] {key} uses required = "unless_auth" but is not'
            " listed in [setup.auth].satisfies_secrets"
        )

    raw_bins = setup.get("requires_binaries", [])
    if not isinstance(raw_bins, list):
      raise ValidationError(
          "`[[setup.requires_binaries]]` must be an array of tables"
      )
    if req_any and not raw_bins:
      raise ValidationError(
          "[setup].require_any_binary = true requires at least one"
          " [[setup.requires_binaries]] entry"
      )
    for entry in raw_bins:
      if not isinstance(entry, dict):
        raise ValidationError(
            "each [[setup.requires_binaries]] entry must be a table"
        )
      unknown_bin = set(entry) - VALID_SETUP_BINARY_KEYS
      if unknown_bin:
        raise ValidationError(
            f"unknown [[setup.requires_binaries]] keys: {sorted(unknown_bin)}"
        )
      bname = entry.get("binary")
      if not isinstance(bname, str) or not SETUP_BINARY_RE.fullmatch(bname):
        raise ValidationError(
            f"invalid [[setup.requires_binaries]].binary: {bname!r}"
        )
      if not isinstance(entry.get("name"), str) or not entry["name"].strip():
        raise ValidationError(
            f"[[setup.requires_binaries]] ({bname}) requires non-empty name"
        )
      if "version_args" in entry:
        _validate_direct_argv(
            entry["version_args"],
            f"[[setup.requires_binaries]] ({bname}).version_args",
            forbid_shell_hint="version probes must be direct argv",
        )
      if "optional" in entry and not isinstance(entry["optional"], bool):
        raise ValidationError(
            f"[[setup.requires_binaries]] ({bname}).optional must be boolean"
        )
      if "any_of" in entry and (
          not isinstance(entry["any_of"], str) or not entry["any_of"].strip()
      ):
        raise ValidationError(
            f"[[setup.requires_binaries]] ({bname}).any_of must be non-empty"
        )
      if "docs_url" in entry:
        _validate_https_url(
            entry["docs_url"],
            f"[[setup.requires_binaries]] ({bname}).docs_url",
        )
      has_manual_uninstall = (
          isinstance(entry.get("manual_uninstall_instructions"), str)
          and bool(entry["manual_uninstall_instructions"].strip())
      )
      install_ids_by_os: dict[str, set[str]] = {}
      uninstall_ids_by_os: dict[str, set[str]] = {}
      for kind, target_map in (
          ("install", install_ids_by_os),
          ("uninstall", uninstall_ids_by_os),
      ):
        os_map = entry.get(kind)
        if os_map is None:
          continue
        if not isinstance(os_map, dict):
          raise ValidationError(
              f"[[setup.requires_binaries]] ({bname}).{kind} must be a table"
          )
        bad_os = set(os_map) - VALID_SETUP_OS_KEYS
        if bad_os:
          raise ValidationError(
              f"unknown OS keys in ({bname}).{kind}: {sorted(bad_os)}"
          )
        for os_key, recipes in os_map.items():
          if not isinstance(recipes, list) or not recipes:
            raise ValidationError(
                f"({bname}).{kind}.{os_key} must be a non-empty recipe list"
            )
          seen_ids: set[str] = set()
          for rec in recipes:
            if not isinstance(rec, dict):
              raise ValidationError(
                  f"each ({bname}).{kind}.{os_key} entry must be a table"
              )
            bad_rk = set(rec) - VALID_SETUP_RECIPE_KEYS
            if bad_rk:
              raise ValidationError(
                  f"unknown recipe keys in ({bname}).{kind}.{os_key}:"
                  f" {sorted(bad_rk)}"
              )
            rid = rec.get("id")
            if not isinstance(rid, str) or not SETUP_RECIPE_ID_RE.fullmatch(
                rid
            ):
              raise ValidationError(
                  f"invalid recipe id in ({bname}).{kind}.{os_key}: {rid!r}"
              )
            if rid in seen_ids:
              raise ValidationError(
                  f"duplicate recipe id {rid!r} in ({bname}).{kind}.{os_key}"
              )
            seen_ids.add(rid)
            if kind == "install" and (
                not isinstance(rec.get("label"), str)
                or not rec["label"].strip()
            ):
              raise ValidationError(
                  f"install recipe {rid!r} in ({bname}).install.{os_key}"
                  " requires non-empty label"
              )
            has_rcmd = "cmd" in rec
            has_rshell = "shell" in rec
            if has_rcmd == has_rshell:
              raise ValidationError(
                  f"recipe {rid!r} in ({bname}).{kind}.{os_key} must set"
                  " exactly one of `cmd` or `shell`"
              )
            if has_rcmd:
              rargv = _validate_direct_argv(
                  rec["cmd"],
                  f"({bname}).{kind}.{os_key}[{rid}].cmd",
                  forbid_shell_hint=(
                      "declare `shell = ...` explicitly so DoorClass::OneWay"
                      " shell warnings are never bypassed"
                  ),
              )
              for part in rargv:
                shell_strings_to_scan.append(
                    (f"({bname}).{kind}.{os_key}[{rid}].cmd", part)
                )
            else:
              if not isinstance(rec["shell"], str) or not rec["shell"].strip():
                raise ValidationError(
                    f"({bname}).{kind}.{os_key}[{rid}].shell must be non-empty"
                )
              shell_strings_to_scan.append(
                  (f"({bname}).{kind}.{os_key}[{rid}].shell", rec["shell"])
              )
            if "docs_url" in rec:
              _validate_https_url(
                  rec["docs_url"],
                  f"({bname}).{kind}.{os_key}[{rid}].docs_url",
              )
          target_map[os_key] = seen_ids
      if not has_manual_uninstall:
        for os_key, inst_ids in install_ids_by_os.items():
          missing_uninst = sorted(
              inst_ids - uninstall_ids_by_os.get(os_key, set())
          )
          if missing_uninst:
            raise ValidationError(
                f"({bname}).install.{os_key} recipe(s) {missing_uninst} lack"
                f" matching uninstall.{os_key} entries (or"
                " manual_uninstall_instructions)"
            )
    if (
        raw_bins
        and not req_any
        and all(
            bool(entry.get("optional")) and "any_of" not in entry
            for entry in raw_bins
        )
    ):
      raise ValidationError(
          "all [[setup.requires_binaries]] entries are optional without"
          " `any_of`; set `[setup] require_any_binary = true` so missing CLIs"
          " surface NeedsBinary"
      )

  for top_field in ("cmd", "args"):
    top_val = data.get(top_field)
    if isinstance(top_val, list):
      for part in top_val:
        if isinstance(part, str):
          shell_strings_to_scan.append((top_field, part))
  all_secret_names = secret_keys | inject_envs
  if all_secret_names:
    for where, text in shell_strings_to_scan:
      leaked_key = _contains_secret_interpolation(text, all_secret_names)
      if leaked_key is not None:
        raise ValidationError(
            f"{where} interpolates secret {leaked_key!r}; inject via scoped"
            " child environment only"
        )

  secret_prop_re = re.compile(
      r"(?:^|_)(?:api_key|secret|password|passwd|credential|private_key)s?$"
      r"|(?:^|_)(?:access|auth|bearer|oauth|refresh|session)_token$"
      r"|^token$",
      re.I,
  )
  cfg_schema = data.get("config_schema")
  if cfg_schema is not None:
    if not isinstance(cfg_schema, dict) or cfg_schema.get("type") != "object":
      raise ValidationError("`[config_schema]` must be a JSON Schema object")
    add_props = cfg_schema.get("additionalProperties")
    if not isinstance(add_props, bool) or add_props:
      raise ValidationError(
          "`[config_schema]` must set `additionalProperties = false`"
      )
    expected_section = f"plugins.{plugin_name}"
    if cfg_schema.get("x-section") != expected_section:
      raise ValidationError(
          f'[config_schema]."x-section" must be {expected_section!r}'
      )
    props = cfg_schema.get("properties", {})
    if not isinstance(props, dict):
      raise ValidationError("[config_schema].properties must be a table")
    leaked_props = sorted(
        k
        for k in props
        if str(k).upper() in all_secret_names or secret_prop_re.search(str(k))
    )
    if leaked_props:
      raise ValidationError(
          f"secret field(s) must not appear in [config_schema]:"
          f" {leaked_props}"
      )

  for grp in data.get("groups", []):
    if isinstance(grp, dict) and isinstance(grp.get("config_schema"), dict):
      gprops = grp["config_schema"].get("properties", {})
      if isinstance(gprops, dict):
        leaked_gprops = sorted(
            k
            for k in gprops
            if str(k).upper() in all_secret_names
            or secret_prop_re.search(str(k))
        )
        if leaked_gprops:
          raise ValidationError(
              "secret field(s) must not appear in [groups.config_schema]:"
              f" {leaked_gprops}"
          )


def _has_control_char(value: str) -> bool:
  return any(ord(ch) < 0x20 or 0x7F <= ord(ch) <= 0x9F for ch in value)


def _validate_single_line_text(raw: Any, max_chars: int, field: str) -> str:
  if not isinstance(raw, str):
    raise ValidationError(f"{field} must be a string")
  if _has_control_char(raw):
    raise ValidationError(
        f"{field} must not contain control characters or newlines"
    )
  trimmed = raw.strip()
  if not (1 <= len(trimmed) <= max_chars):
    raise ValidationError(f"{field} must be 1..={max_chars} characters")
  return trimmed


def _validate_param_value(raw: Any, field: str) -> None:
  if not isinstance(raw, str):
    raise ValidationError(f"{field} must be a string")
  if _has_control_char(raw):
    raise ValidationError(f"{field} must not contain control characters")
  if len(raw) > MAX_PAGE_PARAM_DEFAULT_CHARS:
    raise ValidationError(
        f"{field} exceeds maximum length of {MAX_PAGE_PARAM_DEFAULT_CHARS}"
        " characters"
    )


def _validate_owned_widget_kind(plugin: str, raw: Any, field: str) -> str:
  """Validates a `<plugin_prefix>.<kind>` widget identifier owned by plugin."""
  if not isinstance(raw, str):
    raise ValidationError(f"{field} must be a string")
  match = PAGE_WIDGET_RE.fullmatch(raw)
  if not match:
    raise ValidationError(
        f"{field} {raw!r} must match"
        " ^[a-z][a-z0-9_-]{0,62}\\.[a-z][a-z0-9_-]{0,62}$"
    )
  normalized = plugin.replace("-", "_")
  if match.group(1) not in (plugin, normalized):
    raise ValidationError(
        f"{field} {raw!r} must use owning plugin prefix '{plugin}.' or"
        f" '{normalized}.'"
    )
  return raw


def _validate_frame_entry_path(raw: Any, field: str) -> str:
  """Validates a confined relative `ui/dist/<rel>.{js,mjs}` frame entry path."""
  if not isinstance(raw, str) or any(c in raw for c in ("\\", ":", "?", "#")):
    raise ValidationError(
        f"{field} {raw!r} must be a clean relative ui/dist/<rel>.{{js,mjs}}"
        " path"
    )
  if not raw.startswith("ui/dist/"):
    raise ValidationError(f"{field} {raw!r} must reside under ui/dist/")
  tail = raw[len("ui/dist/") :]
  if not tail or tail.endswith("/"):
    raise ValidationError(f"{field} {raw!r} must name a .js or .mjs module")
  if not (tail.endswith(".js") or tail.endswith(".mjs")):
    raise ValidationError(f"{field} {raw!r} must end with .js or .mjs")
  for seg in tail.split("/"):
    if not seg or seg.startswith(".") or not FRAME_PATH_SEG_RE.fullmatch(seg):
      raise ValidationError(
          f"{field} {raw!r} contains an invalid path segment"
      )
  fname = tail.rsplit("/", 1)[-1]
  stem = fname[:-4] if fname.endswith(".mjs") else fname[:-3]
  if not stem:
    raise ValidationError(
        f"{field} {raw!r} must have a non-empty module filename"
    )
  return raw


def _ui_dist_ts_source(entry: str) -> str:
  tail = PurePosixPath(entry[len("ui/dist/") :])
  src_ext = COMPILED_WIDGET_EXT_TO_SRC[tail.suffix]
  return (PurePosixPath("ui") / tail.with_suffix(src_ext)).as_posix()


def _validate_page_css(rel_path: str, text: str) -> None:
  if "@layer widgets" not in text:
    raise ValidationError(f"{rel_path}: page CSS must declare `@layer widgets`")
  if "--imp-" not in text:
    raise ValidationError(
        f"{rel_path}: page CSS must use `--imp-*` design tokens"
    )
  clean = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
  if "!important" in clean:
    raise ValidationError(f"{rel_path}: forbidden `!important`")
  if HEX_COLOR_RE.search(clean):
    raise ValidationError(f"{rel_path}: forbidden raw `#hex` color")


def _validate_page_slash(
    plugin: str, subject: str, raw: Any, default_slash: str | None
) -> str | None:
  """Validates an optional page or alias `/<slash>` trigger against reserves."""
  if raw is None:
    candidate = default_slash
    if candidate is None:
      return None
  elif isinstance(raw, str) and not raw:
    return None
  elif isinstance(raw, str) and PAGE_ID_RE.fullmatch(raw):
    candidate = raw
  else:
    raise ValidationError(
        f"{subject} slash {raw!r} must be empty or match"
        " ^[a-z][a-z0-9_-]{0,31}$"
    )
  if candidate in SHELL_RESERVED_SLASH_TRIGGERS and not (
      plugin == "workbench" and candidate == "settings"
  ):
    raise ValidationError(
        f"{subject} slash {candidate!r} is reserved by the Workbench shell"
    )
  return candidate


def _validate_page_split(pid: str, raw: Any) -> None:
  """Validates a `[ui.pages.split]` sub-table for a split-layout page."""
  if not isinstance(raw, dict):
    raise ValidationError(f"page {pid!r} [ui.pages.split] must be a table")
  unknown = set(raw) - VALID_PAGE_SPLIT_KEYS
  if unknown:
    raise ValidationError(
        f"page {pid!r} split has unknown keys: {sorted(unknown)}"
    )
  ratios = raw.get("ratios", [0.60, 0.40])
  if not isinstance(ratios, list) or len(ratios) != 2:
    raise ValidationError(f"page {pid!r} split.ratios must have 2 numbers")
  for idx, val in enumerate(ratios):
    if (
        isinstance(val, bool)
        or not isinstance(val, (int, float))
        or not math.isfinite(val)
        or not (0.20 <= float(val) <= 0.80)
    ):
      raise ValidationError(
          f"page {pid!r} split.ratios[{idx}] must be in 0.20..=0.80"
      )
  if abs((float(ratios[0]) + float(ratios[1])) - 1.0) > 0.001:
    raise ValidationError(
        f"page {pid!r} split.ratios must sum to 1.0 +/- 0.001"
    )
  mins = raw.get("min_sizes_px", [340, 300])
  if not isinstance(mins, list) or len(mins) != 2:
    raise ValidationError(
        f"page {pid!r} split.min_sizes_px must have 2 integers"
    )
  for idx, sz in enumerate(mins):
    if (
        isinstance(sz, bool)
        or not isinstance(sz, int)
        or not (200 <= sz <= 960)
    ):
      raise ValidationError(
          f"page {pid!r} split.min_sizes_px[{idx}] must be in 200..=960"
      )
  if "persist_key" in raw:
    pk = raw["persist_key"]
    if not isinstance(pk, str) or not PAGE_PERSIST_KEY_RE.fullmatch(pk):
      raise ValidationError(
          f"page {pid!r} split.persist_key {pk!r} is invalid"
      )
  if "allow_swap_float" in raw and not isinstance(
      raw["allow_swap_float"], bool
  ):
    raise ValidationError(
        f"page {pid!r} split.allow_swap_float must be a boolean"
    )
  drawer = raw.get("drawer_below_px", 1120)
  stack = raw.get("stack_below_px", 768)
  if (
      isinstance(drawer, bool)
      or not isinstance(drawer, int)
      or isinstance(stack, bool)
      or not isinstance(stack, int)
      or stack <= 0
      or stack >= drawer
  ):
    raise ValidationError(
        f"page {pid!r} split.stack_below_px must be in 1..drawer_below_px"
    )


def _validate_page_search(pid: str, layout: str, raw: Any) -> None:
  """Validates a `[ui.pages.search]` sub-table against the page layout."""
  if not isinstance(raw, dict):
    raise ValidationError(f"page {pid!r} [ui.pages.search] must be a table")
  unknown = set(raw) - VALID_PAGE_SEARCH_KEYS
  if unknown:
    raise ValidationError(
        f"page {pid!r} search has unknown keys: {sorted(unknown)}"
    )
  if "enabled" in raw and not isinstance(raw["enabled"], bool):
    raise ValidationError(f"page {pid!r} search.enabled must be a boolean")
  if "label" in raw:
    _validate_single_line_text(
        raw["label"], MAX_PAGE_TITLE_CHARS, f"page {pid!r} search.label"
    )
  if "placeholder" in raw:
    _validate_single_line_text(
        raw["placeholder"],
        MAX_PAGE_SEARCH_PLACEHOLDER_CHARS,
        f"page {pid!r} search.placeholder",
    )
  if "icon" in raw and (
      not isinstance(raw["icon"], str)
      or not PAGE_ICON_RE.fullmatch(raw["icon"])
  ):
    raise ValidationError(f"page {pid!r} search.icon {raw['icon']!r} invalid")
  detail_keys = ("detail_label", "detail_placeholder", "detail_action_id")
  if layout == "pane" and any(k in raw for k in detail_keys):
    raise ValidationError(
        f'page {pid!r} search.detail_* fields require layout = "split"'
    )
  if "detail_label" in raw:
    _validate_single_line_text(
        raw["detail_label"],
        MAX_PAGE_TITLE_CHARS,
        f"page {pid!r} search.detail_label",
    )
  if "detail_placeholder" in raw:
    _validate_single_line_text(
        raw["detail_placeholder"],
        MAX_PAGE_SEARCH_PLACEHOLDER_CHARS,
        f"page {pid!r} search.detail_placeholder",
    )
  if "detail_action_id" in raw and (
      not isinstance(raw["detail_action_id"], str)
      or not PAGE_ID_RE.fullmatch(raw["detail_action_id"])
  ):
    raise ValidationError(
        f"page {pid!r} search.detail_action_id is invalid"
    )


def _validate_page_offline(pid: str, raw: Any) -> None:
  """Validates a `[ui.pages.offline]` boot-snapshot ranking sub-table."""
  if not isinstance(raw, dict):
    raise ValidationError(f"page {pid!r} [ui.pages.offline] must be a table")
  unknown = set(raw) - VALID_PAGE_OFFLINE_KEYS
  if unknown:
    raise ValidationError(
        f"page {pid!r} offline has unknown keys: {sorted(unknown)}"
    )
  nt = raw.get("node_tag_tiers", [])
  if not isinstance(nt, list) or len(nt) > MAX_PAGE_NODE_TAG_TIERS:
    raise ValidationError(
        f"page {pid!r} offline.node_tag_tiers must have"
        f" <= {MAX_PAGE_NODE_TAG_TIERS} tiers"
    )
  for ti, tier in enumerate(nt):
    if not isinstance(tier, list) or not (
        1 <= len(tier) <= MAX_PAGE_OFFLINE_TIER_ITEMS
    ):
      raise ValidationError(
          f"page {pid!r} offline.node_tag_tiers[{ti}] must have"
          f" 1..={MAX_PAGE_OFFLINE_TIER_ITEMS} tags"
      )
    for tag in tier:
      _validate_single_line_text(
          tag,
          MAX_PAGE_OFFLINE_TAG_CHARS,
          f"page {pid!r} offline.node_tag_tiers[{ti}]",
      )
  rt = raw.get("row_table_tiers", [])
  if not isinstance(rt, list) or len(rt) > MAX_PAGE_ROW_TABLE_TIERS:
    raise ValidationError(
        f"page {pid!r} offline.row_table_tiers must have"
        f" <= {MAX_PAGE_ROW_TABLE_TIERS} tiers"
    )
  for ti, tier in enumerate(rt):
    if not isinstance(tier, list) or not (
        1 <= len(tier) <= MAX_PAGE_OFFLINE_TIER_ITEMS
    ):
      raise ValidationError(
          f"page {pid!r} offline.row_table_tiers[{ti}] must have"
          f" 1..={MAX_PAGE_OFFLINE_TIER_ITEMS} tables"
      )
    for tbl in tier:
      if not isinstance(tbl, str) or not PAGE_TABLE_IDENT_RE.fullmatch(tbl):
        raise ValidationError(
            f"page {pid!r} offline.row_table_tiers[{ti}] table {tbl!r} invalid"
        )
  row_pct = raw.get("row_budget_pct", 25)
  edge_pct = raw.get("edge_budget_pct", 15)
  if (
      isinstance(row_pct, bool)
      or not isinstance(row_pct, int)
      or not (0 <= row_pct <= 90)
  ):
    raise ValidationError(
        f"page {pid!r} offline.row_budget_pct must be in 0..=90"
    )
  if (
      isinstance(edge_pct, bool)
      or not isinstance(edge_pct, int)
      or not (0 <= edge_pct <= 50)
  ):
    raise ValidationError(
        f"page {pid!r} offline.edge_budget_pct must be in 0..=50"
    )
  if row_pct + edge_pct > 95:
    raise ValidationError(
        f"page {pid!r} offline row_budget_pct + edge_budget_pct must be <= 95"
    )


def _validate_ui_section(
    data: Mapping[str, Any],
    plugin: str,
    allow: Sequence[str],
    by_path: Mapping[str, RenderedFile],
) -> None:
  """Validates `[ui]`, `[[ui.blocks]]`, `[[ui.layouts]]`, and `[[ui.pages]]`."""
  if "ui" not in data:
    return
  ui = data["ui"]
  if not isinstance(ui, dict):
    raise ValidationError("[ui] must be a TOML table")
  for legacy in sorted(LEGACY_UI_KEYS):
    if legacy in ui:
      raise ValidationError(
          f"legacy [ui].{legacy} is forbidden; migrate to [ui].styles,"
          " [[ui.blocks]], and [[ui.pages]]"
      )

  if "styles" in ui:
    styles = ui["styles"]
    if not isinstance(styles, list):
      raise ValidationError("[ui].styles must be a list of relative CSS paths")
    for srel in styles:
      if (
          not isinstance(srel, str)
          or not _is_confined_rel(srel)
          or not srel.endswith(".css")
          or srel not in by_path
      ):
        raise ValidationError(
            f"missing or unconfined [ui].styles entry: {srel!r}"
        )
      _validate_page_css(srel, by_path[srel].content.decode("utf-8"))

  if "omnibox" in ui:
    omni = ui["omnibox"]
    if not isinstance(omni, dict) or (
        "enabled" in omni and not isinstance(omni["enabled"], bool)
    ):
      raise ValidationError("[ui.omnibox].enabled must be a boolean")

  expected_block_prefix = plugin.lower().replace("-", "_")
  own_blocks: set[str] = set()
  if "blocks" in ui:
    blocks = ui["blocks"]
    if not isinstance(blocks, list):
      raise ValidationError("[[ui.blocks]] must be an array of tables")
    for idx, blk in enumerate(blocks):
      if not isinstance(blk, dict):
        raise ValidationError(f"[[ui.blocks]][{idx}] must be a table")
      kind = blk.get("kind")
      match = BLOCK_KIND_RE.fullmatch(kind) if isinstance(kind, str) else None
      if (
          not match
          or match.group(1) in PROTO_SEGMENTS
          or match.group(2) in PROTO_SEGMENTS
      ):
        raise ValidationError(f"invalid [[ui.blocks]][{idx}].kind: {kind!r}")
      if match.group(1) != expected_block_prefix:
        raise ValidationError(
            f"[[ui.blocks]][{idx}].kind {kind!r} must use owned prefix"
            f" '{expected_block_prefix}.'"
        )
      if kind in own_blocks:
        raise ValidationError(f"duplicate [[ui.blocks]] kind {kind!r}")
      own_blocks.add(kind)
      _validate_single_line_text(
          blk.get("title"), 80, f"[[ui.blocks]][{idx}].title"
      )
      for rep in blk.get("representations", []):
        if not isinstance(rep, dict):
          raise ValidationError("[[ui.blocks.representations]] must be a table")
        if rep.get("paradigm") == "imp.frame@1":
          if rep.get("offline") != "online_only":
            raise ValidationError(
                'imp.frame@1 representation must set offline = "online_only"'
            )
          if not isinstance(rep.get("entry"), str) or not _is_confined_rel(
              rep["entry"]
          ):
            raise ValidationError(
                "imp.frame@1 representation requires a confined relative entry"
            )

  for lay in ui.get("layouts", []):
    if not isinstance(lay, dict):
      raise ValidationError("each [[ui.layouts]] entry must be a table")
    if "requires_plugin" in lay and lay["requires_plugin"] != plugin:
      raise ValidationError(
          "[[ui.layouts]] must not declare cross-plugin requires_plugin"
          f" {lay['requires_plugin']!r}"
      )

  if "pages" not in ui:
    return
  pages = ui["pages"]
  if not isinstance(pages, list):
    raise ValidationError("[[ui.pages]] must be an array of tables")
  if pages and "widgets" not in allow:
    raise ValidationError(
        "[[ui.pages]] requires 'widgets' in [capabilities].allow"
    )
  if len(pages) > MAX_PAGES_PER_PLUGIN:
    raise ValidationError(
        f"plugin {plugin!r} declares {len(pages)} [[ui.pages]] entries"
        f" (max {MAX_PAGES_PER_PLUGIN})"
    )

  seen_ids: set[str] = set()
  page_slashes: list[tuple[str, str]] = []
  alias_records: list[tuple[str, str, str | None]] = []
  for idx, pg in enumerate(pages):
    if not isinstance(pg, dict):
      raise ValidationError(f"[[ui.pages]][{idx}] must be a table")
    if "requires_plugin" in pg:
      raise ValidationError(
          f"[[ui.pages]][{idx}] must not declare requires_plugin"
      )
    unknown = set(pg) - VALID_PAGE_KEYS
    if unknown:
      raise ValidationError(
          f"[[ui.pages]][{idx}] unknown keys: {sorted(unknown)}"
      )
    pid = pg.get("id")
    if not isinstance(pid, str) or not PAGE_ID_RE.fullmatch(pid):
      raise ValidationError(
          f"[[ui.pages]][{idx}] id {pid!r} must match ^[a-z][a-z0-9_-]{{0,31}}$"
      )
    if pid in SHELL_RESERVED_PAGE_IDS and not (
        plugin == "workbench" and pid == "settings"
    ):
      raise ValidationError(
          f"[[ui.pages]][{idx}] id {pid!r} is reserved by the Workbench shell"
      )
    if plugin == "workbench" and pid != "settings":
      raise ValidationError("workbench may only declare page id 'settings'")
    if pid in seen_ids:
      raise ValidationError(f"duplicate [[ui.pages]] id {pid!r}")
    seen_ids.add(pid)

    _validate_single_line_text(
        pg.get("title"), MAX_PAGE_TITLE_CHARS, f"page {pid!r} title"
    )
    if "description" in pg:
      _validate_single_line_text(
          pg["description"],
          MAX_PAGE_DESCRIPTION_CHARS,
          f"page {pid!r} description",
      )
    icon = pg.get("icon")
    if not isinstance(icon, str) or not PAGE_ICON_RE.fullmatch(icon):
      raise ValidationError(
          f"page {pid!r} icon {icon!r} must match ^[a-z][a-z0-9-]{{0,31}}$"
      )
    if "aria_label" in pg:
      _validate_single_line_text(
          pg["aria_label"],
          MAX_PAGE_ARIA_LABEL_CHARS,
          f"page {pid!r} aria_label",
      )
    nav = pg.get("nav", "primary")
    if nav not in VALID_PAGE_NAVS:
      raise ValidationError(f"page {pid!r} invalid nav {nav!r}")
    nav_order = pg.get("nav_order", 50)
    if (
        isinstance(nav_order, bool)
        or not isinstance(nav_order, int)
        or not (0 <= nav_order <= MAX_PAGE_NAV_ORDER)
    ):
      raise ValidationError(
          f"page {pid!r} nav_order must be in 0..={MAX_PAGE_NAV_ORDER}"
      )
    prio = pg.get("default_priority", 500 if nav == "primary" else 900)
    if (
        isinstance(prio, bool)
        or not isinstance(prio, int)
        or not (0 <= prio <= SETTINGS_FALLBACK_PRIORITY)
    ):
      raise ValidationError(
          f"page {pid!r} default_priority must be in"
          f" 0..={SETTINGS_FALLBACK_PRIORITY}"
      )
    if prio == SETTINGS_FALLBACK_PRIORITY and not (
        plugin == "workbench" and pid == "settings"
    ):
      raise ValidationError(
          f"page {pid!r} default_priority = {SETTINGS_FALLBACK_PRIORITY} is"
          " reserved for workbench settings"
      )
    for bf in ("keep_inactive_filters", "omnibox", "focus"):
      if bf in pg and not isinstance(pg[bf], bool):
        raise ValidationError(f"page {pid!r} {bf} must be a boolean")

    mode = pg.get("mode", "module")
    layout = pg.get("layout", "pane")
    if mode not in PAGE_MODES:
      raise ValidationError(f"page {pid!r} invalid mode {mode!r}")
    if layout not in VALID_PAGE_LAYOUTS:
      raise ValidationError(f"page {pid!r} invalid layout {layout!r}")

    if "nav_widget" in pg:
      if mode != "module":
        raise ValidationError(
            f'page {pid!r} nav_widget requires mode = "module"'
        )
      nw = _validate_owned_widget_kind(
          plugin, pg["nav_widget"], f"page {pid!r} nav_widget"
      )
      if nw not in own_blocks:
        raise ValidationError(
            f"page {pid!r} nav_widget {nw!r} must be declared in [[ui.blocks]]"
        )

    if mode == "module":
      if "frame_entry" in pg or "detail_frame_entry" in pg:
        raise ValidationError(
            f"page {pid!r} frame_entry/detail_frame_entry require"
            ' mode = "frame"'
        )
      if ui.get("entry") != "ui/dist/index.js":
        raise ValidationError(
            f'page {pid!r} mode = "module" requires'
            ' [ui].entry = "ui/dist/index.js"'
        )
      if "ui/index.ts" not in by_path:
        raise ValidationError(
            f"page {pid!r} missing TypeScript source ui/index.ts"
        )
      mod_txt = by_path["ui/index.ts"].content.decode("utf-8")
      _validate_widget_ts("ui/index.ts", mod_txt)
      if "export function registerWidgets" not in mod_txt:
        raise ValidationError(
            "ui/index.ts: module page must export `registerWidgets(registry)`"
        )
      if CROSS_PLUGIN_IMPORT_RE.search(mod_txt):
        raise ValidationError(
            "ui/index.ts: cross-plugin UI imports are forbidden"
        )
      w = _validate_owned_widget_kind(
          plugin, pg.get("widget"), f"page {pid!r} widget"
      )
      if w not in own_blocks:
        raise ValidationError(
            f"page {pid!r} widget {w!r} must be declared in [[ui.blocks]]"
        )
      if layout == "split":
        dw = _validate_owned_widget_kind(
            plugin, pg.get("detail_widget"), f"page {pid!r} detail_widget"
        )
        if dw not in own_blocks:
          raise ValidationError(
              f"page {pid!r} detail_widget {dw!r} must be declared in"
              " [[ui.blocks]]"
          )
      elif "detail_widget" in pg:
        raise ValidationError(
            f'page {pid!r} detail_widget requires layout = "split"'
        )
    else:
      if "widget" in pg or "detail_widget" in pg:
        raise ValidationError(
            f'page {pid!r} widget/detail_widget require mode = "module"'
        )
      frame_entries = [
          _validate_frame_entry_path(
              pg.get("frame_entry"), f"page {pid!r} frame_entry"
          )
      ]
      if layout == "split":
        frame_entries.append(
            _validate_frame_entry_path(
                pg.get("detail_frame_entry"),
                f"page {pid!r} detail_frame_entry",
            )
        )
      elif "detail_frame_entry" in pg:
        raise ValidationError(
            f'page {pid!r} detail_frame_entry requires layout = "split"'
        )
      for fe in frame_entries:
        ts_src = _ui_dist_ts_source(fe)
        if ts_src not in by_path:
          raise ValidationError(
              f"page {pid!r} missing TypeScript source {ts_src} for {fe!r}"
          )
        ftxt = by_path[ts_src].content.decode("utf-8")
        _validate_widget_ts(ts_src, ftxt)
        if "impFrame" not in ftxt:
          raise ValidationError(
              f"{ts_src}: frame page must integrate with `window.impFrame`"
          )
        if CROSS_PLUGIN_IMPORT_RE.search(ftxt):
          raise ValidationError(
              f"{ts_src}: cross-plugin UI imports are forbidden"
          )

    params = pg.get("params", [])
    if not isinstance(params, list) or len(params) > MAX_PARAMS_PER_PAGE:
      raise ValidationError(
          f"page {pid!r} params must be a list of <= {MAX_PARAMS_PER_PAGE} keys"
      )
    param_set: set[str] = set()
    for pk in params:
      if (
          not isinstance(pk, str)
          or not PAGE_PARAM_RE.fullmatch(pk)
          or pk in RESERVED_PAGE_PARAM_KEYS
      ):
        raise ValidationError(
            f"page {pid!r} param {pk!r} is invalid or reserved"
        )
      if pk in param_set:
        raise ValidationError(f"page {pid!r} params duplicates {pk!r}")
      param_set.add(pk)

    if layout == "pane":
      for dk in ("detail_param", "detail_title", "split"):
        if dk in pg:
          raise ValidationError(
              f'page {pid!r} {dk} is only valid when layout = "split"'
          )
    else:
      dp = pg.get("detail_param")
      if not isinstance(dp, str) or dp not in param_set:
        raise ValidationError(
            f'page {pid!r} layout = "split" requires detail_param in params'
        )
      if "detail_title" in pg:
        _validate_single_line_text(
            pg["detail_title"],
            MAX_PAGE_TITLE_CHARS,
            f"page {pid!r} detail_title",
        )
      if "split" in pg:
        _validate_page_split(pid, pg["split"])

    if "param_defaults" in pg:
      pd = pg["param_defaults"]
      if not isinstance(pd, dict):
        raise ValidationError(f"page {pid!r} param_defaults must be a table")
      for k, v in pd.items():
        if k not in param_set:
          raise ValidationError(
              f"page {pid!r} param_defaults {k!r} must be listed in params"
          )
        _validate_param_value(v, f"page {pid!r} param_defaults.{k}")
    if "scope_param" in pg and pg["scope_param"] not in param_set:
      raise ValidationError(
          f"page {pid!r} scope_param must be listed in params"
      )
    for lf in ("filter_params", "unwind_params"):
      if lf in pg:
        lv = pg[lf]
        if not isinstance(lv, list):
          raise ValidationError(f"page {pid!r} {lf} must be a list")
        seen_sub: set[str] = set()
        for k in lv:
          if not isinstance(k, str) or k not in param_set:
            raise ValidationError(
                f"page {pid!r} {lf} {k!r} must be listed in params"
            )
          if k in seen_sub:
            raise ValidationError(f"page {pid!r} {lf} duplicates {k!r}")
          seen_sub.add(k)

    slash = _validate_page_slash(
        plugin, f"page {pid!r}", pg.get("slash"), pid
    )
    if "slash_arg_param" in pg:
      sap = pg["slash_arg_param"]
      if not isinstance(sap, str) or sap not in param_set:
        raise ValidationError(
            f"page {pid!r} slash_arg_param {sap!r} must be listed in params"
        )
      if slash is None:
        raise ValidationError(
            f"page {pid!r} slash_arg_param requires a non-empty slash trigger"
        )
    if slash is not None:
      page_slashes.append((pid, slash))

    aliases = pg.get("aliases", [])
    if not isinstance(aliases, list) or len(aliases) > MAX_ALIASES_PER_PAGE:
      raise ValidationError(
          f"page {pid!r} aliases must be a list of"
          f" <= {MAX_ALIASES_PER_PAGE} tables"
      )
    for al in aliases:
      if not isinstance(al, dict):
        raise ValidationError(f"page {pid!r} alias must be a table")
      aunk = set(al) - VALID_PAGE_ALIAS_KEYS
      if aunk:
        raise ValidationError(
            f"page {pid!r} alias unknown keys: {sorted(aunk)}"
        )
      aid = al.get("id")
      if not isinstance(aid, str) or not PAGE_ID_RE.fullmatch(aid):
        raise ValidationError(f"page {pid!r} invalid alias id {aid!r}")
      if aid in SHELL_RESERVED_PAGE_IDS and not (
          plugin == "workbench" and aid == "settings"
      ):
        raise ValidationError(
            f"page {pid!r} alias id {aid!r} is reserved by the Workbench shell"
        )
      ap = al.get("params", {})
      if not isinstance(ap, dict):
        raise ValidationError(
            f"page {pid!r} alias {aid!r} params must be a table"
        )
      for k, v in ap.items():
        if k not in param_set:
          raise ValidationError(
              f"page {pid!r} alias {aid!r} param {k!r} must be listed in params"
          )
        _validate_param_value(v, f"page {pid!r} alias {aid!r} params.{k}")
      if "title" in al:
        _validate_single_line_text(
            al["title"],
            MAX_PAGE_TITLE_CHARS,
            f"page {pid!r} alias {aid!r} title",
        )
      if "description" in al:
        _validate_single_line_text(
            al["description"],
            MAX_PAGE_DESCRIPTION_CHARS,
            f"page {pid!r} alias {aid!r} description",
        )
      if "icon" in al and (
          not isinstance(al["icon"], str)
          or not PAGE_ICON_RE.fullmatch(al["icon"])
      ):
        raise ValidationError(f"page {pid!r} alias {aid!r} icon is invalid")
      if "omnibox" in al and not isinstance(al["omnibox"], bool):
        raise ValidationError(
            f"page {pid!r} alias {aid!r} omnibox must be a boolean"
        )
      asl = _validate_page_slash(
          plugin, f"page {pid!r} alias {aid!r}", al.get("slash"), None
      )
      if "slash_arg_param" in al:
        asap = al["slash_arg_param"]
        if not isinstance(asap, str) or asap not in param_set or asl is None:
          raise ValidationError(
              f"page {pid!r} alias {aid!r} slash_arg_param requires a"
              " non-empty slash trigger and membership in params"
          )
      alias_records.append((pid, aid, asl))

    aux_views = pg.get("aux_views", [])
    if not isinstance(aux_views, list) or len(aux_views) > 4:
      raise ValidationError(
          f"page {pid!r} aux_views must be a list of <= 4 tables"
      )
    seen_aux_ids: set[str] = set()
    seen_aux_ctxs: set[str] = set()
    for ax in aux_views:
      if not isinstance(ax, dict):
        raise ValidationError(f"page {pid!r} aux_views entry must be a table")
      xunk = set(ax) - VALID_PAGE_AUX_VIEW_KEYS
      if xunk:
        raise ValidationError(
            f"page {pid!r} aux_views unknown keys: {sorted(xunk)}"
        )
      xid = ax.get("id")
      if (
          not isinstance(xid, str)
          or not PAGE_ID_RE.fullmatch(xid)
          or xid in seen_aux_ids
      ):
        raise ValidationError(
            f"page {pid!r} invalid or duplicate aux_views id {xid!r}"
        )
      seen_aux_ids.add(xid)
      ctxs = ax.get("contexts")
      if not isinstance(ctxs, list) or not (1 <= len(ctxs) <= 3):
        raise ValidationError(
            f"page {pid!r} aux_views {xid!r} contexts must have 1..=3 entries"
        )
      for cx in ctxs:
        if cx not in ("hover", "glance", "inline") or cx in seen_aux_ctxs:
          raise ValidationError(
              f"page {pid!r} aux_views {xid!r} invalid/duplicate context {cx!r}"
          )
        seen_aux_ctxs.add(cx)
      xbk = ax.get("block")
      xsr = ax.get("spec_ref")
      if xsr is not None and (
          not isinstance(xsr, str)
          or not xsr.startswith(("ui/", "assets/"))
          or xsr.startswith(("ui/dist/", "assets/dist/", "assets/ui/dist/"))
          or not xsr.endswith(".json")
          or any(c in xsr for c in ("\\", ":", "?", "#"))
          or any(not s or s.startswith(".") for s in xsr.split("/"))
      ):
        raise ValidationError(
            f"page {pid!r} aux_views {xid!r} invalid spec_ref {xsr!r}"
        )
      xpdm = ax.get("paradigm")
      if xpdm is None:
        xpdm = (
            "imp.view@1"
            if xsr is not None
            else ("imp.module@1" if xbk is not None else None)
        )
      if xpdm == "imp.module@1":
        if mode != "module" or not isinstance(xbk, str) or xsr is not None:
          raise ValidationError(
              f"page {pid!r} aux_views {xid!r} imp.module@1 requires"
              " mode='module', block, and no spec_ref"
          )
      elif xpdm in ("imp.view@1", "imp.doc@1"):
        if xsr is None:
          raise ValidationError(
              f"page {pid!r} aux_views {xid!r} {xpdm} requires spec_ref"
          )
      else:
        raise ValidationError(
            f"page {pid!r} aux_views {xid!r} invalid paradigm {xpdm!r}"
        )
      if ax.get("size_slot", "sm") not in ("sm", "md"):
        raise ValidationError(
            f"page {pid!r} aux_views {xid!r} invalid size_slot"
        )
      xmr = ax.get("max_rows", 5)
      if isinstance(xmr, bool) or not isinstance(xmr, int) or not 1 <= xmr <= 5:
        raise ValidationError(
            f"page {pid!r} aux_views {xid!r} max_rows must be in 1..=5"
        )

    if "search" in pg:
      _validate_page_search(pid, layout, pg["search"])
    if "offline" in pg:
      _validate_page_offline(pid, pg["offline"])

  for pid, aid, _ in alias_records:
    if aid in seen_ids:
      raise ValidationError(
          f"page {pid!r} alias id {aid!r} collides with another page or alias"
      )
    seen_ids.add(aid)
  seen_slashes: set[str] = set()
  for pid, sl in page_slashes:
    if sl in seen_slashes:
      raise ValidationError(f"page {pid!r} duplicate slash {sl!r}")
    seen_slashes.add(sl)
  for pid, aid, asl in alias_records:
    if asl is not None:
      if asl in seen_slashes:
        raise ValidationError(
            f"page {pid!r} alias {aid!r} duplicate slash {asl!r}"
        )
      seen_slashes.add(asl)


def validate_offline(
    opts: ScaffoldOptions, files: Sequence[RenderedFile]
) -> None:
  """Validates rendered `plugin.toml` schema, wiring, and hygiene offline."""
  by_path = {f.rel_path: f for f in files}
  for rel in by_path:
    if not _is_confined_rel(rel):
      raise ValidationError(f"unsafe rendered relative path: {rel!r}")
    if PurePosixPath(rel).suffix.lower() in PLAIN_JS_SUFFIXES:
      raise ValidationError(f"plain JavaScript source forbidden: {rel}")

  manifest_file = by_path.get("plugin.toml")
  if manifest_file is None:
    raise ValidationError("missing rendered plugin.toml")
  data = parse_toml(manifest_file.content.decode("utf-8"), "plugin.toml")

  if data.get("name") != opts.names.name:
    raise ValidationError(
        f"plugin.toml name mismatch: {data.get('name')!r} != "
        f"{opts.names.name!r}"
    )
  if not isinstance(data.get("version"), str) or not data["version"].strip():
    raise ValidationError(
        "plugin.toml must declare a non-empty string `version`"
    )
  rpc_ver = data.get("rpc_version")
  if isinstance(rpc_ver, bool) or rpc_ver != CORE_PLUGIN_RPC_VERSION:
    raise ValidationError(
        f"plugin.toml must declare `rpc_version = {CORE_PLUGIN_RPC_VERSION}`"
    )
  if (
      not isinstance(data.get("description"), str)
      or not data["description"].strip()
  ):
    raise ValidationError("plugin.toml must declare a non-empty `description`")

  caps = data.get("capabilities")
  if not isinstance(caps, dict):
    raise ValidationError("plugin.toml must declare `[capabilities]`")
  unknown_cap_keys = set(caps) - VALID_CAPABILITY_KEYS
  if unknown_cap_keys:
    raise ValidationError(
        f"unknown [capabilities] keys: {sorted(unknown_cap_keys)}"
    )
  allow = caps.get("allow", [])
  if not isinstance(allow, list) or not all(
      isinstance(item, str) and item in VALID_CAPABILITIES for item in allow
  ):
    raise ValidationError(f"invalid [capabilities].allow: {allow!r}")
  emit_allow = caps.get("emit_allow", [])
  if not isinstance(emit_allow, list) or any(
      str(item).strip() == "*" for item in emit_allow
  ):
    raise ValidationError('wildcard `emit_allow = ["*"]` is forbidden')

  for tbl in data.get("tables", []):
    if not isinstance(tbl, dict):
      raise ValidationError("each [[tables]] entry must be a table")
    raw_tname = tbl.get("name")
    if not isinstance(raw_tname, str) or not PLUGIN_IDENT_RE.fullmatch(
        raw_tname
    ):
      raise ValidationError(
          f"invalid [[tables]].name {raw_tname!r}: must match "
          "^[A-Za-z0-9_-]{1,128}$"
      )
    tname = raw_tname.lower()
    if tname in RESERVED_CORE_TABLES or tname.startswith("sqlite_"):
      raise ValidationError(f"reserved core Store table forbidden: {tname!r}")

  cmd = data.get("cmd")
  if opts.flavor == "oop":
    if (
        not isinstance(cmd, list)
        or not cmd
        or not all(isinstance(part, str) and part.strip() for part in cmd)
    ):
      raise ValidationError("oop plugin.toml must declare non-empty `cmd` list")
    if not _is_true(data.get("handshake")):
      raise ValidationError(
          "runnable plugin.toml must declare `handshake = true`"
      )
    timeout = data.get("handshake_timeout_ms")
    if (
        isinstance(timeout, bool)
        or not isinstance(timeout, int)
        or timeout <= 0
    ):
      raise ValidationError(
          "runnable plugin.toml must declare positive `handshake_timeout_ms`"
      )
    if opts.lang == "sh":
      if (
          len(cmd) < 2
          or cmd[1] not in by_path
          or not by_path[cmd[1]].executable
      ):
        raise ValidationError(
            f"oop shell entrypoint missing or not executable: {cmd!r}"
        )
    elif opts.lang == "rust":
      if "Cargo.toml" not in by_path or "src/main.rs" not in by_path:
        raise ValidationError(
            "oop rust scaffold missing Cargo.toml or src/main.rs"
        )
      if not _is_confined_rel(cmd[0]):
        raise ValidationError(f"oop rust cmd escapes plugin root: {cmd[0]!r}")
  elif cmd is not None:
    raise ValidationError(f"{opts.flavor} plugin.toml must not declare `cmd`")

  for tool in data.get("tools", []):
    if not isinstance(tool, dict):
      raise ValidationError("each [[tools]] entry must be a table")
    if "tools" not in allow:
      raise ValidationError(
          "[[tools]] requires 'tools' in [capabilities].allow"
      )
    if not tool.get("name") or not tool.get("description"):
      raise ValidationError("[[tools]] entry requires name and description")
    if tool.get("door") not in VALID_DOORS:
      raise ValidationError(
          f"tool {tool.get('name')!r} must declare explicit door in "
          f"{sorted(VALID_DOORS)}"
      )
    params = tool.get("parameters")
    if not isinstance(params, dict) or params.get("type") != "object":
      raise ValidationError(
          f"tool {tool.get('name')!r} parameters must be a JSON Schema object"
      )

  for cb in data.get("callbacks", []):
    if not isinstance(cb, dict) or not str(cb.get("pattern", "")).strip():
      raise ValidationError("[[callbacks]] entry requires non-empty pattern")
    mode = cb.get("mode")
    if mode not in VALID_CALLBACK_MODES:
      raise ValidationError(f"invalid callback mode: {mode!r}")
    if f"events.{mode}" not in allow:
      raise ValidationError(
          f"callback mode {mode!r} requires 'events.{mode}' in "
          "[capabilities].allow"
      )
    if cb.get("state") == "full" or _is_true(cb.get("include_state")):
      raise ValidationError("callback must not request full state")
    if _is_true(cb.get("non_lossy")):
      raise ValidationError("deprecated `non_lossy = true`; use delivery")

  for grp in data.get("groups", []):
    if not isinstance(grp, dict):
      raise ValidationError("each [[groups]] entry must be a table")
    unknown_grp = set(grp) - VALID_GROUP_KEYS
    if unknown_grp:
      raise ValidationError(f"unknown [[groups]] keys: {sorted(unknown_grp)}")
    if not isinstance(grp.get("name"), str) or not grp["name"].strip():
      raise ValidationError("[[groups]] entry requires non-empty name")
    if grp.get("scope") not in VALID_GROUP_SCOPES:
      raise ValidationError(f"invalid [[groups]].scope: {grp.get('scope')!r}")
    if grp.get("kind") not in VALID_GROUP_KINDS:
      raise ValidationError(f"invalid [[groups]].kind: {grp.get('kind')!r}")

  _validate_setup_and_schema(data, opts.names.name, opts.flavor)

  for skill_rel in data.get("skills", []):
    if "skills" not in allow:
      raise ValidationError("skills requires 'skills' in [capabilities].allow")
    if (
        not isinstance(skill_rel, str)
        or not _is_confined_rel(skill_rel)
        or skill_rel not in by_path
    ):
      raise ValidationError(f"missing or unconfined skill path: {skill_rel!r}")
    _validate_skill_doc(skill_rel, by_path[skill_rel].content)

  for widget in data.get("widgets", []):
    if not isinstance(widget, dict):
      raise ValidationError("each [[widgets]] entry must be a table")
    if "widgets" not in allow:
      raise ValidationError(
          "[[widgets]] requires 'widgets' in [capabilities].allow"
      )
    kind = widget.get("kind")
    if not isinstance(kind, str) or not PLUGIN_IDENT_RE.fullmatch(kind):
      raise ValidationError(
          f"invalid [[widgets]].kind {kind!r}: must match "
          "^[A-Za-z0-9_-]{1,128}$"
      )
    title = widget.get("title")
    if not isinstance(title, str) or not title.strip():
      raise ValidationError("[[widgets]] entry requires non-empty title")
    wtables = widget.get("tables", [])
    if not isinstance(wtables, list) or not all(
        isinstance(t, str) and PLUGIN_IDENT_RE.fullmatch(t) for t in wtables
    ):
      raise ValidationError(
          f"invalid [[widgets]].tables {wtables!r}: each entry must match "
          "^[A-Za-z0-9_-]{1,128}$"
      )
    if widget.get("mode") != "module":
      raise ValidationError('scaffolded [[widgets]] must set mode = "module"')
    entry = widget.get("entry")
    ts_src = (
        _widget_ts_source_for_entry(entry) if isinstance(entry, str) else None
    )
    if ts_src is None or ts_src not in by_path:
      raise ValidationError(
          f"invalid widget entry {entry!r}: expected compiled "
          "`<dir>/dist/<name>.js` (or `.mjs`) with matching `.ts`/`.mts` source"
      )
    _validate_widget_ts(ts_src, by_path[ts_src].content.decode("utf-8"))

  _validate_ui_section(data, opts.names.name, allow, by_path)

  if "ui/tsconfig.json" in by_path:
    try:
      tscfg = json.loads(by_path["ui/tsconfig.json"].content.decode("utf-8"))
    except json.JSONDecodeError as exc:
      raise ValidationError(f"invalid ui/tsconfig.json: {exc}") from exc
    if not _is_true(tscfg.get("compilerOptions", {}).get("strict")):
      raise ValidationError("ui/tsconfig.json must enable strict: true")

  if "Cargo.toml" in by_path:
    cargo = parse_toml(
        by_path["Cargo.toml"].content.decode("utf-8"), "Cargo.toml"
    )
    if cargo.get("package", {}).get("name") != opts.names.crate_name:
      raise ValidationError("Cargo.toml package.name mismatch")
    default_features = cargo.get("features", {}).get("default")
    if not isinstance(default_features, list) or default_features:
      raise ValidationError("Cargo.toml must declare `[features] default = []`")

  # Every plugin must ship `tests/` and an executable `verifiers/verify.sh`.
  verify_file = by_path.get("verifiers/verify.sh")
  if verify_file is None or not verify_file.executable:
    raise ValidationError(
        "plugin scaffold must include executable `verifiers/verify.sh`"
    )
  verify_txt = verify_file.content.decode("utf-8")
  if not verify_txt.startswith("#!/usr/bin/env bash\n"):
    raise ValidationError(
        "verifiers/verify.sh must start with `#!/usr/bin/env bash`"
    )
  if not re.search(r"(?m)^set -euo pipefail$", verify_txt):
    raise ValidationError("verifiers/verify.sh must set `set -euo pipefail`")

  is_rust = opts.flavor == "inproc" or (
      opts.flavor == "oop" and opts.lang == "rust"
  )
  expected_test = (
      f"tests/{opts.names.snake}_test.rs"
      if is_rust
      else f"tests/{opts.names.snake}_test.sh"
  )
  test_file = by_path.get(expected_test)
  if test_file is None or not test_file.content.strip():
    raise ValidationError(
        f"plugin scaffold must include non-empty `{expected_test}`"
    )
  test_txt = test_file.content.decode("utf-8")
  if is_rust:
    if not re.search(r"#\[(?:[\w:]+::)?test\b", test_txt):
      raise ValidationError(
          f"{expected_test} must define at least one `#[test]` function"
      )
  else:
    if not test_file.executable or not test_txt.startswith("#!/bin/sh\n"):
      raise ValidationError(
          f"{expected_test} must be executable with `#!/bin/sh` shebang"
      )
    if not re.search(r"(?m)^set -eu$", test_txt):
      raise ValidationError(f"{expected_test} must set `set -eu`")

  if opts.flavor == "inproc":
    required = (
        "Cargo.toml",
        "README.md",
        "plugin.toml",
        "src/lib.rs",
        f"tests/{opts.names.snake}_test.rs",
        "verifiers/verify.sh",
    )
    for req in required:
      if req not in by_path:
        raise ValidationError(f"inproc scaffold missing required file: {req}")
    if "src/rpc.rs" in by_path:
      raise ValidationError(
          "inproc scaffold must not emit boilerplate src/rpc.rs"
      )
    lib_src = by_path["src/lib.rs"].content.decode("utf-8")
    if f"pub struct {opts.names.pascal} " not in lib_src:
      raise ValidationError(
          f"src/lib.rs missing `pub struct {opts.names.pascal}`"
      )
    if f"impl Plugin for {opts.names.pascal} " not in lib_src:
      raise ValidationError(
          f"src/lib.rs missing `impl Plugin for {opts.names.pascal}`"
      )


def _write_tree(root: Path, files: Sequence[RenderedFile]) -> None:
  for item in files:
    dest = root / item.rel_path
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_bytes(item.content)
    mode = 0o755 if item.executable else 0o644
    os.chmod(dest, mode)


def _resolve_imp_bin(opts: ScaffoldOptions) -> tuple[str | None, str]:
  """Resolves the `imp` binary from `--imp`, `IMP_BIN`, or `PATH`."""
  if opts.no_imp_check:
    return None, "skipped (--no-imp-check)"
  explicit = opts.imp_bin or os.environ.get("IMP_BIN", "").strip()
  if explicit:
    cand = Path(explicit)
    if cand.is_file() and os.access(cand, os.X_OK):
      return os.path.abspath(cand), "explicit"
    found = shutil.which(explicit)
    if found:
      return found, "explicit"
    raise ValidationError(
        f"imp binary not found or not executable: {explicit!r}"
    )
  found = shutil.which("imp")
  if found:
    return found, "path"
  return None, "skipped (imp not found on PATH)"


def _validate_staged(opts: ScaffoldOptions, staged_dir: Path) -> dict[str, Any]:
  """Runs shell syntax checks and `imp plugin check` on the staged tree."""
  bash_bin = shutil.which("bash")
  if bash_bin:
    verify_sh = staged_dir / "verifiers" / "verify.sh"
    res = subprocess.run(
        [bash_bin, "-n", str(verify_sh)],
        capture_output=True,
        text=True,
        check=False,
    )
    if res.returncode != 0:
      raise ValidationError(
          f"bash -n failed on verifiers/verify.sh: {res.stderr.strip()}"
      )

  sh_bin = shutil.which("sh")
  if sh_bin:
    sh_targets: list[str] = []
    if opts.flavor == "oop" and opts.lang == "sh":
      sh_targets.append("run.sh")
    test_sh = f"tests/{opts.names.snake}_test.sh"
    if (staged_dir / test_sh).is_file():
      sh_targets.append(test_sh)
    for rel in sh_targets:
      res = subprocess.run(
          [sh_bin, "-n", str(staged_dir / rel)],
          capture_output=True,
          text=True,
          check=False,
      )
      if res.returncode != 0:
        raise ValidationError(f"sh -n failed on {rel}: {res.stderr.strip()}")

  imp_path, source = _resolve_imp_bin(opts)
  if imp_path is None:
    return {"status": "skipped", "reason": source, "live": False}

  live = opts.flavor == "oop" and opts.lang == "sh"
  cmd = [imp_path, "plugin", "check", str(staged_dir), "--strict"]
  if live:
    cmd.append("--live")
  res = subprocess.run(
      cmd,
      cwd=str(staged_dir),
      capture_output=True,
      text=True,
      check=False,
  )
  if res.returncode != 0:
    detail = (res.stderr or res.stdout).strip()
    raise ValidationError(
        f"`imp plugin check` failed (exit {res.returncode}):\n{detail}"
    )
  return {
      "status": "passed",
      "binary": imp_path,
      "source": source,
      "live": live,
  }


def _missing_parent_dirs(out_dir: Path) -> list[Path]:
  """Returns missing ancestors of `out_dir`, rejecting non-directory parents."""
  missing: list[Path] = []
  cur = out_dir.parent
  while True:
    if cur.exists():
      if not cur.is_dir():
        raise ValidationError(
            f"target ancestor exists and is not a directory: {cur}"
        )
      return missing
    if cur.is_symlink():
      raise ValidationError(f"target ancestor is a broken symlink: {cur}")
    if cur.parent == cur:
      raise ValidationError(f"target ancestor does not exist: {cur}")
    missing.append(cur)
    cur = cur.parent


def _classify_target(
    out_dir: Path, files: Sequence[RenderedFile]
) -> tuple[str, list[str]]:
  """Returns ('missing'|'empty'|'identical'|'conflict', conflict_reasons)."""
  _missing_parent_dirs(out_dir)
  if out_dir.is_symlink():
    raise ValidationError(
        f"refusing to write through symlink target: {out_dir}"
    )
  if out_dir.exists() and not out_dir.is_dir():
    raise ValidationError(
        f"target path exists and is not a directory: {out_dir}"
    )
  if not out_dir.exists():
    return "missing", []

  entries = list(out_dir.iterdir())
  if not entries:
    return "empty", []

  expected = {f.rel_path: f for f in files}
  expected_dirs: set[str] = set()
  for rel in expected:
    parent = PurePosixPath(rel).parent
    while str(parent) != ".":
      expected_dirs.add(parent.as_posix())
      parent = parent.parent

  actual_files: set[str] = set()
  reasons: list[str] = []
  for dirpath, dirnames, filenames in os.walk(out_dir, followlinks=False):
    dp = Path(dirpath)
    for dname in sorted(dirnames):
      full = dp / dname
      rel = full.relative_to(out_dir).as_posix()
      if full.is_symlink():
        reasons.append(f"symlink: {rel}")
      elif rel not in expected_dirs:
        reasons.append(f"extra directory: {rel}")
    for fname in sorted(filenames):
      full = dp / fname
      rel = full.relative_to(out_dir).as_posix()
      if full.is_symlink() or not full.is_file():
        reasons.append(f"non-regular file: {rel}")
        continue
      actual_files.add(rel)
      if rel not in expected:
        reasons.append(f"extra file: {rel}")
        continue
      want = expected[rel]
      is_exec = bool(full.stat().st_mode & stat.S_IXUSR)
      if full.read_bytes() != want.content or is_exec != want.executable:
        reasons.append(f"differs: {rel}")

  for rel in sorted(set(expected) - actual_files):
    reasons.append(f"missing: {rel}")

  if not reasons:
    return "identical", []
  return "conflict", reasons


def _preflight_force_collisions(
    out_dir: Path, files: Sequence[RenderedFile]
) -> None:
  """Ensures `--force` will not collide a file with a directory or symlink."""
  for item in files:
    dest = out_dir / item.rel_path
    if dest.exists() and dest.is_dir() and not dest.is_symlink():
      raise ValidationError(
          f"cannot overwrite directory with file even with --force: {dest}"
      )
    parent = dest.parent
    while parent != out_dir:
      if parent.is_symlink() or (parent.exists() and not parent.is_dir()):
        raise ValidationError(
            f"cannot create directory through non-directory path: {parent}"
        )
      parent = parent.parent


def _install_from_stage(
    out_dir: Path,
    state: str,
    files: Sequence[RenderedFile],
) -> None:
  """Installs validated files atomically without leaving partial writes."""
  created_parents = _missing_parent_dirs(out_dir)
  for parent in reversed(created_parents):
    parent.mkdir(exist_ok=True)

  try:
    is_cwd = (
        state == "empty"
        and out_dir.resolve(strict=False) == Path.cwd().resolve()
    )
    if state in ("missing", "empty") and not is_cwd:
      sibling = Path(
          tempfile.mkdtemp(
              prefix=f".{out_dir.name or 'plugin'}.tmp-", dir=out_dir.parent
          )
      )
      try:
        _write_tree(sibling, files)
        os.chmod(sibling, 0o755)
        os.replace(sibling, out_dir)
      except BaseException:
        shutil.rmtree(sibling, ignore_errors=True)
        raise
      return

    # `--force` (or empty current working directory): preflight already passed.
    for item in files:
      dest = out_dir / item.rel_path
      dest.parent.mkdir(parents=True, exist_ok=True)
      fd, tmp_name = tempfile.mkstemp(
          prefix=f".{dest.name}.tmp-", dir=dest.parent
      )
      try:
        with os.fdopen(fd, "wb") as fh:
          fh.write(item.content)
        os.chmod(tmp_name, 0o755 if item.executable else 0o644)
        os.replace(tmp_name, dest)
      except BaseException:
        if os.path.exists(tmp_name):
          os.unlink(tmp_name)
        raise
  except BaseException:
    for parent in created_parents:
      try:
        parent.rmdir()
      except OSError:
        break
    raise


def _next_steps(opts: ScaffoldOptions) -> list[str]:
  """Builds flavor-specific validation, test, and registration commands."""
  d = str(opts.out_dir)
  n = opts.names
  verify_cmd = (
      f"{d}/verifiers/verify.sh"
      if d.startswith(("/", "./", "../"))
      else f"./{d}/verifiers/verify.sh"
  )
  steps: list[str] = []
  ui_build_steps: list[str] = []
  if opts.with_ui or opts.with_page:
    ui_build_steps.append(
        f"tsc -p {d}/ui/tsconfig.json --noEmit false --outDir {d}/ui/dist"
    )
  if opts.with_ui:
    ui_build_steps.append(f"imp ui check {d} --strict")
  has_setup = bool(
      opts.requires_bins or opts.secrets or opts.with_auth_probe
  )
  setup_steps = [f"imp secret set {key}" for key in opts.secrets]
  if has_setup:
    setup_steps.extend([
        f"imp plugin setup {n.name}",
        f"imp plugin status {n.name}",
    ])
  if opts.flavor == "asset":
    steps.append(verify_cmd)
    steps.extend(ui_build_steps)
    steps.append(f"imp plugin add {d}")
    if opts.with_page:
      if opts.page_mode == "frame":
        steps.append(
            f'Grant `allow = ["widgets"]` under `[plugins.{n.name}]` in'
            " config.toml to publish the sandboxed page."
        )
      else:
        steps.append(
            '`mode = "module"` requires first-party Ring 1 trust; external'
            " Ring 2 plugin_roots strip it (use `--page-mode frame`)."
        )
    steps.extend(setup_steps)
  elif opts.flavor == "oop":
    steps.extend([
        verify_cmd,
        f'imp plugin test {d} {n.tool_name} \'{{"name":"world"}}\'',
    ])
    steps.extend(ui_build_steps)
    steps.append(f"imp plugin add {d}")
    if opts.with_page:
      if opts.page_mode == "frame":
        steps.append(
            f'Grant `allow = ["widgets"]` under `[plugins.{n.name}]` in'
            " config.toml to publish the sandboxed page."
        )
      else:
        steps.append(
            '`mode = "module"` requires first-party Ring 1 trust; external'
            " Ring 2 plugin_roots strip it (use `--page-mode frame`)."
        )
    steps.extend(setup_steps)
  else:
    steps.extend([
        (
            f"Add a `plugins/{n.name}` entry to plugins/README.md (do not edit"
            " protected core/ or imp/ without owner approval)."
        ),
        verify_cmd,
    ])
    steps.extend(setup_steps)
    if opts.with_ui or opts.with_page:
      steps.append(
          f"Register `plugins/{n.name}/ui` in"
          " plugins/flywheel/skills/flywheel/references/ui-feature-map.md"
          " and run ./ui/scripts/build_frontend.sh."
      )
    if opts.with_ui:
      steps.append(f"imp ui check {d} --strict")
  return steps


def build_parser() -> argparse.ArgumentParser:
  """Constructs the CLI argument parser."""
  parser = argparse.ArgumentParser(
      prog="scaffold.py",
      description=(
          "Scaffold and validate an Impromptu plugin (asset, oop, or inproc)."
      ),
  )
  parser.add_argument(
      "name",
      help=(
          "Canonical plugin ID matching ^[a-z][a-z0-9_-]{0,62}$ (bare domain"
          " noun, no '*Plugin' suffix)."
      ),
  )
  parser.add_argument(
      "--flavor",
      choices=FLAVORS,
      default="oop",
      help="Plugin flavor to scaffold (default: oop).",
  )
  parser.add_argument(
      "--lang",
      choices=OOP_LANGS,
      default=None,
      help="Runtime language for --flavor oop (default: sh).",
  )
  parser.add_argument(
      "--out",
      default=None,
      help=(
          "Target directory (default: plugins/<name> for inproc, ./<name> for"
          " asset and oop)."
      ),
  )
  parser.add_argument(
      "--description",
      default=None,
      help="Single-line plugin description (<= 240 chars).",
  )
  parser.add_argument(
      "--with-ui",
      action="store_true",
      help="Include a strict TypeScript widget stub and manifest [[widgets]].",
  )
  parser.add_argument(
      "--with-page",
      action="store_true",
      help=(
          "Include a declarative [[ui.pages]] + [[ui.blocks]] Workbench page"
          " and strict TypeScript entrypoint (zero workbench/ui edits)."
      ),
  )
  parser.add_argument(
      "--page-mode",
      choices=PAGE_MODES,
      default=None,
      help=(
          "Page mount mode for --with-page (default: frame for asset/oop Ring 2"
          " plugins, module for inproc Ring 1 plugins)."
      ),
  )
  parser.add_argument(
      "--with-skill",
      action="store_true",
      help="Include a bundled skills/<name>/SKILL.md and manifest entry.",
  )
  parser.add_argument(
      "--contract",
      action="append",
      default=[],
      metavar="NAME",
      help=(
          "Declare `[contracts] <NAME> = 1` (repeatable, e.g. `agent_runtime`"
          " or `diff_provider`; valid for oop and inproc)."
      ),
  )
  parser.add_argument(
      "--requires-bin",
      action="append",
      default=[],
      metavar="BIN",
      help=(
          "Add a `[[setup.requires_binaries]]` probe entry (repeatable;"
          " DoorClass::OneWay install/uninstall recipes stay opt-in)."
      ),
  )
  parser.add_argument(
      "--require-any-binary",
      action="store_true",
      help=(
          "Set `[setup] require_any_binary = true` and group `--requires-bin`"
          " entries via `any_of` so at least one preset binary must exist."
      ),
  )
  parser.add_argument(
      "--secret",
      action="append",
      default=[],
      metavar="KEY",
      help=(
          "Add a `[[setup.secrets]]` entry matching ^[A-Z][A-Z0-9_]{1,63}$"
          " (repeatable; stored in OS keychain or 0600 AEAD vault)."
      ),
  )
  parser.add_argument(
      "--with-auth-probe",
      action="store_true",
      help=(
          "Add `[setup.auth]` (pairs with `--secret` as"
          ' `required = "unless_auth"` + `satisfies_secrets`).'
      ),
  )
  parser.add_argument(
      "--with-config-schema",
      action="store_true",
      help=(
          "Emit a typed `[config_schema]` (`additionalProperties = false`,"
          ' `"x-section" = "plugins.<name>"`; built-in on inproc).'
      ),
  )
  parser.add_argument(
      "--dry-run",
      action="store_true",
      help="Render and validate in a temp dir without writing to --out.",
  )
  parser.add_argument(
      "--force",
      action="store_true",
      help="Overwrite scaffolded files in an existing non-empty target dir.",
  )
  parser.add_argument(
      "--imp",
      default=None,
      help="Path to `imp` binary for `imp plugin check` (overrides IMP_BIN).",
  )
  parser.add_argument(
      "--no-imp-check",
      action="store_true",
      help="Run offline validation only (skip `imp plugin check`).",
  )
  parser.add_argument(
      "--json",
      action="store_true",
      help="Emit a machine-readable JSON summary.",
  )
  return parser


def parse_options(argv: Sequence[str] | None = None) -> ScaffoldOptions:
  """Parses and validates CLI arguments into `ScaffoldOptions`."""
  args = build_parser().parse_args(argv)
  names = validate_name(args.name)
  if args.flavor == "oop":
    lang: str | None = args.lang or "sh"
  else:
    if args.lang is not None:
      raise ValidationError(
          f"--lang is only valid with --flavor oop (got --flavor {args.flavor})"
      )
    lang = None

  if args.out is not None:
    if not args.out.strip() or "\x00" in args.out:
      raise ValidationError("--out must be a non-empty path without NUL bytes")
    out_dir = Path(args.out)
  elif args.flavor == "inproc":
    out_dir = Path("plugins") / names.name
  else:
    out_dir = Path(names.name)

  _check_not_protected_root(out_dir)

  contracts = _dedup_validated(
      args.contract,
      CONTRACT_NAME_RE,
      "--contract",
      "^[a-z][a-z0-9_]{0,62}$",
  )
  if contracts and args.flavor == "asset":
    raise ValidationError(
        "--contract is only valid with --flavor oop or --flavor inproc"
    )
  requires_bins = _dedup_validated(
      args.requires_bin,
      SETUP_BINARY_RE,
      "--requires-bin",
      "^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$",
  )
  require_any_binary = bool(args.require_any_binary)
  if require_any_binary and not requires_bins:
    raise ValidationError(
        "--require-any-binary requires at least one --requires-bin <BIN>"
    )
  secrets = _dedup_validated(
      args.secret,
      SETUP_SECRET_KEY_RE,
      "--secret",
      "^[A-Z][A-Z0-9_]{1,63}$",
  )
  with_auth_probe = bool(args.with_auth_probe)
  if (
      with_auth_probe
      and args.flavor == "asset"
      and (not requires_bins or require_any_binary)
  ):
    raise ValidationError(
        "--with-auth-probe on --flavor asset requires a single --requires-bin"
        " (asset bundles have no RPC process for `probe_rpc`)"
    )

  with_page = bool(args.with_page)
  if with_page:
    page_mode: str | None = args.page_mode or (
        "module" if args.flavor == "inproc" else "frame"
    )
    if not PAGE_ID_RE.fullmatch(names.name):
      raise ValidationError(
          f"--with-page requires plugin name <= {MAX_PAGE_ID_LEN} chars"
          f" matching ^[a-z][a-z0-9_-]{{0,31}}$ (got {names.name!r})"
      )
    if names.name in PROTO_SEGMENTS or names.snake in PROTO_SEGMENTS:
      raise ValidationError(
          f"--with-page forbids prototype-pollution identifier {names.name!r}"
      )
    if names.name in SHELL_RESERVED_PAGE_IDS or names.name == "workbench":
      raise ValidationError(
          f"--with-page forbids shell-reserved page id {names.name!r}"
      )
  else:
    if args.page_mode is not None:
      raise ValidationError("--page-mode is only valid with --with-page")
    page_mode = None

  default_desc = f"{names.title} plugin for Impromptu."
  description = validate_description(
      args.description if args.description is not None else default_desc
  )
  return ScaffoldOptions(
      names=names,
      flavor=args.flavor,
      lang=lang,
      out_dir=out_dir,
      description=description,
      with_ui=bool(args.with_ui),
      with_skill=bool(args.with_skill),
      dry_run=bool(args.dry_run),
      force=bool(args.force),
      imp_bin=args.imp,
      no_imp_check=bool(args.no_imp_check),
      json_out=bool(args.json),
      contracts=contracts,
      requires_bins=requires_bins,
      require_any_binary=require_any_binary,
      secrets=secrets,
      with_auth_probe=with_auth_probe,
      with_config_schema=bool(args.with_config_schema),
      with_page=with_page,
      page_mode=page_mode,
  )


def run(opts: ScaffoldOptions) -> dict[str, Any]:
  """Executes render, target preflight, staged validation, and install."""
  files = render_scaffold(opts)
  validate_offline(opts, files)

  state, conflicts = _classify_target(opts.out_dir, files)
  if state == "conflict" and not opts.force and not opts.dry_run:
    preview = ", ".join(conflicts[:5])
    more = f" (+{len(conflicts) - 5} more)" if len(conflicts) > 5 else ""
    raise ValidationError(
        f"refusing to overwrite non-empty target '{opts.out_dir}' "
        f"({preview}{more}); pass --force to overwrite or --dry-run to preview"
    )
  if state == "conflict" and opts.force and not opts.dry_run:
    _preflight_force_collisions(opts.out_dir, files)

  with tempfile.TemporaryDirectory(prefix="imp-create-plugin-") as tmp:
    staged = Path(tmp) / opts.names.name
    staged.mkdir()
    _write_tree(staged, files)
    imp_check = _validate_staged(opts, staged)

  if opts.dry_run:
    status = "dry_run"
  elif state == "identical":
    status = "unchanged"
  else:
    _install_from_stage(opts.out_dir, state, files)
    status = "overwritten" if state == "conflict" else "created"

  return {
      "status": status,
      "name": opts.names.name,
      "snake": opts.names.snake,
      "pascal": opts.names.pascal,
      "crate_name": opts.names.crate_name,
      "bin_name": opts.names.bin_name,
      "flavor": opts.flavor,
      "lang": opts.lang,
      "page_mode": opts.page_mode,
      "out_dir": str(opts.out_dir),
      "target_state": state,
      "conflicts": conflicts,
      "files": [f.rel_path for f in files],
      "offline_check": "passed",
      "imp_check": imp_check,
      "next_steps": _next_steps(opts),
  }


def main(argv: Sequence[str] | None = None) -> int:
  try:
    opts = parse_options(argv)
    result = run(opts)
  except ValidationError as exc:
    print(f"error: {exc}", file=sys.stderr)
    return 1

  if opts.json_out:
    print(json.dumps(result, indent=2))
    return 0

  flavor_label = (
      f"{result['flavor']} ({result['lang']})"
      if result["lang"]
      else result["flavor"]
  )
  print(
      f"[{result['status']}] {result['name']} ({flavor_label}) -> "
      f"{result['out_dir']}"
  )
  for rel in result["files"]:
    print(f"  - {rel}")
  imp_info = result["imp_check"]
  if imp_info["status"] == "passed":
    live_tag = " --live" if imp_info["live"] else ""
    print(
        f"Validation: offline passed; imp plugin check --strict{live_tag}"
        " passed"
    )
  else:
    print(f"Validation: offline passed; imp plugin check {imp_info['reason']}")
  if result["status"] == "dry_run" and result["conflicts"]:
    print(f"Conflicts (untouched): {', '.join(result['conflicts'][:5])}")
  print("Next steps:")
  for step in result["next_steps"]:
    print(f"  {step}")
  return 0


if __name__ == "__main__":
  sys.exit(main())
