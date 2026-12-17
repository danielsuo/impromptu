#!/usr/bin/env bash
# Stage 0: Portable OSS environment, boundary, frontend, & hygiene check
set -euo pipefail

VERBOSE=0
STRICT_ARCH="${STRICT_ARCH:-1}"
ROOT=""

usage() {
  cat <<'EOF'
Usage: verifiers/doctor.sh [--root <DIR>] [--verbose|-v] [--strict] [-h|--help]

Stage 0 portable health, boundary, frontend, and structural hygiene checks.
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --root)
      if [[ $# -lt 2 ]]; then
        echo "  ✗ --root requires a directory argument" >&2
        exit 2
      fi
      ROOT="$2"
      shift 2
      ;;
    --verbose|-v)
      VERBOSE=1
      shift
      ;;
    --strict)
      STRICT_ARCH=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "  ✗ Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [[ -z "${ROOT}" ]]; then
  ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
else
  ROOT="$(cd "${ROOT}" && pwd)"
fi

echo "=== [doctor] Checking Impromptu OSS environment & boundaries ==="

for bin in cargo python3; do
  if ! command -v "${bin}" >/dev/null 2>&1; then
    echo "  ✗ Missing required binary in PATH: ${bin}" >&2
    exit 1
  fi
done
echo "  ✓ cargo and python3 available"

for req in README.md doctor.sh compile.sh test.sh mutants.sh; do
  if [[ ! -s "${SCRIPT_DIR}/${req}" ]]; then
    echo "  ✗ Missing or empty verifier file: ${SCRIPT_DIR}/${req}" >&2
    exit 1
  fi
done
echo "  ✓ All 5 verifier files present under ${SCRIPT_DIR}"

if [[ ! -f "${ROOT}/Cargo.toml" ]]; then
  echo "  ✗ Workspace Cargo.toml not found at ${ROOT}" >&2
  exit 1
fi
echo "  ✓ Workspace root verified: ${ROOT}"

# Scan production src/ directories for forbidden test doubles (Mock* / MOCK_).
SRC_DIRS=()
for d in "${ROOT}/core/src" "${ROOT}/host/src" "${ROOT}/imp/src" "${ROOT}/eval/src" "${ROOT}/ui/src" "${ROOT}/ui/tmux/src"; do
  [[ -d "${d}" ]] && SRC_DIRS+=("${d}")
done
for d in "${ROOT}"/plugins/*/src; do
  [[ -d "${d}" ]] && SRC_DIRS+=("${d}")
done
if [[ ${#SRC_DIRS[@]} -gt 0 ]] && grep -rnE "Mock[A-Za-z0-9_]*|MOCK_" "${SRC_DIRS[@]}" >/dev/null 2>&1; then
  echo "  ✗ Forbidden Mock*/MOCK_ test doubles found in production src/:" >&2
  grep -rnE "Mock[A-Za-z0-9_]*|MOCK_" "${SRC_DIRS[@]}" >&2
  exit 1
fi
echo "  ✓ Zero Mock*/MOCK_ test doubles in production {core,host,imp,plugins/*,eval,ui,ui/tmux}/src"

python3 - "${ROOT}" "${VERBOSE}" "${STRICT_ARCH}" <<'PY'
import glob as pyglob
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
from pathlib import Path

try:
    import tomllib
except ImportError:
    tomllib = None

root = Path(sys.argv[1]).resolve()
verbose = sys.argv[2] == "1"
strict_arch = sys.argv[3] == "1"

core_dir = root / "core"
host_dir = root / "host"
imp_dir = root / "imp"
plugins_dir = root / "plugins"
store_dir = plugins_dir / "store"
ui_dir = root / "ui"
tmux_dir = ui_dir / "tmux"
eval_dir = root / "eval"

errors: list[str] = []
arch_findings: list[tuple[str, str, str]] = []
arch_warnings: list[tuple[str, str, str]] = []


def add_finding(cat: str, loc: str, detail: str) -> None:
    arch_findings.append((cat, loc, detail))


def add_warning(cat: str, loc: str, detail: str) -> None:
    arch_warnings.append((cat, loc, detail))


def strip_line_comment(line: str) -> str:
    quote: str | None = None
    i = 0
    n = len(line)
    while i < n:
        ch = line[i]
        if quote is not None:
            if ch == "\\" and i + 1 < n:
                i += 2
                continue
            if ch == quote:
                quote = None
            i += 1
            continue
        if ch in ('"', "'", "`"):
            quote = ch
            i += 1
            continue
        if ch == "/" and i + 1 < n and line[i + 1] == "/":
            return line[:i]
        i += 1
    return line


def parse_cargo_deps(cargo_path: Path) -> set[str]:
    if not cargo_path.is_file():
        return set()
    raw = cargo_path.read_text(encoding="utf-8")
    if tomllib is not None:
        data = tomllib.loads(raw)
        deps = data.get("dependencies", {})
        return set(deps.keys()) if isinstance(deps, dict) else set()
    deps: set[str] = set()
    in_deps = False
    for line in raw.splitlines():
        s = line.split("#", 1)[0].strip()
        if not s:
            continue
        if s.startswith("["):
            in_deps = s == "[dependencies]"
            continue
        if in_deps and "=" in s:
            deps.add(s.split("=", 1)[0].strip())
    return deps


def strip_rust_literals_and_comments(text: str) -> str:
    """Mask comments, string literals, and char literals while preserving line numbers."""
    out: list[str] = []
    n = len(text)
    i = 0
    block_depth = 0
    while i < n:
        ch = text[i]
        if block_depth > 0:
            if ch == "/" and i + 1 < n and text[i + 1] == "*":
                block_depth += 1
                out.append("  ")
                i += 2
            elif ch == "*" and i + 1 < n and text[i + 1] == "/":
                block_depth -= 1
                out.append("  ")
                i += 2
            else:
                out.append("\n" if ch == "\n" else " ")
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "/":
            while i < n and text[i] != "\n":
                out.append(" ")
                i += 1
            continue
        if ch == "/" and i + 1 < n and text[i + 1] == "*":
            block_depth = 1
            out.append("  ")
            i += 2
            continue
        if (ch == "r" or (ch == "b" and i + 1 < n and text[i + 1] == "r")) and (
            i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_")
        ):
            j = i + (2 if ch == "b" else 1)
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                out.append(" " * (j - i + 1))
                i = j + 1
                end_seq = '"' + ("#" * hashes)
                idx = text.find(end_seq, i)
                if idx == -1:
                    for k in range(i, n):
                        out.append("\n" if text[k] == "\n" else " ")
                    i = n
                else:
                    for k in range(i, idx + len(end_seq)):
                        out.append("\n" if text[k] == "\n" else " ")
                    i = idx + len(end_seq)
                continue
        if ch == '"' or (
            ch == "b"
            and i + 1 < n
            and text[i + 1] == '"'
            and (i == 0 or not (text[i - 1].isalnum() or text[i - 1] == "_"))
        ):
            if ch == "b":
                out.append("  ")
                i += 2
            else:
                out.append(" ")
                i += 1
            while i < n:
                c = text[i]
                if c == "\\":
                    out.append(" ")
                    if i + 1 < n:
                        out.append("\n" if text[i + 1] == "\n" else " ")
                        i += 2
                    else:
                        i += 1
                elif c == '"':
                    out.append(" ")
                    i += 1
                    break
                else:
                    out.append("\n" if c == "\n" else " ")
                    i += 1
            continue
        if ch == "'" and i + 1 < n:
            if text[i + 1] == "\\":
                end = text.find("'", i + 2)
                if end != -1 and end - i <= 10 and "\n" not in text[i:end]:
                    out.append(" " * (end - i + 1))
                    i = end + 1
                    continue
            elif i + 2 < n and text[i + 2] == "'" and text[i + 1] != "\n":
                out.append("   ")
                i += 3
                continue
        out.append(ch)
        i += 1
    return "".join(out)


def cfg_test_line_mask(clean_lines: list[str]) -> list[bool]:
    mask = [False] * len(clean_lines)
    i = 0
    while i < len(clean_lines):
        if re.search(r"#\[\s*cfg\([^)]*\btest\b[^)]*\)\s*\]", clean_lines[i]):
            brace = 0
            seen_open = False
            j = i
            while j < len(clean_lines):
                mask[j] = True
                for ch in clean_lines[j]:
                    if ch == "{":
                        brace += 1
                        seen_open = True
                    elif ch == "}":
                        brace -= 1
                if seen_open and brace <= 0:
                    break
                if not seen_open and ";" in clean_lines[j] and brace == 0:
                    break
                j += 1
            i = j + 1
            continue
        i += 1
    return mask


def is_test_rs_file(rel: str) -> bool:
    return "/tests/" in rel or rel.endswith("_test.rs") or rel.endswith("_tests.rs")


def walk_files(tops: tuple[Path, ...], exts: tuple[str, ...]):
    skip = {"target", ".git", "__pycache__", "node_modules"}
    for top in tops:
        if not top.exists():
            continue
        for dirpath, dirnames, filenames in os.walk(top):
            dp = Path(dirpath)
            dirnames[:] = sorted(d for d in dirnames if d not in skip)
            for fname in sorted(filenames):
                p = dp / fname
                if p.suffix in exts:
                    yield p, p.relative_to(root).as_posix()


oss_tops = (core_dir, host_dir, imp_dir, plugins_dir, eval_dir, ui_dir)

# 1. Retired paths & banned *Plugin suffix
for retired in (
    "core/src/plugins", "core/src/plugin", "core/src/config", "core/src/rpc",
    "core/src/process.rs", "core/src/policy.rs", "core/src/policy_resources.rs",
    "core/src/resources.rs", "core/src/input.rs", "core/src/tools.rs", "core/src/turn.rs",
    "core/src/model.rs", "core/src/cli.rs", "core/src/config.rs", "core/src/bin",
    "agent", "plugins/tools",
):
    if (root / retired).exists():
        errors.append(f"Retired legacy path still exists: {retired}")

banned_plugin_suffix = re.compile(
    r"\b(?:ProvidersPlugin|StorePlugin|ConfigPlugin|TurnPlugin|FsTools|ShellTools)\b"
)
pub_struct_plugin_re = re.compile(r"\bpub\s+struct\s+[A-Za-z0-9_]*Plugin\b")
for p, rel in walk_files(oss_tops, (".rs", ".md", ".toml")):
    raw_txt = p.read_text(encoding="utf-8", errors="ignore")
    for lineno, line in enumerate(raw_txt.splitlines(), 1):
        if banned_plugin_suffix.search(line):
            errors.append(f"{rel}:{lineno}: banned legacy plugin/tools name: {line.strip()}")
    if rel.endswith(".rs"):
        for lineno, line in enumerate(strip_rust_literals_and_comments(raw_txt).splitlines(), 1):
            if pub_struct_plugin_re.search(line):
                errors.append(f"{rel}:{lineno}: banned `pub struct *Plugin` suffix: {line.strip()}")

# 2. Pure core/ & host/ boundaries, LOC budget, & Cargo.toml dependency allowlists
forbidden_core_imports = re.compile(
    r"\b(?:impromptu_host|impromptu_plugins|impromptu_agent|impromptu_config|impromptu_exec|schemars|async_trait|plugins::|crate::(?:plugin|config|rpc|process|policy|resources|input|tools|turn|model|skills|cron|net|observers|tape|compaction|loop_breaker|providers)|CronTickPayload|with_builtin_tools)\b"
)
forbidden_core_syms = re.compile(
    r"\b(?:Skills|Cron|NetEvents|ModelRouter|Providers|CompactingModel|LoopBreaker|Console|Telemetry|Tape|Model|Message|Part|ToolCall|ToolResult|ModelReply|StreamChunk|DoorClass|StatePatch|TurnDriver|ToolAuthorizer|schema_for)\b"
)
if (core_dir / "src").is_dir():
    core_rs = sorted((core_dir / "src").rglob("*.rs"))
    if len(core_rs) > 4:
        errors.append(f"core/src/ has {len(core_rs)} .rs files (max 4)")
    core_loc = 0
    for rs in core_rs:
        rel = rs.relative_to(root).as_posix()
        raw_rs = rs.read_text(encoding="utf-8")
        core_loc += len(raw_rs.splitlines())
        clean = strip_rust_literals_and_comments(raw_rs)
        for lineno, line in enumerate(clean.splitlines(), 1):
            if forbidden_core_imports.search(line) or forbidden_core_syms.search(line):
                errors.append(f"{rel}:{lineno}: core coupling violation: {line.strip()}")
    if core_loc > 1050:
        errors.append(f"core/src/ has {core_loc} LOC (budget <= 1050)")
else:
    errors.append("Missing core/src/")

ALLOWED_CORE_DEPS = frozenset({
    "serde", "serde_json", "tokio", "tokio-util",
})
core_deps = parse_cargo_deps(core_dir / "Cargo.toml")
bad_core_deps = sorted(core_deps - ALLOWED_CORE_DEPS)
if bad_core_deps:
    errors.append(f"core/Cargo.toml has disallowed dependencies {bad_core_deps} (allowed: {sorted(ALLOWED_CORE_DEPS)})")

ALLOWED_HOST_DEPS = frozenset({
    "async-trait", "dirs", "impromptu_core", "json5", "nix", "process-wrap",
    "schemars", "serde", "serde_json", "shellexpand", "tokio", "tokio-util", "toml",
})
if (host_dir / "Cargo.toml").is_file():
    host_deps = parse_cargo_deps(host_dir / "Cargo.toml")
    bad_host_deps = sorted(host_deps - ALLOWED_HOST_DEPS)
    if bad_host_deps:
        errors.append(f"host/Cargo.toml has disallowed dependencies {bad_host_deps} (allowed: {sorted(ALLOWED_HOST_DEPS)})")
else:
    errors.append("Missing host/Cargo.toml")

# 3. Self-contained plugins/* layout, domain boundaries, and README sync
self_plugins = sorted(
    d for d in plugins_dir.iterdir()
    if d.is_dir() and d.name not in ("src", "tests", "target") and not d.name.startswith(".")
    and ((d / "Cargo.toml").is_file() or any(d.rglob("*.rs")))
) if plugins_dir.is_dir() else []

for pdir in self_plugins:
    for req in ("src", "tests", "README.md", "Cargo.toml"):
        if not (pdir / req).exists():
            errors.append(f"Plugin plugins/{pdir.name}/ missing {req}")

if not (core_dir / "README.md").is_file() or (core_dir / "README.md").stat().st_size == 0:
    errors.append("Missing or empty core/README.md")
else:
    rmd = (core_dir / "README.md").read_text(encoding="utf-8")
    for ref in ("plugins/README.md", "imp/README.md", "src/lib.rs"):
        if ref not in rmd:
            errors.append(f"core/README.md missing reference to {ref}")

if not (plugins_dir / "README.md").is_file() or (plugins_dir / "README.md").stat().st_size == 0:
    errors.append("Missing or empty plugins/README.md")
else:
    pmd = (plugins_dir / "README.md").read_text(encoding="utf-8")
    for legacy in ("peer_router", "EmitTarget", "CronTickPayload", "with_builtin_tools", "imp/PLUGINS.md", "ReplayDriver"):
        if legacy in pmd:
            errors.append(f"plugins/README.md still references deleted legacy API/path: {legacy}")
    for pdir in self_plugins:
        if f"plugins/{pdir.name}" not in pmd:
            errors.append(f"plugins/README.md missing reference to plugins/{pdir.name}/")
    for sym in ("Shell", "Fs", "Turn", "Cron", "NetEvents", "CompactionRuntime", "LoopBreaker", "Skills", "Console", "Telemetry", "Tracing", "Tape"):
        if sym not in pmd:
            errors.append(f"plugins/README.md missing brief instruction for plugin {sym}")
    for linked in sorted(set(re.findall(r"(?:core|host|imp|plugins)/(?:[a-zA-Z0-9_-]+/)?(?:src|tests)/[a-zA-Z0-9_/]+\.rs", pmd))):
        if not (root / linked).is_file():
            errors.append(f"plugins/README.md references non-existent path: {linked}")

