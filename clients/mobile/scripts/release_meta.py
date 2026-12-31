#!/usr/bin/env python3
"""Canonical OSS release version sync and mobile change-detection helper.

Pure Python standard library (Python 3.9+ compatible; zero third-party deps).
Shared by OSS export stamping and GitHub Actions mobile workflows so version
lockstep rules and substantive mobile path classification stay in one place.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable
import hashlib
import importlib
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
from typing import Any

tomllib: Any = (
    importlib.import_module("tomllib") if sys.version_info >= (3, 11) else None
)

CARGO_TOML_REL = "Cargo.toml"
MOBILE_RUST_CARGO_REL = "clients/mobile/rust/Cargo.toml"
IOS_XCCONFIG_REL = "clients/mobile/ios/Config/Signing.xcconfig"
IOS_CONSTANTS_REL = "clients/mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
ZONE_A_DISCOVERY_REL = "clients/mobile/src/discovery.ts"
ANDROID_GRADLE_PROPS_REL = "clients/mobile/android/gradle.properties"
ANDROID_GRADLEW_REL = "clients/mobile/android/gradlew"

OPTIONAL_VERSION_SPECS: tuple[tuple[str, str], ...] = (
    (MOBILE_RUST_CARGO_REL, "[workspace.package].version"),
    (IOS_XCCONFIG_REL, "MARKETING_VERSION"),
    (IOS_CONSTANTS_REL, "defaultAppVersion"),
    (ZONE_A_DISCOVERY_REL, "APP_VERSION"),
    (ANDROID_GRADLE_PROPS_REL, "VERSION_NAME"),
)

VERSION_FILES = frozenset(
    {CARGO_TOML_REL, *(rel for rel, _ in OPTIONAL_VERSION_SPECS)}
)

# Native/Zone-A paths shared by both iOS and Android app binaries.
SHARED_MOBILE_PREFIXES = (
    "clients/mobile/src/",
    "clients/mobile/scripts/",
    "clients/mobile/rust/",
)
SHARED_MOBILE_FILES = frozenset({
    "clients/mobile/tsconfig.json",
})
# Embedded Rust library paths compiled into `libimpromptu_mobile.a` (`core`)
# and its opt-in `demo` seeder/runtime verified in `ios.yml`, requiring a full
# iOS TestFlight rebuild + matching OTA bundle. Scoped strictly to `src/`
# (excluding standalone `src/bin/` CLIs and docs/tests) plus explicit crate
# manifests so package metadata, agent configs, and plugin UI assets stay off
# the TestFlight track.
IOS_EMBEDDED_RUST_PREFIXES = (
    "core/src/",
    "packages/insights/src/",
    "state/store/src/",
    "clients/web/src/",
    "clients/web/embedded_assets/src/",
)
IOS_EMBEDDED_RUST_FILES = frozenset({
    "core/Cargo.toml",
    "packages/insights/Cargo.toml",
    "state/store/Cargo.toml",
    "state/store/plugin.toml",
    "clients/web/Cargo.toml",
    "clients/web/embedded_assets/Cargo.toml",
})
# Shared Zone A `@imp/{theme,core,components}` inputs bundled into Android APKs
# (delivered to installed iOS apps via OTA `ui-bundle`, no TestFlight rebuild).
ANDROID_ZONE_A_UI_PREFIXES = (
    "clients/web/theme/",
    "clients/web/components/",
    "clients/web/core/",
)
ANDROID_ZONE_A_UI_FILES = frozenset({
    "clients/web/scripts/build_frontend.sh",
})
IOS_PREFIXES = ("clients/mobile/ios/",)
IOS_FILES = frozenset({".github/workflows/ios.yml"})
ANDROID_PREFIXES = ("clients/mobile/android/",)
ANDROID_FILES = frozenset({
    ".github/workflows/android.yml",
    "clients/mobile/scripts/build_android.sh",
})

# OTA-only workflow/publisher files: stay on the fast `ui-only` track (no
# TestFlight or Android rebuild), while still triggering OTA contract tests.
OTA_CONTRACT_FILES = frozenset({
    ".github/workflows/ui-bundle.yml",
    "clients/mobile/scripts/publish_ota_bundle.sh",
})

# Interpreted Web UI paths (Apple Guideline 2.5.2 allowlist + frontend compiler)
# delivered live to installed iOS builds via atomic OTA `ui-bundle` hot-reload
# with zero TestFlight rebuild when no native/Rust/Zone-A paths changed.
UI_BUNDLE_PREFIXES = (
    "clients/web/theme/",
    "clients/web/components/",
    "clients/web/core/",
    "clients/web/shell/",
    "clients/web/gallery/",
    "clients/web/static/",
    "clients/web/dist/",
    "clients/web/scripts/",
    "clients/web/tools/",
    "clients/web/embedded_assets/src/plugins/",
)
UI_BUNDLE_FILES = frozenset({
    *OTA_CONTRACT_FILES,
    "clients/web/scripts/build_frontend.sh",
})
_UI_ROOT_EXTS = frozenset({
    "css",
    "html",
    "ico",
    "jpeg",
    "jpg",
    "js",
    "json",
    "mjs",
    "png",
    "svg",
    "ts",
    "webmanifest",
    "webp",
    "woff",
    "woff2",
})
_NON_RUNTIME_LEAF_NAMES = frozenset({
    "BUILD",
    "BUILD.bazel",
    "OWNERS",
    "METADATA",
})
_PLUGIN_ID_RE = re.compile(r"^[a-z0-9_-]{1,64}$")
_TEST_FILE_RE = re.compile(
    r"(?:^|.+[._])(?:test|spec)\.[A-Za-z0-9]+$", re.IGNORECASE
)
_SKIP_CI_RE = re.compile(
    r"\[(?:skip ci|ci skip|no ci|skip actions|actions skip)\]"
    r"|skip-checks:\s*true\b",
    re.IGNORECASE,
)
_GIT_REF_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._/-]*$")
_RUST_CACHE_SCOPES = ("ios-lib-deps", "deps", "bundle-tool", "demo-tool")
_OPTIONAL_CARGO_CONFIGS = (
    "rust-toolchain.toml",
    "rust-toolchain",
    ".cargo/config.toml",
    "clients/mobile/rust/.cargo/config.toml",
)
_BUNDLE_TOOL_SRCS = (
    "clients/mobile/rust/src/bundle.rs",
    "clients/mobile/rust/src/lib.rs",
    "clients/mobile/rust/src/bin/imp_mobile_demo.rs",
)
_MAX_OTA_HISTORY_DEPTH = 500

SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
MAX_VERSION_LEN = 18  # Apple CFBundleShortVersionString limit.
MAX_PART_DIGITS = 9  # Matches UIBundleManager.swift parseSemver limit.
_ZERO_SHA_RE = re.compile(r"^0+$")
_TOML_ARRAY_HDR_RE = re.compile(r"^[ \t]*\[\[.*\]\][ \t]*(?:#.*)?$")
_TOML_TABLE_HDR_RE = re.compile(r"^[ \t]*\[([^\[\]]+)\][ \t]*(?:#.*)?$")
_TOML_VERSION_RE = re.compile(
    r"""^([ \t]*version[ \t]*=[ \t]*)(["'])([^"']+)\2([ \t]*(?:#.*)?)$"""
)
_XCCONFIG_VERSION_RE = re.compile(
    r"^([ \t]*MARKETING_VERSION[ \t]*=[ \t]*)([^/\r\n]*?)([ \t]*(?://.*)?)$"
)
_SWIFT_DEFAULT_VERSION_RE = re.compile(
    r'^([ \t]*public static let defaultAppVersion[ \t]*=[ \t]*")'
    r'([^"]*)("[ \t]*(?://.*)?)$'
)
_TS_APP_VERSION_RE = re.compile(
    r"""^([ \t]*export const APP_VERSION[ \t]*=[ \t]*')([^']*)(';[ \t]*(?://.*)?)$"""
)
_GRADLE_VERSION_RE = re.compile(
    r"^([ \t]*VERSION_NAME[ \t]*=[ \t]*)(.*?)([ \t]*)$"
)
_SENTINEL_VERSION = "0.0.0"
_MAX_REPORTED_FILES = 50


class MetadataError(RuntimeError):
  """Raised on invalid version metadata or git inspection failures."""


def parse_semver(raw: str, label: str = "version") -> tuple[int, int, int]:
  """Parse a strict canonical X.Y.Z semver string within mobile bounds."""
  match = SEMVER_RE.fullmatch(raw.strip())
  if not match or raw != raw.strip():
    raise MetadataError(
        f"invalid {label} {raw!r}: expected canonical X.Y.Z semver"
    )
  if any(len(match.group(i)) > MAX_PART_DIGITS for i in (1, 2, 3)):
    raise MetadataError(
        f"invalid {label} {raw!r}: each component must be <= "
        f"{MAX_PART_DIGITS} digits"
    )
  if len(raw) > MAX_VERSION_LEN:
    raise MetadataError(
        f"invalid {label} {raw!r}: exceeds {MAX_VERSION_LEN}-char "
        "CFBundleShortVersionString limit"
    )
  return (int(match.group(1)), int(match.group(2)), int(match.group(3)))


def format_semver(parts: tuple[int, int, int]) -> str:
  return f"{parts[0]}.{parts[1]}.{parts[2]}"


def compute_next_version(source: str, base: str | None) -> str:
  """Advance X.Y.Z past base, preserving an explicit higher source."""
  src_t = parse_semver(source, "source version")
  if base is None:
    return format_semver(src_t)
  base_t = parse_semver(base, "base version")
  if src_t > base_t:
    return format_semver(src_t)
  candidate = format_semver((base_t[0], base_t[1], base_t[2] + 1))
  return format_semver(parse_semver(candidate, "next version"))


def _split_eol(line: str) -> tuple[str, str]:
  if line.endswith("\r\n"):
    return line[:-2], "\r\n"
  if line.endswith("\n"):
    return line[:-1], "\n"
  return line, ""


def _parse_or_replace_cargo(
    text: str, new_version: str | None, rel: str = CARGO_TOML_REL
) -> tuple[str, str]:
  """Read (and optionally replace) a Cargo [workspace.package].version."""
  if new_version is not None:
    parse_semver(new_version, "replacement version")
  lines = text.splitlines(keepends=True)
  in_ws_pkg = False
  found: list[str] = []
  out: list[str] = []
  for raw in lines:
    body, eol = _split_eol(raw)
    if _TOML_ARRAY_HDR_RE.match(body):
      in_ws_pkg = False
      out.append(raw)
      continue
    hdr = _TOML_TABLE_HDR_RE.match(body)
    if hdr:
      sec = re.sub(r"[ \t]*\.[ \t]*", ".", hdr.group(1).strip())
      in_ws_pkg = sec == "workspace.package"
      out.append(raw)
      continue
    if in_ws_pkg:
      m = _TOML_VERSION_RE.match(body)
      if m:
        val = m.group(3)
        parse_semver(val, f"{rel} [workspace.package].version")
        found.append(val)
        if new_version is not None:
          out.append(
              f"{m.group(1)}{m.group(2)}{new_version}"
              f"{m.group(2)}{m.group(4)}{eol}"
          )
          continue
    out.append(raw)
  if len(found) != 1:
    raise MetadataError(
        f"{rel}: expected exactly 1 [workspace.package].version "
        f"entry, found {len(found)}"
    )
  updated = "".join(out)
  if tomllib is not None:
    try:
      parsed = tomllib.loads(updated)
    except Exception as exc:
      raise MetadataError(f"{rel}: invalid TOML: {exc}") from exc
    ws_pkg = (parsed.get("workspace") or {}).get("package") or {}
    expected = new_version if new_version is not None else found[0]
    if ws_pkg.get("version") != expected:
      raise MetadataError(
          f"{rel}: parsed [workspace.package].version "
          f"{ws_pkg.get('version')!r} != {expected!r}"
      )
  return found[0], updated


def _parse_or_replace_kv(
    text: str,
    rel: str,
    key: str,
    pattern: re.Pattern[str],
    comment_prefixes: tuple[str, ...],
    new_version: str | None,
) -> tuple[str, str]:
  """Read (and optionally replace) a single key-value version entry."""
  if new_version is not None:
    parse_semver(new_version, "replacement version")
  found: list[str] = []
  out: list[str] = []
  for raw in text.splitlines(keepends=True):
    body, eol = _split_eol(raw)
    stripped = body.lstrip(" \t")
    if stripped.startswith(comment_prefixes):
      out.append(raw)
      continue
    m = pattern.match(body)
    if m:
      val = m.group(2)
      parse_semver(val, f"{rel} {key}")
      found.append(val)
      if new_version is not None:
        out.append(f"{m.group(1)}{new_version}{m.group(3)}{eol}")
        continue
    out.append(raw)
  if len(found) != 1:
    raise MetadataError(
        f"{rel}: expected exactly 1 {key} entry, found {len(found)}"
    )
  return found[0], "".join(out)


def parse_or_replace_version_file(
    rel: str, text: str, new_version: str | None = None
) -> tuple[str, str]:
  """Read (and optionally replace) the canonical version in a managed file."""
  if rel in (CARGO_TOML_REL, MOBILE_RUST_CARGO_REL):
    return _parse_or_replace_cargo(text, new_version, rel)
  if rel == IOS_XCCONFIG_REL:
    return _parse_or_replace_kv(
        text,
        rel,
        "MARKETING_VERSION",
        _XCCONFIG_VERSION_RE,
        ("//",),
        new_version,
    )
  if rel == IOS_CONSTANTS_REL:
    return _parse_or_replace_kv(
        text,
        rel,
        "defaultAppVersion",
        _SWIFT_DEFAULT_VERSION_RE,
        ("//",),
        new_version,
    )
  if rel == ZONE_A_DISCOVERY_REL:
    return _parse_or_replace_kv(
        text,
        rel,
        "APP_VERSION",
        _TS_APP_VERSION_RE,
        ("//",),
        new_version,
    )
  if rel == ANDROID_GRADLE_PROPS_REL:
    return _parse_or_replace_kv(
        text, rel, "VERSION_NAME", _GRADLE_VERSION_RE, ("#", "!"), new_version
    )
  raise MetadataError(f"unsupported version file: {rel}")


def _read_text(path: pathlib.Path, rel: str) -> str:
  if not path.is_file():
    raise MetadataError(f"missing required file: {rel}")
  try:
    return path.read_bytes().decode("utf-8")
  except UnicodeDecodeError as exc:
    raise MetadataError(f"{rel}: invalid UTF-8: {exc}") from exc


def _normalize_rel_path(rel: str) -> str | None:
  clean = rel.strip()
  while clean.startswith("./"):
    clean = clean[2:]
  if not clean or clean.startswith("/") or "\\" in clean or "\0" in clean:
    return None
  if any(seg in ("", ".", "..") for seg in clean.split("/")):
    return None
  return clean


def _is_doc_or_meta_leaf(leaf: str) -> bool:
  return leaf.lower().endswith(".md") or leaf in _NON_RUNTIME_LEAF_NAMES


def _is_doc_or_test_subpath(sub_segs: list[str]) -> bool:
  if not sub_segs:
    return True
  leaf = sub_segs[-1]
  if _is_doc_or_meta_leaf(leaf):
    return True
  if any(seg in ("tests", "verifiers", "skills") for seg in sub_segs):
    return True
  return _TEST_FILE_RE.fullmatch(leaf) is not None


def _is_ios_embedded_rust_path(clean: str) -> bool:
  """Return whether `clean` modifies the embedded iOS Store/UI Rust runtime."""
  if clean in IOS_EMBEDDED_RUST_FILES:
    return True
  for prefix in IOS_EMBEDDED_RUST_PREFIXES:
    if clean.startswith(prefix):
      rest = clean[len(prefix) :].split("/")
      # Standalone CLI binaries are never linked into the mobile lib or demo.
      if rest[0] == "bin":
        return False
      # Per-plugin `include_bytes!` fallback packs track OTA UI assets; keep
      # `plugins/mod.rs` and `lib.rs` native so pack-registry API changes gate.
      if (
          prefix == "clients/web/embedded_assets/src/"
          and rest[0] == "plugins"
          and rest != ["plugins", "mod.rs"]
      ):
        return False
      return not _is_doc_or_test_subpath(rest)
  return False


def _is_ui_only_path(clean: str) -> bool:
  """Return whether `clean` touches interpreted OTA UI bundle inputs."""
  if clean in UI_BUNDLE_FILES:
    return True
  if clean.startswith(UI_BUNDLE_PREFIXES):
    sub = clean.split("/")[2:]
    return not _is_doc_or_test_subpath(sub)
  segs = clean.split("/")
  if len(segs) == 3 and segs[0] == "clients" and segs[1] == "web":
    leaf = segs[2]
    if _TEST_FILE_RE.fullmatch(leaf) or "." not in leaf:
      return False
    return leaf.rsplit(".", 1)[1].lower() in _UI_ROOT_EXTS
  if len(segs) >= 3 and segs[0] == "agent" and segs[1] in ("ui", "assets"):
    return not _is_doc_or_test_subpath(segs[2:])
  if segs == ["agent", "plugin.toml"]:
    return True
  if (
      len(segs) >= 4
      and segs[0] == "packages"
      and _PLUGIN_ID_RE.fullmatch(segs[1])
      and segs[2] in ("ui", "assets")
  ):
    return not _is_doc_or_test_subpath(segs[3:])
  if (
      len(segs) == 3
      and segs[0] == "packages"
      and _PLUGIN_ID_RE.fullmatch(segs[1])
      and segs[2] == "plugin.toml"
  ):
    return True
  return False


def _is_android_zone_a_ui_path(clean: str) -> bool:
  """Return whether `clean` touches Zone A frontend inputs bundled into Android."""
  if clean in ANDROID_ZONE_A_UI_FILES:
    return True
  if clean.startswith(ANDROID_ZONE_A_UI_PREFIXES):
    return not _is_doc_or_test_subpath(clean.split("/")[1:])
  return False


def classify_path_detail(rel: str) -> tuple[bool, bool, bool]:
  """Return (touches_ios, touches_android, touches_ui_bundle) for `rel`."""
  clean = _normalize_rel_path(rel)
  if clean is None:
    return (False, False, False)
  if clean in ANDROID_FILES:
    return (False, True, False)
  if clean in OTA_CONTRACT_FILES:
    return (False, False, True)
  segs = clean.split("/")
  if clean.startswith("clients/mobile/") and _is_doc_or_meta_leaf(segs[-1]):
    return (False, False, False)
  if clean.startswith("clients/mobile/scripts/") and _is_doc_or_test_subpath(segs[3:]):
    return (False, False, False)
  shared = (
      clean.startswith(SHARED_MOBILE_PREFIXES) or clean in SHARED_MOBILE_FILES
  )
  ios = (
      shared
      or clean.startswith(IOS_PREFIXES)
      or clean in IOS_FILES
      or _is_ios_embedded_rust_path(clean)
  )
  android = (
      shared
      or clean.startswith(ANDROID_PREFIXES)
      or _is_android_zone_a_ui_path(clean)
  )
  ui_bundle = ios or _is_ui_only_path(clean)
  return (ios, android, ui_bundle)


def classify_path(rel: str) -> tuple[bool, bool]:
  """Return (touches_ios, touches_android) for a repo-relative POSIX path."""
  ios, android, _ = classify_path_detail(rel)
  return (ios, android)


def classify_paths_detail(
    paths: Iterable[str],
) -> tuple[list[str], list[str], list[str], list[str], str]:
  """Return (targets, matched_ios, matched_android, matched_ui, delivery)."""
  matched_ios: list[str] = []
  matched_android: list[str] = []
  matched_ui: list[str] = []
  for rel in sorted(set(paths)):
    ios, android, ui_bundle = classify_path_detail(rel)
    if ios:
      matched_ios.append(rel)
    if android:
      matched_android.append(rel)
    if ui_bundle:
      matched_ui.append(rel)
  targets: list[str] = []
  if matched_android:
    targets.append("android")
  if matched_ios:
    targets.append("ios")
  if matched_ios:
    delivery = "native-ios"
  elif matched_ui:
    delivery = "ui-only"
  else:
    delivery = "none"
  return (targets, matched_ios, matched_android, matched_ui, delivery)


def classify_paths(
    paths: Iterable[str],
) -> tuple[list[str], list[str], list[str]]:
  """Return (sorted_targets, matched_ios, matched_android)."""
  targets, matched_ios, matched_android, _, _ = classify_paths_detail(paths)
  return (targets, matched_ios, matched_android)


def _run_git(
    root: pathlib.Path,
    args: list[str],
    *,
    index_file: pathlib.Path | None = None,
    check: bool = True,
) -> subprocess.CompletedProcess[bytes]:
  """Run a git command in root with an optional temporary index file."""
  env = os.environ.copy()
  if index_file is not None:
    env["GIT_INDEX_FILE"] = str(index_file)
  proc = subprocess.run(
      ["git", "-C", str(root), *args],
      env=env,
      stdout=subprocess.PIPE,
      stderr=subprocess.PIPE,
      check=False,
  )
  if check and proc.returncode != 0:
    err = proc.stderr.decode("utf-8", errors="replace").strip()
    raise MetadataError(
        f"git {' '.join(args)} failed (rc={proc.returncode}): {err}"
    )
  return proc


def _resolve_rev(
    root: pathlib.Path, rev: str, kind: str = "commit"
) -> str | None:
  """Resolve a git revision to an object SHA of the requested kind."""
  if not rev or rev.startswith("-"):
    return None
  proc = _run_git(
      root,
      ["rev-parse", "--verify", "--quiet", f"{rev}^{{{kind}}}"],
      check=False,
  )
  if proc.returncode != 0:
    return None
  return proc.stdout.decode("ascii", errors="strict").strip() or None


def _read_git_blob(root: pathlib.Path, spec: str) -> bytes | None:
  proc = _run_git(root, ["cat-file", "-e", spec], check=False)
  if proc.returncode != 0:
    return None
  return _run_git(root, ["cat-file", "blob", spec]).stdout


def _read_tree_cargo_version(
    root: pathlib.Path, tree_or_commit: str
) -> str | None:
  """Read Cargo.toml [workspace.package].version from a git tree or commit."""
  raw = _read_git_blob(root, f"{tree_or_commit}:{CARGO_TOML_REL}")
  if raw is None:
    return None
  try:
    text = raw.decode("utf-8")
  except UnicodeDecodeError as exc:
    raise MetadataError(
        f"{tree_or_commit}:{CARGO_TOML_REL}: invalid UTF-8: {exc}"
    ) from exc
  ver, _ = parse_or_replace_version_file(CARGO_TOML_REL, text)
  return ver


def _is_version_only_change(
    root: pathlib.Path,
    rel: str,
    old_mode: str,
    new_mode: str,
    old_sha: str,
    new_sha: str,
    status: str,
    *,
    require_lockstep_version: str | None = None,
    require_lockstep: bool = False,
) -> bool:
  """Return whether a diff entry changes only a managed version field."""
  if status != "M" or old_mode != new_mode or rel not in VERSION_FILES:
    return False
  if old_mode not in ("100644", "100755"):
    return False
  if require_lockstep and require_lockstep_version is None:
    return False
  old_raw = _read_git_blob(root, old_sha)
  new_raw = _read_git_blob(root, new_sha)
  if old_raw is None or new_raw is None:
    return False
  try:
    old_text = old_raw.decode("utf-8")
    new_text = new_raw.decode("utf-8")
    _, old_norm = parse_or_replace_version_file(
        rel, old_text, _SENTINEL_VERSION
    )
    new_ver, new_norm = parse_or_replace_version_file(
        rel, new_text, _SENTINEL_VERSION
    )
  except (UnicodeDecodeError, MetadataError):
    return False
  if require_lockstep and new_ver != require_lockstep_version:
    return False
  return old_norm == new_norm


def diff_trees_substantive(
    root: pathlib.Path,
    before_tree: str,
    after_tree: str,
    *,
    require_lockstep: bool = False,
) -> tuple[list[str], list[str]]:
  """Return (substantive_files, version_only_files) between two git trees."""
  lockstep_ver: str | None = None
  if require_lockstep:
    try:
      lockstep_ver = _read_tree_cargo_version(root, after_tree)
    except MetadataError:
      lockstep_ver = None
  raw = _run_git(
      root,
      [
          "diff-tree",
          "-r",
          "--no-renames",
          "--raw",
          "-z",
          before_tree,
          after_tree,
      ],
  ).stdout
  if not raw:
    return ([], [])
  tokens = raw.split(b"\0")
  substantive: list[str] = []
  version_only: list[str] = []
  idx = 0
  while idx < len(tokens):
    meta_b = tokens[idx]
    if not meta_b:
      idx += 1
      continue
    if idx + 1 >= len(tokens):
      raise MetadataError("truncated git diff-tree -z output")
    meta = meta_b.decode("ascii", errors="strict")
    if not meta.startswith(":"):
      raise MetadataError(f"unexpected git diff-tree record: {meta!r}")
    parts = meta[1:].split(" ")
    if len(parts) != 5:
      raise MetadataError(f"malformed git diff-tree record: {meta!r}")
    old_mode, new_mode, old_sha, new_sha, status = parts
    rel = tokens[idx + 1].decode("utf-8", errors="surrogateescape")
    idx += 2
    if _is_version_only_change(
        root,
        rel,
        old_mode,
        new_mode,
        old_sha,
        new_sha,
        status,
        require_lockstep_version=lockstep_ver,
        require_lockstep=require_lockstep,
    ):
      version_only.append(rel)
    else:
      substantive.append(rel)
  return (sorted(substantive), sorted(version_only))


def _list_tree_files(root: pathlib.Path, tree: str) -> list[str]:
  raw = _run_git(root, ["ls-tree", "-r", "--name-only", "-z", tree]).stdout
  return sorted(
      tok.decode("utf-8", errors="surrogateescape")
      for tok in raw.split(b"\0")
      if tok
  )


def _write_fresh_tree(root: pathlib.Path, index_file: pathlib.Path) -> str:
  if index_file.exists():
    index_file.unlink()
  _run_git(root, ["add", "-A"], index_file=index_file)
  return (
      _run_git(root, ["write-tree"], index_file=index_file)
      .stdout.decode("ascii", errors="strict")
      .strip()
  )


def _write_json(path: pathlib.Path, payload: dict[str, object]) -> None:
  path.parent.mkdir(parents=True, exist_ok=True)
  path.write_text(
      json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8"
  )


def _tmp_base() -> str:
  base = (
      os.environ.get("SWARM_TMP_ROOT")
      or os.environ.get("TEST_TMPDIR")
      or os.environ.get("TMPDIR")
      or tempfile.gettempdir()
  )
  os.makedirs(base, exist_ok=True)
  return base


def cmd_read_version(args: argparse.Namespace) -> int:
  """Print the validated lockstep X.Y.Z version for the requested source."""
  root = pathlib.Path(args.root).resolve()
  cargo_ver, _ = parse_or_replace_version_file(
      CARGO_TOML_REL, _read_text(root / CARGO_TOML_REL, CARGO_TOML_REL)
  )
  if args.source == "cargo":
    print(cargo_ver)
    return 0
  if args.source == "ios":
    ios_ver, _ = parse_or_replace_version_file(
        IOS_XCCONFIG_REL, _read_text(root / IOS_XCCONFIG_REL, IOS_XCCONFIG_REL)
    )
    if ios_ver != cargo_ver:
      raise MetadataError(
          f"{IOS_XCCONFIG_REL} MARKETING_VERSION ({ios_ver}) != "
          f"{CARGO_TOML_REL} [workspace.package].version ({cargo_ver})"
      )
    print(ios_ver)
    return 0
  gradle_path = root / ANDROID_GRADLE_PROPS_REL
  if gradle_path.is_file():
    android_ver, _ = parse_or_replace_version_file(
        ANDROID_GRADLE_PROPS_REL,
        _read_text(gradle_path, ANDROID_GRADLE_PROPS_REL),
    )
    if android_ver != cargo_ver:
      raise MetadataError(
          f"{ANDROID_GRADLE_PROPS_REL} VERSION_NAME ({android_ver}) != "
          f"{CARGO_TOML_REL} [workspace.package].version ({cargo_ver})"
      )
    print(android_ver)
    return 0
  print(cargo_ver)
  return 0


def cmd_check_sync(args: argparse.Namespace) -> int:
  """Verify that present mobile version files match Cargo.toml."""
  root = pathlib.Path(args.root).resolve()
  cargo_ver, _ = parse_or_replace_version_file(
      CARGO_TOML_REL, _read_text(root / CARGO_TOML_REL, CARGO_TOML_REL)
  )
  mismatches: list[str] = []
  for rel, key in OPTIONAL_VERSION_SPECS:
    p = root / rel
    if not p.is_file():
      continue
    ver, _ = parse_or_replace_version_file(rel, _read_text(p, rel))
    if ver != cargo_ver:
      mismatches.append(
          f"{rel} {key} ({ver}) != {CARGO_TOML_REL} "
          f"[workspace.package].version ({cargo_ver})"
      )
  if mismatches:
    raise MetadataError("; ".join(mismatches))
  print(cargo_ver)
  return 0


def cmd_next_version(args: argparse.Namespace) -> int:
  base = args.base if args.base else None
  print(compute_next_version(args.source, base))
  return 0


def _stamp_files(root: pathlib.Path, version: str) -> list[str]:
  """Stamp `version` across `Cargo.toml` and present mobile version files."""
  stamped: list[str] = []
  managed = (CARGO_TOML_REL, *(rel for rel, _ in OPTIONAL_VERSION_SPECS))
  for rel in managed:
    path = root / rel
    if rel != CARGO_TOML_REL and not path.is_file():
      continue
    orig = _read_text(path, rel)
    _, updated = parse_or_replace_version_file(rel, orig, version)
    if updated != orig:
      path.write_bytes(updated.encode("utf-8"))
    stamped.append(rel)
  return stamped


def _first_parent_commit(root: pathlib.Path, commit: str) -> str | None:
  """Return `commit`'s first parent SHA, or None for a root/shallow boundary."""
  proc = _run_git(
      root, ["rev-list", "--parents", "-n", "1", commit], check=False
  )
  if proc.returncode != 0:
    return None
  parts = proc.stdout.decode("ascii", errors="strict").strip().split()
  if len(parts) < 2:
    return None
  return parts[1]


def compute_ota_min_app_version(
    root: pathlib.Path,
    after_commit: str,
    *,
    max_depth: int = _MAX_OTA_HISTORY_DEPTH,
) -> str | None:
  """Compute the minimum compatible iOS app semver for an OTA `ui-bundle`.

  Walks first-parent git history from `after_commit` to find the most recent
  commit with substantive native-iOS changes and returns its lockstep
  `Cargo.toml` version (clamped <= `after_commit`'s version). Thus `ui-only`
  pushes that monotonically bump the patch version remain loadable by the
  already-installed TestFlight build without a native rebuild, while any
  native/Rust/store/UI-backend commit advances `min_app_version` fail-closed.

  Args:
    root: Git repository root directory.
    after_commit: Target git commit SHA or revision to evaluate.
    max_depth: Maximum first-parent commits to walk before falling back.

  Returns:
    The minimum compatible `X.Y.Z` app version string, or `None` if
    `after_commit` does not contain a valid `Cargo.toml` version.
  """
  current_ver = _read_tree_cargo_version(root, after_commit)
  if current_ver is None:
    return None
  cur = after_commit
  candidate: str | None = None
  for _ in range(max(1, max_depth)):
    cur_tree = _resolve_rev(root, cur, "tree")
    if cur_tree is None:
      break
    cur_ver = _read_tree_cargo_version(root, cur)
    parent = _first_parent_commit(root, cur)
    if parent is None:
      root_files = _list_tree_files(root, cur_tree)
      _, root_ios, _ = classify_paths(root_files)
      if root_ios and cur_ver is not None:
        candidate = cur_ver
      break
    parent_tree = _resolve_rev(root, parent, "tree")
    if parent_tree is None:
      break
    substantive, _ = diff_trees_substantive(
        root, parent_tree, cur_tree, require_lockstep=True
    )
    _, step_ios, _ = classify_paths(substantive)
    if step_ios:
      candidate = cur_ver if cur_ver is not None else current_ver
      break
    cur = parent
  if candidate is None:
    return current_ver
  if parse_semver(candidate) > parse_semver(current_ver):
    return current_ver
  return candidate


def cmd_ota_min_version(args: argparse.Namespace) -> int:
  """Print the computed OTA `min_app_version` for `--rev` (default: HEAD)."""
  root = pathlib.Path(args.root).resolve()
  commit = _resolve_rev(root, args.rev, "commit")
  if commit is None:
    raise MetadataError(f"cannot resolve --rev commit: {args.rev!r}")
  ver = compute_ota_min_app_version(root, commit)
  if ver is None:
    raise MetadataError(
        f"missing {CARGO_TOML_REL} [workspace.package].version at {args.rev}"
    )
  print(ver)
  return 0


def cmd_stamp_export(args: argparse.Namespace) -> int:
  """Stamp the next monotonic version, or restore base on zero diff."""
  root = pathlib.Path(args.root).resolve()
  if not (root / ".git").exists():
    raise MetadataError(f"--root is not a git repository: {root}")
  explicit_ver: str | None = args.version if args.version else None
  explicit_t = (
      parse_semver(explicit_ver, "--version")
      if explicit_ver is not None
      else None
  )
  source_ver, _ = parse_or_replace_version_file(
      CARGO_TOML_REL, _read_text(root / CARGO_TOML_REL, CARGO_TOML_REL)
  )
  for rel, _ in OPTIONAL_VERSION_SPECS:
    p = root / rel
    if p.is_file():
      parse_or_replace_version_file(rel, _read_text(p, rel))

  tmp_dir: tempfile.TemporaryDirectory[str] | None = None
  try:
    if args.index_file:
      index_file = pathlib.Path(args.index_file).resolve()
    else:
      tmp_dir = tempfile.TemporaryDirectory(
          prefix="imp_release_idx_", dir=_tmp_base()
      )
      index_file = pathlib.Path(tmp_dir.name) / "export.index"

    raw_tree = _write_fresh_tree(root, index_file)
    base_commit = (
        _resolve_rev(root, args.base_ref, "commit") if args.base_ref else None
    )
    base_tree = _resolve_rev(root, base_commit, "tree") if base_commit else None
    base_ver = _read_tree_cargo_version(root, base_tree) if base_tree else None

    if base_tree is not None:
      substantive, version_only = diff_trees_substantive(
          root, base_tree, raw_tree, require_lockstep=False
      )
      base_t = (
          parse_semver(base_ver, "base version")
          if base_ver is not None
          else None
      )
      if explicit_t is not None and base_t is not None and explicit_t < base_t:
        raise MetadataError(
            f"refusing to stamp version {explicit_ver} behind base version "
            f"{base_ver}"
        )
      if explicit_t is not None:
        # With an externally derived unified version, zero-diff exports stay
        # noop unless major.minor was manually bumped (so unexported commits
        # do not churn OSS releases, while X.Y.0 bumps always publish).
        is_noop = (
            not substantive
            and base_t is not None
            and explicit_t[:2] <= base_t[:2]
        )
      else:
        is_noop = (
            not substantive
            and base_t is not None
            and parse_semver(source_ver) <= base_t
        )
      if is_noop:
        for rel in version_only:
          blob = _read_git_blob(root, f"{base_tree}:{rel}")
          if blob is None:
            raise MetadataError(f"missing base blob {base_tree}:{rel}")
          (root / rel).write_bytes(blob)
        tree_sha = (
            _write_fresh_tree(root, index_file) if version_only else raw_tree
        )
        if tree_sha != base_tree:
          raise MetadataError(
              f"restored tree {tree_sha} != base tree {base_tree}"
          )
        payload: dict[str, object] = {
            "action": "noop",
            "base_version": base_ver,
            "ios_delivery": "none",
            "matched_mobile_files": [],
            "mobile_targets": [],
            "source_version": source_ver,
            "stamped_files": [],
            "substantive_file_count": 0,
            "tree_sha": tree_sha,
            "ui_bundle_touched": False,
            "version": base_ver,
        }
      else:
        if explicit_ver is not None and explicit_t is not None:
          if base_t is not None and explicit_t <= base_t:
            raise MetadataError(
                f"refusing non-monotonic stamp version {explicit_ver} for "
                f"changed export (base version is {base_ver})"
            )
          next_ver = explicit_ver
          if base_t is None:
            action = "bootstrap"
          elif explicit_t[:2] > base_t[:2]:
            action = "preserve"
          else:
            action = "bump"
        else:
          next_ver = compute_next_version(source_ver, base_ver)
          if base_ver is None:
            action = "bootstrap"
          elif parse_semver(source_ver) > parse_semver(base_ver):
            action = "preserve"
          else:
            action = "bump"
        stamped = _stamp_files(root, next_ver)
        tree_sha = _write_fresh_tree(root, index_file)
        targets, m_ios, m_android, m_ui, ios_delivery = classify_paths_detail(
            substantive
        )
        matched = sorted(set(m_ios) | set(m_android))
        payload = {
            "action": action,
            "base_version": base_ver,
            "ios_delivery": ios_delivery,
            "matched_mobile_files": matched[:_MAX_REPORTED_FILES],
            "mobile_targets": targets,
            "source_version": source_ver,
            "stamped_files": stamped,
            "substantive_file_count": len(substantive),
            "tree_sha": tree_sha,
            "ui_bundle_touched": bool(m_ui),
            "version": next_ver,
        }
    else:
      init_ver = explicit_ver if explicit_ver is not None else source_ver
      stamped = _stamp_files(root, init_ver)
      tree_sha = _write_fresh_tree(root, index_file)
      all_files = _list_tree_files(root, tree_sha)
      targets, m_ios, m_android, m_ui, ios_delivery = classify_paths_detail(
          all_files
      )
      matched = sorted(set(m_ios) | set(m_android))
      payload = {
          "action": "bootstrap",
          "base_version": None,
          "ios_delivery": ios_delivery,
          "matched_mobile_files": matched[:_MAX_REPORTED_FILES],
          "mobile_targets": targets,
          "source_version": source_ver,
          "stamped_files": stamped,
          "substantive_file_count": len(all_files),
          "tree_sha": tree_sha,
          "ui_bundle_touched": bool(m_ui),
          "version": init_ver,
      }
  finally:
    if tmp_dir is not None:
      tmp_dir.cleanup()

  if args.json_out:
    _write_json(pathlib.Path(args.json_out), payload)
  print(json.dumps(payload, sort_keys=True))
  return 0


_HEX_SHA_RE = re.compile(r"^[0-9a-fA-F]{40,64}$")


def _try_fetch_ref(
    root: pathlib.Path, remote: str, refspec: str, *, depth: int = 1
) -> bool:
  """Best-effort shallow fetch of a remote ref or commit SHA."""
  if depth < 1 or not _GIT_REF_RE.fullmatch(remote):
    return False
  if not _GIT_REF_RE.fullmatch(refspec):
    return False
  env = os.environ.copy()
  env["GIT_TERMINAL_PROMPT"] = "0"
  tmp_dir: tempfile.TemporaryDirectory[str] | None = None
  try:
    if env.get("GH_TOKEN"):
      tmp_dir = tempfile.TemporaryDirectory(
          prefix="imp_git_askpass_", dir=_tmp_base()
      )
      os.chmod(tmp_dir.name, 0o700)
      askpass = pathlib.Path(tmp_dir.name) / "askpass.sh"
      askpass.write_text(
          "#!/bin/sh\n"
          'case "$1" in\n'
          "  *sername*) printf '%s\\n' 'x-access-token' ;;\n"
          "  *) printf '%s\\n' \"${GH_TOKEN}\" ;;\n"
          "esac\n",
          encoding="utf-8",
      )
      os.chmod(askpass, 0o700)
      env["GIT_ASKPASS"] = str(askpass)
    proc = subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "fetch",
            "--no-tags",
            f"--depth={depth}",
            remote,
            refspec,
        ],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=30,
        check=False,
    )
    return proc.returncode == 0
  except (OSError, subprocess.SubprocessError):
    return False
  finally:
    if tmp_dir is not None:
      tmp_dir.cleanup()


