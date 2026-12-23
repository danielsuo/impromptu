#!/usr/bin/env python3
"""Canonical OSS release version sync and mobile change-detection helper.

Pure Python standard library (Python 3.9+ compatible; zero third-party deps).
Shared by OSS export stamping and GitHub Actions mobile workflows so version
lockstep rules and substantive mobile path classification stay in one place.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable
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
IOS_XCCONFIG_REL = "mobile/ios/Config/Signing.xcconfig"
IOS_CONSTANTS_REL = "mobile/ios/Sources/ImpromptuIOSCore/Constants.swift"
ZONE_A_DISCOVERY_REL = "mobile/src/discovery.ts"
ANDROID_GRADLE_PROPS_REL = "mobile/android/gradle.properties"
ANDROID_GRADLEW_REL = "mobile/android/gradlew"

OPTIONAL_VERSION_SPECS: tuple[tuple[str, str], ...] = (
    (IOS_XCCONFIG_REL, "MARKETING_VERSION"),
    (IOS_CONSTANTS_REL, "defaultAppVersion"),
    (ZONE_A_DISCOVERY_REL, "APP_VERSION"),
    (ANDROID_GRADLE_PROPS_REL, "VERSION_NAME"),
)

VERSION_FILES = frozenset(
    {CARGO_TOML_REL, *(rel for rel, _ in OPTIONAL_VERSION_SPECS)}
)

SHARED_MOBILE_PREFIXES = (
    "mobile/src/",
    "mobile/scripts/",
    "ui/theme/",
    "ui/components/",
    "ui/core/",
)
SHARED_MOBILE_FILES = frozenset({
    "mobile/tsconfig.json",
    "ui/scripts/build_frontend.sh",
})
IOS_PREFIXES = ("mobile/ios/",)
IOS_FILES = frozenset({".github/workflows/ios.yml"})
ANDROID_PREFIXES = ("mobile/android/",)
ANDROID_FILES = frozenset({".github/workflows/android.yml"})

SEMVER_RE = re.compile(r"^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$")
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
  """Parse a strict canonical X.Y.Z semver string."""
  match = SEMVER_RE.fullmatch(raw.strip())
  if not match or raw != raw.strip():
    raise MetadataError(
        f"invalid {label} {raw!r}: expected canonical X.Y.Z semver"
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
  return format_semver((base_t[0], base_t[1], base_t[2] + 1))


def _split_eol(line: str) -> tuple[str, str]:
  if line.endswith("\r\n"):
    return line[:-2], "\r\n"
  if line.endswith("\n"):
    return line[:-1], "\n"
  return line, ""


def _parse_or_replace_cargo(
    text: str, new_version: str | None
) -> tuple[str, str]:
  """Read (and optionally replace) Cargo.toml [workspace.package].version."""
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
        parse_semver(val, f"{CARGO_TOML_REL} [workspace.package].version")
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
        f"{CARGO_TOML_REL}: expected exactly 1 [workspace.package].version "
        f"entry, found {len(found)}"
    )
  updated = "".join(out)
  if tomllib is not None:
    try:
      parsed = tomllib.loads(updated)
    except Exception as exc:
      raise MetadataError(f"{CARGO_TOML_REL}: invalid TOML: {exc}") from exc
    ws_pkg = (parsed.get("workspace") or {}).get("package") or {}
    expected = new_version if new_version is not None else found[0]
    if ws_pkg.get("version") != expected:
      raise MetadataError(
          f"{CARGO_TOML_REL}: parsed [workspace.package].version "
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
  if rel == CARGO_TOML_REL:
    return _parse_or_replace_cargo(text, new_version)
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


def classify_path(rel: str) -> tuple[bool, bool]:
  """Return (touches_ios, touches_android) for a repo-relative POSIX path."""
  clean = rel.strip()
  while clean.startswith("./"):
    clean = clean[2:]
  if not clean or clean.startswith("/") or "\\" in clean or "\0" in clean:
    return (False, False)
  if any(seg in ("", ".", "..") for seg in clean.split("/")):
    return (False, False)
  shared = (
      clean.startswith(SHARED_MOBILE_PREFIXES) or clean in SHARED_MOBILE_FILES
  )
  ios = shared or clean.startswith(IOS_PREFIXES) or clean in IOS_FILES
  android = (
      shared or clean.startswith(ANDROID_PREFIXES) or clean in ANDROID_FILES
  )
  return (ios, android)


def classify_paths(
    paths: Iterable[str],
) -> tuple[list[str], list[str], list[str]]:
  """Return (sorted_targets, matched_ios, matched_android)."""
  matched_ios: list[str] = []
  matched_android: list[str] = []
  for rel in sorted(set(paths)):
    ios, android = classify_path(rel)
    if ios:
      matched_ios.append(rel)
    if android:
      matched_android.append(rel)
  targets: list[str] = []
  if matched_android:
    targets.append("android")
  if matched_ios:
    targets.append("ios")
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


def cmd_stamp_export(args: argparse.Namespace) -> int:
  """Stamp the next monotonic version, or restore base on zero diff."""
  root = pathlib.Path(args.root).resolve()
  if not (root / ".git").exists():
    raise MetadataError(f"--root is not a git repository: {root}")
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
      if (
          not substantive
          and base_ver is not None
          and parse_semver(source_ver) <= parse_semver(base_ver)
      ):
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
            "matched_mobile_files": [],
            "mobile_targets": [],
            "source_version": source_ver,
            "stamped_files": [],
            "substantive_file_count": 0,
            "tree_sha": tree_sha,
            "version": base_ver,
        }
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
        targets, m_ios, m_android = classify_paths(substantive)
        matched = sorted(set(m_ios) | set(m_android))
        payload = {
            "action": action,
            "base_version": base_ver,
            "matched_mobile_files": matched[:_MAX_REPORTED_FILES],
            "mobile_targets": targets,
            "source_version": source_ver,
            "stamped_files": stamped,
            "substantive_file_count": len(substantive),
            "tree_sha": tree_sha,
            "version": next_ver,
        }
    else:
      stamped = _stamp_files(root, source_ver)
      tree_sha = _write_fresh_tree(root, index_file)
      all_files = _list_tree_files(root, tree_sha)
      targets, m_ios, m_android = classify_paths(all_files)
      matched = sorted(set(m_ios) | set(m_android))
      payload = {
          "action": "bootstrap",
          "base_version": None,
          "matched_mobile_files": matched[:_MAX_REPORTED_FILES],
          "mobile_targets": targets,
          "source_version": source_ver,
          "stamped_files": stamped,
          "substantive_file_count": len(all_files),
          "tree_sha": tree_sha,
          "version": source_ver,
      }
  finally:
    if tmp_dir is not None:
      tmp_dir.cleanup()

  if args.json_out:
    _write_json(pathlib.Path(args.json_out), payload)
  print(json.dumps(payload, sort_keys=True))
  return 0


_HEX_SHA_RE = re.compile(r"^[0-9a-fA-F]{40,64}$")


def _try_fetch_commit(root: pathlib.Path, sha: str) -> None:
  """Best-effort shallow fetch of a missing commit (e.g. force-push)."""
  if not _HEX_SHA_RE.fullmatch(sha):
    return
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
    subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "fetch",
            "--no-tags",
            "--depth=1",
            "origin",
            sha,
        ],
        env=env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        timeout=30,
        check=False,
    )
  except (OSError, subprocess.SubprocessError):
    pass
  finally:
    if tmp_dir is not None:
      tmp_dir.cleanup()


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

  targets, m_ios, m_android = classify_paths(substantive)
  ios_touched = "ios" in targets
  android_touched = "android" in targets
  has_gradlew = (root / ANDROID_GRADLEW_REL).is_file()
  matched = sorted(set(m_ios) | set(m_android))
  payload: dict[str, object] = {
      "after": after_commit,
      "android_touched": android_touched,
      "before": before_commit,
      "has_gradlew": has_gradlew,
      "ignored_version_only_files": version_only,
      "ios_touched": ios_touched,
      "matched_android": m_android[:_MAX_REPORTED_FILES],
      "matched_android_count": len(m_android),
      "matched_count": len(matched),
      "matched_ios": m_ios[:_MAX_REPORTED_FILES],
      "matched_ios_count": len(m_ios),
      "mobile_targets": targets,
      "mode": mode,
  }
  if args.github_output:
    out_path = pathlib.Path(args.github_output)
    with out_path.open("a", encoding="utf-8") as fh:
      fh.write(f"ios_touched={'true' if ios_touched else 'false'}\n")
      fh.write(f"android_touched={'true' if android_touched else 'false'}\n")
      fh.write(f"mobile_targets={','.join(targets)}\n")
      fh.write(f"mode={mode}\n")
      fh.write(f"has_gradlew={'true' if has_gradlew else 'false'}\n")
      fh.write(f"matched_count={len(matched)}\n")
  print(json.dumps(payload, sort_keys=True))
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