if not (imp_dir / "README.md").is_file() or (imp_dir / "README.md").stat().st_size == 0:
    errors.append("Missing or empty imp/README.md")
else:
    amd = (imp_dir / "README.md").read_text(encoding="utf-8")
    for ref in ("core/README.md", "plugins/README.md", "imp/src/lib.rs", "imp/src/lifecycle.rs", "imp/src/bin/imp.rs"):
        if ref not in amd:
            errors.append(f"imp/README.md missing reference to {ref}")

# 4. Protected directories & README diff sync (when inside a Git repo)
PROTECTED_ROOTS = ("core", "host", "ui/tmux", "imp")
OWNER_APPROVAL_ENV = "IMPROMPTU_OWNER_APPROVED_CORE"

def collect_git_changed() -> tuple[bool, set[str]]:
    git_bin = shutil.which("git")
    if not git_bin:
        return False, set()
    top = subprocess.run([git_bin, "-C", str(root), "rev-parse", "--show-toplevel"], capture_output=True, text=True)
    if top.returncode != 0 or not top.stdout.strip():
        return False, set()
    git_root = Path(top.stdout.strip()).resolve()
    try:
        rel_root = root.relative_to(git_root).as_posix()
    except ValueError:
        return False, set()
    specs = ["core", "host", "imp", "eval", "ui", "plugins", "verifiers", "Cargo.toml", "README.md"]
    pathspecs = [s if rel_root == "." else f"{rel_root}/{s}" for s in specs]
    changed: set[str] = set()

    def to_rel(gpath: str) -> str | None:
        if rel_root == ".":
            return gpath
        pref = f"{rel_root}/"
        return gpath[len(pref):] if gpath.startswith(pref) else None

    head = subprocess.run([git_bin, "-C", str(git_root), "rev-parse", "--verify", "HEAD"], capture_output=True, text=True)
    if head.returncode == 0:
        cmds = (
            [git_bin, "-C", str(git_root), "diff", "--name-only", "-z", "HEAD", "--", *pathspecs],
            [git_bin, "-C", str(git_root), "ls-files", "-z", "--others", "--exclude-standard", "--", *pathspecs],
        )
        for cmd in cmds:
            res = subprocess.run(cmd, capture_output=True)
            if res.returncode == 0:
                for raw in res.stdout.split(b"\0"):
                    if raw:
                        r = to_rel(raw.decode("utf-8", errors="ignore"))
                        if r:
                            changed.add(r)
    return True, changed

in_git, changed_files = collect_git_changed()
if in_git and changed_files:
    changed_protected = sorted(
        rel for rel in changed_files
        if any(rel == pr or rel.startswith(f"{pr}/") for pr in PROTECTED_ROOTS)
    )
    if changed_protected:
        touched = sorted({pr for rel in changed_protected for pr in PROTECTED_ROOTS if rel == pr or rel.startswith(f"{pr}/")})
        if os.environ.get(OWNER_APPROVAL_ENV) == "1":
            print(f"  ⚠ Protected paths gate unlocked via {OWNER_APPROVAL_ENV}=1 ({', '.join(touched)})")
        else:
            errors.append(
                f"Protected paths gate: unapproved pending edits in {', '.join(touched)} "
                f"({', '.join(changed_protected[:5])}); set {OWNER_APPROVAL_ENV}=1 once approved"
            )

    def required_readmes(rel: str) -> list[str]:
        if Path(rel).name == "README.md":
            return []
        if rel == "Cargo.toml":
            cands = ["README.md"]
        elif rel.startswith("ui/tmux/"):
            cands = ["ui/tmux/README.md"]
        elif rel.startswith("ui/"):
            cands = ["ui/README.md"]
        elif rel.startswith("core/"):
            cands = ["core/README.md"]
        elif rel.startswith("host/"):
            cands = ["host/README.md"]
        elif rel.startswith("imp/"):
            cands = ["imp/README.md"]
        elif rel.startswith("eval/"):
            cands = ["eval/README.md"]
        elif rel.startswith("verifiers/"):
            cands = ["verifiers/README.md"]
        elif rel.startswith("plugins/"):
            parts = rel.split("/")
            cands = [f"plugins/{parts[1]}/README.md", "plugins/README.md"] if len(parts) >= 3 else ["plugins/README.md"]
        else:
            return []
        return [c for c in cands if (root / c).is_file()]

    missing_sync: dict[str, list[str]] = {}
    for rel in sorted(changed_files):
        for req_rm in required_readmes(rel):
            if req_rm not in changed_files:
                missing_sync.setdefault(req_rm, []).append(rel)
    for req_rm, triggers in sorted(missing_sync.items()):
        errors.append(f"{req_rm} must be updated in sync with edits to {', '.join(triggers[:4])}")

if errors:
    for e in errors:
        print(f"  ✗ {e}", file=sys.stderr)
    sys.exit(1)

print("  ✓ Core purity, plugin layout, protected-paths gate, & README checks passed")

# 5. Structural hygiene & size checks across OSS Rust files
rust_cache = []
test_fn_locs: dict[str, list[tuple[str, int]]] = {}
hygiene_errors: list[str] = []
placeholder_re = re.compile(r"\b(?:unimplemented|todo)!\s*\(|TODO\(placeholder\)|FIXME\(stub\)")

for p, rel in walk_files(oss_tops, (".rs",)):
    raw_text = p.read_text(encoding="utf-8")
    raw_lines = raw_text.splitlines()
    clean_lines = strip_rust_literals_and_comments(raw_text).splitlines()
    tmask = cfg_test_line_mask(clean_lines)
    is_test = is_test_rs_file(rel)
    rust_cache.append((rel, raw_lines, clean_lines, tmask, is_test))

    for idx, line in enumerate(clean_lines):
        if re.search(r"#\[\s*(?:tokio::)?test(?:\([^)]*\))?\s*\]", line):
            for j in range(idx + 1, min(len(clean_lines), idx + 6)):
                m_fn = re.search(r"\b(?:async\s+)?fn\s+([a-zA-Z0-9_]+)\s*\(", clean_lines[j])
                if m_fn:
                    test_fn_locs.setdefault(m_fn.group(1), []).append((rel, j + 1))
                    break

    if not is_test:
        for idx, raw_line in enumerate(raw_lines):
            if tmask[idx]:
                continue
            no_comment = strip_line_comment(raw_line)
            if re.search(r"\.args?\(", no_comment):
                win = " ".join(strip_line_comment(l) for l in raw_lines[idx : min(len(raw_lines), idx + 4)])
                tail = win.split(".arg", 1)[1].split(";", 1)[0]
                if re.search(r'"[^"]*(?:Authorization:|Bearer\s)', tail):
                    hygiene_errors.append(f"{rel}:{idx + 1}: secret/Authorization passed in subprocess argv")
            if placeholder_re.search(raw_line):
                hygiene_errors.append(f"{rel}:{idx + 1}: banned placeholder (`unimplemented!`/`todo!`/stub) in production src/")

        for idx, line in enumerate(clean_lines):
            if tmask[idx]:
                continue
            if re.search(r"#!?\[\s*allow\(\s*dead_code\s*\)\s*\]", line):
                hygiene_errors.append(f"{rel}:{idx + 1}: allow(dead_code) in production src/")
            m_clippy = re.search(r"#\[\s*allow\(\s*clippy::([a-zA-Z0-9_]+)\s*\)\s*\]", line)
            if m_clippy:
                add_finding("hygiene-clippy-allow", f"{rel}:{idx + 1}", f"forbidden `#[allow(clippy::{m_clippy.group(1)})]` in src/")

for tname, locs in sorted(test_fn_locs.items()):
    distinct = sorted({f for f, _ in locs})
    if len(distinct) > 1:
        hygiene_errors.append(f"duplicate test `{tname}` across files: " + ", ".join(f"{f}:{ln}" for f, ln in locs))

# 5b (G2-OSS): 0-byte doc files, stray *.orig/*.rej artifacts, & bare mkdtemp()/hardcoded /tmp in OSS tests.
oss_hygiene_skip = {"goo" + "gle", ".git", ".ci" + "tc", "target", "node_modules", "__pycache__"}
for dp, dns, fns in os.walk(root):
    dns[:] = sorted(d for d in dns if d not in oss_hygiene_skip)
    for fn in sorted(fns):
        p = Path(dp) / fn
        if not p.is_file() or p.is_symlink():
            continue
        rel = p.relative_to(root).as_posix()
        low = fn.lower()
        if low.endswith((".orig", ".rej")):
            hygiene_errors.append(f"{rel}: stray merge/patch artifact (`{p.suffix}`)")
            continue
        if p.stat().st_size == 0 and fn not in (".gitkeep", "__init__.py"):
            if p.suffix.lower() in (".md", ".markdown", ".rst", ".txt"):
                hygiene_errors.append(f"{rel}: 0-byte doc file (truncated or empty)")

# Frozen legacy baseline for pre-existing Python `tempfile.mkdtemp(...)` calls missing `dir=`; 0 new allowed.
LEGACY_BARE_MKDTEMP_COUNTS = {
    "ui/tests/usage_quota_test.rs": 6,
    "ui/tests/view_spec_and_widget_frame_test.rs": 3,
}
py_mkdtemp_re = re.compile(r"\btempfile\.mkdtemp\s*\(([^)]*)\)")
rust_tmp_in_re = re.compile(r"\b(?:tempfile::tempdir_in|TempDir::new_in|fs::create_dir(?:_all)?)\s*\(\s*\"/tmp(?:/|\")")
js_mkdtemp_tmp_re = re.compile(r"""\bmkdtemp(?:Sync)?\s*\(\s*(?:['"`]/tmp|path\.join\(\s*['"`]/tmp|os\.tmpdir\()""")
tmp_env_tokens = ("SWARM_TMP_ROOT", "TEST_TMPDIR", "TMPDIR")

def ignore_fn_line_mask(clean_lines: list[str]) -> list[bool]:
    mask = [False] * len(clean_lines)
    i = 0
    while i < len(clean_lines):
        if re.search(r"#\[\s*ignore\b", clean_lines[i]):
            brace = 0
            seen_open = False
            j = i
            while j < len(clean_lines):
                mask[j] = True
                for ch in clean_lines[j]:
                    if ch == "{":
                        brace += 1
                        seen_open = True
                    elif ch == "}":
                        brace -= 1
                if seen_open and brace <= 0:
                    break
                j += 1
            i = j + 1
            continue
        i += 1
    return mask


for rel, raw_lines, clean_lines, tmask, is_test in rust_cache:
    bare_mkdtemp_lines: list[int] = []
    file_sets_py_tempdir = any("tempfile.tempdir" in l and any(t in l for t in tmp_env_tokens) for l in raw_lines)
    has_ignore = any("ignore" in l for l in clean_lines)
    imask = ignore_fn_line_mask(clean_lines) if has_ignore else None
    for idx, raw_line in enumerate(raw_lines):
        in_test_ctx = is_test or tmask[idx]
        if not in_test_ctx or (imask is not None and imask[idx]):
            continue
        if not file_sets_py_tempdir:
            for m_mk in py_mkdtemp_re.finditer(raw_line):
                if "dir=" not in m_mk.group(1):
                    bare_mkdtemp_lines.append(idx + 1)
        code_line = strip_line_comment(raw_line)
        if rust_tmp_in_re.search(code_line) and not any(t in raw_line for t in tmp_env_tokens):
            hygiene_errors.append(
                f"{rel}:{idx + 1}: hardcoded `/tmp` tempdir in test (honor SWARM_TMP_ROOT/TEST_TMPDIR or use tempfile::tempdir())"
            )
        if js_mkdtemp_tmp_re.search(code_line) and not any(t in raw_line for t in tmp_env_tokens):
            hygiene_errors.append(
                f"{rel}:{idx + 1}: hardcoded `/tmp` JS mkdtemp in test (honor SWARM_TMP_ROOT/TEST_TMPDIR)"
            )
    if bare_mkdtemp_lines:
        limit = LEGACY_BARE_MKDTEMP_COUNTS.get(rel, 0)
        if len(bare_mkdtemp_lines) > limit:
            hygiene_errors.append(
                f"{rel}:{bare_mkdtemp_lines[0]}: bare `tempfile.mkdtemp()` missing `dir=` honoring SWARM_TMP_ROOT|TEST_TMPDIR "
                f"({len(bare_mkdtemp_lines)} occurrence(s), limit {limit})"
            )

for test_dir_rel in ("verifiers", "ui/scripts", "eval"):
    tdir = root / test_dir_rel
    if not tdir.is_dir():
        continue
    for p in sorted(tdir.rglob("*")):
        if not p.is_file() or p.is_symlink():
            continue
        rel = p.relative_to(root).as_posix()
        if p.suffix == ".py" and ("test" in p.name or "/tests/" in rel):
            raw_text = p.read_text(encoding="utf-8", errors="ignore")
            if "tempfile.tempdir" in raw_text and any(t in raw_text for t in tmp_env_tokens):
                continue
            for idx, raw_line in enumerate(raw_text.splitlines(), 1):
                if raw_line.lstrip().startswith("#"):
                    continue
                for m_mk in py_mkdtemp_re.finditer(raw_line):
                    if "dir=" not in m_mk.group(1):
                        hygiene_errors.append(
                            f"{rel}:{idx}: bare `tempfile.mkdtemp()` missing `dir=` honoring SWARM_TMP_ROOT|TEST_TMPDIR"
                        )
        elif p.suffix == ".sh" and "test" in p.name:
            raw_text = p.read_text(encoding="utf-8", errors="ignore")
            has_tmp_base = any(t in raw_text for t in tmp_env_tokens)
            for idx, raw_line in enumerate(raw_text.splitlines(), 1):
                if raw_line.lstrip().startswith("#"):
                    continue
                if re.search(r"\bmktemp\s+-d\b", raw_line) and not has_tmp_base:
                    hygiene_errors.append(
                        f"{rel}:{idx}: bare `mktemp -d` in test script without SWARM_TMP_ROOT|TEST_TMPDIR|TMPDIR"
                    )

if hygiene_errors:
    for e in hygiene_errors:
        print(f"  ✗ {e}", file=sys.stderr)
    sys.exit(1)

print("  ✓ Hygiene hard checks passed (no argv secrets, allow(dead_code), placeholders, duplicate tests, 0-byte docs, *.orig/*.rej, or bare mkdtemp)")

# 7. Cross-plugin & store boundary checks via Cargo.toml + source scans
HELPER_LEAVES = frozenset({"store"})
STORE_FORBIDDEN = frozenset({
    "impromptu", "impromptu_ui", "impromptu_eval", "impromptu_models", "impromptu_knowledge", "impromptu_feedback", "impromptu_skills",
    "impromptu_shell", "impromptu_fs", "impromptu_gemini", "impromptu_compaction", "impromptu_cron",
    "impromptu_mcp", "impromptu_net", "impromptu_services", "impromptu_swarm", "impromptu_tape",
    "impromptu_telemetry", "impromptu_turn", "impromptu_workspace",
})
store_deps = parse_cargo_deps(store_dir / "Cargo.toml")
bad_store = sorted(store_deps & STORE_FORBIDDEN)
if bad_store:
    add_finding("boundary-store", "plugins/store/Cargo.toml", f"plugins/store must stay domain-agnostic; forbidden deps: {bad_store}")
for retired_rel in ("plugins/store_proto", "plugins/tags"):
    if (root / retired_rel).exists():
        add_finding("boundary-store", retired_rel, f"{retired_rel} was consolidated into plugins/store/ and must not exist")

# 7b. Zero rusqlite / clap / sqlite feature leaks in runtime crates & non-store plugins
store_toml = (store_dir / "Cargo.toml").read_text(encoding="utf-8") if (store_dir / "Cargo.toml").is_file() else ""
m_def = re.search(r"(?m)^default\s*=\s*\[([^\]]*)\]", store_toml)
if not m_def or m_def.group(1).strip():
    add_finding("boundary-store-sqlite", "plugins/store/Cargo.toml", "plugins/store must declare `default = []` (zero default rusqlite/clap)")