def _try_fetch_commit(root: pathlib.Path, sha: str) -> None:
  """Best-effort shallow fetch of a missing commit (e.g. force-push)."""
  if not _HEX_SHA_RE.fullmatch(sha):
    return
  _try_fetch_ref(root, "origin", sha, depth=1)


def cmd_detect_changes(args: argparse.Namespace) -> int:
  """Classify substantive iOS and Android changes between git commits."""
  root = pathlib.Path(args.root).resolve()
  after_commit = _resolve_rev(root, args.after, "commit")
  if after_commit is None:
    raise MetadataError(f"cannot resolve --after commit: {args.after!r}")
  after_tree = _resolve_rev(root, after_commit, "tree")
  if after_tree is None:
    raise MetadataError(f"cannot resolve tree for --after: {after_commit}")

  forced_raw = (args.forced or "false").strip().lower()
  if forced_raw not in ("true", "false"):
    raise MetadataError(f"invalid --forced boolean: {args.forced!r}")
  forced = forced_raw == "true"

  before_raw = (args.before or "").strip()
  is_zero_or_empty = (
      not before_raw or _ZERO_SHA_RE.fullmatch(before_raw) is not None
  )
  before_commit = (
      None if is_zero_or_empty else _resolve_rev(root, before_raw, "commit")
  )
  if (
      before_commit is None
      and not is_zero_or_empty
      and args.fetch_missing_before
  ):
    _try_fetch_commit(root, before_raw)
    before_commit = _resolve_rev(root, before_raw, "commit")

  version_only: list[str] = []
  if before_commit is not None:
    if before_commit == after_commit:
      mode = "empty"
      substantive = []
    else:
      before_tree = _resolve_rev(root, before_commit, "tree")
      if before_tree is None:
        raise MetadataError(
            f"cannot resolve tree for --before: {before_commit}"
        )
      mode = "force-range" if forced else "range"
      substantive, version_only = diff_trees_substantive(
          root, before_tree, after_tree, require_lockstep=True
      )
  else:
    if is_zero_or_empty:
      mode = "fallback-zero-sha"
    elif forced:
      mode = "fallback-force-push"
    else:
      mode = "fallback-missing-before"
    substantive = _list_tree_files(root, after_tree)

  targets, m_ios, m_android, m_ui, ios_delivery = classify_paths_detail(
      substantive
  )
  ios_touched = "ios" in targets
  android_touched = "android" in targets
  ui_bundle_touched = bool(m_ui)
  ota_contract_touched = ios_touched or any(
      rel in OTA_CONTRACT_FILES or rel.startswith("clients/mobile/tests/")
      for rel in substantive
  )
  has_gradlew = (root / ANDROID_GRADLEW_REL).is_file()
  matched = sorted(set(m_ios) | set(m_android))
  after_ver = _read_tree_cargo_version(root, after_tree)
  if ios_touched or mode.startswith("fallback-"):
    ota_min_ver = after_ver
  else:
    ota_min_ver = compute_ota_min_app_version(root, after_commit)
  payload: dict[str, object] = {
      "after": after_commit,
      "android_touched": android_touched,
      "before": before_commit,
      "has_gradlew": has_gradlew,
      "ignored_version_only_files": version_only,
      "ios_delivery": ios_delivery,
      "ios_touched": ios_touched,
      "matched_android": m_android[:_MAX_REPORTED_FILES],
      "matched_android_count": len(m_android),
      "matched_count": len(matched),
      "matched_ios": m_ios[:_MAX_REPORTED_FILES],
      "matched_ios_count": len(m_ios),
      "matched_ui_bundle": m_ui[:_MAX_REPORTED_FILES],
      "matched_ui_bundle_count": len(m_ui),
      "mobile_targets": targets,
      "mode": mode,
      "ota_contract_touched": ota_contract_touched,
      "ota_min_app_version": ota_min_ver,
      "ui_bundle_touched": ui_bundle_touched,
  }
  if args.github_output:
    out_path = pathlib.Path(args.github_output)
    with out_path.open("a", encoding="utf-8") as fh:
      fh.write(f"ios_touched={'true' if ios_touched else 'false'}\n")
      fh.write(f"android_touched={'true' if android_touched else 'false'}\n")
      fh.write(
          f"ui_bundle_touched={'true' if ui_bundle_touched else 'false'}\n"
      )
      fh.write(
          "ota_contract_touched="
          f"{'true' if ota_contract_touched else 'false'}\n"
      )
      fh.write(f"ios_delivery={ios_delivery}\n")
      fh.write(f"ota_min_app_version={ota_min_ver or ''}\n")
      fh.write(f"mobile_targets={','.join(targets)}\n")
      fh.write(f"mode={mode}\n")
      fh.write(f"has_gradlew={'true' if has_gradlew else 'false'}\n")
      fh.write(f"matched_count={len(matched)}\n")
      fh.write(f"matched_ui_bundle_count={len(m_ui)}\n")
  print(json.dumps(payload, sort_keys=True))
  return 0


def _emit_superseded(
    args: argparse.Namespace,
    *,
    superseded: bool,
    reason: str,
    sha: str | None,
    head_sha: str | None,
    matched_ios_count: int = 0,
) -> int:
  """Write and print the `check-superseded` result payload."""
  payload: dict[str, object] = {
      "head_sha": head_sha,
      "matched_ios_count": matched_ios_count,
      "reason": reason,
      "sha": sha,
      "superseded": superseded,
  }
  if args.github_output:
    out_path = pathlib.Path(args.github_output)
    with out_path.open("a", encoding="utf-8") as fh:
      fh.write(f"superseded={'true' if superseded else 'false'}\n")
      fh.write(f"reason={reason}\n")
      fh.write(f"head_sha={head_sha or ''}\n")
  print(json.dumps(payload, sort_keys=True))
  return 0


def cmd_check_superseded(args: argparse.Namespace) -> int:
  """Return whether a newer descendant commit supersedes this iOS `main` run.

  Fails open (`superseded=false`, exit 0) on fetch errors, non-ancestor refs,
  skip-CI commit markers, or missing git objects so the latest native iOS push
  is never dropped. Follow-up `ui-only` or non-mobile commits also return
  `superseded=false` because they do not schedule a replacement TestFlight run.

  Args:
    args: Parsed CLI arguments for `check-superseded`.

  Returns:
    Process exit code (always 0).
  """
  root = pathlib.Path(args.root).resolve()
  cur = _resolve_rev(root, args.sha, "commit")
  if cur is None:
    return _emit_superseded(
        args, superseded=False, reason="unresolved", sha=None, head_sha=None
    )
  target_ref = args.ref
  if not args.no_fetch:
    if not _try_fetch_ref(
        root, args.remote, args.ref, depth=max(1, args.fetch_depth)
    ):
      return _emit_superseded(
          args, superseded=False, reason="fetch-failed", sha=cur, head_sha=None
      )
    target_ref = "FETCH_HEAD"
  head = _resolve_rev(root, target_ref, "commit")
  if head is None:
    return _emit_superseded(
        args, superseded=False, reason="unresolved", sha=cur, head_sha=None
    )
  if cur == head:
    return _emit_superseded(
        args, superseded=False, reason="at-head", sha=cur, head_sha=head
    )
  anc = _run_git(
      root, ["merge-base", "--is-ancestor", cur, head], check=False
  )
  if anc.returncode != 0:
    return _emit_superseded(
        args, superseded=False, reason="not-ancestor", sha=cur, head_sha=head
    )
  log_proc = _run_git(
      root, ["log", "--format=%B%x00", f"{cur}..{head}"], check=False
  )
  if log_proc.returncode != 0:
    return _emit_superseded(
        args, superseded=False, reason="log-failed", sha=cur, head_sha=head
    )
  messages = log_proc.stdout.decode("utf-8", errors="replace")
  if _SKIP_CI_RE.search(messages):
    return _emit_superseded(
        args,
        superseded=False,
        reason="skip-ci-in-range",
        sha=cur,
        head_sha=head,
    )
  cur_tree = _resolve_rev(root, cur, "tree")
  head_tree = _resolve_rev(root, head, "tree")
  if cur_tree is None or head_tree is None:
    return _emit_superseded(
        args, superseded=False, reason="unresolved", sha=cur, head_sha=head
    )
  try:
    substantive, _ = diff_trees_substantive(
        root, cur_tree, head_tree, require_lockstep=True
    )
  except MetadataError:
    return _emit_superseded(
        args, superseded=False, reason="diff-failed", sha=cur, head_sha=head
    )
  targets, m_ios, _ = classify_paths(substantive)
  if "ios" not in targets:
    return _emit_superseded(
        args,
        superseded=False,
        reason="no-newer-ios-change",
        sha=cur,
        head_sha=head,
    )
  return _emit_superseded(
      args,
      superseded=True,
      reason="newer-ios-commit",
      sha=cur,
      head_sha=head,
      matched_ios_count=len(m_ios),
  )