for gated_dep in ("rusqlite", "clap"):
    m_dep = re.search(rf"(?m)^{gated_dep}\s*=\s*\{{([^}}]*)\}}", store_toml)
    if m_dep and not re.search(r"optional\s*=\s*true", m_dep.group(1)):
        add_finding("boundary-store-sqlite", "plugins/store/Cargo.toml", f"plugins/store `{gated_dep}` must be `optional = true` gated behind `sqlite`")
    elif re.search(rf'(?m)^{gated_dep}\s*=\s*"', store_toml):
        add_finding("boundary-store-sqlite", "plugins/store/Cargo.toml", f"plugins/store `{gated_dep}` must be `optional = true` gated behind `sqlite`")
for runtime_toml_rel in (
    "core/Cargo.toml",
    "host/Cargo.toml",
    "imp/Cargo.toml",
    "ui/Cargo.toml",
    "ui/tmux/Cargo.toml",
    "eval/Cargo.toml",
):
    tp = root / runtime_toml_rel
    if tp.is_file():
        rdeps = parse_cargo_deps(tp)
        if "rusqlite" in rdeps:
            add_finding("boundary-store-deps", runtime_toml_rel, "runtime crate must not depend on `rusqlite`")
for runtime_build_rel in (
    "core/BUILD",
    "host/BUILD",
    "imp/BUILD",
    "ui/BUILD",
    "ui/tmux/BUILD",
    "plugins/skills/BUILD",
    "plugins/services/BUILD",
    "plugins/models/BUILD",
    "plugins/swarm/BUILD",
):
    bp = root / runtime_build_rel
    if bp.is_file():
        btxt = bp.read_text(encoding="utf-8")
        banned_store_re = (
            r"rusqlite|impromptu_store_proto|impromptu_tags"
            if runtime_build_rel == "imp/BUILD"
            else r"rusqlite|impromptu_store_sqlite|impromptu_store_proto|impromptu_tags"
        )
        if re.search(banned_store_re, btxt):
            add_finding("boundary-store-deps", runtime_build_rel, f"runtime BUILD file must not depend on `{banned_store_re}`")

# 7c. imp/ links 1P OSS plugins in-process strictly through `imp/src/builtins.rs` (over host::rpc),
# never directly depending on rusqlite/retired crates or leaking SQLite symbols outside `builtins.rs`.
for imp_manifest_rel in ("imp/Cargo.toml", "imp/BUILD"):
    mp = root / imp_manifest_rel
    if mp.is_file():
        mtxt = mp.read_text(encoding="utf-8")
        bad_imp = [
            c for c in ("impromptu_store_proto", "impromptu_tags", "rusqlite")
            if re.search(rf"\b{c}\b", mtxt)
        ]
        if bad_imp:
            add_finding("boundary-imp-plugins", imp_manifest_rel, f"imp/ must not depend on retired/raw-SQLite crates {bad_imp}")
        if imp_manifest_rel == "imp/Cargo.toml":
            if re.search(r"\bimpromptu_store_sqlite\b", mtxt):
                add_finding("boundary-imp-plugins", imp_manifest_rel, "imp/Cargo.toml must not declare a duplicate `impromptu_store_sqlite` alias; enable `features = [\"sqlite\"]` on `impromptu_store` and isolate SQLite symbols to `imp/src/builtins.rs`")
        else:
            for line in mtxt.splitlines():
                if re.match(r"^\s*impromptu_store\s*[.=]", line) and "sqlite" in line:
                    add_finding("boundary-imp-plugins", imp_manifest_rel, "imp/BUILD must keep `impromptu_store` on `default = []`; isolate SQLite to `impromptu_store_sqlite` for `imp/src/builtins.rs`")
imp_builtins_only_crates = (
    "impromptu_compaction", "impromptu_cron", "impromptu_feedback", "impromptu_fs",
    "impromptu_gemini", "impromptu_knowledge", "impromptu_mcp", "impromptu_models",
    "impromptu_net", "impromptu_shell", "impromptu_skills", "impromptu_store_sqlite",
    "SqliteStoreOpener", "SqliteBackend", "DefaultStoreOpener", "open_sqlite_store",
    "open_sqlite_in_memory", "compact_sqlite_store", "temp_sqlite",
    "impromptu_tape", "impromptu_telemetry", "impromptu_workspace",
)
if (imp_dir / "src").is_dir():
    for rs in sorted((imp_dir / "src").rglob("*.rs")):
        rel = rs.relative_to(root).as_posix()
        if rel == "imp/src/builtins.rs":
            continue
        clean = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
        leaked = [c for c in imp_builtins_only_crates if re.search(rf"\b{c}\b", clean)]
        if re.search(r"\bimpromptu_store::sqlite\b", clean):
            leaked.append("impromptu_store::sqlite")
        if leaked:
            add_finding("boundary-imp-plugins", rel, f"linked 1P plugin crates {leaked} may only be referenced from `imp/src/builtins.rs` (interact via host::rpc)")
# 7d. Wave 3 invariants: supervisor/lifecycle/nix stay out of imp/; plugins/swarm keeps store-free default & zero *Plugin/Guard/Trigger/Rule/RulePack
for retired_imp in ("imp/src/supervisor.rs", "imp/src/lifecycle.rs", "imp/src/lifecycle", "imp/tests/supervisor_test.rs", "imp/tests/lifecycle_test.rs", "imp/tests/node_watch_test.rs"):
    if (root / retired_imp).exists():
        add_finding("boundary-imp-swarm", retired_imp, f"{retired_imp} belongs in plugins/swarm/ and must not exist in imp/")
imp_cargo = root / "imp/Cargo.toml"
if imp_cargo.is_file() and re.search(r"(?m)^\s*nix\s*[.=]", imp_cargo.read_text(encoding="utf-8")):
    add_finding("boundary-imp-swarm", "imp/Cargo.toml", "imp/Cargo.toml must not depend on `nix`")
swarm_cargo = root / "plugins/swarm/Cargo.toml"
if swarm_cargo.is_file():
    sctxt = swarm_cargo.read_text(encoding="utf-8")
    if not re.search(r"(?m)^\s*default\s*=\s*\[\s*\]\s*$", sctxt):
        add_finding("boundary-swarm-store-free", "plugins/swarm/Cargo.toml", "plugins/swarm must declare `default = []` (store-free Spawn)")
    if not re.search(r"(?m)^\s*impromptu_store\s*=\s*\{[^}]*optional\s*=\s*true", sctxt):
        add_finding("boundary-swarm-store-free", "plugins/swarm/Cargo.toml", "plugins/swarm `impromptu_store` must be `optional = true` gated behind `store`")
    if re.search(r"\brusqlite\b", sctxt):
        add_finding("boundary-swarm-store-free", "plugins/swarm/Cargo.toml", "plugins/swarm must not depend on `rusqlite`")
ssdir = root / "plugins/swarm/src"
if ssdir.is_dir():
    for rs in sorted(ssdir.rglob("*.rs")):
        clean = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
        if (m := re.search(r"\bpub\s+(?:struct|enum|trait|type)\s+([A-Za-z0-9_]*(?:Plugin|Guard|Trigger|Rule|RulePack))\b", clean)):
            add_finding("boundary-swarm-naming", rs.relative_to(root).as_posix(), f"forbidden type name `{m.group(1)}` (use plain domain `core::Plugin` names)")
        if (m := re.search(r"\b(WorkspaceIsolator|IsolatedWorkspace)\b", clean)):
            add_finding("boundary-swarm-workspace", rs.relative_to(root).as_posix(), f"retired `{m.group(1)}` in plugins/swarm/src (delegate opt-in workspace creation via `workspace_create` in plugins/workspace/)")
ui_inspect_rs = ui_dir / "src/api_inspect.rs"
if ui_inspect_rs.is_file() and re.search(r"\bsimulate_scratch_commit\b", ui_inspect_rs.read_text(encoding="utf-8", errors="ignore")):
    add_finding("boundary-imp-plugins", "ui/src/api_inspect.rs", "ui/src/api_inspect.rs must call Store::simulate_scratch* RPC instead of direct simulate_scratch_commit")

plugin_names = {d.name for d in self_plugins}
for pdir in self_plugins:
    if pdir.name == "agent":
        continue
    pdeps = parse_cargo_deps(pdir / "Cargo.toml")
    allowed_bundle_deps = set()
    forbidden_high = ("impromptu", "impromptu_ui", "impromptu_eval", "impromptu_models")
    for high in forbidden_high:
        if high in pdeps:
            add_finding("boundary-plugin-coupling", f"plugins/{pdir.name}/Cargo.toml", f"lower-layer plugin depends on higher-layer `{high}`")
    for other in sorted(plugin_names - {pdir.name} - HELPER_LEAVES - {"agent"} - allowed_bundle_deps):
        if f"impromptu_{other}" in pdeps:
            add_finding("cross-plugin-import", f"plugins/{pdir.name}/Cargo.toml", f"cross-plugin dependency on `impromptu_{other}`")
    for rs in sorted((pdir / "src").rglob("*.rs")) if (pdir / "src").is_dir() else []:
        rel = rs.relative_to(root).as_posix()
        clean = strip_rust_literals_and_comments(rs.read_text(encoding="utf-8"))
        for lineno, line in enumerate(clean.splitlines(), 1):
            for other in plugin_names - {pdir.name} - HELPER_LEAVES - allowed_bundle_deps:
                if re.search(rf"\bimpromptu_{re.escape(other)}\b", line):
                    add_finding("cross-plugin-import", f"{rel}:{lineno}", f"cross-plugin reference to `{other}`")

# 8. Thin imp CLI & Agent = core + plugins checks
imp_bin = imp_dir / "src/bin/imp.rs"
if imp_bin.is_file():
    loc = len(imp_bin.read_text(encoding="utf-8").splitlines())
    if loc > 30:
        add_finding("imp-cli-thin", "imp/src/bin/imp.rs", f"imp/src/bin/imp.rs has {loc} LOC (> 30)")

agent_lib = imp_dir / "src/lib.rs"
if agent_lib.is_file():
    loc = len(agent_lib.read_text(encoding="utf-8").splitlines())
    if loc > 465:
        add_finding("agent-composition", "imp/src/lib.rs", f"imp/src/lib.rs has {loc} LOC (> 465)")

agent_impl_re = re.compile(r"\bimpl\b[^;]*\b(Model|Plugin|Func|Source)\s+for\b")
agent_hook_re = re.compile(r"\.(on|observe|source|tool)\(")
imp_wiring_dir = imp_dir / "src/wiring"
imp_check_paths = ["imp/src/lib.rs", "imp/src/wiring.rs"]
if imp_wiring_dir.is_dir():
    imp_check_paths.extend(
        p.relative_to(root).as_posix()
        for p in sorted(imp_wiring_dir.rglob("*.rs"))
        if p.name != "tests.rs"
    )
for rel_rs in imp_check_paths:
    p = root / rel_rs
    if not p.is_file():
        continue
    clean = strip_rust_literals_and_comments(p.read_text(encoding="utf-8"))
    for lineno, line in enumerate(clean.splitlines(), 1):
        if (m := agent_impl_re.search(line)):
            add_finding("agent-composition", f"{rel_rs}:{lineno}", f"non-plugin `impl {m.group(1)} for` in {rel_rs}")
        if rel_rs == "imp/src/lib.rs" and (m := agent_hook_re.search(line)):
            add_finding("agent-composition", f"{rel_rs}:{lineno}", f"inline Context hook `.{m.group(1)}(` in {rel_rs}")

# 9. ui/tmux minimality & domain purity
if tmux_dir.is_dir():
    if not (tmux_dir / "README.md").is_file() or (tmux_dir / "README.md").stat().st_size == 0:
        add_finding("tmux-minimality", "ui/tmux/README.md", "missing or empty ui/tmux/README.md")
    tmux_deps = parse_cargo_deps(tmux_dir / "Cargo.toml")
    if not (tmux_dir / "Cargo.toml").is_file():
        add_finding("tmux-minimality", "ui/tmux/Cargo.toml", "missing ui/tmux/Cargo.toml")
    else:
        for dep in sorted(tmux_deps):
            if dep.startswith("impromptu") or dep == "rusqlite":
                add_finding("tmux-minimality", "ui/tmux/Cargo.toml", f"forbidden dependency `{dep}` in standalone ui/tmux crate")
    tmux_domain_re = re.compile(r"\b(?:StoreBackend|SqliteBackend|TraceDb|ToolCall|AgentCli|SkillRecord|portable_pty|termios|pty)\b")
    tmux_src_loc = 0
    tmux_joined = []
    for rs in sorted((tmux_dir / "src").rglob("*.rs")) if (tmux_dir / "src").is_dir() else []:
        txt = rs.read_text(encoding="utf-8", errors="ignore")
        tmux_src_loc += len(txt.splitlines())
        tmux_joined.append(txt)
        if (dm := tmux_domain_re.search(txt)):
            add_finding("tmux-minimality", rs.relative_to(root).as_posix(), f"domain/terminal leakage `{dm.group(0)}` forbidden in ui/tmux")
    if tmux_src_loc > 1500:
        add_finding("tmux-minimality", "ui/tmux/src/", f"ui/tmux/src/ exceeds 1500 LOC budget ({tmux_src_loc})")
    tmux_html = tmux_dir / "assets" / "index.html"
    if not tmux_html.is_file():
        add_finding("tmux-minimality", "ui/tmux/assets/index.html", "missing ui/tmux/assets/index.html")
    else:
        html_txt = tmux_html.read_text(encoding="utf-8", errors="ignore")
        if len(html_txt.splitlines()) > 450:
            add_finding("tmux-minimality", "ui/tmux/assets/index.html", f"index.html exceeds 450 LOC budget ({len(html_txt.splitlines())})")
        if (dm := tmux_domain_re.search(html_txt)):
            add_finding("tmux-minimality", "ui/tmux/assets/index.html", f"domain/terminal leakage `{dm.group(0)}` in index.html")
    joined = "\n".join(tmux_joined)
    for req_tok in ("pub struct TmuxState", "pub enum TmuxCmd", "pub struct EventQueue", "pub fn event_matches", "pub struct TmuxEngine", "pub fn on<", "pub fn run(", "pub fn emit("):
        if req_tok not in joined:
            add_finding("tmux-minimality", "ui/tmux/src/", f"missing required structural/EventQueue contract `{req_tok}`")
    m_eng = re.search(r"pub struct TmuxEngine\s*\{([^}]*)\}", joined, re.DOTALL)
    if m_eng and re.search(r"\bpub\s+state\s*:", m_eng.group(1)):
        add_finding("tmux-minimality", "ui/tmux/src/", "TmuxEngine.state must stay private")

# 10. Frontend TypeScript-only, @imp/* SDK DAG, supply-chain & feature-map sync (#10a-#10g)
fe_roots = [ui_dir] + (sorted(plugins_dir.glob("*/assets")) if plugins_dir.is_dir() else [])
for fe_root in fe_roots:
    if not fe_root.is_dir():
        continue
    for js_file in sorted(p for p in fe_root.rglob("*") if p.is_file() and p.suffix in (".js", ".mjs", ".cjs", ".jsx")):
        rel = js_file.relative_to(root).as_posix()
        if any(seg in rel.split("/") for seg in ("node_modules", "target")):
            continue
        if js_file.suffix == ".js" and "/dist/" in f"/{rel}":
            hdr = (js_file.read_text(encoding="utf-8", errors="ignore").splitlines()[:1] or [""])[0]
            m_gen = re.match(r"^// Code generated by tsc from ([^\s]+\.ts)\. DO NOT EDIT\.$", hdr)
            if not m_gen:
                add_finding("frontend-esm", rel, "dist/ JS artifact missing tsc generated header")
            elif not (root / m_gen.group(1)).is_file():
                add_finding("frontend-esm", rel, f"orphaned dist/ JS artifact; missing `{m_gen.group(1)}`")
            continue
        add_finding("frontend-esm", rel, "hand-authored frontend JS/JSX is forbidden; use TypeScript (.ts/.tsx)")