def _collect_runtime_files(
    root: pathlib.Path, rel_dir: str, out: set[str]
) -> None:
  """Add sorted-friendly non-doc, non-test regular files under `rel_dir`."""
  base = root / rel_dir
  if not base.is_dir():
    return
  for dirpath, dirnames, filenames in os.walk(base, followlinks=False):
    dirnames[:] = sorted(
        d
        for d in dirnames
        if d not in ("tests", "verifiers", "skills", "target")
        and not d.startswith(".")
    )
    cur = pathlib.Path(dirpath)
    for name in filenames:
      if name.startswith("."):
        continue
      fp = cur / name
      if fp.is_symlink() or not fp.is_file():
        continue
      sub_segs = list(fp.relative_to(base).parts)
      if _is_doc_or_test_subpath(sub_segs):
        continue
      out.add(fp.relative_to(root).as_posix())


def compute_rust_cache_key(root: pathlib.Path, scope: str) -> str:
  """Compute a version-normalized SHA-256 cache key for mobile Rust inputs.

  Normalizes `[workspace.package].version` in `Cargo.toml` and
  `clients/mobile/rust/Cargo.toml` to `0.0.0` so monotonic lockstep version bumps on
  every export push reuse exact CI cache keys instead of snowballing caches.

  Args:
    root: Repository root directory.
    scope: One of `ios-lib-deps`, `deps`, `bundle-tool`, or `demo-tool`.

  Returns:
    Lowercase 64-character hex SHA-256 digest.

  Raises:
    MetadataError: If `scope` is invalid or a required manifest/source is
      missing.
  """
  if scope not in _RUST_CACHE_SCOPES:
    raise MetadataError(
        f"invalid rust-cache-key scope {scope!r}; expected one of "
        f"{', '.join(_RUST_CACHE_SCOPES)}"
    )
  for req in (CARGO_TOML_REL, MOBILE_RUST_CARGO_REL):
    if not (root / req).is_file():
      raise MetadataError(f"missing required file: {req}")

  rels: set[str] = {CARGO_TOML_REL, MOBILE_RUST_CARGO_REL}
  for opt in (*_OPTIONAL_CARGO_CONFIGS, "core/Cargo.toml"):
    if (root / opt).is_file():
      rels.add(opt)

  if scope == "bundle-tool":
    for req in _BUNDLE_TOOL_SRCS:
      if not (root / req).is_file():
        raise MetadataError(f"missing required file: {req}")
      rels.add(req)
  elif scope in ("deps", "demo-tool"):
    for opt in (
        "clients/web/Cargo.toml",
        "clients/web/embedded_assets/Cargo.toml",
        "clients/web/manifest/Cargo.toml",
        "imp/tests/common/Cargo.toml",
    ):
      if (root / opt).is_file():
        rels.add(opt)
    pkg_dirs: list[str] = []
    agent_root = root / "agent"
    if agent_root.is_dir() and not agent_root.is_symlink():
      pkg_dirs.append("agent")
    for container in ("packages", "state"):
      pkg_root = root / container
      if pkg_root.is_dir():
        pkg_dirs.extend(
            sorted(
                f"{container}/{p.name}"
                for p in pkg_root.iterdir()
                if p.is_dir()
                and not p.is_symlink()
                and not p.name.startswith(".")
            )
        )
    for pdir in pkg_dirs:
      cargo_rel = f"{pdir}/Cargo.toml"
      if (root / cargo_rel).is_file():
        rels.add(cargo_rel)
    if scope == "demo-tool":
      for src_dir in (
          "clients/mobile/rust/src",
          "core/src",
          "clients/web/src",
          "clients/web/embedded_assets/src",
          "clients/web/manifest/src",
      ):
        _collect_runtime_files(root, src_dir, rels)
      if (root / "clients/web/static/manifest.webmanifest").is_file():
        rels.add("clients/web/static/manifest.webmanifest")
      for pdir in pkg_dirs:
        _collect_runtime_files(root, f"{pdir}/src", rels)
        _collect_runtime_files(root, f"{pdir}/agent", rels)
        for meta_name in ("plugin.toml", "package.toml"):
          meta_rel = f"{pdir}/{meta_name}"
          if (root / meta_rel).is_file():
            rels.add(meta_rel)

  digest = hashlib.sha256()
  digest.update(f"v1\0{scope}\n".encode("utf-8"))
  for rel in sorted(rels):
    path = root / rel
    if rel in (CARGO_TOML_REL, MOBILE_RUST_CARGO_REL):
      _, norm = parse_or_replace_version_file(
          rel, _read_text(path, rel), _SENTINEL_VERSION
      )
      data = norm.encode("utf-8")
    else:
      data = path.read_bytes()
    digest.update(f"{rel}\0{len(data)}\0".encode("utf-8"))
    digest.update(data)
    digest.update(b"\n")
  return digest.hexdigest()


def cmd_rust_cache_key(args: argparse.Namespace) -> int:
  """Print the version-normalized SHA-256 cache key for `--scope`."""
  root = pathlib.Path(args.root).resolve()
  print(compute_rust_cache_key(root, args.scope))
  return 0


def build_parser() -> argparse.ArgumentParser:
  """Build the CLI argument parser for release_meta subcommands."""
  parser = argparse.ArgumentParser(description=__doc__)
  sub = parser.add_subparsers(dest="cmd", required=True)

  p_read = sub.add_parser(
      "read-version", help="Print validated lockstep X.Y.Z version"
  )
  p_read.add_argument("--root", default=".")
  p_read.add_argument(
      "--source", choices=("cargo", "ios", "android"), default="cargo"
  )
  p_read.set_defaults(func=cmd_read_version)

  p_check = sub.add_parser(
      "check-sync", help="Verify Cargo and mobile versions match"
  )
  p_check.add_argument("--root", default=".")
  p_check.set_defaults(func=cmd_check_sync)

  p_next = sub.add_parser(
      "next-version", help="Compute monotonic next X.Y.Z version"
  )
  p_next.add_argument("--source", required=True)
  p_next.add_argument("--base", default="")
  p_next.set_defaults(func=cmd_next_version)

  p_stamp = sub.add_parser(
      "stamp-export",
      help=(
          "Stamp monotonic patch version before audit "
          "(or restore base on zero diff)"
      ),
  )
  p_stamp.add_argument("--root", required=True)
  p_stamp.add_argument("--base-ref", default="HEAD")
  p_stamp.add_argument(
      "--version",
      default="",
      help=(
          "Explicit canonical X.Y.Z version to stamp (fails closed on rollback "
          "or non-monotonic changed export; zero-diff stays noop unless "
          "major.minor increases)"
      ),
  )
  p_stamp.add_argument("--index-file", default="")
  p_stamp.add_argument("--json-out", default="")
  p_stamp.set_defaults(func=cmd_stamp_export)

  p_detect = sub.add_parser(
      "detect-changes",
      help="Classify substantive iOS/Android changes between git commits",
  )
  p_detect.add_argument("--root", default=".")
  p_detect.add_argument("--before", default="")
  p_detect.add_argument("--after", required=True)
  p_detect.add_argument("--forced", default="false")
  p_detect.add_argument("--fetch-missing-before", action="store_true")
  p_detect.add_argument("--github-output", default="")
  p_detect.set_defaults(func=cmd_detect_changes)

  p_ota = sub.add_parser(
      "ota-min-version",
      help="Compute minimum compatible iOS app semver for an OTA ui-bundle",
  )
  p_ota.add_argument("--root", default=".")
  p_ota.add_argument("--rev", default="HEAD")
  p_ota.set_defaults(func=cmd_ota_min_version)

  p_sup = sub.add_parser(
      "check-superseded",
      help=(
          "Check whether a newer descendant commit on --ref supersedes this "
          "native iOS push (fails open to superseded=false)"
      ),
  )
  p_sup.add_argument("--root", default=".")
  p_sup.add_argument("--sha", required=True)
  p_sup.add_argument("--ref", default="refs/heads/main")
  p_sup.add_argument("--remote", default="origin")
  p_sup.add_argument("--fetch-depth", type=int, default=50)
  p_sup.add_argument("--no-fetch", action="store_true")
  p_sup.add_argument("--github-output", default="")
  p_sup.set_defaults(func=cmd_check_superseded)

  p_key = sub.add_parser(
      "rust-cache-key",
      help="Print version-normalized SHA-256 cache key for mobile Rust inputs",
  )
  p_key.add_argument("--root", default=".")
  p_key.add_argument("--scope", choices=_RUST_CACHE_SCOPES, required=True)
  p_key.set_defaults(func=cmd_rust_cache_key)

  return parser


def main(argv: list[str] | None = None) -> int:
  sys.dont_write_bytecode = True
  args = build_parser().parse_args(argv)
  try:
    return int(args.func(args))
  except MetadataError as exc:
    print(f"ERROR: {exc}", file=sys.stderr)
    return 1


if __name__ == "__main__":
  raise SystemExit(main())