build_fe = root / "ui" / "scripts" / "build_frontend.sh"
if build_fe.is_file() and (root / "tsconfig.json").is_file():
    if os.environ.get("TSC_BIN") or shutil.which("tsc"):
        fe_res = subprocess.run(["bash", str(build_fe), "--check", "--root", str(root)], capture_output=True, text=True)
        if fe_res.returncode != 0:
            lines = (fe_res.stderr or fe_res.stdout or "build_frontend.sh --check failed").strip().splitlines()
            add_finding("frontend-esm", "tsconfig.json", lines[-1] if lines else "build_frontend.sh --check failed")

# 10a: zero `: any`, zero `window.__IMP_` in pure SDK/core/widgets, pure SDK/core globals, & valid presets
for ts_root_rel in ("ui/sdk", "ui/core", "ui/widgets", "ui/components", "ui/assets"):
    ts_root = root / ts_root_rel
    if not ts_root.is_dir():
        continue
    for ts_file in sorted(ts_root.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if re.search(r":\s*any\b", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `: any` escape in frontend TypeScript")
            if ts_root_rel in ("ui/sdk", "ui/core", "ui/widgets") and re.search(r"window\.__IMP_", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "forbidden `window.__IMP_` global in ESM SDK/core/widget slice")
            if ts_root_rel in ("ui/sdk", "ui/core") and re.search(r"window\.(?:IMP_|TMUX_)", code):
                add_finding("frontend-esm", f"{rel}:{lineno}", "pure SDK/core layer must not touch `window.IMP_*` or `window.TMUX_*`")

ui_presets_dir = ui_dir / "presets"
if ui_presets_dir.is_dir():
    for vp in sorted(ui_presets_dir.glob("*.view.json")):
        rel = vp.relative_to(root).as_posix()
        try:
            vdata = json.loads(vp.read_text(encoding="utf-8"))
            if not isinstance(vdata, dict) or vdata.get("v") != 1 or not vdata.get("id") or not vdata.get("title"):
                add_finding("frontend-esm", rel, "ViewSpec preset must define `v: 1`, `id`, and `title`")
        except Exception as exc:
            add_finding("frontend-esm", rel, f"invalid ViewSpec JSON: {exc}")

# 10b: Layer DAG, pure SDK isolation, & zero dead stubs
ui_widgets_dir = ui_dir / "widgets"
if ui_widgets_dir.is_dir():
    resolved_widgets_dir = ui_widgets_dir.resolve()
    for widget_dir in sorted(d for d in ui_widgets_dir.iterdir() if d.is_dir()):
        for ts_file in sorted(widget_dir.rglob("*.ts")):
            rel = ts_file.relative_to(root).as_posix()
            txt = ts_file.read_text(encoding="utf-8", errors="ignore")
            for lineno, line in enumerate(txt.splitlines(), 1):
                m_imp = re.search(r"""from\s+['"]([^'"]+)['"]""", strip_line_comment(line))
                if not m_imp:
                    continue
                spec = m_imp.group(1)
                if spec.startswith("."):
                    target = (ts_file.parent / spec).resolve()
                    try:
                        rel_widget = target.relative_to(resolved_widgets_dir)
                        if rel_widget.parts and rel_widget.parts[0] != widget_dir.name:
                            add_finding("frontend-dag", f"{rel}:{lineno}", f"cross-widget import `{spec}` forbidden")
                    except ValueError:
                        pass
                elif "widgets/" in spec and f"widgets/{widget_dir.name}" not in spec:
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"cross-widget import `{spec}` forbidden")

resolved_assets_dir = (ui_dir / "assets").resolve()
for esm_layer in (ui_dir / "sdk", ui_dir / "core", ui_dir / "components", ui_dir / "widgets"):
    if not esm_layer.is_dir():
        continue
    for ts_file in sorted(esm_layer.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        for lineno, line in enumerate(ts_file.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            m_imp = re.search(r"""from\s+['"]([^'"]+)['"]""", strip_line_comment(line))
            if not m_imp:
                continue
            spec = m_imp.group(1)
            if spec.startswith("."):
                try:
                    (ts_file.parent / spec).resolve().relative_to(resolved_assets_dir)
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"ESM module must not import legacy `ui/assets/` (`{spec}`)")
                except ValueError:
                    pass
            elif "assets/" in spec:
                add_finding("frontend-dag", f"{rel}:{lineno}", f"ESM module must not import legacy `ui/assets/` (`{spec}`)")

ui_assets_dir = ui_dir / "assets"
if ui_assets_dir.is_dir():
    for ts_file in sorted(ui_assets_dir.glob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore").strip()
        if re.fullmatch(r"(?:/\*[\s\S]*?\*/\s*|//[^\n]*\n\s*)*\(\s*\(\s*\)\s*=>\s*\{\s*\}\s*\)\s*\(\s*\)\s*;?", txt):
            add_finding("frontend-dag", rel, "empty no-op stub in `ui/assets/` must be deleted")

LEGACY_UI_COMP_SHIMS = frozenset({"feedback_fab.ts", "feedback_canvas.ts", "feedback_modal.ts"})
LEGACY_UI_WINDOW_IMP_FILES = frozenset({"pull_to_refresh.ts"})
resolved_widgets_dir = ui_widgets_dir.resolve() if ui_widgets_dir.is_dir() else None
for sdk_or_comp in (ui_dir / "sdk", ui_dir / "components", ui_dir / "core"):
    if not sdk_or_comp.is_dir():
        continue
    is_core_layer = sdk_or_comp.name == "core"
    for ts_file in sorted(sdk_or_comp.rglob("*.ts")):
        if sdk_or_comp.name == "components" and ts_file.name in LEGACY_UI_COMP_SHIMS:
            continue
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if not is_core_layer:
                if re.search(r"window\.__IMP_", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure SDK/component layer must not read `window.__IMP_`")
                if ts_file.name not in LEGACY_UI_WINDOW_IMP_FILES and re.search(r"window\.IMP\b", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure SDK/component layer must not read `window.IMP`")
                if re.search(r"""fetch\(\s*['"]/api/""", code):
                    add_finding("frontend-dag", f"{rel}:{lineno}", "pure SDK/component layer must not call `/api/` directly")
            m_imp = re.search(r"""from\s+['"]([^'"]+)['"]""", code)
            if m_imp:
                spec = m_imp.group(1)
                if spec.startswith(".") and resolved_widgets_dir is not None:
                    target = (ts_file.parent / spec).resolve()
                    try:
                        target.relative_to(resolved_widgets_dir)
                        add_finding("frontend-dag", f"{rel}:{lineno}", f"Layer 2/3 pure SDK/component/core must not import Layer 4 widget `{spec}`")
                    except ValueError:
                        pass
                elif "widgets/" in spec:
                    add_finding("frontend-dag", f"{rel}:{lineno}", f"Layer 2/3 pure SDK/component/core must not import Layer 4 widget `{spec}`")

widget_sdk_dts = ui_dir / "sdk" / "widget_sdk.d.ts"
if widget_sdk_dts.is_file():
    dts_txt = widget_sdk_dts.read_text(encoding="utf-8")
    for mod_tok in ("@imp/tokens.css", "@imp/components", "@imp/motion", "@imp/store", "@imp/doors"):
        if mod_tok not in dts_txt:
            add_finding("frontend-dag", "ui/sdk/widget_sdk.d.ts", f"missing required SDK module `{mod_tok}`")

if (ui_dir / "assets" / "feed_scroll.ts").exists():
    add_finding("frontend-dag", "ui/assets/feed_scroll.ts", "retired legacy feed_scroll.ts; compose `<imp-message-feed>` from `@imp/components`")
channels_views_ts = ui_dir / "widgets" / "channels" / "channel_views.ts"
channels_md_ts = ui_dir / "widgets" / "channels" / "channel_markdown.ts"
if channels_views_ts.is_file():
    cv_txt = channels_views_ts.read_text(encoding="utf-8", errors="ignore")
    for req_prim in ("createList", "createItemRow", "createMessageFeed", "createFeed"):
        if req_prim not in cv_txt:
            add_finding("token-and-primitive-purity", "ui/widgets/channels/channel_views.ts", f"channels widget must compose `{req_prim}` from `@imp/components`")
if channels_md_ts.is_file():
    cmd_txt = channels_md_ts.read_text(encoding="utf-8", errors="ignore")
    if "renderPostMarkdown" not in cmd_txt:
        add_finding("token-and-primitive-purity", "ui/widgets/channels/channel_markdown.ts", "channel_markdown.ts must compose `renderPostMarkdown` from `@imp/components`")

# 10c: shell-generic (workspace shell & ui/shell/ must stay free of domain pane.kind branches)
for shell_root in (ui_dir / "shell", ui_dir / "core" / "workspace"):
    if shell_root.is_dir():
        for ts_file in sorted(shell_root.rglob("*.ts")):
            rel = ts_file.relative_to(root).as_posix()
            txt = ts_file.read_text(encoding="utf-8", errors="ignore")
            if re.search(r"""pane\.kind\s*===?\s*['"](?:slack-|model-|agent-|feedback|settings|pet)""", txt):
                add_finding("shell-generic", rel, f"{shell_root.relative_to(root).as_posix()}/ must not branch on domain-specific `pane.kind` literals")

# 10d: token-and-primitive-purity (zero rogue tablists, zero !important outside reduced-motion/legacy allowlist, zero raw #hex in ESM slices)
LEGACY_IMPORTANT_FILES = frozenset({
    "ui/components/feedback_canvas.ts",
    "ui/components/pull_to_refresh.ts",
    "ui/components/registry.ts",
})
LEGACY_HEX_FILES = frozenset({
    "ui/components/emoji_data.ts",
    "ui/components/feedback_canvas.ts",
    "ui/components/feedback_modal.ts",
    "ui/components/registry.ts",
})
TABLIST_ALLOW_FILES = frozenset({"ui/components/tabs.ts", "ui/components/emoji_picker.ts"})
for esm_sub in ("ui/sdk", "ui/core", "ui/widgets", "ui/components"):
    p_sub = root / esm_sub
    if not p_sub.is_dir():
        continue
    for ts_file in sorted(p_sub.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        txt = ts_file.read_text(encoding="utf-8", errors="ignore")
        for lineno, line in enumerate(txt.splitlines(), 1):
            code = strip_line_comment(line)
            if rel not in TABLIST_ALLOW_FILES and re.search(r"""role\s*[:=]\s*['"]tablist['"]""", code):
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "rogue `role=\"tablist\"` outside ui/components/tabs.ts")
            if rel not in LEGACY_IMPORTANT_FILES and "!important" in code:
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "forbidden `!important` in ESM UI source")
            if rel not in LEGACY_HEX_FILES and re.search(r"#[0-9a-fA-F]{3,8}\b", code):
                add_finding("token-and-primitive-purity", f"{rel}:{lineno}", "raw `#hex` color forbidden in ESM UI source; use `--imp-*`/`--sd-*` tokens")

tokens_css = ui_dir / "assets" / "tokens.css"
if tokens_css.is_file():
    reduced_motion_depth = 0
    for lineno, line in enumerate(tokens_css.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
        if reduced_motion_depth == 0 and "prefers-reduced-motion" in line:
            reduced_motion_depth = max(1, line.count("{") - line.count("}"))
            if "!important" in line:
                add_finding("token-and-primitive-purity", f"ui/assets/tokens.css:{lineno}", "`!important` only permitted inside `@media (prefers-reduced-motion: reduce)`")
            continue
        if "!important" in line and reduced_motion_depth == 0:
            add_finding("token-and-primitive-purity", f"ui/assets/tokens.css:{lineno}", "`!important` only permitted inside `@media (prefers-reduced-motion: reduce)`")
        if reduced_motion_depth > 0:
            reduced_motion_depth = max(0, reduced_motion_depth + line.count("{") - line.count("}"))
    for lineno, line in enumerate(tokens_css.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
        m_leak = re.search(r"\.(?:mobs|mdet|pg|mp|w-(?:usage|slack|settings|fb))-[A-Za-z0-9_-]+", line)
        if m_leak:
            add_finding("token-and-primitive-purity", f"ui/assets/tokens.css:{lineno}", f"feature-owned selector `{m_leak.group(0)}` must live in its owning feature/component stylesheet, not tokens.css")

# 10e: api-and-door-parity (DoorClass/confirmOneWay contract + zero raw fetch('/api/') in widgets/sdk/components + client<->server route parity)
doors_ts = ui_dir / "core" / "doors.ts"
store_client_ts = ui_dir / "core" / "store_client.ts"
if doors_ts.is_file():
    dtxt = doors_ts.read_text(encoding="utf-8", errors="ignore")
    for req_sym in ("TwoWay", "OneWay", "DoorClass", "clampTaintedManifest"):
        if req_sym not in dtxt:
            add_finding("api-and-door-parity", "ui/core/doors.ts", f"missing required door contract `{req_sym}`")
if store_client_ts.is_file():
    stxt = store_client_ts.read_text(encoding="utf-8", errors="ignore")
    if "confirmOneWay" not in stxt:
        add_finding("api-and-door-parity", "ui/core/store_client.ts", "store_client.ts must route OneWay mutations through confirmOneWay")

for esm_sub in ("ui/sdk", "ui/components", "ui/widgets", "ui/core/workspace", "ui/core/selection_bus", "ui/core/sse_mux"):
    p_sub = root / esm_sub
    if not p_sub.is_dir():
        continue
    for ts_file in sorted(p_sub.rglob("*.ts")):
        rel = ts_file.relative_to(root).as_posix()
        if rel == "ui/components/feedback_modal.ts":
            continue
        for lineno, line in enumerate(ts_file.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            code = strip_line_comment(line)
            if re.search(r"""\bfetch\s*\(\s*['"`]/api/""", code):
                add_finding("api-and-door-parity", f"{rel}:{lineno}", "direct `fetch('/api/...')` forbidden in SDK/components/widgets; route via `@imp/store` / host SDK")

server_api_routes = set()
for rs_file in sorted((ui_dir / "src").glob("*.rs")):
    server_api_routes.update(re.findall(r'\.route\(\s*"(/api/[^"]+)"', rs_file.read_text(encoding="utf-8", errors="ignore")))
if server_api_routes:
    for ts_sub in ("ui/sdk", "ui/core", "ui/components", "ui/widgets", "ui/assets"):
        p_sub = root / ts_sub
        if not p_sub.is_dir():
            continue
        for ts_file in sorted(p_sub.rglob("*.ts")):
            rel = ts_file.relative_to(root).as_posix()
            for lineno, line in enumerate(ts_file.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
                code = strip_line_comment(line)
                for m_api in re.finditer(r"""['"`](/api/[a-zA-Z0-9_/-]+)""", code):
                    c_route = m_api.group(1)
                    matched = any(
                        c_route == sr
                        or (
                            "{" in sr
                            and (
                                c_route == sr.split("{")[0].rstrip("/")
                                or c_route.startswith(sr.split("{")[0].rstrip("/") + "/")
                            )
                        )
                        or (c_route.endswith("/") and sr.startswith(c_route))
                        for sr in server_api_routes
                    )
                    if not matched:
                        add_finding("api-and-door-parity", f"{rel}:{lineno}", f"client references unknown server route `{c_route}`")

# 10f: feature-map-sync (developing-impromptu-ui SKILL + feature-map forward coverage & reverse path freshness)
ui_skill_md = root / "skills" / "developing-impromptu-ui" / "SKILL.md"
ui_fmap_md = root / "skills" / "developing-impromptu-ui" / "references" / "feature-map.md"
if not ui_skill_md.is_file() or not ui_fmap_md.is_file():
    add_finding("feature-map-sync", "skills/developing-impromptu-ui/", "missing SKILL.md or references/feature-map.md")
else:
    fmap_txt = ui_fmap_md.read_text(encoding="utf-8")
    for sub in ("sdk", "core", "widgets", "skills", "presets", "layouts"):
        sdir = ui_dir / sub
        if sdir.is_dir() and f"ui/{sub}/" not in fmap_txt:
            add_finding("feature-map-sync", "skills/developing-impromptu-ui/references/feature-map.md", f"missing inventory coverage for `ui/{sub}/`")
    if (ui_dir / "assets" / "tokens.css").is_file() and "ui/assets/tokens.css" not in fmap_txt:
        add_finding("feature-map-sync", "skills/developing-impromptu-ui/references/feature-map.md", "missing inventory coverage for `ui/assets/tokens.css`")
    ui_core_dir = ui_dir / "core"
    if ui_core_dir.is_dir():
        for core_sub in sorted(d.name for d in ui_core_dir.iterdir() if d.is_dir() and d.name != "dist"):
            if f"ui/core/{core_sub}/" not in fmap_txt:
                add_finding("feature-map-sync", "skills/developing-impromptu-ui/references/feature-map.md", f"missing core runtime module `ui/core/{core_sub}/`")
    if ui_widgets_dir.is_dir():
        for widget in sorted(d.name for d in ui_widgets_dir.iterdir() if d.is_dir()):
            if f"ui/widgets/{widget}/" not in fmap_txt:
                add_finding("feature-map-sync", "skills/developing-impromptu-ui/references/feature-map.md", f"missing widget slice `ui/widgets/{widget}/`")
    for m_path in re.finditer(r"`((?:ui|plugins|skills)/[a-zA-Z0-9_./-]+)`", fmap_txt):
        cited = m_path.group(1).rstrip("/")
        if "*" in cited or ".." in cited:
            continue
        if not (root / cited).exists():
            add_finding("feature-map-sync", "skills/developing-impromptu-ui/references/feature-map.md", f"stale cited path `{cited}` does not exist on disk")

# 10g: bundle-and-supply-chain (zero external CDN script/style imports; sealed WIDGET_FRAME_CSP; bundle size budget; zero networked package installs)
for sub_dir in (ui_dir / "assets", ui_dir / "components", ui_dir / "sdk", ui_dir / "core", ui_dir / "widgets", ui_dir / "skills", ui_dir / "tmux"):
    if not sub_dir.is_dir():
        continue
    for fpath in sorted(sub_dir.rglob("*")):
        if not fpath.is_file() or fpath.suffix not in (".ts", ".css", ".html"):
            continue
        rel = fpath.relative_to(root).as_posix()
        txt = fpath.read_text(encoding="utf-8", errors="ignore")
        if re.search(r"""(?:<script[^>]+src=|<link[^>]+href=|@import\s+url\(|from\s+)['"]https?://""", txt):
            add_finding("bundle-and-supply-chain", rel, "forbidden external http(s) script/stylesheet/module import")

assets_dist_bytes = sum(p.stat().st_size for p in (ui_dir / "assets" / "dist").glob("*.js")) if (ui_dir / "assets" / "dist").is_dir() else 0
if assets_dist_bytes > 600 * 1024:
    add_finding("bundle-and-supply-chain", "ui/assets/dist/", f"cold-boot assets bundle {assets_dist_bytes}B exceeds 600KiB budget")
sdk_core_dist_bytes = sum(
    p.stat().st_size
    for sub in ("sdk", "core")
    if (ui_dir / sub / "dist").is_dir()
    for p in (ui_dir / sub / "dist").glob("*.js")
)
if sdk_core_dist_bytes > 100 * 1024:
    add_finding("bundle-and-supply-chain", "ui/{sdk,core}/dist/", f"SDK/core ESM bundle {sdk_core_dist_bytes}B exceeds 100KiB budget")

sse_rs = ui_dir / "src" / "sse.rs"
if sse_rs.is_file():
    stxt = sse_rs.read_text(encoding="utf-8", errors="ignore")
    m_csp = re.search(r'const\s+WIDGET_FRAME_CSP[^=]*=\s*"([^"]+)"', stxt)
    if not m_csp or "default-src 'none'" not in m_csp.group(1) or "connect-src 'none'" not in m_csp.group(1):
        add_finding("bundle-and-supply-chain", "ui/src/sse.rs", "WIDGET_FRAME_CSP must enforce `default-src 'none'` and `connect-src 'none'`")

for script_dir in (root / "ui" / "scripts", root / "verifiers"):
    if not script_dir.is_dir():
        continue
    for sh in sorted(script_dir.glob("*.sh")):
        rel = sh.relative_to(root).as_posix()
        for lineno, line in enumerate(sh.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            s = line.split("#", 1)[0]
            if re.search(r"\b(?:npm\s+install|pip3?\s+install|cargo\s+install)\b|curl\s+[^|\n]*\|\s*(?:ba)?sh\b", s):
                # Ignore string patterns inside quoted echo/regex definitions
                if not re.search(r'^\s*(?:echo|printf)\b', s) and "re.search(" not in s:
                    add_finding("bundle-and-supply-chain", f"{rel}:{lineno}", "networked package install forbidden in build/verifier scripts")

idx_html = tmux_dir / "assets" / "index.html"
if idx_html.is_file():
    idx_txt = idx_html.read_text(encoding="utf-8", errors="ignore")
    for req_tok, msg in (
        ("--select-chev:", "index.html missing `--select-chev` custom property"),
        ("appearance: none", "index.html missing `appearance: none` on select"),
        ("select option", "index.html missing `select option` theme styling"),
    ):
        if req_tok not in idx_txt:
            add_finding("frontend-select", "ui/tmux/assets/index.html", msg)
    for theme in ("light", "dark"):
        m_dt = re.search(rf'html\[data-theme="{theme}"\]\s*\{{([^}}]+)\}}', idx_txt)
        if not m_dt or "--surface:" not in m_dt.group(1) or "--select-chev:" not in m_dt.group(1):
            add_finding("frontend-select", "ui/tmux/assets/index.html", f'html[data-theme="{theme}"] missing `--surface` or `--select-chev`')

# 10h: ui-cdp-coverage-and-guard (every ui/widgets/* & ui/core/* submodule has real headless Chrome CDP coverage, IMP_REQUIRE_CDP=1 fails closed, & full-UI sweep is wired)
WIDGET_CDP_TESTS = {
    "aux": ["aux_artifacts_test.rs"],
    "branches": ["thread_forking_test.rs"],
    "channels": ["channels_layout_test.rs", "channels_live_test.rs", "channels_mobile_test.rs"],
    "friction": ["friction_ui_test.rs"],
    "inbox": ["inbox_input_test.rs"],
    "onboarding": ["onboarding_ui_test.rs"],
    "agents": ["agent_manager_test.rs"],
    "bar": ["mobile_topbar_forehead_test.rs", "wave1_surface_cdp_test.rs", "wave1b_ui_test.rs"],
    "construction": ["construction_mode_test.rs", "full_ui_cdp_sweep_test.rs"],
    "feedback": ["feedback_modal_test.rs", "feedback_pane_test.rs", "feedback_test.rs"],
    "gallery": ["component_gallery_test.rs"],
    "impromptu": ["workspace_3win_test.rs", "view_spec_and_widget_frame_test.rs", "full_ui_cdp_sweep_test.rs"],
    "models": ["models_widget_test.rs", "model_detail_widget_test.rs", "models_reconciliation_cdp_test.rs"],
    "usage": ["usage_quota_test.rs", "full_ui_cdp_sweep_test.rs"],
    "store": ["workspace_3win_test.rs", "tmux_ui_cdp_nav_test.rs", "full_ui_cdp_sweep_test.rs"],
    "palette": ["shortcuts_omni_test.rs", "tmux_ui_cdp_nav_test.rs"],
    "pet": ["pet_widget_test.rs"],
    "plugin_graph": ["dynamic_plugins_test.rs", "agent_manager_test.rs", "full_ui_cdp_sweep_test.rs"],
    "projects": ["workspace_3win_test.rs", "select_styles_test.rs", "full_ui_cdp_sweep_test.rs"],
    "settings": ["settings_widget_test.rs", "feedback_pane_test.rs"],
}
CORE_SUB_CDP_TESTS = {
    "sse_mux": ["sse_mux_presence_test.rs"],
    "selection_bus": ["view_spec_and_widget_frame_test.rs"],
    "workspace": ["workspace_p3e_p4_test.rs", "tmux_ui_cdp_drag_layout_test.rs"],
}
ui_tests_dir = ui_dir / "tests"
for slice_root, slice_prefix, cdp_map in (
    (ui_widgets_dir, "ui/widgets", WIDGET_CDP_TESTS),
    (ui_dir / "core", "ui/core", CORE_SUB_CDP_TESTS),
):
    if not slice_root.is_dir():
        continue
    for mod in sorted(d.name for d in slice_root.iterdir() if d.is_dir() and d.name != "dist"):
        mapped = cdp_map.get(mod)
        if not mapped:
            add_finding("ui-cdp-coverage-and-guard", f"{slice_prefix}/{mod}/", f"UI module `{slice_prefix}/{mod}` has no mapped headless Chrome CDP test suite in verifiers/doctor.sh")
            continue
        has_real_cdp = False
        for tname in mapped:
            tp = ui_tests_dir / tname
            if not tp.is_file():
                add_finding("ui-cdp-coverage-and-guard", f"ui/tests/{tname}", f"mapped CDP test for `{slice_prefix}/{mod}` does not exist")
                continue
            ttxt = tp.read_text(encoding="utf-8", errors="ignore")
            if any(tok in ttxt for tok in ("run_cdp_python_script", "run_chrome_cdp", "run_seeded_cdp", "google-chrome")):
                has_real_cdp = True
        if not has_real_cdp:
            add_finding("ui-cdp-coverage-and-guard", f"{slice_prefix}/{mod}/", f"mapped test(s) {mapped} for `{slice_prefix}/{mod}` lack real headless Chrome CDP execution")

for helper_rel, req_toks in (
    ("ui/tests/common.rs", ("IMP_REQUIRE_CDP", "require_chrome_or_skip", "Some(77)")),
    ("ui/tests/impromptu_ui_common.rs", ("IMP_REQUIRE_CDP", "require_chrome_or_skip", "Some(77)")),
):
    hp = root / helper_rel
    if not hp.is_file():
        add_finding("ui-cdp-coverage-and-guard", helper_rel, "missing CDP test helper")
    else:
        htxt = hp.read_text(encoding="utf-8", errors="ignore")
        for tok in req_toks:
            if tok not in htxt:
                add_finding("ui-cdp-coverage-and-guard", helper_rel, f"fail-closed CDP helper missing `{tok}`")

if ui_tests_dir.is_dir():
    for rs in sorted(ui_tests_dir.glob("*_test.rs")):
        rel_t = rs.relative_to(root).as_posix()
        ttxt = rs.read_text(encoding="utf-8", errors="ignore")
        if re.search(r'Path::new\("/usr/bin/google-chrome"\)\.exists\(\)', ttxt):
            add_finding("ui-cdp-coverage-and-guard", rel_t, "raw `/usr/bin/google-chrome` exists() bypasses IMP_REQUIRE_CDP; use require_chrome_or_skip() / cdp_chrome_bin()")
        if re.search(r"if\s+not\s+chrome\s*:\s*(?:\n\s*print\([^\n]*\)\s*)?\n\s*sys\.exit\(0\)", ttxt):
            add_finding("ui-cdp-coverage-and-guard", rel_t, "silent `sys.exit(0)` on missing chrome bypasses IMP_REQUIRE_CDP; use `sys.exit(77)`")
        if re.search(r"except\s+(?:ImportError|Exception)[^\n]*:\s*\n\s*sys\.exit\(0\)", ttxt):
            add_finding("ui-cdp-coverage-and-guard", rel_t, "silent `sys.exit(0)` on missing websockets bypasses IMP_REQUIRE_CDP; use `sys.exit(77)`")

sweep_rs = ui_tests_dir / "full_ui_cdp_sweep_test.rs"
if not sweep_rs.is_file():
    add_finding("ui-cdp-coverage-and-guard", "ui/tests/full_ui_cdp_sweep_test.rs", "missing full-UI headless Chrome CDP sweep test")
else:
    stxt = sweep_rs.read_text(encoding="utf-8", errors="ignore")
    for surf in ("Projects", "Impromptu", "Project Work", "tasks_board", "Channels", "Agents", "Models", "Usage", "settingsBtn", "plugin-graph", "omni-btn", "IMP_FEEDBACK", "construction"):
        if surf not in stxt:
            add_finding("ui-cdp-coverage-and-guard", "ui/tests/full_ui_cdp_sweep_test.rs", f"full-UI CDP sweep missing surface check `{surf}`")
    for manifest in ("ui/Cargo.toml", "ui/BUILD"):
        mp = root / manifest
        if mp.is_file() and "full_ui_cdp_sweep_test" not in mp.read_text(encoding="utf-8", errors="ignore"):
            add_finding("ui-cdp-coverage-and-guard", manifest, "missing `full_ui_cdp_sweep_test` target entry")

test_sh = root / "verifiers" / "test.sh"
if test_sh.is_file():
    tstxt = test_sh.read_text(encoding="utf-8", errors="ignore")
    for tok in ("--ui", "--full-ui", "--include-quarantined", "IMP_REQUIRE_CDP=1", "full_ui_cdp_sweep_test"):
        if tok not in tstxt:
            add_finding("ui-cdp-coverage-and-guard", "verifiers/test.sh", f"verifier runner missing `{tok}` CDP enforcement")

# 10i (G3): ui-imp-class-coverage (.imp-* DOM classes & .imp-state-pill/.imp-dot/.imp-toast variants vs ui/**/*.css + inline styles)
if ui_dir.is_dir():
    css_chunks: list[str] = []
    for css_f in sorted(ui_dir.rglob("*.css")):
        if "/dist/" in css_f.as_posix():
            continue
        css_chunks.append(css_f.read_text(encoding="utf-8", errors="ignore"))
    ui_ts_sources: list[tuple[str, str]] = []
    for ts_f in sorted(ui_dir.rglob("*.ts")):
        rel_ts = ts_f.relative_to(root).as_posix()
        if "/dist/" in rel_ts or rel_ts.endswith(".d.ts") or rel_ts.startswith("ui/tests/"):
            continue
        txt_ts = ts_f.read_text(encoding="utf-8", errors="ignore")
        ui_ts_sources.append((rel_ts, txt_ts))
        css_chunks.append(txt_ts)

    combined_ui_css = "\n".join(css_chunks)
    defined_imp_single = set(re.findall(r"\.(imp-[a-zA-Z0-9_-]+)(?=[\s{:,.\>+~\[)])", combined_ui_css))
    defined_imp_compound = set(re.findall(r"\.(imp-[a-zA-Z0-9_-]+)\.([a-zA-Z0-9_-]+)(?=[\s{:,.\>+~\[)])", combined_ui_css))

    # Frozen baseline of existing semantic JS-hook/structural classes without standalone CSS rules (0 new allowed).
    BASELINE_UNSTYLED_IMP_CLASSES = frozenset({
        "imp-board-lane-count", "imp-btn-label", "imp-confirm-gate", "imp-md",
        "imp-md-channel", "imp-mf-shell", "imp-pill", "imp-popup-title",
        "imp-ptr-status-text", "imp-sandbox-frame", "imp-select", "imp-table-sort-icon",
    })
    # Frozen baseline of pre-existing missing .imp-state-pill.<state> variants on HEAD (0 new allowed).
    BASELINE_MISSING_STATE_PILLS = frozenset({
        ("ui/widgets/impromptu/catalog_views.ts", "done"),
        ("ui/widgets/impromptu/catalog_views.ts", "err"),
        ("ui/widgets/impromptu/catalog_views.ts", "open"),
        ("ui/widgets/impromptu/nodes_views.ts", "done"),
    })
    VARIANT_BASES = frozenset({"imp-state-pill", "imp-dot", "imp-toast"})

    dom_class_re = re.compile(
        r"""(?:className\s*\+?=\s*|\bclass\s*=\s*|classList\.(?:add|toggle|remove|contains)\s*\(\s*)(['"`])([^'"`]+)\1"""
    )
    classlist_multi_re = re.compile(
        r"""classList\.add\s*\(\s*(['"])(imp-(?:state-pill|dot|toast))\1\s*,\s*(['"])([a-zA-Z][a-zA-Z0-9_-]*)\3"""
    )
    create_badge_re = re.compile(r"createBadge\s*!?\s*\([^{;]*\{([^}]*)\}", re.DOTALL)
    create_dot_re = re.compile(r"createStatusDot\s*!?\s*\(([^);]+)\)")

    def _extract_returned_string_literals(expr: str) -> list[str]:
        expr = expr.strip()
        m_plain = re.fullmatch(r"""['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]""", expr)
        if m_plain:
            return [m_plain.group(1)]
        out: list[str] = []
        if "?" in expr:
            # Extract only ternary consequence/alternate branch string literals (never condition comparisons before `?`).
            after_q = expr.split("?", 1)[1]
            for seg in re.split(r"[?:]", after_q):
                seg = seg.strip()
                m_s = re.fullmatch(r"""['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]""", seg)
                if m_s:
                    out.append(m_s.group(1))
                else:
                    m_or = re.search(r"""\|\|\s*['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]\s*$""", seg)
                    if m_or:
                        out.append(m_or.group(1))
        else:
            m_or = re.search(r"""\|\|\s*['"]([a-zA-Z][a-zA-Z0-9_-]*)['"]\s*$""", expr)
            if m_or:
                out.append(m_or.group(1))
        return out

    for rel_ts, txt_ts in ui_ts_sources:
        lines_ts = txt_ts.splitlines()
        for lineno, line in enumerate(lines_ts, 1):
            code = strip_line_comment(line)
            for m_dom in dom_class_re.finditer(code):
                raw_val = m_dom.group(2)
                toks = [t.strip() for t in raw_val.split() if t.strip()]
                for t in toks:
                    if not t.startswith("imp-") or "$" in t or "{" in t or t.endswith("-"):
                        continue
                    if t not in defined_imp_single and t not in BASELINE_UNSTYLED_IMP_CLASSES:
                        add_finding(
                            "ui-imp-class-coverage",
                            f"{rel_ts}:{lineno}",
                            f"DOM class `.{t}` has no CSS rule in ui/**/*.css or inline widget styles",
                        )
                for ti, t in enumerate(toks):
                    if t in VARIANT_BASES and ti + 1 < len(toks):
                        nxt = toks[ti + 1]
                        if (
                            re.fullmatch(r"[a-zA-Z][a-zA-Z0-9_-]*", nxt)
                            and not nxt.startswith("imp-")
                            and (t, nxt) not in defined_imp_compound
                        ):
                            add_finding(
                                "ui-imp-class-coverage",
                                f"{rel_ts}:{lineno}",
                                f"state/variant class `.{t}.{nxt}` has no CSS rule in ui/**/*.css or inline widget styles",
                            )
            for m_cl in classlist_multi_re.finditer(code):
                base_c, var_c = m_cl.group(2), m_cl.group(4)
                if (base_c, var_c) not in defined_imp_compound:
                    add_finding(
                        "ui-imp-class-coverage",
                        f"{rel_ts}:{lineno}",
                        f"state/variant class `.{base_c}.{var_c}` has no CSS rule in ui/**/*.css or inline widget styles",
                    )

        for m_b in create_badge_re.finditer(txt_ts):
            body = m_b.group(1)
            if not re.search(r"""variant\s*:\s*['"]state['"]""", body):
                continue
            m_st = re.search(r"state\s*:\s*([^,}]+)", body)
            if not m_st:
                continue
            ln = txt_ts.count("\n", 0, m_b.start()) + 1
            for st in _extract_returned_string_literals(m_st.group(1)):
                if ("imp-state-pill", st) not in defined_imp_compound and (rel_ts, st) not in BASELINE_MISSING_STATE_PILLS:
                    add_finding(
                        "ui-imp-class-coverage",
                        f"{rel_ts}:{ln}",
                        f"state badge `.imp-state-pill.{st}` has no CSS rule in ui/**/*.css or inline widget styles",
                    )

        for m_d in create_dot_re.finditer(txt_ts):
            ln = txt_ts.count("\n", 0, m_d.start()) + 1
            for st in _extract_returned_string_literals(m_d.group(1)):
                if ("imp-dot", st) not in defined_imp_compound:
                    add_finding(
                        "ui-imp-class-coverage",
                        f"{rel_ts}:{ln}",
                        f"status dot `.imp-dot.{st}` has no CSS rule in ui/**/*.css or inline widget styles",
                    )

# 11. Harness structural invariants (#11a-#11k)
# 11a: boundary-imp-no-ui (core/, host/, plugins/*, and the `impromptu` lib must not depend on impromptu_ui/tmux;
# `imp/Cargo.toml` may declare `impromptu_ui` only as `optional = true` for the `imp` binary's embedded `imp ui` subcommand;
# {core,host}/src/config/ui.rs must stay deleted)
for cargo_rel in ["core/Cargo.toml", "host/Cargo.toml", "imp/Cargo.toml"] + sorted(
    p.relative_to(root).as_posix() for p in plugins_dir.glob("*/Cargo.toml") if p.is_file()
):
    cdeps = parse_cargo_deps(root / cargo_rel)
    for ui_dep in ("impromptu_ui", "impromptu_tmux"):
        if ui_dep in cdeps:
            if cargo_rel == "imp/Cargo.toml" and ui_dep == "impromptu_ui":
                imp_cargo_txt = (root / cargo_rel).read_text(encoding="utf-8", errors="ignore")
                if re.search(r'(?m)^\s*impromptu_ui\s*=\s*\{[^}]*\boptional\s*=\s*true\b[^}]*\}', imp_cargo_txt):
                    continue
            add_finding("boundary-imp-no-ui", cargo_rel, f"headless harness crate must not depend on `{ui_dep}`")
imp_build = imp_dir / "BUILD"
if imp_build.is_file():
    imp_lib_stanza = imp_build.read_text(encoding="utf-8", errors="ignore").split("rust_binary(", 1)[0]
    if "impromptu_ui" in imp_lib_stanza:
        add_finding("boundary-imp-no-ui", "imp/BUILD", "headless `impromptu` rust_library must not depend on `impromptu_ui`")
for cfg_parent_rel, cfg_parent in (("core", core_dir), ("host", host_dir)):
    if (cfg_parent / "src" / "config" / "ui.rs").exists():
        add_finding("boundary-imp-no-ui", f"{cfg_parent_rel}/src/config/ui.rs", f"UI server config must not live in {cfg_parent_rel}/src/config/ui.rs")

# 11b: boundary-provider-neutral (OSS kernel/host/models/store/ui must stay free of hardcoded vendor endpoint URLs)
vendor_url_re = re.compile(r'https://(?:generativelanguage\.googleapis\.com|api\.openai\.com|api\.anthropic\.com)')
VENDOR_URL_ALLOWLIST = frozenset()
for src_top_rel in ("core/src", "host/src", "imp/src", "plugins/models/src", "plugins/store/src", "plugins/swarm/src", "ui/src"):
    sdir = root / src_top_rel
    if not sdir.is_dir():
        continue
    for rs in sorted(sdir.rglob("*.rs")):
        rel = rs.relative_to(root).as_posix()
        if rel in VENDOR_URL_ALLOWLIST:
            continue
        clean_raw = rs.read_text(encoding="utf-8", errors="ignore")
        lines = clean_raw.splitlines()
        tmask = cfg_test_line_mask(strip_rust_literals_and_comments(clean_raw).splitlines())
        for idx, raw_line in enumerate(lines):
            if tmask[idx]:
                continue
            code_part = strip_line_comment(raw_line)
            m_url = vendor_url_re.search(code_part)
            if m_url:
                add_finding("boundary-provider-neutral", f"{rel}:{idx + 1}", f"hardcoded model-vendor URL `{m_url.group(0)}` forbidden in OSS core/host/models/store/ui")
for ui_sub in ("widgets", "core", "components", "sdk", "features"):
    ui_sub_dir = ui_dir / ui_sub
    if not ui_sub_dir.is_dir():
        continue
    for f in sorted(ui_sub_dir.rglob("*")):
        if not (f.is_file() and f.suffix in (".ts", ".js")):
            continue
        rel = f.relative_to(root).as_posix()
        for idx, raw_line in enumerate(f.read_text(encoding="utf-8", errors="ignore").splitlines()):
            m_url = vendor_url_re.search(strip_line_comment(raw_line))
            if m_url:
                add_finding("boundary-provider-neutral", f"{rel}:{idx + 1}", f"hardcoded model-vendor URL `{m_url.group(0)}` forbidden in ui/{ui_sub}/")

# 11c: boundary-env-channel (ratcheted post-H2a: block any NEW cross-crate IMP_* env var sprawl)
BASELINE_CROSS_CRATE_IMP_ENV = frozenset({
    "IMP_AGENT_ID", "IMP_CONFIG_PATH", "IMP_DIE_WITH_PARENT",
    "IMP_FS_HOT_RELOAD", "IMP_FS_WATCH_PATHS", "IMP_HEADLESS", "IMP_PARENT_AGENT_ID",
    "IMP_PRINCIPAL", "IMP_REPO_ROOT", "IMP_SPAWN_DEPTH", "IMP_STATE_DIR",
    "IMP_STORE_ADMIN_TOKEN", "IMP_STORE_AUTH_TOKEN", "IMP_STORE_PATH",
    "IMP_STORE_TARGET", "IMP_TAPE_MODEL", "IMP_UI_AUTH_TOKEN",
})
env_var_crates: dict[str, set[str]] = {}
crate_scan_dirs = [
    ("core", core_dir / "src"),
    ("host", host_dir / "src"),
    ("imp", imp_dir / "src"),
    ("ui", ui_dir / "src"),
] + [
    (f"plugins/{p.name}", p / "src") for p in self_plugins if (p / "src").is_dir()
]
for cname, cdir in crate_scan_dirs:
    if not cdir.is_dir():
        continue
    for rs in cdir.rglob("*.rs"):
        txt = rs.read_text(encoding="utf-8", errors="ignore")
        for ev in re.findall(r'"(IMP_[A-Z0-9_]+)"', txt):
            env_var_crates.setdefault(ev, set()).add(cname)
for ev, cset in sorted(env_var_crates.items()):
    if len(cset) >= 2 and ev not in BASELINE_CROSS_CRATE_IMP_ENV:
        add_finding("boundary-env-channel", ev, f"new cross-crate IMP_* env var across {sorted(cset)}; pass via typed HelloParams instead")

# 11d: plugin-manifest-sync (single-source [capabilities] + rpc_version=1 + explicit tool doors + zero boilerplate rpc.rs)
def _parse_manifest_toml(pt: Path) -> dict | None:
    ptxt = pt.read_text(encoding="utf-8", errors="ignore")
    if tomllib is None:
        return None
    try:
        return tomllib.loads(ptxt)
    except Exception as exc:
        add_finding("plugin-manifest-sync", pt.relative_to(root).as_posix(), f"invalid TOML in plugin.toml: {exc}")
        return None


def _is_hot_callback_pattern(pat: str) -> bool:
    return pat in ("*", "model.chunk", "model.thought", "trace.*") or pat.startswith(("step.", "tool."))


for pdir in self_plugins:
    if pdir.name != "store" and (pdir / "src/rpc.rs").is_file():
        add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/src/rpc.rs", "boilerplate per-plugin src/rpc.rs must remain deleted; use core::plugin::PluginBuilder")
    pt = pdir / "plugin.toml"
    if pt.is_file():
        mdata = _parse_manifest_toml(pt)
        if isinstance(mdata, dict):
            caps = mdata.get("capabilities")
            if isinstance(caps, dict):
                emit_allow = caps.get("emit_allow")
                if isinstance(emit_allow, list) and "*" in emit_allow:
                    add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/plugin.toml", "wildcard `emit_allow = [\"*\"]` violates least privilege")
            if mdata.get("cmd"):
                if not isinstance(caps, dict):
                    add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/plugin.toml", "runnable plugin.toml must declare single-source `[capabilities]`")
                if mdata.get("rpc_version") != 1:
                    add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/plugin.toml", "runnable plugin.toml must declare `rpc_version = 1`")
                if mdata.get("handshake") is not True:
                    add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/plugin.toml", "runnable plugin.toml must declare `handshake = true`")
            for tool in mdata.get("tools", []) if isinstance(mdata.get("tools"), list) else []:
                if not isinstance(tool, dict):
                    continue
                tname = str(tool.get("name", "<unknown>"))
                if tool.get("door") not in ("read", "two_way", "one_way"):
                    add_finding("plugin-manifest-sync", f"plugins/{pdir.name}/plugin.toml", f"[[tools]] '{tname}' must declare explicit `door`")
imp_default_cfg = imp_dir / "src/default_config.rs"
if imp_default_cfg.is_file():
    dtxt = imp_default_cfg.read_text(encoding="utf-8", errors="ignore")
    if re.search(r'oop_toml:\s*"[^"]*(?:allow|emit_allow)\s*=', dtxt):
        add_finding("plugin-manifest-sync", "imp/src/default_config.rs", "duplicated capability lists forbidden in default_config.rs; declare in plugin.toml [capabilities]")
imp_wiring_paths = [imp_dir / "src/wiring.rs"]
if (imp_dir / "src/wiring").is_dir():
    imp_wiring_paths.extend(
        p for p in sorted((imp_dir / "src/wiring").rglob("*.rs")) if p.name != "tests.rs"
    )
for imp_wiring in imp_wiring_paths:
    if imp_wiring.is_file():
        wtxt = imp_wiring.read_text(encoding="utf-8", errors="ignore")
        if "has_background_children_except" in wtxt or "has_plugin(" in wtxt:
            rel_w = imp_wiring.relative_to(root).as_posix()
            add_finding("plugin-manifest-sync", rel_w, "hardcoded plugin-name background allowlist forbidden; use HelloReply.has_background_source")
root_cargo = root / "Cargo.toml"
if root_cargo.is_file():
    rtxt = root_cargo.read_text(encoding="utf-8", errors="ignore")
    if '"plugins/*"' not in rtxt:
        add_finding("plugin-manifest-sync", "Cargo.toml", "workspace members must use `\"plugins/*\"` glob so new plugins do not collide on Cargo.toml")

# 11d2: plugin-contract-graph (strict cross-plugin contract check across Agent + Store scopes:
#       duplicate owners, missing requires/<scheme>://, dangling on, orphan domain emits, and
#       dangling/orphan state keys; zero consumer-callback-as-producer fallback)
def _evt_match(pat: str, top: str) -> bool:
    if pat == "*":
        return not top.startswith("trace.")
    if pat == top:
        return True
    if pat.endswith(".*"):
        return top.startswith(pat[:-1])
    if pat.startswith("*."):
        return top.endswith(pat[1:])
    return False

def _evt_overlap(a: str, b: str) -> bool:
    return _evt_match(a, b) or _evt_match(b, a) or (
        (a.endswith(".*") and b.startswith("*.")) or (b.endswith(".*") and a.startswith("*."))
    )

def _sk_overlap(a: str, b: str) -> bool:
    if a == b:
        return True
    if a.endswith("*") and b.endswith("*"):
        return a[:-1].startswith(b[:-1]) or b[:-1].startswith(a[:-1])
    if a.endswith("*"):
        return b.startswith(a[:-1])
    if b.endswith("*"):
        return a.startswith(b[:-1])
    return False

def _is_graph_sk(k: str) -> bool:
    return k in ("nodes", "edges", "events") or k.startswith(
        ("node:", "node?", "nodes?", "edge:", "edge?", "edges?", "event:", "event?", "events?", "tag_entries:", "table:")
    )

_contract_groups = []
for pdir in self_plugins:
    pt = pdir / "plugin.toml"
    if not pt.is_file():
        continue
    mdata = _parse_manifest_toml(pt)
    if not isinstance(mdata, dict):
        continue
    rel_pt = f"plugins/{pdir.name}/plugin.toml"
    pscope = str(mdata.get("scope", "agent")).strip().lower() or "agent"
    pname = str(mdata.get("name", pdir.name)).strip()
    gs = mdata.get("groups")
    owned_tbls = [str(t.get("name", "")).strip() for t in (mdata.get("tables") or []) if isinstance(t, dict) and t.get("columns")]
    widgets = [w for w in (mdata.get("widgets") or []) if isinstance(w, dict)]
    if not (isinstance(gs, list) and gs):
        on_list = [str(x).strip() for x in (mdata.get("consumes") or [])]
        on_list += [str(cb.get("pattern", "")).strip() for cb in (mdata.get("callbacks") or []) + (mdata.get("events") or []) if isinstance(cb, dict) and cb.get("pattern")]
        sk = mdata.get("state_keys") if isinstance(mdata.get("state_keys"), dict) else {}
        _contract_groups.append({
            "rel": rel_pt, "name": pname, "scope": pscope,
            "enabled": bool(mdata.get("default_enabled", True)),
            "requires": [str(x).strip() for x in (mdata.get("requires") or [])],
            "schemes": [str(x).strip().removesuffix("://").lower() for x in (mdata.get("emit_schemes") or []) if str(x).strip()],
            "tools": [str(t.get("name", "")).strip() for t in (mdata.get("tools") or []) if isinstance(t, dict) and t.get("name")],
            "tables": owned_tbls, "widgets": widgets,
            "on": on_list,
            "emits": [str(x).strip() for x in (mdata.get("emits") or [])],
            "lifecycle": [str(x).strip() for x in (mdata.get("lifecycle_emits") or [])],
            "sr": [str(x).strip() for x in (sk.get("read") or []) + (sk.get("reads") or []) if str(x).strip()],
            "sw": [str(x).strip() for x in (sk.get("write") or []) + (sk.get("writes") or []) if str(x).strip()],
        })
    else:
        primary = pname if any(isinstance(g, dict) and g.get("name") == pname for g in gs) else (gs[0].get("name") if isinstance(gs[0], dict) else "")
        for g in gs:
            if not isinstance(g, dict):
                continue
            gname = str(g.get("name", "")).strip()
            gscope = str(g.get("scope") or pscope).strip().lower() or "agent"
            is_prim = gname == primary
            on_list = [str(x).strip() for x in (g.get("on") or [])]
            on_list += [str(cb.get("pattern", "")).strip() for cb in (g.get("callbacks") or []) if isinstance(cb, dict) and cb.get("pattern")]
            _contract_groups.append({
                "rel": rel_pt, "name": gname, "scope": gscope,
                "enabled": bool(g.get("default_enabled", True)),
                "requires": [str(x).strip() for x in (g.get("requires") or [])],
                "schemes": [str(x).strip().removesuffix("://").lower() for x in (g.get("emit_schemes") or []) if str(x).strip()],
                "tools": [str(x).strip() for x in (g.get("tools") or []) if str(x).strip()],
                "tables": owned_tbls if is_prim else [], "widgets": widgets if is_prim else [],
                "on": on_list,
                "emits": [str(x).strip() for x in (g.get("emits") or [])],
                "lifecycle": [str(x).strip() for x in (g.get("lifecycle_emits") or [])],
                "sr": [str(x).strip() for x in (g.get("state_reads") or []) if str(x).strip()],
                "sw": [str(x).strip() for x in (g.get("state_writes") or []) if str(x).strip()],
            })

_KERNEL_EVTS = ("app.start", "app.shutdown", "shutdown", "interrupt", "steer", "external", "trace.*")
_HOST_EVTS = ("tool.call", "tool.done", "ui.open", "input.responded")
_store_emits_wake = any(
    g["scope"] == "store" and g["enabled"] and any(_evt_overlap(t, "wake.deliver") for t in g["emits"] + g["lifecycle"])
    for g in _contract_groups
)
_agent_consumes_store_ev = any(
    g["scope"] == "agent" and g["enabled"] and any(p != "*" and _evt_overlap(p, "store.event") for p in g["on"])
    for g in _contract_groups
)
for _sc in ("agent", "store"):
    _en = [g for g in _contract_groups if g["scope"] == _sc and g["enabled"]]
    _names = {g["name"] for g in _en}
    _tool_own, _tbl_own, _sch_own = {}, {}, {}
    for g in _en:
        for t in g["tools"]:
            if t in _tool_own:
                add_finding("plugin-contract-graph", g["rel"], f"duplicate tool '{t}' in scope '{_sc}' ('{_tool_own[t]}' and '{g['name']}')")
            _tool_own[t] = g["name"]
        for tb in g["tables"]:
            if tb in _tbl_own:
                add_finding("plugin-contract-graph", g["rel"], f"duplicate table owner '{tb}' in scope '{_sc}' ('{_tbl_own[tb]}' and '{g['name']}')")
            _tbl_own[tb] = g["name"]
        for sch in g["schemes"]:
            if sch in _sch_own:
                add_finding("plugin-contract-graph", g["rel"], f"duplicate emit scheme '{sch}://' in scope '{_sc}' ('{_sch_own[sch]}' and '{g['name']}')")
            _sch_own[sch] = g["name"]
    _prods = [t for g in _en for t in g["emits"] + g["lifecycle"] if t] + list(_KERNEL_EVTS)
    if _sc == "agent":
        _prods += list(_HOST_EVTS) + (["store.event"] if _store_emits_wake else [])
    for g in _en:
        for req in g["requires"]:
            if not req:
                add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' has empty requires entry")
            elif req.endswith("://"):
                if req[:-3].lower() not in _sch_own:
                    add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) requires missing emit scheme '{req}'")
            elif req not in _names:
                add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) requires missing plugin '{req}'")
        for pat in dict.fromkeys(g["on"]):
            if not pat:
                add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) declares empty on/consumes pattern")
            elif pat != "*" and not any(_evt_overlap(pat, pr) for pr in _prods):
                add_finding("plugin-contract-graph", g["rel"], f"dangling on: group '{g['name']}' ({_sc}) subscribes to '{pat}' with no enabled producer")
        for top in dict.fromkeys(g["emits"]):
            if not top:
                add_finding("plugin-contract-graph", g["rel"], f"group '{g['name']}' ({_sc}) declares empty emits topic")
                continue
            if top.startswith("trace.") or top in g["lifecycle"] or any(_evt_overlap(k, top) for k in _KERNEL_EVTS):
                continue
            if _sc == "store" and _evt_overlap("wake.deliver", top) and _agent_consumes_store_ev:
                continue
            peer_ok = any(_evt_overlap(p, top) for o in _en if o["name"] != g["name"] for p in o["on"] if p and p != "*")
            wid_ok = any(_evt_overlap(s, top) for o in _en for w in o["widgets"] for s in (w.get("subscribes") or []) if s and s != "*")
            if not peer_ok and not wid_ok:
                add_finding("plugin-contract-graph", g["rel"], f"orphan emit: group '{g['name']}' ({_sc}) emits '{top}' with no enabled subscriber")
        for rk in dict.fromkeys(g["sr"]):
            if not _is_graph_sk(rk) and not any(_sk_overlap(rk, wk) for w in _en for wk in w["sw"] if not _is_graph_sk(wk)):
                add_finding("plugin-contract-graph", g["rel"], f"dangling state key: group '{g['name']}' ({_sc}) reads '{rk}' with no enabled writer")
        for wk in dict.fromkeys(g["sw"]):
            if not _is_graph_sk(wk) and not any(_sk_overlap(wk, rk) for r in _en for rk in r["sr"] if not _is_graph_sk(rk)):
                add_finding("plugin-contract-graph", g["rel"], f"orphan state key: group '{g['name']}' ({_sc}) writes '{wk}' with no enabled reader")

# 11e: perf-callback-state-view (block NEW include_state = true plugins & hot-path state = "full" callbacks)
has_state_view = any(
    (d / "src").is_dir() and any(
        "enum StateView" in p.read_text(encoding="utf-8", errors="ignore")
        for p in (d / "src").rglob("*.rs")
    )
    for d in (core_dir, host_dir)
)
LEGACY_INCLUDE_STATE_PLUGINS = frozenset() if has_state_view else frozenset({"compaction", "cron", "shell", "skills", "tape"})
for pdir in self_plugins:
    pt = pdir / "plugin.toml"
    if not pt.is_file():
        continue
    mdata = _parse_manifest_toml(pt)
    if not isinstance(mdata, dict):
        continue
    for cb in mdata.get("callbacks", []) if isinstance(mdata.get("callbacks"), list) else []:
        if not isinstance(cb, dict):
            continue
        pat = str(cb.get("pattern", ""))
        inc = cb.get("include_state") is True
        st = cb.get("state")
        if inc and pdir.name not in LEGACY_INCLUDE_STATE_PLUGINS:
            add_finding("perf-callback-state-view", f"plugins/{pdir.name}/plugin.toml", f"callback '{pat}' must not set `include_state = true`; use StateView/event payload")
        is_legacy_tape_trace = (not has_state_view) and pdir.name == "tape" and pat == "trace.*"
        if not is_legacy_tape_trace and _is_hot_callback_pattern(pat) and (inc or st == "full"):
            add_finding("perf-callback-state-view", f"plugins/{pdir.name}/plugin.toml", f"hot-path callback '{pat}' must not set `state = \"full\"` or `include_state = true`")

# 11f: boundary-store-domain (freeze domain-free plugins/store/src/*.rs substrate; forbid domain modules or *_to_ui_json)
FROZEN_STORE_SRC_FILES = frozenset({
    "bin/cli.rs", "bin/impromptu_store.rs", "bin/store.rs",
    "adapter.rs", "backend.rs",
    "daemon.rs", "hooks.rs", "lib.rs", "memory.rs", "orm.rs",
    "plugin_bridge.rs", "policy.rs", "pubsub.rs", "rpc.rs", "rpc_backend.rs",
    "rpc_server.rs", "scratch.rs", "sqlite.rs", "sqlite_orm.rs", "sqlite_util.rs",
    "store.rs", "tags.rs", "tools.rs", "watcher.rs",
})
if (store_dir / "src").is_dir():
    for rs in sorted((store_dir / "src").rglob("*.rs")):
        rel_store = rs.relative_to(store_dir / "src").as_posix()
        if rel_store not in FROZEN_STORE_SRC_FILES:
            add_finding("boundary-store-domain", f"plugins/store/src/{rel_store}", "new domain table/module forbidden in plugins/store/src/; put in owning plugin")
        if "_to_ui_json" in rs.read_text(encoding="utf-8", errors="ignore"):
            add_finding("boundary-store-domain", f"plugins/store/src/{rel_store}", "`*_to_ui_json` UI formatting helper forbidden in plugins/store/src/")
if (store_dir / "assets").exists():
    add_finding("boundary-store-domain", "plugins/store/assets", "UI widget assets forbidden in plugins/store/; put in ui/")

# 11g: security-door-class (DoorClass policy enforcement + ban networked package installs in scripts/verifiers)
if any(
    (d / "src").is_dir() and any("enum DoorClass" in p.read_text(encoding="utf-8", errors="ignore") for p in (d / "src").rglob("*.rs"))
    for d in (core_dir, host_dir)
):
    policy_dir = root / "plugins" / "services" / "src" / "policy"
    policy_label = "plugins/services/src/policy/"
    policy_files = (
        [p for p in sorted(policy_dir.rglob("*.rs")) if p.is_file() and p.name != "tests.rs"]
        if policy_dir.is_dir()
        else []
    )
    if not policy_files or not any("DoorClass" in p.read_text(encoding="utf-8", errors="ignore") for p in policy_files):
        add_finding("security-door-class", policy_label, f"ToolPolicy in {policy_label} must enforce DoorClass")
net_pkg_install_re = re.compile(
    r"(?:^|[;&|(]\s*|\b(?:then|do|else)\s+)(?:"
    r"npm\s+(?:install|i|ci)\b|"
    r"npx\b(?!\s+--no-install\b)|"
    r"pnpm\s+(?:install|add|dlx)\b|"
    r"yarn\s+(?:add|install)\b|"
    r"(?:uv\s+)?pip3?\s+install\b|"
    r"(?:curl|wget)\b[^|\n]*\|\s*(?:ba)?sh\b"
    r")"
)
for sdir_name in ("ui/scripts", "verifiers"):
    sdir = root / sdir_name
    if not sdir.is_dir():
        continue
    for shf in sorted(sdir.glob("*.sh")):
        if shf.name == "doctor.sh":
            continue
        rel_sh = shf.relative_to(root).as_posix()
        for idx, raw_line in enumerate(shf.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            stripped = raw_line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            if net_pkg_install_re.search(stripped):
                add_finding("security-door-class", f"{rel_sh}:{idx}", "networked package install forbidden in build/verifier scripts (use internal packages)")

# 11h: docs-skill-paths (all repo-relative paths cited in developing-impromptu* and ui/skills/**/*.md exist on disk; 0 dead refs)
SKILL_PATH_ROOTS = ("core", "host", "imp", "plugins", "ui", "eval", "skills", "verifiers")
dead_skill_refs = ("plugins/agent", "plugins/config", "impromptu_config")
skill_md_targets = [
    root / "skills" / "developing-impromptu" / "SKILL.md",
    root / "skills" / "developing-impromptu-ui" / "SKILL.md",
    root / "skills" / "developing-impromptu-ui" / "references" / "feature-map.md",
]
if (root / "ui" / "skills").is_dir():
    skill_md_targets.extend(sorted((root / "ui" / "skills").rglob("*.md")))
for smd in skill_md_targets:
    if not smd.is_file():
        add_finding("docs-skill-paths", smd.relative_to(root).as_posix(), "missing skill/feature-map file")
        continue
    rel_md = smd.relative_to(root).as_posix()
    for lineno, line in enumerate(smd.read_text(encoding="utf-8").splitlines(), 1):
        for dead in dead_skill_refs:
            if dead in line:
                add_finding("docs-skill-paths", f"{rel_md}:{lineno}", f"dead legacy reference `{dead}`")
        if "[planned" in line.lower():
            continue
        for tok in re.findall(r"`([A-Za-z0-9_./-]+)`", line):
            if "*" in tok or tok.endswith("..."):
                continue
            head = tok.split("/", 1)[0]
            if head in SKILL_PATH_ROOTS and "/" in tok:
                cand = root / tok.rstrip("/")
                if not cand.exists():
                    add_finding("docs-skill-paths", f"{rel_md}:{lineno}", f"cited path `{tok}` does not exist on disk")

# 11i: ui-skills-inventory-sync (shipped ui/skills/ + feature-map.md stay in lockstep with components, widgets, layouts & presets)
feature_map_md = root / "skills" / "developing-impromptu-ui" / "references" / "feature-map.md"
create_layout_md = root / "ui" / "skills" / "create-layout" / "SKILL.md"
ui_widgets_md = root / "ui" / "skills" / "ui-widgets" / "SKILL.md"
api_skills_rs = root / "ui" / "src" / "api_skills.rs"
if feature_map_md.is_file() and create_layout_md.is_file() and ui_widgets_md.is_file():
    fmap_txt = feature_map_md.read_text(encoding="utf-8", errors="ignore")
    cl_txt = create_layout_md.read_text(encoding="utf-8", errors="ignore")
    uw_txt = ui_widgets_md.read_text(encoding="utf-8", errors="ignore")
    shipped_ui_corpus = cl_txt + "\n" + uw_txt
    for ref_md in sorted((root / "ui" / "skills" / "ui-widgets" / "references").glob("*.md")):
        shipped_ui_corpus += "\n" + ref_md.read_text(encoding="utf-8", errors="ignore")

    for comp_ts in sorted((root / "ui" / "components").glob("*.ts")):
        if comp_ts.name in ("index.ts", "registry.ts"):
            continue
        if comp_ts.name not in fmap_txt:
            add_finding("ui-skills-inventory-sync", feature_map_md.relative_to(root).as_posix(), f"component module `ui/components/{comp_ts.name}` missing from feature-map.md")
        if comp_ts.name not in shipped_ui_corpus:
            add_finding("ui-skills-inventory-sync", "ui/skills/{create-layout,ui-widgets}/SKILL.md", f"component module `ui/components/{comp_ts.name}` missing from shipped UI skills")

    for layout_file in sorted((root / "ui" / "layouts").glob("*.tmux")):
        if layout_file.name not in fmap_txt:
            add_finding("ui-skills-inventory-sync", feature_map_md.relative_to(root).as_posix(), f"layout `ui/layouts/{layout_file.name}` missing from feature-map.md")
        if layout_file.name not in cl_txt:
            add_finding("ui-skills-inventory-sync", create_layout_md.relative_to(root).as_posix(), f"layout `ui/layouts/{layout_file.name}` missing from ui/skills/create-layout/SKILL.md")

    for preset_file in sorted((root / "ui" / "presets").glob("*.view.json")):
        if preset_file.name not in fmap_txt:
            add_finding("ui-skills-inventory-sync", feature_map_md.relative_to(root).as_posix(), f"preset `ui/presets/{preset_file.name}` missing from feature-map.md")
        if preset_file.name not in cl_txt:
            add_finding("ui-skills-inventory-sync", create_layout_md.relative_to(root).as_posix(), f"preset `ui/presets/{preset_file.name}` missing from ui/skills/create-layout/SKILL.md")

    widget_pats = (
        re.compile(r"(?:\bregisterWidget|\bregWidget|\breg\?\.)!?\s*\(\s*\{(?:(?!\}\s*\)).)*?\n\s{2,8}kind:\s*['\"]([^'\"]+)['\"]", re.S),
        re.compile(r"\bregisterBarWidget\(\s*['\"]([^'\"]+)['\"]"),
        re.compile(r"\bW\[['\"]([^'\"]+)['\"]\]\s*="),
        re.compile(r"\bregWidget\(\s*['\"]([^'\"]+)['\"]"),
    )
    registered_kinds: set[str] = set()
    for base in (root / "ui" / "assets", root / "ui" / "widgets", root / "ui" / "core", root / "plugins"):
        if not base.is_dir():
            continue
        for ts_file in sorted(base.rglob("*.ts")):
            if "/dist/" in ts_file.as_posix():
                continue
            ts_txt = ts_file.read_text(encoding="utf-8", errors="ignore")
            for wpat in widget_pats:
                for wm in wpat.finditer(ts_txt):
                    registered_kinds.add(wm.group(1))
    for wkind in sorted(registered_kinds):
        tok = f"`{wkind}`"
        if tok not in fmap_txt:
            add_finding("ui-skills-inventory-sync", feature_map_md.relative_to(root).as_posix(), f"registered widget `{wkind}` missing from feature-map.md")
        if tok not in cl_txt:
            add_finding("ui-skills-inventory-sync", create_layout_md.relative_to(root).as_posix(), f"registered widget `{wkind}` missing from ui/skills/create-layout/SKILL.md")

    for req_sym in ("createFeed", "reconcileConstructionTree", "construction.ts"):
        if req_sym not in cl_txt:
            add_finding("ui-skills-inventory-sync", create_layout_md.relative_to(root).as_posix(), f"shipped skill must document `{req_sym}` library reuse")
        if req_sym not in uw_txt:
            add_finding("ui-skills-inventory-sync", ui_widgets_md.relative_to(root).as_posix(), f"shipped skill must document `{req_sym}` library reuse")

    if api_skills_rs.is_file():
        api_sk_txt = api_skills_rs.read_text(encoding="utf-8", errors="ignore")
        for skill_md in sorted((root / "ui" / "skills").glob("*/SKILL.md")):
            rel_sk = skill_md.relative_to(root).as_posix()
            if rel_sk not in api_sk_txt:
                add_finding("ui-skills-inventory-sync", "ui/src/api_skills.rs", f"shipped UI skill `{rel_sk}` is not registered in BUNDLED_UI_SKILLS")

# 11j: agents-md-sync (concise OSS-pure AGENTS.md synced with developing-impromptu primitives & protected roots)
agents_md = root / "AGENTS.md"
dev_skill_md = root / "skills" / "developing-impromptu" / "SKILL.md"
if not agents_md.is_file() or agents_md.stat().st_size == 0:
    add_finding("agents-md-sync", "AGENTS.md", "missing or empty repo-root AGENTS.md")
else:
    agents_txt = agents_md.read_text(encoding="utf-8", errors="ignore")
    agents_lines = agents_txt.splitlines()
    if len(agents_lines) > 100:
        add_finding("agents-md-sync", "AGENTS.md", f"AGENTS.md has {len(agents_lines)} lines (cap <= 100; keep concise)")

    for lineno, line in enumerate(agents_lines, 1):
        for dead in dead_skill_refs:
            if dead in line:
                add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"dead legacy reference `{dead}`")
        for tok in re.findall(r"`([A-Za-z0-9_./-]+)`", line):
            if "*" in tok or tok.endswith("..."):
                continue
            head = tok.split("/", 1)[0]
            if head in SKILL_PATH_ROOTS and "/" in tok:
                if not (root / tok.rstrip("/")).exists():
                    add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"cited path `{tok}` does not exist on disk")

    agents_leak_re = re.compile(
        r"//(?:" + "de" + r"pot|" + "experi" + r"mental|" + "proto" + r"types)/"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle3\b"
        r"|corp\." + "goo" + r"gle"
        r"|" + "goo" + r"gleplex\.com"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle/",
        re.IGNORECASE,
    )
    for lineno, line in enumerate(agents_lines, 1):
        m_leak = agents_leak_re.search(line)
        if m_leak:
            add_finding("agents-md-sync", f"AGENTS.md:{lineno}", f"forbidden internal reference `{m_leak.group(0)}` in OSS AGENTS.md")

    dev_skill_txt = dev_skill_md.read_text(encoding="utf-8", errors="ignore") if dev_skill_md.is_file() else ""
    for prim in ("Context", "Event", "Func", "Source", "emit", "Plugin", "Node", "Edge", "StoreEvent"):
        if re.search(rf"\b{re.escape(prim)}\b", agents_txt) is None:
            add_finding("agents-md-sync", "AGENTS.md", f"missing primitive `{prim}` required by developing-impromptu/SKILL.md")
        if dev_skill_txt and re.search(rf"\b{re.escape(prim)}\b", dev_skill_txt) is None:
            add_finding("agents-md-sync", "skills/developing-impromptu/SKILL.md", f"primitive `{prim}` missing from SKILL.md")

    for pr in PROTECTED_ROOTS:
        pr_tok = f"`{pr}/`"
        if pr_tok not in agents_txt:
            add_finding("agents-md-sync", "AGENTS.md", f"missing protected root `{pr}/` (must match PROTECTED_ROOTS)")
        if dev_skill_txt and pr_tok not in dev_skill_txt:
            add_finding("agents-md-sync", "skills/developing-impromptu/SKILL.md", f"protected root `{pr}/` missing from SKILL.md")

    for req_tok in (
        OWNER_APPROVAL_ENV,
        "impromptu_core",
        "impromptu_store",
        "*Plugin",
        "skills/developing-impromptu/SKILL.md",
        "skills/developing-impromptu-ui/SKILL.md",
        "verifiers/doctor.sh",
        "verifiers/pre_push_audit.sh",
    ):
        if req_tok not in agents_txt:
            add_finding("agents-md-sync", "AGENTS.md", f"missing required contract token `{req_tok}`")

# 11k (G1-OSS): TODO.md & todo/*.md internal-symbol leak guard & .github/workflows/release.yml local path existence
todo_targets = [p for p in (root / "TODO.md", *sorted((root / "todo").glob("*.md"))) if p.is_file()]
if todo_targets:
    todo_leak_re = re.compile(
        r"//(?:" + "de" + r"pot|" + "experi" + r"mental|" + "proto" + r"types|" + "third_" + r"party)/"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle3(?:/|\b)"
        r"|(?<![A-Za-z0-9_.-])" + "goo" + r"gle/"
        r"|corp\." + "goo" + r"gle"
        r"|" + "goo" + r"gleplex\.com"
        r"|(?<![A-Za-z0-9_./-])cl/[0-9]{6,}\b"
        r"|(?<![A-Za-z0-9_./-])b/[0-9]{6,}\b"
        r"|\b(?:" + "span" + r"ner|bee" + r"keeper|bl" + r"imp"
        r"|ci" + r"tc|stu" + r"bby|bo" + r"rgcfg|gc" + r"ert|pi" + r"per)\b",
        re.IGNORECASE,
    )
    for todo_md in todo_targets:
        rel_todo = todo_md.relative_to(root).as_posix()
        for lineno, line in enumerate(todo_md.read_text(encoding="utf-8", errors="ignore").splitlines(), 1):
            m_tl = todo_leak_re.search(line)
            if m_tl:
                add_finding("oss-leak-guard", f"{rel_todo}:{lineno}", f"forbidden internal reference `{m_tl.group(0)}` in OSS {rel_todo}")

release_yml = root / ".github" / "workflows" / "release.yml"
if release_yml.is_file():
    rel_lines = release_yml.read_text(encoding="utf-8", errors="ignore").splitlines()
    run_blocks: list[list[tuple[int, str]]] = []
    cur_block: list[tuple[int, str]] | None = None
    run_indent = 0
    cmd_buf = ""
    cmd_ln = 0
    for lineno, raw in enumerate(rel_lines, 1):
        stripped = raw.strip()
        indent = len(raw) - len(raw.lstrip(" "))
        if cur_block is not None:
            if stripped and indent <= run_indent:
                if cmd_buf:
                    cur_block.append((cmd_ln, cmd_buf))
                    cmd_buf = ""
                run_blocks.append(cur_block)
                cur_block = None
            else:
                if not stripped or stripped.startswith("#"):
                    continue
                if not cmd_buf:
                    cmd_ln = lineno
                if stripped.endswith("\\"):
                    cmd_buf += stripped[:-1] + " "
                else:
                    cur_block.append((cmd_ln, cmd_buf + stripped))
                    cmd_buf = ""
                continue
        m_run = re.match(r"^(\s*(?:-\s+)?)run:\s*(.*)$", raw)
        if m_run:
            rest = m_run.group(2).strip()
            if rest in ("|", "|-", "|+", ">", ">-", ">+"):
                cur_block = []
                run_indent = len(raw) - len(raw.lstrip(" "))
            elif rest:
                run_blocks.append([(lineno, rest)])
    if cur_block is not None:
        if cmd_buf:
            cur_block.append((cmd_ln, cmd_buf))
        run_blocks.append(cur_block)

    def _is_rel_repo_path(tok: str) -> bool:
        if not tok or tok.startswith(("-", "$", "/", "http://", "https://")):
            return False
        if "$" in tok or "{{" in tok or "}}" in tok:
            return False
        if tok in ("true", "false", "then", "do", "done", "fi", "else", "elif", "if", "!", "(", ")"):
            return False
        if tok.startswith("target/"):
            return False
        return True

    def _rel_path_exists(tok: str) -> bool:
        clean = tok[2:] if tok.startswith("./") else tok
        clean = clean.rstrip("/")
        if not clean:
            return True
        if any(ch in clean for ch in ("*", "?", "[")):
            return bool(pyglob.glob(str(root / clean)))
        return (root / clean).exists()

    for logical_cmds in run_blocks:
        in_external_dir = False
        subshell_depth = 0
        subshell_ext_depth: int | None = None
        ci = 0
        while ci < len(logical_cmds):
            ln, cmd = logical_cmds[ci]
            if cmd == "(":
                subshell_depth += 1
                ci += 1
                continue
            if cmd == ")":
                if subshell_ext_depth is not None and subshell_depth == subshell_ext_depth:
                    in_external_dir = False
                    subshell_ext_depth = None
                subshell_depth = max(0, subshell_depth - 1)
                ci += 1
                continue
            m_if_f = re.match(r"^if\s+\[\[\s+-f\s+([^\s\]]+)\s+\]\]", cmd)
            if m_if_f:
                cond_paths = [m_if_f.group(1).strip("'\"")]
                cj = ci + 1
                has_elif = False
                while cj < len(logical_cmds) and not logical_cmds[cj][1].startswith("fi"):
                    m_elif_f = re.match(r"^elif\s+\[\[\s+-f\s+([^\s\]]+)\s+\]\]", logical_cmds[cj][1])
                    if m_elif_f:
                        has_elif = True
                        cond_paths.append(m_elif_f.group(1).strip("'\""))
                    cj += 1
                if has_elif and not in_external_dir:
                    cands = [p for p in cond_paths if _is_rel_repo_path(p)]
                    if cands and not any(_rel_path_exists(p) for p in cands):
                        add_finding(
                            "release-workflow-paths",
                            f".github/workflows/release.yml:{ln}",
                            f"none of fallback paths exist: {', '.join(cands)}",
                        )
                ci = cj + 1
                continue
            try:
                toks = shlex.split(cmd)
            except ValueError:
                toks = cmd.split()
            if toks and toks[0] == "cd" and len(toks) >= 2:
                if "$" in toks[1] or toks[1].startswith("/"):
                    in_external_dir = True
                    if subshell_depth > 0 and subshell_ext_depth is None:
                        subshell_ext_depth = subshell_depth
                ci += 1
                continue
            if in_external_dir:
                ci += 1
                continue
            for tok in toks:
                if tok.startswith("./") and _is_rel_repo_path(tok[2:]) and not _rel_path_exists(tok):
                    add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing local path `{tok}`")
            if "find" in toks:
                fidx = toks.index("find")
                for tok in toks[fidx + 1 :]:
                    if tok.startswith("-") or tok in ("!", "(", ")", "|", ";", "&&", "||"):
                        break
                    if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                        add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `find` path `{tok}`")
            if toks and toks[0] == "cp":
                cp_args = [t for t in toks[1:] if not t.startswith("-")]
                for tok in cp_args[:-1]:
                    if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                        add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `cp` source `{tok}`")
            if len(toks) >= 4 and toks[0] == "git" and toks[1] == "diff" and "--" in toks:
                gidx = toks.index("--")
                for tok in toks[gidx + 1 :]:
                    if tok in ("|", ";", "&&", "||"):
                        break
                    if _is_rel_repo_path(tok) and not _rel_path_exists(tok):
                        add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing `git diff` path `{tok}`")
            if len(toks) >= 4 and toks[0] == "for" and toks[2] == "in":
                for tok in toks[3:]:
                    ctok = tok.rstrip(";")
                    if ctok in ("do", "done", ""):
                        break
                    if _is_rel_repo_path(ctok) and not _rel_path_exists(ctok):
                        add_finding("release-workflow-paths", f".github/workflows/release.yml:{ln}", f"missing/unmatched loop path `{ctok}`")
                    if tok.endswith(";"):
                        break
            ci += 1

if arch_warnings:
    by_warn: dict[str, list[tuple[str, str]]] = {}
    for cat, loc, detail in arch_warnings:
        by_warn.setdefault(cat, []).append((loc, detail))
    for cat, items in by_warn.items():
        print(f"  ⚠ WARN [{cat}] {len(items)} warning(s) (non-fatal):")
        for loc, detail in items:
            print(f"      - {loc}: {detail}")

mode_label = "STRICT" if strict_arch else "AUDIT"
print(f"=== [arch-audit] Impromptu architecture & boundary audit [{mode_label}] ===")
if not arch_findings:
    print("  ✓ Zero architectural invariant violations detected!")
else:
    by_cat: dict[str, list[tuple[str, str]]] = {}
    for cat, loc, detail in arch_findings:
        by_cat.setdefault(cat, []).append((loc, detail))
    for cat, items in by_cat.items():
        print(f"  ✗ [{cat}] {len(items)} finding(s):")
        lim = len(items) if verbose else min(5, len(items))
        for loc, detail in items[:lim]:
            print(f"      - {loc}: {detail}")
    if strict_arch:
        sys.exit(1)
PY
